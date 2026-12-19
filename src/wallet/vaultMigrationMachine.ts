/**
 * Pure statechart for:
 * 1. Vault root key rotation (`oldMaster` -> `newMaster`).
 * 2. Approval-gated account transfers (sending one wallet/account to another identity).
 *
 * Hard invariants:
 * - Zero I/O: all transitions are pure and deterministic.
 * - Cannot leave `targetBackedUp` until `newMaster` backup is confirmed.
 * - Cannot freeze accounts unless every account is held locally.
 * - Cannot promote until `auditing` confirms every sweep tx on chain.
 * - Incoming transferred accounts NEVER auto-activate: they always land in
 *   `pendingApproval` and only enter `approved` on explicit user confirmation.
 */

export type VaultRotationPhase =
  | 'idle'
  | 'preflight'
  | 'targetBackedUp'
  | 'frozen'
  | 'sweeping'
  | 'metadata'
  | 'identity'
  | 'auditing'
  | 'promoted'
  | 'aborted'

export type VaultRotationPauseReason =
  | 'funds'
  | 'stale-funding'
  | 'offline'
  | 'held-elsewhere'
  | 'user'
  | 'error'

export type VaultRotationState = Readonly<{
  phase: VaultRotationPhase
  pausedFrom: Exclude<VaultRotationPhase, 'idle' | 'promoted' | 'aborted'> | null
  pauseReason: VaultRotationPauseReason | null
  oldIdentityKey: string | null
  newIdentityKey: string | null
  targetBackedUp: boolean
  allAccountsHeldHere: boolean
  allSweepsConfirmed: boolean
  error?: string
}>

export type VaultRotationEvent =
  | { type: 'START_PREFLIGHT'; oldIdentityKey: string; newIdentityKey: string }
  | { type: 'SET_TARGET_BACKED_UP'; confirmed: boolean }
  | { type: 'FREEZE_ACCOUNTS'; allAccountsHeldHere: boolean }
  | { type: 'START_SWEEP' }
  | { type: 'COMPLETE_SWEEP' }
  | { type: 'COMPLETE_METADATA' }
  | { type: 'COMPLETE_IDENTITY' }
  | { type: 'CONFIRM_AUDIT'; allSweepsConfirmed: boolean }
  | { type: 'PROMOTE' }
  | { type: 'PAUSE'; reason: VaultRotationPauseReason; error?: string }
  | { type: 'RESUME' }
  | { type: 'ABORT'; reason?: string }

export type TransitionResult<T> =
  | { ok: true; state: T }
  | { ok: false; error: string }

const NON_TERMINAL_PAUSABLE = new Set<VaultRotationPhase>([
  'preflight',
  'targetBackedUp',
  'frozen',
  'sweeping',
  'metadata',
  'identity',
  'auditing',
])

export function initialVaultRotationState(): VaultRotationState {
  return {
    phase: 'idle',
    pausedFrom: null,
    pauseReason: null,
    oldIdentityKey: null,
    newIdentityKey: null,
    targetBackedUp: false,
    allAccountsHeldHere: false,
    allSweepsConfirmed: false,
  }
}

export function isVaultRotationPaused(state: VaultRotationState): boolean {
  return state.pausedFrom !== null
}

export function isVaultRotationTerminal(state: VaultRotationState): boolean {
  return state.phase === 'promoted' || state.phase === 'aborted'
}

export function canPromoteVaultRotation(state: VaultRotationState): boolean {
  return (
    state.phase === 'auditing' &&
    state.pausedFrom === null &&
    state.targetBackedUp &&
    state.allAccountsHeldHere &&
    state.allSweepsConfirmed &&
    Boolean(state.oldIdentityKey) &&
    Boolean(state.newIdentityKey)
  )
}

