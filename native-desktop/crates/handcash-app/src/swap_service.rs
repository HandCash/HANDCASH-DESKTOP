// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pure-Rust Swaps engine with 1:1 parity to TypeScript (`src/wallet/swap/*`):
//! - `assets.ts`: `SwapAsset` (`MarketCoin`), Exolix codes, decimal conversion
//! - `offer.ts`: canonical signed swap offers (BRC-42 `(2, "swap order")`), verification, cancel & filled signatures
//! - `fee.ts`: 0.33% success-only fee, claim cost floors, `fee_leg_of`, `taker_totals`, `lock_within`
//! - `routing.ts`: `route_swap` (direct >= Exolix best-then-oldest, then Exolix, then worse direct), `intercept_price`
//! - `exolix.ts` & `exolixSwap.ts`: live Exolix v2 fixed-rate quotes, exchange creation & validation, durable `SwapRecord`
//! - `offerBook.ts`: `draft_offer_at_market`, BRC-CLOUD `/v1/market/swap-offers` browse/publish/cancel
//! - `htlc.ts`: Bitcoin-family HTLC script builder (P2WSH for LTC/BTC, P2SH for BCH/DOGE)

use crate::health::PUBLIC_BRC_CLOUD_ORIGIN;
use crate::machines::MarketCoin;
use crate::multicoin::{format_coin_units, parse_coin_decimal, validate_coin_address};
use handcash_primitives::encoding::{decode_hex, encode_hex, sha256};
use handcash_primitives::keys::{
    anyone_private_key, hash160, sign_ecdsa_der, verify_ecdsa_der, Counterparty, KeyDeriver,
    SecretKeyBytes,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

pub const SWAP_QUOTES_PATH: &str = "/v1/swaps/quotes";
pub const SWAP_CREATE_PATH: &str = "/v1/swaps";
pub const SWAP_OFFER_PROTOCOL: (u8, &str) = (2, "swap order");
pub const MAX_OFFER_TTL_MS: i64 = 24 * 60 * 60 * 1000;
pub const MAX_OFFER_SKEW_MS: i64 = 5 * 60 * 1000;
pub const SWAP_FEE_BPS: u128 = 33;
pub const FEE_FLOOR_CLAIMS: u128 = 10;
pub const HANDCASH_SWAP_FEE_PUB: &str =
    "03e89e3d48736fb60577fb7f19f5d7e78317cb5dad64ba5148bf4bff9938b409e1";
pub const TAKER_LOCK_S: u64 = 72 * 3600;
pub const MAKER_LOCK_S: u64 = 48 * 3600;
pub const MAKER_FUND_WITHIN_S: u64 = 28 * 3600;
pub const EXOLIX_PAYOUT_FOLLOW_MS: i64 = 2 * 24 * 3600 * 1000;
pub const SWAP_RECORDS_KEY_BASE: &str = "handcash.swap.exolix.v1";

const OFFER_DOMAIN: &str = "handcash swap offer v1\n";
const CANCEL_DOMAIN: &str = "handcash swap offer cancel v1\n";
const FILLED_DOMAIN: &str = "handcash swap offer filled v1\n";
const PRICE_SCALE: u128 = 100_000_000;
const PART_SHARE: u128 = 10;

/// Exolix coin & network codes matching `src/wallet/swap/assets.ts`.
pub fn exolix_codes(coin: MarketCoin) -> Option<(&'static str, &'static str)> {
    match coin {
        MarketCoin::Bsv => Some(("BSV", "BSV")),
        MarketCoin::Ltc => Some(("LTC", "LTC")),
        MarketCoin::Bch => Some(("BCH", "BCH")),
        MarketCoin::Btc => Some(("BTC", "BTC")),
        MarketCoin::Doge => Some(("DOGE", "DOGE")),
        // Arc and Solana are not Exolix swap networks.
        MarketCoin::ArcUsd | MarketCoin::Sol => None,
    }
}

/// Upper bound of one claim transaction per coin (`DIRECT_CLAIM_COST`).
pub const fn direct_claim_cost(coin: MarketCoin) -> u128 {
    match coin {
        MarketCoin::Bsv => 100,
        MarketCoin::Ltc => 1_000,
        MarketCoin::Bch => 500,
        MarketCoin::Btc => 5_000,
        MarketCoin::Doge => 200_000,
        MarketCoin::ArcUsd => 100_000,
        MarketCoin::Sol => 0,
    }
}

pub fn parse_swap_asset(raw: &str) -> Option<MarketCoin> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "bsv" => Some(MarketCoin::Bsv),
        "ltc" => Some(MarketCoin::Ltc),
        "bch" => Some(MarketCoin::Bch),
        "btc" => Some(MarketCoin::Btc),
        "doge" => Some(MarketCoin::Doge),
        "arc-usd" => Some(MarketCoin::ArcUsd),
        _ => None,
    }
}

pub fn units_to_decimal(coin: MarketCoin, units: u128) -> String {
    format_coin_units(coin, units)
}

pub fn decimal_to_units(coin: MarketCoin, raw: &str) -> Option<u128> {
    parse_coin_decimal(coin, raw).map(u128::from)
}

pub fn decimal_f64_to_units(coin: MarketCoin, val: f64) -> Option<u128> {
    if !val.is_finite() || val <= 0.0 {
        return None;
    }
    let d = coin.decimals() as usize + 2;
    let formatted = format!("{val:.d$}");
    decimal_to_units(coin, &formatted)
}

