import { errorText } from './errorText'
import { getActiveWallet } from './session'
import { isAssetFilingBasket } from './assetBaskets'

/**
 * Background change consolidation (privacy-preserving denomination inventory
 * by default; full-pool collapse opt-in only).
 *
 * Unconditionally sweeping every spendable UTXO into one output links unrelated
 * receives on-chain via common-input-ownership and destroys useful small/medium
 * denominations. By default (`inventory` mode), this pass keeps healthy small,
 * medium, and large UTXOs intact and only trims excessive fragmentation inside
 * a single overcrowded bucket in bounded batches into denomination-preserving
 * outputs. Users who explicitly opt into `aggressive` mode may still collapse
 * the full pool into one output via `MAX_POSSIBLE_SATOSHIS`.
 *
 * Safety (mirrors `.cursor/rules/explicit-wallet-paths.mdc`):
 * - The decision is a tagged union ({@link planChangeConsolidation}) — never a
 *   bare `count > N`.
 * - Only spendable managed change is selected. Assets (items and tokens) live in
 *   their own baskets and are never touched.
 * - Runs in the exclusive spend region ({@link runExclusiveSpend}), is
 *   single-flight idempotent, yields when a spend is waiting, is rate-limited
 *   by cooldown, and fails closed.
 */
import { createNonce, P2PKH, PublicKey } from '@bsv/sdk'
import {
  bumpBalanceAfterHeal,
  invalidateBalanceReads,
  type ActiveWallet,
} from './session'
import { beginSelfFundsRewrite } from './selfFundsRewrite'
import { assertOnlineForPayment } from './paymentPolicy'
import { runExclusiveSpend } from './spendGuard'
import { activeAccountSpendRefusal } from './vaultAccountHolding'
import {
  getSpendPriorityDepth,
  getWalletCoordinatorSnapshot,
  isRecomposeCoordinatorActive,
  shouldYieldChainIngestToSpend,
} from './walletCoordinator'
import { withVisibleOnChainBeef } from './legacyBeef'
import { sealSpentInputsOfSignedTx } from './staleOutputRelease'
import { scheduleHistoryBackupPush } from './deviceSync'
import {
  BRC29_PROTOCOL_ID,
  atomicBeefFromCreateAction,
} from './sendBrc29Payment'
import {
  DEFAULT_CONSOLIDATION_POLICY_MODE,
  isConsolidationPolicyMode,
  planChangeConsolidation,
  type ChangeConsolidationPlan,
  type ChangeConsolidationStats,
  type ConsolidatableBucket,
  type ConsolidationPolicyMode,
} from './changeConsolidationPath'
import { LIVE_LOCAL_TX_STATUSES, failOrphanedLocalTxs } from './localTxClosure'
import { durableGetItem, durableSetItem } from './durableStorage.js'
import { storageRegistry } from '../storage/registry'

/**
 * Mirror of wallet-toolbox `generateChange.maxPossibleSatoshis`. Used ONLY when
 * the user explicitly opts into `aggressive` full-pool consolidation.
 */
export const MAX_POSSIBLE_SATOSHIS = 2_099_999_999_999_999

/** Do not attempt more than once per this interval (success or failure). */
const CONSOLIDATION_COOLDOWN_MS = 10 * 60_000
const ENUM_PAGE = 500
const ENUM_MAX_PAGES = 20

let lastConsolidationAttemptAt = 0
let consolidationInFlight = false

/** Test-only — reset the cooldown and single-flight latch between cases. */
export function __resetConsolidationCooldownForTests(): void {
  lastConsolidationAttemptAt = 0
  consolidationInFlight = false
}

/** Read the active UTXO consolidation policy mode (defaults to privacy-preserving `inventory`). */
export function getConsolidationPolicyMode(): ConsolidationPolicyMode {
  const raw = durableGetItem(storageRegistry.consolidationPolicy.key)
  return isConsolidationPolicyMode(raw) ? raw : DEFAULT_CONSOLIDATION_POLICY_MODE
}

