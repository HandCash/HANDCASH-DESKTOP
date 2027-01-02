// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! PoW-verified Bitcoin block header fetcher with cross-source header agreement,
//! `BSV_POW_LIMIT` + timestamp + checkpoint verification, and per-host rate limiting.

use crate::rate_limit::HostRateLimiter;
use handcash_bitcoin::header::{
    checkpoints_for_network, verify_checkpoint_consistency, BlockHeader, HeaderChain, Network,
};
use reqwest::Client;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::time::Duration;

const ARCADE_V2_MAIN: &str = "https://arcade-v2-us-1.bsvblockchain.tech";
const ARCADE_V2_TEST: &str = "https://arcade-v2-testnet-us-1.bsvblockchain.tech";
const ARCADE_V2_MAIN_HOST: &str = "arcade-v2-us-1.bsvblockchain.tech";
const ARCADE_V2_TEST_HOST: &str = "arcade-v2-testnet-us-1.bsvblockchain.tech";

/// Minimum number of independent providers that must agree on an unanchored header.
pub const DEFAULT_HEADER_QUORUM: usize = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeaderQuorumError {
    NoValidSources,
    InsufficientQuorum {
        agreed: usize,
        required: usize,
    },
    ConflictingSources {
        height: u64,
        first_source: String,
        second_source: String,
    },
}

impl fmt::Display for HeaderQuorumError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoValidSources => write!(f, "no provider returned a valid PoW header"),
            Self::InsufficientQuorum { agreed, required } => write!(
                f,
                "header quorum not met ({agreed} agreeing source(s), need {required})"
            ),
            Self::ConflictingSources {
                height,
                first_source,
                second_source,
            } => write!(
                f,
                "conflicting headers at height {height} between {first_source} and {second_source}"
            ),
        }
    }
}

impl std::error::Error for HeaderQuorumError {}

#[derive(Clone)]
pub struct HeaderFetcher {
    client: Client,
    limiter: HostRateLimiter,
    testnet: bool,
}

impl HeaderFetcher {
    pub fn new(client: Client, limiter: HostRateLimiter, testnet: bool) -> Self {
        Self {
            client,
            limiter,
            testnet,
        }
    }

    pub fn is_testnet(&self) -> bool {
        self.testnet
    }

    pub fn network(&self) -> Network {
        if self.testnet {
            Network::Testnet
        } else {
            Network::Mainnet
        }
    }

