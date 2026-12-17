import { describe, expect, it } from 'vitest'
import { CoinPrivateKey, coinPublicKey } from '../primitives/coinCrypto'
import { encodeHex } from '../../meridian/encoding'
import { signSwapOffer, type SwapOffer } from './offer'
import { proposeTerms, swapLegs, legOutputs, type AgreedTerms } from './settle'
import { routeSwap } from './routing'
import type { SettleRecord } from './settleStore'
import {
  attestMakerReputationBundle,
  buildMakerReputationBundle,
  compareMakerTrackRecord,
  computeMakerTrackRecord,
  computeMedian,
  computeP90,
  countersignSwapFillAttestation,
  deriveSwapObservation,
  describeMakerTrackRecord,
  projectMakerPublicReputationBundle,
  signSwapFillAttestation,
  verifyMakerReputationBundle,
  verifySwapFillAttestation,
  type MakerTrackRecord,
} from './makerTrackRecord'

const hexOf = (k: CoinPrivateKey) => encodeHex(coinPublicKey(k)).toLowerCase()

function makeKey(byte: number): { root: CoinPrivateKey; hex: string; pub: string } {
  const hex = byte.toString(16).padStart(2, '0').repeat(32)
  const root = CoinPrivateKey.fromHex(hex)
  return { root, hex, pub: hexOf(root) }
}

const MAKER = makeKey(0x11)
const MAKER_B = makeKey(0x22)
const TAKER_1 = makeKey(0x33)
const TAKER_2 = makeKey(0x44)

const BASE_MS = 1_800_000_000_000 // exact seconds: 1_800_000_000

function signedOffer(maker: { root: CoinPrivateKey; pub: string }, nonceSeed: string, overrides: Partial<SwapOffer> = {}) {
  const offer: SwapOffer = {
    v: 1,
    maker: maker.pub,
    give: 'ltc',
    get: 'bsv',
    price: { give: '28000000', get: '100000000' },
    minGet: '1000000',
    maxGet: '50000000',
    createdAt: BASE_MS,
    expiresAt: BASE_MS + 24 * 3600_000,
    nonce: nonceSeed.padStart(64, '0'),
    ...overrides,
  }
  return signSwapOffer(offer, maker.root)
}

function makeRecord(opts: {
  maker?: { root: CoinPrivateKey; pub: string }
  taker?: { root: CoinPrivateKey; pub: string }
  nonceSeed?: string
  takenAt?: number
  outcome: SettleRecord['outcome']
  role?: 'taker' | 'maker'
  declined?: string
  takerBuriedBlockTime?: number
  takerBuriedBlockHeight?: number
  makerSeenAtMs?: number
  makerBuriedBlockTime?: number
  makerBuriedBlockHeight?: number
  settledAtMs?: number
  withMakerLock?: boolean
  withTakerLock?: boolean
  peerRefused?: string
}): SettleRecord {
  const maker = opts.maker ?? MAKER
  const taker = opts.taker ?? TAKER_1
  const takenAt = opts.takenAt ?? BASE_MS + 60_000
  const offer = signedOffer(maker, opts.nonceSeed ?? 'aa')
  const proposed = proposeTerms(offer, 10_000_000n, { identityKey: taker.pub, root: taker.root }, { now: takenAt })
  if (!proposed.ok) throw new Error(`proposeTerms failed: ${proposed.reason}`)
  const terms = proposed.terms
  const takenSec = Math.floor(takenAt / 1000)
  const role = opts.role ?? 'taker'
  const withTakerLock = opts.withTakerLock ?? true
  const withMakerLock = opts.withMakerLock ?? (opts.outcome === 'swapped' || opts.outcome === 'refunded')

  const takerLeg = withTakerLock
    ? {
        funding: { txid: '1'.repeat(64), main: 0, fee: 1 },
        fundingStartedAt: takenAt + 10_000,
        buried: opts.takerBuriedBlockHeight ? (true as const) : undefined,
        buriedBlockTime: opts.takerBuriedBlockTime ?? (opts.takerBuriedBlockHeight ? takenSec + 600 : undefined),
        buriedBlockHeight: opts.takerBuriedBlockHeight,
      }
    : {}

  const makerLeg = withMakerLock
    ? {
        funding: { txid: '2'.repeat(64), main: 0 },
        seenAt: opts.makerSeenAtMs,
        fundingStartedAt: opts.makerSeenAtMs,
        buried: opts.makerBuriedBlockHeight ? (true as const) : undefined,
        buriedBlockTime: opts.makerBuriedBlockTime,
        buriedBlockHeight: opts.makerBuriedBlockHeight,
        ...(opts.peerRefused ? { refused: opts.peerRefused } : {}),
      }
    : { ...(opts.peerRefused ? { refused: opts.peerRefused } : {}) }

  return {
    v: 1,
    role,
    counterparty: role === 'taker' ? maker.pub : taker.pub,
    terms,
    makerPub: terms.makerPub,
    accepted: opts.outcome === 'declined' ? undefined : true,
    declined: opts.declined,
    own: role === 'taker' ? takerLeg : makerLeg,
    peer: role === 'taker' ? makerLeg : takerLeg,
    outcome: opts.outcome,
    settledAt: opts.settledAtMs,
    createdAt: takenAt,
    updatedAt: opts.settledAtMs ?? takenAt + 3600_000,
  }
}