// ---------------------------------------------------------------------------
// Signed Swap Offers (`src/wallet/swap/offer.ts`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfferPrice {
    pub give: String,
    pub get: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwapOffer {
    pub v: u8,
    pub maker: String,
    pub give: String,
    pub get: String,
    pub price: OfferPrice,
    pub min_get: String,
    pub max_get: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub nonce: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub messagebox: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignedSwapOffer {
    #[serde(flatten)]
    pub offer: SwapOffer,
    pub sig: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OfferRefusal {
    Malformed,
    Signature,
    Expired,
    NotYetValid,
    TooLong,
}

/// Canonical digest matching `swapOfferDigest` in `src/wallet/swap/offer.ts`.
pub fn swap_offer_digest(offer: &SwapOffer) -> [u8; 32] {
    let fields = json!([
        offer.v,
        offer.maker,
        offer.give,
        offer.get,
        offer.price.give,
        offer.price.get,
        offer.min_get,
        offer.max_get,
        offer.created_at,
        offer.expires_at,
        offer.nonce,
        offer.messagebox.as_deref().unwrap_or(""),
    ]);
    let mut msg = Vec::with_capacity(OFFER_DOMAIN.len() + 256);
    msg.extend_from_slice(OFFER_DOMAIN.as_bytes());
    msg.extend_from_slice(fields.to_string().as_bytes());
    sha256(&msg)
}

pub fn swap_offer_cancel_digest(nonce: &str) -> [u8; 32] {
    let mut msg = Vec::with_capacity(CANCEL_DOMAIN.len() + nonce.len());
    msg.extend_from_slice(CANCEL_DOMAIN.as_bytes());
    msg.extend_from_slice(nonce.as_bytes());
    sha256(&msg)
}

pub fn swap_offer_filled_digest(nonce: &str, filled: u128) -> [u8; 32] {
    let payload = format!("{FILLED_DOMAIN}{nonce}\n{filled}");
    sha256(payload.as_bytes())
}

pub fn sign_swap_offer(offer: SwapOffer, root: &SecretKeyBytes) -> Result<SignedSwapOffer, String> {
    let maker_pub = root.public_key_hex().map_err(|e| e.to_string())?;
    if maker_pub != offer.maker {
        return Err("The offer names another maker.".into());
    }
    let deriver = KeyDeriver::new(root.clone());
    let child = deriver
        .derive_private_key(
            SWAP_OFFER_PROTOCOL,
            &offer.nonce,
            Counterparty::parse(Some("anyone"), false),
        )
        .map_err(|e| e.to_string())?;
    let digest = swap_offer_digest(&offer);
    let sig = sign_ecdsa_der(&child, &digest).map_err(|e| e.to_string())?;
    Ok(SignedSwapOffer {
        offer,
        sig: encode_hex(&sig),
    })
}

pub fn sign_swap_offer_cancel(nonce: &str, root: &SecretKeyBytes) -> Result<String, String> {
    let deriver = KeyDeriver::new(root.clone());
    let child = deriver
        .derive_private_key(
            SWAP_OFFER_PROTOCOL,
            nonce,
            Counterparty::parse(Some("anyone"), false),
        )
        .map_err(|e| e.to_string())?;
    let digest = swap_offer_cancel_digest(nonce);
    let sig = sign_ecdsa_der(&child, &digest).map_err(|e| e.to_string())?;
    Ok(encode_hex(&sig))
}

pub fn sign_swap_offer_filled(
    nonce: &str,
    filled: u128,
    root: &SecretKeyBytes,
) -> Result<String, String> {
    let deriver = KeyDeriver::new(root.clone());
    let child = deriver
        .derive_private_key(
            SWAP_OFFER_PROTOCOL,
            nonce,
            Counterparty::parse(Some("anyone"), false),
        )
        .map_err(|e| e.to_string())?;
    let digest = swap_offer_filled_digest(nonce, filled);
    let sig = sign_ecdsa_der(&child, &digest).map_err(|e| e.to_string())?;
    Ok(encode_hex(&sig))
}

fn is_units_str(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 18
        && !s.starts_with('0')
        && s.bytes().all(|b| b.is_ascii_digit())
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_compressed_pub_hex(s: &str) -> bool {
    s.len() == 66
        && (s.starts_with("02") || s.starts_with("03"))
        && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_well_formed(signed: &SignedSwapOffer) -> bool {
    let o = &signed.offer;
    if o.v != 1 || !is_compressed_pub_hex(&o.maker) {
        return false;
    }
    let (Some(give), Some(get)) = (parse_swap_asset(&o.give), parse_swap_asset(&o.get)) else {
        return false;
    };
    if give == get {
        return false;
    }
    if !is_units_str(&o.price.give)
        || !is_units_str(&o.price.get)
        || !is_units_str(&o.min_get)
        || !is_units_str(&o.max_get)
    {
        return false;
    }
    let (Ok(min_g), Ok(max_g)) = (o.min_get.parse::<u128>(), o.max_get.parse::<u128>()) else {
        return false;
    };
    if min_g > max_g || !is_hex64(&o.nonce) {
        return false;
    }
    if let Some(ref mb) = o.messagebox {
        if !mb.starts_with("https://") || mb.chars().any(char::is_whitespace) {
            return false;
        }
    }
    if signed.sig.len() < 16
        || signed.sig.len() > 160
        || !signed
            .sig
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return false;
    }
    true
}

/// Verify offer shape, timestamps, and maker signature (never trust the offer book host).
pub fn verify_swap_offer(
    signed: &SignedSwapOffer,
    now_ms: i64,
) -> Result<(), OfferRefusal> {
    if !is_well_formed(signed) {
        return Err(OfferRefusal::Malformed);
    }
    if signed.offer.expires_at <= now_ms {
        return Err(OfferRefusal::Expired);
    }
    if signed.offer.created_at > now_ms + MAX_OFFER_SKEW_MS {
        return Err(OfferRefusal::NotYetValid);
    }
    if signed.offer.expires_at - signed.offer.created_at > MAX_OFFER_TTL_MS {
        return Err(OfferRefusal::TooLong);
    }
    let anyone = KeyDeriver::new(anyone_private_key());
    let cp = Counterparty::parse(Some(&signed.offer.maker), false);
    let pub_bytes = anyone
        .derive_public_key(SWAP_OFFER_PROTOCOL, &signed.offer.nonce, cp, false)
        .map_err(|_| OfferRefusal::Signature)?;
    let sig_bytes = decode_hex(&signed.sig).map_err(|_| OfferRefusal::Signature)?;
    let digest = swap_offer_digest(&signed.offer);
    let valid = verify_ecdsa_der(&pub_bytes, &digest, &sig_bytes).unwrap_or(false);
    if valid {
        Ok(())
    } else {
        Err(OfferRefusal::Signature)
    }
}

pub fn fill_offer(offer: &SwapOffer, pay: u128, filled: u128) -> Option<u128> {
    let min_g = offer.min_get.parse::<u128>().ok()?;
    let max_g = offer.max_get.parse::<u128>().ok()?;
    let room = max_g.checked_sub(filled)?;
    if pay < min_g || pay > room {
        return None;
    }
    let pg = offer.price.give.parse::<u128>().ok()?;
    let pget = offer.price.get.parse::<u128>().ok()?;
    if pget == 0 {
        return None;
    }
    pay.checked_mul(pg).map(|v| v / pget)
}

pub fn offer_room(offer: &SwapOffer, filled: u128) -> Option<(u128, u128)> {
    let min_g = offer.min_get.parse::<u128>().ok()?;
    let max_g = offer.max_get.parse::<u128>().ok()?;
    let room = max_g.checked_sub(filled)?;
    if room >= min_g {
        Some((min_g, room))
    } else {
        None
    }
}

pub fn fills_in_parts(offer: &SwapOffer) -> bool {
    match (offer.min_get.parse::<u128>(), offer.max_get.parse::<u128>()) {
        (Ok(min_g), Ok(max_g)) => min_g < max_g,
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Fee Math (`src/wallet/swap/fee.ts`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwapLegId {
    Taker,
    Maker,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SwapFee {
    pub leg: SwapLegId,
    pub amount: u128,
}

pub fn fee_leg_of(give: MarketCoin, get: MarketCoin) -> SwapLegId {
    let _ = give;
    if get == MarketCoin::Bsv {
        SwapLegId::Taker
    } else {
        SwapLegId::Maker
    }
}

pub fn swap_fee(give: MarketCoin, get: MarketCoin, pay: u128, receive: u128) -> Option<SwapFee> {
    let leg = fee_leg_of(give, get);
    let chain = match leg {
        SwapLegId::Taker => get,
        SwapLegId::Maker => give,
    };
    let base = match leg {
        SwapLegId::Taker => pay,
        SwapLegId::Maker => receive,
    };
    let amount = (base * SWAP_FEE_BPS) / 10_000;
    if amount < direct_claim_cost(chain) * FEE_FLOOR_CLAIMS {
        None
    } else {
        Some(SwapFee { leg, amount })
    }
}

pub fn taker_totals(pay: u128, receive: u128, fee: Option<SwapFee>) -> (u128, u128, u128) {
    let fee_amt = fee.map_or(0, |f| f.amount);
    let on_taker = matches!(fee.map(|f| f.leg), Some(SwapLegId::Taker));
    let pays = pay.saturating_add(if on_taker { fee_amt } else { 0 });
    let receives = receive.saturating_sub(if on_taker { 0 } else { fee_amt });
    (pays, receives, fee_amt)
}

pub fn lock_within(give: MarketCoin, get: MarketCoin, budget: u128, fill_at: impl Fn(u128) -> Option<u128>) -> u128 {
    if fee_leg_of(give, get) != SwapLegId::Taker {
        return budget;
    }
    let floor = direct_claim_cost(get) * FEE_FLOOR_CLAIMS;
    let candidate = (budget * 10_000) / (10_000 + SWAP_FEE_BPS);
    if let Some(gross) = fill_at(candidate) {
        if let Some(f) = swap_fee(give, get, candidate, gross) {
            if f.amount >= floor && candidate + f.amount <= budget {
                return candidate;
            }
        }
    }
    budget
}

// ---------------------------------------------------------------------------
// Routing & Intercept Pricing (`src/wallet/swap/routing.ts`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExolixQuote {
    pub from: MarketCoin,
    pub to: MarketCoin,
    pub pay: u128,
    pub receive: u128,
    pub min: u128,
    pub max: u128,
    pub fetched_at_ms: i64,
    pub provider: String,
    pub rate_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExolixRefusal {
    BelowMin { min: u128 },
    AboveMax { max: u128 },
    Unavailable { detail: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RankedSwapRoute {
    Direct {
        offer: SignedSwapOffer,
        pay: u128,
        lock: u128,
        receive: u128,
        fee: u128,
        net: u128,
    },
    Exolix {
        quote: ExolixQuote,
        pay: u128,
        receive: u128,
        net: u128,
    },
}

impl RankedSwapRoute {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Direct { .. } => "direct",
            Self::Exolix { .. } => "exolix",
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::Direct { offer, .. } => {
                let mk = &offer.offer.maker;
                if mk.len() > 14 {
                    format!("Direct · {}…{}", &mk[..6], &mk[mk.len() - 4..])
                } else {
                    "Direct".to_string()
                }
            }
            Self::Exolix { .. } => "Exolix".to_string(),
        }
    }

    pub fn pay(&self) -> u128 {
        match self {
            Self::Direct { pay, .. } | Self::Exolix { pay, .. } => *pay,
        }
    }

    pub fn receive(&self) -> u128 {
        match self {
            Self::Direct { receive, .. } | Self::Exolix { receive, .. } => *receive,
        }
    }

    pub fn net(&self) -> u128 {
        match self {
            Self::Direct { net, .. } | Self::Exolix { net, .. } => *net,
        }
    }

    pub fn fee(&self) -> u128 {
        match self {
            Self::Direct { fee, .. } => *fee,
            Self::Exolix { .. } => 0,
        }
    }
}

/// Verifiable maker fill-time track record (BRC-258), mirroring `src/wallet/swap/makerTrackRecord.ts`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MakerTrackRecord {
    pub maker: String,
    pub fills: u32,
    pub misses: u32,
    pub declines: u32,
    pub refunded: u32,
    pub total_tracked: u32,
    pub settled_count: u32,
    pub unconfirmed_count: u32,
    pub distinct_takers: u32,
    pub fill_time_median_sec: Option<u64>,
    pub fill_time_p90_sec: Option<u64>,
    pub settle_time_median_sec: Option<u64>,
    pub settle_time_p90_sec: Option<u64>,
    pub suppression_detected: bool,
    pub suppression_reason: Option<String>,
    /// "settled" | "unconfirmed" | "none"
    pub evidence_class: String,
}

/// Standard statistical median of non-negative integer durations (seconds).
pub fn compute_median(values: &[u64]) -> Option<u64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        Some(sorted[mid])
    } else {
        Some((sorted[mid - 1].saturating_add(sorted[mid]) + 1) / 2)
    }
}

/// Nearest-rank 90th percentile of non-negative integer durations (seconds).
pub fn compute_p90(values: &[u64]) -> Option<u64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    // ceil(0.9 * n) - 1 using integer arithmetic: ((9 * n + 9) / 10).saturating_sub(1)
    let idx = ((9 * sorted.len() + 9) / 10).saturating_sub(1).min(sorted.len() - 1);
    Some(sorted[idx])
}

fn maker_reliability_tier(r: Option<&MakerTrackRecord>) -> u8 {
    let Some(r) = r else {
        return 1;
    };
    if r.total_tracked == 0 {
        return 1;
    }
    if r.suppression_detected {
        return 2;
    }
    let decided = r.fills.saturating_add(r.misses);
    if decided == 0 {
        return 1;
    }
    if r.fills == 0 && r.misses > 0 {
        return 2;
    }
    if r.evidence_class == "settled" && u64::from(r.misses) * 4 < u64::from(decided) {
        return 0;
    }
    if u64::from(r.misses) * 4 >= u64::from(decided) {
        return 2;
    }
    1
}

fn cmp_opt_asc(a: Option<u64>, b: Option<u64>) -> std::cmp::Ordering {
    match (a, b) {
        (None, None) => std::cmp::Ordering::Equal,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (Some(_), None) => std::cmp::Ordering::Less,
        (Some(x), Some(y)) => x.cmp(&y),
    }
}

/// Deterministic tiebreaker for equal-net direct offers (BRC-258).
/// Never overrides strictly higher net payout or the `net >= exolix` rule.
pub fn compare_maker_track_record(
    a: Option<&MakerTrackRecord>,
    b: Option<&MakerTrackRecord>,
) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let ta = maker_reliability_tier(a);
    let tb = maker_reliability_tier(b);
    if ta != tb {
        return ta.cmp(&tb);
    }
    let (Some(a), Some(b)) = (a, b) else {
        return match (a, b) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => Ordering::Greater,
            (Some(_), None) => Ordering::Less,
            _ => Ordering::Equal,
        };
    };
    if a.suppression_detected != b.suppression_detected {
        return if a.suppression_detected { Ordering::Greater } else { Ordering::Less };
    }
    let dec_a = u64::from(a.fills) + u64::from(a.misses);
    let dec_b = u64::from(b.fills) + u64::from(b.misses);
    if dec_a > 0 && dec_b > 0 {
        let lhs = u64::from(a.misses) * dec_b;
        let rhs = u64::from(b.misses) * dec_a;
        if lhs != rhs {
            return lhs.cmp(&rhs);
        }
    }
    cmp_opt_asc(a.fill_time_median_sec, b.fill_time_median_sec)
        .then_with(|| cmp_opt_asc(a.fill_time_p90_sec, b.fill_time_p90_sec))
        .then_with(|| b.distinct_takers.cmp(&a.distinct_takers))
        .then_with(|| b.fills.cmp(&a.fills))
}

pub fn format_fill_duration(seconds: Option<u64>) -> String {
    let Some(s) = seconds else {
        return "—".to_string();
    };
    if s < 60 {
        "< 1m".to_string()
    } else if s < 3600 {
        format!("{}m", (s + 30) / 60)
    } else {
        let hours = s as f64 / 3600.0;
        if hours < 10.0 {
            format!("{hours:.1}h")
        } else {
            format!("{}h", hours.round() as u64)
        }
    }
}

pub fn format_maker_track_compact(record: Option<&MakerTrackRecord>) -> String {
    let Some(r) = record.filter(|r| r.total_tracked > 0) else {
        return "New maker · no verified fills yet".to_string();
    };
    let mut parts = Vec::new();
    if r.fill_time_median_sec.is_some() {
        parts.push(format!("~{} fill", format_fill_duration(r.fill_time_median_sec)));
    }
    let mut counts = vec![format!("{} {}", r.fills, if r.fills == 1 { "fill" } else { "fills" })];
    if r.misses > 0 {
        counts.push(format!("{} missed", r.misses));
    }
    if r.declines > 0 {
        counts.push(format!("{} declined", r.declines));
    }
    parts.push(counts.join(" · "));
    if r.suppression_detected {
        parts.push("Unreported miss".to_string());
    } else if r.evidence_class == "unconfirmed" {
        parts.push("Unconfirmed".to_string());
    }
    parts.join(" · ")
}

pub fn format_maker_track_detail(record: Option<&MakerTrackRecord>) -> String {
    let Some(r) = record.filter(|r| r.total_tracked > 0) else {
        return "Maker record: new maker · no chain-verified fills yet.".to_string();
    };
    let fill_speed = match (r.fill_time_median_sec, r.fill_time_p90_sec) {
        (Some(m), Some(p)) => format!("median {}, p90 {}", format_fill_duration(Some(m)), format_fill_duration(Some(p))),
        (Some(m), None) => format!("median {}", format_fill_duration(Some(m))),
        _ => "no fill-time samples".to_string(),
    };
    let settle_part = match (r.settle_time_median_sec, r.settle_time_p90_sec) {
        (Some(m), Some(p)) => format!(" · settle median {}, p90 {}", format_fill_duration(Some(m)), format_fill_duration(Some(p))),
        _ => String::new(),
    };
    let verify = if r.evidence_class == "settled" {
        format!("chain-verified ({} settled, {} takers)", r.settled_count, r.distinct_takers)
    } else {
        format!("unconfirmed only ({})", r.unconfirmed_count)
    };
    let warn = if r.suppression_detected {
        " · WARNING: maker bundle omitted verified miss(es)"
    } else if r.misses > 0 {
        " · caution: missed fills on record"
    } else {
        ""
    };
    format!(
        "Maker record: {} fills · {} missed · {} declined · fill time {}{} · {}{}",
        r.fills, r.misses, r.declines, fill_speed, settle_part, verify, warn
    )
}

/// Rank verified direct offers + Exolix quote matching `routeSwap` in `src/wallet/swap/routing.ts`.
pub fn route_swap(
    from: MarketCoin,
    to: MarketCoin,
    pay: u128,
    offers: &[SignedSwapOffer],
    exolix: Option<&ExolixQuote>,
    now_ms: i64,
    self_identity_key: Option<&str>,
    filled_map: &HashMap<String, u128>,
) -> Vec<RankedSwapRoute> {
    route_swap_with_records(
        from,
        to,
        pay,
        offers,
        exolix,
        now_ms,
        self_identity_key,
        filled_map,
        &HashMap::new(),
    )
}

/// Rank verified direct offers + Exolix quote with verified maker track record tiebreaking (BRC-258).
#[allow(clippy::too_many_arguments)]
pub fn route_swap_with_records(
    from: MarketCoin,
    to: MarketCoin,
    pay: u128,
    offers: &[SignedSwapOffer],
    exolix: Option<&ExolixQuote>,
    now_ms: i64,
    self_identity_key: Option<&str>,
    filled_map: &HashMap<String, u128>,
    maker_records: &HashMap<String, MakerTrackRecord>,
) -> Vec<RankedSwapRoute> {
    let mut seen = HashSet::new();
    let mut direct: Vec<RankedSwapRoute> = Vec::new();
    let claim_cost = direct_claim_cost(to);

    for offer in offers {
        if verify_swap_offer(offer, now_ms).is_err() {
            continue;
        }
        if !seen.insert(offer.offer.nonce.clone()) {
            continue;
        }
        let (Some(o_give), Some(o_get)) = (
            parse_swap_asset(&offer.offer.give),
            parse_swap_asset(&offer.offer.get),
        ) else {
            continue;
        };
        if o_get != from || o_give != to {
            continue;
        }
        if let Some(me) = self_identity_key {
            if offer.offer.maker.eq_ignore_ascii_case(me) {
                continue;
            }
        }
        let filled = filled_map.get(&offer.offer.nonce).copied().unwrap_or(0);
        let lock = lock_within(o_give, o_get, pay, |p| fill_offer(&offer.offer, p, filled));
        let Some(gross) = fill_offer(&offer.offer, lock, filled) else {
            continue;
        };
        let fee = swap_fee(o_give, o_get, lock, gross);
        let (pays, receives, fee_amt) = taker_totals(lock, gross, fee);
        if receives <= claim_cost {
            continue;
        }
        direct.push(RankedSwapRoute::Direct {
            offer: offer.clone(),
            pay: pays,
            lock,
            receive: receives,
            fee: fee_amt,
            net: receives - claim_cost,
        });
    }

    direct.sort_by(|a, b| {
        b.net()
            .cmp(&a.net())
            .then_with(|| {
                let ra = match a {
                    RankedSwapRoute::Direct { offer, .. } => {
                        maker_records.get(&offer.offer.maker.to_ascii_lowercase())
                    }
                    _ => None,
                };
                let rb = match b {
                    RankedSwapRoute::Direct { offer, .. } => {
                        maker_records.get(&offer.offer.maker.to_ascii_lowercase())
                    }
                    _ => None,
                };
                compare_maker_track_record(ra, rb)
            })
            .then_with(|| {
                let ca = match a {
                    RankedSwapRoute::Direct { offer, .. } => offer.offer.created_at,
                    _ => i64::MAX,
                };
                let cb = match b {
                    RankedSwapRoute::Direct { offer, .. } => offer.offer.created_at,
                    _ => i64::MAX,
                };
                ca.cmp(&cb)
            })
    });

    let backstop = exolix.and_then(|q| {
        if q.from == from && q.to == to && q.pay == pay {
            Some(RankedSwapRoute::Exolix {
                quote: q.clone(),
                pay,
                receive: q.receive,
                net: q.receive,
            })
        } else {
            None
        }
    });

    if let Some(exo) = backstop {
        let exo_net = exo.net();
        let mut routes = Vec::with_capacity(direct.len() + 1);
        let mut worse = Vec::new();
        for r in direct {
            if r.net() >= exo_net {
                routes.push(r);
            } else {
                worse.push(r);
            }
        }
        routes.push(exo);
        routes.extend(worse);
        routes
    } else {
        direct
    }
}

/// Market-rate offer draft matching `draftOfferAtMarket` in `src/wallet/swap/offerBook.ts`.
pub fn draft_offer_at_market(
    from: MarketCoin,
    to: MarketCoin,
    pay: u128,
    held: Option<u128>,
    partial: bool,
    usd_from: Option<f64>,
    usd_to: Option<f64>,
) -> Result<handcash_machines::swap::SwapOfferDraft, &'static str> {
    if from == to {
        return Err("same-coin");
    }
    if pay == 0 {
        return Err("no-amount");
    }
    if let Some(h) = held {
        if pay > h {
            return Err("over-balance");
        }
    }
    let (Some(uf), Some(ut)) = (usd_from, usd_to) else {
        return Err("no-price");
    };
    if !uf.is_finite() || !ut.is_finite() || uf <= 0.0 || ut <= 0.0 {
        return Err("no-price");
    }
    let dec_diff = (from.decimals() as i32) - (to.decimals() as i32);
    let per_unit = (ut / uf) * 10f64.powi(dec_diff) * (PRICE_SCALE as f64);
    if !per_unit.is_finite() || per_unit < 1.0 || per_unit > 1e18 {
        return Err("no-price");
    }
    let price_give = per_unit.floor() as u128;
    let want = (pay * PRICE_SCALE) / price_give;
    if want == 0 {
        return Err("no-amount");
    }
    let smallest_useful =
        (PART_SHARE * direct_claim_cost(from) * PRICE_SCALE + price_give - 1) / price_give;
    let part = (want / PART_SHARE).max(smallest_useful);
    let part_want = part.min(want);
    Ok(handcash_machines::swap::SwapOfferDraft {
        give: from.as_str().to_string(),
        get: to.as_str().to_string(),
        pay,
        want,
        min_want: if partial { part_want } else { want },
        part_want,
        price: handcash_machines::swap::SwapPrice {
            give: price_give.to_string(),
            get: PRICE_SCALE.to_string(),
        },
    })
}

