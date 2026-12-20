import { COIN_INFO, coinChainOfApprovalTitle } from './coins/coinChains'
import { plaintextHostAllowed } from './bridgeOrigin'
import { isAppPrincipalKey, parseAppPrincipalKey } from './appIdentityCert'

export type AppPermissionScope = {
  id: string
  label: string
  /** One-line summary shown on chips and detail header. */
  description: string
  /** Short bullets for the detail subcontext. */
  allows: string[]
  /** BRC-100 methods whose access this scope describes. */
  methods: string[]
}

const WALLET_ACCESS_SCOPE: AppPermissionScope = {
  id: 'wallet-access',
  label: 'View only, no spending',
  description:
    'Use connected, non-spending wallet APIs. Spending, signatures, encryption, identity proofs, and protected inventory require separate approval.',
  allows: [
    'App-specific public keys',
    'Balance, app activity, and ordinary outputs',
    'HMAC creation and signature verification',
    'No silent spending, signing, encryption, or protected inventory',
  ],
  methods: [
    'getPublicKey',
    'getBalance',
    'listActions',
    'abortAction',
    'listOutputs',
    'listCertificates',
    'discoverByIdentityKey',
    'discoverByAttributes',
    'createHmac',
    'verifyHmac',
    'verifySignature',
  ],
}

const RECEIVE_SCOPE: AppPermissionScope = {
  id: 'receive',
  label: 'Receive BSV',
  description:
    'Accept plain BSV this app sends you automatically. Items and tokens require a separate grant.',
  allows: [
    'Incoming plain BSV from this app',
    'Accepted without a second prompt',
    'No collectables or tokens',
  ],
  methods: ['internalizeAction'],
}

const ITEM_VIEW_SCOPE: AppPermissionScope = {
  id: 'items-view',
  label: 'View collectables',
  description:
    'List only the collectables covered by the inventory grant you approved for this app.',
  allows: ['Approved 1Sat inventory', 'Approved collection, app, creator, or item filters'],
  methods: ['listOutputs'],
}

const TOKEN_VIEW_SCOPE: AppPermissionScope = {
  id: 'tokens-view',
  label: 'View tokens',
  description:
    'List only the tokens covered by the inventory grant you approved for this app.',
  allows: ['Approved token inventory', 'Approved token filters'],
  methods: ['listOutputs'],
}

const ITEM_RECEIVE_SCOPE: AppPermissionScope = {
  id: 'items-receive',
  label: 'Receive items & tokens',
  description:
    'Accept collectables and tokens into your inventory without another receive prompt.',
  allows: ['Receive 1Sat collectables', 'Receive tokens', 'No permission to send them'],
  methods: ['internalizeAction'],
}

/** Capabilities granted by a fresh Connect authorization. */
export const CONNECT_GRANTED_SCOPES: AppPermissionScope[] = [
  WALLET_ACCESS_SCOPE,
  RECEIVE_SCOPE,
]

const PERSISTED_PERMISSION_SCOPES = [
  ITEM_VIEW_SCOPE,
  TOKEN_VIEW_SCOPE,
  ITEM_RECEIVE_SCOPE,
] as const

export const AUTO_PAY_SCOPE: AppPermissionScope = {
  id: 'auto-pay',
  label: 'Auto-pay',
  description:
    'Auto-approve matching BSV payments within your limits. Never covers collectables or tokens. Turn off anytime.',
  allows: ['BSV payments under your max', 'Within your time window', 'Never spends items or tokens'],
  methods: ['createAction', 'signAction'],
}

export type PermissionGrantSnapshot = {
  acceptIncomingFunds: boolean
  itemAccess: {
    view: 'none' | 'all' | 'filtered'
    canReceive: boolean
  }
  tokenAccess: {
    view: 'none' | 'all' | 'filtered'
  }
  autoPayEnabled: boolean
}

/** Return only permissions currently persisted for a connected app. */
export function grantedPermissionScopes(
  grants: PermissionGrantSnapshot,
): AppPermissionScope[] {
  const scopes = [WALLET_ACCESS_SCOPE]
  if (grants.acceptIncomingFunds) scopes.push(RECEIVE_SCOPE)
  if (grants.itemAccess.view !== 'none') scopes.push(ITEM_VIEW_SCOPE)
  if (grants.tokenAccess.view !== 'none') scopes.push(TOKEN_VIEW_SCOPE)
  if (grants.itemAccess.canReceive) scopes.push(ITEM_RECEIVE_SCOPE)
  if (grants.autoPayEnabled) scopes.push(AUTO_PAY_SCOPE)
  return scopes
}

const ALL_PERMISSION_SCOPES: AppPermissionScope[] = [
  ...CONNECT_GRANTED_SCOPES,
  ...PERSISTED_PERMISSION_SCOPES,
  AUTO_PAY_SCOPE,
]

export function getPermissionScope(scopeId: string): AppPermissionScope | null {
  // Legacy alias — auto-accept funds is the Connect "receive" scope.
  const normalized = scopeId === 'accept-incoming' ? 'receive' : scopeId
  return ALL_PERMISSION_SCOPES.find((scope) => scope.id === normalized) ?? null
}

