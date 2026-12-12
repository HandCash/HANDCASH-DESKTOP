/**
 * Who is calling the BRC-100 bridge. Hybrid identity-first (origin-fallback):
 *
 * 1. Cryptographic app identity (primary grant/permission key `app:<pubkey>`):
 *    - Path A: origin-bound signed app certificate (`X-HandCash-App-Cert`) whose
 *      exact `origins` list covers the browser `Origin`.
 *    - Path B: live session handshake (`POST /appAuthChallenge` + `/appAuthVerify`
 *      → `X-HandCash-App-Session`, or per-request key/challenge/signature headers)
 *      proving live private-key possession and bound to the exact browser `Origin`
 *      (or non-web session).
 *    Invalid/expired/mismatched credentials fail closed; never downgrade silently.
 * 2. Plain BRC-100 fallback (grant key = normalized host):
 *    - Browser `Origin` wins over self-declared `Originator`; a page cannot forge it.
 *    - `Origin: null` (sandboxed iframes, file pages) is refused.
 *    - Public plaintext `http://` is refused; loopback and private LAN stay open.
 *
 * On the loopback socket a local process can still send any header it likes;
 * see {@link BridgeChannel}.
 */
import {
  appAuthRefusalDescription,
  verifyBridgeAppIdentityHeaders,
  type AppAuthRefusal,
  type VerifiedAppIdentity,
} from './appIdentityCert'
import { normalizeExactOrigin } from './handcashTrustRoot'

export type BridgeOriginRefusal =
  | 'opaque-origin'
  | 'insecure-origin'
  | 'unsupported-scheme'
  | 'no-originator'
  | 'invalid-app-cert'
  | 'invalid-app-auth'

export type BridgeCaller =
  | {
      kind: 'app'
      /** HTTP host (or principal key for non-web live-handshake callers). */
      host: string
      /** Present when cryptographically verified (`app:<pubkey>`). Plain callers use `host`. */
      principalKey?: string
      /** Exact serialized browser Origin when cryptographically verified. */
      browserOrigin?: string
      /** Present when the caller authenticated cryptographically. */
      identity?: VerifiedAppIdentity
    }
  | {
      kind: 'refuse'
      reason: BridgeOriginRefusal
      authReason?: AppAuthRefusal
      detail?: string
    }

const EXTENSION_SCHEMES = new Set(['chrome-extension:', 'moz-extension:', 'safari-web-extension:'])

const IPV4_LITERAL = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/

export function plaintextHostAllowed(hostname: string): boolean {
  const host = hostname.replace(/^\[|\]$/g, '')
  if (host === 'localhost' || host.endsWith('.localhost') || host === '::1') return true
  if (host.endsWith('.local')) return true
  const ipv4 = IPV4_LITERAL.exec(host)
  if (!ipv4) return false
  const a = Number(ipv4[1])
  const b = Number(ipv4[2])
  return (
    a === 127 ||
    a === 10 ||
    (a === 192 && b === 168) ||
    (a === 172 && b >= 16 && b <= 31) ||
    (a === 169 && b === 254)
  )
}

type TransportCaller =
  | { kind: 'ok'; host: string; browserOrigin?: string }
  | { kind: 'refuse'; reason: 'opaque-origin' | 'insecure-origin' | 'unsupported-scheme' | 'no-originator' }

function callerFromOrigin(rawOrigin: string): TransportCaller {
  if (rawOrigin.trim().toLowerCase() === 'null') return { kind: 'refuse', reason: 'opaque-origin' }
  let url: URL
  try {
    url = new URL(rawOrigin)
  } catch {
    return { kind: 'refuse', reason: 'opaque-origin' }
  }
  if (!url.host) return { kind: 'refuse', reason: 'opaque-origin' }
  if (url.protocol === 'https:') {
    return { kind: 'ok', host: url.host, browserOrigin: normalizeExactOrigin(rawOrigin) ?? url.origin.toLowerCase() }
  }
  if (url.protocol === 'http:') {
    return plaintextHostAllowed(url.hostname)
      ? { kind: 'ok', host: url.host, browserOrigin: normalizeExactOrigin(rawOrigin) ?? url.origin.toLowerCase() }
      : { kind: 'refuse', reason: 'insecure-origin' }
  }
  if (EXTENSION_SCHEMES.has(url.protocol)) {
    return { kind: 'ok', host: url.host, browserOrigin: `${url.protocol}//${url.host.toLowerCase()}` }
  }
  return { kind: 'refuse', reason: 'unsupported-scheme' }
}

