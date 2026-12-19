/**
 * Durable journal for vault root key rotation and approval-gated account transfers.
 *
 * - Vault rotation journal stores every signed txid/outpoint before broadcast so
 *   a crash or offline interruption can resume cleanly without double-spending.
 * - Pending account transfers store incoming and outgoing transfer requests
 *   separately from active vault accounts. Incoming requests ALWAYS land in
 *   `pendingApproval` and NEVER auto-inject into the active wallet list.
 */
import { storageRegistry } from '../storage/registry'
import { durableGetItem, durableRemoveItem, durableSetItem } from './durableStorage.js'
import {
  isTerminalInboundTransfer,
  isVaultRotationTerminal,
  transitionInboundTransfer,
  type InboundTransferStatus,
  type OutboundTransferStatus,
  type VaultRotationState,
} from './vaultMigrationMachine'

const JOURNAL_KEY = storageRegistry.vaultMigrationJournal.key
const TRANSFERS_KEY = storageRegistry.pendingAccountTransfers.key

export type SweepItemKind = 'bsv' | 'token' | 'item' | 'dev-recovery'
export type SweepItemStatus = 'pending' | 'signed' | 'broadcast' | 'confirmed' | 'failed' | 'uneconomical'

export type VaultSweepJournalEntry = {
  id: string
  accountIndex: number
  kind: SweepItemKind
  outpoint?: string
  txid?: string
  satoshis?: number
  status: SweepItemStatus
  reason?: string
  updatedAt: number
}

export type VaultMigrationJournalRecord = {
  version: 1
  state: VaultRotationState
  items: VaultSweepJournalEntry[]
  uneconomicalOutpoints: string[]
  updatedAt: number
}

export type PendingIncomingTransfer = {
  transferId: string
  direction: 'inbound'
  accountIndex: number
  accountName: string
  accountIdentityKey: string
  fromIdentityKey: string
  toIdentityKey: string
  status: InboundTransferStatus
  assetSummary?: string
  createdAt: number
  expiresAt?: number
  decidedAt?: number
  decisionReason?: string
}

export type PendingOutgoingTransfer = {
  transferId: string
  direction: 'outbound'
  accountIndex: number
  accountName: string
  accountIdentityKey: string
  fromIdentityKey: string
  toIdentityKey: string
  status: OutboundTransferStatus
  assetSummary?: string
  createdAt: number
  expiresAt?: number
  decidedAt?: number
  decisionReason?: string
}

export type PendingAccountTransfer = PendingIncomingTransfer | PendingOutgoingTransfer

export function readVaultMigrationJournal(): VaultMigrationJournalRecord | null {
  const raw = durableGetItem(JOURNAL_KEY)
  if (!raw) return null
  try {
    const parsed = JSON.parse(raw) as Partial<VaultMigrationJournalRecord>
    if (parsed?.version !== 1 || !parsed.state || !Array.isArray(parsed.items)) return null
    return {
      version: 1,
      state: parsed.state,
      items: parsed.items,
      uneconomicalOutpoints: Array.isArray(parsed.uneconomicalOutpoints)
        ? parsed.uneconomicalOutpoints
        : [],
      updatedAt: typeof parsed.updatedAt === 'number' ? parsed.updatedAt : Date.now(),
    }
  } catch {
    return null
  }
}

export function writeVaultMigrationJournal(record: VaultMigrationJournalRecord): void {
  const next: VaultMigrationJournalRecord = {
    ...record,
    version: 1,
    updatedAt: Date.now(),
  }
  const wrote = durableSetItem(JOURNAL_KEY, JSON.stringify(next))
  if (!wrote) throw new Error('Failed to persist vault migration journal.')
}

export function clearVaultMigrationJournal(): void {
  durableRemoveItem(JOURNAL_KEY)
}

export function hasActiveVaultMigration(): boolean {
  const journal = readVaultMigrationJournal()
  if (!journal) return false
  return journal.state.phase !== 'idle' && !isVaultRotationTerminal(journal.state)
}

export function recordSweepJournalEntry(
  entry: Omit<VaultSweepJournalEntry, 'updatedAt'>,
): VaultMigrationJournalRecord {
  const current = readVaultMigrationJournal()
  if (!current) throw new Error('No active vault migration journal.')
  const stamped: VaultSweepJournalEntry = { ...entry, updatedAt: Date.now() }
  const idx = current.items.findIndex((item) => item.id === stamped.id)
  const items = idx >= 0
    ? current.items.map((item, i) => (i === idx ? stamped : item))
    : [...current.items, stamped]
  const next: VaultMigrationJournalRecord = {
    ...current,
    items,
    updatedAt: stamped.updatedAt,
  }
  writeVaultMigrationJournal(next)
  return next
}

// ---------------------------------------------------------------------------
// Pending approval-gated account transfers
// ---------------------------------------------------------------------------

type TransferStore = {
  version: 1
  transfers: PendingAccountTransfer[]
}

function readTransferStore(): TransferStore {
  const raw = durableGetItem(TRANSFERS_KEY)
  if (!raw) return { version: 1, transfers: [] }
  try {
    const parsed = JSON.parse(raw) as Partial<TransferStore>
    if (parsed?.version !== 1 || !Array.isArray(parsed.transfers)) {
      return { version: 1, transfers: [] }
    }
    return { version: 1, transfers: parsed.transfers }
  } catch {
    return { version: 1, transfers: [] }
  }
}

