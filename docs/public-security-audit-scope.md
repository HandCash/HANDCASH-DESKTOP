# HandCash Desktop — Public Security Audit Scope & Readiness

**Date:** 2026-12-17
**Target:** HandCash Desktop (self-custodial BRC-100 wallet & pure-Rust Aeon desktop shell)
**Branch / Version:** `master` & `rust` (`1.3.724`; latest audit tag `audit-2026-12-17-final`, built on newest pushed code commit `40cfec52`, which includes `43247a08` and `a0567cbb` — supersedes prior freeze tag `audit-freeze-2026-12-17` at `6c14e47c` and remediation commit `d75737cb`; prior external audit baseline `109c5d1b599dac2186b229771707ac912ee03440`, Phases 0–5 remediated from `df8eabd6` onward)
**`package-lock.json` SHA-256:** `d21ebe783b2a984fb96331570b40f970a39afb3caa5cc9b2d593a8ce37a3a67e`
**Vulnerability Reporting:** `SECURITY.md` (`b.cryderman@handcash.io`)

> **Latest audit snapshot:** Reviewers should audit the latest code at tag `audit-2026-12-17-final` (fast-forwarded onto both `rust` and `master`, built on newest pushed code commit `40cfec52` — including native BRC-100 identity-proof origin normalization `a0567cbb`, `HC-S47-02` onboarding recovery-phrase TTL clipboard clearing + W0.2/W1.2/W2.2 re-verification `43247a08`, and pure-Rust Android `aeon-native` decoupling `40cfec52` — over the untouched historical freeze tag `audit-freeze-2026-12-17` at `6c14e47c`). Verified across core Rust crates (`handcash-primitives` 48/48, `handcash-storage` 34/34, `handcash-engine` 69/69, `handcash-net`, `handcash-machines`), `cargo check -p handcash-app --lib` (0 errors, 0 warnings), and L2/SBOM checks (`audit-license-evidence.mjs` + `generate-sbom-notices.mjs --verify-only` `ok: true`, 4/4 tests), building on the `6c14e47c` full CI baseline (`npm run test:ci` 8/8 shards: 634 passed / 1 skipped files, 5,003 passed / 6 skipped tests, 0 failures; `npm run build`; Rust workspace 1,035/1,035; `cargo clippy -p handcash-app --all-targets --no-deps` 0 errors; BRC-100 104/104; BSV script conformance 10,000/10,000).

---

## 1. Audited Components

HandCash Desktop ships a pure-Rust workspace (`native-desktop/`, default Linux renderer `handcash-aeon`) alongside the shared TypeScript wallet core (`src/wallet/`, `packages/wallet-engine/`).

### 1.1 Rust Workspace (`native-desktop/`)

| Crate / Path | Security-Critical Responsibilities |
| --- | --- |
| `crates/handcash-primitives/src/` | Vault encryption (`vault.rs`: v1/v2 PBKDF2-HMAC-SHA256 210k -> AES-256-GCM; v3 random 32-byte DEK wrapped by password/device factor; `zeroize`), key derivation (`keys.rs` BRC-157/75/42/43/2; `standard_hd.rs` BIP-32/44/84, SLIP-0010 Ed25519, Ephemeral Stealth), sealing (`x25519_seal.rs` `HCX1`/`HDP2`, `delta_seal.rs`, `brc39.rs`, `brc140.rs`). |
| `crates/handcash-bitcoin/src/` | Transaction construction & signing (`tx.rs`, `signer.rs`), Atomic BEEF & BUMP SPV verification (`beef.rs`, `bump.rs`, `header.rs`, `chain_proof_kind.rs`), 1Sat ordinals & BRC-150 provenance (`ord.rs`, `brc150.rs`, `issuer.rs`), asset burn & recovery (`burn_plan.rs`, `recover.rs`). |
| `crates/handcash-storage/src/` | Local SQLite (`rusqlite` bundled) UTXO/basket/transaction store (`store.rs`, `schema.rs`), BRC-38 export/import (`brc38_export.rs`, `brc38_import.rs`), empty-local overwrite guards (`history_guards.rs`). |
| `crates/handcash-engine/src/` | Wallet-layer isolation (`layers.rs`), exclusive spend pipeline (`spend_pipeline.rs`, `send.rs`), inbox sweep (`inbox_sweep.rs`), collectable/market state projectors (`collectables.rs`, `collectable_send_run.rs`, `handle_market.rs`). |
| `native-desktop/src/` (`handcash-shell`) | Loopback BRC-100 HTTP/HTTPS bridge (`brc100_server.rs` `127.0.0.1:3321` / `:2121`, `brc185.rs`, `brc263.rs`, `bridge_protocol.rs`), self-signed localhost P-256 TLS (`tls_cert.rs`, `rustls`), spend idempotency ledger (`spend_ledger.rs`), LAN device-peer server (`0.0.0.0:3340`), OS keyring & durable sealing (`seal.rs`, `durable.rs`, `brc39_archive.rs`), log privacy scrubber (`log_privacy.rs`). |
| `crates/handcash-net/src/` | Block header sync, transaction broadcast, chain probes, and rate limiting (`headers.rs`, `broadcast.rs`, `chain_probe.rs`, `fetcher.rs`, `rate_limit.rs`). |
| `crates/handcash-app/src/` | Native BRC-100 handler (`brc100_native.rs`), multi-coin wallets (`multicoin.rs`, `coin_wallet.rs`, `coin_tx.rs`, `arc_usd.rs`, `solana.rs`, `solana_bridge.rs`), cross-chain atomic swaps (`swap_service.rs`, `swap_settle.rs`), BNT/IPT (`bnt_native.rs`), device peer & P2P chat/calls (`device_peer.rs`, `p2p_chat_calls.rs`, `scan_login.rs`), market & direct offers (`market_native.rs`, `direct_offer_native.rs`, `handle_market_native.rs`), holding/handover (`native_services.rs`). |
| `crates/handcash-machines/src/` | Pure-Rust statechart transitions governing permission decisions, spends, swaps, burns, unlock, wipe, and account moves. |

