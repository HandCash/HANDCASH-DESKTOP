import { PrivateKey } from '@bsv/sdk'
import { beforeEach, describe, expect, it, vi } from 'vitest'

const store = new Map<string, string>()

vi.mock('./durableStorage.js', () => ({
  durableGetItem: (key: string) => store.get(key) ?? null,
  durableSetItem: (key: string, value: string) => {
    store.set(key, value)
    return true
  },
  durableRemoveItem: (key: string) => {
    store.delete(key)
  },
}))

import {
  DEV_SERVER_NULL_OUTPOINT,
  DEV_SERVER_REVOCATION_BASKET,
  DEV_SERVER_REVOCATION_SATOSHIS,
  buildDevServerRevocationSpendPlan,
  isNullRevocationOutpoint,
  planDevServerRevocationOutpoint,
} from './devServerCertificate'
import {
  clearMigrationTargetVault,
  isRetiredVaultIdentity,
  listRetiredVaults,
  readMigrationTargetVault,
  readRetiredVault,
  retireCurrentVault,
  vaultRetiredSpendRefusal,
  writeMigrationTargetVault,
  type VaultRecord,
} from './vault'
import {
  clearPendingAccountTransfers,
  clearVaultMigrationJournal,
  decideIncomingTransfer,
  hasActiveVaultMigration,
  listPendingIncomingTransfers,
  readAccountTransfer,
  readVaultMigrationJournal,
  recordIncomingTransferOffer,
  recordSweepJournalEntry,
  writeVaultMigrationJournal,
} from './vaultMigrationJournal'
import { initialVaultRotationState, transitionVaultRotation } from './vaultMigrationMachine'
import { BAP_REVOKED_ADDRESS, bapAddress, bapIdFor, bapIdScript, bapKey, parseBapRecord } from './bapRecords'

const sampleRecord = (ik: string, handle = 'alice'): VaultRecord => ({
  version: 3,
  chain: 'main',
  handle,
  identityKey: ik,
  address: '1SampleAddress',
  ciphertext: 'ciphertext',
  iv: 'iv',
  hasMnemonic: true,
  derivation: 'brc-157',
  wraps: { password: { salt: 's', iv: 'i', ciphertext: 'c' } },
})

beforeEach(() => {
  store.clear()
})

describe('vault retired read-only slots & migration target', () => {
  const oldIk = '02' + '11'.repeat(32)
  const newIk = '03' + '22'.repeat(32)

  it('archives active vault into retired.v1:<oldIk> and blocks spending on it', () => {
    store.set('handcash.brc100.vault.v1', JSON.stringify(sampleRecord(oldIk)))
    const retired = retireCurrentVault(newIk)
    expect(retired.readOnly).toBe(true)
    expect(retired.replacedByIdentityKey).toBe(newIk)
    expect(readRetiredVault(oldIk)?.readOnly).toBe(true)
    expect(listRetiredVaults()).toHaveLength(1)
    expect(isRetiredVaultIdentity(oldIk)).toBe(true)
    expect(vaultRetiredSpendRefusal(oldIk)).toMatch(/read-only/i)
    expect(vaultRetiredSpendRefusal(newIk)).toBeNull()
    // Active vault is NOT wiped when archived
    expect(store.get('handcash.brc100.vault.v1')).toBeTruthy()
  })

  it('stages a migration target without overwriting the active vault', () => {
    const active = sampleRecord(oldIk)
    store.set('handcash.brc100.vault.v1', JSON.stringify(active))
    const target = sampleRecord(newIk, 'alice-new')
    writeMigrationTargetVault(target)
    expect(readMigrationTargetVault()?.identityKey).toBe(newIk)
    expect(JSON.parse(store.get('handcash.brc100.vault.v1')!).identityKey).toBe(oldIk)
    expect(() => writeMigrationTargetVault(active)).toThrow(/different identity/i)
    clearMigrationTargetVault()
    expect(readMigrationTargetVault()).toBeNull()
  })
})

