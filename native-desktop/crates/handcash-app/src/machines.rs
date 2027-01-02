// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! App-level UI view models and adapters over pure-Rust `handcash-machines` statecharts
//! (`appMachine`, `unlockMachine`, `walletStatusMachine`, `navStore`).

use crate::state::SessionSummary;
use handcash_machines::app::{AppState, Chain, WalletProfile};
use handcash_machines::wallet_status::{WalletSession, WalletStatusState};

/// Project a runtime [`SessionSummary`] into `handcash_machines::app::WalletProfile`.
pub fn session_to_wallet_profile(s: &SessionSummary) -> WalletProfile {
    WalletProfile {
        handle: handcash_primitives::vault::sanitize_vault_handle(&s.handle),
        identity_key: s.identity_key.clone(),
        address: s.address.clone(),
        chain: if s.chain.eq_ignore_ascii_case("test") {
            Chain::Test
        } else {
            Chain::Main
        },
    }
}

/// Map [`AppState`] onto [`WalletSession`] for [`handcash_machines::wallet_status::WalletStatusMachine`].
pub const fn app_state_to_wallet_session(state: AppState) -> WalletSession {
    match state {
        AppState::Boot => WalletSession::Boot,
        AppState::Onboarding => WalletSession::Onboarding,
        AppState::Locked => WalletSession::Locked,
        AppState::Ready => WalletSession::Ready,
        AppState::Failure => WalletSession::Failure,
    }
}

/// Mirrors `src/components/auth/authModes.ts` (`entry | unlock | create | signin | migration | phrase | shares | key`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthFormMode {
    Entry,
    Signin,
    Migration,
    Unlock,
    Create,
    Phrase,
    Shares,
    Key,
}

impl AuthFormMode {
    pub const RESTORE_METHODS: [(Self, &'static str); 3] = [
        (Self::Shares, "Key slices"),
        (Self::Phrase, "Phrase"),
        (Self::Key, "Key"),
    ];

    pub const fn is_restore_method(self) -> bool {
        matches!(self, Self::Phrase | Self::Shares | Self::Key)
    }
}

/// Mirrors `RestoreRole` in `src/components/AuthScreen.tsx`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RestoreRole {
    #[default]
    Replace,
    Keep,
}

impl RestoreRole {
    pub const ALL: [(Self, &'static str, &'static str); 2] = [
        (
            Self::Replace,
            "Replace old device",
            "This device takes over every wallet. Your old device stops spending them when it next connects.",
        ),
        (
            Self::Keep,
            "Keep both",
            "Your other device keeps its wallets and this one gets a new wallet. Move a wallet between them from the wallet menu.",
        ),
    ];
}

/// Mirrors `OnboardStep` in `src/wallet/onboardSteps.ts` plus the Services and BackupOptions screens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnboardStep {
    KeysBackup,
    Services,
    BackupOptions,
    History,
    Accept,
    Fiat,
    Protect,
}

impl OnboardStep {
    pub const fn as_attr(self) -> &'static str {
        match self {
            Self::KeysBackup => "keys-backup",
            Self::Services => "services",
            Self::BackupOptions => "backup-options",
            Self::History => "history-recovery",
            Self::Accept => "accept",
            Self::Fiat => "fiat",
            Self::Protect => "protect",
        }
    }
}

/// Mirrors `OnboardRoute` in `src/wallet/onboardSteps.ts`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OnboardRoute {
    #[default]
    Create,
    Restore,
    Joined,
}

/// Mirrors `WalletConfigMode` in `src/wallet/walletConfig.ts` (`history` = HandCash recommended, `none` = local only).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OnboardBackupMode {
    #[default]
    HandCash,
    LocalOnly,
}

impl OnboardBackupMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HandCash => "history",
            Self::LocalOnly => "none",
        }
    }
}

/// Mirrors `DeviceLockMode` in `src/wallet/deviceLockPrefs.ts` (`none | password | device | both`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OnboardProtectMode {
    #[default]
    None,
    Password,
    Device,
    Both,
}

impl OnboardProtectMode {
    pub const ALL: [Self; 4] = [Self::None, Self::Password, Self::Device, Self::Both];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Password => "password",
            Self::Device => "device",
            Self::Both => "both",
        }
    }

    pub const fn title(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Password => "Password",
            Self::Device => if cfg!(target_os = "macos") { "Touch ID" } else if cfg!(target_os = "ios") { "Face ID / Touch ID" } else { "Biometrics / Device lock" },
            Self::Both => if cfg!(target_os = "macos") { "Password + Touch ID" } else if cfg!(target_os = "ios") { "Password + Face ID" } else { "Password + Biometrics" },
        }
    }

    pub fn title_with_label(self, device_label: &str) -> String {
        let label = device_label.trim();
        match self {
            Self::None => "None".to_string(),
            Self::Password => "Password".to_string(),
            Self::Device => if label.is_empty() { self.title().to_string() } else { label.to_string() },
            Self::Both => if label.is_empty() { self.title().to_string() } else { format!("Password + {label}") },
        }
    }

    pub const fn description(self) -> &'static str {
        match self {
            Self::None => if cfg!(any(target_os = "android", target_os = "ios")) {
                "Open this wallet on this device without a prompt."
            } else {
                "Open this wallet on this computer without a prompt."
            },
            Self::Password => "Unlock with a HandCash password you choose.",
            Self::Device => "Unlock with this device’s fingerprint or lock screen.",
            Self::Both => "Either your password or this device can unlock.",
        }
    }

    pub const fn needs_device(self) -> bool {
        matches!(self, Self::Device | Self::Both)
    }

    pub const fn needs_password(self) -> bool {
        matches!(self, Self::Password | Self::Both)
    }
}