### 1.2 TypeScript Shared Wallet Core (`src/wallet/` & `packages/wallet-engine/`)

| Area | Key Paths |
| --- | --- |
| Vault & durable custody | `src/wallet/vault.ts`, `src/wallet/vaultMaster.ts`, `src/wallet/durableStorage.ts`, `src/wallet/custodyJournal*.ts` |
| BRC-100 bridge & origin permissions | `src/wallet/brc100Handler.ts`, `src/wallet/bridgeOrigin.ts`, `src/wallet/permissions*`, `src/contracts/brc100Conformance.test.ts` |
| SPV, spend guards & holding | `src/wallet/layers.ts`, `src/wallet/spendGuard.ts`, `src/wallet/inputCertainty.ts`, `src/wallet/spvPackage.ts`, `src/wallet/incomingFinality.ts`, `src/wallet/accountHolding.ts`, `src/wallet/accountMove.ts`, `src/wallet/accountHandover.ts` |
| Assets, provenance & swaps | `src/wallet/oneSatProvenance.ts`, `src/wallet/oneSatAuthenticity.ts`, `src/wallet/bnt/*`, `src/wallet/market*`, `src/wallet/swap/*` |
| Non-BSV HD & internal crypto | `src/wallet/primitives/standardHd.ts`, `src/wallet/primitives/coinCrypto.ts`, `src/wallet/coins/*`, `src/wallet/arcUsdc/*`, `src/wallet/solana/*`, `src/wallet/devicePeerAuth.ts`, `src/wallet/calls/mediaKeys.ts` |
| Vendored BSV wallet engine | `packages/wallet-engine/src/` (BRC-100 durable toolbox engine) |

---

## 2. Threat Model & Trust Boundaries

### Protected Assets
1. **Vault root secrets & DEK** (`handcash.brc100.vault.v1`, BIP-39 mnemonic, BRC-157/75 entropy, OS keyring wraps).
2. **Derived signing keys** (BSV BRC-42/43/29, BIP-44/84 BTC/LTC/BCH/DOGE/Arc USDC, SLIP-0010 Solana, Ephemeral Stealth).
3. **Custody state & remittance metadata** (managed-change UTXO scripts, `customInstructions`, `custody.journal`, BRC-39 archives).
4. **Spend authority & user consent** (accurate transaction amounts/recipients/permissions, single-spend serialization).
5. **User privacy in diagnostics** (zero unredacted secrets or unintended identity leakage in `log_privacy.rs` / `logPrivacy.ts`).

