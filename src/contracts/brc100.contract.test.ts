import { describe, expect, it } from 'vitest'
import {
  ACTION_BRC100_METHODS,
  APP_IDENTITY_MODES,
  MIGRATION_BRC100_METHODS,
  ORIGIN_ISOLATED_READ_METHODS,
  WALLET_INTERNAL_BASKETS,
  WALLET_INTERNAL_SPECOP_IDS,
  WALLET_READ_BRC100_METHODS,
  brc100Contract,
} from './brc100'
import {
  cancelPendingPermissions,
  requestActionApproval,
  resolvePermission,
  subscribePermissionRequests,
  type PendingPrompt,
} from '../wallet/permissions'

describe('frozen BRC-100 contract', () => {
  it('classifies every declared action and migration method', () => {
    for (const method of ACTION_BRC100_METHODS) {
      expect(brc100Contract.isActionMethod(method)).toBe(true)
    }
    for (const method of MIGRATION_BRC100_METHODS) {
      expect(brc100Contract.isMigrationMethod(method)).toBe(true)
    }
  })

  it('never lets one approval stand for another payment, even an identical one', async () => {
    cancelPendingPermissions()
    let current: PendingPrompt | null = null
    const unsubscribe = subscribePermissionRequests((next) => {
      current = next
    })
    try {
      const args = { description: 'pay', outputs: [{ satoshis: 1000, lockingScript: '51' }] }
      const first = requestActionApproval('synthetic-app.invalid', 'createAction', args)
      const second = requestActionApproval('synthetic-app.invalid', 'createAction', args)

      const firstPrompt = current as PendingPrompt | null
      if (!firstPrompt || firstPrompt.kind !== 'action') throw new Error('missing first prompt')
      expect(resolvePermission(firstPrompt.id, 'allow')).toBe(true)
      await expect(first).resolves.toBe('allow')

      const secondPrompt = current as PendingPrompt | null
      if (!secondPrompt || secondPrompt.kind !== 'action') throw new Error('missing second prompt')
      expect(secondPrompt.id).not.toBe(firstPrompt.id)
      expect(resolvePermission(secondPrompt.id, 'deny')).toBe(true)
      await expect(second).resolves.toBe('deny')
    } finally {
      unsubscribe()
      cancelPendingPermissions()
    }
  })

  it('does not make unknown methods public by default', () => {
    expect(brc100Contract.isPublicMethod('futureMethod')).toBe(false)
    expect(brc100Contract.isActionMethod('futureMethod')).toBe(false)
    expect(brc100Contract.isMigrationMethod('futureMethod')).toBe(false)
    expect(brc100Contract.isWalletReadMethod('futureMethod')).toBe(false)
  })

  it('classifies wallet read methods, app identity modes, and reserved internal baskets/specOps', () => {
    for (const method of WALLET_READ_BRC100_METHODS) {
      expect(brc100Contract.isWalletReadMethod(method)).toBe(true)
    }
    for (const method of ORIGIN_ISOLATED_READ_METHODS) {
      expect(brc100Contract.isOriginIsolatedReadMethod(method)).toBe(true)
    }
    expect(brc100Contract.isBalanceReadMethod('getBalance')).toBe(true)
    expect(brc100Contract.isIdentityReadMethod('getPublicKey')).toBe(true)
    for (const mode of APP_IDENTITY_MODES) {
      expect(brc100Contract.isAppIdentityMode(mode)).toBe(true)
    }
    expect(brc100Contract.isAppIdentityMode('other')).toBe(false)
    for (const specOp of WALLET_INTERNAL_SPECOP_IDS) {
      expect(brc100Contract.isInternalSpecOp(specOp)).toBe(true)
      expect(brc100Contract.isReservedInternalBasket(specOp)).toBe(true)
    }
    for (const basket of WALLET_INTERNAL_BASKETS) {
      expect(brc100Contract.isReservedInternalBasket(basket)).toBe(true)
    }
    expect(brc100Contract.isReservedInternalBasket('admin-secret')).toBe(true)
    expect(brc100Contract.isReservedInternalBasket('game tokens')).toBe(false)
  })
})
