/**
 * Signed HandCash service directory (domain-agnostic endpoint discovery).
 *
 * Anchors trust in the pinned HandCash service root key (`HANDCASH_SERVICE_ROOT_KEY`)
 * so BRC-39 wallet backup and other HandCash services can move domains via signed
 * endpoint records (`/.well-known/handcash-service.json` or response header
 * `X-HandCash-Service-Directory`) without breaking existing installs or requiring
 * manual URL migration.
 *
 * Security properties:
 * - Verified against pinned root key (or an accepted root-signed `keyRotation`).
 * - Monotonic `seq` ratchet refuses rollback to older endpoints.
 * - Strict `https://` validation for all discovered endpoints.
 * - Never overrides a user's explicit custom (non-HandCash) backup host.
 */
import { PrivateKey, Signature, Utils } from '@bsv/sdk'
import { storageRegistry } from '../storage/registry'
import { durableGetItem, durableSetItem } from './durableStorage'
import { isNetworkDisabled } from './networkPrefs'
import { timeoutSignal } from './timing'
import {
  HANDCASH_BACKUP_SERVICE_ID,
  HANDCASH_BACKUP_SERVICE_IDENTITY_KEY,
  HANDCASH_PINNED_ROOT_KEYS,
  KNOWN_HANDCASH_BACKUP_ORIGINS,
  isCompressedSecp256k1Hex,
  normalizeHttpsServiceBaseUrl,
  verifyTrustRootOrCompactSignature,
} from './handcashTrustRoot'
import { PUBLIC_BRC_CLOUD_ORIGIN } from './walletConfig'

const STORAGE_KEY = storageRegistry.serviceDirectory.key
const DIRECTORY_PATH = '/.well-known/handcash-service.json'
const MAX_DIRECTORY_BYTES = 32 * 1024
const REFRESH_INTERVAL_MS = 6 * 60 * 60 * 1000
const FETCH_TIMEOUT_MS = 6_000

export type HistoryBackupServiceRecord = {
  serviceId: string
  identityKey: string
  baseUrl: string
  fallbackUrls?: string[]
}

export type RootKeyRotation = {
  nextRootKey: string
  effectiveAt: string
}

export type SignedServiceDirectoryPayload = {
  v: 1
  seq: number
  updatedAt: string
  expiresAt?: string
  services: {
    historyBackup: HistoryBackupServiceRecord
  }
  appCertifiers?: string[]
  revokedAppCertSerials?: string[]
  keyRotation?: RootKeyRotation | null
  signer: string
}

export type SignedServiceDirectory = SignedServiceDirectoryPayload & {
  signature: string
}

export type ServiceDirectoryVerifyError =
  | 'malformed'
  | 'invalid-url'
  | 'expired'
  | 'untrusted-signer'
  | 'bad-signature'
  | 'rollback'

export type ServiceDirectoryVerdict =
  | { kind: 'verified'; directory: SignedServiceDirectory }
  | { kind: 'refused'; reason: ServiceDirectoryVerifyError }

type StoredDirectory = {
  directory: SignedServiceDirectory
  fetchedAt: number
}

let cached: StoredDirectory | null | undefined
let inFlightRefresh: Promise<SignedServiceDirectory | null> | null = null
const listeners = new Set<() => void>()

function compactHexFromSig(sig: Signature): string {
  const r = sig.r.toArray('be', 32)
  const s = sig.s.toArray('be', 32)
  return Utils.toHex([...r, ...s])
}

/** Canonical UTF-8 preimage signed by the HandCash root identity key. */
export function serviceDirectoryPreimage(doc: SignedServiceDirectoryPayload): string {
  return JSON.stringify([
    'HandCash-service-directory-v1',
    doc.v,
    doc.seq,
    doc.updatedAt,
    doc.expiresAt ?? '',
    {
      historyBackup: {
        serviceId: doc.services.historyBackup.serviceId,
        identityKey: doc.services.historyBackup.identityKey.toLowerCase(),
        baseUrl: doc.services.historyBackup.baseUrl,
        fallbackUrls: doc.services.historyBackup.fallbackUrls ?? [],
      },
    },
    (doc.appCertifiers ?? []).map((k) => k.toLowerCase()),
    doc.revokedAppCertSerials ?? [],
    doc.keyRotation
      ? {
          nextRootKey: doc.keyRotation.nextRootKey.toLowerCase(),
          effectiveAt: doc.keyRotation.effectiveAt,
        }
      : null,
    doc.signer.toLowerCase(),
  ])
}

