# Track 5: WebRTPay Direct Payments, ARC SSE Streaming, Sync Observability & Argon2id Streamed Offline Archives

**Status:** Audit complete · Wave 2 implementation blueprint  
**Task:** `task-1796488894776`  
**Audited repositories:**
- `/home/spider/Work/Misc/bsva-wallet` (WebRTPay direct payments, ARC SSE status streaming, Argon2id streamed offline archives)
- `/home/spider/Work/Misc/1sat-wallet` (Sync observability & allowlist-only runtime diagnostics)
- `/home/spider/Work/handcash/HANDCASH-DESKTOP` (`src/` TypeScript `@handcash/wallet-ui` + `native-desktop/` Rust workspace)

---

## 1. Executive Summary

A line-by-line audit shows that **HandCash Desktop already ships substantial foundations across all four Track 5 pillars** — considerably more than external competitor summaries assume:

1. **WebRTPay / BRC-246:** `@bsv/webrtpay` is already integrated in TypeScript for both BRC-246 direct sessions (`src/wallet/directSession/{session,channel,signal,boxPoller}.ts` for chat/calls and `vaultLink.ts`) and **inbound** `webrtpay/1` direct payments (`src/wallet/directPayments.ts`, `src/wallet/directSession/payments.ts`), complete with BRC-249 displacement refusal.
2. **ARC SSE:** `src/wallet/arcStatusMap.ts`, `src/wallet/arcadeV2.ts`, and `src/wallet/arcadeIntegration.ts` already implement ARC status mapping, recursive ancestor rejection analysis, callback token persistence, and an `eventsource` v3 monitor adapter — **but SSE is deliberately stripped at boot** (`arcadeV2.ts:300-301`) and `wireArcadeMonitor` is currently test-only.
3. **Sync Observability:** `src/wallet/walletCoordinator.ts`, `src/machines/walletStatusMachine.ts`, `src/wallet/dependencyHealth.ts`, `native-desktop/crates/handcash-app/src/health.rs`, and `native-desktop/crates/handcash-engine/src/background.rs` (`BackgroundStats`) already provide aggregate status states, upstream HTTP probes, and Rust background counters.
4. **Argon2id Offline Archives:** `src/wallet/brc38StreamExport.ts`, `src/wallet/argon2.worker.ts`, `src/wallet/argon2WorkerBackend.ts`, `src/wallet/brc39.worker.ts`, `src/wallet/brc39Encrypt.ts`, `src/wallet/brc39LocalArchive.ts`, `native-desktop/src/brc39_archive.rs`, `native-desktop/crates/handcash-primitives/src/brc39.rs`, and `native-desktop/crates/handcash-storage/src/brc38_{export,import}.rs` already implement cursor-based BRC-38 export, off-main-thread Argon2id + AES-256-GCM-32 (`WDAT`), and atomic write-once local snapshot storage.

**The real gaps are concrete, targeted, and high-leverage:**
- **WebRTPay:** Outbound direct payment sending, stateless WebSocket relay + TURN credential vending + QR offer/answer code exchange, WebRTC LAN/VPN IP privacy policy, durable pre-broadcast direct outbox / kept-receipt retry, and pure-Rust `native-desktop` WebRTC/BRC-246 support.
- **ARC SSE:** Re-enabling SSE in live boot behind a clean opt-in/auto-fallback switch, fixing the `eventsource@3` DOM `MessageEvent` own-property bug (`asPlainEvent`), scoping SSE resume cursors by `(identityKey, chain)` with coalesced UI refresh, and adding a native Rust `GET /events` SSE client in `handcash-net` + `handcash-engine`.
- **Sync Observability:** Per-task structured sync ledger (`SyncTasksState` where `failed > 0` is explicitly `failed`), allowlist-only typed `RuntimeDiagnostics` ring buffer with error-boundary correlation IDs (zero free-form secret surface), and a unified Sync & Transport Diagnostics panel in both TS and `handcash-aeon`.
- **Argon2id Streamed Offline Archives:** True chunked streaming AES-GCM + incremental JSON parsing with `AbortSignal` cancellation and atomic staged SQLite restore (removing single-buffer memory ceilings on 10k+ inscription wallets), plus a user-facing file-picker Export/Import `.brc39` archive flow for 100% cloud-free air-gapped backups.

---

## 2. Already Shipped vs. Real Gap Matrix

