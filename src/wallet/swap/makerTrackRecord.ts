import { sha256 } from '@noble/hashes/sha2.js'
import { decodeHex, encodeHex } from '../../meridian/encoding'
import {
  attestReputationBundle,
  canonicalizeEvidenceJson,
  createReputationBundle,
  projectSelectiveReputationBundle,
  sha256Hex,
  verifySelectiveReputationBundle,
  type FullReputationBundle,
  type ReputationClaimInput,
  type ReputationEvidenceClass,
  type SelectiveReputationBundle,
} from '../evidenceBundle'
import {
  CoinPrivateKey,
  coinPublicKey,
  deriveCoinPrivateKey,
  deriveCoinPublicKey,
  signCoinDigest,
  verifyCoinDigest,
  type KeyMaterial as PrivateKey,
} from '../primitives/coinCrypto'
import type { SwapAsset } from './assets'
import { swapFee, type SwapFee } from './fee'
import { fillOffer, verifySwapOffer, type SignedSwapOffer } from './offer'
import { legOutputs, swapLegs, swapWindows, type AgreedTerms, type SwapTerms } from './settle'
import type { SettleRecord } from './settleStore'

/**
 * Verifiable maker fill-time tracking and track records for wallet-to-wallet
 * swaps (BRC-258).
 *
 * Every stat is derived solely from facts the wallet can verify:
 * - signed offer + take terms (`takenAt`, `t1`, `t2`, derived HTLC scripts)
 * - verified chain burial `blockTime` and `blockHeight` of the taker's lock
 * - when the maker's lock first appeared and when it was buried
 * - terminal outcome (`settled`, `refunded`, `missed`, or `declined`)
 *
 * The offer book host (BRC-CLOUD) is never trusted: every relayed attestation
 * and selective reputation bundle is re-verified locally, self-trades are
 * excluded, and a maker's self-reported bundle can never erase or lower
 * taker-signed misses.
 */

/** Wallet-only BRC-42/43 protocol for signing swap fill-time attestations and reputation bundles (BRC-258). */
export const SWAP_RECORD_PROTOCOL: [2, string] = [2, 'swap record']
/** BRC-33 store-and-forward box for peer-to-peer swap attestation & bundle sharing. */
export const SWAP_RECORD_BOX = 'swap-record'
export const SWAP_RECORD_VERSION = 1 as const
const ATTESTATION_DOMAIN = 'handcash swap record v1\n'
const TAKER_BURIAL_MAX_DELAY_S = 3 * 3600

const HEX32 = /^[0-9a-f]{32}$/
const HEX64 = /^[0-9a-f]{64}$/
const PUB = /^0[23][0-9a-f]{64}$/
const UNITS = /^[1-9]\d{0,17}$/
const DER_SIG = /^[0-9a-f]{16,160}$/

export type MakerOutcome = 'settled' | 'refunded' | 'missed' | 'declined'

export type LockProofAnchor = {
  chain: SwapAsset
  txid: string
  main: number
  fee?: number
  /** Unix seconds when the lock first appeared (message or chain scan). */
  seenAtSec?: number
  /** Verified block height from Merkle/SPV proof. */
  buriedBlockHeight?: number
  /** Verified block header Unix timestamp (seconds). */
  buriedBlockTime?: number
  /** Lowercase hex SHA-256 of the expected HTLC main locking script from `legOutputs`. */
  htlcScriptHash: string
}

export type SwapFillAttestationPayload = {
  v: typeof SWAP_RECORD_VERSION
  swapId: string
  offer: SignedSwapOffer
  taker: string
  pay: string
  receive: string
  fee: SwapFee | null
  hash: string
  takerPub: string
  makerPub: string
  takenAt: number
  t1: number
  t2: number
  takerLock: LockProofAnchor | null
  makerLock: LockProofAnchor | null
  outcome: MakerOutcome
  declineReason?: string
  /** Unix seconds when the swap reached its final outcome (claim or refund). */
  settledAtSec?: number
  evidenceClass: Extract<ReputationEvidenceClass, 'settled' | 'unconfirmed'>
  createdAt: number
}

export type SwapFillAttestation = SwapFillAttestationPayload & {
  /** Lowercase hex SHA-256 of the canonical preimage. */
  attestationHash: string
  /** Taker signature under BRC-42 `[2, 'swap record']`, keyID = `swapId`, counterparty `'anyone'`. */
  takerSig: string
  /** Optional maker countersignature under the same protocol and keyID. */
  makerSig?: string
}

export type SwapFillObservation = {
  swapId: string
  offerNonce: string
  maker: string
  taker: string
  give: SwapAsset
  get: SwapAsset
  pay: string
  receive: string
  takenAtSec: number
  t1: number
  t2: number
  takerLock: LockProofAnchor | null
  makerLock: LockProofAnchor | null
  outcome: MakerOutcome
  declineReason?: string
  settledAtSec?: number
  evidenceClass: Extract<ReputationEvidenceClass, 'settled' | 'unconfirmed'>
  /** Seconds from taker lock buried to maker lock (buried block time when settled, else first seen). */
  fillTimeSec: number | null
  /** Seconds from taker lock buried to maker lock first appearing (advisory sighting delay). */
  makerSeenDelaySec: number | null
  /** Seconds from signed take to final settlement (only for `outcome === 'settled'`). */
  settleTimeSec: number | null
  attestationHash: string
  source: 'local' | 'taker-attestation'
}

export type MakerTrackRecord = {
  maker: string
  /** Completed fills where the maker locked and the swap settled. */
  fills: number
  /** Takes where the taker locked and the maker failed to fill in time, sent an invalid lock, or missed claiming. */
  misses: number
  /** Takes declined by the maker (before or after taker locked). */
  declines: number
  /** Swaps refunded after the maker locked validly (e.g., taker did not claim in time). */
  refunded: number
  totalTracked: number
  /** Count of observations backed by header-proven chain burial (`evidenceClass === 'settled'`). */
  settledCount: number
  /** Count of observations backed only by unconfirmed sightings or pre-lock declines. */
  unconfirmedCount: number
  /** Distinct verified counterparties (self-trades excluded). */
  distinctTakers: number
  /** Median seconds from taker lock buried to maker lock (null when no fill samples). */
  fillTimeMedianSec: number | null
  /** 90th-percentile seconds from taker lock buried to maker lock (null when no fill samples). */
  fillTimeP90Sec: number | null
  /** Median seconds from signed take to settlement (null when no settled samples). */
  settleTimeMedianSec: number | null
  /** 90th-percentile seconds from signed take to settlement (null when no settled samples). */
  settleTimeP90Sec: number | null
  makerBundleVerified: boolean
  makerBundleHash?: string
  /** True if a maker's self-reported reputation bundle omitted verified misses or rolled back a prior bundle. */
  suppressionDetected: boolean
  suppressionReason?: string
  evidenceClass: 'settled' | 'unconfirmed' | 'none'
  updatedAt: number
}

