/**
 * Runtime for `walletCoordinatorMachine` — per-region serial queues.
 * Overlaps that the machine forbids still wait on acquire; distinct regions no
 * longer share one FIFO (so a queued backup does not delay a waiting spend).
 */
import { sleep } from './timing'
import { errorText } from './errorText'
import { createActor, type Actor } from 'xstate'
import { setStallContextProvider } from './appLog'
import { describeUiPhase } from './uiPhase'
import { createSerialQueue } from './serialQueue'
import { setVisibleTimeout } from './visibleClock'
import {
  canBeginChainIngest,
  canBeginHistoryReplica,
  canBeginRecompose,
  canBeginSpend,
  snapshotFromContext,
  walletCoordinatorMachine,
  type WalletCoordinatorContext,
  type WalletCoordinatorEvent,
  type WalletCoordinatorSnapshot,
} from './walletCoordinatorMachine'

/** One FIFO per region — serialize same-region work; machine owns cross-region exclusion. */
let chainIngestQueue = createSerialQueue()
let spendQueue = createSerialQueue()
let historyReplicaQueue = createSerialQueue()
let recomposeQueue = createSerialQueue()
let coordinatorEpoch = 0

function assertCoordinatorEpoch(epoch: number): void {
  if (epoch !== coordinatorEpoch) {
    throw new DOMException('Wallet coordinator runtime changed', 'AbortError')
  }
}

let actor: Actor<typeof walletCoordinatorMachine> = createActor(walletCoordinatorMachine).start()

/**
 * Callers who want the FIFO freed for a spend. Chain ingest checks this to skip
 * ordinal work and finish early so a queued send can begin.
 *
 * Holds are named and expire. This is a scheduling *hint* — region exclusion is
 * owned by the machine, so a hold that outlives its work costs throughput, not
 * correctness. A leaked hold used to be permanent and invisible: chain ingest
 * stayed funding-only for the rest of the session, so items never got named or
 * verified, and history backup rescheduled itself forever. Expiring the hold and
 * naming the holder turns that into a bounded, diagnosable stall.
 */
type SpendPriorityHold = {
  id: number
  reason: string
  /** When the work started — what the stall report should quote. */
  since: number
  /** Last proof of life. Expiry is measured from here, not from `since`. */
  at: number
  /**
   * A long job the user is not watching (an import run). Chain ingest and
   * backup still yield to it; read-only projections do not wait it out.
   */
  background: boolean
}

const SPEND_PRIORITY_MAX_MS = 90_000
/** Fail fast when a send cannot acquire the spend region — UI watchdog is 90s. */
const SPEND_ACQUIRE_MAX_MS = 45_000
/** Proof-of-life cadence for a hold whose work is still running. */
const SPEND_PRIORITY_TOUCH_MS = 30_000
const SPEND_WAIT_REPORT_MS = 5_000

let spendPriorityHolds: SpendPriorityHold[] = []
let nextSpendPriorityId = 1

type CoordinatorListener = (snap: WalletCoordinatorLiveStatus) => void
const coordinatorListeners = new Set<CoordinatorListener>()

function emitCoordinator(): void {
  if (coordinatorListeners.size === 0) return
  const snap = describeWalletCoordinator()
  for (const listener of coordinatorListeners) listener(snap)
}

/** Test-only — reset coordinator between cases. */
export function resetWalletCoordinatorForTests(): void {
  actor.stop()
  actor = createActor(walletCoordinatorMachine).start()
  spendPriorityHolds = []
  lastUiScrollAt = 0
  emitCoordinator()
}

/** Give each wallet runtime fresh queues and a fresh statechart actor. */
export function rebindWalletCoordinatorForRuntime(): void {
  coordinatorEpoch += 1
  actor.stop()
  actor = createActor(walletCoordinatorMachine).start()
  chainIngestQueue = createSerialQueue()
  spendQueue = createSerialQueue()
  historyReplicaQueue = createSerialQueue()
  recomposeQueue = createSerialQueue()
  spendPriorityHolds = []
  lastUiScrollAt = 0
  emitCoordinator()
}

