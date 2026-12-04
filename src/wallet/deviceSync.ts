import { errorText } from './errorText'
import { signedIdentityFetch } from './identityRequestAuth'
import { getActiveWallet } from './session'
import { getWalletRuntime } from './walletRuntime'
import { accountKeyScopeFor } from './accountLocalKeys'

/**
 * Multi-device **historyReplica** via shared BRC-39 backup URL (+ friends sidecar).
 * Optional for single-device recovery / same-identity installs — not required to
 * link different-key devices (`deviceWallets` / `deviceKeyBackup`).
 *
 * This layer replicas `localState` (toolbox IndexedDB). It is not chainIngest —
 * Refresh cannot substitute for a missing BRC-39. See `layers.ts`.
 *
 * Rules:
 * - Auto unlock: pull only when localState looks empty and a remote blob
 *   exists (recover P2P / managed-change state). Otherwise push-only so a
 *   stale cloud blob cannot rewind a live device.
 * - After createAction / send / internalize: mark dirty and debounce-push so
 *   remittance packages in IndexedDB are not only on one machine.
 * - Never auto-overwrite a non-empty remote with an empty local export.
 * - Never auto-overwrite a richer remote / spendable high-water with a thinner
 *   local unless actionCount proves UTXOs were spent (dispensed).
 * - Auto and explicit Sync may pull only when remote is **strictly newer** than local.
 */
import { listFriends, mergeFriends, type Friend } from './friends'
import {
  downloadAndRestoreBrc39Backup,
  replaceLocalHistoryFromCloud,
  fetchRemoteBrc39Meta,
  HistoryThinOverwriteError,
  uploadBrc39Backup,
} from './historyBackup'
import {
  getHistoryBackupPrefs,
  historyBackupObjectUrl,
  resolveHistoryBackupBaseUrl,
  setHistoryBackupPrefs,
} from './historyBackupPrefs'

import { sessionBackupCredential } from './sessionBackupAuth'
import { readTrustedBalance } from './balanceSnapshot'
import { inspectLocalToolboxState, localToolboxStateLooksEmpty } from './layers'
import {
  allowEmptyLocalHistoryPull,
  decideEmptyHistoryOverwrite,
} from './historyEmptyGuard'
import {
  backupBlockedReason,
  closeBackupAttempt,
  openBackupAttempt,
} from './backupWatchdog'
import type { HistoryReplicaPriority } from './walletCoordinator'

let historyDirty = false
let pushTimer: ReturnType<typeof setTimeout> | null = null
let pushInFlight: Promise<void> | null = null

export function rebindDeviceSyncForAccount(): void {
  historyDirty = false
  if (pushTimer) clearTimeout(pushTimer)
  pushTimer = null
  // A prior account's upload may finish against its captured wallet, but the
  // new runtime must never join that promise or treat it as its own backup.
  pushInFlight = null
  deferStreak = 0
}

const PUSH_DEBOUNCE_MS = 2_500
/**
 * After spends — wait before Argon2 on ~26MB BRC-38. Encrypting on the UI thread
 * right after sign/broadcast freezes the phone for tens of seconds (lab stalls).
 */
const POST_SPEND_PUSH_DEBOUNCE_MS = 45_000

/** Unlock must not encrypt a ~26MB BRC-38 on the UI thread before first paint. */
const UNLOCK_PUSH_DEBOUNCE_MS = 60_000

function pushDebounceMs(reason: string): number {
  if (reason === 'unlock' || reason === 'create') {
    return UNLOCK_PUSH_DEBOUNCE_MS
  }
  if (
    reason === 'createAction' ||
    reason === 'signAction' ||
    reason === 'send' ||
    reason === 'sendCollectable' ||
    reason === 'internalizeAction' ||
    reason === 'market-purchase' ||
    reason === 'market-sale' ||
    reason === 'market-list'
  ) {
    return POST_SPEND_PUSH_DEBOUNCE_MS
  }
  return PUSH_DEBOUNCE_MS
}

async function permissionPromptBlocksBackup(reason: string): Promise<boolean> {
  try {
    const { hasPendingPermissionPrompt, hasInboundWalletRequest } = await import(
      './permissions'
    )
    const inbound = hasInboundWalletRequest()
    const prompt = hasPendingPermissionPrompt()
    if (!inbound && !prompt) return false
    const { appendAppLog } = await import('./appLog')
    appendAppLog(
      'info',
      inbound
        ? `[cloud-backup] defer (${reason}) — inbound 3321 request pending`
        : `[cloud-backup] defer (${reason}) — permission prompt pending`,
    )
    return true
  } catch {
    return false
  }
}

