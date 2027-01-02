// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pure `aeon-native` (`AeonTree` + `AeonTreeApp` + `run_tree_app`) UI layer —
//! zero Dioxus, zero `VirtualDom`, zero WebKitGTK.
//!
//! Architecture (`UI = f(statechart)`):
//! 1. Statecharts (`BootstrapMachine`, `AppMachine`) run inside [`MachineHost`]
//!    over `aeon_primitives::Actor` with no-op suppression.
//! 2. [`HandCashTreeApp`] implements [`aeon_native::AeonTreeApp`] and projects the
//!    active screen directly into [`aeon_native::AeonTree`] via [`aeon_native::TreeBuilder`].
//! 3. Background startup & service updates wake Winit directly via [`aeon_native::AeonWakeHandle`].

pub mod auth;
pub mod bootstrap;
pub mod dashboard;
pub mod panels;
pub mod permissions;

use crate::brc100_native::{
    current_pending_permission, resolve_pending_permission, set_pending_grant_duration,
    subscribe_permissions, PendingPermissionModal,
};
use crate::css_scope::{PLATFORM, ROOT_CLASSES, SCOPED_SHEETS};
use crate::legacy_import::{
    estimate_main_wallet_fee_needed, get_source_for_account, parse_import_secret,
    remove_source_for_account, save_source_for_account, scan_source_on_chain, sweep_source_coins,
    AccountScope,
};
use crate::machines::{
    session_to_wallet_profile, AuthFormMode, DisplayCurrency, FiatCode, MarketCoin, NavChild,
    NavSection, OnboardBackupMode, OnboardFlowEvent, OnboardFlowMachine, OnboardFlowState,
    OnboardProtectMode, OnboardRoute, OnboardStep, RestoreRole, SettingSubpage, ToastNotice,
};
use crate::native_ui::auth::{project_auth, AuthFormState, KeysBackupKind};
use crate::native_ui::bootstrap::{
    project_bootstrap, BootstrapEvent, BootstrapMachine, BootstrapState,
};
use crate::native_ui::dashboard::{project_dashboard, DashboardViewModel, IdentityHandleDraft, SendDraft};
use crate::native_ui::panels::{
    CollectablesState, DevKeysPendingAction, DevKeysRenameTarget, DevKeysState, DevicesState,
    LegacyImportState, MessagesState, MessagesTab, SettingsBackupKind, SettingsSubState, SwapDraft,
};
use handcash_machines::async_action::{AsyncActionConfirm, AsyncActionEvent};
use handcash_machines::dev_keys_panel::DevKeysPanelEvent;
use crate::native_ui::permissions::{project_permission_modal, PermissionDraft};
use crate::scan_login::{spawn_scan_login_relay, ScanLoginPhase};
use crate::startup::StartupPhase;
use crate::state::{AcceptedCoins, AppServices, FxRates, LabFeature, SessionSummary, WalletSnapshot};
use handcash_machines::history_recovery::{
    HistoryRecoveryEvent, HistoryRecoveryMachine, HistoryRecoveryState, HistoryRestoreStage,
};
use handcash_primitives::brc140::Brc140IssuedSet;
use crate::swap_service::{
    browse_swap_offer_book, decimal_to_units, draft_offer_at_market, execute_exolix_swap,
    fetch_exolix_quote, fill_offer, parse_swap_asset, route_swap_with_records, units_to_decimal,
    ExolixRefusal, MakerTrackRecord,
    RankedSwapRoute, SignedSwapOffer,
};
use crate::swap_settle::{
    cancel_own_swap_offer, own_taken_of, publish_own_swap_offer, serve_swap_settle,
    take_swap_offer,
};
use crate::theme::{
    cached_theme_override_css, read_resolved_theme, AppearancePreference, HANDCASH_AEON_CSS,
};
use crate::ui_helpers::{ImportSourceKind, SecretFields};
use aeon_native::{
    AeonTreeApp, EventResponse, ImageAttr, ImagePixels, Key, NativeEvent, NodeId, TreeAppContext,
    TreeBuilder,
};
use aeon_primitives::{Actor, Snapshot, Statechart};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

/// Pure Rust statechart host replacing `aeon_dioxus::use_aeon_machine`.
/// Reports whether a transition actually changed the snapshot so no-op events
/// never trigger tree rebuilds.
#[derive(Debug, Clone)]
pub struct MachineHost<M: Statechart> {
    actor: Actor<M>,
}

impl<M: Statechart> Default for MachineHost<M> {
    fn default() -> Self {
        Self::new(M::Input::default())
    }
}

impl<M: Statechart> MachineHost<M> {
    pub fn new(input: M::Input) -> Self {
        Self {
            actor: Actor::new(input),
        }
    }

    pub fn snapshot(&self) -> &Snapshot<M::State, M::Context> {
        self.actor.snapshot()
    }

    pub fn state(&self) -> &M::State {
        self.actor.state()
    }

    pub fn context(&self) -> &M::Context {
        self.actor.context()
    }

    pub fn send(&mut self, event: M::Event) -> bool {
        let before = self.actor.snapshot().clone();
        let after = self.actor.send(event);
        *after != before
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputField {
    AuthHandle,
    AuthPassword,
    AuthMnemonic,
    OnboardProtectPassword,
    OnboardProtectConfirm,
    HistoryLegacyPassword,
    SendRecipient,
    SendAmount,
    PermAutoPayMaxUsd,
    PermAutoPayHours,
    CollectSearch,
    CollectSendRecipient,
    CollectBurnConfirm,
    BntRecipient,
    BntAmount,
    SwapAmount,
    SwapTakeAmount,
    ChatDraft,
    ImportPrimary,
    ImportSecondary,
    ImportLabel,
    ImportItemSearch,
    DevicePairJson,
    BackupRevealPassword,
    HistoryBackupUrl,
    RecoverTxId,
    WipeConfirm,
    BuyHandle,
    SolanaRpcUrl,
    ServiceWalletStorage,
    ServiceMessagebox,
    ServiceOverlay,
    SettingsDeviceAuthPassword,
    DevKeyLabel,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeAction {
    RetryBootstrap,
    SetAuthMode(AuthFormMode),
    StartScanLogin,
    CancelScanLogin,
    StartBrc100Migration,
    SetRestoreRole(RestoreRole),
    SubmitUnlock,
    StartDeviceUnlock,
    CancelDeviceUnlock,
    UnlockRetryHolding,
    UnlockUseNewWalletHere,
    EnableDeviceUnlock,
    DisableDeviceUnlock,
    SubmitCreate,
    SetOnboardBackupKind(KeysBackupKind),
    ToggleOnboardSliceExpand(usize),
    CopyOnboardSlice(usize),
    ConfirmOnboardSlice(usize),
    RotateOnboardSlices,
    CopyOnboardPhrase,
    ConfirmOnboardBackup,
    DeferOnboardBackup,
    SetOnboardBackupMode(OnboardBackupMode),
    SetOnboardAcceptedCoins(AcceptedCoins),
    SetOnboardFiat(FiatCode),
    SetOnboardProtectMode(OnboardProtectMode),
    SubmitOnboardProtect,
    StartHistoryRestore,
    SkipHistoryRestore,
    OnboardNext,
    OnboardBack,
    SubmitRestore,
    SelectSection(NavSection),
    OpenChild(NavChild),
    CloseChild,
    ToggleCurrency,
    SelectCoin(MarketCoin),
    CycleAppearance,
    CycleFiatCode,
    SetFiatCode(FiatCode),
    ToggleSfx,
    ToggleInAppBrowser,
    UpdateCheck,
    UpdateDownload,
    UpdateInstall,
    UpdateSetMode(String),
    RemoveFriend(String),
    RequestDeleteNote(String),
    ConfirmDeleteNote(String),
    CancelDeleteNote,
    CpfpTx(String),
    RebroadcastTx(String),
    ReviewSend,
    BackFromSend,
    ConfirmSend,
    LockWallet,
    // BRC-100 permission modals
    SetPermissionDuration(u64, String),
    TogglePermissionAutoPay,
    ResolvePermission(u64, bool),
    // Collectables multi-select / send / burn + BNT
    ToggleCollectShelf(String),
    ToggleCollectSelectMode,
    ToggleCollectItem(String),
    ClearCollectSelection,
    OpenSendSelectedCollectables,
    OpenBurnSelectedCollectables,
    ReviewSendCollectables(Vec<String>),
    BackFromSendCollectables,
    ConfirmSendCollectables(Vec<String>),
    ConfirmBurnCollectables(Vec<String>),
    OpenBntComposer(String),
    CloseBntComposer,
    ReviewBntSend,
    RenewIptBeacon(String),
    RetireIptAsset(String),
    OpenInMarket,
    ClaimExistingHandle,
    OpenHandleMarket,
    BuyHandleSubmit,
    ResumeHandlePurchases,
    ResetHandleCardPreview,
    // Swaps
    SetSwapFrom(MarketCoin),
    SetSwapTo(MarketCoin),
    FlipSwapPair,
    GetSwapQuote,
    PickSwapRoute(usize),
    ReviewSwap,
    BackFromSwapReview,
    ConfirmSwap,
    ToggleOfferParts,
    PublishSwapOffer,
    LoadSwapOffers,
    ReviewPeerOffer(String),
    CancelPeerOfferReview,
    ConfirmTakePeerOffer(String),
    CancelOwnSwapOffer(String),
    RefreshSwapStatus,
    // P2P Messages
    SelectChatPeer(String),
    SetMessagesTab(MessagesTab),
    SendChatMessage(String),
    // Legacy Import
    SetImportKind(ImportSourceKind),
    SubmitLegacyImport,
    OpenLegacyMigrateLogin,
    OpenLegacyImportAndScan(String),
    RemoveLegacySource(String),
    ScanLegacySource(String),
    RequestLegacyCoinSweep(String),
    ConfirmLegacyCoinSweep,
    CancelLegacyCoinSweep,
    OpenLegacyItemBrowser(String),
    CloseLegacyItemBrowser,
    ToggleLegacyItem(String),
    SelectLegacyItemsPage(Vec<String>),
    SelectAllLegacyItems(String),
    ClearLegacyItemSelection,
    SetLegacyItemPage(usize),
    ImportSelectedLegacyItems(String),
    ConfirmLegacyFeeFunding,
    CancelLegacyFeeFunding,
    PauseLegacyItemSweep(String),
    DismissLegacyMigrationJob(String),
    OpenLegacyMigrationJob(String),
    // Devices
    LinkPeerDevice,
    RemovePeerDevice(String),
    // Settings subpages
    SetSettingsBackupKind(SettingsBackupKind),
    ToggleRevealSecret,
    ToggleSettingsSliceExpand(usize),
    CopySettingsSlice(usize),
    ConfirmSettingsSlice(usize),
    RotateSettingsSlices,
    CopySettingsSecret,
    ConfirmSettingsBackup,
    SaveHistoryBackupUrl,
    SetHistoryBackupFileOnly,
    SetHistoryBackupCloudDefault,
    UploadHistoryBackupNow,
    ExportHistoryBackupLocal,
    ImportHistoryBackupLocal,
    RestoreHistoryBackupFromCloud,
    RestoreLocalHistorySnapshot(String),
    ConfirmHistoryBackupSaved,
    CheckRecoverTx,
    ResendBrc29Notice(String),
    RefreshDependencyHealth,
    HealWalletUtxos,
    ToggleLab(LabFeature),
    SaveSolanaRpcUrl,
    ResetSolanaRpcUrl,
    SaveServiceWalletStorage,
    ResetServiceWalletStorage,
    SaveServiceMessagebox,
    ResetServiceMessagebox,
    SaveServiceOverlay,
    ResetServiceOverlay,
    ToggleWipeRecoveryAck,
    CheckWipeReadiness,
    VaultRotationPause,
    VaultRotationResume,
    VaultRotationAbort,
    DecideIncomingTransfer {
        transfer_id: String,
        accept: bool,
    },
    // Developer keys
    DevKeyCreate,
    DevKeyStartRename(u32),
    DevKeyStartRenameLegacyStub(String),
    DevKeySaveRename,
    DevKeyCancelRename,
    DevKeyCopyPubkey(String),
    DevKeyToggleReveal(u32),
    DevKeyCopyPrivateKey(u32),
    DevKeyCopyEnv(u32),
    DevKeyToggleCert(u32),
    DevKeyStartFund(u32),
    DevKeyRequestCopyConfig(u32),
    DevKeyRequestRevokeCert(u32),
    DevKeyRequestRecover(u32),
    DevKeyRefresh(u32),
    DevKeyRequestRemove(u32),
    DevKeyRequestRemoveLegacyStub(String),
    DevKeyConfirmAction,
    DevKeyCancelConfirm,
    SelectDefaultHandle(String),
}

#[derive(Default)]
pub struct ActionRegistry {
    clicks: HashMap<NodeId, TreeAction>,
    inputs: HashMap<NodeId, InputField>,
    submits: HashMap<NodeId, TreeAction>,
    orbit_nodes: Vec<NodeId>,
}

impl ActionRegistry {
    pub fn clear(&mut self) {
        self.clicks.clear();
        self.inputs.clear();
        self.submits.clear();
        self.orbit_nodes.clear();
    }

    pub fn on_click(&mut self, node: NodeId, action: TreeAction) {
        self.clicks.insert(node, action);
    }

    pub fn on_input(&mut self, node: NodeId, field: InputField) {
        self.inputs.insert(node, field);
    }

    pub fn on_submit(&mut self, node: NodeId, action: TreeAction) {
        self.submits.insert(node, action);
    }

    pub fn on_orbit(&mut self, node: NodeId) {
        self.orbit_nodes.push(node);
    }

    pub fn is_orbit_node(&self, node: NodeId) -> bool {
        self.orbit_nodes.contains(&node)
    }
}

/// Pure `AeonTree` projection of Aeon `TextOverflow` (`mode="carousel"`),
/// matching `[data-aeon-scope='text-overflow']` and `aeon-text-overflow-carousel` in `handcash.css`.
/// Static (`fit`) when `text` fits within `max_fit_chars`; emits `carousel` with a duplicated
/// `aria-hidden` track item when overflowing (never truncates with ellipsis).
pub fn project_text_overflow(
    builder: &mut TreeBuilder<'_>,
    parent: NodeId,
    class: &str,
    text: &str,
    max_fit_chars: usize,
) -> NodeId {
    let overflows = text.chars().count() > max_fit_chars;
    let state = if overflows { "carousel" } else { "fit" };
    let mut root = builder
        .span(parent)
        .scope("text-overflow")
        .attr("data-aeon-mode", "carousel")
        .state(state)
        .inline_style("display:inline-flex;align-items:center;min-width:0;max-width:100%;overflow:hidden;");
    if !class.is_empty() {
        root = root.class(class);
    }
    root.children(|b, scope_id| {
        b.span(scope_id)
            .attr("data-aeon-part", "viewport")
            .inline_style("display:flex;align-items:center;min-width:0;width:100%;max-width:100%;overflow:hidden;")
            .children(|b, vp| {
                let item_style = if overflows {
                    "display:inline-block;flex-shrink:0;white-space:nowrap;padding-right:24px;"
                } else {
                    "display:inline-block;flex-shrink:0;white-space:nowrap;"
                };
                b.span(vp)
                    .attr("data-aeon-part", "track")
                    .inline_style("display:inline-flex;align-items:center;flex-shrink:0;gap:0;width:max-content;white-space:nowrap;")
                    .children(|b, track| {
                        b.span(track)
                            .attr("data-aeon-part", "item")
                            .inline_style(item_style)
                            .text(text);
                        if overflows {
                            b.span(track)
                                .attr("data-aeon-part", "item")
                                .attr("aria-hidden", "true")
                                .inline_style(item_style)
                                .text(text);
                        }
                    });
            });
    })
    .finish()
}

fn parse_bnt_ui_units(raw: &str, dec: u8) -> Result<u64, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("Enter an amount first.".to_string());
    }
    let scale = 10u128
        .checked_pow(dec as u32)
        .ok_or_else(|| "Unsupported token decimals.".to_string())?;
    let (whole_s, frac_s) = match s.split_once('.') {
        Some((w, f)) => (w, f),
        None => (s, ""),
    };
    if whole_s.is_empty() && frac_s.is_empty() {
        return Err("Amount must be a positive number.".to_string());
    }
    if !whole_s.bytes().all(|b| b.is_ascii_digit()) || !frac_s.bytes().all(|b| b.is_ascii_digit()) {
        return Err("Amount must contain only digits and an optional decimal point.".to_string());
    }
    if frac_s.len() > dec as usize {
        return Err(format!("Amount supports at most {dec} decimal places."));
    }
    let whole: u128 = if whole_s.is_empty() {
        0
    } else {
        whole_s.parse().map_err(|_| "Amount is too large.".to_string())?
    };
    let frac_padded = if frac_s.is_empty() {
        0u128
    } else {
        let pad = dec as usize - frac_s.len();
        let mut buf = frac_s.to_string();
        for _ in 0..pad {
            buf.push('0');
        }
        buf.parse().map_err(|_| "Amount is too large.".to_string())?
    };
    let total = whole
        .checked_mul(scale)
        .and_then(|v| v.checked_add(frac_padded))
        .ok_or_else(|| "Amount overflows u64.".to_string())?;
    let units = u64::try_from(total).map_err(|_| "Amount overflows u64.".to_string())?;
    if units == 0 {
        return Err("Amount must be greater than zero.".to_string());
    }
    Ok(units)
}

fn brand_logo_image() -> Option<ImageAttr> {
    static PIXELS: OnceLock<Option<ImagePixels>> = OnceLock::new();
    let pixels = PIXELS
        .get_or_init(|| {
            let decoded = image::load_from_memory(include_bytes!(
                "../../assets/brand/handcash-logo-black-green.png"
            ))
            .ok()?
            .to_rgba8();
            let (w, h) = decoded.dimensions();
            ImagePixels::rgba8(w, h, decoded.into_raw()).ok()
        })
        .clone()?;
    Some(ImageAttr::new(pixels))
}

/// Declarative onboarding fixture seed for `handcash-rsi --group onboarding`.
#[derive(Debug, Clone, Default)]
pub struct OnboardingRsiSeed {
    pub mode: Option<AuthFormMode>,
    pub handle: Option<String>,
    pub password: Option<String>,
    pub mnemonic: Option<String>,
    pub error: Option<String>,
    pub pending_backup_phrase: Option<String>,
    pub pending_backup_copied: bool,
    pub backup_kind: Option<KeysBackupKind>,
    pub brc140_set: Option<Brc140IssuedSet>,
    pub saved_slices: Vec<usize>,
    pub onboard_step: Option<(OnboardRoute, OnboardStep)>,
    pub backup_option: Option<OnboardBackupMode>,
    pub accept_coins: Option<AcceptedCoins>,
    pub fiat_code: Option<FiatCode>,
    pub protect_mode: Option<OnboardProtectMode>,
    pub protect_none_allowed: Option<bool>,
    pub history_state: Option<HistoryRecoveryState>,
    pub history_bytes: Option<u64>,
    pub history_error: Option<String>,
    pub scan_phase: Option<ScanLoginPhase>,
    pub unlock_opening: bool,
    pub unlock_awaiting_device: bool,
    pub unlock_holding_blocked: bool,
    pub offer_restore_on_lock: bool,
    pub unlock_nudge: bool,
    pub recovery_only: bool,
    pub force_locked: bool,
    pub open_legacy_import: bool,
    pub pending_coin_sweep_confirm: Option<(String, String, u64)>,
}

/// Pure-Rust `AeonTreeApp` hosting HandCash Desktop directly on `aeon-native`
/// (`AeonTree` -> Taffy -> Parley -> Vello, zero Dioxus / zero WebKitGTK).
pub struct HandCashTreeApp {
    startup_rx: Option<tokio::sync::watch::Receiver<StartupPhase>>,
    bootstrap: MachineHost<BootstrapMachine>,
    services: Option<Arc<AppServices>>,
    app_machine: MachineHost<handcash_machines::app::AppMachine>,
    unlock_machine: MachineHost<handcash_machines::unlock::UnlockMachine>,
    onboard_flow: MachineHost<OnboardFlowMachine>,
    history_recovery: MachineHost<HistoryRecoveryMachine>,
    session: Option<SessionSummary>,
    snap: WalletSnapshot,
    fx: FxRates,
    auth_form: AuthFormState,
    nav_section: NavSection,
    nav_child: Option<NavChild>,
    currency: DisplayCurrency,
    selected_coin: MarketCoin,
    fiat_code: FiatCode,
    appearance: AppearancePreference,
    send_draft: SendDraft,
    identity_handle: IdentityHandleDraft,
    swap: SwapDraft,
    collectables: CollectablesState,
    messages: MessagesState,
    legacy_import: LegacyImportState,
    devices: DevicesState,
    dev_keys: DevKeysState,
    settings_sub: SettingsSubState,
    permission_draft: PermissionDraft,
    pending_permission: Option<PendingPermissionModal>,
    toast: Option<ToastNotice>,
    notes_cache: Option<crate::notes::OpenedNotes>,
    pending_delete_note_id: Option<String>,
    actions: ActionRegistry,
    wake_handle: Option<aeon_native::AeonWakeHandle>,
    patch_wake_spawned: bool,
    watcher_stop: Arc<std::sync::atomic::AtomicBool>,
    handle_preview_gen: Arc<std::sync::atomic::AtomicU64>,
    auto_lock: crate::state::AutoLockTracker,
    scan_phase: ScanLoginPhase,
    swap_async_tx: std::sync::mpsc::Sender<SwapAsyncEvent>,
    swap_async_rx: std::sync::mpsc::Receiver<SwapAsyncEvent>,
    /// Wallet snapshots read off the UI thread by the refresh loop in `ensure_patch_watcher`.
    snap_async_tx: std::sync::mpsc::Sender<WalletSnapshot>,
    snap_async_rx: std::sync::mpsc::Receiver<WalletSnapshot>,
    /// Timestamp recorded on `NativeEvent::Suspended` so mobile resumes after >15 s trip BRC-249 holding freshness.
    suspended_at_ms: Option<u64>,
}

enum SwapAsyncEvent {
    QuoteLoaded {
        quote_gen: u64,
        request: (MarketCoin, MarketCoin, u128),
        ranked: Vec<RankedSwapRoute>,
        refusal_detail: Option<String>,
        offer_draft: Option<handcash_machines::swap::SwapOfferDraft>,
        maker_records: HashMap<String, MakerTrackRecord>,
    },
    QuoteExpired {
        quote_gen: u64,
    },
    ExecuteDone {
        swap_id: String,
        via: String,
    },
    ExecuteFailed(String),
    OfferPublished(String),
    OfferPublishFailed(String),
    OffersLoaded {
        offers: Vec<SignedSwapOffer>,
        filled: HashMap<String, u128>,
        maker_records: HashMap<String, MakerTrackRecord>,
    },
    OffersLoadFailed(String),
    OfferTaken(String),
    OfferTakeFailed(String),
    OfferCancelled(String),
    OfferCancelFailed(String),
    SwapsRefreshed,
    CollectableSendDone {
        txid: String,
        count: usize,
        recipient: String,
    },
    CollectableSendFailed(String),
    BntActionDone {
        title: String,
        message: String,
        clear_composer: bool,
    },
    BntActionFailed(String),
    HealthRefreshed,
    HealDone(String),
    HealFailed(String),
    RecoverTxDone(String),
    RecoverTxFailed(String),
    HistoryUploadDone(String),
    HistoryUploadFailed(String),
    HistoryLocalActionCancelled,
    HistoryLocalActionDone {
        title: &'static str,
        message: String,
    },
    HistoryLocalActionFailed {
        title: &'static str,
        error: String,
    },
    ResendNoticeDone(String),
    ResendNoticeFailed(String),
    CpfpDone(Result<handcash_engine::CpfpResult, String>),
    RebroadcastDone(Result<handcash_engine::RebroadcastResult, String>),
    DevKeyRefreshed,
    DevKeyCopiedClear(u64),
    DevKeyRecovered { satoshis: u64 },
    DevKeyRemoved,
    DevKeyActionFailed(String),
    SendBsvDone { txid: String, dev_wallet_label: Option<String> },
    SendBsvFailed(String),
    BuyHandleDone { handle: String, txid: String, price_sats: u64 },
    BuyHandleFailed(String),
    ResumeHandlePurchasesDone { issued: Vec<String>, errors: Vec<String> },
    HandleCardPreviewLoaded {
        gen: u64,
        handle: String,
        glb: Vec<u8>,
        scene: Option<Arc<crate::handle_card_3d::ParsedGlbScene>>,
    },
    HandleCardPreviewFailed { gen: u64 },
    LegacyImportScanDone(Result<String, String>),
    DeviceUnlockDone(Result<SessionSummary, String>),
    OnboardProtectDone(Result<(), String>),
    SettingsDeviceAuthDone(Result<String, String>),
    LegacyCoinSweepDone(Result<String, String>),
}

impl HandCashTreeApp {
    /// Construct a pure-`AeonTree` app driven by the background startup channel.
    pub fn from_startup_rx(rx: tokio::sync::watch::Receiver<StartupPhase>) -> Self {
        let mut app = Self {
            startup_rx: Some(rx),
            bootstrap: MachineHost::default(),
            services: None,
            app_machine: MachineHost::default(),
            unlock_machine: MachineHost::default(),
            onboard_flow: MachineHost::default(),
            history_recovery: MachineHost::default(),
            session: None,
            snap: WalletSnapshot::default(),
            fx: FxRates::default(),
            auth_form: AuthFormState::default(),
            nav_section: NavSection::Activity,
            nav_child: None,
            currency: DisplayCurrency::Usd,
            selected_coin: MarketCoin::Bsv,
            fiat_code: FiatCode::Usd,
            appearance: AppearancePreference::System,
            send_draft: SendDraft::default(),
            identity_handle: IdentityHandleDraft::default(),
            swap: SwapDraft::default(),
            collectables: CollectablesState::default(),
            messages: MessagesState::default(),
            legacy_import: LegacyImportState::default(),
            devices: DevicesState::default(),
            dev_keys: DevKeysState::default(),
            settings_sub: SettingsSubState::default(),
            permission_draft: PermissionDraft::default(),
            pending_permission: current_pending_permission(),
            toast: None,
            notes_cache: None,
            pending_delete_note_id: None,
            actions: ActionRegistry::default(),
            wake_handle: None,
            patch_wake_spawned: false,
            watcher_stop: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            handle_preview_gen: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            auto_lock: crate::state::AutoLockTracker::new(crate::state::now_ms() as u64),
            scan_phase: ScanLoginPhase::Idle,
            swap_async_tx: {
                let (tx, _rx) = std::sync::mpsc::channel();
                tx
            },
            swap_async_rx: {
                let (_tx, rx) = std::sync::mpsc::channel();
                rx
            },
            snap_async_tx: {
                let (tx, _rx) = std::sync::mpsc::channel();
                tx
            },
            snap_async_rx: {
                let (_tx, rx) = std::sync::mpsc::channel();
                rx
            },
            suspended_at_ms: None,
        };
        let (swap_tx, swap_rx) = std::sync::mpsc::channel();
        app.swap_async_tx = swap_tx;
        app.swap_async_rx = swap_rx;
        let (snap_tx, snap_rx) = std::sync::mpsc::channel();
        app.snap_async_tx = snap_tx;
        app.snap_async_rx = snap_rx;
        app.sync_from_startup_rx();
        app
    }

    /// Construct a pure-`AeonTree` app directly with initialized [`AppServices`].
    pub fn with_services(services: Arc<AppServices>) -> Self {
        let (_, rx) = tokio::sync::watch::channel(StartupPhase::Ready(services));
        Self::from_startup_rx(rx)
    }

    pub fn bootstrap_state(&self) -> BootstrapState {
        *self.bootstrap.state()
    }

    pub fn app_state(&self) -> handcash_machines::app::AppState {
        *self.app_machine.state()
    }

    pub fn nav_section(&self) -> NavSection {
        self.nav_section
    }

    pub fn set_appearance(&mut self, pref: AppearancePreference) {
        self.appearance = pref;
    }

    /// Seed onboarding / auth screen state for headless RSI evaluation (`handcash-rsi --group onboarding`).
    pub fn seed_onboarding_rsi(&mut self, seed: OnboardingRsiSeed) {
        if seed.force_locked {
            self.session = None;
        }
        if let Some(mode) = seed.mode {
            self.auth_form.mode = mode;
        }
        if let Some(handle) = seed.handle {
            self.auth_form.handle = handle;
        }
        if let Some(password) = seed.password {
            self.auth_form.password = password;
        }
        if let Some(mnemonic) = seed.mnemonic {
            self.auth_form.mnemonic = mnemonic;
        }
        self.auth_form.error = seed.error;
        self.auth_form.pending_backup_phrase = seed.pending_backup_phrase;
        self.auth_form.pending_backup_copied = seed.pending_backup_copied;
        self.auth_form.backup_kind = seed.backup_kind.unwrap_or(KeysBackupKind::Split);
        self.auth_form.brc140_set = seed.brc140_set.or_else(|| {
            if self.auth_form.backup_kind == KeysBackupKind::Split {
                self.auth_form
                    .pending_backup_phrase
                    .as_deref()
                    .and_then(|m| crate::ui_helpers::issue_brc140_set_from_mnemonic(m).ok())
            } else {
                None
            }
        });
        self.auth_form.saved_slices = seed.saved_slices.into_iter().collect();
        self.auth_form.expanded_slice = Some(0);
        self.auth_form.offer_restore_on_lock = seed.offer_restore_on_lock;
        self.auth_form.unlock_nudge = seed.unlock_nudge;
        self.auth_form.recovery_only = seed.recovery_only;
        if let Some(opt) = seed.backup_option {
            self.auth_form.backup_option = opt;
        }
        if let Some(acc) = seed.accept_coins {
            self.auth_form.accept_coins = acc;
        }
        if let Some(fiat) = seed.fiat_code {
            self.auth_form.fiat_code = fiat;
        }
        if let Some(pm) = seed.protect_mode {
            self.auth_form.protect_mode = pm;
        }
        if let Some(allowed) = seed.protect_none_allowed {
            self.auth_form.protect_none_allowed = allowed;
        }
        self.onboard_flow = MachineHost::default();
        if let Some((route, step)) = seed.onboard_step {
            self.onboard_flow.send(OnboardFlowEvent::JumpTo { route, step });
        } else if self.auth_form.pending_backup_phrase.is_some() {
            self.onboard_flow.send(OnboardFlowEvent::JumpTo {
                route: OnboardRoute::Create,
                step: OnboardStep::KeysBackup,
            });
        }
        self.history_recovery = MachineHost::default();
        if let Some(h_state) = seed.history_state {
            match h_state {
                HistoryRecoveryState::Probing => {}
                HistoryRecoveryState::Found => {
                    self.history_recovery.send(HistoryRecoveryEvent::Found {
                        bytes: seed.history_bytes,
                    });
                }
                HistoryRecoveryState::Missing => {
                    self.history_recovery.send(HistoryRecoveryEvent::Missing);
                }
                HistoryRecoveryState::Unreachable => {
                    self.history_recovery.send(HistoryRecoveryEvent::Unreachable {
                        message: seed
                            .history_error
                            .clone()
                            .unwrap_or_else(|| "Backup host unreachable.".into()),
                    });
                }
                HistoryRecoveryState::Restoring(stage) => {
                    self.history_recovery.send(HistoryRecoveryEvent::Found {
                        bytes: seed.history_bytes.or(Some(245_760)),
                    });
                    self.history_recovery.send(HistoryRecoveryEvent::Restore);
                    self.history_recovery.send(HistoryRecoveryEvent::Stage { stage });
                }
                HistoryRecoveryState::Legacy => {
                    self.history_recovery.send(HistoryRecoveryEvent::Found {
                        bytes: seed.history_bytes.or(Some(131_072)),
                    });
                    self.history_recovery.send(HistoryRecoveryEvent::Restore);
                    self.history_recovery.send(HistoryRecoveryEvent::LegacyNeeded {
                        message: seed.history_error.clone().unwrap_or_else(|| {
                            "This cloud backup was made with an older unlock password. Enter that password once below — we’ll re-seal it to your key.".into()
                        }),
                    });
                }
                HistoryRecoveryState::Failure => {
                    self.history_recovery.send(HistoryRecoveryEvent::Found {
                        bytes: seed.history_bytes,
                    });
                    self.history_recovery.send(HistoryRecoveryEvent::Restore);
                    self.history_recovery.send(HistoryRecoveryEvent::Fail {
                        message: seed
                            .history_error
                            .clone()
                            .unwrap_or_else(|| "History restore failed.".into()),
                    });
                }
                HistoryRecoveryState::Done => {
                    self.history_recovery.send(HistoryRecoveryEvent::Found {
                        bytes: seed.history_bytes.or(Some(245_760)),
                    });
                    self.history_recovery.send(HistoryRecoveryEvent::Restore);
                    self.history_recovery.send(HistoryRecoveryEvent::Succeed { balance_sats: 0 });
                }
            }
        }
        if let Some(phase) = seed.scan_phase {
            self.scan_phase = phase;
        }
        self.unlock_machine = MachineHost::default();
        if seed.unlock_awaiting_device {
            self.unlock_machine
                .send(handcash_machines::unlock::UnlockEvent::Device {
                    auto: false,
                    visible: true,
                });
        } else if seed.unlock_holding_blocked {
            self.unlock_machine
                .send(handcash_machines::unlock::UnlockEvent::Change {
                    password: "CorrectHorse123".into(),
                });
            self.unlock_machine
                .send(handcash_machines::unlock::UnlockEvent::Submit);
            self.unlock_machine
                .send(handcash_machines::unlock::UnlockEvent::Fail {
                    error: "Another device holds your wallets".into(),
                    cancelled: false,
                    blocked: true,
                });
        } else if seed.unlock_opening {
            self.unlock_machine
                .send(handcash_machines::unlock::UnlockEvent::Change {
                    password: "CorrectHorse123".into(),
                });
            self.unlock_machine
                .send(handcash_machines::unlock::UnlockEvent::Submit);
        }
        if seed.open_legacy_import {
            self.nav_section = NavSection::Settings;
            self.nav_child = Some(NavChild::Setting(SettingSubpage::Import));
        }
        self.legacy_import.pending_coin_sweep_confirm = seed.pending_coin_sweep_confirm;
    }

    fn attach_services(&mut self, services: Arc<AppServices>) {
        let has_vault = services.load_vault_record().is_some();
        let existing_session = services
            .current_session_summary()
            .or_else(|| services.try_auto_unlock().and_then(Result::ok));
        let snap = services.read_snapshot();
        let fx = services.current_fx_rates();
        let fiat_code = services.load_fiat_currency();
        let appearance = services.load_appearance();

        self.app_machine.send(handcash_machines::app::AppEvent::Bridge {
            online: snap.bridge_online,
        });
        if let Some(err) = services.vault_open_error() {
            self.app_machine
                .send(handcash_machines::app::AppEvent::Fail { error: err });
        } else {
            let orphaned_toolbox = !has_vault && services.has_orphaned_wallet_data();
            self.app_machine
                .send(handcash_machines::app::AppEvent::Bootstrapped {
                    has_vault,
                    version: env!("CARGO_PKG_VERSION").to_string(),
                    orphaned_toolbox,
                });
            if let Some(ref summary) = existing_session {
                self.app_machine
                    .send(handcash_machines::app::AppEvent::Unlocked {
                        profile: session_to_wallet_profile(summary),
                        balance_sats: snap.balance.displayed_sats,
                    });
            }
        }

        let orphaned_toolbox = !has_vault && services.has_orphaned_wallet_data();
        self.auth_form = AuthFormState::new(has_vault);
        self.auth_form.recovery_only = orphaned_toolbox;
        self.auth_form.fiat_code = fiat_code;
        let unlocked_now = existing_session.is_some();
        self.session = existing_session;
        self.snap = snap;
        self.fx = fx;
        self.fiat_code = fiat_code;
        self.appearance = appearance;
        self.services = Some(services);
        self.refresh_auth_device_state(true);
        self.ensure_patch_watcher();
        if unlocked_now {
            self.start_unlocked_background_services();
        } else if has_vault && self.auth_form.unlock_device_available {
            self.start_device_unlock(true);
        }
    }

    fn refresh_auth_device_state(&mut self, reset_default_protect_mode: bool) {
        let Some(ref svc) = self.services else {
            return;
        };
        let dev = svc.device_auth_status();
        let label = dev
            .biometry_label
            .clone()
            .unwrap_or_else(|| "Device unlock".to_string());
        self.auth_form.protect_none_allowed = svc.os_key_storage_available();
        self.auth_form.protect_device_available = dev.available;
        self.auth_form.protect_device_label = label.clone();
        self.auth_form.unlock_device_available = svc.can_unlock_with_device();
        self.auth_form.unlock_device_label = label;
        self.auth_form.unlock_has_password = svc.vault_has_password_factor();
        if reset_default_protect_mode {
            self.auth_form.protect_mode = if handcash_platform::IS_MOBILE && dev.available {
                OnboardProtectMode::Device
            } else if self.auth_form.protect_none_allowed {
                OnboardProtectMode::None
            } else if dev.available {
                OnboardProtectMode::Device
            } else {
                OnboardProtectMode::Password
            };
        }
    }

    fn start_device_unlock(&mut self, auto: bool) -> bool {
        let Some(svc) = self.services.clone() else {
            return false;
        };
        if !svc.can_unlock_with_device() {
            return false;
        }
        if *self.unlock_machine.state() == handcash_machines::unlock::UnlockState::AwaitingDevice {
            return false;
        }
        self.auth_form.error = None;
        self.unlock_machine
            .send(handcash_machines::unlock::UnlockEvent::Device {
                auto,
                visible: true,
            });
        let tx = self.swap_async_tx.clone();
        let wake = self.wake_handle.clone();
        let _ = std::thread::Builder::new()
            .name("hc-device-unlock".into())
            .spawn(move || {
                let res = svc.unlock_with_device("Unlock HandCash");
                let _ = tx.send(SwapAsyncEvent::DeviceUnlockDone(res));
                if let Some(w) = wake {
                    w.wake();
                }
            });
        true
    }

    fn start_unlocked_background_services(&self) {
        if let Some(ref svc) = self.services {
            svc.spawn_holding_service();
            if svc.has_persisted_local_state() {
                svc.spawn_poll_brc29_inbox();
            }
            svc.spawn_recompose_if_empty(false);
        }
    }

