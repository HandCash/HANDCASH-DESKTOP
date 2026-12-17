import fs from 'node:fs'
import path from 'node:path'
import { describe, expect, it } from 'vitest'
import {
  replicatedRegistryEntries,
  storageRegistry,
  type PersistenceScope,
  type ReplicationBucket,
  type StorageRegistryName,
  type WalletLayer,
} from './registry'
import { ACCOUNT_META_REPLICATED_KEYS } from '../wallet/accountMetadata'
import { VAULT_META_REPLICATED_KEYS } from '../wallet/vaultMetadata'

const ROOT = process.cwd()
const read = (rel: string) => fs.readFileSync(path.join(ROOT, rel), 'utf8')

const VALID_SCOPES = new Set<PersistenceScope>(['vault', 'account', 'device'])
const VALID_LAYERS = new Set<WalletLayer>([
  'custody',
  'localState',
  'chainIngest',
  'historyReplica',
  'balanceView',
  'health',
  'coordinator',
  'runtime',
])
const VALID_BUCKETS = new Set<ReplicationBucket>([
  'brc39-history',
  'custody-journal',
  'notice-journal',
  'account-meta',
  'vault-meta',
])

/**
 * Known production files that call `localStorage.setItem`, `sessionStorage.setItem`,
 * or `indexedDB.open` directly. Every one maps to a registered key in
 * `storageRegistry` or to Toolbox IndexedDB (`brc39-history`). This allowlist may
 * only shrink; adding a new ad-hoc browser store fails the ratchet.
 */
const ALLOWED_DIRECT_BROWSER_STORES = new Set([
  'src/wallet/durableStorage.ts',
  'src/wallet/bsvMarket.ts',
  'src/wallet/fx.ts',
  'src/wallet/displayCurrency.ts',
  'src/wallet/fiatCurrency.ts',
  'src/wallet/collectionView.ts',
  'src/wallet/wipeWallet.ts',
  'src/wallet/activityLedgerStore.ts',
  'src/wallet/activityOutputs.worker.ts',
  'src/wallet/bnt/store.ts',
  'src/wallet/import/itemStore.ts',
  'src/wallet/ltc/headers.ts',
  'src/wallet/txParentsStore.ts',
  'src/wallet/vault.ts',
  'src/wallet/walletEngineMigration.ts',
  'src/wallet/liveIdbPersist.ts',
])

function collectTsFiles(dir: string): string[] {
  const out: string[] = []
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name)
    if (entry.isDirectory()) {
      out.push(...collectTsFiles(full))
    } else if (
      (entry.name.endsWith('.ts') || entry.name.endsWith('.tsx')) &&
      !entry.name.endsWith('.test.ts') &&
      !entry.name.endsWith('.test.tsx') &&
      !entry.name.endsWith('.spec.ts') &&
      !entry.name.endsWith('.spec.tsx')
    ) {
      out.push(full)
    }
  }
  return out
}

function stripComments(src: string): string {
  let out = ''
  let i = 0
  while (i < src.length) {
    if (src[i] === '/' && src[i + 1] === '*') {
      const end = src.indexOf('*/', i + 2)
      i = end === -1 ? src.length : end + 2
    } else if (src[i] === '/' && src[i + 1] === '/') {
      const end = src.indexOf(String.fromCharCode(10), i + 2)
      i = end === -1 ? src.length : end
    } else {
      out += src[i]
      i += 1
    }
  }
  return out
}

