import type { WalletInterface } from '@bsv/sdk'
import { beforeEach, describe, expect, it, vi } from 'vitest'

const holding = vi.hoisted(() => ({
  refusal: null as string | null,
  activeRuntime: null as unknown,
  fetchCalls: 0,
}))

vi.stubGlobal('window', {})
vi.mock('./vaultAccountHolding', () => ({
  activeAccountSpendRefusal: () => holding.refusal,
}))
vi.mock('./walletRuntime', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./walletRuntime')>()),
  getWalletRuntime: () => holding.activeRuntime,
  runtimeIsCurrent: () => true,
}))
vi.mock('./permissions', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./permissions')>()),
  gateOriginAccess: vi.fn(async () => 'allow' as const),
  connectedAppChannel: () => null,
  requestActionApproval: vi.fn(async () => 'allow' as const),
}))

import { handleBrc100Request } from './brc100Handler'
import { pollInboundTipHints, acknowledgeMessageIds } from './messageTransport'
import { publishOwnSwapOffer, cancelOwnSwapOffer } from './swap/settleRunner'
import type { WalletRuntime } from './walletRuntime'

const KEY = `02${'c'.repeat(64)}`
const ROOT = '11'.repeat(32)

function makeRuntime(walletMethods: Partial<WalletInterface> = {}): WalletRuntime {
  const wallet = {
    createSignature: vi.fn(async () => ({ signature: [1, 2, 3] })),
    createHmac: vi.fn(async () => ({ hmac: [4, 5, 6] })),
    encrypt: vi.fn(async () => ({ ciphertext: [7, 8] })),
    decrypt: vi.fn(async () => ({ plaintext: [9, 10] })),
    acquireCertificate: vi.fn(async () => ({ serialNumber: 's1' })),
    relinquishOutput: vi.fn(async () => ({ relinquished: true })),
    abortAction: vi.fn(async () => ({ aborted: true })),
    ...walletMethods,
  } as unknown as WalletInterface
  return {
    runtimeId: 'rt-1',
    signal: new AbortController().signal,
    instance: {
      wallet,
      identityKey: KEY,
      rootKeyHex: ROOT,
      accountIndex: 0,
      chain: 'main',
    },
  } as unknown as WalletRuntime
}

describe('shared-wallet signing & background-ACK boundary', () => {
  beforeEach(() => {
    holding.refusal = 'This wallet is on another device'
    holding.activeRuntime = null
    holding.fetchCalls = 0
  })

  it.each([
    ['createHmac', { protocolID: [1, 'demo'], keyID: 'k1', data: [1] }],
    ['encrypt', { protocolID: [1, 'demo'], keyID: 'k1', plaintext: [1] }],
    ['decrypt', { protocolID: [1, 'demo'], keyID: 'k1', ciphertext: [1] }],
    ['acquireCertificate', { type: 't', certifier: KEY, acquisitionProtocol: 'direct', fields: {} }],
    ['relinquishOutput', { basket: 'default', output: `${'aa'.repeat(32)}.0` }],
    ['abortAction', { reference: 'ref-1' }],
  ])('refuses BRC-100 %s without signing when account is held elsewhere', async (method, body) => {
    const rt = makeRuntime()
    holding.activeRuntime = rt
    const res = await handleBrc100Request(
      {
        method: 'POST',
        path: `/${method}`,
        headers: { originator: 'app.example.com', origin: 'https://app.example.com' },
        body: JSON.stringify(body),
        request_id: 1,
      },
      rt,
    )
    expect(res.status).toBeGreaterThanOrEqual(400)
    const fn = (rt.instance.wallet as unknown as Record<string, ReturnType<typeof vi.fn>>)[method]
    expect(fn).not.toHaveBeenCalled()
  })

  it('refuses swap offer publish and cancel when account is held elsewhere', async () => {
    holding.activeRuntime = makeRuntime()
    await expect(
      publishOwnSwapOffer({
        give: 'bsv',
        get: 'ltc',
        giveAmount: 10_000n,
        getAmount: 10_000n,
        minGet: 1_000n,
        expiresAt: Date.now() + 60_000,
      }),
    ).rejects.toThrow('This wallet is on another device')
    await expect(cancelOwnSwapOffer('nonce-1')).rejects.toThrow('This wallet is on another device')
  })

  it('skips inbox poll and message ACK when the active account is held elsewhere', async () => {
    holding.activeRuntime = makeRuntime()
    const fetchSpy = vi.spyOn(globalThis, 'fetch').mockImplementation(async () => {
      holding.fetchCalls += 1
      return new Response('{}', { status: 200 })
    })
    try {
      const polled = await pollInboundTipHints({ rootKeyHex: ROOT })
      expect(polled).toEqual({ messages: 0, tipHints: 0, paymentTxids: [], paymentHints: [] })
      await acknowledgeMessageIds(['m1'], ROOT)
      expect(holding.fetchCalls).toBe(0)
    } finally {
      fetchSpy.mockRestore()
    }
  })
})
