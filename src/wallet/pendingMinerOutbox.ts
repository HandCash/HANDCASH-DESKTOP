/**
 * Durable Atomic-BEEF propagation queue.
 *
 * Signing is the optimistic UI boundary; this queue survives process exit until
 * a provider acknowledges the transaction or returns a proven hard rejection.
 */
import { errorText } from './errorText'
import { Beef } from '@bsv/sdk'
import { classifyBeefAncestryGap } from './beefCache'
import { durableGetItem, durableSetItem } from './durableStorage'
import {
  accountKeyScopeFor,
  accountLocalKey,
  accountLocalKeyFor,
  type BoundAccountKeyScope,
} from './accountLocalKeys'
import { storageRegistry } from '../storage/registry'
import {
  assertRuntimeCurrent,
  getWalletRuntime,
  type WalletRuntime,
} from './walletRuntime'
import {
  activeTransactionTrace,
  recordTransactionStage,
  type TransactionFlow,
} from './transactionTelemetry'
import {
  archiveSignedCheque,
  signedChequeAtomic,
} from './signedChequeArchive'

const KEY_BASE = storageRegistry.pendingMinerOutbox.key
const MAX_ATOMIC_BYTES = 2 * 1024 * 1024

export type PendingMinerSubmit = {
  txid: string
  /** Legacy fallback. New rows reference the body in signedChequeArchive. */
  atomic?: number[]
  bodyInArchive?: true
  createdAt: number
  attempts: number
  nextAttemptAt: number
  lastTriedAt?: number
  lastError?: string
  traceId?: string
  requestId?: string
  flow?: TransactionFlow
}

type OutboxListener = () => void
const outboxListeners = new Set<OutboxListener>()

function notifyOutboxListeners(): void {
  for (const listener of outboxListeners) listener()
}

export function subscribePendingMinerOutbox(listener: OutboxListener): () => void {
  outboxListeners.add(listener)
  return () => {
    outboxListeners.delete(listener)
  }
}

export type PendingMinerBodyVerdict =
  | { kind: 'refuse'; reason: 'invalid-shape' | 'malformed-beef' | 'subject-body-missing' }
  | { kind: 'recoverable-ancestry' }
  | { kind: 'spv-ready' }

/**
 * One verdict for the durable boundary:
 *
 * - refuse: no retry can turn these bytes into this signed transaction
 * - recoverable-ancestry: subject is signed; parent bodies may still be hydrated
 * - spv-ready: subject and required ancestry are already self-contained
 */
export function classifyPendingMinerBody(
  txid: string,
  atomic: number[],
): PendingMinerBodyVerdict {
  const id = txid.trim().toLowerCase()
  if (
    !/^[0-9a-f]{64}$/.test(id) ||
    atomic.length === 0 ||
    atomic.length > MAX_ATOMIC_BYTES ||
    !atomic.every((byte) => Number.isInteger(byte) && byte >= 0 && byte <= 255)
  ) {
    return { kind: 'refuse', reason: 'invalid-shape' }
  }
  try {
    const found = Beef.fromBinary(atomic).findTxid(id)
    if (!found?.tx || found.isTxidOnly) {
      return { kind: 'refuse', reason: 'subject-body-missing' }
    }
  } catch {
    return { kind: 'refuse', reason: 'malformed-beef' }
  }
  return classifyBeefAncestryGap(atomic) === 'missing-bodies'
    ? { kind: 'recoverable-ancestry' }
    : { kind: 'spv-ready' }
}

function storageKey(owner?: BoundAccountKeyScope): string {
  return owner ? accountLocalKeyFor(KEY_BASE, owner) : accountLocalKey(KEY_BASE)
}

function load(owner?: BoundAccountKeyScope): PendingMinerSubmit[] {
  try {
    const key = storageKey(owner)
    const parsed = JSON.parse(durableGetItem(key) || '[]') as unknown
    if (!Array.isArray(parsed)) return []
    const candidates = (parsed as PendingMinerSubmit[]).filter(
      (row) =>
        /^[0-9a-f]{64}$/i.test(row?.txid || '') &&
        ((Array.isArray(row.atomic) && row.atomic.length > 0) ||
          row.bodyInArchive === true),
    )
    const rows = candidates.filter(
      (row) => {
        const atomic = pendingAtomic(row, owner)
        // Never delete a live retry reference merely because the archive is
        // temporarily unreadable. Flush keeps it and reports the missing body.
        if (row.bodyInArchive && !atomic) return true
        return (
          !!atomic &&
          classifyPendingMinerBody(row.txid, atomic).kind !== 'refuse'
        )
      },
    )
    // Clean up rows written by older builds that only checked byte ranges.
    if (rows.length !== candidates.length) {
      durableSetItem(key, JSON.stringify(rows))
    }
    return rows
  } catch {
    return []
  }
}

