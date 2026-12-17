/**
 * BRC-169 handle resolve client → BRC-CLOUD.
 *
 * Input accepts HandCash `$handle`, BRC-169 `@handle` / `@handle@domain`,
 * legacy `@$handle` / `@$handle@domain`, plus bare paymail-shaped
 * `handle@domain`. Short display is `$handle`; fully-qualified display is
 * `@handle@domain` (no `$`).
 */
import { DEFAULT_METANET_HANDLES_BASE_URL } from './walletConfig'
import { HOME_HANDLE_DOMAIN } from './handleDomain'
import { formatHandCashHandle } from './handleFormat'
import { parseWalletProtocols } from './walletProtocols'
import { signedIdentityFetch } from './identityRequestAuth'
import {
  HandleCertificateError,
  verifyHandleCertificate,
  type HandleCertificate,
} from './handleCertificate'

export type ResolvedHandle = {
  handle: string
  domain: string
  identityKey: string
  /** Verified per BRC-169 §4.1 against the pinned certifier for `domain`. */
  certificate: HandleCertificate
  /** Master certificate encrypted to the subject; only its own wallet can acquire it. */
  walletCertificate: unknown
  display: string
  /** BRC-169 messagebox URL when the resolve host returns one. */
  messagebox: string | null
  /**
   * Optional wallet protocol tags from the resolve host (e.g. `coin:ltc`).
   * Empty when the host does not publish them yet — treat as unknown, not denial.
   */
  protocols: string[]
}

type ResolveRow = {
  handle?: string
  domain?: string
  identityKey?: string
  certificate?: unknown
  walletCertificate?: unknown
  messagebox?: string | null
  protocols?: unknown
}

/** A resolve row whose certificate passes §4.1, or the refusal. */
async function certifiedHandle(
  row: ResolveRow,
  fallbackProtocols?: unknown,
): Promise<ResolvedHandle> {
  const handle = row.handle!.toLowerCase()
  const domain = row.domain!.toLowerCase()
  const identityKey = row.identityKey!.toLowerCase()
  const display = formatHandCashHandle(handle, domain, { fullyQualified: true })
  const verdict = await verifyHandleCertificate(row.certificate, { handle, domain, identityKey })
  if (verdict.kind === 'refused') throw new HandleCertificateError(display, verdict.reason)
  const messagebox =
    typeof row.messagebox === 'string' && row.messagebox.trim()
      ? row.messagebox.trim().replace(/\/+$/, '')
      : null
  return {
    handle,
    domain,
    identityKey,
    certificate: verdict.certificate,
    walletCertificate: row.walletCertificate ?? null,
    display,
    messagebox,
    protocols: parseWalletProtocols(row.protocols ?? fallbackProtocols),
  }
}

function normalizeBase(url: string): string {
  return url.trim().replace(/\/+$/, '')
}

export function parseHandleInput(raw: string): { handle: string; domain: string | null } | null {
  const t = raw.trim()
  if (!t) return null

  // @$alice@example.com, $alice@example.com, or @alice@example.com
  let m =
    /^(?:@\$|[$@])([a-z0-9][a-z0-9._-]{0,62}[a-z0-9])@([a-z0-9.-]+\.[a-z]{2,})$/i.exec(t)
  if (m) return { handle: m[1]!.toLowerCase(), domain: m[2]!.toLowerCase() }

  // @$alice, $alice, or @alice
  m = /^(?:@\$|[$@])([a-z0-9][a-z0-9._-]{0,62}[a-z0-9])$/i.exec(t)
  if (m) return { handle: m[1]!.toLowerCase(), domain: null }

  // alice@example.com (paymail-shaped → handle grammar)
  m = /^([a-z0-9][a-z0-9._-]{0,62}[a-z0-9])@([a-z0-9.-]+\.[a-z]{2,})$/i.exec(t)
  if (m) return { handle: m[1]!.toLowerCase(), domain: m[2]!.toLowerCase() }

  // alice (bare local-part). Must start with a letter so P2PKH (`1…` / `3…`)
  // and identity keys (`02` / `03`) are never treated as handles.
  m = /^([a-z][a-z0-9._-]{0,62}[a-z0-9]|[a-z])$/i.exec(t)
  if (m) return { handle: m[1]!.toLowerCase(), domain: null }

  return null
}

