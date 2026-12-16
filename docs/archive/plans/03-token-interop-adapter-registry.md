# Track 3: Cross-Wallet Token Interoperability (No BSV-21) & Pluggable TokenProtocolAdapter / PermissionModuleRegistry

**Task:** `task-1796488894303`  
**Date:** 2026-12-05  
**Scope:** Audit `/home/spider/Work/Misc/bsva-wallet` (`TokenProtocolAdapter`, `PermissionModuleRegistry`, 1Color/BRC-207 host module) alongside `HANDCASH-DESKTOP` (`src/wallet/bnt`, `assetBaskets.ts`, `assetProfiles.ts`, `itemAccess.ts`, `permissions.ts`, `brc100Handler.ts`, `packages/wallet-engine`, `native-desktop`); specify a cross-wallet token interoperability profile (**BNT/IPT, 1Sat/BRC-147/150, 1Color/BRC-162 — explicitly excluding BSV-21**); deliver a concrete file-by-file Wave 2 implementation blueprint.

---

## 1. Executive Summary

Token support across BRC-100 wallets today is fragmented along two axes:

1. **Hardcoded protocol dispatch.** In `HANDCASH-DESKTOP`, asset baskets (`src/wallet/assetBaskets.ts`), BRC-214 capability advertisement (`src/wallet/assetProfiles.ts`), BRC-100 view/spend gates (`src/wallet/permissions.ts`, `src/wallet/itemAccess.ts`, `src/wallet/brc100Handler.ts`), and Rust native bridge routing (`native-desktop/crates/handcash-app/src/brc100_native.rs`) each maintain separate hardcoded lists and `if/else` branches for `1sat`, `bntft`, `bntnft`, `iptft`, and `iptnft`. Adding a new token standard (such as 1Color / BRC-162 + BRC-207) requires editing a dozen unrelated files across TS and Rust.
2. **Unused engine extensibility.** `packages/wallet-engine/src/WalletPermissionsManager.ts` already supports pluggable `permissionModules?: Record<string, PermissionsModule>` with `p <scheme>` basket/label splitting (`splitLabelsByPermissionModule`), and `bsva-wallet` proves out both a clean `PermissionModuleRegistry` lifecycle (`createModule` / `dispose` / fail-closed storage guard) and a `TokenProtocolAdapter` script-dispatch seam. Neither seam is wired into `HANDCASH-DESKTOP` yet.

### Explicit Non-Goal: BSV-21 Exclusion Policy

**BSV-21 is explicitly excluded from this specification, from all active `TokenProtocolAdapter` / `PermissionModuleRegistry` registrations, and from Wave 2 implementation.**

- No `BSV21ProtocolAdapter`, no `p bsv21` permission module, and no `bsv21` entry in `listAssetProfiles()` may be registered in `HANDCASH-DESKTOP`.
- `'bsv21'` remains **strictly quarantined** inside `RETIRED_ASSET_BASKETS` (`src/wallet/assetBaskets.ts:17`) and SQLite burn-guard queries (`native-desktop/crates/handcash-storage/src/store.rs:898`) solely so legacy rows on existing wallets are never accidentally spent as plain BSV cash.
- **Audit bug to fix in Wave 2:** `native-desktop/crates/handcash-app/src/brc100_native.rs:1670-1674` still accepts `'bsv21'` in `resolve_brc100_storage_basket` as an active `p ` scheme. Wave 2 removes `bsv21` from active BRC-100 routing while keeping its burn-protection guard.

---

## 2. Codebase Audit

### 2.1 `bsva-wallet` (`/home/spider/Work/Misc/bsva-wallet`)

#### A. `TokenProtocolAdapter` & `TokenProtocolRegistry` (`MULTI-PROTOCOL-TOKENS.md:73-135, 380-464`)

