/**
 * Pinned HandCash cryptographic trust root for service discovery and first-party
 * app certificates.
 *
 * Trust is anchored in the HandCash service identity key rather than a hardcoded
 * hostname so services (such as BRC-39 wallet backup on workers.dev) can move
 * domains via signed service directory updates without breaking existing installs.
 */

import { BigNumber, KeyDeriver, PrivateKey, PublicKey, Signature, Utils } from '@bsv/sdk'

const COMPRESSED_SECP256K1_HEX = /^(02|03)[0-9a-f]{64}$/i
const EVEN_HEX = /^(?:[0-9a-f]{2})+$/i

/** BRC-3 protocol & key ID used when signing trust-root artifacts via HandCash BRC-100 createSignature. */
export const HANDCASH_TRUST_ROOT_PROTOCOL = [2, 'handcash trust root'] as const
export const HANDCASH_TRUST_ROOT_KEY_ID = '1'

/**
 * Default pinned HandCash root authority public key (user's dedicated HC Vault Account)
 * plus the existing HandCash handle certifier key (`HANDLE_CERTIFIERS[HOME_HANDLE_DOMAIN]`).
 * Override with VITE_HANDCASH_SERVICE_ROOT_KEY for testing or custom builds.
 */
export const DEFAULT_HANDCASH_SERVICE_ROOT_KEY =
  '03e89e3d48736fb60577fb7f19f5d7e78317cb5dad64ba5148bf4bff9938b409e1'

export const LEGACY_HANDCASH_CERTIFIER_KEY =
  '027bf8f661e41618907329e78a0460ffe4a9b3c59dbc9fda49ccb4e08317b7de55'

export const HANDCASH_SERVICE_ROOT_KEY = (
  (typeof import.meta !== 'undefined' &&
    typeof import.meta.env?.VITE_HANDCASH_SERVICE_ROOT_KEY === 'string' &&
    import.meta.env.VITE_HANDCASH_SERVICE_ROOT_KEY.trim()) ||
  DEFAULT_HANDCASH_SERVICE_ROOT_KEY
).toLowerCase()

/** Pinned root/certifier keys accepted for signed HandCash service directories and first-party certs. */
export const HANDCASH_PINNED_ROOT_KEYS: readonly string[] = Array.from(
  new Set([HANDCASH_SERVICE_ROOT_KEY, LEGACY_HANDCASH_CERTIFIER_KEY]),
)

/** Logical service identifier for HandCash-hosted BRC-39 wallet history backup. */
export const HANDCASH_BACKUP_SERVICE_ID = 'handcash-brc39-backup'

/**
 * Pinned HandCash BRC-39 backup service identity key.
 * Defaults to HANDCASH_SERVICE_ROOT_KEY until delegated via signed directory.
 */
export const HANDCASH_BACKUP_SERVICE_IDENTITY_KEY = (
  (typeof import.meta !== 'undefined' &&
    typeof import.meta.env?.VITE_HANDCASH_BACKUP_SERVICE_IDENTITY_KEY === 'string' &&
    import.meta.env.VITE_HANDCASH_BACKUP_SERVICE_IDENTITY_KEY.trim()) ||
  HANDCASH_SERVICE_ROOT_KEY
).toLowerCase()

/**
 * Known HandCash backup service origins (current workers.dev + canonical domain).
 * Existing installs that persisted one of these URLs are automatically treated as
 * anchored to HANDCASH_BACKUP_SERVICE_IDENTITY_KEY rather than locked to a hostname.
 */
export const KNOWN_HANDCASH_BACKUP_ORIGINS: readonly string[] = [
  'https://brc-cloud.bcryderman.workers.dev',
  'https://brc-cloud.handcash.io',
]

/** BRC-211 service ids for HandCash-hosted Toolbox wallet storage (main / test). */
export const HANDCASH_WALLET_STORAGE_SERVICE_ID_MAIN = 'handcash-wallet-storage'
export const HANDCASH_WALLET_STORAGE_SERVICE_ID_TEST = 'handcash-wallet-storage-test'

/**
 * Verified live Cloudflare HandCash wallet-storage identity public keys
 * (returned in BRC-103/104 `initialResponse.identityKey` and Toolbox `makeAvailable().storageIdentityKey`).
 * Override with VITE_HANDCASH_WALLET_STORAGE_IDENTITY_KEY[_TEST] for custom builds.
 */
