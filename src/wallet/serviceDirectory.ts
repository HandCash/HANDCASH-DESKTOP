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
import { PrivateKey, PublicKey, Signature, Utils } from '@bsv/sdk'
import { storageRegistry } from '../storage/registry'
import { durableGetItem, durableSetItem } from './durableStorage'
import { isNetworkDisabled } from './networkPrefs'
import { timeoutSignal } from './timing'
import {
  BOOTSTRAP_WALLET_STORAGE_ENDPOINTS_BY_IDENTITY,
  HANDCASH_BACKUP_SERVICE_ID,
  HANDCASH_BACKUP_SERVICE_IDENTITY_KEY,
  HANDCASH_PINNED_ROOT_KEYS,
  KNOWN_HANDCASH_BACKUP_ORIGINS,
  isCompressedSecp256k1Hex,
  knownWalletStorageIdentityKeyForUrl,
  normalizeHttpsServiceBaseUrl,
  verifyTrustRootOrCompactSignature,
  walletStorageServiceIdForChain,
} from './handcashTrustRoot'
import { PUBLIC_BRC_CLOUD_ORIGIN } from './walletConfig'

const STORAGE_KEY = storageRegistry.serviceDirectory.key
const REACHABILITY_STORAGE_KEY = storageRegistry.reachabilityManifests.key
const DIRECTORY_PATH = '/.well-known/handcash-service.json'
const REACHABILITY_DOMAIN = 'bsv-reachability-v1'
const REACHABILITY_READER_VERSION = 1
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
  reachabilityCache = undefined
  endpointProviders.length = 0
}

// ── BRC-211 Signed Reachability Manifests ────────────────────────────────────

export type ReachabilityEndpointKind = 'bsv' | 'onion' | 'https' | 'ip' | 'ipfs' | 'nostr' | (string & {})

export type ReachabilityEndpoint = {
  kind: ReachabilityEndpointKind
  url: string
  priority?: number
}

export type ReachabilityManifestPayload = {
  v: number
  service: string
  seq: number
  updated_at: number
  endpoints: ReachabilityEndpoint[]
  min_reader?: number
  [extra: string]: unknown
}

export type ReachabilityVerifyResult =
  | { ok: true; manifest: ReachabilityManifestPayload; reason: 'valid'; signer: string }
  | { ok: false; manifest?: ReachabilityManifestPayload; reason: string }

const REACHABILITY_KIND_RANK: Record<string, number> = {
  bsv: 0,
  onion: 1,
  https: 2,
  ip: 3,
  ipfs: 4,
  nostr: 5,
}

function toBase64UrlNoPad(bytes: number[]): string {
  return Utils.toBase64(bytes).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/g, '')
}

function fromBase64UrlNoPad(raw: string): number[] | null {
  if (!raw || !/^[A-Za-z0-9_-]+$/.test(raw)) return null
  const padded = raw.replace(/-/g, '+').replace(/_/g, '/') + '='.repeat((4 - (raw.length % 4)) % 4)
  try {
    return Utils.toArray(padded, 'base64')
  } catch {
    return null
  }
}

/**
 * BRC-211 §5 canonical JSON: recursively sorted object keys, no whitespace,
 * raw UTF-8 non-ASCII, and integer-only safe numbers.
 */
export function canonicalizeReachabilityJson(value: unknown): string {
  if (value === null) return 'null'
  if (typeof value === 'boolean') return value ? 'true' : 'false'
  if (typeof value === 'number') {
    if (!Number.isSafeInteger(value)) {
      throw new Error('BRC-211 payload numbers must be safe integers')
    }
    return String(value)
  }
  if (typeof value === 'string') return JSON.stringify(value)
  if (Array.isArray(value)) {
    return '[' + value.map((item) => canonicalizeReachabilityJson(item)).join(',') + ']'
  }
  if (typeof value === 'object') {
    const obj = value as Record<string, unknown>
    const keys = Object.keys(obj).filter((k) => obj[k] !== undefined).sort()
    return '{' + keys.map((k) => `${JSON.stringify(k)}:${canonicalizeReachabilityJson(obj[k])}`).join(',') + '}'
  }
  throw new Error('Unsupported value in BRC-211 payload')
}

