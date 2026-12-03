import { describe, expect, it } from 'vitest'
import { decodeHex, encodeHex } from '../../meridian/encoding'
import { CoinPrivateKey } from '../primitives/coinCrypto'
import { decodeBase58, encodeBase58, isSolanaAddress } from './base58'
import { ed25519PublicKey, ed25519Sign, ed25519Verify, isOnEd25519Curve } from './ed25519'
import { deriveSolanaSeed, solanaKeypairFromRoot } from './keys'

describe('Ed25519 RFC 8032 vectors', () => {
  // RFC 8032 Section 7.1 TEST 1 (empty message)
  it('matches RFC 8032 Test 1', () => {
    const seed = decodeHex('9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60')
    const expectedPub = 'd75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a'
    const expectedSig =
      'e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155' +
      '5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b'
    const msg = new Uint8Array(0)
    const pub = ed25519PublicKey(seed)
    expect(encodeHex(pub)).toBe(expectedPub)
    expect(isOnEd25519Curve(pub)).toBe(true)
    const sig = ed25519Sign(msg, seed)
    expect(encodeHex(sig)).toBe(expectedSig)
    expect(ed25519Verify(sig, msg, pub)).toBe(true)
    // Mutating message or signature fails verification
    expect(ed25519Verify(sig, Uint8Array.of(0), pub)).toBe(false)
    const badSig = sig.slice()
    badSig[0]! ^= 1
    expect(ed25519Verify(badSig, msg, pub)).toBe(false)
  })

  // RFC 8032 Section 7.1 TEST 2 (1-byte message 0x72)
  it('matches RFC 8032 Test 2', () => {
    const seed = decodeHex('4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb')
    const expectedPub = '3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c'
    const expectedSig =
      '92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da' +
      '085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00'
    const msg = Uint8Array.of(0x72)
    const pub = ed25519PublicKey(seed)
    expect(encodeHex(pub)).toBe(expectedPub)
    const sig = ed25519Sign(msg, seed)
    expect(encodeHex(sig)).toBe(expectedSig)
    expect(ed25519Verify(sig, msg, pub)).toBe(true)
  })

  // RFC 8032 Section 7.1 TEST 3 (2-byte message 0xaf82)
  it('matches RFC 8032 Test 3', () => {
    const seed = decodeHex('c5aa8df43f9f837bedb7442f31dcb7b166d38535076f094b85ce3a2e0b4458f7')
    const expectedPub = 'fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025'
    const expectedSig =
      '6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac' +
      '18ff9b538d16f290ae67f760984dc6594a7c15e9716ed28dc027beceea1ec40a'
    const msg = decodeHex('af82')
    const pub = ed25519PublicKey(seed)
    expect(encodeHex(pub)).toBe(expectedPub)
    const sig = ed25519Sign(msg, seed)
    expect(encodeHex(sig)).toBe(expectedSig)
    expect(ed25519Verify(sig, msg, pub)).toBe(true)
  })
})

describe('Solana Base58 and per-account key derivation', () => {
  it('round-trips Base58 including leading zero bytes', () => {
    const zero32 = new Uint8Array(32)
    expect(encodeBase58(zero32)).toBe('1'.repeat(32))
    expect(decodeBase58('1'.repeat(32))).toEqual(zero32)
    expect(isSolanaAddress('11111111111111111111111111111111')).toBe(true)
    expect(isSolanaAddress('EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v')).toBe(true)
    expect(isSolanaAddress('0x0000000000000000000000000000000000000000')).toBe(false)
    expect(isSolanaAddress('short')).toBe(false)
  })

  it('derives deterministic, account-isolated Ed25519 keypairs from rootKeyHex', () => {
    const rootA = CoinPrivateKey.fromHex('11'.repeat(32))
    const rootB = CoinPrivateKey.fromHex('22'.repeat(32))
    const kpA1 = solanaKeypairFromRoot(rootA)
    const kpA2 = solanaKeypairFromRoot(rootA)
    const kpB = solanaKeypairFromRoot(rootB)
    expect(kpA1.address).toBe(kpA2.address)
    expect(encodeHex(deriveSolanaSeed(rootA))).toBe(encodeHex(kpA1.seed))
    expect(kpA1.address).not.toBe(kpB.address)
    expect(isSolanaAddress(kpA1.address)).toBe(true)
    expect(isOnEd25519Curve(kpA1.publicKey)).toBe(true)
  })
})
