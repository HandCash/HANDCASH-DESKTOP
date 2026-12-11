/**
 * Durable dual-layer transaction store (optimistic + canonical projection).
 * ACID-ish via single-key rewrite; all mutations go through transition helpers.
 */
import { durableGetItem, durableSetItem } from './durableStorage'
import { accountLocalKey } from './accountLocalKeys'
import { storageRegistry } from '../storage/registry'
import {
  canTransitionTx,
  diagnosticFromArc,
  normalizeOutpointKey,
  type ArcStatus,
  type TxDiagnosticCode,
  type TxInvalidationCause,
  type TxRecord,
  type TxStatus,
  txStatusFromArc,
} from './txLifecycle'

const KEY_BASE = storageRegistry.txLifecycle.key
const MAX_ENTRIES = 500

type Listener = (records: TxRecord[]) => void

const listeners = new Set<Listener>()
let cache: Map<string, TxRecord> | null = null

function storageKey(): string {
  return accountLocalKey(KEY_BASE)
}

function load(): Map<string, TxRecord> {
  if (cache) return cache
  cache = new Map()
  try {
    const raw = durableGetItem(storageKey())
    if (!raw) return cache
    const parsed = JSON.parse(raw) as unknown
    if (!Array.isArray(parsed)) return cache
    for (const row of parsed) {
      const rec = coerceRecord(row)
      if (rec) cache.set(rec.id, rec)
    }
  } catch {
    // ignore corrupt store
  }
  return cache
}

function coerceRecord(row: unknown): TxRecord | null {
  if (!row || typeof row !== 'object') return null
  const r = row as Record<string, unknown>
  if (typeof r.id !== 'string' || !r.id) return null
  const status = r.status as TxStatus
  const allowed: TxStatus[] = [
    'DRAFT',
    'VALIDATING',
    'BROADCASTING',
    'SEEN_IN_MEMPOOL',
    'MINED',
    'FAILED_REJECTED',
    'REORG_ORPHANED',
  ]
  if (!allowed.includes(status)) return null
  const inputs = Array.isArray(r.inputOutpoints)
    ? r.inputOutpoints
        .filter((x): x is string => typeof x === 'string')
        .map(normalizeOutpointKey)
    : []
  return {
    id: r.id,
    status,
    txid: typeof r.txid === 'string' ? r.txid.toLowerCase() : null,
    satoshis: Math.max(0, Math.trunc(Number(r.satoshis) || 0)),
    to: typeof r.to === 'string' ? r.to : null,
    inputOutpoints: inputs,
    arcStatus: (r.arcStatus as ArcStatus | null) ?? null,
    diagnostic: (r.diagnostic as TxDiagnosticCode | null) ?? null,
    diagnosticDetail: typeof r.diagnosticDetail === 'string' ? r.diagnosticDetail : null,
    invalidationCause:
      r.invalidationCause === 'double-spend' ||
      r.invalidationCause === 'input-spent-elsewhere' ||
      r.invalidationCause === 'parent-rejected' ||
      r.invalidationCause === 'network-rejected'
        ? r.invalidationCause
        : null,
    conflictTxid:
      typeof r.conflictTxid === 'string' && /^[0-9a-f]{64}$/i.test(r.conflictTxid.trim())
        ? r.conflictTxid.trim().toLowerCase()
        : null,
    doubleSpentOutpoints: Array.isArray(r.doubleSpentOutpoints)
      ? [...new Set(r.doubleSpentOutpoints.filter((x): x is string => typeof x === 'string' && x.trim().length > 0).map(normalizeOutpointKey))]
      : [],
    minedHeight:
      typeof r.minedHeight === 'number' && Number.isFinite(r.minedHeight)
        ? Math.trunc(r.minedHeight)
        : null,
    chainProof:
      r.chainProof === 'unconfirmed' || r.chainProof === 'headerProven'
        ? r.chainProof
        : status === 'MINED'
          ? 'headerProven'
        : status === 'SEEN_IN_MEMPOOL'
            ? 'unconfirmed'
            : null,
    createdAt: typeof r.createdAt === 'number' ? r.createdAt : Date.now(),
    updatedAt: typeof r.updatedAt === 'number' ? r.updatedAt : Date.now(),
  }
}

