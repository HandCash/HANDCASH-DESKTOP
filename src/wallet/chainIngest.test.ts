import { beforeEach, describe, expect, it, vi } from 'vitest'

const mockReviewSpendableOutputs = vi.fn()
const mockFetchBalanceSats = vi.fn()
const mockScanLegacyAddress = vi.fn()
const mockClassifyLegacyUtxos = vi.fn()
const mockImportOneSatOrdinals = vi.fn()
const mockImportLegacyUtxos = vi.fn()
const mockClearCollectablesCache = vi.fn()
const mockSetSyncHealth = vi.fn()
const mockReconcilePendingSends = vi.fn()
const mockGetActiveWallet = vi.fn()

// Pre-scan maintenance — independent of each other, run as one parallel batch.
const mockReconcileDualLayerState = vi.fn(async () => ({
  checked: 0,
  mined: 0,
  failed: 0,
  orphaned: 0,
}))
const mockHealGhostSentItems = vi.fn(async (): Promise<string[]> => [])
const mockHealScanHiddenSentItems = vi.fn(async (): Promise<string[]> => [])
const mockPruneMissingOnChainActivity = vi.fn(async () => 0)
const mockExpireStaleInboundPending = vi.fn(() => 0)
const mockRehideInputsOfLiveLocalTxs = vi.fn(async () => undefined)
const mockRestoreLiveSpendableOutputs = vi.fn(async () => ({ restored: 0, unscripted: 0 }))
const mockPromotePendingLocalChangeOutputs = vi.fn(async () => 0)
const mockSweepChangeScripts = vi.fn(async () => ({
  scanned: 0,
  healed: 0,
  quarantined: 0,
  refused: 0,
}))
const mockShouldYieldChainIngestToSpend = vi.fn(() => false)

vi.mock('./session', () => ({
  getActiveWallet: () => mockGetActiveWallet(),
  fetchBalanceSats: (...args: unknown[]) => mockFetchBalanceSats(...args),
  invalidateBalanceReads: () => {},
  peekProvenConfirmedSpendable: () => null,
  lastKnownBalance: () => null,
}))

vi.mock('./legacyScan', () => ({
  scanLegacyAddress: (...args: unknown[]) => mockScanLegacyAddress(...args),
  importLegacyUtxos: (...args: unknown[]) => mockImportLegacyUtxos(...args),
  txExistsOnChain: vi.fn(async () => null),
  spentStatusOfOutpoint: vi.fn(async () => 'unknown' as const),
  parseOutpoint: (op: string) => {
    const m = op.trim().match(/^([0-9a-f]{64})[._](\d+)$/i)
    return m ? { txid: m[1]!.toLowerCase(), vout: Number(m[2]) } : null
  },
}))

vi.mock('./txReconcile', () => ({
  reconcileDualLayerState: () => mockReconcileDualLayerState(),
}))

vi.mock('./sentItemGuard', () => ({
  healGhostSentItems: (...args: unknown[]) => mockHealGhostSentItems(...(args as [])),
  healScanHiddenSentItems: (...args: unknown[]) =>
    mockHealScanHiddenSentItems(...(args as [])),
}))

vi.mock('./appActivity', () => ({
  pruneMissingOnChainActivity: (...args: unknown[]) =>
    mockPruneMissingOnChainActivity(...(args as [])),
  expireStaleInboundPending: () => mockExpireStaleInboundPending(),
  // Also used by the real ingestLegacyAddress receipt writers below.
  hasActivityItemOutpoint: () => false,
  hasSettledActivityItemOutpoint: () => false,
  hasSettledActivityTxid: () => false,
  recordAppActivity: vi.fn(),
  upsertAppActivity: vi.fn(),
  formatActivityTokenAmt: (amt: string) => amt,
  WALLET_ACTIVITY_ORIGIN: 'wallet',
  listPendingInboundReceives: vi.fn(() => []),
}))