function dropExpiredSpendPriority(now = Date.now()): void {
  if (spendPriorityHolds.length === 0) return
  const live: SpendPriorityHold[] = []
  for (const hold of spendPriorityHolds) {
    const heldMs = now - hold.at
    if (heldMs < SPEND_PRIORITY_MAX_MS) {
      live.push(hold)
      continue
    }
    console.warn(
      `[coordinator] spend priority expired — "${hold.reason}" went quiet ${Math.round(
        heldMs / 1000,
      )}s ago (held ${Math.round(
        (now - hold.since) / 1000,
      )}s); resuming item ingest and backup`,
    )
  }
  spendPriorityHolds = live
}

export type SpendPriorityLease = {
  /**
   * Prove the work is still alive. A mint that waits on proofs for an
   * unmined genesis can legitimately run past the expiry, and letting the hold
   * lapse under it invited chain ingest and history backup back on top of the
   * spend it was meant to protect. Expiry now catches abandoned holds only.
   */
  touch: () => void
  release: () => void
}

/**
 * Raise before enqueueing a spend so in-flight chain ingest can yield. Callers
 * that may run long should `touch()` while working; everyone else can use
 * `requestSpendPriority`.
 */
export function leaseSpendPriority(
  reason = 'spend',
  opts: { background?: boolean } = {},
): SpendPriorityLease {
  dropExpiredSpendPriority()
  regionGeneration += 1
  const now = Date.now()
  const hold: SpendPriorityHold = {
    id: nextSpendPriorityId++,
    reason,
    since: now,
    at: now,
    background: opts.background === true,
  }
  spendPriorityHolds.push(hold)
  emitCoordinator()
  let released = false
  return {
    touch: () => {
      if (released) return
      hold.at = Date.now()
    },
    release: () => {
      if (released) return
      released = true
      spendPriorityHolds = spendPriorityHolds.filter((h) => h.id !== hold.id)
      emitCoordinator()
    },
  }
}

/**
 * Raise before enqueueing a spend so in-flight chain ingest can yield. Returns
 * the release — prefer it over `releaseSpendPriority()`, since it is idempotent
 * and releases the hold it created rather than whichever is oldest.
 */
export function requestSpendPriority(reason = 'spend'): () => void {
  return leaseSpendPriority(reason).release
}

/** Release the oldest hold. Kept for callers that cannot carry the releaser. */
export function releaseSpendPriority(): void {
  spendPriorityHolds = spendPriorityHolds.slice(1)
}

/** True while a send is queued or running — ingest should prefer funding-only. */
export function shouldYieldChainIngestToSpend(): boolean {
  dropExpiredSpendPriority()
  return spendPriorityHolds.length > 0
}

/**
 * True while a send the user started is queued or running. An import run
 * holds priority for hours; a paged read that waited on it never finished.
 */
export function foregroundSpendWaiting(): boolean {
  dropExpiredSpendPriority()
  return spendPriorityHolds.some((hold) => !hold.background)
}

const UI_SCROLL_YIELD_MS = 450
let lastUiScrollAt = 0

/**
 * List/grid scroll — pause non-urgent chain ingest until the fling settles.
 *
 * The `hcScrolling` DOM flag belongs to the UI (`uiFeed/scrollActivity`); this
 * layer only records when the last scroll happened and reads that flag.
 */
export function noteUiScrollActivity(): void {
  lastUiScrollAt = Date.now()
}

export function shouldYieldChainIngestToUi(): boolean {
  if (typeof document !== 'undefined' && document.documentElement.dataset.hcScrolling === '1') {
    return true
  }
  return lastUiScrollAt > 0 && Date.now() - lastUiScrollAt < UI_SCROLL_YIELD_MS
}

/** How many callers currently want the FIFO freed for a spend. */
export function getSpendPriorityDepth(): number {
  dropExpiredSpendPriority()
  return spendPriorityHolds.length
}

/** Who is holding spend priority right now — for Settings and stall reports. */
export function describeSpendPriorityHolds(): string[] {
  dropExpiredSpendPriority()
  const now = Date.now()
  // Report the real held time, not the last heartbeat — a stall report wants to
  // know how long the spend has been running.
  return spendPriorityHolds.map(
    (h) => `${h.reason} (${Math.round((now - h.since) / 1000)}s)`,
  )
}

