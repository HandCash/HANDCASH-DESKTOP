/**
 * A chain tracker that verifies merkle roots against the anchored BSV PoW
 * header chain first, then falls back to multi-source quorum (never trusting a
 * single disagreeing public API) while the anchored chain catches up.
 *
 * `false` is only believed from the anchored chain or agreeing sources that
 * demonstrably hold the height in question. Anything else — an error, a
 * timeout, a height past the source's tip, a 404, or a conflict between
 * independent sources — throws so the caller retries rather than permanently
 * discarding a valid deposit or accepting a spoofed root.
 */
import { withTimeout } from './timing'
import type { ChainTracker } from '@bsv/sdk'

import { appendAppLog } from './appLog'
import { getBsvHeaderChain } from './bsvHeaderChain'
import { isNetworkDisabled } from './networkPrefs'
import { DEFAULT_BRC_CLOUD_BASE_URL } from './walletConfig'
import { arcadeV2BaseUrl } from './arcadeV2'
import type { Chain } from './vault'

type Verdict = 'valid' | 'invalid' | 'unknown'

/** A source that can be asked for the canonical merkle root at a height. */
type HeaderSource = {
  name: string
  /** The root at `height`, or null when this source cannot say. */
  rootAt: (height: number) => Promise<string | null>
  /** This source's chain tip, or null when unreachable. */
  tip: () => Promise<number | null>
}

const REQUEST_TIMEOUT_MS = 8_000
const CHAINTRACKS_FAST_FAIL_MS = 3_000
const TIP_CACHE_MS = 30_000
const SOURCE_COOLDOWN_MS = 60_000
const VERDICT_CACHE_MAX = 500
const ROOT_QUORUM = 2

async function fetchJson(url: string): Promise<unknown | null> {
  if (isNetworkDisabled()) return null
  const controller = new AbortController()
  const timer = setTimeout(() => controller.abort(), REQUEST_TIMEOUT_MS)
  try {
    const res = await fetch(url, {
      signal: controller.signal,
      headers: { Accept: 'application/json' },
    })
    if (!res.ok) return null
    return await res.json()
  } catch {
    return null
  } finally {
    clearTimeout(timer)
  }
}

function numberAt(body: unknown, key: string): number | null {
  const value = (body as Record<string, unknown> | null)?.[key]
  return typeof value === 'number' && Number.isFinite(value) ? value : null
}

function stringAt(body: unknown, key: string): string | null {
  const value = (body as Record<string, unknown> | null)?.[key]
  return typeof value === 'string' && value !== '' ? value : null
}

function whatsOnChainSource(chain: Chain): HeaderSource {
  const base = `https://api.whatsonchain.com/v1/bsv/${chain === 'main' ? 'main' : 'test'}`
  return {
    name: 'WhatsOnChain',
    rootAt: async (height) =>
      stringAt(await fetchJson(`${base}/block/${height}/header`), 'merkleroot'),
    tip: async () => numberAt(await fetchJson(`${base}/chain/info`), 'blocks'),
  }
}

function bitailsSource(): HeaderSource {
  return {
    name: 'Bitails',
    rootAt: async (height) =>
      stringAt(await fetchJson(`https://api.bitails.io/block/height/${height}`), 'merkleroot'),
    tip: async () => numberAt(await fetchJson('https://api.bitails.io/block/latest'), 'height'),
  }
}

function arcadeV2Source(chain: Chain): HeaderSource | null {
  const base = arcadeV2BaseUrl(chain)
  if (!base) return null
  return {
    name: 'Arcade V2',
    rootAt: async (height) => {
      const body = await fetchJson(`${base}/chaintracks/v2/header/height/${height}`)
      return stringAt(body, 'merkleRoot') ?? stringAt(body, 'merkleroot')
    },
    tip: async () => numberAt(await fetchJson(`${base}/chaintracks/v2/tip`), 'height'),
  }
}

function handcashChainSource(): HeaderSource {
  const base = DEFAULT_BRC_CLOUD_BASE_URL.replace(/\/+$/, '')
  return {
    name: 'HandCash Chain',
    rootAt: async (height) =>
      stringAt(await fetchJson(`${base}/v1/chain/merkleroot/${height}`), 'merkleroot'),
    tip: async () => numberAt(await fetchJson(`${base}/v1/chain/tip`), 'height'),
  }
}

/** Wraps the toolbox's own tracker, which can only be asked yes/no. */
function primarySource(primary: ChainTracker): {
  name: string
  check: (root: string, height: number) => Promise<Verdict>
} {
  let cachedTip: { height: number; at: number } | null = null

  const tip = async (): Promise<number | null> => {
    if (cachedTip != null && Date.now() - cachedTip.at < TIP_CACHE_MS) return cachedTip.height
    try {
      const height = await withTimeout(
        primary.currentHeight(),
        CHAINTRACKS_FAST_FAIL_MS,
      )
      if (!Number.isFinite(height)) return null
      cachedTip = { height, at: Date.now() }
      return height
    } catch {
      return null
    }
  }

  return {
    name: 'Arcade V2',
    check: async (root, height) => {
      const known = await tip()
      if (known == null || height > known) return 'unknown'
      try {
        return (await primary.isValidRootForHeight(root, height)) ? 'valid' : 'invalid'
      } catch {
        return 'unknown'
      }
    },
  }
}

