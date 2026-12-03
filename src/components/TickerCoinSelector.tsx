import { useEffect, useReducer } from 'react'
import { ListRow } from '@aeon-ui/react'
import { stateToAttr } from '@aeon-ui/core'
import { bsvLogoDefault } from '../assets/brand/bsvLogos'
import { DeferredImage } from './DeferredImage'
import {
  ArcUsdIcon,
  BitcoinCashIcon,
  BitcoinIcon,
  DogecoinIcon,
  LitecoinIcon,
  SolanaIcon,
  SplTokenMark,
} from './icons'
import {
  formatPct,
  formatPriceUsd,
  getCachedBsvMarket,
  isStableMarketCoin,
  refreshMarketBoard,
  subscribeBsvMarket,
  type MarketCoin,
} from '../wallet/bsvMarket'
import { getSelectedSplMint, setSelectedSplMint, TICKER_COINS } from '../wallet/tickerCoin'
import { getHeldArcUsd, getHeldSol, useHeldCoins, useHeldSplTokens } from '../features/heldCoins'
import { formatSolShort, formatUnitsShort } from '../wallet/solana'
import { useShownMarketCoins } from '../features/acceptedCoins'
import { useFiatCurrency } from '../hooks/useFiatCurrency'
import { coinUsd } from '../wallet/heldValue'
import { COIN_INFO, formatCoinShort, isCoinChain, type CoinChain } from '../wallet/coins/coinChains'
import { formatBsvSignificant } from '../wallet/session'
import { formatUsd, formatUsdFromSats } from '../wallet/fx'
import { formatUsdcAtoms } from '../wallet/arcUsdc'

/** What the wallet holds of `coin`, short, with its value at the ticker's quote; null when none. */
export function heldIn(
  coin: MarketCoin,
  heldBsvSats: number | null,
  heldCoins: Record<CoinChain, bigint>,
  priceUsd: number | null,
): { amount: string; usd: string | null } | null {
  if (coin === 'bsv') {
    if (!heldBsvSats) return null
    return {
      amount: formatBsvSignificant(heldBsvSats, 4),
      usd: priceUsd == null ? null : formatUsdFromSats(heldBsvSats, priceUsd),
    }
  }
  if (isStableMarketCoin(coin)) {
    const units = getHeldArcUsd()
    if (units === 0n) return null
    const usd = Number(units) / 1e6
    return { amount: `${formatUsdcAtoms(units)} USDC`, usd: formatUsd(usd) }
  }
  if (coin === 'sol') {
    const lamports = getHeldSol()
    if (lamports === 0n) return null
    const usd = priceUsd == null ? null : (Number(lamports) / 1e9) * priceUsd
    return { amount: `${formatSolShort(lamports)} SOL`, usd: usd == null ? null : formatUsd(usd) }
  }
  if (!isCoinChain(coin)) return null
  const units = heldCoins[coin]
  if (units === 0n) return null
  const usd = coinUsd(coin, units, priceUsd)
  return { amount: `${formatCoinShort(coin, units)} ${COIN_INFO[coin].ticker}`, usd: usd == null ? null : formatUsd(usd) }
}

const COIN_MARKS = {
  ltc: LitecoinIcon,
  bch: BitcoinCashIcon,
  btc: BitcoinIcon,
  doge: DogecoinIcon,
  'arc-usd': ArcUsdIcon,
  sol: SolanaIcon,
} as const

export function TickerCoinMark({ coin, size }: { coin: MarketCoin; size: number }) {
  if (coin === 'bsv') {
    return (
      <DeferredImage src={bsvLogoDefault} width={size} height={size} skeletonRadius={size / 4} draggable={false} />
    )
  }
  const Mark = COIN_MARKS[coin]
  return <Mark size={size} />
}

/** Every coin the ticker can show, priced from the cache; picking one is the caller's event. */
export function TickerCoinSelector({
  selected,
  heldBsvSats,
  onPick,
}: {
  selected: MarketCoin
  heldBsvSats: number | null
  onPick: (coin: MarketCoin) => void
}) {
  const heldCoins = useHeldCoins()
  const heldSplTokens = useHeldSplTokens()
  const selectedSplMint = getSelectedSplMint()
  const coins = useShownMarketCoins()
  useFiatCurrency()
  const [, priced] = useReducer((n: number) => n + 1, 0)
  useEffect(() => {
    const unsub = subscribeBsvMarket(priced)
    void refreshMarketBoard()
    return unsub
  }, [])

  return (
    <div data-aeon-scope="ticker-coins">
      <ul data-aeon-part="list" role="listbox" aria-label="Show in ticker">
        {coins.map((coin) => {
          const stats = getCachedBsvMarket(coin)
          const held = heldIn(coin, heldBsvSats, heldCoins, stats?.priceUsd ?? null)
          return (
            <li key={coin}>
              <ListRow.Root
                role="option"
                aria-selected={coin === selected && selectedSplMint === null}
                data-aeon-part="coin"
                data-aeon-state={stateToAttr(coin === selected && selectedSplMint === null ? 'selected' : 'idle')}
                onClick={() => {
                  setSelectedSplMint(null)
                  onPick(coin)
                }}
              >
                <ListRow.Leading aria-hidden>
                  <TickerCoinMark coin={coin} size={32} />
                </ListRow.Leading>
                <span data-aeon-part="copy">
                  <ListRow.Label>{TICKER_COINS[coin].name}</ListRow.Label>
                  <ListRow.Description>
                    {stats ? `${formatPriceUsd(stats.priceUsd)} · ${formatPct(stats.change24hPct)} 24h` : 'Price unavailable'}
                  </ListRow.Description>
                </span>
                {held ? (
                  <span data-aeon-part="held" aria-label={`You hold ${held.amount}`}>
                    <span data-aeon-part="held-amount">{held.amount}</span>
                    {held.usd ? <span data-aeon-part="held-usd">{held.usd}</span> : null}
                  </span>
                ) : (
                  <span data-aeon-part="held">
                    <span data-aeon-part="held-amount">{TICKER_COINS[coin].sym}</span>
                  </span>
                )}
              </ListRow.Root>
            </li>
          )
        })}
        {heldSplTokens.map((token) => {
          const isSelected = selectedSplMint === token.mint
          const amountText = `${formatUnitsShort(BigInt(token.amount), token.decimals)} ${token.symbol}`
          const usdValue =
            token.usdPeg != null ? formatUsd((Number(token.amount) / 10 ** token.decimals) * token.usdPeg) : null
          return (
            <li key={`spl:${token.mint}`}>
              <ListRow.Root
                role="option"
                aria-selected={isSelected}
                data-aeon-part="coin"
                data-aeon-state={stateToAttr(isSelected ? 'selected' : 'idle')}
                onClick={() => {
                  setSelectedSplMint(token.mint)
                  onPick('sol')
                }}
              >
                <ListRow.Leading aria-hidden>
                  <SplTokenMark symbol={token.symbol} accent={token.accent} size={32} />
                </ListRow.Leading>
                <span data-aeon-part="copy">
                  <ListRow.Label>{token.name}</ListRow.Label>
                  <ListRow.Description>
                    {token.usdPeg != null ? `${formatPriceUsd(token.usdPeg)} · Solana` : 'Solana token'}
                  </ListRow.Description>
                </span>
                <span data-aeon-part="held" aria-label={`You hold ${amountText}`}>
                  <span data-aeon-part="held-amount">{amountText}</span>
                  {usdValue ? <span data-aeon-part="held-usd">{usdValue}</span> : null}
                </span>
              </ListRow.Root>
            </li>
          )
        })}
      </ul>
    </div>
  )
}