export type WalletCoordinatorLiveStatus = WalletCoordinatorSnapshot & {
  spendWaiting: number
  /** Human one-liner for Settings / pill tooltips. */
  summary: string
}

// A freeze report is only actionable if it names the layer that was running.
setStallContextProvider(() => describeWalletCoordinator().summary)

/** Live coordinator view — use this instead of guessing which layer is stuck. */
export function describeWalletCoordinator(): WalletCoordinatorLiveStatus {
  const snap = getWalletCoordinatorSnapshot()
  const holders = describeSpendPriorityHolds()
  const spendWaiting = holders.length
  const active = (
    Object.entries(snap) as Array<[keyof WalletCoordinatorSnapshot, 'idle' | 'active']>
  )
    .filter(([, v]) => v === 'active')
    .map(([k]) => k)
  const parts: string[] = []
  if (active.length === 0) parts.push('layers idle')
  else parts.push(`active: ${active.join(', ')}`)
  if (spendWaiting > 0) parts.push(`spend waiting: ${holders.join(', ')}`)
  // A layer runs for minutes; the freeze is one step inside it. Name the step.
  const phase = describeUiPhase()
  if (phase) parts.push(`in: ${phase}`)
  return {
    ...snap,
    spendWaiting,
    summary: parts.join(' · '),
  }
}

function context(
  coordinatorActor: Actor<typeof walletCoordinatorMachine> = actor,
): WalletCoordinatorContext {
  return coordinatorActor.getSnapshot().context
}

export function getWalletCoordinatorSnapshot(): WalletCoordinatorSnapshot {
  return snapshotFromContext(context())
}

/**
 * A send is in the spend region or already queued for it.
 *
 * Background miner hydration must not take the toolbox storage-provider lock
 * while this is true. That lock is the same one `createAction` needs to sign,
 * and a timed-out BEEF assembly does not release it. The broadcast still posts;
 * it just does not wait on a full ancestry walk in front of the signature.
 */
export function spendNeedsStorage(): boolean {
  return context().spendDepth > 0 || spendPriorityHolds.length > 0
}

/**
 * Account switching fence.
 *
 * A send owns mutable inventory/Activity projections until its signed cheque
 * and remittance bookkeeping are durably filed. Switching the global account
 * namespace in the middle would make the continuation write into the next
 * wallet. Wait only for that foreground critical section; miner propagation
 * retains its immutable runtime and continues after the switch.
 */
export function waitForForegroundSpendIdle(): Promise<void> {
  return waitFor(actor, () => context().spendDepth === 0)
}

/**
 * Second half of the account-switching fence.
 *
 * Chain-ingest occupants (heal, address scan) are pinned to their runtime and
 * abort on their next guard once it is disposed; this waits for that release
 * so the next account never boots under another account's storage work.
 * Bounded: an occupant that ignores its signal must not hold the switch
 * hostage. Resolves `true` when the region went idle, `false` on timeout.
 */
export function waitForChainIngestIdle(maxWaitMs: number): Promise<boolean> {
  const idle = () => context().chainIngestDepth === 0
  return waitFor(actor, idle, maxWaitMs).then(idle)
}

/**
 * Wait only for foreground spends and history-mutating imports (recompose /
 * historyReplica). Unlike {@link waitForWalletRegionsIdle}, this does not wait
 * for ordinary background `chainIngest` — account switching disposes the
 * outgoing runtime immediately after so `chainIngest` aborts instead of
 * stalling the switch for up to 90 seconds.
 */
export function waitForImportRegionsIdle(maxWaitMs: number): Promise<boolean> {
  const idle = () => {
    const c = context()
    return c.spendDepth === 0 && c.historyReplicaDepth === 0 && c.recomposeDepth === 0
  }
  return waitFor(actor, idle, maxWaitMs).then(idle)
}

/**
 * No region holds the wallet and no spend is waiting for it. Only a basket
 * read taken in this state is a complete projection of the wallet's outputs:
 * recompose and history restore rewrite the database, and a spend reserves
 * inputs mid-read.
 */
