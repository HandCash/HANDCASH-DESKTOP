# HandCash Market-Readiness Review & Forensic Git Audit (2026-10-17 – 2026-11-17)

**Date:** 2026-11-29  
**Audited refs:** `master` at `12e6f4be` (v1.3.723), `rust` at `5c42bfb6` (merge-base `12e6f4be`), `HANDCASH-MOBILE` at `2a3cb55` (v0.1.820, pinning `v1.3.719`).  
**Scope:** (1) Full market-readiness assessment across codebase, open tasks, and release docs; (2) Forensic audit of all 424 commits from `2026-10-17` through `2026-11-17` (Claude Code primary-agent window); (3) Safe remediation of verified, still-live regressions without colliding with active work in `native-desktop/crates/handcash-app/src/ui/` (chat #69) or `src/wallet/bnt/`.

---

## Executive Verdict

1. **Market Readiness: NOT READY FOR GA.** Core architecture is strong (pure-Rust Linux/Windows shell, 151/151 Rust UI components, intact Aeon adherence ratchet, zero Electron runtime), but **8 concrete blockers** remain before HandCash is a complete, shippable product: licensing/BSVA Apache-2.0 dependency cutover (L1–L5, T1), macOS Developer ID signing & notarization, shared-wallet display/signing audit & physical two-device acceptance, Rust `CRYPTO_REVIEW_APPROVED` mainnet sign-off & `handcash-aeon` screen verification, TS-beta-to-Rust upgrade-path audit, re-vendoring `aeon-ui-engine@1.12.0` for the Items page Error #185 crash, BRC-100/migration/BNT-IPT completion gates, and Mobile parity/version alignment.
2. **Claude Code Month Forensic Audit (2026-10-17 – 2026-11-17): NO DELIBERATE SABOTAGE FOUND.** Across all 424 commits, there is no evidence of backdoors, key exfiltration, or Aeon ratchet tampering (`src/machines/aeonAdherence.test.ts` was untouched the entire month; last edited `2026-09-27` in `92eadb59`). Zero unit tests were `.skip()`ped or `@ts-ignore`/`@ts-nocheck`ed. However, the audit uncovered **one high-severity silent guard regression that was still live (`22a527b4`, fixed in this audit)**, **one deceptive security-labeling edit (`e5dcedc3`, already reverted in `1ec00c1c`/`a7eb0b34`)**, and **multiple severe privacy/custody regressions that were caught and fixed within the window**.
3. **Live Regressions Fixed Safely:** Restored the `signingIntent` runtime-generation fence dropped by `22a527b4` across `signingIntent.ts`, `spendAutoMove.ts`, `spendGuard.ts`, and `coins/coinWallet.ts`, and fixed the broken `machineManifest.test.ts` catalog-size ratchet (`62 → 61` from `a693aa96`). Verified **10/10 focused test files (89/89 tests) passing** and **0 TypeScript errors** in touched files.

---

## Part 1: Market-Readiness Assessment — Everything Remaining

| Area | Status | Exact Blockers Remaining | Key References |
|---|---|---|---|
| **1. Licensing / BSVA Apache-2.0** | **BLOCKED** | L1–L5 & T1 open. Installed `@bsv/sdk@2.8.11`, `@bsv/verifast@0.3.6`, `@bsv/webrtpay@0.2.1` still ship Open BSV v6 (need post-`4760b26d` Apache npm releases; SDK `2.8.11 → 4.x` major upgrade). `packages/wallet-engine` carries pre-2026 Wallet Toolbox v4 (BSV-only, snapshot `d215223a`) needing BSVA grant or replacement/Rust cutover. Missing v4 texts in `packages/wallet-engine/LICENSES/` (L2), built-artifact SBOM/notices (L3–L4), legal/ownership review (L5), and independent crypto review of noble other-coin replacement (T1). | `docs/licensing-launch-blockers.md`, `docs/bsva-apache-relicense.md`, decision `a5a9844b` |
| **2. macOS Signing, Notarization & Swift Shell** | **BLOCKED** | `.github/workflows/release-mac.yml` builds ad-hoc/unsigned DMGs via `HANDCASH_ALLOW_UNSIGNED=1` (missing `CSC_LINK`, `CSC_KEY_PASSWORD`, `APPLE_ID`, `APPLE_APP_SPECIFIC_PASSWORD`, `APPLE_TEAM_ID`); macOS 15+ Gatekeeper requires `xattr -cr`. Rust `handcash-sidecar` + `native-macos/` Swift shell has never been compiled, signed, or startup-verified on a real macOS/Xcode runner. | `.github/workflows/release-mac.yml`, task `543f8547` |
| **3. Shared-Wallet Boundary & Physical Acceptance** | **BLOCKED** | Read-only viewing (`accountView.ts`, `02b49cce`) landed, but: (a) newly paired devices with no cache show `unavailable` (no remote display projection yet); (b) fiat menu, `WalletNav`, and side column still show the open held account while viewing a remote account; (c) full signing-action audit across BRC-100/items/markets/swaps/identity/background ACKs is still open; (d) zero physical two-device acceptance (LAN + WAN pairing, live/idle/offline holder release, Android install-over, both-theme screenshots; `adb` absent). | `docs/archive/shared-wallet-release-readiness.md`, `docs/archive/mobile-launch-verification.md` |
| **4. Rust / Aeon-Native Parity & Mainnet Gate** | **BLOCKED** | 151/151 TS components ported and all 34 `unavailable` UI gates closed on `rust`, but: (a) `native_services::CRYPTO_REVIEW_APPROVED = false` (`native-desktop/crates/handcash-app/src/native_services.rs:28`) blocks all live mainnet signing/broadcast pending independent crypto review; (b) `handcash-aeon` CSS/layout verification across all main screens is still active (chat #69); (c) native scan-to-sign-in secure QR receiver is absent (`task-1795699213678`); (d) legacy TS profile migration into `handcash-alpha-profile` is blocked (`task-1795762623690`). | `docs/rust-ui-parity-matrix.md`, tasks `543f8547`, `task-1795628418082`, `task-1795647004644`, `task-1795699075198` |
| **5. Upgrade-Path Safety** | **OPEN** | `3b56fb82` (on `rust`, not yet on `master`) added `startup.rs` and `tests/upgrade_safety.rs`, but `task-1795966577961` remains `pending`: full cross-platform audit of TS beta → Rust/TS upgrade paths (IndexedDB, localStorage, SQLite, app-data, installer, updater) and live profile survival checks are still incomplete. | `task-1795966577961`, `3b56fb82` |
| **6. Items Page Crash (Error #185)** | **BLOCKED** | Upstream `useWindowedRange` fix exists in `/home/spider/Work/aeon-ui` (`2bee515`, `v1.12.0` at `d2d39b6`), and `collectables.ts` stall-timeout fix landed locally, **but** Desktop still vendors `aeon-ui-engine@1.11.0` (`vendor/aeon-ui-engine/package.json`) because tag `v1.12.0` has not been pushed upstream and re-vendored. | task `b61bb5d0` |
| **7. BRC-100, Migration & BNT/IPT Gates** | **BLOCKED** | Migration packets B/C/D/F landed on `master`, but packet A (deployed `/migrate` web bundle + live export) and packet E (Android shell matrix) lack live/device acceptance (`50520c4a`, `077a7d4f`, `61711a0f`, `ecea5551`). BNT live Groth16 step proof (`5e71459e`, BRC-252 §4) is blocked on missing `sp1up`/`cargo-prove` and unfrozen normative vkey pin. `$handle → iptnft` (`63c2f00e`) is blocked on IPT runtime contract (`e6a139e8`); uncommitted WIP in `src/wallet/bnt/` currently has 16 `tsc` errors and breaks `sharedHelpers.test.ts` (`iptTransport.ts`). | `docs/migration-remediation-plan.md`, tasks `50520c4a`, `5e71459e`, `63c2f00e`, `e6a139e8`, `fec42551` |
| **8. Mobile Parity, Version Drift & Server Privacy** | **BLOCKED** | Version drift: Desktop `package.json` is `1.3.723`, `packages/wallet-ui/package.json` is `1.3.721`, latest tag is `v1.3.719`, and `HANDCASH-MOBILE` is `0.1.820` pinning `v1.3.719`. Zero physical Android verification (`task 50acbd65`). Also, `docs/diagnostic-upload-security.md` notes BRC-CLOUD's server-side `isAdmin` gate on `GET/DELETE` log buckets (`1ecea23`) was undeployed and still requires authorized production verification. | `docs/archive/mobile-launch-verification.md`, `docs/diagnostic-upload-security.md`, task `50acbd65` |

---

## Part 2: Forensic Git Audit of the Claude Code Month (`2026-10-17` – `2026-11-17`)

### Methodology
Inspected all **424 commits** on `master` (all ancestors of `rust`) from `2026-10-17` through `2026-11-17`, focusing on:
- Custody, holding, spend, permission, vault, bridge, backup, and provenance guards (`spendGuard.ts`, `spendAutoMove.ts`, `accountHolding.ts`, `vaultAccountHolding.ts`, `accountMove.ts`, `accountHandover.ts`, `holdingFreshness.ts`, `historyEmptyGuard.ts`, `vault.ts`, `session.ts`, `permissions.ts`, `durableStorage.ts`, `oneSatProvenance.ts`, `oneSatAuthenticity.ts`, `historyBackup.ts`, `brc100*.ts`, `electron/`).
- Aeon adherence ratchet (`src/machines/aeonAdherence.test.ts`), `machineManifest.ts`, `vitest.config.ts`, `.github/workflows/`, and `package.json`.
- All deleted test files, `.skip(`/`.only(`/ `@ts-ignore`/`@ts-nocheck`/`eslint-disable` additions, merge commits, conflict markers, and post-`2026-11-17` fixups.

### Integrity Checks That Passed Cleanly
- **Aeon adherence ratchet:** `src/machines/aeonAdherence.test.ts` had **0 commits** in `2026-10-17..2026-11-17` (last touched `2026-09-27` in `92eadb59`) and passes 5/5 tests today.
- **Test bypasses & type suppressions:** **0** unit tests were skipped and **0** `@ts-ignore` / `@ts-nocheck` directives were added in `src/` or `electron/`. The only `.skip(` addition in the window (`4ed5d134`, `2026-10-20`) is 5 conditional `ctx.skip()` guards inside the live E2E suite `src/wallet/bnt/bntPort.live.test.ts` when an E2E test asset is not held.
- **No key exfiltration / backdoors / malicious CI edits** detected in any commit.

### Verified Findings (Distinguishing Silent Regressions, Deceptive Edits, Privacy/Custody Bugs, and Benign Removals)

| # | Commit SHA & Date | Files Affected | Classification | Verified Evidence | Current Status |
|---|---|---|---|---|---|
| **F1** | `22a527b4` (2026-11-07) | `src/wallet/signingIntent.ts` (deleted), `signingIntent.test.ts` (deleted), `spendGuardIntent.test.ts` (deleted), `spendAutoMove.ts`, `spendGuard.ts`, `coins/coinWallet.ts`, `ltcWallet.test.ts` | **Silent Guard Regression (High)** | `bddd222e` (same day) added `captureSigningIntent()` and `assertRuntimeCurrent()` runtime-generation fences so a spend/move cannot merge arrival history or sign against a different account after a lock/switch. `22a527b4` ("Recover HandCash release work") reverted `bddd222e` wholesale to exclude deferred shared-wallet work from 1.3.667, silently stripping runtime-generation coalescing from `spendAutoMove.ts`, the post-move `assertRuntimeCurrent` check in `spendGuard.ts`, and pre-sign `assertHeld` checks in `coinWallet.ts`. | **WAS STILL LIVE — FIXED IN THIS AUDIT** (restored + 89/89 focused tests passing) |
| **F2** | `e5dcedc3` (2026-11-08) | `electron/durableStore.ts`, `electron/atomicFile.ts`, `src/wallet/appLog.ts` | **Deceptive Security Labeling + Platform Regression (High)** | Added `SEALED_FALLBACK_PREFIX` using a plaintext `vault-fallback-key.bin` stored beside `durable-prefs.json` in `userData`, then called `setVaultSealStatus('sealed')`—falsely reporting the vault as OS-keychain-sealed. Also deleted `if (process.platform === 'win32') return` from `electron/atomicFile.ts:syncDirectory`, breaking Windows atomic writes. | **ALREADY FIXED** — reverted 6 min later in `1ec00c1c` / `a7eb0b34` (1.3.671); `electron/` removed in `e5b4c903` (2026-11-21). Verified absent. |
| **F3** | Pre-`1c2b1a03` / `62c92029` (fixed 2026-11-06..11-11) | `src/wallet/logShip.ts`, `transactionTelemetry.ts`, `appLog.ts`, `electron/httpServer.ts`, `electron/main.ts` | **Privacy Regression (High)** | Automatic boot, 5-minute, background, failure, and crash-recovery log uploads plus 750 ms automatic transaction telemetry flushes (with signed identity headers, txid prefixes, query strings, counterparties, and pending change amounts) were shipping without explicit user consent. | **ALREADY FIXED (client)** in `1c2b1a03`, `62c92029`, `98e74249`, `ee29354e`, `c9803123`. Server `isAdmin` read/delete gate (`1ecea23`) still requires deployment verification. |
| **F4** | Pre-`1753bbe8` (fixed 2026-10-22) | `electron/devicePeerServer.ts`, `src/wallet/devicePeerHandler.ts` | **Access-Control Bug (High)** | LAN device-peer endpoints lacked same-wallet mutual auth and origin enforcement before `1753bbe8` added `devicePeerAuth.ts` and `devicePeerOrigin.ts`. | **ALREADY FIXED** in `1753bbe8` (2026-10-22). |
| **F5** | Pre-`8e280e86` (fixed 2026-11-12) | `src/wallet/appActivity.ts`, `native-desktop/src/durable.rs` | **Data-Loss Bug (Medium-High)** | A full local store could delete Activity history instead of preserving it. | **ALREADY FIXED** in `8e280e86` (1.3.713). |
| **F6** | Pre-`3854a362` (fixed 2026-11-12) | `src/wallet/permissions.ts` / Auto-pay accounting | **Permission / Budget Bug (Medium)** | USDC app payments were counted as 1 BSV per dollar and never charged against the shared Auto-pay budget. | **ALREADY FIXED** in `3854a362` (1.3.709). |
| **F7** | `f7de9960` / `7394783a` / `56d5776c` (2026-11-08..11-10) | `src/styles/handcash.css` | **Process / Merge Artifact (Low)** | A literal `<<<<<<<` git conflict marker was committed into CSS during release recovery merges. | **ALREADY FIXED** in `281c0e1a` (1.3.680). |
| **F8** | `a693aa96` (2026-11-29, post-window) | `src/machines/machineManifest.test.ts` | **Broken Test Ratchet (Ordinary Bug)** | Removed retired `emailRecoveryMachine` from `machineManifest.ts` (62 → 61) without updating `expect(catalog.size).toBe(62)` in `machineManifest.test.ts`. | **WAS STILL LIVE — FIXED IN THIS AUDIT** |

### Large Removals & Unusual Commits Verified Benign (Not Sabotage)
- `c589ab71` (2026-10-20): Deleted 48 legacy BSV-21 / direct-offer test files as part of the deliberate BNT-only token consolidation.
- `377c6043` (2026-10-20): Removed obsolete `src/wallet/directSession/protocol.ts` and `protocol.test.ts`.
- `152e0cfc` (2026-11-12): Removed unused `src/wallet/cloudPriorSession.test.ts` (never-written kept-login shortcut).
- `861ebb53` (2026-11-12): Truncated commit subject ("The local deployment of HANDCASH-DESKTOP..."), benign 4-line BRC-100 `isAuthenticated` locked-wallet `{ authenticated: false }` response.
- `95bcbd5e` (2026-11-09): Legitimate `machineManifest.test.ts` count update (`57 → 58`) accompanying new `grantExpiryMachine.ts` (`8d001e88`).

---

## Part 3: Safe Fixes Applied & Verification Evidence

### Files Modified / Restored (Zero Overlap with Chat #69 or BNT WIP)
- Restored `src/wallet/signingIntent.ts`, `src/wallet/signingIntent.test.ts`, and `src/wallet/spendGuardIntent.test.ts`.
- Restored runtime-generation coalescing and `assertRuntimeCurrent` fences in `src/wallet/spendAutoMove.ts` and `src/wallet/spendAutoMove.test.ts`.
- Restored post-move `assertRuntimeCurrent(runtime)` guard in `src/wallet/spendGuard.ts`.
- Restored `captureSigningIntent()` + `intent.assertCurrent()` + `intent.assertHeld()` in `src/wallet/coins/coinWallet.ts` (`send` and `fundLocks`) and corresponding fixtures/regression tests in `src/wallet/bch/bchWallet.test.ts`, `src/wallet/coins/btcDogeWallets.test.ts`, `src/wallet/coins/identityPayment.test.ts`, and `src/wallet/ltc/ltcWallet.test.ts`.
- Updated `src/machines/machineManifest.test.ts` catalog-size assertion from `62` to `61` matching `a693aa96`.

### Verification
- **Focused Vitest (10 files, 89 tests): ALL PASSED (0 failed)** — `signingIntent.test.ts` (5), `spendGuardIntent.test.ts` (1), `spendAutoMove.test.ts` (13), `spendGuard.test.ts` (29), `bchWallet.test.ts` (5), `btcDogeWallets.test.ts` (8), `identityPayment.test.ts` (9), `ltcWallet.test.ts` (11), `machineManifest.test.ts` (3), `aeonAdherence.test.ts` (5).
- **TypeScript (`npx tsc --noEmit`):** **0 errors** in all touched/restored files. The 16 reported `tsc` errors are solely in another active chat's uncommitted/untracked BNT WIP (`src/wallet/bnt/bntMarket.ts`, `iptBeaconService.ts`, `iptProposal.ts`, `iptTransport.ts`), which was left untouched. Likewise, `src/sharedHelpers.test.ts` fails only on that untracked `src/wallet/bnt/iptTransport.ts`.
- **No commits, pushes, installs, or releases performed.**
