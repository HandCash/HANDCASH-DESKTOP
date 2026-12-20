/**
 * Pure metadata transformer for vault root key rotation and approved account transfers.
 *
 * Retargets an `AccountMetadataDocument` from `oldIdentityKey` to `newIdentityKey`
 * without mutating the source document:
 * - Preserves all tombstones so stale replicas never resurrect deleted/revoked state.
 * - Revokes active `devKeys` by default on root rotation (earliest `revokedAt` wins).
 * - Clears origin-bound grants (`connectedApps`, `autoPay`, `spendingAuthorization`,
 *   `legacyAllowedOrigins`) by default and writes revocation tombstones.
 * - Reports key-sealed sections (`privateNotes`, `sealedImportedSources`) that the
 *   caller must re-seal under the new account root key.
 */
import type {
  AccountMetadataDocument,
  AccountMetaTombstones,
  DevKeyLedgerSnapshot,
} from './accountMetadata'

export type VaultMigrationMetaOptions = {
  /** Old account identity key (66-char hex). */
  oldIdentityKey: string
  /** New account identity key (66-char hex). */
  newIdentityKey: string
  /** Migration timestamp (epoch ms). Defaults to `Date.now()`. */
  now?: number
  /** Mark all active dev keys revoked at `now`. Defaults to `true`. */
  revokeDevKeys?: boolean
  /** Clear connectedApps, autoPay, spendingAuthorization, legacyAllowedOrigins. Defaults to `true`. */
  clearGrants?: boolean
  /** Drop `publicIdentities` from the migrated document (e.g. after BAP revoke). Defaults to `false`. */
  stripPublicIdentities?: boolean
  /** Drop `claimedHandle` (e.g. when handle was not transferred). Defaults to `false`. */
  clearClaimedHandle?: boolean
  /** Optional dev key numbers whose pending funds/recoveries were already swept. */
  clearedDevKeyNumbers?: readonly number[]
}

export type VaultMigrationMetaReport = {
  oldIdentityKey: string
  newIdentityKey: string
  migratedAt: number
  revokedDevKeys: number
  clearedConnectedApps: number
  clearedSpendingAuthorizations: number
  clearedAutoPayOrigins: number
  preservedFriends: number
  preservedActivity: number
  preservedMessages: number
  reencryptRequired: {
    privateNotes: number
    sealedImportedSources: number
  }
}

export type VaultMigrationMetaResult = {
  document: AccountMetadataDocument
  report: VaultMigrationMetaReport
}

function deepClone<T>(value: T): T {
  if (value === undefined || value === null) return value
  return JSON.parse(JSON.stringify(value)) as T
}

function cloneTombstones(source: AccountMetaTombstones | undefined): AccountMetaTombstones {
  if (!source) {
    return {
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
    }
  }
  return deepClone(source)
}

function migrateDevKeys(
  source: DevKeyLedgerSnapshot | undefined,
  opts: { revoke: boolean; now: number; clearedNumbers: Set<number> },
  tombstones: AccountMetaTombstones,
): { ledger: DevKeyLedgerSnapshot | undefined; revokedCount: number } {
  if (!source) return { ledger: undefined, revokedCount: 0 }
  const ledger = deepClone(source)
  let revokedCount = 0

  for (const key of ledger.keys) {
    if (opts.revoke) {
      if (typeof key.revokedAt !== 'number' || !Number.isFinite(key.revokedAt)) {
        key.revokedAt = opts.now
        revokedCount += 1
      }
      const existingTombstone = tombstones.devKeys[String(key.n)]
      if (existingTombstone === undefined || opts.now < existingTombstone) {
        tombstones.devKeys[String(key.n)] = key.revokedAt
      }
    }
    if (opts.clearedNumbers.has(key.n) && key.wallet) {
      key.wallet.pendingFunds = []
      key.wallet.pendingRecover = null
    }
  }

  return { ledger, revokedCount }
}

export function countSealedMetaItems(doc: AccountMetadataDocument): {
  privateNotes: number
  sealedImportedSources: number
} {
  const privateNotes = Array.isArray(doc.privateNotes?.notes) ? doc.privateNotes.notes.length : 0
  let sealedImportedSources = 0
  if (doc.sealedImportedSources) {
    sealedImportedSources =
      doc.sealedImportedSources.v === 2
        ? doc.sealedImportedSources.sources.length
        : 1
  }
  return { privateNotes, sealedImportedSources }
}

