import { storageRegistry } from '../storage/registry'
import { durableGetItem, durableSetItem } from './durableStorage'
import { accountLocalKey } from './accountLocalKeys'
import { vaultLocalKey } from './vaultLocalKeys'
import { DEFAULT_HISTORY_BACKUP_SETUP_URL, getWalletConfigPrefs } from './walletConfig'
import {
  activeHandCashBackupServiceIdentityKey,
  isHandCashBackupServiceUrl,
  resolveHandCashHistoryBackupCandidates,
  resolveHandCashHistoryBackupUrl,
} from './serviceDirectory'
import { HANDCASH_BACKUP_SERVICE_IDENTITY_KEY } from './handcashTrustRoot'
import { HistoryHostChangeBlockedError, historyHostChangeRefusal } from './historyHostGuard'

export { HistoryHostChangeBlockedError }

const KEY = storageRegistry.historyBackup.key

/**
 * HandCash BRC-39 host (BRC-CLOUD). Applied automatically unless the user
 * chose “no backup” or a custom host.
 */
export const SUGGESTED_HISTORY_BACKUP_BASE_URL = DEFAULT_HISTORY_BACKUP_SETUP_URL

/**
 * Optional remote base URL for BRC-39 blob storage.
 * Empty only after explicit "no backup". Otherwise HandCash cloud is applied
 * by {@link ensureHandCashServiceDefaults} / setup. Override with
 * VITE_HISTORY_BACKUP_BASE_URL when you want a pre-filled default.
 * @deprecated Prefer SUGGESTED_HISTORY_BACKUP_BASE_URL for UI defaults.
 */
export const DEFAULT_HISTORY_BACKUP_BASE_URL =
  (typeof import.meta !== 'undefined' &&
    typeof import.meta.env?.VITE_HISTORY_BACKUP_BASE_URL === 'string' &&
    import.meta.env.VITE_HISTORY_BACKUP_BASE_URL.trim()) ||
  ''

export type HistoryBackupPrefs = {
  /** Remote base URL (no trailing slash). Empty = file-only backups. */
  baseUrl: string
  /**
   * Cryptographic service identity key when anchored to a managed backup service
   * (such as HandCash BRC-39 backup). Null/absent for custom user URLs or file-only.
   */
  serviceIdentityKey?: string | null
  lastUploadedAt: number | null
  lastError: string | null
  /**
   * Highest managed spendable (sats) seen on this install for the linked
   * identity. Auto-push may not drop below this without a higher actionCount
   * (proof UTXOs were spent). Survives IDB wipe; cleared only by force upload
   * that deliberately ratchets down, or when a richer snapshot is restored.
   */
  highWaterSpendableSats: number | null
  /** Action count paired with {@link highWaterSpendableSats}. */
  highWaterActionCount: number | null
  /** ETag of the last remote BRC-39 blob uploaded, restored, or decrypted here. */
  lastSyncedEtag?: string | null
  /** Client-verified spendable sats for {@link lastSyncedEtag} (never sent in plaintext headers). */
  remoteVerifiedSpendableSats?: number | null
  /** Client-verified action count for {@link lastSyncedEtag} (never sent in plaintext headers). */
  remoteVerifiedActionCount?: number | null
}

const DEFAULTS: HistoryBackupPrefs = {
  baseUrl: DEFAULT_HISTORY_BACKUP_BASE_URL,
  serviceIdentityKey: null,
  lastUploadedAt: null,
  lastError: null,
  highWaterSpendableSats: null,
  highWaterActionCount: null,
  lastSyncedEtag: null,
  remoteVerifiedSpendableSats: null,
  remoteVerifiedActionCount: null,
}

function normalizeBaseUrl(raw: string): string {
  return raw.trim().replace(/\/+$/, '')
}

type StoredPrefs = Partial<HistoryBackupPrefs> & { customBaseUrl?: string; provider?: string }

function readStored(key: string): StoredPrefs | null {
  try {
    const raw = durableGetItem(key)
    return raw ? (JSON.parse(raw) as StoredPrefs) : null
  } catch {
    return null
  }
}

