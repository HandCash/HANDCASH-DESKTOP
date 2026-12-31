// Copyright HandCash. Licensed under the Apache License, Version 2.0.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { randomBase64, randomBytes, randomHex } from '../src/crypto/random.mjs';
import { DevWalletError, ErrorCode } from '../src/errors.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const PKG_ROOT = path.resolve(__dirname, '..');
const WORKERS_ENTRY = path.join(PKG_ROOT, 'src/workers.mjs');

const FORBIDDEN = [
  'node:fs',
  'node:path',
  'node:url',
  'node:module',
  'node:sqlite',
  'createRequire',
  'require(',
];

function walkLocalJsImports(entryFile) {
  const visited = new Set();
  const queue = [entryFile];
  const importRe = /(?:import|export)[^;]*from[^'"]*['"](\.[^'"]+)['"]/g;
  while (queue.length) {
    const file = queue.pop();
    if (visited.has(file) || !file.endsWith('.mjs')) continue;
    if (!fs.existsSync(file)) continue;
    visited.add(file);
    const source = fs.readFileSync(file, 'utf8');
    let match;
    while ((match = importRe.exec(source)) !== null) {
      const spec = match[1];
      if (spec.endsWith('.wasm') || spec.includes('wasm-web/')) continue;
      const resolved = path.resolve(path.dirname(file), spec);
      if (!visited.has(resolved)) queue.push(resolved);
    }
  }
  return [...visited];
}

test('Workers entry graph has zero node:fs, node:path, node:url, node:module, node:sqlite, or createRequire', () => {
  const files = walkLocalJsImports(WORKERS_ENTRY);
  assert.ok(files.length >= 8, 'expected full module graph, got ' + files.length + ' files');
  const violations = [];
  for (const file of files) {
    const rel = path.relative(PKG_ROOT, file);
    const source = fs.readFileSync(file, 'utf8')
      .replace(/\/\*[\s\S]*?\*\//g, '')
      .replace(/\/\/.*$/gm, '');
    for (const token of FORBIDDEN) {
      if (source.includes(token)) violations.push(rel + ': forbidden ' + token);
    }
  }
  assert.deepEqual(violations, [], violations.join('\n'));
});

test('Workers entry statically imports wasm-web/.wasm and omits SqliteWalletStore', () => {
  const src = fs.readFileSync(WORKERS_ENTRY, 'utf8');
  assert.ok(src.includes('../wasm-web/handcash_dev_wallet_wasm_bg.wasm'));
  assert.ok(!src.includes('SqliteWalletStore'));
  assert.ok(!src.includes('crypto/backend.mjs'));
});

test('package.json declares workerd/worker conditions, ./workers, ./edge, and wasm-web/ files', () => {
  const pkg = JSON.parse(fs.readFileSync(path.join(PKG_ROOT, 'package.json'), 'utf8'));
  assert.equal(pkg.exports['.'].workerd, './src/workers.mjs');
  assert.equal(pkg.exports['.'].worker, './src/workers.mjs');
  assert.equal(pkg.exports['.'].import, './src/index.mjs');
  assert.equal(pkg.exports['./workers'].import, './src/workers.mjs');
  assert.equal(pkg.exports['./edge'].import, './src/workers.mjs');
  assert.ok(pkg.files.includes('wasm/'));
  assert.ok(pkg.files.includes('wasm-web/'));
});

test('Web Crypto random helpers work without node:crypto', () => {
  const b = randomBytes(16);
  assert.ok(b instanceof Uint8Array && b.length === 16);
  const b64 = randomBase64(16);
  assert.equal(typeof b64, 'string');
  assert.equal(Buffer.from(b64, 'base64').length, 16);
  const hex = randomHex(16);
  assert.equal(hex.length, 32);
  assert.match(hex, /^[0-9a-f]+$/);
});

test('edge wasm-web backend loads via WebAssembly.Module when built', async (t) => {
  const wasmJs = path.join(PKG_ROOT, 'wasm-web/handcash_dev_wallet_wasm.js');
  const wasmBin = path.join(PKG_ROOT, 'wasm-web/handcash_dev_wallet_wasm_bg.wasm');
  if (!fs.existsSync(wasmJs) || !fs.existsSync(wasmBin)) {
    t.skip('wasm-web/ not yet built; run scripts/build-dev-wallet-wasm.sh to verify live wasm-web execution');
    return;
  }
  const { initWasmBackend, loadEdgeCryptoBackend } = await import('../src/crypto/backend-edge.mjs');
  const wasmModule = new WebAssembly.Module(fs.readFileSync(wasmBin));
  const backend = initWasmBackend(wasmModule);
  assert.equal(backend.kind, 'wasm');
  assert.equal(loadEdgeCryptoBackend('wasm'), backend);
  assert.throws(
    () => loadEdgeCryptoBackend('node'),
    (err) => err instanceof DevWalletError && err.code === ErrorCode.WASM_UNAVAILABLE,
  );
  const id = backend.deriveIdentity('11'.repeat(32), 'mainnet');
  assert.match(id.identityKey, /^(02|03)[0-9a-f]{64}$/);
});
