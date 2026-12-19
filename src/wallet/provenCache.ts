/**
 * Verified-authenticity flags per outpoint.
 *
 * A BRC-150 v2 remittance carries the BEEF that proves tip → origin, and that
 * blob runs to ~400k characters per item. Pulling it for a whole basket and
 * verifying every entry on each list is what made the app run out of memory once
 * a wallet held real ordinals, so listing never touches provenance now.
 *
 * Verification happens on demand for one outpoint at a time, and the answer is
 * recorded here. A given outpoint's remittance can never change — it is fixed by
 * the transaction that created it — so a stored verdict stays valid, including
 * across restarts.
 */
import { durableGetItem, durableSetItem } from './durableStorage'
import { storageRegistry } from '../storage/registry'

const KEY = storageRegistry.collectableProven.key
const LEGACY_KEY = storageRegistry.collectableProvenLegacy.key
const ORIGIN_KEY = storageRegistry.collectableOrigins.key
const MAX_ENTRIES = 2_000

export type AuthenticityTier = 'brc150' | 'unproven'

export type ProvenVerdict = {
  tier: AuthenticityTier
  /** Immutable origin script commitment (BRC-150 origin pin). */
  originScriptHash?: string
  /**
   * Origin established by verified BEEF, not by a sender's claim.
   *
   * Only a lineage proof writes this. It outranks remittance and indexer answers
   * wherever an origin is displayed or passed on, because it is the only one
   * backed by transactions the wallet checked itself.
   */
  origin?: string
  /**
   * The tip→origin outpoints this proof walked, newest first.
   *
   * Stored because discovery is the costly half of a walk: each hop's parent is
   * unknown until its transaction is fetched, so finding the path is N serial
   * round trips. Re-proving a known path is N parallel fetches that mostly hit
   * the BEEF cache. Keeping it lets a later send rebuild remittance instead of
   * shipping the item bare and making the receiver repeat the discovery.
   *
   * Outpoints only — the BEEF itself runs to ~400k characters per item, and
   * this store is synchronous IPC mirrored into localStorage.
   */
  path?: string[]
  verifiedAt: number
}

export function isProvenTier(tier: AuthenticityTier): boolean {
  return tier === 'brc150'
}

/** Proven tiers never move backwards to unproven / weaker proofs. */
export function canAcceptVerdict(
  current: AuthenticityTier,
  next: AuthenticityTier,
): boolean {
  if (isProvenTier(current) && !isProvenTier(next)) return false
  return true
}

let verdicts: Map<string, ProvenVerdict> | null = null
let originCommitments: Map<string, string> | null = null

function load(): Map<string, ProvenVerdict> {
  if (verdicts) return verdicts
  verdicts = new Map()
  try {
    const raw = durableGetItem(KEY)
    if (raw) {
      const parsed = JSON.parse(raw) as Record<string, unknown>
      for (const [outpoint, value] of Object.entries(parsed)) {
        if (!value || typeof value !== 'object' || Array.isArray(value)) continue
        const candidate = value as Record<string, unknown>
        // Legacy `brc156` verdicts were cryptographic origin pins — read them
        // forward as BRC-150 (the only proven tier now). Drop anything else.
        let tier: AuthenticityTier
        if (candidate.tier === 'brc156' || candidate.tier === 'brc150') {
          tier = 'brc150'
        } else if (candidate.tier === 'unproven') {
          tier = 'unproven'
        } else {
          continue
        }
        verdicts.set(key(outpoint), {
          tier,
          originScriptHash:
            typeof candidate.originScriptHash === 'string'
              ? candidate.originScriptHash
              : undefined,
          origin: typeof candidate.origin === 'string' ? candidate.origin : undefined,
          path:
            Array.isArray(candidate.path) &&
            candidate.path.every((x) => typeof x === 'string')
              ? (candidate.path as string[])
              : undefined,
          verifiedAt:
            typeof candidate.verifiedAt === 'number' ? candidate.verifiedAt : 0,
        })
      }
    } else {
      // A v1 `true` came from the old shape-only verifier, so it cannot be
      // promoted into a cryptographic BRC-150 tier. Drop it and re-verify.
      // Negative verdicts remain safe cache entries.
      const legacy = durableGetItem(LEGACY_KEY)
      if (legacy) {
        const parsed = JSON.parse(legacy) as Record<string, unknown>
        for (const [outpoint, value] of Object.entries(parsed)) {
          if (value !== false) continue
          verdicts.set(key(outpoint), {
            tier: 'unproven',
            verifiedAt: 0,
          })
        }
      }
    }
  } catch {
    // A corrupt blob must not stop items listing.
  }
  return verdicts
}