function pendingAtomic(
  row: PendingMinerSubmit,
  owner?: BoundAccountKeyScope,
): number[] | null {
  if (row.bodyInArchive) return signedChequeAtomic(row.txid, owner)
  return Array.isArray(row.atomic) && row.atomic.length > 0 ? row.atomic : null
}

function compactArchivedRows(
  rows: PendingMinerSubmit[],
  owner?: BoundAccountKeyScope,
): PendingMinerSubmit[] {
  return rows.map((row) => {
    if (!signedChequeAtomic(row.txid, owner)) return row
    const { atomic: _atomic, ...compact } = row
    return { ...compact, bodyInArchive: true }
  })
}

function save(
  rows: PendingMinerSubmit[],
  owner?: BoundAccountKeyScope,
): boolean {
  // Every row is a still-live signed cheque. Never cap by evicting the oldest:
  // that strands its seal and permanently stops propagation with no verdict.
  const ok = durableSetItem(storageKey(owner), JSON.stringify(rows))
  if (ok) notifyOutboxListeners()
  return ok
}

export function enqueuePendingMinerSubmit(
  txid: string,
  atomic: number[],
  opts?: { flow?: TransactionFlow; owner?: BoundAccountKeyScope },
): boolean {
  const id = txid.trim().toLowerCase()
  const verdict = classifyPendingMinerBody(id, atomic)
  if (verdict.kind === 'refuse') {
    console.warn(
      '[minerOutbox] refusing durable body',
      id.slice(0, 12),
      verdict.reason,
    )
    return false
  }
  const rows = load(opts?.owner)
  if (rows.some((row) => row.txid === id)) return true
  const trace = activeTransactionTrace()
  const archived = archiveSignedCheque(id, atomic, {
    flow: opts?.flow ?? trace?.flow,
    owner: opts?.owner,
  })
  const next: PendingMinerSubmit = {
    txid: id,
    ...(archived
      ? { bodyInArchive: true as const }
      : { atomic: [...atomic] }),
    createdAt: Date.now(),
    attempts: 0,
    nextAttemptAt: Date.now(),
    traceId: trace?.traceId,
    requestId: trace?.requestId,
    flow: opts?.flow ?? trace?.flow,
  }
  // Older builds duplicated every Atomic BEEF in both stores. Compact those
  // rows now, before adding the new one, to recover origin quota in-place.
  const nextRows = compactArchivedRows(rows, opts?.owner)
  nextRows.push(next)
  if (!save(nextRows, opts?.owner)) {
    console.error('[minerOutbox] durable write refused', id.slice(0, 12))
    return false
  }
  recordTransactionStage('propagation_queued', {
    flow: opts?.flow ?? trace?.flow,
    traceId: trace?.traceId,
    requestId: trace?.requestId,
    txid: id,
  })
  return true
}

export function removePendingMinerSubmit(
  txid: string,
  owner?: BoundAccountKeyScope,
): void {
  const id = txid.trim().toLowerCase()
  if (!save(load(owner).filter((row) => row.txid !== id), owner)) {
    console.error('[minerOutbox] durable removal refused', id.slice(0, 12))
  }
}

/**
 * Replace a queued body with a more complete one.
 *
 * The row is stored before ancestry is merged so a crash cannot lose the
 * cheque. Without this the queue would keep re-posting the thinner body for
 * every remaining attempt and discard the ancestry each retry rebuilt.
 */
