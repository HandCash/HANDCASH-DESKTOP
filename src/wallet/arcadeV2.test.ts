import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest'
import {
  ARCADE_V2_DEV_PROXY_MAIN,
  ARCADE_V2_DEV_PROXY_TEST,
  arcadeBoundFetch,
  arcadeStatusLanded,
  arcadeV2BaseUrl,
  classifyArcadeTxStatus,
  fetchArcadeTxFate,
  stripArcadeCorsForbiddenHeaders,
} from './arcadeV2'

describe('arcadeV2BaseUrl', () => {
  beforeEach(() => {
    vi.stubGlobal('window', { location: { origin: 'http://localhost:5173' } })
  })

  afterEach(() => {
    vi.unstubAllGlobals()
  })

  it('uses Vite dev proxy paths in DEV', () => {
    expect(arcadeV2BaseUrl('main')).toBe(`http://localhost:5173${ARCADE_V2_DEV_PROXY_MAIN}`)
    expect(arcadeV2BaseUrl('test')).toBe(`http://localhost:5173${ARCADE_V2_DEV_PROXY_TEST}`)
    expect(() => new URL(arcadeV2BaseUrl('main')!)).not.toThrow()
    expect(arcadeV2BaseUrl('reg')).toBeNull()
  })
})

describe('stripArcadeCorsForbiddenHeaders', () => {
  it('drops XDeployment-ID so Arcade preflight from localhost succeeds', () => {
    expect(
      stripArcadeCorsForbiddenHeaders({
        'Content-Type': 'application/json',
        'XDeployment-ID': 'abc',
        'X-CallbackToken': 'tok',
      }),
    ).toEqual({
      'Content-Type': 'application/json',
      'X-CallbackToken': 'tok',
    })
  })
})

describe('arcadeBoundFetch', () => {
  it('survives toolbox-style unbound call sites (Android WebView)', async () => {
    const native = function (
      this: unknown,
      _input: RequestInfo | URL,
      _init?: RequestInit,
    ): Promise<Response> {
      // Chromium/WebView: window.fetch requires its Window receiver.
      if (this !== globalThis) {
        throw new TypeError('Illegal invocation')
      }
      return Promise.resolve(new Response('{}', { status: 200 }))
    }
    vi.stubGlobal('fetch', native)
    try {
      const unboundNative = globalThis.fetch
      expect(() => unboundNative('https://example.test/getChain')).toThrow(
        /Illegal invocation/,
      )
      await expect(arcadeBoundFetch('https://example.test/getChain')).resolves.toBeInstanceOf(
        Response,
      )
    } finally {
      vi.unstubAllGlobals()
    }
  })
})

