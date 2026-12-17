import { storageRegistry } from '../../storage/registry'
import { accountLocalKey } from '../accountLocalKeys'
import { durableGetItem, durableSetItem } from '../durableStorage'
import type { SelectiveReputationBundle } from '../evidenceBundle'
import { CoinPrivateKey } from '../primitives/coinCrypto'
import type { ActiveWallet } from '../session'
import { timeoutSignal } from '../timing'
import {
  buildMakerReputationBundle,
  computeMakerTrackRecord,
  deriveSwapObservation,
  projectMakerPublicReputationBundle,
  signSwapFillAttestation,
  SWAP_RECORD_BOX,
  verifyMakerReputationBundle,
  verifySwapFillAttestation,
  type MakerTrackRecord,
  type SwapFillAttestation,
  type SwapFillObservation,
} from './makerTrackRecord'
import { swapOfferBookUrl } from './offerBook'
import { readSettleState, type SettleRecord } from './settleStore'

/**
 * Durable local cache, publishing, and BRC-33 peer sharing for swap maker
 * fill-time attestations and selective reputation bundles (BRC-258).
 *
 * Nothing from any remote host is ever trusted: every fetched or boxed
 * attestation and selective reputation bundle is cryptographically verified
 * locally before storage or aggregation. Prior verified maker bundles are
 * retained so rollback or miss-suppression attempts are detected.
 */

const REQUEST_TIMEOUT_MS = 12_000
const MAX_ATTESTATIONS_PER_MAKER = 200

export type TrackRecordStoreState = {
  v: 1
  /** Verified taker-signed attestations indexed by swapId. */
  attestations: Record<string, SwapFillAttestation>
  /** Latest verified selective reputation bundle per maker identity key. */
  makerBundles: Record<string, SelectiveReputationBundle>
  /** Previously seen verified bundle per maker, kept to detect miss/sequence rollbacks. */
  previousMakerBundles: Record<string, SelectiveReputationBundle>
  /** Signed taker attestations waiting to be published to the offer-book relay. */
  pendingPublish: Record<string, SwapFillAttestation>
  /** Monotonic sequence counter for this account's own maker selective reputation bundle. */
  ownBundleSeq?: number
  /** Hash of this account's last published maker selective reputation bundle. */
  ownLastBundleHash?: string
}

const key = () => accountLocalKey(storageRegistry.swapTrackRecord.key)
const listeners = new Set<() => void>()

function emptyState(): TrackRecordStoreState {
  return { v: 1, attestations: {}, makerBundles: {}, previousMakerBundles: {}, pendingPublish: {} }
}

export function readTrackRecordStore(): TrackRecordStoreState {
  try {
    const raw = durableGetItem(key())
    if (!raw) return emptyState()
    const parsed = JSON.parse(raw) as Partial<TrackRecordStoreState>
    return {
      v: 1,
      attestations: parsed.attestations ?? {},
      makerBundles: parsed.makerBundles ?? {},
      previousMakerBundles: parsed.previousMakerBundles ?? {},
      pendingPublish: parsed.pendingPublish ?? {},
      ...(typeof parsed.ownBundleSeq === 'number' ? { ownBundleSeq: parsed.ownBundleSeq } : {}),
      ...(typeof parsed.ownLastBundleHash === 'string' ? { ownLastBundleHash: parsed.ownLastBundleHash } : {}),
    }
  } catch {
    return emptyState()
  }
}

export function writeTrackRecordStore(state: TrackRecordStoreState): void {
  const json = JSON.stringify(state)
  if (json === durableGetItem(key())) return
  durableSetItem(key(), json)
  for (const listener of listeners) listener()
}