/** Outputs of this tx are chain-unconfirmed on this device — not indexer poison. */
export function isLocalUnconfirmedTxid(txid: string): boolean {
  const rec = getTxByTxid(txid)
  if (!rec) return false
  if (rec.chainProof === 'headerProven' || rec.status === 'MINED') return false
  return (
    rec.chainProof === 'unconfirmed' ||
    rec.status === 'SEEN_IN_MEMPOOL' ||
    rec.status === 'BROADCASTING'
  )
}

/** Key the pending write belongs to, or `null` when the store is clean. */
let dirtyKey: string | null = null
/** Bumped on every in-place map write; derived indexes key on it. */
let writeVersion = 0
let flushQueued = false

/**
 * Mark the store changed; the durable write is coalesced to one per task.
 *
 * Rewriting every row through a synchronous `localStorage.setItem` on each
 * status change put seconds of blocked main thread into a burst of sends —
 * the same shape that froze the UTXO overlay. A microtask flush lands the
 * bytes before any `await` in the caller resumes, so durability is unchanged.
 */
function persist(): void {
  writeVersion += 1
  dirtyKey = storageKey()
  if (flushQueued) return
  flushQueued = true
  queueMicrotask(flushTxStore)
}

/** Write the store now. Reads never wait for it — {@link load} is the live map. */
export function flushTxStore(): void {
  flushQueued = false
  const key = dirtyKey
  if (key == null) return
  dirtyKey = null
  // An account switch between mutation and flush would write these rows under
  // the new account's key. The incoming store is already durable; drop ours.
  if (key !== storageKey()) return

  const map = load()
  const rows = [...map.values()].sort((a, b) => b.updatedAt - a.updatedAt)
  while (rows.length > MAX_ENTRIES) {
    const drop = rows.pop()
    if (drop) map.delete(drop.id)
    writeVersion += 1
  }
  durableSetItem(key, JSON.stringify(rows))
  for (const listener of listeners) listener(rows)
}

function newId(): string {
  return `tx-${Date.now().toString(16)}-${Math.random().toString(16).slice(2, 8)}`
}

export function listTxRecords(): TxRecord[] {
  return [...load().values()].sort((a, b) => b.updatedAt - a.updatedAt)
}

export function getTxRecord(id: string): TxRecord | null {
  return load().get(id) ?? null
}

/**
 * First record per txid, in map order. Activity asks once per painted row and
 * most rows have no record, so the index is rebuilt per write, not per ask.
 */
let txidIndex: { map: Map<string, TxRecord>; version: number; byTxid: Map<string, TxRecord> } | null = null

export function getTxByTxid(txid: string): TxRecord | null {
  const needle = txid.trim().toLowerCase()
  if (!/^[0-9a-f]{64}$/.test(needle)) return null
  const map = load()
  if (txidIndex?.map !== map || txidIndex.version !== writeVersion) {
    const byTxid = new Map<string, TxRecord>()
    for (const rec of map.values()) {
      if (rec.txid && !byTxid.has(rec.txid)) byTxid.set(rec.txid, rec)
    }
    txidIndex = { map, version: writeVersion, byTxid }
  }
  return txidIndex.byTxid.get(needle) ?? null
}

export function subscribeTxStore(listener: Listener): () => void {
  listeners.add(listener)
  listener(listTxRecords())
  return () => {
    listeners.delete(listener)
  }
}

export function rebindTxStoreForAccount(): void {
  // Land any coalesced write for the outgoing account before its map is gone.
  flushTxStore()
  cache = null
  const rows = listTxRecords()
  for (const listener of listeners) listener(rows)
}

export function createDraftTx(args: {
  satoshis: number
  to?: string | null
  inputOutpoints?: string[]
  id?: string
}): TxRecord {
  const now = Date.now()
  const rec: TxRecord = {
    id: args.id ?? newId(),
    status: 'DRAFT',
    txid: null,
    satoshis: Math.max(0, Math.trunc(args.satoshis)),
    to: args.to?.trim() || null,
    inputOutpoints: (args.inputOutpoints ?? []).map(normalizeOutpointKey),
    arcStatus: null,
    diagnostic: null,
    diagnosticDetail: null,
    invalidationCause: null,
    conflictTxid: null,
    doubleSpentOutpoints: [],
    minedHeight: null,
    chainProof: null,
    createdAt: now,
    updatedAt: now,
  }
  load().set(rec.id, rec)
  persist()
  return rec
}