| Area | Capability | Reference Implementation | HANDCASH-DESKTOP (TS) | `native-desktop` (Rust) | Verdict |
|---|---|---|---|---|---|
| **1. WebRTPay / BRC-246** | BRC-246 authenticated WebRTC data channel (`webrtpay/1` handshake, DTLS binding, replay cache, glare) | `bsva-wallet` uses `@bsv/webrtpay` (`DirectPayClient`) | **Shipped:** `src/wallet/directSession/{session,channel,signal,boxPoller}.ts`, `src/wallet/vaultLink.ts` (`webrtpay_messages`, `vault-link`) | **Gap:** `p2p_chat_calls.rs` & `device_peer.rs` use HTTP BRC-33 messagebox / LAN HTTP only; no WebRTC data channel | **Shipped (TS) / Gap (Rust)** |
| **1. WebRTPay / BRC-246** | Inbound `webrtpay/1` direct payments (`webrtpay_signals`) | `bsva-wallet/src/lib/services/DirectPayManager.ts` | **Shipped:** `src/wallet/directPayments.ts` + `src/wallet/directSession/payments.ts` (`receiveDirectPayments` -> `internalizeBrc29Payment` + BRC-249 displacement check), started in `accountLocalStores.ts:60` | **Gap:** No native `webrtpay/1` receiver | **Shipped (TS) / Gap (Rust)** |
| **1. WebRTPay / BRC-246** | Outbound `webrtpay/1` direct payments with fallback to MessageBox | `bsva-wallet/src/lib/services/DirectPayManager.ts`, `Payments/{directPayments,delivery,outbox}.ts` | **Gap:** `DirectPayClient` is only instantiated for receive (`payments.ts:112`); zero outbound `DirectPayClient.send` call sites | **Gap:** None | **Real Gap (TS + Rust)** |
| **1. WebRTPay / BRC-246** | Stateless WebSocket `RelaySignaler` + TURN credential vending + in-person QR offer/answer codes | `bsva-wallet` (`RelaySignaler` default + fallback to `MessageBoxSignaler`, `docs/webrtc-direct-payments-design.md`) | **Gap:** Polled `createBoxSignaler` only; hardcoded public STUN (`stun.cloudflare.com`, `stun.l.google.com`); no TURN, no relay, no QR code exchange | **Gap:** None | **Real Gap (TS + Rust)** |
| **1. WebRTPay / BRC-246** | WebRTC IP/LAN privacy guard (`setPermissionCheckHandler` + `setWebRTCIPHandlingPolicy`) | `bsva-wallet/electron/webrtcPrivacy.ts` (`hideLocalAddressesFromWebRtc`, `shareLocalAddressWithWebRtc`) | **Gap:** No permission-check deny for `'media'` or WebRTC IP policy toggle in shell/settings | **N/A** (native Rust ICE config needs explicit interface/mDNS filter when WebRTC lands) | **Real Gap (TS + Rust)** |
| **1. WebRTPay / BRC-246** | Durable pre-broadcast direct payment outbox & kept-receipt background retry | `bsva-wallet/src/lib/pages/Dashboard/Payments/{outbox,directReceipts,KeptDirectPayments}.ts` | **Partial:** Notice journal exists for BRC-29 (`p2pNoticeJournal.ts`), but no direct-pay token outbox or kept-receipt retry queue for acknowledged-but-uninternalized direct payments | **Gap:** None | **Real Gap (TS + Rust)** |
| **2. ARC SSE** | ARC status code mapping, rejection vs. double-spend recovery policy, recursive ancestor rejection | `bsva-wallet/electron/arcade.ts` | **Shipped:** `src/wallet/arcStatusMap.ts` (`parseArcStatus`, `arcStatusFromPostBeef`, `handleArcRejection`), `src/wallet/arcadeV2.ts` (`classifyArcadeTxStatus`, `fetchArcadeTxFate`, CORS header strip) | **Shipped (POST only):** `handcash-net/src/broadcast.rs` (`post_arcade`, `classify_arcade_post`, Bitails fallback) | **Shipped (TS + Rust POST)** |
| **2. ARC SSE** | Live `GET {arcadeUrl}/events?callbackToken=...` SSE stream wired to monitor & dual-layer confirmation | `bsva-wallet/electron/arcadeSse.ts`, `src/txStatusBridge.ts` | **Gap (Unwired + Bug):** `src/wallet/arcadeIntegration.ts` has `wireArcadeMonitor` & `createArcadeEventSourceClass`, but (a) it is **never called in production** (`arcadeV2.ts:300-301` deletes `callbackToken`/`callbackUrl`), (b) lacks `asPlainEvent` own-property adapter for `eventsource@3` DOM `MessageEvent`, (c) global `LAST_EVENT_ID_KEY` not scoped by `(identityKey, chain)` | **Gap:** `handcash-net/src/broadcast.rs` has no SSE client; `handcash-engine/src/background.rs` polls proofs every 20 s (`PROOF_POLL_SECS`) | **Real Gap (TS + Rust)** |
| **2. ARC SSE** | Coalesced UI refresh bridge scoped to active identity & chain | `bsva-wallet/src/txStatusBridge.ts` (250 ms coalesce) + `src/lib/txStatusScope.ts` | **Partial:** `onArcadeTransactionStatusChanged` updates `dualLayerSend` / `txStore`, but has no identity/chain scope guard or burst-coalesced Activity/Balance refresh bridge | **Gap:** `ViewProjector` receives `DirtySlices` from polling only, not SSE push | **Real Gap (TS + Rust)** |
| **3. Sync Observability** | Aggregate wallet status pill, coordinator locks, upstream HTTP dependency probes, Rust background counters | `1sat-wallet` (`wallet-home-status.tsx`, `wallet-connection-status.tsx`) | **Shipped:** `src/machines/walletStatusMachine.ts`, `src/wallet/walletCoordinator.ts`, `src/wallet/dependencyHealth.ts`, `src/components/WalletHealthPanel.tsx` | **Shipped:** `handcash-app/src/health.rs` (1:1 probe port), `handcash-machines/src/{wallet_status,wallet_coordinator}.rs`, `handcash-engine/src/background.rs` (`BackgroundStats`) | **Shipped (Aggregate)** |
| **3. Sync Observability** | Per-task structured sync ledger (`status`, `lastRunAt`, `processed`, `failed`, `error`; `failed > 0` => failed) | `1sat-wallet/docs/wallet-sync-observability.md`, `providers/hooks/use-sync-engine.ts` | **Gap:** Only coarse `health.phase` (`ok`/`syncing`/`error`); no per-task run ledger for `chainIngest`, `brc39Replica`, `messageboxInbox`, `brc150Lineage`, `arcSse`, `holdingFreshness` | **Gap:** `BackgroundStats` has monotonic totals only; no per-task last-run time, failed count, or error string | **Real Gap (TS + Rust)** |
| **3. Sync Observability** | Allowlist-only typed Runtime Diagnostics ring buffer (fixed codes, scalar allowlist, correlation IDs) | `1sat-wallet/docs/runtime-diagnostics.md`, `lib/runtime-diagnostics.ts`, `providers/hooks/use-wallet-diagnostics.ts` | **Gap:** `src/wallet/appLog.ts` stores free-form text strings relying on regex redaction; no typed allowlist ring buffer or error-boundary correlation IDs | **Gap:** `native-desktop/src/log_privacy.rs` scrubs text logs; no typed diagnostic event ring | **Real Gap (TS + Rust)** |
| **3. Sync Observability** | Unified Diagnostics UI (per-task sync health, BRC-249 holding freshness, bridge ports, replica lag, transport capabilities) | `1sat-wallet/app/(main)/wallet/diagnostics/page.tsx` | **Gap:** `WalletHealthPanel.tsx` shows upstream HTTP probes only | **Gap:** `handcash-app` Settings -> Wallet health shows HTTP probes only | **Real Gap (TS + Rust)** |
| **4. Argon2id Archives** | Off-main-thread Argon2id (7 passes, 128 MiB) + BRC-39 (`WDAT`) AES-256-GCM-32 encrypt/decrypt | `bsva-wallet/electron/wallet-portability/argon2.ts` (`node:crypto` + `hash-wasm` fallback) | **Shipped:** `src/wallet/argon2.worker.ts`, `src/wallet/argon2WorkerBackend.ts`, `src/wallet/brc39.worker.ts`, `src/wallet/brc39Encrypt.ts` (terminates worker per call to release 128 MiB WASM heap; delegates to native Rust when present) | **Shipped:** `handcash-primitives/src/brc39.rs` (native Rust Argon2id + AES-256-GCM-32, zeroized keys, ~10x faster than WASM) | **Shipped (TS + Rust)** |
| **4. Argon2id Archives** | Cursor-based BRC-38 export & write-once on-device BRC-39 snapshot archive | `bsva-wallet/electron/wallet-portability/sqliteArchive.ts` | **Shipped:** `src/wallet/brc38StreamExport.ts` (`exportBrc38StreamJson`, `exportBrc38DeltaJson`), `src/wallet/brc39LocalArchive.ts` | **Shipped:** `native-desktop/src/brc39_archive.rs` (`write_file_exclusive` via temp+sync+hard_link, SHA-256 verify, 40-snapshot cap), `handcash-storage/src/brc38_{export,import}.rs` | **Shipped (TS + Rust)** |
| **4. Argon2id Archives** | End-to-end chunked streaming crypto (256 KiB) + incremental JSON parser + atomic staged restore + `AbortSignal` | `bsva-wallet/electron/wallet-portability/{streamCrypto,streamParser,sqliteArchive}.ts` (`@streamparser/json`, staging SQLite DB, commit only after GCM tag verifies) | **Gap:** `brc38StreamExport.ts` materializes one full JSON string (`assembleDocument`); `brc39Lean.ts` / WebCrypto encrypts/decrypts whole buffer at once; no `AbortSignal` | **Gap:** `brc38_export.rs` builds in-memory `Vec<Value>` + `serde_json::to_string`; `brc39.rs` calls one-shot `cipher.encrypt` / `serde_json::from_str` | **Real Gap (TS + Rust)** |
| **4. Argon2id Archives** | User-facing offline file Export/Import UI (`.brc39` to/from user-chosen path / USB, 100% cloud-free) | `bsva-wallet/src/lib/utils/exportDataToFile.ts`, Wallet Data page | **Gap:** `HistoryBackupPanel.tsx` lists internal `userData` snapshots & cloud URL only; no user file-picker Export/Import `.brc39` archive workflow | **Gap:** `platform::pick_file` exists, but no Settings UI action to export/import `.brc39` archive to/from arbitrary disk paths | **Real Gap (TS + Rust)** |

