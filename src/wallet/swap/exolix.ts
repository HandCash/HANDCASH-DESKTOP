import { errorText } from '../errorText'
import { DEFAULT_BRC_CLOUD_BASE_URL, PUBLIC_BRC_CLOUD_ORIGIN } from '../walletConfig'
import { decimalToUnits, unitsToDecimal, type SwapAsset } from './assets'

/**
 * Custodial swap quotes from BRC-CLOUD `/v1/swaps/quotes`. The wallet never
 * talks to Exolix or ChangeNOW, and never holds their API keys: the cloud
 * indexer quotes both providers and returns a ranked custodial backstop.
 * Direct P2P offers stay on this wallet and are ranked locally.
 */

export const SWAP_QUOTES_PATH = '/v1/swaps/quotes'
const TIMEOUT_MS = 10_000

export type CustodialProvider = 'exolix' | 'changenow'

export type ExolixQuote = {
  from: SwapAsset
  to: SwapAsset
  /** What the user pays, smallest units of `from`. */
  pay: bigint
  /** What the provider pays out, smallest units of `to`, after its fee and network fee. */
  receive: bigint
  /** Smallest and largest `pay` the provider takes, smallest units of `from`. */
  min: bigint
  max: bigint
  /** The provider guarantees `receive` for this quote (fixed rate). */
  fixed: true
  fetchedAt: number
  provider: CustodialProvider
  rateId?: string
}

export type ExolixRefusal =
  | { kind: 'below-min'; min: bigint }
  | { kind: 'above-max'; max: bigint }
  | { kind: 'unavailable'; detail: string }

export function swapCloudBase(base = DEFAULT_BRC_CLOUD_BASE_URL): string {
  return (base.trim() || PUBLIC_BRC_CLOUD_ORIGIN).replace(/\/+$/, '')
}

export function isCustodialProvider(value: unknown): value is CustodialProvider {
  return value === 'exolix' || value === 'changenow'
}

type QuoteBody = {
  quotes?: unknown
  best?: unknown
  providers?: unknown
  error?: unknown
  message?: unknown
}

type ProviderQuote = {
  provider?: unknown
  custodial?: unknown
  receiveUnits?: unknown
  receiveAmount?: unknown
  minAmount?: unknown
  maxAmount?: unknown
  minUnits?: unknown
  maxUnits?: unknown
  rateId?: unknown
}

type ProviderStatus = { ok?: unknown; code?: unknown; message?: unknown; minAmount?: unknown; maxAmount?: unknown; quote?: unknown }

function smallestUnits(raw: unknown): bigint | null {
  if (typeof raw === 'string' && /^(0|[1-9][0-9]*)$/.test(raw)) return BigInt(raw)
  if (typeof raw === 'number' && Number.isInteger(raw) && raw >= 0) return BigInt(raw)
  return null
}

function decimalUnits(asset: SwapAsset, raw: unknown): bigint | null {
  if (typeof raw === 'number' && Number.isFinite(raw)) return decimalToUnits(asset, raw)
  if (typeof raw === 'string' && raw.trim()) return decimalToUnits(asset, raw)
  return null
}

function asRecord(value: unknown): Record<string, unknown> | null {
  return value && typeof value === 'object' && !Array.isArray(value) ? (value as Record<string, unknown>) : null
}

function readCustodialQuote(raw: unknown, req: { from: SwapAsset; to: SwapAsset; pay: bigint }, now: number): ExolixQuote | null {
  const row = asRecord(raw) as ProviderQuote | null
  if (!row || row.custodial === false || !isCustodialProvider(row.provider)) return null
  const receive = smallestUnits(row.receiveUnits) ?? decimalUnits(req.to, row.receiveAmount)
  const min = smallestUnits(row.minUnits) ?? decimalUnits(req.from, row.minAmount) ?? 0n
  const max = smallestUnits(row.maxUnits) ?? decimalUnits(req.from, row.maxAmount) ?? req.pay
  if (receive === null || receive <= 0n) return null
  return {
    from: req.from,
    to: req.to,
    pay: req.pay,
    receive,
    min,
    max,
    fixed: true,
    fetchedAt: now,
    provider: row.provider,
    ...(typeof row.rateId === 'string' && row.rateId ? { rateId: row.rateId } : {}),
  }
}

