/**
 * Vault metadata replication bucket (`vault-meta.json`).
 *
 * Replicates every `vault-meta`-classified durable store in `storageRegistry`
 * under `/v1/wallets/<masterIdentityKey>/vault-meta.json`, AES-256-GCM sealed
 * under HKDF-SHA256(account-0 rootKey, salt = masterIdentityKey, info =
 * "handcash vault metadata v1").
 *
 * Critical holding boundary (`docs/specs/persistence-funnel.md`):
 * - `accounts` carries directory metadata ONLY (`index`, `name`,
 *   `nameUpdatedAt`, `identityKey`).
 * - It NEVER exports or overwrites local `holding`, `activeIndex`,
 *   `takeover`, or `discovered`. Newly learned indices initialize locally as
 *   `UNKNOWN_ELSEWHERE` so cooperative holding (`holder.json`) remains sole
 *   authority.
 * - `giftedAccounts` is an irreversible grow-only set: once a sub-account is
 *   gifted, no replica can ever un-gift it.
 */
import { PrivateKey } from '@bsv/sdk'
import { sha256 } from '@noble/hashes/sha2.js'
import { bytesToHex } from '@noble/hashes/utils.js'
import { storageRegistry, type StorageRegistryName } from '../storage/registry'
import { UNKNOWN_ELSEWHERE } from './accountHolding'
import { accountLocalKeyFor } from './accountLocalKeys'
import { canonicalJson } from './accountMetadata'
import { base64ToBytes, bytesToBase64 } from './base64Binary'
import { durableGetItem, durableRemoveItem, durableSetItem } from './durableStorage'
import { errorText } from './errorText'
import { ifMatchEtag } from './httpEtag'
import { signedIdentityFetch } from './identityRequestAuth'
import { isNetworkDisabled } from './networkPrefs'
import { resolveHandCashHistoryBackupUrl } from './serviceDirectory'
import type { ActiveWallet } from './session'
import type { VaultAccountStore } from './vaultAccounts'
import { rootKeyHexForAccount } from './vaultAccounts'
import { PUBLIC_BRC_CLOUD_ORIGIN } from './walletConfig'
import { vaultIdentityKey, type VaultMaster } from './vaultMaster'
import { getWalletRuntime } from './walletRuntime'

export const VAULT_META_OBJECT = 'vault-meta.json'
export const VAULT_META_HKDF_INFO = 'handcash vault metadata v1'

const CAS_ATTEMPTS = 3
const DEBOUNCE_MS = 2_500
const RETRY_MS = 60_000

/** Exact set of `storageRegistry` entries owned by the `vault-meta` bucket. */
export const VAULT_META_REPLICATED_KEYS: readonly StorageRegistryName[] = Object.freeze([
  'vaultAccountsPrefix',
  'accountSendGifted',
  'backupConfirmed',
  'historyBackupConfirmed',
  'backupFormatsSaved',
  'backupDeferred',
  'emailRecovery',
  'addedDevices',
  'acceptedCoins',
  'vaultMetaTombstones',
])

export type VaultAccountDirectoryEntry = {
  index: number
  name: string
  nameUpdatedAt?: number
  identityKey: string
}

export type VaultMetaTombstones = {
  v: 1
  addedDevices: Record<string, number>
  emailRecoveryRevokedAt?: number
  acceptedCoinsUpdatedAt?: number
}

export type VaultMetadataDocument = {
  v: 1
  masterIdentityKey: string
  updatedAt: number
  tombstones: VaultMetaTombstones
  accounts: VaultAccountDirectoryEntry[]
  /** Irreversible grow-only list of gifted sub-account identity keys (lowercase). */
  giftedAccounts: string[]
  backupConfirmed: boolean
  historyBackupConfirmed: boolean
  backupDeferred: boolean
  backupFormatsSaved: string[]
  emailRecovery?: Record<string, unknown> | null
  addedDevices?: Array<Record<string, unknown>>
  acceptedCoins?: 'bitcoin' | 'all'
}

export type SealedVaultMetadata = {
  v: 1
  identityKey: string
  root: string
  iv: string
  ciphertext: string
}

export type VaultMetaSyncResult =
  | { kind: 'synced'; pulled: boolean; pushed: boolean; root: string }
  | { kind: 'unsupported'; reason: string }
  | { kind: 'off' }
  | { kind: 'failed'; reason: string }

