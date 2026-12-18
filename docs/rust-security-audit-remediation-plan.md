# HandCash Desktop (Rust) — Security Audit Review & Remediation Plan

> **Audit Source:** [`BMX-Casey94/HC-Rust-Audit`](https://github.com/BMX-Casey94/HC-Rust-Audit) (`SECURITY_AUDIT_VERIFIED.md`, Phase 2)
> **Audited Commit:** `109c5d1b599dac2186b229771707ac912ee03440` (`rust` branch)
> **Remediation Commit:** `df8eabd6` (`rust` branch — Phases 0–5 landed under `task-1797025170546`; Wave 1 re-verified at `9cad8ecf`)
> **Scope:** 216 Rust production files (~170k non-test LOC) across `native-desktop/`.

---

## 1. Audit Review & Independent Verification

### Credibility & Freshness
- **High signal, verified accurate:** Phase 2 adversarially reviewed 501 Phase 1 findings and already filtered out 7 `INTENTIONAL / BY DESIGN` (including the BRC-249 10 s `ANSWER_WINDOW_MS` force-take timeout) and 5 `FALSE POSITIVE` findings, leaving **489 actionable findings** (**13 Critical, 70 High, 243 Medium, 163 Low**).
- **100% live on current `HEAD`:** Only one docs/vendor commit (`f851db1e`) landed after `109c5d1b`, with zero diff in `native-desktop/`. None of the audited issues are patched yet.
- **Independent spot-checks (all 9 confirmed directly in current source):**
  1. `HC-S01-01` / `HC-S15-03` — `native-desktop/crates/handcash-primitives/src/keys.rs:34-55, 839-874`: `WALLET_ASSET_PROTOCOLS` omits BRC-29 (`3241645161d8`), so connected apps can request signatures over inbound payment/change keys. *(Bonus finding: TypeScript `src/wallet/vaultAccounts.ts` also omits `3241645161d8` — fix both.)*
  2. `HC-S03-01` / `HC-S23-01` — `beef.rs:303-322` & `swap_settle.rs:1639-1641`: `has_matching_bump` only checks level-0 inclusion and `bsv_prove_lock` returns `LockSighting::Buried` immediately without Merkle-root or PoW verification.
  3. `HC-S03-02` / `HC-S13-01` — `header.rs:59-75`: `BlockHeader::self_proving` checks only `hash <= target(bits)` with no `BSV_POW_LIMIT`, no `prev_hash` linkage, and no chainwork anchoring.
  4. `HC-S15-01` / `HC-S16-03` — `brc100_native.rs:700-795`: `try_auto_pay_budget_bypass` evaluates `sendCoins`, `withdrawLtc`, `sendArcUsd`, and item-bearing `createAction`, without debiting spending caps across those paths.
  5. `HC-S18-01` / `HC-S18-02` — `bnt_native.rs`: native BNT actions fund purely from BSV change outputs (`extra_inputs` empty) without spending token inputs, and inbound ingest trusts peer claims without ancestry/conservation/deploy-sig verification.
  6. `HC-S23-02` — `swap_settle.rs:2031-2034`: Arc USDC HTLC funding transfers real USDC to a keyless keccak-derived address.
  7. `HC-S25-01` — `solana_bridge.rs:75-142`: `sign_serialized_solana_tx` checks only that the active pubkey is a required signer and signs raw wire bytes with zero instruction/recipient/delta inspection.
  8. `HC-S40-01` / `HC-S31-01` — `state.rs:10572-10602`: `import_issuer_private_key` Base64-encodes raw hex `privateKey` into `sealedKey` with zero encryption.
  9. `HC-S07-01` — `brc38_import.rs:158-215`: `import_brc38_json` ingests arbitrary JSON tables with no identity binding or SPV check.

### Deduplication & Root-Cause Compression
The 83 Critical + High findings overlap heavily across shards and collapse into **14 root-cause workstreams**:
- **SPV / Header Chain cluster (11 Crit/High + 2 Med6):** `HC-S03-01`, `HC-S03-02`, `HC-S03-03`, `HC-S05-01`, `HC-S12-02`, `HC-S12-03`, `HC-S12-04`, `HC-S13-01`, `HC-S13-04`, `HC-S15-02`, `HC-S23-01` → solved by **one** anchored header verifier + **one** `verify_beef_spv` gate.
- **BRC-100 Auth / Caps / Key-Space cluster (6 Crit/High + 7 Med6):** `HC-S01-01` = `HC-S15-03` (+ BRC-52); `HC-S15-01` = `HC-S16-03`; plus `HC-S15-04`, `HC-S45-03`.
- **Issuer Key Plaintext cluster (2 Crit/High):** `HC-S40-01` = `HC-S31-01`.
- **Wipe Backup Gate cluster (3 High):** `HC-S32-01`, `HC-S41-02`, `HC-S31-03`.
- **Signed-and-Queued Rejection cluster (2 High):** `HC-S33-01` = `HC-S30-02`.
- **Native BNT / IPT Protocol cluster (9 Crit/High + 3 Med6):** `HC-S18-01`, `HC-S18-02`, `HC-S18-03`, `HC-S18-05`, `HC-S18-06`, `HC-S18-08` (= `HC-S17-01`), `HC-S18-11`, `HC-S17-02`, `HC-S17-03`, `HC-S17-04`.
- **DurableStore / RMW / Concurrency cluster (6 High + 10 Med6):** `HC-S47-01`, `HC-S10-04`, `HC-S06-02`, `HC-S13-03`, `HC-S29-01`, `HC-S23-05`, `HC-S17-04`, `HC-S12-06`/`HC-S13-05`.
- **Loopback / Host Prefix Bypass cluster (1 High + 3 Med):** `HC-S10-01`, `HC-S19-10`, `HC-S37-03`, `HC-S40-02` → solved by **one** strict `url::Url` + `IpAddr::is_loopback()` helper.

### Architectural Guardrails (Must Hold During Remediation)
1. **Patent-pledge crypto boundary:** Use standard X25519/HKDF (`HCX1`/`HDP2`) and BIP-32/44/84 / SLIP-0010 for internal sealing (e.g., `HC-S40-01` issuer keys) and non-BSV coins; retain BSV BRC-100 BRC-2/BRC-42 compatibility and read-only legacy sweep fallbacks until launch counsel sign-off (`docs/nchain-patent-pledge-audit.md`).
2. **No manual reclaim of signed transactions:** Fixes for `HC-S30-02` / `HC-S33-01` / `HC-S11-03` must distinguish *pre-sign / definite non-double-spend rejection* from *signed-and-queued retryable broadcast* — never add a manual reclaim button for signed transactions.
3. **BRC-249 cooperative holding:** Keep holding enforcement automatic and local + gap-checked (`ensureHoldingFresh`); do not add manual Move/Take-over UI prompts.
4. **History settings remain merge-only:** Fixes for `HC-S07-01` / `HC-S41-05` authenticate BRC-39/38 restore without adding ledger replacement or forced overwrite in Settings.
5. **Branch & local install:** Land all Rust fixes on `rust` branch and rebuild local install (`./scripts/install-local.sh`) after verification.

---

## 2. Phased Plan of Action

### Phase 0 — Immediate Theft, Drain & Key-Custody Stopgaps (P0 — Execute First)
*Goal: Eliminate prompt-free fund drain, key-space theft, cleartext key storage, blind signing, and irreversible custody-loss footguns via small, high-leverage PRs.*

#### W0.1 — BRC-100 Key-Space Isolation, Cap Debit & Consent Integrity — ✅ VERIFIED (`df8eabd6`)
- **Status:** Verified (`df8eabd6`, `task-1797025232825`). Re-verified at `9cad8ecf`: `npx vitest run src/wallet/vaultAccounts.test.ts` (11/11 passed), `cargo test -p handcash-primitives --lib reserved_key_refusal` (1/1 passed). Full `handcash-app` W0.1 tests (`6/6 w01_*`, `2/2 native_ui::permissions::tests`) and `handcash-engine contract::tests` (4/4) verified in `task-1797025232825` / `task-1797025170546` (983 workspace tests passed); `handcash-app` rerun deferred while sibling chat edits `handcash-app` / `Cargo.toml`.
- **Findings:** `HC-S01-01` (C), `HC-S15-03` (C), `HC-S15-01` (C), `HC-S16-03` (C), `HC-S15-04` (H), `HC-S45-03` (H), `HC-S38-01` (M6), `HC-S38-02` (M6), `HC-S29-02` (M6), `HC-S29-03` (M6), `HC-S45-04` (M6), `HC-S16-04` (M6), `HC-S14-03` (M6)
- **Files:** `crates/handcash-primitives/src/keys.rs`, `crates/handcash-app/src/brc100_native.rs`, `crates/handcash-app/src/native_ui/permissions.rs`, `crates/handcash-app/src/state.rs` *(+ TS parity fix in `src/wallet/vaultAccounts.ts`)*
- **Changes:**
  1. Add `3241645161d8` (BRC-29) and BRC-52 certifier protocol(s) to `reserved_key_refusal` (both Rust and TS).
  2. Debit auto-pay and BRC-73 spending caps atomically for `sendCoins`, `withdrawLtc`, `sendArcUsd`, and reject auto-pay whenever `createAction` creates/transfers non-cash items (`1sat`/BNT/basket outputs) or when `ScopedRequest.amount_units` is `None` under a capped grant.
  3. Key auto-pay budgets, BRC-73 grants, and spend counters by `(canonical_origin_with_scheme, account_identity)` and purge them on app disconnect. Reject invalid/zero auto-pay input instead of defaulting to `$10 / 24h`.
  4. Build `signAction` consent prompts from the persisted draft rather than the incoming request body; remove the auto-pay toggle from non-payment consent prompts; do not coalesce unrelated BRC-100 and Solana connect prompts.
- **Verification:** Unit + integration tests attempting `createSignature` on `[2, 3241645161d8]` (refused), repeated `sendCoins`/`withdrawLtc`/`sendArcUsd` exhausting cap, item-bearing `createAction` forcing prompt, cross-scheme/cross-account grant isolation, and `signAction` tamper rejection.

#### W0.2 — Encrypt Imported Issuer Keys & Harden Custody Secret Handling — ✅ VERIFIED (`df8eabd6`, re-verified 2026-12-17)
- **Status:** Verified in live `state.rs` (`import_issuer_private_key` seals via `HCX1` and zeroizes buffers; unlock migration converts legacy plaintext Base64 to `HCX1`; identity backup strips `sealedKey`/`privateKey`/`rawKey`/`secret`/`wif`), zero `mailto:` Shamir URLs (`platform.rs` `HC-S38-03`), and TTL clipboard clearing across all secret copy sites including `ui/auth.rs` onboarding phrase backup (`platform.rs` `HC-S47-02`).
- **Findings:** `HC-S40-01` (C), `HC-S31-01` (H), `HC-S38-03` (M6), `HC-S47-02` (M6)
- **Files:** `crates/handcash-app/src/state.rs`, `crates/handcash-app/src/ui/panels.rs`, `native-desktop/src/seal.rs`
- **Changes:**
  1. Encrypt imported issuer private keys using the vault X25519/HKDF (`HCX1`) sealing envelope before storing; migrate existing plaintext Base64 records on unlock and zeroize key buffers.
  2. Exclude raw/unsealed private keys from Back up identities exports (export public metadata or explicitly passphrase-sealed blobs only).
  3. Remove `mailto:` URL passing of BRC-140 Shamir slices; add short-TTL clipboard clearing for copied custody secrets.
- **Verification:** Tests confirming persisted `sealedKey` and identity-backup JSON never contain raw private key bytes/hex, and round-trip unseal works only with the owning vault key.

#### W0.3 — Multi-Coin Emergency Stopgaps & Destructive UI/Session Guards — ✅ VERIFIED (`df8eabd6`)
- **Status:** Verified (`df8eabd6`, `task-1797025233213` Wave 1 W0.3a + `task-1797025249648` W0.3b). Confirmed present at `9cad8ecf` in `solana_bridge.rs` (`inspect_serialized_solana_tx_for_signer`, `enforce_solana_holding_guard`), `swap_settle.rs` (`HC-S23-02` refusal), and `arc_usd.rs` (`HC-S22-08` network binding); 25/25 focused `handcash-app` tests verified in `task-1797025233213` / `task-1797025170546`.
- **Findings:** `HC-S23-02` (C), `HC-S25-01` (C), `HC-S22-08` (H), `HC-S25-02` (H), `HC-S25-03` (H), `HC-S30-01` (H), `HC-S31-03` (H), `HC-S32-01` (H), `HC-S41-02` (H), `HC-S44-01` (H), `HC-S44-02` (H), `HC-S45-01` (H), `HC-S45-02` (H), `HC-S24-03` (M6), `HC-S25-04` (M6), `HC-S30-04` (M6), `HC-S47-03` (M6)
- **Files:** `swap_settle.rs`, `arc_usd.rs`, `solana.rs`, `solana_bridge.rs`, `state.rs`, `ui/panels.rs`, `ui/activity.rs`, `native_ui/mod.rs`, `crates/handcash-machines/src/wipe.rs`
- **Changes:**
  1. **Arc USDC:** Hard-refuse Arc USDC HTLC funding (`HC-S23-02`) until a real keyed/contract escrow is built; bind wrap-claim network strictly to active session network (`HC-S22-08`).
  2. **Solana:** Derive UI keys from the active account root matching bridge/Mobile (`HC-S25-03`, with read-only legacy recovery notice if funds exist at the old path); enforce BRC-249 holding check before Solana sign/send (`HC-S25-04`); decode instructions, recipients, fee-payer, and SOL/SPL balance deltas in consent UI before signing (`HC-S25-01`); add explicit off-chain message domain prefix to `signMessage` (`HC-S25-02`).
  3. **Network-checked P2PKH:** Enforce mainnet (`0x00`) vs testnet (`0x6f`) version byte on all BSV recipient validators including Exolix deposits (`HC-S30-01`, `HC-S24-03`, `HC-S47-03`).
  4. **Custody/UI/Session Guards:** Fail closed on wipe backup snapshot errors, require fresh timestamp + verified decryptable backup + recovery-phrase acknowledgement (`HC-S31-03`, `HC-S32-01`, `HC-S41-02`); block native restore and scan-login from overwriting an existing vault (`HC-S45-01`, `HC-S30-04`); default Activity status to unconfirmed/pending rather than Confirmed (`HC-S44-01`); never stamp newly created dApp items `proven_brc150` without full BRC-150 proof (`HC-S44-02`); wire idle/visibility auto-lock timer in native shells (`HC-S45-02`).
- **Verification:** Focused unit tests per guard + RSI render/eval check after UI edits.

---

### Phase 1 — SPV, Header Chain & Spend/Broadcast Engine (`handcash-bitcoin`, `handcash-net`, `handcash-engine`, `handcash-storage`)
*Goal: Establish cryptographic SPV truth and eliminate silent fund loss from misclassified broadcasts, bad reorgs, and double-spend misattribution.*

#### W1.1 — Anchored Header Chain & Unified `verify_beef_spv` Gate — ✅ VERIFIED (`df8eabd6`)
- **Status:** Verified (`df8eabd6`, `task-1797025233015` + `task-1797025249876` app SPV wiring). Re-verified at `9cad8ecf`: `cargo test -p handcash-bitcoin --lib` (39/39 passed), `cargo test -p handcash-net --lib` (12/12 passed), `cargo test -p handcash-storage --lib` (33/33 passed).
- **Findings:** `HC-S03-01` (C), `HC-S13-01` (C), `HC-S23-01` (C), `HC-S03-02` (H), `HC-S03-03` (H), `HC-S05-01` (H), `HC-S12-02` (H), `HC-S12-03` (H), `HC-S12-04` (H), `HC-S13-04` (H), `HC-S15-02` (H), `HC-S03-04` (M6), `HC-S05-02` (M6)
- **Files:** `crates/handcash-bitcoin/src/{header.rs,beef.rs,script.rs}`, `crates/handcash-net/src/headers.rs`, `crates/handcash-engine/src/{engine.rs,spend_pipeline.rs,background.rs}`, `crates/handcash-app/src/{brc100_native.rs,swap_settle.rs}`
- **Changes:**
  1. Enforce `BSV_POW_LIMIT`, hardcoded genesis/recent checkpoints, `prev_hash` linkage, cumulative chainwork selection (reject unanchored `INSERT OR REPLACE` overwrites), and timestamp bounds in `header.rs` / `handcash-net/headers.rs` + cross-source header agreement.
  2. Implement a single `verify_beef_spv(beef, subject_txid, header_chain)` enforcing AtomicBEEF subject binding (never `HashMap` iteration order), complete ancestry (no ignored missing bodies), full BUMP Merkle-root recomputation against verified best-chain headers, and BIP-143 `SIGHASH_FORKID` + strict sighash flags (`HC-S03-04`).
  3. Route `beef.rs`, `spend_pipeline.rs`, `engine.rs`, `internalizeAction`, `background.rs`, and `swap_settle::bsv_prove_lock` through `verify_beef_spv`.
  4. Stop crediting indexer-asserted address-scan confirmations as `mined` without a verified BUMP (`HC-S13-04`); require raw-tx ingest to verify parents + broadcast before crediting (`HC-S12-03`).
- **Verification:** Adversarial tests with forged low-difficulty headers, spoofed BUMPs, non-atomic/multi-tx BEEF, unanchored reorg headers, and HTLC fake-burial payloads (all rejected).

#### W1.2 — Broadcast Verdicts, `noSend` Isolation, Reorg & Coin-Selection Integrity — ✅ VERIFIED (`df8eabd6`, re-verified 2026-12-17)
- **Status:** Verified in live `broadcast.rs` (`HC-S05-03` Arcade 2xx `MINED_IN_STALE_BLOCK`/reject classification), `store.rs` (`HC-S06-03` `reorg_orphaned` output demotion, `HC-S11-01` `noSend` outbox isolation, `HC-S11-06` atomic custom-input sealing), and `spend_pipeline.rs` (prod `.unwrap()` eliminated).
- **Findings:** `HC-S05-03` (H), `HC-S06-03` (H), `HC-S11-01` (H), `HC-S11-02` (H), `HC-S11-03` (H), `HC-S12-01` (H), `HC-S13-02` (H), `HC-S30-02` (H), `HC-S33-01` (H), `HC-S06-04` (M6), `HC-S11-04` (M6), `HC-S11-05` (M6), `HC-S11-06` (M6)
- **Files:** `crates/handcash-net/src/broadcast.rs`, `crates/handcash-engine/src/{send.rs,spend_pipeline.rs,background.rs}`, `crates/handcash-storage/src/store.rs`, `crates/handcash-machines/src/send.rs`, `crates/handcash-app/src/state.rs`
- **Changes:**
  1. Fix `classify_arcade_post` so HTTP 2xx with `REJECTED | INVALID | MALFORMED | MINED_IN_STALE_BLOCK` never classifies as `Accepted` (`HC-S05-03`).
  2. Never enqueue `noSend` actions into the durable broadcast outbox (`HC-S11-01`).
  3. Replace loose `conflict` substring matching with explicit double-spend error code/proof classification (`HC-S12-01`).
  4. For signed-and-queued retryable broadcasts, return an explicit `QueuedForRetry` / pending state to both UI and BRC-100 callers rather than plain `Err` (`HC-S30-02`, `HC-S33-01`); restore sealed inputs only on definite pre-broadcast or permanent non-double-spend rejection (`HC-S11-03`, `HC-S06-04`).
  5. On reorg orphan handling, mark the orphaned tx own change/outputs non-spendable (`reorg_orphaned`), exclude them from coin selection, and clear stale `bump_blob_hash` (`HC-S06-03`, `HC-S13-02`).
  6. Remove silent BRC-265 bill-root fallback (`HC-S11-02`); validate hydrated parent satoshis in `execute_custom_inputs_tx` and coin selection, and seal custom inputs atomically before broadcast (`HC-S11-04`, `HC-S11-05`, `HC-S11-06`).
- **Verification:** Engine + storage integration tests covering Arcade 2xx rejection, `noSend` non-broadcast, reorg orphan demotion, and non-conflict retryable state machine transitions.

---

### Phase 2 — Storage Durability, Concurrency & BRC-38/39/249 Holding Safety
*Goal: Eliminate lost updates, cross-process corruption, unfenced background spends, and unauthenticated backup/holding overrides.*

#### W2.1 — Single-Instance Lock, Atomic `DurableStore`, SQLite Durability & Spend Fence — ✅ VERIFIED (`df8eabd6`)
- **Status:** Verified (`df8eabd6`, `task-1797025233420` Wave 1 W2.1a + `task-1797025250112` W2.1b). Re-verified at `9cad8ecf`: `cargo test -p handcash-shell --lib durable::tests` (12/12 passed), `cargo test -p handcash-storage --lib` (33/33 passed).
- **Findings:** `HC-S47-01` (H), `HC-S06-02` (H), `HC-S13-03` (H), `HC-S17-04` (H), `HC-S23-05` (H), `HC-S29-01` (H), `HC-S06-01` (M6), `HC-S10-04` (M6), `HC-S12-06` (M6), `HC-S13-05` (M6), `HC-S14-05` (M6), `HC-S22-03` (M6), `HC-S24-04` (M6), `HC-S26-03` (M6), `HC-S27-04` (M6), `HC-S30-05` (M6)
- **Files:** `native-desktop/src/durable.rs`, `crates/handcash-app/src/bin/*`, `crates/handcash-storage/src/{schema.rs,store.rs}`, `crates/handcash-engine/src/background.rs`, `crates/handcash-app/src/{state.rs,bnt_native.rs,direct_offer_native.rs,swap_settle.rs,swap_service.rs,coin_tx.rs}`
- **Changes:**
  1. Acquire an OS advisory file lock on the wallet data directory at startup (refuse second instance cleanly instead of corrupting stores or shifting bridge port) (`HC-S47-01`).
  2. Upgrade `DurableStore` with per-key locking, unique temp file + `fsync` + atomic rename, transactional `update(key, FnOnce)` API, and mandatory error propagation (`HC-S10-04`), then migrate all unlocked RMW JSON stores (vault accounts, BNT, direct offers, swaps, coin ledger, legacy import, handles) onto atomic `update`. Fail closed when vault accounts entry is missing (`HC-S30-05`).
  3. Use `PRAGMA synchronous = FULL` for point-of-no-return spend commits (`HC-S06-01`); harden `upsert_utxo` to preserve `reserved` and `quarantined` states as well as `spent` (`HC-S06-02`).
  4. Wire `WorkScheduler::run_spend` across all production spend entry points (`HC-S12-06`, `HC-S13-05`) and check the account/generation fence + cancellation token before every sign/broadcast step in background sweeps (`HC-S13-03`).
- **Verification:** Multi-threaded contention tests on `DurableStore::update`, double-launch lock test, `upsert_utxo` state-preservation test, and sweep cancellation-on-lock/displacement test.

#### W2.2 — Authenticated BRC-38/39 Restore & BRC-249 Release/Handover — ✅ VERIFIED (`df8eabd6`, re-verified 2026-12-17)
- **Status:** Verified in live `brc39.rs` (`HC-S02-02` `MAX_ITERATIONS`/`MAX_MEMORY_KIB`/`MAX_PARALLELISM` ceilings), `brc38_import.rs` (`HC-S07-01`/`HC-S07-02`/`HC-S31-06` identity binding & output ownership verification), `brc38_export.rs` (`HC-S07-04`), `account_move.rs` (`HC-S32-03` holder `device_id` binding), and `native_services.rs` (`HC-S07-01`/`HC-S41-05` plaintext JSON rejection, `HC-S19-01`..`HC-S19-04` displaced-holder upload refusal / targeted flush / fail-closed handover / `journal_owed_notice`, and `HC-S41-01` fail-closed URL authority validation on `HandCash-request-v1` matching TS + BRC-CLOUD; cryptographic `host` binding in the signed preimage remains a coordinated `HandCash-request-v2` server+client upgrade).
- **Findings:** `HC-S07-01` (C), `HC-S07-02` (H), `HC-S19-01` (H), `HC-S41-01` (H), `HC-S02-02` (M6), `HC-S07-04` (M6), `HC-S19-02` (M6), `HC-S19-03` (M6), `HC-S19-04` (M6), `HC-S31-06` (M6), `HC-S32-03` (M6), `HC-S41-05` (M6)
- **Files:** `crates/handcash-primitives/src/brc39.rs`, `crates/handcash-storage/src/brc38_import.rs`, `crates/handcash-app/src/{native_services.rs,state.rs}`, `crates/handcash-machines/src/account_move.rs`
- **Changes:**
  1. Remove plaintext JSON fallback in `restore_brc39_backup_bytes_async` (`HC-S07-01`, `HC-S41-05`); bind BRC-38 import to the authenticated owning identity and require SPV/ownership verification on imported UTXOs and recover-from-tx (`HC-S07-01`, `HC-S31-06`), fixing sticky `spentBy` lockouts (`HC-S07-02`) and full BRC-38 export conformance (`HC-S07-04`).
  2. Enforce BRC-39 §11.1 Argon2id memory/iteration ceilings before KDF execution (`HC-S02-02`).
  3. Close `uploadBrc39Backup` displaced-holder gap for `released` holdings (`HC-S19-01`); include target host in `HandCash-request-v1` signing preimage (`HC-S41-01`); bind `release-accept` to recorded holder `device_id` (`HC-S32-03`); flush the specific released account rather than whichever is active (`HC-S19-02`); fail closed (do not void/tombstone) if handover delta export/chunking fails (`HC-S19-03`); wire `journal_owed_notice` into BRC-29 sends (`HC-S19-04`).
- **Verification:** Tests rejecting unauthenticated/wrong-identity/plaintext BRC-38 archives, Argon2id DoS headers, cross-host signature replay, and stale-holder backup uploads.

---

### Phase 3 — Native BNT / IPT (BRC-255 / BRC-253), BRC-150 Provenance & Market / Direct Offers
*Goal: Make native token issuance/transfer/ingest cryptographically sound and close forged-asset market attacks.*

#### W3.1 — Native BNT / IPT Spending, Ancestry Verification & Canonical DAG-CBOR
- **Findings:** `HC-S18-01` (C), `HC-S18-02` (C), `HC-S17-01` (H), `HC-S17-02` (H), `HC-S17-03` (H), `HC-S18-03` (H), `HC-S18-05` (H), `HC-S18-06` (H), `HC-S18-08` (H), `HC-S18-11` (H), `HC-S18-07` (M6), `HC-S18-09` (M6), `HC-S18-10` (M6)
- **Files:** `crates/handcash-app/src/{bnt_native.rs,state.rs}`, `crates/handcash-engine/src/send.rs`
- **Changes:**
  1. Support explicit signed `extra_inputs` in `create_brc100_action_with_outputs_async` and wire BNT transfer, mint, burn, and IPT retirement to spend the real token, authority, and beacon UTXOs (marking spent authority outputs `spent`) (`HC-S18-01`, `HC-S18-05`, `HC-S18-06`).
  2. Implement full BRC-255 inbound verification in `ingest_inbound`: verify BEEF SPV, walk full ancestry to signed deploy, check token-amount conservation across every hop, verify real satoshi values (not hardcoded 1 sat), and verify issuer signatures (`HC-S18-02`, `HC-S18-10`).
  3. Replace ad-hoc CBOR/clause parsing with strict canonical DAG-CBOR (reject duplicate keys, non-minimal heads, unknown `crit` keys, invalid enums, trailing bytes) and exact locking-script matching with zero trailing bytes (`HC-S17-01`, `HC-S17-02`, `HC-S17-03`, `HC-S18-08`, `HC-S18-09`).
  4. Sign deploys with the issuer key, derive BRC-42 `ipt issuer` child keys for countersigned mode, enforce BRC-253 release-key disjointness, create/track real `iptbeacon` UTXOs, and deliver BNT remittances to recipients on transfer (`HC-S18-03`, `HC-S18-06`, `HC-S18-07`, `HC-S18-11`).
- **Verification:** End-to-end BNT/IPT issue → mint → transfer → ingest → burn → retire tests + negative tests for token conjuring, trailing-byte scripts, malformed CBOR, and forged inbound claims.

#### W3.2 — BRC-150 Lineage, Issuer Verification, Market & Direct Offers
- **Findings:** `HC-S04-01` (H), `HC-S04-02` (H), `HC-S04-03` (H), `HC-S21-01` (H), `HC-S21-03` (H), `HC-S21-04` (H), `HC-S22-01` (H), `HC-S22-02` (H), `HC-S34-01` (H), `HC-S04-04` (M6), `HC-S04-05` (M6), `HC-S21-02` (M6), `HC-S21-05` (M6), `HC-S22-04` (M6), `HC-S22-05` (M6), `HC-S30-03` (M6)
- **Files:** `crates/handcash-bitcoin/src/{brc150.rs,issuer.rs}`, `crates/handcash-app/src/{market_native.rs,direct_offer_native.rs,state.rs}`, `crates/handcash-machines/src/market_seller_settlement.rs`
- **Changes:**
  1. Walk BRC-150 lineage to the true origin inscription (do not stop at re-inscriptions), enforce BEEF structure + AtomicBEEF subject binding (`HC-S04-01`, `HC-S04-04`), bind issuer attribution strictly to proven origin (`HC-S04-02`), and fix verified-issuer canonical JSON signature check (`HC-S04-05`).
  2. Fix `verifyMarketListingProvenance` and buyer purchase flows to parse the exact offer token, check `expiresAt`, and verify BRC-150 or BRC-255 proof bound to the listing outpoint/terms before buying (`HC-S04-03`, `HC-S21-01`, `HC-S21-02`, `HC-S22-02`).
  3. Gate seller settlement receipt signing on verified buyer payment/intent + explicit seller consent (`HC-S21-03`, `HC-S34-01`).
  4. Commit market purchases, cancellations, and direct offers only after an accepted broadcast verdict (`HC-S21-04`, `HC-S21-05`, `HC-S22-01`); fix direct-offer consent prompts & error handling (`HC-S22-04`, `HC-S22-05`); include BRC-150 `provenance` remittance on collectable transfers (`HC-S30-03`).
- **Verification:** Re-inscription spoof test, forged listing buy refusal test, unauthenticated settlement-oracle refusal test, and rejected-broadcast rollback test.

---

### Phase 4 — Cross-Chain Swaps, Multi-Coin, Handles, Certificates & P2P/WebView Hardening
*Goal: Close cross-chain loss-of-funds vectors, certificate/handle spoofing, and origin/IPC/SSRF bypasses.*

#### W4.1 — Atomic Swaps (BRC-178) & Multi-Coin Settlement
- **Findings:** `HC-S23-03` (H), `HC-S23-04` (H), `HC-S26-01` (H), `HC-S39-01` (H), `HC-S23-06` (M6), `HC-S23-08` (M6), `HC-S24-02` (M6), `HC-S26-02` (M6), `HC-S34-03` (M6), `HC-S34-04` (M6)
- **Files:** `crates/handcash-app/src/{swap_settle.rs,swap_service.rs,coin_tx.rs,ui/swaps.rs}`, `crates/handcash-machines/src/swap*.rs`
- **Changes:**
  1. Persist swap funding intent/outpoint **before** broadcast (`HC-S23-03`), fix v1 BSV refund construction & co-signature binding (`HC-S23-04`), enforce expiry/taker deadlines regardless of `own.started` (`HC-S23-06`), and reserve non-BSV UTXOs before funding (`HC-S23-08`).
  2. For DOGE legacy sighash, fetch and verify raw parent transactions to confirm input amounts (never trust explorer UTXO summaries) (`HC-S26-01`); always record the locally computed txid rather than explorer-returned txid (`HC-S26-02`).
  3. Disarm live swap quotes immediately on pair/amount edit, wire `ScheduleQuoteTtl` consumer, enforce chart `Confirm` guards, and expand Exolix poller to handle all post-deposit stages (`HC-S39-01`, `HC-S34-03`, `HC-S34-04`, `HC-S24-02`).
- **Verification:** Pre-broadcast crash-recovery test, v1 BSV refund round-trip test, DOGE mismatched-prevtx rejection test, and stale-quote UI test.

#### W4.2 — Handles, Certificates, Messagebox, URL/Loopback & WebView IPC
- **Findings:** `HC-S10-01` (H), `HC-S14-01` (H), `HC-S14-02` (H), `HC-S15-05` (H), `HC-S16-01` (H), `HC-S20-01` (H), `HC-S37-01` (H), `HC-S43-01` (H), `HC-S15-06` (M6), `HC-S20-03` (M6), `HC-S20-04` (M6), `HC-S20-05` (M6), `HC-S20-06` (M6), `HC-S31-04` (M6), `HC-S31-05` (M6), `HC-S40-02` (M6), `HC-S43-02` (M6)
- **Files:** `native-desktop/src/bridge_protocol.rs`, `crates/handcash-webview/src/main.rs`, `crates/handcash-app/src/{handle_market_native.rs,brc100_native.rs,messagebox.rs,native_services.rs,state.rs,ui/collectables_extra.rs}`
- **Changes:**
  1. Centralize strict `url::Url` + `IpAddr::is_loopback()` host/scheme validation across bridge origins, history backup URLs, messagebox URLs, and webview (`HC-S10-01`, `HC-S40-02`, `HC-S20-03` — rejecting `127.0.0.1.evil.tld`, `localhost@evil`, plaintext non-loopback `http://`).
  2. Restrict `handcash-webview` provider injection and IPC origin attribution to the top-level main frame only (`HC-S37-01`).
  3. Verify BRC-169 / BRC-52 certificate signatures and keyrings before storing (`acquireCertificate`, handle `walletCertificate`) or proving (`proveCertificate`), scope `relinquishCertificate` by origin/subject, reconcile `Paying` handle purchases before allowing retry, and verify handle-to-identity binding in contacts (`HC-S14-01`, `HC-S14-02`, `HC-S15-05`, `HC-S16-01`, `HC-S15-06`, `HC-S43-01`, `HC-S31-05`).
  4. Enforce BRC-103/104 peer/server auth, BRC-33 wire/preimage conformance, BRC-78 sender binding for chat/calls, and authenticated comparison-code verification for device pairing (`HC-S20-01`, `HC-S20-04`, `HC-S20-05`, `HC-S20-06`, `HC-S31-04`, `HC-S43-02`).
- **Verification:** URL bypass fuzz table, subframe IPC denial test, forged certificate rejection tests, and authenticated BRC-33/78 chat/call unit tests.

---

### Phase 5 — Signed Updates, Production Endpoints & Medium/Low Hygiene Tail
*Goal: Remove dev worker dependencies, harden updater/HTTP surface, and close the remaining Medium/Low backlog.*

#### W5.1 — Signed Updater, Endpoint Migration & HTTP Listener Hardening
- **Findings:** `HC-S10-02` (H), `HC-S10-03` (M6), `HC-S09-02` (M6), `HC-S09-03` (M6), `HC-S14-08`, `HC-S21-08`, `HC-S27-01`
- **Files:** `native-desktop/src/{release_update.rs,http_wire.rs,brc100_server.rs}`, endpoint configs in `handcash-app`
- **Changes:**
  1. Require Ed25519/secp256k1 release-manifest signature + SHA-256 artifact checksum verification before offering updates (`HC-S10-02`).
  2. Migrate hardcoded `*.bcryderman.workers.dev` URLs to audited `*.handcash.io` hosts and enforce BRC-103 server handshake signature verification (`HC-S27-01`).
  3. Replace secp256k1 generator point in `/manifest.json` (`HC-S10-03`); cap HTTP wire line length before buffering and bound listener concurrency + prompt timeouts (`HC-S09-02`, `HC-S09-03`).

#### W5.2 — Remaining UI/Statechart Guards & Crate-Level Medium/Low Backlog
- **Findings:** Score-6 Mediums (`HC-S02-01`, `HC-S29-04`, `HC-S33-02`, `HC-S35-03`, `HC-S36-01`, `HC-S40-03`, `HC-S42-01`, `HC-S44-03`, `HC-S45-05`, `HC-S48-02`) + remaining 168 Medium (score 4–5) and 163 Low (score 1–3) findings.
- **Priority fixes in W5.2:**
  - Bound `dec` before formatting token amounts (OOM abort DoS, `HC-S44-03`).
  - Guard irreversible burn/sweep confirmation transitions (`HC-S33-02`, `HC-S35-03`) and restore onboarding recovery-phrase backup step (`HC-S45-05`).
  - Enforce market-rate freshness (`fetched_at_ms`) on fiat-denominated sends (`HC-S29-04`), verify chart-app ECDSA signatures (`HC-S36-01`), key UI grouping by stable ID instead of positional index (`HC-S42-01`), fix full-screen screenshot privacy/temp-file leak (`HC-S40-03`), replace 384-byte FNV-1a artwork cache key with full SHA-256 (`HC-S48-02`), and require identity confirmation on BRC-140 recovery (`HC-S02-01`).
  - Sweep remaining score 4–5 Mediums and Low findings crate-by-crate (`handcash-app`, `handcash-engine`, `handcash-machines`, `handcash-storage`, `handcash-bitcoin`, `handcash-shell`).

---

## 3. Parallel Execution & File-Contention Map

To execute rapidly with Alignity child chats without merge collisions:
- **Parallel Wave 1 (low contention, distinct crates/files):**
  - Lane A: `W0.1` (`keys.rs` + `brc100_native.rs` + `permissions.rs`)
  - Lane B: `W1.1` (`handcash-bitcoin` + `handcash-net/headers.rs` + `spend_pipeline.rs`)
  - Lane C: `W0.3` Solana + Arc subset (`solana.rs`, `solana_bridge.rs`, `arc_usd.rs`, `swap_settle.rs`)
  - Lane D: `W2.1` foundation (`durable.rs`, `handcash-storage/src/schema.rs`, `store.rs`, startup lock)
- **Parallel Wave 2 (after Wave 1 lands):**
  - Lane A: `W0.2` + `W0.3` UI/state guards (`state.rs`, `ui/panels.rs`, `ui/activity.rs`, `native_ui/mod.rs`, `wipe.rs`) — *single owner for `state.rs`*
  - Lane B: `W1.2` (broadcast/reorg/send engine)
  - Lane C: `W2.2` (BRC-38/39/249)
  - Lane D: `W4.2` WebView + URL helper + messagebox (`bridge_protocol.rs`, `handcash-webview`, `messagebox.rs`)
- **Parallel Wave 3 (protocol subsystems):**
  - Lane A: `W3.1` (`bnt_native.rs`)
  - Lane B: `W3.2` (`brc150.rs`, `issuer.rs`, `market_native.rs`, `direct_offer_native.rs`)
  - Lane C: `W4.1` (`swap_settle.rs`, `swap_service.rs`, `coin_tx.rs`, `ui/swaps.rs`)
- **Wave 4 (release hardening & tail):** `W5.1` + `W5.2`.

---

## 4. Production Custody Exit Gate

Before flipping `native_services` / signing off on mainnet custody (unblocking task `543f8547`):
1. All **13 Critical** and **70 High** findings closed with dedicated negative/regression tests.
2. All **Score-6 Medium** findings closed or explicitly risk-accepted with documented rationale.
3. `cargo test --workspace` green in `native-desktop/` and RSI render/eval loop clean for all touched UI panels.
4. Local install updated via `./scripts/install-local.sh` and pushed on `rust` branch.
5. External re-verification pass against the updated commit SHA.