/// One of the 5 pre-configured HandCash wallet infrastructure services
/// (matching `src/wallet/dependencyHealth.ts` & `native-desktop/crates/handcash-app/src/health.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OnboardServiceInfo {
    pub id: &'static str,
    pub name: &'static str,
    pub role: &'static str,
}

pub const DEFAULT_ONBOARD_SERVICES: [OnboardServiceInfo; 4] = [
    OnboardServiceInfo {
        id: "handcash-chain",
        name: "HandCash Cloud",
        role: "Encrypted BRC-39 history, handles & cross-device sync",
    },
    OnboardServiceInfo {
        id: "arcade-v2",
        name: "Arcade V2",
        role: "BSV transaction broadcast & block headers",
    },
    OnboardServiceInfo {
        id: "bitails",
        name: "Bitails",
        role: "Chain lookup & UTXO indexing",
    },
    OnboardServiceInfo {
        id: "bananablocks",
        name: "BananaBlocks",
        role: "Redundant chain & header verification",
    },
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OnboardFlowState {
    #[default]
    Auth,
    Step(OnboardStep),
    Complete,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OnboardFlowContext {
    pub route: OnboardRoute,
    pub has_mnemonic: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OnboardFlowEvent {
    StartCreate { has_mnemonic: bool },
    StartRestore,
    StartJoined { needs_protect: bool },
    Next,
    Back,
    JumpTo { route: OnboardRoute, step: OnboardStep },
    Reset,
}

/// Closed `aeon-primitives` statechart governing the linear post-create / post-restore onboarding flow.
pub struct OnboardFlowMachine;

impl aeon_primitives::Statechart for OnboardFlowMachine {
    type State = OnboardFlowState;
    type Context = OnboardFlowContext;
    type Event = OnboardFlowEvent;
    type Input = ();

    const ID: &'static str = "handcash-onboard-flow";

    fn initial(_input: Self::Input) -> aeon_primitives::Snapshot<Self::State, Self::Context> {
        aeon_primitives::Snapshot::new(OnboardFlowState::Auth, OnboardFlowContext::default())
    }

    fn transition(
        snapshot: &aeon_primitives::Snapshot<Self::State, Self::Context>,
        event: Self::Event,
    ) -> aeon_primitives::Snapshot<Self::State, Self::Context> {
        let mut ctx = snapshot.context.clone();
        match (snapshot.value, event) {
            (_, OnboardFlowEvent::Reset) => {
                aeon_primitives::Snapshot::new(OnboardFlowState::Auth, OnboardFlowContext::default())
            }
            (_, OnboardFlowEvent::JumpTo { route, step }) => {
                ctx.route = route;
                aeon_primitives::Snapshot::new(OnboardFlowState::Step(step), ctx)
            }
            (_, OnboardFlowEvent::StartCreate { has_mnemonic }) => {
                ctx.route = OnboardRoute::Create;
                ctx.has_mnemonic = has_mnemonic;
                let first = if has_mnemonic {
                    OnboardStep::KeysBackup
                } else {
                    OnboardStep::Services
                };
                aeon_primitives::Snapshot::new(OnboardFlowState::Step(first), ctx)
            }
            (_, OnboardFlowEvent::StartRestore) => {
                ctx.route = OnboardRoute::Restore;
                ctx.has_mnemonic = false;
                aeon_primitives::Snapshot::new(OnboardFlowState::Step(OnboardStep::History), ctx)
            }
            (_, OnboardFlowEvent::StartJoined { needs_protect }) => {
                ctx.route = OnboardRoute::Joined;
                ctx.has_mnemonic = false;
                let next = if needs_protect {
                    OnboardFlowState::Step(OnboardStep::Protect)
                } else {
                    OnboardFlowState::Complete
                };
                aeon_primitives::Snapshot::new(next, ctx)
            }
            (OnboardFlowState::Step(step), OnboardFlowEvent::Next) => {
                let next = match (ctx.route, step) {
                    (OnboardRoute::Create, OnboardStep::KeysBackup) => {
                        OnboardFlowState::Step(OnboardStep::Services)
                    }
                    (OnboardRoute::Create, OnboardStep::Services) => {
                        OnboardFlowState::Step(OnboardStep::BackupOptions)
                    }
                    (OnboardRoute::Create, OnboardStep::BackupOptions) => {
                        OnboardFlowState::Step(OnboardStep::Accept)
                    }
                    (OnboardRoute::Create, OnboardStep::Accept) => {
                        OnboardFlowState::Step(OnboardStep::Fiat)
                    }
                    (OnboardRoute::Create, OnboardStep::Fiat) => {
                        OnboardFlowState::Step(OnboardStep::Protect)
                    }
                    (OnboardRoute::Restore, OnboardStep::History) => {
                        OnboardFlowState::Step(OnboardStep::Services)
                    }
                    (OnboardRoute::Restore, OnboardStep::Services) => {
                        OnboardFlowState::Step(OnboardStep::BackupOptions)
                    }
                    (OnboardRoute::Restore, OnboardStep::BackupOptions) => {
                        OnboardFlowState::Step(OnboardStep::Protect)
                    }
                    (_, OnboardStep::Protect) => OnboardFlowState::Complete,
                    _ => OnboardFlowState::Complete,
                };
                aeon_primitives::Snapshot::new(next, ctx)
            }
            (OnboardFlowState::Step(step), OnboardFlowEvent::Back) => {
                let prev = match (ctx.route, step) {
                    (OnboardRoute::Create, OnboardStep::BackupOptions) => {
                        OnboardFlowState::Step(OnboardStep::Services)
                    }
                    (OnboardRoute::Create, OnboardStep::Accept) => {
                        OnboardFlowState::Step(OnboardStep::BackupOptions)
                    }
                    (OnboardRoute::Create, OnboardStep::Fiat) => {
                        OnboardFlowState::Step(OnboardStep::Accept)
                    }
                    (OnboardRoute::Create, OnboardStep::Protect) => {
                        OnboardFlowState::Step(OnboardStep::Fiat)
                    }
                    (OnboardRoute::Restore, OnboardStep::BackupOptions) => {
                        OnboardFlowState::Step(OnboardStep::Services)
                    }
                    (OnboardRoute::Restore, OnboardStep::Protect) => {
                        OnboardFlowState::Step(OnboardStep::BackupOptions)
                    }
                    _ => return snapshot.clone(),
                };
                aeon_primitives::Snapshot::new(prev, ctx)
            }
            _ => snapshot.clone(),
        }
    }

    fn state_value(state: &Self::State) -> aeon_core::StateValue {
        match state {
            OnboardFlowState::Auth => aeon_core::StateValue::leaf("auth"),
            OnboardFlowState::Step(s) => aeon_core::StateValue::leaf(s.as_attr()),
            OnboardFlowState::Complete => aeon_core::StateValue::leaf("complete"),
        }
    }
}

/// Mirrors `src/machines/walletStatusMachine.ts`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusTone {
    Ok,
    Busy,
    Warn,
    Error,
    Muted,
}

impl StatusTone {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Busy => "busy",
            Self::Warn => "warn",
            Self::Error => "error",
            Self::Muted => "muted",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WalletStatusView {
    pub state_attr: &'static str,
    pub label: &'static str,
    pub tone: StatusTone,
    pub detail: &'static str,
}

pub fn resolve_wallet_status(state: WalletStatusState) -> WalletStatusView {
    match state {
        WalletStatusState::Opening => WalletStatusView {
            state_attr: state.as_str(),
            label: "Opening",
            tone: StatusTone::Busy,
            detail: "Starting HandCash",
        },
        WalletStatusState::Failed => WalletStatusView {
            state_attr: state.as_str(),
            label: "Failed",
            tone: StatusTone::Error,
            detail: "App hit an error — retry",
        },
        WalletStatusState::Offline => WalletStatusView {
            state_attr: state.as_str(),
            label: "Offline",
            tone: StatusTone::Warn,
            detail: "No internet connection",
        },
        WalletStatusState::Refreshing | WalletStatusState::Syncing => WalletStatusView {
            state_attr: state.as_str(),
            label: "Syncing",
            tone: StatusTone::Busy,
            detail: "Refreshing funds and history against the network",
        },
        WalletStatusState::CatchingUp => WalletStatusView {
            state_attr: state.as_str(),
            label: "Catching up",
            tone: StatusTone::Busy,
            detail: "Syncing wallet state and items",
        },
        WalletStatusState::SyncFailed => WalletStatusView {
            state_attr: state.as_str(),
            label: "Sync failed",
            tone: StatusTone::Error,
            detail: "Network refresh failed — tap to retry",
        },
        WalletStatusState::BackupFailed => WalletStatusView {
            state_attr: state.as_str(),
            label: "Backup error",
            tone: StatusTone::Error,
            detail: "History backup failed — check Settings",
        },
        WalletStatusState::BackupDelayed => WalletStatusView {
            state_attr: state.as_str(),
            label: "Backup delayed",
            tone: StatusTone::Warn,
            detail: "History backup is catching up",
        },
        WalletStatusState::WaitingToSend => WalletStatusView {
            state_attr: state.as_str(),
            label: "Sending",
            tone: StatusTone::Busy,
            detail: "Waiting to submit transaction",
        },
        WalletStatusState::Setup => WalletStatusView {
            state_attr: state.as_str(),
            label: "Setup",
            tone: StatusTone::Muted,
            detail: "Create or restore a wallet",
        },
        WalletStatusState::Locked => WalletStatusView {
            state_attr: state.as_str(),
            label: "Locked",
            tone: StatusTone::Muted,
            detail: "Unlock to spend or connect apps",
        },
        WalletStatusState::BridgeOff => WalletStatusView {
            state_attr: state.as_str(),
            label: "Bridge off",
            tone: StatusTone::Warn,
            detail: "Local BRC-100 bridge is not listening — tap to refresh",
        },
        WalletStatusState::ItemArriving => WalletStatusView {
            state_attr: state.as_str(),
            label: "Item arriving",
            tone: StatusTone::Busy,
            detail: "Verifying incoming collectable proof",
        },
        WalletStatusState::NetworkSlow => WalletStatusView {
            state_attr: state.as_str(),
            label: "Network slow",
            tone: StatusTone::Warn,
            detail: "Chain refresh timed out — tap to retry",
        },
        WalletStatusState::Synced | WalletStatusState::Ready => WalletStatusView {
            state_attr: "synced",
            label: "Synced",
            tone: StatusTone::Ok,
            detail: "Chain OK — BRC-100 bridge online — tap to refresh",
        },
    }
}

/// Mirrors `src/wallet/navStore.ts` sections and child flows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavSection {
    Activity,
    Apps,
    Collectables,
    Friends,
    Identity,
    Settings,
}

impl NavSection {
    pub const ALL: [Self; 6] = [
        Self::Activity,
        Self::Apps,
        Self::Collectables,
        Self::Friends,
        Self::Identity,
        Self::Settings,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Activity => "Activity",
            Self::Apps => "Connect",
            Self::Collectables => "Collect",
            Self::Friends => "Friends",
            Self::Identity => "Identity",
            Self::Settings => "Settings",
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Activity => "Activity",
            Self::Apps => "Connect",
            Self::Collectables => "Collect",
            Self::Friends => "Friends",
            Self::Identity => "ID",
            Self::Settings => "Set",
        }
    }

    pub const fn as_attr(self) -> &'static str {
        match self {
            Self::Activity => "activity",
            Self::Apps => "apps",
            Self::Collectables => "collectables",
            Self::Friends => "friends",
            Self::Identity => "identity",
            Self::Settings => "settings",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingSubpage {
    HandCashRecovery,
    Backup,
    HistoryBackup,
    DeviceHandoff,
    Services,
    VaultRotation,
    Import,
    Unlock,
    WipeWallet,
    WalletHealth,
    Support,
    RecoverTx,
    Logs,
    ChartApps,
    Labs,
    Updates,
    About,
    Statecharts,
}

impl SettingSubpage {
    /// 1:1 port of `settingLabel` in `src/components/settings/settingLabel.ts`.
    pub const fn label(self) -> &'static str {
        match self {
            Self::HandCashRecovery => "HandCash Recovery",
            Self::Backup => "Recovery backup",
            Self::HistoryBackup => "History",
            Self::DeviceHandoff => "Device backup",
            Self::Services => "Services",
            Self::VaultRotation => "Cycle account",
            Self::Import => "Import",
            Self::Unlock => "Unlock",
            Self::WipeWallet => "Wipe wallet",
            Self::WalletHealth => "Wallet health",
            Self::Support => "Support",
            Self::RecoverTx => "Recover from transaction",
            Self::Logs => "Session logs",
            Self::ChartApps => "Apps",
            Self::Labs => "Labs",
            Self::Updates => "Updates",
            Self::About => "HandCash",
            Self::Statecharts => "Statecharts",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NavChild {
    Send(Option<String>),
    Receive,
    Swap,
    SwapOffers,
    SwapDetail(String),
    Scan,
    TickerCoins,
    FiatCurrency,
    PaymentDetails(String),
    CollectableDetails(String),
    BntAssetDetails(String),
    SendCollectable(String),
    SendCollectables(Vec<String>),
    SendBnt(String),
    BurnAsset(String),
    BurnCollectables(Vec<String>),
    BurnBnt(String),
    AddFriend,
    FriendDetails(String),
    Messages(Option<String>),
    AppDetails(String),
    AppLaunch {
        origin: String,
        name: String,
        url: String,
    },
    AppBrowser {
        origin: String,
        name: String,
        url: String,
    },
    Permission {
        origin: String,
        scope_id: String,
    },
    Notes,
    DevKeys,
    ChartApp(String),
    Setting(SettingSubpage),
}

impl NavChild {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Send(_) => "Send",
            Self::Receive => "Receive",
            Self::Swap => "Swap",
            Self::SwapOffers => "Offers",
            Self::SwapDetail(_) => "Swap",
            Self::Scan => "Scan",
            Self::TickerCoins => "Coins",
            Self::FiatCurrency => "Currency",
            Self::PaymentDetails(_) => "Transaction",
            Self::CollectableDetails(_) => "Item",
            Self::BntAssetDetails(_) => "Asset",
            Self::SendCollectable(_) | Self::SendCollectables(_) | Self::SendBnt(_) => "Send",
            Self::BurnAsset(_) | Self::BurnCollectables(_) | Self::BurnBnt(_) => "Burn",
            Self::AddFriend => "Add friend",
            Self::FriendDetails(_) => "Friend",
            Self::Messages(_) => "Messages",
            Self::AppDetails(_) => "App",
            Self::AppLaunch { .. } => "Launch app",
            Self::AppBrowser { .. } => "Browser",
            Self::Permission { .. } => "Permission",
            Self::Notes => "Notes",
            Self::DevKeys => "Developer keys",
            Self::ChartApp(_) => "App",
            Self::Setting(sub) => sub.label(),
        }
    }

    pub fn state_type(&self) -> &'static str {
        match self {
            Self::Send(_) => "send",
            Self::Receive => "receive",
            Self::Swap => "swap",
            Self::SwapOffers => "swap-offers",
            Self::SwapDetail(_) => "swap-detail",
            Self::Scan => "scan",
            Self::TickerCoins => "ticker-coins",
            Self::FiatCurrency => "fiat-currency",
            Self::PaymentDetails(_) => "payment",
            Self::CollectableDetails(_) => "collectable",
            Self::BntAssetDetails(_) => "bnt-asset",
            Self::SendCollectable(_) => "send-collectable",
            Self::SendCollectables(_) => "send-collectables",
            Self::SendBnt(_) => "send-bnt",
            Self::BurnAsset(_) => "burn-collectable",
            Self::BurnCollectables(_) => "burn-collectables",
            Self::BurnBnt(_) => "burn-bnt",
            Self::AddFriend => "add-friend",
            Self::FriendDetails(_) => "friend",
            Self::Messages(_) => "messages",
            Self::AppDetails(_) => "app",
            Self::AppLaunch { .. } => "app-launch",
            Self::AppBrowser { .. } => "app-browser",
            Self::Permission { .. } => "permission",
            Self::Notes => "notes",
            Self::DevKeys => "dev-keys",
            Self::ChartApp(_) => "chart-app",
            Self::Setting(_) => "setting",
        }
    }

    /// Canonical parent section for this child panel (`src/wallet/navStore.ts`).
    pub const fn parent_section(&self) -> NavSection {
        match self {
            Self::Send(_)
            | Self::Receive
            | Self::Swap
            | Self::SwapOffers
            | Self::SwapDetail(_)
            | Self::Scan
            | Self::TickerCoins
            | Self::FiatCurrency
            | Self::PaymentDetails(_) => NavSection::Activity,
            Self::CollectableDetails(_)
            | Self::BntAssetDetails(_)
            | Self::SendCollectable(_)
            | Self::SendCollectables(_)
            | Self::SendBnt(_)
            | Self::BurnAsset(_)
            | Self::BurnCollectables(_)
            | Self::BurnBnt(_) => NavSection::Collectables,
            Self::AddFriend | Self::FriendDetails(_) | Self::Messages(_) => NavSection::Friends,
            Self::AppDetails(_)
            | Self::AppLaunch { .. }
            | Self::AppBrowser { .. }
            | Self::Permission { .. }
            | Self::Notes
            | Self::DevKeys
            | Self::ChartApp(_) => NavSection::Apps,
            Self::Setting(_) => NavSection::Settings,
        }
    }
}

/// Mirrors `MarketCoin` in `src/wallet/tickerCoin.ts` (`bsv | ltc | bch | btc | doge | arc-usd | sol`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MarketCoin {
    #[default]
    Bsv,
    Ltc,
    Bch,
    Btc,
    Doge,
    ArcUsd,
    Sol,
}

impl MarketCoin {
    pub const ALL: [Self; 6] = [
        Self::Bsv,
        Self::Ltc,
        Self::Bch,
        Self::Btc,
        Self::Doge,
        Self::ArcUsd,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bsv => "bsv",
            Self::Ltc => "ltc",
            Self::Bch => "bch",
            Self::Btc => "btc",
            Self::Doge => "doge",
            Self::ArcUsd => "arc-usd",
            Self::Sol => "sol",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "bsv" => Some(Self::Bsv),
            "ltc" => Some(Self::Ltc),
            "bch" => Some(Self::Bch),
            "btc" => Some(Self::Btc),
            "doge" => Some(Self::Doge),
            "arc-usd" | "usdc" => Some(Self::ArcUsd),
            "sol" | "solana" => Some(Self::Sol),
            _ => None,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Bsv => "Bitcoin SV",
            Self::Ltc => "Litecoin",
            Self::Bch => "Bitcoin Cash",
            Self::Btc => "Bitcoin",
            Self::Doge => "Dogecoin",
            Self::ArcUsd => "USDC (Arc)",
            Self::Sol => "Solana",
        }
    }

    pub const fn sym(self) -> &'static str {
        match self {
            Self::Bsv => "BSV",
            Self::Ltc => "LTC",
            Self::Bch => "BCH",
            Self::Btc => "BTC",
            Self::Doge => "DOGE",
            Self::ArcUsd => "USDC",
            Self::Sol => "SOL",
        }
    }

    pub const fn code(self) -> &'static str {
        self.sym()
    }

    pub const fn decimals(self) -> u32 {
        match self {
            Self::ArcUsd => 6,
            Self::Sol => 9,
            _ => 8,
        }
    }

    pub const fn about_title(self) -> &'static str {
        match self {
            Self::Bsv => "What is BSV?",
            Self::Ltc => "What is Litecoin?",
            Self::Bch => "What is Bitcoin Cash?",
            Self::Btc => "What is Bitcoin?",
            Self::Doge => "What is Dogecoin?",
            Self::ArcUsd => "What is USDC (Arc)?",
            Self::Sol => "What is Solana?",
        }
    }

    pub const fn about_lede(self) -> &'static str {
        match self {
            Self::Bsv => "Bitcoin SV restores the original Bitcoin protocol for instant peer-to-peer electronic cash and on-chain data at scale.",
            Self::Ltc => "Litecoin is a peer-to-peer cryptocurrency created in 2011 with fast 2.5-minute blocks and low transaction fees.",
            Self::Bch => "Bitcoin Cash is a peer-to-peer electronic cash fork focused on fast payments and larger blocks.",
            Self::Btc => "Bitcoin is the original decentralized digital currency secured by proof-of-work.",
            Self::Doge => "Dogecoin is an open-source peer-to-peer digital currency favored for fast, low-fee everyday transfers.",
            Self::ArcUsd => "USDC on Arc is a dollar-pegged stablecoin available for experimental wrapping and holding in HandCash.",
            Self::Sol => "Solana is a high-throughput proof-of-stake blockchain for native SOL and SPL tokens, accessed directly via JSON-RPC.",
        }
    }
}

