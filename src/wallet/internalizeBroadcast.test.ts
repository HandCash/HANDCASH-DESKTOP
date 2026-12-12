import {
  PrivateKey,
  Transaction,
  UnlockingScript,
  type WalletInterface,
} from '@bsv/sdk'
import { beforeEach, describe, expect, it, vi } from 'vitest'

const { broadcastAtomicBeef, calls } = vi.hoisted(() => ({
  broadcastAtomicBeef: vi.fn(),
  calls: [] as string[],
}))

vi.mock('./sendBrc29Payment', () => ({
  broadcastAtomicBeef: (...args: unknown[]) =>
    broadcastAtomicBeef(...args),
}))

vi.mock('./legacyBeef', () => ({
  withVisibleOnChainBeef: async <T>(work: () => Promise<T>) => {
    calls.push('validate')
    return work()
  },
}))

vi.mock('./peerIngestHelpers', () => ({
  alreadyInternalizedError: (error: unknown) =>
    error instanceof Error && /already internalized/i.test(error.message),
}))

function atomicFixture(): { txid: string; atomic: number[] } {
  const transaction = new Transaction()
  transaction.addInput({
    sourceTXID: 'f'.repeat(64),
    sourceOutputIndex: 0,
    unlockingScript: new UnlockingScript(),
    sequence: 0xffffffff,
  })
  transaction.addP2PKHOutput(
    PrivateKey.fromHex('1'.padStart(64, '0')).toAddress(),
    1_000,
  )
  return {
    txid: transaction.id('hex'),
    atomic: Array.from(transaction.toAtomicBEEF()),
  }
}

function legacyBeefFixture(): { txid: string; legacy: number[]; atomic: number[] } {
  const transaction = new Transaction()
  transaction.addInput({
    sourceTXID: 'e'.repeat(64),
    sourceOutputIndex: 0,
    unlockingScript: new UnlockingScript(),
    sequence: 0xffffffff,
  })
  transaction.addP2PKHOutput(
    PrivateKey.fromHex('2'.padStart(64, '0')).toAddress(),
    2_500,
  )
  return {
    txid: transaction.id('hex'),
    legacy: Array.from(transaction.toBEEF()),
    atomic: Array.from(transaction.toAtomicBEEF()),
  }
}

