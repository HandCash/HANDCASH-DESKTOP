import { describe, expect, it } from 'vitest'
import { PrivateKey } from '@bsv/sdk'
import {
  buildPeerPayUri,
  parsePeerPayUri,
  tryParsePeerPayUri,
} from './peerPayUri'
import { decideWalletDeepLink } from './deepLink'

const identityKey = PrivateKey.fromRandom().toPublicKey().toString().toLowerCase()

describe('peerPayUri', () => {
  it('accepts safe-integer satoshi amounts including MAX_SAFE_INTEGER', () => {
    expect(parsePeerPayUri(`peerpay:${identityKey}?sats=2500`)).toEqual({
      identityKey,
      sats: 2500,
    })
    expect(
      parsePeerPayUri(`peerpay:${identityKey}?sats=${Number.MAX_SAFE_INTEGER}`),
    ).toEqual({
      identityKey,
      sats: Number.MAX_SAFE_INTEGER,
    })
    expect(parsePeerPayUri(`peerpay:${identityKey}?sats=0`)).toEqual({
      identityKey,
      sats: null,
    })
  })

  it('rejects satoshi amounts above Number.MAX_SAFE_INTEGER', () => {
    for (const overflow of ['9007199254740992', '9999999999999999999999']) {
      const uri = `peerpay:${identityKey}?sats=${overflow}`
      expect(() => parsePeerPayUri(uri)).toThrow(/safe integer/i)
      expect(tryParsePeerPayUri(uri)).toBeNull()
      expect(decideWalletDeepLink(uri)).toEqual({
        kind: 'refuse',
        reason: 'malformed-peerpay',
        message: 'PeerPay link is not a valid identity key request',
      })
    }
  })

  it('omits unsafe-integer satoshi amounts when building a PeerPay URI', () => {
    expect(buildPeerPayUri(identityKey, 500)).toBe(`peerpay:${identityKey}?sats=500`)
    expect(buildPeerPayUri(identityKey, Number.MAX_SAFE_INTEGER + 2)).toBe(
      `peerpay:${identityKey}`,
    )
    expect(buildPeerPayUri(identityKey, 1e20)).toBe(`peerpay:${identityKey}`)
  })
})