/// Mirrors `src/wallet/collectionView.ts` (`list` | `grid`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CollectionView {
    #[default]
    Grid,
    List,
}

impl CollectionView {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Grid => "grid",
            Self::List => "list",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim() {
            "list" => Self::List,
            _ => Self::Grid,
        }
    }
}

/// Mirrors `src/wallet/fiatCurrency.ts` (`FIAT_OPTIONS`) and HandCash Mobile's `LocalCurrency` (25 supported currencies).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FiatCode {
    #[default]
    Usd,
    Eur,
    Gbp,
    Jpy,
    Cad,
    Aud,
    Chf,
    Cny,
    Brl,
    Mxn,
    Krw,
    Ars,
    Cop,
    Czk,
    Dkk,
    Hkd,
    Idr,
    Nok,
    Nzd,
    Php,
    Rub,
    Sek,
    Sgd,
    Thb,
    Zar,
}

impl FiatCode {
    pub const ALL: [Self; 25] = [
        Self::Usd,
        Self::Eur,
        Self::Gbp,
        Self::Jpy,
        Self::Cad,
        Self::Aud,
        Self::Chf,
        Self::Cny,
        Self::Brl,
        Self::Mxn,
        Self::Krw,
        Self::Ars,
        Self::Cop,
        Self::Czk,
        Self::Dkk,
        Self::Hkd,
        Self::Idr,
        Self::Nok,
        Self::Nzd,
        Self::Php,
        Self::Rub,
        Self::Sek,
        Self::Sgd,
        Self::Thb,
        Self::Zar,
    ];