export const SWAP_REPUTATION_CLAIM_KEYS = Object.freeze({
  fills: 'swap.fills',
  misses: 'swap.misses',
  declines: 'swap.declines',
  refunded: 'swap.refunded',
  distinctTakers: 'swap.distinctTakers',
  sampleCount: 'swap.sampleCount',
  settledSampleCount: 'swap.settledSampleCount',
  unconfirmedSampleCount: 'swap.unconfirmedSampleCount',
  fillTimeMedianSec: 'swap.fillTimeMedianSec',
  fillTimeP90Sec: 'swap.fillTimeP90Sec',
  settleTimeMedianSec: 'swap.settleTimeMedianSec',
  settleTimeP90Sec: 'swap.settleTimeP90Sec',
  seq: 'swap.seq',
  prevBundleHash: 'swap.prevBundleHash',
} as const)

// ── Math: deterministic median & p90 ──────────────────────────────────────

/** Standard statistical median of non-negative integer durations (seconds). */
export function computeMedian(values: readonly number[]): number | null {
  const valid = values.filter((v) => Number.isFinite(v) && v >= 0).sort((a, b) => a - b)
  if (valid.length === 0) return null
  const mid = Math.floor(valid.length / 2)
  return valid.length % 2 === 1 ? Math.round(valid[mid]!) : Math.round((valid[mid - 1]! + valid[mid]!) / 2)
}

/** Nearest-rank 90th percentile of non-negative integer durations (seconds). */
export function computeP90(values: readonly number[]): number | null {
  const valid = values.filter((v) => Number.isFinite(v) && v >= 0).sort((a, b) => a - b)
  if (valid.length === 0) return null
  const idx = Math.min(valid.length - 1, Math.ceil(0.9 * valid.length) - 1)
  return Math.round(valid[idx]!)
}

// ── Canonicalization & hashing ────────────────────────────────────────────

function scriptHashHex(scriptPubKey: Uint8Array): string {
  return encodeHex(sha256(scriptPubKey))
}

export function attestationPreimage(payload: SwapFillAttestationPayload): string {
  return `${ATTESTATION_DOMAIN}${canonicalizeEvidenceJson(payload)}`
}

export function computeAttestationHash(payload: SwapFillAttestationPayload): string {
  return sha256Hex(attestationPreimage(payload))
}

function attestationDigestBytes(payload: SwapFillAttestationPayload): Uint8Array {
  return sha256(new TextEncoder().encode(attestationPreimage(payload)))
}

function agreedTermsOf(terms: SwapTerms, makerPub?: string): AgreedTerms | null {
  const pub = terms.makerPub ?? makerPub
  if (!pub || !PUB.test(pub)) return null
  return { ...terms, makerPub: pub }
}

function hasBurialAnchor(lock: LockProofAnchor | null): lock is LockProofAnchor & { buriedBlockHeight: number; buriedBlockTime: number } {
  return (
    !!lock &&
    HEX64.test(lock.txid) &&
    HEX64.test(lock.htlcScriptHash) &&
    Number.isInteger(lock.buriedBlockHeight) &&
    (lock.buriedBlockHeight as number) > 0 &&
    Number.isSafeInteger(lock.buriedBlockTime) &&
    (lock.buriedBlockTime as number) > 0
  )
}

function classifyEvidence(
  outcome: MakerOutcome,
  takenAtSec: number,
  takerLock: LockProofAnchor | null,
  makerLock: LockProofAnchor | null,
): Extract<ReputationEvidenceClass, 'settled' | 'unconfirmed'> {
  const takerBuried =
    hasBurialAnchor(takerLock) && takerLock.buriedBlockTime <= takenAtSec + TAKER_BURIAL_MAX_DELAY_S
  const makerBuried = hasBurialAnchor(makerLock)
  switch (outcome) {
    case 'settled':
    case 'refunded':
      return takerBuried && makerBuried ? 'settled' : 'unconfirmed'
    case 'missed':
      return takerBuried ? 'settled' : 'unconfirmed'
    case 'declined':
      return takerBuried ? 'settled' : 'unconfirmed'
  }
}

function computeDurations(
  outcome: MakerOutcome,
  takenAtSec: number,
  takerLock: LockProofAnchor | null,
  makerLock: LockProofAnchor | null,
  settledAtSec: number | undefined,
): { fillTimeSec: number | null; makerSeenDelaySec: number | null; settleTimeSec: number | null } {
  const takerBuried = takerLock?.buriedBlockTime
  const makerSeenDelaySec =
    takerBuried !== undefined && makerLock?.seenAtSec !== undefined
      ? Math.max(0, makerLock.seenAtSec - takerBuried)
      : null
  const takerBuriedToMakerBuried =
    takerBuried !== undefined && makerLock?.buriedBlockTime !== undefined
      ? Math.max(0, makerLock.buriedBlockTime - takerBuried)
      : null
  const fillTimeSec =
    takerBuriedToMakerBuried !== null
      ? takerBuriedToMakerBuried
      : makerSeenDelaySec
  const settleTimeSec =
    outcome === 'settled' && settledAtSec !== undefined
      ? Math.max(0, settledAtSec - takenAtSec)
      : null
  return { fillTimeSec, makerSeenDelaySec, settleTimeSec }
}

function classifyRecordOutcome(record: SettleRecord): MakerOutcome | null {
  if (!record.outcome) return null
  if (record.outcome === 'swapped') return 'settled'
  if (record.outcome === 'declined') return 'declined'
  if (record.outcome === 'missed') return 'missed'
  if (record.outcome === 'expired' || record.outcome === 'unsent') return null
  // `outcome === 'refunded'`
  if (record.declined) return 'declined'
  const makerLeg = record.role === 'taker' ? record.peer : record.own
  const makerRefused = record.role === 'taker' && !!record.peer.refused
  if (!makerLeg.funding || makerRefused) return 'missed'
  return 'refunded'
}

/**
 * Derive a verifiable swap fill-time observation from a local `SettleRecord`.
 * Returns `null` if the swap is still in flight, ended without locking
 * (`expired`/`unsent`), is a self-trade, or fails offer/term integrity checks.
 */
