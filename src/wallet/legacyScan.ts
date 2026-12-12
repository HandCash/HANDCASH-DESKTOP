import { isNetworkDisabled } from './networkPrefs'
import { sleep } from './timing'
import { getActiveWallet } from './session'

import { Beef, P2PKH, type BEEF } from '@bsv/sdk'
import {
  cloudAddressUnspent,
  cloudSpentStatus,
  cloudTxExists,
  resetChainProbeClientForTests,
} from './chainProbeClient'
import type { Services } from '@handcash/wallet-engine'
import { type ActiveWallet } from './session'
import type { Chain } from './vault'
import { getDependencyHealthSnapshot } from './dependencyHealth'
import { isPhoneShell, isViteDevBrowser } from './runtimePlatform'
import {
  beginLegacyImport,
  markLegacyImported,
  releaseLegacyImport,
} from './legacyImportGuard'
import { buildLegacyInputBeef } from './legacyBeef'
import { sweepVisibleP2pkhOutpoints, type SweepSpendKeys } from './importP2pkhFunding'
import {
  chooseLegacyFundingScript,
  chooseLegacySweepPath,
  MIN_SWEEPABLE_SATS,
} from './legacySweepPath'
import { runJigVouts } from './legacyAssetScript'
import {
  classifyBitailsUtxoStatus,
  type OutpointSpentStatus,
} from './chainProbe'

export type { OutpointSpentStatus }
export { classifyBitailsUtxoStatus }

/** Re-export — floor lives in {@link ./legacySweepPath}. */
export { MIN_SWEEPABLE_SATS }

export type LegacyUtxo = {
  outpoint: string
  txid: string
  vout: number
  satoshis: number
  height?: number
}

export type LegacyScanResult = {
  address: string
  chain: Chain
  sats: number
  utxos: LegacyUtxo[]
  source: 'services' | 'whatsonchain' | 'bitails' | 'handcash-chain' | 'bananablocks'
  error?: string
}

type WocUnspent = {
  height?: number
  tx_hash: string
  tx_pos: number
  value: number
}

type BitailsUnspent = {
  txid: string
  vout: number
  satoshis: number
  blockheight?: number
}

function wocBase(chain: Chain): string {
  return chain === 'main'
    ? 'https://api.whatsonchain.com/v1/bsv/main'
    : 'https://api.whatsonchain.com/v1/bsv/test'
}

function bitailsBase(chain: Chain): string | null {
  if (chain === 'main') return 'https://api.bitails.io'
  if (chain === 'test') return 'https://test-api.bitails.io'
  return null
}

function bananablocksBase(chain: Chain): string | null {
  if (chain === 'main') return 'https://bananablocks.com/api/v1/bsv/main'
  if (chain === 'test') return 'https://bananablocks.com/api/v1/bsv/test'
  return null
}

/**
 * A throttled provider can hold a socket open far longer than anyone is willing
 * to wait, and this scan sits between a tap on Collect and the grid. Give up and
 * let the caller fall through to the next host.
 */
const SCAN_TIMEOUT_MS = 7_000
/** Don't pay another 7s abort on every poll after a host just failed. */
const HOST_COOLDOWN_MS = 45_000
/**
 * How long the preferred host gets alone before the next one is started
 * alongside it. Running every host up front would answer faster, but it also
 * doubles the request volume on hosts that throttle us — which is what the
 * cooldowns above exist to survive. A stall is the only case worth paying for.
 */
const SCAN_HEDGE_MS = 1_200
/**
 * WhatsOnChain's free tier allows ~3 requests/second per IP, and its 429 answers
 * without an `Access-Control-Allow-Origin` header. In the renderer that reaches
 * us as an opaque `TypeError: Failed to fetch` — indistinguishable from an
 * outage — so every per-transaction probe reads "unknown", the ingest that
 * depends on those probes never converges, and it re-asks on the next pass.
 * Pace the host instead of reading tea leaves from an unlabelled failure.
 */
const WOC_MIN_INTERVAL_MS = 350
/** Once throttled, stop asking outright — Bitails answers the same questions. */
const WOC_THROTTLE_COOLDOWN_MS = 20_000
let wocCooldownUntil = 0
let wocNextSlotAt = 0
let bitailsCooldownUntil = 0
let handcashChainCooldownUntil = 0
let bananablocksCooldownUntil = 0

/** Skip slow cloud proxy when Settings already marked HandCash Chain down. */
function handcashChainLikelyUp(): boolean {
  const snap = getDependencyHealthSnapshot()
  if (snap.at === 0) return true
  const hc = snap.probes.find((p) => p.id === 'handcash-chain')
  return hc?.status !== 'down'
}