function storedBaseUrl(stored: StoredPrefs | null): string | null {
  if (!stored) return null
  if (typeof stored.baseUrl === 'string') return stored.baseUrl
  return typeof stored.customBaseUrl === 'string' && stored.customBaseUrl ? stored.customBaseUrl : null
}

function storedServiceIdentityKey(stored: StoredPrefs | null): string | null {
  if (!stored) return null
  if (typeof stored.serviceIdentityKey === 'string' && stored.serviceIdentityKey.trim()) {
    return stored.serviceIdentityKey.trim().toLowerCase()
  }
  return null
}

function isHandCashIdentityAnchor(key: string | null | undefined): boolean {
  if (!key) return false
  const lower = key.trim().toLowerCase()
  return (
    lower === HANDCASH_BACKUP_SERVICE_IDENTITY_KEY ||
    lower === activeHandCashBackupServiceIdentityKey()
  )
}

/**
 * The backup host is vault policy: it lives on the master account's record and
 * every sub-account uses it. Upload status and the spend-down high-water
 * describe one account's own blob (`/v1/wallets/<identityKey>/…`) and stay on
 * that account's record.
 */
export function getHistoryBackupPrefs(): HistoryBackupPrefs {
  try {
    const ownKey = accountLocalKey(KEY)
    const parsed = readStored(ownKey)
    const vaultKey = vaultLocalKey(KEY)
    const vault = vaultKey === ownKey ? parsed : readStored(vaultKey)
    const baseUrl = normalizeBaseUrl(
      storedBaseUrl(vault) ?? storedBaseUrl(parsed) ?? DEFAULT_HISTORY_BACKUP_BASE_URL,
    )
    const rawServiceKey = storedServiceIdentityKey(vault) ?? storedServiceIdentityKey(parsed)
    const serviceIdentityKey =
      rawServiceKey ??
      (baseUrl && isHandCashBackupServiceUrl(baseUrl)
        ? activeHandCashBackupServiceIdentityKey()
        : null)
    if (!parsed) return { ...DEFAULTS, baseUrl, serviceIdentityKey }
    return {
      baseUrl,
      serviceIdentityKey,
      lastUploadedAt:
        typeof parsed.lastUploadedAt === 'number' ? parsed.lastUploadedAt : null,
      lastError: typeof parsed.lastError === 'string' ? parsed.lastError : null,
      highWaterSpendableSats:
        typeof parsed.highWaterSpendableSats === 'number' &&
        Number.isFinite(parsed.highWaterSpendableSats)
          ? Math.max(0, Math.trunc(parsed.highWaterSpendableSats))
          : null,
      highWaterActionCount:
        typeof parsed.highWaterActionCount === 'number' &&
        Number.isFinite(parsed.highWaterActionCount)
          ? Math.max(0, Math.trunc(parsed.highWaterActionCount))
          : null,
      lastSyncedEtag:
        typeof parsed.lastSyncedEtag === 'string' && parsed.lastSyncedEtag.trim()
          ? parsed.lastSyncedEtag.trim()
          : null,
      remoteVerifiedSpendableSats:
        typeof parsed.remoteVerifiedSpendableSats === 'number' &&
        Number.isFinite(parsed.remoteVerifiedSpendableSats)
          ? Math.max(0, Math.trunc(parsed.remoteVerifiedSpendableSats))
          : null,
      remoteVerifiedActionCount:
        typeof parsed.remoteVerifiedActionCount === 'number' &&
        Number.isFinite(parsed.remoteVerifiedActionCount)
          ? Math.max(0, Math.trunc(parsed.remoteVerifiedActionCount))
          : null,
    }
  } catch {
    return { ...DEFAULTS }
  }
}

