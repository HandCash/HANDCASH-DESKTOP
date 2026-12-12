/**
 * Explicit change-consolidation vocabulary (privacy-preserving denomination
 * inventory + opt-in aggressive sweep).
 *
 * Unconditional full-pool consolidation merges every unrelated received UTXO
 * into a single on-chain output (exposing common-input-ownership across the
 * entire wallet and destroying small/medium denominations so the next spend
 * reveals the full balance).
 *
 * Default mode (`inventory`) preserves healthy small, medium, and large
 * denominations and only trims excessive fragmentation *within a single
 * overcrowded bucket* in bounded batches, producing denomination-preserving
 * outputs rather than collapsing the whole wallet into one coin. Full-pool
 * consolidation (`aggressive`) is strictly opt-in.
 *
 * Same tagged-union pattern as `LegacySweepPath` / `TipKind` / `SendPath`
 * (`.cursor/rules/explicit-wallet-paths.mdc`): a future change cannot silently
 * start moving coins on a bare `count > N` test, and it can never touch assets.
 */

/** Managed-change input bytes: 32 txid + 4 vout + 1 len + 107 unlock + 4 seq. */
const CONSOLIDATE_INPUT_BYTES = 148
/** Transaction header (version + vin/vout varints + locktime). */
const CONSOLIDATE_TX_HEADER_BYTES = 10
/** Single P2PKH output bytes: 8 value + 1 len + 25 script. */
const CONSOLIDATE_OUTPUT_BYTES = 34
/** ARC's published `miningFee` (`GET /v1/policy`): 100 satoshis per 1000 bytes. */
const CONSOLIDATE_FEE_SATS_PER_KB = 100

/**
 * Opt-in aggressive-mode threshold: below this the toolbox's own gradual pool
 * management keeps selection fast enough.
 */
export const MIN_FRAGMENTS_TO_CONSOLIDATE = 30

/**
 * Refuse to consolidate a nearly-empty fragmented pool: after the fee there
 * must be meaningful net value remaining.
 */
export const MIN_NET_AFTER_FEE_SATS = 1_000

/** Upper bounds for managed-change denomination buckets (satoshis). */
export const DUST_BUCKET_MAX_SATS = 1_000
export const SMALL_BUCKET_MAX_SATS = 10_000
export const MEDIUM_BUCKET_MAX_SATS = 100_000

/** Maximum inputs merged in a single privacy-preserving bucket pass. */
export const MAX_CONSOLIDATION_BATCH = 24

/** Minimum satoshis for each replacement output created by bucket rebalancing. */
export const MIN_CONSOLIDATED_OUTPUT_SATS = 1_000

export type ConsolidationPolicyMode = 'inventory' | 'aggressive' | 'off'

export const DEFAULT_CONSOLIDATION_POLICY_MODE: ConsolidationPolicyMode = 'inventory'

export type DenominationBucket = 'dust' | 'small' | 'medium' | 'large'
export type ConsolidatableBucket = 'dust' | 'small' | 'medium'

export type BucketInventoryRule = Readonly<{
  /** Minimum UTXOs in this bucket before background trimming triggers. */
  triggerCount: number
  /** Useful denominations preserved untouched in this bucket. */
  keepCount: number
}>

/**
 * Per-bucket inventory rules for default privacy-preserving mode.
 *
 * - `dust` (<= 1,000 sats): trims excessive dust once >= 20 accumulate, keeping 4.
 * - `small` (1,001..10,000 sats): preserves 8 useful small coins; trims only >= 24.
 * - `medium` (10,001..100,000 sats): preserves 6 useful medium coins; trims only >= 24.
 * - `large` (> 100,000 sats): never auto-merged so unrelated large receives stay unlinked.
 */
