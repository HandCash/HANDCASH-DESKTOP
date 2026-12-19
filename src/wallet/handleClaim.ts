import { errorText } from './errorText'
import { getActiveWallet } from './session'
import { storageRegistry } from '../storage/registry'

/**
 * BRC-169 cloud handle claim — separate from balance migration.
 *
 * Write methods (`claimCloudHandle`, `clearClaimedCloudHandle`) stay on the
 * HandCash migration allowlist. Read (`getClaimedCloudHandle`) is available to
 * any authenticated BRC-100 app — Free Radio and others hold an identity key
 * and need the bound handle without a second username field.
 *
 * On claim we keep the verified public certificate locally and
 * `acquireCertificate` the subject-encrypted copy (BRC-169 §4.6), so
 * `listCertificates` / `proveCertificate` answer the standards path.
 */
import { durableGetItem, durableRemoveItem, durableSetItem } from './durableStorage'
import { accountLocalKey, accountLocalKeyFor, type BoundAccountKeyScope } from './accountLocalKeys'

import {
  claimHandle,
  HandleClaimError,
  HandleNotFoundError,
  normalizeClaimProofArgs,
  resolveHandle,
} from './handleResolve'
import { BRC169_HANDLE_CERT_TYPE, HANDLE_CERTIFIERS } from './handleCertificate'
import { HOME_HANDLE_DOMAIN } from './handleDomain'
import { formatHandCashHandle, normalizeHandleName } from './handleFormat'
import { isMigrationOrigin } from './migration'
import { hasFirstPartyCapability, type VerifiedAppIdentity } from './appIdentityCert'

const STORAGE_KEY = storageRegistry.claimedHandle.key

export { BRC169_HANDLE_CERT_TYPE }

export type ClaimedHandleCertificate = {
  type?: string
  subject?: string
  certifier?: string
  serialNumber?: string | null
  fields?: Record<string, string>
  revocationOutpoint?: string | null
  signature?: string
  [key: string]: unknown
}

export type ClaimedHandleIptRef = {
  assetId: string
  outpoint: string
  txid: string
}

export type ClaimedHandleState = {
  handle: string
  display: string
  identityKey: string
  claimedAt: number
  /** Registry attestation — present after a successful claim / re-verify. */
  certificate?: ClaimedHandleCertificate | null
  /** On-chain 3D handle card IPT minted at claim time (embedded GLB + card image). */
  ipt?: ClaimedHandleIptRef | null
}

export function isHandleClaimWriteMethod(method: string): boolean {
  return method === 'claimCloudHandle' || method === 'clearClaimedCloudHandle'
}

export function isHandleClaimReadMethod(method: string): boolean {
  return method === 'getClaimedCloudHandle'
}

export function isHandleClaimMethod(method: string): boolean {
  return isHandleClaimWriteMethod(method) || isHandleClaimReadMethod(method)
}

/** Origins allowed to mint / clear a claim (transition fallback alongside HandCash-signed certs). */
export function isHandleClaimOrigin(origin: string | undefined): boolean {
  return isMigrationOrigin(origin)
}

/**
 * Identity-first authorization for first-party handle claim writes:
 * accepts a HandCash-signed app certificate carrying `handle-claim` from any
 * origin, falling back to the legacy HandCash host allowlist during transition.
 */
export function isAuthorizedHandleClaimCaller(
  origin: string | undefined,
  identity?: VerifiedAppIdentity,
): boolean {
  if (hasFirstPartyCapability(identity, 'handle-claim')) return true
  return isHandleClaimOrigin(origin)
}

const COMPRESSED_IDENTITY_KEY_RE = /^(02|03)[0-9a-f]{64}$/i

export type ClaimCloudHandleArgs = {
  handle: string
  /** Optional 128-char hex compact ECDSA signature from legacy `m/2/0` key over the claim preimage. */
  legacyProof?: string
  /** Single-use 64-char hex challenge from `POST /v1/claim/challenge`; required when `legacyProof` is set. */
  challenge?: string
  /** Optional compressed pubkey; refuses the claim if the active wallet identity does not match. */
  expectedIdentityKey?: string
  /** Optional BRC-CLOUD base URL override for handle claim & 3D card asset fetch. */
  baseUrl?: string
  /** Optional fetch implementation override (tests). */
  fetchImpl?: typeof fetch
  /** When true, fail the claim if minting the on-chain 3D handle card IPT fails. */
  requireCardIpt?: boolean
  /** Opt-out for callers that explicitly skip on-chain IPT minting. */
  skipCardIpt?: boolean
}