---

## 3. Detailed Audit Findings by Pillar

### Pillar 1: WebRTPay Direct Instant Payments vs. HandCash BRC-246

**What HandCash Desktop already ships:**
- `src/wallet/directSession/session.ts` implements `createSessionTable` on top of `@bsv/webrtpay` (`PeerLink`, `ReplayCache`, `InboundLimiter`, `DEFAULTS`) with BRC-246 v2 signalling (`knock`/`ring`/`offer`/`answer`/`reject`), glare resolution (`keepsOwnDialOnGlare`), 10-minute idle teardown, and 1-second ACK fallback to MessageBox.
- `src/wallet/directSession/channel.ts` runs the `webrtpay/1` §5 identity handshake (`hello`/`auth` over `bindingTranscript` with `[2, 'webrtpay channel']` and DTLS fingerprints, then `ready`) with pre-auth 64 KiB cap and post-auth 256 KiB cap.
- `src/wallet/directSession/payments.ts` and `src/wallet/directPayments.ts` run `DirectPayClient.startReceiving` on box `webrtpay_signals` whenever an account is unlocked (`src/wallet/accountLocalStores.ts:60`), routing incoming payments through `internalizeBrc29Payment` and refusing payments when `activeAccountSpendRefusal(active) != null` (BRC-249 cooperative holding).

