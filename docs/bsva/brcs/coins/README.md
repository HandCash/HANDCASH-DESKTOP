# Coins of other chains

> For the full end-to-end product, derivation, permissions, and Rust/TS parity guide (including Arc USD, Solana Labs, swaps, and wrapping), see [`docs/multi-coin-and-swaps.md`](../../../multi-coin-and-swaps.md).

Specs for holding, swapping and wrapping coins of other UTXO chains. BRC-213
(native coins, [#337](https://github.com/bsv-blockchain/BRCs/pull/337)),
BRC-214 (asset profiles, [#338](https://github.com/bsv-blockchain/BRCs/pull/338))
and BRC-256 (swaps, [#339](https://github.com/bsv-blockchain/BRCs/pull/339))
are BSVA drafts; numbers are proposed, not assigned. BRC-212 (wrapping by an
issuer's reserve) stays held back: that is custody. The working drafts live in
the sibling checkouts `../BRCs-212`, `../BRCs-213`, `../BRCs-214` and
`../BRCs-256`; this folder
is the source, so copy changes from here (absolute BRC links become `../`).

| Doc | What | Code |
|---|---|---|
| [BRC-213](./0213.md) | Native coins: the wallet holds its own key on the coin's chain. Burial at each binding's depth on its own header chain; `getCoinAddress` / `listCoins` / `sendCoins`, to an address or, when the recipient's signed record names the chain, to an identity (§7) | TS: `src/wallet/coins/`, `{ltc,bch,btc,doge}/`, `coinMethods.ts`, `walletProtocols.ts`, `coins/coinPaymentBox.ts`, chart `coinMachine`; Rust: `native-desktop/crates/handcash-app/src/{coin_wallet,coin_tx,multicoin,brc100_native}.rs`, `handcash-primitives/src/standard_hd.rs` |
| [BRC-256](./0256.md) | Cross-chain atomic swaps between wallets: offers, HTLC legs, BSV refund pre-sign, optional fee output | TS: `src/wallet/swap/` (`offer.ts`, `htlc.ts`, `settle.ts`, `legChains.ts`, `settleRunner.ts`), chart `swapSettleMachine`; Rust: `native-desktop/crates/handcash-app/src/{swap_service,swap_settle}.rs` |
| [BRC-258](./0258.md) | Verifiable maker fill-time tracking and track records: taker-signed attestations, selective reputation bundles, anti-hiding reconciliation, direct-offer ranking tiebreaker | TS: `src/wallet/swap/{makerTrackRecord,makerTrackRecordStore}.ts`, chart `makerTrackRecordMachine`; Rust: `native-desktop/crates/handcash-machines/src/maker_track_record.rs`, `native-desktop/crates/handcash-app/src/{maker_track_record,swap_service,swap_settle}.rs` |
| [BRC-214](./0214.md) | Asset profiles: every kind of value the wallet holds and how apps reach it (`listAssetProfiles`) | TS: `src/wallet/assetProfiles.ts`; Rust: `native-desktop/crates/handcash-app/src/coin_wallet.rs` |
| [BRC-212](./0212.md) | Wrapped coins: BSV tokens backed by a reserve on the coin's chain, burial proof per mint | TS: `src/wallet/bnt/backing.ts`; Rust: `native-desktop/crates/handcash-app/src/{bnt_native,arc_usd}.rs` |
| [BRC-276](./0276.md) | Arc USDC-backed wrapped tokens: receipt proof, `bntb` binding, FIFO claim ledger, burn-before-payout redeem (experimental draft PR to BSVA) | Rust: `native-desktop/crates/handcash-app/src/{arc_usd,wrap_backing}.rs`, `tests/arc_usdc_claim_ledger.rs` |
| [BNT backed tokens](./bnt-backed-tokens.md) | BRC-212 bound to BNT (`bk`, `bntb`); was BRC-255 §15 | `src/wallet/bnt/payload.ts`, `validity.ts` |

## Arc USD (crypto) and wrap (Labs)

**Arc USD** (Circle USDC on Arc) is a crypto like Litecoin: ticker / accept-crypto
lists it as `arc-usd`, Send / Receive pick it beside BCH, and BRC-214 exposes a
payment-scope asset profile with `getArcUsdAddress` / `listArcUsd` / `sendArcUsd`.
It is not a government fiat. Holding, pricing, send and receive do **not** need Labs.

Native path (TS `src/wallet/arcUsdc/arcUsdWallet.ts`, Rust `native-desktop/crates/handcash-app/src/arc_usd.rs`): standard BIP-44 EVM key (`m/44'/60'/account'/0/index`, zero BRC-42; read-only legacy BRC-42 recovery retained) → EIP-55 address, ERC-20 balance / `transfer` over Arc JSON-RPC (not the UTXO `createCoinWallet` engine — Arc is EVM).

**Wrap** onto BSV claim units is experimental. Settings → Labs → **Wrap USDC (Arc)** (`arcUsdc`), off by default (lab wrap currently credits a local claim ledger; live Arc payout is still unfinished). Methods `planArcUsdcFractionalize` /
`planArcUsdcRedeem` / `executeArcUsdcFractionalize` / `executeArcUsdcRedeem` /
`listArcUsdcWrapClaims` / `getArcUsdcWrapSpendable` attach when the lab is on.

- **Arc only** — chain id `5042` (mainnet) / `5042002` (testnet); token
  `0x3600…0000`. Ethereum mainnet (`ETH` / ERC-20 `USDC`), Solana, and other networks are refused at the plan gate (Ethereum is not supported).
- Not the BSV Association **ARC** broadcaster (`packages/wallet-engine` ARC
  provider).
- Execute path mints **BNT-backed** units (`bk: { chain: "arc", reserve }`) with
  an Arc Transfer receipt as the backing proof (`arcUsdc/backing.ts` →
  `bnt/backing.ts`). Redeem burns those BNT units then pays USDC on Arc.
  Deposit verify / mint / burn / payout are injectable in tests. Arc proof is
  receipt-based (not PoW burial like LTC).

## Solana & SPL / Token-2022 tokens (Labs)

**Solana** (`sol` / `spl:<mint>`) is experimental under Settings → Labs → **Solana & SPL tokens** (`solana`), off by default. Pure-TS (`src/wallet/solana/`) and pure-Rust (`native-desktop/crates/handcash-app/src/{solana,solana_bridge}.rs`) implement RFC 8032 Ed25519 keys via standard SLIP-0010 (`m/44'/501'/account'/index'`, read-only legacy BRC-42 recovery retained), PDA/ATA derivation, offline privacy-first SPL metadata (including Solana **USDC** and **USDT** at $1 peg, plus JUP/BONK/WIF/PYTH/RAY/mSOL/JitoSOL), direct Solana JSON-RPC 2.0, and a gated embedded webview Solana Wallet Standard bridge.

## Key derivation boundary (standard HD + Ephemeral Stealth)

All non-BSV coins derive keys using standard pre-2016 BIP-84 (`btc` `m/84'/0'`, `ltc` `m/84'/2'`), BIP-44 (`bch` `m/44'/145'`, `doge` `m/44'/3'`, `arc-usd` `m/44'/60'`), and SLIP-0010 (`sol` `m/44'/501'`) paths with zero BRC-42 / zero BRC-2 `V2C * P2S` (`src/wallet/primitives/standardHd.ts`, `native-desktop/crates/handcash-primitives/src/standard_hd.rs`), plus 2013/2014 Ephemeral Stealth Addresses for UTXO identity payments. Read-only legacy BRC-42 recovery helpers remain for sweeping pre-migration beta funds. See [`docs/nchain-patent-pledge-audit.md`](../../../nchain-patent-pledge-audit.md).

Bindings shipped, each with its own key, address form, signature hash, header
rules and burial depth:

| Chain | Address | Signature | Header rules | Depth |
|---|---|---|---|---|
| Litecoin | P2WPKH `ltc1q` | BIP143 | scrypt, 2016-block retarget | 6 |
| Bitcoin Cash | CashAddr P2PKH | BIP143 + `FORKID` | SHA-256d, ASERT | 6 |
| Bitcoin | P2WPKH `bc1q` (pays `bc1q`, `bc1p`, `3…`; never `1…`, which reads as BSV) | BIP143, RBF opt-in | SHA-256d, 2016-block retarget | 3 |
| Dogecoin | P2PKH `D…` | legacy `SIGHASH_ALL` | AuxPoW (parent scrypt), DigiShield every block | 20 |

Checkpoints: `npm run ltc:checkpoint` and `npm run coin:checkpoint -- <bch|btc|doge>`
(`--height <n>` writes one agreed by two servers; `--check` reports a fresh
install's first sync).

## Swaps (wallet action between Send and Receive)

Wallet-to-wallet settlement is [BRC-256](./0256.md) (draft,
[#339](https://github.com/bsv-blockchain/BRCs/pull/339)); routing and the
Exolix route are product, not spec. Between coins the wallet holds, with no
addresses entered:

- `src/wallet/swap/routing.ts` ranks routes: direct offers paying at least
  what Exolix pays come first (best, then oldest), then Exolix, then worse
  direct offers. Direct offers are priced halfway between the market rate and
  Exolix's rate (`interceptPrice`).
- `src/wallet/swap/offer.ts` signs direct offers with the identity key's
  BRC-42 child under the wallet-only protocol `swap order` (reserved from apps
  in `vaultAccounts.ts`).
- `src/wallet/swap/exolixSwap.ts` / `runSwap.ts` run the Exolix route: payout
  and refund to the wallet's own addresses, refused unless the exchange
  matches the confirmed quote, recorded before the deposit is paid. Exolix
  holds the coins between deposit and payout; the UI says so.
- Chart `swapMachine`; only `CONFIRM` moves coins.
- Offer book: when no route takes a swap (under Exolix's minimum, say), the
  same amount can be published as a whole offer at the market rate
  (`offerBook.ts` `draftOfferAtMarket` → `publishSwapOffer`; chart states
  `offering` → `publishing` → `published`, only `PUBLISH` signs). BRC-CLOUD
  hosts the book (`/v1/market/swap-offers`, open CORS): it verifies on
  publish, caps 20 open offers and 30 publishes an hour per maker, and
  accepts a cancel only signed by the offer's key over
  `handcash swap offer cancel v1\n<nonce>`. The host is never trusted: every
  listed offer is verified again in the wallet. Swap › Offers
  (`swapOffersMachine`) browses the book and cancels the wallet's own offers.
  Publishing moves no coin.

- Wallet-to-wallet settlement (`settle.ts`, `htlc.ts`, `legChains.ts`,
  `settleRunner.ts`, Rust `swap_settle.rs`, chart `swapSettleMachine`): both legs are hash-locked
  to one taker secret. Coin chains use `IF sha256 claim ELSE CLTV refund`
  (P2WSH on LTC/BTC, P2SH on BCH/DOGE); BSV has no CLTV, so its lock adds a
  co-signer and the counterparty pre-signs the refund before the lock goes
  out; Arc USD (`arc-usd`) uses ERC-20 HTLC encoding (direct swaps only, not Exolix).
  Under Terms v2 (default), taker locks first (**72 h**), maker locks after the taker's lock is buried
  (**48 h**, funded within **28 h**), and the taker's claim (by `T2 - 3 h`) reveals the secret (legacy v1 used `36 h` / `12 h`). Messages ride box
  `swap-settle` (BRC-78 sealed). Each lock is journaled (`swap lock`
  recipe) and replayed on unlock. A maker's wallet answers takes of its own
  published offers without asking; a taker confirms in Swap or Swap › Offers.
  `listSwapOffers` reads the book, so direct offers are executable routes.
- Fee: 0.33% (`fee.ts`), success only, on the BSV leg when there is one, else
  the maker's; a third output with the same hash, claimable by
  `HANDCASH_SWAP_FEE_PUB`, back to its payer after the lock time. No fee on
  Exolix routes.

The HandCash fee claimer runs on BRC-CLOUD (`src/swapFees.js`, cron every
5 minutes). Both wallets report the fee lock to `POST /v1/swap-fees`
(`settlePorts.ts` `reportFeeLock`); the report is only a pointer. The claimer
rebuilds both scripts from it (`src/wallet/swap/feeClaim.ts`, vendored as
`src/vendor/swapFeeCore.mjs`), checks the lock on chain, reads the secret from
the claim of the sibling swap output and signs the fee claim. A refunded swap
output means no swap, and the fee output returns to its payer after the lock
time. The claimer refuses to run unless `SWAP_FEE_KEY` is the key for
`HANDCASH_SWAP_FEE_PUB`.

The claim watchtower runs beside it (`src/swapTower.js`, same cron). A maker
waiting for the secret presigns its claim of the taker's lock with the secret
zeroed (`claimTower.ts`), writes the template into the custody journal, and
posts the ticket to `POST /v1/swap-tower` at its own message box host and at
BRC-CLOUD. When the taker's claim shows the secret, the tower fills it in and
broadcasts the maker's claim. It holds no key; the claim pays only the maker.
