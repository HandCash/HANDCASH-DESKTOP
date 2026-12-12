/**
 * BRC-26 (Universal Hash Resolution Protocol / UHRP) client resolution and
 * byte-for-byte SHA-256 verification via BRC-24 `ls_uhrp` lookup services.
 *
 * Purpose-driven for HandCash Desktop's two real content-addressed flows:
 * 1. BRC-248 identity profile photos (`identityProfile.ts`)
 * 2. Marketplace BRC-150 provenance proofs and listing media (`marketUhrp.ts`)
 *
 * Security boundaries:
 * - Every resolved UHRP advertisement in an `output-list` is decoded and
 *   cryptographically verified via SDK `decodeAndVerifyUHRPAdvertisement`,
 *   checking hash equality, expiry, file size cap, and credential-free HTTPS.
 * - Every downloaded payload is strictly bounded in bytes (Content-Length
 *   pre-check + streaming cap) and time (per-host + total wall-clock budget),
 *   with `redirect: 'error'` and non-public IP literal blocking.
 * - Every UHRP download (and any hash-committed direct fallback) is verified
 *   byte-for-byte against its expected SHA-256 digest; corrupted bytes are
 *   rejected and multi-host fallback continues to the next candidate.
 */
import {
  DEFAULT_SLAP_TRACKERS,
  Hash,
  StorageUtils,
  Transaction,
  decodeAndVerifyUHRPAdvertisement,
} from '@bsv/sdk'
import { errorText } from './errorText'
import { bytesToHex, hexToBytes } from './hexBinary'
import { isNetworkDisabled } from './networkPrefs'
import { timeoutSignal, withTimeout } from './timing'
import {
  DEFAULT_BRC_CLOUD_BASE_URL,
  PUBLIC_BRC_CLOUD_ORIGIN,
} from './walletConfig'

export const UHRP_LOOKUP_SERVICE = 'ls_uhrp' as const
export const MAX_UHRP_LOOKUP_RESULTS = 100
export const MAX_UHRP_LOOKUP_RESPONSE_BYTES = 2 * 1024 * 1024
export const MAX_UHRP_LOOKUP_BEEF_BYTES = 16 * 1024 * 1024
export const DEFAULT_UHRP_LOOKUP_TIMEOUT_MS = 4_000
export const DEFAULT_UHRP_HOST_TIMEOUT_MS = 8_000
export const DEFAULT_UHRP_TOTAL_TIMEOUT_MS = 15_000
export const DEFAULT_UHRP_MAX_HOSTS = 8

const SHA256_HEX_RE = /^[0-9a-f]{64}$/i
const CONTROL_CHARS_RE = /[\u0000-\u001f\u007f]/

export type UhrpAttemptFailureReason =
  | 'invalid-url'
  | 'network-disabled'
  | 'http'
  | 'network'
  | 'timeout'
  | 'size'
  | 'empty'
  | 'content-type'
  | 'integrity'

export type UhrpCandidateSource =
  | 'uhrp-output-list'
  | 'uhrp-freeform'
  | 'direct-fallback'

export type UhrpDownloadAttempt = {
  url: string
  source: UhrpCandidateSource
  reason: UhrpAttemptFailureReason
  status?: number
  detail?: string
}

export type UhrpResolvedHost = {
  url: string
  source: 'uhrp-output-list' | 'uhrp-freeform'
  lookupHost: string
  hostIdentityKey?: string
  expiryTime?: number
  fileSize?: number
}

export type UhrpResolveOptions = {
  /** Optional maximum acceptable file size in bytes (filters advertised `fileSize`). */
  maxBytes?: number
  /** Per-lookup-host timeout in ms (default 4_000). */
  lookupTimeoutMs?: number
  /** Overall wall-clock deadline in ms (default 15_000). */
  totalTimeoutMs?: number
  /** Maximum candidate download hosts returned (default 8). */
  maxHosts?: number
  /** Override `ls_uhrp` lookup service origins (defaults to BRC-CLOUD + SLAP overlay hosts). */
  lookupHosts?: readonly string[]
  /** Custom fetch implementation (testing or scoped transport). */
  fetchImpl?: typeof fetch
  /** Override current timestamp in ms for deterministic expiry checks. */
  nowMs?: number
  /** Optional external abort signal. */
  signal?: AbortSignal
}

export type UhrpResolveResult = {
  ok: boolean
  uhrpUrl: string
  sha256Hex: string | null
  hosts: UhrpResolvedHost[]
  reason?: 'invalid-url' | 'network-disabled' | 'timeout' | 'no-hosts'
}

