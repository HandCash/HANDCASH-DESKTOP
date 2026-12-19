/**
 * Account metadata replication bucket (`account-meta.json`).
 *
 * Replicates every `account-meta`-classified durable store in `storageRegistry`
 * (dev keys, sealed private notes, friends, blocked senders, activity
 * annotations, connected-app permissions, auto-pay, spending authorizations,
 * public identities, claimed handle, messages, call history, BSV receive
 * address counters, legacy import sources/checkpoints, market/swap ledgers,
 * and wallet config) — without bloating canonical BRC-38/BRC-39 files.
 *
 * Wire format: AES-256-GCM sealed under HKDF-SHA256(account rootKey, salt =
 * identityKey, info = "handcash account metadata v1"), identical envelope to
 * `journalReplica.ts` and wire-compatible with Rust `account_metadata.rs`.
 *
 * Merge rules (`docs/specs/persistence-funnel.md`):
 * - Create-only counters (`devKeys.next`, `bsvReceiveAddresses`) take `max`.
 * - Revocations are irreversible (`devKeys[].revokedAt` earliest wins;
 *   `connectedApps` / `spendingAuthorization` revocation tombstones win).
 * - Deletions persist as tombstones (`accountMetaTombstones`) so stale
 *   replicas never resurrect removed keys, notes, contacts, or grants.
 */
import { PrivateKey } from '@bsv/sdk'
import { sha256 } from '@noble/hashes/sha2.js'
import { bytesToHex } from '@noble/hashes/utils.js'
import { storageRegistry, type StorageRegistryName } from '../storage/registry'
import {
  accountLocalKeyFor,
  pinAccountKeyScope,
  type BoundAccountKeyScope,
} from './accountLocalKeys'
import { base64ToBytes, bytesToBase64 } from './base64Binary'
import { durableGetItem, durableSetItem } from './durableStorage'
import { knownWalletStorageIdentityKeyForUrl } from './handcashTrustRoot'
import { errorText } from './errorText'
import { ifMatchEtag } from './httpEtag'
import { signedIdentityFetch } from './identityRequestAuth'
import { isNetworkDisabled } from './networkPrefs'
import { resolveHandCashHistoryBackupUrl } from './serviceDirectory'
import type { ActiveWallet } from './session'
import { PUBLIC_BRC_CLOUD_ORIGIN } from './walletConfig'
import { getWalletRuntime } from './walletRuntime'

export const ACCOUNT_META_OBJECT = 'account-meta.json'
export const ACCOUNT_META_HKDF_INFO = 'handcash account metadata v1'
export const ACCOUNT_META_VERSION = 1 as const

const CAS_ATTEMPTS = 3
const DEBOUNCE_MS = 2_500
const RETRY_MS = 60_000
const MAX_CALL_RECORDS = 200
const MAX_RESERVATION_AGE_MS = 90 * 24 * 60 * 60_000

/**
 * Exact set of `storageRegistry` entries owned by the `account-meta` bucket.
 * Verified by `src/storage/persistenceRatchet.test.ts` against `storageRegistry`.
 */
export const ACCOUNT_META_REPLICATED_KEYS: readonly StorageRegistryName[] = Object.freeze([
  'publicIdentities',
  'activity',
  'messages',
  'privateNotes',
  'connectedApps',
  'friends',
  'callHistory',
  'blockedSenders',
  'activitySeen',
  'autoPay',
  'autoPayReservations',
  'spendingAuthorization',
  'walletConfig',
  'migrationTxids',
  'importCheckpoint',
  'importedSources',
  'arcUsdWrap',
  'swaps',
  'swapSettle',
  'listingAuthorizations',
  'marketPending',
  'marketResponses',
  'claimedHandle',
  'handlePurchases',
  'devKeys',
  'accountMetaTombstones',
  'legacyChat',
  'legacyAllowedOrigins',
  'bsvReceiveAddresses',
])

export type AccountMetaTombstones = {
  v: 1
  /** Removed dev key numbers -> removal epoch ms (irreversible). */
  devKeys: Record<string, number>
  /** Deleted private note ids -> deletion epoch ms. */
  notes: Record<string, number>
  /** Removed friend identity keys (lowercase) -> removal epoch ms. */
  friends: Record<string, number>
  /** Unblocked sender identity keys (lowercase) -> unblock epoch ms. */
  blockedSenders: Record<string, number>
  /** Revoked / disconnected app origins -> revocation epoch ms. */
  connectedApps: Record<string, number>
  /** Revoked spendingAuthorization origins -> revocation epoch ms. */
  spendingAuthorization: Record<string, number>
  /** Deleted message ids -> deletion epoch ms. */
  messages: Record<string, number>
  /** Removed legacy import source ids -> removal epoch ms. */
  importedSources: Record<string, number>
  /** Removed / completed handle purchase orderIds -> epoch ms. */
  handlePurchases: Record<string, number>
  /** Cancelled/removed listing authorizations -> epoch ms. */
  listingAuthorizations: Record<string, number>
  /** Settled/cancelled market pending orders -> epoch ms. */
  marketPending: Record<string, number>
  /** Timestamp of last explicit handle claim clear, if any. */
  claimedHandleClearedAt?: number
}

export type AccountMetaTombstoneSection = Exclude<keyof AccountMetaTombstones, 'v' | 'claimedHandleClearedAt'>

export type DevKeyLedgerSnapshot = {
  v: 3
  next: number
  keys: Array<{
    n: number
    material: { kind: 'derived' } | { kind: 'bap'; bapId: string; seq: number }
    wallet: {
      storageIdentityKey?: string
      storageUrl?: string
      pendingFunds: Array<{
        txid: string
        outputIndex: number
        satoshis: number
        derivationPrefix: string
        derivationSuffix: string
      }>
      pendingRecover: {
        txid: string
        atomicBeefB64: string
        satoshis: number
        derivationPrefix: string
        derivationSuffix: string
      } | null
    } | null
    createdAt: number
    certificate?: Record<string, unknown> | null
    revokedAt?: number | null
  }>
  /** Optional inline removal tombstones (mirrored in `tombstones.devKeys`). */
  removed?: Record<string, number>
  /** Settled fund outpoints (`txid:outputIndex` -> epoch ms); prevents stale replicas resurrecting settled funds. */
  settledFunds?: Record<string, number>
  /** Settled recovery txids (`txid` -> epoch ms); prevents stale replicas resurrecting settled recoveries. */
  settledRecovers?: Record<string, number>
}

export type SealedNotesSnapshot = {
  v: number
  notes: Array<{ id: string; savedAt: number; sealed: string }>
}

export type SealedImportedSourceEntry = {
  id: string
  updatedAt: number
  iv: string
  ct: string
}

export type SealedImportedSourcesSnapshot =
  | { v: 2; sources: SealedImportedSourceEntry[] }
  | { v: 1; iv: string; ct: string; updatedAt?: number }

export type BsvReceiveAddressSnapshot = {
  nextIndex: number
  issuedCount: number
}

export type AccountMetadataDocument = {
  v: 1
  identityKey: string
  chain: 'main' | 'test'
  updatedAt: number
  tombstones: AccountMetaTombstones
  devKeys?: DevKeyLedgerSnapshot
  privateNotes?: SealedNotesSnapshot
  friends?: Array<Record<string, unknown>>
  blockedSenders?: Array<{ identityKey: string; name: string; at: number }>
  activity?: Array<Record<string, unknown>>
  activitySeen?: unknown
  connectedApps?: Array<Record<string, unknown>>
  legacyAllowedOrigins?: string[]
  autoPay?: Record<string, Record<string, unknown>>
  autoPayReservations?: Array<{ id: string; origin: string; sats: number; at: number; txid?: string }>
  spendingAuthorization?: Record<string, { amountSats: number; description: string; grantedAt: number }>
  publicIdentities?: Record<string, unknown>
  claimedHandle?: Record<string, unknown> | null
  handlePurchases?: Array<Record<string, unknown>>
  messages?: Array<Record<string, unknown>>
  callHistory?: Array<Record<string, unknown>>
  bsvReceiveAddresses?: BsvReceiveAddressSnapshot
  importedSources?: Array<Record<string, unknown>>
  sealedImportedSources?: SealedImportedSourcesSnapshot
  importCheckpoint?: unknown[]
  migrationTxids?: string[]
  listingAuthorizations?: Array<Record<string, unknown>>
  marketPending?: Array<Record<string, unknown>>
  marketResponses?: Array<Record<string, unknown>>
  swaps?: unknown
  swapSettle?: unknown
  arcUsdWrap?: unknown
  walletConfig?: Record<string, unknown> | null
}

export type SealedAccountMetadata = {
  v: 1
  identityKey: string
  root: string
  iv: string
  ciphertext: string
}

export type AccountMetaSyncResult =
  | { kind: 'synced'; pulled: boolean; pushed: boolean; root: string }
  | { kind: 'unsupported'; reason: string }
  | { kind: 'off' }
  | { kind: 'failed'; reason: string }

const utf8 = new TextEncoder()
const utf8Dec = new TextDecoder()

export function emptyAccountTombstones(): AccountMetaTombstones {
  return {
    v: 1,
    devKeys: {},
    notes: {},
    friends: {},
    blockedSenders: {},
    connectedApps: {},
    spendingAuthorization: {},
    messages: {},
    importedSources: {},
    handlePurchases: {},
    listingAuthorizations: {},
    marketPending: {},
  }
}

