// Copyright HandCash. Licensed under the Apache License, Version 2.0.
// Pure-Node 22 cryptographic primitives (secp256k1, RFC 6979 low-S DER ECDSA,
// BRC-42/43 KeyDeriver, BRC-2 AES-256-GCM, Base58Check, BRC-29 URI) matching
// `handcash-primitives` bit-for-bit.

import crypto from 'node:crypto';
import { DevWalletError, ErrorCode } from '../errors.mjs';

export const BRC29_PROTOCOL = Object.freeze([2, '3241645161d8']);
export const PEERPAY_PROTOCOL = Object.freeze([1, 'messagebox']);
export const BRC104_AUTH_VERSION = '0.1';

const P = 0xfffffffffffffffffffffffffffffffffffffffffffffffffffffffefffffc2fn;
const N = 0xfffffffffffffffffffffffffffffffebaaedce6af48a03bbfd25e8cd0364141n;
const HALF_N = N >> 1n;
const GX = 0x79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798n;
const GY = 0x483ada7726a3c4655da4fbfc0e1108a8fd17b448a68554199c47d08ffb10d4b8n;
const BASE58_ALPHABET = '123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz';
const BASE58_MAP = new Map([...BASE58_ALPHABET].map((c, i) => [c, BigInt(i)]));

export function sha256(buf) {
  return crypto.createHash('sha256').update(buf).digest();
}

export function doubleSha256(buf) {
  return sha256(sha256(buf));
}

export function hash160(buf) {
  return crypto.createHash('ripemd160').update(sha256(buf)).digest();
}

export function hmacSha256(key, data) {
  return crypto.createHmac('sha256', key).update(data).digest();
}

export function bytesToHex(buf) {
  return Buffer.from(buf).toString('hex');
}

export function hexToBytes(hex, label = 'hex') {
  if (typeof hex !== 'string') {
    throw new DevWalletError(ErrorCode.INVALID_PARAM, `invalid ${label}: expected string`);
  }
  const clean = hex.trim();
  if (clean.length % 2 !== 0 || !/^[0-9a-fA-F]*$/.test(clean)) {
    throw new DevWalletError(ErrorCode.INVALID_PARAM, `invalid ${label}: malformed hex`);
  }
  return Buffer.from(clean, 'hex');
}

export function reverseBytes(buf) {
  const out = Buffer.from(buf);
  out.reverse();
  return out;
}

export function bytesToBigInt(buf) {
  return BigInt('0x' + (buf.length ? Buffer.from(buf).toString('hex') : '0'));
}

export function bigIntTo32Bytes(n) {
  let hex = n.toString(16);
  if (hex.length > 64) {
    throw new DevWalletError(ErrorCode.CRYPTO_ERROR, 'scalar exceeds 32 bytes');
  }
  hex = hex.padStart(64, '0');
  return Buffer.from(hex, 'hex');
}

function mod(a, m = P) {
  const r = a % m;
  return r >= 0n ? r : r + m;
}

function modPow(base, exp, m = P) {
  let res = 1n;
  let b = mod(base, m);
  let e = exp;
  while (e > 0n) {
    if (e & 1n) res = (res * b) % m;
    b = (b * b) % m;
    e >>= 1n;
  }
  return res;
}

function modInv(a, m = P) {
  let t = 0n;
  let newT = 1n;
  let r = m;
  let newR = mod(a, m);
  while (newR !== 0n) {
    const q = r / newR;
    [t, newT] = [newT, t - q * newT];
    [r, newR] = [newR, r - q * newR];
  }
  if (r !== 1n) {
    throw new DevWalletError(ErrorCode.CRYPTO_ERROR, 'modular inverse does not exist');
  }
  return mod(t, m);
}

const INFINITY = { x: 0n, y: 1n, z: 0n };
const G = { x: GX, y: GY, z: 1n };

function isInfinity(pt) {
  return pt.z === 0n;
}

function pointDouble(p) {
  if (isInfinity(p) || p.y === 0n) return INFINITY;
  const y2 = mod(p.y * p.y);
  const s = mod(4n * p.x * y2);
  const m = mod(3n * p.x * p.x);
  const x3 = mod(m * m - 2n * s);
  const y3 = mod(m * (s - x3) - 8n * y2 * y2);
  const z3 = mod(2n * p.y * p.z);
  return { x: x3, y: y3, z: z3 };
}

