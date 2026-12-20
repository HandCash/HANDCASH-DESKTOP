/**
 * Frozen BRC-100 surface.
 *
 * Method names are protocol, not implementation details. Feature code may
 * provide handlers for these names but must not invent a second list.
 */
export const PUBLIC_BRC100_METHODS = [
  'getVersion',
  'getNetwork',
  'getHeight',
  'getHeaderForHeight',
  'health',
  'appAuthChallenge',
  'appAuthVerify',
] as const

export const SILENT_AUTH_BRC100_METHODS = ['isAuthenticated'] as const

export const CONNECT_BRC100_METHODS = ['waitForAuthentication'] as const

/**
 * Connected-app read methods that touch wallet identity, balance, actions,
 * outputs, or certificates. Each enforces an explicit privacy / isolation
 * boundary rather than inheriting blanket wallet visibility from Connect.
 */
export const WALLET_READ_BRC100_METHODS = [
  'getPublicKey',
  'getBalance',
  'listActions',
  'listOutputs',
  'listCertificates',
] as const

export const ORIGIN_ISOLATED_READ_METHODS = [
  'listActions',
  'listOutputs',
] as const

export const BALANCE_READ_BRC100_METHODS = ['getBalance'] as const

export const IDENTITY_READ_BRC100_METHODS = ['getPublicKey'] as const

export const ACTION_BRC100_METHODS = [
  'createAction',
  'signAction',
  'abortAction',
  'internalizeAction',
  'relinquishOutput',
  'relinquishCertificate',
  'createSignature',
  'createHmac',
  'createAdminIdentityProof',
  'createMarketListingAdvert',
  'createMarketPurchaseIntent',
  'purchaseMarketListing',
  'createCancelMarketListingAdvert',
  'issueBntAsset',
  'mintBntAsset',
  'transferBntAsset',
  'withdrawLtc',
  'sendCoins',
  'sendArcUsd',
  'executeArcUsdcFractionalize',
  'executeArcUsdcRedeem',
  'encrypt',
  'decrypt',
  'revealCounterpartyKeyLinkage',
  'revealSpecificKeyLinkage',
  'proveCertificate',
  'acquireCertificate',
] as const

export const MIGRATION_BRC100_METHODS = [
  'getLegacyAddress',
  'refreshLegacyAddress',
  'listMigrationTxids',
  'openKeyRecovery',
  'beginHandCashImport',
  'completeHandCashImport',
] as const

/**
 * Application identity exposure modes.
 * - `account`: standard BRC-100 account identity key (default for interoperability).
 * - `pairwise`: deterministic, origin-scoped public key derived under
 *   `APP_SCOPED_IDENTITY_PROTOCOL` so apps cannot correlate users across origins.
 */
export const APP_IDENTITY_MODES = ['account', 'pairwise'] as const
export type AppIdentityMode = (typeof APP_IDENTITY_MODES)[number]

/** Reserved BRC-43 protocol used solely by the wallet to derive pairwise app identities. */
export const APP_SCOPED_IDENTITY_PROTOCOL = [2, 'handcash app identity'] as const

/**
 * Wallet-engine internal `specOp*` basket/label identifiers (64-hex magic IDs).
 * Third-party BRC-100 callers must never invoke these via listOutputs, listActions,
 * or createAction.
 */
export const WALLET_INTERNAL_SPECOP_IDS = [
  '893b7646de0e1c9f741bd6e9169b76a8847ae34adef7bef1e6a285371206d2e8', // specOpWalletBalance
  '284570a6213a74ba861c38b1cf790e1e400d9cf9324454b76ea98860b6031c1a', // specOpWalletManagedUtxos
  '5a76fd430a311f8bc0553859061710a4475c19fed46e2ff95969aa918e612e57', // specOpInvalidChange
  'a4979d28ced8581e9c1c92f1001cc7cb3aabf8ea32e10888ad898f0a509a3929', // specOpSetWalletChangeParams
  'ac6b20a3bb320adafecd637b25c84b792ad828d3aa510d05dc841481f664277d', // specOpNoSendActions
  '97d4eb1e49215e3374cc2c1939a7c43a55e95c7427bf2d45ed63e3b4e0c88153', // specOpFailedActions
  'a496e747fc3ad5fabdd4ae8f91184e71f87539bd3d962aa2548942faaaf0047a', // specOpThrowReviewActions
] as const