export function transitionTx(
  id: string,
  to: TxStatus,
  patch?: Partial<
    Pick<
      TxRecord,
      | 'txid'
      | 'arcStatus'
      | 'diagnostic'
      | 'diagnosticDetail'
      | 'invalidationCause'
      | 'conflictTxid'
      | 'doubleSpentOutpoints'
      | 'minedHeight'
      | 'chainProof'
      | 'inputOutpoints'
      | 'satoshis'
      | 'to'
    >
  >,
): TxRecord | null {
  const map = load()
  const cur = map.get(id)
  if (!cur) return null
  if (!canTransitionTx(cur.status, to)) {
    console.warn('[tx-store] illegal transition', cur.status, '→', to, id)
    return null
  }
  const next: TxRecord = {
    ...cur,
    ...patch,
    status: to,
    txid: patch?.txid !== undefined ? patch.txid?.toLowerCase() ?? null : cur.txid,
    conflictTxid:
      patch?.conflictTxid !== undefined
        ? patch.conflictTxid && /^[0-9a-f]{64}$/i.test(patch.conflictTxid.trim())
          ? patch.conflictTxid.trim().toLowerCase()
          : null
        : (cur.conflictTxid ?? null),
    inputOutpoints: patch?.inputOutpoints
      ? patch.inputOutpoints.map(normalizeOutpointKey)
      : cur.inputOutpoints,
    updatedAt: Date.now(),
  }
  map.set(id, next)
  persist()
  return next
}

/** Apply ARC callback / poll — does not advance to MINED (needs SPV gate). */
export function applyArcStatus(id: string, arc: ArcStatus): TxRecord | null {
  const cur = getTxRecord(id)
  if (!cur) return null
  const mapped = txStatusFromArc(arc)
  const diag = diagnosticFromArc(arc)
  if (mapped === 'FAILED_REJECTED') {
    return transitionTx(id, 'FAILED_REJECTED', {
      arcStatus: arc,
      diagnostic: diag,
      diagnosticDetail: diag,
      invalidationCause: arc === 'DOUBLE_SPEND_ATTEMPTED' ? 'double-spend' : 'network-rejected',
    })
  }
  // ARC MINED → stay SEEN_IN_MEMPOOL until BUMP verifies.
  const target: TxStatus =
    cur.status === 'DRAFT'
      ? mapped === 'SEEN_IN_MEMPOOL'
        ? 'BROADCASTING'
        : mapped
      : mapped === 'BROADCASTING' && cur.status === 'SEEN_IN_MEMPOOL'
        ? 'SEEN_IN_MEMPOOL'
        : mapped
  if (!canTransitionTx(cur.status, target) && cur.status !== target) {
    // Allow BROADCASTING → SEEN_IN_MEMPOOL; upgrade in place when already there.
    if (cur.status === 'SEEN_IN_MEMPOOL' && target === 'SEEN_IN_MEMPOOL') {
      return transitionTx(id, 'SEEN_IN_MEMPOOL', { arcStatus: arc })
    }
    return null
  }
  return transitionTx(id, target, {
    arcStatus: arc,
    diagnostic: null,
    diagnosticDetail: null,
  })
}

/** Commit hard finality after SPV-verified BUMP. */
export function markTxMined(id: string, height: number): TxRecord | null {
  return transitionTx(id, 'MINED', {
    minedHeight: Math.trunc(height),
    chainProof: 'headerProven',
    arcStatus: 'MINED',
    diagnostic: null,
    diagnosticDetail: null,
    invalidationCause: null,
    conflictTxid: null,
  })
}

export function markTxFailed(
  id: string,
  code: TxDiagnosticCode,
  detail?: string | null,
): TxRecord | null {
  return transitionTx(id, 'FAILED_REJECTED', {
    diagnostic: code,
    diagnosticDetail: detail ?? code,
  })
}

