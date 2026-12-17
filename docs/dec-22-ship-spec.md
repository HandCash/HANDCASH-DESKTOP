# HandCash Desktop — December 22, 2026 Ship Specification

**Target Ship Date:** Tuesday, December 22, 2026
**Audit Baseline:** `rust` branch @ `3c2d85f1` (`v1.3.724` in `package.json`), **working tree dirty** with uncommitted M2/M3/M6-service work. Pre-drop re-audit December 16, 2026.
**Window:** 6 calendar days remaining (Dec 16 – Dec 22, 2026)
**Status:** Execution Spec with current completion status. This pass updated docs only; no wallet code was modified.

---

## 1. Locked Product & Architecture Decisions

1. **Pure-Rust Native Desktop Baseline:** HandCash Desktop ships from the `rust` branch as `handcash-aeon` (`--no-default-features --features aeon`, pure-Rust `aeon-native` Taffy + Parley + Vello, zero Electron, zero Node runtime, zero WebKitGTK). `handcash-desktop` (`--features desktop`) remains an opt-in fallback (`--desktop` / `HANDCASH_USE_DESKTOP=1`) and is not the primary launch artifact. Existing user wallet-data directories must be preserved in place without silent profile moves.
2. **IPT Stays IN SCOPE:** Issuer-Protected Tokens (`iptft` / `iptnft`, BRC-253 countersigned mode) are **not deferred**. Core IPT issuance, countersigned transfer (including remote issuer acceptance), beacon liveness/retirement, silence-release claims, and `handcash-aeon` display/transfer UX must finish and harden by Dec 22.
3. **Settings -> Labs Gating Rule:** Nothing that misses launch quality is deleted. Any partially-finished or below-launch-bar feature is gated behind **`Settings -> Labs`** (`handcash.labs.v1`, off by default) until it reaches production polish. Specifically, **P2P Chat & Calls** does not meet a Telegram-quality bar in `handcash-aeon` and moves behind Labs for Dec 22.

---

## 2. Current State Snapshot (Verified Dec 16, 2026)

This snapshot is the `rust` checkout at `3c2d85f1` **plus the current uncommitted working tree**. HEAD is still `3c2d85f1`; Labs, IPT, and read-only service work has not been committed. `cargo test --workspace` was **not** re-run in this pass (active sibling chat holding the project Cargo lock). RSI Identity scorecard currently reports 100/100 (iteration 42) and was not re-rendered here.

| Area | Current verified state | Evidence |
|---|---|---|
| **Renderer & Core Shell** | `handcash-aeon` remains the launch artifact. Local BRC-100 bridge, DurableStore, and native crates are present. | `rust` @ `3c2d85f1`, `native-desktop/crates/` |
| **Beta P0 Privacy/Vault Audit** | `.alignity/beta-p0-audit.md` still records all 8 P0 blockers resolved. This pass did not re-run those tests. | `.alignity/beta-p0-audit.md` |
| **Security Audit (`HC-Rust-Audit`)** | Remediation plan still marks Wave 1 (`W0.1`, `W0.3`, `W1.1`, `W2.1`) verified. Remaining workstreams `W0.2`, `W1.2`, `W2.2`, `W3.1`, `W3.2`, `W4.1`, `W4.2`, `W5.1`, `W5.2` are **not** marked verified. Dirty files include many of those paths. Issuer-key import now writes an `hcx1:` envelope in tests, but that is not a closed M1. | `docs/rust-security-audit-remediation-plan.md`, `state.rs` HCX1 test |
| **IPT (`bnt_native.rs`)** | Remote HTTPS + BRC-78 `ipt` messagebox submit, inbound acceptor, `finalize_accepted_ipt_proposal`, beacon renew / silence / hash-release claim, 2-of-3 shared-issuer tests, and `handcash-aeon` badges/transfer/renew/retire UI are in the dirty tree. Live two-wallet IPT and a re-run of the IPT suite were not done in this pass. Async remote accepts still return `pending-issuer` until the inbox finalizes. | `bnt_native.rs`, `messagebox.rs`, `native_ui/panels.rs`, `brc100_native.rs` |
| **Labs cut-list** | All seven flags exist in Rust `LabFeature` and TS `labs.ts`, default off. UI and chat/P2P-swap pollers gate on the flags. `npx vitest run src/wallet/labs.test.ts` passed 5/5. Rust `m3_labs_cut_list_*` exists; this pass did not run it. | `state.rs`, `labs.ts`, `native_ui/*`, `ui/*`, `labs.test.ts` |
| **Release Signing & Endpoints** | Updater still pins the NUMS placeholder key. macOS CI still sets `HANDCASH_ALLOW_UNSIGNED=1` when secrets are missing. Windows workflow has no Authenticode. `brc-cloud.bcryderman.workers.dev` remains the live default in `health.rs`, `market_native.rs`, `handle_market.rs`, `brc100_native.rs`, `service_directory.rs`, CLI trust defaults, and messagebox allow-lists. Release workflows do not sign `handcash-release-manifest.json`. | `release_update.rs`, `.github/workflows/release-*.yml`, `health.rs:10` |
| **Licensing & SBOM** | `L2` remains closed. Local packagers emit SBOM/notices (`scripts/package-native-desktop.mjs`, macOS `sbom.cdx.json`). `L3`/`L4` stay OPEN until signed release artifacts are inventoried. `L1`/`L5` stay OPEN for counsel. | `docs/licensing-launch-blockers.md` |
| **Read-only shared wallet** | TS `accountView.ts`, Rust menu VIEW semantics, `view_account_summary` / `take_viewed_account_for_spend`, and the **fallback** `handcash-desktop` chrome/dashboard implement read-only viewing. **`handcash-aeon` `native_ui/` has no viewed-account wiring.** Mobile `ui-core-source.json` still pins Desktop `1.3.719` / `3c1f55ec`; artifact pin is `1.3.724` / `9cad8ecf` dirty, not current HEAD. | `wallet_account_menu.rs`, `ui/chrome.rs`, `ui/dashboard.rs`, `native_ui/`, `HANDCASH-MOBILE/ui-core-source.json` |