/** Persist the UTXO consolidation policy mode (`inventory` | `aggressive` | `off`). */
export function setConsolidationPolicyMode(mode: ConsolidationPolicyMode): void {
  if (!isConsolidationPolicyMode(mode)) return
  durableSetItem(storageRegistry.consolidationPolicy.key, mode)
}

export type ConsolidationOutcome =
  | {
      ran: true
      txid: string
      fragments: number
      mode: 'inventory' | 'aggressive'
      bucket?: ConsolidatableBucket
      outputsCreated: number
    }
  | {
      ran: false
      reason:
        | 'disabled'
        | 'inFlight'
        | 'cooldown'
        | 'spendPending'
        | 'locked'
        | 'heldElsewhere'
        | 'offline'
        | 'noStorage'
        | 'tooFewFragments'
        | 'inventoryHealthy'
        | 'belowFeeFloor'
        | 'unsettledChange'
        | 'error'
    }

type OutputRow = {
  outputId?: number
  satoshis?: number
  change?: boolean
  basket?: string
  transactionId?: number
}

type TxRow = { transactionId?: number }

type DerivedSelfOutput = {
  satoshis: number
  lockingScript: string
  derivationPrefix: string
  derivationSuffix: string
  outputDescription: string
}

/**
 * Enumerate spendable managed-change outputs and their satoshi denominations
 * in a single storage session.
 *
 * Assets are excluded twice over: the loop skips the item and token baskets,
 * and only outputs flagged `change: true` (managed change) are counted. A
 * received 1-sat tip is neither.
 */
async function countConsolidatableChange(
  active: ActiveWallet,
  mode: ConsolidationPolicyMode,
): Promise<ChangeConsolidationStats | null> {
  const storage = active.wallet?.storage
  if (!storage?.runAsStorageProvider) return null
  try {
    return await storage.runAsStorageProvider(async (activeSp) => {
      const sp = activeSp as {
        findOutputs?: (args: unknown) => Promise<OutputRow[] | undefined>
        findTransactions?: (args: unknown) => Promise<TxRow[] | undefined>
      }
      if (typeof sp.findOutputs !== 'function') return null

      // Local transactions the chain has not decided. Without this answer the
      // pool cannot be called settled, so the pass stands down (fail closed).
      if (typeof sp.findTransactions !== 'function') return null
      const unsettledTxIds = new Set<number>()
      for (const status of LIVE_LOCAL_TX_STATUSES) {
        let afterTransactionId: number | undefined
        for (let page = 0; page < ENUM_MAX_PAGES; page += 1) {
          const batch =
            (await sp.findTransactions({
              partial: { status },
              noRawTx: true,
              paged: { limit: ENUM_PAGE, offset: page * ENUM_PAGE },
              ...(afterTransactionId != null ? { afterTransactionId } : {}),
            })) ?? []
          for (const row of batch) {
            const id = Number(row.transactionId)
            if (Number.isFinite(id) && id > 0) unsettledTxIds.add(id)
          }
          if (batch.length < ENUM_PAGE) break
          const lastId = Number(batch[batch.length - 1]?.transactionId)
          afterTransactionId = Number.isSafeInteger(lastId) && lastId > 0 ? lastId : undefined
        }
      }

      let fragments = 0
      let totalSats = 0
      let unsettledFragments = 0
      const utxoSats: number[] = []
      let afterOutputId: number | undefined
      for (let page = 0; page < ENUM_MAX_PAGES; page += 1) {
        let batch: OutputRow[] = []
        try {
          batch =
            (await sp.findOutputs({
              partial: { spendable: true, change: true },
              paged: { limit: ENUM_PAGE, offset: page * ENUM_PAGE },
              ...(afterOutputId != null ? { afterOutputId } : {}),
            })) ?? []
        } catch {
          batch =
            (await sp.findOutputs({
              partial: { spendable: true },
              paged: { limit: ENUM_PAGE, offset: page * ENUM_PAGE },
              ...(afterOutputId != null ? { afterOutputId } : {}),
            })) ?? []
        }
        if (!batch.length) break
        const lastId = Number(batch[batch.length - 1]?.outputId)
        afterOutputId = Number.isSafeInteger(lastId) && lastId > 0 ? lastId : undefined

        for (const row of batch) {
          if (row.change !== true) continue
          const basket = String(row.basket ?? '').toLowerCase()
          if (isAssetFilingBasket(basket)) continue
          const sats = Math.floor(Number(row.satoshis) || 0)
          if (sats <= 1) continue
          fragments += 1
          totalSats += sats
          utxoSats.push(sats)
          const txId = Number(row.transactionId)
          if (Number.isFinite(txId) && unsettledTxIds.has(txId)) unsettledFragments += 1
        }
        if (batch.length < ENUM_PAGE) break
      }
      return { fragments, totalSats, unsettledFragments, utxoSats, mode }
    })
  } catch (err) {
    console.warn('[consolidate] enumerate change failed', err)
    return null
  }
}

