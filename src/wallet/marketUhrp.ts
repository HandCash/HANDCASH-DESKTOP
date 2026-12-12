/**
 * Marketplace BRC-26 (UHRP) fetching for BRC-150 provenance proofs and listing
 * media.
 *
 * Resolution order (fail-closed on hash mismatch):
 * 1. Query BRC-24 `ls_uhrp` lookup services (BRC-CLOUD + SLAP overlay hosts)
 *    and try advertised hosts in order with strict size/time limits and
 *    byte-for-byte SHA-256 verification.
 * 2. Only when UHRP lookup/hosts do not yield verified bytes, fall back to
 *    direct HTTPS URLs — still enforcing size/time/MIME bounds and strict
 *    SHA-256 verification against the listing's committed hash.
 */
import {
  MARKET_MAX_PROVENANCE_JSON_BYTES,
  hashMarketProvenance,
} from './marketOverlayProtocol'
import { parseProvenanceV2, type ProvenanceV2 } from './oneSatProvenance'
import {
  downloadDirectFallbackUrls,
  downloadUhrp,
  isSafePublicHttpsUrl,
  isUhrpUrl,
  uhrpExpectedSha256Hex,
  uhrpUrlFromSha256Hex,
  type UhrpAttemptFailureReason,
  type UhrpCandidateSource,
  type UhrpDownloadAttempt,
  type UhrpDownloadOptions,
} from './uhrpClient'
import {
  DEFAULT_BRC_CLOUD_BASE_URL,
  PUBLIC_BRC_CLOUD_ORIGIN,
} from './walletConfig'

export const MARKET_PROVENANCE_LOOKUP_TIMEOUT_MS = 4_000
export const MARKET_PROVENANCE_HOST_TIMEOUT_MS = 8_000
export const MARKET_PROVENANCE_TOTAL_TIMEOUT_MS = 15_000
export const MARKET_LISTING_ENVELOPE_OVERHEAD_BYTES = 256 * 1024

export const MARKET_MEDIA_MAX_BYTES = 10 * 1024 * 1024
export const MARKET_MEDIA_LOOKUP_TIMEOUT_MS = 4_000
export const MARKET_MEDIA_HOST_TIMEOUT_MS = 8_000
export const MARKET_MEDIA_TOTAL_TIMEOUT_MS = 15_000

export const MARKET_MEDIA_ALLOWED_CONTENT_TYPES = [
  'image/png',
  'image/jpeg',
  'image/webp',
  'image/gif',
  'image/avif',
  'image/bmp',
  'video/mp4',
  'video/webm',
  'audio/mpeg',
  'audio/ogg',
  'audio/wav',
  'audio/webm',
  'model/gltf-binary',
  'model/gltf+json',
] as const

const SHA256_HEX_RE = /^[0-9a-f]{64}$/i

export type MarketUhrpOptions = Pick<
  UhrpDownloadOptions,
  'lookupHosts' | 'lookupTimeoutMs' | 'hostTimeoutMs' | 'totalTimeoutMs' | 'maxHosts' | 'fetchImpl' | 'nowMs' | 'signal'
>

export type MarketListingProvenanceRef = {
  outpoint?: string
  provenanceHash: string
  provenanceSize: number
  provenanceVersion?: number
  provenanceUhrpUrl?: string | null
  provenanceUrl?: string | null
}

export type MarketProvenanceFetchResult =
  | {
      ok: true
      provenance: ProvenanceV2
      uhrpUrl: string
      sha256Hex: string
      sourceUrl: string
      source: UhrpCandidateSource
      attempts: UhrpDownloadAttempt[]
    }
  | {
      ok: false
      uhrpUrl: string | null
      reason: UhrpAttemptFailureReason | 'no-hosts' | 'invalid-provenance'
      attempts: UhrpDownloadAttempt[]
    }

export type MarketListingMediaRef = {
  mediaUhrpUrl?: string | null
  contentUrl?: string | null
  contentHash?: string | null
  directUrls?: readonly string[]
}

export type MarketMediaFetchResult =
  | {
      ok: true
      bytes: Uint8Array
      contentType: string | null
      sha256Hex: string
      verifiedHash: boolean
      sourceUrl: string
      source: UhrpCandidateSource
      uhrpUrl: string | null
      attempts: UhrpDownloadAttempt[]
    }
  | {
      ok: false
      uhrpUrl: string | null
      reason: UhrpAttemptFailureReason | 'no-hosts'
      attempts: UhrpDownloadAttempt[]
    }