---

## 3. Ship-Ready Core vs. Must-Finish-by-Dec-22 Worklist

### 3.1 Ship-Ready Core (Maintain & Regression-Test Only)

These surfaces are built and wired. This pass did **not** re-run their regression suites:

- **Vault & Custody:** AES-GCM + PBKDF2 local vault, 24-word recovery phrase, BRC-140 2-of-3 key slices, multi-account sub-wallets, password re-auth on backup/wipe, auto-lock timer, single-instance data-dir lock, `DurableStore` atomic `update` + OS keyring fail-closed sealing.
- **BSV Payments & Receive:** BRC-29 peer payments (`$handle`, P2PKH, `peerpay:`, pubkey), Atomic BEEF + anchored SPV (`verify_beef_spv`), same-vault receive/heal (`3c2d85f1`), 12-currency live FX, Activity ledger with unconfirmed-by-default status.
- **Native Multi-Chain Coins & Core Swaps:** Native UTXO hold/send/receive for BTC, LTC, BCH, DOGE (standard BIP-44/84 + Ephemeral Stealth) and native Arc USD (Circle USDC on Arc EVM); Exolix fixed-rate swaps.
- **1Sat Ordinals & Open BNT:** `1sat` receive/hold/send/burn with BRC-150 provenance verification (`oneSatAuthenticity` order), `ordinal-v2` HandCash Market listing/buy/settle, BNT open mode (`bntft`/`bntnft`) issue/mint/transfer/burn/ingest.
- **BRC-100 Local Bridge & Legacy Migration:** HTTPS `:2121` / HTTP `:3321` loopback bridge, BRC-185 signed discovery descriptors, per-origin capability permissions, BRC-73 atomic auto-pay caps, `internalizeAction` consent gates, `/migrate` legacy HandCash Cloud key/item recovery, `isNetworkDisabled` kill-switch, and file-only BRC-39 backup opt-out.
- **Friends & Identity:** `$handle` resolution, Friends contact list (for 1-click peer payments), BRC-52/169 certificate verification, BRC-26 UHRP resolution, Developer Keys (`NavChild::DevKeys`).

### 3.2 Must-Finish-by-Dec-22 Worklist — completion as of Dec 16