export function transitionVaultRotation(
  state: VaultRotationState,
  event: VaultRotationEvent,
): TransitionResult<VaultRotationState> {
  if (isVaultRotationTerminal(state)) {
    return { ok: false, error: `Vault rotation is already ${state.phase}.` }
  }

  if (event.type === 'ABORT') {
    return {
      ok: true,
      state: {
        ...state,
        phase: 'aborted',
        pausedFrom: null,
        pauseReason: null,
        error: event.reason,
      },
    }
  }

  if (event.type === 'PAUSE') {
    if (!NON_TERMINAL_PAUSABLE.has(state.phase)) {
      return { ok: false, error: `Cannot pause from phase "${state.phase}".` }
    }
    if (state.pausedFrom !== null) {
      return { ok: false, error: `Already paused at "${state.pausedFrom}".` }
    }
    return {
      ok: true,
      state: {
        ...state,
        pausedFrom: state.phase as VaultRotationState['pausedFrom'],
        pauseReason: event.reason,
        error: event.error,
      },
    }
  }

  if (event.type === 'RESUME') {
    if (state.pausedFrom === null) {
      return { ok: false, error: 'Vault rotation is not paused.' }
    }
    return {
      ok: true,
      state: {
        ...state,
        phase: state.pausedFrom,
        pausedFrom: null,
        pauseReason: null,
        error: undefined,
      },
    }
  }

  if (state.pausedFrom !== null) {
    return {
      ok: false,
      error: `Vault rotation is paused (${state.pauseReason ?? 'paused'}); resume before continuing.`,
    }
  }

  switch (event.type) {
    case 'START_PREFLIGHT': {
      if (state.phase !== 'idle') {
        return { ok: false, error: `Cannot start preflight from "${state.phase}".` }
      }
      const oldIk = event.oldIdentityKey.trim().toLowerCase()
      const newIk = event.newIdentityKey.trim().toLowerCase()
      if (!oldIk || !newIk) {
        return { ok: false, error: 'Both old and new vault identity keys are required.' }
      }
      if (oldIk === newIk) {
        return { ok: false, error: 'New vault identity key must differ from the old vault.' }
      }
      return {
        ok: true,
        state: {
          ...state,
          phase: 'preflight',
          oldIdentityKey: oldIk,
          newIdentityKey: newIk,
          targetBackedUp: false,
          allAccountsHeldHere: false,
          allSweepsConfirmed: false,
          error: undefined,
        },
      }
    }

    case 'SET_TARGET_BACKED_UP': {
      if (state.phase !== 'preflight' && state.phase !== 'targetBackedUp') {
        return { ok: false, error: `Cannot confirm target backup from "${state.phase}".` }
      }
      if (!event.confirmed) {
        return {
          ok: true,
          state: { ...state, phase: 'preflight', targetBackedUp: false },
        }
      }
      return {
        ok: true,
        state: { ...state, phase: 'targetBackedUp', targetBackedUp: true },
      }
    }

    case 'FREEZE_ACCOUNTS': {
      if (state.phase !== 'targetBackedUp') {
        return {
          ok: false,
          error: 'Confirm backup of the new vault before freezing accounts.',
        }
      }
      if (!state.targetBackedUp) {
        return { ok: false, error: 'New vault backup is not confirmed.' }
      }
      if (!event.allAccountsHeldHere) {
        return {
          ok: false,
          error: 'All accounts must be held on this device before freezing.',
        }
      }
      return {
        ok: true,
        state: { ...state, phase: 'frozen', allAccountsHeldHere: true },
      }
    }

    case 'START_SWEEP': {
      if (state.phase !== 'frozen') {
        return { ok: false, error: `Cannot start sweep from "${state.phase}".` }
      }
      return { ok: true, state: { ...state, phase: 'sweeping' } }
    }

    case 'COMPLETE_SWEEP': {
      if (state.phase !== 'sweeping') {
        return { ok: false, error: `Cannot complete sweep from "${state.phase}".` }
      }
      return { ok: true, state: { ...state, phase: 'metadata' } }
    }

    case 'COMPLETE_METADATA': {
      if (state.phase !== 'metadata') {
        return { ok: false, error: `Cannot complete metadata transform from "${state.phase}".` }
      }
      return { ok: true, state: { ...state, phase: 'identity' } }
    }

    case 'COMPLETE_IDENTITY': {
      if (state.phase !== 'identity') {
        return { ok: false, error: `Cannot complete identity step from "${state.phase}".` }
      }
      return { ok: true, state: { ...state, phase: 'auditing' } }
    }

    case 'CONFIRM_AUDIT': {
      if (state.phase !== 'auditing') {
        return { ok: false, error: `Cannot confirm audit from "${state.phase}".` }
      }
      if (!event.allSweepsConfirmed) {
        return {
          ok: false,
          error: 'Unconfirmed sweep transactions cannot advance audit to promoted.',
        }
      }
      return {
        ok: true,
        state: { ...state, allSweepsConfirmed: true },
      }
    }

    case 'PROMOTE': {
      if (!canPromoteVaultRotation(state)) {
        return {
          ok: false,
          error: 'Vault rotation cannot be promoted until backup, holding, and chain-confirmed audit pass.',
        }
      }
      return { ok: true, state: { ...state, phase: 'promoted', error: undefined } }
    }
  }
}

// ---------------------------------------------------------------------------
// Approval-gated account transfers
// ---------------------------------------------------------------------------

export type AccountTransferDirection = 'outbound' | 'inbound'

export type OutboundTransferStatus =
  | 'draft'
  | 'awaitingRecipient'
  | 'accepted'
  | 'transferring'
  | 'completed'
  | 'declined'
  | 'cancelled'
  | 'expired'

export type InboundTransferStatus =
  | 'pendingApproval'
  | 'approved'
  | 'importing'
  | 'active'
  | 'declined'
  | 'expired'

