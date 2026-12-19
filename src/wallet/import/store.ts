import { Utils } from '@bsv/sdk'
import { storageRegistry } from '../../storage/registry'
import { accountLocalKeyFor } from '../accountLocalKeys'
import {
  onAccountMetadataImported,
  recordAccountTombstone,
  scheduleAccountMetadataSync,
} from '../accountMetadata'
import { base64ToBytes, bytesToBase64 } from '../base64Binary'
import { durableGetItem, durableRemoveItem, durableSetItem } from '../durableStorage'
import { getWalletRuntime } from '../walletRuntime'
import type { AddressHoldings, HeldTally } from './holdings'
import type { DiscoveredAddress } from './discovery'
import type { HandleProbe } from './handcashHandle'
import { forgetImportItemStore } from './itemStore'
import {
  sourceFingerprint,
  type ImportSecret,
  type ImportSourceKind,
} from './importSource'

/**
 * Saved Import section sources.
 *
 * Secrets never touch storage in the clear: the whole list is sealed with
 * AES-GCM under a key derived (HKDF-SHA256) from this account's root key, so
 * it opens only inside this unlocked wallet. Imported sources are not
 * accounts — they never enter the switcher or the BRC-100 identity.
 */

export type SourceScan = {
  at: number
  complete: boolean
  checked: number
  addresses: DiscoveredAddress[]
  holdings: AddressHoldings[]
  /**
   * How a HandCash export was read when not by the full walk: its UTXO set from
   * HandCash, checked on chain, or the history pass that covered the balance.
   */
  via?: 'handcash-utxo-set' | 'handcash-history'
}

export type SweepSummary = {
  at: number
  cashSats: number
  items: number
  held: HeldTally
  failed: number
  notes: string[]
  /** Absent on older receipts; distinguish a successful call from a completed migration. */
  status?: 'completed' | 'partial' | 'paused'
}

export type ImportedSource = {
  id: string
  kind: ImportSourceKind
  label: string
  createdAt: number
  updatedAt?: number
  /** First address of the key set — recognises a second save of one wallet. */
  fingerprint: string
  secret: ImportSecret
  handle: HandleProbe | null
  scan: SourceScan | null
  lastSweep: SweepSummary | null
}

export type SealedImportSourceEntry = { id: string; updatedAt: number; iv: string; ct: string }
export type SealedRecordV2 = { v: 2; sources: SealedImportSourceEntry[] }

const STORE = storageRegistry.importedSources
const HKDF_SALT = new TextEncoder().encode(STORE.key)
const UTF8 = new TextEncoder()
const UTF8_DEC = new TextDecoder()

function entryAad(id: string, updatedAt: number): Uint8Array<ArrayBuffer> {
  const bytes = UTF8.encode(`hc-import/2 ${id} ${updatedAt}`)
  return Uint8Array.from(bytes)
}

function sourceUpdatedAt(s: ImportedSource): number {
  return Math.trunc(
    s.updatedAt ?? s.lastSweep?.at ?? s.scan?.at ?? s.createdAt ?? 0,
  )
}

type Owner = { identityKey: string; accountIndex: number; chain: 'main' | 'test'; rootKeyHex: string }

function owner(): Owner {
  const active = getWalletRuntime()?.instance
  if (!active) throw new Error('Unlock this wallet first')
  return {
    identityKey: active.identityKey,
    accountIndex: active.accountIndex,
    chain: active.chain,
    rootKeyHex: active.rootKeyHex,
  }
}

function storageKey(o: Owner): string {
  return accountLocalKeyFor(STORE.key, o)
}

async function sealKey(o: Owner): Promise<CryptoKey> {
  const ikm = await crypto.subtle.importKey(
    'raw',
    Uint8Array.from(Utils.toArray(o.rootKeyHex, 'hex')),
    'HKDF',
    false,
    ['deriveKey'],
  )
  return crypto.subtle.deriveKey(
    {
      name: 'HKDF',
      hash: 'SHA-256',
      salt: HKDF_SALT,
      info: new TextEncoder().encode(`${o.chain}:${o.identityKey}`),
    },
    ikm,
    { name: 'AES-GCM', length: 256 },
    false,
    ['encrypt', 'decrypt'],
  )
}

