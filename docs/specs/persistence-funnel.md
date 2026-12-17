# Persistence Funnel & Backup Replication Spec

**Status:** Active (TS + Rust)
**Applies to:** `@handcash/wallet-ui` (`src/`) and native Rust shell (`native-desktop/`)
**Related:** `src/wallet/layers.ts`, `docs/wallet-exit-portability.md`, `docs/bsva/brcs/wallet/0249.md`

---

## 1. Principle

No data the wallet advertises or accepts may go unsaved or fail to propagate across restore, multi-device merge, account move, or displaced-holder handover.

Every durable write in TypeScript (`src/storage/registry.ts`) and Rust (`native-desktop/crates/handcash-app/src/storage_registry.rs`) MUST declare:
1. **Persistence scope:** `vault` | `account` | `device`
2. **Owner layer:** per `src/wallet/layers.ts` (`custody`, `localState`, `chainIngest`, `historyReplica`, `balanceView`, `health`, `coordinator`, `runtime`)
3. **Replication class:**
   - `replicated` + target bucket (`brc39-history`, `custody-journal`, `notice-journal`, `account-meta`, `vault-meta`)
   - `rederivable` + authoritative derivation source (chain, seed, Toolbox, trust root)
   - `device-only` + explicit written reason (e.g. local vault keystore, holding freshness, cache, UI pref)

Compile-time types + ratchet tests (`src/storage/persistenceRatchet.test.ts` and `storage_registry.rs` unit tests) fail CI if any durable key lacks classification, if TS and Rust disagree on a shared key's bucket, or if any `replicated` key is missing from export, import, merge, recompose, handover, or move.

---

## 2. Bucket Architecture (5 Orthogonal Buckets)

Backups are split into **five buckets** so `wallet.brc39` stays 100% canonical BRC-38/BRC-39 exit-portable (zero proprietary tables) while fast-changing account and vault metadata replicate immediately without Argon2id overhead or `historyEmptyGuard` blocking empty wallets.

| Bucket | Remote Object | Scope | Encryption & Auth | Overwrite / Sync Protocol |
|---|---|---|---|---|
| `brc39-history` | `/v1/wallets/<accountIk>/wallet.brc39` | `account` | BRC-39 (`WDAT`, Argon2id + AES-256-GCM under root-key secret) | Debounced push; `historyEmptyGuard` + `backupWatchdog` + local write-once `brc39-archive`; BRC-38 delta on handover |
| `custody-journal` | `/v1/wallets/<accountIk>/custody.journal` | `account` | AES-256-GCM under HKDF-SHA256(`rootKey`, salt=`accountIk`, info=`handcash custody journal v1`) | Grow-only set union; CAS `If-Match`; handover part `kind: "custody"` |
| `notice-journal` | `/v1/wallets/<accountIk>/notices.journal` | `account` | AES-256-GCM under HKDF-SHA256(`rootKey`, salt=`accountIk`, info=`handcash notice journal v1`) | Set union with `done` tombstones; CAS `If-Match`; voided & pushed before handover voiding |
| `account-meta` | `/v1/wallets/<accountIk>/account-meta.json` | `account` | AES-256-GCM under HKDF-SHA256(`rootKey`, salt=`accountIk`, info=`handcash account metadata v1`) | Deterministic CRDT merge + tombstones; CAS `If-Match`; handover part `kind: "metadata"` |
| `vault-meta` | `/v1/wallets/<masterIk>/vault-meta.json` | `vault` | AES-256-GCM under HKDF-SHA256(`account0RootKey`, salt=`masterIk`, info=`handcash vault metadata v1`) | Deterministic CRDT merge + tombstones; CAS `If-Match`; directory only (never local `holding`) |

### Wire Envelope (`account-meta.json` and `vault-meta.json`)
```json
{
  "v": 1,
  "identityKey": "<33-byte compressed hex, lowercase>",
  "root": "<sha256 hex of canonical JSON excluding updatedAt>",
  "iv": "<base64 12-byte AES-GCM nonce>",
  "ciphertext": "<base64 AES-256-GCM ciphertext + 16-byte tag>"
}
```
- Requests are signed with `HandCash-request-v1` (scope `history`) and bind `If-Match`.
- On `409`/`412`, the client pulls, merges deterministically, re-seals, and retries up to 3 attempts.
- Older backup hosts returning `404`/`405`/`501` on `account-meta.json` or `vault-meta.json` degrade cleanly to `unsupported` without breaking unlock, send, or move; peer-to-peer handover (`kind: "metadata"`) still delivers account metadata over the vault link or `account-holding` box.
- **BRC-100 Migrate API:** Unchanged. No edits to the migrate client mirror or `docs/handcash-migration.md` are required.

