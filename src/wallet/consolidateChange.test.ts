import { beforeEach, describe, expect, it, vi } from 'vitest'
import { MIN_FRAGMENTS_TO_CONSOLIDATE } from './changeConsolidationPath'
import {
  __resetSelfFundsRewriteForTests,
  selfFundsRewriteActive,
} from './selfFundsRewrite'

// --- mocked wallet surface -------------------------------------------------
const createAction = vi.fn(async (_args: unknown) => ({
  txid: 'c'.repeat(64),
  tx: [1, 2, 3, 4],
  sendWithResults: [{ txid: 'c'.repeat(64), status: 'unproven' }],
}))
const internalizeAction = vi.fn(async (_args: unknown) => {
  internalizeWindowWasOpen = selfFundsRewriteActive()
  return { accepted: true }
})
const getPublicKey = vi.fn(async () => ({
  publicKey: '0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798',
}))
const createHmac = vi.fn(async () => ({
  hmac: Array.from({ length: 32 }, (_, i) => i),
}))
const findOutputs = vi.fn(async (_args: unknown) => [] as unknown[])
// Live (chain-undecided) local transactions; none by default.
const findTransactions = vi.fn(async (_args: unknown) => [] as unknown[])
const runAsStorageProvider = vi.fn(async (fn: (sp: unknown) => Promise<unknown>) =>
  fn({ findOutputs, findTransactions }),
)
const failOrphanedLocalTxs = vi.fn(async () => ({ failed: [], keptOnChain: [] }))

const shouldYield = vi.fn(() => false)
const recomposeActive = vi.fn(() => false)
const invalidateBalanceReads = vi.fn(() => undefined)
const bumpBalanceAfterHeal = vi.fn(() => undefined)

// Whether the balance view was already suppressed at each write of the pass.
let sealWindowWasOpen = false
let internalizeWindowWasOpen = false
const sealSpentInputsOfSignedTx = vi.fn(async (..._a: unknown[]) => {
  sealWindowWasOpen = selfFundsRewriteActive()
  return 1
})
const releaseSealedInputsOfUnsentTx = vi.fn(async (..._a: unknown[]) => 1)
const submitAtomicBeefToMiners = vi.fn(async (..._a: unknown[]) => ({
  kind: 'accepted' as const,
  ancestryComplete: true,
  keepPropagating: false,
}))

let spvVerified = true
vi.mock('./spvPackage', () => ({
  verifySignedPackage: async () => ({ kind: 'verified' }),
  spvVerifiedHere: () => spvVerified,
}))

vi.mock('./session', () => ({
  getActiveWallet: () => ({
    identityKey: '02'.padEnd(66, 'a'),
    chain: 'main',
    wallet: {
      createAction: (args: unknown) => createAction(args),
      internalizeAction: (args: unknown) => internalizeAction(args),
      getPublicKey: () => getPublicKey(),
      createHmac: () => createHmac(),
      storage: { runAsStorageProvider },
    },
  }),
  // The pass republishes the balance when the funds-rewrite window closes.
  invalidateBalanceReads: () => invalidateBalanceReads(),
  bumpBalanceAfterHeal: () => bumpBalanceAfterHeal(),
}))

vi.mock('./spendGuard', () => ({
  runExclusiveSpend: <T>(fn: () => Promise<T>) => fn(),
}))

vi.mock('./walletCoordinator', () => ({
  shouldYieldChainIngestToSpend: () => shouldYield(),
  isRecomposeCoordinatorActive: () => recomposeActive(),
  getSpendPriorityDepth: () => 0,
  getWalletCoordinatorSnapshot: () => ({ spend: 'idle' }),
}))

vi.mock('./paymentPolicy', () => ({
  assertOnlineForPayment: () => undefined,
}))

vi.mock('./legacyBeef', () => ({
  withVisibleOnChainBeef: <T>(fn: () => Promise<T>) => fn(),
}))