export function deriveSwapObservation(record: SettleRecord): SwapFillObservation | null {
  const outcome = classifyRecordOutcome(record)
  if (!outcome) return null
  const terms = record.terms
  const offerCheck = verifySwapOffer(terms.offer, terms.takenAt)
  if (!offerCheck.ok) return null
  const maker = terms.offer.maker.toLowerCase()
  const taker = terms.taker.toLowerCase()
  if (maker === taker) return null
  const agreed = agreedTermsOf(terms, record.makerPub)
  if (!agreed) return null

  const takenAtSec = Math.floor(terms.takenAt / 1000)
  const w = swapWindows(terms.v)
  if (terms.t1 !== takenAtSec + w.takerLock || terms.t2 !== takenAtSec + w.makerLock) return null

  const legs = swapLegs(agreed)
  const takerOuts = legOutputs(agreed, 'taker')
  const makerOuts = legOutputs(agreed, 'maker')

  const takerSide = record.role === 'taker' ? record.own : record.peer
  const makerSide = record.role === 'maker' ? record.own : record.peer

  const takerLock: LockProofAnchor | null = takerSide.funding
    ? {
        chain: legs.taker.chain,
        txid: takerSide.funding.txid.toLowerCase(),
        main: takerSide.funding.main,
        ...(takerSide.funding.fee !== undefined ? { fee: takerSide.funding.fee } : {}),
        ...(record.role === 'maker' && record.peer.seenAt !== undefined
          ? { seenAtSec: Math.floor(record.peer.seenAt / 1000) }
          : record.role === 'taker' && record.own.fundingStartedAt !== undefined
            ? { seenAtSec: Math.floor(record.own.fundingStartedAt / 1000) }
            : {}),
        ...(takerSide.buriedBlockHeight !== undefined ? { buriedBlockHeight: takerSide.buriedBlockHeight } : {}),
        ...(takerSide.buriedBlockTime !== undefined ? { buriedBlockTime: takerSide.buriedBlockTime } : {}),
        htlcScriptHash: scriptHashHex(takerOuts.main.scriptPubKey),
      }
    : null

  const makerLock: LockProofAnchor | null = makerSide.funding
    ? {
        chain: legs.maker.chain,
        txid: makerSide.funding.txid.toLowerCase(),
        main: makerSide.funding.main,
        ...(makerSide.funding.fee !== undefined ? { fee: makerSide.funding.fee } : {}),
        ...(record.role === 'taker' && record.peer.seenAt !== undefined
          ? { seenAtSec: Math.floor(record.peer.seenAt / 1000) }
          : record.role === 'maker' && record.own.fundingStartedAt !== undefined
            ? { seenAtSec: Math.floor(record.own.fundingStartedAt / 1000) }
            : {}),
        ...(makerSide.buriedBlockHeight !== undefined ? { buriedBlockHeight: makerSide.buriedBlockHeight } : {}),
        ...(makerSide.buriedBlockTime !== undefined ? { buriedBlockTime: makerSide.buriedBlockTime } : {}),
        htlcScriptHash: scriptHashHex(makerOuts.main.scriptPubKey),
      }
    : null

  const settledAtSec =
    record.settledAt !== undefined
      ? Math.floor(record.settledAt / 1000)
      : outcome === 'settled'
        ? Math.floor(record.updatedAt / 1000)
        : undefined

  const evidenceClass = classifyEvidence(outcome, takenAtSec, takerLock, makerLock)
  const payload: SwapFillAttestationPayload = {
    v: SWAP_RECORD_VERSION,
    swapId: terms.swapId,
    offer: terms.offer,
    taker,
    pay: terms.pay,
    receive: terms.receive,
    fee: terms.fee,
    hash: terms.hash,
    takerPub: terms.takerPub,
    makerPub: agreed.makerPub,
    takenAt: terms.takenAt,
    t1: terms.t1,
    t2: terms.t2,
    takerLock,
    makerLock,
    outcome,
    ...(record.declined ? { declineReason: record.declined } : {}),
    ...(settledAtSec !== undefined ? { settledAtSec } : {}),
    evidenceClass,
    createdAt: record.settledAt ?? record.updatedAt,
  }
  const durations = computeDurations(outcome, takenAtSec, takerLock, makerLock, settledAtSec)
  return {
    swapId: terms.swapId,
    offerNonce: terms.offer.nonce,
    maker,
    taker,
    give: terms.offer.give,
    get: terms.offer.get,
    pay: terms.pay,
    receive: terms.receive,
    takenAtSec,
    t1: terms.t1,
    t2: terms.t2,
    takerLock,
    makerLock,
    outcome,
    ...(record.declined ? { declineReason: record.declined } : {}),
    ...(settledAtSec !== undefined ? { settledAtSec } : {}),
    evidenceClass,
    ...durations,
    attestationHash: computeAttestationHash(payload),
    source: 'local',
  }
}

// ── Taker-signed attestations (BRC-258 §2) ────────────────────────────────

/** Build and sign a taker's `SwapFillAttestation` from a terminal taker `SettleRecord`. */
export function signSwapFillAttestation(
  record: SettleRecord,
  takerRoot: PrivateKey,
  opts: { now?: number } = {},
): SwapFillAttestation | null {
  if (record.role !== 'taker') return null
  const obs = deriveSwapObservation(record)
  if (!obs) return null
  const signerIdentity = encodeHex(coinPublicKey(takerRoot)).toLowerCase()
  if (signerIdentity !== obs.taker) {
    throw new Error('taker root key does not match the swap taker identity')
  }
  const agreed = agreedTermsOf(record.terms, record.makerPub)!
  const payload: SwapFillAttestationPayload = {
    v: SWAP_RECORD_VERSION,
    swapId: record.terms.swapId,
    offer: record.terms.offer,
    taker: obs.taker,
    pay: record.terms.pay,
    receive: record.terms.receive,
    fee: record.terms.fee,
    hash: record.terms.hash,
    takerPub: record.terms.takerPub,
    makerPub: agreed.makerPub,
    takenAt: record.terms.takenAt,
    t1: record.terms.t1,
    t2: record.terms.t2,
    takerLock: obs.takerLock,
    makerLock: obs.makerLock,
    outcome: obs.outcome,
    ...(obs.declineReason ? { declineReason: obs.declineReason } : {}),
    ...(obs.settledAtSec !== undefined ? { settledAtSec: obs.settledAtSec } : {}),
    evidenceClass: obs.evidenceClass,
    createdAt: opts.now ?? record.settledAt ?? record.updatedAt,
  }
  const digest = attestationDigestBytes(payload)
  const signingKey = deriveCoinPrivateKey(takerRoot, SWAP_RECORD_PROTOCOL, payload.swapId, 'anyone')
  const takerSig = encodeHex(signCoinDigest(digest, signingKey))
  return {
    ...payload,
    attestationHash: computeAttestationHash(payload),
    takerSig,
  }
}