function normalizeTombstones(raw: unknown): AccountMetaTombstones {
  const out = emptyAccountTombstones()
  if (!raw || typeof raw !== 'object') return out
  const obj = raw as Record<string, unknown>
  const sections: AccountMetaTombstoneSection[] = [
    'devKeys', 'notes', 'friends', 'blockedSenders', 'connectedApps',
    'spendingAuthorization', 'messages', 'importedSources', 'handlePurchases',
    'listingAuthorizations', 'marketPending',
  ]
  for (const section of sections) {
    const map = obj[section]
    if (!map || typeof map !== 'object' || Array.isArray(map)) continue
    for (const [k, v] of Object.entries(map as Record<string, unknown>)) {
      if (typeof v === 'number' && Number.isFinite(v) && v > 0) {
        out[section][k] = Math.trunc(v)
      }
    }
  }
  if (typeof obj.claimedHandleClearedAt === 'number' && Number.isFinite(obj.claimedHandleClearedAt) && obj.claimedHandleClearedAt > 0) {
    out.claimedHandleClearedAt = Math.trunc(obj.claimedHandleClearedAt)
  }
  return out
}

export function readAccountTombstones(owner: BoundAccountKeyScope): AccountMetaTombstones {
  const raw = durableGetItem(accountLocalKeyFor(storageRegistry.accountMetaTombstones.key, owner))
  if (!raw) return emptyAccountTombstones()
  try {
    return normalizeTombstones(JSON.parse(raw))
  } catch {
    return emptyAccountTombstones()
  }
}

export function writeAccountTombstones(owner: BoundAccountKeyScope, tombstones: AccountMetaTombstones): void {
  durableSetItem(accountLocalKeyFor(storageRegistry.accountMetaTombstones.key, owner), JSON.stringify(tombstones))
}

export function recordAccountTombstone(
  owner: BoundAccountKeyScope,
  section: AccountMetaTombstoneSection,
  id: string,
  at = Date.now(),
): void {
  const clean = id.trim()
  if (!clean) return
  const key = section === 'friends' || section === 'blockedSenders' ? clean.toLowerCase() : clean
  const current = readAccountTombstones(owner)
  current[section][key] = Math.max(current[section][key] ?? 0, Math.trunc(at))
  writeAccountTombstones(owner, current)
  scheduleAccountMetadataSync('mutation')
}

export function recordClaimedHandleCleared(owner: BoundAccountKeyScope, at = Date.now()): void {
  const current = readAccountTombstones(owner)
  current.claimedHandleClearedAt = Math.max(current.claimedHandleClearedAt ?? 0, Math.trunc(at))
  writeAccountTombstones(owner, current)
  scheduleAccountMetadataSync('mutation')
}

export function mergeAccountTombstones(
  a: AccountMetaTombstones,
  b: AccountMetaTombstones,
): AccountMetaTombstones {
  const out = emptyAccountTombstones()
  const sections: AccountMetaTombstoneSection[] = [
    'devKeys', 'notes', 'friends', 'blockedSenders', 'connectedApps',
    'spendingAuthorization', 'messages', 'importedSources', 'handlePurchases',
    'listingAuthorizations', 'marketPending',
  ]
  for (const section of sections) {
    const keys = new Set([...Object.keys(a[section]), ...Object.keys(b[section])])
    for (const k of [...keys].sort()) {
      const av = a[section][k] ?? 0
      const bv = b[section][k] ?? 0
      const m = Math.max(av, bv)
      if (m > 0) out[section][k] = m
    }
  }
  const cleared = Math.max(a.claimedHandleClearedAt ?? 0, b.claimedHandleClearedAt ?? 0)
  if (cleared > 0) out.claimedHandleClearedAt = cleared
  return out
}

// ── Per-store deterministic CRDT merge rules ────────────────────────────────

/**
 * Merge two DevKeyLedger v3 snapshots:
 * - `next` is a create-only monotonic counter (`max(a.next, b.next, maxN + 1)`).
 * - Keys are unioned by `n`.
 * - `revokedAt` is irreversible: if revoked on either side, earliest non-null wins.
 * - `removed` tombstones are irreversible: a removed key `n` is never resurrected.
 */
export function mergeDevKeyLedgers(
  a: DevKeyLedgerSnapshot | undefined,
  b: DevKeyLedgerSnapshot | undefined,
  tombstones: Record<string, number>,
): DevKeyLedgerSnapshot | undefined {
  if (!a && !b && Object.keys(tombstones).length === 0) return undefined
  const removed: Record<string, number> = { ...tombstones }
  for (const src of [a?.removed, b?.removed]) {
    if (!src) continue
    for (const [k, v] of Object.entries(src)) {
      if (typeof v === 'number' && Number.isFinite(v) && v > 0) {
        removed[k] = Math.max(removed[k] ?? 0, Math.trunc(v))
      }
    }
  }
  const settledFunds: Record<string, number> = {}
  for (const src of [a?.settledFunds, b?.settledFunds]) {
    if (!src) continue
    for (const [k, v] of Object.entries(src)) {
      if (typeof v === 'number' && Number.isFinite(v) && v > 0) {
        const norm = k.trim().toLowerCase()
        settledFunds[norm] = Math.max(settledFunds[norm] ?? 0, Math.trunc(v))
      }
    }
  }
  const settledRecovers: Record<string, number> = {}
  for (const src of [a?.settledRecovers, b?.settledRecovers]) {
    if (!src) continue
    for (const [k, v] of Object.entries(src)) {
      if (typeof v === 'number' && Number.isFinite(v) && v > 0) {
        const norm = k.trim().toLowerCase()
        settledRecovers[norm] = Math.max(settledRecovers[norm] ?? 0, Math.trunc(v))
      }
    }
  }
  const scrubWallet = (w: DevKeyLedgerSnapshot['keys'][number]['wallet']): DevKeyLedgerSnapshot['keys'][number]['wallet'] => {
    if (!w) return null
    const pendingFunds = w.pendingFunds.filter((f) => !settledFunds[`${f.txid.toLowerCase()}:${f.outputIndex}`])
    const pendingRecover =
      w.pendingRecover && !settledRecovers[w.pendingRecover.txid.toLowerCase()]
        ? w.pendingRecover
        : null
    const rawKey = typeof w.storageIdentityKey === 'string' && w.storageIdentityKey.trim()
      ? w.storageIdentityKey.trim().toLowerCase()
      : undefined
    const rawUrl = typeof w.storageUrl === 'string' && w.storageUrl.trim() ? w.storageUrl.trim() : undefined
    const knownKey = knownWalletStorageIdentityKeyForUrl(rawUrl)
    const storageIdentityKey = rawKey ?? knownKey ?? undefined
    const storageUrl = storageIdentityKey && knownKey ? undefined : rawUrl
    return {
      ...(storageIdentityKey ? { storageIdentityKey } : {}),
      ...(storageUrl ? { storageUrl } : {}),
      pendingFunds,
      pendingRecover,
    }
  }
  const byN = new Map<number, DevKeyLedgerSnapshot['keys'][number]>()
  const insert = (rec: DevKeyLedgerSnapshot['keys'][number]) => {
    if (!Number.isInteger(rec.n) || rec.n < 1) return
    if (removed[String(rec.n)]) return
    const cleanRec = { ...structuredClone(rec), wallet: scrubWallet(rec.wallet) }
    const existing = byN.get(rec.n)
    if (!existing) {
      byN.set(rec.n, cleanRec)
      return
    }
    // Irreversible revocation: earliest non-null revokedAt wins.
    const revA = typeof existing.revokedAt === 'number' && existing.revokedAt > 0 ? existing.revokedAt : null
    const revB = typeof cleanRec.revokedAt === 'number' && cleanRec.revokedAt > 0 ? cleanRec.revokedAt : null
    const revokedAt = revA != null && revB != null ? Math.min(revA, revB) : (revA ?? revB)
    // Preserve certificate if present on either side.
    const certificate = existing.certificate ?? cleanRec.certificate ?? null
    // Earliest non-zero createdAt wins.
    const createdAt =
      existing.createdAt > 0 && cleanRec.createdAt > 0
        ? Math.min(existing.createdAt, cleanRec.createdAt)
        : Math.max(existing.createdAt, cleanRec.createdAt)
    // Merge wallet pending funds (excluding settled tombstones) and pendingRecover.
    let wallet = existing.wallet ?? cleanRec.wallet
    if (existing.wallet && cleanRec.wallet) {
      const fundsByKey = new Map<string, DevKeyLedgerSnapshot['keys'][number]['wallet'] extends infer W ? W extends { pendingFunds: Array<infer F> } ? F : never : never>()
      for (const f of [...existing.wallet.pendingFunds, ...cleanRec.wallet.pendingFunds]) {
        const fk = `${f.txid.toLowerCase()}:${f.outputIndex}`
        if (settledFunds[fk]) continue
        fundsByKey.set(fk, f)
      }
      const pr = existing.wallet.pendingRecover ?? cleanRec.wallet.pendingRecover ?? null
      const keyA = existing.wallet.storageIdentityKey
      const keyB = cleanRec.wallet.storageIdentityKey
      const mergedIdentityKey = keyA && keyB ? (keyA <= keyB ? keyA : keyB) : (keyA ?? keyB)
      const urlA = existing.wallet.storageUrl
      const urlB = cleanRec.wallet.storageUrl
      const rawMergedUrl = urlA && urlB ? (urlA <= urlB ? urlA : urlB) : (urlA ?? urlB)
      const mergedUrl =
        mergedIdentityKey && knownWalletStorageIdentityKeyForUrl(rawMergedUrl) !== null
          ? undefined
          : rawMergedUrl
      wallet = {
        ...(mergedIdentityKey ? { storageIdentityKey: mergedIdentityKey } : {}),
        ...(mergedUrl ? { storageUrl: mergedUrl } : {}),
        pendingFunds: [...fundsByKey.values()].sort((x, y) =>
          x.txid.localeCompare(y.txid) || x.outputIndex - y.outputIndex,
        ),
        pendingRecover: pr && !settledRecovers[pr.txid.toLowerCase()] ? pr : null,
      }
    }
    byN.set(rec.n, {
      ...existing,
      createdAt,
      certificate,
      revokedAt,
      wallet,
    })
  }
  for (const rec of a?.keys ?? []) insert(rec)
  for (const rec of b?.keys ?? []) insert(rec)

  const keys = [...byN.values()].sort((x, y) => x.n - y.n)
  let maxN = 0
  for (const k of keys) if (k.n > maxN) maxN = k.n
  for (const k of Object.keys(removed)) {
    const n = Number(k)
    if (Number.isInteger(n) && n > maxN) maxN = n
  }
  const next = Math.max(a?.next ?? 1, b?.next ?? 1, maxN + 1)
  return {
    v: 3,
    next,
    keys,
    ...(Object.keys(removed).length > 0 ? { removed } : {}),
    ...(Object.keys(settledFunds).length > 0 ? { settledFunds } : {}),
    ...(Object.keys(settledRecovers).length > 0 ? { settledRecovers } : {}),
  }
}

