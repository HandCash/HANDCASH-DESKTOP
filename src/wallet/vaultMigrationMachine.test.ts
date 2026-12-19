import { describe, expect, it } from 'vitest'
import {
  canActivateTransferredAccount,
  canPromoteVaultRotation,
  initialVaultRotationState,
  isVaultRotationPaused,
  isVaultRotationTerminal,
  transitionInboundTransfer,
  transitionOutboundTransfer,
  transitionVaultRotation,
  type VaultRotationState,
} from './vaultMigrationMachine'

function run(state: VaultRotationState, event: Parameters<typeof transitionVaultRotation>[1]): VaultRotationState {
  const result = transitionVaultRotation(state, event)
  if (!result.ok) throw new Error(result.error)
  return result.state
}

describe('vaultMigrationMachine — vault root key rotation', () => {
  const oldIk = '02' + 'aa'.repeat(32)
  const newIk = '03' + 'bb'.repeat(32)

  it('walks the full happy path to promoted', () => {
    let s = initialVaultRotationState()
    s = run(s, { type: 'START_PREFLIGHT', oldIdentityKey: oldIk, newIdentityKey: newIk })
    expect(s.phase).toBe('preflight')
    s = run(s, { type: 'SET_TARGET_BACKED_UP', confirmed: true })
    expect(s.phase).toBe('targetBackedUp')
    s = run(s, { type: 'FREEZE_ACCOUNTS', allAccountsHeldHere: true })
    expect(s.phase).toBe('frozen')
    s = run(s, { type: 'START_SWEEP' })
    expect(s.phase).toBe('sweeping')
    s = run(s, { type: 'COMPLETE_SWEEP' })
    expect(s.phase).toBe('metadata')
    s = run(s, { type: 'COMPLETE_METADATA' })
    expect(s.phase).toBe('identity')
    s = run(s, { type: 'COMPLETE_IDENTITY' })
    expect(s.phase).toBe('auditing')
    expect(canPromoteVaultRotation(s)).toBe(false)
    s = run(s, { type: 'CONFIRM_AUDIT', allSweepsConfirmed: true })
    expect(canPromoteVaultRotation(s)).toBe(true)
    s = run(s, { type: 'PROMOTE' })
    expect(s.phase).toBe('promoted')
    expect(isVaultRotationTerminal(s)).toBe(true)
  })

  it('rejects leaving preflight/targetBackedUp without backup confirmation', () => {
    let s = initialVaultRotationState()
    s = run(s, { type: 'START_PREFLIGHT', oldIdentityKey: oldIk, newIdentityKey: newIk })
    expect(transitionVaultRotation(s, { type: 'FREEZE_ACCOUNTS', allAccountsHeldHere: true }).ok).toBe(false)
    s = run(s, { type: 'SET_TARGET_BACKED_UP', confirmed: false })
    expect(s.phase).toBe('preflight')
    expect(s.targetBackedUp).toBe(false)
  })

  it('rejects freezing when any account is held elsewhere', () => {
    let s = initialVaultRotationState()
    s = run(s, { type: 'START_PREFLIGHT', oldIdentityKey: oldIk, newIdentityKey: newIk })
    s = run(s, { type: 'SET_TARGET_BACKED_UP', confirmed: true })
    expect(transitionVaultRotation(s, { type: 'FREEZE_ACCOUNTS', allAccountsHeldHere: false }).ok).toBe(false)
  })

  it('rejects promoting with unconfirmed sweep transactions', () => {
    let s = initialVaultRotationState()
    s = run(s, { type: 'START_PREFLIGHT', oldIdentityKey: oldIk, newIdentityKey: newIk })
    s = run(s, { type: 'SET_TARGET_BACKED_UP', confirmed: true })
    s = run(s, { type: 'FREEZE_ACCOUNTS', allAccountsHeldHere: true })
    s = run(s, { type: 'START_SWEEP' })
    s = run(s, { type: 'COMPLETE_SWEEP' })
    s = run(s, { type: 'COMPLETE_METADATA' })
    s = run(s, { type: 'COMPLETE_IDENTITY' })
    expect(transitionVaultRotation(s, { type: 'CONFIRM_AUDIT', allSweepsConfirmed: false }).ok).toBe(false)
    expect(transitionVaultRotation(s, { type: 'PROMOTE' }).ok).toBe(false)
  })

  it('supports pause/resume and rejects advances while paused', () => {
    let s = initialVaultRotationState()
    s = run(s, { type: 'START_PREFLIGHT', oldIdentityKey: oldIk, newIdentityKey: newIk })
    s = run(s, { type: 'SET_TARGET_BACKED_UP', confirmed: true })
    s = run(s, { type: 'FREEZE_ACCOUNTS', allAccountsHeldHere: true })
    s = run(s, { type: 'START_SWEEP' })
    s = run(s, { type: 'PAUSE', reason: 'funds', error: 'Need 1200 sats for fees' })
    expect(isVaultRotationPaused(s)).toBe(true)
    expect(transitionVaultRotation(s, { type: 'COMPLETE_SWEEP' }).ok).toBe(false)
    s = run(s, { type: 'RESUME' })
    expect(isVaultRotationPaused(s)).toBe(false)
    expect(s.phase).toBe('sweeping')
    s = run(s, { type: 'COMPLETE_SWEEP' })
    expect(s.phase).toBe('metadata')
  })

  it('allows abort before promotion and blocks transitions afterwards', () => {
    let s = initialVaultRotationState()
    s = run(s, { type: 'START_PREFLIGHT', oldIdentityKey: oldIk, newIdentityKey: newIk })
    s = run(s, { type: 'ABORT', reason: 'User cancelled' })
    expect(s.phase).toBe('aborted')
    expect(transitionVaultRotation(s, { type: 'SET_TARGET_BACKED_UP', confirmed: true }).ok).toBe(false)
  })

  it('rejects identical old and new vault identity keys', () => {
    const s = initialVaultRotationState()
    expect(
      transitionVaultRotation(s, { type: 'START_PREFLIGHT', oldIdentityKey: oldIk, newIdentityKey: oldIk }).ok,
    ).toBe(false)
  })
})