### Adversaries & Attack Surfaces
- **Malicious web apps / local callers on the BRC-100 bridge (`127.0.0.1:3321` / `:2121`):** Origin/Host header spoofing, DNS rebinding, CORS bypass, unauthorized signing or spend escalation, concurrent double-spend or replay against `spend_ledger.rs`, oversized request DoS (`MAX_BRC100_BODY_BYTES = 50 MiB`).
- **Hostile network peers, relays, and indexers:** Forged Atomic BEEF / BUMP merkle proofs, non-final unmined transactions (BRC-67), forged BRC-150 1Sat provenance or BNT proofs, indexer lies attempting to resurrect spent UTXOs or prune live unconfirmed cheques (invariant: *indexer is Finder, never Judge*), malicious BRC-33 messagebox / WebRTC (`HCX1`/`HDP2`/BRC-78) or LAN peer (`0.0.0.0:3340`) envelopes, malicious HTLC swap counterparties.
- **Local disk & backup replica attackers:** Offline password guessing or ciphertext tampering against `handcash.brc100.vault.v1`, BRC-39 backups, or replicated journals; malicious/empty remote history attempting to overwrite local custody (`history_guards.rs` / `historyEmptyGuard.ts`).

### Explicit Non-Goals & Architectural Invariants
- **BRC-249 Account Holding (`holder.json`) is cooperative, not a security boundary:** Every install sharing a vault holds all keys; holding prevents accidental cross-device double-spends by well-behaved installs and is never treated as access control.
- **Compromised OS root / live memory inspection:** Out of scope beyond best-effort `zeroize` and OS keyring isolation.

---

## 3. Known Exclusions & Pre-Launch Removals

Auditors should note the following intentional exclusions and scheduled removals:

1. **Legacy BRC-42 non-BSV sweep fallbacks (scheduled for removal at official launch):** Retained strictly read-only to sweep pre-migration beta funds onto standard BIP-44/84 & SLIP-0010 keys (see `docs/nchain-patent-pledge-audit.md` §7):
   - Rust: `derive_legacy_brc42_coin_private_key`, `derive_legacy_brc42_coin_address` (`multicoin.rs`); `inspect_legacy_brc42_coin_balance_async`, `sweep_legacy_brc42_coin_async` (`coin_wallet.rs`); `derive_legacy_brc42_solana_seed`, `legacy_brc42_solana_keypair_from_root` (`solana.rs`).
   - TypeScript: `legacyCoinKey` (`src/wallet/coins/coinWallet.ts`), `legacyBrc42ArcUsdCoinKey` (`src/wallet/arcUsdc/arcUsdWallet.ts`), `legacyBrc42SolanaKeypairFromRoot` (`src/wallet/solana/keys.ts`).
   - Read-only legacy BRC-2 / BRC-78 decrypt fallbacks in `device_peer.rs` / `devicePeerAuth.ts`, `native_services.rs`, `p2p_chat_calls.rs`, `recordingCrypto.ts`, and `noteCrypto.ts`.
2. **Legacy HandCash handle PKI probe:** Single read-only BSV-only lookup `GET https://cloud.handcash.io/api/bsvalias/id/{handle}@handcash.io` (`src/wallet/import/handcashHandle.ts`, `native-desktop/crates/handcash-app/src/legacy_import.rs`); slated for replacement with a non-Paymail BRC-169 endpoint (`docs/nchain-patent-pledge-audit.md` M4).
3. **Withdrawn / unsupported protocols:** BRC-156 soft-latch is withdrawn and removed; BSV-20/BSV-21 inscriptions are never imported or displayed.
4. **Beta infrastructure & unsigned release-CI posture (explicitly noted for auditors):**
   - **Release updater key (`W5.1`):** `native-desktop/src/release_update.rs` enforces Ed25519 manifest signatures + artifact SHA-256 verification fail-closed, but `DEFAULT_RELEASE_SIGNING_PUBLIC_KEY_HEX` remains a fail-closed NUMS placeholder until offline release-signing keys and CI manifest signing are provisioned; macOS/Windows CI workflows still build unsigned beta artifacts (`HANDCASH_ALLOW_UNSIGNED=1`).
   - **Beta BRC-CLOUD origin:** Production Rust crates consolidate onto `handcash_primitives::PUBLIC_BRC_CLOUD_ORIGIN` (currently `https://brc-cloud.bcryderman.workers.dev` while custom-domain DNS/Worker routes for `brc-cloud.handcash.io` are staged).
5. **Out-of-scope components:** Backend/cloud services (`HANDCASH-CLOUD`, `BRC-CLOUD`, `handcash-market/`), Mobile native shell (`HANDCASH-MOBILE`), upstream UI rendering libraries (`aeon-native`, `vendor/aeon-ui-engine` except security-prompt fidelity), and test/screenshot harnesses (`ux_simulator.rs`, `e2e_store_screenshots.rs`, `mock/`).
6. **Separate legal/licensing gates:** Legal counsel determinations under `docs/licensing-launch-blockers.md` (L1, L5) and `docs/nchain-patent-pledge-audit.md` (clean-room Rust patent posture) are outside the technical security audit.