/** Optional maker countersignature over an already-verified taker attestation. */
export function countersignSwapFillAttestation(
  attestation: SwapFillAttestation,
  makerRoot: PrivateKey,
): SwapFillAttestation {
  const checked = verifySwapFillAttestation(attestation)
  if (!checked.ok) throw new Error(`Cannot countersign invalid swap attestation: ${checked.reason}`)
  const makerIdentity = encodeHex(coinPublicKey(makerRoot)).toLowerCase()
  if (makerIdentity !== attestation.offer.maker.toLowerCase()) {
    throw new Error('maker root key does not match the offer maker identity')
  }
  const payload = extractPayload(attestation)
  const digest = attestationDigestBytes(payload)
  const signingKey = deriveCoinPrivateKey(makerRoot, SWAP_RECORD_PROTOCOL, payload.swapId, 'anyone')
  return {
    ...attestation,
    makerSig: encodeHex(signCoinDigest(digest, signingKey)),
  }
}

function extractPayload(a: SwapFillAttestation): SwapFillAttestationPayload {
  return {
    v: a.v,
    swapId: a.swapId,
    offer: a.offer,
    taker: a.taker,
    pay: a.pay,
    receive: a.receive,
    fee: a.fee,
    hash: a.hash,
    takerPub: a.takerPub,
    makerPub: a.makerPub,
    takenAt: a.takenAt,
    t1: a.t1,
    t2: a.t2,
    takerLock: a.takerLock,
    makerLock: a.makerLock,
    outcome: a.outcome,
    ...(a.declineReason !== undefined ? { declineReason: a.declineReason } : {}),
    ...(a.settledAtSec !== undefined ? { settledAtSec: a.settledAtSec } : {}),
    evidenceClass: a.evidenceClass,
    createdAt: a.createdAt,
  }
}

function validLockAnchor(raw: unknown, expectedChain: SwapAsset, expectedScriptHash: string): raw is LockProofAnchor {
  if (!raw || typeof raw !== 'object') return false
  const a = raw as Partial<LockProofAnchor>
  if (a.chain !== expectedChain) return false
  if (typeof a.txid !== 'string' || !HEX64.test(a.txid)) return false
  if (typeof a.main !== 'number' || !Number.isInteger(a.main) || a.main < 0) return false
  if (a.fee !== undefined && (!Number.isInteger(a.fee) || a.fee < 0)) return false
  if (a.seenAtSec !== undefined && (!Number.isSafeInteger(a.seenAtSec) || a.seenAtSec <= 0)) return false
  if (a.buriedBlockHeight !== undefined && (!Number.isInteger(a.buriedBlockHeight) || a.buriedBlockHeight <= 0)) return false
  if (a.buriedBlockTime !== undefined && (!Number.isSafeInteger(a.buriedBlockTime) || a.buriedBlockTime <= 0)) return false
  if (typeof a.htlcScriptHash !== 'string' || a.htlcScriptHash.toLowerCase() !== expectedScriptHash) return false
  return true
}

/**
 * Independently verify a taker-signed `SwapFillAttestation` without trusting
 * any offer-book host: checks offer signature, term math, HTLC script hashes,
 * burial rules, evidence class, taker signature, and optional maker signature.
 */