| Area | Verified Source | Assessment |
|------|-----------------|------------|
| Core adapter contract | `MULTI-PROTOCOL-TOKENS.md:76-83` | Minimal cross-protocol interface: `id`, `basketName`, `displayName`, `transferSupported`, `parseOutput(scriptHex, ctx?)`, `transfer?(args)`. Clean separation of script detection from wallet UI. |
| Ordered script sniff | `MULTI-PROTOCOL-TOKENS.md:100-106` | `TokenProtocolRegistry.find(scriptHex, ctx)` walks adapters in cheapest-first order and returns the first match; `getById(id)` dispatches send flows without UI knowing protocol internals. |
| Per-protocol baskets | `MULTI-PROTOCOL-TOKENS.md:109-121` | `TOKEN_BASKETS` centralizes non-cash baskets so spendable-flag backfills and cash sweeps iterate one list instead of hardcoding names. |
| **Gaps for HandCash** | `MULTI-PROTOCOL-TOKENS.md:76-135` | (1) Includes STAS/DSTAS/BSV-21 — BSV-21 is excluded and STAS/DSTAS are out of scope for BRC-251/1Sat/1Color interop. (2) No BRC-214 `AssetProfile` projection. (3) No `PermissionModule` or `p <scheme>` linkage. (4) No provenance/authenticity verification hook (needed for BRC-150 and BRC-251/255). (5) No receipt `internalize` or `inputGuard` hook to prevent apps from hijacking token inputs in raw `createAction`. |

#### B. `PermissionModuleRegistry` & 1Color Host Module (`src/lib/permissionModules/*`, `PermissionQueueManager.ts:206, 1055`, `WalletContext.tsx:316`)

| Area | Verified Source | Assessment |
|------|-----------------|------------|
| Module definition & lifecycle | `src/lib/permissionModules/types.ts:62-75` | `PermissionModuleDefinition` (`id`, `label`, `enabledByDefault`, `createModule(args)`, `dispose?(module)`, `Prompt?`) cleanly decouples module construction from `WalletPermissionsManager`. `PermissionQueueManager` guarantees `dispose()` runs once on wallet rebuild/close. |
| Registry & self-healing defaults | `src/lib/permissionModules/registry.ts:3-37` | `buildPermissionModuleRegistry` provides O(1) lookup by id and `restoreEnabledPermissionModules` ensures default-enabled modules cannot be silently dropped by older saved configs. |
| Runtime context injection | `src/lib/permissionModules/types.ts:19-48` | `PermissionModuleContext` passes `identityKey`, `chain`, `settings`, live `isLocalStorageActive()`, `managedWallet()`, and `messageBox()`. Avoids global singletons for wallet state. |
| Fail-closed 1Color host wrapper | `src/lib/permissionModules/color.ts:135-290` | **Strongest pattern to adopt:** (1) When remote storage is active, returns `refusingColorModule()` throwing `ColorLocalStorageRequiredError` (`ERR_COLOR_LOCAL_STORAGE_REQUIRED`) without crashing wallet open. (2) `storageGuardedModule` wraps `handleRequest`/`onRequest` with live `isLocalStorageActive()` checks and hides `capabilities` when refused. (3) Deduplicates and validates configured Mandala overlays fail-closed. (4) Uses an in-process `HostLedger` + broadcast guard (`releaseDrain.ts`) so BRC-162 transactions are held until Mandala sigma settlement is verified. (5) `dispose()` tears down timers, `online` listeners, and read grants. |
| **Gaps for HandCash** | `src/lib/permissionModules/types.ts:7-16`, `color.ts:255-260` | (1) `PermissionPromptProps` is coupled to MUI (`PaletteMode`) and imperative React callbacks — violates HandCash's Aeon + XState north star (`.cursor/rules/aeon-ui.mdc`). (2) `@bsv/mandala` relies on module-global state (`configureMandala`), limiting active settlement to the first configured overlay. (3) Profile-free SHIP 1Color assets have no ledger settlement entry and stay held by the broadcast guard (explicitly noted gap in `color.ts:35-38`). |

---

### 2.2 `HANDCASH-DESKTOP` (TS + `packages/wallet-engine` + Rust `native-desktop`)

