import { errorText } from '../errorText'
import * as Utils from '../primitives/base58check'
import { storageRegistry } from '../../storage/registry'
import { accountLocalKey } from '../accountLocalKeys'
import { durableGetItem, durableSetItem } from '../durableStorage'
import { decimalToUnits, SWAP_ASSET_INFO, unitsToDecimal, type SwapAsset } from './assets'
import { isCustodialProvider, swapCloudBase, type CustodialProvider } from './exolix'

/**
 * Running a custodial swap through BRC-CLOUD `/v1/swaps`: the wallet names
 * its own payout and refund addresses, then pays the provider deposit from
 * its own balance. Provider keys stay on the cloud. Nothing is paid unless
 * the created swap matches the quote the user confirmed.
 *
 * Each swap is recorded before the deposit is paid, so a restart never loses one.
 */

export const SWAP_CREATE_PATH = '/v1/swaps'
const TIMEOUT_MS = 15_000

export type ExolixStatus = 'wait' | 'confirmation' | 'confirmed' | 'exchanging' | 'sending' | 'success' | 'overdue' | 'refunded' | 'hold' | 'failed'
const EXOLIX_STATUSES: readonly ExolixStatus[] = ['wait', 'confirmation', 'confirmed', 'exchanging', 'sending', 'success', 'overdue', 'refunded', 'hold', 'failed']
export const EXOLIX_FINAL: readonly ExolixStatus[] = ['success', 'overdue', 'refunded', 'failed']

export function isExolixPostDeposit(status: ExolixStatus): boolean {
  return status === 'confirmation' || status === 'confirmed' || status === 'exchanging' || status === 'sending' || status === 'success' || status === 'refunded' || status === 'hold'
}

export type ExolixExchange = {
  id: string
  from: SwapAsset
  to: SwapAsset
  pay: bigint
  receive: bigint
  depositAddress: string
  withdrawalAddress: string
  status: ExolixStatus
  provider: CustodialProvider
}

export type SwapRecordStage = 'created' | 'paying' | 'paid' | 'pay-failed'

export type SwapRecord = {
  id: string
  via: CustodialProvider
  from: SwapAsset
  to: SwapAsset
  pay: string
  receive: string
  depositAddress: string
  payout: string
  stage: SwapRecordStage
  status: ExolixStatus
  /** The deposit this wallet paid. */
  txid?: string
  /** Exolix's payout (or refund) transaction, once it names one. */
  payoutTxid?: string
  error?: string
  createdAt: number
  updatedAt: number
}

export type SwapRefusalReason = 'unavailable' | 'terms-changed' | 'wrong-payout' | 'bad-deposit' | 'insufficient'

export class SwapRefusal extends Error {
  constructor(
    readonly reason: SwapRefusalReason,
    message: string,
  ) {
    super(message)
    this.name = 'SwapRefusal'
  }
}

type ExchangeBody = {
  id?: unknown
  provider?: unknown
  amount?: unknown
  amountTo?: unknown
  payAmount?: unknown
  receiveAmount?: unknown
  depositAddress?: unknown
  withdrawalAddress?: unknown
  status?: unknown
  payinTxid?: unknown
  payoutTxid?: unknown
  hashIn?: { hash?: unknown } | null
  hashOut?: { hash?: unknown } | null
  message?: unknown
  error?: unknown
  errors?: unknown
}

async function exolixCall(url: string, init: RequestInit, fetcher: typeof fetch): Promise<ExchangeBody> {
  const controller = new AbortController()
  const timer = setTimeout(() => controller.abort(), TIMEOUT_MS)
  try {
    const res = await fetcher(url, { ...init, signal: controller.signal })
    const body = (await res.json().catch(() => ({}))) as ExchangeBody
    if (!res.ok) {
      const err = body.error && typeof body.error === 'object' ? (body.error as { message?: unknown }) : null
      const detail =
        typeof err?.message === 'string'
          ? err.message
          : typeof body.message === 'string'
            ? body.message
            : body.errors
              ? JSON.stringify(body.errors)
              : `BRC-CLOUD ${res.status}`
      throw new SwapRefusal('unavailable', detail)
    }
    return body
  } catch (err) {
    if (err instanceof SwapRefusal) throw err
    throw new SwapRefusal('unavailable', errorText(err))
  } finally {
    clearTimeout(timer)
  }
}