/** Sign a service directory document with a secp256k1 root private key. */
export function signServiceDirectory(
  rootPrivateKeyHex: string,
  payload: Omit<SignedServiceDirectoryPayload, 'signer'>,
): SignedServiceDirectory {
  const priv = PrivateKey.fromHex(rootPrivateKeyHex.trim())
  const signer = priv.toPublicKey().toString().toLowerCase()
  const full: SignedServiceDirectoryPayload = {
    ...payload,
    signer,
    services: {
      historyBackup: {
        serviceId: payload.services.historyBackup.serviceId,
        identityKey: payload.services.historyBackup.identityKey.toLowerCase(),
        baseUrl: payload.services.historyBackup.baseUrl.trim().replace(/\/+$/, ''),
        ...(payload.services.historyBackup.fallbackUrls?.length
          ? {
              fallbackUrls: payload.services.historyBackup.fallbackUrls.map((u) =>
                u.trim().replace(/\/+$/, ''),
              ),
            }
          : {}),
      },
    },
    ...(payload.appCertifiers?.length
      ? { appCertifiers: payload.appCertifiers.map((k) => k.toLowerCase()) }
      : {}),
    ...(payload.revokedAppCertSerials?.length
      ? { revokedAppCertSerials: [...payload.revokedAppCertSerials] }
      : {}),
    ...(payload.keyRotation
      ? {
          keyRotation: {
            nextRootKey: payload.keyRotation.nextRootKey.toLowerCase(),
            effectiveAt: payload.keyRotation.effectiveAt,
          },
        }
      : {}),
  }
  const preimage = serviceDirectoryPreimage(full)
  const signature = compactHexFromSig(priv.sign(Utils.toArray(preimage, 'utf8')))
  return { ...full, signature }
}

