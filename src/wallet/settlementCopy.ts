/**
 * User-facing settlement language.
 *
 * Internal buckets stay (`pendingChange`, Activity `status: pending`). This
 * module is the only place those become words on screen. "Pending" as
 * "a service is processing this" is forbidden.
 *
 *   Signed       — local cheque (Atomic BEEF). Assumed the moment it is signed.
 *                  Miner acceptance is a background chase, not this phrase.
 *   Sent         — a provider accepted/announced the signed body
 *   Seen         — another network observer reported it
 *   Confirmed    — BUMP vs this device's headers; the UI returns to its timestamp
 */
import {
  humanInvalidationCause,
  type ArcStatus,
  type TxDiagnosticCode,
  type TxInvalidationCause,
  type TxStatus,
} from './txLifecycle'

export type SettlementPhrase =
  | 'signed'
  | 'sent'
  | 'seen'
  | 'retrying'
  | 'orphaned'
  | 'invalidated'
  | 'confirmed'

export type SettlementCopy = {
  phrase: SettlementPhrase
  confirmations: number | null
}

export function confirmationsFromHeights(
  minedHeight: number | null | undefined,
  tipHeight: number | null | undefined,
): number | null {
  if (
    minedHeight == null ||
    tipHeight == null ||
    !Number.isFinite(minedHeight) ||
    !Number.isFinite(tipHeight)
  ) {
    return null
  }
  const mined = Math.trunc(minedHeight)
  const tip = Math.trunc(tipHeight)
  if (mined <= 0 || tip < mined) return null
  return tip - mined + 1
}

export function classifyActivitySettlement(args: {
  status?: 'pending' | 'complete' | 'failed'
  hasTxid: boolean
  chainProof?: 'unconfirmed' | 'headerProven' | null
  arcStatus?: ArcStatus | null
  txStatus?: TxStatus | null
  diagnostic?: TxDiagnosticCode | null
  invalidationCause?: TxInvalidationCause | null
  conflictTxid?: string | null
  retrying?: boolean
}): SettlementPhrase {
  if (args.txStatus === 'REORG_ORPHANED') return 'orphaned'
  if (
    args.invalidationCause != null ||
    args.conflictTxid != null ||
    args.diagnostic === 'ARC_DOUBLE_SPEND' ||
    args.arcStatus === 'DOUBLE_SPEND_ATTEMPTED' ||
    (args.txStatus === 'FAILED_REJECTED' &&
      (args.diagnostic === 'ARC_REJECTED' || args.arcStatus === 'REJECTED'))
  ) {
    return 'invalidated'
  }
  if (args.chainProof === 'headerProven') return 'confirmed'
  if (args.retrying && args.arcStatus !== 'SEEN_ON_NETWORK') return 'retrying'
  if (args.arcStatus === 'SEEN_ON_NETWORK') return 'seen'
  if (
    args.arcStatus === 'STORED' ||
    args.arcStatus === 'ANNOUNCED_TO_NETWORK' ||
    args.chainProof === 'unconfirmed'
  ) return 'sent'
  // A txid is the assumption. It does not mean a miner has accepted it.
  return 'signed'
}

export function formatSettlementLabel(copy: SettlementCopy): string {
  if (copy.phrase === 'signed') return 'Signed'
  if (copy.phrase === 'sent') return 'Sent'
  if (copy.phrase === 'seen') return 'Seen on network'
  if (copy.phrase === 'retrying') return 'Retrying broadcast'
  if (copy.phrase === 'orphaned') return 'Orphaned'
  if (copy.phrase === 'invalidated') return 'Invalidated'
  const n = copy.confirmations
  if (n == null || n <= 0) return 'Confirmed'
  if (n === 1) return 'Confirmed · 1 block'
  return `Confirmed · ${n} blocks`
}

export function plainInvalidationCause(args: {
  cause?: TxInvalidationCause | null
  diagnostic?: TxDiagnosticCode | null
  detail?: string | null
}): string {
  return humanInvalidationCause(args.cause, args.detail, args.diagnostic)
}

/**
 * In-flight Activity slot. `null` means the row should keep its timestamp
 * (not a settlement story).
 */
export function inFlightSettlementLabel(args: {
  status?: 'pending' | 'complete' | 'failed'
  txid?: string
  chainProof?: 'unconfirmed' | 'headerProven' | null
  arcStatus?: ArcStatus | null
  txStatus?: TxStatus | null
  diagnostic?: TxDiagnosticCode | null
  invalidationCause?: TxInvalidationCause | null
  conflictTxid?: string | null
  retrying?: boolean
  minedHeight?: number | null
  tipHeight?: number | null
}): string | null {
  if (args.txStatus === 'REORG_ORPHANED') return 'Orphaned'
  if (
    args.invalidationCause != null ||
    args.conflictTxid != null ||
    args.diagnostic === 'ARC_DOUBLE_SPEND' ||
    args.arcStatus === 'DOUBLE_SPEND_ATTEMPTED'
  ) {
    return 'Invalidated'
  }
  if (args.status === 'failed') return null
  // No txid means nothing was signed. "Signed" is the local cheque, not the attempt.
  if (!args.txid?.trim()) return args.status === 'pending' ? 'Sending…' : null
  // A verified mined row returns to its ordinary date/time: that timestamp is
  // the compact confirmation affordance the activity feed already understands.
  if (args.chainProof === 'headerProven') return null
  const phrase = classifyActivitySettlement({
    status: args.status,
    hasTxid: Boolean(args.txid?.trim()),
    chainProof: args.chainProof,
    arcStatus: args.arcStatus,
    txStatus: args.txStatus,
    diagnostic: args.diagnostic,
    invalidationCause: args.invalidationCause,
    conflictTxid: args.conflictTxid,
    retrying: args.retrying,
  })
  return formatSettlementLabel({
    phrase,
    confirmations: confirmationsFromHeights(args.minedHeight, args.tipHeight),
  })
}
