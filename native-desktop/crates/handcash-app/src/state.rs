// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Application services and wallet session state for `handcash-native`.

use crate::machines::{CollectionView, FiatCode, MarketCoin};
use crate::theme::{read_resolved_theme, AppearancePreference, ResolvedTheme};
use base64::Engine as _;
use handcash_bitcoin::beef::Beef;
use handcash_bitcoin::issuer::{
    compute_issuer_trust_state, extract_issuer_from_beef,
    extract_issuer_metadata_from_custom_instructions, extract_issuer_from_tx,
    issuer_metadata_from_script, normalize_bap_id,
    normalize_issuer_identity_key, parse_outpoint, verify_and_decrypt_profile_certificate,
    verify_issuer_identity_package, verify_verified_issuer_list, VerifiedBapIdentity,
    VerifiedIssuerEntry,
};
use handcash_bitcoin::ord::{parse_map_fields, parse_ord_envelope};
use handcash_bitcoin::recover::{find_recoverable_outputs, parse_recover_txid, RecoverableOutput};
use handcash_bitcoin::signer::{address_to_locking_script, estimate_p2pkh_fee};
use handcash_bitcoin::tx::{Transaction, TxOutput};
use handcash_engine::WalletEngine;
use handcash_primitives::brc140::{
    create_brc140_shares, extend_brc140_shares, recover_root_key_from_brc140_shares,
    recover_root_key_from_brc140_shares_verified, seal_brc140_issued_set,
    unseal_brc140_issued_set, Brc140IssuedSet, BRC140_DEFAULT_THRESHOLD,
    BRC140_DEFAULT_TOTAL, BRC140_ISSUED_SET_KEY_PREFIX,
};
use handcash_primitives::encoding::{decode_hex, encode_hex, sha256};
use handcash_primitives::keys::{bap_id_for_deriver, verify_ecdsa_der, KeyDeriver, MnemonicScheme};
use handcash_primitives::vault::{
    change_vault_password, create_new_vault, generate_wrap_secret, restore_vault_from_mnemonic,
    restore_vault_from_root_key, unlock_vault_with_password, UnlockedVault, VaultRecord,
    VAULT_STORAGE_KEY,
};
use handcash_shell::brc100_server::{Brc100Bridge, Brc100ServerConfig};
use handcash_shell::brc39_archive::{Brc39Archive, Brc39ArchiveMeta};
use handcash_shell::durable::DurableStore;
use handcash_shell::host_log::HostLog;
use handcash_shell::release_update::ReleaseUpdater;
use handcash_shell::{omarchy_theme, paths};
use handcash_storage::{
    export_brc38_from_toolbox, ActivityRow, BalanceBreakdown, ItemCardRow, ToolboxDbManager,
};
use qrcode::render::svg;
use qrcode::QrCode;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

pub const APP_VERSION: &str = env!("HANDCASH_PACKAGE_VERSION");
pub const NETWORK_DISABLED_STORAGE_KEY: &str = "handcash.network.disabled";
pub const CLOUD_MIGRATION_INTENT_KEY: &str = "handcash.cloud.migrationIntent.v1";
pub const DEVICE_LOCK_MODE_KEY: &str = "handcash.brc100.deviceLock.mode";
pub const OPEN_UNLOCK_SECRET_KEY: &str = "handcash.brc100.vault.openSecret.v1";
pub const VAULT_ONBOARD_PENDING_KEY: &str = "handcash.brc100.vault.onboardPending.v1";
/// `storageRegistry.backupConfirmed` / `backupDeferred` / `backupFormatsSaved`.
pub const BACKUP_CONFIRMED_KEY: &str = "handcash.brc100.backupConfirmed";
pub const HISTORY_BACKUP_CONFIRMED_KEY: &str = "handcash.brc100.historyBackupConfirmed";
pub const HISTORY_BACKUP_PREFS_KEY: &str = "handcash.brc100.historyBackup.v1";
pub const BACKUP_DEFERRED_KEY: &str = "handcash.brc100.backupDeferred";
pub const BACKUP_FORMATS_SAVED_KEY: &str = "handcash.backup.formatsSaved.v1";
pub const DEVICE_ID_STORAGE_KEY: &str = "handcash.brc100.deviceId.v1";
pub const DEVICE_WALLETS_STORAGE_KEY: &str = "handcash.brc100.deviceWallets.v1";
pub const REVOKED_DEVICES_STORAGE_KEY: &str = "handcash.brc100.revokedDevices.v1";
const MAX_REVOKED_DEVICES: usize = 512;
/// Canonical HandCash services proxy origin (`https://handcash.io/services`,
/// Cloudflare Worker `handcash-services-proxy`) for BRC-39 backups & identity metadata.
pub const SUGGESTED_HISTORY_BACKUP_BASE_URL: &str =
    handcash_primitives::HANDCASH_SERVICES_PROXY_URL;
pub const APPEARANCE_STORAGE_KEY: &str = "handcash.appearance";
pub const FIAT_CURRENCY_STORAGE_KEY: &str = "handcash.brc100.fiatCurrency";
pub const BSV_USD_STORAGE_KEY: &str = "handcash.brc100.bsvUsd";
pub const APP_ACTIVITY_STORAGE_KEY: &str = "handcash.brc100.appActivity";
pub const COLLECTABLE_PROVEN_V2_KEY: &str = "handcash.collectables.proven.v2";
pub const COLLECTABLE_PROVEN_V1_KEY: &str = "handcash.collectables.proven.v1";
pub const INSCRIPTION_RESOLUTION_KEY: &str = "handcash.inscriptionResolution.v1";
pub const VERIFIED_ISSUERS_KEY: &str = "handcash.verifiedIssuers.v1";
pub const ITEM_ART_CACHE_KEY: &str = "handcash.itemArt.v1";
pub const COLLECTABLES_VIEW_KEY: &str = "handcash.collectables.view";
pub const FRIENDS_STORAGE_KEY: &str = "handcash.brc100.friends";
pub const CONNECTED_APPS_STORAGE_KEY: &str = "handcash.brc100.connectedApps";
pub const AUTO_PAY_STORAGE_KEY: &str = "handcash.brc100.autoPay";
/// Shared with `src/wallet/labs.ts` — JSON object of enabled lab flags.
pub const LABS_STORAGE_KEY: &str = "handcash.labs.v1";
/// Shared with `src/wallet/acceptedCoins.ts` — `bitcoin` | `all`.
pub const ACCEPTED_COINS_STORAGE_KEY: &str = "handcash.acceptedCoins.v1";
/// Shared with `src/wallet/soundPrefs.ts` — only an explicit `0` mutes.
pub const SFX_PREF_KEY: &str = "handcash.sfx.enabled";

/// 1:1 port of `AcceptedCoins` in `src/wallet/acceptedCoins.ts`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcceptedCoins {
    Bitcoin,
    All,
}

impl AcceptedCoins {
    pub const CHOICES: [AcceptedCoins; 2] = [Self::Bitcoin, Self::All];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bitcoin => "bitcoin",
            Self::All => "all",
        }
    }

    /// Unset means a wallet made before the choice existed: it keeps showing all coins.
    pub fn parse(raw: Option<&str>) -> Self {
        match raw {
            Some("bitcoin") => Self::Bitcoin,
            _ => Self::All,
        }
    }

    pub const fn title(self) -> &'static str {
        match self {
            Self::Bitcoin => "Just Bitcoin SV",
            Self::All => "Bitcoin SV and crypto",
        }
    }

    pub const fn description(self) -> &'static str {
        match self {
            Self::Bitcoin => "Bitcoin SV and its tokens. Other coins and tokens backed by them are hidden, not removed.",
            Self::All => "Bitcoin SV and its tokens, plus LTC, BCH, BTC, DOGE, USDC on Arc, and tokens backed by them.",
        }
    }
}

/// 1:1 port of `LabFeature` in `src/wallet/labs.ts`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LabFeature {
    LocalHandCashHosts,
    ArcUsdc,
    Solana,
    P2pChatCalls,
    InAppBrowser,
    P2pAtomicSwaps,
    DeveloperTools,
    NightlyUpdater,
    VaultRotation,
}

impl LabFeature {
    pub const ALL: [LabFeature; 9] = [
        Self::LocalHandCashHosts,
        Self::ArcUsdc,
        Self::Solana,
        Self::P2pChatCalls,
        Self::InAppBrowser,
        Self::P2pAtomicSwaps,
        Self::DeveloperTools,
        Self::NightlyUpdater,
        Self::VaultRotation,
    ];

    pub const fn key(self) -> &'static str {
        match self {
            Self::LocalHandCashHosts => "localHandCashHosts",
            Self::ArcUsdc => "arcUsdc",
            Self::Solana => "solana",
            Self::P2pChatCalls => "p2pChatCalls",
            Self::InAppBrowser => "inAppBrowser",
            Self::P2pAtomicSwaps => "p2pAtomicSwaps",
            Self::DeveloperTools => "developerTools",
            Self::NightlyUpdater => "nightlyUpdater",
            Self::VaultRotation => "vaultRotation",
        }
    }

    pub const fn title(self) -> &'static str {
        match self {
            Self::LocalHandCashHosts => "Local HandCash hosts",
            Self::ArcUsdc => "Wrap USDC (Arc)",
            Self::Solana => "Solana dApp bridge",
            Self::P2pChatCalls => "P2P chat & calls",
            Self::InAppBrowser => "In-app browser",
            Self::P2pAtomicSwaps => "P2P atomic swaps",
            Self::DeveloperTools => "Developer tools",
            Self::NightlyUpdater => "Nightly updates",
            Self::VaultRotation => "Cycle account (Vault rotation)",
        }
    }

    pub const fn description(self) -> &'static str {
        match self {
            Self::LocalHandCashHosts => "Treat pages on localhost as HandCash sites for migrate, handle claim and market listing. For local testing only.",
            Self::ArcUsdc => "Experimental: wrap USDC on Arc onto BSV claim units (not Ethereum or other networks). Holding, send and receive do not need this. Off by default; lab wrap credits a local claim ledger (live Arc payout still unfinished).",
            Self::Solana => "Experimental: expose the Solana Wallet Standard dApp bridge inside the in-app browser. Basic SOL & SPL balance, receive, send, and RPC settings work without Labs.",
            Self::P2pChatCalls => "Experimental: encrypted peer-to-peer messaging and call signaling over BRC-33/78. Off by default; Friends and peer payments stay in core.",
            Self::InAppBrowser => "Experimental: open connected apps and web links inside HandCash’s isolated in-app browser instead of your system browser.",
            Self::P2pAtomicSwaps => "Experimental: direct wallet-to-wallet HTLC swap offer book and standing offers. Standard Exolix swaps stay in core.",
            Self::DeveloperTools => "Internal diagnostics: live statechart inspector and signed chart apps in Settings.",
            Self::NightlyUpdater => "Receive prerelease builds from the nightly dev branch in addition to stable releases. Off by default; on this device only.",
            Self::VaultRotation => "Experimental & high-risk: rotate vault root keys and move funds/items to a new vault. Hidden and disabled by default.",
        }
    }
}

/// Whether `feature` is on in a stored `handcash.labs.v1` value.
pub fn lab_flag_in(raw: Option<&str>, feature: LabFeature) -> bool {
    raw.and_then(|r| serde_json::from_str::<Value>(r).ok())
        .and_then(|v| v.get(feature.key()).and_then(Value::as_bool))
        .unwrap_or(false)
}

/// Next `handcash.labs.v1` value; off flags are deleted, like the TS store.
pub fn with_lab_flag(raw: Option<&str>, feature: LabFeature, enabled: bool) -> String {
    let mut map = raw
        .and_then(|r| serde_json::from_str::<Value>(r).ok())
        .and_then(|v| match v {
            Value::Object(m) => Some(m),
            _ => None,
        })
        .unwrap_or_default();
    map.retain(|_, v| v.as_bool() == Some(true));
    if enabled {
        map.insert(feature.key().to_string(), Value::Bool(true));
    } else {
        map.remove(feature.key());
    }
    Value::Object(map).to_string()
}
pub const VAULT_ACCOUNTS_PREFIX: &str = "handcash.vault-accounts.v1:";
pub const ACCOUNT_HYDRATED_PREFIX: &str = "handcash.account-hydrated.v1:";

/// Persisted hydration state for an account's local BRC-39 history on this device.
/// Replaces legacy bare timestamp / `pending:` / `empty:` string markers while keeping
/// the same durable key prefix and lazily migrating old entries on read.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountHydrationState {
    NeedsHistory,
    MergingHistory,
    CatchingUp,
    Ready,
    ConfirmedEmpty,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountHydrationRecord {
    pub state: AccountHydrationState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_history_merge_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_history_attempt_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_history_etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error_kind: Option<String>,
}

impl AccountHydrationRecord {
    pub fn is_satisfied(&self) -> bool {
        matches!(self.state, AccountHydrationState::Ready | AccountHydrationState::ConfirmedEmpty)
    }

    /// Parse a persisted JSON record or lazily migrate legacy string markers:
    /// - `pending:<ms>` -> `NeedsHistory`
    /// - `empty:<ms>` -> `ConfirmedEmpty`
    /// - bare `<ms>` -> `Ready` (preserving timestamp)
    /// Returns `(record, was_legacy)` so callers can write back the migrated JSON record.
    pub fn parse_or_migrate(raw: &str) -> Option<(Self, bool)> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if trimmed.starts_with('{') {
            let rec = serde_json::from_str::<Self>(trimmed).ok()?;
            return Some((rec, false));
        }
        if let Some(rest) = trimmed.strip_prefix("pending:") {
            let ts = rest.trim().parse::<i64>().ok();
            return Some((
                Self {
                    state: AccountHydrationState::NeedsHistory,
                    last_history_merge_ms: None,
                    last_history_attempt_ms: ts,
                    last_history_etag: None,
                    last_error_kind: Some("legacy_pending".into()),
                },
                true,
            ));
        }
        if let Some(rest) = trimmed.strip_prefix("empty:") {
            let ts = rest.trim().parse::<i64>().ok();
            return Some((
                Self {
                    state: AccountHydrationState::ConfirmedEmpty,
                    last_history_merge_ms: None,
                    last_history_attempt_ms: ts,
                    last_history_etag: None,
                    last_error_kind: None,
                },
                true,
            ));
        }
        if let Ok(ts) = trimmed.parse::<i64>() {
            return Some((
                Self {
                    state: AccountHydrationState::Ready,
                    last_history_merge_ms: Some(ts),
                    last_history_attempt_ms: Some(ts),
                    last_history_etag: None,
                    last_error_kind: None,
                },
                true,
            ));
        }
        Some((
            Self {
                state: AccountHydrationState::NeedsHistory,
                last_history_merge_ms: None,
                last_history_attempt_ms: None,
                last_history_etag: None,
                last_error_kind: Some("unrecognized_marker".into()),
            },
            true,
        ))
    }
}
pub const VIEWED_SNAPSHOT_CACHE_PREFIX: &str = "handcash.viewed-snapshot.v1:";
pub const TOOLBOX_DB_POINTER_V1_PREFIX: &str = "handcash.toolboxDatabasePointer.v1:";
pub const TOOLBOX_DB_POINTER_LEGACY_PREFIX: &str = "handcash.toolbox.dbPointer.";

/// Cached & live BSV/fiat exchange rates plus other-coin USD prices (compatible with `fx.ts` and `bsvMarket.ts`).
/// Maximum age (15 minutes) for FX rates used to convert fiat-denominated sends (`HC-S29-04`).
pub const FX_SEND_MAX_AGE_MS: i64 = 15 * 60 * 1000;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FxRates {
    pub per_bsv: HashMap<String, f64>,
    pub usd_per_bsv: f64,
    pub fetched_at_ms: i64,
    /// Last known USD price per 1 whole coin for non-BSV coins (`ltc`, `bch`, `btc`, `doge`, `arc-usd`).
    pub coin_usd_prices: HashMap<String, f64>,
}

const COIN_MARKET_CACHE_KEYS: [(&str, &str); 5] = [
    ("ltc", "handcash.brc100.ltcMarket"),
    ("bch", "handcash.brc100.bchMarket"),
    ("btc", "handcash.brc100.btcMarket"),
    ("doge", "handcash.brc100.dogeMarket"),
    ("sol", "handcash.brc100.solMarket"),
];

impl FxRates {
    pub fn from_json_str(raw: &str) -> Option<Self> {
        let v = serde_json::from_str::<Value>(raw).ok()?;
        let mut per_bsv = HashMap::new();
        if let Some(obj) = v.get("perBsv").and_then(Value::as_object) {
            for (k, val) in obj {
                if let Some(n) = val.as_f64().filter(|x| x.is_finite() && *x > 0.0) {
                    per_bsv.insert(k.to_ascii_lowercase(), n);
                }
            }
        }
        let usd = v
            .get("usdPerBsv")
            .and_then(Value::as_f64)
            .filter(|x| x.is_finite() && *x > 0.0)
            .or_else(|| per_bsv.get("usd").copied())?;
        per_bsv.entry("usd".into()).or_insert(usd);
        let mut coin_usd_prices = HashMap::new();
        if let Some(obj) = v.get("coinUsdPrices").and_then(Value::as_object) {
            for (k, val) in obj {
                if let Some(n) = val.as_f64().filter(|x| x.is_finite() && *x > 0.0) {
                    coin_usd_prices.insert(k.to_ascii_lowercase(), n);
                }
            }
        }
        coin_usd_prices.entry("arc-usd".into()).or_insert(1.0);
        let fetched_at_ms = v.get("fetchedAt").and_then(Value::as_i64).unwrap_or(0);
        Some(Self {
            per_bsv,
            usd_per_bsv: usd,
            fetched_at_ms,
            coin_usd_prices,
        })
    }

    /// Hydrate non-BSV coin USD prices (and fallback BSV USD price) from TS durable market caches (`handcash.brc100.*Market`).
    pub fn hydrate_coin_prices_from_durable(&mut self, durable: &DurableStore) {
        self.coin_usd_prices.entry("arc-usd".into()).or_insert(1.0);
        if !(self.usd_per_bsv.is_finite() && self.usd_per_bsv > 0.0) {
            if let Some(raw) = durable.get(crate::coin_market::cache_key(MarketCoin::Bsv)) {
                if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                    if let Some(price) = v
                        .get("priceUsd")
                        .and_then(Value::as_f64)
                        .filter(|x| x.is_finite() && *x > 0.0)
                    {
                        self.usd_per_bsv = price;
                        self.per_bsv.entry("usd".into()).or_insert(price);
                    }
                }
            }
        }
        for (coin, key) in COIN_MARKET_CACHE_KEYS {
            if self.coin_usd_prices.contains_key(coin) {
                continue;
            }
            if let Some(raw) = durable.get(key) {
                if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                    if let Some(price) = v
                        .get("priceUsd")
                        .and_then(Value::as_f64)
                        .filter(|x| x.is_finite() && *x > 0.0)
                    {
                        self.coin_usd_prices.insert(coin.to_string(), price);
                    }
                }
            }
        }
    }

    pub fn to_json_string(&self) -> String {
        serde_json::json!({
            "perBsv": self.per_bsv,
            "usdPerBsv": self.usd_per_bsv,
            "fetchedAt": self.fetched_at_ms,
            "coinUsdPrices": self.coin_usd_prices,
        })
        .to_string()
    }

    pub fn rate_for(&self, code: FiatCode) -> Option<f64> {
        if let Some(&r) = self.per_bsv.get(code.as_str()) {
            if r.is_finite() && r > 0.0 {
                return Some(r);
            }
        }
        if code == FiatCode::Usd && self.usd_per_bsv.is_finite() && self.usd_per_bsv > 0.0 {
            return Some(self.usd_per_bsv);
        }
        None
    }

    /// Last known USD price of 1 whole coin (`arc-usd` is pegged at $1.00).
    pub fn coin_price_usd(&self, coin: MarketCoin) -> Option<f64> {
        match coin {
            MarketCoin::Bsv => self.rate_for(FiatCode::Usd),
            MarketCoin::ArcUsd => Some(1.0),
            _ => self
                .coin_usd_prices
                .get(coin.as_str())
                .copied()
                .filter(|x| x.is_finite() && *x > 0.0),
        }
    }

    /// Fiat conversion multiplier relative to USD (`1.0` for USD).
    pub fn fiat_per_usd(&self, code: FiatCode) -> Option<f64> {
        if code == FiatCode::Usd {
            return Some(1.0);
        }
        let usd = self.rate_for(FiatCode::Usd)?;
        let fiat = self.rate_for(code)?;
        Some(fiat / usd)
    }

    /// Fiat value of `units` of `coin` in `code`; `None` if unpriced.
    pub fn coin_fiat_value(&self, coin: MarketCoin, units: u64, code: FiatCode) -> Option<f64> {
        if coin == MarketCoin::Bsv {
            let rate = self.rate_for(code)?;
            return Some((units as f64 / 100_000_000.0) * rate);
        }
        let usd_price = self.coin_price_usd(coin)?;
        let mult = self.fiat_per_usd(code)?;
        let scale = 10f64.powi(coin.decimals() as i32);
        Some((units as f64 / scale) * usd_price * mult)
    }

    pub fn format_coin_fiat(&self, coin: MarketCoin, units: u64, code: FiatCode) -> Option<String> {
        Some(format_fiat_value(self.coin_fiat_value(coin, units, code)?, code))
    }

    pub fn format_coin_price(&self, coin: MarketCoin, code: FiatCode) -> Option<String> {
        if coin == MarketCoin::Bsv {
            return self.format_price(code);
        }
        let usd_price = self.coin_price_usd(coin)?;
        let mult = self.fiat_per_usd(code)?;
        Some(format_fiat_value(usd_price * mult, code))
    }

    pub fn format_sats(&self, sats: u64, code: FiatCode) -> Option<String> {
        let rate = self.rate_for(code)?;
        let value = (sats as f64 / 100_000_000.0) * rate;
        Some(format_fiat_value(value, code))
    }

    pub fn format_price(&self, code: FiatCode) -> Option<String> {
        let rate = self.rate_for(code)?;
        Some(format_fiat_value(rate, code))
    }

    /// Fiat price of 1 whole coin in `code`; `None` if unpriced.
    pub fn coin_fiat_rate(&self, coin: MarketCoin, code: FiatCode) -> Option<f64> {
        if coin == MarketCoin::Bsv {
            return self.rate_for(code);
        }
        let usd_price = self.coin_price_usd(coin)?;
        let mult = self.fiat_per_usd(code)?;
        let rate = usd_price * mult;
        (rate.is_finite() && rate > 0.0).then_some(rate)
    }

    /// Convert a positive fiat amount in `code` to BSV satoshis.
    pub fn fiat_to_sats(&self, fiat_amount: f64, code: FiatCode) -> Option<u64> {
        if !fiat_amount.is_finite() || fiat_amount <= 0.0 {
            return None;
        }
        let rate = self.rate_for(code)?;
        let sats = ((fiat_amount / rate) * 100_000_000.0).round();
        if !sats.is_finite() || sats < 1.0 || sats > u64::MAX as f64 {
            return None;
        }
        Some(sats as u64)
    }

    /// Whether `fetched_at_ms` is recent enough for fiat-denominated sends (`HC-S29-04`).
    pub fn is_fresh_for_send(&self, now_ms: i64) -> bool {
        self.fetched_at_ms > 0 && now_ms.saturating_sub(self.fetched_at_ms) <= FX_SEND_MAX_AGE_MS
    }

    /// Convert a positive fiat amount to base units only if market rates are fresh (`HC-S29-04`).
    pub fn fiat_to_coin_units_fresh(
        &self,
        coin: MarketCoin,
        fiat_amount: f64,
        code: FiatCode,
        now_ms: i64,
    ) -> Result<u64, String> {
        if !self.is_fresh_for_send(now_ms) {
            return Err("Exchange rate is stale. Refresh rates or switch to coin units before sending.".into());
        }
        self.fiat_to_coin_units(coin, fiat_amount, code)
            .ok_or_else(|| "Invalid fiat amount or unavailable exchange rate.".into())
    }

    /// Convert a positive fiat amount in `code` to base units of `coin`.
    pub fn fiat_to_coin_units(&self, coin: MarketCoin, fiat_amount: f64, code: FiatCode) -> Option<u64> {
        if coin == MarketCoin::Bsv {
            return self.fiat_to_sats(fiat_amount, code);
        }
        if !fiat_amount.is_finite() || fiat_amount <= 0.0 {
            return None;
        }
        let rate = self.coin_fiat_rate(coin, code)?;
        let scale = 10f64.powi(coin.decimals() as i32);
        let units = ((fiat_amount / rate) * scale).round();
        if !units.is_finite() || units < 1.0 || units > u64::MAX as f64 {
            return None;
        }
        Some(units as u64)
    }

    /// Format satoshis leading with fiat (default USD) when FX is known, with BSV/sats as secondary.
    pub fn format_fiat_or_sats_primary(&self, sats: u64, code: FiatCode) -> (String, Option<String>) {
        if let Some(fiat) = self.format_sats(sats, code) {
            (fiat, Some(format!("{} ({} sats)", format_bsv(sats), sats)))
        } else {
            (format_bsv(sats), Some(format!("{sats} sats")))
        }
    }
}

/// Populate non-USD BSV/fiat rates from a USD-base FX payload (`{"rates": {"EUR": ...}}`).
pub(crate) fn apply_usd_cross_rates(
    per_bsv: &mut HashMap<String, f64>,
    usd_per_bsv: f64,
    payload: &Value,
) {
    if !usd_per_bsv.is_finite() || usd_per_bsv <= 0.0 {
        return;
    }
    let Some(rates) = payload.get("rates").and_then(Value::as_object) else {
        return;
    };
    for code in FiatCode::ALL {
        let key = code.as_str();
        if per_bsv.contains_key(key) {
            continue;
        }
        if let Some(mult) = rates
            .get(code.iso())
            .and_then(Value::as_f64)
            .filter(|x| x.is_finite() && *x > 0.0)
        {
            per_bsv.insert(key.to_string(), usd_per_bsv * mult);
        }
    }
}

pub fn format_fiat_value(amount: f64, code: FiatCode) -> String {
    let sym = code.symbol();
    let abs = amount.abs();
    let zero_decimal = !code.has_decimals();
    if abs == 0.0 {
        return if zero_decimal {
            format!("{sym}0")
        } else {
            format!("{sym}0.00")
        };
    }
    if zero_decimal {
        if abs < 1.0 {
            format!("< {sym}1")
        } else {
            format!("{sym}{}", format_with_commas(abs.round() as u64))
        }
    } else if abs < 0.01 {
        format!("< {sym}0.01")
    } else {
        let cents = (abs * 100.0).round() as u64;
        let whole = cents / 100;
        let frac = cents % 100;
        format!("{sym}{}.{frac:02}", format_with_commas(whole))
    }
}

fn format_with_commas(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoPayRecord {
    pub enabled: bool,
    pub max_usd: f64,
    pub window_hours: u32,
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectedAppRecord {
    pub origin: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub connected_at: i64,
    #[serde(default)]
    pub accept_incoming_funds: Option<bool>,
    #[serde(default)]
    pub expires_at: Option<i64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub origin_bound_in_app: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FriendRecord {
    pub id: String,
    pub label: String,
    pub identity_key: String,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub messagebox: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerBrc29Remittance {
    pub recipient_identity_key: String,
    pub derivation_prefix: String,
    pub derivation_suffix: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub messagebox: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IdentityDetails {
    pub claimed_handle: Option<String>,
    pub bap_profile_id: Option<String>,
    pub display_name: Option<String>,
    pub bio: Option<String>,
    pub public_identities: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VaultAccountRow {
    pub index: u32,
    pub name: String,
    pub identity_key: String,
    pub held_here: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSummary {
    pub handle: String,
    pub chain: String,
    pub address: String,
    pub identity_key: String,
    pub account_id: String,
    pub account_index: u32,
    pub toolbox_db_name: String,
    pub generation: u64,
    pub has_mnemonic: bool,
    pub derivation: String,
}

/// Display/grouping metadata for a collectable card enriched from `ord` MAP fields,
/// `handcash.inscriptionResolution.v1`, and `handcash.collectables.proven.v2`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ItemDisplayMeta {
    pub app: Option<String>,
    pub collection_id: Option<String>,
    pub signer: Option<String>,
    pub media_origin: Option<String>,
    pub issuer_attested: bool,
    pub bap_id: Option<String>,
    pub content: Option<String>,
    pub item_type: Option<String>,
    pub sub_type: Option<String>,
    pub traits: Vec<(String, String)>,
    pub extras: Vec<(String, String)>,
}

/// Resolved issuer badge view computed from local profiles, BAP packages, identity cards,
/// and HandCash's signed verified-issuer list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedIssuerDisplay {
    pub identity_key: String,
    pub label: String,
    pub state: &'static str,
    pub profile_id: Option<String>,
    pub image_url: Option<String>,
    pub issuer_attested: bool,
}

enum ResolvedIdentityCard {
    Profile {
        profile: AccountProfileView,
        bap: Option<VerifiedBapIdentity>,
    },
    Bap {
        bap: VerifiedBapIdentity,
        presented_key: Option<String>,
    },
}

/// Per-batch issuer display resolver that hoists `verified_issuers` and `known_identity_names`
/// once and memoizes per-(key, bap_id, attested) lookups across a large inventory.
pub struct IssuerDisplayContext<'a> {
    services: &'a AppServices,
    chain: &'a str,
    verified_list: Option<Vec<VerifiedIssuerEntry>>,
    known_names: Option<Vec<(String, String)>>,
    cache: HashMap<(String, Option<String>, bool), ResolvedIssuerDisplay>,
}

impl<'a> IssuerDisplayContext<'a> {
    pub fn resolve(
        &mut self,
        issuer_key: &str,
        bap_id: Option<&str>,
        issuer_attested: bool,
    ) -> ResolvedIssuerDisplay {
        let key_clean = issuer_key.trim();
        let norm_key =
            normalize_issuer_identity_key(key_clean).unwrap_or_else(|| key_clean.to_string());
        let norm_bap = bap_id.and_then(normalize_bap_id);
        let cache_key = (norm_key.clone(), norm_bap.clone(), issuer_attested);
        if let Some(hit) = self.cache.get(&cache_key) {
            return hit.clone();
        }
        let short_key = if norm_key.is_ascii() && norm_key.len() == 66 {
            format!("{}…{}", &norm_key[..8], &norm_key[60..])
        } else {
            truncate_mid(&norm_key, 10)
        };

        // An attribution key is not a signature. Match TS issuerViewFor: never
        // lend a verified profile's name, image or listing to an unsigned claim.
        if !issuer_attested {
            let res = ResolvedIssuerDisplay {
                identity_key: norm_key,
                label: format!("Issuer claim {short_key}"),
                state: "claim",
                profile_id: None,
                image_url: None,
                issuer_attested: false,
            };
            self.cache.insert(cache_key, res.clone());
            return res;
        }

        // Resolve delegated BNT server dev keys to their verified root certifier identity.
        let norm_key = crate::bnt_native::delegated_issuer_root(self.services, self.chain, &norm_key)
            .unwrap_or(norm_key);
        let short_key = if norm_key.is_ascii() && norm_key.len() == 66 {
            format!("{}…{}", &norm_key[..8], &norm_key[60..])
        } else {
            truncate_mid(&norm_key, 10)
        };

        let own_profile = self.services.identity_profile_for(self.chain, &norm_key);
        // A copied BAP stamp does not bind its signer to that profile.
        let bap_identity = norm_bap
            .as_deref()
            .and_then(|id| self.services.bap_identity_for(self.chain, id))
            .filter(|bap| {
                bap.linked_identity_keys
                    .iter()
                    .any(|key| key.eq_ignore_ascii_case(&norm_key))
            })
            .or_else(|| self.services.linked_bap_identity_for_key(self.chain, &norm_key))
            .or_else(|| self.services.published_bap_for_own_key(self.chain, &norm_key));

        if let Some(stamped) = norm_bap.as_deref() {
            if bap_identity.as_ref().is_none_or(|bap| bap.bap_id != stamped) {
                let res = ResolvedIssuerDisplay {
                    identity_key: norm_key,
                    label: format!(
                        "Unconfirmed profile {}",
                        handcash_engine::collectables::short_profile_id(stamped)
                    ),
                    state: "unconfirmed",
                    profile_id: Some(stamped.to_string()),
                    image_url: None,
                    issuer_attested,
                };
                self.cache.insert(cache_key, res.clone());
                return res;
            }
        }

        let res = if let Some(prof) = own_profile {
            let resolved_bap = bap_identity
                .as_ref()
                .map(|b| b.bap_id.clone())
                .or(norm_bap);
            self.resolve_profile_display(
                norm_key,
                prof,
                resolved_bap.as_deref(),
                issuer_attested,
            )
        } else if let Some(bap) = bap_identity {
            if let Some(linked_prof) = bap
                .linked_identity_keys
                .iter()
                .find_map(|k| self.services.identity_profile_for(self.chain, k))
            {
                self.resolve_profile_display(
                    norm_key,
                    linked_prof,
                    Some(&bap.bap_id),
                    issuer_attested,
                )
            } else {
                self.resolve_bap_display(norm_key, None, bap, issuer_attested)
            }
        } else if let Some(bid) = norm_bap {
            ResolvedIssuerDisplay {
                identity_key: norm_key,
                label: format!(
                    "Unconfirmed profile {}",
                    handcash_engine::collectables::short_profile_id(&bid)
                ),
                state: "unconfirmed",
                profile_id: Some(bid),
                image_url: None,
                issuer_attested,
            }
        } else if let Some(card) = self.services.identity_card_profile_for(self.chain, &norm_key) {
            match card {
                ResolvedIdentityCard::Profile { profile, bap } => {
                    let resolved_bap = bap.as_ref().map(|b| b.bap_id.as_str());
                    self.resolve_profile_display(norm_key, profile, resolved_bap, issuer_attested)
                }
                ResolvedIdentityCard::Bap { bap, presented_key } => {
                    if let Some(linked_prof) = presented_key
                        .as_deref()
                        .and_then(|pk| self.services.identity_profile_for(self.chain, pk))
                        .or_else(|| {
                            bap.linked_identity_keys
                                .iter()
                                .find_map(|k| self.services.identity_profile_for(self.chain, k))
                        })
                    {
                        self.resolve_profile_display(
                            norm_key,
                            linked_prof,
                            Some(&bap.bap_id),
                            issuer_attested,
                        )
                    } else {
                        self.resolve_bap_display(
                            norm_key,
                            presented_key.as_deref(),
                            bap,
                            issuer_attested,
                        )
                    }
                }
            }
        } else if let Some((own_linked_prof, own_bap)) =
            self.services.own_linked_identity_for_key(self.chain, &norm_key)
        {
            let resolved_bap = own_bap.as_ref().map(|b| b.bap_id.as_str());
            self.resolve_profile_display(norm_key, own_linked_prof, resolved_bap, issuer_attested)
        } else if let Some((bap_opt, dev_label, owner_ik)) =
            crate::dev_keys::match_own_dev_key_issuer(self.services, self.chain, &norm_key)
        {
            let bap = bap_opt
                .as_deref()
                .and_then(|bid| self.services.bap_identity_for(self.chain, bid))
                .or_else(|| self.services.linked_bap_identity_for_key(self.chain, &owner_ik));
            if let Some(prof) = self.services.identity_profile_for(self.chain, &owner_ik) {
                let resolved_bap = bap.as_ref().map(|b| b.bap_id.as_str());
                self.resolve_profile_display(norm_key, prof, resolved_bap, issuer_attested)
            } else if let Some(bap) = bap {
                self.resolve_bap_display(norm_key, None, bap, issuer_attested)
            } else {
                ResolvedIssuerDisplay {
                    identity_key: norm_key,
                    label: dev_label.unwrap_or(short_key),
                    state: if issuer_attested { "key" } else { "claim" },
                    profile_id: None,
                    image_url: None,
                    issuer_attested,
                }
            }
        } else if norm_key.eq_ignore_ascii_case(
            handcash_bitcoin::issuer::HANDCASH_VERIFIED_ISSUERS_CERTIFIER,
        ) {
            let profile_id = norm_key.clone();
            ResolvedIssuerDisplay {
                identity_key: norm_key,
                label: "HandCash".to_string(),
                state: "listed",
                profile_id: Some(profile_id),
                image_url: None,
                issuer_attested: true,
            }
        } else {
            ResolvedIssuerDisplay {
                identity_key: norm_key,
                label: short_key,
                state: if issuer_attested { "key" } else { "claim" },
                profile_id: None,
                image_url: None,
                issuer_attested,
            }
        };
        self.cache.insert(cache_key, res.clone());
        res
    }

    fn resolve_profile_display(
        &mut self,
        norm_key: String,
        prof: AccountProfileView,
        resolved_bap: Option<&str>,
        issuer_attested: bool,
    ) -> ResolvedIssuerDisplay {
        let verified_list = self
            .verified_list
            .get_or_insert_with(|| self.services.verified_issuers());
        let known_names = self
            .known_names
            .get_or_insert_with(|| self.services.known_identity_names(self.chain));
        let filtered_known: Vec<(String, String)> = known_names
            .iter()
            .filter(|(id, _)| {
                !id.eq_ignore_ascii_case(&norm_key) && !id.eq_ignore_ascii_case(&prof.identity_key)
            })
            .cloned()
            .collect();
        let trust = if norm_key.eq_ignore_ascii_case(
            handcash_bitcoin::issuer::HANDCASH_VERIFIED_ISSUERS_CERTIFIER,
        ) {
            "listed"
        } else {
            compute_issuer_trust_state(
                &prof.identity_key,
                &prof.name,
                resolved_bap,
                verified_list,
                &filtered_known,
            )
        };
        // Core identity key is always the primary issuer identifier; any linked BAP ID
        // acts strictly as an optional attestation (e.g. for verified-list matching).
        let core_ik = prof.identity_key;
        ResolvedIssuerDisplay {
            identity_key: core_ik.clone(),
            label: prof.name,
            state: trust,
            profile_id: Some(core_ik),
            image_url: prof.image_data_url,
            issuer_attested,
        }
    }

    fn resolve_bap_display(
        &mut self,
        norm_key: String,
        presented_key: Option<&str>,
        bap: VerifiedBapIdentity,
        issuer_attested: bool,
    ) -> ResolvedIssuerDisplay {
        let verified_list = self
            .verified_list
            .get_or_insert_with(|| self.services.verified_issuers());
        let known_names = self
            .known_names
            .get_or_insert_with(|| self.services.known_identity_names(self.chain));
        let filtered_known: Vec<(String, String)> = known_names
            .iter()
            .filter(|(id, _)| {
                !id.eq_ignore_ascii_case(&norm_key)
                    && presented_key.is_none_or(|pk| !id.eq_ignore_ascii_case(pk))
                    && !bap
                        .linked_identity_keys
                        .iter()
                        .any(|k| k.eq_ignore_ascii_case(id))
            })
            .cloned()
            .collect();
        let trust = if norm_key.eq_ignore_ascii_case(
            handcash_bitcoin::issuer::HANDCASH_VERIFIED_ISSUERS_CERTIFIER,
        ) {
            "listed"
        } else {
            compute_issuer_trust_state(
                &bap.bap_id,
                &bap.name,
                Some(&bap.bap_id),
                verified_list,
                &filtered_known,
            )
        };
        ResolvedIssuerDisplay {
            identity_key: norm_key,
            label: bap.name,
            state: trust,
            profile_id: Some(bap.bap_id),
            image_url: bap.image_data_url,
            issuer_attested,
        }
    }
}

/// One NFT or token asset moved by an activity transaction (shown in `PaymentDetailsPanel` breakdown).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActivityAssetDetail {
    pub name: String,
    pub outpoint: Option<String>,
    pub origin: Option<String>,
    pub image: Option<String>,
    pub app: Option<String>,
    pub is_token: bool,
    pub token_id: Option<String>,
    pub token_symbol: Option<String>,
    pub token_amount_display: Option<String>,
    pub proven: bool,
    pub role: Option<String>,
}

/// Per-activity display metadata for the 4 corner subscripts, subject artwork,
/// token amounts, and rich detail context in `HistoryIconCluster`, `ActivityFeed`,
/// and `PaymentDetailsPanel`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActivityDisplayMeta {
    pub method: Option<String>,
    pub sender_name: Option<String>,
    pub sender_avatar: Option<String>,
    pub is_item: bool,
    pub is_token: bool,
    pub item_name: Option<String>,
    pub item_app: Option<String>,
    pub item_outpoint: Option<String>,
    pub item_origin: Option<String>,
    pub item_image: Option<String>,
    pub item_proven: bool,
    pub token_id: Option<String>,
    pub token_symbol: Option<String>,
    pub token_amount_display: Option<String>,
    pub note: Option<String>,
    pub failure_reason: Option<String>,
    pub tx_status: Option<String>,
    pub arc_status: Option<String>,
    pub conflict_txid: Option<String>,
    pub double_spent_outpoints: Vec<String>,
    pub block_height: Option<u64>,
    pub has_beef: bool,
    pub outbox_status: Option<String>,
    pub outbox_attempts: u32,
    pub outbox_next_retry_at_ms: Option<i64>,
    pub outbox_last_error: Option<String>,
    pub outbox_last_tried_at_ms: Option<i64>,
    pub batch_count: u32,
    pub stack_images: Vec<String>,
    pub assets: Vec<ActivityAssetDetail>,
    /// Populated when the counterparty is one of this account's own developer wallets.
    pub dev_wallet_n: Option<u32>,
    pub dev_wallet_label: Option<String>,
    pub dev_wallet_pubkey: Option<String>,
}

/// Live or recently finished legacy wallet migration/import job shown as an Activity row
/// with a visual progress bar so navigating away or hitting Back never stops the import.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LegacyMigrationJob {
    pub id: String,
    pub account_id: String,
    pub source_id: String,
    pub source_label: String,
    /// `"running"` | `"waiting"` | `"paused"` | `"done"` | `"error"`
    pub phase: String,
    pub title: String,
    pub detail: String,
    pub swept_items: usize,
    pub total_items: usize,
    pub txs_sent: usize,
    pub pending_retry_items: usize,
    pub percent: Option<u8>,
    pub updated_at_ms: i64,
}

/// Real in-flight background sync indicators projected onto `WalletSnapshot`.
/// Driven strictly by atomic RAII guards in `AppServices` (never fake timers).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SyncIndicators {
    pub syncing_balance: bool,
    pub syncing_activity: bool,
    pub syncing_profile: bool,
    pub syncing_items: bool,
    pub syncing_coins: bool,
    pub balance_known: bool,
}

impl SyncIndicators {
    pub fn any_syncing(&self) -> bool {
        self.syncing_balance
            || self.syncing_activity
            || self.syncing_profile
            || self.syncing_items
            || self.syncing_coins
    }
}

/// RAII guard for tracked background sync indicators; always decrements and notifies UI on drop.
pub struct SyncScopeGuard {
    balance: Option<Arc<std::sync::atomic::AtomicUsize>>,
    activity: Option<Arc<std::sync::atomic::AtomicUsize>>,
    profile: Option<Arc<std::sync::atomic::AtomicUsize>>,
    items: Option<Arc<std::sync::atomic::AtomicUsize>>,
    coins: Option<Arc<std::sync::atomic::AtomicUsize>>,
    patch_tx: watch::Sender<u64>,
}

impl Drop for SyncScopeGuard {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering;
        if let Some(ref c) = self.balance { c.fetch_sub(1, Ordering::AcqRel); }
        if let Some(ref c) = self.activity { c.fetch_sub(1, Ordering::AcqRel); }
        if let Some(ref c) = self.profile { c.fetch_sub(1, Ordering::AcqRel); }
        if let Some(ref c) = self.items { c.fetch_sub(1, Ordering::AcqRel); }
        if let Some(ref c) = self.coins { c.fetch_sub(1, Ordering::AcqRel); }
        let next = self.patch_tx.borrow().wrapping_add(1);
        let _ = self.patch_tx.send(next);
    }
}

#[derive(Clone, Debug, Default, Eq)]
pub struct WalletSnapshot {
    pub balance: BalanceSummary,
    pub items: Arc<Vec<ItemCardRow>>,
    pub items_total: u64,
    pub item_art: Arc<HashMap<String, Arc<str>>>,
    pub item_meta: Arc<HashMap<String, ItemDisplayMeta>>,
    pub bnt_assets: Arc<Vec<crate::bnt_native::SnapshotBntAsset>>,
    pub held_coins: HeldCoins,
    pub activity: Arc<Vec<ActivityRow>>,
    pub activity_meta: Arc<HashMap<String, ActivityDisplayMeta>>,
    pub activity_total: u64,
    pub activity_next_cursor: Option<(i64, String)>,
    pub migration_jobs: Arc<Vec<LegacyMigrationJob>>,
    pub own_profile: Option<AccountProfileView>,
    pub vault_accounts: Arc<Vec<VaultAccountRow>>,
    pub bridge_online: bool,
    pub bridge_http_url: String,
    pub bridge_https_url: String,
    pub engine_phase: u64,
    pub engine_generation: u64,
    pub sync: SyncIndicators,
}

impl PartialEq for WalletSnapshot {
    fn eq(&self, other: &Self) -> bool {
        self.balance == other.balance
            && self.items_total == other.items_total
            && self.held_coins == other.held_coins
            && self.activity_total == other.activity_total
            && self.activity_next_cursor == other.activity_next_cursor
            && self.own_profile == other.own_profile
            && self.bridge_online == other.bridge_online
            && self.bridge_http_url == other.bridge_http_url
            && self.bridge_https_url == other.bridge_https_url
            && self.engine_phase == other.engine_phase
            && self.engine_generation == other.engine_generation
            && self.sync == other.sync
            && (Arc::ptr_eq(&self.items, &other.items) || self.items == other.items)
            && (Arc::ptr_eq(&self.item_art, &other.item_art) || self.item_art == other.item_art)
            && (Arc::ptr_eq(&self.item_meta, &other.item_meta) || self.item_meta == other.item_meta)
            && (Arc::ptr_eq(&self.bnt_assets, &other.bnt_assets) || self.bnt_assets == other.bnt_assets)
            && (Arc::ptr_eq(&self.activity, &other.activity) || self.activity == other.activity)
            && (Arc::ptr_eq(&self.activity_meta, &other.activity_meta)
                || self.activity_meta == other.activity_meta)
            && (Arc::ptr_eq(&self.migration_jobs, &other.migration_jobs)
                || self.migration_jobs == other.migration_jobs)
            && (Arc::ptr_eq(&self.vault_accounts, &other.vault_accounts)
                || self.vault_accounts == other.vault_accounts)
    }
}

/// Spendable base units held per non-BSV coin, read from the shared TS
/// coin-wallet durable records (`handcash.{coin}.v1:wallet:…` and `handcash.arcUsd.v1:wallet:…`).
/// UTXO coins are 8 decimals; `arc_usd` is 6-decimal USDC atoms. Read-only display.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HeldCoins {
    pub ltc: u64,
    pub bch: u64,
    pub btc: u64,
    pub doge: u64,
    pub arc_usd: u64,
}

impl HeldCoins {
    /// Units for a non-BSV coin; `None` for BSV.
    pub fn units(&self, coin: MarketCoin) -> Option<u64> {
        match coin {
            MarketCoin::Ltc => Some(self.ltc),
            MarketCoin::Bch => Some(self.bch),
            MarketCoin::Btc => Some(self.btc),
            MarketCoin::Doge => Some(self.doge),
            MarketCoin::ArcUsd => Some(self.arc_usd),
            MarketCoin::Bsv | MarketCoin::Sol => None,
        }
    }

    pub fn any_held(&self) -> bool {
        self.ltc > 0 || self.bch > 0 || self.btc > 0 || self.doge > 0 || self.arc_usd > 0
    }
}

/// Parse spendable 6-decimal atoms from a serialized TS `ArcUsdStore` (`{"spendable":"..."}`).
pub fn arc_usd_spendable_atoms(raw: &str) -> u64 {
    let Ok(v) = serde_json::from_str::<Value>(raw) else {
        return 0;
    };
    match v.get("spendable") {
        Some(Value::String(s)) => s.trim().parse::<u64>().unwrap_or(0),
        Some(n) => n.as_u64().unwrap_or(0),
        None => 0,
    }
}

/// Spendable units of a serialized TS `CoinState`, mirroring `coinWallet.ts` `balanceOf`:
/// skip coins spent by any payment; count `received` coins only when proven, `claim`
/// coins always, and change coins once their payment is `sent`.
pub fn coin_spendable_units(raw: &str) -> u64 {
    let Ok(state) = serde_json::from_str::<Value>(raw) else {
        return 0;
    };
    let payments = state.get("payments").and_then(Value::as_object);
    let spent: HashSet<&str> = payments
        .into_iter()
        .flat_map(|p| p.values())
        .filter(|p| {
            !matches!(
                p.get("status").and_then(Value::as_str),
                Some("failed" | "rejected" | "void")
            )
        })
        .filter_map(|p| p.get("inputs").and_then(Value::as_array))
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let Some(coins) = state.get("coins").and_then(Value::as_object) else {
        return 0;
    };
    let mut total: u64 = 0;
    for (key, coin) in coins {
        if spent.contains(key.as_str()) {
            continue;
        }
        let ready = match coin.get("source").and_then(Value::as_str) {
            Some("received") => coin.get("proven").and_then(Value::as_bool) == Some(true),
            Some("claim") => true,
            _ => {
                let txid = key.split(':').next().unwrap_or_default();
                payments
                    .and_then(|p| p.get(txid))
                    .and_then(|p| p.get("status"))
                    .and_then(Value::as_str)
                    == Some("sent")
            }
        };
        if !ready {
            continue;
        }
        let units = match coin.get("litoshi") {
            Some(Value::String(s)) => s.trim().parse::<u64>().unwrap_or(0),
            Some(v) => v.as_u64().unwrap_or(0),
            None => 0,
        };
        total = total.saturating_add(units);
    }
    total
}

/// Full decimal amount with trailing zeros trimmed (TS `formatCoin`).
pub fn format_coin(units: u64, decimals: u32) -> String {
    let scale = 10u64.pow(decimals);
    let whole = units / scale;
    let frac = format!("{:0width$}", units % scale, width = decimals as usize);
    let frac = frac.trim_end_matches('0');
    if frac.is_empty() {
        whole.to_string()
    } else {
        format!("{whole}.{frac}")
    }
}

/// Four significant digits, no grouping, trailing zeros dropped (TS `formatCoinShort`).
pub fn format_coin_short(units: u64, decimals: u32) -> String {
    if units == 0 {
        return "0".to_string();
    }
    let value = units as f64 / 10f64.powi(decimals as i32);
    let magnitude = value.abs().log10().floor() as i32;
    let places = (3 - magnitude).max(0) as usize;
    let s = format!("{value:.places$}");
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        s
    }
}

/// Normalised key for the shared `handcash.itemArt.v1` cache (TS `originArtKey`):
/// lowercase, with a trailing `.N` vout separator rewritten to `_N`.
pub fn origin_art_key(origin: &str) -> String {
    let o = origin.trim().to_ascii_lowercase();
    if let Some((txid, vout)) = o.rsplit_once('.') {
        if !vout.is_empty() && vout.bytes().all(|b| b.is_ascii_digit()) {
            return format!("{txid}_{vout}");
        }
    }
    o
}

fn is_bare_item_name(item: &ItemCardRow) -> bool {
    let n = item.name.trim();
    n.is_empty()
        || n.starts_with(&format!("{} #", item.basket))
        || n.starts_with("out-")
        || (n.len() >= 12 && n.contains('…'))
        || n.eq_ignore_ascii_case("Migrated collectable")
        || n.eq_ignore_ascii_case("Market item to buyer")
        || n.eq_ignore_ascii_case("Imported collectable")
        || n.eq_ignore_ascii_case("HandCash collectable")
}

fn is_valid_origin_key(origin_key: &str) -> bool {
    let Some((txid, vout)) = origin_key.rsplit_once('_') else {
        return false;
    };
    txid.len() == 64
        && txid.bytes().all(|b| b.is_ascii_hexdigit())
        && !vout.is_empty()
        && vout.bytes().all(|b| b.is_ascii_digit())
}

/// Enrich `items` and `item_meta` from the shared TS `handcash.inscriptionResolution.v1` cache
/// (keyed by outpoint `txid.vout` or origin `txid_vout`). Skips placeholder self-origin entries.
pub fn apply_inscription_resolutions(
    raw: &str,
    items: &mut [ItemCardRow],
    item_meta: &mut HashMap<String, ItemDisplayMeta>,
) {
    let Ok(Value::Object(cache)) = serde_json::from_str::<Value>(raw) else {
        return;
    };
    apply_inscription_resolutions_map(&cache, items, item_meta);
}

fn apply_inscription_resolutions_map(
    cache: &serde_json::Map<String, Value>,
    items: &mut [ItemCardRow],
    item_meta: &mut HashMap<String, ItemDisplayMeta>,
) {
    for item in items.iter_mut() {
        let out_dot = item.outpoint.trim().to_ascii_lowercase().replace('_', ".");
        let out_us = origin_art_key(&item.outpoint);
        let orig_dot = item
            .origin_outpoint
            .trim()
            .to_ascii_lowercase()
            .replace('_', ".");
        let orig_us = origin_art_key(&item.origin_outpoint);
        let hit = [&item.outpoint, &out_dot, &out_us, &item.origin_outpoint, &orig_dot, &orig_us]
            .into_iter()
            .filter(|k| !k.trim().is_empty())
            .find_map(|k| cache.get(k.as_str()).and_then(Value::as_object));
        let Some(rec) = hit else {
            continue;
        };
        let rec_origin = rec
            .get("origin")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let rec_mime = rec
            .get("mimeType")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let has_traits = rec
            .get("traits")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());
        // Skip GorillaPool unindexed self-origin placeholders (TS `isPlaceholderResolution`),
        // but never drop records that carry issuer, signer, app, collection, name, or content.
        let has_meta_fields = rec.get("name").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty())
            || rec.get("issuer").or_else(|| rec.get("issuerKey")).or_else(|| rec.get("issuerIdentityKey")).and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty())
            || rec.get("signer").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty())
            || rec.get("app").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty())
            || rec.get("collectionId").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty())
            || rec.get("bapId").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty())
            || rec.get("content").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty());
        if let Some(ro) = rec_origin {
            if origin_art_key(ro) == out_us && rec_mime.is_none() && !has_traits && !has_meta_fields {
                continue;
            }
            if origin_art_key(&item.origin_outpoint) == out_us && origin_art_key(ro) != out_us {
                item.origin_outpoint = ro.replace('_', ".");
            }
        }
        if let Some(m) = rec_mime {
            if item.mime.is_empty() || item.mime == "application/octet-stream" {
                item.mime = m.to_string();
            }
        }
        if let Some(name) = rec
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if is_bare_item_name(item) {
                item.name = name.to_string();
            }
        }
        let entry = item_meta.entry(item.outpoint.clone()).or_default();
        if entry.app.is_none() {
            entry.app = rec
                .get("app")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
        }
        if entry.collection_id.is_none() {
            entry.collection_id = rec
                .get("collectionId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
        }
        if item.issuer_key.is_none() {
            if let Some(iss) = rec
                .get("issuer")
                .or_else(|| rec.get("issuerKey"))
                .or_else(|| rec.get("issuerIdentityKey"))
                .and_then(Value::as_str)
                .and_then(normalize_issuer_identity_key)
            {
                item.issuer_key = Some(iss);
            }
        }
        if entry.signer.is_none() {
            entry.signer = rec
                .get("signer")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
        }
        if entry.media_origin.is_none() {
            entry.media_origin = rec
                .get("content")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(origin_art_key)
                .filter(|k| is_valid_origin_key(k));
        }
        if entry.content.is_none() {
            entry.content = rec
                .get("content")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
        }
        if entry.item_type.is_none() {
            entry.item_type = rec
                .get("type")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
        }
        if entry.sub_type.is_none() {
            entry.sub_type = rec
                .get("subType")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
        }
        if entry.bap_id.is_none() {
            entry.bap_id = rec
                .get("bapId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
        }
        if rec.get("issuerAttested").and_then(Value::as_bool) == Some(true) {
            entry.issuer_attested = true;
        }
        if entry.traits.is_empty() {
            if let Some(arr) = rec.get("traits").and_then(Value::as_array) {
                for t in arr {
                    let name = t.get("name").and_then(Value::as_str).map(str::trim).unwrap_or("");
                    let val = t.get("value").and_then(Value::as_str).map(str::trim).unwrap_or("");
                    if !name.is_empty() && !val.is_empty() {
                        entry.traits.push((name.to_string(), val.to_string()));
                    }
                }
            }
        }
        if let Some(arr) = rec.get("extras").and_then(Value::as_array) {
            let fill_extras = entry.extras.is_empty();
            for t in arr {
                let name = t.get("name").and_then(Value::as_str).map(str::trim).unwrap_or("");
                let val = t.get("value").and_then(Value::as_str).map(str::trim).unwrap_or("");
                if name.is_empty() || val.is_empty() {
                    continue;
                }
                if item.issuer_key.is_none() && (name.eq_ignore_ascii_case("issuer") || name.eq_ignore_ascii_case("issuerKey")) {
                    if let Some(iss) = normalize_issuer_identity_key(val) {
                        item.issuer_key = Some(iss);
                    }
                }
                if entry.bap_id.is_none() && name.eq_ignore_ascii_case("bapId") {
                    if let Some(bid) = normalize_bap_id(val) {
                        entry.bap_id = Some(bid);
                    }
                }
                if fill_extras {
                    entry.extras.push((name.to_string(), val.to_string()));
                }
            }
        }
    }
}

fn detect_raw_image_mime(bytes: &[u8], mime_hint: Option<&str>) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        let trimmed = text.trim_start();
        if trimmed.starts_with("<svg") || (trimmed.starts_with("<?xml") && trimmed.contains("<svg")) {
            return Some("image/svg+xml");
        }
    }
    if let Some(hint) = mime_hint {
        match hint.trim().to_ascii_lowercase().as_str() {
            "image/png" => return Some("image/png"),
            "image/jpeg" | "image/jpg" => return Some("image/jpeg"),
            "image/gif" => return Some("image/gif"),
            "image/webp" => return Some("image/webp"),
            "image/svg+xml" => return Some("image/svg+xml"),
            "image/avif" => return Some("image/avif"),
            _ => {}
        }
    }
    None
}

/// Decode an engine `art_blob_hash` blob into a bounded `data:image/*` or `data:model/gltf*` URI.
/// Accepts both full locking scripts carrying an `ord` envelope and raw image/GLB bytes
/// persisted by internalization, recovery, or `mark_item_proven_brc150`.
fn decode_engine_art_blob(bytes: &[u8], mime_hint: Option<&str>) -> Option<String> {
    if let Some(ord) = parse_ord_envelope(bytes) {
        let ct_low = ord.content_type.trim().to_ascii_lowercase();
        let base_ct = ct_low.split(';').next().unwrap_or("").trim();
        if base_ct.starts_with("image/") && !ord.body.is_empty() && ord.body.len() <= 1_048_576 {
            let b64 = base64::engine::general_purpose::STANDARD.encode(&ord.body);
            return Some(format!("data:{};base64,{b64}", ord.content_type));
        }
        if !ord.body.is_empty() && ord.body.len() <= crate::bnt_native::BNT_MAX_CONTENT_BYTES {
            if base_ct == "model/gltf-binary" && ord.body.starts_with(b"glTF") {
                let b64 = base64::engine::general_purpose::STANDARD.encode(&ord.body);
                return Some(format!("data:model/gltf-binary;base64,{b64}"));
            }
            if base_ct == "model/gltf+json" {
                let b64 = base64::engine::general_purpose::STANDARD.encode(&ord.body);
                return Some(format!("data:model/gltf+json;base64,{b64}"));
            }
        }
        return None;
    }
    if bytes.is_empty() || bytes.len() > crate::bnt_native::BNT_MAX_CONTENT_BYTES {
        return None;
    }
    let hint_low = mime_hint
        .map(|h| h.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let hint_base = hint_low.split(';').next().unwrap_or("").trim();
    if bytes.starts_with(b"glTF") && (hint_base.is_empty() || hint_base == "model/gltf-binary") {
        let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
        return Some(format!("data:model/gltf-binary;base64,{b64}"));
    }
    if hint_base == "model/gltf+json" {
        let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
        return Some(format!("data:model/gltf+json;base64,{b64}"));
    }
    if bytes.len() > 1_048_576 {
        return None;
    }
    let mime = detect_raw_image_mime(bytes, mime_hint)?;
    let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
    Some(format!("data:{mime};base64,{b64}"))
}

/// Fill `item_art` (keyed by outpoint) for items missing art from the shared
/// `handcash.itemArt.v1` cache (`{ originKey: { mime, b64 } }`), checking derivative
/// `media_origin`, `origin_outpoint`, and `outpoint`. Only `image/*` entries.
pub fn fill_item_art_from_cache_with_meta(
    raw: &str,
    items: &[ItemCardRow],
    item_meta: &HashMap<String, ItemDisplayMeta>,
    item_art: &mut HashMap<String, Arc<str>>,
) {
    let Ok(cache) = serde_json::from_str::<Value>(raw) else {
        return;
    };
    let Some(cache) = cache.as_object() else {
        return;
    };
    fill_item_art_from_cache_map(cache, items, item_meta, item_art);
}

fn fill_item_art_from_cache_map(
    cache: &serde_json::Map<String, Value>,
    items: &[ItemCardRow],
    item_meta: &HashMap<String, ItemDisplayMeta>,
    item_art: &mut HashMap<String, Arc<str>>,
) {
    let mut shared_by_origin: HashMap<String, Arc<str>> = HashMap::new();
    for item in items {
        // A fallback URL must not mask the locally derived inscription bytes.
        if item_art.get(&item.outpoint).is_some_and(|src| src.starts_with("data:")) {
            continue;
        }
        let media_orig = item_meta
            .get(&item.outpoint)
            .and_then(|m| m.media_origin.as_deref())
            .unwrap_or("");
        let hit = [media_orig, item.origin_outpoint.as_str(), item.outpoint.as_str()]
            .into_iter()
            .filter(|o| !o.trim().is_empty())
            .find_map(|o| {
                let k = origin_art_key(o);
                cache.get(&k).map(|entry| (k, entry))
            });
        let Some((origin_k, entry)) = hit else {
            continue;
        };
        if let Some(shared) = shared_by_origin.get(&origin_k) {
            item_art.insert(item.outpoint.clone(), Arc::clone(shared));
            continue;
        }
        let mime = entry
            .get("mime")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let b64 = entry.get("b64").and_then(Value::as_str).unwrap_or_default();
        if mime.to_ascii_lowercase().starts_with("image/") && !b64.is_empty() {
            let uri: Arc<str> = Arc::from(format!("data:{mime};base64,{b64}"));
            shared_by_origin.insert(origin_k, Arc::clone(&uri));
            item_art.insert(item.outpoint.clone(), uri);
        }
    }
}

/// Fill `item_art` (keyed by outpoint) for items missing art from the shared
/// `handcash.itemArt.v1` cache (`{ originKey: { mime, b64 } }`). Only `image/*` entries.
pub fn fill_item_art_from_cache(
    raw: &str,
    items: &[ItemCardRow],
    item_art: &mut HashMap<String, Arc<str>>,
) {
    fill_item_art_from_cache_with_meta(raw, items, &HashMap::new(), item_art);
}

/// Extract an inscribed `image/*` payload directly from a transaction's locking script
/// (`raw_tx` or `beef` bytes), using zero external image-hosting services.
pub fn extract_ord_image_from_tx_source(
    kind: &str,
    bytes: &[u8],
    txid: &str,
    vout: u32,
) -> Option<(String, Vec<u8>)> {
    let txid_low = txid.trim().to_ascii_lowercase();
    let tx: Transaction = if kind == "beef" {
        if let Ok(beef) = Beef::from_bytes(bytes) {
            beef.txs
                .get(&txid_low)
                .and_then(|bt| bt.tx.clone())
                .or_else(|| {
                    beef.txs
                        .values()
                        .find_map(|bt| bt.tx.as_ref().filter(|t| t.txid_hex().is_ok_and(|id| id.eq_ignore_ascii_case(&txid_low))).cloned())
                })?
        } else {
            Transaction::from_bytes(bytes).ok()?
        }
    } else {
        Transaction::from_bytes(bytes).ok()?
    };
    let out = tx.outputs.get(vout as usize)?;
    let ord = parse_ord_envelope(&out.locking_script)?;
    let base_ct = ord
        .content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if !base_ct.starts_with("image/") || ord.body.is_empty() || ord.body.len() > 1_048_576 {
        return None;
    }
    Some((base_ct, ord.body))
}

/// Format an integer token amount string with `dec` decimals and optional symbol
/// (e.g. `"100000"`, `dec=2`, `Some("REF")` -> `"1,000 REF"`).
pub fn format_token_amount_str(raw_amt: &str, dec: u32, symbol: Option<&str>) -> String {
    let digits: String = raw_amt.trim().chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return symbol.map(ToString::to_string).unwrap_or_default();
    }
    let d = (dec as usize).min(18);
    let (int_part, frac_part) = if d == 0 {
        (digits.trim_start_matches('0').to_string(), String::new())
    } else if digits.len() <= d {
        let padded = format!("{}{digits}", "0".repeat(d - digits.len()));
        ("0".to_string(), padded.trim_end_matches('0').to_string())
    } else {
        let split = digits.len() - d;
        (
            digits[..split].trim_start_matches('0').to_string(),
            digits[split..].trim_end_matches('0').to_string(),
        )
    };
    let int_clean = if int_part.is_empty() { "0" } else { int_part.as_str() };
    // Add thousands commas to integer part.
    let mut grouped = String::with_capacity(int_clean.len() + int_clean.len() / 3);
    let rem = int_clean.len() % 3;
    for (i, ch) in int_clean.chars().enumerate() {
        if i > 0 && (i == rem || (i > rem && (i - rem) % 3 == 0)) {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    let num = if frac_part.is_empty() {
        grouped
    } else {
        format!("{grouped}.{frac_part}")
    };
    match symbol.map(str::trim).filter(|s| !s.is_empty()) {
        Some(sym) => format!("{num} {sym}"),
        None => num,
    }
}

/// Look up cached inscription resolution (`origin`, `name`, `app`, `media_origin`)
/// from `handcash.inscriptionResolution.v1` by outpoint or origin (normalizing `.` / `_`).
fn lookup_inscription_meta(
    cache: Option<&serde_json::Map<String, Value>>,
    outpoint: Option<&str>,
    origin: Option<&str>,
) -> (Option<String>, Option<String>, Option<String>, Option<String>) {
    let Some(cache) = cache else {
        return (None, None, None, None);
    };
    let mut keys: Vec<String> = Vec::with_capacity(6);
    for raw in [outpoint, origin].into_iter().flatten() {
        let t = raw.trim();
        if t.is_empty() {
            continue;
        }
        keys.push(t.to_string());
        keys.push(t.to_ascii_lowercase().replace('_', "."));
        keys.push(origin_art_key(t));
    }
    let Some(rec) = keys
        .iter()
        .find_map(|k| cache.get(k.as_str()).and_then(Value::as_object))
    else {
        return (None, None, None, None);
    };
    let rec_origin = rec
        .get("origin")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let rec_name = rec
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("collectable"))
        .map(ToString::to_string);
    let rec_app = rec
        .get("app")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let rec_media = rec
        .get("content")
        .or_else(|| rec.get("mediaOrigin"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    (rec_origin, rec_name, rec_app, rec_media)
}

/// Resolve an activity item/token image across explicit URL, local snapshot art map,
/// in-memory art cache, and durable `handcash.itemArt.v1` (inscribed tx data only).
fn resolve_activity_image(
    explicit: Option<&str>,
    candidate_keys: &[Option<&str>],
    art_by_key: &HashMap<String, Arc<str>>,
    mem_art: Option<&HashMap<String, Option<Arc<str>>>>,
    durable_art: Option<&serde_json::Map<String, Value>>,
    _chain: &str,
) -> Option<String> {
    if let Some(url) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(url.to_string());
    }
    for raw in candidate_keys.iter().filter_map(|k| *k) {
        let trimmed = raw.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("data:")
            || lower.starts_with("https://")
            || lower.starts_with("http://")
        {
            return Some(trimmed.to_string());
        }
    }
    let norm_keys: Vec<String> = candidate_keys
        .iter()
        .filter_map(|k| *k)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(origin_art_key)
        .collect();
    // 1. Local snapshot art map (already includes engine blob data URIs).
    for k in &norm_keys {
        if let Some(uri) = art_by_key.get(k) {
            return Some(uri.to_string());
        }
    }
    // 2. Session memory art cache.
    if let Some(mem) = mem_art {
        for k in &norm_keys {
            if let Some(Some(uri)) = mem.get(k) {
                return Some(uri.to_string());
            }
        }
    }
    // 3. Durable `handcash.itemArt.v1` cache.
    if let Some(cache) = durable_art {
        for k in &norm_keys {
            if let Some(entry) = cache.get(k) {
                let mime = entry.get("mime").and_then(Value::as_str).unwrap_or_default();
                let b64 = entry.get("b64").and_then(Value::as_str).unwrap_or_default();
                if mime.to_ascii_lowercase().starts_with("image/") && !b64.is_empty() {
                    return Some(format!("data:{mime};base64,{b64}"));
                }
            }
        }
    }
    None
}

/// True when an inscription origin is an in-flight placeholder (`<txid>_pending`).
fn is_pending_origin_placeholder(raw: Option<&str>) -> bool {
    raw.is_some_and(|s| s.trim().to_ascii_lowercase().ends_with("_pending"))
}

fn asset_real_keys(a: &ActivityAssetDetail) -> Vec<String> {
    let mut keys = Vec::new();
    if let Some(ref tid) = a.token_id {
        let t = tid.trim().to_ascii_lowercase();
        if !t.is_empty() {
            keys.push(format!("tok:{t}"));
        }
    }
    if let Some(ref o) = a.origin {
        if !is_pending_origin_placeholder(Some(o)) {
            let k = origin_art_key(o);
            if !k.is_empty() {
                keys.push(k);
            }
        }
    }
    if let Some(ref op) = a.outpoint {
        if !is_pending_origin_placeholder(Some(op)) {
            let k = origin_art_key(op);
            if !k.is_empty() && !keys.contains(&k) {
                keys.push(k);
            }
        }
    }
    keys
}

fn merge_asset_detail(dst: &mut ActivityAssetDetail, src: ActivityAssetDetail) {
    if dst.name.trim().is_empty() || dst.name.eq_ignore_ascii_case("collectable") {
        if !src.name.trim().is_empty() && !src.name.eq_ignore_ascii_case("collectable") {
            dst.name = src.name;
        }
    }
    if dst.outpoint.is_none() || is_pending_origin_placeholder(dst.outpoint.as_deref()) {
        if src.outpoint.is_some() && !is_pending_origin_placeholder(src.outpoint.as_deref()) {
            dst.outpoint = src.outpoint;
        }
    }
    if dst.origin.is_none() || is_pending_origin_placeholder(dst.origin.as_deref()) {
        if src.origin.is_some() && !is_pending_origin_placeholder(src.origin.as_deref()) {
            dst.origin = src.origin;
        }
    }
    let upgrade_img = src.image.as_deref().is_some_and(|u| u.starts_with("data:"))
        && dst.image.as_deref().is_none_or(|u| !u.starts_with("data:"));
    if dst.image.is_none() || upgrade_img {
        dst.image = src.image;
    }
    if dst.app.is_none() {
        dst.app = src.app;
    }
    dst.proven |= src.proven;
    if dst.role.as_deref() == Some("spent") && src.role.as_deref().is_some_and(|r| r != "spent") {
        dst.role = src.role;
    }
}

/// Mirror TS `activityRecords.ts` `distinctAssetGroups`: deduplicate non-token collectable
/// legs belonging to the same item (shared origin/outpoint across legs, `_pending` placeholders,
/// or a purchase + receive leg pair naming the same single item) and recompute `batch_count`.
fn dedup_item_assets(meta: &mut ActivityDisplayMeta) {
    if meta.is_token || !meta.is_item {
        return;
    }
    let mut deduped: Vec<ActivityAssetDetail> = Vec::with_capacity(meta.assets.len());
    for incoming in std::mem::take(&mut meta.assets) {
        let inc_keys = asset_real_keys(&incoming);
        let inc_pending = is_pending_origin_placeholder(incoming.origin.as_deref())
            && incoming.outpoint.is_none();
        let inc_generic_name = incoming.name.trim().is_empty()
            || incoming.name.eq_ignore_ascii_case("collectable");
        // 1. Match by any shared normalized key (origin or outpoint, including cross-field).
        let mut target_idx = if !inc_keys.is_empty() {
            deduped.iter().position(|existing| {
                let ex_keys = asset_real_keys(existing);
                inc_keys.iter().any(|k| ex_keys.iter().any(|ek| ek == k))
            })
        } else {
            None
        };
        // 2. Fold keyless / `_pending` placeholder legs into an existing real item leg.
        if target_idx.is_none() && (inc_keys.is_empty() || inc_pending) && !deduped.is_empty() {
            target_idx = deduped
                .iter()
                .position(|ex| !inc_generic_name && ex.name.eq_ignore_ascii_case(&incoming.name))
                .or(Some(0));
        }
        // 3. Fold purchase + receive legs of one item where one has only origin and the other has
        //    only the newly created tip outpoint (same non-generic item name or placeholder).
        if target_idx.is_none() && !inc_generic_name {
            target_idx = deduped.iter().position(|ex| {
                ex.name.eq_ignore_ascii_case(&incoming.name)
                    && ((ex.origin.is_some() && incoming.origin.is_none())
                        || (ex.origin.is_none() && incoming.origin.is_some())
                        || (ex.outpoint.is_some() && incoming.outpoint.is_none())
                        || (ex.outpoint.is_none() && incoming.outpoint.is_some())
                        || is_pending_origin_placeholder(ex.origin.as_deref()))
            });
        }
        // 4. If an earlier placeholder leg had no real keys, merge incoming into it.
        if target_idx.is_none() {
            target_idx = deduped.iter().position(|ex| {
                let ex_keys = asset_real_keys(ex);
                ex_keys.is_empty()
                    && (ex.name.eq_ignore_ascii_case("collectable")
                        || ex.name.eq_ignore_ascii_case(&incoming.name))
            });
        }
        if let Some(idx) = target_idx {
            merge_asset_detail(&mut deduped[idx], incoming);
        } else {
            deduped.push(incoming);
        }
    }
    // Drop trailing duplicate keys if two groups became linked after merging.
    let mut merged: Vec<ActivityAssetDetail> = Vec::with_capacity(deduped.len());
    for item in deduped {
        let keys = asset_real_keys(&item);
        if let Some(idx) = merged.iter().position(|ex| {
            let ex_keys = asset_real_keys(ex);
            !keys.is_empty() && keys.iter().any(|k| ex_keys.iter().any(|ek| ek == k))
        }) {
            merge_asset_detail(&mut merged[idx], item);
        } else {
            merged.push(item);
        }
    }
    meta.assets = merged;
    meta.batch_count = meta.assets.len().max(1) as u32;
    meta.stack_images.clear();
    if let Some(first) = meta.assets.first() {
        if meta.item_name.is_none()
            || meta.item_name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case("collectable"))
        {
            if !first.name.eq_ignore_ascii_case("collectable") {
                meta.item_name = Some(first.name.clone());
            }
        }
        if meta.item_origin.is_none() || is_pending_origin_placeholder(meta.item_origin.as_deref()) {
            if first.origin.is_some() {
                meta.item_origin = first.origin.clone();
            }
        }
        if meta.item_outpoint.is_none() {
            meta.item_outpoint = first.outpoint.clone();
        }
        let upgrade_img = first.image.as_deref().is_some_and(|u| u.starts_with("data:"))
            && meta.item_image.as_deref().is_none_or(|u| !u.starts_with("data:"));
        if meta.item_image.is_none() || upgrade_img {
            meta.item_image = first.image.clone();
        }
        meta.item_proven |= first.proven;
    }
    for a in meta.assets.iter().skip(1) {
        if meta.stack_images.len() >= 2 {
            break;
        }
        if let Some(ref img) = a.image {
            if meta.item_image.as_deref() != Some(img.as_str())
                && !meta.stack_images.iter().any(|u| u == img)
            {
                meta.stack_images.push(img.clone());
            }
        }
    }
}

fn is_generic_activity_title(title: &str) -> bool {
    let t = title.trim();
    if t.is_empty() {
        return true;
    }
    let low = t.to_ascii_lowercase();
    matches!(
        low.as_str(),
        "tx" | "payment" | "collectable" | "sent bsv" | "received bsv"
            | "sent coins" | "received coins" | "activity"
            | "wallet action" | "import 1sat ordinal" | "sent collectable" | "received collectable"
    ) || low.starts_with("migrate ordinal ")
        || (low.starts_with("migrate ") && low.contains(" ordinal"))
}

/// Mirror TS `activityRecords.ts` `seriesOf` + `pluralOf`: if all named collectables
/// in a batch share a series prefix (e.g. `"Pixel Fox #1"`, `"Pixel Fox #2"`), return
/// the pluralized series name (`"Pixel Foxes"`).
fn series_batch_label(names: &[String]) -> Option<String> {
    let mut shared: Option<String> = None;
    for raw in names {
        let t = raw.trim();
        if t.is_empty() || t.eq_ignore_ascii_case("collectable") {
            return None;
        }
        // Strip trailing edition marker: `#123`, ` 12`, `_003`, `-4`.
        let mut end = t.len();
        let bytes = t.as_bytes();
        while end > 0 && (bytes[end - 1].is_ascii_digit() || bytes[end - 1] == b',') {
            end -= 1;
        }
        if end < t.len() {
            if end > 0 && bytes[end - 1] == b'#' {
                end -= 1;
            }
            while end > 0 && matches!(bytes[end - 1], b' ' | b'.' | b'_' | b'-') {
                end -= 1;
            }
        }
        let series = t[..end].trim();
        if series.is_empty() {
            return None;
        }
        match &shared {
            None => shared = Some(series.to_string()),
            Some(prev) if prev.eq_ignore_ascii_case(series) => {}
            Some(_) => return None,
        }
    }
    let s = shared?;
    let low = s.to_ascii_lowercase();
    if low.ends_with('s') {
        Some(s)
    } else if low.ends_with('x') || low.ends_with('z') || low.ends_with("ch") || low.ends_with("sh") {
        Some(format!("{s}es"))
    } else if low.ends_with('y') && s.len() >= 2 && !matches!(low.as_bytes()[low.len() - 2], b'a' | b'e' | b'i' | b'o' | b'u') {
        Some(format!("{}ies", &s[..s.len() - 1]))
    } else {
        Some(format!("{s}s"))
    }
}

/// Parse a decrypted BRC-38 JSON document purely in memory into a read-only `WalletSnapshot`.
/// Never touches SQLite or activates any signing engine.
pub fn parse_brc38_readonly_snapshot(json: &str, _chain: &str) -> Result<WalletSnapshot, String> {
    let root: Value =
        serde_json::from_str(json).map_err(|e| format!("Invalid BRC-38 JSON: {e}"))?;
    let tables = root
        .get("tables")
        .and_then(Value::as_object)
        .ok_or_else(|| "BRC-38 document missing tables object".to_string())?;

    let mut baskets: HashMap<i64, String> = HashMap::new();
    if let Some(rows) = tables.get("outputBaskets").and_then(Value::as_array) {
        for row in rows {
            if let (Some(id), Some(name)) = (
                row.get("basketId").and_then(Value::as_i64),
                row.get("name").and_then(Value::as_str),
            ) {
                baskets.insert(id, name.to_string());
            }
        }
    }

    let mut output_tags: HashMap<i64, String> = HashMap::new();
    if let Some(rows) = tables.get("outputTags").and_then(Value::as_array) {
        for row in rows {
            let deleted = row.get("isDeleted").and_then(Value::as_bool).unwrap_or(false)
                || row.get("isDeleted").and_then(Value::as_i64) == Some(1);
            if deleted {
                continue;
            }
            if let (Some(id), Some(tag)) = (
                row.get("outputTagId").and_then(Value::as_i64),
                row.get("tag").and_then(Value::as_str),
            ) {
                let t = tag.trim();
                if !t.is_empty() {
                    output_tags.insert(id, t.to_string());
                }
            }
        }
    }
    let mut tags_by_output_id: HashMap<i64, Vec<String>> = HashMap::new();
    for map_key in ["outputTagMaps", "outputTagMap", "outputTagsMap"] {
        if let Some(rows) = tables.get(map_key).and_then(Value::as_array) {
            for row in rows {
                let deleted = row.get("isDeleted").and_then(Value::as_bool).unwrap_or(false)
                    || row.get("isDeleted").and_then(Value::as_i64) == Some(1);
                if deleted {
                    continue;
                }
                if let (Some(out_id), Some(tag_id)) = (
                    row.get("outputId").and_then(Value::as_i64),
                    row.get("outputTagId").and_then(Value::as_i64),
                ) {
                    if let Some(tag) = output_tags.get(&tag_id) {
                        let list = tags_by_output_id.entry(out_id).or_default();
                        if !list.iter().any(|existing| existing == tag) {
                            list.push(tag.clone());
                        }
                    }
                }
            }
        }
    }

    let mut proven_ids: HashSet<i64> = HashSet::new();
    if let Some(rows) = tables.get("provenTxs").and_then(Value::as_array) {
        for row in rows {
            if let Some(pid) = row.get("provenTxId").and_then(Value::as_i64) {
                proven_ids.insert(pid);
            }
        }
    }

    let mut txid_by_row_id: HashMap<i64, String> = HashMap::new();
    let mut tx_status_by_row_id: HashMap<i64, &'static str> = HashMap::new();
    let mut activity = Vec::new();
    if let Some(rows) = tables.get("transactions").and_then(Value::as_array) {
        for (idx, row) in rows.iter().enumerate() {
            let row_id = row.get("transactionId").and_then(Value::as_i64).unwrap_or(0);
            let Some(txid_raw) = row.get("txid").and_then(Value::as_str) else {
                continue;
            };
            let txid = txid_raw.trim().to_ascii_lowercase();
            if txid.is_empty() {
                continue;
            }
            let raw_status = row.get("status").and_then(Value::as_str).unwrap_or("unproven");
            let proven = row
                .get("provenTxId")
                .and_then(Value::as_i64)
                .is_some_and(|id| proven_ids.contains(&id));
            let status = if proven || raw_status == "completed" {
                "mined"
            } else if raw_status == "failed" || raw_status == "abandoned" || raw_status == "invalidated" || raw_status == "rejected" {
                "abandoned"
            } else {
                "signed"
            };
            if row_id > 0 {
                txid_by_row_id.insert(row_id, txid.clone());
                tx_status_by_row_id.insert(row_id, status);
            }
            let is_outgoing = row.get("isOutgoing").and_then(Value::as_bool).unwrap_or(false);
            let satoshis = row.get("satoshis").and_then(Value::as_i64).unwrap_or(0);
            let title = row
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let sort_ts_ms = handcash_storage::parse_timestamp_ms(
                row.get("created_at")
                    .or_else(|| row.get("createdAt"))
                    .or_else(|| row.get("updated_at"))
                    .or_else(|| row.get("updatedAt")),
            )
            .unwrap_or(0);
            activity.push((idx, ActivityRow {
                activity_id: format!("tx:{txid}"),
                txid: Some(txid),
                kind: "tx".into(),
                direction: if is_outgoing { "out".into() } else { "in".into() },
                satoshis,
                status: status.into(),
                title,
                counterparty: None,
                app_origin: None,
                sort_ts_ms,
            }));
        }
    }
    activity.sort_by_key(|(idx, a)| (std::cmp::Reverse(a.sort_ts_ms), std::cmp::Reverse(*idx)));
    let mut activity: Vec<ActivityRow> = activity.into_iter().map(|(_, a)| a).collect();
    let activity_total = activity.len() as u64;
    activity.truncate(100);

    let mut spendable_sats: u64 = 0;
    let mut pending_change_sats: u64 = 0;
    let mut spendable_utxo_count: u64 = 0;
    let mut seen_outpoints: HashSet<(String, u32)> = HashSet::new();
    let mut items: Vec<ItemCardRow> = Vec::new();
    let mut item_art: HashMap<String, Arc<str>> = HashMap::new();
    let mut item_meta: HashMap<String, ItemDisplayMeta> = HashMap::new();

    if let Some(rows) = tables.get("outputs").and_then(Value::as_array) {
        for (idx, row) in rows.iter().enumerate() {
            let spendable = row.get("spendable").and_then(Value::as_bool).unwrap_or(false)
                || row.get("spendable").and_then(Value::as_i64) == Some(1);
            let is_change = row.get("change").and_then(Value::as_bool).unwrap_or(false)
                || row.get("change").and_then(Value::as_i64) == Some(1);
            let spent_by = row
                .get("spentBy")
                .and_then(Value::as_i64)
                .filter(|&id| id > 0)
                .filter(|id| tx_status_by_row_id.get(id).copied() != Some("abandoned"));
            let tx_row_id = row.get("transactionId").and_then(Value::as_i64).unwrap_or(0);
            // Match brc38_import.rs: only live unconfirmed ('signed') change rows may be
            // counted when spendable=false and spentBy is absent. Default missing tx status
            // to 'abandoned' so orphaned/spent/quarantined rows never inflate displayed_sats.
            let creator_status = tx_status_by_row_id
                .get(&tx_row_id)
                .copied()
                .unwrap_or("abandoned");
            let is_pending_change = !spendable
                && is_change
                && spent_by.is_none()
                && creator_status == "signed";
            if (!spendable && !is_pending_change) || spent_by.is_some() {
                continue;
            }
            let Some(txid) = row
                .get("txid")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .or_else(|| txid_by_row_id.get(&tx_row_id).cloned())
            else {
                continue;
            };
            let vout = row.get("vout").and_then(Value::as_u64).unwrap_or(0) as u32;
            if !seen_outpoints.insert((txid.clone(), vout)) {
                continue;
            }
            let sats = row.get("satoshis").and_then(Value::as_u64).unwrap_or(0);
            let basket = row
                .get("basketId")
                .and_then(Value::as_i64)
                .and_then(|id| baskets.get(&id).cloned())
                .unwrap_or_else(|| "default".into());

            if basket == "default" {
                if spendable {
                    spendable_sats = spendable_sats.saturating_add(sats);
                    spendable_utxo_count += 1;
                } else {
                    pending_change_sats = pending_change_sats.saturating_add(sats);
                }
            } else if spendable && matches!(basket.as_str(), "1sat" | "bntft" | "bntnft") {
                let outpoint = format!("{txid}.{vout}");
                let mut origin_outpoint = outpoint.clone();
                let mut name = String::new();
                let mut mime = String::new();
                let mut issuer_key = None;

                if let Some(script_b64) = row.get("lockingScript").and_then(Value::as_str) {
                    if let Ok(script_bytes) = base64::engine::general_purpose::STANDARD.decode(script_b64.trim()) {
                        let tape = issuer_metadata_from_script(&script_bytes);
                        issuer_key = tape.issuer;
                        if let Some(bap) = tape.bap_id {
                            item_meta.entry(outpoint.clone()).or_default().bap_id = Some(bap);
                        }
                        if let Some(ord) = parse_ord_envelope(&script_bytes) {
                            if !ord.content_type.is_empty() {
                                mime = ord.content_type.clone();
                            }
                            if let Some(map_name) = ord
                                .map_fields
                                .get("name")
                                .or_else(|| ord.map_fields.get("subTypeData.name"))
                                .map(String::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                name = map_name.to_string();
                            }
                            let ct = ord.content_type.to_ascii_lowercase();
                            if ct.starts_with("image/") && !ord.body.is_empty() && ord.body.len() <= 262_144 {
                                let b64 = base64::engine::general_purpose::STANDARD.encode(&ord.body);
                                item_art.insert(
                                    outpoint.clone(),
                                    Arc::from(format!("data:{};base64,{b64}", ord.content_type)),
                                );
                            }
                        }
                    }
                }

                let mut ci_tags: Vec<String> = Vec::new();
                if let Some(ci) = row.get("customInstructions").and_then(Value::as_str) {
                    // Metadata-only on read-only backup projection: defer BRC-150 BEEF lineage checks.
                    let ex = extract_issuer_metadata_from_custom_instructions(ci);
                    if let Some(po) = ex.provenance_origin {
                        origin_outpoint = po;
                    }
                    if issuer_key.is_none() {
                        issuer_key = ex.issuer_key;
                    }
                    if ex.bap_id.is_some() || ex.signer.is_some() || ex.issuer_attested {
                        let entry = item_meta.entry(outpoint.clone()).or_default();
                        if ex.bap_id.is_some() {
                            entry.bap_id = ex.bap_id;
                        }
                        if ex.signer.is_some() {
                            entry.signer = ex.signer;
                        }
                        if ex.issuer_attested {
                            entry.issuer_attested = true;
                        }
                    }
                    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(ci) {
                        if name.is_empty() {
                            if let Some(n) = map
                                .get("name")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                name = n.to_string();
                            } else if let Some(inner) = map
                                .get("customInstructions")
                                .and_then(Value::as_str)
                            {
                                if let Ok(Value::Object(inner_map)) =
                                    serde_json::from_str::<Value>(inner)
                                {
                                    if let Some(n) = inner_map
                                        .get("name")
                                        .and_then(Value::as_str)
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                    {
                                        name = n.to_string();
                                    }
                                }
                            }
                        }
                        if mime.is_empty() {
                            if let Some(m) = map
                                .get("contentType")
                                .or_else(|| map.get("mimeType"))
                                .or_else(|| map.get("mime"))
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                mime = m.to_string();
                            }
                        }
                        if let Some(tags) = map.get("tags").and_then(Value::as_array) {
                            for t in tags
                                .iter()
                                .filter_map(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                ci_tags.push(t.to_string());
                            }
                        }
                    }
                }

                let output_id = row.get("outputId").and_then(Value::as_i64).unwrap_or(0);
                let mapped_tags = tags_by_output_id
                    .get(&output_id)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                for tag in mapped_tags.iter().chain(ci_tags.iter()) {
                    if let Some(val) = tag.strip_prefix("name:").map(str::trim).filter(|s| !s.is_empty()) {
                        if name.is_empty() {
                            name = val.to_string();
                        }
                    } else if let Some(val) = tag.strip_prefix("origin:").map(str::trim).filter(|s| !s.is_empty()) {
                        if origin_outpoint == outpoint {
                            origin_outpoint = val.replace('_', ".");
                        }
                    } else if let Some(val) = tag
                        .strip_prefix("type:")
                        .or_else(|| tag.strip_prefix("mime:"))
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        if mime.is_empty() {
                            mime = val.to_string();
                        }
                    } else if let Some(val) = tag
                        .strip_prefix("issuer:")
                        .or_else(|| tag.strip_prefix("creator:"))
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        if issuer_key.is_none() {
                            issuer_key = Some(val.to_string());
                        }
                    }
                }

                if name.is_empty() {
                    if let Some(desc) = row
                        .get("outputDescription")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        name = desc.to_string();
                    } else {
                        name = format!("{basket} #{}", idx + 1);
                    }
                }
                if mime.is_empty() {
                    mime = "application/octet-stream".to_string();
                }

                items.push(ItemCardRow {
                    outpoint,
                    origin_outpoint,
                    basket,
                    authenticity_status: "unproven".into(),
                    authenticity_reason: None,
                    verified_at_ms: None,
                    issuer_key,
                    name,
                    mime,
                    art_blob_hash: None,
                    sort_key: idx as i64,
                });
            }
        }

        // Backfill inline ord artwork and MIME for transferred items whose origin output is also
        // present in the same BRC-38 document (e.g. a spent mint output followed by a P2PKH tip).
        let needed_origins: HashSet<String> = items
            .iter()
            .filter(|it| !item_art.contains_key(&it.outpoint) && it.origin_outpoint != it.outpoint)
            .map(|it| it.origin_outpoint.clone())
            .collect();
        if !needed_origins.is_empty() {
            let mut origin_art: HashMap<String, (String, Arc<str>)> = HashMap::new();
            for row in rows {
                let tx_row_id = row.get("transactionId").and_then(Value::as_i64).unwrap_or(0);
                let Some(txid) = row
                    .get("txid")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_ascii_lowercase())
                    .or_else(|| txid_by_row_id.get(&tx_row_id).cloned())
                else {
                    continue;
                };
                let vout = row.get("vout").and_then(Value::as_u64).unwrap_or(0) as u32;
                let op = format!("{txid}.{vout}");
                if !needed_origins.contains(&op) || origin_art.contains_key(&op) {
                    continue;
                }
                if let Some(script_b64) = row.get("lockingScript").and_then(Value::as_str) {
                    if let Ok(script_bytes) =
                        base64::engine::general_purpose::STANDARD.decode(script_b64.trim())
                    {
                        if let Some(ord) = parse_ord_envelope(&script_bytes) {
                            let ct = ord.content_type.to_ascii_lowercase();
                            if ct.starts_with("image/")
                                && !ord.body.is_empty()
                                && ord.body.len() <= 262_144
                            {
                                let b64 =
                                    base64::engine::general_purpose::STANDARD.encode(&ord.body);
                                origin_art.insert(
                                    op,
                                    (
                                        ord.content_type.clone(),
                                        Arc::from(format!("data:{};base64,{b64}", ord.content_type)),
                                    ),
                                );
                            }
                        }
                    }
                }
            }
            if !origin_art.is_empty() {
                for item in &mut items {
                    if !item_art.contains_key(&item.outpoint) {
                        if let Some((ct, uri)) = origin_art.get(&item.origin_outpoint) {
                            item_art.insert(item.outpoint.clone(), Arc::clone(uri));
                            if item.mime == "application/octet-stream" && !ct.is_empty() {
                                item.mime = ct.clone();
                            }
                        }
                    }
                }
            }
        }
    }

    let items_total = items.len() as u64;

    Ok(WalletSnapshot {
        balance: BalanceSummary {
            spendable_sats,
            pending_change_sats,
            displayed_sats: spendable_sats.saturating_add(pending_change_sats),
            spendable_utxo_count,
            item_count: items_total,
            pending_ingestion_sats: 0,
            pending_ingestion_count: 0,
        },
        items: Arc::new(items),
        items_total,
        item_art: Arc::new(item_art),
        item_meta: Arc::new(item_meta),
        held_coins: HeldCoins::default(),
        activity: Arc::new(activity),
        activity_total,
        ..Default::default()
    })
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BalanceSummary {
    pub spendable_sats: u64,
    pub pending_change_sats: u64,
    pub displayed_sats: u64,
    pub spendable_utxo_count: u64,
    pub item_count: u64,
    #[serde(default)]
    pub pending_ingestion_sats: u64,
    #[serde(default)]
    pub pending_ingestion_count: u64,
}

impl From<BalanceBreakdown> for BalanceSummary {
    fn from(b: BalanceBreakdown) -> Self {
        Self {
            spendable_sats: b.spendable_sats,
            pending_change_sats: b.pending_change_sats,
            displayed_sats: b.displayed_sats,
            spendable_utxo_count: b.spendable_utxo_count,
            item_count: b.item_count,
            pending_ingestion_sats: b.pending_ingestion_sats,
            pending_ingestion_count: b.pending_ingestion_count,
        }
    }
}

/// One BNT/IPT output detected while scanning a transaction (locked to derived holder keys).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoverableBntOutput {
    pub outpoint: String,
    pub vout: u32,
    pub mode: String,
    pub kind: String,
    pub asset_id: String,
    pub label: String,
    pub amount_display: String,
    pub amount: u64,
    pub satoshis: u64,
}

/// Result of [`AppServices::scan_recover_tx`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoverScan {
    pub txid: String,
    pub outputs: Vec<RecoverableOutput>,
    pub bnt_outputs: Vec<RecoverableBntOutput>,
    pub bnt_note: Option<String>,
}

pub struct ActiveSession {
    pub vault: UnlockedVault,
    pub deriver: KeyDeriver,
    pub summary: SessionSummary,
}

/// Immutable per-outpoint hydration cached across `read_snapshot()` calls so hundreds of
/// 1Sat ordinals never re-read cold blobs, raw txs, BEEF/Sigma proofs, or re-encode base64.
#[derive(Clone, Debug)]
struct CachedToolboxItem {
    name: String,
    mime: String,
    origin_outpoint: String,
    issuer_key: Option<String>,
    art: Option<Arc<str>>,
    meta: Option<ItemDisplayMeta>,
}

const MAX_ITEM_ART_MEM_ENTRIES: usize = 512;
const MAX_ITEM_ART_MEM_BYTES: usize = 48 * 1024 * 1024;
const MAX_TOOLBOX_ITEM_CACHE_ENTRIES: usize = 512;
const MAX_TOOLBOX_ITEM_CACHE_BYTES: usize = 48 * 1024 * 1024;
const MAX_ENGINE_BLOB_ART_CACHE_ENTRIES: usize = 256;
const MAX_ENGINE_BLOB_ART_CACHE_BYTES: usize = 48 * 1024 * 1024;
const MAX_VIEWED_CLOUD_SNAPSHOTS: usize = 4;
const MAX_BAP_IDENTITY_CACHE_ENTRIES: usize = 64;
const MAX_CLAIMED_HANDLES_CACHE_ENTRIES: usize = 64;
const MAX_OWNER_BAP_ID_CACHE_ENTRIES: usize = 64;
const MAX_PUBLIC_IDENTITIES_VIEW_CACHE_ENTRIES: usize = 32;
const CLAIMED_HANDLES_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(2);
const PUBLIC_IDENTITIES_VIEW_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(2);
const MAX_META_BACKFILL_ASKED_ENTRIES: usize = 4_096;

type ClaimedHandlesCacheKey = (String, u32, String);

#[derive(Clone)]
struct ClaimedHandlesCacheEntry {
    durable_fps: Vec<Option<(u64, u128)>>,
    active_engine: Option<(String, u64)>,
    patch_seq: u64,
    computed_at: std::time::Instant,
    handles: Vec<crate::brc100_native::ClaimedHandleState>,
}

type PublicIdentitiesCacheKey = (String, u32, String);

#[derive(Clone)]
struct PublicIdentitiesCacheEntry {
    store_fps: Vec<Option<(u64, u128)>>,
    profile_fps: Vec<(String, Option<(u64, u128)>)>,
    owner_bap_id: Option<String>,
    revision: u64,
    computed_at: std::time::Instant,
    view: PublicIdentitiesView,
}

fn insert_bounded<K: Eq + std::hash::Hash + Clone, V>(
    map: &mut HashMap<K, V>,
    max_entries: usize,
    key: K,
    value: V,
) {
    if max_entries == 0 {
        return;
    }
    if !map.contains_key(&key) {
        while map.len() >= max_entries {
            let Some(evict_key) = map.keys().find(|k| *k != &key).cloned() else {
                break;
            };
            map.remove(&evict_key);
        }
    }
    map.insert(key, value);
}

fn insert_bounded_bytes<K: Eq + std::hash::Hash + Clone, V>(
    map: &mut HashMap<K, V>,
    max_entries: usize,
    max_bytes: usize,
    key: K,
    value: V,
    size_of: impl Fn(&V) -> usize,
) {
    if max_entries == 0 || max_bytes == 0 {
        return;
    }
    let incoming_bytes = size_of(&value);
    if incoming_bytes > max_bytes {
        map.remove(&key);
        return;
    }
    if !map.contains_key(&key) {
        while map.len() >= max_entries {
            let Some(evict_key) = map.keys().find(|k| *k != &key).cloned() else {
                break;
            };
            map.remove(&evict_key);
        }
    }
    let mut total_bytes: usize = map
        .iter()
        .filter(|(k, _)| *k != &key)
        .map(|(_, v)| size_of(v))
        .fold(0usize, |acc, n| acc.saturating_add(n));
    while total_bytes.saturating_add(incoming_bytes) > max_bytes {
        let Some((evict_key, evict_size)) = map
            .iter()
            .find(|(k, _)| *k != &key)
            .map(|(k, v)| (k.clone(), size_of(v)))
        else {
            break;
        };
        map.remove(&evict_key);
        total_bytes = total_bytes.saturating_sub(evict_size);
    }
    map.insert(key, value);
}

pub struct AppServices {
    pub user_data_dir: PathBuf,
    pub durable: Arc<DurableStore>,
    pub engine: Arc<WalletEngine>,
    pub toolbox: ToolboxDbManager,
    pub brc100: Arc<Brc100Bridge>,
    pub webview: Arc<crate::embedded_webview::EmbeddedWebviewManager>,
    pub brc39_archive: Brc39Archive,
    pub updater: Arc<ReleaseUpdater>,
    pub host_log: Arc<HostLog>,
    pub scan_login: Arc<crate::scan_login::ScanLoginManager>,
    pub session: Mutex<Option<ActiveSession>>,
    /// Serializes `switch_vault_account` calls so back-to-back switches cannot interleave
    /// engine activation, durable `activeIndex`, and `session.summary`. Never held while
    /// locking `session` on read paths.
    switch_lock: Mutex<()>,
    /// Monotonic latest-switch-wins sequence for UI-initiated vault account switches.
    switch_target_seq: std::sync::atomic::AtomicU64,
    /// In-memory session cache of resolved item art (`origin_key -> Some(data_uri) | None` for misses).
    item_art_mem: Mutex<HashMap<String, Option<Arc<str>>>>,
    /// In-memory session cache of immutable per-outpoint toolbox hydration (`(outpoint, art_blob_hash)`).
    toolbox_item_cache: Mutex<HashMap<(String, Option<String>), CachedToolboxItem>>,
    /// In-memory session cache of engine-store art blobs (`art_blob_hash -> Option<data_uri>`).
    engine_blob_art_cache: Mutex<HashMap<String, Option<Arc<str>>>>,
    /// Fingerprint-keyed parsed cache for `handcash.inscriptionResolution.v1` so snapshot
    /// rebuilds do not re-parse multi-MB JSON when the file is unchanged.
    inscription_res_cache: Mutex<Option<((u64, u128), Arc<serde_json::Map<String, Value>>)>>,
    /// Fingerprint-keyed parsed cache for `handcash.itemArt.v1`.
    item_art_durable_cache: Mutex<Option<((u64, u128), Arc<serde_json::Map<String, Value>>)>>,
    /// Bounded fingerprint-keyed cache of parsed BNT/IPT native ledgers (`ledger_key -> (fp, Arc)`).
    bnt_ledger_cache: Mutex<HashMap<String, ((u64, u128), Arc<crate::bnt_native::BntLedger>)>>,
    /// Bounded cache of verified BAP identity packages keyed by `chain:bap_id` and `sha256(raw)`.
    /// Prevents repeated BEEF decode, B:// / ord:// base64 re-encoding, and AIP ECDSA checks
    /// on every render of `WalletAccountMenu` and `IdentityPanel`.
    bap_identity_cache: Mutex<HashMap<String, ([u8; 32], Option<VerifiedBapIdentity>)>>,
    /// Bounded fingerprint + patch-seq + TTL cache for `claimed_handles_for`,
    /// keyed by `(chain, account_index, identity_key)`.
    claimed_handles_cache: Mutex<HashMap<ClaimedHandlesCacheKey, ClaimedHandlesCacheEntry>>,
    /// Bounded cache of derived BAP IDs (`bap_id_for_deriver`) keyed by `(account_id, identity_key)`.
    /// Derived strictly outside `self.session` lock so UI renders never block session access.
    owner_bap_id_cache: Mutex<HashMap<(String, String), String>>,
    /// Bounded revision + fingerprint + TTL cache for `list_public_identities_view`.
    public_identities_view_cache: Mutex<HashMap<PublicIdentitiesCacheKey, PublicIdentitiesCacheEntry>>,
    /// Monotonic invalidation counter bumped on public-identity/profile mutations and lock.
    public_identities_rev: std::sync::atomic::AtomicU64,
    #[cfg(test)]
    claimed_handles_computes: std::sync::atomic::AtomicU64,
    #[cfg(test)]
    owner_bap_id_computes: std::sync::atomic::AtomicU64,
    #[cfg(test)]
    public_identities_view_computes: std::sync::atomic::AtomicU64,
    /// Per-account in-memory snapshot cache (`account_id -> WalletSnapshot`, O(1) Arc clones)
    /// so switching accounts is instant without blocking the UI thread on SQLite scans.
    snapshot_cache: Mutex<HashMap<String, WalletSnapshot>>,
    /// In-memory cache of parsed connected BRC-100 apps `(scoped_key, [(normalized_host, record)])`.
    connected_apps_cache: Mutex<Option<(String, Arc<Vec<(String, ConnectedAppRecord)>>)>>,
    /// Number of 100-row activity pages loaded per account (incremented by `load_more_activity`).
    activity_pages_loaded: Mutex<HashMap<String, usize>>,
    /// Origins currently being fetched in the background so we never storm indexers.
    item_art_inflight: Mutex<HashSet<String>>,
    /// Origins already queried against GorillaPool `/api/txos/outpoints` this session.
    meta_backfill_asked: Mutex<HashSet<String>>,
    /// True while a background inscription-metadata backfill pass is actively running.
    meta_backfill_running: std::sync::atomic::AtomicBool,
    /// Read-only in-memory cloud BRC-39 snapshots for viewed elsewhere-held accounts (`account_id -> WalletSnapshot`).
    /// Never activates a signing engine, never mutates holding, never writes signing SQLite.
    viewed_cloud_snapshots: Mutex<HashMap<String, WalletSnapshot>>,
    /// Elsewhere-held account IDs currently fetching their read-only cloud BRC-39 snapshot.
    viewed_cloud_inflight: Mutex<HashSet<String>>,
    /// In-memory cache of remote developer server-wallet summaries & refresh state.
    pub dev_wallet_cache: Mutex<HashMap<String, crate::dev_keys::DevWalletCacheEntry>>,
    /// Live background legacy-import migration jobs keyed by `source_id`.
    legacy_migration_jobs: Mutex<HashMap<String, LegacyMigrationJob>>,
    /// Cooperative pause flags for running legacy-import migration jobs keyed by `source_id`.
    legacy_migration_stops: Mutex<HashMap<String, Arc<std::sync::atomic::AtomicBool>>>,
    /// Epoch ms of the last automatic peer identity sync attempt (30 s cooldown).
    last_peer_identity_sync_ms: std::sync::atomic::AtomicI64,
    /// Guard ensuring at most one BRC-249 background holding service loop runs per unlock session.
    holding_service_running: std::sync::atomic::AtomicBool,
    /// Guard & cooldown for lightweight background vault-account discovery probes.
    vault_discovery_inflight: std::sync::atomic::AtomicBool,
    last_vault_discovery_ms: std::sync::atomic::AtomicI64,
    /// Shared CoinGecko 429 rate-limit backoff deadline (epoch ms).
    market_rate_limited_until_ms: std::sync::atomic::AtomicI64,
    /// Dedup guard for in-flight `/coins/markets` board fetches.
    market_board_inflight: std::sync::atomic::AtomicBool,
    /// Per-coin dedup guard for in-flight `/coins/{id}/market_chart` fetches.
    market_chart_inflight: Mutex<HashSet<MarketCoin>>,
    /// Monotonic counter for debounced identity metadata syncs.
    metadata_sync_seq: Arc<std::sync::atomic::AtomicU64>,
    /// Monotonic counter for debounced automatic BRC-39 cloud uploads.
    history_upload_seq: std::sync::atomic::AtomicU64,
    /// Set after wallet mutations so the background service schedules a debounced cloud backup.
    history_backup_dirty: std::sync::atomic::AtomicBool,
    /// Optional base URL override for identity metadata sync (tests / local mock server).
    metadata_base_override: Mutex<Option<String>>,
    /// In-flight atomic counters for per-area subtle loading indicators.
    sync_balance_inflight: Arc<std::sync::atomic::AtomicUsize>,
    sync_activity_inflight: Arc<std::sync::atomic::AtomicUsize>,
    sync_profile_inflight: Arc<std::sync::atomic::AtomicUsize>,
    sync_items_inflight: Arc<std::sync::atomic::AtomicUsize>,
    sync_coins_inflight: Arc<std::sync::atomic::AtomicUsize>,
    /// Throttle timestamp for foreground-resume catch-up sync (Android `onResume`).
    last_resume_sync_ms: std::sync::atomic::AtomicI64,
    patch_tx: watch::Sender<u64>,
    theme_tx: watch::Sender<ResolvedTheme>,
    fx_tx: watch::Sender<FxRates>,
    market_tx: watch::Sender<crate::coin_market::MarketBoard>,
    health_tx: watch::Sender<crate::health::DependencyHealthSnapshot>,
    updater_tx: watch::Sender<Value>,
}

impl AppServices {
    pub fn open_default() -> Result<Arc<Self>, String> {
        Self::open_default_with_progress(|_, _, _| {})
    }

    pub fn open_default_with_progress(
        mut on_phase: impl FnMut(&'static str, u8, u8),
    ) -> Result<Arc<Self>, String> {
        let t0 = std::time::Instant::now();
        on_phase("Opening wallet storage…", 1, 3);
        let user_data_dir = paths::user_data_dir();
        let durable = DurableStore::open_default()?;
        let svc = Self::open_with_progress(user_data_dir, durable, false, &mut on_phase)?;
        on_phase("Starting local bridge…", 3, 3);
        svc.start_theme_watcher();
        svc.updater.start();
        svc.host_log.append(
            "info",
            "startup",
            &format!("services ready in {}ms", t0.elapsed().as_millis()),
        );
        Ok(svc)
    }

    pub fn open_in(dir: PathBuf, testnet: bool) -> Result<Arc<Self>, String> {
        Self::open_in_with_progress(dir, testnet, |_, _, _| {})
    }

    pub fn open_in_with_progress(
        dir: PathBuf,
        testnet: bool,
        mut on_phase: impl FnMut(&'static str, u8, u8),
    ) -> Result<Arc<Self>, String> {
        on_phase("Opening wallet storage…", 1, 3);
        let durable = DurableStore::open(dir.join("durable"))?;
        Self::open_with_progress(dir, durable, testnet, &mut on_phase)
    }

    fn open_with_progress(
        user_data_dir: PathBuf,
        durable: Arc<DurableStore>,
        testnet: bool,
        on_phase: &mut impl FnMut(&'static str, u8, u8),
    ) -> Result<Arc<Self>, String> {
        let host_log = HostLog::open(user_data_dir.join("logs"));
        if durable.get(VAULT_ONBOARD_PENDING_KEY).as_deref() == Some("1")
            && durable.get(DEVICE_LOCK_MODE_KEY).is_none()
            && durable.get(OPEN_UNLOCK_SECRET_KEY).is_none()
        {
            // Previous onboarding session exited before Protect persisted a real unlock factor;
            // the ephemeral in-memory wrap secret is gone, so clear the un-unlockable vault.
            eprintln!("[startup] clearing abandoned incomplete onboarding vault");
            let _ = durable.remove(VAULT_STORAGE_KEY);
            let _ = durable.remove(VAULT_ONBOARD_PENDING_KEY);
        }
        on_phase("Starting wallet engine…", 2, 3);
        let engine = WalletEngine::open(&user_data_dir, testnet).map_err(|e| e.to_string())?;
        let toolbox = ToolboxDbManager::new(&user_data_dir);
        let brc100_config = if cfg!(any(target_os = "android", target_os = "ios")) {
            Brc100ServerConfig::mobile()
        } else {
            Brc100ServerConfig::desktop()
        };
        let brc100 = Brc100Bridge::new_with_config(
            user_data_dir.clone(),
            Arc::clone(&host_log),
            brc100_config,
        );
        let brc39_archive_path = if user_data_dir == paths::user_data_dir() {
            paths::brc39_archive_dir()
        } else {
            user_data_dir.join("brc39-archive")
        };
        let brc39_archive = Brc39Archive::open(brc39_archive_path);
        let _ = brc39_archive.sweep_temps();
        let platform = crate::platform::PLATFORM;
        let updater = ReleaseUpdater::new(Arc::clone(&durable), APP_VERSION, platform);
        if lab_flag_in(durable.get(LABS_STORAGE_KEY).as_deref(), LabFeature::NightlyUpdater) {
            let _ = updater.set_channel("nightly");
        }
        let (updater_tx, _) = watch::channel(updater.status());
        {
            let tx = updater_tx.clone();
            updater.set_push(move |status| {
                let _ = tx.send(status);
            });
        }
        let (patch_tx, _) = watch::channel(0u64);
        let (theme_tx, _) = watch::channel(read_resolved_theme());
        let mut initial_fx = durable
            .get(BSV_USD_STORAGE_KEY)
            .as_deref()
            .and_then(FxRates::from_json_str)
            .unwrap_or_default();
        initial_fx.hydrate_coin_prices_from_durable(&durable);
        let (fx_tx, _) = watch::channel(initial_fx);
        let initial_market = crate::coin_market::MarketBoard::load_from_durable(&durable);
        let (market_tx, _) = watch::channel(initial_market);
        let (health_tx, _) = watch::channel(crate::health::DependencyHealthSnapshot::default());
        {
            let tx = patch_tx.clone();
            engine.set_push_handler(move |_patch| {
                let next = tx.borrow().wrapping_add(1);
                let _ = tx.send(next);
            });
        }
        let services = Arc::new(Self {
            user_data_dir,
            durable,
            engine,
            toolbox,
            brc100,
            webview: Arc::new(crate::embedded_webview::EmbeddedWebviewManager::new()),
            brc39_archive,
            updater,
            host_log,
            scan_login: Arc::new(crate::scan_login::ScanLoginManager::new()),
            session: Mutex::new(None),
            switch_lock: Mutex::new(()),
            switch_target_seq: std::sync::atomic::AtomicU64::new(0),
            item_art_mem: Mutex::new(HashMap::new()),
            toolbox_item_cache: Mutex::new(HashMap::new()),
            engine_blob_art_cache: Mutex::new(HashMap::new()),
            inscription_res_cache: Mutex::new(None),
            item_art_durable_cache: Mutex::new(None),
            bnt_ledger_cache: Mutex::new(HashMap::new()),
            bap_identity_cache: Mutex::new(HashMap::new()),
            claimed_handles_cache: Mutex::new(HashMap::new()),
            owner_bap_id_cache: Mutex::new(HashMap::new()),
            public_identities_view_cache: Mutex::new(HashMap::new()),
            public_identities_rev: std::sync::atomic::AtomicU64::new(0),
            #[cfg(test)]
            claimed_handles_computes: std::sync::atomic::AtomicU64::new(0),
            #[cfg(test)]
            owner_bap_id_computes: std::sync::atomic::AtomicU64::new(0),
            #[cfg(test)]
            public_identities_view_computes: std::sync::atomic::AtomicU64::new(0),
            snapshot_cache: Mutex::new(HashMap::new()),
            connected_apps_cache: Mutex::new(None),
            activity_pages_loaded: Mutex::new(HashMap::new()),
            item_art_inflight: Mutex::new(HashSet::new()),
            meta_backfill_asked: Mutex::new(HashSet::new()),
            meta_backfill_running: std::sync::atomic::AtomicBool::new(false),
            viewed_cloud_snapshots: Mutex::new(HashMap::new()),
            viewed_cloud_inflight: Mutex::new(HashSet::new()),
            dev_wallet_cache: Mutex::new(HashMap::new()),
            legacy_migration_jobs: Mutex::new(HashMap::new()),
            legacy_migration_stops: Mutex::new(HashMap::new()),
            last_peer_identity_sync_ms: std::sync::atomic::AtomicI64::new(0),
            holding_service_running: std::sync::atomic::AtomicBool::new(false),
            vault_discovery_inflight: std::sync::atomic::AtomicBool::new(false),
            last_vault_discovery_ms: std::sync::atomic::AtomicI64::new(0),
            market_rate_limited_until_ms: std::sync::atomic::AtomicI64::new(0),
            market_board_inflight: std::sync::atomic::AtomicBool::new(false),
            market_chart_inflight: Mutex::new(HashSet::new()),
            metadata_sync_seq: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            history_upload_seq: std::sync::atomic::AtomicU64::new(0),
            history_backup_dirty: std::sync::atomic::AtomicBool::new(false),
            metadata_base_override: Mutex::new(None),
            sync_balance_inflight: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            sync_activity_inflight: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            sync_profile_inflight: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            sync_items_inflight: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            sync_coins_inflight: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            last_resume_sync_ms: std::sync::atomic::AtomicI64::new(0),
            patch_tx,
            theme_tx,
            fx_tx,
            market_tx,
            health_tx,
            updater_tx,
        });
        crate::brc100_native::install_direct_handler(&services);
        crate::device_peer::install_direct_device_peer_handler(&services);
        Ok(services)
    }

    pub fn current_fx_rates(&self) -> FxRates {
        self.fx_tx.borrow().clone()
    }

    /// Content-addressed local disk cache directory for verified off-chain 3D models.
    pub fn media_cache_dir(&self) -> PathBuf {
        crate::media_cache::cache_dir_for_root(&self.user_data_dir)
    }

    pub fn subscribe_fx(&self) -> watch::Receiver<FxRates> {
        self.fx_tx.subscribe()
    }

    pub fn subscribe_updater(&self) -> watch::Receiver<Value> {
        self.updater_tx.subscribe()
    }

    /// Reload FX rates from durable storage and broadcast them to subscribers.
    pub fn reload_fx_rates_from_durable(&self) {
        let mut fx = self
            .durable
            .get(BSV_USD_STORAGE_KEY)
            .as_deref()
            .and_then(FxRates::from_json_str)
            .unwrap_or_default();
        fx.hydrate_coin_prices_from_durable(&self.durable);
        self.fx_tx.send_replace(fx);
    }

    pub fn current_market_board(&self) -> crate::coin_market::MarketBoard {
        self.market_tx.borrow().clone()
    }

    pub fn subscribe_market(&self) -> watch::Receiver<crate::coin_market::MarketBoard> {
        self.market_tx.subscribe()
    }

    /// Reload cached coin market sparklines & % changes from durable storage.
    pub fn reload_market_from_durable(&self) {
        let board = crate::coin_market::MarketBoard::load_from_durable(&self.durable);
        self.market_tx.send_replace(board);
    }

    fn is_market_rate_limited(&self) -> bool {
        let until = self
            .market_rate_limited_until_ms
            .load(std::sync::atomic::Ordering::Relaxed);
        until > 0 && now_ms() < until
    }

    fn note_market_rate_limited(&self) {
        self.market_rate_limited_until_ms.store(
            now_ms().saturating_add(crate::coin_market::RATE_BACKOFF_MS),
            std::sync::atomic::Ordering::Relaxed,
        );
    }

    /// Sync newly fetched coin USD spot prices into `FxRates` (rescaling fiat cross-rates
    /// when BSV/USD changes) so the ticker, coin selector, and hero balance always agree.
    fn merge_coin_prices_into_fx(&self, updates: &[(MarketCoin, f64)]) {
        if updates.is_empty() {
            return;
        }
        let prev = self.current_fx_rates();
        let mut per_bsv = prev.per_bsv.clone();
        let mut usd_per_bsv = prev.usd_per_bsv;
        let mut coin_usd_prices = prev.coin_usd_prices.clone();
        coin_usd_prices.entry("arc-usd".into()).or_insert(1.0);
        let mut changed = false;
        for &(coin, price) in updates {
            if !price.is_finite() || price <= 0.0 {
                continue;
            }
            if coin == MarketCoin::Bsv {
                if (usd_per_bsv - price).abs() > f64::EPSILON {
                    if prev.usd_per_bsv > 0.0 {
                        for code in FiatCode::ALL {
                            let k = code.as_str();
                            if k == "usd" {
                                continue;
                            }
                            if let Some(&old) = prev.per_bsv.get(k) {
                                if old > 0.0 {
                                    per_bsv.insert(k.to_string(), (old / prev.usd_per_bsv) * price);
                                }
                            }
                        }
                    }
                    per_bsv.insert("usd".into(), price);
                    usd_per_bsv = price;
                    changed = true;
                }
            } else if coin != MarketCoin::ArcUsd {
                let prev_px = coin_usd_prices.get(coin.as_str()).copied().unwrap_or(0.0);
                if (prev_px - price).abs() > f64::EPSILON {
                    coin_usd_prices.insert(coin.as_str().to_string(), price);
                    changed = true;
                }
            }
        }
        if !changed || !(usd_per_bsv.is_finite() && usd_per_bsv > 0.0) {
            return;
        }
        let next = FxRates {
            per_bsv,
            usd_per_bsv,
            fetched_at_ms: now_ms(),
            coin_usd_prices,
        };
        let _ = self
            .durable
            .set(BSV_USD_STORAGE_KEY, &next.to_json_string(), false);
        self.fx_tx.send_replace(next);
    }

    /// Fetch every ticker coin's spot price, 24h/7d/30d % change, and 7-day hourly sparkline
    /// in one CoinGecko `/api/v3/coins/markets` request (1:1 parity with `refreshMarketBoard`).
    pub async fn refresh_market_board_async(self: Arc<Self>, force: bool) {
        if self.is_network_disabled() || self.is_market_rate_limited() {
            return;
        }
        let coins = crate::solana::visible_market_coins(true);
        let now = now_ms();
        if !force && self.current_market_board().is_board_fresh(&coins, now) {
            return;
        }
        if self
            .market_board_inflight
            .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            return;
        }
        struct ResetFlag<'a>(&'a std::sync::atomic::AtomicBool);
        impl Drop for ResetFlag<'_> {
            fn drop(&mut self) {
                self.0.store(false, std::sync::atomic::Ordering::Release);
            }
        }
        let _guard = ResetFlag(&self.market_board_inflight);

        let ids: Vec<&'static str> = coins
            .iter()
            .copied()
            .filter_map(crate::coin_market::gecko_id)
            .collect();
        if ids.is_empty() {
            return;
        }
        let client = match reqwest::Client::builder()
            .user_agent(format!("HandCash-Desktop/{APP_VERSION}"))
            .timeout(std::time::Duration::from_secs(10))
            .build()
        {
            Ok(c) => c,
            Err(_) => return,
        };
        let url = format!(
            "https://api.coingecko.com/api/v3/coins/markets?vs_currency=usd&ids={}&price_change_percentage=24h,7d,30d&sparkline=true",
            ids.join(",")
        );
        let Ok(resp) = client.get(&url).send().await else {
            return;
        };
        if resp.status().as_u16() == 429 {
            self.note_market_rate_limited();
            return;
        }
        if !resp.status().is_success() {
            return;
        }
        let Ok(Value::Array(rows)) = resp.json::<Value>().await else {
            return;
        };
        let mut board = self.current_market_board();
        let ts = now_ms();
        let mut fx_updates: Vec<(MarketCoin, f64)> = Vec::new();
        let mut updated_any = false;
        for &coin in &coins {
            if coin == MarketCoin::ArcUsd {
                let peg = crate::coin_market::CoinMarketStats::arc_usd_peg(ts);
                let _ = self.durable.set(
                    crate::coin_market::cache_key(coin),
                    &peg.to_json_string(),
                    false,
                );
                board.coins.insert(coin, peg);
                continue;
            }
            let Some(gid) = crate::coin_market::gecko_id(coin) else {
                continue;
            };
            let Some(row) = rows
                .iter()
                .find(|r| r.get("id").and_then(Value::as_str) == Some(gid))
            else {
                continue;
            };
            let cached = board.get(coin);
            if let Some(stats) = crate::coin_market::stats_from_board_row(coin, row, cached, ts) {
                let _ = self.durable.set(
                    crate::coin_market::cache_key(coin),
                    &stats.to_json_string(),
                    false,
                );
                fx_updates.push((coin, stats.price_usd));
                board.coins.insert(coin, stats);
                updated_any = true;
            }
        }
        if updated_any {
            self.market_tx.send_replace(board);
            self.merge_coin_prices_into_fx(&fx_updates);
        }
    }

    /// Fetch one coin's 30-day hourly price history from CoinGecko `/api/v3/coins/{id}/market_chart`
    /// so 24h, 7D, and 1M sparklines & percentage changes are all backed by real timestamped series.
    pub async fn refresh_coin_market_chart_async(self: Arc<Self>, coin: MarketCoin, force: bool) {
        if self.is_network_disabled() {
            return;
        }
        let Some(gid) = crate::coin_market::gecko_id(coin) else {
            return;
        };
        if self.is_market_rate_limited() {
            return;
        }
        let now = now_ms();
        if !force && !self.current_market_board().needs_30d_chart(coin, now) {
            return;
        }
        {
            let Ok(mut set) = self.market_chart_inflight.lock() else {
                return;
            };
            if !set.insert(coin) {
                return;
            }
        }
        struct ResetCoin<'a>(&'a Mutex<HashSet<MarketCoin>>, MarketCoin);
        impl Drop for ResetCoin<'_> {
            fn drop(&mut self) {
                if let Ok(mut set) = self.0.lock() {
                    set.remove(&self.1);
                }
            }
        }
        let _guard = ResetCoin(&self.market_chart_inflight, coin);

        let client = match reqwest::Client::builder()
            .user_agent(format!("HandCash-Desktop/{APP_VERSION}"))
            .timeout(std::time::Duration::from_secs(10))
            .build()
        {
            Ok(c) => c,
            Err(_) => return,
        };
        let url = format!(
            "https://api.coingecko.com/api/v3/coins/{gid}/market_chart?vs_currency=usd&days=30"
        );
        let Ok(resp) = client.get(&url).send().await else {
            return;
        };
        if resp.status().as_u16() == 429 {
            self.note_market_rate_limited();
            return;
        }
        if !resp.status().is_success() {
            return;
        }
        let Ok(payload) = resp.json::<Value>().await else {
            return;
        };
        let mut board = self.current_market_board();
        let cached = board.get(coin);
        let spot_override = self.current_fx_rates().coin_price_usd(coin);
        let ts = now_ms();
        if let Some(stats) =
            crate::coin_market::stats_from_market_chart(coin, &payload, cached, spot_override, ts)
        {
            let _ = self.durable.set(
                crate::coin_market::cache_key(coin),
                &stats.to_json_string(),
                false,
            );
            let px = stats.price_usd;
            board.coins.insert(coin, stats);
            self.market_tx.send_replace(board);
            self.merge_coin_prices_into_fx(&[(coin, px)]);
        }
    }

    pub fn dependency_health(&self) -> crate::health::DependencyHealthSnapshot {
        self.health_tx.borrow().clone()
    }

    pub fn subscribe_dependency_health(
        &self,
    ) -> watch::Receiver<crate::health::DependencyHealthSnapshot> {
        self.health_tx.subscribe()
    }

    /// Run upstream probes once (`refreshDependencyHealth`); logs summary + per-probe lines.
    pub async fn refresh_dependency_health_async(
        self: Arc<Self>,
    ) -> crate::health::DependencyHealthSnapshot {
        if self.is_network_disabled() {
            let snap = crate::health::DependencyHealthSnapshot {
                at: now_ms(),
                probes: Vec::new(),
                summary: "Network access is disabled.".into(),
            };
            let _ = self.health_tx.send(snap.clone());
            return snap;
        }
        let probes = crate::health::run_probes().await;
        let summary = crate::health::summarize(&probes);
        self.host_log.append("info", "dependency-health", &summary);
        for p in &probes {
            self.host_log.append(
                "info",
                "dependency-health",
                &format!("{}: {} — {}", p.label, p.status.as_str(), p.detail),
            );
        }
        let snap = crate::health::DependencyHealthSnapshot {
            at: now_ms(),
            probes,
            summary,
        };
        let _ = self.health_tx.send(snap.clone());
        snap
    }

    /// Fetch live BSV/fiat exchange rates for all 25 supported currencies and persist to durable store.
    pub async fn refresh_fx_rates_async(self: Arc<Self>) {
        if self.is_network_disabled() {
            return;
        }
        let client = match reqwest::Client::builder()
            .user_agent(format!("HandCash-Desktop/{APP_VERSION}"))
            .timeout(std::time::Duration::from_secs(8))
            .build()
        {
            Ok(c) => c,
            Err(_) => return,
        };
        let vs = FiatCode::ALL
            .iter()
            .map(|c| c.as_str())
            .collect::<Vec<_>>()
            .join(",");
        let mut per_bsv: HashMap<String, f64> = HashMap::new();
        let prev = self.current_fx_rates();
        let mut coin_usd_prices = prev.coin_usd_prices.clone();
        coin_usd_prices.entry("arc-usd".into()).or_insert(1.0);
        let cg_ids = "bitcoin-cash-sv,litecoin,bitcoin-cash,bitcoin,dogecoin,solana";
        let cg_url = format!(
            "https://api.coingecko.com/api/v3/simple/price?ids={cg_ids}&vs_currencies={vs}"
        );
        if let Ok(resp) = client.get(&cg_url).send().await {
            if resp.status().as_u16() == 429 {
                self.note_market_rate_limited();
            } else if resp.status().is_success() {
                if let Ok(v) = resp.json::<Value>().await {
                    if let Some(obj) = v.get("bitcoin-cash-sv").and_then(Value::as_object) {
                        for (k, val) in obj {
                            if let Some(n) = val.as_f64().filter(|x| x.is_finite() && *x > 0.0) {
                                per_bsv.insert(k.to_ascii_lowercase(), n);
                            }
                        }
                    }
                    for (gecko_id, coin_key) in [
                        ("litecoin", "ltc"),
                        ("bitcoin-cash", "bch"),
                        ("bitcoin", "btc"),
                        ("dogecoin", "doge"),
                        ("solana", "sol"),
                    ] {
                        if let Some(usd_px) = v
                            .get(gecko_id)
                            .and_then(|o| o.get("usd"))
                            .and_then(Value::as_f64)
                            .filter(|x| x.is_finite() && *x > 0.0)
                        {
                            coin_usd_prices.insert(coin_key.to_string(), usd_px);
                        }
                    }
                }
            }
        }
        let mut fell_back_to_woc = false;
        // Fallback to WhatsOnChain USD rate if CoinGecko was rate-limited or unreachable.
        if !per_bsv.contains_key("usd") {
            if let Ok(resp) = client
                .get("https://api.whatsonchain.com/v1/bsv/main/exchangerate")
                .send()
                .await
            {
                if resp.status().is_success() {
                    if let Ok(v) = resp.json::<Value>().await {
                        let rate = v
                            .get("rate")
                            .and_then(|r| {
                                r.as_f64()
                                    .or_else(|| r.as_str().and_then(|s| s.parse::<f64>().ok()))
                            })
                            .filter(|x| x.is_finite() && *x > 0.0);
                        if let Some(usd) = rate {
                            per_bsv.insert("usd".into(), usd);
                            fell_back_to_woc = true;
                        }
                    }
                }
            }
        }
        let Some(&usd) = per_bsv.get("usd") else {
            return;
        };
        // If CoinGecko failed or rate-limited and we only got USD (e.g. WhatsOnChain),
        // fetch USD fiat cross-rates so all 25 supported currencies still convert.
        if per_bsv.len() <= 1 {
            if let Ok(resp) = client
                .get("https://open.er-api.com/v6/latest/USD")
                .send()
                .await
            {
                if resp.status().is_success() {
                    if let Ok(v) = resp.json::<Value>().await {
                        apply_usd_cross_rates(&mut per_bsv, usd, &v);
                    }
                }
            }
        }
        // Preserve any previously known cross-rates rescaled to the new USD rate (matches `fx.ts`).
        if prev.usd_per_bsv > 0.0 {
            for code in FiatCode::ALL {
                let k = code.as_str();
                if !per_bsv.contains_key(k) {
                    if let Some(&old) = prev.per_bsv.get(k) {
                        if old > 0.0 {
                            per_bsv.insert(k.to_string(), (old / prev.usd_per_bsv) * usd);
                        }
                    }
                }
            }
        }
        let mut next = FxRates {
            per_bsv,
            usd_per_bsv: usd,
            fetched_at_ms: now_ms(),
            coin_usd_prices,
        };
        next.hydrate_coin_prices_from_durable(&self.durable);
        let _ = self
            .durable
            .set(BSV_USD_STORAGE_KEY, &next.to_json_string(), false);
        self.fx_tx.send_replace(next);
        if fell_back_to_woc {
            let mut board = self.current_market_board();
            let fallback = crate::coin_market::apply_bsv_spot_fallback(
                board.get(MarketCoin::Bsv),
                usd,
                now_ms(),
            );
            let _ = self.durable.set(
                crate::coin_market::cache_key(MarketCoin::Bsv),
                &fallback.to_json_string(),
                false,
            );
            board.coins.insert(MarketCoin::Bsv, fallback);
            self.market_tx.send_replace(board);
        }
    }

    pub fn load_identity_details(&self, profile: &SessionSummary) -> IdentityDetails {
        let mut details = IdentityDetails::default();

        // 0. Canonical public identities view + presented account profile (BRC-248 / BAP / card).
        let view = self.list_public_identities_view(profile);
        if let Some(prof) =
            self.account_profile_for(&profile.chain, profile.account_index, &profile.identity_key)
        {
            details.display_name = Some(prof.name);
            if !prof.description.trim().is_empty() {
                details.bio = Some(prof.description);
            }
        }
        for row in &view.rows {
            if details.bap_profile_id.is_none() && row.bap_published {
                details.bap_profile_id = Some(row.bap_id.clone());
            }
            if details.display_name.is_none() {
                details.display_name = row.name.clone();
            }
            if details.bio.is_none() {
                details.bio = row.description.clone().filter(|s| !s.trim().is_empty());
            }
            if let Some(ref n) = row.name {
                details
                    .public_identities
                    .push((n.clone(), row.identity_key.clone()));
            }
        }

        // 1. Read legacy `handcash.publicIdentities.v1` shapes if still empty.
        for key in [
            format!(
                "handcash.publicIdentities.v1:{}:{}",
                profile.chain, profile.identity_key
            ),
            format!("handcash.publicIdentities.v1:{}", profile.identity_key),
            "handcash.publicIdentities.v1".to_string(),
        ] {
            if let Some(raw) = self.durable.get(&key) {
                if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                    let arr = v
                        .as_array()
                        .or_else(|| v.get("identities").and_then(Value::as_array))
                        .or_else(|| v.get("entries").and_then(Value::as_array));
                    if let Some(list) = arr {
                        for entry in list {
                            let prof = entry.get("profile").unwrap_or(entry);
                            let name = prof
                                .get("name")
                                .or_else(|| prof.get("alternateName"))
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty());
                            let id = prof
                                .get("id")
                                .or_else(|| entry.get("bapId"))
                                .or_else(|| entry.get("identityKey"))
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty());
                            let bio = prof
                                .get("description")
                                .or_else(|| prof.get("bio"))
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty());
                            if details.bap_profile_id.is_none()
                                && prof.get("source").and_then(Value::as_str) == Some("bap")
                            {
                                details.bap_profile_id = id.map(ToString::to_string);
                            }
                            if details.display_name.is_none() {
                                details.display_name = name.map(ToString::to_string);
                            }
                            if details.bio.is_none() {
                                details.bio = bio.map(ToString::to_string);
                            }
                            if let (Some(n), Some(i)) = (name, id) {
                                details
                                    .public_identities
                                    .push((n.to_string(), i.to_string()));
                            }
                        }
                    }
                }
            }
        }

        // 2. Read `handcash.identityProfiles.v1` (chain-scoped or unscoped).
        for key in [
            format!("handcash.identityProfiles.v1:{}", profile.chain),
            "handcash.identityProfiles.v1".to_string(),
        ] {
            if let Some(raw) = self.durable.get(&key) {
                if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&raw) {
                    if let Some(entry) = map
                        .get(&profile.identity_key)
                        .or_else(|| map.get(&profile.identity_key.to_ascii_lowercase()))
                    {
                        if details.display_name.is_none() {
                            details.display_name = entry
                                .get("name")
                                .or_else(|| entry.get("alternateName"))
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(ToString::to_string);
                        }
                        if details.bio.is_none() {
                            details.bio = entry
                                .get("description")
                                .or_else(|| entry.get("bio"))
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(ToString::to_string);
                        }
                        if details.bap_profile_id.is_none() {
                            details.bap_profile_id = entry
                                .get("id")
                                .or_else(|| entry.get("bapId"))
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(ToString::to_string);
                        }
                    }
                }
            }
        }

        // 3. Check claimed cloud handle if present (scoped to this account).
        details.claimed_handle = self.claimed_handle_for(
            &profile.chain,
            profile.account_index,
            &profile.identity_key,
        );

        details
    }

    pub fn load_appearance(&self) -> AppearancePreference {
        match self
            .durable
            .get(APPEARANCE_STORAGE_KEY)
            .as_deref()
            .map(str::trim)
        {
            Some("dark") => AppearancePreference::Dark,
            Some("light") => AppearancePreference::Light,
            _ => AppearancePreference::System,
        }
    }

    pub fn save_appearance(&self, pref: AppearancePreference) {
        let _ = self
            .durable
            .set(APPEARANCE_STORAGE_KEY, pref.as_str(), false);
    }

    pub fn load_fiat_currency(&self) -> FiatCode {
        self.durable
            .get(FIAT_CURRENCY_STORAGE_KEY)
            .as_deref()
            .and_then(FiatCode::parse)
            .unwrap_or_default()
    }

    pub fn save_fiat_currency(&self, code: FiatCode) {
        let _ = self
            .durable
            .set(FIAT_CURRENCY_STORAGE_KEY, code.as_str(), false);
    }

    pub fn lab_enabled(&self, feature: LabFeature) -> bool {
        lab_flag_in(self.durable.get(LABS_STORAGE_KEY).as_deref(), feature)
    }

    pub fn set_lab_enabled(&self, feature: LabFeature, enabled: bool) {
        let next = with_lab_flag(
            self.durable.get(LABS_STORAGE_KEY).as_deref(),
            feature,
            enabled,
        );
        let _ = self.durable.set(LABS_STORAGE_KEY, &next, false);
        if feature == LabFeature::NightlyUpdater {
            let _ = self
                .updater
                .set_channel(if enabled { "nightly" } else { "stable" });
        }
        self.bump_patch();
    }

    pub fn load_accepted_coins(&self) -> AcceptedCoins {
        AcceptedCoins::parse(self.durable.get(ACCEPTED_COINS_STORAGE_KEY).as_deref())
    }

    pub fn save_accepted_coins(&self, next: AcceptedCoins) {
        let _ = self
            .durable
            .set(ACCEPTED_COINS_STORAGE_KEY, next.as_str(), false);
        let vault_ctx = {
            let guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
            guard.as_ref().map(|a| (a.vault.record.identity_key.clone(), a.summary.chain.clone()))
        };
        if let Some((master_ik, chain)) = vault_ctx {
            crate::account_metadata::record_vault_accepted_coins_updated(&self.durable, &master_ik, &chain);
            self.schedule_vault_metadata_sync();
        }
    }

    pub fn sfx_enabled(&self) -> bool {
        self.durable.get(SFX_PREF_KEY).as_deref() != Some("0")
    }

    pub fn set_sfx_enabled(&self, enabled: bool) {
        let _ = self
            .durable
            .set(SFX_PREF_KEY, if enabled { "1" } else { "0" }, false);
        crate::sound::set_sfx_enabled_global(enabled);
    }

    pub fn load_collection_view(&self) -> CollectionView {
        self.durable
            .get(COLLECTABLES_VIEW_KEY)
            .as_deref()
            .map(CollectionView::parse)
            .unwrap_or_default()
    }

    pub fn save_collection_view(&self, view: CollectionView) {
        let _ = self
            .durable
            .set(COLLECTABLES_VIEW_KEY, view.as_str(), false);
    }

    fn friends_storage_key(&self) -> String {
        if let Some(s) = self.current_session_summary() {
            crate::account_metadata::account_scoped_key(
                FRIENDS_STORAGE_KEY,
                &s.chain,
                s.account_index,
                &s.identity_key,
            )
        } else {
            FRIENDS_STORAGE_KEY.to_string()
        }
    }

    fn friends_legacy_storage_key(&self) -> Option<String> {
        self.current_session_summary()
            .map(|s| format!("{FRIENDS_STORAGE_KEY}:{}:{}", s.chain, s.identity_key))
    }

    /// Read contacts from durable store (compatible 1:1 with `src/wallet/friends.ts`).
    pub fn list_friends(&self) -> Vec<FriendRecord> {
        let scoped = self.friends_storage_key();
        let raw = self
            .durable
            .get(&scoped)
            .or_else(|| self.friends_legacy_storage_key().and_then(|k| self.durable.get(&k)))
            .or_else(|| self.durable.get(FRIENDS_STORAGE_KEY));
        let mut list: Vec<FriendRecord> = raw
            .and_then(|s| serde_json::from_str::<Vec<FriendRecord>>(&s).ok())
            .unwrap_or_default();
        list.sort_by_key(|a| a.label.to_ascii_lowercase());
        list
    }

    /// Read deduplicated contacts across all vault accounts on `chain` (non-custodial metadata).
    pub fn list_all_vault_friends(
        &self,
        chain: &str,
        accounts: &[VaultAccountRow],
    ) -> Vec<FriendRecord> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        let mut keys: Vec<String> = Vec::new();
        for acc in accounts {
            let ik = acc.identity_key.trim();
            if ik.is_empty() {
                continue;
            }
            keys.push(crate::account_metadata::account_scoped_key(
                FRIENDS_STORAGE_KEY,
                chain,
                acc.index,
                ik,
            ));
            keys.push(format!("{FRIENDS_STORAGE_KEY}:{chain}:{ik}"));
            let ik_lower = ik.to_ascii_lowercase();
            if ik_lower != ik {
                keys.push(format!("{FRIENDS_STORAGE_KEY}:{chain}:{ik_lower}"));
            }
        }
        keys.push(self.friends_storage_key());
        if let Some(leg) = self.friends_legacy_storage_key() {
            keys.push(leg);
        }
        keys.push(FRIENDS_STORAGE_KEY.to_string());
        for key in keys {
            let Some(raw) = self.durable.get(&key) else {
                continue;
            };
            let Ok(list) = serde_json::from_str::<Vec<FriendRecord>>(&raw) else {
                continue;
            };
            for fr in list {
                let dedupe = fr.identity_key.trim().to_ascii_lowercase();
                if !dedupe.is_empty() && seen.insert(dedupe) {
                    out.push(fr);
                }
            }
        }
        out.sort_by_key(|a| a.label.to_ascii_lowercase());
        out
    }

    pub fn add_friend(
        &self,
        recipient: &str,
        custom_label: Option<&str>,
    ) -> Result<FriendRecord, String> {
        let parsed = crate::machines::classify_recipient(recipient).ok_or_else(|| {
            "Enter a valid $handle, peerpay: URI, or 66-hex wallet key.".to_string()
        })?;
        let (identity_key, handle, default_label) = match parsed {
            crate::machines::RecipientKind::PeerPay { identity_key }
            | crate::machines::RecipientKind::IdentityKey(identity_key) => {
                let lbl = custom_label
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .unwrap_or_else(|| truncate_mid(&identity_key, 8));
                (identity_key, None, lbl)
            }
            crate::machines::RecipientKind::Handle(h) => {
                let display = format!("${h}");
                (display.clone(), Some(display.clone()), display)
            }
            crate::machines::RecipientKind::P2pkhAddress(addr) => {
                let lbl = custom_label
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .unwrap_or_else(|| truncate_mid(&addr, 8));
                (addr, None, lbl)
            }
        };

        let scoped = self.friends_storage_key();
        let legacy = self.friends_legacy_storage_key();
        let now = now_ms();
        let res = self.durable
            .update_json::<Vec<FriendRecord>, _, _>(
                &scoped,
                || {
                    legacy
                        .as_deref()
                        .and_then(|k| self.durable.get(k))
                        .and_then(|s| serde_json::from_str::<Vec<FriendRecord>>(&s).ok())
                        .unwrap_or_default()
                },
                |list| {
                if let Some(existing) = list.iter().find(|f| f.identity_key == identity_key) {
                    return Err(format!(
                        "Already in your friends list as {}.",
                        existing.label
                    ));
                }
                let rec = FriendRecord {
                    id: format!("fr-{now}-{}", list.len() + 1),
                    label: default_label,
                    identity_key,
                    created_at: now,
                    handle,
                    messagebox: None,
                };
                list.push(rec.clone());
                Ok(rec)
            });
        if res.is_ok() {
            self.schedule_account_metadata_sync();
        }
        res
    }

    /// Save (or backfill handle/messagebox metadata on) a cryptographically verified
    /// BRC-169 handle contact.
    pub fn add_verified_handle_friend(
        &self,
        identity_key: &str,
        handle: &str,
        display: &str,
        messagebox: Option<&str>,
    ) -> Result<FriendRecord, String> {
        let norm_ik = identity_key.trim().to_ascii_lowercase();
        handcash_primitives::keys::parse_public_key_hex(&norm_ik)
            .map_err(|e| format!("Invalid identity key: {e}"))?;
        let clean_handle = handle
            .trim()
            .trim_start_matches("@$")
            .trim_start_matches('$')
            .trim_start_matches('@')
            .to_ascii_lowercase();
        if clean_handle.is_empty() {
            return Err("Handle cannot be empty.".into());
        }
        let stored_handle = format!("${clean_handle}");
        let label = {
            let t = display.trim();
            if t.is_empty() {
                stored_handle.clone()
            } else {
                t.to_string()
            }
        };
        let stored_mb = messagebox
            .map(str::trim)
            .filter(|s| handcash_shell::bridge_protocol::is_allowed_https_or_loopback_url(s))
            .map(ToString::to_string);
        let scoped = self.friends_storage_key();
        let legacy = self.friends_legacy_storage_key();
        let now = now_ms();
        let res = self.durable
            .update_json::<Vec<FriendRecord>, _, _>(
                &scoped,
                || {
                    legacy
                        .as_deref()
                        .and_then(|k| self.durable.get(k))
                        .and_then(|s| serde_json::from_str::<Vec<FriendRecord>>(&s).ok())
                        .unwrap_or_default()
                },
                |list| {
                if let Some(existing) = list
                    .iter_mut()
                    .find(|f| f.identity_key.trim().eq_ignore_ascii_case(&norm_ik))
                {
                    let mut updated = false;
                    if existing.handle.is_none() {
                        existing.handle = Some(stored_handle.clone());
                        updated = true;
                    }
                    if existing.messagebox.is_none() && stored_mb.is_some() {
                        existing.messagebox = stored_mb.clone();
                        updated = true;
                    }
                    if updated {
                        return Ok(existing.clone());
                    }
                    return Err(format!(
                        "Already in your friends list as {}.",
                        existing.label
                    ));
                }
                let rec = FriendRecord {
                    id: format!("fr-{now}-{}", list.len() + 1),
                    label,
                    identity_key: norm_ik,
                    created_at: now,
                    handle: Some(stored_handle),
                    messagebox: stored_mb,
                };
                list.push(rec.clone());
                Ok(rec)
            });
        if res.is_ok() {
            self.schedule_account_metadata_sync();
        }
        res
    }

    pub fn update_friend_label(&self, id: &str, new_label: &str) -> Result<FriendRecord, String> {
        let trimmed = new_label.trim();
        if trimmed.is_empty() {
            return Err("Contact name cannot be empty.".into());
        }
        let scoped = self.friends_storage_key();
        let legacy = self.friends_legacy_storage_key();
        let res = self.durable
            .update_json::<Vec<FriendRecord>, _, _>(
                &scoped,
                || {
                    legacy
                        .as_deref()
                        .and_then(|k| self.durable.get(k))
                        .and_then(|s| serde_json::from_str::<Vec<FriendRecord>>(&s).ok())
                        .unwrap_or_default()
                },
                |list| {
                let Some(pos) = list.iter().position(|f| f.id == id) else {
                    return Err("Friend not found.".into());
                };
                if list[pos].handle.is_some() {
                    return Err("Handle contacts cannot be renamed.".into());
                }
                list[pos].label = trimmed.to_string();
                Ok(list[pos].clone())
            });
        if res.is_ok() {
            self.schedule_account_metadata_sync();
        }
        res
    }

    pub fn remove_friend(&self, id: &str) -> Result<(), String> {
        let scoped = self.friends_storage_key();
        let legacy = self.friends_legacy_storage_key();
        let removed_ik = self.durable
            .update_json::<Vec<FriendRecord>, _, _>(
                &scoped,
                || {
                    legacy
                        .as_deref()
                        .and_then(|k| self.durable.get(k))
                        .and_then(|s| serde_json::from_str::<Vec<FriendRecord>>(&s).ok())
                        .unwrap_or_default()
                },
                |list| {
                let Some(pos) = list.iter().position(|f| f.id == id) else {
                    return Err("Friend not found.".into());
                };
                let ik = list.remove(pos).identity_key;
                Ok(ik)
            })?;
        if let Some(s) = self.current_session_summary() {
            crate::account_metadata::record_account_tombstone(
                &self.durable,
                &s.chain,
                s.account_index,
                &s.identity_key,
                "friends",
                &removed_ik,
            );
        }
        self.schedule_account_metadata_sync();
        Ok(())
    }

    fn connected_apps_storage_key(&self) -> String {
        if let Some(s) = self.current_session_summary() {
            crate::account_metadata::account_scoped_key(
                CONNECTED_APPS_STORAGE_KEY,
                &s.chain,
                s.account_index,
                &s.identity_key,
            )
        } else {
            CONNECTED_APPS_STORAGE_KEY.to_string()
        }
    }

    fn connected_apps_legacy_storage_key(&self) -> Option<String> {
        self.current_session_summary().map(|s| {
            format!(
                "{CONNECTED_APPS_STORAGE_KEY}:{}:{}",
                s.chain,
                s.identity_key.trim().to_ascii_lowercase()
            )
        })
    }

    /// Read persisted BRC-73/116 monthly spendingAuthorization grant keyed by (canonical_origin, account).
    pub fn get_spending_authorization_grant(&self, origin: &str) -> Option<(u64, String, i64)> {
        let key = if let Some(s) = self.current_session_summary() {
            format!("handcash.spendingAuthorization.v1:wallet:{}:{}:{}", s.chain, s.account_index, s.identity_key.trim().to_ascii_lowercase())
        } else {
            return None;
        };
        let raw = self.durable.get(&key)?;
        let map: serde_json::Value = serde_json::from_str(&raw).ok()?;
        let canon = crate::brc100_native::canonical_origin_grant_key(origin);
        let entry = map.get(&canon)?;
        let amount = entry.get("amountSats").and_then(|v| v.as_u64()).filter(|&n| n > 0)?;
        let desc = entry.get("description").and_then(|v| v.as_str()).unwrap_or_default().to_string();
        let granted_at = entry.get("grantedAt").and_then(|v| v.as_i64()).unwrap_or(0);
        Some((amount, desc, granted_at))
    }

    /// Persist a BRC-73/116 monthly spendingAuthorization grant keyed by (canonical_origin, account).
    pub fn set_spending_authorization_grant(&self, origin: &str, amount_sats: u64, description: &str) {
        let Some(s) = self.current_session_summary() else { return; };
        if amount_sats == 0 { return; }
        let key = format!("handcash.spendingAuthorization.v1:wallet:{}:{}:{}", s.chain, s.account_index, s.identity_key.trim().to_ascii_lowercase());
        let canon = crate::brc100_native::canonical_origin_grant_key(origin);
        let desc = description.trim().to_string();
        let _ = self.durable.update_json::<serde_json::Map<String, serde_json::Value>, _, _>(
            &key,
            serde_json::Map::new,
            |map| {
                map.insert(canon, serde_json::json!({
                    "amountSats": amount_sats,
                    "description": desc,
                    "grantedAt": now_ms(),
                }));
                Ok(())
            },
        );
        self.schedule_account_metadata_sync();
    }

    /// Sum satoshis spent (settled + in-flight) by (canonical_origin, account) since since_ms.
    pub fn get_origin_spent_sats_since(&self, origin: &str, since_ms: i64) -> u64 {
        crate::brc100_native::get_origin_spent_sats_since(self, origin, since_ms)
    }

    /// Signal the UI that a local BRC-100 app requested access while the wallet is locked.
    pub fn request_unlock_for_bridge(&self) {
        let _ = self.durable.set("handcash.bridge.unlockRequestedAt", &now_ms().to_string(), false);
        self.notify_snapshot_changed();
    }

    fn auto_pay_storage_key(&self) -> String {
        if let Some(s) = self.current_session_summary() {
            crate::account_metadata::account_scoped_key(
                AUTO_PAY_STORAGE_KEY,
                &s.chain,
                s.account_index,
                &s.identity_key,
            )
        } else {
            AUTO_PAY_STORAGE_KEY.to_string()
        }
    }

    fn auto_pay_legacy_storage_key(&self) -> Option<String> {
        self.current_session_summary().map(|s| {
            format!("{AUTO_PAY_STORAGE_KEY}:{}:{}", s.chain, s.identity_key.trim().to_ascii_lowercase())
        })
    }

    /// Read persisted BRC-100 auto-pay settings keyed by (canonical_origin, account).
    pub fn get_auto_pay_settings(&self, origin: &str) -> Option<AutoPayRecord> {
        let scoped = self.auto_pay_storage_key();
        let raw = self
            .durable
            .get(&scoped)
            .or_else(|| self.auto_pay_legacy_storage_key().and_then(|k| self.durable.get(&k)))?;
        let map: std::collections::HashMap<String, AutoPayRecord> = serde_json::from_str(&raw).ok()?;
        let canon = crate::brc100_native::canonical_origin_grant_key(origin);
        map.get(&canon).cloned()
    }

    /// Persist BRC-100 auto-pay settings keyed by (canonical_origin, account).
    /// Rejects zero, negative, non-finite, or out-of-range limits when enabling auto-pay.
    pub fn set_auto_pay_settings(
        &self,
        origin: &str,
        enabled: bool,
        max_usd: f64,
        window_hours: u32,
    ) -> Result<(), String> {
        if enabled {
            if !max_usd.is_finite() || max_usd <= 0.0 {
                return Err("Auto-pay max USD must be a positive finite number.".into());
            }
            if window_hours == 0 || window_hours > 744 {
                return Err("Auto-pay window hours must be between 1 and 744.".into());
            }
        }
        let scoped = self.auto_pay_storage_key();
        let legacy = self.auto_pay_legacy_storage_key();
        let canon = crate::brc100_native::canonical_origin_grant_key(origin);
        let safe_usd = if enabled { max_usd } else if max_usd.is_finite() && max_usd > 0.0 { max_usd } else { 0.0 };
        let safe_hours = if enabled { window_hours } else { window_hours.min(744) };
        self.durable
            .update_json::<std::collections::HashMap<String, AutoPayRecord>, _, _>(
                &scoped,
                || {
                    legacy
                        .as_deref()
                        .and_then(|k| self.durable.get(k))
                        .and_then(|s| serde_json::from_str::<std::collections::HashMap<String, AutoPayRecord>>(&s).ok())
                        .unwrap_or_default()
                },
                |map| {
                    map.insert(
                        canon,
                        AutoPayRecord {
                            enabled,
                            max_usd: safe_usd,
                            window_hours: safe_hours,
                            updated_at: now_ms(),
                        },
                    );
                    Ok(())
                },
            )
            .map_err(|_| "Failed to save auto-pay settings.".to_string())?;
        self.schedule_account_metadata_sync();
        self.notify_snapshot_changed();
        Ok(())
    }

    fn cached_connected_apps(&self) -> Arc<Vec<(String, ConnectedAppRecord)>> {
        let scoped = self.connected_apps_storage_key();
        if let Ok(cache) = self.connected_apps_cache.lock() {
            if let Some((ref key, ref entries)) = *cache {
                if key == &scoped {
                    return Arc::clone(entries);
                }
            }
        }
        let raw = self
            .durable
            .get(&scoped)
            .or_else(|| self.connected_apps_legacy_storage_key().and_then(|k| self.durable.get(&k)));
        let mut list: Vec<ConnectedAppRecord> = raw
            .and_then(|s| serde_json::from_str::<Vec<ConnectedAppRecord>>(&s).ok())
            .unwrap_or_default();
        list.sort_by_key(|a| std::cmp::Reverse(a.connected_at));
        let entries: Arc<Vec<(String, ConnectedAppRecord)>> = Arc::new(
            list.into_iter()
                .map(|a| {
                    let key = crate::brc100_native::canonical_origin_grant_key(&a.origin);
                    (key, a)
                })
                .collect(),
        );
        if let Ok(mut cache) = self.connected_apps_cache.lock() {
            *cache = Some((scoped, Arc::clone(&entries)));
        }
        entries
    }

    pub(crate) fn invalidate_connected_apps_cache(&self) {
        if let Ok(mut cache) = self.connected_apps_cache.lock() {
            *cache = None;
        }
    }

    /// Fast hot-path lookup of a non-expired connected BRC-100 app by canonical grant key (scheme + host + caller namespace).
    pub fn find_connected_app_by_host(&self, origin: &str) -> Option<ConnectedAppRecord> {
        let target = crate::brc100_native::canonical_origin_grant_key(origin);
        let entries = self.cached_connected_apps();
        let now = now_ms();
        entries
            .iter()
            .find(|(key, app)| {
                key == &target && app.expires_at.map(|exp| exp > now).unwrap_or(true)
            })
            .map(|(_, app)| app.clone())
    }

    /// Read connected BRC-100 apps from durable store (1:1 with `src/wallet/permissions.ts`).
    pub fn list_connected_apps(&self) -> Vec<ConnectedAppRecord> {
        let entries = self.cached_connected_apps();
        let now = now_ms();
        entries
            .iter()
            .filter(|(_, a)| a.expires_at.map(|exp| exp > now).unwrap_or(true))
            .map(|(_, a)| a.clone())
            .collect()
    }

    pub fn save_connected_app(&self, record: ConnectedAppRecord) -> Result<(), String> {
        let scoped = self.connected_apps_storage_key();
        let legacy = self.connected_apps_legacy_storage_key();
        let norm = crate::brc100_native::canonical_origin_grant_key(&record.origin);
        self.durable
            .update_json::<Vec<ConnectedAppRecord>, _, _>(
                &scoped,
                || {
                    legacy
                        .as_deref()
                        .and_then(|k| self.durable.get(k))
                        .and_then(|s| serde_json::from_str::<Vec<ConnectedAppRecord>>(&s).ok())
                        .unwrap_or_default()
                },
                |list| {
                list.retain(|a| crate::brc100_native::canonical_origin_grant_key(&a.origin) != norm);
                list.insert(0, record);
                Ok(())
            })
            .map_err(|_| "Failed to save connected apps.".to_string())?;
        self.invalidate_connected_apps_cache();
        self.schedule_account_metadata_sync();
        self.notify_snapshot_changed();
        Ok(())
    }

    pub fn set_connected_app_accept_incoming(&self, origin: &str, enabled: bool) -> Result<(), String> {
        let scoped = self.connected_apps_storage_key();
        let legacy = self.connected_apps_legacy_storage_key();
        let norm = crate::brc100_native::canonical_origin_grant_key(origin);
        self.durable
            .update_json::<Vec<ConnectedAppRecord>, _, _>(
                &scoped,
                || {
                    legacy
                        .as_deref()
                        .and_then(|k| self.durable.get(k))
                        .and_then(|s| serde_json::from_str::<Vec<ConnectedAppRecord>>(&s).ok())
                        .unwrap_or_default()
                },
                |list| {
                let mut updated = false;
                for app in list.iter_mut() {
                    if crate::brc100_native::canonical_origin_grant_key(&app.origin) == norm {
                        app.accept_incoming_funds = Some(enabled);
                        updated = true;
                    }
                }
                if !updated {
                    return Err("App not found.".into());
                }
                Ok(())
            })?;
        self.invalidate_connected_apps_cache();
        self.schedule_account_metadata_sync();
        self.notify_snapshot_changed();
        Ok(())
    }

    pub fn revoke_connected_app(&self, origin: &str) -> Result<(), String> {
        let scoped = self.connected_apps_storage_key();
        let legacy = self.connected_apps_legacy_storage_key();
        let norm = crate::brc100_native::canonical_origin_grant_key(origin);
        crate::brc100_native::revoke_session_grant(origin);
        crate::brc100_native::purge_origin_spending_state(self, origin);
        self.durable
            .update_json::<Vec<ConnectedAppRecord>, _, _>(
                &scoped,
                || {
                    legacy
                        .as_deref()
                        .and_then(|k| self.durable.get(k))
                        .and_then(|s| serde_json::from_str::<Vec<ConnectedAppRecord>>(&s).ok())
                        .unwrap_or_default()
                },
                |list| {
                let before = list.len();
                list.retain(|a| crate::brc100_native::canonical_origin_grant_key(&a.origin) != norm);
                if list.len() == before {
                    return Err("App not found.".into());
                }
                Ok(())
            })?;
        if let Some(s) = self.current_session_summary() {
            crate::account_metadata::record_account_tombstone(
                &self.durable,
                &s.chain,
                s.account_index,
                &s.identity_key,
                "connectedApps",
                origin,
            );
            crate::account_metadata::record_account_tombstone(
                &self.durable,
                &s.chain,
                s.account_index,
                &s.identity_key,
                "connectedApps",
                &norm,
            );
        }
        self.invalidate_connected_apps_cache();
        self.schedule_account_metadata_sync();
        if let Some(summary) = self.current_session_summary() {
            let name = norm.strip_prefix("www.").unwrap_or(&norm);
            self.record_wallet_event(
                &summary,
                Some(origin),
                "disconnect",
                &format!("Disconnected {name}"),
                None,
            );
        } else {
            self.notify_snapshot_changed();
        }
        Ok(())
    }

    /// List all BRC-208 vault sub-accounts from `handcash.vault-accounts.v1:<masterIdentityKey>`.
    pub fn list_vault_accounts(&self) -> Vec<VaultAccountRow> {
        let Some(master_ik) = self
            .session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|active| active.vault.record.identity_key.clone())
        else {
            return Vec::new();
        };
        let key = format!("{VAULT_ACCOUNTS_PREFIX}{master_ik}");
        let mut rows = Vec::new();
        if let Some(raw) = self.durable.get(&key) {
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                if let Some(arr) = v.get("accounts").and_then(Value::as_array) {
                    for item in arr {
                        let idx = item.get("index").and_then(Value::as_u64).unwrap_or(0) as u32;
                        let name = item
                            .get("name")
                            .and_then(Value::as_str)
                            .filter(|s| !s.trim().is_empty())
                            .map(ToString::to_string)
                            .unwrap_or_else(|| {
                                if idx == 0 {
                                    "Primary".into()
                                } else {
                                    format!("Wallet {idx}")
                                }
                            });
                        let ik = item
                            .get("identityKey")
                            .and_then(Value::as_str)
                            .unwrap_or(&master_ik)
                            .to_string();
                        let held_here = item
                            .get("holding")
                            .and_then(|h| h.get("kind"))
                            .and_then(Value::as_str)
                            .map(|k| k == "here")
                            .unwrap_or(true);
                        rows.push(VaultAccountRow {
                            index: idx,
                            name,
                            identity_key: ik,
                            held_here,
                        });
                    }
                }
            }
        }
        if !rows.iter().any(|r| r.index == 0) {
            rows.insert(
                0,
                VaultAccountRow {
                    index: 0,
                    name: "Primary".into(),
                    identity_key: master_ik,
                    held_here: true,
                },
            );
        }
        rows.sort_by_key(|r| r.index);
        rows
    }

    /// Reserve a monotonic switch sequence for latest-switch-wins UI serialization.
    pub fn begin_switch_request(&self) -> u64 {
        self.switch_target_seq
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            .wrapping_add(1)
    }

    /// Switch the active BRC-208 vault sub-account on this device only if `request_seq`
    /// is still the latest requested switch. Returns `Ok(None)` when superseded by a newer switch.
    pub fn switch_vault_account_if_latest(
        &self,
        target_index: u32,
        request_seq: u64,
    ) -> Result<Option<SessionSummary>, String> {
        let _switch_guard = self.switch_lock.lock().unwrap_or_else(|e| e.into_inner());
        if self
            .switch_target_seq
            .load(std::sync::atomic::Ordering::Acquire)
            != request_seq
        {
            return Ok(None);
        }
        self.switch_vault_account_locked(target_index).map(Some)
    }

    /// Switch the active BRC-208 vault sub-account on this device.
    /// Fails closed if `target_index` is listed as held on another device (BRC-249).
    pub fn switch_vault_account(&self, target_index: u32) -> Result<SessionSummary, String> {
        let _ = self.begin_switch_request();
        let _switch_guard = self.switch_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.switch_vault_account_locked(target_index)
    }

    fn switch_vault_account_locked(&self, target_index: u32) -> Result<SessionSummary, String> {
        let (master_ik, chain, handle, root_address, has_mnemonic, derivation, acc_key, bill_root) = {
            let guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
            let active = guard
                .as_ref()
                .ok_or_else(|| "Unlock the vault before switching wallets.".to_string())?;
            let acc_key = active
                .vault
                .master
                .account_private_key(target_index)
                .map_err(|e| e.to_string())?;
            let bill_root = active.vault.master.unexposed_bill_root(target_index).ok();
            (
                active.vault.record.identity_key.clone(),
                active.vault.record.chain.clone(),
                active.vault.record.handle.clone(),
                active.vault.record.address.clone(),
                active.vault.mnemonic.is_some(),
                active.summary.derivation.clone(),
                acc_key,
                bill_root,
            )
        };
        let testnet = chain != "main";

        // BRC-249 guard (HC-S30-05): fail closed on missing/corrupt vault-accounts store
        // for non-primary accounts and never activate a signing engine for an account held elsewhere.
        let store_key = format!("{VAULT_ACCOUNTS_PREFIX}{master_ik}");
        match self.durable.try_get(&store_key) {
            Ok(Some(raw)) => {
                let v = serde_json::from_str::<Value>(&raw).map_err(|_| {
                    "Vault accounts store is unreadable; refusing to switch wallets.".to_string()
                })?;
                let arr = v.get("accounts").and_then(Value::as_array).ok_or_else(|| {
                    "Vault accounts store is malformed; refusing to switch wallets.".to_string()
                })?;
                match arr.iter().find(|a| {
                    a.get("index").and_then(Value::as_u64) == Some(target_index as u64)
                }) {
                    Some(item) => {
                        let held_here = item
                            .get("holding")
                            .and_then(|h| h.get("kind"))
                            .and_then(Value::as_str)
                            .map(|k| k == "here")
                            .unwrap_or(true);
                        if !held_here {
                            return Err(
                                "This wallet is held by another device. Move it here from the wallet menu first."
                                    .into(),
                            );
                        }
                    }
                    None if target_index != 0 => {
                        return Err(
                            "Vault account entry is missing; refusing to switch wallets.".into(),
                        );
                    }
                    None => {}
                }
            }
            Ok(None) if target_index != 0 => {
                return Err(
                    "Vault accounts store is missing; refusing to switch to sub-account.".into(),
                );
            }
            Ok(None) => {}
            Err(e) => {
                return Err(format!(
                    "Could not read vault accounts store; refusing to switch wallets: {e}"
                ));
            }
        }

        let active_ik = acc_key.public_key_hex().map_err(|e| e.to_string())?;
        let address = if target_index == 0 {
            root_address
        } else {
            acc_key.p2pkh_address(testnet).map_err(|e| e.to_string())?
        };
        let deriver = KeyDeriver::new(acc_key);
        let account_id = format!("{chain}:{active_ik}");
        let toolbox_db_name = self.resolve_toolbox_db_name(&chain, &handle, target_index);
        let activated = self
            .engine
            .activate_account(&account_id)
            .map_err(|e| e.to_string())?;
        if let Some(bill_root) = bill_root {
            let _ = self.engine.set_active_keys(
                &account_id,
                activated.generation,
                deriver.clone(),
                bill_root,
            );
        }
        crate::brc100_native::revoke_pending_handcash_imports(None);

        // Atomically persist `activeIndex` (clearing `viewedIndex`) via DurableStore::update (HC-S30-05).
        let master_ik_for_update = master_ik.clone();
        let active_ik_for_update = active_ik.clone();
        self.durable.update(&store_key, |current| {
            let mut store_val = match current {
                Some(raw) => serde_json::from_str::<Value>(&raw)
                    .map_err(|e| format!("corrupt vault accounts store: {e}"))?,
                None if target_index == 0 => serde_json::json!({
                    "version": 1,
                    "masterIdentityKey": master_ik_for_update,
                    "activeIndex": 0,
                    "accounts": [{
                        "index": 0,
                        "name": "Primary",
                        "identityKey": master_ik_for_update,
                        "holding": { "kind": "here" }
                    }]
                }),
                None => {
                    return Err(
                        "Vault accounts store is missing; refusing to update active wallet.".into(),
                    );
                }
            };
            let arr = store_val
                .get_mut("accounts")
                .and_then(Value::as_array_mut)
                .ok_or_else(|| "Vault accounts store missing accounts array.".to_string())?;
            let has_target = arr
                .iter()
                .any(|a| a.get("index").and_then(Value::as_u64) == Some(target_index as u64));
            if !has_target {
                if target_index == 0 {
                    arr.push(serde_json::json!({
                        "index": 0,
                        "name": "Primary",
                        "identityKey": active_ik_for_update,
                        "holding": { "kind": "here" }
                    }));
                } else {
                    return Err(
                        "Vault account entry is missing; refusing to update active wallet.".into(),
                    );
                }
            }
            if let Some(obj) = store_val.as_object_mut() {
                obj.insert("activeIndex".into(), Value::from(target_index));
                obj.remove("viewedIndex");
            }
            let encoded = serde_json::to_string(&store_val).map_err(|e| e.to_string())?;
            Ok(Some(encoded))
        })?;

        let summary = SessionSummary {
            handle: handcash_primitives::vault::sanitize_vault_handle(&handle),
            chain,
            address,
            identity_key: active_ik,
            account_id,
            account_index: target_index,
            toolbox_db_name,
            generation: activated.generation,
            has_mnemonic,
            derivation,
        };
        let migrated_root = deriver.root_key().clone();
        {
            let mut guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
            let active = guard
                .as_mut()
                .ok_or_else(|| "Vault was locked while switching wallets.".to_string())?;
            if active.vault.record.identity_key != master_ik {
                return Err("Vault changed while switching wallets.".to_string());
            }
            active.deriver = deriver;
            active.summary = summary.clone();
        }
        let _ = self.migrate_legacy_plaintext_issuer_keys(&summary, &migrated_root);
        self.brc100.set_account_context(Some(format!(
            "{}:{}:{}:{}",
            summary.identity_key, summary.account_id, summary.account_index, summary.generation
        )));
        if let Ok(mut asked) = self.meta_backfill_asked.lock() {
            asked.clear();
        }
        if let Ok(mut art) = self.item_art_mem.lock() {
            art.clear();
        }
        if let Ok(mut cache) = self.toolbox_item_cache.lock() {
            cache.clear();
        }
        if let Ok(mut blob_art) = self.engine_blob_art_cache.lock() {
            blob_art.clear();
        }
        if let Ok(mut bnt_ledgers) = self.bnt_ledger_cache.lock() {
            bnt_ledgers.clear();
        }
        crate::ui::collectables::clear_global_group_cache();
        self.notify_snapshot_changed();
        let log_label = if summary.handle.is_empty() {
            summary.identity_key.chars().take(12).collect::<String>()
        } else {
            format!("${}", summary.handle)
        };
        self.host_log.append(
            "info",
            "native-app",
            &format!(
                "switched to sub-account #{} ({}, gen={})",
                summary.account_index, log_label, summary.generation
            ),
        );
        Ok(summary)
    }

    /// Create and activate a new BRC-208 vault sub-account on this device.
    /// Uses atomic `DurableStore::update_with` so concurrent callers cannot collide on index (HC-S30-05).
    pub fn create_vault_account(&self) -> Result<(VaultAccountRow, SessionSummary), String> {
        let (master_ik, master) = {
            let guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
            let active = guard
                .as_ref()
                .ok_or_else(|| "Unlock the vault before creating a wallet.".to_string())?;
            (
                active.vault.record.identity_key.clone(),
                active.vault.master.clone(),
            )
        };
        let store_key = format!("{VAULT_ACCOUNTS_PREFIX}{master_ik}");
        let (next_index, name, new_ik) = self.durable.update_with(&store_key, |current| {
            let mut store_val = match current {
                Some(raw) => serde_json::from_str::<Value>(&raw)
                    .map_err(|e| format!("Vault accounts store is corrupt: {e}"))?,
                None => serde_json::json!({
                    "version": 1,
                    "masterIdentityKey": master_ik,
                    "activeIndex": 0,
                    "accounts": [{
                        "index": 0,
                        "name": "Primary",
                        "identityKey": master_ik,
                        "holding": { "kind": "here" }
                    }]
                }),
            };
            let arr = store_val
                .get_mut("accounts")
                .and_then(Value::as_array_mut)
                .ok_or_else(|| "Vault accounts store missing accounts array.".to_string())?;
            let next_index = arr
                .iter()
                .filter_map(|a| a.get("index").and_then(Value::as_u64))
                .max()
                .map(|m| (m + 1) as u32)
                .unwrap_or(1);
            let new_ik = master
                .account_identity_key(next_index)
                .map_err(|e| e.to_string())?;
            let name = format!("Wallet {next_index}");
            arr.push(serde_json::json!({
                "index": next_index,
                "name": name,
                "identityKey": new_ik,
                "holding": { "kind": "here" }
            }));
            let encoded = serde_json::to_string(&store_val).map_err(|e| e.to_string())?;
            Ok((Some(encoded), (next_index, name, new_ik)))
        })?;
        let summary = self.switch_vault_account(next_index)?;
        let row = VaultAccountRow {
            index: next_index,
            name,
            identity_key: new_ik,
            held_here: true,
        };
        Ok((row, summary))
    }

    /// Read the persisted read-only viewed account index (when the user last selected an
    /// elsewhere-held wallet). Clears and returns `None` if that account is now held locally
    /// or equals the active signing account.
    pub fn persisted_viewed_account_index(&self) -> Option<u32> {
        let (master_ik, signing_idx) = {
            let guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
            let active = guard.as_ref()?;
            (active.vault.record.identity_key.clone(), active.summary.account_index)
        };
        let store_key = format!("{VAULT_ACCOUNTS_PREFIX}{master_ik}");
        let raw = self.durable.get(&store_key)?;
        let v = serde_json::from_str::<Value>(&raw).ok()?;
        let idx = v.get("viewedIndex").and_then(Value::as_u64)? as u32;
        if idx == signing_idx {
            self.set_persisted_viewed_account_index(None);
            return None;
        }
        let still_elsewhere = self
            .list_vault_accounts()
            .into_iter()
            .find(|a| a.index == idx)
            .is_some_and(|a| !a.held_here);
        if still_elsewhere {
            Some(idx)
        } else {
            self.set_persisted_viewed_account_index(None);
            None
        }
    }

    /// Persist or clear the currently viewed (elsewhere-held) account index across restarts
    /// without mutating `activeIndex` or activating a signing engine.
    /// Migrated to atomic `DurableStore::update`; fails closed when the vault-accounts entry is missing (HC-S30-05).
    pub fn set_persisted_viewed_account_index(&self, target_index: Option<u32>) {
        let Some(master_ik) = self
            .session
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|a| a.vault.record.identity_key.clone()))
        else {
            return;
        };
        let store_key = format!("{VAULT_ACCOUNTS_PREFIX}{master_ik}");
        let _ = self.durable.update(&store_key, |current| {
            let Some(raw) = current else {
                return Ok(None);
            };
            let mut store_val = serde_json::from_str::<Value>(&raw)
                .map_err(|e| format!("corrupt vault accounts store: {e}"))?;
            let obj = store_val
                .as_object_mut()
                .ok_or_else(|| "vault accounts store must be an object".to_string())?;
            match target_index {
                Some(idx) => {
                    obj.insert("viewedIndex".into(), Value::from(idx));
                }
                None => {
                    obj.remove("viewedIndex");
                }
            }
            let encoded = serde_json::to_string(&store_val).map_err(|e| e.to_string())?;
            Ok(Some(encoded))
        });
    }

    pub fn subscribe_patches(&self) -> watch::Receiver<u64> {
        self.patch_tx.subscribe()
    }

    pub fn bump_patch(&self) {
        let next = self.patch_tx.borrow().wrapping_add(1);
        let _ = self.patch_tx.send(next);
    }

    /// Unified network opt-out kill-switch (1:1 with `src/wallet/networkPrefs.ts`).
    pub fn is_network_disabled(&self) -> bool {
        self.durable
            .get(NETWORK_DISABLED_STORAGE_KEY)
            .as_deref()
            == Some("true")
    }

    pub fn set_network_disabled(&self, disabled: bool) {
        if disabled {
            let _ = self.durable.set(NETWORK_DISABLED_STORAGE_KEY, "true", false);
        } else {
            let _ = self.durable.remove(NETWORK_DISABLED_STORAGE_KEY);
        }
    }

    /// Onboarding cloud migration checkpoint (1:1 with `src/wallet/cloudMigrationIntent.ts`).
    pub fn arm_cloud_migration_intent(&self) -> bool {
        self.durable.set(CLOUD_MIGRATION_INTENT_KEY, "pending", false)
    }

    pub fn peek_cloud_migration_intent(&self) -> bool {
        self.durable
            .get(CLOUD_MIGRATION_INTENT_KEY)
            .as_deref()
            == Some("pending")
    }

    pub fn consume_cloud_migration_intent(&self) -> bool {
        if !self.peek_cloud_migration_intent() {
            return false;
        }
        let _ = self.durable.remove(CLOUD_MIGRATION_INTENT_KEY);
        true
    }

    pub fn cancel_cloud_migration_intent(&self) {
        let _ = self.durable.remove(CLOUD_MIGRATION_INTENT_KEY);
    }

    /// Trigger a non-blocking background sync of missing identity profiles and BAP packages
    /// from connected same-identity peer devices.
    pub fn spawn_sync_identities_from_peers(self: &Arc<Self>) {
        if self.is_network_disabled() {
            return;
        }
        let svc = Arc::clone(self);
        self.engine.runtime_handle().spawn(async move {
            if svc.is_network_disabled() {
                return;
            }
            let _ = crate::device_peer::sync_identities_from_connected_peers(&svc).await;
        });
    }

    /// Immediately ingest any local same-vault pending BRC-29 notices for the active
    /// account and (when online) flush outbound notices across locally held accounts
    /// and poll the active account's remote BRC-29 / BNT inboxes.
    pub fn spawn_poll_brc29_inbox(self: &Arc<Self>) {
        if self.current_session_summary().is_none() {
            return;
        }
        let svc = Arc::clone(self);
        self.engine.runtime_handle().spawn(async move {
            let _ = crate::messagebox::ingest_same_vault_pending_brc29_notices(&svc).await;
            if !svc.is_network_disabled() {
                let _ = crate::messagebox::flush_pending_brc29_payment_notices(&svc).await;
                let _ = crate::messagebox::poll_active_account_brc29_inbox(&svc).await;
                let _ = crate::messagebox::poll_active_account_bnt_inbox(&svc).await;
            }
        });
    }

    /// Begin a tracked background sync scope; clears automatically on drop so loading indicators
    /// can never get stuck on error, cancellation, or panic.
    pub fn begin_sync_scope(
        &self,
        balance: bool,
        activity: bool,
        profile: bool,
        items: bool,
        coins: bool,
    ) -> SyncScopeGuard {
        use std::sync::atomic::Ordering;
        if balance { self.sync_balance_inflight.fetch_add(1, Ordering::AcqRel); }
        if activity { self.sync_activity_inflight.fetch_add(1, Ordering::AcqRel); }
        if profile { self.sync_profile_inflight.fetch_add(1, Ordering::AcqRel); }
        if items { self.sync_items_inflight.fetch_add(1, Ordering::AcqRel); }
        if coins { self.sync_coins_inflight.fetch_add(1, Ordering::AcqRel); }
        self.notify_snapshot_changed();
        SyncScopeGuard {
            balance: balance.then(|| Arc::clone(&self.sync_balance_inflight)),
            activity: activity.then(|| Arc::clone(&self.sync_activity_inflight)),
            profile: profile.then(|| Arc::clone(&self.sync_profile_inflight)),
            items: items.then(|| Arc::clone(&self.sync_items_inflight)),
            coins: coins.then(|| Arc::clone(&self.sync_coins_inflight)),
            patch_tx: self.patch_tx.clone(),
        }
    }

    pub fn current_sync_indicators(&self, balance_known: bool) -> SyncIndicators {
        use std::sync::atomic::Ordering;
        SyncIndicators {
            syncing_balance: self.sync_balance_inflight.load(Ordering::Acquire) > 0,
            syncing_activity: self.sync_activity_inflight.load(Ordering::Acquire) > 0,
            syncing_profile: self.sync_profile_inflight.load(Ordering::Acquire) > 0,
            syncing_items: self.sync_items_inflight.load(Ordering::Acquire) > 0,
            syncing_coins: self.sync_coins_inflight.load(Ordering::Acquire) > 0,
            balance_known,
        }
    }

    /// Triggered when the mobile (Android `onResume`) or desktop app returns to foreground.
    /// Throttled to 2 s so initial launch `onCreate`->`onResume` does not double-fire.
    pub fn on_app_resumed(self: &Arc<Self>) {
        if self.is_network_disabled() || self.current_session_summary().is_none() {
            return;
        }
        let now = now_ms();
        let prev = self
            .last_resume_sync_ms
            .load(std::sync::atomic::Ordering::Relaxed);
        if now - prev < 2_000 {
            return;
        }
        self.last_resume_sync_ms
            .store(now, std::sync::atomic::Ordering::Relaxed);
        let _ = self.engine.record_holding_serve_tick(now as u64);
        let svc = Arc::clone(self);
        self.engine.runtime_handle().spawn(async move {
            if svc.is_network_disabled() || svc.current_session_summary().is_none() {
                return;
            }
            let _guard = svc.begin_sync_scope(true, true, true, false, true);
            let (_, _, _) = tokio::join!(
                crate::native_services::reconcile_vault_holdings(&svc),
                crate::native_services::sync_identity_metadata_now(&svc),
                crate::coin_wallet::refresh_all_coin_wallets(&svc),
            );
            if svc.active_account_spend_refusal().is_none() {
                let _ = crate::messagebox::poll_active_inboxes(&svc, crate::messagebox::InboxPollScope::Payments).await;
                let _ = svc.sync_now_async().await;
            }
        });
    }

    /// Start the BRC-249 background holding service (`startHoldingService` / `HOLDING_SERVE_MS` parity).
    /// Reconciles `holder.json` on unlock, then polls `account-holding` every 5 s for every locally
    /// held account so incoming `release-request`s from other devices are accepted and released
    /// automatically. Stops cleanly when the vault locks.
    pub fn spawn_holding_service(self: &Arc<Self>) {
        if self.is_network_disabled() {
            return;
        }
        if self
            .holding_service_running
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
            )
            .is_err()
        {
            return;
        }
        let svc = Arc::clone(self);
        self.engine.runtime_handle().spawn(async move {
            if !svc.is_network_disabled() {
                let svc_coins = Arc::clone(&svc);
                svc.engine.runtime_handle().spawn(async move {
                    let _coin_guard = svc_coins.begin_sync_scope(false, false, false, false, true);
                    crate::coin_wallet::refresh_all_coin_wallets(&svc_coins).await;
                });
                crate::native_services::reconcile_vault_holdings(&svc).await;
            }
            let mut tick: u64 = 0;
            let mut ticker = tokio::time::interval(std::time::Duration::from_millis(
                crate::native_services::HOLDING_SERVE_MS,
            ));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let aux_poll_inflight = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let meta_refresh_inflight = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let holding_reconcile_inflight = Arc::new(std::sync::atomic::AtomicBool::new(false));
            while svc
                .holding_service_running
                .load(std::sync::atomic::Ordering::SeqCst)
                && svc.current_session_summary().is_some()
            {
                ticker.tick().await;
                if !svc
                    .holding_service_running
                    .load(std::sync::atomic::Ordering::SeqCst)
                    || svc.current_session_summary().is_none()
                {
                    break;
                }
                if !svc.is_network_disabled() {
                    crate::native_services::serve_holding_channels_once(&svc).await;
                    // Poll incoming BRC-29 payment notices and BNT/IPT transfers in parallel every 10 s
                    // (tick % 2 == 0) using a fixed-rate interval so slow calls do not compound sleep drift.
                    if tick % 2 == 0 {
                        let (_, _, _) = tokio::join!(
                            crate::messagebox::flush_pending_brc29_payment_notices(&svc),
                            crate::messagebox::poll_active_account_brc29_inbox(&svc),
                            crate::messagebox::poll_active_account_bnt_inbox(&svc),
                        );
                        // Keep chat/call, swap status, and HTLC polling off the inbox critical path.
                        if aux_poll_inflight
                            .compare_exchange(
                                false,
                                true,
                                std::sync::atomic::Ordering::SeqCst,
                                std::sync::atomic::Ordering::SeqCst,
                            )
                            .is_ok()
                        {
                            let svc_aux = Arc::clone(&svc);
                            let flag = Arc::clone(&aux_poll_inflight);
                            svc.engine.runtime_handle().spawn(async move {
                                if !svc_aux.is_network_disabled() && svc_aux.current_session_summary().is_some() {
                                    if svc_aux.lab_enabled(LabFeature::P2pChatCalls) {
                                        let (_, _) = tokio::join!(
                                            crate::p2p_chat_calls::poll_chat_inbox_once(&svc_aux),
                                            crate::p2p_chat_calls::poll_call_signals_once(&svc_aux),
                                        );
                                    }
                                    let _ = crate::swap_service::refresh_exolix_swap_records(&svc_aux).await;
                                    if svc_aux.lab_enabled(LabFeature::P2pAtomicSwaps) {
                                        crate::swap_settle::serve_swap_settle(&svc_aux, false).await;
                                    }
                                }
                                flag.store(false, std::sync::atomic::Ordering::SeqCst);
                            });
                        }
                    }
                    // Refresh live non-BSV UTXO/Arc USDC balances, metadata, and peer identities every ~60 s off-loop.
                    if tick % 12 == 0 && tick > 0 {
                        if meta_refresh_inflight
                            .compare_exchange(
                                false,
                                true,
                                std::sync::atomic::Ordering::SeqCst,
                                std::sync::atomic::Ordering::SeqCst,
                            )
                            .is_ok()
                        {
                            let svc_meta = Arc::clone(&svc);
                            let flag = Arc::clone(&meta_refresh_inflight);
                            svc.engine.runtime_handle().spawn(async move {
                                if !svc_meta.is_network_disabled() && svc_meta.current_session_summary().is_some() {
                                    let _coin_guard = svc_meta.begin_sync_scope(false, false, false, false, true);
                                    crate::coin_wallet::refresh_all_coin_wallets(&svc_meta).await;
                                    let _ = crate::native_services::sync_identity_metadata_now(&svc_meta).await;
                                    let _ = crate::device_peer::sync_identities_from_connected_peers(&svc_meta).await;
                                }
                                flag.store(false, std::sync::atomic::Ordering::SeqCst);
                            });
                        }
                    }
                    tick = tick.wrapping_add(1);
                    // Re-check holder.json roughly every 5 minutes (60 * 5 s = HOLDING_WATCH_MS) off-loop.
                    if tick % 60 == 0 {
                        if holding_reconcile_inflight
                            .compare_exchange(
                                false,
                                true,
                                std::sync::atomic::Ordering::SeqCst,
                                std::sync::atomic::Ordering::SeqCst,
                            )
                            .is_ok()
                        {
                            let svc_hold = Arc::clone(&svc);
                            let flag = Arc::clone(&holding_reconcile_inflight);
                            svc.engine.runtime_handle().spawn(async move {
                                if !svc_hold.is_network_disabled() && svc_hold.current_session_summary().is_some() {
                                    crate::native_services::reconcile_vault_holdings(&svc_hold).await;
                                }
                                flag.store(false, std::sync::atomic::Ordering::SeqCst);
                            });
                        }
                    }
                    if svc
                        .history_backup_dirty
                        .swap(false, std::sync::atomic::Ordering::SeqCst)
                    {
                        svc.schedule_history_backup_upload(45_000, true);
                    }
                }
            }
            svc.holding_service_running
                .store(false, std::sync::atomic::Ordering::SeqCst);
        });
    }

    /// Trigger a rate-limited, deduped background probe for additional BRC-208 vault
    /// accounts created on other devices (`max_index + 1, ...`). Updates durable
    /// `vault-accounts.v1` and notifies `WalletSnapshot` immediately if any are found.
    pub fn spawn_discover_new_vault_accounts(self: &Arc<Self>) {
        if self.is_network_disabled() || self.current_session_summary().is_none() {
            return;
        }
        let now = now_ms();
        let last = self
            .last_vault_discovery_ms
            .load(std::sync::atomic::Ordering::Relaxed);
        if now - last < 5_000 {
            return;
        }
        if self
            .vault_discovery_inflight
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
            )
            .is_err()
        {
            return;
        }
        self.last_vault_discovery_ms
            .store(now, std::sync::atomic::Ordering::Relaxed);
        let svc = Arc::clone(self);
        self.engine.runtime_handle().spawn(async move {
            let _ = crate::native_services::discover_vault_accounts(&svc, true).await;
            svc.vault_discovery_inflight
                .store(false, std::sync::atomic::Ordering::SeqCst);
        });
    }

    /// If any held collectable has an issuing identity key whose profile is not on this device,
    /// trigger a rate-limited (30 s) background pull from connected peer devices.
    /// Runs off the UI thread so large inventories never stall initial mount.
    pub fn maybe_sync_missing_identities_from_peers(
        self: &Arc<Self>,
        chain: &str,
        snap: &WalletSnapshot,
    ) {
        if snap.items.is_empty() || self.is_network_disabled() {
            return;
        }
        let now = now_ms();
        let prev = self
            .last_peer_identity_sync_ms
            .load(std::sync::atomic::Ordering::Relaxed);
        if now.saturating_sub(prev) < 30_000 {
            return;
        }
        let svc = Arc::clone(self);
        let chain = chain.to_string();
        let snap = snap.clone();
        self.engine.runtime_handle().spawn_blocking(move || {
            let mut resolver = svc.issuer_display_context(&chain);
            let mut seen: HashSet<(String, Option<String>, bool)> = HashSet::new();
            let has_unknown_issuer = snap.items.iter().any(|item| {
                let meta = snap.item_meta.get(&item.outpoint);
                let key = item
                    .issuer_key
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| {
                        meta.and_then(|m| m.signer.as_deref())
                            .filter(|s| !s.trim().is_empty())
                    });
                let Some(key) = key else {
                    return false;
                };
                let bap_id = meta
                    .and_then(|m| m.bap_id.as_deref())
                    .filter(|s| !s.trim().is_empty());
                let attested = meta.is_some_and(|m| m.issuer_attested);
                if !seen.insert((key.to_string(), bap_id.map(ToString::to_string), attested)) {
                    return false;
                }
                matches!(
                    resolver.resolve(key, bap_id, attested).state,
                    "key" | "claim" | "unconfirmed"
                )
            });
            if !has_unknown_issuer {
                return;
            }
            let now = now_ms();
            let prev = svc
                .last_peer_identity_sync_ms
                .load(std::sync::atomic::Ordering::Relaxed);
            if now.saturating_sub(prev) < 30_000 {
                return;
            }
            if svc
                .last_peer_identity_sync_ms
                .compare_exchange(
                    prev,
                    now,
                    std::sync::atomic::Ordering::AcqRel,
                    std::sync::atomic::Ordering::Relaxed,
                )
                .is_ok()
            {
                svc.spawn_sync_identities_from_peers();
            }
        });
    }

    pub fn subscribe_theme(&self) -> watch::Receiver<ResolvedTheme> {
        self.theme_tx.subscribe()
    }

    fn start_theme_watcher(&self) {
        let tx = self.theme_tx.clone();
        omarchy_theme::start_watcher(move |_snap| {
            let _ = tx.send(read_resolved_theme());
        });
    }

    pub fn start_bridge(&self) {
        self.brc100.start_if_needed();
    }

    pub fn local_bridge_http_url(&self) -> String {
        let snap = self.brc100.status_snapshot();
        snap.get("httpUrl")
            .or_else(|| snap.get("http_url"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| "http://127.0.0.1:3321".to_string())
    }

    pub fn load_vault_record(&self) -> Option<VaultRecord> {
        let raw = self.durable.get(VAULT_STORAGE_KEY)?;
        serde_json::from_str(&raw).ok()
    }

    /// Non-None when a vault file exists on disk but cannot be unsealed or parsed.
    /// Startup must fail closed rather than treating the device as having no wallet.
    pub fn vault_open_error(&self) -> Option<String> {
        if let Some(err) = self.durable.vault_open_error() {
            return Some(err);
        }
        if !self.durable.has_vault_file() {
            return None;
        }
        match self.durable.get(VAULT_STORAGE_KEY) {
            Some(raw) => {
                if serde_json::from_str::<VaultRecord>(&raw).is_err() {
                    Some(
                        "Existing wallet vault data is unreadable. Refusing to overwrite keys."
                            .to_string(),
                    )
                } else {
                    None
                }
            }
            None => self.durable.vault_open_error().or_else(|| {
                Some(
                    "Existing wallet vault could not be opened. Refusing to overwrite keys."
                        .to_string(),
                )
            }),
        }
    }

    /// True when local wallet databases/archives or legacy Electron profile artifacts
    /// exist in `user_data_dir` without an openable vault. Mirrors TS `hasOrphanedToolboxWallet`.
    pub fn has_orphaned_wallet_data(&self) -> bool {
        if self.load_vault_record().is_some() {
            return false;
        }
        if self.user_data_dir.join("durable-prefs.json").is_file()
            || self.user_data_dir.join("durable-prefs.json.previous").is_file()
        {
            return true;
        }
        if self.durable.keys().iter().any(|k| {
            k == "handcash.brc100.vault.backup.v1"
                || k.starts_with("handcash.brc100.vault.history.")
        }) {
            return true;
        }
        let has_files_with_ext = |dir: PathBuf, exts: &[&str]| -> bool {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return false;
            };
            entries.flatten().any(|e| {
                let p = e.path();
                if !p.is_file() {
                    return false;
                }
                let name = e.file_name().to_string_lossy().to_ascii_lowercase();
                exts.is_empty() && !name.ends_with(".tmp")
                    || exts.iter().any(|ext| name.ends_with(ext))
            })
        };
        let has_nonempty_subdir = |dir: PathBuf| -> bool {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return false;
            };
            entries.flatten().any(|e| {
                let p = e.path();
                if p.is_file() {
                    return true;
                }
                p.is_dir()
                    && std::fs::read_dir(p)
                        .map(|mut d| d.next().is_some())
                        .unwrap_or(false)
            })
        };
        has_files_with_ext(self.user_data_dir.join("toolbox-sqlite"), &[".sqlite3"])
            || has_files_with_ext(
                self.user_data_dir.join("engine-accounts"),
                &[".sqlite3", ".db"],
            )
            || has_files_with_ext(self.user_data_dir.join("brc39-archive"), &[])
            || has_nonempty_subdir(self.user_data_dir.join("IndexedDB"))
            || has_files_with_ext(self.user_data_dir.join("Local Storage/leveldb"), &[])
    }

    /// Mirrors `src/wallet/deviceLockPrefs.ts` (`getDeviceLockMode`).
    pub fn device_lock_mode(&self) -> Option<String> {
        let raw = self.durable.get(DEVICE_LOCK_MODE_KEY)?;
        match raw.trim() {
            "none" | "password" | "device" | "both" => Some(raw.trim().to_string()),
            _ => None,
        }
    }

    /// Mirrors `src/wallet/deviceLockPrefs.ts` (`getOpenUnlockSecret`).
    pub fn open_unlock_secret(&self) -> Option<String> {
        self.durable
            .get(OPEN_UNLOCK_SECRET_KEY)
            .filter(|s| !s.trim().is_empty())
    }

    /// Mirrors `src/wallet/deviceLockPrefs.ts` (`setDeviceLockMode`).
    pub fn set_device_lock_mode(&self, mode: &str) -> bool {
        self.durable.set(DEVICE_LOCK_MODE_KEY, mode, false)
    }

    /// Mirrors `src/wallet/deviceLockPrefs.ts` (`setOpenUnlockSecret`); the
    /// key sits under the vault prefix, so the durable store seals it.
    pub fn set_open_unlock_secret(&self, secret: &str) -> bool {
        self.durable.set(OPEN_UNLOCK_SECRET_KEY, secret, false)
    }

    /// Mirrors `src/wallet/deviceLockPrefs.ts` (`clearOpenUnlockSecret`).
    pub fn clear_open_unlock_secret(&self) {
        self.durable.remove(OPEN_UNLOCK_SECRET_KEY);
    }

    /// Mirrors `src/wallet/defaultDeviceLock.ts` (`osKeyStorageAvailable`):
    /// "None" is only offered when an OS keystore seals the open secret.
    pub fn os_key_storage_available(&self) -> bool {
        self.durable.safe_storage_available()
    }

    /// Hardware/OS biometric & device-credential availability from the host shell.
    pub fn device_auth_status(&self) -> handcash_platform::DeviceAuthStatus {
        handcash_platform::registered_device_auth()
            .map(|auth| auth.status())
            .unwrap_or_default()
    }

    /// True when the stored v3 vault has an enrolled device-unlock wrap.
    pub fn vault_has_device_factor(&self) -> bool {
        self.load_vault_record()
            .map(|v| v.has_device_factor())
            .unwrap_or(false)
    }

    /// True when the stored vault can be unlocked with a password.
    pub fn vault_has_password_factor(&self) -> bool {
        self.load_vault_record()
            .map(|v| v.has_password_factor())
            .unwrap_or(false)
    }

    /// True when this device can unlock the stored vault via biometrics / device lock.
    pub fn can_unlock_with_device(&self) -> bool {
        self.vault_has_device_factor() && self.device_auth_status().enrolled
    }

    /// Unlock the vault via native biometric / device credential (`BiometricPrompt` / Keychain).
    /// Blocks while the OS prompt is visible; callers must invoke off the UI thread.
    pub fn unlock_with_device(&self, reason: &str) -> Result<SessionSummary, String> {
        let record = self
            .load_vault_record()
            .ok_or_else(|| "No wallet vault found on this device.".to_string())?;
        if !record.has_device_factor() {
            return Err("Device unlock is not enabled for this wallet.".into());
        }
        let auth = handcash_platform::registered_device_auth()
            .ok_or_else(|| "Device unlock is not available on this device.".to_string())?;
        let secret = auth.unlock(reason)?;
        let dek = handcash_primitives::vault::decode_device_dek(&secret)
            .map_err(|e| e.to_string())?;
        let unlocked = handcash_primitives::vault::unlock_vault_with_dek(&record, &dek)
            .map_err(|e| e.to_string())?;
        self.activate_unlocked(unlocked)
    }

    /// Enable biometric / device unlock using the current password to unwrap the vault DEK.
    /// Blocks while the OS enrollment prompt is visible; callers must invoke off the UI thread.
    pub fn enable_device_unlock(&self, current_password: &str, reason: &str) -> Result<(), String> {
        let auth = handcash_platform::registered_device_auth()
            .ok_or_else(|| "Device unlock is not available on this device.".to_string())?;
        if !auth.status().available {
            return Err("Device unlock is not available on this device.".into());
        }
        let record = self
            .load_vault_record()
            .ok_or_else(|| "No wallet vault found on this device.".to_string())?;
        let (v3_record, dek) =
            handcash_primitives::vault::prepare_v3_device_wrap(&record, current_password)
                .map_err(|e| e.to_string())?;
        let encoded = handcash_primitives::vault::encode_device_dek(&dek);
        auth.enroll(&encoded, reason)?;
        let json = serde_json::to_string(&v3_record).map_err(|e| e.to_string())?;
        self.durable
            .try_set(VAULT_STORAGE_KEY, &json, false)
            .map_err(|e| format!("Failed to save vault with device unlock: {e}"))?;
        let next_mode = if self.has_memorable_password() {
            "both"
        } else {
            "device"
        };
        self.set_device_lock_mode(next_mode);
        Ok(())
    }

    /// Enable biometric / device unlock for a passwordless (`none`) wallet using its open secret.
    /// Removes the open-secret password wrap so the wallet is strictly protected by device auth.
    pub fn enable_device_unlock_from_open(&self, reason: &str) -> Result<(), String> {
        let open_secret = self
            .open_unlock_secret()
            .ok_or_else(|| "No open device secret found.".to_string())?;
        let auth = handcash_platform::registered_device_auth()
            .ok_or_else(|| "Device unlock is not available on this device.".to_string())?;
        if !auth.status().available {
            return Err("Device unlock is not available on this device.".into());
        }
        let record = self
            .load_vault_record()
            .ok_or_else(|| "No wallet vault found on this device.".to_string())?;
        let (v3_record, dek) =
            handcash_primitives::vault::prepare_v3_device_wrap(&record, &open_secret)
                .map_err(|e| e.to_string())?;
        let encoded = handcash_primitives::vault::encode_device_dek(&dek);
        auth.enroll(&encoded, reason)?;
        let final_record = handcash_primitives::vault::remove_password_wrap(&v3_record)
            .map_err(|e| e.to_string())?;
        let json = serde_json::to_string(&final_record).map_err(|e| e.to_string())?;
        self.durable
            .try_set(VAULT_STORAGE_KEY, &json, false)
            .map_err(|e| format!("Failed to save vault with device unlock: {e}"))?;
        self.clear_open_unlock_secret();
        self.set_device_lock_mode("device");
        Ok(())
    }

    /// Disable biometric / device unlock. Requires a password factor to remain.
    pub fn disable_device_unlock(&self) -> Result<(), String> {
        let record = self
            .load_vault_record()
            .ok_or_else(|| "No wallet vault found on this device.".to_string())?;
        if !record.has_device_factor() {
            return Ok(());
        }
        let next = handcash_primitives::vault::remove_device_wrap(&record)
            .map_err(|e| e.to_string())?;
        let json = serde_json::to_string(&next).map_err(|e| e.to_string())?;
        // Persist the vault first so a failed write never leaves a vault referencing a cleared seal.
        self.durable
            .try_set(VAULT_STORAGE_KEY, &json, false)
            .map_err(|e| format!("Failed to save updated vault: {e}"))?;
        if let Some(auth) = handcash_platform::registered_device_auth() {
            let _ = auth.clear();
        }
        self.set_device_lock_mode("password");
        Ok(())
    }

    /// Mirrors `src/wallet/applyOnboardLock.ts` for all supported modes
    /// (`none`, `password`, `device`, `both`).
    pub fn apply_onboard_lock(
        &self,
        wrap_password: &str,
        mode: &str,
        user_password: Option<&str>,
    ) -> Result<(), String> {
        if wrap_password.is_empty() {
            return Err("Missing device wrap".into());
        }
        match mode {
            "none" => {
                if !self.os_key_storage_available() {
                    return Err("No-password unlock requires OS credential storage, which is unavailable on this device.".into());
                }
                if !self.set_open_unlock_secret(wrap_password) {
                    return Err("Failed to save the device unlock secret.".into());
                }
                self.set_device_lock_mode("none");
                self.durable.remove(VAULT_ONBOARD_PENDING_KEY);
                Ok(())
            }
            "password" => {
                let user_password = user_password.unwrap_or_default();
                if let Some(err) = handcash_primitives::vault::password_policy_error(user_password)
                {
                    return Err(err);
                }
                if user_password != wrap_password {
                    self.change_password(wrap_password, user_password)?;
                }
                self.clear_open_unlock_secret();
                self.set_device_lock_mode("password");
                self.durable.remove(VAULT_ONBOARD_PENDING_KEY);
                Ok(())
            }
            "device" => {
                let auth = handcash_platform::registered_device_auth()
                    .ok_or_else(|| "Device unlock is not available on this device.".to_string())?;
                if !auth.status().available {
                    return Err("Device unlock is not available on this device.".into());
                }
                let record = self
                    .load_vault_record()
                    .ok_or_else(|| "No wallet vault found on this device.".to_string())?;
                let (v3_record, dek) =
                    handcash_primitives::vault::prepare_v3_device_wrap(&record, wrap_password)
                        .map_err(|e| e.to_string())?;
                let encoded = handcash_primitives::vault::encode_device_dek(&dek);
                auth.enroll(&encoded, "Enable device unlock")?;
                let final_record = handcash_primitives::vault::remove_password_wrap(&v3_record)
                    .map_err(|e| e.to_string())?;
                let json = serde_json::to_string(&final_record).map_err(|e| e.to_string())?;
                self.durable
                    .try_set(VAULT_STORAGE_KEY, &json, false)
                    .map_err(|e| format!("Failed to save vault with device unlock: {e}"))?;
                self.clear_open_unlock_secret();
                self.set_device_lock_mode("device");
                self.durable.remove(VAULT_ONBOARD_PENDING_KEY);
                Ok(())
            }
            "both" => {
                let auth = handcash_platform::registered_device_auth()
                    .ok_or_else(|| "Device unlock is not available on this device.".to_string())?;
                if !auth.status().available {
                    return Err("Device unlock is not available on this device.".into());
                }
                let user_password = user_password.unwrap_or_default();
                if let Some(err) = handcash_primitives::vault::password_policy_error(user_password)
                {
                    return Err(err);
                }
                if user_password != wrap_password {
                    self.change_password(wrap_password, user_password)?;
                }
                let record = self
                    .load_vault_record()
                    .ok_or_else(|| "No wallet vault found on this device.".to_string())?;
                let (v3_record, dek) =
                    handcash_primitives::vault::prepare_v3_device_wrap(&record, user_password)
                        .map_err(|e| e.to_string())?;
                let encoded = handcash_primitives::vault::encode_device_dek(&dek);
                auth.enroll(&encoded, "Enable device unlock")?;
                let json = serde_json::to_string(&v3_record).map_err(|e| e.to_string())?;
                self.durable
                    .try_set(VAULT_STORAGE_KEY, &json, false)
                    .map_err(|e| format!("Failed to save vault with device unlock: {e}"))?;
                self.clear_open_unlock_secret();
                self.set_device_lock_mode("both");
                self.durable.remove(VAULT_ONBOARD_PENDING_KEY);
                Ok(())
            }
            _ => Err("Unsupported device lock mode".into()),
        }
    }

    /// Mirrors `src/wallet/vaultLocalKeys.ts` (`vaultLocalKey`): vault-wide
    /// settings live in the master account's namespace.
    pub fn vault_local_key(&self, base: &str) -> Option<String> {
        let record = self.load_vault_record()?;
        let ik = record.identity_key.trim();
        if ik.is_empty() {
            return None;
        }
        Some(format!("{base}:wallet:{}:0:{ik}", record.chain))
    }

    /// Mirrors `src/wallet/backupStatus.ts` (`isKeysBackupConfirmed`).
    pub fn is_keys_backup_confirmed(&self) -> bool {
        self.vault_local_key(BACKUP_CONFIRMED_KEY)
            .and_then(|k| self.durable.get(&k))
            .as_deref()
            == Some("1")
    }

    /// Mirrors `src/wallet/backupStatus.ts` (`markKeysBackupConfirmed`) plus
    /// `src/wallet/backupFormats.ts` (`markBackupFormatSaved`). The caller
    /// holds the session handoff evidence (phrase copied) like TS does.
    pub fn mark_keys_backup_confirmed(&self, format: &str) -> bool {
        let (Some(confirmed), Some(deferred), Some(formats)) = (
            self.vault_local_key(BACKUP_CONFIRMED_KEY),
            self.vault_local_key(BACKUP_DEFERRED_KEY),
            self.vault_local_key(BACKUP_FORMATS_SAVED_KEY),
        ) else {
            return false;
        };
        if !self.durable.set(&confirmed, "1", false) {
            return false;
        }
        self.durable.remove(&deferred);
        let mut saved: Vec<String> = self
            .durable
            .get(&formats)
            .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
            .unwrap_or_default();
        if !saved.iter().any(|f| f == format) {
            saved.push(format.to_string());
            if let Ok(json) = serde_json::to_string(&saved) {
                self.durable.set(&formats, &json, false);
            }
        }
        self.schedule_vault_metadata_sync();
        true
    }

    /// Mirrors `src/wallet/backupStatus.ts` (`markKeysBackupDeferred`).
    pub fn mark_keys_backup_deferred(&self) {
        if self.is_keys_backup_confirmed() {
            return;
        }
        if let Some(k) = self.vault_local_key(BACKUP_DEFERRED_KEY) {
            self.durable.set(&k, "1", false);
            self.schedule_vault_metadata_sync();
        }
    }

    /// True when the user chose to skip/defer setting up their key backup and has not yet confirmed it.
    pub fn is_keys_backup_deferred(&self) -> bool {
        if self.is_keys_backup_confirmed() {
            return false;
        }
        self.vault_local_key(BACKUP_DEFERRED_KEY)
            .and_then(|k| self.durable.get(&k))
            .as_deref()
            == Some("1")
    }

    /// Mirrors `src/wallet/deviceLockPrefs.ts` (`isNoDeviceLock`).
    pub fn is_no_device_lock(&self) -> bool {
        self.device_lock_mode().as_deref() == Some("none") && self.open_unlock_secret().is_some()
    }

    /// Mirrors `src/wallet/deviceLockPrefs.ts` (`hasMemorablePassword`).
    pub fn has_memorable_password(&self) -> bool {
        match self.device_lock_mode().as_deref() {
            Some("password") | Some("both") => true,
            Some("none") | Some("device") => false,
            _ => {
                let has_pw = self
                    .load_vault_record()
                    .map(|v| v.has_password_factor())
                    .unwrap_or(false);
                has_pw && self.open_unlock_secret().is_none()
            }
        }
    }

    /// Mirrors `src/wallet/deviceLockPrefs.ts` (`shouldAutoUnlock`).
    pub fn should_auto_unlock(&self) -> bool {
        if !self.is_no_device_lock() {
            return false;
        }
        let has_device_wrap = self
            .load_vault_record()
            .and_then(|v| v.wraps)
            .and_then(|w| w.device)
            .map(|d| d.enrolled)
            .unwrap_or(false);
        !has_device_wrap
    }

    /// Auto-unlock a passwordless account using `handcash.brc100.vault.openSecret.v1`.
    pub fn try_auto_unlock(&self) -> Option<Result<SessionSummary, String>> {
        if !self.should_auto_unlock() {
            return None;
        }
        let secret = self.open_unlock_secret()?;
        Some(self.unlock_with_password(&secret))
    }

    pub fn current_session_summary(&self) -> Option<SessionSummary> {
        self.session
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|s| s.summary.clone()))
    }

    pub fn current_mnemonic(&self) -> Option<String> {
        self.session
            .lock()
            .ok()
            .and_then(|g| g.as_ref().and_then(|s| s.vault.mnemonic.clone()))
    }

    pub fn current_root_key_hex(&self) -> Option<String> {
        self.session
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|s| s.vault.master.key_hex().to_string()))
    }

    /// Active BRC-208 sub-account root key hex (equals `vault.master` for account #0).
    pub fn active_account_root_key_hex(&self) -> Option<String> {
        self.session
            .lock()
            .ok()
            .and_then(|g| {
                g.as_ref()
                    .map(|s| handcash_primitives::encoding::encode_hex(s.deriver.root_key().as_bytes()))
            })
    }

    pub fn verify_password(&self, password: &str) -> Result<(), String> {
        let record = self
            .load_vault_record()
            .ok_or_else(|| "No wallet vault found.".to_string())?;
        unlock_vault_with_password(&record, password)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    pub fn set_password_from_open(&self, new_password: &str) -> Result<(), String> {
        if let Some(err) = handcash_primitives::vault::password_policy_error(new_password) {
            return Err(err);
        }
        let open_secret = self
            .open_unlock_secret()
            .ok_or_else(|| "No open device secret found.".to_string())?;
        self.change_password(&open_secret, new_password)?;
        self.clear_open_unlock_secret();
        self.set_device_lock_mode("password");
        Ok(())
    }

    fn resolve_active_subaccount(&self, record: &VaultRecord) -> (u32, String) {
        let key = format!("{VAULT_ACCOUNTS_PREFIX}{}", record.identity_key);
        let Some(raw) = self.durable.get(&key) else {
            return (0, record.identity_key.clone());
        };
        let Ok(v) = serde_json::from_str::<Value>(&raw) else {
            return (0, record.identity_key.clone());
        };
        let active_idx = v.get("activeIndex").and_then(Value::as_u64).unwrap_or(0) as u32;
        let active_ik = v
            .get("accounts")
            .and_then(Value::as_array)
            .and_then(|arr| {
                arr.iter()
                    .find(|a| a.get("index").and_then(Value::as_u64) == Some(active_idx as u64))
            })
            .and_then(|a| a.get("identityKey").and_then(Value::as_str))
            .map(ToString::to_string)
            .unwrap_or_else(|| record.identity_key.clone());
        (active_idx, active_ik)
    }

    fn resolve_toolbox_db_name(&self, chain: &str, handle: &str, account_index: u32) -> String {
        let db_slug = if handle.trim().is_empty() {
            handcash_primitives::vault::LEGACY_PLACEHOLDER_HANDLE
        } else {
            handle.trim()
        };
        let base = if account_index == 0 {
            format!("handcash-brc100-{chain}-{db_slug}")
        } else {
            format!("handcash-brc100-{chain}-{db_slug}-a{account_index}")
        };
        for prefix in [
            TOOLBOX_DB_POINTER_V1_PREFIX,
            TOOLBOX_DB_POINTER_LEGACY_PREFIX,
        ] {
            let pointer_key = format!("{prefix}{base}");
            if let Some(selected) = self.durable.get(&pointer_key) {
                let trimmed = selected.trim();
                if trimmed.starts_with(&format!("{base}-restore-")) {
                    return trimmed.to_string();
                }
                if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
                    if let Some(db) = v
                        .get("dbName")
                        .or_else(|| v.get("name"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| s.starts_with(&format!("{base}-restore-")))
                    {
                        return db.to_string();
                    }
                }
            }
        }
        base
    }

    fn activate_unlocked(&self, unlocked: UnlockedVault) -> Result<SessionSummary, String> {
        let (account_index, fallback_identity_key) = self.resolve_active_subaccount(&unlocked.record);
        let acc_key = unlocked
            .master
            .account_private_key(account_index)
            .or_else(|_| unlocked.master.account_private_key(0))
            .map_err(|e| e.to_string())?;
        let active_identity_key = acc_key
            .public_key_hex()
            .unwrap_or(fallback_identity_key);
        let testnet = unlocked.record.chain != "main";
        let address = if account_index == 0 {
            unlocked.record.address.clone()
        } else {
            acc_key
                .p2pkh_address(testnet)
                .unwrap_or_else(|_| unlocked.record.address.clone())
        };
        let deriver = KeyDeriver::new(acc_key);
        let account_id = format!("{}:{}", unlocked.record.chain, active_identity_key);
        let toolbox_db_name = self.resolve_toolbox_db_name(
            &unlocked.record.chain,
            &unlocked.record.handle,
            account_index,
        );
        let activated = self
            .engine
            .activate_account(&account_id)
            .map_err(|e| e.to_string())?;
        if let Ok(bill_root) = unlocked.master.unexposed_bill_root(account_index) {
            let _ = self.engine.set_active_keys(
                &account_id,
                activated.generation,
                deriver.clone(),
                bill_root,
            );
        }
        let derivation = match unlocked.record.derivation {
            Some(handcash_primitives::keys::AccountDerivation::Brc157) => "BRC-157",
            _ => "BRC-42",
        }
        .to_string();
        let summary = SessionSummary {
            handle: handcash_primitives::vault::sanitize_vault_handle(&unlocked.record.handle),
            chain: unlocked.record.chain.clone(),
            address,
            identity_key: active_identity_key,
            account_id,
            account_index,
            toolbox_db_name,
            generation: activated.generation,
            has_mnemonic: unlocked.mnemonic.is_some(),
            derivation,
        };
        let migrated_root = deriver.root_key().clone();
        let mut guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(ActiveSession {
            vault: unlocked,
            deriver,
            summary: summary.clone(),
        });
        drop(guard);
        let _ = self.migrate_legacy_plaintext_issuer_keys(&summary, &migrated_root);
        self.brc100.set_account_context(Some(format!(
            "{}:{}:{}:{}",
            summary.identity_key, summary.account_id, summary.account_index, summary.generation
        )));
        let log_label = if summary.handle.is_empty() {
            summary.identity_key.chars().take(12).collect::<String>()
        } else {
            format!("${}", summary.handle)
        };
        self.host_log.append(
            "info",
            "native-app",
            &format!(
                "unlocked {} ({}) gen={}",
                log_label, summary.chain, summary.generation
            ),
        );
        Ok(summary)
    }

    pub fn unlock_with_password(&self, password: &str) -> Result<SessionSummary, String> {
        let record = self
            .load_vault_record()
            .ok_or_else(|| "No wallet vault found on this device.".to_string())?;
        let unlocked = unlock_vault_with_password(&record, password).map_err(|e| e.to_string())?;
        self.activate_unlocked(unlocked)
    }

    pub fn create_vault(
        &self,
        handle: &str,
        password: &str,
        chain: &str,
    ) -> Result<(SessionSummary, Option<String>), String> {
        if self.durable.has_vault_file() {
            return Err(
                "An existing wallet vault is already present on this device. Unlock or recover it instead of creating a new wallet."
                    .into(),
            );
        }
        if self.has_orphaned_wallet_data() {
            return Err(
                "Existing wallet data was found on this device without unlock keys. Recover your wallet instead of creating a new one."
                    .into(),
            );
        }
        let unlocked = create_new_vault(handle, password, chain).map_err(|e| e.to_string())?;
        let json = serde_json::to_string(&unlocked.record).map_err(|e| e.to_string())?;
        if !self.durable.set(VAULT_STORAGE_KEY, &json, false) {
            return Err("Failed to save encrypted vault to durable store.".into());
        }
        let phrase = unlocked.mnemonic.clone();
        let summary = self.activate_unlocked(unlocked)?;
        Ok((summary, phrase))
    }

    /// True when a vault file or vault record already exists on this device.
    pub fn has_existing_vault(&self) -> bool {
        self.durable.has_vault_file() || self.load_vault_record().is_some()
    }

    pub fn restore_vault(
        &self,
        handle: &str,
        mnemonic: &str,
        passphrase: &str,
        password: &str,
        chain: &str,
        scheme: MnemonicScheme,
    ) -> Result<SessionSummary, String> {
        if self.has_existing_vault() {
            return Err(
                "A wallet already exists on this device. Wipe the existing wallet in Settings before restoring another wallet."
                    .into(),
            );
        }
        let unlocked =
            restore_vault_from_mnemonic(handle, mnemonic, passphrase, password, chain, scheme)
                .map_err(|e| e.to_string())?;
        let json = serde_json::to_string(&unlocked.record).map_err(|e| e.to_string())?;
        self.durable
            .try_set(VAULT_STORAGE_KEY, &json, false)
            .map_err(|e| format!("Failed to save restored vault to durable store: {e}"))?;
        self.activate_unlocked(unlocked)
    }

    /// Mirrors `src/components/AuthScreen.tsx` create flow: generates an in-memory wrap secret
    /// only; never persists passwordless auto-unlock until `apply_onboard_lock` runs on Protect.
    pub fn create_vault_onboard(
        &self,
        handle: &str,
        chain: &str,
    ) -> Result<(SessionSummary, Option<String>, String), String> {
        let wrap = generate_wrap_secret();
        let wrap_str = wrap.as_str().to_string();
        let (sum, phrase) = self.create_vault(handle, &wrap_str, chain)?;
        self.durable.set(VAULT_ONBOARD_PENDING_KEY, "1", false);
        Ok((sum, phrase, wrap_str))
    }

    /// Mirrors `src/components/AuthScreen.tsx` phrase restore flow with in-memory wrap secret.
    pub fn restore_vault_onboard(
        &self,
        handle: &str,
        mnemonic: &str,
        passphrase: &str,
        chain: &str,
        scheme: MnemonicScheme,
    ) -> Result<(SessionSummary, String), String> {
        let wrap = generate_wrap_secret();
        let wrap_str = wrap.as_str().to_string();
        let sum = self.restore_vault(handle, mnemonic, passphrase, &wrap_str, chain, scheme)?;
        self.durable.set(VAULT_ONBOARD_PENDING_KEY, "1", false);
        let _ = self.mark_keys_backup_confirmed("phrase");
        Ok((sum, wrap_str))
    }

    /// Mirrors `src/components/AuthScreen.tsx` emergency root key restore flow with in-memory wrap secret.
    pub fn restore_vault_root_key_onboard(
        &self,
        handle: &str,
        root_key_hex: &str,
        chain: &str,
    ) -> Result<(SessionSummary, String), String> {
        if self.has_existing_vault() {
            return Err(
                "A wallet already exists on this device. Wipe the existing wallet in Settings before restoring another wallet."
                    .into(),
            );
        }
        let wrap = generate_wrap_secret();
        let wrap_str = wrap.as_str().to_string();
        let unlocked = restore_vault_from_root_key(handle, root_key_hex, &wrap_str, chain)
            .map_err(|e| e.to_string())?;
        let json = serde_json::to_string(&unlocked.record).map_err(|e| e.to_string())?;
        self.durable
            .try_set(VAULT_STORAGE_KEY, &json, false)
            .map_err(|e| format!("Failed to save restored vault to durable store: {e}"))?;
        self.durable.set(VAULT_ONBOARD_PENDING_KEY, "1", false);
        let sum = self.activate_unlocked(unlocked)?;
        let _ = self.mark_keys_backup_confirmed("key");
        Ok((sum, wrap_str))
    }

    /// Install a vault received via scan-to-sign-in (BRC-249).
    /// Approver's accounts stay marked `elsewhere`; this install reserves a fresh
    /// local account above them so devices never share spendable authority on the same key.
    pub fn install_scan_login_vault(
        &self,
        transfer: &crate::scan_login::VaultTransfer,
    ) -> Result<(SessionSummary, String), String> {
        if self.has_existing_vault() {
            return Err(
                "A wallet already exists on this device. Wipe the existing wallet in Settings before signing in with another wallet."
                    .into(),
            );
        }
        let master = transfer.to_vault_master()?;
        let wrap = generate_wrap_secret();
        let wrap_str = wrap.as_str().to_string();
        let record = handcash_primitives::vault::encrypt_vault_v3(
            &master,
            None,
            "",
            "main",
            &wrap_str,
        )
        .map_err(|e| e.to_string())?;
        let master_ik = record.identity_key.clone();
        let record_json = serde_json::to_string(&record).map_err(|e| e.to_string())?;
        self.durable
            .try_set(VAULT_STORAGE_KEY, &record_json, false)
            .map_err(|e| format!("Failed to save approved vault to durable store: {e}"))?;
        self.durable.set(VAULT_ONBOARD_PENDING_KEY, "1", false);

        let mut reserved_index: u32 = 0;
        if let Some(sent) = transfer.accounts.as_ref() {
            let version_ok = sent.get("version").and_then(Value::as_u64) == Some(1);
            let sent_master = sent
                .get("masterIdentityKey")
                .and_then(Value::as_str)
                .map(|s| s.to_ascii_lowercase());
            if version_ok && sent_master.as_deref() == Some(master_ik.to_ascii_lowercase().as_str()) {
                if let Some(arr) = sent.get("accounts").and_then(Value::as_array) {
                    let mut seen = std::collections::BTreeSet::<u32>::new();
                    let mut accounts_out: Vec<Value> = Vec::new();
                    for entry in arr {
                        let Some(idx_u64) = entry.get("index").and_then(Value::as_u64) else {
                            continue;
                        };
                        if idx_u64 > 1000 {
                            continue;
                        }
                        let idx = idx_u64 as u32;
                        if !seen.insert(idx) {
                            continue;
                        }
                        let ik = match master.account_private_key(idx).and_then(|k| k.public_key_hex()) {
                            Ok(k) => k,
                            Err(_) => continue,
                        };
                        let name = entry
                            .get("name")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(|s| s.chars().take(80).collect::<String>())
                            .unwrap_or_else(|| format!("Wallet {idx}"));
                        let sent_holding = entry.get("holding");
                        let seq = sent_holding
                            .and_then(|h| h.get("seq"))
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let device_id = sent_holding
                            .filter(|h| h.get("kind").and_then(Value::as_str) == Some("elsewhere"))
                            .and_then(|h| h.get("deviceId"))
                            .and_then(Value::as_str)
                            .map(|s| Value::String(s.to_string()))
                            .unwrap_or(Value::Null);
                        accounts_out.push(serde_json::json!({
                            "index": idx,
                            "name": name,
                            "identityKey": ik,
                            "holding": { "kind": "elsewhere", "seq": seq, "deviceId": device_id },
                        }));
                    }
                    if !accounts_out.is_empty() {
                        let next_idx = seen.iter().copied().max().unwrap_or(0) + 1;
                        let local_ik = master
                            .account_private_key(next_idx)
                            .and_then(|k| k.public_key_hex())
                            .map_err(|e| e.to_string())?;
                        accounts_out.push(serde_json::json!({
                            "index": next_idx,
                            "name": format!("Wallet {next_idx}"),
                            "identityKey": local_ik,
                            "holding": { "kind": "here", "seq": 0 },
                        }));
                        accounts_out.sort_by_key(|a| a.get("index").and_then(Value::as_u64).unwrap_or(0));
                        reserved_index = next_idx;
                        let store_key = format!("{VAULT_ACCOUNTS_PREFIX}{master_ik}");
                        let store_doc = serde_json::json!({
                            "version": 1,
                            "masterIdentityKey": master_ik,
                            "activeIndex": next_idx,
                            "accounts": accounts_out,
                            "takeover": false,
                            "discovered": false,
                        });
                        let raw = serde_json::to_string(&store_doc).map_err(|e| e.to_string())?;
                        self.durable
                            .try_set(&store_key, &raw, false)
                            .map_err(|e| format!("Failed to save vault accounts: {e}"))?;
                    }
                }
            }
        }

        let unlocked = handcash_primitives::vault::UnlockedVault {
            master,
            mnemonic: None,
            record,
        };
        let mut sum = self.activate_unlocked(unlocked)?;
        if reserved_index != 0 {
            sum = self.switch_vault_account(reserved_index)?;
        }
        if let Some(ref enrollment) = transfer.enrollment {
            if !enrollment.is_null() {
                if let Ok(raw) = serde_json::to_string(enrollment) {
                    let _ = self.durable.set("handcash.brc250.enrollment.v1", &raw, false);
                }
            }
        }
        let _ = self.mark_keys_backup_confirmed("approved-device");
        Ok((sum, wrap_str))
    }

    pub fn change_password(
        &self,
        current_password: &str,
        new_password: &str,
    ) -> Result<(), String> {
        let record = self
            .load_vault_record()
            .ok_or_else(|| "No wallet vault found.".to_string())?;
        let updated = change_vault_password(&record, current_password, new_password)
            .map_err(|e| e.to_string())?;
        let json = serde_json::to_string(&updated).map_err(|e| e.to_string())?;
        if !self.durable.set(VAULT_STORAGE_KEY, &json, false) {
            return Err("Failed to persist updated vault password.".into());
        }
        if let Ok(mut guard) = self.session.lock() {
            if let Some(active) = guard.as_mut() {
                active.vault.record = updated;
            }
        }
        Ok(())
    }

    /// Recover-from-transaction scan (read-only): fetch `raw_txid` (SQLite
    /// cache first, then the rate-limited chain fetcher) and list its 1-sat
    /// outputs locked to this wallet's address. Import stays on the TS path.
    pub async fn scan_recover_tx(&self, raw_txid: &str) -> Result<RecoverScan, String> {
        let txid = parse_recover_txid(raw_txid)?;
        let summary = {
            let guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .as_ref()
                .map(|a| a.summary.clone())
                .ok_or_else(|| "Unlock the wallet first.".to_string())?
        };
        let lock = address_to_locking_script(&summary.address).map_err(|e| e.to_string())?;
        let hydrated = self
            .engine
            .hydrate_input_txids(
                &summary.account_id,
                summary.generation,
                vec![txid.clone()],
                true,
            )
            .await
            .map_err(|e| e.to_string())?;
        let entry = hydrated
            .found
            .get(&txid)
            .ok_or_else(|| "Transaction not found on chain.".to_string())?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&entry.bytes_base64)
            .map_err(|e| e.to_string())?;
        let tx = if entry.kind == "beef" {
            Beef::from_bytes(&bytes)
                .map_err(|e| e.to_string())?
                .find_tx(&txid)
                .cloned()
                .ok_or_else(|| "Transaction missing from its BEEF.".to_string())?
        } else {
            Transaction::from_bytes(&bytes).map_err(|e| e.to_string())?
        };
        if tx.txid_hex().map_err(|e| e.to_string())? != txid {
            return Err("Fetched transaction does not match the txid.".into());
        }
        let bnt_outputs = crate::bnt_native::inspect_tx_bnt_outputs(self, &summary, &txid, &tx);
        let bnt_note = if !bnt_outputs.is_empty() {
            if crate::messagebox::load_asset_notice(self, &summary.chain, &summary.identity_key, &txid).is_some() {
                Some("This account is the sender of this BNT/IPT transfer. Use Resend notice (or sync) to re-deliver the notice to the recipient.".to_string())
            } else {
                Some("BNT/IPT outputs use derived holder keys rather than your static receive address. Click 'Check inbox & recover' or sync your wallet so the sender's notice can be ingested.".to_string())
            }
        } else {
            None
        };
        Ok(RecoverScan {
            outputs: find_recoverable_outputs(&txid, &tx, &lock),
            bnt_outputs,
            bnt_note,
            txid,
        })
    }

    pub fn lock(&self) {
        if let Ok(mut guard) = self.session.lock() {
            *guard = None;
        }
        self.brc100.set_account_context(None);
        self.engine.lock();
        if let Ok(mut viewed) = self.viewed_cloud_snapshots.lock() {
            viewed.clear();
        }
        if let Ok(mut inflight) = self.viewed_cloud_inflight.lock() {
            inflight.clear();
        }
        crate::native_services::clear_viewed_readonly_snapshot_cache();
        crate::solana_bridge::clear_solana_session_grants();
        crate::ui::collectables::clear_global_group_cache();
        if let Ok(mut art) = self.item_art_mem.lock() {
            art.clear();
        }
        if let Ok(mut cache) = self.toolbox_item_cache.lock() {
            cache.clear();
        }
        if let Ok(mut blob_art) = self.engine_blob_art_cache.lock() {
            blob_art.clear();
        }
        if let Ok(mut bnt_ledgers) = self.bnt_ledger_cache.lock() {
            bnt_ledgers.clear();
        }
        if let Ok(mut res_cache) = self.inscription_res_cache.lock() {
            *res_cache = None;
        }
        if let Ok(mut art_cache) = self.item_art_durable_cache.lock() {
            *art_cache = None;
        }
        if let Ok(mut bap) = self.bap_identity_cache.lock() {
            bap.clear();
        }
        self.invalidate_claimed_handles_cache();
        if let Ok(mut owner_bap) = self.owner_bap_id_cache.lock() {
            owner_bap.clear();
        }
        self.invalidate_public_identities_cache();
        if let Ok(mut snaps) = self.snapshot_cache.lock() {
            snaps.clear();
        }
        if let Ok(mut art_in) = self.item_art_inflight.lock() {
            art_in.clear();
        }
        if let Ok(mut asked) = self.meta_backfill_asked.lock() {
            asked.clear();
        }
        self.last_peer_identity_sync_ms
            .store(0, std::sync::atomic::Ordering::Relaxed);
        self.holding_service_running
            .store(false, std::sync::atomic::Ordering::SeqCst);
        #[cfg(not(test))]
        crate::brc100_native::cancel_all_pending_permissions();
        #[cfg(test)]
        crate::brc100_native::cancel_pending_permissions_for_owner(self as *const Self as usize);
        crate::brc100_native::revoke_pending_handcash_imports(None);
        crate::legacy_import::clear_pending_import_intent();
        self.notify_snapshot_changed();
    }

    pub fn read_snapshot(&self) -> WalletSnapshot {
        let bridge = self.brc100.status_snapshot();
        let engine_status = self.engine.status();
        let mut snap = WalletSnapshot {
            bridge_online: bridge
                .get("online")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            bridge_http_url: bridge
                .get("httpUrl")
                .and_then(Value::as_str)
                .unwrap_or("http://127.0.0.1:3321")
                .to_string(),
            bridge_https_url: bridge
                .get("httpsUrl")
                .and_then(Value::as_str)
                .unwrap_or("https://127.0.0.1:2121")
                .to_string(),
            engine_phase: engine_status
                .get("phase")
                .and_then(Value::as_u64)
                .unwrap_or(2),
            engine_generation: engine_status
                .get("generation")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            ..Default::default()
        };

        let Some(summary) = self.current_session_summary() else {
            return snap;
        };
        snap.vault_accounts = Arc::new(self.list_vault_accounts());

        // 1. Prefer the live pure-Rust AccountStore (`engine-accounts/`) whenever it has any
        //    persisted wallet state (including spent UTXOs or transactions), so spends, BRC-39
        //    restores, and chain sync reconciliations immediately unpopulate stale state.
        //    Fall back to read-only ToolboxDb (`toolbox-sqlite/`) only while AccountStore is
        //    still empty, keeping legacy TS Beta databases untouched.
        let engine_has_state = self
            .engine
            .has_wallet_state(&summary.account_id, summary.generation)
            .unwrap_or(false);
        let loaded_from_toolbox = if engine_has_state {
            false
        } else {
            self.populate_snapshot_from_toolbox(&summary, &mut snap)
        };

        // 2. Read from AccountStore when it owns live state or when no legacy ToolboxDb exists.
        //    Use direct synchronous WAL reads here (never `engine.block_on`) because `read_snapshot`
        //    already runs on the blocking pool; nested `block_on` spawns an OS thread per page/blob
        //    and queues back into the same blocking pool, starving consecutive account switches.
        if engine_has_state || !loaded_from_toolbox {
            if let Ok(bal) = self
                .engine
                .read_balance_sync(&summary.account_id, summary.generation)
            {
                snap.balance = bal.into();
            }
            if let Ok((all_items, total_items)) = self.engine.read_items_all_sync(
                &summary.account_id,
                summary.generation,
                "1sat",
                20_000,
            ) {
                snap.items = Arc::new(all_items);
                snap.items_total = total_items;
            }
            // Item art for the engine-store path: resolve each card's art blob and keep only
            // bounded `image/*` inscriptions, cached in memory by immutable `art_blob_hash`.
            let mut item_art = HashMap::new();
            for item in snap.items.iter() {
                let Some(ref hash) = item.art_blob_hash else {
                    continue;
                };
                if let Some(uri) = self.resolve_blob_art_cached(
                    &summary.account_id,
                    summary.generation,
                    hash,
                    Some(item.mime.as_str()),
                ) {
                    item_art.insert(item.outpoint.clone(), uri);
                }
            }
            snap.item_art = Arc::new(item_art);
            let pages_to_load = self
                .activity_pages_loaded
                .lock()
                .ok()
                .and_then(|m| m.get(&summary.account_id).copied())
                .unwrap_or(1)
                .clamp(1, 20);
            let mut all_activity = Vec::new();
            let mut cursor: Option<(i64, String)> = None;
            let mut total_activity = 0u64;
            for _ in 0..pages_to_load {
                let cur = cursor.as_ref().map(|(ts, id)| (*ts, id.as_str()));
                match self.engine.read_activity_page_sync(
                    &summary.account_id,
                    summary.generation,
                    cur,
                    100,
                ) {
                    Ok(page) => {
                        total_activity = page.total;
                        all_activity.extend(page.rows);
                        cursor = page.next_cursor;
                        if cursor.is_none() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            snap.activity = Arc::new(all_activity);
            snap.activity_total = total_activity;
            snap.activity_next_cursor = cursor;
        }

        // Reuse fingerprint-keyed parsed inscription/art caches across snapshots.
        let res_cache_arc = self.read_inscription_res_cache();
        let res_cache = res_cache_arc.as_deref();
        let art_cache_arc = self.read_item_art_durable_cache();
        let art_cache = art_cache_arc.as_deref();

        // 2b. Upgrade item authenticity & verified origins from local BRC-150 proven cache,
        //     shared TS collectables list cache, and inscription resolution cache BEFORE art lookup.
        {
            let items_mut = Arc::make_mut(&mut snap.items);
            let meta_mut = Arc::make_mut(&mut snap.item_meta);
            self.apply_proven_collectables(&summary.chain, items_mut);
            self.apply_collectables_list_cache(&summary, items_mut, meta_mut);
            if let Some(cache) = res_cache {
                apply_inscription_resolutions_map(cache, items_mut, meta_mut);
            }
        }

        // 2c. Fill collectable art from instant local caches (session memory, then durable
        //     `handcash.itemArt.v1`). Missing image origins are prefetched in a bounded
        //     background batch rather than stalling rendering on 100 uncached HTTPS <img> loads.
        if let Ok(mem) = self.item_art_mem.lock() {
            let art_map = Arc::make_mut(&mut snap.item_art);
            for item in snap.items.iter() {
                if art_map.contains_key(&item.outpoint) {
                    continue;
                }
                let media_orig = snap
                    .item_meta
                    .get(&item.outpoint)
                    .and_then(|m| m.media_origin.as_deref())
                    .unwrap_or("");
                let hit = [media_orig, item.origin_outpoint.as_str(), item.outpoint.as_str()]
                    .into_iter()
                    .filter(|o| !o.trim().is_empty())
                    .find_map(|o| mem.get(&origin_art_key(o)).and_then(|v| v.as_ref()));
                if let Some(uri) = hit {
                    art_map.insert(item.outpoint.clone(), Arc::clone(uri));
                }
            }
        }
        if let Some(cache) = art_cache {
            fill_item_art_from_cache_map(
                cache,
                &snap.items,
                &snap.item_meta,
                Arc::make_mut(&mut snap.item_art),
            );
        }

        // 2d. BNT/IPT token & item holdings (native ledger + AccountStore + legacy ToolboxDb)
        //     and other-coin balances (read-only) from the shared TS coin-wallet records.
        snap.bnt_assets = Arc::new(crate::bnt_native::read_bnt_assets_for_snapshot(self, &summary));
        snap.held_coins = self.read_held_coins(&summary);

        // 3. Proven collectables already applied in step 2b before art lookup.

        // 4. Merge rich appActivity entries from durable store (`handcash.brc100.appActivity:*`)
        //    and enrich all loaded ledger rows (including older history items & BNT/IPT tokens)
        //    from SQLite `utxos`/`items` + inscription/art caches.
        snap.own_profile =
            self.account_profile_for(&summary.chain, summary.account_index, &summary.identity_key);
        self.merge_durable_app_activity(
            &summary,
            Arc::make_mut(&mut snap.activity),
            Arc::make_mut(&mut snap.activity_meta),
            &snap.items,
            &snap.item_art,
            res_cache,
            art_cache,
        );
        if engine_has_state {
            self.enrich_activity_from_ledger_assets(
                &summary,
                Arc::make_mut(&mut snap.activity).as_mut_slice(),
                Arc::make_mut(&mut snap.activity_meta),
                &snap.items,
                &snap.item_meta,
                &snap.item_art,
                res_cache,
                art_cache,
            );
            self.enrich_activity_from_tx_lifecycle(
                &summary,
                Arc::make_mut(&mut snap.activity).as_mut_slice(),
                Arc::make_mut(&mut snap.activity_meta),
            );
        }
        self.enrich_activity_with_dev_wallets(
            snap.activity.as_slice(),
            Arc::make_mut(&mut snap.activity_meta),
        );
        snap.activity_total = snap.activity_total.max(snap.activity.len() as u64);
        if let Ok(jobs) = self.legacy_migration_jobs.lock() {
            let mut list: Vec<LegacyMigrationJob> = jobs
                .values()
                .filter(|j| j.account_id == summary.account_id)
                .cloned()
                .collect();
            list.sort_by(|a, b| b.updated_at_ms.cmp(&a.updated_at_ms));
            snap.migration_jobs = Arc::new(list);
        }

        // 5. Hydrate displayed balance from account-scoped `lastTrusted` durable cache ONLY when
        //    local wallet storage has no authoritative state yet (never resurrect a stale balance
        //    over an authoritative 0 balance after spends or empty refreshes, and never leak
        //    unscoped legacy balances into sub-accounts).
        let has_authoritative_local_state = engine_has_state || loaded_from_toolbox;
        if !has_authoritative_local_state && snap.balance.displayed_sats == 0 {
            let cache_key = format!(
                "handcash.balance.lastTrusted:{}:{}",
                summary.chain, summary.identity_key
            );
            let raw = self.durable.get(&cache_key).or_else(|| {
                if summary.account_index == 0 {
                    self.durable.get("handcash.balance.lastTrusted")
                } else {
                    None
                }
            });
            if let Some(raw) = raw {
                if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                    let ik_ok = v
                        .get("identityKey")
                        .and_then(Value::as_str)
                        .is_none_or(|ik| ik.eq_ignore_ascii_case(&summary.identity_key));
                    let chain_ok = v
                        .get("chain")
                        .and_then(Value::as_str)
                        .is_none_or(|c| c.eq_ignore_ascii_case(&summary.chain));
                    if ik_ok && chain_ok {
                        if let Some(sats) = v
                            .get("displayedSatoshis")
                            .or_else(|| v.get("spendableSatoshis"))
                            .or_else(|| v.get("satoshis"))
                            .and_then(Value::as_u64)
                        {
                            snap.balance.displayed_sats = sats;
                            snap.balance.spendable_sats = sats;
                        }
                    }
                }
            }
        }
        let balance_known = engine_has_state || loaded_from_toolbox || snap.balance.displayed_sats > 0;
        snap.sync = self.current_sync_indicators(balance_known);
        if let Ok(mut cache) = self.snapshot_cache.lock() {
            if !cache.contains_key(&summary.account_id) && cache.len() >= 2 {
                if let Some(evict_key) = cache.keys().find(|k| *k != &summary.account_id).cloned() {
                    cache.remove(&evict_key);
                }
            }
            cache.insert(summary.account_id.clone(), snap.clone());
        }
        snap
    }

    /// Instant (<1 ms) snapshot for account switching without blocking the UI thread on
    /// item/blob/activity scans. Reuses the cached per-account snapshot when available,
    /// or builds a lightweight balance + profile + held-coins snapshot while the full
    /// `read_snapshot()` hydrates asynchronously on the blocking pool.
    pub fn fast_switch_snapshot(&self, summary: &SessionSummary) -> WalletSnapshot {
        let bridge = self.brc100.status_snapshot();
        let engine_status = self.engine.status();
        let vault_accounts = Arc::new(self.list_vault_accounts());
        let engine_phase = engine_status.get("phase").and_then(Value::as_u64).unwrap_or(2);
        let engine_generation = engine_status
            .get("generation")
            .and_then(Value::as_u64)
            .unwrap_or(summary.generation);
        if let Ok(cache) = self.snapshot_cache.lock() {
            if let Some(cached) = cache.get(&summary.account_id) {
                let mut snap = cached.clone();
                snap.bridge_online = bridge
                    .get("online")
                    .and_then(Value::as_bool)
                    .unwrap_or(snap.bridge_online);
                snap.engine_phase = engine_phase;
                snap.engine_generation = engine_generation;
                snap.vault_accounts = vault_accounts;
                snap.sync = self.current_sync_indicators(
                    snap.sync.balance_known || snap.balance.displayed_sats > 0,
                );
                if let Ok(bal) = self
                    .engine
                    .read_balance_sync(&summary.account_id, summary.generation)
                {
                    if bal.displayed_sats > 0 || bal.spendable_utxo_count > 0 || bal.item_count > 0 {
                        snap.balance = bal.into();
                    }
                }
                return snap;
            }
        }
        let mut snap = WalletSnapshot {
            bridge_online: bridge
                .get("online")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            bridge_http_url: bridge
                .get("httpUrl")
                .and_then(Value::as_str)
                .unwrap_or("http://127.0.0.1:3321")
                .to_string(),
            bridge_https_url: bridge
                .get("httpsUrl")
                .and_then(Value::as_str)
                .unwrap_or("https://127.0.0.1:2121")
                .to_string(),
            engine_phase,
            engine_generation,
            vault_accounts,
            own_profile: self.account_profile_for(
                &summary.chain,
                summary.account_index,
                &summary.identity_key,
            ),
            held_coins: self.read_held_coins(summary),
            ..Default::default()
        };
        if let Ok(bal) = self
            .engine
            .read_balance_sync(&summary.account_id, summary.generation)
        {
            snap.balance = bal.into();
        }
        snap
    }
    /// BCH, BTC, DOGE, and 6-decimal Arc USDC) from shared TS durable records.
    pub fn read_held_coins(&self, summary: &SessionSummary) -> HeldCoins {
        let ik_exact = summary.identity_key.trim();
        let ik_lower = ik_exact.to_ascii_lowercase();
        let get_scoped = |base: &str| -> Option<String> {
            let k1 = format!(
                "{base}:wallet:{}:{}:{ik_exact}",
                summary.chain, summary.account_index
            );
            if let Some(v) = self.durable.get(&k1) {
                return Some(v);
            }
            if ik_lower != ik_exact {
                let k2 = format!(
                    "{base}:wallet:{}:{}:{ik_lower}",
                    summary.chain, summary.account_index
                );
                if let Some(v) = self.durable.get(&k2) {
                    return Some(v);
                }
            }
            None
        };
        let coin_units = |base: &str| -> u64 {
            get_scoped(base)
                .map(|raw| coin_spendable_units(&raw))
                .unwrap_or(0)
        };
        let ltc = get_scoped("handcash.ltc.v1")
            .or_else(|| get_scoped("handcash.wltc.v1"))
            .map(|raw| coin_spendable_units(&raw))
            .unwrap_or(0);
        let arc_usd = get_scoped("handcash.arcUsd.v1")
            .map(|raw| arc_usd_spendable_atoms(&raw))
            .unwrap_or(0);
        HeldCoins {
            ltc,
            bch: coin_units("handcash.bch.v1"),
            btc: coin_units("handcash.btc.v1"),
            doge: coin_units("handcash.doge.v1"),
            arc_usd,
        }
    }

    /// Read-only projection of a vault sub-account's local toolbox SQLite DB.
    /// Never activates the signing engine or mutates the active session.
    fn populate_snapshot_from_toolbox(&self, summary: &SessionSummary, snap: &mut WalletSnapshot) -> bool {
        let Ok(Some(tb)) = self.toolbox.open_if_exists(&summary.toolbox_db_name) else {
            return false;
        };
        let Ok((bal, mut items, items_total, activity, activity_total)) =
            tb.read_wallet_snapshot(2000, 100)
        else {
            return false;
        };
        // Decode 1Sat inscription artwork, MAP metadata, and BRC-247/Sigma issuer attribution.
        // Cache immutable per-outpoint hydration so subsequent `read_snapshot()` calls skip
        // thousands of SQLite blob/raw_tx reads, Sigma verifications, and base64 encodes.
        let mut item_art = HashMap::new();
        let mut item_meta: HashMap<String, ItemDisplayMeta> = HashMap::new();
        let mut uncached_indices: Vec<usize> = Vec::new();
        if let Ok(cache) = self.toolbox_item_cache.lock() {
            for (idx, item) in items.iter_mut().enumerate() {
                let key = (item.outpoint.clone(), item.art_blob_hash.clone());
                if let Some(hit) = cache.get(&key) {
                    item.name = hit.name.clone();
                    item.mime = hit.mime.clone();
                    item.origin_outpoint = hit.origin_outpoint.clone();
                    item.issuer_key = hit.issuer_key.clone();
                    if let Some(ref uri) = hit.art {
                        item_art.insert(item.outpoint.clone(), uri.clone());
                    }
                    if let Some(ref meta) = hit.meta {
                        item_meta.insert(item.outpoint.clone(), meta.clone());
                    }
                } else {
                    uncached_indices.push(idx);
                }
            }
        } else {
            uncached_indices.extend(0..items.len());
        }
        let ci_map = if uncached_indices.is_empty() {
            HashMap::new()
        } else {
            tb.read_item_custom_instructions(2000)
        };
        let mut newly_cached: Vec<((String, Option<String>), CachedToolboxItem)> =
            Vec::with_capacity(uncached_indices.len());
        for idx in uncached_indices {
            let item = &mut items[idx];
            if let Some(ref existing_iss) = item.issuer_key {
                item.issuer_key = normalize_issuer_identity_key(existing_iss);
            }
            if let Some(ref hash) = item.art_blob_hash {
                if let Some(script_bytes) = tb.read_cold_blob(hash) {
                    let tape = issuer_metadata_from_script(&script_bytes);
                    if item.issuer_key.is_none() {
                        item.issuer_key = tape.issuer;
                    }
                    if let Some(bap) = tape.bap_id {
                        let entry = item_meta.entry(item.outpoint.clone()).or_default();
                        if entry.bap_id.is_none() {
                            entry.bap_id = Some(bap);
                        }
                    }
                    if let Some(ord) = parse_ord_envelope(&script_bytes) {
                        if !ord.content_type.is_empty()
                            && item.mime == "application/octet-stream"
                        {
                            item.mime = ord.content_type.clone();
                        }
                        if item.name.starts_with(&format!("{} #", item.basket)) {
                            if let Some(map_name) = ord
                                .map_fields
                                .get("name")
                                .or_else(|| ord.map_fields.get("subTypeData.name"))
                                .map(String::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                item.name = map_name.to_string();
                            }
                        }
                        let map_app = ord
                            .map_fields
                            .get("app")
                            .map(String::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string);
                        let map_col = ord
                            .map_fields
                            .get("subTypeData.collectionId")
                            .or_else(|| ord.map_fields.get("collectionId"))
                            .map(String::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string);
                        if map_app.is_some() || map_col.is_some() {
                            let entry = item_meta.entry(item.outpoint.clone()).or_default();
                            entry.app = map_app;
                            entry.collection_id = map_col;
                        }
                        let ct = ord.content_type.to_ascii_lowercase();
                        if ct.starts_with("image/")
                            && !ord.body.is_empty()
                            && ord.body.len() <= 1_048_576
                        {
                            let b64 =
                                base64::engine::general_purpose::STANDARD.encode(&ord.body);
                            item_art.insert(
                                item.outpoint.clone(),
                                Arc::from(format!("data:{};base64,{b64}", ord.content_type)),
                            );
                        }
                    }
                }
            }

            // Extract lightweight issuer metadata from custom_instructions without running
            // eager BRC-150 BEEF lineage or Sigma verification during snapshot projection.
            // Full cryptographic verification is deferred to the capped Lane 3 background worker.
            if let Some(ci_json) = ci_map.get(&item.outpoint) {
                let ex = extract_issuer_metadata_from_custom_instructions(ci_json);
                if let Some(po) = ex.provenance_origin {
                    if item.origin_outpoint == item.outpoint {
                        item.origin_outpoint = po;
                    }
                }
                if let Some(iss) = ex.issuer_key {
                    item.issuer_key = Some(iss);
                }
                if ex.bap_id.is_some() || ex.signer.is_some() || ex.issuer_attested {
                    let entry = item_meta.entry(item.outpoint.clone()).or_default();
                    if ex.bap_id.is_some() {
                        entry.bap_id = ex.bap_id;
                    }
                    if ex.signer.is_some() {
                        entry.signer = ex.signer;
                    }
                    if ex.issuer_attested {
                        entry.issuer_attested = true;
                    }
                }
            }
            newly_cached.push((
                (item.outpoint.clone(), item.art_blob_hash.clone()),
                CachedToolboxItem {
                    name: item.name.clone(),
                    mime: item.mime.clone(),
                    origin_outpoint: item.origin_outpoint.clone(),
                    issuer_key: item.issuer_key.clone(),
                    art: item_art.get(&item.outpoint).cloned(),
                    meta: item_meta.get(&item.outpoint).cloned(),
                },
            ));
        }
        if !newly_cached.is_empty() {
            if let Ok(mut cache) = self.toolbox_item_cache.lock() {
                for (k, v) in newly_cached {
                    insert_bounded_bytes(
                        &mut cache,
                        MAX_TOOLBOX_ITEM_CACHE_ENTRIES,
                        MAX_TOOLBOX_ITEM_CACHE_BYTES,
                        k,
                        v,
                        |item| item.art.as_ref().map_or(0, |a| a.len()),
                    );
                }
            }
        }
        snap.balance = bal.into();
        snap.items = Arc::new(items);
        snap.items_total = items_total;
        snap.item_art = Arc::new(item_art);
        snap.item_meta = Arc::new(item_meta);
        snap.activity = Arc::new(activity);
        snap.activity_total = activity_total;
        true
    }

    /// Build a read-only `SessionSummary` for viewing an elsewhere-held vault sub-account.
    /// Never switches the active session, never activates the signing engine, and never writes
    /// `activeIndex` to durable storage.
    pub fn view_account_summary(&self, target_index: u32) -> Option<SessionSummary> {
        let guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
        let active = guard.as_ref()?;
        let chain = active.vault.record.chain.clone();
        let handle = active.vault.record.handle.clone();
        let testnet = chain != "main";
        let acc_key = active.vault.master.account_private_key(target_index).ok()?;
        let active_ik = acc_key.public_key_hex().ok()?;
        let address = if target_index == 0 {
            active.vault.record.address.clone()
        } else {
            acc_key.p2pkh_address(testnet).ok()?
        };
        let account_id = format!("{chain}:{active_ik}");
        let toolbox_db_name = self.resolve_toolbox_db_name(&chain, &handle, target_index);
        Some(SessionSummary {
            handle: handcash_primitives::vault::sanitize_vault_handle(&handle),
            chain,
            address,
            identity_key: active_ik,
            account_id,
            account_index: target_index,
            toolbox_db_name,
            generation: 0,
            has_mnemonic: active.vault.mnemonic.is_some(),
            derivation: active.summary.derivation.clone(),
        })
    }

    /// Read-only `WalletSnapshot` for a viewed (elsewhere-held) account.
    /// Uses only local read-only caches/SQLite for that identity; never activates or queries
    /// the signing engine. Returns `(snapshot, balance_known)` so absent caches render `—`
    /// instead of an invented zero.
    pub fn read_viewed_account_snapshot(
        &self,
        summary: &SessionSummary,
        base: &WalletSnapshot,
    ) -> (WalletSnapshot, bool) {
        let mut snap = WalletSnapshot {
            bridge_online: base.bridge_online,
            bridge_http_url: base.bridge_http_url.clone(),
            bridge_https_url: base.bridge_https_url.clone(),
            engine_phase: base.engine_phase,
            engine_generation: base.engine_generation,
            ..Default::default()
        };
        // For a viewed (elsewhere-held) account, cloud snapshots are authoritative over
        // any stale local SQLite left behind from when this device previously held it.
        let mut balance_known = false;
        if let Ok(cache) = self.viewed_cloud_snapshots.lock() {
            if let Some(cloud) = cache.get(&summary.account_id) {
                snap.balance = cloud.balance.clone();
                snap.items = cloud.items.clone();
                snap.items_total = cloud.items_total;
                snap.item_art = cloud.item_art.clone();
                snap.item_meta = cloud.item_meta.clone();
                snap.activity = cloud.activity.clone();
                snap.activity_total = cloud.activity_total;
                balance_known = true;
            }
        }
        if !balance_known {
            if let Some(persisted) = self.load_persisted_viewed_snapshot(&summary.account_id) {
                snap.balance = persisted.balance.clone();
                snap.items = persisted.items.clone();
                snap.items_total = persisted.items_total;
                snap.activity = persisted.activity.clone();
                snap.activity_total = persisted.activity_total;
                if let Ok(mut cache) = self.viewed_cloud_snapshots.lock() {
                    insert_bounded(&mut cache, MAX_VIEWED_CLOUD_SNAPSHOTS, summary.account_id.clone(), persisted);
                }
                balance_known = true;
            }
        }
        if !balance_known {
            balance_known = self.populate_snapshot_from_toolbox(summary, &mut snap);
        }
        if !balance_known {
            if let Some(bal) = self.engine.read_account_balance_readonly(&summary.account_id) {
                snap.balance = bal.into();
                balance_known = true;
            }
        }

        let res_cache_arc = self.read_inscription_res_cache();
        let res_cache = res_cache_arc.as_deref();
        let art_cache_arc = self.read_item_art_durable_cache();
        let art_cache = art_cache_arc.as_deref();
        {
            let items_mut = Arc::make_mut(&mut snap.items);
            let meta_mut = Arc::make_mut(&mut snap.item_meta);
            self.apply_proven_collectables(&summary.chain, items_mut);
            self.apply_collectables_list_cache(summary, items_mut, meta_mut);
            if let Some(cache) = res_cache {
                apply_inscription_resolutions_map(cache, items_mut, meta_mut);
            }
        }
        if let Ok(mem) = self.item_art_mem.lock() {
            let art_map = Arc::make_mut(&mut snap.item_art);
            for item in snap.items.iter() {
                if art_map.contains_key(&item.outpoint) {
                    continue;
                }
                let media_orig = snap
                    .item_meta
                    .get(&item.outpoint)
                    .and_then(|m| m.media_origin.as_deref())
                    .unwrap_or("");
                let hit = [media_orig, item.origin_outpoint.as_str(), item.outpoint.as_str()]
                    .into_iter()
                    .filter(|o| !o.trim().is_empty())
                    .find_map(|o| mem.get(&origin_art_key(o)).and_then(|v| v.as_ref()));
                if let Some(uri) = hit {
                    art_map.insert(item.outpoint.clone(), Arc::clone(uri));
                }
            }
        }
        if let Some(cache) = art_cache {
            fill_item_art_from_cache_map(
                cache,
                &snap.items,
                &snap.item_meta,
                Arc::make_mut(&mut snap.item_art),
            );
        }

        snap.held_coins = self.read_held_coins(summary);
        snap.own_profile =
            self.account_profile_for(&summary.chain, summary.account_index, &summary.identity_key);

        self.merge_durable_app_activity(
            summary,
            Arc::make_mut(&mut snap.activity),
            Arc::make_mut(&mut snap.activity_meta),
            &snap.items,
            &snap.item_art,
            res_cache,
            art_cache,
        );
        snap.activity_total = snap.activity_total.max(snap.activity.len() as u64);

        if !balance_known {
            let cache_key = format!(
                "handcash.balance.lastTrusted:{}:{}",
                summary.chain, summary.identity_key
            );
            if let Some(raw) = self.durable.get(&cache_key) {
                if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                    let ik_ok = v
                        .get("identityKey")
                        .and_then(Value::as_str)
                        .is_none_or(|ik| ik == summary.identity_key);
                    let chain_ok = v
                        .get("chain")
                        .and_then(Value::as_str)
                        .is_none_or(|c| c == summary.chain);
                    if ik_ok && chain_ok {
                        if let Some(sats) = v
                            .get("sats")
                            .or_else(|| v.get("displayedSatoshis"))
                            .or_else(|| v.get("spendableSatoshis"))
                            .or_else(|| v.get("satoshis"))
                            .and_then(Value::as_u64)
                        {
                            snap.balance.displayed_sats = sats;
                            snap.balance.spendable_sats = sats;
                            balance_known = true;
                        }
                    }
                }
            }
        }
        (snap, balance_known)
    }

    /// Prefetch missing collectable artwork directly from inscribed transaction data
    /// (local SQLite tx blobs first, then non-GorillaPool raw tx providers), persisting
    /// extracted image blobs into SQLite `blobs`/`items.art_blob_hash` and `handcash.itemArt.v1`.
    pub fn prefetch_missing_item_art(self: &Arc<Self>, chain: &str, snap: &WalletSnapshot) {
        if snap.items.is_empty() || self.is_network_disabled() {
            return;
        }
        let svc = Arc::clone(self);
        let snap = snap.clone();
        let chain = chain.to_string();
        let session_target = self
            .current_session_summary()
            .map(|s| (s.account_id, s.generation));
        self.engine.runtime_handle().spawn(async move {
            // Group missing origins by txid so batch-minted collections hydrate in a single tx read.
            let mut by_txid: HashMap<String, Vec<(String, u32, Vec<String>)>> = HashMap::new();
            let mut origin_index: HashMap<String, (String, usize)> = HashMap::new();
            let mut all_origins: Vec<String> = Vec::new();
            {
                let mem_guard = svc.item_art_mem.lock().ok();
                let mut inflight_guard = svc.item_art_inflight.lock().ok();
                for item in snap.items.iter() {
                    if snap
                        .item_art
                        .get(&item.outpoint)
                        .is_some_and(|src| src.starts_with("data:"))
                    {
                        continue;
                    }
                    let mime = item.mime.to_ascii_lowercase();
                    if !(mime.starts_with("image/")
                        || mime.is_empty()
                        || mime == "application/octet-stream")
                    {
                        continue;
                    }
                    let origin = snap
                        .item_meta
                        .get(&item.outpoint)
                        .and_then(|m| m.media_origin.clone())
                        .unwrap_or_else(|| origin_art_key(&item.origin_outpoint));
                    if !is_valid_origin_key(&origin) {
                        continue;
                    }
                    if let Some((txid, idx)) = origin_index.get(&origin) {
                        if let Some(entries) = by_txid.get_mut(txid) {
                            entries[*idx].2.push(item.outpoint.clone());
                        }
                        continue;
                    }
                    let Some((txid_str, vout_str)) = origin.rsplit_once('_') else {
                        continue;
                    };
                    let Ok(vout) = vout_str.parse::<u32>() else {
                        continue;
                    };
                    if mem_guard
                        .as_ref()
                        .is_some_and(|m| m.contains_key(&origin))
                    {
                        continue;
                    }
                    let txid = txid_str.to_string();
                    if !by_txid.contains_key(&txid) && by_txid.len() >= 48 {
                        continue;
                    }
                    if let Some(ref mut inflight) = inflight_guard {
                        if !inflight.insert(origin.clone()) {
                            continue;
                        }
                    }
                    let entries = by_txid.entry(txid.clone()).or_default();
                    let idx = entries.len();
                    entries.push((origin.clone(), vout, vec![item.outpoint.clone()]));
                    origin_index.insert(origin.clone(), (txid, idx));
                    all_origins.push(origin);
                }
            }
            if by_txid.is_empty() {
                return;
            }
            let tx_work: Vec<(String, Vec<(String, u32, Vec<String>)>)> =
                by_txid.into_iter().collect();
            let mut new_durable: Vec<(String, String, String)> = Vec::new();
            for chunk in tx_work.chunks(6) {
                let mut chunk_hit = false;
                let mut handles = Vec::with_capacity(chunk.len());
                for (txid, targets) in chunk {
                    let svc_c = Arc::clone(&svc);
                    let chain_c = chain.clone();
                    let session_c = session_target.clone();
                    let txid_c = txid.clone();
                    let targets_c = targets.clone();
                    handles.push(tokio::spawn(async move {
                        let tx_source = if let Some((ref account_id, generation)) = session_c {
                            svc_c
                                .engine
                                .hydrate_tx_bytes_direct(account_id, generation, &txid_c)
                                .await
                                .ok()
                                .flatten()
                        } else {
                            svc_c
                                .engine
                                .fetch_raw_tx_direct(&chain_c, &txid_c)
                                .await
                                .ok()
                                .flatten()
                                .map(|b| ("raw_tx".to_string(), b))
                        };
                        let Some((kind, bytes)) = tx_source else {
                            return (targets_c, None);
                        };
                        let mut extracted: Vec<(String, Option<(String, Vec<u8>)>, Vec<String>)> =
                            Vec::with_capacity(targets_c.len());
                        for (origin, vout, item_ops) in targets_c {
                            let art = extract_ord_image_from_tx_source(&kind, &bytes, &txid_c, vout);
                            extracted.push((origin, art, item_ops));
                        }
                        (Vec::new(), Some(extracted))
                    }));
                }
                for h in handles {
                    let Ok((unfetched_targets, extracted_opt)) = h.await else {
                        continue;
                    };
                    if let Some(extracted) = extracted_opt {
                        for (origin, art_opt, item_ops) in extracted {
                            if let Ok(mut inf) = svc.item_art_inflight.lock() {
                                inf.remove(&origin);
                            }
                            match art_opt {
                                Some((mime, body)) => {
                                    let b64 = base64::engine::general_purpose::STANDARD.encode(&body);
                                    let uri: Arc<str> = Arc::from(format!("data:{mime};base64,{b64}"));
                                    if let Ok(mut mem) = svc.item_art_mem.lock() {
                                        insert_bounded_bytes(
                                            &mut mem,
                                            MAX_ITEM_ART_MEM_ENTRIES,
                                            MAX_ITEM_ART_MEM_BYTES,
                                            origin.clone(),
                                            Some(uri),
                                            |v| v.as_ref().map_or(0, |a| a.len()),
                                        );
                                    }
                                    if b64.len() <= 350_000 {
                                        new_durable.push((origin, mime.clone(), b64));
                                    }
                                    if let Some((ref account_id, generation)) = session_target {
                                        for op in item_ops {
                                            let _ = svc
                                                .engine
                                                .attach_item_art_blob(
                                                    account_id,
                                                    generation,
                                                    op,
                                                    mime.clone(),
                                                    body.clone(),
                                                )
                                                .await;
                                        }
                                    }
                                    chunk_hit = true;
                                }
                                None => {
                                    if let Ok(mut mem) = svc.item_art_mem.lock() {
                                        insert_bounded_bytes(
                                            &mut mem,
                                            MAX_ITEM_ART_MEM_ENTRIES,
                                            MAX_ITEM_ART_MEM_BYTES,
                                            origin,
                                            None,
                                            |v| v.as_ref().map_or(0, |a| a.len()),
                                        );
                                    }
                                }
                            }
                        }
                    } else if let Ok(mut inf) = svc.item_art_inflight.lock() {
                        for (origin, _, _) in unfetched_targets {
                            inf.remove(&origin);
                        }
                    }
                }
                if chunk_hit {
                    if !new_durable.is_empty() {
                        svc.persist_item_art_cache(&new_durable);
                        new_durable.clear();
                    }
                    let next = svc.patch_tx.borrow().wrapping_add(1);
                    let _ = svc.patch_tx.send(next);
                }
            }
            if let Ok(mut inf) = svc.item_art_inflight.lock() {
                for o in &all_origins {
                    inf.remove(o);
                }
            }
        });
    }

    fn persist_item_art_cache(&self, entries: &[(String, String, String)]) {
        let mut map = self
            .durable
            .get(ITEM_ART_CACHE_KEY)
            .and_then(|raw| serde_json::from_str::<serde_json::Map<String, Value>>(&raw).ok())
            .unwrap_or_default();
        let now = now_ms();
        for (origin, mime, b64) in entries {
            map.insert(
                origin.clone(),
                serde_json::json!({ "mime": mime, "b64": b64, "at": now }),
            );
        }
        // Respect TS `localItemArt.ts` budget: <= 120 entries and <= 512 KB.
        let mut order: Vec<(String, u64)> = map
            .iter()
            .map(|(k, v)| (k.clone(), v.get("at").and_then(Value::as_u64).unwrap_or(0)))
            .collect();
        order.sort_by_key(|(_, at)| *at);
        let mut drop_idx = 0usize;
        while map.len() > 120 && drop_idx < order.len() {
            map.remove(&order[drop_idx].0);
            drop_idx += 1;
        }
        let mut body = serde_json::to_string(&map).unwrap_or_default();
        while body.len() > 512 * 1024 && map.len() > 1 && drop_idx < order.len() {
            map.remove(&order[drop_idx].0);
            drop_idx += 1;
            body = serde_json::to_string(&map).unwrap_or_default();
        }
        if !body.is_empty() {
            let _ = self.durable.set(ITEM_ART_CACHE_KEY, &body, false);
            if let Ok(mut guard) = self.item_art_durable_cache.lock() {
                *guard = None;
            }
        }
    }

    fn apply_collectables_list_cache(
        &self,
        summary: &SessionSummary,
        items: &mut [ItemCardRow],
        item_meta: &mut HashMap<String, ItemDisplayMeta>,
    ) {
        if items.is_empty() {
            return;
        }
        let trimmed = summary.identity_key.trim();
        let lower = trimmed.to_ascii_lowercase();
        let raw = [
            format!(
                "handcash.collectables.list.v1:wallet:{}:{}:{trimmed}",
                summary.chain, summary.account_index
            ),
            format!(
                "handcash.collectables.list.v1:wallet:{}:{}:{lower}",
                summary.chain, summary.account_index
            ),
        ]
        .into_iter()
        .find_map(|k| self.durable.get(&k));
        let Some(raw) = raw else {
            return;
        };
        let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
            return;
        };
        let Some(arr) = parsed
            .as_array()
            .or_else(|| parsed.get("items").and_then(Value::as_array))
        else {
            return;
        };
        let mut by_key: HashMap<String, &serde_json::Map<String, Value>> = HashMap::new();
        for el in arr {
            let Some(obj) = el.as_object() else {
                continue;
            };
            if let Some(op) = obj.get("outpoint").and_then(Value::as_str) {
                let k = op.trim().to_ascii_lowercase().replace('_', ".");
                if !k.is_empty() {
                    by_key.insert(k, obj);
                }
            }
            if let Some(orig) = obj.get("origin").and_then(Value::as_str) {
                let k = origin_art_key(orig);
                if !k.is_empty() {
                    by_key.entry(k).or_insert(obj);
                }
            }
        }
        if by_key.is_empty() {
            return;
        }
        for item in items.iter_mut() {
            let out_dot = item.outpoint.trim().to_ascii_lowercase().replace('_', ".");
            let orig_us = origin_art_key(&item.origin_outpoint);
            let Some(rec) = by_key.get(&out_dot).or_else(|| by_key.get(&orig_us)) else {
                continue;
            };
            if let Some(ro) = rec
                .get("origin")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if origin_art_key(&item.origin_outpoint) == origin_art_key(&item.outpoint)
                    && origin_art_key(ro) != origin_art_key(&item.outpoint)
                {
                    item.origin_outpoint = ro.replace('_', ".");
                }
            }
            if let Some(name) = rec
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if is_bare_item_name(item) && !(name.len() >= 12 && name.contains('…')) {
                    item.name = name.to_string();
                }
            }
            if let Some(m) = rec
                .get("mimeType")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if item.mime.is_empty() || item.mime == "application/octet-stream" {
                    item.mime = m.to_string();
                }
            }
            // HC-S44-02: never promote an item to proven BRC-150 from display list cache metadata.
            // Only full cryptographic BRC-150 verification (or legacy proven pin) may mark an item proven.
            if item.issuer_key.is_none() {
                if let Some(iss) = rec
                    .get("issuer")
                    .or_else(|| rec.get("issuerKey"))
                    .or_else(|| rec.get("issuerIdentityKey"))
                    .and_then(Value::as_str)
                    .and_then(normalize_issuer_identity_key)
                {
                    item.issuer_key = Some(iss);
                }
            }
            let entry = item_meta.entry(item.outpoint.clone()).or_default();
            if entry.media_origin.is_none() {
                entry.media_origin = rec
                    .get("content")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(origin_art_key)
                    .filter(|k| is_valid_origin_key(k));
            }
            if entry.content.is_none() {
                entry.content = rec
                    .get("content")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
            }
            if entry.app.is_none() {
                entry.app = rec
                    .get("app")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
            }
            if entry.collection_id.is_none() {
                entry.collection_id = rec
                    .get("collectionId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
            }
            if entry.signer.is_none() {
                entry.signer = rec
                    .get("signer")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
            }
            if entry.bap_id.is_none() {
                entry.bap_id = rec
                    .get("bapId")
                    .and_then(Value::as_str)
                    .and_then(normalize_bap_id);
            }
            if rec.get("issuerAttested").and_then(Value::as_bool) == Some(true) {
                entry.issuer_attested = true;
            }
            if entry.item_type.is_none() {
                entry.item_type = rec
                    .get("type")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
            }
            if entry.sub_type.is_none() {
                entry.sub_type = rec
                    .get("subType")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
            }
            if entry.traits.is_empty() {
                if let Some(t_arr) = rec.get("traits").and_then(Value::as_array) {
                    for t in t_arr {
                        let n = t.get("name").and_then(Value::as_str).map(str::trim).unwrap_or("");
                        let v = t.get("value").and_then(Value::as_str).map(str::trim).unwrap_or("");
                        if !n.is_empty() && !v.is_empty() {
                            entry.traits.push((n.to_string(), v.to_string()));
                        }
                    }
                }
            }
            if entry.extras.is_empty() {
                if let Some(e_arr) = rec.get("extras").and_then(Value::as_array) {
                    for t in e_arr {
                        let n = t.get("name").and_then(Value::as_str).map(str::trim).unwrap_or("");
                        let v = t.get("value").and_then(Value::as_str).map(str::trim).unwrap_or("");
                        if !n.is_empty() && !v.is_empty() {
                            entry.extras.push((n.to_string(), v.to_string()));
                        }
                    }
                }
            }
        }
    }

    /// True while a background inscription-metadata backfill pass is actively running.
    pub fn is_meta_backfill_running(&self) -> bool {
        self.meta_backfill_running
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Bulk-resolve missing origin/app/signer/issuer/name metadata directly from local SQLite
    /// tx blobs and chain raw-tx providers (walking 1-sat FIFO parent lineage back to the
    /// inscription origin when the current UTXO is a plain transfer/sweep output), persisting
    /// hits to `handcash.inscriptionResolution.v1`.
    pub fn backfill_missing_inscription_metadata(
        self: &Arc<Self>,
        chain: &str,
        snap: &WalletSnapshot,
    ) {
        if snap.items.is_empty() || self.is_network_disabled() {
            return;
        }
        if self
            .meta_backfill_running
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .is_err()
        {
            return;
        }
        let svc = Arc::clone(self);
        let snap = snap.clone();
        let chain = chain.to_string();
        let session_target = self
            .current_session_summary()
            .map(|s| (s.account_id, s.generation));
        self.engine.runtime_handle().spawn(async move {
            struct MetaBackfillGuard(Arc<AppServices>);
            impl Drop for MetaBackfillGuard {
                fn drop(&mut self) {
                    self.0
                        .meta_backfill_running
                        .store(false, std::sync::atomic::Ordering::Release);
                }
            }
            let _meta_backfill_guard = MetaBackfillGuard(Arc::clone(&svc));

            // Group ALL candidate outpoints by txid so batch transfers/mints parse each tx once.
            let mut by_txid: HashMap<String, Vec<(String, u32, String)>> = HashMap::new();
            let mut seen: HashSet<String> = HashSet::new();
            {
                let Ok(mut asked) = svc.meta_backfill_asked.lock() else {
                    return;
                };
                for item in snap.items.iter() {
                    let meta = snap.item_meta.get(&item.outpoint);
                    let has_attribution = item.issuer_key.is_some()
                        || meta.is_some_and(|m| {
                            m.signer.is_some() || m.app.is_some() || m.collection_id.is_some()
                        });
                    let has_local_art = snap
                        .item_art
                        .get(&item.outpoint)
                        .is_some_and(|src| src.starts_with("data:"));
                    let needs_media_meta = !has_local_art
                        && meta.is_none_or(|m| m.media_origin.is_none());
                    let needs_issuer_attestation = !meta.is_some_and(|m| m.issuer_attested)
                        && (item.issuer_key.is_some()
                            || meta.is_some_and(|m| m.signer.is_some() || m.bap_id.is_some()));
                    if has_attribution
                        && !needs_issuer_attestation
                        && !is_bare_item_name(item)
                        && !needs_media_meta
                    {
                        continue;
                    }
                    let tip_us = origin_art_key(&item.outpoint);
                    let orig_us = origin_art_key(&item.origin_outpoint);
                    // Prefer origin_outpoint when already distinct from tip; otherwise start at tip
                    // and walk 1-sat FIFO ancestry back to the mint/inscription origin.
                    let start = if is_valid_origin_key(&orig_us) && orig_us != tip_us {
                        orig_us
                    } else if is_valid_origin_key(&tip_us) {
                        tip_us.clone()
                    } else {
                        continue;
                    };
                    if asked.contains(&start) || !seen.insert(start.clone()) {
                        continue;
                    }
                    let Some((txid_str, vout_str)) = start.rsplit_once('_') else {
                        continue;
                    };
                    let Ok(vout) = vout_str.parse::<u32>() else {
                        continue;
                    };
                    if asked.len() >= MAX_META_BACKFILL_ASKED_ENTRIES && !asked.contains(&start) {
                        if let Some(evict) = asked.iter().next().cloned() {
                            asked.remove(&evict);
                        }
                    }
                    asked.insert(start.clone());
                    by_txid
                        .entry(txid_str.to_string())
                        .or_default()
                        .push((start, vout, tip_us));
                }
            }
            if by_txid.is_empty() {
                return;
            }

            async fn fetch_parsed_tx(
                svc: &Arc<AppServices>,
                chain: &str,
                session_target: &Option<(String, u64)>,
                tx_cache: &Arc<tokio::sync::Mutex<HashMap<String, Option<Arc<Transaction>>>>>,
                txid: &str,
            ) -> Option<Arc<Transaction>> {
                let txid_low = txid.trim().to_ascii_lowercase();
                if txid_low.len() != 64 {
                    return None;
                }
                {
                    let guard = tx_cache.lock().await;
                    if let Some(cached) = guard.get(&txid_low) {
                        return cached.clone();
                    }
                }
                let tx_source = if let Some((ref account_id, generation)) = session_target {
                    svc.engine
                        .hydrate_tx_bytes_direct(account_id, *generation, &txid_low)
                        .await
                        .ok()
                        .flatten()
                } else {
                    svc.engine
                        .fetch_raw_tx_direct(chain, &txid_low)
                        .await
                        .ok()
                        .flatten()
                        .map(|b| ("raw_tx".to_string(), b))
                };
                let parsed = tx_source.and_then(|(kind, bytes)| {
                    if kind == "beef" {
                        Beef::from_bytes(&bytes)
                            .ok()
                            .and_then(|beef| {
                                beef.txs
                                    .get(&txid_low)
                                    .and_then(|bt| bt.tx.clone())
                                    .or_else(|| {
                                        beef.txs.values().find_map(|bt| {
                                            bt.tx
                                                .as_ref()
                                                .filter(|t| {
                                                    t.txid_hex()
                                                        .is_ok_and(|id| id.eq_ignore_ascii_case(&txid_low))
                                                })
                                                .cloned()
                                        })
                                    })
                            })
                            .or_else(|| Transaction::from_bytes(&bytes).ok())
                    } else {
                        Transaction::from_bytes(&bytes).ok()
                    }
                }).map(Arc::new);
                {
                    let mut guard = tx_cache.lock().await;
                    if guard.len() > 512 {
                        guard.clear();
                    }
                    guard.insert(txid_low, parsed.clone());
                }
                parsed
            }

            fn extract_meta_record(
                tx: &Transaction,
                vout: u32,
                origin_us: &str,
                tip_us: &str,
            ) -> Option<serde_json::Map<String, Value>> {
                let tx_out = tx.outputs.get(vout as usize)?;
                let ord = parse_ord_envelope(&tx_out.locking_script);
                let map_fields = ord
                    .as_ref()
                    .map(|o| o.map_fields.clone())
                    .unwrap_or_else(|| parse_map_fields(&tx_out.locking_script));
                let sub_json = map_fields
                    .get("subTypeData")
                    .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
                let sub_obj = sub_json.as_ref().and_then(Value::as_object);
                let ex = extract_issuer_from_tx(tx, vout as usize);
                let tape = issuer_metadata_from_script(&tx_out.locking_script);
                let mime = ord
                    .as_ref()
                    .map(|o| o.content_type.trim().to_string())
                    .filter(|s| !s.is_empty());
                let name = map_fields
                    .get("name")
                    .or_else(|| map_fields.get("subTypeData.name"))
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        sub_obj
                            .and_then(|o| o.get("name").and_then(Value::as_str))
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                    });
                let app = map_fields
                    .get("app")
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                let collection_id = map_fields
                    .get("subTypeData.collectionId")
                    .or_else(|| map_fields.get("collectionId"))
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        sub_obj
                            .and_then(|o| o.get("collectionId").and_then(Value::as_str))
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                    });
                let content = map_fields
                    .get("content")
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                let item_type = map_fields
                    .get("type")
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                let sub_type = map_fields
                    .get("subType")
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                let signer = ex.signer;
                let issuer = ex
                    .issuer_key
                    .or(tape.issuer)
                    .or_else(|| {
                        map_fields
                            .get("issuer")
                            .or_else(|| map_fields.get("issuerKey"))
                            .or_else(|| map_fields.get("issuerIdentityKey"))
                            .and_then(|s| normalize_issuer_identity_key(s))
                    })
                    .or_else(|| {
                        sub_obj
                            .and_then(|o| {
                                o.get("issuer")
                                    .or_else(|| o.get("issuerKey"))
                                    .or_else(|| o.get("issuerIdentityKey"))
                                    .and_then(Value::as_str)
                            })
                            .and_then(normalize_issuer_identity_key)
                    });
                let bap_id = ex
                    .bap_id
                    .or(tape.bap_id)
                    .or_else(|| {
                        map_fields
                            .get("bapId")
                            .and_then(|s| normalize_bap_id(s))
                    })
                    .or_else(|| {
                        sub_obj
                            .and_then(|o| o.get("bapId").and_then(Value::as_str))
                            .and_then(normalize_bap_id)
                    });
                let traits_val = sub_obj.and_then(|o| o.get("traits")).cloned();
                if ord.is_none()
                    && name.is_none()
                    && app.is_none()
                    && collection_id.is_none()
                    && signer.is_none()
                    && issuer.is_none()
                    && mime.is_none()
                    && content.is_none()
                {
                    return None;
                }
                let mut rec = serde_json::Map::new();
                rec.insert("outpoint".into(), Value::String(tip_us.replace('_', ".")));
                rec.insert("origin".into(), Value::String(origin_us.to_string()));
                if let Some(n) = name {
                    rec.insert("name".into(), Value::String(n));
                }
                if let Some(a) = app {
                    rec.insert("app".into(), Value::String(a));
                }
                if let Some(c) = collection_id {
                    rec.insert("collectionId".into(), Value::String(c));
                }
                if let Some(s) = signer {
                    rec.insert("signer".into(), Value::String(s));
                }
                if let Some(m) = mime {
                    rec.insert("mimeType".into(), Value::String(m));
                }
                if let Some(cnt) = content {
                    rec.insert("content".into(), Value::String(cnt));
                }
                if let Some(iss) = issuer {
                    rec.insert("issuer".into(), Value::String(iss));
                }
                if let Some(bid) = bap_id {
                    rec.insert("bapId".into(), Value::String(bid));
                }
                if ex.issuer_attested {
                    rec.insert("issuerAttested".into(), Value::Bool(true));
                }
                if let Some(t) = item_type {
                    rec.insert("type".into(), Value::String(t));
                }
                if let Some(st) = sub_type {
                    rec.insert("subType".into(), Value::String(st));
                }
                if let Some(tr) = traits_val {
                    if tr.as_array().is_some_and(|a| !a.is_empty()) {
                        rec.insert("traits".into(), tr);
                    }
                }
                Some(rec)
            }

            fn record_has_attribution(v: &Value) -> bool {
                let Some(o) = v.as_object() else {
                    return false;
                };
                o.get("issuer").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty())
                    || o.get("signer").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty())
                    || o.get("app").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty())
                    || o.get("collectionId").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty())
            }

            fn record_is_attested(v: &Value) -> bool {
                v.get("issuerAttested").and_then(Value::as_bool) == Some(true)
            }

            let mut cache = svc
                .durable
                .get(INSCRIPTION_RESOLUTION_KEY)
                .and_then(|raw| serde_json::from_str::<serde_json::Map<String, Value>>(&raw).ok())
                .unwrap_or_default();
            let tx_cache: Arc<tokio::sync::Mutex<HashMap<String, Option<Arc<Transaction>>>>> =
                Arc::new(tokio::sync::Mutex::new(HashMap::new()));
            let mut dirty_since_flush = false;
            let mut any_written = false;
            let tx_work: Vec<(String, Vec<(String, u32, String)>)> = by_txid.into_iter().collect();
            let total_chunks = tx_work.len().div_ceil(6);
            const MAX_ORIGIN_HOPS: usize = 24;
            for (chunk_idx, chunk) in tx_work.chunks(6).enumerate() {
                let mut handles = Vec::with_capacity(chunk.len());
                for (txid, targets) in chunk {
                    let svc_c = Arc::clone(&svc);
                    let chain_c = chain.clone();
                    let session_c = session_target.clone();
                    let tx_cache_c = Arc::clone(&tx_cache);
                    let txid_c = txid.clone();
                    let targets_c = targets.clone();
                    handles.push(tokio::spawn(async move {
                        let Some(start_tx) =
                            fetch_parsed_tx(&svc_c, &chain_c, &session_c, &tx_cache_c, &txid_c).await
                        else {
                            return Vec::new();
                        };
                        let mut out_updates: Vec<(String, Value)> = Vec::new();
                        for (cand, start_vout, tip_us) in targets_c {
                            let mut cur_txid = txid_c.clone();
                            let mut cur_vout = start_vout;
                            let mut cur_tx = Arc::clone(&start_tx);
                            let mut visited: HashSet<String> = HashSet::new();
                            let mut resolved: Option<(String, serde_json::Map<String, Value>)> = None;
                            for _hop in 0..MAX_ORIGIN_HOPS {
                                let cur_us = format!("{cur_txid}_{cur_vout}");
                                if !visited.insert(cur_us.clone()) {
                                    break;
                                }
                                if let Some(rec) = extract_meta_record(&cur_tx, cur_vout, &cur_us, &tip_us) {
                                    resolved = Some((cur_us, rec));
                                    break;
                                }
                                // Plain 1-sat transfer/sweep output: walk 1-sat FIFO parent input.
                                let Some(cur_out) = cur_tx.outputs.get(cur_vout as usize) else {
                                    break;
                                };
                                if cur_out.satoshis != 1 {
                                    break;
                                }
                                let mut preceding_out: u64 = 0;
                                for prev_out in cur_tx.outputs.iter().take(cur_vout as usize) {
                                    preceding_out = preceding_out.saturating_add(prev_out.satoshis);
                                }
                                let mut preceding_in: u64 = 0;
                                let mut next_hop: Option<(String, u32)> = None;
                                for inp in cur_tx.inputs.iter() {
                                    let Some(prev_tx) = fetch_parsed_tx(
                                        &svc_c,
                                        &chain_c,
                                        &session_c,
                                        &tx_cache_c,
                                        &inp.prev_txid,
                                    )
                                    .await
                                    else {
                                        break;
                                    };
                                    let Some(prev_out) = prev_tx.outputs.get(inp.prev_vout as usize) else {
                                        break;
                                    };
                                    let in_sats = prev_out.satoshis;
                                    if in_sats == 1 && preceding_in == preceding_out {
                                        next_hop = Some((inp.prev_txid.to_ascii_lowercase(), inp.prev_vout));
                                        break;
                                    }
                                    preceding_in = preceding_in.saturating_add(in_sats);
                                    if preceding_in > preceding_out {
                                        break;
                                    }
                                }
                                let Some((parent_txid, parent_vout)) = next_hop else {
                                    break;
                                };
                                let Some(parent_tx) = fetch_parsed_tx(
                                    &svc_c,
                                    &chain_c,
                                    &session_c,
                                    &tx_cache_c,
                                    &parent_txid,
                                )
                                .await
                                else {
                                    break;
                                };
                                cur_txid = parent_txid;
                                cur_vout = parent_vout;
                                cur_tx = parent_tx;
                            }
                            if let Some((orig_us, rec)) = resolved {
                                let val = Value::Object(rec);
                                out_updates.push((tip_us.clone(), val.clone()));
                                if cand != tip_us {
                                    out_updates.push((cand, val.clone()));
                                }
                                if orig_us != tip_us {
                                    out_updates.push((orig_us, val));
                                }
                            }
                        }
                        out_updates
                    }));
                }
                for h in handles {
                    let Ok(updates) = h.await else {
                        continue;
                    };
                    for (k, v) in updates {
                        let should_write = match cache.get(&k) {
                            None => true,
                            Some(existing) => {
                                (!record_has_attribution(existing) && record_has_attribution(&v))
                                    || (!record_is_attested(existing) && record_is_attested(&v))
                            }
                        };
                        if should_write {
                            cache.insert(k, v);
                            dirty_since_flush = true;
                            any_written = true;
                        }
                    }
                }
                let is_flush_point = chunk_idx == 0 || (chunk_idx + 1) % 3 == 0 || chunk_idx + 1 == total_chunks;
                if dirty_since_flush && is_flush_point {
                    while cache.len() > 25_000 {
                        if let Some(first_key) = cache.keys().next().cloned() {
                            cache.remove(&first_key);
                        } else {
                            break;
                        }
                    }
                    if let Ok(body) = serde_json::to_string(&cache) {
                        let _ = svc.durable.set(INSCRIPTION_RESOLUTION_KEY, &body, false);
                        if let Ok(mut guard) = svc.inscription_res_cache.lock() {
                            *guard = None;
                        }
                    }
                    dirty_since_flush = false;
                    svc.bump_patch();
                }
                if chunk_idx + 1 < total_chunks {
                    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                }
            }
            if dirty_since_flush {
                while cache.len() > 25_000 {
                    if let Some(first_key) = cache.keys().next().cloned() {
                        cache.remove(&first_key);
                    } else {
                        break;
                    }
                }
                if let Ok(body) = serde_json::to_string(&cache) {
                    let _ = svc.durable.set(INSCRIPTION_RESOLUTION_KEY, &body, false);
                    if let Ok(mut guard) = svc.inscription_res_cache.lock() {
                        *guard = None;
                    }
                }
                svc.bump_patch();
            }
            if any_written {
                let refreshed = svc.read_snapshot();
                svc.prefetch_missing_item_art(&chain, &refreshed);
                svc.maybe_sync_missing_identities_from_peers(&chain, &refreshed);
            }
        });
    }

    fn apply_proven_collectables(&self, chain: &str, items: &mut [ItemCardRow]) {
        if items.is_empty() {
            return;
        }
        let mut proven_origins: HashMap<String, Option<String>> = HashMap::new();
        for base in [COLLECTABLE_PROVEN_V2_KEY, COLLECTABLE_PROVEN_V1_KEY] {
            for key in [format!("{base}:{chain}"), base.to_string()] {
                if let Some(raw) = self.durable.get(&key) {
                    if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                        if let Some(obj) = v.as_object() {
                            for (k, val) in obj {
                                let proven_ok = if let Some(vo) = val.as_object() {
                                    match vo.get("tier").and_then(Value::as_str) {
                                        Some("brc150" | "brc156") => true,
                                        _ => false,
                                    }
                                } else {
                                    val.as_bool() == Some(true)
                                };
                                if proven_ok {
                                    let verified_origin = val
                                        .as_object()
                                        .and_then(|vo| vo.get("origin"))
                                        .and_then(Value::as_str)
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(|s| s.replace('_', "."));
                                    proven_origins
                                        .entry(k.to_ascii_lowercase().replace('_', "."))
                                        .or_insert(verified_origin);
                                }
                            }
                        } else if let Some(arr) = v.as_array() {
                            for el in arr {
                                if let Some(s) = el.as_str() {
                                    proven_origins
                                        .entry(s.to_ascii_lowercase().replace('_', "."))
                                        .or_insert(None);
                                }
                            }
                        }
                    }
                }
            }
        }
        if proven_origins.is_empty() {
            return;
        }
        for item in items.iter_mut() {
            let norm_origin = item.origin_outpoint.to_ascii_lowercase().replace('_', ".");
            let norm_out = item.outpoint.to_ascii_lowercase().replace('_', ".");
            if let Some(verified_origin) = proven_origins
                .get(&norm_out)
                .or_else(|| proven_origins.get(&norm_origin))
            {
                item.authenticity_status = "brc150".into();
                if let Some(vo) = verified_origin {
                    item.origin_outpoint = vo.clone();
                }
            }
        }
    }

    fn merge_durable_app_activity(
        &self,
        summary: &SessionSummary,
        rows: &mut Vec<ActivityRow>,
        activity_meta: &mut HashMap<String, ActivityDisplayMeta>,
        items: &[ItemCardRow],
        item_art: &HashMap<String, Arc<str>>,
        res_cache: Option<&serde_json::Map<String, Value>>,
        art_cache: Option<&serde_json::Map<String, Value>>,
    ) {
        let scoped = crate::account_metadata::account_scoped_key(
            APP_ACTIVITY_STORAGE_KEY,
            &summary.chain,
            summary.account_index,
            &summary.identity_key,
        );
        let legacy = format!(
            "{APP_ACTIVITY_STORAGE_KEY}:{}:{}",
            summary.chain, summary.identity_key
        );
        let raw = self
            .durable
            .get(&scoped)
            .or_else(|| self.durable.get(&legacy))
            .or_else(|| {
                if summary.account_index == 0 {
                    self.durable.get(APP_ACTIVITY_STORAGE_KEY)
                } else {
                    None
                }
            });
        let Some(raw) = raw else {
            rows.sort_by_key(|r| std::cmp::Reverse(r.sort_ts_ms));
            return;
        };
        let Ok(Value::Array(entries)) = serde_json::from_str::<Value>(&raw) else {
            rows.sort_by_key(|r| std::cmp::Reverse(r.sort_ts_ms));
            return;
        };

        let mem_art_guard = self.item_art_mem.lock().ok();

        let mut by_txid_dir: HashMap<(String, String), usize> = HashMap::new();
        let mut by_txid_any: HashMap<String, usize> = HashMap::new();
        for (idx, r) in rows.iter().enumerate() {
            if let Some(ref tx) = r.txid {
                let tx_low = tx.to_ascii_lowercase();
                by_txid_dir.insert((tx_low.clone(), r.direction.clone()), idx);
                by_txid_any.entry(tx_low).or_insert(idx);
            }
        }
        let mut proven_outpoints: HashSet<String> = HashSet::new();
        let mut art_by_key: HashMap<String, Arc<str>> = HashMap::new();
        let mut item_name_by_key: HashMap<String, String> = HashMap::new();
        for item in items {
            let op_us = origin_art_key(&item.outpoint);
            let orig_us = origin_art_key(&item.origin_outpoint);
            if item.authenticity_status == "brc150" || item.authenticity_status == "proven_brc150" {
                proven_outpoints.insert(op_us.clone());
                proven_outpoints.insert(orig_us.clone());
            }
            if let Some(uri) = item_art.get(&item.outpoint) {
                art_by_key.entry(op_us.clone()).or_insert_with(|| uri.clone());
                art_by_key.entry(orig_us.clone()).or_insert_with(|| uri.clone());
            }
            if !item.name.trim().is_empty() {
                item_name_by_key.entry(op_us).or_insert_with(|| item.name.clone());
                item_name_by_key.entry(orig_us).or_insert_with(|| item.name.clone());
            }
        }
        let mut peer_cache: HashMap<String, Option<AccountProfileView>> = HashMap::new();
        let mut batch_by_key: HashMap<String, usize> = HashMap::new();

        for entry in entries {
            let id = entry
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let kind = entry
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("payment")
                .to_string();
            let method = entry
                .get("method")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let origin = entry
                .get("origin")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let sats = entry.get("sats").and_then(Value::as_i64).unwrap_or(0);
            let signed_sats = if kind == "spent" && sats > 0 {
                -sats
            } else {
                sats
            };
            let status = entry
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("complete")
                .to_string();
            let txid = entry
                .get("txid")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let ts = handcash_storage::parse_timestamp_ms(
                entry
                    .get("at")
                    .or_else(|| entry.get("timestamp"))
                    .or_else(|| entry.get("createdAt")),
            )
            .unwrap_or(0);
            let counterparty = entry
                .get("friendLabel")
                .or_else(|| entry.get("counterparty"))
                .or_else(|| entry.get("recipient"))
                .or_else(|| entry.get("retry").and_then(|r| r.get("friendLabel").or_else(|| r.get("toAddress"))))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(ToString::to_string);
            let from_ik = entry
                .get("from")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let sender_profile = from_ik.as_deref().and_then(|ik| {
                let key = ik.to_ascii_lowercase();
                peer_cache
                    .entry(key)
                    .or_insert_with(|| self.identity_profile_for(&summary.chain, ik))
                    .clone()
            });
            let note = entry
                .get("note")
                .or_else(|| entry.get("description"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let failure_reason = entry
                .get("failureReason")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);

            let item_obj = entry.get("item").and_then(Value::as_object);
            let is_item = item_obj.is_some();
            let token_id = item_obj
                .and_then(|o| o.get("tokenId").and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let token_amt_raw = item_obj
                .and_then(|o| o.get("amt").or_else(|| o.get("amount")))
                .and_then(|v| v.as_str().map(ToString::to_string).or_else(|| v.as_u64().map(|n| n.to_string())));
            let token_dec = item_obj
                .and_then(|o| o.get("dec").or_else(|| o.get("decimals")).and_then(Value::as_u64))
                .unwrap_or(0) as u32;
            let is_token = token_id.is_some()
                || token_amt_raw.is_some()
                || item_obj
                    .and_then(|o| o.get("isToken").and_then(Value::as_bool))
                    .unwrap_or(false)
                || item_obj.and_then(|o| o.get("token")).is_some();
            let item_outpoint = item_obj
                .and_then(|o| o.get("outpoint").and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let raw_item_origin = item_obj
                .and_then(|o| o.get("origin").and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let item_icon = item_obj
                .and_then(|o| o.get("icon").and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let raw_item_name = item_obj
                .and_then(|o| o.get("name").and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let raw_item_app = item_obj
                .and_then(|o| o.get("app").and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);

            let (res_origin, res_name, res_app, res_media) = if is_item && !is_token {
                lookup_inscription_meta(
                    res_cache,
                    item_outpoint.as_deref(),
                    raw_item_origin.as_deref(),
                )
            } else {
                (None, None, None, None)
            };
            let item_origin = res_origin.or(raw_item_origin);
            let item_name = raw_item_name
                .filter(|n| !n.eq_ignore_ascii_case("collectable"))
                .or(res_name)
                .or_else(|| {
                    item_outpoint
                        .as_deref()
                        .and_then(|op| item_name_by_key.get(&origin_art_key(op)).cloned())
                })
                .or_else(|| {
                    item_origin
                        .as_deref()
                        .and_then(|o| item_name_by_key.get(&origin_art_key(o)).cloned())
                });
            let item_app = raw_item_app.or(res_app);
            let token_symbol = if is_token {
                item_obj
                    .and_then(|o| o.get("symbol").or_else(|| o.get("sym")).and_then(Value::as_str))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .or_else(|| item_name.clone())
            } else {
                None
            };
            let token_amount_display = if is_token {
                token_amt_raw
                    .as_deref()
                    .map(|a| format_token_amount_str(a, token_dec, token_symbol.as_deref()))
            } else {
                None
            };
            let explicit_image = item_obj
                .and_then(|o| {
                    o.get("imageUrl")
                        .or_else(|| o.get("image"))
                        .and_then(Value::as_str)
                })
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let item_image = resolve_activity_image(
                explicit_image.as_deref(),
                &[
                    item_icon.as_deref(),
                    res_media.as_deref(),
                    item_origin.as_deref(),
                    item_outpoint.as_deref(),
                ],
                &art_by_key,
                mem_art_guard.as_deref(),
                art_cache,
                &summary.chain,
            );
            let item_proven = item_outpoint
                .as_deref()
                .is_some_and(|op| proven_outpoints.contains(&origin_art_key(op)))
                || item_origin
                    .as_deref()
                    .is_some_and(|o| proven_outpoints.contains(&origin_art_key(o)))
                || item_obj
                    .and_then(|o| o.get("verified").and_then(Value::as_bool))
                    .unwrap_or(false);

            let title = entry
                .get("title")
                .or_else(|| entry.get("label"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| {
                    if is_token {
                        if let Some(ref sym) = token_symbol {
                            let m_low = method.as_deref().unwrap_or("").to_ascii_lowercase();
                            let cp_burn = counterparty
                                .as_deref()
                                .is_some_and(|c| c.eq_ignore_ascii_case(crate::bnt_native::BNT_BURN_HOLDER));
                            if m_low.contains("issue") {
                                return Some(format!("Issued {sym}"));
                            }
                            if m_low.contains("mint") {
                                return Some(format!("Minted {sym}"));
                            }
                            if m_low.contains("burn") || cp_burn {
                                return Some(format!("Burned {sym}"));
                            }
                            return Some(if kind == "spent" {
                                format!("Sent {sym}")
                            } else {
                                format!("Received {sym}")
                            });
                        }
                    }
                    if is_item && !is_token {
                        if let Some(ref nm) = item_name {
                            let m_low = method.as_deref().unwrap_or("").to_ascii_lowercase();
                            let cp_burn = counterparty
                                .as_deref()
                                .is_some_and(|c| c.eq_ignore_ascii_case(crate::bnt_native::BNT_BURN_HOLDER));
                            if m_low.contains("mint") || m_low.contains("issue") {
                                return Some(format!("Minted {nm}"));
                            }
                            if m_low.contains("burn") || cp_burn {
                                return Some(format!("Burned {nm}"));
                            }
                        }
                    }
                    item_name.clone()
                })
                .or_else(|| note.clone())
                .unwrap_or_else(|| match kind.as_str() {
                    "spent" => {
                        let m_low = method.as_deref().unwrap_or("").to_ascii_lowercase();
                        let cp_burn = counterparty
                            .as_deref()
                            .is_some_and(|c| c.eq_ignore_ascii_case(crate::bnt_native::BNT_BURN_HOLDER));
                        if m_low.contains("burn") || cp_burn {
                            if is_item { "Burned collectable".into() } else { "Burned coins".into() }
                        } else if is_item {
                            "Sent collectable".into()
                        } else {
                            "Sent coins".into()
                        }
                    }
                    "earned" => if is_item { "Received collectable".into() } else { "Received coins".into() },
                    _ => "Activity".into(),
                });
            let direction = match kind.as_str() {
                "spent" => "out",
                "earned" => "in",
                _ => "event",
            }
            .to_string();

            let asset_detail = if is_item {
                Some(ActivityAssetDetail {
                    name: item_name
                        .clone()
                        .or_else(|| token_symbol.clone())
                        .unwrap_or_else(|| if is_token { "Token".into() } else { "Collectable".into() }),
                    outpoint: item_outpoint.clone(),
                    origin: item_origin.clone(),
                    image: item_image.clone(),
                    app: item_app.clone(),
                    is_token,
                    token_id: token_id.clone(),
                    token_symbol: token_symbol.clone(),
                    token_amount_display: token_amount_display.clone(),
                    proven: item_proven,
                    role: Some(if direction == "out" { "spent".into() } else { "created".into() }),
                })
            } else {
                None
            };

            let dev_wallet_n = entry
                .get("devWalletN")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .filter(|&n| n > 0);
            let dev_wallet_label = entry
                .get("devWalletLabel")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let dev_wallet_pubkey = entry
                .get("devWalletPubkey")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_ascii_lowercase());
            let meta = ActivityDisplayMeta {
                method: method.clone(),
                sender_name: sender_profile.as_ref().map(|p| p.name.clone()),
                sender_avatar: sender_profile.and_then(|p| p.image_data_url),
                is_item,
                is_token,
                item_name: item_name.clone(),
                item_app: item_app.clone(),
                item_outpoint,
                item_origin,
                item_image: item_image.clone(),
                item_proven,
                token_id,
                token_symbol,
                token_amount_display,
                note: note.clone(),
                failure_reason,
                batch_count: if is_item && !is_token { 1 } else { 0 },
                stack_images: Vec::new(),
                assets: asset_detail.into_iter().collect(),
                dev_wallet_n,
                dev_wallet_label,
                dev_wallet_pubkey,
                ..Default::default()
            };

            // Fold batch collectable rows sharing the same txid + direction into one record
            // (mirroring TS `activityRecords.ts` batch folding).
            if is_item && !is_token {
                let batch_key = txid
                    .as_deref()
                    .map(|tx| format!("{}:{}", tx.to_ascii_lowercase(), direction))
                    .or_else(|| {
                        entry
                            .get("sendGroupId")
                            .or_else(|| entry.get("groupId"))
                            .or_else(|| entry.get("sendGroup"))
                            .and_then(Value::as_str)
                            .map(|g| format!("grp:{g}:{direction}"))
                    });
                if let Some(bkey) = batch_key {
                    if let Some(&existing_idx) = batch_by_key.get(&bkey) {
                        let existing_id = rows[existing_idx].activity_id.clone();
                        let existing_meta = activity_meta.entry(existing_id).or_default();
                        existing_meta.is_item = true;
                        existing_meta.assets.extend(meta.assets);
                        dedup_item_assets(existing_meta);
                        if existing_meta.batch_count > 1 {
                            let names: Vec<String> = existing_meta.assets.iter().map(|a| a.name.clone()).collect();
                            if let Some(series) = series_batch_label(&names) {
                                rows[existing_idx].title = format!("{} {series}", existing_meta.batch_count);
                            }
                        } else if let Some(ref nm) = existing_meta.item_name {
                            if is_generic_activity_title(&rows[existing_idx].title) {
                                rows[existing_idx].title = nm.clone();
                            }
                        }
                        continue;
                    }
                    if let Some(ref tx) = txid {
                        if let Some(&existing_idx) =
                            by_txid_dir.get(&(tx.to_ascii_lowercase(), direction.clone()))
                        {
                            batch_by_key.insert(bkey, existing_idx);
                        }
                    }
                }
            }

            if let Some(ref tx) = txid {
                let tx_low = tx.to_ascii_lowercase();
                let matched_idx = by_txid_dir
                    .get(&(tx_low.clone(), direction.clone()))
                    .copied()
                    .or_else(|| {
                        let idx = *by_txid_any.get(&tx_low)?;
                        let existing_kind = rows[idx].kind.to_ascii_lowercase();
                        let incoming_method = method
                            .as_deref()
                            .unwrap_or_default()
                            .to_ascii_lowercase();
                        let is_market = incoming_method.starts_with("market-")
                            || existing_kind.starts_with("market-");
                        let is_self_deal = (incoming_method.starts_with("market-purchase")
                            && existing_kind.starts_with("market-sale"))
                            || (incoming_method.starts_with("market-sale")
                                && existing_kind.starts_with("market-purchase"));
                        let is_action_mint_or_token = direction == "in"
                            && (is_item || is_token)
                            && matches!(
                                existing_kind.as_str(),
                                "action" | "tx" | "payment" | "issue-ipt" | "issue-bnt" | "mint-bnt" | ""
                            );
                        if (is_market && !is_self_deal) || is_action_mint_or_token {
                            Some(idx)
                        } else {
                            None
                        }
                    });
                if let Some(existing_idx) = matched_idx {
                    let row = &mut rows[existing_idx];
                    if !title.is_empty() && (!is_generic_activity_title(&title) || is_generic_activity_title(&row.title)) {
                        row.title = title;
                    }
                    if counterparty.is_some() {
                        row.counterparty = counterparty;
                    }
                    if origin.is_some() {
                        row.app_origin = origin;
                    }
                    if let Some(ref m) = method {
                        let m_low = m.to_ascii_lowercase();
                        let is_rich_method = m_low.contains("mint")
                            || m_low.contains("issue")
                            || m_low.contains("burn")
                            || m_low.contains("market")
                            || m_low.contains("send-")
                            || m_low.contains("receive-");
                        if is_rich_method
                            || row.kind.is_empty()
                            || row.kind == "payment"
                            || row.kind == "tx"
                            || row.kind == "action"
                            || row.kind == "spent"
                            || row.kind == "earned"
                        {
                            row.kind = m.clone();
                        }
                    }
                    // Minted items, issued tokens, and internalized receives are incoming (`in`)
                    // even when this wallet paid the transaction fee in `activity_view`.
                    if direction == "in" && (is_item || is_token || signed_sats > 0) {
                        row.direction = "in".into();
                        if is_token || is_item {
                            row.satoshis = signed_sats;
                        } else if signed_sats > 0 && row.satoshis <= 0 {
                            row.satoshis = signed_sats;
                        }
                    }
                    if ts > 0 && row.sort_ts_ms < MIN_VALID_EPOCH_MS {
                        row.sort_ts_ms = ts;
                    }
                    let target_id = row.activity_id.clone();
                    if let Some(prev) = activity_meta.get_mut(&target_id) {
                        if meta.is_item && !meta.is_token && prev.is_item && !prev.is_token {
                            if prev.method.is_none() { prev.method = meta.method; }
                            if prev.note.is_none() { prev.note = meta.note; }
                            if prev.item_app.is_none() { prev.item_app = meta.item_app; }
                            prev.item_proven |= meta.item_proven;
                            prev.assets.extend(meta.assets);
                            dedup_item_assets(prev);
                        } else {
                            if prev.method.is_none() { prev.method = meta.method; }
                            if prev.sender_name.is_none() { prev.sender_name = meta.sender_name; }
                            if prev.sender_avatar.is_none() { prev.sender_avatar = meta.sender_avatar; }
                            if prev.note.is_none() { prev.note = meta.note; }
                            if prev.failure_reason.is_none() { prev.failure_reason = meta.failure_reason; }
                            if prev.dev_wallet_n.is_none() { prev.dev_wallet_n = meta.dev_wallet_n; }
                            if prev.dev_wallet_label.is_none() { prev.dev_wallet_label = meta.dev_wallet_label; }
                            if prev.dev_wallet_pubkey.is_none() { prev.dev_wallet_pubkey = meta.dev_wallet_pubkey; }
                            if !prev.is_item && meta.is_item {
                                prev.is_item = true;
                                prev.is_token = meta.is_token;
                                prev.item_name = meta.item_name;
                                prev.item_app = meta.item_app;
                                prev.item_outpoint = meta.item_outpoint;
                                prev.item_origin = meta.item_origin;
                                prev.item_image = meta.item_image;
                                prev.item_proven = meta.item_proven;
                                prev.token_id = meta.token_id;
                                prev.token_symbol = meta.token_symbol;
                                prev.token_amount_display = meta.token_amount_display;
                                prev.batch_count = meta.batch_count;
                                prev.assets = meta.assets;
                            }
                        }
                    } else {
                        activity_meta.insert(target_id, meta);
                    }
                    continue;
                }
            }

            if !id.is_empty() {
                let new_idx = rows.len();
                if let Some(ref tx) = txid {
                    let tx_low = tx.to_ascii_lowercase();
                    by_txid_dir.insert((tx_low.clone(), direction.clone()), new_idx);
                    by_txid_any.entry(tx_low.clone()).or_insert(new_idx);
                    if is_item && !is_token {
                        batch_by_key.insert(format!("{tx_low}:{direction}"), new_idx);
                    }
                } else if is_item && !is_token {
                    if let Some(g) = entry
                        .get("sendGroupId")
                        .or_else(|| entry.get("groupId"))
                        .or_else(|| entry.get("sendGroup"))
                        .and_then(Value::as_str)
                    {
                        batch_by_key.insert(format!("grp:{g}:{direction}"), new_idx);
                    }
                }
                let row_kind = method.clone().unwrap_or(kind);
                activity_meta.insert(id.clone(), meta);
                rows.push(ActivityRow {
                    activity_id: id,
                    txid,
                    kind: row_kind,
                    direction,
                    satoshis: signed_sats,
                    status,
                    title,
                    counterparty,
                    app_origin: origin,
                    sort_ts_ms: ts,
                });
            }
        }
        rows.sort_by_key(|r| std::cmp::Reverse(r.sort_ts_ms));
    }

    /// Enrich Activity rows whose counterparty matches one of the active account's own
    /// developer wallets (by raw identity key, `peerpay:` URI, legacy `"Dev key N"`, or label).
    fn enrich_activity_with_dev_wallets(
        &self,
        rows: &[ActivityRow],
        activity_meta: &mut HashMap<String, ActivityDisplayMeta>,
    ) {
        if rows.is_empty() {
            return;
        }
        let wallets = crate::dev_keys::list_own_dev_wallets(self);
        if wallets.is_empty() {
            return;
        }
        for row in rows {
            let Some(cp) = row
                .counterparty
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let Some(matched) = crate::dev_keys::match_own_dev_wallet_counterparty(&wallets, cp) else {
                continue;
            };
            let meta = activity_meta.entry(row.activity_id.clone()).or_default();
            if meta.dev_wallet_n.is_none() && matched.n > 0 {
                meta.dev_wallet_n = Some(matched.n);
            }
            if meta.dev_wallet_label.is_none() {
                meta.dev_wallet_label = Some(matched.label.clone());
            }
            if meta.dev_wallet_pubkey.is_none() {
                meta.dev_wallet_pubkey = Some(matched.public_key.clone());
            }
        }
    }

    /// Enrich Activity rows (including older history items from `activity_view`) with
    /// Batch-enrich loaded activity rows with durable transaction lifecycle and broadcast
    /// outbox retry diagnostics from SQLite (`transactions` + `outbox`).
    fn enrich_activity_from_tx_lifecycle(
        &self,
        summary: &SessionSummary,
        rows: &mut [ActivityRow],
        activity_meta: &mut HashMap<String, ActivityDisplayMeta>,
    ) {
        let txids: Vec<String> = rows
            .iter()
            .filter_map(|r| r.txid.as_deref())
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        if txids.is_empty() {
            return;
        }
        let Ok(lifecycle_map) = self.engine.read_tx_lifecycle_map_sync(
            &summary.account_id,
            summary.generation,
            &txids,
        ) else {
            return;
        };
        if lifecycle_map.is_empty() {
            return;
        }
        for row in rows.iter_mut() {
            let Some(ref tx_raw) = row.txid else {
                continue;
            };
            let tx_low = tx_raw.trim().to_ascii_lowercase();
            let Some(lc) = lifecycle_map.get(&tx_low) else {
                continue;
            };
            let meta = activity_meta.entry(row.activity_id.clone()).or_default();
            meta.tx_status = Some(lc.status.clone());
            meta.arc_status = lc.arc_status.clone();
            meta.conflict_txid = lc.conflict_txid.clone();
            meta.double_spent_outpoints = lc.double_spent_outpoints.clone();
            meta.block_height = lc.block_height;
            meta.has_beef = lc.has_beef;
            meta.outbox_status = lc.outbox_status.clone();
            meta.outbox_attempts = lc.outbox_attempts;
            meta.outbox_next_retry_at_ms = lc.outbox_next_retry_at_ms;
            meta.outbox_last_error = lc.outbox_last_error.clone();
            meta.outbox_last_tried_at_ms = lc.outbox_last_tried_at_ms;
            if meta.failure_reason.is_none() {
                meta.failure_reason = lc.failure_reason.clone();
            }
            let lc_low = lc.status.to_ascii_lowercase();
            let row_low = row.status.to_ascii_lowercase();
            let authoritative = matches!(
                lc_low.as_str(),
                "reorg_orphaned"
                    | "invalidated"
                    | "proven_rejected"
                    | "abandoned"
                    | "mined"
                    | "seen"
                    | "queued"
                    | "accepted"
            );
            let downgrade_from_seen = row_low == "seen"
                && matches!(lc_low.as_str(), "accepted" | "queued");
            if authoritative && !downgrade_from_seen && (row_low != "mined" || lc_low == "reorg_orphaned") {
                row.status = lc.status.clone();
            }
        }
    }

    /// Re-submit an existing signed transaction's BEEF through the broadcaster without
    /// creating a new spend. Refuses mined, invalidated, or missing-BEEF transactions.
    /// When the transaction carries a peer BRC-29 payment notice, re-delivers it on
    /// Accepted/Queued or voids it on permanent rejection.
    pub fn rebroadcast_tx_now(&self, txid: &str) -> Result<handcash_engine::RebroadcastResult, String> {
        let (summary, root) = {
            let guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
            let active = guard
                .as_ref()
                .ok_or_else(|| "Unlock your wallet first.".to_string())?;
            (active.summary.clone(), active.deriver.root_key().clone())
        };
        let res = self
            .engine
            .block_on(self.engine.rebroadcast_tx_now(
                &summary.account_id,
                summary.generation,
                txid,
            ))
            .map_err(|e| e.to_string())?;
        match &res {
            handcash_engine::RebroadcastResult::Accepted { .. }
            | handcash_engine::RebroadcastResult::Queued { .. } => {
                if let Some(notice) = crate::messagebox::load_brc29_payment_notice(
                    self,
                    &summary.chain,
                    &summary.identity_key,
                    txid,
                ) {
                    if notice.status != "void" {
                        let beef = self
                            .engine
                            .get_tx_source_bytes(&summary.account_id, summary.generation, txid)
                            .ok()
                            .flatten()
                            .filter(|(k, _)| k == "beef")
                            .and_then(|(_, bytes)| crate::messagebox::notice_atomic_beef(&notice.txid, bytes));
                        if self.engine.block_on(
                            crate::messagebox::deliver_brc29_payment_notice(
                                self,
                                &root,
                                &summary.chain,
                                &summary.identity_key,
                                &notice,
                                beef.as_deref(),
                            ),
                        ) {
                            crate::native_services::settle_journal_notice(
                                self,
                                &summary.chain,
                                &summary.identity_key,
                                &notice.txid,
                                notice.output_index,
                            );
                        }
                    }
                }
            }
            handcash_engine::RebroadcastResult::Rejected { .. } => {
                crate::messagebox::mark_brc29_payment_notice_status(
                    self,
                    &summary.chain,
                    &summary.identity_key,
                    txid,
                    "void",
                );
                crate::native_services::void_journal_notices(
                    self,
                    &summary.chain,
                    &summary.identity_key,
                    &[txid.to_string()],
                );
            }
            handcash_engine::RebroadcastResult::Unavailable { .. } => {}
        }
        Ok(res)
    }

    /// Check whether the active account holds a spendable wallet output on `txid`
    /// (or an unconfirmed descendant) that can anchor a CPFP child transaction.
    pub fn can_cpfp_tx(&self, txid: &str) -> bool {
        let summary = {
            let guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
            let Some(active) = guard.as_ref() else {
                return false;
            };
            active.summary.clone()
        };
        if self
            .engine
            .has_cpfp_candidate_for_tx(&summary.account_id, summary.generation, txid)
            .unwrap_or(false)
        {
            return true;
        }
        crate::bnt_native::has_bnt_cpfp_candidate(self, &summary, txid)
    }

    /// Create and broadcast a Child Pays For Parent (CPFP) self-spend to accelerate an
    /// unconfirmed insufficient-fee transaction.
    pub fn cpfp_tx_now(&self, txid: &str) -> Result<handcash_engine::CpfpResult, String> {
        let (summary, root) = {
            let guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
            let active = guard
                .as_ref()
                .ok_or_else(|| "Unlock your wallet first.".to_string())?;
            (active.summary.clone(), active.deriver.root_key().clone())
        };
        let deriver = KeyDeriver::new(root);
        let res = self
            .engine
            .block_on(self.engine.cpfp_tx(
                &summary.account_id,
                summary.generation,
                txid,
                150,
                &deriver,
            ))
            .map_err(|e| e.to_string())?;
        if matches!(res, handcash_engine::CpfpResult::Unavailable { .. }) {
            if let Some(bnt_res) = crate::bnt_native::cpfp_self_transfer_bnt_for_tx(
                self,
                &summary,
                &deriver,
                txid,
                150,
            )? {
                return Ok(bnt_res);
            }
        }
        Ok(res)
    }

    /// Remove a single clearable failed/invalidated/abandoned activity row.
    pub fn delete_clearable_activity_row(&self, activity_id: &str) -> Result<bool, String> {
        let (account_id, generation) = {
            let guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
            let active = guard
                .as_ref()
                .ok_or_else(|| "Unlock your wallet first.".to_string())?;
            (active.summary.account_id.clone(), active.summary.generation)
        };
        self.engine
            .block_on(self.engine.delete_clearable_activity_row(&account_id, generation, activity_id))
            .map_err(|e| e.to_string())
    }

    /// `1sat` NFT and `bnt`/`ipt` (plus legacy read-only `bsv21`) token metadata, images, batch counts, and asset
    /// breakdowns from SQLite `utxos`/`items` and local inscription/art caches.
    fn enrich_activity_from_ledger_assets(
        &self,
        summary: &SessionSummary,
        rows: &mut [ActivityRow],
        activity_meta: &mut HashMap<String, ActivityDisplayMeta>,
        items: &[ItemCardRow],
        item_meta: &HashMap<String, ItemDisplayMeta>,
        item_art: &HashMap<String, Arc<str>>,
        res_cache: Option<&serde_json::Map<String, Value>>,
        art_cache: Option<&serde_json::Map<String, Value>>,
    ) {
        let txids: Vec<String> = rows
            .iter()
            .filter_map(|r| r.txid.as_deref())
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        if txids.is_empty() {
            return;
        }
        let Ok(ledger_assets) = self.engine.read_activity_tx_assets_sync(
            &summary.account_id,
            summary.generation,
            &txids,
        ) else {
            return;
        };
        if ledger_assets.is_empty() {
            return;
        }

        let mut by_txid: HashMap<String, Vec<handcash_storage::ActivityTxAsset>> = HashMap::new();
        for asset in ledger_assets {
            by_txid.entry(asset.txid.clone()).or_default().push(asset);
        }

        let mem_art_guard = self.item_art_mem.lock().ok();

        let mut art_by_key: HashMap<String, Arc<str>> = HashMap::new();
        let mut proven_keys: HashSet<String> = HashSet::new();
        let mut held_name_by_key: HashMap<String, String> = HashMap::new();
        let mut held_app_by_key: HashMap<String, String> = HashMap::new();
        let mut held_media_by_key: HashMap<String, String> = HashMap::new();
        for item in items {
            let op_us = origin_art_key(&item.outpoint);
            let orig_us = origin_art_key(&item.origin_outpoint);
            if item.authenticity_status == "brc150" || item.authenticity_status == "proven_brc150" {
                proven_keys.insert(op_us.clone());
                proven_keys.insert(orig_us.clone());
            }
            if let Some(uri) = item_art.get(&item.outpoint) {
                art_by_key.entry(op_us.clone()).or_insert_with(|| uri.clone());
                art_by_key.entry(orig_us.clone()).or_insert_with(|| uri.clone());
            }
            if !item.name.trim().is_empty() {
                held_name_by_key.entry(op_us.clone()).or_insert_with(|| item.name.clone());
                held_name_by_key.entry(orig_us.clone()).or_insert_with(|| item.name.clone());
            }
            if let Some(im) = item_meta.get(&item.outpoint) {
                if let Some(ref app) = im.app {
                    held_app_by_key.entry(op_us.clone()).or_insert_with(|| app.clone());
                    held_app_by_key.entry(orig_us.clone()).or_insert_with(|| app.clone());
                }
                if let Some(ref media) = im.media_origin {
                    held_media_by_key.entry(op_us.clone()).or_insert_with(|| media.clone());
                    held_media_by_key.entry(orig_us.clone()).or_insert_with(|| media.clone());
                }
            }
        }

        for row in rows.iter_mut() {
            let Some(ref tx_raw) = row.txid else {
                continue;
            };
            let tx_low = tx_raw.trim().to_ascii_lowercase();
            let Some(tx_assets) = by_txid.get(&tx_low) else {
                continue;
            };

            let meta = activity_meta.entry(row.activity_id.clone()).or_default();
            if meta.note.is_none() && !row.title.trim().is_empty() {
                meta.note = Some(row.title.clone());
            }

            // Partition into token (`bnt`/`bntft`/`iptft`, plus legacy read-only `bsv21`) vs NFT (`1sat`/`bntnft`/`iptnft`) assets.
            let token_assets: Vec<&handcash_storage::ActivityTxAsset> = tx_assets
                .iter()
                .filter(|a| matches!(a.basket.as_str(), "bsv21" | "bnt" | "bntft" | "iptft"))
                .collect();
            let nft_assets: Vec<&handcash_storage::ActivityTxAsset> = tx_assets
                .iter()
                .filter(|a| matches!(a.basket.as_str(), "1sat" | "bntnft" | "iptnft"))
                .collect();

            if !token_assets.is_empty() {
                // Aggregate token movement from derivation_json (`op`, `id`/`tokenId`, `amt`/`amount`, `sym`/`symbol`, `dec`/`decimals`, `icon`).
                let mut primary_token_id: Option<String> = meta.token_id.clone();
                let mut primary_symbol: Option<String> = meta.token_symbol.clone();
                let mut primary_dec: u32 = 0;
                let mut primary_icon: Option<String> = None;
                let mut is_mint = false;
                let mut created_sum: u128 = 0;
                let mut spent_sum: u128 = 0;
                let mut tok_details: Vec<ActivityAssetDetail> = Vec::new();

                for a in &token_assets {
                    let parsed = a
                        .derivation_json
                        .as_deref()
                        .and_then(|s| serde_json::from_str::<Value>(s).ok());
                    let obj = parsed.as_ref().and_then(Value::as_object);
                    let op = obj.and_then(|o| o.get("op").and_then(Value::as_str)).unwrap_or("");
                    if op.to_ascii_lowercase().contains("mint") || op.to_ascii_lowercase().contains("deploy") {
                        is_mint = true;
                    }
                    let tid = obj
                        .and_then(|o| o.get("id").or_else(|| o.get("tokenId")).and_then(Value::as_str))
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                        .unwrap_or_else(|| origin_art_key(&a.origin_outpoint));
                    let sym = obj
                        .and_then(|o| o.get("sym").or_else(|| o.get("symbol")).and_then(Value::as_str))
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string);
                    let dec = obj
                        .and_then(|o| o.get("dec").or_else(|| o.get("decimals")).and_then(Value::as_u64))
                        .unwrap_or(0) as u32;
                    let amt_u = obj
                        .and_then(|o| o.get("amt").or_else(|| o.get("amount")))
                        .and_then(|v| v.as_str().and_then(|s| s.parse::<u128>().ok()).or_else(|| v.as_u64().map(|n| n as u128)))
                        .unwrap_or(0);
                    let icon = obj
                        .and_then(|o| o.get("icon").and_then(Value::as_str))
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string);

                    if primary_token_id.is_none() { primary_token_id = Some(tid.clone()); }
                    if primary_symbol.is_none() { primary_symbol = sym.clone(); }
                    if primary_dec == 0 && dec > 0 { primary_dec = dec; }
                    if primary_icon.is_none() { primary_icon = icon.clone(); }

                    if a.role == "spent" {
                        spent_sum = spent_sum.saturating_add(amt_u);
                    } else {
                        created_sum = created_sum.saturating_add(amt_u);
                    }

                    let img = resolve_activity_image(
                        None,
                        &[icon.as_deref(), Some(tid.as_str()), Some(a.origin_outpoint.as_str())],
                        &art_by_key,
                        mem_art_guard.as_deref(),
                        art_cache,
                        &summary.chain,
                    );
                    let amt_disp = if amt_u > 0 {
                        Some(format_token_amount_str(&amt_u.to_string(), dec, sym.as_deref()))
                    } else {
                        None
                    };
                    let token_app = match a.basket.as_str() {
                        "iptft" => "IPT",
                        "bnt" | "bntft" => "BNT",
                        _ => "Token",
                    };
                    tok_details.push(ActivityAssetDetail {
                        name: sym.clone().unwrap_or_else(|| "Token".into()),
                        outpoint: Some(a.outpoint.clone()),
                        origin: Some(tid.clone()),
                        image: img,
                        app: Some(token_app.into()),
                        is_token: true,
                        token_id: Some(tid),
                        token_symbol: sym,
                        token_amount_display: amt_disp,
                        proven: a.authenticity_status == "brc150" || a.authenticity_status == "proven_brc150",
                        role: Some(a.role.clone()),
                    });
                }

                let net_amt = if spent_sum > created_sum {
                    spent_sum - created_sum
                } else if created_sum > 0 {
                    created_sum
                } else {
                    spent_sum
                };
                let is_out = spent_sum > created_sum || row.direction == "out" || row.direction == "outgoing";
                meta.is_item = true;
                meta.is_token = true;
                if meta.token_id.is_none() { meta.token_id = primary_token_id.clone(); }
                if meta.token_symbol.is_none() { meta.token_symbol = primary_symbol.clone(); }
                if meta.token_amount_display.is_none() && net_amt > 0 {
                    meta.token_amount_display = Some(format_token_amount_str(
                        &net_amt.to_string(),
                        primary_dec,
                        meta.token_symbol.as_deref(),
                    ));
                }
                if meta.item_name.is_none() {
                    meta.item_name = meta.token_symbol.clone();
                }
                if meta.item_image.is_none() {
                    meta.item_image = resolve_activity_image(
                        None,
                        &[
                            primary_icon.as_deref(),
                            meta.token_id.as_deref(),
                        ],
                        &art_by_key,
                        mem_art_guard.as_deref(),
                        art_cache,
                        &summary.chain,
                    );
                }
                if meta.method.is_none() {
                    meta.method = Some(if is_mint {
                        "mint-token".into()
                    } else if is_out {
                        "send-token".into()
                    } else {
                        "receive-token".into()
                    });
                }
                if meta.assets.is_empty() {
                    meta.assets = tok_details;
                }
                if is_generic_activity_title(&row.title) {
                    let sym = meta.token_symbol.as_deref().unwrap_or("token");
                    row.title = if is_mint {
                        format!("Minted {sym}")
                    } else if is_out {
                        format!("Sent {sym}")
                    } else {
                        format!("Received {sym}")
                    };
                }
            }

            if !nft_assets.is_empty() && !meta.is_token {
                // Deduplicate by origin (falling back to outpoint) so a market-list, cancel, or
                // self-transfer (which both spends the old tip and creates a new 1sat output for
                // the same item) counts as 1 item and retains local art/provenance from either row.
                let mut seen_by_key: HashMap<String, usize> = HashMap::new();
                let mut built_assets: Vec<ActivityAssetDetail> = Vec::new();
                let mut all_spent = true;
                let mut any_proven = meta.item_proven;

                for a in &nft_assets {
                    let op_us = origin_art_key(&a.outpoint);
                    if a.role != "spent" {
                        all_spent = false;
                    }
                    let orig_us = origin_art_key(&a.origin_outpoint);
                    let (res_orig, res_name, res_app, res_media) =
                        lookup_inscription_meta(res_cache, Some(&a.outpoint), Some(&a.origin_outpoint));
                    let resolved_origin = res_orig
                        .filter(|o| origin_art_key(o) != op_us || orig_us == op_us)
                        .unwrap_or_else(|| a.origin_outpoint.clone());
                    let resolved_orig_us = origin_art_key(&resolved_origin);
                    let dedup_key = if !resolved_orig_us.is_empty() {
                        resolved_orig_us.clone()
                    } else {
                        op_us.clone()
                    };
                    let media_orig = res_media
                        .or_else(|| held_media_by_key.get(&op_us).cloned())
                        .or_else(|| held_media_by_key.get(&resolved_orig_us).cloned());

                    let name = Some(a.name.trim().to_string())
                        .filter(|n| !n.is_empty() && !n.eq_ignore_ascii_case("collectable"))
                        .or(res_name)
                        .or_else(|| held_name_by_key.get(&op_us).cloned())
                        .or_else(|| held_name_by_key.get(&resolved_orig_us).cloned())
                        .unwrap_or_else(|| "Collectable".into());
                    let app = res_app
                        .or_else(|| held_app_by_key.get(&op_us).cloned())
                        .or_else(|| held_app_by_key.get(&resolved_orig_us).cloned());
                    let proven = a.authenticity_status == "brc150"
                        || a.authenticity_status == "proven_brc150"
                        || proven_keys.contains(&op_us)
                        || proven_keys.contains(&resolved_orig_us);
                    if proven {
                        any_proven = true;
                    }

                    // Resolve image: local art map -> engine blob cache -> item_art_mem -> durable cache.
                    let mut img = resolve_activity_image(
                        None,
                        &[
                            media_orig.as_deref(),
                            Some(resolved_origin.as_str()),
                            Some(a.outpoint.as_str()),
                        ],
                        &art_by_key,
                        mem_art_guard.as_deref(),
                        art_cache,
                        &summary.chain,
                    );
                    // If we only got a remote fallback URL (or None), check the local inscription blob hash if present.
                    if img.as_deref().is_none_or(|s| !s.starts_with("data:")) {
                        if let Some(ref hash) = a.art_blob_hash {
                            if let Some(data_uri) = self.resolve_blob_art_cached(&summary.account_id, summary.generation, hash, None) {
                                img = Some(data_uri.to_string());
                            }
                        }
                    }

                    if let Some(&existing_idx) = seen_by_key.get(&dedup_key) {
                        let existing = &mut built_assets[existing_idx];
                        let upgrade_img = img.as_deref().is_some_and(|u| u.starts_with("data:"))
                            && existing.image.as_deref().is_none_or(|u| !u.starts_with("data:"));
                        if existing.image.is_none() || upgrade_img {
                            existing.image = img;
                        }
                        if existing.name.eq_ignore_ascii_case("collectable") && !name.eq_ignore_ascii_case("collectable") {
                            existing.name = name;
                        }
                        if existing.app.is_none() {
                            existing.app = app;
                        }
                        existing.proven |= proven;
                        if a.role != "spent" {
                            existing.outpoint = Some(a.outpoint.clone());
                            existing.role = Some(a.role.clone());
                        }
                        continue;
                    }
                    seen_by_key.insert(dedup_key, built_assets.len());
                    built_assets.push(ActivityAssetDetail {
                        name,
                        outpoint: Some(a.outpoint.clone()),
                        origin: Some(resolved_origin),
                        image: img,
                        app,
                        is_token: false,
                        token_id: None,
                        token_symbol: None,
                        token_amount_display: None,
                        proven,
                        role: Some(a.role.clone()),
                    });
                }

                if !built_assets.is_empty() {
                    meta.is_item = true;
                    meta.item_proven |= any_proven;
                    meta.assets.extend(built_assets);
                    dedup_item_assets(meta);
                    let count = meta.batch_count;
                    if meta.method.is_none() {
                        meta.method = Some(if all_spent {
                            "send-collectable".into()
                        } else {
                            "receive-collectable".into()
                        });
                    }
                    if is_generic_activity_title(&row.title) {
                        if count > 1 {
                            let names: Vec<String> = meta.assets.iter().map(|a| a.name.clone()).collect();
                            if let Some(series) = series_batch_label(&names) {
                                row.title = format!("{count} {series}");
                            } else {
                                row.title = format!("{count} collectables");
                            }
                        } else if let Some(ref name) = meta.item_name {
                            row.title = name.clone();
                        }
                    }
                }
            }
        }
    }

    fn read_inscription_res_cache(&self) -> Option<Arc<serde_json::Map<String, Value>>> {
        let fp = self.durable.file_fingerprint(INSCRIPTION_RESOLUTION_KEY)?;
        if let Ok(guard) = self.inscription_res_cache.lock() {
            if let Some((cached_fp, ref map)) = *guard {
                if cached_fp == fp {
                    return Some(Arc::clone(map));
                }
            }
        }
        let parsed = self
            .durable
            .get(INSCRIPTION_RESOLUTION_KEY)
            .and_then(|s| serde_json::from_str::<serde_json::Map<String, Value>>(&s).ok())
            .map(Arc::new)?;
        if let Ok(mut guard) = self.inscription_res_cache.lock() {
            *guard = Some((fp, Arc::clone(&parsed)));
        }
        Some(parsed)
    }

    fn read_item_art_durable_cache(&self) -> Option<Arc<serde_json::Map<String, Value>>> {
        let fp = self.durable.file_fingerprint(ITEM_ART_CACHE_KEY)?;
        if let Ok(guard) = self.item_art_durable_cache.lock() {
            if let Some((cached_fp, ref map)) = *guard {
                if cached_fp == fp {
                    return Some(Arc::clone(map));
                }
            }
        }
        let parsed = self
            .durable
            .get(ITEM_ART_CACHE_KEY)
            .and_then(|s| serde_json::from_str::<serde_json::Map<String, Value>>(&s).ok())
            .map(Arc::new)?;
        if let Ok(mut guard) = self.item_art_durable_cache.lock() {
            *guard = Some((fp, Arc::clone(&parsed)));
        }
        Some(parsed)
    }

    pub(crate) fn cached_bnt_ledger(
        &self,
        key: &str,
        fp: (u64, u128),
    ) -> Option<Arc<crate::bnt_native::BntLedger>> {
        let guard = self.bnt_ledger_cache.lock().ok()?;
        let (cached_fp, ref ledger) = guard.get(key)?;
        if *cached_fp == fp {
            Some(Arc::clone(ledger))
        } else {
            None
        }
    }

    pub(crate) fn store_bnt_ledger(
        &self,
        key: &str,
        fp: (u64, u128),
        ledger: Arc<crate::bnt_native::BntLedger>,
    ) {
        if let Ok(mut guard) = self.bnt_ledger_cache.lock() {
            insert_bounded(&mut guard, 4, key.to_string(), (fp, ledger));
        }
    }

    pub(crate) fn invalidate_bnt_ledger(&self, key: &str) {
        if let Ok(mut guard) = self.bnt_ledger_cache.lock() {
            guard.remove(key);
        }
    }

    fn resolve_blob_art_cached(
        &self,
        account_id: &str,
        generation: u64,
        hash: &str,
        mime_hint: Option<&str>,
    ) -> Option<Arc<str>> {
        if let Ok(cache) = self.engine_blob_art_cache.lock() {
            if let Some(cached) = cache.get(hash) {
                return cached.clone();
            }
        }
        let resolved: Option<Arc<str>> = self
            .engine
            .read_blob_capped_sync(
                account_id,
                generation,
                hash,
                crate::bnt_native::BNT_MAX_CONTENT_BYTES + 64 * 1024,
            )
            .ok()
            .flatten()
            .and_then(|bytes| decode_engine_art_blob(&bytes, mime_hint))
            .map(Arc::<str>::from);
        if let Ok(mut cache) = self.engine_blob_art_cache.lock() {
            insert_bounded_bytes(
                &mut cache,
                MAX_ENGINE_BLOB_ART_CACHE_ENTRIES,
                MAX_ENGINE_BLOB_ART_CACHE_BYTES,
                hash.to_string(),
                resolved.clone(),
                |v| v.as_ref().map_or(0, |a| a.len()),
            );
        }
        resolved
    }

    /// Request the next 100-row page of older activity rows from SQLite `activity_view`
    /// and trigger a snapshot refresh so the UI renders them with full NFT/token enrichment.
    pub fn load_more_activity(&self) -> Result<usize, String> {
        let summary = self
            .current_session_summary()
            .ok_or_else(|| "Unlock your wallet first.".to_string())?;
        let next_pages = {
            let mut map = self
                .activity_pages_loaded
                .lock()
                .map_err(|_| "Activity page lock poisoned".to_string())?;
            let entry = map.entry(summary.account_id.clone()).or_insert(1);
            *entry = (*entry + 1).min(20);
            *entry
        };
        let next = self.patch_tx.borrow().wrapping_add(1);
        let _ = self.patch_tx.send(next);
        Ok(next_pages)
    }

    pub fn import_brc38_json(&self, json: String) -> Result<String, String> {
        let (summary, master_ik) = {
            let guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
            let active = guard.as_ref().ok_or_else(|| "Unlock your wallet first.".to_string())?;
            (active.summary.clone(), active.vault.record.identity_key.clone())
        };
        let meta_changed = crate::account_metadata::apply_brc38_handcash_metadata(
            &json,
            &self.durable,
            &summary.chain,
            summary.account_index,
            &summary.identity_key,
            Some(&master_ik),
        );
        let stats = self
            .engine
            .block_on(
                self.engine
                    .import_brc38(&summary.account_id, summary.generation, json),
            )
            .map_err(|e| e.to_string())?;
        if meta_changed {
            self.notify_snapshot_changed();
        }
        Ok(format!(
            "Imported {} UTXOs, {} items, {} transactions.",
            stats.utxos, stats.items, stats.transactions
        ))
    }

    /// Non-destructively seed the active account's `AccountStore` from a read-only legacy
    /// `ToolboxDb` if `AccountStore` has no wallet state yet. Never modifies `toolbox-sqlite/`.
    /// Also backfills missing BRC-29 `derivation_json` on existing unkeyed funding UTXOs
    /// seeded before top-level `derivationPrefix`/`derivationSuffix` were preserved.
    pub async fn seed_engine_from_toolbox_if_empty(&self, summary: &SessionSummary) -> Result<bool, String> {
        if self
            .engine
            .has_wallet_state(&summary.account_id, summary.generation)
            .unwrap_or(false)
        {
            if self
                .engine
                .has_unkeyed_funding_utxos(&summary.account_id, summary.generation)
                .unwrap_or(false)
            {
                if let Ok(Some(tb)) = self.toolbox.open_if_exists(&summary.toolbox_db_name) {
                    if let Ok(outs) = tb.execute_read("findOutputs", &serde_json::json!({}), None) {
                        if let Some(arr) = outs.as_array() {
                            let mut entries: Vec<(String, String)> = Vec::new();
                            for row in arr {
                                let Some(txid) = row
                                    .get("txid")
                                    .and_then(|v| v.as_str())
                                    .map(|s| s.trim().to_ascii_lowercase())
                                    .filter(|s| !s.is_empty())
                                else {
                                    continue;
                                };
                                let Some(vout) = row.get("vout").and_then(|v| v.as_u64()) else {
                                    continue;
                                };
                                if let Some(dj) = handcash_storage::extract_output_derivation_json(row) {
                                    entries.push((format!("{txid}.{vout}"), dj));
                                }
                            }
                            if !entries.is_empty() {
                                let _ = self
                                    .engine
                                    .backfill_utxo_derivations(
                                        &summary.account_id,
                                        summary.generation,
                                        entries,
                                    )
                                    .await;
                            }
                        }
                    }
                }
            }
            return Ok(false);
        }
        let Ok(Some(tb)) = self.toolbox.open_if_exists(&summary.toolbox_db_name) else {
            return Ok(false);
        };
        let tb_json = export_brc38_from_toolbox(&tb, now_ms())?;
        self.engine
            .import_brc38(&summary.account_id, summary.generation, tb_json)
            .await
            .map_err(|e| e.to_string())?;
        Ok(true)
    }

    /// Persist the authoritative displayed balance for `summary` (including `0` when emptied)
    /// so stale cached values are never resurrected.
    pub(crate) fn persist_last_trusted_balance(&self, summary: &SessionSummary, sats: u64) {
        let cache_key = format!(
            "handcash.balance.lastTrusted:{}:{}",
            summary.chain, summary.identity_key
        );
        let payload = serde_json::json!({
            "chain": summary.chain,
            "identityKey": summary.identity_key,
            "displayedSatoshis": sats,
            "spendableSatoshis": sats,
            "updatedAt": now_ms(),
        })
        .to_string();
        let _ = self.durable.set(&cache_key, &payload, false);
    }

    /// Reconcile confirmed-spent outpoints directly in local wallet storage (`handcash-storage`)
    /// without requiring any device bridge. Updates cached balance and notifies UI subscribers.
    pub fn reconcile_spent_outpoints(
        &self,
        spent: &[(String, Option<String>)],
    ) -> Result<usize, String> {
        let summary = self
            .current_session_summary()
            .ok_or_else(|| "Unlock your wallet first.".to_string())?;
        let updated = self
            .engine
            .reconcile_spent_outpoints(&summary.account_id, summary.generation, spent)
            .map_err(|e| e.to_string())?;
        if let Ok(bal) = self
            .engine
            .block_on(self.engine.read_balance(&summary.account_id, summary.generation))
        {
            self.persist_last_trusted_balance(&summary, bal.displayed_sats);
        }
        self.notify_snapshot_changed();
        Ok(updated)
    }

    /// Scan all issued rotating non-identity BSV receive addresses (`[2, "bsv receive address"]`,
    /// plus lookahead) for unspent funding UTXOs and persist each with explicit BRC-42
    /// `derivation_json` so it can be spent later. Auto-rotates when funds arrive on the
    /// current receive index.
    pub async fn scan_bsv_receive_addresses_async(&self) -> (usize, u64) {
        let Some(summary) = self.current_session_summary() else {
            return (0, 0);
        };
        let current_idx = crate::coin_wallet::current_bsv_receive_address(self)
            .ok()
            .map(|(_, idx)| idx);
        let Ok(issued) = crate::coin_wallet::list_issued_bsv_receive_addresses(
            self,
            crate::coin_wallet::BSV_RECEIVE_LOOKAHEAD,
        ) else {
            return (0, 0);
        };
        let mut total_imported = 0usize;
        let mut total_sats = 0u64;
        let mut current_received = false;
        for (idx, addr, _) in issued {
            let deriv = handcash_engine::background::bsv_receive_derivation_json(idx);
            if let Ok(ing) = self
                .engine
                .ingest_receive_address_utxos_with_derivation(
                    &summary.account_id,
                    summary.generation,
                    &addr,
                    Some(deriv),
                )
                .await
            {
                if ing.imported > 0 {
                    total_imported = total_imported.saturating_add(ing.imported);
                    total_sats = total_sats.saturating_add(ing.imported_sats);
                    if current_idx == Some(idx) {
                        current_received = true;
                    }
                }
            }
        }
        if current_received {
            let _ = crate::coin_wallet::rotate_bsv_receive_address(self);
        }
        (total_imported, total_sats)
    }

    /// Sync chain headers, broadcast outbox, SPV proofs, spent-UTXO status, and BRC-150
    /// provenance directly against local wallet storage (`handcash-storage`).
    /// Does NOT require the local BRC-100 / device bridge to be online.
    pub async fn sync_now_async(&self) -> Result<String, String> {
        let summary = self
            .current_session_summary()
            .ok_or_else(|| "Unlock your wallet first.".to_string())?;
        let _ = self.seed_engine_from_toolbox_if_empty(&summary).await;
        let same_vault_ingested =
            crate::messagebox::ingest_same_vault_pending_brc29_notices_with_options(self, true).await;
        let tip = self
            .engine
            .sync_headers(&summary.account_id, summary.generation)
            .await
            .map_err(|e| e.to_string())?;
        let lane2 = self
            .engine
            .run_proof_poll(&summary.account_id, summary.generation)
            .await
            .map_err(|e| e.to_string())?;
        let (rot_ingested, _) = self.scan_bsv_receive_addresses_async().await;
        let spent_reconciled = self
            .engine
            .probe_and_reconcile_spent_utxos(&summary.account_id, summary.generation, 32)
            .await
            .unwrap_or(0);
        let proven = self
            .engine
            .run_brc150_pass(&summary.account_id, summary.generation, 10)
            .await
            .map_err(|e| e.to_string())?;
        if let Ok(bal) = self
            .engine
            .read_balance(&summary.account_id, summary.generation)
            .await
        {
            self.persist_last_trusted_balance(&summary, bal.displayed_sats);
        }
        // Never let chainIngest mark an account Ready while history hydration is unresolved.
        if self
            .engine
            .has_wallet_state(&summary.account_id, summary.generation)
            .unwrap_or(false)
            && self
                .account_hydration_record(&summary.account_id)
                .is_some_and(|r| matches!(r.state, AccountHydrationState::CatchingUp))
        {
            self.mark_account_hydrated(&summary.account_id);
        }
        self.notify_snapshot_changed();
        let total_ingested = lane2
            .address_utxos_ingested
            .saturating_add(rot_ingested)
            .saturating_add(same_vault_ingested);
        Ok(format!(
            "Sync complete: tip={}, proofs_settled={}, ingested={total_ingested}, spent_reconciled={spent_reconciled}, brc150_proven={proven}",
            tip.map(|h| h.to_string())
                .unwrap_or_else(|| "offline".into()),
            lane2.proofs_settled,
        ))
    }

    pub fn sync_now(&self) -> Result<String, String> {
        self.engine.block_on(self.sync_now_async())
    }

    /// Active account root secret key (zeroized on drop), if unlocked.
    pub fn active_root_secret(&self) -> Option<handcash_primitives::keys::SecretKeyBytes> {
        let hex = self.active_account_root_key_hex()?;
        handcash_primitives::keys::SecretKeyBytes::from_hex(&hex).ok()
    }

    /// Derive the active account's native deposit address for any supported coin
    /// (rotating non-identity BSV `1…`, `ltc1q…` LTC, `bitcoincash:q…` BCH, `bc1q…` BTC, `D…` DOGE, `0x…` Arc USDC).
    pub fn derive_account_coin_address(&self, coin: MarketCoin) -> Result<String, String> {
        let summary = self
            .current_session_summary()
            .ok_or_else(|| "Unlock the wallet to derive coin addresses.".to_string())?;
        if coin == MarketCoin::Bsv {
            return crate::coin_wallet::current_bsv_receive_address(self)
                .map(|(addr, _)| addr)
                .or(Ok(summary.address));
        }
        let root = self
            .active_root_secret()
            .ok_or_else(|| "Account key is not available.".to_string())?;
        let testnet = summary.chain.eq_ignore_ascii_case("test");
        crate::multicoin::derive_native_coin_address(&root, coin, testnet)
    }

    fn swap_records_storage_key(&self) -> Option<String> {
        let summary = self.current_session_summary()?;
        Some(crate::account_metadata::account_scoped_key(
            crate::swap_service::SWAP_RECORDS_KEY_BASE,
            &summary.chain,
            summary.account_index,
            &summary.identity_key,
        ))
    }

    fn swap_records_legacy_storage_key(&self) -> Option<String> {
        let summary = self.current_session_summary()?;
        Some(format!(
            "{}:{}:{}:{}",
            crate::swap_service::SWAP_RECORDS_KEY_BASE,
            summary.chain,
            summary.account_index,
            summary.identity_key.trim().to_ascii_lowercase()
        ))
    }

    /// Load persisted swap records for the active account (newest first).
    pub fn list_swap_records(&self) -> Vec<crate::swap_service::SwapRecord> {
        let Some(key) = self.swap_records_storage_key() else {
            return Vec::new();
        };
        let Some(raw) = self
            .durable
            .get(&key)
            .or_else(|| self.swap_records_legacy_storage_key().and_then(|k| self.durable.get(&k)))
        else {
            return Vec::new();
        };
        let mut list: Vec<crate::swap_service::SwapRecord> =
            serde_json::from_str(&raw).unwrap_or_default();
        list.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        list
    }

    /// Persist or update a swap record for the active account atomically (`HC-S24-04`, `HC-S29-01`).
    pub fn save_swap_record(&self, record: crate::swap_service::SwapRecord) {
        let Some(key) = self.swap_records_storage_key() else {
            return;
        };
        let legacy = self.swap_records_legacy_storage_key();
        if self.durable.update_json::<Vec<crate::swap_service::SwapRecord>, _, _>(
            &key,
            || {
                legacy
                    .as_deref()
                    .and_then(|k| self.durable.get(k))
                    .and_then(|s| serde_json::from_str::<Vec<crate::swap_service::SwapRecord>>(&s).ok())
                    .unwrap_or_default()
            },
            |list| {
                list.sort_by(|a, b| b.created_at.cmp(&a.created_at));
                if let Some(pos) = list.iter().position(|r| r.id == record.id) {
                    list[pos] = record;
                } else {
                    list.insert(0, record);
                }
                list.truncate(50);
                Ok(())
            },
        ).is_ok() {
            self.schedule_account_metadata_sync();
        }
    }

    /// Validate a multi-coin send target and estimate its network fee in base units.
    pub fn preview_coin_send(
        &self,
        coin: MarketCoin,
        recipient: &str,
        units: u64,
    ) -> Result<(u64, u64), String> {
        if coin == MarketCoin::Bsv {
            return self.preview_send(recipient, units);
        }
        if units == 0 {
            return Err(format!("Amount must be greater than 0 {}.", coin.code()));
        }
        crate::multicoin::validate_coin_address(coin, recipient)?;
        let summary = self
            .current_session_summary()
            .ok_or_else(|| "Unlock the wallet before sending.".to_string())?;
        let held = self.read_held_coins(&summary).units(coin).unwrap_or(0);
        let fee = if matches!(
            coin,
            MarketCoin::Ltc | MarketCoin::Btc | MarketCoin::Bch | MarketCoin::Doge
        ) {
            let live_fee = crate::coin_tx::CoinChainClient::new().ok().map(|client| {
                let rate = self.engine.block_on(client.fee_rate(coin));
                // Estimate a 1-input, 2-output transaction (with change output).
                ((148 + 2 * 34 + 10) as f64 * rate).ceil() as u64
            });
            live_fee
                .filter(|&f| f > 0)
                .unwrap_or_else(|| crate::swap_service::direct_claim_cost(coin) as u64)
        } else {
            crate::swap_service::direct_claim_cost(coin) as u64
        };
        let total = units.saturating_add(fee);
        if total > held {
            return Err(format!("Not enough {} (need {} including fee).", coin.code(), crate::multicoin::format_coin_units(coin, total as u128)));
        }
        Ok((total, fee))
    }

    /// Execute a real multi-coin send (BSV, LTC, BCH, BTC, DOGE, or Arc USDC).
    pub fn execute_coin_send(
        &self,
        coin: MarketCoin,
        recipient: &str,
        units: u64,
    ) -> Result<String, String> {
        if coin == MarketCoin::Bsv {
            return self.engine.block_on(self.send_bsv_async(recipient, units, "Send BSV"));
        }
        let _ = self.preview_coin_send(coin, recipient, units)?;
        if coin == MarketCoin::ArcUsd {
            let res = self.engine.block_on(
                crate::arc_usd::send_arc_usd_async(self, recipient, units as u128, None, None),
            )?;
            return Ok(format!(
                "Sent {} USDC to {} · tx {}",
                crate::multicoin::format_coin_units(coin, units as u128),
                recipient.trim(),
                res.txid
            ));
        }
        let res = self.engine.block_on(
            crate::coin_wallet::send_coin_payment_async(
                self, coin, recipient, units, None, None, None, None,
            ),
        )?;
        Ok(format!(
            "Sent {} {} to {} · tx {}",
            crate::multicoin::format_coin_units(coin, units as u128),
            coin.code(),
            recipient.trim(),
            res.txid
        ))
    }

    /// Validate a P2PKH send target and estimate its BSV network fee using the
    /// same coin selection the build runs (#43).
    pub fn preview_send(&self, address: &str, satoshis: u64) -> Result<(u64, u64), String> {
        if satoshis == 0 {
            return Err("Amount must be greater than 0 satoshis.".into());
        }
        let script = address_to_locking_script(address.trim())
            .map_err(|_| "Invalid BSV P2PKH address.".to_string())?;
        let out = TxOutput {
            satoshis,
            locking_script: script.clone(),
        };
        if let Some(summary) = self.current_session_summary() {
            if let Ok(rows) = self.engine.block_on(
                self.engine.list_utxos_by_basket(
                    &summary.account_id,
                    summary.generation,
                    "default".to_string(),
                ),
            ) {
                let candidates: Vec<_> = rows.into_iter().map(|(u, _)| u).collect();
                if !candidates.is_empty() {
                    let spec = handcash_engine::send::SendOutputSpec {
                        satoshis,
                        locking_script: script,
                    };
                    if let Ok((total, fee)) = handcash_engine::send::preview_fee_for_outputs(
                        &candidates,
                        &[spec],
                        handcash_engine::send::DEFAULT_SAT_PER_KB,
                    ) {
                        return Ok((total, fee));
                    }
                }
            }
        }
        let fee = estimate_p2pkh_fee(1, &[out], handcash_engine::send::DEFAULT_SAT_PER_KB);
        Ok((satoshis + fee, fee))
    }

    /// Resolve a send recipient (P2PKH address, `peerpay:` URI, 66-hex identity key, or `$handle`)
    /// into its BSV output locking script, counterparty label, optional `NewOutputSpec` for
    /// self-sends, and optional BRC-29 remittance for peer sends (needed to notify the payee).
    pub fn resolve_send_recipient_detailed(
        &self,
        raw: &str,
        satoshis: u64,
        summary: &SessionSummary,
        deriver: &KeyDeriver,
    ) -> Result<
        (
            Vec<u8>,
            Option<String>,
            Option<handcash_storage::NewOutputSpec>,
            Option<PeerBrc29Remittance>,
        ),
        String,
    > {
        self.resolve_send_recipient_detailed_with_verified(raw, satoshis, summary, deriver, None)
    }

    /// Same as [`Self::resolve_send_recipient_detailed`], accepting an already-verified
    /// BRC-169 remote handle resolution result so async send paths never block inside tokio.
    pub fn resolve_send_recipient_detailed_with_verified(
        &self,
        raw: &str,
        satoshis: u64,
        summary: &SessionSummary,
        deriver: &KeyDeriver,
        verified_handle: Option<&crate::brc100_native::VerifiedCloudHandle>,
    ) -> Result<
        (
            Vec<u8>,
            Option<String>,
            Option<handcash_storage::NewOutputSpec>,
            Option<PeerBrc29Remittance>,
        ),
        String,
    > {
        let kind = crate::machines::classify_recipient(raw)
            .ok_or_else(|| "Enter a valid BSV address, peerpay: URI, $handle, or wallet key.".to_string())?;
        let own_ik_low = summary.identity_key.trim().to_ascii_lowercase();
        let own_root_script = address_to_locking_script(summary.address.trim()).ok();
        let derive_self_brc29 = || -> Result<(Vec<u8>, handcash_storage::NewOutputSpec), String> {
            let nonce = sha256(format!("handcash-selfpay:{own_ik_low}:{}", now_ms()).as_bytes());
            let prefix = base64::engine::general_purpose::STANDARD.encode(&nonce[..12]);
            let suffix = base64::engine::general_purpose::STANDARD.encode(&nonce[12..24]);
            let key_id = format!("{prefix} {suffix}");
            let pk = deriver
                .derive_public_key(
                    handcash_engine::send::BRC29_PROTOCOL,
                    &key_id,
                    handcash_primitives::keys::Counterparty::SelfParty,
                    true,
                )
                .map_err(|e| format!("Could not derive self recipient key: {e}"))?;
            let script = handcash_bitcoin::signer::p2pkh_locking_script_from_pubkey(&pk);
            let deriv_json = serde_json::json!({
                "protocol": "wallet payment",
                "derivationPrefix": prefix,
                "derivationSuffix": suffix,
                "senderIdentityKey": "self",
                "hygieneTier": "tier1_counterparty_hash_locked",
                "provenance": "identity_rooted",
                "privacyContext": "identity_self",
            })
            .to_string();
            let spec = handcash_storage::NewOutputSpec {
                vout: 0,
                satoshis,
                basket: "default".into(),
                is_change: true,
                derivation_json: Some(deriv_json),
                script_bytes: Some(script.clone()),
            };
            Ok((script, spec))
        };
        let derive_peer_brc29 = |peer_ik: &str, peer_mb: Option<String>| -> Result<(Vec<u8>, PeerBrc29Remittance), String> {
            let rand_key = handcash_primitives::keys::SecretKeyBytes::random();
            let prefix = base64::engine::general_purpose::STANDARD.encode(&rand_key.as_bytes()[..16]);
            let suffix = base64::engine::general_purpose::STANDARD.encode(&rand_key.as_bytes()[16..32]);
            let key_id = format!("{prefix} {suffix}");
            let peer_norm = peer_ik.trim().to_ascii_lowercase();
            let pk = deriver
                .derive_public_key(
                    handcash_engine::send::BRC29_PROTOCOL,
                    &key_id,
                    handcash_primitives::keys::Counterparty::PublicKeyHex(peer_norm.clone()),
                    false,
                )
                .map_err(|e| format!("Could not derive recipient key: {e}"))?;
            let script = handcash_bitcoin::signer::p2pkh_locking_script_from_pubkey(&pk);
            let remit = PeerBrc29Remittance {
                recipient_identity_key: peer_norm,
                derivation_prefix: prefix,
                derivation_suffix: suffix,
                messagebox: peer_mb,
            };
            Ok((script, remit))
        };
        match kind {
            crate::machines::RecipientKind::P2pkhAddress(addr) => {
                let script = bsv_address_to_locking_script_for_chain(&addr, &summary.chain)?;
                let self_spec = if own_root_script.as_deref() == Some(script.as_slice()) {
                    Some(handcash_storage::NewOutputSpec {
                        vout: 0,
                        satoshis,
                        basket: "default".into(),
                        is_change: true,
                        derivation_json: None,
                        script_bytes: Some(script.clone()),
                    })
                } else {
                    crate::coin_wallet::list_issued_bsv_receive_addresses(
                        self,
                        crate::coin_wallet::BSV_RECEIVE_LOOKAHEAD,
                    )
                    .ok()
                    .and_then(|list| {
                        list.into_iter()
                            .find(|(_, rot_addr, _)| rot_addr == &addr)
                            .map(|(idx, _, _)| handcash_storage::NewOutputSpec {
                                vout: 0,
                                satoshis,
                                basket: "default".into(),
                                is_change: true,
                                derivation_json: Some(
                                    handcash_engine::background::bsv_receive_derivation_json(idx),
                                ),
                                script_bytes: Some(script.clone()),
                            })
                    })
                };
                Ok((script, Some(addr), self_spec, None))
            }
            crate::machines::RecipientKind::PeerPay { identity_key }
            | crate::machines::RecipientKind::IdentityKey(identity_key) => {
                if identity_key.trim().eq_ignore_ascii_case(&own_ik_low) {
                    let (script, spec) = derive_self_brc29()?;
                    Ok((script, Some(identity_key), Some(spec), None))
                } else {
                    let peer_mb = self
                        .list_friends()
                        .into_iter()
                        .find(|f| f.identity_key.trim().eq_ignore_ascii_case(&identity_key))
                        .and_then(|f| f.messagebox);
                    let (script, remit) = derive_peer_brc29(&identity_key, peer_mb)?;
                    Ok((script, Some(identity_key), None, Some(remit)))
                }
            }
            crate::machines::RecipientKind::Handle(handle) => {
                let needle = handle.trim_start_matches(['$', '@']).to_ascii_lowercase();
                if let Some(verified) = verified_handle {
                    let display = if verified.domain == crate::brc100_native::HOME_HANDLE_DOMAIN {
                        format!("${}", verified.handle)
                    } else {
                        format!("@{}@{}", verified.handle, verified.domain)
                    };
                    if verified.identity_key.trim().eq_ignore_ascii_case(&own_ik_low) {
                        let (script, spec) = derive_self_brc29()?;
                        return Ok((script, Some(display), Some(spec), None));
                    }
                    let (script, remit) =
                        derive_peer_brc29(&verified.identity_key, verified.messagebox.clone())?;
                    return Ok((script, Some(display), None, Some(remit)));
                }
                if needle.contains('@') {
                    return Err(format!(
                        "Could not verify handle @{needle} via BRC-169."
                    ));
                }
                let own_handle = handcash_primitives::vault::sanitize_vault_handle(&summary.handle)
                    .trim_start_matches(['$', '@'])
                    .to_ascii_lowercase();
                if !own_handle.is_empty() && needle == own_handle {
                    let (script, spec) = derive_self_brc29()?;
                    return Ok((script, Some(format!("${needle}")), Some(spec), None));
                }
                let Some(friend) = self.lookup_local_handle_friend(&needle, None) else {
                    return Err(format!(
                        "Handle ${needle} is not in your contacts yet — add them or send to a BSV address or peerpay: URI."
                    ));
                };
                if friend.identity_key.trim().eq_ignore_ascii_case(&own_ik_low) {
                    let (script, spec) = derive_self_brc29()?;
                    Ok((script, Some(format!("${needle}")), Some(spec), None))
                } else {
                    let (script, remit) = derive_peer_brc29(&friend.identity_key, friend.messagebox)?;
                    Ok((script, Some(format!("${needle}")), None, Some(remit)))
                }
            }
        }
    }

    /// Resolve a send recipient (P2PKH address, `peerpay:` URI, 66-hex identity key, or `$handle`)
    /// into its BSV output locking script, counterparty label, and an optional `NewOutputSpec`
    /// when the recipient is the active account itself (so self-sends are ingested immediately).
    pub fn resolve_send_recipient_with_self_output(
        &self,
        raw: &str,
        satoshis: u64,
        summary: &SessionSummary,
        deriver: &KeyDeriver,
    ) -> Result<(Vec<u8>, Option<String>, Option<handcash_storage::NewOutputSpec>), String> {
        let (script, cp, self_spec, _) =
            self.resolve_send_recipient_detailed(raw, satoshis, summary, deriver)?;
        Ok((script, cp, self_spec))
    }

    /// Resolve a send recipient (P2PKH address, `peerpay:` URI, 66-hex identity key, or `$handle`)
    /// into its BSV output locking script and normalized counterparty label.
    pub fn resolve_send_recipient(
        &self,
        raw: &str,
        deriver: &KeyDeriver,
    ) -> Result<(Vec<u8>, Option<String>), String> {
        let kind = crate::machines::classify_recipient(raw)
            .ok_or_else(|| "Enter a valid BSV address, peerpay: URI, $handle, or wallet key.".to_string())?;
        let derive_peer_script = |peer_ik: &str| -> Result<Vec<u8>, String> {
            let nonce = sha256(format!("handcash-peerpay:{peer_ik}:{}", now_ms()).as_bytes());
            let prefix = base64::engine::general_purpose::STANDARD.encode(&nonce[..12]);
            let suffix = base64::engine::general_purpose::STANDARD.encode(&nonce[12..24]);
            let key_id = format!("{prefix} {suffix}");
            let pk = deriver
                .derive_public_key(
                    handcash_engine::send::BRC29_PROTOCOL,
                    &key_id,
                    handcash_primitives::keys::Counterparty::PublicKeyHex(peer_ik.to_string()),
                    false,
                )
                .map_err(|e| format!("Could not derive recipient key: {e}"))?;
            Ok(handcash_bitcoin::signer::p2pkh_locking_script_from_pubkey(&pk))
        };
        match kind {
            crate::machines::RecipientKind::P2pkhAddress(addr) => {
                let chain = self
                    .current_session_summary()
                    .map(|s| s.chain)
                    .unwrap_or_else(|| "main".to_string());
                let script = bsv_address_to_locking_script_for_chain(&addr, &chain)?;
                Ok((script, Some(addr)))
            }
            crate::machines::RecipientKind::PeerPay { identity_key }
            | crate::machines::RecipientKind::IdentityKey(identity_key) => {
                let script = derive_peer_script(&identity_key)?;
                Ok((script, Some(identity_key)))
            }
            crate::machines::RecipientKind::Handle(handle) => {
                let needle = handle.trim_start_matches(['$', '@']).to_ascii_lowercase();
                if needle.contains('@') {
                    return Err(format!(
                        "Could not verify handle @{needle} via BRC-169."
                    ));
                }
                let Some(friend) = self.lookup_local_handle_friend(&needle, None) else {
                    return Err(format!(
                        "Handle ${needle} is not in your contacts yet — add them or send to a BSV address or peerpay: URI."
                    ));
                };
                let script = derive_peer_script(&friend.identity_key)?;
                Ok((script, Some(format!("${needle}"))))
            }
        }
    }

    fn list_friends_for_account(&self, viewed_index: Option<u32>) -> Vec<FriendRecord> {
        let (scoped, legacy) = if let Some(idx) = viewed_index {
            self.view_account_summary(idx)
                .map(|s| (
                    crate::account_metadata::account_scoped_key(
                        FRIENDS_STORAGE_KEY,
                        &s.chain,
                        s.account_index,
                        &s.identity_key,
                    ),
                    Some(format!("{FRIENDS_STORAGE_KEY}:{}:{}", s.chain, s.identity_key)),
                ))
                .unwrap_or_else(|| (self.friends_storage_key(), self.friends_legacy_storage_key()))
        } else {
            (self.friends_storage_key(), self.friends_legacy_storage_key())
        };
        let raw = self
            .durable
            .get(&scoped)
            .or_else(|| legacy.as_deref().and_then(|k| self.durable.get(k)))
            .or_else(|| self.durable.get(FRIENDS_STORAGE_KEY));
        let mut list: Vec<FriendRecord> = raw
            .and_then(|s| serde_json::from_str::<Vec<FriendRecord>>(&s).ok())
            .unwrap_or_default();
        list.sort_by_key(|a| a.label.to_ascii_lowercase());
        list
    }

    fn validate_send_recipient(&self, raw: &str, viewed_index: Option<u32>) -> Result<(), String> {
        let kind = crate::machines::classify_recipient(raw).ok_or_else(|| {
            "Enter a valid BSV address, peerpay: URI, $handle, or wallet key.".to_string()
        })?;
        match kind {
            crate::machines::RecipientKind::P2pkhAddress(addr) => {
                let chain = if let Some(idx) = viewed_index {
                    self.view_account_summary(idx).map(|s| s.chain)
                } else {
                    self.current_session_summary().map(|s| s.chain)
                }
                .unwrap_or_else(|| "main".to_string());
                validate_bsv_p2pkh_for_chain(&addr, &chain)?;
                Ok(())
            }
            crate::machines::RecipientKind::PeerPay { identity_key }
            | crate::machines::RecipientKind::IdentityKey(identity_key) => {
                handcash_primitives::keys::parse_public_key_hex(&identity_key)
                    .map_err(|e| format!("Could not derive recipient key: {e}"))?;
                Ok(())
            }
            crate::machines::RecipientKind::Handle(handle) => {
                let needle = handle.trim_start_matches(['$', '@']).to_ascii_lowercase();
                if needle.contains('@') {
                    return Err(format!(
                        "Could not verify handle @{needle} via BRC-169."
                    ));
                }
                let own_handle = if let Some(idx) = viewed_index {
                    self.view_account_summary(idx).map(|s| s.handle)
                } else {
                    self.current_session_summary().map(|s| s.handle)
                };
                if own_handle
                    .as_deref()
                    .map(|h| h.trim().trim_start_matches(['$', '@']).to_ascii_lowercase())
                    .is_some_and(|h| !h.is_empty() && h == needle)
                {
                    return Ok(());
                }
                let Some(friend) = self.lookup_local_handle_friend(&needle, viewed_index) else {
                    return Err(format!(
                        "Handle ${needle} is not in your contacts yet — add them or send to a BSV address or peerpay: URI."
                    ));
                };
                handcash_primitives::keys::parse_public_key_hex(&friend.identity_key)
                    .map_err(|e| format!("Could not derive recipient key: {e}"))?;
                Ok(())
            }
        }
    }

    fn lookup_local_handle_friend(
        &self,
        needle: &str,
        viewed_index: Option<u32>,
    ) -> Option<FriendRecord> {
        let clean = needle
            .trim()
            .trim_start_matches("@$")
            .trim_start_matches('$')
            .trim_start_matches('@')
            .to_ascii_lowercase();
        if clean.is_empty() || clean.contains('@') {
            return None;
        }
        let friends = self.list_friends_for_account(viewed_index);
        friends
            .iter()
            .find(|f| {
                f.handle
                    .as_deref()
                    .map(|h| {
                        h.trim()
                            .trim_start_matches("@$")
                            .trim_start_matches('$')
                            .trim_start_matches('@')
                            .to_ascii_lowercase()
                    })
                    .is_some_and(|h| h == clean)
            })
            .or_else(|| {
                friends.iter().find(|f| {
                    f.label
                        .trim()
                        .trim_start_matches("@$")
                        .trim_start_matches('$')
                        .trim_start_matches('@')
                        .to_ascii_lowercase()
                        == clean
                })
            })
            .cloned()
    }

    /// Validate a handle recipient locally (own handle or saved contact), or resolve and
    /// cryptographically verify it via BRC-169 on a blocking worker thread when online.
    async fn resolve_handle_for_send_async(
        &self,
        handle: &str,
        viewed_index: Option<u32>,
    ) -> Result<Option<crate::brc100_native::VerifiedCloudHandle>, String> {
        let needle = handle.trim().trim_start_matches(['$', '@']).to_ascii_lowercase();
        if !needle.contains('@') {
            let own_handle = if let Some(idx) = viewed_index {
                self.view_account_summary(idx).map(|s| s.handle)
            } else {
                self.current_session_summary().map(|s| s.handle)
            };
            if own_handle
                .as_deref()
                .map(|h| h.trim().trim_start_matches(['$', '@']).to_ascii_lowercase())
                .is_some_and(|h| !h.is_empty() && h == needle)
            {
                return Ok(None);
            }
            if let Some(friend) = self.lookup_local_handle_friend(&needle, viewed_index) {
                handcash_primitives::keys::parse_public_key_hex(&friend.identity_key)
                    .map_err(|e| format!("Could not derive recipient key: {e}"))?;
                return Ok(None);
            }
        }
        if self.is_network_disabled() {
            return Err(format!(
                "Handle ${needle} is not in your contacts yet — add them or send to a BSV address or peerpay: URI."
            ));
        }
        let base = crate::brc100_native::resolve_handles_base_url(self);
        let raw_query = if needle.contains('@') {
            format!("@{needle}")
        } else {
            format!("${needle}")
        };
        let verified = tokio::task::spawn_blocking(move || {
            crate::brc100_native::resolve_and_verify_cloud_handle_with_base(
                &raw_query,
                &base,
                crate::brc100_native::HOME_HANDLE_CERTIFIER_PUB,
            )
        })
        .await
        .map_err(|e| format!("Handle resolution task failed: {e}"))??;
        handcash_primitives::keys::parse_public_key_hex(&verified.identity_key)
            .map_err(|e| format!("Could not derive recipient key: {e}"))?;
        Ok(Some(verified))
    }

    /// Execute a native BSV send through `WalletEngine::send_bsv` and `Broadcaster::post_beef`.
    /// Take ownership of an elsewhere-held viewed account on spend (`takeViewedAccountForSpend`):
    /// moves the holder record here, switches the active signing session, and merges arrived
    /// cloud history fail-closed before any spend proceeds.
    pub async fn take_viewed_account_for_spend(&self, target_index: u32) -> Result<SessionSummary, String> {
        crate::native_services::move_account_here(self, target_index).await?;
        let summary = self.switch_vault_account(target_index)?;
        crate::native_services::merge_arrived_for_spend(self).await?;
        self.set_persisted_viewed_account_index(None);
        Ok(summary)
    }

    pub async fn send_bsv_async(
        &self,
        recipient: &str,
        satoshis: u64,
        memo: &str,
    ) -> Result<String, String> {
        if satoshis == 0 {
            return Err("Amount must be greater than 0 satoshis.".into());
        }
        {
            let guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
            if guard.is_none() {
                return Err("Unlock your wallet first.".into());
            }
        }
        let viewed_idx = self.persisted_viewed_account_index();
        let remote_handle = match crate::machines::classify_recipient(recipient) {
            Some(crate::machines::RecipientKind::Handle(h)) => {
                self.resolve_handle_for_send_async(&h, viewed_idx).await?
            }
            _ => {
                self.validate_send_recipient(recipient, viewed_idx)?;
                None
            }
        };
        if let Some(viewed_idx) = viewed_idx {
            self.take_viewed_account_for_spend(viewed_idx).await?;
        }
        let (summary, account_id, generation, deriver) = {
            let guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
            let active = guard.as_ref().ok_or_else(|| "Unlock your wallet first.".to_string())?;
            (
                active.summary.clone(),
                active.summary.account_id.clone(),
                active.summary.generation,
                active.deriver.clone(),
            )
        };
        let _ = self.seed_engine_from_toolbox_if_empty(&summary).await;
        let own_dev_wallet = crate::dev_keys::find_own_dev_wallet_by_recipient(self, recipient);
        let (locking_script, counterparty, self_output_spec, peer_brc29) = self
            .resolve_send_recipient_detailed_with_verified(
                recipient,
                satoshis,
                &summary,
                &deriver,
                remote_handle.as_ref(),
            )?;
        let is_self_send = self_output_spec.is_some();
        let recipient_script_for_notice = locking_script.clone();
        crate::native_services::ensure_holding_fresh(self).await?;
        let description = if memo.trim().is_empty() {
            if is_self_send {
                format!("Send {} sats to self", satoshis)
            } else if let Some(ref dev) = own_dev_wallet {
                format!("Send {} sats to {}", satoshis, dev.label)
            } else {
                format!("Send {} sats", satoshis)
            }
        } else {
            memo.trim().to_string()
        };
        let res = self
            .engine
            .send_bsv(
                handcash_engine::SendBsvRequest {
                    account_id,
                    generation,
                    outputs: vec![handcash_engine::SendOutputSpec {
                        locking_script,
                        satoshis,
                    }],
                    description: description.clone(),
                    counterparty: counterparty.clone(),
                    app_origin: None,
                    sat_per_kb: handcash_engine::send::DEFAULT_SAT_PER_KB,
                    broadcast: true,
                    extra_inputs: Vec::new(),
                    extra_new_outputs: self_output_spec.into_iter().collect(),
                    tx_type: None,
                    mark_items_dirty: false,
                },
                &deriver,
            )
            .await
            .map_err(|e| e.to_string())?;
        if let Ok(bal) = self
            .engine
            .read_balance(&summary.account_id, summary.generation)
            .await
        {
            self.persist_last_trusted_balance(&summary, bal.displayed_sats);
        }
        self.mark_history_backup_dirty();
        let rejected = matches!(&res.broadcast_verdict, Some(handcash_net::BroadcastVerdict::ProvenRejected { .. }));
        let send_ts = now_ms();
        if let (Some(remit), false) = (peer_brc29, rejected) {
            let output_index = handcash_bitcoin::beef::Beef::from_bytes(&res.atomic_beef)
                .ok()
                .and_then(|beef| {
                    beef.find_tx(&res.txid).and_then(|tx| {
                        tx.outputs
                            .iter()
                            .position(|o| {
                                o.locking_script == recipient_script_for_notice
                                    && o.satoshis == satoshis
                            })
                            .map(|idx| idx as u32)
                    })
                })
                .unwrap_or(0);
            if let Some(dev) = own_dev_wallet.as_ref().filter(|d| d.has_wallet) {
                if let Err(err) = crate::dev_keys::record_and_internalize_dev_wallet_fund_async(
                    self,
                    dev.n,
                    &res.txid,
                    &res.atomic_beef,
                    output_index,
                    satoshis,
                    &remit.derivation_prefix,
                    &remit.derivation_suffix,
                    &summary.identity_key,
                )
                .await
                {
                    self.host_log.append(
                        "warn",
                        "dev-wallet",
                        &format!(
                            "failed to record/internalize dev wallet {} fund {}: {err}",
                            dev.n,
                            &res.txid[..res.txid.len().min(12)]
                        ),
                    );
                }
            } else {
                let notice = crate::messagebox::StoredPeerBrc29Notice {
                    txid: res.txid.clone(),
                    output_index,
                    satoshis,
                    recipient_identity_key: remit.recipient_identity_key,
                    derivation_prefix: remit.derivation_prefix,
                    derivation_suffix: remit.derivation_suffix,
                    messagebox: remit.messagebox,
                    memo: memo.trim().to_string(),
                    status: "pending".into(),
                    created_at_ms: send_ts,
                    delivered_at_ms: None,
                };
                crate::messagebox::save_brc29_payment_notice(
                    self,
                    &summary.chain,
                    &summary.identity_key,
                    notice.clone(),
                );
                // Journal owed BRC-29 payment notice for displaced-holder handover (`HC-S19-04`).
                let atomic_beef_b64 = base64::engine::general_purpose::STANDARD.encode(&res.atomic_beef);
                crate::native_services::journal_owed_notice_typed(
                    self,
                    &summary.chain,
                    &summary.identity_key,
                    &notice.txid,
                    notice.output_index,
                    notice.satoshis,
                    &notice.recipient_identity_key,
                    &notice.derivation_prefix,
                    &notice.derivation_suffix,
                    Some(&atomic_beef_b64),
                    Some("bsv"),
                );
                if crate::messagebox::deliver_brc29_payment_notice(
                    self,
                    deriver.root_key(),
                    &summary.chain,
                    &summary.identity_key,
                    &notice,
                    Some(&res.atomic_beef),
                )
                .await
                {
                    crate::native_services::settle_journal_notice(
                        self,
                        &summary.chain,
                        &summary.identity_key,
                        &notice.txid,
                        notice.output_index,
                    );
                }
            }
        }
        let mut activity_entry = serde_json::json!({
            "id": format!("send:{}", res.txid),
            "kind": "spent",
            "method": "send",
            "txid": res.txid,
            "sats": satoshis as i64,
            "status": if rejected { "failed" } else { "complete" },
            "description": description,
            "counterparty": counterparty,
            "at": send_ts,
        });
        if let (Some(obj), Some(ref dev)) = (activity_entry.as_object_mut(), &own_dev_wallet) {
            if dev.n > 0 {
                obj.insert("devWalletN".into(), serde_json::json!(dev.n));
            }
            obj.insert("devWalletLabel".into(), serde_json::json!(dev.label));
            obj.insert("devWalletPubkey".into(), serde_json::json!(dev.public_key));
        }
        self.record_app_activity(&summary, activity_entry);
        if is_self_send && !rejected {
            let recv_desc = if memo.trim().is_empty() {
                format!("Received {} sats", satoshis)
            } else {
                memo.trim().to_string()
            };
            self.record_app_activity(
                &summary,
                serde_json::json!({
                    "id": format!("recv:{}", res.txid),
                    "kind": "earned",
                    "method": "receive",
                    "txid": res.txid,
                    "sats": satoshis as i64,
                    "status": "complete",
                    "description": recv_desc,
                    "counterparty": counterparty,
                    "at": send_ts.saturating_add(1),
                }),
            );
        }
        match res.broadcast_verdict {
            Some(handcash_net::BroadcastVerdict::ProvenRejected { reason, .. }) => {
                Err(format!("Broadcast rejected by miner: {reason}"))
            }
            _ => Ok(res.txid),
        }
    }

    /// Transfer one or more held 1Sat collectables through `WalletEngine::transfer_collectables_with_outputs`
    /// (backed by `WalletEngine::send_bsv`), handling external addresses, self-sends (`1sat` basket
    /// persistence), and peer BRC-29 sends (per-output derived keys + BRC-33 `inbox` item notice).
    pub async fn transfer_collectables_async(
        &self,
        outpoints: &[String],
        recipient: &str,
        memo: &str,
    ) -> Result<String, String> {
        let normalized = handcash_engine::collectable_send_run::normalize_outpoints(outpoints);
        if normalized.is_empty() {
            return Err("Select at least one collectable first.".into());
        }
        {
            let guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
            if guard.is_none() {
                return Err("Unlock your wallet first.".into());
            }
        }
        let viewed_idx = self.persisted_viewed_account_index();
        let remote_handle = match crate::machines::classify_recipient(recipient) {
            Some(crate::machines::RecipientKind::Handle(h)) => {
                self.resolve_handle_for_send_async(&h, viewed_idx).await?
            }
            _ => {
                self.validate_send_recipient(recipient, viewed_idx)?;
                None
            }
        };
        if let Some(viewed_idx) = viewed_idx {
            self.take_viewed_account_for_spend(viewed_idx).await?;
        }
        let (summary, account_id, generation, deriver) = {
            let guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
            let active = guard
                .as_ref()
                .ok_or_else(|| "Unlock your wallet first.".to_string())?;
            (
                active.summary.clone(),
                active.summary.account_id.clone(),
                active.summary.generation,
                active.deriver.clone(),
            )
        };
        let _ = self.seed_engine_from_toolbox_if_empty(&summary).await;
        let snap_before = self.read_snapshot();
        let source_cards: Vec<Option<handcash_storage::ItemCardRow>> = normalized
            .iter()
            .map(|op| snap_before.items.iter().find(|i| &i.outpoint == op).cloned())
            .collect();
        let source_collection_ids: Vec<Option<String>> = normalized
            .iter()
            .map(|op| {
                snap_before
                    .item_meta
                    .get(op)
                    .and_then(|m| m.collection_id.clone())
            })
            .collect();

        let kind = crate::machines::classify_recipient(recipient).ok_or_else(|| {
            "Enter a valid BSV address, peerpay: URI, $handle, or wallet key.".to_string()
        })?;
        let own_ik_low = summary.identity_key.trim().to_ascii_lowercase();
        let own_root_script = address_to_locking_script(summary.address.trim()).ok();

        let mut per_item_scripts: Vec<Vec<u8>> = Vec::with_capacity(normalized.len());
        let mut self_new_outputs: Vec<handcash_storage::NewOutputSpec> = Vec::new();
        let mut peer_notice_target: Option<(String, Option<String>)> = None;
        let mut peer_notice_outputs: Vec<crate::messagebox::StoredPeerItemOutput> = Vec::new();
        let counterparty: Option<String>;

        enum ResolvedItemTarget {
            ExternalScript(Vec<u8>, String),
            SelfBrc29(String),
            PeerBrc29 {
                peer_ik: String,
                messagebox: Option<String>,
                counterparty: String,
            },
        }
        let resolved_target = match kind {
            crate::machines::RecipientKind::P2pkhAddress(addr) => {
                let script = bsv_address_to_locking_script_for_chain(&addr, &summary.chain)?;
                if own_root_script.as_deref() == Some(script.as_slice()) {
                    ResolvedItemTarget::SelfBrc29(addr)
                } else {
                    ResolvedItemTarget::ExternalScript(script, addr)
                }
            }
            crate::machines::RecipientKind::PeerPay { identity_key }
            | crate::machines::RecipientKind::IdentityKey(identity_key) => {
                let norm_ik = identity_key.trim().to_ascii_lowercase();
                if norm_ik == own_ik_low {
                    ResolvedItemTarget::SelfBrc29(identity_key)
                } else {
                    let peer_mb = self
                        .list_friends()
                        .into_iter()
                        .find(|f| f.identity_key.trim().eq_ignore_ascii_case(&norm_ik))
                        .and_then(|f| f.messagebox);
                    ResolvedItemTarget::PeerBrc29 {
                        peer_ik: norm_ik,
                        messagebox: peer_mb,
                        counterparty: identity_key,
                    }
                }
            }
            crate::machines::RecipientKind::Handle(handle) => {
                let needle = handle.trim_start_matches(['$', '@']).to_ascii_lowercase();
                if let Some(verified) = remote_handle {
                    let display = if verified.domain == crate::brc100_native::HOME_HANDLE_DOMAIN {
                        format!("${}", verified.handle)
                    } else {
                        format!("@{}@{}", verified.handle, verified.domain)
                    };
                    let norm_ik = verified.identity_key.trim().to_ascii_lowercase();
                    if norm_ik == own_ik_low {
                        ResolvedItemTarget::SelfBrc29(display)
                    } else {
                        ResolvedItemTarget::PeerBrc29 {
                            peer_ik: norm_ik,
                            messagebox: verified.messagebox,
                            counterparty: display,
                        }
                    }
                } else if needle.contains('@') {
                    return Err(format!(
                        "Could not verify handle @{needle} via BRC-169."
                    ));
                } else {
                    let own_handle = summary
                        .handle
                        .trim()
                        .trim_start_matches(['$', '@'])
                        .to_ascii_lowercase();
                    if !own_handle.is_empty() && needle == own_handle {
                        ResolvedItemTarget::SelfBrc29(format!("${needle}"))
                    } else {
                        let Some(friend) = self.lookup_local_handle_friend(&needle, None) else {
                            return Err(format!(
                                "Handle ${needle} is not in your contacts yet — add them or send to a BSV address or peerpay: URI."
                            ));
                        };
                        let norm_ik = friend.identity_key.trim().to_ascii_lowercase();
                        if norm_ik == own_ik_low {
                            ResolvedItemTarget::SelfBrc29(format!("${needle}"))
                        } else {
                            ResolvedItemTarget::PeerBrc29 {
                                peer_ik: norm_ik,
                                messagebox: friend.messagebox,
                                counterparty: format!("${needle}"),
                            }
                        }
                    }
                }
            }
        };

        let mut fallback_script = Vec::new();
        let mut is_self_transfer = false;
        match resolved_target {
            ResolvedItemTarget::ExternalScript(script, cp) => {
                fallback_script = script;
                counterparty = Some(cp);
            }
            ResolvedItemTarget::SelfBrc29(cp) => {
                is_self_transfer = true;
                counterparty = Some(cp);
                let rand_prefix = handcash_primitives::keys::SecretKeyBytes::random();
                let prefix = base64::engine::general_purpose::STANDARD
                    .encode(&rand_prefix.as_bytes()[..16]);
                for (idx, op) in normalized.iter().enumerate() {
                    let rand_suffix = handcash_primitives::keys::SecretKeyBytes::random();
                    let suffix = base64::engine::general_purpose::STANDARD
                        .encode(&rand_suffix.as_bytes()[..16]);
                    let key_id = format!("{prefix} {suffix}");
                    let pk = deriver
                        .derive_public_key(
                            handcash_engine::send::BRC29_PROTOCOL,
                            &key_id,
                            handcash_primitives::keys::Counterparty::SelfParty,
                            true,
                        )
                        .map_err(|e| format!("Could not derive self recipient key: {e}"))?;
                    let script = handcash_bitcoin::signer::p2pkh_locking_script_from_pubkey(&pk);
                    let card = source_cards[idx].as_ref();
                    let origin = card
                        .map(|c| c.origin_outpoint.clone())
                        .unwrap_or_else(|| op.clone());
                    let name = card
                        .map(|c| c.name.clone())
                        .unwrap_or_else(|| "Collectable".into());
                    let provenance = self.build_brc150_provenance_for_spent_tip(&account_id, generation, op, Some(&origin));
                    let mut deriv_obj = serde_json::json!({
                        "type": "brc29",
                        "protocol": "wallet payment",
                        "derivationPrefix": prefix,
                        "derivationSuffix": suffix,
                        "senderIdentityKey": "self",
                        "origin": origin,
                        "name": name,
                    });
                    if let Some(prov) = provenance {
                        deriv_obj["provenance"] = prov;
                    }
                    let deriv_json = deriv_obj.to_string();
                    per_item_scripts.push(script.clone());
                    self_new_outputs.push(handcash_storage::NewOutputSpec {
                        vout: idx as u32,
                        satoshis: 1,
                        basket: "1sat".into(),
                        is_change: false,
                        derivation_json: Some(deriv_json),
                        script_bytes: Some(script),
                    });
                }
            }
            ResolvedItemTarget::PeerBrc29 {
                peer_ik,
                messagebox,
                counterparty: cp,
            } => {
                counterparty = Some(cp);
                peer_notice_target = Some((peer_ik.clone(), messagebox));
                let rand_prefix = handcash_primitives::keys::SecretKeyBytes::random();
                let prefix = base64::engine::general_purpose::STANDARD
                    .encode(&rand_prefix.as_bytes()[..16]);
                for (idx, op) in normalized.iter().enumerate() {
                    let rand_suffix = handcash_primitives::keys::SecretKeyBytes::random();
                    let suffix = base64::engine::general_purpose::STANDARD
                        .encode(&rand_suffix.as_bytes()[..16]);
                    let key_id = format!("{prefix} {suffix}");
                    let pk = deriver
                        .derive_public_key(
                            handcash_engine::send::BRC29_PROTOCOL,
                            &key_id,
                            handcash_primitives::keys::Counterparty::PublicKeyHex(peer_ik.clone()),
                            false,
                        )
                        .map_err(|e| format!("Could not derive recipient key: {e}"))?;
                    let script = handcash_bitcoin::signer::p2pkh_locking_script_from_pubkey(&pk);
                    per_item_scripts.push(script);
                    let card = source_cards[idx].as_ref();
                    let origin = card
                        .map(|c| c.origin_outpoint.clone())
                        .unwrap_or_else(|| op.clone());
                    let name = card
                        .map(|c| c.name.clone())
                        .unwrap_or_else(|| "Collectable".into());
                    let provenance = self.build_brc150_provenance_for_spent_tip(&account_id, generation, op, Some(&origin));
                    peer_notice_outputs.push(crate::messagebox::StoredPeerItemOutput {
                        vout: idx as u32,
                        name,
                        origin,
                        derivation_prefix: prefix.clone(),
                        derivation_suffix: suffix,
                        collection_id: source_collection_ids[idx].clone(),
                        provenance,
                    });
                }
            }
        }

        crate::native_services::ensure_holding_fresh(self).await?;
        let description = if memo.trim().is_empty() {
            if normalized.len() == 1 {
                source_cards[0]
                    .as_ref()
                    .map(|c| format!("Send {}", c.name))
                    .unwrap_or_else(|| "Transfer 1 collectable".into())
            } else {
                format!("Transfer {} collectables", normalized.len())
            }
        } else {
            memo.trim().to_string()
        };
        let res = self
            .engine
            .transfer_collectables_with_outputs(
                handcash_engine::TransferCollectablesRequest {
                    account_id: account_id.clone(),
                    generation,
                    outpoints: normalized.clone(),
                    recipient_locking_script: fallback_script,
                    description,
                    counterparty,
                    app_origin: None,
                    sat_per_kb: handcash_engine::send::DEFAULT_SAT_PER_KB,
                    broadcast: true,
                },
                per_item_scripts,
                self_new_outputs,
                &deriver,
            )
            .await
            .map_err(|e| e.to_string())?;
        let rejected = matches!(
            &res.broadcast_verdict,
            Some(handcash_net::BroadcastVerdict::ProvenRejected { .. })
        );
        if is_self_transfer && !rejected {
            let now = now_ms();
            for (idx, card_opt) in source_cards.into_iter().enumerate() {
                let new_outpoint = format!("{}.{idx}", res.txid);
                let new_card = match card_opt {
                    Some(mut c) => {
                        c.outpoint = new_outpoint;
                        c.sort_key = now;
                        c
                    }
                    None => handcash_storage::ItemCardRow {
                        outpoint: new_outpoint.clone(),
                        origin_outpoint: normalized[idx].clone(),
                        basket: "1sat".into(),
                        authenticity_status: "unproven".into(),
                        authenticity_reason: None,
                        verified_at_ms: None,
                        issuer_key: None,
                        name: "Collectable".into(),
                        mime: String::new(),
                        art_blob_hash: None,
                        sort_key: now,
                    },
                };
                let _ = self
                    .engine
                    .upsert_item_with_art(&account_id, generation, new_card, None)
                    .await;
            }
        }
        if let (Some((peer_ik, peer_mb)), false) = (peer_notice_target, rejected) {
            let notice = crate::messagebox::StoredPeerItemNotice {
                txid: res.txid.clone(),
                recipient_identity_key: peer_ik,
                messagebox: peer_mb,
                items: peer_notice_outputs,
                status: "pending".into(),
                created_at_ms: now_ms(),
                delivered_at_ms: None,
            };
            crate::messagebox::save_brc29_item_notice(
                self,
                &summary.chain,
                &summary.identity_key,
                notice.clone(),
            );
            // Journal owed BRC-29 item transfer notices for displaced-holder handover (`HC-S19-04`).
            let atomic_beef_b64 = base64::engine::general_purpose::STANDARD.encode(&res.atomic_beef);
            for item_out in &notice.items {
                crate::native_services::journal_owed_notice_typed(
                    self,
                    &summary.chain,
                    &summary.identity_key,
                    &notice.txid,
                    item_out.vout,
                    1,
                    &notice.recipient_identity_key,
                    &item_out.derivation_prefix,
                    &item_out.derivation_suffix,
                    Some(&atomic_beef_b64),
                    Some("1sat"),
                );
            }
            if crate::messagebox::deliver_brc29_item_notice(
                self,
                deriver.root_key(),
                &summary.chain,
                &summary.identity_key,
                &notice,
                Some(&res.atomic_beef),
            )
            .await
            {
                for item_out in &notice.items {
                    crate::native_services::settle_journal_notice(
                        self,
                        &summary.chain,
                        &summary.identity_key,
                        &notice.txid,
                        item_out.vout,
                    );
                }
            }
        }
        if let Ok(bal) = self
            .engine
            .read_balance(&summary.account_id, summary.generation)
            .await
        {
            self.persist_last_trusted_balance(&summary, bal.displayed_sats);
        }
        self.mark_history_backup_dirty();
        self.notify_snapshot_changed();
        match res.broadcast_verdict {
            Some(handcash_net::BroadcastVerdict::ProvenRejected { reason, .. }) => {
                Err(format!("Broadcast rejected by miner: {reason}"))
            }
            _ => Ok(res.txid),
        }
    }

    /// Build a verified BRC-150 v2 `provenance` remittance for a spent 1Sat tip outpoint (`HC-S30-03`).
    /// Omits (returns `None`) if unproven or if `beefB64` exceeds the 400,000-char cap (never truncates).
    pub(crate) fn build_brc150_provenance_for_spent_tip(
        &self,
        account_id: &str,
        generation: u64,
        spent_outpoint: &str,
        expected_origin: Option<&str>,
    ) -> Option<serde_json::Value> {
        const MAX_BEEF_B64_CHARS: usize = 400_000;
        let (txid, _) = handcash_bitcoin::brc150::parse_outpoint(spent_outpoint)?;
        let (kind, bytes) = self
            .engine
            .get_tx_source_bytes(account_id, generation, &txid)
            .ok()??;
        if kind != "beef" || bytes.is_empty() {
            return None;
        }
        let beef = handcash_bitcoin::beef::Beef::from_bytes(&bytes).ok()?;
        let handcash_bitcoin::brc150::Brc150Verdict::Proven {
            origin_outpoint,
            tip_outpoint,
            path,
            content_type,
            ..
        } = handcash_bitcoin::brc150::verify_lineage(
            spent_outpoint,
            expected_origin,
            &beef,
            handcash_bitcoin::brc150::DEFAULT_MAX_HOPS,
        ) else {
            return None;
        };
        let beef_b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        if beef_b64.len() > MAX_BEEF_B64_CHARS {
            return None;
        }
        Some(serde_json::json!({
            "v": 2,
            "origin": origin_outpoint,
            "tip": tip_outpoint,
            "path": path,
            "beefB64": beef_b64,
            "contentType": content_type,
        }))
    }

    /// Burn one or more held 1Sat collectables through `WalletEngine::burn_collectables`
    /// (backed by `WalletEngine::send_bsv`).
    pub async fn burn_collectables_async(
        &self,
        outpoints: &[String],
        memo: &str,
    ) -> Result<String, String> {
        if handcash_engine::collectable_send_run::normalize_outpoints(outpoints).is_empty() {
            return Err("Select at least one collectable first.".into());
        }
        {
            let guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
            if guard.is_none() {
                return Err("Unlock your wallet first.".into());
            }
        }
        if let Some(viewed_idx) = self.persisted_viewed_account_index() {
            self.take_viewed_account_for_spend(viewed_idx).await?;
        }
        let (summary, account_id, generation, deriver) = {
            let guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
            let active = guard
                .as_ref()
                .ok_or_else(|| "Unlock your wallet first.".to_string())?;
            (
                active.summary.clone(),
                active.summary.account_id.clone(),
                active.summary.generation,
                active.deriver.clone(),
            )
        };
        let _ = self.seed_engine_from_toolbox_if_empty(&summary).await;
        crate::native_services::ensure_holding_fresh(self).await?;
        let description = if memo.trim().is_empty() {
            if outpoints.len() == 1 {
                "Burn collectable".to_string()
            } else {
                format!("Burn {} collectables", outpoints.len())
            }
        } else {
            memo.trim().to_string()
        };
        let res = self
            .engine
            .burn_collectables(
                handcash_engine::BurnCollectablesRequest {
                    account_id,
                    generation,
                    outpoints: outpoints.to_vec(),
                    description,
                    sat_per_kb: handcash_engine::send::DEFAULT_SAT_PER_KB,
                    broadcast: true,
                },
                &deriver,
            )
            .await
            .map_err(|e| e.to_string())?;
        if let Ok(bal) = self
            .engine
            .read_balance(&summary.account_id, summary.generation)
            .await
        {
            self.persist_last_trusted_balance(&summary, bal.displayed_sats);
        }
        self.mark_history_backup_dirty();
        self.notify_snapshot_changed();
        match res.broadcast_verdict {
            Some(handcash_net::BroadcastVerdict::ProvenRejected { reason, .. }) => {
                Err(format!("Broadcast rejected by miner: {reason}"))
            }
            _ => Ok(res.txid),
        }
    }

    /// Execute a BRC-100 `createAction` / `signAction` spend through `WalletEngine::send_bsv`.
    pub async fn create_brc100_action_async(
        &self,
        outputs: Vec<handcash_engine::SendOutputSpec>,
        description: String,
        app_origin: Option<String>,
        broadcast: bool,
    ) -> Result<handcash_engine::SendBsvResult, String> {
        self.create_brc100_action_with_outputs_async(
            outputs,
            Vec::new(),
            description,
            app_origin,
            broadcast,
            false,
            true,
        )
        .await
    }

    /// Execute a BRC-100 action spend with optional wallet-owned basket outputs persisted into `utxos`.
    pub async fn create_brc100_action_with_outputs_async(
        &self,
        outputs: Vec<handcash_engine::SendOutputSpec>,
        extra_new_outputs: Vec<handcash_storage::NewOutputSpec>,
        description: String,
        app_origin: Option<String>,
        broadcast: bool,
        mark_items_dirty: bool,
        record_default_activity: bool,
    ) -> Result<handcash_engine::SendBsvResult, String> {
        self.create_brc100_action_with_inputs_and_outputs_async(
            Vec::new(),
            outputs,
            extra_new_outputs,
            description,
            app_origin,
            broadcast,
            mark_items_dirty,
            record_default_activity,
            None,
        )
        .await
    }

    /// Execute a BRC-100 action spend, optionally consuming a pre-reserved two-step UTXO lease.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_brc100_action_with_reservation_async(
        &self,
        outputs: Vec<handcash_engine::SendOutputSpec>,
        extra_new_outputs: Vec<handcash_storage::NewOutputSpec>,
        description: String,
        app_origin: Option<String>,
        broadcast: bool,
        mark_items_dirty: bool,
        record_default_activity: bool,
        existing_reservation: Option<(String, Vec<handcash_storage::UtxoRecord>)>,
    ) -> Result<handcash_engine::SendBsvResult, String> {
        self.create_brc100_action_with_inputs_and_outputs_async(
            Vec::new(),
            outputs,
            extra_new_outputs,
            description,
            app_origin,
            broadcast,
            mark_items_dirty,
            record_default_activity,
            existing_reservation,
        )
        .await
    }

    /// Execute a BRC-100 action spend with explicit mandatory signed `extra_inputs` (`HC-S18-01`).
    #[allow(clippy::too_many_arguments)]
    pub async fn create_brc100_action_with_inputs_and_outputs_async(
        &self,
        extra_inputs: Vec<handcash_storage::UtxoRecord>,
        outputs: Vec<handcash_engine::SendOutputSpec>,
        extra_new_outputs: Vec<handcash_storage::NewOutputSpec>,
        description: String,
        app_origin: Option<String>,
        broadcast: bool,
        mark_items_dirty: bool,
        record_default_activity: bool,
        existing_reservation: Option<(String, Vec<handcash_storage::UtxoRecord>)>,
    ) -> Result<handcash_engine::SendBsvResult, String> {
        if outputs.is_empty() {
            return Err("send requires at least one output".into());
        }
        let total_out_sats: u64 = outputs
            .iter()
            .try_fold(0u64, |acc, o| acc.checked_add(o.satoshis))
            .ok_or_else(|| "output satoshis overflow".to_string())?;
        if total_out_sats == 0 {
            return Err("total output satoshis must be greater than 0".into());
        }
        {
            let guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
            if guard.is_none() {
                return Err("Unlock your wallet first.".into());
            }
        }
        if let Some(viewed_idx) = self.persisted_viewed_account_index() {
            self.take_viewed_account_for_spend(viewed_idx).await?;
        }
        let (summary, account_id, generation, deriver) = {
            let guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
            let active = guard
                .as_ref()
                .ok_or_else(|| "Unlock your wallet first.".to_string())?;
            (
                active.summary.clone(),
                active.summary.account_id.clone(),
                active.summary.generation,
                active.deriver.clone(),
            )
        };
        let _ = self.seed_engine_from_toolbox_if_empty(&summary).await;
        crate::native_services::ensure_holding_fresh(self).await?;
        let res = self
            .engine
            .send_bsv_with_reservation(
                handcash_engine::SendBsvRequest {
                    account_id,
                    generation,
                    outputs,
                    description: description.clone(),
                    counterparty: None,
                    app_origin: app_origin.clone(),
                    sat_per_kb: handcash_engine::send::DEFAULT_SAT_PER_KB,
                    broadcast,
                    extra_inputs,
                    extra_new_outputs,
                    tx_type: Some("action".into()),
                    mark_items_dirty,
                },
                &deriver,
                existing_reservation,
            )
            .await
            .map_err(|e| e.to_string())?;
        if let Ok(bal) = self
            .engine
            .read_balance(&summary.account_id, summary.generation)
            .await
        {
            self.persist_last_trusted_balance(&summary, bal.displayed_sats);
        }
        self.mark_history_backup_dirty();
        let rejected = matches!(&res.broadcast_verdict, Some(handcash_net::BroadcastVerdict::ProvenRejected { .. }));
        if record_default_activity || rejected {
            self.record_app_activity(
                &summary,
                serde_json::json!({
                    "id": format!("act:{}", res.txid),
                    "kind": "spent",
                    "method": "createAction",
                    "origin": app_origin,
                    "txid": res.txid,
                    "sats": total_out_sats as i64,
                    "status": if rejected { "failed" } else { "complete" },
                    "description": description,
                    "at": now_ms(),
                }),
            );
        }
        if let Some(handcash_net::BroadcastVerdict::ProvenRejected { reason, .. }) =
            &res.broadcast_verdict
        {
            return Err(format!("Broadcast rejected by miner: {reason}"));
        }
        Ok(res)
    }

    // ── BRC-140 Key Slices & Backup Formats (`src/wallet/brc140Backup.ts`, `brc140IssuedSet.ts`) ──

    pub fn saved_backup_formats(&self) -> HashSet<String> {
        self.vault_local_key(BACKUP_FORMATS_SAVED_KEY)
            .and_then(|k| self.durable.get(&k))
            .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
            .map(|v| v.into_iter().collect())
            .unwrap_or_default()
    }

    /// Load the sealed BRC-140 slice set for the unlocked master identity, or issue & seal a fresh 2-of-3 set.
    pub fn load_or_issue_brc140_set(&self) -> Result<Brc140IssuedSet, String> {
        let root_key = self
            .current_root_key_hex()
            .ok_or_else(|| "Unlock the wallet first.".to_string())?;
        let sk = handcash_primitives::keys::SecretKeyBytes::from_hex(&root_key)
            .map_err(|e| e.to_string())?;
        let identity_key = sk.public_key_hex().map_err(|e| e.to_string())?;
        let storage_key = format!("{BRC140_ISSUED_SET_KEY_PREFIX}{identity_key}");
        if let Some(raw) = self.durable.get(&storage_key) {
            if let Some(existing) = unseal_brc140_issued_set(&root_key, &raw) {
                return Ok(existing);
            }
        }
        self.rotate_brc140_set()
    }

    /// Issue and seal a brand-new 2-of-3 BRC-140 slice set for the unlocked master identity.
    pub fn rotate_brc140_set(&self) -> Result<Brc140IssuedSet, String> {
        let root_key = self
            .current_root_key_hex()
            .ok_or_else(|| "Unlock the wallet first.".to_string())?;
        let split = create_brc140_shares(&root_key, BRC140_DEFAULT_THRESHOLD, BRC140_DEFAULT_TOTAL)
            .map_err(|e| e.to_string())?;
        let issued = Brc140IssuedSet {
            threshold: split.threshold,
            total_shares: split.total_shares,
            shares: split.shares.clone(),
            integrity: split.integrity.clone(),
            issued_at: now_ms(),
            origin: "issued".into(),
        };
        let (storage_key, sealed_json) =
            seal_brc140_issued_set(&root_key, &issued).map_err(|e| e.to_string())?;
        let _ = self.durable.set(&storage_key, &sealed_json, false);
        Ok(issued)
    }

    /// Preview the identity key & address recovered from BRC-140 slices without mutating state (`HC-S02-01`).
    pub fn preview_brc140_shares_recovery(
        raw_shares_text: &str,
    ) -> Result<handcash_primitives::brc140::Brc140RecoveredKey, String> {
        let lines: Vec<String> = raw_shares_text
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        recover_root_key_from_brc140_shares(&lines).map_err(|e| e.message)
    }

    /// Restore a wallet from BRC-140 key slices, requiring the recovered identity key to match
    /// the user-confirmed `expected_identity_key` (`HC-S02-01`).
    pub fn restore_vault_brc140_shares_onboard_confirmed(
        &self,
        handle: &str,
        raw_shares_text: &str,
        chain: &str,
        expected_identity_key: &str,
    ) -> Result<(SessionSummary, String), String> {
        let lines: Vec<String> = raw_shares_text
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        let recovered =
            recover_root_key_from_brc140_shares_verified(&lines, Some(expected_identity_key))
                .map_err(|e| e.message)?;
        self.finish_restore_brc140_onboard(handle, chain, recovered)
    }

    /// Restore a wallet from BRC-140 key slices, extend the used slices back to a 3-slice set on the
    /// same polynomial, seal the restored set, and mark `"split"` backup confirmed.
    pub fn restore_vault_brc140_shares_onboard(
        &self,
        handle: &str,
        raw_shares_text: &str,
        chain: &str,
    ) -> Result<(SessionSummary, String), String> {
        let lines: Vec<String> = raw_shares_text
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        let recovered =
            recover_root_key_from_brc140_shares(&lines).map_err(|e| e.message)?;
        self.finish_restore_brc140_onboard(handle, chain, recovered)
    }

    fn finish_restore_brc140_onboard(
        &self,
        handle: &str,
        chain: &str,
        recovered: handcash_primitives::brc140::Brc140RecoveredKey,
    ) -> Result<(SessionSummary, String), String> {
        let (sum, wrap_str) =
            self.restore_vault_root_key_onboard(handle, &recovered.root_key_hex, chain)?;
        let _ = self.mark_keys_backup_confirmed("split");
        if let Ok(extended) = extend_brc140_shares(
            &recovered.root_key_hex,
            &recovered.shares_used,
            BRC140_DEFAULT_TOTAL,
        ) {
            let issued = Brc140IssuedSet {
                threshold: extended.threshold,
                total_shares: extended.total_shares,
                shares: extended.shares.clone(),
                integrity: extended.integrity.clone(),
                issued_at: now_ms(),
                origin: "restored".into(),
            };
            if let Ok((storage_key, sealed_json)) =
                seal_brc140_issued_set(&recovered.root_key_hex, &issued)
            {
                let _ = self.durable.set(&storage_key, &sealed_json, false);
            }
        }
        Ok((sum, wrap_str))
    }

    // ── BRC-38 / BRC-39 History Backup & On-Device Archive (`src/wallet/historyBackup.ts`) ──

    pub fn account_local_key(&self, base: &str) -> Option<String> {
        let s = self.current_session_summary()?;
        Some(format!(
            "{base}:wallet:{}:{}:{}",
            s.chain, s.account_index, s.identity_key
        ))
    }

    pub fn is_history_backup_confirmed(&self) -> bool {
        if self
            .vault_local_key(HISTORY_BACKUP_CONFIRMED_KEY)
            .and_then(|k| self.durable.get(&k))
            .as_deref()
            == Some("1")
        {
            return true;
        }
        if let Some(acc_key) = self.account_local_key(HISTORY_BACKUP_CONFIRMED_KEY) {
            if self.durable.get(&acc_key).as_deref() == Some("1") {
                if let Some(vk) = self.vault_local_key(HISTORY_BACKUP_CONFIRMED_KEY) {
                    let _ = self.durable.set(&vk, "1", false);
                }
                return true;
            }
        }
        false
    }

    pub fn mark_history_backup_confirmed(&self) -> bool {
        let Some(vk) = self.vault_local_key(HISTORY_BACKUP_CONFIRMED_KEY) else {
            return false;
        };
        let ok = self.durable.set(&vk, "1", false);
        if ok {
            self.schedule_vault_metadata_sync();
        }
        ok
    }

    pub fn metadata_base_override(&self) -> Option<String> {
        self.metadata_base_override
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn set_metadata_base_override(&self, base: Option<String>) {
        let mut guard = self
            .metadata_base_override
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *guard = base
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty());
    }

    /// Schedule a debounced identity-keyed sync of `account-meta.json` (Settings backups &
    /// saved imports) without requiring any saved or configured backup URL.
    pub fn schedule_account_metadata_sync(&self) {
        if self.is_network_disabled() {
            return;
        }
        let Some(base) = crate::native_services::resolved_identity_metadata_base_url(self) else {
            return;
        };
        let ctx = {
            let guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
            guard.as_ref().map(|a| (
                a.summary.chain.clone(),
                a.summary.account_index,
                a.deriver.root_key().clone(),
                a.summary.identity_key.clone(),
            ))
        };
        let Some((chain, account_index, root_key, identity_key)) = ctx else {
            return;
        };
        let seq = self.metadata_sync_seq.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        let seq_ref = Arc::clone(&self.metadata_sync_seq);
        let durable = Arc::clone(&self.durable);
        let patch_tx = self.patch_tx.clone();
        let host_log = Arc::clone(&self.host_log);
        self.engine.runtime_handle().spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            if seq_ref.load(std::sync::atomic::Ordering::SeqCst) != seq {
                return;
            }
            match crate::account_metadata::sync_account_metadata_with_base(
                &durable, &base, &chain, account_index, &root_key, &identity_key,
            )
            .await
            {
                Ok(crate::account_metadata::MetadataSyncOutcome::Synced { pulled, pushed, .. }) => {
                    if pulled {
                        let next = patch_tx.borrow().wrapping_add(1);
                        let _ = patch_tx.send(next);
                    }
                    if pulled || pushed {
                        host_log.append(
                            "info",
                            "account-meta",
                            &format!("synced a{account_index} pulled={pulled} pushed={pushed}"),
                        );
                    }
                }
                Ok(_) => {}
                Err(err) => {
                    host_log.append("warn", "account-meta", &format!("sync a{account_index}: {err}"));
                }
            }
        });
    }

    /// Mark the active account's encrypted history backup dirty so the background service
    /// schedules a debounced BRC-39 cloud upload (never triggered by Dashboard Refresh).
    pub(crate) fn mark_history_backup_dirty(&self) {
        if self.is_network_disabled()
            || crate::native_services::resolved_history_base_url(self).is_none()
            || self.active_account_spend_refusal().is_some()
        {
            return;
        }
        self.history_backup_dirty
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Schedule a debounced automatic BRC-39 cloud backup upload (60 s after unlock,
    /// 45 s after wallet mutations). Strictly respects file-only opt-out, network-disabled
    /// mode, account holding, empty-local, thin-overwrite, and ETag CAS guards.
    pub fn schedule_history_backup_upload(
        self: &Arc<Self>,
        delay_ms: u64,
        force_even_if_unchanged: bool,
    ) {
        if self.is_network_disabled()
            || crate::native_services::resolved_history_base_url(self).is_none()
            || self.active_account_spend_refusal().is_some()
        {
            return;
        }
        let Some(target) = self.current_session_summary() else {
            return;
        };
        let pre_meta = crate::native_services::read_history_backup_meta(
            self,
            &target.chain,
            &target.identity_key,
        );
        if crate::native_services::history_backup_413_backoff_active(&pre_meta, now_ms()) {
            return;
        }
        let seq = self
            .history_upload_seq
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        let svc = Arc::clone(self);
        self.engine.runtime_handle().spawn(async move {
            if delay_ms > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
            }
            if svc
                .history_upload_seq
                .load(std::sync::atomic::Ordering::SeqCst)
                != seq
            {
                return;
            }
            if svc.is_network_disabled()
                || crate::native_services::resolved_history_base_url(&svc).is_none()
                || svc.active_account_spend_refusal().is_some()
            {
                return;
            }
            let still_same = svc.current_session_summary().is_some_and(|s| {
                s.account_id == target.account_id && s.generation == target.generation
            });
            if !still_same {
                return;
            }
            let meta = crate::native_services::read_history_backup_meta(
                &svc,
                &target.chain,
                &target.identity_key,
            );
            if crate::native_services::history_backup_413_backoff_active(&meta, now_ms()) {
                return;
            }
            if !force_even_if_unchanged {
                if meta.last_uploaded_at > 0
                    && now_ms().saturating_sub(meta.last_uploaded_at) < 6 * 3600 * 1000
                {
                    let bal = svc
                        .engine
                        .read_balance(&target.account_id, target.generation)
                        .await
                        .ok();
                    let act = svc
                        .engine
                        .read_activity_page(&target.account_id, target.generation, None, 1)
                        .await
                        .ok();
                    if let (Some(bal), Some(act)) = (bal, act) {
                        if meta.high_water_spendable_sats == Some(bal.spendable_sats)
                            && meta.high_water_action_count == Some(act.total)
                        {
                            return;
                        }
                    }
                }
            }
            let bytes = match svc.create_brc39_backup_bytes_async().await {
                Ok(b) => b,
                Err(err) => {
                    crate::native_services::record_history_backup_error(
                        &svc,
                        &target.chain,
                        &target.identity_key,
                        &err,
                    );
                    svc.host_log.append(
                        "warn",
                        "history-backup",
                        &format!("auto-backup export failed: {err}"),
                    );
                    svc.notify_snapshot_changed();
                    return;
                }
            };
            match crate::native_services::upload_brc39_cloud(&svc, &bytes, true, false).await {
                Ok(msg) => {
                    svc.mark_history_backup_confirmed();
                    svc.host_log.append(
                        "info",
                        "history-backup",
                        &format!("auto-upload: {msg}"),
                    );
                    svc.notify_snapshot_changed();
                }
                Err(err) => {
                    crate::native_services::record_history_backup_error(
                        &svc,
                        &target.chain,
                        &target.identity_key,
                        &err,
                    );
                    if crate::native_services::is_http_413_error(&err) {
                        let (streak, backoff_ms) =
                            crate::native_services::record_history_backup_413_backoff(
                                &svc,
                                &target.chain,
                                &target.identity_key,
                                now_ms(),
                            );
                        let mins = backoff_ms / 60_000;
                        svc.host_log.append(
                            "warn",
                            "history-backup",
                            &format!("auto-upload failed (HTTP 413 backoff #{streak}, next auto-retry in {mins}m): {err}"),
                        );
                    } else {
                        svc.host_log.append(
                            "warn",
                            "history-backup",
                            &format!("auto-upload failed: {err}"),
                        );
                    }
                    svc.notify_snapshot_changed();
                }
            }
        });
    }

    /// Schedule a debounced identity-keyed sync of `vault-meta.json` (accepted coins, vault
    /// accounts, backup confirmations) without requiring any saved or configured backup URL.
    pub fn schedule_vault_metadata_sync(&self) {
        if self.is_network_disabled() {
            return;
        }
        let Some(base) = crate::native_services::resolved_identity_metadata_base_url(self) else {
            return;
        };
        let ctx = {
            let guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
            guard.as_ref().map(|a| {
                let master_key = a
                    .vault
                    .master
                    .account_private_key(0)
                    .unwrap_or_else(|_| a.deriver.root_key().clone());
                (
                    a.summary.chain.clone(),
                    master_key,
                    a.vault.record.identity_key.clone(),
                )
            })
        };
        let Some((chain, master_key, master_ik)) = ctx else {
            return;
        };
        let durable = Arc::clone(&self.durable);
        let patch_tx = self.patch_tx.clone();
        let host_log = Arc::clone(&self.host_log);
        self.engine.runtime_handle().spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            match crate::account_metadata::sync_vault_metadata_with_base(
                &durable, &base, &chain, &master_key, &master_ik,
            )
            .await
            {
                Ok(crate::account_metadata::MetadataSyncOutcome::Synced { pulled, pushed, .. }) => {
                    if pulled {
                        let next = patch_tx.borrow().wrapping_add(1);
                        let _ = patch_tx.send(next);
                    }
                    if pulled || pushed {
                        host_log.append(
                            "info",
                            "vault-meta",
                            &format!("synced vault pulled={pulled} pushed={pushed}"),
                        );
                    }
                }
                Ok(_) => {}
                Err(err) => {
                    host_log.append("warn", "vault-meta", &format!("sync vault: {err}"));
                }
            }
        });
    }

    /// Immediately pull & merge identity-keyed Settings backups and saved imports
    /// (`account-meta.json` + `vault-meta.json`) in the background with zero URL setup.
    pub fn spawn_identity_metadata_sync(self: &Arc<Self>) {
        if self.is_network_disabled() || self.current_session_summary().is_none() {
            return;
        }
        let svc = Arc::clone(self);
        self.engine.runtime_handle().spawn(async move {
            let _ = crate::native_services::sync_identity_metadata_now(&svc).await;
        });
    }

    pub fn has_saved_history_backup_prefs(&self) -> bool {
        self.account_local_key(HISTORY_BACKUP_PREFS_KEY)
            .and_then(|k| self.durable.get(&k))
            .is_some()
            || self
                .vault_local_key(HISTORY_BACKUP_PREFS_KEY)
                .and_then(|k| self.durable.get(&k))
                .is_some()
            || self.durable.get(HISTORY_BACKUP_PREFS_KEY).is_some()
    }

    pub fn load_history_backup_prefs(&self) -> HistoryBackupPrefs {
        let own_raw = self
            .account_local_key(HISTORY_BACKUP_PREFS_KEY)
            .and_then(|k| self.durable.get(&k))
            .or_else(|| self.durable.get(HISTORY_BACKUP_PREFS_KEY));
        let vault_raw = self
            .vault_local_key(HISTORY_BACKUP_PREFS_KEY)
            .and_then(|k| self.durable.get(&k));
        let mut prefs = HistoryBackupPrefs::from_stored(own_raw.as_deref(), vault_raw.as_deref());
        // Cloud uploads record timestamps and high-water marks in the per-account
        // `handcash.history-backup.meta.v1.<chain>.<identity_key>` entry; merge it so
        // Settings status and Cloud sync agree after an upload.
        if let Some(summary) = self.current_session_summary() {
            let meta = crate::native_services::read_history_backup_meta(
                self,
                &summary.chain,
                &summary.identity_key,
            );
            if meta.last_uploaded_at > 0 {
                prefs.last_uploaded_at = Some(
                    prefs
                        .last_uploaded_at
                        .map_or(meta.last_uploaded_at, |prev| prev.max(meta.last_uploaded_at)),
                );
            }
            if let Some(err) = meta.last_error.filter(|e| !e.trim().is_empty()) {
                prefs.last_error = Some(err);
            } else if meta.last_uploaded_at > 0 {
                prefs.last_error = None;
            }
            if let Some(hw) = meta.high_water_spendable_sats {
                prefs.high_water_spendable_sats = Some(
                    prefs
                        .high_water_spendable_sats
                        .map_or(hw, |prev| prev.max(hw)),
                );
            }
            if let Some(hw) = meta.high_water_action_count {
                prefs.high_water_action_count = Some(
                    prefs
                        .high_water_action_count
                        .map_or(hw, |prev| prev.max(hw)),
                );
            }
        }
        prefs
    }

    pub fn save_history_backup_prefs(&self, prefs: &HistoryBackupPrefs) {
        let json = prefs.to_json_string();
        if let Some(vk) = self.vault_local_key(HISTORY_BACKUP_PREFS_KEY) {
            let _ = self.durable.set(&vk, &json, false);
        }
        if let Some(ak) = self.account_local_key(HISTORY_BACKUP_PREFS_KEY) {
            let _ = self.durable.set(&ak, &json, false);
        } else {
            let _ = self.durable.set(HISTORY_BACKUP_PREFS_KEY, &json, false);
        }
        self.schedule_account_metadata_sync();
    }

    /// Export live BRC-38 JSON for the active account (prefers `AccountStore`, falls back to `ToolboxDb`
    /// if the engine store has no outputs yet).
    pub fn export_live_brc38_json(&self) -> Result<String, String> {
        let summary = self
            .current_session_summary()
            .ok_or_else(|| "Unlock the wallet first.".to_string())?;
        let engine_has_outputs = self
            .engine
            .has_any_outputs(&summary.account_id, summary.generation)
            .unwrap_or(false);

        if !engine_has_outputs {
            if let Ok(Some(tb)) = self.toolbox.open_if_exists(&summary.toolbox_db_name) {
                if let Ok(tb_json) = export_brc38_from_toolbox(&tb, now_ms()) {
                    // Non-destructively mirror into AccountStore as well.
                    let _ = self.engine.block_on(self.engine.import_brc38(
                        &summary.account_id,
                        summary.generation,
                        tb_json.clone(),
                    ));
                    return Ok(tb_json);
                }
            }
        }
        self.engine
            .block_on(
                self.engine
                    .export_brc38(&summary.account_id, summary.generation),
            )
            .map_err(|e| e.to_string())
    }

    /// Create an encrypted `.brc39` backup sealed to `history_crypto_secret(rootKeyHex)` and archive
    /// a write-once snapshot in `<userData>/brc39-archive/{identityKey}/`.
    pub fn create_brc39_backup_bytes(&self) -> Result<Vec<u8>, String> {
        let summary = self
            .current_session_summary()
            .ok_or_else(|| "Unlock the wallet first.".to_string())?;
        let root_key = self
            .active_account_root_key_hex()
            .ok_or_else(|| "Unlock the wallet first.".to_string())?;
        let secret = history_crypto_secret(&root_key)?;
        let raw_json = self.export_live_brc38_json()?;
        let master_ik = self.session.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|a| a.vault.record.identity_key.clone());
        let json = crate::account_metadata::attach_brc38_handcash_metadata(
            raw_json,
            &self.durable,
            &summary.chain,
            summary.account_index,
            &summary.identity_key,
            master_ik.as_deref(),
        );
        let bytes = self
            .engine
            .block_on(self.engine.encrypt_brc39_async(json, secret))
            .map_err(|e| e.to_string())?;
        self.brc39_archive
            .write_snapshot_bytes(&summary.identity_key, &bytes, Some(now_ms() as u64))
            .map_err(|e| format!("Failed to persist local BRC-39 archive snapshot: {e}"))?;
        Ok(bytes)
    }

    /// Async variant of `export_live_brc38_json` safe to call inside the tokio runtime.
    pub async fn export_live_brc38_json_async(&self) -> Result<String, String> {
        let summary = self
            .current_session_summary()
            .ok_or_else(|| "Unlock the wallet first.".to_string())?;
        let engine_has_outputs = self
            .engine
            .has_any_outputs(&summary.account_id, summary.generation)
            .unwrap_or(false);
        if !engine_has_outputs {
            if let Ok(Some(tb)) = self.toolbox.open_if_exists(&summary.toolbox_db_name) {
                if let Ok(tb_json) = export_brc38_from_toolbox(&tb, now_ms()) {
                    let _ = self
                        .engine
                        .import_brc38(&summary.account_id, summary.generation, tb_json.clone())
                        .await;
                    return Ok(tb_json);
                }
            }
        }
        self.engine
            .export_brc38(&summary.account_id, summary.generation)
            .await
            .map_err(|e| e.to_string())
    }

    /// Async variant of `create_brc39_backup_bytes` safe to call inside the tokio runtime.
    pub async fn create_brc39_backup_bytes_async(&self) -> Result<Vec<u8>, String> {
        let summary = self
            .current_session_summary()
            .ok_or_else(|| "Unlock the wallet first.".to_string())?;
        let root_key = self
            .active_account_root_key_hex()
            .ok_or_else(|| "Unlock the wallet first.".to_string())?;
        let secret = history_crypto_secret(&root_key)?;
        let raw_json = self.export_live_brc38_json_async().await?;
        let master_ik = self.session.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|a| a.vault.record.identity_key.clone());
        let json = crate::account_metadata::attach_brc38_handcash_metadata(
            raw_json,
            &self.durable,
            &summary.chain,
            summary.account_index,
            &summary.identity_key,
            master_ik.as_deref(),
        );
        let bytes = self
            .engine
            .encrypt_brc39_async(json, secret)
            .await
            .map_err(|e| e.to_string())?;
        self.brc39_archive
            .write_snapshot_bytes(&summary.identity_key, &bytes, Some(now_ms() as u64))
            .map_err(|e| format!("Failed to persist local BRC-39 archive snapshot: {e}"))?;
        Ok(bytes)
    }

    /// Return a refusal message if the active account is currently held on another device.
    pub fn active_account_spend_refusal(&self) -> Option<String> {
        let (master_ik, account_index) = {
            let guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
            let active = guard.as_ref()?;
            (
                active.vault.record.identity_key.clone(),
                active.summary.account_index,
            )
        };
        if crate::native_services::read_local_holding(self, &master_ik, account_index).is_here() {
            None
        } else {
            Some(
                "ACCOUNT_HELD_ELSEWHERE: This account is held on another device. Move it here before spending."
                    .to_string(),
            )
        }
    }

    /// Read persisted durable appActivity entries for `summary`.
    pub fn read_app_activity_rows(&self, summary: &SessionSummary) -> Vec<Value> {
        let scoped = crate::account_metadata::account_scoped_key(
            APP_ACTIVITY_STORAGE_KEY,
            &summary.chain,
            summary.account_index,
            &summary.identity_key,
        );
        let legacy = format!(
            "{APP_ACTIVITY_STORAGE_KEY}:{}:{}",
            summary.chain, summary.identity_key
        );
        self.durable
            .get(&scoped)
            .or_else(|| self.durable.get(&legacy))
            .and_then(|raw| serde_json::from_str::<Vec<Value>>(&raw).ok())
            .unwrap_or_default()
    }

    /// Append or update a durable appActivity entry for `summary` and wake live UI listeners.
    pub fn record_app_activity(&self, summary: &SessionSummary, mut entry: Value) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT_ACT_SEQ: AtomicU64 = AtomicU64::new(1);
        let scoped = crate::account_metadata::account_scoped_key(
            APP_ACTIVITY_STORAGE_KEY,
            &summary.chain,
            summary.account_index,
            &summary.identity_key,
        );
        let legacy = format!(
            "{APP_ACTIVITY_STORAGE_KEY}:{}:{}",
            summary.chain, summary.identity_key
        );
        let now = now_ms();
        if let Some(obj) = entry.as_object_mut() {
            if obj.get("at").is_none() {
                obj.insert("at".into(), Value::from(now));
            }
            if obj.get("id").and_then(Value::as_str).map(str::trim).unwrap_or("").is_empty() {
                let seq = NEXT_ACT_SEQ.fetch_add(1, Ordering::Relaxed);
                obj.insert("id".into(), Value::from(format!("act-{now}-{seq}")));
            }
        }
        let entry_id = entry
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let mut list: Vec<Value> = self
            .durable
            .get(&scoped)
            .or_else(|| self.durable.get(&legacy))
            .and_then(|raw| serde_json::from_str::<Vec<Value>>(&raw).ok())
            .unwrap_or_default();
        if !entry_id.is_empty() {
            list.retain(|e| e.get("id").and_then(Value::as_str) != Some(entry_id.as_str()));
        }
        list.insert(0, entry);
        if list.len() > 500 {
            list.truncate(500);
        }
        if let Ok(serialized) = serde_json::to_string(&list) {
            let _ = self.durable.set(&scoped, &serialized, false);
        }
        self.schedule_account_metadata_sync();
        self.notify_snapshot_changed();
    }

    /// Record a non-payment wallet event (app connection, approval, signature, encryption,
    /// certificate, disconnect, etc.) in the durable Activity feed, matching TS `recordWalletEvent`.
    pub fn record_wallet_event(
        &self,
        summary: &SessionSummary,
        origin: Option<&str>,
        method: &str,
        note: &str,
        txid: Option<&str>,
    ) {
        let trimmed_note: String = note.trim().chars().take(160).collect();
        let origin_val = origin
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("handcash");
        let mut payload = serde_json::json!({
            "kind": "event",
            "method": method,
            "origin": origin_val,
            "sats": 0,
            "status": "complete",
            "note": trimmed_note,
            "at": now_ms(),
        });
        if let Some(t) = txid.map(str::trim).filter(|s| !s.is_empty()) {
            payload["txid"] = Value::String(t.to_string());
        }
        self.record_app_activity(summary, payload);
    }

    /// Decrypt and merge a `.brc39` (or plain `.json` BRC-38) backup into the active account's SQLite WAL store.
    /// Merge-only: never drops existing outputs or downgrades proven BRC-150 items.
    pub fn notify_snapshot_changed(&self) {
        self.invalidate_claimed_handles_cache();
        self.invalidate_public_identities_cache();
        let next = self.patch_tx.borrow().wrapping_add(1);
        let _ = self.patch_tx.send(next);
    }

    /// Async variant of `restore_brc39_backup_bytes` safe to call inside the tokio runtime.
    pub async fn restore_brc39_backup_bytes_async(
        &self,
        bytes: &[u8],
        legacy_password: Option<&str>,
    ) -> Result<String, String> {
        if bytes.is_empty() {
            return Err("Backup file is empty.".into());
        }
        let trimmed_str = std::str::from_utf8(bytes).ok().map(str::trim);
        if let Some(s) = trimmed_str.filter(|s| s.starts_with('{')) {
            let (summary, master_ik) = {
                let guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
                let active = guard.as_ref().ok_or_else(|| "Unlock your wallet first.".to_string())?;
                (active.summary.clone(), active.vault.record.identity_key.clone())
            };
            let meta_changed = crate::account_metadata::apply_brc38_handcash_metadata(
                s,
                &self.durable,
                &summary.chain,
                summary.account_index,
                &summary.identity_key,
                Some(&master_ik),
            );
            let stats = self
                .engine
                .import_brc38(&summary.account_id, summary.generation, s.to_string())
                .await
                .map_err(|e| e.to_string())?;
            if meta_changed {
                self.notify_snapshot_changed();
            }
            return Ok(format!(
                "Imported {} UTXOs, {} items, {} transactions.",
                stats.utxos, stats.items, stats.transactions
            ));
        }
        if bytes.len() < 64 {
            return Err("File is too small to be a BRC-39 backup.".into());
        }
        let root_key = self
            .active_account_root_key_hex()
            .ok_or_else(|| "Unlock the wallet first.".to_string())?;
        let secret = history_crypto_secret(&root_key)?;
        let decrypted_json = match self
            .engine
            .decrypt_brc39_async(bytes.to_vec(), secret)
            .await
        {
            Ok(j) => j,
            Err(root_err) => {
                // Fallback 1: master vault key (for backups written by an older Rust build on sub-accounts).
                let master_try = match self.current_root_key_hex().filter(|m| m != &root_key) {
                    Some(master_hex) => match history_crypto_secret(&master_hex) {
                        Ok(master_secret) => self
                            .engine
                            .decrypt_brc39_async(bytes.to_vec(), master_secret)
                            .await
                            .ok(),
                        Err(_) => None,
                    },
                    None => None,
                };
                if let Some(j) = master_try {
                    j
                } else {
                    let Some(pw) = legacy_password.map(str::trim).filter(|s| !s.is_empty()) else {
                        return Err(root_err.to_string());
                    };
                    self.engine
                        .decrypt_brc39_async(bytes.to_vec(), pw.to_string())
                        .await
                        .map_err(|_| root_err.to_string())?
                }
            }
        };
        let (summary, master_ik) = {
            let guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
            let active = guard.as_ref().ok_or_else(|| "Unlock your wallet first.".to_string())?;
            (active.summary.clone(), active.vault.record.identity_key.clone())
        };
        let meta_changed = crate::account_metadata::apply_brc38_handcash_metadata(
            &decrypted_json,
            &self.durable,
            &summary.chain,
            summary.account_index,
            &summary.identity_key,
            Some(&master_ik),
        );
        let stats = self
            .engine
            .import_brc38(&summary.account_id, summary.generation, decrypted_json)
            .await
            .map_err(|e| e.to_string())?;
        if meta_changed {
            self.notify_snapshot_changed();
        }
        Ok(format!(
            "Imported {} UTXOs, {} items, {} transactions.",
            stats.utxos, stats.items, stats.transactions
        ))
    }

    /// True when the active account already has persisted local wallet state (AccountStore,
    /// ToolboxDb, non-empty snapshot, or a prior completed hydration marker), so reopening
    /// restores local state immediately without forcing a full reload from scratch.
    pub fn has_persisted_local_state(&self) -> bool {
        let Some(summary) = self.current_session_summary() else {
            return false;
        };
        if let Some(rec) = self.account_hydration_record(&summary.account_id) {
            if !rec.is_satisfied() {
                return false;
            }
            if self.brc39_archive.list_identity(&summary.identity_key).is_empty() {
                return true;
            }
        }
        if self
            .engine
            .has_wallet_state(&summary.account_id, summary.generation)
            .unwrap_or(false)
        {
            return true;
        }
        let snap = self.read_snapshot();
        snap.balance.displayed_sats > 0 || !snap.items.is_empty() || !snap.activity.is_empty()
    }

    /// Read the typed hydration state record for `account_id`, lazily migrating any legacy
    /// bare timestamp, `pending:<ms>`, or `empty:<ms>` marker to JSON in place.
    pub fn account_hydration_record(&self, account_id: &str) -> Option<AccountHydrationRecord> {
        let key = format!("{ACCOUNT_HYDRATED_PREFIX}{account_id}");
        let raw = self.durable.get(&key)?;
        let (record, was_legacy) = AccountHydrationRecord::parse_or_migrate(&raw)?;
        if was_legacy {
            self.set_account_hydration_record(account_id, &record);
        }
        Some(record)
    }

    pub fn set_account_hydration_record(&self, account_id: &str, record: &AccountHydrationRecord) {
        let key = format!("{ACCOUNT_HYDRATED_PREFIX}{account_id}");
        if let Ok(json) = serde_json::to_string(record) {
            let _ = self.durable.set(&key, &json, false);
        }
    }

    pub fn set_account_hydration_state(
        &self,
        account_id: &str,
        state: AccountHydrationState,
        etag: Option<String>,
        error_kind: Option<String>,
    ) {
        let prev = self.account_hydration_record(account_id);
        let now = now_ms();
        let last_history_merge_ms = match state {
            AccountHydrationState::Ready | AccountHydrationState::CatchingUp => Some(now),
            AccountHydrationState::NeedsHistory
            | AccountHydrationState::MergingHistory
            | AccountHydrationState::ConfirmedEmpty => prev.as_ref().and_then(|p| p.last_history_merge_ms),
        };
        let last_history_etag = etag.or_else(|| prev.and_then(|p| p.last_history_etag));
        let last_error_kind = match state {
            AccountHydrationState::Ready
            | AccountHydrationState::ConfirmedEmpty
            | AccountHydrationState::CatchingUp
            | AccountHydrationState::MergingHistory => None,
            AccountHydrationState::NeedsHistory => error_kind,
        };
        self.set_account_hydration_record(
            account_id,
            &AccountHydrationRecord {
                state,
                last_history_merge_ms,
                last_history_attempt_ms: Some(now),
                last_history_etag,
                last_error_kind,
            },
        );
    }

    pub fn mark_account_hydrated(&self, account_id: &str) {
        self.set_account_hydration_state(account_id, AccountHydrationState::Ready, None, None);
    }

    /// Record that local SQLite may only hold partial post-error chain/inbox rows because
    /// cloud BRC-39 restore failed during recompose; next unlock retries a merge-only pull.
    pub fn mark_account_history_pending(&self, account_id: &str) {
        self.set_account_hydration_state(
            account_id,
            AccountHydrationState::NeedsHistory,
            None,
            Some("history_pending".into()),
        );
    }

    pub fn mark_account_confirmed_empty(&self, account_id: &str) {
        self.set_account_hydration_state(
            account_id,
            AccountHydrationState::ConfirmedEmpty,
            None,
            None,
        );
    }

    pub fn clear_account_hydrated(&self, account_id: &str) {
        let key = format!("{ACCOUNT_HYDRATED_PREFIX}{account_id}");
        let _ = self.durable.remove(&key);
    }

    /// Persist the typed hydration state transition produced by `recompose_wallet`.
    pub fn apply_recompose_outcome(
        &self,
        account_id: &str,
        outcome: &crate::native_services::RecomposeOutcome,
        has_state: bool,
    ) {
        match &outcome.history {
            crate::native_services::HistoryOutcome::Failed { error_kind, .. } => {
                self.set_account_hydration_state(
                    account_id,
                    AccountHydrationState::NeedsHistory,
                    None,
                    Some(error_kind.clone()),
                );
            }
            crate::native_services::HistoryOutcome::Merged { etag, .. } => {
                self.set_account_hydration_state(
                    account_id,
                    AccountHydrationState::Ready,
                    etag.clone(),
                    None,
                );
            }
            crate::native_services::HistoryOutcome::ConfirmedEmpty { .. } => {
                if has_state {
                    self.set_account_hydration_state(
                        account_id,
                        AccountHydrationState::Ready,
                        None,
                        None,
                    );
                } else {
                    self.set_account_hydration_state(
                        account_id,
                        AccountHydrationState::ConfirmedEmpty,
                        None,
                        None,
                    );
                }
            }
            crate::native_services::HistoryOutcome::SkippedByPolicy { .. } => {
                if has_state {
                    self.set_account_hydration_state(
                        account_id,
                        AccountHydrationState::Ready,
                        None,
                        None,
                    );
                }
            }
        }
    }

    fn save_persisted_viewed_snapshot(&self, account_id: &str, snap: &WalletSnapshot) {
        let payload = serde_json::json!({
            "version": 1,
            "cachedAtMs": now_ms(),
            "balance": snap.balance,
            "items": snap.items.as_ref(),
            "itemsTotal": snap.items_total,
            "activity": snap.activity.as_ref(),
            "activityTotal": snap.activity_total,
        });
        if let Ok(json) = serde_json::to_string(&payload) {
            let key = format!("{VIEWED_SNAPSHOT_CACHE_PREFIX}{account_id}");
            let _ = self.durable.set(&key, &json, false);
        }
    }

    fn load_persisted_viewed_snapshot(&self, account_id: &str) -> Option<WalletSnapshot> {
        let key = format!("{VIEWED_SNAPSHOT_CACHE_PREFIX}{account_id}");
        let raw = self.durable.get(&key)?;
        let v = serde_json::from_str::<Value>(&raw).ok()?;
        let balance: BalanceSummary = serde_json::from_value(v.get("balance")?.clone()).ok()?;
        let items: Vec<ItemCardRow> = v
            .get("items")
            .and_then(|x| serde_json::from_value(x.clone()).ok())
            .unwrap_or_default();
        let items_total = v
            .get("itemsTotal")
            .and_then(Value::as_u64)
            .unwrap_or(items.len() as u64);
        let activity: Vec<ActivityRow> = v
            .get("activity")
            .and_then(|x| serde_json::from_value(x.clone()).ok())
            .unwrap_or_default();
        let activity_total = v
            .get("activityTotal")
            .and_then(Value::as_u64)
            .unwrap_or(activity.len() as u64);
        Some(WalletSnapshot {
            balance,
            items: Arc::new(items),
            items_total,
            activity: Arc::new(activity),
            activity_total,
            ..Default::default()
        })
    }

    /// Background sync/recompose for the active locally-held account: pulls cloud BRC-39 history
    /// only when local state is absent (or `force_cloud` is true). When persisted local state is
    /// already present on reopen, restores immediately without forcing a full reload.
    pub fn spawn_recompose_if_empty(self: &Arc<Self>, force_cloud: bool) {
        let svc = Arc::clone(self);
        let target_summary = self.current_session_summary();
        let target_owner = target_summary
            .as_ref()
            .map(|s| (s.account_id.clone(), s.generation));
        self.engine.runtime_handle().spawn(async move {
            let still_same = || match target_owner {
                Some((ref acct_id, target_gen)) => svc
                    .current_session_summary()
                    .is_some_and(|s| s.account_id == *acct_id && s.generation == target_gen),
                None => false,
            };
            let has_local = if force_cloud {
                false
            } else {
                let svc_chk = Arc::clone(&svc);
                svc.engine
                    .runtime_handle()
                    .spawn_blocking(move || svc_chk.has_persisted_local_state())
                    .await
                    .unwrap_or(false)
            };
            if !still_same() {
                return;
            }
            if !force_cloud && has_local {
                if let Some(summary) = svc.current_session_summary() {
                    svc.host_log.append(
                        "info",
                        "recompose",
                        &format!(
                            "Local state already present for a{}; skipping startup reload",
                            summary.account_index
                        ),
                    );
                }
                // Always pull & merge identity-keyed Settings backups and saved imports even when
                // local chain state is already present and no backup URL was configured.
                svc.spawn_identity_metadata_sync();
                // Run an immediate fast catch-up pass (journals, BRC-29/BNT inboxes, chain sync)
                // on boot when held here so stale boots never wait 20 s for the first Lane 2 tick.
                if !svc.is_network_disabled() && svc.active_account_spend_refusal().is_none() {
                    let _guard = svc.begin_sync_scope(true, true, false, false, false);
                    if let Some(history_base) = crate::native_services::resolved_history_base_url(&svc) {
                        let jctx = {
                            let g = svc.session.lock().unwrap_or_else(|e| e.into_inner());
                            g.as_ref().map(|a| (
                                a.summary.chain.clone(),
                                a.deriver.root_key().clone(),
                                a.summary.identity_key.clone(),
                            ))
                        };
                        if let Some((chain, key, ik)) = jctx {
                            let (_, _) = tokio::join!(
                                crate::native_services::sync_custody_journal_with_base(&svc, &history_base, &chain, &key, &ik),
                                crate::native_services::sync_notice_journal_with_base(&svc, &history_base, &chain, &key, &ik),
                            );
                        }
                    }
                    if !still_same() {
                        return;
                    }
                    let _ = crate::messagebox::poll_active_inboxes(&svc, crate::messagebox::InboxPollScope::Payments).await;
                    if still_same() {
                        let _ = svc.sync_now_async().await;
                    }
                }
                // Schedule a guarded automatic cloud history backup (skips if file-only or unchanged).
                svc.schedule_history_backup_upload(60_000, false);
                return;
            }
            if let Some(ref s) = target_summary {
                svc.host_log.append(
                    "info",
                    "recompose",
                    &format!("Starting recompose for a{} (force_cloud={force_cloud})", s.account_index),
                );
            }
            match crate::native_services::recompose_wallet(&svc).await {
                Ok(outcome) => {
                    // Only record hydration if the session still points to the same account & generation.
                    if let Some((ref target_acct_id, target_gen)) = target_owner {
                        let still_same = svc.current_session_summary().is_some_and(|s| {
                            s.account_id == *target_acct_id && s.generation == target_gen
                        });
                        if still_same {
                            let has_state = svc
                                .engine
                                .has_wallet_state(target_acct_id, target_gen)
                                .unwrap_or(false);
                            svc.apply_recompose_outcome(target_acct_id, &outcome, has_state);
                        }
                    }
                    svc.host_log.append("info", "recompose", &outcome.summary_line());
                }
                Err(err) => {
                    svc.host_log.append("warn", "recompose", &err);
                }
            }
        });
    }

    /// Lightweight, generation-fenced background reconciliation after switching vault accounts.
    /// Runs entirely off the UI thread: recomposes only if the target account has no local state
    /// yet, and otherwise debounces briefly before polling inboxes/peers/metadata so rapid
    /// account switches never trigger a `sync_now_async()` + `read_snapshot()` storm.
    pub fn spawn_post_switch_reconcile(
        self: &Arc<Self>,
        expected_account_id: String,
        expected_generation: u64,
    ) {
        let svc = Arc::clone(self);
        self.engine.runtime_handle().spawn(async move {
            let still_same = || {
                svc.current_session_summary().is_some_and(|s| {
                    s.account_id == expected_account_id && s.generation == expected_generation
                })
            };
            if !still_same() {
                return;
            }
            let svc_chk = Arc::clone(&svc);
            let has_local = svc
                .engine
                .runtime_handle()
                .spawn_blocking(move || svc_chk.has_persisted_local_state())
                .await
                .unwrap_or(false);
            if !still_same() {
                return;
            }
            if !has_local {
                match crate::native_services::recompose_wallet(&svc).await {
                    Ok(outcome) => {
                        if still_same() {
                            let has_state = svc
                                .engine
                                .has_wallet_state(&expected_account_id, expected_generation)
                                .unwrap_or(false);
                            svc.apply_recompose_outcome(&expected_account_id, &outcome, has_state);
                        }
                        svc.host_log.append("info", "recompose", &outcome.summary_line());
                    }
                    Err(err) => {
                        svc.host_log.append("warn", "recompose", &err);
                    }
                }
                return;
            }
            // Kick off lightweight profile/identity sync immediately so profile info and
            // avatars are never stalled behind the 800ms inbox debounce or notice ingestion.
            if !svc.is_network_disabled() && still_same() {
                let svc_meta = Arc::clone(&svc);
                let meta_acct_id = expected_account_id.clone();
                svc.engine.runtime_handle().spawn(async move {
                    let still_meta = || {
                        svc_meta.current_session_summary().is_some_and(|s| {
                            s.account_id == meta_acct_id && s.generation == expected_generation
                        })
                    };
                    if !still_meta() {
                        return;
                    }
                    let (_, _) = tokio::join!(
                        crate::device_peer::sync_identities_from_connected_peers(&svc_meta),
                        crate::native_services::sync_identity_metadata_now(&svc_meta),
                    );
                });
            }
            // Yield briefly so the switched UI finishes painting and coalesced snapshot
            // hydration lands uncontended; cancel cleanly if the user switches again.
            tokio::time::sleep(std::time::Duration::from_millis(800)).await;
            if !still_same() {
                return;
            }
            let _ = crate::messagebox::ingest_same_vault_pending_brc29_notices(&svc).await;
            if !svc.is_network_disabled() && still_same() {
                let (_, _, _) = tokio::join!(
                    crate::messagebox::flush_pending_brc29_payment_notices(&svc),
                    crate::messagebox::poll_active_account_brc29_inbox(&svc),
                    crate::messagebox::poll_active_account_bnt_inbox(&svc),
                );
            }
            if still_same() {
                svc.schedule_history_backup_upload(60_000, false);
            }
        });
    }

    /// Fetch an elsewhere-held account's cloud BRC-39 backup in memory for read-only viewing.
    /// Never activates a signing engine, never mutates holding, never writes signing SQLite.
    pub fn spawn_fetch_viewed_account_cloud_snapshot(
        self: &Arc<Self>,
        target_index: u32,
        force: bool,
    ) {
        let Some((acc_key, account_id, chain)) = ({ (|| {
            let guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
            let active = guard.as_ref()?;
            let chain = active.vault.record.chain.clone();
            let acc_key = active.vault.master.account_private_key(target_index).ok()?;
            let ik = acc_key.public_key_hex().ok()?.to_ascii_lowercase();
            Some((acc_key, format!("{chain}:{ik}"), chain))
        })() }) else {
            return;
        };
        if !force {
            if let Ok(cache) = self.viewed_cloud_snapshots.lock() {
                if cache.contains_key(&account_id) {
                    return;
                }
            }
        }
        if let Ok(mut inflight) = self.viewed_cloud_inflight.lock() {
            if !inflight.insert(account_id.clone()) {
                return;
            }
        }
        let svc = Arc::clone(self);
        self.engine.runtime_handle().spawn(async move {
            let res: Result<WalletSnapshot, String> = async {
                let bytes = crate::native_services::download_brc39_cloud_for_key(&svc, &acc_key).await?;
                let root_hex = handcash_primitives::encoding::encode_hex(acc_key.as_bytes());
                let secret = history_crypto_secret(&root_hex)?;
                let json = svc
                    .engine
                    .decrypt_brc39_async(bytes, secret)
                    .await
                    .map_err(|e| e.to_string())?;
                parse_brc38_readonly_snapshot(&json, &chain)
            }
            .await;
            if let Ok(mut inflight) = svc.viewed_cloud_inflight.lock() {
                inflight.remove(&account_id);
            }
            match res {
                Ok(snap) => {
                    if !snap.items.is_empty() {
                        svc.prefetch_missing_item_art(&chain, &snap);
                        svc.backfill_missing_inscription_metadata(&chain, &snap);
                        svc.maybe_sync_missing_identities_from_peers(&chain, &snap);
                    }
                    svc.save_persisted_viewed_snapshot(&account_id, &snap);
                    if let Ok(mut cache) = svc.viewed_cloud_snapshots.lock() {
                        insert_bounded(&mut cache, MAX_VIEWED_CLOUD_SNAPSHOTS, account_id, snap);
                    }
                    svc.notify_snapshot_changed();
                }
                Err(err) => {
                    svc.host_log.append(
                        "info",
                        "viewed-cloud",
                        &format!("read-only cloud view for a{target_index}: {err}"),
                    );
                }
            }
        });
    }

    pub fn restore_brc39_backup_bytes(
        &self,
        bytes: &[u8],
        legacy_password: Option<&str>,
    ) -> Result<String, String> {
        if bytes.is_empty() {
            return Err("Backup file is empty.".into());
        }
        // Accept raw BRC-38 JSON if the user selected a `.json` file.
        let trimmed_str = std::str::from_utf8(bytes).ok().map(str::trim);
        if let Some(s) = trimmed_str.filter(|s| s.starts_with('{')) {
            return self.import_brc38_json(s.to_string());
        }
        if bytes.len() < 64 {
            return Err("File is too small to be a BRC-39 backup.".into());
        }
        let root_key = self
            .active_account_root_key_hex()
            .ok_or_else(|| "Unlock the wallet first.".to_string())?;
        let secret = history_crypto_secret(&root_key)?;
        let decrypted_json = match self.engine.block_on(
            self.engine
                .decrypt_brc39_async(bytes.to_vec(), secret),
        ) {
            Ok(j) => j,
            Err(root_err) => {
                let master_try = match self.current_root_key_hex().filter(|m| m != &root_key) {
                    Some(master_hex) => match history_crypto_secret(&master_hex) {
                        Ok(master_secret) => self
                            .engine
                            .block_on(
                                self.engine
                                    .decrypt_brc39_async(bytes.to_vec(), master_secret),
                            )
                            .ok(),
                        Err(_) => None,
                    },
                    None => None,
                };
                if let Some(j) = master_try {
                    j
                } else {
                    let Some(pw) = legacy_password.map(str::trim).filter(|s| !s.is_empty()) else {
                        return Err(root_err.to_string());
                    };
                    self.engine.block_on(
                        self.engine
                            .decrypt_brc39_async(bytes.to_vec(), pw.to_string()),
                    )
                    .map_err(|_| root_err.to_string())?
                }
            }
        };
        self.import_brc38_json(decrypted_json)
    }

    pub fn list_local_brc39_archive(&self) -> Vec<Brc39ArchiveMeta> {
        let Some(summary) = self.current_session_summary() else {
            return Vec::new();
        };
        self.brc39_archive.list_identity(&summary.identity_key)
    }

    pub fn restore_local_brc39_snapshot(
        &self,
        snapshot_id: &str,
        legacy_password: Option<&str>,
    ) -> Result<String, String> {
        let summary = self
            .current_session_summary()
            .ok_or_else(|| "Unlock the wallet first.".to_string())?;
        let val = self
            .brc39_archive
            .read_snapshot(&summary.identity_key, snapshot_id)?;
        let b64 = val
            .get("bytesBase64")
            .and_then(Value::as_str)
            .ok_or_else(|| "Snapshot payload missing.".to_string())?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| e.to_string())?;
        self.restore_brc39_backup_bytes(&bytes, legacy_password)
    }

    // ── Recover From Transaction — Claim / Ingest (`src/wallet/recoverFromTx.ts`) ──

    /// Scan `raw_txid` and ingest its recoverable 1-sat outputs paying this wallet into `AccountStore`,
    /// then run a BRC-150 pass so proven ordinal lineage upgrades immediately.
    pub async fn claim_recover_tx(&self, raw_txid: &str) -> Result<String, String> {
        let scan = self.scan_recover_tx(raw_txid).await?;
        if scan.outputs.is_empty() {
            return Err("No 1-sat outputs in this transaction pay this wallet's address.".into());
        }
        let summary = self
            .current_session_summary()
            .ok_or_else(|| "Unlock the wallet first.".to_string())?;
        let hydrated = self
            .engine
            .hydrate_input_txids(
                &summary.account_id,
                summary.generation,
                vec![scan.txid.clone()],
                true,
            )
            .await
            .map_err(|e| e.to_string())?;
        let entry = hydrated
            .found
            .get(&scan.txid)
            .ok_or_else(|| "Transaction bytes missing after scan.".to_string())?;
        let raw_bytes = base64::engine::general_purpose::STANDARD
            .decode(&entry.bytes_base64)
            .map_err(|e| e.to_string())?;
        let tx = if entry.kind == "beef" {
            Beef::from_bytes(&raw_bytes)
                .map_err(|e| e.to_string())?
                .find_tx(&scan.txid)
                .cloned()
                .ok_or_else(|| "Transaction missing from its BEEF.".to_string())?
        } else {
            Transaction::from_bytes(&raw_bytes).map_err(|e| e.to_string())?
        };

        let now = now_ms();
        let mut outs = Vec::with_capacity(scan.outputs.len());
        let mut recovered_items: Vec<(ItemCardRow, Option<Vec<u8>>)> = Vec::new();
        for (i, rec_out) in scan.outputs.iter().enumerate() {
            let tx_out = tx
                .outputs
                .get(rec_out.vout as usize)
                .ok_or_else(|| "Output index out of bounds.".to_string())?;
            let script_b64 =
                base64::engine::general_purpose::STANDARD.encode(&tx_out.locking_script);
            let mut ci = serde_json::Map::new();
            let mut item_origin = rec_out.outpoint.clone();
            let mut item_name = String::new();
            let mut item_mime = String::new();
            let mut item_art_bytes: Option<Vec<u8>> = None;
            let mut extracted_issuer = if entry.kind == "beef" {
                extract_issuer_from_beef(&raw_bytes, &item_origin)
                    .unwrap_or_else(|| extract_issuer_from_tx(&tx, rec_out.vout as usize))
            } else {
                extract_issuer_from_tx(&tx, rec_out.vout as usize)
            };
            if let Some(po) = extracted_issuer.provenance_origin.take() {
                item_origin = po;
            }
            if extracted_issuer.issuer_key.is_none() || extracted_issuer.bap_id.is_none() {
                let tape = issuer_metadata_from_script(&tx_out.locking_script);
                if extracted_issuer.issuer_key.is_none() {
                    extracted_issuer.issuer_key = tape.issuer;
                }
                if extracted_issuer.bap_id.is_none() {
                    extracted_issuer.bap_id = tape.bap_id;
                }
            }
            ci.insert("origin".into(), Value::from(item_origin.clone()));
            if let Some(ref iss) = extracted_issuer.issuer_key {
                ci.insert("issuer".into(), Value::from(iss.clone()));
            }
            if let Some(ref bap) = extracted_issuer.bap_id {
                ci.insert("bapId".into(), Value::from(bap.clone()));
            }
            if let Some(ord) = parse_ord_envelope(&tx_out.locking_script) {
                if !ord.content_type.is_empty() {
                    item_mime = ord.content_type.clone();
                    ci.insert("contentType".into(), Value::from(ord.content_type));
                    let ct_low = item_mime.trim().to_ascii_lowercase();
                    let base_ct = ct_low.split(';').next().unwrap_or("").trim();
                    if !ord.body.is_empty() {
                        let is_img = base_ct.starts_with("image/") && ord.body.len() <= 262_144;
                        let is_glb = (base_ct == "model/gltf-binary"
                            && ord.body.starts_with(b"glTF")
                            && ord.body.len() <= crate::bnt_native::BNT_MAX_CONTENT_BYTES)
                            || (base_ct == "model/gltf+json"
                                && ord.body.len() <= crate::bnt_native::BNT_MAX_CONTENT_BYTES);
                        if is_img || is_glb {
                            item_art_bytes = Some(ord.body);
                        }
                    }
                }
                if let Some(name) = ord
                    .map_fields
                    .get("name")
                    .or_else(|| ord.map_fields.get("subTypeData.name"))
                    .filter(|s| !s.trim().is_empty())
                {
                    item_name = name.trim().to_string();
                    ci.insert("name".into(), Value::from(name.trim()));
                }
            }
            recovered_items.push((
                ItemCardRow {
                    outpoint: format!("{}.{}", scan.txid, rec_out.vout),
                    origin_outpoint: item_origin,
                    basket: "1sat".to_string(),
                    authenticity_status: "unproven".to_string(),
                    authenticity_reason: None,
                    verified_at_ms: None,
                    issuer_key: extracted_issuer.issuer_key,
                    name: item_name,
                    mime: item_mime,
                    art_blob_hash: None,
                    sort_key: now + (i as i64) + 1,
                },
                item_art_bytes,
            ));
            outs.push(serde_json::json!({
                "outputId": now + (i as i64) + 1,
                "transactionId": 1,
                "txid": scan.txid,
                "vout": rec_out.vout,
                "satoshis": tx_out.satoshis,
                "basketId": 2,
                "spendable": true,
                "change": false,
                "lockingScript": script_b64,
                "customInstructions": Value::Object(ci).to_string(),
            }));
        }

        let mut tx_obj = serde_json::Map::new();
        tx_obj.insert("transactionId".into(), Value::from(1));
        tx_obj.insert("txid".into(), Value::from(scan.txid.clone()));
        tx_obj.insert("status".into(), Value::from("completed"));
        tx_obj.insert("isOutgoing".into(), Value::from(false));
        tx_obj.insert("satoshis".into(), Value::from(scan.outputs.len() as i64));
        tx_obj.insert(
            "description".into(),
            Value::from(format!("Recovered {} item(s)", scan.outputs.len())),
        );
        tx_obj.insert("created_at".into(), Value::from(now.to_string()));
        if entry.kind == "beef" {
            tx_obj.insert("inputBEEF".into(), Value::from(entry.bytes_base64.clone()));
        } else {
            tx_obj.insert("rawTx".into(), Value::from(entry.bytes_base64.clone()));
        }

        let doc = serde_json::json!({
            "brc": 38,
            "schema": "brc-38",
            "tables": {
                "outputBaskets": [
                    { "basketId": 1, "name": "default" },
                    { "basketId": 2, "name": "1sat" }
                ],
                "provenTxs": [],
                "provenTxReqs": [],
                "transactions": [Value::Object(tx_obj)],
                "outputs": outs,
            }
        });
        let stats = self
            .engine
            .import_brc38(&summary.account_id, summary.generation, doc.to_string())
            .await
            .map_err(|e| e.to_string())?;
        for (item_row, art_bytes) in recovered_items {
            let _ = self
                .engine
                .upsert_item_with_art(&summary.account_id, summary.generation, item_row, art_bytes)
                .await;
        }
        let proven = self
            .engine
            .run_brc150_pass(&summary.account_id, summary.generation, 10)
            .await
            .unwrap_or(0);
        self.mark_history_backup_dirty();
        self.bump_patch();
        Ok(format!(
            "Claimed {} item output(s) from {} ({} BRC-150 proven).",
            stats.items.max(scan.outputs.len()),
            truncate_mid(&scan.txid, 8),
            proven
        ))
    }

    /// Directly internalize a signed & broadcast legacy sweep transaction from its raw bytes
    /// (no external indexer round-trip required) so every batch of imported 1-sat NFTs and any
    /// BSV outputs immediately land in `AccountStore`, Collectables, and Activity.
    pub async fn internalize_raw_sweep_tx_async(
        &self,
        raw_txid: &str,
        raw_bytes: &[u8],
        source_label: Option<&str>,
    ) -> Result<usize, String> {
        let txid = parse_recover_txid(raw_txid)?;
        let summary = self
            .current_session_summary()
            .ok_or_else(|| "Unlock the wallet first.".to_string())?;
        let tx = Transaction::from_bytes(raw_bytes).map_err(|e| e.to_string())?;
        let computed_txid = tx.txid_hex().map_err(|e| e.to_string())?;
        if computed_txid != txid {
            return Err("Raw sweep transaction bytes do not match txid.".into());
        }

        let root_lock = address_to_locking_script(&summary.address).map_err(|e| e.to_string())?;
        let mut targets: Vec<(String, Vec<u8>, Option<String>)> =
            vec![(summary.address.clone(), root_lock.clone(), None)];
        if let Ok(issued) = crate::coin_wallet::list_issued_bsv_receive_addresses(
            self,
            crate::coin_wallet::BSV_RECEIVE_LOOKAHEAD,
        ) {
            for (idx, addr, _) in issued {
                if let Ok(script) = address_to_locking_script(&addr) {
                    targets.push((
                        addr,
                        script,
                        Some(handcash_engine::background::bsv_receive_derivation_json(idx)),
                    ));
                }
            }
        }

        let mut funding_imported = 0usize;
        let mut one_sat_vouts: Vec<u32> = Vec::new();
        for (vout, out) in tx.outputs.iter().enumerate() {
            if out.satoshis == 1
                && targets
                    .iter()
                    .any(|(_, script, _)| handcash_bitcoin::recover::script_pays_lock(&out.locking_script, script))
            {
                one_sat_vouts.push(vout as u32);
                continue;
            }
            if out.satoshis <= 1 {
                continue;
            }
            if let Some((addr, _, deriv)) =
                targets.iter().find(|(_, script, _)| *script == out.locking_script)
            {
                if matches!(
                    self.engine
                        .ingest_tx_address_output_with_derivation(
                            &summary.account_id,
                            summary.generation,
                            addr,
                            &txid,
                            vout as u32,
                            out.satoshis,
                            handcash_net::TxSourceKind::RawTx,
                            raw_bytes,
                            deriv.clone(),
                        )
                        .await,
                    Ok(true)
                ) {
                    funding_imported += 1;
                }
            }
        }

        if funding_imported > 0 {
            if let Ok(bal) = self
                .engine
                .read_balance(&summary.account_id, summary.generation)
                .await
            {
                self.persist_last_trusted_balance(&summary, bal.displayed_sats);
            }
        }

        let one_sat_count = one_sat_vouts.len();
        if one_sat_count > 0 {
            let now = now_ms();
            let raw_b64 = base64::engine::general_purpose::STANDARD.encode(raw_bytes);
            let mut outs = Vec::with_capacity(one_sat_count);
            let mut recovered_items: Vec<(ItemCardRow, Option<Vec<u8>>)> =
                Vec::with_capacity(one_sat_count);
            for (i, vout) in one_sat_vouts.iter().copied().enumerate() {
                let Some(tx_out) = tx.outputs.get(vout as usize) else {
                    continue;
                };
                let script_b64 =
                    base64::engine::general_purpose::STANDARD.encode(&tx_out.locking_script);
                let mut ci = serde_json::Map::new();
                let mut item_origin = format!("{txid}.{vout}");
                let mut item_name = String::new();
                let mut item_mime = String::new();
                let mut item_art_bytes: Option<Vec<u8>> = None;
                let mut extracted_issuer = extract_issuer_from_tx(&tx, vout as usize);
                if let Some(po) = extracted_issuer.provenance_origin.take() {
                    item_origin = po;
                }
                if extracted_issuer.issuer_key.is_none() || extracted_issuer.bap_id.is_none() {
                    let tape = issuer_metadata_from_script(&tx_out.locking_script);
                    if extracted_issuer.issuer_key.is_none() {
                        extracted_issuer.issuer_key = tape.issuer;
                    }
                    if extracted_issuer.bap_id.is_none() {
                        extracted_issuer.bap_id = tape.bap_id;
                    }
                }
                ci.insert("origin".into(), Value::from(item_origin.clone()));
                if let Some(ref iss) = extracted_issuer.issuer_key {
                    ci.insert("issuer".into(), Value::from(iss.clone()));
                }
                if let Some(ref bap) = extracted_issuer.bap_id {
                    ci.insert("bapId".into(), Value::from(bap.clone()));
                }
                if let Some(ord) = parse_ord_envelope(&tx_out.locking_script) {
                    if !ord.content_type.is_empty() {
                        item_mime = ord.content_type.clone();
                        ci.insert("contentType".into(), Value::from(ord.content_type));
                        let ct_low = item_mime.trim().to_ascii_lowercase();
                        let base_ct = ct_low.split(';').next().unwrap_or("").trim();
                        if !ord.body.is_empty() {
                            let is_img =
                                base_ct.starts_with("image/") && ord.body.len() <= 262_144;
                            let is_glb = (base_ct == "model/gltf-binary"
                                && ord.body.starts_with(b"glTF")
                                && ord.body.len() <= crate::bnt_native::BNT_MAX_CONTENT_BYTES)
                                || (base_ct == "model/gltf+json"
                                    && ord.body.len() <= crate::bnt_native::BNT_MAX_CONTENT_BYTES);
                            if is_img || is_glb {
                                item_art_bytes = Some(ord.body);
                            }
                        }
                    }
                    if let Some(name) = ord
                        .map_fields
                        .get("name")
                        .or_else(|| ord.map_fields.get("subTypeData.name"))
                        .filter(|s| !s.trim().is_empty())
                    {
                        item_name = name.trim().to_string();
                        ci.insert("name".into(), Value::from(name.trim()));
                    }
                }
                recovered_items.push((
                    ItemCardRow {
                        outpoint: format!("{txid}.{vout}"),
                        origin_outpoint: item_origin,
                        basket: "1sat".to_string(),
                        authenticity_status: "unproven".to_string(),
                        authenticity_reason: None,
                        verified_at_ms: None,
                        issuer_key: extracted_issuer.issuer_key,
                        name: item_name,
                        mime: item_mime,
                        art_blob_hash: None,
                        sort_key: now + (i as i64) + 1,
                    },
                    item_art_bytes,
                ));
                outs.push(serde_json::json!({
                    "outputId": now + (i as i64) + 1,
                    "transactionId": 1,
                    "txid": txid,
                    "vout": vout,
                    "satoshis": tx_out.satoshis,
                    "basketId": 2,
                    "spendable": true,
                    "change": false,
                    "lockingScript": script_b64,
                    "customInstructions": Value::Object(ci).to_string(),
                }));
            }

            let noun = if one_sat_count == 1 { "item" } else { "items" };
            let desc = match source_label.map(str::trim).filter(|s| !s.is_empty()) {
                Some(lbl) => format!("Imported {one_sat_count} {noun} from {lbl}"),
                None => format!("Imported {one_sat_count} {noun}"),
            };
            let mut tx_obj = serde_json::Map::new();
            tx_obj.insert("transactionId".into(), Value::from(1));
            tx_obj.insert("txid".into(), Value::from(txid.clone()));
            // Keep newly broadcast sweeps unconfirmed (`signed`) with a pending proof request
            // so Lane 2 polls Arcade V2 and settles real `block_height` + BUMP (or flags rejection)
            // instead of falsely marking unconfirmed sweeps as `mined`.
            tx_obj.insert("status".into(), Value::from("unproven"));
            tx_obj.insert("isOutgoing".into(), Value::from(false));
            tx_obj.insert("satoshis".into(), Value::from(one_sat_count as i64));
            tx_obj.insert("description".into(), Value::from(desc));
            tx_obj.insert("created_at".into(), Value::from(now));
            tx_obj.insert("rawTx".into(), Value::from(raw_b64));

            let doc = serde_json::json!({
                "brc": 38,
                "schema": "brc-38",
                "tables": {
                    "outputBaskets": [
                        { "basketId": 1, "name": "default" },
                        { "basketId": 2, "name": "1sat" }
                    ],
                    "provenTxs": [],
                    "provenTxReqs": [
                        {
                            "provenTxReqId": 1,
                            "txid": txid,
                            "status": "unmined",
                            "notified": false
                        }
                    ],
                    "transactions": [Value::Object(tx_obj)],
                    "outputs": outs,
                }
            });
            let _ = self
                .engine
                .import_brc38(&summary.account_id, summary.generation, doc.to_string())
                .await
                .map_err(|e| e.to_string())?;
            for (item_row, art_bytes) in recovered_items {
                let _ = self
                    .engine
                    .upsert_item_with_art(&summary.account_id, summary.generation, item_row, art_bytes)
                    .await;
            }
        }

        if funding_imported > 0 || one_sat_count > 0 {
            self.mark_history_backup_dirty();
            self.bump_patch();
        }
        Ok(one_sat_count.saturating_add(funding_imported))
    }

    pub fn is_legacy_migration_running(&self, source_id: &str) -> bool {
        self.legacy_migration_stops
            .lock()
            .ok()
            .is_some_and(|g| g.contains_key(source_id))
    }

    pub fn legacy_migration_job(&self, source_id: &str) -> Option<LegacyMigrationJob> {
        self.legacy_migration_jobs
            .lock()
            .ok()
            .and_then(|g| g.get(source_id).cloned())
    }

    pub fn pause_legacy_item_import(&self, source_id: &str) {
        let was_running = self
            .legacy_migration_stops
            .lock()
            .ok()
            .and_then(|stops| stops.get(source_id).cloned())
            .map(|flag| {
                flag.store(true, std::sync::atomic::Ordering::Relaxed);
                true
            })
            .unwrap_or(false);
        if let Ok(mut jobs) = self.legacy_migration_jobs.lock() {
            if let Some(job) = jobs.get_mut(source_id) {
                if was_running {
                    job.detail = "Pausing…".to_string();
                } else {
                    job.phase = "paused".to_string();
                    job.detail = "Paused.".to_string();
                }
                job.updated_at_ms = now_ms();
            }
        }
        self.bump_patch();
    }

    pub fn dismiss_legacy_migration_job(&self, source_id: &str) {
        if let Ok(stops) = self.legacy_migration_stops.lock() {
            if let Some(flag) = stops.get(source_id) {
                flag.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
        if let Ok(mut jobs) = self.legacy_migration_jobs.lock() {
            jobs.remove(source_id);
        }
        self.bump_patch();
    }

    /// Launch a batched 1-sat legacy item migration on the engine runtime so it survives
    /// Back navigation and tab switches and renders live as a progress-bar row in Activity.
    pub fn start_legacy_item_import(
        self: &Arc<Self>,
        source_id: String,
        selected_outpoints: Option<Vec<String>>,
        allow_main_wallet_fee_funding: bool,
    ) -> Result<(), String> {
        let summary = self
            .current_session_summary()
            .ok_or_else(|| "Unlock your wallet before importing items.".to_string())?;
        let scope = crate::legacy_import::AccountScope::from_summary(&summary);
        let src = crate::legacy_import::get_source_for_account(self, &scope, &source_id)
            .ok_or_else(|| "Imported source not found.".to_string())?;
        let stop_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        {
            let mut stops = self
                .legacy_migration_stops
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if stops.contains_key(&source_id) {
                return Err("An import is already running for this wallet.".into());
            }
            stops.insert(source_id.clone(), Arc::clone(&stop_flag));
        }
        let initial_total = selected_outpoints
            .as_ref()
            .map(|v| v.len())
            .unwrap_or_else(|| src.item_count());
        let source_label = src.label.clone();
        let job_id = format!("legacy-import:{source_id}");
        {
            let mut jobs = self
                .legacy_migration_jobs
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            jobs.insert(
                source_id.clone(),
                LegacyMigrationJob {
                    id: job_id,
                    account_id: summary.account_id.clone(),
                    source_id: source_id.clone(),
                    source_label: source_label.clone(),
                    phase: "running".to_string(),
                    title: format!("Migrating items from {source_label}"),
                    detail: format!("Starting import of {initial_total} item(s)…"),
                    swept_items: 0,
                    total_items: initial_total,
                    txs_sent: 0,
                    pending_retry_items: src.pending_sweep_item_count(),
                    percent: Some(0),
                    updated_at_ms: now_ms(),
                },
            );
        }
        self.bump_patch();

        let svc = Arc::clone(self);
        let dest = summary.address.clone();
        let sid = source_id.clone();
        let rt = self.engine.runtime_handle().clone();
        rt.spawn_blocking(move || {
            struct StopCleanup {
                svc: Arc<AppServices>,
                sid: String,
            }
            impl Drop for StopCleanup {
                fn drop(&mut self) {
                    if let Ok(mut stops) = self.svc.legacy_migration_stops.lock() {
                        stops.remove(&self.sid);
                    }
                }
            }
            let _cleanup = StopCleanup {
                svc: Arc::clone(&svc),
                sid: sid.clone(),
            };
            let svc_prog = Arc::clone(&svc);
            let sid_prog = sid.clone();
            let res = crate::legacy_import::sweep_source_items_with_progress(
                &svc,
                &scope,
                &sid,
                selected_outpoints.as_deref(),
                &dest,
                Some(stop_flag.as_ref()),
                allow_main_wallet_fee_funding,
                move |p| {
                    if let Ok(mut jobs) = svc_prog.legacy_migration_jobs.lock() {
                        if let Some(job) = jobs.get_mut(&sid_prog) {
                            job.detail = p.message;
                            job.swept_items = p.swept_items;
                            if p.total_items > 0 {
                                job.total_items = p.total_items;
                            }
                            job.txs_sent = p.txs_sent;
                            job.percent = p.percent;
                            job.phase = "running".to_string();
                            job.updated_at_ms = now_ms();
                        }
                    }
                    svc_prog.bump_patch();
                },
            );
            drop(_cleanup);
            let pending_after = crate::legacy_import::get_source_for_account(&svc, &scope, &sid)
                .map(|s| s.pending_sweep_item_count())
                .unwrap_or(0);
            if let Ok(mut jobs) = svc.legacy_migration_jobs.lock() {
                if let Some(job) = jobs.get_mut(&sid) {
                    job.pending_retry_items = pending_after;
                    job.updated_at_ms = now_ms();
                    match res {
                        Ok(outcome) => {
                            job.swept_items = outcome.swept_items;
                            job.txs_sent = outcome.txs_sent;
                            let skip_note = if outcome.skipped_unspendable > 0 {
                                format!(", {} skipped", outcome.skipped_unspendable)
                            } else {
                                String::new()
                            };
                            if outcome.paused {
                                job.phase = "paused".to_string();
                                job.detail = outcome.note.unwrap_or_else(|| {
                                    format!(
                                        "Paused after {} item(s) in {} tx(s) ({} remaining{skip_note})",
                                        outcome.swept_items, outcome.txs_sent, outcome.remaining_items
                                    )
                                });
                            } else {
                                job.phase = "done".to_string();
                                job.percent = Some(100);
                                job.detail = format!(
                                    "Imported {} item(s) in {} tx(s){skip_note}",
                                    outcome.swept_items, outcome.txs_sent
                                );
                            }
                        }
                        Err(err) => {
                            job.phase = if pending_after > 0 {
                                "paused".to_string()
                            } else {
                                "error".to_string()
                            };
                            job.detail = err;
                        }
                    }
                }
            }
            svc.bump_patch();
        });
        Ok(())
    }

    // ── Wallet Health — UTXO Heal (`src/wallet/utxoHealFromHistory.ts`) ──

    async fn heal_wallet_utxos_core(&self, inbox_ingested: usize, notices_flushed: usize) -> Result<String, String> {
        let summary = self
            .current_session_summary()
            .ok_or_else(|| "Unlock the wallet first.".to_string())?;
        if let Some(refusal) = self.active_account_spend_refusal() {
            return Err(refusal);
        }
        let balance_before = self
            .engine
            .read_balance(&summary.account_id, summary.generation)
            .await
            .ok()
            .map(|b| b.spendable_sats)
            .unwrap_or(0);
        // 1. Ensure any ToolboxDb UTXOs are mirrored into AccountStore.
        let _ = self.export_live_brc38_json_async().await;
        // 2. Archive a fresh local BRC-39 snapshot before healing.
        let _ = self.create_brc39_backup_bytes_async().await;
        // 3. Ingest any local same-vault pending BRC-29 notices addressed to this account.
        let local_brc29 = crate::messagebox::ingest_same_vault_pending_brc29_notices_with_options(self, true).await;
        // 4. Sync headers, release expired reservations, drain broadcast outbox, settle proofs,
        //    and scan root + rotating BSV receive addresses.
        let tip = self
            .engine
            .sync_headers(&summary.account_id, summary.generation)
            .await
            .map_err(|e| e.to_string())?;
        let lane2 = self
            .engine
            .run_proof_poll(&summary.account_id, summary.generation)
            .await
            .map_err(|e| e.to_string())?;
        let (rot_ingested, _) = self.scan_bsv_receive_addresses_async().await;
        // 5. Reconcile active local UTXOs against chain spent status (broader pass than background sync).
        let spent_reconciled = self
            .engine
            .probe_and_reconcile_spent_utxos(&summary.account_id, summary.generation, 256)
            .await
            .unwrap_or(0);
        // 6. Verify BRC-150 provenance on held collectables.
        let proven = self
            .engine
            .run_brc150_pass(&summary.account_id, summary.generation, 10)
            .await
            .unwrap_or(0);
        // 7. Best-effort custody & notice journal sync when cloud history backup is enabled.
        if let (Some(base), Some(root)) = (
            crate::native_services::resolved_history_base_url(self),
            self.active_root_secret(),
        ) {
            let _ = crate::native_services::sync_custody_journal_with_base(
                self,
                &base,
                &summary.chain,
                &root,
                &summary.identity_key,
            )
            .await;
            let _ = crate::native_services::sync_notice_journal_with_base(
                self,
                &base,
                &summary.chain,
                &root,
                &summary.identity_key,
            )
            .await;
        }
        if let Ok(bal) = self
            .engine
            .read_balance(&summary.account_id, summary.generation)
            .await
        {
            self.persist_last_trusted_balance(&summary, bal.displayed_sats);
        }
        // Never let full chain sync mark an account Ready while history hydration is unresolved.
        if self
            .engine
            .has_wallet_state(&summary.account_id, summary.generation)
            .unwrap_or(false)
            && self
                .account_hydration_record(&summary.account_id)
                .is_some_and(|r| matches!(r.state, AccountHydrationState::CatchingUp))
        {
            self.mark_account_hydrated(&summary.account_id);
        }
        self.mark_history_backup_dirty();
        self.notify_snapshot_changed();
        let snap = self.read_snapshot();
        let recovered_sats = snap.balance.spendable_sats.saturating_sub(balance_before);
        let total_brc29 = inbox_ingested.saturating_add(local_brc29);
        let total_addr_ingested = lane2.address_utxos_ingested.saturating_add(rot_ingested);
        let mut details: Vec<String> = Vec::new();
        if recovered_sats > 0 {
            details.push(format!("+{recovered_sats} sats recovered"));
        }
        if total_brc29 > 0 {
            details.push(format!("{total_brc29} payment notice(s) received"));
        }
        if notices_flushed > 0 {
            details.push(format!("{notices_flushed} outbound notice(s) delivered"));
        }
        if total_addr_ingested > 0 {
            details.push(format!("{total_addr_ingested} address UTXO(s) imported"));
        }
        if spent_reconciled > 0 {
            details.push(format!("{spent_reconciled} spent UTXO(s) reconciled"));
        }
        let base_line = format!(
            "{} spendable UTXO(s) ({} sats) · {} item(s) verified",
            snap.balance.spendable_utxo_count,
            snap.balance.spendable_sats,
            snap.balance.item_count
        );
        let summary_text = if details.is_empty() {
            base_line
        } else {
            format!("{} · {base_line}", details.join(", "))
        };
        if recovered_sats > 0 || total_brc29 > 0 || total_addr_ingested > 0 || spent_reconciled > 0 {
            self.record_app_activity(
                &summary,
                serde_json::json!({
                    "id": format!("utxo-heal:{}", now_ms()),
                    "kind": "event",
                    "method": "utxo-heal",
                    "sats": recovered_sats as i64,
                    "status": "complete",
                    "description": summary_text,
                    "at": now_ms(),
                }),
            );
        }
        self.host_log.append(
            "info",
            "utxo-heal",
            &format!(
                "healed account #{}: {} spendable UTXOs ({} sats), {} items (tip={}, proofs={}, brc29={}, flushed={}, addr={}, spent={}, brc150={proven})",
                summary.account_index,
                snap.balance.spendable_utxo_count,
                snap.balance.spendable_sats,
                snap.balance.item_count,
                tip.map(|h| h.to_string()).unwrap_or_else(|| "offline".into()),
                lane2.proofs_settled,
                total_brc29,
                notices_flushed,
                total_addr_ingested,
                spent_reconciled
            ),
        );
        Ok(summary_text)
    }

    /// Async full UTXO heal: flushes pending outbound BRC-29 notices across locally held
    /// vault accounts, ingests same-vault & remote BRC-29/BNT inboxes, scans root and
    /// rotating BSV receive addresses, settles proofs, and reconciles active UTXOs.
    pub async fn heal_wallet_utxos_async(self: &Arc<Self>) -> Result<String, String> {
        let _ = self
            .current_session_summary()
            .ok_or_else(|| "Unlock the wallet first.".to_string())?;
        if let Some(refusal) = self.active_account_spend_refusal() {
            return Err(refusal);
        }
        let notices_flushed = if !self.is_network_disabled() {
            crate::messagebox::flush_pending_brc29_payment_notices(self).await
        } else {
            0
        };
        let inbox_brc29 = crate::messagebox::poll_active_account_brc29_inbox(self).await;
        let inbox_bnt = if !self.is_network_disabled() {
            crate::messagebox::poll_active_account_bnt_inbox(self).await
        } else {
            0
        };
        self.heal_wallet_utxos_core(inbox_brc29.saturating_add(inbox_bnt), notices_flushed)
            .await
    }

    pub fn heal_wallet_utxos(&self) -> Result<String, String> {
        self.engine.block_on(self.heal_wallet_utxos_core(0, 0))
    }

    // ── Wipe Wallet & History Gate (`src/wallet/wipeWallet.ts`, `wipeHistoryGate.ts`) ──

    /// Verify that a `.brc39` backup payload decrypts cleanly with the active account's key
    /// and parses as a valid BRC-38 JSON payload (HC-S31-03, HC-S32-01).
    pub fn verify_brc39_backup_decryptable(&self, bytes: &[u8]) -> Result<(), String> {
        let root_key = self
            .active_account_root_key_hex()
            .ok_or_else(|| "Unlock the wallet to verify history backup.".to_string())?;
        let secret = history_crypto_secret(&root_key)?;
        let decrypted = self
            .engine
            .block_on(self.engine.decrypt_brc39_async(bytes.to_vec(), secret))
            .map_err(|e| format!("Backup snapshot failed decrypt verification: {e}"))?;
        let parsed: Value = serde_json::from_str(&decrypted)
            .map_err(|e| format!("Backup snapshot payload is not valid JSON: {e}"))?;
        if parsed.get("tables").and_then(Value::as_object).is_none() {
            return Err("Backup snapshot payload missing BRC-38 tables.".into());
        }
        Ok(())
    }

    /// Prepare a fresh, cryptographically verified wipe history gate (HC-S31-03, HC-S32-01).
    /// Fails closed on any backup creation, archive persistence, or decrypt verification error.
    pub fn prepare_verified_wipe_gate(
        &self,
    ) -> Result<handcash_machines::wipe::WipeHistoryGate, String> {
        let summary = self
            .current_session_summary()
            .ok_or_else(|| "Unlock the wallet to sync history first.".to_string())?;
        let snap = self.read_snapshot();
        let local_empty = snap.balance.spendable_sats == 0
            && snap.balance.item_count == 0
            && snap.activity.is_empty();
        if local_empty {
            return Ok(handcash_machines::wipe::WipeHistoryGate {
                kind: handcash_machines::wipe::WipeHistoryGateKind::NothingToLose,
                checked_at: now_ms() as u64,
            });
        }
        let bytes = self
            .create_brc39_backup_bytes()
            .map_err(|e| format!("History didn’t sync: {e}"))?;
        self.verify_brc39_backup_decryptable(&bytes)
            .map_err(|e| format!("History didn’t sync: {e}"))?;
        let latest = self
            .brc39_archive
            .list_identity(&summary.identity_key)
            .into_iter()
            .next()
            .ok_or_else(|| "History didn’t sync: local archive snapshot missing.".to_string())?;
        let archived = self
            .brc39_archive
            .read_snapshot(&summary.identity_key, &latest.id)
            .map_err(|e| format!("History didn’t sync: could not read archive snapshot: {e}"))?;
        let archived_b64 = archived
            .get("bytesBase64")
            .and_then(Value::as_str)
            .ok_or_else(|| "History didn’t sync: archive snapshot missing payload.".to_string())?;
        let archived_bytes = base64::engine::general_purpose::STANDARD
            .decode(archived_b64)
            .map_err(|e| format!("History didn’t sync: corrupt archive snapshot: {e}"))?;
        self.verify_brc39_backup_decryptable(&archived_bytes)
            .map_err(|e| format!("History didn’t sync: {e}"))?;
        Ok(handcash_machines::wipe::WipeHistoryGate {
            kind: handcash_machines::wipe::WipeHistoryGateKind::Synced,
            checked_at: now_ms() as u64,
        })
    }

    /// Check whether local wallet history is safely backed up before wiping.
    /// Requires either empty local state or a freshly verified decryptable local BRC-39 snapshot (HC-S31-03, HC-S32-01).
    pub fn check_wipe_history_gate(&self) -> Result<&'static str, String> {
        let gate = self.prepare_verified_wipe_gate()?;
        match gate.kind {
            handcash_machines::wipe::WipeHistoryGateKind::NothingToLose => Ok("nothing-to-lose"),
            _ => Ok("synced"),
        }
    }

    /// Factory-reset local wallet with explicit fresh wipe gate and recovery-phrase acknowledgement
    /// (HC-S31-03, HC-S32-01, HC-S41-02).
    pub fn wipe_all_wallet_data_with_gate(
        &self,
        password: Option<&str>,
        gate: Option<&handcash_machines::wipe::WipeHistoryGate>,
        recovery_acknowledged: bool,
    ) -> Result<(), String> {
        if !recovery_acknowledged {
            return Err(
                "Confirm that you have saved your recovery phrase or key slices before wiping this device."
                    .into(),
            );
        }
        let now = now_ms() as u64;
        handcash_machines::wipe::assert_wipe_gate_fresh(gate, now)
            .map_err(|e| e.to_string())?;
        let gate = gate.expect("assert_wipe_gate_fresh guarantees Some");

        let open_secret = if self.is_no_device_lock() {
            self.open_unlock_secret()
        } else {
            None
        };
        if let Some(pw) = password.filter(|s| !s.is_empty()) {
            if pw.len() < 8 {
                return Err("Password must be at least 8 characters".into());
            }
            self.verify_password(pw)?;
        } else if let Some(ref open) = open_secret {
            self.verify_password(open)?;
        } else {
            return Err("Confirm your HandCash password before wiping this device.".into());
        }

        if !matches!(
            gate.kind,
            handcash_machines::wipe::WipeHistoryGateKind::NothingToLose
                | handcash_machines::wipe::WipeHistoryGateKind::Overridden
        ) {
            let bytes = self
                .create_brc39_backup_bytes()
                .map_err(|e| format!("Refused to wipe: backup snapshot failed ({e})"))?;
            self.verify_brc39_backup_decryptable(&bytes)
                .map_err(|e| format!("Refused to wipe: backup snapshot could not be verified ({e})"))?;
        }

        self.lock();
        self.brc100.reset_brc185_continuity();
        let _ = std::fs::remove_dir_all(self.user_data_dir.join("engine-accounts"));
        let _ = std::fs::remove_dir_all(self.user_data_dir.join("toolbox-sqlite"));
        self.durable.wipe_all();
        self.host_log
            .append("info", "wipe", "wiped local wallet data (brc39-archive preserved)");
        Ok(())
    }

    /// Factory-reset local wallet: verifies unlock factor, recovery backup confirmation,
    /// fresh verified BRC-39 backup snapshot (failing closed on error), and wipes local data.
    pub fn wipe_all_wallet_data(&self, password: Option<&str>) -> Result<(), String> {
        let recovery_acked = self.is_keys_backup_confirmed();
        let gate = self.prepare_verified_wipe_gate()?;
        self.wipe_all_wallet_data_with_gate(password, Some(&gate), recovery_acked)
    }

    // ── Multi-Device Roster, Device Backup & Sign-in Email (`deviceWallets.ts`, `deviceSignin`) ──

    pub fn get_or_create_device_id(&self) -> String {
        if let Some(existing) = self
            .durable
            .get(DEVICE_ID_STORAGE_KEY)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            return existing;
        }
        let id = format!("dev-{:x}", now_ms());
        let _ = self.durable.set(DEVICE_ID_STORAGE_KEY, &id, false);
        id
    }

    pub fn local_device_label() -> &'static str {
        crate::platform::local_device_label()
    }

    pub fn list_peer_devices(&self) -> Vec<DeviceWalletRow> {
        let Some(raw) = self.durable.get(DEVICE_WALLETS_STORAGE_KEY) else {
            return Vec::new();
        };
        let Ok(list) = serde_json::from_str::<Vec<DeviceWalletRow>>(&raw) else {
            return Vec::new();
        };
        let local_id = self.get_or_create_device_id();
        list.into_iter()
            .filter(|d| !d.is_local && d.device_id != local_id)
            .collect()
    }

    pub fn build_local_pair_qr_json(&self) -> Option<String> {
        let sum = self.current_session_summary()?;
        let device_id = self.get_or_create_device_id();
        let platform = crate::platform::PLATFORM;
        let label = crate::platform::short_device_label();
        let bridge = self.brc100.status_snapshot();
        let peer_base_url = bridge
            .get("devicePeerLanUrls")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_str);
        Some(
            serde_json::json!({
                "v": 3,
                "minVersion": 1,
                "identityKey": sum.identity_key,
                "address": sum.address,
                "deviceId": device_id,
                "label": label,
                "platform": platform,
                "peerBaseUrl": peer_base_url,
            })
            .to_string(),
        )
    }

    pub fn link_peer_from_json(&self, raw: &str) -> Result<DeviceWalletRow, String> {
        let sum = self
            .current_session_summary()
            .ok_or_else(|| "Unlock this wallet first.".to_string())?;
        let v: Value = serde_json::from_str(raw.trim())
            .map_err(|_| "Pair code must be a HandCash device QR JSON.".to_string())?;
        let ver = v.get("v").and_then(Value::as_u64).unwrap_or(0);
        let min_req = v
            .get("minVersion")
            .or_else(|| v.get("minProtocolVersion"))
            .and_then(Value::as_u64);
        crate::native_services::check_version_compat(1, 3, ver, min_req)
            .map_err(|e| e.message("device pairing"))?;
        let ik = v
            .get("identityKey")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| s.len() == 66 && (s.starts_with("02") || s.starts_with("03")))
            .ok_or_else(|| "Pair payload identity key is invalid.".to_string())?
            .to_string();
        let device_id = v
            .get("deviceId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Pair payload missing deviceId.".to_string())?
            .to_string();
        if device_id == self.get_or_create_device_id() {
            return Err("That is this device.".into());
        }
        let label = v
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Device")
            .trim_start_matches("This ")
            .to_string();
        let platform = v
            .get("platform")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        let address = v
            .get("address")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let same_identity = ik.eq_ignore_ascii_case(&sum.identity_key);
        let row = DeviceWalletRow {
            device_id: device_id.clone(),
            label,
            platform,
            peer_base_url: v
                .get("peerBaseUrl")
                .and_then(Value::as_str)
                .map(ToString::to_string),
            is_local: false,
            identity_key: ik,
            address,
            last_seen_at: Some(now_ms()),
            online: false,
            linked_at: Some(now_ms()),
            link_mode: if same_identity {
                "linked".into()
            } else {
                "backup-only".into()
            },
        };
        let _ = self.durable.update_json::<Vec<DeviceWalletRow>, _, _>(
            DEVICE_WALLETS_STORAGE_KEY,
            Vec::new,
            |peers| {
                peers.retain(|p| p.device_id != device_id);
                peers.push(row.clone());
                Ok(())
            },
        );
        self.schedule_account_metadata_sync();
        Ok(row)
    }

    pub fn remove_peer_device(&self, device_id: &str) {
        let id = device_id.trim().to_string();
        let _ = self.durable.update_json::<Vec<DeviceWalletRow>, _, _>(
            DEVICE_WALLETS_STORAGE_KEY,
            Vec::new,
            |peers| {
                peers.retain(|p| p.device_id != id);
                Ok(())
            },
        );
        if !id.is_empty() {
            let now = now_ms();
            let _ = self.durable.update_json::<std::collections::BTreeMap<String, i64>, _, _>(
                REVOKED_DEVICES_STORAGE_KEY,
                std::collections::BTreeMap::new,
                |revoked| {
                    revoked.insert(id.clone(), now);
                    while revoked.len() > MAX_REVOKED_DEVICES {
                        let oldest = revoked
                            .iter()
                            .min_by_key(|(_, ts)| **ts)
                            .map(|(k, _)| k.clone());
                        let Some(k) = oldest else { break; };
                        revoked.remove(&k);
                    }
                    Ok(())
                },
            );
            self.schedule_account_metadata_sync();
        }
    }

    pub fn is_device_revoked(&self, device_id: &str) -> bool {
        let id = device_id.trim();
        if id.is_empty() {
            return false;
        }
        self.durable
            .get(REVOKED_DEVICES_STORAGE_KEY)
            .and_then(|s| serde_json::from_str::<std::collections::BTreeMap<String, i64>>(&s).ok())
            .is_some_and(|revoked| revoked.contains_key(id))
    }

    // ── Identity Cards, Public Identities, Notes, Messages & Developer Keys ──

    /// Return the currently selected wallet summary for UI & BRC-100 routing:
    /// the viewed account (when viewing a wallet held on another device) if any,
    /// otherwise the active signing session summary.
    pub fn active_display_session_summary(&self) -> Option<SessionSummary> {
        if let Some(viewed_idx) = self.persisted_viewed_account_index() {
            if let Some(viewed) = self.view_account_summary(viewed_idx) {
                return Some(viewed);
            }
        }
        self.current_session_summary()
    }

    /// Extract a normalized handle name from an IPT handle item label such as
    /// `"$brandonc identity key"`, `"$brandonc 3D Handle IPT"`, or `"$brandonc"`.
    fn parse_handle_from_ipt_item_name(name: &str) -> Option<String> {
        let trimmed = name.trim();
        let rest = trimmed.strip_prefix('$')?;
        let token = rest.split_whitespace().next()?.trim();
        let clean = handcash_engine::handle_market::normalize_handle_name(token);
        if clean.len() >= 2 && handcash_engine::handle_market::is_valid_handle(&clean) {
            Some(clean)
        } else {
            None
        }
    }

    pub(crate) fn invalidate_claimed_handles_cache(&self) {
        if let Ok(mut cache) = self.claimed_handles_cache.lock() {
            cache.clear();
        }
    }

    fn claimed_handle_durable_keys(
        chain: &str,
        account_index: u32,
        identity_key: &str,
        ik_lower: &str,
    ) -> (String, Vec<(String, bool)>, Vec<String>, String) {
        let multi_key = format!(
            "handcash.brc169.claimedHandles.v1:wallet:{chain}:{account_index}:{ik_lower}"
        );
        let mut legacy_keys: Vec<(String, bool)> = Vec::with_capacity(7);
        let mut push_legacy = |key: String, allow_missing_ik: bool| {
            if let Some(existing) = legacy_keys.iter_mut().find(|(k, _)| k == &key) {
                existing.1 |= allow_missing_ik;
            } else {
                legacy_keys.push((key, allow_missing_ik));
            }
        };
        push_legacy(
            format!("handcash.brc169.claimedHandle.v1:wallet:{chain}:{account_index}:{ik_lower}"),
            true,
        );
        push_legacy(
            format!("handcash.brc100.claimedHandle:wallet:{chain}:{account_index}:{ik_lower}"),
            true,
        );
        push_legacy(
            format!("handcash.brc100.claimedHandle:wallet:{chain}:{account_index}:{identity_key}"),
            true,
        );
        push_legacy(format!("handcash.cloudHandle.v1:{ik_lower}"), true);
        push_legacy(format!("handcash.cloudHandle.v1:{identity_key}"), true);
        push_legacy(format!("handcash.brc100.claimedHandle:{identity_key}"), true);
        push_legacy("handcash.cloudHandle.v1".to_string(), account_index == 0);

        let mut act_keys: Vec<String> = Vec::with_capacity(3);
        for key in [
            crate::account_metadata::account_scoped_key(
                APP_ACTIVITY_STORAGE_KEY,
                chain,
                account_index,
                identity_key,
            ),
            format!("{APP_ACTIVITY_STORAGE_KEY}:{chain}:{identity_key}"),
            format!("{APP_ACTIVITY_STORAGE_KEY}:{chain}:{ik_lower}"),
        ] {
            if !act_keys.contains(&key) {
                act_keys.push(key);
            }
        }
        let cert_key = format!("handcash.brc100.certificates.v1.{ik_lower}");
        (multi_key, legacy_keys, act_keys, cert_key)
    }

    /// Return all claimed / owned handles for `(chain, account_index, identity_key)`,
    /// aggregating the multi-handle store, legacy single-slot records, durable
    /// `handle-ipt:*` activity rows, held `iptnft` outputs, and held BRC-169
    /// handle certificates so previously overwritten IPT handles re-surface.
    pub fn claimed_handles_for(
        &self,
        chain: &str,
        account_index: u32,
        identity_key: &str,
    ) -> Vec<crate::brc100_native::ClaimedHandleState> {
        use crate::brc100_native::{ClaimedHandleIpt, ClaimedHandleState, BRC169_HANDLE_CERT_TYPE, HOME_HANDLE_DOMAIN};
        let ik_trim = identity_key.trim();
        let ik_lower = ik_trim.to_ascii_lowercase();
        let (multi_key, legacy_keys, act_keys, cert_key) =
            Self::claimed_handle_durable_keys(chain, account_index, identity_key, &ik_lower);
        let mut durable_fps = Vec::with_capacity(2 + legacy_keys.len() + act_keys.len());
        durable_fps.push(self.durable.file_fingerprint(&multi_key));
        for (key, _) in &legacy_keys {
            durable_fps.push(self.durable.file_fingerprint(key));
        }
        for key in &act_keys {
            durable_fps.push(self.durable.file_fingerprint(key));
        }
        durable_fps.push(self.durable.file_fingerprint(&cert_key));

        let active_engine = self
            .current_session_summary()
            .filter(|s| s.chain == chain && s.identity_key.eq_ignore_ascii_case(&ik_lower))
            .map(|s| (s.account_id, s.generation));
        let patch_seq = *self.patch_tx.borrow();
        let cache_key = (chain.to_string(), account_index, identity_key.to_string());

        if let Ok(cache) = self.claimed_handles_cache.lock() {
            if let Some(entry) = cache.get(&cache_key) {
                if entry.durable_fps == durable_fps
                    && entry.active_engine == active_engine
                    && entry.patch_seq == patch_seq
                    && entry.computed_at.elapsed() < CLAIMED_HANDLES_CACHE_TTL
                {
                    return entry.handles.clone();
                }
            }
        }

        #[cfg(test)]
        self.claimed_handles_computes
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

        let mut by_handle: std::collections::BTreeMap<String, ClaimedHandleState> =
            std::collections::BTreeMap::new();

        let mut merge_state = |incoming: ClaimedHandleState| {
            let norm = incoming
                .handle
                .trim()
                .trim_start_matches(['$', '@'])
                .to_ascii_lowercase();
            if norm.is_empty() {
                return;
            }
            let mut item = incoming;
            item.handle = norm.clone();
            if item.display.trim().is_empty() {
                item.display = format!("@{norm}@{HOME_HANDLE_DOMAIN}");
            }
            match by_handle.get_mut(&norm) {
                None => {
                    by_handle.insert(norm, item);
                }
                Some(existing) => {
                    if item.claimed_at > existing.claimed_at {
                        existing.claimed_at = item.claimed_at;
                        if !item.display.trim().is_empty() {
                            existing.display = item.display;
                        }
                    }
                    if existing.certificate.is_none() && item.certificate.is_some() {
                        existing.certificate = item.certificate;
                    }
                    if existing.ipt.is_none() && item.ipt.is_some() {
                        existing.ipt = item.ipt;
                    }
                }
            }
        };

        let parse_record = |v: &Value, allow_missing_ik: bool| -> Option<ClaimedHandleState> {
            let obj = v.as_object()?;
            let matches_ik = match obj.get("identityKey").and_then(Value::as_str) {
                Some(s) if !s.trim().is_empty() => s.trim().eq_ignore_ascii_case(&ik_lower),
                _ => allow_missing_ik,
            };
            if !matches_ik {
                return None;
            }
            let raw_h = obj
                .get("handle")
                .or_else(|| obj.get("display"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())?;
            let handle = if let Some(rest) = raw_h.strip_prefix('@') {
                rest.split('@').next().unwrap_or(rest)
            } else {
                raw_h.trim_start_matches('$')
            }
            .trim()
            .to_ascii_lowercase();
            if handle.is_empty() {
                return None;
            }
            let display = obj
                .get("display")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("@{handle}@{HOME_HANDLE_DOMAIN}"));
            let claimed_at = obj.get("claimedAt").and_then(Value::as_i64).unwrap_or(0);
            let certificate = obj.get("certificate").filter(|c| c.is_object()).cloned();
            let ipt = crate::brc100_native::parse_claimed_handle_ipt(v, &handle, &ik_lower);
            Some(ClaimedHandleState {
                handle,
                display,
                identity_key: ik_lower.clone(),
                claimed_at,
                certificate,
                ipt,
            })
        };

        // 1. Multi-handle durable store (`handcash.brc169.claimedHandles.v1`).
        let mut explicit_handles: HashSet<String> = HashSet::new();
        if let Some(raw) = self.durable.get(&multi_key) {
            if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&raw) {
                for entry in &arr {
                    if let Some(st) = parse_record(entry, true) {
                        explicit_handles.insert(st.handle.clone());
                        merge_state(st);
                    }
                }
            }
        }

        // 2. Legacy single-slot keys (backwards compatibility, deduplicated).
        for (key, allow_missing_ik) in &legacy_keys {
            if let Some(raw) = self.durable.get(key) {
                if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                    if let Some(st) = parse_record(&v, *allow_missing_ik) {
                        explicit_handles.insert(st.handle.clone());
                        merge_state(st);
                    }
                }
            }
        }

        // 3. Re-surface previously owned/overwritten IPT handles from durable `handle-ipt:*` activity rows.
        for act_key in &act_keys {
            if let Some(raw) = self.durable.get(act_key) {
                if let Ok(rows) = serde_json::from_str::<Vec<Value>>(&raw) {
                    for row in rows {
                        let is_handle_ipt = row
                            .get("id")
                            .and_then(Value::as_str)
                            .is_some_and(|id| id.starts_with("handle-ipt:"));
                        if !is_handle_ipt {
                            continue;
                        }
                        let Some(item_obj) = row.get("item").and_then(Value::as_object) else {
                            continue;
                        };
                        let Some(name) = item_obj.get("name").and_then(Value::as_str) else {
                            continue;
                        };
                        let Some(handle) = Self::parse_handle_from_ipt_item_name(name) else {
                            continue;
                        };
                        if explicit_handles.contains(&handle) {
                            continue;
                        }
                        let asset_id = item_obj
                            .get("origin")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string);
                        let outpoint = item_obj
                            .get("outpoint")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string);
                        let ipt = match (asset_id, outpoint) {
                            (Some(asset_id), Some(outpoint)) => Some(ClaimedHandleIpt {
                                asset_id,
                                outpoint,
                                txid: row
                                    .get("txid")
                                    .and_then(Value::as_str)
                                    .map(|s| s.trim().to_ascii_lowercase())
                                    .filter(|s| !s.is_empty()),
                                deploy_outpoint: None,
                                beacon_outpoint: None,
                                issuer_identity_key: row
                                    .get("from")
                                    .and_then(Value::as_str)
                                    .map(|s| s.trim().to_ascii_lowercase())
                                    .filter(|s| !s.is_empty()),
                                fee_mode: None,
                            }),
                            _ => None,
                        };
                        let claimed_at = row.get("at").and_then(Value::as_i64).unwrap_or(0);
                        merge_state(ClaimedHandleState {
                            display: format!("@{handle}@{HOME_HANDLE_DOMAIN}"),
                            handle,
                            identity_key: ik_lower.clone(),
                            claimed_at,
                            certificate: None,
                            ipt,
                        });
                    }
                }
            }
        }

        // 4. Re-surface live held `iptnft` handle outputs directly from the active account's
        //    indexed `iptnft` basket (fast read-only WAL query; never call `read_snapshot()`
        //    or Tokio `block_on` here so UI renders stay instant and async handlers never panic).
        let mut engine_read_ok = true;
        if let Some((ref account_id, generation)) = active_engine {
            match self.engine.read_items_page_sync(account_id, generation, "iptnft", 50) {
                Ok(page) => {
                    for item in &page.items {
                        let Some(handle) = Self::parse_handle_from_ipt_item_name(&item.name) else {
                            continue;
                        };
                        let txid = item
                            .outpoint
                            .split('_')
                            .next()
                            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                            .map(|s| s.to_ascii_lowercase());
                        merge_state(ClaimedHandleState {
                            display: format!("@{handle}@{HOME_HANDLE_DOMAIN}"),
                            handle,
                            identity_key: ik_lower.clone(),
                            claimed_at: item.sort_key,
                            certificate: None,
                            ipt: Some(ClaimedHandleIpt {
                                asset_id: item.origin_outpoint.clone(),
                                outpoint: item.outpoint.clone(),
                                txid,
                                deploy_outpoint: None,
                                beacon_outpoint: None,
                                issuer_identity_key: item
                                    .issuer_key
                                    .as_deref()
                                    .map(|s| s.trim().to_ascii_lowercase())
                                    .filter(|s| !s.is_empty()),
                                fee_mode: None,
                            }),
                        });
                    }
                }
                Err(_) => {
                    engine_read_ok = false;
                }
            }
        }

        // 5. Re-surface any held BRC-169 handle certificates with readable handle fields.
        if let Some(raw) = self.durable.get(&cert_key) {
            if let Ok(certs) = serde_json::from_str::<Vec<Value>>(&raw) {
                for cert in certs {
                    if cert.get("type").and_then(Value::as_str) != Some(BRC169_HANDLE_CERT_TYPE) {
                        continue;
                    }
                    let subj_ok = cert
                        .get("subject")
                        .and_then(Value::as_str)
                        .is_some_and(|s| s.eq_ignore_ascii_case(&ik_lower));
                    if !subj_ok {
                        continue;
                    }
                    if let Some(raw_h) = cert
                        .get("fields")
                        .and_then(|f| f.get("handle"))
                        .and_then(Value::as_str)
                    {
                        let clean = handcash_engine::handle_market::normalize_handle_name(raw_h);
                        if clean.len() >= 2 && handcash_engine::handle_market::is_valid_handle(&clean) {
                            merge_state(ClaimedHandleState {
                                display: format!("@{clean}@{HOME_HANDLE_DOMAIN}"),
                                handle: clean,
                                identity_key: ik_lower.clone(),
                                claimed_at: 0,
                                certificate: Some(cert),
                                ipt: None,
                            });
                        }
                    }
                }
            }
        }

        let mut out: Vec<ClaimedHandleState> = by_handle.into_values().collect();
        out.sort_by(|a, b| b.claimed_at.cmp(&a.claimed_at).then_with(|| a.handle.cmp(&b.handle)));
        if engine_read_ok {
            if let Ok(mut cache) = self.claimed_handles_cache.lock() {
                insert_bounded(
                    &mut cache,
                    MAX_CLAIMED_HANDLES_CACHE_ENTRIES,
                    cache_key,
                    ClaimedHandlesCacheEntry {
                        durable_fps,
                        active_engine,
                        patch_seq,
                        computed_at: std::time::Instant::now(),
                        handles: out.clone(),
                    },
                );
            }
        }
        out
    }

    /// Fully qualified claimed handle (`claimed.display`, e.g. `@h@domain`) — the pay
    /// address `WalletAccountMenu` copies. `None` when no handle is claimed.
    pub fn claimed_handle_display_for(
        &self,
        chain: &str,
        account_index: u32,
        identity_key: &str,
    ) -> Option<String> {
        self.claimed_handles_for(chain, account_index, identity_key)
            .into_iter()
            .next()
            .map(|h| h.display)
    }

    pub fn claimed_handle_for(
        &self,
        chain: &str,
        account_index: u32,
        identity_key: &str,
    ) -> Option<String> {
        self.claimed_handles_for(chain, account_index, identity_key)
            .into_iter()
            .next()
            .map(|h| format!("${}", h.handle))
    }

    pub fn claimed_handle_ipt_for(
        &self,
        chain: &str,
        account_index: u32,
        identity_key: &str,
    ) -> Option<crate::brc100_native::ClaimedHandleIpt> {
        self.claimed_handles_for(chain, account_index, identity_key)
            .into_iter()
            .find_map(|h| h.ipt)
    }

    pub fn build_identity_cards(&self, profile: &SessionSummary) -> Vec<IdentityCardItem> {
        let mut cards = vec![IdentityCardItem {
            id: "key".into(),
            kind: "key",
            title: "Identity key".into(),
            groups: key_groups(&profile.identity_key),
            holder: "WALLET KEY".into(),
            identity_key: profile.identity_key.clone(),
            own: true,
            ipt_asset_id: None,
            ipt_outpoint: None,
            handle: None,
            is_default: false,
        }];
        let handles =
            self.claimed_handles_for(&profile.chain, profile.account_index, &profile.identity_key);
        for (idx, h) in handles.into_iter().enumerate() {
            let id = if idx == 0 {
                "own-handle".to_string()
            } else {
                format!("own-handle-{idx}")
            };
            cards.push(IdentityCardItem {
                id,
                kind: "handle",
                title: format!("${}", h.handle),
                groups: key_groups(&profile.identity_key),
                holder: "YOU".into(),
                identity_key: profile.identity_key.clone(),
                own: true,
                ipt_asset_id: h.ipt.as_ref().map(|i| i.asset_id.clone()),
                ipt_outpoint: h.ipt.map(|i| i.outpoint),
                handle: Some(h.handle),
                is_default: idx == 0,
            });
        }
        cards
    }

    fn public_identities_store_key(
        chain: &str,
        account_index: u32,
        identity_key: &str,
    ) -> String {
        format!(
            "handcash.publicIdentities.v1:wallet:{chain}:{account_index}:{}",
            identity_key.trim().to_ascii_lowercase()
        )
    }

    /// Read a verified/stored self-published profile for `identity_key` on `chain`
    /// (`handcash.identityProfiles.v1:{chain}:{identity_key}`).
    pub fn identity_profile_for(
        &self,
        chain: &str,
        identity_key: &str,
    ) -> Option<AccountProfileView> {
        let ik = identity_key.trim().to_ascii_lowercase();
        if ik.is_empty() {
            return None;
        }
        for key in [
            format!("handcash.identityProfiles.v1:{chain}:{ik}"),
            format!("handcash.identityProfiles.v1:{chain}:{identity_key}"),
        ] {
            if let Some(raw) = self.durable.get(&key) {
                if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                    let name = v
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())?
                        .to_string();
                    let description = v
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let image_data_url = v
                        .get("record")
                        .and_then(|r| r.get("image"))
                        .and_then(|img| {
                            let ct = img.get("contentType")?.as_str()?.trim();
                            let b64 = img.get("bytesB64")?.as_str()?.trim();
                            if ct.is_empty() || b64.is_empty() {
                                return None;
                            }
                            Some(format!("data:{ct};base64,{b64}"))
                        })
                        .or_else(|| {
                            v.get("imageDataUrl")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(ToString::to_string)
                        });
                    return Some(AccountProfileView {
                        identity_key: ik,
                        name,
                        description,
                        image_data_url,
                    });
                }
            }
        }
        None
    }

    /// Read the active public profile for a vault sub-account (`WalletAccountMenu` avatar + name).
    pub fn account_profile_for(
        &self,
        chain: &str,
        account_index: u32,
        identity_key: &str,
    ) -> Option<AccountProfileView> {
        // Mirrors TS `presentedRow`: the presented row with a live profile, else the
        // owner row, else any row. `selected` is the issuance signer, not display.
        let trimmed = identity_key.trim();
        if trimmed.is_empty() {
            return None;
        }
        let ik = trimmed.to_ascii_lowercase();
        // TS keys the store by the trimmed (not lowercased) identity key.
        let store = [
            format!("handcash.publicIdentities.v1:wallet:{chain}:{account_index}:{trimmed}"),
            Self::public_identities_store_key(chain, account_index, &ik),
        ]
        .iter()
        .find_map(|key| {
            self.durable
                .get(key)
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        });
        let mut order: Vec<String> = Vec::new();
        let mut push = |k: &str| {
            let k = k.trim();
            if !k.is_empty() && !order.iter().any(|o| o.eq_ignore_ascii_case(k)) {
                order.push(k.to_string());
            }
        };
        if let Some(ref v) = store {
            if let Some(p) = v.get("presented").and_then(Value::as_str) {
                push(p);
            }
            if let Some(o) = v.get("owner").and_then(Value::as_str) {
                push(o);
            }
        }
        push(trimmed);
        // Collect any published BAP IDs keyed by identityKey in the store.
        let mut published_bap: HashMap<String, String> = HashMap::new();
        if let Some(rows) = store
            .as_ref()
            .and_then(|v| v.get("identities"))
            .and_then(Value::as_array)
        {
            for row in rows {
                if let Some(k) = row.get("identityKey").and_then(Value::as_str) {
                    push(k);
                    if let Some(bap_id) = row.get("published").and_then(Value::as_str) {
                        published_bap.insert(k.trim().to_ascii_lowercase(), bap_id.to_string());
                    }
                }
            }
        }
        let bap_to_view = |key: &str, bap: handcash_bitcoin::issuer::VerifiedBapIdentity| {
            AccountProfileView {
                identity_key: key.to_ascii_lowercase(),
                name: bap.name,
                description: bap.description,
                image_data_url: bap.image_data_url,
            }
        };
        for k in &order {
            if let Some(p) = self.identity_profile_for(chain, k) {
                return Some(p);
            }
            let k_lower = k.to_ascii_lowercase();
            if let Some(bap) = published_bap
                .get(&k_lower)
                .and_then(|bid| self.bap_identity_for(chain, bid))
                .or_else(|| self.linked_bap_identity_for_key(chain, &k_lower))
            {
                return Some(bap_to_view(&k_lower, bap));
            }
        }
        // Fallback: check identity cards received from sibling accounts held on other devices.
        let cards_key = format!("handcash.identityCards.v1:{chain}");
        if let Some(link) = self
            .durable
            .get(&cards_key)
            .and_then(|r| serde_json::from_str::<Value>(&r).ok())
            .and_then(|v| v.get("links")?.get(&ik).cloned())
        {
            if let Some(presented_key) = link.get("key").and_then(Value::as_str) {
                if let Some(p) = self.identity_profile_for(chain, presented_key) {
                    return Some(p);
                }
                if let Some(bap) = self.linked_bap_identity_for_key(chain, presented_key) {
                    return Some(bap_to_view(presented_key, bap));
                }
            }
            if let Some(bap_id) = link.get("bapId").and_then(Value::as_str) {
                if let Some(bap) = self.bap_identity_for(chain, bap_id) {
                    return Some(bap_to_view(&ik, bap));
                }
            }
        }
        None
    }

        /// Read and cryptographically verify `handcash.verifiedIssuers.v1` against the pinned HandCash certifier.
    pub fn verified_issuers(&self) -> Vec<VerifiedIssuerEntry> {
        let Some(raw) = self.durable.get(VERIFIED_ISSUERS_KEY) else {
            return Vec::new();
        };
        let Ok(v) = serde_json::from_str::<Value>(&raw) else {
            return Vec::new();
        };
        verify_verified_issuer_list(&v).unwrap_or_default()
    }

    /// Read and verify a stored BAP issuer package (`handcash.issuerIdentities.v1:{chain}:{bap_id}`).
    pub fn bap_identity_for(&self, chain: &str, bap_id: &str) -> Option<VerifiedBapIdentity> {
        let id = normalize_bap_id(bap_id)?;
        let key = format!("handcash.issuerIdentities.v1:{chain}:{id}");
        let raw = self.durable.get(&key)?;
        let digest = sha256(raw.as_bytes());
        if let Ok(cache) = self.bap_identity_cache.lock() {
            if let Some((cached_digest, cached_val)) = cache.get(&key) {
                if *cached_digest == digest {
                    return cached_val.clone();
                }
            }
        }
        let verified = serde_json::from_str::<Value>(&raw)
            .ok()
            .and_then(|v| verify_issuer_identity_package(&v))
            .filter(|v| v.bap_id == id && !v.revoked);
        if let Ok(mut cache) = self.bap_identity_cache.lock() {
            insert_bounded(&mut cache, MAX_BAP_IDENTITY_CACHE_ENTRIES, key, (digest, verified.clone()));
        }
        verified
    }

    /// Find a stored non-revoked BAP identity linked to `identity_key` on `chain`.
    pub fn linked_bap_identity_for_key(&self, chain: &str, identity_key: &str) -> Option<VerifiedBapIdentity> {
        let ik = normalize_issuer_identity_key(identity_key)?;
        let idx_key = format!("handcash.issuerIdentities.v1:{chain}");
        let idx = self
            .durable
            .get(&idx_key)
            .and_then(|r| serde_json::from_str::<Value>(&r).ok())?;
        let entries = idx.get("entries")?.as_array()?;
        for entry in entries {
            let Some(bap_id) = entry.get("bapId").and_then(Value::as_str) else {
                continue;
            };
            if let Some(bap) = self.bap_identity_for(chain, bap_id) {
                if bap.linked_identity_keys.iter().any(|k| k.eq_ignore_ascii_case(&ik)) {
                    return Some(bap);
                }
            }
        }
        None
    }

    /// Resolve a locally controlled wallet identity key's published BAP identity
    /// (`handcash.publicIdentities.v1:wallet:{chain}:{idx}:{owner}`), matching TS `profileForKey`.
    fn published_bap_for_own_key(&self, chain: &str, identity_key: &str) -> Option<VerifiedBapIdentity> {
        let target = normalize_issuer_identity_key(identity_key)?;
        let mut stores: Vec<(u32, String)> = self
            .list_vault_accounts()
            .into_iter()
            .map(|a| (a.index, a.identity_key))
            .collect();
        if let Some(cur) = self.current_session_summary() {
            if !stores.iter().any(|(i, _)| *i == cur.account_index) {
                stores.push((cur.account_index, cur.identity_key));
            }
        }
        for (idx, owner) in stores {
            let trimmed = owner.trim();
            let lower = trimmed.to_ascii_lowercase();
            let store = [
                format!("handcash.publicIdentities.v1:wallet:{chain}:{idx}:{trimmed}"),
                Self::public_identities_store_key(chain, idx, &lower),
            ]
            .into_iter()
            .find_map(|k| {
                self.durable
                    .get(&k)
                    .and_then(|r| serde_json::from_str::<Value>(&r).ok())
            });
            let Some(rows) = store
                .as_ref()
                .and_then(|v| v.get("identities"))
                .and_then(Value::as_array)
            else {
                continue;
            };
            for row in rows {
                let Some(row_ik) = row
                    .get("identityKey")
                    .and_then(Value::as_str)
                    .and_then(normalize_issuer_identity_key)
                else {
                    continue;
                };
                if row_ik == target {
                    if let Some(bid) = row.get("published").and_then(Value::as_str) {
                        if let Some(bap) = self.bap_identity_for(chain, bid) {
                            return Some(bap);
                        }
                    }
                }
            }
        }
        None
    }

    /// Resolve an issuing sub-key belonging to one of this wallet's own `publicIdentities.v1`
    /// stores to its linked core identity-key profile (`presented`, else `owner`), plus any
    /// optional published/linked BAP attestation.
    ///
    /// Strictly requires `identity_key` to be listed inside the wallet's own store so
    /// unrelated third-party keys never inherit the user's profile.
    fn own_linked_identity_for_key(
        &self,
        chain: &str,
        identity_key: &str,
    ) -> Option<(AccountProfileView, Option<VerifiedBapIdentity>)> {
        let target = normalize_issuer_identity_key(identity_key)?;
        let mut stores: Vec<(u32, String)> = self
            .list_vault_accounts()
            .into_iter()
            .map(|a| (a.index, a.identity_key))
            .collect();
        if let Some(cur) = self.current_session_summary() {
            if !stores.iter().any(|(i, _)| *i == cur.account_index) {
                stores.push((cur.account_index, cur.identity_key));
            }
        }
        for (idx, owner) in stores {
            let trimmed = owner.trim();
            let lower = trimmed.to_ascii_lowercase();
            let store = [
                format!("handcash.publicIdentities.v1:wallet:{chain}:{idx}:{trimmed}"),
                Self::public_identities_store_key(chain, idx, &lower),
            ]
            .into_iter()
            .find_map(|k| {
                self.durable
                    .get(&k)
                    .and_then(|r| serde_json::from_str::<Value>(&r).ok())
            });
            let Some(store) = store else {
                continue;
            };
            let owner_ik = normalize_issuer_identity_key(
                store
                    .get("owner")
                    .and_then(Value::as_str)
                    .unwrap_or(trimmed),
            );
            let selected_ik = store
                .get("selected")
                .and_then(Value::as_str)
                .and_then(normalize_issuer_identity_key);
            let presented_ik = store
                .get("presented")
                .and_then(Value::as_str)
                .and_then(normalize_issuer_identity_key);
            let mut belongs = owner_ik.as_deref() == Some(target.as_str())
                || selected_ik.as_deref() == Some(target.as_str())
                || presented_ik.as_deref() == Some(target.as_str());
            let mut published_by_key: HashMap<String, String> = HashMap::new();
            if let Some(rows) = store.get("identities").and_then(Value::as_array) {
                for row in rows {
                    if let Some(row_ik) = row
                        .get("identityKey")
                        .and_then(Value::as_str)
                        .and_then(normalize_issuer_identity_key)
                    {
                        if row_ik == target {
                            belongs = true;
                        }
                        if let Some(bid) = row.get("published").and_then(Value::as_str) {
                            published_by_key.insert(row_ik, bid.to_string());
                        }
                    }
                }
            }
            if !belongs {
                continue;
            }
            let candidates: Vec<String> = [presented_ik, owner_ik]
                .into_iter()
                .flatten()
                .collect();
            for cand in &candidates {
                if let Some(prof) = self.identity_profile_for(chain, cand) {
                    let bap = published_by_key
                        .get(cand)
                        .or_else(|| published_by_key.get(&target))
                        .and_then(|bid| self.bap_identity_for(chain, bid))
                        .or_else(|| self.linked_bap_identity_for_key(chain, cand))
                        .or_else(|| self.linked_bap_identity_for_key(chain, &target));
                    return Some((prof, bap));
                }
            }
        }
        None
    }

    /// Collect `(id, name)` for all known verified profiles and BAP identities on `chain` (for shared-name checks).
    fn known_identity_names(&self, chain: &str) -> Vec<(String, String)> {
        let mut out = Vec::new();
        let mut keyed = HashSet::new();
        let prof_idx = format!("handcash.identityProfiles.v1:{chain}");
        if let Some(entries) = self
            .durable
            .get(&prof_idx)
            .and_then(|r| serde_json::from_str::<Value>(&r).ok())
            .and_then(|v| v.get("entries").and_then(Value::as_array).cloned())
        {
            for e in entries {
                if let Some(ik) = e.get("identityKey").and_then(Value::as_str) {
                    if let Some(p) = self.identity_profile_for(chain, ik) {
                        keyed.insert(p.identity_key.to_ascii_lowercase());
                        out.push((p.identity_key, p.name));
                    }
                }
            }
        }
        let bap_idx = format!("handcash.issuerIdentities.v1:{chain}");
        if let Some(entries) = self
            .durable
            .get(&bap_idx)
            .and_then(|r| serde_json::from_str::<Value>(&r).ok())
            .and_then(|v| v.get("entries").and_then(Value::as_array).cloned())
        {
            for e in entries {
                if let Some(bap_id) = e.get("bapId").and_then(Value::as_str) {
                    if let Some(bap) = self.bap_identity_for(chain, bap_id) {
                        if !bap
                            .linked_identity_keys
                            .iter()
                            .any(|k| keyed.contains(&k.to_ascii_lowercase()))
                        {
                            out.push((bap.bap_id, bap.name));
                        }
                    }
                }
            }
        }
        out
    }

    /// Create a reusable per-batch issuer display resolver that hoists shared durable reads
    /// (`verified_issuers` and `known_identity_names`) once across many items.
    pub fn issuer_display_context<'a>(&'a self, chain: &'a str) -> IssuerDisplayContext<'a> {
        IssuerDisplayContext {
            services: self,
            chain,
            verified_list: None,
            known_names: None,
            cache: HashMap::new(),
        }
    }

    /// Resolve an asset's issuing identity key / BAP ID into its display profile and trust badge.
    pub fn resolve_issuer_display(
        &self,
        chain: &str,
        issuer_key: &str,
        bap_id: Option<&str>,
        issuer_attested: bool,
    ) -> ResolvedIssuerDisplay {
        self.issuer_display_context(chain)
            .resolve(issuer_key, bap_id, issuer_attested)
    }

    /// Resolve `identity_key` via `handcash.identityCards.v1:{chain}` (or legacy per-contact
    /// cards) while preserving whether the presented identity is a `VerifiedBapIdentity` or a
    /// key profile, so trust/shared-name checks use the canonical profile ID instead of
    /// colliding the wallet key against its own BAP ID or presented key.
    fn identity_card_profile_for(
        &self,
        chain: &str,
        identity_key: &str,
    ) -> Option<ResolvedIdentityCard> {
        let ik = identity_key.trim().to_ascii_lowercase();
        if ik.is_empty() {
            return None;
        }
        // Check canonical TS `handcash.identityCards.v1:{chain}` (`{ version: 1, links: { [walletKey]: { key | bapId } } }`).
        let links_key = format!("handcash.identityCards.v1:{chain}");
        if let Some(raw) = self.durable.get(&links_key) {
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                if let Some(link) = v
                    .get("links")
                    .and_then(Value::as_object)
                    .and_then(|m| m.get(&ik).or_else(|| m.get(identity_key.trim())))
                {
                    if let Some(presented_key) = link
                        .get("key")
                        .or_else(|| link.get("presentedKey"))
                        .and_then(Value::as_str)
                    {
                        if let Some(prof) = self.identity_profile_for(chain, presented_key) {
                            let bap = self.linked_bap_identity_for_key(chain, presented_key);
                            return Some(ResolvedIdentityCard::Profile { profile: prof, bap });
                        }
                        if let Some(bap) = self.linked_bap_identity_for_key(chain, presented_key) {
                            return Some(ResolvedIdentityCard::Bap {
                                bap,
                                presented_key: Some(presented_key.to_ascii_lowercase()),
                            });
                        }
                    }
                    if let Some(bap_id) = link.get("bapId").and_then(Value::as_str) {
                        if let Some(bap) = self.bap_identity_for(chain, bap_id) {
                            return Some(ResolvedIdentityCard::Bap {
                                bap,
                                presented_key: None,
                            });
                        }
                    }
                }
            }
        }
        // Check legacy per-contact identityCard entries.
        for key in [
            format!("handcash.identityCards.v1:{chain}:{ik}"),
            format!("handcash.identityCards.v1:{chain}:{identity_key}"),
        ] {
            if let Some(raw) = self.durable.get(&key) {
                if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                    let card = v.get(&ik).unwrap_or(&v);
                    if let Some(name) = card
                        .get("name")
                        .or_else(|| card.get("profile").and_then(|p| p.get("name")))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        let description = card
                            .get("description")
                            .or_else(|| card.get("profile").and_then(|p| p.get("description")))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let image_data_url = card
                            .get("imageDataUrl")
                            .or_else(|| card.get("profile").and_then(|p| p.get("imageDataUrl")))
                            .and_then(Value::as_str)
                            .map(ToString::to_string);
                        return Some(ResolvedIdentityCard::Profile {
                            profile: AccountProfileView {
                                identity_key: ik,
                                name: name.to_string(),
                                description,
                                image_data_url,
                            },
                            bap: None,
                        });
                    }
                }
            }
        }
        None
    }

    /// Read a contact's shared profile (`handcash.identityProfiles`, canonical TS `handcash.identityCards.v1:{chain}` links, or linked BAP).
    pub fn peer_identity_for(
        &self,
        chain: &str,
        identity_key: &str,
    ) -> Option<AccountProfileView> {
        let ik = identity_key.trim().to_ascii_lowercase();
        if ik.is_empty() {
            return None;
        }
        if let Some(prof) = self.identity_profile_for(chain, &ik) {
            return Some(prof);
        }
        if let Some(card) = self.identity_card_profile_for(chain, identity_key) {
            return Some(match card {
                ResolvedIdentityCard::Profile { profile, .. } => profile,
                ResolvedIdentityCard::Bap { bap, presented_key } => AccountProfileView {
                    identity_key: presented_key.unwrap_or(ik),
                    name: bap.name,
                    description: bap.description,
                    image_data_url: bap.image_data_url,
                },
            });
        }
        if let Some(bap) = self.linked_bap_identity_for_key(chain, &ik) {
            return Some(AccountProfileView {
                identity_key: ik,
                name: bap.name,
                description: bap.description,
                image_data_url: bap.image_data_url,
            });
        }
        None
    }

    pub(crate) fn invalidate_public_identities_cache(&self) {
        self.public_identities_rev
            .fetch_add(1, std::sync::atomic::Ordering::Release);
        if let Ok(mut cache) = self.public_identities_view_cache.lock() {
            cache.clear();
        }
    }

    /// Derive and memoize the active session's canonical BAP ID outside `self.session` lock.
    /// Returns `None` if locked or if the active session does not match `target_ik_lower`.
    fn owner_bap_id_for_identity(&self, target_ik_lower: &str) -> Option<String> {
        let (account_id, session_ik) = {
            let guard = self.session.lock().ok()?;
            let s = guard.as_ref()?;
            let ik = s.summary.identity_key.trim().to_ascii_lowercase();
            if ik != target_ik_lower {
                return None;
            }
            (s.summary.account_id.clone(), ik)
        };
        let cache_key = (account_id, session_ik);
        if let Ok(cache) = self.owner_bap_id_cache.lock() {
            if let Some(cached) = cache.get(&cache_key) {
                return Some(cached.clone());
            }
        }
        let deriver = {
            let guard = self.session.lock().ok()?;
            let s = guard.as_ref()?;
            let ik = s.summary.identity_key.trim().to_ascii_lowercase();
            if s.summary.account_id != cache_key.0 || ik != cache_key.1 {
                return None;
            }
            s.deriver.clone()
        };
        #[cfg(test)]
        self.owner_bap_id_computes
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let bap_id = bap_id_for_deriver(&deriver).ok()?;
        if let Ok(mut cache) = self.owner_bap_id_cache.lock() {
            insert_bounded(
                &mut cache,
                MAX_OWNER_BAP_ID_CACHE_ENTRIES,
                cache_key,
                bap_id.clone(),
            );
        }
        Some(bap_id)
    }

    pub fn list_public_identities_view(&self, profile: &SessionSummary) -> PublicIdentitiesView {
        let owner_trim = profile.identity_key.trim();
        let owner_ik = owner_trim.to_ascii_lowercase();
        let raw_store_key = format!(
            "handcash.publicIdentities.v1:wallet:{}:{}:{owner_trim}",
            profile.chain, profile.account_index
        );
        let lower_store_key =
            Self::public_identities_store_key(&profile.chain, profile.account_index, &owner_ik);
        let mut store_keys = vec![raw_store_key];
        if lower_store_key != store_keys[0] {
            store_keys.push(lower_store_key);
        }
        let mut store_fps = Vec::with_capacity(store_keys.len() + 4);
        for k in &store_keys {
            store_fps.push(self.durable.file_fingerprint(k));
        }
        let profile_idx_key = format!("handcash.identityProfiles.v1:{}", profile.chain);
        let issuer_idx_key = format!("handcash.issuerIdentities.v1:{}", profile.chain);
        let cards_key = format!("handcash.identityCards.v1:{}", profile.chain);
        let owner_profile_key = format!("handcash.identityProfiles.v1:{}:{owner_ik}", profile.chain);
        store_fps.push(self.durable.file_fingerprint(&profile_idx_key));
        store_fps.push(self.durable.file_fingerprint(&issuer_idx_key));
        store_fps.push(self.durable.file_fingerprint(&cards_key));
        store_fps.push(self.durable.file_fingerprint(&owner_profile_key));

        let owner_bap_id = self.owner_bap_id_for_identity(&owner_ik);
        let revision = self
            .public_identities_rev
            .load(std::sync::atomic::Ordering::Acquire);
        let cache_key = (profile.chain.clone(), profile.account_index, owner_trim.to_string());
        if let Ok(cache) = self.public_identities_view_cache.lock() {
            if let Some(entry) = cache.get(&cache_key) {
                if entry.revision == revision
                    && entry.owner_bap_id == owner_bap_id
                    && entry.store_fps == store_fps
                    && entry.computed_at.elapsed() < PUBLIC_IDENTITIES_VIEW_CACHE_TTL
                    && entry
                        .profile_fps
                        .iter()
                        .all(|(k, fp)| self.durable.file_fingerprint(k) == *fp)
                {
                    return entry.view.clone();
                }
            }
        }

        #[cfg(test)]
        self.public_identities_view_computes
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

        let store_val = store_keys.iter().find_map(|k| {
            self.durable
                .get(k)
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        });

        let selected_issuer = store_val
            .as_ref()
            .and_then(|v| v.get("selected").and_then(Value::as_str))
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| owner_ik.clone());
        let presented_key = store_val
            .as_ref()
            .and_then(|v| v.get("presented").and_then(Value::as_str))
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let signs_issuance = store_val
            .as_ref()
            .and_then(|v| v.get("unsigned").and_then(Value::as_bool))
            != Some(true);

        let mut raw_entries: Vec<(String, String, Option<String>)> = Vec::new();
        if let Some(arr) = store_val
            .as_ref()
            .and_then(|v| v.get("identities").and_then(Value::as_array))
        {
            for item in arr {
                let Some(ik) = item
                    .get("identityKey")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let signer = item
                    .get("signer")
                    .and_then(Value::as_str)
                    .unwrap_or("wallet")
                    .to_string();
                let published = item
                    .get("published")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                raw_entries.push((ik, signer, published));
            }
        }
        if !raw_entries.iter().any(|(ik, _, _)| ik == &owner_ik) {
            raw_entries.insert(0, (owner_ik.clone(), "wallet".into(), None));
        }

        let mut rows = Vec::with_capacity(raw_entries.len());
        let mut profile_fps: Vec<(String, Option<(u64, u128)>)> = Vec::new();
        let mut record_fp = |key: String| {
            if !profile_fps.iter().any(|(k, _)| k == &key) {
                let fp = self.durable.file_fingerprint(&key);
                profile_fps.push((key, fp));
            }
        };
        for (ik, signer, published) in raw_entries {
            record_fp(format!("handcash.identityProfiles.v1:{}:{ik}", profile.chain));
            if ik == owner_ik && owner_trim != owner_ik {
                record_fp(format!("handcash.identityProfiles.v1:{}:{owner_trim}", profile.chain));
            }
            if let Some(ref bid) = published {
                if let Some(norm) = normalize_bap_id(bid) {
                    record_fp(format!("handcash.issuerIdentities.v1:{}:{norm}", profile.chain));
                }
            }
            let own_prof = self.identity_profile_for(&profile.chain, &ik).or_else(|| {
                if ik == owner_ik {
                    self.account_profile_for(&profile.chain, profile.account_index, &profile.identity_key)
                } else {
                    None
                }
            });
            let bap_prof = published
                .as_deref()
                .and_then(|bid| self.bap_identity_for(&profile.chain, bid))
                .or_else(|| self.linked_bap_identity_for_key(&profile.chain, &ik));
            if let Some(ref bap) = bap_prof {
                record_fp(format!("handcash.issuerIdentities.v1:{}:{}", profile.chain, bap.bap_id));
            }
            let bap_id = published
                .clone()
                .or_else(|| bap_prof.as_ref().map(|b| b.bap_id.clone()))
                .or_else(|| (ik == owner_ik).then(|| owner_bap_id.clone()).flatten())
                .unwrap_or_else(|| {
                    let h = sha256(format!("bap:{ik}").as_bytes());
                    bs58::encode(&h[..20]).into_string()
                });
            let is_selected = ik == selected_issuer;
            let is_presented = presented_key
                .as_ref()
                .map(|p| p == &ik)
                .unwrap_or((own_prof.is_some() || bap_prof.is_some()) && ik == owner_ik);
            let name = own_prof
                .as_ref()
                .map(|p| p.name.clone())
                .or_else(|| bap_prof.as_ref().map(|b| b.name.clone()));
            let description = own_prof
                .as_ref()
                .map(|p| p.description.clone())
                .filter(|d| !d.is_empty())
                .or_else(|| {
                    bap_prof
                        .as_ref()
                        .map(|b| b.description.clone())
                        .filter(|d| !d.is_empty())
                });
            let image_data_url = own_prof
                .as_ref()
                .and_then(|p| p.image_data_url.clone())
                .or_else(|| bap_prof.as_ref().and_then(|b| b.image_data_url.clone()));
            rows.push(PublicIdentityRow {
                identity_key: ik.clone(),
                signer,
                bap_id,
                name,
                description,
                image_data_url,
                profile_source: if own_prof.is_some() {
                    Some("identity-key".into())
                } else if bap_prof.is_some() || published.is_some() {
                    Some("bap".into())
                } else {
                    None
                },
                is_selected_issuer: is_selected,
                is_presented,
                bap_published: published.is_some() || bap_prof.is_some(),
            });
        }

        let effective_presented = presented_key.or_else(|| {
            rows.iter()
                .find(|r| r.is_presented)
                .map(|r| r.identity_key.clone())
        });

        let view = PublicIdentitiesView {
            rows,
            selected_issuer,
            presented_key: effective_presented,
            signs_issuance,
        };
        if let Ok(mut cache) = self.public_identities_view_cache.lock() {
            insert_bounded(
                &mut cache,
                MAX_PUBLIC_IDENTITIES_VIEW_CACHE_ENTRIES,
                cache_key,
                PublicIdentitiesCacheEntry {
                    store_fps,
                    profile_fps,
                    owner_bap_id,
                    revision,
                    computed_at: std::time::Instant::now(),
                    view: view.clone(),
                },
            );
        }
        view
    }

    fn update_public_identities_store<F>(
        &self,
        profile: &SessionSummary,
        mut f: F,
    ) -> Result<(), String>
    where
        F: FnMut(&mut serde_json::Map<String, Value>) -> Result<(), String>,
    {
        let owner_ik = profile.identity_key.trim().to_ascii_lowercase();
        let store_key =
            Self::public_identities_store_key(&profile.chain, profile.account_index, &owner_ik);
        self.durable.update(&store_key, |current| {
            let mut store = current
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_else(|| {
                    let mut m = serde_json::Map::new();
                    m.insert("version".into(), Value::from(2));
                    m.insert("owner".into(), Value::from(owner_ik.clone()));
                    m.insert("chain".into(), Value::from(profile.chain.clone()));
                    m.insert("selected".into(), Value::from(owner_ik.clone()));
                    m.insert("identities".into(), Value::Array(Vec::new()));
                    m
                });
            store.insert("version".into(), Value::from(2));
            store.insert("owner".into(), Value::from(owner_ik.clone()));
            store.insert("chain".into(), Value::from(profile.chain.clone()));
            f(&mut store)?;
            let json = serde_json::to_string(&Value::Object(store)).map_err(|e| e.to_string())?;
            Ok(Some(json))
        })?;
        self.invalidate_public_identities_cache();
        Ok(())
    }

    /// Save a self-published profile for `target_identity_key` (1:1 with `saveIdentityProfile` in `publicIdentities.ts`).
    pub fn save_public_identity_profile(
        &self,
        profile: &SessionSummary,
        target_identity_key: &str,
        name: &str,
        description: &str,
        image_data_url: Option<&str>,
    ) -> Result<(), String> {
        let trimmed_name = name.trim();
        if trimmed_name.is_empty() {
            return Err("Enter a profile name.".into());
        }
        if trimmed_name.len() > 64 {
            return Err("Profile name must be 64 characters or fewer.".into());
        }
        if trimmed_name.contains('@') && trimmed_name.contains('.') {
            return Err("Do not use an email address as a public profile name.".into());
        }
        let trimmed_desc = description.trim();
        if trimmed_desc.len() > 160 {
            return Err("Bio must be 160 characters or fewer.".into());
        }
        let ik = target_identity_key.trim().to_ascii_lowercase();
        let now = now_ms();
        let issued_at = crate::messagebox::iso_utc_from_ms(now);

        let decoded_image: Option<(String, Vec<u8>)> = if let Some(data_url) =
            image_data_url.filter(|u| u.starts_with("data:image/"))
        {
            if let Some((meta, b64)) = data_url.split_once(";base64,") {
                let ct = meta.trim_start_matches("data:").to_string();
                let img_bytes = base64::engine::general_purpose::STANDARD
                    .decode(b64)
                    .map_err(|_| "Invalid image data.".to_string())?;
                if img_bytes.len() > 65_536 {
                    return Err("Profile image must be 64 KB or smaller.".into());
                }
                Some((ct, img_bytes))
            } else {
                None
            }
        } else {
            None
        };

        let signing_key = {
            let guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
            guard.as_ref().and_then(|active| {
                if active.summary.identity_key.eq_ignore_ascii_case(&ik) {
                    Some(active.deriver.root_key().clone())
                } else {
                    None
                }
            })
        };

        let mut record_obj = serde_json::Map::new();
        if let Some(ref sk) = signing_key {
            let img_arg = decoded_image
                .as_ref()
                .map(|(ct, bytes)| (ct.as_str(), bytes.as_slice()));
            let (cert, pkg_img) = handcash_bitcoin::issuer::sign_profile_certificate(
                sk,
                trimmed_name,
                trimmed_desc,
                &issued_at,
                img_arg,
            )?;
            record_obj.insert("certificate".into(), cert);
            if let Some(img) = pkg_img {
                record_obj.insert("image".into(), img);
            }
        } else {
            let sig_hash = encode_hex(&sha256(
                format!("BRC-248:{ik}:{trimmed_name}:{trimmed_desc}:{issued_at}").as_bytes(),
            ));
            record_obj.insert(
                "certificate".into(),
                serde_json::json!({
                    "type": base64::engine::general_purpose::STANDARD.encode(sha256(b"BRC-248 identity profile")),
                    "serialNumber": base64::engine::general_purpose::STANDARD.encode(sha256(issued_at.as_bytes())),
                    "subject": ik,
                    "certifier": ik,
                    "revocationOutpoint": format!("{}.0", "00".repeat(32)),
                    "fields": {
                        "name": trimmed_name,
                        "description": trimmed_desc,
                        "issuedAt": issued_at,
                    },
                    "keyring": {},
                    "signature": sig_hash,
                }),
            );
            if let Some((ct, bytes)) = decoded_image {
                let uhrp_url = handcash_primitives::keys::uhrp_url_for_bytes(&bytes);
                record_obj.insert(
                    "image".into(),
                    serde_json::json!({
                        "url": uhrp_url,
                        "contentType": ct,
                        "bytesB64": base64::engine::general_purpose::STANDARD.encode(&bytes),
                    }),
                );
            }
        }

        let stored = serde_json::json!({
            "record": Value::Object(record_obj),
            "name": trimmed_name,
            "description": trimmed_desc,
            "issuedAt": issued_at,
            "imageDataUrl": image_data_url,
        });
        let entry_key = format!("handcash.identityProfiles.v1:{}:{ik}", profile.chain);
        let stored_json = serde_json::to_string(&stored).map_err(|e| e.to_string())?;
        if !self.durable.set(&entry_key, &stored_json, false) {
            return Err("Failed to save profile record.".into());
        }

        // Update index `handcash.identityProfiles.v1:{chain}` with `pinned: true`.
        let idx_key = format!("handcash.identityProfiles.v1:{}", profile.chain);
        let mut idx_val = self
            .durable
            .get(&idx_key)
            .and_then(|r| serde_json::from_str::<Value>(&r).ok())
            .unwrap_or_else(|| serde_json::json!({ "version": 1, "entries": [] }));
        if let Some(entries) = idx_val.get_mut("entries").and_then(Value::as_array_mut) {
            entries.retain(|e| e.get("identityKey").and_then(Value::as_str) != Some(ik.as_str()));
            entries.push(serde_json::json!({
                "identityKey": ik,
                "storedAt": now,
                "pinned": true,
            }));
        }
        if let Ok(idx_json) = serde_json::to_string(&idx_val) {
            let _ = self.durable.set(&idx_key, &idx_json, false);
        }

        // Ensure `presented` is set if nothing was presented yet.
        let _ = self.update_public_identities_store(profile, |store| {
            if !store.contains_key("presented") {
                store.insert("presented".into(), Value::from(ik.clone()));
                store.insert("presentedAt".into(), Value::from(issued_at.clone()));
            }
            Ok(())
        });

        self.schedule_account_metadata_sync();
        self.notify_snapshot_changed();
        Ok(())
    }

    pub fn select_public_identity_issuer(
        &self,
        profile: &SessionSummary,
        target_identity_key: &str,
    ) -> Result<(), String> {
        let ik = target_identity_key.trim().to_ascii_lowercase();
        self.update_public_identities_store(profile, |store| {
            store.insert("selected".into(), Value::from(ik.clone()));
            Ok(())
        })
    }

    pub fn present_public_identity(
        &self,
        profile: &SessionSummary,
        target_identity_key: &str,
    ) -> Result<(), String> {
        let ik = target_identity_key.trim().to_ascii_lowercase();
        let now_str = format!("{}", now_ms());
        self.update_public_identities_store(profile, |store| {
            store.insert("presented".into(), Value::from(ik.clone()));
            store.insert("presentedAt".into(), Value::from(now_str.clone()));
            Ok(())
        })
    }

    pub fn set_signs_issuance(&self, profile: &SessionSummary, signs: bool) -> Result<(), String> {
        self.update_public_identities_store(profile, |store| {
            if signs {
                store.remove("unsigned");
            } else {
                store.insert("unsigned".into(), Value::from(true));
            }
            Ok(())
        })
    }

    fn issuer_key_hcx1_context(owner_ik: &str) -> Vec<u8> {
        format!("handcash:issuer-signing-key:v1:{owner_ik}").into_bytes()
    }

    fn seal_issuer_private_key_hcx1(
        account_root: &handcash_primitives::keys::SecretKeyBytes,
        owner_ik: &str,
        issuer_sk: &handcash_primitives::keys::SecretKeyBytes,
    ) -> Result<String, String> {
        let key_hex = zeroize::Zeroizing::new(issuer_sk.to_hex().to_string());
        let payload = zeroize::Zeroizing::new(
            serde_json::json!({
                "kind": "issuer-signing-key",
                "owner": owner_ik,
                "privateKey": key_hex.as_str(),
            })
            .to_string()
            .into_bytes(),
        );
        let ctx = Self::issuer_key_hcx1_context(owner_ik);
        let sealed = handcash_primitives::x25519_seal::seal_to_self_x25519(
            account_root,
            &ctx,
            &payload,
        )
        .map_err(|e| format!("Failed to seal imported issuer key: {e}"))?;
        Ok(format!(
            "hcx1:{}",
            base64::engine::general_purpose::STANDARD.encode(sealed)
        ))
    }

    fn unseal_issuer_private_key_hcx1(
        account_root: &handcash_primitives::keys::SecretKeyBytes,
        owner_ik: &str,
        sealed_value: &str,
    ) -> Result<handcash_primitives::keys::SecretKeyBytes, String> {
        let b64 = sealed_value
            .strip_prefix("hcx1:")
            .ok_or_else(|| "Imported issuer key is not sealed with HCX1.".to_string())?;
        let raw = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|_| "Malformed sealed issuer key.".to_string())?;
        let ctx = Self::issuer_key_hcx1_context(owner_ik);
        let pt = zeroize::Zeroizing::new(
            handcash_primitives::x25519_seal::open_from_self_x25519(account_root, &ctx, &raw)
                .map_err(|_| "Could not decrypt imported issuer signing key.".to_string())?,
        );
        let pt_str = zeroize::Zeroizing::new(
            String::from_utf8(pt.to_vec())
                .map_err(|_| "Corrupt sealed issuer key payload.".to_string())?,
        );
        let v: Value = serde_json::from_str(&pt_str)
            .map_err(|_| "Corrupt sealed issuer key JSON.".to_string())?;
        if v.get("kind").and_then(Value::as_str) != Some("issuer-signing-key") {
            return Err("Invalid issuer key envelope kind.".into());
        }
        let rec_owner = v
            .get("owner")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
        if rec_owner != owner_ik {
            return Err("Imported issuer key belongs to a different wallet account.".into());
        }
        let priv_hex = zeroize::Zeroizing::new(
            v.get("privateKey")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_string(),
        );
        handcash_primitives::keys::SecretKeyBytes::from_hex(&priv_hex)
            .map_err(|_| "Invalid private key inside sealed issuer envelope.".to_string())
    }

    fn try_decode_legacy_plaintext_issuer_key(
        sealed_value: &str,
        expected_owner_ik: &str,
    ) -> Option<handcash_primitives::keys::SecretKeyBytes> {
        if sealed_value.starts_with("hcx1:") {
            return None;
        }
        let raw = zeroize::Zeroizing::new(
            base64::engine::general_purpose::STANDARD
                .decode(sealed_value.trim())
                .ok()?,
        );
        let text = zeroize::Zeroizing::new(String::from_utf8(raw.to_vec()).ok()?);
        let v: Value = serde_json::from_str(&text).ok()?;
        if v.get("kind").and_then(Value::as_str) != Some("issuer-signing-key") {
            return None;
        }
        let owner = v
            .get("owner")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
        if !owner.is_empty() && owner != expected_owner_ik {
            return None;
        }
        let priv_hex = zeroize::Zeroizing::new(
            v.get("privateKey")
                .and_then(Value::as_str)?
                .trim()
                .to_string(),
        );
        handcash_primitives::keys::SecretKeyBytes::from_hex(&priv_hex).ok()
    }

    fn active_account_root_key_for(
        &self,
        profile: &SessionSummary,
    ) -> Result<handcash_primitives::keys::SecretKeyBytes, String> {
        let guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
        let active = guard
            .as_ref()
            .ok_or_else(|| "Unlock the wallet before accessing issuer signing keys.".to_string())?;
        if !active
            .summary
            .identity_key
            .eq_ignore_ascii_case(profile.identity_key.trim())
        {
            return Err("Active wallet account does not match the requested profile.".into());
        }
        Ok(active.deriver.root_key().clone())
    }

    /// Encrypt imported issuer private keys with the owning account's X25519/HKDF (`HCX1`)
    /// envelope (zero BRC-2 V2C*P2S) and zeroize intermediate buffers (HC-S40-01).
    pub fn import_issuer_private_key(
        &self,
        profile: &SessionSummary,
        raw_key: &str,
    ) -> Result<String, String> {
        let trimmed = raw_key.trim();
        if trimmed.is_empty() {
            return Err("Add a 64-hex private signing key.".into());
        }
        let clean = zeroize::Zeroizing::new(
            trimmed
                .strip_prefix("0x")
                .or_else(|| trimmed.strip_prefix("0X"))
                .unwrap_or(trimmed)
                .to_ascii_lowercase(),
        );
        let sk = handcash_primitives::keys::SecretKeyBytes::from_hex(&clean)
            .map_err(|_| "Enter a valid 64-character hex private signing key.".to_string())?;
        let pubkey = sk
            .public_key_hex()
            .map_err(|e| e.to_string())?
            .to_ascii_lowercase();
        let owner_ik = profile.identity_key.trim().to_ascii_lowercase();
        if pubkey == owner_ik {
            return Err("That is already this wallet's primary identity key.".into());
        }
        let account_root = self.active_account_root_key_for(profile)?;
        let sealed = Self::seal_issuer_private_key_hcx1(&account_root, &owner_ik, &sk)?;
        self.update_public_identities_store(profile, |store| {
            let arr = store
                .entry("identities")
                .or_insert_with(|| Value::Array(Vec::new()))
                .as_array_mut()
                .ok_or_else(|| "Invalid identities list.".to_string())?;
            arr.retain(|e| e.get("identityKey").and_then(Value::as_str) != Some(pubkey.as_str()));
            arr.push(serde_json::json!({
                "identityKey": pubkey,
                "signer": "imported",
                "sealedKey": sealed,
            }));
            store.insert("selected".into(), Value::from(pubkey.clone()));
            Ok(())
        })?;
        Ok(pubkey)
    }

    /// Decrypt an imported issuer private key using the active owning account's X25519/HKDF key.
    pub fn unseal_imported_issuer_private_key(
        &self,
        profile: &SessionSummary,
        target_identity_key: &str,
    ) -> Result<handcash_primitives::keys::SecretKeyBytes, String> {
        let owner_ik = profile.identity_key.trim().to_ascii_lowercase();
        let target_ik = target_identity_key.trim().to_ascii_lowercase();
        let account_root = self.active_account_root_key_for(profile)?;
        let store_key =
            Self::public_identities_store_key(&profile.chain, profile.account_index, &owner_ik);
        let raw = self
            .durable
            .get(&store_key)
            .ok_or_else(|| "Imported issuer signing key not found.".to_string())?;
        let v: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        let entry = v
            .get("identities")
            .and_then(Value::as_array)
            .and_then(|arr| {
                arr.iter().find(|e| {
                    e.get("identityKey")
                        .and_then(Value::as_str)
                        .is_some_and(|k| k.eq_ignore_ascii_case(&target_ik))
                })
            })
            .ok_or_else(|| "Imported issuer signing key not found.".to_string())?;
        let sealed = entry
            .get("sealedKey")
            .and_then(Value::as_str)
            .ok_or_else(|| "Imported issuer entry has no sealed key.".to_string())?;
        let sk = Self::unseal_issuer_private_key_hcx1(&account_root, &owner_ik, sealed)?;
        let derived_pub = sk
            .public_key_hex()
            .map_err(|e| e.to_string())?
            .to_ascii_lowercase();
        if derived_pub != target_ik {
            return Err("Unsealed issuer key does not match identity key.".into());
        }
        Ok(sk)
    }

    /// Migrate any legacy plaintext Base64 imported issuer private keys to `HCX1` on unlock (HC-S40-01).
    pub fn migrate_legacy_plaintext_issuer_keys(
        &self,
        profile: &SessionSummary,
        account_root: &handcash_primitives::keys::SecretKeyBytes,
    ) -> usize {
        let owner_trim = profile.identity_key.trim();
        let owner_ik = owner_trim.to_ascii_lowercase();
        let mut keys = vec![Self::public_identities_store_key(
            &profile.chain,
            profile.account_index,
            &owner_ik,
        )];
        let raw_case_key = format!(
            "handcash.publicIdentities.v1:wallet:{}:{}:{owner_trim}",
            profile.chain, profile.account_index
        );
        if raw_case_key != keys[0] {
            keys.push(raw_case_key);
        }
        let mut migrated = 0usize;
        for store_key in keys {
            let _ = self.durable.update(&store_key, |current| {
                let Some(raw) = current else {
                    return Ok(None);
                };
                let Ok(mut doc) = serde_json::from_str::<Value>(&raw) else {
                    return Ok(Some(raw));
                };
                let mut dirty = false;
                if let Some(arr) = doc.get_mut("identities").and_then(Value::as_array_mut) {
                    for item in arr.iter_mut() {
                        let Some(obj) = item.as_object_mut() else {
                            continue;
                        };
                        if let Some(raw_pk) = obj.remove("privateKey") {
                            dirty = true;
                            if obj.get("sealedKey").is_none() {
                                if let Some(hex_str) = raw_pk.as_str() {
                                    let clean = zeroize::Zeroizing::new(hex_str.trim().to_string());
                                    if let Ok(sk) = handcash_primitives::keys::SecretKeyBytes::from_hex(&clean) {
                                        if let Ok(hcx1) = Self::seal_issuer_private_key_hcx1(account_root, &owner_ik, &sk) {
                                            obj.insert("sealedKey".into(), Value::String(hcx1));
                                            migrated += 1;
                                        }
                                    }
                                }
                            }
                        }
                        let sealed_opt = obj
                            .get("sealedKey")
                            .and_then(Value::as_str)
                            .map(ToString::to_string);
                        if let Some(sealed) = sealed_opt {
                            if !sealed.starts_with("hcx1:") {
                                if let Some(sk) =
                                    Self::try_decode_legacy_plaintext_issuer_key(&sealed, &owner_ik)
                                {
                                    if let Ok(hcx1) =
                                        Self::seal_issuer_private_key_hcx1(account_root, &owner_ik, &sk)
                                    {
                                        obj.insert("sealedKey".into(), Value::String(hcx1));
                                        migrated += 1;
                                        dirty = true;
                                    }
                                }
                            }
                        }
                    }
                }
                if !dirty {
                    return Ok(Some(raw));
                }
                let encoded = serde_json::to_string(&doc).map_err(|e| e.to_string())?;
                Ok(Some(encoded))
            });
        }
        if migrated > 0 {
            self.invalidate_public_identities_cache();
        }
        migrated
    }

    pub fn remove_imported_public_identity(
        &self,
        profile: &SessionSummary,
        target_identity_key: &str,
    ) -> Result<(), String> {
        let ik = target_identity_key.trim().to_ascii_lowercase();
        let owner_ik = profile.identity_key.trim().to_ascii_lowercase();
        if ik == owner_ik {
            return Err("The wallet's primary identity key cannot be removed.".into());
        }
        self.update_public_identities_store(profile, |store| {
            if let Some(arr) = store.get_mut("identities").and_then(Value::as_array_mut) {
                arr.retain(|e| e.get("identityKey").and_then(Value::as_str) != Some(ik.as_str()));
            }
            if store.get("selected").and_then(Value::as_str) == Some(ik.as_str()) {
                store.insert("selected".into(), Value::from(owner_ik.clone()));
            }
            if store.get("presented").and_then(Value::as_str) == Some(ik.as_str()) {
                store.remove("presented");
                store.remove("presentedAt");
            }
            Ok(())
        })
    }

    pub fn export_identity_card_json(
        &self,
        profile: &SessionSummary,
        target_identity_key: &str,
    ) -> Result<String, String> {
        let ik = target_identity_key.trim().to_ascii_lowercase();
        let prof = self
            .identity_profile_for(&profile.chain, &ik)
            .ok_or_else(|| "Add a profile name before sharing an identity card.".to_string())?;
        let card = serde_json::json!({
            "kind": "handcash-identity-card",
            "v": 2,
            "chain": profile.chain,
            "identityKey": ik,
            "name": prof.name,
            "description": prof.description,
            "imageDataUrl": prof.image_data_url,
            "issuedAt": now_ms(),
        });
        serde_json::to_string_pretty(&card).map_err(|e| e.to_string())
    }

    pub fn import_peer_identity_card_json(
        &self,
        chain: &str,
        friend_identity_key: &str,
        raw_json: &str,
    ) -> Result<String, String> {
        if raw_json.len() > 400 * 1024 {
            return Err("This file is too large to be an identity card.".into());
        }
        let v: Value = serde_json::from_str(raw_json)
            .map_err(|_| "That file is not a valid HandCash identity card.".to_string())?;
        let card_ik = v
            .get("identityKey")
            .or_else(|| v.get("owner"))
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .ok_or_else(|| "Identity card is missing its identityKey.".to_string())?;
        let expected_ik = friend_identity_key.trim().to_ascii_lowercase();
        if !expected_ik.starts_with('$') && card_ik != expected_ik {
            return Err("This identity card belongs to a different wallet key.".into());
        }
        let name = v
            .get("name")
            .or_else(|| v.get("profile").and_then(|p| p.get("name")))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Identity card has no profile name.".to_string())?
            .to_string();
        let description = v
            .get("description")
            .or_else(|| v.get("profile").and_then(|p| p.get("description")))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let image_data_url = v
            .get("imageDataUrl")
            .or_else(|| v.get("profile").and_then(|p| p.get("imageDataUrl")))
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let key = format!("handcash.identityCards.v1:{chain}:{card_ik}");
        let stored = serde_json::json!({
            "identityKey": card_ik,
            "name": name,
            "description": description,
            "imageDataUrl": image_data_url,
            "verifiedAt": now_ms(),
        });
        let json = serde_json::to_string(&stored).map_err(|e| e.to_string())?;
        if !self.durable.set(&key, &json, false) {
            return Err("Failed to save contact identity card.".into());
        }
        self.invalidate_public_identities_cache();
        Ok(name)
    }

    pub fn export_public_identities_backup_json(
        &self,
        profile: &SessionSummary,
    ) -> Result<String, String> {
        let view = self.list_public_identities_view(profile);
        let owner_ik = profile.identity_key.trim().to_ascii_lowercase();
        let trimmed_ik = profile.identity_key.trim();
        let raw_store = [
            format!(
                "handcash.publicIdentities.v1:wallet:{}:{}:{trimmed_ik}",
                profile.chain, profile.account_index
            ),
            Self::public_identities_store_key(&profile.chain, profile.account_index, &owner_ik),
        ]
        .iter()
        .find_map(|k| {
            self.durable
                .get(k)
                .and_then(|r| serde_json::from_str::<Value>(&r).ok())
        })
        .unwrap_or_else(|| {
            serde_json::json!({
                "version": 2,
                "owner": owner_ik,
                "selected": owner_ik,
                "identities": [{ "identityKey": owner_ik, "signer": "wallet" }],
            })
        });
        let selected = raw_store
            .get("selected")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| owner_ik.clone());
        let presented = raw_store
            .get("presented")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        // HC-S31-01: Never export raw or unsealed private keys (or local sealedKey blobs)
        // in Back up identities JSON; export public metadata only.
        let identities: Vec<Value> = raw_store
            .get("identities")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_else(|| {
                vec![serde_json::json!({ "identityKey": owner_ik, "signer": "wallet" })]
            })
            .into_iter()
            .map(|mut entry| {
                if let Some(obj) = entry.as_object_mut() {
                    for secret_field in ["sealedKey", "privateKey", "rawKey", "secret", "wif"] {
                        obj.remove(secret_field);
                    }
                }
                entry
            })
            .collect();
        let mut packages = serde_json::Map::new();
        let mut profiles = serde_json::Map::new();
        for row in &view.rows {
            let ik_lower = row.identity_key.trim().to_ascii_lowercase();
            let ek = format!("handcash.identityProfiles.v1:{}:{ik_lower}", profile.chain);
            if let Some(p_raw) = self.durable.get(&ek) {
                if let Ok(pv) = serde_json::from_str::<Value>(&p_raw) {
                    // Export canonical TS `IdentityProfileRecord` (`{ certificate, image? }`)
                    // when stored in wrapper form, so TS `restorePublicIdentityBackup` accepts it.
                    let exported = pv.get("record").cloned().unwrap_or(pv);
                    profiles.insert(ik_lower.clone(), exported);
                }
            }
            if row.bap_published && !row.bap_id.is_empty() {
                let pk = format!("handcash.issuerIdentities.v1:{}:{}", profile.chain, row.bap_id);
                if let Some(b_raw) = self.durable.get(&pk) {
                    if let Ok(bv) = serde_json::from_str::<Value>(&b_raw) {
                        packages.insert(row.bap_id.clone(), bv);
                    }
                }
            }
        }
        let mut doc = serde_json::Map::new();
        doc.insert("kind".into(), Value::String("handcash-public-identities-backup".into()));
        doc.insert("version".into(), serde_json::json!(2));
        doc.insert("owner".into(), Value::String(owner_ik));
        doc.insert("selected".into(), Value::String(selected));
        if let Some(p) = presented {
            doc.insert("presented".into(), Value::String(p));
        }
        doc.insert("identities".into(), Value::Array(identities));
        doc.insert("packages".into(), Value::Object(packages));
        doc.insert("profiles".into(), Value::Object(profiles));
        serde_json::to_string_pretty(&Value::Object(doc)).map_err(|e| e.to_string())
    }

    pub fn restore_public_identities_backup_json(
        &self,
        profile: &SessionSummary,
        raw_json: &str,
    ) -> Result<String, String> {
        if raw_json.len() > 4 * 1024 * 1024 {
            return Err("Backup file is too large (4 MB maximum).".into());
        }
        let v: Value = serde_json::from_str(raw_json)
            .map_err(|_| "Invalid public identities backup JSON.".to_string())?;
        if v.get("kind").and_then(Value::as_str) != Some("handcash-public-identities-backup") {
            return Err("Not a HandCash public identities backup file.".into());
        }
        let owner_ik = profile.identity_key.trim().to_ascii_lowercase();
        // Accept both canonical TS flat store (`owner`/`identities`/`selected` at top level)
        // and legacy Rust nested `store` object.
        let store_src = v.get("store").filter(|s| s.is_object()).unwrap_or(&v);
        if let Some(backup_owner) = store_src
            .get("owner")
            .or_else(|| v.get("owner"))
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
        {
            if backup_owner != owner_ik {
                return Err("This public identity backup belongs to a different wallet account.".into());
            }
        }

        // Merge identities into existing store without deleting existing imported keys.
        let store_key =
            Self::public_identities_store_key(&profile.chain, profile.account_index, &owner_ik);
        let mut existing = self
            .durable
            .get(&store_key)
            .and_then(|r| serde_json::from_str::<Value>(&r).ok())
            .unwrap_or_else(|| {
                serde_json::json!({
                    "version": 2,
                    "owner": owner_ik,
                    "selected": owner_ik,
                    "identities": [{ "identityKey": owner_ik, "signer": "wallet" }],
                })
            });
        let mut merged_rows: Vec<Value> = existing
            .get("identities")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if let Some(incoming_rows) = store_src.get("identities").and_then(Value::as_array) {
            for row in incoming_rows {
                let Some(row_ik) = row
                    .get("identityKey")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                if let Some(pos) = merged_rows.iter().position(|r| {
                    r.get("identityKey")
                        .and_then(Value::as_str)
                        .is_some_and(|k| k.eq_ignore_ascii_case(&row_ik))
                }) {
                    // Keep existing imported custody; fill missing `published` BAP id if present.
                    let existing_is_imported =
                        merged_rows[pos].get("signer").and_then(Value::as_str) == Some("imported");
                    let mut sanitized_row = row.clone();
                    if let Some(obj) = sanitized_row.as_object_mut() {
                        for secret_field in ["privateKey", "rawKey", "secret", "wif"] {
                            obj.remove(secret_field);
                        }
                        if obj
                            .get("sealedKey")
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.starts_with("hcx1:"))
                        {
                            obj.remove("sealedKey");
                        }
                    }
                    if !existing_is_imported {
                        merged_rows[pos] = sanitized_row;
                    } else if merged_rows[pos].get("published").is_none() {
                        if let Some(pub_id) = sanitized_row.get("published").cloned() {
                            if let Some(obj) = merged_rows[pos].as_object_mut() {
                                obj.insert("published".into(), pub_id);
                            }
                        }
                    }
                } else {
                    let mut sanitized_row = row.clone();
                    if let Some(obj) = sanitized_row.as_object_mut() {
                        for secret_field in ["privateKey", "rawKey", "secret", "wif"] {
                            obj.remove(secret_field);
                        }
                        if obj
                            .get("sealedKey")
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.starts_with("hcx1:"))
                        {
                            obj.remove("sealedKey");
                        }
                    }
                    merged_rows.push(sanitized_row);
                }
            }
        }
        if let Some(obj) = existing.as_object_mut() {
            obj.insert("version".into(), serde_json::json!(2));
            obj.insert("owner".into(), Value::String(owner_ik.clone()));
            obj.insert("identities".into(), Value::Array(merged_rows));
            if obj.get("presented").is_none() {
                if let Some(p) = store_src.get("presented").and_then(Value::as_str) {
                    obj.insert("presented".into(), Value::String(p.trim().to_ascii_lowercase()));
                }
            }
            if obj.get("selected").is_none() {
                let sel = store_src
                    .get("selected")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_ascii_lowercase())
                    .unwrap_or_else(|| owner_ik.clone());
                obj.insert("selected".into(), Value::String(sel));
            }
        }
        if let Ok(s_json) = serde_json::to_string(&existing) {
            let _ = self.durable.set(&store_key, &s_json, false);
        }

        let now = now_ms();
        let mut restored_count = 0usize;
        let mut pinned_keys: Vec<String> = Vec::new();
        if let Some(profs) = v.get("profiles").and_then(Value::as_object) {
            for (ik, pv) in profs {
                let ik_lower = ik.trim().to_ascii_lowercase();
                if ik_lower.is_empty() {
                    continue;
                }
                let ek = format!("handcash.identityProfiles.v1:{}:{ik_lower}", profile.chain);
                // Support both TS `IdentityProfileRecord` (`{ certificate, image? }`)
                // and legacy Rust stored wrapper (`{ record, name, description, issuedAt }`).
                let cert_and_img = pv
                    .get("certificate")
                    .map(|c| (c, pv.get("image")))
                    .or_else(|| {
                        pv.get("record")
                            .and_then(|r| r.get("certificate").map(|c| (c, r.get("image"))))
                    });
                let stored_val = if let Some((cert, img_opt)) = cert_and_img {
                    let imgs: Vec<Value> = img_opt.into_iter().cloned().collect();
                    if let Some(verified) =
                        verify_and_decrypt_profile_certificate(&ik_lower, cert, &imgs)
                    {
                        let mut record = serde_json::Map::new();
                        record.insert("certificate".into(), cert.clone());
                        if let Some(img) = img_opt {
                            record.insert("image".into(), img.clone());
                        }
                        Some(serde_json::json!({
                            "record": Value::Object(record),
                            "name": verified.name,
                            "description": verified.description,
                            "issuedAt": verified.issued_at,
                        }))
                    } else {
                        None
                    }
                } else if pv
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .is_some_and(|s| !s.is_empty())
                {
                    Some(pv.clone())
                } else {
                    None
                };
                if let Some(val) = stored_val {
                    if let Ok(p_json) = serde_json::to_string(&val) {
                        if self.durable.set(&ek, &p_json, false) {
                            pinned_keys.push(ik_lower);
                            restored_count += 1;
                        }
                    }
                }
            }
        }
        if !pinned_keys.is_empty() {
            let idx_key = format!("handcash.identityProfiles.v1:{}", profile.chain);
            let mut idx_val = self
                .durable
                .get(&idx_key)
                .and_then(|r| serde_json::from_str::<Value>(&r).ok())
                .unwrap_or_else(|| serde_json::json!({ "version": 1, "entries": [] }));
            if let Some(entries) = idx_val.get_mut("entries").and_then(Value::as_array_mut) {
                for ik in &pinned_keys {
                    if let Some(existing_entry) = entries.iter_mut().find(|e| {
                        e.get("identityKey")
                            .and_then(Value::as_str)
                            .is_some_and(|k| k.eq_ignore_ascii_case(ik))
                    }) {
                        if let Some(obj) = existing_entry.as_object_mut() {
                            obj.insert("storedAt".into(), serde_json::json!(now));
                            obj.insert("pinned".into(), Value::Bool(true));
                        }
                    } else {
                        entries.push(serde_json::json!({
                            "identityKey": ik,
                            "storedAt": now,
                            "pinned": true,
                        }));
                    }
                }
            }
            if let Ok(idx_json) = serde_json::to_string(&idx_val) {
                let _ = self.durable.set(&idx_key, &idx_json, false);
            }
        }

        // Restore verified BAP issuer packages (`packages: { [bapId]: IssuerIdentityPackage }`).
        if let Some(pkgs) = v.get("packages").and_then(Value::as_object) {
            let mut pinned_baps: Vec<String> = Vec::new();
            for (_key, pkg_val) in pkgs {
                if let Some(verified) = verify_issuer_identity_package(pkg_val) {
                    let pk = format!(
                        "handcash.issuerIdentities.v1:{}:{}",
                        profile.chain, verified.bap_id
                    );
                    if let Ok(pkg_json) = serde_json::to_string(pkg_val) {
                        if self.durable.set(&pk, &pkg_json, false) {
                            pinned_baps.push(verified.bap_id);
                        }
                    }
                }
            }
            if !pinned_baps.is_empty() {
                let bap_idx_key = format!("handcash.issuerIdentities.v1:{}", profile.chain);
                let mut bap_idx = self
                    .durable
                    .get(&bap_idx_key)
                    .and_then(|r| serde_json::from_str::<Value>(&r).ok())
                    .unwrap_or_else(|| serde_json::json!({ "version": 1, "entries": [] }));
                if let Some(entries) = bap_idx.get_mut("entries").and_then(Value::as_array_mut) {
                    for bid in &pinned_baps {
                        if !entries.iter().any(|e| {
                            e.get("bapId").and_then(Value::as_str) == Some(bid.as_str())
                        }) {
                            entries.push(serde_json::json!({
                                "bapId": bid,
                                "storedAt": now,
                                "pinned": true,
                            }));
                        }
                    }
                }
                if let Ok(json) = serde_json::to_string(&bap_idx) {
                    let _ = self.durable.set(&bap_idx_key, &json, false);
                }
            }
        }
        self.invalidate_public_identities_cache();
        Ok(format!("Restored {restored_count} identity profile(s)."))
    }

    // ── Notes (`src/wallet/notes/noteStore.ts`) ──

    fn notes_storage_key(&self) -> String {
        self.account_local_key("handcash.notes.v1")
            .unwrap_or_else(|| "handcash.notes.v1".to_string())
    }

    pub fn list_notes(&self) -> Vec<NoteEntry> {
        let key = self.notes_storage_key();
        let Some(raw) = self.durable.get(&key) else {
            return Vec::new();
        };
        let mut list: Vec<NoteEntry> = serde_json::from_str(&raw).unwrap_or_default();
        list.sort_by_key(|n| std::cmp::Reverse(n.saved_at));
        list
    }

    pub fn save_note(&self, id: Option<&str>, body: &str) -> Result<Vec<NoteEntry>, String> {
        let trimmed = body.trim();
        let key = self.notes_storage_key();
        self.durable
            .update_json::<Vec<NoteEntry>, _, _>(&key, Vec::new, |list| {
                if trimmed.is_empty() {
                    if let Some(existing_id) = id {
                        list.retain(|n| n.id != existing_id);
                    }
                } else {
                    let now = now_ms();
                    if let Some(existing_id) = id {
                        if let Some(pos) = list.iter().position(|n| n.id == existing_id) {
                            list[pos].body = body.to_string();
                            list[pos].saved_at = now;
                        } else {
                            list.push(NoteEntry {
                                id: existing_id.to_string(),
                                body: body.to_string(),
                                saved_at: now,
                            });
                        }
                    } else {
                        list.push(NoteEntry {
                            id: format!("note-{now}-{}", list.len() + 1),
                            body: body.to_string(),
                            saved_at: now,
                        });
                    }
                }
                list.sort_by_key(|n| std::cmp::Reverse(n.saved_at));
                Ok(list.clone())
            })
            .map_err(|e| format!("Could not save note: {e}"))
    }

    pub fn delete_note(&self, id: &str) -> Result<Vec<NoteEntry>, String> {
        let key = self.notes_storage_key();
        self.durable
            .update_json::<Vec<NoteEntry>, _, _>(&key, Vec::new, |list| {
                list.retain(|n| n.id != id);
                list.sort_by_key(|n| std::cmp::Reverse(n.saved_at));
                Ok(list.clone())
            })
    }

    // ── Peer Messages (`handcash.messages.v1`) ──

    fn messages_storage_key(&self) -> String {
        self.account_local_key("handcash.messages.v1")
            .unwrap_or_else(|| "handcash.messages.v1".to_string())
    }

    pub fn list_chat_messages(&self, peer_id: &str) -> Vec<ChatMessageEntry> {
        let key = self.messages_storage_key();
        let Some(raw) = self.durable.get(&key) else {
            return Vec::new();
        };
        let all: Vec<ChatMessageEntry> = serde_json::from_str(&raw).unwrap_or_default();
        let mut filtered: Vec<ChatMessageEntry> =
            all.into_iter().filter(|m| m.peer_id == peer_id).collect();
        filtered.sort_by_key(|m| m.at);
        filtered
    }

    /// Persist a chat file attachment (including large files) into the active account's
    /// content-addressed SQLite cold blob store (`kind = "chat_attachment"`).
    pub fn store_chat_attachment(
        &self,
        filename: &str,
        mime_type: &str,
        bytes: &[u8],
    ) -> Result<ChatAttachmentMeta, String> {
        if bytes.is_empty() {
            return Err("Cannot attach an empty file.".into());
        }
        let (account_id, generation) = {
            let guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
            let active = guard
                .as_ref()
                .ok_or_else(|| "Unlock your wallet first.".to_string())?;
            (active.summary.account_id.clone(), active.summary.generation)
        };
        let blob_hash = self
            .engine
            .block_on(self.engine.write_blob(
                &account_id,
                generation,
                "chat_attachment".to_string(),
                bytes.to_vec(),
            ))
            .map_err(|e| format!("Failed to persist chat attachment: {e}"))?;
        Ok(ChatAttachmentMeta {
            filename: filename.to_string(),
            mime_type: mime_type.to_string(),
            size_bytes: bytes.len() as u64,
            blob_hash,
        })
    }

    /// Read a persisted chat file attachment back from the active account's SQLite cold blob store.
    pub fn read_chat_attachment(&self, blob_hash: &str) -> Result<Option<Vec<u8>>, String> {
        let (account_id, generation) = {
            let guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
            let active = guard
                .as_ref()
                .ok_or_else(|| "Unlock your wallet first.".to_string())?;
            (active.summary.account_id.clone(), active.summary.generation)
        };
        self.engine
            .block_on(self.engine.read_blob(&account_id, generation, blob_hash.to_string()))
            .map_err(|e| format!("Failed to read chat attachment: {e}"))
    }

    /// Persist an incoming peer chat message received from the `handcash-chat` messagebox.
    pub fn receive_chat_message(
        &self,
        peer_id: &str,
        text: &str,
        sent_at_ms: i64,
        dedupe_id: Option<&str>,
    ) -> Result<bool, String> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Ok(false);
        }
        let key = self.messages_storage_key();
        let inserted = self.durable
            .update_json::<Vec<ChatMessageEntry>, _, _>(&key, Vec::new, |all| {
                let msg_id = dedupe_id
                    .map(|d| format!("in-{d}"))
                    .unwrap_or_else(|| format!("in-{sent_at_ms}-{}", all.len() + 1));
                if all.iter().any(|m| m.id == msg_id) {
                    return Ok(false);
                }
                all.push(ChatMessageEntry {
                    id: msg_id,
                    peer_id: peer_id.to_string(),
                    direction: "in".into(),
                    text: trimmed.to_string(),
                    at: if sent_at_ms > 0 { sent_at_ms } else { now_ms() },
                    attachment: None,
                });
                if all.len() > 2000 {
                    let drain = all.len() - 2000;
                    all.drain(..drain);
                }
                Ok(true)
            })
            .map_err(|_| "Failed to save incoming chat message.".to_string())?;
        if inserted {
            self.notify_snapshot_changed();
        }
        Ok(inserted)
    }

    pub fn send_chat_message(
        &self,
        peer_id: &str,
        text: &str,
    ) -> Result<ChatMessageEntry, String> {
        self.send_chat_message_with_attachment(peer_id, text, None)
    }

    /// Persist a chat message and optional file attachment (stored in SQLite cold blobs)
    /// to wallet storage.
    pub fn send_chat_message_with_attachment(
        &self,
        peer_id: &str,
        text: &str,
        attachment: Option<(&str, &str, &[u8])>,
    ) -> Result<ChatMessageEntry, String> {
        let trimmed = text.trim();
        if trimmed.is_empty() && attachment.is_none() {
            return Err("Message cannot be empty.".into());
        }
        let attachment_meta = match attachment {
            Some((filename, mime_type, bytes)) => {
                Some(self.store_chat_attachment(filename, mime_type, bytes)?)
            }
            None => None,
        };
        let key = self.messages_storage_key();
        let now = now_ms();
        self.durable
            .update_json::<Vec<ChatMessageEntry>, _, _>(&key, Vec::new, |all| {
                let entry = ChatMessageEntry {
                    id: format!("msg-{now}-{}", all.len() + 1),
                    peer_id: peer_id.to_string(),
                    direction: "out".into(),
                    text: trimmed.to_string(),
                    at: now,
                    attachment: attachment_meta,
                };
                all.push(entry.clone());
                Ok(entry)
            })
            .map_err(|_| "Failed to save message.".to_string())
    }

    // ── Developer Keys (`src/wallet/devKeys.ts`) ──

    fn dev_keys_storage_key(&self) -> String {
        self.account_local_key("handcash.devKeys.v1")
            .unwrap_or_else(|| "handcash.devKeys.v1".to_string())
    }

    pub fn list_dev_keys(&self) -> Vec<DevKeyRecord> {
        let key = self.dev_keys_storage_key();
        let Some(raw) = self.durable.get(&key) else {
            return Vec::new();
        };
        let mut list: Vec<DevKeyRecord> = serde_json::from_str(&raw).unwrap_or_default();
        list.sort_by_key(|k| std::cmp::Reverse(k.created_at));
        list
    }

    pub fn create_dev_key(&self, label: &str) -> Result<(DevKeyRecord, String), String> {
        let wrap = generate_wrap_secret();
        let sk_bytes = sha256(format!("handcash.devKey.v1|{}|{}", wrap.as_str(), now_ms()).as_bytes());
        let sk_hex = encode_hex(&sk_bytes);
        let sk = handcash_primitives::keys::SecretKeyBytes::from_hex(&sk_hex)
            .map_err(|e| e.to_string())?;
        let pub_hex = sk.public_key_hex().map_err(|e| e.to_string())?;
        let now = now_ms();
        let clean_label = if label.trim().is_empty() {
            format!("Server key #{}", self.list_dev_keys().len() + 1)
        } else {
            label.trim().to_string()
        };
        let rec = DevKeyRecord {
            id: format!("dk-{now}"),
            public_key: pub_hex.clone(),
            created_at: now,
            label: clean_label,
        };
        let key = self.dev_keys_storage_key();
        self.durable
            .update_json::<Vec<DevKeyRecord>, _, _>(&key, Vec::new, |list| {
                list.insert(0, rec.clone());
                Ok(())
            })
            .map_err(|_| "Could not save developer key.".to_string())?;
        let env_export = format!(
            "HANDCASH_DEV_PRIVATE_KEY={sk_hex}\nHANDCASH_DEV_PUBLIC_KEY={pub_hex}"
        );
        Ok((rec, env_export))
    }

    pub fn remove_dev_key(&self, id: &str) -> Result<(), String> {
        let key = self.dev_keys_storage_key();
        self.durable
            .update_json::<Vec<DevKeyRecord>, _, _>(&key, Vec::new, |list| {
                list.retain(|k| k.id != id);
                Ok(())
            })
    }
}

/// 1:1 port of `keyGroups` in `src/wallet/identityCards.ts`.
pub fn key_groups(key: &str) -> Vec<String> {
    let k = key.trim().to_ascii_lowercase();
    let hex = if k.len() > 32 {
        format!("{}{}", &k[..16], &k[k.len() - 16..])
    } else {
        k
    };
    hex.as_bytes()
        .chunks(4)
        .map(|c| String::from_utf8_lossy(c).to_string())
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdentityCardItem {
    pub id: String,
    pub kind: &'static str,
    pub title: String,
    pub groups: Vec<String>,
    pub holder: String,
    pub identity_key: String,
    pub own: bool,
    pub ipt_asset_id: Option<String>,
    pub ipt_outpoint: Option<String>,
    pub handle: Option<String>,
    pub is_default: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountProfileView {
    pub identity_key: String,
    pub name: String,
    pub description: String,
    pub image_data_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicIdentityRow {
    pub identity_key: String,
    pub signer: String,
    pub bap_id: String,
    pub name: Option<String>,
    pub description: Option<String>,
    pub image_data_url: Option<String>,
    pub profile_source: Option<String>,
    pub is_selected_issuer: bool,
    pub is_presented: bool,
    pub bap_published: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicIdentitiesView {
    pub rows: Vec<PublicIdentityRow>,
    pub selected_issuer: String,
    pub presented_key: Option<String>,
    pub signs_issuance: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteEntry {
    pub id: String,
    pub body: String,
    #[serde(alias = "savedAt")]
    pub saved_at: i64,
}

pub fn note_title(body: &str) -> String {
    let first = body
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("Untitled note");
    if first.chars().count() > 48 {
        let head: String = first.chars().take(48).collect();
        format!("{head}…")
    } else {
        first.to_string()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatAttachmentMeta {
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: u64,
    pub blob_hash: String,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatMessageEntry {
    pub id: String,
    pub peer_id: String,
    pub direction: String,
    pub text: String,
    pub at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment: Option<ChatAttachmentMeta>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevKeyRecord {
    pub id: String,
    pub public_key: String,
    pub created_at: i64,
    pub label: String,
}

/// 1:1 port of `historyCryptoSecret` in `src/wallet/historyCryptoSecret.ts`.
pub fn history_crypto_secret(root_key_hex: &str) -> Result<String, String> {
    let clean = root_key_hex
        .trim()
        .strip_prefix("0x")
        .or_else(|| root_key_hex.trim().strip_prefix("0X"))
        .unwrap_or(root_key_hex.trim())
        .to_ascii_lowercase();
    if clean.len() != 64 || !clean.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Root key must be 64 hex characters".into());
    }
    let material = format!("handcash.brc39.v2|{clean}");
    Ok(encode_hex(&sha256(material.as_bytes())))
}

/// 1:1 port of `HistoryBackupPrefs` in `src/wallet/historyBackupPrefs.ts`.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryBackupPrefs {
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_identity_key: Option<String>,
    pub last_uploaded_at: Option<i64>,
    pub last_error: Option<String>,
    pub high_water_spendable_sats: Option<u64>,
    pub high_water_action_count: Option<u64>,
}

impl HistoryBackupPrefs {
    pub fn from_stored(own_raw: Option<&str>, vault_raw: Option<&str>) -> Self {
        let own = own_raw.and_then(|r| serde_json::from_str::<Value>(r).ok());
        let vault = vault_raw.and_then(|r| serde_json::from_str::<Value>(r).ok());
        let extract_url = |v: Option<&Value>| -> Option<String> {
            let v = v?;
            v.get("baseUrl")
                .or_else(|| v.get("customBaseUrl"))
                .and_then(Value::as_str)
                .map(|s| {
                    let trimmed = s.trim().trim_end_matches('/');
                    if trimmed.eq_ignore_ascii_case(crate::health::PUBLIC_BRC_CLOUD_ORIGIN) {
                        SUGGESTED_HISTORY_BACKUP_BASE_URL.to_string()
                    } else {
                        trimmed.to_string()
                    }
                })
        };
        let extract_service_key = |v: Option<&Value>| -> Option<String> {
            let v = v?;
            v.get("serviceIdentityKey")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
        };
        let base_url = extract_url(vault.as_ref())
            .or_else(|| extract_url(own.as_ref()))
            .unwrap_or_default();
        let service_identity_key = extract_service_key(vault.as_ref())
            .or_else(|| extract_service_key(own.as_ref()));
        let Some(parsed) = own.or(vault) else {
            return Self {
                base_url,
                service_identity_key,
                ..Default::default()
            };
        };
        Self {
            base_url,
            service_identity_key,
            last_uploaded_at: parsed.get("lastUploadedAt").and_then(Value::as_i64),
            last_error: parsed
                .get("lastError")
                .and_then(Value::as_str)
                .map(ToString::to_string),
            high_water_spendable_sats: parsed
                .get("highWaterSpendableSats")
                .and_then(Value::as_u64),
            high_water_action_count: parsed
                .get("highWaterActionCount")
                .and_then(Value::as_u64),
        }
    }

    /// Effective configured cloud backup URL, or empty string when opted out (file-only mode).
    /// 1:1 with `resolveHistoryBackupBaseUrl` in `src/wallet/historyBackupPrefs.ts`.
    pub fn effective_base_url(&self) -> &str {
        self.base_url.trim().trim_end_matches('/')
    }

    pub fn is_cloud_enabled(&self) -> bool {
        !self.effective_base_url().is_empty()
    }

    pub fn is_custom_host(&self) -> bool {
        let trimmed = self.base_url.trim().trim_end_matches('/');
        !trimmed.is_empty() && trimmed != SUGGESTED_HISTORY_BACKUP_BASE_URL
    }

    pub fn to_json_string(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".into())
    }
}

pub const MIN_REMOTE_BYTES_TO_PROTECT: u64 = 256;
pub const SPENDABLE_COMPARE_MARGIN_SATS: u64 = 2_000;

/// 1:1 port of `decideHistoryPush` in `src/wallet/historyEmptyGuard.ts`.
#[allow(clippy::too_many_arguments)]
pub fn decide_history_push(
    remote_exists: bool,
    remote_bytes: Option<u64>,
    local_looks_empty: bool,
    local_spendable_sats: u64,
    local_action_count: u64,
    remote_spendable_sats: Option<u64>,
    remote_action_count: Option<u64>,
    high_water_spendable_sats: Option<u64>,
    high_water_action_count: Option<u64>,
    force: bool,
) -> Result<(), String> {
    if force {
        return Ok(());
    }
    let remote_protected =
        remote_exists && remote_bytes.map(|b| b >= MIN_REMOTE_BYTES_TO_PROTECT).unwrap_or(true);
    if local_looks_empty && remote_protected {
        return Err("refuse empty localState overwrite of remote BRC-39".into());
    }
    if remote_protected && (remote_spendable_sats.is_none() || remote_action_count.is_none()) {
        return Err(
            "refuse overwrite of remote BRC-39 with incomplete richness metadata".into(),
        );
    }
    let check_against = |base_sats: Option<u64>,
                         base_actions: Option<u64>,
                         label: &str|
     -> Result<(), String> {
        let Some(rich) = base_sats else {
            return Ok(());
        };
        if local_spendable_sats.saturating_add(SPENDABLE_COMPARE_MARGIN_SATS) >= rich {
            return Ok(());
        }
        if let Some(prior_act) = base_actions {
            if local_action_count > prior_act {
                return Ok(());
            }
        }
        let act_str = base_actions
            .map(|a| a.to_string())
            .unwrap_or_else(|| "?".into());
        Err(format!(
            "refuse thin local overwrite of {label} (local {local_spendable_sats} sats / {local_action_count} actions vs {rich} sats / {act_str} actions)"
        ))
    };
    check_against(remote_spendable_sats, remote_action_count, "richer remote BRC-39")?;
    check_against(
        high_water_spendable_sats,
        high_water_action_count,
        "spendable high-water",
    )?;
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceWalletRow {
    pub device_id: String,
    pub label: String,
    pub platform: String,
    pub peer_base_url: Option<String>,
    pub is_local: bool,
    pub identity_key: String,
    pub address: Option<String>,
    pub last_seen_at: Option<i64>,
    pub online: bool,
    pub linked_at: Option<i64>,
    pub link_mode: String,
}

// ── Built-in Signed Chart Apps (`src/apps/builtin/*`) ──

const CHART_HASHES_JSON: &str = include_str!("../assets/apps/hashes.json");
const CHART_PAYMENT_REQUEST_JSON: &str =
    include_str!("../assets/apps/payment-request.json");
const CHART_TIP_JAR_JSON: &str = include_str!("../assets/apps/tip-jar.json");
const CHART_SPLIT_BILL_JSON: &str = include_str!("../assets/apps/split-bill.json");
const CHART_SEND_ITEM_JSON: &str = include_str!("../assets/apps/send-item.json");
const CHART_MESSAGE_BOX_JSON: &str = include_str!("../assets/apps/message-box.json");

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuiltinChartApp {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub version: String,
    pub author_name: String,
    pub author_identity_key: String,
    pub initial_state: String,
    pub verified: bool,
    pub effects: Vec<(bool, String)>,
    pub raw_json: Value,
}

fn describe_chart_effect(effect: &Value) -> (bool, String) {
    let kind = effect.get("kind").and_then(Value::as_str).unwrap_or("action");
    match kind {
        "requestPayment" => (true, "Send a Bitcoin SV payment request to a friend".into()),
        "sendPayment" => (true, "Send Bitcoin SV after you approve the amount".into()),
        "sendItem" => (true, "Transfer a 1Sat item you choose after approval".into()),
        "readBox" | "listMessages" => (false, "Read messages from your message box".into()),
        "sendMessage" => (true, "Send a signed message to a friend".into()),
        other => (true, format!("Run wallet effect '{other}'")),
    }
}

/// Canonical JSON serializer matching `src/apps/chartSignature.ts` (`HC-S36-01`).
fn canonical_chart_json(val: &Value) -> Result<String, String> {
    match val {
        Value::Null => Ok("null".to_string()),
        Value::Bool(b) => Ok(if *b { "true" } else { "false" }.to_string()),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(i.to_string())
            } else if let Some(u) = n.as_u64() {
                Ok(u.to_string())
            } else {
                Err("Charts hold integers only".to_string())
            }
        }
        Value::String(s) => serde_json::to_string(s).map_err(|e| e.to_string()),
        Value::Array(arr) => {
            let mut out = String::from("[");
            for (idx, item) in arr.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                out.push_str(&canonical_chart_json(item)?);
            }
            out.push(']');
            Ok(out)
        }
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
            let mut out = String::from("{");
            for (idx, (k, v)) in entries.into_iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).map_err(|e| e.to_string())?);
                out.push(':');
                out.push_str(&canonical_chart_json(v)?);
            }
            out.push('}');
            Ok(out)
        }
    }
}

/// Verify a chart-app's canonical SHA-256 hash and author ECDSA secp256k1 DER signature (`HC-S36-01`).
pub fn verify_chart_app_signature(val: &Value, pinned_hash: Option<&str>) -> bool {
    let Some(obj) = val.as_object() else {
        return false;
    };
    let Some(sig_hex) = obj.get("signature").and_then(Value::as_str) else {
        return false;
    };
    let Some(author_key_hex) = obj
        .get("author")
        .and_then(|a| a.get("identityKey"))
        .and_then(Value::as_str)
    else {
        return false;
    };
    if obj.get("format").and_then(Value::as_str) != Some("chart-app/1") {
        return false;
    }
    let mut unsigned = obj.clone();
    unsigned.remove("signature");
    let Ok(canon) = canonical_chart_json(&Value::Object(unsigned)) else {
        return false;
    };
    let hash_hex = encode_hex(&sha256(canon.as_bytes()));
    if let Some(expected) = pinned_hash {
        if !expected.eq_ignore_ascii_case(&hash_hex) {
            return false;
        }
    }
    let preimage = format!("chart-app/1
{hash_hex}");
    let digest = sha256(preimage.as_bytes());
    let Ok(pub_bytes) = decode_hex(author_key_hex.trim()) else {
        return false;
    };
    let Ok(sig_bytes) = decode_hex(sig_hex.trim()) else {
        return false;
    };
    verify_ecdsa_der(&pub_bytes, &digest, &sig_bytes).unwrap_or(false)
}

pub fn load_builtin_chart_apps() -> Vec<BuiltinChartApp> {
    let hashes: HashMap<String, String> =
        serde_json::from_str(CHART_HASHES_JSON).unwrap_or_default();
    let raw_list = [
        CHART_PAYMENT_REQUEST_JSON,
        CHART_TIP_JAR_JSON,
        CHART_SPLIT_BILL_JSON,
        CHART_SEND_ITEM_JSON,
        CHART_MESSAGE_BOX_JSON,
    ];
    let mut apps = Vec::with_capacity(raw_list.len());
    for raw_str in raw_list {
        let Ok(val) = serde_json::from_str::<Value>(raw_str) else {
            continue;
        };
        let id = val
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("app")
            .to_string();
        let name = val
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(&id)
            .to_string();
        let summary = val
            .get("summary")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let version = val
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or("1.0.0")
            .to_string();
        let author = val.get("author");
        let author_name = author
            .and_then(|a| a.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("HandCash")
            .to_string();
        let author_identity_key = author
            .and_then(|a| a.get("identityKey"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let initial_state = val
            .get("initial")
            .and_then(Value::as_str)
            .unwrap_or("compose")
            .to_string();
        let verified = hashes
            .get(&id)
            .is_some_and(|pinned| verify_chart_app_signature(&val, Some(pinned.as_str())));
        let mut effects = Vec::new();
        if let Some(eff_obj) = val.get("effects").and_then(Value::as_object) {
            for eff in eff_obj.values() {
                let line = describe_chart_effect(eff);
                if !effects.contains(&line) {
                    effects.push(line);
                }
            }
        }
        apps.push(BuiltinChartApp {
            id,
            name,
            summary,
            version,
            author_name,
            author_identity_key,
            initial_state,
            verified,
            effects,
            raw_json: val,
        });
    }
    apps
}

pub fn copy_to_clipboard(text: &str) -> Result<(), String> {
    crate::platform::copy_to_clipboard(text)
}

/// Copy a custody secret (recovery phrase, root key, BRC-140 slice) with short-TTL auto-clear (HC-S47-02).
pub fn copy_secret_to_clipboard(text: &str) -> Result<(), String> {
    crate::platform::copy_secret_to_clipboard(text)
}

/// Idle auto-lock timeout matching `src/App.tsx` (`AUTO_LOCK_IDLE_MS = 15 * 60 * 1000`) (HC-S45-02).
pub const AUTO_LOCK_IDLE_MS: u64 = 15 * 60 * 1000;

/// Background/hidden grace period before auto-locking matching `src/App.tsx` (`HIDE_LOCK_GRACE_MS = 5 * 60 * 1000`) (HC-S45-02).
pub const AUTO_LOCK_HIDE_GRACE_MS: u64 = 5 * 60 * 1000;

/// Pure idle + window-visibility auto-lock tracker shared by `handcash-aeon` and `handcash-desktop` (HC-S45-02).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutoLockTracker {
    last_activity_ms: u64,
    hidden_since_ms: Option<u64>,
    idle_ms: u64,
    hide_grace_ms: u64,
}

impl AutoLockTracker {
    pub fn new(now_ms: u64) -> Self {
        Self::with_timeouts(now_ms, AUTO_LOCK_IDLE_MS, AUTO_LOCK_HIDE_GRACE_MS)
    }

    pub fn with_timeouts(now_ms: u64, idle_ms: u64, hide_grace_ms: u64) -> Self {
        Self {
            last_activity_ms: now_ms,
            hidden_since_ms: None,
            idle_ms,
            hide_grace_ms,
        }
    }

    pub fn reset(&mut self, now_ms: u64) {
        self.last_activity_ms = now_ms;
        self.hidden_since_ms = None;
    }

    pub fn record_activity(&mut self, now_ms: u64) {
        self.last_activity_ms = now_ms;
    }

    pub fn set_visible(&mut self, visible: bool, now_ms: u64) {
        if visible {
            self.hidden_since_ms = None;
            self.last_activity_ms = now_ms;
        } else if self.hidden_since_ms.is_none() {
            self.hidden_since_ms = Some(now_ms);
        }
    }

    pub fn should_lock(&self, now_ms: u64, unlocked: bool, auto_unlock_enabled: bool) -> bool {
        if !unlocked || auto_unlock_enabled {
            return false;
        }
        if now_ms.saturating_sub(self.last_activity_ms) >= self.idle_ms {
            return true;
        }
        if let Some(hidden_since) = self.hidden_since_ms {
            if now_ms.saturating_sub(hidden_since) >= self.hide_grace_ms {
                return true;
            }
        }
        false
    }
}

/// Validate a BSV P2PKH address against the active network's version byte:
/// mainnet requires `0x00` (`1...`), testnet requires `0x6f` (`m...`/`n...`) (HC-S30-01, HC-S24-03, HC-S47-03).
pub fn validate_bsv_p2pkh_for_chain(address: &str, chain: &str) -> Result<[u8; 20], String> {
    let (ver, h160) = handcash_primitives::keys::decode_p2pkh_address(address.trim())
        .map_err(|_| "Invalid BSV P2PKH address.".to_string())?;
    let is_main = chain.eq_ignore_ascii_case("main") || chain.eq_ignore_ascii_case("mainnet");
    let expected = if is_main { 0x00u8 } else { 0x6fu8 };
    if ver != expected {
        return Err(if is_main {
            "Testnet BSV address cannot be used on mainnet.".into()
        } else {
            "Mainnet BSV address cannot be used on testnet.".into()
        });
    }
    Ok(h160)
}

/// Build a P2PKH locking script after verifying the address version byte matches `chain`.
pub fn bsv_address_to_locking_script_for_chain(
    address: &str,
    chain: &str,
) -> Result<Vec<u8>, String> {
    let h160 = validate_bsv_p2pkh_for_chain(address, chain)?;
    Ok(handcash_bitcoin::signer::p2pkh_locking_script(&h160))
}

pub fn render_qr_svg(data: &str) -> String {
    match QrCode::new(data.as_bytes()) {
        Ok(code) => code
            .render::<svg::Color>()
            .min_dimensions(168, 168)
            .dark_color(svg::Color("#111418"))
            .light_color(svg::Color("#ffffff"))
            .quiet_zone(true)
            .build(),
        Err(_) => String::new(),
    }
}

pub fn format_bsv(sats: u64) -> String {
    let whole = sats / 100_000_000;
    let frac = sats % 100_000_000;
    format!("{whole}.{frac:08} BSV")
}

pub fn truncate_mid(s: &str, keep: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= keep * 2 + 3 {
        return s.to_string();
    }
    let head: String = chars[..keep].iter().collect();
    let tail: String = chars[chars.len() - keep..].iter().collect();
    format!("{head}…{tail}")
}

pub fn open_external_url(url: &str) -> Result<(), String> {
    crate::platform::open_external_url(url)
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

const MIN_VALID_EPOCH_MS: i64 = 946_684_800_000; // 2000-01-01T00:00:00Z

pub fn format_relative_time(ts_ms: i64, now: i64) -> String {
    if ts_ms <= 0 {
        return "—".into();
    }
    // Normalize Unix seconds (e.g. 1_700_000_000) to milliseconds; reject pre-2000 / epoch-0 garbage.
    let normalized_ms = if (1_000_000_000..100_000_000_000).contains(&ts_ms) {
        ts_ms.saturating_mul(1000)
    } else {
        ts_ms
    };
    if normalized_ms < MIN_VALID_EPOCH_MS {
        return "—".into();
    }
    let diff_secs = (now - normalized_ms).max(0) / 1000;
    if diff_secs < 45 {
        "Just now".into()
    } else if diff_secs < 3600 {
        format!("{}m ago", (diff_secs / 60).max(1))
    } else if diff_secs < 86_400 {
        format!("{}h ago", diff_secs / 3600)
    } else if diff_secs < 86_400 * 30 {
        format!("{}d ago", diff_secs / 86_400)
    } else if diff_secs < 86_400 * 365 {
        format!("{}mo ago", (diff_secs / (86_400 * 30)).max(1))
    } else {
        format!("{}y ago", (diff_secs / (86_400 * 365)).max(1))
    }
}

pub fn tx_explorer_url(txid: &str, chain: &str) -> String {
    if chain == "test" {
        format!("https://test.whatsonchain.com/tx/{txid}")
    } else {
        format!("https://whatsonchain.com/tx/{txid}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(outpoint: &str, origin: &str) -> ItemCardRow {
        ItemCardRow {
            outpoint: outpoint.to_string(),
            origin_outpoint: origin.to_string(),
            basket: "1sat".to_string(),
            authenticity_status: "unknown".to_string(),
            authenticity_reason: None,
            verified_at_ms: None,
            issuer_key: None,
            name: "x".to_string(),
            mime: "image/png".to_string(),
            art_blob_hash: None,
            sort_key: 0,
        }
    }

    #[test]
    fn coin_balance_mirrors_ts_balance_of() {
        let raw = r#"{
            "coins": {
                "aa:0": {"litoshi": "299439", "source": "received", "proven": true},
                "bb:1": {"litoshi": "557538", "source": "received", "phase": {"kind": "unchecked"}},
                "cc:0": {"litoshi": "100", "source": "claim"},
                "dd:1": {"litoshi": "40", "source": "change"},
                "ee:1": {"litoshi": "7", "source": "change"},
                "ff:0": {"litoshi": "1000", "source": "received", "proven": true}
            },
            "payments": {
                "dd": {"status": "sent", "inputs": ["ff:0"]},
                "ee": {"status": "signed", "inputs": []}
            },
            "migrated": true
        }"#;
        assert_eq!(coin_spendable_units(raw), 299_439 + 100 + 40);
        assert_eq!(coin_spendable_units("not json"), 0);
        assert_eq!(coin_spendable_units(r#"{"coins":{},"payments":{}}"#), 0);
    }

    #[test]
    fn format_relative_time_handles_seconds_epoch_zero_and_years() {
        let now = 1_796_243_300_000i64; // 2026-12-02 in ms
        assert_eq!(format_relative_time(0, now), "—");
        assert_eq!(format_relative_time(-5, now), "—");
        // Synthetic idx fallback (1, 2, 3...) or near-epoch-0 must never print 640+mo ago.
        assert_eq!(format_relative_time(1, now), "—");
        assert_eq!(format_relative_time(42, now), "—");
        // Unix seconds (e.g. 10 minutes ago in seconds) must normalize to ms.
        let ten_min_ago_secs = (now / 1000) - 600;
        assert_eq!(format_relative_time(ten_min_ago_secs, now), "10m ago");
        // Normal ms timestamps.
        assert_eq!(format_relative_time(now - 20_000, now), "Just now");
        assert_eq!(format_relative_time(now - 3_600_000 * 3, now), "3h ago");
        assert_eq!(format_relative_time(now - 86_400_000 * 5, now), "5d ago");
        assert_eq!(format_relative_time(now - 86_400_000 * 65, now), "2mo ago");
        assert_eq!(format_relative_time(now - 86_400_000 * 400, now), "1y ago");
    }

    #[test]
    fn coin_formatting_matches_ts() {
        assert_eq!(format_coin(2_226_675, 8), "0.02226675");
        assert_eq!(format_coin(100_000_000, 8), "1");
        assert_eq!(format_coin(150_000_000, 8), "1.5");
        assert_eq!(format_coin(0, 8), "0");
        assert_eq!(format_coin_short(2_226_675, 8), "0.02227");
        assert_eq!(format_coin_short(860_706, 8), "0.008607");
        assert_eq!(format_coin_short(150_000_000, 8), "1.5");
        assert_eq!(format_coin_short(123_456_000_000, 8), "1235");
        assert_eq!(format_coin_short(0, 8), "0");
    }

    #[test]
    fn item_art_cache_fills_by_origin() {
        assert_eq!(origin_art_key(" ABC.0 "), "abc_0");
        assert_eq!(origin_art_key("abc_1"), "abc_1");
        let raw = r#"{"abc_0":{"mime":"image/png","b64":"QUJD","at":1},
                      "def_2":{"mime":"text/plain","b64":"QUJD","at":1}}"#;
        let items = vec![
            item("out.1", "ABC.0"),
            item("def.2", "def_2"),
            item("have.0", "abc_0"),
        ];
        let mut art: HashMap<String, Arc<str>> = HashMap::new();
        art.insert("have.0".to_string(), Arc::from("data:keep"));
        fill_item_art_from_cache(raw, &items, &mut art);
        assert_eq!(
            art.get("out.1").map(|s| s.as_ref()),
            Some("data:image/png;base64,QUJD")
        );
        assert!(!art.contains_key("def.2"));
        assert_eq!(art.get("have.0").map(|s| s.as_ref()), Some("data:keep"));
    }

    #[test]
    fn extract_ord_image_from_tx_source_reads_raw_tx_inscription() {
        let png = [0x89u8, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x01, 0x02];
        let mut ord_script = vec![0x00, 0x63, 3];
        ord_script.extend_from_slice(b"ord");
        ord_script.push(0x51); // field 1 = content-type
        ord_script.push(9);
        ord_script.extend_from_slice(b"image/png");
        ord_script.push(0x00); // body separator
        ord_script.push(png.len() as u8);
        ord_script.extend_from_slice(&png);
        ord_script.push(0x68); // OP_ENDIF
        let tx = Transaction {
            version: 1,
            inputs: Vec::new(),
            outputs: vec![
                TxOutput {
                    satoshis: 1,
                    locking_script: ord_script,
                },
                TxOutput {
                    satoshis: 1000,
                    locking_script: vec![0x51],
                },
            ],
            lock_time: 0,
        };
        let raw = tx.to_bytes().expect("raw tx");
        let txid = tx.txid_hex().expect("txid");
        let (mime, body) =
            extract_ord_image_from_tx_source("raw_tx", &raw, &txid, 0).expect("png extracted");
        assert_eq!(mime, "image/png");
        assert_eq!(body, png);
        assert!(extract_ord_image_from_tx_source("raw_tx", &raw, &txid, 1).is_none());
    }

    #[test]
    fn inscription_resolution_enriches_origin_identity_and_art_lookup() {
        let tx_tip = "11".repeat(32);
        let tx_orig = "22".repeat(32);
        let tx_media = "33".repeat(32);
        let tip = format!("{tx_tip}.0");
        let mut row = item(&tip, &tip);
        row.name = "1sat #42".into();
        let mut items = vec![row];
        let mut meta = HashMap::new();
        let res_raw = serde_json::json!({
            tip.clone(): {
                "origin": format!("{tx_orig}_0"),
                "content": format!("{tx_media}_0"),
                "name": "Pixel Fox #7",
                "app": "Haste",
                "collectionId": "col-foxes",
                "signer": "1FoxSignerAddr",
                "mimeType": "image/png",
                "traits": []
            }
        })
        .to_string();
        apply_inscription_resolutions(&res_raw, &mut items, &mut meta);
        assert_eq!(items[0].origin_outpoint, format!("{tx_orig}.0"));
        assert_eq!(items[0].name, "Pixel Fox #7");
        assert_eq!(items[0].mime, "image/png");
        let m = meta.get(&tip).unwrap();
        assert_eq!(m.app.as_deref(), Some("Haste"));
        assert_eq!(m.collection_id.as_deref(), Some("col-foxes"));
        assert_eq!(m.signer.as_deref(), Some("1FoxSignerAddr"));
        assert_eq!(m.media_origin.as_deref(), Some(format!("{tx_media}_0").as_str()));

        let art_raw = serde_json::json!({
            format!("{tx_media}_0"): { "mime": "image/png", "b64": "QUJD", "at": 1 }
        })
        .to_string();
        let mut art: HashMap<String, Arc<str>> = HashMap::new();
        fill_item_art_from_cache_with_meta(&art_raw, &items, &meta, &mut art);
        assert_eq!(
            art.get(&tip).map(|s| s.as_ref()),
            Some("data:image/png;base64,QUJD")
        );
    }

    #[test]
    fn history_crypto_secret_matches_ts_sha256_vector() {
        let key = "0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20";
        let secret = history_crypto_secret(key).unwrap();
        assert_eq!(secret.len(), 64);
        assert_eq!(
            secret,
            history_crypto_secret(&format!("0x{}", key.to_uppercase())).unwrap()
        );
        assert!(history_crypto_secret("not-a-key").is_err());
    }

    #[test]
    fn decide_history_push_enforces_empty_and_thin_overwrite_guards() {
        // Empty local over non-empty remote is refused unless forced
        assert!(decide_history_push(
            true,
            Some(1024),
            true,
            0,
            0,
            Some(50_000),
            Some(5),
            None,
            None,
            false
        )
        .is_err());
        assert!(decide_history_push(
            true,
            Some(1024),
            true,
            0,
            0,
            Some(50_000),
            Some(5),
            None,
            None,
            true
        )
        .is_ok());

        // Thinner local balance without a higher action count is refused
        assert!(decide_history_push(
            true,
            Some(1024),
            false,
            10_000,
            5,
            Some(50_000),
            Some(5),
            None,
            None,
            false
        )
        .is_err());

        // Thinner local balance WITH a higher action count (coins spent down) is allowed
        assert!(decide_history_push(
            true,
            Some(1024),
            false,
            10_000,
            6,
            Some(50_000),
            Some(5),
            None,
            None,
            false
        )
        .is_ok());
    }

    #[test]
    fn builtin_chart_apps_load_and_verify_all_five() {
        let apps = load_builtin_chart_apps();
        assert_eq!(apps.len(), 5);
        assert!(apps.iter().all(|a| a.verified));
        assert_eq!(apps[0].id, "payment-request");
    }

    #[test]
    fn migrated_collectable_placeholder_replaced_and_extras_issuer_extracted() {
        let tx_tip = "c".repeat(64);
        let tip = format!("{tx_tip}.14");
        let ik = format!("02{}", "ab".repeat(32));
        let mut items = vec![ItemCardRow {
            outpoint: tip.clone(),
            origin_outpoint: tip.clone(),
            basket: "1sat".into(),
            authenticity_status: "brc150".into(),
            authenticity_reason: None,
            verified_at_ms: None,
            issuer_key: None,
            name: "Migrated collectable".into(),
            mime: "application/octet-stream".into(),
            art_blob_hash: None,
            sort_key: 1,
        }];
        let res_raw = serde_json::json!({
            tip.clone(): {
                "origin": format!("{}_0", "d".repeat(64)),
                "name": "Dual Berettas | Contractor",
                "app": "SigmaSkins",
                "signer": "1G8N1C9Rp3DkQScR1FvNfFtXjVDtmo5244",
                "mimeType": "image/png",
                "extras": [
                    { "name": "issuer", "value": ik.clone() },
                    { "name": "bapId", "value": "32fY3nAdH2qLMogchEUGTYDap6XR" }
                ]
            }
        })
        .to_string();
        let mut meta = HashMap::new();
        apply_inscription_resolutions(&res_raw, &mut items, &mut meta);
        assert_eq!(items[0].name, "Dual Berettas | Contractor");
        assert_eq!(items[0].issuer_key.as_deref(), Some(ik.as_str()));
        let m = meta.get(&tip).unwrap();
        assert_eq!(m.app.as_deref(), Some("SigmaSkins"));
        assert_eq!(m.signer.as_deref(), Some("1G8N1C9Rp3DkQScR1FvNfFtXjVDtmo5244"));
        assert_eq!(m.bap_id.as_deref(), Some("32fY3nAdH2qLMogchEUGTYDap6XR"));
    }

    #[test]
    fn parse_brc38_readonly_snapshot_projects_balance_items_and_activity() {
        let tx1 = "a".repeat(64);
        let tx2 = "b".repeat(64);
        let doc = serde_json::json!({
            "tables": {
                "outputBaskets": [
                    { "basketId": 1, "name": "default" },
                    { "basketId": 2, "name": "1sat" }
                ],
                "provenTxs": [
                    { "provenTxId": 10, "txid": tx1 }
                ],
                "transactions": [
                    { "transactionId": 1, "txid": tx1, "provenTxId": 10, "isOutgoing": false, "satoshis": 125000, "description": "Phone receive", "created_at": 1700000001000i64 },
                    { "transactionId": 2, "txid": tx2, "status": "completed", "isOutgoing": true, "satoshis": -25000, "description": "Coffee", "created_at": 1700000002000i64 }
                ],
                "outputs": [
                    { "transactionId": 1, "vout": 0, "basketId": 1, "satoshis": 100000, "spendable": true },
                    { "transactionId": 1, "vout": 1, "basketId": 1, "satoshis": 25000, "spendable": true, "spentBy": 2 },
                    { "transactionId": 2, "vout": 0, "basketId": 2, "satoshis": 1, "spendable": true }
                ]
            }
        })
        .to_string();
        let snap = parse_brc38_readonly_snapshot(&doc, "main").unwrap();
        assert_eq!(snap.balance.displayed_sats, 100_000);
        assert_eq!(snap.balance.spendable_sats, 100_000);
        assert_eq!(snap.balance.spendable_utxo_count, 1);
        assert_eq!(snap.balance.item_count, 1);
        assert_eq!(snap.items.len(), 1);
        assert_eq!(snap.items[0].outpoint, format!("{tx2}.0"));
        assert_eq!(snap.activity.len(), 2);
        assert_eq!(snap.activity[0].title, "Coffee");
    }

    #[test]
    fn other_crypto_held_coins_and_market_cache_prices_load_consistently() {
        let tmp = std::env::temp_dir().join(format!("hc-other-coins-{}", now_ms()));
        let _ = std::fs::remove_dir_all(&tmp);
        let svc = AppServices::open_in(tmp.clone(), false).expect("open services");
        let (summary, _) = svc
            .create_vault("alice", "TestPass123!", "main")
            .expect("create vault");
        let ik = summary.identity_key.clone();
        // Write legacy wltc record (no ltc record yet) + bch + arcUsd (6 decimals)
        let wltc_key = format!("handcash.wltc.v1:wallet:main:0:{ik}");
        svc.durable.set(
            &wltc_key,
            r#"{"coins":{"tx1:0":{"litoshi":"50000000","source":"received","proven":true}},"payments":{}}"# ,
            false,
        );
        let arc_key = format!("handcash.arcUsd.v1:wallet:main:0:{ik}");
        svc.durable.set(&arc_key, r#"{"spendable":"12500000","updatedAt":1700000000000}"#, false);
        let held = svc.read_held_coins(&summary);
        assert_eq!(held.ltc, 50_000_000);
        assert_eq!(held.arc_usd, 12_500_000);
        assert_eq!(held.units(MarketCoin::ArcUsd), Some(12_500_000));
        assert!(held.any_held());
        assert_eq!(format_coin(held.arc_usd, MarketCoin::ArcUsd.decimals()), "12.5");

        // Hydrate TS market cache prices into FxRates
        svc.durable.set("handcash.brc100.ltcMarket", r#"{"priceUsd":80.0}"#, false);
        let mut fx = FxRates {
            per_bsv: HashMap::from([("usd".into(), 50.0)]),
            usd_per_bsv: 50.0,
            fetched_at_ms: 1,
            coin_usd_prices: HashMap::new(),
        };
        fx.hydrate_coin_prices_from_durable(&svc.durable);
        assert_eq!(fx.coin_price_usd(MarketCoin::Ltc), Some(80.0));
        assert_eq!(fx.coin_price_usd(MarketCoin::ArcUsd), Some(1.0));
        assert_eq!(fx.format_coin_fiat(MarketCoin::Ltc, 50_000_000, FiatCode::Usd).as_deref(), Some("$40.00"));
        assert_eq!(fx.format_coin_fiat(MarketCoin::ArcUsd, 12_500_000, FiatCode::Usd).as_deref(), Some("$12.50"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn apply_usd_cross_rates_populates_non_usd_fiats_from_er_api_payload() {
        let mut per_bsv = HashMap::from([("usd".to_string(), 20.0)]);
        let payload = serde_json::json!({
            "result": "success",
            "rates": { "USD": 1.0, "EUR": 0.92, "JPY": 155.0, "GBP": 0.78, "BAD": -1.0 }
        });
        apply_usd_cross_rates(&mut per_bsv, 20.0, &payload);
        let fx = FxRates {
            per_bsv,
            usd_per_bsv: 20.0,
            fetched_at_ms: 1,
            coin_usd_prices: HashMap::new(),
        };
        assert_eq!(fx.format_sats(100_000_000, FiatCode::Usd).as_deref(), Some("$20.00"));
        assert_eq!(fx.format_sats(100_000_000, FiatCode::Eur).as_deref(), Some("€18.40"));
        assert_eq!(fx.format_sats(100_000_000, FiatCode::Gbp).as_deref(), Some("£15.60"));
        assert_eq!(fx.format_sats(100_000_000, FiatCode::Jpy).as_deref(), Some("¥3,100"));
    }

    #[test]
    fn public_identities_backup_roundtrips_canonical_ts_format_and_pins_profile() {
        let tmp = std::env::temp_dir().join(format!("hc-prof-backup-{}", now_ms()));
        let _ = std::fs::remove_dir_all(&tmp);
        let svc = AppServices::open_in(tmp.clone(), false).expect("open services");
        let (summary, _) = svc
            .create_vault("alice", "TestPass123!", "main")
            .expect("create vault");
        svc.save_public_identity_profile(&summary, &summary.identity_key, "Alice Studio", "Verified bio", None)
            .expect("save profile");
        let exported = svc.export_public_identities_backup_json(&summary).expect("export");
        let parsed: Value = serde_json::from_str(&exported).expect("valid json");
        assert_eq!(parsed.get("kind").and_then(Value::as_str), Some("handcash-public-identities-backup"));
        assert!(parsed.get("identities").and_then(Value::as_array).is_some(), "flat TS store format");
        assert!(parsed.get("store").is_none(), "must not nest store");
        let ik_lower = summary.identity_key.to_ascii_lowercase();
        let prof_rec = parsed.get("profiles").and_then(|p| p.get(&ik_lower)).expect("profile record");
        assert!(prof_rec.get("certificate").is_some(), "exports TS IdentityProfileRecord");

        // Wipe local profile entry and index, then restore from TS-format backup.
        let ek = format!("handcash.identityProfiles.v1:main:{ik_lower}");
        let idx = "handcash.identityProfiles.v1:main";
        svc.durable.remove(&ek);
        svc.durable.remove(idx);
        assert!(svc.identity_profile_for("main", &ik_lower).is_none());

        let msg = svc.restore_public_identities_backup_json(&summary, &exported).expect("restore");
        assert!(msg.contains("1"), "{msg}");
        let restored = svc.identity_profile_for("main", &ik_lower).expect("profile restored");
        assert_eq!(restored.name, "Alice Studio");
        assert_eq!(restored.description, "Verified bio");
        let idx_raw = svc.durable.get(idx).expect("index updated");
        assert!(idx_raw.contains(&ik_lower));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn resolve_send_recipient_supports_p2pkh_peerpay_and_friend_handles() {
        let tmp = std::env::temp_dir().join(format!("hc-send-rec-{}", now_ms()));
        let _ = std::fs::remove_dir_all(&tmp);
        let svc = AppServices::open_in(tmp.clone(), true).expect("open services");
        let (summary, _) = svc
            .create_vault("alice", "TestPass123!", "test")
            .expect("create vault");
        let deriver = {
            let g = svc.session.lock().unwrap();
            g.as_ref().unwrap().deriver.clone()
        };
        let peer_ik = summary.identity_key.clone();
        // 1. P2PKH address (must match active testnet 0x6f version; mainnet 0x00 is rejected)
        assert!(
            svc.resolve_send_recipient("1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa", &deriver)
                .is_err(),
            "mainnet P2PKH must be rejected on testnet"
        );
        let test_addr = summary.address.clone();
        let (s1, cp1) = svc.resolve_send_recipient(&test_addr, &deriver).unwrap();
        assert_eq!(s1.len(), 25);
        assert_eq!(cp1.as_deref(), Some(test_addr.as_str()));
        // 2. PeerPay URI
        let (s2, cp2) = svc
            .resolve_send_recipient(&format!("peerpay:{peer_ik}"), &deriver)
            .unwrap();
        assert_eq!(s2.len(), 25);
        assert_eq!(cp2.as_deref(), Some(peer_ik.as_str()));
        // 3. Unresolved handle returns truthful error
        assert!(svc.resolve_send_recipient("$nobody", &deriver).is_err());
        // 4. Resolved friend handle derives BRC-29 P2PKH script
        svc.add_friend(&peer_ik, Some("bob")).unwrap();
        let (s3, cp3) = svc.resolve_send_recipient("$bob", &deriver).unwrap();
        assert_eq!(s3.len(), 25);
        assert_eq!(cp3.as_deref(), Some("$bob"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn mainnet_native_send_transfer_burn_and_brc100_are_not_gated() {
        let tmp = std::env::temp_dir().join(format!("hc-mainnet-ungated-{}", now_ms()));
        let _ = std::fs::remove_dir_all(&tmp);
        let svc = AppServices::open_in(tmp.clone(), false).expect("open services");
        svc.create_vault("alice", "TestPass123!", "main")
            .expect("create mainnet vault");
        let rt = svc.engine.runtime_handle();
        let send_err = rt
            .block_on(svc.send_bsv_async("1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa", 1_000, ""))
            .unwrap_err();
        assert!(!send_err.contains("gated"), "unexpected gate error: {send_err}");
        let xfer_err = rt
            .block_on(svc.transfer_collectables_async(
                &[format!("{}.0", "aa".repeat(32))],
                "1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa",
                "",
            ))
            .unwrap_err();
        assert!(!xfer_err.contains("gated"), "unexpected gate error: {xfer_err}");
        let burn_err = rt
            .block_on(svc.burn_collectables_async(&[format!("{}.0", "aa".repeat(32))], ""))
            .unwrap_err();
        assert!(!burn_err.contains("gated"), "unexpected gate error: {burn_err}");
        let act_err = rt
            .block_on(svc.create_brc100_action_async(
                vec![handcash_engine::SendOutputSpec { locking_script: vec![0x6a], satoshis: 1000 }],
                "test".into(),
                None,
                false,
            ))
            .unwrap_err();
        assert!(!act_err.contains("gated"), "unexpected gate error: {act_err}");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn viewed_account_is_not_taken_when_pre_send_checks_or_gates_fail() {
        let tmp_main = std::env::temp_dir().join(format!("hc-pre-send-main-{}", now_ms()));
        let _ = std::fs::remove_dir_all(&tmp_main);
        let svc = AppServices::open_in(tmp_main.clone(), false).expect("open services");
        let (a0, _) = svc
            .create_vault("alice", "TestPass123!", "main")
            .expect("create mainnet vault");
        let (_row1, a1) = svc.create_vault_account().expect("create sub-account 1");
        assert_eq!(a1.account_index, 1);

        let store_key = format!("{VAULT_ACCOUNTS_PREFIX}{}", a0.identity_key);
        let mut v: Value = serde_json::from_str(&svc.durable.get(&store_key).unwrap()).unwrap();
        if let Some(arr) = v.get_mut("accounts").and_then(Value::as_array_mut) {
            for item in arr.iter_mut() {
                if item.get("index").and_then(Value::as_u64) == Some(0) {
                    item.as_object_mut().unwrap().insert(
                        "holding".into(),
                        serde_json::json!({ "kind": "elsewhere", "deviceId": "phone-1" }),
                    );
                }
            }
        }
        svc.durable.set(&store_key, &v.to_string(), false);
        svc.set_persisted_viewed_account_index(Some(0));
        svc.set_network_disabled(true);

        let rt = svc.engine.runtime_handle();
        let op = format!("{}.0", "aa".repeat(32));
        let valid_addr = "1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa";

        assert!(rt.block_on(svc.send_bsv_async(valid_addr, 0, "")).unwrap_err().contains("greater than 0"));
        assert!(rt.block_on(svc.send_bsv_async("not-a-valid-recipient", 1_000, "")).unwrap_err().contains("valid BSV address"));
        assert!(rt.block_on(svc.transfer_collectables_async(&[], valid_addr, "")).unwrap_err().contains("Select at least one collectable"));
        assert!(rt.block_on(svc.transfer_collectables_async(&[op.clone()], "$unknownhandle", "")).unwrap_err().contains("not in your contacts yet"));
        assert!(rt.block_on(svc.burn_collectables_async(&[], "")).unwrap_err().contains("Select at least one collectable"));
        assert!(rt.block_on(svc.create_brc100_action_async(Vec::new(), "test".into(), None, false)).unwrap_err().contains("at least one output"));
        assert!(rt.block_on(svc.create_brc100_action_async(vec![handcash_engine::SendOutputSpec { locking_script: vec![0x6a], satoshis: 0 }], "test".into(), None, false)).unwrap_err().contains("greater than 0"));
        assert_eq!(svc.persisted_viewed_account_index(), Some(0));
        assert_eq!(svc.current_session_summary().unwrap().account_index, 1);

        svc.lock();
        assert!(rt.block_on(svc.send_bsv_async(valid_addr, 1_000, "")).unwrap_err().contains("Unlock your wallet first"));
        assert!(rt.block_on(svc.transfer_collectables_async(&[op.clone()], valid_addr, "")).unwrap_err().contains("Unlock your wallet first"));
        assert!(rt.block_on(svc.burn_collectables_async(&[op.clone()], "")).unwrap_err().contains("Unlock your wallet first"));
        assert!(rt.block_on(svc.create_brc100_action_async(vec![handcash_engine::SendOutputSpec { locking_script: vec![0x6a], satoshis: 1 }], "test".into(), None, false)).unwrap_err().contains("Unlock your wallet first"));
        svc.unlock_with_password("TestPass123!").expect("re-unlock vault");
        assert_eq!(svc.persisted_viewed_account_index(), Some(0));
        assert_eq!(svc.current_session_summary().unwrap().account_index, 1);
        let _ = std::fs::remove_dir_all(&tmp_main);

        let tmp_test = std::env::temp_dir().join(format!("hc-pre-send-test-{}", now_ms()));
        let _ = std::fs::remove_dir_all(&tmp_test);
        let svc_t = AppServices::open_in(tmp_test.clone(), false).expect("open testnet services");
        let (t0, _) = svc_t.create_vault("alice", "TestPass123!", "test").expect("create testnet vault");
        let (_trow1, t1) = svc_t.create_vault_account().expect("create testnet sub-account 1");
        assert_eq!(t1.account_index, 1);
        let t_key = format!("{VAULT_ACCOUNTS_PREFIX}{}", t0.identity_key);
        let mut tv: Value = serde_json::from_str(&svc_t.durable.get(&t_key).unwrap()).unwrap();
        if let Some(arr) = tv.get_mut("accounts").and_then(Value::as_array_mut) {
            for item in arr.iter_mut() {
                if item.get("index").and_then(Value::as_u64) == Some(0) {
                    item.as_object_mut().unwrap().insert(
                        "holding".into(),
                        serde_json::json!({ "kind": "elsewhere", "deviceId": "phone-1" }),
                    );
                }
            }
        }
        svc_t.durable.set(&t_key, &tv.to_string(), false);
        svc_t.set_persisted_viewed_account_index(Some(0));
        svc_t.set_network_disabled(true);
        let rt_t = svc_t.engine.runtime_handle();
        assert!(rt_t.block_on(svc_t.send_bsv_async("not-a-valid-recipient", 1_000, "")).unwrap_err().contains("valid BSV address"));
        assert!(rt_t.block_on(svc_t.transfer_collectables_async(&[op], "$unknownhandle", "")).unwrap_err().contains("not in your contacts yet"));
        assert_eq!(svc_t.persisted_viewed_account_index(), Some(0));
        assert_eq!(svc_t.current_session_summary().unwrap().account_index, 1);
        let _ = std::fs::remove_dir_all(&tmp_test);
    }

    #[test]
    fn large_chat_attachment_persists_to_wallet_storage_across_reopen() {
        let tmp = std::env::temp_dir().join(format!("hc-chat-attach-persist-{}", now_ms()));
        let _ = std::fs::remove_dir_all(&tmp);
        let large_len = 10 * 1024 * 1024 + 19; // > 10 MB file
        let mut payload = vec![0u8; large_len];
        for (i, b) in payload.iter_mut().enumerate() {
            *b = ((i * 17 + 3) & 0xff) as u8;
        }

        let blob_hash = {
            let svc = AppServices::open_in(tmp.clone(), false).expect("open services");
            svc.create_vault("alice", "TestPass123!", "main")
                .expect("create vault");
            let entry = svc
                .send_chat_message_with_attachment(
                    "peer-bob",
                    "Big archive attached",
                    Some(("archive.bin", "application/octet-stream", &payload)),
                )
                .expect("persist large chat attachment");
            let meta = entry.attachment.expect("attachment metadata present");
            assert_eq!(meta.filename, "archive.bin");
            assert_eq!(meta.size_bytes, large_len as u64);
            assert_eq!(meta.blob_hash.len(), 64);
            meta.blob_hash
        };

        // Reopen wallet storage from disk and verify both metadata and full 10 MB blob survived.
        let svc2 = AppServices::open_in(tmp.clone(), false).expect("reopen services");
        svc2.unlock_with_password("TestPass123!").expect("unlock vault");
        let msgs = svc2.list_chat_messages("peer-bob");
        assert_eq!(msgs.len(), 1);
        let meta2 = msgs[0].attachment.as_ref().expect("persisted attachment meta");
        assert_eq!(meta2.blob_hash, blob_hash);
        assert_eq!(meta2.size_bytes, large_len as u64);
        let restored = svc2
            .read_chat_attachment(&meta2.blob_hash)
            .expect("read chat attachment")
            .expect("blob present after reopen");
        assert_eq!(restored.len(), payload.len());
        assert_eq!(restored, payload);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn wallet_selection_and_local_state_persist_across_restarts() {
        let tmp = std::env::temp_dir().join(format!("hc-persist-sel-{}", now_ms()));
        let _ = std::fs::remove_dir_all(&tmp);

        // 1. Create vault, create/switch to sub-account #1, mark hydrated, and persist a viewed
        //    elsewhere-held account #0 with a cached read-only snapshot.
        let (a0_ik, a1_ik, a1_id) = {
            let svc = AppServices::open_in(tmp.clone(), false).expect("open services");
            let (a0, _) = svc
                .create_vault("alice", "TestPass123!", "main")
                .expect("create vault");
            assert!(!svc.has_persisted_local_state(), "brand-new account has no local state yet");

            let (_row1, a1) = svc.create_vault_account().expect("create sub-account 1");
            assert_eq!(a1.account_index, 1);
            assert_ne!(a1.identity_key, a0.identity_key);
            svc.mark_account_hydrated(&a1.account_id);
            assert!(svc.has_persisted_local_state(), "hydrated account reports local state present");

            // Mark a0 as held elsewhere and select it for read-only viewing.
            let store_key = format!("{VAULT_ACCOUNTS_PREFIX}{}", a0.identity_key);
            let mut v: Value = serde_json::from_str(&svc.durable.get(&store_key).unwrap()).unwrap();
            if let Some(arr) = v.get_mut("accounts").and_then(Value::as_array_mut) {
                for item in arr.iter_mut() {
                    if item.get("index").and_then(Value::as_u64) == Some(0) {
                        item.as_object_mut().unwrap().insert(
                            "holding".into(),
                            serde_json::json!({ "kind": "elsewhere", "deviceId": "phone-1" }),
                        );
                    }
                }
            }
            svc.durable.set(&store_key, &v.to_string(), false);
            svc.set_persisted_viewed_account_index(Some(0));
            assert_eq!(svc.persisted_viewed_account_index(), Some(0));

            let cached_snap = WalletSnapshot {
                balance: BalanceSummary {
                    spendable_sats: 42_000,
                    pending_change_sats: 0,
                    displayed_sats: 42_000,
                    spendable_utxo_count: 1,
                    item_count: 0,
                    pending_ingestion_sats: 0,
                    pending_ingestion_count: 0,
                },
                ..Default::default()
            };
            svc.save_persisted_viewed_snapshot(&a0.account_id, &cached_snap);
            (a0.identity_key, a1.identity_key, a1.account_id)
        };

        // 2. Reopen from disk (cold restart) and unlock: active signing account #1, its hydration
        //    state, viewed account #0 selection, and viewed account cached snapshot must all restore.
        let svc2 = AppServices::open_in(tmp.clone(), false).expect("reopen services");
        let restored = svc2
            .unlock_with_password("TestPass123!")
            .expect("unlock after restart");
        assert_eq!(restored.account_index, 1, "active signing account must persist across restart");
        assert_eq!(restored.identity_key, a1_ik, "derived identity key must match sub-account #1");
        assert_eq!(restored.account_id, a1_id);
        assert!(
            svc2.has_persisted_local_state(),
            "persisted local state must be recognized on reopen without forcing full reload"
        );
        assert_eq!(
            svc2.persisted_viewed_account_index(),
            Some(0),
            "viewed elsewhere-held account selection must persist across restart"
        );

        let viewed_summary = svc2.view_account_summary(0).expect("view a0 summary");
        assert_eq!(viewed_summary.identity_key, a0_ik);
        let base_snap = svc2.read_snapshot();
        let (viewed_snap, known) = svc2.read_viewed_account_snapshot(&viewed_summary, &base_snap);
        assert!(known, "persisted viewed snapshot cache must restore immediately without cloud reload");
        assert_eq!(viewed_snap.balance.displayed_sats, 42_000);

        // 3. Attempting to switch directly to an elsewhere-held account must fail closed (BRC-249).
        assert!(
            svc2.switch_vault_account(0).is_err(),
            "switch_vault_account must refuse switching to an account held elsewhere"
        );

        // 4. Switching back to a locally-held account clears viewedIndex.
        svc2.switch_vault_account(1).expect("switch back to a1");
        assert_eq!(svc2.persisted_viewed_account_index(), None);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn activity_token_and_batch_helpers_format_accurately() {
        assert_eq!(format_token_amount_str("1000", 0, Some("REF")), "1,000 REF");
        assert_eq!(format_token_amount_str("12500000", 6, Some("USDC")), "12.5 USDC");
        assert_eq!(format_token_amount_str("50", 4, Some("TOK")), "0.005 TOK");
        assert_eq!(
            series_batch_label(&["Pixel Fox #1".into(), "Pixel Fox #42".into()]).as_deref(),
            Some("Pixel Foxes")
        );
        assert!(is_generic_activity_title("Import 1Sat ordinal"));
        assert!(is_generic_activity_title("Migrate ordinal c574cae1dbe4…"));
        assert!(!is_generic_activity_title("Pixel Fox #42"));
    }

    #[test]
    fn activity_enrichment_hydrates_ts_tokens_and_older_ledger_nfts() {
        let tmp = std::env::temp_dir().join(format!("hc-act-enrich-{}", now_ms()));
        let _ = std::fs::remove_dir_all(&tmp);
        let svc = AppServices::open_in(tmp.clone(), false).expect("open");
        svc.create_vault("Alice", "pw-test-123", "main").expect("create vault");
        let summary = svc.current_session_summary().expect("session");

        // 1. Seed durable appActivity with a TS ActivityItem carrying tokenId/amt/dec/icon.
        let icon_tx = "11".repeat(32);
        let tok_tx = "22".repeat(32);
        let scoped_key = format!("{APP_ACTIVITY_STORAGE_KEY}:{}:{}", summary.chain, summary.identity_key);
        let entries = serde_json::json!([{
            "id": "act-tok-1",
            "origin": "handcash",
            "kind": "earned",
            "sats": 1,
            "at": 1700000000000_i64,
            "method": "mint-token",
            "txid": tok_tx,
            "item": {
                "name": "REF",
                "origin": format!("{tok_tx}_0"),
                "tokenId": format!("{tok_tx}_0"),
                "amt": "1000",
                "dec": 0,
                "icon": format!("{icon_tx}_0")
            }
        }]);
        assert!(svc.durable.set(&scoped_key, &entries.to_string(), false));

        let snap = svc.read_snapshot();
        let tok_meta = snap.activity_meta.get("act-tok-1").expect("token meta");
        assert!(tok_meta.is_item);
        assert!(tok_meta.is_token);
        assert_eq!(tok_meta.token_symbol.as_deref(), Some("REF"));
        assert_eq!(tok_meta.token_amount_display.as_deref(), Some("1,000 REF"));
        assert_eq!(tok_meta.item_image.as_deref(), None);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn decode_engine_art_blob_handles_ord_scripts_and_raw_brc150_art_blobs() {
        let png = [0x89u8, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x01];
        let raw_uri = decode_engine_art_blob(&png, None).expect("raw png art blob");
        assert!(raw_uri.starts_with("data:image/png;base64,"));

        let mut ord_script = vec![0x00, 0x63, 3];
        ord_script.extend_from_slice(b"ord");
        ord_script.push(0x51);
        ord_script.push(9);
        ord_script.extend_from_slice(b"image/png");
        ord_script.push(0x00);
        ord_script.push(png.len() as u8);
        ord_script.extend_from_slice(&png);
        ord_script.push(0x68);
        let ord_uri = decode_engine_art_blob(&ord_script, None).expect("ord script art blob");
        assert_eq!(ord_uri, raw_uri);

        let mut large_png = vec![0x89u8, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        large_png.resize(300_000, 0x11);
        let large_uri = decode_engine_art_blob(&large_png, None).expect("300KB png art blob must decode");
        assert!(large_uri.starts_with("data:image/png;base64,"));

        let glb = crate::handle_card_3d::build_minimal_card_glb();
        let raw_glb = decode_engine_art_blob(&glb, Some("model/gltf-binary")).expect("raw glb art blob");
        assert!(raw_glb.starts_with("data:model/gltf-binary;base64,"));
        let mut ord_glb = vec![0x00, 0x63, 3];
        ord_glb.extend_from_slice(b"ord");
        ord_glb.push(0x51);
        ord_glb.push(17);
        ord_glb.extend_from_slice(b"model/gltf-binary");
        ord_glb.push(0x00);
        if glb.len() <= 0xff {
            ord_glb.push(0x4c);
            ord_glb.push(glb.len() as u8);
        } else {
            ord_glb.push(0x4d);
            ord_glb.extend_from_slice(&(glb.len() as u16).to_le_bytes());
        }
        ord_glb.extend_from_slice(&glb);
        ord_glb.push(0x68);
        let ord_glb_uri = decode_engine_art_blob(&ord_glb, None).expect("ord glb art blob");
        assert_eq!(ord_glb_uri, raw_glb);

        assert!(decode_engine_art_blob(b"{\"p\":\"bsv-20\"}", Some("application/json")).is_none());
    }

    #[test]
    fn self_send_ingests_output_immediately_for_own_address_peerpay_and_handle() {
        let tmp = std::env::temp_dir().join(format!("hc-self-send-ingest-{}", now_ms()));
        let _ = std::fs::remove_dir_all(&tmp);
        let svc = AppServices::open_in(tmp.clone(), false).expect("open services");
        let (summary, _) = svc.create_vault("alice", "TestPass123!", "main").expect("create vault");
        let deriver = {
            let g = svc.session.lock().unwrap();
            g.as_ref().unwrap().deriver.clone()
        };
        let own_script = address_to_locking_script(&summary.address).unwrap();

        // Seed one hydrated 50,000 sat root funding UTXO into the active account.
        let parent_tx = handcash_bitcoin::tx::Transaction {
            version: 1,
            inputs: vec![handcash_bitcoin::tx::TxInput {
                prev_txid: "aa".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x01],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![handcash_bitcoin::tx::TxOutput {
                satoshis: 50_000,
                locking_script: own_script.clone(),
            }],
            lock_time: 0,
        };
        let parent_raw = parent_tx.to_bytes().unwrap();
        let parent_txid = parent_tx.txid_hex().unwrap();
        let rt = svc.engine.runtime_handle();
        rt.block_on(svc.engine.upsert_tx_blob(
            &summary.account_id,
            summary.generation,
            parent_txid.clone(),
            "raw".into(),
            parent_raw,
        ))
        .unwrap();
        rt.block_on(svc.engine.upsert_utxo_with_script(
            &summary.account_id,
            summary.generation,
            handcash_storage::UtxoRecord {
                outpoint: format!("{parent_txid}.0"),
                txid: parent_txid,
                vout: 0,
                satoshis: 50_000,
                basket: "default".into(),
                state: handcash_storage::UtxoState::Spendable,
                is_change: true,
                derivation_json: None,
                script_blob_hash: None,
                spent_by_txid: None,
            },
            Some(own_script.clone()),
        ))
        .unwrap();

        svc.engine
            .record_holding_checked_for(&summary.account_id, summary.generation, now_ms() as u64);

        // 1. Self-send to own P2PKH address returns a self NewOutputSpec and commits spendable balance.
        let (script_addr, _cp1, spec_addr) = svc
            .resolve_send_recipient_with_self_output(&summary.address, 10_000, &summary, &deriver)
            .expect("resolve own address");
        assert_eq!(script_addr, own_script);
        assert!(spec_addr.is_some());
        let res1 = rt
            .block_on(svc.engine.send_bsv(
                handcash_engine::SendBsvRequest {
                    account_id: summary.account_id.clone(),
                    generation: summary.generation,
                    outputs: vec![handcash_engine::SendOutputSpec {
                        locking_script: script_addr,
                        satoshis: 10_000,
                    }],
                    description: "Self send address".into(),
                    counterparty: Some(summary.address.clone()),
                    app_origin: None,
                    sat_per_kb: handcash_engine::send::DEFAULT_SAT_PER_KB,
                    broadcast: false,
                    extra_inputs: Vec::new(),
                    extra_new_outputs: spec_addr.into_iter().collect(),
                    tx_type: None,
                    mark_items_dirty: false,
                },
                &deriver,
            ))
            .expect("self-send to own address");
        let bal1 = rt
            .block_on(svc.engine.read_balance(&summary.account_id, summary.generation))
            .unwrap();
        assert_eq!(
            bal1.displayed_sats,
            50_000 - res1.fee_sats,
            "self-send must preserve sent sats and only deduct network fee"
        );

        // 2. Self-send to own peerpay: URI derives BRC-29 self key, commits it, and is immediately spendable.
        let peerpay_uri = format!("peerpay:{}", summary.identity_key);
        let (script_pp, _cp2, spec_pp) = svc
            .resolve_send_recipient_with_self_output(&peerpay_uri, 15_000, &summary, &deriver)
            .expect("resolve own peerpay");
        assert!(spec_pp.is_some());
        let res2 = rt
            .block_on(svc.engine.send_bsv(
                handcash_engine::SendBsvRequest {
                    account_id: summary.account_id.clone(),
                    generation: summary.generation,
                    outputs: vec![handcash_engine::SendOutputSpec {
                        locking_script: script_pp,
                        satoshis: 15_000,
                    }],
                    description: "Self send peerpay".into(),
                    counterparty: Some(summary.identity_key.clone()),
                    app_origin: None,
                    sat_per_kb: handcash_engine::send::DEFAULT_SAT_PER_KB,
                    broadcast: false,
                    extra_inputs: Vec::new(),
                    extra_new_outputs: spec_pp.into_iter().collect(),
                    tx_type: None,
                    mark_items_dirty: false,
                },
                &deriver,
            ))
            .expect("self-send to own peerpay");
        let bal2 = rt
            .block_on(svc.engine.read_balance(&summary.account_id, summary.generation))
            .unwrap();
        assert_eq!(bal2.displayed_sats, bal1.displayed_sats - res2.fee_sats);

        // Both self-sends must produce 2 activity rows each: one send (out) and one receive (in),
        // both in SQLite activity_view and after merge_durable_app_activity.
        let act_page = rt
            .block_on(svc.engine.read_activity_page(&summary.account_id, summary.generation, None, 20))
            .unwrap();
        for (txid, expected_sats) in [(&res1.txid, 10_000i64), (&res2.txid, 15_000i64)] {
            let tx_rows: Vec<_> = act_page
                .rows
                .iter()
                .filter(|r| r.txid.as_deref() == Some(txid.as_str()))
                .collect();
            assert_eq!(tx_rows.len(), 2, "self-send {txid} must have send + receive rows");
            assert!(tx_rows.iter().any(|r| r.direction == "out" && r.satoshis <= -expected_sats));
            assert!(tx_rows.iter().any(|r| r.direction == "in" && r.satoshis == expected_sats));
        }
        let send_ts = now_ms();
        svc.record_app_activity(
            &summary,
            serde_json::json!({
                "id": format!("send:{}", res2.txid),
                "kind": "spent",
                "method": "send",
                "txid": res2.txid,
                "sats": 15_000,
                "status": "complete",
                "description": "Send 15000 sats to self",
                "at": send_ts,
            }),
        );
        svc.record_app_activity(
            &summary,
            serde_json::json!({
                "id": format!("recv:{}", res2.txid),
                "kind": "earned",
                "method": "receive",
                "txid": res2.txid,
                "sats": 15_000,
                "status": "complete",
                "description": "Received 15000 sats",
                "at": send_ts + 1,
            }),
        );
        let mut merged_rows = act_page.rows.clone();
        let mut merged_meta = HashMap::new();
        svc.merge_durable_app_activity(&summary, &mut merged_rows, &mut merged_meta, &[], &HashMap::new(), None, None);
        let merged_res2: Vec<_> = merged_rows
            .iter()
            .filter(|r| r.txid.as_deref() == Some(res2.txid.as_str()))
            .collect();
        assert_eq!(merged_res2.len(), 2, "merge_durable_app_activity must keep send + receive rows");
        assert!(merged_res2.iter().any(|r| r.direction == "out"));
        assert!(merged_res2.iter().any(|r| r.direction == "in"));

        // 2b. Outgoing `issue-ipt` ledger row merges with durable incoming `mint-collectable` row.
        let ipt_tx = "77".repeat(32);
        svc.record_app_activity(
            &summary,
            serde_json::json!({
                "id": format!("ipt-issue:{ipt_tx}"),
                "kind": "earned",
                "method": "mint-collectable",
                "origin": "handcash",
                "txid": ipt_tx,
                "sats": 0,
                "status": "complete",
                "description": "Issued $alice identity key",
                "at": send_ts + 2,
                "item": {
                    "name": "$alice identity key",
                    "origin": format!("{ipt_tx}_0"),
                    "outpoint": format!("{ipt_tx}.0"),
                    "isToken": false,
                    "amt": "1",
                    "dec": 0
                }
            }),
        );
        let mut ipt_rows = vec![ActivityRow {
            activity_id: format!("tx:{ipt_tx}"),
            txid: Some(ipt_tx.clone()),
            kind: "issue-ipt".into(),
            direction: "out".into(),
            satoshis: -250,
            status: "signed".into(),
            title: "Issue $alice identity key (IPT)".into(),
            counterparty: None,
            app_origin: Some("handcash".into()),
            sort_ts_ms: send_ts + 2,
        }];
        let mut ipt_meta = HashMap::new();
        svc.merge_durable_app_activity(&summary, &mut ipt_rows, &mut ipt_meta, &[], &HashMap::new(), None, None);
        let ipt_tx_rows: Vec<_> = ipt_rows
            .iter()
            .filter(|r| r.txid.as_deref() == Some(ipt_tx.as_str()))
            .collect();
        assert_eq!(ipt_tx_rows.len(), 1, "issue-ipt must merge into single Minted row");
        assert_eq!(ipt_tx_rows[0].direction, "in");
        assert_eq!(ipt_tx_rows[0].kind, "mint-collectable");
        assert_eq!(ipt_tx_rows[0].satoshis, 0);
        assert_eq!(ipt_tx_rows[0].title, "Minted $alice identity key");
        assert!(ipt_meta.get(&ipt_tx_rows[0].activity_id).is_some_and(|m| m.is_item));

        // 3. Self-send to own $handle resolves and passes validation.
        svc.validate_send_recipient("$alice", None).expect("own $handle validates");
        let (_script_h, _cp3, spec_h) = svc
            .resolve_send_recipient_with_self_output("$alice", 5_000, &summary, &deriver)
            .expect("resolve own handle");
        assert!(spec_h.is_some());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn dedup_item_assets_prevents_single_purchase_from_counting_as_two() {
        // 1. market-purchase (genesis origin) + market-purchase-receive (new tip outpoint) of the same item
        let mut meta = ActivityDisplayMeta {
            is_item: true,
            batch_count: 2,
            assets: vec![
                ActivityAssetDetail {
                    name: "Pixel Fox #7".into(),
                    origin: Some(format!("{}_0", "aa".repeat(32))),
                    outpoint: None,
                    ..Default::default()
                },
                ActivityAssetDetail {
                    name: "Pixel Fox #7".into(),
                    origin: Some(format!("{}_pending", "bb".repeat(32))),
                    outpoint: Some(format!("{}.0", "bb".repeat(32))),
                    proven: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        dedup_item_assets(&mut meta);
        assert_eq!(meta.batch_count, 1);
        assert_eq!(meta.assets.len(), 1);
        assert_eq!(meta.assets[0].origin.as_deref(), Some(format!("{}_0", "aa".repeat(32)).as_str()));
        assert_eq!(meta.assets[0].outpoint.as_deref(), Some(format!("{}.0", "bb".repeat(32)).as_str()));
        assert!(meta.assets[0].proven);
        assert!(meta.stack_images.is_empty());

        // 2. Two genuinely distinct items stay batch_count = 2
        let mut batch_meta = ActivityDisplayMeta {
            is_item: true,
            assets: vec![
                ActivityAssetDetail {
                    name: "Pixel Fox #1".into(),
                    origin: Some(format!("{}_0", "11".repeat(32))),
                    outpoint: Some(format!("{}.0", "cc".repeat(32))),
                    ..Default::default()
                },
                ActivityAssetDetail {
                    name: "Pixel Fox #2".into(),
                    origin: Some(format!("{}_0", "22".repeat(32))),
                    outpoint: Some(format!("{}.1", "cc".repeat(32))),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        dedup_item_assets(&mut batch_meta);
        assert_eq!(batch_meta.batch_count, 2);
        assert_eq!(batch_meta.assets.len(), 2);
    }

    #[test]
    fn issuer_private_key_is_hcx1_sealed_migrated_on_unlock_and_excluded_from_backup() {
        let tmp = std::env::temp_dir().join(format!("hc-issuer-hcx1-{}", now_ms()));
        let _ = std::fs::remove_dir_all(&tmp);
        let svc = AppServices::open_in(tmp.clone(), false).expect("open");
        let (summary, _) = svc
            .create_vault("alice", "StrongPass123!", "main")
            .expect("create vault");
        let issuer_sk = handcash_primitives::keys::SecretKeyBytes::random();
        let issuer_hex = issuer_sk.to_hex().to_string();
        let imported_pk = svc
            .import_issuer_private_key(&summary, &issuer_hex)
            .expect("import issuer key");

        // Persisted store must hold an HCX1 envelope and NEVER raw key hex or plaintext JSON.
        let store_key = AppServices::public_identities_store_key(
            &summary.chain,
            summary.account_index,
            &summary.identity_key.to_ascii_lowercase(),
        );
        let persisted = svc.durable.get(&store_key).expect("persisted store");
        assert!(!persisted.contains(&issuer_hex), "raw private key must never be stored in plaintext");
        let persisted_val: Value = serde_json::from_str(&persisted).unwrap();
        let entry = persisted_val["identities"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["identityKey"] == imported_pk)
            .expect("imported entry");
        let sealed_str = entry["sealedKey"].as_str().expect("sealedKey");
        assert!(sealed_str.starts_with("hcx1:"), "expected HCX1 envelope, got {sealed_str}");

        // Round-trip unseal works only with owning account root key.
        let unsealed = svc
            .unseal_imported_issuer_private_key(&summary, &imported_pk)
            .expect("unseal with owner");
        assert_eq!(unsealed.to_hex().as_str(), issuer_hex.as_str());
        let wrong_root = handcash_primitives::keys::SecretKeyBytes::random();
        assert!(AppServices::unseal_issuer_private_key_hcx1(
            &wrong_root,
            &summary.identity_key.to_ascii_lowercase(),
            sealed_str
        )
        .is_err());

        // HC-S31-01: Back up identities export must exclude sealedKey and any raw private key.
        let exported = svc
            .export_public_identities_backup_json(&summary)
            .expect("export backup");
        assert!(!exported.contains(&issuer_hex), "backup must never leak raw private key");
        assert!(!exported.contains("sealedKey"), "backup must exclude sealedKey");
        assert!(!exported.contains("privateKey"), "backup must exclude privateKey");

        // Legacy plaintext Base64 record is automatically migrated to HCX1 on unlock.
        let legacy_sk = handcash_primitives::keys::SecretKeyBytes::random();
        let legacy_hex = legacy_sk.to_hex().to_string();
        let legacy_pk = legacy_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let legacy_b64 = base64::engine::general_purpose::STANDARD.encode(
            serde_json::json!({
                "kind": "issuer-signing-key",
                "owner": summary.identity_key.to_ascii_lowercase(),
                "privateKey": legacy_hex,
            })
            .to_string()
            .as_bytes(),
        );
        let mut doc: Value = serde_json::from_str(&svc.durable.get(&store_key).unwrap()).unwrap();
        doc["identities"].as_array_mut().unwrap().push(serde_json::json!({
            "identityKey": legacy_pk,
            "signer": "imported",
            "sealedKey": legacy_b64,
        }));
        svc.durable.set(&store_key, &doc.to_string(), false);

        svc.lock();
        let unlocked_again = svc
            .unlock_with_password("StrongPass123!")
            .expect("re-unlock migrates legacy issuer keys");
        let migrated_raw = svc.durable.get(&store_key).unwrap();
        assert!(!migrated_raw.contains(&legacy_b64), "legacy plaintext base64 must be migrated");
        assert!(!migrated_raw.contains(&legacy_hex), "legacy hex must not remain in store");
        let unsealed_legacy = svc
            .unseal_imported_issuer_private_key(&unlocked_again, &legacy_pk)
            .expect("unseal migrated legacy key");
        assert_eq!(unsealed_legacy.to_hex().as_str(), legacy_hex.as_str());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn bsv_p2pkh_network_version_byte_is_enforced_across_mainnet_and_testnet() {
        let sk = handcash_primitives::keys::SecretKeyBytes::random();
        let main_addr = sk.p2pkh_address(false).unwrap();
        let test_addr = sk.p2pkh_address(true).unwrap();
        assert!(validate_bsv_p2pkh_for_chain(&main_addr, "main").is_ok());
        assert!(validate_bsv_p2pkh_for_chain(&test_addr, "main").is_err());
        assert!(validate_bsv_p2pkh_for_chain(&test_addr, "test").is_ok());
        assert!(validate_bsv_p2pkh_for_chain(&main_addr, "test").is_err());

        // Exolix / native BSV send on mainnet must reject testnet 0x6f deposit addresses.
        let tmp = std::env::temp_dir().join(format!("hc-p2pkh-net-{}", now_ms()));
        let _ = std::fs::remove_dir_all(&tmp);
        let svc = AppServices::open_in(tmp.clone(), false).expect("open");
        svc.create_vault("alice", "StrongPass123!", "main")
            .expect("create mainnet vault");
        let err = svc
            .engine
            .runtime_handle()
            .block_on(svc.send_bsv_async(&test_addr, 1_000, "Exolix swap"))
            .unwrap_err();
        assert!(err.contains("Testnet"), "expected testnet rejection, got: {err}");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn wipe_fails_closed_without_recovery_ack_fresh_gate_or_decryptable_backup() {
        let tmp = std::env::temp_dir().join(format!("hc-wipe-guard-{}", now_ms()));
        let _ = std::fs::remove_dir_all(&tmp);
        let svc = AppServices::open_in(tmp.clone(), false).expect("open");
        svc.create_vault("alice", "StrongPass123!", "main")
            .expect("create vault");

        // Corrupt BRC-39 bytes must fail decrypt verification.
        assert!(svc.verify_brc39_backup_decryptable(b"not-a-valid-brc39").is_err());

        // Missing recovery acknowledgement must refuse wipe.
        let fresh_gate = svc.prepare_verified_wipe_gate().expect("prepare gate");
        assert!(fresh_gate.checked_at > 0);
        let err = svc
            .wipe_all_wallet_data_with_gate(Some("StrongPass123!"), Some(&fresh_gate), false)
            .unwrap_err();
        assert!(err.contains("recovery"), "unexpected error: {err}");
        assert!(svc.has_existing_vault(), "vault must remain intact");

        // Stale or zero-timestamp gate must refuse wipe.
        let zero_gate = handcash_machines::wipe::WipeHistoryGate {
            kind: handcash_machines::wipe::WipeHistoryGateKind::Synced,
            checked_at: 0,
        };
        assert!(svc
            .wipe_all_wallet_data_with_gate(Some("StrongPass123!"), Some(&zero_gate), true)
            .is_err());
        let stale_gate = handcash_machines::wipe::WipeHistoryGate {
            kind: handcash_machines::wipe::WipeHistoryGateKind::Synced,
            checked_at: (now_ms() as u64).saturating_sub(handcash_machines::wipe::WIPE_GATE_TTL_MS + 10_000),
        };
        assert!(svc
            .wipe_all_wallet_data_with_gate(Some("StrongPass123!"), Some(&stale_gate), true)
            .is_err());
        assert!(svc.has_existing_vault(), "vault must remain intact after stale gate");

        // Valid fresh gate + recovery ack + password wipes cleanly.
        svc.wipe_all_wallet_data_with_gate(Some("StrongPass123!"), Some(&fresh_gate), true)
            .expect("valid guarded wipe succeeds");
        assert!(!svc.has_existing_vault());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn native_restore_and_scan_login_cannot_overwrite_existing_vault() {
        let tmp = std::env::temp_dir().join(format!("hc-no-overwrite-{}", now_ms()));
        let _ = std::fs::remove_dir_all(&tmp);
        let svc = AppServices::open_in(tmp.clone(), false).expect("open");
        let (orig, mnemonic) = svc
            .create_vault("alice", "StrongPass123!", "main")
            .expect("create vault");
        let phrase = mnemonic.expect("mnemonic");

        assert!(svc
            .restore_vault(
                "bob",
                &phrase,
                "",
                "OtherPass123!",
                "main",
                MnemonicScheme::Brc157,
            )
            .is_err());
        assert!(svc
            .restore_vault_root_key_onboard(
                "bob",
                &handcash_primitives::keys::SecretKeyBytes::random().to_hex(),
                "main",
            )
            .is_err());
        let other_sk = handcash_primitives::keys::SecretKeyBytes::random();
        let transfer = crate::scan_login::VaultTransfer {
            v: 1,
            kind: "handcash-brc250-vault".into(),
            master: crate::scan_login::VaultTransferMaster {
                derivation: Some("brc-42".into()),
                key_hex: other_sk.to_hex().to_string(),
                entropy_length: None,
            },
            enrollment: None,
            accounts: None,
            sent_at: Some(now_ms()),
        };
        assert!(svc.install_scan_login_vault(&transfer).is_err());
        assert_eq!(
            svc.load_vault_record().unwrap().identity_key,
            orig.identity_key,
            "existing vault must never be overwritten"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn collectables_list_cache_never_promotes_unproven_items_to_brc150() {
        let tmp = std::env::temp_dir().join(format!("hc-brc150-no-promo-{}", now_ms()));
        let _ = std::fs::remove_dir_all(&tmp);
        let svc = AppServices::open_in(tmp.clone(), false).expect("open");
        let (summary, _) = svc
            .create_vault("alice", "StrongPass123!", "main")
            .expect("create vault");
        let tip = format!("{}.0", "ee".repeat(32));
        let cache_key = format!(
            "handcash.collectables.list.v1:wallet:{}:{}:{}",
            summary.chain,
            summary.account_index,
            summary.identity_key.to_ascii_lowercase()
        );
        svc.durable.set(
            &cache_key,
            &serde_json::json!([{ "outpoint": tip, "proven": true, "authenticity": "brc150", "name": "Test Item" }]).to_string(),
            false,
        );
        svc.durable.set(
            &format!("{COLLECTABLE_PROVEN_V2_KEY}:{}", summary.chain),
            &serde_json::json!({ tip.clone(): { "tier": "indexer-guess" } }).to_string(),
            false,
        );
        let mut items = vec![ItemCardRow {
            outpoint: tip.clone(),
            origin_outpoint: tip.clone(),
            basket: "1sat".into(),
            authenticity_status: "unproven".into(),
            authenticity_reason: None,
            verified_at_ms: None,
            issuer_key: None,
            name: "".into(),
            mime: String::new(),
            art_blob_hash: None,
            sort_key: 1,
        }];
        let mut meta = HashMap::new();
        svc.apply_collectables_list_cache(&summary, &mut items, &mut meta);
        svc.apply_proven_collectables(&summary.chain, &mut items);
        assert_eq!(items[0].authenticity_status, "unproven");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn auto_lock_tracker_locks_on_idle_and_hidden_grace() {
        let mut tracker = AutoLockTracker::new(1_000);
        assert!(!tracker.should_lock(1_000 + AUTO_LOCK_IDLE_MS - 1, true, false));
        assert!(tracker.should_lock(1_000 + AUTO_LOCK_IDLE_MS, true, false));
        assert!(!tracker.should_lock(1_000 + AUTO_LOCK_IDLE_MS, true, true));
        assert!(!tracker.should_lock(1_000 + AUTO_LOCK_IDLE_MS, false, false));

        tracker.record_activity(10_000);
        assert!(!tracker.should_lock(10_000 + AUTO_LOCK_IDLE_MS - 1, true, false));
        tracker.set_visible(false, 20_000);
        assert!(!tracker.should_lock(20_000 + AUTO_LOCK_HIDE_GRACE_MS - 1, true, false));
        assert!(tracker.should_lock(20_000 + AUTO_LOCK_HIDE_GRACE_MS, true, false));
        tracker.set_visible(true, 25_000);
        assert!(!tracker.should_lock(25_000 + AUTO_LOCK_HIDE_GRACE_MS, true, false));
    }

    #[test]
    fn vault_accounts_rmw_fails_closed_when_missing_or_corrupt_and_allocates_atomically() {
        let tmp = std::env::temp_dir().join(format!("hc-vault-rmw-{}", now_ms()));
        let _ = std::fs::remove_dir_all(&tmp);
        let svc = AppServices::open_in(tmp.clone(), false).expect("open");
        let (a0, _) = svc
            .create_vault("alice", "StrongPass123!", "main")
            .expect("create vault");
        let store_key = format!("{VAULT_ACCOUNTS_PREFIX}{}", a0.identity_key);

        // Missing vault-accounts entry must fail closed on switching to a sub-account and not fabricate on set_viewed.
        assert!(svc.durable.get(&store_key).is_none());
        assert!(svc.switch_vault_account(1).is_err());
        svc.set_persisted_viewed_account_index(Some(1));
        assert!(svc.durable.get(&store_key).is_none());

        // Atomic create_vault_account creates sequential indices cleanly.
        let (r1, s1) = svc.create_vault_account().expect("create #1");
        let (r2, s2) = svc.create_vault_account().expect("create #2");
        assert_eq!((r1.index, s1.account_index), (1, 1));
        assert_eq!((r2.index, s2.account_index), (2, 2));

        // Corrupt JSON must fail closed for both switch and create.
        svc.durable.set(&store_key, "{not-json", false);
        assert!(svc.switch_vault_account(0).is_err());
        assert!(svc.create_vault_account().is_err());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn claimed_handles_cache_hits_invalidates_and_isolates_accounts() {
        use std::sync::atomic::Ordering;
        let tmp = std::env::temp_dir().join(format!("hc-handles-cache-{}", now_ms()));
        let _ = std::fs::remove_dir_all(&tmp);
        let svc = AppServices::open_in(tmp.clone(), false).expect("open");
        let (a0, _) = svc
            .create_vault("alice", "StrongPass123!", "main")
            .expect("create vault");
        let (_, a1) = svc.create_vault_account().expect("create #1");
        let _ = svc.switch_vault_account(0).expect("switch back to 0");
        let ik0 = a0.identity_key.to_ascii_lowercase();

        // Duplicate legacy/activity keys must be deduplicated within a single lookup.
        let (_mk, legacy_keys, act_keys, _ck) =
            AppServices::claimed_handle_durable_keys("main", 0, &ik0, &ik0);
        let unique_act: HashSet<&String> = act_keys.iter().collect();
        assert_eq!(unique_act.len(), act_keys.len(), "activity keys must be unique");
        let unique_legacy: HashSet<&str> = legacy_keys.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(unique_legacy.len(), legacy_keys.len(), "legacy keys must be unique");

        // Seed handle for account 0 and verify repeated reads hit the cache.
        let multi0 = format!("handcash.brc169.claimedHandles.v1:wallet:main:0:{ik0}");
        svc.durable.set(
            &multi0,
            &serde_json::json!([{
                "handle": "alice",
                "display": "@alice@handcash.io",
                "identityKey": ik0,
                "claimedAt": 1000
            }])
            .to_string(),
            false,
        );
        svc.invalidate_claimed_handles_cache();
        svc.claimed_handles_computes.store(0, Ordering::Relaxed);

        let h1 = svc.claimed_handles_for("main", 0, &a0.identity_key);
        assert_eq!(h1.len(), 1);
        assert_eq!(h1[0].handle, "alice");
        assert_eq!(svc.claimed_handles_computes.load(Ordering::Relaxed), 1);

        // Repeated calls must hit the cache without recomputing.
        let h2 = svc.claimed_handles_for("main", 0, &a0.identity_key);
        let h3 = svc.claimed_handles_for("main", 0, &a0.identity_key);
        assert_eq!(h2, h1);
        assert_eq!(h3, h1);
        assert_eq!(svc.claimed_handles_computes.load(Ordering::Relaxed), 1);

        // Different (chain, account_index, identity_key) entries must never collide.
        assert!(svc.claimed_handles_for("main", 1, &a1.identity_key).is_empty());
        assert!(svc.claimed_handles_for("test", 0, &a0.identity_key).is_empty());
        assert!(svc.claimed_handles_for("main", 1, &a0.identity_key).is_empty());
        assert_eq!(svc.claimed_handles_computes.load(Ordering::Relaxed), 4);

        // Caching for account 0 remains warm after querying other keys.
        let h4 = svc.claimed_handles_for("main", 0, &a0.identity_key);
        assert_eq!(h4[0].handle, "alice");
        assert_eq!(svc.claimed_handles_computes.load(Ordering::Relaxed), 4);

        // Durable write adding a second handle invalidates via file_fingerprint.
        svc.durable.set(
            &multi0,
            &serde_json::json!([
                {
                    "handle": "bobby",
                    "display": "@bobby@handcash.io",
                    "identityKey": ik0,
                    "claimedAt": 2000
                },
                {
                    "handle": "alice",
                    "display": "@alice@handcash.io",
                    "identityKey": ik0,
                    "claimedAt": 1000
                }
            ])
            .to_string(),
            false,
        );
        let h5 = svc.claimed_handles_for("main", 0, &a0.identity_key);
        assert_eq!(h5.iter().map(|h| h.handle.as_str()).collect::<Vec<_>>(), vec!["bobby", "alice"]);
        assert_eq!(svc.claimed_handles_computes.load(Ordering::Relaxed), 5);

        // record_app_activity with handle-ipt:* row invalidates and surfaces the IPT handle.
        svc.record_app_activity(
            &a0,
            serde_json::json!({
                "id": "handle-ipt:abc_0",
                "at": 3000,
                "item": { "name": "$carol 3D Handle IPT", "origin": "abc_0", "outpoint": "abc_0" }
            }),
        );
        let h6 = svc.claimed_handles_for("main", 0, &a0.identity_key);
        assert_eq!(h6[0].handle, "carol");
        assert_eq!(svc.claimed_handles_computes.load(Ordering::Relaxed), 6);

        // Same-length overwrite with explicit invalidation refreshes cleanly.
        svc.durable.set(
            &multi0,
            &serde_json::json!([{
                "handle": "diana",
                "display": "@diana@handcash.io",
                "identityKey": ik0,
                "claimedAt": 4000
            }])
            .to_string(),
            false,
        );
        svc.invalidate_claimed_handles_cache();
        let h7 = svc.claimed_handles_for("main", 0, &a0.identity_key);
        assert_eq!(h7[0].handle, "diana");
        assert_eq!(svc.claimed_handles_computes.load(Ordering::Relaxed), 7);

        // notify_snapshot_changed invalidates the cache.
        svc.notify_snapshot_changed();
        let _ = svc.claimed_handles_for("main", 0, &a0.identity_key);
        assert_eq!(svc.claimed_handles_computes.load(Ordering::Relaxed), 8);

        // Account switch updates active_engine and never serves stale account handles.
        let _ = svc.switch_vault_account(1).expect("switch to 1");
        assert!(svc.claimed_handles_for("main", 1, &a1.identity_key).is_empty());
        assert!(svc.claimed_handles_cache.lock().unwrap().contains_key(&("main".to_string(), 1, a1.identity_key.clone())));

        // Lock clears the cache.
        svc.lock();
        assert!(svc.claimed_handles_cache.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn public_identities_view_caches_bap_id_outside_session_lock_and_invalidates() {
        use std::sync::atomic::Ordering;
        let tmp = std::env::temp_dir().join(format!("hc-pubid-cache-{}", now_ms()));
        let _ = std::fs::remove_dir_all(&tmp);
        let svc = AppServices::open_in(tmp.clone(), false).expect("open");
        let (a0, _) = svc
            .create_vault("alice", "StrongPass123!", "main")
            .expect("create vault");
        let (_, a1) = svc.create_vault_account().expect("create #1");
        let _ = svc.switch_vault_account(0).expect("switch back to 0");

        let expected_bap0 = {
            let guard = svc.session.lock().unwrap();
            bap_id_for_deriver(&guard.as_ref().unwrap().deriver).expect("bap0")
        };
        svc.owner_bap_id_computes.store(0, Ordering::Relaxed);
        svc.public_identities_view_computes.store(0, Ordering::Relaxed);

        let v1 = svc.list_public_identities_view(&a0);
        assert_eq!(v1.rows[0].bap_id, expected_bap0);
        assert!(svc.session.try_lock().is_ok(), "session lock must be released");
        assert_eq!(svc.owner_bap_id_computes.load(Ordering::Relaxed), 1);
        assert_eq!(svc.public_identities_view_computes.load(Ordering::Relaxed), 1);

        // Repeated calls hit both owner_bap_id and view caches.
        let v2 = svc.list_public_identities_view(&a0);
        assert_eq!(v2, v1);
        assert_eq!(svc.owner_bap_id_computes.load(Ordering::Relaxed), 1);
        assert_eq!(svc.public_identities_view_computes.load(Ordering::Relaxed), 1);

        // Querying inactive account 1 must NOT leak account 0's derived BAP ID or collide.
        let v_other = svc.list_public_identities_view(&a1);
        assert_ne!(v_other.rows[0].bap_id, expected_bap0);
        let v_test = svc.list_public_identities_view(&SessionSummary {
            chain: "test".to_string(),
            ..a0.clone()
        });
        assert_eq!(v_test.rows[0].bap_id, expected_bap0);
        assert_eq!(svc.owner_bap_id_computes.load(Ordering::Relaxed), 1);
        assert_eq!(svc.public_identities_view_computes.load(Ordering::Relaxed), 3);

        // Save profile, toggle signs_issuance, select, and present invalidate view
        // while keeping owner_bap_id cached.
        svc.save_public_identity_profile(&a0, &a0.identity_key, "Alice Studio", "Bio", None)
            .expect("save profile");
        let v3 = svc.list_public_identities_view(&a0);
        assert_eq!(v3.rows[0].name.as_deref(), Some("Alice Studio"));
        assert_eq!(svc.owner_bap_id_computes.load(Ordering::Relaxed), 1);
        assert_eq!(svc.public_identities_view_computes.load(Ordering::Relaxed), 4);

        svc.set_signs_issuance(&a0, false).expect("set unsigned");
        let v4 = svc.list_public_identities_view(&a0);
        assert!(!v4.signs_issuance);
        assert_eq!(svc.owner_bap_id_computes.load(Ordering::Relaxed), 1);
        assert_eq!(svc.public_identities_view_computes.load(Ordering::Relaxed), 5);

        let fake_ik = "02".to_string() + &"ab".repeat(32);
        svc.select_public_identity_issuer(&a0, &fake_ik).expect("select");
        assert_eq!(svc.list_public_identities_view(&a0).selected_issuer, fake_ik);
        svc.present_public_identity(&a0, &a0.identity_key).expect("present");
        assert_eq!(
            svc.list_public_identities_view(&a0).presented_key.as_deref(),
            Some(a0.identity_key.to_ascii_lowercase().as_str())
        );
        assert_eq!(svc.owner_bap_id_computes.load(Ordering::Relaxed), 1);

        // Switching to account 1 derives account 1's distinct BAP ID.
        let _ = svc.switch_vault_account(1).expect("switch to 1");
        let expected_bap1 = {
            let guard = svc.session.lock().unwrap();
            bap_id_for_deriver(&guard.as_ref().unwrap().deriver).expect("bap1")
        };
        assert_ne!(expected_bap1, expected_bap0);
        let v_a1 = svc.list_public_identities_view(&a1);
        assert_eq!(v_a1.rows[0].bap_id, expected_bap1);
        assert_eq!(svc.owner_bap_id_computes.load(Ordering::Relaxed), 2);

        // Lock clears both caches.
        svc.lock();
        assert!(svc.owner_bap_id_cache.lock().unwrap().is_empty());
        assert!(svc.public_identities_view_cache.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