function pointAdd(p, q) {
  if (isInfinity(p)) return q;
  if (isInfinity(q)) return p;
  const z1z1 = mod(p.z * p.z);
  const z2z2 = mod(q.z * q.z);
  const u1 = mod(p.x * z2z2);
  const u2 = mod(q.x * z1z1);
  const s1 = mod(p.y * q.z * z2z2);
  const s2 = mod(q.y * p.z * z1z1);
  const h = mod(u2 - u1);
  const r = mod(s2 - s1);
  if (h === 0n) {
    if (r === 0n) return pointDouble(p);
    return INFINITY;
  }
  const hh = mod(h * h);
  const hhh = mod(h * hh);
  const v = mod(u1 * hh);
  const x3 = mod(r * r - hhh - 2n * v);
  const y3 = mod(r * (v - x3) - s1 * hhh);
  const z3 = mod(p.z * q.z * h);
  return { x: x3, y: y3, z: z3 };
}

function pointMul(p, k) {
  let scalar = mod(k, N);
  if (scalar === 0n || isInfinity(p)) return INFINITY;
  let acc = INFINITY;
  let addend = p;
  while (scalar > 0n) {
    if (scalar & 1n) acc = pointAdd(acc, addend);
    addend = pointDouble(addend);
    scalar >>= 1n;
  }
  return acc;
}

function toAffine(p) {
  if (isInfinity(p)) return null;
  const zInv = modInv(p.z);
  const zInv2 = mod(zInv * zInv);
  const zInv3 = mod(zInv2 * zInv);
  return { x: mod(p.x * zInv2), y: mod(p.y * zInv3) };
}

export function compressPoint(p) {
  const aff = toAffine(p);
  if (!aff) {
    throw new DevWalletError(ErrorCode.INVALID_KEY, 'identity point cannot be compressed');
  }
  const prefix = (aff.y & 1n) === 0n ? 0x02 : 0x03;
  return Buffer.concat([Buffer.from([prefix]), bigIntTo32Bytes(aff.x)]);
}

export function parsePublicKeyPoint(bytes) {
  const buf = typeof bytes === 'string' ? hexToBytes(bytes, 'publicKey') : Buffer.from(bytes);
  if (buf.length === 33 && (buf[0] === 0x02 || buf[0] === 0x03)) {
    const x = bytesToBigInt(buf.subarray(1, 33));
    if (x >= P) throw new DevWalletError(ErrorCode.INVALID_KEY, 'pubkey x out of field');
    const rhs = mod(mod(x * x) * x + 7n);
    const y = modPow(rhs, (P + 1n) >> 2n, P);
    if (mod(y * y) !== rhs) {
      throw new DevWalletError(ErrorCode.INVALID_KEY, 'public key not on secp256k1');
    }
    const isOdd = (y & 1n) === 1n;
    const wantOdd = buf[0] === 0x03;
    return { x, y: isOdd === wantOdd ? y : P - y, z: 1n };
  }
  if (buf.length === 65 && buf[0] === 0x04) {
    const x = bytesToBigInt(buf.subarray(1, 33));
    const y = bytesToBigInt(buf.subarray(33, 65));
    if (x >= P || y >= P || mod(y * y) !== mod(mod(x * x) * x + 7n)) {
      throw new DevWalletError(ErrorCode.INVALID_KEY, 'uncompressed public key not on secp256k1');
    }
    return { x, y, z: 1n };
  }
  throw new DevWalletError(ErrorCode.INVALID_KEY, 'invalid SEC1 public key');
}

export function base58CheckEncode(payload) {
  const buf = Buffer.from(payload);
  const full = Buffer.concat([buf, doubleSha256(buf).subarray(0, 4)]);
  let num = bytesToBigInt(full);
  let out = '';
  while (num > 0n) {
    out = BASE58_ALPHABET[Number(num % 58n)] + out;
    num /= 58n;
  }
  for (const b of full) {
    if (b === 0) out = '1' + out;
    else break;
  }
  return out;
}

export function base58CheckDecode(str) {
  if (typeof str !== 'string' || !str.trim()) {
    throw new DevWalletError(ErrorCode.INVALID_PARAM, 'invalid base58 string');
  }
  const s = str.trim();
  let num = 0n;
  for (const ch of s) {
    const v = BASE58_MAP.get(ch);
    if (v === undefined) {
      throw new DevWalletError(ErrorCode.INVALID_PARAM, `invalid base58 char: ${ch}`);
    }
    num = num * 58n + v;
  }
  const hex = num === 0n ? '' : num.toString(16);
  const raw = hex ? Buffer.from(hex.length % 2 ? '0' + hex : hex, 'hex') : Buffer.alloc(0);
  let leadingZeros = 0;
  for (const ch of s) {
    if (ch === '1') leadingZeros++;
    else break;
  }
  const full = Buffer.concat([Buffer.alloc(leadingZeros), raw]);
  if (full.length < 5) {
    throw new DevWalletError(ErrorCode.INVALID_PARAM, 'base58 payload too short');
  }
  const body = full.subarray(0, full.length - 4);
  const check = full.subarray(full.length - 4);
  if (!check.equals(doubleSha256(body).subarray(0, 4))) {
    throw new DevWalletError(ErrorCode.INVALID_PARAM, 'base58 checksum mismatch');
  }
  return body;
}

