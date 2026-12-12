import { PrivateKey } from '@bsv/sdk'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

const store = new Map<string, string>()
vi.mock('./durableStorage', () => ({
  durableGetItem: (key: string) => store.get(key) ?? null,
  durableSetItem: (key: string, value: string) => {
    store.set(key, value)
    return true
  },
  durableRemoveItem: (key: string) => {
    store.delete(key)
  },
}))

const fetchMock = vi.fn<(...args: unknown[]) => Promise<Response>>()
vi.mock('./identityRequestAuth', async (importOriginal) => {
  const actual = await importOriginal<typeof import('./identityRequestAuth')>()
  return {
    ...actual,
    signedIdentityFetch: (...args: unknown[]) => fetchMock(...args),
  }
})

const mockActive = {
  rootKeyHex: '22'.repeat(32),
  identityKey: PrivateKey.fromHex('22'.repeat(32)).toPublicKey().toString(),
  chain: 'main' as const,
  wallet: {
    storage: {
      isActiveStorageProvider: () => true,
      runAsStorageProvider: async <T,>(fn: (sp: unknown) => Promise<T>) => fn({}),
    },
  },
}

const mockLocalState = {
  spendableSats: 50_000,
  defaultOutputCount: 2,
  actionCount: 5,
  looksEmpty: false,
}

const mockDecryptDoc = vi.fn()

vi.mock('./session', () => ({
  getActiveWallet: () => mockActive,
  bootWallet: vi.fn(),
}))
vi.mock('./layers', () => ({
  inspectLocalToolboxState: async () => mockLocalState,
}))
vi.mock('./vaultAccountHolding', () => ({
  activeAccountTakenElsewhere: () => false,
}))
vi.mock('./walletCoordinator', () => ({
  runHistoryReplica: <T,>(fn: () => Promise<T>) => fn(),
}))
vi.mock('./brc38StreamExport', () => ({
  exportBrc38JsonStreaming: async () => JSON.stringify({ tables: { outputs: [], transactions: [] } }),
}))
vi.mock('./brc39Encrypt', () => ({
  encryptBrc39Document: async () => new Uint8Array(128).fill(7),
  decryptBrc39Document: (...args: unknown[]) => mockDecryptDoc(...args),
}))
vi.mock('./brc39LocalArchive', () => ({
  archiveBrc39Locally: async () => {},
  listLocalBrc39Archive: async () => [],
  readLocalBrc39Archive: async () => null,
}))
vi.mock('./cloudBackupHealth', () => ({
  refreshCloudBackupHealth: async () => {},
}))
vi.mock('./appLog', () => ({
  appendAppLog: vi.fn(),
}))

import { richnessFromBrc38 } from './peerSnapshot'
import { signedIdentityHeaders } from './identityRequestAuth'
import { getHistoryBackupPrefs, setHistoryBackupPrefs } from './historyBackupPrefs'
import { resetHistoryRemoteProbeForTests } from './historyRemoteProbe'
import { HistoryThinOverwriteError, uploadBrc39Backup } from './historyBackup'

