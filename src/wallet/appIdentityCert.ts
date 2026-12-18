/**
 * Cryptographic app identity for the BRC-100 bridge (hybrid identity-first,
 * origin-fallback authentication).
 *
 * Two anti-replay verification paths:
 * - Path A (origin-bound signed app certificate): `X-HandCash-App-Cert` header
 *   carrying a creator-signed or HandCash-signed certificate whose `origins`
 *   list MUST contain the caller's exact browser `Origin`. Cannot be replayed
 *   from another site or without a browser `Origin`.
 * - Path B (live session handshake): single-use wallet challenge (`POST /appAuthChallenge`)
 *   signed by the app's private key (`POST /appAuthVerify` → `X-HandCash-App-Session`,
 *   or per-request `X-HandCash-App-Key` / `X-HandCash-App-Challenge` / `X-HandCash-App-Signature`),
 *   bound to the exact browser `Origin` (or non-web session). Works for native apps,
 *   games, preview builds, and web apps on any domain.
 *
 * First-party capabilities (`migration`, `handle-claim`, `tx-bounce`) are ONLY
 * honored when signed by a trusted HandCash authority key (and not revoked).
 */
import { PrivateKey, Signature, Utils } from '@bsv/sdk'
import {
  isCompressedSecp256k1Hex,
  normalizeExactOrigin,
  verifyTrustRootOrCompactSignature,
} from './handcashTrustRoot'
import {
  getTrustedHandCashAppCertifiers,
  isRevokedAppCertSerial,
} from './serviceDirectory'

export const APP_PRINCIPAL_PREFIX = 'app:'
export const APP_CERT_HEADER = 'x-handcash-app-cert'
export const APP_SESSION_HEADER = 'x-handcash-app-session'
export const APP_KEY_HEADER = 'x-handcash-app-key'
export const APP_CHALLENGE_HEADER = 'x-handcash-app-challenge'
export const APP_SIGNATURE_HEADER = 'x-handcash-app-signature'

export type FirstPartyCapability = 'migration' | 'handle-claim' | 'tx-bounce' | 'ops-admin'

const KNOWN_FIRST_PARTY_CAPABILITIES: ReadonlySet<string> = new Set<FirstPartyCapability>([
  'migration',
  'handle-claim',
  'tx-bounce',
  'ops-admin',
])

export type AppTrustTier = 'handcash-first-party' | 'certified-app' | 'session-bound'

export type AppIdentityCertificatePayload = {
  v: 1
  appKey: string
  name: string
  origins: string[]
  capabilities?: string[]
  issuedAt: number
  expiresAt: number
  serialNumber: string
  certifier: string
}

export type AppIdentityCertificate = AppIdentityCertificatePayload & {
  signature: string
}

export type VerifiedAppIdentity = {
  appKey: string
  principalKey: string
  name?: string
  certifier?: string
  tier: AppTrustTier
  capabilities: FirstPartyCapability[]
  boundOrigin?: string
  authMode: 'origin-cert' | 'live-handshake'
  serialNumber?: string
}

export type AppCertRefusal =
  | 'malformed'
  | 'wildcard-origin-forbidden'
  | 'expired'
  | 'not-yet-valid'
  | 'revoked'
  | 'untrusted-certifier'
  | 'bad-signature'
  | 'origin-required'
  | 'origin-mismatch'
  | 'key-mismatch'

export type AppAuthRefusal =
  | AppCertRefusal
  | 'missing-challenge'
  | 'unknown-challenge'
  | 'challenge-expired'
  | 'challenge-origin-mismatch'
  | 'bad-handshake-signature'
  | 'invalid-session'
  | 'session-expired'
  | 'session-origin-mismatch'

export type AppIdentityResolution =
  | { kind: 'none' }
  | { kind: 'verified'; identity: VerifiedAppIdentity }
  | { kind: 'refuse'; reason: AppAuthRefusal }

const MAX_CERT_HEADER_CHARS = 16_384
const MAX_CLOCK_SKEW_MS = 5 * 60 * 1000
const CHALLENGE_TTL_MS = 2 * 60 * 1000
const SESSION_TTL_MS = 12 * 60 * 60 * 1000
const MAX_PENDING_CHALLENGES = 256
const MAX_ACTIVE_SESSIONS = 256

export function isAppPrincipalKey(value: string | undefined | null): boolean {
  if (!value) return false
  return /^app:(02|03)[0-9a-f]{64}$/i.test(value.trim())
}

