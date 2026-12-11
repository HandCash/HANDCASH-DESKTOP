import { beforeEach, describe, expect, it, vi } from 'vitest'
import { handleBrc100Request } from './brc100Handler'
import { parseBrc263Version } from './brc263Version'
import { resetAccountLocalKeyScopeForTests } from './accountLocalKeys'
import type { FetchedBlockHeader } from './blockHeaders'

const { currentHeightMock, fetchBlockHeaderMock } = vi.hoisted(() => ({
  currentHeightMock: vi.fn<() => Promise<number>>(),
  fetchBlockHeaderMock: vi.fn<(chain: string, height: number) => Promise<FetchedBlockHeader | undefined>>(),
}))

vi.mock('./chainTrackerFallback', () => ({
  createFallbackChainTracker: () => ({
    currentHeight: currentHeightMock,
    isValidRootForHeight: vi.fn(),
  }),
}))

vi.mock('./blockHeaders', () => ({
  fetchBlockHeaderForHeight: fetchBlockHeaderMock,
}))

vi.stubGlobal('window', {})

beforeEach(() => {
  // A locked wallet has no account bound, so account storage is unreadable.
  resetAccountLocalKeyScopeForTests()
  currentHeightMock.mockReset()
  fetchBlockHeaderMock.mockReset()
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
    const parsedVer = parseBrc263Version(verBody.version)
    expect(parsedVer).not.toBeNull()
    expect(parsedVer && !parsedVer.legacy ? parsedVer.vendor : null).toBe('handcash')
    expect(parsedVer && !parsedVer.legacy ? [...parsedVer.registeredFlags] : null).toEqual([])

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

  it('serves public getHeight and getHeaderForHeight while locked without requiring Origin', async () => {
    currentHeightMock.mockResolvedValueOnce(961050)
    const heightRes = await handleBrc100Request(
      { method: 'POST', path: '/getHeight', headers: {}, body: '{}', request_id: 3 },
      null,
    )
    expect(heightRes.status).toBe(200)
    expect(JSON.parse(heightRes.body)).toEqual({ height: 961050 })

    fetchBlockHeaderMock.mockResolvedValueOnce({
      height: 961050,
      hash: '00'.repeat(32),
      version: 0x20000000,
      previousHash: '11'.repeat(32),
      merkleRoot: '22'.repeat(32),
      time: 1700000000,
      bits: 0x182a891d,
      nonce: 42,
    })
    const headerRes = await handleBrc100Request(
      { method: 'POST', path: '/getHeaderForHeight', headers: {}, body: JSON.stringify({ height: 961050 }), request_id: 4 },
      null,
    )
    expect(headerRes.status).toBe(200)
    const parsed = JSON.parse(headerRes.body) as { header: string }
    expect(parsed.header).toMatch(/^[0-9a-f]{160}$/)

    const badHeight = await handleBrc100Request(
      { method: 'POST', path: '/getHeaderForHeight', headers: {}, body: JSON.stringify({ height: -1 }), request_id: 5 },
      null,
    )
    expect(badHeight.status).toBe(400)
    expect(JSON.parse(badHeight.body)).toMatchObject({ code: 'BAD_REQUEST' })

    currentHeightMock.mockRejectedValueOnce(new Error('offline'))
    const heightDown = await handleBrc100Request(
      { method: 'POST', path: '/getHeight', headers: {}, body: '{}', request_id: 6 },
      null,
    )
    expect(heightDown.status).toBe(503)
    expect(JSON.parse(heightDown.body)).toMatchObject({ code: 'CHAIN_UNAVAILABLE' })

    fetchBlockHeaderMock.mockResolvedValueOnce(undefined)
    const headerDown = await handleBrc100Request(
      { method: 'POST', path: '/getHeaderForHeight', headers: {}, body: JSON.stringify({ height: 961050 }), request_id: 7 },
      null,
    )
    expect(headerDown.status).toBe(503)
    expect(JSON.parse(headerDown.body)).toMatchObject({ code: 'CHAIN_UNAVAILABLE' })
  })

  it('rejects malformed JSON request bodies with 400 BAD_REQUEST instead of swallowing them', async () => {
    const lockedMalformed = await handleBrc100Request(
      {
        method: 'POST',
        path: '/getHeaderForHeight',
        headers: {},
        body: '{not-valid-json',
        request_id: 8,
      },
      null,
    )
    expect(lockedMalformed.status).toBe(400)
    expect(JSON.parse(lockedMalformed.body)).toMatchObject({
      status: 'error',
      code: 'BAD_REQUEST',
    })

    const actionMalformed = await handleBrc100Request(
      {
        method: 'POST',
        path: '/createAction',
        headers: { originator: 'deposit.example.com', origin: 'https://deposit.example.com' },
        body: '{description:',
        request_id: 9,
      },
      null,
    )
    expect(actionMalformed.status).toBe(400)
    expect(JSON.parse(actionMalformed.body)).toMatchObject({
      status: 'error',
      code: 'BAD_REQUEST',
    })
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
