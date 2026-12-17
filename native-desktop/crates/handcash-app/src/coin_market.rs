// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Live coin market statistics, 24h / 7D / 1M sparklines, percentage change
//! calculation, and durable cache persistence (`handcash.brc100.*Market`).
//! 1:1 Rust port of `src/wallet/bsvMarket.ts`.

use crate::machines::MarketCoin;
use handcash_shell::durable::DurableStore;
use serde_json::{json, Value};
use std::collections::HashMap;

/// 5-minute freshness window matching `CACHE_TTL_MS` in `bsvMarket.ts`.
pub const CACHE_TTL_MS: i64 = 5 * 60 * 1_000;
/// 30-minute window for anchoring a fallback spot price onto a cached chart.
pub const STALE_CHART_TTL_MS: i64 = 30 * 60 * 1_000;
/// 15-minute backoff after CoinGecko HTTP 429 (matches `RATE_BACKOFF_MS` in `fx.ts`).
pub const RATE_BACKOFF_MS: i64 = 15 * 60 * 1_000;
/// Default maximum points in a stored/rendered sparkline.
pub const MAX_SPARKLINE_POINTS: usize = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ChartRange {
    #[default]
    H24,
    D7,
    D30,
}

impl ChartRange {
    pub const ALL: [ChartRange; 3] = [ChartRange::H24, ChartRange::D7, ChartRange::D30];