async function readAll(o: Owner): Promise<ImportedSource[]> {
  const raw = durableGetItem(storageKey(o))
  if (!raw) return []
  const record = JSON.parse(raw) as { v?: unknown; iv?: unknown; ct?: unknown; sources?: unknown } | null
  if (record?.v === 1 && typeof record.iv === 'string' && typeof record.ct === 'string') {
    const plain = await crypto.subtle.decrypt(
      { name: 'AES-GCM', iv: Uint8Array.from(base64ToBytes(record.iv)) },
      await sealKey(o),
      Uint8Array.from(base64ToBytes(record.ct)),
    )
    const list = JSON.parse(UTF8_DEC.decode(plain)) as unknown
    return Array.isArray(list) ? (list as ImportedSource[]) : []
  }
  if (record?.v === 2 && Array.isArray(record.sources)) {
    const key = await sealKey(o)
    const out: ImportedSource[] = []
    for (const entry of record.sources) {
      if (!entry || typeof entry.id !== 'string' || typeof entry.iv !== 'string' || typeof entry.ct !== 'string') continue
      const updatedAt = typeof entry.updatedAt === 'number' && Number.isFinite(entry.updatedAt) ? Math.trunc(entry.updatedAt) : 0
      const plain = await crypto.subtle.decrypt(
        { name: 'AES-GCM', iv: Uint8Array.from(base64ToBytes(entry.iv)), additionalData: entryAad(entry.id, updatedAt) },
        key,
        Uint8Array.from(base64ToBytes(entry.ct)),
      )
      const item = JSON.parse(UTF8_DEC.decode(plain)) as ImportedSource
      if (item && typeof item.id === 'string') out.push(item)
    }
    return out
  }
  throw new Error('Saved imports were written by a newer version')
}

async function writeAll(o: Owner, sources: ImportedSource[], authorize?: () => void): Promise<void> {
  if (sources.length === 0) {
    const current = owner()
    if (current.identityKey !== o.identityKey || current.chain !== o.chain || current.accountIndex !== o.accountIndex) throw new Error('The receiving wallet changed.')
    authorize?.()
    durableRemoveItem(storageKey(o))
    scheduleAccountMetadataSync('importedSources')
    notify(sources)
    return
  }
  const key = await sealKey(o)
  const sealedEntries: SealedImportSourceEntry[] = []
  for (const src of sources) {
    const updatedAt = sourceUpdatedAt(src)
    const normalized: ImportedSource = { ...src, updatedAt }
    const iv = crypto.getRandomValues(new Uint8Array(12))
    const ct = await crypto.subtle.encrypt(
      { name: 'AES-GCM', iv, additionalData: entryAad(normalized.id, updatedAt) },
      key,
      UTF8.encode(JSON.stringify(normalized)),
    )
    sealedEntries.push({
      id: normalized.id,
      updatedAt,
      iv: bytesToBase64(iv),
      ct: bytesToBase64(new Uint8Array(ct)),
    })
  }
  const record: SealedRecordV2 = { v: 2, sources: sealedEntries }
  const current = owner()
  if (current.identityKey !== o.identityKey || current.chain !== o.chain || current.accountIndex !== o.accountIndex) throw new Error('The receiving wallet changed.')
  // Last synchronous check before the sealed write: no await separates it from storage.
  authorize?.()
  if (!durableSetItem(storageKey(o), JSON.stringify(record))) {
    throw new Error('Could not save this import on the device. Free some storage and try again.')
  }
  scheduleAccountMetadataSync('importedSources')
  notify(sources)
}

const listeners = new Set<(sources: ImportedSource[]) => void>()

