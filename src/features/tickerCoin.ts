import { useSyncExternalStore } from 'react'
import type { MarketCoin } from '../wallet/bsvMarket'
import { getSelectedSplMint, getTickerCoin, subscribeTickerCoin } from '../wallet/tickerCoin'

/** The coin the ticker shows, shared by the ticker and its selector wherever each is mounted. */
export function useTickerCoin(): MarketCoin {
  return useSyncExternalStore(subscribeTickerCoin, getTickerCoin, getTickerCoin)
}

/** Selected peer SPL token mint when the user picked an SPL token in the coin selector. */
export function useSelectedSplMint(): string | null {
  return useSyncExternalStore(subscribeTickerCoin, getSelectedSplMint, getSelectedSplMint)
}