/** BRC-211 §6 signed message bytes: `bsv-reachability-v1 || 0x00 || canonical(P)`. */
export function reachabilitySignedBytes(payload: ReachabilityManifestPayload): number[] {
  const domain = Utils.toArray(REACHABILITY_DOMAIN, 'utf8')
  const body = Utils.toArray(canonicalizeReachabilityJson(payload), 'utf8')
  return [...domain, 0x00, ...body]
}

/** Sign a BRC-211 reachability manifest payload into `BASE64URL_NOPAD(wire_json).DER_SIG_HEX`. */
export function signReachabilityManifest(
  issuerPrivateKeyHex: string,
  payload: ReachabilityManifestPayload,
): string {
  const priv = PrivateKey.fromHex(issuerPrivateKeyHex.trim())
  const signed = reachabilitySignedBytes(payload)
  const sig = priv.sign(signed)
  const derHex = Utils.toHex(sig.toDER() as number[])
  const wireBytes = Utils.toArray(JSON.stringify(payload), 'utf8')
  return `${toBase64UrlNoPad(wireBytes)}.${derHex}`
}

/**
 * BRC-211 §7 verification against one or more pinned issuer public keys
 * (e.g. the service's own identity key or active HandCash trust root keys).
 * Never throws.
 */
export function verifyReachabilityManifest(
  token: string,
  issuerKeyHex: string | readonly string[],
  expectedService?: string,
  minSeq?: number,
): ReachabilityVerifyResult {
  if (typeof token !== 'string') return { ok: false, reason: 'malformed manifest' }
  const dot = token.lastIndexOf('.')
  if (dot <= 0 || dot === token.length - 1) return { ok: false, reason: 'malformed manifest' }
  const payloadB64 = token.slice(0, dot)
  const sigHex = token.slice(dot + 1)
  if (!sigHex || sigHex.length % 2 !== 0 || !/^[0-9a-fA-F]+$/.test(sigHex)) {
    return { ok: false, reason: 'malformed manifest' }
  }
  const payloadBytes = fromBase64UrlNoPad(payloadB64)
  if (!payloadBytes || payloadBytes.length > MAX_DIRECTORY_BYTES) {
    return { ok: false, reason: 'malformed manifest' }
  }
  let parsed: unknown
  try {
    parsed = JSON.parse(Utils.toUTF8(payloadBytes))
  } catch {
    return { ok: false, reason: 'malformed manifest' }
  }
  if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
    return { ok: false, reason: 'malformed manifest' }
  }
  const manifest = parsed as ReachabilityManifestPayload
  let signed: number[]
  try {
    signed = reachabilitySignedBytes(manifest)
  } catch {
    return { ok: false, reason: 'malformed manifest' }
  }
  let derSig: Signature
  try {
    derSig = Signature.fromDER(Utils.toArray(sigHex, 'hex'))
  } catch {
    return { ok: false, reason: 'manifest signature does not verify' }
  }
  const candidates = (Array.isArray(issuerKeyHex) ? issuerKeyHex : [issuerKeyHex])
    .map((k) => k.trim().toLowerCase())
    .filter((k) => isCompressedSecp256k1Hex(k))
  let matchedSigner: string | null = null
  for (const keyHex of candidates) {
    try {
      if (PublicKey.fromString(keyHex).verify(signed, derSig)) {
        matchedSigner = keyHex
        break
      }
    } catch {
      // invalid curve point
    }
  }
  if (!matchedSigner) {
    return { ok: false, reason: 'manifest signature does not verify' }
  }
  if (typeof manifest.v !== 'number' || !Number.isInteger(manifest.v) || manifest.v < 1) {
    return { ok: false, reason: 'unsupported manifest version' }
  }
  if ('min_reader' in manifest && manifest.min_reader !== undefined) {
    if (typeof manifest.min_reader !== 'number' || !Number.isInteger(manifest.min_reader)) {
      return { ok: false, reason: 'newer reader required' }
    }
    if (manifest.min_reader > REACHABILITY_READER_VERSION) {
      return { ok: false, reason: 'newer reader required' }
    }
  }
  if (typeof manifest.service !== 'string' || !manifest.service.trim() || !Array.isArray(manifest.endpoints)) {
    return { ok: false, reason: 'malformed manifest' }
  }
  if (expectedService && manifest.service !== expectedService) {
    return { ok: false, manifest, reason: 'manifest is for a different service' }
  }
  if (typeof manifest.seq !== 'number' || !Number.isInteger(manifest.seq)) {
    return { ok: false, reason: 'malformed manifest' }
  }
  if (minSeq !== undefined) {
    if (typeof minSeq !== 'number' || !Number.isFinite(minSeq) || manifest.seq < minSeq) {
      return { ok: false, manifest, reason: 'manifest is older than the last-seen (rollback rejected)' }
    }
  }
  return { ok: true, manifest, reason: 'valid', signer: matchedSigner }
}

