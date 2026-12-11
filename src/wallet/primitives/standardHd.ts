/**
 * Standard pre-2016 multi-chain key derivation (BIP-32/44/84 + SLIP-0010 Ed25519)
 * and 2013/2014 Ephemeral Stealth Addresses (CryptoNote / Peter Todd Stealth)
 * for non-BSV chains (BTC, LTC, BCH, DOGE, Arc USDC, Solana).
 *
 * Pure MIT @noble/secp256k1 + @noble/hashes (zero external BSV SDK, zero BRC-42/BRC-2).
 * Wire-identical to Rust `native-desktop/crates/handcash-primitives/src/standard_hd.rs`.
 */
import { CURVE, etc, getPublicKey, getSharedSecret, Point } from '@noble/secp256k1'
import { hmac } from '@noble/hashes/hmac.js'
import { sha256, sha512 } from '@noble/hashes/sha2.js'
import { concatBytes } from '@noble/hashes/utils.js'
import { decodeHex, encodeHex } from '../../meridian/encoding'
import { CoinPrivateKey, type KeyMaterial } from './coinCrypto'

export type StandardCoin = 'btc' | 'ltc' | 'bch' | 'doge' | 'arc-usd' | 'sol'

const HARDENED_OFFSET = 0x80000000
const UTF8 = new TextEncoder()
const BITCOIN_SEED_KEY = UTF8.encode('Bitcoin seed')
const SLIP0010_ED25519_KEY = UTF8.encode('ed25519 seed')
const ACCOUNT_ROOT_HD_SEED_DOMAIN = UTF8.encode('handcash-standard-hd-account-seed-v1')
const STEALTH_TWEAK_DOMAIN = UTF8.encode('handcash-ephemeral-stealth-v1:')

const modN = (n: bigint): bigint => ((n % CURVE.n) + CURVE.n) % CURVE.n

function be32(value: number): Uint8Array {
  const out = new Uint8Array(4)
  out[0] = (value >>> 24) & 0xff
  out[1] = (value >>> 16) & 0xff
  out[2] = (value >>> 8) & 0xff
  out[3] = value & 0xff
  return out
}

function scalarToBytes32(value: bigint): Uint8Array {
  return decodeHex(value.toString(16).padStart(64, '0'))
}

export function bipPurposeFor(coin: StandardCoin): number {
  return coin === 'btc' || coin === 'ltc' ? 84 : 44
}

export function coinTypeFor(coin: StandardCoin): number {
  switch (coin) {
    case 'btc': return 0
    case 'ltc': return 2
    case 'doge': return 3
    case 'arc-usd': return 60
    case 'bch': return 145
    case 'sol': return 501
  }
}

export function supportsStealth(coin: StandardCoin): boolean {
  return coin === 'btc' || coin === 'ltc' || coin === 'bch' || coin === 'doge'
}

/** Deterministic 64-byte HD seed from an isolated per-account 32-byte root key. */
export function standardSeedFromAccountRoot(accountRoot: KeyMaterial): Uint8Array {
  const root = decodeHex(new CoinPrivateKey(accountRoot.toHex()).toHex())
  return hmac(sha512, ACCOUNT_ROOT_HD_SEED_DOMAIN, root)
}

// ── BIP-32 secp256k1 HD Node ─────────────────────────────────────────────────

export class Bip32Node {
  constructor(
    readonly key: Uint8Array,
    readonly chainCode: Uint8Array,
  ) {
    if (key.length !== 32 || chainCode.length !== 32) throw new Error('Invalid BIP-32 node')
    const n = etc.bytesToNumberBE(key)
    if (n === 0n || n >= CURVE.n) throw new Error('Invalid BIP-32 private key')
  }

  static fromSeed(seed: Uint8Array): Bip32Node {
    const out = hmac(sha512, BITCOIN_SEED_KEY, seed)
    return new Bip32Node(out.slice(0, 32), out.slice(32, 64))
  }

  deriveChild(index: number): Bip32Node {
    const idx = index >>> 0
    const data = idx >= HARDENED_OFFSET
      ? concatBytes(Uint8Array.of(0), this.key, be32(idx))
      : concatBytes(getPublicKey(this.key, true), be32(idx))
    const out = hmac(sha512, this.chainCode, data)
    const tweak = etc.bytesToNumberBE(out.slice(0, 32))
    if (tweak >= CURVE.n) throw new Error('Invalid BIP-32 child tweak')
    const child = modN(etc.bytesToNumberBE(this.key) + tweak)
    if (child === 0n) throw new Error('Invalid BIP-32 child key')
    return new Bip32Node(scalarToBytes32(child), out.slice(32, 64))
  }