export type OutboundTransferEvent =
  | { type: 'SEND' }
  | { type: 'RECIPIENT_ACCEPTED' }
  | { type: 'RECIPIENT_DECLINED' }
  | { type: 'START_TRANSFER' }
  | { type: 'COMPLETE' }
  | { type: 'CANCEL' }
  | { type: 'EXPIRE' }

export type InboundTransferEvent =
  | { type: 'APPROVE'; userConfirmed: true }
  | { type: 'DECLINE' }
  | { type: 'START_IMPORT' }
  | { type: 'COMPLETE_IMPORT' }
  | { type: 'EXPIRE' }

const TERMINAL_OUTBOUND = new Set<OutboundTransferStatus>([
  'completed',
  'declined',
  'cancelled',
  'expired',
])

const TERMINAL_INBOUND = new Set<InboundTransferStatus>([
  'active',
  'declined',
  'expired',
])

export function isTerminalOutboundTransfer(status: OutboundTransferStatus): boolean {
  return TERMINAL_OUTBOUND.has(status)
}

export function isTerminalInboundTransfer(status: InboundTransferStatus): boolean {
  return TERMINAL_INBOUND.has(status)
}

/**
 * Hard gate: a received wallet/account may ONLY be activated/imported into the
 * recipient's active wallet list after explicit user approval.
 */
export function canActivateTransferredAccount(status: InboundTransferStatus): boolean {
  return status === 'approved'
}

export function transitionOutboundTransfer(
  status: OutboundTransferStatus,
  event: OutboundTransferEvent,
): { ok: true; status: OutboundTransferStatus } | { ok: false; error: string } {
  if (isTerminalOutboundTransfer(status)) {
    return { ok: false, error: `Outbound transfer is already ${status}.` }
  }
  switch (event.type) {
    case 'SEND':
      if (status !== 'draft') return { ok: false, error: `Cannot send from "${status}".` }
      return { ok: true, status: 'awaitingRecipient' }
    case 'RECIPIENT_ACCEPTED':
      if (status !== 'awaitingRecipient') {
        return { ok: false, error: `Cannot accept from "${status}".` }
      }
      return { ok: true, status: 'accepted' }
    case 'RECIPIENT_DECLINED':
      if (status !== 'awaitingRecipient') {
        return { ok: false, error: `Cannot decline from "${status}".` }
      }
      return { ok: true, status: 'declined' }
    case 'START_TRANSFER':
      if (status !== 'accepted') {
        return { ok: false, error: 'Recipient must accept before transfer starts.' }
      }
      return { ok: true, status: 'transferring' }
    case 'COMPLETE':
      if (status !== 'transferring') {
        return { ok: false, error: `Cannot complete from "${status}".` }
      }
      return { ok: true, status: 'completed' }
    case 'CANCEL':
      if (status !== 'draft' && status !== 'awaitingRecipient' && status !== 'accepted') {
        return { ok: false, error: `Cannot cancel transfer once "${status}".` }
      }
      return { ok: true, status: 'cancelled' }
    case 'EXPIRE':
      if (status !== 'awaitingRecipient') {
        return { ok: false, error: `Cannot expire transfer from "${status}".` }
      }
      return { ok: true, status: 'expired' }
  }
}

export function transitionInboundTransfer(
  status: InboundTransferStatus,
  event: InboundTransferEvent,
): { ok: true; status: InboundTransferStatus } | { ok: false; error: string } {
  if (isTerminalInboundTransfer(status)) {
    return { ok: false, error: `Incoming transfer is already ${status}.` }
  }
  switch (event.type) {
    case 'APPROVE':
      if (status !== 'pendingApproval') {
        return { ok: false, error: `Cannot approve incoming transfer from "${status}".` }
      }
      if (event.userConfirmed !== true) {
        return { ok: false, error: 'Explicit user confirmation is required to accept a transferred wallet.' }
      }
      return { ok: true, status: 'approved' }
    case 'DECLINE':
      if (status !== 'pendingApproval') {
        return { ok: false, error: `Cannot decline incoming transfer from "${status}".` }
      }
      return { ok: true, status: 'declined' }
    case 'START_IMPORT':
      if (!canActivateTransferredAccount(status)) {
        return {
          ok: false,
          error: 'Incoming transferred wallet must be explicitly approved before importing.',
        }
      }
      return { ok: true, status: 'importing' }
    case 'COMPLETE_IMPORT':
      if (status !== 'importing') {
        return { ok: false, error: `Cannot complete import from "${status}".` }
      }
      return { ok: true, status: 'active' }
    case 'EXPIRE':
      if (status !== 'pendingApproval') {
        return { ok: false, error: `Cannot expire incoming transfer from "${status}".` }
      }
      return { ok: true, status: 'expired' }
  }
}
