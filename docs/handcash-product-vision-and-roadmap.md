# HandCash — Unified Product Vision & Roadmap Plan

**Status:** Living product plan (December 2026, Desktop baseline `v1.3.724`)  
**Brochure export:** [`docs/brochure/handcash-product-vision.pdf`](brochure/handcash-product-vision.pdf) ([HTML](brochure/handcash-product-vision.html) · [JSON spec](brochure/handcash-product-vision.json) · [PNG preview](brochure/handcash-product-vision.png))

---

## 1. Product Vision

HandCash is a **self-custodial, open-standards Bitcoin wallet** for desktop and mobile. Its goal is to combine the speed and clarity of a consumer payments and collectables app with strict local key ownership, verifiable on-chain provenance, and zero-lock-in app connectivity.

### Core Principles

1. **Keys never leave the user's device.** Private keys live in an on-device AES-GCM + PBKDF2 encrypted vault with recovery phrase and key-slice backups. Cloud services (`BRC-CLOUD`) provide optional encrypted history backup, handle resolution, and store-and-forward messageboxes — never custody.
2. **Open protocols over proprietary SDKs.** Every app connects over the open **BRC-100 / BSVA** local loopback bridge (`HTTPS :2121` / `HTTP :3321`) with explicit per-origin capability grants, human-readable signing sheets, and optional BRC-73 auto-pay caps. Any conforming `@bsv/sdk` `WalletClient` app works without API keys or server secrets.
3. **Strict separation of wallet layers.** Custody, local Toolbox state, chain ingest, BRC-39 history replication, and display balance views are isolated boundaries (`src/wallet/layers.ts`). Refresh only ingests chain state; history replication only moves through BRC-39 backup/recompose; display caches never authorize spends.
4. **Cooperative multi-device accounts, zero ceremony.** Devices share a vault by holding different accounts (`BRC-208` / `BRC-249` draft). Holding is a cooperative signal to prevent accidental double spends — not an access-control lock. Selecting an account held elsewhere opens a read-only view; initiating a spend automatically moves it device-to-device over a BRC-246 v2 vault link with BRC-38 delta handover.
5. **Statechart-first Aeon UI, one core everywhere.** Every screen is a deterministic projection of an explicit statechart onto `data-aeon-*` attributes and pure CSS. Desktop and Mobile share `@handcash/wallet-ui` today and converge onto the pure-Rust **Aeon-native (`handcash-aeon`)** architecture with Apache-2.0 newly authored Rust crates.

---

## 2. Unified Architecture

### Three-Part Application Topology

- **Shared Core (`@handcash/wallet-ui` / `native-desktop/crates/`)**: Wallet statecharts, custody boundaries, BRC-100 handler, asset engines (BSV, multi-chain coins, 1Sat, BNT/IPT), and Aeon UI surfaces.
- **Desktop Shell (`handcash-aeon` on Linux; native Rust/Swift shells on Windows/macOS)**: Local BRC-100 HTTP/HTTPS bridge (`:3321` / `:2121`), device-peer transport (`:3340`), OS keychain/durable storage, and native release updater.
- **Mobile Shell (`HANDCASH-MOBILE`)**: Thin Capacitor shell mounting the exact pinned `@handcash/wallet-ui` core (`ui-core-pin.json`), with native biometrics and mobile plugins.

### Five Mandatory Wallet Layers

| Layer | Responsibility | Boundary Rule |
|---|---|---|
| **Custody** | Vault keys, BRC-42/29 derivation, local signing | Secrets never enter UI projections, logs, or external providers. |
| **Local State** | IndexedDB / SQLite Toolbox (managed change, baskets, remittance) | Authoritative for spendable outputs and reservations. |
| **Chain Ingest** | Network discovery and proof-backed reconciliation (`refreshFromChain`) | Dashboard Refresh only; never restores P2P or managed-change history. |
| **History Replica** | BRC-38/39 encrypted backup, restore, and handover | Leaves the device only via explicit backup/handover; displaced holders never overwrite. |
| **Balance View** | Generation-fenced display projections and paged views | Display-only; never funds or authorizes a spend. |

---

## 3. Product Pillars — Current State vs. Target