function normalizeBase(url: string): string {
  return url.trim().replace(/\/+$/, '')
}

export function hasDeviceLinkBackupUrl(): boolean {
  return Boolean(resolveHistoryBackupBaseUrl())
}

export function assertDeviceLinkBackupUrl(): string {
  const base = resolveHistoryBackupBaseUrl()
  if (!base) {
    throw new Error('Set a History backup URL first')
  }
  return base
}

export function friendsBackupObjectUrl(
  identityKey: string,
  prefs = getHistoryBackupPrefs(),
): string {
  const base = resolveHistoryBackupBaseUrl(prefs)
  if (!base) throw new Error('Set a backup URL first')
  const id = encodeURIComponent(identityKey.trim())
  return `${base}/v1/wallets/${id}/friends.json`
}

export function activityBackupObjectUrl(
  identityKey: string,
  prefs = getHistoryBackupPrefs(),
): string {
  const base = resolveHistoryBackupBaseUrl(prefs)
  if (!base) throw new Error('Set a backup URL first')
  const id = encodeURIComponent(identityKey.trim())
  return `${base}/v1/wallets/${id}/activity.json`
}

export function backupUrlsMatch(a: string, b: string): boolean {
  return normalizeBase(a).toLowerCase() === normalizeBase(b).toLowerCase()
}

/** Push friends list to the shared backup host (same base as BRC-39). */
export async function uploadFriendsBackup(): Promise<{ url: string; count: number }> {
  const active = getActiveWallet()
  if (!active) throw new Error('Unlock the wallet first')
  assertDeviceLinkBackupUrl()
  const friends = listFriends()
  const url = friendsBackupObjectUrl(active.identityKey)
  const res = await signedIdentityFetch(active.rootKeyHex, 'history', url, {
    method: 'PUT',
    headers: {
      'Content-Type': 'application/json',
      Accept: 'application/json, */*',
    },
    body: JSON.stringify({
      v: 1,
      identityKey: active.identityKey,
      updatedAt: Date.now(),
      friends,
    }),
  })
  if (!res.ok) {
    const detail = (await res.text().catch(() => '')).slice(0, 160)
    throw new Error(`Friends upload failed (${res.status})${detail ? `: ${detail}` : ''}`)
  }
  return { url, count: friends.length }
}

/** Pull + merge friends from the shared backup host. */
export async function downloadAndMergeFriendsBackup(): Promise<number> {
  const active = getActiveWallet()
  if (!active) throw new Error('Unlock the wallet first')
  assertDeviceLinkBackupUrl()
  const url = friendsBackupObjectUrl(active.identityKey)
  const res = await signedIdentityFetch(active.rootKeyHex, 'history', url, {
    method: 'GET',
    headers: { Accept: 'application/json, */*' },
  })
  if (res.status === 404) return 0
  if (!res.ok) {
    const detail = (await res.text().catch(() => '')).slice(0, 160)
    throw new Error(`Friends download failed (${res.status})${detail ? `: ${detail}` : ''}`)
  }
  const data = (await res.json()) as { friends?: Friend[]; identityKey?: string }
  if (data.identityKey && data.identityKey !== active.identityKey) {
    throw new Error('Friends backup identity does not match this wallet')
  }
  const incoming = Array.isArray(data.friends) ? data.friends : []
  return mergeFriends(incoming)
}

/** Push Activity panel rows (local durable store) beside BRC-39 / friends. */
export async function uploadActivityBackup(): Promise<{ url: string; count: number }> {
  const active = getActiveWallet()
  if (!active) throw new Error('Unlock the wallet first')
  assertDeviceLinkBackupUrl()
  const owner = accountKeyScopeFor(active)
  const { exportAllActivity } = await import('./appActivity')
  const entries = exportAllActivity(owner)
  const url = activityBackupObjectUrl(active.identityKey)
  const res = await signedIdentityFetch(active.rootKeyHex, 'history', url, {
    method: 'PUT',
    headers: {
      'Content-Type': 'application/json',
      Accept: 'application/json, */*',
    },
    body: JSON.stringify({
      v: 1,
      identityKey: active.identityKey,
      updatedAt: Date.now(),
      entries,
    }),
  })
  if (!res.ok) {
    const detail = (await res.text().catch(() => '')).slice(0, 160)
    throw new Error(`Activity upload failed (${res.status})${detail ? `: ${detail}` : ''}`)
  }
  return { url, count: entries.length }
}

