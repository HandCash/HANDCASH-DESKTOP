import { Hash, Utils } from '@bsv/sdk'
import { describe, expect, it } from 'vitest'

import {
  BSV_MAINNET_CHECKPOINT,
  bsvHeaderWork,
  bsvTargetFromBits,
  createBsvHeaderChain,
  memoryBsvHeaderStore,
  serializeBsvHeader,
  verifyBsvHeaderPow,
  type BsvBlockHeader,
} from './bsvHeaderChain'

// Easy test PoW limit (compact bits 0x207fffff -> 1-bit leading zero target).
const TEST_BITS = 0x207fffff
const TEST_POW_LIMIT = bsvTargetFromBits(TEST_BITS)!

function mineHeader(opts: {
  height: number
  previousHash: string
  merkleRoot: string
  time: number
  bits?: number
  version?: number
}): BsvBlockHeader {
  const bits = opts.bits ?? TEST_BITS
  const target = bsvTargetFromBits(bits)!
  const base: BsvBlockHeader = {
    height: opts.height,
    hash: '',
    version: opts.version ?? 1,
    previousHash: opts.previousHash,
    merkleRoot: opts.merkleRoot,
    time: opts.time,
    bits,
    nonce: 0,
  }
  for (let nonce = 0; nonce < 1_000_000; nonce += 1) {
    base.nonce = nonce
    const bytes = serializeBsvHeader(base)
    const hash = Utils.toHex(Hash.hash256(bytes).reverse())
    if (BigInt(`0x${hash}`) <= target) {
      return { ...base, hash }
    }
  }
  throw new Error('Failed to mine test header')
}