export type UhrpDownloadOptions = UhrpResolveOptions & {
  /** Strict maximum response body size in bytes (required). */
  maxBytes: number
  /** Per-host download timeout in ms (default 8_000). */
  hostTimeoutMs?: number
  /** Optional allowed MIME base types (case-insensitive, parameters stripped). */
  allowedContentTypes?: readonly string[]
  /**
   * When true, `application/octet-stream` or missing Content-Type is accepted
   * even when `allowedContentTypes` is set, leaving content sniffing to caller.
   */
  allowGenericOctetStream?: boolean
}

export type UhrpDownloadResult =
  | {
      ok: true
      uhrpUrl: string
      sha256Hex: string
      bytes: Uint8Array
      contentType: string | null
      sourceUrl: string
      source: UhrpCandidateSource
      attempts: UhrpDownloadAttempt[]
    }
  | {
      ok: false
      uhrpUrl: string
      sha256Hex: string | null
      reason: UhrpAttemptFailureReason | 'no-hosts'
      attempts: UhrpDownloadAttempt[]
    }

export type DirectUrlDownloadOptions = {
  maxBytes: number
  /** Expected 64-char hex SHA-256; when set, mismatched bytes are rejected as `integrity`. */
  expectedSha256Hex?: string | null
  hostTimeoutMs?: number
  totalTimeoutMs?: number
  allowedContentTypes?: readonly string[]
  allowGenericOctetStream?: boolean
  fetchImpl?: typeof fetch
  signal?: AbortSignal
}

export type DirectUrlDownloadResult =
  | {
      ok: true
      bytes: Uint8Array
      sha256Hex: string
      verifiedHash: boolean
      contentType: string | null
      sourceUrl: string
      source: 'direct-fallback'
      attempts: UhrpDownloadAttempt[]
    }
  | {
      ok: false
      reason: UhrpAttemptFailureReason | 'no-hosts'
      attempts: UhrpDownloadAttempt[]
    }

/** True when `value` is a syntactically valid BRC-26 UHRP URL (`ce00` Base58Check). */
export function isUhrpUrl(value: unknown): value is string {
  if (typeof value !== 'string') return false
  const trimmed = value.trim()
  if (!trimmed || trimmed.length > 256) return false
  return StorageUtils.isValidURL(trimmed)
}

/** Strip optional `uhrp:` / `uhrp://` scheme prefix and trim whitespace. */
export function normalizeUhrpUrl(url: string): string {
  return StorageUtils.normalizeURL(url.trim())
}

/** Derive the canonical BRC-26 UHRP URL for a 32-byte SHA-256 hex digest. */
export function uhrpUrlFromSha256Hex(sha256Hex: string): string | null {
  const normalized = sha256Hex.trim().toLowerCase()
  if (!SHA256_HEX_RE.test(normalized)) return null
  try {
    return StorageUtils.getURLForHash(Array.from(hexToBytes(normalized)))
  } catch {
    return null
  }
}

/** Extract the lowercase 64-char SHA-256 hex digest committed by a UHRP URL. */
export function uhrpExpectedSha256Hex(uhrpUrl: string): string | null {
  if (!isUhrpUrl(uhrpUrl)) return null
  try {
    const hash = StorageUtils.getHashFromURL(uhrpUrl.trim())
    if (hash.length !== 32) return null
    return bytesToHex(Uint8Array.from(hash))
  } catch {
    return null
  }
}

/** Compute lowercase 64-char SHA-256 hex of `bytes`. */
export function sha256HexOfBytes(bytes: Uint8Array): string {
  return bytesToHex(Uint8Array.from(Hash.sha256(Array.from(bytes))))
}

/** Byte-for-byte SHA-256 verification of `bytes` against a 64-char hex digest. */
export function verifyBytesAgainstSha256(bytes: Uint8Array, expectedSha256Hex: string): boolean {
  const normalized = expectedSha256Hex.trim().toLowerCase()
  if (!SHA256_HEX_RE.test(normalized)) return false
  const expected = hexToBytes(normalized)
  const actual = Hash.sha256(Array.from(bytes))
  if (actual.length !== expected.length) return false
  let diff = 0
  for (let i = 0; i < actual.length; i++) {
    diff |= actual[i]! ^ expected[i]!
  }
  return diff === 0
}

/** Byte-for-byte SHA-256 verification of `bytes` against a BRC-26 UHRP URL. */
export function verifyBytesAgainstUhrpUrl(bytes: Uint8Array, uhrpUrl: string): boolean {
  const expected = uhrpExpectedSha256Hex(uhrpUrl)
  return expected != null && verifyBytesAgainstSha256(bytes, expected)
}