export function formatAppPrincipalKey(appKey: string): string {
  return `${APP_PRINCIPAL_PREFIX}${appKey.trim().toLowerCase()}`
}

export function parseAppPrincipalKey(principal: string | undefined | null): string | null {
  if (!principal) return null
  const trimmed = principal.trim()
  if (!/^app:(02|03)[0-9a-f]{64}$/i.test(trimmed)) return null
  return trimmed.slice(APP_PRINCIPAL_PREFIX.length).toLowerCase()
}

function compactHexFromSig(sig: Signature): string {
  const r = sig.r.toArray('be', 32)
  const s = sig.s.toArray('be', 32)
  return Utils.toHex([...r, ...s])
}

function randomHex(byteLen: number): string {
  const bytes = crypto.getRandomValues(new Uint8Array(byteLen))
  return Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('')
}

/** Canonical UTF-8 preimage signed by the certifier (identical in TS & Rust). */
export function appCertPreimage(cert: AppIdentityCertificatePayload): string {
  return JSON.stringify([
    'HandCash-app-cert-v1',
    cert.v,
    cert.appKey.toLowerCase(),
    cert.name,
    cert.origins,
    cert.capabilities ?? [],
    cert.issuedAt,
    cert.expiresAt,
    cert.serialNumber,
    cert.certifier.toLowerCase(),
  ])
}

/** Sign an app identity certificate (creator self-signed or HandCash-signed). */
export function signAppIdentityCertificate(
  certifierPrivateKeyHex: string,
  payload: Omit<AppIdentityCertificatePayload, 'certifier'>,
): AppIdentityCertificate {
  const priv = PrivateKey.fromHex(certifierPrivateKeyHex.trim())
  const certifier = priv.toPublicKey().toString().toLowerCase()
  const full: AppIdentityCertificatePayload = {
    v: 1,
    appKey: payload.appKey.trim().toLowerCase(),
    name: payload.name.trim(),
    origins: payload.origins.map((o) => normalizeExactOrigin(o) ?? o.trim().toLowerCase()),
    ...(payload.capabilities?.length ? { capabilities: [...payload.capabilities] } : {}),
    issuedAt: Math.trunc(payload.issuedAt),
    expiresAt: Math.trunc(payload.expiresAt),
    serialNumber: payload.serialNumber.trim(),
    certifier,
  }
  const preimage = appCertPreimage(full)
  const signature = compactHexFromSig(priv.sign(Utils.toArray(preimage, 'utf8')))
  return { ...full, signature }
}

/** Encode an app certificate as a compact unpadded base64url header value. */
export function encodeAppIdentityCertHeader(cert: AppIdentityCertificate): string {
  const b64 = Utils.toBase64(Utils.toArray(JSON.stringify(cert), 'utf8'))
  return b64.replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '')
}

export function decodeAppIdentityCertHeader(raw: string): unknown | null {
  const trimmed = raw.trim()
  if (!trimmed || trimmed.length > MAX_CERT_HEADER_CHARS) return null
  try {
    if (trimmed.startsWith('{')) return JSON.parse(trimmed) as unknown
    const std = trimmed.replace(/-/g, '+').replace(/_/g, '/')
    const padded = std + '='.repeat((4 - (std.length % 4)) % 4)
    const text = Utils.toUTF8(Utils.toArray(padded, 'base64'))
    if (!text || text.length > MAX_CERT_HEADER_CHARS) return null
    return JSON.parse(text) as unknown
  } catch {
    return null
  }
}