export function transformAccountMetadataForMigration(
  source: AccountMetadataDocument,
  opts: VaultMigrationMetaOptions,
): VaultMigrationMetaResult {
  const oldIdentityKey = opts.oldIdentityKey.trim().toLowerCase()
  const newIdentityKey = opts.newIdentityKey.trim().toLowerCase()
  if (!oldIdentityKey || !newIdentityKey) {
    throw new Error('Both oldIdentityKey and newIdentityKey are required for metadata migration.')
  }
  if (oldIdentityKey === newIdentityKey) {
    throw new Error('newIdentityKey must differ from oldIdentityKey.')
  }

  const now = opts.now ?? Date.now()
  const revokeDevKeys = opts.revokeDevKeys ?? true
  const clearGrants = opts.clearGrants ?? true
  const stripPublicIdentities = opts.stripPublicIdentities ?? false
  const clearClaimedHandle = opts.clearClaimedHandle ?? false
  const clearedNumbers = new Set(opts.clearedDevKeyNumbers ?? [])

  const document = deepClone(source)
  document.identityKey = newIdentityKey
  document.updatedAt = Math.max(now, (source.updatedAt ?? 0) + 1)
  document.tombstones = cloneTombstones(source.tombstones)

  const { ledger, revokedCount } = migrateDevKeys(
    document.devKeys,
    { revoke: revokeDevKeys, now, clearedNumbers },
    document.tombstones,
  )
  if (ledger) document.devKeys = ledger

  let clearedConnectedApps = 0
  let clearedSpendingAuthorizations = 0
  let clearedAutoPayOrigins = 0

  if (clearGrants) {
    if (Array.isArray(document.connectedApps)) {
      for (const app of document.connectedApps) {
        const origin = typeof app.origin === 'string' ? app.origin.trim() : ''
        if (origin) {
          const prev = document.tombstones.connectedApps[origin]
          if (prev === undefined || now < prev) {
            document.tombstones.connectedApps[origin] = now
          }
        }
      }
      clearedConnectedApps = document.connectedApps.length
      document.connectedApps = []
    }

    if (document.spendingAuthorization && typeof document.spendingAuthorization === 'object') {
      const origins = Object.keys(document.spendingAuthorization)
      for (const origin of origins) {
        const prev = document.tombstones.spendingAuthorization[origin]
        if (prev === undefined || now < prev) {
          document.tombstones.spendingAuthorization[origin] = now
        }
      }
      clearedSpendingAuthorizations = origins.length
      document.spendingAuthorization = {}
    }

    if (document.autoPay && typeof document.autoPay === 'object') {
      clearedAutoPayOrigins = Object.keys(document.autoPay).length
      document.autoPay = {}
    }

    if (Array.isArray(document.autoPayReservations)) {
      document.autoPayReservations = []
    }

    if (Array.isArray(document.legacyAllowedOrigins)) {
      document.legacyAllowedOrigins = []
    }
  }

  if (stripPublicIdentities) {
    document.publicIdentities = {}
  }

  if (clearClaimedHandle) {
    document.claimedHandle = null
    document.tombstones.claimedHandleClearedAt = now
  }

  const report: VaultMigrationMetaReport = {
    oldIdentityKey,
    newIdentityKey,
    migratedAt: now,
    revokedDevKeys: revokedCount,
    clearedConnectedApps,
    clearedSpendingAuthorizations,
    clearedAutoPayOrigins,
    preservedFriends: Array.isArray(document.friends) ? document.friends.length : 0,
    preservedActivity: Array.isArray(document.activity) ? document.activity.length : 0,
    preservedMessages: Array.isArray(document.messages) ? document.messages.length : 0,
    reencryptRequired: countSealedMetaItems(document),
  }

  return { document, report }
}

export function validateMigratedMetadata(
  doc: AccountMetadataDocument,
  expectedNewIdentityKey: string,
): { ok: true } | { ok: false; reason: string } {
  const expected = expectedNewIdentityKey.trim().toLowerCase()
  if (!expected) return { ok: false, reason: 'Expected identity key is empty.' }
  if (doc.v !== 1) return { ok: false, reason: `Unsupported account metadata version: ${String(doc.v)}` }
  if (doc.identityKey.toLowerCase() !== expected) {
    return { ok: false, reason: 'Migrated metadata identityKey does not match target account.' }
  }
  if (!doc.tombstones || doc.tombstones.v !== 1) {
    return { ok: false, reason: 'Migrated metadata is missing v1 tombstones.' }
  }
  return { ok: true }
}