function parseIpv4(host: string): [number, number, number, number] | null {
  const parts = host.split('.')
  if (parts.length !== 4) return null
  const nums: number[] = []
  for (const part of parts) {
    if (!/^\d{1,3}$/.test(part)) return null
    const value = Number(part)
    if (!Number.isInteger(value) || value < 0 || value > 255) return null
    nums.push(value)
  }
  return [nums[0]!, nums[1]!, nums[2]!, nums[3]!]
}

function isPublicIpv4(parts: [number, number, number, number]): boolean {
  const [a, b] = parts
  if (
    a === 0 ||
    a === 10 ||
    a === 127 ||
    (a === 100 && b >= 64 && b <= 127) ||
    (a === 169 && b === 254) ||
    (a === 172 && b >= 16 && b <= 31) ||
    (a === 192 && (b === 0 || b === 168)) ||
    (a === 198 && (b === 18 || b === 19 || b === 51)) ||
    (a === 203 && b === 0) ||
    a >= 224
  ) {
    return false
  }
  return true
}

function isNonPublicLiteralHost(hostname: string): boolean {
  const normalized = hostname.trim().toLowerCase().replace(/^\[|\]$/g, '')
  if (!normalized || normalized === 'localhost' || normalized.endsWith('.localhost')) {
    return true
  }
  const v4 = parseIpv4(normalized)
  if (v4) return !isPublicIpv4(v4)
  if (normalized.includes(':')) {
    // Block IPv6 literals pointing to loopback, link-local, unique-local, unspecified, or mapped non-public IPv4.
    const mapped = /^::ffff:(\d+\.\d+\.\d+\.\d+)$/.exec(normalized)?.[1]
    if (mapped) {
      const mappedV4 = parseIpv4(mapped)
      return !mappedV4 || !isPublicIpv4(mappedV4)
    }
    if (
      normalized === '::' ||
      normalized === '::1' ||
      normalized.startsWith('fc') ||
      normalized.startsWith('fd') ||
      normalized.startsWith('fe8') ||
      normalized.startsWith('fe9') ||
      normalized.startsWith('fea') ||
      normalized.startsWith('feb') ||
      normalized.startsWith('ff') ||
      normalized.startsWith('::ffff:')
    ) {
      return true
    }
  }
  return false
}

/**
 * Validate that a candidate download or lookup URL is a credential-free public
 * HTTPS URL with no control characters, fragment, or private/loopback IP literal.
 */
export function isSafePublicHttpsUrl(raw: unknown): raw is string {
  if (typeof raw !== 'string') return false
  const trimmed = raw.trim()
  if (!trimmed || trimmed.length > 2048 || CONTROL_CHARS_RE.test(trimmed)) return false
  let parsed: URL
  try {
    parsed = new URL(trimmed)
  } catch {
    return false
  }
  if (
    parsed.protocol !== 'https:' ||
    !parsed.hostname ||
    parsed.username !== '' ||
    parsed.password !== '' ||
    parsed.hash !== ''
  ) {
    return false
  }
  if (isNonPublicLiteralHost(parsed.hostname)) return false
  return true
}

function normalizeLookupOrigin(raw: string): string | null {
  if (!isSafePublicHttpsUrl(raw)) return null
  const parsed = new URL(raw.trim())
  return parsed.origin
}

/** Default BRC-24 `ls_uhrp` lookup service origins: BRC-CLOUD first, then BSVA SLAP overlay hosts. */
export function defaultUhrpLookupHosts(): string[] {
  const brcCloud = (DEFAULT_BRC_CLOUD_BASE_URL.trim() || PUBLIC_BRC_CLOUD_ORIGIN).replace(/\/+$/, '')
  const candidates = [brcCloud, ...DEFAULT_SLAP_TRACKERS]
  const seen = new Set<string>()
  const hosts: string[] = []
  for (const candidate of candidates) {
    const origin = normalizeLookupOrigin(candidate)
    if (origin && !seen.has(origin)) {
      seen.add(origin)
      hosts.push(origin)
    }
  }
  return hosts
}

function normalizeContentType(header: string | null): string | null {
  if (!header) return null
  const base = header.split(';', 1)[0]?.trim().toLowerCase() ?? ''
  return base || null
}

function remainingBudgetMs(deadlineMs: number): number {
  return Math.max(0, deadlineMs - Date.now())
}

function combineSignals(a: AbortSignal | undefined, b: AbortSignal | undefined): AbortSignal | undefined {
  if (!a) return b
  if (!b) return a
  if (typeof AbortSignal !== 'undefined' && typeof AbortSignal.any === 'function') {
    return AbortSignal.any([a, b])
  }
  return a.aborted ? a : b
}

function isAbortOrTimeoutError(err: unknown, signal?: AbortSignal): boolean {
  if (signal?.aborted) return true
  if (err && typeof err === 'object' && 'name' in err) {
    const name = String((err as { name?: unknown }).name)
    if (name === 'AbortError' || name === 'TimeoutError') return true
  }
  const message = errorText(err).toLowerCase()
  return message.includes('timed out') || message.includes('timeout') || message.includes('aborted')
}