vi.mock('./staleOutputRelease', () => ({
  sealSpentInputsOfSignedTx: (...a: unknown[]) => sealSpentInputsOfSignedTx(...a),
  releaseSealedInputsOfUnsentTx: (...a: unknown[]) => releaseSealedInputsOfUnsentTx(...a),
}))

vi.mock('./deviceSync', () => ({
  scheduleHistoryBackupPush: () => undefined,
}))

vi.mock('./sendBrc29Payment', () => ({
  BRC29_PROTOCOL_ID: [2, '3241645161d8'],
  atomicBeefFromCreateAction: (r: { tx?: number[] }) => r?.tx,
}))

vi.mock('./minerSubmit', () => ({
  submitAtomicBeefToMiners: (...a: unknown[]) => submitAtomicBeefToMiners(...a),
  minerSubmitAncestryComplete: (result: { kind?: string; ancestryComplete?: boolean }) =>
    result.kind === 'accepted' && result.ancestryComplete === true,
}))

vi.mock('./localTxClosure', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./localTxClosure')>()),
  failOrphanedLocalTxs: (...a: unknown[]) => failOrphanedLocalTxs(...(a as [])),
}))

vi.mock('./actionReview', () => ({
  releaseStuckNosends: async () => undefined,
  sendWithHasFailure: () => false,
  isIteratorCrashError: () => false,
  isReviewActionsError: () => false,
  recoverFromReviewActions: async () => undefined,
  formatReviewActionsError: () => 'review actions',
}))

const offsetOf = (args: unknown): number =>
  (args as { paged: { offset: number } }).paged.offset

function changeRows(count: number, sats: number) {
  return Array.from({ length: count }, () => ({
    satoshis: sats,
    change: true,
    spendable: true,
    basket: 'default',
  }))
}