export function parsePrivateKey(raw) {
  if (raw instanceof Uint8Array) {
    if (raw.length !== 32) {
      throw new DevWalletError(ErrorCode.INVALID_KEY, 'private key must be 32 bytes');
    }
    const d = bytesToBigInt(raw);
    if (d <= 0n || d >= N) {
      throw new DevWalletError(ErrorCode.INVALID_KEY, 'private key out of secp256k1 range');
    }
    return Buffer.from(raw);
  }
  if (typeof raw !== 'string') {
    throw new DevWalletError(ErrorCode.INVALID_KEY, 'private key must be hex, WIF, or Uint8Array');
  }
  const trimmed = raw.trim();
  if (/^[0-9a-fA-F]{64}$/.test(trimmed)) {
    return parsePrivateKey(Buffer.from(trimmed, 'hex'));
  }
  try {
    const decoded = base58CheckDecode(trimmed);
    if ((decoded.length === 33 || (decoded.length === 34 && decoded[33] === 0x01))
      && (decoded[0] === 0x80 || decoded[0] === 0xef)) {
      return parsePrivateKey(decoded.subarray(1, 33));
    }
  } catch {
    // fall through
  }
  throw new DevWalletError(ErrorCode.INVALID_KEY, 'expected 64-hex private key or Base58Check WIF');
}

export function publicKeyFromPrivate(privBytes) {
  const d = bytesToBigInt(privBytes);
  return compressPoint(pointMul(G, d));
}

export function p2pkhAddressFromPubkey(pubkeyBytes, testnet = false) {
  const h160 = hash160(pubkeyBytes);
  return base58CheckEncode(Buffer.concat([Buffer.from([testnet ? 0x6f : 0x00]), h160]));
}

export function p2pkhLockingScriptFromPubkey(pubkeyBytes) {
  const h160 = hash160(pubkeyBytes);
  return Buffer.concat([Buffer.from([0x76, 0xa9, 0x14]), h160, Buffer.from([0x88, 0xac])]);
}

function generateK_RFC6979(privBytes, digest32) {
  const x = Buffer.from(privBytes);
  const h1 = Buffer.from(digest32);
  let v = Buffer.alloc(32, 0x01);
  let k = Buffer.alloc(32, 0x00);
  k = hmacSha256(k, Buffer.concat([v, Buffer.from([0x00]), x, h1]));
  v = hmacSha256(k, v);
  k = hmacSha256(k, Buffer.concat([v, Buffer.from([0x01]), x, h1]));
  v = hmacSha256(k, v);
  for (;;) {
    v = hmacSha256(k, v);
    const cand = bytesToBigInt(v);
    if (cand >= 1n && cand < N) return cand;
    k = hmacSha256(k, Buffer.concat([v, Buffer.from([0x00])]));
    v = hmacSha256(k, v);
  }
}

function encodeDerInt(n) {
  let hex = n.toString(16);
  if (hex.length % 2) hex = '0' + hex;
  let bytes = Buffer.from(hex, 'hex');
  if (bytes[0] & 0x80) bytes = Buffer.concat([Buffer.from([0x00]), bytes]);
  return Buffer.concat([Buffer.from([0x02, bytes.length]), bytes]);
}

export function encodeDerSignature(r, s) {
  const rEnc = encodeDerInt(r);
  const sEnc = encodeDerInt(s);
  return Buffer.concat([Buffer.from([0x30, rEnc.length + sEnc.length]), rEnc, sEnc]);
}

export function decodeDerSignature(der) {
  const buf = Buffer.from(der);
  if (buf.length < 8 || buf[0] !== 0x30 || buf[1] !== buf.length - 2) return null;
  let pos = 2;
  if (buf[pos++] !== 0x02) return null;
  const rLen = buf[pos++];
  if (rLen === 0 || pos + rLen > buf.length) return null;
  const rBytes = buf.subarray(pos, pos + rLen);
  pos += rLen;
  if (pos >= buf.length || buf[pos++] !== 0x02) return null;
  const sLen = buf[pos++];
  if (sLen === 0 || pos + sLen !== buf.length) return null;
  const sBytes = buf.subarray(pos, pos + sLen);
  const r = bytesToBigInt(rBytes);
  const s = bytesToBigInt(sBytes);
  if (r <= 0n || r >= N || s <= 0n || s >= N) return null;
  return { r, s };
}

