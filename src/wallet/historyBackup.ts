import { signedIdentityFetch } from './identityRequestAuth'
import { isNetworkDisabled } from './networkPrefs'
import { getActiveWallet } from './session'

/**
 * historyReplica — export/import/upload/download BRC-39 (AES-256-GCM + Argon2id).
 * Replicates toolbox localState (managed change, baskets, remittance metadata).
 * Not chainIngest. See `layers.ts`.
 *
 * Crypto secret is derived from the wallet root key (not the unlock password).
 * Legacy password-encrypted blobs still decrypt; successful legacy pull schedules
 * a re-upload so the cloud upgrades to root-key encryption.
 */
import {
  importBRC38,
  parseBRC38Json,
  SetupClient,
  importBRC39,
  type BRC38ImportResult,
  type StorageProvider,
} from '@handcash/wallet-engine'
import { appendAppLog } from './appLog'
import { saveBackupFile, type BackupSaveOutcome } from './backupFileSave'
import { encryptBrc39Document, decryptBrc39Document } from './brc39Encrypt'
import { historyCryptoSecret } from './historyCryptoSecret'
import {
  getHistoryBackupPrefs,
  historyBackupObjectUrl,
  isUsingHandCashBackupService,
  noteSpendableHighWater,
  noteVerifiedRemoteBackup,
  setHistoryBackupPrefs,
  setSpendableHighWaterFromPush,
} from './historyBackupPrefs'
import {
  refreshHandCashServiceDirectory,
  tryIngestServiceDirectoryHeader,
} from './serviceDirectory'
import { bootWallet } from './session'
import { revealRootKeyHex } from './vault'
import { refreshCloudBackupHealth } from './cloudBackupHealth'
import { holdHistoryHost, probeRemoteBrc39, releaseHistoryHost } from './historyRemoteProbe'
import {
  archiveBrc39Locally,
  listLocalBrc39Archive,
  readLocalBrc39Archive,
} from './brc39LocalArchive'
import { runHistoryReplica, type HistoryReplicaPriority } from './walletCoordinator'
import {
  isNullMemberRejection,
  repairProvenTxReqHistoryNulls,
  type ProvenTxReqHistoryStore,
} from './brc38HistoryRepair'
import { decideHistoryPush, MIN_REMOTE_BYTES_TO_PROTECT } from './historyEmptyGuard'
import { ifMatchEtag } from './httpEtag'
import { richnessFromBrc38 } from './peerSnapshot'
import { purgeRetiredProofRequests, type ProofRequestStore } from './provenTxReqPurge'
import { assertHistoryDocumentEncryptable, HISTORY_BACKUP_MAX_BYTES } from './historyDocumentBudget'
import { inspectLocalToolboxState } from './layers'
import { exportBrc38JsonStreaming } from './brc38StreamExport'
import { activeAccountTakenElsewhere } from './vaultAccountHolding'
import { assertRuntimeCurrent, type WalletRuntime } from './walletRuntime'

const BRC39_MEDIA = 'application/vnd.brc39.wallet'

export type HistoryCryptoPath = 'root-key' | 'legacy-password'

export type HistoryImportResult = BRC38ImportResult & {
  crypto: HistoryCryptoPath
}

function asArrayBufferBytes(bytes: number[] | Uint8Array): Uint8Array<ArrayBuffer> {
  const src = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes)
  const out = new Uint8Array(src.byteLength)
  out.set(src)
  return out
}

function requireActiveRootKeyHex(): string {
  const active = getActiveWallet()
  if (!active?.rootKeyHex) throw new Error('Unlock the wallet first')
  return active.rootKeyHex
}

async function withActiveStorageProvider<T>(
  fn: (storage: StorageProvider, identityKey: string) => Promise<T>,
): Promise<T> {
  const active = getActiveWallet()
  if (!active) throw new Error('Unlock the wallet first')
  if (!active.wallet.storage.isActiveStorageProvider()) {
    throw new Error('Active wallet storage cannot export BRC-38/39 data')
  }
  return active.wallet.storage.runAsStorageProvider((storage) =>
    fn(storage, active.identityKey),
  )
}

/**
 * Export, and if BRC-38 validation trips over a null the monitor left in a
 * history note, clear those notes and export once more. Retrying without the
 * repair would fail identically, so a second refusal is the caller's problem.
 */