/** Merge individually-sealed notes by id (newest savedAt wins; deleted tombstone >= savedAt deletes). */
export function mergePrivateNotes(
  a: SealedNotesSnapshot | undefined,
  b: SealedNotesSnapshot | undefined,
  deleted: Record<string, number>,
): SealedNotesSnapshot | undefined {
  if (!a && !b) return undefined
  const byId = new Map<string, { id: string; savedAt: number; sealed: string }>()
  for (const note of [...(a?.notes ?? []), ...(b?.notes ?? [])]) {
    if (!note || typeof note.id !== 'string' || typeof note.sealed !== 'string') continue
    const delAt = deleted[note.id] ?? 0
    if (delAt >= note.savedAt) continue
    const prior = byId.get(note.id)
    if (!prior || note.savedAt > prior.savedAt || (note.savedAt === prior.savedAt && note.sealed > prior.sealed)) {
      byId.set(note.id, note)
    }
  }
  return {
    v: storageRegistry.privateNotes.version,
    notes: [...byId.values()].sort((x, y) => y.savedAt - x.savedAt || x.id.localeCompare(y.id)),
  }
}

/** Merge sealed saved-import snapshots (v2 per-source CRDT with tombstones, plus v1 legacy fallback). */
export function mergeSealedImportedSources(
  a: SealedImportedSourcesSnapshot | undefined,
  b: SealedImportedSourcesSnapshot | undefined,
  deleted: Record<string, number>,
): SealedImportedSourcesSnapshot | undefined {
  if (!a && !b) return undefined
  const isV2 = (s: SealedImportedSourcesSnapshot | undefined): s is { v: 2; sources: SealedImportedSourceEntry[] } =>
    Boolean(s && s.v === 2 && Array.isArray((s as { sources?: unknown }).sources))
  const isV1 = (s: SealedImportedSourcesSnapshot | undefined): s is { v: 1; iv: string; ct: string; updatedAt?: number } =>
    Boolean(s && s.v === 1 && typeof (s as { iv?: unknown }).iv === 'string' && typeof (s as { ct?: unknown }).ct === 'string')

  if (isV2(a) || isV2(b)) {
    const byId = new Map<string, SealedImportedSourceEntry>()
    for (const src of [a, b]) {
      if (!isV2(src)) continue
      for (const item of src.sources) {
        if (!item || typeof item.id !== 'string' || typeof item.iv !== 'string' || typeof item.ct !== 'string') continue
        const updatedAt = typeof item.updatedAt === 'number' && Number.isFinite(item.updatedAt) ? Math.trunc(item.updatedAt) : 0
        const delAt = deleted[item.id] ?? 0
        if (delAt > 0 && delAt >= updatedAt) continue
        const prior = byId.get(item.id)
        if (!prior || updatedAt > prior.updatedAt || (updatedAt === prior.updatedAt && item.ct > prior.ct)) {
          byId.set(item.id, { id: item.id, updatedAt, iv: item.iv, ct: item.ct })
        }
      }
    }
    // If v2 side is empty with no tombstones and the other side carries a legacy v1 blob, preserve the v1 blob until upgraded.
    if (byId.size === 0 && Object.keys(deleted).length === 0) {
      if (isV1(a)) return a
      if (isV1(b)) return b
    }
    return {
      v: 2,
      sources: [...byId.values()].sort((x, y) => y.updatedAt - x.updatedAt || x.id.localeCompare(y.id)),
    }
  }
  if (isV1(a) && isV1(b)) {
    const ta = typeof a.updatedAt === 'number' ? a.updatedAt : 0
    const tb = typeof b.updatedAt === 'number' ? b.updatedAt : 0
    if (tb > ta) return b
    if (ta > tb) return a
    return b.ct > a.ct ? b : a
  }
  return isV1(a) ? a : isV1(b) ? b : undefined
}

function normalizedHandleKey(friend: Record<string, unknown>): string | null {
  const raw = typeof friend.handle === 'string' && friend.handle.trim()
    ? friend.handle.trim()
    : typeof friend.label === 'string' && (friend.label.trim().startsWith('$') || friend.label.trim().startsWith('@'))
      ? friend.label.trim()
      : null
  return raw ? raw.toLowerCase() : null
}

/**
 * Merge friends by normalized identityKey:
 * - Removal tombstone >= createdAt/updatedAt removes the contact.
 * - Handle-pin safety: never allow an incoming contact to repoint a handle already
 *   pinned locally to a different identity key.
 */
export function mergeFriendsLists(
  local: Array<Record<string, unknown>> | undefined,
  remote: Array<Record<string, unknown>> | undefined,
  removed: Record<string, number>,
): Array<Record<string, unknown>> | undefined {
  if (!local && !remote) return undefined
  const byIk = new Map<string, Record<string, unknown>>()
  const handlePins = new Map<string, string>()

  const accept = (friend: Record<string, unknown>, isLocal: boolean) => {
    const ik = typeof friend.identityKey === 'string' ? friend.identityKey.trim().toLowerCase() : ''
    if (!ik || typeof friend.label !== 'string') return
    const ts = Math.max(
      typeof friend.createdAt === 'number' ? friend.createdAt : 0,
      typeof friend.updatedAt === 'number' ? friend.updatedAt : 0,
    )
    const remAt = removed[ik] ?? 0
    if (remAt >= ts && remAt > 0) return
    const hKey = normalizedHandleKey(friend)
    const pinned = hKey ? handlePins.get(hKey) : undefined
    if (pinned && pinned !== ik) {
      // Handle-pin safety: deterministically keep the earlier-pinned identity (or local pin).
      if (!isLocal) return
    }
    const existing = byIk.get(ik)
    if (!existing) {
      byIk.set(ik, { ...friend, identityKey: ik })
      if (hKey && !handlePins.has(hKey)) handlePins.set(hKey, ik)
      return
    }
    const exTs = Math.max(
      typeof existing.createdAt === 'number' ? existing.createdAt : 0,
      typeof existing.updatedAt === 'number' ? existing.updatedAt : 0,
    )
    if (ts > exTs) {
      byIk.set(ik, { ...existing, ...friend, identityKey: ik })
    } else {
      byIk.set(ik, { ...friend, ...existing, identityKey: ik })
    }
  }

  for (const f of local ?? []) accept(f, true)
  for (const f of remote ?? []) accept(f, false)
  return [...byIk.values()].sort((x, y) =>
    String(x.identityKey).localeCompare(String(y.identityKey)),
  )
}

export function mergeBlockedSendersLists(
  a: Array<{ identityKey: string; name: string; at: number }> | undefined,
  b: Array<{ identityKey: string; name: string; at: number }> | undefined,
  unblocked: Record<string, number>,
): Array<{ identityKey: string; name: string; at: number }> | undefined {
  if (!a && !b) return undefined
  const byIk = new Map<string, { identityKey: string; name: string; at: number }>()
  for (const row of [...(a ?? []), ...(b ?? [])]) {
    if (!row?.identityKey) continue
    const ik = row.identityKey.trim().toLowerCase()
    const unbAt = unblocked[ik] ?? 0
    if (unbAt >= row.at) continue
    const prev = byIk.get(ik)
    if (!prev || row.at > prev.at) byIk.set(ik, { identityKey: ik, name: row.name, at: row.at })
  }
  return [...byIk.values()].sort((x, y) => x.identityKey.localeCompare(y.identityKey))
}

const ACTIVITY_STATUS_RANK: Record<string, number> = {
  pending: 1,
  complete: 2,
  failed: 2,
}