export function signEcdsaRaw(privBytes, digest32) {
  const d = bytesToBigInt(privBytes);
  const z = mod(bytesToBigInt(digest32), N);
  const k = generateK_RFC6979(privBytes, digest32);
  const rPoint = toAffine(pointMul(G, k));
  if (!rPoint) throw new DevWalletError(ErrorCode.CRYPTO_ERROR, 'invalid nonce point');
  const r = mod(rPoint.x, N);
  if (r === 0n) throw new DevWalletError(ErrorCode.CRYPTO_ERROR, 'zero r');
  let s = mod(modInv(k, N) * (z + r * d), N);
  if (s === 0n) throw new DevWalletError(ErrorCode.CRYPTO_ERROR, 'zero s');
  if (s > HALF_N) s = N - s;
  return { r, s };
}

export function signEcdsaDer(privBytes, digest32) {
  const { r, s } = signEcdsaRaw(privBytes, digest32);
  return encodeDerSignature(r, s);
}

export function signEcdsaCompact(privBytes, messageBytes) {
  const digest = sha256(messageBytes);
  const { r, s } = signEcdsaRaw(privBytes, digest);
  return Buffer.concat([bigIntTo32Bytes(r), bigIntTo32Bytes(s)]);
}

export function verifyEcdsaDer(pubkeyBytes, digest32, derSig) {
  const parsed = decodeDerSignature(derSig);
  if (!parsed) return false;
  let Q;
  try {
    Q = parsePublicKeyPoint(pubkeyBytes);
  } catch {
    return false;
  }
  const { r } = parsed;
  const s = parsed.s > HALF_N ? N - parsed.s : parsed.s;
  const z = mod(bytesToBigInt(digest32), N);
  const sInv = modInv(s, N);
  const u1 = mod(z * sInv, N);
  const u2 = mod(r * sInv, N);
  const pt = toAffine(pointAdd(pointMul(G, u1), pointMul(Q, u2)));
  if (!pt) return false;
  return mod(pt.x, N) === r;
}

export function computeInvoiceNumber(securityLevel, protocolName, keyId) {
  if (![0, 1, 2].includes(securityLevel)) {
    throw new DevWalletError(ErrorCode.INVALID_PARAM, 'protocol security level must be 0, 1, or 2');
  }
  const name = String(protocolName || '').trim().toLowerCase();
  if (!name || name.length > 400 || name.includes('  ')) {
    throw new DevWalletError(ErrorCode.INVALID_PARAM, 'invalid protocol name');
  }
  if (typeof keyId !== 'string' || keyId.length === 0 || keyId.length > 800) {
    throw new DevWalletError(ErrorCode.INVALID_PARAM, 'keyId must be 1..800 chars');
  }
  return `${securityLevel}-${name}-${keyId}`;
}

export function encryptBrc2(symKey32, plaintext) {
  const iv = crypto.randomBytes(32);
  const cipher = crypto.createCipheriv('aes-256-gcm', symKey32, iv, { authTagLength: 16 });
  const ct = Buffer.concat([cipher.update(plaintext), cipher.final()]);
  const tag = cipher.getAuthTag();
  return Buffer.concat([iv, ct, tag]);
}

export function decryptBrc2(symKey32, payload) {
  const buf = Buffer.from(payload);
  if (buf.length < 48) {
    throw new DevWalletError(ErrorCode.CRYPTO_ERROR, 'BRC-2 ciphertext too short');
  }
  const iv = buf.subarray(0, 32);
  const tag = buf.subarray(buf.length - 16);
  const ct = buf.subarray(32, buf.length - 16);
  try {
    const decipher = crypto.createDecipheriv('aes-256-gcm', symKey32, iv, { authTagLength: 16 });
    decipher.setAuthTag(tag);
    return Buffer.concat([decipher.update(ct), decipher.final()]);
  } catch {
    throw new DevWalletError(ErrorCode.CRYPTO_ERROR, 'BRC-2 decryption failed');
  }
}

export class KeyDeriver {
  constructor(privateKey) {
    this.rootBytes = parsePrivateKey(privateKey);
    this.rootScalar = bytesToBigInt(this.rootBytes);
    this.identityKeyBytes = publicKeyFromPrivate(this.rootBytes);
    this.identityKeyHex = bytesToHex(this.identityKeyBytes);
  }

