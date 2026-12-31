// Copyright HandCash. Licensed under the Apache License, Version 2.0.
// Cloudflare Workers / edge entry point (`@handcash/dev-wallet/workers`, `@handcash/dev-wallet/edge`).
// Uses static WASM module import (no node:fs, node:path, node:url, node:module, createRequire, or node:sqlite).

import wasmModule from '../wasm-web/handcash_dev_wallet_wasm_bg.wasm';
import { DevWalletBase } from './wallet-core.mjs';
import { initWasmBackend, loadEdgeCryptoBackend } from './crypto/backend-edge.mjs';

export function loadCryptoBackend(mode = 'auto') {
  return loadEdgeCryptoBackend(mode, wasmModule);
}

export class DevWallet extends DevWalletBase {
  constructor(options = {}) {
    super(options, loadCryptoBackend);
  }
}

export { initWasmBackend };
export { DevWalletError, ErrorCode } from './errors.mjs';
export {
  Beef,
  Bump,
  Transaction,
  MAINNET_GENESIS,
  MAINNET_CHECKPOINT,
  TESTNET_GENESIS,
  checkpointsForNetwork,
  verifyBeefSpv,
  verifyHeaderPow,
} from './crypto/beef.mjs';
export {
  BRC29_PROTOCOL,
  PEERPAY_PROTOCOL,
  KeyDeriver,
  buildBrc29SettlementUri,
} from './crypto/secp256k1.mjs';
export { MemoryWalletStore } from './stores/memory.mjs';
export { PostgresWalletStore, POSTGRES_SCHEMA_SQL } from './stores/postgres.mjs';
export {
  arcadeBroadcaster,
  bitailsBroadcaster,
  wocBroadcaster,
  customBroadcaster,
  CompositeBroadcaster,
  defaultBroadcasters,
  classifyArcadeResponse,
} from './broadcasters.mjs';
export {
  DEFAULT_HANDCASH_MESSAGEBOX_URL,
  DEFAULT_LS_MESSAGEBOX_LOOKUP_URL,
  MAX_INLINE_BEEF_BYTES,
  MessageboxClient,
  signPaymentReceipt,
  verifyPaymentReceipt,
} from './messagebox.mjs';
export { generateSampleBeefFixtures } from './fixtures.mjs';