/** Test-only — clear provider skip windows. */
export function resetLegacyScanCooldownForTests(): void {
  wocCooldownUntil = 0
  wocNextSlotAt = 0
  bitailsCooldownUntil = 0
  handcashChainCooldownUntil = 0
  bananablocksCooldownUntil = 0
  resetChainProbeClientForTests()
}

function isAbortError(err: unknown): boolean {
  return (
    (typeof DOMException !== 'undefined' &&
      err instanceof DOMException &&
      err.name === 'AbortError') ||
    (err instanceof Error && err.name === 'AbortError')
  )
}

async function fetchWithDeadline(
  url: string,
  init?: RequestInit,
): Promise<Response> {
  const controller = new AbortController()
  // Phone WebViews share one network stack with leftover BRC-29 ingest / BEEF
  // fetches. Under that load a 7s BananaBlocks abort is common — give the
  // address scan a little more room so Bitails is not racing a cooldown.
  const budget = isPhoneShell() ? SCAN_TIMEOUT_MS + 3_000 : SCAN_TIMEOUT_MS
  const timer = setTimeout(() => controller.abort(), budget)
  try {
    return await fetch(url, { ...init, signal: controller.signal })
  } finally {
    clearTimeout(timer)
  }
}

/**
 * WhatsOnChain fetch behind the shared rate budget.
 *
 * `null` means we never asked — the host is cooling down, or a slot was further
 * out than a request would have taken. Callers must treat that as "no evidence",
 * never as a negative answer.
 */
async function fetchWhatsOnChainPaced(url: string): Promise<Response | null> {
  const now = Date.now()
  if (now < wocCooldownUntil) return null
  const wait = Math.max(0, wocNextSlotAt - now)
  if (wait > SCAN_TIMEOUT_MS) return null
  wocNextSlotAt = Math.max(now, wocNextSlotAt) + WOC_MIN_INTERVAL_MS
  if (wait > 0) await sleep(wait)
  try {
    const res = await fetchWithDeadline(url)
    if (res.status === 429) {
      wocCooldownUntil = Date.now() + WOC_THROTTLE_COOLDOWN_MS
      console.info('[legacy-scan] WhatsOnChain throttled (429) — pausing probes')
      return null
    }
    return res
  } catch {
    // CORS-less 429 and network errors look identical — pause and fail silent.
    wocCooldownUntil = Date.now() + WOC_THROTTLE_COOLDOWN_MS
    return null
  }
}

/** WhatsOnChain GET `path` behind the shared rate budget; null is "no evidence". */
export async function whatsOnChainGet(chain: Chain, path: string): Promise<Response | null> {
  return fetchWhatsOnChainPaced(`${wocBase(chain)}${path}`)
}

/**
 * True when the network has heard of `txid` (mempool or mined), null if unknown.
 *
 * Used before retrying a sweep: if our earlier funding transaction exists, an
 * address scan that still lists the input as unspent is stale, and sweeping
 * again would double-spend it. Silence from the provider is not evidence, so an
 * error answers null and the mark stands.
 *
 * Bitails is asked first. WhatsOnChain is a fallback only when Bitails cannot
 * answer — it rate-limits aggressively and 429s often arrive without CORS headers.
 */
export async function txExistsOnChain(txid: string, chain: Chain): Promise<boolean | null> {
  // Explorer 404 / "not found" is NOT proof the tx is absent — mempool /
  // indexer lag can last several minutes (up to ~10). Only an explicit hit
  // returns true; 404 and errors return null (unknown).
  //
  // This is evidence for a conflict or a dead cheque. Ingest and miner
  // propagation do not call it: a payment posts from its signed body.
  const id = txid.trim().toLowerCase()
  if (!/^[0-9a-f]{64}$/.test(id)) return null
  const started = Date.now()
  const hops: string[] = []
  const hop = (name: string, at: number, outcome: string) => {
    hops.push(`${name} ${Date.now() - at}ms ${outcome}`)
  }

  let result: boolean | null = null

  // Bitails first — BananaBlocks aborts under phone WebView contention and was
  // starving every probe (mobile logs: AbortError code=20 on /tx/hash).
  const bitails = bitailsBase(chain)
  if (bitails) {
    const at = Date.now()
    try {
      const res = await fetchWithDeadline(`${bitails}/tx/${id}/status`)
      if (res.ok) {
        hop('bitails', at, 'hit')
        result = true
      } else hop('bitails', at, `http ${res.status}`)
    } catch (err) {
      hop('bitails', at, isAbortError(err) ? 'timeout' : 'error')
      if (!isAbortError(err)) {
        console.warn('[legacy-scan] Bitails tx lookup failed', err)
      }
    }
  }

  const banana = result == null ? bananablocksBase(chain) : null
  if (banana) {
    const at = Date.now()
    try {
      const res = await fetchWithDeadline(`${banana}/tx/hash/${id}`)
      if (res.ok) {
        hop('banana', at, 'hit')
        result = true
      } else hop('banana', at, `http ${res.status}`)
    } catch (err) {
      hop('banana', at, isAbortError(err) ? 'timeout' : 'error')
      if (!isAbortError(err)) {
        console.warn('[legacy-scan] BananaBlocks tx lookup failed', err)
      }
    }
  }

  if (result == null && handcashChainLikelyUp()) {
    const at = Date.now()
    try {
      const cloud = await cloudTxExists(id, chain)
      if (cloud === true || cloud === false) {
        hop('cloud', at, cloud ? 'hit' : 'miss')
        result = cloud
      } else hop('cloud', at, 'unknown')
    } catch {
      hop('cloud', at, 'error')
    }
  }

  if (result == null) {
    const at = Date.now()
    try {
      const res = await fetchWhatsOnChainPaced(`${wocBase(chain)}/tx/hash/${id}`)
      if (!res) hop('woc', at, 'skipped')
      else if (res.status === 404 || !res.ok) hop('woc', at, `http ${res.status}`)
      else {
        hop('woc', at, 'hit')
        result = true
      }
    } catch {
      hop('woc', at, 'error')
    }
  }

  const ms = Date.now() - started
  if (ms >= 250) {
    console.info(
      `[chain-probe] probe done ${ms}ms — ${id.slice(0, 12)} ${hops.join(', ')} result=${
        result == null ? 'unknown' : result
      }`,
    )
  }
  return result
}