---

## 3. Deterministic CRDT Merge Rules

Every merge function is **commutative** (up to local handle-pin protection), **associative**, and **idempotent** (`merge(M, M) == M`).

### 3.1 Create-Only Counters (Monotonic `max`)
- **`devKeys.next`:** `max(local.next, remote.next, max(live.n, removed.n) + 1)`. Key numbers are never decremented or reused.
- **`bsvReceiveAddresses`:** `nextIndex = max(a.nextIndex, b.nextIndex)`, `issuedCount = max(a.issuedCount, b.issuedCount, nextIndex + 1)`.
- **`vaultAccounts` indices:** Union by `index`; created account indices are never reused.
- **`activitySeen`:** Monotonic `max` per timestamp/bucket.

### 3.2 Irreversible Revocations (Never Undone)
- **`devKeys.keys[n].revokedAt`:** Once non-null on either side, never cleared; earliest non-null timestamp wins (`min`).
- **`accountSendGifted`:** Grow-only set per vault; once a sub-account is gifted, no replica can ever un-gift it.
- **`noticeJournal`:** `done` tombstone permanently drops and blocks `owed` for the same outpoint.
- **`connectedApps` & `spendingAuthorization`:** Revocation tombstone (`revokedAt >= grantedAt`) permanently removes stale grants; re-connecting requires a newer `connectedAt > revokedAt`.
- **`autoPay`:** LWW by `updatedAt`; on timestamp tie, `enabled: false` (safer) wins.
- **`backupConfirmed` / `historyBackupConfirmed`:** Monotonic `true`; `backupConfirmed === true` permanently clears `backupDeferred`.

### 3.3 Tombstones (Prevent Stale Resurrection)
- **`devKeys.removed` / `tombstones.devKeys`:** Removing a retired/empty dev key records `n -> removedAt`; removed keys are permanently excluded while `next` stays `> n`.
- **`devKeys.settledFunds` & `devKeys.settledRecovers`:** Settling a pending fund (`txid:outputIndex`) or recovery (`txid`) records a tombstone so stale replicas cannot resurrect already-settled pending operations.
- **`privateNotes`:** Notes remain individually sealed per note (`{ id, savedAt, sealed }`) and never leave the device in plaintext. Newest `savedAt` wins; `tombstones.notes[id] >= savedAt` keeps deleted notes deleted.
- **`friends`:** Merged by normalized `identityKey`. `tombstones.friends[ik] >= max(createdAt, updatedAt)` keeps removed friends deleted. **Handle-pin safety:** an incoming remote friend never repoints a `$handle`/`@handle` already pinned locally to a different `identityKey`.
- **`blockedSenders`:** `tombstones.blockedSenders[ik] >= at` keeps unblocked senders unblocked.
- **`activity`:** Union by `id`; terminal status (`complete`/`failed`) beats `pending`; `archivedAt` is monotonic (earliest non-null kept, never un-archived).
- **`messages`:** Union by `id`; earliest non-null `readAt` kept; terminal `payStatus` beats `pending`/`sending`; `tombstones.messages[id]` prevents resurrection.
- **`claimedHandle`:** LWW by `claimedAt`; `tombstones.claimedHandleClearedAt >= claimedAt` clears stale claims.
- **`handlePurchases`, `importedSources`, `listingAuthorizations`, `marketPending`, `swaps`, `swapSettle`, `arcUsdWrap`:** Union by id with monotonic terminal states (`claimed`/`settled`/`refunded`/`cancelled`/`failed` never regress) and deletion tombstones.

### 3.4 Holding Isolation (`vault-meta`)
- `vault-meta.accounts` exports and merges **only** `{ index, name, nameUpdatedAt, identityKey }`.
- It **never** exports or overwrites local `holding`, `activeIndex`, `takeover`, or `discovered`.
- Any account index discovered for the first time via `vault-meta` initializes locally with `holding = UNKNOWN_ELSEWHERE` (never `here`), preserving BRC-249 cooperative holding (`holder.json`) as sole authority.

---

## 4. Wallet-Layer Boundaries & Lifecycle Wiring

