import { beforeEach, describe, expect, it, vi } from 'vitest'
import { KeyDeriver, PrivateKey, Utils } from '@bsv/sdk'

const store = new Map<string, string>()
vi.stubGlobal('localStorage', {
  getItem: (k: string) => store.get(k) ?? null,
  setItem: (k: string, v: string) => { store.set(k, v) },
  removeItem: (k: string) => { store.delete(k) },
  clear: () => store.clear(),
})

import {
  HANDCASH_BACKUP_SERVICE_ID,
  HANDCASH_TRUST_ROOT_KEY_ID,
  HANDCASH_TRUST_ROOT_PROTOCOL,
  HANDCASH_WALLET_STORAGE_IDENTITY_KEY_MAIN,
  HANDCASH_WALLET_STORAGE_IDENTITY_KEY_TEST,
  HANDCASH_WALLET_STORAGE_SERVICE_ID_MAIN,
} from './handcashTrustRoot'
import {
  applyReachabilityManifest,
  applySignedServiceDirectory,
  canonicalizeReachabilityJson,
  orderReachabilityEndpoints,
  registerServiceEndpointProvider,
  resetServiceDirectoryCacheForTests,
  resolveServiceEndpoint,
  resolveWalletStorageEndpoint,
  serviceDirectoryPreimage,
  signReachabilityManifest,
  signServiceDirectory,
  tryIngestServiceDirectoryHeader,
  verifyReachabilityManifest,
  verifyServiceDirectory,
} from './serviceDirectory'
import {
  getHistoryBackupPrefs,
  historyBackupObjectUrl,
  isUsingHandCashBackupService,
  resolveHistoryBackupBaseUrl,
  setHistoryBackupPrefs,
} from './historyBackupPrefs'
import { backupUrlsMatch } from './deviceSync'
import { durableSetItem } from './durableStorage'
import { storageRegistry } from '../storage/registry'

function signBrc3Der(rootPrivateKeyHex: string, preimage: string): string {
  const root = PrivateKey.fromHex(rootPrivateKeyHex)
  const derived = new KeyDeriver(root).derivePrivateKey(
    [HANDCASH_TRUST_ROOT_PROTOCOL[0], HANDCASH_TRUST_ROOT_PROTOCOL[1]],
    HANDCASH_TRUST_ROOT_KEY_ID,
    'anyone',
  )
  return derived.sign(Utils.toArray(preimage, 'utf8')).toDER('hex') as string
}