    pub fn label(self) -> &'static str {
        match self {
            Self::H24 => "24h",
            Self::D7 => "7D",
            Self::D30 => "1M",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::H24 => "24h",
            Self::D7 => "7d",
            Self::D30 => "30d",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::H24 => Self::D7,
            Self::D7 => Self::D30,
            Self::D30 => Self::H24,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CoinSparklines {
    pub h24: Vec<f64>,
    pub d7: Vec<f64>,
    pub d30: Vec<f64>,
}

impl CoinSparklines {
    pub fn for_range(&self, range: ChartRange) -> &[f64] {
        match range {
            ChartRange::H24 => &self.h24,
            ChartRange::D7 => &self.d7,
            ChartRange::D30 => &self.d30,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CoinMarketStats {
    pub price_usd: f64,
    pub change_24h_pct: Option<f64>,
    pub change_7d_pct: Option<f64>,
    pub change_30d_pct: Option<f64>,
    pub total_supply: f64,
    pub mined_supply: f64,
    pub sparklines: CoinSparklines,
    pub fetched_at_ms: i64,
    pub chart_30d_fetched_at_ms: i64,
}

impl CoinMarketStats {
    pub fn sparkline_for_range(&self, range: ChartRange) -> &[f64] {
        self.sparklines.for_range(range)
    }

    /// Reconciles the displayed percentage with the rendered sparkline when present,
    /// falling back to the stored percentage change for ranges without a series yet.
    pub fn change_pct_for_range(&self, range: ChartRange) -> Option<f64> {
        if let Some(derived) = pct_from_series(self.sparkline_for_range(range)) {
            return Some(derived);
        }
        match range {
            ChartRange::H24 => self.change_24h_pct,
            ChartRange::D7 => self.change_7d_pct,
            ChartRange::D30 => self.change_30d_pct,
        }
    }

    pub fn is_up(&self, range: ChartRange) -> bool {
        if let Some(pct) = self.change_pct_for_range(range) {
            return pct >= 0.0;
        }
        let series = self.sparkline_for_range(range);
        if series.len() >= 2 {
            return series[series.len() - 1] >= series[0];
        }
        true
    }

    pub fn arc_usd_peg(now_ms: i64) -> Self {
        let flat = vec![1.0; 8];
        Self {
            price_usd: 1.0,
            change_24h_pct: Some(0.0),
            change_7d_pct: Some(0.0),
            change_30d_pct: Some(0.0),
            total_supply: 0.0,
            mined_supply: 0.0,
            sparklines: CoinSparklines {
                h24: flat.clone(),
                d7: flat.clone(),
                d30: flat,
            },
            fetched_at_ms: now_ms,
            chart_30d_fetched_at_ms: now_ms,
        }
    }

    /// Parse a TS-compatible `handcash.brc100.*Market` durable JSON record.
    pub fn from_json_str(coin: MarketCoin, raw: &str) -> Option<Self> {
        let v = serde_json::from_str::<Value>(raw).ok()?;
        let price_usd = finite_positive(v.get("priceUsd"))?;
        let sparklines = normalize_sparklines(v.get("sparklines"), v.get("sparkline"));
        let change_24h_pct = pct_from_series(&sparklines.h24)
            .or_else(|| finite_number(v.get("change24hPct")));
        let change_7d_pct = pct_from_series(&sparklines.d7)
            .or_else(|| finite_number(v.get("change7dPct")));
        let change_30d_pct = pct_from_series(&sparklines.d30)
            .or_else(|| finite_number(v.get("change30dPct")));
        let default_supply = coin_total_supply(coin);
        let total_supply = finite_non_negative(v.get("totalSupply")).unwrap_or(default_supply);
        let mined_supply = finite_non_negative(v.get("minedSupply")).unwrap_or(default_supply);
        let fetched_at_ms = v.get("fetchedAt").and_then(Value::as_i64).unwrap_or(0);
        let chart_30d_fetched_at_ms = v
            .get("chart30dFetchedAt")
            .and_then(Value::as_i64)
            .unwrap_or_else(|| if sparklines.d30.len() >= 2 { fetched_at_ms } else { 0 });
        Some(Self {
            price_usd,
            change_24h_pct,
            change_7d_pct,
            change_30d_pct,
            total_supply,
            mined_supply,
            sparklines,
            fetched_at_ms,
            chart_30d_fetched_at_ms,
        })
    }

    /// Serialize in the exact JSON shape shared with `src/wallet/bsvMarket.ts`.
    pub fn to_json_string(&self) -> String {
        json!({
            "priceUsd": self.price_usd,
            "change24hPct": self.change_24h_pct,
            "change7dPct": self.change_7d_pct,
            "change30dPct": self.change_30d_pct,
            "totalSupply": self.total_supply,
            "minedSupply": self.mined_supply,
            "sparklines": {
                "24h": self.sparklines.h24,
                "7d": self.sparklines.d7,
                "30d": self.sparklines.d30,
            },
            "sparkline": self.sparklines.h24,
            "fetchedAt": self.fetched_at_ms,
            "chart30dFetchedAt": self.chart_30d_fetched_at_ms,
        })
        .to_string()
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MarketBoard {
    pub coins: HashMap<MarketCoin, CoinMarketStats>,
}

impl MarketBoard {
    pub fn get(&self, coin: MarketCoin) -> Option<&CoinMarketStats> {
        self.coins.get(&coin)
    }

    pub fn price_usd(&self, coin: MarketCoin) -> Option<f64> {
        self.coins.get(&coin).map(|s| s.price_usd)
    }

    pub fn load_from_durable(durable: &DurableStore) -> Self {
        let mut coins = HashMap::new();
        for coin in MarketCoin::ALL {
            if let Some(raw) = durable.get(cache_key(coin)) {
                if let Some(stats) = CoinMarketStats::from_json_str(coin, &raw) {
                    coins.insert(coin, stats);
                }
            }
        }
        coins
            .entry(MarketCoin::ArcUsd)
            .or_insert_with(|| CoinMarketStats::arc_usd_peg(0));
        Self { coins }
    }

    pub fn is_board_fresh(&self, coins: &[MarketCoin], now_ms: i64) -> bool {
        coins
            .iter()
            .copied()
            .filter(|c| gecko_id(*c).is_some())
            .all(|coin| {
                self.coins.get(&coin).is_some_and(|s| {
                    s.fetched_at_ms > 0
                        && now_ms.saturating_sub(s.fetched_at_ms) < CACHE_TTL_MS
                        && s.sparklines.h24.len() >= 2
                        && s.sparklines.d7.len() >= 2
                })
            })
    }

    pub fn needs_30d_chart(&self, coin: MarketCoin, now_ms: i64) -> bool {
        if gecko_id(coin).is_none() {
            return false;
        }
        match self.coins.get(&coin) {
            None => true,
            Some(s) => {
                s.sparklines.d30.len() < 2
                    || s.chart_30d_fetched_at_ms <= 0
                    || now_ms.saturating_sub(s.chart_30d_fetched_at_ms) >= CACHE_TTL_MS
            }
        }
    }
}

pub fn cache_key(coin: MarketCoin) -> &'static str {
    match coin {
        MarketCoin::Bsv => "handcash.brc100.bsvMarket",
        MarketCoin::Ltc => "handcash.brc100.ltcMarket",
        MarketCoin::Bch => "handcash.brc100.bchMarket",
        MarketCoin::Btc => "handcash.brc100.btcMarket",
        MarketCoin::Doge => "handcash.brc100.dogeMarket",
        MarketCoin::ArcUsd => "handcash.brc100.arcUsdMarket",
        MarketCoin::Sol => "handcash.brc100.solMarket",
    }
}

pub fn gecko_id(coin: MarketCoin) -> Option<&'static str> {
    match coin {
        MarketCoin::Bsv => Some("bitcoin-cash-sv"),
        MarketCoin::Ltc => Some("litecoin"),
        MarketCoin::Bch => Some("bitcoin-cash"),
        MarketCoin::Btc => Some("bitcoin"),
        MarketCoin::Doge => Some("dogecoin"),
        MarketCoin::ArcUsd => None,
        MarketCoin::Sol => Some("solana"),
    }
}

pub fn coin_total_supply(coin: MarketCoin) -> f64 {
    match coin {
        MarketCoin::Bsv | MarketCoin::Bch | MarketCoin::Btc => 21_000_000.0,
        MarketCoin::Ltc => 84_000_000.0,
        MarketCoin::Doge | MarketCoin::ArcUsd | MarketCoin::Sol => 0.0,
    }
}

fn finite_number(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64).filter(|n| n.is_finite())
}

fn finite_positive(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64)
        .filter(|n| n.is_finite() && *n > 0.0)
}

fn finite_non_negative(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64)
        .filter(|n| n.is_finite() && *n >= 0.0)
}

fn parse_positive_series(v: Option<&Value>) -> Vec<f64> {
    v.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_f64)
                .filter(|n| n.is_finite() && *n > 0.0)
                .collect()
        })
        .unwrap_or_default()
}