const utf8 = new TextEncoder()
const utf8Dec = new TextDecoder()

export function emptyVaultTombstones(): VaultMetaTombstones {
  return { v: 1, addedDevices: {} }
}

function normalizeTombstones(raw: unknown): VaultMetaTombstones {
  const out = emptyVaultTombstones()
  if (!raw || typeof raw !== 'object') return out
  const obj = raw as Record<string, unknown>
  if (obj.addedDevices && typeof obj.addedDevices === 'object' && !Array.isArray(obj.addedDevices)) {
    for (const [k, v] of Object.entries(obj.addedDevices as Record<string, unknown>)) {
      if (typeof v === 'number' && Number.isFinite(v) && v > 0) out.addedDevices[k] = Math.trunc(v)
    }
  }
  if (typeof obj.emailRecoveryRevokedAt === 'number' && obj.emailRecoveryRevokedAt > 0) {
    out.emailRecoveryRevokedAt = Math.trunc(obj.emailRecoveryRevokedAt)
  }
  if (typeof obj.acceptedCoinsUpdatedAt === 'number' && obj.acceptedCoinsUpdatedAt > 0) {
    out.acceptedCoinsUpdatedAt = Math.trunc(obj.acceptedCoinsUpdatedAt)
  }
  return out
}

function vaultOwner(masterIdentityKey: string, chain: 'main' | 'test') {
  return { accountIndex: 0, identityKey: masterIdentityKey.trim().toLowerCase(), chain }
}

function vKey(base: string, masterIdentityKey: string, chain: 'main' | 'test'): string {
  return accountLocalKeyFor(base, vaultOwner(masterIdentityKey, chain))
}

export function readVaultTombstones(masterIdentityKey: string, chain: 'main' | 'test'): VaultMetaTombstones {
  const raw = durableGetItem(vKey(storageRegistry.vaultMetaTombstones.key, masterIdentityKey, chain))
  if (!raw) return emptyVaultTombstones()
  try {
    return normalizeTombstones(JSON.parse(raw))
  } catch {
    return emptyVaultTombstones()
  }
}

export function writeVaultTombstones(
  masterIdentityKey: string,
  chain: 'main' | 'test',
  tombstones: VaultMetaTombstones,
): void {
  durableSetItem(vKey(storageRegistry.vaultMetaTombstones.key, masterIdentityKey, chain), JSON.stringify(tombstones))
}

export function recordVaultAcceptedCoinsUpdated(
  masterIdentityKey: string,
  chain: 'main' | 'test',
  at = Date.now(),
): void {
  const master = masterIdentityKey.trim().toLowerCase()
  if (!master) return
  const current = readVaultTombstones(master, chain)
  current.acceptedCoinsUpdatedAt = Math.max(current.acceptedCoinsUpdatedAt ?? 0, Math.trunc(at))
  writeVaultTombstones(master, chain, current)
  scheduleVaultMetadataSync('accepted-coins')
}

const vaultImportListeners = new Set<(masterIdentityKey: string, doc: VaultMetadataDocument) => void>()

/** Subscribe to live vault-meta imports so open views (e.g. acceptedCoins) refresh immediately. */
export function onVaultMetadataImported(
  listener: (masterIdentityKey: string, doc: VaultMetadataDocument) => void,
): () => void {
  vaultImportListeners.add(listener)
  return () => vaultImportListeners.delete(listener)
}

export function mergeVaultTombstones(a: VaultMetaTombstones, b: VaultMetaTombstones): VaultMetaTombstones {
  const out = emptyVaultTombstones()
  const ids = new Set([...Object.keys(a.addedDevices), ...Object.keys(b.addedDevices)])
  for (const id of [...ids].sort()) {
    const m = Math.max(a.addedDevices[id] ?? 0, b.addedDevices[id] ?? 0)
    if (m > 0) out.addedDevices[id] = m
  }
  const er = Math.max(a.emailRecoveryRevokedAt ?? 0, b.emailRecoveryRevokedAt ?? 0)
  if (er > 0) out.emailRecoveryRevokedAt = er
  const ac = Math.max(a.acceptedCoinsUpdatedAt ?? 0, b.acceptedCoinsUpdatedAt ?? 0)
  if (ac > 0) out.acceptedCoinsUpdatedAt = ac
  return out
}