/** Do not hit resolve until the local-part is long enough to be intentional. */
export const HANDLE_RESOLVE_MIN_LEN = 3
export const HANDLE_RESOLVE_DEBOUNCE_MS = 400

export function shouldResolveHandleInput(raw: string): boolean {
  const parsed = parseHandleInput(raw)
  if (!parsed) return false
  return parsed.handle.length >= HANDLE_RESOLVE_MIN_LEN
}

export type HandleResolveDebouncer = {
  cancel: () => void
  schedule: (
    raw: string,
    handlers: {
      onResolved: (resolved: ResolvedHandle) => void
      onError: (err: Error) => void
    },
  ) => void
}

/**
 * Debounced resolve — avoids 404 spam while the user is still typing `$al…`.
 * Recipient fields use `createPinnedHandleResolveDebouncer` (friends.ts), which
 * passes a resolver that applies the saved-friend pin.
 */
export function createHandleResolveDebouncer(
  debounceMs = HANDLE_RESOLVE_DEBOUNCE_MS,
  resolve: (raw: string) => Promise<ResolvedHandle> = resolveHandle,
): HandleResolveDebouncer {
  let timer: ReturnType<typeof setTimeout> | undefined
  let gen = 0

  return {
    cancel() {
      if (timer) clearTimeout(timer)
      timer = undefined
      gen += 1
    },
    schedule(raw, handlers) {
      if (timer) clearTimeout(timer)
      timer = undefined
      // Every new input retires the answer for the previous one, even input
      // too short to resolve.
      const myGen = ++gen
      const trimmed = raw.trim()
      if (!shouldResolveHandleInput(trimmed)) return
      timer = setTimeout(() => {
        timer = undefined
        void resolve(trimmed)
          .then((resolved) => {
            if (myGen !== gen) return
            handlers.onResolved(resolved)
          })
          .catch((err) => {
            if (myGen !== gen) return
            handlers.onError(err instanceof Error ? err : new Error(String(err)))
          })
      }, debounceMs)
    },
  }
}

/** The resolve host answered that no live binding exists; distinct from being unreachable. */
export class HandleNotFoundError extends Error {
  constructor(display: string) {
    super(`Handle ${display} not found`)
    this.name = 'HandleNotFoundError'
  }
}

export async function resolveHandle(
  raw: string,
  baseUrl = DEFAULT_METANET_HANDLES_BASE_URL,
): Promise<ResolvedHandle> {
  const parsed = parseHandleInput(raw)
  if (!parsed) throw new Error('Not a handle')
  const base = normalizeBase(baseUrl)

  const url = `${base}/.well-known/metanet-handles/resolve?handle=${encodeURIComponent(parsed.handle)}`
  const res = await fetch(url, {
    method: 'GET',
    headers: { Accept: 'application/json' },
    cache: 'no-store',
  })
  if (res.status === 404 || res.status === 410) {
    throw new HandleNotFoundError(formatHandCashHandle(parsed.handle, parsed.domain))
  }
  if (!res.ok) {
    const detail = (await res.text().catch(() => '')).slice(0, 120)
    throw new Error(`Handle resolve failed (${res.status})${detail ? `: ${detail}` : ''}`)
  }
  const data = (await res.json()) as ResolveRow
  if (!data.handle || !data.identityKey || !data.domain) {
    throw new Error('Invalid resolve response')
  }
  // The host answers for its own namespace only: a key for another handle, or
  // for `alice` when `alice@other.domain` was asked, would pay a stranger.
  if (data.handle.toLowerCase() !== parsed.handle) {
    throw new Error('Resolve answered for a different handle')
  }
  if (parsed.domain && data.domain.toLowerCase() !== parsed.domain) {
    throw new Error(
      `Handles on ${parsed.domain} are not served by this resolver (it serves ${data.domain.toLowerCase()})`,
    )
  }
  return certifiedHandle(data)
}

