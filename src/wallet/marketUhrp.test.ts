import {
  Beef,
  Hash,
  LockingScript,
  MerklePath,
  P2PKH,
  PrivateKey,
  ProtoWallet,
  PushDrop,
  StorageUtils,
  Transaction,
  UnlockingScript,
  Utils,
} from '@bsv/sdk'
import { afterEach, describe, expect, it } from 'vitest'
import {
  deriveMarketFeeAddress,
  encodeMarketOffer,
  hashMarketProvenance,
  MARKET_MAX_PROVENANCE_JSON_BYTES,
} from './marketOverlayProtocol'
import {
  calculateMarketSettlement,
  verifyMarketListingProvenance,
  type MarketListingAdvert,
} from './marketListing'
import {
  MARKET_FEE_BASIS_POINTS,
  MARKET_FEE_IDENTITY_KEY,
} from './walletConfig'
import {
  fetchMarketListingMedia,
  fetchMarketListingProvenance,
  resolveMarketListingProvenance,
} from './marketUhrp'
import { setNetworkDisabled } from './networkPrefs'
import type { ProvenanceV2 } from './oneSatProvenance'
import { sha256HexOfBytes, uhrpUrlFromSha256Hex } from './uhrpClient'

const OWNER = PrivateKey.fromHex('55'.repeat(32))
const HOST_KEY = PrivateKey.fromHex('66'.repeat(32))
const NOW_MS = Date.parse('2026-12-12T12:00:00.000Z')
const NOW_SEC = Math.floor(NOW_MS / 1000)

function buildProvenanceFixture(): { provenance: ProvenanceV2; canonicalBytes: Uint8Array; hash: string; size: number } {
  const addr = OWNER.toAddress('mainnet')
  const inscription = '0063036f7264510a746578742f706c61696e0004686f6c6d68'
  const origin = new Transaction()
  origin.addOutput({
    satoshis: 1,
    lockingScript: LockingScript.fromHex(new P2PKH().lock(addr).toHex() + inscription),
  })
  const tip = new Transaction()
  tip.addInput({
    sourceTransaction: origin,
    sourceOutputIndex: 0,
    unlockingScript: new UnlockingScript(),
  })
  tip.addOutput({ satoshis: 1, lockingScript: new P2PKH().lock(addr) })

  const beef = new Beef()
  beef.mergeTransaction(origin)
  beef.mergeTransaction(tip)
  beef.mergeBump(new MerklePath(800_000, [[{ offset: 0, hash: origin.id('hex'), txid: true }]]))

  const path = [`${tip.id('hex')}_0`, `${origin.id('hex')}_0`]
  const provenance: ProvenanceV2 = {
    v: 2,
    origin: path[1]!,
    tip: path[0]!,
    path,
    beefB64: Utils.toBase64(beef.toBinary()),
  }
  const digest = hashMarketProvenance(provenance)
  return {
    provenance,
    canonicalBytes: new TextEncoder().encode(digest.json),
    hash: digest.hash,
    size: digest.size,
  }
}

async function makeSignedAd(bytes: Uint8Array, url: string) {
  const wallet = new ProtoWallet(HOST_KEY)
  const lockingScript = await new PushDrop(wallet).lock(
    [
      HOST_KEY.toPublicKey().toDER() as number[],
      Hash.sha256(Array.from(bytes)),
      Utils.toArray(url, 'utf8'),
      new Utils.Writer().writeVarIntNum(NOW_SEC + 3600).toArray(),
      new Utils.Writer().writeVarIntNum(bytes.byteLength).toArray(),
    ],
    [2, 'uhrp advertisement'],
    '1',
    'anyone',
    true,
    true,
    'before',
  )
  const tx = new Transaction()
  tx.addOutput({ satoshis: 1, lockingScript })
  const beef = new Beef()
  beef.mergeTransaction(tx)
  return { beef: beef.toBinary(), outputIndex: 0, txid: tx.id('hex') }
}