/**
 * Deterministic CRDT merge of two `VaultMetadataDocument` snapshots.
 * Commutative, associative, idempotent.
 */
export function mergeVaultMetadataDocuments(
  local: VaultMetadataDocument,
  remote: VaultMetadataDocument,
): VaultMetadataDocument {
  const tombstones = mergeVaultTombstones(local.tombstones, remote.tombstones)

  // Accounts directory: create-only indices, LWW name by nameUpdatedAt.
  const byIndex = new Map<number, VaultAccountDirectoryEntry>()
  for (const acc of [...local.accounts, ...remote.accounts]) {
    if (!Number.isInteger(acc.index) || acc.index < 0 || !acc.identityKey) continue
    const ik = acc.identityKey.trim().toLowerCase()
    const prev = byIndex.get(acc.index)
    if (!prev) {
      byIndex.set(acc.index, {
        index: acc.index,
        name: acc.name,
        ...(acc.nameUpdatedAt ? { nameUpdatedAt: acc.nameUpdatedAt } : {}),
        identityKey: ik,
      })
      continue
    }
    const prevTs = prev.nameUpdatedAt ?? 0
    const nextTs = acc.nameUpdatedAt ?? 0
    const useNext = nextTs > prevTs || (nextTs === prevTs && acc.name.localeCompare(prev.name) > 0)
    byIndex.set(acc.index, {
      index: acc.index,
      name: useNext ? acc.name : prev.name,
      ...(Math.max(prevTs, nextTs) > 0 ? { nameUpdatedAt: Math.max(prevTs, nextTs) } : {}),
      identityKey: prev.identityKey || ik,
    })
  }

  // Gifted accounts: irreversible grow-only set.
  const giftedAccounts = [
    ...new Set([...local.giftedAccounts, ...remote.giftedAccounts].map((k) => k.trim().toLowerCase()).filter(Boolean)),
  ].sort()

  // Backup confirmations: monotonic true; deferred clears once confirmed.
  const backupConfirmed = local.backupConfirmed || remote.backupConfirmed
  const historyBackupConfirmed = local.historyBackupConfirmed || remote.historyBackupConfirmed
  const backupDeferred = !backupConfirmed && (local.backupDeferred || remote.backupDeferred)
  const backupFormatsSaved = [
    ...new Set([...local.backupFormatsSaved, ...remote.backupFormatsSaved].filter(Boolean)),
  ].sort()

  // Email recovery: LWW by enrolledAt, overridden by revocation tombstone.
  const emailCandidates = [local.emailRecovery, remote.emailRecovery]
    .filter((e): e is Record<string, unknown> => Boolean(e && typeof e === 'object'))
    .filter((e) => !(tombstones.emailRecoveryRevokedAt && tombstones.emailRecoveryRevokedAt >= (Number(e.enrolledAt) || 0)))
    .sort((a, b) => (Number(b.enrolledAt) || 0) - (Number(a.enrolledAt) || 0))
  const emailRecovery =
    local.emailRecovery === undefined && remote.emailRecovery === undefined
      ? undefined
      : (emailCandidates[0] ?? null)

  // Added devices: union by id/deviceId with removal tombstones.
  let addedDevices: Array<Record<string, unknown>> | undefined
  if (local.addedDevices !== undefined || remote.addedDevices !== undefined) {
    const byDev = new Map<string, Record<string, unknown>>()
    for (const d of [...(local.addedDevices ?? []), ...(remote.addedDevices ?? [])]) {
      const id = String(d.id ?? d.deviceId ?? d.identityKey ?? '').trim()
      if (!id) continue
      const addedAt = Number(d.addedAt ?? d.createdAt ?? d.at ?? 0) || 0
      const remAt = tombstones.addedDevices[id] ?? 0
      if (remAt > 0 && remAt >= addedAt) continue
      const prev = byDev.get(id)
      if (!prev || addedAt >= (Number(prev.addedAt ?? prev.createdAt ?? prev.at ?? 0) || 0)) {
        byDev.set(id, { ...d })
      }
    }
    addedDevices = [...byDev.values()].sort((a, b) =>
      String(a.id ?? a.deviceId ?? '').localeCompare(String(b.id ?? b.deviceId ?? '')),
    )
  }

  // Accepted coins: LWW by acceptedCoinsUpdatedAt; deterministic tie-break ('all' > 'bitcoin').
  const acA = local.tombstones.acceptedCoinsUpdatedAt ?? 0
  const acB = remote.tombstones.acceptedCoinsUpdatedAt ?? 0
  let acceptedCoins: 'bitcoin' | 'all' | undefined
  if (local.acceptedCoins !== undefined || remote.acceptedCoins !== undefined) {
    if (local.acceptedCoins === undefined) acceptedCoins = remote.acceptedCoins
    else if (remote.acceptedCoins === undefined) acceptedCoins = local.acceptedCoins
    else if (acB > acA) acceptedCoins = remote.acceptedCoins
    else if (acA > acB) acceptedCoins = local.acceptedCoins
    else acceptedCoins = local.acceptedCoins === 'all' || remote.acceptedCoins === 'all' ? 'all' : 'bitcoin'
  }

  return {
    v: 1,
    masterIdentityKey: local.masterIdentityKey.trim().toLowerCase(),
    updatedAt: Math.max(local.updatedAt, remote.updatedAt),
    tombstones,
    accounts: [...byIndex.values()].sort((a, b) => a.index - b.index),
    giftedAccounts,
    backupConfirmed,
    historyBackupConfirmed,
    backupDeferred,
    backupFormatsSaved,
    ...(emailRecovery !== undefined ? { emailRecovery } : {}),
    ...(addedDevices !== undefined ? { addedDevices } : {}),
    ...(acceptedCoins !== undefined ? { acceptedCoins } : {}),
  }
}