  privateKey(): CoinPrivateKey {
    return new CoinPrivateKey(encodeHex(this.key))
  }
}

/**
 * Derive a standard BIP-44/84 secp256k1 private key from a 64-byte master seed.
 * - BTC: m/84'/0'/account'/change/index
 * - LTC: m/84'/2'/account'/change/index
 * - BCH: m/44'/145'/account'/change/index
 * - DOGE: m/44'/3'/account'/change/index
 * - Arc USDC (EVM): m/44'/60'/account'/0/index
 */
export function deriveStandardSecp256k1Key(
  seed: Uint8Array,
  coin: Exclude<StandardCoin, 'sol'>,
  account = 0,
  change = 0,
  index = 0,
): CoinPrivateKey {
  if (account < 0 || account >= HARDENED_OFFSET || change < 0 || change >= HARDENED_OFFSET || index < 0 || index >= HARDENED_OFFSET) {
    throw new Error('BIP-32 index out of range')
  }
  const effectiveChange = coin === 'arc-usd' ? 0 : change
  const master = Bip32Node.fromSeed(seed)
  return master
    .deriveChild((bipPurposeFor(coin) | HARDENED_OFFSET) >>> 0)
    .deriveChild((coinTypeFor(coin) | HARDENED_OFFSET) >>> 0)
    .deriveChild((account | HARDENED_OFFSET) >>> 0)
    .deriveChild(effectiveChange)
    .deriveChild(index)
    .privateKey()
}

/** Derive a standard BIP-44/84 secp256k1 key from an isolated per-account root key (account = 0). */
export function deriveStandardSecp256k1KeyFromAccountRoot(
  accountRoot: KeyMaterial,
  coin: Exclude<StandardCoin, 'sol'>,
  change = 0,
  index = 0,
): CoinPrivateKey {
  return deriveStandardSecp256k1Key(standardSeedFromAccountRoot(accountRoot), coin, 0, change, index)
}

// ── SLIP-0010 Ed25519 HD Node (Solana m/44'/501'/account'/index') ────────────

export class Slip0010Node {
  constructor(
    readonly key: Uint8Array,
    readonly chainCode: Uint8Array,
  ) {
    if (key.length !== 32 || chainCode.length !== 32) throw new Error('Invalid SLIP-0010 node')
  }

  static fromSeed(seed: Uint8Array): Slip0010Node {
    const out = hmac(sha512, SLIP0010_ED25519_KEY, seed)
    return new Slip0010Node(out.slice(0, 32), out.slice(32, 64))
  }

  deriveHardenedChild(rawIndex: number): Slip0010Node {
    if (!Number.isInteger(rawIndex) || rawIndex < 0 || rawIndex >= HARDENED_OFFSET) {
      throw new Error(`SLIP-0010 child index out of range: ${rawIndex}`)
    }
    const idx = (rawIndex | HARDENED_OFFSET) >>> 0
    const data = concatBytes(Uint8Array.of(0), this.key, be32(idx))
    const out = hmac(sha512, this.chainCode, data)
    return new Slip0010Node(out.slice(0, 32), out.slice(32, 64))
  }

  derivePath(path: string): Slip0010Node {
    const trimmed = path.trim()
    if (!trimmed || trimmed === 'm' || trimmed === 'M') return this
    let node: Slip0010Node = this
    for (const seg of trimmed.split('/')) {
      if (!seg || seg === 'm' || seg === 'M') continue
      const last = seg[seg.length - 1]
      if (last !== String.fromCharCode(39) && last !== 'h' && last !== 'H') {
        throw new Error(`SLIP-0010 Ed25519 requires hardened path segments (got '${seg}')`)
      }
      const raw = Number(seg.slice(0, -1))
      if (!Number.isInteger(raw) || raw < 0 || raw >= HARDENED_OFFSET) {
        throw new Error(`Invalid SLIP-0010 path segment '${seg}'`)
      }
      node = node.deriveHardenedChild(raw)
    }
    return node
  }
}

export function deriveSolanaEd25519Seed(seed: Uint8Array, account = 0, index = 0): Uint8Array {
  return Slip0010Node.fromSeed(seed)
    .deriveHardenedChild(44)
    .deriveHardenedChild(501)
    .deriveHardenedChild(account)
    .deriveHardenedChild(index)
    .key.slice()
}

export function deriveSolanaEd25519SeedFromAccountRoot(accountRoot: KeyMaterial, index = 0): Uint8Array {
  return deriveSolanaEd25519Seed(standardSeedFromAccountRoot(accountRoot), 0, index)
}