/** Pull + merge Activity rows from the shared backup host. */
export async function downloadAndMergeActivityBackup(): Promise<number> {
  const active = getActiveWallet()
  if (!active) throw new Error('Unlock the wallet first')
  const owner = accountKeyScopeFor(active)
  assertDeviceLinkBackupUrl()
  const url = activityBackupObjectUrl(active.identityKey)
  const res = await signedIdentityFetch(active.rootKeyHex, 'history', url, {
    method: 'GET',
    headers: { Accept: 'application/json, */*' },
  })
  if (res.status === 404) return 0
  if (!res.ok) {
    const detail = (await res.text().catch(() => '')).slice(0, 160)
    throw new Error(`Activity download failed (${res.status})${detail ? `: ${detail}` : ''}`)
  }
  const data = (await res.json()) as {
    entries?: unknown
    identityKey?: string
  }
  if (data.identityKey && data.identityKey !== active.identityKey) {
    throw new Error('Activity backup identity does not match this wallet')
  }
  const incoming = Array.isArray(data.entries) ? data.entries : []
  const { mergeActivityEntries } = await import('./appActivity')
  return mergeActivityEntries(incoming as import('./appActivity').ActivityEntry[], owner)
}

/**
 * True when remote history is strictly newer than what this device last pushed.
 * If age is unknown, refuse to pull (safe default — never go backwards).
 */
export function shouldPullRemoteHistory(
  remoteExportedAt: number | null,
  localUploadedAt: number | null,
): boolean {
  if (remoteExportedAt == null || !Number.isFinite(remoteExportedAt) || remoteExportedAt <= 0) {
    return false
  }
  if (localUploadedAt == null || localUploadedAt <= 0) {
    // First link on this device — allow pull of a known-timestamp remote.
    return true
  }
  return remoteExportedAt > localUploadedAt
}

/**
 * Explicit multi-device sync: pull only if remote is newer, then push local.
 * Requires the vault unlock password on this device (operator confirm). BRC-39
 * itself is sealed to the root key; password is also a legacy-decrypt fallback.
 */
export async function syncDevicesViaBackupUrl(password: string): Promise<{
  brc39: { inserts: number; updates: number } | null
  friendsMerged: number
  activityMerged: number
  uploaded: boolean
  pulled: boolean
  skippedPullReason: string | null
}> {
  assertDeviceLinkBackupUrl()
  const prefs = getHistoryBackupPrefs()
  let brc39: { inserts: number; updates: number } | null = null
  let pulled = false
  let skippedPullReason: string | null = null

  const remote = await fetchRemoteBrc39Meta()
  if (!remote || !remote.exists) {
    skippedPullReason = 'no remote history yet'
  } else if (!shouldPullRemoteHistory(remote.exportedAt, prefs.lastUploadedAt)) {
    skippedPullReason =
      remote.exportedAt == null
        ? 'remote age unknown — refusing pull to protect local history'
        : 'local history is same or newer than remote'
    try {
      const { appendAppLog } = await import('./appLog')
      appendAppLog('info', `[cloud-backup] skip pull: ${skippedPullReason}`)
    } catch {
      /* ignore */
    }
  } else {
    try {
      const result = await downloadAndRestoreBrc39Backup(password)
      brc39 = { inserts: result.inserts, updates: result.updates }
      pulled = true
    } catch (err) {
      const msg = errorText(err)
      if (!/404|No BRC-39/i.test(msg)) throw err
      skippedPullReason = 'no remote history yet'
    }
  }

  const friendsMerged = await downloadAndMergeFriendsBackup()
  const activityMerged = await downloadAndMergeActivityBackup().catch(() => 0)
  try {
    await uploadBrc39Backup(password)
  } catch (err) {
    if (err instanceof HistoryThinOverwriteError) {
      return {
        brc39,
        friendsMerged,
        activityMerged,
        uploaded: false,
        pulled,
        skippedPullReason:
          skippedPullReason ??
          `push refused — ${err.message}`,
      }
    }
    throw err
  }
  await uploadFriendsBackup()
  await uploadActivityBackup().catch(() => undefined)
  setHistoryBackupPrefs({ lastError: null })

  return {
    brc39,
    friendsMerged,
    activityMerged,
    uploaded: true,
    pulled,
    skippedPullReason,
  }
}

