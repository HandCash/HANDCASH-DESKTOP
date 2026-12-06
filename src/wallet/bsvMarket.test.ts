import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import {
  changePctForRange,
  downsample,
  getCachedBsvMarket,
  pctFromSeries,
  refreshBsvMarket,
  refreshMarketBoard,
  sliceSparkline,
  sparklineForRange,
  statsFromBoardRow,
  type BsvMarketStats,
} from './bsvMarket'

const weekFor = (endPrice: number, startOffset = -1.67) =>
  Array.from({ length: 168 }, (_, i) => Number((endPrice + startOffset * (1 - i / 167)).toFixed(6)))

const row = (id: string, price: number, week = weekFor(price)) => ({
  id,
  current_price: price,
  circulating_supply: 1_000,
  price_change_percentage_24h_in_currency: 1.5,
  price_change_percentage_7d_in_currency: -2,
  price_change_percentage_30d_in_currency: 8,
  sparkline_in_7d: { price: week },
})

describe('downsample and sliceSparkline', () => {
  it('always preserves the first and last (latest) price point when downsampling', () => {
    const series = Array.from({ length: 168 }, (_, i) => 20 - i * 0.05)
    series[series.length - 1] = 10
    const sampled = downsample(series, 64)
    expect(sampled.length).toBe(64)
    expect(sampled[0]).toBe(series[0])
    expect(sampled[sampled.length - 1]).toBe(10)
  })

  it('anchors currentPrice onto the sliced 24h sparkline and never substitutes 30d data', () => {
    const hour = 60 * 60_000
    const base = 1_700_000_000_000
    const prices: Array<[number, number]> = Array.from({ length: 72 }, (_, i) => [
      base + i * hour,
      i < 48 ? 10 + i * 0.2 : 20 - (i - 48) * 0.1,
    ])
    const sliced = sliceSparkline(prices, 24 * hour, 16.5)
    expect(sliced[0]).toBe(prices[47]![1])
    expect(sliced[sliced.length - 1]).toBe(16.5)
    expect(pctFromSeries(sliced)!).toBeLessThan(0)

    // Sparse timestamps with < 2 points in the last 24h must not fall back to the 30d series
    const sparse: Array<[number, number]> = [
      [base, 10],
      [base + 20 * 24 * hour, 20],
    ]
    expect(sliceSparkline(sparse, 24 * hour)).toEqual([])
  })
})

describe('statsFromBoardRow', () => {
  it('prices a coin from one markets row, using the last 24h of the week series anchored to current_price', () => {
    const week = Array.from({ length: 168 }, (_, i) => 0.06 + i * 0.0001)
    const s = statsFromBoardRow('doge', row('dogecoin', 0.08, week), null, 1)!
    expect(s.priceUsd).toBe(0.08)
    expect(s.sparklines['24h'][0]).toBe(week[week.length - 25])
    expect(s.sparklines['24h'][s.sparklines['24h'].length - 1]).toBe(0.08)
    expect(s.change24hPct).toBeCloseTo(pctFromSeries(s.sparklines['24h'])!, 6)
    expect(s.change7dPct).toBeCloseTo(pctFromSeries(s.sparklines['7d'])!, 6)
    expect(s.change30dPct).toBe(8)
    expect(s.sparklines['7d'].length).toBeGreaterThan(24)
    expect(s.minedSupply).toBe(1_000)
  })

  it('reports a negative 24h percentage when current_price dropped even if CoinGecko 24h field is stale positive', () => {
    // Hourly sparkline stayed around $20, but current_price dropped to $18 while API pct is still +2.5%
    const week = Array.from({ length: 168 }, () => 20)
    const s = statsFromBoardRow(
      'bsv',
      {
        ...row('bitcoin-cash-sv', 18, week),
        price_change_percentage_24h_in_currency: 2.5,
      },
      null,
      1,
    )!
    expect(s.sparklines['24h'][s.sparklines['24h'].length - 1]).toBe(18)
    expect(s.change24hPct).toBeCloseTo(-10, 6)
    expect(changePctForRange(s, '24h')).toBeCloseTo(-10, 6)
  })

  it('keeps the cached 30-day series, which the row does not carry', () => {
    const cached = { sparklines: { '24h': [], '7d': [], '30d': [1, 2, 3] }, change30dPct: 4 } as unknown as BsvMarketStats
    const s = statsFromBoardRow('ltc', { ...row('litecoin', 60), price_change_percentage_30d_in_currency: null }, cached, 1)!
    expect(s.sparklines['30d']).toEqual([1, 2, 3])
    expect(s.change30dPct).toBe(4)
  })

  it('refuses a row with no price', () => {
    expect(statsFromBoardRow('btc', { id: 'bitcoin' }, null, 1)).toBeNull()
  })
})

describe('changePctForRange and sparklineForRange', () => {
  it('reconciles displayed percentage with the sparkline and does not reuse 24h legacy sparkline for 7d/30d', () => {
    const stats: BsvMarketStats = {
      priceUsd: 18,
      change24hPct: 4.5, // stale positive value that disagrees with downward sparkline
      change7dPct: -3,
      change30dPct: 12,
      totalSupply: 21_000_000,
      minedSupply: 19_000_000,
      sparklines: { '24h': [20, 19, 18], '7d': [], '30d': [] },
      sparkline: [20, 19, 18],
      fetchedAt: Date.now(),
    }
    expect(changePctForRange(stats, '24h')).toBeCloseTo(-10, 6)
    expect(sparklineForRange(stats, '7d')).toEqual([])
    expect(sparklineForRange(stats, '30d')).toEqual([])
    expect(changePctForRange(stats, '7d')).toBe(-3)
    expect(changePctForRange(stats, '30d')).toBe(12)
  })
})