function prefsAfter(current: HistoryBackupPrefs, patch: Partial<HistoryBackupPrefs>): HistoryBackupPrefs {
  const nextBaseUrl =
    patch.baseUrl !== undefined ? normalizeBaseUrl(patch.baseUrl) : current.baseUrl
  let nextServiceKey = current.serviceIdentityKey ?? null
  if (patch.serviceIdentityKey !== undefined) {
    nextServiceKey = patch.serviceIdentityKey ? patch.serviceIdentityKey.trim().toLowerCase() : null
  } else if (patch.baseUrl !== undefined) {
    nextServiceKey =
      nextBaseUrl && isHandCashBackupServiceUrl(nextBaseUrl)
        ? activeHandCashBackupServiceIdentityKey()
        : null
  }
  return {
    ...current,
    ...patch,
    baseUrl: nextBaseUrl,
    serviceIdentityKey: nextServiceKey,
  }
}

/** The prefs a write of `patch` would produce, without writing anything. */
export function previewHistoryBackupPrefs(patch: Partial<HistoryBackupPrefs>): HistoryBackupPrefs {
  return prefsAfter(getHistoryBackupPrefs(), patch)
}

/**
 * Write prefs. Changing or clearing the backup host throws
 * {@link HistoryHostChangeBlockedError} while another install holds one of the
 * vault's wallets or a move is running (`historyHostGuard.ts`); use
 * `changeHistoryHost` for the full, checked change. `skipHostGuard` is for
 * putting a host back after a failed change.
 */
export function setHistoryBackupPrefs(
  patch: Partial<HistoryBackupPrefs>,
  opts: { skipHostGuard?: boolean } = {},
): HistoryBackupPrefs {
  const current = getHistoryBackupPrefs()
  const next = prefsAfter(current, patch)
  if (!opts.skipHostGuard && (patch.baseUrl !== undefined || patch.serviceIdentityKey !== undefined)) {
    const refusal = historyHostChangeRefusal(
      resolveHistoryBackupBaseUrl(current),
      resolveHistoryBackupBaseUrl(next),
    )
    if (refusal) throw new HistoryHostChangeBlockedError(refusal)
  }
  const ownKey = accountLocalKey(KEY)
  const vaultKey = vaultLocalKey(KEY)
  if (vaultKey === ownKey) {
    durableSetItem(ownKey, JSON.stringify(next))
    return next
  }
  const vaultStored = readStored(vaultKey)
  // A sub-account host saved before backup went vault-wide becomes the vault's
  // when the vault has none; it is never dropped from the account silently.
  const promoteLegacy =
    storedBaseUrl(vaultStored) == null && storedBaseUrl(readStored(ownKey)) != null
  const { baseUrl, serviceIdentityKey, ...accountState } = next
  if (patch.baseUrl !== undefined || patch.serviceIdentityKey !== undefined || promoteLegacy) {
    durableSetItem(vaultKey, JSON.stringify({ ...vaultStored, baseUrl, serviceIdentityKey }))
  }
  durableSetItem(ownKey, JSON.stringify(accountState))
  return next
}

/**
 * Ratchet local spendable high-water up. Never lowers — thin restores must not
 * erase the floor that blocks clobbering a richer cloud blob.
 */
export function noteSpendableHighWater(spendableSats: number, actionCount: number): void {
  const sats = Math.max(0, Math.trunc(spendableSats))
  const actions = Math.max(0, Math.trunc(actionCount))
  const prefs = getHistoryBackupPrefs()
  const prior = prefs.highWaterSpendableSats
  if (prior != null && sats <= prior) return
  setHistoryBackupPrefs({
    highWaterSpendableSats: sats,
    highWaterActionCount: actions,
  })
}

/**
 * Record client-verified richness for a specific remote BRC-39 ETag (from our
 * own upload, a restore, or decrypting an unseen remote blob) so subsequent
 * thin-backup checks do not need plaintext balance/action headers.
 */
export function noteVerifiedRemoteBackup(
  etag: string | null,
  spendableSats: number,
  actionCount: number,
): void {
  if (!etag?.trim()) return
  setHistoryBackupPrefs({
    lastSyncedEtag: etag.trim(),
    remoteVerifiedSpendableSats: Math.max(0, Math.trunc(spendableSats)),
    remoteVerifiedActionCount: Math.max(0, Math.trunc(actionCount)),
  })
}