describe('vaultMigrationJournal — rotation journal & pending approval-gated transfers', () => {
  it('persists rotation state and sweep entries for crash resume', () => {
    const started = transitionVaultRotation(initialVaultRotationState(), {
      type: 'START_PREFLIGHT',
      oldIdentityKey: '02' + 'aa'.repeat(32),
      newIdentityKey: '03' + 'bb'.repeat(32),
    })
    if (!started.ok) throw new Error(started.error)
    writeVaultMigrationJournal({
      version: 1,
      state: started.state,
      items: [],
      uneconomicalOutpoints: [],
      updatedAt: Date.now(),
    })
    expect(hasActiveVaultMigration()).toBe(true)
    recordSweepJournalEntry({
      id: 'item-1',
      accountIndex: 0,
      kind: 'item',
      outpoint: 'aa'.repeat(32) + '.0',
      txid: 'bb'.repeat(32),
      status: 'signed',
    })
    const loaded = readVaultMigrationJournal()
    expect(loaded?.items).toHaveLength(1)
    expect(loaded?.items[0]?.status).toBe('signed')
    clearVaultMigrationJournal()
    expect(hasActiveVaultMigration()).toBe(false)
  })

  it('keeps incoming transfers in pendingApproval until explicitly accepted or declined', () => {
    const offer = recordIncomingTransferOffer({
      transferId: 'txf-1',
      accountIndex: 2,
      accountName: 'Savings',
      accountIdentityKey: '02' + '33'.repeat(32),
      fromIdentityKey: '02' + '44'.repeat(32),
      toIdentityKey: '03' + '55'.repeat(32),
      assetSummary: '0.5 BSV, 3 items',
      now: 1_000,
      expiresAt: 10_000,
    })
    expect(offer.status).toBe('pendingApproval')
    expect(listPendingIncomingTransfers(2_000)).toHaveLength(1)

    // Duplicate while pending is idempotent
    expect(
      recordIncomingTransferOffer({
        transferId: 'txf-1',
        accountIndex: 2,
        accountName: 'Savings',
        accountIdentityKey: '02' + '33'.repeat(32),
        fromIdentityKey: '02' + '44'.repeat(32),
        toIdentityKey: '03' + '55'.repeat(32),
      }).status,
    ).toBe('pendingApproval')

    // Accept moves to approved (never auto-active)
    const accepted = decideIncomingTransfer({
      transferId: 'txf-1',
      decision: 'accept',
      userConfirmed: true,
      now: 2_500,
    })
    expect(accepted.status).toBe('approved')
    expect(listPendingIncomingTransfers(3_000)).toHaveLength(0)

    // Re-deciding or re-offering an already-decided transfer is rejected
    expect(() =>
      recordIncomingTransferOffer({
        transferId: 'txf-1',
        accountIndex: 2,
        accountName: 'Savings',
        accountIdentityKey: '02' + '33'.repeat(32),
        fromIdentityKey: '02' + '44'.repeat(32),
        toIdentityKey: '03' + '55'.repeat(32),
      }),
    ).toThrow(/already been decided/i)
  })

  it('rejects expired incoming transfer offers and supports explicit decline', () => {
    recordIncomingTransferOffer({
      transferId: 'txf-exp',
      accountIndex: 1,
      accountName: 'Travel',
      accountIdentityKey: '02' + '66'.repeat(32),
      fromIdentityKey: '02' + '77'.repeat(32),
      toIdentityKey: '03' + '88'.repeat(32),
      now: 100,
      expiresAt: 200,
    })
    expect(listPendingIncomingTransfers(250)).toHaveLength(0)
    expect(() =>
      decideIncomingTransfer({
        transferId: 'txf-exp',
        decision: 'accept',
        userConfirmed: true,
        now: 250,
      }),
    ).toThrow(/expired/i)
    expect(readAccountTransfer('txf-exp')?.status).toBe('expired')

    recordIncomingTransferOffer({
      transferId: 'txf-dec',
      accountIndex: 3,
      accountName: 'Work',
      accountIdentityKey: '02' + '99'.repeat(32),
      fromIdentityKey: '02' + 'aa'.repeat(32),
      toIdentityKey: '03' + 'bb'.repeat(32),
    })
    const declined = decideIncomingTransfer({
      transferId: 'txf-dec',
      decision: 'decline',
      userConfirmed: true,
      reason: 'Not expected',
    })
    expect(declined.status).toBe('declined')
    clearPendingAccountTransfers()
    expect(readAccountTransfer('txf-dec')).toBeNull()
  })
})

describe('devServerCertificate — funded 1-sat revocation outpoint plan', () => {
  it('plans a 1-sat revocation outpoint and refuses null or spent spend plans', () => {
    expect(isNullRevocationOutpoint(DEV_SERVER_NULL_OUTPOINT)).toBe(true)
    const unplanned = planDevServerRevocationOutpoint({
      certSerialNumber: 'serial-1',
      subjectPublicKey: '02' + 'aa'.repeat(32),
      certifierIdentityKey: '03' + 'bb'.repeat(32),
      lockingScript: '76a914' + '00'.repeat(20) + '88ac',
    })
    expect(unplanned.satoshis).toBe(DEV_SERVER_REVOCATION_SATOSHIS)
    expect(unplanned.basket).toBe(DEV_SERVER_REVOCATION_BASKET)
    expect(unplanned.status).toBe('planned')
    expect(() => buildDevServerRevocationSpendPlan(unplanned)).toThrow(/no funded revocation outpoint/i)

    expect(() =>
      planDevServerRevocationOutpoint({
        certSerialNumber: 'serial-1',
        subjectPublicKey: '02' + 'aa'.repeat(32),
        certifierIdentityKey: '03' + 'bb'.repeat(32),
        lockingScript: '76a914' + '00'.repeat(20) + '88ac',
        fundedOutpoint: DEV_SERVER_NULL_OUTPOINT,
      }),
    ).toThrow(/null outpoint/i)

    const outpoint = 'cc'.repeat(32) + '.0'
    const funded = planDevServerRevocationOutpoint({
      certSerialNumber: 'serial-2',
      subjectPublicKey: '02' + 'aa'.repeat(32),
      certifierIdentityKey: '03' + 'bb'.repeat(32),
      lockingScript: '76a914' + '00'.repeat(20) + '88ac',
      fundedOutpoint: outpoint,
    })
    expect(funded.status).toBe('funded')
    const spend = buildDevServerRevocationSpendPlan(funded)
    expect(spend.outpoint).toBe(outpoint)
    expect(spend.satoshis).toBe(1)
    expect(() => buildDevServerRevocationSpendPlan({ ...funded, status: 'spent' })).toThrow(/already spent/i)
  })
})

describe('BAP revocation record script', () => {
  it('produces a valid AIP-signed ID <bapId> 0 record signed by the root key', () => {
    const master = PrivateKey.fromRandom()
    const bapId = bapIdFor(master)
    const rootKey = bapKey(master, 0)
    const script = bapIdScript({ bapId, address: BAP_REVOKED_ADDRESS, signer: rootKey })
    const parsed = parseBapRecord(script)
    expect(parsed).toEqual({
      kind: 'id',
      bapId,
      address: BAP_REVOKED_ADDRESS,
      signer: bapAddress(master, 0),
    })
  })
})