export function walletRegionsIdle(): boolean {
  const c = context()
  return (
    c.chainIngestDepth === 0 &&
    c.spendDepth === 0 &&
    c.historyReplicaDepth === 0 &&
    c.recomposeDepth === 0 &&
    !shouldYieldChainIngestToSpend()
  )
}

/** Region entries and spend requests since boot; moves on every one. */
let regionGeneration = 0

/** Capture before a basket read; pass to {@link walletRegionsIdleSince} after it. */
export function walletRegionsGeneration(): number {
  return regionGeneration
}

/**
 * Idle now, and no region began (or spend asked in) since `generation` was
 * captured. Idle before and after a read is not enough: a short send can run
 * entirely inside one `listOutputs` call.
 */
export function walletRegionsIdleSince(generation: number): boolean {
  return regionGeneration === generation && walletRegionsIdle()
}

/**
 * Resolve once {@link walletRegionsIdle}, or `false` after `maxWaitMs`.
 * Spend priority is not chart state, so it is polled alongside the actor.
 */
export async function waitForWalletRegionsIdle(maxWaitMs: number): Promise<boolean> {
  const deadline = Date.now() + maxWaitMs
  while (!walletRegionsIdle()) {
    const left = deadline - Date.now()
    if (left <= 0) return false
    const c = context()
    if (c.chainIngestDepth + c.spendDepth + c.historyReplicaDepth + c.recomposeDepth > 0) {
      await waitFor(
        actor,
        () => {
          const n = context()
          return n.chainIngestDepth + n.spendDepth + n.historyReplicaDepth + n.recomposeDepth === 0
        },
        left,
      )
    } else {
      await sleep(Math.min(500, left))
    }
  }
  return true
}

/** Notify when region depths change — status pill must not claim Synced on a stale snapshot. */
export function subscribeWalletCoordinator(
  listener: (snap: WalletCoordinatorLiveStatus) => void,
): () => void {
  coordinatorListeners.add(listener)
  listener(describeWalletCoordinator())
  const sub = actor.subscribe(() => {
    listener(describeWalletCoordinator())
  })
  return () => {
    coordinatorListeners.delete(listener)
    sub.unsubscribe()
  }
}

export function isRecomposeCoordinatorActive(): boolean {
  return context().recomposeDepth > 0
}

function waitFor(
  coordinatorActor: Actor<typeof walletCoordinatorMachine>,
  predicate: () => boolean,
  maxWaitMs?: number,
): Promise<void> {
  if (predicate()) return Promise.resolve()
  return new Promise((resolve) => {
    let settled = false
    const finish = (): void => {
      if (settled) return
      settled = true
      sub.unsubscribe()
      if (timer != null) clearTimeout(timer)
      resolve()
    }
    const sub = coordinatorActor.subscribe(() => {
      if (predicate()) finish()
    })
    const timer =
      maxWaitMs != null ? setTimeout(finish, Math.max(0, maxWaitMs)) : null
  })
}

export class WalletCoordinatorAcquireTimeoutError extends Error {
  readonly region: string
  readonly waitedMs: number
  readonly coordinatorSummary: string

  constructor(region: string, waitedMs: number, coordinatorSummary: string) {
    super(
      `Wallet is busy (${coordinatorSummary}). Nothing was sent — try again in a moment.`,
    )
    this.name = 'WalletCoordinatorAcquireTimeoutError'
    this.region = region
    this.waitedMs = waitedMs
    this.coordinatorSummary = coordinatorSummary
  }
}

/** User-facing refusal when a send could not acquire the spend region in time. */
export function spendBlockedMessage(err: unknown): string | null {
  if (!(err instanceof WalletCoordinatorAcquireTimeoutError)) return null
  return 'Wallet is still syncing or finishing another payment. Wait a moment and try Send again — nothing was sent.'
}

