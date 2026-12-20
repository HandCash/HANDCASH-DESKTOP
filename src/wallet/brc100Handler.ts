import { errorText } from './errorText'
import { APP_VERSION } from '../version'
import { formatHandCashBrc263Version } from './brc263Version'
import { trustsLocalHandCashHosts } from './labs'
import { authorizeDeclaredFeature, authorizeActionLabels } from './featurePermissions'
import { dispatchEcpm, isEcpmRequest } from './ecpm'
import {
  enrichIdentityIssuance,
  finishIdentityIssuance,
  isIdentityIssuanceArgs,
  prepareUnsignedIssuance,
  releaseIdentityIssuance,
  type IssuanceAttestation,
} from './identityIssuance'
import { issuerProfileForKey, selectedPublicIdentityKey, signsIssuance } from './publicIdentities'
import {
  getWalletRuntime,
  runtimeIsCurrent,
  type WalletRuntime,
} from './walletRuntime'
import { Hash, Utils, type WalletInterface } from '@bsv/sdk'
import { isNetworkDisabled } from './networkPrefs'
import { fetchBlockHeaderForHeight } from './blockHeaders'
import { createFallbackChainTracker } from './chainTrackerFallback'
import {
  APP_SCOPED_IDENTITY_PROTOCOL,
  brc100Contract,
  isAppIdentityMode,
  type AppIdentityMode,
} from '../contracts/brc100'
import { brc100HandlerOwner } from '../contracts/brc100Handlers'
import { bumpBalanceAfterHeal, fetchFastBalanceSats, getActiveWallet } from './session'
import {
  connectedAppChannel,
  filterItemOutputsForOrigin,
  filterTokenOutputsForOrigin,
  gateOriginAccess,
  getAppIdentityMode,
  isActionMethod,
  isPublicMethod,
  isSilentAuthMethod,
  normalizeOrigin,
  noteInboundWalletRequest,
  requestActionApproval,
  requestBalanceReadApproval,
  requestItemViewApproval,
  requestTokenViewApproval,
  requestCountersignedViewApproval,
} from './permissions'
import { normalizeAppHost } from './appIdentity'
import {
  bridgeCallerHost,
  bridgeCallerPrincipal,
  bridgeOriginRefusalDescription,
  channelMayUseGrant,
  resolveBridgeCaller,
  resolveBrowserOrigin,
  type BridgeChannel,
} from './bridgeOrigin'
import {
  appAuthRefusalDescription,
  issueAppAuthChallenge,
  verifyAppAuthHandshake,
} from './appIdentityCert'
import { getAutoPaySettings, isBudgetedPayment, reserveApprovedPayment, settleAutoPayReservation, type AutoPayReservation } from './autoPay'
import {
  isTokenReceiveArgs,
  isItemBasket,
  isItemReceiveArgs,
  isThirdPartyOriginator,
  isTokenViewBasket,
  p1SatSpendIds,
  prepareItemBasketArgs,
  withCountersignedAssetTags,
  type CountersignedViewRequest,
  type ItemViewRequest,
  type TokenViewRequest,
} from './itemAccess'
import {
  extractInternalizedSats,
  extractSatsFromArgs,
  recordAppActivity,
  recordWalletEvent,
  WALLET_ACTIVITY_ORIGIN,
} from './appActivity'
import { scheduleHistoryBackupPush } from './deviceSync'
import { extractTxid } from './txExplorer'
import { COIN_INFO } from './coins/coinChains'
import {
  bridgeCoinChainOf,
  coinPaymentArgs,
  coinWalletOf,
  listCoinsFromReport,
  listSolCoinsFromReport,
  sendCoinsChain,
  sendCoinsResponseAsWithdrawLtc,
  sendCoinsResult,
  solSendCoinsResult,
  withdrawLtcAsSendCoins,
  type BridgeCoinChain,
} from './coinMethods'
import { cacheCreateActionBeef } from './beefCache'
import {
  bounceDepositFromCreateAction,
  bounceRefundUrl,
  continueTxBounceRefund,
} from './bounceContinuation'
import { announceCoinsReceived } from './receiveAnnounce'
import { addMarketOriginVerdictsAsync } from './marketInventory'
import {
  claimCloudHandlePayload,
  clearClaimedCloudHandlePayload,
  getClaimedCloudHandleVerified,
  isAuthorizedHandleClaimCaller,
  isHandleClaimWriteMethod,
} from './handleClaim'
import {
  HandleIssueError,
  issueHandleCertificate,
  walletHandleIssueDeps,
} from './handleIssuance'
import { HandleClaimError } from './handleResolve'
import {
  getLegacyAddressPayload,
  isAuthorizedMigrationCaller,
  isMigrationMethod,
  listMigrationTxids,
  openKeyRecoveryPayload,
  beginHandCashImport,
  completeHandCashImport,
} from './migration'
import {
  createCancelMarketListingAdvert,
  createMarketListingAdvert,
  createMarketPurchaseIntent,
  getMarketSettlementReceipt,
  getMarketSaleStatus,
  markMarketListingPublishFailed,
  markMarketListingPublished,
  MarketListingError,
  marketListingPreviewFromArgs,
  purchaseMarketListing,
  verifyMarketListingProvenance,
  type CreateMarketListingArgs,
} from './marketListing'
import { playWalletSound } from './soundService'
import { requestUnlockForBridge } from './walletHealth'
import { internalizeActionWithBroadcast } from './internalizeBroadcast'
import { signIdentityText } from './messageboxAuth'
import { assertOnlineForPayment } from './paymentPolicy'
import {
  assertSendableBalanceForReview,
  BRC_ACTION_FEE_BUFFER_SATS,
  isChangeChainingRequiredError,
  prepareBrcActionSpend,
  runExclusiveSpend,
} from './spendGuard'
import { moveActiveAccountForSpend, spendNeedsMove } from './spendAutoMove'
import { activeAccountSpendRefusal } from './vaultAccountHolding'
import { spendBlockedMessage } from './walletCoordinator'
import { withImmediateAppBroadcast } from './appCreateAction'
import { funnelAppSignedCheque } from './appSignedCheque'
import {
  isAlreadySpentInputError,
  keepChangeOfSignedTx,
  sealAfterAppCreateAction,
} from './staleOutputRelease'
import { isInsufficientFundsError } from './insufficientFunds'
import {
  bindPaymentProgressToAction,
  clearPaymentProgress,
  marketBusyCopy,
  setPaymentProgress,
} from './paymentProgress'
import {
  beginAction,
  bridgeActionId,
  dismissAction,
  liveAction,
} from './actionLifecycle'
import { validateWalletIdentityProofRequest } from './walletIdentityProof'
import { appendAppLog } from './appLog'
import { reservedKeyRefusal, type ReservedKeyRefusal } from './vaultAccounts'
import { looksLikeBnt } from './bnt/script'
import { isTokenFilingBasket } from './assetBaskets'
import { logBrc100Response, isQuietBrc100Success } from './diagnosticLog'
import {
  paintAfterCreateActionIssuance,
  paintAfterInternalizeItem,
} from './internalizeItemPaint'
import { flattenJsonError } from './errorText'
import { toDottedOutpoint } from './outpointFormat'
import {
  containsRetiredFungibleRequest,
  isRetiredFungibleBasket,
} from './retiredFungible'

/** One market mutation per method/item, even if a browser repeats its request. */
const inFlightMarketActions = new Set<string>()
const BRC_ACTION_PREFLIGHT_TIMEOUT_MS = 10_000

const IDENTITY_SCOPE_HEADER = 'x-handcash-identity-scope'
const ORIGIN_ACTION_LABEL_PREFIX = 'hc origin '
const ORIGIN_ACTION_LABEL_RE = /^hc origin [0-9a-f]{12}$/
const ORIGIN_BASKET_RE = /^app ([0-9a-f]{12}) (.+)$/
const SHARED_PROTECTED_BASKETS = new Set(['1sat', 'bntft', 'bntnft', 'iptft', 'iptnft'])
const FORBIDDEN_SECRET_JSON_KEY_RE =
  /"(?:privateKey|privKey|rootKeyHex|rootKey|secretKey|secretScalar|wif|xprv|tprv|mnemonic)"\s*:/i
const EXTENDED_PRIVKEY_RE = /(?<![A-Za-z0-9])(?:xprv|tprv)[1-9A-HJ-NP-Za-km-z]{20,}(?![A-Za-z0-9])/

export class Brc100PrivacyBoundaryError extends Error {
  readonly status: number
  readonly code: string
  constructor(status: number, code: string, message: string) {
    super(message)
    this.name = 'Brc100PrivacyBoundaryError'
    this.status = status
    this.code = code
  }
}

function headerCaseInsensitive(headers: Record<string, string>, name: string): string | undefined {
  const lower = name.toLowerCase()
  for (const [k, v] of Object.entries(headers)) {
    if (k.toLowerCase() === lower) return typeof v === 'string' ? v.trim() || undefined : undefined
  }
  return undefined
}

/** Deterministic 12-hex namespace tag for a normalized origin (idempotent). */
export function originNamespaceTag(origin: string): string {
  const key = normalizeOrigin(origin)
  const bytes = Utils.toArray(`handcash-origin-ns:${key}`, 'utf8')
  return Utils.toHex(Hash.sha256(bytes)).slice(0, 12)
}

/** Valid BRC-100 lowercase+space label stamping an action with its owning origin. */
export function originActionLabel(origin: string): string {
  return `${ORIGIN_ACTION_LABEL_PREFIX}${originNamespaceTag(origin)}`
}

/** Deterministic, idempotent BRC-43 keyID for an origin's pairwise identity key. */
export function pairwiseIdentityKeyId(origin: string): string {
  return `pairwise:${normalizeOrigin(origin)}`
}

/**
 * Resolve a custom basket name into an origin-isolated namespace.
 *
 * - Rejects reserved internal baskets (`default`, `change`, `admin*`, `specOp*`, empty).
 * - Passes wallet-gated shared asset baskets (`1sat`, `bntft`, `bntnft`, `iptft`, `iptnft`)
 *   through unchanged so their dedicated P-basket view gates enforce visibility.
 * - Namespaces custom app baskets as `app <12hex> <basket>`, idempotently for
 *   the caller's own prefix and refusing any foreign `app <other12hex> ...` prefix.
 */
export function originScopedBasketName(
  origin: string,
  basket: unknown,
): { ok: true; basket: string } | { ok: false; code: 'BASKET_ACCESS_DENIED'; description: string } {
  if (typeof basket !== 'string' || !basket.trim()) {
    return {
      ok: false,
      code: 'BASKET_ACCESS_DENIED',
      description: 'Third-party apps must name an explicit non-internal basket.',
    }
  }
  const normalized = basket.trim().toLowerCase()
  if (brc100Contract.isReservedInternalBasket(normalized)) {
    return {
      ok: false,
      code: 'BASKET_ACCESS_DENIED',
      description: 'Wallet-internal baskets and special operations are not accessible to connected apps.',
    }
  }
  if (SHARED_PROTECTED_BASKETS.has(normalized)) {
    return { ok: true, basket: normalized }
  }
  const tag = originNamespaceTag(origin)
  const match = ORIGIN_BASKET_RE.exec(normalized)
  if (match) {
    if (match[1] !== tag) {
      return {
        ok: false,
        code: 'BASKET_ACCESS_DENIED',
        description: 'Cannot access another application\'s isolated basket namespace.',
      }
    }
    return { ok: true, basket: normalized }
  }
  return { ok: true, basket: `app ${tag} ${normalized}`.slice(0, 300) }
}

function containsForbiddenSpecOpTag(tags: unknown): boolean {
  if (!Array.isArray(tags)) return false
  return tags.some((t) => brc100Contract.isInternalSpecOp(t))
}

function isForbiddenThirdPartyLabel(origin: string, label: unknown): boolean {
  if (typeof label !== 'string') return false
  const lower = label.trim().toLowerCase()
  if (!lower) return false
  if (brc100Contract.isInternalSpecOp(lower)) return true
  if (lower.startsWith('admin')) return true
  if (lower === 'handcash-consolidate' || lower.startsWith('handcash-consolidate-')) return true
  if (ORIGIN_ACTION_LABEL_RE.test(lower) && lower !== originActionLabel(origin)) return true
  return false
}

function validateThirdPartyLabels(origin: string, labels: unknown, code: 'ACTION_READ_DENIED' | 'ACTION_LABEL_DENIED'): void {
  if (!Array.isArray(labels)) return
  for (const label of labels) {
    if (isForbiddenThirdPartyLabel(origin, label)) {
      throw new Brc100PrivacyBoundaryError(
        403,
        code,
        'Requested action label is reserved or belongs to another application.',
      )
    }
  }
}