function readExchange(body: ExchangeBody, from: SwapAsset, to: SwapAsset): ExolixExchange {
  const payRaw = body.payAmount ?? body.amount
  const receiveRaw = body.receiveAmount ?? body.amountTo
  const pay = typeof payRaw === 'number' || typeof payRaw === 'string' ? decimalToUnits(from, payRaw) : null
  const receive = typeof receiveRaw === 'number' || typeof receiveRaw === 'string' ? decimalToUnits(to, receiveRaw) : null
  const status = EXOLIX_STATUSES.find((s) => s === body.status)
  const provider = isCustodialProvider(body.provider) ? body.provider : 'exolix'
  if (typeof body.id !== 'string' || !body.id || pay === null || receive === null || typeof body.depositAddress !== 'string' || typeof body.withdrawalAddress !== 'string' || !status) {
    throw new SwapRefusal('unavailable', 'The swap provider returned an exchange this wallet cannot read.')
  }
  return { id: body.id, from, to, pay, receive, depositAddress: body.depositAddress.trim(), withdrawalAddress: body.withdrawalAddress.trim(), status, provider }
}

/** Whether `address` is a mainnet address on `asset`'s chain. */
export type AddressCheck = (asset: SwapAsset, address: string) => boolean

export function isBsvAddress(address: string): boolean {
  try {
    const { prefix, data } = Utils.fromBase58Check(address)
    return Array.isArray(prefix) && prefix.length === 1 && prefix[0] === 0x00 && data.length === 20
  } catch {
    return false
  }
}

/**
 * Open an Exolix exchange paying `withdrawal` (this wallet, on `to`) and
 * refunding to `refund` (this wallet, on `from`), and check it against the
 * confirmed quote before anything is paid.
 */
export async function createExolixExchange(
  req: { from: SwapAsset; to: SwapAsset; pay: bigint; receive: bigint; provider?: CustodialProvider; rateId?: string },
  own: { withdrawal: string; refund: string },
  opts: { fetch?: typeof fetch; validAddress: AddressCheck; baseUrl?: string },
): Promise<ExolixExchange> {
  const from = SWAP_ASSET_INFO[req.from]
  const to = SWAP_ASSET_INFO[req.to]
  const body = await exolixCall(
    `${swapCloudBase(opts.baseUrl)}${SWAP_CREATE_PATH}`,
    {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({
        provider: req.provider ?? 'auto',
        from: req.from,
        to: req.to,
        amount: unitsToDecimal(req.from, req.pay),
        withdrawalAddress: own.withdrawal,
        refundAddress: own.refund,
        rateType: 'fixed',
        minReceiveAmount: unitsToDecimal(req.to, req.receive),
        ...(req.rateId ? { rateId: req.rateId } : {}),
      }),
    },
    opts.fetch ?? fetch,
  )
  const exchange = readExchange(body, req.from, req.to)
  if (exchange.pay !== req.pay || exchange.receive < req.receive) {
    throw new SwapRefusal(
      'terms-changed',
      `Exolix now pays ${unitsToDecimal(req.to, exchange.receive)} ${to.ticker} for ${unitsToDecimal(req.from, exchange.pay)} ${from.ticker}, not the confirmed ${unitsToDecimal(req.to, req.receive)} for ${unitsToDecimal(req.from, req.pay)}. Nothing was paid.`,
    )
  }
  if (exchange.withdrawalAddress !== own.withdrawal) {
    throw new SwapRefusal('wrong-payout', 'Exolix named a payout address that is not this wallet. Nothing was paid.')
  }
  if (!opts.validAddress(req.from, exchange.depositAddress) || exchange.depositAddress === own.refund) {
    throw new SwapRefusal('bad-deposit', `Exolix's deposit address is not a ${from.label} address. Nothing was paid.`)
  }
  return exchange
}