| ID | Workstream | Status Dec 16 | Remaining blocker |
|---|---|---|---|
| **M1** | **Close Security Audit Gap Check & Verify Phases 1–5** | **OPEN** | No clean commit SHA. Remaining workstreams in `docs/rust-security-audit-remediation-plan.md` are not marked verified. `cargo test --workspace` not re-run. Dirty security-touching files are uncommitted. |
| **M2** | **IPT Countersigned Runtime & Hardening (IN SCOPE)** | **PARTIAL (dirty tree)** | Code for remote countersign, beacon renew, silence/hash-release claim, m-of-n tests, and aeon IPT UI is present uncommitted. Still need: committed SHA, IPT `cargo test` re-run, live two-wallet IPT (async `pending-issuer` finalize), and RSI of the IPT collectables surface. |
| **M3** | **Settings -> Labs Cut-List Implementation** | **DONE in dirty tree** | Flags, UI gates, poller skips, TS tests (5/5). Commit + Rust Labs test + Labs-off RSI still required before treating M3 as shipped. |
| **M4** | **Production Endpoints & Signed Updater (`W5.1`)** | **OPEN** | `workers.dev` defaults remain. NUMS key still pinned. No workflow signs the release manifest. `brc-cloud.handcash.io` is recognized as a known origin, not the live default. |
| **M5** | **Cross-Platform Signing, Notarization & SBOM CI** | **OPEN** | macOS still fail-open unsigned. Windows still unsigned. Local SBOM bundling exists; signed-artifact L3/L4 evidence does not. |
| **M6** | **Shared-Wallet Read-Only Parity & Mobile APK Pin** | **OPEN** | Aeon `native_ui` does not project VIEW. Mobile pin is stale (`ui-core-source.json` = `1.3.719` / `3c1f55ec`). No physical two-device acceptance. |
| **M7** | **Full QA, RSI Visual Parity, Physical OS Smoke & External Sign-Off** | **OPEN** | No RC, no physical multi-OS smoke, no T1/L1/L5 sign-off. Identity RSI scorecard is currently 100/100 but was not refreshed after the dirty IPT/Labs UI. |

**Explicitly Deferred Past Dec 22 (Out of Scope for Launch):**
- **BNT ZK Step Proofs (`BRC-252 §4`):** Blocked on SP1 Groth16 toolchain (`sp1up` / `cargo-prove`) and frozen normative vkey pin (`5e71459e`).
- **`$handle` Phase-4 Migration to `iptnft` (`63c2f00e`):** Depends on post-launch certifier rollout after IPT runtime contract freezes on Dec 22.
- **BRC-254 Compact BNT/IPT Market Listing (`fec42551`):** Market stays `ordinal-v2` at launch (`UNSUPPORTED_TOKEN_FORMAT` fail-closed for non-ordinals); compact token market listings ship in the first January release.
- **Equal-Member Secure Group Chat (`docs/secure-group-chat.md`):** Requires unresolved governance decisions (addition/removal voting, history-sharing defaults).

---

## 4. Explicit `Settings -> Labs` Cut List

### 4.1 Feature Flag Architecture (Single Source of Truth)

- **Durable Storage Key:** `handcash.labs.v1` (JSON map of `{ '<key>': true }`; disabled flags are deleted; wallet wipe clears all flags back to off).
- **Rust Definition:** `LabFeature` enum, `lab_flag_in()`, `with_lab_flag()` in [`native-desktop/crates/handcash-app/src/state.rs`](../native-desktop/crates/handcash-app/src/state.rs) (`AppServices::lab_enabled` / `set_lab_enabled`).
- **TS/Mobile Parity Definition:** `LabFeatureId` & `LAB_FEATURES` in [`src/wallet/labs.ts`](../src/wallet/labs.ts).
- **UI Surfaces:** `SettingSubpage::Labs` in [`native-desktop/crates/handcash-app/src/native_ui/panels.rs`](../native-desktop/crates/handcash-app/src/native_ui/panels.rs) (`handcash-aeon`) and `LabsPanel` in [`native-desktop/crates/handcash-app/src/ui/panels.rs`](../native-desktop/crates/handcash-app/src/ui/panels.rs) (`handcash-desktop` fallback).

### 4.2 Evaluation of Chat Against Telegram-Quality Bar

**Verdict: MOVE CHAT & P2P CALLS BEHIND `Settings -> Labs` (`p2pChatCalls`).** Implemented in the Dec 16 dirty tree: Friends stays in core; Messages and call pollers require `LabFeature::P2pChatCalls`.

### 4.3 Complete `Settings -> Labs` Table for Dec 22