| Layer | Verified Source | Current State & Gaps |
|-------|-----------------|----------------------|
| Asset baskets | `src/wallet/assetBaskets.ts:1-66` | Defines active baskets (`1sat`, `bntft`, `bntnft`, `iptft`, `iptnft`) and `RETIRED_ASSET_BASKETS` (`bsv21`, `p2pft`, `p2pnft`, `csft`, `csnft`). **Gap:** `isTokenFilingBasket` and `isTokenPermissionScheme` only recognize `bntft` (ignoring `bntnft`, `iptft`, `iptnft`, and future `color`); `TOKEN_BASKETS` only lists `[TOKEN_BASKET]`. |
| BRC-214 asset profiles | `src/wallet/assetProfiles.ts:46-88` | Statically freezes `ASSET_PROFILES` (`bsv`, `coin:*`, `arc-usd`, `1sat`, `bntft`, `bntnft`, `iptft`, `iptnft`). **Gap:** Not driven by a protocol registry; adding 1Color (`color`) or toggling a module requires manual edits here. |
| Permission gates | `src/wallet/permissions.ts:1728-1900`, `src/wallet/itemAccess.ts:1-500` | Three separate view-approval functions (`requestItemViewApproval`, `requestTokenViewApproval`, `requestCountersignedViewApproval`) duplicate prompt-coalescing and grant-merging logic. |
| BRC-100 HTTP handler | `src/wallet/brc100Handler.ts:375-445, 1650-1705` | Branches manually (`if (countersignedViewRequest) ... else if (isTokenViewBasket) ... else if (isItemBasket)`). `bntInputOf` (`:393-415`) scans only `['bntft', 'bntnft']` — misses `iptft`/`iptnft` and any registered token protocol. |
| Wallet engine permissions | `packages/wallet-engine/src/WalletPermissionsManager.ts:444, 749, 4879` | **Already supports** `permissionModules?: Record<string, PermissionsModule>` and `p <scheme>` label/basket splitting. Currently unused by HandCash Desktop's bridge layer. |
| BNT/IPT wallet layer | `src/wallet/bnt/*` | Mature client-side BRC-251/253/255 implementation (`script.ts`, `proof.ts`, `validity.ts`, `wallet.ts`, `release.ts`, `heldAssets.ts`). Ready to wrap behind `BntProtocolAdapter` and `IptProtocolAdapter`. |
| 1Sat provenance layer | `src/wallet/oneSatProvenance.ts`, `src/wallet/oneSatAuthenticity.ts` | Authoritative BRC-150 v2 verification and fixed authenticity order (complete BRC-150 -> indexer `unproven`; withdrawn BRC-156 never revived). Ready to wrap behind `OneSatProtocolAdapter`. |
| Rust native BRC-100 | `native-desktop/crates/handcash-app/src/brc100_native.rs:413, 849, 945, 1665-1680, 2364` | Hardcodes basket lists (`bntft`, `bntnft`, `iptft`, `iptnft`) and prompt copy (`Some('1sat') => 'View collectables'`). **Bug:** `resolve_brc100_storage_basket` (`:1670-1674`) still accepts `'bsv21'` as an active `p ` scheme. |
| Rust permission parity | `native-desktop/crates/handcash-machines/src/permission_decision.rs`, `tests/permission_parity.rs` | Existing Rust state machine + parity test suite for permission prompts — the right home for chart-driven module prompt states. |

---

## 3. Cross-Wallet Token Interoperability Profile (Draft BRC-264, No BSV-21)

To allow HandCash Desktop/Mobile, BSVA Wallet, and third-party BRC-100 apps to hold, view, verify, and transfer tokens across wallets without vendor lock-in, wallets implementing this profile standardize four active token families (**BNT**, **IPT**, **1Sat**, **1Color**) and explicitly exclude **BSV-21**.

### 3.1 Normative Protocol Matrix