async function deriveSelfOutput(
  active: ActiveWallet,
  satoshis: number,
  outputDescription: string,
): Promise<DerivedSelfOutput> {
  const [derivationPrefix, derivationSuffix] = await Promise.all([
    createNonce(active.wallet, 'self'),
    createNonce(active.wallet, 'self'),
  ])
  const keyID = `${derivationPrefix} ${derivationSuffix}`
  const { publicKey } = await active.wallet.getPublicKey({
    protocolID: BRC29_PROTOCOL_ID,
    keyID,
    counterparty: active.identityKey,
  })
  if (typeof publicKey !== 'string' || !publicKey.trim()) {
    throw new Error('Failed to derive self key for change consolidation')
  }
  const address = PublicKey.fromString(publicKey).toAddress(
    active.chain === 'main' ? 'mainnet' : 'testnet',
  )
  const lockingScript = new P2PKH().lock(address).toHex()
  return {
    satoshis,
    lockingScript,
    derivationPrefix,
    derivationSuffix,
    outputDescription,
  }
}

type ExecutableConsolidationPlan = Exclude<ChangeConsolidationPlan, { action: 'skip' }>

/**
 * Sign, broadcast and internalize a silent self-consolidation transaction
 * matching `plan`.
 *
 * - `consolidateBucket` creates bounded denomination-preserving outputs (never
 *   sweeping the full wallet with `MAX_POSSIBLE_SATOSHIS`).
 * - `consolidateFullPool` (opt-in `aggressive` mode only) collapses the pool
 *   into a single `MAX_POSSIBLE_SATOSHIS` output.
 */
