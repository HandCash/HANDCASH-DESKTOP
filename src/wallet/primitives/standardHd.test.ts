import { describe, expect, it } from 'vitest'
import { pbkdf2 } from '@noble/hashes/pbkdf2.js'
import { sha512 } from '@noble/hashes/sha2.js'
import { decodeHex, encodeHex } from '../../meridian/encoding'
import { CoinPrivateKey } from './coinCrypto'
import {
  deriveSolanaEd25519Seed,
  deriveSolanaEd25519SeedFromAccountRoot,
  deriveStandardSecp256k1Key,
  deriveStandardSecp256k1KeyFromAccountRoot,
  deriveStealthKeysFromAccountRoot,
  deriveStealthOutput,
  recoverStealthPrivateKey,
  Slip0010Node,
  stealthMetaAddressOf,
} from './standardHd'

describe('standardHd (BIP-32/44/84, SLIP-0010, Ephemeral Stealth)', () => {
  it('matches official SLIP-0010 Ed25519 Test Vector 1', () => {
    const seed = decodeHex('000102030405060708090a0b0c0d0e0f')
    const m = Slip0010Node.fromSeed(seed)
    expect(encodeHex(m.key)).toBe('2b4be7f19ee27bbf30c667b642d5f4aa69fd169872f8fc3059c08ebae2eb19e7')
    expect(encodeHex(m.chainCode)).toBe('90046a93de5380a72b5e45010748567d5ea02bbf6522f979e05c0d8d8ca9fffb')

    const m0h = m.derivePath("m/0'")
    expect(encodeHex(m0h.key)).toBe('68e0fe46dfb67e368c75379acec591dad19df3cde26e63b93a8e704f1dade7a3')
    expect(encodeHex(m0h.chainCode)).toBe('8b59aa11380b624e81507a27fedda59fea6d0b779a778918a2fd3590e16e9c69')

    const m0h1h2h = m.derivePath("m/0'/1'/2'")
    expect(encodeHex(m0h1h2h.key)).toBe('92a5b23c0b8a99e37d07df3fb9966917f5d06e02ddbd909c7e184371463e9fc9')
    expect(encodeHex(m0h1h2h.chainCode)).toBe('2e69929e00b5ab250f49c3fb1c12f252de4fed2c1db88387094a0f8c4c9ccd6c')

    expect(() => m.derivePath("m/44'/501'/0/0'")).toThrow()
  })

  it('matches official BIP-84 BTC test vector', () => {
    const phrase = 'abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about'
    const seed = pbkdf2(sha512, new TextEncoder().encode(phrase), new TextEncoder().encode('mnemonic'), { c: 2048, dkLen: 64 })
    const k0 = deriveStandardSecp256k1Key(seed, 'btc', 0, 0, 0)
    const k1 = deriveStandardSecp256k1Key(seed, 'btc', 0, 0, 1)
    const c0 = deriveStandardSecp256k1Key(seed, 'btc', 0, 1, 0)
    expect(k0.toPublicKey().toString()).toBe('0330d54fd0dd420a6e5f8d3624f5f3482cae350f79d5f0753bf5beef9c2d91af3c')
    expect(k1.toPublicKey().toString()).toBe('03e775fd51f0dfb8cd865d9ff1cca2a158cf651fe997fdc9fee9c1d3b5e995ea77')
    expect(c0.toPublicKey().toString()).toBe('03025324888e429ab8e3dbaf1f7802648b9cd01e9b418485c5fa4c1b9b5700e1a6')
  })

  it('derives distinct standard keys per coin and arc-usd ignores change', () => {
    const root = CoinPrivateKey.fromHex('22'.repeat(32))
    const btc = deriveStandardSecp256k1KeyFromAccountRoot(root, 'btc', 0, 0)
    const ltc = deriveStandardSecp256k1KeyFromAccountRoot(root, 'ltc', 0, 0)
    const bch = deriveStandardSecp256k1KeyFromAccountRoot(root, 'bch', 0, 0)
    const doge = deriveStandardSecp256k1KeyFromAccountRoot(root, 'doge', 0, 0)
    const arc0 = deriveStandardSecp256k1KeyFromAccountRoot(root, 'arc-usd', 0, 0)
    const arc1 = deriveStandardSecp256k1KeyFromAccountRoot(root, 'arc-usd', 1, 0)
    const sol = deriveSolanaEd25519SeedFromAccountRoot(root, 0)
    expect(new Set([btc.toHex(), ltc.toHex(), bch.toHex(), doge.toHex(), arc0.toHex(), encodeHex(sol)]).size).toBe(6)
    expect(arc0.toHex()).toBe(arc1.toHex())
    expect(encodeHex(deriveSolanaEd25519Seed(decodeHex('000102030405060708090a0b0c0d0e0f'), 0, 0))).toHaveLength(64)
  })

  it('round-trips 2013/2014 Ephemeral Stealth and fails closed on wrong receiver or mismatch', () => {
    const receiverRoot = CoinPrivateKey.fromHex('33'.repeat(32))
    const otherRoot = CoinPrivateKey.fromHex('44'.repeat(32))
    const receiver = deriveStealthKeysFromAccountRoot(receiverRoot, 'ltc')
    const other = deriveStealthKeysFromAccountRoot(otherRoot, 'ltc')
    const meta = stealthMetaAddressOf(receiver)

    const out1 = deriveStealthOutput(meta)
    const out2 = deriveStealthOutput(meta)
    expect(encodeHex(out1.oneTimePub)).not.toBe(encodeHex(out2.oneTimePub))
    expect(encodeHex(out1.ephemeralPub)).not.toBe(encodeHex(out2.ephemeralPub))

    const recovered = recoverStealthPrivateKey(receiver, encodeHex(out1.ephemeralPub), out1.oneTimePub)
    expect(recovered.toPublicKey().toString()).toBe(encodeHex(out1.oneTimePub))

    expect(() => recoverStealthPrivateKey(other, encodeHex(out1.ephemeralPub), out1.oneTimePub)).toThrow()
    expect(() => recoverStealthPrivateKey(receiver, encodeHex(out1.ephemeralPub), out2.oneTimePub)).toThrow()
  })
})