describe('history backup header privacy & ETag/encrypted thin-backup protection', () => {
  beforeEach(() => {
    store.clear()
    fetchMock.mockReset()
    mockDecryptDoc.mockReset()
    resetHistoryRemoteProbeForTests()
    setHistoryBackupPrefs({
      baseUrl: 'https://backup.example',
      lastSyncedEtag: null,
      remoteVerifiedSpendableSats: null,
      remoteVerifiedActionCount: null,
      highWaterSpendableSats: null,
      highWaterActionCount: null,
    })
    mockLocalState.spendableSats = 50_000
    mockLocalState.actionCount = 5
    mockLocalState.looksEmpty = false
  })

  afterEach(() => {
    vi.restoreAllMocks()
  })

  it('computes managed spendable sats and listed action count from decrypted BRC-38', () => {
    const doc = {
      tables: {
        outputBaskets: [
          { basketId: 1, name: 'default' },
          { basketId: 2, name: '1sat' },
          { basketId: 3, name: 'bntft' },
        ],
        outputs: [
          { spendable: true, change: true, basketId: 1, satoshis: 30_000 },
          { spendable: true, change: false, basketId: 1, satoshis: 20_000 },
          { spendable: false, change: true, basketId: 1, satoshis: 99_999 },
          { spendable: true, change: false, basketId: 2, satoshis: 1 },
          { spendable: true, change: false, basketId: 3, satoshis: 500 },
        ],
        transactions: [
          { status: 'completed' },
          { status: 'unproven' },
          { status: 'failed' },
          { status: 'sending' },
        ],
      },
    }
    expect(richnessFromBrc38(doc)).toEqual({ spendableSats: 50_000, actionCount: 3 })
  })

  it('omits plaintext X-HandCash-Spendable-Sats and X-HandCash-Action-Count headers on PUT and tracks ETag', async () => {
    // First upload: remote absent (404 HEAD), then PUT returns ETag "e1".
    fetchMock
      .mockResolvedValueOnce(new Response(null, { status: 404 }))
      .mockResolvedValueOnce(
        new Response(JSON.stringify({ ok: true, etag: '"e1"' }), {
          status: 200,
          headers: { ETag: '"e1"', 'Content-Type': 'application/json' },
        }),
      )

    await uploadBrc39Backup('unused', { passwordAlreadyVerified: true })

    const putInit = fetchMock.mock.calls[1]?.[3] as RequestInit
    const putHeaders = new Headers(putInit.headers)
    expect(putHeaders.get('X-HandCash-Spendable-Sats')).toBeNull()
    expect(putHeaders.get('X-HandCash-Action-Count')).toBeNull()
    expect(getHistoryBackupPrefs().lastSyncedEtag).toBe('"e1"')

    // Second upload: HEAD returns matching ETag with NO plaintext balance/action headers.
    // Should succeed with If-Match and ZERO extra GET downloads.
    mockLocalState.spendableSats = 40_000
    mockLocalState.actionCount = 6
    fetchMock
      .mockResolvedValueOnce(
        new Response(null, {
          status: 200,
          headers: { ETag: '"e1"', 'Content-Length': '5000' },
        }),
      )
      .mockResolvedValueOnce(
        new Response(JSON.stringify({ ok: true, etag: '"e2"' }), {
          status: 200,
          headers: { ETag: '"e2"', 'Content-Type': 'application/json' },
        }),
      )

    await uploadBrc39Backup('unused', { passwordAlreadyVerified: true })
    expect(fetchMock).toHaveBeenCalledTimes(4)
    const secondPut = fetchMock.mock.calls[3]?.[3] as RequestInit
    const secondHeaders = new Headers(secondPut.headers)
    expect(secondHeaders.get('If-Match')).toBe('"e1"')
    expect(secondHeaders.get('X-HandCash-Spendable-Sats')).toBeNull()
    expect(secondHeaders.get('X-HandCash-Action-Count')).toBeNull()
    expect(getHistoryBackupPrefs().lastSyncedEtag).toBe('"e2"')
  })

  it('decrypts an unseen remote BRC-39 blob to block thin overwrites without plaintext headers', async () => {
    // Remote has an unseen ETag "other-device" and NO plaintext balance/action headers.
    fetchMock
      .mockResolvedValueOnce(
        new Response(null, {
          status: 200,
          headers: { ETag: '"other-device"', 'Content-Length': '4096' },
        }),
      )
      .mockResolvedValueOnce(
        new Response(new Uint8Array(128).fill(9), {
          status: 200,
          headers: { ETag: '"other-device"', 'Content-Length': '128' },
        }),
      )

    mockDecryptDoc.mockResolvedValueOnce({
      tables: {
        outputBaskets: [{ basketId: 1, name: 'default' }],
        outputs: [{ spendable: true, change: true, basketId: 1, satoshis: 500_000 }],
        transactions: [{ status: 'completed' }, { status: 'completed' }, { status: 'completed' }, { status: 'completed' }, { status: 'completed' }],
      },
    })

    await expect(
      uploadBrc39Backup('unused', { passwordAlreadyVerified: true }),
    ).rejects.toBeInstanceOf(HistoryThinOverwriteError)
    // Only HEAD + GET ran; PUT was refused.
    expect(fetchMock).toHaveBeenCalledTimes(2)
    // Cached verified richness under the unseen ETag.
    expect(getHistoryBackupPrefs().lastSyncedEtag).toBe('"other-device"')
    expect(getHistoryBackupPrefs().remoteVerifiedSpendableSats).toBe(500_000)
  })

  it('signedIdentityHeaders signature is independent of removed spendable/action headers', async () => {
    const url = 'https://backup.example/v1/wallets/02aa/wallet.brc39'
    const ts = 1_700_000_000_000
    const nonce = 'aa'.repeat(16)
    const clean = await signedIdentityHeaders(mockActive.rootKeyHex, 'history', url, { method: 'PUT', body: 'abc' }, ts, nonce)
    const withOld = await signedIdentityHeaders(
      mockActive.rootKeyHex,
      'history',
      url,
      {
        method: 'PUT',
        body: 'abc',
        headers: { 'X-HandCash-Spendable-Sats': '999', 'X-HandCash-Action-Count': '42' },
      },
      ts,
      nonce,
    )
    expect(clean.get('X-HandCash-Request-Signature')).toBe(withOld.get('X-HandCash-Request-Signature'))
  })
})