---

## 4. Reproducing Build, Tests, and Notice Verification

Verified local toolchain: Node `v26.13.0` (CI uses Node `22`), npm `11.20.0`, `rustc 1.99.1` (workspace MSRV `1.85`), `cargo 1.99.1`.

### 4.1 Pin Checkout & Verify Lockfile
```bash
git checkout audit-2026-12-17-final   # or master / rust (latest audited snapshot; historical freeze remains at audit-freeze-2026-12-17)
git status --short   # expect clean working tree for audit freeze
sha256sum package-lock.json
# Expected: d21ebe783b2a984fb96331570b40f970a39afb3caa5cc9b2d593a8ce37a3a67e
```

### 4.2 Rust Workspace Build & Tests (Linux)
```bash
bash scripts/ci-linux-native-deps.sh
cd native-desktop
cargo test --workspace
cargo clippy --workspace --all-targets --no-deps
cargo build -p handcash-app --no-default-features --features aeon --bin handcash-aeon
cargo build -p handcash-webview --bin handcash-webview
```

### 4.3 TypeScript Build & Tests
```bash
npm ci
npm run build:renderer
npm run test:ci
npm run test:brc100
npm run test:script-conformance
```

### 4.4 Licensing-Notice Hygiene & SBOM Verification (Gate L2)
```bash
node --test scripts/audit-license-evidence.test.mjs scripts/generate-sbom-notices.test.mjs
node scripts/audit-license-evidence.mjs . > /dev/null
node scripts/generate-sbom-notices.mjs --verify-only
```

---

## 5. Public-Audit Readiness Checklist

| Gate / Item | Status | Evidence / Next Action |
| --- | --- | --- |
| L2 wallet-engine notice tree (`LICENSE.txt` + two Open BSV v4 files) | **Closed** | Restored byte-identical in `df57bc65`; verified on `109c5d1b` by `audit-license-evidence.mjs` (`evidenceIssues: []`), `audit-license-evidence.test.mjs`, and `generate-sbom-notices.mjs --verify-only` (`ok: true`, `missing: []`). |
| Local CycloneDX 1.5 SBOM & notice bundler | **Closed (local)** | `scripts/generate-sbom-notices.mjs` (3/3 tests pass) wired into Desktop packaging; signed CI artifact hashes remain an external release-tag check (L3/L4). |
| Security disclosure policy | **Closed** | `SECURITY.md` (`b.cryderman@handcash.io`). |
| Public-audit scope, threat model & exclusions | **Closed** | This document (`docs/public-security-audit-scope.md`). |
| `HC-Rust-Audit` remediation & prod `.unwrap()` cleanup | **Closed (in code & unit tests)** | Phases 0–5 landed from `df8eabd6`; W0.2/W1.2/W2.2 verified, 45 custody/settlement prod `.unwrap()` hotspots eliminated, and Rust `workers.dev` defaults consolidated onto `handcash_primitives::PUBLIC_BRC_CLOUD_ORIGIN`. |
| Tag latest audited snapshot on `rust` & `master` | **Closed** | Tagged `audit-2026-12-17-final` on the newest pushed commit fast-forwarded onto both `rust` and `master` (built on `40cfec52` including `43247a08` and `a0567cbb`, preserving untouched historical `audit-freeze-2026-12-17` at `6c14e47c`). Verified core Rust crates (`handcash-primitives`, `handcash-net`, `handcash-storage`, `handcash-engine`, `handcash-machines`), `cargo check -p handcash-app --lib` (0 errors), and L2/SBOM checks (`ok: true`) on top of the green `6c14e47c` full `npm run test:ci` (8/8 shards, 5,003 passed, 0 failures), `npm run build`, Rust workspace (1,035/1,035), and `handcash-app` clippy (0 errors) baseline. |
| Provision offline updater signing key & signed CI installers (`W5.1`/M5) | **Open (pre-GA)** | Updater fails closed on placeholder NUMS key until release key & CI signing workflows are provisioned. |
| Remove legacy BRC-42 non-BSV sweep fallbacks | **Open (pre-launch)** | Remove read-only beta sweep helpers listed in §3.1 before GA launch. |
| Independent crypto & security audit sign-off (T1) | **Open** | Primary target of external public security audit. |
| Legal/patent clearance (L1, L5, clean-room Rust) | **Open** | Separate counsel review (`docs/licensing-launch-blockers.md`, `docs/nchain-patent-pledge-audit.md`). |
