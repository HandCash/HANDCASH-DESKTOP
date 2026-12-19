import 'fake-indexeddb/auto'
import { PrivateKey } from '@bsv/sdk'
import { StorageIdb } from '@handcash/wallet-engine'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { storageRegistry } from '../storage/registry'
import {
  accountLocalKeyFor,
  bindAccountLocalKeyScope,
  resetAccountLocalKeyScopeForTests,
  type BoundAccountKeyScope,
} from './accountLocalKeys'
import { durableForgetCached, durableGetItem, durableSetItem } from './durableStorage'
import {
  accountMetadataObjectUrl,
  syncAccountMetadataFor,
  accountMetadataRoot,
  exportAccountMetadata,
  importAccountMetadata,
  mergeAccountMetadataDocuments,
  onAccountMetadataImported,
  openAccountMetadata,
  recordAccountTombstone,
  resetAccountMetadataSyncForTests,
  sealAccountMetadata,
  type AccountMetadataDocument,
} from './accountMetadata'
import {
  vaultMetadataObjectUrl,
  syncVaultMetadataFor,
  exportVaultMetadata,
  importVaultMetadata,
  mergeVaultMetadataDocuments,
  openVaultMetadata,
  recordVaultAcceptedCoinsUpdated,
  resetVaultMetadataSyncForTests,
  sealVaultMetadata,
  vaultMetadataRoot,
} from './vaultMetadata'
import { handOverAccounts, receiveHandovers, type HandoverIo, type HandoverPart } from './accountHandover'
import { createDirectHandover } from './directHandover'
import {
  applySignedServiceDirectory,
  resetServiceDirectoryCacheForTests,
  signServiceDirectory,
} from './serviceDirectory'
import { PUBLIC_BRC_CLOUD_ORIGIN } from './walletConfig'
import { UNKNOWN_ELSEWHERE } from './accountHolding'
import { identityKeyForAccount, rootKeyHexForAccount, type VaultAccountStore } from './vaultAccounts'
import { brc42VaultMaster, vaultIdentityKey } from './vaultMaster'

const ROOT_A = '11'.repeat(32)
const MASTER = brc42VaultMaster(ROOT_A)
const MASTER_IK = vaultIdentityKey(MASTER)
const ACC0_ROOT = rootKeyHexForAccount(MASTER, 0)
const ACC0_IK = identityKeyForAccount(MASTER, 0)
const ACC1_IK = identityKeyForAccount(MASTER, 1)

const OWNER: BoundAccountKeyScope = {
  identityKey: ACC0_IK,
  accountIndex: 0,
  chain: 'main',
}

const FRIEND_A_IK = PrivateKey.fromHex('22'.repeat(32)).toPublicKey().toString()
const FRIEND_B_IK = PrivateKey.fromHex('33'.repeat(32)).toPublicKey().toString()
const BLOCKED_IK = PrivateKey.fromHex('44'.repeat(32)).toPublicKey().toString()

const memStore = new Map<string, string>()
const fakeLocalStorage: Storage = {
  get length() { return memStore.size },
  clear() { memStore.clear() },
  getItem(k: string) { return memStore.get(k) ?? null },
  key(i: number) { return [...memStore.keys()][i] ?? null },
  removeItem(k: string) { memStore.delete(k) },
  setItem(k: string, v: string) { memStore.set(k, String(v)) },
}
Object.defineProperty(globalThis, 'localStorage', { value: fakeLocalStorage, configurable: true, writable: true })

function clearDeviceStorage(): void {
  memStore.clear()
  durableForgetCached()
  resetAccountLocalKeyScopeForTests()
  resetAccountMetadataSyncForTests()
  resetVaultMetadataSyncForTests()
}

