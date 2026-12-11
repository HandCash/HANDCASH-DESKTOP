/**
 * The one token an Activity row projects: which phase the action is in while it
 * runs, or where its transaction stands once it is over.
 *
 *   approving · preparing · signing · broadcasting · settling   (live action)
 *   signed · sent · seen · settled · failed                     (durable row)
 *
 * The join between a live action and its durable row is exact — the row's
 * `pendingId` is the action's id, or they share a txid. No matching by time,
 * amount, or method. A live action with no row yet is shown as a row of its
 * own once the user has approved it — a request still waiting on the prompt
 * is not activity — and that row keeps the action's phase until the durable
 * row claims it; a row with no live action reads its settlement from the
 * chain record.
 */
import {
  ACTION_STAGE_LABELS,
  ACTION_STAGES,
  type ActionStage,
} from '../../machines/actionLifecycleMachine'
import type { LiveAction } from '../../wallet/actionLifecycle'
import { appDisplayName } from '../../wallet/appIdentity'
import { WALLET_ACTIVITY_ORIGIN, type ActivityEntry } from '../../wallet/appActivity'
import { confirmationsFromHeights, formatSettlementLabel } from '../../wallet/settlementCopy'
import type {
  ArcStatus,
  TxDiagnosticCode,
  TxInvalidationCause,
  TxStatus,
} from '../../wallet/txLifecycle'

export type ActivityRowState =
  | ActionStage
  | 'receiving'
  | 'signed'
  | 'sent'
  | 'seen'
  | 'retrying'
  | 'orphaned'
  | 'invalidated'
  | 'settled'
  | 'failed'

export const LIVE_ROW_PREFIX = 'live:'

function isStage(face: string): face is ActionStage {
  return (ACTION_STAGES as readonly string[]).includes(face)
}

function normalizeTxid(txid: string | null | undefined): string | null {
  const key = txid?.trim().toLowerCase()
  return key || null
}

/** The live action a durable row belongs to, if one is running. */
export function liveActionForEntry(
  entry: ActivityEntry,
  live: readonly LiveAction[]
): LiveAction | null {
  if (live.length === 0) return null
  if (entry.id.startsWith(LIVE_ROW_PREFIX)) {
    const id = entry.id.slice(LIVE_ROW_PREFIX.length)
    return live.find((action) => action.id === id) ?? null
  }
  const pendingId = entry.pendingId?.trim()
  const txid = normalizeTxid(entry.txid)
  return (
    live.find(
      (action) =>
        (pendingId && action.id === pendingId) || (txid && action.txid === txid)
    ) ?? null
  )
}

export function activityRowState(args: {
  entry: ActivityEntry
  live: LiveAction | null
  chainProof?: 'unconfirmed' | 'headerProven' | null
  arcStatus?: ArcStatus | null
  txStatus?: TxStatus | null
  diagnostic?: TxDiagnosticCode | null
  invalidationCause?: TxInvalidationCause | null
  conflictTxid?: string | null
  retrying?: boolean
}): ActivityRowState {
  const {
    entry,
    live,
    chainProof,
    arcStatus,
    txStatus,
    diagnostic,
    invalidationCause,
    conflictTxid,
    retrying,
  } = args
  // A live phase is only the work before a signature. A txid means the send is
  // assumed: Broadcasting is not a pending state, and miner acceptance does not
  // hold the row. Chain proof is what moves Signed to Unconfirmed or Confirmed.
  // Arcade rejecting it later repaints through the record.
  if (live && isStage(live.face) && !live.txid) return live.face
  if (txStatus === 'REORG_ORPHANED') return 'orphaned'
  if (
    invalidationCause != null ||
    conflictTxid != null ||
    diagnostic === 'ARC_DOUBLE_SPEND' ||
    arcStatus === 'DOUBLE_SPEND_ATTEMPTED' ||
    (txStatus === 'FAILED_REJECTED' &&
      (diagnostic === 'ARC_REJECTED' || arcStatus === 'REJECTED'))
  ) {
    return 'invalidated'
  }
  if (entry.status === 'failed') return 'failed'
  if (live?.face === 'failed' && entry.status !== 'complete') return 'failed'
  // The tx record belongs to the transaction, not to one direction of an
  // Activity leg. A self-payment can be seen by a miner while its inbound leg
  // is still internalizing. Calling that receive "Sent" beside a spinner says
  // the opposite of the work that remains.
  if (entry.kind === 'earned' && entry.status === 'pending') return 'receiving'
  if (chainProof === 'headerProven') return 'settled'
  if (retrying && arcStatus !== 'SEEN_ON_NETWORK') return 'retrying'
  if (arcStatus === 'SEEN_ON_NETWORK') return 'seen'
  if (
    arcStatus === 'STORED' ||
    arcStatus === 'ANNOUNCED_TO_NETWORK' ||
    chainProof === 'unconfirmed'
  ) return 'sent'
  // A txid is the cheque. A pending row that never got one is not Signed —
  // the send was still preparing, or it was abandoned before it signed.
  if (entry.txid) return 'signed'
  return 'settled'
}