function normalizeCloudHandle(raw: string): string {
  const h = normalizeHandleName(raw)
  if (!/^[a-z0-9]([a-z0-9._-]{0,62}[a-z0-9])?$/.test(h)) {
    throw new HandleClaimError('Invalid handle', 400, 'malformed-handle')
  }
  return h
}

function asCertificate(raw: unknown): ClaimedHandleCertificate | null {
  if (!raw || typeof raw !== 'object') return null
  return raw as ClaimedHandleCertificate
}

type WalletHandleCertificate = {
  type: string
  serialNumber: string
  subject: string
  certifier: string
  revocationOutpoint: string
  fields: Record<string, string>
  signature: string
  keyringForSubject: Record<string, string>
}

function stringRecord(v: unknown): Record<string, string> | null {
  if (!v || typeof v !== 'object') return null
  const out: Record<string, string> = {}
  for (const [k, value] of Object.entries(v as Record<string, unknown>)) {
    if (typeof value !== 'string') return null
    out[k] = value
  }
  return out
}

/** The subject-encrypted copy, only when it names this wallet and the pinned certifier. */
function asWalletHandleCertificate(
  raw: unknown,
  identityKey: string,
): WalletHandleCertificate | null {
  if (!raw || typeof raw !== 'object') return null
  const row = raw as Record<string, unknown>
  const fields = stringRecord(row.fields)
  const keyringForSubject = stringRecord(row.keyringForSubject)
  const text = (k: string) => (typeof row[k] === 'string' ? (row[k] as string) : '')
  if (
    !fields ||
    !keyringForSubject ||
    text('type') !== BRC169_HANDLE_CERT_TYPE ||
    text('certifier').toLowerCase() !== HANDLE_CERTIFIERS[HOME_HANDLE_DOMAIN] ||
    text('subject').toLowerCase() !== identityKey.toLowerCase() ||
    !text('serialNumber') ||
    !text('revocationOutpoint') ||
    !text('signature')
  ) {
    return null
  }
  return {
    type: text('type'),
    serialNumber: text('serialNumber'),
    subject: text('subject').toLowerCase(),
    certifier: text('certifier').toLowerCase(),
    revocationOutpoint: text('revocationOutpoint'),
    fields,
    signature: text('signature'),
    keyringForSubject,
  }
}

const heldSerials = new Set<string>()

/**
 * Holds exactly the current handle certificate in wallet storage: acquires it
 * when missing and relinquishes any other serial from the handle certifier.
 * `null` relinquishes them all (the binding ended).
 */
async function syncHeldHandleCertificate(current: WalletHandleCertificate | null): Promise<void> {
  if (current && heldSerials.has(current.serialNumber)) return
  const wallet = getActiveWallet()?.wallet
  if (!wallet?.listCertificates) return
  const certifier = HANDLE_CERTIFIERS[HOME_HANDLE_DOMAIN]!
  try {
    const { certificates } = await wallet.listCertificates({
      certifiers: [certifier],
      types: [BRC169_HANDLE_CERT_TYPE],
      limit: 50,
    })
    let held = false
    for (const cert of certificates) {
      if (current && cert.serialNumber === current.serialNumber) {
        held = true
        continue
      }
      await wallet.relinquishCertificate({
        type: BRC169_HANDLE_CERT_TYPE,
        serialNumber: cert.serialNumber,
        certifier,
      })
    }
    if (current && !held) {
      await wallet.acquireCertificate({
        type: current.type,
        certifier: current.certifier,
        acquisitionProtocol: 'direct',
        fields: current.fields,
        serialNumber: current.serialNumber,
        revocationOutpoint: current.revocationOutpoint,
        signature: current.signature,
        keyringRevealer: 'certifier',
        keyringForSubject: current.keyringForSubject,
      })
    }
    if (current) heldSerials.add(current.serialNumber)
  } catch (err) {
    console.warn(
      '[handle-claim] certificate sync skipped',
      errorText(err),
    )
  }
}

export function readClaimedCloudHandle(): ClaimedHandleState | null {
  try {
    return parseClaimedHandle(durableGetItem(accountLocalKey(STORAGE_KEY)))
  } catch {
    return null
  }
}