async function exportBrc38JsonRepairingNulls(
  storage: StorageProvider,
  identityKey: string,
): Promise<string> {
  try {
    return await exportBrc38JsonStreaming(storage, identityKey)
  } catch (err) {
    if (!isNullMemberRejection(err)) throw err
    appendAppLog('warn', `[cloud-backup] export rejected — ${(err as Error).message}`)
    await repairProvenTxReqHistoryNulls(
      storage as unknown as ProvenTxReqHistoryStore,
      identityKey,
    )
    return await exportBrc38JsonStreaming(storage, identityKey)
  }
}

export type CreateBrc39Opts = {
  /**
   * Skip the vault re-check. The session password was already proven at unlock,
   * and `revealRootKeyHex` costs a second 210k-iteration PBKDF2 on the UI thread
   * for no extra safety on automatic paths.
   */
  passwordAlreadyVerified?: boolean
  /**
   * Settings → History Upload: operator confirms overwriting a richer remote /
   * high-water. Auto paths never set this.
   */
  force?: boolean
  /**
   * `starved` stops yielding the historyReplica region to merely-queued spends.
   * Set only by the auto-push after its deferral budget is spent — see
   * {@link HistoryReplicaPriority}.
   */
  priority?: HistoryReplicaPriority
}

export class HistoryThinOverwriteError extends Error {
  readonly code = 'history-thin-overwrite' as const
  constructor(message: string) {
    super(message)
    this.name = 'HistoryThinOverwriteError'
  }
}

/**
 * Perform a signed HandCash history fetch, ingesting any signed service-directory
 * update header (`X-HandCash-Service-Directory`). When the vault is anchored to
 * the HandCash backup service identity key and the current endpoint fails with
 * a transport error or 410/5xx, refresh the signed service directory and retry
 * once against a newly verified endpoint.
 */
async function signedHistoryBackupFetch(
  rootKeyHex: string,
  identityKey: string,
  init: RequestInit,
  prefs = getHistoryBackupPrefs(),
): Promise<{ res: Response; url: string }> {
  const url = historyBackupObjectUrl(identityKey, prefs)
  const managed = isUsingHandCashBackupService(prefs)
  let firstErr: unknown
  try {
    const res = await signedIdentityFetch(rootKeyHex, 'history', url, init)
    tryIngestServiceDirectoryHeader(res.headers.get('X-HandCash-Service-Directory'))
    if (
      res.ok ||
      !managed ||
      (res.status !== 410 && res.status !== 301 && res.status !== 308 && res.status < 500)
    ) {
      return { res, url }
    }
    // Managed endpoint returned 410/301/308/5xx — check for a signed domain move.
    await refreshHandCashServiceDirectory({ force: true })
    const nextUrl = historyBackupObjectUrl(identityKey, getHistoryBackupPrefs())
    if (nextUrl === url) return { res, url }
    appendAppLog('info', `[cloud-backup] signed service directory moved endpoint → ${nextUrl}`)
    const retryRes = await signedIdentityFetch(rootKeyHex, 'history', nextUrl, init)
    tryIngestServiceDirectoryHeader(retryRes.headers.get('X-HandCash-Service-Directory'))
    return { res: retryRes, url: nextUrl }
  } catch (err) {
    firstErr = err
    if (!managed) throw err
  }
  await refreshHandCashServiceDirectory({ force: true })
  const nextUrl = historyBackupObjectUrl(identityKey, getHistoryBackupPrefs())
  if (nextUrl === url) throw firstErr
  appendAppLog('info', `[cloud-backup] signed service directory failover → ${nextUrl}`)
  const retryRes = await signedIdentityFetch(rootKeyHex, 'history', nextUrl, init)
  tryIngestServiceDirectoryHeader(retryRes.headers.get('X-HandCash-Service-Directory'))
  return { res: retryRes, url: nextUrl }
}

/**
 * Resolve remote richness for thin-backup protection without plaintext server
 * balance/action headers: reuse locally cached richness when the remote ETag
 * matches our last upload/restore/probe, fall back to legacy headers if a
 * third-party host still sends them, or decrypt the remote BRC-39 blob once
 * client-side and cache its richness under that ETag.
 */
