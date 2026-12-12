import { PrivateKey, Transaction, UnlockingScript, type WalletInterface } from '@bsv/sdk'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { handleBrc100Request } from './brc100Handler'
import { allowOrigin, cancelPendingPermissions, resolvePermission, revokeAllOrigins, subscribePermissionRequests } from './permissions'
import type { WalletRuntime } from './walletRuntime'

vi.stubGlobal('window', {})

const mocks = vi.hoisted(() => ({
  playWalletSound: vi.fn(),
  announceCoinsReceived: vi.fn(),
  recordAppActivity: vi.fn(),
  paintAfterInternalizeItem: vi.fn(() => 0),
  broadcastAtomicBeef: vi.fn(async () => true),
  keepChangeOfSignedTx: vi.fn(async () => undefined),
  bumpBalanceAfterHeal: vi.fn(),
  scheduleHistoryBackupPush: vi.fn(),
}))

vi.mock('./soundService', () => ({
  playWalletSound: (...args: unknown[]) => mocks.playWalletSound(...args),
}))

vi.mock('./receiveAnnounce', () => ({
  announceCoinsReceived: (...args: unknown[]) => mocks.announceCoinsReceived(...args),
}))

vi.mock('./appActivity', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./appActivity')>()),
  recordAppActivity: (...args: unknown[]) => mocks.recordAppActivity(...args),
}))

vi.mock('./internalizeItemPaint', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./internalizeItemPaint')>()),
  paintAfterInternalizeItem: (...args: unknown[]) => mocks.paintAfterInternalizeItem(...args),
}))

vi.mock('./sendBrc29Payment', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./sendBrc29Payment')>()),
  broadcastAtomicBeef: (...args: unknown[]) => mocks.broadcastAtomicBeef(...args),
}))

vi.mock('./legacyBeef', () => ({
  withVisibleOnChainBeef: async <T>(work: () => Promise<T>) => work(),
}))

vi.mock('./chainIngest', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./chainIngest')>()),
  keepChangeOfSignedTx: (...args: unknown[]) => mocks.keepChangeOfSignedTx(...args),
  bumpBalanceAfterHeal: (...args: unknown[]) => mocks.bumpBalanceAfterHeal(...args),
}))

vi.mock('./deviceSync', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./deviceSync')>()),
  scheduleHistoryBackupPush: (...args: unknown[]) => mocks.scheduleHistoryBackupPush(...args),
}))

vi.mock('./walletRuntime', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./walletRuntime')>()),
  runtimeIsCurrent: () => true,
}))

const ROOT_HEX = '88'.repeat(32)
const ROOT_KEY = PrivateKey.fromHex(ROOT_HEX)

function atomicPaymentFixture(satoshis = 1_500): { txid: string; atomic: number[] } {
  const tx = new Transaction()
  tx.addInput({
    sourceTXID: 'c'.repeat(64),
    sourceOutputIndex: 0,
    unlockingScript: new UnlockingScript(),
    sequence: 0xffffffff,
  })
  tx.addP2PKHOutput(PrivateKey.fromHex('5'.padStart(64, '0')).toAddress(), satoshis)
  return {
    txid: tx.id('hex'),
    atomic: Array.from(tx.toAtomicBEEF()),
  }
}

function makeRuntime(internalizeAction: ReturnType<typeof vi.fn>): WalletRuntime {
  return {
    runtimeId: 'internalize-idempotency-test',
    signal: new AbortController().signal,
    instance: {
      wallet: { internalizeAction } as unknown as WalletInterface,
      identityKey: ROOT_KEY.toPublicKey().toString(),
      rootKeyHex: ROOT_HEX,
      chain: 'main',
      address: ROOT_KEY.toAddress().toString(),
    },
  } as unknown as WalletRuntime
}

function postInternalize(runtime: WalletRuntime, body: Record<string, unknown>, host = 'payout.example') {
  return handleBrc100Request(
    {
      method: 'POST',
      path: '/internalizeAction',
      headers: { originator: host, origin: `https://${host}` },
      body: JSON.stringify(body),
      request_id: Math.floor(Math.random() * 100_000) + 1,
    },
    runtime,
  )
}