vi.mock('./staleOutputRelease', () => ({
  rehideInputsOfLiveLocalTxs: () => mockRehideInputsOfLiveLocalTxs(),
  restoreLiveSpendableOutputs: () => mockRestoreLiveSpendableOutputs(),
  promotePendingLocalChangeOutputs: () => mockPromotePendingLocalChangeOutputs(),
  reclaimSealedInputsNeverSpent: () => Promise.resolve(0),
  healAppHeldChange: vi.fn(async () => ({ healed: 0 })),
  isUndefinedPartialFilterError: (err: unknown) =>
    /undefined.*filter|partial\.basket/i.test(
      err instanceof Error ? err.message : String(err),
    ),
}))

vi.mock('./consolidateChange', () => ({
  maybeConsolidateChange: vi.fn(async () => ({ consolidated: false })),
}))

vi.mock('./oneSatImportGuard', () => ({
  forgetOneSatImported: vi.fn(),
  isOneSatOutpointKnown: vi.fn(() => false),
}))

vi.mock('./tipAddressScan', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./tipAddressScan')>()),
  scanAddressOrdinalTxos: vi.fn(async () => []),
}))

vi.mock('./dependencyHealth', () => ({
  refreshDependencyHealth: vi.fn(async () => undefined),
}))

vi.mock('./actionReview', () => ({
  abortReservedActionBatches: vi.fn(async () => undefined),
  releaseStuckNosends: vi.fn(async () => undefined),
  settleArcadeRejectedProvenTxReqs: vi.fn(async () => 0),
}))

vi.mock('./changeScriptFate', () => ({
  sweepChangeScripts: (...args: unknown[]) => mockSweepChangeScripts(...args),
}))

vi.mock('./oneSatImport', () => ({
  classifyLegacyUtxos: (...args: unknown[]) => mockClassifyLegacyUtxos(...args),
  importOneSatOrdinals: (...args: unknown[]) => mockImportOneSatOrdinals(...args),
}))

vi.mock('./collectables', () => ({
  clearCollectablesCache: () => mockClearCollectablesCache(),
  invalidateLiveOneSatOutpoints: vi.fn(),
  rememberLiveOneSatOutpoints: vi.fn(),
  listCollectables: vi.fn(async () => []),
  listOneSatBasketOutpointKeys: vi.fn(async () => ({ keys: new Set<string>(), fullyListed: true })),
  setCollectableVerifyWalkDeferred: vi.fn(),
  resumeCollectableVerifyWalk: vi.fn(),
}))

vi.mock('./pendingSend', () => ({
  reconcilePendingSends: () => mockReconcilePendingSends(),
}))

vi.mock('./walletCoordinator', () => ({
  runChainIngest: (fn: () => Promise<unknown>) => fn(),
  runChainIngestDuringSpend: (fn: () => Promise<unknown>) => fn(),
  shouldYieldChainIngestToSpend: () => mockShouldYieldChainIngestToSpend(),
  shouldYieldChainIngestToUi: () => false,
}))

vi.mock('./walletHealth', () => ({
  setSyncHealth: (...args: unknown[]) => mockSetSyncHealth(...args),
}))

vi.mock('./soundService', () => ({
  playWalletSound: vi.fn(),
}))

vi.mock('./toast', () => ({
  toastSuccess: vi.fn(),
  toastError: vi.fn(),
  showToast: vi.fn(),
}))

vi.mock('./historyBackupPrefs', () => ({
  resolveHistoryBackupBaseUrl: () => null,
}))

/** Reset the maintenance batch to a quiet, successful default. */
function resetMaintenanceMocks(): void {
  mockShouldYieldChainIngestToSpend.mockReset()
  mockShouldYieldChainIngestToSpend.mockReturnValue(false)
  mockReconcileDualLayerState.mockReset()
  mockHealGhostSentItems.mockReset()
  mockPruneMissingOnChainActivity.mockReset()
  mockExpireStaleInboundPending.mockReset()
  mockRehideInputsOfLiveLocalTxs.mockReset()
  mockRestoreLiveSpendableOutputs.mockReset()
  mockPromotePendingLocalChangeOutputs.mockReset()
  mockSweepChangeScripts.mockReset()

  mockReconcileDualLayerState.mockResolvedValue({
    checked: 0,
    mined: 0,
    failed: 0,
    orphaned: 0,
  })
  mockHealGhostSentItems.mockResolvedValue([])
  mockPruneMissingOnChainActivity.mockResolvedValue(0)
  mockExpireStaleInboundPending.mockReturnValue(0)
  mockRehideInputsOfLiveLocalTxs.mockResolvedValue(undefined)
  mockPromotePendingLocalChangeOutputs.mockResolvedValue(0)
  mockRestoreLiveSpendableOutputs.mockResolvedValue(0)
  mockSweepChangeScripts.mockResolvedValue({
    scanned: 0,
    healed: 0,
    quarantined: 0,
    refused: 0,
  })
}