afterEach(() => {
  setNetworkDisabled(false)
})

describe('marketUhrp (BRC-26 UHRP marketplace proof & media fetching)', () => {
  it('fetches BRC-150 provenance from ls_uhrp with multi-host fallback and strict SHA-256 verification before direct URLs', async () => {
    const fixture = buildProvenanceFixture()
    const badAd = await makeSignedAd(fixture.canonicalBytes, 'https://mirror1.example/proof.json')
    const goodAd = await makeSignedAd(fixture.canonicalBytes, 'https://mirror2.example/proof.json')

    let directHit = false
    const mockFetch: typeof fetch = async (input) => {
      const url = String(input)
      if (url === 'https://brc-cloud.example/lookup') {
        return new Response(JSON.stringify({ type: 'output-list', outputs: [badAd, goodAd] }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }
      if (url === 'https://mirror1.example/proof.json') {
        // Corrupted proof bytes
        return new Response(new TextEncoder().encode('{"v":2,"tampered":true}'), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }
      if (url === 'https://mirror2.example/proof.json') {
        return new Response(fixture.canonicalBytes, {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }
      if (url.startsWith('https://direct.example/')) {
        directHit = true
      }
      return new Response('not found', { status: 404 })
    }

    const res = await fetchMarketListingProvenance({
      listing: {
        outpoint: `${'ab'.repeat(32)}_0`,
        provenanceHash: fixture.hash,
        provenanceSize: fixture.size,
        provenanceVersion: 2,
        provenanceUrl: 'https://direct.example/proof.json',
      },
      uhrp: {
        lookupHosts: ['https://brc-cloud.example'],
        fetchImpl: mockFetch,
        nowMs: NOW_MS,
      },
    })
    expect(res.ok).toBe(true)
    if (!res.ok) throw new Error('expected ok')
    expect(res.source).toBe('uhrp-output-list')
    expect(res.sourceUrl).toBe('https://mirror2.example/proof.json')
    expect(res.provenance).toEqual(fixture.provenance)
    expect(directHit).toBe(false)
    expect(res.attempts).toEqual([
      expect.objectContaining({ url: 'https://mirror1.example/proof.json', reason: 'integrity' }),
    ])
  })

  it('falls back to direct URL when UHRP has no valid host and still strictly verifies SHA-256', async () => {
    const fixture = buildProvenanceFixture()
    const calls: string[] = []
    const mockFetch: typeof fetch = async (input) => {
      const url = String(input)
      calls.push(url)
      if (url.endsWith('/lookup')) {
        return new Response(JSON.stringify({ type: 'output-list', outputs: [] }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }
      if (url === 'https://direct-bad.example/proof.json') {
        return new Response(new TextEncoder().encode('{"v":2,"evil":1}'), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }
      if (url === 'https://direct-good.example/proof.json') {
        return new Response(fixture.canonicalBytes, {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }
      return new Response('not found', { status: 404 })
    }

    const res = await fetchMarketListingProvenance({
      listing: {
        provenanceHash: fixture.hash,
        provenanceSize: fixture.size,
        provenanceVersion: 2,
        provenanceUrl: 'https://direct-bad.example/proof.json',
      },
      directUrls: ['https://direct-good.example/proof.json'],
      includeListingDetailFallback: false,
      uhrp: {
        lookupHosts: ['https://brc-cloud.example'],
        fetchImpl: mockFetch,
        nowMs: NOW_MS,
      },
    })
    expect(res.ok).toBe(true)
    if (!res.ok) throw new Error('expected ok')
    expect(res.source).toBe('direct-fallback')
    expect(res.sourceUrl).toBe('https://direct-good.example/proof.json')
    expect(calls).toEqual([
      'https://brc-cloud.example/lookup',
      'https://direct-bad.example/proof.json',
      'https://direct-good.example/proof.json',
    ])
    expect(res.attempts).toEqual([
      expect.objectContaining({ url: 'https://direct-bad.example/proof.json', reason: 'integrity' }),
    ])
  })

  it('rejects mismatched provenanceUhrpUrl, oversized provenanceSize, and corrupted listing-detail fallback', async () => {
    const fixture = buildProvenanceFixture()
    const wrongUhrp = uhrpUrlFromSha256Hex('ff'.repeat(32))!
    const mismatch = await fetchMarketListingProvenance({
      listing: {
        provenanceHash: fixture.hash,
        provenanceSize: fixture.size,
        provenanceUhrpUrl: wrongUhrp,
      },
    })
    expect(mismatch.ok).toBe(false)
    if (!mismatch.ok) expect(mismatch.reason).toBe('invalid-url')

    const oversized = await fetchMarketListingProvenance({
      listing: {
        provenanceHash: fixture.hash,
        provenanceSize: MARKET_MAX_PROVENANCE_JSON_BYTES + 1,
      },
    })
    expect(oversized.ok).toBe(false)
    if (!oversized.ok) expect(oversized.reason).toBe('invalid-provenance')

    const corruptDetailFetch: typeof fetch = async (input) => {
      const url = String(input)
      if (url.endsWith('/lookup')) {
        return new Response(JSON.stringify({ type: 'output-list', outputs: [] }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }
      // Listing detail returns a different proof whose hash does not match listing.provenanceHash
      return new Response(
        JSON.stringify({
          provenance: { ...fixture.provenance, contentType: 'text/plain' },
        }),
        { status: 200, headers: { 'Content-Type': 'application/json' } },
      )
    }
    const rejectedDetail = await fetchMarketListingProvenance({
      listing: {
        outpoint: `${'cd'.repeat(32)}_0`,
        provenanceHash: fixture.hash,
        provenanceSize: fixture.size,
        provenanceVersion: 2,
      },
      uhrp: {
        lookupHosts: ['https://brc-cloud.example'],
        fetchImpl: corruptDetailFetch,
        nowMs: NOW_MS,
      },
    })
    expect(rejectedDetail.ok).toBe(false)
    if (!rejectedDetail.ok) expect(rejectedDetail.reason).toBe('integrity')
  })

  it('fast-paths inline ProvenanceV2 in resolveMarketListingProvenance with zero fetches', async () => {
    const fixture = buildProvenanceFixture()
    let fetchCalled = false
    const resolved = await resolveMarketListingProvenance({
      listing: {
        provenanceHash: fixture.hash,
        provenanceSize: fixture.size,
        provenanceVersion: 2,
      },
      provenance: fixture.provenance,
      uhrp: {
        fetchImpl: async () => {
          fetchCalled = true
          return new Response('', { status: 500 })
        },
      },
    })
    expect(resolved).toEqual(fixture.provenance)
    expect(fetchCalled).toBe(false)
  })

  it('fetches marketplace media via UHRP multi-host fallback first, then strictly SHA-256-verified direct URL fallback', async () => {
    const mediaBytes = Uint8Array.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 10, 20, 30, 40])
    const mediaHash = sha256HexOfBytes(mediaBytes)
    const mediaUhrp = StorageUtils.getURLForFile(mediaBytes)
    const ad1 = await makeSignedAd(mediaBytes, 'https://uhrp1.example/art.png')
    const ad2 = await makeSignedAd(mediaBytes, 'https://uhrp2.example/art.png')

    // Case 1: UHRP host 1 corrupted -> UHRP host 2 succeeds, direct URL never called
    let directCalled = false
    const uhrpWin = await fetchMarketListingMedia({
      mediaUhrpUrl: mediaUhrp,
      contentUrl: 'https://cdn.example/art.png',
      contentHash: mediaHash,
      uhrp: {
        lookupHosts: ['https://brc-cloud.example'],
        nowMs: NOW_MS,
        fetchImpl: async (input) => {
          const url = String(input)
          if (url.endsWith('/lookup')) {
            return new Response(JSON.stringify({ type: 'output-list', outputs: [ad1, ad2] }), {
              status: 200,
              headers: { 'Content-Type': 'application/json' },
            })
          }
          if (url === 'https://uhrp1.example/art.png') {
            return new Response(Uint8Array.from([1, 2, 3]), {
              status: 200,
              headers: { 'Content-Type': 'image/png' },
            })
          }
          if (url === 'https://uhrp2.example/art.png') {
            return new Response(mediaBytes, {
              status: 200,
              headers: { 'Content-Type': 'image/png' },
            })
          }
          if (url === 'https://cdn.example/art.png') directCalled = true
          return new Response('not found', { status: 404 })
        },
      },
    })
    expect(uhrpWin.ok).toBe(true)
    if (!uhrpWin.ok) throw new Error('expected ok')
    expect(uhrpWin.source).toBe('uhrp-output-list')
    expect(uhrpWin.verifiedHash).toBe(true)
    expect(Array.from(uhrpWin.bytes)).toEqual(Array.from(mediaBytes))
    expect(directCalled).toBe(false)

    // Case 2: UHRP yields nothing -> falls back to direct URL, rejects corrupted bytes, accepts verified fallback
    const fallbackWin = await fetchMarketListingMedia({
      mediaUhrpUrl: mediaUhrp,
      contentUrl: 'https://corrupt-cdn.example/art.png',
      directUrls: ['https://good-cdn.example/art.png'],
      uhrp: {
        lookupHosts: ['https://brc-cloud.example'],
        nowMs: NOW_MS,
        fetchImpl: async (input) => {
          const url = String(input)
          if (url.endsWith('/lookup')) {
            return new Response(JSON.stringify({ type: 'output-list', outputs: [] }), {
              status: 200,
              headers: { 'Content-Type': 'application/json' },
            })
          }
          if (url === 'https://corrupt-cdn.example/art.png') {
            return new Response(Uint8Array.from([9, 9, 9]), {
              status: 200,
              headers: { 'Content-Type': 'image/png' },
            })
          }
          if (url === 'https://good-cdn.example/art.png') {
            return new Response(mediaBytes, {
              status: 200,
              headers: { 'Content-Type': 'image/png' },
            })
          }
          return new Response('not found', { status: 404 })
        },
      },
    })
    expect(fallbackWin.ok).toBe(true)
    if (!fallbackWin.ok) throw new Error('expected ok')
    expect(fallbackWin.source).toBe('direct-fallback')
    expect(fallbackWin.verifiedHash).toBe(true)
    expect(fallbackWin.sourceUrl).toBe('https://good-cdn.example/art.png')
    expect(fallbackWin.attempts).toEqual([
      expect.objectContaining({ url: 'https://corrupt-cdn.example/art.png', reason: 'integrity' }),
    ])

    // Case 3: Rejects oversized media and disallowed content-type (text/html)
    const badMime = await fetchMarketListingMedia({
      contentUrl: 'https://cdn.example/xss.html',
      uhrp: {
        fetchImpl: async () =>
          new Response('<script>alert(1)</script>', {
            status: 200,
            headers: { 'Content-Type': 'text/html' },
          }),
      },
    })
    expect(badMime.ok).toBe(false)
    if (!badMime.ok) expect(badMime.reason).toBe('content-type')

    const tooBig = await fetchMarketListingMedia({
      contentUrl: 'https://cdn.example/huge.png',
      maxBytes: 16,
      uhrp: {
        fetchImpl: async () =>
          new Response(new Uint8Array(64), {
            status: 200,
            headers: { 'Content-Type': 'image/png' },
          }),
      },
    })
    expect(tooBig.ok).toBe(false)
    if (!tooBig.ok) expect(tooBig.reason).toBe('size')

    // Case 4: Rejects timeout
    const timedOut = await fetchMarketListingMedia({
      contentUrl: 'https://cdn.example/slow.png',
      uhrp: {
        hostTimeoutMs: 30,
        totalTimeoutMs: 50,
        fetchImpl: async () => await new Promise<Response>(() => {}),
      },
    })
    expect(timedOut.ok).toBe(false)
    if (!timedOut.ok) expect(timedOut.reason).toBe('timeout')
  })

  it('verifies a signed listing end-to-end in verifyMarketListingProvenance when provenance is resolved via UHRP', async () => {
    const fixture = buildProvenanceFixture()
    const uhrpUrl = uhrpUrlFromSha256Hex(fixture.hash)!
    const ad = await makeSignedAd(fixture.canonicalBytes, 'https://proof-host.example/proof.json')
    const sellerKey = PrivateKey.fromHex('77'.repeat(32))
    const listingKeyPair = PrivateKey.fromHex('88'.repeat(32))
    const payoutKeyPair = PrivateKey.fromHex('99'.repeat(32))
    const sellerIdentityKey = sellerKey.toPublicKey().toString().toLowerCase()
    const listingKey = listingKeyPair.toPublicKey().toString().toLowerCase()
    const nonce = '12'.repeat(16)
    const priceSats = 500
    const amounts = calculateMarketSettlement(priceSats)
    const feePayTo = deriveMarketFeeAddress(MARKET_FEE_IDENTITY_KEY, nonce)
    const payTo = payoutKeyPair.toAddress('mainnet')
    const listingTxid = 'de'.repeat(32)
    const offerLockingScript = encodeMarketOffer(
      {
        sellerIdentityKey,
        listingKey,
        payTo,
        grossPriceSats: priceSats,
        feeIdentityKey: MARKET_FEE_IDENTITY_KEY,
        feePayTo,
        feeBasisPoints: MARKET_FEE_BASIS_POINTS,
        exactFeeSats: amounts.feeSats,
        provenanceHash: fixture.hash,
        provenanceSize: fixture.size,
        provenanceVersion: 2,
        expiresAt: null,
        nonce,
        messagebox: 'https://brc-cloud.example/v1/messagebox',
      },
      sellerKey,
    )
    const listing: MarketListingAdvert = {
      outpoint: `${listingTxid}_0`,
      offerOutpoint: `${listingTxid}_1`,
      offerLockingScript,
      assetType: 'ordinal',
      seller: sellerIdentityKey,
      payTo,
      priceSats,
      feeIdentityKey: MARKET_FEE_IDENTITY_KEY,
      feePayTo,
      feeBasisPoints: MARKET_FEE_BASIS_POINTS,
      exactFeeSats: amounts.feeSats,
      depositSats: 1,
      messagebox: 'https://brc-cloud.example/v1/messagebox',
      origin: fixture.provenance.origin,
      provenanceHash: fixture.hash,
      provenanceSize: fixture.size,
      provenanceVersion: 2,
      provenanceUhrpUrl: uhrpUrl,
      listedAt: NOW_MS,
      expiresAt: null,
      nonce,
    }
    const mockFetch: typeof fetch = async (input) => {
      const url = String(input)
      if (url === 'https://brc-cloud.example/lookup') {
        return new Response(JSON.stringify({ type: 'output-list', outputs: [ad] }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }
      if (url === 'https://proof-host.example/proof.json') {
        return new Response(fixture.canonicalBytes, {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }
      return new Response('not found', { status: 404 })
    }

    const verdict = await verifyMarketListingProvenance({
      listing,
      provenance: undefined,
      resolveViaUhrp: {
        lookupHosts: ['https://brc-cloud.example'],
        fetchImpl: mockFetch,
        nowMs: NOW_MS,
      },
    })
    expect(verdict).toEqual({ verified: true, reason: null })
  })
})
