import { errorText } from './errorText'
import { getActiveWallet } from './session'
import { isAssetFilingBasket } from './assetBaskets'

/**
 * Background change consolidation.
 *
 * Many small BRC-29 receives leave the wallet with a fragmented managed-change
 * pool, and `createAction` coin selection walks that pool on every send — so a
 * badly fragmented wallet signs slowly. This pass collapses the whole spendable
 * change pool into a single managed-change UTXO with one self-payment, using the
 * toolbox `maxPossibleSatoshis` "largest fundable amount" output. That is the
 * same primitive the toolbox's own `Wallet.sweepTo` uses, aimed at our own
 * identity instead of another wallet.
 *
 * Safety (mirrors `.cursor/rules/explicit-wallet-paths.mdc`):
 * - The decision is a tagged union ({@link planChangeConsolidation}) — never a
 *   bare `count > N`.
 * - Only spendable managed change is selected. Assets (items and tokens) live in
 *   their own baskets and the toolbox change allocator never touches them, so a
 *   consolidation can never sweep an ordinal or a token.
 * - It runs in the exclusive spend region ({@link runExclusiveSpend}), so it can
 *   never race a user send; a queued send simply waits out the one self-payment.
 * - It yields when a spend is already waiting, is rate-limited by a cooldown,
 *   and is fully fail-closed: any error logs and returns, never throwing into
 *   chain ingest.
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
  planChangeConsolidation,
  type ChangeConsolidationStats,
} from './changeConsolidationPath'
import { LIVE_LOCAL_TX_STATUSES, failOrphanedLocalTxs } from './localTxClosure'

/**
 * Mirror of wallet-toolbox `generateChange.maxPossibleSatoshis`. One output of
 * this value is adjusted down by the toolbox to the largest fundable amount,
 * which pulls in every available change input — exactly the consolidation we
 * want. Kept as a local constant so we do not import a deep toolbox path.
 */
export const MAX_POSSIBLE_SATOSHIS = 2_099_999_999_999_999

/** Do not attempt more than once per this interval (success or failure). */
const CONSOLIDATION_COOLDOWN_MS = 10 * 60_000
const ENUM_PAGE = 500
const ENUM_MAX_PAGES = 20

let lastConsolidationAttemptAt = 0

/** Test-only — reset the cooldown between cases. */
export function __resetConsolidationCooldownForTests(): void {
  lastConsolidationAttemptAt = 0
}

export type ConsolidationOutcome =
  | { ran: true; txid: string; fragments: number }
  | {
      ran: false
      reason:
        | 'cooldown'
        | 'spendPending'
        | 'locked'
        | 'heldElsewhere'
        | 'offline'
        | 'noStorage'
        | 'tooFewFragments'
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

/**
 * Count spendable managed-change outputs in a single storage session.
 *
 * Assets are excluded twice over: the loop skips the item and token baskets,
 * and only outputs flagged `change: true` (managed change) are counted. A
 * received 1-sat tip is neither.
 *
 * Fragments whose transaction the chain has not solidified are counted apart:
 * the plan refuses to build a self-payment on them.
 */
async function countConsolidatableChange(
  active: ActiveWallet,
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
      // One status per query walks the status index; a status list with an
      // empty partial walks every transaction, rawTx included.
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
          const txId = Number(row.transactionId)
          if (Number.isFinite(txId) && unsettledTxIds.has(txId)) unsettledFragments += 1
        }
        if (batch.length < ENUM_PAGE) break
      }
      return { fragments, totalSats, unsettledFragments }
    })
  } catch (err) {
    console.warn('[consolidate] enumerate change failed', err)
    return null
  }
}

/**
 * Sign, broadcast and internalize a single self-payment that collapses the
 * spendable change pool into one managed-change output.
 *
 * This is a self-consolidation, not a user payment: it is silent (no Activity
 * row, no receive toast), internalizing the output directly like the toolbox's
 * `sweepTo`. Delivery / remittance do not apply — the counterparty is us.
 */