const certifiedAppNames = new Map<string, { name: string; trustedFirstParty: boolean }>()

export function rememberAppPrincipalName(
  principalOrKey: string,
  name: string,
  trustedFirstParty = false,
): void {
  const trimmed = name.trim()
  if (!trimmed) return
  const key = parseAppPrincipalKey(principalOrKey) ?? principalOrKey.trim().toLowerCase()
  certifiedAppNames.set(`app:${key}`, { name: trimmed, trustedFirstParty })
}

export function normalizeAppHost(origin: string | undefined): string {
  if (!origin || !origin.trim()) return 'unknown-app'
  const trimmed = origin.trim()
  if (isAppPrincipalKey(trimmed)) return trimmed.toLowerCase()
  const raw = trimmed.toLowerCase()
  try {
    if (raw.includes('://')) return new URL(raw).host
  } catch {
    // fall through
  }
  return raw.replace(/^www\./, '')
}

/**
 * Suffixes where the app owns a subdomain rather than the registrable domain, so
 * the leftmost label names the app: brc-cloud.bcryderman.workers.dev is BRC
 * Cloud, not "Workers".
 */
const APP_SUBDOMAIN_SUFFIXES = [
  'workers.dev',
  'pages.dev',
  'github.io',
  'vercel.app',
  'netlify.app',
  'fly.dev',
  'onrender.com',
  'herokuapp.com',
]

const NAME_ACRONYMS = new Set(['brc', 'bsv', 'bsva', 'nft', 'api', 'ai', 'dao', 'p2p'])

function titleCaseLabel(label: string): string {
  return label
    .split(/[-_]/)
    .filter(Boolean)
    .map((w) => (NAME_ACRONYMS.has(w) ? w.toUpperCase() : w.charAt(0).toUpperCase() + w.slice(1)))
    .join(' ')
}

const HANDCASH_NAMED_HOSTS = new Set([
  'handcash.io',
  'www.handcash.io',
  'app.handcash.io',
  'iae-app.handcash.io',
  'market.handcash.io',
  'preprod-market.handcash.io',
  'market-v2.handcash.io',
])

/** handcash.vercel.app, hand-cash.co and h4ndca5h.app all fold to "handcash". */
function claimsHandCashName(name: string): boolean {
  return name
    .toLowerCase()
    .replace(/4/g, 'a')
    .replace(/5/g, 's')
    .replace(/[^a-z]/g, '')
    .includes('handcash')
}

/**
 * Turn a host into a readable app name: example.com → Example. A name that
 * reads as HandCash on a host HandCash does not own, one from an IDN host, or
 * a local host anyone on this device can claim shows the bare host instead:
 * the prompt title is what the user trusts.
 */
export function appDisplayName(origin: string | undefined, overrideName?: string): string {
  const host = normalizeAppHost(origin)
  if (host === 'unknown-app') return 'Unknown app'

  const appKey = parseAppPrincipalKey(host)
  if (appKey) {
    const remembered = certifiedAppNames.get(host)
    const candidate = overrideName?.trim() || remembered?.name
    if (candidate && (remembered?.trustedFirstParty || !claimsHandCashName(candidate))) {
      return candidate
    }
    return `App ${appKey.slice(0, 8)}…${appKey.slice(-6)}`
  }

  const base = host.split(':')[0] ?? host
  if (base === 'localhost' || base === '127.0.0.1') return 'Local app'
  if (HANDCASH_NAMED_HOSTS.has(base)) return 'HandCash'
  // Any local process may claim a loopback or private host over plain http;
  // a derived name ("market.localhost" → Market) would lend it an identity.
  if (plaintextHostAllowed(base)) return base

  const name = derivedAppName(base, host)
  if (claimsHandCashName(name) || base.split('.').some((label) => label.startsWith('xn--'))) {
    return base
  }
  return name
}

function derivedAppName(base: string, host: string): string {
  const hosted = APP_SUBDOMAIN_SUFFIXES.find((suffix) => base.endsWith(`.${suffix}`))
  if (hosted) {
    const own = base.slice(0, -(hosted.length + 1)).split('.')[0]
    if (own) return titleCaseLabel(own)
  }

  const parts = base.split('.').filter(Boolean)
  const skip = new Set(['www', 'app', 'www2', 'm', 'api', 'dev', 'staging'])
  let label = parts[0] ?? host
  if (parts.length >= 2 && skip.has(parts[0]!)) {
    label = parts[1]!
  } else if (parts.length >= 3 && parts[parts.length - 2]!.length <= 3) {
    // foo.co.uk → foo
    label = parts[parts.length - 3] ?? label
  } else if (parts.length >= 2) {
    label = parts[parts.length - 2] ?? label
  }

  return titleCaseLabel(label)
}

export function appHomepage(origin: string | undefined): string | null {
  const host = normalizeAppHost(origin)
  if (host === 'unknown-app' || isAppPrincipalKey(host)) return null
  if (host === 'localhost' || host.startsWith('127.0.0.1')) {
    return `http://${host}`
  }
  return `https://${host}`
}