function persist(map: Map<string, ProvenVerdict>): void {
  try {
    durableSetItem(KEY, JSON.stringify(Object.fromEntries(map)))
  } catch {
    // Optimisation only.
  }
}

function key(outpoint: string): string {
  return outpoint.trim().toLowerCase().replace(/_(\d+)$/, '.$1')
}

function originKey(origin: string): string {
  return origin.trim().toLowerCase().replace(/\.(\d+)$/, '_$1')
}

function loadOriginCommitments(): Map<string, string> {
  if (originCommitments) return originCommitments
  originCommitments = new Map()
  try {
    const raw = durableGetItem(ORIGIN_KEY)
    if (!raw) return originCommitments
    const parsed = JSON.parse(raw) as Record<string, unknown>
    for (const [origin, hash] of Object.entries(parsed)) {
      if (typeof hash === 'string' && /^[0-9a-f]{64}$/i.test(hash)) {
        originCommitments.set(originKey(origin), hash.toLowerCase())
      }
    }
  } catch {
    // A corrupt optimisation cache must not block verification.
  }
  return originCommitments
}

export function getOriginCommitment(origin: string): string | null {
  return loadOriginCommitments().get(originKey(origin)) ?? null
}

export function rememberOriginCommitment(origin: string, scriptHash: string): void {
  if (!/^[0-9a-f]{64}$/i.test(scriptHash)) {
    throw new Error('Invalid origin script commitment')
  }
  const map = loadOriginCommitments()
  const k = originKey(origin)
  const normalized = scriptHash.toLowerCase()
  const existing = map.get(k)
  if (existing && existing !== normalized) {
    throw new Error('Origin script commitment changed')
  }
  map.set(k, normalized)
  durableSetItem(ORIGIN_KEY, JSON.stringify(Object.fromEntries(map)))
}

/** Last recorded verdict. False when never verified — never a claim of forgery. */
export function isItemProven(outpoint: string): boolean {
  return load().get(key(outpoint))?.tier === 'brc150'
}

export function hasProvenVerdict(outpoint: string): boolean {
  return load().has(key(outpoint))
}

export function getProvenVerdict(outpoint: string): ProvenVerdict | null {
  return load().get(key(outpoint)) ?? null
}

export function rememberProvenVerdict(
  outpoint: string,
  verdict: boolean | AuthenticityTier | ProvenVerdict,
): void {
  const map = load()
  const k = key(outpoint)
  const normalized: ProvenVerdict =
    typeof verdict === 'boolean'
      ? { tier: verdict ? 'brc150' : 'unproven', verifiedAt: Date.now() }
      : typeof verdict === 'string'
        ? { tier: verdict, verifiedAt: Date.now() }
        : verdict
  const existing = map.get(k)
  // Monotonic authenticity: never let a transient ladder miss erase BRC-150.
  if (existing && !canAcceptVerdict(existing.tier, normalized.tier)) {
    return
  }
  // Prefer keeping a proven origin when a later write omits it.
  const merged: ProvenVerdict = {
    ...normalized,
    origin: normalized.origin ?? existing?.origin,
    originScriptHash: normalized.originScriptHash ?? existing?.originScriptHash,
    path: normalized.path ?? existing?.path,
    verifiedAt: normalized.verifiedAt || Date.now(),
  }
  map.delete(k)
  map.set(k, merged)
  if (map.size > MAX_ENTRIES) {
    const drop = map.size - MAX_ENTRIES
    let i = 0
    for (const existingKey of map.keys()) {
      if (i++ >= drop) break
      map.delete(existingKey)
    }
  }
  persist(map)
}

/**
 * Paint authenticity from the durable verdict store — list cache alone can
 * still say `unproven` after a prior session proved the tip.
 */
export function authenticityFromProvenCache(outpoint: string): {
  authenticity: AuthenticityTier
  proven: boolean
} {
  const verdict = getProvenVerdict(outpoint)
  if (!verdict) return { authenticity: 'unproven', proven: false }
  return {
    authenticity: verdict.tier,
    proven: isProvenTier(verdict.tier),
  }
}