export function verifySwapFillAttestation(
  raw: unknown,
  opts: { requireSettledOnly?: boolean } = {},
): { ok: true; attestation: SwapFillAttestation; observation: SwapFillObservation } | { ok: false; reason: string } {
  if (!raw || typeof raw !== 'object') return { ok: false, reason: 'malformed' }
  const a = raw as Partial<SwapFillAttestation>
  if (a.v !== SWAP_RECORD_VERSION) return { ok: false, reason: 'unsupported-version' }
  if (typeof a.swapId !== 'string' || !HEX32.test(a.swapId)) return { ok: false, reason: 'bad-swap-id' }
  if (typeof a.taker !== 'string' || !PUB.test(a.taker)) return { ok: false, reason: 'bad-taker' }
  if (typeof a.hash !== 'string' || !HEX64.test(a.hash)) return { ok: false, reason: 'bad-hash' }
  if (typeof a.takerPub !== 'string' || !PUB.test(a.takerPub)) return { ok: false, reason: 'bad-taker-pub' }
  if (typeof a.makerPub !== 'string' || !PUB.test(a.makerPub)) return { ok: false, reason: 'bad-maker-pub' }
  if (typeof a.pay !== 'string' || !UNITS.test(a.pay)) return { ok: false, reason: 'bad-pay' }
  if (typeof a.receive !== 'string' || !UNITS.test(a.receive)) return { ok: false, reason: 'bad-receive' }
  if (!Number.isSafeInteger(a.takenAt) || !Number.isSafeInteger(a.t1) || !Number.isSafeInteger(a.t2)) {
    return { ok: false, reason: 'bad-times' }
  }
  if (!Number.isSafeInteger(a.createdAt) || (a.createdAt as number) <= 0) return { ok: false, reason: 'bad-created-at' }
  if (a.outcome !== 'settled' && a.outcome !== 'refunded' && a.outcome !== 'missed' && a.outcome !== 'declined') {
    return { ok: false, reason: 'bad-outcome' }
  }
  if (a.evidenceClass !== 'settled' && a.evidenceClass !== 'unconfirmed') {
    return { ok: false, reason: 'bad-evidence-class' }
  }
  if (typeof a.attestationHash !== 'string' || !HEX64.test(a.attestationHash)) return { ok: false, reason: 'bad-hash' }
  if (typeof a.takerSig !== 'string' || !DER_SIG.test(a.takerSig)) return { ok: false, reason: 'bad-taker-sig' }
  if (a.makerSig !== undefined && (typeof a.makerSig !== 'string' || !DER_SIG.test(a.makerSig))) {
    return { ok: false, reason: 'bad-maker-sig' }
  }

  // 1. Re-verify the maker's signed offer at `takenAt`.
  const offerCheck = verifySwapOffer(a.offer, a.takenAt as number)
  if (!offerCheck.ok) return { ok: false, reason: `invalid-offer:${offerCheck.reason}` }
  const offer = offerCheck.offer
  const maker = offer.maker.toLowerCase()
  const taker = a.taker.toLowerCase()
  if (maker === taker) return { ok: false, reason: 'self-trade' }

  // 2. Verify BRC-256 term math, fee, and locktimes (v2 or v1).
  const payBig = BigInt(a.pay)
  const expectedReceive = fillOffer(offer, payBig)
  if (expectedReceive === null || expectedReceive.toString() !== a.receive) {
    return { ok: false, reason: 'wrong-receive' }
  }
  const expectedFee = swapFee(offer, payBig, expectedReceive)
  const feeMatches =
    (expectedFee === null && a.fee === null) ||
    (expectedFee !== null && a.fee !== null && a.fee !== undefined && a.fee.leg === expectedFee.leg && a.fee.amount === expectedFee.amount)
  if (!feeMatches) return { ok: false, reason: 'wrong-fee' }

  const takenAtSec = Math.floor((a.takenAt as number) / 1000)
  const v2 = swapWindows(2)
  const v1 = swapWindows(1)
  const version: 1 | 2 | null =
    a.t1 === takenAtSec + v2.takerLock && a.t2 === takenAtSec + v2.makerLock
      ? 2
      : a.t1 === takenAtSec + v1.takerLock && a.t2 === takenAtSec + v1.makerLock
        ? 1
        : null
  if (!version) return { ok: false, reason: 'wrong-locktimes' }

  // 3. Recompute expected HTLC locking script hashes and verify lock anchors.
  const agreed: AgreedTerms = {
    v: version,
    swapId: a.swapId,
    offer,
    taker,
    pay: a.pay,
    receive: a.receive,
    fee: a.fee ?? null,
    hash: a.hash,
    takerPub: a.takerPub,
    makerPub: a.makerPub,
    takenAt: a.takenAt as number,
    t1: a.t1 as number,
    t2: a.t2 as number,
  }
  const legs = swapLegs(agreed)
  const takerOuts = legOutputs(agreed, 'taker')
  const makerOuts = legOutputs(agreed, 'maker')
  const expectedTakerScriptHash = scriptHashHex(takerOuts.main.scriptPubKey)
  const expectedMakerScriptHash = scriptHashHex(makerOuts.main.scriptPubKey)

  if (a.takerLock !== null && !validLockAnchor(a.takerLock, legs.taker.chain, expectedTakerScriptHash)) {
    return { ok: false, reason: 'bad-taker-lock' }
  }
  if (a.makerLock !== null && !validLockAnchor(a.makerLock, legs.maker.chain, expectedMakerScriptHash)) {
    return { ok: false, reason: 'bad-maker-lock' }
  }
  if (a.outcome === 'settled' && (!a.takerLock || !a.makerLock)) {
    return { ok: false, reason: 'settled-missing-locks' }
  }

  // 4. Verify evidenceClass is not inflated above proven chain burial anchors.
  const verifiedClass = classifyEvidence(a.outcome, takenAtSec, a.takerLock ?? null, a.makerLock ?? null)
  if (a.evidenceClass === 'settled' && verifiedClass !== 'settled') {
    return { ok: false, reason: 'inflated-evidence-class' }
  }
  if (opts.requireSettledOnly && verifiedClass !== 'settled') {
    return { ok: false, reason: 'unconfirmed-rejected' }
  }

  // 5. Verify canonical attestationHash and BRC-42 signatures.
  const payload = extractPayload(a as SwapFillAttestation)
  const expectedHash = computeAttestationHash(payload)
  if (a.attestationHash.toLowerCase() !== expectedHash) {
    return { ok: false, reason: 'hash-mismatch' }
  }
  const digest = attestationDigestBytes(payload)
  try {
    const takerKey = deriveCoinPublicKey(new CoinPrivateKey('1'), SWAP_RECORD_PROTOCOL, payload.swapId, taker)
    if (!verifyCoinDigest(digest, takerKey, decodeHex(a.takerSig))) {
      return { ok: false, reason: 'invalid-taker-sig' }
    }
    if (a.makerSig) {
      const makerKey = deriveCoinPublicKey(new CoinPrivateKey('1'), SWAP_RECORD_PROTOCOL, payload.swapId, maker)
      if (!verifyCoinDigest(digest, makerKey, decodeHex(a.makerSig))) {
        return { ok: false, reason: 'invalid-maker-sig' }
      }
    }
  } catch {
    return { ok: false, reason: 'signature-error' }
  }

  const durations = computeDurations(payload.outcome, takenAtSec, payload.takerLock, payload.makerLock, payload.settledAtSec)
  const observation: SwapFillObservation = {
    swapId: payload.swapId,
    offerNonce: offer.nonce,
    maker,
    taker,
    give: offer.give,
    get: offer.get,
    pay: payload.pay,
    receive: payload.receive,
    takenAtSec,
    t1: payload.t1,
    t2: payload.t2,
    takerLock: payload.takerLock,
    makerLock: payload.makerLock,
    outcome: payload.outcome,
    ...(payload.declineReason ? { declineReason: payload.declineReason } : {}),
    ...(payload.settledAtSec !== undefined ? { settledAtSec: payload.settledAtSec } : {}),
    evidenceClass: verifiedClass,
    ...durations,
    attestationHash: expectedHash,
    source: 'taker-attestation',
  }
  return { ok: true, attestation: a as SwapFillAttestation, observation }
}

// ── Selective Reputation Bundle integration (`evidenceBundle.ts`) ─────────

/**
 * Build a maker's selective reputation bundle (`src/wallet/evidenceBundle.ts`)
 * summarizing verified swap observations. Claims carry `settled` only when
 * every contributing observation is chain-proven buried (`evidenceClass === 'settled'`).
 */