- **Refresh (`chainIngest`)**: Remains strictly chain ingest. Never invokes `recomposeWallet`, `syncAccountMetadata`, or `syncVaultMetadata`.
- **Empty-local guard (`historyEmptyGuard`)**: Applies to `brc39-history` only. Empty-local accounts still pull and merge `account-meta` and `vault-meta` safely via CRDT merge without overwriting remote history.
- **Recompose (`recomposeWallet` / `recompose_wallet`)**: Syncs `brc39-history`, `custody-journal`, `account-meta`, and `vault-meta` on unlock, restore, and empty account switch.
- **Account Release & Arrival (`vaultAccountHolding` / `deviceSync` / `native_services`)**: Release flushes `brc39-history`, `custody-journal`, `account-meta`, and `vault-meta`; arrival merges all four before spend.
- **Displaced-Holder Handover (`accountHandover` / `directHandover` / `accountMove` / `native_services`)**: Ships `delta` (BRC-38), `custody` (`kind: "custody"`), AND `metadata` (`kind: "metadata"`) over the direct vault link or `account-holding` box fallback; new holder merges before ACKing.
- **No new user steps:** Automatic, silent, cooperative.

---

## 5. Complete Durable Write Inventory

### 5.1 Replicated Stores (TS & Rust)

| Store / Key | Platforms | Scope | Layer | Bucket | Merge Rule |
|---|---|---|---|---|---|
| Toolbox IDB (`handcash-brc100-wallet-*`) / SQLite (`account-store.sqlite3`, `toolbox-sqlite`) | TS + Rust | `account` | `localState` | `brc39-history` | BRC-38 merge; never un-spend UTXOs |
| `handcash.custodyJournal.v1` / `handcash.custody-journal.v1.` | TS + Rust | `account` | `custody` | `custody-journal` | Grow-only set union by canonical SHA-256 |
| `handcash.brc29.noticeJournal.v1` / `handcash.notice-journal.v1.` | TS + Rust | `account` | `localState` | `notice-journal` | Set union; `done` tombstone drops `owed` |
| `handcash.serverWallet.ledger.v1` (+ legacy `handcash.devKeys.v1`) | TS + Rust | `account` | `custody` | `account-meta` | Create-only `next`; irreversible `revokedAt`; `removed`/`settledFunds`/`settledRecovers` tombstones |
| `handcash.accountMeta.tombstones.v1` | TS + Rust | `account` | `historyReplica` | `account-meta` | Per-key `max` timestamp union |
| `handcash.notes.v1` | TS + Rust | `account` | `localState` | `account-meta` | Individually sealed per note; LWW `savedAt` + `notes` deletion tombstone |
| `handcash.brc100.friends` | TS + Rust | `account` | `localState` | `account-meta` | Union by `identityKey`; handle-pin safety; `friends` removal tombstone |
| `handcash.blockedSenders.v1` | TS + Rust | `account` | `localState` | `account-meta` | LWW by `at` + `blockedSenders` unblock tombstone |
| `handcash.brc100.appActivity` | TS + Rust | `account` | `balanceView` | `account-meta` | Union by `id`; terminal status wins; irreversible `archivedAt` |
| `handcash.activitySeen.v2` | TS | `account` | `balanceView` | `account-meta` | Monotonic `max` watermark |
| `handcash.brc100.connectedApps` (+ `handcash.brc100.allowedOrigins`) | TS + Rust | `account` | `localState` | `account-meta` | Per-origin LWW + irreversible revocation tombstone |
| `handcash.brc100.autoPay` | TS + Rust | `account` | `localState` | `account-meta` | Per-origin LWW (`updatedAt`); `enabled: false` wins on tie |
| `handcash.autoPayReservations.v1` | TS | `account` | `localState` | `account-meta` | Union by `id` (preserve `txid`, 90-day retention) |
| `handcash.brc100.spendingAuthorization` / `handcash.spendingAuthorization.v1:wallet:` | TS + Rust | `account` | `localState` | `account-meta` | Per-origin LWW + revocation tombstone |
| `handcash.publicIdentities.v1` / `handcash.publicIdentities.v1:wallet:` | TS + Rust | `account` | `custody` | `account-meta` | Union managed identities (keep `sealedKey`/`published`); LWW `presentedAt` |
| `handcash.brc169.claimedHandle.v1` (+ `handcash.brc100.claimedHandle`, `handcash.cloudHandle.v1`) | TS + Rust | `account` | `localState` | `account-meta` | LWW `claimedAt` + `claimedHandleClearedAt` tombstone |
| `handcash.handleMarket.purchases.v1` | TS + Rust | `account` | `localState` | `account-meta` | Union by `orderId` + tombstone |
| `handcash.messages.v1` (+ `handcash.brc100.chat.v1`, `handcash.messages.v1:wallet:`) | TS + Rust | `account` | `localState` | `account-meta` | Union by `id`; monotonic `readAt`/`payStatus` + deletion tombstone |
| `handcash.calls.history.v1` | TS + Rust | `account` | `localState` | `account-meta` | Union by `id` (newest 200) |
| `handcash.bsv.receiveAddresses.v1` / `handcash.bsvReceiveAddresses.v1` | TS + Rust | `account` | `custody` | `account-meta` | Create-only `max(nextIndex)`, `max(issuedCount)` |
| `handcash.import.sources.v1` (+ `handcash.brc100.vault.legacy_imports`) | TS + Rust | `account` | `custody` | `account-meta` | Sealed key sets union by `id` + removal tombstone |
| `handcash.import-checkpoint.v1` | TS | `account` | `localState` | `account-meta` | Append-only event union |
| `handcash.brc100.migrationTxids` | TS | `account` | `localState` | `account-meta` | Grow-only set union |
| `handcash.market.listingAuthorizations.v2` / `handcash.market.listingAuths.v1` | TS + Rust | `account` | `localState` | `account-meta` | Union by id/outpoint + terminal state/tombstone |
| `handcash.market.pending.v2`, `handcash.market.responses.v2`, `handcash.market.settlementReceipts.v1`, `handcash.directOffers.v1` | TS + Rust | `account` | `localState` | `account-meta` | Union by id + monotonic terminal state |
| `handcash.swaps.v1`, `handcash.swapSettle.v1`, `handcash.swap.custody.v1`, `handcash.swap.exolix.v1`, `handcash.swap.settle.v1`, `handcash.arcUsdWrap.v1`, `handcash.arcUsdcWrap.v1` | TS + Rust | `account` | `localState` | `account-meta` | Union by id + monotonic terminal state |
| `handcash.brc100.walletConfig.v1` (+ `handcash.walletConfig.v1`) | TS + Rust | `account` | `historyReplica` | `account-meta` | LWW by `updatedAt` |
| `handcash.brc100.certificates.v1.`, `handcash.brc100.relinquished.` | Rust | `account` | `custody` / `localState` | `account-meta` | Union by `serialNumber` / outpoint set |
| `handcash.vault-accounts.v1:` | TS + Rust | `vault` | `custody` | `vault-meta` | Directory only (`index`, `name`, `nameUpdatedAt`, `identityKey`); never overwrites local `holding` |
| `handcash.account-send.gifted.v1` | TS + Rust | `vault` | `custody` | `vault-meta` | Irreversible grow-only set per vault |
| `handcash.brc100.backupConfirmed`, `handcash.brc100.historyBackupConfirmed`, `handcash.brc100.backupDeferred` | TS + Rust | `vault` | `custody` / `historyReplica` | `vault-meta` | Monotonic `true`; `backupConfirmed` clears `backupDeferred` |
| `handcash.backup.formatsSaved.v1` | TS + Rust | `vault` | `custody` | `vault-meta` | Grow-only set union |
| `handcash.brc250.emailRecovery.v1` (+ `handcash.brc250.enrollment.v1`) | TS + Rust | `vault` | `custody` | `vault-meta` | LWW `enrolledAt` + revocation tombstone |
| `handcash.signin.addedDevices.v1` | TS | `vault` | `custody` | `vault-meta` | Union by device id + removal tombstone |
| `handcash.acceptedCoins.v1` | TS + Rust | `vault` | `balanceView` | `vault-meta` | LWW by `acceptedCoinsUpdatedAt` |
| `handcash.vaultMeta.tombstones.v1` | TS + Rust | `vault` | `historyReplica` | `vault-meta` | Per-key `max` timestamp union |