function marketCloudOrigin(): string {
  return (DEFAULT_BRC_CLOUD_BASE_URL.trim() || PUBLIC_BRC_CLOUD_ORIGIN).replace(/\/+$/, '')
}

function remainingBudgetMs(deadlineMs: number): number {
  return Math.max(0, deadlineMs - Date.now())
}

function decodeAndVerifyMarketProvenanceBytes(
  bytes: Uint8Array,
  expectedHash: string,
  expectedSize: number,
  allowWrappedEnvelope: boolean,
): ProvenanceV2 | null {
  try {
    const text = new TextDecoder('utf-8', { fatal: true }).decode(bytes)
    const parsed = JSON.parse(text) as unknown
    const candidate =
      allowWrappedEnvelope &&
      parsed &&
      typeof parsed === 'object' &&
      !Array.isArray(parsed) &&
      'provenance' in parsed
        ? (parsed as { provenance?: unknown }).provenance
        : parsed
    const provenance = parseProvenanceV2(candidate)
    if (!provenance) return null
    const digest = hashMarketProvenance(provenance)
    if (digest.hash !== expectedHash || digest.size !== expectedSize) return null
    return provenance
  } catch {
    return null
  }
}

/**
 * Fetch a listing's BRC-150 `ProvenanceV2` proof by resolving its SHA-256
 * commitment (`provenanceHash`) over BRC-26 UHRP (`ls_uhrp`) with multi-host
 * fallback and strict byte-for-byte SHA-256 + size verification, falling back
 * to direct HTTPS URLs (also strictly SHA-256 verified) only if UHRP fails.
 */