/** Read a bounded response body from a WHATWG stream (or arrayBuffer fallback) within `maxBytes` and `deadlineMs`. */
async function readBoundedResponseBytes(
  res: Response,
  maxBytes: number,
  deadlineMs: number,
  signal?: AbortSignal,
): Promise<{ ok: true; bytes: Uint8Array } | { ok: false; reason: 'size' | 'empty' | 'timeout' | 'network' }> {
  const declared = res.headers?.get('content-length')
  if (declared !== null && declared !== undefined) {
    if (!/^\d+$/.test(declared.trim())) {
      try {
        void res.body?.cancel().catch(() => {})
      } catch {
        /* best-effort */
      }
      return { ok: false, reason: 'size' }
    }
    const length = Number(declared.trim())
    if (!Number.isSafeInteger(length) || length > maxBytes) {
      try {
        void res.body?.cancel().catch(() => {})
      } catch {
        /* best-effort */
      }
      return { ok: false, reason: 'size' }
    }
    if (length === 0) {
      try {
        void res.body?.cancel().catch(() => {})
      } catch {
        /* best-effort */
      }
      return { ok: false, reason: 'empty' }
    }
  }

  const remaining = remainingBudgetMs(deadlineMs)
  if (remaining <= 0) {
    try {
      void res.body?.cancel().catch(() => {})
    } catch {
      /* best-effort */
    }
    return { ok: false, reason: 'timeout' }
  }

  if (res.body != null && typeof res.body.getReader === 'function') {
    const reader = res.body.getReader()
    const cancelReader = () => {
      void reader.cancel().catch(() => {})
    }
    if (signal?.aborted) {
      cancelReader()
      return { ok: false, reason: 'timeout' }
    }
    signal?.addEventListener('abort', cancelReader, { once: true })
    try {
      const readAll = async (): Promise<Uint8Array | 'size'> => {
        const chunks: Uint8Array[] = []
        let total = 0
        while (true) {
          const { done, value } = await reader.read()
          if (done) break
          if (!value || value.byteLength === 0) continue
          total += value.byteLength
          if (!Number.isSafeInteger(total) || total > maxBytes) {
            await reader.cancel().catch(() => {})
            return 'size'
          }
          chunks.push(value)
        }
        const out = new Uint8Array(total)
        let offset = 0
        for (const chunk of chunks) {
          out.set(chunk, offset)
          offset += chunk.byteLength
        }
        return out
      }
      const body = await withTimeout(readAll(), remaining, 'UHRP body read timed out')
      if (body === 'size') return { ok: false, reason: 'size' }
      if (body.byteLength === 0) return { ok: false, reason: 'empty' }
      return { ok: true, bytes: body }
    } catch (err) {
      cancelReader()
      return { ok: false, reason: isAbortOrTimeoutError(err, signal) ? 'timeout' : 'network' }
    } finally {
      signal?.removeEventListener('abort', cancelReader)
    }
  }

  if (typeof res.arrayBuffer === 'function') {
    try {
      const buf = await withTimeout(res.arrayBuffer(), remaining, 'UHRP body read timed out')
      const bytes = new Uint8Array(buf)
      if (bytes.byteLength === 0) return { ok: false, reason: 'empty' }
      if (bytes.byteLength > maxBytes) return { ok: false, reason: 'size' }
      return { ok: true, bytes }
    } catch (err) {
      return { ok: false, reason: isAbortOrTimeoutError(err, signal) ? 'timeout' : 'network' }
    }
  }

  return { ok: false, reason: 'empty' }
}

function isBoundedByteArray(value: unknown, maxBytes: number): value is number[] {
  if (!Array.isArray(value) || value.length < 1 || value.length > maxBytes) return false
  for (let i = 0; i < value.length; i++) {
    const byte = value[i]
    if (!Number.isInteger(byte) || byte < 0 || byte > 255) return false
  }
  return true
}

