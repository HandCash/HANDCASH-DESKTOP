import { describe, expect, it } from 'vitest'
import { allowEmptyLocalHistoryPull } from './historyEmptyGuard'
import { ACTION_BRC100_METHODS, brc100Contract } from '../contracts/brc100'

describe('swarm audit P0/P1 regressions', () => {
  it('allows empty-local BRC-39 pull on account-switch recompose but not refresh', () => {
    expect(allowEmptyLocalHistoryPull('account-switch')).toBe(true)
    expect(allowEmptyLocalHistoryPull('unlock')).toBe(true)
    expect(allowEmptyLocalHistoryPull('refresh')).toBe(false)
  })

  it('gates createHmac and abortAction as ACTION_BRC100_METHODS', () => {
    expect(ACTION_BRC100_METHODS).toContain('createHmac')
    expect(ACTION_BRC100_METHODS).toContain('abortAction')
    expect(brc100Contract.isActionMethod('createHmac')).toBe(true)
    expect(brc100Contract.isActionMethod('abortAction')).toBe(true)
  })
})