| Dimension | BNT (`bntft` / `bntnft`) | IPT (`iptft` / `iptnft`) | 1Sat (`1sat`) | 1Color (`color`) |
|-----------|--------------------------|--------------------------|---------------|------------------|
| **Governing BRCs** | BRC-251, BRC-252 (step proofs), BRC-255 (compact) | BRC-251, BRC-253 (countersigned), BRC-255 | BRC-147, BRC-150 (v2 provenance), BRC-165 | BRC-162 (Mandala/1Color), BRC-207 (wallet module), BRC-175 (offline P2P) |
| **BNT compliant (`bnt`)** | `true` (all 6 BRC-251 tests) | `false` (issuer countersign clause) | `false` (1-sat ordinal continuity) | `false` (overlay/issuer profile or SHIP) |
| **Locking script prefix** | 3-byte `626e74` (`'bnt'`) deploy, or 23-byte `'bnt' || hash160(assetId)` held/authority | 3-byte `697074` (`'ipt'`) deploy, or 23-byte `'ipt' || hash160(assetId)` held/authority + issuer clause | `OP_FALSE OP_IF 'ord' ... OP_ENDIF` envelope on 1-sat output | BRC-162 leading 36-byte push (tokenId) or `OP_0` (deploy) |
| **Storage basket(s)** | `bntft` (FT), `bntnft` (NFT) | `iptft` (FT), `iptnft` (NFT) | `1sat` | `color` (module-managed) |
| **Filing tag format** | `bntft:<40-hex>`, `bntnft:<40-hex>` + `bnt` | `iptft:<40-hex>`, `iptnft:<40-hex>` + `ipt` | BRC-164 / BRC-150 origin tags + local remittance metadata | Module-scoped `color.v1.*` tags + `HostLedger` state |
| **BRC-100 `p ` scheme** | `p bntft`, `p bntnft` | `p iptft`, `p iptnft` | `p 1sat` | `p color` |
| **Spending scope** | `per-action` (never auto-pay; BNT moves via adapter/dedicated transfer) | `per-action` (user approval + issuer countersign) | `per-action` (`p 1sat input id` label + held-row check) | `per-action` (BRC-207 consent gate with resolved asset display) |
| **BRC-214 `listAssetProfiles` id** | `bntft`, `bntnft` | `iptft`, `iptnft` | `1sat` | `color` (advertised **only** when module is active and local storage guard holds) |
| **Authenticity & validity** | Client-side SPV DAG walk back to deploy (or BRC-252 step proof); zero indexer trust | Same DAG walk + issuer signature verification on every hop | Fixed order (`oneSatAuthenticity.ts`): complete BRC-150 v2 proof -> indexer identity marked `unproven`. **No BRC-156.** | Mandala sigma verification under configured overlay key `K` (fail-closed if unconfigured); SHIP fallback clearly marked non-Mandala |
| **P2P delivery & backup** | BRC-33/78 MessageBox or BRC-246 live link + AtomicBEEF (`internalizeAction`) + BRC-39 history backup | Same + issuer countersign round-trip | Remittance in local `customInstructions` (never P2PKH lock) + BRC-39 history backup | MessageBox `mandala-color` v4 hand-overs + local `HostLedger` + broadcast guard drain on `settled` |

### 3.2 Script Disjointness Guarantee

All four active protocols have **mutually disjoint** canonical locking-script prefixes, so deterministic ordered sniffing (`TokenProtocolRegistry.findByScript`) is unambiguous and O(1):

1. **BNT (`bntft`/`bntnft`):** First push is exact 3 bytes `626e74` (deploy) or exact 23 bytes `626e74 || <20-byte id>` (held/authority).
2. **IPT (`iptft`/`iptnft`):** First push is exact 3 bytes `697074` (deploy) or exact 23 bytes `697074 || <20-byte id>` (held/authority).
3. **1Color (`color`):** First push is exact 36 bytes (BRC-162 token id) or `OP_0` (BRC-162 deploy) — explicitly disjoint from BRC-255 (`docs/bsva/brcs/tokens/0255.md:66`).
4. **1Sat (`1sat`):** `OP_FALSE OP_IF <3:'ord'>` inscription envelope (`handcash_bitcoin::ord::has_ord_envelope`).

### 3.3 Cross-Wallet Interoperability Rules

1. **Capability discovery first (BRC-214):** Apps MUST call `listAssetProfiles()` to discover which token families a wallet supports (`1sat`, `bntft`, `bntnft`, `iptft`, `iptnft`, `color`). A wallet MUST omit `color` when its local broadcast guard is inactive (e.g., remote storage or no configured Mandala overlay when strict mode is active) and MUST NEVER advertise `bsv21`.
2. **Uniform `p <scheme>` view semantics (BRC-99 / BRC-165):**
   - `p <scheme> id <id>` is a narrow single-row lookup (no full-inventory prompt; response filtered to that exact id).
   - `p <scheme> all` or plain `<basket>` prompts once per origin for third-party apps; third-party `all` grants are narrowed to concrete held ids/tickers (matching `permissions.ts:1756-1844`).
   - Payment / auto-pay budgets NEVER cover viewing or spending any token basket.
3. **Strict input-hijack protection:** Every registered `TokenProtocolAdapter` provides an `inputGuard` invoked before `createAction` / `signAction` signs app-supplied inputs. If an app attempts to spend a wallet-held token UTXO outside that protocol's authorized spend path (e.g., spending a BNT/IPT/1Color tip via raw `createAction`), the wallet fails closed.
4. **Retired-basket burn guard:** `RETIRED_ASSET_BASKETS` (`bsv21`, `p2pft`, `p2pnft`, `csft`, `csnft`) are unioned into `isAssetFilingBasket()` in both TS and Rust so chain ingest, change heal, and BSV spend selection never touch them, while BRC-100 `p ` routers reject `bsv21` with `UNSUPPORTED_SCHEME`.