fn normalize_sparklines(raw: Option<&Value>, legacy: Option<&Value>) -> CoinSparklines {
    let mut out = CoinSparklines::default();
    if let Some(obj) = raw.and_then(Value::as_object) {
        out.h24 = parse_positive_series(obj.get("24h"));
        out.d7 = parse_positive_series(obj.get("7d"));
        out.d30 = parse_positive_series(obj.get("30d"));
    }
    if out.h24.is_empty() {
        out.h24 = parse_positive_series(legacy);
    }
    out
}

/// Uniformly downsample `values` while always preserving the first and last point.
pub fn downsample(values: &[f64], max_points: usize) -> Vec<f64> {
    if values.len() <= max_points || max_points < 2 {
        return values.to_vec();
    }
    let last = (values.len() - 1) as f64;
    let span = (max_points - 1) as f64;
    let mut out = Vec::with_capacity(max_points);
    for i in 0..max_points {
        let idx = ((i as f64 * last) / span).round() as usize;
        out.push(values[idx.min(values.len() - 1)]);
    }
    out
}

/// Anchor the live spot price onto the end of a non-empty price series.
pub fn append_current_price(values: &[f64], current_price: Option<f64>) -> Vec<f64> {
    if values.is_empty() {
        return Vec::new();
    }
    let Some(px) = current_price.filter(|p| p.is_finite() && *p > 0.0) else {
        return values.to_vec();
    };
    if values.last().copied() == Some(px) {
        return values.to_vec();
    }
    let mut out = Vec::with_capacity(values.len() + 1);
    out.extend_from_slice(values);
    out.push(px);
    out
}