/**
 * After a guarded push (or forced operator upload), align high-water to what
 * we actually published so future spend-downs compare against the new baseline.
 */
export function setSpendableHighWaterFromPush(
  spendableSats: number,
  actionCount: number,
  etag?: string | null,
): void {
  const sats = Math.max(0, Math.trunc(spendableSats))
  const actions = Math.max(0, Math.trunc(actionCount))
  setHistoryBackupPrefs({
    highWaterSpendableSats: sats,
    highWaterActionCount: actions,
    ...(etag !== undefined
      ? {
          lastSyncedEtag: etag?.trim() || null,
          remoteVerifiedSpendableSats: etag?.trim() ? sats : null,
          remoteVerifiedActionCount: etag?.trim() ? actions : null,
        }
      : {}),
  })
}

/** True when this vault uses the HandCash-managed backup service (by key or known origin). */
export function isUsingHandCashBackupService(prefs = getHistoryBackupPrefs()): boolean {
  const saved = normalizeBaseUrl(prefs.baseUrl)
  if (!saved && !prefs.serviceIdentityKey) return false
  if (isHandCashIdentityAnchor(prefs.serviceIdentityKey)) {
    return !saved || isHandCashBackupServiceUrl(saved)
  }
  return Boolean(saved && isHandCashBackupServiceUrl(saved))
}

export function resolveHistoryBackupBaseUrl(prefs = getHistoryBackupPrefs()): string {
  const saved = normalizeBaseUrl(prefs.baseUrl)
  if (!saved && !isHandCashIdentityAnchor(prefs.serviceIdentityKey)) return ''
  if (isUsingHandCashBackupService(prefs)) {
    return resolveHandCashHistoryBackupUrl(saved || SUGGESTED_HISTORY_BACKUP_BASE_URL)
  }
  return saved
}

/** Display value: saved/resolved URL, else the suggested HandCash cloud host. */
export function displayHistoryBackupBaseUrl(prefs = getHistoryBackupPrefs()): string {
  const saved = resolveHistoryBackupBaseUrl(prefs)
  return saved || resolveHandCashHistoryBackupUrl(SUGGESTED_HISTORY_BACKUP_BASE_URL)
}

/** Persist HandCash cloud when the user has none yet (not if they chose no backup). */
export function ensureSuggestedHistoryBackupUrl(): HistoryBackupPrefs {
  const prefs = getHistoryBackupPrefs()
  if (prefs.baseUrl.trim() || prefs.serviceIdentityKey) return prefs
  if (getWalletConfigPrefs().mode === 'none') return prefs
  return setHistoryBackupPrefs({
    baseUrl: resolveHandCashHistoryBackupUrl(SUGGESTED_HISTORY_BACKUP_BASE_URL),
    serviceIdentityKey: activeHandCashBackupServiceIdentityKey(),
  })
}

/** Ordered PUT/GET candidate URLs for failover when anchored to HandCash backup service. */
export function historyBackupCandidateObjectUrls(
  identityKey: string,
  prefs = getHistoryBackupPrefs(),
): string[] {
  const id = encodeURIComponent(identityKey.trim())
  if (isUsingHandCashBackupService(prefs)) {
    return resolveHandCashHistoryBackupCandidates(
      normalizeBaseUrl(prefs.baseUrl) || SUGGESTED_HISTORY_BACKUP_BASE_URL,
    ).map((base) => `${base}/v1/wallets/${id}/wallet.brc39`)
  }
  const base = resolveHistoryBackupBaseUrl(prefs)
  return base ? [`${base}/v1/wallets/${id}/wallet.brc39`] : []
}

/** PUT/GET target for a wallet.brc39 blob. */
export function historyBackupObjectUrl(
  identityKey: string,
  prefs = getHistoryBackupPrefs(),
): string {
  const base = resolveHistoryBackupBaseUrl(prefs)
  if (!base) throw new Error('Set a backup URL first')
  const id = encodeURIComponent(identityKey.trim())
  return `${base}/v1/wallets/${id}/wallet.brc39`
}