    fn arcade_base(&self) -> &'static str {
        if self.testnet {
            ARCADE_V2_TEST
        } else {
            ARCADE_V2_MAIN
        }
    }

    fn arcade_host(&self) -> &'static str {
        if self.testnet {
            ARCADE_V2_TEST_HOST
        } else {
            ARCADE_V2_MAIN_HOST
        }
    }

    /// Fetch and cross-source verify the current chain tip header.
    /// Requires `BSV_POW_LIMIT`, timestamp bounds, checkpoint consistency, and multi-source
    /// agreement (failing closed on any conflicting header at the same height or broken fork link).
    pub async fn fetch_tip_header(&self) -> Option<BlockHeader> {
        self.fetch_tip_header_quorum().await.ok()
    }

    pub async fn fetch_tip_header_quorum(&self) -> Result<BlockHeader, HeaderQuorumError> {
        let net = self.network();
        let arcade_url = format!("{}/chaintracks/v2/tip", self.arcade_base());
        let woc_chain = if self.testnet { "test" } else { "main" };
        let woc_url = format!("https://api.whatsonchain.com/v1/bsv/{woc_chain}/block/headers");

        let arcade_fut = self.fetch_json(self.arcade_host(), &arcade_url);
        let bitails_fut = async {
            if self.testnet {
                None
            } else {
                self.fetch_json("api.bitails.io", "https://api.bitails.io/block/latest")
                    .await
            }
        };
        let woc_fut = self.fetch_json("api.whatsonchain.com", &woc_url);

        let (arcade_val, bitails_val, woc_val) = tokio::join!(arcade_fut, bitails_fut, woc_fut);

        let mut candidates: Vec<(&'static str, BlockHeader)> = Vec::new();
        if let Some(val) = arcade_val {
            if let Some(h) = parse_and_verify_header_for_network(&val, None, net) {
                candidates.push(("arcade", h));
            }
        }
        if let Some(val) = bitails_val {
            if let Some(h) = parse_and_verify_header_for_network(&val, None, net) {
                candidates.push(("bitails", h));
            }
        }
        if let Some(val) = woc_val {
            let latest = val.as_array().and_then(|arr| arr.first()).unwrap_or(&val);
            if let Some(h) = parse_and_verify_header_for_network(latest, None, net) {
                candidates.push(("whatsonchain", h));
            }
        }

        select_agreed_tip(&candidates, net, DEFAULT_HEADER_QUORUM)
    }

    /// Fetch and cross-source verify the block header at `height`.
    /// Hardcoded checkpoints are returned immediately without trusting any external provider.
    /// All other heights require `BSV_POW_LIMIT`, timestamp bounds, and cross-source agreement
    /// (failing closed on any hash/merkle-root conflict).
    pub async fn fetch_header_at_height(&self, height: u64) -> Option<BlockHeader> {
        self.fetch_header_at_height_quorum(height).await.ok()
    }

    pub async fn fetch_header_at_height_quorum(
        &self,
        height: u64,
    ) -> Result<BlockHeader, HeaderQuorumError> {
        let net = self.network();
        for cp in checkpoints_for_network(net) {
            if cp.height == height {
                return Ok(cp);
            }
        }

        let mut candidates: Vec<(&'static str, BlockHeader)> = Vec::new();

        let arcade_url = format!(
            "{}/chaintracks/v2/header/height/{height}",
            self.arcade_base()
        );
        let woc_chain = if self.testnet { "test" } else { "main" };
        let woc_url = format!("https://api.whatsonchain.com/v1/bsv/{woc_chain}/block/{height}/header");

        let arcade_fut = self.fetch_json(self.arcade_host(), &arcade_url);
        let bitails_fut = async {
            if self.testnet {
                None
            } else {
                let bitails_url = format!("https://api.bitails.io/block/height/{height}");
                self.fetch_json("api.bitails.io", &bitails_url).await
            }
        };
        let woc_fut = self.fetch_json("api.whatsonchain.com", &woc_url);

        let (arcade_val, bitails_val, woc_val) = tokio::join!(arcade_fut, bitails_fut, woc_fut);

        if let Some(val) = arcade_val {
            if let Some(h) = parse_and_verify_header_for_network(&val, Some(height), net) {
                candidates.push(("arcade", h));
            }
        }
        if let Some(val) = bitails_val {
            if let Some(h) = parse_and_verify_header_for_network(&val, Some(height), net) {
                candidates.push(("bitails", h));
            }
        }
        if let Some(val) = woc_val {
            if let Some(h) = parse_and_verify_header_for_network(&val, Some(height), net) {
                candidates.push(("whatsonchain", h));
            }
        }

        select_agreed_header(&candidates, net, DEFAULT_HEADER_QUORUM)
    }

    /// Extend an anchored [`HeaderChain`] step-by-step up to `target_height` (bounded by `max_steps`),
    /// verifying every intermediate header's PoW, `previous_hash` link, and cross-source agreement.
    pub async fn sync_header_chain_to(
        &self,
        chain: &mut HeaderChain,
        target_height: u64,
        max_steps: usize,
    ) -> Option<BlockHeader> {
        if let Some(existing) = chain.get_header(target_height) {
            return Some(existing.clone());
        }
        let tip_h = chain.tip().height;
        if target_height > tip_h {
            if (target_height - tip_h) as usize > max_steps {
                return None;
            }
            for h in (tip_h + 1)..=target_height {
                let hdr = self.fetch_header_at_height(h).await?;
                chain
                    .append_header(hdr, handcash_bitcoin::current_unix_secs())
                    .ok()?;
            }
            return chain.get_header(target_height).cloned();
        }
        let low_h = chain.lowest_height();
        if target_height < low_h {
            if (low_h - target_height) as usize > max_steps {
                return None;
            }
            for h in (target_height..low_h).rev() {
                let hdr = self.fetch_header_at_height(h).await?;
                chain.link_below_checkpoint(hdr).ok()?;
            }
            return chain.get_header(target_height).cloned();
        }
        chain.get_header(target_height).cloned()
    }

    async fn fetch_json(&self, host: &str, url: &str) -> Option<Value> {
        let _permit = self.limiter.acquire(host, Duration::from_secs(6)).await.ok()?;
        let resp = self
            .client
            .get(url)
            .header("Accept", "application/json")
            .send()
            .await
            .ok()?;
        if resp.status().as_u16() == 429 || resp.status().is_server_error() {
            self.limiter.note_rate_limited(host, None).await;
            return None;
        }
        if !resp.status().is_success() {
            return None;
        }
        self.limiter.note_success(host).await;
        resp.json::<Value>().await.ok()
    }
}

/// Enforce cross-source agreement for a single target height.
/// Every candidate must pass `self_proving()` (`BSV_POW_LIMIT` + timestamp bounds) and
/// hardcoded checkpoint consistency. Any disagreement on `height`, `hash`, or `merkle_root`
/// between two valid sources fails closed immediately.
pub fn select_agreed_header(
    candidates: &[(&str, BlockHeader)],
    network: Network,
    min_quorum: usize,
) -> Result<BlockHeader, HeaderQuorumError> {
    let required = min_quorum.max(1);
    let mut agreed: Option<(&str, BlockHeader)> = None;
    let mut agreeing_sources: HashSet<&str> = HashSet::new();

    for (source, hdr) in candidates {
        if !hdr.self_proving() || verify_checkpoint_consistency(hdr, network).is_err() {
            continue;
        }
        if let Some((first_src, ref first_hdr)) = agreed {
            if first_hdr.height != hdr.height
                || !first_hdr.hash.eq_ignore_ascii_case(&hdr.hash)
                || !first_hdr.merkle_root.eq_ignore_ascii_case(&hdr.merkle_root)
            {
                return Err(HeaderQuorumError::ConflictingSources {
                    height: first_hdr.height,
                    first_source: first_src.to_string(),
                    second_source: (*source).to_string(),
                });
            }
            agreeing_sources.insert(*source);
        } else {
            agreeing_sources.insert(*source);
            agreed = Some((*source, hdr.clone()));
        }
    }

    match agreed {
        None => Err(HeaderQuorumError::NoValidSources),
        Some((_, hdr)) if agreeing_sources.len() >= required => Ok(hdr),
        Some(_) => Err(HeaderQuorumError::InsufficientQuorum {
            agreed: agreeing_sources.len(),
            required,
        }),
    }
}

/// Enforce cross-source agreement for chain-tip queries where providers may differ by 1 block.
/// - Any two sources reporting the SAME height with different `hash` or `merkle_root` fail closed.
/// - Any two adjacent heights (`h` and `h + 1`) whose `previous_hash != hash` fail closed.
/// - Adjacent linking headers (`h + 1` linking directly onto `h`) count as cross-source agreement
///   on the higher tip.
pub fn select_agreed_tip(
    candidates: &[(&str, BlockHeader)],
    network: Network,
    min_quorum: usize,
) -> Result<BlockHeader, HeaderQuorumError> {
    let required = min_quorum.max(1);
    let mut by_height: HashMap<u64, (&str, BlockHeader, HashSet<&str>)> = HashMap::new();

    for (source, hdr) in candidates {
        if !hdr.self_proving() || verify_checkpoint_consistency(hdr, network).is_err() {
            continue;
        }
        if let Some((first_src, first_hdr, sources)) = by_height.get_mut(&hdr.height) {
            if !first_hdr.hash.eq_ignore_ascii_case(&hdr.hash)
                || !first_hdr.merkle_root.eq_ignore_ascii_case(&hdr.merkle_root)
            {
                return Err(HeaderQuorumError::ConflictingSources {
                    height: hdr.height,
                    first_source: (*first_src).to_string(),
                    second_source: (*source).to_string(),
                });
            }
            sources.insert(*source);
        } else {
            let mut set = HashSet::new();
            set.insert(*source);
            by_height.insert(hdr.height, (*source, hdr.clone(), set));
        }
    }

    if by_height.is_empty() {
        return Err(HeaderQuorumError::NoValidSources);
    }

    let mut heights: Vec<u64> = by_height.keys().copied().collect();
    heights.sort_unstable();

    // Check adjacent heights for fork conflicts.
    for pair in heights.windows(2) {
        let (h_lo, h_hi) = (pair[0], pair[1]);
        if h_hi == h_lo + 1 {
            let (src_lo, hdr_lo, _) = &by_height[&h_lo];
            let (src_hi, hdr_hi, _) = &by_height[&h_hi];
            if !hdr_hi.previous_hash.eq_ignore_ascii_case(&hdr_lo.hash) {
                return Err(HeaderQuorumError::ConflictingSources {
                    height: h_hi,
                    first_source: (*src_lo).to_string(),
                    second_source: (*src_hi).to_string(),
                });
            }
        }
    }

    // Choose the highest tip whose contiguous supporting sources meet `required`.
    let mut best_agreed = 0usize;
    for &h in heights.iter().rev() {
        let mut supporting: HashSet<&str> = by_height[&h].2.clone();
        let mut cur_h = h;
        while let Some(prev_h) = cur_h.checked_sub(1) {
            let Some((_, prev_hdr, prev_sources)) = by_height.get(&prev_h) else {
                break;
            };
            let cur_hdr = &by_height[&cur_h].1;
            if !cur_hdr.previous_hash.eq_ignore_ascii_case(&prev_hdr.hash) {
                break;
            }
            supporting.extend(prev_sources.iter().copied());
            cur_h = prev_h;
        }
        if supporting.len() >= required {
            return Ok(by_height[&h].1.clone());
        }
        best_agreed = best_agreed.max(supporting.len());
    }

    Err(HeaderQuorumError::InsufficientQuorum {
        agreed: best_agreed,
        required,
    })
}

pub fn parse_and_verify_header(body: &Value, expected_height: Option<u64>) -> Option<BlockHeader> {
    parse_header_inner(body, expected_height, None)
}

pub fn parse_and_verify_header_for_network(
    body: &Value,
    expected_height: Option<u64>,
    network: Network,
) -> Option<BlockHeader> {
    parse_header_inner(body, expected_height, Some(network))
}

fn parse_header_inner(
    body: &Value,
    expected_height: Option<u64>,
    network: Option<Network>,
) -> Option<BlockHeader> {
    // Some endpoints wrap the header inside `{ "value": { ... } }` or `{ "header": { ... } }`.
    let obj = body
        .get("header")
        .or_else(|| body.get("value"))
        .unwrap_or(body);
    let height = obj.get("height").and_then(|v| v.as_u64())?;
    if let Some(exp) = expected_height {
        if height != exp {
            return None;
        }
    }
    let hash = hex32(obj, &["hash"])?;
    let previous_hash = hex32(
        obj,
        &["previousblockhash", "previousBlockHash", "previousHash"],
    )?;
    let merkle_root = hex32(obj, &["merkleroot", "merkleRoot"])?;
    let version = u32::try_from(obj.get("version").and_then(|v| v.as_u64())?).ok()?;
    let time = u32::try_from(obj.get("time").and_then(|v| v.as_u64())?).ok()?;
    let nonce = u32::try_from(obj.get("nonce").and_then(|v| v.as_u64())?).ok()?;
    let bits = parse_bits(obj.get("bits")?)?;

    let header = BlockHeader {
        height,
        hash,
        version,
        previous_hash,
        merkle_root,
        time,
        bits,
        nonce,
    };
    if !header.self_proving() {
        return None;
    }
    if let Some(net) = network {
        if verify_checkpoint_consistency(&header, net).is_err() {
            return None;
        }
    }
    Some(header)
}

fn hex32(obj: &Value, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(s) = obj.get(*k).and_then(|v| v.as_str()) {
            let t = s.trim();
            if t.len() == 64 && t.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Some(t.to_ascii_lowercase());
            }
        }
    }
    None
}