describe('classifyArcadeTxStatus', () => {
  it.each([
    'RECEIVED',
    'STORED',
    'ACCEPTED',
    'ANNOUNCED_TO_NETWORK',
    'ACCEPTED_BY_NETWORK',
    'SEEN_ON_NETWORK',
    'SEEN_MULTIPLE_NODES',
    'SENT_TO_NETWORK',
    'STUMP_PROCESSING',
    'IMMUTABLE',
    'MINED',
  ])('treats Arcade propagation status %s as accepted', (txStatus) => {
    expect(classifyArcadeTxStatus({ txStatus })).toEqual({
      kind: 'accepted',
      status: txStatus,
    })
  })

  it('counts a block building its BUMP as landed, a queue hop as not', () => {
    expect(arcadeStatusLanded('STUMP_PROCESSING')).toBe(true)
    expect(arcadeStatusLanded('SENT_TO_NETWORK')).toBe(false)
  })

  it('names the spender a node reported behind Arcade 466', () => {
    const parent = 'ab'.repeat(32)
    const spender = 'cd'.repeat(32)
    const extraInfo = `UTXO_SPENT (70): UTXO_SPENT (70): ${parent}:3 utxo already spent by tx ${spender}[0]`
    expect(classifyArcadeTxStatus({ txStatus: 'REJECTED', status: 466, extraInfo })).toEqual({
      kind: 'rejected',
      status: 'REJECTED',
      reason: extraInfo,
      conflict: { outpoint: `${parent}.3`, spender },
    })
  })

  it('reads Arcade giving up with no network verdict as a stall, not a rejection', () => {
    const extraInfo =
      'no network verdict after 288 durable retry attempts: giving up — a parent this transaction spends has never reached the network; last network response: PROCESSING (4)'
    expect(classifyArcadeTxStatus({ txStatus: 'REJECTED', extraInfo })).toMatchObject({
      kind: 'stalled',
      status: 'REJECTED',
    })
  })

  it('reads Teranode SERVICE_UNAVAILABLE node-syncing response as stalled, not hard rejected', () => {
    const extraInfo =
      'SERVICE_UNAVAILABLE (50): [ProcessTransaction][83ba91a5f9ebebddcfac3dc048f089550b3fbdc8172848c7615f2379ae87ec67] node is syncing, or not yet known to be past its highest checkpoint, and accepts no unmined transactions until it is'
    expect(classifyArcadeTxStatus({ txStatus: 'REJECTED', extraInfo })).toMatchObject({
      kind: 'stalled',
      status: 'REJECTED',
    })
  })

  it('keeps a not-yet-final rejection (476) retryable', () => {
    expect(
      classifyArcadeTxStatus({
        txStatus: 'REJECTED',
        status: 476,
        extraInfo: 'TX_LOCK_TIME (35): … — retryable',
      }),
    ).toMatchObject({ kind: 'retryable' })
  })

  it('treats parent rejection as an authoritative SPV failure', () => {
    expect(
      classifyArcadeTxStatus({
        txStatus: 'REJECTED',
        extraInfo: 'parent rejected (ancestor abc)',
      }),
    ).toEqual({
      kind: 'rejected',
      status: 'REJECTED',
      reason: 'parent rejected (ancestor abc)',
    })
  })

  it('keeps an explicitly retryable parent rejection out of the hard-reject path', () => {
    const ancestor = 'ab'.repeat(32)
    expect(
      classifyArcadeTxStatus({
        txStatus: 'REJECTED',
        extraInfo: `parent rejected (ancestor ${ancestor}): retryable — resubmit`,
      }),
    ).toEqual({
      kind: 'retryable',
      status: 'REJECTED',
      reason: `parent rejected (ancestor ${ancestor}): retryable — resubmit`,
      ancestorTxid: ancestor,
    })
  })

  it('resolves a retryable parent chain to its hard-rejected root', async () => {
    const child = '11'.repeat(32)
    const parent = '22'.repeat(32)
    const root = '33'.repeat(32)
    const fetchSpy = vi.spyOn(globalThis, 'fetch').mockImplementation(async (url) => {
      const txid = String(url).split('/').at(-1)
      const body =
        txid === child
          ? {
              txStatus: 'REJECTED',
              extraInfo: `parent rejected (ancestor ${parent}): retryable — resubmit`,
            }
          : txid === parent
            ? {
                txStatus: 'REJECTED',
                extraInfo: `parent rejected (ancestor ${root}): retryable — resubmit`,
              }
            : {
                txStatus: 'REJECTED',
                extraInfo: 'UTXO_SPENT: already spent',
              }
      return new Response(JSON.stringify(body), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      })
    })
    try {
      const fate = await fetchArcadeTxFate('main', child)
      expect(fate.kind).toBe('rejected')
      expect(fate.kind === 'rejected' && fate.reason).toContain(root)
    } finally {
      fetchSpy.mockRestore()
    }
  })

  it('reads PENDING_RETRY as stalled, not accepted and not rejected', () => {
    const extraInfo =
      'no network verdict after 5 propagation attempts: retryable — parked for durable rebroadcast; last network response: PROCESSING (4): failed to validate transaction'
    expect(classifyArcadeTxStatus({ txStatus: 'PENDING_RETRY', extraInfo })).toEqual({
      kind: 'stalled',
      status: 'PENDING_RETRY',
      reason: extraInfo.slice(0, 240),
    })
  })

  it('counts only node-held statuses as landed', () => {
    for (const s of ['SEEN_ON_NETWORK', 'SEEN_MULTIPLE_NODES', 'ACCEPTED_BY_NETWORK', 'MINED', 'IMMUTABLE']) {
      expect(arcadeStatusLanded(s)).toBe(true)
    }
    for (const s of ['RECEIVED', 'STORED', 'ANNOUNCED_TO_NETWORK', 'ACCEPTED', 'PENDING_RETRY']) {
      expect(arcadeStatusLanded(s)).toBe(false)
    }
  })

  it('does not turn an unknown response into a failure', () => {
    expect(classifyArcadeTxStatus({ txStatus: 'UNKNOWN' })).toEqual({
      kind: 'unknown',
    })
    expect(classifyArcadeTxStatus(null)).toEqual({ kind: 'unknown' })
  })
})
