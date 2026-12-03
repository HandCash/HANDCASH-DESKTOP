import { useSyncExternalStore } from 'react'
import { subscribeAppActivity } from './activity'
import { getCachedBsvMarket, refreshMarketBoard, subscribeBsvMarket } from '../wallet/bsvMarket'
import { COIN_CHAINS, type CoinChain } from '../wallet/coins/coinChains'
import { COIN_WALLETS as WALLETS } from './coinWallets'
import { arcUsdWallet } from '../wallet/arcUsdc'
import { solanaWallet, type SolanaTokenHolding } from '../wallet/solana'

/** Smallest units of `chain` the open account can spend now. The record is durable, so the first paint already has it. */
export function getHeldCoin(chain: CoinChain): bigint {
  return BigInt(WALLETS[chain].readBalance().spendable)
}

/** Arc USD atoms (6-dec) the open account can spend now. */
export function getHeldArcUsd(): bigint {
  arcUsdWallet.ensureMigrated()
  return BigInt(arcUsdWallet.readBalance().spendable)
}

/** SOL lamports (9-dec) the open account can spend now (0 when Solana lab is off). */
export function getHeldSol(): bigint {
  return BigInt(solanaWallet.readBalance().spendable)
}

let splCache: { key: string; tokens: readonly SolanaTokenHolding[] } | null = null
const EMPTY_SPL: readonly SolanaTokenHolding[] = Object.freeze([])

/** Held SPL / Token-2022 tokens for the open account (empty when Solana lab is off). */
export function getHeldSplTokens(): readonly SolanaTokenHolding[] {
  const tokens = solanaWallet.readTokens()
  if (tokens.length === 0) return EMPTY_SPL
  const key = tokens.map((t) => `${t.mint}:${t.amount}`).join(',')
  if (splCache?.key !== key) splCache = { key, tokens }
  return splCache.tokens
}

/**
 * Told when any coin record changes, and on every account switch (which
 * writes activity). Held coins are priced once, in one request.
 */
export function subscribeHeldCoins(listener: () => void): () => void {
  const stops = COIN_CHAINS.map((chain) => {
    WALLETS[chain].ensureMigrated()
    return WALLETS[chain].subscribe(listener)
  })
  arcUsdWallet.ensureMigrated()
  stops.push(arcUsdWallet.subscribe(listener))
  stops.push(solanaWallet.subscribe(listener))
  if (COIN_CHAINS.some((chain) => getHeldCoin(chain) > 0n) || getHeldArcUsd() > 0n || getHeldSol() > 0n) {
    void refreshMarketBoard()
  }
  stops.push(subscribeAppActivity(listener))
  return () => {
    for (const stop of stops) stop()
  }
}

let heldCache: { key: string; held: Record<CoinChain, bigint> } | null = null
function getHeldAll(): Record<CoinChain, bigint> {
  const held = Object.fromEntries(COIN_CHAINS.map((chain) => [chain, getHeldCoin(chain)])) as Record<CoinChain, bigint>
  const key = COIN_CHAINS.map((chain) => held[chain].toString()).join(',')
  if (heldCache?.key !== key) heldCache = { key, held }
  return heldCache.held
}

/** What the open account can spend now on every UTXO chain, in smallest units. */
export function useHeldCoins(): Record<CoinChain, bigint> {
  return useSyncExternalStore(subscribeHeldCoins, getHeldAll, getHeldAll)
}

/** What the open account can spend now on `chain`, in smallest units. */
export function useHeldCoin(chain: CoinChain): bigint {
  return useHeldCoins()[chain]
}

/** Arc USD atoms the open account can spend now. */
export function useHeldArcUsd(): bigint {
  return useSyncExternalStore(subscribeHeldCoins, getHeldArcUsd, getHeldArcUsd)
}

/** SOL lamports the open account can spend now. */
export function useHeldSol(): bigint {
  return useSyncExternalStore(subscribeHeldCoins, getHeldSol, getHeldSol)
}

/** Held SPL tokens for the open account. */
export function useHeldSplTokens(): readonly SolanaTokenHolding[] {
  return useSyncExternalStore(subscribeHeldCoins, getHeldSplTokens, getHeldSplTokens)
}

let priceCache: { key: string; prices: Record<CoinChain, number | null> } | null = null
function getPrices(): Record<CoinChain, number | null> {
  const prices = Object.fromEntries(COIN_CHAINS.map((chain) => [chain, getCachedBsvMarket(chain)?.priceUsd ?? null])) as Record<CoinChain, number | null>
  const key = COIN_CHAINS.map((chain) => String(prices[chain])).join(',')
  if (priceCache?.key !== key) priceCache = { key, prices }
  return priceCache.prices
}

/** Last known USD price of one coin on every chain; null until its quote has loaded. */
export function useCoinPrices(): Record<CoinChain, number | null> {
  return useSyncExternalStore(subscribeBsvMarket, getPrices, getPrices)
}

/** Last known USD price of one coin on `chain`; null until a quote has loaded. */
export function useCoinPriceUsd(chain: CoinChain): number | null {
  return useCoinPrices()[chain]
}