async function resolveRemoteRichnessForPush(
  rootKeyHex: string,
  remote: {
    exists: boolean
    etag?: string | null
    bytes: number | null
    spendableSats: number | null
    actionCount: number | null
  } | null,
  prefs: ReturnType<typeof getHistoryBackupPrefs>,
  force: boolean,
): Promise<{ spendableSats: number | null; actionCount: number | null }> {
  if (!remote?.exists) return { spendableSats: null, actionCount: null }
  if (remote.etag && prefs.lastSyncedEtag && remote.etag === prefs.lastSyncedEtag) {
    const spendableSats = prefs.remoteVerifiedSpendableSats ?? prefs.highWaterSpendableSats
    const actionCount = prefs.remoteVerifiedActionCount ?? prefs.highWaterActionCount
    if (spendableSats != null && actionCount != null) {
      return { spendableSats, actionCount }
    }
  }
  if (remote.spendableSats != null && remote.actionCount != null) {
    return { spendableSats: remote.spendableSats, actionCount: remote.actionCount }
  }
  const protectedRemote =
    remote.bytes == null || remote.bytes >= MIN_REMOTE_BYTES_TO_PROTECT
  if (force || !protectedRemote) {
    return { spendableSats: null, actionCount: null }
  }
  try {
    const fetched = await fetchRemoteBrc39Bytes()
    if (!fetched) return { spendableSats: null, actionCount: null }
    const document = await decryptBrc39Document(fetched.bytes, historyCryptoSecret(rootKeyHex))
    const richness = richnessFromBrc38(document)
    noteVerifiedRemoteBackup(remote.etag ?? null, richness.spendableSats, richness.actionCount)
    return richness
  } catch (err) {
    appendAppLog(
      'warn',
      `[cloud-backup] could not verify encrypted remote backup richness — ${(err as Error)?.message ?? String(err)}`,
    )
    return { spendableSats: null, actionCount: null }
  }
}

async function extractUploadedEtag(res: Response): Promise<string | null> {
  const fromHeader = ifMatchEtag(res.headers.get('ETag'))
  if (fromHeader) return fromHeader
  try {
    const body = (await res.clone().json()) as { etag?: unknown } | null
    if (typeof body?.etag === 'string') return ifMatchEtag(body.etag)
  } catch {
    /* non-JSON response */
  }
  return null
}

/**
 * Live BRC-38 JSON under the caller's historyReplica session (or none).
 * `onStart` runs once the storage lock is held: everything before it is queueing.
 */
async function exportLiveBrc38Json(onStart?: () => void): Promise<string> {
  return withActiveStorageProvider(async (storage, identityKey) => {
    onStart?.()
    try {
      await purgeRetiredProofRequests(storage as unknown as ProofRequestStore)
    } catch (err) {
      appendAppLog('warn', `[proof-purge] skipped — ${(err as Error)?.message ?? String(err)}`)
    }
    return exportBrc38JsonRepairingNulls(storage, identityKey)
  })
}

async function encryptLiveDocument(rootKeyHex: string, json: string): Promise<Uint8Array> {
  const secret = historyCryptoSecret(rootKeyHex)
  appendAppLog('info', `[cloud-backup] BRC-38 document ${json.length} chars — encrypting (root-key)`)
  assertHistoryDocumentEncryptable(json)
  // Non-destructively mirror the exported BRC-38 snapshot into Rust SQLite WAL off-thread.
  void import('./rustEngineBridge').then(({ mirrorBrc38ToRustEngine }) =>
    mirrorBrc38ToRustEngine(json),
  )
  return asArrayBufferBytes(await encryptBrc39Document(json, secret))
}

function scheduleRootKeyMigratePush(): void {
  void import('./deviceSync')
    .then(({ scheduleHistoryBackupPush }) => {
      scheduleHistoryBackupPush('history-key-migrate')
    })
    .catch(() => {
      /* optional */
    })
}

/**
 * Decrypt + import: root-key secret first, then unlock password (legacy blobs).
 */