function callerFromOriginator(rawOriginator: string): TransportCaller {
  try {
    const candidate = rawOriginator.includes('://') ? rawOriginator : `http://${rawOriginator}`
    const host = new URL(candidate).host
    return host ? { kind: 'ok', host } : { kind: 'refuse', reason: 'no-originator' }
  } catch {
    return { kind: 'refuse', reason: 'no-originator' }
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

function refusalKindForAuth(reason: AppAuthRefusal): 'invalid-app-cert' | 'invalid-app-auth' {
  switch (reason) {
    case 'wildcard-origin-forbidden':
    case 'expired':
    case 'not-yet-valid':
    case 'revoked':
    case 'untrusted-certifier':
    case 'bad-signature':
    case 'origin-required':
    case 'origin-mismatch':
    case 'key-mismatch':
      return 'invalid-app-cert'
    default:
      return 'invalid-app-auth'
  }
}

/** Headers arrive lowercased from both the Electron/Rust and Android bridges. */
export function resolveBridgeCaller(
  headers: Record<string, string | undefined>,
  opts: {
    now?: number
    trustedCertifiers?: readonly string[]
    revokedSerials?: ReadonlySet<string>
  } = {},
): BridgeCaller {
  const rawOrigin = headerCI(headers, 'origin')
  const rawOriginator = headerCI(headers, 'originator')

  let transport: TransportCaller
  if (rawOrigin) {
    transport = callerFromOrigin(rawOrigin)
    if (transport.kind === 'refuse') return transport
  } else if (rawOriginator) {
    transport = callerFromOriginator(rawOriginator)
  } else {
    transport = { kind: 'refuse', reason: 'no-originator' }
  }

  const browserOrigin = transport.kind === 'ok' ? transport.browserOrigin : undefined
  const appIdentity = verifyBridgeAppIdentityHeaders(headers, browserOrigin, opts)
  if (appIdentity.kind === 'refuse') {
    return {
      kind: 'refuse',
      reason: refusalKindForAuth(appIdentity.reason),
      authReason: appIdentity.reason,
      detail: appAuthRefusalDescription(appIdentity.reason),
    }
  }
  if (appIdentity.kind === 'verified') {
    const host = transport.kind === 'ok' ? transport.host : appIdentity.identity.principalKey
    return {
      kind: 'app',
      host,
      principalKey: appIdentity.identity.principalKey,
      ...(browserOrigin ? { browserOrigin } : {}),
      identity: appIdentity.identity,
    }
  }

  if (transport.kind === 'refuse') return transport
  return {
    kind: 'app',
    host: transport.host,
  }
}

/** Validate and return the exact serialized browser `Origin` header, if present. */
export function resolveBrowserOrigin(
  headers: Record<string, string | undefined>,
): { kind: 'ok'; browserOrigin?: string } | { kind: 'refuse'; reason: BridgeOriginRefusal } {
  const rawOrigin = headerCI(headers, 'origin')
  if (!rawOrigin) return { kind: 'ok' }
  const transport = callerFromOrigin(rawOrigin)
  if (transport.kind === 'refuse') return transport
  return { kind: 'ok', browserOrigin: transport.browserOrigin }
}

/**
 * `in-app`: Mobile app tabs post over a WebView message channel, and the
 * WebView, not the page, names the frame's origin. Anything else arrived on
 * the loopback socket, where any app on the device can claim any origin.
 */
export type BridgeChannel = 'socket' | 'in-app'

/** A grant made where the origin was vouched for is honored only there. */
export function channelMayUseGrant(
  channel: BridgeChannel,
  grantedVia: BridgeChannel | undefined,
): boolean {
  return grantedVia !== 'in-app' || channel === 'in-app'
}

export function bridgeCallerHost(caller: BridgeCaller): string | undefined {
  return caller.kind === 'app' ? caller.host : undefined
}

/** Primary permission/grant key (`app:<pubkey>` when cryptographically verified, else `host`). */
export function bridgeCallerPrincipal(caller: BridgeCaller): string | undefined {
  return caller.kind === 'app' ? (caller.principalKey ?? caller.host) : undefined
}

export function bridgeOriginRefusalDescription(
  reason: BridgeOriginRefusal,
  detail?: string,
): string {
  if (detail && (reason === 'invalid-app-cert' || reason === 'invalid-app-auth')) {
    return detail
  }
  switch (reason) {
    case 'opaque-origin':
      return 'Sandboxed and file pages have no origin HandCash can grant. Call the wallet from an https page.'
    case 'insecure-origin':
      return 'Plain-http pages cannot use HandCash. Serve the app over https.'
    case 'unsupported-scheme':
      return 'HandCash only grants https pages and browser extensions. Native apps send an Originator header.'
    case 'no-originator':
      return 'Send an Origin or Originator header naming your app.'
    case 'invalid-app-cert':
      return 'App identity certificate is invalid, expired, or does not cover this origin.'
    case 'invalid-app-auth':
      return 'App identity authentication failed. Request a fresh /appAuthChallenge and try again.'
  }
}
