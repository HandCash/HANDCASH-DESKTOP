# Wallet Simulation & Audit Ledger (2026-12-19)

Summary of two parallel Vitest + source-audit swarms covering core wallet flows and follow-up areas.

## 1. 9-Area 10-Wallet Simulation Swarm (`task-1797730669756`)

All **9/9** areas completed and marked `done` with passing focused Vitest suites and source audits.

| # | Area | Task ID | Recorded Evidence | Status |
|---|------|---------|-------------------|--------|
| 1 | Creation, unlock & accounts | `task-1797730675140` | Passed: `vaultMaster`, `vaultAccounts`, `vaultFactors` (and related account/holding/handover audit) | Done |
| 2 | BRC-100 bridge & permissions | `task-1797730675550` | Passed: `brc100Handler.*.test.ts`, `permissions.grantExpiry.test.ts`, `bnt`/`identityMint`/`issuance`/`marketListing`/`walletIdentityProof` permission tests | Done |
| 3 | Send, receive, balance & chain ingest | `task-1797730676117` | Passed (`--testTimeout=15000`): `balanceRead` (16/16), `pendingSend`, `spendGuard`, `chainIngest`, `sendPayment`, `utxoLockManager` | Done |
| 4 | BRC-39 history backup, restore & recompose | `task-1797730676493` | Passed: `historyEmptyGuard`, `recompose`, `historyBackup.restoreStages`, `deviceSync` (+ activityIsolation/defer/unlock), `brc38StreamExport`, `historyReplaceGuard`, `brc38HistoryRepair` | Done |
| 5 | Multi-device holding, move, handover & vault link | `task-1797730676862` | Passed (17.87s): `accountHolding`, `accountMove`, `accountHandover`, `accountRelease`, `directHandover`, `holdingFreshness`, `vaultAccountHolding`, `vaultLink` | Done |
| 6 | Multi-coin including `coin:sol` | `task-1797730677436` | **17 files / 112 tests passed, 0 failed** (`coinMethods`, `acceptedCoins`, `coinPalette`, etc.) | Done |
| 7 | 1sat/BRC-150 items & market flows | `task-1797730677815` | **52 files / 460 tests passed, 0 failed** (`oneSat*`, `collectableSend*`, `market*` 24/24 files / 244 tests + `collectable*`, `bsvMarket`, `brc100Handler.marketOrigin`, `handleMarket`) | Done |
| 8 | Messagebox & P2P notifications | `task-1797730678181` | Passed: `messageboxAuth`, `messageboxPeerAuth`, `messageTransport`, `messageStore`, `paymentNotice`, `noticeJournal` | Done |
| 9 | Offline, edge & failure cases | `task-1797730678586` | **7 files / 76 tests passed, 0 failed** (4.32s): `historyEmptyGuard`, `holdingFreshness`, `insufficientFunds`, `paymentRecoveryFailures`, `storageConnectionRecovery`, `unlockFailure`, `walletCoordinator` | Done |

## 2. Follow-Up Swarm: BNT, IPT, Swaps & Vault Root-Key Rotation

**418 tests passed, 0 failed** across 44 test file runs (executed directly via `npx vitest run`):

| Area | Scope | Test Files | Tests | Result |
|------|-------|------------|-------|--------|
| **BNT tokens** | `src/wallet/bnt/` (excl. `*.live.test.ts`), `bntPermission.test.ts`, `bntHoldingsMachine.test.ts` | 25 | 178 | Pass |
| **IPT tokens** | `src/wallet/bnt/ipt*.test.ts`, `handleIpt.test.ts`, `iptAcceptRequestMachine.test.ts` | 11 | 47 | Pass |
| **Swaps (Exolix + HTLC/offer-book)** | `src/wallet/swap/` (incl. `localChainTwinE2e.test.ts`, `settleFlow.test.ts`, `htlc.test.ts`, `offerBook.test.ts`, `swap.test.ts`), `swapOffersMachine.test.ts`, `swapSettleMachine.test.ts` | 16 | 179 | Pass |
| **Vault root-key rotation / migration** | `vaultMaster`, `vaultMasterChoice`, `vaultMigrationFoundation`, `vaultMigrationMachine`, `vaultMigrationMeta` (35 tests) + `walletEngineMigration`, `brc100Handler.migrationWrite`, `cloudMigrationIntent` (8 tests) | 8 | 43 | Pass |

*(Note: the 11 IPT files overlap with the 23 `src/wallet/bnt/` files; de-duplicated total across the four groups is 49 unique test files / 400 unique tests.)*

## 3. Gaps, Issues & Open Blockers

- **Test isolation leak (`src/wallet/swap/swap.test.ts`)**: During `Exolix post-deposit status follow (HC-S24-02)`, stderr logs `[swap] exolix ex-payout status unavailable — other test record` because the preceding `ex-payout` test leaves a record in the shared store.
- **No standalone unit test files**: `src/machines/bntMachine.ts`, `src/machines/swapMachine.ts`, `src/wallet/marketSwap.ts`, and `src/wallet/vaultMigrationJournal.ts` are not covered by dedicated `*.test.ts` files (only exercised indirectly, if at all).
- **Skipped live coverage**: `src/wallet/bnt/bntPort.live.test.ts` was excluded from the offline run.
- **External blockers (existing tasks)**:
  - `5e71459e`: SP1 Groth16 BNT step proof generation blocked on missing `sp1up`/`cargo-prove` toolchain and unpinned BRC-252 §4 vkey.
  - `63c2f00e`: BRC-253 countersigned `$handle` IPT migration blocked on external certifier/runtime contract.