function stampOriginActionLabels(origin: string, args: unknown): unknown {
  const body =
    args && typeof args === 'object' && !Array.isArray(args)
      ? { ...(args as Record<string, unknown>) }
      : {}
  validateThirdPartyLabels(origin, body.labels, 'ACTION_LABEL_DENIED')
  const tag = originActionLabel(origin)
  const existing = Array.isArray(body.labels)
    ? body.labels.filter((l): l is string => typeof l === 'string')
    : []
  body.labels = existing.includes(tag) ? existing : [...existing, tag]
  return body
}

function scopeCreateActionForOrigin(origin: string, args: unknown): unknown {
  const body = stampOriginActionLabels(origin, args) as Record<string, unknown>
  if (Array.isArray(body.outputs)) {
    body.outputs = body.outputs.map((raw) => {
      if (!raw || typeof raw !== 'object') return raw
      const out = raw as Record<string, unknown>
      if (containsForbiddenSpecOpTag(out.tags)) {
        throw new Brc100PrivacyBoundaryError(
          403,
          'BASKET_ACCESS_DENIED',
          'Wallet-internal special operation tags are not allowed.',
        )
      }
      if (out.basket === undefined || out.basket === null) return raw
      const scoped = originScopedBasketName(origin, out.basket)
      if (!scoped.ok) {
        throw new Brc100PrivacyBoundaryError(403, scoped.code, scoped.description)
      }
      return { ...out, basket: scoped.basket }
    })
  }
  return body
}

function scopeInternalizeActionForOrigin(origin: string, args: unknown): unknown {
  const body = stampOriginActionLabels(origin, args) as Record<string, unknown>
  if (Array.isArray(body.outputs)) {
    body.outputs = body.outputs.map((raw) => {
      if (!raw || typeof raw !== 'object') return raw
      const out = raw as Record<string, unknown>
      const rem =
        out.insertionRemittance && typeof out.insertionRemittance === 'object'
          ? (out.insertionRemittance as Record<string, unknown>)
          : null
      if (!rem) return raw
      if (containsForbiddenSpecOpTag(rem.tags)) {
        throw new Brc100PrivacyBoundaryError(
          403,
          'BASKET_ACCESS_DENIED',
          'Wallet-internal special operation tags are not allowed.',
        )
      }
      if (rem.basket === undefined || rem.basket === null) return raw
      const scoped = originScopedBasketName(origin, rem.basket)
      if (!scoped.ok) {
        throw new Brc100PrivacyBoundaryError(403, scoped.code, scoped.description)
      }
      return { ...out, insertionRemittance: { ...rem, basket: scoped.basket } }
    })
  }
  return body
}

function scopeListOutputsForOrigin(origin: string, args: unknown): Record<string, unknown> {
  const body =
    args && typeof args === 'object' && !Array.isArray(args)
      ? { ...(args as Record<string, unknown>) }
      : {}
  if (containsForbiddenSpecOpTag(body.tags)) {
    throw new Brc100PrivacyBoundaryError(
      403,
      'BASKET_ACCESS_DENIED',
      'Wallet-internal special operation tags are not accessible to connected apps.',
    )
  }
  const scoped = originScopedBasketName(origin, body.basket)
  if (!scoped.ok) {
    throw new Brc100PrivacyBoundaryError(403, scoped.code, scoped.description)
  }
  body.basket = scoped.basket
  return body
}

function scopeListActionsForOrigin(origin: string, args: unknown): {
  scopedArgs: Record<string, unknown>
  callerAskedForLabels: boolean
  callerLabels: string[]
  labelQueryMode: 'any' | 'all'
} {
  const body =
    args && typeof args === 'object' && !Array.isArray(args)
      ? { ...(args as Record<string, unknown>) }
      : {}
  validateThirdPartyLabels(origin, body.labels, 'ACTION_READ_DENIED')
  const originTag = originActionLabel(origin)
  const callerLabels = Array.isArray(body.labels)
    ? body.labels.filter((l): l is string => typeof l === 'string' && l.trim().length > 0)
    : []
  const labelQueryMode = body.labelQueryMode === 'all' ? 'all' : 'any'
  const callerAskedForLabels = body.includeLabels === true
  const scopedArgs: Record<string, unknown> = {
    ...body,
    includeLabels: true,
    labels: callerLabels.length === 0 ? [originTag] : callerLabels,
  }
  return { scopedArgs, callerAskedForLabels, callerLabels, labelQueryMode }
}

/**
 * Strictly isolate `listActions` responses to actions owned by `origin`,
 * stripping internal origin tags, `customInstructions`, and rewriting
 * `totalActions` so wallet-wide activity counts never leak.
 */
export function filterActionsForOrigin(
  origin: string,
  result: unknown,
  callerAskedForLabels: boolean,
  callerLabels: readonly string[] = [],
  labelQueryMode: 'any' | 'all' = 'any',
): unknown {
  if (!result || typeof result !== 'object') return { totalActions: 0, actions: [] }
  const body = result as { totalActions?: number; actions?: unknown[] }
  if (!Array.isArray(body.actions)) return { ...body, totalActions: 0, actions: [] }
  const ownTag = originActionLabel(origin)
  const filtered: unknown[] = []
  for (const raw of body.actions) {
    if (!raw || typeof raw !== 'object') continue
    const action = raw as Record<string, unknown>
    const rawLabels = Array.isArray(action.labels)
      ? action.labels.filter((l): l is string => typeof l === 'string')
      : []
    const lowerLabels = rawLabels.map((l) => l.trim().toLowerCase())
    // Must carry this origin's ownership tag and no internal/foreign tags.
    if (!lowerLabels.includes(ownTag)) continue
    if (lowerLabels.some((l) => l === 'handcash-consolidate' || l.startsWith('handcash-consolidate-'))) continue
    if (lowerLabels.some((l) => ORIGIN_ACTION_LABEL_RE.test(l) && l !== ownTag)) continue

    const visibleLabels = rawLabels.filter((l) => !ORIGIN_ACTION_LABEL_RE.test(l.trim().toLowerCase()))
    if (callerLabels.length > 0) {
      const matchesCaller =
        labelQueryMode === 'all'
          ? callerLabels.every((want) => visibleLabels.includes(want))
          : callerLabels.some((want) => visibleLabels.includes(want))
      if (!matchesCaller) continue
    }

    const nextAction: Record<string, unknown> = { ...action }
    if (callerAskedForLabels) {
      nextAction.labels = visibleLabels
    } else {
      delete nextAction.labels
    }
    if (Array.isArray(nextAction.outputs)) {
      nextAction.outputs = nextAction.outputs.map((out) => {
        if (!out || typeof out !== 'object') return out
        const copy = { ...(out as Record<string, unknown>) }
        delete copy.customInstructions
        return copy
      })
    }
    filtered.push(nextAction)
  }
  return {
    ...body,
    totalActions: filtered.length,
    actions: filtered,
  }
}

/** Resolve optional negotiated identity scope (`account` | `pairwise`) from request body or header. */
function resolveRequestedIdentityMode(
  args: unknown,
  headers?: Record<string, string>,
): { ok: true; mode?: AppIdentityMode } | { ok: false; description: string } {
  const bodyRaw =
    args && typeof args === 'object' && !Array.isArray(args)
      ? (args as { identityScope?: unknown }).identityScope
      : undefined
  const headerRaw = headers ? headerCaseInsensitive(headers, IDENTITY_SCOPE_HEADER) : undefined
  const candidate = bodyRaw !== undefined ? bodyRaw : headerRaw
  if (candidate === undefined || candidate === null || candidate === '') {
    return { ok: true, mode: undefined }
  }
  const normalized = typeof candidate === 'string' ? candidate.trim().toLowerCase() : candidate
  if (!isAppIdentityMode(normalized)) {
    return {
      ok: false,
      description: 'identityScope must be "account" or "pairwise".',
    }
  }
  return { ok: true, mode: normalized }
}

/**
 * Effective identity mode for a third-party caller. A stored `pairwise` user
 * policy always wins over an app's request for `account`.
 */
export function resolveEffectiveIdentityMode(
  origin: string | undefined,
  requested?: AppIdentityMode,
): AppIdentityMode {
  if (!isThirdPartyOriginator(origin)) return 'account'
  if (getAppIdentityMode(origin) === 'pairwise') return 'pairwise'
  if (requested === 'pairwise') return 'pairwise'
  return 'account'
}

/**
 * Outbound response privacy guard: detects any active root key scalar,
 * forbidden secret JSON key, or extended private key before a BRC-100 HTTP
 * response can leave the wallet.
 */
export function detectPrivateScalarLeak(
  body: string,
  activeRootKeyHex?: string,
): 'active-root-key' | 'forbidden-secret-field' | 'extended-private-key' | null {
  const root = typeof activeRootKeyHex === 'string' ? activeRootKeyHex.trim().toLowerCase() : ''
  if (/^[0-9a-f]{64}$/.test(root) && body.toLowerCase().includes(root)) {
    return 'active-root-key'
  }
  if (FORBIDDEN_SECRET_JSON_KEY_RE.test(body)) {
    return 'forbidden-secret-field'
  }
  if (EXTENDED_PRIVKEY_RE.test(body)) {
    return 'extended-private-key'
  }
  return null
}

/** BRC-230 catalog packs live on `feature/brc-230-index-expansion`, not this release. */
const RETIRED_INDEX_EXPANSION_METHODS = new Set([
  'installIndexExpansion',
  'listIndexExpansions',
  'removeIndexExpansion',
  'syncIndexExpansion',
  'listIndexExpansionEntries',
  'overlayLookup',
])

function isRetiredIndexBasket(basket: unknown): boolean {
  if (typeof basket !== 'string') return false
  const t = basket.trim().toLowerCase()
  return t === 'index' || t.startsWith('p index ')
}

function indexExpansionUnavailable(): { status: number; body: string } {
  return {
    status: 404,
    body: JSON.stringify({
      status: 'error',
      code: 'INDEX_EXPANSION_UNAVAILABLE',
      description: 'Index expansion packs are not in this wallet release.',
    }),
  }
}

async function assertBrcActionFundsAvailable(amountSats: number): Promise<void> {
  if (!(amountSats > 0)) return
  let timer: ReturnType<typeof setTimeout> | undefined
  try {
    await Promise.race([
      assertSendableBalanceForReview(
        amountSats + BRC_ACTION_FEE_BUFFER_SATS,
      ),
      new Promise<never>((_, reject) => {
        timer = setTimeout(() => {
          const error = new Error(
            'Wallet balance check timed out. No transaction was created.',
          )
          ;(error as Error & { code: string }).code =
            'WALLET_BALANCE_TIMEOUT'
          reject(error)
        }, BRC_ACTION_PREFLIGHT_TIMEOUT_MS)
      }),
    ])
  } finally {
    if (timer != null) clearTimeout(timer)
  }
}

/** Map spend / broadcast failures to stable BRC-100 codes for app clients. */
function brcSpendErrorCode(err: unknown): {
  status: number
  code: string
  description: string
} {
  const description = errorText(err)
  const code =
    err && typeof err === 'object' ? (err as { code?: unknown }).code : undefined
  if (code === 'WALLET_BALANCE_TIMEOUT') {
    return { status: 503, code: 'WALLET_BALANCE_TIMEOUT', description }
  }
  if (code === 'INPUTS_UNVERIFIED') {
    return { status: 503, code: 'INPUTS_UNVERIFIED', description }
  }
  if (code === 'SPEND_REGION_ABANDONED') {
    // Region freed while the toolbox call was still outstanding — not a balance
    // problem. Mapping this to INSUFFICIENT_OR_STALE_FUNDS made demo buys look
    // like the wallet was empty.
    return { status: 503, code: 'SPEND_REGION_ABANDONED', description }
  }
  if (/offline/i.test(description)) {
    return { status: 503, code: 'OFFLINE_PAYMENTS_DISABLED', description }
  }
  if (isChangeChainingRequiredError(err) || /chains unconfirmed change/i.test(description)) {
    return { status: 400, code: 'CHANGE_CHAINING_REQUIRED', description }
  }
  if (isAlreadySpentInputError(err)) {
    return { status: 400, code: 'DOUBLE_SPENT', description }
  }
  if (isInsufficientFundsError(err) || /insufficient balance/i.test(description)) {
    return { status: 400, code: 'INSUFFICIENT_FUNDS', description }
  }
  return { status: 400, code: 'INSUFFICIENT_OR_STALE_FUNDS', description }
}

function marketOutpointFromArgs(args: unknown): string {
  if (args && typeof args === 'object' && !Array.isArray(args)) {
    const body = args as {
      outpoint?: unknown
      offerId?: unknown
      offer?: { offerId?: unknown }
      give?: { tokenId?: unknown }
      assetId?: unknown
    }
    const top = String(
      body.outpoint ?? body.offerId ?? body.offer?.offerId ?? body.give?.tokenId ?? body.assetId ?? '',
    ).trim().toLowerCase()
    if (top) return top
  }
  return marketListingPreviewFromArgs(args)?.itemOutpoint?.toLowerCase() ?? ''
}

function marketActionKey(method: string, args: unknown): string {
  return `${method}:${marketOutpointFromArgs(args)}`
}