export function vaultMetadataRoot(doc: VaultMetadataDocument): string {
  const { updatedAt: _ignore, ...content } = doc
  return bytesToHex(sha256(utf8.encode(canonicalJson(content))))
}

// ── Export / Import against local durable storage ───────────────────────────

function vaultAccountsKey(masterIdentityKey: string): string {
  return `${storageRegistry.vaultAccountsPrefix.key}${masterIdentityKey.trim().toLowerCase()}`
}

function readJson<T>(key: string): T | undefined {
  const raw = durableGetItem(key)
  if (!raw) return undefined
  try {
    return JSON.parse(raw) as T
  } catch {
    return undefined
  }
}

export function exportVaultMetadata(
  masterIdentityKey: string,
  chain: 'main' | 'test' = 'main',
): VaultMetadataDocument {
  const master = masterIdentityKey.trim().toLowerCase()
  const tombstones = readVaultTombstones(master, chain)
  const store = readJson<VaultAccountStore>(vaultAccountsKey(master))
  const accounts: VaultAccountDirectoryEntry[] = (store?.accounts ?? [])
    .map((a) => ({
      index: a.index,
      name: a.name,
      ...(a.nameUpdatedAt ? { nameUpdatedAt: a.nameUpdatedAt } : {}),
      identityKey: a.identityKey.trim().toLowerCase(),
    }))
    .sort((a, b) => a.index - b.index)

  const giftedStore = readJson<{ v?: number; byVault?: Record<string, string[]> }>(storageRegistry.accountSendGifted.key)
  const giftedAccounts = [...new Set((giftedStore?.byVault?.[master] ?? []).map((k) => k.trim().toLowerCase()).filter(Boolean))].sort()

  const backupConfirmed = durableGetItem(vKey(storageRegistry.backupConfirmed.key, master, chain)) === '1'
  const historyBackupConfirmed = durableGetItem(vKey(storageRegistry.historyBackupConfirmed.key, master, chain)) === '1'
  const backupDeferred = !backupConfirmed && durableGetItem(vKey(storageRegistry.backupDeferred.key, master, chain)) === '1'
  const formatsRaw = readJson<unknown>(vKey(storageRegistry.backupFormatsSaved.key, master, chain))
  const backupFormatsSaved = Array.isArray(formatsRaw)
    ? [...new Set(formatsRaw.filter((f): f is string => typeof f === 'string' && f.trim().length > 0))].sort()
    : []

  const emailRaw = durableGetItem(vKey(storageRegistry.emailRecovery.key, master, chain))
  let emailRecovery: Record<string, unknown> | null | undefined
  if (emailRaw !== null) {
    if (emailRaw === '') emailRecovery = null
    else {
      try {
        emailRecovery = JSON.parse(emailRaw) as Record<string, unknown>
      } catch {
        emailRecovery = undefined
      }
    }
  }

  const addedDevices = readJson<Array<Record<string, unknown>>>(vKey(storageRegistry.addedDevices.key, master, chain))
  const rawCoins = durableGetItem(storageRegistry.acceptedCoins.key)
  const acceptedCoins = rawCoins === 'bitcoin' || rawCoins === 'all' ? rawCoins : undefined

  return {
    v: 1,
    masterIdentityKey: master,
    updatedAt: Date.now(),
    tombstones,
    accounts,
    giftedAccounts,
    backupConfirmed,
    historyBackupConfirmed,
    backupDeferred,
    backupFormatsSaved,
    ...(emailRecovery !== undefined ? { emailRecovery } : {}),
    ...(addedDevices !== undefined ? { addedDevices } : {}),
    ...(acceptedCoins !== undefined ? { acceptedCoins } : {}),
  }
}