/**
 * Mark local toolbox history dirty after a P2P spend/receive so BRC-39 can catch up.
 */
export function markHistoryBackupDirty(): void {
  historyDirty = true
}

/**
 * Debounced BRC-39 push using the in-memory session password (post-spend path).
 * Always archives a write-once local UTXO snapshot first — even when no cloud URL
 * is configured — so on-device history cannot be lost by an empty IndexedDB wipe.
 *
 * Yields to in-flight / queued spends: Argon2 + upload must not sit on the wallet
 * FIFO ahead of createAction (sequential mint hung on "Preparing payment").
 */
/**
 * Consecutive spend-priority deferrals before the push stops yielding.
 *
 * A spend raises its hold *before* it can acquire the region, so while chain
 * ingest is slow enough that sends queue for tens of seconds, every wake-up finds
 * another spend waiting and the balance snapshot never uploads at all. Four
 * windows of courtesy is generous; after that the export takes its turn and the
 * coordinator's region exclusion — not this hint — keeps the two apart.
 */
const DEFER_STREAK_MAX = 4
let deferStreak = 0

/** Test-only — reset the deferral budget between cases. */
export function resetHistoryBackupDeferForTests(): void {
  deferStreak = 0
}

export function scheduleHistoryBackupPush(reason = 'dirty'): void {
  if (sessionBackupCredential() === null) {
    void import('./appLog').then(({ appendAppLog }) =>
      appendAppLog('info', `[cloud-backup] skip schedule (${reason}): wallet locked`),
    )
    return
  }
  markHistoryBackupDirty()
  if (pushTimer) clearTimeout(pushTimer)
  pushTimer = setTimeout(() => {
    pushTimer = null
    void (async () => {
      try {
        const { shouldYieldChainIngestToSpend, describeSpendPriorityHolds } =
          await import('./walletCoordinator')
        if (shouldYieldChainIngestToSpend()) {
          const { appendAppLog } = await import('./appLog')
          // Name the holder: a backup that defers means someone else has the
          // spend region, and the count alone never said who.
          const holders = describeSpendPriorityHolds().join(', ') || 'unknown'
          if (deferStreak < DEFER_STREAK_MAX) {
            deferStreak += 1
            appendAppLog(
              'info',
              `[cloud-backup] defer schedule (${reason}) — spend waiting: ${holders}` +
                ` ×${deferStreak}/${DEFER_STREAK_MAX}`,
            )
            scheduleHistoryBackupPush(reason)
            return
          }
          appendAppLog(
            'warn',
            `[cloud-backup] deferral budget spent (${reason}) ×${deferStreak} —` +
              ` uploading balance ahead of spend waiting: ${holders}`,
          )
          deferStreak = 0
          await flushHistoryBackupPush(reason, 'starved')
          return
        }
        deferStreak = 0
      } catch {
        /* coordinator optional during early boot */
      }
      if (await permissionPromptBlocksBackup(reason)) {
        scheduleHistoryBackupPush(reason)
        return
      }
      await flushHistoryBackupPush(reason)
    })()
  }, pushDebounceMs(reason))
}

async function flushHistoryBackupPush(
  reason: string,
  priority: HistoryReplicaPriority = 'yieldToSpend',
): Promise<void> {
  if (pushInFlight) {
    await pushInFlight
    if (historyDirty) return flushHistoryBackupPush(reason, priority)
    return
  }
  const password = sessionBackupCredential()
  if (password === null || !historyDirty) return
  historyDirty = false
  pushInFlight = (async () => {
    if (hasDeviceLinkBackupUrl()) {
      await autoPushHistoryBackupIfConfigured(password, {
        reason,
        allowEmptyPull: false,
        priority,
        deferred: true,
      })
      return
    }
    // No cloud URL — still write an immutable local UTXO snapshot. Same Argon2id
    // cost as a cloud push, so it answers to the same crash-loop guard.
    const blocked = backupBlockedReason()
    if (blocked) {
      const { appendAppLog } = await import('./appLog')
      appendAppLog('info', `[utxo-archive] skip local snapshot (${reason}) — ${blocked}`)
      return
    }
    openBackupAttempt()
    try {
      const { createBrc39BackupBytes } = await import('./historyBackup')
      await createBrc39BackupBytes(password, { passwordAlreadyVerified: true, priority })
      closeBackupAttempt(true)
    } catch (err) {
      closeBackupAttempt(false)
      if (
        err instanceof Error &&
        (err.name === 'HistoryDeferredForSpendError' ||
          /payment is waiting/i.test(err.message))
      ) {
        historyDirty = true
        scheduleHistoryBackupPush(reason)
        return
      }
      try {
        const { appendAppLog } = await import('./appLog')
        const msg = errorText(err)
        appendAppLog('warn', `[utxo-archive] local snapshot failed (${reason}): ${msg}`)
      } catch {
        /* ignore */
      }
    }
  })()
    .catch(() => {
      /* logged inside */
    })
    .finally(() => {
      pushInFlight = null
    })
  await pushInFlight
}