export function mergeActivityLists(
  a: Array<Record<string, unknown>> | undefined,
  b: Array<Record<string, unknown>> | undefined,
): Array<Record<string, unknown>> | undefined {
  if (!a && !b) return undefined
  const byId = new Map<string, Record<string, unknown>>()
  for (const row of [...(a ?? []), ...(b ?? [])]) {
    const id = typeof row?.id === 'string' ? row.id : ''
    if (!id) continue
    const prev = byId.get(id)
    if (!prev) {
      byId.set(id, { ...row })
      continue
    }
    const rPrev = ACTIVITY_STATUS_RANK[String(prev.status ?? 'complete')] ?? 2
    const rNext = ACTIVITY_STATUS_RANK[String(row.status ?? 'complete')] ?? 2
    const merged: Record<string, unknown> = rNext > rPrev ? { ...prev, ...row } : { ...row, ...prev }
    // archivedAt tombstone is monotonic (earliest non-null kept; never un-archived).
    const archA = typeof prev.archivedAt === 'number' && prev.archivedAt > 0 ? prev.archivedAt : null
    const archB = typeof row.archivedAt === 'number' && row.archivedAt > 0 ? row.archivedAt : null
    if (archA != null || archB != null) {
      merged.archivedAt = archA != null && archB != null ? Math.min(archA, archB) : (archA ?? archB)
    }
    byId.set(id, merged)
  }
  return [...byId.values()].sort((x, y) =>
    (Number(y.at) || 0) - (Number(x.at) || 0) || String(x.id).localeCompare(String(y.id)),
  )
}

export function mergeActivitySeen(a: unknown, b: unknown): unknown {
  if (a === undefined) return b
  if (b === undefined) return a
  if (typeof a === 'number' && typeof b === 'number') return Math.max(a, b)
  if (a && b && typeof a === 'object' && typeof b === 'object' && !Array.isArray(a) && !Array.isArray(b)) {
    const out: Record<string, unknown> = { ...(a as Record<string, unknown>) }
    for (const [k, v] of Object.entries(b as Record<string, unknown>)) {
      const prev = out[k]
      out[k] = typeof prev === 'number' && typeof v === 'number' ? Math.max(prev, v) : (v ?? prev)
    }
    return out
  }
  return a
}

export function mergeConnectedApps(
  a: Array<Record<string, unknown>> | undefined,
  b: Array<Record<string, unknown>> | undefined,
  revoked: Record<string, number>,
): Array<Record<string, unknown>> | undefined {
  if (!a && !b) return undefined
  const byOrigin = new Map<string, Record<string, unknown>>()
  for (const app of [...(a ?? []), ...(b ?? [])]) {
    const origin = typeof app?.origin === 'string' ? app.origin.trim().toLowerCase() : ''
    if (!origin) continue
    const grantedAt = Number(app.connectedAt ?? app.approvedAt ?? app.updatedAt ?? 0) || 0
    const revAt = revoked[origin] ?? 0
    // Revocation tombstone >= grant time permanently revokes the grant.
    if (revAt > 0 && revAt >= grantedAt) continue
    const prev = byOrigin.get(origin)
    if (!prev) {
      byOrigin.set(origin, { ...app, origin })
      continue
    }
    const prevAt = Number(prev.connectedAt ?? prev.approvedAt ?? prev.updatedAt ?? 0) || 0
    byOrigin.set(origin, grantedAt > prevAt ? { ...prev, ...app, origin } : { ...app, ...prev, origin })
  }
  return [...byOrigin.values()].sort((x, y) => String(x.origin).localeCompare(String(y.origin)))
}

export function mergeAutoPay(
  a: Record<string, Record<string, unknown>> | undefined,
  b: Record<string, Record<string, unknown>> | undefined,
): Record<string, Record<string, unknown>> | undefined {
  if (!a && !b) return undefined
  const out: Record<string, Record<string, unknown>> = {}
  const origins = new Set([...Object.keys(a ?? {}), ...Object.keys(b ?? {})])
  for (const origin of [...origins].sort()) {
    const va = a?.[origin]
    const vb = b?.[origin]
    if (!va) { out[origin] = vb!; continue }
    if (!vb) { out[origin] = va; continue }
    const ta = Number(va.updatedAt) || 0
    const tb = Number(vb.updatedAt) || 0
    if (ta > tb) out[origin] = va
    else if (tb > ta) out[origin] = vb
    else {
      // Tie-breaker: disabled (safer) wins over enabled.
      out[origin] = va.enabled === false ? va : vb.enabled === false ? vb : va
    }
  }
  return out
}

export function mergeAutoPayReservations(
  a: Array<{ id: string; origin: string; sats: number; at: number; txid?: string }> | undefined,
  b: Array<{ id: string; origin: string; sats: number; at: number; txid?: string }> | undefined,
  now = Date.now(),
): Array<{ id: string; origin: string; sats: number; at: number; txid?: string }> | undefined {
  if (!a && !b) return undefined
  const cutoff = now - MAX_RESERVATION_AGE_MS
  const byId = new Map<string, { id: string; origin: string; sats: number; at: number; txid?: string }>()
  for (const row of [...(a ?? []), ...(b ?? [])]) {
    if (!row?.id || row.at < cutoff) continue
    const prev = byId.get(row.id)
    if (!prev) byId.set(row.id, { ...row })
    else if (!prev.txid && row.txid) byId.set(row.id, { ...prev, txid: row.txid })
  }
  return [...byId.values()].sort((x, y) => x.at - y.at || x.id.localeCompare(y.id))
}

export function mergeSpendingAuthorizations(
  a: Record<string, { amountSats: number; description: string; grantedAt: number }> | undefined,
  b: Record<string, { amountSats: number; description: string; grantedAt: number }> | undefined,
  revoked: Record<string, number>,
): Record<string, { amountSats: number; description: string; grantedAt: number }> | undefined {
  if (!a && !b) return undefined
  const out: Record<string, { amountSats: number; description: string; grantedAt: number }> = {}
  const origins = new Set([...Object.keys(a ?? {}), ...Object.keys(b ?? {})])
  for (const origin of [...origins].sort()) {
    const va = a?.[origin]
    const vb = b?.[origin]
    const chosen = !va ? vb! : !vb ? va : vb.grantedAt > va.grantedAt ? vb : va
    const revAt = revoked[origin] ?? 0
    if (revAt > 0 && revAt >= chosen.grantedAt) continue
    out[origin] = chosen
  }
  return out
}

export function mergePublicIdentities(
  a: Record<string, unknown> | undefined,
  b: Record<string, unknown> | undefined,
): Record<string, unknown> | undefined {
  if (!a) return b
  if (!b) return a
  const byIk = new Map<string, Record<string, unknown>>()
  const addAll = (list: unknown) => {
    if (!Array.isArray(list)) return
    for (const item of list) {
      if (!item || typeof item !== 'object') continue
      const rec = item as Record<string, unknown>
      const ik = typeof rec.identityKey === 'string' ? rec.identityKey.trim().toLowerCase() : ''
      if (!ik) continue
      const prev = byIk.get(ik)
      if (!prev) {
        byIk.set(ik, { ...rec, identityKey: ik })
      } else {
        byIk.set(ik, {
          ...prev,
          ...rec,
          identityKey: ik,
          sealedKey: prev.sealedKey ?? rec.sealedKey,
          published: prev.published ?? rec.published,
        })
      }
    }
  }
  addAll(a.identities)
  addAll(b.identities)
  const pa = typeof a.presentedAt === 'string' ? a.presentedAt : ''
  const pb = typeof b.presentedAt === 'string' ? b.presentedAt : ''
  const newer = pb > pa ? b : a
  return {
    ...a,
    ...newer,
    identities: [...byIk.values()].sort((x, y) => String(x.identityKey).localeCompare(String(y.identityKey))),
  }
}

export function mergeClaimedHandle(
  a: Record<string, unknown> | null | undefined,
  b: Record<string, unknown> | null | undefined,
  clearedAt: number | undefined,
): Record<string, unknown> | null | undefined {
  if (a === undefined && b === undefined) return undefined
  const cand = [a, b].filter((x): x is Record<string, unknown> => Boolean(x && typeof x === 'object'))
    .filter((x) => !(clearedAt && clearedAt >= (Number(x.claimedAt) || 0)))
    .sort((x, y) => (Number(y.claimedAt) || 0) - (Number(x.claimedAt) || 0))
  return cand[0] ?? null
}

const PAY_STATUS_RANK: Record<string, number> = {
  pending: 1,
  sending: 2,
  sent: 3,
  accepted: 4,
  declined: 4,
  cancelled: 4,
  failed: 4,
}

export function mergeMessagesLists(
  a: Array<Record<string, unknown>> | undefined,
  b: Array<Record<string, unknown>> | undefined,
  deleted: Record<string, number>,
): Array<Record<string, unknown>> | undefined {
  if (!a && !b) return undefined
  const byId = new Map<string, Record<string, unknown>>()
  for (const msg of [...(a ?? []), ...(b ?? [])]) {
    const id = typeof msg?.id === 'string' ? msg.id : ''
    if (!id) continue
    if (deleted[id]) continue
    const prev = byId.get(id)
    if (!prev) {
      byId.set(id, { ...msg })
      continue
    }
    const prevMeta = (prev.meta && typeof prev.meta === 'object' ? prev.meta : {}) as Record<string, unknown>
    const nextMeta = (msg.meta && typeof msg.meta === 'object' ? msg.meta : {}) as Record<string, unknown>
    const prevRank = PAY_STATUS_RANK[String(prevMeta.payStatus ?? '')] ?? 0
    const nextRank = PAY_STATUS_RANK[String(nextMeta.payStatus ?? '')] ?? 0
    const readA = typeof prev.readAt === 'number' && prev.readAt > 0 ? prev.readAt : null
    const readB = typeof msg.readAt === 'number' && msg.readAt > 0 ? msg.readAt : null
    const readAt = readA != null && readB != null ? Math.min(readA, readB) : (readA ?? readB)
    byId.set(id, {
      ...prev,
      ...msg,
      ...(readAt != null ? { readAt } : {}),
      meta: nextRank >= prevRank ? { ...prevMeta, ...nextMeta } : { ...nextMeta, ...prevMeta },
    })
  }
  return [...byId.values()].sort((x, y) =>
    (Number(x.createdAt) || 0) - (Number(y.createdAt) || 0) || String(x.id).localeCompare(String(y.id)),
  )
}