async function runSelfConsolidation(plan: ExecutableConsolidationPlan): Promise<string> {
  return runExclusiveSpend(async () => {
    assertOnlineForPayment()
    const active = getActiveWallet()
    if (!active) throw new Error('Wallet locked')

    const { releaseStuckNosends } = await import('./actionReview')
    await releaseStuckNosends(active)

    const selfOutputs: DerivedSelfOutput[] =
      plan.action === 'consolidateFullPool'
        ? [await deriveSelfOutput(active, MAX_POSSIBLE_SATOSHIS, 'Consolidated change')]
        : await Promise.all(
            plan.outputAmounts.map((amount, idx) =>
              deriveSelfOutput(
                active,
                amount,
                `Rebalanced ${plan.bucket} change #${idx + 1}`,
              ),
            ),
          )

    const labels =
      plan.action === 'consolidateBucket'
        ? ['handcash-consolidate', `handcash-consolidate-${plan.bucket}`]
        : ['handcash-consolidate', 'handcash-consolidate-full']

    const createActionArgs = {
      description:
        plan.action === 'consolidateBucket'
          ? `Rebalance ${plan.bucket} change inventory`
          : 'Consolidate change',
      labels,
      outputs: selfOutputs.map((out) => ({
        lockingScript: out.lockingScript,
        satoshis: out.satoshis,
        outputDescription: out.outputDescription,
        customInstructions: JSON.stringify({
          derivationPrefix: out.derivationPrefix,
          derivationSuffix: out.derivationSuffix,
          payee: active.identityKey,
        }),
      })),
      options: {
        randomizeOutputs: false as const,
        signAndProcess: true as const,
        acceptDelayedBroadcast: true as const,
        trustSelf: 'known' as const,
      },
    }

    let result: Awaited<ReturnType<typeof active.wallet.createAction>>
    try {
      result = await active.wallet.createAction(createActionArgs)
    } catch (firstErr) {
      const { isIteratorCrashError, isReviewActionsError, recoverFromReviewActions } =
        await import('./actionReview')
      if (!isIteratorCrashError(firstErr) && !isReviewActionsError(firstErr)) {
        throw firstErr
      }
      console.warn(
        '[consolidate] createAction poison — repairing and retrying once',
        errorText(firstErr),
      )
      await recoverFromReviewActions({ err: firstErr, active })
      result = await active.wallet.createAction(createActionArgs)
    }

    const realTxid = (result as { txid?: string })?.txid
    const atomicBeef = atomicBeefFromCreateAction(result)
    const sendWith = (result as { sendWithResults?: Array<{ status?: string }> })
      .sendWithResults
    const { sendWithHasFailure } = await import('./actionReview')
    if (sendWithHasFailure(sendWith) || !realTxid) {
      const { formatReviewActionsError, recoverFromReviewActions } = await import(
        './actionReview'
      )
      await recoverFromReviewActions({
        err: { name: 'WERR_REVIEW_ACTIONS', sendWithResults: sendWith, txid: realTxid },
        active,
      })
      throw new Error(
        formatReviewActionsError({ sendWithResults: sendWith, reviewActionResults: [] }),
      )
    }

    const txid = realTxid
    const endRewrite = beginSelfFundsRewrite()
    try {
      return await internalizeConsolidated({
        active,
        txid,
        atomicBeef,
        selfOutputs,
      })
    } finally {
      endRewrite()
      invalidateBalanceReads(active.wallet)
      bumpBalanceAfterHeal()
    }
  }, undefined, { background: true })
}

/**
 * Broadcast the signed consolidation, then take its replacement outputs back as
 * managed change. Split out so the funds-rewrite window has one exit.
 */
async function internalizeConsolidated(args: {
  active: ActiveWallet
  txid: string
  atomicBeef: number[] | undefined
  selfOutputs: readonly DerivedSelfOutput[]
}): Promise<string> {
  const { active, txid, atomicBeef, selfOutputs } = args
  await sealSpentInputsOfSignedTx(txid, atomicBeef)
  const { releaseSealedInputsOfUnsentTx } = await import('./staleOutputRelease')
  if (!atomicBeef?.length) {
    await releaseSealedInputsOfUnsentTx(txid, atomicBeef)
    throw new Error('Consolidate signed but no transaction body was returned')
  }
  const { submitAtomicBeefToMiners } = await import('./minerSubmit')
  const miner = await submitAtomicBeefToMiners(txid, atomicBeef)
  const { spvVerifiedHere } = await import('./spvPackage')
  if (!spvVerifiedHere(txid)) {
    if (miner.kind === 'queued' && miner.reason === 'unverified') {
      await releaseSealedInputsOfUnsentTx(txid, atomicBeef)
      throw new Error('Consolidate did not verify — nothing was sent')
    }
    console.warn(
      `[consolidate] ${txid.slice(0, 12)} ${miner.kind} before SPV — inputs stay sealed until it lands or is proven dead`,
    )
    throw new Error('Consolidate queued before it could be verified — inputs stay sealed')
  }

  if (atomicBeef?.length) {
    await withVisibleOnChainBeef(() =>
      active.wallet.internalizeAction({
        tx: atomicBeef,
        description: 'Consolidated change',
        labels: ['handcash-consolidate'],
        outputs: selfOutputs.map((out, outputIndex) => ({
          outputIndex,
          protocol: 'wallet payment' as const,
          paymentRemittance: {
            derivationPrefix: out.derivationPrefix,
            derivationSuffix: out.derivationSuffix,
            senderIdentityKey: active.identityKey,
          },
        })),
        seekPermission: false,
      }),
    )
  }

  scheduleHistoryBackupPush('send')
  return txid
}

