/**
 * BRC-255 chain facts on disk: transactions in Extended Format, the (txid,
 * asset) pairs this device validated, where each deploy is, and the burial
 * proofs this device checked for backed mints (forwarded to later receivers). A txid
 * commits to its bytes and validity is a function of those bytes, so every
 * entry holds for every account and never goes stale. The account-scoped
 * state (outbox, peer frontier, issued records) lives in `state.ts`.
 */
import { Transaction, Utils } from '@bsv/sdk'
import { storageRegistry } from '../../storage/registry'
import { readBackingProof, type BntBackingProof } from './backing'

export const BNT_CHAIN_DB = storageRegistry.bntChain.key
const DB_VERSION = 3
const TXS = 'txs'
const VALID = 'valid'
const DEPLOYS = 'deploys'
const BACKING = 'backing'
const DEPOSITS = 'deposits'

type TxRecord = { txid: string; ef: string }
type ValidRecord = { key: string }
type BackingRecord = { txid: string; proof: BntBackingProof }
type DepositRecord = { deposit: string; txid: string }
export type DeployRecord = { assetId: string; txid: string; vout: number }

const memoryTxs = new Map<string, Transaction>()
const memoryValid = new Set<string>()
const memoryDeploys = new Map<string, DeployRecord>()
const memoryBacking = new Map<string, BntBackingProof>()
const memoryDeposits = new Map<string, string>()
let opening: Promise<IDBDatabase> | null = null

function open(): Promise<IDBDatabase> {
  if (opening) return opening
  opening = new Promise<IDBDatabase>((resolve, reject) => {
    if (typeof indexedDB === 'undefined') {
      reject(new Error('This device has no IndexedDB'))
      return
    }
    const req = indexedDB.open(BNT_CHAIN_DB, DB_VERSION)
    req.onupgradeneeded = () => {
      const db = req.result
      if (!db.objectStoreNames.contains(TXS)) db.createObjectStore(TXS, { keyPath: 'txid' })
      if (!db.objectStoreNames.contains(VALID)) db.createObjectStore(VALID, { keyPath: 'key' })
      if (!db.objectStoreNames.contains(DEPLOYS)) db.createObjectStore(DEPLOYS, { keyPath: 'assetId' })
      if (!db.objectStoreNames.contains(BACKING)) db.createObjectStore(BACKING, { keyPath: 'txid' })
      if (!db.objectStoreNames.contains(DEPOSITS)) db.createObjectStore(DEPOSITS, { keyPath: 'deposit' })
    }
    req.onsuccess = () => {
      const db = req.result
      db.onversionchange = () => {
        db.close()
        opening = null
      }
      db.onclose = () => {
        opening = null
      }
      resolve(db)
    }
    req.onerror = () => reject(req.error ?? new Error('Could not open the BNT store'))
  })
  opening.catch(() => {
    opening = null
  })
  return opening
}

function request<T>(store: string, mode: IDBTransactionMode, run: (s: IDBObjectStore) => IDBRequest | void): Promise<T | undefined> {
  return open().then(
    (db) =>
      new Promise<T | undefined>((resolve, reject) => {
        const tx = db.transaction(store, mode)
        const req = run(tx.objectStore(store))
        let result: T | undefined
        if (req) req.onsuccess = () => (result = req.result as T)
        tx.oncomplete = () => resolve(result)
        tx.onerror = () => reject(tx.error ?? new Error(`BNT ${store} failed`))
        tx.onabort = () => reject(tx.error ?? new Error(`BNT ${store} aborted`))
      }),
  )
}

const validKey = (txid: string, assetId: string) => `${txid.toLowerCase()}:${assetId.toLowerCase()}`

/** Keep a transaction whose every source output is linked (Extended Format). */
export async function putBntTx(tx: Transaction): Promise<void> {
  const txid = String(tx.id('hex')).toLowerCase()
  let ef: string
  try {
    ef = Utils.toHex(tx.toEF())
  } catch {
    throw new Error(`Transaction ${txid} lacks a source output; only Extended Format is kept`)
  }
  memoryTxs.set(txid, tx)
  await request(TXS, 'readwrite', (s) => s.put({ txid, ef } satisfies TxRecord)).catch(() => {})
}