describe('refreshFromChain pre-scan maintenance', { timeout: 30_000 }, () => {
  beforeEach(() => {
    vi.resetModules()
    resetMaintenanceMocks()
    mockReviewSpendableOutputs.mockReset()
    mockReviewSpendableOutputs.mockResolvedValue({ totalOutputs: 0, outputs: [] })
    mockFetchBalanceSats.mockReset()
    mockFetchBalanceSats.mockResolvedValue(1000)
    mockScanLegacyAddress.mockReset()
    mockScanLegacyAddress.mockResolvedValue({
      address: 'addr',
      chain: 'main',
      sats: 0,
      utxos: [],
      source: 'whatsonchain',
    })
    mockClassifyLegacyUtxos.mockReset()
    mockClassifyLegacyUtxos.mockResolvedValue({
      funding: [],
      oneSats: [],
      heldOneSats: [],
      heldUneconomical: [],
      pendingTips: [],
    })
    mockSetSyncHealth.mockReset()
    mockGetActiveWallet.mockReset()
    mockGetActiveWallet.mockReturnValue({
      chain: 'main',
      wallet: { reviewSpendableOutputs: mockReviewSpendableOutputs },
    })
  })

  it('runs every maintenance step before the address scan when forceReview', async () => {
    const { refreshFromChain } = await import('./chainIngest')
    await refreshFromChain({ forceReview: true, announceReceive: false })

    expect(mockReconcileDualLayerState).toHaveBeenCalledTimes(1)
    expect(mockHealGhostSentItems).toHaveBeenCalledTimes(1)
    expect(mockExpireStaleInboundPending).toHaveBeenCalledTimes(1)
    expect(mockPruneMissingOnChainActivity).toHaveBeenCalledTimes(1)
    expect(mockSweepChangeScripts).toHaveBeenCalledWith({ fromChain: true })
    expect(mockRehideInputsOfLiveLocalTxs).toHaveBeenCalledTimes(1)
    expect(mockPromotePendingLocalChangeOutputs).toHaveBeenCalledTimes(1)
    expect(mockRestoreLiveSpendableOutputs).toHaveBeenCalled()
    expect(mockScanLegacyAddress).toHaveBeenCalledTimes(1)
  })

  it('rebuilds change scripts from chain before restoring spendable outputs', async () => {
    mockSweepChangeScripts
      .mockResolvedValueOnce({
        scanned: 80,
        healed: 12,
        quarantined: 0,
        refused: 0,
      })
      .mockResolvedValueOnce({
        scanned: 68,
        healed: 0,
        quarantined: 0,
        refused: 0,
      })

    const { refreshFromChain } = await import('./chainIngest')
    await refreshFromChain({ forceReview: true, announceReceive: false })

    expect(mockSweepChangeScripts).toHaveBeenCalledWith({ fromChain: true })
    expect(mockSweepChangeScripts.mock.invocationCallOrder[0]).toBeLessThan(
      mockRestoreLiveSpendableOutputs.mock.invocationCallOrder[0],
    )
  })

  it('skips heavy maintenance on background refresh', async () => {
    const { refreshFromChain } = await import('./chainIngest')
    await refreshFromChain({ announceReceive: false })

    expect(mockReconcileDualLayerState).not.toHaveBeenCalled()
    expect(mockSweepChangeScripts).not.toHaveBeenCalled()
    expect(mockScanLegacyAddress).toHaveBeenCalledTimes(1)
  })

  it('overlaps the independent steps instead of paying for each in turn', async () => {
    let inFlight = 0
    let peak = 0
    const slow = async <T,>(value: T): Promise<T> => {
      inFlight += 1
      peak = Math.max(peak, inFlight)
      await new Promise((r) => setTimeout(r, 20))
      inFlight -= 1
      return value
    }
    mockReconcileDualLayerState.mockImplementation(() =>
      slow({ checked: 0, mined: 0, failed: 0, orphaned: 0 }),
    )
    mockHealGhostSentItems.mockImplementation(() => slow([]))
    mockPruneMissingOnChainActivity.mockImplementation(() => slow(0))
    mockRehideInputsOfLiveLocalTxs.mockImplementation(() => slow(undefined))

    const { refreshFromChain } = await import('./chainIngest')
    await refreshFromChain({ forceReview: true, announceReceive: false })

    expect(peak).toBeGreaterThan(1)
  })

  it('still scans when one maintenance step throws', async () => {
    mockReconcileDualLayerState.mockRejectedValue(new Error('reconcile exploded'))

    const { refreshFromChain } = await import('./chainIngest')
    const sats = await refreshFromChain({ forceReview: true, announceReceive: false })

    expect(sats).toBe(1000)
    // A failure must stay isolated — the rest of the batch and the scan still run.
    expect(mockHealGhostSentItems).toHaveBeenCalledTimes(1)
    expect(mockRestoreLiveSpendableOutputs).toHaveBeenCalled()
    expect(mockScanLegacyAddress).toHaveBeenCalledTimes(1)
  })

  it('survives every maintenance step failing at once', async () => {
    mockReconcileDualLayerState.mockRejectedValue(new Error('a'))
    mockHealGhostSentItems.mockRejectedValue(new Error('b'))
    mockPruneMissingOnChainActivity.mockRejectedValue(new Error('c'))
    mockRehideInputsOfLiveLocalTxs.mockRejectedValue(new Error('d'))

    const { refreshFromChain } = await import('./chainIngest')

    await expect(refreshFromChain({ announceReceive: false })).resolves.toBe(1000)
    expect(mockScanLegacyAddress).toHaveBeenCalledTimes(1)
  })

  it('forgets healed tips so they can be re-imported', async () => {
    mockHealGhostSentItems.mockResolvedValue(['aa.0', 'bb.1'])

    const { refreshFromChain } = await import('./chainIngest')
    await refreshFromChain({ forceReview: true, announceReceive: false })

    const { forgetOneSatImported } = await import('./oneSatImportGuard')
    expect(forgetOneSatImported).toHaveBeenCalledWith(['aa.0', 'bb.1'])
  })

  // Scan-hidden tips carry no txid, so ghost heal cannot see them. Without
  // its own pass an item hidden by a wrong scan stays gone for a day.
  it('returns tips a scan hid but the chain does not show spent', async () => {
    mockHealScanHiddenSentItems.mockResolvedValue(['cc.0'])

    const { refreshFromChain } = await import('./chainIngest')
    await refreshFromChain({ forceReview: true, announceReceive: false })

    const { forgetOneSatImported } = await import('./oneSatImportGuard')
    expect(forgetOneSatImported).toHaveBeenCalledWith(['cc.0'])
  })

  it('skips maintenance while a send is already waiting', async () => {
    mockShouldYieldChainIngestToSpend.mockReturnValue(true)

    const { refreshFromChain } = await import('./chainIngest')
    await refreshFromChain({ forceReview: true, announceReceive: false })

    expect(mockSweepChangeScripts).not.toHaveBeenCalled()
    expect(mockRestoreLiveSpendableOutputs).not.toHaveBeenCalled()
    expect(mockFetchBalanceSats).not.toHaveBeenCalled()
  })

  it('aborts mid-maintenance for a queued send without waiting on slow siblings', async () => {
    let dualStarted = false
    let dualFinished = false
    mockReconcileDualLayerState.mockImplementation(async () => {
      dualStarted = true
      await new Promise((r) => setTimeout(r, 400))
      dualFinished = true
      return { checked: 0, mined: 0, failed: 0, orphaned: 0 }
    })
    // Raise spend priority shortly after the parallel batch starts.
    mockShouldYieldChainIngestToSpend.mockImplementation(() => dualStarted)

    const started = Date.now()
    const { refreshFromChain } = await import('./chainIngest')
    await refreshFromChain({ forceReview: true, announceReceive: false })
    const elapsed = Date.now() - started

    // Yield race must free the ingest path in ~100ms polls — not the 400ms sibling.
    expect(elapsed).toBeLessThan(350)
    expect(dualFinished).toBe(false)
  })
})