export function createFallbackChainTracker(
  chain: Chain,
  primary: ChainTracker | null,
): ChainTracker {
  const arcade = arcadeV2Source(chain)
  const headerSources: HeaderSource[] = [
    ...(arcade ? [arcade] : []),
    ...(chain === 'main' ? [handcashChainSource(), bitailsSource()] : []),
    whatsOnChainSource(chain),
  ]
  const first = primary != null ? primarySource(primary) : null

  const cooldownUntil = new Map<string, number>()
  const verdicts = new Map<string, boolean>()
  let loggedStale = false

  const usable = (name: string): boolean => Date.now() >= (cooldownUntil.get(name) ?? 0)

  function noteUnreachable(name: string): void {
    cooldownUntil.set(name, Date.now() + SOURCE_COOLDOWN_MS)
  }

  function remember(key: string, valid: boolean): void {
    verdicts.set(key, valid)
    while (verdicts.size > VERDICT_CACHE_MAX) {
      const oldest = verdicts.keys().next()
      if (oldest.done === true) break
      verdicts.delete(oldest.value)
    }
  }

  return {
    async isValidRootForHeight(root: string, height: number): Promise<boolean> {
      const wanted = root.toLowerCase()
      const key = `${height}:${wanted}`
      const cached = verdicts.get(key)
      if (cached !== undefined) return cached

      // 1. Anchored BSV PoW header chain is authoritative without any API call.
      const anchored = getBsvHeaderChain(chain)?.isValidRootForHeight(wanted, height)
      if (anchored !== null && anchored !== undefined) {
        remember(key, anchored)
        return anchored
      }

      let denied: string | null = null

      if (first != null && usable(first.name)) {
        const verdict = await first.check(root, height)
        if (verdict === 'valid') {
          remember(key, true)
          return true
        }
        if (verdict === 'invalid') denied = first.name
        else noteUnreachable(first.name)
      }

      if (isNetworkDisabled()) {
        throw new Error(`network access is disabled; cannot verify merkle root at height ${height}`)
      }

      // 2. Multi-source quorum fallback while the anchored header chain catches up.
      let consensusRoot: string | null = null
      let consensusSource = ''
      let agreeCount = 0

      for (const source of headerSources) {
        if (!usable(source.name)) continue
        const actual = await source.rootAt(height)
        if (actual == null) {
          noteUnreachable(source.name)
          continue
        }
        const normalized = actual.toLowerCase()
        if (consensusRoot == null) {
          consensusRoot = normalized
          consensusSource = source.name
          agreeCount = 1
          continue
        }
        if (consensusRoot !== normalized) {
          appendAppLog(
            'warn',
            `[chaintracker] conflicting merkle roots at height ${height} between ${consensusSource} and ${source.name} — refusing both`,
          )
          throw new Error(
            `conflicting merkle roots at height ${height} between ${consensusSource} and ${source.name}`,
          )
        }
        agreeCount += 1
        if (agreeCount >= ROOT_QUORUM) break
      }

      if (consensusRoot != null) {
        const valid = consensusRoot === wanted
        if (valid && denied != null && !loggedStale) {
          loggedStale = true
          appendAppLog(
            'warn',
            `[chaintracker] ${denied} rejected a root ${consensusSource} confirms at height ${height} — treating it as behind the tip`,
          )
        }
        remember(key, valid)
        return valid
      }

      throw new Error(
        denied != null
          ? `${denied} rejected the merkle root at height ${height} and no independent source could confirm or refute it`
          : `no chain tracker could confirm the merkle root at height ${height}`,
      )
    },

    async currentHeight(): Promise<number> {
      if (isNetworkDisabled()) {
        const anchoredTip = getBsvHeaderChain(chain)?.tip().height
        if (anchoredTip != null) return anchoredTip
        throw new Error('network access is disabled; cannot report current height')
      }
      if (first != null && usable(first.name)) {
        try {
          const height = await withTimeout(
            primary!.currentHeight(),
            CHAINTRACKS_FAST_FAIL_MS,
          )
          if (Number.isFinite(height)) return height
        } catch {
          noteUnreachable(first.name)
        }
      }
      for (const source of headerSources) {
        if (!usable(source.name)) continue
        const height = await source.tip()
        if (height != null) return height
        noteUnreachable(source.name)
      }
      throw new Error('no chain tracker could report the current height')
    },
  }
}