async function importBrc39Bytes(
  storage: StorageProvider,
  bytes: number[] | Uint8Array,
  rootKeyHex: string,
  legacyPassword: string | null | undefined,
  mode: 'merge' | 'restore',
): Promise<HistoryImportResult> {
  const secret = historyCryptoSecret(rootKeyHex)
  try {
    const result = await importBRC39(storage, bytes, secret, { mode })
    return { ...result, crypto: 'root-key' }
  } catch (rootErr) {
    const legacy = legacyPassword?.trim()
    if (!legacy) throw rootErr
    try {
      const result = await importBRC39(storage, bytes, legacy, { mode })
      appendAppLog(
        'info',
        '[cloud-backup] decrypted with legacy unlock password — will re-upload as root-key',
      )
      scheduleRootKeyMigratePush()
      return { ...result, crypto: 'legacy-password' }
    } catch {
      throw rootErr
    }
  }
}

/**
 * Snapshot toolbox state under historyReplica, then encrypt outside that lock.
 * Argon2id on a document this size must not block createAction / send, and a
 * document too large to encrypt at all is refused — see
 * `historyDocumentBudget.ts`.
 *
 * `password` is only used to prove vault access when not already verified —
 * the BRC-39 ciphertext is sealed to the root key.
 */
export async function createBrc39BackupBytes(
  password: string,
  opts: CreateBrc39Opts = {},
): Promise<Uint8Array> {
  if (!opts.passwordAlreadyVerified) await revealRootKeyHex(password)
  const active = getActiveWallet()
  if (!active) throw new Error('Unlock the wallet first')

  const json = await runHistoryReplica(() => exportLiveBrc38Json(), opts.priority)
  const out = await encryptLiveDocument(active.rootKeyHex, json)
  await archiveBrc39Locally({
    identityKey: active.identityKey,
    bytes: out,
    exportedAt: Date.now(),
  })
  return out
}

export async function restoreBrc39BackupBytes(
  bytes: number[] | Uint8Array,
  password?: string | null,
  mode: 'merge' | 'restore' = 'merge',
): Promise<HistoryImportResult> {
  const active = getActiveWallet()
  if (!active) throw new Error('Unlock the wallet first')
  // `password` is only a legacy BRC-39 decrypt fallback — not vault proof.
  // The import writes the live database, so it holds the history region:
  // token and item reads defer instead of projecting a half-merged basket.
  return runHistoryReplica(
    () =>
      withActiveStorageProvider((storage) =>
        importBrc39Bytes(storage, bytes, active.rootKeyHex, password, mode),
      ),
    'starved',
  )
}

/**
 * Merge a handover (draft BRC-249) from an install that lost the active
 * account: newer rows win, nothing is replaced, and the document must be for
 * this identity and chain.
 */
export async function mergeHandoverDocument(runtime: WalletRuntime, json: string): Promise<BRC38ImportResult> {
  const active = runtime.instance
  if (!active.wallet.storage.isActiveStorageProvider()) throw new Error('Active wallet storage cannot import BRC-38 data')
  const document = parseBRC38Json(json)
  if (document.user.identityKey !== active.identityKey) throw new Error('Handover is for another wallet')
  if (document.sourceStorage.chain !== active.chain) throw new Error('Handover is for another chain')
  return runHistoryReplica(() =>
    active.wallet.storage.runAsStorageProvider(async (storage) => {
      assertRuntimeCurrent(runtime)
      return importBRC38(storage, document, { mode: 'merge' })
    }),
  )
}

/** Saved only once the file reads back intact; cancelling the dialog saves nothing. */
export async function exportBrc39ToFile(
  password: string,
  opts: CreateBrc39Opts = {},
): Promise<BackupSaveOutcome> {
  const bytes = await createBrc39BackupBytes(password, opts)
  const active = getActiveWallet()
  const tag = active?.identityKey?.slice(0, 8) ?? 'wallet'
  return saveBackupFile(`wallet-${tag}.brc39`, bytes)
}

export async function importBrc39FromFile(
  file: File,
  password?: string | null,
): Promise<HistoryImportResult> {
  const buf = new Uint8Array(await file.arrayBuffer())
  if (buf.length < 64) throw new Error('File is too small to be a BRC-39 backup')
  return restoreBrc39BackupBytes(buf, password, 'merge')
}

/**
 * Export under historyReplica only; encrypt + PUT run unlocked so a sequential
 * mint / pay is not stuck on "Preparing payment" behind Argon2 + upload.
 *
 * Fail-closed: will not PUT a thinner managed balance over a richer remote /
 * high-water unless {@link CreateBrc39Opts.force} or local actionCount proves
 * UTXOs were spent.
 */