fn parse_bits(val: &Value) -> Option<u32> {
    if let Some(n) = val.as_u64() {
        return u32::try_from(n).ok();
    }
    if let Some(s) = val.as_str() {
        return u32::from_str_radix(s.trim(), 16).ok();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use handcash_bitcoin::header::{genesis_header, mainnet_checkpoint};
    use serde_json::json;

    #[test]
    fn accepts_genesis_header_json_and_rejects_forged_pow() {
        let valid = json!({
            "height": 0,
            "hash": "000000000019d6689c085ae165831e934ff763ae46a2a6c172b3f1b60a8ce26f",
            "version": 1,
            "previousblockhash": "00".repeat(32),
            "merkleroot": "4a5e1e4baab89f3a32518a88c31bc87f618f76673e2cc77ab2127b7afdeda33b",
            "time": 1231006505,
            "bits": "1d00ffff",
            "nonce": 2083236893u64
        });
        assert!(parse_and_verify_header(&valid, Some(0)).is_some());

        let mut forged = valid.clone();
        forged["nonce"] = json!(1);
        assert!(parse_and_verify_header(&forged, Some(0)).is_none());

        // Rejects height mismatch
        assert!(parse_and_verify_header(&valid, Some(1)).is_none());

        // Accepts wrapped `{ header: ... }` and `{ value: ... }` payloads + numeric bits
        let wrapped_header = json!({ "header": valid });
        assert!(parse_and_verify_header(&wrapped_header, Some(0)).is_some());

        let mut numeric_bits = valid.clone();
        numeric_bits["bits"] = json!(0x1d00ffffu64);
        let wrapped_value = json!({ "value": numeric_bits });
        assert!(parse_and_verify_header(&wrapped_value, Some(0)).is_some());

        // Rejects malformed 32-byte hex fields
        let mut bad_hex = valid;
        bad_hex["merkleroot"] = json!("not-a-hash");
        assert!(parse_and_verify_header(&bad_hex, Some(0)).is_none());
    }

    #[test]
    fn cross_source_quorum_accepts_agreement_and_fails_closed_on_conflict_or_single_source() {
        let cp = mainnet_checkpoint();
        let genesis = genesis_header(Network::Mainnet);

        // 2 agreeing independent sources -> Ok.
        let agreed = select_agreed_header(
            &[("arcade", cp.clone()), ("bitails", cp.clone())],
            Network::Mainnet,
            2,
        )
        .unwrap();
        assert_eq!(agreed.hash, cp.hash);

        // Single source (or same source repeated twice) fails quorum = 2.
        assert!(matches!(
            select_agreed_header(&[("arcade", cp.clone())], Network::Mainnet, 2),
            Err(HeaderQuorumError::InsufficientQuorum { agreed: 1, required: 2 })
        ));
        assert!(matches!(
            select_agreed_header(
                &[("arcade", cp.clone()), ("arcade", cp.clone())],
                Network::Mainnet,
                2
            ),
            Err(HeaderQuorumError::InsufficientQuorum { agreed: 1, required: 2 })
        ));

        // Two valid PoW headers disagreeing at the same height MUST fail closed!
        let mut fake_same_height = genesis.clone();
        fake_same_height.height = cp.height; // Different hash at height 961_050 (also fails checkpoint).
        // Use a non-checkpoint height so both pass self_proving() & checkpoint check, then conflict.
        let mut h_a = cp.clone();
        h_a.height = 961_051;
        let mut h_b = genesis.clone();
        h_b.height = 961_051;
        assert!(matches!(
            select_agreed_header(&[("arcade", h_a.clone()), ("bitails", h_b.clone())], Network::Mainnet, 2),
            Err(HeaderQuorumError::ConflictingSources { height: 961_051, .. })
        ));

        // Tip quorum also fails closed on conflicting hashes at the same height.
        assert!(matches!(
            select_agreed_tip(&[("arcade", h_a), ("bitails", h_b)], Network::Mainnet, 2),
            Err(HeaderQuorumError::ConflictingSources { height: 961_051, .. })
        ));

        // Checkpoint mismatch is rejected by parse_and_verify_header_for_network.
        let wrong_genesis_at_0 = json!({
            "height": 0,
            "hash": cp.hash,
            "version": cp.version,
            "previousblockhash": cp.previous_hash,
            "merkleroot": cp.merkle_root,
            "time": cp.time,
            "bits": format!("{:08x}", cp.bits),
            "nonce": cp.nonce
        });
        assert!(parse_and_verify_header_for_network(&wrong_genesis_at_0, Some(0), Network::Mainnet).is_none());
    }
}
