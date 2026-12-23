# Live Ledger — Rust UI & Statechart Parity

Last consolidated: 2026-12-23 (`master` @ `f8c50d98`, `v2.0.0`). Note: legacy TS `src/` and `packages/wallet-engine/` have since been removed on `master`; parity/chart counts below reflect the final pre-removal cutover snapshot.  
Single consolidated matrix merging [`docs/rust-ui-parity-matrix.md`](../rust-ui-parity-matrix.md) (last audited 2026-11-24) and [`docs/rust-statechart-migration-plan.md`](../rust-statechart-migration-plan.md).

## Scoreboard

| Metric | Status | Notes |
|---|---|---|
| Portable TS components ported to Rust | **151 / 151 (100%)** | `node scripts/rust-ui-parity-coverage.mjs` (0 unreferenced). |
| Web-only plumbing excluded | **5** | `ModalPortal`, `KeepAliveSlot`, `RenderProbe`, `FitSlot`, `MermaidDiagram`. |
| TS DOM fixtures replayed (`parity.rs`) | **29 / 29 files** | 26 / 26 folders against `dioxus-ssr`. |
| Statecharts migrated (`handcash-machines`) | **57 / 57 (100%)** | Exact match to `src/machines/machineManifest.ts` (`ts_manifest_file_matches_const_catalog`). |
| Unique manifest charts wired in `handcash-app` | **36 / 57** | `35` in `ui/`, `5` in `native_ui/`. |
| `handcash-app/src/ui/*.rs` prod `use_signal(` | **160** (down from 198) | Ratcheted by `aeon_adherence.rs`. |
| Hand-rolled enums deleted | **3** | `SendStage`, `UnlockState`, `AppSessionMachine`. |

*Note on backend gating:* The 2026-11-24 parity matrix marked several send/swap/BNT actions `unavailable` awaiting native services. Since then, native BSV/BRC-100 send, BNT/IPT runtime, multi-coin, swaps, and embedded GLB rendering (`f7ef6ae0`) have landed in `handcash-app`. Re-run `scripts/rust-ui-parity-coverage.mjs` and audit `data-aeon-state="unavailable"` gates when closing the remaining `W3.1`–`W4.2` security items.

## Renderer surface

- **Primary (`handcash-aeon`):** Pure-Rust `aeon-native` `0.3.5` (Taffy + Parley + Vello). Shared `src/styles/handcash.css` + `layout-compact.css` verbatim.
- **Fallback (`handcash-desktop`):** Opt-in Dioxus desktop WebView (`--desktop` / `HANDCASH_USE_DESKTOP=1`).
- **Mobile (`handcash-mobile-app`):** Pure-Rust Android `aeon-native` shell + `android_adapters.rs` (`KeychainSealer`, `DeviceAuth`, `9230b967`). See [`docs/ledgers/rust-mobile-plan.md`](./rust-mobile-plan.md).
- **Known `handcash-aeon` parity gaps:**
  - Shared-wallet read-only viewing (`VIEW` event on `walletAccountMenuMachine`) is not yet projected in `native_ui/`.
  - Active layout investigation on `.history-row` initial-load width collapse (`aeon_activity_layout` — in progress in sibling chat `#54`).

## Consolidated UI parity matrix (`src/components` → `handcash-app/src/ui/`)