async function acquire(
  event: WalletCoordinatorEvent,
  endEvent: WalletCoordinatorEvent,
  canBegin: (ctx: WalletCoordinatorContext) => boolean,
  options?: { maxWaitMs?: number },
): Promise<() => void> {
  const coordinatorActor = actor
  const started = Date.now()
  let loggedWait = false
  while (true) {
    const waited = Date.now() - started
    if (options?.maxWaitMs != null && waited > options.maxWaitMs) {
      throw new WalletCoordinatorAcquireTimeoutError(
        event.type,
        waited,
        describeWalletCoordinator().summary,
      )
    }
    const before = JSON.stringify(context(coordinatorActor))
    coordinatorActor.send(event)
    const after = JSON.stringify(context(coordinatorActor))
    if (before !== after) {
      regionGeneration += 1
      break
    }
    if (!loggedWait && waited > 5_000) {
      loggedWait = true
      console.info(
        `[coordinator] waiting to acquire ${event.type} — ${describeWalletCoordinator().summary}`,
      )
    }
    const remaining =
      options?.maxWaitMs != null
        ? options.maxWaitMs - (Date.now() - started)
        : undefined
    if (remaining != null && remaining <= 0) {
      throw new WalletCoordinatorAcquireTimeoutError(
        event.type,
        Date.now() - started,
        describeWalletCoordinator().summary,
      )
    }
    await waitFor(
      coordinatorActor,
      () => canBegin(context(coordinatorActor)),
      remaining,
    )
  }
  return () => {
    coordinatorActor.send(endEvent)
  }
}

async function acquireChainIngest(nested: boolean): Promise<() => void> {
  return acquire(
    { type: 'CHAIN_INGEST_BEGIN', nested },
    { type: 'CHAIN_INGEST_END' },
    (ctx) => canBeginChainIngest(ctx, nested),
  )
}

async function acquireSpend(): Promise<() => void> {
  return acquire(
    { type: 'SPEND_BEGIN' },
    { type: 'SPEND_END' },
    (ctx) => canBeginSpend(ctx),
    { maxWaitMs: SPEND_ACQUIRE_MAX_MS },
  )
}

async function acquireHistoryReplica(): Promise<() => void> {
  return acquire(
    { type: 'HISTORY_BEGIN' },
    { type: 'HISTORY_END' },
    (ctx) => canBeginHistoryReplica(ctx),
  )
}

async function acquireRecompose(): Promise<() => void> {
  return acquire(
    { type: 'RECOMPOSE_BEGIN' },
    { type: 'RECOMPOSE_END' },
    (ctx) => canBeginRecompose(ctx),
  )
}

/**
 * Refresh / legacy import / migrate ingest — serialized within region; blocked
 * during spend (except nested spend heal) and historyReplica by the machine.
 */
export function runChainIngest<T>(fn: () => Promise<T>): Promise<T> {
  const epoch = coordinatorEpoch
  const queue = chainIngestQueue
  return queue(async () => {
    assertCoordinatorEpoch(epoch)
    const release = await acquireChainIngest(false)
    try {
      assertCoordinatorEpoch(epoch)
      return await fn()
    } finally {
      release()
    }
  })
}

/**
 * Spend-path chain heal — only while `runExclusiveSpend` holds the spend region.
 * Does not re-enter the chain ingest queue (avoids deadlock with in-flight send).
 */
export function runChainIngestDuringSpend<T>(fn: () => Promise<T>): Promise<T> {
  if (context().recomposeDepth > 0) {
    return fn()
  }
  if (context().spendDepth <= 0) {
    throw new Error('runChainIngestDuringSpend requires an active spend session')
  }
  return (async () => {
    const release = await acquireChainIngest(true)
    try {
      return await fn()
    } finally {
      release()
    }
  })()
}

/**
 * Ceiling on one spend region. A toolbox call that never settles — an
 * IndexedDB transaction lost while the main thread was blocked, for example —
 * would otherwise hold this FIFO for the rest of the session, and every later
 * payment would wait behind it with no way to recover but a restart.
 */
const SPEND_REGION_MAX_MS = 240_000

/** Why the region was given up. Both are "the send never reported back". */
export type SpendAbandonCause = 'aborted' | 'ceiling'

/**
 * The spend region was released while its work was still outstanding. Nothing
 * more is broadcast from here; the next spend reviews reserved batches before
 * it selects inputs.
 */
export class SpendRegionAbandonedError extends Error {
  readonly code = 'SPEND_REGION_ABANDONED' as const