/**
 * Reverse lookup — identity key → claimed handle(s).
 *
 * Not in BRC-169 proper (spec is handle→key only). HandCash hosts it on
 * resolve `?identityKey=` and search `?q=<identityKey>` so apps that already
 * hold a proven key (Free Radio) can learn the bound handle silently.
 */
export async function resolveHandleByIdentityKey(
  identityKey: string,
  baseUrl = DEFAULT_METANET_HANDLES_BASE_URL,
): Promise<ResolvedHandle[]> {
  const key = identityKey.trim().toLowerCase()
  if (!/^(02|03)[0-9a-f]{64}$/.test(key)) {
    throw new Error('Not an identity key')
  }
  const base = normalizeBase(baseUrl)

  const url = `${base}/.well-known/metanet-handles/resolve?identityKey=${encodeURIComponent(key)}`
  const res = await fetch(url, {
    method: 'GET',
    headers: { Accept: 'application/json' },
    cache: 'no-store',
  })
  if (res.status === 404) return []
  if (!res.ok) {
    const detail = (await res.text().catch(() => '')).slice(0, 120)
    throw new Error(`Handle reverse resolve failed (${res.status})${detail ? `: ${detail}` : ''}`)
  }
  const data = (await res.json()) as ResolveRow & { handles?: ResolveRow[] }

  const rows = Array.isArray(data.handles)
    ? data.handles
    : data.handle
      ? [data]
      : []

  // A handle bound to some other key, or without a valid certificate, is not this key's handle.
  const settled = await Promise.allSettled(
    rows
      .filter((r) => r.handle && r.identityKey && r.domain && r.identityKey.toLowerCase() === key)
      .map((r) => certifiedHandle(r, data.protocols)),
  )
  return settled.flatMap((s) => (s.status === 'fulfilled' ? [s.value] : []))
}

const CHALLENGE_HEX_RE = /^[0-9a-f]{64}$/i
const LEGACY_PROOF_HEX_RE = /^[0-9a-f]{128}$/i

/** BRC-CLOUD refused or failed a claim; `code` and `reason` carry its own fields when sent. */
export class HandleClaimError extends Error {
  readonly status: number
  readonly code?: string
  readonly reason?: string

  constructor(message: string, status: number, code?: string, reason?: string) {
    super(message)
    this.name = 'HandleClaimError'
    this.status = status
    if (code) this.code = code
    if (reason) this.reason = reason
  }
}

/**
 * Validates and normalizes optional `legacyProof` + `challenge` claim arguments.
 * When `legacyProof` is provided, the caller must supply the exact 64-char hex
 * `challenge` that the legacy `m/2/0` key signed over.
 */
export function normalizeClaimProofArgs(args: {
  legacyProof?: unknown
  challenge?: unknown
}): { legacyProof?: string; challenge?: string } {
  let legacyProof: string | undefined
  let challenge: string | undefined

  if (args.legacyProof !== undefined) {
    if (typeof args.legacyProof !== 'string' || !LEGACY_PROOF_HEX_RE.test(args.legacyProof.trim())) {
      throw new HandleClaimError(
        'Invalid legacyProof (expected 128-char hex signature)',
        400,
        'legacy-proof-malformed',
      )
    }
    legacyProof = args.legacyProof.trim().toLowerCase()
    if (args.challenge === undefined || (typeof args.challenge === 'string' && !args.challenge.trim())) {
      throw new HandleClaimError(
        'A claim challenge is required when supplying legacyProof',
        400,
        'challenge-required',
      )
    }
  }

  if (args.challenge !== undefined) {
    if (typeof args.challenge !== 'string' || !CHALLENGE_HEX_RE.test(args.challenge.trim())) {
      throw new HandleClaimError(
        'Invalid claim challenge (expected 64-char hex)',
        400,
        'challenge-invalid',
      )
    }
    challenge = args.challenge.trim().toLowerCase()
  }

  return { legacyProof, challenge }
}