| Area | TS Components | Rust Module(s) | Status |
|---|---|---|---|
| **Chrome / nav / dashboard** | `WalletNav`, `Nav`, `WalletNavChrome`, `NavBreadcrumb`, `Dashboard`, `DashboardSideColumn`, `WhatIsBsvPanel`, `WalletActionBar`, `WalletActionDock`, `WalletAccountMenu`, `FiatCurrencyMenu`, `FiatCurrencyPanel`, `WalletStatusPill`, `TopBarPopover`, `AppToastHost`, `UpdatePrompt`, `ScreenshotToast`, `CallDock`, `EmptyState`, `BrandLogo`, `Skeleton`, `LoadingSpinner`, `ExclusiveActionRegion` | `ui/dashboard.rs`, `ui/side.rs`, `ui/chrome.rs`, `ui/primitives.rs`, `ui/platform_extras.rs`, `ui/mod.rs` | Ported (calls gated off by `p2pChatCalls` Labs flag) |
| **Send / receive / activity** | `SendPanel`, `AmountPad`, `ReceivePanel`, `AnimatedQr`, `ScanPanel`, `QrScanner`, `RecentActivity`, `PaymentFiltersPanel`, `PaymentDetailsPanel`, `ActivityJobRows`, `SigninApprovalRows`, `SwapActivityRow`, `PairingCodeEntry`, `AutoPayControls` | `ui/send.rs`, `ui/primitives.rs`, `ui/panels.rs`, `ui/devices.rs`, `ui/activity.rs`, `ui/permissions.rs` | Ported (camera capture gated with paste fallback; Activity row layout under active fix) |
| **Collectables / tokens** | `InventoryPanel`, `CollectionViewToggle`, `CollectableVerifyMark`, `CollectableDetailsPanel`, `SendCollectablePanel`, `BurnAssetPanel`, `CollectableSendingMark`, `FungibleTokenFace`, `DeferredModelViewer`, `AssetHistoryList`, `BntShelf`, `AssetIssuers`, `IssuerIdentityMark`, `DeferredImage`, `CollectFacepile`, `MiddleEllipsisName` | `ui/collectables.rs`, `ui/collectables_extra.rs`, `ui/artwork.rs`, `ui/primitives.rs` | Ported (GLB rendering landed `f7ef6ae0`) |
| **Friends / identity / messages** | `FriendsPanel`, `AddFriendPanel`, `FriendDetailsPanel`, `IdentityPanel`, `IdentityCards`, `PublicIdentitiesPanel`, `IdentityPublishReview`, `ProfileAvatar`, `ProfileIdenticon`, `ProfileFingerprint`, `PeerAvatar`, `MessagesPanel`, `ChatComposer`, `ChatSidebar`, `ChatThread`, `MessageBubble`, `NotesPanel` | `ui/friends.rs`, `ui/panels.rs`, `ui/permissions.rs`, `ui/primitives.rs`, `ui/chrome.rs`, `ui/messages.rs`, `ui/apps.rs` | Ported (chat/calls behind `p2pChatCalls` Labs flag) |
| **Apps / BRC-100** | `ConnectedAppsPanel`, `AppDetailsPanel`, `AppAvatar`, `ScopeIcon`, `GrantExpiryLine`, `ConnectPermissionDialog`, `ActionPermissionDialog`, `PermissionRequestPanel`, `PermissionDetailsPanel`, `PermissionItemPreview`, `ConnectScopesList`, `GrantDurationPicker`, `WalletRequestTemplate`, `AppBrowserPanel`, `AppBrowserTabSwitcher`, `AppLaunchPanel`, `AppLaunchMenu`, `AppLauncherGrid`, `AppsSearchBar`, `SettingsAndLaunchButton`, `ChartAppsPanel`, `ChartAppView` | `ui/apps.rs`, `ui/permissions.rs`, `ui/app_browser.rs`, `ui/panels.rs` | Ported (in-app browser behind `inAppBrowser` Labs flag; default system browser) |
| **Settings** | `SettingsPanel`, `SettingsNavRow`, `SettingsSection`, `SettingsControlRow`, `SettingsIconToggle`, `SettingsFiatDropdown`, `WalletHealthAlertBadge`, `WalletHealthPanel`, `ShortcutHint`, `LogViewerPanel`, `WalletBackupPanel`, `CreateKeysBackupPanel`, `KeySliceList`, `ImportPanel`, `ImportSecretForm`, `ImportSourceView`, `ImportItemBrowser`, `UnlockSettingsPanel`, `ConfirmPasswordGate`, `PasswordField`, `RecoverFromTxPanel`, `LabsPanel`, `StatechartsPanel`, `AboutHandCashPanel`, `SettingsFeatureAbout`, `DevKeysPanel`, `HistoryBackupPanel`, `HistoryBackupUrlField`, `HistoryRecoveryPanel`, `WipeWalletPanel`, `HandCashRecoveryPanel`, `GoogleEmailRecoveryMethods`, `GoogleLoginPanel`, `DeviceHandoffPanel`, `SigninEmailPanel`, `PairDevicePanel`, `NetworkPicker` | `ui/panels.rs`, `ui/primitives.rs`, `ui/auth.rs`, `ui/import.rs`, `ui/apps.rs`, `ui/devices.rs`, `ui/swaps.rs`, `health.rs` | Ported (Google OAuth recovery gated) |
| **Auth / onboarding / devices** | `AuthShell`, `AuthMeshBackground`, `OnboardEntryPanel`, `AuthEntryTaglines`, `AuthScreen`, `OnboardAcceptPanel`, `OnboardFiatPanel`, `OnboardProtectPanel`, `DeviceSignInPanel` | `ui/auth.rs`, `ui/devices.rs`, `native_ui/auth.rs` | Ported (24-word onboarding in `3bcf3ac2`) |
| **Swaps / coins** | `SwapPanel`, `SwapOffersPanel`, `SwapDetailPanel`, `SwapVisuals`, `CoinDepositDetails`, `CoinDepositProgress`, `TickerCoinSelector` | `ui/panels.rs`, `ui/swaps.rs`, `icons.rs` | Ported (P2P maker UX behind `p2pAtomicSwaps` Labs flag) |
| **Shared primitives** | `CommandConfirmPrompt`, `AsyncActionPrompt`, `CopyableError`, `SearchField`, `PanelFilter`, `SelectionCheckbox` | `ui/primitives.rs`, `ui/collectables.rs` | Ported |

## Related docs

- Source matrix: [`docs/rust-ui-parity-matrix.md`](../rust-ui-parity-matrix.md)
- Statechart plan: [`docs/rust-statechart-migration-plan.md`](../rust-statechart-migration-plan.md)
- Mobile ledger: [`docs/ledgers/rust-mobile-plan.md`](./rust-mobile-plan.md)