describe('makerTrackRecord', () => {
  it('computes exact median and nearest-rank p90', () => {
    expect(computeMedian([])).toBeNull()
    expect(computeP90([])).toBeNull()
    expect(computeMedian([300])).toBe(300)
    expect(computeP90([300])).toBe(300)
    expect(computeMedian([100, 200, 300, 900])).toBe(250)
    const samples = [60, 120, 180, 240, 300, 360, 420, 480, 540, 3600]
    expect(computeMedian(samples)).toBe(330)
    expect(computeP90(samples)).toBe(540)
  })

  it('derives chain-verified settled fill-time and settle-time from burial block headers', () => {
    const takenSec = Math.floor((BASE_MS + 60_000) / 1000)
    const rec = makeRecord({
      outcome: 'swapped',
      takerBuriedBlockHeight: 850_001,
      takerBuriedBlockTime: takenSec + 600,
      makerSeenAtMs: (takenSec + 900) * 1000,
      makerBuriedBlockHeight: 2_700_100,
      makerBuriedBlockTime: takenSec + 1_500,
      settledAtMs: (takenSec + 2_100) * 1000,
    })
    const obs = deriveSwapObservation(rec)
    expect(obs).not.toBeNull()
    expect(obs!.outcome).toBe('settled')
    expect(obs!.evidenceClass).toBe('settled')
    // Maker buried (takenSec + 1500) - Taker buried (takenSec + 600) = 900s
    expect(obs!.fillTimeSec).toBe(900)
    // Maker seen (takenSec + 900) - Taker buried (takenSec + 600) = 300s
    expect(obs!.makerSeenDelaySec).toBe(300)
    // Settled (takenSec + 2100) - Take (takenSec) = 2100s
    expect(obs!.settleTimeSec).toBe(2100)
    expect(obs!.takerLock?.buriedBlockHeight).toBe(850_001)
    expect(obs!.makerLock?.buriedBlockHeight).toBe(2_700_100)
  })

  it('classifies missed fills, post-lock declines, pre-lock declines, and valid-lock refunds accurately', () => {
    const takenSec = Math.floor((BASE_MS + 60_000) / 1000)
    // 1. Maker never locked after taker lock buried -> missed (settled evidence)
    const missed = deriveSwapObservation(
      makeRecord({
        outcome: 'refunded',
        withMakerLock: false,
        takerBuriedBlockHeight: 850_002,
        takerBuriedBlockTime: takenSec + 600,
        settledAtMs: (takenSec + 72 * 3600 + 60) * 1000,
      }),
    )
    expect(missed?.outcome).toBe('missed')
    expect(missed?.evidenceClass).toBe('settled')

    // 2. Maker declined after taker locked and buried -> declined (settled evidence)
    const declinedAfterLock = deriveSwapObservation(
      makeRecord({
        outcome: 'refunded',
        declined: 'offer-filled',
        withMakerLock: false,
        takerBuriedBlockHeight: 850_003,
        takerBuriedBlockTime: takenSec + 600,
      }),
    )
    expect(declinedAfterLock?.outcome).toBe('declined')
    expect(declinedAfterLock?.evidenceClass).toBe('settled')

    // 3. Declined before lock -> declined (unconfirmed evidence)
    const declinedEarly = deriveSwapObservation(
      makeRecord({ outcome: 'declined', declined: 'insufficient', withTakerLock: false, withMakerLock: false }),
    )
    expect(declinedEarly?.outcome).toBe('declined')
    expect(declinedEarly?.evidenceClass).toBe('unconfirmed')

    // 4. Maker validly locked & buried, taker failed to claim -> refunded (NOT missed!)
    const refunded = deriveSwapObservation(
      makeRecord({
        outcome: 'refunded',
        withMakerLock: true,
        takerBuriedBlockHeight: 850_004,
        takerBuriedBlockTime: takenSec + 600,
        makerBuriedBlockHeight: 2_700_200,
        makerBuriedBlockTime: takenSec + 1_200,
      }),
    )
    expect(refunded?.outcome).toBe('refunded')
    expect(refunded?.evidenceClass).toBe('settled')

    // 5. Expired / unsent without lock -> null (not attributed to maker)
    expect(deriveSwapObservation(makeRecord({ outcome: 'expired', withTakerLock: false, withMakerLock: false }))).toBeNull()
    expect(deriveSwapObservation(makeRecord({ outcome: 'unsent', withTakerLock: false, withMakerLock: false }))).toBeNull()
  })

  it('signs, countersigns, and fail-closed verifies taker attestations against host forgery', () => {
    const takenSec = Math.floor((BASE_MS + 60_000) / 1000)
    const rec = makeRecord({
      outcome: 'swapped',
      takerBuriedBlockHeight: 850_010,
      takerBuriedBlockTime: takenSec + 600,
      makerBuriedBlockHeight: 2_700_300,
      makerBuriedBlockTime: takenSec + 1_800,
      settledAtMs: (takenSec + 2_400) * 1000,
    })
    const att = signSwapFillAttestation(rec, TAKER_1.root)!
    expect(att).not.toBeNull()
    const verified = verifySwapFillAttestation(att)
    expect(verified.ok).toBe(true)
    if (verified.ok) {
      expect(verified.observation.fillTimeSec).toBe(1200)
      expect(verified.observation.evidenceClass).toBe('settled')
    }

    // Maker countersignature verifies cleanly
    const countersigned = countersignSwapFillAttestation(att, MAKER.root)
    expect(verifySwapFillAttestation(countersigned).ok).toBe(true)

    // Forged host tampering: altering maker burial time breaks hash & signature
    const tamperedTime = {
      ...att,
      makerLock: { ...att.makerLock!, buriedBlockTime: att.makerLock!.buriedBlockTime! - 1000 },
    }
    expect(verifySwapFillAttestation(tamperedTime).ok).toBe(false)

    // Forged host tampering: inflating evidenceClass to settled without burial blockHeight
    const unburiedRec = makeRecord({ outcome: 'swapped', makerSeenAtMs: (takenSec + 700) * 1000 })
    const unburiedAtt = signSwapFillAttestation(unburiedRec, TAKER_1.root)!
    expect(unburiedAtt.evidenceClass).toBe('unconfirmed')
    expect(verifySwapFillAttestation(unburiedAtt, { requireSettledOnly: true }).ok).toBe(false)
    expect(verifySwapFillAttestation({ ...unburiedAtt, evidenceClass: 'settled' }).ok).toBe(false)

    // Wrong HTLC script hash rejected
    const badScript = { ...att, takerLock: { ...att.takerLock!, htlcScriptHash: 'f'.repeat(64) } }
    expect(verifySwapFillAttestation(badScript).ok).toBe(false)

    // Bad taker signature rejected
    expect(verifySwapFillAttestation({ ...att, takerSig: '00'.repeat(32) }).ok).toBe(false)
  })

  it('integrates with evidenceBundle.ts selective reputation bundles and detects miss suppression', () => {
    const takenSec = Math.floor((BASE_MS + 60_000) / 1000)
    const fill1 = signSwapFillAttestation(
      makeRecord({
        nonceSeed: '01',
        taker: TAKER_1,
        outcome: 'swapped',
        takerBuriedBlockHeight: 850_020,
        takerBuriedBlockTime: takenSec + 300,
        makerBuriedBlockHeight: 2_700_400,
        makerBuriedBlockTime: takenSec + 900,
        settledAtMs: (takenSec + 1_500) * 1000,
      }),
      TAKER_1.root,
    )!
    const fill2 = signSwapFillAttestation(
      makeRecord({
        nonceSeed: '02',
        taker: TAKER_2,
        outcome: 'swapped',
        takerBuriedBlockHeight: 850_021,
        takerBuriedBlockTime: takenSec + 300,
        makerBuriedBlockHeight: 2_700_401,
        makerBuriedBlockTime: takenSec + 2_100,
        settledAtMs: (takenSec + 2_700) * 1000,
      }),
      TAKER_2.root,
    )!
    const missed = signSwapFillAttestation(
      makeRecord({
        nonceSeed: '03',
        taker: TAKER_2,
        outcome: 'refunded',
        withMakerLock: false,
        takerBuriedBlockHeight: 850_022,
        takerBuriedBlockTime: takenSec + 300,
        settledAtMs: (takenSec + 72 * 3600 + 60) * 1000,
      }),
      TAKER_2.root,
    )!

    const v1 = verifySwapFillAttestation(fill1)
    const v2 = verifySwapFillAttestation(fill2)
    const vMiss = verifySwapFillAttestation(missed)
    if (!v1.ok || !v2.ok || !vMiss.ok) throw new Error('expected valid attestations')

    // Honest maker bundle including the miss + a private hidden claim
    const honestFull = buildMakerReputationBundle({
      makerRootKeyHex: MAKER.hex,
      makerIdentityKey: MAKER.pub,
      observations: [v1.observation, v2.observation, vMiss.observation],
      seq: 3,
      extraPrivateClaims: [{ key: 'private.internalNote', value: 'secret-counterparty-id', evidenceClass: 'settled' }],
    })
    const honestPublic = projectMakerPublicReputationBundle(honestFull)
    expect(honestPublic.disclosed.some((c) => c.key === 'private.internalNote')).toBe(false)
    const attestedHonest = attestMakerReputationBundle(honestPublic, TAKER_1.root.toHex())
    const verifiedBundle = verifyMakerReputationBundle(attestedHonest, { requireSettledOnly: true })
    expect(verifiedBundle.ok).toBe(true)
    if (verifiedBundle.ok) {
      expect(verifiedBundle.summary.allDisclosedSettled).toBe(true)
      expect(verifiedBundle.summary.fills).toBe(2)
      expect(verifiedBundle.summary.misses).toBe(1)
      expect(verifiedBundle.summary.fillTimeMedianSec).toBe(1200)
      expect(verifiedBundle.summary.fillTimeP90Sec).toBe(1800)
      expect(verifiedBundle.summary.distinctAttesters).toEqual([TAKER_1.pub])
    }

    // Dishonest maker tries to hide the miss by publishing a bundle with only fill1 & fill2
    const hidingFull = buildMakerReputationBundle({
      makerRootKeyHex: MAKER.hex,
      makerIdentityKey: MAKER.pub,
      observations: [v1.observation, v2.observation],
      seq: 2,
    })
    const hidingPublic = projectMakerPublicReputationBundle(hidingFull)

    // Merging taker-signed missed attestation exposes the suppression!
    const merged = computeMakerTrackRecord(MAKER.pub, {
      attestations: [fill1, fill2, missed],
      makerBundle: hidingPublic,
      previousMakerBundle: honestPublic,
    })
    expect(merged.fills).toBe(2)
    expect(merged.misses).toBe(1)
    expect(merged.distinctTakers).toBe(2)
    expect(merged.fillTimeMedianSec).toBe(1200)
    expect(merged.fillTimeP90Sec).toBe(1800)
    expect(merged.suppressionDetected).toBe(true)
    expect(describeMakerTrackRecord(merged).tone).toBe('caution')

    // Unconfirmed-only bundle is rejected under requireSettledOnly policy
    const unconfObs = deriveSwapObservation(makeRecord({ nonceSeed: '04', outcome: 'declined', withTakerLock: false, withMakerLock: false }))!
    const unconfPublic = projectMakerPublicReputationBundle(
      buildMakerReputationBundle({ makerRootKeyHex: MAKER.hex, makerIdentityKey: MAKER.pub, observations: [unconfObs], seq: 1 }),
    )
    expect(verifyMakerReputationBundle(unconfPublic, { requireSettledOnly: true }).ok).toBe(false)
    expect(verifyMakerReputationBundle(unconfPublic, { requireSettledOnly: false }).ok).toBe(true)
  })

  it('tiebreaks equal-net direct offers by maker track record without overriding higher net or Exolix backstop', () => {
    const now = BASE_MS + 1000
    // Two direct offers with identical net payout; MAKER is older (createdAt earlier) but slow/missed, MAKER_B is newer & fast
    const slowOlder = signedOffer(MAKER, '10', { createdAt: BASE_MS, expiresAt: BASE_MS + 24 * 3600_000 })
    const fastNewer = signedOffer(MAKER_B, '20', { createdAt: BASE_MS + 500, expiresAt: BASE_MS + 24 * 3600_000 })
    const bestNetUnproven = signedOffer(TAKER_2, '30', {
      price: { give: '29000000', get: '100000000' }, // pays strictly more
      createdAt: BASE_MS + 900,
      expiresAt: BASE_MS + 24 * 3600_000,
    })

    const fastRec: MakerTrackRecord = {
      maker: MAKER_B.pub,
      fills: 10,
      misses: 0,
      declines: 0,
      refunded: 0,
      totalTracked: 10,
      settledCount: 10,
      unconfirmedCount: 0,
      distinctTakers: 6,
      fillTimeMedianSec: 420,
      fillTimeP90Sec: 900,
      settleTimeMedianSec: 800,
      settleTimeP90Sec: 1500,
      makerBundleVerified: true,
      suppressionDetected: false,
      evidenceClass: 'settled',
      updatedAt: now,
    }
    const slowRec: MakerTrackRecord = {
      ...fastRec,
      maker: MAKER.pub,
      fills: 5,
      misses: 2,
      totalTracked: 7,
      settledCount: 7,
      fillTimeMedianSec: 7200,
      fillTimeP90Sec: 18000,
    }
    const records = new Map<string, MakerTrackRecord>([
      [MAKER.pub, slowRec],
      [MAKER_B.pub, fastRec],
    ])

    expect(compareMakerTrackRecord(fastRec, slowRec)).toBeLessThan(0)

    // 1. Equal net: fast reliable MAKER_B beats older slower/miss-prone MAKER
    const tiebreak = routeSwap({ from: 'bsv', to: 'ltc', pay: 10_000_000n }, [slowOlder, fastNewer], null, {
      now,
      makerRecords: records,
    })
    expect(tiebreak.routes).toHaveLength(2)
    expect(tiebreak.routes[0]!.kind === 'direct' && tiebreak.routes[0]!.offer.maker).toBe(MAKER_B.pub)
    expect(tiebreak.routes[1]!.kind === 'direct' && tiebreak.routes[1]!.offer.maker).toBe(MAKER.pub)

    // 2. Strictly higher net ALWAYS wins over faster track record
    const higherNet = routeSwap({ from: 'bsv', to: 'ltc', pay: 10_000_000n }, [fastNewer, bestNetUnproven], null, {
      now,
      makerRecords: records,
    })
    expect(higherNet.chosen?.kind === 'direct' && higherNet.chosen.offer.maker).toBe(TAKER_2.pub)

    // 3. Exolix backstop still beats a lower-paying direct offer even when that maker is fast
    const exolixBetter = routeSwap(
      { from: 'bsv', to: 'ltc', pay: 10_000_000n },
      [fastNewer],
      { from: 'bsv', to: 'ltc', pay: 10_000_000n, receive: 3_500_000n, rate: 0.35, min: 1_000_000n, max: 100_000_000n, quotedAt: now },
      { now, makerRecords: records },
    )
    expect(exolixBetter.chosen?.kind).toBe('exolix')
  })
})
