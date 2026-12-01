import { beforeEach, describe, expect, it, vi } from 'vitest'
import { handleBrc100Request } from './brc100Handler'
import { resetAccountLocalKeyScopeForTests } from './accountLocalKeys'

vi.stubGlobal('window', {})

beforeEach(() => {
  // A locked wallet has no account bound, so account storage is unreadable.
  resetAccountLocalKeyScopeForTests()
})

const call = (method: string) =>
  handleBrc100Request(
    {
      method: 'POST',
      path: `/${method}`,
      headers: { originator: 'deposit.example.com', origin: 'https://deposit.example.com' },
      body: '{}',
      request_id: 1,
    },
    null,
  )

describe('BRC-100 bridge while locked', () => {
  it('answers BRC-100 discovery probes while locked without requiring Origin', async () => {
    const ver = await handleBrc100Request(
      { method: 'POST', path: '/getVersion', headers: {}, body: '{}', request_id: 1 },
      null,
    )
    expect(ver.status).toBe(200)
    const verBody = JSON.parse(ver.body) as { version: string }
    expect(typeof verBody.version).toBe('string')
    expect(Buffer.byteLength(verBody.version, 'utf8')).toBeGreaterThanOrEqual(7)
    expect(Buffer.byteLength(verBody.version, 'utf8')).toBeLessThanOrEqual(30)

    const net = await handleBrc100Request(
      { method: 'POST', path: '/getNetwork', headers: {}, body: '{}', request_id: 2 },
      null,
    )
    expect(net.status).toBe(200)
    expect(['mainnet', 'testnet']).toContain(JSON.parse(net.body).network)

    const auth = await call('isAuthenticated')
    expect(auth.status).toBe(200)
    expect(JSON.parse(auth.body)).toEqual({ authenticated: false })
  })

  it.each(['listLtcDeposits', 'getLtcDepositAddress', 'listOutputs', 'createAction', 'waitForAuthentication'])(
    '%s answers WALLET_LOCKED instead of reading account storage',
    async (method) => {
      const res = await call(method)
      expect(res.status).toBe(503)
      expect(JSON.parse(res.body)).toMatchObject({ code: 'WALLET_LOCKED' })
    },
  )
})