| Lab Flag Key (`handcash.labs.v1`) | Rust Enum Variant | Status Dec 16 | What It Gates | Why Behind Labs |
|---|---|---|---|---|
| `p2pChatCalls` | `LabFeature::P2pChatCalls` | **Implemented, uncommitted** | `Messages` button in Friends, `NavChild::Messages`, P2P chat inbox poller, call signaling/UI | Plain 25-row list UI, no native WebRTC audio/video, no group chat — far below Telegram quality. |
| `inAppBrowser` | `LabFeature::InAppBrowser` | **Implemented, uncommitted** | `ToggleInAppBrowser`, `servo_browser.rs` / `embedded_webview.rs` / `browser_tabs.rs` | Newly landed (`3c2d85f1`), Servo 0.9.0 compile-gated, unverified on macOS/Windows. Default apps open in system browser over BRC-100 bridge. |
| `p2pAtomicSwaps` | `LabFeature::P2pAtomicSwaps` | **Implemented, uncommitted** | Direct P2P HTLC swap offer book (`NavChild::SwapOffers`, `BRC-256` taker/maker UI) | Arc USDC HTLC is hard-refused (`HC-S23-02`); P2P HTLC watchtower/refund edge cases need soak time. Standard Exolix swaps stay in core. |
| `developerTools` | `LabFeature::DeveloperTools` | **Implemented, uncommitted** | `SettingSubpage::Statecharts` (`Live statecharts`), `SettingSubpage::ChartApps` | Internal diagnostics / developer inspection surfaces, not consumer Settings items. |
| `solana` | `LabFeature::Solana` | **Existing (Keep)** | SOL & SPL / Token-2022 hold/send/receive & Solana bridge | Experimental direct-RPC chain integration. |
| `arcUsdc` | `LabFeature::ArcUsdc` | **Existing (Keep)** | Wrap USDC (Arc) claim ledger | Live Arc payout unfinished (native Arc USD hold/send/receive stays in core). |
| `localHandCashHosts` | `LabFeature::LocalHandCashHosts` | **Existing (Keep)** | Trusting `localhost` as a HandCash host (debug/dev builds only) | Local developer testing only; release builds reject preprod/localhost regardless. |

*No code is deleted for any Labs-gated feature. Chat/call inbox polling and P2P swap settle skip when their Labs flag is off (`state.rs` tick). IPT `ipt` messagebox polling stays on because IPT is in-scope core.*

---

## 5. Platform & Release Gates

### 5.1 Desktop Packaging, Signing & Notarization

| Platform | Workflow / Script | Current State (Dec 16) | Required Dec 22 Release Gate |
|---|---|---|---|
| **Linux (x64 & arm64)** | `.github/workflows/release-linux.yml`, `scripts/install-local.sh` | Builds pure-Rust zip and runs `cargo test --workspace`. Local packager can emit SBOM/notices. Workflow does not sign an Ed25519 release manifest. | Generate & sign `handcash-release-manifest.json` + `.sig` with real offline Ed25519 key (replace NUMS key in `release_update.rs`); verify local install preserves existing wallet data. |
| **macOS (Apple Silicon & Intel)** | `.github/workflows/release-mac.yml`, `scripts/package-native-mac.mjs` | Packages a pure-Rust `.app` with local SBOM/notices, **but still falls back to `HANDCASH_ALLOW_UNSIGNED=1` when signing secrets are absent.** | **Fail closed** on release tags if signing/notarization secrets are missing; Developer ID + notarization staple; physical smoke on Apple Silicon + Intel. |
| **Windows (x64)** | `.github/workflows/release-windows.yml` | Builds `handcash-aeon.exe` zip; **zero Authenticode signing.** | Wire Authenticode signing; verify SmartScreen-clear launch & BRC-100 bridge on Windows 11. |

### 5.2 Mobile APK Pin & Shared-Wallet Acceptance

- **Pin Discipline:** `HANDCASH-MOBILE` is `0.1.820` on `master` @ `de2ddf2`. `ui-core-source.json` pins Desktop `1.3.719` / `3c1f55ecf4afc0b00cd62594ff7b7a125230088d`. Artifact pin `artifacts/ui-core-pin.json` names `1.3.724` / `9cad8ecf` with `dirty: true`. Neither matches current Desktop HEAD `3c2d85f1`.
- **Physical Two-Device Acceptance:** Not run. Aeon still needs read-only VIEW projection before that acceptance can pass on the launch artifact.

### 5.3 Security & Audit Gates

- **Zero Open Critical / High / Score-6 Medium Findings:** Not re-verified on Dec 16. Remediation plan still lists unverified workstreams after Wave 1.
- **Production Endpoints:** `*.bcryderman.workers.dev` defaults remain in release Rust (`W5.1` / `HC-S27-01`).
- **External Re-Verification & `T1` Sign-Off:** Still OPEN (`543f8547`).
- **Test & Visual Ratchets:** Workspace tests not re-run this pass. Identity RSI scorecard file currently 100/100; Labs/IPT UI was not re-rendered here.

