import { OFFICIAL_URL, STABLE_MARKET_COINS, type MarketCoin } from './bsvMarket'
import { COIN_CHAINS, COIN_INFO, type CoinChain } from './coins/coinChains'

type TickerCoinInfo = { name: string; sym: string; about: string; aboutTitle: string; url: string }

/** What the ticker says about each coin it can show. */
export const TICKER_COINS: Record<MarketCoin, TickerCoinInfo> = {
  bsv: {
    name: 'Bitcoin SV',
    sym: 'BSV',
    aboutTitle: 'What is BSV?',
    about:
      'Bitcoin SV is an electronic cash system that enables direct, online payments from one party to another. It functions exactly like physical cash but for the web.',
    url: OFFICIAL_URL,
  },
  ...(Object.fromEntries(
    COIN_CHAINS.map((chain) => {
      const { label, ticker, confirmations, url } = COIN_INFO[chain]
      return [
        chain,
        {
          name: label,
          sym: ticker,
          aboutTitle: `What is ${ticker}?`,
          about: `${label} is a separate blockchain. This wallet holds ${ticker} with its own key, on ${label} itself, and counts ${confirmations} ${label} confirmations before a received coin can be spent.`,
          url,
        },
      ]
    }),
  ) as Record<CoinChain, TickerCoinInfo>),
  'arc-usd': {
    name: 'USDC',
    sym: 'USDC',
    aboutTitle: 'What is USDC?',
    about:
      'USDC is Circle’s dollar-pegged crypto. This wallet holds native USDC on Arc (Circle’s chain) — not Ethereum or other networks. Wrapping it onto BSV is experimental under Settings → Labs.',
    url: 'https://www.circle.com/usdc',
  },
  sol: {
    name: 'Solana',
    sym: 'SOL',
    aboutTitle: 'What is SOL?',
    about:
      'Solana is a separate blockchain. This wallet holds SOL and Solana tokens with its own per-account Ed25519 key over a direct Solana RPC.',
    url: 'https://solana.com/',
  },
}

export const TICKER_COIN_ORDER: readonly MarketCoin[] = ['bsv', ...COIN_CHAINS, ...STABLE_MARKET_COINS, 'sol']

let coin: MarketCoin = 'bsv'
let selectedSplMint: string | null = null
const listeners = new Set<() => void>()

export function getTickerCoin(): MarketCoin {
  return coin
}

export function getSelectedSplMint(): string | null {
  return selectedSplMint
}

export function setTickerCoin(next: MarketCoin): void {
  if (next === coin && selectedSplMint === null) return
  coin = next
  selectedSplMint = null
  for (const listener of listeners) listener()
}

export function setSelectedSplMint(mint: string | null): void {
  if (mint === selectedSplMint && (mint === null || coin === 'sol')) return
  selectedSplMint = mint
  if (mint !== null) coin = 'sol'
  for (const listener of listeners) listener()
}

export function subscribeTickerCoin(listener: () => void): () => void {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}