export function buildMakerReputationBundle(args: {
  makerRootKeyHex: string
  makerIdentityKey: string
  observations: readonly SwapFillObservation[]
  seq?: number
  prevBundleHash?: string
  createdAt?: number
  bundleId?: string
  extraPrivateClaims?: readonly ReputationClaimInput[]
}): FullReputationBundle {
  const maker = args.makerIdentityKey.toLowerCase()
  const mine = args.observations.filter((o) => o.maker.toLowerCase() === maker && o.taker.toLowerCase() !== maker)
  const dedup = deduplicateObservations(mine)
  const summary = aggregateObservations(maker, dedup, args.createdAt ?? Date.now())
  const sourceHashes = dedup.map((o) => o.attestationHash).sort()
  const summaryClass: Extract<ReputationEvidenceClass, 'settled' | 'unconfirmed'> =
    dedup.length > 0 && dedup.every((o) => o.evidenceClass === 'settled') ? 'settled' : 'unconfirmed'

  const claims: ReputationClaimInput[] = [
    { key: SWAP_REPUTATION_CLAIM_KEYS.fills, value: summary.fills, evidenceClass: summaryClass, sourceBundleHashes: sourceHashes },
    { key: SWAP_REPUTATION_CLAIM_KEYS.misses, value: summary.misses, evidenceClass: summaryClass, sourceBundleHashes: sourceHashes },
    { key: SWAP_REPUTATION_CLAIM_KEYS.declines, value: summary.declines, evidenceClass: summaryClass, sourceBundleHashes: sourceHashes },
    { key: SWAP_REPUTATION_CLAIM_KEYS.refunded, value: summary.refunded, evidenceClass: summaryClass, sourceBundleHashes: sourceHashes },
    { key: SWAP_REPUTATION_CLAIM_KEYS.distinctTakers, value: summary.distinctTakers, evidenceClass: summaryClass, sourceBundleHashes: sourceHashes },
    { key: SWAP_REPUTATION_CLAIM_KEYS.sampleCount, value: summary.totalTracked, evidenceClass: summaryClass, sourceBundleHashes: sourceHashes },
    { key: SWAP_REPUTATION_CLAIM_KEYS.settledSampleCount, value: summary.settledCount, evidenceClass: summary.settledCount > 0 ? 'settled' : 'unconfirmed', sourceBundleHashes: sourceHashes },
    { key: SWAP_REPUTATION_CLAIM_KEYS.unconfirmedSampleCount, value: summary.unconfirmedCount, evidenceClass: summaryClass, sourceBundleHashes: sourceHashes },
    { key: SWAP_REPUTATION_CLAIM_KEYS.seq, value: args.seq ?? dedup.length, evidenceClass: summaryClass, sourceBundleHashes: sourceHashes },
  ]
  if (summary.fillTimeMedianSec !== null) {
    claims.push({ key: SWAP_REPUTATION_CLAIM_KEYS.fillTimeMedianSec, value: summary.fillTimeMedianSec, evidenceClass: summaryClass, sourceBundleHashes: sourceHashes })
  }
  if (summary.fillTimeP90Sec !== null) {
    claims.push({ key: SWAP_REPUTATION_CLAIM_KEYS.fillTimeP90Sec, value: summary.fillTimeP90Sec, evidenceClass: summaryClass, sourceBundleHashes: sourceHashes })
  }
  if (summary.settleTimeMedianSec !== null) {
    claims.push({ key: SWAP_REPUTATION_CLAIM_KEYS.settleTimeMedianSec, value: summary.settleTimeMedianSec, evidenceClass: summaryClass, sourceBundleHashes: sourceHashes })
  }
  if (summary.settleTimeP90Sec !== null) {
    claims.push({ key: SWAP_REPUTATION_CLAIM_KEYS.settleTimeP90Sec, value: summary.settleTimeP90Sec, evidenceClass: summaryClass, sourceBundleHashes: sourceHashes })
  }
  if (args.prevBundleHash) {
    claims.push({ key: SWAP_REPUTATION_CLAIM_KEYS.prevBundleHash, value: args.prevBundleHash.toLowerCase(), evidenceClass: summaryClass })
  }
  if (args.extraPrivateClaims?.length) {
    claims.push(...args.extraPrivateClaims)
  }

  const createdAt = args.createdAt ?? Date.now()
  const bundleId = args.bundleId ?? `swap-track:${maker.slice(0, 16)}:${args.seq ?? dedup.length}:${createdAt}`
  return createReputationBundle({
    bundleId,
    createdAt,
    subjectIdentityKey: maker,
    claims,
    subjectSign: {
      rootKeyHex: args.makerRootKeyHex,
      mode: 'brc43',
      protocolID: SWAP_RECORD_PROTOCOL,
      keyID: `reputation:${bundleId}`,
      counterparty: 'anyone',
      signedAt: createdAt,
    },
  })
}

/** Counterparty/taker attests a maker's swap reputation bundle via `evidenceBundle.ts`. */
export function attestMakerReputationBundle<T extends FullReputationBundle | SelectiveReputationBundle>(
  bundle: T,
  attesterRootKeyHex: string,
  signedAt?: number,
): T {
  return attestReputationBundle(bundle, {
    rootKeyHex: attesterRootKeyHex,
    mode: 'brc43',
    protocolID: SWAP_RECORD_PROTOCOL,
    keyID: `reputation-attest:${bundle.payload.bundleId}`,
    counterparty: 'anyone',
    signedAt,
  })
}

/** Project only the public swap track-record claims, keeping any private/internal claims hidden behind salted commitments. */
export function projectMakerPublicReputationBundle(fullBundle: FullReputationBundle): SelectiveReputationBundle {
  const publicKeys = new Set<string>(Object.values(SWAP_REPUTATION_CLAIM_KEYS))
  const reveal = fullBundle.claims.map((c) => c.key).filter((k) => publicKeys.has(k))
  return projectSelectiveReputationBundle(fullBundle, reveal)
}

export type VerifiedMakerBundleSummary = {
  maker: string
  bundleHash: string
  createdAt: number
  allDisclosedSettled: boolean
  distinctAttesters: string[]
  fills: number
  misses: number
  declines: number
  refunded: number
  distinctTakers: number
  fillTimeMedianSec: number | null
  fillTimeP90Sec: number | null
  settleTimeMedianSec: number | null
  settleTimeP90Sec: number | null
  seq: number
  prevBundleHash?: string
}

function numClaim(map: Map<string, string | number | boolean>, key: string): number | null {
  const v = map.get(key)
  return typeof v === 'number' && Number.isFinite(v) && v >= 0 ? Math.trunc(v) : null
}

/** Verify a maker's `SelectiveReputationBundle` using `evidenceBundle.ts`. */
export function verifyMakerReputationBundle(
  bundle: SelectiveReputationBundle,
  opts: { requireSettledOnly?: boolean } = {},
): { ok: true; summary: VerifiedMakerBundleSummary } | { ok: false; errors: string[] } {
  const res = verifySelectiveReputationBundle(bundle, opts)
  if (!res.valid || !res.subjectValid) {
    return { ok: false, errors: res.errors.length ? res.errors : ['invalid maker reputation bundle'] }
  }
  const maker = bundle.payload.subjectIdentityKey.toLowerCase()
  const byKey = new Map(bundle.disclosed.map((c) => [c.key, c.value]))
  const fills = numClaim(byKey, SWAP_REPUTATION_CLAIM_KEYS.fills)
  const misses = numClaim(byKey, SWAP_REPUTATION_CLAIM_KEYS.misses)
  const declines = numClaim(byKey, SWAP_REPUTATION_CLAIM_KEYS.declines)
  if (fills === null || misses === null || declines === null) {
    return { ok: false, errors: ['missing required swap track-record counts (fills, misses, declines)'] }
  }
  const refunded = numClaim(byKey, SWAP_REPUTATION_CLAIM_KEYS.refunded) ?? 0
  const distinctTakers = numClaim(byKey, SWAP_REPUTATION_CLAIM_KEYS.distinctTakers) ?? 0
  const seq = numClaim(byKey, SWAP_REPUTATION_CLAIM_KEYS.seq) ?? fills + misses + declines + refunded
  const prevRaw = byKey.get(SWAP_REPUTATION_CLAIM_KEYS.prevBundleHash)
  const prevBundleHash = typeof prevRaw === 'string' && HEX64.test(prevRaw) ? prevRaw.toLowerCase() : undefined
  const distinctAttesters = [...new Set(res.validAttesters.filter((k) => k !== maker))]
  return {
    ok: true,
    summary: {
      maker,
      bundleHash: bundle.bundleHash.toLowerCase(),
      createdAt: bundle.payload.createdAt,
      allDisclosedSettled: res.allDisclosedSettled,
      distinctAttesters,
      fills,
      misses,
      declines,
      refunded,
      distinctTakers,
      fillTimeMedianSec: numClaim(byKey, SWAP_REPUTATION_CLAIM_KEYS.fillTimeMedianSec),
      fillTimeP90Sec: numClaim(byKey, SWAP_REPUTATION_CLAIM_KEYS.fillTimeP90Sec),
      settleTimeMedianSec: numClaim(byKey, SWAP_REPUTATION_CLAIM_KEYS.settleTimeMedianSec),
      settleTimeP90Sec: numClaim(byKey, SWAP_REPUTATION_CLAIM_KEYS.settleTimeP90Sec),
      seq,
      ...(prevBundleHash ? { prevBundleHash } : {}),
    },
  }
}