  /**
   * @param late The abandoned work itself. It cannot be cancelled and may still
   *   sign and broadcast, so a caller that would otherwise rebuild over the same
   *   inputs must wait for this instead.
   */
  constructor(
    readonly abandonCause: SpendAbandonCause,
    readonly late: Promise<unknown> = Promise.resolve(undefined),
  ) {
    super('The send stopped responding. Nothing further was broadcast — try again.')
    this.name = 'SpendRegionAbandonedError'
  }
}

/** Recognise an abandoned region without importing the class (mock-safe). */
export const SPEND_REGION_ABANDONED = 'SPEND_REGION_ABANDONED'

/**
 * Run the spend body, but never let it own the region forever. The work cannot
 * be cancelled — it is left to settle on its own and only logged — so the
 * region is freed on the caller's abort or after {@link SPEND_REGION_MAX_MS} of
 * visible time. A hidden WebView runs the same work on a starved timer budget;
 * counting that as unresponsive abandoned live migrates mid-signature.
 */
function runSpendBody<T>(
  fn: () => Promise<T>,
  opts?: { abandonSignal?: AbortSignal; ceilingMs?: number },
): Promise<T> {
  const ceilingMs = Math.max(1_000, opts?.ceilingMs ?? SPEND_REGION_MAX_MS)
  const signal = opts?.abandonSignal
  const startedAt = Date.now()
  const work = fn()
  let cancelCeiling: (() => void) | undefined
  let onAbort: (() => void) | undefined
  let abandoned = false

  const giveUpAt = new Promise<never>((_, reject) => {
    const giveUp = (cause: SpendAbandonCause) => {
      if (abandoned) return
      abandoned = true
      console.warn(
        `[coordinator] spend region abandoned (${cause}) after ${Math.round(
          (Date.now() - startedAt) / 1000,
        )}s — freeing the queue for the next payment`,
      )
      reject(new SpendRegionAbandonedError(cause, work))
    }
    cancelCeiling = setVisibleTimeout(() => giveUp('ceiling'), ceilingMs)
    if (!signal) return
    if (signal.aborted) {
      giveUp('aborted')
      return
    }
    onAbort = () => giveUp('aborted')
    signal.addEventListener('abort', onAbort, { once: true })
  })

  const cleanup = () => {
    cancelCeiling?.()
    if (signal && onAbort) signal.removeEventListener('abort', onAbort)
  }

  // A late settle is history, not a result — report it and swallow it, or it
  // surfaces as an unhandled rejection long after the user moved on.
  work.then(
    () => {
      if (abandoned) {
        console.warn('[coordinator] abandoned spend finished late — result discarded')
      }
    },
    (err: unknown) => {
      if (!abandoned) return
      console.warn(
        '[coordinator] abandoned spend failed late',
        errorText(err),
      )
    },
  )

  return Promise.race([work, giveUpAt]).finally(cleanup)
}

/** Send / BRC spend paths — exclusive with chain ingest and history replica. */
export function runExclusiveSpend<T>(
  fn: () => Promise<T>,
  onSpendRegion?: () => void,
  opts?: { abandonSignal?: AbortSignal; ceilingMs?: number; background?: boolean },
): Promise<T> {
  const epoch = coordinatorEpoch
  const queue = spendQueue
  // Before the region waits — so a running refresh can yield ordinal work now.
  const priority = leaseSpendPriority('runExclusiveSpend', { background: opts?.background === true })
  // A mint or a legacy sweep can outlive the expiry while doing real work. The
  // heartbeat is what separates that from a leaked hold.
  const heartbeat = setInterval(() => priority.touch(), SPEND_PRIORITY_TOUCH_MS)
  const queuedAt = Date.now()
  // A send that never reaches its region leaves no phase mark; name what it waits on.
  const waitReport = setInterval(() => {
    console.info(
      `[coordinator] spend still waiting ${Date.now() - queuedAt}ms — ${describeWalletCoordinator().summary}`,
    )
  }, SPEND_WAIT_REPORT_MS)
  const releasePriority = () => {
    clearInterval(heartbeat)
    clearInterval(waitReport)
    priority.release()
  }
  return queue(async () => {
    try {
      assertCoordinatorEpoch(epoch)
      const releaseSpend = await acquireSpend()
      clearInterval(waitReport)
      const waitedMs = Date.now() - queuedAt
      if (waitedMs >= 250) console.info(`[coordinator] spend region acquired after ${waitedMs}ms`)
      // Region acquired — drop "Waiting to send…".
      onSpendRegion?.()
      try {
        assertCoordinatorEpoch(epoch)
        return await runSpendBody(fn, opts)
      } finally {
        releaseSpend()
      }
    } finally {
      releasePriority()
    }
  })
    .catch((err) => {
      // The queue itself can reject before the body runs; the hold must not survive it.
      releasePriority()
      throw err
    })
}