    fn finish_onboarding_session(&mut self) {
        let Some(ref svc) = self.services else {
            return;
        };
        if self.auth_form.backup_option == OnboardBackupMode::HandCash
            && !svc.has_saved_history_backup_prefs()
        {
            let mut prefs = svc.load_history_backup_prefs();
            prefs.base_url = crate::state::SUGGESTED_HISTORY_BACKUP_BASE_URL.to_string();
            prefs.service_identity_key =
                Some(crate::service_directory::HANDCASH_SERVICE_ROOT_KEY.to_string());
            svc.save_history_backup_prefs(&prefs);
        }
        let summary = self
            .auth_form
            .pending_summary
            .take()
            .or_else(|| svc.current_session_summary());
        self.auth_form.pending_wrap_password.clear();
        self.auth_form.pending_backup_phrase = None;
        self.auth_form.pending_backup_copied = false;
        self.auth_form.brc140_set = None;
        self.auth_form.saved_slices.clear();
        self.auth_form.protect_password.clear();
        self.auth_form.protect_confirm.clear();
        self.auth_form.history_legacy_password.clear();
        self.auth_form.password.clear();
        self.auth_form.mnemonic.clear();
        self.auth_form.brc140_preview = None;
        self.auth_form.migration_armed = false;
        self.auth_form.error = None;
        self.onboard_flow.send(OnboardFlowEvent::Reset);
        self.history_recovery = MachineHost::default();
        self.unlock_machine = MachineHost::default();
        if let Some(summary) = summary {
            let open_migration_import = svc.consume_cloud_migration_intent();
            self.snap = svc.read_snapshot();
            self.app_machine
                .send(handcash_machines::app::AppEvent::Created {
                    profile: session_to_wallet_profile(&summary),
                    balance_sats: self.snap.balance.displayed_sats,
                });
            self.session = Some(summary);
            if open_migration_import {
                self.nav_section = NavSection::Settings;
                self.nav_child = Some(NavChild::Setting(SettingSubpage::Import));
                self.legacy_import.kind = ImportSourceKind::HandCash;
            }
            self.start_unlocked_background_services();
        }
    }

    fn ensure_patch_watcher(&mut self) {
        if self.patch_wake_spawned {
            return;
        }
        let (Some(svc), Some(wake)) = (self.services.as_ref(), self.wake_handle.clone()) else {
            return;
        };
        self.patch_wake_spawned = true;
        // Snapshot refresh loop: reads run on the blocking pool, never on the UI thread.
        // Patch bursts are coalesced into one read, and a patch that lands during a read
        // triggers exactly one follow-up read. The 15s tick keeps the periodic refresh.
        // Results are adopted by `NativeEvent::Wake` via `drain_snapshot_reads`.
        let svc_refresh = Arc::clone(svc);
        let snap_tx = self.snap_async_tx.clone();
        let wake_for_snap = wake.clone();
        let stop_snap = Arc::clone(&self.watcher_stop);
        svc.engine.runtime_handle().spawn(async move {
            let mut rx = svc_refresh.subscribe_patches();
            let mut ticker = tokio::time::interval(std::time::Duration::from_secs(15));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            // Skip immediate first tick because the initial snapshot was already read on unlock.
            ticker.tick().await;
            loop {
                if stop_snap.load(std::sync::atomic::Ordering::Acquire) {
                    break;
                }
                tokio::select! {
                    res = rx.changed() => {
                        if res.is_err() {
                            break;
                        }
                    }
                    _ = ticker.tick() => {}
                }
                if stop_snap.load(std::sync::atomic::Ordering::Acquire) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                if stop_snap.load(std::sync::atomic::Ordering::Acquire) {
                    break;
                }
                let _ = rx.borrow_and_update();
                let svc_bg = Arc::clone(&svc_refresh);
                // A failed blocking read keeps the last UI snapshot; it never falls back to a UI-thread read.
                let Ok(next) = tokio::task::spawn_blocking(move || svc_bg.read_snapshot()).await else {
                    continue;
                };
                if stop_snap.load(std::sync::atomic::Ordering::Acquire) || snap_tx.send(next).is_err() {
                    break;
                }
                wake_for_snap.wake();
            }
        });
        // Periodic wake for idle / background auto-lock evaluation (HC-S45-02).
        let stop_lock = Arc::clone(&self.watcher_stop);
        svc.engine.runtime_handle().spawn(async move {
            let mut ticker = tokio::time::interval(std::time::Duration::from_secs(15));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            ticker.tick().await;
            loop {
                ticker.tick().await;
                if stop_lock.load(std::sync::atomic::Ordering::Acquire) {
                    break;
                }
                wake.wake();
            }
        });
    }

    /// Adopt wallet snapshots the background refresh loop has read since the last drain.
    /// Returns true when the adopted snapshot differs from the one on screen.
    fn drain_snapshot_reads(&mut self) -> bool {
        let mut changed = false;
        while let Ok(next) = self.snap_async_rx.try_recv() {
            if next != self.snap {
                self.snap = next;
                changed = true;
            }
        }
        if self.session.is_some() && crate::legacy_import::consume_pending_import_navigation() {
            self.nav_section = NavSection::Settings;
            self.nav_child = Some(NavChild::Setting(SettingSubpage::Import));
            if let Some(intent) = crate::legacy_import::take_pending_import_intent() {
                if let Some(kind) = intent.kind {
                    self.legacy_import.kind = kind;
                }
                if let Some(sid) = intent.source_id {
                    let _ = self.start_legacy_source_scan(sid);
                }
            }
            changed = true;
        }
        changed
    }

    fn start_legacy_source_scan(&mut self, id: String) -> bool {
        if self.legacy_import.busy {
            return false;
        }
        let (Some(svc), Some(ref prof)) = (self.services.clone(), &self.session) else {
            return false;
        };
        let scope = AccountScope::from_summary(prof);
        self.legacy_import.busy = true;
        self.legacy_import.status = Some("Scanning source on-chain...".to_string());
        let tx = self.swap_async_tx.clone();
        let wake = self.wake_handle.clone();
        let rt = svc.engine.runtime_handle().clone();
        rt.spawn_blocking(move || {
            let res = scan_source_on_chain(&svc, &scope, &id).map(|src| {
                format!(
                    "Scanned '{}': {} sats · {} items.",
                    src.label,
                    src.cash_sats(),
                    src.item_count()
                )
            });
            let _ = tx.send(SwapAsyncEvent::LegacyImportScanDone(res));
            if let Some(w) = wake {
                w.wake();
            }
        });
        true
    }

    /// Handle mobile lifecycle suspension (`NativeEvent::Suspended`): record suspend timestamp
    /// and mark the window hidden for auto-lock without resetting app state.
    pub fn on_mobile_suspended_at(&mut self, now_ms: u64) -> bool {
        self.suspended_at_ms = Some(now_ms);
        self.on_window_focus_at(false, now_ms)
    }

    /// Handle mobile lifecycle resume (`NativeEvent::Resumed`): if suspended longer than the
    /// BRC-249 suspension gap (>15 s), mark a holding-freshness gap so `spendGuard` performs
    /// `ensure_holding_fresh` before any spend.
    pub fn on_mobile_resumed_at(&mut self, now_ms: u64) -> bool {
        let gap_ms = self
            .suspended_at_ms
            .take()
            .map(|started| now_ms.saturating_sub(started))
            .unwrap_or(0);
        if gap_ms > handcash_engine::layers::SUSPENSION_GAP_MS {
            if let Some(ref svc) = self.services {
                svc.engine
                    .record_holding_gap(handcash_engine::layers::FreshnessGap::ServePause);
            }
        }
        self.on_window_focus_at(true, now_ms)
    }

    /// Lock the unlocked session immediately if the idle or hidden-window grace deadline has elapsed (HC-S45-02).
    pub fn check_auto_lock_at(&mut self, now_ms: u64) -> bool {
        let unlocked = self.session.is_some();
        let auto_unlock = self
            .services
            .as_ref()
            .is_some_and(|s| s.should_auto_unlock());
        if !self.auto_lock.should_lock(now_ms, unlocked, auto_unlock) {
            return false;
        }
        if let Some(ref svc) = self.services {
            svc.lock();
        }
        self.settings_sub.clear_reveal();
        self.settings_sub.device_auth_password_draft.clear();
        self.dev_keys.clear_ephemeral();
        self.session = None;
        self.nav_child = None;
        self.unlock_machine = MachineHost::default();
        self.auth_form = AuthFormState::new(true);
        self.refresh_auth_device_state(false);
        self.app_machine
            .send(handcash_machines::app::AppEvent::Lock);
        self.auto_lock.reset(now_ms);
        true
    }

    /// Update visibility/focus state for auto-lock grace tracking (HC-S45-02).
    pub fn on_window_focus_at(&mut self, focused: bool, now_ms: u64) -> bool {
        if focused {
            if self.check_auto_lock_at(now_ms) {
                return true;
            }
            self.auto_lock.set_visible(true, now_ms);
            false
        } else {
            self.auto_lock.set_visible(false, now_ms);
            false
        }
    }

    fn sync_from_startup_rx(&mut self) -> bool {
        let Some(phase) = self.startup_rx.as_ref().map(|rx| rx.borrow().clone()) else {
            return false;
        };
        match phase {
            StartupPhase::Loading { label, step, total } => {
                self.bootstrap.send(BootstrapEvent::Progress {
                    label: label.to_string(),
                    step,
                    total,
                })
            }
            StartupPhase::Failed(err) => self.bootstrap.send(BootstrapEvent::Failed(err)),
            StartupPhase::Ready(services) => {
                let changed = self.bootstrap.send(BootstrapEvent::Ready);
                if self.services.is_none() {
                    self.attach_services(services);
                    return true;
                }
                changed
            }
        }
    }

