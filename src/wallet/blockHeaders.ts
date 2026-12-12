import { storageRegistry } from '../storage/registry'
/**
 * Block headers backed by the anchored BSV PoW header chain (`bsvHeaderChain.ts`),
 * with multi-source quorum fallback while the anchored chain catches up.
 *
 * Bringing an ordinal in is a two-step conversation with the chain. First the
 * merkle root is checked — `chainTrackerFallback` handles that. Then, for an
 * internalized transaction, the storage layer records *which block* the proof
 * belongs to via `getHeaderForHeight`.
 *
 * Standalone `selfProving()` is no longer sufficient: headers are verified
 * against the anchored mainnet PoW chain (`previousHash` linkage + cumulative
 * work + `BSV_POW_LIMIT`), and unanchored heights require multi-source quorum
 * agreement across independent providers (failing closed on any conflict).
 */
import { appendAppLog } from './appLog'
import { arcadeV2BaseUrl } from './arcadeV2'
import {
  __resetBsvHeaderChainForTests,
  getBsvHeaderChain,
  verifyBsvHeaderPow,
  type BsvBlockHeader,
} from './bsvHeaderChain'
import { durableGetItem, durableSetItem } from './durableStorage'
import { isNetworkDisabled } from './networkPrefs'
import { DEFAULT_BRC_CLOUD_BASE_URL } from './walletConfig'
import type { Chain } from './vault'

/** Shape `Services.toBinaryBaseBlockHeader` expects, plus the identity fields. */
export type FetchedBlockHeader = BsvBlockHeader

const REQUEST_TIMEOUT_MS = 8_000
const SOURCE_COOLDOWN_MS = 60_000
/** Session + durable cap — mirrors inscriptionCache hit ceiling style. */
const HEADER_CACHE_MAX = 200
/** Durable verified headers so cold start does not re-hit lagging Chain. */
const DURABLE_KEY = storageRegistry.blockHeaders.key
/** HandCash Chain (BRC-CLOUD) often 404s behind tip — demote after streaks. */
const HANDCASH_CHAIN_SOURCE = 'HandCash Chain'
const SOURCE_FAIL_STREAK_DEMOTE = 3
const SOURCE_DEMOTE_MS = 15 * 60_000
/** Number of independent sources required for unanchored quorum when available. */
const UNANCHORED_QUORUM = 2

async function fetchJson(url: string): Promise<Record<string, unknown> | null> {
  if (isNetworkDisabled()) return null
  const controller = new AbortController()
  const timer = setTimeout(() => controller.abort(), REQUEST_TIMEOUT_MS)
  try {
    const res = await fetch(url, {
      signal: controller.signal,
      headers: { Accept: 'application/json' },
    })
    if (!res.ok) return null
    const body: unknown = await res.json()
    return typeof body === 'object' && body !== null ? (body as Record<string, unknown>) : null
  } catch {
    return null
  } finally {
    clearTimeout(timer)
  }
}

function num(body: Record<string, unknown>, key: string): number | null {
  const value = body[key]
  return typeof value === 'number' && Number.isFinite(value) ? value : null
}

function hex32(body: Record<string, unknown>, ...keys: string[]): string | null {
  for (const key of keys) {
    const value = body[key]
    if (typeof value === 'string' && /^[0-9a-fA-F]{64}$/.test(value)) return value.toLowerCase()
  }
  return null
}

/** `bits` arrives as compact-target hex ("182a891d") from both providers. */
function bitsValue(body: Record<string, unknown>): number | null {
  const raw = body.bits
  if (typeof raw === 'number' && Number.isFinite(raw)) return raw
  if (typeof raw === 'string' && /^[0-9a-fA-F]{1,8}$/.test(raw)) return Number.parseInt(raw, 16)
  return null
}

function parseHeader(body: Record<string, unknown> | null, height: number): FetchedBlockHeader | null {
  if (body == null) return null
  const hash = hex32(body, 'hash')
  const previousHash = hex32(body, 'previousblockhash', 'previousBlockHash')
  const merkleRoot = hex32(body, 'merkleroot', 'merkleRoot')
  const version = num(body, 'version')
  const time = num(body, 'time')
  const nonce = num(body, 'nonce')
  const bits = bitsValue(body)
  const reported = num(body, 'height')
  if (
    hash == null ||
    previousHash == null ||
    merkleRoot == null ||
    version == null ||
    time == null ||
    nonce == null ||
    bits == null ||
    reported !== height
  ) {
    return null
  }
  return { height, hash, version, previousHash, merkleRoot, time, bits, nonce }
}

type HeaderSource = {
  name: string
  url: (height: number) => string
}

