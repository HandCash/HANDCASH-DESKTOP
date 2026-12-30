# Changelog

All notable changes to `@handcash/dev-wallet` will be documented in this file.

## [0.1.0] - 2026-12-30

### Added
- Standalone Rust WASM crate `handcash-dev-wallet-wasm` wrapping `handcash-primitives` and `handcash-bitcoin` (`verify_beef_spv`, BRC-29/BRC-42/BRC-43, BIP-143 `SIGHASH_FORKID`, AtomicBEEF, BUMP, PoW `HeaderChain`, BRC-2 `[1, "messagebox"]`, BRC-103/104).
- Node 22+ ESM package `@handcash/dev-wallet` with TypeScript declarations and zero native C addons.
- Pluggable `WalletStore` adapters: `MemoryWalletStore`, `SqliteWalletStore` (`node:sqlite`), and `PostgresWalletStore` (`pg` pool + `FOR UPDATE` locks).
- Idempotent `createPayout` keyed by caller `payoutId`, `getPayoutStatus`, `retryPending`, `verifyBeefSpv`, `verifyIncomingPayment`, and `internalizePayment`.
- Configurable broadcasters (`arcadeBroadcaster`, `bitailsBroadcaster`, `wocBroadcaster`, `customBroadcaster`, `CompositeBroadcaster`) normalizing results to `accepted` | `rejected` | `unknown`.
- PeerPay `payment_inbox` delivery (BRC-103/104 + BRC-2 encryption + deterministic `messageId`) and wallet-signed `payment_receipts` verification.
- 13 deterministic pass/fail sample BEEF conformance fixtures (`@handcash/dev-wallet/fixtures`) and offline zero-real-money test harness (`@handcash/dev-wallet/testing`).