export const DEFAULT_HANDCASH_WALLET_STORAGE_IDENTITY_KEY_MAIN =
  '0219f4d6dd298ff417997787de5ab7704630c4f6c3d4421d77647f8b2e3b7086bf'

export const DEFAULT_HANDCASH_WALLET_STORAGE_IDENTITY_KEY_TEST =
  '0268c52d48e5ba57fa21b2369d79cda201646e4a8ea01d64bfa9821f61fff7f9dc'

export const HANDCASH_WALLET_STORAGE_IDENTITY_KEY_MAIN = (
  (typeof import.meta !== 'undefined' &&
    typeof import.meta.env?.VITE_HANDCASH_WALLET_STORAGE_IDENTITY_KEY === 'string' &&
    import.meta.env.VITE_HANDCASH_WALLET_STORAGE_IDENTITY_KEY.trim()) ||
  DEFAULT_HANDCASH_WALLET_STORAGE_IDENTITY_KEY_MAIN
).toLowerCase()

export const HANDCASH_WALLET_STORAGE_IDENTITY_KEY_TEST = (
  (typeof import.meta !== 'undefined' &&
    typeof import.meta.env?.VITE_HANDCASH_WALLET_STORAGE_IDENTITY_KEY_TEST === 'string' &&
    import.meta.env.VITE_HANDCASH_WALLET_STORAGE_IDENTITY_KEY_TEST.trim()) ||
  DEFAULT_HANDCASH_WALLET_STORAGE_IDENTITY_KEY_TEST
).toLowerCase()

export function defaultHandCashWalletStorageIdentityKey(chain: 'main' | 'test'): string {
  return chain === 'main'
    ? HANDCASH_WALLET_STORAGE_IDENTITY_KEY_MAIN
    : HANDCASH_WALLET_STORAGE_IDENTITY_KEY_TEST
}

export function walletStorageServiceIdForChain(chain: 'main' | 'test'): string {
  return chain === 'main'
    ? HANDCASH_WALLET_STORAGE_SERVICE_ID_MAIN
    : HANDCASH_WALLET_STORAGE_SERVICE_ID_TEST
}

/**
 * Bootstrap transport hints for first-party HandCash wallet-storage identities.
 * Never a trust anchor: every connection pins the target identity key via BRC-103/104
 * and `makeAvailable().storageIdentityKey`, and signed BRC-211 reachability manifests
 * or pluggable overlay providers take precedence.
 */
export const BOOTSTRAP_WALLET_STORAGE_ENDPOINTS_BY_IDENTITY: Readonly<Record<string, readonly string[]>> = {
  [HANDCASH_WALLET_STORAGE_IDENTITY_KEY_MAIN]: [
    'https://handcash-wallet-storage.bcryderman.workers.dev',
  ],
  [HANDCASH_WALLET_STORAGE_IDENTITY_KEY_TEST]: [
    'https://handcash-wallet-storage-test.bcryderman.workers.dev',
  ],
}

const LEGACY_HANDCASH_WALLET_STORAGE_ORIGINS_MAIN = new Set([
  'https://handcash-wallet-storage.bcryderman.workers.dev',
  'https://wallet-storage.handcash.io',
])

const LEGACY_HANDCASH_WALLET_STORAGE_ORIGINS_TEST = new Set([
  'https://handcash-wallet-storage-test.bcryderman.workers.dev',
  'https://wallet-storage-test.handcash.io',
])

/**
 * Map a previously persisted HandCash wallet-storage URL (including legacy workers.dev
 * or nonexistent `wallet-storage.handcash.io` entries) to its canonical identity key.
 */
export function knownWalletStorageIdentityKeyForUrl(url: string | null | undefined): string | null {
  const norm = normalizeHttpsServiceBaseUrl(url)
  if (!norm) return null
  const lower = norm.toLowerCase()
  if (LEGACY_HANDCASH_WALLET_STORAGE_ORIGINS_MAIN.has(lower)) {
    return HANDCASH_WALLET_STORAGE_IDENTITY_KEY_MAIN
  }
  if (LEGACY_HANDCASH_WALLET_STORAGE_ORIGINS_TEST.has(lower)) {
    return HANDCASH_WALLET_STORAGE_IDENTITY_KEY_TEST
  }
  return null
}