function sourcesFor(chain: Chain): HeaderSource[] {
  const woc = `https://api.whatsonchain.com/v1/bsv/${chain === 'main' ? 'main' : 'test'}`
  const cloud = DEFAULT_BRC_CLOUD_BASE_URL.replace(/\/+$/, '')
  const arcade = arcadeV2BaseUrl(chain)
  return [
    ...(arcade
      ? [
          {
            name: 'Arcade V2',
            url: (h: number) => `${arcade}/chaintracks/v2/header/height/${h}`,
          },
        ]
      : []),
    ...(chain === 'main'
      ? [
          {
            name: 'HandCash Chain',
            url: (h: number) => `${cloud}/v1/chain/header/${h}`,
          },
          { name: 'Bitails', url: (h: number) => `https://api.bitails.io/block/height/${h}` },
        ]
      : []),
    { name: 'WhatsOnChain', url: (h: number) => `${woc}/block/${h}/header` },
  ]
}

const cache = new Map<string, FetchedBlockHeader>()
const cooldownUntil = new Map<string, number>()
const failStreak = new Map<string, number>()
const inFlight = new Map<string, Promise<FetchedBlockHeader | undefined>>()
let loggedFallback = false
let durableHydrated = false

function isHeaderShape(value: unknown): value is FetchedBlockHeader {
  if (value == null || typeof value !== 'object') return false
  const h = value as Record<string, unknown>
  return (
    typeof h.height === 'number' &&
    typeof h.hash === 'string' &&
    typeof h.version === 'number' &&
    typeof h.previousHash === 'string' &&
    typeof h.merkleRoot === 'string' &&
    typeof h.time === 'number' &&
    typeof h.bits === 'number' &&
    typeof h.nonce === 'number'
  )
}

/** Load durable hits into the session Map once (inscriptionCache pattern). */
function hydrateDurable(): void {
  if (durableHydrated) return
  durableHydrated = true
  try {
    const raw = durableGetItem(DURABLE_KEY)
    if (!raw) return
    const parsed = JSON.parse(raw) as Record<string, unknown>
    for (const [key, value] of Object.entries(parsed)) {
      if (!isHeaderShape(value)) continue
      if (verifyBsvHeaderPow(value) !== null) continue
      if (!cache.has(key)) cache.set(key, value)
    }
    trimCache()
  } catch {
    // Corrupt blob must not block header fetches.
  }
}

function trimCache(): void {
  while (cache.size > HEADER_CACHE_MAX) {
    const oldest = cache.keys().next()
    if (oldest.done === true) break
    cache.delete(oldest.value)
  }
}

function persistDurable(): void {
  try {
    durableSetItem(DURABLE_KEY, JSON.stringify(Object.fromEntries(cache)))
  } catch {
    // Cache is an optimisation; losing it costs speed, not correctness.
  }
}

function remember(key: string, header: FetchedBlockHeader): void {
  cache.delete(key)
  cache.set(key, header)
  trimCache()
  persistDurable()
}

function noteSourceMiss(name: string): void {
  const streak = (failStreak.get(name) ?? 0) + 1
  failStreak.set(name, streak)
  let coolMs = SOURCE_COOLDOWN_MS
  if (name === HANDCASH_CHAIN_SOURCE && streak >= SOURCE_FAIL_STREAK_DEMOTE) {
    coolMs = SOURCE_DEMOTE_MS
    if (streak === SOURCE_FAIL_STREAK_DEMOTE) {
      appendAppLog(
        'info',
        `[headers] demoting ${name} for ${Math.round(coolMs / 60_000)}m after repeated misses`,
      )
    }
  }
  cooldownUntil.set(name, Date.now() + coolMs)
}

function noteSourceHit(name: string): void {
  failStreak.delete(name)
}

/** Test hook — clears session + durable hydrate flag and anchored header chain singleton. */
export function __resetBlockHeaderCacheForTests(): void {
  cache.clear()
  cooldownUntil.clear()
  failStreak.clear()
  inFlight.clear()
  loggedFallback = false
  durableHydrated = false
  __resetBsvHeaderChainForTests()
}

/**
 * Highest verified header already in the anchored chain or session/durable cache.
 */
export function peekHighestCachedHeader(chain: Chain): FetchedBlockHeader | undefined {
  hydrateDurable()
  const prefix = `${chain}:`
  let best: FetchedBlockHeader | undefined
  for (const [key, header] of cache) {
    if (!key.startsWith(prefix)) continue
    if (best == null || header.height > best.height) best = header
  }
  return best
}