/** `txid.vout` or `txid_vout` → parts, or null when the key is not an outpoint. */
export function parseOutpoint(outpoint: string): { txid: string; vout: number } | null {
  const m = outpoint.trim().match(/^([0-9a-f]{64})[._](\d+)$/i)
  if (!m) return null
  const txid = m[1]
  const vout = m[2]
  if (!txid || vout === undefined) return null
  return { txid: txid.toLowerCase(), vout: Number(vout) }
}

/**
 * Whether `outpoint` is spent on chain (mempool or mined).
 *
 * Spent is only returned from a positive indexer answer. Everything else —
 * including Bitails `unknown` and provider silence — is not proof, so it is
 * `unspent` (404 on a known host) or `unknown` (fail closed).
 *
 * Arcade `/tx` MINED is never consulted here — that is source-tx presence,
 * not output spent (`chainProbe.spentStatusFromArcadeTxLookup`).
 */
export async function spentStatusOfOutpoint(
  outpoint: string,
  chain: Chain,
): Promise<OutpointSpentStatus> {
  const parsed = parseOutpoint(outpoint)
  if (!parsed) return 'unknown'

  if (isViteDevBrowser() && handcashChainLikelyUp()) {
    try {
      const cloud = await cloudSpentStatus(parsed.txid, parsed.vout, chain)
      if (cloud === 'spent' || cloud === 'unspent') return cloud
    } catch {
      /* fall through */
    }
    // Plain browser dev has no CORS on public explorers — avoid noisy failures.
    return 'unknown'
  }

  let bitailsUnknown = false

  const bitails = bitailsBase(chain)
  if (bitails) {
    try {
      const res = await fetchWithDeadline(
        `${bitails}/tx/${parsed.txid}/output/${parsed.vout}/status`,
      )
      if (res.ok) {
        const body = (await res.json()) as { status?: unknown; spent?: unknown }
        const classified = classifyBitailsUtxoStatus(body)
        if (classified !== 'unknown') return classified
        bitailsUnknown = true
      }
    } catch (err) {
      if (!isAbortError(err)) {
        console.warn('[legacy-scan] Bitails utxo status failed', err)
      }
    }
  }

  const banana = bananablocksBase(chain)
  if (banana) {
    try {
      const res = await fetchWithDeadline(`${banana}/tx/${parsed.txid}/${parsed.vout}/spent`)
      if (res.status === 404) {
        // BananaBlocks also returns 404 when the source transaction itself is
        // unknown/pruned. Only an empty 404 is its definitive "not spent" form.
        const body = await res.text().catch(() => '')
        if (!body.trim()) return 'unspent'
        return 'unknown'
      }
      if (!res.ok) return 'unknown'
      const body = (await res.json()) as { txid?: unknown }
      const spendTxid = String(body.txid ?? '').toLowerCase()
      if (/^[0-9a-f]{64}$/.test(spendTxid)) return 'spent'
      return 'unknown'
    } catch (err) {
      if (!isAbortError(err)) {
        console.warn('[legacy-scan] BananaBlocks utxo status failed', err)
      }
    }
  }

  if (handcashChainLikelyUp()) {
    try {
      const cloud = await cloudSpentStatus(parsed.txid, parsed.vout, chain)
      if (cloud === 'spent' || cloud === 'unspent') return cloud
    } catch {
      /* fall through */
    }
  }

  try {
    const res = await fetchWhatsOnChainPaced(
      `${wocBase(chain)}/tx/${parsed.txid}/${parsed.vout}/spent`,
    )
    if (!res) return 'unknown'
    if (res.status === 404) return bitailsUnknown ? 'unknown' : 'unspent'
    if (!res.ok) return 'unknown'
    const body = (await res.json()) as { txid?: unknown }
    const spendTxid = String(body.txid ?? '').toLowerCase()
    if (/^[0-9a-f]{64}$/.test(spendTxid)) return 'spent'
    return 'unknown'
  } catch {
    return 'unknown'
  }
}