    pub const fn index(self) -> usize {
        match self {
            Self::Usd => 0,
            Self::Eur => 1,
            Self::Gbp => 2,
            Self::Jpy => 3,
            Self::Cad => 4,
            Self::Aud => 5,
            Self::Chf => 6,
            Self::Cny => 7,
            Self::Brl => 8,
            Self::Mxn => 9,
            Self::Krw => 10,
            Self::Ars => 11,
            Self::Cop => 12,
            Self::Czk => 13,
            Self::Dkk => 14,
            Self::Hkd => 15,
            Self::Idr => 16,
            Self::Nok => 17,
            Self::Nzd => 18,
            Self::Php => 19,
            Self::Rub => 20,
            Self::Sek => 21,
            Self::Sgd => 22,
            Self::Thb => 23,
            Self::Zar => 24,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Usd => "usd",
            Self::Eur => "eur",
            Self::Gbp => "gbp",
            Self::Jpy => "jpy",
            Self::Cad => "cad",
            Self::Aud => "aud",
            Self::Chf => "chf",
            Self::Cny => "cny",
            Self::Brl => "brl",
            Self::Mxn => "mxn",
            Self::Krw => "krw",
            Self::Ars => "ars",
            Self::Cop => "cop",
            Self::Czk => "czk",
            Self::Dkk => "dkk",
            Self::Hkd => "hkd",
            Self::Idr => "idr",
            Self::Nok => "nok",
            Self::Nzd => "nzd",
            Self::Php => "php",
            Self::Rub => "rub",
            Self::Sek => "sek",
            Self::Sgd => "sgd",
            Self::Thb => "thb",
            Self::Zar => "zar",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "usd" => Some(Self::Usd),
            "eur" => Some(Self::Eur),
            "gbp" => Some(Self::Gbp),
            "jpy" => Some(Self::Jpy),
            "cad" => Some(Self::Cad),
            "aud" => Some(Self::Aud),
            "chf" => Some(Self::Chf),
            "cny" => Some(Self::Cny),
            "brl" => Some(Self::Brl),
            "mxn" => Some(Self::Mxn),
            "krw" => Some(Self::Krw),
            "ars" => Some(Self::Ars),
            "cop" => Some(Self::Cop),
            "czk" => Some(Self::Czk),
            "dkk" => Some(Self::Dkk),
            "hkd" => Some(Self::Hkd),
            "idr" => Some(Self::Idr),
            "nok" => Some(Self::Nok),
            "nzd" => Some(Self::Nzd),
            "php" => Some(Self::Php),
            "rub" => Some(Self::Rub),
            "sek" => Some(Self::Sek),
            "sgd" => Some(Self::Sgd),
            "thb" => Some(Self::Thb),
            "zar" => Some(Self::Zar),
            _ => None,
        }
    }