/** True when a cryptographically proven tier is already on disk. */
export function hasProvenTier(outpoint: string): boolean {
  return getProvenVerdict(outpoint)?.tier === 'brc150'
}

const GENESIS_KEY = storageRegistry.collectableGenesisAttempts.key
/**
 * How long a failed lineage walk is left alone.
 *
 * A walk costs a fetch per hop, so retrying on every list would be far worse
 * than the missing badge it is trying to earn. A day is short enough that a hop
 * which was simply unmined at the time gets another chance.
 */
export const GENESIS_RETRY_MS = 24 * 60 * 60_000
/**
 * Bump when the lineage walk learns to prove tips it used to reject. Failures
 * an older walk recorded are walked again at once instead of waiting out their
 * pin, so a fix reaches items the old walk gave up on the same session.
 */
export const GENESIS_WALK_VERSION = 2
/**
 * Transient network / indexer misses. Long enough that boot + panel open do
 * not re-walk the same stuck tip every session; short enough a brief outage
 * does not leave a receivable item Unverified until tomorrow.
 */
export const GENESIS_UNAVAILABLE_RETRY_MS = 60 * 60_000
const GENESIS_MAX_ENTRIES = 500

/**
 * Why the last lineage walk for a tip did not produce a proof.
 *
 * `invalid` is a verdict about the item — the chain says it cannot be proven.
 * Everything else is a verdict about the attempt, and is worth retrying. Keeping
 * them apart is the difference between telling someone their item is stuck and
 * telling them it is unprovable.
 */
export type GenesisFailureKind = 'aborted' | 'unavailable' | 'overBudget' | 'invalid'

/**
 * Indexer/chain answers that will not change with another hop fetch this hour.
 * Pin these for the full day so the queue is not monopolised by one dead tip.
 */
export function isPermanentGenesisMiss(reason: string): boolean {
  const text = reason.trim()
  if (!text) return false
  return (
    /must be valid transaction on chain/i.test(text) ||
    /WERR_INVALID_PARAMETER/i.test(text) ||
    /txid .* parameter must be valid/i.test(text) ||
    /no such (transaction|output)/i.test(text) ||
    /transaction not found/i.test(text)
  )
}

export function genesisRetryMsFor(
  kind: GenesisFailureKind | null | undefined,
  reason = '',
): number {
  // A walk the wallet stopped (a send, a newer list read) learned nothing about
  // the item. Waiting a day on it stranded imported tips unverified.
  if (kind === 'aborted') return 0
  if (kind === 'invalid' || isPermanentGenesisMiss(reason)) {
    return GENESIS_RETRY_MS
  }
  if (kind === 'unavailable' || kind === 'overBudget') {
    return GENESIS_UNAVAILABLE_RETRY_MS
  }
  return GENESIS_RETRY_MS
}

let genesisAttempts: Map<string, number> | null = null

function loadGenesisAttempts(): Map<string, number> {
  if (genesisAttempts) return genesisAttempts
  genesisAttempts = new Map()
  try {
    const raw = durableGetItem(GENESIS_KEY)
    if (!raw) return genesisAttempts
    const parsed = JSON.parse(raw) as Record<string, unknown>
    for (const [outpoint, at] of Object.entries(parsed)) {
      if (typeof at === 'number') genesisAttempts.set(key(outpoint), at)
    }
  } catch {
    // Losing the record costs one extra walk, not correctness.
  }
  return genesisAttempts
}

/**
 * How long a proven-but-pathless tip waits between attempts to recover its path.
 *
 * Shorter than {@link GENESIS_RETRY_MS} because this walk is expected to succeed
 * the first time — the tip is already known genuine, so only a network miss can
 * stop it, and one miss should not cost a day of sending items bare. Success
 * writes the path and retires the tip from this queue for good.
 */
export const GENESIS_PATH_BACKFILL_MS = 60 * 60_000

/**
 * True when a tip may be walked back to its inscription now — either to earn a
 * proof it lacks, or to recover the path of a proof recorded without one.
 */