export function updatePendingMinerSubmitBody(
  txid: string,
  atomic: number[],
  owner?: BoundAccountKeyScope,
): boolean {
  const id = txid.trim().toLowerCase()
  if (classifyPendingMinerBody(id, atomic).kind === 'refuse') return false
  const rows = load(owner)
  const row = rows.find((r) => r.txid === id)
  if (!row) return false
  if (
    archiveSignedCheque(id, atomic, {
      flow: row.flow,
      owner,
      replace: true,
    })
  ) {
    delete row.atomic
    row.bodyInArchive = true
  } else {
    row.atomic = [...atomic]
    delete row.bodyInArchive
  }
  return save(compactArchivedRows(rows, owner), owner)
}

function backoffMs(attempt: number): number {
  return Math.min(15 * 60_000, 2_000 * 2 ** Math.min(9, attempt))
}

export async function flushPendingMinerOutbox(args?: {
  runtime: WalletRuntime
}): Promise<number> {
  const runtime = args?.runtime ?? getWalletRuntime()
  if (!runtime && import.meta.env?.MODE !== 'test') throw new Error('WALLET_LOCKED')
  if (runtime) assertRuntimeCurrent(runtime)
  const now = Date.now()
  const owner = runtime ? accountKeyScopeFor(runtime.instance) : undefined
  const rows = load(owner)
  if (rows.length === 0) return 0
  const keep: PendingMinerSubmit[] = []
  let accepted = 0
  const {
    submitAtomicBeefToMiners,
    minerSubmitKeepOutbox,
    reportLateMinerSubmitFailure,
  } = await import('./minerSubmit')

  for (const row of rows) {
    if (runtime) assertRuntimeCurrent(runtime)
    const atomic = pendingAtomic(row, owner)
    if (!atomic) {
      console.error('[minerOutbox] archived body missing', row.txid.slice(0, 12))
      keep.push(row)
      continue
    }
    if (row.nextAttemptAt > now) {
      keep.push(row)
      continue
    }
    const attempt = row.attempts + 1
    recordTransactionStage('provider_attempt', {
      flow: row.flow,
      traceId: row.traceId,
      requestId: row.requestId,
      retryCount: attempt,
      queueWaitMs: Math.max(0, now - row.createdAt),
      txid: row.txid,
    })
    const triedAt = Date.now()
    try {
      const result = await submitAtomicBeefToMiners(row.txid, atomic, {
        fromOutbox: true,
        ...(runtime ? { runtime } : {}),
        traceId: row.traceId,
        requestId: row.requestId,
        flow: row.flow,
        retryCount: attempt,
      })
      if (!minerSubmitKeepOutbox(result)) {
        accepted += 1
        continue
      }
      const detail =
        'summary' in result && result.summary?.detail
          ? result.summary.detail.slice(0, 180)
          : result.kind === 'queued'
            ? result.reason
            : undefined
      keep.push({
        ...row,
        attempts: attempt,
        lastTriedAt: triedAt,
        ...(detail ? { lastError: detail } : {}),
        nextAttemptAt: Date.now() + backoffMs(attempt),
      })
      continue
    } catch (error) {
      const code =
        error && typeof error === 'object' && 'code' in error
          ? String((error as { code?: unknown }).code ?? '')
          : ''
      // Incomplete ancestry is not a spent input. Keep the cheque and retry
      // once the parent bodies can ride with the subject.
      if (code === 'BEEF_ANCESTRY_INCOMPLETE') {
        keep.push({
          ...row,
          attempts: attempt,
          lastTriedAt: triedAt,
          lastError: errorText(error).slice(0, 180),
          nextAttemptAt: Date.now() + backoffMs(attempt),
        })
        continue
      }
      await reportLateMinerSubmitFailure({
        txid: row.txid,
        reason: error,
      })
      continue
    }
  }
  if (!save(keep, owner)) {
    console.error('[minerOutbox] flush checkpoint refused; previous queue remains durable')
  }
  return accepted
}

export function pendingMinerOutboxDepth(): number {
  return load().length
}

/** Read all queued miner outbox entries for the active account. */
export function listPendingMinerSubmits(
  owner?: BoundAccountKeyScope,
): PendingMinerSubmit[] {
  return load(owner)
}

/** Read one queued miner outbox entry by txid. */
export function getPendingMinerSubmit(
  txid: string,
  owner?: BoundAccountKeyScope,
): PendingMinerSubmit | null {
  const id = txid.trim().toLowerCase()
  if (!/^[0-9a-f]{64}$/.test(id)) return null
  return load(owner).find((row) => row.txid.toLowerCase() === id) ?? null
}