describe('persistence funnel & storage classification ratchet', () => {
  it('classifies every entry in storageRegistry with scope, wallet layer, and replication class', () => {
    const failures: string[] = []
    for (const [name, desc] of Object.entries(storageRegistry)) {
      if (!VALID_SCOPES.has(desc.persistenceScope)) {
        failures.push(`${name}: invalid persistenceScope=${String(desc.persistenceScope)}`)
      }
      if (!VALID_LAYERS.has(desc.layer)) {
        failures.push(`${name}: invalid layer=${String(desc.layer)}`)
      }
      const rep = desc.replication
      if (!rep || typeof rep !== 'object') {
        failures.push(`${name}: missing replication classification`)
        continue
      }
      if (rep.kind === 'replicated') {
        if (!VALID_BUCKETS.has(rep.bucket)) {
          failures.push(`${name}: invalid replication bucket=${String(rep.bucket)}`)
        }
      } else if (rep.kind === 'rederivable') {
        if (!rep.source || rep.source.trim().length < 10) {
          failures.push(`${name}: rederivable source must explain what it derives from`)
        }
      } else if (rep.kind === 'device-only') {
        if (!rep.reason || rep.reason.trim().length < 10) {
          failures.push(`${name}: device-only must carry a clear written reason`)
        }
      } else {
        failures.push(`${name}: unknown replication kind`)
      }
    }
    expect(failures).toEqual([])
  })

  it('prevents unregistered direct localStorage, sessionStorage, or indexedDB writes', () => {
    const offenders: string[] = []
    for (const file of collectTsFiles(path.join(ROOT, 'src'))) {
      const rel = path.relative(ROOT, file).replaceAll(path.sep, '/')
      if (ALLOWED_DIRECT_BROWSER_STORES.has(rel)) continue
      const stripped = stripComments(fs.readFileSync(file, 'utf8'))
      if (
        stripped.includes('localStorage.setItem(') ||
        stripped.includes('sessionStorage.setItem(') ||
        stripped.includes('indexedDB.open(')
      ) {
        offenders.push(rel)
      }
    }
    expect(offenders).toEqual([])
  })

  it('covers every replicated account-meta key in exporter, importer, and merge', () => {
    const registryAccountMeta = replicatedRegistryEntries('account-meta').map(([n]) => n).sort()
    const covered = [...ACCOUNT_META_REPLICATED_KEYS].sort()
    expect(covered).toEqual(registryAccountMeta)

    const src = read('src/wallet/accountMetadata.ts')
    const missingInSource = registryAccountMeta.filter((name) => !src.includes(`storageRegistry.${name}.key`))
    expect(missingInSource).toEqual([])
  })

  it('covers every replicated vault-meta key in exporter, importer, and merge', () => {
    const registryVaultMeta = replicatedRegistryEntries('vault-meta').map(([n]) => n).sort()
    const covered = [...VAULT_META_REPLICATED_KEYS].sort()
    expect(covered).toEqual(registryVaultMeta)

    const src = read('src/wallet/vaultMetadata.ts')
    const missingInSource = registryVaultMeta.filter((name) => !src.includes(`storageRegistry.${name}.key`))
    expect(missingInSource).toEqual([])
  })

  it('covers every replicated journal key in its dedicated replica', () => {
    const custodyKeys = replicatedRegistryEntries('custody-journal').map(([n]) => n)
    const noticeKeys = replicatedRegistryEntries('notice-journal').map(([n]) => n)
    expect(custodyKeys).toEqual(['custodyJournal'])
    expect(noticeKeys).toEqual(['noticeJournal'])
    expect(read('src/wallet/custodyJournalBackup.ts')).toContain('custody.journal')
    expect(read('src/wallet/noticeJournal.ts')).toContain('notices.journal')
  })

  it('accounts for 100% of replicated registry keys across all buckets', () => {
    const allReplicated = replicatedRegistryEntries().map(([n]) => n).sort()
    const coveredByBuckets: StorageRegistryName[] = [
      ...ACCOUNT_META_REPLICATED_KEYS,
      ...VAULT_META_REPLICATED_KEYS,
      'custodyJournal',
      'noticeJournal',
    ].sort()
    expect(allReplicated).toEqual(coveredByBuckets)
  })

  it('wires replicated buckets into recompose, deviceSync, release flush, accountMove, and handover', () => {
    const recomposeSrc = read('src/wallet/recompose.ts')
    expect(recomposeSrc).toContain('syncCustodyJournal')
    expect(recomposeSrc).toContain('syncAccountMetadata')
    expect(recomposeSrc).toContain('syncVaultMetadata')

    const deviceSyncSrc = read('src/wallet/deviceSync.ts')
    expect(deviceSyncSrc).toContain('syncAccountMetadata')
    expect(deviceSyncSrc).toContain('syncVaultMetadata')

    const holdingSrc = read('src/wallet/vaultAccountHolding.ts')
    expect(holdingSrc).toContain('uploadBrc39Backup')
    expect(holdingSrc).toContain('syncCustodyJournal')
    expect(holdingSrc).toContain('syncAccountMetadata')
    expect(holdingSrc).toContain('syncVaultMetadata')

    const handoverSrc = read('src/wallet/accountHandover.ts')
    expect(handoverSrc).toContain('exportAccountMetadata')
    expect(handoverSrc).toContain('metadata')

    const directHandoverSrc = read('src/wallet/directHandover.ts')
    expect(directHandoverSrc).toContain('metadata')

    const moveSrc = read('src/wallet/accountMove.ts')
    expect(moveSrc).toContain('importAccountMetadata')
  })

  it('preserves wallet-layer boundary: Refresh (chainIngest) never invokes recompose or metadata sync', () => {
    const chainIngestSrc = read('src/wallet/chainIngest.ts')
    expect(chainIngestSrc).not.toContain('recomposeWallet')
    expect(chainIngestSrc).not.toContain('syncAccountMetadata')
    expect(chainIngestSrc).not.toContain('syncVaultMetadata')
  })
})
