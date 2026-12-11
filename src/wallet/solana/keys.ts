/**
 * Privacy-first per-account Solana Ed25519 key derivation.
 *
 * Primary derivation uses standard SLIP-0010 Ed25519 (`m/44'/501'/0'/index'`)
 * over `standardSeedFromAccountRoot` (zero BRC-42, wire-identical to Rust `solana.rs`).
 * Legacy BRC-42 derivation (`[2, 'solana']` / `'1'`) is retained strictly for
 * read-only recovery and sweeping of pre-migration beta funds.
 */
import { hmac } from '@noble/hashes/hmac.js'
import { sha512 } from '@noble/hashes/sha2.js'
import { decodeHex } from '../../meridian/encoding'
import { deriveCoinPrivateKey, type KeyMaterial } from '../primitives/coinCrypto'
import { deriveSolanaEd25519SeedFromAccountRoot } from '../primitives/standardHd'
import { encodeBase58 } from './base58'
import { ed25519PublicKey } from './ed25519'

export const SOLANA_KEY_PROTOCOL: readonly [2, string] = [2, 'solana']
export const SOLANA_KEY_ID = '1'
const ED25519_DOMAIN = new TextEncoder().encode('handcash-solana-ed25519-v1')

export type SolanaKeypair = {
  seed: Uint8Array
  publicKey: Uint8Array
  address: string
}

export function deriveSolanaSeed(root: KeyMaterial, index = 0): Uint8Array {
  return deriveSolanaEd25519SeedFromAccountRoot(root, index)
}

export function solanaKeypairFromRoot(root: KeyMaterial, index = 0): SolanaKeypair {
  const seed = deriveSolanaSeed(root, index)
  const publicKey = ed25519PublicKey(seed)
  return { seed, publicKey, address: encodeBase58(publicKey) }
}

/** Read-only legacy BRC-42 Solana seed for sweeping pre-migration funds. */
export function deriveLegacyBrc42SolanaSeed(root: KeyMaterial): Uint8Array {
  const derived = deriveCoinPrivateKey(root, SOLANA_KEY_PROTOCOL, SOLANA_KEY_ID)
  const digest = hmac(sha512, ED25519_DOMAIN, decodeHex(derived.toHex()))
  return digest.slice(0, 32)
}

/** Read-only legacy BRC-42 Solana keypair for sweeping pre-migration funds. */
export function legacyBrc42SolanaKeypairFromRoot(root: KeyMaterial): SolanaKeypair {
  const seed = deriveLegacyBrc42SolanaSeed(root)
  const publicKey = ed25519PublicKey(seed)
  return { seed, publicKey, address: encodeBase58(publicKey) }
}
