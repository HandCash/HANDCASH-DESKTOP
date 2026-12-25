# Custody and Sync

Current behaviour on `master` (`v2.0.0`, pure-Rust desktop).

## Wallet layers (never conflate)

| Layer | Meaning | Primary entries |
|---|---|---|
| `custody` | Vault keys (BRC-157 / BRC-75 / BRC-140); one vault master derives every account (BRC-208: `m/0'/n'` for new vaults, legacy root = account 0). | `src/wallet/vault.ts`, `handcash-primitives` |
| `localState` | Local Toolbox database: managed change, baskets (`default`, `1sat`, `bntft`, `bntnft`, `iptft`, `iptnft`), remittance / `customInstructions`. | `src/wallet/session.ts`, `handcash-storage` |
| `chainIngest` | Network → `localState` (spendable review, legacy P2PKH, `1sat` import). **Dashboard Refresh runs this only.** | `src/wallet/chainIngest.ts` → `refreshFromChain` |
| `historyReplica` | Encrypted BRC-39 blob replicating `localState` (plus write-once on-device archive under `brc39-archive`). Never triggered by Refresh. | `src/wallet/deviceSync.ts`, `historyBackup.ts`, `brc39_archive.rs` |
| `balanceView` | Owned spendable cash = spendable managed change + unconfirmed change of live local sends (never assets/tokens). | `src/wallet/balanceView.ts` |
| `coordinator` | Serializes legal overlaps across chain ingest, spend, history, and recompose for UTXO safety. | `walletCoordinator.ts`, `walletCoordinatorMachine.ts`, `WorkScheduler::run_spend` |

- **Refresh** = `chainIngest` only. It never pulls BRC-39 and never reclassifies a live unconfirmed cheque as dead because an indexer omits it.
- **Recompose** = `historyReplica` then `chainIngest` (`recomposeWallet`). Runs on Unlock, History restore, empty-local first account open, or Pair Sync — never Dashboard Refresh.
- **Settings restore is merge-only.** Never offer ledger replacement or forced cloud overwrite in Settings; fresh-ledger recovery belongs to the separate recovery path.
- **Empty-local × remote overwrite** is isolated in `historyEmptyGuard.ts` (auto paths refuse; manual Upload may force).

## Custody & notice journals

Recipes the seed cannot regenerate are stored outside `localState` in durable storage (`durableStorage.ts` / `handcash-shell/src/durable.rs`) as append-only, content-addressed segments — never IndexedDB alone:

- **Custody journal** (`custodyJournal.ts`, sealed `custody.journal` beside BRC-39): records exact `internalizeAction` specs (`wallet payment`, `basket insertion`, and `coin payment` for BRC-213 §7). Captured before send/internalize returns; merges by set union; `spent` requires chain evidence, `released` only user relinquish.
- **Notice journal** (`noticeJournal.ts`, sealed `notices.journal` beside BRC-39): records owed BRC-29 payment notices with payee, derivation, and compact AtomicBEEF; tombstoned on delivery or handover void.
- **DurableStore atomicity** (`HC-S10-04`): per-key lock, unique temp file + `fsync` + atomic rename, transactional `update(key, FnOnce)`. SQLite spend commits use `PRAGMA synchronous = FULL` (`HC-S06-01`).

## SPV, headers & broadcast finality