export async function uploadBrc39Backup(
  password: string,
  opts: CreateBrc39Opts & {
    /**
     * The export holds storage and starts work. Time spent before this is
     * waiting behind other storage work, not a stuck or crashing backup.
     */
    onExportStart?: () => void
  } = {},
): Promise<{
  url: string
  exportedAt: number
  spendableSats: number
  actionCount: number
}> {
  if (isNetworkDisabled()) {
    throw new Error('Network access is disabled in wallet settings.')
  }
  if (!opts.passwordAlreadyVerified) await revealRootKeyHex(password)
  const active = getActiveWallet()
  if (!active) throw new Error('Unlock the wallet first')
  if (activeAccountTakenElsewhere(active)) {
    // The backup now belongs to the install that took the account (draft BRC-249).
    const msg = 'another device holds this wallet; its changes go there as a handover'
    appendAppLog('info', `[cloud-backup] skip upload — ${msg}`)
    throw new HistoryThinOverwriteError(msg)
  }

  const prefs = getHistoryBackupPrefs()
  const url = historyBackupObjectUrl(active.identityKey, prefs)

  const inspectAt = Date.now()
  const local = await inspectLocalToolboxState()
  const remote = await fetchRemoteBrc39Meta()
  const inspectMs = Date.now() - inspectAt
  if (inspectMs > 250) appendAppLog('info', `[cloud-backup] inspect done ${inspectMs}ms`)
  if (remote == null && opts.force !== true) {
    const msg = 'refuse history upload while remote BRC-39 metadata is unavailable'
    appendAppLog('warn', `[cloud-backup] skip upload — ${msg}`)
    setHistoryBackupPrefs({ lastError: msg })
    throw new HistoryThinOverwriteError(msg)
  }
  if (opts.force !== true && remote?.exists && !remote.etag) {
    const msg = 'refuse history upload without remote ETag for conditional If-Match'
    appendAppLog('warn', `[cloud-backup] skip upload — ${msg}`)
    setHistoryBackupPrefs({ lastError: msg })
    throw new HistoryThinOverwriteError(msg)
  }
  const prefsNow = getHistoryBackupPrefs()
  const remoteRichness = await resolveRemoteRichnessForPush(
    active.rootKeyHex,
    remote,
    prefsNow,
    opts.force === true,
  )
  const gate = decideHistoryPush({
    remoteExists: remote?.exists ?? false,
    remoteBytes: remote?.bytes ?? null,
    localLooksEmpty: local.looksEmpty,
    localSpendableSats: local.spendableSats,
    localActionCount: local.actionCount,
    remoteSpendableSats: remoteRichness.spendableSats,
    remoteActionCount: remoteRichness.actionCount,
    highWaterSpendableSats: prefsNow.highWaterSpendableSats,
    highWaterActionCount: prefsNow.highWaterActionCount,
    force: opts.force === true,
  })
  if (gate.refusePush) {
    const msg = gate.reason ?? 'refuse thin history overwrite'
    appendAppLog('info', `[cloud-backup] skip upload — ${msg}`)
    setHistoryBackupPrefs({ lastError: msg })
    throw new HistoryThinOverwriteError(msg)
  }

  const queuedAt = Date.now()
  let exportAt = queuedAt
  const json = await runHistoryReplica(
    () =>
      exportLiveBrc38Json(() => {
        exportAt = Date.now()
        opts.onExportStart?.()
      }),
    opts.priority,
  )
  const encryptAt = Date.now()
  appendAppLog(
    'info',
    `[cloud-backup] export done ${encryptAt - exportAt}ms waited=${exportAt - queuedAt}ms chars=${json.length}`,
  )
  const bytes = asArrayBufferBytes(await encryptLiveDocument(active.rootKeyHex, json))
  await archiveBrc39Locally({
    identityKey: active.identityKey,
    bytes,
    exportedAt: Date.now(),
  })
  appendAppLog('info', `[cloud-backup] encrypt done ${Date.now() - encryptAt}ms bytes=${bytes.byteLength}`)

  const exportedAt = Date.now()
  appendAppLog(
    'info',
    `[cloud-backup] uploading ${bytes.byteLength} bytes → ${url}`,
  )

  const { res, url: usedUrl } = await signedHistoryBackupFetch(
    active.rootKeyHex,
    active.identityKey,
    {
      method: 'PUT',
      headers: {
        ...(remote?.etag ? { 'If-Match': remote.etag } : {}),
        'Content-Type': BRC39_MEDIA,
        Accept: 'application/json, application/octet-stream, */*',
        'X-HandCash-Exported-At': String(exportedAt),
      },
      body: new Blob([bytes], { type: BRC39_MEDIA }),
    },
    prefs,
  )
  if (!res.ok) {
    const detail = (await res.text().catch(() => '')).slice(0, 200)
    const msg = `Upload failed (${res.status})${detail ? `: ${detail}` : ''}`
    appendAppLog('error', `[cloud-backup] ${msg}`)
    if (res.status === 429 || res.status >= 500) {
      holdHistoryHost(usedUrl, res.status, res.headers.get('Retry-After'), `upload ${res.status}`)
    }
    setHistoryBackupPrefs({ lastError: msg })
    void refreshCloudBackupHealth()
    throw new Error(msg)
  }

  const uploadedEtag = await extractUploadedEtag(res)
  releaseHistoryHost(usedUrl)
  setHistoryBackupPrefs({ lastUploadedAt: exportedAt, lastError: null })
  setSpendableHighWaterFromPush(local.spendableSats, local.actionCount, uploadedEtag)
  appendAppLog('info', `[cloud-backup] upload ok (root-key) put done ${Date.now() - exportedAt}ms`)
  void refreshCloudBackupHealth()
  return {
    url: usedUrl,
    exportedAt,
    spendableSats: local.spendableSats,
    actionCount: local.actionCount,
  }
}

