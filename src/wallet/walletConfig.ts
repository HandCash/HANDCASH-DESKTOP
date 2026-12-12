import { storageRegistry } from '../storage/registry'
/**
 * Wallet configuration chosen at setup (and editable later in Settings).
 * History backup on BRC-CLOUD is the default. Custody keys remain local.
 */
import { durableGetItem, durableRemoveItem, durableSetItem } from './durableStorage'
export {
  DEFAULT_HANDCASH_SERVICE_ROOT_KEY,
  HANDCASH_BACKUP_SERVICE_ID,
  HANDCASH_BACKUP_SERVICE_IDENTITY_KEY,
  HANDCASH_SERVICE_ROOT_KEY,
  KNOWN_HANDCASH_BACKUP_ORIGINS,
} from './handcashTrustRoot'

const KEY = storageRegistry.walletConfig.key
const DEPRECATED_CLOUD_KEY_STORAGE_KEYS = [
  'handcash.brc100.trustholderEnrollments.v1',
  'handcash.brc100.trustholderSharePlan.v1',
] as const

function purgeDeprecatedCloudKeyState(): void {
  for (const key of DEPRECATED_CLOUD_KEY_STORAGE_KEYS) {
    durableRemoveItem(key)
  }
}

/** Canonical externally reachable BRC-CLOUD origin. */
export const PUBLIC_BRC_CLOUD_ORIGIN =
  'https://brc-cloud.bcryderman.workers.dev'

/** Public BRC-CLOUD origin (handles, history). Vite dev uses same-origin proxy. */
export const DEFAULT_BRC_CLOUD_BASE_URL = (() => {
  const fromEnv =
    typeof import.meta !== 'undefined' &&
    typeof import.meta.env?.VITE_BRC_CLOUD_BASE_URL === 'string' &&
    import.meta.env.VITE_BRC_CLOUD_BASE_URL.trim()
  if (fromEnv) return fromEnv
  if (typeof import.meta !== 'undefined' && import.meta.env?.DEV) return ''
  return PUBLIC_BRC_CLOUD_ORIGIN
})()

export const DEFAULT_METANET_HANDLES_BASE_URL =
  (typeof import.meta !== 'undefined' &&
    typeof import.meta.env?.VITE_METANET_HANDLES_BASE_URL === 'string' &&
    import.meta.env.VITE_METANET_HANDLES_BASE_URL.trim()) ||
  DEFAULT_BRC_CLOUD_BASE_URL

/** Same host as handles — history lives on BRC-CLOUD. */
export const DEFAULT_HISTORY_BACKUP_SETUP_URL =
  (typeof import.meta !== 'undefined' &&
    typeof import.meta.env?.VITE_HISTORY_BACKUP_BASE_URL === 'string' &&
    import.meta.env.VITE_HISTORY_BACKUP_BASE_URL.trim()) ||
  DEFAULT_BRC_CLOUD_BASE_URL

/**
 * HandCash UTXO set by key proof (BRC-CLOUD `workers/handcash-utxos`). Requests
 * are signed by the export's own keys; answers are sealed to a one-time key.
 */
export const HANDCASH_UTXO_SET_URL =
  (typeof import.meta !== 'undefined' &&
    typeof import.meta.env?.VITE_HANDCASH_UTXO_SET_URL === 'string' &&
    import.meta.env.VITE_HANDCASH_UTXO_SET_URL.trim()) ||
  'https://handcash-utxos.bcryderman.workers.dev'

/** Marketplace operator identity committed by every signed listing. */
export const MARKET_FEE_IDENTITY_KEY =
  (typeof import.meta !== 'undefined' &&
    typeof import.meta.env?.VITE_MARKET_FEE_IDENTITY_KEY === 'string' &&
    import.meta.env.VITE_MARKET_FEE_IDENTITY_KEY.trim()) ||
  '0365ee5b1907426b54e10ef9e4474c26f12329e67bdc63657ec61e9ed9c230b43d'

/**
 * @deprecated Legacy v1 static mainnet P2PKH destination of MARKET_FEE_IDENTITY_KEY.
 * New v2 listings derive a fresh per-settlement BRC-29 fee address from
 * `MARKET_FEE_IDENTITY_KEY` + listing `nonce` (`deriveMarketFeeAddress`).
 * Retained solely for settling/verifying legacy v1 listings.
 */
export const MARKET_FEE_PAY_TO_ADDRESS = '17M4gYpygf4GvbFuS65z4fV6712t9Kth4Y'

/** Five percent, included in the buyer's advertised total (seller receives 95%). */
export const MARKET_FEE_BASIS_POINTS = 500

