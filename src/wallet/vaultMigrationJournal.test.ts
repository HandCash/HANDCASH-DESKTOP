import { beforeEach, describe, expect, it } from 'vitest'
import {
  clearPendingAccountTransfers,
  clearVaultMigrationJournal,
  decideIncomingTransfer,
  hasActiveVaultMigration,
  listAllAccountTransfers,
  listPendingIncomingTransfers,
  readAccountTransfer,
  readVaultMigrationJournal,
  recordIncomingTransferOffer,
  recordSweepJournalEntry,
  upsertPendingOutgoingTransfer,
  writeVaultMigrationJournal,
  type PendingOutgoingTransfer,
} from './vaultMigrationJournal'
import { initialVaultRotationState, transitionVaultRotation } from './vaultMigrationMachine'

const OLD_KEY = '02' + 'aa'.repeat(32)
const NEW_KEY = '03' + 'bb'.repeat(32)
const ACCT_KEY = '02' + 'cc'.repeat(32)

describe('vaultMigrationJournal', () => {
  beforeEach(() => {
    clearVaultMigrationJournal()
    clearPendingAccountTransfers()
  })

  describe('vault rotation journal', () => {
    it('returns null and inactive when empty', () => {
      expect(readVaultMigrationJournal()).toBeNull()
      expect(hasActiveVaultMigration()).toBe(false)
    })

    it('writes, reads, updates sweep entries, and clears the journal', () => {
      const started = transitionVaultRotation(initialVaultRotationState(), {
        type: 'START_PREFLIGHT',
        oldIdentityKey: OLD_KEY,
        newIdentityKey: NEW_KEY,
      })
      if (!started.ok) throw new Error(started.error)

      writeVaultMigrationJournal({
        version: 1,
        state: started.state,
        items: [],
        uneconomicalOutpoints: ['deadbeef:0'],
        updatedAt: 0,
      })

      expect(hasActiveVaultMigration()).toBe(true)
      expect(readVaultMigrationJournal()).toMatchObject({
        version: 1,
        state: { phase: 'preflight', oldIdentityKey: OLD_KEY, newIdentityKey: NEW_KEY },
        items: [],
        uneconomicalOutpoints: ['deadbeef:0'],
      })

      const afterAdd = recordSweepJournalEntry({
        id: 'sweep-1',
        accountIndex: 0,
        kind: 'bsv',
        outpoint: 'tx1:0',
        satoshis: 1000,
        status: 'signed',
      })
      expect(afterAdd.items).toHaveLength(1)
      expect(afterAdd.items[0]).toMatchObject({ id: 'sweep-1', status: 'signed' })

      const afterUpdate = recordSweepJournalEntry({
        id: 'sweep-1',
        accountIndex: 0,
        kind: 'bsv',
        outpoint: 'tx1:0',
        satoshis: 1000,
        status: 'broadcast',
        txid: '11'.repeat(32),
      })
      expect(afterUpdate.items).toHaveLength(1)
      expect(afterUpdate.items[0]).toMatchObject({ id: 'sweep-1', status: 'broadcast', txid: '11'.repeat(32) })

      clearVaultMigrationJournal()
      expect(readVaultMigrationJournal()).toBeNull()
      expect(hasActiveVaultMigration()).toBe(false)
    })

    it('throws when recording a sweep entry without an active journal', () => {
      expect(() =>
        recordSweepJournalEntry({
          id: 'sweep-orphan',
          accountIndex: 0,
          kind: 'bsv',
          status: 'pending',
        }),
      ).toThrow('No active vault migration journal.')
    })

    it('reports inactive for idle or terminal rotation phases', () => {
      writeVaultMigrationJournal({
        version: 1,
        state: initialVaultRotationState(),
        items: [],
        uneconomicalOutpoints: [],
        updatedAt: 0,
      })
      expect(hasActiveVaultMigration()).toBe(false)

      const aborted = transitionVaultRotation(initialVaultRotationState(), {
        type: 'ABORT',
        reason: 'cancelled',
      })
      if (!aborted.ok) throw new Error(aborted.error)
      writeVaultMigrationJournal({
        version: 1,
        state: aborted.state,
        items: [],
        uneconomicalOutpoints: [],
        updatedAt: 0,
      })
      expect(hasActiveVaultMigration()).toBe(false)
    })
  })

  describe('pending account transfers', () => {
    it('records incoming offers as pendingApproval, filters expired ones, and rejects duplicates after decision', () => {
      const now = 1_700_000_000_000
      const offer = recordIncomingTransferOffer({
        transferId: 'tr-1',
        accountIndex: 1,
        accountName: '  Savings  ',
        accountIdentityKey: ACCT_KEY.toUpperCase(),
        fromIdentityKey: OLD_KEY.toUpperCase(),
        toIdentityKey: NEW_KEY.toUpperCase(),
        assetSummary: '1000 sats',
        expiresAt: now + 60_000,
        now,
      })
      expect(offer).toMatchObject({
        transferId: 'tr-1',
        direction: 'inbound',
        accountName: 'Savings',
        accountIdentityKey: ACCT_KEY,
        fromIdentityKey: OLD_KEY,
        toIdentityKey: NEW_KEY,
        status: 'pendingApproval',
      })

      expect(listPendingIncomingTransfers(now)).toHaveLength(1)
      expect(listPendingIncomingTransfers(now + 60_000)).toHaveLength(0)
      expect(readAccountTransfer('tr-1')?.transferId).toBe('tr-1')

      // Duplicate pending offer returns existing record
      const dup = recordIncomingTransferOffer({
        transferId: 'tr-1',
        accountIndex: 1,
        accountName: 'Ignored',
        accountIdentityKey: ACCT_KEY,
        fromIdentityKey: OLD_KEY,
        toIdentityKey: NEW_KEY,
        now,
      })
      expect(dup.accountName).toBe('Savings')

      const accepted = decideIncomingTransfer({
        transferId: 'tr-1',
        decision: 'accept',
        userConfirmed: true,
        reason: 'looks good',
        now: now + 1_000,
      })
      expect(accepted.status).toBe('approved')
      expect(listPendingIncomingTransfers(now + 1_000)).toHaveLength(0)

      expect(() =>
        recordIncomingTransferOffer({
          transferId: 'tr-1',
          accountIndex: 1,
          accountName: 'Savings',
          accountIdentityKey: ACCT_KEY,
          fromIdentityKey: OLD_KEY,
          toIdentityKey: NEW_KEY,
          now: now + 2_000,
        }),
      ).toThrow('already been decided')
    })

    it('marks expired incoming offers as expired when decided after expiry', () => {
      const now = 1_700_000_000_000
      recordIncomingTransferOffer({
        transferId: 'tr-exp',
        accountIndex: 0,
        accountName: 'Old',
        accountIdentityKey: ACCT_KEY,
        fromIdentityKey: OLD_KEY,
        toIdentityKey: NEW_KEY,
        expiresAt: now + 100,
        now,
      })
      expect(() =>
        decideIncomingTransfer({
          transferId: 'tr-exp',
          decision: 'accept',
          userConfirmed: true,
          now: now + 200,
        }),
      ).toThrow('Transfer offer has expired.')
      expect(readAccountTransfer('tr-exp')?.status).toBe('expired')
    })

    it('upserts outgoing transfers and rejects inbound offer with the same transferId', () => {
      const out: PendingOutgoingTransfer = {
        transferId: 'tr-out',
        direction: 'outbound',
        accountIndex: 2,
        accountName: 'Travel',
        accountIdentityKey: ACCT_KEY,
        fromIdentityKey: OLD_KEY,
        toIdentityKey: NEW_KEY,
        status: 'sent',
        createdAt: 1_700_000_000_000,
      }
      upsertPendingOutgoingTransfer(out)
      expect(listAllAccountTransfers()).toHaveLength(1)

      upsertPendingOutgoingTransfer({ ...out, status: 'confirmed' })
      expect(readAccountTransfer('tr-out')?.status).toBe('confirmed')

      expect(() =>
        recordIncomingTransferOffer({
          transferId: 'tr-out',
          accountIndex: 2,
          accountName: 'Travel',
          accountIdentityKey: ACCT_KEY,
          fromIdentityKey: OLD_KEY,
          toIdentityKey: NEW_KEY,
        }),
      ).toThrow('already exists as an outbound transfer')
    })
  })
})