/// Slice timestamped `(ts_ms, price)` points to the trailing `window_ms`, anchor `current_price`,
/// and downsample to `MAX_SPARKLINE_POINTS`. Never substitutes out-of-window data.
pub fn slice_sparkline(
    prices: &[(f64, f64)],
    window_ms: f64,
    current_price: Option<f64>,
) -> Vec<f64> {
    let mut valid: Vec<(f64, f64)> = prices
        .iter()
        .copied()
        .filter(|(ts, p)| ts.is_finite() && p.is_finite() && *p > 0.0)
        .collect();
    valid.sort_by(|a, b| a.0.total_cmp(&b.0));
    if valid.len() < 2 {
        return Vec::new();
    }
    let end = valid[valid.len() - 1].0;
    let start = end - window_ms;
    let sliced: Vec<f64> = valid
        .iter()
        .filter(|(ts, _)| *ts >= start)
        .map(|(_, p)| *p)
        .collect();
    let anchored = append_current_price(&sliced, current_price);
    if anchored.len() < 2 {
        return Vec::new();
    }
    downsample(&anchored, MAX_SPARKLINE_POINTS)
}

/// Percentage change from the first to the last point of a sparkline series.
pub fn pct_from_series(values: &[f64]) -> Option<f64> {
    if values.len() < 2 {
        return None;
    }
    let first = values[0];
    let last = values[values.len() - 1];
    if !first.is_finite() || first <= 0.0 || !last.is_finite() {
        return None;
    }
    Some(((last - first) / first) * 100.0)
}

/// Build one coin's stats from a CoinGecko `/api/v3/coins/markets` row.
pub fn stats_from_board_row(
    coin: MarketCoin,
    row: &Value,
    cached: Option<&CoinMarketStats>,
    now_ms: i64,
) -> Option<CoinMarketStats> {
    let price_usd = finite_positive(row.get("current_price"))?;
    let week = parse_positive_series(
        row.get("sparkline_in_7d")
            .and_then(|s| s.get("price")),
    );
    let spark_24h = if week.len() >= 2 {
        let start = week.len().saturating_sub(25);
        let anchored = append_current_price(&week[start..], Some(price_usd));
        downsample(&anchored, MAX_SPARKLINE_POINTS)
    } else {
        Vec::new()
    };
    let spark_7d = if week.len() >= 2 {
        let anchored = append_current_price(&week, Some(price_usd));
        downsample(&anchored, MAX_SPARKLINE_POINTS)
    } else {
        Vec::new()
    };
    let (cached_30d, chart_30d_fetched_at_ms, chart_30d_recent) = match cached {
        Some(c)
            if !c.sparklines.d30.is_empty()
                && c.chart_30d_fetched_at_ms > 0
                && now_ms.saturating_sub(c.chart_30d_fetched_at_ms) <= STALE_CHART_TTL_MS =>
        {
            let anchored = downsample(
                &append_current_price(&c.sparklines.d30, Some(price_usd)),
                MAX_SPARKLINE_POINTS,
            );
            (anchored, c.chart_30d_fetched_at_ms, true)
        }
        _ => (Vec::new(), 0, false),
    };

    let api_24h = finite_number(row.get("price_change_percentage_24h_in_currency"))
        .or_else(|| finite_number(row.get("price_change_percentage_24h")));
    let api_7d = finite_number(row.get("price_change_percentage_7d_in_currency"));
    let api_30d = finite_number(row.get("price_change_percentage_30d_in_currency"));

    let change_24h_pct = pct_from_series(&spark_24h).or(api_24h);
    let change_7d_pct = pct_from_series(&spark_7d).or(api_7d);
    let change_30d_pct = pct_from_series(&cached_30d)
        .or(api_30d)
        .or_else(|| cached.filter(|_| chart_30d_recent).and_then(|c| c.change_30d_pct));

    let default_supply = coin_total_supply(coin);
    let mined_supply = finite_positive(row.get("circulating_supply"))
        .or_else(|| cached.map(|c| c.mined_supply).filter(|n| *n > 0.0))
        .unwrap_or(default_supply);

    Some(CoinMarketStats {
        price_usd,
        change_24h_pct,
        change_7d_pct,
        change_30d_pct,
        total_supply: default_supply,
        mined_supply,
        sparklines: CoinSparklines {
            h24: spark_24h,
            d7: spark_7d,
            d30: cached_30d,
        },
        fetched_at_ms: now_ms,
        chart_30d_fetched_at_ms,
    })
}