// ── Aggregation, reconciliation & anti-hiding ─────────────────────────────

function deduplicateObservations(observations: readonly SwapFillObservation[]): SwapFillObservation[] {
  const bySwap = new Map<string, SwapFillObservation>()
  for (const obs of observations) {
    const prev = bySwap.get(obs.swapId)
    if (!prev) {
      bySwap.set(obs.swapId, obs)
      continue
    }
    const prevScore = (prev.evidenceClass === 'settled' ? 2 : 0) + (prev.source === 'local' ? 1 : 0)
    const nextScore = (obs.evidenceClass === 'settled' ? 2 : 0) + (obs.source === 'local' ? 1 : 0)
    if (nextScore > prevScore) bySwap.set(obs.swapId, obs)
  }
  return [...bySwap.values()]
}

function aggregateObservations(maker: string, observations: readonly SwapFillObservation[], now: number): MakerTrackRecord {
  let fills = 0
  let misses = 0
  let declines = 0
  let refunded = 0
  let settledCount = 0
  let unconfirmedCount = 0
  const takers = new Set<string>()
  const fillTimes: number[] = []
  const settleTimes: number[] = []

  for (const obs of observations) {
    if (obs.maker.toLowerCase() !== maker || obs.taker.toLowerCase() === maker) continue
    takers.add(obs.taker.toLowerCase())
    if (obs.evidenceClass === 'settled') settledCount++
    else unconfirmedCount++
    switch (obs.outcome) {
      case 'settled':
        fills++
        if (obs.fillTimeSec !== null) fillTimes.push(obs.fillTimeSec)
        if (obs.settleTimeSec !== null) settleTimes.push(obs.settleTimeSec)
        break
      case 'missed':
        misses++
        break
      case 'declined':
        declines++
        break
      case 'refunded':
        refunded++
        // Maker did lock on time; include its fill time if chain-proven buried.
        if (obs.evidenceClass === 'settled' && obs.fillTimeSec !== null) fillTimes.push(obs.fillTimeSec)
        break
    }
  }
  const totalTracked = fills + misses + declines + refunded
  return {
    maker,
    fills,
    misses,
    declines,
    refunded,
    totalTracked,
    settledCount,
    unconfirmedCount,
    distinctTakers: takers.size,
    fillTimeMedianSec: computeMedian(fillTimes),
    fillTimeP90Sec: computeP90(fillTimes),
    settleTimeMedianSec: computeMedian(settleTimes),
    settleTimeP90Sec: computeP90(settleTimes),
    makerBundleVerified: false,
    suppressionDetected: false,
    evidenceClass: settledCount > 0 ? 'settled' : unconfirmedCount > 0 ? 'unconfirmed' : 'none',
    updatedAt: now,
  }
}

/**
 * Compute one maker's verified track record by merging local swap facts,
 * taker-signed attestations, and (optionally) the maker's own selective
 * reputation bundle. Anti-hiding: a maker's self-bundle can never lower
 * verified misses/declines, and omitting a verified miss or rolling back a
 * prior bundle sets `suppressionDetected = true`.
 */
export function computeMakerTrackRecord(
  makerIdentityKey: string,
  inputs: {
    localObservations?: readonly SwapFillObservation[]
    attestations?: readonly unknown[]
    makerBundle?: SelectiveReputationBundle | null
    previousMakerBundle?: SelectiveReputationBundle | null
    requireSettledOnly?: boolean
    now?: number
  },
): MakerTrackRecord {
  const maker = makerIdentityKey.toLowerCase()
  const now = inputs.now ?? Date.now()
  const observations: SwapFillObservation[] = []

  for (const obs of inputs.localObservations ?? []) {
    if (obs.maker.toLowerCase() !== maker || obs.taker.toLowerCase() === maker) continue
    if (inputs.requireSettledOnly && obs.evidenceClass !== 'settled') continue
    observations.push(obs)
  }
  for (const raw of inputs.attestations ?? []) {
    const checked = verifySwapFillAttestation(raw, { requireSettledOnly: inputs.requireSettledOnly })
    if (!checked.ok) continue
    if (checked.observation.maker !== maker) continue
    observations.push(checked.observation)
  }

  const dedup = deduplicateObservations(observations)
  const record = aggregateObservations(maker, dedup, now)

  const verifiedCurrent = inputs.makerBundle
    ? verifyMakerReputationBundle(inputs.makerBundle)
    : null
  const verifiedPrev = inputs.previousMakerBundle
    ? verifyMakerReputationBundle(inputs.previousMakerBundle)
    : null

  if (verifiedCurrent?.ok && verifiedCurrent.summary.maker === maker) {
    const s = verifiedCurrent.summary
    record.makerBundleVerified = true
    record.makerBundleHash = s.bundleHash

    // Anti-hiding rule 1: maker cannot report fewer misses than verified taker-signed / local misses.
    if (s.misses < record.misses) {
      record.suppressionDetected = true
      record.suppressionReason = `Maker bundle reports ${s.misses} missed fill(s), but ${record.misses} verified miss(es) exist.`
    }
    // Anti-hiding rule 2: maker cannot roll back a prior verified bundle to drop misses or history.
    if (verifiedPrev?.ok && verifiedPrev.summary.maker === maker) {
      const prev = verifiedPrev.summary
      if (s.misses < prev.misses) {
        record.suppressionDetected = true
        record.suppressionReason = 'Maker bundle lowered its previously signed miss count.'
      } else if (s.seq < prev.seq || (s.seq === prev.seq && s.bundleHash !== prev.bundleHash)) {
        record.suppressionDetected = true
        record.suppressionReason = 'Maker bundle broke its monotonic sequence chain.'
      }
    }

    // When no individual attestations are available yet, accept a counterparty-attested settled bundle as baseline.
    // An unattested self-only maker bundle can never manufacture positive reputation.
    if (
      record.totalTracked === 0 &&
      !record.suppressionDetected &&
      s.distinctAttesters.length > 0 &&
      (!inputs.requireSettledOnly || s.allDisclosedSettled)
    ) {
      record.fills = s.fills
      record.misses = s.misses
      record.declines = s.declines
      record.refunded = s.refunded
      record.totalTracked = s.fills + s.misses + s.declines + s.refunded
      record.distinctTakers = Math.max(s.distinctTakers, s.distinctAttesters.length)
      record.fillTimeMedianSec = s.fillTimeMedianSec
      record.fillTimeP90Sec = s.fillTimeP90Sec
      record.settleTimeMedianSec = s.settleTimeMedianSec
      record.settleTimeP90Sec = s.settleTimeP90Sec
      if (s.allDisclosedSettled) {
        record.settledCount = record.totalTracked
        record.evidenceClass = record.totalTracked > 0 ? 'settled' : 'none'
      } else {
        record.unconfirmedCount = record.totalTracked
        record.evidenceClass = record.totalTracked > 0 ? 'unconfirmed' : 'none'
      }
    } else if (s.misses > record.misses) {
      // A maker admitting more misses than this wallet saw directly is a conservative lower bound on misses.
      record.misses = s.misses
      record.totalTracked = record.fills + record.misses + record.declines + record.refunded
    }
  }

  return record
}

