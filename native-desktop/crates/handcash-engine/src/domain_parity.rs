// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Wave T5 domain parity modules ported 1:1 from TypeScript:
//! - `src/wallet/coins/{coinChains,budget,depositPhase}.ts`
//! - `src/wallet/swap/{unlockHold,swapView,legChains}.ts`
//! - `src/wallet/amounts.ts`, `src/wallet/bnt/{assetLabel,phase}.ts`
//! - `src/wallet/import/handcashHandle.ts`

use std::collections::HashMap;

// ── Coins (BRC-213) ─────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CoinChain {
    Ltc,
    Bch,
    Btc,
    Doge,
}

pub const COIN_CHAINS: [CoinChain; 4] = [
    CoinChain::Ltc,
    CoinChain::Bch,
    CoinChain::Btc,
    CoinChain::Doge,
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CoinInfo {
    pub label: &'static str,
    pub ticker: &'static str,
    pub decimals: u8,
    pub confirmations: u32,
    pub block_minutes: f64,
}

impl CoinChain {
    pub const fn info(self) -> CoinInfo {
        match self {
            Self::Ltc => CoinInfo {
                label: "Litecoin",
                ticker: "LTC",
                decimals: 8,
                confirmations: 6,
                block_minutes: 2.5,
            },
            Self::Bch => CoinInfo {
                label: "Bitcoin Cash",
                ticker: "BCH",
                decimals: 8,
                confirmations: 6,
                block_minutes: 10.0,
            },
            Self::Btc => CoinInfo {
                label: "Bitcoin",
                ticker: "BTC",
                decimals: 8,
                confirmations: 3,
                block_minutes: 10.0,
            },
            Self::Doge => CoinInfo {
                label: "Dogecoin",
                ticker: "DOGE",
                decimals: 8,
                confirmations: 20,
                block_minutes: 1.0,
            },
        }
    }
}

pub fn coin_approval_title(chain: CoinChain) -> String {
    format!("Approve {} payment", chain.info().label)
}

pub fn coin_chain_of_approval_title(title: Option<&str>) -> Option<CoinChain> {
    let title = title?;
    COIN_CHAINS
        .into_iter()
        .find(|&chain| coin_approval_title(chain) == title)
}

pub const MAX_COIN_REFERENCE: usize = 128;

pub fn coin_reference_of(raw: Option<&str>) -> Option<String> {
    let reference = raw?.trim();
    if reference.is_empty()
        || reference.chars().count() > MAX_COIN_REFERENCE
        || reference
            .bytes()
            .any(|b| b <= 0x1f || b == 0x7f)
    {
        return None;
    }
    Some(reference.to_string())
}

/// Mirror of `coinBudgetSats`: satoshis of equal USD value, rounded up; `None` without prices.
pub fn coin_budget_sats(units: u128, usd_per_coin: Option<f64>, usd_per_bsv: Option<f64>) -> Option<u64> {
    let usd_per_coin = usd_per_coin?;
    let usd_per_bsv = usd_per_bsv?;
    if !usd_per_coin.is_finite() || !usd_per_bsv.is_finite() || usd_per_coin <= 0.0 || usd_per_bsv <= 0.0 {
        return None;
    }
    let sats = ((units as f64) * usd_per_coin / usd_per_bsv).ceil();
    if !sats.is_finite() || sats <= 0.0 || sats > ((1u64 << 53) - 1) as f64 {
        return None;
    }
    Some(sats as u64)
}

const USDC_ATOMS_PER_USD: f64 = 1_000_000.0;

/// Mirror of `usdcBudgetSats`: dollar value of USDC atoms in satoshis, rounded up.
pub fn usdc_budget_sats(atoms: u128, usd_per_bsv: Option<f64>) -> Option<u64> {
    let usd_per_bsv = usd_per_bsv?;
    if !usd_per_bsv.is_finite() || usd_per_bsv <= 0.0 {
        return None;
    }
    let sats = ((atoms as f64) / USDC_ATOMS_PER_USD / usd_per_bsv * 1e8).ceil();
    if !sats.is_finite() || sats <= 0.0 || sats > ((1u64 << 53) - 1) as f64 {
        return None;
    }
    Some(sats as u64)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LastCount {
    pub confirmations: u32,
    pub needed: u32,
    pub height: u64,
    pub checked_at: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoinDepositPhase {
    Unconfirmed {
        checked_at: u64,
    },
    Confirming {
        confirmations: u32,
        needed: u32,
        height: u64,
        checked_at: u64,
    },
    Movable {
        height: Option<u64>,
        checked_at: Option<u64>,
    },
    Unchecked {
        since: u64,
        last: Option<LastCount>,
    },
    Missing {
        since: u64,
    },
    Abandoned {
        since: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DepositCount {
    pub counted: u32,
    pub needed: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoinDepositCopy {
    pub status: String,
    pub source: String,
    pub estimate: Option<String>,
}

pub fn deposit_waiting(phase: CoinDepositPhase) -> bool {
    !matches!(phase, CoinDepositPhase::Movable { .. })
}

pub fn deposit_count(chain: CoinChain, phase: CoinDepositPhase) -> DepositCount {
    let depth = chain.info().confirmations;
    match phase {
        CoinDepositPhase::Confirming {
            confirmations,
            needed,
            ..
        } => DepositCount {
            counted: confirmations.min(needed),
            needed,
        },
        CoinDepositPhase::Movable { .. } => DepositCount {
            counted: depth,
            needed: depth,
        },
        CoinDepositPhase::Unchecked { last: Some(l), .. } => DepositCount {
            counted: l.confirmations.min(l.needed),
            needed: l.needed,
        },
        _ => DepositCount {
            counted: 0,
            needed: depth,
        },
    }
}

pub fn deposit_block(phase: Option<CoinDepositPhase>) -> Option<u64> {
    match phase? {
        CoinDepositPhase::Confirming { height, .. } => Some(height),
        CoinDepositPhase::Movable { height, .. } => height,
        CoinDepositPhase::Unchecked { last, .. } => last.map(|l| l.height),
        _ => None,
    }
}

fn format_block_minutes(blocks: u32, block_minutes: f64) -> String {
    let m = ((blocks as f64) * block_minutes).round().max(1.0);
    if m >= 60.0 {
        let hours_tenths = (m / 6.0).round() / 10.0;
        if (hours_tenths.fract()).abs() < f64::EPSILON {
            format!("{} h", hours_tenths as u64)
        } else {
            format!("{hours_tenths} h")
        }
    } else {
        format!("{} min", m as u64)
    }
}

fn format_block_minutes_label(block_minutes: f64) -> String {
    if (block_minutes.fract()).abs() < f64::EPSILON {
        format!("{}", block_minutes as u64)
    } else {
        format!("{block_minutes}")
    }
}

fn format_commas_u64(n: u64) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

pub fn describe_deposit(chain: CoinChain, phase: CoinDepositPhase) -> CoinDepositCopy {
    let info = chain.info();
    let label = info.label;
    let depth = info.confirmations;
    let pace = format!(
        "if blocks keep {label}'s {}-minute pace",
        format_block_minutes_label(info.block_minutes)
    );
    match phase {
        CoinDepositPhase::Unconfirmed { checked_at } => CoinDepositCopy {
            status: format!("Waiting for its first {label} block"),
            source: format!("A {label} server reports it unconfirmed · {checked_at}"),
            estimate: (depth > 1).then(|| {
                format!(
                    "About {} after its first block, {pace}",
                    format_block_minutes(depth - 1, info.block_minutes)
                )
            }),
        },
        CoinDepositPhase::Confirming {
            confirmations,
            needed,
            height,
            checked_at,
        } => {
            let remaining = needed.saturating_sub(confirmations.min(needed));
            if confirmations > 0 {
                CoinDepositCopy {
                    status: format!("{confirmations} of {needed} {label} confirmations"),
                    source: format!(
                        "Counted on this wallet's own {label} header chain · {checked_at}"
                    ),
                    estimate: Some(format!(
                        "About {} more, {pace}",
                        format_block_minutes(remaining, info.block_minutes)
                    )),
                }
            } else {
                CoinDepositCopy {
                    status: format!("In {label} block {}", format_commas_u64(height)),
                    source: format!(
                        "This wallet's header chain has not reached that block yet · {checked_at}"
                    ),
                    estimate: Some(format!(
                        "About {}, {pace}",
                        format_block_minutes(remaining, info.block_minutes)
                    )),
                }
            }
        }
        CoinDepositPhase::Movable { .. } => CoinDepositCopy {
            status: "Spendable".to_string(),
            source: format!(
                "{depth} or more confirmations on this wallet's own {label} header chain"
            ),
            estimate: None,
        },
        CoinDepositPhase::Unchecked { since, last } => CoinDepositCopy {
            status: match last {
                Some(l) => format!(
                    "Last counted {} of {} at {}",
                    l.confirmations, l.needed, l.checked_at
                ),
                None => "Not counted yet".to_string(),
            },
            source: format!("{label} could not be read since {since} · retrying"),
            estimate: None,
        },
        CoinDepositPhase::Missing { since } => CoinDepositCopy {
            status: format!("Not seen on {label} since {since}"),
            source: "No server reports this transaction now. If it was replaced, these coins never arrive.".to_string(),
            estimate: None,
        },
        CoinDepositPhase::Abandoned { since } => CoinDepositCopy {
            status: format!("Not seen on {label} since {since}"),
            source: format!("Shown as void. It counts for nothing unless the transaction reaches a {label} block."),
            estimate: None,
        },
    }
}

// ── Swaps (`unlockHold`, `swapView`, `legChains`) ───────────────────────────

pub const STEP_HOLD_MS: u64 = 10 * 60_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettleWaitKind {
    Accept,
    Presign,
    PeerFunding,
    PeerBurial,
    ChainTime,
    Locktime,
    Secret,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettleWaitState {
    pub kind: SettleWaitKind,
    pub until: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettlePhase {
    Idle,
    Locking,
    Claiming,
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettleHoldRecord {
    pub phase: SettlePhase,
    pub waiting: Option<SettleWaitState>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SignatureWait {
    pub until: Option<u64>,
}

pub fn signature_wait(r: &SettleHoldRecord) -> Option<SignatureWait> {
    if matches!(r.phase, SettlePhase::Locking | SettlePhase::Claiming) {
        return Some(SignatureWait { until: None });
    }
    let waiting = r.waiting?;
    match waiting.kind {
        SettleWaitKind::Accept
        | SettleWaitKind::Presign
        | SettleWaitKind::PeerFunding
        | SettleWaitKind::PeerBurial
        | SettleWaitKind::ChainTime => Some(SignatureWait {
            until: waiting.until,
        }),
        SettleWaitKind::Locktime | SettleWaitKind::Secret => None,
    }
}

pub fn swap_unlock_hold(records: &[SettleHoldRecord], now: u64) -> Option<u64> {
    let mut latest: Option<u64> = None;
    for r in records {
        let Some(wait) = signature_wait(r) else {
            continue;
        };
        let until = wait.until.unwrap_or(now.saturating_add(STEP_HOLD_MS));
        if until > now && latest.is_none_or(|cur| until > cur) {
            latest = Some(until);
        }
    }
    latest
}

pub fn signature_wait_text(wait: Option<SignatureWait>, now: u64) -> Option<String> {
    let wait = wait?;
    match wait.until {
        None => Some("Signing".to_string()),
        Some(until) if until > now => Some(format!("Unlocked until {until}")),
        Some(_) => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwapTone {
    Done,
    Moving,
    Returned,
    Stopped,
}

pub fn swap_tone(state: &str) -> SwapTone {
    match state {
        "success" | "swapped" => SwapTone::Done,
        "refunded" => SwapTone::Returned,
        "created" | "pay-failed" | "overdue" | "declined" | "expired" | "missed" | "unsent"
        | "refused" => SwapTone::Stopped,
        _ => SwapTone::Moving,
    }
}

/// Mirror of `htlcSpendFeeRate`: twice the hour estimate, never under 4 sat/vB.
pub fn htlc_spend_fee_rate(estimate: f64) -> u64 {
    if !estimate.is_finite() || estimate <= 0.0 {
        return 4;
    }
    ((estimate * 2.0).ceil() as u64).max(4)
}

// ── BNT amounts, asset labels & BRC-253 §9 IPT beacon phases ───────────────

pub fn format_token_amount(amt: &str, dec: u8) -> String {
    let safe_dec = if dec <= 18 { dec as usize } else { 0 };
    let digits: String = amt.chars().filter(|c| c.is_ascii_digit()).collect();
    let digits = if digits.is_empty() {
        "0".to_string()
    } else {
        digits
    };
    if safe_dec == 0 {
        let n = digits.parse::<u128>().unwrap_or(0);
        return format_commas_u128(n);
    }
    let padded = if digits.len() < safe_dec + 1 {
        format!("{}{digits}", "0".repeat(safe_dec + 1 - digits.len()))
    } else {
        digits
    };
    let split = padded.len() - safe_dec;
    let whole = &padded[..split];
    let frac = padded[split..].trim_end_matches('0');
    let whole_fmt = format_commas_u128(whole.parse::<u128>().unwrap_or(0));
    if frac.is_empty() {
        whole_fmt
    } else {
        format!("{whole_fmt}.{frac}")
    }
}

fn format_commas_u128(n: u128) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BntAssetMeta {
    pub sym: Option<String>,
    pub dec: u8,
}

#[derive(Default)]
pub struct BntAssetRegistry {
    named: HashMap<String, BntAssetMeta>,
}

impl BntAssetRegistry {
    pub fn remember(&mut self, asset_id: &str, sym: Option<&str>, dec: u8) {
        self.named.insert(
            asset_id.to_ascii_lowercase(),
            BntAssetMeta {
                sym: sym.map(ToString::to_string),
                dec,
            },
        );
    }

    pub fn amount_label(&self, asset_id: Option<&str>, amount: Option<&str>) -> String {
        let raw = amount.unwrap_or_default().trim();
        if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
            return if raw.is_empty() {
                "?".to_string()
            } else {
                raw.to_string()
            };
        }
        let known = asset_id.and_then(|id| self.named.get(&id.to_ascii_lowercase()));
        match known {
            None => format!("{raw} units"),
            Some(meta) => format!(
                "{} {}",
                format_token_amount(raw, meta.dec),
                meta.sym.as_deref().unwrap_or("units")
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IptBeaconObservation {
    pub mined_at: Option<i64>,
    pub retired: bool,
    pub released: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IptPhase {
    Unknown,
    Live,
    Ended,
    Released,
}

/// BRC-253 §9 beacon phase projection (`src/wallet/bnt/phase.ts`).
pub fn ipt_phase_of(beacons: &[IptBeaconObservation], silence: i64, tip_time: i64) -> IptPhase {
    if silence < 604_800 || tip_time < 0 || beacons.is_empty() {
        return IptPhase::Unknown;
    }
    let mut previous: Option<i64> = None;
    let mut ended = false;
    for (index, beacon) in beacons.iter().enumerate() {
        let Some(time) = beacon.mined_at else {
            if index != beacons.len() - 1 || beacon.retired || beacon.released || previous.is_none()
            {
                return IptPhase::Unknown;
            }
            return if ended || tip_time - previous.unwrap() > silence {
                IptPhase::Ended
            } else {
                IptPhase::Live
            };
        };
        if time < 0 || time > tip_time {
            return IptPhase::Unknown;
        }
        if let Some(prev) = previous {
            if time - prev > silence {
                ended = true;
            }
        }
        if beacon.retired {
            ended = true;
        }
        if beacon.released {
            return if index == beacons.len() - 1 {
                IptPhase::Released
            } else {
                IptPhase::Unknown
            };
        }
        previous = Some(time);
    }
    if ended || tip_time - previous.unwrap() > silence {
        IptPhase::Ended
    } else {
        IptPhase::Live
    }
}

// ── Legacy HandCash handle normalization (`src/wallet/import/handcashHandle.ts`) ──

pub fn normalize_handcash_handle(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let no_dollar = trimmed.strip_prefix('$').unwrap_or(trimmed);
    let lower = no_dollar.to_ascii_lowercase();
    let handle = lower.strip_suffix("@handcash.io").unwrap_or(&lower);
    let bytes = handle.as_bytes();
    if bytes.is_empty() || bytes.len() > 50 {
        return None;
    }
    if !bytes[0].is_ascii_alphanumeric() {
        return None;
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return None;
    }
    Some(handle.to_string())
}

pub fn handle_probe_paths() -> Vec<String> {
    let mut paths = Vec::with_capacity(51);
    paths.push("m".to_string());
    for root in 0..10 {
        for i in 0..5 {
            paths.push(format!("m/{root}/{i}"));
        }
    }
    paths
}

#[cfg(test)]
mod tests {
    use super::*;

    // Ported 1:1 from `src/wallet/coins/budget.test.ts`
    #[test]
    fn coins_budget_counts_usdc_and_coins_in_equal_usd_sats() {
        assert_eq!(usdc_budget_sats(5_000_000, Some(50.0)), Some(10_000_000));
        assert_eq!(usdc_budget_sats(1, Some(50.0)), Some(2));
        assert_eq!(coin_budget_sats(5_000_000, Some(100.0), Some(50.0)), Some(10_000_000));
        assert_eq!(usdc_budget_sats(5_000_000, None), None);
        assert_eq!(coin_budget_sats(5_000_000, Some(100.0), None), None);
        assert_eq!(coin_chain_of_approval_title(Some("Approve Litecoin payment")), Some(CoinChain::Ltc));
        assert_eq!(coin_reference_of(Some("  ord-123  ")), Some("ord-123".to_string()));
        assert_eq!(coin_reference_of(Some("bad\nref")), None);
    }

    // Ported 1:1 from `src/wallet/coins/depositPhase.test.ts`
    #[test]
    fn coin_deposit_phase_counts_describes_and_locates_blocks() {
        let at = 1_800_000_000_000u64;
        assert_eq!(
            deposit_count(
                CoinChain::Ltc,
                CoinDepositPhase::Confirming { confirmations: 3, needed: 6, height: 10, checked_at: at }
            ),
            DepositCount { counted: 3, needed: 6 }
        );
        assert_eq!(
            deposit_count(
                CoinChain::Ltc,
                CoinDepositPhase::Confirming { confirmations: 9, needed: 6, height: 10, checked_at: at }
            ),
            DepositCount { counted: 6, needed: 6 }
        );
        assert_eq!(
            deposit_count(CoinChain::Ltc, CoinDepositPhase::Unconfirmed { checked_at: at }),
            DepositCount { counted: 0, needed: 6 }
        );
        assert_eq!(
            deposit_count(
                CoinChain::Ltc,
                CoinDepositPhase::Unchecked {
                    since: at,
                    last: Some(LastCount { confirmations: 2, needed: 6, height: 10, checked_at: at })
                }
            ),
            DepositCount { counted: 2, needed: 6 }
        );
        assert_eq!(
            deposit_count(CoinChain::Ltc, CoinDepositPhase::Missing { since: at }),
            DepositCount { counted: 0, needed: 6 }
        );
        assert_eq!(
            deposit_count(CoinChain::Btc, CoinDepositPhase::Unconfirmed { checked_at: at }),
            DepositCount { counted: 0, needed: 3 }
        );
        assert_eq!(
            deposit_count(CoinChain::Doge, CoinDepositPhase::Movable { height: None, checked_at: None }),
            DepositCount { counted: 20, needed: 20 }
        );

        let counted = describe_deposit(
            CoinChain::Ltc,
            CoinDepositPhase::Confirming { confirmations: 3, needed: 6, height: 10, checked_at: at },
        );
        assert_eq!(counted.status, "3 of 6 Litecoin confirmations");
        assert!(counted.source.contains("own Litecoin header chain"));
        assert_eq!(
            counted.estimate.as_deref(),
            Some("About 8 min more, if blocks keep Litecoin's 2.5-minute pace")
        );

        let behind = describe_deposit(
            CoinChain::Ltc,
            CoinDepositPhase::Confirming { confirmations: 0, needed: 6, height: 3_200_000, checked_at: at },
        );
        assert_eq!(behind.status, "In Litecoin block 3,200,000");
        assert!(behind.source.contains("has not reached that block"));

        let stale = describe_deposit(
            CoinChain::Ltc,
            CoinDepositPhase::Unchecked {
                since: at,
                last: Some(LastCount { confirmations: 2, needed: 6, height: 10, checked_at: at }),
            },
        );
        assert!(stale.status.starts_with("Last counted 2 of 6"));
        assert!(stale.estimate.is_none());

        assert_eq!(
            describe_deposit(CoinChain::Doge, CoinDepositPhase::Unconfirmed { checked_at: at }).estimate.as_deref(),
            Some("About 19 min after its first block, if blocks keep Dogecoin's 1-minute pace")
        );
        assert_eq!(
            describe_deposit(CoinChain::Btc, CoinDepositPhase::Movable { height: None, checked_at: None }).source,
            "3 or more confirmations on this wallet's own Bitcoin header chain"
        );

        let gone = describe_deposit(CoinChain::Bch, CoinDepositPhase::Abandoned { since: at });
        assert!(gone.status.starts_with("Not seen on Bitcoin Cash since"));
        assert!(gone.source.contains("unless the transaction reaches a Bitcoin Cash block"));
        assert!(deposit_waiting(CoinDepositPhase::Abandoned { since: at }));
        assert!(!deposit_waiting(CoinDepositPhase::Movable { height: None, checked_at: None }));

        assert_eq!(
            deposit_block(Some(CoinDepositPhase::Confirming { confirmations: 1, needed: 6, height: 42, checked_at: at })),
            Some(42)
        );
        assert_eq!(
            deposit_block(Some(CoinDepositPhase::Unchecked {
                since: at,
                last: Some(LastCount { confirmations: 1, needed: 6, height: 41, checked_at: at })
            })),
            Some(41)
        );
        assert_eq!(deposit_block(Some(CoinDepositPhase::Unconfirmed { checked_at: at })), None);
    }

    // Ported 1:1 from `src/wallet/swap/unlockHold.test.ts` and `legChains.test.ts`
    #[test]
    fn swap_unlock_hold_signature_wait_and_htlc_fee_rate() {
        let now = 1_800_000_000_000u64;
        let a = SettleHoldRecord {
            phase: SettlePhase::Idle,
            waiting: Some(SettleWaitState { kind: SettleWaitKind::PeerFunding, until: Some(now + 3_600_000) }),
        };
        let b = SettleHoldRecord {
            phase: SettlePhase::Idle,
            waiting: Some(SettleWaitState { kind: SettleWaitKind::PeerBurial, until: Some(now + 7_200_000) }),
        };
        assert_eq!(swap_unlock_hold(&[a, b], now), Some(now + 7_200_000));

        assert_eq!(
            swap_unlock_hold(&[SettleHoldRecord {
                phase: SettlePhase::Idle,
                waiting: Some(SettleWaitState { kind: SettleWaitKind::Locktime, until: Some(now + 1000) }),
            }], now),
            None
        );
        assert_eq!(
            swap_unlock_hold(&[SettleHoldRecord {
                phase: SettlePhase::Idle,
                waiting: Some(SettleWaitState { kind: SettleWaitKind::PeerBurial, until: Some(now - 1) }),
            }], now),
            None
        );
        assert_eq!(
            swap_unlock_hold(&[SettleHoldRecord {
                phase: SettlePhase::Idle,
                waiting: Some(SettleWaitState { kind: SettleWaitKind::Secret, until: Some(now + 1000) }),
            }], now),
            None
        );
        assert_eq!(swap_unlock_hold(&[], now), None);
        assert_eq!(
            swap_unlock_hold(&[SettleHoldRecord { phase: SettlePhase::Claiming, waiting: None }], now),
            Some(now + STEP_HOLD_MS)
        );

        assert_eq!(
            signature_wait(&SettleHoldRecord { phase: SettlePhase::Locking, waiting: None }),
            Some(SignatureWait { until: None })
        );
        assert!(signature_wait_text(Some(SignatureWait { until: Some(now + 60_000) }), now)
            .unwrap()
            .starts_with("Unlocked until "));
        assert_eq!(signature_wait_text(Some(SignatureWait { until: None }), now).as_deref(), Some("Signing"));
        assert_eq!(signature_wait_text(Some(SignatureWait { until: Some(now - 1) }), now), None);
        assert_eq!(signature_wait_text(None, now), None);

        assert_eq!(swap_tone("swapped"), SwapTone::Done);
        assert_eq!(swap_tone("refunded"), SwapTone::Returned);
        assert_eq!(swap_tone("expired"), SwapTone::Stopped);
        assert_eq!(swap_tone("locking"), SwapTone::Moving);

        assert_eq!(htlc_spend_fee_rate(1.0), 4);
        assert_eq!(htlc_spend_fee_rate(3.0), 6);
        assert_eq!(htlc_spend_fee_rate(1000.0), 2000);
        assert_eq!(htlc_spend_fee_rate(f64::NAN), 4);
    }

    // Ported 1:1 from `src/wallet/bnt/assetLabel.test.ts`
    #[test]
    fn bnt_asset_label_formats_known_and_unread_assets() {
        let mut reg = BntAssetRegistry::default();
        let aa = "AA".repeat(20);
        let aa_lower = "aa".repeat(20);
        let bb = "bb".repeat(20);
        reg.remember(&aa, Some("wLTC"), 8);
        assert_eq!(reg.amount_label(Some(&aa_lower), Some("100000")), "0.001 wLTC");
        assert_eq!(reg.amount_label(Some(&bb), Some("100000")), "100000 units");
    }

    // Ported 1:1 from `src/wallet/bnt/phase.test.ts`
    #[test]
    fn brc253_ipt_beacon_phase_projection() {
        let silence = 604_800i64;
        let obs = |mined_at, retired, released| IptBeaconObservation {
            mined_at,
            retired,
            released,
        };
        assert_eq!(ipt_phase_of(&[obs(Some(100), false, false)], silence, 100 + silence), IptPhase::Live);
        assert_eq!(ipt_phase_of(&[obs(Some(100), false, false)], silence, 101 + silence), IptPhase::Ended);
        assert_eq!(
            ipt_phase_of(&[obs(Some(100), false, false), obs(Some(101 + silence), false, false), obs(Some(102 + silence), false, false)], silence, 102 + silence),
            IptPhase::Ended
        );
        assert_eq!(
            ipt_phase_of(&[obs(Some(100), false, false), obs(None, false, false)], silence, 101 + silence),
            IptPhase::Ended
        );
        assert_eq!(
            ipt_phase_of(&[obs(Some(100), false, false), obs(None, false, false)], silence, 101),
            IptPhase::Live
        );
        assert_eq!(ipt_phase_of(&[obs(Some(100), true, false)], silence, 100), IptPhase::Ended);
        assert_eq!(
            ipt_phase_of(&[obs(Some(100), false, false), obs(Some(101), false, true)], silence, 101),
            IptPhase::Released
        );
        assert_eq!(
            ipt_phase_of(&[obs(Some(100), false, false), obs(None, false, true)], silence, 101),
            IptPhase::Unknown
        );
        assert_eq!(ipt_phase_of(&[], silence, 100), IptPhase::Unknown);
        assert_eq!(ipt_phase_of(&[obs(None, false, false)], silence, 100), IptPhase::Unknown);
        assert_eq!(ipt_phase_of(&[obs(Some(101), false, false)], silence, 100), IptPhase::Unknown);
        assert_eq!(ipt_phase_of(&[obs(Some(100), false, false)], silence - 1, 100), IptPhase::Unknown);
        assert_eq!(
            ipt_phase_of(&[obs(Some(100), false, true), obs(Some(101), false, false)], silence, 101),
            IptPhase::Unknown
        );
    }

    // Ported 1:1 from `src/wallet/import/handcashHandle.test.ts`
    #[test]
    fn handcash_handle_normalization_and_probe_paths() {
        assert_eq!(normalize_handcash_handle("$Alice").as_deref(), Some("alice"));
        assert_eq!(normalize_handcash_handle("bob@handcash.io").as_deref(), Some("bob"));
        assert_eq!(normalize_handcash_handle("has space"), None);
        assert_eq!(normalize_handcash_handle(""), None);
        let paths = handle_probe_paths();
        assert_eq!(paths.len(), 51);
        assert_eq!(paths[0], "m");
        assert_eq!(paths[1], "m/0/0");
        assert_eq!(paths[50], "m/9/4");
    }
}