/// Build/update one coin's stats from CoinGecko `/api/v3/coins/{id}/market_chart?vs_currency=usd&days=30`.
pub fn stats_from_market_chart(
    coin: MarketCoin,
    payload: &Value,
    cached: Option<&CoinMarketStats>,
    spot_price_override: Option<f64>,
    now_ms: i64,
) -> Option<CoinMarketStats> {
    let raw_prices = payload.get("prices").and_then(Value::as_array)?;
    let mut prices: Vec<(f64, f64)> = raw_prices
        .iter()
        .filter_map(|pair| {
            let arr = pair.as_array()?;
            let ts = arr.first()?.as_f64()?;
            let px = arr.get(1)?.as_f64()?;
            (ts.is_finite() && px.is_finite() && px > 0.0).then_some((ts, px))
        })
        .collect();
    prices.sort_by(|a, b| a.0.total_cmp(&b.0));
    if prices.len() < 2 {
        return None;
    }
    let last_chart_price = prices[prices.len() - 1].1;
    let price_usd = spot_price_override
        .filter(|p| p.is_finite() && *p > 0.0)
        .unwrap_or(last_chart_price);

    let hour_ms = 60.0 * 60.0 * 1_000.0;
    let spark_24h = slice_sparkline(&prices, 24.0 * hour_ms, Some(price_usd));
    let spark_7d = slice_sparkline(&prices, 7.0 * 24.0 * hour_ms, Some(price_usd));
    let raw_30d: Vec<f64> = prices.iter().map(|(_, p)| *p).collect();
    let anchored_30d = append_current_price(&raw_30d, Some(price_usd));
    let spark_30d = if anchored_30d.len() >= 2 {
        downsample(&anchored_30d, MAX_SPARKLINE_POINTS)
    } else {
        Vec::new()
    };

    let recent_cache = cached
        .filter(|c| c.fetched_at_ms > 0 && now_ms.saturating_sub(c.fetched_at_ms) <= STALE_CHART_TTL_MS);
    let h24 = if spark_24h.len() >= 2 {
        spark_24h
    } else {
        recent_cache.map(|c| c.sparklines.h24.clone()).unwrap_or_default()
    };
    let d7 = if spark_7d.len() >= 2 {
        spark_7d
    } else {
        recent_cache.map(|c| c.sparklines.d7.clone()).unwrap_or_default()
    };

    let change_24h_pct = pct_from_series(&h24).or_else(|| cached.and_then(|c| c.change_24h_pct));
    let change_7d_pct = pct_from_series(&d7).or_else(|| cached.and_then(|c| c.change_7d_pct));
    let change_30d_pct = pct_from_series(&spark_30d).or_else(|| cached.and_then(|c| c.change_30d_pct));

    let default_supply = coin_total_supply(coin);
    let mined_supply = cached
        .map(|c| c.mined_supply)
        .filter(|n| *n > 0.0)
        .unwrap_or(default_supply);

    Some(CoinMarketStats {
        price_usd,
        change_24h_pct,
        change_7d_pct,
        change_30d_pct,
        total_supply: default_supply,
        mined_supply,
        sparklines: CoinSparklines {
            h24,
            d7,
            d30: spark_30d,
        },
        fetched_at_ms: now_ms,
        chart_30d_fetched_at_ms: now_ms,
    })
}