/** Export + encrypt + upload, counted from the moment the export holds storage. */
export const AUTO_SYNC_WORK_MS = 180_000

export type AutoPushOpts = {
  reason?: string
  /** On unlock: recover empty local from remote before pushing. */
  allowEmptyPull?: boolean
  /**
   * `starved` stops yielding the historyReplica region to merely-queued spends.
   * Only the auto-push sets it, and only after its deferral budget is spent.
   */
  priority?: HistoryReplicaPriority
  /**
   * The debounced push itself. Unlock/create/restore hand their upload to it;
   * without this it would hand it on again, forever, and never upload.
   */
  deferred?: boolean
}

export type AutoSyncResult = {
  /** Empty-local pull restored remote BRC-39 into this device. */
  pulled: boolean
  /** Decrypt/import failed while trying to recover empty local. */
  pullError: string | null
  /**
   * Early exit before push work (no URL, watchdog backoff, etc.).
   * Empty-local pull may still have run — see `pulled` / `pullError`.
   */
  skipReason: string | null
}

/**
 * Sync record that this device already holds history. The empty probe is an
 * IndexedDB read and it runs inside the recompose region; a trusted balance
 * or a recorded high-water is enough to leave that region without it.
 */
function localHistoryAlreadyRecorded(): boolean {
  const active = getWalletRuntime()?.instance
  if (!active?.identityKey) return false
  const trusted = readTrustedBalance(active.identityKey, active.chain)
  if ((trusted ?? 0) > 0) return true
  const prefs = getHistoryBackupPrefs()
  return (prefs.highWaterSpendableSats ?? 0) > 0 || (prefs.highWaterActionCount ?? 0) > 0
}

/**
 * Best-effort historyReplica sync after create/unlock/restore (and debounced
 * post-spend push). Empty-local × remote edge case is isolated in
 * `historyEmptyGuard.ts` — auto paths never PUT an empty localState over a
 * protected remote blob.
 *
 * Push may be deferred or watchdog-blocked; empty-local **pull** is not —
 * restore/unlock must recover balance + TX history even when a prior backup
 * attempt is still marked open.
 */