export async function fetchMarketListingProvenance(args: {
  listing: MarketListingProvenanceRef
  directUrls?: readonly string[]
  includeListingDetailFallback?: boolean
  uhrp?: MarketUhrpOptions
}): Promise<MarketProvenanceFetchResult> {
  const expectedHash = args.listing.provenanceHash?.trim().toLowerCase() ?? ''
  const expectedSize = args.listing.provenanceSize
  if (
    !SHA256_HEX_RE.test(expectedHash) ||
    !Number.isSafeInteger(expectedSize) ||
    expectedSize < 1 ||
    expectedSize > MARKET_MAX_PROVENANCE_JSON_BYTES ||
    (args.listing.provenanceVersion !== undefined && args.listing.provenanceVersion !== 2)
  ) {
    return { ok: false, uhrpUrl: null, reason: 'invalid-provenance', attempts: [] }
  }

  const explicitUhrp = args.listing.provenanceUhrpUrl?.trim() || null
  let uhrpUrl: string | null
  if (explicitUhrp) {
    const explicitHash = uhrpExpectedSha256Hex(explicitUhrp)
    if (!explicitHash || explicitHash !== expectedHash) {
      return { ok: false, uhrpUrl: explicitUhrp, reason: 'invalid-url', attempts: [] }
    }
    uhrpUrl = explicitUhrp
  } else {
    uhrpUrl = uhrpUrlFromSha256Hex(expectedHash)
  }
  if (!uhrpUrl) {
    return { ok: false, uhrpUrl: null, reason: 'invalid-url', attempts: [] }
  }

  const totalTimeoutMs = Math.max(
    1,
    args.uhrp?.totalTimeoutMs ?? MARKET_PROVENANCE_TOTAL_TIMEOUT_MS,
  )
  const lookupTimeoutMs = Math.max(
    1,
    args.uhrp?.lookupTimeoutMs ?? MARKET_PROVENANCE_LOOKUP_TIMEOUT_MS,
  )
  const hostTimeoutMs = Math.max(
    1,
    args.uhrp?.hostTimeoutMs ?? MARKET_PROVENANCE_HOST_TIMEOUT_MS,
  )
  const deadlineMs = Date.now() + totalTimeoutMs
  const maxProofBytes = Math.min(expectedSize, MARKET_MAX_PROVENANCE_JSON_BYTES)
  const attempts: UhrpDownloadAttempt[] = []

  // 1. BRC-26 UHRP lookup + multi-host fallback with strict SHA-256 verification.
  const uhrpRes = await downloadUhrp(uhrpUrl, {
    maxBytes: maxProofBytes,
    lookupTimeoutMs,
    hostTimeoutMs,
    totalTimeoutMs: remainingBudgetMs(deadlineMs),
    maxHosts: args.uhrp?.maxHosts,
    lookupHosts: args.uhrp?.lookupHosts,
    fetchImpl: args.uhrp?.fetchImpl,
    nowMs: args.uhrp?.nowMs,
    signal: args.uhrp?.signal,
    allowedContentTypes: ['application/json', 'text/plain'],
    allowGenericOctetStream: true,
  })
  attempts.push(...uhrpRes.attempts)
  if (uhrpRes.ok) {
    const provenance = decodeAndVerifyMarketProvenanceBytes(
      uhrpRes.bytes,
      expectedHash,
      expectedSize,
      false,
    )
    if (provenance) {
      return {
        ok: true,
        provenance,
        uhrpUrl,
        sha256Hex: expectedHash,
        sourceUrl: uhrpRes.sourceUrl,
        source: uhrpRes.source,
        attempts,
      }
    }
    attempts.push({
      url: uhrpRes.sourceUrl,
      source: uhrpRes.source,
      reason: 'integrity',
      detail: 'invalid BRC-150 provenance structure',
    })
  } else if (uhrpRes.reason === 'network-disabled') {
    return { ok: false, uhrpUrl, reason: 'network-disabled', attempts }
  }

  // 2. Direct HTTPS fallback URLs (strict SHA-256 + size verified).
  const rawDirectUrls: string[] = []
  const listingDirect = args.listing.provenanceUrl?.trim()
  if (listingDirect && !isUhrpUrl(listingDirect)) rawDirectUrls.push(listingDirect)
  for (const extra of args.directUrls ?? []) {
    const trimmed = extra.trim()
    if (trimmed && !isUhrpUrl(trimmed)) rawDirectUrls.push(trimmed)
  }

  if (rawDirectUrls.length > 0 && remainingBudgetMs(deadlineMs) > 0 && !args.uhrp?.signal?.aborted) {
    const directRes = await downloadDirectFallbackUrls(rawDirectUrls, {
      maxBytes: maxProofBytes,
      expectedSha256Hex: expectedHash,
      hostTimeoutMs,
      totalTimeoutMs: remainingBudgetMs(deadlineMs),
      allowedContentTypes: ['application/json', 'text/plain'],
      allowGenericOctetStream: true,
      fetchImpl: args.uhrp?.fetchImpl,
      signal: args.uhrp?.signal,
    })
    attempts.push(...directRes.attempts)
    if (directRes.ok) {
      const provenance = decodeAndVerifyMarketProvenanceBytes(
        directRes.bytes,
        expectedHash,
        expectedSize,
        false,
      )
      if (provenance) {
        return {
          ok: true,
          provenance,
          uhrpUrl,
          sha256Hex: expectedHash,
          sourceUrl: directRes.sourceUrl,
          source: 'direct-fallback',
          attempts,
        }
      }
      attempts.push({
        url: directRes.sourceUrl,
        source: 'direct-fallback',
        reason: 'integrity',
        detail: 'invalid BRC-150 provenance structure',
      })
    }
  }

  // 3. Optional BRC-CLOUD listing detail JSON envelope fallback (strictly verified against provenanceHash).
  const includeDetail = args.includeListingDetailFallback !== false
  const outpoint = args.listing.outpoint?.trim()
  if (
    includeDetail &&
    outpoint &&
    remainingBudgetMs(deadlineMs) > 0 &&
    !args.uhrp?.signal?.aborted
  ) {
    const detailUrl = `${marketCloudOrigin()}/v1/market/listings/${encodeURIComponent(outpoint)}`
    if (isSafePublicHttpsUrl(detailUrl)) {
      const detailRes = await downloadDirectFallbackUrls([detailUrl], {
        maxBytes: MARKET_MAX_PROVENANCE_JSON_BYTES + MARKET_LISTING_ENVELOPE_OVERHEAD_BYTES,
        expectedSha256Hex: null,
        hostTimeoutMs,
        totalTimeoutMs: remainingBudgetMs(deadlineMs),
        allowedContentTypes: ['application/json'],
        allowGenericOctetStream: false,
        fetchImpl: args.uhrp?.fetchImpl,
        signal: args.uhrp?.signal,
      })
      attempts.push(...detailRes.attempts)
      if (detailRes.ok) {
        const provenance = decodeAndVerifyMarketProvenanceBytes(
          detailRes.bytes,
          expectedHash,
          expectedSize,
          true,
        )
        if (provenance) {
          return {
            ok: true,
            provenance,
            uhrpUrl,
            sha256Hex: expectedHash,
            sourceUrl: detailRes.sourceUrl,
            source: 'direct-fallback',
            attempts,
          }
        }
        attempts.push({
          url: detailRes.sourceUrl,
          source: 'direct-fallback',
          reason: 'integrity',
          detail: 'listing detail provenance hash or size mismatch',
        })
      }
    }
  }

  const lastReason = attempts[attempts.length - 1]?.reason ?? (!uhrpRes.ok ? uhrpRes.reason : 'no-hosts')
  return { ok: false, uhrpUrl, reason: lastReason, attempts }
}

