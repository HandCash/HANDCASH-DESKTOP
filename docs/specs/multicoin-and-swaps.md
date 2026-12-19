# Multi-Coin and Swaps

Current behaviour at `rust` (`9230b967`, `v1.3.728`). Detailed companion: [`docs/multi-coin-and-swaps.md`](../multi-coin-and-swaps.md).

## Supported currencies

| Asset | Profile ID | Status | Decimals | Address / Network | Confirmations / Proof | Labs Flag |
|---|---|---|---:|---|---|---|
| **BSV** | `bsv` | Native | 8 | BRC-29 / P2PKH | AtomicBEEF / `verify_beef_spv` | No |
| **LTC** | `coin:ltc` | Native (BRC-213) | 8 | P2WPKH `ltc1q` (BIP-143) | 6 blocks, local scrypt header chain | No |
| **BCH** | `coin:bch` | Native (BRC-213) | 8 | CashAddr P2PKH (BIP-143 + `FORKID`) | 6 blocks, local SHA-256d / ASERT chain | No |
| **BTC** | `coin:btc` | Native (BRC-213) | 8 | P2WPKH `bc1q` (pays `bc1q`, `bc1p`, `3…`; refuses `1…`) | 3 blocks, local SHA-256d chain (RBF opt-in) | No |
| **DOGE** | `coin:doge` | Native (BRC-213) | 8 | P2PKH `D…` (legacy `SIGHASH_ALL`) | 20 blocks, local AuxPoW / DigiShield chain | No |
| **Arc USD (USDC)** | `arc-usd` | Native (Circle Arc EVM) | 6 | EIP-55 `0x…` (`chainId 5042` / `5042002`, ERC-20 `0x3600…0000`) | 1 confirmation, Arc JSON-RPC receipt | No |
| **Wrap USDC (Arc)** | `arc-usd` | Experimental | 6 | Arc USDC → BNT claim units (`bk: { chain: "arc" }`) | Local claim ledger (live payout unfinished) | `arcUsdc` |
| **Solana & SPL / Token-2022** | direct RPC / bridge | Experimental | 9 (SOL) / token | Base58 Ed25519 + PDA/ATA | Direct Solana JSON-RPC 2.0 | `solana` |

**Hard boundaries:**
- **No Ethereum mainnet (`ETH` / ERC-20 `USDC`).** Refused at every Arc gate (`assertArcUsdcOnly`).
- **Arc USD ≠ BSVA ARC broadcaster.** `arc-usd` is Circle's native USDC on Circle Arc EVM; BSVA's ARC broadcaster lives in `packages/wallet-engine/` and `handcash-net/src/broadcast.rs`.
- **BTC `1…` legacy addresses are refused** on sends to prevent cross-chain mis-sends to BSV P2PKH.
- **Solana is direct-RPC only** (`https://api.mainnet-beta.solana.com` or user-configured HTTPS/localhost node), never proxied through HandCash servers.

## Key derivation & patent-pledge boundary

All non-BSV coins derive keys via standard pre-2016 HD from an isolated per-account root (`HMAC-SHA512("handcash-standard-hd-account-seed-v1", accountRoot)`), with **zero BRC-42 / zero BRC-2 `V2C * P2S`** (`src/wallet/primitives/standardHd.ts`, wire-identical to `native-desktop/crates/handcash-primitives/src/standard_hd.rs`):

| Coin | Standard | Derivation Path |
|---|---|---|
| BTC | BIP-84 | `m/84'/0'/account'/change/index` |
| LTC | BIP-84 | `m/84'/2'/account'/change/index` |
| BCH | BIP-44 | `m/44'/145'/account'/change/index` |
| DOGE | BIP-44 | `m/44'/3'/account'/change/index` |
| Arc USD (EVM) | BIP-44 | `m/44'/60'/account'/0/index` |
| Solana (SOL / SPL) | SLIP-0010 (Ed25519) | `m/44'/501'/account'/index'` |

- **Identity payments on UTXO chains (BRC-213 §7):** Uses 2013/2014 Ephemeral Stealth Addresses (`handcash-ephemeral-stealth-v1:`) delivered via the peer's coin payment box (`coinPaymentBox.ts`) and journaled as `coin payment` recipes in the custody journal.
- **Legacy BRC-42 recovery:** Read-only sweep fallback for pre-migration beta funds only (`3bcf3ac2`).

## Safety stopgaps in place (`W0.3`)

- **Arc USDC HTLC funding is hard-refused (`HC-S23-02`)** until keyed/contract escrow replaces the keyless keccak-derived address. Wrap-claim network binds strictly to the active session network (`HC-S22-08`).
- **Solana bridge (`solana_bridge.rs`):** Derives UI keys from active account root matching bridge/Mobile (`HC-S25-03`), enforces BRC-249 holding check (`HC-S25-04`), decodes instructions/recipients/fee-payer/balance deltas before signing (`HC-S25-01`), and adds an explicit off-chain message domain prefix (`HC-S25-02`).
- **Network-checked P2PKH:** Mainnet (`0x00`) vs testnet (`0x6f`) version bytes enforced on all BSV recipient validators including Exolix deposits (`HC-S30-01`, `HC-S24-03`, `HC-S47-03`).

## Cross-chain swaps

Swaps are chart-gated (`swapMachine` / `swapSettleMachine`; only `CONFIRM` moves coins) with no manual address entry (`src/wallet/swap/routing.ts`, `native-desktop/crates/handcash-app/src/swap_service.rs`, `swap_settle.rs`, `coin_tx.rs`).

Route ranking:
1. **Direct P2P atomic HTLC offers** (BRC-256) paying taker ≥ custodial quote net of claim cost and fee (Labs flag `p2pAtomicSwaps` controls maker UX).
2. **Custodial fixed-rate backstop** via BRC-CLOUD `/v1/swaps` (Exolix / ChangeNOW for `bsv`, `ltc`, `bch`, `btc`, `doge`; **Arc USD is direct P2P only**). Provider custody between deposit and payout is disclosed in UI; API keys stay on BRC-CLOUD.
3. **Lower-paying direct offers** below the custodial quote.

Direct HTLC swaps charge a **success-only 0.33% (`33 bps`)** hash-locked fee output on one leg (waived below `10×` claim-cost floor); nothing is collected on abort or refund.

## Bridge methods & unified budget

- Discovery (no prompt): `POST /listAssetProfiles` (BRC-214).
- UTXO coins: `getCoinAddress`, `listCoins`, `sendCoins` (plus legacy LTC aliases `getLtcDepositAddress`, `listLtcDeposits`, `withdrawLtc`).
- Arc USD: `getArcUsdAddress`, `listArcUsd`, `sendArcUsd`.
- Arc wrap (`lab:arcUsdc`): `planArcUsdcFractionalize`, `planArcUsdcRedeem`, `listArcUsdcWrapClaims`, `getArcUsdcWrapSpendable`; execution (`execute*`) always prompts.
- All six payment profiles share one per-`(origin, account)` fiat-valued budget (`coinBudgetSats`, `usdcBudgetSats`); missing FX fails closed to prompt.

## Related docs

- Detailed companion: [`docs/multi-coin-and-swaps.md`](../multi-coin-and-swaps.md)
- Specs: [`docs/specs/brc100-and-identity.md`](./brc100-and-identity.md), [`docs/specs/security-and-licensing.md`](./security-and-licensing.md)
- Ledger: [`docs/ledgers/security-remediation.md`](../ledgers/security-remediation.md) (open `W4.1` swap/DOGE items)