/** Claim stored for any vault account, unlocked or not, when it names that account's key. */
export function claimedHandleForAccount(account: BoundAccountKeyScope): ClaimedHandleState | null {
  try {
    const claimed = parseClaimedHandle(durableGetItem(accountLocalKeyFor(STORAGE_KEY, account)))
    return claimed?.identityKey === account.identityKey.trim().toLowerCase() ? claimed : null
  } catch {
    return null
  }
}

function parseIptRef(raw: unknown): ClaimedHandleIptRef | null {
  if (!raw || typeof raw !== 'object') return null
  const r = raw as Record<string, unknown>
  if (typeof r.assetId !== 'string' || typeof r.outpoint !== 'string') return null
  const txid = typeof r.txid === 'string' ? r.txid : r.outpoint.replace('_', '.').split('.')[0] ?? ''
  if (!r.assetId || !r.outpoint || !txid) return null
  return { assetId: r.assetId, outpoint: r.outpoint, txid }
}

function parseClaimedHandle(raw: string | null): ClaimedHandleState | null {
  try {
    if (!raw) return null
    const parsed = JSON.parse(raw) as Partial<ClaimedHandleState>
    if (
      typeof parsed.handle !== 'string' ||
      typeof parsed.display !== 'string' ||
      typeof parsed.identityKey !== 'string' ||
      typeof parsed.claimedAt !== 'number'
    ) {
      return null
    }
    return {
      handle: parsed.handle,
      // The claim is always in the home namespace; older rows named another domain or the `$` form.
      display: formatHandCashHandle(parsed.handle, HOME_HANDLE_DOMAIN, { fullyQualified: true }),
      identityKey: parsed.identityKey.toLowerCase(),
      claimedAt: parsed.claimedAt,
      certificate: asCertificate(parsed.certificate),
      ...(parseIptRef(parsed.ipt) ? { ipt: parseIptRef(parsed.ipt) } : {}),
    }
  } catch {
    return null
  }
}

/** Claim for this wallet’s identity key, if any. */
export function claimedHandleForIdentity(
  identityKey: string | null | undefined,
): ClaimedHandleState | null {
  const claimed = readClaimedCloudHandle()
  if (!claimed || !identityKey) return null
  return claimed.identityKey === identityKey.trim().toLowerCase() ? claimed : null
}

const claimListeners = new Set<() => void>()

function notifyClaimListeners(): void {
  for (const fn of claimListeners) {
    try {
      fn()
    } catch {
      // ignore listener errors
    }
  }
}

/** Re-read when a claim lands (same session / after bridge mint). */
export function subscribeClaimedCloudHandle(listener: () => void): () => void {
  claimListeners.add(listener)
  return () => {
    claimListeners.delete(listener)
  }
}

export function getClaimedCloudHandlePayload(): ClaimedHandleState | null {
  return readClaimedCloudHandle()
}

/** Drop local claim cache (does not revoke on BRC-CLOUD). */
export function clearClaimedCloudHandlePayload(): { cleared: true } {
  durableRemoveItem(accountLocalKey(STORAGE_KEY))
  heldSerials.clear()
  void syncHeldHandleCertificate(null)
  notifyClaimListeners()
  return { cleared: true }
}

function persistClaim(state: ClaimedHandleState): void {
  durableSetItem(accountLocalKey(STORAGE_KEY), JSON.stringify(state))
  notifyClaimListeners()
}

/**
 * Return the local claim only if BRC-CLOUD still binds it to this identity.
 * Stale cache after an ops clear used to block reclaim and break $handle send.
 * Refreshes the stored certificate from the live resolve response.
 */
export async function getClaimedCloudHandleVerified(): Promise<ClaimedHandleState | null> {
  const local = readClaimedCloudHandle()
  if (!local) return null
  try {
    const resolved = await resolveHandle(`$${local.handle}`)
    if (resolved.identityKey.toLowerCase() !== local.identityKey.toLowerCase()) {
      clearClaimedCloudHandlePayload()
      return null
    }
    const next: ClaimedHandleState = {
      ...local,
      display: resolved.display || local.display,
      certificate: resolved.certificate,
    }
    if (JSON.stringify(next) !== JSON.stringify(local)) persistClaim(next)
    const walletCertificate = asWalletHandleCertificate(resolved.walletCertificate, local.identityKey)
    if (walletCertificate) void syncHeldHandleCertificate(walletCertificate)
    return next
  } catch (error) {
    // Only an answered "no such handle" ends the claim; an offline or failing
    // host says nothing about the binding.
    if (error instanceof HandleNotFoundError) {
      clearClaimedCloudHandlePayload()
      return null
    }
    return local
  }
}