describe('bsvHeaderChain', () => {
  it('verifies the hardcoded mainnet checkpoint and answers isValidRootForHeight', () => {
    expect(verifyBsvHeaderPow(BSV_MAINNET_CHECKPOINT)).toBeNull()
    const chain = createBsvHeaderChain({
      checkpoint: BSV_MAINNET_CHECKPOINT,
      store: memoryBsvHeaderStore(),
    })
    expect(chain.tip().height).toBe(BSV_MAINNET_CHECKPOINT.height)
    expect(
      chain.isValidRootForHeight(BSV_MAINNET_CHECKPOINT.merkleRoot, BSV_MAINNET_CHECKPOINT.height),
    ).toBe(true)
    expect(
      chain.isValidRootForHeight('00'.repeat(32), BSV_MAINNET_CHECKPOINT.height),
    ).toBe(false)
    expect(
      chain.isValidRootForHeight(BSV_MAINNET_CHECKPOINT.merkleRoot, BSV_MAINNET_CHECKPOINT.height + 1),
    ).toBeNull()
  })

  it('rejects bad bits, hash mismatches, insufficient PoW, and far-future timestamps', () => {
    expect(bsvTargetFromBits(0)).toBeNull()
    expect(bsvTargetFromBits(0x1d800001)).toBeNull()
    expect(verifyBsvHeaderPow({ ...BSV_MAINNET_CHECKPOINT, nonce: BSV_MAINNET_CHECKPOINT.nonce + 1 })).toBe(
      'hash-mismatch',
    )
    expect(
      verifyBsvHeaderPow(BSV_MAINNET_CHECKPOINT, { nowS: BSV_MAINNET_CHECKPOINT.time - 10_000 }),
    ).toBe('future-time')
    expect(bsvHeaderWork(BSV_MAINNET_CHECKPOINT.bits)).toBeGreaterThan(0n)
  })

  it('appends linked PoW headers and rejects unlinked headers', () => {
    const genesis = mineHeader({
      height: 100,
      previousHash: '00'.repeat(32),
      merkleRoot: '11'.repeat(32),
      time: 1_700_000_000,
    })
    const store = memoryBsvHeaderStore()
    const chain = createBsvHeaderChain({
      checkpoint: genesis,
      powLimit: TEST_POW_LIMIT,
      store,
    })

    const b101 = mineHeader({
      height: 101,
      previousHash: genesis.hash,
      merkleRoot: '22'.repeat(32),
      time: 1_700_000_600,
    })
    expect(chain.appendHeader(b101)).toEqual({ ok: true })
    expect(chain.tip().height).toBe(101)
    expect(chain.isValidRootForHeight('22'.repeat(32), 101)).toBe(true)

    // Unlinked header with valid PoW at height 102 must be rejected.
    const unlinked102 = mineHeader({
      height: 102,
      previousHash: 'ff'.repeat(32),
      merkleRoot: '33'.repeat(32),
      time: 1_700_001_200,
    })
    expect(chain.appendHeader(unlinked102).ok).toBe(false)
    expect(chain.tip().height).toBe(101)

    // Reloading from durable store restores verified tip.
    const reloaded = createBsvHeaderChain({
      checkpoint: genesis,
      powLimit: TEST_POW_LIMIT,
      store,
    })
    expect(reloaded.tip().hash).toBe(b101.hash)
    expect(reloaded.isValidRootForHeight('22'.repeat(32), 101)).toBe(true)
  })

  it('reorgs only to a strictly heavier cumulative-PoW branch', () => {
    const genesis = mineHeader({
      height: 100,
      previousHash: '00'.repeat(32),
      merkleRoot: '11'.repeat(32),
      time: 1_700_000_000,
    })
    const chain = createBsvHeaderChain({
      checkpoint: genesis,
      powLimit: TEST_POW_LIMIT,
      store: memoryBsvHeaderStore(),
    })

    const a101 = mineHeader({
      height: 101,
      previousHash: genesis.hash,
      merkleRoot: 'aa'.repeat(32),
      time: 1_700_000_600,
    })
    expect(chain.appendHeader(a101)).toEqual({ ok: true })

    // Equal-work competing branch does not reorg.
    const b101 = mineHeader({
      height: 101,
      previousHash: genesis.hash,
      merkleRoot: 'bb'.repeat(32),
      time: 1_700_000_605,
    })
    const equalRes = chain.submitBranch([b101])
    expect(equalRes).toEqual({ ok: false, reason: 'insufficient-chainwork' })
    expect(chain.tip().hash).toBe(a101.hash)

    // Strictly heavier 2-block branch triggers reorg.
    const b102 = mineHeader({
      height: 102,
      previousHash: b101.hash,
      merkleRoot: 'cc'.repeat(32),
      time: 1_700_001_200,
    })
    const heavierRes = chain.submitBranch([b101, b102])
    expect(heavierRes).toEqual({ ok: true, reorged: true })
    expect(chain.tip().hash).toBe(b102.hash)
    expect(chain.isValidRootForHeight('bb'.repeat(32), 101)).toBe(true)
    expect(chain.isValidRootForHeight('aa'.repeat(32), 101)).toBe(false)
  })

  it('links downward below the checkpoint only when hash matches child previousHash', () => {
    const b99 = mineHeader({
      height: 99,
      previousHash: '00'.repeat(32),
      merkleRoot: '99'.repeat(32),
      time: 1_699_999_400,
    })
    const b100 = mineHeader({
      height: 100,
      previousHash: b99.hash,
      merkleRoot: '10'.repeat(32),
      time: 1_700_000_000,
    })
    const chain = createBsvHeaderChain({
      checkpoint: b100,
      powLimit: TEST_POW_LIMIT,
      store: memoryBsvHeaderStore(),
    })

    const fake99 = mineHeader({
      height: 99,
      previousHash: '00'.repeat(32),
      merkleRoot: 'fe'.repeat(32),
      time: 1_699_999_405,
    })
    expect(chain.linkBelowCheckpoint(fake99).ok).toBe(false)
    expect(chain.linkBelowCheckpoint(b99)).toEqual({ ok: true })
    expect(chain.isValidRootForHeight('99'.repeat(32), 99)).toBe(true)
  })
})