/** Rows per explorer page; Bitails and WhatsOnChain both answer at most this many. */
const SCAN_PAGE_ROWS = 1_000
/** 50,000 outputs. An address past it is reconciled from the basket, not a scan. */
const MAX_SCAN_PAGES = 50

function logScanPages(source: string, pages: number, rows: number, startedAt: number): void {
  if (pages > 1) {
    console.info(`[legacy-scan] ${source} ${pages} pages done ${Date.now() - startedAt}ms — ${rows} UTXO(s)`)
  }
}

/**
 * Scan a legacy P2PKH address for UTXOs via Bitails (SPV-forward primary).
 *
 * Bitails answers 1,000 rows, oldest first. One page hid every output past the
 * first thousand: an import of thousands of items paid this address, and its
 * newest items were missing from every scan that Refresh and Collect trust.
 */
export async function scanAddressViaBitails(
  address: string,
  chain: Chain,
): Promise<LegacyScanResult> {
  const base = bitailsBase(chain)
  if (!base) throw new Error(`Bitails has no endpoint for chain ${chain}`)
  const startedAt = Date.now()
  const rows: BitailsUnspent[] = []
  let pages = 0
  while (pages < MAX_SCAN_PAGES) {
    const url = `${base}/address/${encodeURIComponent(address)}/unspent?from=${rows.length}&limit=${SCAN_PAGE_ROWS}`
    const res = await fetchWithDeadline(url)
    if (!res.ok) {
      throw new Error(`Bitails ${res.status}: ${await res.text()}`)
    }
    const page = ((await res.json()) as { unspent?: BitailsUnspent[] }).unspent ?? []
    rows.push(...page)
    pages += 1
    if (page.length < SCAN_PAGE_ROWS) break
  }
  logScanPages('bitails', pages, rows.length, startedAt)
  const utxos: LegacyUtxo[] = uniqueByOutpoint(rows.map((r) => ({
    outpoint: `${r.txid}.${r.vout}`,
    txid: r.txid,
    vout: r.vout,
    satoshis: r.satoshis,
    height: r.blockheight,
  })))
  const sats = utxos.reduce((s, u) => s + u.satoshis, 0)
  return { address, chain, sats, utxos, source: 'bitails' }
}

/**
 * A single-page answer that fills its cap is the first page of a longer set.
 * Callers treat a scan as the address's whole set, so it must lose the race
 * to a host that pages instead of standing in for one.
 */
function refuseCappedPage(source: string, rows: number): void {
  if (rows >= SCAN_PAGE_ROWS) {
    throw new Error(`${source} answered ${rows} UTXO(s) in one page — the set is longer`)
  }
}

/** A row that moved between pages while they were read appears twice. */
function uniqueByOutpoint(utxos: LegacyUtxo[]): LegacyUtxo[] {
  const seen = new Set<string>()
  return utxos.filter((u) => {
    const key = u.outpoint.toLowerCase()
    if (seen.has(key)) return false
    seen.add(key)
    return true
  })
}

/** Scan a legacy P2PKH address for UTXOs via WhatsOnChain REST. */
async function scanAddressViaWocRest(
  base: string,
  address: string,
  chain: Chain,
  source: LegacyScanResult['source'],
  fetch: (url: string) => Promise<Response>,
): Promise<LegacyScanResult> {
  const url = `${base}/address/${encodeURIComponent(address)}/unspent`
  const res = await fetch(url)
  if (!res.ok) {
    throw new Error(`${source} ${res.status}: ${await res.text()}`)
  }
  const rows = ((await res.json()) as WocUnspent[] | null) ?? []
  refuseCappedPage(source, rows.length)
  const utxos: LegacyUtxo[] = rows.map((r) => ({
    outpoint: `${r.tx_hash}.${r.tx_pos}`,
    txid: r.tx_hash,
    vout: r.tx_pos,
    satoshis: r.value,
    height: r.height,
  }))
  const sats = utxos.reduce((s, u) => s + u.satoshis, 0)
  return { address, chain, sats, utxos, source }
}

/**
 * WhatsOnChain's bare `/unspent` stops near a thousand rows, so confirmed
 * outputs are read page by page and the mempool's are read beside them.
 */