function extractFreeformHosts(
  result: unknown,
  lookupHost: string,
  nowSec: number,
  maxBytes: number | undefined,
): UhrpResolvedHost[] {
  if (!result || typeof result !== 'object') return []
  const rawItems: unknown[] = Array.isArray(result)
    ? result
    : Array.isArray((result as { urls?: unknown }).urls)
      ? ((result as { urls: unknown[] }).urls)
      : Array.isArray((result as { hosts?: unknown }).hosts)
        ? ((result as { hosts: unknown[] }).hosts)
        : []
  const hosts: UhrpResolvedHost[] = []
  for (const item of rawItems.slice(0, MAX_UHRP_LOOKUP_RESULTS)) {
    if (typeof item === 'string') {
      if (isSafePublicHttpsUrl(item)) {
        hosts.push({ url: item.trim(), source: 'uhrp-freeform', lookupHost })
      }
      continue
    }
    if (!item || typeof item !== 'object' || Array.isArray(item)) continue
    const row = item as { url?: unknown; hostedFileLocation?: unknown; expiryTime?: unknown; fileSize?: unknown }
    const url = typeof row.url === 'string' ? row.url : typeof row.hostedFileLocation === 'string' ? row.hostedFileLocation : null
    if (!url || !isSafePublicHttpsUrl(url)) continue
    const expiryTime = typeof row.expiryTime === 'number' && Number.isSafeInteger(row.expiryTime) ? row.expiryTime : undefined
    if (expiryTime !== undefined && expiryTime < nowSec) continue
    const fileSize = typeof row.fileSize === 'number' && Number.isSafeInteger(row.fileSize) && row.fileSize > 0 ? row.fileSize : undefined
    if (maxBytes !== undefined && fileSize !== undefined && fileSize > maxBytes) continue
    hosts.push({
      url: url.trim(),
      source: 'uhrp-freeform',
      lookupHost,
      ...(expiryTime !== undefined ? { expiryTime } : {}),
      ...(fileSize !== undefined ? { fileSize } : {}),
    })
  }
  return hosts
}

async function parseLookupResponse(
  payload: unknown,
  lookupHost: string,
  expectedHashHex: string,
  nowSec: number,
  maxBytes: number | undefined,
): Promise<UhrpResolvedHost[]> {
  if (!payload || typeof payload !== 'object' || Array.isArray(payload)) return []
  const answer = payload as { type?: unknown; outputs?: unknown; result?: unknown }

  if (answer.type === 'output-list' && Array.isArray(answer.outputs)) {
    if (answer.outputs.length > MAX_UHRP_LOOKUP_RESULTS) return []
    const hosts: UhrpResolvedHost[] = []
    for (const rawOutput of answer.outputs) {
      try {
        if (!rawOutput || typeof rawOutput !== 'object' || Array.isArray(rawOutput)) continue
        const output = rawOutput as { beef?: unknown; outputIndex?: unknown; txid?: unknown }
        if (
          typeof output.outputIndex !== 'number' ||
          !Number.isSafeInteger(output.outputIndex) ||
          output.outputIndex < 0 ||
          output.outputIndex > 0xffffffff
        ) {
          continue
        }
        if (output.txid !== undefined && (typeof output.txid !== 'string' || !SHA256_HEX_RE.test(output.txid))) {
          continue
        }
        if (!isBoundedByteArray(output.beef, MAX_UHRP_LOOKUP_BEEF_BYTES)) continue
        const tx = Transaction.fromBEEF(output.beef, output.txid)
        const txid = tx.id('hex').toLowerCase()
        if (output.txid !== undefined && output.txid.toLowerCase() !== txid) continue
        const selected = tx.outputs[output.outputIndex]
        if (!selected) continue
        const ad = await decodeAndVerifyUHRPAdvertisement(selected.lockingScript)
        if (bytesToHex(Uint8Array.from(ad.hash)) !== expectedHashHex) continue
        if (ad.expiryTime < nowSec) continue
        if (maxBytes !== undefined && ad.fileSize > maxBytes) continue
        if (!isSafePublicHttpsUrl(ad.hostedFileLocation)) continue
        hosts.push({
          url: ad.hostedFileLocation,
          source: 'uhrp-output-list',
          lookupHost,
          hostIdentityKey: ad.hostIdentityKey,
          expiryTime: ad.expiryTime,
          fileSize: ad.fileSize,
        })
      } catch {
        // One malformed or hostile advertisement must never suppress valid hosts.
      }
    }
    return hosts
  }

  if (answer.type === 'freeform') {
    return extractFreeformHosts(answer.result, lookupHost, nowSec, maxBytes)
  }

  return []
}

/**
 * Query BRC-24 `ls_uhrp` lookup services (BRC-CLOUD + SLAP overlay hosts by
 * default) for candidate HTTPS hosts advertising `uhrpUrl`.
 *
 * Verified PushDrop `output-list` advertisements are prioritized ahead of
 * `freeform` host lists; malformed, expired, wrong-hash, and oversized
 * advertisements are ignored without failing other hosts.
 */