// ---------------------------------------------------------------------------
// Live Exolix HTTP Client & Durable SwapRecord (`exolix.ts`, `exolixSwap.ts`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwapRecord {
    pub id: String,
    pub via: String,
    pub from: String,
    pub to: String,
    pub pay: String,
    pub receive: String,
    pub deposit_address: String,
    pub payout: String,
    pub stage: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub txid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payout_txid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

pub fn swap_record_tone(status: &str, stage: &str) -> &'static str {
    if stage == "pay-failed" {
        return "failed";
    }
    match status {
        "success" | "claimed" | "done" => "done",
        "refunded" => "refunded",
        "overdue" | "failed" | "cancelled" => "failed",
        _ => "moving",
    }
}

pub fn swap_record_status_label(status: &str, stage: &str) -> &'static str {
    if stage == "pay-failed" {
        return "Deposit failed";
    }
    if stage == "created" {
        return "Deposit not paid";
    }
    if stage == "paying" {
        return "Sending deposit";
    }
    match status {
        "wait" => "Waiting for deposit",
        "confirmation" => "Confirming deposit",
        "confirmed" => "Deposit confirmed",
        "exchanging" => "Exchanging",
        "sending" => "Sending payout",
        "success" => "Completed",
        "overdue" => "Expired",
        "refunded" => "Refunded",
        "hold" => "Held for review",
        "failed" => "Failed",
        _ => "In progress",
    }
}

