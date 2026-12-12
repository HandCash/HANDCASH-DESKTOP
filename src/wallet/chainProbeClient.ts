import type { ChainTracker, MerklePath } from '@bsv/sdk'
import { fetchBlockHeaderForHeight, peekLocalBlockHeader } from './blockHeaders'
import { getLocalBeefForTxid } from './beefCache'
import { getWalletRuntime } from './walletRuntime'
import type { Chain } from './vault'
import { DEFAULT_BRC_CLOUD_BASE_URL } from './walletConfig'

const PROBE_TIMEOUT_MS = 7_000
const PROBE_CACHE_TTL_MS = 30_000

type CacheEntry<T> = { value: T; expiresAt: number }

const txExistsCache = new Map<string, CacheEntry<boolean>>()
const txExistsInFlight = new Map<string, Promise<boolean | null>>()
const cloudTxInFlight = new Map<string, Promise<boolean | null>>()
const spentStatusCache = new Map<string, CacheEntry<'spent' | 'unspent'>>()
const spentStatusInFlight = new Map<string, Promise<'spent' | 'unspent' | 'unknown' | null>>()
const addressUnspentInFlight = new Map<string, Promise<{ utxos: CloudUnspentUtxo[]; sats: number } | null>>()

function getCached<T>(map: Map<string, CacheEntry<T>>, key: string, now = Date.now()): T | undefined {
  const entry = map.get(key)
  if (!entry) return undefined
  if (now >= entry.expiresAt) {
    map.delete(key)
    return undefined
  }
  return entry.value
}

function setCached<T>(map: Map<string, CacheEntry<T>>, key: string, value: T, now = Date.now()): void {
  if (map.size >= 512) map.clear()
  map.set(key, { value, expiresAt: now + PROBE_CACHE_TTL_MS })
}

export function resetChainProbeClientForTests(): void {
  txExistsCache.clear()
  txExistsInFlight.clear()
  cloudTxInFlight.clear()
  spentStatusCache.clear()
  spentStatusInFlight.clear()
  addressUnspentInFlight.clear()
}

function cloudBase(): string {
  const configured = DEFAULT_BRC_CLOUD_BASE_URL.replace(/[/]+$/, '')
  if (configured) return configured
  if (typeof window !== 'undefined') return window.location.origin
  return 'https://brc-cloud.bcryderman.workers.dev'
}

async function fetchCloudJson<T>(path: string, chain: Chain): Promise<T | null> {
  const controller = new AbortController()
  const timer = setTimeout(() => controller.abort(), PROBE_TIMEOUT_MS)
  try {
    const chainParam = chain === 'main' ? 'main' : 'test'
    const res = await fetch(`${cloudBase()}${path}?chain=${chainParam}`, {
      signal: controller.signal,
      cache: 'no-store',
      headers: { Accept: 'application/json' },
    })
    if (!res.ok) return null
    return (await res.json()) as T
  } catch {
    return null
  } finally {
    clearTimeout(timer)
  }
}

function merklePathForTxid(
  beef: NonNullable<Awaited<ReturnType<typeof getLocalBeefForTxid>>>,
  txid: string,
): MerklePath | null {
  const btx = beef.findTxid(txid)
  if (!btx) return null
  const idx = btx.bumpIndex
  if (idx != null && idx >= 0 && idx < beef.bumps.length) {
    return beef.bumps[idx] ?? null
  }
  return btx.tx?.merklePath ?? null
}

/**
 * Cryptographically verify `txid` inclusion from local BEEF + block headers
 * alone (anchored PoW header chain / durable cache / header-only fetch),
 * leaking zero txids, outpoints, or addresses to external indexers.
 */
export async function isTxLocallyHeaderProven(
  txid: string,
  chain: Chain,
): Promise<boolean> {
  const id = txid.trim().toLowerCase()
  if (!/^[0-9a-f]{64}$/.test(id)) return false
  const active = getWalletRuntime()?.instance ?? null
  if (!active || active.chain !== chain) return false
  try {
    const beef = await getLocalBeefForTxid(active, id)
    if (!beef) return false
    const path = merklePathForTxid(beef, id)
    if (!path) return false
    const height = Number.isFinite(path.blockHeight) ? Math.trunc(path.blockHeight) : 0
    if (height <= 0) return false
    const header = peekLocalBlockHeader(chain, height) ?? (await fetchBlockHeaderForHeight(chain, height))
    if (!header?.merkleRoot) return false
    const expectedRoot = header.merkleRoot.toLowerCase()
    const tracker: ChainTracker = {
      isValidRootForHeight: async (root, h) => h === height && root.toLowerCase() === expectedRoot,
      currentHeight: async () => height,
    }
    return (await path.verify(id, tracker)) === true
  } catch {
    return false
  }
}