export const DENOMINATION_BUCKET_POLICY: Readonly<Record<DenominationBucket, BucketInventoryRule>> =
  Object.freeze({
    dust: Object.freeze({ triggerCount: 20, keepCount: 4 }),
    small: Object.freeze({ triggerCount: 24, keepCount: 8 }),
    medium: Object.freeze({ triggerCount: 24, keepCount: 6 }),
    large: Object.freeze({
      triggerCount: Number.POSITIVE_INFINITY,
      keepCount: Number.POSITIVE_INFINITY,
    }),
  })

export type DenominationBucketSummary = {
  count: number
  totalSats: number
}

export type DenominationInventory = Record<DenominationBucket, DenominationBucketSummary>

export function isConsolidationPolicyMode(value: unknown): value is ConsolidationPolicyMode {
  return value === 'inventory' || value === 'aggressive' || value === 'off'
}

export function classifyDenominationBucket(satoshis: number): DenominationBucket {
  const sats = Math.max(0, Math.floor(Number(satoshis) || 0))
  if (sats <= DUST_BUCKET_MAX_SATS) return 'dust'
  if (sats <= SMALL_BUCKET_MAX_SATS) return 'small'
  if (sats <= MEDIUM_BUCKET_MAX_SATS) return 'medium'
  return 'large'
}

export function summarizeDenominationInventory(
  utxoSats: readonly number[],
): DenominationInventory {
  const summary: DenominationInventory = {
    dust: { count: 0, totalSats: 0 },
    small: { count: 0, totalSats: 0 },
    medium: { count: 0, totalSats: 0 },
    large: { count: 0, totalSats: 0 },
  }
  for (const raw of utxoSats) {
    const sats = Math.floor(Number(raw) || 0)
    if (sats <= 1) continue
    const bucket = classifyDenominationBucket(sats)
    summary[bucket].count += 1
    summary[bucket].totalSats += sats
  }
  return summary
}

/** Estimated ARC fee to spend `fragments` inputs into `outputs` P2PKH outputs. */
export function estimateConsolidationFeeSats(fragments: number, outputs = 1): number {
  const inputs = Math.max(0, Math.floor(Number(fragments) || 0))
  const outCount = Math.max(1, Math.floor(Number(outputs) || 1))
  const bytes =
    inputs * CONSOLIDATE_INPUT_BYTES +
    CONSOLIDATE_TX_HEADER_BYTES +
    outCount * CONSOLIDATE_OUTPUT_BYTES
  return Math.ceil((bytes * CONSOLIDATE_FEE_SATS_PER_KB) / 1000)
}

/**
 * Split a consolidated bucket batch into 1–3 varied denomination-preserving
 * outputs so we do not collapse everything into one uniform or whale UTXO.
 * Strictly reduces UTXO count (`outputAmounts.length < inputCount`) and sums
 * exactly to `netSats`.
 */
export function planBucketOutputAmounts(
  bucket: ConsolidatableBucket,
  netSats: number,
  inputCount: number,
): number[] {
  const total = Math.max(0, Math.floor(Number(netSats) || 0))
  const maxOutputs = Math.max(1, Math.min(3, Math.floor(Number(inputCount) || 1) - 1))
  if (total <= 0 || maxOutputs <= 1) return [total]

  const targetPerOutput =
    bucket === 'dust' ? 5_000 : bucket === 'small' ? 25_000 : 150_000
  const minForSplit =
    bucket === 'dust' ? 8_000 : bucket === 'small' ? 10_000 : 40_000

  let desired = Math.floor(total / targetPerOutput)
  if (total >= minForSplit && desired < 2) desired = 2
  desired = Math.max(1, Math.min(maxOutputs, desired))

  if (desired === 3) {
    const first = Math.floor(total * 0.25)
    const second = Math.floor(total * 0.35)
    const third = total - first - second
    if (
      first >= MIN_CONSOLIDATED_OUTPUT_SATS &&
      second >= MIN_CONSOLIDATED_OUTPUT_SATS &&
      third >= MIN_CONSOLIDATED_OUTPUT_SATS
    ) {
      return [first, second, third]
    }
    desired = 2
  }

  if (desired === 2) {
    const first = Math.floor(total * 0.38)
    const second = total - first
    if (
      first >= MIN_CONSOLIDATED_OUTPUT_SATS &&
      second >= MIN_CONSOLIDATED_OUTPUT_SATS
    ) {
      return [first, second]
    }
  }

  return [total]
}

