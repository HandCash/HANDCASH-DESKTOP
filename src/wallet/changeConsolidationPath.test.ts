import { describe, expect, it } from 'vitest'
import {
  classifyDenominationBucket,
  DENOMINATION_BUCKET_POLICY,
  estimateConsolidationFeeSats,
  MAX_CONSOLIDATION_BATCH,
  MIN_FRAGMENTS_TO_CONSOLIDATE,
  MIN_NET_AFTER_FEE_SATS,
  planBucketOutputAmounts,
  planChangeConsolidation,
  summarizeDenominationInventory,
} from './changeConsolidationPath'

describe('planChangeConsolidation (privacy-preserving denomination inventory)', () => {
  it('classifies satoshi amounts into dust, small, medium, and large buckets', () => {
    expect(classifyDenominationBucket(546)).toBe('dust')
    expect(classifyDenominationBucket(1_000)).toBe('dust')
    expect(classifyDenominationBucket(5_000)).toBe('small')
    expect(classifyDenominationBucket(10_000)).toBe('small')
    expect(classifyDenominationBucket(50_000)).toBe('medium')
    expect(classifyDenominationBucket(100_000)).toBe('medium')
    expect(classifyDenominationBucket(250_000)).toBe('large')
  })

  it('skips when consolidation policy mode is off', () => {
    const plan = planChangeConsolidation({
      mode: 'off',
      fragments: 60,
      totalSats: 600_000,
      utxoSats: Array.from({ length: 60 }, () => 500),
    })
    expect(plan).toMatchObject({ action: 'skip', reason: 'disabled' })
  })

  it('skips a healthy mixed-denomination wallet even above 30 total UTXOs (no deterministic full-pool merge)', () => {
    const utxoSats = [
      ...Array.from({ length: 10 }, () => 500),       // dust (< 20)
      ...Array.from({ length: 12 }, () => 5_000),     // small (< 24)
      ...Array.from({ length: 10 }, () => 50_000),    // medium (< 24)
      ...Array.from({ length: 8 }, () => 500_000),    // large (never auto-merged)
    ]
    const totalSats = utxoSats.reduce((a, b) => a + b, 0)
    const summary = summarizeDenominationInventory(utxoSats)
    expect(summary.dust.count).toBe(10)
    expect(summary.small.count).toBe(12)
    expect(summary.medium.count).toBe(10)
    expect(summary.large.count).toBe(8)

    const plan = planChangeConsolidation({
      fragments: utxoSats.length,
      totalSats,
      utxoSats,
    })
    expect(plan).toEqual({
      action: 'skip',
      reason: 'inventoryHealthy',
      fragments: 40,
      totalSats,
    })
  })

  it('never auto-merges unrelated large UTXOs in default inventory mode', () => {
    const utxoSats = Array.from({ length: 50 }, () => 250_000)
    const plan = planChangeConsolidation({
      fragments: utxoSats.length,
      totalSats: utxoSats.reduce((a, b) => a + b, 0),
      utxoSats,
    })
    expect(plan).toMatchObject({ action: 'skip', reason: 'inventoryHealthy' })
  })

  it('trims only excessive dust into denomination-preserving outputs while preserving small/medium/large UTXOs', () => {
    const dustCount = DENOMINATION_BUCKET_POLICY.dust.triggerCount + 10 // 30 dust
    const utxoSats = [
      ...Array.from({ length: dustCount }, () => 500),
      ...Array.from({ length: 6 }, () => 5_000),
      ...Array.from({ length: 4 }, () => 500_000),
    ]
    const totalSats = utxoSats.reduce((a, b) => a + b, 0)
    const plan = planChangeConsolidation({
      fragments: utxoSats.length,
      totalSats,
      utxoSats,
    })
    expect(plan.action).toBe('consolidateBucket')
    if (plan.action !== 'consolidateBucket') return
    expect(plan.bucket).toBe('dust')
    expect(plan.fragments).toBeLessThanOrEqual(MAX_CONSOLIDATION_BATCH)
    // Excess = 30 - 4 = 26 -> capped at MAX_CONSOLIDATION_BATCH (24)
    expect(plan.fragments).toBe(MAX_CONSOLIDATION_BATCH)
    expect(plan.preservedFragments).toBe(utxoSats.length - plan.fragments)
    expect(plan.batchSats).toBe(plan.fragments * 500)
    expect(plan.outputAmounts.length).toBeGreaterThanOrEqual(2)
    expect(plan.outputAmounts.reduce((a, b) => a + b, 0)).toBe(plan.netSats)
    expect(plan.batchSats - plan.estFeeSats).toBe(plan.netSats)
  })

  it('trims excessive small UTXOs into multiple varied outputs while keeping target small inventory', () => {
    const smallCount = DENOMINATION_BUCKET_POLICY.small.triggerCount + 6 // 30 small
    const utxoSats = Array.from({ length: smallCount }, () => 5_000)
    const plan = planChangeConsolidation({
      fragments: utxoSats.length,
      totalSats: smallCount * 5_000,
      utxoSats,
    })
    expect(plan.action).toBe('consolidateBucket')
    if (plan.action !== 'consolidateBucket') return
    expect(plan.bucket).toBe('small')
    expect(plan.fragments).toBe(smallCount - DENOMINATION_BUCKET_POLICY.small.keepCount)
    expect(plan.preservedFragments).toBe(DENOMINATION_BUCKET_POLICY.small.keepCount)
    expect(plan.outputAmounts.length).toBeGreaterThanOrEqual(2)
    expect(new Set(plan.outputAmounts).size).toBeGreaterThan(1) // varied, non-identical outputs
    expect(plan.outputAmounts.reduce((a, b) => a + b, 0)).toBe(plan.netSats)
  })

  it('skips when the pool has too few fragments', () => {
    const plan = planChangeConsolidation({
      fragments: 10,
      totalSats: 50_000,
      utxoSats: Array.from({ length: 10 }, () => 5_000),
    })
    expect(plan).toEqual({
      action: 'skip',
      reason: 'tooFewFragments',
      fragments: 10,
      totalSats: 50_000,
    })
  })

  it('skips when dust fragments cannot cover the fee plus net floor', () => {
    const utxoSats = Array.from({ length: 24 }, () => 10)
    const plan = planChangeConsolidation({
      fragments: utxoSats.length,
      totalSats: 240,
      utxoSats,
    })
    expect(plan.action).toBe('skip')
    if (plan.action === 'skip') expect(plan.reason).toBe('belowFeeFloor')
  })

  it('skips while any fragment belongs to a transaction the chain has not decided', () => {
    const utxoSats = Array.from({ length: 30 }, () => 5_000)
    const plan = planChangeConsolidation({
      fragments: utxoSats.length,
      totalSats: 150_000,
      utxoSats,
      unsettledFragments: 1,
    })
    expect(plan.action).toBe('skip')
    if (plan.action === 'skip') expect(plan.reason).toBe('unsettledChange')
  })

  it('allows opt-in aggressive full-pool consolidation only when explicitly selected', () => {
    const fragments = MIN_FRAGMENTS_TO_CONSOLIDATE
    const estFee = estimateConsolidationFeeSats(fragments, 1)
    const totalSats = estFee + MIN_NET_AFTER_FEE_SATS + 1
    const plan = planChangeConsolidation({ mode: 'aggressive', fragments, totalSats })
    expect(plan).toEqual({
      action: 'consolidateFullPool',
      fragments,
      totalSats,
      estFeeSats: estFee,
    })
  })

  it('fee estimate grows with input count and output count', () => {
    expect(estimateConsolidationFeeSats(100, 1)).toBeGreaterThan(
      estimateConsolidationFeeSats(30, 1),
    )
    expect(estimateConsolidationFeeSats(20, 3)).toBeGreaterThan(
      estimateConsolidationFeeSats(20, 1),
    )
  })

  it('planBucketOutputAmounts always sums to netSats and strictly reduces output count', () => {
    for (const [bucket, net, inputs] of [
      ['dust', 11_500, 20],
      ['small', 105_000, 22],
      ['medium', 450_000, 18],
      ['dust', 1_500, 10],
    ] as const) {
      const outs = planBucketOutputAmounts(bucket, net, inputs)
      expect(outs.length).toBeGreaterThanOrEqual(1)
      expect(outs.length).toBeLessThan(inputs)
      expect(outs.reduce((a, b) => a + b, 0)).toBe(net)
    }
  })

  it('normalizes junk input to a closed skip rather than throwing', () => {
    const plan = planChangeConsolidation({
      fragments: Number.NaN,
      totalSats: Number.NaN,
    })
    expect(plan).toEqual({
      action: 'skip',
      reason: 'tooFewFragments',
      fragments: 0,
      totalSats: 0,
    })
  })
})
