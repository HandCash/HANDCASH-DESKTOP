import { useSyncExternalStore } from 'react'
import { useLab } from '../hooks/useLab'
import { STABLE_MARKET_COINS, type MarketCoin } from '../wallet/bsvMarket'
import type { CoinChain } from '../wallet/coins/coinChains'
import { getAcceptedCoins, shownCoinChains, subscribeAcceptedCoins, type AcceptedCoins } from '../wallet/acceptedCoins'

/** "Just Bitcoin SV" or "Bitcoin SV and crypto", as chosen at setup or in Settings. */
export function useAcceptedCoins(): AcceptedCoins {
  return useSyncExternalStore(subscribeAcceptedCoins, getAcceptedCoins, getAcceptedCoins)
}

/** The other coins the wallet shows now. */
export function useShownCoinChains(): readonly CoinChain[] {
  return shownCoinChains(useAcceptedCoins())
}

const BSV_ONLY: readonly MarketCoin[] = Object.freeze(['bsv'])
const BSV_WITH_SOL: readonly MarketCoin[] = Object.freeze(['bsv', 'sol'])
const ALL_COINS = new Map<string, readonly MarketCoin[]>()

/** Bitcoin SV, then each shown coin + Arc USD when crypto is accepted, plus SOL when Solana lab is on. */
export function useShownMarketCoins(): readonly MarketCoin[] {
  const chains = useShownCoinChains()
  const solEnabled = useLab('solana')
  if (chains.length === 0) return solEnabled ? BSV_WITH_SOL : BSV_ONLY
  const cacheKey = `${chains.join(',')}|${solEnabled ? 'sol' : ''}`
  let coins = ALL_COINS.get(cacheKey)
  if (!coins) {
    coins = Object.freeze(
      solEnabled
        ? (['bsv', ...chains, ...STABLE_MARKET_COINS, 'sol'] as MarketCoin[])
        : (['bsv', ...chains, ...STABLE_MARKET_COINS] as MarketCoin[]),
    )
    ALL_COINS.set(cacheKey, coins)
  }
  return coins
}