### 5.2 Re-derivable Stores (Summary — full per-key source in `registry.ts` & `storage_registry.rs`)
- **Identity & directory caches:** `issuerIdentities`, `identityProfiles`, `identityCards`, `identityCardsSent`, `verifiedIssuers`, `serviceDirectory`, `walletProtocols` (derived from BAP / BRC-248 / trust root).
- **1Sat / BNT / token projections & provenance caches:** `collectableProven` (v1/v2), `collectableOrigins`, `collectablesList`, `tokensList`, `itemArt`, `inscriptionResolution`, `remittance`, `proofFrontier`, `bntChain` (IDB), `bnt.nativeLedger.v1`, `iptBeacon` / `ipt.beacons.v1`, retired token caches (derived from Toolbox baskets + BRC-150/BRC-255/chain).
- **Multi-coin ledgers & SPV header chains:** `ltc`, `wltc`, `bch`, `btc`, `doge`, `arcUsd`, `solana`, `blockHeaders`, `bsvHeaders`, `ltcHeaders` (IDB), `bchHeaders` (IDB), `btcHeaders` (IDB), `dogeHeaders` (IDB), `txParents` (IDB) (derived from vault seed BIP-32/44/84 + SLIP-0010 + `custody.journal` coin payment recipes + chain/RPC).
- **Materialized views & ingest markers:** `activityLedger` (IDB), `activityJobTxids`, `balanceLastTrusted`, `viewed-snapshot`, `evidence.*`, `originSpendLedger`, `pendingBrc29Outbox`, `brc29.notices.v1`, `brc29.item-notices.v1`, `importedLegacyOutpoints`, `importedOneSatOutpoints`, `derivedChangeEcho`, `sentOutpoints`, `consumedOutpoints`, `abandonedOutpoints`, `arcadeLanded`, `clearedCoins`, `certifiedTx`, `deadCoinSettledSpenders`, `importItems` (IDB) (rebuilt from Toolbox + `notice-journal` + chain).

