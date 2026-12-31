// Copyright HandCash. Licensed under the Apache License, Version 2.0.
// Web Crypto random helpers compatible with Node 22+, Cloudflare Workers, and browsers.

export function randomBytes(length) {
  const out = new Uint8Array(length);
  globalThis.crypto.getRandomValues(out);
  return out;
}

export function randomBase64(length) {
  const bytes = randomBytes(length);
  if (typeof Buffer !== 'undefined' && typeof Buffer.from === 'function') {
    return Buffer.from(bytes).toString('base64');
  }
  let binary = '';
  for (let i = 0; i < bytes.length; i++) {
    binary += String.fromCharCode(bytes[i]);
  }
  return btoa(binary);
}

export function randomHex(length) {
  const bytes = randomBytes(length);
  let out = '';
  for (let i = 0; i < bytes.length; i++) {
    out += bytes[i].toString(16).padStart(2, '0');
  }
  return out;
}