/**
 * Rebalance or consolidate managed change according to the active policy.
 *
 * Safe to call after every chain-ingest pass: single-flight, rate-limited, and
 * fail-closed. In default `inventory` mode, healthy denomination pools are left
 * completely untouched and only excessive dust/bucket fragmentation is trimmed.
 */
export async function maybeConsolidateChange(
  options?: { mode?: ConsolidationPolicyMode },
): Promise<ConsolidationOutcome> {
  const mode = options?.mode ?? getConsolidationPolicyMode()
  if (mode === 'off') {
    return { ran: false, reason: 'disabled' }
  }
  if (consolidationInFlight) {
    return { ran: false, reason: 'inFlight' }
  }
  const now = Date.now()
  if (now - lastConsolidationAttemptAt < CONSOLIDATION_COOLDOWN_MS) {
    return { ran: false, reason: 'cooldown' }
  }
  if (shouldYieldChainIngestToSpend()) return { ran: false, reason: 'spendPending' }
  if (getSpendPriorityDepth() > 0) return { ran: false, reason: 'spendPending' }
  if (getWalletCoordinatorSnapshot().spend === 'active') {
    return { ran: false, reason: 'spendPending' }
  }
  if (isRecomposeCoordinatorActive()) return { ran: false, reason: 'spendPending' }
  if (typeof document !== 'undefined' && document.hidden) {
    return { ran: false, reason: 'spendPending' }
  }

  const active = getActiveWallet()
  if (!active) return { ran: false, reason: 'locked' }
  if (activeAccountSpendRefusal(active)) return { ran: false, reason: 'heldElsewhere' }
  try {
    assertOnlineForPayment()
  } catch {
    return { ran: false, reason: 'offline' }
  }

  consolidationInFlight = true
  try {
    // The pool must be a valid state before it is measured: a child of a failed
    // tx still counting its change is exactly what a sweep must not collect.
    await failOrphanedLocalTxs(active)

    const stats = await countConsolidatableChange(active, mode)
    if (!stats) return { ran: false, reason: 'noStorage' }

    const plan = planChangeConsolidation(stats)
    if (plan.action === 'skip') {
      if (plan.reason === 'unsettledChange') {
        console.info(
          `[consolidate] ${stats.unsettledFragments} of ${plan.fragments} change output(s) still unsettled — waiting for the chain`,
        )
      }
      return { ran: false, reason: plan.reason }
    }

    // Cool down on the attempt itself so a repeatedly failing consolidation does
    // not retry on every poll.
    lastConsolidationAttemptAt = now
    if (plan.action === 'consolidateBucket') {
      console.info(
        `[consolidate] rebalancing ${plan.fragments} ${plan.bucket} change output(s) into ${plan.outputAmounts.length} output(s) (preserving ${plan.preservedFragments} UTXOs)`,
      )
    } else {
      console.info(
        `[consolidate] opt-in aggressive pass collapsing ${plan.fragments} change output(s) into one`,
      )
    }
    try {
      const txid = await runSelfConsolidation(plan)
      const outputsCreated =
        plan.action === 'consolidateBucket' ? plan.outputAmounts.length : 1
      console.info(
        `[consolidate] done — ${plan.fragments} output(s) consolidated by ${txid.slice(0, 12)}…`,
      )
      return {
        ran: true,
        txid,
        fragments: plan.fragments,
        mode: plan.action === 'consolidateBucket' ? 'inventory' : 'aggressive',
        ...(plan.action === 'consolidateBucket' ? { bucket: plan.bucket } : {}),
        outputsCreated,
      }
    } catch (err) {
      console.warn(
        '[consolidate] pass failed — pool left as-is',
        errorText(err),
      )
      try {
        const { reclaimSealedInputsNeverSpent } = await import('./staleOutputRelease')
        const reclaimed = await reclaimSealedInputsNeverSpent({ forSpendChain: true })
        if (reclaimed > 0) {
          console.info(`[consolidate] reclaimed ${reclaimed} input(s) after failed pass`)
        }
      } catch (reclaimErr) {
        console.warn('[consolidate] post-fail reclaim skipped', reclaimErr)
      }
      return { ran: false, reason: 'error' }
    }
  } finally {
    consolidationInFlight = false
  }
}