export async function resolveUhrpHosts(
  uhrpUrl: string,
  opts?: UhrpResolveOptions,
): Promise<UhrpResolveResult> {
  const expectedHashHex = uhrpExpectedSha256Hex(uhrpUrl)
  if (!expectedHashHex) {
    return { ok: false, uhrpUrl, sha256Hex: null, hosts: [], reason: 'invalid-url' }
  }
  if (isNetworkDisabled()) {
    return { ok: false, uhrpUrl, sha256Hex: expectedHashHex, hosts: [], reason: 'network-disabled' }
  }

  const fetchImpl = opts?.fetchImpl ?? fetch
  const lookupTimeoutMs = Math.max(1, opts?.lookupTimeoutMs ?? DEFAULT_UHRP_LOOKUP_TIMEOUT_MS)
  const totalTimeoutMs = Math.max(1, opts?.totalTimeoutMs ?? DEFAULT_UHRP_TOTAL_TIMEOUT_MS)
  const maxHosts = Math.max(1, Math.min(opts?.maxHosts ?? DEFAULT_UHRP_MAX_HOSTS, MAX_UHRP_LOOKUP_RESULTS))
  const nowSec = Math.floor((opts?.nowMs ?? Date.now()) / 1000)
  const deadlineMs = Date.now() + totalTimeoutMs
  const normalized = normalizeUhrpUrl(uhrpUrl)

  const rawLookupHosts = opts?.lookupHosts ?? defaultUhrpLookupHosts()
  const lookupOrigins: string[] = []
  const seenOrigins = new Set<string>()
  for (const host of rawLookupHosts) {
    const origin = normalizeLookupOrigin(host)
    if (origin && !seenOrigins.has(origin)) {
      seenOrigins.add(origin)
      lookupOrigins.push(origin)
    }
  }
  if (lookupOrigins.length === 0) {
    return { ok: false, uhrpUrl, sha256Hex: expectedHashHex, hosts: [], reason: 'no-hosts' }
  }

  const outputListHosts: UhrpResolvedHost[] = []
  const freeformHosts: UhrpResolvedHost[] = []
  const seenDownloadUrls = new Set<string>()
  let timedOut = false

  const bodyJson = JSON.stringify({
    service: UHRP_LOOKUP_SERVICE,
    query: {
      uhrpUrl: normalized,
      limit: MAX_UHRP_LOOKUP_RESULTS,
      offset: 0,
    },
  })

  for (const origin of lookupOrigins) {
    if (outputListHosts.length + freeformHosts.length >= maxHosts) break
    const remaining = remainingBudgetMs(deadlineMs)
    if (remaining <= 0 || opts?.signal?.aborted) {
      timedOut = true
      break
    }
    const hostBudgetMs = Math.min(lookupTimeoutMs, remaining)
    const attemptDeadlineMs = Date.now() + hostBudgetMs
    const signal = combineSignals(opts?.signal, timeoutSignal(hostBudgetMs))
    try {
      const res = await withTimeout(
        fetchImpl(`${origin}/lookup`, {
          method: 'POST',
          headers: {
            'Content-Type': 'application/json',
            Accept: 'application/json',
          },
          body: bodyJson,
          redirect: 'error',
          credentials: 'omit',
          ...(signal ? { signal } : {}),
        }),
        hostBudgetMs,
        'UHRP lookup timed out',
      )
      if (!res.ok || res.status >= 400) {
        try {
          void res.body?.cancel().catch(() => {})
        } catch {
          /* best-effort */
        }
        continue
      }
      const bodyRead = await readBoundedResponseBytes(
        res,
        MAX_UHRP_LOOKUP_RESPONSE_BYTES,
        attemptDeadlineMs,
        signal,
      )
      if (!bodyRead.ok) continue
      const parsed = JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(bodyRead.bytes))
      const candidates = await parseLookupResponse(
        parsed,
        origin,
        expectedHashHex,
        nowSec,
        opts?.maxBytes,
      )
      for (const candidate of candidates) {
        if (seenDownloadUrls.has(candidate.url)) continue
        seenDownloadUrls.add(candidate.url)
        if (candidate.source === 'uhrp-output-list') outputListHosts.push(candidate)
        else freeformHosts.push(candidate)
      }
    } catch (err) {
      if (isAbortOrTimeoutError(err, opts?.signal) && remainingBudgetMs(deadlineMs) <= 0) {
        timedOut = true
        break
      }
      // Continue to the next lookup host.
    }
  }

  const hosts = [...outputListHosts, ...freeformHosts].slice(0, maxHosts)
  if (hosts.length === 0) {
    return {
      ok: false,
      uhrpUrl,
      sha256Hex: expectedHashHex,
      hosts: [],
      reason: timedOut ? 'timeout' : 'no-hosts',
    }
  }
  return { ok: true, uhrpUrl, sha256Hex: expectedHashHex, hosts }
}

