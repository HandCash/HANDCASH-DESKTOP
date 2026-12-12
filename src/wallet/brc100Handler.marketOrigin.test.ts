import type { WalletInterface } from '@bsv/sdk'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { handleBrc100Request } from './brc100Handler'
import type { WalletRuntime } from './walletRuntime'

vi.stubGlobal('window', {})

const permMocks = vi.hoisted(() => ({requestActionApproval: vi.fn(async () => 'deny' as const)}))

vi.mock('./permissions', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./permissions')>()),
  gateOriginAccess: vi.fn(async () => 'allow' as const),
  connectedAppChannel: () => null,
  requestActionApproval: permMocks.requestActionApproval,
}))

vi.mock('./walletRuntime', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./walletRuntime')>()),
  runtimeIsCurrent: () => true,
}))

function runtime(): WalletRuntime {
  return {
    runtimeId: 'market-origin-test',
    signal: new AbortController().signal,
    instance: { wallet: {} as WalletInterface, identityKey: '02'.padEnd(66, '1') },
  } as unknown as WalletRuntime
}

const callFrom = (method: string, host: string, body: Record<string, unknown> = {}) =>
  handleBrc100Request(
    {
      method: 'POST',
      path: `/${method}`,
      headers: { originator: host, origin: `https://${host}` },
      body: JSON.stringify(body),
      request_id: 42,
    },
    runtime(),
  )

describe('BRC-100 market listing methods from any origin', () => {
  beforeEach(() => {
    permMocks.requestActionApproval.mockReset()
    permMocks.requestActionApproval.mockResolvedValue('deny')
  })

  it.each([
    'createMarketListingAdvert',
    'createMarketPurchaseIntent',
    'purchaseMarketListing',
    'createCancelMarketListingAdvert',
  ])('reaches per-action confirmation for %s from a third-party origin instead of MARKET_ORIGIN_DENIED', async (method) => {
    const res = await callFrom(method, 'compliance-test.example', {
      outpoint: `${'ab'.repeat(32)}_0`,
      priceSats: 100,
    })
    expect(res.status).toBe(403)
    expect(JSON.parse(res.body)).toMatchObject({ code: 'ACTION_DENIED' })
    expect(permMocks.requestActionApproval).toHaveBeenCalledOnce()
    expect(permMocks.requestActionApproval).toHaveBeenCalledWith(
      'compliance-test.example',
      method,
      expect.anything(),
      expect.any(Function),
      42,
      undefined,
    )
  })

  it('allows read/status market methods from any connected origin without MARKET_ORIGIN_DENIED', async () => {
    const res = await callFrom('verifyMarketListingProvenance', 'compliance-test.example', {})
    const parsed = JSON.parse(res.body) as { code?: string }
    expect(parsed.code).not.toBe('MARKET_ORIGIN_DENIED')
    expect(permMocks.requestActionApproval).not.toHaveBeenCalled()
  })
})