describe('refreshFromChain spendable review', () => {
  beforeEach(() => {
    vi.resetModules()
    resetMaintenanceMocks()
    mockReviewSpendableOutputs.mockReset()
    mockFetchBalanceSats.mockReset()
    mockScanLegacyAddress.mockReset()
    mockClassifyLegacyUtxos.mockReset()
    mockImportOneSatOrdinals.mockReset()
    mockImportLegacyUtxos.mockReset()
    mockClearCollectablesCache.mockReset()
    mockSetSyncHealth.mockReset()
    mockReconcilePendingSends.mockReset()
    mockGetActiveWallet.mockReset()

    mockGetActiveWallet.mockReturnValue({
      chain: 'main',
      address: '1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa',
      wallet: {
        reviewSpendableOutputs: mockReviewSpendableOutputs,
        listOutputs: vi.fn(async () => ({ outputs: [], totalOutputs: 0 })),
      },
    })
    mockFetchBalanceSats.mockResolvedValue(1000)
    mockScanLegacyAddress.mockResolvedValue({
      address: 'addr',
      chain: 'main',
      sats: 0,
      utxos: [],
      source: 'whatsonchain',
    })
    mockClassifyLegacyUtxos.mockResolvedValue({
      funding: [],
      oneSats: [],
      heldOneSats: [],
      heldUneconomical: [],
      pendingTips: [],
    })
  })

  it('scans legacy address before spendable review when forced', async () => {
    const order: string[] = []
    mockReviewSpendableOutputs.mockImplementation(async () => {
      order.push('review')
      return { totalOutputs: 1, outputs: [{ outpoint: 'aa.0', satoshis: 1 }] }
    })
    mockScanLegacyAddress.mockImplementation(async () => {
      order.push('scan')
      return {
        address: 'addr',
        chain: 'main',
        sats: 0,
        utxos: [],
        source: 'whatsonchain',
      }
    })

    const { refreshFromChain } = await import('./chainIngest')
    await refreshFromChain({ forceReview: true, announceReceive: false })

    expect(mockReviewSpendableOutputs).toHaveBeenCalledWith(true, false)
    expect(order).toEqual(['scan', 'review'])
  })

  it('falls back to default-basket review when all-basket filter rejects undefined', async () => {
    mockReviewSpendableOutputs
      .mockRejectedValueOnce(
        new Error(
          'WERR_INVALID_PARAMETER: The args.partial.basketId parameter must be not undefined. Passing undefined as a filter value is not supported — omit the key to skip filtering.',
        ),
      )
      .mockResolvedValueOnce({ totalOutputs: 0, outputs: [] })

    const { refreshFromChain } = await import('./chainIngest')
    const sats = await refreshFromChain({ forceReview: true, announceReceive: false })

    expect(sats).toBe(1000)
    expect(mockReviewSpendableOutputs).toHaveBeenNthCalledWith(1, true, false)
    expect(mockReviewSpendableOutputs).toHaveBeenNthCalledWith(2, false, false)
    expect(mockScanLegacyAddress).toHaveBeenCalled()
  })

  it('survives a spendable audit that throws', async () => {
    const order: string[] = []
    mockReviewSpendableOutputs.mockImplementation(async () => {
      order.push('review')
      throw new Error('provider down')
    })
    mockScanLegacyAddress.mockImplementation(async () => {
      order.push('scan')
      return {
        address: 'addr',
        chain: 'main',
        sats: 0,
        utxos: [],
        source: 'whatsonchain',
      }
    })

    const { refreshFromChain } = await import('./chainIngest')
    const sats = await refreshFromChain({ forceReview: true, announceReceive: false })

    expect(sats).toBe(1000)
    expect(order).toEqual(['scan', 'review'])
    expect(mockClearCollectablesCache).not.toHaveBeenCalled()
  })

  it('throttles background review but still scans', async () => {
    mockReviewSpendableOutputs.mockResolvedValue({ totalOutputs: 0, outputs: [] })

    const { refreshFromChain } = await import('./chainIngest')
    await refreshFromChain({ forceReview: true, announceReceive: false })
    mockReviewSpendableOutputs.mockClear()
    mockScanLegacyAddress.mockClear()

    await refreshFromChain({ announceReceive: false })

    expect(mockReviewSpendableOutputs).not.toHaveBeenCalled()
    expect(mockScanLegacyAddress).toHaveBeenCalled()
  })

  it('skips background review during legacy import grace window', async () => {
    const guard = await import('./legacyImportGuard')
    guard.noteLegacyImportSuccess(1)

    const { refreshFromChain } = await import('./chainIngest')
    await refreshFromChain({ announceReceive: false })

    expect(mockReviewSpendableOutputs).not.toHaveBeenCalled()
    expect(mockScanLegacyAddress).toHaveBeenCalled()
  })

  it('still audits when forced inside the grace window', async () => {
    mockReviewSpendableOutputs.mockResolvedValue({ totalOutputs: 0, outputs: [] })
    const guard = await import('./legacyImportGuard')
    guard.noteLegacyImportSuccess(1)

    const { refreshFromChain } = await import('./chainIngest')
    await refreshFromChain({ forceReview: true, announceReceive: false })

    expect(mockReviewSpendableOutputs).toHaveBeenCalledWith(true, false)
  })

  it('never releases during sync, however hard it is forced', async () => {
    mockReviewSpendableOutputs.mockResolvedValue({
      totalOutputs: 1,
      outputs: [{ outpoint: 'cc.1', satoshis: 4000 }],
    })

    const { refreshFromChain } = await import('./chainIngest')
    await refreshFromChain({ forceReview: true, announceReceive: false })

    // An unindexed output is not a spent output, and releasing is permanent.
    expect(mockReviewSpendableOutputs).toHaveBeenCalledWith(true, false)
    expect(mockReviewSpendableOutputs).not.toHaveBeenCalledWith(true, true)
  })

  it('skips the audit entirely when asked — sends must not pay for it', async () => {
    mockReviewSpendableOutputs.mockResolvedValue({ totalOutputs: 0, outputs: [] })

    const { refreshFromChain } = await import('./chainIngest')
    const sats = await refreshFromChain({ audit: false, announceReceive: false })

    // The audit costs a request per output and only reports, so a spend skips it.
    expect(sats).toBe(1000)
    expect(mockReviewSpendableOutputs).not.toHaveBeenCalled()
    expect(mockScanLegacyAddress).toHaveBeenCalled()
  })

  it('reports unindexed outputs as suspect without condemning them', async () => {
    mockReviewSpendableOutputs.mockResolvedValue({
      totalOutputs: 1,
      outputs: [{ outpoint: 'cc.1', satoshis: 4000 }],
    })

    const { auditSpendableOutputs } = await import('./chainIngest')
    const result = await auditSpendableOutputs(true)

    expect(result).toEqual({ suspect: 1, skipped: false })
  })

  it('skips the audit when this pass swept legacy funding', async () => {
    mockReviewSpendableOutputs.mockResolvedValue({ totalOutputs: 0, outputs: [] })
    mockScanLegacyAddress.mockResolvedValue({
      address: 'addr',
      chain: 'main',
      sats: 5000,
      utxos: [{ outpoint: 'bb.0', txid: 'bb', vout: 0, satoshis: 5000 }],
      source: 'whatsonchain',
    })
    mockClassifyLegacyUtxos.mockResolvedValue({
      funding: [{ outpoint: 'bb.0', txid: 'bb', vout: 0, satoshis: 5000 }],
      oneSats: [],
      heldOneSats: [],
      heldUneconomical: [],
      pendingTips: [],
    })
    const guard = await import('./legacyImportGuard')
    mockImportLegacyUtxos.mockImplementation(async () => {
      // A real sweep marks the outpoint imported, which opens the grace window.
      guard.noteLegacyImportSuccess(1)
      return {
        imported: 1,
        failed: 0,
        errors: [],
        skippedOneSats: 0,
        skippedKnown: 0,
        importedOutpoints: ['bb.0'],
        importedReceipts: [
          { outpoint: 'bb.0', satoshis: 5000, receiveTxid: 'bb', sweepTxid: 'cc' },
        ],
      }
    })

    const { refreshFromChain } = await import('./chainIngest')
    await refreshFromChain({ forceReview: true, announceReceive: false })

    expect(mockReviewSpendableOutputs).not.toHaveBeenCalled()
  })
})