### 5.3 Device-Only Stores (Summary — full per-key reason in `registry.ts` & `storage_registry.rs`)
- **Local keystore & OS keychain:** `vault`, `vaultBackup`, `vaultAudit`, `vault.history.*`, `vaultOpenSecret`, `vaultSealStatus`, `deviceLockMode` (device-encrypted vault keys; custody backup is explicit).
- **Install identity, BRC-249 holding freshness & handover queue:** `deviceId`, `deviceWallets`, `selectedDeviceWallet`, `deviceKeyBackups`, `deviceKeySparesGiven`, `deviceKeySparesReceived`, `brc140IssuedSet`, `holding.v1.*`, `accountHandoverPending`, `accountSendPending`, `account-hydrated.v1:*`.
- **Local backup host prefs & safety archive:** `historyBackup`, `history-backup.meta.v1.*`, `backupWatchdog`, `peerDeviceSpends`, `file:brc39-archive`.
- **Local DB pointers, in-flight locks, retry queues & single-writer journals:** `toolboxDatabasePointer`, `toolbox.dbPointer.*`, `walletEngineMigration`, `walletEngineSource`, `pendingIdbWipe`, `txLifecycle`, `utxoLocks`, `pendingMinerOutbox`, `pendingItemOutbox`, `pendingSend`, `signedChequeArchive`/`Index`/`BodyPrefix`, `createdBeefIndex`/`Prefix`, `bnt` (outbox/frontier), `iptReservations`, `ipt.acceptor.v1`, `ipt.pendingProposals.v1`.
- **Negative/backoff caches & SSE cursors:** `collectableGenesisAttempts`/`Failures`, `collectablesSeeded`, `holdingsReconcile`, `failedOneSatOutpoints`, `phraseSweepCursor`, `utxoHealCheckpoint`, `itemReceiveAnnounced`, `inscriptionMiss`, `inscriptionHeldSeen`, `rawTxMiss`, `arcadeCallbackToken`, `arcadeLastEventId`, `arcadeSubmit`, `arcadeRejected`, `ghostTx`, `inboundHintFirstSeen`/`LastFail`, `receiptBeefMiss`, `deadCoinNotOnChainSpenders`, `identityCardReq.v1`, `bridge.unlockRequestedAt`.
- **Device UI/network prefs, FX caches & diagnostics:** `appearance`, `sfx`, `labs`, `updateMode`, `displayCurrency`, `fiatCurrency`, `collectionViewPrefix`, `collectables.view`, `browser.inApp`, `callSettings`, `directSessionPrivacy`, `networkDisabled`, `solanaRpcUrl`, `consolidationPolicy`, `bsvUsd`, `*Market`, `appLogCurrent`/`Previous`, `logsUploadUrl`, `transactionTelemetry*`, `durableStoreProbe`, `cloudMigrationIntent`, retired onboarding/trustholder keys, `file:logs`, `file:tls-cert`, `file:instance-lock`, `file:cli-config`.