export async function scanAddressViaWhatsOnChain(
  address: string,
  chain: Chain,
): Promise<LegacyScanResult> {
  const base = `${wocBase(chain)}/address/${encodeURIComponent(address)}`
  const read = async (url: string): Promise<unknown> => {
    const res = await fetchWhatsOnChainPaced(url)
    if (!res) throw new Error('WhatsOnChain unavailable: rate budget exhausted')
    if (!res.ok) {
      throw new Error(`WhatsOnChain ${res.status}: ${await res.text()}`)
    }
    return res.json()
  }
  const startedAt = Date.now()
  const rows: WocUnspent[] = []
  let token: string | null = null
  let pages = 0
  do {
    const page = (await read(
      `${base}/confirmed/unspent?limit=${SCAN_PAGE_ROWS}${token ? `&token=${encodeURIComponent(token)}` : ''}`,
    )) as { result?: WocUnspent[]; nextPageToken?: string | null }
    rows.push(...(page.result ?? []))
    token = page.nextPageToken?.trim() || null
    pages += 1
  } while (token && pages < MAX_SCAN_PAGES)
  const mempool = (await read(`${base}/unconfirmed/unspent`)) as { result?: WocUnspent[] }
  rows.push(...(mempool.result ?? []))
  logScanPages('whatsonchain', pages + 1, rows.length, startedAt)
  const utxos: LegacyUtxo[] = uniqueByOutpoint(rows.map((r) => ({
    outpoint: `${r.tx_hash}.${r.tx_pos}`,
    txid: r.tx_hash,
    vout: r.tx_pos,
    satoshis: r.value,
    height: r.height,
  })))
  const sats = utxos.reduce((s, u) => s + u.satoshis, 0)
  return { address, chain, sats, utxos, source: 'whatsonchain' }
}

/** GorillaPool BananaBlocks — WoC-compatible REST. */
export async function scanAddressViaBananaBlocks(
  address: string,
  chain: Chain,
): Promise<LegacyScanResult> {
  const base = bananablocksBase(chain)
  if (!base) throw new Error(`BananaBlocks has no endpoint for chain ${chain}`)
  return scanAddressViaWocRest(base, address, chain, 'bananablocks', fetchWithDeadline)
}

/** Scan via HandCash Chain on BRC-CLOUD (provider rotation server-side). */
export async function scanAddressViaHandcashChain(
  address: string,
  chain: Chain,
): Promise<LegacyScanResult> {
  const result = await cloudAddressUnspent(address, chain)
  if (!result) throw new Error('HandCash Chain unspent unavailable')
  const utxos: LegacyUtxo[] = result.utxos.map((r) => ({
    outpoint: r.outpoint,
    txid: r.txid,
    vout: r.vout,
    satoshis: r.satoshis,
    height: r.height,
  }))
  return {
    address,
    chain,
    sats: result.sats,
    utxos,
    source: 'handcash-chain',
  }
}

/** Scan via toolbox Services.getUtxoStatus on the address locking script. */
export async function scanAddressViaServices(
  services: Services,
  address: string,
  chain: Chain,
): Promise<LegacyScanResult> {
  const lockingScript = new P2PKH().lock(address).toHex()
  const status = await services.getUtxoStatus(lockingScript, 'script')
  if (status.status === 'error') {
    throw new Error(status.error?.message ?? 'getUtxoStatus failed')
  }
  const utxos: LegacyUtxo[] = (status.details ?? [])
    .filter((d) => d.txid != null && d.index != null)
    .map((d) => ({
      outpoint: `${d.txid}.${d.index}`,
      txid: d.txid!,
      vout: d.index!,
      satoshis: d.satoshis ?? 0,
      height: d.height,
    }))
  refuseCappedPage('services', utxos.length)
  const sats = utxos.reduce((s, u) => s + u.satoshis, 0)
  return { address, chain, sats, utxos, source: 'services' }
}

/**
 * First success wins, with hosts started `staggerMs` apart.
 *
 * The old shape was strictly serial, so a host that accepted the socket and went
 * quiet cost its full deadline before the next one was even asked. A host that
 * fails outright promotes its successor immediately; a host that is merely slow
 * keeps running while the next one starts beside it.
 */
async function firstSuccessStaggered<T>(
  starters: ReadonlyArray<() => Promise<T>>,
  staggerMs: number,
): Promise<T> {
  if (starters.length === 0) throw new Error('No UTXO scan provider available')
  if (starters.length === 1) return starters[0]!()

  return new Promise<T>((resolve, reject) => {
    let settled = false
    let launched = 0
    let failures = 0
    let lastError: unknown
    const timers: Array<ReturnType<typeof setTimeout>> = []

    const settle = (apply: () => void): void => {
      if (settled) return
      settled = true
      for (const t of timers) clearTimeout(t)
      apply()
    }

    const launchNext = (): void => {
      if (settled || launched >= starters.length) return
      const starter = starters[launched++]!
      const isLast = launched >= starters.length
      if (!isLast) timers.push(setTimeout(launchNext, staggerMs))

      starter().then(
        (value) => settle(() => resolve(value)),
        (err) => {
          lastError = err
          failures += 1
          if (failures >= starters.length) {
            settle(() => reject(lastError))
            return
          }
          // Don't wait out the stagger behind a host that already gave up.
          launchNext()
        },
      )
    }

    launchNext()
  })
}