/** Exolix's current status for an exchange, and its deposit/payout transactions once named. */
export async function fetchExolixStatus(
  exchange: { id: string; from: SwapAsset; to: SwapAsset; via?: CustodialProvider },
  opts: { fetch?: typeof fetch; baseUrl?: string } = {},
): Promise<{ status: ExolixStatus; payoutTxid?: string; depositTxid?: string }> {
  const provider = exchange.via ?? 'exolix'
  const body = await exolixCall(
    `${swapCloudBase(opts.baseUrl)}${SWAP_CREATE_PATH}/${encodeURIComponent(provider)}/${encodeURIComponent(exchange.id)}`,
    { method: 'GET' },
    opts.fetch ?? fetch,
  )
  const status = EXOLIX_STATUSES.find((s) => s === body.status)
  if (!status) throw new SwapRefusal('unavailable', 'The swap provider returned an exchange this wallet cannot read.')
  const hashOut = typeof body.payoutTxid === 'string' ? body.payoutTxid.trim().toLowerCase() : typeof body.hashOut?.hash === 'string' ? body.hashOut.hash.trim().toLowerCase() : ''
  const hashIn = typeof body.payinTxid === 'string' ? body.payinTxid.trim().toLowerCase() : typeof body.hashIn?.hash === 'string' ? body.hashIn.hash.trim().toLowerCase() : ''
  return {
    status,
    ...(/^[0-9a-f]{64}$/.test(hashOut) ? { payoutTxid: hashOut } : {}),
    ...(/^[0-9a-f]{64}$/.test(hashIn) ? { depositTxid: hashIn } : {}),
  }
}

/** How long a finished exchange is still asked for the payout transaction it has not named. */
const PAYOUT_FOLLOW_MS = 2 * 24 * 3600_000

/** Still worth asking Exolix about: paid/paying/recently-created/failed-broadcast across all post-deposit stages until terminal (`HC-S24-02`). */
const followed = (r: SwapRecord, now: number) => {
  const withinWindow = now - r.updatedAt < PAYOUT_FOLLOW_MS
  const activeStage =
    r.stage === 'paid' ||
    r.stage === 'paying' ||
    ((r.stage === 'created' || r.stage === 'pay-failed') && (Boolean(r.txid) || withinWindow))
  if (!activeStage) return false
  if (!EXOLIX_FINAL.includes(r.status)) return true
  return (r.status === 'success' || r.status === 'refunded') && !r.payoutTxid && withinWindow
}

// ── Records ────────────────────────────────────────────────────────────────

const listeners = new Set<() => void>()
const recordsKey = () => accountLocalKey(storageRegistry.swaps.key)

export function readSwapRecords(): SwapRecord[] {
  try {
    const parsed = JSON.parse(durableGetItem(recordsKey()) ?? '[]') as unknown
    return Array.isArray(parsed) ? (parsed as SwapRecord[]) : []
  } catch {
    return []
  }
}

export function writeSwapRecord(record: SwapRecord): void {
  const next = [record, ...readSwapRecords().filter((r) => r.id !== record.id)].slice(0, 50)
  if (!durableSetItem(recordsKey(), JSON.stringify(next))) throw new Error('The swap record could not be saved.')
  for (const listener of listeners) listener()
}

export function subscribeSwapRecords(listener: () => void): () => void {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

/** Every exchange Exolix has not finished (or not named the payout of); one call each. */
export function followedSwapRecords(now = Date.now()): SwapRecord[] {
  return readSwapRecords().filter((r) => followed(r, now))
}

/** Ask Exolix about every swap it has not finished; one call per open swap. */
export async function refreshSwapRecords(opts: { fetch?: typeof fetch; now?: () => number } = {}): Promise<void> {
  for (const record of followedSwapRecords((opts.now ?? Date.now)())) {
    try {
      const { status, payoutTxid, depositTxid } = await fetchExolixStatus(record, opts)
      const promotePaid = record.stage !== 'paid' && isExolixPostDeposit(status)
      const recoveredDeposit = !record.txid && Boolean(depositTxid)
      if (status !== record.status || (payoutTxid && payoutTxid !== record.payoutTxid) || promotePaid || recoveredDeposit) {
        if (status !== record.status) console.info(`[swap] exolix ${record.id} ${record.status} → ${status}`)
        if (payoutTxid && payoutTxid !== record.payoutTxid) console.info(`[swap] exolix ${record.id} payout ${payoutTxid.slice(0, 12)}`)
        const next: SwapRecord = {
          ...record,
          status,
          ...(promotePaid ? { stage: 'paid' as const, error: undefined } : {}),
          ...(payoutTxid ? { payoutTxid } : {}),
          ...(recoveredDeposit && depositTxid ? { txid: depositTxid } : {}),
          updatedAt: (opts.now ?? Date.now)(),
        }
        if (promotePaid) delete next.error
        writeSwapRecord(next)
      }
    } catch (err) {
      console.warn(`[swap] exolix ${record.id} status unavailable — ${errorText(err)}`)
    }
  }
}