export async function getBntTx(txid: string): Promise<Transaction | null> {
  const key = txid.toLowerCase()
  const cached = memoryTxs.get(key)
  if (cached) return cached
  const record = await request<TxRecord>(TXS, 'readonly', (s) => s.get(key)).catch(() => undefined)
  if (!record?.ef) return null
  try {
    const tx = Transaction.fromHexEF(record.ef)
    if (String(tx.id('hex')).toLowerCase() !== key) return null
    memoryTxs.set(key, tx)
    return tx
  } catch {
    return null
  }
}

export function isBntValidatedSync(txid: string, assetId: string): boolean {
  return memoryValid.has(validKey(txid, assetId))
}

export async function isBntValidated(txid: string, assetId: string): Promise<boolean> {
  const key = validKey(txid, assetId)
  if (memoryValid.has(key)) return true
  const hit = await request<ValidRecord>(VALID, 'readonly', (s) => s.get(key)).catch(() => undefined)
  if (hit) memoryValid.add(key)
  return !!hit
}

/** Load the validated marks of these txids for one asset into memory, so a walk can stop on them. */
export async function primeBntValidated(txids: readonly string[], assetId: string): Promise<void> {
  await Promise.all(txids.map((txid) => isBntValidated(txid, assetId)))
}

export async function markBntValidated(txids: readonly string[], assetId: string): Promise<void> {
  if (txids.length === 0) return
  for (const txid of txids) memoryValid.add(validKey(txid, assetId))
  await request(VALID, 'readwrite', (s) => {
    for (const txid of txids) s.put({ key: validKey(txid, assetId) } satisfies ValidRecord)
  }).catch(() => {})
}

export async function putBntDeployRecord(record: DeployRecord): Promise<void> {
  const normalized: DeployRecord = {
    assetId: record.assetId.toLowerCase(),
    txid: record.txid.toLowerCase(),
    vout: record.vout,
  }
  memoryDeploys.set(normalized.assetId, normalized)
  await request(DEPLOYS, 'readwrite', (s) => s.put(normalized)).catch(() => {})
}

export async function getBntDeployRecord(assetId: string): Promise<DeployRecord | null> {
  const key = assetId.toLowerCase()
  const cached = memoryDeploys.get(key)
  if (cached) return cached
  const found = (await request<DeployRecord>(DEPLOYS, 'readonly', (s) => s.get(key)).catch(() => undefined)) ?? null
  if (found) memoryDeploys.set(key, found)
  return found
}

/** Keep a burial proof the caller has checked against the backed transaction `txid`, and the deposit (`backingDepositKey`) it backs. */
export async function putBntBacking(txid: string, proof: BntBackingProof, deposit: string): Promise<void> {
  const key = txid.toLowerCase()
  memoryBacking.set(key, proof)
  memoryDeposits.set(deposit, key)
  await request(BACKING, 'readwrite', (s) => s.put({ txid: key, proof } satisfies BackingRecord)).catch(() => {})
  await request(DEPOSITS, 'readwrite', (s) => s.put({ deposit, txid: key } satisfies DepositRecord)).catch(() => {})
}

/** The backed transaction a deposit (`backingDepositKey`) already backs on this device, if any. */
export async function getBntDepositIssuance(deposit: string): Promise<string | null> {
  const cached = memoryDeposits.get(deposit)
  if (cached) return cached
  const record = await request<DepositRecord>(DEPOSITS, 'readonly', (s) => s.get(deposit)).catch(() => undefined)
  if (record) memoryDeposits.set(deposit, record.txid)
  return record?.txid ?? null
}

export function hasBntBackingSync(txid: string): boolean {
  return memoryBacking.has(txid.toLowerCase())
}

export async function getBntBacking(txid: string): Promise<BntBackingProof | null> {
  const key = txid.toLowerCase()
  const cached = memoryBacking.get(key)
  if (cached) return cached
  const record = await request<BackingRecord>(BACKING, 'readonly', (s) => s.get(key)).catch(() => undefined)
  const proof = record ? readBackingProof(record.proof) : null
  if (proof) memoryBacking.set(key, proof)
  return proof
}

export type ReplicatedBntValidationSnapshot = {
  /** assetId -> validated txids on a sibling device of the same vault. */
  validated: Record<string, string[]>
  /** assetId -> deploy outpoint (`txid`, `vout`). */
  deploys: Record<string, { txid: string; vout: number }>
}

