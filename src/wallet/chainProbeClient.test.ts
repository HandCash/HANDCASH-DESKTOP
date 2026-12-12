import { Beef, MerklePath, Transaction } from '@bsv/sdk'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

const mockGetActiveWallet = vi.fn()
const mockGetLocalBeefForTxid = vi.fn()
const mockPeekLocalBlockHeader = vi.fn()
const mockFetchBlockHeaderForHeight = vi.fn()

vi.mock('./walletRuntime', () => ({
  getWalletRuntime: () => {
    const instance = mockGetActiveWallet()
    return instance ? { instance } : null
  },
}))
vi.mock('./beefCache', () => ({
  getLocalBeefForTxid: (...args: unknown[]) => mockGetLocalBeefForTxid(...args),
}))
vi.mock('./blockHeaders', () => ({
  peekLocalBlockHeader: (...args: unknown[]) => mockPeekLocalBlockHeader(...args),
  fetchBlockHeaderForHeight: (...args: unknown[]) => mockFetchBlockHeaderForHeight(...args),
}))

import {
  cloudAddressUnspent,
  cloudSpentStatus,
  cloudTxExists,
  isTxLocallyHeaderProven,
  resetChainProbeClientForTests,
  txExistsLocalFirst,
} from './chainProbeClient'

function buildProvenBeef(height: number): { txid: string; beef: Beef; merkleRoot: string } {
  const tx = new Transaction()
  const txid = tx.id('hex')
  const sibling = 'cd'.repeat(32)
  const merklePath = new MerklePath(height, [
    [
      { offset: 0, hash: sibling },
      { offset: 1, hash: txid, txid: true },
    ],
  ])
  tx.merklePath = merklePath
  const beef = new Beef()
  beef.mergeTransaction(tx)
  return { txid, beef, merkleRoot: merklePath.computeRoot(txid) }
}

describe('chainProbeClient local BEEF + header-only SPV short-circuit & deduplication', () => {
  let fetchSpy: ReturnType<typeof vi.fn>

  beforeEach(() => {
    resetChainProbeClientForTests()
    mockGetActiveWallet.mockReset()
    mockGetLocalBeefForTxid.mockReset()
    mockPeekLocalBlockHeader.mockReset()
    mockFetchBlockHeaderForHeight.mockReset()
    fetchSpy = vi.fn()
    vi.stubGlobal('fetch', fetchSpy)
    mockGetActiveWallet.mockReturnValue({ chain: 'main', identityKey: '02aa' })
  })

  afterEach(() => {
    vi.unstubAllGlobals()
    vi.restoreAllMocks()
  })

  it('short-circuits cloudTxExists and txExistsLocalFirst with zero external probes when local BEEF + local header prove inclusion', async () => {
    const { txid, beef, merkleRoot } = buildProvenBeef(850_000)
    mockGetLocalBeefForTxid.mockResolvedValue(beef)
    mockPeekLocalBlockHeader.mockReturnValue({ height: 850_000, merkleRoot })

    expect(await isTxLocallyHeaderProven(txid, 'main')).toBe(true)
    expect(await cloudTxExists(txid, 'main')).toBe(true)

    const fallback = vi.fn(async () => false)
    expect(await txExistsLocalFirst(txid, 'main', fallback)).toBe(true)

    expect(fetchSpy).not.toHaveBeenCalled()
    expect(fallback).not.toHaveBeenCalled()
    expect(mockFetchBlockHeaderForHeight).not.toHaveBeenCalled()
  })

  it('does not short-circuit when local header merkleRoot mismatches the BEEF proof', async () => {
    const { txid, beef } = buildProvenBeef(850_000)
    mockGetLocalBeefForTxid.mockResolvedValue(beef)
    mockPeekLocalBlockHeader.mockReturnValue({ height: 850_000, merkleRoot: '00'.repeat(32) })

    expect(await isTxLocallyHeaderProven(txid, 'main')).toBe(false)
    const fallback = vi.fn(async () => true)
    expect(await txExistsLocalFirst(txid, 'main', fallback)).toBe(true)
    expect(fallback).toHaveBeenCalledTimes(1)
  })

  it('coalesces concurrent duplicate probes for txid, outpoint, and address', async () => {
    const txid = 'ab'.repeat(32)
    mockGetLocalBeefForTxid.mockResolvedValue(null)
    fetchSpy.mockImplementation(async (url: string) => {
      if (url.includes('/exists')) return new Response(JSON.stringify({ exists: true }), { status: 200 })
      if (url.includes('/spent/')) return new Response(JSON.stringify({ status: 'unspent' }), { status: 200 })
      return new Response(JSON.stringify({ utxos: [], sats: 0 }), { status: 200 })
    })

    const [e1, e2] = await Promise.all([cloudTxExists(txid, 'main'), cloudTxExists(txid, 'main')])
    expect([e1, e2]).toEqual([true, true])

    const [s1, s2] = await Promise.all([cloudSpentStatus(txid, 0, 'main'), cloudSpentStatus(txid, 0, 'main')])
    expect([s1, s2]).toEqual(['unspent', 'unspent'])

    const [a1, a2] = await Promise.all([
      cloudAddressUnspent('1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa', 'main'),
      cloudAddressUnspent('1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa', 'main'),
    ])
    expect(a1?.sats).toBe(0)
    expect(a2?.sats).toBe(0)

    // Exactly 1 external fetch per distinct resource (3 total, not 6).
    expect(fetchSpy).toHaveBeenCalledTimes(3)
  })
})