/**
 * Return an inline `ProvenanceV2` directly when already supplied, or fetch and
 * strictly SHA-256-verify it via BRC-26 UHRP (with direct URL fallback) when
 * `provenance` is omitted or passed as a UHRP URL string.
 */
export async function resolveMarketListingProvenance(args: {
  listing: MarketListingProvenanceRef
  provenance?: unknown
  directUrls?: readonly string[]
  includeListingDetailFallback?: boolean
  uhrp?: MarketUhrpOptions
}): Promise<ProvenanceV2 | null> {
  if (args.provenance && typeof args.provenance === 'object') {
    return parseProvenanceV2(args.provenance)
  }
  if (typeof args.provenance === 'string') {
    const trimmed = args.provenance.trim()
    if (!isUhrpUrl(trimmed)) return null
    const fetched = await fetchMarketListingProvenance({
      listing: { ...args.listing, provenanceUhrpUrl: trimmed },
      directUrls: args.directUrls,
      includeListingDetailFallback: args.includeListingDetailFallback,
      uhrp: args.uhrp,
    })
    return fetched.ok ? fetched.provenance : null
  }
  if (args.provenance == null) {
    const fetched = await fetchMarketListingProvenance({
      listing: args.listing,
      directUrls: args.directUrls,
      includeListingDetailFallback: args.includeListingDetailFallback,
      uhrp: args.uhrp,
    })
    return fetched.ok ? fetched.provenance : null
  }
  return null
}

/**
 * Fetch marketplace listing media (image/audio/video/model) via BRC-26 UHRP
 * (`ls_uhrp`) with multi-host fallback and strict SHA-256 verification before
 * falling back to direct HTTPS URLs.
 *
 * Whenever a UHRP URL or `contentHash` is present, strict SHA-256 verification
 * is enforced on BOTH UHRP hosts and direct fallback URLs, rejecting corrupted
 * bytes everywhere.
 */