async function runSelfConsolidation(): Promise<string> {
  return runExclusiveSpend(async () => {
    assertOnlineForPayment()
    const active = getActiveWallet()
    if (!active) throw new Error('Wallet locked')

    const { releaseStuckNosends } = await import('./actionReview')
    await releaseStuckNosends(active)

    // Derive a BRC-29 output to our own identity, then internalize it back as
    // managed change. Same shape as a selfReceive send, minus the delivery.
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

    const createActionArgs = {
      description: 'Consolidate change',
      labels: ['handcash-consolidate'],
      outputs: [
        {
          lockingScript,
          // Adjusted down to the largest fundable amount — pulls in every
          // spendable change input and returns a single output.
          satoshis: MAX_POSSIBLE_SATOSHIS,
          outputDescription: 'Consolidated change',
          customInstructions: JSON.stringify({
            derivationPrefix,
            derivationSuffix,
            payee: active.identityKey,
          }),
        },
      ],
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
    // From here until the replacement output is internalized, this wallet's own
    // coins are sealed with nothing standing in for them. Mark the window so a
    // balance read cannot publish that intermediate state as an empty wallet.
    const endRewrite = beginSelfFundsRewrite()
    try {
      return await internalizeConsolidated({
        active,
        txid,
        atomicBeef,
        derivationPrefix,
        derivationSuffix,
      })
    } finally {
      endRewrite()
      // The window suppressed reads; publish the settled figure now that the
      // consolidated output exists (or the inputs are back).
      invalidateBalanceReads(active.wallet)
      bumpBalanceAfterHeal()
    }
  }, undefined, { background: true })
}

/**
 * Broadcast the signed consolidation, then take its single output back as
 * managed change. Split out so the funds-rewrite window has one exit.
 */
async function internalizeConsolidated(args: {
  active: ActiveWallet
  txid: string
  atomicBeef: number[] | undefined
  derivationPrefix: string
  derivationSuffix: string
}): Promise<string> {
  const { active, txid, atomicBeef, derivationPrefix, derivationSuffix } = args
  // Retire the coins this transaction consumed before anything else can pick
  // them — same protection the send paths use after createAction.
  await sealSpentInputsOfSignedTx(txid, atomicBeef)
  const { releaseSealedInputsOfUnsentTx } = await import('./staleOutputRelease')
  if (!atomicBeef?.length) {
    await releaseSealedInputsOfUnsentTx(txid, atomicBeef)
    throw new Error('Consolidate signed but no transaction body was returned')
  }
  // A throw here has already settled the seal on its own evidence (hard
  // reject, invalid body). Everything else was posted or durably queued to be,
  // and a queued consolidation still lands — releasing its inputs would hand
  // mined-spent coins back as spendable.
  const { submitAtomicBeefToMiners } = await import('./minerSubmit')
  const miner = await submitAtomicBeefToMiners(txid, atomicBeef)
  const { spvVerifiedHere } = await import('./spvPackage')
  if (!spvVerifiedHere(txid)) {
    if (miner.kind === 'queued' && miner.reason === 'unverified') {
      // Held by local SPV before any miner saw it: it never left this device.
      await releaseSealedInputsOfUnsentTx(txid, atomicBeef)
      throw new Error('Consolidate did not verify — nothing was sent')
    }
    console.warn(
      `[consolidate] ${txid.slice(0, 12)} ${miner.kind} before SPV — inputs stay sealed until it lands or is proven dead`,
    )
    throw new Error('Consolidate queued before it could be verified — inputs stay sealed')
  }

  // Internalize the single output back into managed change, silently. Direct
  // internalizeAction (not internalizeBrc29Payment) so there is no inbound
  // "Payment received" Activity row for money that never left the wallet.
  if (atomicBeef?.length) {
    await withVisibleOnChainBeef(() =>
      active.wallet.internalizeAction({
        tx: atomicBeef,
        description: 'Consolidated change',
        labels: ['handcash-consolidate'],
        outputs: [
          {
            outputIndex: 0,
            protocol: 'wallet payment',
            paymentRemittance: {
              derivationPrefix,
              derivationSuffix,
              senderIdentityKey: active.identityKey,
            },
          },
        ],
        seekPermission: false,
      }),
    )
  }

  scheduleHistoryBackupPush('send')
  return txid
}

/**
 * Consolidate the change pool if it is fragmented enough to be worth it.
 *
 * Safe to call after every chain-ingest pass: the cooldown and the tagged-union
 * plan make it cheap when nothing is needed, and it fails closed. Fire it
 * *after* the chain-ingest lock is released — it acquires the spend region,
 * which is exclusive with chain ingest.
 */
export async function maybeConsolidateChange(): Promise<ConsolidationOutcome> {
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

  // The pool must be a valid state before it is measured: a child of a failed
  // tx still counting its change is exactly what a sweep must not collect.
  await failOrphanedLocalTxs(active)

  const stats = await countConsolidatableChange(active)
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
  console.info(
    `[consolidate] collapsing ${plan.fragments} change output(s) (~${plan.totalSats} sats, est fee ${plan.estFeeSats}) into one`,
  )
  try {
    const txid = await runSelfConsolidation()
    console.info(
      `[consolidate] done — ${plan.fragments} output(s) collapsed by ${txid.slice(0, 12)}…`,
    )
    return { ran: true, txid, fragments: plan.fragments }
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
}
