import { durableGetItem, durableRemoveItem, durableSetItem } from './durableStorage'
import { DEFAULT_BRC_CLOUD_BASE_URL } from './walletConfig'

/** Cleared on wallet wipe and rotated per default upload to avoid cross-session linkage. */
const KEY = 'handcash.logs.uploadUrl'
const DEFAULT_BUCKET_PATH_RE = new RegExp('^/v1/logs/hc-[0-9a-f]{20}$', 'i')

function randomHex(bytes: number): string {
  const a = new Uint8Array(bytes)
  crypto.getRandomValues(a)
  return [...a].map((b) => b.toString(16).padStart(2, '0')).join('')
}

const LOG_UPLOAD_CLOUD_FALLBACK = 'https://brc-cloud.bcryderman.workers.dev'

/** BRC-CLOUD log sink base — agents fetch `/latest` on this host. */
export function defaultLogUploadBaseUrl(): string {
  const base =
    DEFAULT_BRC_CLOUD_BASE_URL.trim() || LOG_UPLOAD_CLOUD_FALLBACK
  return `${base.replace(/\/+$/, '')}/v1/logs`
}

/**
 * POST target is `/v1/logs/<bucket>` only — trailing `/latest`, `/all`, or a
 * specific upload id returns 405 from BRC-CLOUD.
 */
export function normalizeLogUploadUrl(raw: string): string {
  const trimmed = raw.trim()
  if (!trimmed) return ''
  try {
    const u = new URL(trimmed)
    const bucketPath = u.pathname.match(/^(\/v1\/logs\/[^/]+)/)
    if (bucketPath) {
      u.pathname = bucketPath[1]!
      u.search = ''
      u.hash = ''
    }
    return u.toString().replace(/\/+$/, '')
  } catch {
    return trimmed.replace(/\/+(latest|all)(?:\/.*)?$/i, '').replace(/\/+$/, '')
  }
}

/**
 * Per-device upload URL. Empty durable prefs get a one-time `hc-<hex>` bucket so
 * a user-requested Settings upload has a sink without manual setup.
 * Provisioning a URL does not send logs; bucket names are not authorization.
 */
export function getLogUploadUrl(): string {
  const stored = durableGetItem(KEY)?.trim()
  if (stored) {
    const normalized = normalizeLogUploadUrl(stored)
    if (normalized !== stored) durableSetItem(KEY, normalized)
    return rewriteLogUploadUrlForDev(normalized)
  }
  const url = `${defaultLogUploadBaseUrl()}/hc-${randomHex(10)}`
  durableSetItem(KEY, url)
  return rewriteLogUploadUrlForDev(url)
}

/** Route log POST through the Vite dev proxy (same origin) so uploads work on localhost. */
function rewriteLogUploadUrlForDev(url: string): string {
  if (!import.meta.env.DEV) return url
  const origin =
    typeof window !== 'undefined' && window.location?.origin
      ? window.location.origin
      : ''
  if (!origin) return url
  const bucket = url.match(/\/v1\/logs\/([a-z0-9-]+)/i)?.[1]
  if (!bucket) return url
  return `${origin}/v1/logs/${bucket}`
}

/** True when `url` is an auto-provisioned `hc-<hex>` bucket on the default log host (or dev proxy). */
export function isDefaultLogBucketUrl(url: string): boolean {
  const normalized = normalizeLogUploadUrl(url)
  if (!normalized) return false
  try {
    const target = new URL(normalized)
    if (!DEFAULT_BUCKET_PATH_RE.test(target.pathname)) return false
    const defaultOrigin = new URL(defaultLogUploadBaseUrl()).origin
    if (target.origin === defaultOrigin) return true
    const devOrigin =
      import.meta.env.DEV && typeof window !== 'undefined' ? window.location?.origin : ''
    return Boolean(devOrigin && target.origin === devOrigin)
  } catch {
    return false
  }
}

/**
 * Rotate an auto-provisioned `hc-<hex>` support bucket to a fresh random bucket.
 * User-configured custom endpoints are left untouched (returns null).
 */
export function rotateLogUploadBucket(): string | null {
  const stored = durableGetItem(KEY)?.trim()
  if (stored && !isDefaultLogBucketUrl(stored)) return null
  const next = `${defaultLogUploadBaseUrl()}/hc-${randomHex(10)}`
  durableSetItem(KEY, next)
  return rewriteLogUploadUrlForDev(next)
}

export function setLogUploadUrl(url: string): string {
  const next = normalizeLogUploadUrl(url)
  if (next) durableSetItem(KEY, next)
  else durableRemoveItem(KEY)
  return next
}