export function mergeCallHistoryLists(
  a: Array<Record<string, unknown>> | undefined,
  b: Array<Record<string, unknown>> | undefined,
): Array<Record<string, unknown>> | undefined {
  if (!a && !b) return undefined
  const byId = new Map<string, Record<string, unknown>>()
  for (const row of [...(a ?? []), ...(b ?? [])]) {
    const id = typeof row?.id === 'string' ? row.id : ''
    if (!id) continue
    const prev = byId.get(id)
    if (!prev || (Number(row.endedAt) || 0) >= (Number(prev.endedAt) || 0)) byId.set(id, { ...row })
  }
  return [...byId.values()]
    .sort((x, y) => (Number(y.startedAt) || 0) - (Number(x.startedAt) || 0) || String(x.id).localeCompare(String(y.id)))
    .slice(0, MAX_CALL_RECORDS)
}

/** Create-only monotonic BSV receive address counter merge. */
export function mergeBsvReceiveAddresses(
  a: BsvReceiveAddressSnapshot | undefined,
  b: BsvReceiveAddressSnapshot | undefined,
): BsvReceiveAddressSnapshot | undefined {
  if (!a && !b) return undefined
  const nextIndex = Math.max(a?.nextIndex ?? 0, b?.nextIndex ?? 0)
  const issuedCount = Math.max(a?.issuedCount ?? 1, b?.issuedCount ?? 1, nextIndex + 1)
  return { nextIndex, issuedCount }
}

const TERMINAL_STATE_RANK: Record<string, number> = {
  pending: 1,
  open: 1,
  active: 1,
  locked: 2,
  claiming: 3,
  claimed: 4,
  settled: 4,
  complete: 4,
  refunded: 4,
  cancelled: 4,
  canceled: 4,
  failed: 4,
  expired: 4,
}

function mergeRecordsById(
  a: Array<Record<string, unknown>> | undefined,
  b: Array<Record<string, unknown>> | undefined,
  idFields: readonly string[],
  tombstones?: Record<string, number>,
): Array<Record<string, unknown>> | undefined {
  if (!a && !b) return undefined
  const listA = Array.isArray(a) ? a : []
  const listB = Array.isArray(b) ? b : []
  if (listA.length === 0 && listB.length === 0 && !Array.isArray(a) && !Array.isArray(b)) return undefined
  const byId = new Map<string, Record<string, unknown>>()
  const idOf = (rec: Record<string, unknown>): string => {
    for (const f of idFields) {
      const v = rec[f]
      if (typeof v === 'string' && v.trim()) return v.trim()
    }
    return ''
  }
  for (const rec of [...listA, ...listB]) {
    if (!rec || typeof rec !== 'object') continue
    const id = idOf(rec)
    if (!id) continue
    if (tombstones?.[id]) continue
    const prev = byId.get(id)
    if (!prev) {
      byId.set(id, { ...rec })
      continue
    }
    const rPrev = TERMINAL_STATE_RANK[String(prev.status ?? prev.state ?? '').toLowerCase()] ?? 0
    const rNext = TERMINAL_STATE_RANK[String(rec.status ?? rec.state ?? '').toLowerCase()] ?? 0
    const tPrev = Number(prev.updatedAt ?? prev.at ?? prev.createdAt ?? 0) || 0
    const tNext = Number(rec.updatedAt ?? rec.at ?? rec.createdAt ?? 0) || 0
    if (rNext > rPrev || (rNext === rPrev && tNext > tPrev)) {
      byId.set(id, { ...prev, ...rec })
    } else {
      byId.set(id, { ...rec, ...prev })
    }
  }
  return [...byId.values()].sort((x, y) => idOf(x).localeCompare(idOf(y)))
}

function mergeMapOrArrayLedger(a: unknown, b: unknown): unknown {
  if (a === undefined) return b
  if (b === undefined) return a
  if (Array.isArray(a) && Array.isArray(b)) {
    return mergeRecordsById(
      a as Array<Record<string, unknown>>,
      b as Array<Record<string, unknown>>,
      ['id', 'swapId', 'orderId', 'depositTxid', 'txid', 'outpoint'],
    )
  }
  if (a && b && typeof a === 'object' && typeof b === 'object' && !Array.isArray(a) && !Array.isArray(b)) {
    const out: Record<string, unknown> = { ...(a as Record<string, unknown>) }
    for (const [k, v] of Object.entries(b as Record<string, unknown>)) {
      const prev = out[k]
      if (prev === undefined) {
        out[k] = v
      } else if (Array.isArray(prev) && Array.isArray(v)) {
        out[k] = mergeMapOrArrayLedger(prev, v)
      } else if (prev && v && typeof prev === 'object' && typeof v === 'object') {
        const pObj = prev as Record<string, unknown>
        const vObj = v as Record<string, unknown>
        const rPrev = TERMINAL_STATE_RANK[String(pObj.status ?? pObj.state ?? '').toLowerCase()] ?? 0
        const rNext = TERMINAL_STATE_RANK[String(vObj.status ?? vObj.state ?? '').toLowerCase()] ?? 0
        const tPrev = Number(pObj.updatedAt ?? pObj.at ?? 0) || 0
        const tNext = Number(vObj.updatedAt ?? vObj.at ?? 0) || 0
        out[k] = rNext > rPrev || (rNext === rPrev && tNext > tPrev) ? { ...pObj, ...vObj } : { ...vObj, ...pObj }
      }
    }
    return out
  }
  return a
}

function mergeStringSet(a: string[] | undefined, b: string[] | undefined): string[] | undefined {
  if (!a && !b) return undefined
  return [...new Set([...(a ?? []), ...(b ?? [])].map((s) => s.trim()).filter(Boolean))].sort()
}

function mergeAppendOnlyArray(a: unknown[] | undefined, b: unknown[] | undefined): unknown[] | undefined {
  if (!a && !b) return undefined
  const seen = new Set<string>()
  const out: unknown[] = []
  for (const item of [...(a ?? []), ...(b ?? [])]) {
    const key = canonicalJson(item)
    if (seen.has(key)) continue
    seen.add(key)
    out.push(item)
  }
  return out
}

/**
 * Merge two `AccountMetadataDocument` snapshots deterministically.
 * Commutative (up to local handle-pin tie-break), associative, and idempotent.
 */