### 5.4 Licensing & SBOM Gates (`docs/licensing-launch-blockers.md`)

- **`L2` (Historical Notices):** **CLOSED**.
- **`L3` & `L4`:** OPEN for signed CI artifacts. Local packagers already copy SBOM/notices into Desktop layouts.
- **`L1` & `L5`:** OPEN for counsel. Pure-Rust Desktop still needs L5; Mobile still bundles `packages/wallet-engine`.

---

## 6. Day-by-Day Execution Plan (Dec 14 – Dec 22, 2026)

| Date | Primary Focus | Dec 16 actual |
|---|---|---|
| **Mon Dec 14** | Freeze Spec & Close Audit Gap Check | Spec written. Gap-check not closed to a clean SHA. |
| **Tue Dec 15** | Audit Verification + IPT Backend Day 1 | Not closed. |
| **Wed Dec 16** | Labs Cut-List (`M3`) + IPT Backend Day 2 | M3 implemented in dirty tree; IPT backend/UI largely present uncommitted; M1/M4/M5/M6/M7 still open. |
| **Thu Dec 17** | IPT UI & Hardening (`M2`) + Production Endpoints & Updater (`M4`) | Still ahead. |
| **Fri Dec 18** | Cross-Platform Signing & SBOM CI (`M5`) + Feature Freeze | Still ahead. Feature freeze requires committing the dirty tree first. |
| **Sat Dec 19** | Read-Only Shared Wallet Parity & Mobile Pin (`M6`) + RC1 Cut | Still ahead. Aeon VIEW + Mobile pin are the long poles. |
| **Sun Dec 20** | Physical Multi-OS & Two-Device QA (`M7`) | Still ahead. |
| **Mon Dec 21** | RC2 Bugfix, Final Sign-Offs & Go/No-Go Review | Still ahead. |
| **Tue Dec 22** | GA Release Tag, Verification & Publish | Still ahead. |

---

## 7. Formal Go / No-Go Criteria (Evaluated Mon Dec 21, 18:00)

### Hard GO Requirements (All Must Pass — Any Failure Is a NO-GO)

1. **Security & Custody:** 0 open Critical, High, or Score-6 Medium findings from `HC-Rust-Audit`; all 8 Beta P0 blockers passing; `cargo test --workspace` 100% green across Linux, macOS, and Windows.
2. **IPT In-Scope Completeness:** End-to-end IPT deploy -> remote countersigned transfer -> peer ingest -> beacon retire -> silence-release claim passes automated conformance + adversarial tests and renders cleanly in `handcash-aeon`.
3. **Labs Isolation:** Default install (`handcash.labs.v1` empty) hides Chat/Calls, In-App Browser, P2P Atomic Swaps, Solana, Wrap USDC (Arc), Local Hosts, and Statecharts/ChartApps with zero background network traffic from disabled Labs modules.
4. **Signed Artifacts & Updater:** Linux zip, notarized macOS dmg/zip, Authenticode-signed Windows package, and Android APK all built from the exact release commit, with real Ed25519-signed `handcash-release-manifest.json.sig` (zero NUMS placeholder, zero `HANDCASH_ALLOW_UNSIGNED=1`, zero `workers.dev` defaults).
5. **Physical Smoke & Data Preservation:** Verified upgrade/install-over preserves existing wallet vaults and durable stores on Linux, macOS, Windows, and Android; two-device shared-wallet read-only + spend-move acceptance passed on a disposable vault.
6. **External Sign-Offs:** Written independent crypto/security sign-off (`T1` / `543f8547`) and legal/counsel clearance (`L1`/`L5`) plus verified artifact SBOMs (`L3`/`L4`).

**Dec 16 verdict against these gates: NO-GO.** M3 is the only workstream that currently meets its implementation bar, and even that is uncommitted.

### Explicit Contingency Levers (If a Non-Core Item Slips by Dec 18)

- **If Windows Authenticode cert provisioning slips past Dec 18:** Ship Linux + notarized macOS + Android on Dec 22 and hold Windows public download banner until signing clears (never ship an unsigned Windows `.exe` as GA).
- **If counsel clears pure-Rust Desktop (`L5`) before Mobile `packages/wallet-engine` (`L1`):** Ship pure-Rust `handcash-aeon` Desktop GA on Dec 22 and keep Mobile on its pinned beta channel until `L1` clears.
- **If any non-core UI surface regresses during Dec 20 QA:** Gate it behind `Settings -> Labs` rather than slipping the Dec 22 ship date or shipping unpolished UX.