export type RetryMinerSubmitNowResult =
  | { kind: 'accepted'; txid: string }
  | { kind: 'queued'; txid: string; attempts: number; nextAttemptAt: number; lastError?: string }
  | { kind: 'rejected'; txid: string; reason: string }
  | { kind: 'missing'; txid: string }

/**
 * Trigger an immediate broadcast retry for one signed transaction in the outbox
 * (or from the signed cheque archive if still unconfirmed). Never creates a new spend.
 */
export async function retryPendingMinerSubmitNow(
  txid: string,
  args?: { runtime?: WalletRuntime },
): Promise<RetryMinerSubmitNowResult> {
  const id = txid.trim().toLowerCase()
  if (!/^[0-9a-f]{64}$/.test(id)) return { kind: 'missing', txid: id }
  const runtime = args?.runtime ?? getWalletRuntime()
  if (!runtime && import.meta.env?.MODE !== 'test') throw new Error('WALLET_LOCKED')
  if (runtime) assertRuntimeCurrent(runtime)
  const owner = runtime ? accountKeyScopeFor(runtime.instance) : undefined
  const rows = load(owner)
  let row = rows.find((r) => r.txid.toLowerCase() === id)
  let atomic = row ? pendingAtomic(row, owner) : signedChequeAtomic(id, owner)
  if (!atomic) {
    return { kind: 'missing', txid: id }
  }
  if (!row) {
    if (!enqueuePendingMinerSubmit(id, atomic, { owner })) {
      return { kind: 'missing', txid: id }
    }
    row = load(owner).find((r) => r.txid.toLowerCase() === id)
    if (!row) return { kind: 'missing', txid: id }
  }
  const {
    submitAtomicBeefToMiners,
    minerSubmitKeepOutbox,
    reportLateMinerSubmitFailure,
  } = await import('./minerSubmit')
  const attempt = row.attempts + 1
  const triedAt = Date.now()
  try {
    const result = await submitAtomicBeefToMiners(id, atomic, {
      fromOutbox: true,
      ...(runtime ? { runtime } : {}),
      traceId: row.traceId,
      requestId: row.requestId,
      flow: row.flow,
      retryCount: attempt,
    })
    if (!minerSubmitKeepOutbox(result)) {
      removePendingMinerSubmit(id, owner)
      return { kind: 'accepted', txid: id }
    }
    const detail =
      'summary' in result && result.summary?.detail
        ? result.summary.detail.slice(0, 180)
        : result.kind === 'queued'
          ? result.reason
          : undefined
    const nextAttemptAt = Date.now() + backoffMs(attempt)
    const updated = load(owner).map((r) =>
      r.txid.toLowerCase() === id
        ? {
            ...r,
            attempts: attempt,
            lastTriedAt: triedAt,
            ...(detail ? { lastError: detail } : {}),
            nextAttemptAt,
          }
        : r,
    )
    save(updated, owner)
    return {
      kind: 'queued',
      txid: id,
      attempts: attempt,
      nextAttemptAt,
      ...(detail ? { lastError: detail } : {}),
    }
  } catch (error) {
    const code =
      error && typeof error === 'object' && 'code' in error
        ? String((error as { code?: unknown }).code ?? '')
        : ''
    const reason = errorText(error).slice(0, 180)
    if (code === 'BEEF_ANCESTRY_INCOMPLETE') {
      const nextAttemptAt = Date.now() + backoffMs(attempt)
      const updated = load(owner).map((r) =>
        r.txid.toLowerCase() === id
          ? {
              ...r,
              attempts: attempt,
              lastTriedAt: triedAt,
              lastError: reason,
              nextAttemptAt,
            }
          : r,
      )
      save(updated, owner)
      return { kind: 'queued', txid: id, attempts: attempt, nextAttemptAt, lastError: reason }
    }
    removePendingMinerSubmit(id, owner)
    await reportLateMinerSubmitFailure({ txid: id, reason: error })
    return { kind: 'rejected', txid: id, reason }
  }
}

/** Signed transactions still waiting for a miner: `noSend` in storage, but never abortable. */
export function pendingMinerOutboxTxids(): Set<string> {
  return new Set(load().map((row) => row.txid.toLowerCase()))
}

export function __resetPendingMinerOutboxForTests(): void {
  save([])
}