export function verifyAppIdentityCertificate(
  raw: unknown,
  opts: {
    browserOrigin?: string | null
    requireOriginMatch?: boolean
    now?: number
    trustedCertifiers?: readonly string[]
    revokedSerials?: ReadonlySet<string>
  } = {},
): { kind: 'verified'; identity: VerifiedAppIdentity; cert: AppIdentityCertificate } | { kind: 'refuse'; reason: AppCertRefusal } {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) {
    return { kind: 'refuse', reason: 'malformed' }
  }
  const row = raw as Record<string, unknown>
  if (row.v !== 1) return { kind: 'refuse', reason: 'malformed' }
  if (!isCompressedSecp256k1Hex(row.appKey) || !isCompressedSecp256k1Hex(row.certifier)) {
    return { kind: 'refuse', reason: 'malformed' }
  }
  if (typeof row.name !== 'string' || !row.name.trim() || row.name.trim().length > 80) {
    return { kind: 'refuse', reason: 'malformed' }
  }
  if (typeof row.serialNumber !== 'string' || !row.serialNumber.trim() || row.serialNumber.length > 128) {
    return { kind: 'refuse', reason: 'malformed' }
  }
  if (
    typeof row.issuedAt !== 'number' ||
    !Number.isSafeInteger(row.issuedAt) ||
    typeof row.expiresAt !== 'number' ||
    !Number.isSafeInteger(row.expiresAt) ||
    row.expiresAt <= row.issuedAt
  ) {
    return { kind: 'refuse', reason: 'malformed' }
  }
  if (typeof row.signature !== 'string' || !/^(?:[0-9a-f]{2}){64,74}$/i.test(row.signature.trim())) {
    return { kind: 'refuse', reason: 'malformed' }
  }
  if (!Array.isArray(row.origins) || row.origins.length > 32) {
    return { kind: 'refuse', reason: 'malformed' }
  }
  const origins: string[] = []
  for (const o of row.origins) {
    if (typeof o !== 'string') return { kind: 'refuse', reason: 'malformed' }
    if (o.includes('*')) return { kind: 'refuse', reason: 'wildcard-origin-forbidden' }
    const norm = normalizeExactOrigin(o)
    if (!norm) return { kind: 'refuse', reason: 'malformed' }
    origins.push(norm)
  }
  const rawCaps: string[] = []
  if (row.capabilities !== undefined) {
    if (!Array.isArray(row.capabilities) || row.capabilities.length > 16) {
      return { kind: 'refuse', reason: 'malformed' }
    }
    for (const c of row.capabilities) {
      if (typeof c !== 'string' || !c.trim() || c.length > 64) {
        return { kind: 'refuse', reason: 'malformed' }
      }
      rawCaps.push(c.trim())
    }
  }

  const appKey = row.appKey.trim().toLowerCase()
  const certifier = row.certifier.trim().toLowerCase()
  const serialNumber = row.serialNumber.trim()
  const name = row.name.trim()
  const signature = row.signature.trim().toLowerCase()
  const now = opts.now ?? Date.now()

  if (row.issuedAt > now + MAX_CLOCK_SKEW_MS) {
    return { kind: 'refuse', reason: 'not-yet-valid' }
  }
  if (now >= row.expiresAt) {
    return { kind: 'refuse', reason: 'expired' }
  }
  if (opts.revokedSerials ? opts.revokedSerials.has(serialNumber) : isRevokedAppCertSerial(serialNumber)) {
    return { kind: 'refuse', reason: 'revoked' }
  }

  const trusted = (opts.trustedCertifiers ?? getTrustedHandCashAppCertifiers(now)).map((k) =>
    k.toLowerCase(),
  )
  const isHandCashCertified = trusted.includes(certifier)
  const isSelfSigned = certifier === appKey
  if (!isHandCashCertified && !isSelfSigned) {
    return { kind: 'refuse', reason: 'untrusted-certifier' }
  }

  const cert: AppIdentityCertificate = {
    v: 1,
    appKey,
    name,
    origins,
    ...(rawCaps.length ? { capabilities: rawCaps } : {}),
    issuedAt: row.issuedAt,
    expiresAt: row.expiresAt,
    serialNumber,
    certifier,
    signature,
  }
  if (!verifyTrustRootOrCompactSignature(certifier, appCertPreimage(cert), signature)) {
    return { kind: 'refuse', reason: 'bad-signature' }
  }

  const requireOriginMatch = opts.requireOriginMatch ?? true
  const normBrowserOrigin = opts.browserOrigin ? normalizeExactOrigin(opts.browserOrigin) : null
  if (requireOriginMatch) {
    if (!normBrowserOrigin) return { kind: 'refuse', reason: 'origin-required' }
    if (!origins.includes(normBrowserOrigin)) {
      return { kind: 'refuse', reason: 'origin-mismatch' }
    }
  } else if (normBrowserOrigin && origins.length > 0 && !origins.includes(normBrowserOrigin)) {
    return { kind: 'refuse', reason: 'origin-mismatch' }
  }

  // First-party capabilities are ONLY granted when signed by a trusted HandCash certifier.
  const grantedCapabilities: FirstPartyCapability[] = isHandCashCertified
    ? rawCaps.filter((c): c is FirstPartyCapability => KNOWN_FIRST_PARTY_CAPABILITIES.has(c))
    : []

  return {
    kind: 'verified',
    cert,
    identity: {
      appKey,
      principalKey: formatAppPrincipalKey(appKey),
      name,
      certifier,
      tier: isHandCashCertified ? 'handcash-first-party' : 'certified-app',
      capabilities: grantedCapabilities,
      ...(normBrowserOrigin ? { boundOrigin: normBrowserOrigin } : {}),
      authMode: 'origin-cert',
      serialNumber,
    },
  }
}