function refusalFromProviders(providers: unknown, from: SwapAsset): ExolixRefusal {
  const rec = asRecord(providers)
  if (!rec) return { kind: 'unavailable', detail: 'No custodial swap quote' }
  for (const name of ['exolix', 'changenow'] as const) {
    const status = asRecord(rec[name]) as ProviderStatus | null
    if (!status || status.ok === true) continue
    if (status.code === 'below-min') {
      const min = decimalUnits(from, status.minAmount)
      if (min !== null) return { kind: 'below-min', min }
    }
    if (status.code === 'above-max') {
      const max = decimalUnits(from, status.maxAmount)
      if (max !== null) return { kind: 'above-max', max }
    }
  }
  const detail =
    (['exolix', 'changenow'] as const)
      .map((name) => {
        const status = asRecord(rec[name]) as ProviderStatus | null
        return typeof status?.message === 'string' ? status.message : null
      })
      .find((m) => m) ?? 'No custodial swap quote'
  return { kind: 'unavailable', detail }
}

function cloudError(body: QuoteBody, status: number): string {
  const err = asRecord(body.error)
  if (typeof err?.message === 'string' && err.message) return err.message
  if (typeof body.message === 'string' && body.message) return body.message
  return `BRC-CLOUD ${status}`
}

/**
 * Best custodial quote for `pay` of `from` in `to`, from BRC-CLOUD. P2P offers
 * are not taken from this response; the wallet verifies those locally.
 */
export async function fetchExolixQuote(
  req: { from: SwapAsset; to: SwapAsset; pay: bigint },
  opts: { fetch?: typeof fetch; now?: () => number; baseUrl?: string } = {},
): Promise<{ ok: true; quote: ExolixQuote } | { ok: false; refusal: ExolixRefusal }> {
  if (req.from === req.to || req.pay <= 0n) return { ok: false, refusal: { kind: 'unavailable', detail: 'nothing to swap' } }
  const url = new URL(`${swapCloudBase(opts.baseUrl)}${SWAP_QUOTES_PATH}`, 'https://brc-cloud.invalid')
  url.searchParams.set('from', req.from)
  url.searchParams.set('to', req.to)
  url.searchParams.set('amount', unitsToDecimal(req.from, req.pay))
  url.searchParams.set('rateType', 'fixed')
  url.searchParams.set('providers', 'exolix,changenow')
  const href = url.origin === 'https://brc-cloud.invalid' ? `${url.pathname}${url.search}` : url.toString()
  const controller = new AbortController()
  const timer = setTimeout(() => controller.abort(), TIMEOUT_MS)
  const fetchedAt = (opts.now ?? Date.now)()
  let status = 0
  let body: QuoteBody
  try {
    const res = await (opts.fetch ?? fetch)(href, { signal: controller.signal })
    status = res.status
    body = (await res.json().catch(() => ({}))) as QuoteBody
  } catch (err) {
    return { ok: false, refusal: { kind: 'unavailable', detail: errorText(err) } }
  } finally {
    clearTimeout(timer)
  }
  const quotes = Array.isArray(body.quotes) ? body.quotes : []
  for (const raw of quotes) {
    const quote = readCustodialQuote(raw, req, fetchedAt)
    if (!quote) continue
    if (req.pay < quote.min) return { ok: false, refusal: { kind: 'below-min', min: quote.min } }
    if (quote.max > 0n && req.pay > quote.max) return { ok: false, refusal: { kind: 'above-max', max: quote.max } }
    return { ok: true, quote }
  }
  const fromBest = readCustodialQuote(body.best, req, fetchedAt)
  if (fromBest) return { ok: true, quote: fromBest }
  if (status && status !== 200 && status !== 422 && status !== 503) {
    return { ok: false, refusal: { kind: 'unavailable', detail: cloudError(body, status) } }
  }
  return { ok: false, refusal: refusalFromProviders(body.providers, req.from) }
}