/**
 * Favicon candidates, served only by the app itself.
 *
 * A favicon proxy would tell a third party every app the user connects to, so
 * a missing icon falls back to our vector app mark instead.
 */
export function appFaviconCandidates(origin: string | undefined): string[] {
  const home = appHomepage(origin)
  if (!home) return []
  return [
    `${home}/apple-touch-icon.png`,
    `${home}/favicon.svg`,
    `${home}/favicon.png`,
    `${home}/favicon.ico`,
  ]
}

export function appInitials(origin: string | undefined): string {
  const name = appDisplayName(origin)
  const bits = name.split(/\s+/).filter(Boolean)
  if (bits.length >= 2) return `${bits[0]![0]}${bits[1]![0]}`.toUpperCase()
  return name.slice(0, 2).toUpperCase()
}

export function humanActionCopy(
  method: string,
  title?: string,
): { eyebrow: string; verb: string } {
  if (title === 'App feature access' || title === 'Wallet feature access') return { eyebrow: 'Wallet feature access', verb: 'wants to use these app capabilities' }
  if (title === 'Point masking') {
    return { eyebrow: 'Point masking', verb: 'wants to mask points with a wallet-held secret' }
  }
  if (method === 'walletPayment') {
    return { eyebrow: 'Payment', verb: 'needs your approval to pay' }
  }
  if (title === 'Send item' || title === 'Confirm item send' || title === 'Release item') {
    return { eyebrow: 'Item transfer', verb: 'wants to send or release a collectable' }
  }
  if (
    title === 'Send token' ||
    title === 'Confirm token send' ||
    title === 'Release token'
  ) {
    return { eyebrow: 'Token transfer', verb: 'wants to send or release a fungible token' }
  }
  if (title === 'Mint token') {
    return {
      eyebrow: 'Identity mint',
      verb: 'wants to mint a token backed by your identity',
    }
  }
  if (title === 'Receive token') {
    return { eyebrow: 'Receive token', verb: 'wants to add a fungible token to your inventory' }
  }
  if (title === 'Receive item') {
    return { eyebrow: 'Receive item', verb: 'wants to add a collectable to your inventory' }
  }
  if (title === 'View tokens') {
    return { eyebrow: 'View tokens', verb: 'wants to see tokens in your wallet' }
  }
  if (title === 'View Ordinals' || title === 'View items' || method === 'listOutputs') {
    return { eyebrow: 'View Ordinals', verb: 'wants to see Ordinals in your wallet' }
  }
  switch (method) {
    case 'getBalance':
      return { eyebrow: 'View BSV balance', verb: 'wants to see your BSV balance' }
    case 'listLtcDeposits':
      return { eyebrow: 'View Litecoin balance', verb: 'wants to see your Litecoin balance' }
    case 'listArcUsd':
      return { eyebrow: 'View USDC balance', verb: 'wants to see your USDC balance' }
    case 'listCoins': {
      if (title === 'Approve Solana payment') {
        return { eyebrow: 'View Solana balance', verb: 'wants to see your Solana balance' }
      }
      const chain = coinChainOfApprovalTitle(title)
      const label = chain ? COIN_INFO[chain].label : 'coin'
      return { eyebrow: `View ${label} balance`, verb: `wants to see your ${label} balance` }
    }
    case 'createAction':
      return { eyebrow: 'Payment request', verb: 'wants to make a payment' }
    case 'sendCoins': {
      if (title === 'Approve Solana payment') {
        return { eyebrow: 'Payment request', verb: 'wants to make a Solana payment' }
      }
      const chain = coinChainOfApprovalTitle(title)
      return { eyebrow: 'Payment request', verb: chain ? `wants to make a ${COIN_INFO[chain].label} payment` : 'wants to make a payment' }
    }
    case 'sendArcUsd':
      return { eyebrow: 'Payment request', verb: 'wants to make a USDC payment' }
    case 'signAction':
      return { eyebrow: 'Confirm payment', verb: 'wants you to confirm a payment' }
    case 'internalizeAction':
      return { eyebrow: 'Incoming funds', verb: 'wants to add funds to your wallet' }
    case 'decrypt':
      return { eyebrow: 'Decrypt', verb: 'wants to decrypt data with your keys' }
    case 'createSignature':
      if (title === 'Prove wallet identity') {
        return {
          eyebrow: 'Identity proof',
          verb: 'wants proof that this wallet approved its challenge',
        }
      }
      return { eyebrow: 'Signature', verb: 'wants a signature from your wallet' }
    case 'revealCounterpartyKeyLinkage':
    case 'revealSpecificKeyLinkage':
      return { eyebrow: 'Key access', verb: 'wants to reveal key linkage details' }
    case 'acquireCertificate':
    case 'proveCertificate':
    case 'relinquishCertificate':
      return { eyebrow: 'Certificate', verb: 'wants to use a wallet certificate' }
    case 'relinquishOutput':
      return { eyebrow: 'Release funds', verb: 'wants to relinquish a wallet output' }
    default:
      return { eyebrow: 'Wallet request', verb: 'wants to use your wallet' }
  }
}