/** items-market origin that hosts the Desktop swap ("Add money") flow. */
export const DEFAULT_MARKET_BASE_URL =
  (typeof import.meta !== 'undefined' &&
    typeof import.meta.env?.VITE_MARKET_BASE_URL === 'string' &&
    import.meta.env.VITE_MARKET_BASE_URL.trim()) ||
  'https://handcash.io'

/** Swap crypto for Bitcoin SV; pays into this device over the BRC-100 bridge. */
export const ADD_MONEY_URL = `${DEFAULT_MARKET_BASE_URL.replace(/\/+$/, '')}/wallet/swap`

/**
 * Claim $handle → identityKey (items-market `/claim-handle`).
 * Default: preprod until prod secrets are live; override with VITE_CLAIM_HANDLE_URL.
 */
export const CLAIM_HANDLE_URL =
  (typeof import.meta !== 'undefined' &&
    typeof import.meta.env?.VITE_CLAIM_HANDLE_URL === 'string' &&
    import.meta.env.VITE_CLAIM_HANDLE_URL.trim()) ||
  'https://preprod-market.handcash.io/claim-handle'

/**
 * HandCash key recovery (items-market `/migrate`). Opened from Settings →
 * Import so a signed-in HandCash account can hand its history to the scan.
 * Default: preprod until it ships to production; override with VITE_MIGRATE_URL.
 */
export const MIGRATE_URL =
  (typeof import.meta !== 'undefined' &&
    typeof import.meta.env?.VITE_MIGRATE_URL === 'string' &&
    import.meta.env.VITE_MIGRATE_URL.trim()) ||
  'https://preprod-market.handcash.io/migrate'

/** `/migrate` opened by a saved import that is waiting for the account's history. */
export const MIGRATE_HINTS_URL = `${MIGRATE_URL}?from=wallet-import`
/** Login/export from onboarding or an existing wallet's Settings. */
export const MIGRATE_LOGIN_URL = `${MIGRATE_URL}?from=wallet-login`

export type WalletConfigMode = 'history' | 'none'

export type WalletConfigPrefs = {
  mode: WalletConfigMode | null
  /** History host URL when history backup is enabled. */
  historyBaseUrl: string
  configuredAt: number | null
}

const DEFAULTS: WalletConfigPrefs = {
  mode: null,
  historyBaseUrl: '',
  configuredAt: null,
}

export function getWalletConfigPrefs(): WalletConfigPrefs {
  purgeDeprecatedCloudKeyState()
  try {
    const raw = durableGetItem(KEY)
    if (!raw) return { ...DEFAULTS }
    const parsed = JSON.parse(raw) as {
      mode?: unknown
      historyBaseUrl?: unknown
      configuredAt?: unknown
      backupServiceUrls?: unknown
    }
    const next: WalletConfigPrefs = {
      // Legacy "recommended" included active key-share providers. Treat it as
      // history-only; never retain or act on its provider URLs.
      mode:
        parsed.mode === 'recommended' || parsed.mode === 'history'
          ? 'history'
          : parsed.mode === 'none'
            ? 'none'
            : null,
      historyBaseUrl:
        typeof parsed.historyBaseUrl === 'string' ? parsed.historyBaseUrl : '',
      configuredAt:
        typeof parsed.configuredAt === 'number' ? parsed.configuredAt : null,
    }
    if (parsed.mode === 'recommended' || parsed.backupServiceUrls !== undefined) {
      durableSetItem(KEY, JSON.stringify(next))
    }
    return next
  } catch {
    return { ...DEFAULTS }
  }
}

export function setWalletConfigPrefs(
  patch: Partial<WalletConfigPrefs>,
): WalletConfigPrefs {
  const current = getWalletConfigPrefs()
  const next: WalletConfigPrefs = {
    ...current,
    ...patch,
  }
  durableSetItem(KEY, JSON.stringify(next))
  return next
}

export type WalletConfigOption = {
  id: WalletConfigMode
  title: string
  description: string
  disabled: boolean
  disabledReason?: string
  warning?: string
}

export function listWalletConfigOptions(): WalletConfigOption[] {
  const options: WalletConfigOption[] = [
    {
      id: 'history',
      title: 'History backup',
      description:
        'HandCash history, friends, and spend locks across devices. Keys stay only on your devices (phrase / slices).',
      disabled: false,
    },
    {
      id: 'none',
      title: 'More advanced — no backup services',
      description: 'Local vault only. You are responsible for phrase or BRC-140 slices.',
      disabled: false,
      warning:
        'No remote recovery or device parity. Losing this device without an offline backup means losing access.',
    },
  ]
  return options
}