    pub const fn iso(self) -> &'static str {
        match self {
            Self::Usd => "USD",
            Self::Eur => "EUR",
            Self::Gbp => "GBP",
            Self::Jpy => "JPY",
            Self::Cad => "CAD",
            Self::Aud => "AUD",
            Self::Chf => "CHF",
            Self::Cny => "CNY",
            Self::Brl => "BRL",
            Self::Mxn => "MXN",
            Self::Krw => "KRW",
            Self::Ars => "ARS",
            Self::Cop => "COP",
            Self::Czk => "CZK",
            Self::Dkk => "DKK",
            Self::Hkd => "HKD",
            Self::Idr => "IDR",
            Self::Nok => "NOK",
            Self::Nzd => "NZD",
            Self::Php => "PHP",
            Self::Rub => "RUB",
            Self::Sek => "SEK",
            Self::Sgd => "SGD",
            Self::Thb => "THB",
            Self::Zar => "ZAR",
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Usd => "United States Dollar",
            Self::Eur => "Eurozone Euro",
            Self::Gbp => "British Pound",
            Self::Jpy => "Japanese Yen",
            Self::Cad => "Canadian Dollar",
            Self::Aud => "Australian Dollar",
            Self::Chf => "Swiss Franc",
            Self::Cny => "Chinese Yuan",
            Self::Brl => "Brazilian Real",
            Self::Mxn => "Mexican Peso",
            Self::Krw => "Korean Won",
            Self::Ars => "Argentinian Peso",
            Self::Cop => "Colombian Peso",
            Self::Czk => "Czech Koruna",
            Self::Dkk => "Danish Krone",
            Self::Hkd => "Hong Kong Dollar",
            Self::Idr => "Indonesian Rupiah",
            Self::Nok => "Norwegian Krone",
            Self::Nzd => "New Zealand Dollar",
            Self::Php => "Philippine Peso",
            Self::Rub => "Russian Ruble",
            Self::Sek => "Swedish Krona",
            Self::Sgd => "Singapore Dollar",
            Self::Thb => "Thai Baht",
            Self::Zar => "South African Rand",
        }
    }

    pub const fn flag(self) -> &'static str {
        match self {
            Self::Usd => "🇺🇸",
            Self::Eur => "🇪🇺",
            Self::Gbp => "🇬🇧",
            Self::Jpy => "🇯🇵",
            Self::Cad => "🇨🇦",
            Self::Aud => "🇦🇺",
            Self::Chf => "🇨🇭",
            Self::Cny => "🇨🇳",
            Self::Brl => "🇧🇷",
            Self::Mxn => "🇲🇽",
            Self::Krw => "🇰🇷",
            Self::Ars => "🇦🇷",
            Self::Cop => "🇨🇴",
            Self::Czk => "🇨🇿",
            Self::Dkk => "🇩🇰",
            Self::Hkd => "🇭🇰",
            Self::Idr => "🇮🇩",
            Self::Nok => "🇳🇴",
            Self::Nzd => "🇳🇿",
            Self::Php => "🇵🇭",
            Self::Rub => "🇷🇺",
            Self::Sek => "🇸🇪",
            Self::Sgd => "🇸🇬",
            Self::Thb => "🇹🇭",
            Self::Zar => "🇿🇦",
        }
    }

    pub const fn has_decimals(self) -> bool {
        !matches!(
            self,
            Self::Jpy | Self::Krw | Self::Ars | Self::Cop | Self::Czk | Self::Idr
        )
    }

    pub const fn symbol(self) -> &'static str {
        match self {
            Self::Usd | Self::Cad | Self::Aud | Self::Mxn | Self::Ars | Self::Hkd | Self::Nzd | Self::Sgd => "$",
            Self::Eur => "€",
            Self::Gbp => "£",
            Self::Jpy | Self::Cny => "¥",
            Self::Chf => "Fr.",
            Self::Brl => "R$",
            Self::Krw => "₩",
            Self::Cop => "Col$",
            Self::Czk => "Kč",
            Self::Dkk => "Kr",
            Self::Idr => "Rp",
            Self::Nok | Self::Sek => "kr",
            Self::Php => "₱",
            Self::Rub => "₽",
            Self::Thb => "฿",
            Self::Zar => "R",
        }
    }
}