export async function autoPushHistoryBackupIfConfigured(
  password: string,
  opts: AutoPushOpts = {},
): Promise<AutoSyncResult> {
  const result: AutoSyncResult = {
    pulled: false,
    pullError: null,
    skipReason: null,
  }
  if (password == null) {
    result.skipReason = 'wallet locked'
    return result
  }
  const reason = opts.reason ?? 'unlock'
  const allowEmptyPull =
    opts.allowEmptyPull ?? allowEmptyLocalHistoryPull(reason)
  try {
    const { ensureHistoryBackupUrlFromConfig } = await import('./cloudBackupHealth')
    ensureHistoryBackupUrlFromConfig()
  } catch {
    /* ignore */
  }
  if (!hasDeviceLinkBackupUrl()) {
    result.skipReason = 'no backup url'
    return result
  }

  const { appendAppLog } = await import('./appLog')

  // A wallet that already has history must not sit inside the recompose
  // region for an IndexedDB empty probe. That region excludes every send;
  // on 0.1.652 the probe was still in it 46s later and a signed 19-item
  // send was dropped with nothing broadcast.
  if (
    !opts.deferred &&
    (reason === 'unlock' || reason === 'create') &&
    localHistoryAlreadyRecorded()
  ) {
    appendAppLog(
      'info',
      `[cloud-backup] defer push after ${reason} — local history already on this device`,
    )
    scheduleHistoryBackupPush(reason)
    result.skipReason = 'known-local-history'
    return result
  }

  // Recovery pull first — never gated by the push crash-loop watchdog.
  // Ask whether this device is empty before any network call. The call sits
  // inside the recompose region, which excludes every send; a full wallet was
  // waiting out a remote history check (45s on the phone) and the item send
  // gave up with nothing signed.
  let remoteExists = false
  let remoteBytes: number | null = null
  if (allowEmptyPull) {
    try {
      const emptyLocal = await localToolboxStateLooksEmpty()
      const remote = emptyLocal ? await fetchRemoteBrc39Meta() : null
      remoteExists = Boolean(remote?.exists)
      remoteBytes = remote?.bytes ?? null
      const { historyPeers, pullHistoryPeerFirst } = await import('./historySource')
      const hasPeer = emptyLocal && historyPeers(getActiveWallet()?.identityKey ?? '').length > 0
      if ((remoteExists || hasPeer) && emptyLocal) {
        appendAppLog(
          'info',
          `[history] empty localState — pulling historyReplica (${hasPeer ? 'paired device first' : 'backup'})`,
        )
        try {
          if (reason === 'restore' || reason === 'restore-url') {
            await replaceLocalHistoryFromCloud(password)
          } else {
            await pullHistoryPeerFirst(password)
          }
          result.pulled = true
          await downloadAndMergeFriendsBackup().catch(() => 0)
          await downloadAndMergeActivityBackup().catch(() => 0)
        } catch (err) {
          const msg = errorText(err)
          result.pullError = msg
          appendAppLog('warn', `[cloud-backup] empty-local pull failed: ${msg}`)
          if (
            /decrypt|password|passphrase|auth|mac|argon|gcm|cipher|invalid/i.test(
              msg,
            )
          ) {
            appendAppLog(
              'warn',
              '[cloud-backup] history blob could not be decrypted with root key or unlock password',
            )
          }
        }
      }
    } catch (err) {
      const msg = errorText(err)
      appendAppLog('warn', `[cloud-backup] empty-local pull probe failed: ${msg}`)
    }
  }

  const blocked = backupBlockedReason()
  if (blocked) {
    appendAppLog('info', `[cloud-backup] skip push (${reason}) — ${blocked}`)
    result.skipReason = blocked
    return result
  }

  // Unlock/create/restore: never encrypt+upload on the hot path — Argon2 on a
  // ~26MB BRC-38 freezes the renderer so permission prompts never answer
  // (WALLET_BRIDGE_TIMEOUT). Nor read the baskets for the overwrite gate here:
  // the upload re-gates on its own read, and this runs inside the recompose
  // region every payment waits on.
  if (!opts.deferred && (reason === 'unlock' || reason === 'create' || reason === 'restore')) {
    appendAppLog('info', `[cloud-backup] defer push after ${reason} — keep UI free for permissions`)
    scheduleHistoryBackupPush(reason)
    return result
  }

  let attemptOpen = false
  let workTimer: ReturnType<typeof setTimeout> | null = null
  let timeOut: (err: Error) => void = () => undefined
  const workTimeout = new Promise<never>((_, reject) => {
    timeOut = reject
  })
  // Queueing behind storage is not a failed backup. On 0.1.677 every attempt
  // waited out a wall-clock timer behind the import or a frozen background
  // hold, never reached the export, and was then backed off as a crash, so
  // nothing uploaded for two days. The crash marker and the limit start
  // together, once the export holds storage.
  const exportStarted = () => {
    if (attemptOpen) return
    openBackupAttempt()
    attemptOpen = true
    workTimer = setTimeout(() => timeOut(new Error('auto-sync timed out')), AUTO_SYNC_WORK_MS)
  }
  try {
    appendAppLog('info', `[cloud-backup] auto-sync starting (${reason})`)
    await Promise.race([
      (async () => {
        let remote: Awaited<ReturnType<typeof fetchRemoteBrc39Meta>> = null
        if (!allowEmptyPull || remoteBytes == null) {
          remote = await fetchRemoteBrc39Meta()
          remoteExists = Boolean(remote?.exists)
          remoteBytes = remote?.bytes ?? null
        }

        const stillEmpty = await localToolboxStateLooksEmpty()
        const gate = decideEmptyHistoryOverwrite({
          remoteExists,
          remoteBytes,
          localLooksEmpty: stillEmpty,
        })
        if (gate.refusePush) {
          appendAppLog('info', `[cloud-backup] skip push — ${gate.reason}`)
          await uploadFriendsBackup().catch(() => undefined)
          await uploadActivityBackup().catch(() => undefined)
          return
        }

        // Opening the wallet changes nothing. The catch-up push after it only
        // uploads when the remote copy is behind; every real change schedules
        // its own push under its own reason.
        if (opts.deferred && (reason === 'unlock' || reason === 'create') && remote?.exists) {
          const local = await inspectLocalToolboxState()
          if (local.spendableSats === remote.spendableSats && local.actionCount === remote.actionCount) {
            appendAppLog(
              'info',
              `[cloud-backup] skip push (${reason}) — remote already current (spendable=${local.spendableSats} actions=${local.actionCount})`,
            )
            historyDirty = false
            return
          }
        }

        // Marked durably as the export starts: if the app dies inside the
        // export or Argon2id, the next launch sees an unclosed attempt and
        // backs off instead of repeating the crash.
        await uploadBrc39Backup(password, {
          passwordAlreadyVerified: true,
          priority: opts.priority,
          onExportStart: exportStarted,
        })
        closeBackupAttempt(true)
        attemptOpen = false
        await uploadFriendsBackup()
        await uploadActivityBackup().catch(() => undefined)
        historyDirty = false
      })(),
      workTimeout,
    ])
    appendAppLog('info', `[cloud-backup] auto-sync ok (${reason})`)
  } catch (err) {
    if (attemptOpen) closeBackupAttempt(false)
    const msg = errorText(err)
    if (
      err instanceof Error &&
      (err.name === 'HistoryDeferredForSpendError' ||
        /payment is waiting/i.test(msg))
    ) {
      historyDirty = true
      appendAppLog('info', `[cloud-backup] deferred (${reason}) — spend waiting`)
      scheduleHistoryBackupPush(reason)
      return result
    }
    if (
      err instanceof HistoryThinOverwriteError ||
      (err instanceof Error && err.name === 'HistoryThinOverwriteError')
    ) {
      appendAppLog('info', `[cloud-backup] auto-sync skipped (${reason}): ${msg}`)
      result.skipReason = msg
      return result
    }
    try {
      appendAppLog('warn', `[cloud-backup] auto-sync failed (${reason}): ${msg}`)
    } catch {
      /* ignore */
    }
    if (!result.pullError) result.pullError = msg
  } finally {
    if (workTimer) clearTimeout(workTimer)
  }
  return result
}