function writeTransferStore(store: TransferStore): void {
  const wrote = durableSetItem(TRANSFERS_KEY, JSON.stringify(store))
  if (!wrote) throw new Error('Failed to persist pending account transfers.')
}

export function listAllAccountTransfers(): PendingAccountTransfer[] {
  return readTransferStore().transfers
}

export function listPendingIncomingTransfers(now = Date.now()): PendingIncomingTransfer[] {
  return readTransferStore().transfers.filter(
    (entry): entry is PendingIncomingTransfer =>
      entry.direction === 'inbound' &&
      entry.status === 'pendingApproval' &&
      (entry.expiresAt == null || entry.expiresAt > now),
  )
}

export function readAccountTransfer(transferId: string): PendingAccountTransfer | null {
  return readTransferStore().transfers.find((t) => t.transferId === transferId) ?? null
}

/**
 * Record an incoming transfer offer from another identity.
 * Always stores as `pendingApproval` — NEVER auto-imports or activates an account.
 * Duplicate offers for an already-decided transferId are rejected.
 */
export function recordIncomingTransferOffer(args: {
  transferId: string
  accountIndex: number
  accountName: string
  accountIdentityKey: string
  fromIdentityKey: string
  toIdentityKey: string
  assetSummary?: string
  expiresAt?: number
  now?: number
}): PendingIncomingTransfer {
  const store = readTransferStore()
  const existing = store.transfers.find((t) => t.transferId === args.transferId)
  if (existing) {
    if (existing.direction !== 'inbound') {
      throw new Error(`Transfer ${args.transferId} already exists as an outbound transfer.`)
    }
    if (isTerminalInboundTransfer(existing.status) || existing.status !== 'pendingApproval') {
      throw new Error(`Transfer ${args.transferId} has already been decided (${existing.status}).`)
    }
    return existing
  }
  const offer: PendingIncomingTransfer = {
    transferId: args.transferId,
    direction: 'inbound',
    accountIndex: args.accountIndex,
    accountName: args.accountName.trim().slice(0, 80) || `Wallet ${args.accountIndex}`,
    accountIdentityKey: args.accountIdentityKey.toLowerCase(),
    fromIdentityKey: args.fromIdentityKey.toLowerCase(),
    toIdentityKey: args.toIdentityKey.toLowerCase(),
    status: 'pendingApproval',
    assetSummary: args.assetSummary,
    createdAt: args.now ?? Date.now(),
    expiresAt: args.expiresAt,
  }
  writeTransferStore({ version: 1, transfers: [...store.transfers, offer] })
  return offer
}

/**
 * Record the user's explicit Accept or Decline decision on an incoming transfer.
 * Accepting moves status to `approved` (eligible for import); it does NOT
 * activate the account inside this module.
 */
export function decideIncomingTransfer(args: {
  transferId: string
  decision: 'accept' | 'decline'
  userConfirmed: true
  reason?: string
  now?: number
}): PendingIncomingTransfer {
  if (args.userConfirmed !== true) {
    throw new Error('Explicit user confirmation is required to decide an incoming transfer.')
  }
  const store = readTransferStore()
  const idx = store.transfers.findIndex(
    (t): t is PendingIncomingTransfer =>
      t.transferId === args.transferId && t.direction === 'inbound',
  )
  if (idx < 0) {
    throw new Error(`Incoming transfer ${args.transferId} not found.`)
  }
  const current = store.transfers[idx] as PendingIncomingTransfer
  const now = args.now ?? Date.now()
  if (current.status === 'pendingApproval' && current.expiresAt != null && current.expiresAt <= now) {
    const expired: PendingIncomingTransfer = {
      ...current,
      status: 'expired',
      decidedAt: now,
      decisionReason: 'Transfer offer expired.',
    }
    const transfers = store.transfers.map((t, i) => (i === idx ? expired : t))
    writeTransferStore({ version: 1, transfers })
    throw new Error('Transfer offer has expired.')
  }
  const result = transitionInboundTransfer(
    current.status,
    args.decision === 'accept'
      ? { type: 'APPROVE', userConfirmed: true }
      : { type: 'DECLINE' },
  )
  if (!result.ok) throw new Error(result.error)
  const updated: PendingIncomingTransfer = {
    ...current,
    status: result.status,
    decidedAt: now,
    decisionReason: args.reason,
  }
  const transfers = store.transfers.map((t, i) => (i === idx ? updated : t))
  writeTransferStore({ version: 1, transfers })
  return updated
}

export function upsertPendingOutgoingTransfer(entry: PendingOutgoingTransfer): PendingOutgoingTransfer {
  const store = readTransferStore()
  const idx = store.transfers.findIndex((t) => t.transferId === entry.transferId)
  const transfers = idx >= 0
    ? store.transfers.map((t, i) => (i === idx ? entry : t))
    : [...store.transfers, entry]
  writeTransferStore({ version: 1, transfers })
  return entry
}

export function clearPendingAccountTransfers(): void {
  durableRemoveItem(TRANSFERS_KEY)
}