// ── Direct-offer ranking tiebreaker ───────────────────────────────────────

function reliabilityTier(r: MakerTrackRecord | undefined): number {
  if (!r || r.totalTracked === 0) return 1 // neutral / new maker
  if (r.suppressionDetected) return 2 // suppressed / dishonest bundle
  const decided = r.fills + r.misses
  if (decided === 0) return 1 // only declines/refunds so far
  if (r.fills === 0 && r.misses > 0) return 2 // only misses
  // Proven reliable when settled fills exist and miss rate < 25%.
  if (r.evidenceClass === 'settled' && r.misses * 4 < decided) return 0
  if (r.misses * 4 >= decided) return 2
  return 1
}

function compareNullableAsc(a: number | null | undefined, b: number | null | undefined): number {
  if (a == null && b == null) return 0
  if (a == null) return 1
  if (b == null) return -1
  return a - b
}

/**
 * Deterministic tiebreaker for two direct offers with equal `net` payout.
 * Never overrides higher `net` or the `net >= exolix` backstop rule.
 * Negative means `a` ranks ahead of `b`.
 */
export function compareMakerTrackRecord(a: MakerTrackRecord | undefined, b: MakerTrackRecord | undefined): number {
  const tierA = reliabilityTier(a)
  const tierB = reliabilityTier(b)
  if (tierA !== tierB) return tierA - tierB
  if (!a && !b) return 0
  if (!a) return 1
  if (!b) return -1

  // Non-suppressed always ahead of suppressed within tier 2.
  if (a.suppressionDetected !== b.suppressionDetected) return a.suppressionDetected ? 1 : -1

  // Exact integer cross-multiplication for lower miss ratio: misses / (fills + misses).
  const decA = a.fills + a.misses
  const decB = b.fills + b.misses
  if (decA > 0 && decB > 0) {
    const diff = a.misses * decB - b.misses * decA
    if (diff !== 0) return diff
  }

  // Faster median fill time, then faster p90 fill time.
  const medDiff = compareNullableAsc(a.fillTimeMedianSec, b.fillTimeMedianSec)
  if (medDiff !== 0) return medDiff
  const p90Diff = compareNullableAsc(a.fillTimeP90Sec, b.fillTimeP90Sec)
  if (p90Diff !== 0) return p90Diff

  // More distinct counterparties, then more settled fills.
  if (a.distinctTakers !== b.distinctTakers) return b.distinctTakers - a.distinctTakers
  if (a.fills !== b.fills) return b.fills - a.fills
  return 0
}

// ── Display formatting ────────────────────────────────────────────────────

export function formatFillDuration(seconds: number | null | undefined): string {
  if (seconds == null || !Number.isFinite(seconds) || seconds < 0) return '—'
  if (seconds < 60) return '< 1m'
  if (seconds < 3600) return `${Math.round(seconds / 60)}m`
  const hours = seconds / 3600
  return hours < 10 ? `${hours.toFixed(1)}h` : `${Math.round(hours)}h`
}

export type MakerRecordTone = 'fast' | 'normal' | 'caution' | 'new'

export type MakerRecordDisplay = {
  tone: MakerRecordTone
  compact: string
  speed: string
  counts: string
  verification: string
  warning: string | null
}

export function describeMakerTrackRecord(record: MakerTrackRecord | null | undefined): MakerRecordDisplay {
  if (!record || record.totalTracked === 0) {
    return {
      tone: 'new',
      compact: 'New maker · no verified fills yet',
      speed: 'No verified fills yet',
      counts: '0 fills',
      verification: 'No chain-verified history yet',
      warning: null,
    }
  }
  const countParts = [`${record.fills} ${record.fills === 1 ? 'fill' : 'fills'}`]
  if (record.misses > 0) countParts.push(`${record.misses} missed`)
  if (record.declines > 0) countParts.push(`${record.declines} declined`)
  if (record.refunded > 0) countParts.push(`${record.refunded} refunded`)
  const counts = countParts.join(' · ')

  const speedParts: string[] = []
  if (record.fillTimeMedianSec !== null) speedParts.push(`Median ${formatFillDuration(record.fillTimeMedianSec)}`)
  if (record.fillTimeP90Sec !== null) speedParts.push(`p90 ${formatFillDuration(record.fillTimeP90Sec)}`)
  const speed = speedParts.length > 0 ? speedParts.join(' · ') : 'No fill-time samples'

  const compactParts: string[] = []
  if (record.fillTimeMedianSec !== null) compactParts.push(`~${formatFillDuration(record.fillTimeMedianSec)} fill`)
  compactParts.push(counts)
  if (record.suppressionDetected) compactParts.push('Unreported miss')
  else if (record.evidenceClass === 'unconfirmed') compactParts.push('Unconfirmed')

  const decided = record.fills + record.misses
  let tone: MakerRecordTone = 'normal'
  if (record.suppressionDetected || (record.misses > 0 && (record.fills === 0 || record.misses * 4 >= decided))) {
    tone = 'caution'
  } else if (record.fills > 0 && record.misses === 0 && record.evidenceClass === 'settled' && (record.fillTimeMedianSec ?? Infinity) <= 1800) {
    tone = 'fast'
  }

  const verification =
    record.evidenceClass === 'settled'
      ? `Chain-verified (${record.settledCount} settled${record.distinctTakers > 0 ? ` · ${record.distinctTakers} ${record.distinctTakers === 1 ? 'taker' : 'takers'}` : ''})`
      : `Unconfirmed evidence only (${record.unconfirmedCount})`

  const warning = record.suppressionDetected
    ? record.suppressionReason ?? 'Maker reputation bundle omitted verified missed fill(s).'
    : record.misses > 0
      ? `This maker missed ${record.misses} of ${decided} verified take${decided === 1 ? '' : 's'}. If they do not lock within 28 hours, your coins refund after 3 days.`
      : null

  return {
    tone,
    compact: compactParts.join(' · '),
    speed,
    counts,
    verification,
    warning,
  }
}