function parseServiceDirectory(raw: unknown): { doc: SignedServiceDirectory } | { error: ServiceDirectoryVerifyError } {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return { error: 'malformed' }
  const row = raw as Record<string, unknown>
  if (row.v !== 1) return { error: 'malformed' }
  if (typeof row.seq !== 'number' || !Number.isSafeInteger(row.seq) || row.seq < 1) {
    return { error: 'malformed' }
  }
  if (typeof row.updatedAt !== 'string' || !Number.isFinite(Date.parse(row.updatedAt))) {
    return { error: 'malformed' }
  }
  let expiresAt: string | undefined
  if (row.expiresAt !== undefined && row.expiresAt !== null && row.expiresAt !== '') {
    if (typeof row.expiresAt !== 'string' || !Number.isFinite(Date.parse(row.expiresAt))) {
      return { error: 'malformed' }
    }
    expiresAt = row.expiresAt
  }
  if (!isCompressedSecp256k1Hex(row.signer) || typeof row.signature !== 'string') {
    return { error: 'malformed' }
  }
  const services = row.services
  if (!services || typeof services !== 'object' || Array.isArray(services)) {
    return { error: 'malformed' }
  }
  const hb = (services as Record<string, unknown>).historyBackup
  if (!hb || typeof hb !== 'object' || Array.isArray(hb)) return { error: 'malformed' }
  const hbObj = hb as Record<string, unknown>
  if (typeof hbObj.serviceId !== 'string' || hbObj.serviceId.trim() !== HANDCASH_BACKUP_SERVICE_ID) {
    return { error: 'malformed' }
  }
  if (!isCompressedSecp256k1Hex(hbObj.identityKey)) return { error: 'malformed' }
  const baseUrl = normalizeHttpsServiceBaseUrl(hbObj.baseUrl)
  if (!baseUrl) return { error: 'invalid-url' }

  const fallbackUrls: string[] = []
  if (hbObj.fallbackUrls !== undefined) {
    if (!Array.isArray(hbObj.fallbackUrls) || hbObj.fallbackUrls.length > 8) {
      return { error: 'malformed' }
    }
    for (const u of hbObj.fallbackUrls) {
      const norm = normalizeHttpsServiceBaseUrl(u)
      if (!norm) return { error: 'invalid-url' }
      if (norm !== baseUrl && !fallbackUrls.includes(norm)) fallbackUrls.push(norm)
    }
  }

  const appCertifiers: string[] = []
  if (row.appCertifiers !== undefined) {
    if (!Array.isArray(row.appCertifiers) || row.appCertifiers.length > 16) {
      return { error: 'malformed' }
    }
    for (const k of row.appCertifiers) {
      if (!isCompressedSecp256k1Hex(k)) return { error: 'malformed' }
      const lower = k.trim().toLowerCase()
      if (!appCertifiers.includes(lower)) appCertifiers.push(lower)
    }
  }

  const revokedAppCertSerials: string[] = []
  if (row.revokedAppCertSerials !== undefined) {
    if (!Array.isArray(row.revokedAppCertSerials) || row.revokedAppCertSerials.length > 256) {
      return { error: 'malformed' }
    }
    for (const s of row.revokedAppCertSerials) {
      if (typeof s !== 'string' || !s.trim() || s.length > 128) return { error: 'malformed' }
      revokedAppCertSerials.push(s.trim())
    }
  }

  let keyRotation: RootKeyRotation | null = null
  if (row.keyRotation !== undefined && row.keyRotation !== null) {
    if (typeof row.keyRotation !== 'object' || Array.isArray(row.keyRotation)) {
      return { error: 'malformed' }
    }
    const kr = row.keyRotation as Record<string, unknown>
    if (
      !isCompressedSecp256k1Hex(kr.nextRootKey) ||
      typeof kr.effectiveAt !== 'string' ||
      !Number.isFinite(Date.parse(kr.effectiveAt))
    ) {
      return { error: 'malformed' }
    }
    keyRotation = {
      nextRootKey: kr.nextRootKey.trim().toLowerCase(),
      effectiveAt: kr.effectiveAt,
    }
  }

  return {
    doc: {
      v: 1,
      seq: row.seq,
      updatedAt: row.updatedAt,
      ...(expiresAt ? { expiresAt } : {}),
      services: {
        historyBackup: {
          serviceId: HANDCASH_BACKUP_SERVICE_ID,
          identityKey: hbObj.identityKey.trim().toLowerCase(),
          baseUrl,
          ...(fallbackUrls.length ? { fallbackUrls } : {}),
        },
      },
      ...(appCertifiers.length ? { appCertifiers } : {}),
      ...(revokedAppCertSerials.length ? { revokedAppCertSerials } : {}),
      ...(keyRotation ? { keyRotation } : {}),
      signer: row.signer.trim().toLowerCase(),
      signature: row.signature.trim().toLowerCase(),
    },
  }
}

function activeTrustedRootKeys(now: number, explicitRoots?: readonly string[]): string[] {
  const keys = new Set<string>((
    explicitRoots && explicitRoots.length > 0 ? explicitRoots : HANDCASH_PINNED_ROOT_KEYS
  ).map((k) => k.trim().toLowerCase()))
  const stored = readCachedStored()
  const rot = stored?.directory.keyRotation
  if (rot && Date.parse(rot.effectiveAt) <= now) {
    keys.add(rot.nextRootKey.toLowerCase())
  }
  return [...keys]
}

export function verifyServiceDirectory(
  raw: unknown,
  opts: {
    now?: number
    trustedRootKeys?: readonly string[]
    minSeq?: number
  } = {},
): ServiceDirectoryVerdict {
  const now = opts.now ?? Date.now()
  const parsed = parseServiceDirectory(raw)
  if ('error' in parsed) return { kind: 'refused', reason: parsed.error }
  const { doc } = parsed

  if (doc.expiresAt && Date.parse(doc.expiresAt) <= now) {
    return { kind: 'refused', reason: 'expired' }
  }
  if (opts.minSeq != null && doc.seq < opts.minSeq) {
    return { kind: 'refused', reason: 'rollback' }
  }
  const trustedRoots = activeTrustedRootKeys(now, opts.trustedRootKeys)
  if (!trustedRoots.includes(doc.signer)) {
    return { kind: 'refused', reason: 'untrusted-signer' }
  }
  const preimage = serviceDirectoryPreimage(doc)
  if (!verifyTrustRootOrCompactSignature(doc.signer, preimage, doc.signature)) {
    return { kind: 'refused', reason: 'bad-signature' }
  }
  return { kind: 'verified', directory: doc }
}

