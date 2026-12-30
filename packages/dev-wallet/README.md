# @handcash/dev-wallet

Self-custodial BSV developer server wallet for **Node 22+ on Linux** (Rust WASM core + pure-Node 22 host), with zero HandCash Desktop dependency and zero hard dependency on HandCash services.

## Features

- **Node 22 Linux, zero Desktop required:** Runs in-process with Rust-compiled WASM (`handcash-primitives` + `handcash-bitcoin`) and zero native C addons.
- **Caller owns keys, DB, and infra:** Pass your own hex/WIF key or KMS `KeyProvider`, bring `SqliteWalletStore` (built on Node 22 `node:sqlite`), `PostgresWalletStore` (`pg` pool + `FOR UPDATE` locking), or any custom `WalletStore`. Works even when HandCash services are unreachable.
- **BRC-29 payouts:** `createPayout({ payoutId, recipientIdentityKey, satoshis })` returns `{ txid, atomicBeef, remittance, brc29Uri, broadcast, delivery }`.
- **Closed-site PeerPay `payment_inbox` delivery + receipts:** Authenticates via BRC-103/104 (`/.well-known/auth` + `x-bsv-auth-*`), encrypts with BRC-2 `[1, "messagebox"]`, sends deterministic `messageId`, and tracks both `relayStatus` and cryptographically signed `walletAcceptance` receipts.
- **Idempotent retries & status lookup:** Keyed by caller-supplied `payoutId`. Never re-signs a signed transaction; detects parameter conflicts (`IDEMPOTENCY_CONFLICT`); `getPayoutStatus(payoutId)` and `retryPending()` recover partial broadcast/delivery failures.
- **Unified `verify_beef_spv` validation:** Validates incoming player bets (`verifyIncomingPayment` / `internalizePayment`) and outgoing payouts with typed machine-readable error codes (`BEEF_PARSE_ERROR`, `SUBJECT_MISMATCH`, `INCOMPLETE_ANCESTRY`, `MISSING_VERIFIED_HEADER`, `INVALID_BUMP_MERKLE_PROOF`, `INVALID_HEADER_POW`, `TX_NOT_FINAL`, `INVALID_VALUE_CONSERVATION`, `INVALID_SIGNATURE`, `DUPLICATE_INPUT`, `OUT_OF_RANGE_VOUT`, `OUTPUT_MISMATCH`, `REJECTED_ANCESTOR`).
- **Configurable broadcasters:** Built-in Arcade (EF + status query), Bitails, WhatsOnChain, or custom node adapters returning `{ status: 'accepted' | 'rejected' | 'unknown' }`.
- **Testnet & zero-real-money testing:** Ships 13 deterministic pass/fail sample BEEF fixtures (`@handcash/dev-wallet/fixtures`) and an offline `createMockWalletEnv()` harness (`@handcash/dev-wallet/testing`).

## Quick Start

```js
import {
  DevWallet,
  SqliteWalletStore,
  arcadeBroadcaster,
  bitailsBroadcaster,
} from '@handcash/dev-wallet';

const wallet = new DevWallet({
  privateKey: process.env.SERVER_PRIVATE_KEY,
  network: 'mainnet', // or 'testnet'
  store: new SqliteWalletStore('./dev-wallet.sqlite'),
  broadcasters: [arcadeBroadcaster(), bitailsBroadcaster()],
  messageboxUrl: 'https://handcash.io/services/v1/messagebox', // or your own PeerServ host
});

// 1. Verify and credit an incoming BRC-29 player bet
const { utxo } = await wallet.internalizePayment({
  atomicBeef: betAtomicBeefBytes,
  senderIdentityKey: playerIdentityKey,
  derivationPrefix: betRemittance.derivationPrefix,
  derivationSuffix: betRemittance.derivationSuffix,
  minSatoshis: expectedBetSats,
});

// 2. Send an idempotent BRC-29 payout and deliver to player's payment_inbox
const payout = await wallet.createPayout({
  payoutId: `round-${roundId}-payout`,
  recipientIdentityKey: playerIdentityKey,
  satoshis: 25_000,
  note: 'Winnings',
});

// 3. Retry transient broadcast/delivery failures & poll signed wallet receipts
await wallet.retryPending();
const status = await wallet.getPayoutStatus(`round-${roundId}-payout`);
```

## Building WASM & Running Tests

```bash
# Build Rust WASM core (requires wasm-pack + wasm32-unknown-unknown)
bash ../../scripts/build-dev-wallet-wasm.sh

# Run full Node 22 test suite
npm test
```