---

## 4. Architecture: Pluggable `TokenProtocolAdapter` & `PermissionModuleRegistry`

### 4.1 `TokenProtocolAdapter` & `TokenProtocolRegistry`

Located in `src/wallet/tokens/` (TS) with a trait mirror in `native-desktop/crates/handcash-engine/src/token_protocol.rs` (Rust):

```ts
export type TokenProtocolId = '1sat' | 'bntft' | 'bntnft' | 'iptft' | 'iptnft' | 'color'

export interface ParsedTokenOutput {
  protocolId: TokenProtocolId
  basket: string
  assetId: string            // 40-hex (BNT/IPT), origin outpoint (1Sat), 36-byte hex (1Color)
  kind: 'ft' | 'nft' | 'authority'
  amount: bigint             // 1n for NFTs
  decimals?: number
  symbol?: string
  authenticity: 'proven' | 'unproven' | 'pending_settlement'
}

export interface TokenTransferRequest {
  assetId: string
  recipient: string          // identityKey / handle / paymail / lockingScript per protocol
  amount?: bigint
  outpoints?: string[]       // explicit tip selection for NFTs / specific UTXOs
  memo?: string
}

export interface TokenTransferResult {
  txid: string
  beef?: number[]
  settlementState: 'broadcast' | 'held_for_settlement'
}

export interface TokenProtocolAdapter {
  readonly id: TokenProtocolId
  readonly baskets: readonly string[]
  readonly permissionSchemes: readonly string[]
  readonly displayName: string
  readonly sniffPriority: number   // lower runs first: bnt(10) -> ipt(20) -> color(30) -> 1sat(40)

  /** BRC-214 profile(s) emitted by listAssetProfiles() when active. */
  assetProfiles(ctx: TokenRuntimeContext): AssetProfile[]

  /** Fast synchronous prefix check before full parse. */
  matchesScript(lockingScriptHex: string): boolean

  /** Full protocol-specific script + remittance parse (no network required). */
  parseOutput(input: {
    outpoint: string
    satoshis: number
    lockingScriptHex: string
    tags?: readonly string[]
    customInstructions?: string
  }): Promise<ParsedTokenOutput | null>

  /** Prevent raw app createAction from reserving or spending protected token UTXOs. */
  validateAppActionInputs?(input: {
    wallet: WalletInterface
    method: 'createAction' | 'signAction'
    args: unknown
    originator?: string
  }): Promise<{ ok: true } | { ok: false; code: string; reason: string }>

  /** Protocol-specific transfer (runs inside runExclusiveSpend + spendGuard). */
  transfer?(ctx: TokenRuntimeContext, req: TokenTransferRequest): Promise<TokenTransferResult>

  /** Protocol-specific receipt ingestion (BRC-95 AtomicBEEF + remittance). */
  internalizeReceipt?(ctx: TokenRuntimeContext, receipt: unknown): Promise<{ txid: string }>
}
```

**Registry invariants (`TokenProtocolRegistry`):**
- Rejects duplicate `id`, overlapping `baskets`, overlapping `permissionSchemes`, or any adapter attempting to register a retired basket (`bsv21`, `p2pft`, `p2pnft`, `csft`, `csnft`).
- `allProtectedBaskets()` returns the union of all registered adapter baskets **plus** `RETIRED_ASSET_BASKETS` — single source of truth for `isAssetFilingBasket()`.
- `listAssetProfiles(ctx)` aggregates `adapter.assetProfiles(ctx)` alongside non-token payment profiles (`bsv`, `coin:*`, `arc-usd`).

### 4.2 `PermissionModuleRegistry` (Aeon + XState + `WalletPermissionsManager`)

Located in `src/wallet/permissionModules/` (TS) and mirrored in `native-desktop/crates/handcash-app/src/permission_modules.rs` (Rust):

