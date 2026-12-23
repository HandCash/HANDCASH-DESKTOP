# Live Ledger — Security Remediation (`HC-Rust-Audit`)

Last consolidated: 2026-12-22 (`master`, post pure-Rust cutover `task-1797821509688`).  
Source plan: [`docs/rust-security-audit-remediation-plan.md`](../rust-security-audit-remediation-plan.md) · Audit: [`BMX-Casey94/HC-Rust-Audit`](https://github.com/BMX-Casey94/HC-Rust-Audit) (`SECURITY_AUDIT_VERIFIED.md`, Phase 2: **489 actionable findings** — 13 Critical, 70 High, 243 Medium, 163 Low).

**Primary remediation commit:** `df8eabd6` (`rust` branch). Follow-up hardening through `9a372579`.

## Workstream status (`W0.1` – `W5.2`)

| ID | Workstream | Severity | Status | Evidence / Remaining work |
|---|---|---|---|---|
| **W0.1** | BRC-100 key-space isolation, cap debit & consent integrity | C/H/M6 | **VERIFIED** | `df8eabd6` (`task-1797025232825`). `3241645161d8` (BRC-29) & BRC-52 blocked in Rust + TS; atomic cap debit on `sendCoins`/`withdrawLtc`/`sendArcUsd`; item-bearing `createAction` forces prompt; persisted-draft `signAction` consent. |
| **W0.2** | Encrypt imported issuer keys & harden custody secret handling | C/H/M6 | **VERIFIED** | `df8eabd6`, re-verified 2026-12-17. `HCX1` sealing + zeroize + unlock migration; backup exports strip raw keys; `mailto:` Shamir removed; TTL secret clipboard incl. onboarding phrase (`43247a08`). |
| **W0.3** | Multi-coin emergency stopgaps & destructive UI/session guards | C/H/M6 | **VERIFIED** | `df8eabd6` (`task-1797025233213`, `task-1797025249648`). Arc USDC HTLC funding hard-refused; Solana TX inspection + holding guard + account-root derivation; network-checked P2PKH; fail-closed wipe gate; idle auto-lock. |
| **W1.1** | Anchored header chain & unified `verify_beef_spv` gate | C/H/M6 | **VERIFIED** | `df8eabd6` (`task-1797025233015`, `task-1797025249876`). `BSV_POW_LIMIT`, checkpoints, `prev_hash`, chainwork; `verify_beef_spv` wired across `beef.rs`, `spend_pipeline.rs`, `engine.rs`, `internalizeAction`, `background.rs`, `swap_settle::bsv_prove_lock`. |
| **W1.2** | Broadcast verdicts, `noSend` isolation, reorg & coin selection | H/M6 | **VERIFIED** | `df8eabd6`, re-verified 2026-12-17. Arcade 2xx reject classification (`HC-S05-03`), `noSend` outbox isolation (`HC-S11-01`), `reorg_orphaned` demotion (`HC-S06-03`), atomic custom-input sealing (`HC-S11-06`), prod `.unwrap()` removed in `spend_pipeline.rs`. |
| **W2.1** | Single-instance lock, atomic `DurableStore`, SQLite durability & spend fence | H/M6 | **VERIFIED** | `df8eabd6` (`task-1797025233420`, `task-1797025250112`). OS advisory lock (`HC-S47-01`), atomic `DurableStore::update` (`HC-S10-04`), `PRAGMA synchronous = FULL` on spend commits, `upsert_utxo` state preservation, `WorkScheduler::run_spend` fence. |
| **W2.2** | Authenticated BRC-38/39 restore & BRC-249 release/handover | C/H/M6 | **VERIFIED*** | `df8eabd6`, re-verified 2026-12-17. Argon2id ceilings, plaintext JSON restore rejected, BRC-38 identity binding, displaced-holder upload refusal, targeted flush, fail-closed handover, `journal_owed_notice`, URL authority check on `HandCash-request-v1`. *Note: cryptographic `host` binding in signed preimage requires coordinated `HandCash-request-v2` server+client upgrade.* |
| **W3.1** | Native BNT/IPT spending, ancestry verification & canonical DAG-CBOR | C/H/M6 | **OPEN** | Findings: `HC-S18-01` (C), `HC-S18-02` (C), `HC-S17-01`..`03`, `HC-S18-03`/`05`/`06`/`08`/`11` (H), `HC-S18-07`/`09`/`10` (M6). Need verified `extra_inputs` spending, full ancestry/conservation in `ingest_inbound`, strict DAG-CBOR, beacon UTXO tracking, issuer sigs. |
| **W3.2** | BRC-150 lineage, issuer verification, market & direct offers | H/M6 | **OPEN** | Findings: `HC-S04-01`..`03`, `HC-S21-01`/`03`/`04`, `HC-S22-01`/`02`, `HC-S34-01` (H) + M6. Need full origin lineage walk, offer-token/`expiresAt` binding, seller receipt consent gating, broadcast-verdict commit gating. |
| **W4.1** | Atomic swaps (BRC-178/256) & multi-coin settlement | H/M6 | **OPEN** | Findings: `HC-S23-03`/`04`, `HC-S26-01`, `HC-S39-01` (H) + M6. Need pre-broadcast funding intent persistence, v1 BSV refund co-sig binding, DOGE raw prevtx amount verification, quote disarm on edit. |
| **W4.2** | Handles, certs, messagebox, URL/loopback & WebView IPC | H/M6 | **PARTIAL / OPEN** | Strict loopback URL helpers (`bridge_protocol.rs`, `brc185.rs`) and `brc100_server`/`spend_ledger` hardening landed (`93bed19e`, `971aa698`). Still verify/close WebView main-frame IPC (`HC-S37-01`), cert checks (`HC-S14-01`/`02`, `HC-S15-05`), and full BRC-103/104/33/78 auth (`HC-S20-01`..`06`). |
| **W5.1** | Signed updater, endpoint migration & HTTP listener hardening | H/M6 | **PARTIAL / OPEN** | `native-desktop/` consolidated onto `handcash_primitives::{PUBLIC_BRC_CLOUD_ORIGIN, PUBLIC_BRC_CLOUD_HOST, PUBLIC_BRC_CLOUD_MESSAGEBOX_URL}` with **0** `bcryderman.workers.dev` prod refs (`9a372579`, `d75737cb`, `task-1797447944562`); preprod defaults dropped (`971aa698`); legacy TS `src/` removed (`task-1797821509688`); 0 prod `.unwrap()` in target custody/settlement/core files. Remaining: signed release-manifest updater (`HC-S10-02`), listener caps/manifest generator point (`HC-S10-03`). |
| **W5.2** | Remaining UI/statechart guards & Medium/Low backlog | M6/M/L | **OPEN** | Score-6 Mediums (`HC-S02-01`, `HC-S29-04`, `HC-S33-02`, `HC-S35-03`, `HC-S36-01`, `HC-S40-03`, `HC-S42-01`, `HC-S44-03`, `HC-S45-05`, `HC-S48-02`) plus remaining 4–5 Medium and Low crate sweep. |

## Production custody exit gate

Before declaring mainnet custody ready (unblocking task `543f8547`):
1. All **13 Critical** and **70 High** findings closed with negative/regression tests (`W3.1`–`W5.1` remaining).
2. All **Score-6 Medium** findings closed or explicitly risk-accepted.
3. `cargo test --workspace` green in `native-desktop/` and RSI render/eval clean for touched UI panels.
4. Local install rebuilt (`./scripts/install-local.sh`) and pushed on `master`.
5. External re-verification pass against the release commit SHA (`docs/public-security-audit-scope.md`).

## Licensing gates (summary)

See [`docs/specs/security-and-licensing.md`](../specs/security-and-licensing.md) and [`docs/licensing-launch-blockers.md`](../licensing-launch-blockers.md): **L2 CLOSED** (source/local packaging); **L1, L3, L4, L5, T1 OPEN**.