async function fetchOneCandidate(args: {
  url: string
  source: UhrpCandidateSource
  maxBytes: number
  expectedSha256Hex: string | null
  hostTimeoutMs: number
  deadlineMs: number
  allowedContentTypes?: readonly string[]
  allowGenericOctetStream?: boolean
  fetchImpl: typeof fetch
  signal?: AbortSignal
}): Promise<
  | { ok: true; bytes: Uint8Array; sha256Hex: string; contentType: string | null }
  | { ok: false; attempt: UhrpDownloadAttempt }
> {
  if (!isSafePublicHttpsUrl(args.url)) {
    return {
      ok: false,
      attempt: { url: args.url, source: args.source, reason: 'invalid-url' },
    }
  }
  const remaining = remainingBudgetMs(args.deadlineMs)
  if (remaining <= 0 || args.signal?.aborted) {
    return {
      ok: false,
      attempt: { url: args.url, source: args.source, reason: 'timeout' },
    }
  }
  const budgetMs = Math.min(args.hostTimeoutMs, remaining)
  const attemptDeadlineMs = Date.now() + budgetMs
  const signal = combineSignals(args.signal, timeoutSignal(budgetMs))

  let res: Response
  try {
    res = await withTimeout(
      args.fetchImpl(args.url, {
        method: 'GET',
        redirect: 'error',
        credentials: 'omit',
        ...(signal ? { signal } : {}),
      }),
      budgetMs,
      'UHRP host fetch timed out',
    )
  } catch (err) {
    return {
      ok: false,
      attempt: {
        url: args.url,
        source: args.source,
        reason: isAbortOrTimeoutError(err, signal) ? 'timeout' : 'network',
        detail: errorText(err),
      },
    }
  }

  if (!res.ok || res.status >= 400) {
    try {
      void res.body?.cancel().catch(() => {})
    } catch {
      /* best-effort */
    }
    return {
      ok: false,
      attempt: {
        url: args.url,
        source: args.source,
        reason: 'http',
        ...(Number.isSafeInteger(res.status) ? { status: res.status } : {}),
      },
    }
  }

  const contentType = normalizeContentType(res.headers?.get('content-type') ?? null)
  if (args.allowedContentTypes && args.allowedContentTypes.length > 0) {
    const allowed = args.allowedContentTypes.map((t) => t.toLowerCase())
    const isGeneric = contentType === null || contentType === 'application/octet-stream'
    const permitted =
      (contentType !== null && allowed.includes(contentType)) ||
      (args.allowGenericOctetStream === true && isGeneric)
    if (!permitted) {
      try {
        void res.body?.cancel().catch(() => {})
      } catch {
        /* best-effort */
      }
      return {
        ok: false,
        attempt: {
          url: args.url,
          source: args.source,
          reason: 'content-type',
          ...(contentType ? { detail: contentType } : {}),
        },
      }
    }
  }

  const bodyRead = await readBoundedResponseBytes(res, args.maxBytes, attemptDeadlineMs, signal)
  if (!bodyRead.ok) {
    return {
      ok: false,
      attempt: { url: args.url, source: args.source, reason: bodyRead.reason },
    }
  }

  const actualSha256Hex = sha256HexOfBytes(bodyRead.bytes)
  if (args.expectedSha256Hex !== null) {
    if (!verifyBytesAgainstSha256(bodyRead.bytes, args.expectedSha256Hex)) {
      return {
        ok: false,
        attempt: {
          url: args.url,
          source: args.source,
          reason: 'integrity',
          detail: `sha256 mismatch (expected ${args.expectedSha256Hex.slice(0, 12)}, got ${actualSha256Hex.slice(0, 12)})`,
        },
      }
    }
  }

  return { ok: true, bytes: bodyRead.bytes, sha256Hex: actualSha256Hex, contentType }
}

/**
 * Resolve a BRC-26 UHRP URL through `ls_uhrp` lookup services and download its
 * bytes with multi-host fallback, strict size/time limits, and byte-for-byte
 * SHA-256 verification. Corrupted bytes from any host are rejected and the
 * next advertised host is tried.
 */