```ts
export type ModulePromptDescriptor = {
  scheme: string
  kind: 'view' | 'spend' | 'countersign' | 'settlement'
  origin: string
  title: string
  summary: string
  details: string[]
  assetBadge?: { symbol?: string; amount?: string; authenticity: 'proven' | 'unproven' }
}

export type HandCashPermissionModuleContext = {
  identityKey: string
  network: 'main' | 'test'
  isLocalStorageActive: () => Promise<boolean>   // fail-closed for 1Color broadcast guard
  isAccountHeldLocally: () => Promise<boolean>   // BRC-249 holding freshness check
  requestPrompt: (descriptor: ModulePromptDescriptor) => Promise<'allow' | 'deny'>
  messageBox?: () => HostMessageBox | undefined
  mandalaOverlays?: ReadonlyArray<{ url: string; identityKey: string }>
}

export interface HandCashPermissionModuleDefinition {
  readonly id: string
  readonly schemes: readonly string[]             // e.g. ['1sat'], ['bntft','bntnft'], ['color']
  readonly label: string
  readonly enabledByDefault: boolean
  createModule(args: {
    wallet: WalletInterface
    adminOriginator: string
    context: HandCashPermissionModuleContext
  }): HandCashPermissionModule
  dispose?(module: HandCashPermissionModule): void
}

export interface HandCashPermissionModule extends PermissionsModule {
  readonly schemes: readonly string[]
  /** Dynamic capabilities merged into /manifest.json and getVersion. */
  capabilities?(): Record<string, unknown>
  /** Filter listOutputs response according to this origin's granted scope. */
  filterOutputs?(origin: string | undefined, requestArgs: unknown, outputs: unknown[]): unknown[]
  dispose(): void
}
```