**Real gaps identified against `bsva-wallet`:**
1. **No outbound WebRTPay sends:** `DirectPayClient` is never used to send BSV/BRC-29 payments (`payments.ts:112` is receive-only). Outbound peer payments always go via MessageBox even when the recipient supports `webrtpay/1`.
2. **No `RelaySignaler`, TURN vending, or QR offer/answer exchange:** `createBoxSignaler` polls MessageBox (adding 1–2.5 s latency) and uses only public STUN (`stun.cloudflare.com`, `stun.l.google.com`). Symmetric NATs fail without TURN, and offline/in-person QR code exchange (`createOfferCode`/`answerOfferCode`) is absent.
3. **No WebRTC IP/LAN privacy guard:** `bsva-wallet/electron/webrtcPrivacy.ts` denies Electron's `'media'` permission check so VPN/virtual adapter IPs never leak into SDP, and exposes a user toggle for `setWebRTCIPHandlingPolicy` (`default_public_and_private_interfaces` vs `default`). HandCash lacks this guard.
4. **No durable direct-pay outbox / kept-receipt retry:** `bsva-wallet`'s `outbox.ts` saves payment tokens *before* broadcast so failed direct deliveries retry across restarts without losing the token, and `directReceipts.ts` keeps acknowledged-but-uninternalized direct payments for background retry.
5. **No pure-Rust WebRTPay/BRC-246 transport:** `native-desktop/crates/handcash-app/src/p2p_chat_calls.rs` and `device_peer.rs` use HTTP BRC-33 messagebox and LAN HTTP only. As Linux ships `handcash-aeon` (`--no-default-features --features aeon`), pure-Rust WebRTC data channels (`str0m` or `webrtc-rs`) are needed for parity.

---

### Pillar 2: ARC SSE Real-Time Status Streaming

**What HandCash Desktop already ships:**
- `src/wallet/arcStatusMap.ts` maps all ARC status strings to `ArcStatus` and implements `handleArcRejection` (distinguishing `REJECTED` lock rollback from `DOUBLE_SPEND_ATTEMPTED` `confirmSpent`).
- `src/wallet/arcadeV2.ts` classifies Arcade V2 lifecycle responses (`classifyArcadeTxStatus`), recursively resolves parent rejections (`fetchArcadeTxFate`), parses 466 conflicts, and strips CORS-forbidden `XDeployment-ID`.
- `src/wallet/arcadeIntegration.ts` already implements `getOrCreateArcadeCallbackToken`, `createArcadeEventSourceClass`, `onArcadeTransactionStatusChanged`, `wireArcadeMonitor`, and `fetchArcadeStatusEvents`.
- `native-desktop/crates/handcash-net/src/broadcast.rs` mirrors TS `Arcade.postRawTx` + `classify_arcade_post` with Bitails fallback.

**Real gaps & bugs identified against `bsva-wallet`:**
1. **Unwired in production:** `arcadeV2.ts:300-301` explicitly deletes `callbackToken` and `callbackUrl` during `installArcadeV2Services`, and `wireArcadeMonitor` is only called in `src/wallet/arcadeIntegration.test.ts:74`.
2. **`eventsource@3` DOM `MessageEvent` own-property bug:** As documented in `bsva-wallet/electron/arcadeSse.ts:24-31`, `eventsource@3` dispatches standard DOM `MessageEvent` objects where `data` and `lastEventId` live on prototype getters, whereas toolbox `ArcSSEClient` reads them as own properties (`react-native-sse` shape). `arcadeIntegration.ts:43-59` does **not** wrap `addEventListener`/`removeEventListener` with `asPlainEvent(event)`, so wiring it as-is will read empty events and drop the stream.
3. **Unscoped cursor & uncoalesced UI updates:** `arcadeIntegration.ts:18` stores a single global `LAST_EVENT_ID_KEY` across all accounts/chains instead of scoping by `(identityKey, chain)` as `bsva-wallet` does (`arcadeSseCursorPath` + `txStatusScope.ts`). It also lacks a 250 ms coalesced UI refresh bridge (`txStatusBridge.ts`) to prevent render storms when a block mines multiple transactions.
4. **No Rust SSE client in `native-desktop`:** `handcash-engine/src/background.rs` relies solely on 20-second `PROOF_POLL_SECS` polling. Adding a lightweight `reqwest` streaming `text/event-stream` reader on Lane 2 (`GET {arcadeUrl}/events?callbackToken=...`) with `Last-Event-ID` persistence in SQLite `AccountStore` gives `handcash-aeon` sub-second status updates and immediate BUMP fetch on `MINED`.