/**
 * Export compact validated `(assetId, txid)` token verdicts and deploy pointers
 * for same-vault cross-device replication (zero raw EF transaction blobs).
 */
export async function exportValidatedBntForSync(): Promise<ReplicatedBntValidationSnapshot> {
  const byAsset = new Map<string, Set<string>>()
  const addValid = (rawKey: string) => {
    const sep = rawKey.indexOf(':')
    if (sep <= 0) return
    const txid = rawKey.slice(0, sep).trim().toLowerCase()
    const assetId = rawKey.slice(sep + 1).trim().toLowerCase()
    if (!/^[0-9a-f]{64}$/.test(txid) || !assetId) return
    let set = byAsset.get(assetId)
    if (!set) {
      set = new Set()
      byAsset.set(assetId, set)
    }
    set.add(txid)
  }
  for (const k of memoryValid) addValid(k)
  const diskValid = await request<ValidRecord[]>(VALID, 'readonly', (s) => s.getAll()).catch(() => undefined)
  if (Array.isArray(diskValid)) {
    for (const rec of diskValid) if (typeof rec?.key === 'string') addValid(rec.key)
  }

  const deploys: Record<string, { txid: string; vout: number }> = {}
  for (const [assetId, rec] of memoryDeploys.entries()) {
    deploys[assetId] = { txid: rec.txid, vout: rec.vout }
  }
  const diskDeploys = await request<DeployRecord[]>(DEPLOYS, 'readonly', (s) => s.getAll()).catch(() => undefined)
  if (Array.isArray(diskDeploys)) {
    for (const rec of diskDeploys) {
      if (typeof rec?.assetId === 'string' && typeof rec?.txid === 'string' && Number.isInteger(rec?.vout)) {
        deploys[rec.assetId.toLowerCase()] = { txid: rec.txid.toLowerCase(), vout: rec.vout }
      }
    }
  }

  const validated: Record<string, string[]> = {}
  for (const [assetId, set] of byAsset.entries()) {
    validated[assetId] = [...set].sort()
  }
  return { validated, deploys }
}

/**
 * Merge validated BNT/IPT token verdicts from a sibling device of the same vault
 * so `isBntValidated` / `walkBnt` skips re-validating already-proven token history.
 */
export async function importValidatedBntFromSync(
  incoming: Partial<ReplicatedBntValidationSnapshot> | null | undefined,
): Promise<{ importedTxids: number; importedDeploys: number }> {
  if (!incoming || typeof incoming !== 'object') return { importedTxids: 0, importedDeploys: 0 }
  let importedTxids = 0
  let importedDeploys = 0
  if (incoming.validated && typeof incoming.validated === 'object') {
    for (const [rawAsset, txids] of Object.entries(incoming.validated)) {
      const assetId = rawAsset.trim().toLowerCase()
      if (!assetId || !Array.isArray(txids)) continue
      const fresh: string[] = []
      for (const rawTx of txids) {
        if (typeof rawTx !== 'string') continue
        const txid = rawTx.trim().toLowerCase()
        if (!/^[0-9a-f]{64}$/.test(txid)) continue
        if (!memoryValid.has(validKey(txid, assetId))) {
          fresh.push(txid)
        }
      }
      if (fresh.length > 0) {
        await markBntValidated(fresh, assetId)
        importedTxids += fresh.length
      }
    }
  }
  if (incoming.deploys && typeof incoming.deploys === 'object') {
    for (const [rawAsset, rec] of Object.entries(incoming.deploys)) {
      const assetId = rawAsset.trim().toLowerCase()
      if (!assetId || !rec || typeof rec !== 'object') continue
      const txid = typeof rec.txid === 'string' ? rec.txid.trim().toLowerCase() : ''
      const vout = Number(rec.vout)
      if (!/^[0-9a-f]{64}$/.test(txid) || !Number.isInteger(vout) || vout < 0) continue
      if (!memoryDeploys.has(assetId)) {
        await putBntDeployRecord({ assetId, txid, vout })
        importedDeploys += 1
      }
    }
  }
  return { importedTxids, importedDeploys }
}

export function resetBntStoreForTests(): void {
  opening = null
  memoryTxs.clear()
  memoryValid.clear()
  memoryDeploys.clear()
  memoryBacking.clear()
  memoryDeposits.clear()
}