describe('internalizeActionWithBroadcast', () => {
  beforeEach(() => {
    calls.length = 0
    broadcastAtomicBeef.mockReset()
    broadcastAtomicBeef.mockImplementation(async () => {
      calls.push('broadcast')
      return true
    })
  })

  it('credits locally before Arcade double-check finishes', async () => {
    const { internalizeActionWithBroadcast } = await import(
      './internalizeBroadcast'
    )
    const fixture = atomicFixture()
    const internalizeAction = vi.fn(async () => {
      calls.push('internalize')
      return { accepted: true }
    })
    const wallet = { internalizeAction } as unknown as WalletInterface
    const args = { tx: fixture.atomic, outputs: [] }

    await expect(
      internalizeActionWithBroadcast(wallet, args, 'example.com'),
    ).resolves.toEqual({ accepted: true, txid: fixture.txid, satoshis: 0 })

    expect(calls).toEqual(['validate', 'internalize', 'broadcast'])
    expect(broadcastAtomicBeef).toHaveBeenCalledWith(
      fixture.txid,
      fixture.atomic,
    )
  })

  it('reports the credited value on the ordinary accept, not just on a merge', async () => {
    const { internalizeActionWithBroadcast } = await import(
      './internalizeBroadcast'
    )
    const fixture = atomicFixture()
    // What the toolbox actually answers: acceptance, and nothing about value.
    // A BRC-29 remittance names the output but omits its amount, so without
    // pricing the BEEF here the caller cannot tell how much landed — which
    // left app payouts with a rising balance and no Activity row.
    const wallet = {
      internalizeAction: vi.fn(async () => ({ accepted: true })),
    } as unknown as WalletInterface

    await expect(
      internalizeActionWithBroadcast(
        wallet,
        { tx: fixture.atomic, outputs: [{ outputIndex: 0 }] },
        'example.com',
      ),
    ).resolves.toEqual({
      accepted: true,
      txid: fixture.txid,
      satoshis: 1_000,
    })
  })

  it('refuses malformed Atomic BEEF before wallet mutation or broadcast', async () => {
    const { internalizeActionWithBroadcast } = await import(
      './internalizeBroadcast'
    )
    const internalizeAction = vi.fn()
    const wallet = { internalizeAction } as unknown as WalletInterface

    await expect(
      internalizeActionWithBroadcast(wallet, { tx: { 0: 1 } }),
    ).rejects.toThrow(/valid AtomicBEEF/)
    expect(internalizeAction).not.toHaveBeenCalled()
    expect(broadcastAtomicBeef).not.toHaveBeenCalled()
  })

  it('returns satoshis: 0 when an idempotent ingest was already stored', async () => {
    const { internalizeActionWithBroadcast } = await import(
      './internalizeBroadcast'
    )
    const fixture = atomicFixture()
    const wallet = {
      internalizeAction: vi.fn(async () => {
        throw new Error('transaction already internalized')
      }),
    } as unknown as WalletInterface

    await expect(
      internalizeActionWithBroadcast(
        wallet,
        { tx: fixture.atomic, outputs: [{ outputIndex: 0 }] },
        'example.com',
      ),
    ).resolves.toEqual({
      accepted: true,
      isMerge: true,
      txid: fixture.txid,
      satoshis: 0,
    })
    expect(broadcastAtomicBeef).toHaveBeenCalledWith(
      fixture.txid,
      fixture.atomic,
    )
  })

  it('returns satoshis: 0 when wallet.internalizeAction resolves with isMerge: true', async () => {
    const { internalizeActionWithBroadcast } = await import(
      './internalizeBroadcast'
    )
    const fixture = atomicFixture()
    const wallet = {
      internalizeAction: vi.fn(async () => ({ accepted: true, isMerge: true })),
    } as unknown as WalletInterface

    await expect(
      internalizeActionWithBroadcast(
        wallet,
        { tx: fixture.atomic, outputs: [{ outputIndex: 0 }] },
        'example.com',
      ),
    ).resolves.toEqual({
      accepted: true,
      isMerge: true,
      txid: fixture.txid,
      satoshis: 0,
    })
  })

  it('deduplicates repeated outputIndex entries when computing creditedSatoshis', async () => {
    const { internalizeActionWithBroadcast } = await import(
      './internalizeBroadcast'
    )
    const transaction = new Transaction()
    transaction.addInput({
      sourceTXID: 'd'.repeat(64),
      sourceOutputIndex: 0,
      unlockingScript: new UnlockingScript(),
      sequence: 0xffffffff,
    })
    transaction.addP2PKHOutput(
      PrivateKey.fromHex('3'.padStart(64, '0')).toAddress(),
      1_000,
    )
    transaction.addP2PKHOutput(
      PrivateKey.fromHex('4'.padStart(64, '0')).toAddress(),
      400,
    )
    const atomic = Array.from(transaction.toAtomicBEEF())
    const txid = transaction.id('hex')
    const wallet = {
      internalizeAction: vi.fn(async () => ({ accepted: true })),
    } as unknown as WalletInterface

    await expect(
      internalizeActionWithBroadcast(
        wallet,
        {
          tx: atomic,
          outputs: [
            { outputIndex: 0 },
            { outputIndex: 0 },
            { outputIndex: 1 },
            { outputIndex: 0 },
          ],
        },
        'example.com',
      ),
    ).resolves.toEqual({
      accepted: true,
      txid,
      satoshis: 1_400,
    })
  })

  it('accepts Uint8Array AtomicBEEF and normalizes tx to number[]', async () => {
    const { internalizeActionWithBroadcast } = await import(
      './internalizeBroadcast'
    )
    const fixture = atomicFixture()
    const internalizeAction = vi.fn(async () => ({ accepted: true }))
    const wallet = { internalizeAction } as unknown as WalletInterface

    await expect(
      internalizeActionWithBroadcast(
        wallet,
        { tx: Uint8Array.from(fixture.atomic), outputs: [{ outputIndex: 0 }] },
        'example.com',
      ),
    ).resolves.toEqual({
      accepted: true,
      txid: fixture.txid,
      satoshis: 1_000,
    })

    expect(internalizeAction).toHaveBeenCalledWith(
      { tx: fixture.atomic, outputs: [{ outputIndex: 0 }] },
      'example.com',
    )
    expect(broadcastAtomicBeef).toHaveBeenCalledWith(
      fixture.txid,
      fixture.atomic,
    )
  })

  it('accepts legacy BEEF (number[] and Uint8Array) and promotes it to AtomicBEEF', async () => {
    const { internalizeActionWithBroadcast } = await import(
      './internalizeBroadcast'
    )
    const fixture = legacyBeefFixture()

    for (const txInput of [fixture.legacy, Uint8Array.from(fixture.legacy)]) {
      broadcastAtomicBeef.mockClear()
      const internalizeAction = vi.fn(async () => ({ accepted: true }))
      const wallet = { internalizeAction } as unknown as WalletInterface

      await expect(
        internalizeActionWithBroadcast(
          wallet,
          { tx: txInput, outputs: [{ outputIndex: 0 }] },
          'example.com',
        ),
      ).resolves.toEqual({
        accepted: true,
        txid: fixture.txid,
        satoshis: 2_500,
      })

      const forwarded = internalizeAction.mock.calls[0]?.[0] as { tx: number[] }
      expect(Array.isArray(forwarded.tx)).toBe(true)
      expect(Transaction.fromAtomicBEEF(Uint8Array.from(forwarded.tx)).id('hex')).toBe(
        fixture.txid,
      )
      expect(broadcastAtomicBeef).toHaveBeenCalledWith(fixture.txid, forwarded.tx)
    }
  })

  it('refuses empty or malformed Uint8Array before wallet mutation or broadcast', async () => {
    const { internalizeActionWithBroadcast } = await import(
      './internalizeBroadcast'
    )
    const internalizeAction = vi.fn()
    const wallet = { internalizeAction } as unknown as WalletInterface

    for (const bad of [new Uint8Array(), new Uint8Array([1, 2, 3])]) {
      await expect(
        internalizeActionWithBroadcast(wallet, { tx: bad }),
      ).rejects.toThrow(/valid AtomicBEEF/)
    }
    expect(internalizeAction).not.toHaveBeenCalled()
    expect(broadcastAtomicBeef).not.toHaveBeenCalled()
  })
})