/// Mirrors `src/machines/sendMachine.ts` stages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendStage {
    EditingDestination,
    EditingAmount,
    Confirming,
    Failure(String),
}

impl SendStage {
    pub fn as_attr(&self) -> &'static str {
        match self {
            Self::EditingDestination => "editing.destination",
            Self::EditingAmount => "editing.amount",
            Self::Confirming => "confirming",
            Self::Failure(_) => "failure",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SendUnit {
    #[default]
    Fiat,
    Bsv,
    Sats,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecipientKind {
    P2pkhAddress(String),
    PeerPay { identity_key: String },
    IdentityKey(String),
    Handle(String),
}

impl RecipientKind {
    pub fn display_label(&self) -> String {
        match self {
            Self::P2pkhAddress(a) => crate::state::truncate_mid(a, 10),
            Self::PeerPay { identity_key } | Self::IdentityKey(identity_key) => {
                crate::state::truncate_mid(identity_key, 10)
            }
            Self::Handle(h) => {
                if h.contains('@') {
                    format!("@{h}")
                } else {
                    format!("${h}")
                }
            }
        }
    }

    pub fn raw_value(&self) -> String {
        match self {
            Self::P2pkhAddress(a) => a.clone(),
            Self::PeerPay { identity_key } => format!("peerpay:{identity_key}"),
            Self::IdentityKey(k) => k.clone(),
            Self::Handle(h) => {
                if h.contains('@') {
                    format!("@{h}")
                } else {
                    format!("${h}")
                }
            }
        }
    }
}

/// Classify a send recipient input (P2PKH address, `peerpay:` URI, 66-hex compressed pubkey,
/// `$handle`, or BRC-169 `@handle` / `@handle@domain` / `$handle@domain`).
pub fn classify_recipient(raw: &str) -> Option<RecipientKind> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix("peerpay:") {
        let key = rest.split(['?', '#']).next().unwrap_or("").trim();
        if is_compressed_pubkey_hex(key) {
            return Some(RecipientKind::PeerPay {
                identity_key: key.to_ascii_lowercase(),
            });
        }
        return None;
    }
    if is_compressed_pubkey_hex(trimmed) {
        return Some(RecipientKind::IdentityKey(trimmed.to_ascii_lowercase()));
    }
    if let Some(rest) = trimmed
        .strip_prefix("@$")
        .or_else(|| trimmed.strip_prefix('$'))
        .or_else(|| trimmed.strip_prefix('@'))
    {
        let clean = rest.trim();
        let (handle_part, domain_opt) = match clean.split_once('@') {
            Some((h, d)) => (h.trim(), Some(d.trim().to_ascii_lowercase())),
            None => (clean, None),
        };
        let h_lower = handle_part.to_ascii_lowercase();
        let h_bytes = h_lower.as_bytes();
        let is_alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
        let handle_ok = !h_bytes.is_empty()
            && h_bytes.len() <= 64
            && is_alnum(h_bytes[0])
            && is_alnum(h_bytes[h_bytes.len() - 1])
            && h_bytes
                .iter()
                .all(|b| is_alnum(*b) || matches!(*b, b'.' | b'_' | b'-'));
        if !handle_ok {
            return None;
        }
        if let Some(domain) = domain_opt {
            let d_bytes = domain.as_bytes();
            let domain_ok = !d_bytes.is_empty()
                && !domain.contains('@')
                && domain.contains('.')
                && !domain.contains("..")
                && is_alnum(d_bytes[0])
                && is_alnum(d_bytes[d_bytes.len() - 1])
                && d_bytes
                    .iter()
                    .all(|b| is_alnum(*b) || matches!(*b, b'.' | b'-'));
            if !domain_ok {
                return None;
            }
            if domain == handcash_primitives::HOME_HANDLE_DOMAIN {
                return Some(RecipientKind::Handle(h_lower));
            }
            return Some(RecipientKind::Handle(format!("{h_lower}@{domain}")));
        }
        return Some(RecipientKind::Handle(h_lower));
    }
    if handcash_primitives::keys::decode_p2pkh_address(trimmed).is_ok() {
        return Some(RecipientKind::P2pkhAddress(trimmed.to_string()));
    }
    None
}

fn is_compressed_pubkey_hex(s: &str) -> bool {
    s.len() == 66
        && (s.starts_with("02") || s.starts_with("03"))
        && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Mirrors `src/wallet/paymentFilters.ts`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PaymentKindFilter {
    #[default]
    All,
    Spent,
    Earned,
    Event,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PaymentStatusFilter {
    #[default]
    All,
    Success,
    Unconfirmed,
    Failed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PaymentTimeFilter {
    #[default]
    All,
    H24,
    D7,
    D30,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PaymentFilters {
    pub kind: PaymentKindFilter,
    pub status: PaymentStatusFilter,
    pub time: PaymentTimeFilter,
    pub origin: Option<String>,
}

impl PaymentFilters {
    pub fn active_count(&self) -> usize {
        let mut n = 0;
        if self.kind != PaymentKindFilter::All {
            n += 1;
        }
        if self.status != PaymentStatusFilter::All {
            n += 1;
        }
        if self.time != PaymentTimeFilter::All {
            n += 1;
        }
        if self.origin.is_some() {
            n += 1;
        }
        n
    }

    pub fn matches(&self, row: &handcash_storage::ActivityRow, now_ms: i64) -> bool {
        let dir = row.direction.to_ascii_lowercase();
        let kind = row.kind.to_ascii_lowercase();
        let status = row.status.to_ascii_lowercase();

        let kind_ok = match self.kind {
            PaymentKindFilter::All => true,
            PaymentKindFilter::Spent => {
                dir == "out" || dir == "outgoing" || dir == "spent" || row.satoshis < 0
            }
            PaymentKindFilter::Earned => {
                dir == "in" || dir == "incoming" || dir == "earned" || row.satoshis > 0
            }
            PaymentKindFilter::Event => {
                (crate::activity_display::is_event_method(&kind)
                    && !(row.satoshis != 0
                        && crate::activity_display::is_value_transfer_method(&kind)))
                    || (row.satoshis == 0
                        && dir != "out"
                        && dir != "outgoing"
                        && dir != "in"
                        && dir != "incoming")
            }
        };
        if !kind_ok {
            return false;
        }

        let is_failed = status.contains("fail")
            || status.contains("error")
            || status.contains("reject")
            || status.contains("invalidat")
            || status == "abandoned";
        let is_unconfirmed = !is_failed
            && (status.contains("pending")
                || status.contains("unconfirmed")
                || status.contains("unproven")
                || status.contains("orphan")
                || status.contains("retry")
                || status == "signed"
                || status == "queued"
                || status == "accepted"
                || status == "broadcast"
                || status == "seen");
        let status_ok = match self.status {
            PaymentStatusFilter::All => true,
            PaymentStatusFilter::Success => !is_failed,
            PaymentStatusFilter::Unconfirmed => is_unconfirmed,
            PaymentStatusFilter::Failed => is_failed,
        };
        if !status_ok {
            return false;
        }

        let time_ok = match self.time {
            PaymentTimeFilter::All => true,
            PaymentTimeFilter::H24 => now_ms.saturating_sub(row.sort_ts_ms) <= 24 * 60 * 60 * 1000,
            PaymentTimeFilter::D7 => {
                now_ms.saturating_sub(row.sort_ts_ms) <= 7 * 24 * 60 * 60 * 1000
            }
            PaymentTimeFilter::D30 => {
                now_ms.saturating_sub(row.sort_ts_ms) <= 30 * 24 * 60 * 60 * 1000
            }
        };
        if !time_ok {
            return false;
        }

        if let Some(ref origin) = self.origin {
            let row_origin = row.app_origin.as_deref().unwrap_or("wallet");
            if row_origin != origin.as_str() {
                return false;
            }
        }
        true
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DisplayCurrency {
    #[default]
    Bsv,
    Usd,
}

impl DisplayCurrency {
    pub const fn as_attr(self) -> &'static str {
        match self {
            Self::Bsv => "bsv",
            Self::Usd => "usd",
        }
    }

    pub const fn toggle(self) -> Self {
        match self {
            Self::Bsv => Self::Usd,
            Self::Usd => Self::Bsv,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToastNotice {
    pub title: String,
    pub body: Option<String>,
    pub tone: &'static str,
}

impl ToastNotice {
    /// Normalize legacy `"info"` / unknown tones onto TS `ToastTone` (`"success" | "error" | "neutral"`).
    pub fn normalized_tone(&self) -> &'static str {
        match self.tone {
            "error" => "error",
            "neutral" | "info" => "neutral",
            _ => "success",
        }
    }

    /// Auto-dismiss duration matching `src/wallet/toast.ts` (`showToast` / `toastCopied`).
    pub fn duration_ms(&self) -> u64 {
        match self.normalized_tone() {
            "error" => 14_000,
            "neutral" => 10_500,
            _ => {
                let low = self.title.trim().to_ascii_lowercase();
                if low.starts_with("copied") || low.ends_with("copied") {
                    4_500
                } else {
                    5_500
                }
            }
        }
    }
}

#[cfg(test)]
mod payment_filters_ts_port_tests {
    use super::*;
    use handcash_storage::ActivityRow;

    fn entry(id: &str, status: &str) -> ActivityRow {
        ActivityRow {
            activity_id: id.to_string(),
            txid: None,
            kind: "payment".to_string(),
            direction: "out".to_string(),
            satoshis: -1000,
            status: status.to_string(),
            title: "send".to_string(),
            counterparty: None,
            app_origin: Some("wallet".to_string()),
            sort_ts_ms: 1_700_000_000_000,
        }
    }

    // Ported 1:1 from `src/wallet/paymentFilters.test.ts`
    #[test]
    fn filters_failed_rows_only() {
        let now = 1_700_000_000_000;
        let rows = [
            entry("ok", "complete"),
            entry("bad", "failed"),
            entry("live", "pending"),
        ];
        let f = PaymentFilters {
            status: PaymentStatusFilter::Failed,
            ..Default::default()
        };
        let ids: Vec<&str> = rows
            .iter()
            .filter(|r| f.matches(r, now))
            .map(|r| r.activity_id.as_str())
            .collect();
        assert_eq!(ids, vec!["bad"]);
    }

    #[test]
    fn filters_success_rows_without_failed() {
        let now = 1_700_000_000_000;
        let rows = [
            entry("ok", "complete"),
            entry("bad", "failed"),
            entry("live", "pending"),
        ];
        let f = PaymentFilters {
            status: PaymentStatusFilter::Success,
            ..Default::default()
        };
        let ids: Vec<&str> = rows
            .iter()
            .filter(|r| f.matches(r, now))
            .map(|r| r.activity_id.as_str())
            .collect();
        assert_eq!(ids, vec!["ok", "live"]);
    }

    #[test]
    fn matches_failed_status_directly() {
        let now = 1_700_000_000_000;
        let f = PaymentFilters {
            status: PaymentStatusFilter::Failed,
            ..Default::default()
        };
        assert!(f.matches(&entry("bad", "failed"), now));
        assert!(!f.matches(&entry("ok", "complete"), now));
    }
}
