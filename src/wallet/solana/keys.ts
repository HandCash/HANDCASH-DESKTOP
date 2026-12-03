/**
 * Privacy-first per-account Solana Ed25519 key derivation.
 *
 * Each vault account derives its own isolated 32-byte Ed25519 seed from its
 * account `rootKeyHex` via domain-separated HMAC-SHA512 over the BRC-42
 * coin key `[2, 'solana']` / `'1'`. Works for all vault types and accounts,
 * never retains or exposes the mnemonic, and keeps accounts unlinkable.
 */
import { hmac } from '@noble/hashes/hmac.js'
import { sha512 } from '@noble/hashes/sha2.js'
import { decodeHex } from '../../meridian/encoding'
import { deriveCoinPrivateKey, type KeyMaterial } from '../primitives/coinCrypto'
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

export function deriveSolanaSeed(root: KeyMaterial): Uint8Array {
  const derived = deriveCoinPrivateKey(root, SOLANA_KEY_PROTOCOL, SOLANA_KEY_ID)
  const digest = hmac(sha512, ED25519_DOMAIN, decodeHex(derived.toHex()))
  return digest.slice(0, 32)
}

export function solanaKeypairFromRoot(root: KeyMaterial): SolanaKeypair {
  const seed = deriveSolanaSeed(root)
  const publicKey = ed25519PublicKey(seed)
  return { seed, publicKey, address: encodeBase58(publicKey) }
}