describe('brc100Handler internalizeAction idempotency', () => {
  beforeEach(() => {
    cancelPendingPermissions()
    revokeAllOrigins()
    allowOrigin('payout.example')
    mocks.playWalletSound.mockClear()
    mocks.announceCoinsReceived.mockClear()
    mocks.recordAppActivity.mockClear()
    mocks.paintAfterInternalizeItem.mockClear()
    mocks.broadcastAtomicBeef.mockClear()
    mocks.keepChangeOfSignedTx.mockClear()
    mocks.bumpBalanceAfterHeal.mockClear()
    mocks.scheduleHistoryBackupPush.mockClear()
  })

  it('deduplicates repeated outputIndex and announces fresh receives once', async () => {
    const fixture = atomicPaymentFixture(1_500)
    const runtime = makeRuntime(vi.fn(async () => ({ accepted: true })))

    const res = await postInternalize(runtime, {
      tx: fixture.atomic,
      description: 'Order payout',
      outputs: [
        {
          outputIndex: 0,
          protocol: 'wallet payment',
          paymentRemittance: { derivationPrefix: 'p', derivationSuffix: 's', senderIdentityKey: '02' + '11'.repeat(32) },
        },
        {
          outputIndex: 0,
          protocol: 'wallet payment',
          paymentRemittance: { derivationPrefix: 'p', derivationSuffix: 's', senderIdentityKey: '02' + '11'.repeat(32) },
        },
      ],
    })

    expect(res.status).toBe(200)
    expect(JSON.parse(res.body)).toEqual({
      accepted: true,
      txid: fixture.txid,
      satoshis: 1_500,
    })
    expect(mocks.recordAppActivity).toHaveBeenCalledTimes(1)
    expect(mocks.recordAppActivity).toHaveBeenCalledWith(
      expect.objectContaining({ kind: 'earned', sats: 1_500, txid: fixture.txid }),
    )
    expect(mocks.playWalletSound).toHaveBeenCalledWith('receive')
    expect(mocks.announceCoinsReceived).toHaveBeenCalledWith(1_500)
  })

  it('returns satoshis: 0 and suppresses sound, toast, and Activity on isMerge: true', async () => {
    const fixture = atomicPaymentFixture(1_500)
    const runtime = makeRuntime(
      vi.fn(async () => {
        throw new Error('transaction already internalized')
      }),
    )

    const res = await postInternalize(runtime, {
      tx: fixture.atomic,
      description: 'Duplicate payout',
      outputs: [
        {
          outputIndex: 0,
          satoshis: 1_500,
          protocol: 'wallet payment',
          paymentRemittance: { derivationPrefix: 'p', derivationSuffix: 's', senderIdentityKey: '02' + '11'.repeat(32) },
        },
      ],
    })

    expect(res.status).toBe(200)
    expect(JSON.parse(res.body)).toEqual({
      accepted: true,
      isMerge: true,
      txid: fixture.txid,
      satoshis: 0,
    })
    expect(mocks.recordAppActivity).not.toHaveBeenCalled()
    expect(mocks.playWalletSound).not.toHaveBeenCalled()
    expect(mocks.announceCoinsReceived).not.toHaveBeenCalled()
  })

  it('suppresses receive sound and item repaint on isMerge: true for item receives', async () => {
    const fixture = atomicPaymentFixture(1)
    const runtime = makeRuntime(
      vi.fn(async () => {
        throw new Error('transaction already internalized')
      }),
    )
    const unsub = subscribePermissionRequests((pending) => {
      if (pending) resolvePermission(pending.id, 'allow')
    })

    try {
      const res = await postInternalize(runtime, {
        tx: fixture.atomic,
        description: 'Duplicate item',
        outputs: [
          {
            outputIndex: 0,
            protocol: 'basket insertion',
            insertionRemittance: {
              basket: '1sat',
              tags: ['origin:abc_0'],
            },
          },
        ],
      })

      expect(res.status).toBe(200)
      expect(JSON.parse(res.body)).toEqual({
        accepted: true,
        isMerge: true,
        txid: fixture.txid,
        satoshis: 0,
      })
      expect(mocks.paintAfterInternalizeItem).not.toHaveBeenCalled()
      expect(mocks.playWalletSound).not.toHaveBeenCalled()
      expect(mocks.announceCoinsReceived).not.toHaveBeenCalled()
    } finally {
      unsub()
    }
  })
})