/// When CoinGecko fails and BSV falls back to a spot-only source (e.g. WhatsOnChain),
/// never pair the new price with a stale chart or stale percentage.
pub fn apply_bsv_spot_fallback(
    cached: Option<&CoinMarketStats>,
    price_usd: f64,
    now_ms: i64,
) -> CoinMarketStats {
    let sparklines = match cached {
        Some(c)
            if c.fetched_at_ms > 0
                && now_ms.saturating_sub(c.fetched_at_ms) <= STALE_CHART_TTL_MS =>
        {
            let anchor = |s: &[f64]| {
                if s.len() >= 2 {
                    downsample(&append_current_price(s, Some(price_usd)), MAX_SPARKLINE_POINTS)
                } else {
                    Vec::new()
                }
            };
            CoinSparklines {
                h24: anchor(&c.sparklines.h24),
                d7: anchor(&c.sparklines.d7),
                d30: anchor(&c.sparklines.d30),
            }
        }
        _ => CoinSparklines::default(),
    };
    let default_supply = coin_total_supply(MarketCoin::Bsv);
    CoinMarketStats {
        price_usd,
        change_24h_pct: pct_from_series(&sparklines.h24),
        change_7d_pct: pct_from_series(&sparklines.d7),
        change_30d_pct: pct_from_series(&sparklines.d30),
        total_supply: default_supply,
        mined_supply: cached
            .map(|c| c.mined_supply)
            .filter(|n| *n > 0.0)
            .unwrap_or(default_supply),
        sparklines,
        fetched_at_ms: cached.map(|c| c.fetched_at_ms).unwrap_or(0),
        chart_30d_fetched_at_ms: cached.map(|c| c.chart_30d_fetched_at_ms).unwrap_or(0),
    }
}

/// Format a percentage change for the ticker chip (e.g. `+6.32%`, `-8.28%`, `0.00%`, or `—`).
pub fn format_pct(value: Option<f64>) -> String {
    let Some(v) = value.filter(|n| n.is_finite()) else {
        return "—".to_string();
    };
    if v.abs() < 0.005 {
        return "0.00%".to_string();
    }
    if v > 0.0 {
        format!("+{v:.2}%")
    } else {
        format!("-{:.2}%", v.abs())
    }
}

