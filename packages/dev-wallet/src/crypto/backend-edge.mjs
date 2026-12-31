// Copyright HandCash. Licensed under the Apache License, Version 2.0.
// Edge / Cloudflare Workers WASM backend loader.
// Zero node:fs, node:path, node:url, node:module, or createRequire usage.

import { DevWalletError, ErrorCode } from '../errors.mjs';
import * as wasmExports from '../../wasm-web/handcash_dev_wallet_wasm.js';
import { createWasmBackend, unwrapWasmEnvelope } from './wasm-adapter.mjs';

let cachedBackend = null;

/**
 * Initialize the Rust WASM core synchronously from a pre-compiled WebAssembly.Module
 * (as imported statically in Cloudflare Workers/Wrangler) or raw WASM bytes
 * (ArrayBuffer / Uint8Array).
 */
export function initWasmBackend(wasmModuleOrBytes) {
  if (cachedBackend && wasmModuleOrBytes === undefined) {
    return cachedBackend;
  }
  if (!wasmModuleOrBytes) {
    if (cachedBackend) return cachedBackend;
    throw new DevWalletError(
      ErrorCode.WASM_UNAVAILABLE,
      'WASM module or bytes required. Import @handcash/dev-wallet/workers in Cloudflare Workers or pass a WebAssembly.Module to initWasmBackend(module).',
    );
  }
  const arg = (
    typeof wasmModuleOrBytes === 'object'
    && wasmModuleOrBytes !== null
    && 'module' in wasmModuleOrBytes
  )
    ? wasmModuleOrBytes
    : { module: wasmModuleOrBytes };
  wasmExports.initSync(arg);
  cachedBackend = createWasmBackend(wasmExports);
  return cachedBackend;
}

export function getWasmBackend() {
  if (!cachedBackend) {
    throw new DevWalletError(
      ErrorCode.WASM_UNAVAILABLE,
      'Edge WASM backend is not initialized. Call initWasmBackend(wasmModule) first or import from @handcash/dev-wallet/workers.',
    );
  }
  return cachedBackend;
}

export function loadEdgeCryptoBackend(mode = 'auto', wasmModuleOrBytes = undefined) {
  if (mode && typeof mode === 'object' && typeof mode.deriveIdentity === 'function') {
    return mode;
  }
  if (mode === 'node') {
    throw new DevWalletError(
      ErrorCode.WASM_UNAVAILABLE,
      'Pure-Node backend is not available in the Workers/edge entry; use the WASM backend.',
    );
  }
  if (wasmModuleOrBytes !== undefined) {
    return initWasmBackend(wasmModuleOrBytes);
  }
  return getWasmBackend();
}

export { createWasmBackend, unwrapWasmEnvelope };