describe('refreshFromChain receive announcement', () => {
  beforeEach(() => {
    vi.resetModules()
    resetMaintenanceMocks()
    mockReviewSpendableOutputs.mockReset()
    mockReviewSpendableOutputs.mockResolvedValue({ totalOutputs: 0, outputs: [] })
    mockFetchBalanceSats.mockReset()
    mockScanLegacyAddress.mockReset()
    mockClassifyLegacyUtxos.mockReset()
    mockImportOneSatOrdinals.mockReset()
    mockImportLegacyUtxos.mockReset()
    mockSetSyncHealth.mockReset()
    mockReconcilePendingSends.mockReset()
    mockGetActiveWallet.mockReset()
    mockGetActiveWallet.mockReturnValue({
      chain: 'main',
      wallet: { reviewSpendableOutputs: mockReviewSpendableOutputs },
    })
    mockScanLegacyAddress.mockResolvedValue({
      address: 'addr',
      chain: 'main',
      sats: 0,
      utxos: [],
      source: 'whatsonchain',
    })
    mockClassifyLegacyUtxos.mockResolvedValue({
      funding: [],
      oneSats: [],
      heldOneSats: [],
      heldUneconomical: [],
      pendingTips: [],
    })
    mockImportLegacyUtxos.mockResolvedValue({
      imported: 0,
      failed: 0,
      errors: [],
      skippedOneSats: 0,
      skippedKnown: 0,
      importedOutpoints: [],
      importedReceipts: [],
    })
  })

  it('does not toast when balance rose from recovery without a new legacy sweep', async () => {
    mockFetchBalanceSats.mockResolvedValueOnce(1_000).mockResolvedValueOnce(5_000)
    const { toastSuccess } = await import('./toast')
    const { refreshFromChain } = await import('./chainIngest')

    await refreshFromChain({ forceReview: true, announceReceive: true })

    expect(toastSuccess).not.toHaveBeenCalled()
  })

  it('toasts only when this pass swept new legacy funding', async () => {
    // before, early publish (funding imported, ahead of NFT work), after
    mockFetchBalanceSats
      .mockResolvedValueOnce(1_000)
      .mockResolvedValueOnce(6_000)
      .mockResolvedValueOnce(6_000)
    mockScanLegacyAddress.mockResolvedValue({
      address: 'addr',
      chain: 'main',
      sats: 5000,
      utxos: [{ outpoint: 'bb.0', txid: 'bb', vout: 0, satoshis: 5000 }],
      source: 'whatsonchain',
    })
    mockClassifyLegacyUtxos.mockResolvedValue({
      funding: [{ outpoint: 'bb.0', txid: 'bb', vout: 0, satoshis: 5000 }],
      oneSats: [],
      heldOneSats: [],
      heldUneconomical: [],
      pendingTips: [],
    })
    mockImportLegacyUtxos.mockResolvedValue({
      imported: 1,
      failed: 0,
      errors: [],
      skippedOneSats: 0,
      skippedKnown: 0,
      importedOutpoints: ['bb.0'],
      importedReceipts: [
        { outpoint: 'bb.0', satoshis: 5000, receiveTxid: 'bb', sweepTxid: 'cc' },
      ],
    })

    const { toastSuccess } = await import('./toast')
    const { refreshFromChain } = await import('./chainIngest')

    await refreshFromChain({ forceReview: true, announceReceive: true })

    expect(toastSuccess).toHaveBeenCalledWith('Payment received', expect.any(String))
  })

  it('skips dependencyHealth network probes on background refresh and probes only on explicit forceReview', async () => {
    const { refreshDependencyHealth } = await import('./dependencyHealth')
    vi.mocked(refreshDependencyHealth).mockClear()
    const { refreshFromChain } = await import('./chainIngest')

    await refreshFromChain({ announceReceive: false })
    expect(refreshDependencyHealth).not.toHaveBeenCalled()

    await refreshFromChain({ forceReview: true, announceReceive: false })
    expect(refreshDependencyHealth).toHaveBeenCalledTimes(1)
  })
})