    fn start_scan_login(&mut self) -> bool {
        let Some(ref svc) = self.services else {
            return false;
        };
        if svc.has_existing_vault() {
            self.auth_form.error = Some(
                "A wallet already exists on this device. Wipe the existing wallet in Settings before signing in with another wallet."
                    .to_string(),
            );
            return true;
        }
        let lease = svc.brc100.acquire_device_peer_lease();
        let urls = lease.lan_urls();
        let (session_id, _payload, _qr) = svc.scan_login.start_session_with_lease(
            urls,
            "HandCash Desktop".to_string(),
            Some(lease),
        );
        spawn_scan_login_relay(Arc::clone(svc), session_id);
        if let Some(wake) = self.wake_handle.clone() {
            let mut rx = svc.scan_login.subscribe();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    while rx.changed().await.is_ok() {
                        wake.wake();
                        if matches!(*rx.borrow(), ScanLoginPhase::Idle | ScanLoginPhase::Installed { .. } | ScanLoginPhase::Ended { .. }) {
                            break;
                        }
                    }
                });
            } else {
                let _ = std::thread::Builder::new()
                    .name("scan-login-wake".into())
                    .spawn(move || {
                        if let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() {
                            rt.block_on(async move {
                                while rx.changed().await.is_ok() {
                                    wake.wake();
                                    if matches!(*rx.borrow(), ScanLoginPhase::Idle | ScanLoginPhase::Installed { .. } | ScanLoginPhase::Ended { .. }) {
                                        break;
                                    }
                                }
                            });
                        }
                    });
            }
        }
        self.auth_form.mode = AuthFormMode::Signin;
        self.auth_form.error = None;
        self.scan_phase = svc.scan_login.current_phase();
        true
    }

    fn cancel_scan_login(&mut self) -> bool {
        let has_vault = self
            .services
            .as_ref()
            .is_some_and(|s| s.load_vault_record().is_some());
        if let Some(ref svc) = self.services {
            svc.scan_login.end_session();
        }
        self.scan_phase = ScanLoginPhase::Idle;
        self.auth_form.mode = if has_vault {
            AuthFormMode::Unlock
        } else {
            AuthFormMode::Entry
        };
        self.auth_form.error = None;
        true
    }

    fn sync_scan_login_phase(&mut self) -> bool {
        let Some(svc) = self.services.clone() else {
            return false;
        };
        let next = svc.scan_login.current_phase();
        if let ScanLoginPhase::Installed { summary, .. } = next {
            self.snap = svc.read_snapshot();
            self.app_machine
                .send(handcash_machines::app::AppEvent::Unlocked {
                    profile: session_to_wallet_profile(&summary),
                    balance_sats: self.snap.balance.displayed_sats,
                });
            self.session = Some(summary);
            self.auth_form.error = None;
            svc.scan_login.end_session();
            self.scan_phase = ScanLoginPhase::Idle;
            self.start_unlocked_background_services();
            return true;
        }
        if next != self.scan_phase {
            self.scan_phase = next;
            return true;
        }
        false
    }

    fn drain_swap_async_events(&mut self) -> bool {
        let mut changed = false;
        while let Ok(ev) = self.swap_async_rx.try_recv() {
            changed = true;
            match ev {
                SwapAsyncEvent::QuoteLoaded {
                    quote_gen,
                    request,
                    ranked,
                    refusal_detail,
                    offer_draft,
                    maker_records,
                } => {
                    // Drop stale async quote completions after pair/amount edits (`HC-S39-01`).
                    let cur_pay = decimal_to_units(self.swap.from, self.swap.amount.trim()).unwrap_or(0);
                    if self.swap.quote_gen != quote_gen
                        || request != (self.swap.from, self.swap.to, cur_pay)
                    {
                        continue;
                    }
                    self.swap.quoting = false;
                    self.swap.picked = 0;
                    self.swap.ranked_routes = ranked;
                    self.swap.maker_records.extend(maker_records);
                    self.swap.no_route_draft = offer_draft;
                    if self.swap.ranked_routes.is_empty() {
                        self.swap.quoted_at_ms = None;
                        self.swap.quoted_request = None;
                        self.swap.status = refusal_detail
                            .or_else(|| Some("No route available for this pair and amount.".into()));
                    } else {
                        self.swap.quoted_at_ms = Some(crate::state::now_ms());
                        self.swap.quoted_request = Some(request);
                        self.swap.status = None;
                        // Schedule automatic TTL expiry matching `SwapEffect::ScheduleQuoteTtl` (`HC-S34-03`).
                        if let Some(ref svc) = self.services {
                            let tx = self.swap_async_tx.clone();
                            let wake = self.wake_handle.clone();
                            let ttl_ms = handcash_machines::swap::SWAP_QUOTE_TTL_MS;
                            svc.engine.runtime_handle().spawn(async move {
                                tokio::time::sleep(std::time::Duration::from_millis(ttl_ms)).await;
                                let _ = tx.send(SwapAsyncEvent::QuoteExpired { quote_gen });
                                if let Some(w) = wake {
                                    w.wake();
                                }
                            });
                        }
                    }
                }
                SwapAsyncEvent::QuoteExpired { quote_gen } => {
                    if self.swap.quote_gen == quote_gen && !self.swap.executing {
                        self.swap.clear_quote();
                        self.swap.status =
                            Some("Quote expired — fetch a fresh quote before confirming.".into());
                    }
                }
                SwapAsyncEvent::ExecuteDone { swap_id, via } => {
                    self.swap.executing = false;
                    self.swap.reviewing = false;
                    self.swap.ranked_routes.clear();
                    self.swap.status = Some(format!("Swap started via {via} ({swap_id})."));
                    self.toast = Some(ToastNotice {
                        title: "Swap started".into(),
                        body: Some(format!("Tracking via {via}.")),
                        tone: "success".into(),
                    });
                    self.nav_child = Some(NavChild::SwapDetail(swap_id));
                }
                SwapAsyncEvent::ExecuteFailed(msg) => {
                    self.swap.executing = false;
                    self.swap.status = Some(msg);
                }
                SwapAsyncEvent::OfferPublished(nonce) => {
                    self.swap.publishing_offer = false;
                    self.swap.no_route_draft = None;
                    self.swap.status = Some(format!("Offer published ({}…). Listed for 24h.", &nonce[..nonce.len().min(10)]));
                    self.toast = Some(ToastNotice {
                        title: "Offer published".into(),
                        body: Some("Listed for 24 hours.".into()),
                        tone: "success".into(),
                    });
                }
                SwapAsyncEvent::OfferPublishFailed(msg) => {
                    self.swap.publishing_offer = false;
                    self.swap.status = Some(msg);
                }
                SwapAsyncEvent::OffersLoaded { offers, filled, maker_records } => {
                    self.swap.offers_loading = false;
                    self.swap.offers_error = None;
                    self.swap.live_offers = offers;
                    self.swap.offers_filled = filled;
                    self.swap.maker_records.extend(maker_records);
                }
                SwapAsyncEvent::OffersLoadFailed(err) => {
                    self.swap.offers_loading = false;
                    self.swap.offers_error = Some(err);
                }
                SwapAsyncEvent::OfferTaken(swap_id) => {
                    self.swap.taking_offer = false;
                    self.swap.reviewing_offer_nonce = None;
                    self.swap.status = Some(format!("Direct HTLC swap started ({swap_id})."));
                    self.nav_child = Some(NavChild::SwapDetail(swap_id));
                }
                SwapAsyncEvent::OfferTakeFailed(err) => {
                    self.swap.taking_offer = false;
                    self.swap.status = Some(err);
                }
                SwapAsyncEvent::OfferCancelled(nonce) => {
                    self.swap.cancelling_offer = false;
                    self.swap.live_offers.retain(|o| o.offer.nonce != nonce);
                    self.swap.status = Some("Offer cancelled.".into());
                }
                SwapAsyncEvent::OfferCancelFailed(err) => {
                    self.swap.cancelling_offer = false;
                    self.swap.status = Some(err);
                }
                SwapAsyncEvent::SwapsRefreshed => {
                    self.swap.status = Some("Swap statuses refreshed.".into());
                }
                SwapAsyncEvent::CollectableSendDone {
                    txid,
                    count,
                    recipient,
                } => {
                    self.collectables.send_busy = false;
                    self.collectables.send_reviewing = false;
                    self.collectables.send_recipient.clear();
                    self.collectables.selected.clear();
                    let short_txid = if txid.len() > 16 {
                        format!("{}…{}", &txid[..8], &txid[txid.len() - 6..])
                    } else {
                        txid
                    };
                    self.collectables.send_status = Some(format!(
                        "Sent {count} item(s) to {recipient} ({short_txid})."
                    ));
                    if let Some(ref svc) = self.services {
                        self.snap = svc.read_snapshot();
                    }
                    self.toast = Some(ToastNotice {
                        title: if count == 1 {
                            "Collectable sent".into()
                        } else {
                            format!("{count} collectables sent")
                        },
                        body: Some(format!("To {recipient} · {short_txid}")),
                        tone: "success",
                    });
                    self.nav_child = None;
                }
                SwapAsyncEvent::CollectableSendFailed(err) => {
                    self.collectables.send_busy = false;
                    self.collectables.send_status = Some(err);
                }
                SwapAsyncEvent::BntActionDone {
                    title,
                    message,
                    clear_composer,
                } => {
                    self.collectables.bnt_busy = false;
                    self.collectables.bnt_status = Some(message.clone());
                    if clear_composer {
                        self.collectables.bnt_recipient.clear();
                        self.collectables.bnt_amount.clear();
                    }
                    if let Some(ref svc) = self.services {
                        self.snap = svc.read_snapshot();
                    }
                    self.toast = Some(ToastNotice {
                        title,
                        body: Some(message),
                        tone: "success",
                    });
                }
                SwapAsyncEvent::BntActionFailed(err) => {
                    self.collectables.bnt_busy = false;
                    self.collectables.bnt_status = Some(err);
                }
                SwapAsyncEvent::HealthRefreshed => {
                    if let Some(ref svc) = self.services {
                        self.snap = svc.read_snapshot();
                    }
                }
                SwapAsyncEvent::RecoverTxDone(summary) => {
                    self.settings_sub.recover_busy = false;
                    self.settings_sub.recover_status = Some(summary.clone());
                    if let Some(ref svc) = self.services {
                        self.snap = svc.read_snapshot();
                    }
                    self.toast = Some(ToastNotice {
                        title: "Transaction recovery".into(),
                        body: Some(summary),
                        tone: "success",
                    });
                }
                SwapAsyncEvent::RecoverTxFailed(err) => {
                    self.settings_sub.recover_busy = false;
                    self.settings_sub.recover_status = Some(err.clone());
                    self.toast = Some(ToastNotice {
                        title: "Recovery failed".into(),
                        body: Some(err),
                        tone: "error",
                    });
                }
                SwapAsyncEvent::HistoryUploadDone(msg) => {
                    self.settings_sub.history_upload_busy = false;
                    self.settings_sub.history_status = Some(msg.clone());
                    if let Some(ref svc) = self.services {
                        self.snap = svc.read_snapshot();
                    }
                    self.toast = Some(ToastNotice {
                        title: "Cloud backup uploaded".into(),
                        body: Some(msg),
                        tone: "success",
                    });
                }
                SwapAsyncEvent::HistoryUploadFailed(err) => {
                    self.settings_sub.history_upload_busy = false;
                    self.settings_sub.history_status = Some(err.clone());
                    self.toast = Some(ToastNotice {
                        title: "Cloud upload failed".into(),
                        body: Some(err),
                        tone: "error",
                    });
                }
                SwapAsyncEvent::HistoryLocalActionCancelled => {
                    self.settings_sub.history_local_busy = false;
                }
                SwapAsyncEvent::HistoryLocalActionDone { title, message } => {
                    self.settings_sub.history_local_busy = false;
                    self.settings_sub.history_status = Some(message.clone());
                    if let Some(ref svc) = self.services {
                        self.snap = svc.read_snapshot();
                    }
                    self.toast = Some(ToastNotice {
                        title: title.into(),
                        body: Some(message),
                        tone: "success",
                    });
                }
                SwapAsyncEvent::HistoryLocalActionFailed { title, error } => {
                    self.settings_sub.history_local_busy = false;
                    self.settings_sub.history_status = Some(error.clone());
                    self.toast = Some(ToastNotice {
                        title: title.into(),
                        body: Some(error),
                        tone: "error",
                    });
                }
                SwapAsyncEvent::ResendNoticeDone(summary) => {
                    self.settings_sub.resend_busy = false;
                    self.settings_sub.resend_status = Some(summary.clone());
                    self.toast = Some(ToastNotice {
                        title: "Payment notice".into(),
                        body: Some(summary),
                        tone: "info",
                    });
                }
                SwapAsyncEvent::ResendNoticeFailed(err) => {
                    self.settings_sub.resend_busy = false;
                    self.settings_sub.resend_status = Some(err.clone());
                    self.toast = Some(ToastNotice {
                        title: "Resend failed".into(),
                        body: Some(err),
                        tone: "error",
                    });
                }
                SwapAsyncEvent::HealDone(summary) => {
                    self.settings_sub.heal_busy = false;
                    self.settings_sub.heal_status = Some(summary.clone());
                    if let Some(ref svc) = self.services {
                        self.snap = svc.read_snapshot();
                    }
                    self.toast = Some(ToastNotice {
                        title: "Wallet UTXOs healed".into(),
                        body: Some(summary),
                        tone: "success",
                    });
                }
                SwapAsyncEvent::HealFailed(err) => {
                    self.settings_sub.heal_busy = false;
                    self.settings_sub.heal_status = Some(err.clone());
                    self.toast = Some(ToastNotice {
                        title: "Heal failed".into(),
                        body: Some(err),
                        tone: "error",
                    });
                }
                SwapAsyncEvent::DevKeyRefreshed => {
                    self.dev_keys.action_machine.send(AsyncActionEvent::Succeed);
                }
                SwapAsyncEvent::DevKeyCopiedClear(gen) => {
                    if self.dev_keys.copied_gen == gen {
                        self.dev_keys.copied_target = None;
                    }
                }
                SwapAsyncEvent::SendBsvDone { txid, dev_wallet_label } => {
                    self.send_draft.busy = false;
                    self.send_draft.machine.send(handcash_machines::send::SendEvent::Reset);
                    self.send_draft = SendDraft::default();
                    if let Some(ref svc) = self.services {
                        self.snap = svc.read_snapshot();
                    }
                    if matches!(self.nav_child, Some(NavChild::Send(_))) {
                        self.nav_child = None;
                    }
                    let short_txid = if txid.len() > 16 {
                        format!("{}…{}", &txid[..8], &txid[txid.len() - 6..])
                    } else {
                        txid
                    };
                    let title = match dev_wallet_label {
                        Some(label) => format!("Sent to {label}"),
                        None => "Sent BSV".into(),
                    };
                    self.toast = Some(ToastNotice {
                        title,
                        body: Some(format!("Transaction {short_txid}")),
                        tone: "success",
                    });
                }
                SwapAsyncEvent::SendBsvFailed(err) => {
                    self.send_draft.busy = false;
                    self.send_draft.status = Some(err.clone());
                    self.send_draft
                        .machine
                        .send(handcash_machines::send::SendEvent::Fail { error: err.clone() });
                    self.toast = Some(ToastNotice {
                        title: "Send failed".into(),
                        body: Some(err),
                        tone: "error",
                    });
                }
                SwapAsyncEvent::DevKeyRecovered { satoshis } => {
                    self.dev_keys.action_machine.send(AsyncActionEvent::Succeed);
                    if let Some(ref svc) = self.services {
                        self.snap = svc.read_snapshot();
                    }
                    let amount = match self.currency {
                        DisplayCurrency::Bsv => crate::state::format_bsv(satoshis),
                        DisplayCurrency::Usd => self
                            .fx
                            .format_sats(satoshis, self.fiat_code)
                            .unwrap_or_else(|| format!("{satoshis} sats")),
                    };
                    self.toast = Some(ToastNotice {
                        title: format!("Recovered {amount}"),
                        body: None,
                        tone: "success",
                    });
                }
                SwapAsyncEvent::DevKeyRemoved => {
                    self.dev_keys.action_machine.send(AsyncActionEvent::Succeed);
                    self.toast = Some(ToastNotice {
                        title: "Developer key removed".into(),
                        body: None,
                        tone: "success",
                    });
                }
                SwapAsyncEvent::DevKeyActionFailed(err) => {
                    self.dev_keys
                        .action_machine
                        .send(AsyncActionEvent::Fail { error: err.clone() });
                    self.toast = Some(ToastNotice {
                        title: "Developer key".into(),
                        body: Some(err),
                        tone: "error",
                    });
                }
                SwapAsyncEvent::BuyHandleDone { handle, txid, price_sats } => {
                    self.identity_handle.busy = false;
                    self.identity_handle.input.clear();
                    self.identity_handle.error = None;
                    self.identity_handle.status = Some(if price_sats == 0 || txid.is_empty() {
                        format!("Claimed free handle ${handle}")
                    } else {
                        format!("Issued ${handle} (tx {}…)", &txid[..txid.len().min(10)])
                    });
                    self.toast = Some(ToastNotice {
                        title: "Handle issued".into(),
                        body: Some(format!("${handle}")),
                        tone: "success",
                    });
                }
                SwapAsyncEvent::BuyHandleFailed(err) => {
                    self.identity_handle.busy = false;
                    self.identity_handle.status = None;
                    self.identity_handle.error = Some(err.clone());
                    self.toast = Some(ToastNotice {
                        title: "Buy handle".into(),
                        body: Some(err),
                        tone: "error",
                    });
                }
                SwapAsyncEvent::CpfpDone(res) => {
                    if let Some(ref svc) = self.services {
                        self.snap = svc.read_snapshot();
                    }
                    match res {
                        Ok(handcash_engine::CpfpResult::Broadcasted {
                            child_txid,
                            child_fee_sats,
                            package_sat_per_kb,
                            delivery,
                            ..
                        }) => {
                            let short = if child_txid.len() > 16 {
                                format!("{}…{}", &child_txid[..8], &child_txid[child_txid.len() - 6..])
                            } else {
                                child_txid
                            };
                            let detail = match delivery {
                                handcash_engine::SendDeliveryState::Accepted { provider, .. } => {
                                    format!("Child {short} accepted via {provider} ({child_fee_sats} sat fee, ~{package_sat_per_kb} sat/kB combined).")
                                }
                                handcash_engine::SendDeliveryState::QueuedForRetry { reason } => {
                                    format!("Child {short} queued ({child_fee_sats} sat fee, ~{package_sat_per_kb} sat/kB combined): {reason}")
                                }
                                handcash_engine::SendDeliveryState::Rejected { reason, .. } => {
                                    format!("Child {short} rejected: {reason}")
                                }
                                handcash_engine::SendDeliveryState::NotBroadcast => {
                                    format!("Child {short} created ({child_fee_sats} sat fee).")
                                }
                            };
                            self.toast = Some(ToastNotice {
                                title: "CPFP fee bump submitted".into(),
                                body: Some(detail),
                                tone: "success",
                            });
                        }
                        Ok(handcash_engine::CpfpResult::Unavailable { reason, .. }) => {
                            self.toast = Some(ToastNotice {
                                title: "CPFP unavailable".into(),
                                body: Some(reason),
                                tone: "error",
                            });
                        }
                        Err(err) => {
                            self.toast = Some(ToastNotice {
                                title: "CPFP failed".into(),
                                body: Some(err),
                                tone: "error",
                            });
                        }
                    }
                }
                SwapAsyncEvent::RebroadcastDone(res) => {
                    if let Some(ref svc) = self.services {
                        self.snap = svc.read_snapshot();
                    }
                    match res {
                        Ok(handcash_engine::RebroadcastResult::Accepted { provider, .. }) => {
                            self.toast = Some(ToastNotice {
                                title: "Broadcast accepted".into(),
                                body: Some(format!("Submitted via {provider}.")),
                                tone: "success",
                            });
                        }
                        Ok(handcash_engine::RebroadcastResult::Queued { last_error, .. }) => {
                            self.toast = Some(ToastNotice {
                                title: "Broadcast queued".into(),
                                body: last_error.or_else(|| Some("Will retry automatically.".into())),
                                tone: "info",
                            });
                        }
                        Ok(handcash_engine::RebroadcastResult::Rejected { reason, .. })
                        | Ok(handcash_engine::RebroadcastResult::Unavailable { reason, .. }) => {
                            self.toast = Some(ToastNotice {
                                title: "Broadcast rejected".into(),
                                body: Some(reason),
                                tone: "error",
                            });
                        }
                        Err(err) => {
                            self.toast = Some(ToastNotice {
                                title: "Retry failed".into(),
                                body: Some(err),
                                tone: "error",
                            });
                        }
                    }
                }
                SwapAsyncEvent::ResumeHandlePurchasesDone { issued, errors } => {
                    self.identity_handle.busy = false;
                    if !issued.is_empty() {
                        let joined = issued.iter().map(|h| format!("${h}")).collect::<Vec<_>>().join(", ");
                        self.identity_handle.status = Some(format!("Issued {joined}"));
                        self.identity_handle.error = None;
                        self.toast = Some(ToastNotice {
                            title: "Handle issued".into(),
                            body: Some(joined),
                            tone: "success",
                        });
                    } else if let Some(first_err) = errors.into_iter().next() {
                        self.identity_handle.status = None;
                        self.identity_handle.error = Some(first_err.clone());
                        self.toast = Some(ToastNotice {
                            title: "Resume handle purchase".into(),
                            body: Some(first_err),
                            tone: "error",
                        });
                    } else {
                        self.identity_handle.status = Some("No pending paid purchases to resume.".into());
                        self.identity_handle.error = None;
                    }
                }
                SwapAsyncEvent::HandleCardPreviewLoaded { gen, handle, glb, scene } => {
                    if gen == self.identity_handle.preview_gen {
                        self.identity_handle.preview_loading = false;
                        self.identity_handle.preview_handle = Some(handle);
                        self.identity_handle.preview_glb = Some(glb);
                        self.identity_handle.preview_scene = scene;
                        self.rerender_handle_card_preview();
                    }
                }
                SwapAsyncEvent::HandleCardPreviewFailed { gen } => {
                    if gen == self.identity_handle.preview_gen {
                        self.identity_handle.preview_loading = false;
                    }
                }
                SwapAsyncEvent::LegacyImportScanDone(res) => {
                    self.legacy_import.busy = false;
                    self.legacy_import.status = Some(match res {
                        Ok(msg) => msg,
                        Err(err) => err,
                    });
                }
                SwapAsyncEvent::DeviceUnlockDone(res) => match res {
                    Ok(summary) => {
                        crate::platform::release_unlock_window_dominance();
                        self.unlock_machine
                            .send(handcash_machines::unlock::UnlockEvent::Success);
                        self.unlock_machine = MachineHost::default();
                        self.auth_form.password.clear();
                        self.auth_form.error = None;
                        self.auth_form.offer_restore_on_lock = false;
                        if let Some(ref svc) = self.services {
                            self.snap = svc.read_snapshot();
                        }
                        self.app_machine
                            .send(handcash_machines::app::AppEvent::Unlocked {
                                profile: session_to_wallet_profile(&summary),
                                balance_sats: self.snap.balance.displayed_sats,
                            });
                        self.session = Some(summary);
                        self.start_unlocked_background_services();
                    }
                    Err(err) => {
                        let lower = err.to_ascii_lowercase();
                        let cancelled = lower == "cancelled" || lower.contains("cancel");
                        self.unlock_machine
                            .send(handcash_machines::unlock::UnlockEvent::Fail {
                                error: err.clone(),
                                cancelled,
                                blocked: false,
                            });
                        if cancelled {
                            self.auth_form.error = None;
                        } else {
                            self.auth_form.offer_restore_on_lock = true;
                            self.auth_form.error = Some(err);
                        }
                        self.refresh_auth_device_state(false);
                    }
                },
                SwapAsyncEvent::OnboardProtectDone(res) => {
                    self.auth_form.protect_busy = false;
                    match res {
                        Ok(()) => {
                            self.refresh_auth_device_state(false);
                            self.finish_onboarding_session();
                        }
                        Err(err) => {
                            self.auth_form.error = Some(err);
                        }
                    }
                }
                SwapAsyncEvent::SettingsDeviceAuthDone(res) => {
                    self.settings_sub.device_auth_busy = false;
                    self.settings_sub.device_auth_password_draft.clear();
                    self.refresh_auth_device_state(false);
                    match res {
                        Ok(msg) => {
                            self.settings_sub.device_auth_status = Some(msg.clone());
                            self.toast = Some(ToastNotice {
                                title: "Device unlock".into(),
                                body: Some(msg),
                                tone: "success",
                            });
                        }
                        Err(err) => {
                            self.settings_sub.device_auth_status = Some(err.clone());
                            self.toast = Some(ToastNotice {
                                title: "Device unlock".into(),
                                body: Some(err),
                                tone: "error",
                            });
                        }
                    }
                }
                SwapAsyncEvent::LegacyCoinSweepDone(res) => {
                    self.legacy_import.busy = false;
                    self.legacy_import.pending_coin_sweep_confirm = None;
                    match res {
                        Ok(txid) => {
                            if let Some(ref svc) = self.services {
                                self.snap = svc.read_snapshot();
                            }
                            let short_txid = if txid.len() > 16 {
                                format!("{}…{}", &txid[..8], &txid[txid.len() - 6..])
                            } else {
                                txid
                            };
                            let msg = format!("Swept legacy coins ({short_txid}).");
                            self.legacy_import.status = Some(msg.clone());
                            self.toast = Some(ToastNotice {
                                title: "Coins imported".into(),
                                body: Some(msg),
                                tone: "success",
                            });
                        }
                        Err(err) => {
                            self.legacy_import.status = Some(err.clone());
                            self.toast = Some(ToastNotice {
                                title: "Coin import failed".into(),
                                body: Some(err),
                                tone: "error",
                            });
                        }
                    }
                }
            }
        }
        changed
    }

    fn rerender_handle_card_preview(&mut self) {
        if self.identity_handle.preview_scene.is_none() {
            let parsed = self
                .identity_handle
                .preview_glb
                .as_deref()
                .and_then(|glb| crate::handle_card_3d::parse_glb_scene(glb).ok())
                .or_else(|| {
                    let fallback = crate::handle_card_3d::build_minimal_card_glb();
                    crate::handle_card_3d::parse_glb_scene(&fallback).ok()
                });
            self.identity_handle.preview_scene = parsed.map(Arc::new);
        }
        if let Some(scene) = self.identity_handle.preview_scene.as_deref() {
            let (w, h, rgba) = crate::handle_card_3d::render_parsed_glb_orbit(
                scene,
                320,
                200,
                self.identity_handle.preview_yaw_deg,
                self.identity_handle.preview_pitch_deg,
                self.identity_handle.preview_zoom,
                true,
            );
            if let Ok(pixels) = ImagePixels::rgba8(w, h, rgba) {
                self.identity_handle.preview_image = Some(ImageAttr::new(pixels));
            }
        }
    }

    fn spawn_handle_card_preview(&mut self, raw_handle: &str) {
        let normalized = handcash_engine::handle_market::normalize_handle_name(raw_handle);
        let target = if normalized.is_empty() {
            "yourname".to_string()
        } else {
            normalized
        };
        if self.identity_handle.preview_image.is_none() {
            self.rerender_handle_card_preview();
        }
        if self.identity_handle.preview_handle.as_deref() == Some(target.as_str())
            && self.identity_handle.preview_glb.is_some()
        {
            let cancel_gen = self.identity_handle.preview_gen.wrapping_add(1);
            self.identity_handle.preview_gen = cancel_gen;
            self.handle_preview_gen
                .store(cancel_gen, std::sync::atomic::Ordering::Release);
            self.identity_handle.preview_loading = false;
            return;
        }
        let Some(svc) = self.services.clone() else {
            return;
        };
        let ik = self
            .session
            .as_ref()
            .map(|s| s.identity_key.clone())
            .unwrap_or_default();
        self.identity_handle.preview_gen = self.identity_handle.preview_gen.wrapping_add(1);
        let gen = self.identity_handle.preview_gen;
        let gen_counter = Arc::clone(&self.handle_preview_gen);
        gen_counter.store(gen, std::sync::atomic::Ordering::Release);
        self.identity_handle.preview_loading = true;
        let tx = self.swap_async_tx.clone();
        let wake = self.wake_handle.clone();
        let base_url = crate::health::PUBLIC_BRC_CLOUD_ORIGIN.to_string();
        svc.engine.runtime_handle().spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            if gen_counter.load(std::sync::atomic::Ordering::Acquire) != gen {
                return;
            }
            let client = crate::native_services::shared_http_client()
                .cloned()
                .unwrap_or_else(|_| reqwest::Client::new());
            match crate::handle_card_3d::fetch_handle_card_glb(&client, &base_url, &target, &ik).await
            {
                Ok(glb) => {
                    if gen_counter.load(std::sync::atomic::Ordering::Acquire) != gen {
                        return;
                    }
                    let glb_for_parse = glb.clone();
                    let scene = tokio::task::spawn_blocking(move || {
                        crate::handle_card_3d::parse_glb_scene(&glb_for_parse).ok().map(Arc::new)
                    })
                    .await
                    .ok()
                    .flatten();
                    let _ = tx.send(SwapAsyncEvent::HandleCardPreviewLoaded {
                        gen,
                        handle: target,
                        glb,
                        scene,
                    });
                }
                Err(_) => {
                    let _ = tx.send(SwapAsyncEvent::HandleCardPreviewFailed { gen });
                }
            }
            if let Some(w) = wake {
                w.wake();
            }
        });
    }

    fn spawn_swap_quote(&mut self) {
        let Some(svc) = self.services.clone() else {
            return;
        };
        let from = self.swap.from;
        let to = self.swap.to;
        let Some(pay_units) = decimal_to_units(from, self.swap.amount.trim()).filter(|&u| u > 0) else {
            self.swap.status = Some("Enter a valid positive swap amount.".into());
            return;
        };
        self.swap.quote_gen = self.swap.quote_gen.wrapping_add(1);
        let quote_gen = self.swap.quote_gen;
        self.swap.quoted_at_ms = None;
        self.swap.quoted_request = None;
        self.swap.quoting = true;
        self.swap.reviewing = false;
        self.swap.ranked_routes.clear();
        self.swap.no_route_draft = None;
        self.swap.status = Some("Finding best price…".into());
        let tx = self.swap_async_tx.clone();
        let wake = self.wake_handle.clone();
        let fx = self.fx.clone();
        let held = if from == MarketCoin::Bsv {
            Some(self.snap.balance.spendable_sats as u128)
        } else {
            self.snap.held_coins.units(from).map(u128::from)
        };
        let self_ik = svc
            .current_session_summary()
            .map(|s| s.identity_key.to_ascii_lowercase());
        let own_takes = own_taken_of(&svc);
        let p2p_swaps_on = svc.lab_enabled(LabFeature::P2pAtomicSwaps);
        let svc_run = Arc::clone(&svc);
        svc.engine.runtime_handle().spawn(async move {
            let now = crate::state::now_ms();
            let (book_res, exo_res) = tokio::join!(
                browse_swap_offer_book(Some(to), Some(from), now),
                fetch_exolix_quote(from, to, pay_units, now)
            );
            let mut book = book_res.unwrap_or_default();
            for (nonce, taken) in own_takes {
                let entry = book.filled.entry(nonce).or_insert(0);
                if taken > *entry {
                    *entry = taken;
                }
            }
            let makers: Vec<String> = book.offers.iter().map(|o| o.offer.maker.clone()).collect();
            let (maker_records, _) =
                crate::maker_track_record::load_verified_maker_track_records(&svc_run, &makers)
                    .await;
            let (exo_quote, exo_refusal) = match exo_res {
                Ok(q) => (Some(q), None),
                Err(r) => (None, Some(r)),
            };
            let ranked = route_swap_with_records(
                from,
                to,
                pay_units,
                &book.offers,
                exo_quote.as_ref(),
                now,
                self_ik.as_deref(),
                &book.filled,
                &maker_records,
            );
            let refusal_detail = if ranked.is_empty() {
                match exo_refusal {
                    Some(ExolixRefusal::BelowMin { min }) => Some(format!(
                        "Minimum for instant swap is {} {}.",
                        units_to_decimal(from, min),
                        from.code()
                    )),
                    Some(ExolixRefusal::AboveMax { max }) => Some(format!(
                        "Maximum for instant swap is {} {}.",
                        units_to_decimal(from, max),
                        from.code()
                    )),
                    Some(ExolixRefusal::Unavailable { detail }) => Some(detail),
                    None => Some("No route available for this pair and amount.".into()),
                }
            } else {
                None
            };
            let offer_draft = if p2p_swaps_on && ranked.is_empty() {
                draft_offer_at_market(
                    from,
                    to,
                    pay_units,
                    held,
                    false,
                    fx.coin_price_usd(from),
                    fx.coin_price_usd(to),
                )
                .ok()
            } else {
                None
            };
            let _ = tx.send(SwapAsyncEvent::QuoteLoaded {
                quote_gen,
                request: (from, to, pay_units),
                ranked,
                refusal_detail,
                offer_draft,
                maker_records,
            });
            if let Some(w) = wake {
                w.wake();
            }
        });
    }

    fn spawn_confirm_swap(&mut self) {
        let Some(svc) = self.services.clone() else {
            return;
        };
        if self.swap.executing || !self.swap.reviewing {
            return;
        }
        let from = self.swap.from;
        let to = self.swap.to;
        let pay_units = decimal_to_units(from, self.swap.amount.trim()).unwrap_or(0);
        if pay_units == 0 || self.swap.quoted_request != Some((from, to, pay_units)) {
            self.swap.clear_quote();
            self.swap.status = Some("Quote invalidated by edit — fetch a fresh quote.".into());
            return;
        }
        let ttl_ms = handcash_machines::swap::SWAP_QUOTE_TTL_MS as i64;
        let is_fresh = self
            .swap
            .quoted_at_ms
            .is_some_and(|t| crate::state::now_ms().saturating_sub(t) < ttl_ms);
        if !is_fresh {
            self.swap.clear_quote();
            self.swap.status = Some("Quote expired — fetch a fresh quote before confirming.".into());
            return;
        }
        let Some(route) = self.swap.ranked_routes.get(self.swap.picked).cloned() else {
            self.swap.status = Some("No swap route selected.".into());
            return;
        };
        self.swap.executing = true;
        self.swap.status = Some("Executing swap…".into());
        let tx = self.swap_async_tx.clone();
        let wake = self.wake_handle.clone();
        let svc_run = Arc::clone(&svc);
        svc.engine.runtime_handle().spawn(async move {
            let ev = match route {
                RankedSwapRoute::Exolix { pay, receive, .. } => {
                    match execute_exolix_swap(&svc_run, from, to, pay, receive).await {
                        Ok(rec) => {
                            let prefix = if rec.via == "changenow" {
                                "changenow"
                            } else {
                                "exolix"
                            };
                            SwapAsyncEvent::ExecuteDone {
                                swap_id: format!("{prefix}:{}", rec.id),
                                via: crate::swap_service::custodial_provider_label(&rec.via).into(),
                            }
                        }
                        Err(e) => SwapAsyncEvent::ExecuteFailed(e),
                    }
                }
                RankedSwapRoute::Direct { offer, lock, .. } => {
                    match take_swap_offer(&svc_run, offer, lock, None).await {
                        Ok(rec) => SwapAsyncEvent::ExecuteDone {
                            swap_id: format!("direct:{}", rec.terms.swap_id),
                            via: "Wallet to wallet HTLC".into(),
                        },
                        Err(e) => SwapAsyncEvent::ExecuteFailed(e),
                    }
                }
            };
            let _ = tx.send(ev);
            if let Some(w) = wake {
                w.wake();
            }
        });
    }

    fn spawn_publish_swap_offer(&mut self) {
        let Some(svc) = self.services.clone() else {
            return;
        };
        if !svc.lab_enabled(LabFeature::P2pAtomicSwaps) {
            return;
        }
        let Some(draft) = self.swap.no_route_draft.clone() else {
            return;
        };
        self.swap.publishing_offer = true;
        self.swap.status = Some("Publishing standing offer…".into());
        let tx = self.swap_async_tx.clone();
        let wake = self.wake_handle.clone();
        let svc_run = Arc::clone(&svc);
        svc.engine.runtime_handle().spawn(async move {
            let ev = match publish_own_swap_offer(&svc_run, &draft).await {
                Ok(signed) => SwapAsyncEvent::OfferPublished(signed.offer.nonce),
                Err(e) => SwapAsyncEvent::OfferPublishFailed(e),
            };
            let _ = tx.send(ev);
            if let Some(w) = wake {
                w.wake();
            }
        });
    }

    fn spawn_load_swap_offers(&mut self) {
        let Some(svc) = self.services.clone() else {
            return;
        };
        if !svc.lab_enabled(LabFeature::P2pAtomicSwaps) {
            return;
        }
        self.swap.offers_loading = true;
        self.swap.offers_error = None;
        let tx = self.swap_async_tx.clone();
        let wake = self.wake_handle.clone();
        let own_takes = own_taken_of(&svc);
        let svc_run = Arc::clone(&svc);
        svc.engine.runtime_handle().spawn(async move {
            let now = crate::state::now_ms();
            let ev = match browse_swap_offer_book(None, None, now).await {
                Ok(mut page) => {
                    for (nonce, taken) in own_takes {
                        let entry = page.filled.entry(nonce).or_insert(0);
                        if taken > *entry {
                            *entry = taken;
                        }
                    }
                    let makers: Vec<String> = page.offers.iter().map(|o| o.offer.maker.clone()).collect();
                    let (maker_records, _) =
                        crate::maker_track_record::load_verified_maker_track_records(&svc_run, &makers)
                            .await;
                    SwapAsyncEvent::OffersLoaded {
                        offers: page.offers,
                        filled: page.filled,
                        maker_records,
                    }
                }
                Err(e) => SwapAsyncEvent::OffersLoadFailed(e),
            };
            let _ = tx.send(ev);
            if let Some(w) = wake {
                w.wake();
            }
        });
    }

    fn spawn_take_peer_offer(&mut self, nonce: String) {
        let Some(svc) = self.services.clone() else {
            return;
        };
        let Some(offer) = self
            .swap
            .live_offers
            .iter()
            .find(|o| o.offer.nonce == nonce)
            .cloned()
        else {
            self.swap.status = Some("Offer no longer available.".into());
            return;
        };
        let filled = self.swap.offers_filled.get(&nonce).copied().unwrap_or(0);
        let max_g = offer.offer.max_get.parse::<u128>().unwrap_or(0);
        let remaining = max_g.saturating_sub(filled);
        let from_c = parse_swap_asset(&offer.offer.get).unwrap_or(MarketCoin::Bsv);
        let pay = if crate::swap_service::fills_in_parts(&offer.offer) {
            match decimal_to_units(from_c, self.swap.take_offer_amount.trim()) {
                Some(u) if u > 0 => u,
                _ => {
                    self.swap.status = Some("Enter a valid amount within the offer range.".into());
                    return;
                }
            }
        } else {
            remaining
        };
        if fill_offer(&offer.offer, pay, filled).is_none() {
            self.swap.status = Some("Amount is outside this offer's remaining range.".into());
            return;
        }
        self.swap.taking_offer = true;
        self.swap.status = Some("Taking direct offer…".into());
        let tx = self.swap_async_tx.clone();
        let wake = self.wake_handle.clone();
        let svc_run = Arc::clone(&svc);
        svc.engine.runtime_handle().spawn(async move {
            let ev = match take_swap_offer(&svc_run, offer, pay, None).await {
                Ok(rec) => SwapAsyncEvent::OfferTaken(format!("direct:{}", rec.terms.swap_id)),
                Err(e) => SwapAsyncEvent::OfferTakeFailed(e),
            };
            let _ = tx.send(ev);
            if let Some(w) = wake {
                w.wake();
            }
        });
    }

    fn spawn_cancel_own_offer(&mut self, nonce: String) {
        let Some(svc) = self.services.clone() else {
            return;
        };
        self.swap.cancelling_offer = true;
        self.swap.status = Some("Cancelling offer…".into());
        let tx = self.swap_async_tx.clone();
        let wake = self.wake_handle.clone();
        let svc_run = Arc::clone(&svc);
        svc.engine.runtime_handle().spawn(async move {
            let ev = match cancel_own_swap_offer(&svc_run, &nonce).await {
                Ok(()) => SwapAsyncEvent::OfferCancelled(nonce),
                Err(e) => SwapAsyncEvent::OfferCancelFailed(e),
            };
            let _ = tx.send(ev);
            if let Some(w) = wake {
                w.wake();
            }
        });
    }

    fn spawn_refresh_swap_status(&mut self) {
        let Some(svc) = self.services.clone() else {
            return;
        };
        let tx = self.swap_async_tx.clone();
        let wake = self.wake_handle.clone();
        let svc_run = Arc::clone(&svc);
        svc.engine.runtime_handle().spawn(async move {
            if svc_run.lab_enabled(LabFeature::P2pAtomicSwaps) {
                serve_swap_settle(&svc_run, true).await;
            } else {
                let _ = crate::swap_service::refresh_exolix_swap_records(&svc_run).await;
            }
            let _ = tx.send(SwapAsyncEvent::SwapsRefreshed);
            if let Some(w) = wake {
                w.wake();
            }
        });
    }

    fn apply_action(&mut self, action: TreeAction) -> bool {
        if !matches!(action, TreeAction::ToggleSfx) {
            crate::sound::click();
        }
        match action {
            TreeAction::RetryBootstrap => self.bootstrap.send(BootstrapEvent::Retry),
            TreeAction::StartScanLogin => self.start_scan_login(),
            TreeAction::CancelScanLogin => self.cancel_scan_login(),
            TreeAction::StartBrc100Migration => {
                if let Some(ref svc) = self.services {
                    if self.auth_form.recovery_only {
                        svc.cancel_cloud_migration_intent();
                        self.auth_form.migration_armed = false;
                        self.auth_form.mode = AuthFormMode::Shares;
                        self.auth_form.error = None;
                        return true;
                    }
                    if !svc.arm_cloud_migration_intent() {
                        self.auth_form.error = Some(
                            "The migration checkpoint could not be saved. Check device storage and try again."
                                .into(),
                        );
                        return true;
                    }
                }
                self.auth_form.migration_armed = true;
                self.auth_form.mode = AuthFormMode::Create;
                self.auth_form.error = None;
                true
            }
            TreeAction::SetRestoreRole(role) => {
                if self.auth_form.restore_role != role {
                    self.auth_form.restore_role = role;
                    true
                } else {
                    false
                }
            }
            TreeAction::SetAuthMode(mode) => {
                if mode == AuthFormMode::Signin {
                    return self.start_scan_login();
                }
                if self.auth_form.mode == AuthFormMode::Signin {
                    if let Some(ref svc) = self.services {
                        svc.scan_login.end_session();
                    }
                    self.scan_phase = ScanLoginPhase::Idle;
                }
                if mode != AuthFormMode::Create {
                    self.auth_form.migration_armed = false;
                    if let Some(ref svc) = self.services {
                        svc.cancel_cloud_migration_intent();
                    }
                }
                let unlock_was_active =
                    *self.unlock_machine.state() != handcash_machines::unlock::UnlockState::Idle;
                self.unlock_machine = MachineHost::default();
                self.auth_form.brc140_preview = None;
                if self.auth_form.mode != mode || self.auth_form.error.is_some() || unlock_was_active {
                    self.auth_form.mode = mode;
                    self.auth_form.error = None;
                    true
                } else {
                    false
                }
            }
            TreeAction::StartDeviceUnlock => self.start_device_unlock(false),
            TreeAction::CancelDeviceUnlock => {
                self.unlock_machine
                    .send(handcash_machines::unlock::UnlockEvent::Fail {
                        error: String::new(),
                        cancelled: true,
                        blocked: false,
                    });
                self.auth_form.error = None;
                self.refresh_auth_device_state(false);
                true
            }
            TreeAction::EnableDeviceUnlock => {
                if self.settings_sub.device_auth_busy {
                    return false;
                }
                let Some(svc) = self.services.clone() else {
                    return false;
                };
                let no_lock = svc.is_no_device_lock();
                let pw = self.settings_sub.device_auth_password_draft.clone();
                if !no_lock && pw.is_empty() {
                    self.settings_sub.device_auth_status =
                        Some("Enter your current wallet password first.".into());
                    return true;
                }
                self.settings_sub.device_auth_busy = true;
                self.settings_sub.device_auth_status = Some("Confirm on device…".into());
                let tx = self.swap_async_tx.clone();
                let wake = self.wake_handle.clone();
                let _ = std::thread::Builder::new()
                    .name("hc-settings-device-auth".into())
                    .spawn(move || {
                        let res = if no_lock {
                            svc.enable_device_unlock_from_open("Enable device unlock")
                                .map(|()| "Device unlock enabled.".to_string())
                        } else {
                            svc.enable_device_unlock(&pw, "Enable device unlock")
                                .map(|()| "Device unlock enabled.".to_string())
                        };
                        let _ = tx.send(SwapAsyncEvent::SettingsDeviceAuthDone(res));
                        if let Some(w) = wake {
                            w.wake();
                        }
                    });
                true
            }
            TreeAction::DisableDeviceUnlock => {
                if self.settings_sub.device_auth_busy {
                    return false;
                }
                let Some(ref svc) = self.services else {
                    return false;
                };
                match svc.disable_device_unlock() {
                    Ok(()) => {
                        self.settings_sub.device_auth_status =
                            Some("Device unlock disabled.".into());
                        self.toast = Some(ToastNotice {
                            title: "Device unlock".into(),
                            body: Some("Device unlock disabled.".into()),
                            tone: "success",
                        });
                        self.refresh_auth_device_state(false);
                    }
                    Err(err) => {
                        self.settings_sub.device_auth_status = Some(err.clone());
                        self.toast = Some(ToastNotice {
                            title: "Device unlock".into(),
                            body: Some(err),
                            tone: "error",
                        });
                    }
                }
                true
            }
            TreeAction::UnlockRetryHolding => {
                self.unlock_machine
                    .send(handcash_machines::unlock::UnlockEvent::Retry);
                self.auth_form.error = None;
                true
            }
            TreeAction::UnlockUseNewWalletHere => {
                self.unlock_machine
                    .send(handcash_machines::unlock::UnlockEvent::UseNewWallet);
                self.auth_form.error = None;
                true
            }
            TreeAction::SubmitUnlock => {
                let Some(ref svc) = self.services else {
                    return false;
                };
                let unlock_res = if self.auth_form.password.is_empty() && svc.is_no_device_lock() {
                    svc.try_auto_unlock().unwrap_or_else(|| {
                        Err("This wallet has no unlock factor on this device. Restore from a backup.".into())
                    })
                } else if self.auth_form.password.is_empty() && !svc.has_memorable_password() {
                    Err("This wallet has no unlock factor on this device. Restore from a backup.".into())
                } else {
                    svc.unlock_with_password(&self.auth_form.password)
                };
                match unlock_res {
                    Ok(summary) => {
                        crate::platform::release_unlock_window_dominance();
                        self.unlock_machine = MachineHost::default();
                        self.auth_form.password.clear();
                        self.auth_form.error = None;
                        self.auth_form.offer_restore_on_lock = false;
                        self.snap = svc.read_snapshot();
                        self.app_machine
                            .send(handcash_machines::app::AppEvent::Unlocked {
                                profile: session_to_wallet_profile(&summary),
                                balance_sats: self.snap.balance.displayed_sats,
                            });
                        self.session = Some(summary);
                        self.start_unlocked_background_services();
                        true
                    }
                    Err(err) => {
                        self.auth_form.offer_restore_on_lock = true;
                        self.auth_form.error = Some(err);
                        true
                    }
                }
            }
            TreeAction::SubmitCreate => {
                let Some(ref svc) = self.services else {
                    return false;
                };
                if self.auth_form.recovery_only {
                    self.auth_form.error = Some(
                        "Wallet creation is blocked while recovery data is present. Restore from your backup."
                            .into(),
                    );
                    return true;
                }
                let handle = self.auth_form.handle.trim().to_string();
                match svc.create_vault_onboard(&handle, "main") {
                    Ok((summary, phrase, wrap_pw)) => {
                        self.auth_form.password.clear();
                        self.auth_form.error = None;
                        self.snap = svc.read_snapshot();
                        let has_mnemonic = phrase
                            .as_deref()
                            .is_some_and(|s| !s.trim().is_empty());
                        self.auth_form.pending_summary = Some(summary);
                        self.auth_form.pending_wrap_password = wrap_pw;
                        self.auth_form.pending_backup_phrase = phrase.filter(|s| !s.trim().is_empty());
                        self.auth_form.pending_backup_copied = false;
                        match svc.load_or_issue_brc140_set() {
                            Ok(set) => {
                                self.auth_form.backup_kind = KeysBackupKind::Split;
                                self.auth_form.brc140_set = Some(set);
                            }
                            Err(_) => {
                                self.auth_form.backup_kind = KeysBackupKind::Phrase;
                                self.auth_form.brc140_set = None;
                            }
                        }
                        self.auth_form.saved_slices.clear();
                        self.auth_form.expanded_slice = Some(0);
                        self.auth_form.backup_option = OnboardBackupMode::HandCash;
                        self.auth_form.accept_coins = AcceptedCoins::Bitcoin;
                        self.auth_form.fiat_code = self.fiat_code;
                        self.refresh_auth_device_state(true);
                        self.onboard_flow
                            .send(OnboardFlowEvent::StartCreate { has_mnemonic });
                        true
                    }
                    Err(err) => {
                        self.auth_form.error = Some(err);
                        true
                    }
                }
            }
            TreeAction::SetOnboardBackupKind(kind) => {
                self.auth_form.error = None;
                if kind == KeysBackupKind::Split && self.auth_form.brc140_set.is_none() {
                    let res = if let Some(ref svc) = self.services {
                        svc.load_or_issue_brc140_set()
                    } else {
                        Err("Wallet service unavailable".into())
                    };
                    match res {
                        Ok(set) => {
                            self.auth_form.brc140_set = Some(set);
                            self.auth_form.saved_slices.clear();
                            self.auth_form.expanded_slice = Some(0);
                        }
                        Err(err) => {
                            self.auth_form.error = Some(err);
                            return true;
                        }
                    }
                }
                self.auth_form.backup_kind = kind;
                true
            }
            TreeAction::ToggleOnboardSliceExpand(idx) => {
                self.auth_form.expanded_slice = if self.auth_form.expanded_slice == Some(idx) {
                    None
                } else {
                    Some(idx)
                };
                true
            }
            TreeAction::CopyOnboardSlice(idx) => {
                if let Some(share) = self
                    .auth_form
                    .brc140_set
                    .as_ref()
                    .and_then(|s| s.shares.get(idx))
                {
                    match crate::state::copy_secret_to_clipboard(share) {
                        Ok(()) => self.auth_form.error = None,
                        Err(err) => self.auth_form.error = Some(err),
                    }
                }
                true
            }
            TreeAction::ConfirmOnboardSlice(idx) => {
                self.auth_form.saved_slices.insert(idx);
                self.auth_form.error = None;
                true
            }
            TreeAction::RotateOnboardSlices => {
                if let Some(ref svc) = self.services {
                    match svc.rotate_brc140_set() {
                        Ok(next_set) => {
                            self.auth_form.brc140_set = Some(next_set);
                            self.auth_form.saved_slices.clear();
                            self.auth_form.expanded_slice = Some(0);
                            self.auth_form.error = None;
                        }
                        Err(err) => self.auth_form.error = Some(err),
                    }
                }
                true
            }
            TreeAction::CopyOnboardPhrase => {
                if let Some(ref phrase) = self.auth_form.pending_backup_phrase {
                    match crate::state::copy_secret_to_clipboard(phrase) {
                        Ok(()) => {
                            self.auth_form.pending_backup_copied = true;
                            self.auth_form.error = None;
                        }
                        Err(err) => {
                            self.auth_form.error = Some(err);
                        }
                    }
                }
                true
            }
            TreeAction::ConfirmOnboardBackup => {
                if !self.auth_form.can_confirm_keys_backup() {
                    self.auth_form.error = Some(match self.auth_form.backup_kind {
                        KeysBackupKind::Split => {
                            "Confirm at least 2 key slices first, or choose 'Set up keys later'."
                                .into()
                        }
                        KeysBackupKind::Phrase => {
                            "Copy or save your recovery phrase first, or choose 'Set up keys later'."
                                .into()
                        }
                    });
                    return true;
                }
                if let Some(ref svc) = self.services {
                    let kind_str = match self.auth_form.backup_kind {
                        KeysBackupKind::Phrase => "phrase",
                        KeysBackupKind::Split => "split",
                    };
                    let _ = svc.mark_keys_backup_confirmed(kind_str);
                }
                self.auth_form.error = None;
                self.onboard_flow.send(OnboardFlowEvent::Next);
                if *self.onboard_flow.state() == OnboardFlowState::Complete {
                    self.finish_onboarding_session();
                }
                true
            }
            TreeAction::DeferOnboardBackup => {
                if let Some(ref svc) = self.services {
                    svc.mark_keys_backup_deferred();
                }
                self.auth_form.error = None;
                self.onboard_flow.send(OnboardFlowEvent::Next);
                if *self.onboard_flow.state() == OnboardFlowState::Complete {
                    self.finish_onboarding_session();
                }
                true
            }
            TreeAction::SetOnboardBackupMode(opt) => {
                self.auth_form.backup_option = opt;
                self.auth_form.error = None;
                true
            }
            TreeAction::SetOnboardAcceptedCoins(choice) => {
                self.auth_form.accept_coins = choice;
                if let Some(ref svc) = self.services {
                    svc.save_accepted_coins(choice);
                }
                self.auth_form.error = None;
                true
            }
            TreeAction::SetOnboardFiat(code) => {
                self.auth_form.fiat_code = code;
                self.fiat_code = code;
                if let Some(ref svc) = self.services {
                    svc.save_fiat_currency(code);
                }
                self.auth_form.error = None;
                true
            }
            TreeAction::SetOnboardProtectMode(mode) => {
                self.auth_form.protect_mode = mode;
                self.auth_form.error = None;
                true
            }
            TreeAction::SubmitOnboardProtect => {
                if self.auth_form.protect_busy {
                    return false;
                }
                let mode = self.auth_form.protect_mode;
                if mode == OnboardProtectMode::None && !self.auth_form.protect_none_allowed {
                    self.auth_form.error = Some(
                        "Needs OS credential storage on this device, or anyone who can read its files could open this wallet."
                            .into(),
                    );
                    return true;
                }
                if mode.needs_device() && !self.auth_form.protect_device_available {
                    self.auth_form.error = Some(format!(
                        "{} is not available on this device.",
                        self.auth_form.protect_device_label
                    ));
                    return true;
                }
                if mode.needs_password()
                    && self.auth_form.protect_password != self.auth_form.protect_confirm
                {
                    self.auth_form.error = Some("Passwords do not match".into());
                    return true;
                }
                if let Some(svc) = self.services.clone() {
                    if !self.auth_form.pending_wrap_password.is_empty() {
                        let wrap_pw = self.auth_form.pending_wrap_password.clone();
                        let user_pw = if mode.needs_password() {
                            Some(self.auth_form.protect_password.clone())
                        } else {
                            None
                        };
                        if mode.needs_device() {
                            if let Some(ref pw) = user_pw {
                                if let Some(err) =
                                    handcash_primitives::vault::password_policy_error(pw)
                                {
                                    self.auth_form.error = Some(err);
                                    return true;
                                }
                            }
                            self.auth_form.protect_busy = true;
                            self.auth_form.error = None;
                            let tx = self.swap_async_tx.clone();
                            let wake = self.wake_handle.clone();
                            let _ = std::thread::Builder::new()
                                .name("hc-onboard-device-auth".into())
                                .spawn(move || {
                                    let res = svc.apply_onboard_lock(
                                        &wrap_pw,
                                        mode.as_str(),
                                        user_pw.as_deref(),
                                    );
                                    let _ = tx.send(SwapAsyncEvent::OnboardProtectDone(res));
                                    if let Some(w) = wake {
                                        w.wake();
                                    }
                                });
                            return true;
                        }
                        if let Err(err) =
                            svc.apply_onboard_lock(&wrap_pw, mode.as_str(), user_pw.as_deref())
                        {
                            self.auth_form.error = Some(err);
                            return true;
                        }
                    }
                }
                self.finish_onboarding_session();
                true
            }
            TreeAction::StartHistoryRestore => {
                let Some(ref svc) = self.services else {
                    return false;
                };
                let local_snaps = svc.list_local_brc39_archive();
                if let Some(meta) = local_snaps.first() {
                    self.history_recovery.send(HistoryRecoveryEvent::Restore);
                    self.history_recovery.send(HistoryRecoveryEvent::Stage {
                        stage: HistoryRestoreStage::Merge,
                    });
                    let legacy_pw = (!self.auth_form.history_legacy_password.trim().is_empty())
                        .then_some(self.auth_form.history_legacy_password.as_str());
                    match svc.restore_local_brc39_snapshot(&meta.id, legacy_pw) {
                        Ok(_) => {
                            self.snap = svc.read_snapshot();
                            self.history_recovery.send(HistoryRecoveryEvent::Succeed {
                                balance_sats: self.snap.balance.displayed_sats,
                            });
                            self.auth_form.error = None;
                            self.onboard_flow.send(OnboardFlowEvent::Next);
                        }
                        Err(err) => {
                            self.history_recovery
                                .send(HistoryRecoveryEvent::Fail { message: err });
                        }
                    }
                } else {
                    self.history_recovery.send(HistoryRecoveryEvent::Missing);
                    self.onboard_flow.send(OnboardFlowEvent::Next);
                }
                true
            }
            TreeAction::SkipHistoryRestore => {
                self.auth_form.error = None;
                self.onboard_flow.send(OnboardFlowEvent::Next);
                true
            }
            TreeAction::OnboardNext => {
                if let Some(ref svc) = self.services {
                    match *self.onboard_flow.state() {
                        OnboardFlowState::Step(OnboardStep::BackupOptions) => {
                            let mut prefs = svc.load_history_backup_prefs();
                            match self.auth_form.backup_option {
                                OnboardBackupMode::HandCash => {
                                    prefs.base_url =
                                        crate::state::SUGGESTED_HISTORY_BACKUP_BASE_URL.to_string();
                                    prefs.service_identity_key =
                                        Some(crate::service_directory::HANDCASH_SERVICE_ROOT_KEY.to_string());
                                }
                                OnboardBackupMode::LocalOnly => {
                                    prefs.base_url.clear();
                                    prefs.service_identity_key = None;
                                }
                            }
                            svc.save_history_backup_prefs(&prefs);
                        }
                        OnboardFlowState::Step(OnboardStep::Accept) => {
                            svc.save_accepted_coins(self.auth_form.accept_coins);
                        }
                        OnboardFlowState::Step(OnboardStep::Fiat) => {
                            svc.save_fiat_currency(self.auth_form.fiat_code);
                            self.fiat_code = self.auth_form.fiat_code;
                        }
                        _ => {}
                    }
                }
                self.auth_form.error = None;
                self.onboard_flow.send(OnboardFlowEvent::Next);
                if *self.onboard_flow.state() == OnboardFlowState::Complete {
                    self.finish_onboarding_session();
                }
                true
            }
            TreeAction::OnboardBack => {
                self.auth_form.error = None;
                self.onboard_flow.send(OnboardFlowEvent::Back)
            }
            TreeAction::SubmitRestore => {
                let Some(ref svc) = self.services else {
                    return false;
                };
                if svc.has_existing_vault() {
                    self.auth_form.error = Some(
                        "A wallet already exists on this device. Wipe the existing wallet in Settings before restoring another wallet."
                            .to_string(),
                    );
                    return true;
                }
                let handle = self.auth_form.handle.trim().to_string();
                let restore_res: Result<(SessionSummary, String), String> = match self.auth_form.mode {
                    AuthFormMode::Key => svc.restore_vault_root_key_onboard(
                        &handle,
                        &self.auth_form.mnemonic,
                        "main",
                    ),
                    AuthFormMode::Shares => {
                        if let Some((ref expected_ik, _, _, _)) = self.auth_form.brc140_preview {
                            let expected_ik = expected_ik.clone();
                            svc.restore_vault_brc140_shares_onboard_confirmed(
                                &handle,
                                &self.auth_form.mnemonic,
                                "main",
                                &expected_ik,
                            )
                        } else {
                            match AppServices::preview_brc140_shares_recovery(
                                &self.auth_form.mnemonic,
                            ) {
                                Ok(rec) => {
                                    self.auth_form.brc140_preview = Some((
                                        rec.identity_key.clone(),
                                        rec.address.clone(),
                                        rec.integrity.clone(),
                                        rec.shares_used.len(),
                                    ));
                                    self.auth_form.error = None;
                                    return true;
                                }
                                Err(err) => Err(err),
                            }
                        }
                    }
                    _ => svc.restore_vault_onboard(
                        &handle,
                        &self.auth_form.mnemonic,
                        "",
                        "main",
                        handcash_primitives::keys::MnemonicScheme::Brc157,
                    ),
                };
                match restore_res {
                    Ok((summary, wrap_pw)) => {
                        self.auth_form.password.clear();
                        self.auth_form.mnemonic.clear();
                        self.auth_form.brc140_preview = None;
                        self.auth_form.error = None;
                        self.snap = svc.read_snapshot();
                        self.auth_form.pending_summary = Some(summary);
                        self.auth_form.pending_wrap_password = wrap_pw;
                        self.auth_form.pending_backup_phrase = None;
                        self.auth_form.backup_option = OnboardBackupMode::HandCash;
                        self.history_recovery = MachineHost::default();
                        let local_snaps = svc.list_local_brc39_archive();
                        if let Some(first) = local_snaps.first() {
                            self.history_recovery.send(HistoryRecoveryEvent::Found {
                                bytes: Some(first.bytes as u64),
                            });
                        } else {
                            self.history_recovery.send(HistoryRecoveryEvent::Missing);
                        }
                        self.onboard_flow.send(OnboardFlowEvent::StartRestore);
                        svc.spawn_identity_metadata_sync();
                        self.refresh_auth_device_state(true);
                        true
                    }
                    Err(err) => {
                        self.auth_form.error = Some(err);
                        true
                    }
                }
            }
            TreeAction::SelectSection(sec) => {
                if self.nav_section != sec || self.nav_child.is_some() {
                    self.settings_sub.clear_reveal();
                    self.dev_keys.clear_ephemeral();
                    self.identity_handle.pinned_card_order = None;
                    self.notes_cache = None;
                    self.pending_delete_note_id = None;
                    self.nav_section = sec;
                    self.nav_child = None;
                    true
                } else {
                    false
                }
            }
            TreeAction::OpenChild(child) => {
                if let Some(ref svc) = self.services {
                    match &child {
                        NavChild::Messages(_) if !svc.lab_enabled(LabFeature::P2pChatCalls) => {
                            return false;
                        }
                        NavChild::SwapOffers if !svc.lab_enabled(LabFeature::P2pAtomicSwaps) => {
                            return false;
                        }
                        NavChild::Setting(SettingSubpage::ChartApps | SettingSubpage::Statecharts)
                            if !svc.lab_enabled(LabFeature::DeveloperTools) =>
                        {
                            return false;
                        }
                        NavChild::Setting(SettingSubpage::VaultRotation)
                            if !svc.lab_enabled(LabFeature::VaultRotation) =>
                        {
                            return false;
                        }
                        _ => {}
                    }
                }
                self.settings_sub.clear_reveal();
                self.dev_keys.clear_ephemeral();
                if let NavChild::Send(ref prefill) = child {
                    self.send_draft = Default::default();
                    if let Some(target) = prefill {
                        let matched_dev = self
                            .services
                            .as_ref()
                            .and_then(|svc| crate::dev_keys::find_own_dev_wallet_by_recipient(svc, target));
                        if matched_dev.is_some() {
                            self.selected_coin = MarketCoin::Bsv;
                        }
                        self.send_draft.recipient = target.clone();
                        self.send_draft
                            .machine
                            .send(handcash_machines::send::SendEvent::Edit(
                                handcash_machines::send::SendEdit {
                                    to: Some(target.clone()),
                                    payee_identity_key: matched_dev.map(|d| Some(d.public_key)),
                                    ..Default::default()
                                },
                            ));
                        self.send_draft
                            .machine
                            .send(handcash_machines::send::SendEvent::Next);
                    }
                }
                if matches!(child, NavChild::SendCollectable(_) | NavChild::SendCollectables(_)) {
                    self.collectables.send_reviewing = false;
                    self.collectables.send_busy = false;
                    self.collectables.send_status = None;
                }
                if matches!(child, NavChild::Setting(SettingSubpage::HistoryBackup)) {
                    if let Some(ref svc) = self.services {
                        self.settings_sub.history_url_draft =
                            svc.load_history_backup_prefs().base_url;
                    }
                    self.settings_sub.history_status = None;
                }
                let load_offers = matches!(child, NavChild::SwapOffers);
                let refresh_dev_keys = matches!(child, NavChild::DevKeys);
                let load_notes = matches!(child, NavChild::Notes);
                self.pending_delete_note_id = None;
                if load_notes {
                    self.notes_cache = self.services.as_ref().map(|svc| svc.open_notes());
                } else {
                    self.notes_cache = None;
                }
                self.nav_child = Some(child);
                if load_offers {
                    self.spawn_load_swap_offers();
                }
                if refresh_dev_keys {
                    self.spawn_refresh_all_dev_wallets();
                }
                true
            }
            TreeAction::CloseChild => {
                if self.nav_child.is_some() {
                    self.settings_sub.clear_reveal();
                    self.dev_keys.clear_ephemeral();
                    self.notes_cache = None;
                    self.pending_delete_note_id = None;
                    self.nav_child = None;
                    true
                } else {
                    false
                }
            }
            TreeAction::ToggleCurrency => {
                self.currency = match self.currency {
                    DisplayCurrency::Usd => DisplayCurrency::Bsv,
                    DisplayCurrency::Bsv => DisplayCurrency::Usd,
                };
                true
            }
            TreeAction::SelectCoin(coin) => {
                self.selected_coin = coin;
                self.send_draft.status = None;
                true
            }
            TreeAction::CycleAppearance => {
                self.appearance = match self.appearance {
                    AppearancePreference::System => AppearancePreference::Dark,
                    AppearancePreference::Dark => AppearancePreference::Light,
                    AppearancePreference::Light => AppearancePreference::System,
                };
                if let Some(ref svc) = self.services {
                    svc.save_appearance(self.appearance);
                }
                true
            }
            TreeAction::ReviewSend => {
                use handcash_machines::send::{SendEdit, SendEditingState, SendEvent, SendState};
                let to = self.send_draft.recipient.trim().to_string();
                let raw_amt = self.send_draft.amount_sats.trim().to_string();
                let parsed_fiat = crate::ui_helpers::parse_positive_fiat(&raw_amt);
                let amt = parsed_fiat
                    .and_then(|f| self.fx.fiat_to_coin_units(self.selected_coin, f, self.fiat_code));
                let chain = self
                    .session
                    .as_ref()
                    .map(|s| s.chain.as_str())
                    .unwrap_or("main");
                let recipient_err = if to.is_empty() {
                    Some("Enter a recipient first.".to_string())
                } else if self.selected_coin != MarketCoin::Bsv {
                    crate::multicoin::validate_coin_address(self.selected_coin, &to).err()
                } else {
                    match crate::machines::classify_recipient(&to) {
                        Some(crate::machines::RecipientKind::P2pkhAddress(addr)) => {
                            crate::state::validate_bsv_p2pkh_for_chain(&addr, chain).err()
                        }
                        Some(_) => None,
                        None if to.contains('@') => Some(
                            "PayMail is not supported yet. Use a BSV address, peerpay: URI, $handle, or wallet key."
                                .to_string(),
                        ),
                        None => Some(
                            "Enter a valid BSV address, peerpay: URI, $handle, or wallet key."
                                .to_string(),
                        ),
                    }
                };
                let matched_dev = if self.selected_coin == MarketCoin::Bsv {
                    self.services
                        .as_ref()
                        .and_then(|svc| crate::dev_keys::find_own_dev_wallet_by_recipient(svc, &to))
                } else {
                    None
                };
                if matches!(*self.send_draft.machine.state(), SendState::Failure) {
                    self.send_draft.machine.send(SendEvent::Back);
                }
                self.send_draft.machine.send(SendEvent::Edit(SendEdit {
                    to: Some(to.clone()),
                    amount: Some(raw_amt),
                    payee_identity_key: Some(matched_dev.as_ref().map(|d| d.public_key.clone())),
                    ..Default::default()
                }));
                match (recipient_err, parsed_fiat, amt) {
                    (Some(err), _, _) => {
                        self.send_draft.pending_units = None;
                        self.send_draft.status = Some(err);
                    }
                    (None, None, _) => {
                        self.send_draft.pending_units = None;
                        self.send_draft.status = Some(format!(
                            "Enter a valid {} amount.",
                            self.fiat_code.iso()
                        ));
                    }
                    (None, Some(_), None | Some(0)) => {
                        self.send_draft.pending_units = None;
                        self.send_draft.status = Some(format!(
                            "Exchange rate unavailable for {} {}. Refresh rates and try again.",
                            self.selected_coin.code(),
                            self.fiat_code.iso()
                        ));
                    }
                    (None, Some(_), Some(units)) => {
                        if matches!(
                            *self.send_draft.machine.state(),
                            SendState::Editing(SendEditingState::Destination)
                        ) {
                            self.send_draft.machine.send(SendEvent::Next);
                        }
                        self.send_draft.machine.send(SendEvent::Review);
                        self.send_draft.pending_units = Some(units);
                        let target_label = matched_dev
                            .as_ref()
                            .map(|d| d.label.as_str())
                            .unwrap_or(&to);
                        self.send_draft.status = Some(if self.selected_coin == MarketCoin::Bsv {
                            format!("Ready to send {units} sats to {target_label}.")
                        } else {
                            format!(
                                "Ready to send {} {} to {target_label}.",
                                crate::multicoin::format_coin_units(self.selected_coin, units as u128),
                                self.selected_coin.code()
                            )
                        });
                    }
                }
                true
            }
            TreeAction::BackFromSend => {
                if self.send_draft.busy {
                    return false;
                }
                self.send_draft
                    .machine
                    .send(handcash_machines::send::SendEvent::Back);
                self.send_draft.pending_units = None;
                self.send_draft.status = None;
                true
            }
            TreeAction::ConfirmSend => {
                use handcash_machines::send::{SendEvent, SendState};
                if self.send_draft.busy
                    || !matches!(*self.send_draft.machine.state(), SendState::Confirming)
                {
                    return false;
                }
                let Some(units) = self.send_draft.pending_units.filter(|&u| u > 0) else {
                    return false;
                };
                let Some(svc) = self.services.clone() else {
                    return false;
                };
                let to = self.send_draft.recipient.trim().to_string();
                let coin = self.selected_coin;
                self.send_draft.machine.send(SendEvent::Confirm);
                self.send_draft.busy = true;
                if coin == MarketCoin::Bsv {
                    let dev_label = crate::dev_keys::find_own_dev_wallet_by_recipient(&svc, &to)
                        .map(|d| d.label);
                    let tx = self.swap_async_tx.clone();
                    let wake = self.wake_handle.clone();
                    let svc_run = Arc::clone(&svc);
                    svc.engine.runtime_handle().spawn(async move {
                        let ev = match svc_run.send_bsv_async(&to, units, "").await {
                            Ok(txid) => SwapAsyncEvent::SendBsvDone {
                                txid,
                                dev_wallet_label: dev_label,
                            },
                            Err(err) => SwapAsyncEvent::SendBsvFailed(err),
                        };
                        let _ = tx.send(ev);
                        if let Some(w) = wake {
                            w.wake();
                        }
                    });
                } else {
                    self.send_draft.busy = false;
                    match svc.execute_coin_send(coin, &to, units) {
                        Ok(msg) => {
                            self.send_draft.machine.send(SendEvent::Reset);
                            self.send_draft = SendDraft::default();
                            self.nav_child = None;
                            self.toast = Some(ToastNotice {
                                title: format!("Sent {}", coin.code()),
                                body: Some(msg),
                                tone: "success",
                            });
                        }
                        Err(err) => {
                            self.send_draft.status = Some(err.clone());
                            self.send_draft.machine.send(SendEvent::Fail { error: err.clone() });
                            self.toast = Some(ToastNotice {
                                title: "Send failed".into(),
                                body: Some(err),
                                tone: "error",
                            });
                        }
                    }
                }
                true
            }
            TreeAction::LockWallet => {
                if let Some(ref svc) = self.services {
                    svc.lock();
                }
                self.settings_sub.clear_reveal();
                self.settings_sub.device_auth_password_draft.clear();
                self.dev_keys.clear_ephemeral();
                self.notes_cache = None;
                self.pending_delete_note_id = None;
                self.session = None;
                self.nav_child = None;
                self.selected_coin = MarketCoin::Bsv;
                self.unlock_machine = MachineHost::default();
                self.auth_form = AuthFormState::new(true);
                self.refresh_auth_device_state(false);
                self.app_machine
                    .send(handcash_machines::app::AppEvent::Lock);
                true
            }
            TreeAction::CycleFiatCode => {
                let idx = FiatCode::ALL
                    .iter()
                    .position(|c| *c == self.fiat_code)
                    .unwrap_or(0);
                self.fiat_code = FiatCode::ALL[(idx + 1) % FiatCode::ALL.len()];
                if let Some(ref svc) = self.services {
                    svc.save_fiat_currency(self.fiat_code);
                }
                true
            }
            TreeAction::SetFiatCode(code) => {
                self.fiat_code = code;
                if let Some(ref svc) = self.services {
                    svc.save_fiat_currency(code);
                }
                true
            }
            TreeAction::RemoveFriend(id) => {
                if let Some(ref svc) = self.services {
                    let _ = svc.remove_friend(&id);
                    self.nav_child = None;
                    return true;
                }
                false
            }
            TreeAction::RequestDeleteNote(id) => {
                self.pending_delete_note_id = Some(id);
                true
            }
            TreeAction::CancelDeleteNote => {
                self.pending_delete_note_id = None;
                true
            }
            TreeAction::ConfirmDeleteNote(id) => {
                self.pending_delete_note_id = None;
                if let Some(ref svc) = self.services {
                    match svc.delete_private_note(&id) {
                        Ok(_) => {
                            self.notes_cache = Some(svc.open_notes());
                        }
                        Err(err) => {
                            self.toast = Some(ToastNotice {
                                title: "Delete note failed".into(),
                                body: Some(err),
                                tone: "error".into(),
                            });
                        }
                    }
                    return true;
                }
                false
            }
            TreeAction::ToggleSfx => {
                if let Some(ref svc) = self.services {
                    let cur = svc.sfx_enabled();
                    let next = !cur;
                    svc.set_sfx_enabled(next);
                    if next {
                        crate::sound::play_force(crate::sound::WalletSound::Receive);
                    }
                    return true;
                }
                false
            }
            TreeAction::ToggleInAppBrowser => {
                if let Some(ref svc) = self.services {
                    if !svc.lab_enabled(LabFeature::InAppBrowser) {
                        return false;
                    }
                    let cur = crate::embedded_webview::is_in_app_browser_enabled(svc);
                    crate::embedded_webview::set_in_app_browser_enabled(svc, !cur);
                    return true;
                }
                false
            }
            TreeAction::UpdateCheck => {
                if let Some(ref svc) = self.services {
                    let svc_bg = std::sync::Arc::clone(svc);
                    std::thread::spawn(move || {
                        svc_bg.updater.check(false);
                    });
                    return true;
                }
                false
            }
            TreeAction::UpdateDownload => {
                if let Some(ref svc) = self.services {
                    let svc_bg = std::sync::Arc::clone(svc);
                    std::thread::spawn(move || {
                        svc_bg.updater.download();
                    });
                    return true;
                }
                false
            }
            TreeAction::UpdateInstall => {
                if let Some(ref svc) = self.services {
                    let svc_bg = std::sync::Arc::clone(svc);
                    std::thread::spawn(move || {
                        if svc_bg.updater.install().is_ok() {
                            std::thread::sleep(std::time::Duration::from_millis(250));
                            std::process::exit(0);
                        }
                    });
                    return true;
                }
                false
            }
            TreeAction::UpdateSetMode(mode) => {
                if let Some(ref svc) = self.services {
                    let _ = svc.updater.mode(&mode);
                    return true;
                }
                false
            }
            TreeAction::SetPermissionDuration(id, dur) => {
                set_pending_grant_duration(id, dur);
                self.pending_permission = current_pending_permission();
                true
            }
            TreeAction::TogglePermissionAutoPay => {
                self.permission_draft.auto_pay_enabled = !self.permission_draft.auto_pay_enabled;
                true
            }
            TreeAction::ResolvePermission(id, approved) => {
                let modal = self.pending_permission.clone().or_else(current_pending_permission);
                let ok = resolve_pending_permission(id, approved);
                if ok {
                    crate::sound::play(if approved {
                        match modal.as_ref() {
                            Some(PendingPermissionModal::Connect(_)) => crate::sound::WalletSound::Connect,
                            _ => crate::sound::WalletSound::Approve,
                        }
                    } else {
                        crate::sound::WalletSound::Deny
                    });
                }
                if ok && approved {
                    if let (Some(ref svc), Some(PendingPermissionModal::Action(view))) =
                        (&self.services, modal.as_ref())
                    {
                        if let Some((max_usd, hrs)) = self.permission_draft.parsed_auto_pay() {
                            let _ = svc.set_auto_pay_settings(&view.origin, true, max_usd, hrs);
                        }
                    }
                    self.toast = Some(ToastNotice {
                        title: "Approved".into(),
                        body: None,
                        tone: "success",
                    });
                }
                self.pending_permission = current_pending_permission();
                true
            }
            TreeAction::ToggleCollectShelf(key) => {
                if self.collectables.open_shelf.as_deref() == Some(key.as_str()) {
                    self.collectables.open_shelf = None;
                } else {
                    self.collectables.open_shelf = Some(key);
                }
                true
            }
            TreeAction::ToggleCollectSelectMode => {
                self.collectables.select_mode = !self.collectables.select_mode;
                if !self.collectables.select_mode {
                    self.collectables.selected.clear();
                }
                true
            }
            TreeAction::ToggleCollectItem(op) => {
                if !self.collectables.selected.remove(&op) {
                    self.collectables.selected.insert(op);
                }
                true
            }
            TreeAction::ClearCollectSelection => {
                self.collectables.selected.clear();
                true
            }
            TreeAction::OpenSendSelectedCollectables => {
                let ops: Vec<String> = self.collectables.selected.iter().cloned().collect();
                if ops.is_empty() {
                    return false;
                }
                self.collectables.send_reviewing = false;
                self.collectables.send_busy = false;
                self.collectables.send_status = None;
                self.nav_child = Some(NavChild::SendCollectables(ops));
                true
            }
            TreeAction::OpenBurnSelectedCollectables => {
                let ops: Vec<String> = self.collectables.selected.iter().cloned().collect();
                if ops.is_empty() {
                    return false;
                }
                self.collectables.burn_confirm.clear();
                self.collectables.burn_status = None;
                self.nav_child = Some(NavChild::BurnCollectables(ops));
                true
            }
            TreeAction::ReviewSendCollectables(ops) => {
                let rec = self.collectables.send_recipient.trim();
                if rec.is_empty() {
                    self.collectables.send_reviewing = false;
                    self.collectables.send_status = Some("Enter a recipient first.".to_string());
                } else if ops.is_empty() {
                    self.collectables.send_reviewing = false;
                    self.collectables.send_status = Some("No items selected.".to_string());
                } else {
                    self.collectables.send_reviewing = true;
                    self.collectables.send_status = Some(format!(
                        "Ready to send {} item(s) to {rec}.",
                        ops.len()
                    ));
                }
                true
            }
            TreeAction::BackFromSendCollectables => {
                if self.collectables.send_busy {
                    return false;
                }
                self.collectables.send_reviewing = false;
                self.collectables.send_status = None;
                true
            }
            TreeAction::ConfirmSendCollectables(ops) => {
                if self.collectables.send_busy || ops.is_empty() {
                    return false;
                }
                let rec = self.collectables.send_recipient.trim().to_string();
                if rec.is_empty() {
                    self.collectables.send_status = Some("Enter a recipient first.".to_string());
                    return true;
                }
                let Some(svc) = self.services.clone() else {
                    return false;
                };
                self.collectables.send_busy = true;
                self.collectables.send_status = Some("Signing and broadcasting transfer…".into());
                let tx = self.swap_async_tx.clone();
                let wake = self.wake_handle.clone();
                let count = ops.len();
                let rec_for_ev = rec.clone();
                let svc_run = Arc::clone(&svc);
                svc.engine.runtime_handle().spawn(async move {
                    let ev = match svc_run.transfer_collectables_async(&ops, &rec, "").await {
                        Ok(txid) => SwapAsyncEvent::CollectableSendDone {
                            txid,
                            count,
                            recipient: rec_for_ev,
                        },
                        Err(err) => SwapAsyncEvent::CollectableSendFailed(err),
                    };
                    let _ = tx.send(ev);
                    if let Some(w) = wake {
                        w.wake();
                    }
                });
                true
            }
            TreeAction::ConfirmBurnCollectables(ops) => {
                if self.collectables.burn_confirm.trim() != "BURN" {
                    self.collectables.burn_status =
                        Some("Type BURN in uppercase to confirm.".to_string());
                } else {
                    self.collectables.burn_status = Some(format!(
                        "Burn of {} item(s) verified (signing remains gated).",
                        ops.len()
                    ));
                }
                true
            }
            TreeAction::OpenBntComposer(asset_id) => {
                self.collectables.bnt_composing_id = Some(asset_id);
                self.collectables.bnt_status = None;
                true
            }
            TreeAction::CloseBntComposer => {
                self.collectables.bnt_composing_id = None;
                self.collectables.bnt_status = None;
                true
            }
            TreeAction::ReviewBntSend => {
                if self.collectables.bnt_busy {
                    return false;
                }
                let Some(asset_id) = self.collectables.bnt_composing_id.clone() else {
                    return false;
                };
                let rec = self.collectables.bnt_recipient.trim().to_string();
                if rec.is_empty() {
                    self.collectables.bnt_status = Some("Enter a recipient $handle or identity key first.".to_string());
                    return true;
                }
                let Some(asset) = self.snap.bnt_assets.iter().find(|a| a.asset_id == asset_id).cloned() else {
                    self.collectables.bnt_status = Some("Asset is no longer in wallet snapshot.".to_string());
                    return true;
                };
                let raw_amt = self.collectables.bnt_amount.trim().to_string();
                let units_str = if asset.kind == "item" {
                    "1".to_string()
                } else {
                    match parse_bnt_ui_units(&raw_amt, asset.dec) {
                        Ok(u) => u.to_string(),
                        Err(e) => {
                            self.collectables.bnt_status = Some(e);
                            return true;
                        }
                    }
                };
                let Some(svc) = self.services.clone() else {
                    return false;
                };
                self.collectables.bnt_busy = true;
                self.collectables.bnt_status = Some(if asset.mode == "countersign" {
                    "Submitting countersigned IPT transfer…".to_string()
                } else {
                    "Signing and broadcasting BNT transfer…".to_string()
                });
                let tx = self.swap_async_tx.clone();
                let wake = self.wake_handle.clone();
                let mode = asset.mode.clone();
                let label = asset.sym.clone().or(asset.name.clone()).unwrap_or_else(|| asset_id.clone());
                let svc_run = Arc::clone(&svc);
                svc.engine.runtime_handle().spawn(async move {
                    let res = tokio::task::spawn_blocking(move || -> Result<(String, String), String> {
                        let active = {
                            let guard = svc_run.session.lock().map_err(|_| "Session lock error".to_string())?;
                            let a = guard.as_ref().ok_or_else(|| "Unlock the wallet first.".to_string())?;
                            (a.summary.clone(), a.deriver.clone())
                        };
                        let recipient_key = crate::ui_helpers::resolve_bnt_recipient_key(&svc_run, &active.0, &rec)?;
                        let body = serde_json::json!({
                            "assetId": asset_id,
                            "recipient": recipient_key,
                            "amount": units_str,
                        });
                        let reply = if mode == "countersign" {
                            crate::bnt_native::transfer_countersigned_asset(&svc_run, &active.0, &active.1, &body, Some("handcash".to_string()))
                        } else {
                            crate::bnt_native::transfer_bnt_asset(&svc_run, &active.0, &active.1, &body, Some("handcash".to_string()))
                        };
                        let parsed: serde_json::Value = serde_json::from_str(&reply.body).unwrap_or(serde_json::Value::Null);
                        if reply.status != 200 {
                            let desc = parsed.get("description").and_then(serde_json::Value::as_str).unwrap_or(&reply.body);
                            return Err(desc.to_string());
                        }
                        if parsed.get("status").and_then(serde_json::Value::as_str) == Some("proposal") {
                            let req_id = parsed.get("requestId").and_then(serde_json::Value::as_str).unwrap_or("");
                            let short = if req_id.len() > 12 { &req_id[..12] } else { req_id };
                            Ok((format!("IPT proposal sent ({label})"), format!("Awaiting issuer countersignature ({short}…).")))
                        } else {
                            let txid = parsed.get("txid").and_then(serde_json::Value::as_str).unwrap_or("");
                            let short = if txid.len() > 14 { format!("{}…{}", &txid[..8], &txid[txid.len() - 4..]) } else { txid.to_string() };
                            Ok((format!("Sent {label}"), format!("Transfer complete ({short}).")))
                        }
                    }).await;
                    let ev = match res {
                        Ok(Ok((title, message))) => SwapAsyncEvent::BntActionDone { title, message, clear_composer: true },
                        Ok(Err(e)) => SwapAsyncEvent::BntActionFailed(e),
                        Err(e) => SwapAsyncEvent::BntActionFailed(format!("Transfer task failed: {e}")),
                    };
                    let _ = tx.send(ev);
                    if let Some(w) = wake { w.wake(); }
                });
                true
            }
            TreeAction::RenewIptBeacon(asset_id) => {
                if self.collectables.bnt_busy {
                    return false;
                }
                let Some(svc) = self.services.clone() else {
                    return false;
                };
                self.collectables.bnt_busy = true;
                self.collectables.bnt_status = Some("Renewing IPT liveness beacon…".to_string());
                let tx = self.swap_async_tx.clone();
                let wake = self.wake_handle.clone();
                let svc_run = Arc::clone(&svc);
                svc.engine.runtime_handle().spawn(async move {
                    let res = tokio::task::spawn_blocking(move || -> Result<(String, String), String> {
                        let active = {
                            let guard = svc_run.session.lock().map_err(|_| "Session lock error".to_string())?;
                            let a = guard.as_ref().ok_or_else(|| "Unlock the wallet first.".to_string())?;
                            (a.summary.clone(), a.deriver.clone())
                        };
                        let reply = crate::bnt_native::renew_ipt_beacon(&svc_run, &active.0, &active.1, &serde_json::json!({ "assetId": asset_id }), Some("handcash".to_string()));
                        let parsed: serde_json::Value = serde_json::from_str(&reply.body).unwrap_or(serde_json::Value::Null);
                        if reply.status != 200 {
                            return Err(parsed.get("description").and_then(serde_json::Value::as_str).unwrap_or(&reply.body).to_string());
                        }
                        let tip = parsed.get("beaconTip").and_then(serde_json::Value::as_str).unwrap_or("");
                        Ok(("IPT beacon renewed".to_string(), format!("Beacon live at {tip}")))
                    }).await;
                    let ev = match res {
                        Ok(Ok((title, message))) => SwapAsyncEvent::BntActionDone { title, message, clear_composer: false },
                        Ok(Err(e)) => SwapAsyncEvent::BntActionFailed(e),
                        Err(e) => SwapAsyncEvent::BntActionFailed(format!("Beacon renewal failed: {e}")),
                    };
                    let _ = tx.send(ev);
                    if let Some(w) = wake { w.wake(); }
                });
                true
            }
            TreeAction::RetireIptAsset(asset_id) => {
                if self.collectables.bnt_busy {
                    return false;
                }
                let Some(svc) = self.services.clone() else {
                    return false;
                };
                self.collectables.bnt_busy = true;
                self.collectables.bnt_status = Some("Retiring IPT beacon…".to_string());
                let tx = self.swap_async_tx.clone();
                let wake = self.wake_handle.clone();
                let svc_run = Arc::clone(&svc);
                svc.engine.runtime_handle().spawn(async move {
                    let res = tokio::task::spawn_blocking(move || -> Result<(String, String), String> {
                        let active = {
                            let guard = svc_run.session.lock().map_err(|_| "Session lock error".to_string())?;
                            let a = guard.as_ref().ok_or_else(|| "Unlock the wallet first.".to_string())?;
                            (a.summary.clone(), a.deriver.clone())
                        };
                        let reply = crate::bnt_native::retire_countersigned_asset(&svc_run, &active.0, &active.1, &serde_json::json!({ "assetId": asset_id }), Some("handcash".to_string()));
                        let parsed: serde_json::Value = serde_json::from_str(&reply.body).unwrap_or(serde_json::Value::Null);
                        if reply.status != 200 {
                            return Err(parsed.get("description").and_then(serde_json::Value::as_str).unwrap_or(&reply.body).to_string());
                        }
                        let txid = parsed.get("txid").and_then(serde_json::Value::as_str).unwrap_or("");
                        Ok(("IPT retired".to_string(), format!("Asset released on-chain ({txid}).")))
                    }).await;
                    let ev = match res {
                        Ok(Ok((title, message))) => SwapAsyncEvent::BntActionDone { title, message, clear_composer: false },
                        Ok(Err(e)) => SwapAsyncEvent::BntActionFailed(e),
                        Err(e) => SwapAsyncEvent::BntActionFailed(format!("Retire failed: {e}")),
                    };
                    let _ = tx.send(ev);
                    if let Some(w) = wake { w.wake(); }
                });
                true
            }
            TreeAction::OpenInMarket => {
                let _ = crate::state::open_external_url(
                    crate::ui_helpers::HANDCASH_MARKET_INVENTORY_URL,
                );
                false
            }
            TreeAction::ClaimExistingHandle => {
                let url = crate::handle_market_native::claim_handle_url();
                if let Err(err) = crate::state::open_external_url(&url) {
                    self.toast = Some(ToastNotice {
                        title: "Claim handle".into(),
                        body: Some(err),
                        tone: "error",
                    });
                    return true;
                }
                false
            }
            TreeAction::OpenHandleMarket => {
                let url = crate::handle_market_native::handle_market_web_url();
                if let Err(err) = crate::state::open_external_url(&url) {
                    self.toast = Some(ToastNotice {
                        title: "Handle market".into(),
                        body: Some(err),
                        tone: "error",
                    });
                    return true;
                }
                false
            }
            TreeAction::BuyHandleSubmit => {
                if self.identity_handle.busy {
                    return false;
                }
                let raw = self.identity_handle.input.trim().to_string();
                let normalized = handcash_engine::handle_market::normalize_handle_name(&raw);
                if normalized.len() < handcash_engine::handle_market::HANDLE_MARKET_MIN_LENGTH {
                    self.identity_handle.error = Some(format!(
                        "Handles are at least {} characters.",
                        handcash_engine::handle_market::HANDLE_MARKET_MIN_LENGTH
                    ));
                    self.identity_handle.status = None;
                    return true;
                }
                if !handcash_engine::handle_market::is_valid_handle(&normalized) {
                    self.identity_handle.error = Some("Use lowercase letters, digits, dots, underscores, or hyphens.".into());
                    self.identity_handle.status = None;
                    return true;
                }
                let Some(svc) = self.services.clone() else {
                    return false;
                };
                self.identity_handle.busy = true;
                self.identity_handle.error = None;
                self.identity_handle.status = Some("Checking availability and quote…".into());
                let tx = self.swap_async_tx.clone();
                let wake = self.wake_handle.clone();
                let svc_task = Arc::clone(&svc);
                svc.engine.runtime_handle().spawn(async move {
                    let evt = match crate::handle_market_native::buy_handle_for_active_account(svc_task, &raw).await {
                        Ok(res) => SwapAsyncEvent::BuyHandleDone {
                            handle: res.handle,
                            txid: res.txid,
                            price_sats: res.price_sats,
                        },
                        Err(err) => SwapAsyncEvent::BuyHandleFailed(err.message),
                    };
                    let _ = tx.send(evt);
                    if let Some(w) = wake {
                        w.wake();
                    }
                });
                true
            }
            TreeAction::ResumeHandlePurchases => {
                if self.identity_handle.busy {
                    return false;
                }
                let Some(svc) = self.services.clone() else {
                    return false;
                };
                self.identity_handle.busy = true;
                self.identity_handle.error = None;
                self.identity_handle.status = Some("Resuming paid handle purchase…".into());
                let tx = self.swap_async_tx.clone();
                let wake = self.wake_handle.clone();
                let svc_task = Arc::clone(&svc);
                svc.engine.runtime_handle().spawn(async move {
                    let outcomes = crate::handle_market_native::resume_handle_purchases_for_active_account(svc_task).await;
                    let mut issued = Vec::new();
                    let mut errors = Vec::new();
                    for out in outcomes {
                        match out.result {
                            Ok(r) => issued.push(r.handle),
                            Err(e) => errors.push(e.message),
                        }
                    }
                    let _ = tx.send(SwapAsyncEvent::ResumeHandlePurchasesDone { issued, errors });
                    if let Some(w) = wake {
                        w.wake();
                    }
                });
                true
            }
            TreeAction::ResetHandleCardPreview => {
                self.identity_handle.preview_yaw_deg = crate::handle_card_3d::DEFAULT_ORBIT_YAW_DEG;
                self.identity_handle.preview_pitch_deg = crate::handle_card_3d::DEFAULT_ORBIT_PITCH_DEG;
                self.identity_handle.preview_zoom = crate::handle_card_3d::DEFAULT_ORBIT_ZOOM;
                self.identity_handle.preview_dragging = false;
                self.identity_handle.preview_drag_last_xy = None;
                self.rerender_handle_card_preview();
                true
            }
            TreeAction::SetSwapFrom(coin) => {
                self.swap.from = coin;
                if self.swap.to == coin {
                    self.swap.to = MarketCoin::ALL
                        .iter()
                        .copied()
                        .find(|c| *c != coin)
                        .unwrap_or(MarketCoin::Ltc);
                }
                self.swap.clear_quote();
                true
            }
            TreeAction::SetSwapTo(coin) => {
                if coin != self.swap.from {
                    self.swap.to = coin;
                    self.swap.clear_quote();
                    return true;
                }
                false
            }
            TreeAction::FlipSwapPair => {
                std::mem::swap(&mut self.swap.from, &mut self.swap.to);
                self.swap.clear_quote();
                true
            }
            TreeAction::GetSwapQuote => {
                self.spawn_swap_quote();
                true
            }
            TreeAction::PickSwapRoute(idx) => {
                if idx < self.swap.ranked_routes.len() {
                    self.swap.picked = idx;
                    return true;
                }
                false
            }
            TreeAction::ReviewSwap => {
                let pay_units = decimal_to_units(self.swap.from, self.swap.amount.trim()).unwrap_or(0);
                let ttl_ms = handcash_machines::swap::SWAP_QUOTE_TTL_MS as i64;
                let matches_req = pay_units > 0
                    && self.swap.quoted_request == Some((self.swap.from, self.swap.to, pay_units));
                let is_fresh = self
                    .swap
                    .quoted_at_ms
                    .is_some_and(|t| crate::state::now_ms().saturating_sub(t) < ttl_ms);
                if self.swap.ranked_routes.get(self.swap.picked).is_some() && matches_req && is_fresh {
                    self.swap.reviewing = true;
                    self.swap.status = None;
                } else if !self.swap.ranked_routes.is_empty() {
                    self.swap.clear_quote();
                    self.swap.status = Some(if !matches_req {
                        "Quote invalidated by edit — fetch a fresh quote.".into()
                    } else {
                        "Quote expired — fetch a fresh quote before reviewing.".into()
                    });
                } else {
                    self.spawn_swap_quote();
                }
                true
            }
            TreeAction::BackFromSwapReview => {
                self.swap.reviewing = false;
                self.swap.status = None;
                true
            }
            TreeAction::ConfirmSwap => {
                self.spawn_confirm_swap();
                true
            }
            TreeAction::ToggleOfferParts => {
                if let Some(ref mut od) = self.swap.no_route_draft {
                    od.min_want = if od.min_want < od.want { od.want } else { od.part_want };
                    return true;
                }
                false
            }
            TreeAction::PublishSwapOffer => {
                self.spawn_publish_swap_offer();
                true
            }
            TreeAction::LoadSwapOffers => {
                self.spawn_load_swap_offers();
                true
            }
            TreeAction::ReviewPeerOffer(nonce) => {
                if let Some(offer) = self.swap.live_offers.iter().find(|o| o.offer.nonce == nonce) {
                    let from_c = parse_swap_asset(&offer.offer.get).unwrap_or(MarketCoin::Bsv);
                    let filled = self.swap.offers_filled.get(&nonce).copied().unwrap_or(0);
                    let max_g = offer.offer.max_get.parse::<u128>().unwrap_or(0);
                    let rem = max_g.saturating_sub(filled);
                    self.swap.take_offer_amount = units_to_decimal(from_c, rem);
                } else {
                    self.swap.take_offer_amount.clear();
                }
                self.swap.reviewing_offer_nonce = Some(nonce);
                self.swap.status = None;
                true
            }
            TreeAction::CancelPeerOfferReview => {
                self.swap.reviewing_offer_nonce = None;
                self.swap.take_offer_amount.clear();
                true
            }
            TreeAction::ConfirmTakePeerOffer(nonce) => {
                self.spawn_take_peer_offer(nonce);
                true
            }
            TreeAction::CancelOwnSwapOffer(nonce) => {
                self.spawn_cancel_own_offer(nonce);
                true
            }
            TreeAction::RefreshSwapStatus => {
                self.spawn_refresh_swap_status();
                true
            }
            TreeAction::SelectChatPeer(peer_id) => {
                self.messages.active_peer_id = Some(peer_id);
                self.messages.status = None;
                true
            }
            TreeAction::SetMessagesTab(tab) => {
                self.messages.tab = tab;
                true
            }
            TreeAction::SendChatMessage(peer_id) => {
                let Some(ref svc) = self.services else {
                    return false;
                };
                let text = self.messages.draft.trim().to_string();
                if text.is_empty() {
                    self.messages.status = Some("Message cannot be empty.".to_string());
                    return true;
                }
                match svc.send_chat_message(&peer_id, &text) {
                    Ok(_) => {
                        if let Some(friend) = svc.list_friends().into_iter().find(|f| f.id == peer_id) {
                            crate::p2p_chat_calls::dispatch_peer_chat_envelope(
                                std::sync::Arc::clone(svc),
                                friend.identity_key,
                                text,
                                None,
                            );
                        }
                        self.messages.draft.clear();
                        self.messages.status = Some("Message sent.".to_string());
                    }
                    Err(err) => {
                        self.messages.status = Some(err);
                    }
                }
                true
            }
            TreeAction::SetImportKind(kind) => {
                self.legacy_import.kind = kind;
                self.legacy_import.status = None;
                true
            }
            TreeAction::SubmitLegacyImport => {
                let (Some(ref svc), Some(ref prof)) = (&self.services, &self.session) else {
                    return false;
                };
                let fields = SecretFields {
                    primary: self.legacy_import.primary.clone(),
                    secondary: self.legacy_import.secondary.clone(),
                    passphrase: String::new(),
                    label: self.legacy_import.label.clone(),
                };
                let testnet = prof.chain.eq_ignore_ascii_case("test");
                match parse_import_secret(self.legacy_import.kind, &fields, testnet) {
                    Ok(src) => {
                        let scope = AccountScope::from_summary(prof);
                        let src_id = src.id.clone();
                        let label = src.label.clone();
                        match save_source_for_account(svc, &scope, src) {
                            Ok(_) => {
                                self.legacy_import.primary.clear();
                                self.legacy_import.secondary.clear();
                                self.legacy_import.label.clear();
                                if !self.start_legacy_source_scan(src_id) {
                                    self.legacy_import.status =
                                        Some(format!("Imported source '{label}'."));
                                }
                            }
                            Err(err) => {
                                self.legacy_import.status = Some(err);
                            }
                        }
                    }
                    Err(err) => {
                        self.legacy_import.status = Some(err);
                    }
                }
                true
            }
            TreeAction::OpenLegacyMigrateLogin => {
                match crate::platform::open_external_url("https://handcash.io/migrate?from=wallet-login") {
                    Ok(()) => {
                        self.legacy_import.status = Some(
                            "Continue in your browser to sign in to handcash.io and export your legacy wallet. Return here to scan and sweep.".to_string(),
                        );
                    }
                    Err(err) => {
                        self.legacy_import.status = Some(err);
                    }
                }
                true
            }
            TreeAction::OpenLegacyImportAndScan(id) => {
                self.nav_section = NavSection::Settings;
                self.nav_child = Some(NavChild::Setting(SettingSubpage::Import));
                self.legacy_import.browsing_source_id = None;
                let _ = self.start_legacy_source_scan(id);
                true
            }
            TreeAction::RemoveLegacySource(id) => {
                let (Some(ref svc), Some(ref prof)) = (&self.services, &self.session) else {
                    return false;
                };
                let scope = AccountScope::from_summary(prof);
                match remove_source_for_account(svc, &scope, &id) {
                    Ok(_) => {
                        svc.dismiss_legacy_migration_job(&id);
                        if self.legacy_import.browsing_source_id.as_deref() == Some(id.as_str()) {
                            self.legacy_import.browsing_source_id = None;
                            self.legacy_import.selected_items.clear();
                        }
                        if self
                            .legacy_import
                            .pending_coin_sweep_confirm
                            .as_ref()
                            .is_some_and(|(sid, _, _)| sid == &id)
                        {
                            self.legacy_import.pending_coin_sweep_confirm = None;
                        }
                        self.legacy_import.status = Some("Removed imported source.".to_string());
                        self.snap = svc.read_snapshot();
                    }
                    Err(err) => {
                        self.legacy_import.status = Some(err);
                    }
                }
                true
            }
            TreeAction::ScanLegacySource(id) => self.start_legacy_source_scan(id),
            TreeAction::RequestLegacyCoinSweep(id) => {
                if self.legacy_import.busy {
                    return false;
                }
                let (Some(ref svc), Some(ref prof)) = (&self.services, &self.session) else {
                    return false;
                };
                let scope = AccountScope::from_summary(prof);
                let Some(src) = get_source_for_account(svc, &scope, &id) else {
                    self.legacy_import.status = Some("Imported source not found.".to_string());
                    return true;
                };
                let sats = src.cash_sats();
                if sats == 0 {
                    self.legacy_import.status = Some("No spendable coins found to import.".to_string());
                    return true;
                }
                self.legacy_import.pending_coin_sweep_confirm = Some((id, src.label, sats));
                self.legacy_import.status = None;
                true
            }
            TreeAction::CancelLegacyCoinSweep => {
                self.legacy_import.pending_coin_sweep_confirm = None;
                true
            }
            TreeAction::ConfirmLegacyCoinSweep => {
                if self.legacy_import.busy {
                    return false;
                }
                let Some((id, _, _)) = self.legacy_import.pending_coin_sweep_confirm.take() else {
                    return false;
                };
                let (Some(svc), Some(ref prof)) = (self.services.clone(), &self.session) else {
                    return false;
                };
                let scope = AccountScope::from_summary(prof);
                let dest = prof.address.clone();
                self.legacy_import.busy = true;
                self.legacy_import.status = Some("Sweeping legacy coins...".to_string());
                let tx = self.swap_async_tx.clone();
                let wake = self.wake_handle.clone();
                let rt = svc.engine.runtime_handle().clone();
                rt.spawn_blocking(move || {
                    let res = sweep_source_coins(&svc, &scope, &id, &dest);
                    let _ = tx.send(SwapAsyncEvent::LegacyCoinSweepDone(res));
                    if let Some(w) = wake {
                        w.wake();
                    }
                });
                true
            }
            TreeAction::OpenLegacyItemBrowser(id) => {
                self.legacy_import.browsing_source_id = Some(id);
                self.legacy_import.item_search.clear();
                self.legacy_import.item_page = 0;
                self.legacy_import.selected_items.clear();
                self.legacy_import.status = None;
                true
            }
            TreeAction::CloseLegacyItemBrowser => {
                self.legacy_import.browsing_source_id = None;
                self.legacy_import.item_search.clear();
                self.legacy_import.item_page = 0;
                self.legacy_import.selected_items.clear();
                true
            }
            TreeAction::ToggleLegacyItem(op) => {
                if !self.legacy_import.selected_items.remove(&op) {
                    self.legacy_import.selected_items.insert(op);
                }
                true
            }
            TreeAction::SelectLegacyItemsPage(ops) => {
                for op in ops {
                    self.legacy_import.selected_items.insert(op);
                }
                true
            }
            TreeAction::SelectAllLegacyItems(id) => {
                let (Some(ref svc), Some(ref prof)) = (&self.services, &self.session) else {
                    return false;
                };
                let scope = AccountScope::from_summary(prof);
                if let Some(src) = get_source_for_account(svc, &scope, &id) {
                    let (items, _) = src.browser_items_page(
                        &self.legacy_import.item_search,
                        0,
                        src.item_utxos.len(),
                    );
                    for it in items {
                        self.legacy_import.selected_items.insert(it.outpoint);
                    }
                }
                true
            }
            TreeAction::ClearLegacyItemSelection => {
                self.legacy_import.selected_items.clear();
                true
            }
            TreeAction::SetLegacyItemPage(page) => {
                self.legacy_import.item_page = page;
                true
            }
            TreeAction::PauseLegacyItemSweep(id) => {
                if let Some(ref svc) = self.services {
                    svc.pause_legacy_item_import(&id);
                    self.snap = svc.read_snapshot();
                }
                true
            }
            TreeAction::DismissLegacyMigrationJob(id) => {
                if let Some(ref svc) = self.services {
                    svc.dismiss_legacy_migration_job(&id);
                    self.snap = svc.read_snapshot();
                }
                true
            }
            TreeAction::OpenLegacyMigrationJob(id) => {
                self.nav_section = NavSection::Settings;
                self.nav_child = Some(NavChild::Setting(SettingSubpage::Import));
                self.legacy_import.browsing_source_id = Some(id);
                self.legacy_import.item_search.clear();
                self.legacy_import.item_page = 0;
                self.legacy_import.selected_items.clear();
                self.legacy_import.pending_fee_confirm = None;
                self.legacy_import.status = None;
                true
            }
            TreeAction::ImportSelectedLegacyItems(id) => {
                if self.legacy_import.busy {
                    return false;
                }
                let (Some(svc), Some(ref prof)) = (self.services.clone(), &self.session) else {
                    return false;
                };
                let scope = AccountScope::from_summary(prof);
                let Some(src) = get_source_for_account(&svc, &scope, &id) else {
                    self.legacy_import.status = Some("Imported source not found.".to_string());
                    return true;
                };
                let (matching, _) = src.browser_items_page(
                    &self.legacy_import.item_search,
                    0,
                    src.item_utxos.len(),
                );
                let outpoints: Vec<String> = matching
                    .into_iter()
                    .map(|it| it.outpoint)
                    .filter(|op| self.legacy_import.selected_items.contains(op))
                    .collect();
                if outpoints.is_empty() {
                    self.legacy_import.status =
                        Some("Select at least one item to import.".to_string());
                    return true;
                }
                let fee_needed =
                    estimate_main_wallet_fee_needed(&src, Some(&outpoints), &prof.address);
                if fee_needed > 0 {
                    self.legacy_import.pending_fee_confirm = Some((id, outpoints, fee_needed));
                    self.legacy_import.status = None;
                    return true;
                }
                match svc.start_legacy_item_import(id, Some(outpoints), false) {
                    Ok(()) => {
                        self.legacy_import.selected_items.clear();
                        self.legacy_import.pending_fee_confirm = None;
                        self.legacy_import.status = None;
                        self.snap = svc.read_snapshot();
                    }
                    Err(err) => {
                        self.legacy_import.status = Some(err);
                    }
                }
                true
            }
            TreeAction::ConfirmLegacyFeeFunding => {
                let Some((id, outpoints, _)) = self.legacy_import.pending_fee_confirm.take() else {
                    return false;
                };
                let Some(svc) = self.services.clone() else {
                    return false;
                };
                match svc.start_legacy_item_import(id, Some(outpoints), true) {
                    Ok(()) => {
                        self.legacy_import.selected_items.clear();
                        self.legacy_import.status = None;
                        self.snap = svc.read_snapshot();
                    }
                    Err(err) => {
                        self.legacy_import.status = Some(err);
                    }
                }
                true
            }
            TreeAction::CancelLegacyFeeFunding => {
                self.legacy_import.pending_fee_confirm = None;
                true
            }
            TreeAction::LinkPeerDevice => {
                let Some(ref svc) = self.services else {
                    return false;
                };
                match svc.link_peer_from_json(&self.devices.pair_input) {
                    Ok(row) => {
                        self.devices.pair_input.clear();
                        self.devices.status = Some(format!("Linked device '{}'.", row.label));
                    }
                    Err(err) => {
                        self.devices.status = Some(err);
                    }
                }
                true
            }
            TreeAction::RemovePeerDevice(id) => {
                if let Some(ref svc) = self.services {
                    svc.remove_peer_device(&id);
                    self.devices.status = Some("Unlinked device.".to_string());
                    return true;
                }
                false
            }
            TreeAction::SetSettingsBackupKind(kind) => {
                if self.settings_sub.backup_kind != kind {
                    self.settings_sub.backup_kind = kind;
                    self.settings_sub.clear_reveal();
                    self.settings_sub.backup_status = None;
                    return true;
                }
                false
            }
            TreeAction::ToggleRevealSecret => {
                if self.settings_sub.reveal_secret {
                    self.settings_sub.clear_reveal();
                    return true;
                }
                let Some(ref svc) = self.services else {
                    return false;
                };
                let authorized = if svc.is_no_device_lock() {
                    true
                } else {
                    match crate::ui_helpers::verify_backup_reveal_gate(
                        svc,
                        &self.settings_sub.reveal_password_draft,
                    ) {
                        Ok(()) => {
                            self.settings_sub.reveal_password_draft.clear();
                            true
                        }
                        Err(err) => {
                            self.settings_sub.reveal_secret = false;
                            self.settings_sub.reveal_error = Some(err);
                            false
                        }
                    }
                };
                if authorized {
                    self.settings_sub.reveal_error = None;
                    if self.settings_sub.backup_kind == SettingsBackupKind::Split
                        && self.settings_sub.brc140_set.is_none()
                    {
                        match svc.load_or_issue_brc140_set() {
                            Ok(set) => {
                                self.settings_sub.brc140_set = Some(set);
                                self.settings_sub.saved_slices.clear();
                                self.settings_sub.expanded_slice = Some(0);
                                self.settings_sub.reveal_secret = true;
                            }
                            Err(err) => {
                                self.settings_sub.reveal_secret = false;
                                self.settings_sub.reveal_error = Some(err);
                            }
                        }
                    } else {
                        self.settings_sub.reveal_secret = true;
                    }
                }
                true
            }
            TreeAction::ToggleSettingsSliceExpand(idx) => {
                self.settings_sub.expanded_slice =
                    if self.settings_sub.expanded_slice == Some(idx) {
                        None
                    } else {
                        Some(idx)
                    };
                true
            }
            TreeAction::CopySettingsSlice(idx) => {
                if let Some(share) = self
                    .settings_sub
                    .brc140_set
                    .as_ref()
                    .and_then(|s| s.shares.get(idx))
                {
                    match crate::state::copy_secret_to_clipboard(share) {
                        Ok(()) => {
                            self.settings_sub.reveal_error = None;
                            self.settings_sub.backup_status = Some(format!("Slice {} copied — clipboard auto-clears in 60s.", idx + 1));
                        }
                        Err(err) => self.settings_sub.reveal_error = Some(err),
                    }
                }
                true
            }
            TreeAction::ConfirmSettingsSlice(idx) => {
                self.settings_sub.saved_slices.insert(idx);
                self.settings_sub.reveal_error = None;
                true
            }
            TreeAction::RotateSettingsSlices => {
                if !self.settings_sub.reveal_secret {
                    return false;
                }
                if let Some(ref svc) = self.services {
                    match svc.rotate_brc140_set() {
                        Ok(next_set) => {
                            self.settings_sub.brc140_set = Some(next_set);
                            self.settings_sub.saved_slices.clear();
                            self.settings_sub.expanded_slice = Some(0);
                            self.settings_sub.reveal_error = None;
                            self.settings_sub.backup_status = Some("New slice set issued. Previous slices will not combine with these.".into());
                        }
                        Err(err) => self.settings_sub.reveal_error = Some(err),
                    }
                }
                true
            }
            TreeAction::CopySettingsSecret => {
                let Some(ref svc) = self.services else {
                    return false;
                };
                let secret = match self.settings_sub.backup_kind {
                    SettingsBackupKind::Phrase => svc.current_mnemonic(),
                    SettingsBackupKind::Key => svc.current_root_key_hex(),
                    SettingsBackupKind::Split => None,
                };
                if let Some(secret) = secret {
                    match crate::state::copy_secret_to_clipboard(&secret) {
                        Ok(()) => {
                            self.settings_sub.secret_copied = true;
                            self.settings_sub.reveal_error = None;
                            self.settings_sub.backup_status = Some("Copied — clipboard auto-clears in 60s.".into());
                        }
                        Err(err) => self.settings_sub.reveal_error = Some(err),
                    }
                }
                true
            }
            TreeAction::ConfirmSettingsBackup => {
                let Some(ref svc) = self.services else {
                    return false;
                };
                match self.settings_sub.backup_kind {
                    SettingsBackupKind::Split => {
                        let threshold = self
                            .settings_sub
                            .brc140_set
                            .as_ref()
                            .map(|s| s.threshold)
                            .unwrap_or(2);
                        if self.settings_sub.saved_slices.len() < threshold {
                            self.settings_sub.reveal_error = Some(format!("Confirm at least {threshold} key slices before finishing."));
                            return true;
                        }
                        let _ = svc.mark_keys_backup_confirmed("split");
                    }
                    SettingsBackupKind::Phrase => {
                        let _ = svc.mark_keys_backup_confirmed("phrase");
                    }
                    SettingsBackupKind::Key => {
                        let _ = svc.mark_keys_backup_confirmed("key");
                    }
                }
                self.settings_sub.clear_reveal();
                self.settings_sub.backup_status = Some("Recovery backup confirmed.".into());
                true
            }
            TreeAction::SaveHistoryBackupUrl => {
                let Some(ref svc) = self.services else {
                    return false;
                };
                let mut prefs = svc.load_history_backup_prefs();
                prefs.base_url = self
                    .settings_sub
                    .history_url_draft
                    .trim()
                    .trim_end_matches('/')
                    .to_string();
                prefs.service_identity_key = None;
                svc.save_history_backup_prefs(&prefs);
                let saved = svc.load_history_backup_prefs();
                self.settings_sub.history_url_draft = saved.base_url.clone();
                self.settings_sub.history_status = Some(if saved.effective_base_url().is_empty() {
                    "History backup set to file-only (no cloud upload).".to_string()
                } else {
                    "Saved history backup URL.".to_string()
                });
                true
            }
            TreeAction::SetHistoryBackupFileOnly => {
                let Some(ref svc) = self.services else {
                    return false;
                };
                let mut prefs = svc.load_history_backup_prefs();
                prefs.base_url.clear();
                prefs.service_identity_key = None;
                self.settings_sub.history_url_draft.clear();
                svc.save_history_backup_prefs(&prefs);
                self.settings_sub.history_status =
                    Some("History backup set to file-only (no cloud upload).".to_string());
                true
            }
            TreeAction::SetHistoryBackupCloudDefault => {
                let Some(ref svc) = self.services else {
                    return false;
                };
                let mut prefs = svc.load_history_backup_prefs();
                prefs.base_url = crate::state::SUGGESTED_HISTORY_BACKUP_BASE_URL.to_string();
                prefs.service_identity_key =
                    Some(crate::service_directory::HANDCASH_SERVICE_ROOT_KEY.to_string());
                svc.save_history_backup_prefs(&prefs);
                let saved = svc.load_history_backup_prefs();
                self.settings_sub.history_url_draft = saved.base_url;
                self.settings_sub.history_status =
                    Some("Configured HandCash cloud history backup.".to_string());
                true
            }
            TreeAction::UploadHistoryBackupNow => {
                if self.settings_sub.history_upload_busy || self.settings_sub.history_local_busy {
                    return false;
                }
                let Some(svc) = self.services.clone() else {
                    return false;
                };
                self.settings_sub.history_upload_busy = true;
                self.settings_sub.history_status =
                    Some("Encrypting and uploading history backup…".to_string());
                let tx = self.swap_async_tx.clone();
                let wake = self.wake_handle.clone();
                let svc_run = Arc::clone(&svc);
                svc.engine.runtime_handle().spawn(async move {
                    let res: Result<String, String> = async {
                        let bytes = svc_run.create_brc39_backup_bytes_async().await?;
                        crate::native_services::upload_brc39_cloud(&svc_run, &bytes, true, false)
                            .await
                    }
                    .await;
                    let ev = match res {
                        Ok(msg) => {
                            svc_run.mark_history_backup_confirmed();
                            svc_run.host_log.append("info", "history-backup", &msg);
                            SwapAsyncEvent::HistoryUploadDone(msg)
                        }
                        Err(err) => {
                            if let Some(s) = svc_run.current_session_summary() {
                                crate::native_services::record_history_backup_error(
                                    &svc_run,
                                    &s.chain,
                                    &s.identity_key,
                                    &err,
                                );
                            }
                            svc_run.host_log.append(
                                "warn",
                                "history-backup",
                                &format!("Cloud upload failed: {err}"),
                            );
                            SwapAsyncEvent::HistoryUploadFailed(err)
                        }
                    };
                    let _ = tx.send(ev);
                    if let Some(w) = wake {
                        w.wake();
                    }
                });
                true
            }
            TreeAction::ExportHistoryBackupLocal => {
                if self.settings_sub.history_upload_busy || self.settings_sub.history_local_busy {
                    return false;
                }
                let Some(svc) = self.services.clone() else {
                    return false;
                };
                let default_filename = svc
                    .current_session_summary()
                    .map(|s| {
                        let prefix: String = s.identity_key.chars().take(10).collect();
                        format!("handcash-history-{prefix}.brc39")
                    })
                    .unwrap_or_else(|| "handcash-history.brc39".to_string());
                self.settings_sub.history_local_busy = true;
                self.settings_sub.history_status =
                    Some("Choose where to save your encrypted local backup…".to_string());
                let tx = self.swap_async_tx.clone();
                let wake = self.wake_handle.clone();
                let svc_run = Arc::clone(&svc);
                svc.engine.runtime_handle().spawn(async move {
                    let Some(path) = crate::platform::save_file_async(
                        &default_filename,
                        Some("BRC-39 History Backup"),
                        &["brc39"],
                    )
                    .await
                    else {
                        let _ = tx.send(SwapAsyncEvent::HistoryLocalActionCancelled);
                        if let Some(w) = wake {
                            w.wake();
                        }
                        return;
                    };
                    let res: Result<String, String> = async {
                        let bytes = svc_run.create_brc39_backup_bytes_async().await?;
                        let write_path = path.clone();
                        tokio::task::spawn_blocking(move || std::fs::write(&write_path, &bytes))
                            .await
                            .map_err(|e| format!("Save task failed: {e}"))?
                            .map_err(|e| format!("Save failed: {e}"))?;
                        svc_run.mark_history_backup_confirmed();
                        let msg = format!("Saved local backup to {}.", path.display());
                        svc_run.host_log.append("info", "history-backup", &msg);
                        Ok(msg)
                    }
                    .await;
                    let ev = match res {
                        Ok(message) => SwapAsyncEvent::HistoryLocalActionDone {
                            title: "Local backup saved",
                            message,
                        },
                        Err(error) => SwapAsyncEvent::HistoryLocalActionFailed {
                            title: "Local backup failed",
                            error,
                        },
                    };
                    let _ = tx.send(ev);
                    if let Some(w) = wake {
                        w.wake();
                    }
                });
                true
            }
            TreeAction::ImportHistoryBackupLocal => {
                if self.settings_sub.history_upload_busy || self.settings_sub.history_local_busy {
                    return false;
                }
                let Some(svc) = self.services.clone() else {
                    return false;
                };
                self.settings_sub.history_local_busy = true;
                self.settings_sub.history_status =
                    Some("Choose a .brc39 or .json backup file to merge…".to_string());
                let tx = self.swap_async_tx.clone();
                let wake = self.wake_handle.clone();
                let svc_run = Arc::clone(&svc);
                svc.engine.runtime_handle().spawn(async move {
                    let Some(path) = crate::platform::pick_file_async(
                        Some("History Backup (.brc39 / .json)"),
                        &["brc39", "json"],
                    )
                    .await
                    else {
                        let _ = tx.send(SwapAsyncEvent::HistoryLocalActionCancelled);
                        if let Some(w) = wake {
                            w.wake();
                        }
                        return;
                    };
                    let res: Result<String, String> = async {
                        let bytes = tokio::task::spawn_blocking(move || std::fs::read(&path))
                            .await
                            .map_err(|e| format!("Read task failed: {e}"))?
                            .map_err(|e| format!("Read failed: {e}"))?;
                        svc_run.restore_brc39_backup_bytes_async(&bytes, None).await
                    }
                    .await;
                    let ev = match res {
                        Ok(message) => SwapAsyncEvent::HistoryLocalActionDone {
                            title: "History merged",
                            message,
                        },
                        Err(error) => SwapAsyncEvent::HistoryLocalActionFailed {
                            title: "Restore failed",
                            error,
                        },
                    };
                    let _ = tx.send(ev);
                    if let Some(w) = wake {
                        w.wake();
                    }
                });
                true
            }
            TreeAction::RestoreHistoryBackupFromCloud => {
                if self.settings_sub.history_upload_busy || self.settings_sub.history_local_busy {
                    return false;
                }
                let Some(svc) = self.services.clone() else {
                    return false;
                };
                self.settings_sub.history_local_busy = true;
                self.settings_sub.history_status =
                    Some("Downloading and merging cloud history backup…".to_string());
                let tx = self.swap_async_tx.clone();
                let wake = self.wake_handle.clone();
                let svc_run = Arc::clone(&svc);
                svc.engine.runtime_handle().spawn(async move {
                    let res: Result<String, String> = async {
                        let bytes = crate::native_services::download_brc39_cloud(&svc_run).await?;
                        svc_run.restore_brc39_backup_bytes_async(&bytes, None).await
                    }
                    .await;
                    let ev = match res {
                        Ok(message) => SwapAsyncEvent::HistoryLocalActionDone {
                            title: "Cloud history merged",
                            message,
                        },
                        Err(error) => SwapAsyncEvent::HistoryLocalActionFailed {
                            title: "Cloud restore failed",
                            error,
                        },
                    };
                    let _ = tx.send(ev);
                    if let Some(w) = wake {
                        w.wake();
                    }
                });
                true
            }
            TreeAction::RestoreLocalHistorySnapshot(snapshot_id) => {
                if self.settings_sub.history_upload_busy || self.settings_sub.history_local_busy {
                    return false;
                }
                let Some(svc) = self.services.clone() else {
                    return false;
                };
                self.settings_sub.history_local_busy = true;
                self.settings_sub.history_status =
                    Some(format!("Merging snapshot {snapshot_id}…"));
                let tx = self.swap_async_tx.clone();
                let wake = self.wake_handle.clone();
                let svc_run = Arc::clone(&svc);
                svc.engine.runtime_handle().spawn(async move {
                    let res = tokio::task::spawn_blocking(move || {
                        svc_run.restore_local_brc39_snapshot(&snapshot_id, None)
                    })
                    .await
                    .unwrap_or_else(|e| Err(format!("Snapshot restore task failed: {e}")));
                    let ev = match res {
                        Ok(message) => SwapAsyncEvent::HistoryLocalActionDone {
                            title: "Snapshot merged",
                            message,
                        },
                        Err(error) => SwapAsyncEvent::HistoryLocalActionFailed {
                            title: "Restore failed",
                            error,
                        },
                    };
                    let _ = tx.send(ev);
                    if let Some(w) = wake {
                        w.wake();
                    }
                });
                true
            }
            TreeAction::ConfirmHistoryBackupSaved => {
                let Some(ref svc) = self.services else {
                    return false;
                };
                svc.mark_history_backup_confirmed();
                self.settings_sub.history_status =
                    Some("History backup confirmed on this device.".to_string());
                self.toast = Some(ToastNotice {
                    title: "History backup confirmed".into(),
                    body: None,
                    tone: "success",
                });
                true
            }
            TreeAction::CheckRecoverTx => {
                if self.settings_sub.recover_busy {
                    return false;
                }
                let raw = self.settings_sub.recover_tx_input.trim().to_string();
                let valid = raw.len() == 64 && raw.bytes().all(|b| b.is_ascii_hexdigit());
                if !valid {
                    self.settings_sub.recover_status =
                        Some("Enter a 64-character hexadecimal transaction ID.".to_string());
                    return true;
                }
                let Some(svc) = self.services.clone() else {
                    return false;
                };
                self.settings_sub.recover_busy = true;
                self.settings_sub.recover_status =
                    Some("Scanning transaction for BSV payments, 1Sat items, and same-vault notices…".into());
                let tx = self.swap_async_tx.clone();
                let wake = self.wake_handle.clone();
                let svc_run = Arc::clone(&svc);
                svc.engine.runtime_handle().spawn(async move {
                    let ev = match svc_run.recover_from_tx_async(&raw).await {
                        Ok(summary) => SwapAsyncEvent::RecoverTxDone(summary),
                        Err(err) => SwapAsyncEvent::RecoverTxFailed(err),
                    };
                    let _ = tx.send(ev);
                    if let Some(w) = wake {
                        w.wake();
                    }
                });
                true
            }
            TreeAction::ResendBrc29Notice(raw_txid) => {
                if self.settings_sub.resend_busy {
                    return false;
                }
                let Some(svc) = self.services.clone() else {
                    return false;
                };
                self.settings_sub.resend_busy = true;
                self.settings_sub.resend_status = Some("Resending BRC-29 payment notice…".into());
                let tx = self.swap_async_tx.clone();
                let wake = self.wake_handle.clone();
                let svc_run = Arc::clone(&svc);
                svc.engine.runtime_handle().spawn(async move {
                    let ev = match svc_run.resend_brc29_payment_notice_async(&raw_txid).await {
                        Ok(summary) => SwapAsyncEvent::ResendNoticeDone(summary),
                        Err(err) => SwapAsyncEvent::ResendNoticeFailed(err),
                    };
                    let _ = tx.send(ev);
                    if let Some(w) = wake {
                        w.wake();
                    }
                });
                true
            }
            TreeAction::CpfpTx(txid) => {
                let Some(svc) = self.services.clone() else {
                    return false;
                };
                self.toast = Some(ToastNotice {
                    title: "Speeding up transaction…".into(),
                    body: Some("Building and broadcasting CPFP child transaction.".into()),
                    tone: "info",
                });
                let tx = self.swap_async_tx.clone();
                let wake = self.wake_handle.clone();
                let svc_run = Arc::clone(&svc);
                svc.engine.runtime_handle().spawn(async move {
                    let res = tokio::task::spawn_blocking(move || svc_run.cpfp_tx_now(&txid))
                        .await
                        .unwrap_or_else(|e| Err(e.to_string()));
                    let _ = tx.send(SwapAsyncEvent::CpfpDone(res));
                    if let Some(w) = wake {
                        w.wake();
                    }
                });
                true
            }
            TreeAction::RebroadcastTx(txid) => {
                let Some(svc) = self.services.clone() else {
                    return false;
                };
                self.toast = Some(ToastNotice {
                    title: "Retrying broadcast…".into(),
                    body: None,
                    tone: "info",
                });
                let tx = self.swap_async_tx.clone();
                let wake = self.wake_handle.clone();
                let svc_run = Arc::clone(&svc);
                svc.engine.runtime_handle().spawn(async move {
                    let res = tokio::task::spawn_blocking(move || svc_run.rebroadcast_tx_now(&txid))
                        .await
                        .unwrap_or_else(|e| Err(e.to_string()));
                    let _ = tx.send(SwapAsyncEvent::RebroadcastDone(res));
                    if let Some(w) = wake {
                        w.wake();
                    }
                });
                true
            }
            TreeAction::RefreshDependencyHealth => {
                let Some(svc) = self.services.clone() else {
                    return false;
                };
                let tx = self.swap_async_tx.clone();
                let wake = self.wake_handle.clone();
                let svc_run = Arc::clone(&svc);
                svc.engine.runtime_handle().spawn(async move {
                    svc_run.refresh_dependency_health_async().await;
                    let _ = tx.send(SwapAsyncEvent::HealthRefreshed);
                    if let Some(w) = wake {
                        w.wake();
                    }
                });
                true
            }
            TreeAction::HealWalletUtxos => {
                if self.settings_sub.heal_busy {
                    return false;
                }
                let Some(svc) = self.services.clone() else {
                    return false;
                };
                self.settings_sub.heal_busy = true;
                self.settings_sub.heal_status = Some("Healing wallet UTXOs…".into());
                let tx = self.swap_async_tx.clone();
                let wake = self.wake_handle.clone();
                let svc_run = Arc::clone(&svc);
                svc.engine.runtime_handle().spawn(async move {
                    let ev = match svc_run.heal_wallet_utxos_async().await {
                        Ok(summary) => SwapAsyncEvent::HealDone(summary),
                        Err(err) => SwapAsyncEvent::HealFailed(err),
                    };
                    let _ = tx.send(ev);
                    if let Some(w) = wake {
                        w.wake();
                    }
                });
                true
            }
            TreeAction::ToggleLab(feat) => {
                if let Some(ref svc) = self.services {
                    let cur = svc.lab_enabled(feat);
                    let next = !cur;
                    svc.set_lab_enabled(feat, next);
                    if feat == LabFeature::Solana {
                        if next && self.settings_sub.solana_rpc_draft.is_empty() {
                            self.settings_sub.solana_rpc_draft = crate::solana::rpc_url(svc);
                        }
                    }
                    return true;
                }
                false
            }
            TreeAction::SaveSolanaRpcUrl => {
                if let Some(ref svc) = self.services {
                    let next = self.settings_sub.solana_rpc_draft.trim().to_string();
                    if !next.is_empty() && !crate::solana::is_valid_solana_rpc_url(&next) {
                        self.settings_sub.solana_rpc_status = Some(
                            "Use https:// or http://localhost for a local Solana node.".to_string(),
                        );
                        return true;
                    }
                    match crate::solana::set_rpc_url(svc, &next) {
                        Ok(url) => {
                            self.settings_sub.solana_rpc_draft = url.clone();
                            self.settings_sub.solana_rpc_status =
                                Some(format!("Saved Solana RPC: {url}"));
                        }
                        Err(err) => {
                            self.settings_sub.solana_rpc_status = Some(err);
                        }
                    }
                    return true;
                }
                false
            }
            TreeAction::ResetSolanaRpcUrl => {
                if let Some(ref svc) = self.services {
                    match crate::solana::set_rpc_url(svc, "") {
                        Ok(url) => {
                            self.settings_sub.solana_rpc_draft = url.clone();
                            self.settings_sub.solana_rpc_status =
                                Some(format!("Reset Solana RPC to default: {url}"));
                        }
                        Err(err) => {
                            self.settings_sub.solana_rpc_status = Some(err);
                        }
                    }
                    return true;
                }
                false
            }
            TreeAction::SaveServiceWalletStorage => {
                if let Some(ref svc) = self.services {
                    let val = self.settings_sub.service_wallet_storage_draft.trim().to_string();
                    match crate::service_directory::set_wallet_storage_provider(svc, Some(&val)) {
                        Ok(saved) => {
                            self.settings_sub.service_wallet_storage_draft = saved.unwrap_or_default();
                            self.settings_sub.service_status = Some("Saved wallet storage provider.".to_string());
                        }
                        Err(e) => self.settings_sub.service_status = Some(e.to_string()),
                    }
                    return true;
                }
                false
            }
            TreeAction::ResetServiceWalletStorage => {
                if let Some(ref svc) = self.services {
                    let _ = crate::service_directory::set_wallet_storage_provider(svc, None);
                    self.settings_sub.service_wallet_storage_draft.clear();
                    self.settings_sub.service_status = Some("Wallet storage reset to HandCash.".to_string());
                    return true;
                }
                false
            }
            TreeAction::SaveServiceMessagebox => {
                if let Some(ref svc) = self.services {
                    let val = self.settings_sub.service_messagebox_draft.trim().to_string();
                    match crate::service_directory::set_messagebox_provider(svc, Some(&val)) {
                        Ok(saved) => {
                            self.settings_sub.service_messagebox_draft = saved.unwrap_or_default();
                            self.settings_sub.service_status = Some("Saved messagebox provider.".to_string());
                        }
                        Err(e) => self.settings_sub.service_status = Some(e.to_string()),
                    }
                    return true;
                }
                false
            }
            TreeAction::ResetServiceMessagebox => {
                if let Some(ref svc) = self.services {
                    let _ = crate::service_directory::set_messagebox_provider(svc, None);
                    self.settings_sub.service_messagebox_draft.clear();
                    self.settings_sub.service_status = Some("Messagebox reset to HandCash.".to_string());
                    return true;
                }
                false
            }
            TreeAction::SaveServiceOverlay => {
                if let Some(ref svc) = self.services {
                    let val = self.settings_sub.service_overlay_draft.trim().to_string();
                    match crate::service_directory::set_services_overlay_url(svc, Some(&val)) {
                        Ok(norm) => {
                            self.settings_sub.service_overlay_draft = if norm == crate::service_directory::DEFAULT_SERVICES_OVERLAY_URL {
                                String::new()
                            } else {
                                norm
                            };
                            self.settings_sub.service_status = Some("Saved services directory URL.".to_string());
                        }
                        Err(_) => self.settings_sub.service_status = Some("Enter a valid https:// URL or HandCash identity key.".to_string()),
                    }
                    return true;
                }
                false
            }
            TreeAction::ResetServiceOverlay => {
                if let Some(ref svc) = self.services {
                    let _ = crate::service_directory::set_services_overlay_url(svc, None);
                    self.settings_sub.service_overlay_draft.clear();
                    self.settings_sub.service_status = Some("Services directory reset to HandCash.".to_string());
                    return true;
                }
                false
            }
            TreeAction::ToggleWipeRecoveryAck => {
                self.settings_sub.wipe_recovery_acknowledged =
                    !self.settings_sub.wipe_recovery_acknowledged;
                self.settings_sub.wipe_status = None;
                true
            }
            TreeAction::CheckWipeReadiness => {
                if !self.settings_sub.wipe_recovery_acknowledged {
                    self.settings_sub.wipe_status = Some(
                        "Confirm that you have saved your recovery phrase or key slices first."
                            .to_string(),
                    );
                } else if !matches!(self.settings_sub.wipe_confirm_input.trim(), "WIPE" | "DELETE") {
                    self.settings_sub.wipe_status =
                        Some("Type WIPE in uppercase to confirm.".to_string());
                } else if let Some(ref svc) = self.services {
                    self.settings_sub.wipe_status = match svc.prepare_verified_wipe_gate() {
                        Ok(gate) => Some(format!("Wipe gate passed ({:?}, verified decryptable backup).", gate.kind)),
                        Err(err) => Some(format!("Wipe blocked: {err}")),
                    };
                }
                true
            }
            TreeAction::VaultRotationPause => {
                let Some(ref svc) = self.services else {
                    return false;
                };
                if let Some(mut journal) = crate::vault_rotation::read_vault_migration_journal(svc) {
                    match handcash_machines::vault_migration::transition_vault_rotation(
                        &journal.state,
                        handcash_machines::vault_migration::VaultRotationEvent::Pause {
                            reason: handcash_machines::vault_migration::VaultRotationPauseReason::User,
                            error: None,
                        },
                    ) {
                        Ok(next) => {
                            journal.state = next;
                            let _ = crate::vault_rotation::write_vault_migration_journal(svc, &journal);
                            self.toast = Some(ToastNotice {
                                title: "Vault rotation paused".into(),
                                body: None,
                                tone: "info",
                            });
                        }
                        Err(err) => {
                            self.toast = Some(ToastNotice {
                                title: "Cannot pause rotation".into(),
                                body: Some(err),
                                tone: "error",
                            });
                        }
                    }
                }
                true
            }
            TreeAction::VaultRotationResume => {
                let Some(ref svc) = self.services else {
                    return false;
                };
                if let Some(mut journal) = crate::vault_rotation::read_vault_migration_journal(svc) {
                    match handcash_machines::vault_migration::transition_vault_rotation(
                        &journal.state,
                        handcash_machines::vault_migration::VaultRotationEvent::Resume,
                    ) {
                        Ok(next) => {
                            journal.state = next;
                            let _ = crate::vault_rotation::write_vault_migration_journal(svc, &journal);
                            self.toast = Some(ToastNotice {
                                title: "Vault rotation resumed".into(),
                                body: None,
                                tone: "info",
                            });
                        }
                        Err(err) => {
                            self.toast = Some(ToastNotice {
                                title: "Cannot resume rotation".into(),
                                body: Some(err),
                                tone: "error",
                            });
                        }
                    }
                }
                true
            }
            TreeAction::VaultRotationAbort => {
                let Some(ref svc) = self.services else {
                    return false;
                };
                if let Some(mut journal) = crate::vault_rotation::read_vault_migration_journal(svc) {
                    match handcash_machines::vault_migration::transition_vault_rotation(
                        &journal.state,
                        handcash_machines::vault_migration::VaultRotationEvent::Abort {
                            reason: Some("Aborted by user".into()),
                        },
                    ) {
                        Ok(next) => {
                            journal.state = next;
                            let _ = crate::vault_rotation::write_vault_migration_journal(svc, &journal);
                            self.toast = Some(ToastNotice {
                                title: "Vault rotation aborted".into(),
                                body: Some("Your existing vault remains active.".into()),
                                tone: "info",
                            });
                        }
                        Err(err) => {
                            self.toast = Some(ToastNotice {
                                title: "Cannot abort rotation".into(),
                                body: Some(err),
                                tone: "error",
                            });
                        }
                    }
                }
                true
            }
            TreeAction::DecideIncomingTransfer { transfer_id, accept } => {
                let Some(ref svc) = self.services else {
                    return false;
                };
                match crate::vault_rotation::decide_incoming_transfer(
                    svc,
                    &transfer_id,
                    accept,
                    true,
                    None,
                ) {
                    Ok(updated) => {
                        let title = if accept {
                            format!("Accepted {}", updated.account_name)
                        } else {
                            format!("Declined {}", updated.account_name)
                        };
                        let body = if accept {
                            Some("Approved for import. It will not activate automatically until import completes.".into())
                        } else {
                            None
                        };
                        self.toast = Some(ToastNotice {
                            title,
                            body,
                            tone: if accept { "success" } else { "info" },
                        });
                    }
                    Err(err) => {
                        self.toast = Some(ToastNotice {
                            title: "Transfer decision failed".into(),
                            body: Some(err),
                            tone: "error",
                        });
                    }
                }
                true
            }
            TreeAction::DevKeyCreate => {
                let Some(ref svc) = self.services else {
                    return false;
                };
                if self.dev_keys.is_busy() {
                    return false;
                }
                self.dev_keys.action_machine.send(AsyncActionEvent::Start {
                    action: "create".into(),
                });
                match crate::dev_keys::generate_dev_key(svc) {
                    Ok(n) => {
                        self.dev_keys.action_machine.send(AsyncActionEvent::Succeed);
                        self.toast = Some(ToastNotice {
                            title: format!("Key {n} created"),
                            body: None,
                            tone: "success",
                        });
                        self.spawn_refresh_dev_wallet(n);
                    }
                    Err(err) => {
                        self.dev_keys
                            .action_machine
                            .send(AsyncActionEvent::Fail { error: err.clone() });
                        self.toast = Some(ToastNotice {
                            title: "Developer key".into(),
                            body: Some(err),
                            tone: "error",
                        });
                    }
                }
                true
            }
            TreeAction::DevKeyStartRename(n) => {
                let Some(ref svc) = self.services else {
                    return false;
                };
                let initial = crate::dev_keys::list_dev_keys(svc)
                    .into_iter()
                    .find(|k| k.n == n && k.legacy_stub.is_none())
                    .and_then(|k| k.label)
                    .unwrap_or_default();
                self.dev_keys.renaming_target = Some(DevKeysRenameTarget::Key(n));
                self.dev_keys.rename_draft = initial;
                true
            }
            TreeAction::DevKeyStartRenameLegacyStub(id) => {
                let Some(ref svc) = self.services else {
                    return false;
                };
                let initial = crate::dev_keys::list_dev_keys(svc)
                    .into_iter()
                    .find_map(|k| k.legacy_stub.filter(|s| s.id == id).map(|s| s.label))
                    .unwrap_or_default();
                self.dev_keys.renaming_target = Some(DevKeysRenameTarget::LegacyStub(id));
                self.dev_keys.rename_draft = initial;
                true
            }
            TreeAction::DevKeyCancelRename => {
                self.dev_keys.renaming_target = None;
                self.dev_keys.rename_draft.clear();
                true
            }
            TreeAction::DevKeySaveRename => {
                let Some(ref svc) = self.services else {
                    return false;
                };
                let Some(target) = self.dev_keys.renaming_target.clone() else {
                    return false;
                };
                let draft = self.dev_keys.rename_draft.clone();
                let res = match target {
                    DevKeysRenameTarget::Key(n) => {
                        crate::dev_keys::rename_dev_key(svc, n, &draft).map(|lbl| {
                            lbl.unwrap_or_else(|| format!("Key {n}"))
                        })
                    }
                    DevKeysRenameTarget::LegacyStub(id) => {
                        crate::dev_keys::rename_legacy_stub_dev_key(svc, &id, &draft)
                    }
                };
                match res {
                    Ok(display_name) => {
                        self.dev_keys.renaming_target = None;
                        self.dev_keys.rename_draft.clear();
                        self.toast = Some(ToastNotice {
                            title: format!("Renamed to {display_name}"),
                            body: None,
                            tone: "success",
                        });
                    }
                    Err(err) => {
                        self.toast = Some(ToastNotice {
                            title: "Developer key".into(),
                            body: Some(err),
                            tone: "error",
                        });
                    }
                }
                true
            }
            TreeAction::SelectDefaultHandle(handle) => {
                let Some(ref svc) = self.services else {
                    return false;
                };
                let Some(profile) = svc.current_session_summary() else {
                    return false;
                };
                // Snapshot the visible handle order before persisting so cards stay
                // in place immediately on click instead of jumping.
                if self.identity_handle.pinned_card_order.is_none() {
                    let order = svc
                        .claimed_handles_for(
                            &profile.chain,
                            profile.account_index,
                            &profile.identity_key,
                        )
                        .into_iter()
                        .map(|h| h.handle)
                        .collect();
                    self.identity_handle.pinned_card_order = Some(order);
                }
                match crate::brc100_native::set_default_claimed_handle(svc, &profile, &handle) {
                    Ok(selected) => {
                        self.toast = Some(ToastNotice {
                            title: "Default handle updated".into(),
                            body: Some(format!("${}", selected.handle)),
                            tone: "success",
                        });
                    }
                    Err(err) => {
                        self.toast = Some(ToastNotice {
                            title: "Handle".into(),
                            body: Some(err),
                            tone: "error",
                        });
                    }
                }
                true
            }
            TreeAction::DevKeyCopyPubkey(pk) => {
                if crate::state::copy_to_clipboard(&pk).is_ok() {
                    self.mark_dev_key_copied(format!("pub:{pk}"));
                    self.toast = Some(ToastNotice {
                        title: "Public key copied".into(),
                        body: None,
                        tone: "success",
                    });
                } else {
                    self.toast = Some(ToastNotice {
                        title: "Developer key".into(),
                        body: Some("Could not copy public key.".into()),
                        tone: "error",
                    });
                }
                true
            }
            TreeAction::DevKeyToggleReveal(n) => {
                if self.dev_keys.revealed_key() == Some(n) {
                    self.dev_keys.panel_machine.send(DevKeysPanelEvent::HideReveal);
                    return true;
                }
                let Some(ref svc) = self.services else {
                    return false;
                };
                let key_view = crate::dev_keys::list_dev_keys(svc)
                    .into_iter()
                    .find(|k| k.n == n && k.legacy_stub.is_none());
                if key_view
                    .as_ref()
                    .is_some_and(|k| k.sign.as_ref().is_some_and(|s| s.active))
                {
                    let body = key_view
                        .as_ref()
                        .map(crate::dev_keys::dev_key_sign_note)
                        .unwrap_or_default();
                    self.dev_keys.pending_action = Some(DevKeysPendingAction::RevealPrivateKey(n));
                    self.dev_keys.action_machine.send(AsyncActionEvent::Request {
                        action: "revealKey".into(),
                        confirm: AsyncActionConfirm {
                            title: format!("Reveal Key {n} private key?"),
                            body,
                            confirm_label: "Reveal".into(),
                            cancel_label: None,
                            danger: false,
                        },
                    });
                } else {
                    match crate::dev_keys::export_dev_key_private_key(svc, n) {
                        Ok(_) => {
                            self.dev_keys.panel_machine.send(DevKeysPanelEvent::ToggleReveal { n });
                        }
                        Err(err) => {
                            self.dev_keys.panel_machine.send(DevKeysPanelEvent::HideReveal);
                            self.toast = Some(ToastNotice {
                                title: "Developer key".into(),
                                body: Some(err),
                                tone: "error",
                            });
                        }
                    }
                }
                true
            }
            TreeAction::DevKeyCopyPrivateKey(n) => {
                let Some(ref svc) = self.services else {
                    return false;
                };
                let key_view = crate::dev_keys::list_dev_keys(svc)
                    .into_iter()
                    .find(|k| k.n == n && k.legacy_stub.is_none());
                let active_sign = key_view
                    .as_ref()
                    .is_some_and(|k| k.sign.as_ref().is_some_and(|s| s.active));
                if active_sign {
                    let body = key_view
                        .as_ref()
                        .map(crate::dev_keys::dev_key_sign_note)
                        .unwrap_or_default();
                    self.dev_keys.pending_action = Some(DevKeysPendingAction::CopyPrivateKey(n));
                    self.dev_keys.action_machine.send(AsyncActionEvent::Request {
                        action: "copyKey".into(),
                        confirm: AsyncActionConfirm {
                            title: format!("Copy Key {n} private key?"),
                            body,
                            confirm_label: "Copy key".into(),
                            cancel_label: None,
                            danger: false,
                        },
                    });
                } else {
                    match crate::dev_keys::export_dev_key_private_key(svc, n) {
                        Ok(raw_sk) => {
                            if crate::state::copy_secret_to_clipboard(&raw_sk).is_ok() {
                                self.mark_dev_key_copied(format!("priv:{n}"));
                                self.toast = Some(ToastNotice {
                                    title: format!("Key {n} private key copied"),
                                    body: None,
                                    tone: "success",
                                });
                            } else {
                                self.toast = Some(ToastNotice {
                                    title: "Developer key".into(),
                                    body: Some("Could not copy the private key.".into()),
                                    tone: "error",
                                });
                            }
                        }
                        Err(err) => {
                            self.toast = Some(ToastNotice {
                                title: "Developer key".into(),
                                body: Some(err),
                                tone: "error",
                            });
                        }
                    }
                }
                true
            }
            TreeAction::DevKeyCopyEnv(n) => {
                let Some(ref svc) = self.services else {
                    return false;
                };
                let active_sign = crate::dev_keys::list_dev_keys(svc)
                    .into_iter()
                    .find(|k| k.n == n && k.legacy_stub.is_none())
                    .is_some_and(|k| k.sign.as_ref().is_some_and(|s| s.active));
                if active_sign {
                    return self.apply_action(TreeAction::DevKeyRequestCopyConfig(n));
                }
                match crate::dev_keys::export_dev_key_config(svc, n) {
                    Ok(env_cfg) => {
                        if crate::state::copy_secret_to_clipboard(&env_cfg).is_ok() {
                            self.mark_dev_key_copied(format!("env:{n}"));
                            self.toast = Some(ToastNotice {
                                title: format!("Key {n} .env copied"),
                                body: None,
                                tone: "success",
                            });
                        } else {
                            self.toast = Some(ToastNotice {
                                title: "Developer key".into(),
                                body: Some("Could not copy the .env config.".into()),
                                tone: "error",
                            });
                        }
                    }
                    Err(err) => {
                        self.toast = Some(ToastNotice {
                            title: "Developer key".into(),
                            body: Some(err),
                            tone: "error",
                        });
                    }
                }
                true
            }
            TreeAction::DevKeyToggleCert(n) => {
                self.dev_keys.panel_machine.send(DevKeysPanelEvent::InspectCert { n });
                true
            }
            TreeAction::DevKeyStartFund(n) => {
                let Some(ref svc) = self.services else {
                    return false;
                };
                let Some(dev) = crate::dev_keys::find_own_dev_wallet_by_n(svc, n)
                    .filter(|d| d.has_wallet)
                else {
                    return false;
                };
                self.dev_keys.clear_ephemeral();
                self.selected_coin = MarketCoin::Bsv;
                self.send_draft = SendDraft::default();
                self.send_draft.recipient = dev.public_key.clone();
                self.send_draft
                    .machine
                    .send(handcash_machines::send::SendEvent::Edit(
                        handcash_machines::send::SendEdit {
                            to: Some(dev.public_key.clone()),
                            payee_identity_key: Some(Some(dev.public_key.clone())),
                            ..Default::default()
                        },
                    ));
                self.send_draft
                    .machine
                    .send(handcash_machines::send::SendEvent::Next);
                self.nav_child = Some(NavChild::Send(Some(dev.public_key)));
                true
            }
            TreeAction::DevKeyRequestCopyConfig(n) => {
                let Some(ref svc) = self.services else {
                    return false;
                };
                let body = crate::dev_keys::list_dev_keys(svc)
                    .into_iter()
                    .find(|k| k.n == n && k.legacy_stub.is_none())
                    .map(|k| crate::dev_keys::dev_key_copy_body(&k))
                    .unwrap_or_else(|| "It can spend what you fund it with, and nothing else.".into());
                self.dev_keys.pending_action = Some(DevKeysPendingAction::CopyConfig(n));
                self.dev_keys.action_machine.send(AsyncActionEvent::Request {
                    action: "copy".into(),
                    confirm: AsyncActionConfirm {
                        title: format!("Copy Key {n} .env?"),
                        body,
                        confirm_label: "Copy .env".into(),
                        cancel_label: None,
                        danger: false,
                    },
                });
                true
            }
            TreeAction::DevKeyRequestRevokeCert(n) => {
                self.dev_keys.pending_action = Some(DevKeysPendingAction::RevokeCert(n));
                self.dev_keys.action_machine.send(AsyncActionEvent::Request {
                    action: "revoke".into(),
                    confirm: AsyncActionConfirm {
                        title: format!("Revoke Key {n} certificate?"),
                        body: "Servers should stop trusting this certificate. The isolated wallet balance is unchanged — Recover still moves money back.".into(),
                        confirm_label: "Revoke".into(),
                        cancel_label: None,
                        danger: true,
                    },
                });
                true
            }
            TreeAction::DevKeyRequestRecover(n) => {
                self.dev_keys.pending_action = Some(DevKeysPendingAction::Recover(n));
                self.dev_keys.action_machine.send(AsyncActionEvent::Request {
                    action: "recover".into(),
                    confirm: AsyncActionConfirm {
                        title: format!("Recover Key {n}?"),
                        body: "Moves its money back here. Items and tokens stay with the server. Stop the server first.".into(),
                        confirm_label: "Recover".into(),
                        cancel_label: None,
                        danger: false,
                    },
                });
                true
            }
            TreeAction::DevKeyRefresh(n) => {
                if self.dev_keys.is_busy() {
                    return false;
                }
                self.dev_keys.action_machine.send(AsyncActionEvent::Start {
                    action: "refresh".into(),
                });
                self.spawn_refresh_dev_wallet(n);
                true
            }
            TreeAction::DevKeyRequestRemove(n) => {
                self.dev_keys.pending_action = Some(DevKeysPendingAction::Remove(n));
                self.dev_keys.action_machine.send(AsyncActionEvent::Request {
                    action: "remove".into(),
                    confirm: AsyncActionConfirm {
                        title: format!("Remove Key {n}?"),
                        body: "A server still holding it keeps working until you stop it.".into(),
                        confirm_label: "Remove".into(),
                        cancel_label: None,
                        danger: true,
                    },
                });
                true
            }
            TreeAction::DevKeyRequestRemoveLegacyStub(id) => {
                self.dev_keys.pending_action = Some(DevKeysPendingAction::RemoveLegacyStub(id));
                self.dev_keys.action_machine.send(AsyncActionEvent::Request {
                    action: "remove".into(),
                    confirm: AsyncActionConfirm {
                        title: "Remove legacy developer key?".into(),
                        body: "Removes this preserved legacy key record from local storage.".into(),
                        confirm_label: "Remove".into(),
                        cancel_label: None,
                        danger: true,
                    },
                });
                true
            }
            TreeAction::DevKeyCancelConfirm => {
                self.dev_keys.pending_action = None;
                self.dev_keys.action_machine.send(AsyncActionEvent::Cancel);
                true
            }
            TreeAction::DevKeyConfirmAction => {
                let Some(pending) = self.dev_keys.pending_action.take() else {
                    self.dev_keys.action_machine.send(AsyncActionEvent::Cancel);
                    return true;
                };
                let Some(svc) = self.services.clone() else {
                    return false;
                };
                self.dev_keys.action_machine.send(AsyncActionEvent::Confirm);
                match pending {
                    DevKeysPendingAction::CopyConfig(n) => {
                        match crate::dev_keys::export_dev_key_config(&svc, n) {
                            Ok(env_cfg) => {
                                if crate::state::copy_secret_to_clipboard(&env_cfg).is_ok() {
                                    self.dev_keys.action_machine.send(AsyncActionEvent::Succeed);
                                    self.mark_dev_key_copied(format!("env:{n}"));
                                    self.toast = Some(ToastNotice {
                                        title: format!("Key {n} .env copied"),
                                        body: None,
                                        tone: "success",
                                    });
                                } else {
                                    let err = "Could not copy the .env config.".to_string();
                                    self.dev_keys.action_machine.send(AsyncActionEvent::Fail { error: err.clone() });
                                    self.toast = Some(ToastNotice {
                                        title: "Developer key".into(),
                                        body: Some(err),
                                        tone: "error",
                                    });
                                }
                            }
                            Err(err) => {
                                self.dev_keys.action_machine.send(AsyncActionEvent::Fail { error: err.clone() });
                                self.toast = Some(ToastNotice {
                                    title: "Developer key".into(),
                                    body: Some(err),
                                    tone: "error",
                                });
                            }
                        }
                    }
                    DevKeysPendingAction::CopyPrivateKey(n) => {
                        match crate::dev_keys::export_dev_key_private_key(&svc, n) {
                            Ok(raw_sk) => {
                                if crate::state::copy_secret_to_clipboard(&raw_sk).is_ok() {
                                    self.dev_keys.action_machine.send(AsyncActionEvent::Succeed);
                                    self.mark_dev_key_copied(format!("priv:{n}"));
                                    self.toast = Some(ToastNotice {
                                        title: format!("Key {n} private key copied"),
                                        body: None,
                                        tone: "success",
                                    });
                                } else {
                                    let err = "Could not copy the private key.".to_string();
                                    self.dev_keys.action_machine.send(AsyncActionEvent::Fail { error: err.clone() });
                                    self.toast = Some(ToastNotice {
                                        title: "Developer key".into(),
                                        body: Some(err),
                                        tone: "error",
                                    });
                                }
                            }
                            Err(err) => {
                                self.dev_keys.action_machine.send(AsyncActionEvent::Fail { error: err.clone() });
                                self.toast = Some(ToastNotice {
                                    title: "Developer key".into(),
                                    body: Some(err),
                                    tone: "error",
                                });
                            }
                        }
                    }
                    DevKeysPendingAction::RevealPrivateKey(n) => {
                        match crate::dev_keys::export_dev_key_private_key(&svc, n) {
                            Ok(_) => {
                                self.dev_keys.action_machine.send(AsyncActionEvent::Succeed);
                                if self.dev_keys.revealed_key() != Some(n) {
                                    self.dev_keys.panel_machine.send(DevKeysPanelEvent::ToggleReveal { n });
                                }
                            }
                            Err(err) => {
                                self.dev_keys.panel_machine.send(DevKeysPanelEvent::HideReveal);
                                self.dev_keys.action_machine.send(AsyncActionEvent::Fail { error: err.clone() });
                                self.toast = Some(ToastNotice {
                                    title: "Developer key".into(),
                                    body: Some(err),
                                    tone: "error",
                                });
                            }
                        }
                    }
                    DevKeysPendingAction::RevokeCert(n) => {
                        match crate::dev_keys::revoke_dev_key_certificate(&svc, n) {
                            Ok(()) => {
                                self.dev_keys.action_machine.send(AsyncActionEvent::Succeed);
                                self.toast = Some(ToastNotice {
                                    title: format!("Key {n} certificate revoked"),
                                    body: None,
                                    tone: "success",
                                });
                            }
                            Err(err) => {
                                self.dev_keys.action_machine.send(AsyncActionEvent::Fail { error: err.clone() });
                                self.toast = Some(ToastNotice {
                                    title: "Developer key".into(),
                                    body: Some(err),
                                    tone: "error",
                                });
                            }
                        }
                    }
                    DevKeysPendingAction::Recover(n) => {
                        let tx = self.swap_async_tx.clone();
                        let wake = self.wake_handle.clone();
                        let svc_run = Arc::clone(&svc);
                        svc.engine.runtime_handle().spawn(async move {
                            let ev = match crate::dev_keys::recover_dev_wallet_async(&svc_run, n).await {
                                Ok((_, satoshis)) => SwapAsyncEvent::DevKeyRecovered { satoshis },
                                Err(err) => SwapAsyncEvent::DevKeyActionFailed(err),
                            };
                            let _ = tx.send(ev);
                            if let Some(w) = wake {
                                w.wake();
                            }
                        });
                    }
                    DevKeysPendingAction::Remove(n) => {
                        let tx = self.swap_async_tx.clone();
                        let wake = self.wake_handle.clone();
                        let svc_run = Arc::clone(&svc);
                        svc.engine.runtime_handle().spawn(async move {
                            let ev = match crate::dev_keys::remove_dev_key_async(&svc_run, n).await {
                                Ok(()) => SwapAsyncEvent::DevKeyRemoved,
                                Err(err) => SwapAsyncEvent::DevKeyActionFailed(err),
                            };
                            let _ = tx.send(ev);
                            if let Some(w) = wake {
                                w.wake();
                            }
                        });
                    }
                    DevKeysPendingAction::RemoveLegacyStub(id) => {
                        match crate::dev_keys::remove_legacy_stub_dev_key(&svc, &id) {
                            Ok(()) => {
                                self.dev_keys.action_machine.send(AsyncActionEvent::Succeed);
                                self.toast = Some(ToastNotice {
                                    title: "Developer key removed".into(),
                                    body: None,
                                    tone: "success",
                                });
                            }
                            Err(err) => {
                                self.dev_keys.action_machine.send(AsyncActionEvent::Fail { error: err.clone() });
                                self.toast = Some(ToastNotice {
                                    title: "Developer key".into(),
                                    body: Some(err),
                                    tone: "error",
                                });
                            }
                        }
                    }
                }
                true
            }
        }
    }

    fn mark_dev_key_copied(&mut self, target: String) {
        self.dev_keys.copied_gen = self.dev_keys.copied_gen.wrapping_add(1);
        self.dev_keys.copied_target = Some(target);
        let gen = self.dev_keys.copied_gen;
        let tx = self.swap_async_tx.clone();
        let wake = self.wake_handle.clone();
        let _ = std::thread::Builder::new()
            .name("hc-devkey-copied".into())
            .spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(2));
                let _ = tx.send(SwapAsyncEvent::DevKeyCopiedClear(gen));
                if let Some(w) = wake {
                    w.wake();
                }
            });
    }

    fn spawn_refresh_dev_wallet(&self, n: u32) {
        let Some(svc) = self.services.clone() else {
            return;
        };
        let tx = self.swap_async_tx.clone();
        let wake = self.wake_handle.clone();
        let svc_run = Arc::clone(&svc);
        svc.engine.runtime_handle().spawn(async move {
            let ev = match crate::dev_keys::refresh_dev_wallet_async(&svc_run, n).await {
                Ok(_) => SwapAsyncEvent::DevKeyRefreshed,
                Err(_) => SwapAsyncEvent::DevKeyRefreshed,
            };
            let _ = tx.send(ev);
            if let Some(w) = wake {
                w.wake();
            }
        });
    }

    fn spawn_refresh_all_dev_wallets(&self) {
        let Some(ref svc) = self.services else {
            return;
        };
        for key in crate::dev_keys::list_dev_keys(svc) {
            if key.wallet.is_some() && key.public_key.is_some() && key.legacy_stub.is_none() {
                self.spawn_refresh_dev_wallet(key.n);
            }
        }
    }
}

