# Multi-Coin Support, Swaps & Wrapping

HandCash Desktop is a self-custodial, multi-coin wallet built on the [BRC-100](https://brc.dev/100) wallet interface. Alongside **BSV**, it natively holds, verifies, receives, sends, and swaps **Litecoin (LTC)**, **Bitcoin Cash (BCH)**, **Bitcoin (BTC)**, **Dogecoin (DOGE)**, and **Arc USD** (native Circle USDC on Circle Arc EVM), plus experimental **Solana (SOL) & SPL / Token-2022 tokens** and **Arc USDC wrapping** under **Settings → Labs**.

> For draft BSVA specifications, see [`docs/bsva/brcs/coins/README.md`](./bsva/brcs/coins/README.md). For bridge permissions and asset profiles, see [`docs/asset-actions-and-permissions.md`](./asset-actions-and-permissions.md).

---

## 1. Supported Currencies & Feature Matrix

| Asset | Profile ID | Status | Decimals | Address / Network | Confirmations / Proof | Labs Required |
|---|---|---|---:|---|---|---|
| **Bitcoin SV (BSV)** | `bsv` | Native | 8 | BRC-29 / P2PKH | Atomic BEEF / BRC-100 Toolbox | No |
| **Litecoin (LTC)** | `coin:ltc` | Native (BRC-213) | 8 | P2WPKH `ltc1q` (BIP-143) | 6 blocks on local scrypt header chain | No |
| **Bitcoin Cash (BCH)** | `coin:bch` | Native (BRC-213) | 8 | CashAddr P2PKH (BIP-143 + `FORKID`) | 6 blocks on local SHA-256d / ASERT header chain | No |
| **Bitcoin (BTC)** | `coin:btc` | Native (BRC-213) | 8 | P2WPKH `bc1q` (pays `bc1q`, `bc1p`, `3…`; never `1…`) | 3 blocks on local SHA-256d header chain (RBF opt-in) | No |
| **Dogecoin (DOGE)** | `coin:doge` | Native (BRC-213) | 8 | P2PKH `D…` (legacy `SIGHASH_ALL`) | 20 blocks on local AuxPoW / DigiShield header chain | No |
| **Arc USD (USDC)** | `arc-usd` | Native (Circle Arc EVM) | 6 | EIP-55 `0x…` (`chainId 5042` / `5042002`, ERC-20 `0x3600…0000`) | 1 confirmation via Arc JSON-RPC receipt | No |
| **Wrap USDC (Arc)** | `arc-usd` (`lab:arcUsdc`) | Experimental | 6 | Arc USDC → BNT-backed claim units (`bk: { chain: "arc" }`) | Arc Transfer receipt (local claim ledger; live Arc payout unfinished) | Yes (`arcUsdc`) |
| **Solana & SPL / Token-2022** | *(direct RPC / webview bridge)* | Experimental | 9 (SOL) / token-specific | Base58 Ed25519 + PDA/ATA | Direct Solana JSON-RPC 2.0 (`mainnet-beta` or custom node) | Yes (`solana`) |

### Important boundaries

- **No Ethereum mainnet:** Ethereum mainnet (`ETH` and Ethereum ERC-20 `USDC`) is **not supported** and is refused at every Arc plan/execute gate (`assertArcUsdcOnly`).
- **Arc USD is not the BSVA ARC broadcaster:** `arc-usd` is Circle's native USDC on Circle Arc EVM (`https://docs.arc.io`), distinct from BSVA's ARC transaction broadcaster in `packages/wallet-engine/`.
- **Bitcoin `1…` addresses are refused on BTC sends:** Because legacy `1…` addresses are visually identical to BSV P2PKH addresses, BTC sends only pay `bc1q`, `bc1p`, or `3…` outputs to prevent cross-chain mis-sends.
- **Solana is privacy-first and direct:** Solana traffic talks directly to `https://api.mainnet-beta.solana.com` or a user-configured HTTPS / localhost RPC node — never proxied through HandCash servers. Offline token metadata resolves well-known SPL assets (including Solana **USDC** and **USDT** at $1 peg, plus JUP, BONK, WIF, PYTH, RAY, mSOL, JitoSOL) without leaking holdings to third-party indexers.

---

## 2. Key Derivation & Privacy Boundary

All non-BSV coins derive keys using standard pre-2016 HD derivation from an isolated per-account root (`HMAC-SHA512("handcash-standard-hd-account-seed-v1", accountRoot)`), with **zero BRC-42 / zero BRC-2 `V2C * P2S`** (`src/wallet/primitives/standardHd.ts`, wire-identical to Rust `native-desktop/crates/handcash-primitives/src/standard_hd.rs`):

| Coin | Standard | Derivation Path |
|---|---|---|
| **BTC** | BIP-84 | `m/84'/0'/account'/change/index` |
| **LTC** | BIP-84 | `m/84'/2'/account'/change/index` |
| **BCH** | BIP-44 | `m/44'/145'/account'/change/index` |
| **DOGE** | BIP-44 | `m/44'/3'/account'/change/index` |
| **Arc USD (EVM)** | BIP-44 | `m/44'/60'/account'/0/index` |
| **Solana (SOL / SPL)** | SLIP-0010 (Ed25519) | `m/44'/501'/account'/index'` |

- **Identity payments on UTXO chains (BRC-213 §7):** When sending to a peer's `identityKey` whose signed profile advertises the target chain, the wallet derives a one-time recipient script using 2013/2014 **Ephemeral Stealth Addresses** (`handcash-ephemeral-stealth-v1:`) and delivers the payment notice via the peer's coin payment box (`src/wallet/coins/coinPaymentBox.ts`).
- **Legacy recovery:** Read-only legacy BRC-42 recovery helpers remain strictly for sweeping pre-migration beta funds. See [`docs/nchain-patent-pledge-audit.md`](./nchain-patent-pledge-audit.md).

---

## 3. SPV Burial Verification & Checkpoints

Native UTXO chains (`ltc`, `bch`, `btc`, `doge`) do not trust third-party balance APIs for spendability. Each chain maintains a local header chain and verifies Merkle inclusion + burial depth (`ltc: 6`, `bch: 6`, `btc: 3`, `doge: 20`) before marking a deposit `spendable`.

Header checkpoints can be checked or updated from two independent servers:

```bash
npm run ltc:checkpoint
npm run coin:checkpoint -- <bch|btc|doge>
```

---

## 4. Built-in Cross-Chain Swaps

Swaps run directly between coins the wallet holds — **BSV, LTC, BCH, BTC, DOGE, and Arc USD** — with no manual address entry and explicit chart-gated confirmation (`swapMachine` / `swapSettleMachine`; only `CONFIRM` moves coins).

### Route ranking (`src/wallet/swap/routing.ts`, Rust `swap_service.rs`)

1. **Best direct wallet-to-wallet atomic offers** that pay the taker at least as much net (after claim cost and fee) as the custodial backstop, ordered best-first then oldest-first. Taking still ranks these offers when Labs maker UX is off.
2. **Custodial fixed-rate backstop** from BRC-CLOUD `/v1/swaps` covering Exolix and ChangeNOW (for `bsv`, `ltc`, `bch`, `btc`, and `doge`; **Arc USD is direct wallet-to-wallet only**). The provider is custodial between deposit and payout (disclosed in the UI); payout and refund go strictly to this wallet's own addresses and quotes are verified before depositing. Provider API keys stay on BRC-CLOUD.
3. **Lower-paying direct offers** below the custodial quote.

### Direct P2P atomic HTLC settlement (BRC-256)

- **Signed offers & offer book:** Makers sign offers under the wallet-only `swap order` protocol (`offer.ts`, `offerBook.ts`), priced to intercept halfway between the market rate and Exolix's quote (`interceptPrice`).
- **Atomic HTLC legs:** UTXO legs use Bitcoin-family HTLC scripts (`htlc.ts`, Rust `coin_tx.rs`); Arc USD uses a canonical ERC-20 HTLC encoding. BSV refund transactions are pre-signed before locking, and a claim watchtower (`claimTower.ts`, Rust `swap_settle.rs`) monitors locked swaps.
- **Success-only 0.33% fee (`fee.ts`):** Direct swaps include a `33 bps` (0.33%) hash-locked fee output on one leg (the BSV leg when present, otherwise the maker's leg; waived below `10×` the chain's claim-cost floor). Because it shares the swap hash lock, HandCash collects nothing if a swap aborts or refunds.

---

## 5. BRC-100 Multi-Currency Bridge Methods & Unified Payment Budget

Connected apps over the local bridge (`http://127.0.0.1:3321` / `https://127.0.0.1:2121`) should feature-detect currency support via `POST /listAssetProfiles` (BRC-214), which reveals supported profiles without prompting or exposing wallet balances.

| Method | Scope | Purpose |
|---|---|---|
| `listAssetProfiles` | Discovery (no prompt) | Returns supported profiles (`bsv`, `coin:ltc`, `coin:bch`, `coin:btc`, `coin:doge`, `arc-usd`, `1sat`, `bntft`, `bntnft`, `iptft`, `iptnft`) |
| `getCoinAddress`, `listCoins`, `sendCoins` | Read / `payment` | Receive address, UTXO/payment list, and send for `chain: "ltc" | "bch" | "btc" | "doge"` (BRC-213 §9; accepts `address` or `identityKey`) |
| `getLtcDepositAddress`, `listLtcDeposits`, `withdrawLtc` | Read / `payment` | Legacy Litecoin aliases routed through the exact same `sendCoins` gate |
| `getArcUsdAddress`, `listArcUsd`, `sendArcUsd` | Read / `payment` | Receive address, balance, and ERC-20 transfer for native Arc USD |
| `planArcUsdcFractionalize`, `planArcUsdcRedeem`, `listArcUsdcWrapClaims`, `getArcUsdcWrapSpendable` | Read / plan (`lab:arcUsdc`) | Quote/plan and inspect Arc USDC wrap claims (only attached when **Settings → Labs → Wrap USDC (Arc)** is on) |
| `executeArcUsdcFractionalize`, `executeArcUsdcRedeem` | `per-action` (`lab:arcUsdc`) | Execute Arc wrap or redeem; always interactively prompted |

### Unified per-app payment budget

- All six payment profiles (`bsv`, `coin:ltc`, `coin:bch`, `coin:btc`, `coin:doge`, `arc-usd`) share **one per-origin fiat-valued spending budget** (Auto-pay / BRC-73 `spendingAuthorization`).
- Each coin send is converted to its BSV-satoshi equivalent at the cached USD FX rate (`coinBudgetSats`, `usdcBudgetSats` in `src/wallet/coins/budget.ts`). If either FX rate is unavailable, the budget check returns `null` and fails closed to an interactive approval prompt.
- Collectables/tokens (`1sat`, `bntft`, `bntnft`, `iptft`, `iptnft`) and Arc wrap/redeem execution (`executeArcUsdcFractionalize`, `executeArcUsdcRedeem`) are **never** covered by Auto-pay and always require per-action confirmation.

---

## 6. TypeScript & Pure-Rust Parity Map

| Subsystem | TypeScript (`src/wallet/`) | Pure Rust (`native-desktop/crates/`) |
|---|---|---|
| Standard HD & Ephemeral Stealth | `primitives/standardHd.ts`, `primitives/coinCrypto.ts` | `handcash-primitives/src/standard_hd.rs` |
| UTXO coin wallets & SPV | `coins/`, `{ltc,bch,btc,doge}/`, `coinMethods.ts` | `handcash-app/src/{coin_wallet,coin_tx,multicoin}.rs` |
| Asset profiles & unified budget | `assetProfiles.ts`, `coins/budget.ts` | `handcash-app/src/{coin_wallet,brc100_native}.rs` |
| Arc USD & experimental wrap | `arcUsdc/` (`arcUsdWallet.ts`, `chain.ts`, `wrap.ts`, `backing.ts`) | `handcash-app/src/arc_usd.rs`, `brc100_native.rs` |
| Solana & SPL / Token-2022 (Labs) | `solana/` (`keys.ts`, `pda.ts`, `rpc.ts`, `tokens.ts`, `tx.ts`, `solanaWallet.ts`) | `handcash-app/src/{solana,solana_bridge}.rs` |
| Cross-chain swaps (P2P + Exolix) | `swap/` (`routing.ts`, `offer.ts`, `htlc.ts`, `settle.ts`, `settleRunner.ts`, `claimTower.ts`, `exolixSwap.ts`) | `handcash-app/src/{swap_service,swap_settle}.rs` |
| Settings → Labs flags | `labs.ts` | `handcash-app/src/state.rs`, `ui/settings.rs` |

---

## 7. Related Documentation

- [`README.md`](../README.md) — HandCash Desktop overview, setup, and architecture
- [`docs/bsva/brcs/coins/README.md`](./bsva/brcs/coins/README.md) — Draft coin BRCs (BRC-213, BRC-214, BRC-256, BRC-212, BNT backed)
- [`docs/asset-actions-and-permissions.md`](./asset-actions-and-permissions.md) — Bridge scopes, asset profiles, and permission rules
- [`docs/brc-wallet-feature-map.md`](./brc-wallet-feature-map.md) — Connect → BRC-100 integrator guide
- [`docs/handcash-product-vision-and-roadmap.md`](./handcash-product-vision-and-roadmap.md) — Product pillars and roadmap
- [`docs/nchain-patent-pledge-audit.md`](./nchain-patent-pledge-audit.md) — Key derivation and licensing boundary