/** BRC-211 §8 highest-valid-seq selection across candidate tokens. */
export function selectCurrentReachabilityManifest(
  tokens: readonly string[],
  issuerKeyHex: string | readonly string[],
  expectedService: string,
  minSeq?: number,
): { manifest: ReachabilityManifestPayload; token: string; signer: string } | null {
  let best: { manifest: ReachabilityManifestPayload; token: string; signer: string } | null = null
  for (const token of tokens) {
    const res = verifyReachabilityManifest(token, issuerKeyHex, expectedService, minSeq)
    if (!res.ok) continue
    if (!best || res.manifest.seq > best.manifest.seq) {
      best = { manifest: res.manifest, token, signer: res.signer }
    }
  }
  return best
}

function normalizeReachabilityHttpsUrl(raw: string): string | null {
  const trimmed = raw.trim()
  if (!trimmed) return null
  // BRC-211 §3 locators may omit the scheme (`host[:port][/path]`) or include `https://`.
  const candidate = trimmed.includes('://') ? trimmed : `https://${trimmed}`
  return normalizeHttpsServiceBaseUrl(candidate)
}

/** BRC-211 §10 endpoint ordering: filter allowed kinds, sort by `(priority, kind rank, url)`. */
export function orderReachabilityEndpoints(
  manifest: Pick<ReachabilityManifestPayload, 'endpoints'>,
  allowedKinds: readonly string[] | null = ['https'],
): ReachabilityEndpoint[] {
  const allowed = allowedKinds ? new Set(allowedKinds) : null
  return manifest.endpoints
    .filter((ep) => ep && typeof ep.kind === 'string' && typeof ep.url === 'string' && ep.url.trim().length > 0)
    .filter((ep) => !allowed || allowed.has(ep.kind))
    .slice()
    .sort((a, b) => {
      const pa = typeof a.priority === 'number' && Number.isInteger(a.priority) ? a.priority : 100
      const pb = typeof b.priority === 'number' && Number.isInteger(b.priority) ? b.priority : 100
      if (pa !== pb) return pa - pb
      const ra = REACHABILITY_KIND_RANK[a.kind] ?? 99
      const rb = REACHABILITY_KIND_RANK[b.kind] ?? 99
      if (ra !== rb) return ra - rb
      return a.url < b.url ? -1 : a.url > b.url ? 1 : 0
    })
}

type StoredReachabilityEntry = {
  token: string
  service: string
  identityKey: string
  seq: number
  updatedAt: number
}

let reachabilityCache: Record<string, StoredReachabilityEntry> | null | undefined

function reachabilitySlot(identityKey: string, service: string): string {
  return `${identityKey.trim().toLowerCase()}:${service.trim()}`
}

function readReachabilityStore(): Record<string, StoredReachabilityEntry> {
  if (reachabilityCache !== undefined) return reachabilityCache ?? {}
  try {
    const raw = durableGetItem(REACHABILITY_STORAGE_KEY)
    if (!raw) {
      reachabilityCache = {}
      return reachabilityCache
    }
    const parsed = JSON.parse(raw) as Record<string, StoredReachabilityEntry>
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
      reachabilityCache = {}
      return reachabilityCache
    }
    reachabilityCache = parsed
    return reachabilityCache
  } catch {
    reachabilityCache = {}
    return reachabilityCache
  }
}

function writeReachabilityStore(store: Record<string, StoredReachabilityEntry>): void {
  reachabilityCache = store
  durableSetItem(REACHABILITY_STORAGE_KEY, JSON.stringify(store))
}