export type ConsolidationSkipReason =
  | 'disabled'
  | 'tooFewFragments'
  | 'inventoryHealthy'
  | 'belowFeeFloor'
  | 'unsettledChange'

export type ChangeConsolidationStats = {
  /** Spendable managed-change outputs (never item or token baskets). */
  fragments: number
  /** Sum of their satoshis. */
  totalSats: number
  /**
   * Fragments whose own transaction the chain has not solidified yet
   * (`unproven` / `sending` / `nosend` …). A consolidation is an optimisation
   * of settled state; chaining it on a parent still in flight only deepens what
   * one failed parent can take down.
   */
  unsettledFragments?: number
  /**
   * Individual spendable managed-change UTXO amounts for denomination-bucketed
   * planning. When omitted in `inventory` mode, uniform fragments are inferred.
   */
  utxoSats?: readonly number[]
  /** Active consolidation policy mode (defaults to privacy-preserving `inventory`). */
  mode?: ConsolidationPolicyMode
}

/**
 * Exhaustive answer to "should the background pass consolidate change now?"
 *
 * `consolidateBucket` trims only excess fragments from one overcrowded bucket
 * into denomination-preserving outputs; `consolidateFullPool` runs only when
 * the user explicitly opts into `aggressive` mode; every `skip` leaves the
 * pool untouched.
 */
export type ChangeConsolidationPlan =
  | {
      action: 'consolidateBucket'
      bucket: ConsolidatableBucket
      fragments: number
      totalSats: number
      batchSats: number
      estFeeSats: number
      netSats: number
      outputAmounts: number[]
      preservedFragments: number
    }
  | {
      action: 'consolidateFullPool'
      fragments: number
      totalSats: number
      estFeeSats: number
    }
  | {
      action: 'skip'
      reason: ConsolidationSkipReason
      fragments: number
      totalSats: number
    }

const BUCKET_PRIORITY: readonly ConsolidatableBucket[] = ['dust', 'small', 'medium']

function normalizeUtxoList(stats: ChangeConsolidationStats, fragments: number, totalSats: number): number[] {
  if (Array.isArray(stats.utxoSats)) {
    return stats.utxoSats
      .map((v) => Math.floor(Number(v) || 0))
      .filter((sats) => sats > 1)
  }
  if (fragments <= 0 || totalSats <= 1) return []
  const avg = Math.floor(totalSats / fragments)
  if (avg <= 1) return []
  return Array.from({ length: fragments }, () => avg)
}

/**
 * Classify once. Callers must not invent a parallel `fragments > N` test — that
 * is how a future change could start moving coins on a bare count.
 */