/**
 * Fetch a PoW-verified header for `height` using multi-source quorum:
 * - Every candidate must pass `verifyBsvHeaderPow` (80-byte hash + BSV_POW_LIMIT).
 * - If two independent sources disagree on `hash` or `merkleRoot`, fail closed.
 * - Accept once UNANCHORED_QUORUM independent sources agree, or fall back to a
 *   single PoW-verified source only when every other source is unreachable.
 */
async function fetchQuorumHeader(
  chain: Chain,
  height: number,
): Promise<FetchedBlockHeader | undefined> {
  let agreed: FetchedBlockHeader | null = null
  let agreedCount = 0
  let firstSourceName = ''

  for (const source of sourcesFor(chain)) {
    if (Date.now() < (cooldownUntil.get(source.name) ?? 0)) continue
    const header = parseHeader(await fetchJson(source.url(height)), height)
    if (header == null) {
      noteSourceMiss(source.name)
      continue
    }
    const refusal = verifyBsvHeaderPow(header)
    if (refusal !== null) {
      appendAppLog(
        'warn',
        `[headers] ${source.name} served an unverifiable header at ${height} (${refusal})`,
      )
      noteSourceMiss(source.name)
      continue
    }
    noteSourceHit(source.name)
    if (agreed == null) {
      agreed = header
      agreedCount = 1
      firstSourceName = source.name
      if (UNANCHORED_QUORUM <= 1) break
      continue
    }
    if (agreed.hash !== header.hash || agreed.merkleRoot !== header.merkleRoot) {
      appendAppLog(
        'warn',
        `[headers] conflicting headers at ${height} between ${firstSourceName} and ${source.name} — refusing both`,
      )
      return undefined
    }
    agreedCount += 1
    if (agreedCount >= UNANCHORED_QUORUM) {
      if (!loggedFallback) {
        loggedFallback = true
        appendAppLog(
          'info',
          `[headers] serving quorum-verified headers (${firstSourceName} + ${source.name}) while anchored chain catches up`,
        )
      }
      return agreed
    }
  }

  if (agreed != null) {
    if (!loggedFallback) {
      loggedFallback = true
      appendAppLog(
        'info',
        `[headers] serving degraded single-source PoW header from ${firstSourceName} at ${height} (other sources unreachable)`,
      )
    }
    return agreed
  }
  return undefined
}

/**
 * Synchronously read a locally held block header from the anchored PoW chain
 * or durable header cache without touching the network.
 */
export function peekLocalBlockHeader(
  chain: Chain,
  height: number,
): FetchedBlockHeader | undefined {
  if (!Number.isInteger(height) || height < 0) return undefined
  const anchored = getBsvHeaderChain(chain)?.getHeader(height)
  if (anchored != null) return anchored
  hydrateDurable()
  return cache.get(`${chain}:${height}`)
}

/**
 * The header at `height` from the anchored BSV PoW header chain, durable cache,
 * or multi-source PoW quorum fallback, or undefined if none can prove one.
 */
export async function fetchBlockHeaderForHeight(
  chain: Chain,
  height: number,
): Promise<FetchedBlockHeader | undefined> {
  if (!Number.isInteger(height) || height < 0) return undefined
  const key = `${chain}:${height}`

  // 1. Anchored BSV PoW header chain is authoritative when it holds `height`.
  const headerChain = getBsvHeaderChain(chain)
  const anchored = headerChain?.getHeader(height)
  if (anchored != null) return anchored

  hydrateDurable()
  const cached = cache.get(key)
  if (cached != null) return cached

  if (isNetworkDisabled()) return undefined

  const pending = inFlight.get(key)
  if (pending != null) return await pending

  const run = (async (): Promise<FetchedBlockHeader | undefined> => {
    // 2. If `height` is immediately adjacent to the anchored chain tip, try to
    //    extend the anchored chain directly so `previousHash` + cumulative PoW
    //    is verified from the checkpoint.
    if (headerChain && height === headerChain.tip().height + 1) {
      const candidate = await fetchQuorumHeader(chain, height)
      if (!candidate) return undefined
      const appended = headerChain.appendHeader(candidate)
      if (appended.ok) {
        remember(key, candidate)
        return candidate
      }
      // If the candidate does not link to our anchored tip, refuse it rather
      // than trusting an unlinked header at tip+1.
      appendAppLog(
        'warn',
        `[headers] rejected header at ${height} failing anchored chain link (${appended.reason})`,
      )
      return undefined
    }

    // 3. Multi-source PoW quorum fallback until the anchored chain catches up.
    const header = await fetchQuorumHeader(chain, height)
    if (!header) return undefined
    remember(key, header)
    return header
  })()

  inFlight.set(key, run)
  try {
    return await run
  } finally {
    inFlight.delete(key)
  }
}
