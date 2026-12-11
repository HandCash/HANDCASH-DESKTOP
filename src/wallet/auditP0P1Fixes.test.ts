import { PrivateKey } from '@bsv/sdk'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { fetchBlockHeaderForHeight, __resetBlockHeaderCacheForTests } from './blockHeaders'
import { bntInputOf, handleBrc100Request } from './brc100Handler'
import { handleDevicePeerRequest } from './devicePeerHandler'
import { autoPushHistoryBackupIfConfigured } from './deviceSync'
import { fetchRemoteBrc39Bytes, fetchRemoteBrc39Meta, uploadBrc39Backup } from './historyBackup'
import { signedIdentityFetch } from './identityRequestAuth'
import { scanAddressForUtxos } from './legacyScan'
import { shipAppLogs } from './logShip'
import { marketFeePayToAddress } from './marketListing'
import { deriveMarketFeeAddress } from './marketOverlayProtocol'
import { isNetworkDisabled, setNetworkDisabled } from './networkPrefs'
import { MARKET_FEE_BASIS_POINTS, MARKET_FEE_IDENTITY_KEY, MARKET_FEE_PAY_TO_ADDRESS } from './walletConfig'

const durableStore = new Map<string, string>()
vi.mock('./durableStorage', () => ({
  durableGetItem: (key: string) => durableStore.get(key) ?? null,
  durableSetItem: (key: string, value: string) => {
    durableStore.set(key, value)
    return true
  },
  durableRemoveItem: (key: string) => {
    durableStore.delete(key)
    return true
  },
}))

beforeEach(() => {
  durableStore.clear()
  __resetBlockHeaderCacheForTests()
  setNetworkDisabled(false)
})

afterEach(() => {
  setNetworkDisabled(false)
  vi.unstubAllGlobals()
})

describe('per-settlement BRC-29 market fee derivation', () => {
  it('derives distinct non-static BRC-29 fee addresses per listing nonce', () => {
    const nonceA = 'aa'.repeat(16)
    const nonceB = 'bb'.repeat(16)
    const feeA = deriveMarketFeeAddress(MARKET_FEE_IDENTITY_KEY, nonceA)
    const feeB = deriveMarketFeeAddress(MARKET_FEE_IDENTITY_KEY, nonceB)

    expect(feeA).not.toBe(MARKET_FEE_PAY_TO_ADDRESS)
    expect(feeB).not.toBe(MARKET_FEE_PAY_TO_ADDRESS)
    expect(feeA).not.toBe(feeB)
    // Matches BRC-CLOUD src/brc29.js deriveMarketFeeOutput and Rust derive_market_fee_address.
    expect(
      deriveMarketFeeAddress(MARKET_FEE_IDENTITY_KEY, '0123456789abcdeffedcba9876543210'),
    ).toBe('1EpwBuYiywJYGXNRWfdbRtLLkjL38CJfxE')

    expect(
      marketFeePayToAddress({
        feeIdentityKey: MARKET_FEE_IDENTITY_KEY,
        feeBasisPoints: MARKET_FEE_BASIS_POINTS,
        nonce: nonceA,
        feePayTo: feeA,
      }),
    ).toBe(feeA)

    // Legacy v1 listing explicitly committing static address remains accepted.
    expect(
      marketFeePayToAddress({
        feeIdentityKey: MARKET_FEE_IDENTITY_KEY,
        feeBasisPoints: MARKET_FEE_BASIS_POINTS,
        nonce: nonceA,
        feePayTo: MARKET_FEE_PAY_TO_ADDRESS,
      }),
    ).toBe(MARKET_FEE_PAY_TO_ADDRESS)

    // Mismatched third-party feePayTo is rejected.
    expect(() =>
      marketFeePayToAddress({
        feeIdentityKey: MARKET_FEE_IDENTITY_KEY,
        feeBasisPoints: MARKET_FEE_BASIS_POINTS,
        nonce: nonceA,
        feePayTo: feeB,
      }),
    ).toThrow(/fee address/i)
  })
})

describe('isNetworkDisabled() egress enforcement', () => {
  it('blocks BRC-100 bridge, device peer, header fetch, address scan, signed fetch, history backup, and log ship', async () => {
    const fetchMock = vi.fn()
    vi.stubGlobal('fetch', fetchMock)
    setNetworkDisabled(true)
    expect(isNetworkDisabled()).toBe(true)

    const brcRes = await handleBrc100Request({
      request_id: 'req-1',
      method: 'POST',
      path: '/getVersion',
      headers: { origin: 'https://example.com' },
      body: '{}',
    })
    expect(brcRes.status).toBe(503)
    expect(JSON.parse(brcRes.body).code).toBe('NETWORK_DISABLED')

    const peerRes = await handleDevicePeerRequest({
      request_id: 'peer-1',
      method: 'GET',
      path: '/ping',
      headers: {},
      body: '',
    })
    expect(peerRes.status).toBe(503)

    expect(await fetchBlockHeaderForHeight('main', 961_500)).toBeUndefined()

    const scanRes = await scanAddressForUtxos('1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa', 'main')
    expect(scanRes.utxos).toEqual([])
    expect(scanRes.error).toMatch(/disabled/i)

    const rootHex = PrivateKey.fromHex('22'.repeat(32)).toHex()
    await expect(signedIdentityFetch(rootHex, 'history', 'https://example.com/backup')).rejects.toThrow(
      /disabled/i,
    )
    expect(await fetchRemoteBrc39Meta()).toBeNull()
    expect(await fetchRemoteBrc39Bytes()).toBeNull()
    await expect(uploadBrc39Backup('pass', { passwordAlreadyVerified: true })).rejects.toThrow(/disabled/i)
    const syncRes = await autoPushHistoryBackupIfConfigured('pass')
    expect(syncRes.skipReason).toBe('network disabled')

    const logRes = await shipAppLogs()
    expect(logRes.ok).toBe(false)
    expect(fetchMock).not.toHaveBeenCalled()
  })
})

describe('bntInputOf iptft / iptnft guard', () => {
  it('detects inputs in bntft, bntnft, iptft, and iptnft filing baskets', async () => {
    const bntftOp = `${'11'.repeat(32)}.0`
    const bntnftOp = `${'22'.repeat(32)}.0`
    const iptftOp = `${'aa'.repeat(32)}.0`
    const iptnftOp = `${'bb'.repeat(32)}.1`
    const plainOp = `${'cc'.repeat(32)}.0`
    const fakeWallet = {
      listOutputs: vi.fn(async ({ basket }: { basket: string }) => {
        if (basket === 'bntft') return { outputs: [{ outpoint: bntftOp }] }
        if (basket === 'bntnft') return { outputs: [{ outpoint: bntnftOp }] }
        if (basket === 'iptft') return { outputs: [{ outpoint: iptftOp }] }
        if (basket === 'iptnft') return { outputs: [{ outpoint: iptnftOp }] }
        return { outputs: [] }
      }),
    } as unknown as Parameters<typeof bntInputOf>[0]

    expect(await bntInputOf(fakeWallet, { inputs: [{ outpoint: bntftOp }] })).toBe(bntftOp)
    expect(await bntInputOf(fakeWallet, { inputs: [{ outpoint: bntnftOp }] })).toBe(bntnftOp)
    expect(await bntInputOf(fakeWallet, { inputs: [{ outpoint: iptftOp }] })).toBe(iptftOp)
    expect(await bntInputOf(fakeWallet, { inputs: [{ outpoint: iptnftOp }] })).toBe(iptnftOp)
    expect(await bntInputOf(fakeWallet, { inputs: [{ outpoint: plainOp }] })).toBeNull()
  })
})