export async function downloadUhrp(
  uhrpUrl: string,
  opts: UhrpDownloadOptions,
): Promise<UhrpDownloadResult> {
  if (!Number.isSafeInteger(opts.maxBytes) || opts.maxBytes < 1) {
    throw new RangeError('maxBytes must be a positive safe integer')
  }
  const expectedHashHex = uhrpExpectedSha256Hex(uhrpUrl)
  if (!expectedHashHex) {
    return { ok: false, uhrpUrl, sha256Hex: null, reason: 'invalid-url', attempts: [] }
  }
  if (isNetworkDisabled()) {
    return { ok: false, uhrpUrl, sha256Hex: expectedHashHex, reason: 'network-disabled', attempts: [] }
  }

  const totalTimeoutMs = Math.max(1, opts.totalTimeoutMs ?? DEFAULT_UHRP_TOTAL_TIMEOUT_MS)
  const hostTimeoutMs = Math.max(1, opts.hostTimeoutMs ?? DEFAULT_UHRP_HOST_TIMEOUT_MS)
  const deadlineMs = Date.now() + totalTimeoutMs
  const fetchImpl = opts.fetchImpl ?? fetch

  const resolved = await resolveUhrpHosts(uhrpUrl, {
    ...opts,
    totalTimeoutMs: remainingBudgetMs(deadlineMs),
  })
  if (!resolved.ok || resolved.hosts.length === 0) {
    return {
      ok: false,
      uhrpUrl,
      sha256Hex: expectedHashHex,
      reason: resolved.reason ?? 'no-hosts',
      attempts: [],
    }
  }

  const attempts: UhrpDownloadAttempt[] = []
  for (const candidate of resolved.hosts) {
    const outcome = await fetchOneCandidate({
      url: candidate.url,
      source: candidate.source,
      maxBytes: opts.maxBytes,
      expectedSha256Hex: expectedHashHex,
      hostTimeoutMs,
      deadlineMs,
      allowedContentTypes: opts.allowedContentTypes,
      allowGenericOctetStream: opts.allowGenericOctetStream,
      fetchImpl,
      signal: opts.signal,
    })
    if (outcome.ok) {
      return {
        ok: true,
        uhrpUrl,
        sha256Hex: outcome.sha256Hex,
        bytes: outcome.bytes,
        contentType: outcome.contentType,
        sourceUrl: candidate.url,
        source: candidate.source,
        attempts,
      }
    }
    attempts.push(outcome.attempt)
    if (remainingBudgetMs(deadlineMs) <= 0 || opts.signal?.aborted) break
  }

  const lastReason = attempts[attempts.length - 1]?.reason ?? 'no-hosts'
  return {
    ok: false,
    uhrpUrl,
    sha256Hex: expectedHashHex,
    reason: lastReason,
    attempts,
  }
}

/**
 * Fetch bytes from one or more direct HTTPS fallback URLs with strict size/time
 * limits, optional content-type filtering, and optional mandatory SHA-256
 * byte-for-byte verification.
 */
export async function downloadDirectFallbackUrls(
  urls: readonly string[],
  opts: DirectUrlDownloadOptions,
): Promise<DirectUrlDownloadResult> {
  if (!Number.isSafeInteger(opts.maxBytes) || opts.maxBytes < 1) {
    throw new RangeError('maxBytes must be a positive safe integer')
  }
  if (isNetworkDisabled()) {
    return { ok: false, reason: 'network-disabled', attempts: [] }
  }
  const expected =
    typeof opts.expectedSha256Hex === 'string' && opts.expectedSha256Hex.trim()
      ? opts.expectedSha256Hex.trim().toLowerCase()
      : null
  if (expected !== null && !SHA256_HEX_RE.test(expected)) {
    return { ok: false, reason: 'invalid-url', attempts: [] }
  }

  const totalTimeoutMs = Math.max(1, opts.totalTimeoutMs ?? DEFAULT_UHRP_TOTAL_TIMEOUT_MS)
  const hostTimeoutMs = Math.max(1, opts.hostTimeoutMs ?? DEFAULT_UHRP_HOST_TIMEOUT_MS)
  const deadlineMs = Date.now() + totalTimeoutMs
  const fetchImpl = opts.fetchImpl ?? fetch

  const seen = new Set<string>()
  const attempts: UhrpDownloadAttempt[] = []
  for (const rawUrl of urls) {
    const trimmed = rawUrl.trim()
    if (!trimmed || seen.has(trimmed)) continue
    seen.add(trimmed)
    const outcome = await fetchOneCandidate({
      url: trimmed,
      source: 'direct-fallback',
      maxBytes: opts.maxBytes,
      expectedSha256Hex: expected,
      hostTimeoutMs,
      deadlineMs,
      allowedContentTypes: opts.allowedContentTypes,
      allowGenericOctetStream: opts.allowGenericOctetStream,
      fetchImpl,
      signal: opts.signal,
    })
    if (outcome.ok) {
      return {
        ok: true,
        bytes: outcome.bytes,
        sha256Hex: outcome.sha256Hex,
        verifiedHash: expected !== null,
        contentType: outcome.contentType,
        sourceUrl: trimmed,
        source: 'direct-fallback',
        attempts,
      }
    }
    attempts.push(outcome.attempt)
    if (remainingBudgetMs(deadlineMs) <= 0 || opts.signal?.aborted) break
  }

  return {
    ok: false,
    reason: attempts[attempts.length - 1]?.reason ?? 'no-hosts',
    attempts,
  }
}