export function planChangeConsolidation(
  stats: ChangeConsolidationStats,
): ChangeConsolidationPlan {
  const mode: ConsolidationPolicyMode = isConsolidationPolicyMode(stats.mode)
    ? stats.mode
    : DEFAULT_CONSOLIDATION_POLICY_MODE
  const utxos = normalizeUtxoList(stats, Math.max(0, Math.floor(Number(stats.fragments) || 0)), Math.max(0, Math.floor(Number(stats.totalSats) || 0)))
  const fragments = Array.isArray(stats.utxoSats)
    ? utxos.length
    : Math.max(0, Math.floor(Number(stats.fragments) || 0))
  const totalSats = Array.isArray(stats.utxoSats)
    ? utxos.reduce((sum, s) => sum + s, 0)
    : Math.max(0, Math.floor(Number(stats.totalSats) || 0))

  if (mode === 'off') {
    return { action: 'skip', reason: 'disabled', fragments, totalSats }
  }

  const unsettled = Math.max(0, Math.floor(Number(stats.unsettledFragments) || 0))

  if (mode === 'aggressive') {
    if (fragments < MIN_FRAGMENTS_TO_CONSOLIDATE) {
      return { action: 'skip', reason: 'tooFewFragments', fragments, totalSats }
    }
    if (unsettled > 0) {
      return { action: 'skip', reason: 'unsettledChange', fragments, totalSats }
    }
    const estFeeSats = estimateConsolidationFeeSats(fragments, 1)
    if (totalSats <= estFeeSats + MIN_NET_AFTER_FEE_SATS) {
      return { action: 'skip', reason: 'belowFeeFloor', fragments, totalSats }
    }
    return { action: 'consolidateFullPool', fragments, totalSats, estFeeSats }
  }

  // Privacy-preserving default (`inventory`): evaluate per-denomination buckets.
  const byBucket: Record<DenominationBucket, number[]> = {
    dust: [],
    small: [],
    medium: [],
    large: [],
  }
  for (const sats of utxos) {
    byBucket[classifyDenominationBucket(sats)].push(sats)
  }

  let sawOvercrowded = false
  let sawBelowFeeFloor = false

  for (const bucket of BUCKET_PRIORITY) {
    const rule = DENOMINATION_BUCKET_POLICY[bucket]
    const entries = byBucket[bucket]
    if (entries.length < rule.triggerCount) continue
    sawOvercrowded = true

    if (unsettled > 0) {
      return { action: 'skip', reason: 'unsettledChange', fragments, totalSats }
    }

    const excess = entries.length - rule.keepCount
    const batchCount = Math.min(MAX_CONSOLIDATION_BATCH, excess)
    if (batchCount < 2) continue

    // Pick only the smallest excess coins inside this single bucket.
    const sorted = [...entries].sort((a, b) => a - b)
    const selected = sorted.slice(0, batchCount)
    const batchSats = selected.reduce((sum, s) => sum + s, 0)

    const fee1 = estimateConsolidationFeeSats(batchCount, 1)
    if (batchSats <= fee1 + MIN_NET_AFTER_FEE_SATS) {
      sawBelowFeeFloor = true
      continue
    }

    let outputAmounts = planBucketOutputAmounts(bucket, batchSats - fee1, batchCount)
    let estFeeSats = estimateConsolidationFeeSats(batchCount, outputAmounts.length)
    if (batchSats <= estFeeSats + MIN_NET_AFTER_FEE_SATS) {
      sawBelowFeeFloor = true
      continue
    }
    outputAmounts = planBucketOutputAmounts(bucket, batchSats - estFeeSats, batchCount)
    estFeeSats = estimateConsolidationFeeSats(batchCount, outputAmounts.length)
    const netSats = batchSats - estFeeSats
    if (netSats <= MIN_NET_AFTER_FEE_SATS) {
      sawBelowFeeFloor = true
      continue
    }
    outputAmounts = planBucketOutputAmounts(bucket, netSats, batchCount)

    return {
      action: 'consolidateBucket',
      bucket,
      fragments: batchCount,
      totalSats,
      batchSats,
      estFeeSats,
      netSats,
      outputAmounts,
      preservedFragments: fragments - batchCount,
    }
  }

  if (sawBelowFeeFloor) {
    return { action: 'skip', reason: 'belowFeeFloor', fragments, totalSats }
  }
  if (!sawOvercrowded) {
    const minTrigger = DENOMINATION_BUCKET_POLICY.dust.triggerCount
    return {
      action: 'skip',
      reason: fragments < minTrigger ? 'tooFewFragments' : 'inventoryHealthy',
      fragments,
      totalSats,
    }
  }
  return { action: 'skip', reason: 'inventoryHealthy', fragments, totalSats }
}