/**
 * Thrown when a historyReplica job yields to a waiting spend.
 * Auto-backup catches this and reschedules; manual Sync should retry.
 */
export class HistoryDeferredForSpendError extends Error {
  constructor() {
    super('Wallet backup paused — a payment is waiting')
    this.name = 'HistoryDeferredForSpendError'
  }
}

/**
 * Whether a historyReplica job steps aside for a spend that is merely *queued*.
 *
 * `yieldToSpend` is the default courtesy: Argon2id over a ~26MB BRC-38 must not
 * sit on the FIFO ahead of `createAction`. But the courtesy is unconditional, and
 * a spend raises its hold before it can acquire the region — so while chain
 * ingest is slow enough that sends queue for tens of seconds, back-to-back sends
 * keep the hint true and the balance snapshot never uploads at all.
 *
 * `starved` drops the hint for a caller that already waited out its deferral
 * budget. Region exclusion is owned by the machine either way, so the worst case
 * is a spend waiting on one export — never a spend running beside one.
 */
export type HistoryReplicaPriority = 'yieldToSpend' | 'starved'

/** BRC-39 push/pull/restore — exclusive with chain ingest and spend. */
export function runHistoryReplica<T>(
  fn: () => Promise<T>,
  priority: HistoryReplicaPriority = 'yieldToSpend',
): Promise<T> {
  const epoch = coordinatorEpoch
  const queue = historyReplicaQueue
  const yieldsToSpend = priority === 'yieldToSpend'
  const spendWantsIn = () => yieldsToSpend && shouldYieldChainIngestToSpend()
  // Nested under recompose: skip the FIFO acquire (recompose owns the session)
  // but still step aside for a waiting permission prompt / spend so Argon2 and
  // IDB encrypt cannot pin the main thread while Approve is waiting to paint
  // (lab: `active: recompose · spend waiting: permission-prompt`).
  if (context().recomposeDepth > 0) {
    return (async () => {
      if (spendWantsIn()) {
        throw new HistoryDeferredForSpendError()
      }
      return fn()
    })()
  }
  return queue(async () => {
    assertCoordinatorEpoch(epoch)
    // Spends raise priority before enqueueing. Exit without holding history so
    // the waiting spend can acquire as soon as chain/history peers free the machine.
    while (true) {
      if (spendWantsIn()) {
        throw new HistoryDeferredForSpendError()
      }
      if (canBeginHistoryReplica(context())) break
      await waitFor(
        actor,
        () => canBeginHistoryReplica(context()) || spendWantsIn(),
      )
    }
    if (spendWantsIn()) {
      throw new HistoryDeferredForSpendError()
    }
    const release = await acquireHistoryReplica()
    try {
      assertCoordinatorEpoch(epoch)
      if (spendWantsIn()) {
        throw new HistoryDeferredForSpendError()
      }
      return await fn()
    } finally {
      release()
    }
  })
}

/** Unlock / restore recompose — owns the session; internal history + chain skip sub-acquires. */
export function runRecompose<T>(fn: () => Promise<T>): Promise<T> {
  const epoch = coordinatorEpoch
  const queue = recomposeQueue
  return queue(async () => {
    assertCoordinatorEpoch(epoch)
    const release = await acquireRecompose()
    try {
      assertCoordinatorEpoch(epoch)
      return await fn()
    } finally {
      release()
    }
  })
}