function notify(sources: ImportedSource[]): void {
  for (const listener of listeners) listener(sources)
}

export function subscribeImportedSources(
  listener: (sources: ImportedSource[]) => void,
): () => void {
  listeners.add(listener)
  return () => listeners.delete(listener)
}

onAccountMetadataImported((importedOwner, doc) => {
  if (!doc.sealedImportedSources && !doc.importedSources) return
  if (listeners.size === 0) return
  const active = getWalletRuntime()?.instance
  if (!active) return
  if (
    active.identityKey.trim().toLowerCase() !== importedOwner.identityKey.trim().toLowerCase() ||
    active.chain !== importedOwner.chain ||
    active.accountIndex !== importedOwner.accountIndex
  ) {
    return
  }
  void loadImportedSources().then((sources) => notify(sources)).catch(() => undefined)
})

/** Serialise read-modify-write so a scan finishing mid-sweep cannot drop an update. */
let queue: Promise<unknown> = Promise.resolve()
function exclusive<T>(work: () => Promise<T>): Promise<T> {
  const run = queue.then(work, work)
  queue = run.catch(() => undefined)
  return run
}

export function loadImportedSources(): Promise<ImportedSource[]> {
  return exclusive(() => readAll(owner()))
}

export type AddSourceResult = { source: ImportedSource; existing: boolean }

/**
 * `authorize` throws to refuse. It runs synchronously right before storage is
 * touched (and before an existing match is reported), after every await.
 */
export function addImportedSource(secret: ImportSecret, label?: string, expectedIdentityKey?: string, expectedChain?: string, authorize?: () => void): Promise<AddSourceResult> {
  return exclusive(async () => {
    const o = owner()
    if (expectedIdentityKey && o.identityKey !== expectedIdentityKey) throw new Error('The receiving wallet changed.')
    if (expectedChain && o.chain !== expectedChain) throw new Error('The receiving wallet network changed.')
    const sources = await readAll(o)
    const fingerprint = sourceFingerprint(secret)
    const prior = sources.find((s) => s.fingerprint === fingerprint && s.kind === secret.kind)
    if (prior) {
      authorize?.()
      return { source: prior, existing: true }
    }
    const now = Date.now()
    const source: ImportedSource = {
      id: crypto.randomUUID(),
      kind: secret.kind,
      label: label?.trim() || defaultLabel(secret.kind, sources),
      createdAt: now,
      updatedAt: now,
      fingerprint,
      secret,
      handle: null,
      scan: null,
      lastSweep: null,
    }
    await writeAll(o, [...sources, source], authorize)
    return { source, existing: false }
  })
}

function defaultLabel(kind: ImportSourceKind, sources: ImportedSource[]): string {
  const base = {
    handcash: 'HandCash wallet',
    phrase: 'Phrase wallet',
    twetch: 'Twetch',
    yours: 'Yours wallet',
    wif: 'Private key',
  }[kind]
  const n = sources.filter((s) => s.kind === kind).length
  return n === 0 ? base : `${base} ${n + 1}`
}

export function updateImportedSource(
  id: string,
  patch: Partial<Pick<ImportedSource, 'label' | 'handle' | 'scan' | 'lastSweep'>>,
): Promise<ImportedSource | null> {
  return exclusive(async () => {
    const o = owner()
    const sources = await readAll(o)
    const index = sources.findIndex((s) => s.id === id)
    if (index < 0) return null
    const next = { ...sources[index]!, ...patch, updatedAt: Date.now() }
    sources[index] = next
    await writeAll(o, sources)
    return next
  })
}

export function removeImportedSource(id: string): Promise<void> {
  return exclusive(async () => {
    const o = owner()
    const sources = await readAll(o)
    await writeAll(
      o,
      sources.filter((s) => s.id !== id),
    )
    recordAccountTombstone(o, 'importedSources', id)
    await forgetImportItemStore(id).catch(() => undefined)
  })
}