### Pillar A — Vault, Accounts & Cooperative Multi-Device Holding
- **Shipped:** AES-GCM + PBKDF2 local vault, multi-account sub-wallets, phrase and key-slice recovery, BRC-39 encrypted backup with empty-local overwrite guard (`historyEmptyGuard.ts`), automatic BRC-249 account holding and device-to-device moves over BRC-246 v2 vault links (`vaultLink.ts`, `accountMove.ts`, `accountHandover.ts`), 15 s suspension freshness checks (`holdingFreshness.ts`), and BRC-38 delta handover with tombstoned BRC-29 notices.
- **In progress:** Full parity of Rust `handcash-aeon` holding/move flows (`4a67e11d`) and read-only viewing alignment across Desktop and Mobile releases.

### Pillar B — Payments, Native Multi-Chain Coins, Swaps & P2P Messaging
- **Shipped:** Direct BSV peer-to-peer payments (P2PKH, `$handle`, `peerpay:`, compressed pubkey) using BRC-29 and Atomic BEEF; 12-currency live FX display; native UTXO holding and sends for **Litecoin (LTC), Bitcoin Cash (BCH), Bitcoin (BTC), and Dogecoin (DOGE)** (`BRC-213` draft) with local SPV burial verification; native **Arc USD** (Circle USDC on Circle Arc EVM, no Labs required; Ethereum mainnet is not supported); experimental **Solana (SOL) & SPL / Token-2022 tokens** (including Solana USDC/USDT) and **Wrap USDC (Arc)** under **Settings → Labs**; standard pre-2016 BIP-44/84 & SLIP-0010 HD derivation with Ephemeral Stealth identity payments (plus read-only legacy BRC-42 recovery); built-in cross-chain **Swaps** combining direct P2P atomic HTLC swaps (`BRC-256`, offer book, 0.33% success-only fee, claim watchtower) with Exolix fixed-rate routing; unified multi-currency BRC-100 payment budgets (`listAssetProfiles`, `sendCoins`, `sendArcUsd`); and pairwise BRC-33 messagebox and BRC-246 v2 direct channels with BRC-78 sealed envelopes. See [`docs/multi-coin-and-swaps.md`](multi-coin-and-swaps.md).
- **Design-gated / Planned:** Equal-member secure group chat (`docs/secure-group-chat.md` — equal members confirmed, no mandatory host; explicit user decisions still required on addition/removal voting and history-sharing policy before implementation).

### Pillar C — Collectables, BNT, IPT & Decentralized Market
- **Shipped:**
  - **1Sat Ordinals (`1sat`, BRC-147/150/165):** Full receive, hold, send, burn, and `ordinal-v2` market support. Strict BRC-150 ancestry verification (`oneSatProvenance.ts` / `oneSatAuthenticity.ts`) distinguishes cryptographically proven items from unproven indexer claims. BRC-156 soft-latch is retired.
  - **BNT Open Mode (`bntft` / `bntnft`, BRC-255):** Compact Bitcoin Native Tokens and supply-1 items (64-byte locks, 452-byte 1-in/2-out transfers, fixed/open/capped supply, zero-trust walk-to-deploy validation). All new HandCash tokens and items mint as BNT; BRC-162/BSV-21 is unsupported.
  - **HandCash Market (`handcash-market` / BRC-MARKET):** Live storefront and wallet list/buy/settle flows.
- **In progress / Gated:**
  - **IPT Countersigned Mode (`iptft` / `iptnft`, BRC-253 §15):** Issuer-accepted tokens and items (125-byte locks, ~0.8 KB single-EF proofs, liveness beacon + custodian release when an issuer retires). Local proposal validation, beacon/transport modules, and Desktop countersigned flows are actively being finalized and audited.
  - **BNT ZK Step Proofs (`BRC-252 §4`):** Blocked on SP1 Groth16 toolchain (`sp1up` / `cargo-prove`) and frozen normative program/vkey pin.
  - **`$handle` Migration to `iptnft` (Phase 4):** Migrating handles from BRC-52 certificates to supply-1 countersigned `iptnft` assets once the IPT runtime contract and certifier issuance/claimant flow are locked.

### Pillar D — Open App Ecosystem & Legacy Cloud Migration
- **Shipped:** Local BRC-100 bridge (HTTPS `:2121`, HTTP `:3321`, answering discovery probes even while locked), per-origin capability permissions, BRC-73 auto-pay caps, BRC-138 origin-bound identity proofs, BRC-42 protocol signing/encryption/HMAC, and `/migrate` legacy HandCash Cloud key recovery + 1-sat item import with permission gating and restart-durable checkpoints.
- **In progress:** Completing interactive BRC-100 permission sheets inside pure-Rust `handcash-aeon` and final restart-durability benchmark verification for high-UTXO migrations.