- **Indexer = Finder, never Judge.** Explorer 404 is silence, not cancel.
- **Anchored header chain** (`handcash-bitcoin/src/header.rs`, `handcash-net/src/headers.rs`): enforces `BSV_POW_LIMIT`, checkpoints, `prev_hash` linkage, cumulative chainwork selection, timestamp bounds, and cross-source header checks (`HC-S03-02`, `HC-S13-01`).
- **Unified `verify_beef_spv` gate** (`handcash-bitcoin/src/beef.rs`): enforces AtomicBEEF subject binding, complete ancestry, full BUMP Merkle-root recomputation against verified best-chain headers, and BIP-143 `SIGHASH_FORKID` (`HC-S03-01`, `HC-S23-01`).
- **Finality states:** Signed AtomicBEEF is an unconfirmed cheque; `headerProven` / `mined` requires a SPV-verified BUMP. Arcade HTTP 2xx with `REJECTED | INVALID | MALFORMED | MINED_IN_STALE_BLOCK` never classifies as `Accepted` (`HC-S05-03`).
- **`noSend` isolation:** `noSend` actions never enter the durable broadcast outbox (`HC-S11-01`).
- **No manual reclaim of signed transactions:** Signed-and-queued retryable broadcasts return explicit `QueuedForRetry` / pending state (`HC-S30-02`, `HC-S33-01`). Sealed inputs are restored only on definite pre-broadcast or permanent non-double-spend rejection.
- **Reorg orphans:** Demoted to `reorg_orphaned`, excluded from coin selection, stale `bump_blob_hash` cleared (`HC-S06-03`, `HC-S13-02`).

## Multi-device vault account holding (BRC-208 / draft BRC-249)

- **Cooperative holding, not a security boundary.** Every install holds all vault keys; holding prevents accidental double-spends by naming one holder per account in signed `holder.json` beside each account's BRC-39 blob.
- **View without moving:** Selecting an account "On another device" only views it (`accountView.ts`, `VIEW` event: cached balance, no Toolbox, no signing). *Note: `handcash-aeon` `native_ui` does not yet project `VIEW` (open Dec 22 item M6).*
- **Move only on spend:** Spending from a viewed account triggers `takeViewedAccountForSpend` (`accountMove.ts`, `accountMoveMachine`):
  1. Sends signed `release-request` over the vault link (`vaultLink.ts`, BRC-246 `webrtpay/1`, box `vault-link`).
  2. Falls back to box `account-holding` if no link opens in 8 s or a frame is unacked.
  3. Live holder accepts and releases (active account flushes; idle held account writes `released`). No accept within 10 s (or no release within 2 min of accept) → forced take, no prompt.
  4. A request that cannot be sent fails closed; it never forces.
- **Gap freshness (`holdingFreshness.ts`):** Local holding is trusted until a gap (start, lock, switch, `online`, or >15 s pause), where `ensureHoldingFresh` performs one record read. Host unreachable → keep local holding.
- **Handover, never overwrite (`accountHandover.ts`):** Displaced holder stops its monitor, refuses backup upload (`HC-S19-01`), tombstones unbroadcast BRC-29 notices, voids them, and sends the sealed BRC-38 delta (`handover` parts) to self. Fails closed if export/chunking fails (`HC-S19-03`).

## Backup, restore & wipe guards

- **BRC-39 encryption:** Argon2id memory/iteration/parallelism ceilings enforced before KDF (`HC-S02-02`). Plaintext JSON fallback removed from `restore_brc39_backup_bytes_async` (`HC-S07-01`, `HC-S41-05`).
- **BRC-38 import:** Bound to the owning identity with ownership/SPV checks (`HC-S07-01`, `HC-S31-06`).
- **Wipe guard:** Fails closed on backup snapshot errors; requires fresh timestamp, verified decryptable backup, and recovery-phrase acknowledgement (`HC-S31-03`, `HC-S32-01`, `HC-S41-02`).
- **History host changes:** Only via `changeHistoryHost` (`historyHostChange.ts`): local guard, read-only check of new host, publish, roll back on failure. Never deletes from the old host.

## Related docs

- Rust layer crates: `native-desktop/crates/{handcash-primitives,handcash-storage,handcash-engine,handcash-app}`
- Specs: [`docs/specs/brc100-and-identity.md`](./brc100-and-identity.md), [`docs/specs/security-and-licensing.md`](./security-and-licensing.md)
- Hosted backup pruning, allowances & prepaid credits plan: [`docs/brc39-backup-pruning-and-credits.md`](../brc39-backup-pruning-and-credits.md)