/** Wallet-internal cash/change baskets that third-party apps must never read or write directly. */
export const WALLET_INTERNAL_BASKETS = ['default', 'change'] as const

export type PublicBrc100Method = (typeof PUBLIC_BRC100_METHODS)[number]
export type WalletReadBrc100Method = (typeof WALLET_READ_BRC100_METHODS)[number]
export type ActionBrc100Method = (typeof ACTION_BRC100_METHODS)[number]
export type MigrationBrc100Method = (typeof MIGRATION_BRC100_METHODS)[number]

const publicMethods: ReadonlySet<string> = new Set(PUBLIC_BRC100_METHODS)
const silentAuthMethods: ReadonlySet<string> = new Set(SILENT_AUTH_BRC100_METHODS)
const connectMethods: ReadonlySet<string> = new Set(CONNECT_BRC100_METHODS)
const walletReadMethods: ReadonlySet<string> = new Set(WALLET_READ_BRC100_METHODS)
const originIsolatedReadMethods: ReadonlySet<string> = new Set(ORIGIN_ISOLATED_READ_METHODS)
const balanceReadMethods: ReadonlySet<string> = new Set(BALANCE_READ_BRC100_METHODS)
const identityReadMethods: ReadonlySet<string> = new Set(IDENTITY_READ_BRC100_METHODS)
const actionMethods: ReadonlySet<string> = new Set(ACTION_BRC100_METHODS)
const migrationMethods: ReadonlySet<string> = new Set(MIGRATION_BRC100_METHODS)
const internalSpecOpIds: ReadonlySet<string> = new Set(WALLET_INTERNAL_SPECOP_IDS)
const internalBaskets: ReadonlySet<string> = new Set(WALLET_INTERNAL_BASKETS)

export function isAppIdentityMode(value: unknown): value is AppIdentityMode {
  return value === 'account' || value === 'pairwise'
}

export const brc100Contract = Object.freeze({
  isPublicMethod: (method: string): boolean => publicMethods.has(method),
  isSilentAuthMethod: (method: string): boolean => silentAuthMethods.has(method),
  isConnectMethod: (method: string): boolean => connectMethods.has(method),
  isWalletReadMethod: (method: string): boolean => walletReadMethods.has(method),
  isOriginIsolatedReadMethod: (method: string): boolean => originIsolatedReadMethods.has(method),
  isBalanceReadMethod: (method: string): boolean => balanceReadMethods.has(method),
  isIdentityReadMethod: (method: string): boolean => identityReadMethods.has(method),
  // Payments and legacy action approval authorize one payload and execution.
  // Explicitly declared, non-financial protocol features may instead use a
  // separately approved, scoped permission session; payment methods never do.
  isActionMethod: (method: string): boolean => actionMethods.has(method),
  isMigrationMethod: (method: string): boolean => migrationMethods.has(method),
  isInternalSpecOp: (value: unknown): boolean =>
    typeof value === 'string' && internalSpecOpIds.has(value.trim().toLowerCase()),
  isReservedInternalBasket: (basket: unknown): boolean => {
    if (typeof basket !== 'string') return false
    const normalized = basket.trim().toLowerCase()
    if (!normalized) return true
    if (internalBaskets.has(normalized)) return true
    if (internalSpecOpIds.has(normalized)) return true
    if (normalized.startsWith('admin')) return true
    if (normalized.startsWith('specop')) return true
    return false
  },
  isAppIdentityMode,
})