### Pillar E — Pure-Rust & Aeon UI Platform Convergence
- **Shipped:** Platform-neutral Rust services (`handcash_shell`), pure-Rust `handcash-machines` crate (62-chart manifest), CSS-capable `aeon-native` integration (`handcash-aeon`), Apache-2.0 licensing on newly authored Rust code (aligned with BSVA's November 2026 Apache-2.0 relicense of `ts-stack`), and `handcash-demo --capture` headless screenshot harness.
- **In progress / Gated:** Full screen-by-screen visual parity in `handcash-aeon`, native broadcast wiring for send/collectables/burn, Mobile APK/iOS alignment, and **independent crypto/security review sign-off** (mandatory gate before enabling mainnet native Rust signing).

---

## 4. Unified Roadmap Plan

### Phase 1 — Now (Stabilize Core, Complete Rust UI Parity & IPT Runtime)
- **Desktop & Mobile Core:** Ship pending stability, activity account-isolation, and high-UTXO migration durability fixes across Desktop and pinned Mobile releases.
- **IPT Countersigned Runtime:** Complete end-to-end IPT deploy, mint, countersigned transfer, beacon liveness, custodian release, and market conformance tests (`docs/bnt-ipt-delivery-plan.md`).
- **Rust `handcash-aeon` Parity:** Finish remaining Settings, Collectables (`BntShelf`, deferred media), and interactive BRC-100 permission sheet slices with automated headless capture verification.

### Phase 2 — Next (Native Rust Cutover & `$handle` as `iptnft`)
- **Independent Crypto & Security Review:** Complete golden-vector verification and external crypto/security sign-off to unlock native Rust mainnet signing (`handcash-engine` ARC broadcast + `CommitSignedTx`).
- **Linux-First Pure-Rust Shipping:** Cut over Linux Desktop packaging to `handcash-aeon` while preserving existing user-data directories, durable stores, and BRC-39 archives without silent profile moves.
- **`$handle` Phase 4 Migration:** Transition `$handle` issuance from BRC-52 certificates to supply-1 `iptnft` via the BRC-169 certifier once IPT runtime contracts are frozen.
- **Cross-Platform Native Alignment:** Extend shared Rust wallet core crates to macOS/Windows native shells and Android/iOS host adapters.

### Phase 3 — Later (Zero-Knowledge BNT Scaling & Equal-Member Group Chat)
- **BNT ZK Step Proofs (`BRC-252 §4`):** Freeze SP1 step program and Groth16 verifier key so long-lived, high-velocity BNT assets verify in constant size.
- **Secure Equal-Member Group Chat:** Finalize open governance decisions (addition consent, removal voting, history-sharing defaults), then implement epoch-based authenticated membership and per-epoch key rotation isolated from wallet signing.
- **Optional Multi-Chain Liquidity & Wrapping:** Keep native chain holding as the default; support explicit, user-chosen issuer-backed BNT representations with clear reserve-trust disclosures.

---

## 5. Explicit External Gates & Open Decisions

| Item | Type | Required Action Before Enabling |
|---|---|---|
| Native Rust mainnet signing | Security Gate | Independent crypto/security review sign-off against golden vectors. |
| BNT `bnt-step-1` Groth16 proofs | Toolchain & Spec Gate | Install SP1 Groth16 prover toolchain and freeze BRC-252 §4 normative vkey pin. |
| `$handle` → `iptnft` migration | Runtime Gate | Freeze canonical IPT proposal commitment, countersign API, and beacon builder. |
| Equal-member group chat | Product Decision | User decision on member additions, removals, and history-sharing defaults. |
| Mac & Mobile native verification | Platform Gate | Physical-device Android/iOS and Intel/Apple Silicon macOS release verification. |

---

## 6. Regenerating the Product Brochure

The print-ready brochure is generated directly from [`docs/brochure/handcash-product-vision.json`](brochure/handcash-product-vision.json) using `aeon-brochure` in `/home/spider/Work/aeon-ui`:

```bash
cargo run --manifest-path /home/spider/Work/aeon-ui/Cargo.toml -p aeon-brochure -- \
  --input docs/brochure/handcash-product-vision.json \
  --theme handcash \
  --html docs/brochure/handcash-product-vision.html \
  --pdf docs/brochure/handcash-product-vision.pdf \
  --png docs/brochure/handcash-product-vision.png
```