export function mergeAccountMetadataDocuments(
  local: AccountMetadataDocument,
  remote: AccountMetadataDocument,
): AccountMetadataDocument {
  const tombstones = mergeAccountTombstones(local.tombstones, remote.tombstones)
  const mergedDevKeys = mergeDevKeyLedgers(local.devKeys, remote.devKeys, tombstones.devKeys)
  if (mergedDevKeys?.removed) {
    for (const [k, v] of Object.entries(mergedDevKeys.removed)) {
      tombstones.devKeys[k] = Math.max(tombstones.devKeys[k] ?? 0, v)
    }
  }
  const mergedWalletConfig = (() => {
    if (!local.walletConfig) return remote.walletConfig
    if (!remote.walletConfig) return local.walletConfig
    const ta = Number(local.walletConfig.updatedAt) || 0
    const tb = Number(remote.walletConfig.updatedAt) || 0
    return tb > ta ? remote.walletConfig : local.walletConfig
  })()

  const out: AccountMetadataDocument = {
    v: 1,
    identityKey: local.identityKey.trim().toLowerCase(),
    chain: local.chain,
    updatedAt: Math.max(local.updatedAt, remote.updatedAt),
    tombstones,
  }
  const assign = <K extends keyof AccountMetadataDocument>(k: K, v: AccountMetadataDocument[K]) => {
    if (v !== undefined) out[k] = v
  }
  assign('devKeys', mergedDevKeys)
  assign('privateNotes', mergePrivateNotes(local.privateNotes, remote.privateNotes, tombstones.notes))
  assign('friends', mergeFriendsLists(local.friends, remote.friends, tombstones.friends))
  assign('blockedSenders', mergeBlockedSendersLists(local.blockedSenders, remote.blockedSenders, tombstones.blockedSenders))
  assign('activity', mergeActivityLists(local.activity, remote.activity))
  assign('activitySeen', mergeActivitySeen(local.activitySeen, remote.activitySeen))
  assign('connectedApps', mergeConnectedApps(local.connectedApps, remote.connectedApps, tombstones.connectedApps))
  assign(
    'legacyAllowedOrigins',
    mergeStringSet(local.legacyAllowedOrigins, remote.legacyAllowedOrigins)?.filter(
      (o) => !tombstones.connectedApps[o.toLowerCase()],
    ),
  )
  assign('autoPay', mergeAutoPay(local.autoPay, remote.autoPay))
  assign('autoPayReservations', mergeAutoPayReservations(local.autoPayReservations, remote.autoPayReservations))
  assign(
    'spendingAuthorization',
    mergeSpendingAuthorizations(
      local.spendingAuthorization,
      remote.spendingAuthorization,
      tombstones.spendingAuthorization,
    ),
  )
  assign('publicIdentities', mergePublicIdentities(local.publicIdentities, remote.publicIdentities))
  assign('claimedHandle', mergeClaimedHandle(local.claimedHandle, remote.claimedHandle, tombstones.claimedHandleClearedAt))
  assign(
    'handlePurchases',
    mergeRecordsById(local.handlePurchases, remote.handlePurchases, ['orderId', 'id'], tombstones.handlePurchases),
  )
  assign('messages', mergeMessagesLists(local.messages, remote.messages, tombstones.messages))
  assign('callHistory', mergeCallHistoryLists(local.callHistory, remote.callHistory))
  assign('bsvReceiveAddresses', mergeBsvReceiveAddresses(local.bsvReceiveAddresses, remote.bsvReceiveAddresses))
  assign(
    'importedSources',
    mergeRecordsById(local.importedSources, remote.importedSources, ['id'], tombstones.importedSources),
  )
  assign(
    'sealedImportedSources',
    mergeSealedImportedSources(local.sealedImportedSources, remote.sealedImportedSources, tombstones.importedSources),
  )
  assign('importCheckpoint', mergeAppendOnlyArray(local.importCheckpoint, remote.importCheckpoint))
  assign('migrationTxids', mergeStringSet(local.migrationTxids, remote.migrationTxids))
  assign(
    'listingAuthorizations',
    mergeRecordsById(
      local.listingAuthorizations,
      remote.listingAuthorizations,
      ['offerOutpoint', 'outpoint', 'nonce', 'id'],
      tombstones.listingAuthorizations,
    ),
  )
  assign(
    'marketPending',
    mergeRecordsById(local.marketPending, remote.marketPending, ['id', 'orderId', 'outpoint'], tombstones.marketPending),
  )
  assign('marketResponses', mergeRecordsById(local.marketResponses, remote.marketResponses, ['id', 'orderId', 'outpoint']))
  assign('swaps', mergeMapOrArrayLedger(local.swaps, remote.swaps))
  assign('swapSettle', mergeMapOrArrayLedger(local.swapSettle, remote.swapSettle))
  assign('arcUsdWrap', mergeMapOrArrayLedger(local.arcUsdWrap, remote.arcUsdWrap))
  assign('walletConfig', mergedWalletConfig)
  return out
}

// ── Canonical JSON + content root ───────────────────────────────────────────

export function canonicalJson(value: unknown): string {
  if (value === null || typeof value !== 'object') return JSON.stringify(value)
  if (Array.isArray(value)) return `[${value.map(canonicalJson).join(',')}]`
  const entries = Object.entries(value as Record<string, unknown>)
    .filter(([, v]) => v !== undefined)
    .sort(([a], [b]) => a.localeCompare(b))
  return `{${entries.map(([k, v]) => `${JSON.stringify(k)}:${canonicalJson(v)}`).join(',')}}`
}

/** Deterministic content hash ignoring wall-clock `updatedAt`. */
export function accountMetadataRoot(doc: AccountMetadataDocument): string {
  const { updatedAt: _ignore, ...content } = doc
  return bytesToHex(sha256(utf8.encode(canonicalJson(content))))
}

// ── Export / Import against local durable storage ───────────────────────────

function readJson<T>(key: string): T | undefined {
  const raw = durableGetItem(key)
  if (!raw) return undefined
  try {
    return JSON.parse(raw) as T
  } catch {
    return undefined
  }
}

function bsvReceiveKey(owner: BoundAccountKeyScope): string {
  return `${storageRegistry.bsvReceiveAddresses.key}:${owner.chain}:${owner.identityKey.trim().toLowerCase()}`
}

function readImportCheckpoint(owner: BoundAccountKeyScope): unknown[] | undefined {
  const base = accountLocalKeyFor(storageRegistry.importCheckpoint.key, owner)
  const headRaw = durableGetItem(base)
  if (!headRaw) return undefined
  const head = Number(headRaw)
  if (!Number.isSafeInteger(head) || head < 0) return undefined
  const events: unknown[] = []
  for (let i = 0; i < head && i < 4096; i += 1) {
    const ev = readJson<unknown>(`${base}:${i}`)
    if (ev !== undefined) events.push(ev)
  }
  return events
}

function writeImportCheckpoint(owner: BoundAccountKeyScope, events: unknown[]): void {
  const base = accountLocalKeyFor(storageRegistry.importCheckpoint.key, owner)
  for (let i = 0; i < events.length; i += 1) {
    durableSetItem(`${base}:${i}`, JSON.stringify(events[i]))
  }
  durableSetItem(base, String(events.length))
}

function normalizeLegacyDevKeyLedger(raw: Record<string, unknown> | undefined, owner: BoundAccountKeyScope): DevKeyLedgerSnapshot | undefined {
  if (!raw) return undefined
  if (raw.v === 3 && Array.isArray(raw.keys)) return raw as DevKeyLedgerSnapshot
  if ((raw.v === 1 || raw.v === 2) && typeof raw.generation === 'number' && Number.isInteger(raw.generation)) {
    const fallbackStorage = `https://${owner.chain === 'main' ? '' : 'staging-'}storage.babbage.systems`
    const storageUrl = raw.v === 2 && typeof raw.storageUrl === 'string' && raw.storageUrl.trim() ? raw.storageUrl.trim() : fallbackStorage
    const healedKey = knownWalletStorageIdentityKeyForUrl(storageUrl)
    const pendingFunds: NonNullable<DevKeyLedgerSnapshot['keys'][number]['wallet']>['pendingFunds'] = []
    if (raw.v === 2 && Array.isArray(raw.pendingFunds)) {
      for (const f of raw.pendingFunds as Array<Record<string, unknown>>) {
        if (typeof f?.txid === 'string' && typeof f?.derivationPrefix === 'string' && typeof f?.derivationSuffix === 'string') {
          pendingFunds.push({
            txid: f.txid.toLowerCase(),
            outputIndex: Number(f.outputIndex) || 0,
            satoshis: Number(f.satoshis) || 0,
            derivationPrefix: f.derivationPrefix,
            derivationSuffix: f.derivationSuffix,
          })
        }
      }
    } else if (raw.v === 1 && Array.isArray(raw.outputs)) {
      const sender = owner.identityKey.trim().toLowerCase()
      for (const out of raw.outputs as Array<Record<string, unknown>>) {
        const [txid = '', vout] = String(out?.outpoint ?? '').split('.')
        const lock = out?.lock as Record<string, unknown> | undefined
        if (
          out?.generation === raw.generation &&
          lock?.kind === 'brc29' &&
          String(lock.sender ?? '').toLowerCase() === sender &&
          typeof lock.derivationPrefix === 'string' &&
          typeof lock.derivationSuffix === 'string' &&
          txid.length === 64 &&
          Number.isInteger(Number(vout))
        ) {
          pendingFunds.push({
            txid: txid.toLowerCase(),
            outputIndex: Number(vout),
            satoshis: Number(out.satoshis) || 0,
            derivationPrefix: lock.derivationPrefix,
            derivationSuffix: lock.derivationSuffix,
          })
        }
      }
    }
    const pr = raw.pendingRecover && typeof raw.pendingRecover === 'object'
      ? (raw.pendingRecover as NonNullable<DevKeyLedgerSnapshot['keys'][number]['wallet']>['pendingRecover'])
      : null
    return {
      v: 3,
      next: raw.generation + 1,
      keys: [{
        n: raw.generation,
        material: { kind: 'derived' },
        wallet: {
          ...(healedKey ? { storageIdentityKey: healedKey } : { storageUrl }),
          pendingFunds,
          pendingRecover: pr,
        },
        createdAt: 0,
      }],
    }
  }
  return undefined
}

const importListeners = new Set<(owner: BoundAccountKeyScope, doc: AccountMetadataDocument) => void>()

/** Subscribe to live account-meta imports so open panels (e.g. DevKeysPanel) refresh immediately. */
export function onAccountMetadataImported(
  listener: (owner: BoundAccountKeyScope, doc: AccountMetadataDocument) => void,
): () => void {
  importListeners.add(listener)
  return () => importListeners.delete(listener)
}