function trustedSignersForServiceIdentity(identityKey: string, now = Date.now()): string[] {
  const lower = identityKey.trim().toLowerCase()
  const keys = new Set<string>()
  if (isCompressedSecp256k1Hex(lower)) keys.add(lower)
  // First-party HandCash services may also be signed by the pinned HandCash trust root.
  const isKnownFirstParty =
    lower in BOOTSTRAP_WALLET_STORAGE_ENDPOINTS_BY_IDENTITY ||
    lower === HANDCASH_BACKUP_SERVICE_IDENTITY_KEY ||
    lower === activeHandCashBackupServiceIdentityKey()
  if (isKnownFirstParty) {
    for (const root of activeTrustedRootKeys(now)) keys.add(root)
  }
  return [...keys]
}

/**
 * Verify and persist a BRC-211 reachability manifest for `(identityKey, expectedService)`.
 * Enforces a monotonic `seq` floor per slot so older manifests cannot roll back endpoints.
 */
export function applyReachabilityManifest(
  token: string,
  opts: {
    identityKey: string
    expectedService: string
    trustedKeys?: readonly string[]
    now?: number
  },
): ReachabilityVerifyResult {
  const store = readReachabilityStore()
  const slot = reachabilitySlot(opts.identityKey, opts.expectedService)
  const existing = store[slot]
  const trusted = opts.trustedKeys?.length
    ? opts.trustedKeys
    : trustedSignersForServiceIdentity(opts.identityKey, opts.now)
  const res = verifyReachabilityManifest(token, trusted, opts.expectedService, existing?.seq)
  if (!res.ok) return res
  store[slot] = {
    token,
    service: opts.expectedService,
    identityKey: opts.identityKey.trim().toLowerCase(),
    seq: res.manifest.seq,
    updatedAt: opts.now ?? Date.now(),
  }
  writeReachabilityStore(store)
  emitDirectoryChange()
  return res
}

/** Return the verified cached BRC-211 manifest for `(identityKey, expectedService)`, re-verifying on load. */
export function getCachedReachabilityManifest(
  identityKey: string,
  expectedService: string,
  trustedKeys?: readonly string[],
): ReachabilityManifestPayload | null {
  const store = readReachabilityStore()
  const entry = store[reachabilitySlot(identityKey, expectedService)]
  if (!entry) return null
  const trusted = trustedKeys?.length
    ? trustedKeys
    : trustedSignersForServiceIdentity(identityKey)
  const res = verifyReachabilityManifest(entry.token, trusted, expectedService)
  return res.ok ? res.manifest : null
}

// ── Modular Identity → Endpoint Resolver ─────────────────────────────────────

export type ServiceEndpointQuery = {
  /** Compressed 33-byte secp256k1 identity public key of the target service. */
  identityKey: string
  /** BRC-211 / logical service id (e.g. `handcash-wallet-storage`, `handcash-brc39-backup`). */
  serviceType: string
  chain?: 'main' | 'test'
  /** Optional legacy/custom HTTPS fallback when no signed/overlay record exists. */
  fallbackUrl?: string | null
}

export type ServiceEndpointSource =
  | 'reachability-manifest'
  | 'service-directory'
  | 'provider'
  | 'bootstrap'
  | 'legacy-url'

export type ResolvedServiceEndpoint = {
  identityKey: string | null
  /** Highest-priority HTTPS base URL, or empty string if unresolved. */
  url: string
  /** Ordered, deduplicated candidate HTTPS base URLs to try. */
  candidates: string[]
  source: ServiceEndpointSource
}

/**
 * Pluggable resolver provider hook (e.g. future BRC-88/BRC-24 SLAP overlay or
 * BRC-180 `/manifest.json` lookup) registered without changing callers.
 */
export type ServiceEndpointProvider = {
  name: string
  resolve(query: ServiceEndpointQuery): string[] | null | undefined
}

const endpointProviders: ServiceEndpointProvider[] = []

export function registerServiceEndpointProvider(provider: ServiceEndpointProvider): () => void {
  endpointProviders.push(provider)
  return () => {
    const idx = endpointProviders.indexOf(provider)
    if (idx >= 0) endpointProviders.splice(idx, 1)
  }
}

