# @handcash/dev-wallet

Self-custodial BSV developer server wallet for **Node 22+ on Linux** and **Cloudflare Workers / Wrangler (`workerd`)** (Rust WASM core + pure-JS host), with zero HandCash Desktop dependency and zero hard dependency on HandCash services.

## Features

- **Node 22 Linux & Cloudflare Workers, zero Desktop required:** Runs in-process with Rust-compiled WASM (`handcash-primitives` + `handcash-bitcoin`) and zero native C addons.
  - Node 22+ loads `wasm/` (`--target nodejs`) via `@handcash/dev-wallet`.
  - Cloudflare Workers / Wrangler automatically resolves the `workerd`/`worker` condition to `src/workers.mjs` (or import `@handcash/dev-wallet/workers` / `@handcash/dev-wallet/edge` explicitly), which loads `wasm-web/` (`--target web`) via a static `.wasm` module import with zero `node:fs`, `node:module`, `createRequire`, or `node:sqlite`.
- **Caller owns keys, DB, and infra:** Pass your own hex/WIF key or KMS `KeyProvider`, bring `SqliteWalletStore` (Node 22 `node:sqlite`), `PostgresWalletStore` (`pg` pool + `FOR UPDATE` locking), `MemoryWalletStore`, or any custom `WalletStore`. Works even when HandCash services are unreachable.
- **BRC-29 payouts:** `createPayout({ payoutId, recipientIdentityKey, satoshis })` returns `{ txid, atomicBeef, remittance, brc29Uri, broadcast, delivery }`.
- **Closed-site PeerPay `payment_inbox` delivery + receipts:** Authenticates via BRC-103/104 (`/.well-known/auth` + `x-bsv-auth-*`), encrypts with BRC-2 `[1, "messagebox"]`, sends deterministic `messageId`, and tracks both `relayStatus` and cryptographically signed `walletAcceptance` receipts.
- **Idempotent retries & status lookup:** Keyed by caller-supplied `payoutId`. Never re-signs a signed transaction; detects parameter conflicts (`IDEMPOTENCY_CONFLICT`); `getPayoutStatus(payoutId)` and `retryPending()` recover partial broadcast/delivery failures.
- **Unified `verify_beef_spv` validation:** Validates incoming player bets (`verifyIncomingPayment` / `internalizePayment`) and outgoing payouts with typed machine-readable error codes (`BEEF_PARSE_ERROR`, `SUBJECT_MISMATCH`, `INCOMPLETE_ANCESTRY`, `MISSING_VERIFIED_HEADER`, `INVALID_BUMP_MERKLE_PROOF`, `INVALID_HEADER_POW`, `TX_NOT_FINAL`, `INVALID_VALUE_CONSERVATION`, `INVALID_SIGNATURE`, `DUPLICATE_INPUT`, `OUT_OF_RANGE_VOUT`, `OUTPUT_MISMATCH`, `REJECTED_ANCESTOR`).
- **Configurable broadcasters:** Built-in Arcade (EF + status query), Bitails, WhatsOnChain, or custom node adapters returning `{ status: 'accepted' | 'rejected' | 'unknown' }`.
- **Testnet & zero-real-money testing:** Ships 13 deterministic pass/fail sample BEEF fixtures (`@handcash/dev-wallet/fixtures`) and an offline `createMockWalletEnv()` harness (`@handcash/dev-wallet/testing`).

## Quick Start (Node 22+)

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
```

## Quick Start (Cloudflare Workers / Wrangler)

Wrangler resolves `@handcash/dev-wallet` to the `workerd` entry automatically, or import explicitly from `@handcash/dev-wallet/workers` (requires `nodejs_compat` only if helper functions in `secp256k1.mjs` are invoked):

```js
import { DevWallet, MemoryWalletStore, arcadeBroadcaster } from '@handcash/dev-wallet/workers';

export default {
  async fetch(request, env) {
    const wallet = new DevWallet({
      privateKey: env.SERVER_PRIVATE_KEY,
      network: 'mainnet',
      store: new MemoryWalletStore(), // or PostgresWalletStore / custom WalletStore
      broadcasters: [arcadeBroadcaster()],
      messageboxUrl: env.MESSAGEBOX_URL,
    });
    return Response.json(wallet.getIdentity());
  },
};
```

## Building WASM & Running Tests

```bash
# Build both Node (wasm/) and Web/Workers (wasm-web/) Rust WASM cores
bash ../../scripts/build-dev-wallet-wasm.sh

# Run full Node 22 test suite (including Workers static compatibility checks)
npm test
```