/** Probe remote blob age / richness without downloading/merging. */
export async function fetchRemoteBrc39Meta(): Promise<{
  exists: boolean
  exportedAt: number | null
  bytes: number | null
  spendableSats: number | null
  actionCount: number | null
  etag?: string | null
} | null> {
  if (isNetworkDisabled()) return null
  const active = getActiveWallet()
  if (!active) return null
  const prefs = getHistoryBackupPrefs()
  let url: string
  try {
    url = historyBackupObjectUrl(active.identityKey, prefs)
  } catch {
    return null
  }
  const head = await probeRemoteBrc39(
    active.rootKeyHex,
    url,
    `${BRC39_MEDIA}, application/octet-stream, */*`,
  )
  switch (head.kind) {
    case 'absent':
      return { exists: false, exportedAt: null, bytes: null, spendableSats: null, actionCount: null }
    case 'present':
      return {
        exists: true,
        etag: head.etag,
        exportedAt: head.exportedAt,
        bytes: head.bytes,
        spendableSats: head.spendableSats,
        actionCount: head.actionCount,
      }
    case 'refused':
    case 'unavailable':
      return null
  }
}

/** The remote blob as bytes, for reading without importing. Null when absent or unreachable. */
export async function fetchRemoteBrc39Bytes(): Promise<{
  bytes: Uint8Array
  exportedAt: number | null
} | null> {
  if (isNetworkDisabled()) return null
  const active = getActiveWallet()
  if (!active) return null
  let res: Response
  try {
    const fetched = await signedHistoryBackupFetch(
      active.rootKeyHex,
      active.identityKey,
      {
        method: 'GET',
        headers: { Accept: `${BRC39_MEDIA}, application/octet-stream, */*` },
      },
      getHistoryBackupPrefs(),
    )
    res = fetched.res
  } catch {
    return null
  }
  if (!res.ok) return null
  const exportedAt = Number(res.headers.get('X-HandCash-Exported-At') || '')
  return {
    bytes: await readBoundedBackup(res),
    exportedAt: Number.isFinite(exportedAt) && exportedAt > 0 ? exportedAt : null,
  }
}

/**
 * Stages of a cloud restore, in the order they run. Reported through
 * `HistoryRestoreProgress.onStage` so a panel's progress is a projection of
 * work done. Domain code only; no UI imports.
 */
export type HistoryRestoreDomainStage = 'download' | 'validate' | 'merge' | 'reboot'

export type HistoryRestoreProgress = {
  onStage?: (stage: HistoryRestoreDomainStage) => void
}