async function parseClaimErrorResponse(res: Response, label: string): Promise<HandleClaimError> {
  const raw = await res.text().catch(() => '')
  let detail = raw.slice(0, 160)
  let code: string | undefined
  let reason: string | undefined
  try {
    const body = JSON.parse(raw) as {
      error?: string | { code?: string; reason?: string; message?: string }
      message?: string
    }
    const err = body?.error
    if (typeof err === 'string') {
      detail = err
      code = err
    } else if (err && typeof err === 'object') {
      if (typeof err.code === 'string') code = err.code
      if (typeof err.reason === 'string') reason = err.reason
      detail = String(err.code || err.message || detail)
    } else if (typeof body?.message === 'string') {
      detail = body.message
    }
  } catch {
    /* keep raw slice */
  }
  return new HandleClaimError(
    `${label} (${res.status})${detail ? `: ${detail}` : ''}`,
    res.status,
    code,
    reason,
  )
}

/**
 * Signed claim: BRC-CLOUD issues a single-use challenge (2 minutes), then the
 * imported key signs the claim. A challenge is fetched per attempt unless the
 * caller already fetched one to sign a `legacyProof` over.
 */
export async function claimHandle(args: {
  handle: string
  identityKey: string
  /** The imported key that signs the claim; must match `identityKey`. */
  rootKeyHex: string
  /** Optional 128-char hex compact ECDSA signature from legacy `m/2/0` key over the claim preimage. */
  legacyProof?: string
  /** Single-use 64-char hex challenge from `POST /v1/claim/challenge`; required when `legacyProof` is set. */
  challenge?: string
  baseUrl?: string
}): Promise<{ display: string; certificate: HandleCertificate; walletCertificate: unknown }> {
  const { legacyProof, challenge: suppliedChallenge } = normalizeClaimProofArgs({
    legacyProof: args.legacyProof,
    challenge: args.challenge,
  })
  const base = normalizeBase(args.baseUrl || DEFAULT_METANET_HANDLES_BASE_URL)
  let challenge = suppliedChallenge
  if (!challenge) {
    const challengeRes = await fetch(`${base}/v1/claim/challenge`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', Accept: 'application/json' },
      body: JSON.stringify({ handle: args.handle, identityKey: args.identityKey }),
    })
    if (!challengeRes.ok) {
      throw await parseClaimErrorResponse(challengeRes, 'Handle claim challenge failed')
    }
    const parsed = (await challengeRes.json()) as { challenge?: unknown }
    if (typeof parsed.challenge !== 'string' || !parsed.challenge) {
      throw new Error('Handle claim challenge was not returned')
    }
    challenge = parsed.challenge
  }
  const claimBody: {
    handle: string
    identityKey: string
    challenge: string
    legacyProof?: string
  } = {
    handle: args.handle,
    identityKey: args.identityKey,
    challenge,
    ...(legacyProof ? { legacyProof } : {}),
  }
  const res = await signedIdentityFetch(args.rootKeyHex, 'handle-claim', `${base}/v1/claim`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', Accept: 'application/json' },
    body: JSON.stringify(claimBody),
  })
  if (!res.ok) {
    throw await parseClaimErrorResponse(res, 'Handle claim failed')
  }
  const data = (await res.json()) as ResolveRow & { display?: string }
  const certified = await certifiedHandle({
    ...data,
    handle: data.handle ?? args.handle,
    identityKey: data.identityKey ?? args.identityKey,
    domain: data.domain ?? HOME_HANDLE_DOMAIN,
  })
  if (certified.identityKey !== args.identityKey.toLowerCase()) {
    throw new Error('Handle claim answered for a different identity key')
  }
  return {
    display: data.display || certified.display,
    certificate: certified.certificate,
    walletCertificate: certified.walletCertificate,
  }
}