/** Snapshot every `account-meta` replicated store for `owner`. */
export function exportAccountMetadata(owner: BoundAccountKeyScope): AccountMetadataDocument {
  const k = (base: string) => accountLocalKeyFor(base, owner)
  const tombstones = readAccountTombstones(owner)
  const devRaw = readJson<Record<string, unknown>>(k(storageRegistry.devKeys.key))
  const devKeys = normalizeLegacyDevKeyLedger(devRaw, owner)
  if (devKeys?.removed) {
    for (const [n, at] of Object.entries(devKeys.removed)) {
      if (typeof at === 'number' && at > 0) tombstones.devKeys[n] = Math.max(tombstones.devKeys[n] ?? 0, at)
    }
  }

  const rawMessages = readJson<unknown>(k(storageRegistry.messages.key))
  const legacyChat = readJson<unknown>(k(storageRegistry.legacyChat.key))
  const extractMessages = (v: unknown): Array<Record<string, unknown>> => {
    if (Array.isArray(v)) return v as Array<Record<string, unknown>>
    if (v && typeof v === 'object' && Array.isArray((v as { data?: unknown }).data)) {
      return (v as { data: Array<Record<string, unknown>> }).data
    }
    return []
  }
  const combinedMessages = [...extractMessages(legacyChat), ...extractMessages(rawMessages)]

  const doc: AccountMetadataDocument = {
    v: 1,
    identityKey: owner.identityKey.trim().toLowerCase(),
    chain: owner.chain,
    updatedAt: Date.now(),
    tombstones,
  }
  const set = <K extends keyof AccountMetadataDocument>(prop: K, val: AccountMetadataDocument[K]) => {
    if (val !== undefined) doc[prop] = val
  }

  set('devKeys', devKeys)
  set('privateNotes', readJson<SealedNotesSnapshot>(k(storageRegistry.privateNotes.key)))
  set('friends', readJson<Array<Record<string, unknown>>>(k(storageRegistry.friends.key)))
  set('blockedSenders', readJson<Array<{ identityKey: string; name: string; at: number }>>(k(storageRegistry.blockedSenders.key)))
  set('activity', readJson<Array<Record<string, unknown>>>(k(storageRegistry.activity.key)))
  set('activitySeen', readJson<unknown>(k(storageRegistry.activitySeen.key)))
  set('connectedApps', readJson<Array<Record<string, unknown>>>(k(storageRegistry.connectedApps.key)))
  set('legacyAllowedOrigins', readJson<string[]>(k(storageRegistry.legacyAllowedOrigins.key)))
  set('autoPay', readJson<Record<string, Record<string, unknown>>>(k(storageRegistry.autoPay.key)))
  set('autoPayReservations', readJson<Array<{ id: string; origin: string; sats: number; at: number; txid?: string }>>(k(storageRegistry.autoPayReservations.key)))
  set('spendingAuthorization', readJson<Record<string, { amountSats: number; description: string; grantedAt: number }>>(k(storageRegistry.spendingAuthorization.key)))
  set('publicIdentities', readJson<Record<string, unknown>>(k(storageRegistry.publicIdentities.key)))
  set('claimedHandle', readJson<Record<string, unknown> | null>(k(storageRegistry.claimedHandle.key)))
  set('handlePurchases', readJson<Array<Record<string, unknown>>>(k(storageRegistry.handlePurchases.key)))
  if (combinedMessages.length > 0 || rawMessages !== undefined || legacyChat !== undefined) {
    doc.messages = mergeMessagesLists(combinedMessages, undefined, tombstones.messages)
  }
  set('callHistory', readJson<Array<Record<string, unknown>>>(k(storageRegistry.callHistory.key)))
  set('bsvReceiveAddresses', readJson<BsvReceiveAddressSnapshot>(bsvReceiveKey(owner)))
  const rawImportedSources = readJson<unknown>(k(storageRegistry.importedSources.key))
  if (Array.isArray(rawImportedSources)) {
    set('importedSources', rawImportedSources as Array<Record<string, unknown>>)
  } else if (rawImportedSources && typeof rawImportedSources === 'object') {
    const obj = rawImportedSources as Partial<SealedImportedSourcesSnapshot>
    if (
      (obj.v === 2 && Array.isArray((obj as { sources?: unknown }).sources)) ||
      (obj.v === 1 && typeof (obj as { iv?: unknown }).iv === 'string' && typeof (obj as { ct?: unknown }).ct === 'string')
    ) {
      set('sealedImportedSources', rawImportedSources as SealedImportedSourcesSnapshot)
    }
  }
  set('importCheckpoint', readImportCheckpoint(owner))
  set('migrationTxids', readJson<string[]>(k(storageRegistry.migrationTxids.key)))
  set('listingAuthorizations', readJson<Array<Record<string, unknown>>>(k(storageRegistry.listingAuthorizations.key)))
  set('marketPending', readJson<Array<Record<string, unknown>>>(k(storageRegistry.marketPending.key)))
  set('marketResponses', readJson<Array<Record<string, unknown>>>(k(storageRegistry.marketResponses.key)))
  set('swaps', readJson<unknown>(k(storageRegistry.swaps.key)))
  set('swapSettle', readJson<unknown>(k(storageRegistry.swapSettle.key)))
  set('arcUsdWrap', readJson<unknown>(k(storageRegistry.arcUsdWrap.key)))
  set('walletConfig', readJson<Record<string, unknown> | null>(k(storageRegistry.walletConfig.key)))
  return doc
}

/**
 * Merge an incoming `AccountMetadataDocument` into local durable storage for `owner`.
 * Fails closed if the document targets a different identityKey or chain.
 */
export function importAccountMetadata(
  owner: BoundAccountKeyScope,
  incoming: AccountMetadataDocument,
): { merged: AccountMetadataDocument; changed: boolean } {
  const expectedIk = owner.identityKey.trim().toLowerCase()
  if (!incoming || incoming.v !== 1) throw new Error('Account metadata document version unsupported')
  if (incoming.identityKey?.trim().toLowerCase() !== expectedIk) {
    throw new Error('Account metadata belongs to another identity')
  }
  if (incoming.chain !== owner.chain) {
    throw new Error('Account metadata belongs to another chain')
  }
  const local = exportAccountMetadata(owner)
  const beforeRoot = accountMetadataRoot(local)
  const merged = mergeAccountMetadataDocuments(local, incoming)
  const afterRoot = accountMetadataRoot(merged)
  if (beforeRoot === afterRoot) return { merged, changed: false }

  const k = (base: string) => accountLocalKeyFor(base, owner)
  writeAccountTombstones(owner, merged.tombstones)
  if (merged.devKeys !== undefined) durableSetItem(k(storageRegistry.devKeys.key), JSON.stringify(merged.devKeys))
  if (merged.privateNotes !== undefined) durableSetItem(k(storageRegistry.privateNotes.key), JSON.stringify(merged.privateNotes))
  if (merged.friends !== undefined) durableSetItem(k(storageRegistry.friends.key), JSON.stringify(merged.friends))
  if (merged.blockedSenders !== undefined) durableSetItem(k(storageRegistry.blockedSenders.key), JSON.stringify(merged.blockedSenders))
  if (merged.activity !== undefined) durableSetItem(k(storageRegistry.activity.key), JSON.stringify(merged.activity))
  if (merged.activitySeen !== undefined) durableSetItem(k(storageRegistry.activitySeen.key), JSON.stringify(merged.activitySeen))
  if (merged.connectedApps !== undefined) durableSetItem(k(storageRegistry.connectedApps.key), JSON.stringify(merged.connectedApps))
  if (merged.legacyAllowedOrigins !== undefined) durableSetItem(k(storageRegistry.legacyAllowedOrigins.key), JSON.stringify(merged.legacyAllowedOrigins))
  if (merged.autoPay !== undefined) durableSetItem(k(storageRegistry.autoPay.key), JSON.stringify(merged.autoPay))
  if (merged.autoPayReservations !== undefined) durableSetItem(k(storageRegistry.autoPayReservations.key), JSON.stringify(merged.autoPayReservations))
  if (merged.spendingAuthorization !== undefined) durableSetItem(k(storageRegistry.spendingAuthorization.key), JSON.stringify(merged.spendingAuthorization))
  if (merged.publicIdentities !== undefined) durableSetItem(k(storageRegistry.publicIdentities.key), JSON.stringify(merged.publicIdentities))
  if (merged.claimedHandle !== undefined) {
    durableSetItem(k(storageRegistry.claimedHandle.key), merged.claimedHandle === null ? '' : JSON.stringify(merged.claimedHandle))
  }
  if (merged.handlePurchases !== undefined) durableSetItem(k(storageRegistry.handlePurchases.key), JSON.stringify(merged.handlePurchases))
  if (merged.messages !== undefined) {
    durableSetItem(
      k(storageRegistry.messages.key),
      JSON.stringify({ v: storageRegistry.messages.version, data: merged.messages }),
    )
  }
  if (merged.callHistory !== undefined) durableSetItem(k(storageRegistry.callHistory.key), JSON.stringify(merged.callHistory))
  if (merged.bsvReceiveAddresses !== undefined) {
    durableSetItem(bsvReceiveKey(owner), JSON.stringify(merged.bsvReceiveAddresses))
  }
  if (merged.sealedImportedSources !== undefined) {
    durableSetItem(k(storageRegistry.importedSources.key), JSON.stringify(merged.sealedImportedSources))
  } else if (merged.importedSources !== undefined) {
    durableSetItem(k(storageRegistry.importedSources.key), JSON.stringify(merged.importedSources))
  }
  if (merged.importCheckpoint !== undefined) writeImportCheckpoint(owner, merged.importCheckpoint)
  if (merged.migrationTxids !== undefined) durableSetItem(k(storageRegistry.migrationTxids.key), JSON.stringify(merged.migrationTxids))
  if (merged.listingAuthorizations !== undefined) durableSetItem(k(storageRegistry.listingAuthorizations.key), JSON.stringify(merged.listingAuthorizations))
  if (merged.marketPending !== undefined) durableSetItem(k(storageRegistry.marketPending.key), JSON.stringify(merged.marketPending))
  if (merged.marketResponses !== undefined) durableSetItem(k(storageRegistry.marketResponses.key), JSON.stringify(merged.marketResponses))
  if (merged.swaps !== undefined) durableSetItem(k(storageRegistry.swaps.key), JSON.stringify(merged.swaps))
  if (merged.swapSettle !== undefined) durableSetItem(k(storageRegistry.swapSettle.key), JSON.stringify(merged.swapSettle))
  if (merged.arcUsdWrap !== undefined) durableSetItem(k(storageRegistry.arcUsdWrap.key), JSON.stringify(merged.arcUsdWrap))
  if (merged.walletConfig !== undefined) {
    durableSetItem(k(storageRegistry.walletConfig.key), merged.walletConfig === null ? '' : JSON.stringify(merged.walletConfig))
  }
  for (const listener of importListeners) {
    try { listener(owner, merged) } catch { /* listener errors never abort import */ }
  }
  return { merged, changed: true }
}