function readCachedStored(): StoredDirectory | null {
  if (cached !== undefined) return cached
  try {
    const raw = durableGetItem(STORAGE_KEY)
    if (!raw) {
      cached = null
      return null
    }
    const parsed = JSON.parse(raw) as StoredDirectory
    if (!parsed || typeof parsed !== 'object' || !parsed.directory) {
      cached = null
      return null
    }
    // Re-verify persisted directory against pinned root keys (fail closed on tampering).
    const verdict = verifyServiceDirectory(parsed.directory, {
      now: 0, // Allow cached directory to remain usable while offline even past expiresAt; fresh updates enforce now.
      trustedRootKeys: HANDCASH_PINNED_ROOT_KEYS,
    })
    if (verdict.kind !== 'verified') {
      cached = null
      return null
    }
    cached = {
      directory: verdict.directory,
      fetchedAt: typeof parsed.fetchedAt === 'number' ? parsed.fetchedAt : 0,
    }
    return cached
  } catch {
    cached = null
    return null
  }
}

export function getCachedServiceDirectory(): SignedServiceDirectory | null {
  return readCachedStored()?.directory ?? null
}

export function subscribeServiceDirectory(listener: () => void): () => void {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

function emitDirectoryChange(): void {
  for (const cb of listeners) cb()
}

/**
 * Verify and persist a signed service directory update.
 * Refuses rollbacks (`seq < cached.seq`), untrusted signers, bad signatures, and non-HTTPS URLs.
 */
export function applySignedServiceDirectory(
  raw: unknown,
  opts: { now?: number; trustedRootKeys?: readonly string[] } = {},
): ServiceDirectoryVerdict {
  const existing = readCachedStored()?.directory
  const verdict = verifyServiceDirectory(raw, {
    now: opts.now,
    trustedRootKeys: opts.trustedRootKeys,
    minSeq: existing?.seq,
  })
  if (verdict.kind !== 'verified') return verdict
  const stored: StoredDirectory = {
    directory: verdict.directory,
    fetchedAt: opts.now ?? Date.now(),
  }
  cached = stored
  durableSetItem(STORAGE_KEY, JSON.stringify(stored))
  emitDirectoryChange()
  return verdict
}

/**
 * Parse and apply an inline `X-HandCash-Service-Directory` response header
 * (base64url-encoded JSON or raw JSON). Silently ignores malformed/untrusted headers
 * so an untrusted proxy can never disrupt backup operations.
 */
export function tryIngestServiceDirectoryHeader(
  headerValue: string | null | undefined,
  opts: { now?: number; trustedRootKeys?: readonly string[] } = {},
): SignedServiceDirectory | null {
  const raw = headerValue?.trim()
  if (!raw || raw.length > MAX_DIRECTORY_BYTES * 2) return null
  try {
    const text = raw.startsWith('{')
      ? raw
      : Utils.toUTF8(Utils.toArray(raw.replace(/-/g, '+').replace(/_/g, '/'), 'base64'))
    if (text.length > MAX_DIRECTORY_BYTES) return null
    const parsed = JSON.parse(text) as unknown
    const verdict = applySignedServiceDirectory(parsed, opts)
    return verdict.kind === 'verified' ? verdict.directory : null
  } catch {
    return null
  }
}

/**
 * Active verified HandCash BRC-39 history backup endpoint.
 * Uses the latest root-signed directory if available; otherwise falls back to
 * the current default (`PUBLIC_BRC_CLOUD_ORIGIN`, i.e. workers.dev today).
 */
export function resolveHandCashHistoryBackupUrl(
  fallbackUrl: string = PUBLIC_BRC_CLOUD_ORIGIN,
): string {
  const dir = getCachedServiceDirectory()
  if (dir?.services.historyBackup.baseUrl) {
    return dir.services.historyBackup.baseUrl
  }
  return fallbackUrl.trim().replace(/\/+$/, '')
}

/**
 * Ordered, deduplicated HTTPS endpoints for the HandCash BRC-39 backup service
 * (active signed endpoint first, then signed fallbacks, then bootstrap defaults).
 */
export function resolveHandCashHistoryBackupCandidates(
  fallbackUrl: string = PUBLIC_BRC_CLOUD_ORIGIN,
): string[] {
  const out: string[] = []
  const add = (candidate: string | undefined | null) => {
    const norm = normalizeHttpsServiceBaseUrl(candidate)
    if (norm && !out.includes(norm)) out.push(norm)
  }
  const dir = getCachedServiceDirectory()
  if (dir) {
    add(dir.services.historyBackup.baseUrl)
    for (const fb of dir.services.historyBackup.fallbackUrls ?? []) add(fb)
  }
  add(fallbackUrl)
  for (const known of KNOWN_HANDCASH_BACKUP_ORIGINS) add(known)
  return out
}

/**
 * Active backup service identity key (from signed directory or pinned default).
 */
export function activeHandCashBackupServiceIdentityKey(): string {
  return (
    getCachedServiceDirectory()?.services.historyBackup.identityKey ??
    HANDCASH_BACKUP_SERVICE_IDENTITY_KEY
  )
}

/**
 * True when `url` belongs to the HandCash-managed BRC-39 backup service
 * (either a known legacy/canonical origin or an endpoint published by a verified
 * signed service directory).
 */
export function isHandCashBackupServiceUrl(url: string | null | undefined): boolean {
  const norm = normalizeHttpsServiceBaseUrl(url)
  if (!norm) return false
  if (KNOWN_HANDCASH_BACKUP_ORIGINS.includes(norm)) return true
  const dir = getCachedServiceDirectory()
  if (!dir) return false
  if (dir.services.historyBackup.baseUrl === norm) return true
  return (dir.services.historyBackup.fallbackUrls ?? []).includes(norm)
}

/**
 * Trusted HandCash app-certificate signing keys: pinned root key, any active
 * rotated root key, and any delegated `appCertifiers` in the signed directory.
 */
export function getTrustedHandCashAppCertifiers(now = Date.now()): string[] {
  const keys = new Set<string>(activeTrustedRootKeys(now))
  const dir = getCachedServiceDirectory()
  for (const k of dir?.appCertifiers ?? []) keys.add(k.toLowerCase())
  return [...keys]
}

export function isRevokedAppCertSerial(serialNumber: string): boolean {
  const dir = getCachedServiceDirectory()
  if (!dir?.revokedAppCertSerials?.length) return false
  return dir.revokedAppCertSerials.includes(serialNumber.trim())
}

/**
 * Fetch and verify `/.well-known/handcash-service.json` across bootstrap
 * endpoints. Never throws; returns the verified directory if updated or cached.
 */
export async function refreshHandCashServiceDirectory(
  opts: {
    force?: boolean
    fetchImpl?: typeof fetch
    trustedRootKeys?: readonly string[]
    origins?: readonly string[]
  } = {},
): Promise<SignedServiceDirectory | null> {
  if (isNetworkDisabled()) return getCachedServiceDirectory()
  const stored = readCachedStored()
  if (!opts.force && stored && Date.now() - stored.fetchedAt < REFRESH_INTERVAL_MS) {
    return stored.directory
  }
  if (inFlightRefresh && !opts.force) return inFlightRefresh

  const run = async (): Promise<SignedServiceDirectory | null> => {
    const doFetch = opts.fetchImpl ?? fetch
    const origins =
      opts.origins && opts.origins.length > 0
        ? [...opts.origins]
        : resolveHandCashHistoryBackupCandidates()
    for (const origin of origins) {
      const base = normalizeHttpsServiceBaseUrl(origin)
      if (!base) continue
      try {
        const res = await doFetch(`${base}${DIRECTORY_PATH}`, {
          method: 'GET',
          headers: { Accept: 'application/json' },
          signal: timeoutSignal(FETCH_TIMEOUT_MS),
        })
        if (!res.ok) continue
        const text = await res.text()
        if (!text || text.length > MAX_DIRECTORY_BYTES) continue
        const parsed = JSON.parse(text) as unknown
        const verdict = applySignedServiceDirectory(parsed, {
          trustedRootKeys: opts.trustedRootKeys,
        })
        if (verdict.kind === 'verified') return verdict.directory
      } catch {
        // Try next bootstrap origin.
      }
    }
    return getCachedServiceDirectory()
  }

  inFlightRefresh = run().finally(() => {
    inFlightRefresh = null
  })
  return inFlightRefresh
}

export function resetServiceDirectoryCacheForTests(): void {
  cached = undefined
  inFlightRefresh = null
}
