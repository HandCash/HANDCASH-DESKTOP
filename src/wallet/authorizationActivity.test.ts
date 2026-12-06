import { beforeEach, describe, expect, it, vi } from 'vitest'

const recordedEvents: Array<{ origin?: string; method: string; note: string; txid?: string }> = []

vi.mock('./appActivity', () => ({
  recordWalletEvent: (evt: { origin?: string; method: string; note: string; txid?: string }) => {
    recordedEvents.push(evt)
  },
  recordAppActivity: vi.fn(),
  extractSatsFromArgs: () => 0,
  extractInternalizedSats: () => 0,
  WALLET_ACTIVITY_ORIGIN: 'handcash',
}))

import {
  allowOrigin,
  clearPermissionSession,
  requestActionApproval,
  resolvePermission,
  subscribePermissionRequests,
  type PendingPermission,
} from './permissions'

describe('authorization Activity logging (TS parity)', () => {
  beforeEach(() => {
    recordedEvents.length = 0
    clearPermissionSession()
    if (typeof localStorage !== 'undefined') localStorage.clear()
  })

  it('logs createMarketPurchaseIntent approval in Activity', async () => {
    let current: PendingPermission | null = null
    const unsub = subscribePermissionRequests((req) => {
      current = req
    })
    try {
      const pending = requestActionApproval(
        'https://market.handcash.io',
        'createMarketPurchaseIntent',
        { listing: { name: 'Rare Fox', priceSats: 5000 } },
      )
      expect(current).not.toBeNull()
      expect(resolvePermission(current!.id, 'allow')).toBe(true)
      await expect(pending).resolves.toBe('allow')
      await vi.waitFor(() => {
        expect(recordedEvents.some((e) => e.method === 'approve' && e.origin === 'market.handcash.io')).toBe(true)
      })
    } finally {
      unsub()
    }
  })

  it('logs auto-approved proveCertificate after connect and on session reuse', async () => {
    allowOrigin('https://proof-app.example')
    await expect(
      requestActionApproval('https://proof-app.example', 'proveCertificate', {
        fieldsToReveal: ['handle'],
      }),
    ).resolves.toBe('allow')
    await expect(
      requestActionApproval('https://proof-app.example', 'proveCertificate', {
        fieldsToReveal: ['handle'],
      }),
    ).resolves.toBe('allow')
    await vi.waitFor(() => {
      const proofEvents = recordedEvents.filter(
        (e) => e.method === 'proveCertificate' && e.origin === 'proof-app.example',
      )
      expect(proofEvents.length).toBe(2)
    })
  })
})