export function shouldAttemptGenesis(
  outpoint: string,
  now = Date.now(),
  retryMs = GENESIS_RETRY_MS,
): boolean {
  const k = key(outpoint)
  const verdict = load().get(k)
  // Proven and knows how: nothing left to learn.
  if (verdict?.tier === 'brc150' && verdict.path?.length) return false
  const failure = loadGenesisFailures().get(k)
  if (failure && failure.walk !== GENESIS_WALK_VERSION) return true
  // Proven but pathless — a send would have to omit remittance and make the
  // receiver walk the lineage over again. One quiet walk buys that back.
  // Unproven tips that just failed a network hop wait the unavailable window
  // instead of monopolising every boot / panel open.
  const wait =
    verdict?.tier === 'brc150'
      ? Math.min(retryMs, GENESIS_PATH_BACKFILL_MS)
      : Math.min(retryMs, genesisRetryMsFor(failure?.kind, failure?.reason ?? ''))
  // Prefer the attempt pin; fall back to the failure timestamp so tips that
  // recorded an unavailable miss before attempts were pinned for that case
  // still cool down across boots instead of re-entering the queue every launch.
  const attempted = loadGenesisAttempts().get(k) ?? failure?.at
  return attempted == null || now - attempted >= wait
}

export function rememberGenesisAttempt(outpoint: string, now = Date.now()): void {
  const map = loadGenesisAttempts()
  const k = key(outpoint)
  map.delete(k)
  map.set(k, now)
  if (map.size > GENESIS_MAX_ENTRIES) {
    let drop = map.size - GENESIS_MAX_ENTRIES
    for (const existing of map.keys()) {
      if (drop-- <= 0) break
      map.delete(existing)
    }
  }
  try {
    durableSetItem(GENESIS_KEY, JSON.stringify(Object.fromEntries(map)))
  } catch {
    // Optimisation only.
  }
}

const GENESIS_FAILURE_KEY = storageRegistry.collectableGenesisFailures.key
const GENESIS_FAILURE_MAX_ENTRIES = 200

export type GenesisFailure = {
  kind: GenesisFailureKind
  reason: string
  at: number
  /** The `GENESIS_WALK_VERSION` that failed; entries from before versioning read as 1. */
  walk: number
}

let genesisFailures: Map<string, GenesisFailure> | null = null

function loadGenesisFailures(): Map<string, GenesisFailure> {
  if (genesisFailures) return genesisFailures
  genesisFailures = new Map()
  try {
    const raw = durableGetItem(GENESIS_FAILURE_KEY)
    if (!raw) return genesisFailures
    const parsed = JSON.parse(raw) as Record<string, unknown>
    for (const [outpoint, value] of Object.entries(parsed)) {
      const entry = value as Partial<GenesisFailure>
      if (typeof entry?.kind !== 'string' || typeof entry?.reason !== 'string') continue
      genesisFailures.set(key(outpoint), {
        kind: entry.kind as GenesisFailureKind,
        reason: entry.reason,
        at: typeof entry.at === 'number' ? entry.at : 0,
        walk: typeof entry.walk === 'number' ? entry.walk : 1,
      })
    }
  } catch {
    // Diagnostics only — losing them costs an explanation, not correctness.
  }
  return genesisFailures
}

function persistGenesisFailures(map: Map<string, GenesisFailure>): void {
  try {
    durableSetItem(GENESIS_FAILURE_KEY, JSON.stringify(Object.fromEntries(map)))
  } catch {
    // Diagnostics only.
  }
}

export function rememberGenesisFailure(
  outpoint: string,
  kind: GenesisFailureKind,
  reason: string,
  now = Date.now(),
): void {
  const map = loadGenesisFailures()
  const k = key(outpoint)
  map.delete(k)
  map.set(k, { kind, reason, at: now, walk: GENESIS_WALK_VERSION })
  if (map.size > GENESIS_FAILURE_MAX_ENTRIES) {
    let drop = map.size - GENESIS_FAILURE_MAX_ENTRIES
    for (const existing of map.keys()) {
      if (drop-- <= 0) break
      map.delete(existing)
    }
  }
  persistGenesisFailures(map)
}

export function getGenesisFailure(outpoint: string): GenesisFailure | null {
  return loadGenesisFailures().get(key(outpoint)) ?? null
}

export function clearGenesisFailure(outpoint: string): void {
  const map = loadGenesisFailures()
  if (!map.delete(key(outpoint))) return
  persistGenesisFailures(map)
}