// ---------------------------------------------------------------------------
// Path B: Live challenge-response handshake + origin-bound session tokens
// ---------------------------------------------------------------------------

type PendingChallenge = {
  boundOrigin: string
  expiresAt: number
}

type ActiveAppSession = {
  identity: VerifiedAppIdentity
  boundOrigin: string
  expiresAt: number
}

const pendingChallenges = new Map<string, PendingChallenge>()
const activeSessions = new Map<string, ActiveAppSession>()

function pruneExpiredChallenges(now: number): void {
  for (const [k, v] of pendingChallenges) {
    if (v.expiresAt <= now) pendingChallenges.delete(k)
  }
}

function pruneExpiredSessions(now: number): void {
  for (const [k, v] of activeSessions) {
    if (v.expiresAt <= now) activeSessions.delete(k)
  }
}

/** Canonical UTF-8 preimage signed by `appKey` during live handshake (TS & Rust). */
export function appAuthHandshakePreimage(
  challenge: string,
  browserOrigin: string | null | undefined,
  appKey: string,
): string {
  const normOrigin = browserOrigin ? normalizeExactOrigin(browserOrigin) ?? '' : ''
  return JSON.stringify(['HandCash-app-auth-v1', challenge, normOrigin, appKey.toLowerCase()])
}

export function signAppAuthHandshake(
  appPrivateKeyHex: string,
  challenge: string,
  browserOrigin?: string | null,
): { appKey: string; signature: string } {
  const priv = PrivateKey.fromHex(appPrivateKeyHex.trim())
  const appKey = priv.toPublicKey().toString().toLowerCase()
  const preimage = appAuthHandshakePreimage(challenge, browserOrigin, appKey)
  const signature = compactHexFromSig(priv.sign(Utils.toArray(preimage, 'utf8')))
  return { appKey, signature }
}

export function issueAppAuthChallenge(
  browserOrigin?: string | null,
  now = Date.now(),
): { challenge: string; expiresAt: number; sessionHeader: string } {
  pruneExpiredChallenges(now)
  while (pendingChallenges.size >= MAX_PENDING_CHALLENGES) {
    const oldest = pendingChallenges.keys().next().value
    if (oldest) pendingChallenges.delete(oldest)
    else break
  }
  const challenge = randomHex(32)
  const boundOrigin = browserOrigin ? normalizeExactOrigin(browserOrigin) ?? '' : ''
  const expiresAt = now + CHALLENGE_TTL_MS
  pendingChallenges.set(challenge, { boundOrigin, expiresAt })
  return { challenge, expiresAt, sessionHeader: 'X-HandCash-App-Session' }
}