export function importVaultMetadata(
  masterIdentityKey: string,
  chain: 'main' | 'test',
  incoming: VaultMetadataDocument,
): { merged: VaultMetadataDocument; changed: boolean } {
  const master = masterIdentityKey.trim().toLowerCase()
  if (!incoming || incoming.v !== 1) throw new Error('Vault metadata version unsupported')
  if (incoming.masterIdentityKey?.trim().toLowerCase() !== master) {
    throw new Error('Vault metadata belongs to another vault')
  }
  const local = exportVaultMetadata(master, chain)
  const beforeRoot = vaultMetadataRoot(local)
  const merged = mergeVaultMetadataDocuments(local, incoming)
  const afterRoot = vaultMetadataRoot(merged)
  if (beforeRoot === afterRoot) return { merged, changed: false }

  writeVaultTombstones(master, chain, merged.tombstones)

  // Merge directory metadata into vault-accounts WITHOUT overwriting local holding state.
  if (merged.accounts.length > 0) {
    const existingStore = readJson<VaultAccountStore>(vaultAccountsKey(master))
    const existingByIndex = new Map((existingStore?.accounts ?? []).map((a) => [a.index, a]))
    const nextAccounts = merged.accounts.map((dir) => {
      const prev = existingByIndex.get(dir.index)
      if (prev) {
        return {
          ...prev,
          name: dir.name,
          ...(dir.nameUpdatedAt ? { nameUpdatedAt: dir.nameUpdatedAt } : {}),
        }
      }
      // Newly learned account index: initialize holding as UNKNOWN_ELSEWHERE (never 'here').
      return {
        index: dir.index,
        name: dir.name,
        ...(dir.nameUpdatedAt ? { nameUpdatedAt: dir.nameUpdatedAt } : {}),
        identityKey: dir.identityKey,
        holding: UNKNOWN_ELSEWHERE,
      }
    })
    const nextStore: VaultAccountStore = {
      version: 1,
      masterIdentityKey: master,
      activeIndex: existingStore?.activeIndex ?? 0,
      accounts: nextAccounts,
      ...(existingStore?.discovered !== undefined ? { discovered: existingStore.discovered } : {}),
      ...(existingStore?.takeover !== undefined ? { takeover: existingStore.takeover } : {}),
    }
    durableSetItem(vaultAccountsKey(master), JSON.stringify(nextStore))
  }

  if (merged.giftedAccounts.length > 0) {
    const existingGifted = readJson<{ v: 1; byVault: Record<string, string[]> }>(storageRegistry.accountSendGifted.key) ?? {
      v: 1,
      byVault: {},
    }
    existingGifted.byVault[master] = merged.giftedAccounts
    durableSetItem(storageRegistry.accountSendGifted.key, JSON.stringify(existingGifted))
  }

  if (merged.backupConfirmed) {
    durableSetItem(vKey(storageRegistry.backupConfirmed.key, master, chain), '1')
    durableRemoveItem(vKey(storageRegistry.backupDeferred.key, master, chain))
  } else if (merged.backupDeferred) {
    durableSetItem(vKey(storageRegistry.backupDeferred.key, master, chain), '1')
  }
  if (merged.historyBackupConfirmed) {
    durableSetItem(vKey(storageRegistry.historyBackupConfirmed.key, master, chain), '1')
  }
  if (merged.backupFormatsSaved.length > 0) {
    durableSetItem(vKey(storageRegistry.backupFormatsSaved.key, master, chain), JSON.stringify(merged.backupFormatsSaved))
  }
  if (merged.emailRecovery !== undefined) {
    durableSetItem(
      vKey(storageRegistry.emailRecovery.key, master, chain),
      merged.emailRecovery === null ? '' : JSON.stringify(merged.emailRecovery),
    )
  }
  if (merged.addedDevices !== undefined) {
    durableSetItem(vKey(storageRegistry.addedDevices.key, master, chain), JSON.stringify(merged.addedDevices))
  }
  if (merged.acceptedCoins !== undefined) {
    durableSetItem(storageRegistry.acceptedCoins.key, merged.acceptedCoins)
  }
  for (const listener of vaultImportListeners) {
    try {
      listener(master, merged)
    } catch {
      // Never let a UI subscriber abort metadata persistence.
    }
  }
  return { merged, changed: true }
}

