import { describe, expect, it } from 'vitest'
import { emptyAccountTombstones, type AccountMetadataDocument } from './accountMetadata'
import {
  countSealedMetaItems,
  transformAccountMetadataForMigration,
  validateMigratedMetadata,
} from './vaultMigrationMeta'

const OLD_IK = '02' + 'a'.repeat(64)
const NEW_IK = '03' + 'b'.repeat(64)

function sampleDoc(): AccountMetadataDocument {
  return {
    v: 1,
    identityKey: OLD_IK,
    chain: 'main',
    updatedAt: 1000,
    tombstones: emptyAccountTombstones(),
    devKeys: {
      v: 3,
      next: 2,
      keys: [
        {
          n: 0,
          material: { kind: 'derived' },
          wallet: {
            storageIdentityKey: OLD_IK,
            storageUrl: 'https://example.invalid',
            pendingFunds: [
              {
                txid: '11'.repeat(32),
                outputIndex: 0,
                satoshis: 5000,
                derivationPrefix: 'p',
                derivationSuffix: 's',
              },
            ],
            pendingRecover: null,
          },
          createdAt: 100,
          revokedAt: null,
        },
        {
          n: 1,
          material: { kind: 'derived' },
          wallet: null,
          createdAt: 200,
          revokedAt: 500,
        },
      ],
    },
    connectedApps: [{ origin: 'https://app.example' }],
    legacyAllowedOrigins: ['https://legacy.example'],
    autoPay: { 'https://app.example': { limitSats: 1000 } },
    autoPayReservations: [{ id: 'r1', origin: 'https://app.example', sats: 10, at: 900 }],
    spendingAuthorization: {
      'https://app.example': { amountSats: 1000, description: 'test', grantedAt: 800 },
    },
    friends: [{ identityKey: '02' + 'c'.repeat(64) }],
    activity: [{ id: 'a1' }],
    messages: [{ id: 'm1' }],
    privateNotes: { v: 1, notes: [{ id: 'n1', savedAt: 900, sealed: 'ct' }] },
    sealedImportedSources: { v: 2, sources: [{ id: 's1', updatedAt: 900, iv: 'iv', ct: 'ct' }] },
    claimedHandle: { handle: 'alice' },
  }
}

describe('vaultMigrationMeta', () => {
  it('retargets identityKey, revokes active dev keys, and clears grants without mutating source', () => {
    const source = sampleDoc()
    const { document, report } = transformAccountMetadataForMigration(source, {
      oldIdentityKey: OLD_IK,
      newIdentityKey: NEW_IK,
      now: 2000,
      clearedDevKeyNumbers: [0],
    })

    expect(document.identityKey).toBe(NEW_IK)
    expect(document.updatedAt).toBe(2000)
    expect(source.identityKey).toBe(OLD_IK)
    expect(source.connectedApps).toHaveLength(1)

    expect(document.devKeys?.keys[0].revokedAt).toBe(2000)
    expect(document.devKeys?.keys[0].wallet?.pendingFunds).toEqual([])
    // Earliest existing revokedAt wins
    expect(document.devKeys?.keys[1].revokedAt).toBe(500)
    expect(document.tombstones.devKeys['0']).toBe(2000)
    expect(document.tombstones.devKeys['1']).toBe(500)

    expect(document.connectedApps).toEqual([])
    expect(document.legacyAllowedOrigins).toEqual([])
    expect(document.autoPay).toEqual({})
    expect(document.autoPayReservations).toEqual([])
    expect(document.spendingAuthorization).toEqual({})
    expect(document.tombstones.connectedApps['https://app.example']).toBe(2000)
    expect(document.tombstones.spendingAuthorization['https://app.example']).toBe(2000)

    expect(report).toMatchObject({
      oldIdentityKey: OLD_IK,
      newIdentityKey: NEW_IK,
      migratedAt: 2000,
      revokedDevKeys: 1,
      clearedConnectedApps: 1,
      clearedSpendingAuthorizations: 1,
      clearedAutoPayOrigins: 1,
      preservedFriends: 1,
      preservedActivity: 1,
      preservedMessages: 1,
      reencryptRequired: { privateNotes: 1, sealedImportedSources: 1 },
    })
    expect(validateMigratedMetadata(document, NEW_IK)).toEqual({ ok: true })
  })

  it('counts sealed items and rejects identical identity keys', () => {
    const source = sampleDoc()
    expect(countSealedMetaItems(source)).toEqual({ privateNotes: 1, sealedImportedSources: 1 })
    expect(() =>
      transformAccountMetadataForMigration(source, {
        oldIdentityKey: OLD_IK,
        newIdentityKey: OLD_IK,
      }),
    ).toThrow(/must differ/i)
  })

  it('supports preserving grants and clearing claimedHandle when requested', () => {
    const source = sampleDoc()
    const { document } = transformAccountMetadataForMigration(source, {
      oldIdentityKey: OLD_IK,
      newIdentityKey: NEW_IK,
      now: 3000,
      revokeDevKeys: false,
      clearGrants: false,
      clearClaimedHandle: true,
    })

    expect(document.devKeys?.keys[0].revokedAt).toBeNull()
    expect(document.connectedApps).toHaveLength(1)
    expect(document.claimedHandle).toBeNull()
    expect(document.tombstones.claimedHandleClearedAt).toBe(3000)
  })
})