describe('vaultMigrationMachine — approval-gated account transfers', () => {
  it('blocks importing a transferred account before explicit approval', () => {
    expect(canActivateTransferredAccount('pendingApproval')).toBe(false)
    expect(transitionInboundTransfer('pendingApproval', { type: 'START_IMPORT' }).ok).toBe(false)
    expect(transitionInboundTransfer('pendingApproval', { type: 'COMPLETE_IMPORT' }).ok).toBe(false)
  })

  it('allows inbound transfer activation only after explicit user confirmation', () => {
    const approved = transitionInboundTransfer('pendingApproval', { type: 'APPROVE', userConfirmed: true })
    expect(approved).toEqual({ ok: true, status: 'approved' })
    expect(canActivateTransferredAccount('approved')).toBe(true)
    const importing = transitionInboundTransfer('approved', { type: 'START_IMPORT' })
    expect(importing).toEqual({ ok: true, status: 'importing' })
    const active = transitionInboundTransfer('importing', { type: 'COMPLETE_IMPORT' })
    expect(active).toEqual({ ok: true, status: 'active' })
    expect(transitionInboundTransfer('active', { type: 'DECLINE' }).ok).toBe(false)
  })

  it('treats decline and expire as terminal inbound outcomes', () => {
    const declined = transitionInboundTransfer('pendingApproval', { type: 'DECLINE' })
    expect(declined).toEqual({ ok: true, status: 'declined' })
    expect(transitionInboundTransfer('declined', { type: 'APPROVE', userConfirmed: true }).ok).toBe(false)

    const expired = transitionInboundTransfer('pendingApproval', { type: 'EXPIRE' })
    expect(expired).toEqual({ ok: true, status: 'expired' })
    expect(transitionInboundTransfer('expired', { type: 'APPROVE', userConfirmed: true }).ok).toBe(false)
  })

  it('enforces outbound recipient acceptance before transferring', () => {
    expect(transitionOutboundTransfer('awaitingRecipient', { type: 'START_TRANSFER' }).ok).toBe(false)
    expect(transitionOutboundTransfer('draft', { type: 'SEND' })).toEqual({
      ok: true,
      status: 'awaitingRecipient',
    })
    expect(transitionOutboundTransfer('awaitingRecipient', { type: 'RECIPIENT_ACCEPTED' })).toEqual({
      ok: true,
      status: 'accepted',
    })
    expect(transitionOutboundTransfer('accepted', { type: 'START_TRANSFER' })).toEqual({
      ok: true,
      status: 'transferring',
    })
    expect(transitionOutboundTransfer('transferring', { type: 'COMPLETE' })).toEqual({
      ok: true,
      status: 'completed',
    })
  })
})