export function isCompressedSecp256k1Hex(value: unknown): value is string {
  return typeof value === 'string' && COMPRESSED_SECP256K1_HEX.test(value.trim())
}

/**
 * Strict HTTPS-only service base URL validation (rejects plaintext HTTP, embedded
 * credentials, query strings, fragments, and control characters).
 */
export function normalizeHttpsServiceBaseUrl(raw: unknown): string | null {
  if (typeof raw !== 'string') return null
  const trimmed = raw.trim()
  if (!trimmed || /[\x00-\x1f\x7f\s]/.test(trimmed)) return null
  try {
    const url = new URL(trimmed)
    if (url.protocol !== 'https:') return null
    if (url.username || url.password || url.search || url.hash) return null
    if (!url.hostname) return null
    const path = url.pathname.replace(/\/+$/, '')
    return `${url.origin}${path}`.toLowerCase() === url.origin.toLowerCase()
      ? url.origin
      : `${url.origin}${path}`
  } catch {
    return null
  }
}

/**
 * Canonicalize a serialized origin (`scheme://host[:port]`) for exact binding.
 * Accepts https://, strict loopback/LAN http://, and browser extensions.
 */
export function normalizeExactOrigin(raw: unknown): string | null {
  if (typeof raw !== 'string') return null
  const trimmed = raw.trim()
  if (!trimmed || trimmed.endsWith('/') || /[\x00-\x1f\x7f\s]/.test(trimmed)) return null
  try {
    const url = new URL(trimmed)
    if (url.username || url.password || url.search || url.hash || url.pathname !== '/') {
      return null
    }
    if (url.protocol === 'https:' || url.protocol === 'http:') {
      if (!url.origin || url.origin === 'null') return null
      return url.origin.toLowerCase()
    }
    if (
      url.protocol === 'chrome-extension:' ||
      url.protocol === 'moz-extension:' ||
      url.protocol === 'safari-web-extension:'
    ) {
      return url.host ? `${url.protocol}//${url.host.toLowerCase()}` : null
    }
    return null
  } catch {
    return null
  }
}

/**
 * Verify a secp256k1 signature over UTF-8 `text` by `pubkeyHex`.
 * Accepts:
 * 1. Raw 64-byte (128-hex) compact ECDSA signature directly under `pubkeyHex`.
 * 2. BRC-3 DER ECDSA signature produced by a HandCash Vault Account via
 *    `createSignature({ data, protocolID: [2, 'handcash trust root'], keyID: '1', counterparty: 'anyone' })`.
 * 3. Direct DER ECDSA signature under `pubkeyHex`.
 */
export function verifyTrustRootOrCompactSignature(
  pubkeyHex: string,
  text: string,
  sigHex: string,
): boolean {
  const trimmedSig = sigHex.trim()
  if (!trimmedSig || !EVEN_HEX.test(trimmedSig)) return false
  const msgBytes = Utils.toArray(text, 'utf8')
  try {
    if (trimmedSig.length === 128) {
      const compact = Utils.toArray(trimmedSig, 'hex')
      const sig = new Signature(
        new BigNumber(Utils.toHex(compact.slice(0, 32)), 16),
        new BigNumber(Utils.toHex(compact.slice(32, 64)), 16),
      )
      if (PublicKey.fromString(pubkeyHex).verify(msgBytes, sig)) return true
    }
  } catch {
    // fall through to DER checks
  }
  try {
    const derSig = Signature.fromDER(Utils.toArray(trimmedSig, 'hex'))
    const brc3Key = new KeyDeriver(new PrivateKey(1)).derivePublicKey(
      [HANDCASH_TRUST_ROOT_PROTOCOL[0], HANDCASH_TRUST_ROOT_PROTOCOL[1]],
      HANDCASH_TRUST_ROOT_KEY_ID,
      pubkeyHex,
      false,
    )
    if (brc3Key.verify(msgBytes, derSig)) return true
    if (PublicKey.fromString(pubkeyHex).verify(msgBytes, derSig)) return true
  } catch {
    // invalid DER
  }
  return false
}