// ── AES-256-GCM sealing (HKDF-SHA256, wire-compatible with Rust) ────────────

function bufferOf(bytes: Uint8Array): ArrayBuffer {
  return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer
}

async function deriveSealKey(rootKeyHex: string, identityKey: string): Promise<CryptoKey> {
  const raw = Uint8Array.from(PrivateKey.fromHex(rootKeyHex.trim()).toArray('be', 32))
  const base = await crypto.subtle.importKey('raw', bufferOf(raw), 'HKDF', false, ['deriveKey'])
  return crypto.subtle.deriveKey(
    {
      name: 'HKDF',
      hash: 'SHA-256',
      salt: bufferOf(utf8.encode(identityKey.trim().toLowerCase())),
      info: bufferOf(utf8.encode(ACCOUNT_META_HKDF_INFO)),
    },
    base,
    { name: 'AES-GCM', length: 256 },
    false,
    ['encrypt', 'decrypt'],
  )
}

export async function sealAccountMetadata(
  rootKeyHex: string,
  doc: AccountMetadataDocument,
): Promise<SealedAccountMetadata> {
  const ik = doc.identityKey.trim().toLowerCase()
  const root = accountMetadataRoot(doc)
  const iv = crypto.getRandomValues(new Uint8Array(12))
  const plain = utf8.encode(JSON.stringify(doc))
  const ciphertext = await crypto.subtle.encrypt(
    { name: 'AES-GCM', iv: bufferOf(iv) },
    await deriveSealKey(rootKeyHex, ik),
    bufferOf(plain),
  )
  return {
    v: 1,
    identityKey: ik,
    root,
    iv: bytesToBase64(iv),
    ciphertext: bytesToBase64(new Uint8Array(ciphertext)),
  }
}

export async function openAccountMetadata(
  rootKeyHex: string,
  identityKey: string,
  sealed: unknown,
): Promise<AccountMetadataDocument> {
  const s = sealed as Partial<SealedAccountMetadata> | null
  const ik = identityKey.trim().toLowerCase()
  if (!s || s.v !== 1 || typeof s.iv !== 'string' || typeof s.ciphertext !== 'string') {
    throw new Error('account metadata envelope is malformed')
  }
  if (s.identityKey?.trim().toLowerCase() !== ik) {
    throw new Error('account metadata belongs to another identity')
  }
  const plain = await crypto.subtle.decrypt(
    { name: 'AES-GCM', iv: bufferOf(base64ToBytes(s.iv)) },
    await deriveSealKey(rootKeyHex, ik),
    bufferOf(base64ToBytes(s.ciphertext)),
  )
  const doc = JSON.parse(utf8Dec.decode(plain)) as AccountMetadataDocument
  if (!doc || doc.v !== 1 || doc.identityKey?.trim().toLowerCase() !== ik) {
    throw new Error('account metadata payload invalid')
  }
  doc.tombstones = normalizeTombstones(doc.tombstones)
  return doc
}

// ── Cloud CAS sync (`/v1/wallets/<identityKey>/account-meta.json`) ──────────

const inFlight = new Map<string, Promise<AccountMetaSyncResult>>()
const lastRemote = new Map<string, { etag: string | null; root: string | null }>()
let syncTimer: ReturnType<typeof setTimeout> | null = null
let pendingReason = 'mutation'

export function accountMetadataObjectUrl(identityKey: string, baseUrl?: string | null): string | null {
  const raw = baseUrl !== undefined && baseUrl !== null
    ? baseUrl
    : resolveHandCashHistoryBackupUrl(PUBLIC_BRC_CLOUD_ORIGIN)
  const base = raw.trim().replace(/[/]+$/, '')
  if (!base) return null
  return `${base}/v1/wallets/${encodeURIComponent(identityKey.trim().toLowerCase())}/${ACCOUNT_META_OBJECT}`
}

export async function syncAccountMetadataFor(
  account: { rootKeyHex: string; owner: BoundAccountKeyScope },
  reason: string,
  opts: { baseUrl?: string | null } = {},
): Promise<AccountMetaSyncResult> {
  if (isNetworkDisabled()) return { kind: 'off' }
  const url = accountMetadataObjectUrl(account.owner.identityKey, opts.baseUrl)
  if (!url) return { kind: 'off' }
  const existing = inFlight.get(url)
  if (existing) return existing
  const run = runSync(account.rootKeyHex, account.owner, url, reason).finally(() => inFlight.delete(url))
  inFlight.set(url, run)
  return run
}

export async function syncAccountMetadata(
  active: ActiveWallet,
  reason: string,
  opts: { baseUrl?: string | null } = {},
): Promise<AccountMetaSyncResult> {
  const owner = pinAccountKeyScope(active)
  if (!owner) return { kind: 'off' }
  return syncAccountMetadataFor({ rootKeyHex: active.rootKeyHex, owner }, reason, opts)
}

async function runSync(
  rootKeyHex: string,
  owner: BoundAccountKeyScope,
  url: string,
  reason: string,
): Promise<AccountMetaSyncResult> {
  let pulled = false
  let pushed = false
  try {
    let remote = reason === 'mutation' ? lastRemote.get(url) : undefined
    for (let attempt = 0; ; attempt += 1) {
      if (!remote) {
        const got = await signedIdentityFetch(rootKeyHex, 'history', url, {
          method: 'GET',
          headers: { Accept: 'application/json' },
        })
        if (got.status === 404) {
          remote = { etag: null, root: null }
        } else if (got.status === 405 || got.status === 501) {
          return { kind: 'unsupported', reason: `GET ${got.status}` }
        } else if (!got.ok) {
          throw new Error(`pull ${got.status}`)
        } else {
          const etag = ifMatchEtag(got.headers.get('ETag'))
          const sealed = (await got.json().catch(() => null)) as SealedAccountMetadata | null
          const remoteRoot = typeof sealed?.root === 'string' ? sealed.root : null
          const localDoc = exportAccountMetadata(owner)
          if (remoteRoot && remoteRoot === accountMetadataRoot(localDoc)) {
            remote = { etag, root: remoteRoot }
          } else {
            const opened = await openAccountMetadata(rootKeyHex, owner.identityKey, sealed)
            const res = importAccountMetadata(owner, opened)
            if (res.changed) pulled = true
            remote = { etag, root: remoteRoot }
          }
        }
        lastRemote.set(url, remote)
      }

      const localDoc = exportAccountMetadata(owner)
      const localRoot = accountMetadataRoot(localDoc)
      if (localRoot === remote.root) break

      const sealed = await sealAccountMetadata(rootKeyHex, localDoc)
      const put = await signedIdentityFetch(rootKeyHex, 'history', url, {
        method: 'PUT',
        headers: {
          'Content-Type': 'application/json',
          Accept: 'application/json',
          ...(remote.etag ? { 'If-Match': remote.etag } : {}),
        },
        body: JSON.stringify(sealed),
      })
      if (put.ok) {
        const reply = (await put.json().catch(() => ({}))) as { etag?: unknown }
        const etag = typeof reply.etag === 'string' ? reply.etag : ifMatchEtag(put.headers.get('ETag'))
        if (etag) lastRemote.set(url, { etag, root: localRoot })
        else lastRemote.delete(url)
        pushed = true
        break
      }
      if (put.status === 404 || put.status === 405 || put.status === 501) {
        lastRemote.delete(url)
        return { kind: 'unsupported', reason: `PUT ${put.status}` }
      }
      if ((put.status === 412 || put.status === 409) && attempt + 1 < CAS_ATTEMPTS) {
        lastRemote.delete(url)
        remote = undefined
        continue
      }
      lastRemote.delete(url)
      throw new Error(`push ${put.status}`)
    }
    const root = accountMetadataRoot(exportAccountMetadata(owner))
    return { kind: 'synced', pulled, pushed, root }
  } catch (err) {
    return { kind: 'failed', reason: errorText(err) }
  }
}

export function scheduleAccountMetadataSync(reason = 'mutation', delayMs = DEBOUNCE_MS): void {
  pendingReason = reason
  if (syncTimer) clearTimeout(syncTimer)
  syncTimer = setTimeout(() => {
    syncTimer = null
    const active = getWalletRuntime()?.instance
    if (!active) return
    void syncAccountMetadata(active, pendingReason).then((r) => {
      if (r.kind === 'failed') scheduleAccountMetadataSync('retry', RETRY_MS)
    })
  }, delayMs)
}

export function resetAccountMetadataSyncForTests(): void {
  if (syncTimer) clearTimeout(syncTimer)
  syncTimer = null
  inFlight.clear()
  lastRemote.clear()
}