describe('refreshMarketBoard and refreshBsvMarket', () => {
  beforeEach(() => {
    const store = new Map<string, string>()
    vi.stubGlobal('localStorage', {
      getItem: (k: string) => store.get(k) ?? null,
      setItem: (k: string, v: string) => void store.set(k, v),
      removeItem: (k: string) => void store.delete(k),
    })
  })
  afterEach(() => vi.unstubAllGlobals())

  it('updates all coins in memory even when the origin quota is full', async () => {
    vi.stubGlobal('localStorage', {
      getItem: () => null,
      setItem: () => { throw new Error('QuotaExceededError') },
    })
    vi.stubGlobal('fetch', vi.fn(async () => new Response(JSON.stringify([
      row('bitcoin-cash-sv', 18), row('dogecoin', 0.09),
    ]))))
    await refreshMarketBoard(true)
    expect(getCachedBsvMarket('bsv')?.priceUsd).toBe(18)
    expect(getCachedBsvMarket('doge')?.priceUsd).toBe(0.09)
  })

  it('prices every gecko ticker coin with a single request and omits non-gecko coins from ids', async () => {
    const fetchMock = vi.fn(async () =>
      new Response(
        JSON.stringify([
          row('bitcoin-cash-sv', 17.79),
          row('litecoin', 59.37),
          row('bitcoin-cash', 277.33),
          row('bitcoin', 82_447),
          row('dogecoin', 0.0798),
          row('solana', 142.5),
        ]),
      ),
    )
    vi.stubGlobal('fetch', fetchMock)
    await Promise.all([refreshMarketBoard(true), refreshMarketBoard(true)])
    expect(fetchMock).toHaveBeenCalledTimes(1)
    const url = String((fetchMock.mock.calls[0] as unknown[])[0])
    expect(url).not.toContain(',,')
    expect(getCachedBsvMarket('doge')?.priceUsd).toBe(0.0798)
    expect(getCachedBsvMarket('bch')?.priceUsd).toBe(277.33)
    expect(getCachedBsvMarket('bsv')?.priceUsd).toBe(17.79)

    // Subsequent non-forced board refresh should respect the TTL now that arc-usd is excluded
    await refreshMarketBoard(false)
    expect(fetchMock).toHaveBeenCalledTimes(1)
  })

  it('does not keep a stale positive percentage when CoinGecko fails and BSV falls back to a lower price', async () => {
    const staleAt = Date.now() - 2 * 60 * 60_000
    vi.useFakeTimers()
    try {
      vi.setSystemTime(staleAt)
      vi.stubGlobal('fetch', vi.fn(async () =>
        new Response(JSON.stringify([row('bitcoin-cash-sv', 20, Array.from({ length: 168 }, (_, i) => 19 + i / 167))])),
      ))
      await refreshMarketBoard(true)
      expect(getCachedBsvMarket('bsv')?.change24hPct).toBeGreaterThan(0)

      // 10 minutes later (chart still recent), CoinGecko fails while FX returns a lower live price ($18)
      vi.setSystemTime(staleAt + 10 * 60_000)
      vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input)
        if (url.includes('api.coingecko.com/api/v3/simple/price')) {
          return new Response(JSON.stringify({ 'bitcoin-cash-sv': { usd: 18 } }))
        }
        if (url.includes('/v1/fx/bsv-usd')) {
          return new Response(JSON.stringify({ usdPerBsv: 18 }))
        }
        if (url.includes('api.coingecko.com')) {
          return new Response('error', { status: 500 })
        }
        return new Response('19000000')
      }))

      const recentRes = await refreshBsvMarket(true, 'bsv')
      expect(recentRes?.priceUsd).toBe(18)
      expect(recentRes?.change24hPct).toBeLessThan(0)
      expect(recentRes?.sparklines['24h'][recentRes.sparklines['24h'].length - 1]).toBe(18)
      expect(recentRes?.fetchedAt).toBe(staleAt)

      // 2 hours later (chart now stale), CoinGecko fails while FX returns $16
      vi.setSystemTime(staleAt + 2 * 60 * 60_000)
      vi.stubGlobal('fetch', vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input)
        if (url.includes('api.coingecko.com/api/v3/simple/price')) {
          return new Response(JSON.stringify({ 'bitcoin-cash-sv': { usd: 16 } }))
        }
        if (url.includes('/v1/fx/bsv-usd')) {
          return new Response(JSON.stringify({ usdPerBsv: 16 }))
        }
        if (url.includes('api.coingecko.com')) {
          return new Response('error', { status: 500 })
        }
        return new Response('19000000')
      }))

      const res = await refreshBsvMarket(true, 'bsv')
      expect(res?.priceUsd).toBe(16)
      expect(res?.change24hPct).toBeNull()
      expect(res?.sparklines['24h']).toEqual([])
      expect(res?.fetchedAt).toBe(staleAt)
    } finally {
      vi.useRealTimers()
    }
  })
})