// ── AES-256-GCM sealing (HKDF-SHA256, wire-compatible with Rust) ────────────

function bufferOf(bytes: Uint8Array): ArrayBuffer {
  return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer
}

async function deriveVaultSealKey(rootKeyHex: string, masterIdentityKey: string): Promise<CryptoKey> {
  const raw = Uint8Array.from(PrivateKey.fromHex(rootKeyHex.trim()).toArray('be', 32))
  const base = await crypto.subtle.importKey('raw', bufferOf(raw), 'HKDF', false, ['deriveKey'])
  return crypto.subtle.deriveKey(
    {
      name: 'HKDF',
      hash: 'SHA-256',
      salt: bufferOf(utf8.encode(masterIdentityKey.trim().toLowerCase())),
      info: bufferOf(utf8.encode(VAULT_META_HKDF_INFO)),
    },
    base,
    { name: 'AES-GCM', length: 256 },
    false,
    ['encrypt', 'decrypt'],
  )
}

export async function sealVaultMetadata(
  masterRootKeyHex: string,
  doc: VaultMetadataDocument,
): Promise<SealedVaultMetadata> {
  const ik = doc.masterIdentityKey.trim().toLowerCase()
  const root = vaultMetadataRoot(doc)
  const iv = crypto.getRandomValues(new Uint8Array(12))
  const plain = utf8.encode(JSON.stringify(doc))
  const ciphertext = await crypto.subtle.encrypt(
    { name: 'AES-GCM', iv: bufferOf(iv) },
    await deriveVaultSealKey(masterRootKeyHex, ik),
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

export async function openVaultMetadata(
  masterRootKeyHex: string,
  masterIdentityKey: string,
  sealed: unknown,
): Promise<VaultMetadataDocument> {
  const s = sealed as Partial<SealedVaultMetadata> | null
  const ik = masterIdentityKey.trim().toLowerCase()
  if (!s || s.v !== 1 || typeof s.iv !== 'string' || typeof s.ciphertext !== 'string') {
    throw new Error('vault metadata envelope is malformed')
  }
  if (s.identityKey?.trim().toLowerCase() !== ik) {
    throw new Error('vault metadata belongs to another vault')
  }
  const plain = await crypto.subtle.decrypt(
    { name: 'AES-GCM', iv: bufferOf(base64ToBytes(s.iv)) },
    await deriveVaultSealKey(masterRootKeyHex, ik),
    bufferOf(base64ToBytes(s.ciphertext)),
  )
  const doc = JSON.parse(utf8Dec.decode(plain)) as VaultMetadataDocument
  if (!doc || doc.v !== 1 || doc.masterIdentityKey?.trim().toLowerCase() !== ik) {
    throw new Error('vault metadata payload invalid')
  }
  doc.tombstones = normalizeTombstones(doc.tombstones)
  return doc
}

// ── Cloud CAS sync (`/v1/wallets/<masterIdentityKey>/vault-meta.json`) ──────

const inFlight = new Map<string, Promise<VaultMetaSyncResult>>()
const lastRemote = new Map<string, { etag: string | null; root: string | null }>()
let syncTimer: ReturnType<typeof setTimeout> | null = null
let pendingReason = 'mutation'

export function vaultMetadataObjectUrl(masterIdentityKey: string, baseUrl?: string | null): string | null {
  const raw = baseUrl !== undefined && baseUrl !== null
    ? baseUrl
    : resolveHandCashHistoryBackupUrl(PUBLIC_BRC_CLOUD_ORIGIN)
  const base = raw.trim().replace(/[/]+$/, '')
  if (!base) return null
  return `${base}/v1/wallets/${encodeURIComponent(masterIdentityKey.trim().toLowerCase())}/${VAULT_META_OBJECT}`
}

export async function syncVaultMetadataFor(
  master: VaultMaster,
  chain: 'main' | 'test',
  reason: string,
  opts: { baseUrl?: string | null } = {},
): Promise<VaultMetaSyncResult> {
  if (isNetworkDisabled()) return { kind: 'off' }
  const masterIk = vaultIdentityKey(master).trim().toLowerCase()
  const masterRootKeyHex = rootKeyHexForAccount(master, 0)
  const url = vaultMetadataObjectUrl(masterIk, opts.baseUrl)
  if (!url) return { kind: 'off' }
  const existing = inFlight.get(url)
  if (existing) return existing
  const run = runVaultSync(masterRootKeyHex, masterIk, chain, url, reason).finally(() => inFlight.delete(url))
  inFlight.set(url, run)
  return run
}

export async function syncVaultMetadata(
  active: ActiveWallet,
  reason: string,
  opts: { baseUrl?: string | null } = {},
): Promise<VaultMetaSyncResult> {
  if (!active.vaultMaster) return { kind: 'off' }
  return syncVaultMetadataFor(active.vaultMaster, active.chain, reason, opts)
}

async function runVaultSync(
  masterRootKeyHex: string,
  masterIk: string,
  chain: 'main' | 'test',
  url: string,
  reason: string,
): Promise<VaultMetaSyncResult> {
  let pulled = false
  let pushed = false
  try {
    let remote = reason === 'mutation' ? lastRemote.get(url) : undefined
    for (let attempt = 0; ; attempt += 1) {
      if (!remote) {
        const got = await signedIdentityFetch(masterRootKeyHex, 'history', url, {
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
          const sealed = (await got.json().catch(() => null)) as SealedVaultMetadata | null
          const remoteRoot = typeof sealed?.root === 'string' ? sealed.root : null
          const localDoc = exportVaultMetadata(masterIk, chain)
          if (remoteRoot && remoteRoot === vaultMetadataRoot(localDoc)) {
            remote = { etag, root: remoteRoot }
          } else {
            const opened = await openVaultMetadata(masterRootKeyHex, masterIk, sealed)
            const res = importVaultMetadata(masterIk, chain, opened)
            if (res.changed) pulled = true
            remote = { etag, root: remoteRoot }
          }
        }
        lastRemote.set(url, remote)
      }

      const localDoc = exportVaultMetadata(masterIk, chain)
      const localRoot = vaultMetadataRoot(localDoc)
      if (localRoot === remote.root) break

      const sealed = await sealVaultMetadata(masterRootKeyHex, localDoc)
      const put = await signedIdentityFetch(masterRootKeyHex, 'history', url, {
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
    const root = vaultMetadataRoot(exportVaultMetadata(masterIk, chain))
    return { kind: 'synced', pulled, pushed, root }
  } catch (err) {
    return { kind: 'failed', reason: errorText(err) }
  }
}

export function scheduleVaultMetadataSync(reason = 'mutation', delayMs = DEBOUNCE_MS): void {
  pendingReason = reason
  if (syncTimer) clearTimeout(syncTimer)
  syncTimer = setTimeout(() => {
    syncTimer = null
    const active = getWalletRuntime()?.instance
    if (!active) return
    void syncVaultMetadata(active, pendingReason).then((r) => {
      if (r.kind === 'failed') scheduleVaultMetadataSync('retry', RETRY_MS)
    })
  }, delayMs)
}

export function resetVaultMetadataSyncForTests(): void {
  if (syncTimer) clearTimeout(syncTimer)
  syncTimer = null
  inFlight.clear()
  lastRemote.clear()
}