export function subscribeTrackRecords(listener: () => void): () => void {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

/** Verify and store an attestation locally; returns true if newly added or upgraded. */
export function ingestVerifiedAttestation(raw: unknown): boolean {
  const checked = verifySwapFillAttestation(raw)
  if (!checked.ok) return false
  const att = checked.attestation
  const state = readTrackRecordStore()
  const existing = state.attestations[att.swapId]
  if (existing) {
    const upgrade = existing.evidenceClass !== 'settled' && att.evidenceClass === 'settled'
    const gainedCounterSig = !existing.makerSig && !!att.makerSig
    if (!upgrade && !gainedCounterSig) return false
  }
  state.attestations[att.swapId] = att
  pruneMakerAttestations(state, att.offer.maker.toLowerCase())
  writeTrackRecordStore(state)
  return true
}

/** Verify and store a maker's selective reputation bundle, preserving the previous verified snapshot for rollback detection. */
export function ingestVerifiedMakerBundle(bundle: SelectiveReputationBundle): boolean {
  const checked = verifyMakerReputationBundle(bundle)
  if (!checked.ok) return false
  const maker = checked.summary.maker
  const state = readTrackRecordStore()
  const current = state.makerBundles[maker]
  if (current && current.bundleHash.toLowerCase() === checked.summary.bundleHash) return false
  if (current) {
    state.previousMakerBundles[maker] = current
  }
  state.makerBundles[maker] = bundle
  writeTrackRecordStore(state)
  return true
}

function pruneMakerAttestations(state: TrackRecordStoreState, maker: string): void {
  const entries = Object.entries(state.attestations)
    .filter(([, a]) => a.offer.maker.toLowerCase() === maker)
    .sort(([, a], [, b]) => b.createdAt - a.createdAt)
  if (entries.length <= MAX_ATTESTATIONS_PER_MAKER) return
  // Keep all missed attestations first so misses can never be evicted by fast-fill flood.
  const kept = new Set<string>()
  for (const [id, a] of entries) {
    if (a.outcome === 'missed' && kept.size < MAX_ATTESTATIONS_PER_MAKER) kept.add(id)
  }
  for (const [id] of entries) {
    if (kept.size >= MAX_ATTESTATIONS_PER_MAKER) break
    kept.add(id)
  }
  for (const [id] of entries) {
    if (!kept.has(id)) delete state.attestations[id]
  }
}

/** Local verified observations derived from this wallet's own `swapSettle` records. */
export function localSwapObservations(maker?: string): SwapFillObservation[] {
  const target = maker?.toLowerCase()
  const out: SwapFillObservation[] = []
  for (const record of Object.values(readSettleState().swaps)) {
    const obs = deriveSwapObservation(record)
    if (!obs) continue
    if (target && obs.maker !== target) continue
    out.push(obs)
  }
  return out
}

/** Compute verified maker track records from local swaps + cached verified peer attestations & bundles. */
export function computeLocalMakerTrackRecords(
  makers: readonly string[],
  opts: { requireSettledOnly?: boolean; now?: number } = {},
): Map<string, MakerTrackRecord> {
  const store = readTrackRecordStore()
  const localObs = localSwapObservations()
  const attestations = Object.values(store.attestations)
  const result = new Map<string, MakerTrackRecord>()
  for (const rawMaker of makers) {
    const maker = rawMaker.toLowerCase()
    if (!maker || result.has(maker)) continue
    result.set(
      maker,
      computeMakerTrackRecord(maker, {
        localObservations: localObs,
        attestations,
        makerBundle: store.makerBundles[maker] ?? null,
        previousMakerBundle: store.previousMakerBundles[maker] ?? null,
        requireSettledOnly: opts.requireSettledOnly,
        now: opts.now,
      }),
    )
  }
  return result
}

export type TrackRecordTransportDeps = {
  fetch?: typeof fetch
  now?: () => number
}

/**
 * Fetch relayed attestations and maker reputation bundles for `makers` from
 * the offer-book host, verify every item locally (dropping anything invalid),
 * persist verified items, and return the merged verified `MakerTrackRecord` map.
 */
export async function loadVerifiedMakerTrackRecords(
  makers: readonly string[],
  deps: TrackRecordTransportDeps & { requireSettledOnly?: boolean } = {},
): Promise<{ records: Map<string, MakerTrackRecord>; degraded: boolean }> {
  const unique = [...new Set(makers.map((m) => m.trim().toLowerCase()).filter(Boolean))]
  if (unique.length === 0) return { records: new Map(), degraded: false }
  let degraded = false
  try {
    const query = new URLSearchParams({ makers: unique.join(',') })
    const res = await (deps.fetch ?? fetch)(swapOfferBookUrl(`/records?${query}`), {
      headers: { Accept: 'application/json' },
      cache: 'no-store',
      signal: timeoutSignal(REQUEST_TIMEOUT_MS),
    })
    if (res.ok) {
      const body = (await res.json().catch(() => null)) as {
        records?: unknown
        attestations?: unknown
        reputationBundles?: unknown
      } | null
      const items = Array.isArray(body?.attestations)
        ? body.attestations
        : Array.isArray(body?.records)
          ? body.records
          : []
      for (const item of items) ingestVerifiedAttestation(item)
      if (Array.isArray(body?.reputationBundles)) {
        for (const bundle of body.reputationBundles) {
          if (bundle && typeof bundle === 'object') {
            ingestVerifiedMakerBundle(bundle as SelectiveReputationBundle)
          }
        }
      }
    } else if (res.status !== 404 && res.status !== 405) {
      degraded = true
    }
  } catch {
    degraded = true
  }
  return {
    records: computeLocalMakerTrackRecords(unique, {
      requireSettledOnly: deps.requireSettledOnly,
      now: deps.now?.(),
    }),
    degraded,
  }
}

/** Post one signed taker attestation to the offer-book relay; true if accepted or permanently refused. */
export async function postSwapAttestation(
  attestation: SwapFillAttestation,
  deps: TrackRecordTransportDeps = {},
): Promise<'published' | 'unsupported' | 'retry'> {
  try {
    const res = await (deps.fetch ?? fetch)(swapOfferBookUrl('/records'), {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', Accept: 'application/json' },
      body: JSON.stringify({ attestation }),
      signal: timeoutSignal(REQUEST_TIMEOUT_MS),
    })
    if (res.ok) return 'published'
    if (res.status === 404 || res.status === 405) return 'unsupported'
    if (res.status === 400 || res.status === 409) return 'published'
    return 'retry'
  } catch {
    return 'retry'
  }
}

/** Post a maker's selective reputation bundle to the offer-book relay. */
export async function postMakerReputationBundle(
  bundle: SelectiveReputationBundle,
  deps: TrackRecordTransportDeps = {},
): Promise<'published' | 'unsupported' | 'retry'> {
  try {
    const res = await (deps.fetch ?? fetch)(swapOfferBookUrl('/reputation'), {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', Accept: 'application/json' },
      body: JSON.stringify({ bundle }),
      signal: timeoutSignal(REQUEST_TIMEOUT_MS),
    })
    if (res.ok) return 'published'
    if (res.status === 404 || res.status === 405) return 'unsupported'
    if (res.status === 400) return 'published'
    return 'retry'
  } catch {
    return 'retry'
  }
}

/**
 * Record a finalized swap into the track record store:
 * - Taker: signs `SwapFillAttestation`, stores it locally, queues publishing to
 *   the offer-book relay, and sends a BRC-78 sealed copy to the maker's
 *   `swap-record` BRC-33 box.
 * - Maker: rebuilds and publishes its own `SelectiveReputationBundle`
 *   (monotonic `seq` + `prevBundleHash` chain, including all verified misses).
 */
export async function publishFinalizedSwapTrackRecord(
  active: ActiveWallet,
  record: SettleRecord,
  deps: TrackRecordTransportDeps = {},
): Promise<void> {
  const root = CoinPrivateKey.fromHex(active.rootKeyHex)
  if (record.role === 'taker') {
    const att = signSwapFillAttestation(record, root, { now: deps.now?.() })
    if (!att) return
    const state = readTrackRecordStore()
    state.attestations[att.swapId] = att
    state.pendingPublish[att.swapId] = att
    writeTrackRecordStore(state)
    const posted = await postSwapAttestation(att, deps)
    if (posted === 'published') {
      const next = readTrackRecordStore()
      delete next.pendingPublish[att.swapId]
      writeTrackRecordStore(next)
    }
    // Best-effort peer delivery to maker's BRC-33 `swap-record` box so maker can countersign / anchor.
    try {
      const { sendSealedToPeerBox } = await import('../messageTransport')
      await sendSealedToPeerBox(
        active.rootKeyHex,
        att.offer.maker,
        SWAP_RECORD_BOX,
        JSON.stringify({ t: 'attestation', attestation: att }),
      )
    } catch {
      // Peer box delivery is best-effort; relay + local store retain the signed attestation.
    }
    return
  }

  // Maker side: rebuild own selective reputation bundle monotonically.
  const maker = active.identityKey.toLowerCase()
  const localObs = localSwapObservations(maker)
  const store = readTrackRecordStore()
  const peerObs: SwapFillObservation[] = []
  for (const att of Object.values(store.attestations)) {
    const checked = verifySwapFillAttestation(att)
    if (checked.ok && checked.observation.maker === maker) peerObs.push(checked.observation)
  }
  const allObs = [...localObs, ...peerObs]
  if (allObs.length === 0) return
  const seq = (store.ownBundleSeq ?? 0) + 1
  const full = buildMakerReputationBundle({
    makerRootKeyHex: active.rootKeyHex,
    makerIdentityKey: maker,
    observations: allObs,
    seq,
    ...(store.ownLastBundleHash ? { prevBundleHash: store.ownLastBundleHash } : {}),
    createdAt: deps.now?.(),
  })
  const selective = projectMakerPublicReputationBundle(full)
  const next = readTrackRecordStore()
  if (next.makerBundles[maker]) next.previousMakerBundles[maker] = next.makerBundles[maker]!
  next.makerBundles[maker] = selective
  next.ownBundleSeq = seq
  next.ownLastBundleHash = selective.bundleHash
  writeTrackRecordStore(next)
  await postMakerReputationBundle(selective, deps)
}

/** Retry publishing any queued taker attestations and drain BRC-33 box `swap-record`. */
export async function flushPendingTrackRecords(
  active: ActiveWallet,
  deps: TrackRecordTransportDeps = {},
): Promise<{ published: number; received: number }> {
  let published = 0
  let received = 0
  const state = readTrackRecordStore()
  const pending = Object.values(state.pendingPublish)
  for (const att of pending) {
    const res = await postSwapAttestation(att, deps)
    if (res === 'published') {
      const cur = readTrackRecordStore()
      delete cur.pendingPublish[att.swapId]
      writeTrackRecordStore(cur)
      published++
    } else if (res === 'unsupported') {
      break
    }
  }
  try {
    const { acknowledgeOwnBox, listSealedOwnBox } = await import('../messageTransport')
    const inbox = await listSealedOwnBox(active.rootKeyHex, SWAP_RECORD_BOX)
    if (inbox && inbox.length > 0) {
      const acks: string[] = []
      for (const msg of inbox) {
        if (msg.messageId) acks.push(msg.messageId)
        if (!msg.plaintext) continue
        try {
          const parsed = JSON.parse(msg.plaintext) as { t?: string; attestation?: unknown; bundle?: unknown }
          if (parsed.t === 'attestation' && ingestVerifiedAttestation(parsed.attestation)) received++
          if (parsed.t === 'reputation-bundle' && parsed.bundle && typeof parsed.bundle === 'object') {
            if (ingestVerifiedMakerBundle(parsed.bundle as SelectiveReputationBundle)) received++
          }
        } catch {
          // Ignore malformed peer messages.
        }
      }
      if (acks.length > 0) await acknowledgeOwnBox(active.rootKeyHex, SWAP_RECORD_BOX, acks)
    }
  } catch {
    // Box read is best-effort.
  }
  return { published, received }
}