**Why this fits HandCash's North Stars:**
1. **Aeon / XState UI compliance:** Modules never mount MUI dialogs or React `useState` modals. Instead they call `context.requestPrompt(descriptor)`, which feeds the existing XState permission prompt queue (`permissionDecisionMachine` in TS and `handcash-machines/src/permission_decision.rs` in Rust).
2. **Direct `WalletPermissionsManager` integration:** `PermissionModuleRegistry.buildManagerModules(...)` produces the `Record<string, PermissionsModule>` map already expected by `packages/wallet-engine/src/WalletPermissionsManager.ts:444`, eliminating the parallel `if/else` chains in `brc100Handler.ts`.
3. **Deterministic lifecycle:** `disposeAll()` runs on wallet lock, account switch, or shutdown (matching `bsva-wallet`'s `PermissionQueueManager.ts:206` guarantee), ensuring timers, MessageBox pollers, and 1Color broadcast-guard subscriptions never leak across accounts or displaced BRC-249 holders.
4. **Wallet-layer safety:**
   - **Holding guard (BRC-249):** Every module checks `isAccountHeldLocally()` before signing or releasing; displaced accounts never broadcast or upload.
   - **1Color broadcast guard (BRC-207):** Follows `bsva-wallet/src/lib/permissionModules/color.ts` — fails closed with `ERR_COLOR_LOCAL_STORAGE_REQUIRED` when storage is non-local or no Mandala overlay is configured; holds BRC-162 broadcasts until the local `HostLedger` verifies sigma settlement.
   - **No BSV-21:** `PermissionModuleRegistry` explicitly rejects registration of `bsv21` as a module id or scheme.

---

## 5. Concrete File-by-File Wave 2 Implementation Plan

### Phase A — Core Registries & BSV-21 Quarantine Cleanup

| Action | File | Responsibility |
|--------|------|----------------|
| **New** | `src/wallet/tokens/types.ts` | `TokenProtocolId`, `ParsedTokenOutput`, `TokenTransferRequest/Result`, `TokenProtocolAdapter`, `TokenRuntimeContext`. |
| **New** | `src/wallet/tokens/registry.ts` | `TokenProtocolRegistry` (`register`, `findByScript`, `getById`, `getByBasket`, `getByScheme`, `allProtectedBaskets`, `listAssetProfiles`). Hard-rejects retired baskets (`bsv21`, etc.). |
| **New** | `src/wallet/permissionModules/types.ts` | `ModulePromptDescriptor`, `HandCashPermissionModuleContext`, `HandCashPermissionModuleDefinition`, `HandCashPermissionModule`. |
| **New** | `src/wallet/permissionModules/registry.ts` | `buildPermissionModuleRegistry` + `restoreEnabledPermissionModules` + `disposeAll()` lifecycle tracker; rejects `bsv21`. |
| **Modify** | `src/wallet/assetBaskets.ts` | Derive `isAssetFilingBasket`, `isTokenFilingBasket`, and `isTokenPermissionScheme` from `TokenProtocolRegistry` + `RETIRED_ASSET_BASKETS`; keep `bsv21` strictly in `RETIRED_ASSET_BASKETS`. |
| **Modify** | `src/wallet/assetProfiles.ts` | Compose `listAssetProfiles()` dynamically from payment profiles (`bsv`, `coin:*`, `arc-usd`) + `defaultTokenProtocolRegistry.listAssetProfiles(ctx)`. |

### Phase B — Built-in Protocol Adapters & Permission Modules

| Action | File | Responsibility |
|--------|------|----------------|
| **New** | `src/wallet/tokens/adapters/bntAdapter.ts` | `BntProtocolAdapter` (`bntft`, `bntnft`): wraps `src/wallet/bnt/script.ts`, `proof.ts`, `validity.ts`, `wallet.ts`; implements `validateAppActionInputs` replacing hardcoded `bntInputOf`. |
| **New** | `src/wallet/tokens/adapters/iptAdapter.ts` | `IptProtocolAdapter` (`iptft`, `iptnft`): wraps BRC-253 countersigned BNT layout, issuer-clause validation, and `validateAppActionInputs`. |
| **New** | `src/wallet/tokens/adapters/oneSatAdapter.ts` | `OneSatProtocolAdapter` (`1sat`): wraps `oneSatProvenance.ts` + `oneSatAuthenticity.ts` (BRC-147/150/165 only; never BRC-156) + held-row custody check (`item-send-custody-row` invariant). |
| **New** | `src/wallet/tokens/adapters/colorAdapter.ts` | `ColorProtocolAdapter` (`color`): BRC-162 script prefix detector (`36-byte push` / `OP_0`), fail-closed Mandala overlay profile check, delegates spend/receipt to 1Color module. |
| **New** | `src/wallet/tokens/index.ts` | Default `tokenProtocolRegistry` singleton registering `bnt` -> `ipt` -> `color` -> `1sat` in sniff-priority order. |
| **New** | `src/wallet/permissionModules/oneSatModule.ts` | Wraps `itemAccess.ts` (`p 1sat`) into `HandCashPermissionModuleDefinition` with `filterOutputs` and Aeon prompt descriptors. |
| **New** | `src/wallet/permissionModules/bntModule.ts` | Wraps `p bntft` / `p bntnft` view/spend gates into `HandCashPermissionModuleDefinition`. |
| **New** | `src/wallet/permissionModules/iptModule.ts` | Wraps `p iptft` / `p iptnft` (`requestCountersignedViewApproval`) into `HandCashPermissionModuleDefinition`. |
| **New** | `src/wallet/permissionModules/colorModule.ts` | Port of `bsva-wallet`'s fail-closed 1Color BRC-207 host module (`ERR_COLOR_LOCAL_STORAGE_REQUIRED`, `HostLedger` in `durableStorage.ts` append-only segments, broadcast guard drain, `dispose()`), emitting Aeon `ModulePromptDescriptor` instead of MUI. |
| **New** | `src/wallet/permissionModules/index.ts` | Default `permissionModuleRegistry` exporting `[oneSatPermissionModule, bntPermissionModule, iptPermissionModule, colorPermissionModule]`. |

### Phase C — BRC-100 Handler, Permissions & UI Prompt Cutover

| Action | File | Responsibility |
|--------|------|----------------|
| **Modify** | `src/wallet/permissions.ts` | Replace duplicated prompt-coalescing boilerplate in `requestItemViewApproval`, `requestTokenViewApproval`, `requestCountersignedViewApproval` with unified `requestModulePrompt(descriptor)` backed by `permissionDecisionMachine`. |
| **Modify** | `src/wallet/brc100Handler.ts` | (1) Route `listOutputs` `p <scheme>` gating and response filtering through `permissionModuleRegistry.resolveScheme(basket)`. (2) Replace hardcoded `bntInputOf` (`:393-415`) with `tokenProtocolRegistry.validateAllAppActionInputs(...)`. (3) Wire `permissionModuleRegistry.disposeAll()` into wallet lock/switch teardown. |
| **Modify** | `src/wallet/session.ts` | Instantiate and dispose per-session `PermissionModuleRegistry` instances alongside the active Toolbox session (and tear down on BRC-249 displacement). |
| **Modify** | `src/machines/machineManifest.ts` & permission prompt machine | Add typed `MODULE_PROMPT` payload fields (`scheme`, `assetBadge`) to existing permission decision chart; keep `aeonAdherence.test.ts` allowlist unchanged. |

### Phase D — Rust `native-desktop` Parity

| Action | File | Responsibility |
|--------|------|----------------|
| **New** | `native-desktop/crates/handcash-engine/src/token_protocol.rs` | Rust `TokenProtocolAdapter` trait + `TokenProtocolRegistry` (`bntft`, `bntnft`, `iptft`, `iptnft`, `1sat`, `color`) with `sniff_script`, `is_protected_basket` (includes `RETIRED_ASSET_BASKETS`), and `asset_profiles()`. |
| **New** | `native-desktop/crates/handcash-app/src/permission_modules.rs` | Rust `PermissionModule` trait + `PermissionModuleRegistry` for `p <scheme>` view/spend authorization, prompt descriptor building, and `dispose()` on lock/switch. |
| **Modify** | `native-desktop/crates/handcash-app/src/brc100_native.rs` | (1) **Remove `'bsv21'` from `resolve_brc100_storage_basket` (`:1670-1674`)** — reject `p bsv21` with `400 UNSUPPORTED_SCHEME`. (2) Delegate `listOutputs` (`:845-965`), `createAction` input guards, and prompt copy (`:413, :2364`) to `PermissionModuleRegistry` + `TokenProtocolRegistry`. (3) Add `listAssetProfiles` parity returning registry-driven profiles. |
| **Modify** | `native-desktop/crates/handcash-machines/src/permission_decision.rs` | Support generic `ModulePrompt` metadata (`scheme`, `authenticity`, `asset_badge`) with 1:1 parity to TS `permissionDecisionMachine`. |
| **Modify** | `native-desktop/crates/handcash-storage/src/store.rs` | Keep `'bsv21'` in burn-protection `WHERE u.basket IN (...)` (`:898`) with explicit comment marking it retired/read-only. |

### Phase E — Cross-Wallet Interoperability & Regression Tests

| Action | File | Responsibility |
|--------|------|----------------|
| **New** | `src/wallet/tokens/registry.test.ts` | Disjoint script-sniff vectors (BNT, IPT, 1Sat, 1Color), duplicate-id/basket rejection, explicit BSV-21 registration rejection, `RETIRED_ASSET_BASKETS` burn-guard check. |
| **New** | `src/wallet/permissionModules/registry.test.ts` | `restoreEnabledPermissionModules`, `disposeAll()` idempotency, 1Color fail-closed (`ERR_COLOR_LOCAL_STORAGE_REQUIRED` on remote storage / missing overlay), BRC-249 non-holder refusal, `p bsv21` rejection. |
| **Modify** | `src/wallet/tokenViewGate.test.ts`, `src/wallet/itemAccess.test.ts`, `src/wallet/bntPermission.test.ts` | Verify zero regression for `p 1sat`, `p bntft`, `p bntnft`, `p iptft`, `p iptnft` after registry cutover. |
| **Modify** | `native-desktop/crates/handcash-machines/tests/permission_parity.rs` | Add Rust-TS parity assertions for module prompt descriptors and `p bsv21` rejection. |

---

## 6. Verification & Acceptance Criteria for Wave 2

1. **Zero BSV-21 leakage:**
   - `listAssetProfiles()` in both TS and Rust never contains `bsv21`.
   - `listOutputs({ basket: 'p bsv21 all' })` and `listOutputs({ basket: 'bsv21' })` are rejected as unsupported schemes in both TS and Rust, while `isAssetFilingBasket('bsv21') === true` preserves legacy UTXO burn protection.
2. **Pluggable parity:** Adding a mock adapter + permission module in unit tests automatically surfaces its BRC-214 profile, script sniffing, `p <scheme>` view prompt, and `createAction` input guard with zero changes to `brc100Handler.ts` or `brc100_native.rs`.
3. **Fail-closed 1Color:** `colorPermissionModule` refuses `p color` with `ERR_COLOR_LOCAL_STORAGE_REQUIRED` whenever `isLocalStorageActive()` is false or rejecting, hides its capability from `listAssetProfiles()`, and tears down all timers/listeners on `dispose()`.
4. **Test commands (Wave 2 gate):**
   - `npx vitest run src/wallet/tokens/ src/wallet/permissionModules/ src/wallet/tokenViewGate.test.ts src/wallet/itemAccess.test.ts src/wallet/bntPermission.test.ts src/machines/aeonAdherence.test.ts`
   - `cargo test --manifest-path native-desktop/Cargo.toml -p handcash-machines -p handcash-engine -p handcash-app permission`