/** WhatsOnChain occasionally omits sat amounts; borrow them from services. */
async function enrichZeroSatRows(
  woc: LegacyScanResult,
  wallet: ActiveWallet,
): Promise<LegacyScanResult> {
  if (!woc.utxos.some((u) => !(u.satoshis > 0)) || !wallet.services) return woc
  try {
    const viaServices = await scanAddressViaServices(
      wallet.services,
      wallet.address,
      wallet.chain,
    )
    const byOp = new Map(viaServices.utxos.map((u) => [u.outpoint.toLowerCase(), u]))
    const merged = woc.utxos.map((u) => {
      if (u.satoshis > 0) return u
      const alt = byOp.get(u.outpoint.toLowerCase())
      return alt && alt.satoshis > 0 ? { ...u, satoshis: alt.satoshis } : u
    })
    const sats = merged.reduce((s, u) => s + u.satoshis, 0)
    return { ...woc, utxos: merged, sats }
  } catch {
    return woc
  }
}

/**
 * Bitails is the primary explorer. Known hosts next. BananaBlocks is last-resort
 * only — unknown reliability, never the preferred or hedge partner.
 *
 * Hosts are staggered rather than raced outright: the common case stays a single
 * request, and only a stalled host costs a second one.
 */
export async function scanLegacyAddress(active?: ActiveWallet | null): Promise<LegacyScanResult> {
  const wallet = active ?? getActiveWallet()
  if (!wallet) throw new Error('Wallet locked')
  return scanAddressForUtxos(wallet.address, wallet.chain, wallet)
}

export async function scanAddressForUtxos(
  address: string,
  chain: Chain,
  wallet?: ActiveWallet | null,
): Promise<LegacyScanResult> {
  if (isNetworkDisabled()) {
    return {
      address,
      chain,
      sats: 0,
      utxos: [],
      source: 'services',
      error: 'Network access is disabled in wallet settings.',
    }
  }

  const now = Date.now()
  const starters: Array<() => Promise<LegacyScanResult>> = []

  if (isViteDevBrowser() && handcashChainLikelyUp() && now >= handcashChainCooldownUntil) {
    starters.push(async () => {
      try {
        const result = await scanAddressViaHandcashChain(address, chain)
        handcashChainCooldownUntil = 0
        return result
      } catch (err) {
        handcashChainCooldownUntil = Date.now() + HOST_COOLDOWN_MS
        console.info('[legacy-scan] HandCash Chain failed', err)
        throw err
      }
    })
  }

  if (bitailsBase(chain)) {
    if (now >= bitailsCooldownUntil) {
      starters.push(async () => {
        try {
          const result = await scanAddressViaBitails(address, chain)
          bitailsCooldownUntil = 0
          return result
        } catch (err) {
          // Abort = deadline under load, not a dead host — keep asking next poll.
          if (!isAbortError(err)) {
            bitailsCooldownUntil = Date.now() + HOST_COOLDOWN_MS
          }
          console.warn('[legacy-scan] Bitails failed', err)
          throw err
        }
      })
    } else {
      console.info('[legacy-scan] skipping Bitails (recently failed)')
    }
  }

  if (handcashChainLikelyUp() && now >= handcashChainCooldownUntil) {
    starters.push(async () => {
      try {
        const result = await scanAddressViaHandcashChain(address, chain)
        handcashChainCooldownUntil = 0
        return result
      } catch (err) {
        handcashChainCooldownUntil = Date.now() + HOST_COOLDOWN_MS
        console.info('[legacy-scan] HandCash Chain failed', err)
        throw err
      }
    })
  } else if (!handcashChainLikelyUp()) {
    console.info('[legacy-scan] skipping HandCash Chain (dependency health: down)')
  } else {
    console.info('[legacy-scan] skipping HandCash Chain (recently failed)')
  }

  if (now >= wocCooldownUntil) {
    starters.push(async () => {
      try {
        const woc = await scanAddressViaWhatsOnChain(address, chain)
        wocCooldownUntil = 0
        return wallet ? await enrichZeroSatRows(woc, wallet) : woc
      } catch (err) {
        wocCooldownUntil = Date.now() + HOST_COOLDOWN_MS
        console.warn('[legacy-scan] WhatsOnChain failed', err)
        throw err
      }
    })
  } else {
    console.info('[legacy-scan] skipping WhatsOnChain (recently failed)')
  }

  const services = wallet?.services
  if (services) {
    starters.push(async () => {
      const viaServices = await scanAddressViaServices(
        services,
        address,
        chain,
      )
      // Services sometimes omit satoshis (0) — those cannot be classified as funding.
      if (viaServices.utxos.length > 0 && viaServices.utxos.every((u) => !(u.satoshis > 0))) {
        console.warn(
          '[legacy-scan] services returned UTXOs without sat amounts — cannot import funding',
        )
      }
      return viaServices
    })
  }

  // BananaBlocks last — optional GorillaPool mirror, never preferred / never hedge #2.
  if (bananablocksBase(chain)) {
    if (now >= bananablocksCooldownUntil) {
      starters.push(async () => {
        try {
          const result = await scanAddressViaBananaBlocks(address, chain)
          bananablocksCooldownUntil = 0
          return result
        } catch (err) {
          // Abort = deadline under load, not a dead host — keep asking next poll.
          if (!isAbortError(err)) {
            bananablocksCooldownUntil = Date.now() + HOST_COOLDOWN_MS
          }
          console.warn('[legacy-scan] BananaBlocks failed', err)
          throw err
        }
      })
    } else {
      console.info('[legacy-scan] skipping BananaBlocks (recently failed)')
    }
  }

  return firstSuccessStaggered(starters, SCAN_HEDGE_MS)
}