function dedupeHttps(urls: Iterable<string | null | undefined>, allowBareLocator = false): string[] {
  const out: string[] = []
  for (const raw of urls) {
    if (!raw) continue
    const norm = allowBareLocator
      ? normalizeReachabilityHttpsUrl(raw)
      : normalizeHttpsServiceBaseUrl(raw)
    if (norm && !out.includes(norm)) out.push(norm)
  }
  return out
}

/**
 * Resolve HTTPS endpoint(s) for a service identity key through the modular chain:
 * 1. Verified BRC-211 reachability manifest (signed by service key or pinned trust root).
 * 2. Verified HandCash signed service directory (v1 `historyBackup` compatibility).
 * 3. Registered pluggable providers (e.g. future BRC-88/24 SLAP overlay).
 * 4. First-party bootstrap transport hint (still BRC-103/104 identity-pinned on connect).
 * 5. Caller-supplied fallbackUrl (legacy/custom URL).
 */
export function resolveServiceEndpoint(query: ServiceEndpointQuery): ResolvedServiceEndpoint {
  const identityKey = query.identityKey.trim().toLowerCase()
  if (!isCompressedSecp256k1Hex(identityKey)) {
    const legacy = dedupeHttps([query.fallbackUrl])
    return { identityKey: null, url: legacy[0] ?? '', candidates: legacy, source: 'legacy-url' }
  }

  const manifest = getCachedReachabilityManifest(identityKey, query.serviceType)
  if (manifest) {
    const ordered = orderReachabilityEndpoints(manifest, ['https']).map((e) => e.url)
    const candidates = dedupeHttps(ordered, true)
    if (candidates.length > 0) {
      return { identityKey, url: candidates[0]!, candidates, source: 'reachability-manifest' }
    }
  }

  const dir = getCachedServiceDirectory()
  if (
    dir &&
    dir.services.historyBackup.identityKey.toLowerCase() === identityKey &&
    query.serviceType === HANDCASH_BACKUP_SERVICE_ID
  ) {
    const candidates = dedupeHttps([
      dir.services.historyBackup.baseUrl,
      ...(dir.services.historyBackup.fallbackUrls ?? []),
    ])
    if (candidates.length > 0) {
      return { identityKey, url: candidates[0]!, candidates, source: 'service-directory' }
    }
  }

  for (const provider of endpointProviders) {
    try {
      const found = provider.resolve({ ...query, identityKey })
      const candidates = dedupeHttps(found ?? [])
      if (candidates.length > 0) {
        return { identityKey, url: candidates[0]!, candidates, source: 'provider' }
      }
    } catch {
      // A failing provider never blocks later resolvers.
    }
  }

  const bootstrap = dedupeHttps(BOOTSTRAP_WALLET_STORAGE_ENDPOINTS_BY_IDENTITY[identityKey] ?? [])
  if (bootstrap.length > 0) {
    return { identityKey, url: bootstrap[0]!, candidates: bootstrap, source: 'bootstrap' }
  }

  const fallback = dedupeHttps([query.fallbackUrl])
  return {
    identityKey,
    url: fallback[0] ?? '',
    candidates: fallback,
    source: 'legacy-url',
  }
}

/**
 * Resolve a developer-key wallet storage target from its persisted identity key
 * (or heal a previously saved HandCash storage URL to its identity key).
 */
export function resolveWalletStorageEndpoint(
  wallet: { storageIdentityKey?: string | null; storageUrl?: string | null },
  chain: 'main' | 'test',
): ResolvedServiceEndpoint {
  const explicitKey =
    typeof wallet.storageIdentityKey === 'string' && isCompressedSecp256k1Hex(wallet.storageIdentityKey)
      ? wallet.storageIdentityKey.trim().toLowerCase()
      : null
  const healedKey = explicitKey ?? knownWalletStorageIdentityKeyForUrl(wallet.storageUrl)
  if (healedKey) {
    const isKnownLegacyUrl = knownWalletStorageIdentityKeyForUrl(wallet.storageUrl) !== null
    return resolveServiceEndpoint({
      identityKey: healedKey,
      serviceType: walletStorageServiceIdForChain(chain),
      chain,
      fallbackUrl: isKnownLegacyUrl ? null : wallet.storageUrl,
    })
  }
  const legacy = dedupeHttps([wallet.storageUrl])
  return {
    identityKey: null,
    url: legacy[0] ?? '',
    candidates: legacy,
    source: 'legacy-url',
  }
}