let claimInFlight: Promise<ClaimedHandleState> | null = null
let claimInFlightKey: string | null = null
let claimBindingGeneration = 0

/** Do not share a pending claim promise across active vault accounts. */
export function rebindHandleClaimForAccount(): void {
  claimBindingGeneration += 1
  claimInFlight = null
  claimInFlightKey = null
  heldSerials.clear()
  notifyClaimListeners()
}

export async function claimCloudHandlePayload(args: ClaimCloudHandleArgs): Promise<ClaimedHandleState> {
  const active = getActiveWallet()
  if (!active) throw new HandleClaimError('Wallet locked', 503, 'WALLET_LOCKED')

  const handle = normalizeCloudHandle(args.handle)
  const activeIdentityKey = active.identityKey.toLowerCase()
  if (args.expectedIdentityKey !== undefined) {
    if (
      typeof args.expectedIdentityKey !== 'string' ||
      !COMPRESSED_IDENTITY_KEY_RE.test(args.expectedIdentityKey.trim())
    ) {
      throw new HandleClaimError('Invalid expectedIdentityKey', 400, 'malformed-identity-key')
    }
    if (args.expectedIdentityKey.trim().toLowerCase() !== activeIdentityKey) {
      throw new HandleClaimError(
        'Active wallet identity key does not match expectedIdentityKey',
        409,
        'IDENTITY_MISMATCH',
      )
    }
  }
  const { legacyProof, challenge } = normalizeClaimProofArgs({
    legacyProof: args.legacyProof,
    challenge: args.challenge,
  })

  const flightKey = JSON.stringify([activeIdentityKey, handle, challenge ?? '', legacyProof ?? ''])
  if (claimInFlight && claimInFlightKey === flightKey) return claimInFlight
  const bindingGeneration = claimBindingGeneration
  const pending = (async () => {
    const result = await claimHandle({
      handle,
      identityKey: active.identityKey,
      rootKeyHex: active.rootKeyHex,
      ...(legacyProof ? { legacyProof } : {}),
      ...(challenge ? { challenge } : {}),
      ...(args.baseUrl ? { baseUrl: args.baseUrl } : {}),
    })

    const state: ClaimedHandleState = {
      handle,
      display: result.display,
      identityKey: activeIdentityKey,
      claimedAt: Date.now(),
      certificate: result.certificate,
    }
    if (bindingGeneration !== claimBindingGeneration) {
      throw new HandleClaimError(
        'Active wallet account changed during handle claim',
        409,
        'IDENTITY_MISMATCH',
      )
    }
    persistClaim(state)
    const walletCertificate = asWalletHandleCertificate(result.walletCertificate, state.identityKey)
    if (walletCertificate) await syncHeldHandleCertificate(walletCertificate)
    const canMintIpt =
      args.skipCardIpt !== true &&
      typeof active.wallet?.createAction === 'function' &&
      typeof active.wallet?.signAction === 'function'
    if (canMintIpt) {
      try {
        const { mintHandleCardIpt } = await import('./bnt/handleCard')
        const minted = await mintHandleCardIpt({
          handle,
          identityKey: activeIdentityKey,
          ...(args.baseUrl ? { baseUrl: args.baseUrl } : {}),
          ...(args.fetchImpl ? { fetchImpl: args.fetchImpl } : {}),
        })
        if (bindingGeneration === claimBindingGeneration) {
          state.ipt = {
            assetId: minted.assetId,
            outpoint: minted.outpoint,
            txid: minted.txid,
          }
          persistClaim(state)
        }
      } catch (err) {
        if (args.requireCardIpt) throw err
        console.warn('[handle-claim] 3D handle card IPT mint skipped', errorText(err))
      }
    }
    return state
  })()
  claimInFlight = pending
  claimInFlightKey = flightKey
  try {
    return await pending
  } finally {
    if (claimInFlight === pending) {
      claimInFlight = null
      claimInFlightKey = null
    }
  }
}