export type ReplicatedProvenCacheSnapshot = {
  verdicts: Record<string, ProvenVerdict>
  originCommitments: Record<string, string>
}

/**
 * Export only cryptographically proven BRC-150 verdicts and origin commitments
 * for same-vault cross-device replication (compact outcomes only — never raw BEEF
 * or unproven cache noise).
 */
export function exportProvenVerdictsForSync(): ReplicatedProvenCacheSnapshot {
  const verdictsOut: Record<string, ProvenVerdict> = {}
  for (const [op, v] of load().entries()) {
    if (v.tier !== 'brc150') continue
    verdictsOut[op] = {
      tier: 'brc150',
      ...(v.origin ? { origin: v.origin } : {}),
      ...(v.originScriptHash ? { originScriptHash: v.originScriptHash } : {}),
      ...(v.path?.length ? { path: [...v.path] } : {}),
      verifiedAt: v.verifiedAt || 0,
    }
  }
  const commitmentsOut: Record<string, string> = {}
  for (const [origin, hash] of loadOriginCommitments().entries()) {
    commitmentsOut[origin] = hash
  }
  return { verdicts: verdictsOut, originCommitments: commitmentsOut }
}

/**
 * Merge vault-authenticated BRC-150 verdicts from a sibling device of the same
 * vault so this device skips redundant lineage re-validation. Monotonic: ignores
 * non-proven entries, never downgrades local `brc150` verdicts, preserves richer
 * local fields, and clears stale genesis failures for newly-proven tips.
 */
export function importProvenVerdictsFromSync(
  incoming: Partial<ReplicatedProvenCacheSnapshot> | null | undefined,
): { importedVerdicts: number; importedCommitments: number } {
  if (!incoming || typeof incoming !== 'object') {
    return { importedVerdicts: 0, importedCommitments: 0 }
  }
  let importedVerdicts = 0
  let importedCommitments = 0
  if (incoming.originCommitments && typeof incoming.originCommitments === 'object') {
    for (const [origin, hash] of Object.entries(incoming.originCommitments)) {
      if (typeof hash !== 'string' || !/^[0-9a-f]{64}$/i.test(hash)) continue
      const existing = getOriginCommitment(origin)
      if (existing) continue
      try {
        rememberOriginCommitment(origin, hash)
        importedCommitments += 1
      } catch {
        // Never overwrite a conflicting origin script commitment.
      }
    }
  }
  if (incoming.verdicts && typeof incoming.verdicts === 'object') {
    for (const [rawOp, rawVal] of Object.entries(incoming.verdicts)) {
      if (!rawVal || typeof rawVal !== 'object' || Array.isArray(rawVal)) continue
      if (rawVal.tier !== 'brc150') continue
      const k = key(rawOp)
      const prev = getProvenVerdict(k)
      const nextPath =
        Array.isArray(rawVal.path) && rawVal.path.every((x) => typeof x === 'string') && rawVal.path.length > 0
          ? (rawVal.path as string[])
          : undefined
      const nextOrigin = typeof rawVal.origin === 'string' && rawVal.origin.trim() ? rawVal.origin.trim() : undefined
      const nextHash =
        typeof rawVal.originScriptHash === 'string' && /^[0-9a-f]{64}$/i.test(rawVal.originScriptHash)
          ? rawVal.originScriptHash.toLowerCase()
          : undefined
      const upgraded =
        prev?.tier !== 'brc150' ||
        (!prev.origin && Boolean(nextOrigin)) ||
        (!prev.originScriptHash && Boolean(nextHash)) ||
        (!prev.path?.length && Boolean(nextPath))
      if (!upgraded) continue
      rememberProvenVerdict(k, {
        tier: 'brc150',
        origin: prev?.origin ?? nextOrigin,
        originScriptHash: prev?.originScriptHash ?? nextHash,
        path: prev?.path?.length ? prev.path : nextPath,
        verifiedAt:
          typeof rawVal.verifiedAt === 'number' && rawVal.verifiedAt > 0
            ? rawVal.verifiedAt
            : prev?.verifiedAt || Date.now(),
      })
      clearGenesisFailure(k)
      importedVerdicts += 1
    }
  }
  return { importedVerdicts, importedCommitments }
}

export function resetProvenCacheForTests(): void {
  verdicts = null
  originCommitments = null
  genesisAttempts = null
  genesisFailures = null
}