describe('persistence funnel E2E (TS)', () => {
  beforeEach(() => {
    clearDeviceStorage()
    bindAccountLocalKeyScope(OWNER)
  })

  it('backs up and restores identical account-meta and vault-meta into an empty install', async () => {
    const k = (base: string) => accountLocalKeyFor(base, OWNER)

    // 1. Write rich data across devKeys, sealed notes, friends, blockedSenders, connectedApps, spendingAuth, receive counter, vault directory, gifted accounts, backup confirmations.
    durableSetItem(
      k(storageRegistry.devKeys.key),
      JSON.stringify({
        v: 3,
        next: 4,
        keys: [
          {
            n: 1,
            material: { kind: 'derived' },
            wallet: { storageUrl: 'https://storage.example', pendingFunds: [], pendingRecover: null },
            createdAt: 1000,
            certificate: { serialNumber: 'ser-1', certifier: ACC0_IK },
            revokedAt: null,
          },
          {
            n: 2,
            material: { kind: 'derived' },
            wallet: { storageUrl: 'https://storage.example', pendingFunds: [], pendingRecover: null },
            createdAt: 2000,
            certificate: { serialNumber: 'ser-2', certifier: ACC0_IK },
            revokedAt: 2500,
          },
        ],
        removed: { '3': 3000 },
      }),
    )
    recordAccountTombstone(OWNER, 'devKeys', '3', 3000)
    durableSetItem(
      k(storageRegistry.privateNotes.key),
      JSON.stringify({
        v: 1,
        notes: [{ id: 'a'.repeat(32), savedAt: 5000, sealed: 'c2VhbGVkLW5vdGU=' }],
      }),
    )
    recordAccountTombstone(OWNER, 'notes', 'b'.repeat(32), 4500)
    durableSetItem(
      k(storageRegistry.friends.key),
      JSON.stringify([
        { id: 'f1', label: '$alice', handle: '$alice', identityKey: FRIEND_A_IK, createdAt: 1200 },
      ]),
    )
    durableSetItem(
      k(storageRegistry.blockedSenders.key),
      JSON.stringify([{ identityKey: BLOCKED_IK, name: 'Spam', at: 1500 }]),
    )
    durableSetItem(
      k(storageRegistry.connectedApps.key),
      JSON.stringify([{ origin: 'app.example', connectedAt: 2000, allowBalanceRead: true }]),
    )
    durableSetItem(
      k(storageRegistry.spendingAuthorization.key),
      JSON.stringify({ 'app.example': { amountSats: 50_000, description: 'Game', grantedAt: 2000 } }),
    )
    durableSetItem(
      `${storageRegistry.bsvReceiveAddresses.key}:main:${ACC0_IK.toLowerCase()}`,
      JSON.stringify({ nextIndex: 7, issuedCount: 8 }),
    )

    // Vault-level state
    const vaultStore: VaultAccountStore = {
      version: 1,
      masterIdentityKey: MASTER_IK,
      activeIndex: 0,
      accounts: [
        { index: 0, name: 'Primary', nameUpdatedAt: 1000, identityKey: ACC0_IK, holding: { kind: 'here', seq: 1 } },
        { index: 1, name: 'Savings', nameUpdatedAt: 2000, identityKey: ACC1_IK, holding: { kind: 'here', seq: 1 } },
      ],
    }
    durableSetItem(`${storageRegistry.vaultAccountsPrefix.key}${MASTER_IK}`, JSON.stringify(vaultStore))
    durableSetItem(
      storageRegistry.accountSendGifted.key,
      JSON.stringify({ v: 1, byVault: { [MASTER_IK]: [ACC1_IK] } }),
    )
    durableSetItem(accountLocalKeyFor(storageRegistry.backupConfirmed.key, OWNER), '1')
    durableSetItem(accountLocalKeyFor(storageRegistry.historyBackupConfirmed.key, OWNER), '1')
    durableSetItem(accountLocalKeyFor(storageRegistry.backupFormatsSaved.key, OWNER), JSON.stringify(['phrase', 'file']))
    durableSetItem(storageRegistry.acceptedCoins.key, 'all')

    // 2. Export & seal both buckets (simulating cloud upload).
    const exportedAccount = exportAccountMetadata(OWNER)
    const sealedAccount = await sealAccountMetadata(ACC0_ROOT, exportedAccount)
    const exportedVault = exportVaultMetadata(MASTER_IK, 'main')
    const sealedVault = await sealVaultMetadata(ACC0_ROOT, exportedVault)

    // 3. Wipe into a completely empty install.
    clearDeviceStorage()
    bindAccountLocalKeyScope(OWNER)
    expect(durableGetItem(k(storageRegistry.devKeys.key))).toBeNull()

    // 4. Open sealed buckets and restore into the empty install (verify live import subscriber fires).
    let notified = 0
    const unsub = onAccountMetadataImported(() => { notified += 1 })
    try {
      const openedAccount = await openAccountMetadata(ACC0_ROOT, ACC0_IK, sealedAccount)
      const accResult = importAccountMetadata(OWNER, openedAccount)
      expect(accResult.changed).toBe(true)
      expect(notified).toBe(1)
    } finally {
      unsub()
    }

    const openedVault = await openVaultMetadata(ACC0_ROOT, MASTER_IK, sealedVault)
    const vaultResult = importVaultMetadata(MASTER_IK, 'main', openedVault)
    expect(vaultResult.changed).toBe(true)

    // 5. Verify identical re-exported content roots & holding safety on empty install.
    expect(accountMetadataRoot(exportAccountMetadata(OWNER))).toBe(accountMetadataRoot(exportedAccount))
    expect(vaultMetadataRoot(exportVaultMetadata(MASTER_IK, 'main'))).toBe(vaultMetadataRoot(exportedVault))

    // Newly discovered accounts from vault-meta must NEVER claim local holding 'here'.
    const restoredVaultStore = JSON.parse(
      durableGetItem(`${storageRegistry.vaultAccountsPrefix.key}${MASTER_IK}`)!,
    ) as VaultAccountStore
    expect(restoredVaultStore.accounts.map((a) => a.name)).toEqual(['Primary', 'Savings'])
    expect(restoredVaultStore.accounts[0]?.holding).toEqual(UNKNOWN_ELSEWHERE)
    expect(restoredVaultStore.accounts[1]?.holding).toEqual(UNKNOWN_ELSEWHERE)
  })

  it('merges two divergent devices deterministically (create-only counters, irreversible revocations, tombstones)', () => {
    const baseDoc = (partial: Partial<AccountMetadataDocument>): AccountMetadataDocument => ({
      v: 1,
      identityKey: ACC0_IK,
      chain: 'main',
      updatedAt: 1000,
      tombstones: {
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
      },
      ...partial,
    })

    const deviceA = baseDoc({
      updatedAt: 5000,
      devKeys: {
        v: 3,
        next: 4,
        keys: [
          { n: 1, material: { kind: 'derived' }, wallet: null, createdAt: 1000, certificate: { serialNumber: 's1' }, revokedAt: 4000 },
          { n: 2, material: { kind: 'derived' }, wallet: null, createdAt: 1100, certificate: { serialNumber: 's2' }, revokedAt: null },
          { n: 3, material: { kind: 'derived' }, wallet: null, createdAt: 2000, certificate: { serialNumber: 's3' }, revokedAt: null },
        ],
      },
      privateNotes: {
        v: 1,
        notes: [
          { id: '1'.repeat(32), savedAt: 3000, sealed: 'bm90ZS1hLW5ldw==' },
          { id: '2'.repeat(32), savedAt: 1500, sealed: 'ZGVsZXRlZC1vbi1i' },
        ],
      },
      friends: [
        { id: 'fa', label: '$alice', handle: '$alice', identityKey: FRIEND_A_IK, createdAt: 1000 },
      ],
      connectedApps: [
        { origin: 'revoked.app', connectedAt: 1000 },
        { origin: 'kept.app', connectedAt: 1000 },
      ],
      bsvReceiveAddresses: { nextIndex: 4, issuedCount: 5 },
      tombstones: {
        ...baseDoc({}).tombstones,
        connectedApps: { 'revoked.app': 3500 },
      },
    })

    const deviceB = baseDoc({
      updatedAt: 5100,
      devKeys: {
        v: 3,
        next: 5,
        keys: [
          // Stale active cert for key 1 — A's revocation must win.
          { n: 1, material: { kind: 'derived' }, wallet: null, createdAt: 1000, certificate: { serialNumber: 's1' }, revokedAt: null },
          // Key 2 removed on B — tombstone must prevent resurrection.
          { n: 4, material: { kind: 'derived' }, wallet: null, createdAt: 2500, certificate: { serialNumber: 's4' }, revokedAt: null },
        ],
        removed: { '2': 4200 },
      },
      privateNotes: {
        v: 1,
        notes: [{ id: '1'.repeat(32), savedAt: 2000, sealed: 'bm90ZS1hLW9sZA==' }],
      },
      friends: [
        // Attempt to repoint $alice to FRIEND_B_IK must be blocked by handle-pin safety when A is local.
        { id: 'fb', label: '$bob', handle: '$bob', identityKey: FRIEND_B_IK, createdAt: 1200 },
      ],
      connectedApps: [
        // Stale grant for revoked.app — A's revocation tombstone must keep it revoked.
        { origin: 'revoked.app', connectedAt: 1000 },
      ],
      bsvReceiveAddresses: { nextIndex: 9, issuedCount: 10 },
      tombstones: {
        ...baseDoc({}).tombstones,
        devKeys: { '2': 4200 },
        notes: { ['2'.repeat(32)]: 4100 },
      },
    })

    const mergedAB = mergeAccountMetadataDocuments(deviceA, deviceB)
    const mergedBA = mergeAccountMetadataDocuments(deviceB, deviceA)

    // Commutative & idempotent convergence.
    expect(accountMetadataRoot(mergedAB)).toBe(accountMetadataRoot(mergedBA))
    expect(accountMetadataRoot(mergeAccountMetadataDocuments(mergedAB, mergedAB))).toBe(accountMetadataRoot(mergedAB))

    // Create-only counters: next >= 5, receive addresses >= 9/10.
    expect(mergedAB.devKeys?.next).toBe(5)
    expect(mergedAB.bsvReceiveAddresses).toEqual({ nextIndex: 9, issuedCount: 10 })

    // Dev keys: key 1 stays revoked, key 2 stays tombstoned, keys 3 and 4 both survive.
    expect(mergedAB.devKeys?.keys.map((k) => k.n)).toEqual([1, 3, 4])
    expect(mergedAB.devKeys?.keys.find((k) => k.n === 1)?.revokedAt).toBe(4000)
    expect(mergedAB.tombstones.devKeys['2']).toBe(4200)

    // Settled pending funds/recovers tombstones prevent stale replicas resurrecting them.
    const txFund = 'aa'.repeat(32)
    const txRec = 'bb'.repeat(32)
    const stalePending = baseDoc({
      devKeys: {
        v: 3,
        next: 2,
        keys: [{
          n: 1,
          material: { kind: 'derived' },
          wallet: {
            storageUrl: 'https://storage.example',
            pendingFunds: [{ txid: txFund, outputIndex: 0, satoshis: 5000, derivationPrefix: 'p', derivationSuffix: 's' }],
            pendingRecover: { txid: txRec, atomicBeefB64: 'AQID', satoshis: 4000, derivationPrefix: 'p', derivationSuffix: 's' },
          },
          createdAt: 1000,
        }],
      },
    })
    const settledDoc = baseDoc({
      devKeys: {
        v: 3,
        next: 2,
        keys: [{
          n: 1,
          material: { kind: 'derived' },
          wallet: { storageUrl: 'https://storage.example', pendingFunds: [], pendingRecover: null },
          createdAt: 1000,
        }],
        settledFunds: { [`${txFund}:0`]: 5000 },
        settledRecovers: { [txRec]: 5100 },
      },
    })
    const settledMerged = mergeAccountMetadataDocuments(stalePending, settledDoc)
    expect(settledMerged.devKeys?.keys[0]?.wallet?.pendingFunds).toEqual([])
    expect(settledMerged.devKeys?.keys[0]?.wallet?.pendingRecover).toBeNull()
    expect(accountMetadataRoot(settledMerged)).toBe(accountMetadataRoot(mergeAccountMetadataDocuments(settledDoc, stalePending)))

    // Notes: note 1 keeps newer version from A, note 2 stays deleted by B's tombstone.
    expect(mergedAB.privateNotes?.notes.map((n) => n.id)).toEqual(['1'.repeat(32)])
    expect(mergedAB.privateNotes?.notes[0]?.sealed).toBe('bm90ZS1hLW5ldw==')

    // Revoked app stays disconnected; kept app remains.
    expect(mergedAB.connectedApps?.map((a) => a.origin)).toEqual(['kept.app'])

    // Vault-meta merge: gifted accounts are irreversible; backupConfirmed clears backupDeferred.
    const vaultA = {
      v: 1 as const,
      masterIdentityKey: MASTER_IK,
      updatedAt: 1000,
      tombstones: { v: 1 as const, addedDevices: {} },
      accounts: [{ index: 0, name: 'Main', nameUpdatedAt: 1000, identityKey: ACC0_IK }],
      giftedAccounts: [ACC1_IK],
      backupConfirmed: true,
      historyBackupConfirmed: false,
      backupDeferred: false,
      backupFormatsSaved: ['phrase'],
    }
    const vaultB = {
      v: 1 as const,
      masterIdentityKey: MASTER_IK,
      updatedAt: 1100,
      tombstones: { v: 1 as const, addedDevices: {} },
      accounts: [
        { index: 0, name: 'Vault Zero', nameUpdatedAt: 2000, identityKey: ACC0_IK },
        { index: 1, name: 'Wallet 1', nameUpdatedAt: 1500, identityKey: ACC1_IK },
      ],
      giftedAccounts: [],
      backupConfirmed: false,
      historyBackupConfirmed: true,
      backupDeferred: true,
      backupFormatsSaved: ['file'],
    }
    const vAB = mergeVaultMetadataDocuments(vaultA, vaultB)
    const vBA = mergeVaultMetadataDocuments(vaultB, vaultA)
    expect(vaultMetadataRoot(vAB)).toBe(vaultMetadataRoot(vBA))
    expect(vAB.giftedAccounts).toEqual([ACC1_IK])
    expect(vAB.backupConfirmed).toBe(true)
    expect(vAB.historyBackupConfirmed).toBe(true)
    expect(vAB.backupDeferred).toBe(false)
    expect(vAB.backupFormatsSaved).toEqual(['file', 'phrase'])
    expect(vAB.accounts.find((a) => a.index === 0)?.name).toBe('Vault Zero')
  })

  it('delivers account-meta across displaced-holder handover (box and direct vault link)', async () => {
    // Seed dev key + note on displaced Device A.
    const k = (base: string) => accountLocalKeyFor(base, OWNER)
    durableSetItem(
      k(storageRegistry.devKeys.key),
      JSON.stringify({
        v: 3,
        next: 2,
        keys: [{
          n: 1,
          material: { kind: 'derived' },
          wallet: { storageUrl: 'https://storage.example', pendingFunds: [], pendingRecover: null },
          createdAt: 1234,
          certificate: { serialNumber: 'handover-cert' },
          revokedAt: null,
        }],
      }),
    )
    const snapshotA = exportAccountMetadata(OWNER)

    const storage = new StorageIdb({
      chain: 'main',
      feeModel: { model: 'sat/kb', value: 1 },
      commissionSatoshis: 0,
    } as ConstructorParameters<typeof StorageIdb>[0])
    storage.dbName = `handover-e2e-${crypto.randomUUID()}`
    await storage.migrate(storage.dbName, PrivateKey.fromRandom().toPublicKey().toString())
    await storage.makeAvailable()
    await storage.findOrInsertUser(ACC0_IK)

    const boxed: string[] = []
    const io: HandoverIo = {
      deviceId: () => 'device-a',
      account: () => ({ chain: 'main', handle: 'alice' }),
      withStorage: async (_args, fn) => fn(storage),
      send: async (_root, body) => {
        boxed.push(body)
      },
      custody: () => [],
      metadata: (owner) => exportAccountMetadata(owner),
      dropMinerRetry: vi.fn(),
      stopMonitor: vi.fn(),
      settleVoidedNotices: async () => 0,
    }

    try {
      await handOverAccounts(MASTER, [0], io)
    } finally {
      await storage.destroy()
    }
    expect(boxed.length).toBeGreaterThanOrEqual(1)
    const parsedParts = boxed.map((b) => JSON.parse(b) as HandoverPart)
    expect(parsedParts.some((p) => p.kind === 'metadata')).toBe(true)

    // Switch to fresh Device B and receive the handover from the box.
    clearDeviceStorage()
    bindAccountLocalKeyScope(OWNER)

    const acked: string[] = []
    await receiveHandovers({
      identityKey: ACC0_IK,
      deviceId: 'device-b',
      messages: boxed.map((body, idx) => ({
        messageId: `m-${idx}`,
        sender: ACC0_IK,
        body,
        createdAt: Date.now(),
      })),
      inbox: {
        open: (b) => b,
        merge: async (json, kind) => {
          if (kind === 'metadata') {
            importAccountMetadata(OWNER, JSON.parse(json) as AccountMetadataDocument)
          }
        },
        acknowledge: async (ids) => {
          acked.push(...ids)
        },
      },
    })

    expect(acked.length).toBe(boxed.length)
    expect(accountMetadataRoot(exportAccountMetadata(OWNER))).toBe(accountMetadataRoot(snapshotA))

    // Also verify direct vault-link handover for kind='metadata'.
    clearDeviceStorage()
    bindAccountLocalKeyScope(OWNER)
    let receiverRef: ReturnType<typeof createDirectHandover> | null = null
    const sender = createDirectHandover({
      send: async (_dev, body) => {
        await receiverRef!.receive(body, 'device-a')
        return 'direct'
      },
      inbox: () => null,
    })
    receiverRef = createDirectHandover({
      send: async (_dev, body) => {
        await sender.receive(body, 'device-b')
        return 'direct'
      },
      inbox: () => ({
        open: (b) => b,
        merge: async (json, kind) => {
          expect(kind).toBe('metadata')
          importAccountMetadata(OWNER, JSON.parse(json) as AccountMetadataDocument)
        },
      }),
    })
    const metaPart = parsedParts.find((p) => p.kind === 'metadata')!
    const directOk = await sender.send('device-b', ACC0_IK, metaPart.handoverId, boxed)
    expect(directOk).toBe(true)
    expect(accountMetadataRoot(exportAccountMetadata(OWNER))).toBe(accountMetadataRoot(snapshotA))
  })

  it('converges two devices over cloud CAS (If-Match 412 retry) and degrades gracefully on 404 hosts', async () => {
    const objects = new Map<string, { body: string; etag: string }>()
    let seq = 0
    const origFetch = globalThis.fetch
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url
      const method = (init?.method ?? 'GET').toUpperCase()
      if (url.includes('legacy-host.test')) {
        return new Response(JSON.stringify({ error: 'not-found' }), { status: 404 })
      }
      if (method === 'GET') {
        const obj = objects.get(url)
        if (!obj) return new Response(JSON.stringify({ error: 'not-found' }), { status: 404 })
        return new Response(obj.body, { status: 200, headers: { ETag: obj.etag, 'Content-Type': 'application/json' } })
      }
      if (method === 'PUT') {
        const headers = new Headers(init?.headers)
        const ifMatch = headers.get('If-Match')
        const existing = objects.get(url)
        if (existing && ifMatch && ifMatch !== existing.etag) {
          return new Response(JSON.stringify({ error: 'precondition-failed' }), { status: 412 })
        }
        if (existing && !ifMatch) {
          return new Response(JSON.stringify({ error: 'precondition-failed' }), { status: 412 })
        }
        const nextEtag = `"v${++seq}"`
        const body = typeof init?.body === 'string' ? init.body : ''
        objects.set(url, { body, etag: nextEtag })
        return new Response(JSON.stringify({ ok: true, etag: nextEtag }), {
          status: 200,
          headers: { ETag: nextEtag, 'Content-Type': 'application/json' },
        })
      }
      return new Response(null, { status: 405 })
    }) as typeof fetch

    try {
      const baseUrl = 'https://backup.handcash.test'
      const k = (base: string) => accountLocalKeyFor(base, OWNER)

      // Device A writes dev key 1 and syncs up.
      durableSetItem(k(storageRegistry.devKeys.key), JSON.stringify({
        v: 3, next: 2, keys: [{ n: 1, material: { kind: 'derived' }, wallet: null, createdAt: 1000, certificate: { serialNumber: 'c1' }, revokedAt: null }],
      }))
      const r1 = await syncAccountMetadataFor({ rootKeyHex: ACC0_ROOT, owner: OWNER }, 'mutation', { baseUrl })
      expect(r1.kind).toBe('synced')
      if (r1.kind === 'synced') expect(r1.pushed).toBe(true)

      // Device B starts empty, writes dev key 2 (concurrent), syncs -> pulls key 1, merges, pushes both.
      clearDeviceStorage()
      bindAccountLocalKeyScope(OWNER)
      durableSetItem(k(storageRegistry.devKeys.key), JSON.stringify({
        v: 3, next: 3, keys: [{ n: 2, material: { kind: 'derived' }, wallet: null, createdAt: 1100, certificate: { serialNumber: 'c2' }, revokedAt: null }],
      }))
      const r2 = await syncAccountMetadataFor({ rootKeyHex: ACC0_ROOT, owner: OWNER }, 'recompose', { baseUrl })
      expect(r2.kind).toBe('synced')
      if (r2.kind === 'synced') {
        expect(r2.pulled).toBe(true)
        expect(r2.pushed).toBe(true)
      }
      const mergedOnB = exportAccountMetadata(OWNER)
      expect(mergedOnB.devKeys?.keys.map((x) => x.n)).toEqual([1, 2])
      expect(mergedOnB.devKeys?.next).toBe(3)

      // Vault-meta CAS round-trip.
      durableSetItem(storageRegistry.accountSendGifted.key, JSON.stringify({ v: 1, byVault: { [MASTER_IK]: [ACC1_IK] } }))
      const v1 = await syncVaultMetadataFor(MASTER, 'main', 'mutation', { baseUrl })
      expect(v1.kind).toBe('synced')

      // Legacy host returning 404 on PUT degrades cleanly to 'unsupported'.
      const legacy = await syncAccountMetadataFor({ rootKeyHex: ACC0_ROOT, owner: OWNER }, 'recompose', { baseUrl: 'https://legacy-host.test' })
      expect(legacy.kind).toBe('unsupported')
    } finally {
      globalThis.fetch = origFetch
    }
  })

  it('merges sealed imported sources (v2) across devices with deletion tombstones and handles legacy v1 without crashing', () => {
    const k = (base: string) => accountLocalKeyFor(base, OWNER)
    // Device A has source s1 and s2 (v2 per-source sealed)
    durableSetItem(
      k(storageRegistry.importedSources.key),
      JSON.stringify({
        v: 2,
        sources: [
          { id: 's1', updatedAt: 1000, iv: 'aXYx', ct: 'Y3Qx' },
          { id: 's2', updatedAt: 2000, iv: 'aXYy', ct: 'Y3Qy' },
        ],
      }),
    )
    const docA = exportAccountMetadata(OWNER)
    expect(docA.importedSources).toBeUndefined()
    expect(docA.sealedImportedSources).toEqual({
      v: 2,
      sources: [
        { id: 's1', updatedAt: 1000, iv: 'aXYx', ct: 'Y3Qx' },
        { id: 's2', updatedAt: 2000, iv: 'aXYy', ct: 'Y3Qy' },
      ],
    })

    // Device B has source s3 and deleted s1 at t=2500
    clearDeviceStorage()
    bindAccountLocalKeyScope(OWNER)
    durableSetItem(
      k(storageRegistry.importedSources.key),
      JSON.stringify({
        v: 2,
        sources: [{ id: 's3', updatedAt: 3000, iv: 'aXYz', ct: 'Y3Qz' }],
      }),
    )
    recordAccountTombstone(OWNER, 'importedSources', 's1', 2500)
    const res = importAccountMetadata(OWNER, docA)
    expect(res.changed).toBe(true)
    const merged = exportAccountMetadata(OWNER).sealedImportedSources
    expect(merged?.v).toBe(2)
    if (merged?.v === 2) {
      expect(merged.sources.map((s) => s.id)).toEqual(['s3', 's2'])
    }

    // Legacy v1 single-blob object must never throw in mergeAccountMetadataDocuments
    clearDeviceStorage()
    bindAccountLocalKeyScope(OWNER)
    durableSetItem(
      k(storageRegistry.importedSources.key),
      JSON.stringify({ v: 1, iv: 'bGVn', ct: 'YmxvYg==' }),
    )
    const docV1 = exportAccountMetadata(OWNER)
    expect(docV1.sealedImportedSources).toEqual({ v: 1, iv: 'bGVn', ct: 'YmxvYg==' })
    expect(() => mergeAccountMetadataDocuments(docV1, docV1)).not.toThrow()
  })

  it('transfers acceptedCoins changes across devices using acceptedCoinsUpdatedAt LWW', () => {
    // Device A starts on 'all' at t=1000
    durableSetItem(storageRegistry.acceptedCoins.key, 'all')
    recordVaultAcceptedCoinsUpdated(MASTER_IK, 'main', 1000)
    const docA = exportVaultMetadata(MASTER_IK, 'main')

    // Device B switches to 'bitcoin' at t=2000 -> must win over stale 'all'
    clearDeviceStorage()
    bindAccountLocalKeyScope(OWNER)
    durableSetItem(storageRegistry.acceptedCoins.key, 'bitcoin')
    recordVaultAcceptedCoinsUpdated(MASTER_IK, 'main', 2000)
    const docB = exportVaultMetadata(MASTER_IK, 'main')

    const merged = mergeVaultMetadataDocuments(docA, docB)
    expect(merged.acceptedCoins).toBe('bitcoin')
    expect(merged.tombstones.acceptedCoinsUpdatedAt).toBe(2000)
  })

  it('looks up and syncs Settings backups and imports by wallet identity with no saved backup URL', async () => {
    resetServiceDirectoryCacheForTests()
    // With zero HistoryBackupPrefs configured, object URLs still resolve by identity key.
    expect(accountMetadataObjectUrl(ACC0_IK)).toBe(
      `${PUBLIC_BRC_CLOUD_ORIGIN}/v1/wallets/${ACC0_IK}/account-meta.json`,
    )
    expect(vaultMetadataObjectUrl(MASTER_IK)).toBe(
      `${PUBLIC_BRC_CLOUD_ORIGIN}/v1/wallets/${MASTER_IK}/vault-meta.json`,
    )

    // Root-signed Service Directory update (e.g. cloud-storage.handcash.io) redirects identity lookups automatically.
    const root = PrivateKey.fromRandom()
    const rootKey = root.toPublicKey().toString().toLowerCase()
    const signedDir = signServiceDirectory(root.toHex(), {
      v: 1,
      seq: 1,
      updatedAt: '2026-12-19T00:00:00Z',
      expiresAt: '2027-12-19T00:00:00Z',
      services: {
        historyBackup: {
          serviceId: 'handcash-brc39-backup',
          identityKey: rootKey,
          baseUrl: 'https://cloud-storage.handcash.io',
        },
      },
    })
    const applied = applySignedServiceDirectory(signedDir, {
      now: Date.parse('2026-12-19T12:00:00Z'),
      trustedRootKeys: [rootKey],
    })
    expect(applied.kind).toBe('verified')
    expect(accountMetadataObjectUrl(ACC0_IK)).toBe(
      `https://cloud-storage.handcash.io/v1/wallets/${ACC0_IK}/account-meta.json`,
    )
    expect(vaultMetadataObjectUrl(MASTER_IK)).toBe(
      `https://cloud-storage.handcash.io/v1/wallets/${MASTER_IK}/vault-meta.json`,
    )

    // Full Device A -> Device B sync with NO baseUrl override and NO saved HistoryBackupPrefs.
    const objects = new Map<string, { body: string; etag: string }>()
    let seq = 0
    const origFetch = globalThis.fetch
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url
      const method = (init?.method ?? 'GET').toUpperCase()
      if (method === 'GET') {
        const obj = objects.get(url)
        if (!obj) return new Response(JSON.stringify({ error: 'not-found' }), { status: 404 })
        return new Response(obj.body, { status: 200, headers: { ETag: obj.etag, 'Content-Type': 'application/json' } })
      }
      if (method === 'PUT') {
        const nextEtag = `"v${++seq}"`
        objects.set(url, { body: typeof init?.body === 'string' ? init.body : '', etag: nextEtag })
        return new Response(JSON.stringify({ ok: true, etag: nextEtag }), {
          status: 200,
          headers: { ETag: nextEtag, 'Content-Type': 'application/json' },
        })
      }
      return new Response(null, { status: 405 })
    }) as typeof fetch

    try {
      const k = (base: string) => accountLocalKeyFor(base, OWNER)
      durableSetItem(
        k(storageRegistry.importedSources.key),
        JSON.stringify({ v: 2, sources: [{ id: 'imp-id-1', updatedAt: 4200, iv: 'aXYx', ct: 'Y3Qx' }] }),
      )
      durableSetItem(storageRegistry.acceptedCoins.key, 'bitcoin')
      recordVaultAcceptedCoinsUpdated(MASTER_IK, 'main', 4200)

      const pushedAcc = await syncAccountMetadataFor({ rootKeyHex: ACC0_ROOT, owner: OWNER }, 'mutation')
      const pushedVault = await syncVaultMetadataFor(MASTER, 'main', 'mutation')
      expect(pushedAcc.kind).toBe('synced')
      expect(pushedVault.kind).toBe('synced')

      // Brand-new Device B with zero local storage and NO saved backup URL.
      clearDeviceStorage()
      bindAccountLocalKeyScope(OWNER)
      applySignedServiceDirectory(signedDir, {
        now: Date.parse('2026-12-19T12:00:00Z'),
        trustedRootKeys: [rootKey],
      })
      resetAccountMetadataSyncForTests()
      resetVaultMetadataSyncForTests()

      const pulledAcc = await syncAccountMetadataFor({ rootKeyHex: ACC0_ROOT, owner: OWNER }, 'recompose')
      const pulledVault = await syncVaultMetadataFor(MASTER, 'main', 'recompose')
      expect(pulledAcc.kind).toBe('synced')
      expect(pulledVault.kind).toBe('synced')
      if (pulledAcc.kind === 'synced') expect(pulledAcc.pulled).toBe(true)
      if (pulledVault.kind === 'synced') expect(pulledVault.pulled).toBe(true)

      expect(exportAccountMetadata(OWNER).sealedImportedSources).toEqual({
        v: 2,
        sources: [{ id: 'imp-id-1', updatedAt: 4200, iv: 'aXYx', ct: 'Y3Qx' }],
      })
      expect(exportVaultMetadata(MASTER_IK, 'main').acceptedCoins).toBe('bitcoin')
    } finally {
      globalThis.fetch = origFetch
      resetServiceDirectoryCacheForTests()
    }
  })
})