  #normalizeCounterparty(counterparty) {
    if (!counterparty || counterparty === 'self') {
      return parsePublicKeyPoint(this.identityKeyBytes);
    }
    if (counterparty === 'anyone') {
      return G;
    }
    return parsePublicKeyPoint(counterparty);
  }

  #brc42Tweak(cpPt, invoiceNumber) {
    const shared = compressPoint(pointMul(cpPt, this.rootScalar));
    const mac = hmacSha256(shared, Buffer.from(invoiceNumber, 'utf8'));
    return mod(bytesToBigInt(mac), N);
  }

  derivePrivateKey(protocol, keyId, counterparty = 'self') {
    const invoice = computeInvoiceNumber(protocol[0], protocol[1], keyId);
    const cpPt = this.#normalizeCounterparty(counterparty);
    const tweak = this.#brc42Tweak(cpPt, invoice);
    const child = mod(this.rootScalar + tweak, N);
    if (child === 0n) throw new DevWalletError(ErrorCode.CRYPTO_ERROR, 'zero child scalar');
    return bigIntTo32Bytes(child);
  }

  derivePublicKey(protocol, keyId, counterparty = 'self', forSelf = false) {
    const invoice = computeInvoiceNumber(protocol[0], protocol[1], keyId);
    const cpPt = this.#normalizeCounterparty(counterparty);
    const tweak = this.#brc42Tweak(cpPt, invoice);
    if (forSelf) {
      const child = mod(this.rootScalar + tweak, N);
      if (child === 0n) throw new DevWalletError(ErrorCode.CRYPTO_ERROR, 'zero child scalar');
      return compressPoint(pointMul(G, child));
    }
    return compressPoint(pointAdd(cpPt, pointMul(G, tweak)));
  }

  deriveSymmetricKey(protocol, keyId, counterparty = 'self') {
    const pub = parsePublicKeyPoint(this.derivePublicKey(protocol, keyId, counterparty, false));
    const priv = bytesToBigInt(this.derivePrivateKey(protocol, keyId, counterparty));
    const shared = compressPoint(pointMul(pub, priv));
    return shared.subarray(1, 33);
  }

  encrypt(protocol, keyId, counterparty, plaintext) {
    const sym = this.deriveSymmetricKey(protocol, keyId, counterparty);
    return encryptBrc2(sym, Buffer.from(plaintext));
  }

  decrypt(protocol, keyId, counterparty, ciphertext) {
    const sym = this.deriveSymmetricKey(protocol, keyId, counterparty);
    return decryptBrc2(sym, ciphertext);
  }

  createSignature(protocol, keyId, counterparty, data) {
    const digest = sha256(Buffer.from(data));
    const priv = this.derivePrivateKey(protocol, keyId, counterparty);
    return signEcdsaDer(priv, digest);
  }

  verifySignature(protocol, keyId, counterparty, forSelf, data, derSig) {
    const digest = sha256(Buffer.from(data));
    const pub = this.derivePublicKey(protocol, keyId, counterparty, forSelf);
    return verifyEcdsaDer(pub, digest, derSig);
  }
}

export function buildBrc29SettlementUri({
  payeeIdentityKey,
  senderIdentityKey,
  txid,
  derivationPrefix,
  derivationSuffix,
  outputIndex = 0,
  satoshis,
}) {
  const payee = String(payeeIdentityKey || '').trim().toLowerCase();
  const sender = String(senderIdentityKey || '').trim().toLowerCase();
  const normTxid = String(txid || '').trim().toLowerCase();
  parsePublicKeyPoint(payee);
  parsePublicKeyPoint(sender);
  if (!/^[0-9a-f]{64}$/.test(normTxid)) {
    throw new DevWalletError(ErrorCode.INVALID_PARAM, 'invalid txid for brc29 URI');
  }
  const dp = String(derivationPrefix || '').trim();
  const ds = String(derivationSuffix || '').trim();
  if (!dp || !ds) {
    throw new DevWalletError(ErrorCode.INVALID_PARAM, 'missing BRC-29 derivationPrefix/derivationSuffix');
  }
  let uri = `brc29:${payee}?txid=${normTxid}&dp=${encodeURIComponent(dp)}&ds=${encodeURIComponent(ds)}&sender=${sender}&vout=${outputIndex}`;
  if (Number.isInteger(satoshis) && satoshis > 0) {
    uri += `&sats=${satoshis}`;
  }
  return uri;
}
