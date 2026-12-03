/**
 * Local SPL token metadata registry & formatting helpers.
 *
 * Privacy-first: resolves well-known SPL token names/symbols locally without
 * querying third-party token-list or indexer APIs with the user's holdings.
 */

export const SOL_DECIMALS = 9
export const LAMPORTS_PER_SOL = 1_000_000_000n
/** Typical single-signature Solana base fee (5,000 lamports = 0.000005 SOL). */
export const SOL_BASE_FEE_LAMPORTS = 5_000n
/** Standard SPL token account (165 bytes) rent-exempt minimum fallback. */
export const SPL_ATA_RENT_FALLBACK_LAMPORTS = 2_039_280n
export const SOLANA_PAYMENT_ETA = 'Instant'

export type KnownSplToken = {
  mint: string
  symbol: string
  name: string
  decimals: number
  /** Optional fixed USD peg for dollar stablecoins (offline, zero network calls). */
  usdPeg?: number
  /** Accent colour for the token chip/disc. */
  accent?: string
}

export const KNOWN_SPL_TOKENS: Readonly<Record<string, KnownSplToken>> = {
  EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v: {
    mint: 'EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v',
    symbol: 'USDC',
    name: 'USDC',
    decimals: 6,
    usdPeg: 1,
    accent: '#2775ca',
  },
  Es9vMFrzaCERmJfrF4H2FYD4KCoNkY11McCe8BenwNYB: {
    mint: 'Es9vMFrzaCERmJfrF4H2FYD4KCoNkY11McCe8BenwNYB',
    symbol: 'USDT',
    name: 'Tether USD',
    decimals: 6,
    usdPeg: 1,
    accent: '#26a17b',
  },
  JUPyiwrYJFskUPiHa7hkeR8VUtAeFoSYbKedZNsDvCN: {
    mint: 'JUPyiwrYJFskUPiHa7hkeR8VUtAeFoSYbKedZNsDvCN',
    symbol: 'JUP',
    name: 'Jupiter',
    decimals: 6,
    accent: '#19fb9b',
  },
  DezXAZ8z7PnrnRJjz3wXBoRgixCa6xjnB7YaB1pPB263: {
    mint: 'DezXAZ8z7PnrnRJjz3wXBoRgixCa6xjnB7YaB1pPB263',
    symbol: 'BONK',
    name: 'Bonk',
    decimals: 5,
    accent: '#f7931a',
  },
  EKpQGSJtjMFqKZ9KQanSqYXRcF8fBopzLHYxdM65zcjm: {
    mint: 'EKpQGSJtjMFqKZ9KQanSqYXRcF8fBopzLHYxdM65zcjm',
    symbol: 'WIF',
    name: 'dogwifhat',
    decimals: 6,
    accent: '#d97706',
  },
  HZ1JovNiVvGrGNiiYvEozEVgZ58xaU3RKwX8eACQBCt3: {
    mint: 'HZ1JovNiVvGrGNiiYvEozEVgZ58xaU3RKwX8eACQBCt3',
    symbol: 'PYTH',
    name: 'Pyth Network',
    decimals: 6,
    accent: '#6366f1',
  },
  '4k3Dyjzvzp8eMZWUXbBCjEvwSkkk59S5iCNLY3QrkX6R': {
    mint: '4k3Dyjzvzp8eMZWUXbBCjEvwSkkk59S5iCNLY3QrkX6R',
    symbol: 'RAY',
    name: 'Raydium',
    decimals: 6,
    accent: '#38bdf8',
  },
  mSoLzYCxHdYgdzU16g5QSh3i5K3z3KZK7ytfqcJm7So: {
    mint: 'mSoLzYCxHdYgdzU16g5QSh3i5K3z3KZK7ytfqcJm7So',
    symbol: 'mSOL',
    name: 'Marinade staked SOL',
    decimals: 9,
    accent: '#14b8a6',
  },
  J1toso1uCk3RLmjorhTtrVwY9HJ7X8V9yYac6Y7kGCPn: {
    mint: 'J1toso1uCk3RLmjorhTtrVwY9HJ7X8V9yYac6Y7kGCPn',
    symbol: 'JitoSOL',
    name: 'Jito Staked SOL',
    decimals: 9,
    accent: '#84cc16',
  },
}

export const SPL_ASSET_PREFIX = 'spl:'

export function splAssetId(mint: string): string {
  return `${SPL_ASSET_PREFIX}${mint}`
}

export function splMintFromAssetId(assetId: string): string | null {
  if (!assetId.startsWith(SPL_ASSET_PREFIX)) return null
  const mint = assetId.slice(SPL_ASSET_PREFIX.length).trim()
  return mint.length > 0 ? mint : null
}

export function shortMintLabel(mint: string): string {
  if (mint.length <= 10) return mint
  return `${mint.slice(0, 4)}…${mint.slice(-4)}`
}

export function resolveSplTokenMeta(mint: string, _decimals?: number): {
  symbol: string
  name: string
  usdPeg?: number
  accent?: string
} {
  const known = KNOWN_SPL_TOKENS[mint]
  if (known) {
    return { symbol: known.symbol, name: known.name, usdPeg: known.usdPeg, accent: known.accent }
  }
  const label = shortMintLabel(mint)
  return { symbol: label, name: `Token ${label}` }
}

export function formatUnits(units: bigint, decimals: number): string {
  if (decimals <= 0) return units.toString()
  const scale = 10n ** BigInt(decimals)
  const whole = units / scale
  const frac = (units % scale).toString().padStart(decimals, '0').replace(/0+$/, '')
  return frac ? `${whole}.${frac}` : whole.toString()
}

export function formatUnitsShort(units: bigint, decimals: number): string {
  if (units === 0n) return '0'
  const n = Number(units) / 10 ** decimals
  if (!Number.isFinite(n)) return formatUnits(units, decimals)
  return n.toLocaleString('en-US', {
    maximumSignificantDigits: 4,
    useGrouping: false,
  })
}

export function formatLamports(lamports: bigint): string {
  return formatUnits(lamports, SOL_DECIMALS)
}

export function formatSolShort(lamports: bigint): string {
  return formatUnitsShort(lamports, SOL_DECIMALS)
}