/**
 * Import scanned legacy P2PKH UTXOs into BRC-100 managed change.
 *
 * Callers should already have filtered via {@link chooseLegacySweepPath} /
 * `classifyLegacyUtxos` so only `funding` reaches here. This function still
 * fail-closes on anything that is not a sweep path — never invent a parallel
 * `satoshis > 1` gate that could re-admit assets or companion dust.
 *
 * HARD RULES:
 * - only {@link isSweepableFunding} outs are swept
 * - same outpoint is never swept twice (durable + in-flight guards)
 */
/** A legacy UTXO successfully swept into managed change — drives receive activity. */
export type LegacyFundingReceipt = {
  outpoint: string
  satoshis: number
  /** Incoming payment txid (source of the UTXO). */
  receiveTxid: string
  /** Sweep that internalized the funds, when the toolbox reported one. */
  sweepTxid?: string
}

/**
 * Split loaded outpoints into cash and assets. Held outputs stay on the
 * address and are released by the caller, never marked imported.
 */
function holdLegacyAssets(
  outpoints: string[],
  beefBin: BEEF,
): { ready: string[]; held: number } {
  if (outpoints.length === 0) return { ready: [], held: 0 }
  // An unreadable package cannot be signed against either; the sweep that
  // follows refuses it, so nothing here may be mistaken for cash.
  let beef: Beef | null = null
  try {
    beef = beefBin.length > 0 ? Beef.fromBinary(Array.from(beefBin)) : null
  } catch {
    beef = null
  }
  const jigsByTxid = new Map<string, Set<number>>()
  const ready: string[] = []
  let held = 0
  for (const outpoint of outpoints) {
    const point = parseOutpoint(outpoint)
    const tx = point ? beef?.findTxid(point.txid)?.tx : undefined
    const output = point ? tx?.outputs[point.vout] : undefined
    if (!point || !tx || !output) {
      ready.push(outpoint)
      continue
    }
    let jigs = jigsByTxid.get(point.txid)
    if (!jigs) {
      jigs = runJigVouts(tx)
      jigsByTxid.set(point.txid, jigs)
    }
    const decision = chooseLegacyFundingScript({
      lockingScriptHex: output.lockingScript?.toHex(),
      runJig: jigs.has(point.vout),
    })
    if (decision.path === 'sweep') {
      ready.push(outpoint)
      continue
    }
    held += 1
    console.warn(`[legacy] holding ${outpoint} — ${decision.reason}, not cash`)
  }
  return { ready, held }
}