export function verifyAppAuthHandshake(args: {
  challenge: string
  appKey: string
  signature: string
  cert?: unknown
  name?: string
  browserOrigin?: string | null
  now?: number
  trustedCertifiers?: readonly string[]
  revokedSerials?: ReadonlySet<string>
}): { kind: 'verified'; sessionToken: string; expiresAt: number; identity: VerifiedAppIdentity } | { kind: 'refuse'; reason: AppAuthRefusal } {
  const now = args.now ?? Date.now()
  pruneExpiredChallenges(now)
  const challenge = typeof args.challenge === 'string' ? args.challenge.trim() : ''
  if (!challenge) return { kind: 'refuse', reason: 'missing-challenge' }
  const entry = pendingChallenges.get(challenge)
  if (!entry) return { kind: 'refuse', reason: 'unknown-challenge' }
  // Single-use: consume immediately to prevent replay even on failure.
  pendingChallenges.delete(challenge)
  if (entry.expiresAt <= now) return { kind: 'refuse', reason: 'challenge-expired' }

  const normOrigin = args.browserOrigin ? normalizeExactOrigin(args.browserOrigin) ?? '' : ''
  if (entry.boundOrigin !== normOrigin) {
    return { kind: 'refuse', reason: 'challenge-origin-mismatch' }
  }
  if (!isCompressedSecp256k1Hex(args.appKey) || typeof args.signature !== 'string') {
    return { kind: 'refuse', reason: 'malformed' }
  }
  const appKey = args.appKey.trim().toLowerCase()
  const preimage = appAuthHandshakePreimage(challenge, normOrigin || null, appKey)
  if (!verifyTrustRootOrCompactSignature(appKey, preimage, args.signature.trim())) {
    return { kind: 'refuse', reason: 'bad-handshake-signature' }
  }

  let identity: VerifiedAppIdentity = {
    appKey,
    principalKey: formatAppPrincipalKey(appKey),
    ...(typeof args.name === 'string' && args.name.trim() && args.name.trim().length <= 80
      ? { name: args.name.trim() }
      : {}),
    tier: 'session-bound',
    capabilities: [],
    ...(normOrigin ? { boundOrigin: normOrigin } : {}),
    authMode: 'live-handshake',
  }

  const trusted = (args.trustedCertifiers ?? getTrustedHandCashAppCertifiers(now)).map((k) =>
    k.toLowerCase(),
  )

  if (args.cert !== undefined && args.cert !== null) {
    const certVerdict = verifyAppIdentityCertificate(args.cert, {
      browserOrigin: normOrigin || null,
      requireOriginMatch: false,
      now,
      trustedCertifiers: trusted,
      revokedSerials: args.revokedSerials,
    })
    if (certVerdict.kind === 'refuse') return certVerdict
    if (certVerdict.identity.appKey !== appKey) {
      return { kind: 'refuse', reason: 'key-mismatch' }
    }
    identity = {
      ...certVerdict.identity,
      authMode: 'live-handshake',
    }
  } else if (trusted.includes(appKey)) {
    identity = {
      ...identity,
      name: identity.name ?? 'HandCash',
      certifier: appKey,
      tier: 'handcash-first-party',
      capabilities: [...KNOWN_FIRST_PARTY_CAPABILITIES] as FirstPartyCapability[],
    }
  }

  pruneExpiredSessions(now)
  while (activeSessions.size >= MAX_ACTIVE_SESSIONS) {
    const oldest = activeSessions.keys().next().value
    if (oldest) activeSessions.delete(oldest)
    else break
  }
  const sessionToken = randomHex(32)
  const expiresAt = now + SESSION_TTL_MS
  activeSessions.set(sessionToken, {
    identity,
    boundOrigin: normOrigin,
    expiresAt,
  })
  return { kind: 'verified', sessionToken, expiresAt, identity }
}

export function resolveAppAuthSession(
  token: string,
  browserOrigin?: string | null,
  now = Date.now(),
): { kind: 'verified'; identity: VerifiedAppIdentity } | { kind: 'refuse'; reason: AppAuthRefusal } {
  const trimmed = token.trim()
  if (!trimmed) return { kind: 'refuse', reason: 'invalid-session' }
  const session = activeSessions.get(trimmed)
  if (!session) return { kind: 'refuse', reason: 'invalid-session' }
  if (session.expiresAt <= now) {
    activeSessions.delete(trimmed)
    return { kind: 'refuse', reason: 'session-expired' }
  }
  const normOrigin = browserOrigin ? normalizeExactOrigin(browserOrigin) ?? '' : ''
  if (session.boundOrigin !== normOrigin) {
    return { kind: 'refuse', reason: 'session-origin-mismatch' }
  }
  return { kind: 'verified', identity: session.identity }
}

export function revokeAppAuthSessions(principalOrAppKey?: string): void {
  if (!principalOrAppKey) {
    activeSessions.clear()
    pendingChallenges.clear()
    return
  }
  const targetKey = parseAppPrincipalKey(principalOrAppKey) ?? principalOrAppKey.trim().toLowerCase()
  for (const [token, session] of activeSessions) {
    if (session.identity.appKey === targetKey || session.identity.principalKey === principalOrAppKey) {
      activeSessions.delete(token)
    }
  }
}

function headerCI(headers: Record<string, string | undefined>, name: string): string | undefined {
  const direct = headers[name]
  if (direct !== undefined) return direct.trim() || undefined
  const lower = name.toLowerCase()
  for (const [k, v] of Object.entries(headers)) {
    if (k.toLowerCase() === lower) return v?.trim() || undefined
  }
  return undefined
}