/**
 * A vault account just moved onto this device. The install that released it
 * flushed its history first, so the remote copy is newer than anything held
 * here: merge it before this device spends or pushes. A device that held the
 * account before still has its old local state, which the empty-local pull
 * never replaces and a later push would write over the newer copy.
 */
export async function mergeArrivedAccountHistory(
  password: string | null,
): Promise<AutoSyncResult> {
  const result: AutoSyncResult = { pulled: false, pullError: null, skipReason: null }
  if (!hasDeviceLinkBackupUrl()) {
    result.skipReason = 'no backup url'
    return result
  }
  const { appendAppLog } = await import('./appLog')
  const started = Date.now()
  try {
    const { historyPeers, pullHistoryPeerFirst } = await import('./historySource')
    const hasPeer = historyPeers(getActiveWallet()?.identityKey ?? '').length > 0
    if (!hasPeer) {
      const remote = await fetchRemoteBrc39Meta()
      if (remote == null) {
        result.pullError = 'Could not reach your backup host to check arrived history.'
        appendAppLog('warn', `[cloud-backup] arrived-account merge failed: ${result.pullError}`)
        return result
      }
      if (!remote.exists) {
        result.skipReason = 'no remote backup'
        return result
      }
    }
    await pullHistoryPeerFirst(password)
    result.pulled = true
    await downloadAndMergeFriendsBackup().catch(() => 0)
    await downloadAndMergeActivityBackup().catch(() => 0)
    appendAppLog('info', `[cloud-backup] arrived-account merge done ${Date.now() - started}ms`)
  } catch (err) {
    result.pullError = errorText(err)
    appendAppLog('warn', `[cloud-backup] arrived-account merge failed: ${result.pullError}`)
  }
  return result
}

export function deviceLinkObjectHint(identityKey: string): string | null {
  try {
    return historyBackupObjectUrl(identityKey)
  } catch {
    return null
  }
}

export function isHistoryBackupDirty(): boolean {
  return historyDirty
}