// ── 2013/2014 Ephemeral Stealth Addresses (CryptoNote / Peter Todd Stealth) ──

export type StealthMetaAddress = {
  scanPubHex: string
  spendPubHex: string
}

export type StealthKeyPair = {
  scanPriv: CoinPrivateKey
  spendPriv: CoinPrivateKey
}

export type StealthOutput = {
  oneTimePub: Uint8Array
  ephemeralPub: Uint8Array
}

function stealthTweakScalar(sharedCompressed: Uint8Array): bigint {
  const digest = sha256(concatBytes(STEALTH_TWEAK_DOMAIN, sharedCompressed))
  const s = modN(etc.bytesToNumberBE(digest))
  if (s === 0n) throw new Error('Stealth tweak reduced to zero')
  return s
}

function randomSecp256k1Key(): CoinPrivateKey {
  for (let i = 0; i < 64; i++) {
    const bytes = crypto.getRandomValues(new Uint8Array(32))
    const n = etc.bytesToNumberBE(bytes)
    if (n > 0n && n < CURVE.n) return new CoinPrivateKey(encodeHex(bytes))
  }
  throw new Error('Could not generate random ephemeral stealth key')
}

/** Derive stealth scan/spend keys under m/purpose'/coin'/account'/2'/0' and .../2'/1'. */
export function deriveStealthKeys(seed: Uint8Array, coin: StandardCoin, account = 0): StealthKeyPair {
  if (!supportsStealth(coin)) throw new Error(`${coin} does not use secp256k1 UTXO stealth addresses`)
  if (account < 0 || account >= HARDENED_OFFSET) throw new Error('BIP-32 account out of range')
  const branch = Bip32Node.fromSeed(seed)
    .deriveChild((bipPurposeFor(coin) | HARDENED_OFFSET) >>> 0)
    .deriveChild((coinTypeFor(coin) | HARDENED_OFFSET) >>> 0)
    .deriveChild((account | HARDENED_OFFSET) >>> 0)
    .deriveChild((2 | HARDENED_OFFSET) >>> 0)
  return {
    scanPriv: branch.deriveChild((0 | HARDENED_OFFSET) >>> 0).privateKey(),
    spendPriv: branch.deriveChild((1 | HARDENED_OFFSET) >>> 0).privateKey(),
  }
}

export function deriveStealthKeysFromAccountRoot(accountRoot: KeyMaterial, coin: StandardCoin): StealthKeyPair {
  return deriveStealthKeys(standardSeedFromAccountRoot(accountRoot), coin, 0)
}

export function stealthMetaAddressOf(kp: StealthKeyPair): StealthMetaAddress {
  return {
    scanPubHex: kp.scanPriv.toPublicKey().toString(),
    spendPubHex: kp.spendPriv.toPublicKey().toString(),
  }
}

export function deriveStealthOutput(meta: StealthMetaAddress, ephemeralSecret?: KeyMaterial): StealthOutput {
  const r = ephemeralSecret ? new CoinPrivateKey(ephemeralSecret.toHex()) : randomSecp256k1Key()
  const scanPt = Point.fromHex(meta.scanPubHex.trim())
  const spendPt = Point.fromHex(meta.spendPubHex.trim())
  const shared = getSharedSecret(r.toHex(), encodeHex(scanPt.toRawBytes(true)), true)
  const tweak = stealthTweakScalar(shared)
  const oneTimePub = spendPt.add(Point.BASE.multiply(tweak)).toRawBytes(true)
  const ephemeralPub = getPublicKey(r.toHex(), true)
  return { oneTimePub, ephemeralPub }
}

export function recoverStealthPrivateKey(
  kp: StealthKeyPair,
  ephemeralPubHex: string,
  expectedOneTimePub?: Uint8Array,
): CoinPrivateKey {
  const rPt = Point.fromHex(ephemeralPubHex.trim())
  const shared = getSharedSecret(kp.scanPriv.toHex(), encodeHex(rPt.toRawBytes(true)), true)
  const tweak = stealthTweakScalar(shared)
  const child = modN(BigInt('0x' + kp.spendPriv.toHex()) + tweak)
  if (child === 0n) throw new Error('Recovered zero stealth spending scalar')
  const priv = new CoinPrivateKey(child.toString(16).padStart(64, '0'))
  if (expectedOneTimePub) {
    const actual = getPublicKey(priv.toHex(), true)
    if (encodeHex(actual) !== encodeHex(expectedOneTimePub)) {
      throw new Error('Recovered stealth key does not match expected one-time pubkey')
    }
  }
  return priv
}