export async function fetchMarketListingMedia(
  args: MarketListingMediaRef & {
    maxBytes?: number
    allowedContentTypes?: readonly string[]
    requireHashVerification?: boolean
    uhrp?: MarketUhrpOptions
  },
): Promise<MarketMediaFetchResult> {
  const maxBytes = args.maxBytes ?? MARKET_MEDIA_MAX_BYTES
  if (!Number.isSafeInteger(maxBytes) || maxBytes < 1) {
    throw new RangeError('maxBytes must be a positive safe integer')
  }

  const rawContentHash = args.contentHash?.trim().toLowerCase() || null
  if (rawContentHash !== null && !SHA256_HEX_RE.test(rawContentHash)) {
    return { ok: false, uhrpUrl: null, reason: 'invalid-url', attempts: [] }
  }

  let uhrpUrl: string | null = null
  const explicitMediaUhrp = args.mediaUhrpUrl?.trim() || null
  const rawContentUrl = args.contentUrl?.trim() || null

  if (explicitMediaUhrp) {
    const hash = uhrpExpectedSha256Hex(explicitMediaUhrp)
    if (!hash || (rawContentHash !== null && hash !== rawContentHash)) {
      return { ok: false, uhrpUrl: explicitMediaUhrp, reason: 'invalid-url', attempts: [] }
    }
    uhrpUrl = explicitMediaUhrp
  } else if (rawContentUrl && isUhrpUrl(rawContentUrl)) {
    const hash = uhrpExpectedSha256Hex(rawContentUrl)
    if (!hash || (rawContentHash !== null && hash !== rawContentHash)) {
      return { ok: false, uhrpUrl: rawContentUrl, reason: 'invalid-url', attempts: [] }
    }
    uhrpUrl = rawContentUrl
  } else if (rawContentHash) {
    uhrpUrl = uhrpUrlFromSha256Hex(rawContentHash)
  }

  const expectedSha256Hex = (uhrpUrl ? uhrpExpectedSha256Hex(uhrpUrl) : null) ?? rawContentHash
  if (args.requireHashVerification && !expectedSha256Hex) {
    return { ok: false, uhrpUrl, reason: 'invalid-url', attempts: [] }
  }

  const directUrls: string[] = []
  if (rawContentUrl && !isUhrpUrl(rawContentUrl)) {
    directUrls.push(rawContentUrl)
  }
  for (const extra of args.directUrls ?? []) {
    const trimmed = extra.trim()
    if (trimmed && !isUhrpUrl(trimmed)) directUrls.push(trimmed)
  }

  const totalTimeoutMs = Math.max(
    1,
    args.uhrp?.totalTimeoutMs ?? MARKET_MEDIA_TOTAL_TIMEOUT_MS,
  )
  const lookupTimeoutMs = Math.max(
    1,
    args.uhrp?.lookupTimeoutMs ?? MARKET_MEDIA_LOOKUP_TIMEOUT_MS,
  )
  const hostTimeoutMs = Math.max(
    1,
    args.uhrp?.hostTimeoutMs ?? MARKET_MEDIA_HOST_TIMEOUT_MS,
  )
  const deadlineMs = Date.now() + totalTimeoutMs
  const allowedContentTypes = args.allowedContentTypes ?? MARKET_MEDIA_ALLOWED_CONTENT_TYPES
  const attempts: UhrpDownloadAttempt[] = []
  let uhrpFailureReason: UhrpAttemptFailureReason | 'no-hosts' | undefined

  // 1. Try BRC-26 UHRP lookup + multi-host fallback first.
  if (uhrpUrl) {
    const uhrpRes = await downloadUhrp(uhrpUrl, {
      maxBytes,
      lookupTimeoutMs,
      hostTimeoutMs,
      totalTimeoutMs: remainingBudgetMs(deadlineMs),
      maxHosts: args.uhrp?.maxHosts,
      lookupHosts: args.uhrp?.lookupHosts,
      fetchImpl: args.uhrp?.fetchImpl,
      nowMs: args.uhrp?.nowMs,
      signal: args.uhrp?.signal,
      allowedContentTypes,
      allowGenericOctetStream: true,
    })
    attempts.push(...uhrpRes.attempts)
    if (uhrpRes.ok) {
      return {
        ok: true,
        bytes: uhrpRes.bytes,
        contentType: uhrpRes.contentType,
        sha256Hex: uhrpRes.sha256Hex,
        verifiedHash: true,
        sourceUrl: uhrpRes.sourceUrl,
        source: uhrpRes.source,
        uhrpUrl,
        attempts,
      }
    }
    if (uhrpRes.reason === 'network-disabled') {
      return { ok: false, uhrpUrl, reason: 'network-disabled', attempts }
    }
    uhrpFailureReason = uhrpRes.reason
  }

  // 2. Fall back to direct HTTPS URLs (strictly SHA-256 verified whenever a hash/UHRP URL was committed).
  if (directUrls.length > 0 && remainingBudgetMs(deadlineMs) > 0 && !args.uhrp?.signal?.aborted) {
    const directRes = await downloadDirectFallbackUrls(directUrls, {
      maxBytes,
      expectedSha256Hex,
      hostTimeoutMs,
      totalTimeoutMs: remainingBudgetMs(deadlineMs),
      allowedContentTypes,
      allowGenericOctetStream: true,
      fetchImpl: args.uhrp?.fetchImpl,
      signal: args.uhrp?.signal,
    })
    attempts.push(...directRes.attempts)
    if (directRes.ok) {
      return {
        ok: true,
        bytes: directRes.bytes,
        contentType: directRes.contentType,
        sha256Hex: directRes.sha256Hex,
        verifiedHash: directRes.verifiedHash,
        sourceUrl: directRes.sourceUrl,
        source: 'direct-fallback',
        uhrpUrl,
        attempts,
      }
    }
    return { ok: false, uhrpUrl, reason: directRes.reason, attempts }
  }

  return {
    ok: false,
    uhrpUrl,
    reason: remainingBudgetMs(deadlineMs) <= 0 ? 'timeout' : (uhrpFailureReason ?? 'no-hosts'),
    attempts,
  }
}