describe('domain-agnostic HandCash BRC-39 service discovery', () => {
  beforeEach(() => {
    store.clear()
    resetServiceDirectoryCacheForTests()
  })

  it('keeps workers.dev working today and redirects seamlessly when a signed service directory moves domains', () => {
    const root = PrivateKey.fromRandom()
    const rootKey = root.toPublicKey().toString().toLowerCase()
    const now = Date.parse('2026-12-12T12:00:00Z')

    // Existing install saved the workers.dev URL before any signed directory existed.
    setHistoryBackupPrefs({ baseUrl: 'https://brc-cloud.bcryderman.workers.dev' })
    expect(isUsingHandCashBackupService()).toBe(true)
    expect(resolveHistoryBackupBaseUrl()).toBe('https://brc-cloud.bcryderman.workers.dev')

    // Root-signed directory update moves backup service to a new domain.
    const dirV1 = signServiceDirectory(root.toHex(), {
      v: 1,
      seq: 1,
      updatedAt: '2026-12-12T00:00:00Z',
      expiresAt: '2027-12-12T00:00:00Z',
      services: {
        historyBackup: {
          serviceId: HANDCASH_BACKUP_SERVICE_ID,
          identityKey: rootKey,
          baseUrl: 'https://backup.handcash.io',
          fallbackUrls: ['https://brc-cloud.bcryderman.workers.dev'],
        },
      },
    })
    const applied = applySignedServiceDirectory(dirV1, { now, trustedRootKeys: [rootKey] })
    expect(applied.kind).toBe('verified')

    // Same workers.dev prefs automatically resolve to the new verified domain without manual migration.
    expect(resolveHistoryBackupBaseUrl()).toBe('https://backup.handcash.io')
    expect(historyBackupObjectUrl('02abcd')).toBe(
      'https://backup.handcash.io/v1/wallets/02abcd/wallet.brc39',
    )
    // Old workers.dev and new domain match as the same HandCash backup service.
    expect(
      backupUrlsMatch('https://brc-cloud.bcryderman.workers.dev', 'https://backup.handcash.io'),
    ).toBe(true)
  })

  it('verifies BRC-3 Vault Account DER signatures, enforces monotonic seq, and supports root key rotation', () => {
    const root1 = PrivateKey.fromRandom()
    const root1Key = root1.toPublicKey().toString().toLowerCase()
    const root2 = PrivateKey.fromRandom()
    const root2Key = root2.toPublicKey().toString().toLowerCase()
    const now = Date.parse('2026-12-12T12:00:00Z')

    const payload1 = {
      v: 1 as const,
      seq: 2,
      updatedAt: '2026-12-12T00:00:00Z',
      expiresAt: '2027-12-12T00:00:00Z',
      services: {
        historyBackup: {
          serviceId: HANDCASH_BACKUP_SERVICE_ID,
          identityKey: root1Key,
          baseUrl: 'https://brc-cloud.handcash.io',
          fallbackUrls: ['https://brc-cloud.bcryderman.workers.dev'],
        },
      },
      keyRotation: {
        nextRootKey: root2Key,
        effectiveAt: '2026-12-12T06:00:00Z',
      },
      signer: root1Key,
    }
    const brc3Dir = {
      ...payload1,
      signature: signBrc3Der(root1.toHex(), serviceDirectoryPreimage(payload1)),
    }
    expect(applySignedServiceDirectory(brc3Dir, { now, trustedRootKeys: [root1Key] }).kind).toBe('verified')

    // Rollback to lower seq is refused.
    const older = signServiceDirectory(root1.toHex(), {
      v: 1,
      seq: 1,
      updatedAt: '2026-12-11T00:00:00Z',
      services: {
        historyBackup: {
          serviceId: HANDCASH_BACKUP_SERVICE_ID,
          identityKey: root1Key,
          baseUrl: 'https://old.handcash.io',
        },
      },
    })
    expect(applySignedServiceDirectory(older, { now, trustedRootKeys: [root1Key] })).toEqual({
      kind: 'refused',
      reason: 'rollback',
    })

    // Plaintext HTTP endpoint is refused.
    const httpDir = signServiceDirectory(root1.toHex(), {
      v: 1,
      seq: 3,
      updatedAt: '2026-12-12T01:00:00Z',
      services: {
        historyBackup: {
          serviceId: HANDCASH_BACKUP_SERVICE_ID,
          identityKey: root1Key,
          baseUrl: 'http://insecure.handcash.io',
        },
      },
    })
    expect(verifyServiceDirectory(httpDir, { now, trustedRootKeys: [root1Key] })).toEqual({
      kind: 'refused',
      reason: 'invalid-url',
    })

    // Rotated root key can now sign seq 3 via inline header.
    const rotatedDir = signServiceDirectory(root2.toHex(), {
      v: 1,
      seq: 3,
      updatedAt: '2026-12-12T10:00:00Z',
      services: {
        historyBackup: {
          serviceId: HANDCASH_BACKUP_SERVICE_ID,
          identityKey: root2Key,
          baseUrl: 'https://backup-v3.handcash.io',
        },
      },
    })
    const headerVal = Utils.toBase64(Utils.toArray(JSON.stringify(rotatedDir), 'utf8'))
      .replace(/\+/g, '-')
      .replace(/\//g, '_')
      .replace(/=+$/, '')
    // Explicitly pass root1Key; activeTrustedRootKeys automatically adds effective keyRotation.nextRootKey.
    const ingested = tryIngestServiceDirectoryHeader(headerVal, { now, trustedRootKeys: [root1Key] })
    expect(ingested?.services.historyBackup.baseUrl).toBe('https://backup-v3.handcash.io')
  })

  it('never hijacks a custom user backup host or re-enables opted-out file-only mode', () => {
    const root = PrivateKey.fromRandom()
    const rootKey = root.toPublicKey().toString().toLowerCase()
    const now = Date.parse('2026-12-12T12:00:00Z')
    const dir = signServiceDirectory(root.toHex(), {
      v: 1,
      seq: 1,
      updatedAt: '2026-12-12T00:00:00Z',
      services: {
        historyBackup: {
          serviceId: HANDCASH_BACKUP_SERVICE_ID,
          identityKey: rootKey,
          baseUrl: 'https://backup.handcash.io',
        },
      },
    })
    applySignedServiceDirectory(dir, { now, trustedRootKeys: [rootKey] })

    // Custom self-hosted server stays untouched.
    setHistoryBackupPrefs({ baseUrl: 'https://my-private-backup.example' })
    expect(isUsingHandCashBackupService()).toBe(false)
    expect(getHistoryBackupPrefs().serviceIdentityKey).toBeNull()
    expect(resolveHistoryBackupBaseUrl()).toBe('https://my-private-backup.example')

    // Opted-out file-only mode stays empty.
    setHistoryBackupPrefs({ baseUrl: '' })
    expect(resolveHistoryBackupBaseUrl()).toBe('')

    // Tampered storage fails closed when cache reloads.
    durableSetItem(storageRegistry.serviceDirectory.key, JSON.stringify({ directory: { ...dir, seq: 99 }, fetchedAt: now }))
    resetServiceDirectoryCacheForTests()
    setHistoryBackupPrefs({ baseUrl: 'https://brc-cloud.bcryderman.workers.dev' })
    expect(resolveHistoryBackupBaseUrl()).toBe('https://brc-cloud.bcryderman.workers.dev')
  })
})

describe('BRC-211 reachability manifests and modular ServiceEndpointResolver', () => {
  beforeEach(() => {
    store.clear()
    resetServiceDirectoryCacheForTests()
  })

  it('canonicalizes JSON per BRC-211 §5, verifies DER signatures, enforces monotonic seq, and orders endpoints', () => {
    expect(canonicalizeReachabilityJson({ z: 1, a: { c: 2, b: [true, null, 'hi'] } })).toBe(
      '{"a":{"b":[true,null,"hi"],"c":2},"z":1}',
    )
    expect(() => canonicalizeReachabilityJson({ bad: 1.5 })).toThrow()

    const issuer = PrivateKey.fromRandom()
    const issuerPub = issuer.toPublicKey().toString().toLowerCase()
    const rogue = PrivateKey.fromRandom()

    const payloadV2 = {
      v: 1,
      service: HANDCASH_WALLET_STORAGE_SERVICE_ID_MAIN,
      seq: 2,
      updated_at: 1_760_000_000,
      endpoints: [
        { kind: 'https' as const, url: 'storage-b.handcash.io', priority: 20 },
        { kind: 'onion' as const, url: 'example.onion', priority: 10 },
        { kind: 'https' as const, url: 'https://storage-a.handcash.io', priority: 10 },
      ],
    }
    const tokenV2 = signReachabilityManifest(issuer.toHex(), payloadV2)
    const ok = verifyReachabilityManifest(tokenV2, issuerPub, HANDCASH_WALLET_STORAGE_SERVICE_ID_MAIN)
    expect(ok.ok).toBe(true)
    if (ok.ok) {
      expect(orderReachabilityEndpoints(ok.manifest, ['https']).map((e) => e.url)).toEqual([
        'https://storage-a.handcash.io',
        'storage-b.handcash.io',
      ])
    }

    // Wrong service rejected
    expect(verifyReachabilityManifest(tokenV2, issuerPub, 'other-service').ok).toBe(false)
    // Wrong issuer rejected
    expect(verifyReachabilityManifest(tokenV2, rogue.toPublicKey().toString()).ok).toBe(false)
    // Newer min_reader rejected
    const futureReader = signReachabilityManifest(issuer.toHex(), { ...payloadV2, seq: 3, min_reader: 99 })
    expect(verifyReachabilityManifest(futureReader, issuerPub, HANDCASH_WALLET_STORAGE_SERVICE_ID_MAIN).ok).toBe(false)

    // Apply seq=2 then refuse rollback to seq=1
    const applied = applyReachabilityManifest(tokenV2, {
      identityKey: issuerPub,
      expectedService: HANDCASH_WALLET_STORAGE_SERVICE_ID_MAIN,
    })
    expect(applied.ok).toBe(true)
    const tokenV1 = signReachabilityManifest(issuer.toHex(), { ...payloadV2, seq: 1 })
    const rollback = applyReachabilityManifest(tokenV1, {
      identityKey: issuerPub,
      expectedService: HANDCASH_WALLET_STORAGE_SERVICE_ID_MAIN,
    })
    expect(rollback.ok).toBe(false)
    expect(rollback.reason).toContain('rollback')
  })

  it('resolves wallet-storage by identity key with precedence: BRC-211 > pluggable provider > bootstrap > legacy', () => {
    // 1. Default bootstrap resolution for live Cloudflare identity keys (and heals legacy wallet-storage.handcash.io)
    const healedMain = resolveWalletStorageEndpoint({ storageUrl: 'https://wallet-storage.handcash.io' }, 'main')
    expect(healedMain).toEqual({
      identityKey: HANDCASH_WALLET_STORAGE_IDENTITY_KEY_MAIN,
      url: 'https://handcash-wallet-storage.bcryderman.workers.dev',
      candidates: ['https://handcash-wallet-storage.bcryderman.workers.dev'],
      source: 'bootstrap',
    })
    const healedTest = resolveWalletStorageEndpoint({ storageUrl: 'https://wallet-storage-test.handcash.io' }, 'test')
    expect(healedTest.identityKey).toBe(HANDCASH_WALLET_STORAGE_IDENTITY_KEY_TEST)
    expect(healedTest.url).toBe('https://handcash-wallet-storage-test.bcryderman.workers.dev')

    // Legacy Babbage key stays legacy-url with no pinned HandCash identity
    const babbage = resolveWalletStorageEndpoint({ storageUrl: 'https://storage.babbage.systems' }, 'main')
    expect(babbage).toEqual({
      identityKey: null,
      url: 'https://storage.babbage.systems',
      candidates: ['https://storage.babbage.systems'],
      source: 'legacy-url',
    })

    // 2. Pluggable provider (e.g. future BRC-88/SLAP overlay) overrides bootstrap without touching callers
    const unregister = registerServiceEndpointProvider({
      name: 'mock-slap-overlay',
      resolve: (q) =>
        q.identityKey === HANDCASH_WALLET_STORAGE_IDENTITY_KEY_MAIN
          ? ['https://slap-storage.handcash.io']
          : null,
    })
    const fromProvider = resolveServiceEndpoint({
      identityKey: HANDCASH_WALLET_STORAGE_IDENTITY_KEY_MAIN,
      serviceType: HANDCASH_WALLET_STORAGE_SERVICE_ID_MAIN,
      chain: 'main',
    })
    expect(fromProvider.source).toBe('provider')
    expect(fromProvider.url).toBe('https://slap-storage.handcash.io')

    // 3. Verified BRC-211 reachability manifest takes top precedence over provider and bootstrap
    const customServiceSk = PrivateKey.fromRandom()
    const customServicePub = customServiceSk.toPublicKey().toString().toLowerCase()
    const token = signReachabilityManifest(customServiceSk.toHex(), {
      v: 1,
      service: HANDCASH_WALLET_STORAGE_SERVICE_ID_MAIN,
      seq: 1,
      updated_at: 1_760_000_000,
      endpoints: [
        { kind: 'https', url: 'https://brc211-secondary.example', priority: 20 },
        { kind: 'https', url: 'brc211-primary.example', priority: 10 },
      ],
    })
    expect(
      applyReachabilityManifest(token, {
        identityKey: customServicePub,
        expectedService: HANDCASH_WALLET_STORAGE_SERVICE_ID_MAIN,
      }).ok,
    ).toBe(true)
    const fromManifest = resolveWalletStorageEndpoint({ storageIdentityKey: customServicePub }, 'main')
    expect(fromManifest).toEqual({
      identityKey: customServicePub,
      url: 'https://brc211-primary.example',
      candidates: ['https://brc211-primary.example', 'https://brc211-secondary.example'],
      source: 'reachability-manifest',
    })
    unregister()
  })
})