export async function downloadAndRestoreBrc39Backup(
  password?: string | null,
  progress?: HistoryRestoreProgress,
): Promise<HistoryImportResult> {
  return runHistoryReplica(() =>
    downloadAndRestoreBrc39BackupExclusive(password, progress),
  )
}

async function downloadAndRestoreBrc39BackupExclusive(
  password?: string | null,
  progress?: HistoryRestoreProgress,
): Promise<HistoryImportResult> {
  if (isNetworkDisabled()) {
    throw new Error('Network access is disabled in wallet settings.')
  }
  const active = getActiveWallet()
  if (!active) throw new Error('Unlock the wallet first')

  const prefs = getHistoryBackupPrefs()
  // Validate configured URL early so file-only mode throws synchronously.
  historyBackupObjectUrl(active.identityKey, prefs)

  progress?.onStage?.('download')
  const { res } = await signedHistoryBackupFetch(
    active.rootKeyHex,
    active.identityKey,
    {
      method: 'GET',
      headers: { Accept: `${BRC39_MEDIA}, application/octet-stream, */*` },
    },
    prefs,
  )
  if (res.status === 404) throw new Error('No BRC-39 backup found at this URL')
  if (!res.ok) {
    const detail = (await res.text().catch(() => '')).slice(0, 200)
    throw new Error(`Download failed (${res.status})${detail ? `: ${detail}` : ''}`)
  }

  const remoteExportedAt = Number(res.headers.get('X-HandCash-Exported-At') || '')
  const remoteEtag = ifMatchEtag(res.headers.get('ETag'))
  const buf = await readBoundedBackup(res)
  progress?.onStage?.('merge')
  const result = await withActiveStorageProvider((storage) =>
    importBrc39Bytes(storage, buf, active.rootKeyHex, password, 'merge'),
  )
  setHistoryBackupPrefs({
    lastError: null,
    lastUploadedAt:
      Number.isFinite(remoteExportedAt) && remoteExportedAt > 0
        ? Math.max(remoteExportedAt, prefs.lastUploadedAt ?? 0)
        : Date.now(),
  })
  appendAppLog(
    'info',
    `[cloud-backup] restored ${buf.byteLength} bytes via ${result.crypto} (inserts=${result.inserts} updates=${result.updates})`,
  )
  try {
    const state = await inspectLocalToolboxState()
    noteSpendableHighWater(state.spendableSats, state.actionCount)
    noteVerifiedRemoteBackup(remoteEtag, state.spendableSats, state.actionCount)
  } catch {
    /* high-water best-effort */
  }
  void refreshCloudBackupHealth()
  return result
}

/** Recover into a separate database. The current ledger is never deleted.
 * Validate and import fully before selecting the replacement; on boot failure
 * select and reopen the original database. A process death at the selection
 * boundary leaves either the original or a complete replacement selected. */