export async function importLegacyUtxos(
  utxos: LegacyUtxo[],
  active?: ActiveWallet | null,
  /** Who signs the coins — a key per outpoint lets many addresses share transactions. */
  opts?: { spendKeys?: SweepSpendKeys },
): Promise<{
  imported: number
  failed: number
  errors: string[]
  skippedOneSats: number
  /** Outputs that cannot fund their own sweep — see {@link MIN_SWEEPABLE_SATS}. */
  skippedUneconomical: number
  skippedKnown: number
  /** Fundable-sized outputs that are assets, not cash — see {@link chooseLegacyFundingScript}. */
  skippedAssets: number
  importedOutpoints: string[]
  importedReceipts: LegacyFundingReceipt[]
}> {
  const wallet = active ?? getActiveWallet()
  if (!wallet) throw new Error('Wallet locked')

  let skippedOneSats = 0
  let skippedUneconomical = 0
  const safe: LegacyUtxo[] = []
  for (const u of utxos) {
    const decision = chooseLegacySweepPath(u)
    if (decision.path === 'sweep') {
      safe.push(u)
      continue
    }
    if (decision.reason === 'oneSat') skippedOneSats += 1
    else if (decision.reason === 'uneconomical') skippedUneconomical += 1
  }
  const byOutpoint = new Map(safe.map((u) => [u.outpoint.trim().toLowerCase(), u]))
  if (skippedOneSats > 0) {
    console.warn(
      `[legacy] refused to sweep ${skippedOneSats} one-sat outpoint(s) — possible ordinals`,
    )
  }
  if (skippedUneconomical > 0) {
    console.info(
      `[legacy] holding ${skippedUneconomical} output(s) under ${MIN_SWEEPABLE_SATS} sats —` +
        ` not a sweep path (see chooseLegacySweepPath)`,
    )
  }
  if (safe.length === 0) {
    return {
      imported: 0,
      failed: 0,
      errors: [],
      skippedOneSats,
      skippedUneconomical,
      skippedKnown: 0,
      skippedAssets: 0,
      importedOutpoints: [],
      importedReceipts: [],
    }
  }

  const candidates = safe.map((u) => u.outpoint)
  const outpoints = beginLegacyImport(candidates)
  const skippedKnown = candidates.length - outpoints.length
  let skippedAssets = 0
  if (skippedKnown > 0) {
    console.info(`[legacy] skipped ${skippedKnown} already-imported or in-flight outpoint(s)`)
  }
  if (outpoints.length === 0) {
    return {
      imported: 0,
      failed: 0,
      errors: [],
      skippedOneSats,
      skippedUneconomical,
      skippedKnown,
      skippedAssets: 0,
      importedOutpoints: [],
      importedReceipts: [],
    }
  }

  try {
    // Supply the deposit bodies rather than letting the toolbox walk merkle
    // ancestry. Visible-on-chain (unconfirmed included) is enough for cash.
    // The sweep is not a receive until ARC accepts it.
    const built = await buildLegacyInputBeef(wallet.services, outpoints)
    const cash = holdLegacyAssets(built.ready, built.beef)
    skippedAssets = cash.held
    const results =
      cash.ready.length > 0
        ? await sweepVisibleP2pkhOutpoints(
            wallet,
            cash.ready,
            built.beef,
            opts?.spendKeys,
          )
        : []
    // Unreadable outpoints are reported as ordinary failures so they fall
    // through to `releaseLegacyImport` below and are retried on the next scan.
    results.push(
      ...built.failures.map((f) => ({
        outpoint: f.outpoint,
        success: false,
        error: `could not load outpoint: ${f.reason}`,
      })),
    )

    const errors: string[] = []
    const succeeded: Array<{ outpoint: string; txid?: string }> = []
    const importedReceipts: LegacyFundingReceipt[] = []
    let imported = 0
    let failed = 0
    for (const r of results) {
      const op = String(r.outpoint || '').trim().toLowerCase()
      if (r.success) {
        imported += 1
        // Keep the sweep txid: a retry has to prove this transaction never landed.
        if (op) {
          succeeded.push({ outpoint: op, txid: r.txid })
          const source = byOutpoint.get(op)
          if (source && source.satoshis > 0) {
            importedReceipts.push({
              outpoint: op,
              satoshis: source.satoshis,
              receiveTxid: source.txid.trim().toLowerCase(),
              ...(r.txid?.trim() ? { sweepTxid: r.txid.trim().toLowerCase() } : {}),
            })
          }
        }
      } else {
        failed += 1
        if (r.error) errors.push(`${r.outpoint}: ${r.error}`)
        // Only permanently skip on clear “already ours / already spent” — never on
        // transient “not found” / indexer lag (that blacklisted live deposits).
        const err = (r.error || '').toLowerCase()
        if (
          op &&
          (/already (?:spent|imported|internalized|in (?:the )?wallet|ours)/i.test(err) ||
            /double.?spend/i.test(err) ||
            /output (?:is )?not spendable/i.test(err))
        ) {
          // Mark known — not a fresh receive, so leave importedReceipts alone.
          succeeded.push({ outpoint: op, txid: r.txid })
        }
      }
    }
    markLegacyImported(succeeded)
    const importedOutpoints = importedReceipts.map((r) => r.outpoint)
    const succeededSet = new Set(succeeded.map((s) => s.outpoint))
    releaseLegacyImport(outpoints.filter((op) => !succeededSet.has(op)))
    return {
      imported,
      failed,
      errors,
      skippedOneSats,
      skippedUneconomical,
      skippedKnown,
      skippedAssets,
      importedOutpoints,
      importedReceipts,
    }
  } catch (err) {
    releaseLegacyImport(outpoints)
    throw err
  }
}