pub fn custodial_provider_label(via: &str) -> &'static str {
    if via == "changenow" {
        "ChangeNOW"
    } else {
        "Exolix"
    }
}

pub fn exolix_status_text(record: &SwapRecord) -> String {
    let provider = custodial_provider_label(&record.via);
    if record.stage == "created" {
        return "Opened, deposit not paid".into();
    }
    if record.stage == "paying" {
        return format!("Sending deposit to {provider}");
    }
    if record.stage == "pay-failed" {
        return match record.error {
            Some(ref e) if !e.is_empty() => format!("Deposit not paid — {e}"),
            _ => "Deposit not paid".into(),
        };
    }
    match record.status.as_str() {
        "wait" => format!("Deposit sent, {provider} waiting for it"),
        "confirmation" | "confirmed" => format!("{provider} confirming your deposit"),
        "exchanging" => format!("{provider} swapping"),
        "sending" => format!("{provider} paying out to this wallet"),
        "success" => "Paid out to this wallet".into(),
        "overdue" => format!("Expired at {provider}"),
        "refunded" => "Refunded to this wallet".into(),
        "hold" => format!("Held by {provider} for review"),
        "failed" => format!("Exchange failed at {provider}"),
        _ => "In progress".into(),
    }
}

pub fn is_exolix_final(status: &str) -> bool {
    matches!(status, "success" | "overdue" | "refunded" | "failed")
}

pub fn is_exolix_post_deposit(status: &str) -> bool {
    matches!(
        status,
        "confirmation" | "confirmed" | "exchanging" | "sending" | "success" | "refunded" | "hold"
    )
}

/// Follow all paid, in-flight (`paying`), and recently created/failed-broadcast Exolix swaps
/// across every post-deposit stage until terminal (`HC-S24-02`).
pub fn should_follow_exolix_record(r: &SwapRecord, now_ms: i64) -> bool {
    if r.via != "exolix" && r.via != "changenow" {
        return false;
    }
    let within_window = now_ms.saturating_sub(r.updated_at) < EXOLIX_PAYOUT_FOLLOW_MS;
    let active_stage = match r.stage.as_str() {
        "paid" | "paying" => true,
        "created" | "pay-failed" => r.txid.is_some() || within_window,
        _ => false,
    };
    if !active_stage {
        return false;
    }
    if !is_exolix_final(&r.status) {
        return true;
    }
    matches!(r.status.as_str(), "success" | "refunded") && r.payout_txid.is_none() && within_window
}

fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .build()
        .map_err(|e| format!("HTTP client failed: {e}"))
}

fn swap_cloud_origin(base: Option<&str>) -> String {
    base.unwrap_or(PUBLIC_BRC_CLOUD_ORIGIN)
        .trim_end_matches('/')
        .to_string()
}

fn json_units(coin: MarketCoin, value: &Value) -> Option<u128> {
    value
        .as_str()
        .and_then(|s| decimal_to_units(coin, s))
        .or_else(|| value.as_f64().and_then(|f| decimal_f64_to_units(coin, f)))
        .or_else(|| value.as_u64().map(u128::from))
}

fn json_smallest_units(value: &Value) -> Option<u128> {
    value
        .as_u64()
        .map(u128::from)
        .or_else(|| value.as_str().and_then(|s| s.parse().ok()))
}

fn cloud_error_detail(body: &Value, status: u16) -> String {
    body.get("error")
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
        .or_else(|| body.get("message").and_then(Value::as_str))
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("BRC-CLOUD HTTP {status}"))
}

fn custodial_quote_from_value(
    raw: &Value,
    from: MarketCoin,
    to: MarketCoin,
    pay: u128,
    now_ms: i64,
) -> Option<ExolixQuote> {
    let provider = raw.get("provider").and_then(Value::as_str)?;
    if provider != "exolix" && provider != "changenow" {
        return None;
    }
    if raw.get("custodial").and_then(Value::as_bool) == Some(false) {
        return None;
    }
    let receive = raw
        .get("receiveUnits")
        .and_then(json_smallest_units)
        .or_else(|| raw.get("receiveAmount").and_then(|v| json_units(to, v)))?;
    if receive == 0 {
        return None;
    }
    let min = raw
        .get("minUnits")
        .and_then(json_smallest_units)
        .or_else(|| raw.get("minAmount").and_then(|v| json_units(from, v)))
        .unwrap_or(0);
    let max = raw
        .get("maxUnits")
        .and_then(json_smallest_units)
        .or_else(|| raw.get("maxAmount").and_then(|v| json_units(from, v)))
        .unwrap_or(pay);
    Some(ExolixQuote {
        from,
        to,
        pay,
        receive,
        min,
        max,
        fetched_at_ms: now_ms,
        provider: provider.to_string(),
        rate_id: raw
            .get("rateId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
    })
}

fn refusal_from_providers(body: &Value, from: MarketCoin) -> ExolixRefusal {
    if let Some(providers) = body.get("providers").and_then(Value::as_object) {
        for name in ["exolix", "changenow"] {
            let Some(status) = providers.get(name) else { continue };
            if status.get("ok").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            match status.get("code").and_then(Value::as_str) {
                Some("below-min") => {
                    if let Some(min) = status.get("minAmount").and_then(|v| json_units(from, v)) {
                        return ExolixRefusal::BelowMin { min };
                    }
                }
                Some("above-max") => {
                    if let Some(max) = status.get("maxAmount").and_then(|v| json_units(from, v)) {
                        return ExolixRefusal::AboveMax { max };
                    }
                }
                _ => {}
            }
        }
        for name in ["exolix", "changenow"] {
            if let Some(msg) = providers
                .get(name)
                .and_then(|s| s.get("message"))
                .and_then(Value::as_str)
            {
                return ExolixRefusal::Unavailable {
                    detail: msg.to_string(),
                };
            }
        }
    }
    ExolixRefusal::Unavailable {
        detail: "No custodial swap quote.".into(),
    }
}

/// Fetch a fixed-rate custodial quote from BRC-CLOUD (`GET /v1/swaps/quotes`).
pub async fn fetch_exolix_quote(
    from: MarketCoin,
    to: MarketCoin,
    pay: u128,
    now_ms: i64,
) -> Result<ExolixQuote, ExolixRefusal> {
    fetch_exolix_quote_at(None, from, to, pay, now_ms).await
}

pub async fn fetch_exolix_quote_at(
    base: Option<&str>,
    from: MarketCoin,
    to: MarketCoin,
    pay: u128,
    now_ms: i64,
) -> Result<ExolixQuote, ExolixRefusal> {
    if from == to || pay == 0 {
        return Err(ExolixRefusal::Unavailable {
            detail: "Nothing to swap.".into(),
        });
    }
    if exolix_codes(from).is_none() || exolix_codes(to).is_none() {
        return Err(ExolixRefusal::Unavailable {
            detail: "This coin pair has no custodial route; direct offers only.".into(),
        });
    }
    let client = http_client().map_err(|detail| ExolixRefusal::Unavailable { detail })?;
    let amount_str = units_to_decimal(from, pay);
    let url = format!("{}{SWAP_QUOTES_PATH}", swap_cloud_origin(base));
    let res = client
        .get(&url)
        .query(&[
            ("from", from.as_str()),
            ("to", to.as_str()),
            ("amount", amount_str.as_str()),
            ("rateType", "fixed"),
            ("providers", "exolix,changenow"),
        ])
        .send()
        .await
        .map_err(|e| ExolixRefusal::Unavailable {
            detail: e.to_string(),
        })?;
    let status = res.status().as_u16();
    let body: Value = res.json().await.unwrap_or(Value::Null);
    if let Some(quotes) = body.get("quotes").and_then(Value::as_array) {
        for raw in quotes {
            if let Some(quote) = custodial_quote_from_value(raw, from, to, pay, now_ms) {
                if pay < quote.min {
                    return Err(ExolixRefusal::BelowMin { min: quote.min });
                }
                if quote.max > 0 && pay > quote.max {
                    return Err(ExolixRefusal::AboveMax { max: quote.max });
                }
                return Ok(quote);
            }
        }
    }
    if let Some(quote) = body
        .get("best")
        .and_then(|raw| custodial_quote_from_value(raw, from, to, pay, now_ms))
    {
        return Ok(quote);
    }
    if status != 200 && status != 422 && status != 503 {
        return Err(ExolixRefusal::Unavailable {
            detail: cloud_error_detail(&body, status),
        });
    }
    Err(refusal_from_providers(&body, from))
}

/// Create an Exolix fixed-rate exchange and verify payout, refund, deposit address, and amounts
/// against the confirmed quote before any coin leaves the wallet.
pub async fn create_exolix_exchange(
    from: MarketCoin,
    to: MarketCoin,
    pay: u128,
    quoted_receive: u128,
    own_withdrawal: &str,
    own_refund: &str,
    now_ms: i64,
) -> Result<SwapRecord, String> {
    create_exolix_exchange_at(
        PUBLIC_BRC_CLOUD_ORIGIN,
        from,
        to,
        pay,
        quoted_receive,
        own_withdrawal,
        own_refund,
        now_ms,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn create_exolix_exchange_at(
    cloud_base: &str,
    from: MarketCoin,
    to: MarketCoin,
    pay: u128,
    quoted_receive: u128,
    own_withdrawal: &str,
    own_refund: &str,
    now_ms: i64,
) -> Result<SwapRecord, String> {
    create_custodial_exchange_at(
        cloud_base,
        from,
        to,
        pay,
        quoted_receive,
        own_withdrawal,
        own_refund,
        None,
        None,
        now_ms,
    )
    .await
}

/// Create a fixed-rate custodial exchange (`exolix` or `changenow`) via BRC-CLOUD `POST /v1/swaps`,
/// forwarding the quoted `provider` and optional `rateId` lock token (parity with TS `exolixSwap.ts`).
#[allow(clippy::too_many_arguments)]
pub async fn create_custodial_exchange_at(
    cloud_base: &str,
    from: MarketCoin,
    to: MarketCoin,
    pay: u128,
    quoted_receive: u128,
    own_withdrawal: &str,
    own_refund: &str,
    provider_hint: Option<&str>,
    rate_id: Option<&str>,
    now_ms: i64,
) -> Result<SwapRecord, String> {
    if exolix_codes(from).is_none() || exolix_codes(to).is_none() {
        return Err("This coin pair has no custodial route.".into());
    }
    let client = http_client()?;
    let requested_provider = match provider_hint {
        Some("exolix") => "exolix",
        Some("changenow") => "changenow",
        _ => "auto",
    };
    let mut payload = json!({
        "provider": requested_provider,
        "from": from.as_str(),
        "to": to.as_str(),
        "amount": units_to_decimal(from, pay),
        "withdrawalAddress": own_withdrawal,
        "refundAddress": own_refund,
        "rateType": "fixed",
        "minReceiveAmount": units_to_decimal(to, quoted_receive),
    });
    if let Some(rid) = rate_id.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("rateId".into(), json!(rid));
        }
    }
    let url = format!("{}{SWAP_CREATE_PATH}", cloud_base.trim_end_matches('/'));
    let res = client
        .post(&url)
        .json(&payload)
        .send()
        .await
        .map_err(|e| format!("Swap create failed: {e}"))?;
    let status_code = res.status();
    let status = status_code.as_u16();
    let body: Value = res.json().await.unwrap_or(Value::Null);
    if !status_code.is_success() {
        return Err(cloud_error_detail(&body, status));
    }
    let id = body
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "The swap provider returned an exchange without an id.".to_string())?
        .to_string();
    let provider = body
        .get("provider")
        .and_then(Value::as_str)
        .filter(|s| *s == "exolix" || *s == "changenow")
        .unwrap_or("exolix")
        .to_string();
    let deposit_address = body
        .get("depositAddress")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "The swap provider returned no deposit address.".to_string())?
        .to_string();
    let withdrawal_address = body
        .get("withdrawalAddress")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if !withdrawal_address.eq_ignore_ascii_case(own_withdrawal.trim()) {
        return Err("The payout address did not match this wallet; refused before paying.".into());
    }
    validate_coin_address(from, &deposit_address)
        .map_err(|e| format!("Deposit address invalid for {}: {e}", from.code()))?;
    if deposit_address.eq_ignore_ascii_case(own_refund.trim()) {
        return Err("Deposit address matched this wallet's refund address; refused.".into());
    }
    if let Some(actual_pay) = body
        .get("payAmount")
        .or_else(|| body.get("amount"))
        .and_then(|v| json_units(from, v))
    {
        if actual_pay != pay {
            return Err("Deposit amount changed from the confirmed quote; refused before paying.".into());
        }
    }
    let actual_receive = body
        .get("receiveAmount")
        .or_else(|| body.get("amountTo"))
        .and_then(|v| json_units(to, v))
        .ok_or_else(|| "The swap provider returned an unreadable payout amount.".to_string())?;
    if actual_receive < quoted_receive {
        return Err("Payout dropped below the confirmed quote; refused before paying.".into());
    }
    let ex_status = body
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("wait")
        .to_string();
    Ok(SwapRecord {
        id,
        via: provider,
        from: from.as_str().into(),
        to: to.as_str().into(),
        pay: pay.to_string(),
        receive: actual_receive.to_string(),
        deposit_address,
        payout: own_withdrawal.to_string(),
        stage: "created".into(),
        status: ex_status,
        txid: None,
        payout_txid: None,
        error: None,
        created_at: now_ms,
        updated_at: now_ms,
    })
}