/**
 * Inspect BRC-100 request headers for cryptographic app identity.
 * Returns `none` for plain BRC-100 callers; fails closed on invalid credentials.
 */
export function verifyBridgeAppIdentityHeaders(
  headers: Record<string, string | undefined>,
  browserOrigin?: string | null,
  opts: {
    now?: number
    trustedCertifiers?: readonly string[]
    revokedSerials?: ReadonlySet<string>
  } = {},
): AppIdentityResolution {
  const sessionToken = headerCI(headers, APP_SESSION_HEADER)
  if (sessionToken) {
    return resolveAppAuthSession(sessionToken, browserOrigin, opts.now)
  }

  const appKey = headerCI(headers, APP_KEY_HEADER)
  const challenge = headerCI(headers, APP_CHALLENGE_HEADER)
  const signature = headerCI(headers, APP_SIGNATURE_HEADER)
  const certHeader = headerCI(headers, APP_CERT_HEADER)

  if (appKey || challenge || signature) {
    if (!appKey || !challenge || !signature) {
      return { kind: 'refuse', reason: 'malformed' }
    }
    const certRaw = certHeader ? decodeAppIdentityCertHeader(certHeader) : undefined
    if (certHeader && certRaw === null) {
      return { kind: 'refuse', reason: 'malformed' }
    }
    const verdict = verifyAppAuthHandshake({
      challenge,
      appKey,
      signature,
      cert: certRaw ?? undefined,
      browserOrigin,
      now: opts.now,
      trustedCertifiers: opts.trustedCertifiers,
      revokedSerials: opts.revokedSerials,
    })
    return verdict.kind === 'verified'
      ? { kind: 'verified', identity: verdict.identity }
      : verdict
  }

  if (certHeader) {
    const decoded = decodeAppIdentityCertHeader(certHeader)
    if (decoded === null) return { kind: 'refuse', reason: 'malformed' }
    const verdict = verifyAppIdentityCertificate(decoded, {
      browserOrigin,
      requireOriginMatch: true,
      now: opts.now,
      trustedCertifiers: opts.trustedCertifiers,
      revokedSerials: opts.revokedSerials,
    })
    return verdict.kind === 'verified'
      ? { kind: 'verified', identity: verdict.identity }
      : verdict
  }

  return { kind: 'none' }
}

export function hasFirstPartyCapability(
  identity: VerifiedAppIdentity | undefined,
  capability: FirstPartyCapability,
): boolean {
  return (
    identity?.tier === 'handcash-first-party' &&
    identity.capabilities.includes(capability)
  )
}

export function appAuthRefusalDescription(reason: AppAuthRefusal): string {
  switch (reason) {
    case 'wildcard-origin-forbidden':
      return 'App identity certificates must bind exact origins; wildcard origins are not allowed.'
    case 'expired':
      return 'App identity certificate has expired.'
    case 'not-yet-valid':
      return 'App identity certificate is not yet valid.'
    case 'revoked':
      return 'App identity certificate has been revoked.'
    case 'untrusted-certifier':
      return 'App identity certificate signer is not trusted.'
    case 'bad-signature':
      return 'App identity certificate signature is invalid.'
    case 'origin-required':
      return 'Origin-bound app certificates require a browser Origin header. Native apps should use /appAuthChallenge.'
    case 'origin-mismatch':
      return 'App identity certificate does not cover this origin.'
    case 'key-mismatch':
      return 'App identity certificate does not match the authenticated app key.'
    case 'missing-challenge':
    case 'unknown-challenge':
      return 'Unknown or already-used app authentication challenge. Request a fresh /appAuthChallenge.'
    case 'challenge-expired':
      return 'App authentication challenge expired. Request a fresh /appAuthChallenge.'
    case 'challenge-origin-mismatch':
      return 'App authentication challenge belongs to a different origin.'
    case 'bad-handshake-signature':
      return 'App authentication signature is invalid.'
    case 'invalid-session':
    case 'session-expired':
      return 'App authentication session is invalid or expired. Re-authenticate via /appAuthChallenge.'
    case 'session-origin-mismatch':
      return 'App authentication session belongs to a different origin.'
    case 'malformed':
      return 'Malformed app identity credentials.'
  }
}