---

### Pillar 3: Sync Observability & Runtime Diagnostics

**What HandCash Desktop already ships:**
- `src/machines/walletStatusMachine.ts` + `native-desktop/crates/handcash-machines/src/wallet_status.rs` model rich user-facing status states (`opening`, `offline`, `refreshing`, `catchingUp`, `syncFailed`, `backupFailed`, `backupDelayed`, `waitingToSend`, `syncing`, `itemArriving`, `bridgeOff`, `synced`).
- `src/wallet/dependencyHealth.ts` + `native-desktop/crates/handcash-app/src/health.rs` probe upstream HTTP dependencies (Arcade V2, HandCash Chain, Bitails, BananaBlocks, ord content).
- `native-desktop/crates/handcash-engine/src/background.rs` exposes `BackgroundStats` (`running`, `tip_height`, `proofs_settled`, `broadcasts_accepted`, `items_proven_brc150`, `segments_sealed`, `suspension_gaps_detected`).

**Real gaps identified against `1sat-wallet`:**
1. **No per-task sync run ledger:** `1sat-wallet/providers/hooks/use-sync-engine.ts` tracks each sync task independently (`{ status, lastRunAt, processed, failed, error }`), enforcing the invariant that `failed > 0` marks the task `failed` (never silently `succeeded`) and recording per-task completion timestamps. HandCash collapses sync health into a single `health.phase` and monotonic Rust counters, hiding partial failures (e.g., `messageboxInbox` failing while `chainIngest` succeeds, or `brc39Replica` lagging).
2. **No allowlist-only typed Runtime Diagnostics channel:** `1sat-wallet/lib/runtime-diagnostics.ts` uses fixed diagnostic codes, fixed public messages, allowlisted scalar context fields, and correlation IDs shared with error boundaries — making it structurally impossible to leak keys, handles, addresses, or payloads (aligning directly with HandCash's `logs-carry-no-identity` invariant).
3. **No unified Diagnostics / Sync Health UI:** `WalletHealthPanel.tsx` and `handcash-app/src/health.rs` only show upstream HTTP reachability. Operators and power users cannot inspect per-task sync counts/errors, BRC-249 holding freshness/gap age, BRC-100 bridge listener state, ARC SSE connection state, or WebRTPay/BRC-246 active session counts in one place.

---

### Pillar 4: Argon2id Streamed Offline Archives

**What HandCash Desktop already ships:**
- **TS:** `src/wallet/brc38StreamExport.ts` walks IndexedDB cursors without widening binary fields into `number[]` arrays and enforces `HISTORY_DOCUMENT_BUDGET_BYTES`; `src/wallet/argon2.worker.ts` + `argon2WorkerBackend.ts` run `hash-wasm` Argon2id off the UI thread; `src/wallet/brc39.worker.ts` + `brc39Encrypt.ts` terminate the worker after each request to free the 128 MiB WASM heap (and prefer native Rust `window.handcash.engine.encryptBrc39`/`decryptBrc39`); `src/wallet/brc39LocalArchive.ts` bridges to the append-only local snapshot store.
- **Rust:** `native-desktop/crates/handcash-primitives/src/brc39.rs` implements byte-compatible `WDAT` Argon2id (7 passes, 128 MiB, p=1) + AES-256-GCM-32 with `Zeroizing` key buffers; `native-desktop/src/brc39_archive.rs` provides crash-safe `write_file_exclusive` (temp + `sync_all` + `hard_link`), SHA-256 verification, dedup, and 40-snapshot pruning; `handcash-storage/src/brc38_{export,import}.rs` exports/imports SQLite WAL state with merge-only safety.

**Real gaps identified against `bsva-wallet`:**
1. **Single-buffer crypto & JSON parsing (not end-to-end streamed):**
   - In TS, `brc38StreamExport.ts` concatenates the entire canonical document into one JS string (`assembleDocument`), and `brc39Lean.ts` / WebCrypto encrypts or decrypts the whole buffer in one call.
   - In Rust, `brc38_export.rs` collects all rows into `Vec<Value>` and `serde_json::to_string`, and `handcash-primitives/src/brc39.rs` encrypts/decrypts the entire plaintext slice in one shot (`cipher.encrypt` / `serde_json::from_str`).
   - By contrast, `bsva-wallet/electron/wallet-portability/{streamCrypto,streamParser,sqliteArchive}.ts` streams 256 KiB chunks through incremental AES-GCM (`update`/`final`) into a streaming JSON parser (`@streamparser/json`) and an isolated SQLite staging database, committing only after the GCM authentication tag verifies, with full `AbortSignal` cancellation.
2. **No user-facing cloud-free file Export/Import UI:** `HistoryBackupPanel.tsx` only lists automatic internal `userData` snapshots and cloud URL backup/restore. Users cannot choose an arbitrary path (e.g., encrypted USB drive or air-gapped folder) to export a `.brc39` archive or merge-restore from a local `.brc39` file (keeping HandCash's `history-settings-merge-only` invariant: Settings import merges, never replaces or overwrites cloud).

---

## 4. Wave 2 Concrete File-by-File Implementation Plan

All UI work follows Aeon chart-first architecture (`.cursor/rules/aeon-ui.mdc`, `src/machines/machineManifest.ts`, no `useState` screen-step flags), preserves wallet layer separation (`src/wallet/layers.ts`), respects BRC-249 cooperative holding (`spendGuard` / displacement refusal), and targets both shared TS (`src/`) and Linux-shipping Rust (`handcash-aeon` in `native-desktop/`).

### Wave 2A — ARC SSE Real-Time Status Streaming (Highest ROI, Lowest Risk)

**Goal:** Activate real-time Arcade SSE status updates in both TS and Rust while preserving `POST /tx` as non-blocking send completion and BUMP-vs-headers as hard finality.

| File | Action | Concrete Changes |
|---|---|---|
| `src/wallet/arcadeIntegration.ts` | Modify | 1. Add `asPlainEvent(event)` wrapper in `createArcadeEventSourceClass` (`addEventListener`/`removeEventListener` WeakMap, matching `bsva-wallet/electron/arcadeSse.ts:24-60`).<br>2. Scope `LAST_EVENT_ID_KEY` by `(identityKey, chain)` (`handcash.arcade.sse.lastEventId.v2:${identityKey}:${chain}`).<br>3. Add `installArcadeTxStatusBridge` with 250 ms burst coalescing and active `(identityKey, chain)` scope guard before emitting balance/activity refresh.<br>4. Guard `onArcadeTransactionStatusChanged` against cross-account updates (`activity-async-owner`). |
| `src/wallet/arcadeV2.ts` | Modify | Keep `POST /tx` non-blocking (never wait on SSE before accounting), but preserve `callbackToken` when SSE is enabled via `installArcadeV2Services(services, chain, { callbackToken })` instead of unconditionally deleting it (`lines 300-301`). |
| `src/wallet/session.ts` | Modify | Wire `wireArcadeMonitor(monitor, token, { identityKey, chain })` before `monitor.startTasks()` when Arcade V2 is active; tear down SSE listener on lock / account switch. |
| `src/wallet/arcadeIntegration.test.ts` | Modify | Add regression tests for (a) DOM `MessageEvent` prototype-getter unwrapping via `asPlainEvent`, (b) `(identityKey, chain)` cursor isolation, (c) 250 ms coalescing, and (d) SSE `MINED` triggering `tryFinalizeDualLayerTx` without claiming finality before BUMP verification. |
| `native-desktop/crates/handcash-net/src/arcade_sse.rs` | Create | Implement pure-Rust `ArcadeSseClient` over `reqwest` streaming response (`GET {base}/events?callbackToken=...`, `Accept: text/event-stream`, `Last-Event-ID` header, exponential backoff reconnect, cancellation token). Emit typed `ArcadeSseEvent { event_id, txid, tx_status, extra_info }`. |
| `native-desktop/crates/handcash-net/src/broadcast.rs` & `lib.rs` | Modify | Attach optional `X-CallbackToken` header on `post_arcade` when configured; export `arcade_sse`. |
| `native-desktop/crates/handcash-storage/src/schema.rs` & `store.rs` | Modify | Persist per-account `(chain, last_sse_event_id)` in SQLite `meta` table (atomic single-row upsert). |
| `native-desktop/crates/handcash-engine/src/background.rs` | Modify | Run `ArcadeSseClient` as a cancellation-safe Lane 2 task alongside the 20 s fallback poll (`PROOF_POLL_SECS`). On `MINED`, immediately trigger BUMP fetch + `ViewProjector` dirty slice; on `REJECTED` / `DOUBLE_SPEND_ATTEMPTED`, apply `arcStatusMap` recovery policy. |

---

### Wave 2B — Sync Observability & Allowlist-Only Runtime Diagnostics

**Goal:** Give every sync/background subsystem explicit per-task observability and a zero-PII structured diagnostic event ring in TS and Rust.

| File | Action | Concrete Changes |
|---|---|---|
| `src/wallet/syncObservability.ts` | Create | Define `SyncTaskName` (`chainIngest`, `brc39Replica`, `messageboxInbox`, `brc150Lineage`, `arcSse`, `holdingFreshness`), `SyncTaskStatus` (`idle`, `running`, `succeeded`, `failed`, `degraded`), and `SyncTaskSnapshot { status, lastRunAt, durationMs, processed, failed, errorCode }`. Enforce invariant: `failed > 0` => `status = 'failed'`. Scope snapshots per `identityKey` and clear/rebind on account switch. |
| `src/wallet/runtimeDiagnostics.ts` | Create | Implement allowlist-only 100-event ring buffer modeled on `1sat-wallet/lib/runtime-diagnostics.ts`: fixed `DiagnosticCode` union, fixed public message table, allowlisted scalar `context` keys only (`task`, `status`, `retryable`, `latencyMs`, `count`, `transport`), generated correlation IDs, `subscribeDiagnostics` for React `useSyncExternalStore`. Never accept raw `Error` objects, stack traces, keys, handles, or tx payloads. |
| `src/wallet/chainIngest.ts`, `historyBackup.ts`, `messageTransport.ts`, `vaultAccountHolding.ts` | Modify | Emit `recordSyncTaskStart` / `recordSyncTaskEnd` and allowlisted `reportDiagnostic` codes on each run and failure. |
| `src/machines/diagnosticsPanelMachine.ts` & `src/machines/machineManifest.ts` | Create / Modify | Chart-first Aeon statechart for Diagnostics & Sync Health (`idle` / `probing` / `ready`) driving upstream probes, per-task sync ledger, and diagnostic event export/clear. |
| `src/components/WalletHealthPanel.tsx` | Modify | Expand Settings -> Support -> Wallet Health to display: (1) Per-task sync ledger table, (2) Upstream HTTP probes, (3) Transport & holding summary (BRC-100 bridge port, ARC SSE state, WebRTPay/BRC-246 open sessions, BRC-249 holding freshness age), (4) Recent allowlisted diagnostic events with correlation IDs. |
| `native-desktop/crates/handcash-engine/src/observability.rs` & `background.rs` | Create / Modify | Add `SyncTaskLedger` (per-task `last_run_ms`, `processed`, `failed`, `error_code`) and `DiagnosticRing` (100-slot allowlist-only fixed-code events) exposed via `BackgroundHandle::observability()` alongside `BackgroundStats`. |
| `native-desktop/crates/handcash-app/src/health.rs` & Settings UI | Modify | Surface `SyncTaskLedger`, `BackgroundStats`, ARC SSE state, BRC-249 holding freshness, and bridge listener status in `handcash-aeon` Settings -> Wallet Health. |
| `src/wallet/syncObservability.test.ts` & `runtimeDiagnostics.test.ts` | Create | Verify `failed > 0` never reports `succeeded`, account-switch isolation, and strict rejection/stripping of non-allowlisted diagnostic fields. |

---

### Wave 2C — Argon2id Streamed Offline Archives & User-Facing File Portability

**Goal:** Remove single-buffer memory ceilings on large histories with chunked streaming AES-GCM + incremental parsing + cancellation, and expose cloud-free `.brc39` file Export/Import in Settings.

| File | Action | Concrete Changes |
|---|---|---|
| `native-desktop/crates/handcash-primitives/src/brc39_stream.rs` | Create | Implement chunked (256 KiB) streaming `WDAT` BRC-39 encryption/decryption over `Read`/`Write` using incremental AES-256-GCM-32 (`aes` + `ghash` / streaming AEAD) with `AtomicBool` cancellation flag and `Zeroizing` key material. Keep 100% byte-for-byte compatibility with `brc39.rs` (`WDAT` 33-byte header, Argon2id 7/128 MiB/1, 32-byte nonce, 16-byte tag). Never emit/commit decrypted data before GCM tag verification. |
| `native-desktop/crates/handcash-storage/src/brc38_stream.rs` | Create | Stream SQLite `AccountStore` tables directly to a `Write` sink in canonical BRC-38 JSON order (zero `Vec<Value>` full-DB materialization), and implement streaming deserialization into an isolated temporary SQLite staging DB that validates foreign keys and merges into `AccountStore` (merge-only: never overwrites `spent` UTXOs or downgrades `proven_brc150`) only after `brc39_stream` confirms the GCM tag. |
| `native-desktop/src/brc39_archive.rs` & `bridge_protocol.rs` | Modify | Expose native IPC/commands `exportBrc39ToPath(identityKey, password, targetPath)` and `importBrc39FromPath(identityKey, password, sourcePath)` using `brc38_stream` + `brc39_stream` with progress & cancel events. |
| `src/wallet/brc39OfflineFile.ts` | Create | Renderer service for user-initiated `.brc39` file export and merge-only import: delegates to native Rust streaming IPC on Desktop, and uses `brc38StreamExport` + `brc39.worker.ts` (with `AbortController` / worker termination) + File System Access / download fallback elsewhere. |
| `src/machines/historyBackupMachine.ts` (or `offlineArchiveMachine.ts`) & `machineManifest.ts` | Modify / Create | Add chart states `exportingFile`, `importingFile`, `cancelling` with explicit progress and cancel transitions. Preserve `history-settings-merge-only`: Settings import strictly merges, never replaces ledger or force-overwrites cloud. |
| `src/components/HistoryBackupPanel.tsx` & `native-desktop/crates/handcash-app/src/shell.rs` | Modify | Add Export offline archive (`.brc39`) and Merge from offline archive (`.brc39`) actions using native file save/open dialogs (`platform::pick_file` / save dialog) with password prompt, progress bar, and Cancel button. |
| `native-desktop/crates/handcash-primitives/src/brc39_stream.rs` (tests) & `src/wallet/brc39OfflineFile.test.ts` | Create | Cross-verify byte-identical round-trip between `brc39_stream.rs`, `brc39.rs`, and TS `brc39Lean.ts`; verify wrong-password failure leaves destination DB untouched; verify mid-stream cancellation cleans up temp/staging files. |

---

### Wave 2D — WebRTPay Outbound Payments, Relay/TURN, Privacy Policy & Rust Transport

**Goal:** Complete bidirectional WebRTPay direct instant payments (with MessageBox fallback, durable outbox, IP privacy, and optional relay/TURN + QR code exchange) in TS first, then bring pure-Rust BRC-246/WebRTPay to `native-desktop`.

| File | Action | Concrete Changes |
|---|---|---|
| `src/wallet/directSession/outbox.ts` | Create | Durable append-only outbox in `durableStorage.ts` (`custody-in-durable-store` rule) recording outbound direct-pay BEEF/remittance tokens *before* broadcast, with read-modify-write locking and background retry until either direct ACK or MessageBox delivery succeeds. |
| `src/wallet/directSession/keptReceipts.ts` | Create | Durable queue for acknowledged-but-not-yet-internalized inbound direct payments, retried on unlock / online / backoff timer (respecting BRC-249 holding checks and yielding on lock/switch). |
| `src/wallet/directSession/payments.ts` & `src/wallet/directPayments.ts` | Modify | 1. Add `sendDirectPayment({ rootKeyHex, chain, recipientIdentityKey, token, signaler })` using `DirectPayClient.send` with bounded timeout and automatic fallback to BRC-33 MessageBox.<br>2. Support optional `RelaySignaler` (with automatic fallback to `createBoxSignaler` when relay is unreachable, plus relay-vended short-lived TURN credentials) and in-person QR `createOfferCode` / `answerOfferCode` helpers. |
| `src/wallet/sendBrc29Payment.ts` | Modify | When paying an identity key and direct payments are enabled, persist to `directSession/outbox.ts`, attempt `sendDirectPayment` first, and transparently fall back to MessageBox delivery on timeout/unreachable. |
| `src/wallet/directPayPrivacy.ts` & Desktop shell (`electron/` or `native-desktop/`) | Create / Modify | Port `bsva-wallet/electron/webrtcPrivacy.ts`: deny `'media'` permission-check (preventing VPN/virtual adapter IP leaks in SDP) and expose Settings toggle for allowing direct LAN connections controlling `setWebRTCIPHandlingPolicy('default_public_and_private_interfaces' | 'default')`. |
| `src/machines/directPaySettingsMachine.ts` & `SettingsPreferences` | Create / Modify | Chart-first settings toggle for direct payments (signaling transport: MessageBox vs. Relay URL, LAN IP sharing toggle, QR face-to-face receive code). |
| `native-desktop/crates/handcash-net/src/webrtpay.rs` (Wave 2D-Rust) | Create | Implement pure-Rust `webrtpay/1` + BRC-246 data-channel transport (e.g., `str0m` sans-I/O WebRTC ICE/DTLS/SCTP) sharing BRC-2 `[2, 'webrtpay signaling']` & `[2, 'webrtpay channel']` keys from `handcash-primitives`, wired into `handcash-app/src/p2p_chat_calls.rs` and `vault-link` account moves. |

---

## 5. Verification & Rollout Gates

1. **Wave 2A (ARC SSE):**
   - `npx vitest run src/wallet/arcadeIntegration.test.ts src/wallet/arcStatusMap.test.ts src/wallet/arcadeV2.test.ts`
   - `cargo test -p handcash-net -p handcash-engine arcade_sse`
   - Live testnet check: broadcast via `POST /tx`, verify SSE `SEEN_ON_NETWORK` -> `MINED` arrives without waiting for 20 s poll, and confirm `MINED` triggers BUMP verification rather than trusting SSE alone.
2. **Wave 2B (Sync Observability):**
   - `npx vitest run src/wallet/syncObservability.test.ts src/wallet/runtimeDiagnostics.test.ts src/machines/aeonAdherence.test.ts`
   - `cargo test -p handcash-engine -p handcash-app health`
   - Verify zero PII/keys/handles appear in `RuntimeDiagnostics` ring under fuzz inputs (`logs-carry-no-identity`).
3. **Wave 2C (Argon2id Streamed Offline Archives):**
   - `cargo test -p handcash-primitives brc39_stream` + `cargo test -p handcash-storage brc38_stream`
   - `npx vitest run src/wallet/brc38StreamExport.test.ts src/wallet/brc39OfflineFile.test.ts`
   - Interop test: archive exported by `handcash-aeon` Rust streaming writer decrypts cleanly in TS `brc39Lean.ts` and `bsva-wallet` `decodeArchiveStream`, and vice versa; wrong password leaves destination SQLite untouched.
4. **Wave 2D (WebRTPay):**
   - `npx vitest run src/wallet/directSession/ src/wallet/messageTransport.test.ts`
   - Cross-wallet interop test: HandCash Desktop <-> `bsva-wallet` bidirectional `webrtpay/1` payment over `webrtpay_signals`, plus offline fallback to MessageBox and mid-delivery restart recovery via durable outbox.
5. **UI & Local Install Gates (when Wave 2 code lands):**
   - Run Aeon ratchet (`src/machines/aeonAdherence.test.ts`), RSI render/eval loop (`.alignity/rsi.json`), and update local install via `./scripts/install-local.sh` (pushing Rust work to the `rust` branch).