/// Build a normalized SVG path string for a `280x72` sparkline viewBox.
/// Returns `None` when fewer than 2 valid positive points exist.
pub fn sparkline_svg_path(values: &[f64]) -> Option<String> {
    let valid: Vec<f64> = values
        .iter()
        .copied()
        .filter(|v| v.is_finite() && *v > 0.0)
        .collect();
    if valid.len() < 2 {
        return None;
    }
    let mut min = f64::INFINITY;
    let mut max = f64::NEG_INFINITY;
    for &v in &valid {
        if v < min {
            min = v;
        }
        if v > max {
            max = v;
        }
    }
    let w = 280.0_f64;
    let h = 72.0_f64;
    let span = max - min;
    let step = w / (valid.len() - 1) as f64;
    let mut out = String::with_capacity(valid.len() * 14);
    for (i, &v) in valid.iter().enumerate() {
        let x = i as f64 * step;
        let y = if span.abs() < 1e-12 {
            h / 2.0
        } else {
            h - ((v - min) / span) * (h - 8.0) - 4.0
        };
        if i == 0 {
            out.push_str(&format!("M {x:.1},{y:.1}"));
        } else {
            out.push_str(&format!(" L {x:.1},{y:.1}"));
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_week(end_price: f64, start_offset: f64) -> Vec<f64> {
        (0..168)
            .map(|i| end_price + start_offset * (1.0 - i as f64 / 167.0))
            .collect()
    }

    #[test]
    fn downsample_preserves_first_and_last() {
        let mut series: Vec<f64> = (0..168).map(|i| 20.0 - i as f64 * 0.05).collect();
        *series.last_mut().unwrap() = 10.0;
        let sampled = downsample(&series, 64);
        assert_eq!(sampled.len(), 64);
        assert_eq!(sampled[0], series[0]);
        assert_eq!(sampled[63], 10.0);
    }

    #[test]
    fn slice_sparkline_anchors_current_price_and_never_substitutes_30d() {
        let hour = 3_600_000.0;
        let base = 1_700_000_000_000.0;
        let prices: Vec<(f64, f64)> = (0..72)
            .map(|i| {
                let p = if i < 48 {
                    10.0 + i as f64 * 0.2
                } else {
                    20.0 - (i - 48) as f64 * 0.1
                };
                (base + i as f64 * hour, p)
            })
            .collect();
        let sliced = slice_sparkline(&prices, 24.0 * hour, Some(16.5));
        assert_eq!(sliced[0], prices[47].1);
        assert_eq!(*sliced.last().unwrap(), 16.5);
        assert!(pct_from_series(&sliced).unwrap() < 0.0);

        let sparse = vec![(base, 10.0), (base + 20.0 * 24.0 * hour, 20.0)];
        assert!(slice_sparkline(&sparse, 24.0 * hour, None).is_empty());
    }

    #[test]
    fn stats_from_board_row_reconciles_pct_with_anchored_sparkline() {
        let week = vec![20.0; 168];
        let row = json!({
            "id": "bitcoin-cash-sv",
            "current_price": 18.0,
            "circulating_supply": 19_800_000.0,
            "price_change_percentage_24h_in_currency": 2.5,
            "price_change_percentage_7d_in_currency": 1.0,
            "price_change_percentage_30d_in_currency": -8.25,
            "sparkline_in_7d": { "price": week }
        });
        let s = stats_from_board_row(MarketCoin::Bsv, &row, None, 1_700_000_000_000).unwrap();
        assert_eq!(s.price_usd, 18.0);
        assert_eq!(*s.sparklines.h24.last().unwrap(), 18.0);
        assert!((s.change_24h_pct.unwrap() - (-10.0)).abs() < 1e-6);
        assert!((s.change_pct_for_range(ChartRange::H24).unwrap() - (-10.0)).abs() < 1e-6);
        assert!((s.change_pct_for_range(ChartRange::D7).unwrap() - (-10.0)).abs() < 1e-6);
        assert!((s.change_pct_for_range(ChartRange::D30).unwrap() - (-8.25)).abs() < 1e-6);
        assert!(!s.is_up(ChartRange::H24));
        assert!(!s.is_up(ChartRange::D30));
    }

    #[test]
    fn stats_from_market_chart_slices_all_three_ranges() {
        let hour = 3_600_000.0;
        let base = 1_700_000_000_000.0;
        // 30 days = 720 hourly points: rising over 30d, dipping over 7d, rising over 24h
        let prices: Vec<Value> = (0..=720)
            .map(|i| {
                let px = if i < 552 {
                    10.0 + (i as f64 / 552.0) * 10.0 // 10 -> 20
                } else if i < 696 {
                    20.0 - ((i - 552) as f64 / 144.0) * 5.0 // 20 -> 15
                } else {
                    15.0 + ((i - 696) as f64 / 24.0) * 2.0 // 15 -> 17
                };
                json!([base + i as f64 * hour, px])
            })
            .collect();
        let payload = json!({ "prices": prices });
        let s = stats_from_market_chart(MarketCoin::Bsv, &payload, None, Some(17.5), 1_700_000_000_000)
            .unwrap();
        assert_eq!(s.price_usd, 17.5);
        assert!(s.sparklines.h24.len() >= 20);
        assert_eq!(s.sparklines.d7.len(), 64);
        assert_eq!(s.sparklines.d30.len(), 64);
        assert!(s.change_pct_for_range(ChartRange::H24).unwrap() > 0.0);
        assert!(s.change_pct_for_range(ChartRange::D7).unwrap() < 0.0);
        assert!(s.change_pct_for_range(ChartRange::D30).unwrap() > 0.0);
    }

    #[test]
    fn bsv_spot_fallback_clears_stale_charts_and_anchors_recent_charts() {
        let t0 = 1_700_000_000_000_i64;
        let row = json!({
            "id": "bitcoin-cash-sv",
            "current_price": 20.0,
            "sparkline_in_7d": { "price": sample_week(20.0, -2.0) }
        });
        let cached = stats_from_board_row(MarketCoin::Bsv, &row, None, t0).unwrap();
        assert!(cached.change_24h_pct.unwrap() > 0.0);

        // 10 min later: recent chart stays and anchors new lower price -> negative pct
        let recent = apply_bsv_spot_fallback(Some(&cached), 18.0, t0 + 10 * 60 * 1_000);
        assert_eq!(recent.price_usd, 18.0);
        assert!(recent.change_24h_pct.unwrap() < 0.0);
        assert_eq!(*recent.sparklines.h24.last().unwrap(), 18.0);
        assert_eq!(recent.fetched_at_ms, t0);

        // 2 hours later: stale chart is cleared so we never show wrong pct
        let stale = apply_bsv_spot_fallback(Some(&cached), 16.0, t0 + 2 * 3_600 * 1_000);
        assert_eq!(stale.price_usd, 16.0);
        assert!(stale.change_24h_pct.is_none());
        assert!(stale.sparklines.h24.is_empty());
    }

    #[test]
    fn sparkline_svg_path_handles_normal_and_flat_series() {
        assert!(sparkline_svg_path(&[]).is_none());
        assert!(sparkline_svg_path(&[15.0]).is_none());
        let flat = sparkline_svg_path(&[1.0, 1.0, 1.0]).unwrap();
        assert_eq!(flat, "M 0.0,36.0 L 140.0,36.0 L 280.0,36.0");
        let rising = sparkline_svg_path(&[10.0, 20.0]).unwrap();
        assert_eq!(rising, "M 0.0,68.0 L 280.0,4.0");
        let falling = sparkline_svg_path(&[20.0, 10.0]).unwrap();
        assert_eq!(falling, "M 0.0,4.0 L 280.0,68.0");
    }

    #[test]
    fn format_pct_and_json_roundtrip_match_ts_cache() {
        assert_eq!(format_pct(None), "—");
        assert_eq!(format_pct(Some(0.001)), "0.00%");
        assert_eq!(format_pct(Some(6.318)), "+6.32%");
        assert_eq!(format_pct(Some(-8.284)), "-8.28%");

        let raw = r#"{"priceUsd":15.28,"change24hPct":9.99,"change7dPct":9.88,"change30dPct":-8.28,"sparklines":{"24h":[14.0,15.28],"7d":[13.9,15.28],"30d":[]},"sparkline":[14.0,15.28],"fetchedAt":1700000000000}"#;
        let parsed = CoinMarketStats::from_json_str(MarketCoin::Bsv, raw).unwrap();
        // Reconciled from [14.0, 15.28] = +9.142857% rather than stale 9.99%
        assert!((parsed.change_24h_pct.unwrap() - ((15.28 - 14.0) / 14.0 * 100.0)).abs() < 1e-6);
        assert_eq!(parsed.change_30d_pct, Some(-8.28));
        let serialized = parsed.to_json_string();
        let reparsed = CoinMarketStats::from_json_str(MarketCoin::Bsv, &serialized).unwrap();
        assert_eq!(reparsed.price_usd, parsed.price_usd);
        assert_eq!(reparsed.sparklines, parsed.sparklines);
    }
}