fn json_txid(body: &Value, cloud_key: &str, nested: &str) -> Option<String> {
    body.get(cloud_key)
        .and_then(Value::as_str)
        .or_else(|| {
            body.get(nested)
                .and_then(|h| h.get("hash"))
                .and_then(Value::as_str)
        })
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Poll BRC-CLOUD for one custodial swap's latest status, optional payout txid, and optional deposit txid.
pub async fn fetch_exolix_status_detail(
    id: &str,
    tx_url_base: Option<&str>,
) -> Result<(String, Option<String>, Option<String>), String> {
    fetch_custodial_status_detail("exolix", id, tx_url_base).await
}

pub async fn fetch_custodial_status_detail(
    provider: &str,
    id: &str,
    tx_url_base: Option<&str>,
) -> Result<(String, Option<String>, Option<String>), String> {
    let client = http_client()?;
    let provider = if provider == "changenow" { "changenow" } else { "exolix" };
    let url = format!(
        "{}{SWAP_CREATE_PATH}/{provider}/{id}",
        swap_cloud_origin(tx_url_base)
    );
    let res = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Swap status failed: {e}"))?;
    if !res.status().is_success() {
        return Err(format!("Swap status HTTP {}", res.status().as_u16()));
    }
    let body: Value = res.json().await.unwrap_or(Value::Null);
    let status = body
        .get("status")
        .and_then(Value::as_str)
        .filter(|s| {
            matches!(
                *s,
                "wait"
                    | "confirmation"
                    | "confirmed"
                    | "exchanging"
                    | "sending"
                    | "success"
                    | "overdue"
                    | "refunded"
                    | "hold"
                    | "failed"
            )
        })
        .ok_or_else(|| "The swap provider returned an unknown status.".to_string())?
        .to_string();
    Ok((
        status,
        json_txid(&body, "payoutTxid", "hashOut"),
        json_txid(&body, "payinTxid", "hashIn"),
    ))
}

/// Poll Exolix for one exchange's latest status and optional payout txid (`fetchExolixStatus`).
pub async fn fetch_exolix_status(
    id: &str,
    tx_url_base: Option<&str>,
) -> Result<(String, Option<String>), String> {
    let (status, payout_txid, _) = fetch_exolix_status_detail(id, tx_url_base).await?;
    Ok((status, payout_txid))
}

/// Poll Exolix for every open or payout-pending Exolix swap record (`refreshSwapRecords`).
/// Atomically upsert a swap record for the active account using `DurableStore::update_json` (`HC-S24-04`).
pub fn save_swap_record_atomic(
    services: &crate::state::AppServices,
    record: SwapRecord,
) -> Result<(), String> {
    let summary = services
        .current_session_summary()
        .ok_or_else(|| "Unlock your wallet first.".to_string())?;
    let key = crate::account_metadata::account_scoped_key(
        SWAP_RECORDS_KEY_BASE,
        &summary.chain,
        summary.account_index,
        &summary.identity_key,
    );
    let legacy_key = format!(
        "{SWAP_RECORDS_KEY_BASE}:{}:{}:{}",
        summary.chain,
        summary.account_index,
        summary.identity_key.trim().to_ascii_lowercase()
    );
    let res = services
        .durable
        .update_json::<Vec<SwapRecord>, _, _>(
            &key,
            || {
                services
                    .durable
                    .get(&legacy_key)
                    .and_then(|raw| serde_json::from_str::<Vec<SwapRecord>>(&raw).ok())
                    .unwrap_or_default()
            },
            |list| {
                if let Some(pos) = list.iter().position(|r| r.id == record.id) {
                    list[pos] = record;
                } else {
                    list.insert(0, record);
                }
                list.sort_by(|a, b| b.created_at.cmp(&a.created_at));
                list.truncate(50);
                Ok(())
            },
        );
    if res.is_ok() {
        services.schedule_account_metadata_sync();
    }
    res
}

pub async fn refresh_exolix_swap_records(services: &crate::state::AppServices) -> usize {
    refresh_exolix_swap_records_at(services, None).await
}

pub async fn refresh_exolix_swap_records_at(
    services: &crate::state::AppServices,
    tx_url_base: Option<&str>,
) -> usize {
    let now = crate::state::now_ms();
    let mut updated = 0usize;
    for mut rec in services.list_swap_records() {
        if !should_follow_exolix_record(&rec, now) {
            continue;
        }
        if let Ok((status, payout_txid, deposit_txid)) =
            fetch_custodial_status_detail(&rec.via, &rec.id, tx_url_base).await
        {
            let payout_changed = payout_txid.is_some() && payout_txid != rec.payout_txid;
            let deposit_recovered = rec.txid.is_none() && deposit_txid.is_some();
            let promote_paid = rec.stage != "paid" && is_exolix_post_deposit(&status);
            if status != rec.status || payout_changed || deposit_recovered || promote_paid {
                rec.status = status;
                if promote_paid {
                    rec.stage = "paid".into();
                    rec.error = None;
                }
                if let Some(p) = payout_txid {
                    rec.payout_txid = Some(p);
                }
                if rec.txid.is_none() {
                    if let Some(d) = deposit_txid {
                        rec.txid = Some(d);
                    }
                }
                rec.updated_at = crate::state::now_ms();
                if save_swap_record_atomic(services, rec).is_ok() {
                    updated += 1;
                }
            }
        }
    }
    if updated > 0 {
        services.bump_patch();
    }
    updated
}

/// Execute a full Exolix swap matching TS `runSwap.ts:runExolix`:
/// 1) verify spendable balance, 2) derive own payout & refund addresses,
/// 3) create & validate Exolix exchange, 4) persist `stage: created` before paying,
/// 5) pay the deposit from own wallet balance, 6) persist `stage: paid` (or `pay-failed`).
pub async fn execute_exolix_swap(
    services: &std::sync::Arc<crate::state::AppServices>,
    from: MarketCoin,
    to: MarketCoin,
    pay_units: u128,
    quoted_receive: u128,
) -> Result<SwapRecord, String> {
    execute_custodial_swap_with(
        services,
        from,
        to,
        pay_units,
        quoted_receive,
        None,
        None,
        None,
        None,
    )
    .await
}

/// Execute a custodial swap (`exolix` or `changenow`), forwarding the confirmed quote's
/// `provider` and optional `rate_id` lock token to BRC-CLOUD `POST /v1/swaps`.
#[allow(clippy::too_many_arguments)]
pub async fn execute_custodial_swap(
    services: &std::sync::Arc<crate::state::AppServices>,
    from: MarketCoin,
    to: MarketCoin,
    pay_units: u128,
    quoted_receive: u128,
    provider_hint: Option<&str>,
    rate_id: Option<&str>,
) -> Result<SwapRecord, String> {
    execute_custodial_swap_with(
        services,
        from,
        to,
        pay_units,
        quoted_receive,
        provider_hint,
        rate_id,
        None,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn execute_exolix_swap_with(
    services: &std::sync::Arc<crate::state::AppServices>,
    from: MarketCoin,
    to: MarketCoin,
    pay_units: u128,
    quoted_receive: u128,
    exolix_tx_url: Option<&str>,
    coin_explorer_base: Option<&str>,
) -> Result<SwapRecord, String> {
    execute_custodial_swap_with(
        services,
        from,
        to,
        pay_units,
        quoted_receive,
        None,
        None,
        exolix_tx_url,
        coin_explorer_base,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn execute_custodial_swap_with(
    services: &std::sync::Arc<crate::state::AppServices>,
    from: MarketCoin,
    to: MarketCoin,
    pay_units: u128,
    quoted_receive: u128,
    provider_hint: Option<&str>,
    rate_id: Option<&str>,
    exolix_tx_url: Option<&str>,
    coin_explorer_base: Option<&str>,
) -> Result<SwapRecord, String> {
    if pay_units == 0 {
        return Err("Enter a positive swap amount.".into());
    }
    if let Some(viewed_idx) = services.persisted_viewed_account_index() {
        services.take_viewed_account_for_spend(viewed_idx).await?;
    }
    let summary = services
        .current_session_summary()
        .ok_or_else(|| "Unlock your wallet first.".to_string())?;
    let root = services
        .active_root_secret()
        .ok_or_else(|| "Unlock your wallet first.".to_string())?;

    // Check spendable balance before opening an Exolix exchange.
    if from == MarketCoin::Bsv {
        let bal = services
            .engine
            .read_balance(&summary.account_id, summary.generation)
            .await
            .map_err(|e| e.to_string())?;
        if (bal.spendable_sats as u128) < pay_units {
            return Err(format!(
                "This wallet can spend {} BSV, less than {}.",
                units_to_decimal(from, bal.spendable_sats as u128),
                units_to_decimal(from, pay_units)
            ));
        }
    } else if matches!(
        from,
        MarketCoin::Ltc | MarketCoin::Btc | MarketCoin::Bch | MarketCoin::Doge
    ) {
        let own_addr = crate::multicoin::derive_native_coin_address(&root, from, false)?;
        let client = match coin_explorer_base {
            Some(b) => crate::coin_tx::CoinChainClient::with_base_url(b)?,
            None => crate::coin_tx::CoinChainClient::new()?,
        };
        let utxos = client.address_utxos(from, &own_addr).await?;
        let spendable: u128 = utxos.iter().map(|u| u.value as u128).sum();
        let est_fee = crate::swap_service::direct_claim_cost(from) as u128;
        let needed = pay_units.saturating_add(est_fee);
        if spendable < needed {
            return Err(format!(
                "This wallet can spend {} {}, less than {} (including ~{} {} network fee).",
                units_to_decimal(from, spendable),
                from.code(),
                units_to_decimal(from, needed),
                units_to_decimal(from, est_fee),
                from.code()
            ));
        }
    } else {
        return Err(format!("Exolix does not support paying from {}.", from.code()));
    }

    let own_withdrawal = services.derive_account_coin_address(to)?;
    let own_refund = services.derive_account_coin_address(from)?;
    let now = crate::state::now_ms();
    let mut rec = create_custodial_exchange_at(
        exolix_tx_url.unwrap_or(PUBLIC_BRC_CLOUD_ORIGIN),
        from,
        to,
        pay_units,
        quoted_receive,
        &own_withdrawal,
        &own_refund,
        provider_hint,
        rate_id,
        now,
    )
    .await?;
    // Persist created record atomically BEFORE sending deposit so crashes never lose track of an exchange.
    save_swap_record_atomic(services, rec.clone())?;

    // Pay the deposit from own wallet balance.
    let pay_res: Result<String, String> = if from == MarketCoin::Bsv {
        // Persist paying intent BEFORE broadcasting BSV deposit (`HC-S23-03`, `HC-S24-02`).
        rec.stage = "paying".into();
        rec.updated_at = crate::state::now_ms();
        save_swap_record_atomic(services, rec.clone())?;
        let swap_memo = if rec.via == "changenow" {
            "ChangeNOW swap"
        } else {
            "Exolix swap"
        };
        services
            .send_bsv_async(&rec.deposit_address, pay_units as u64, swap_memo)
            .await
    } else {
        let client = match coin_explorer_base {
            Some(b) => crate::coin_tx::CoinChainClient::with_base_url(b)?,
            None => crate::coin_tx::CoinChainClient::new()?,
        };
        let own_addr = crate::multicoin::derive_native_coin_address(&root, from, false)?;
        let raw_utxos = client.address_utxos(from, &own_addr).await?;
        let unreserved = crate::coin_wallet::filter_unreserved_coin_utxos(services, &summary, from, raw_utxos);
        let own_script = crate::coin_tx::address_to_coin_locking_script(from, &own_addr)?;
        let utxos = client
            .verify_utxos_from_prev_txs(from, &own_script, &unreserved)
            .await?;
        let dest_script =
            crate::coin_tx::address_to_coin_locking_script(from, &rec.deposit_address)?;
        let fee_rate = client.fee_rate(from).await;
        let (tx, raw_hex, local_txid, fee) = crate::coin_tx::build_and_sign_coin_tx(
            from,
            &root,
            &utxos,
            &[(dest_script, pay_units as u64)],
            fee_rate,
        )?;
        let change_vout = (tx.outputs.len() > 1).then(|| (1u32, tx.outputs[1].value));
        crate::coin_wallet::reserve_coin_utxos_pre_broadcast(
            services,
            &summary,
            from,
            &tx,
            &local_txid,
            &raw_hex,
            &rec.deposit_address,
            pay_units as u64,
            fee,
            change_vout,
            Some(format!("{}:{}", rec.via, rec.id)),
        )?;
        // Persist paying intent + locally computed txid BEFORE broadcast (`HC-S23-03`, `HC-S26-02`).
        rec.stage = "paying".into();
        rec.txid = Some(local_txid.clone());
        rec.updated_at = crate::state::now_ms();
        save_swap_record_atomic(services, rec.clone())?;
        match client.broadcast(from, &raw_hex).await {
            Ok(_) => {
                crate::coin_wallet::mark_coin_payment_status(services, &summary, from, &local_txid, "sent", None);
                Ok(local_txid)
            }
            Err(err) => {
                crate::coin_wallet::mark_coin_payment_status(
                    services,
                    &summary,
                    from,
                    &local_txid,
                    "failed",
                    Some(err.clone()),
                );
                Err(err)
            }
        }
    };

    match pay_res {
        Ok(txid) => {
            rec.stage = "paid".into();
            rec.txid = Some(txid);
            rec.error = None;
            rec.updated_at = crate::state::now_ms();
            save_swap_record_atomic(services, rec.clone())?;
            services.bump_patch();
            Ok(rec)
        }
        Err(err) => {
            rec.stage = "pay-failed".into();
            rec.error = Some(err.clone());
            rec.updated_at = crate::state::now_ms();
            let _ = save_swap_record_atomic(services, rec);
            services.bump_patch();
            Err(err)
        }
    }
}

// ---------------------------------------------------------------------------
// Offer Book HTTP Client (`src/wallet/swap/offerBook.ts`)
// ---------------------------------------------------------------------------

pub fn swap_offer_book_url(path: &str) -> String {
    let base = PUBLIC_BRC_CLOUD_ORIGIN.trim_end_matches('/');
    format!("{base}/v1/market/swap-offers{path}")
}

#[derive(Clone, Debug, Default)]
pub struct OfferBookPage {
    pub offers: Vec<SignedSwapOffer>,
    pub filled: HashMap<String, u128>,
}

/// Fetch standing swap offers from BRC-CLOUD and re-verify every offer's signature locally.
pub async fn browse_swap_offer_book(
    give: Option<MarketCoin>,
    get: Option<MarketCoin>,
    now_ms: i64,
) -> Result<OfferBookPage, String> {
    let client = http_client()?;
    let mut params: Vec<(&str, &str)> = vec![("limit", "100")];
    if let Some(g) = give {
        params.push(("give", g.as_str()));
    }
    if let Some(g) = get {
        params.push(("get", g.as_str()));
    }
    let res = client
        .get(swap_offer_book_url(""))
        .query(&params)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| format!("Offer book unavailable: {e}"))?;
    if !res.status().is_success() {
        return Err(format!("Offer book HTTP {}", res.status().as_u16()));
    }
    let body: Value = res.json().await.unwrap_or(Value::Null);
    let mut offers = Vec::new();
    if let Some(arr) = body.get("offers").and_then(Value::as_array) {
        for item in arr {
            if let Ok(signed) = serde_json::from_value::<SignedSwapOffer>(item.clone()) {
                if verify_swap_offer(&signed, now_ms).is_ok() {
                    offers.push(signed);
                }
            }
        }
    }
    let mut filled = HashMap::new();
    if let Some(obj) = body.get("filled").and_then(Value::as_object) {
        for o in &offers {
            if let Some(u) = obj
                .get(&o.offer.nonce)
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<u128>().ok())
            {
                filled.insert(o.offer.nonce.clone(), u);
            }
        }
    }
    offers.sort_by(|a, b| b.offer.created_at.cmp(&a.offer.created_at));
    Ok(OfferBookPage { offers, filled })
}

/// Sign a swap offer draft and publish it to BRC-CLOUD (`/v1/market/swap-offers`).
pub async fn publish_swap_offer(
    draft: &handcash_machines::swap::SwapOfferDraft,
    root: &SecretKeyBytes,
    messagebox: Option<String>,
    now_ms: i64,
) -> Result<SignedSwapOffer, String> {
    let maker = root.public_key_hex().map_err(|e| e.to_string())?;
    let nonce = encode_hex(SecretKeyBytes::random().as_bytes());
    let offer = SwapOffer {
        v: 1,
        maker,
        give: draft.give.clone(),
        get: draft.get.clone(),
        price: OfferPrice {
            give: draft.price.give.clone(),
            get: draft.price.get.clone(),
        },
        min_get: draft.min_want.to_string(),
        max_get: draft.want.to_string(),
        created_at: now_ms,
        expires_at: now_ms + MAX_OFFER_TTL_MS,
        nonce,
        messagebox,
    };
    let signed = sign_swap_offer(offer, root)?;
    let client = http_client()?;
    let res = client
        .post(swap_offer_book_url(""))
        .json(&json!({ "offer": signed }))
        .send()
        .await
        .map_err(|e| format!("Offer publish failed: {e}"))?;
    let status_code = res.status();
    if !status_code.is_success() {
        let body: Value = res.json().await.unwrap_or(Value::Null);
        let detail = body
            .get("error")
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("HTTP {}", status_code.as_u16()));
        return Err(format!("Offer book refused the offer: {detail}"));
    }
    Ok(signed)
}

/// Tell the BRC-CLOUD offer book how much of a part-fillable standing offer has been taken.
pub async fn report_swap_offer_filled(
    nonce: &str,
    filled: u128,
    root: &SecretKeyBytes,
) -> Result<(), String> {
    let sig = sign_swap_offer_filled(nonce, filled, root)?;
    let client = http_client()?;
    let res = client
        .post(swap_offer_book_url(&format!("/{nonce}/filled")))
        .json(&json!({ "filled": filled.to_string(), "sig": sig }))
        .send()
        .await
        .map_err(|e| format!("Offer fill report failed: {e}"))?;
    if !res.status().is_success() {
        let code = res.status().as_u16();
        let body: Value = res.json().await.unwrap_or(Value::Null);
        let detail = body
            .get("error")
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("HTTP {code}"));
        return Err(format!("Offer book refused fill report: {detail}"));
    }
    Ok(())
}

/// Withdraw this wallet's standing offer by posting a signed cancel to BRC-CLOUD.
pub async fn cancel_swap_offer(nonce: &str, root: &SecretKeyBytes) -> Result<(), String> {
    let sig = sign_swap_offer_cancel(nonce, root)?;
    let client = http_client()?;
    let res = client
        .post(swap_offer_book_url(&format!("/{nonce}/cancel")))
        .json(&json!({ "sig": sig }))
        .send()
        .await
        .map_err(|e| format!("Offer cancel failed: {e}"))?;
    let status_code = res.status();
    if !status_code.is_success() {
        let body: Value = res.json().await.unwrap_or(Value::Null);
        let detail = body
            .get("error")
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("HTTP {}", status_code.as_u16()));
        return Err(format!("Offer book refused the cancel: {detail}"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Bitcoin-Family HTLC Script Builder (`src/wallet/swap/htlc.ts`)
// ---------------------------------------------------------------------------

fn encode_script_num(n: u32) -> Vec<u8> {
    if n == 0 {
        return Vec::new();
    }
    let mut v = n as u64;
    let mut out = Vec::new();
    while v > 0 {
        out.push((v & 0xff) as u8);
        v >>= 8;
    }
    if out.last().copied().unwrap_or(0) & 0x80 != 0 {
        out.push(0x00);
    }
    out
}

fn push_data(buf: &mut Vec<u8>, data: &[u8]) {
    let len = data.len();
    if len <= 75 {
        buf.push(len as u8);
    } else if len <= 255 {
        buf.push(0x4c);
        buf.push(len as u8);
    } else {
        buf.push(0x4d);
        buf.extend_from_slice(&(len as u16).to_le_bytes());
    }
    buf.extend_from_slice(data);
}

/// Build standard Bitcoin-family HTLC redeem/witness script:
/// `OP_IF OP_SHA256 <hash32> OP_EQUALVERIFY <claimer_pk33> OP_CHECKSIG
///  OP_ELSE <locktime> OP_CHECKLOCKTIMEVERIFY OP_DROP <refunder_pk33> OP_CHECKSIG OP_ENDIF`
pub fn build_coin_htlc_script(
    hash_lock: &[u8; 32],
    claimer_pubkey: &[u8; 33],
    refunder_pubkey: &[u8; 33],
    locktime: u32,
) -> Vec<u8> {
    let mut s = Vec::with_capacity(110);
    s.push(0x63); // OP_IF
    s.push(0xa8); // OP_SHA256
    push_data(&mut s, hash_lock);
    s.push(0x88); // OP_EQUALVERIFY
    push_data(&mut s, claimer_pubkey);
    s.push(0xac); // OP_CHECKSIG
    s.push(0x67); // OP_ELSE
    let lt_bytes = encode_script_num(locktime);
    push_data(&mut s, &lt_bytes);
    s.push(0xb1); // OP_CHECKLOCKTIMEVERIFY
    s.push(0x75); // OP_DROP
    push_data(&mut s, refunder_pubkey);
    s.push(0xac); // OP_CHECKSIG
    s.push(0x68); // OP_ENDIF
    s
}

/// P2WSH locking script (`OP_0 <sha256(witness_script)>`) for LTC/BTC HTLCs.
pub fn p2wsh_locking_script(witness_script: &[u8]) -> Vec<u8> {
    let h = sha256(witness_script);
    let mut out = Vec::with_capacity(34);
    out.push(0x00);
    out.push(0x20);
    out.extend_from_slice(&h);
    out
}

/// P2SH locking script (`OP_HASH160 <hash160(redeem_script)> OP_EQUAL`) for BCH/DOGE HTLCs.
pub fn p2sh_locking_script(redeem_script: &[u8]) -> Vec<u8> {
    let h = hash160(redeem_script);
    let mut out = Vec::with_capacity(23);
    out.push(0xa9);
    out.push(0x14);
    out.extend_from_slice(&h);
    out.push(0x87);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_swap_offer_roundtrip_and_tamper_rejection() {
        let root = SecretKeyBytes::from_hex(&"22".repeat(32)).unwrap();
        let maker = root.public_key_hex().unwrap();
        let now = 1_700_000_000_000i64;
        let offer = SwapOffer {
            v: 1,
            maker,
            give: "ltc".into(),
            get: "bsv".into(),
            price: OfferPrice {
                give: "50000000".into(),
                get: "100000000".into(),
            },
            min_get: "10000000".into(),
            max_get: "100000000".into(),
            created_at: now - 1000,
            expires_at: now + 3_600_000,
            nonce: "ab".repeat(32),
            messagebox: Some("https://brc-cloud.handcash.io".into()),
        };
        let signed = sign_swap_offer(offer, &root).unwrap();
        assert_eq!(verify_swap_offer(&signed, now), Ok(()));

        // Tampering with price invalidates signature
        let mut bad = signed.clone();
        bad.offer.price.give = "99999999".into();
        assert_eq!(verify_swap_offer(&bad, now), Err(OfferRefusal::Signature));

        // Expired offer is rejected
        assert_eq!(
            verify_swap_offer(&signed, signed.offer.expires_at + 1),
            Err(OfferRefusal::Expired)
        );
    }

    #[test]
    fn route_swap_ranks_better_direct_before_exolix_and_worse_after() {
        let now = 1_700_000_000_000i64;
        let m1 = SecretKeyBytes::from_hex(&"33".repeat(32)).unwrap();
        let m2 = SecretKeyBytes::from_hex(&"44".repeat(32)).unwrap();
        let good_offer = sign_swap_offer(
            SwapOffer {
                v: 1,
                maker: m1.public_key_hex().unwrap(),
                give: "ltc".into(),
                get: "bsv".into(),
                price: OfferPrice {
                    give: "60000000".into(),
                    get: "100000000".into(),
                },
                min_get: "10000000".into(),
                max_get: "200000000".into(),
                created_at: now - 10_000,
                expires_at: now + 3_600_000,
                nonce: "11".repeat(32),
                messagebox: None,
            },
            &m1,
        )
        .unwrap();
        let worse_offer = sign_swap_offer(
            SwapOffer {
                v: 1,
                maker: m2.public_key_hex().unwrap(),
                give: "ltc".into(),
                get: "bsv".into(),
                price: OfferPrice {
                    give: "40000000".into(),
                    get: "100000000".into(),
                },
                min_get: "10000000".into(),
                max_get: "200000000".into(),
                created_at: now - 20_000,
                expires_at: now + 3_600_000,
                nonce: "22".repeat(32),
                messagebox: None,
            },
            &m2,
        )
        .unwrap();
        let exolix = ExolixQuote {
            from: MarketCoin::Bsv,
            to: MarketCoin::Ltc,
            pay: 100_000_000,
            receive: 50_000_000,
            min: 10_000_000,
            max: 500_000_000,
            fetched_at_ms: now,
            provider: "exolix".into(),
            rate_id: None,
        };
        let routes = route_swap(
            MarketCoin::Bsv,
            MarketCoin::Ltc,
            100_000_000,
            &[worse_offer, good_offer],
            Some(&exolix),
            now,
            None,
            &HashMap::new(),
        );
        assert_eq!(routes.len(), 3);
        assert_eq!(routes[0].kind(), "direct");
        assert_eq!(routes[1].kind(), "exolix");
        assert_eq!(routes[2].kind(), "direct");
        assert!(routes[0].net() >= routes[1].net());
        assert!(routes[1].net() > routes[2].net());
    }

    #[test]
    fn draft_offer_at_market_and_htlc_script_build() {
        let draft = draft_offer_at_market(
            MarketCoin::Bsv,
            MarketCoin::Ltc,
            100_000_000,
            Some(200_000_000),
            false,
            Some(50.0),
            Some(100.0),
        )
        .unwrap();
        assert_eq!(draft.give, "bsv");
        assert_eq!(draft.get, "ltc");
        assert_eq!(draft.want, 50_000_000);

        let claimer = SecretKeyBytes::from_hex(&"55".repeat(32))
            .unwrap()
            .public_key_compressed()
            .unwrap();
        let refunder = SecretKeyBytes::from_hex(&"66".repeat(32))
            .unwrap()
            .public_key_compressed()
            .unwrap();
        let htlc = build_coin_htlc_script(&[0xaa; 32], &claimer, &refunder, 1_700_100_000);
        assert_eq!(htlc[0], 0x63); // OP_IF
        assert_eq!(*htlc.last().unwrap(), 0x68); // OP_ENDIF
        assert_eq!(p2wsh_locking_script(&htlc).len(), 34);
        assert_eq!(p2sh_locking_script(&htlc).len(), 23);
    }

    #[test]
    fn exolix_poller_follows_all_post_deposit_stages_and_created_or_paying_records() {
        let now = 1_750_000_000_000i64;
        let mk = |stage: &str, status: &str, payout_txid: Option<&str>, updated_at: i64| SwapRecord {
            id: "ex1".into(),
            via: "exolix".into(),
            from: "bsv".into(),
            to: "ltc".into(),
            pay: "100000".into(),
            receive: "50000".into(),
            deposit_address: "1addr".into(),
            payout: "ltc1addr".into(),
            stage: stage.into(),
            status: status.into(),
            txid: None,
            payout_txid: payout_txid.map(str::to_string),
            error: None,
            created_at: now - 60_000,
            updated_at,
        };
        // All post-deposit / active stages must be followed (`HC-S24-02`).
        for stage in ["paid", "paying", "created", "pay-failed"] {
            for st in ["wait", "confirmation", "confirmed", "exchanging", "sending", "hold"] {
                assert!(
                    should_follow_exolix_record(&mk(stage, st, None, now - 10_000), now),
                    "expected to follow stage={stage} status={st}"
                );
            }
        }
        // Success without payout_txid still followed within window; with payout_txid stops.
        assert!(should_follow_exolix_record(&mk("paid", "success", None, now - 10_000), now));
        assert!(!should_follow_exolix_record(&mk("paid", "success", Some(&"aa".repeat(32)), now - 10_000), now));
        // Terminal overdue/failed stops polling.
        assert!(!should_follow_exolix_record(&mk("created", "overdue", None, now - 10_000), now));
        assert!(!should_follow_exolix_record(&mk("paid", "failed", None, now - 10_000), now));
        assert_eq!(swap_record_status_label("wait", "paying"), "Sending deposit");
        assert_eq!(swap_record_status_label("hold", "paid"), "Held for review");
        assert_eq!(swap_record_status_label("failed", "paid"), "Failed");
    }

    #[test]
    fn exolix_poller_promotes_post_deposit_stage_and_recovers_txids() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let addr = server.server_addr().to_ip().unwrap();
        let base_url = format!("http://{addr}");
        let deposit_txid = "11".repeat(32);
        let payout_txid = "22".repeat(32);
        let dep_c = deposit_txid.clone();
        let pay_c = payout_txid.clone();
        let handle = std::thread::spawn(move || {
            let responses = [
                json!({"status": "confirmation", "payinTxid": dep_c, "provider": "exolix"}),
                json!({"status": "exchanging", "payinTxid": dep_c, "provider": "exolix"}),
                json!({"status": "success", "payinTxid": dep_c, "payoutTxid": pay_c, "provider": "exolix"}),
            ];
            for body in responses {
                if let Ok(req) = server.recv() {
                    let resp = tiny_http::Response::from_string(body.to_string())
                        .with_header(
                            tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap(),
                        );
                    let _ = req.respond(resp);
                }
            }
        });

        let dir = std::env::temp_dir().join(format!(
            "hc-exolix-poll-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let svc = crate::state::AppServices::open_in(dir.clone(), false).unwrap();
        let (phrase, _) = handcash_primitives::keys::generate_mnemonic_24().unwrap();
        let _ = svc
            .restore_vault(
                "swapper",
                &phrase,
                "",
                "Pass1234!",
                "main",
                handcash_primitives::keys::MnemonicScheme::Brc157,
            )
            .unwrap();
        let now = crate::state::now_ms();
        let rec = SwapRecord {
            id: "ex-follow-1".into(),
            via: "exolix".into(),
            from: "bsv".into(),
            to: "ltc".into(),
            pay: "100000".into(),
            receive: "50000".into(),
            deposit_address: "1addr".into(),
            payout: "ltc1addr".into(),
            stage: "pay-failed".into(),
            status: "wait".into(),
            txid: None,
            payout_txid: None,
            error: Some("network timeout".into()),
            created_at: now - 10_000,
            updated_at: now - 5_000,
        };
        save_swap_record_atomic(&svc, rec).unwrap();

        let rt = tokio::runtime::Runtime::new().unwrap();
        // 1) Confirmation promotes pay-failed -> paid, clears error, recovers hashIn txid.
        assert_eq!(rt.block_on(refresh_exolix_swap_records_at(&svc, Some(&base_url))), 1);
        let r1 = svc.list_swap_records().into_iter().find(|r| r.id == "ex-follow-1").unwrap();
        assert_eq!(r1.stage, "paid");
        assert_eq!(r1.status, "confirmation");
        assert_eq!(r1.txid.as_deref(), Some(deposit_txid.as_str()));
        assert!(r1.error.is_none());

        // 2) Exchanging continues following.
        assert_eq!(rt.block_on(refresh_exolix_swap_records_at(&svc, Some(&base_url))), 1);
        let r2 = svc.list_swap_records().into_iter().find(|r| r.id == "ex-follow-1").unwrap();
        assert_eq!(r2.status, "exchanging");

        // 3) Success records hashOut payout_txid and stops further polling.
        assert_eq!(rt.block_on(refresh_exolix_swap_records_at(&svc, Some(&base_url))), 1);
        let r3 = svc.list_swap_records().into_iter().find(|r| r.id == "ex-follow-1").unwrap();
        assert_eq!(r3.status, "success");
        assert_eq!(r3.payout_txid.as_deref(), Some(payout_txid.as_str()));
        assert!(!should_follow_exolix_record(&r3, crate::state::now_ms()));

        let _ = handle.join();
        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn maker_track_record_tiebreaks_equal_net_without_overriding_higher_net_or_exolix() {
        assert_eq!(compute_median(&[60, 120, 180, 240, 300, 360, 420, 480, 540, 3600]), Some(330));
        assert_eq!(compute_p90(&[60, 120, 180, 240, 300, 360, 420, 480, 540, 3600]), Some(540));

        let slow_sk = [0x11u8; 32];
        let fast_sk = [0x22u8; 32];
        let better_sk = [0x33u8; 32];
        let now = 1_800_000_001_000i64;
        let mk_offer = |sk_raw: [u8; 32], created_at: i64, nonce_b: u8, give_p: &str| {
            let sk = SecretKeyBytes::from_bytes(sk_raw).unwrap();
            let pub_hex = sk.public_key_hex().unwrap();
            let offer = SwapOffer {
                v: 1,
                maker: pub_hex,
                give: "ltc".into(),
                get: "bsv".into(),
                price: OfferPrice { give: give_p.into(), get: "100000000".into() },
                min_get: "1000000".into(),
                max_get: "50000000".into(),
                created_at,
                expires_at: created_at + MAX_OFFER_TTL_MS,
                nonce: encode_hex(&[nonce_b; 32]),
                messagebox: None,
            };
            sign_swap_offer(offer, &sk).unwrap()
        };

        let slow_older = mk_offer(slow_sk, now - 1000, 0x01, "28000000");
        let fast_newer = mk_offer(fast_sk, now - 500, 0x02, "28000000");
        let higher_net = mk_offer(better_sk, now - 100, 0x03, "29000000");

        let mut records = HashMap::new();
        records.insert(
            fast_newer.offer.maker.to_ascii_lowercase(),
            MakerTrackRecord {
                maker: fast_newer.offer.maker.to_ascii_lowercase(),
                fills: 8,
                misses: 0,
                total_tracked: 8,
                settled_count: 8,
                distinct_takers: 5,
                fill_time_median_sec: Some(300),
                fill_time_p90_sec: Some(600),
                evidence_class: "settled".into(),
                ..Default::default()
            },
        );
        records.insert(
            slow_older.offer.maker.to_ascii_lowercase(),
            MakerTrackRecord {
                maker: slow_older.offer.maker.to_ascii_lowercase(),
                fills: 4,
                misses: 2,
                total_tracked: 6,
                settled_count: 6,
                distinct_takers: 3,
                fill_time_median_sec: Some(7200),
                fill_time_p90_sec: Some(14400),
                evidence_class: "settled".into(),
                ..Default::default()
            },
        );

        // 1. Equal net: fast reliable maker beats older slow/miss-prone maker
        let ranked = route_swap_with_records(
            MarketCoin::Bsv,
            MarketCoin::Ltc,
            10_000_000,
            &[slow_older.clone(), fast_newer.clone()],
            None,
            now,
            None,
            &HashMap::new(),
            &records,
        );
        assert_eq!(ranked.len(), 2);
        match &ranked[0] {
            RankedSwapRoute::Direct { offer, .. } => assert_eq!(offer.offer.maker, fast_newer.offer.maker),
            _ => panic!("expected fast maker first"),
        }

        // 2. Strictly higher net ALWAYS wins even over faster maker
        let ranked_net = route_swap_with_records(
            MarketCoin::Bsv,
            MarketCoin::Ltc,
            10_000_000,
            &[fast_newer.clone(), higher_net.clone()],
            None,
            now,
            None,
            &HashMap::new(),
            &records,
        );
        match &ranked_net[0] {
            RankedSwapRoute::Direct { offer, .. } => assert_eq!(offer.offer.maker, higher_net.offer.maker),
            _ => panic!("expected higher net first"),
        }

        // 3. Exolix backstop paying more still beats fast direct maker
        let exo = ExolixQuote {
            from: MarketCoin::Bsv,
            to: MarketCoin::Ltc,
            pay: 10_000_000,
            receive: 3_500_000,
            min: 1_000_000,
            max: 100_000_000,
            fetched_at_ms: now,
            provider: "exolix".into(),
            rate_id: None,
        };
        let ranked_exo = route_swap_with_records(
            MarketCoin::Bsv,
            MarketCoin::Ltc,
            10_000_000,
            &[fast_newer],
            Some(&exo),
            now,
            None,
            &HashMap::new(),
            &records,
        );
        assert_eq!(ranked_exo[0].kind(), "exolix");
    }

    #[test]
    fn custodial_provider_label_and_changenow_status_text() {
        assert_eq!(custodial_provider_label("changenow"), "ChangeNOW");
        assert_eq!(custodial_provider_label("exolix"), "Exolix");
        assert_eq!(custodial_provider_label(""), "Exolix");

        let mut rec = SwapRecord {
            id: "3a7ea1b4703eea".into(),
            via: "changenow".into(),
            from: "bsv".into(),
            to: "ltc".into(),
            pay: "1000000".into(),
            receive: "500000".into(),
            deposit_address: "1dep".into(),
            payout: "Lpay".into(),
            stage: "paying".into(),
            status: "wait".into(),
            txid: None,
            payout_txid: None,
            error: None,
            created_at: 1000,
            updated_at: 1000,
        };
        assert_eq!(exolix_status_text(&rec), "Sending deposit to ChangeNOW");
        rec.stage = "paid".into();
        for (status, expected) in [
            ("wait", "Deposit sent, ChangeNOW waiting for it"),
            ("confirmation", "ChangeNOW confirming your deposit"),
            ("confirmed", "ChangeNOW confirming your deposit"),
            ("exchanging", "ChangeNOW swapping"),
            ("sending", "ChangeNOW paying out to this wallet"),
            ("overdue", "Expired at ChangeNOW"),
            ("hold", "Held by ChangeNOW for review"),
            ("failed", "Exchange failed at ChangeNOW"),
        ] {
            rec.status = status.into();
            assert_eq!(exolix_status_text(&rec), expected);
        }
        rec.via = "exolix".into();
        rec.status = "wait".into();
        assert_eq!(exolix_status_text(&rec), "Deposit sent, Exolix waiting for it");
    }
}