/** Record structured invalidation (double-spend, competing input, parent reject, or node reject) by txid. */
export function markTxInvalidatedByTxid(args: {
  txid: string
  cause: TxInvalidationCause
  detail?: string | null
  conflictTxid?: string | null
  doubleSpentOutpoints?: readonly string[]
  arcStatus?: ArcStatus | null
  diagnostic?: TxDiagnosticCode | null
}): TxRecord | null {
  const needle = args.txid.trim().toLowerCase()
  if (!/^[0-9a-f]{64}$/.test(needle)) return null
  const conflict =
    args.conflictTxid && /^[0-9a-f]{64}$/i.test(args.conflictTxid.trim())
      ? args.conflictTxid.trim().toLowerCase()
      : null
  const doubleSpentOutpoints = args.doubleSpentOutpoints
    ? [...new Set(args.doubleSpentOutpoints.filter((x) => x.trim().length > 0).map(normalizeOutpointKey))]
    : []
  const diagnostic: TxDiagnosticCode =
    args.diagnostic ??
    (args.cause === 'double-spend' || args.cause === 'input-spent-elsewhere'
      ? 'ARC_DOUBLE_SPEND'
      : 'ARC_REJECTED')
  const arcStatus: ArcStatus =
    args.arcStatus ??
    (args.cause === 'double-spend' || args.cause === 'input-spent-elsewhere'
      ? 'DOUBLE_SPEND_ATTEMPTED'
      : 'REJECTED')
  let rec = getTxByTxid(needle)
  if (!rec) {
    rec = createDraftTx({ satoshis: 0 })
    transitionTx(rec.id, 'VALIDATING')
    transitionTx(rec.id, 'BROADCASTING', { txid: needle })
  }
  if (rec.status === 'FAILED_REJECTED') {
    // Enrich existing terminal failure in place with cause/conflict details.
    const updated: TxRecord = {
      ...rec,
      arcStatus: rec.arcStatus ?? arcStatus,
      diagnostic: rec.diagnostic ?? diagnostic,
      diagnosticDetail: args.detail?.trim() || rec.diagnosticDetail || diagnostic,
      invalidationCause: args.cause,
      conflictTxid: conflict ?? rec.conflictTxid ?? null,
      doubleSpentOutpoints:
        doubleSpentOutpoints.length > 0
          ? [...new Set([...(rec.doubleSpentOutpoints ?? []), ...doubleSpentOutpoints])]
          : rec.doubleSpentOutpoints ?? [],
      updatedAt: Date.now(),
    }
    load().set(rec.id, updated)
    persist()
    return updated
  }
  return transitionTx(rec.id, 'FAILED_REJECTED', {
    arcStatus,
    diagnostic,
    diagnosticDetail: args.detail?.trim() || diagnostic,
    invalidationCause: args.cause,
    conflictTxid: conflict,
    doubleSpentOutpoints,
  })
}

export function markTxReorgOrphaned(id: string): TxRecord | null {
  return transitionTx(id, 'REORG_ORPHANED', {
    minedHeight: null,
    chainProof: 'unconfirmed',
    diagnostic: 'REORG',
    diagnosticDetail: 'Block reorg orphaned this transaction',
  })
}

export function markTxReorgOrphanedByTxid(txid: string): TxRecord | null {
  const needle = txid.trim().toLowerCase()
  if (!/^[0-9a-f]{64}$/.test(needle)) return null
  const rec = getTxByTxid(needle)
  if (!rec) return null
  return markTxReorgOrphaned(rec.id)
}

/** Mark all header-proven mined txs above a reorg fork height as REORG_ORPHANED. */
export function orphanMinedTxsAboveHeight(forkHeight: number): number {
  const fork = Math.trunc(forkHeight)
  let orphaned = 0
  for (const rec of listTxRecords()) {
    if (rec.status === 'MINED' && rec.minedHeight != null && rec.minedHeight > fork) {
      if (markTxReorgOrphaned(rec.id)) orphaned += 1
    }
  }
  return orphaned
}

/** Pending confirmation set for reconcile workers. */
export function listPendingConfirmation(): TxRecord[] {
  return listTxRecords().filter(
    (r) =>
      r.status === 'BROADCASTING' ||
      r.status === 'SEEN_IN_MEMPOOL' ||
      r.status === 'REORG_ORPHANED',
  )
}

/** Test helper — wipe in-memory + durable store. */
export function __resetTxStoreForTests(): void {
  cache = new Map()
  dirtyKey = null
  flushQueued = false
  durableSetItem(storageKey(), '[]')
}