describe('maybeConsolidateChange', () => {
  beforeEach(async () => {
    vi.clearAllMocks()
    spvVerified = true
    shouldYield.mockReturnValue(false)
    recomposeActive.mockReturnValue(false)
    findOutputs.mockResolvedValue([])
    findTransactions.mockResolvedValue([])
    failOrphanedLocalTxs.mockResolvedValue({ failed: [], keptOnChain: [] })
    runAsStorageProvider.mockImplementation(async (fn) => fn({ findOutputs, findTransactions }))
    submitAtomicBeefToMiners.mockResolvedValue({
      kind: 'accepted' as const,
      ancestryComplete: true,
      keepPropagating: false,
    })
    sealWindowWasOpen = false
    internalizeWindowWasOpen = false
    __resetSelfFundsRewriteForTests()
    const mod = await import('./consolidateChange')
    mod.__resetConsolidationCooldownForTests()
  })

  it('leaves a healthy mixed-denomination pool untouched in default inventory mode', async () => {
    findOutputs.mockImplementation(async (args: unknown) =>
      offsetOf(args) === 0
        ? [
            ...changeRows(10, 500),
            ...changeRows(12, 5_000),
            ...changeRows(10, 50_000),
            ...changeRows(8, 250_000),
          ]
        : [],
    )
    const { maybeConsolidateChange, setConsolidationPolicyMode } = await import(
      './consolidateChange'
    )
    setConsolidationPolicyMode('inventory')

    const outcome = await maybeConsolidateChange()
    expect(outcome).toEqual({ ran: false, reason: 'inventoryHealthy' })
    expect(createAction).not.toHaveBeenCalled()
  })

  it('rebalances an overcrowded bucket into multiple denomination-preserving outputs without MAX_POSSIBLE_SATOSHIS', async () => {
    findOutputs.mockImplementation(async (args: unknown) =>
      offsetOf(args) === 0
        ? [
            ...changeRows(MIN_FRAGMENTS_TO_CONSOLIDATE + 5, 5_000),
            ...changeRows(4, 500_000),
          ]
        : [],
    )
    const { maybeConsolidateChange, MAX_POSSIBLE_SATOSHIS, setConsolidationPolicyMode } =
      await import('./consolidateChange')
    setConsolidationPolicyMode('inventory')

    const outcome = await maybeConsolidateChange()
    expect(outcome.ran).toBe(true)
    if (outcome.ran) {
      expect(outcome.mode).toBe('inventory')
      expect(outcome.bucket).toBe('small')
      expect(outcome.outputsCreated).toBeGreaterThanOrEqual(2)
    }

    expect(createAction).toHaveBeenCalledTimes(1)
    const args = createAction.mock.calls[0]?.[0] as {
      outputs: Array<{ satoshis: number; lockingScript: string }>
    }
    expect(args.outputs.length).toBeGreaterThanOrEqual(2)
    for (const out of args.outputs) {
      expect(out.satoshis).not.toBe(MAX_POSSIBLE_SATOSHIS)
      expect(out.satoshis).toBeGreaterThanOrEqual(1_000)
    }
    // Consumed coins are retired, broadcast is confirmed, and every replacement
    // output is internalized back into managed change.
    expect(sealSpentInputsOfSignedTx).toHaveBeenCalledTimes(1)
    expect(submitAtomicBeefToMiners).toHaveBeenCalledTimes(1)
    expect(internalizeAction).toHaveBeenCalledTimes(1)
    const internalizeArgs = internalizeAction.mock.calls[0]?.[0] as {
      outputs: Array<{ outputIndex: number }>
    }
    expect(internalizeArgs.outputs.map((o) => o.outputIndex)).toEqual(
      args.outputs.map((_, idx) => idx),
    )
    expect(sealWindowWasOpen).toBe(true)
    expect(internalizeWindowWasOpen).toBe(true)
    expect(selfFundsRewriteActive()).toBe(false)
    expect(bumpBalanceAfterHeal).toHaveBeenCalled()
  })

  it('collapses a fragmented pool with MAX_POSSIBLE_SATOSHIS only when opt-in aggressive mode is enabled', async () => {
    findOutputs.mockImplementation(async (args: unknown) =>
      offsetOf(args) === 0 ? changeRows(MIN_FRAGMENTS_TO_CONSOLIDATE + 5, 5_000) : [],
    )
    const { maybeConsolidateChange, MAX_POSSIBLE_SATOSHIS, setConsolidationPolicyMode } =
      await import('./consolidateChange')
    setConsolidationPolicyMode('aggressive')

    const outcome = await maybeConsolidateChange()
    expect(outcome.ran).toBe(true)
    if (outcome.ran) {
      expect(outcome.mode).toBe('aggressive')
      expect(outcome.outputsCreated).toBe(1)
    }

    expect(createAction).toHaveBeenCalledTimes(1)
    const args = createAction.mock.calls[0]?.[0] as {
      outputs: Array<{ satoshis: number }>
    }
    expect(args.outputs).toHaveLength(1)
    expect(args.outputs[0]?.satoshis).toBe(MAX_POSSIBLE_SATOSHIS)
    setConsolidationPolicyMode('inventory')
  })

  it('skips immediately when consolidation policy mode is off', async () => {
    findOutputs.mockImplementation(async (args: unknown) =>
      offsetOf(args) === 0 ? changeRows(MIN_FRAGMENTS_TO_CONSOLIDATE + 5, 5_000) : [],
    )
    const { maybeConsolidateChange, setConsolidationPolicyMode } = await import(
      './consolidateChange'
    )
    setConsolidationPolicyMode('off')
    const outcome = await maybeConsolidateChange()
    expect(outcome).toEqual({ ran: false, reason: 'disabled' })
    expect(createAction).not.toHaveBeenCalled()
    setConsolidationPolicyMode('inventory')
  })

  it('is single-flight idempotent when called concurrently before storage enumeration finishes', async () => {
    let releaseOutputs!: () => void
    const gate = new Promise<void>((resolve) => {
      releaseOutputs = resolve
    })
    findOutputs.mockImplementation(async (args: unknown) => {
      await gate
      return offsetOf(args) === 0 ? changeRows(MIN_FRAGMENTS_TO_CONSOLIDATE + 5, 5_000) : []
    })
    const { maybeConsolidateChange, setConsolidationPolicyMode } = await import(
      './consolidateChange'
    )
    setConsolidationPolicyMode('inventory')

    const firstPromise = maybeConsolidateChange()
    const secondOutcome = await maybeConsolidateChange()
    expect(secondOutcome).toEqual({ ran: false, reason: 'inFlight' })
    releaseOutputs()
    const firstOutcome = await firstPromise
    expect(firstOutcome.ran).toBe(true)
    expect(createAction).toHaveBeenCalledTimes(1)
  })

  it('keeps a verified consolidation sealed when miners only queue it — it still lands', async () => {
    findOutputs.mockImplementation(async (args: unknown) =>
      offsetOf(args) === 0 ? changeRows(MIN_FRAGMENTS_TO_CONSOLIDATE + 5, 5_000) : [],
    )
    submitAtomicBeefToMiners.mockResolvedValue({
      kind: 'queued' as const,
      reason: 'no-ack' as const,
    })
    const { maybeConsolidateChange } = await import('./consolidateChange')

    const outcome = await maybeConsolidateChange()
    expect(outcome).toMatchObject({ ran: true })
    expect(releaseSealedInputsOfUnsentTx).not.toHaveBeenCalled()
    expect(selfFundsRewriteActive()).toBe(false)
  })

  it('releases only a consolidation local SPV held before any miner saw it', async () => {
    spvVerified = false
    findOutputs.mockImplementation(async (args: unknown) =>
      offsetOf(args) === 0 ? changeRows(MIN_FRAGMENTS_TO_CONSOLIDATE + 5, 5_000) : [],
    )
    submitAtomicBeefToMiners.mockResolvedValue({
      kind: 'queued' as const,
      reason: 'unverified' as const,
    })
    const { maybeConsolidateChange } = await import('./consolidateChange')

    const outcome = await maybeConsolidateChange()
    expect(outcome).toEqual({ ran: false, reason: 'error' })
    expect(releaseSealedInputsOfUnsentTx).toHaveBeenCalledTimes(1)
    expect(selfFundsRewriteActive()).toBe(false)
    expect(bumpBalanceAfterHeal).toHaveBeenCalled()
  })

  it('keeps a consolidation queued before SPV sealed', async () => {
    spvVerified = false
    findOutputs.mockImplementation(async (args: unknown) =>
      offsetOf(args) === 0 ? changeRows(MIN_FRAGMENTS_TO_CONSOLIDATE + 5, 5_000) : [],
    )
    submitAtomicBeefToMiners.mockResolvedValue({
      kind: 'queued' as const,
      reason: 'offline' as const,
    })
    const { maybeConsolidateChange } = await import('./consolidateChange')

    const outcome = await maybeConsolidateChange()
    expect(outcome).toEqual({ ran: false, reason: 'error' })
    expect(releaseSealedInputsOfUnsentTx).not.toHaveBeenCalled()
  })

  it('skips a pool that is not fragmented enough — no transaction', async () => {
    findOutputs.mockImplementation(async (args: unknown) =>
      offsetOf(args) === 0 ? changeRows(5, 5_000) : [],
    )
    const { maybeConsolidateChange } = await import('./consolidateChange')
    const outcome = await maybeConsolidateChange()
    expect(outcome).toEqual({ ran: false, reason: 'tooFewFragments' })
    expect(createAction).not.toHaveBeenCalled()
  })

  it('takes the failed-tx closure before it measures the pool', async () => {
    findOutputs.mockImplementation(async (args: unknown) =>
      offsetOf(args) === 0 ? changeRows(MIN_FRAGMENTS_TO_CONSOLIDATE + 5, 5_000) : [],
    )
    const { maybeConsolidateChange } = await import('./consolidateChange')
    await maybeConsolidateChange()
    expect(failOrphanedLocalTxs).toHaveBeenCalledTimes(1)
    const closureOrder = failOrphanedLocalTxs.mock.invocationCallOrder[0] ?? Infinity
    const countOrder = findOutputs.mock.invocationCallOrder[0] ?? 0
    expect(closureOrder).toBeLessThan(countOrder)
  })

  it('stands down while any change fragment belongs to a chain-undecided tx', async () => {
    findOutputs.mockImplementation(async (args: unknown) => {
      if (offsetOf(args) !== 0) return []
      const rows = changeRows(MIN_FRAGMENTS_TO_CONSOLIDATE + 5, 5_000).map((row, i) => ({
        ...row,
        transactionId: 100 + i,
      }))
      return rows
    })
    // One fragment's transaction is still `unproven`.
    findTransactions.mockImplementation(async (args: unknown) =>
      offsetOf(args) === 0 ? [{ transactionId: 103, status: 'unproven' }] : [],
    )
    const { maybeConsolidateChange } = await import('./consolidateChange')
    const outcome = await maybeConsolidateChange()
    expect(outcome).toEqual({ ran: false, reason: 'unsettledChange' })
    expect(createAction).not.toHaveBeenCalled()
  })

  it('fails closed when storage cannot say which local txs are unsettled', async () => {
    findOutputs.mockImplementation(async (args: unknown) =>
      offsetOf(args) === 0 ? changeRows(MIN_FRAGMENTS_TO_CONSOLIDATE + 5, 5_000) : [],
    )
    runAsStorageProvider.mockImplementation(async (fn) => fn({ findOutputs }))
    const { maybeConsolidateChange } = await import('./consolidateChange')
    const outcome = await maybeConsolidateChange()
    expect(outcome).toEqual({ ran: false, reason: 'noStorage' })
    expect(createAction).not.toHaveBeenCalled()
  })

  it('never counts 1sat or bsv21 baskets as consolidatable change', async () => {
    findOutputs.mockImplementation(async (args: unknown) => {
      if (offsetOf(args) !== 0) return []
      return [
        ...changeRows(5, 5_000),
        ...Array.from({ length: 100 }, () => ({
          satoshis: 1,
          change: true,
          spendable: true,
          basket: '1sat',
        })),
        ...Array.from({ length: 100 }, () => ({
          satoshis: 500,
          change: true,
          spendable: true,
          basket: 'bsv21',
        })),
      ]
    })
    const { maybeConsolidateChange } = await import('./consolidateChange')
    const outcome = await maybeConsolidateChange()
    // Only the 5 real change outputs count — assets are ignored entirely.
    expect(outcome).toEqual({ ran: false, reason: 'tooFewFragments' })
    expect(createAction).not.toHaveBeenCalled()
  })

  it('yields when a spend is already waiting', async () => {
    shouldYield.mockReturnValue(true)
    const { maybeConsolidateChange } = await import('./consolidateChange')
    const outcome = await maybeConsolidateChange()
    expect(outcome).toEqual({ ran: false, reason: 'spendPending' })
    expect(runAsStorageProvider).not.toHaveBeenCalled()
  })

  it('stands down while a recompose owns the session', async () => {
    recomposeActive.mockReturnValue(true)
    const { maybeConsolidateChange } = await import('./consolidateChange')
    const outcome = await maybeConsolidateChange()
    expect(outcome).toEqual({ ran: false, reason: 'spendPending' })
    expect(createAction).not.toHaveBeenCalled()
  })

  it('cools down after an attempt so it does not retry on every poll', async () => {
    findOutputs.mockImplementation(async (args: unknown) =>
      offsetOf(args) === 0 ? changeRows(MIN_FRAGMENTS_TO_CONSOLIDATE + 5, 5_000) : [],
    )
    const { maybeConsolidateChange } = await import('./consolidateChange')
    const first = await maybeConsolidateChange()
    expect(first.ran).toBe(true)
    const second = await maybeConsolidateChange()
    expect(second).toEqual({ ran: false, reason: 'cooldown' })
    expect(createAction).toHaveBeenCalledTimes(1)
  })
})