/**
 * Check whether `txid` exists on-chain using local BEEF + header-only SPV
 * verification first, deduplicating concurrent probes and falling back to an
 * external lookup only when local SPV cannot prove it.
 */
export async function txExistsLocalFirst(
  txid: string,
  chain: Chain,
  fallback: (txid: string, chain: Chain) => Promise<boolean | null>,
): Promise<boolean | null> {
  const id = txid.trim().toLowerCase()
  if (!/^[0-9a-f]{64}$/.test(id)) return null
  const key = `${chain}:${id}`
  const cached = getCached(txExistsCache, key)
  if (cached === true) return true
  if (await isTxLocallyHeaderProven(id, chain)) {
    setCached(txExistsCache, key, true)
    return true
  }
  const pending = txExistsInFlight.get(key)
  if (pending) return pending
  const run = (async (): Promise<boolean | null> => {
    const ans = await fallback(id, chain)
    if (ans === true) setCached(txExistsCache, key, true)
    return ans
  })().finally(() => {
    if (txExistsInFlight.get(key) === run) txExistsInFlight.delete(key)
  })
  txExistsInFlight.set(key, run)
  return run
}

/** HandCash Chain proxy — Bitails → WhatsOnChain rotation on BRC-CLOUD. */
export async function cloudTxExists(
  txid: string,
  chain: Chain,
): Promise<boolean | null> {
  const id = txid.trim().toLowerCase()
  if (!/^[0-9a-f]{64}$/.test(id)) return null
  const key = `${chain}:${id}`
  const cached = getCached(txExistsCache, key)
  if (cached !== undefined) return cached
  if (await isTxLocallyHeaderProven(id, chain)) {
    setCached(txExistsCache, key, true)
    return true
  }
  const pending = cloudTxInFlight.get(key)
  if (pending) return pending
  const run = (async (): Promise<boolean | null> => {
    const body = await fetchCloudJson<{ exists?: unknown }>(
      `/v1/chain/tx/${id}/exists`,
      chain,
    )
    if (!body || body.exists == null) return null
    const exists = body.exists === true
    setCached(txExistsCache, key, exists)
    return exists
  })().finally(() => {
    if (cloudTxInFlight.get(key) === run) cloudTxInFlight.delete(key)
  })
  cloudTxInFlight.set(key, run)
  return run
}

export async function cloudSpentStatus(
  txid: string,
  vout: number,
  chain: Chain,
): Promise<'spent' | 'unspent' | 'unknown' | null> {
  const id = txid.trim().toLowerCase()
  if (!/^[0-9a-f]{64}$/.test(id) || !Number.isInteger(vout) || vout < 0) {
    return null
  }
  const key = `${chain}:${id}:${vout}`
  const cached = getCached(spentStatusCache, key)
  if (cached !== undefined) return cached
  const pending = spentStatusInFlight.get(key)
  if (pending) return pending
  const run = (async (): Promise<'spent' | 'unspent' | 'unknown' | null> => {
    const body = await fetchCloudJson<{ status?: unknown }>(
      `/v1/chain/spent/${id}/${vout}`,
      chain,
    )
    const status = String(body?.status ?? '').toLowerCase()
    if (status === 'spent' || status === 'unspent') {
      setCached(spentStatusCache, key, status)
      return status
    }
    if (status === 'unknown') return 'unknown'
    return null
  })().finally(() => {
    if (spentStatusInFlight.get(key) === run) spentStatusInFlight.delete(key)
  })
  spentStatusInFlight.set(key, run)
  return run
}

export type CloudUnspentUtxo = {
  outpoint: string
  txid: string
  vout: number
  satoshis: number
  height?: number
}

export async function cloudAddressUnspent(
  address: string,
  chain: Chain,
): Promise<{ utxos: CloudUnspentUtxo[]; sats: number } | null> {
  const trimmed = address.trim()
  if (!trimmed) return null
  const key = `${chain}:${trimmed}`
  const pending = addressUnspentInFlight.get(key)
  if (pending) return pending
  const run = (async () => {
    const body = await fetchCloudJson<{
      utxos?: CloudUnspentUtxo[]
      sats?: number
    }>(`/v1/chain/address/${encodeURIComponent(trimmed)}/unspent`, chain)
    if (!body || !Array.isArray(body.utxos)) return null
    return {
      utxos: body.utxos,
      sats: typeof body.sats === 'number' ? body.sats : body.utxos.reduce((s, u) => s + u.satoshis, 0),
    }
  })().finally(() => {
    if (addressUnspentInFlight.get(key) === run) addressUnspentInFlight.delete(key)
  })
  addressUnspentInFlight.set(key, run)
  return run
}