impl Drop for HandCashTreeApp {
    fn drop(&mut self) {
        self.watcher_stop
            .store(true, std::sync::atomic::Ordering::Release);
    }
}

impl AeonTreeApp for HandCashTreeApp {
    fn init(&mut self, ctx: &mut TreeAppContext<'_>) {
        self.wake_handle = Some(ctx.wake_handle());
        self.ensure_patch_watcher();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            if let Some(mut rx) = self.startup_rx.clone() {
                let wake = ctx.wake_handle();
                handle.spawn(async move {
                    while rx.changed().await.is_ok() {
                        wake.wake();
                        if matches!(
                            *rx.borrow(),
                            StartupPhase::Ready(_) | StartupPhase::Failed(_)
                        ) {
                            break;
                        }
                    }
                });
            }
            let stop_perm = Arc::clone(&self.watcher_stop);
            let perm_wake = ctx.wake_handle();
            let mut perm_rx = subscribe_permissions();
            handle.spawn(async move {
                loop {
                    if stop_perm.load(std::sync::atomic::Ordering::Acquire) {
                        break;
                    }
                    if perm_rx.changed().await.is_err() {
                        break;
                    }
                    if stop_perm.load(std::sync::atomic::Ordering::Acquire) {
                        break;
                    }
                    perm_wake.wake();
                }
            });
        }
    }

    fn view(&mut self, builder: &mut TreeBuilder<'_>, root: NodeId) {
        self.actions.clear();
        self.pending_permission = current_pending_permission();
        if let Some(ref modal) = self.pending_permission {
            self.permission_draft
                .sync_for_modal(modal, self.services.as_deref());
        }
        let resolved = read_resolved_theme().with_preference(self.appearance);
        let theme_override = cached_theme_override_css(&resolved);
        builder.style_sheet(root, HANDCASH_AEON_CSS.as_str());
        builder.style_sheet(root, SCOPED_SHEETS.as_str());
        builder.style_sheet(root, theme_override.as_ref());

        let logo = brand_logo_image();
        let bootstrap_snap = self.bootstrap.snapshot().clone();
        let app_state = *self.app_machine.state();

        builder
            .div(root)
            .class(ROOT_CLASSES)
            .flag("data-hc")
            .attr("data-aeon-theme", "handcash")
            .attr("data-aeon-mode", resolved.mode.as_str())
            .attr("data-aeon-platform", PLATFORM)
            .inline_style("height:100vh;")
            .children(|b, hc_root| {
                match bootstrap_snap.value {
                    BootstrapState::Loading | BootstrapState::Failed => {
                        project_bootstrap(b, hc_root, &bootstrap_snap, logo, &mut self.actions);
                    }
                    BootstrapState::Ready => {
                        if let (Some(ref svc), Some(ref profile)) = (&self.services, &self.session) {
                            project_dashboard(
                                b,
                                hc_root,
                                DashboardViewModel {
                                    services: svc,
                                    profile,
                                    snap: &self.snap,
                                    fx: &self.fx,
                                    app_state,
                                    nav_section: self.nav_section,
                                    nav_child: &self.nav_child,
                                    currency: self.currency,
                                    selected_coin: self.selected_coin,
                                    fiat_code: self.fiat_code,
                                    appearance: self.appearance,
                                    send_draft: &self.send_draft,
                                    identity_handle: &self.identity_handle,
                                    swap: &self.swap,
                                    collectables: &self.collectables,
                                    messages: &self.messages,
                                    legacy_import: &self.legacy_import,
                                    devices: &self.devices,
                                    dev_keys: &self.dev_keys,
                                    settings_sub: &self.settings_sub,
                                    toast: &self.toast,
                                    notes_cache: &self.notes_cache,
                                    pending_delete_note_id: &self.pending_delete_note_id,
                                    logo,
                                },
                                &mut self.actions,
                            );
                        } else {
                            let has_vault = self
                                .services
                                .as_ref()
                                .is_some_and(|s| s.load_vault_record().is_some());
                            project_auth(
                                b,
                                hc_root,
                                &self.auth_form,
                                has_vault,
                                &self.scan_phase,
                                self.unlock_machine.snapshot(),
                                self.onboard_flow.snapshot(),
                                self.history_recovery.snapshot(),
                                logo,
                                &mut self.actions,
                            );
                        }
                    }
                }
                if let Some(ref modal) = self.pending_permission {
                    let connect_identity = matches!(modal, PendingPermissionModal::Connect(_))
                        .then(|| {
                            self.services
                                .as_deref()
                                .and_then(crate::ui_helpers::resolve_connect_identity)
                        })
                        .flatten();
                    project_permission_modal(
                        b,
                        hc_root,
                        modal,
                        &self.permission_draft,
                        connect_identity.as_ref(),
                        &mut self.actions,
                    );
                }
            });
    }

    fn on_event(&mut self, event: NativeEvent, _ctx: &mut TreeAppContext<'_>) -> EventResponse {
        let now = crate::state::now_ms() as u64;
        match event {
            NativeEvent::WindowFocused(focused) => {
                if self.on_window_focus_at(focused, now) {
                    EventResponse::rebuild()
                } else {
                    EventResponse::ignored()
                }
            }
            NativeEvent::Suspended => {
                if self.on_mobile_suspended_at(now) {
                    EventResponse::rebuild()
                } else {
                    EventResponse::ignored()
                }
            }
            NativeEvent::Resumed => {
                if self.on_mobile_resumed_at(now) {
                    EventResponse::rebuild()
                } else {
                    EventResponse::ignored()
                }
            }
            NativeEvent::Wake => {
                let mut changed = self.check_auto_lock_at(now);
                if self.sync_from_startup_rx() {
                    changed = true;
                }
                if self.sync_scan_login_phase() {
                    changed = true;
                }
                if self.drain_swap_async_events() {
                    changed = true;
                }
                let next_perm = current_pending_permission();
                if next_perm != self.pending_permission {
                    self.pending_permission = next_perm;
                    changed = true;
                }
                if self.drain_snapshot_reads() {
                    changed = true;
                }
                if changed {
                    EventResponse::rebuild()
                } else {
                    EventResponse::ignored()
                }
            }
            NativeEvent::Click {
                target, ancestors, ..
            } => {
                if self.check_auto_lock_at(now) {
                    return EventResponse::rebuild();
                }
                self.auto_lock.record_activity(now);
                let hit = std::iter::once(target)
                    .chain(ancestors)
                    .find_map(|id| self.actions.clicks.get(&id).cloned());
                if let Some(action) = hit {
                    if self.apply_action(action) {
                        return EventResponse::rebuild();
                    }
                }
                EventResponse::ignored()
            }
            NativeEvent::Input { target, value } => {
                if self.check_auto_lock_at(now) {
                    return EventResponse::rebuild();
                }
                self.auto_lock.record_activity(now);
                if let Some(field) = self.actions.inputs.get(&target).copied() {
                    match field {
                        InputField::AuthHandle => self.auth_form.handle = value,
                        InputField::AuthPassword => self.auth_form.password = value,
                        InputField::AuthMnemonic => {
                            self.auth_form.mnemonic = value;
                            self.auth_form.brc140_preview = None;
                        }
                        InputField::OnboardProtectPassword => {
                            self.auth_form.protect_password = value;
                        }
                        InputField::OnboardProtectConfirm => {
                            self.auth_form.protect_confirm = value;
                        }
                        InputField::HistoryLegacyPassword => {
                            self.auth_form.history_legacy_password = value;
                        }
                        InputField::SendRecipient => {
                            self.send_draft.recipient = value.clone();
                            self.send_draft.status = None;
                            self.send_draft.machine.send(handcash_machines::send::SendEvent::Edit(
                                handcash_machines::send::SendEdit {
                                    to: Some(value),
                                    ..Default::default()
                                },
                            ));
                        }
                        InputField::SendAmount => {
                            self.send_draft.amount_sats = value.clone();
                            self.send_draft.status = None;
                            self.send_draft.machine.send(handcash_machines::send::SendEvent::Edit(
                                handcash_machines::send::SendEdit {
                                    amount: Some(value),
                                    ..Default::default()
                                },
                            ));
                        }
                        InputField::PermAutoPayMaxUsd => {
                            self.permission_draft.auto_pay_max_usd = value;
                        }
                        InputField::PermAutoPayHours => {
                            self.permission_draft.auto_pay_window_hours = value;
                        }
                        InputField::CollectSearch => self.collectables.search = value,
                        InputField::CollectSendRecipient => {
                            self.collectables.send_recipient = value;
                        }
                        InputField::CollectBurnConfirm => {
                            self.collectables.burn_confirm = value;
                        }
                        InputField::BntRecipient => self.collectables.bnt_recipient = value,
                        InputField::BntAmount => self.collectables.bnt_amount = value,
                        InputField::SwapAmount => {
                            self.swap.amount = value;
                            self.swap.clear_quote();
                        }
                        InputField::SwapTakeAmount => {
                            self.swap.take_offer_amount = value;
                        }
                        InputField::ChatDraft => self.messages.draft = value,
                        InputField::ImportPrimary => self.legacy_import.primary = value,
                        InputField::ImportSecondary => self.legacy_import.secondary = value,
                        InputField::ImportLabel => self.legacy_import.label = value,
                        InputField::ImportItemSearch => {
                            self.legacy_import.item_search = value;
                            self.legacy_import.item_page = 0;
                        }
                        InputField::DevicePairJson => self.devices.pair_input = value,
                        InputField::BackupRevealPassword => {
                            self.settings_sub.reveal_password_draft = value;
                            self.settings_sub.reveal_error = None;
                        }
                        InputField::HistoryBackupUrl => {
                            self.settings_sub.history_url_draft = value;
                        }
                        InputField::RecoverTxId => self.settings_sub.recover_tx_input = value,
                        InputField::WipeConfirm => self.settings_sub.wipe_confirm_input = value,
                        InputField::BuyHandle => {
                            self.identity_handle.input = value.clone();
                            self.identity_handle.error = None;
                            self.spawn_handle_card_preview(&value);
                            return EventResponse::rebuild();
                        }
                        InputField::SolanaRpcUrl => {
                            self.settings_sub.solana_rpc_draft = value;
                            self.settings_sub.solana_rpc_status = None;
                        }
                        InputField::ServiceWalletStorage => {
                            self.settings_sub.service_wallet_storage_draft = value;
                            self.settings_sub.service_status = None;
                        }
                        InputField::ServiceMessagebox => {
                            self.settings_sub.service_messagebox_draft = value;
                            self.settings_sub.service_status = None;
                        }
                        InputField::ServiceOverlay => {
                            self.settings_sub.service_overlay_draft = value;
                            self.settings_sub.service_status = None;
                        }
                        InputField::SettingsDeviceAuthPassword => {
                            self.settings_sub.device_auth_password_draft = value;
                            self.settings_sub.device_auth_status = None;
                        }
                        InputField::DevKeyLabel => {
                            self.dev_keys.rename_draft = value;
                        }
                    }
                }
                EventResponse::ignored()
            }
            NativeEvent::Submit { target, .. } => {
                if self.check_auto_lock_at(now) {
                    return EventResponse::rebuild();
                }
                self.auto_lock.record_activity(now);
                if let Some(action) = self.actions.submits.get(&target).cloned() {
                    if self.apply_action(action) {
                        return EventResponse::rebuild();
                    }
                }
                EventResponse::ignored()
            }
            NativeEvent::KeyDown { key, .. } if key == Key::Escape => {
                if self.check_auto_lock_at(now) {
                    return EventResponse::rebuild();
                }
                self.auto_lock.record_activity(now);
                if let Some(ref modal) = self.pending_permission {
                    let id = match modal {
                        PendingPermissionModal::Connect(v) => v.id,
                        PendingPermissionModal::Action(v) => v.id,
                    };
                    let _ = resolve_pending_permission(id, false);
                    self.pending_permission = current_pending_permission();
                    return EventResponse::rebuild().with_prevent_default();
                }
                if self.nav_child == Some(NavChild::DevKeys)
                    && self.dev_keys.renaming_target.is_some()
                {
                    self.dev_keys.renaming_target = None;
                    self.dev_keys.rename_draft.clear();
                    return EventResponse::rebuild().with_prevent_default();
                }
                if self.nav_child == Some(NavChild::DevKeys)
                    && matches!(
                        self.dev_keys.action_machine.state(),
                        handcash_machines::async_action::AsyncActionState::Confirming
                    )
                {
                    self.dev_keys.pending_action = None;
                    self.dev_keys.action_machine.send(AsyncActionEvent::Cancel);
                    return EventResponse::rebuild().with_prevent_default();
                }
                if self.nav_child.is_some() {
                    self.settings_sub.clear_reveal();
                    self.dev_keys.clear_ephemeral();
                    self.nav_child = None;
                    return EventResponse::rebuild().with_prevent_default();
                }
                EventResponse::ignored()
            }
            NativeEvent::PointerDown {
                target, button, x, y,
            } => {
                if self.check_auto_lock_at(now) {
                    return EventResponse::rebuild();
                }
                self.auto_lock.record_activity(now);
                if matches!(button, aeon_native::PointerButton::Primary)
                    && target.is_some_and(|t| self.actions.is_orbit_node(t))
                {
                    let is_double_click = self
                        .identity_handle
                        .preview_last_click_ms
                        .is_some_and(|prev| now.saturating_sub(prev) <= 340);
                    self.identity_handle.preview_last_click_ms = Some(now);
                    if is_double_click {
                        self.identity_handle.preview_last_click_ms = None;
                        self.apply_action(TreeAction::ResetHandleCardPreview);
                        return EventResponse::rebuild().with_prevent_default();
                    }
                    self.identity_handle.preview_dragging = true;
                    self.identity_handle.preview_drag_last_xy = Some((x, y));
                    return EventResponse::rebuild().with_prevent_default();
                }
                EventResponse::ignored()
            }
            NativeEvent::PointerMove { x, y, .. } => {
                if self.identity_handle.preview_dragging {
                    if let Some((lx, ly)) = self.identity_handle.preview_drag_last_xy {
                        let dx = x - lx;
                        let dy = y - ly;
                        if dx.abs() > 0.25 || dy.abs() > 0.25 {
                            self.identity_handle.preview_drag_last_xy = Some((x, y));
                            self.identity_handle.preview_yaw_deg =
                                (self.identity_handle.preview_yaw_deg + dx * 0.72).rem_euclid(360.0);
                            self.identity_handle.preview_pitch_deg =
                                crate::handle_card_3d::clamp_orbit_pitch(
                                    self.identity_handle.preview_pitch_deg + dy * 0.55,
                                );
                            self.rerender_handle_card_preview();
                            return EventResponse::rebuild().with_prevent_default();
                        }
                    } else {
                        self.identity_handle.preview_drag_last_xy = Some((x, y));
                    }
                }
                EventResponse::ignored()
            }
            NativeEvent::PointerUp { .. } => {
                if self.identity_handle.preview_dragging {
                    self.identity_handle.preview_dragging = false;
                    self.identity_handle.preview_drag_last_xy = None;
                    return EventResponse::rebuild();
                }
                EventResponse::ignored()
            }
            NativeEvent::Wheel { target, dy, .. } => {
                if self.check_auto_lock_at(now) {
                    return EventResponse::rebuild();
                }
                self.auto_lock.record_activity(now);
                if self.actions.is_orbit_node(target) && dy.abs() > 0.01 {
                    let step = (-dy * 0.0018).clamp(-0.18, 0.18);
                    self.identity_handle.preview_zoom =
                        crate::handle_card_3d::clamp_orbit_zoom(self.identity_handle.preview_zoom * (1.0 + step));
                    self.rerender_handle_card_preview();
                    return EventResponse::rebuild().with_prevent_default();
                }
                EventResponse::ignored()
            }
            NativeEvent::KeyDown { .. } => {
                if self.check_auto_lock_at(now) {
                    EventResponse::rebuild()
                } else {
                    self.auto_lock.record_activity(now);
                    EventResponse::ignored()
                }
            }
            _ => EventResponse::ignored(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machines::SettingSubpage;
    use aeon_native::AeonTreeHost;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("hc-tree-ui-{tag}-{nanos}"))
    }

    #[test]
    fn drain_snapshot_reads_adopts_only_changed_snapshots() {
        let (_phase_tx, phase_rx) =
            tokio::sync::watch::channel(StartupPhase::Failed("test".to_string()));
        let mut app = HandCashTreeApp::from_startup_rx(phase_rx);
        assert!(!app.drain_snapshot_reads(), "no background reads queued yet");

        let mut next = app.snap.clone();
        next.bridge_online = !next.bridge_online;
        app.snap_async_tx.send(next.clone()).unwrap();
        assert!(app.drain_snapshot_reads(), "a changed snapshot is adopted");
        assert_eq!(app.snap, next);

        app.snap_async_tx.send(next.clone()).unwrap();
        assert!(
            !app.drain_snapshot_reads(),
            "an identical snapshot does not force a rebuild"
        );
    }

    fn node_has_exact_text(host: &AeonTreeHost<HandCashTreeApp>, id: NodeId, label: &str) -> bool {
        let Some(node) = host.session.tree.get(id) else {
            return false;
        };
        match &node.kind {
            aeon_native::NodeKind::Text { content } => content == label,
            _ => node
                .children
                .iter()
                .any(|&cid| node_has_exact_text(host, cid, label)),
        }
    }

    fn find_button_by_text(host: &AeonTreeHost<HandCashTreeApp>, label: &str) -> NodeId {
        host.session
            .tree
            .nodes
            .iter()
            .flatten()
            .find(|n| {
                matches!(&n.kind, aeon_native::NodeKind::Element { tag } if tag == "button")
                    && node_has_exact_text(host, n.id, label)
            })
            .map(|n| n.id)
            .unwrap_or_else(|| panic!("button `{label}` not found in AeonTree"))
    }

    fn find_last_button_by_text(host: &AeonTreeHost<HandCashTreeApp>, label: &str) -> NodeId {
        host.session
            .tree
            .nodes
            .iter()
            .flatten()
            .rev()
            .find(|n| {
                matches!(&n.kind, aeon_native::NodeKind::Element { tag } if tag == "button")
                    && node_has_exact_text(host, n.id, label)
            })
            .map(|n| n.id)
            .unwrap_or_else(|| panic!("button `{label}` not found in AeonTree"))
    }

    static UI_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn find_input_by_label(host: &AeonTreeHost<HandCashTreeApp>, aria_label: &str) -> NodeId {
        host.session
            .tree
            .nodes
            .iter()
            .flatten()
            .find(|n| n.attr("aria-label") == Some(aria_label))
            .map(|n| n.id)
            .unwrap_or_else(|| panic!("input `{aria_label}` not found in AeonTree"))
    }

    fn tree_contains_text(host: &AeonTreeHost<HandCashTreeApp>, needle: &str) -> bool {
        host.session.tree.nodes.iter().flatten().any(|n| {
            if let Some(pid) = n.parent {
                if matches!(
                    host.session.tree.get(pid).map(|p| &p.kind),
                    Some(aeon_native::NodeKind::Element { tag }) if tag == "style"
                ) {
                    return false;
                }
            }
            matches!(&n.kind, aeon_native::NodeKind::Text { content } if content.contains(needle))
        })
    }

    fn click_node(host: &mut AeonTreeHost<HandCashTreeApp>, id: NodeId) {
        let vh = host.session.viewport_height;
        for _ in 0..24 {
            let rect = host
                .session
                .layout
                .nodes
                .get(&id)
                .unwrap_or_else(|| panic!("node {id:?} missing from computed layout"))
                .abs_rect;
            let cx = rect.x + rect.width * 0.5;
            let cy = rect.y + rect.height * 0.5;
            if rect.y >= 0.0
                && rect.y + rect.height <= vh + 1.0
                && host
                    .session
                    .hit_test(cx, cy)
                    .is_some_and(|hit| host.session.tree.ancestors(hit).contains(&id))
            {
                break;
            }
            let Some(scroller) = host
                .session
                .tree
                .ancestors(id)
                .into_iter()
                .find(|&anc| {
                    host.session
                        .tree
                        .get(anc)
                        .is_some_and(|n| n.scroll.max_scroll_y() > 0.0)
                })
            else {
                break;
            };
            let bounds = host.session.layout.nodes.get(&scroller).unwrap().abs_rect;
            let scroll_y = (bounds.y.max(0.0) + (bounds.y + bounds.height).min(vh)) * 0.5;
            let dy = if cy < scroll_y { 120.0 } else { -120.0 };
            if !host.session.dispatch_wheel(bounds.x + bounds.width * 0.5, scroll_y, 0.0, dy).0 {
                break;
            }
        }
        let rect = host
            .session
            .layout
            .nodes
            .get(&id)
            .unwrap_or_else(|| panic!("node {id:?} missing from computed layout"))
            .abs_rect;
        let cx = rect.x + rect.width * 0.5;
        let cy = rect.y + rect.height * 0.5;
        assert!(rect.width > 0.0 && rect.height > 0.0, "node {id:?} has zero layout rect {rect:?}");
        host.click(cx, cy);
    }

    fn type_into(host: &mut AeonTreeHost<HandCashTreeApp>, id: NodeId, text: &str) {
        click_node(host, id);
        for ch in text.chars() {
            let s = ch.to_string();
            host.key_down(
                Key::Character(s.clone()),
                aeon_native::Code::Unidentified,
                Some(&s),
                false,
            );
        }
    }

    #[test]
    fn bootstrap_machine_projects_loading_error_and_ready_without_virtual_dom() {
        let (tx, rx) = tokio::sync::watch::channel(StartupPhase::Loading {
            label: "Opening wallet storage…",
            step: 1,
            total: 3,
        });
        let mut host = AeonTreeHost::new(HandCashTreeApp::from_startup_rx(rx), 1120.0, 760.0);
        assert_eq!(host.app.bootstrap_state(), BootstrapState::Loading);
        assert!(tree_contains_text(&host, "Opening wallet storage…"));

        tx.send(StartupPhase::Failed("disk full".into())).unwrap();
        host.wake();
        assert_eq!(host.app.bootstrap_state(), BootstrapState::Failed);
        assert!(tree_contains_text(&host, "disk full"));

        let retry = find_button_by_text(&host, "Retry");
        click_node(&mut host, retry);
        assert_eq!(host.app.bootstrap_state(), BootstrapState::Loading);
    }

    #[test]
    fn onboarding_screens_project_labels_grid_tabs_unlock_progress_and_clean_copy() {
        let _perm_lock = crate::brc100_native::lock_pending_permissions_for_test();
        let _guard = UI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::brc100_native::cancel_all_pending_permissions();
        let dir = temp_dir("onboarding-rsi-unit");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let mut host = AeonTreeHost::new(HandCashTreeApp::with_services(svc), 1120.0, 760.0);

        // Welcome screen has no internal renderer jargon.
        assert!(!tree_contains_text(&host, "Aeon Native"));
        assert!(tree_contains_text(&host, "Your keys stay on this device."));

        // Restore screen defaults to Key slices (recommended) and has role=tablist switcher (Key slices / Phrase / Key), RestoreRole radiogroup, and 2 visible labels.
        let restore_btn = find_button_by_text(&host, "Log in with key slices or mnemonic");
        click_node(&mut host, restore_btn);
        assert!(host.session.tree.nodes.iter().flatten().any(|n| n.attr("role") == Some("tablist")));
        assert!(host.session.tree.nodes.iter().flatten().any(|n| n.attr("role") == Some("radiogroup")));
        assert_eq!(
            host.session.tree.nodes.iter().flatten().filter(|n| n.tag() == Some("label")).count(),
            2
        );
        assert!(tree_contains_text(&host, "BRC-140 key slices"));
        let phrase_tab = find_button_by_text(&host, "Phrase");
        click_node(&mut host, phrase_tab);
        assert!(tree_contains_text(&host, "Recovery phrase"));
        let key_tab = find_button_by_text(&host, "Key");
        click_node(&mut host, key_tab);
        assert!(tree_contains_text(&host, "Emergency root key"));

        // Backup screen defaults to recommended Key slices and still offers structured 24-word .recovery-phrase-grid.
        let valid_24 = "void come effort suffer camp survey warrior heavy shoot primary clutch crush open amazing screen patrol group space point ten exist slush involve unfold";
        assert!(handcash_primitives::keys::parse_mnemonic(valid_24).is_ok());
        host.app.seed_onboarding_rsi(OnboardingRsiSeed {
            mode: Some(AuthFormMode::Create),
            pending_backup_phrase: Some(valid_24.into()),
            force_locked: true,
            ..Default::default()
        });
        host.rebuild_view();
        assert!(tree_contains_text(&host, "Recommended"));
        assert_eq!(
            host.session.tree.nodes.iter().flatten().filter(|n| n.attr("class") == Some("key-slice-card")).count(),
            3
        );
        let phrase_backup_tab = find_button_by_text(&host, "24-word phrase");
        click_node(&mut host, phrase_backup_tab);
        assert!(host.session.tree.nodes.iter().flatten().any(|n| n.attr("class").is_some_and(|c| c.contains("recovery-phrase-grid"))));
        assert_eq!(
            host.session.tree.nodes.iter().flatten().filter(|n| n.attr("class") == Some("recovery-phrase-word")).count(),
            24
        );

        // 4 services configured screen.
        host.app.seed_onboarding_rsi(OnboardingRsiSeed {
            onboard_step: Some((OnboardRoute::Create, OnboardStep::Services)),
            force_locked: true,
            ..Default::default()
        });
        host.rebuild_view();
        assert!(tree_contains_text(&host, "4 services configured"));
        assert_eq!(
            host.session.tree.nodes.iter().flatten().filter(|n| n.attr("class") == Some("onboard-service-row")).count(),
            4
        );

        // Backup options screen defaults to HandCash Recommended and shows warning on LocalOnly.
        host.app.seed_onboarding_rsi(OnboardingRsiSeed {
            onboard_step: Some((OnboardRoute::Create, OnboardStep::BackupOptions)),
            backup_option: Some(OnboardBackupMode::HandCash),
            force_locked: true,
            ..Default::default()
        });
        host.rebuild_view();
        assert!(tree_contains_text(&host, "Recommended"));
        assert!(tree_contains_text(&host, "HandCash encrypted backup"));

        // UnlockMachine awaitingDevice progress projection & fallback.
        host.app.seed_onboarding_rsi(OnboardingRsiSeed {
            mode: Some(AuthFormMode::Unlock),
            unlock_awaiting_device: true,
            force_locked: true,
            ..Default::default()
        });
        host.app.auth_form.unlock_has_password = true;
        host.rebuild_view();
        assert!(host.session.tree.nodes.iter().flatten().any(|n| n.attr("data-aeon-scope") == Some("auth-shell") && n.attr("data-aeon-state") == Some("awaitingDevice")));
        assert!(host.session.tree.nodes.iter().flatten().any(|n| n.attr("role") == Some("progressbar")));
        let fallback = find_button_by_text(&host, "Use password instead");
        click_node(&mut host, fallback);
        assert!(tree_contains_text(&host, "Unlock wallet"));

        // QR ended state uses scan-ended.
        host.app.seed_onboarding_rsi(OnboardingRsiSeed {
            mode: Some(AuthFormMode::Signin),
            scan_phase: Some(ScanLoginPhase::Ended { reason: crate::scan_login::ScanLoginEndReason::Expired }),
            force_locked: true,
            ..Default::default()
        });
        host.rebuild_view();
        assert!(host.session.tree.nodes.iter().flatten().any(|n| n.attr("data-aeon-scope") == Some("auth-shell") && n.attr("data-aeon-state") == Some("scan-ended")));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pure_aeon_tree_create_dashboard_tabs_lock_and_masked_unlock() {
        let _perm_lock = crate::brc100_native::lock_pending_permissions_for_test();
        let _guard = UI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::brc100_native::cancel_all_pending_permissions();
        let dir = temp_dir("e2e");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let mut host = AeonTreeHost::new(HandCashTreeApp::with_services(svc), 1120.0, 760.0);

        assert!(tree_contains_text(&host, "Create new wallet"));
        let create_btn = find_button_by_text(&host, "Create new wallet");
        click_node(&mut host, create_btn);

        let handle_in = find_input_by_label(&host, "Wallet name");
        type_into(&mut host, handle_in, "alice");
        let submit = find_button_by_text(&host, "Create wallet");
        click_node(&mut host, submit);

        // Step 1: Save recovery backup defaults to Key slices (recommended) while offering 24-word phrase.
        assert!(tree_contains_text(&host, "Save recovery backup"));
        assert!(tree_contains_text(&host, "Recommended"));
        assert_eq!(
            host.session.tree.nodes.iter().flatten().filter(|n| n.attr("class") == Some("key-slice-card")).count(),
            3
        );
        let phrase_tab = find_button_by_text(&host, "24-word phrase");
        click_node(&mut host, phrase_tab);
        assert_eq!(
            host.session.tree.nodes.iter().flatten().filter(|n| n.attr("class") == Some("recovery-phrase-word")).count(),
            24
        );
        let defer_btn = find_button_by_text(&host, "Set up keys later");
        click_node(&mut host, defer_btn);

        // Step 2: 4 services configured.
        assert!(tree_contains_text(&host, "4 services configured"));
        let next_services = find_button_by_text(&host, "Continue");
        click_node(&mut host, next_services);

        // Step 3: Backup options (HandCash recommended).
        assert!(tree_contains_text(&host, "Backup options"));
        assert!(tree_contains_text(&host, "Recommended"));
        let next_backup = find_button_by_text(&host, "Continue");
        click_node(&mut host, next_backup);

        // Step 4: What do you want to accept?
        assert!(tree_contains_text(&host, "What do you want to accept?"));
        let next_accept = find_button_by_text(&host, "Continue");
        click_node(&mut host, next_accept);

        // Step 5: Show balances in (Fiat).
        assert!(tree_contains_text(&host, "Show balances in"));
        let next_fiat = find_button_by_text(&host, "Continue");
        click_node(&mut host, next_fiat);

        // Step 6: Protect this device -> choose Password and set supersecret123.
        assert!(tree_contains_text(&host, "Protect this device"));
        let pw_opt = host
            .session
            .tree
            .nodes
            .iter()
            .flatten()
            .find(|n| {
                n.attr("role") == Some("radio")
                    && node_has_exact_text(&host, n.id, "PasswordUnlock with a HandCash password you choose.")
            })
            .or_else(|| {
                host.session.tree.nodes.iter().flatten().find(|n| {
                    n.attr("role") == Some("radio")
                        && n.children.iter().any(|&c| {
                            host.session.tree.get(c).is_some_and(|ch| {
                                ch.children.iter().any(|&gc| node_has_exact_text(&host, gc, "Password"))
                            })
                        })
                })
            })
            .map(|n| n.id)
            .expect("Password protect radio option");
        click_node(&mut host, pw_opt);
        let pw_in = find_input_by_label(&host, "HandCash password");
        let cpw_in = find_input_by_label(&host, "Confirm password");
        assert_eq!(host.session.tree.get(pw_in).unwrap().attr("type"), Some("password"));
        type_into(&mut host, pw_in, "supersecret123");
        type_into(&mut host, cpw_in, "supersecret123");
        let finish_protect = find_button_by_text(&host, "Continue");
        click_node(&mut host, finish_protect);

        assert!(tree_contains_text(&host, "Your activity"));
        assert!(tree_contains_text(&host, "Bitcoin SV"));

        for (sec, expected) in [
            (NavSection::Apps, "Connected apps"),
            (NavSection::Collectables, "Collectables (0)"),
            (NavSection::Friends, "Friends"),
            (NavSection::Identity, "Handle: No handle claimed yet"),
            (NavSection::Settings, "Settings"),
            (NavSection::Activity, "Your activity"),
        ] {
            let tab = find_button_by_text(&host, sec.label());
            click_node(&mut host, tab);
            assert_eq!(host.app.nav_section(), sec);
            assert!(tree_contains_text(&host, expected), "missing `{expected}` on {sec:?}");
        }

        let recv = find_button_by_text(&host, "RECEIVE");
        click_node(&mut host, recv);
        assert!(tree_contains_text(&host, "Address:"));
        host.key_down(Key::Escape, aeon_native::Code::Escape, None, false);
        assert!(tree_contains_text(&host, "Your activity"));

        let lock = find_button_by_text(&host, "Lock");
        click_node(&mut host, lock);
        assert!(tree_contains_text(&host, "Unlock wallet"));
        let unlock_pw = find_input_by_label(&host, "Wallet password");
        assert_eq!(host.session.tree.get(unlock_pw).unwrap().attr("type"), Some("password"));
        type_into(&mut host, unlock_pw, "supersecret123");
        let unlock_btn = find_button_by_text(&host, "Unlock");
        click_node(&mut host, unlock_btn);
        assert!(tree_contains_text(&host, "Your activity"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn setup_unlocked_host(tag: &str) -> (std::path::PathBuf, Arc<AppServices>, AeonTreeHost<HandCashTreeApp>) {
        let dir = temp_dir(tag);
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let _ = svc.create_vault("alice", "supersecret123", "main").unwrap();
        let host = AeonTreeHost::new(HandCashTreeApp::with_services(svc.clone()), 1120.0, 760.0);
        (dir, svc, host)
    }

    #[test]
    fn pure_aeon_tree_brc100_permission_modals_connect_and_action() {
        let _perm_lock = crate::brc100_native::lock_pending_permissions_for_test();
        let _guard = UI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::brc100_native::cancel_all_pending_permissions();
        let (dir, svc, mut host) = setup_unlocked_host("perms");

        // 1. Connect permission modal + duration change + Approve
        crate::brc100_native::enqueue_demo_permission(PendingPermissionModal::Connect(
            crate::ui_helpers::PendingPromptView {
                id: 9101,
                kind: "connect".into(),
                origin: "https://demo.app".into(),
                app_name: "Demo App".into(),
                method: "connect".into(),
                title: "Connect".into(),
                summary: "Demo wants to connect".into(),
                details: vec!["Read public key".into()],
                grant_duration: "session".into(),
                amount_primary: None,
                amount_secondary: None,
                amount_label: None,
                amount_note: None,
                item_outpoint: None,
                token_id: None,
                item_name: None,
                item_image_url: None,
                preview_kind: None,
                monthly_cap: None,
                signing_required: false,
            },
        ));
        host.wake();
        assert!(tree_contains_text(&host, "Connect to Demo App"));
        assert!(tree_contains_text(&host, "Origin: https://demo.app"));
        let connect_btn = find_last_button_by_text(&host, "Connect");
        click_node(&mut host, connect_btn);
        assert!(!tree_contains_text(&host, "Connect to Demo App"));

        // 2. Action permission modal + Auto-pay toggle + Approve persists auto-pay
        crate::brc100_native::enqueue_demo_permission(PendingPermissionModal::Action(
            crate::ui_helpers::PendingPromptView {
                id: 9102,
                kind: "action".into(),
                origin: "https://pay.app".into(),
                app_name: "Pay App".into(),
                method: "createAction".into(),
                title: "Payment".into(),
                summary: "Pay 500 sats".into(),
                details: vec!["Recipient: $bob".into()],
                grant_duration: String::new(),
                amount_primary: Some("$0.05".into()),
                amount_secondary: Some("500 sats".into()),
                amount_label: Some("Total".into()),
                amount_note: None,
                item_outpoint: None,
                token_id: None,
                item_name: None,
                item_image_url: None,
                preview_kind: None,
                monthly_cap: None,
                signing_required: true,
            },
        ));
        host.wake();
        assert!(tree_contains_text(&host, "Payment request"));
        assert!(tree_contains_text(&host, "$0.05"));
        let ap_btn = find_button_by_text(&host, "[ ] Auto-pay from Pay App");
        click_node(&mut host, ap_btn);
        let approve_btn = find_button_by_text(&host, "Approve");
        click_node(&mut host, approve_btn);
        assert!(!tree_contains_text(&host, "Payment request"));
        assert!(svc.get_auto_pay_settings("https://pay.app").is_some_and(|a| a.enabled));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pure_aeon_tree_swaps_collectables_bnt_messages_import_devices_and_settings() {
        let _perm_lock = crate::brc100_native::lock_pending_permissions_for_test();
        let _guard = UI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::brc100_native::cancel_all_pending_permissions();
        let (dir, svc, mut host) = setup_unlocked_host("deep");

        // --- Swaps ---
        let swap_btn = find_button_by_text(&host, "SWAP");
        click_node(&mut host, swap_btn);
        assert!(tree_contains_text(&host, "Swap coins"));
        let flip = find_button_by_text(&host, "Flip pair");
        click_node(&mut host, flip);
        let swap_in = find_input_by_label(&host, "Swap amount");
        type_into(&mut host, swap_in, "0.25");
        // Seed a fresh ranked quote matching the current request (HC-S39-01) then click Review swap.
        assert!(tree_contains_text(&host, "Get price"));
        let now = crate::state::now_ms();
        host.app.swap.quoted_request = Some((crate::machines::MarketCoin::Ltc, crate::machines::MarketCoin::Bsv, 25_000_000));
        host.app.swap.quoted_at_ms = Some(now);
        host.app.swap.ranked_routes = vec![crate::swap_service::RankedSwapRoute::Exolix {
            quote: crate::swap_service::ExolixQuote {
                from: crate::machines::MarketCoin::Ltc,
                to: crate::machines::MarketCoin::Bsv,
                pay: 25_000_000,
                receive: 50_000_000,
                min: 1_000_000,
                max: 1_000_000_000,
                fetched_at_ms: now,
                provider: "exolix".into(),
                rate_id: None,
            },
            pay: 25_000_000,
            receive: 50_000_000,
            net: 50_000_000,
        }];
        host.rebuild_view();
        let rev_swap = find_button_by_text(&host, "Review swap");
        click_node(&mut host, rev_swap);
        assert!(host.app.swap.reviewing);
        assert!(tree_contains_text(&host, "Confirm swap"));
        svc.set_lab_enabled(LabFeature::P2pAtomicSwaps, true);
        host.rebuild_view();
        let offers_btn = find_button_by_text(&host, "Offers book");
        click_node(&mut host, offers_btn);
        assert!(tree_contains_text(&host, "Swap offers book"));
        let back = find_button_by_text(&host, "Back");
        click_node(&mut host, back);

        // --- Collectables multi-select / send / burn + BNT ---
        let mut snap = host.app.snap.clone();
        snap.items = Arc::new(vec![
            handcash_storage::ItemCardRow {
                outpoint: "aa.0".into(),
                origin_outpoint: "aa.0".into(),
                basket: "1sat".into(),
                name: "Alpha Sword".into(),
                mime: "image/png".into(),
                authenticity_status: "brc150".into(),
                authenticity_reason: None,
                verified_at_ms: Some(1),
                issuer_key: None,
                art_blob_hash: None,
                sort_key: 1,
            },
            handcash_storage::ItemCardRow {
                outpoint: "bb.0".into(),
                origin_outpoint: "bb.0".into(),
                basket: "1sat".into(),
                name: "Beta Shield".into(),
                mime: "image/png".into(),
                authenticity_status: "unproven".into(),
                authenticity_reason: None,
                verified_at_ms: None,
                issuer_key: None,
                art_blob_hash: None,
                sort_key: 2,
            },
        ]);
        snap.items_total = 2;
        host.app.snap = snap;
        let collect_tab = find_button_by_text(&host, "Collect");
        click_node(&mut host, collect_tab);
        assert!(tree_contains_text(&host, "Collectables (2)"));
        assert!(tree_contains_text(&host, "BNT Assets (0)"));
        let sel_btn = find_button_by_text(&host, "Select");
        click_node(&mut host, sel_btn);
        let item_a = find_button_by_text(&host, "[ ] Alpha Sword (proven)");
        click_node(&mut host, item_a);
        assert!(tree_contains_text(&host, "1 selected"));
        let send_sel = find_button_by_text(&host, "Send selected");
        click_node(&mut host, send_sel);
        let rec_in = find_input_by_label(&host, "Collectable recipient");
        type_into(&mut host, rec_in, "$bob");
        let rev_item = find_button_by_text(&host, "Review item send");
        click_node(&mut host, rev_item);
        assert!(tree_contains_text(&host, "Ready to send 1 item(s) to $bob"));
        let back2 = find_button_by_text(&host, "Back");
        click_node(&mut host, back2);
        let burn_sel = find_button_by_text(&host, "Burn selected");
        click_node(&mut host, burn_sel);
        let burn_in = find_input_by_label(&host, "Confirm burn");
        type_into(&mut host, burn_in, "BURN");
        let conf_burn = find_button_by_text(&host, "Confirm burn");
        click_node(&mut host, conf_burn);
        assert!(tree_contains_text(&host, "Burn of 1 item(s) verified"));

        // --- P2P Messages (gated behind LabFeature::P2pChatCalls) ---
        let friend = svc
            .add_friend(&format!("02{}", "11".repeat(32)), Some("Bob"))
            .unwrap();
        let friends_tab = find_button_by_text(&host, "Friends");
        click_node(&mut host, friends_tab);
        assert!(!tree_contains_text(&host, "Messages"));
        svc.set_lab_enabled(LabFeature::P2pChatCalls, true);
        host.rebuild_view();
        let msg_btn = find_button_by_text(&host, "Message");
        click_node(&mut host, msg_btn);
        assert!(tree_contains_text(&host, "P2P Messages"));
        let chat_in = find_input_by_label(&host, "Message text");
        type_into(&mut host, chat_in, "Hello from aeon-native!");
        let send_msg = find_button_by_text(&host, "Send message");
        click_node(&mut host, send_msg);
        assert!(tree_contains_text(&host, "You: Hello from aeon-native!"));
        assert_eq!(svc.list_chat_messages(&friend.id).len(), 1);

        // --- Settings subpages: Legacy Import, Devices, Labs, HistoryBackup, WalletHealth, About, Statecharts ---
        let settings_tab = find_button_by_text(&host, "Settings");
        click_node(&mut host, settings_tab);
        let import_btn = find_button_by_text(&host, "Import");
        click_node(&mut host, import_btn);
        assert!(tree_contains_text(&host, "Import legacy wallet"));
        let wif_btn = find_button_by_text(&host, "Private key");
        click_node(&mut host, wif_btn);
        let back3 = find_button_by_text(&host, "Back");
        click_node(&mut host, back3);

        let dev_btn = find_button_by_text(&host, "Device backup");
        click_node(&mut host, dev_btn);
        assert!(tree_contains_text(&host, "Devices & pairing"));
        let back4 = find_button_by_text(&host, "Back");
        click_node(&mut host, back4);

        let labs_btn = find_button_by_text(&host, "Labs");
        click_node(&mut host, labs_btn);
        let lab_sol = find_button_by_text(&host, "[ ] Solana dApp bridge");
        click_node(&mut host, lab_sol);
        assert!(svc.lab_enabled(LabFeature::Solana));
        let back5 = find_button_by_text(&host, "Back");
        click_node(&mut host, back5);

        let about_btn = find_button_by_text(&host, "HandCash");
        click_node(&mut host, about_btn);
        assert!(tree_contains_text(&host, "pure Rust AeonTree"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rust_ui_layout_overflow_carousel_activity_and_square_app_tiles_parity() {
        let _perm_lock = crate::brc100_native::lock_pending_permissions_for_test();
        let _guard = UI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::brc100_native::cancel_all_pending_permissions();
        let dir = temp_dir("parity5");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let _ = svc.create_vault("alice", "supersecret123", "main").unwrap();
        // Wide desktop window so .wallet-hero exceeds its 760px @container wrap breakpoint.
        let mut host = AeonTreeHost::new(HandCashTreeApp::with_services(svc.clone()), 1280.0, 760.0);

        // 1. Text boxes never overflow their container (Send screen with long text)
        let send_btn = find_button_by_text(&host, "SEND");
        click_node(&mut host, send_btn);
        let rec_in = find_input_by_label(&host, "Recipient");
        type_into(&mut host, rec_in, "02aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        let input_rect = host.session.layout.nodes.get(&rec_in).unwrap().abs_rect;
        let parent_id = host.session.tree.get(rec_in).unwrap().parent.unwrap();
        let parent_rect = host.session.layout.nodes.get(&parent_id).unwrap().abs_rect;
        assert!(
            input_rect.x >= parent_rect.x - 1.0
                && input_rect.x + input_rect.width <= parent_rect.x + parent_rect.width + 1.0,
            "input {input_rect:?} overflowed parent {parent_rect:?}"
        );
        let back = find_button_by_text(&host, "Back");
        click_node(&mut host, back);

        // 2. Side-by-side layout: wallet-hero-main places balance and wallet-actions horizontally
        let bal_id = host
            .session
            .tree
            .nodes
            .iter()
            .flatten()
            .find(|n| n.attr("class").is_some_and(|c| c.contains("balance-hero-btn")))
            .unwrap()
            .id;
        let acts_id = host
            .session
            .tree
            .nodes
            .iter()
            .flatten()
            .find(|n| n.attr("class").is_some_and(|c| c.contains("wallet-actions")))
            .unwrap()
            .id;
        let bal_r = host.session.layout.nodes.get(&bal_id).unwrap().abs_rect;
        let acts_r = host.session.layout.nodes.get(&acts_id).unwrap().abs_rect;
        assert!(
            acts_r.x > bal_r.x && (acts_r.y - bal_r.y).abs() < 40.0,
            "expected wallet-actions {acts_r:?} side-by-side with balance {bal_r:?}"
        );

        // 3 & 4. Text-overflow carousel behavior on overflowing status pill / activity title
        let carousel_node = host
            .session
            .tree
            .nodes
            .iter()
            .flatten()
            .find(|n| {
                n.attr("data-aeon-scope") == Some("text-overflow")
                    && n.attr("data-aeon-state") == Some("carousel")
            });
        assert!(
            carousel_node.is_some(),
            "expected overflowing text container to use [data-aeon-scope='text-overflow'][data-aeon-state='carousel']"
        );

        // 5. Square 72x72 app tiles in [data-aeon-scope='app-launcher']
        let _ = svc.save_connected_app(crate::state::ConnectedAppRecord {
            origin: "https://demo.app".into(),
            name: "Demo App".into(),
            connected_at: 1,
            accept_incoming_funds: None,
            expires_at: None,
            origin_bound_in_app: false,
        });
        let apps_tab = find_button_by_text(&host, NavSection::Apps.label());
        click_node(&mut host, apps_tab);
        let tile_id = host
            .session
            .tree
            .nodes
            .iter()
            .flatten()
            .find(|n| n.attr("data-aeon-part") == Some("tile"))
            .expect("app-launcher tile missing")
            .id;
        let tile_r = host.session.layout.nodes.get(&tile_id).unwrap().abs_rect;
        assert!(
            tile_r.width >= 70.0 && tile_r.height >= 70.0 && (tile_r.width - tile_r.height).abs() <= 2.0,
            "expected square app tile (~72x72), got {tile_r:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pure_aeon_tree_scan_login_qr_handshake_and_durable_unlock() {
        use base64::Engine as _;
        use handcash_primitives::encoding::encode_hex;
        use handcash_primitives::keys::{brc78_encrypt, SecretKeyBytes};

        let _perm_lock = crate::brc100_native::lock_pending_permissions_for_test();
        let _guard = UI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::brc100_native::cancel_all_pending_permissions();
        let dir = temp_dir("scan-login-tree");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        svc.brc100.set_device_peer_port(0);
        let mut host = AeonTreeHost::new(HandCashTreeApp::with_services(svc.clone()), 1120.0, 760.0);

        // 1. Click 'Sign in with QR' -> renders real QR image node & binds on-demand LAN listener.
        let qr_btn = find_button_by_text(&host, "Sign in with QR");
        click_node(&mut host, qr_btn);
        assert!(tree_contains_text(&host, "Scan to sign in"));
        let qr_img_node = host
            .session
            .tree
            .nodes
            .iter()
            .flatten()
            .find(|n| n.attr("alt") == Some("Sign-in QR code"));
        assert!(qr_img_node.is_some(), "expected real Sign-in QR code image node in AeonTree");
        assert!(svc.brc100.is_device_peer_online());

        let qr_text = match svc.scan_login.current_phase() {
            ScanLoginPhase::Scan { qr_text, .. } => qr_text,
            other => panic!("expected Scan phase, got {other:?}"),
        };
        let payload: crate::scan_login::ScanLoginPayload =
            serde_json::from_str(&qr_text).expect("valid ScanLoginPayload JSON");

        // 2. Approver hello -> UI shows 6-digit comparison code.
        let approver = SecretKeyBytes::random();
        let approver_ik = approver.public_key_hex().unwrap().to_ascii_lowercase();
        let hello_proof =
            crate::scan_login::scan_login_proof(&payload.secret, "hello", &approver_ik).unwrap();
        let r_hello = crate::scan_login::handle_scan_login_request(
            &svc,
            "POST",
            "/handcash-device/v1/scan-login/hello",
            &serde_json::json!({
                "approverKey": approver_ik,
                "label": "Test Phone",
                "proof": hello_proof,
            })
            .to_string(),
        );
        assert_eq!(r_hello.status, 200);
        host.wake();
        let shown_code = match svc.scan_login.current_phase() {
            ScanLoginPhase::ScanComparing { code, .. } => code,
            other => panic!("expected ScanComparing, got {other:?}"),
        };
        let formatted = crate::scan_login::format_comparison_code(&shown_code);
        assert!(tree_contains_text(&host, "Confirm pairing code"));
        assert!(tree_contains_text(&host, &formatted));

        // 3. Approver confirm with nonce-bound HMAC.
        let nonce = encode_hex(&SecretKeyBytes::random().as_bytes()[..16]);
        let confirm_proof = crate::scan_login::pairing_confirm_proof(
            &payload.secret,
            &approver_ik,
            &nonce,
            &shown_code,
        )
        .unwrap();
        let r_confirm = crate::scan_login::handle_scan_login_request(
            &svc,
            "POST",
            "/handcash-device/v1/scan-login/confirm",
            &serde_json::json!({
                "approverKey": approver_ik,
                "nonce": nonce,
                "proof": confirm_proof,
            })
            .to_string(),
        );
        assert_eq!(r_confirm.status, 200);
        host.wake();
        assert!(tree_contains_text(&host, "Code confirmed"));

        // 4. Approver sends BRC-78 encrypted vault -> durable install -> signed receipt -> dashboard unlock.
        let vault_root = SecretKeyBytes::random();
        let transfer_json = serde_json::json!({
            "v": 1,
            "kind": "handcash-brc250-vault",
            "master": { "derivation": "brc-42", "keyHex": vault_root.to_hex().to_string() },
            "enrollment": null,
            "accounts": null,
            "sentAt": crate::state::now_ms(),
        });
        let sealed_ct =
            brc78_encrypt(transfer_json.to_string().as_bytes(), &approver, &payload.login_key)
                .unwrap();
        let sealed_b64 = base64::engine::general_purpose::STANDARD.encode(&sealed_ct);
        let vault_proof = crate::scan_login::scan_login_proof(
            &payload.secret,
            "vault",
            &crate::scan_login::sha256_hex(&sealed_b64),
        )
        .unwrap();
        let r_vault = crate::scan_login::handle_scan_login_request(
            &svc,
            "POST",
            "/handcash-device/v1/scan-login/vault",
            &serde_json::json!({
                "approverKey": approver_ik,
                "sealedVault": sealed_b64,
                "proof": vault_proof,
            })
            .to_string(),
        );
        assert_eq!(r_vault.status, 200, "vault reply: {}", r_vault.body);
        let reply_json: serde_json::Value = serde_json::from_str(&r_vault.body).unwrap();
        assert_eq!(reply_json.get("ok").and_then(serde_json::Value::as_bool), Some(true));
        assert_eq!(
            reply_json.get("signature").and_then(serde_json::Value::as_str).map(str::len),
            Some(128)
        );

        // Wake host -> transitions cleanly to unlocked dashboard and releases LAN listener.
        host.wake();
        assert!(tree_contains_text(&host, "Your activity"));
        assert!(svc.load_vault_record().is_some(), "vault must be durably saved");
        assert!(!svc.brc100.is_device_peer_online(), "LAN listener must shut down after install");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pure_aeon_tree_p0_3_backup_reveal_requires_password_and_clears_on_close() {
        let _perm_lock = crate::brc100_native::lock_pending_permissions_for_test();
        let _guard = UI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::brc100_native::cancel_all_pending_permissions();
        let dir = temp_dir("p0-3-backup-tree");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (_summary, phrase) = svc
            .create_vault("alice", "StrongPass1234!", "main")
            .unwrap();
        let mnemonic = phrase.expect("mnemonic");
        let mut host = AeonTreeHost::new(HandCashTreeApp::with_services(svc.clone()), 1120.0, 760.0);

        // Navigate to Settings -> Recovery backup
        let settings_btn = find_button_by_text(&host, "Settings");
        click_node(&mut host, settings_btn);
        let backup_btn = find_button_by_text(&host, "Recovery backup");
        click_node(&mut host, backup_btn);
        assert!(tree_contains_text(&host, "Recovery backup"));
        assert!(tree_contains_text(&host, "Recommended"));
        assert!(!tree_contains_text(&host, &mnemonic), "mnemonic must not leak before auth");

        // Default tab is Key slices: empty and wrong passwords must be rejected
        let rev_slices = find_button_by_text(&host, "Reveal key slices");
        click_node(&mut host, rev_slices);
        assert_eq!(
            host.session.tree.nodes.iter().flatten().filter(|n| n.attr("class") == Some("key-slice-card")).count(),
            0,
            "empty password must not reveal key slices"
        );
        let pw_in = find_input_by_label(&host, "Wallet password");
        type_into(&mut host, pw_in, "wrong-pass");
        let rev_slices = find_button_by_text(&host, "Reveal key slices");
        click_node(&mut host, rev_slices);
        assert_eq!(
            host.session.tree.nodes.iter().flatten().filter(|n| n.attr("class") == Some("key-slice-card")).count(),
            0,
            "wrong password must not reveal key slices"
        );

        // Enter real password -> reveals 3 key slice cards
        let back_btn = find_button_by_text(&host, "Back");
        click_node(&mut host, back_btn);
        let backup_btn = find_button_by_text(&host, SettingSubpage::Backup.label());
        click_node(&mut host, backup_btn);
        let pw_in = find_input_by_label(&host, "Wallet password");
        type_into(&mut host, pw_in, "StrongPass1234!");
        let rev_slices = find_button_by_text(&host, "Reveal key slices");
        click_node(&mut host, rev_slices);
        assert_eq!(
            host.session.tree.nodes.iter().flatten().filter(|n| n.attr("class") == Some("key-slice-card")).count(),
            3,
            "correct password must reveal 3 key slices"
        );

        // Switching to 24-word phrase clears revealed state and requires password again
        let phrase_tab = find_button_by_text(&host, "24-word phrase");
        click_node(&mut host, phrase_tab);
        let first_word = mnemonic.split_whitespace().next().unwrap();
        assert!(!tree_contains_text(&host, first_word), "switching format must re-lock secret");
        let pw_in = find_input_by_label(&host, "Wallet password");
        type_into(&mut host, pw_in, "StrongPass1234!");
        let rev_btn = find_button_by_text(&host, "Reveal recovery phrase");
        click_node(&mut host, rev_btn);
        assert_eq!(
            host.session.tree.nodes.iter().flatten().filter(|n| n.attr("class") == Some("recovery-phrase-word")).count(),
            24,
            "correct password must reveal 24-word recovery phrase"
        );

        // Closing the subpage clears revealed state so reopening requires password again
        let back_btn = find_button_by_text(&host, "Back");
        click_node(&mut host, back_btn);
        let backup_btn = find_button_by_text(&host, SettingSubpage::Backup.label());
        click_node(&mut host, backup_btn);
        assert_eq!(
            host.session.tree.nodes.iter().flatten().filter(|n| n.attr("class") == Some("recovery-phrase-word")).count(),
            0,
            "reopening must not stay revealed"
        );

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pure_aeon_tree_p0_5_history_backup_explicit_file_only_opt_out() {
        let _perm_lock = crate::brc100_native::lock_pending_permissions_for_test();
        let _guard = UI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::brc100_native::cancel_all_pending_permissions();
        let dir = temp_dir("p0-5-history-tree");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let _ = svc
            .create_vault("alice", "StrongPass1234!", "main")
            .unwrap();
        let mut host = AeonTreeHost::new(HandCashTreeApp::with_services(svc.clone()), 1120.0, 760.0);

        // Navigate to Settings -> History backup
        let settings_btn = find_button_by_text(&host, "Settings");
        click_node(&mut host, settings_btn);
        let hist_btn = find_button_by_text(&host, SettingSubpage::HistoryBackup.label());
        click_node(&mut host, hist_btn);
        assert!(tree_contains_text(&host, "File-only (no cloud backup)"));
        assert_eq!(crate::native_services::resolved_history_base_url(&svc), None);

        // Opt in to HandCash cloud
        let cloud_btn = find_button_by_text(&host, "Use HandCash cloud");
        click_node(&mut host, cloud_btn);
        assert_eq!(
            crate::native_services::resolved_history_base_url(&svc).as_deref(),
            Some(crate::state::SUGGESTED_HISTORY_BACKUP_BASE_URL)
        );

        // Switch back to File-only (no cloud)
        let file_btn = find_button_by_text(&host, "File-only (no cloud)");
        click_node(&mut host, file_btn);
        assert_eq!(crate::native_services::resolved_history_base_url(&svc), None);
        assert!(tree_contains_text(&host, "File-only (no cloud backup)"));

        // Local backup controls are rendered alongside cloud settings (merge-only).
        assert!(tree_contains_text(&host, "Local backup (.brc39)"));
        assert!(tree_contains_text(&host, "Save local backup"));
        assert!(tree_contains_text(&host, "Import backup file"));
        assert!(tree_contains_text(&host, "On-device snapshots"));
        let mark_btn = find_button_by_text(&host, "Mark backup saved");
        click_node(&mut host, mark_btn);
        assert!(svc.is_history_backup_confirmed());

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn onboarding_finish_persists_proxy_backup_url_and_migrates_legacy_workers_dev() {
        let _perm_lock = crate::brc100_native::lock_pending_permissions_for_test();
        let _guard = UI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::brc100_native::cancel_all_pending_permissions();

        // 1. Legacy saved workers.dev URL transparently normalizes to https://handcash.io/services.
        let migrated = crate::state::HistoryBackupPrefs::from_stored(
            Some(r#"{"baseUrl":"https://brc-cloud.bcryderman.workers.dev"}"#),
            None,
        );
        assert_eq!(migrated.base_url, "https://handcash.io/services");
        assert_eq!(
            crate::state::HistoryBackupPrefs::from_stored(Some(r#"{"baseUrl":""}"#), None).base_url,
            ""
        );
        assert_eq!(
            crate::state::HistoryBackupPrefs::from_stored(
                Some(r#"{"baseUrl":"https://my-backup.example"}"#),
                None
            )
            .base_url,
            "https://my-backup.example"
        );

        // 2. Onboarding completion persists the HandCash proxy backup URL when unset (e.g. Joined route).
        let dir = temp_dir("onboard-backup-proxy");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let _ = svc.create_vault("alice", "StrongPass1234!", "main").unwrap();
        let mut app = HandCashTreeApp::with_services(svc.clone());
        app.auth_form.backup_option = OnboardBackupMode::HandCash;
        app.finish_onboarding_session();
        assert_eq!(
            crate::native_services::resolved_history_base_url(&svc).as_deref(),
            Some("https://handcash.io/services")
        );

        // 3. Explicit file-only opt-out is never overwritten by finish_onboarding_session.
        svc.save_history_backup_prefs(&crate::state::HistoryBackupPrefs {
            base_url: String::new(),
            ..Default::default()
        });
        app.auth_form.backup_option = OnboardBackupMode::HandCash;
        app.finish_onboarding_session();
        assert_eq!(crate::native_services::resolved_history_base_url(&svc), None);

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pure_aeon_tree_restores_settings_backups_and_imports_by_identity_with_no_url_setup() {
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let _perm_lock = crate::brc100_native::lock_pending_permissions_for_test();
        let _guard = UI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::brc100_native::cancel_all_pending_permissions();

        let dir_a = temp_dir("id-restore-aeon-a");
        let dir_b = temp_dir("id-restore-aeon-b");
        let svc_a = AppServices::open_in(dir_a.clone(), false).unwrap();
        let (sum_a, phrase) = svc_a.create_vault("alice", "StrongPass1234!", "main").unwrap();

        let store: Arc<Mutex<HashMap<String, (String, String)>>> = Arc::new(Mutex::new(HashMap::new()));
        let rt = svc_a.engine.runtime_handle().clone();
        let (base, server) = rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let st = Arc::clone(&store);
            let handle = tokio::spawn(async move {
                let mut seq = 0u64;
                loop {
                    let Ok((mut sock, _)) = listener.accept().await else { break };
                    let st = Arc::clone(&st);
                    seq += 1;
                    let next_seq = seq;
                    tokio::spawn(async move {
                        let mut buf = Vec::new();
                        let mut tmp = [0u8; 4096];
                        let header_end = loop {
                            let Ok(n) = sock.read(&mut tmp).await else { return };
                            if n == 0 { return; }
                            buf.extend_from_slice(&tmp[..n]);
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                break pos + 4;
                            }
                        };
                        let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
                        let mut lines = head.lines();
                        let req_line = lines.next().unwrap_or("");
                        let mut parts = req_line.split_whitespace();
                        let method = parts.next().unwrap_or("").to_string();
                        let path = parts.next().unwrap_or("").to_string();
                        let mut content_len = 0usize;
                        for line in lines {
                            if let Some((k, v)) = line.split_once(':') {
                                if k.trim().eq_ignore_ascii_case("content-length") {
                                    content_len = v.trim().parse().unwrap_or(0);
                                }
                            }
                        }
                        while buf.len() < header_end + content_len {
                            let Ok(n) = sock.read(&mut tmp).await else { return };
                            if n == 0 { break; }
                            buf.extend_from_slice(&tmp[..n]);
                        }
                        let body = String::from_utf8_lossy(&buf[header_end..header_end + content_len.min(buf.len() - header_end)]).to_string();
                        let (status, extra_hdr, resp_body) = {
                            let mut g = st.lock().unwrap();
                            if method == "GET" {
                                if let Some((b, etag)) = g.get(&path) {
                                    ("200 OK", format!("ETag: {etag}\r\n"), b.clone())
                                } else {
                                    ("404 Not Found", String::new(), "{}".to_string())
                                }
                            } else if method == "PUT" {
                                let etag = format!("\"v{next_seq}\"");
                                g.insert(path.clone(), (body, etag.clone()));
                                ("200 OK", format!("ETag: {etag}\r\n"), format!("{{{{\"ok\":true,\"etag\":\"{etag}\"}}}}"))
                            } else {
                                ("405 Method Not Allowed", String::new(), "{}".to_string())
                            }
                        };
                        let resp = format!(
                            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{extra_hdr}Content-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                            resp_body.len()
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                    });
                }
            });
            (format!("http://{addr}"), handle)
        });

        // Device A saves Settings backup + saved import with NO backup URL configured.
        svc_a.set_metadata_base_override(Some(base.clone()));
        svc_a.save_accepted_coins(crate::state::AcceptedCoins::Bitcoin);
        assert!(svc_a.mark_keys_backup_confirmed("phrase"));
        let scope_a = crate::legacy_import::AccountScope {
            chain: sum_a.chain.clone(),
            account_index: sum_a.account_index,
            identity_key: sum_a.identity_key.clone(),
        };
        let imp_sk = handcash_primitives::keys::SecretKeyBytes::from_bytes([0x66; 32]).unwrap();
        let imp_addr = imp_sk.p2pkh_address(false).unwrap();
        crate::legacy_import::save_source_for_account(&svc_a, &scope_a, crate::legacy_import::StoredLegacySource {
            id: "aeon-imp-1".into(),
            kind: crate::ui_helpers::ImportSourceKind::Wif,
            label: "Cloud HandCash Import".into(),
            handle: None,
            testnet: false,
            created_at: 1000,
            updated_at: 2000,
            js_secret: Some(serde_json::json!({ "kind": "wif", "wifs": ["L1aW4aubDFB7yfras2S1mN3bqg9nwySY8nkoLmJebSLD5BWv3ENZ"] })),
            keys: vec![crate::legacy_import::DerivedLegacyKey {
                address: imp_addr,
                privkey: imp_sk,
                path: "wif[0]".into(),
            }],
            handcash_shares: None,
            cash_utxos: Vec::new(),
            item_utxos: Vec::new(),
            cached_cash_sats: 0,
            cached_item_count: 0,
            has_scan: false,
            scan_complete: false,
            scan_error: None,
            last_sweep_txid: None,
            last_sweep_summary: None,
            checkpoint: Default::default(),
        }).unwrap();
        rt.block_on(crate::native_services::sync_identity_metadata_now(&svc_a)).unwrap();

        // Brand-new Device B Rust/Aeon shell restored from phrase with ZERO URL setup.
        let svc_b = AppServices::open_in(dir_b.clone(), false).unwrap();
        let _ = svc_b
            .restore_vault(
                "alice",
                phrase.as_deref().unwrap(),
                "",
                "StrongPass1234!",
                "main",
                handcash_primitives::keys::MnemonicScheme::Brc157,
            )
            .unwrap();
        assert_eq!(svc_b.load_history_backup_prefs().effective_base_url(), "");
        svc_b.set_metadata_base_override(Some(base));
        rt.block_on(crate::native_services::sync_identity_metadata_now(&svc_b)).unwrap();

        let mut host = AeonTreeHost::new(HandCashTreeApp::with_services(svc_b.clone()), 1120.0, 760.0);
        let settings_btn = find_button_by_text(&host, "Settings");
        click_node(&mut host, settings_btn);
        let import_btn = find_button_by_text(&host, SettingSubpage::Import.label());
        click_node(&mut host, import_btn);
        assert!(tree_contains_text(&host, "Cloud HandCash Import"));
        assert_eq!(svc_b.load_accepted_coins(), crate::state::AcceptedCoins::Bitcoin);
        assert!(svc_b.is_keys_backup_confirmed());

        server.abort();
        svc_a.lock();
        svc_b.lock();
        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
    }

    #[test]
    fn native_ui_guards_restore_scan_login_p2pkh_wipe_ack_and_auto_lock() {
        let _perm_lock = crate::brc100_native::lock_pending_permissions_for_test();
        crate::brc100_native::cancel_all_pending_permissions();
        let dir = temp_dir("w03b-guards");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (_summary, phrase) = svc
            .create_vault("alice", "StrongPass1234!", "main")
            .unwrap();
        let mut app = HandCashTreeApp::with_services(svc.clone());

        // 1. HC-S30-04 / HC-S45-01: Existing vault blocks start_scan_login and SubmitRestore.
        assert!(app.apply_action(TreeAction::StartScanLogin));
        assert!(app
            .auth_form
            .error
            .as_deref()
            .is_some_and(|e| e.contains("already exists")));
        app.auth_form.mnemonic = phrase.unwrap_or_default();
        app.auth_form.password = "OtherPass1234!".into();
        assert!(app.apply_action(TreeAction::SubmitRestore));
        assert!(app
            .auth_form
            .error
            .as_deref()
            .is_some_and(|e| e.contains("already exists")));

        // 2. HC-S30-01: ReviewSend rejects testnet 0x6f P2PKH address on mainnet wallet.
        let test_addr = handcash_primitives::keys::SecretKeyBytes::random()
            .p2pkh_address(true)
            .unwrap();
        app.send_draft.recipient = test_addr;
        app.send_draft.amount_sats = "1000".into();
        assert!(app.apply_action(TreeAction::ReviewSend));
        assert!(app
            .send_draft
            .status
            .as_deref()
            .is_some_and(|s| s.contains("Testnet")));

        // 3. HC-S41-02: Wipe readiness requires recovery-phrase acknowledgement.
        app.settings_sub.wipe_confirm_input = "WIPE".into();
        assert!(app.apply_action(TreeAction::CheckWipeReadiness));
        assert!(app
            .settings_sub
            .wipe_status
            .as_deref()
            .is_some_and(|s| s.contains("recovery")));
        assert!(app.apply_action(TreeAction::ToggleWipeRecoveryAck));
        assert!(app.apply_action(TreeAction::CheckWipeReadiness));
        assert!(app
            .settings_sub
            .wipe_status
            .as_deref()
            .is_some_and(|s| s.contains("Wipe gate passed")));

        // 4. HC-S45-02: Auto-lock locks session after idle timeout and hidden-window grace.
        let base = crate::state::now_ms() as u64;
        app.auto_lock.reset(base);
        assert!(!app.check_auto_lock_at(base + crate::state::AUTO_LOCK_IDLE_MS - 1));
        assert!(app.session.is_some());
        assert!(!app.on_window_focus_at(false, base + 1_000));
        assert!(app.on_window_focus_at(
            true,
            base + 1_000 + crate::state::AUTO_LOCK_HIDE_GRACE_MS
        ));
        assert!(app.session.is_none());
        assert_eq!(app.app_state(), handcash_machines::app::AppState::Locked);

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dev_keys_native_ui_drives_machines_and_brc42_brc52_lifecycle() {
        let dir = std::env::temp_dir().join(format!(
            "handcash_dev_keys_native_ui_{}_{}",
            std::process::id(),
            crate::state::now_ms()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let svc = AppServices::open_in(dir.clone(), false).expect("init AppServices");
        let _ = svc
            .create_vault("devkeytest", "StrongPass123!", "main")
            .expect("create vault");
        let mut app = HandCashTreeApp::with_services(Arc::clone(&svc));

        assert!(app.apply_action(TreeAction::OpenChild(NavChild::DevKeys)));
        assert!(app.apply_action(TreeAction::DevKeyCreate));
        let listed = crate::dev_keys::list_dev_keys(&svc);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].n, 1);
        assert!(listed[0].public_key.is_some());
        assert!(listed[0].certificate.as_ref().is_some_and(|c| c.active));

        // Export includes SERVER_PRIVATE_KEY, WALLET_STORAGE_URL, BSV_NETWORK, SERVER_CERTIFICATE
        let env_before = crate::dev_keys::export_dev_key_config(&svc, 1).expect("export config");
        assert!(env_before.contains("SERVER_PRIVATE_KEY="));
        assert!(env_before.contains("WALLET_STORAGE_URL="));
        assert!(env_before.contains("BSV_NETWORK=main"));
        assert!(env_before.contains("SERVER_CERTIFICATE="));

        // DevKeysPanelMachine transitions List -> Inspecting -> List; Fund navigates to Send Money
        assert_eq!(*app.dev_keys.panel_machine.state(), handcash_machines::dev_keys_panel::DevKeysPanelState::List);
        assert!(app.apply_action(TreeAction::DevKeyToggleCert(1)));
        assert_eq!(*app.dev_keys.panel_machine.state(), handcash_machines::dev_keys_panel::DevKeysPanelState::Inspecting);
        assert_eq!(app.dev_keys.cert_key(), Some(1));
        assert!(app.apply_action(TreeAction::DevKeyToggleCert(1)));
        assert_eq!(*app.dev_keys.panel_machine.state(), handcash_machines::dev_keys_panel::DevKeysPanelState::List);
        assert_eq!(app.dev_keys.cert_key(), None);
        let expected_pk = listed[0].public_key.clone().expect("dev key 1 pubkey");
        app.selected_coin = MarketCoin::Ltc;
        assert!(app.apply_action(TreeAction::DevKeyStartFund(1)));
        assert_eq!(app.selected_coin, MarketCoin::Bsv);
        assert_eq!(app.nav_child, Some(NavChild::Send(Some(expected_pk.clone()))));
        assert_eq!(app.send_draft.recipient, expected_pk);
        assert_eq!(
            *app.send_draft.machine.state(),
            handcash_machines::send::SendState::Editing(
                handcash_machines::send::SendEditingState::Amount(
                    handcash_machines::send::SendAmountState::Idle
                )
            )
        );
        app.fx.usd_per_bsv = 50.0;
        app.fx.per_bsv.insert("usd".into(), 50.0);
        app.send_draft.amount_sats = "1.00".into();
        assert!(app.apply_action(TreeAction::ReviewSend));
        assert_eq!(*app.send_draft.machine.state(), handcash_machines::send::SendState::Confirming);
        assert_eq!(app.send_draft.pending_units, Some(2_000_000));
        assert!(app.send_draft.status.as_deref().is_some_and(|s| s.contains("Dev Wallet 1")));
        assert!(app.apply_action(TreeAction::BackFromSend));
        assert!(app.apply_action(TreeAction::OpenChild(NavChild::DevKeys)));

        // AsyncActionMachine drives revoke confirm -> cancel -> confirm -> revoke
        assert!(app.apply_action(TreeAction::DevKeyRequestRevokeCert(1)));
        assert_eq!(*app.dev_keys.action_machine.state(), handcash_machines::async_action::AsyncActionState::Confirming);
        assert!(app.apply_action(TreeAction::DevKeyCancelConfirm));
        assert_eq!(*app.dev_keys.action_machine.state(), handcash_machines::async_action::AsyncActionState::Idle);

        assert!(app.apply_action(TreeAction::DevKeyRequestRevokeCert(1)));
        assert!(app.apply_action(TreeAction::DevKeyConfirmAction));
        assert_eq!(*app.dev_keys.action_machine.state(), handcash_machines::async_action::AsyncActionState::Idle);
        let env_after = crate::dev_keys::export_dev_key_config(&svc, 1).expect("export after revoke");
        assert!(!env_after.contains("SERVER_CERTIFICATE="), "revoked cert must be omitted from export");

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn m3_labs_cut_list_defaults_off_and_gates_ui_and_pollers() {
        let _perm_lock = crate::brc100_native::lock_pending_permissions_for_test();
        let _guard = UI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::brc100_native::cancel_all_pending_permissions();
        let (dir, svc, mut host) = setup_unlocked_host("m3_labs_cut_list");

        // 1. All 9 LabFeature flags default off in clean handcash.labs.v1.
        assert_eq!(LabFeature::ALL.len(), 9);
        for feat in LabFeature::ALL {
            assert!(!svc.lab_enabled(feat), "{feat:?} must default off");
            assert!(!crate::state::lab_flag_in(None, feat));
            assert!(!crate::state::lab_flag_in(Some("{}"), feat));
        }
        assert_eq!(LabFeature::P2pChatCalls.key(), "p2pChatCalls");
        assert_eq!(LabFeature::InAppBrowser.key(), "inAppBrowser");
        assert_eq!(LabFeature::P2pAtomicSwaps.key(), "p2pAtomicSwaps");
        assert_eq!(LabFeature::DeveloperTools.key(), "developerTools");
        assert_eq!(LabFeature::NightlyUpdater.key(), "nightlyUpdater");

        // 2. Friends stays in core, but Messages/Message buttons are hidden behind P2pChatCalls.
        let _friend = svc
            .add_friend(&format!("02{}", "22".repeat(32)), Some("Alice"))
            .unwrap();
        let friends_tab = find_button_by_text(&host, "Friends");
        click_node(&mut host, friends_tab);
        assert!(tree_contains_text(&host, "Friends"));
        assert!(tree_contains_text(&host, "Alice"));
        assert!(!tree_contains_text(&host, "Messages"));
        assert!(!tree_contains_text(&host, "Message"));

        // Direct open of Messages is refused while P2pChatCalls is off.
        assert!(!host.app.apply_action(TreeAction::OpenChild(NavChild::Messages(None))));
        assert!(host.app.nav_child.is_none());

        // 3. Swap (Exolix) stays in core, but Offers book / SwapOffers is hidden behind P2pAtomicSwaps.
        let swap_btn = find_button_by_text(&host, "SWAP");
        click_node(&mut host, swap_btn);
        assert!(tree_contains_text(&host, "Swap coins"));
        assert!(!tree_contains_text(&host, "Offers book"));
        assert!(!host.app.apply_action(TreeAction::OpenChild(NavChild::SwapOffers)));
        let back_swap = find_button_by_text(&host, "Back");
        click_node(&mut host, back_swap);

        // 4. Settings hides Browser: In-app/System, Apps (ChartApps), and Statecharts by default.
        let settings_tab = find_button_by_text(&host, "Settings");
        click_node(&mut host, settings_tab);
        assert!(!tree_contains_text(&host, "Browser: System"));
        assert!(!tree_contains_text(&host, "Browser: In-app"));
        assert!(!tree_contains_text(&host, "Statecharts"));
        assert!(!host.app.apply_action(TreeAction::ToggleInAppBrowser));
        assert!(!host.app.apply_action(TreeAction::OpenChild(NavChild::Setting(
            SettingSubpage::Statecharts
        ))));
        assert!(!host.app.apply_action(TreeAction::OpenChild(NavChild::Setting(
            SettingSubpage::ChartApps
        ))));

        // 5. Disabled P2pChatCalls skips chat/call inbox polling without touching network.
        let chat_res = svc
            .engine
            .runtime_handle()
            .block_on(crate::p2p_chat_calls::poll_chat_inbox_once(&svc));
        let call_res = svc
            .engine
            .runtime_handle()
            .block_on(crate::p2p_chat_calls::poll_call_signals_once(&svc));
        assert_eq!(chat_res.expect("chat poll skip"), 0);
        assert_eq!(call_res.expect("call poll skip"), 0);

        // 6. Turning Labs flags on exposes their UI entry points cleanly.
        svc.set_lab_enabled(LabFeature::InAppBrowser, true);
        svc.set_lab_enabled(LabFeature::DeveloperTools, true);
        host.rebuild_view();
        assert!(tree_contains_text(&host, "Browser: System"));
        assert!(tree_contains_text(&host, "Statecharts"));

        svc.set_lab_enabled(LabFeature::P2pAtomicSwaps, true);
        let swap_btn2 = find_button_by_text(&host, "SWAP");
        click_node(&mut host, swap_btn2);
        assert!(tree_contains_text(&host, "Offers book"));

        svc.set_lab_enabled(LabFeature::P2pChatCalls, true);
        let back_swap2 = find_button_by_text(&host, "Back");
        click_node(&mut host, back_swap2);
        let friends_tab2 = find_button_by_text(&host, "Friends");
        click_node(&mut host, friends_tab2);
        assert!(tree_contains_text(&host, "Messages"));

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hc_s39_01_native_swap_quote_disarms_on_edit_and_ttl_expiry() {
        let dir = std::env::temp_dir().join(format!(
            "hc-native-swap-s39-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (_summary, _) = svc
            .create_vault("alice", "StrongPass1234!", "main")
            .unwrap();
        let mut app = HandCashTreeApp::with_services(svc.clone());
        app.swap.from = MarketCoin::Bsv;
        app.swap.to = MarketCoin::Ltc;
        app.swap.amount = "0.01".into();
        let pay = decimal_to_units(MarketCoin::Bsv, "0.01").unwrap();
        let gen1 = app.swap.quote_gen;
        let route = RankedSwapRoute::Exolix {
            quote: crate::swap_service::ExolixQuote {
                from: MarketCoin::Bsv,
                to: MarketCoin::Ltc,
                pay,
                receive: 50_000,
                min: 10_000,
                max: 100_000_000,
                fetched_at_ms: crate::state::now_ms(),
                provider: "exolix".into(),
                rate_id: None,
            },
            pay,
            receive: 50_000,
            net: 50_000,
        };

        // 1. Fresh QuoteLoaded arms the quote and allows ReviewSwap.
        let _ = app.swap_async_tx.send(SwapAsyncEvent::QuoteLoaded {
            quote_gen: gen1,
            request: (MarketCoin::Bsv, MarketCoin::Ltc, pay),
            ranked: vec![route.clone()],
            refusal_detail: None,
            offer_draft: None,
            maker_records: HashMap::new(),
        });
        assert!(app.drain_swap_async_events());
        assert_eq!(app.swap.ranked_routes.len(), 1);
        assert!(app.apply_action(TreeAction::ReviewSwap));
        assert!(app.swap.reviewing);

        // 2. Editing pair disarms live quote immediately (`HC-S39-01`) and drops late completions.
        assert!(app.apply_action(TreeAction::SetSwapTo(MarketCoin::Btc)));
        assert!(!app.swap.reviewing);
        assert!(app.swap.ranked_routes.is_empty());
        assert_ne!(app.swap.quote_gen, gen1);
        let _ = app.swap_async_tx.send(SwapAsyncEvent::QuoteLoaded {
            quote_gen: gen1,
            request: (MarketCoin::Bsv, MarketCoin::Ltc, pay),
            ranked: vec![route.clone()],
            refusal_detail: None,
            offer_draft: None,
            maker_records: HashMap::new(),
        });
        assert!(app.drain_swap_async_events());
        assert!(app.swap.ranked_routes.is_empty());

        // 3. TTL expiry event disarms live quote (`HC-S34-03`).
        let gen2 = app.swap.quote_gen;
        let _ = app.swap_async_tx.send(SwapAsyncEvent::QuoteLoaded {
            quote_gen: gen2,
            request: (MarketCoin::Bsv, MarketCoin::Btc, pay),
            ranked: vec![route.clone()],
            refusal_detail: None,
            offer_draft: None,
            maker_records: HashMap::new(),
        });
        assert!(app.drain_swap_async_events());
        assert_eq!(app.swap.ranked_routes.len(), 1);
        let _ = app.swap_async_tx.send(SwapAsyncEvent::QuoteExpired { quote_gen: gen2 });
        assert!(app.drain_swap_async_events());
        assert!(app.swap.ranked_routes.is_empty());
        assert!(app.swap.status.as_deref().is_some_and(|s| s.contains("expired")));

        // 4. Stale quoted_at_ms blocks ReviewSwap and ConfirmSwap.
        app.swap.ranked_routes = vec![route];
        app.swap.quoted_request = Some((MarketCoin::Bsv, MarketCoin::Btc, pay));
        app.swap.quoted_at_ms =
            Some(crate::state::now_ms() - handcash_machines::swap::SWAP_QUOTE_TTL_MS as i64 - 1_000);
        assert!(app.apply_action(TreeAction::ReviewSwap));
        assert!(!app.swap.reviewing);
        assert!(app.swap.ranked_routes.is_empty());

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pure_aeon_tree_ipt_badges_and_issuer_actions() {
        let _perm_lock = crate::brc100_native::lock_pending_permissions_for_test();
        let _guard = UI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::brc100_native::cancel_all_pending_permissions();
        let dir = temp_dir("ipt-aeon-badges");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (summary, _phrase) = svc.create_vault("alice", "StrongPass1234!", "main").unwrap();

        // Seed a countersigned IPT asset in the durable ledger as issuer.
        let deploy_txid = "33".repeat(32);
        let bcn_op = format!("{}_0", "44".repeat(32));
        let validated = crate::bnt_native::validate_issue_countersigned_args(
            &serde_json::json!({
                "kind": "token",
                "sym": "GOLDIPT",
                "supply": "500",
                "bcn": bcn_op,
            }),
            &summary.identity_key,
        )
        .expect("valid IPT args");
        let asset_id = crate::bnt_native::bnt_asset_id(&deploy_txid, 0).unwrap();
        crate::bnt_native::update_ledger(&svc, &summary, |led| {
            led.deploys.push(crate::bnt_native::StoredBntDeploy {
                asset_id: asset_id.clone(),
                txid: deploy_txid.clone(),
                vout: 0,
                fields: validated.fields.clone(),
                supply: 500,
                created_at_ms: crate::state::now_ms(),
                countersigned: true,
                phase: Some("active".to_string()),
                release_custody: Some("issuer-only".to_string()),
            });
            led.rows.push(crate::bnt_native::StoredBntRow {
                outpoint: format!("{deploy_txid}.0"),
                txid: deploy_txid.clone(),
                vout: 0,
                satoshis: 1,
                asset_id: asset_id.clone(),
                basket: "iptft".to_string(),
                form: "deploy".to_string(),
                amount: 500,
                authority: false,
                issued: None,
                locking_script_hex: "00".to_string(),
                derivation_prefix: "p".to_string(),
                derivation_suffix: "s".to_string(),
                spent: false,
            });
            Ok(())
        })
        .unwrap();

        let mut host = AeonTreeHost::new(HandCashTreeApp::with_services(svc.clone()), 1120.0, 760.0);
        let collect_btn = find_button_by_text(&host, "Collect");
        click_node(&mut host, collect_btn);

        // IPT row must display `[IPT]`, `GOLDIPT`, `issuer-accepted`, and `beacon: live`.
        assert!(tree_contains_text(&host, "[IPT] GOLDIPT"), "missing IPT badge row");
        assert!(tree_contains_text(&host, "issuer-accepted"), "missing issuer-accepted badge");
        assert!(tree_contains_text(&host, "beacon: live"), "missing beacon: live badge");

        // Clicking the IPT row opens the composer with Send IPT, Renew beacon, and Retire IPT actions.
        let ipt_btn = host
            .session
            .tree
            .nodes
            .iter()
            .flatten()
            .find(|n| {
                matches!(&n.kind, aeon_native::NodeKind::Element { tag } if tag == "button")
                    && n.children.iter().any(|&cid| {
                        matches!(
                            host.session.tree.get(cid).map(|c| &c.kind),
                            Some(aeon_native::NodeKind::Text { content }) if content.starts_with("[IPT] GOLDIPT")
                        )
                    })
            })
            .map(|n| n.id)
            .expect("IPT row button");
        click_node(&mut host, ipt_btn);
        assert!(tree_contains_text(&host, "Transfer IPT: GOLDIPT"));
        assert!(tree_contains_text(&host, "Send IPT"));
        assert!(tree_contains_text(&host, "Renew beacon"));
        assert!(tree_contains_text(&host, "Retire IPT"));

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn native_ui_recover_tx_and_resend_brc29_notice_ui() {
        let _guard = UI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("recover-resend");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (sum, _phrase) = svc.create_vault("alice", "StrongPass1234!", "main").unwrap();
        crate::messagebox::save_brc29_payment_notice(
            &svc,
            &sum.chain,
            &sum.identity_key,
            crate::messagebox::StoredPeerBrc29Notice {
                txid: "92f5b56c5fcab1e79c278ba089be80f02e332e8fa888dcd30b8fe0a53895815c".into(),
                output_index: 3,
                satoshis: 1_390_821,
                recipient_identity_key: "03".to_string() + &"aa".repeat(32),
                derivation_prefix: "p1".into(),
                derivation_suffix: "s1".into(),
                messagebox: None,
                memo: String::new(),
                status: "inbox_only".into(),
                created_at_ms: 1_797_092_524_701,
                delivered_at_ms: None,
            },
        );
        let mut host = AeonTreeHost::new(HandCashTreeApp::with_services(svc.clone()), 1120.0, 760.0);
        let settings_btn = find_button_by_text(&host, "Settings");
        click_node(&mut host, settings_btn);
        let recover_nav = find_button_by_text(&host, "Recover from transaction");
        click_node(&mut host, recover_nav);

        assert!(tree_contains_text(&host, "Recover transaction"));
        assert!(!tree_contains_text(&host, "Validate txid"));
        assert!(tree_contains_text(&host, "Payment notices"));
        assert!(tree_contains_text(&host, "HandCash inbox only"));
        assert!(tree_contains_text(&host, "1390821 sats"));
        assert!(tree_contains_text(&host, "Resend notice"));

        // Invalid txid still produces immediate validation feedback without crashing.
        host.app.settings_sub.recover_tx_input = "not-a-txid".into();
        let recover_btn = find_button_by_text(&host, "Recover transaction");
        click_node(&mut host, recover_btn);
        assert!(tree_contains_text(&host, "Enter a 64-character hexadecimal transaction ID."));

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mobile_suspend_resume_over_15s_trips_holding_freshness_while_preserving_state() {
        let _guard = UI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("mobile-suspend");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (_sum, _phrase) = svc.create_vault("alice", "StrongPass1234!", "main").unwrap();
        let mut app = HandCashTreeApp::with_services(svc.clone());

        // Mark holding freshly checked, then simulate a short suspend (<15 s): remains fresh.
        let status_before = svc.engine.status();
        let account_id = status_before["activeAccount"].as_str().unwrap().to_string();
        let gen = status_before["generation"].as_u64().unwrap();
        svc.engine.record_holding_checked_for(&account_id, gen, 1_000);
        assert_eq!(svc.engine.status()["holdingNeedsCheck"], false);

        app.on_mobile_suspended_at(10_000);
        app.on_mobile_resumed_at(20_000);
        assert_eq!(svc.engine.status()["holdingNeedsCheck"], false);

        // Simulate a suspend longer than 15 s (BRC-249 suspension gap): must trip freshness.
        app.on_mobile_suspended_at(30_000);
        app.on_mobile_resumed_at(50_000);
        assert_eq!(svc.engine.status()["holdingNeedsCheck"], true);
        assert!(app.session.is_some(), "app session state survives suspend/resume");

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn native_ui_dev_keys_copy_reveal_and_selection() {
        let _guard = UI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _clip_lock = crate::platform::CLIPBOARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        struct ClipboardResetGuard;
        impl Drop for ClipboardResetGuard {
            fn drop(&mut self) {
                crate::platform::set_test_clipboard(None);
                aeon_native::clear_clipboard_provider();
            }
        }
        let _clip_guard = ClipboardResetGuard;
        crate::platform::set_test_clipboard(Some(String::new()));
        aeon_native::set_clipboard_provider(Arc::new(
            crate::platform::PlatformClipboardProvider,
        ));

        let dir = temp_dir("dev-keys-copy-selection");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (_sum, _phrase) = svc.create_vault("alice", "StrongPass1234!", "main").unwrap();
        let n = crate::dev_keys::generate_dev_key(&svc).unwrap();
        let expected_sk = crate::dev_keys::export_dev_key_private_key(&svc, n).unwrap();
        assert_eq!(expected_sk.len(), 64);
        let expected_pk = crate::dev_keys::list_dev_keys(&svc)
            .into_iter()
            .find(|k| k.n == n)
            .and_then(|k| k.public_key)
            .expect("dev key public key");

        let mut host = AeonTreeHost::new(HandCashTreeApp::with_services(svc.clone()), 1120.0, 1200.0);
        let apps_btn = find_button_by_text(&host, NavSection::Apps.label());
        click_node(&mut host, apps_btn);
        let dev_keys_nav = find_button_by_text(&host, "Developer keys");
        click_node(&mut host, dev_keys_nav);

        // Public key field is selectable readonly text carrying the full raw pubkey.
        let pub_in = find_input_by_label(&host, &format!("Key {n} public key"));
        let pub_node = host.session.tree.get(pub_in).unwrap();
        assert!(pub_node.is_read_only());
        assert_eq!(pub_node.input_value, expected_pk);

        // Private key field is masked by default (type=password) and does not expose the raw secret.
        let sk_in = find_input_by_label(&host, &format!("Key {n} SERVER_PRIVATE_KEY"));
        let sk_node = host.session.tree.get(sk_in).unwrap();
        assert!(sk_node.is_read_only());
        assert!(sk_node.is_password());
        assert_ne!(sk_node.input_value, expected_sk);

        // Copy public key button copies the exact raw pubkey and shows Copied.
        let copy_pub_btn = find_button_by_text(&host, "Copy");
        click_node(&mut host, copy_pub_btn);
        assert_eq!(
            crate::platform::get_test_clipboard().as_deref(),
            Some(expected_pk.as_str())
        );
        assert!(tree_contains_text(&host, "Copied"));

        // Copy key button copies ONLY the raw 64-char hex private key (no quotes, labels, or whitespace).
        let copy_sk_btn = find_button_by_text(&host, "Copy key");
        click_node(&mut host, copy_sk_btn);
        assert_eq!(
            crate::platform::get_test_clipboard().as_deref(),
            Some(expected_sk.as_str())
        );

        // Copy .env button copies the full .env snippet containing SERVER_PRIVATE_KEY=<raw_sk>.
        let copy_env_btn = find_button_by_text(&host, "Copy .env");
        click_node(&mut host, copy_env_btn);
        let env_clip = crate::platform::get_test_clipboard().unwrap_or_default();
        assert!(
            env_clip.contains(&format!("SERVER_PRIVATE_KEY={expected_sk}")),
            "expected .env clipboard to contain SERVER_PRIVATE_KEY, got: {env_clip:?}"
        );
        assert!(env_clip.contains("BSV_NETWORK=main"));

        // Reveal exposes the raw 64-char private key in a selectable readonly text input.
        let reveal_btn = find_button_by_text(&host, "Reveal");
        click_node(&mut host, reveal_btn);
        let sk_in_revealed = find_input_by_label(&host, &format!("Key {n} SERVER_PRIVATE_KEY"));
        let sk_rev_node = host.session.tree.get(sk_in_revealed).unwrap();
        assert!(sk_rev_node.is_read_only());
        assert!(!sk_rev_node.is_password());
        assert_eq!(sk_rev_node.input_value, expected_sk);

        // Manual click-to-focus + select-all + copy_selection writes the raw key through PlatformClipboardProvider.
        crate::platform::set_test_clipboard(Some(String::new()));
        click_node(&mut host, sk_in_revealed);
        assert_eq!(host.session.tree.focused, Some(sk_in_revealed));
        host.session.tree.get_mut(sk_in_revealed).unwrap().select_all();
        assert_eq!(host.session.copy_selection().as_deref(), Some(expected_sk.as_str()));
        assert_eq!(
            crate::platform::get_test_clipboard().as_deref(),
            Some(expected_sk.as_str())
        );

        // Hide masks the private key again.
        let hide_btn = find_button_by_text(&host, "Hide");
        click_node(&mut host, hide_btn);
        let sk_in_hidden = find_input_by_label(&host, &format!("Key {n} SERVER_PRIVATE_KEY"));
        let sk_hidden_node = host.session.tree.get(sk_in_hidden).unwrap();
        assert!(sk_hidden_node.is_password());
        assert_ne!(sk_hidden_node.input_value, expected_sk);

        // Leaving Developer keys also auto-hides a revealed key.
        let reveal_again = find_button_by_text(&host, "Reveal");
        click_node(&mut host, reveal_again);
        let back_btn = find_button_by_text(&host, "Back");
        click_node(&mut host, back_btn);
        let dev_keys_again = find_button_by_text(&host, "Developer keys");
        click_node(&mut host, dev_keys_again);
        let sk_reentered = find_input_by_label(&host, &format!("Key {n} SERVER_PRIVATE_KEY"));
        let sk_reentered_node = host.session.tree.get(sk_reentered).unwrap();
        assert!(sk_reentered_node.is_password());
        assert_ne!(sk_reentered_node.input_value, expected_sk);

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dev_keys_escape_cancels_modal_and_keeps_loading_revoked_key_visible() {
        let _guard = UI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("dev-keys-escape-revoked");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (_sum, _phrase) = svc.create_vault("alice", "StrongPass1234!", "main").unwrap();
        let n = crate::dev_keys::generate_dev_key(&svc).unwrap();
        let mut host = AeonTreeHost::new(HandCashTreeApp::with_services(svc.clone()), 1120.0, 1200.0);

        assert!(host.app.apply_action(TreeAction::OpenChild(NavChild::DevKeys)));
        assert!(host.app.apply_action(TreeAction::DevKeyRequestRevokeCert(n)));
        assert_eq!(
            *host.app.dev_keys.action_machine.state(),
            handcash_machines::async_action::AsyncActionState::Confirming
        );
        // Pressing Escape while confirming cancels the modal without leaving DevKeys.
        host.key_down(
            aeon_native::Key::Escape,
            aeon_native::Code::Escape,
            None,
            false,
        );
        assert_eq!(host.app.nav_child, Some(NavChild::DevKeys));
        assert_eq!(
            *host.app.dev_keys.action_machine.state(),
            handcash_machines::async_action::AsyncActionState::Idle
        );
        assert!(host.app.dev_keys.pending_action.is_none());

        // Clicking Fund navigates to Send Money pre-filled with the dev wallet and renders its label + badge.
        let dev_pk = crate::dev_keys::find_own_dev_wallet_by_n(&svc, n).unwrap().public_key;
        assert!(host.app.apply_action(TreeAction::DevKeyStartFund(n)));
        assert_eq!(host.app.nav_child, Some(NavChild::Send(Some(dev_pk.clone()))));
        host.rebuild_view();
        assert!(tree_contains_text(&host, &format!("Dev Wallet {n}")));
        assert!(tree_contains_text(&host, "Dev wallet"));
        assert!(tree_contains_text(&host, &crate::state::truncate_mid(&dev_pk, 10)));
        assert!(host.app.apply_action(TreeAction::CloseChild));
        assert_eq!(
            *host.app.dev_keys.action_machine.state(),
            handcash_machines::async_action::AsyncActionState::Idle
        );
        assert!(host.app.dev_keys.pending_action.is_none());

        // Revoking a key while its wallet balance is still Loading keeps the card visible.
        crate::dev_keys::revoke_dev_key_certificate(&svc, n).unwrap();
        assert!(host.app.apply_action(TreeAction::OpenChild(NavChild::DevKeys)));
        host.rebuild_view();
        assert!(tree_contains_text(&host, &format!("Key {n}")));
        assert!(tree_contains_text(&host, "Revoked"));

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pure_aeon_tree_projects_held_ltc_balance_and_coin_switcher() {
        let _perm_lock = crate::brc100_native::lock_pending_permissions_for_test();
        let (dir, svc, mut host) = setup_unlocked_host("ltc_dash");
        let summary = svc.current_session_summary().unwrap();
        let ltc_key = format!(
            "handcash.ltc.v1:wallet:{}:{}:{}",
            summary.chain,
            summary.account_index,
            summary.identity_key.to_ascii_lowercase()
        );
        svc.durable.set(
            &ltc_key,
            r#"{"coins":{"4242424242424242424242424242424242424242424242424242424242424242:0":{"litoshi":"50000000","at":1000,"source":"received","proven":true,"legacyBrc42":true}},"payments":{}}"# ,
            false,
        );
        svc.durable.set("handcash.brc100.ltcMarket", r#"{"priceUsd":80.0}"# , false);
        host.app.snap = svc.read_snapshot();
        host.app.fx = svc.current_fx_rates();
        host.rebuild_view();

        assert!(tree_contains_text(&host, "LTC · 0.5"), "missing LTC pill in dashboard ticker");
        assert!(tree_contains_text(&host, "LTC: 0.5 LTC"), "missing LTC summary in side card");

        let ltc_pill = find_button_by_text(&host, "LTC · 0.5");
        click_node(&mut host, ltc_pill);
        assert_eq!(host.app.selected_coin, MarketCoin::Ltc);
        assert!(tree_contains_text(&host, "Litecoin"));
        assert!(tree_contains_text(&host, "Balance: 0.5 LTC"));

        let recv = find_button_by_text(&host, "RECEIVE");
        click_node(&mut host, recv);
        let expected_ltc = svc.derive_account_coin_address(MarketCoin::Ltc).unwrap();
        assert!(tree_contains_text(&host, "Receive LTC"));
        assert!(tree_contains_text(&host, &format!("Address: {expected_ltc}")));

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn onboarding_distinguishes_desktop_signin_from_handcash_io_migration_and_auto_opens_import() {
        let _perm_lock = crate::brc100_native::lock_pending_permissions_for_test();
        let _guard = UI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("onboard_migration_clarity");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let mut host = AeonTreeHost::new(HandCashTreeApp::with_services(svc.clone()), 1120.0, 760.0);

        // Entry clearly distinguishes Desktop sign-in from handcash.io migration.
        assert!(tree_contains_text(&host, "Sign in to an existing HandCash Desktop wallet"));
        assert!(tree_contains_text(&host, "Sign in with QR"));
        let migrate_btn = find_button_by_text(&host, "Migrate from handcash.io");
        click_node(&mut host, migrate_btn);
        assert!(tree_contains_text(&host, "Migrate from handcash.io"));
        assert!(tree_contains_text(&host, "Start BRC-100 migration"));

        // Starting migration arms the durable checkpoint and enters receiving-wallet creation.
        let start_mig = find_button_by_text(&host, "Start BRC-100 migration");
        click_node(&mut host, start_mig);
        assert!(svc.peek_cloud_migration_intent());
        assert!(tree_contains_text(&host, "Create a receiving wallet first"));

        // Completing onboarding consumes the checkpoint and auto-opens Settings -> Import.
        let _ = svc.create_vault("alice", "StrongPass1234!", "main").unwrap();
        host.app.finish_onboarding_session();
        host.rebuild_view();
        assert!(!svc.peek_cloud_migration_intent());
        assert_eq!(host.app.nav_section, NavSection::Settings);
        assert_eq!(host.app.nav_child, Some(NavChild::Setting(SettingSubpage::Import)));
        assert!(tree_contains_text(&host, "Import legacy wallet"));

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_import_banner_auto_open_and_import_coins_confirmation_flow() {
        let _perm_lock = crate::brc100_native::lock_pending_permissions_for_test();
        let _guard = UI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (dir, svc, mut host) = setup_unlocked_host("legacy_import_coins");
        let summary = svc.current_session_summary().unwrap();
        let scope = crate::legacy_import::AccountScope::from_summary(&summary);
        let imp_sk = handcash_primitives::keys::SecretKeyBytes::from_bytes([0x55; 32]).unwrap();
        let imp_addr = imp_sk.p2pkh_address(false).unwrap();
        crate::legacy_import::save_source_for_account(&svc, &scope, crate::legacy_import::StoredLegacySource {
            id: "legacy-hc-1".into(),
            kind: crate::ui_helpers::ImportSourceKind::HandCash,
            label: "Old HandCash".into(),
            handle: Some("alice".into()),
            testnet: false,
            created_at: 1000,
            updated_at: 2000,
            js_secret: None,
            keys: vec![crate::legacy_import::DerivedLegacyKey {
                address: imp_addr.clone(),
                privkey: imp_sk,
                path: "m/0/0".into(),
            }],
            handcash_shares: None,
            cash_utxos: vec![crate::legacy_import::LegacyUtxo {
                txid: "aa".repeat(32),
                vout: 0,
                satoshis: 12_500,
                address: imp_addr,
                locking_script_hex: None,
            }],
            item_utxos: Vec::new(),
            cached_cash_sats: 12_500,
            cached_item_count: 0,
            has_scan: true,
            scan_complete: true,
            scan_error: None,
            last_sweep_txid: None,
            last_sweep_summary: None,
            checkpoint: Default::default(),
        }).unwrap();
        host.rebuild_view();

        // Dashboard shows the subtle Scan & Sweep banner for the unswept legacy source.
        assert!(tree_contains_text(&host, "Legacy wallet ready to sweep (12500 sats)"));
        let sweep_banner_btn = find_button_by_text(&host, "Sweep funds");
        click_node(&mut host, sweep_banner_btn);
        assert_eq!(host.app.nav_child, Some(NavChild::Setting(SettingSubpage::Import)));

        // Pure-Rust Import panel exposes "Import coins" with explicit confirmation preview.
        let import_coins_btn = find_button_by_text(&host, "Import coins");
        click_node(&mut host, import_coins_btn);
        assert!(tree_contains_text(&host, "Import 12500 sats from 'Old HandCash'?"));
        assert!(tree_contains_text(&host, "Confirm import"));
        let cancel_btn = find_button_by_text(&host, "Cancel");
        click_node(&mut host, cancel_btn);
        assert!(!tree_contains_text(&host, "Confirm import"));

        // Pending import navigation auto-opens Settings -> Import from dashboard.
        host.app.nav_section = NavSection::Activity;
        host.app.nav_child = None;
        crate::legacy_import::request_import_kind(crate::ui_helpers::ImportSourceKind::HandCash);
        assert!(host.app.drain_snapshot_reads());
        assert_eq!(host.app.nav_section, NavSection::Settings);
        assert_eq!(host.app.nav_child, Some(NavChild::Setting(SettingSubpage::Import)));

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