/** Words for the state slot; null means the row keeps its timestamp. */
export function activityRowStateLabel(
  state: ActivityRowState,
  heights?: { minedHeight?: number | null; tipHeight?: number | null; retryAttempts?: number | null }
): string | null {
  if (isStage(state)) return ACTION_STAGE_LABELS[state]
  if (state === 'receiving') return 'Receiving'
  if (state === 'settled') return null
  if (state === 'failed') return 'Failed'
  if (state === 'retrying') {
    const attempts = heights?.retryAttempts ?? 0
    return attempts > 0 ? `Retrying (${attempts})` : 'Retrying broadcast'
  }
  return formatSettlementLabel({
    phrase: state,
    confirmations: confirmationsFromHeights(heights?.minedHeight, heights?.tipHeight),
  })
}

const ACTION_METHOD_WORDS: Readonly<Record<string, string>> = {
  createAction: 'transaction',
  signAction: 'signature',
  internalizeAction: 'payment',
  createMarketListingAdvert: 'listing',
  createCancelMarketListingAdvert: 'listing cancel',
  purchaseMarketListing: 'purchase',
  issueBntAsset: 'asset issue',
  mintBntAsset: 'asset mint',
  transferBntAsset: 'asset transfer',
  withdrawLtc: 'LTC payment',
  sendCoins: 'coin payment',
  createSignature: 'signature',
  encrypt: 'encryption',
  decrypt: 'decryption',
  createHmac: 'HMAC',
  revealCounterpartyKeyLinkage: 'key linkage',
  revealSpecificKeyLinkage: 'key linkage',
  acquireCertificate: 'certificate',
  proveCertificate: 'certificate',
  relinquishCertificate: 'certificate',
}

/** Requests that use keys and move no value: a failure is not a failed send. */
const KEY_ONLY_METHODS = new Set([
  'createSignature',
  'encrypt',
  'decrypt',
  'createHmac',
  'revealCounterpartyKeyLinkage',
  'revealSpecificKeyLinkage',
  'acquireCertificate',
  'proveCertificate',
  'relinquishCertificate',
])

/** What the row is called before a description or txid exists. */
export function liveActionTitle(action: LiveAction): string {
  if (action.description) return action.description
  const origin = action.origin || WALLET_ACTIVITY_ORIGIN
  const who = origin === WALLET_ACTIVITY_ORIGIN ? 'Wallet' : appDisplayName(origin)
  const what = ACTION_METHOD_WORDS[action.method] ?? 'request'
  return `${who} ${what}`
}

/** A row for an action that has no durable row yet — what the user just approved. */
export function liveActionEntry(action: LiveAction): ActivityEntry {
  return {
    id: `${LIVE_ROW_PREFIX}${action.id}`,
    origin: action.origin || WALLET_ACTIVITY_ORIGIN,
    kind: KEY_ONLY_METHODS.has(action.method) ? 'event' : 'spent',
    sats: 0,
    at: action.startedAt,
    method: action.method,
    note: liveActionTitle(action),
    status: action.face === 'failed' ? 'failed' : 'pending',
    pendingId: action.id,
    ...(action.txid ? { txid: action.txid } : {}),
    ...(action.face === 'failed' && action.error ? { failureReason: action.error } : {}),
  }
}

/**
 * A live action the feed shows as its own row while nothing durable claims it.
 * Not while approving: a request the user has not accepted is a prompt, not
 * activity — denying it must leave no trace. Not once settled: the durable row
 * is the record, and if none was written there was nothing to show.
 */
export function liveActionIsFeedRow(action: LiveAction): boolean {
  return action.face !== 'approving' && action.face !== 'settled'
}

/** Feed = durable rows + one row per approved live action nobody has recorded yet. */
export function mergeLiveActions(
  entries: readonly ActivityEntry[],
  live: readonly LiveAction[]
): ActivityEntry[] {
  const durable = entries.filter((entry) => !entry.id.startsWith(LIVE_ROW_PREFIX))
  if (live.length === 0) return durable
  const claimed = new Set<string>()
  for (const entry of durable) {
    const action = liveActionForEntry(entry, live)
    if (action) claimed.add(action.id)
  }
  const orphans = live.filter((action) => !claimed.has(action.id) && liveActionIsFeedRow(action))
  if (orphans.length === 0) return durable
  return [...orphans.map(liveActionEntry), ...durable]
}