/**
 * Let React commit the permission → processing projection before wallet work.
 *
 * Resolving a permission wakes the suspended request in a microtask. Some
 * provenance and BEEF operations perform meaningful synchronous work before
 * their first await; without a frame boundary the renderer can remain painted
 * as "Approving…" even though approval already succeeded.
 */
function yieldForPermissionProjection(): Promise<void> {
  // A hidden wallet has nothing to repaint. More importantly, Chromium may
  // suspend requestAnimationFrame while the app is obscured; transaction
  // processing must never wait for the window to become visible again.
  if (typeof document !== 'undefined' && document.hidden) {
    return Promise.resolve()
  }
  return new Promise((resolve) => {
    if (typeof requestAnimationFrame !== 'function') {
      setTimeout(resolve, 0)
      return
    }
    let settled = false
    const finish = () => {
      if (settled) return
      settled = true
      resolve()
    }
    requestAnimationFrame(finish)
    setTimeout(finish, 50)
  })
}

type HttpRequestEvent = {
  method: string
  path: string
  headers: Record<string, string>
  body: string
  request_id: number
  /** Set by the Mobile shell for app-tab calls whose origin the WebView vouched for. */
  channel?: 'in-app'
}

function methodFromPath(path: string): string {
  return path.replace(/^\//, '').split('?')[0] || ''
}

function normalizeOutpoint(value: unknown): string | null {
  if (typeof value !== 'string') return null
  const normalized = toDottedOutpoint(value)
  return /^[0-9a-f]{64}\.\d+$/.test(normalized) ? normalized : null
}

/**
 * Bind every BRC-165-shaped id label (`p 1sat input id`)
 * to exactly one held row of its storage basket and to an input in this
 * action. This prevents a label approval from authorizing a different spend
 * set than the row the user saw.
 */
async function verifyHeldRowSpendLabels(
  wallet: WalletInterface,
  args: unknown,
  ids: string[],
  basket: '1sat',
): Promise<void> {
  if (ids.length === 0) return
  const body = args && typeof args === 'object' && !Array.isArray(args)
    ? (args as { inputs?: unknown[] })
    : {}
  const actionInputs = new Set(
    (body.inputs ?? []).flatMap((raw) => {
      if (!raw || typeof raw !== 'object') return []
      const outpoint = normalizeOutpoint((raw as { outpoint?: unknown }).outpoint)
      return outpoint ? [outpoint] : []
    }),
  )
  for (const id of ids) {
    const listed = await wallet.listOutputs({
      basket,
      tags: [`id:${id}`],
      tagQueryMode: 'all',
      limit: 2,
      include: 'locking scripts',
      includeTags: true,
      seekPermission: false,
    })
    if (listed.outputs.length !== 1) {
      throw new Error(`Held-row id "${id}" does not resolve to exactly one ${basket} row`)
    }
    const row = listed.outputs[0]!
    if ((row.tags ?? []).includes('bnt') || (row.lockingScript && looksLikeBnt(row.lockingScript))) {
      throw new Error(`Held-row id "${id}" is a BNT output; BNT moves only through transferBntAsset`)
    }
    const heldOutpoint = normalizeOutpoint(listed.outputs[0]?.outpoint)
    if (!heldOutpoint || !actionInputs.has(heldOutpoint)) {
      throw new Error(`Held-row id "${id}" is not an input in this action`)
    }
  }
}

const BNT_TOKEN_FILING = 'bntft'
const BNT_ITEM_FILING = 'bntnft'
const IPT_TOKEN_FILING = 'iptft'
const IPT_ITEM_FILING = 'iptnft'
const BNT_INPUT_PAGE = 1000
const TOKEN_FILING_BASKETS: readonly string[] = [
  BNT_TOKEN_FILING,
  BNT_ITEM_FILING,
  IPT_TOKEN_FILING,
  IPT_ITEM_FILING,
]

/**
 * The first app input that is a wallet BNT or IPT row, or null. An app cannot
 * sign for one, but naming it would still reserve the holder's output.
 */
export async function bntInputOf(wallet: WalletInterface, args: unknown): Promise<string | null> {
  const inputs = args && typeof args === 'object' && !Array.isArray(args)
    ? ((args as { inputs?: unknown[] }).inputs ?? [])
    : []
  const wanted = new Set(
    inputs.flatMap((raw) => {
      if (!raw || typeof raw !== 'object') return []
      const outpoint = normalizeOutpoint((raw as { outpoint?: unknown }).outpoint)
      return outpoint ? [outpoint] : []
    }),
  )
  if (wanted.size === 0) return null
  for (const basket of TOKEN_FILING_BASKETS) {
    for (let offset = 0; ; offset += BNT_INPUT_PAGE) {
      const page = await wallet.listOutputs({ basket, limit: BNT_INPUT_PAGE, offset, seekPermission: false })
      for (const row of page.outputs ?? []) {
        const outpoint = normalizeOutpoint(row.outpoint)
        if (outpoint && wanted.has(outpoint)) return outpoint
      }
      if ((page.outputs ?? []).length < BNT_INPUT_PAGE) break
    }
  }
  return null
}

/**
 * Run an app spend, freeing change held behind an unfinished app parent first
 * if the toolbox cannot fund it.
 *
 * Toolbox funding only draws on outputs whose parent transaction is
 * `completed` / `unproven` / `sending`. An app that signs with `noSend` and
 * never finalizes leaves that parent `nosend`, which hides the wallet's whole
 * managed change from the next payment while the balance still shows it — the
 * "insufficient funds on a funded wallet" refusal. The heal only touches
 * parents the network has already accepted, so this cannot chain an
 * unbroadcast transaction; a genuine shortfall still refuses, unchanged.
 */
async function dispatchAppActionFundedFromHeldChange(
  wallet: WalletInterface,
  method: string,
  args: unknown,
  originator?: string,
): Promise<unknown> {
  try {
    return await dispatchWalletMethod(wallet, method, args, originator)
  } catch (err) {
    if (!isInsufficientFundsError(err)) throw err
    const { healAppHeldChange } = await import('./staleOutputRelease')
    const freed = await healAppHeldChange()
    if (freed <= 0) throw err
    console.info(
      `[brc100] retrying ${method} after freeing ${freed} app-held parent(s)`,
    )
    setPaymentProgress('signing', 'Signing…', null, 'Working…')
    return dispatchWalletMethod(wallet, method, args, originator)
  }
}

const RESERVED_KEY_REFUSALS: Record<ReservedKeyRefusal, string> = {
  'account-protocol': 'Protocol "account" is reserved for the wallet (BRC-208)',
  'asset-protocol': 'This protocol holds asset custody keys; assets move only through wallet methods',
  'admin-protocol': 'Protocols starting with "admin" are reserved for the wallet (BRC-44)',
  'permission-scheme': 'This wallet does not support that "p" permission scheme (BRC-98)',
  'self-linkage': 'The wallet does not reveal linkage with itself (BRC-208)',
}

function reservedKeyRefusalDescription(refusal: ReservedKeyRefusal): string {
  return RESERVED_KEY_REFUSALS[refusal]
}

/** Sats-equivalent an approved coin payment counts against the app's budget; null when no price can count it. */
async function coinApprovedBudgetSats(chain: BridgeCoinChain, args: unknown): Promise<number | null> {
  const raw = String((args as { amount?: unknown } | null)?.amount ?? '')
  if (!/^\d+$/.test(raw) || BigInt(raw) <= 0n) return 0
  const { coinBudgetSats, solBudgetSats } = await import('./coins/budget')
  const units = BigInt(raw)
  const budgetOf = chain === 'sol' ? () => solBudgetSats(units) : () => coinBudgetSats(chain, units)
  const counted = budgetOf()
  if (counted != null) return counted
  await refreshCoinPrices(chain)
  return budgetOf()
}

/** Sats-equivalent an approved USDC payment counts against the app's budget; null without a BSV price. */
async function usdcApprovedBudgetSats(args: unknown): Promise<number | null> {
  const body = (args ?? {}) as { amount?: unknown; litoshi?: unknown }
  const raw = String(body.amount ?? body.litoshi ?? '')
  if (!/^\d+$/.test(raw) || BigInt(raw) <= 0n) return 0
  const { usdcBudgetSats } = await import('./coins/budget')
  const atoms = BigInt(raw)
  const counted = usdcBudgetSats(atoms)
  if (counted != null) return counted
  await refreshBsvPrice()
  return usdcBudgetSats(atoms)
}

/** What an approved app payment counts against its budget, whatever it pays in (BSV, a native coin, SOL or USDC). */
function approvedBudgetSats(method: string, coinChain: BridgeCoinChain | null, args: unknown): Promise<number | null> {
  if (coinChain) return coinApprovedBudgetSats(coinChain, args)
  if (method === 'sendArcUsd') return usdcApprovedBudgetSats(args)
  return Promise.resolve(extractSatsFromArgs(method, args))
}

async function refreshBsvPrice(): Promise<void> {
  const { refreshUsdPerBsv } = await import('./fx')
  await refreshUsdPerBsv().catch(() => null)
}

/** Both prices a coin payment is valued with; cached results return at once. */
async function refreshCoinPrices(chain: BridgeCoinChain): Promise<void> {
  const [{ refreshBsvMarket }, { refreshUsdPerBsv }] = await Promise.all([import('./bsvMarket'), import('./fx')])
  await Promise.all([refreshUsdPerBsv(), refreshBsvMarket(false, chain)].map(p => p.catch(() => null)))
}

const HOLDING_GUARDED_BRC100_METHODS: ReadonlySet<string> = new Set([
  'createSignature',
  'createHmac',
  'encrypt',
  'decrypt',
  'acquireCertificate',
  'proveCertificate',
  'relinquishCertificate',
  'relinquishOutput',
  'abortAction',
  'revealCounterpartyKeyLinkage',
  'revealSpecificKeyLinkage',
  'createAdminIdentityProof',
  'claimCloudHandle',
  'clearClaimedCloudHandle',
  'beginHandCashImport',
  'completeHandCashImport',
  'createMarketPurchaseIntent',
  'executeArcUsdcFractionalize',
  'executeArcUsdcRedeem',
  'issueHandle',
])

async function runHeldBrc100Signing<T>(
  active: { identityKey: string; accountIndex?: number; vaultMaster?: import('./vaultMaster').VaultMaster | null },
  fn: () => Promise<T>,
): Promise<T> {
  const refusal = activeAccountSpendRefusal(active as Parameters<typeof activeAccountSpendRefusal>[0])
  if (refusal) {
    if (spendNeedsMove(refusal) && active.vaultMaster) {
      await moveActiveAccountForSpend({
        identityKey: active.identityKey,
        accountIndex: active.accountIndex ?? 0,
        vaultMaster: active.vaultMaster,
      })
    } else {
      throw new Error(refusal)
    }
  }
  return runExclusiveSpend(fn, undefined, { promote: false })
}

export async function dispatchWalletMethod(
  wallet: WalletInterface,
  method: string,
  args: unknown,
  originator?: string,
): Promise<unknown> {
  const runtime = getWalletRuntime()
  if (originator && runtime?.instance.wallet === wallet) await authorizeActionLabels(runtime, method, args, normalizeOrigin(originator))

  if (isEcpmRequest(method, args)) return dispatchEcpm(wallet, args, normalizeOrigin(originator))

  const refusal = reservedKeyRefusal(method, args, getWalletRuntime()?.instance?.identityKey)
  if (refusal) {
    appendAppLog(
      'warn',
      `[brc100] refused ${method} from ${normalizeOrigin(originator) || 'unknown origin'}: ${refusal}`,
    )
    throw new Error(reservedKeyRefusalDescription(refusal))
  }

  switch (method) {
    case 'createAdminIdentityProof': {
      const origin = normalizeOrigin(originator)
      const isLocal = origin === 'localhost' || origin === '127.0.0.1'
      if (
        origin !== 'handcash.io' &&
        origin !== 'brc-cloud.bcryderman.workers.dev' &&
        !(isLocal && trustsLocalHandCashHosts())
      ) {
        throw new Error(
          'Operations identity proofs are restricted to HandCash.' +
            (isLocal && !trustsLocalHandCashHosts()
              ? ' Enable Settings → Labs → Local HandCash hosts to test from localhost.'
              : ''),
        )
      }
      const request =
        args && typeof args === 'object' && !Array.isArray(args)
          ? (args as { challengeId?: unknown; challenge?: unknown })
          : {}
      const challengeId =
        typeof request.challengeId === 'string' ? request.challengeId.trim() : ''
      const challenge =
        typeof request.challenge === 'string' ? request.challenge.trim() : ''
      if (!/^[0-9a-f]{32}$/i.test(challengeId) || !challenge || challenge.length > 2048) {
        throw new Error('Invalid operations login challenge')
      }
      let parsed: {
        domain?: unknown
        version?: unknown
        origin?: unknown
        issuedAt?: unknown
        expiresAt?: unknown
        purpose?: unknown
      }
      try {
        parsed = JSON.parse(challenge) as typeof parsed
      } catch {
        throw new Error('Invalid operations login challenge')
      }
      const now = Date.now()
      const challengeOrigin =
        typeof parsed.origin === 'string' ? normalizeOrigin(parsed.origin) : ''
      if (
        parsed.domain !== 'handcash-ops-login' ||
        parsed.version !== 1 ||
        challengeOrigin !== origin ||
        !Number.isSafeInteger(parsed.issuedAt) ||
        !Number.isSafeInteger(parsed.expiresAt) ||
        Number(parsed.expiresAt) <= now ||
        Number(parsed.expiresAt) - Number(parsed.issuedAt) > 5 * 60_000 ||
        parsed.purpose !== 'Sign in to HandCash transaction operations'
      ) {
        throw new Error('Invalid or expired operations login challenge')
      }
      const active = (getWalletRuntime()?.instance ?? null)
      if (!active?.rootKeyHex) throw new Error('Wallet locked')
      return signIdentityText(active.rootKeyHex, challenge)
    }
    case 'getLegacyAddress':
      return getLegacyAddressPayload()
    case 'refreshLegacyAddress': {
      // App-driven ingest writes wallet state with no pending review, so the
      // bridge refuses it; Refresh stays a wallet-owned action and migration
      // continues through the reviewed keys-only import.
      appendAppLog('warn', `[migrate] refused refreshLegacyAddress from ${normalizeOrigin(originator) || 'unknown origin'}`)
      const refused = new Error(
        'Refreshing the wallet from an app is no longer available. Use Refresh in HandCash, or migrate with the reviewed key import.',
      ) as Error & { code: string }
      refused.code = 'MIGRATION_PENDING_REVIEW_UNAVAILABLE'
      throw refused
    }
    case 'listMigrationTxids':
      return listMigrationTxids()
    case 'openKeyRecovery':
      appendAppLog('info', `[migrate] key recovery opened by ${normalizeOrigin(originator) || 'unknown origin'}`)
      return openKeyRecoveryPayload(
        args && typeof args === 'object' && !Array.isArray(args) ? (args as { hints?: unknown }) : undefined,
      )
    case 'beginHandCashImport':
      return beginHandCashImport(originator ?? '')
    case 'completeHandCashImport':
      return completeHandCashImport(originator ?? '', args)
    case 'createMarketListingAdvert':
      return createMarketListingAdvert((args ?? {}) as CreateMarketListingArgs)
    case 'createMarketPurchaseIntent':
      return createMarketPurchaseIntent(
        (args ?? {}) as Parameters<typeof createMarketPurchaseIntent>[0]
      )
    case 'verifyMarketListingProvenance':
      return verifyMarketListingProvenance(
        (args ?? {}) as Parameters<typeof verifyMarketListingProvenance>[0],
      )
    case 'purchaseMarketListing':
      return purchaseMarketListing(
        (args ?? {}) as Parameters<typeof purchaseMarketListing>[0],
      )
    case 'getMarketSettlementReceipt':
      return getMarketSettlementReceipt(
        (args ?? {}) as Parameters<typeof getMarketSettlementReceipt>[0],
      )
    case 'createCancelMarketListingAdvert':
      return createCancelMarketListingAdvert(
        (args ?? {}) as Parameters<typeof createCancelMarketListingAdvert>[0],
      )
    case 'getMarketListingStatus':
      return getMarketSaleStatus(
        (args ?? {}) as Parameters<typeof getMarketSaleStatus>[0],
      )
    case 'markMarketListingPublishFailed':
      markMarketListingPublishFailed(
        (args ?? {}) as { txid?: string; reason?: string },
      )
      return { ok: true }
    case 'markMarketListingPublished':
      return markMarketListingPublished((args ?? {}) as { txid?: string })
    case 'issueBntAsset':
      return (await import('./bnt/wallet')).issueBntAsset(
        (args ?? {}) as Parameters<typeof import('./bnt/wallet').issueBntAsset>[0],
      )
    case 'mintBntAsset':
      return (await import('./bnt/wallet')).mintBntAsset(
        (args ?? {}) as Parameters<typeof import('./bnt/wallet').mintBntAsset>[0],
      )
    case 'transferBntAsset':
      return (await import('./bnt/wallet')).transferBntAsset(
        (args ?? {}) as Parameters<typeof import('./bnt/wallet').transferBntAsset>[0],
      )
    case 'listBntAssets': {
      // A backed token never leaves its issuer and Litecoin is held natively, so a backed one is a retired wLTC record, not value.
      const { assets } = await (await import('./bnt/wallet')).listBntAssets()
      return { assets: assets.filter((a) => !a.backedBy) }
    }
    case 'getLtcDepositAddress':
      return (await import('./ltc/ltcWallet')).ltcAddressForApp()
    case 'listLtcDeposits':
      return (await import('./ltc/ltcWallet')).listLtcForApp()
    case 'getCoinAddress': {
      const chain = bridgeCoinChainOf(args)
      if (chain === 'sol') {
        const { solanaWallet } = await import('./solana')
        return { chain: 'sol', address: solanaWallet.getAddress() }
      }
      return { chain, ...(await coinWalletOf(chain)).addressForApp() }
    }
    case 'listCoins': {
      const chain = bridgeCoinChainOf(args)
      if (chain === 'sol') {
        const { solanaWallet } = await import('./solana')
        return listSolCoinsFromReport(await solanaWallet.refresh())
      }
      const [coins, { depositCount }] = await Promise.all([coinWalletOf(chain), import('./coins/depositPhase')])
      return listCoinsFromReport(chain, await coins.refresh(), (phase) => depositCount(chain, phase))
    }
    case 'listAssetProfiles':
      return (await import('./assetProfiles')).listAssetProfiles()
    case 'sendCoins': {
      const chain = bridgeCoinChainOf(args)
      if (chain === 'sol') {
        const { solanaWallet } = await import('./solana')
        const body = args && typeof args === 'object' && !Array.isArray(args) ? (args as Record<string, unknown>) : {}
        const sent = await solanaWallet.sendSol(
          { address: body.address, amount: body.amount, identityKey: body.identityKey },
          { origin: originator },
        )
        return solSendCoinsResult(sent, args)
      }
      return sendCoinsResult(chain, await (await coinWalletOf(chain)).send(coinPaymentArgs(args), { origin: originator }), args)
    }
    case 'getArcUsdAddress': {
      const { arcUsdWallet } = await import('./arcUsdc')
      return { chain: 'arc-usd', ...arcUsdWallet.addressForApp() }
    }
    case 'listArcUsd': {
      const { arcUsdWallet } = await import('./arcUsdc')
      const report = await arcUsdWallet.refresh()
      return {
        chain: 'arc-usd',
        address: report.address,
        balance: report.balance.spendable,
        locked: report.balance.confirming,
      }
    }
    case 'sendArcUsd': {
      const { arcUsdWallet } = await import('./arcUsdc')
      const body = args && typeof args === 'object' && !Array.isArray(args) ? (args as Record<string, unknown>) : {}
      const paid = await arcUsdWallet.send(
        { address: body.address, amount: body.amount ?? body.litoshi },
        { origin: originator },
      )
      return { chain: 'arc-usd', txid: paid.txid, amount: paid.amount, fee: paid.fee, status: paid.status }
    }
    case 'planArcUsdcFractionalize': {
      const { planFractionalize, arcUsdcLabEnabled } = await import('./arcUsdc')
      if (!arcUsdcLabEnabled()) {
        throw new Error('ARC_USDC_LAB: turn on Settings → Labs → Wrap USDC (Arc) on this device first')
      }
      const body = args && typeof args === 'object' && !Array.isArray(args) ? (args as Record<string, unknown>) : {}
      return planFractionalize({
        chainId: Number(body.chainId),
        txHash: String(body.txHash ?? ''),
        logIndex: Number(body.logIndex),
        atoms: String(body.atoms ?? ''),
        ...(typeof body.tokenAddress === 'string' ? { tokenAddress: body.tokenAddress } : {}),
      })
    }
    case 'planArcUsdcRedeem': {
      const { planRedeem, arcUsdcLabEnabled } = await import('./arcUsdc')
      if (!arcUsdcLabEnabled()) {
        throw new Error('ARC_USDC_LAB: turn on Settings → Labs → Wrap USDC (Arc) on this device first')
      }
      const body = args && typeof args === 'object' && !Array.isArray(args) ? (args as Record<string, unknown>) : {}
      return planRedeem({
        chainId: Number(body.chainId),
        atoms: String(body.atoms ?? ''),
        to: String(body.to ?? ''),
      })
    }
    case 'executeArcUsdcFractionalize': {
      const { executeFractionalize } = await import('./arcUsdc')
      const body = args && typeof args === 'object' && !Array.isArray(args) ? (args as Record<string, unknown>) : {}
      return await executeFractionalize({
        chainId: Number(body.chainId),
        txHash: String(body.txHash ?? ''),
        logIndex: Number(body.logIndex),
        atoms: String(body.atoms ?? ''),
        ...(typeof body.tokenAddress === 'string' ? { tokenAddress: body.tokenAddress } : {}),
      })
    }
    case 'executeArcUsdcRedeem': {
      const { executeRedeem } = await import('./arcUsdc')
      const body = args && typeof args === 'object' && !Array.isArray(args) ? (args as Record<string, unknown>) : {}
      return await executeRedeem({
        chainId: Number(body.chainId),
        atoms: String(body.atoms ?? ''),
        to: String(body.to ?? ''),
      })
    }
    case 'listArcUsdcWrapClaims': {
      const { listWrapClaims, getWrapSpendable, arcUsdcLabEnabled } = await import('./arcUsdc')
      if (!arcUsdcLabEnabled()) {
        throw new Error('ARC_USDC_LAB: turn on Settings → Labs → Wrap USDC (Arc) on this device first')
      }
      return { claims: listWrapClaims(), spendable: getWrapSpendable() }
    }
    case 'getArcUsdcWrapSpendable': {
      const { getWrapSpendable, arcUsdcLabEnabled } = await import('./arcUsdc')
      if (!arcUsdcLabEnabled()) {
        throw new Error('ARC_USDC_LAB: turn on Settings → Labs → Wrap USDC (Arc) on this device first')
      }
      return { spendable: getWrapSpendable() }
    }
    case 'claimCloudHandle': {
      const body =
        args && typeof args === 'object' && !Array.isArray(args)
          ? (args as Record<string, unknown>)
          : {}
      return claimCloudHandlePayload({
        handle: typeof body.handle === 'string' ? body.handle : '',
        ...(body.challenge !== undefined ? { challenge: body.challenge as string } : {}),
        ...(body.legacyProof !== undefined ? { legacyProof: body.legacyProof as string } : {}),
        ...(body.expectedIdentityKey !== undefined
          ? { expectedIdentityKey: body.expectedIdentityKey as string }
          : {}),
      })
    }
    case 'getClaimedCloudHandle':
      return getClaimedCloudHandleVerified()
    case 'clearClaimedCloudHandle':
      return clearClaimedCloudHandlePayload()
    case 'getVersion':
      return { version: formatHandCashBrc263Version(APP_VERSION) }
    case 'getNetwork':
      return wallet.getNetwork({})
    case 'isAuthenticated':
      return { authenticated: true }
    case 'waitForAuthentication': {
      const req = resolveRequestedIdentityMode(args)
      const effective = resolveEffectiveIdentityMode(originator, req.ok ? req.mode : undefined)
      return effective === 'pairwise'
        ? { authenticated: true, identityScope: 'pairwise' as const }
        : { authenticated: true }
    }
    case 'getPublicKey': {
      const rawBody =
        args && typeof args === 'object' && !Array.isArray(args)
          ? (args as Record<string, unknown>)
          : {}
      const req = resolveRequestedIdentityMode(rawBody)
      if (!req.ok) throw new Brc100PrivacyBoundaryError(400, 'BAD_REQUEST', req.description)
      const { identityScope: _ignoredScope, ...sdkArgs } = rawBody
      if (isThirdPartyOriginator(originator) && sdkArgs.identityKey === true) {
        const effective = resolveEffectiveIdentityMode(originator, req.mode)
        if (effective === 'pairwise') {
          const derived = await wallet.getPublicKey({
            protocolID: [...APP_SCOPED_IDENTITY_PROTOCOL],
            keyID: pairwiseIdentityKeyId(originator!),
            counterparty: 'self',
          } as never)
          return { publicKey: derived.publicKey, identityScope: 'pairwise' as const }
        }
      }
      return wallet.getPublicKey(sdkArgs as never, originator)
    }
    case 'createAction': {
      const scoped = isThirdPartyOriginator(originator)
        ? scopeCreateActionForOrigin(originator!, args)
        : (args ?? {})
      return wallet.createAction(scoped as never, originator)
    }
    case 'signAction':
      return wallet.signAction((args ?? {}) as never, originator)
    case 'abortAction':
      return wallet.abortAction((args ?? {}) as never, originator)
    case 'listActions': {
      if (!isThirdPartyOriginator(originator)) {
        return wallet.listActions((args ?? {}) as never, originator)
      }
      const { scopedArgs, callerAskedForLabels, callerLabels, labelQueryMode } =
        scopeListActionsForOrigin(originator!, args)
      const raw = await wallet.listActions(scopedArgs as never, originator)
      return filterActionsForOrigin(originator!, raw, callerAskedForLabels, callerLabels, labelQueryMode)
    }
    case 'internalizeAction': {
      const scoped = isThirdPartyOriginator(originator)
        ? scopeInternalizeActionForOrigin(originator!, args)
        : (args ?? {})
      return wallet.internalizeAction(scoped as never, originator)
    }
    case 'listOutputs': {
      const scoped = isThirdPartyOriginator(originator)
        ? scopeListOutputsForOrigin(originator!, args)
        : (args ?? {})
      const { listMarketBasketOutputs } = await import('./marketInventory')
      return listMarketBasketOutputs(wallet, scoped as never)
    }
    case 'relinquishOutput': {
      const rawBody = (args ?? {}) as { basket?: unknown; output?: unknown }
      let body = rawBody
      if (isThirdPartyOriginator(originator)) {
        const scoped = originScopedBasketName(originator!, rawBody.basket)
        if (!scoped.ok) {
          throw new Brc100PrivacyBoundaryError(403, scoped.code, scoped.description)
        }
        body = { ...rawBody, basket: scoped.basket }
      }
      if (isThirdPartyOriginator(originator) && isTokenFilingBasket(body.basket) && typeof body.output === 'string') {
        const outpoint = normalizeOutpoint(body.output)
        const page = await wallet.listOutputs({ basket: String(body.basket), include: 'locking scripts', includeTags: true, limit: 10000, seekPermission: false })
        const row = page.outputs.find((o) => normalizeOutpoint(o.outpoint) === outpoint)
        if (row && ((row.tags ?? []).includes('bnt') || (row.lockingScript && looksLikeBnt(row.lockingScript)))) {
          throw new Error('BNT outputs are never relinquished by an app; the row holds its holder key remittance')
        }
      }
      return wallet.relinquishOutput(body as never, originator)
    }
    case 'getBalance': {
      const satoshis = await fetchFastBalanceSats(wallet)
      return { satoshis }
    }
    case 'encrypt':
      return wallet.encrypt((args ?? {}) as never, originator)
    case 'decrypt':
      return wallet.decrypt((args ?? {}) as never, originator)
    case 'createHmac':
      return wallet.createHmac((args ?? {}) as never, originator)
    case 'verifyHmac':
      return wallet.verifyHmac((args ?? {}) as never, originator)
    case 'createSignature':
      return wallet.createSignature((args ?? {}) as never, originator)
    case 'verifySignature':
      return wallet.verifySignature((args ?? {}) as never, originator)
    case 'acquireCertificate':
      return wallet.acquireCertificate((args ?? {}) as never, originator)
    case 'listCertificates':
      return wallet.listCertificates((args ?? {}) as never, originator)
    case 'proveCertificate':
      return wallet.proveCertificate((args ?? {}) as never, originator)
    case 'relinquishCertificate':
      return wallet.relinquishCertificate((args ?? {}) as never, originator)
    case 'discoverByIdentityKey':
      return wallet.discoverByIdentityKey((args ?? {}) as never, originator)
    case 'discoverByAttributes':
      return wallet.discoverByAttributes((args ?? {}) as never, originator)
    case 'revealCounterpartyKeyLinkage':
      return wallet.revealCounterpartyKeyLinkage((args ?? {}) as never, originator)
    case 'revealSpecificKeyLinkage':
      return wallet.revealSpecificKeyLinkage((args ?? {}) as never, originator)
    case 'getHeight':
      return wallet.getHeight({})
    case 'getHeaderForHeight':
      return wallet.getHeaderForHeight((args ?? {}) as never)
    default: {
      throw new Error(`Unsupported BRC-100 method: ${method}`)
    }
  }
}

export async function handleBrc100Request(
  event: HttpRequestEvent,
  runtime: WalletRuntime | null,
): Promise<{ status: number; body: string }> {
  if (isNetworkDisabled()) {
    return {
      status: 503,
      body: JSON.stringify({
        status: 'error',
        code: 'NETWORK_DISABLED',
        description: 'Network access is disabled in wallet settings.',
      }),
    }
  }
  const releaseInbound = noteInboundWalletRequest()
  const method = methodFromPath(event.path)
  const originator = bridgeCallerHost(resolveBridgeCaller(event.headers))
  const quiet = isQuietBrc100Success(method)
  const t0 = Date.now()
  let args: unknown
  if (event.body) {
    try {
      args = JSON.parse(event.body)
    } catch {
      args = event.body
    }
  }
  try {
    const rawResult = await handleCoinAliasOrInner(event, runtime, method, args)
    const leak = detectPrivateScalarLeak(rawResult.body, runtime?.instance?.rootKeyHex)
    const result = leak
      ? (
          appendAppLog('error', `[brc100] blocked response for ${method}: privacy guard (${leak})`),
          {
            status: 500,
            body: JSON.stringify({
              status: 'error',
              code: 'PRIVACY_GUARD_BLOCKED',
              description: 'Response blocked by wallet privacy guard.',
            }),
          }
        )
      : rawResult
    if (runtime && !runtimeIsCurrent(runtime)) {
      const changed = 'Wallet account changed during request'
      reportActionPhases(event.request_id, method, false, changed)
      return { status: 409, body: JSON.stringify({ error: changed }) }
    }
    const ok = result.status >= 200 && result.status < 300
    reportActionPhases(event.request_id, method, ok, ok ? null : result.body)
    if (method && !(quiet && ok)) {
      safeLogBrc100(method, originator, result, Date.now() - t0, args)
    }
    return result
  } catch (err) {
    reportActionPhases(
      event.request_id,
      method,
      false,
      errorText(err),
    )
    // The caller turns a throw into a 500 and never sees this frame, so a
    // failure logged only on the return path leaves no trace at all.
    if (method) {
      safeLogBrc100(
        method,
        originator,
        {
          status: 500,
          body: JSON.stringify({
            code: 'WALLET_HANDLER_ERROR',
            description: errorText(err),
          }),
        },
        Date.now() - t0,
        args,
      )
    }
    throw err
  } finally {
    releaseInbound()
  }
}

/** `withdrawLtc` runs as the BRC-213 `sendCoins` payment it is, through every gate of it. */
async function handleCoinAliasOrInner(
  event: HttpRequestEvent,
  runtime: WalletRuntime | null,
  method: string,
  args: unknown,
): Promise<{ status: number; body: string }> {
  if (method !== 'withdrawLtc') return handleBrc100RequestInner(event, runtime)
  if (event.body && event.body.trim().length > 0) {
    try {
      JSON.parse(event.body)
    } catch {
      return handleBrc100RequestInner(event, runtime)
    }
  }
  const response = await handleBrc100RequestInner({ ...event, path: '/sendCoins', body: JSON.stringify(withdrawLtcAsSendCoins(args)) }, runtime)
  return sendCoinsResponseAsWithdrawLtc(response)
}

/**
 * Phase clock for mutating bridge calls, keyed by request id.
 *
 * The app sees one number — how long `createAction` took — and cannot tell
 * the user's approval from the wallet's signing, packaging and sealing.
 * Triage cannot either unless the wallet says so. The `done` line covers
 * only wallet work (approval is reported beside it, not inside the span) so
 * a slow approval never "owns" freezes it did not cause.
 */
const actionPhaseClocks = new Map<
  number,
  { at: number; laps: Array<[string, number]>; origin: string; pageGapMs: number | null }
>()
const ACTION_PHASE_REPORT_MS = 250
/**
 * When the wallet last answered an action for each origin. A page runs its
 * flow in steps; the gap between our answer and its next action is time the
 * page spent — frozen in the background, waiting on its own server, or
 * waiting on the user. It is not wallet work, and triage must not read it as
 * approval time.
 */
const lastActionAnsweredAt = new Map<string, number>()

function startActionPhases(
  requestId: number,
  originator: string | undefined,
  method: string,
  args: unknown,
): void {
  const origin = originator ?? WALLET_ACTIVITY_ORIGIN
  const answered = lastActionAnsweredAt.get(origin)
  actionPhaseClocks.set(requestId, {
    at: Date.now(),
    laps: [],
    origin,
    pageGapMs: answered == null ? null : Date.now() - answered,
  })
  const description =
    args && typeof args === 'object' && !Array.isArray(args)
      ? (args as { description?: unknown }).description
      : undefined
  beginAction({
    id: bridgeActionId(requestId),
    origin: originator ?? WALLET_ACTIVITY_ORIGIN,
    method,
    description: typeof description === 'string' ? description : null,
  })
}

/** Why a bridge response failed, for the action's row; null for a user denial. */
function actionFailureReason(body: string | null): string | null | undefined {
  if (body == null) return undefined
  try {
    const parsed = JSON.parse(body) as { code?: unknown; description?: unknown }
    if (parsed.code === 'ACTION_DENIED') return null
    if (typeof parsed.description === 'string' && parsed.description.trim()) {
      return parsed.description.trim()
    }
    if (typeof parsed.code === 'string') return parsed.code
  } catch {
    // Plain-text failure message.
  }
  return body.trim() || 'Request failed'
}

function lapActionPhase(requestId: number, name: string): void {
  const clock = actionPhaseClocks.get(requestId)
  if (!clock) return
  const now = Date.now()
  clock.laps.push([name, now - clock.at])
  clock.at = now
}

function reportActionPhases(
  requestId: number,
  method: string,
  ok: boolean,
  failure: string | null,
): void {
  const clock = actionPhaseClocks.get(requestId)
  actionPhaseClocks.delete(requestId)
  const live = liveAction(bridgeActionId(requestId))
  if (live) {
    if (ok) live.settle()
    else {
      const reason = actionFailureReason(failure)
      if (reason === null) dismissAction(live.id)
      else live.fail(reason ?? 'Request failed')
    }
  }
  if (!clock) return
  lastActionAnsweredAt.set(clock.origin, Date.now())
  if (clock.laps.length === 0) return
  let approvalMs = 0
  let workMs = 0
  const parts: string[] = []
  for (const [name, ms] of clock.laps) {
    if (name === 'approval') {
      approvalMs += ms
      continue
    }
    workMs += ms
    parts.push(`${name} ${ms}ms`)
  }
  const pageGap =
    clock.pageGapMs != null && clock.pageGapMs >= ACTION_PHASE_REPORT_MS
      ? ` · page-gap ${clock.pageGapMs}ms (${clock.origin})`
      : ''
  if (
    workMs < ACTION_PHASE_REPORT_MS &&
    approvalMs < ACTION_PHASE_REPORT_MS &&
    !pageGap
  ) {
    return
  }
  const approval = approvalMs > 0 ? ` · approval ${approvalMs}ms (user)` : ''
  console.info(
    `[brc100] ${method} ${ok ? 'done' : 'failed after'} ${workMs}ms — ${parts.join(' · ')}${approval}${pageGap}`,
  )
}

function safeLogBrc100(
  method: string,
  originator: string | undefined,
  response: { status: number; body: string },
  ms: number,
  args: unknown,
): void {
  try {
    logBrc100Response(method, originator, response, ms, args)
  } catch (err) {
    appendAppLog(
      'warn',
      `[brc100] diagnostic log skipped: ${errorText(err)}`,
    )
  }
}

async function handleBrc100RequestInner(
  event: HttpRequestEvent,
  runtime: WalletRuntime | null,
): Promise<{ status: number; body: string }> {
  let automaticReservation: AutoPayReservation | null = null
  if (event.method === 'OPTIONS') {
    return { status: 200, body: '' }
  }

  const method = methodFromPath(event.path)
  if (!method || method === 'manifest.json' || method === 'favicon.ico') {
    return { status: 404, body: JSON.stringify({ status: 'error', description: 'Not found' }) }
  }
  if (RETIRED_INDEX_EXPANSION_METHODS.has(method)) {
    return indexExpansionUnavailable()
  }
  if (!brc100HandlerOwner(method)) {
    return {
      status: 404,
      body: JSON.stringify({
        status: 'error',
        description: `Unsupported BRC-100 method: ${method}`,
      }),
    }
  }

  let args: unknown = undefined
  if (event.body && event.body.trim().length > 0) {
    try {
      args = JSON.parse(event.body)
    } catch {
      return {
        status: 400,
        body: JSON.stringify({
          status: 'error',
          code: 'BAD_REQUEST',
          description: 'Request body must be valid JSON.',
        }),
      }
    }
  }

  // Live cryptographic app-identity handshake endpoints (public; work before Connect/unlock).
  if (method === 'appAuthChallenge' || method === 'appAuthVerify') {
    const originCheck = resolveBrowserOrigin(event.headers)
    if (originCheck.kind === 'refuse') {
      return {
        status: 403,
        body: JSON.stringify({
          status: 'error',
          code: 'ORIGIN_REFUSED',
          reason: originCheck.reason,
          description: bridgeOriginRefusalDescription(originCheck.reason),
        }),
      }
    }
    const browserOrigin = originCheck.browserOrigin
    if (method === 'appAuthChallenge') {
      return { status: 200, body: JSON.stringify(issueAppAuthChallenge(browserOrigin)) }
    }
    const body = args && typeof args === 'object' && !Array.isArray(args)
      ? (args as Record<string, unknown>)
      : {}
    const verdict = verifyAppAuthHandshake({
      challenge: typeof body.challenge === 'string' ? body.challenge : '',
      appKey: typeof body.appKey === 'string' ? body.appKey : '',
      signature: typeof body.signature === 'string' ? body.signature : '',
      cert: body.cert,
      name: typeof body.name === 'string' ? body.name : undefined,
      browserOrigin,
    })
    if (verdict.kind === 'refuse') {
      return {
        status: 403,
        body: JSON.stringify({
          status: 'error',
          code: 'INVALID_APP_AUTH',
          reason: verdict.reason,
          description: appAuthRefusalDescription(verdict.reason),
        }),
      }
    }
    return {
      status: 200,
      body: JSON.stringify({
        sessionToken: verdict.sessionToken,
        appKey: verdict.identity.appKey,
        principalKey: verdict.identity.principalKey,
        expiresAt: verdict.expiresAt,
        tier: verdict.identity.tier,
        capabilities: verdict.identity.capabilities,
        ...(verdict.identity.name ? { name: verdict.identity.name } : {}),
      }),
    }
  }

  const caller = resolveBridgeCaller(event.headers)
  if (caller.kind === 'refuse') {
    const isAppAuthError =
      caller.reason === 'invalid-app-cert' || caller.reason === 'invalid-app-auth'
    if (isAppAuthError || !isPublicMethod(method)) {
      appendAppLog('warn', `[brc100] refused ${method}: ${caller.reason}`)
      return {
        status: 403,
        body: JSON.stringify({
          status: 'error',
          code:
            caller.reason === 'invalid-app-cert'
              ? 'INVALID_APP_CERT'
              : caller.reason === 'invalid-app-auth'
                ? 'INVALID_APP_AUTH'
                : 'ORIGIN_REFUSED',
          reason: caller.authReason ?? caller.reason,
          description: bridgeOriginRefusalDescription(caller.reason, caller.detail),
        }),
      }
    }
  }
  const originator = bridgeCallerPrincipal(caller)
  const callerHost = bridgeCallerHost(caller)
  const callerIdentity = caller.kind === 'app' ? caller.identity : undefined
  const channel: BridgeChannel = event.channel === 'in-app' ? 'in-app' : 'socket'

  // Grants live in account storage, which a locked wallet has not bound.
  const active = runtime?.instance ?? null
  if (!active) {
    // BRC-100 discovery and passive auth probes must succeed without popping
    // unlock or failing substrate detection (WalletClient probes /getVersion
    // and validates version length 7..=30 UTF-8 bytes).
    if (method === 'getVersion') {
      return { status: 200, body: JSON.stringify({ version: formatHandCashBrc263Version(APP_VERSION) }) }
    }
    if (method === 'getNetwork') {
      return { status: 200, body: JSON.stringify({ network: 'mainnet' }) }
    }
    if (method === 'getHeight') {
      try {
        const height = await createFallbackChainTracker('main', null).currentHeight()
        return { status: 200, body: JSON.stringify({ height }) }
      } catch (err) {
        return {
          status: 503,
          body: JSON.stringify({
            status: 'error',
            code: 'CHAIN_UNAVAILABLE',
            description: errorText(err),
          }),
        }
      }
    }
    if (method === 'getHeaderForHeight') {
      const height =
        args && typeof args === 'object' && !Array.isArray(args)
          ? (args as { height?: unknown }).height
          : undefined
      if (typeof height !== 'number' || !Number.isInteger(height) || height < 0) {
        return {
          status: 400,
          body: JSON.stringify({
            status: 'error',
            code: 'BAD_REQUEST',
            description: 'getHeaderForHeight requires a non-negative integer height.',
          }),
        }
      }
      const fetched = await fetchBlockHeaderForHeight('main', height)
      if (!fetched) {
        return {
          status: 503,
          body: JSON.stringify({
            status: 'error',
            code: 'CHAIN_UNAVAILABLE',
            description: `Block header for height ${height} is currently unavailable.`,
          }),
        }
      }
      const writer = new Utils.Writer()
      writer.writeUInt32LE(fetched.version)
      writer.writeReverse(Utils.toArray(fetched.previousHash, 'hex'))
      writer.writeReverse(Utils.toArray(fetched.merkleRoot, 'hex'))
      writer.writeUInt32LE(fetched.time)
      writer.writeUInt32LE(fetched.bits)
      writer.writeUInt32LE(fetched.nonce)
      return { status: 200, body: JSON.stringify({ header: Utils.toHex(writer.toArray()) }) }
    }
    if (method === 'health') {
      return { status: 200, body: JSON.stringify({ ok: true, service: 'handcash-brc100' }) }
    }
    if (method === 'isAuthenticated') {
      return { status: 200, body: JSON.stringify({ authenticated: false }) }
    }
    requestUnlockForBridge()
    return {
      status: 503,
      body: JSON.stringify({
        status: 'error',
        code: 'WALLET_LOCKED',
        description: 'Unlock HandCash to use the BRC-100 interface.',
      }),
    }
  }

  if (
    originator &&
    !isPublicMethod(method) &&
    !channelMayUseGrant(channel, connectedAppChannel(originator) ?? undefined)
  ) {
    appendAppLog('warn', `[brc100] refused ${method} from ${originator} on the loopback socket: connected in an app tab`)
    return {
      status: 403,
      body: JSON.stringify({
        status: 'error',
        code: 'ORIGIN_BOUND_IN_APP',
        description:
          'This app was connected in the HandCash browser. Open it there, or disconnect it in HandCash to connect from another browser.',
      }),
    }
  }

  let itemViewRequest: ItemViewRequest | undefined
  let tokenViewRequest: TokenViewRequest | undefined
  let countersignedViewRequest: CountersignedViewRequest | undefined

  if (
    method !== 'listOutputs' &&
    containsRetiredFungibleRequest(args)
  ) {
    return {
      status: 400,
      body: JSON.stringify({
        status: 'error',
        code: 'ASSET_PROTOCOL_RETIRED',
        description: 'This fungible asset protocol is no longer supported.',
      }),
    }
  }

  // Discovery / silent auth / connect prompt: skip basket rewrite. Do not
  // queue getVersion or isAuthenticated behind runExclusiveSpend.
  if (!isPublicMethod(method) && !isSilentAuthMethod(method) && method !== 'waitForAuthentication' && !isEcpmRequest(method, args)) {
    const prepared = prepareItemBasketArgs(args)
    if (prepared.error) {
      return {
        status: 400,
        body: JSON.stringify({
          status: 'error',
          code: prepared.error.code,
          description: prepared.error.description,
        }),
      }
    }
    args = prepared.args
    itemViewRequest = prepared.itemViewRequest
    tokenViewRequest = prepared.tokenViewRequest
    countersignedViewRequest = prepared.countersignedViewRequest
  }

  let requestedIdentityMode: AppIdentityMode | undefined
  if (method === 'waitForAuthentication' || method === 'getPublicKey') {
    const reqMode = resolveRequestedIdentityMode(args, event.headers)
    if (!reqMode.ok) {
      return {
        status: 400,
        body: JSON.stringify({
          status: 'error',
          code: 'BAD_REQUEST',
          description: reqMode.description,
        }),
      }
    }
    requestedIdentityMode = reqMode.mode
    if (requestedIdentityMode) {
      const base =
        args && typeof args === 'object' && !Array.isArray(args)
          ? (args as Record<string, unknown>)
          : {}
      if (base.identityScope === undefined) {
        args = { ...base, identityScope: requestedIdentityMode }
      }
    }
  }

  const access = await gateOriginAccess(
    originator,
    method,
    channel,
    callerIdentity,
    requestedIdentityMode,
  )
  if (access === 'unauthenticated') {
    if (method === 'isAuthenticated' || method === 'waitForAuthentication') {
      return { status: 200, body: JSON.stringify({ authenticated: false }) }
    }
    return {
      status: 401,
      body: JSON.stringify({
        status: 'error',
        code: 'NOT_AUTHENTICATED',
        description: 'This app is not allowed to use the wallet. Call waitForAuthentication first.',
      }),
    }
  }
  if (access === 'deny') {
    return {
      status: 403,
      body: JSON.stringify({
        status: 'error',
        code: 'PERMISSION_DENIED',
        description: 'You denied this app access to HandCash.',
      }),
    }
  }

  if (isMigrationMethod(method) && !isAuthorizedMigrationCaller(callerHost, callerIdentity)) {
    // A silent 403 here looks like an import that simply never happened, so
    // name the refused origin in the session log.
    const normalized = normalizeOrigin(callerHost)
    const isLocal = normalized === 'localhost' || normalized === '127.0.0.1'
    appendAppLog(
      'warn',
      `[migrate] refused ${method} from ${normalized || 'unknown origin'}`,
    )
    return {
      status: 403,
      body: JSON.stringify({
        status: 'error',
        code: 'MIGRATION_ORIGIN_DENIED',
        description:
          'Migration methods are only available to HandCash-certified apps or HandCash web hosts.' +
          (isLocal && !trustsLocalHandCashHosts()
            ? ' Enable Settings → Labs → Local HandCash hosts to test from localhost.'
            : ''),
      }),
    }
  }

  // Market listing methods are open to any connected origin behind their
  // existing per-action user confirmation prompts (ACTION_BRC100_METHODS).

  // Mint / clear stay HandCash-certified or HandCash-hosted. Read (`getClaimedCloudHandle`)
  // is open to any authenticated app — Free Radio already proved the identity key and needs
  // the bound handle without a username field that only localhost would allow.
  if (isHandleClaimWriteMethod(method) && !isAuthorizedHandleClaimCaller(callerHost, callerIdentity)) {
    const normalized = normalizeOrigin(callerHost)
    const isLocal = normalized === 'localhost' || normalized === '127.0.0.1'
    return {
      status: 403,
      body: JSON.stringify({
        status: 'error',
        code: 'MIGRATION_ORIGIN_DENIED',
        description:
          'Handle claim is only available to HandCash-certified apps or HandCash web hosts.' +
          (isLocal && !trustsLocalHandCashHosts()
            ? ' Enable Settings → Labs → Local HandCash hosts to test from localhost.'
            : ''),
      }),
    }
  }

  if (
    method === 'claimCloudHandle' &&
    isThirdPartyOriginator(originator) &&
    resolveEffectiveIdentityMode(originator) === 'pairwise'
  ) {
    return {
      status: 403,
      body: JSON.stringify({
        status: 'error',
        code: 'PAIRWISE_IDENTITY_NOT_ALLOWED',
        description:
          'Handle claim binds your main account identity and cannot run for an app connected in pairwise identity mode.',
      }),
    }
  }

  if (method === 'issueHandle') {
    try {
      const issued = await runHeldBrc100Signing(active, () =>
        issueHandleCertificate(
          originator ?? '',
          args,
          walletHandleIssueDeps(() => getActiveWallet()?.identityKey ?? null, event.request_id),
        ),
      )
      return { status: 200, body: JSON.stringify(issued) }
    } catch (err) {
      if (err instanceof HandleIssueError) {
        return {
          status: err.status,
          body: JSON.stringify({
            status: 'error',
            code: err.code,
            description: err.message,
            ...(err.reason ? { reason: err.reason } : {}),
          }),
        }
      }
      const mapped = brcSpendErrorCode(err)
      return {
        status: mapped.status,
        body: JSON.stringify({
          status: 'error',
          code: mapped.code,
          description: mapped.description,
        }),
      }
    }
  }

  if (method === 'createSignature') {
    // Binding to the requesting host *is* the proof: no alias, ever.
    const proof = validateWalletIdentityProofRequest(
      args,
      normalizeAppHost(callerHost),
    )
    if (proof.kind === 'invalid') {
      return {
        status: 400,
        body: JSON.stringify({
          status: 'error',
          code: 'INVALID_IDENTITY_PROOF',
          description: proof.reason,
        }),
      }
    }
  }

  // A request the wallet will refuse is refused before it asks the user anything.
  const reserved = isEcpmRequest(method, args) ? null : reservedKeyRefusal(method, args, active.identityKey)
  if (reserved) {
    appendAppLog('warn', `[brc100] refused ${method} from ${originator || 'unknown origin'}: ${reserved}`)
    return {
      status: 400,
      body: JSON.stringify({ status: 'error', code: 'RESERVED_KEY', description: reservedKeyRefusalDescription(reserved) }),
    }
  }

  // Fail closed on forbidden internal baskets, specOp IDs, or cross-origin labels
  // before prompting the user or invoking wallet storage.
  if (isThirdPartyOriginator(originator)) {
    try {
      if (method === 'createAction') {
        scopeCreateActionForOrigin(originator!, args)
      } else if (method === 'internalizeAction') {
        scopeInternalizeActionForOrigin(originator!, args)
      } else if (method === 'relinquishOutput') {
        const body = (args ?? {}) as { basket?: unknown }
        const scoped = originScopedBasketName(originator!, body.basket)
        if (!scoped.ok) throw new Brc100PrivacyBoundaryError(403, scoped.code, scoped.description)
      } else if (method === 'listActions') {
        scopeListActionsForOrigin(originator!, args)
      }
    } catch (err) {
      if (err instanceof Brc100PrivacyBoundaryError) {
        return {
          status: err.status,
          body: JSON.stringify({
            status: 'error',
            code: err.code,
            description: err.message,
          }),
        }
      }
      throw err
    }
  }

  let featureAuthorized = false
  try { featureAuthorized = runtime && originator ? await authorizeDeclaredFeature(runtime, method, args, originator) : false }
  catch { return { status: 403, body: JSON.stringify({ status: 'error', code: 'FEATURE_PERMISSION_DENIED', description: 'The wallet feature was not authorized.' }) } }
  let attestation: IssuanceAttestation | undefined
  if (isActionMethod(method) && !featureAuthorized) {
    startActionPhases(event.request_id, originator, method, args)
    if (method === 'createAction') {
      const bntInput = await bntInputOf(active.wallet, args)
      if (bntInput) {
        return {
          status: 400,
          body: JSON.stringify({
            status: 'error',
            code: 'BNT_WALLET_ONLY',
            description: `Input ${bntInput} is a BNT/IPT output; BNT and IPT move only through transferBntAsset.`,
          }),
        }
      }
      for (const [ids, basket, code] of [
        [p1SatSpendIds(args), '1sat', 'INVALID_P1SAT_SPEND'],
      ] as const) {
        try {
          await verifyHeldRowSpendLabels(active.wallet, args, ids, basket)
        } catch (err) {
          return {
            status: 400,
            body: JSON.stringify({
              status: 'error',
              code,
              description: errorText(err),
            }),
          }
        }
      }
    }
    if (method === 'issueBntAsset') {
      const bnt = await import('./bnt/wallet')
      try {
        bnt.bntIssueFields((args ?? {}) as Parameters<typeof bnt.bntIssueFields>[0], runtime?.instance?.identityKey ?? '02'.padEnd(66, '0'))
      } catch (err) {
        if (!(err instanceof bnt.BntRefusal)) throw err
        return {
          status: 400,
          body: JSON.stringify({
            status: 'error',
            code: `BNT_${err.reason.toUpperCase().replace(/-/g, '_')}`,
            description: err.message,
          }),
        }
      }
    }
    let coinChain: BridgeCoinChain | null = null
    if (method === 'sendCoins') {
      const chosen = sendCoinsChain(args)
      if (!chosen.ok) return { status: chosen.status, body: chosen.body }
      coinChain = chosen.chain
      try {
        assertOnlineForPayment()
        // The prompt shows the payment's dollar value and Auto-pay counts it.
        await refreshCoinPrices(coinChain)
      } catch (err) {
        const mapped = brcSpendErrorCode(err)
        return {
          status: mapped.status,
          body: JSON.stringify({ status: 'error', code: mapped.code, description: mapped.description }),
        }
      }
    }
    if (method === 'sendArcUsd') {
      const { arcUsdWallet, ArcUsdRefusalError } = await import('./arcUsdc')
      try {
        assertOnlineForPayment()
        // The prompt and Auto-pay count it at its dollar value in satoshis.
        await refreshBsvPrice()
        const body = args && typeof args === 'object' && !Array.isArray(args) ? (args as Record<string, unknown>) : {}
        await arcUsdWallet.preflightRecipient({
          address: body.address,
          amount: body.amount ?? body.litoshi,
        })
      } catch (err) {
        if (err instanceof ArcUsdRefusalError) {
          return {
            status: 400,
            body: JSON.stringify({
              status: 'error',
              code: `ARC_USD_${err.reason.toUpperCase().replace(/-/g, '_')}`,
              description: err.message,
            }),
          }
        }
        const mapped = brcSpendErrorCode(err)
        return {
          status: mapped.status,
          body: JSON.stringify({ status: 'error', code: mapped.code, description: mapped.description }),
        }
      }
    }
    if (method === 'transferBntAsset' || method === 'mintBntAsset' || coinChain) {
      const [bnt, { CoinRefusalError }, solana] = await Promise.all([
        import('./bnt/wallet'),
        import('./coins/coinWallet'),
        coinChain === 'sol' ? import('./solana') : Promise.resolve(null),
      ])
      try {
        if (method === 'transferBntAsset') await bnt.preflightBntTransfer((args ?? {}) as Parameters<typeof bnt.preflightBntTransfer>[0])
        else if (method === 'mintBntAsset') await bnt.preflightBntMint((args ?? {}) as Parameters<typeof bnt.preflightBntMint>[0])
        else if (coinChain === 'sol' && solana) {
          const body = args && typeof args === 'object' && !Array.isArray(args) ? (args as Record<string, unknown>) : {}
          solana.solanaWallet.preflightSendSol({ address: body.address, amount: body.amount, identityKey: body.identityKey })
        }
        else if (coinChain && coinChain !== 'sol') await (await coinWalletOf(coinChain)).preflightRecipient(coinPaymentArgs(args))
      } catch (err) {
        const isSolRefusal = solana !== null && err instanceof solana.SolanaRefusalError
        if (!(err instanceof bnt.BntRefusal) && !(err instanceof CoinRefusalError) && !isSolRefusal) throw err
        const prefix = err instanceof bnt.BntRefusal ? 'BNT' : 'COIN'
        const reason = (err as { reason: string }).reason
        return {
          status: 400,
          body: JSON.stringify({
            status: 'error',
            code: `${prefix}_${reason.toUpperCase().replace(/-/g, '_')}`,
            description: err.message,
          }),
        }
      }
    }
    if (method === 'createAction' || method === 'signAction') {
      try {
        assertOnlineForPayment()
        if (isIdentityIssuanceArgs(method, args)) {
          const identityKey = selectedPublicIdentityKey(runtime)
          const profile = issuerProfileForKey(runtime, identityKey)
          attestation = !signsIssuance(runtime)
            ? { kind: 'unsigned', reason: 'opted-out' }
            : { kind: 'signed', identityKey, ...(profile ? { displayName: profile.name } : {}) }
          if (attestation.kind === 'unsigned')
            console.info(`[issuer] issuing unsigned — ${attestation.reason}`)
        }
        // Local toolbox / history backup is authoritative — no chain heal before pay.
        const amountSats = extractSatsFromArgs(method, args)
        // Refuse impossible spends before consent so the app receives a
        // structured response instead of waiting through an approval flow for
        // a transaction the wallet cannot fund. This is the only pre-consent
        // read: the spend region re-reads (and promotes change) under the lock,
        // and each read may wait out the full balance-read budget.
        await assertBrcActionFundsAvailable(amountSats)
      } catch (err) {
        const mapped = brcSpendErrorCode(err)
        return {
          status: mapped.status,
          body: JSON.stringify({
            status: 'error',
            code: mapped.code,
            description: mapped.description,
          }),
        }
      }
    }
    lapActionPhase(event.request_id, 'preflight')
    const actionDecision = await requestActionApproval(originator, method, args,
      reservation => { automaticReservation = reservation }, event.request_id, attestation)
    lapActionPhase(event.request_id, 'approval')
    if (actionDecision !== 'allow') {
      return {
        status: 403,
        body: JSON.stringify({
          status: 'error',
          code: 'ACTION_DENIED',
          description: 'You denied this transaction or signing request.',
        }),
      }
    }
    if (isBudgetedPayment(method) && !automaticReservation && getAutoPaySettings(originator)?.enabled) {
      const approvedSats = await approvedBudgetSats(method, coinChain, args)
      if (approvedSats == null) return {
        status: 503,
        body: JSON.stringify({ status: 'error', code: 'SPENDING_BUDGET_UNAVAILABLE',
          description: `This app's Auto-pay limit is counted in dollars and no ${coinChain === 'sol' ? 'Solana' : coinChain ? COIN_INFO[coinChain].label : 'BSV'} price is available yet. Retry in a moment.` }),
      }
      if (approvedSats > 0) {
        automaticReservation = reserveApprovedPayment(originator, approvedSats)
        if (!automaticReservation) return {
          status: 503,
          body: JSON.stringify({ status: 'error', code: 'SPENDING_BUDGET_UNAVAILABLE',
            description: 'The approved payment could not be recorded safely. Retry after local storage is available.' }),
        }
      }
    }
    liveAction(bridgeActionId(event.request_id))?.stage('preparing')
    await yieldForPermissionProjection()
  }

  if (method === 'getBalance' && isThirdPartyOriginator(originator) && callerIdentity?.tier !== 'handcash-first-party') {
    const balanceDecision = await requestBalanceReadApproval(originator)
    if (balanceDecision !== 'allow') {
      return {
        status: 403,
        body: JSON.stringify({
          status: 'error',
          code: 'BALANCE_READ_DENIED',
          description: 'You denied this app access to view your wallet balance.',
        }),
      }
    }
  }

  if (method === 'listOutputs') {
    const basket =
      args && typeof args === 'object' && !Array.isArray(args)
        ? (args as { basket?: unknown }).basket
        : undefined
    if (isRetiredFungibleBasket(basket)) {
      return {
        status: 200,
        body: JSON.stringify({ outputs: [], totalOutputs: 0 }),
      }
    }
    if (isRetiredIndexBasket(basket)) {
      return indexExpansionUnavailable()
    }
    if (isThirdPartyOriginator(originator)) {
      try {
        scopeListOutputsForOrigin(originator!, args)
      } catch (err) {
        if (err instanceof Brc100PrivacyBoundaryError) {
          return {
            status: err.status,
            body: JSON.stringify({
              status: 'error',
              code: err.code,
              description: err.message,
            }),
          }
        }
        throw err
      }
    }
    // A view gate that sits here is invisible to the app (no reply) and to the
    // log (no verdict line). Name it once it is slow.
    const gateStarted = Date.now()
    const slowGate = setTimeout(() => {
      console.warn(
        `[brc100] listOutputs ${String(basket ?? 'basket')} view gate slow — ${Math.round(
          (Date.now() - gateStarted) / 1000,
        )}s origin=${normalizeOrigin(originator) || 'unknown'}`,
      )
    }, 8_000)
    if (countersignedViewRequest) {
      const viewDecision = await requestCountersignedViewApproval(originator, countersignedViewRequest).finally(
        () => clearTimeout(slowGate),
      )
      if (viewDecision !== 'allow') {
        return {
          status: 403,
          body: JSON.stringify({
            status: 'error',
            code: 'COUNTERSIGNED_VIEW_DENIED',
            description: 'You denied this app access to view issuer-accepted assets.',
          }),
        }
      }
    } else if (isTokenViewBasket(basket)) {
      const viewDecision = await requestTokenViewApproval(originator, args, tokenViewRequest).finally(
        () => clearTimeout(slowGate),
      )
      if (viewDecision !== 'allow') {
        return {
          status: 403,
          body: JSON.stringify({
            status: 'error',
            code: 'TOKEN_VIEW_DENIED',
            description: 'You denied this app access to view tokens.',
          }),
        }
      }
    } else if (isItemBasket(basket)) {
      const viewDecision = await requestItemViewApproval(originator, args, itemViewRequest).finally(
        () => clearTimeout(slowGate),
      )
      if (viewDecision !== 'allow') {
        return {
          status: 403,
          body: JSON.stringify({
            status: 'error',
            code: 'ITEM_VIEW_DENIED',
            description: 'You denied this app access to view collectables.',
          }),
        }
      }
    } else {
      clearTimeout(slowGate)
    }
  }

  try {
    let result: unknown
    if (method === 'createAction' || method === 'signAction') {
      try {
        // The pill borrows this request's lifecycle: its phases are the row's phases.
        bindPaymentProgressToAction(bridgeActionId(event.request_id))
        setPaymentProgress('preparing', 'Waiting to send…', null, 'Working…')
        result = await runExclusiveSpend(
          async () => {
            // Local balance check only — never block on address scan / chain ingest.
            await prepareBrcActionSpend(method, args)
            let actionArgs = args
            let issuance: unknown
            if (method === 'createAction' && args && typeof args === 'object') {
              try {
                setPaymentProgress('preparing', 'Preparing payment', null, 'Working…')
                const issuanceArgs = args as Parameters<typeof enrichIdentityIssuance>[1]
                actionArgs = issuance =
                  attestation?.kind === 'unsigned'
                    ? await prepareUnsignedIssuance(runtime!, issuanceArgs)
                    : await enrichIdentityIssuance(runtime!, issuanceArgs, attestation?.identityKey)
              } catch (err) {
                console.warn('[issuer] enrich createAction failed', err)
                // Identity mints with tip spends need inputBEEF — do not fall
                // through to createAction or the toolbox error is opaque.
                if (isIdentityIssuanceArgs('createAction', args)) throw err
              }
              // Return once signed + handed to miners. Do not wait for merkle /
              // seen-on-chain callback (Plinko on lilb.it sat 2–3 min per bet).
              actionArgs = withImmediateAppBroadcast(actionArgs)
            }
            // Signing is the reply. Miner acceptance is not a gate — the chase
            // starts after this returns and must not hold the app on Broadcasting.
            setPaymentProgress('signing', 'Signing…', null, 'Working…')
            let created: unknown
            try {
              created = await dispatchAppActionFundedFromHeldChange(
                active.wallet,
                method,
                actionArgs,
                originator,
              )
              // Auth / Sigma fund tips use unlockingScriptLength → signable only.
              // Complete with root P2PKH so the app gets a txid (collectables pattern).
              if (method !== 'createAction' || !attestation) return created
              return await finishIdentityIssuance(
                runtime!,
                actionArgs as Parameters<typeof finishIdentityIssuance>[1],
                created,
              )
            } catch (err) {
              if (attestation) console.warn('[issuer] signable mint failed', err)
              if (issuance) await releaseIdentityIssuance(runtime!, issuance, created)
              throw err
            }
          },
          () => {
            setPaymentProgress('preparing', 'Preparing payment', null, 'Working…')
          },
          // Apps must never wait for explorer/UTXO recovery. Local spendable
          // state decides now; reconciliation and healing remain asynchronous.
          { promote: false },
        )
        lapActionPhase(event.request_id, 'spend')
        // Signed. Loading ends with preparing — cheque archive + Arcade are
        // background and must not keep the app / demo spinner alive.
        if (
          method === 'createAction' &&
          bounceDepositFromCreateAction(args) &&
          bounceRefundUrl(callerHost, callerIdentity)
        ) {
          // Chrome freezes a background tab, so a bounce page cannot start its
          // refund until the user tabs back. Finish it here, while this app
          // is in front, but do not hold the deposit's reply on the refund
          // round trip — the deposit is already signed.
          void continueTxBounceRefund({
            originator: callerHost,
            identity: callerIdentity,
            request: args,
            result,
            identityKey: active.identityKey,
            internalize: (body) => active.wallet.internalizeAction(body as never),
          })
        }
        const signedTxid = extractTxid(result)
        if (signedTxid) liveAction(bridgeActionId(event.request_id))?.txid(signedTxid)
      } catch (err) {
        clearPaymentProgress()
        const blocked = spendBlockedMessage(err)
        const mapped = brcSpendErrorCode(
          blocked ? new Error(blocked) : err,
        )
        return {
          status: mapped.status,
          body: JSON.stringify({
            status: 'error',
            code: mapped.code,
            description: mapped.description,
          }),
        }
      } finally {
        clearPaymentProgress()
      }
    } else if (marketBusyCopy(method)) {
      // Keep the wallet visibly busy after the permission prompt resolves.
      // Market list / cancel / purchase and direct offers serialize inside their modules via
      // runExclusiveSpend so consolidate cannot race fee inputs, and a failed
      // Arcade reject aborts the noSend before the tip is scanned again.
      const busy = marketBusyCopy(method) ?? {
        label: 'Working…',
        detail: 'Processing market request',
      }
      const outpoint = marketOutpointFromArgs(args) || null
      const actionKey = marketActionKey(method, args)
      if (inFlightMarketActions.has(actionKey)) {
        return {
          status: 409,
          body: JSON.stringify({
            status: 'error',
            code: 'ACTION_IN_PROGRESS',
            description: 'This action is already in progress.',
          }),
        }
      }
      inFlightMarketActions.add(actionKey)
      try {
        bindPaymentProgressToAction(bridgeActionId(event.request_id))
        setPaymentProgress('preparing', busy.detail, outpoint, busy.label)
        result = await dispatchWalletMethod(active.wallet, method, args, originator)
        setPaymentProgress('finishing', 'Updating market state', outpoint, busy.label)
      } catch (err) {
        const [bnt, { CoinRefusalError }] = await Promise.all([import('./bnt/wallet'), import('./coins/coinWallet')])
        const prefix = err instanceof bnt.BntRefusal ? 'BNT' : err instanceof CoinRefusalError ? 'COIN' : null
        if (!prefix) throw err
        return {
          status: 400,
          body: JSON.stringify({
            status: 'error',
            code: `${prefix}_${(err as { reason: string }).reason.toUpperCase().replace(/-/g, '_')}`,
            description: (err as Error).message,
          }),
        }
      } finally {
        inFlightMarketActions.delete(actionKey)
        clearPaymentProgress()
      }
    } else if (method === 'internalizeAction') {
      // Serialize with spends — ingest validates locally, then submits the exact
      // Atomic BEEF to Arcade without waiting for explorer visibility. Receiving
      // does not select inputs, so never run spend-change recovery here.
      const scopedInternalizeArgs = isThirdPartyOriginator(originator)
        ? scopeInternalizeActionForOrigin(originator!, args)
        : args
      result = await runExclusiveSpend(
        () => internalizeActionWithBroadcast(active.wallet, scopedInternalizeArgs, originator),
        undefined,
        { promote: false },
      )
      lapActionPhase(event.request_id, 'ingest')
      liveAction(bridgeActionId(event.request_id))?.stage('settling')
    } else if (HOLDING_GUARDED_BRC100_METHODS.has(method)) {
      // Signing, key-using, certificate, and state-mutating BRC-100 methods
      // must never run on an account held by another device without moving it
      // here first through the holding guard / exclusive spend fence.
      try {
        result = await runHeldBrc100Signing(active, () =>
          dispatchWalletMethod(active.wallet, method, args, originator),
        )
      } catch (err) {
        if (err instanceof HandleClaimError) {
          return {
            status: err.status,
            body: JSON.stringify({
              status: 'error',
              ...(err.code ? { code: err.code } : {}),
              ...(err.reason ? { reason: err.reason } : {}),
              description: err.message,
            }),
          }
        }
        const blocked = spendBlockedMessage(err)
        const mapped = brcSpendErrorCode(blocked ? new Error(blocked) : err)
        return {
          status: mapped.status,
          body: JSON.stringify({
            status: 'error',
            code: mapped.code,
            description: mapped.description,
          }),
        }
      }
    } else {
      // Reads share the wallet with background ingest but must not raise spend
      // priority. Mint Studio / explorers poll `listOutputs` while a ticker is
      // open; each hold was starving the Dashboard poll and firing the
      // "Network slow" soft deadline. Mutating methods already raise priority
      // inside `runExclusiveSpend`.
      result = await dispatchWalletMethod(active.wallet, method, args, originator)
    }

    if (method === 'listOutputs') {
      const basket =
        args && typeof args === 'object' && !Array.isArray(args)
          ? (args as { basket?: unknown }).basket
          : undefined
      if (countersignedViewRequest) {
        result = withCountersignedAssetTags(result, countersignedViewRequest)
      } else if (isTokenViewBasket(basket)) {
        result = filterTokenOutputsForOrigin(originator, result, tokenViewRequest)
      } else if (isItemBasket(basket)) {
        result = filterItemOutputsForOrigin(originator, result, itemViewRequest)
        result = await addMarketOriginVerdictsAsync(result)
      }
    }

    if (method === 'createAction' || method === 'signAction') {
      const txid = extractTxid(result)
      if (txid) {
        const completed = await cacheCreateActionBeef(active, txid, result)
        lapActionPhase(event.request_id, 'package')
        if (completed && result && typeof result === 'object') {
          // The app receives the same SPV-complete package this wallet can
          // spend/post, including every locally-known unconfirmed parent body.
          result = { ...(result as Record<string, unknown>), tx: completed }
        }
        // Seal / archive / Arcade cash after the HTTP reply. The toolbox already
        // owns the signed action; durable cheque work must not block the app.
        const packaged = result
        const sats = extractSatsFromArgs(method, args)
        void (async () => {
          try {
            if (completed) {
              const funneled = await funnelAppSignedCheque({
                txid,
                atomicBeef: completed,
                satoshis: sats,
              })
              lapActionPhase(event.request_id, 'cheque')
              if (!funneled) await sealAfterAppCreateAction(txid, packaged)
            } else {
              await sealAfterAppCreateAction(txid, packaged)
            }
            lapActionPhase(event.request_id, 'seal')
          } catch (err) {
            console.warn(
              '[brc100] post-sign cheque/seal deferred',
              txid.slice(0, 12),
              err,
            )
          }
        })()
      }
      if (method === 'signAction') {
        recordWalletEvent({
          origin: originator,
          method: 'signAction',
          note:
            typeof (args as { description?: unknown })?.description === 'string' &&
            (args as { description: string }).description.trim()
              ? (args as { description: string }).description.trim()
              : 'Signed transaction',
          txid,
        })
        playWalletSound('soft')
      } else if (
        txid &&
        paintAfterCreateActionIssuance(
          active,
          originator ?? WALLET_ACTIVITY_ORIGIN,
          args,
          result,
        ) > 0
      ) {
        playWalletSound('success')
      } else {
        const sats = extractSatsFromArgs(method, args)
        const desc =
          typeof (args as { description?: string })?.description === 'string' &&
          (args as { description: string }).description.trim()
            ? (args as { description: string }).description.trim()
            : undefined
        if (sats > 0) {
          recordAppActivity({
            origin: originator,
            kind: 'spent',
            sats,
            method,
            note: desc,
            txid,
          })
          playWalletSound('success')
        } else {
          recordWalletEvent({
            origin: originator,
            method,
            note: desc ?? 'Created transaction',
            txid,
          })
          playWalletSound('soft')
        }
      }
      // P2P createAction / signAction mutates toolbox outs — backup BRC-39.
      scheduleHistoryBackupPush(
        method === 'signAction' ? 'signAction' : 'createAction',
      )
    } else if (method === 'internalizeAction') {
      // BSV the app just credited must be selectable for the next createAction.
      const receivedTxid = extractTxid(result) ?? extractTxid(args)
      const isMerge = Boolean(
        result &&
          typeof result === 'object' &&
          !Array.isArray(result) &&
          (result as { isMerge?: unknown }).isMerge === true,
      )
      if (receivedTxid) await keepChangeOfSignedTx(receivedTxid)
      lapActionPhase(event.request_id, 'seal')
      if (isTokenReceiveArgs(method, args)) {
        if (!isMerge) playWalletSound('receive')
      } else if (isItemReceiveArgs(method, args)) {
        if (!isMerge) {
          paintAfterInternalizeItem(
            active,
            originator ?? WALLET_ACTIVITY_ORIGIN,
            args,
            result,
          )
          playWalletSound('receive')
        }
      } else if (isMerge) {
        console.info(
          `[brc100] internalizeAction already internalized (merge) — no Activity row or receive sound (${
            receivedTxid ? `${receivedTxid.slice(0, 12)}…` : 'no txid'
          })`,
        )
      } else {
        // Remittance requests identify the output but normally omit its value.
        // The validated wallet result is authoritative for the credited amount.
        const sats = extractInternalizedSats(result, args)
        if (sats > 0) {
          recordAppActivity({
            origin: originator,
            kind: 'earned',
            sats,
            method,
            txid: receivedTxid,
            note:
              typeof (args as { description?: unknown })?.description ===
              'string'
                ? (args as { description: string }).description
                : undefined,
          })
          playWalletSound('receive')
          announceCoinsReceived(sats)
        } else {
          console.info(
            `[brc100] internalizeAction credited no measurable amount — no Activity row (${
              receivedTxid ? `${receivedTxid.slice(0, 12)}…` : 'no txid'
            })`,
          )
          playWalletSound('soft')
        }
      }
      // A send publishes a fresh hero after its seal pass; a bridge receive had
      // no equivalent, so money an app credited stayed invisible until an
      // unrelated chain ingest happened to publish (issue #2).
      bumpBalanceAfterHeal()
      scheduleHistoryBackupPush('internalizeAction')
    } else if (isActionMethod(method)) {
      playWalletSound('soft')
    }

    if (automaticReservation) settleAutoPayReservation(automaticReservation, extractTxid(result))
    return { status: 200, body: JSON.stringify(result ?? {}) }
  } catch (error) {
    if (isActionMethod(method)) playWalletSound('error')
    if (error instanceof Brc100PrivacyBoundaryError) {
      return {
        status: error.status,
        body: JSON.stringify({
          status: 'error',
          code: error.code,
          description: error.message,
        }),
      }
    }
    const flat = flattenJsonError(error)
    const code =
      error instanceof MarketListingError
        ? error.code
        : flat.code
    return {
      status: 400,
      body: JSON.stringify({
        status: 'error',
        ...(code ? { code } : {}),
        description: flat.description,
      }),
    }
  }
}