export async function replaceLocalHistoryFromCloud(
  password?: string | null,
  progress?: HistoryRestoreProgress,
): Promise<HistoryImportResult> {
  const active = getActiveWallet()
  if (!active) throw new Error('Unlock the wallet first')
  const { rootKeyHex, handle, chain, identityKey, accountIndex, vaultMaster, mnemonic } = active
  progress?.onStage?.('download')
  const prefs = getHistoryBackupPrefs()
  historyBackupObjectUrl(identityKey, prefs)
  const { res: response } = await signedHistoryBackupFetch(rootKeyHex, identityKey, {}, prefs)
  if (!response.ok) throw new Error(`Download failed (${response.status})`)
  const remoteExportedAt = Number(response.headers.get('X-HandCash-Exported-At') || '')
  const remoteEtag = ifMatchEtag(response.headers.get('ETag'))
  const bytes = await readBoundedBackup(response)
  progress?.onStage?.('validate')
  let crypto: HistoryCryptoPath = 'root-key'
  let document
  try { document = await decryptBrc39Document(bytes, historyCryptoSecret(rootKeyHex)) }
  catch (error) {
    if (!password?.trim()) throw error
    document = await decryptBrc39Document(bytes, password.trim())
    crypto = 'legacy-password'
  }
  if (document.user.identityKey !== identityKey || document.sourceStorage.chain !== chain) {
    throw new Error('Backup identity or chain does not match this wallet')
  }
  const { toolboxDatabaseName, originalToolboxDatabaseName, selectToolboxDatabase } = await import('./vaultAccounts')
  const account = { chain, handle, accountIndex }
  const original = toolboxDatabaseName(account)
  const replacement = originalToolboxDatabaseName(account) + '-restore-' + globalThis.crypto.randomUUID()
  const stage = await SetupClient.createStorageIdb({ chain, rootKeyHex, databaseName: replacement })
  let result: BRC38ImportResult
  try {
    progress?.onStage?.('merge')
    result = await importBRC38(stage, document, { mode: 'merge' })
  } finally { await stage.destroy() }
  // No network/crypto remains inside the wallet's exclusive mutation region.
  await runHistoryReplica(async () => {
    if (getActiveWallet() !== active || toolboxDatabaseName(account) !== original) {
      throw new Error('Wallet changed during recovery; original history retained')
    }
    const { echoAllDerivedOutputs, recoverEchoedChange } = await import('./reimportDerivedChange')
    await echoAllDerivedOutputs(active)
    selectToolboxDatabase(account, replacement)
    active.monitor?.stopTasks?.()
    progress?.onStage?.('reboot')
    try {
      const next = await bootWallet({ rootKeyHex, handle, chain, accountIndex, vaultMaster, mnemonic })
      if (next.identityKey !== identityKey) throw new Error('Replacement wallet identity mismatch')
      await recoverEchoedChange(next)
    } catch (error) {
      selectToolboxDatabase(account, original)
      await bootWallet({ rootKeyHex, handle, chain, accountIndex, vaultMaster, mnemonic })
      throw error
    }
  })
  if (crypto === 'legacy-password') scheduleRootKeyMigratePush()
  setHistoryBackupPrefs({
    lastError: null,
    lastUploadedAt:
      Number.isFinite(remoteExportedAt) && remoteExportedAt > 0
        ? Math.max(remoteExportedAt, prefs.lastUploadedAt ?? 0)
        : Date.now(),
  })
  try {
    const state = await inspectLocalToolboxState()
    noteSpendableHighWater(state.spendableSats, state.actionCount)
    noteVerifiedRemoteBackup(remoteEtag, state.spendableSats, state.actionCount)
  } catch {
    /* high-water best-effort */
  }
  appendAppLog('info', `[cloud-backup] recovered into ${replacement}; original retained at ${original}`)
  void refreshCloudBackupHealth()
  return { ...result, crypto }
}

export async function readBoundedBackup(response: Response): Promise<Uint8Array<ArrayBuffer>> {
  const max = HISTORY_BACKUP_MAX_BYTES
  const tooLarge = `Backup exceeds ${max / (1024 * 1024)} MB`
  if (Number(response.headers.get('Content-Length')) > max) throw new Error(tooLarge)
  const reader = response.body?.getReader()
  if (!reader) throw new Error('Empty backup')
  const chunks: Uint8Array[] = []
  let size = 0
  try {
    for (;;) {
      const { done, value } = await reader.read()
      if (done) break
      size += value.byteLength
      if (size > max) { await reader.cancel(); throw new Error(tooLarge) }
      chunks.push(value)
    }
  } finally { reader.releaseLock() }
  const out = new Uint8Array(size)
  let offset = 0
  for (const chunk of chunks) { out.set(chunk, offset); offset += chunk.byteLength }
  if (size < 64) throw new Error('Backup is too small')
  return out
}

/** Merge a write-once on-device UTXO snapshot back into localState. */
export async function restoreLocalBrc39Archive(
  password: string | null | undefined,
  snapshotId: string,
): Promise<HistoryImportResult> {
  const active = getActiveWallet()
  if (!active) throw new Error('Unlock the wallet first')
  const buf = await readLocalBrc39Archive({
    identityKey: active.identityKey,
    id: snapshotId,
  })
  if (buf.length < 64) throw new Error('Local UTXO archive is too small')
  const result = await restoreBrc39BackupBytes(buf, password, 'merge')
  appendAppLog(
    'info',
    `[utxo-archive] restored local snapshot ${snapshotId} via ${result.crypto}`,
  )
  return result
}

export { listLocalBrc39Archive, requireActiveRootKeyHex }