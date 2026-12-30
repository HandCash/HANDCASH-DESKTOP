// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Bitcoin 80-byte block header serialization, Proof-of-Work verification against
//! `BSV_POW_LIMIT`, hardcoded mainnet/testnet checkpoints, 256-bit cumulative chainwork,
//! and anchored `HeaderChain` fork/reorg selection.

use crate::{reverse_32, BitcoinError};
use handcash_primitives::encoding::{decode_hex, double_sha256, encode_hex};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
#[cfg(not(target_arch = "wasm32"))]
use std::time::{SystemTime, UNIX_EPOCH};

/// Bitcoin/BSV network selection for checkpoints and PoW limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Network {
    Mainnet,
    Testnet,
}

/// Standard Bitcoin/BSV PoW limit (`(1 << 224) - 1`, 32 leading zero bits / compact `0x1d00ffff` ceiling).
pub const BSV_POW_LIMIT_BE: [u8; 32] = [
    0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
];

/// Maximum allowed block header timestamp skew ahead of local wall clock (2 hours).
pub const BSV_MAX_FUTURE_SECS: u64 = 2 * 60 * 60;
/// Earliest valid Bitcoin/BSV block timestamp (mainnet genesis: 2009-01-03 18:15:05 UTC).
pub const BSV_GENESIS_TIME_MAINNET: u32 = 1_231_006_505;
/// Testnet3 genesis timestamp (2011-02-02 23:16:42 UTC).
pub const BSV_GENESIS_TIME_TESTNET: u32 = 1_296_688_602;
/// Maximum reorg depth accepted when evaluating competing branches.
pub const BSV_MAX_REORG: u64 = 100;
/// Maximum downward hash-committed headers accepted below a checkpoint.
pub const BSV_MAX_BACK_LINK: u64 = 4_032;
/// Number of preceding blocks used for Bitcoin Median-Time-Past (MTP).
const MTP_WINDOW: usize = 11;

const U256_ONE: [u8; 32] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
];

/// 256-bit unsigned big-endian cumulative proof-of-work (`sum(floor(2^256 / (target + 1)))`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
pub struct ChainWork(pub [u8; 32]);

impl ChainWork {
    pub const ZERO: Self = Self([0u8; 32]);

    pub fn saturating_add(self, rhs: Self) -> Self {
        let (sum, overflow) = u256_add(self.0, rhs.0);
        if overflow {
            Self([0xffu8; 32])
        } else {
            Self(sum)
        }
    }

    pub fn to_hex(self) -> String {
        encode_hex(&self.0)
    }
}

fn u256_add(a: [u8; 32], b: [u8; 32]) -> ([u8; 32], bool) {
    let mut out = [0u8; 32];
    let mut carry = 0u16;
    for i in (0..32).rev() {
        let sum = (a[i] as u16) + (b[i] as u16) + carry;
        out[i] = (sum & 0xff) as u8;
        carry = sum >> 8;
    }
    (out, carry != 0)
}

fn u256_sub(a: [u8; 32], b: [u8; 32]) -> [u8; 32] {
    let mut out = [0u8; 32];
    let mut borrow = 0i16;
    for i in (0..32).rev() {
        let diff = (a[i] as i16) - (b[i] as i16) - borrow;
        if diff < 0 {
            out[i] = (diff + 256) as u8;
            borrow = 1;
        } else {
            out[i] = diff as u8;
            borrow = 0;
        }
    }
    out
}

fn u256_not(a: [u8; 32]) -> [u8; 32] {
    let mut out = [0u8; 32];
    for i in 0..32 {
        out[i] = !a[i];
    }
    out
}

fn u256_shl1(a: [u8; 32], carry_in: u8) -> [u8; 32] {
    let mut out = [0u8; 32];
    let mut carry = carry_in & 1;
    for i in (0..32).rev() {
        let next_carry = (a[i] >> 7) & 1;
        out[i] = (a[i] << 1) | carry;
        carry = next_carry;
    }
    out
}

fn u256_div(num: [u8; 32], den: [u8; 32]) -> [u8; 32] {
    if den == [0u8; 32] {
        return [0u8; 32];
    }
    let mut q = [0u8; 32];
    let mut r = [0u8; 32];
    for byte_idx in 0..32 {
        for bit_idx in (0..8).rev() {
            let bit = (num[byte_idx] >> bit_idx) & 1;
            r = u256_shl1(r, bit);
            if r >= den {
                r = u256_sub(r, den);
                q[byte_idx] |= 1u8 << bit_idx;
            }
        }
    }
    q
}

/// Compute expected hashes (`floor(2^256 / (target + 1))`) for compact `bits`.
/// Returns `ChainWork::ZERO` for malformed compact targets.
pub fn header_work(bits: u32) -> ChainWork {
    let Some(target) = target_from_bits(bits) else {
        return ChainWork::ZERO;
    };
    // floor(2^256 / (T + 1)) == floor((2^256 - 1 - T) / (T + 1)) + 1 for T >= 1.
    let (den, overflow) = u256_add(target, U256_ONE);
    if overflow {
        return ChainWork(U256_ONE);
    }
    let q = u256_div(u256_not(target), den);
    ChainWork(u256_add(q, U256_ONE).0)
}

/// Current Unix timestamp in seconds (if system clock is post-epoch).
#[cfg(not(target_arch = "wasm32"))]
pub fn current_unix_secs() -> Option<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

/// `SystemTime::now()` is unavailable on `wasm32-unknown-unknown`; callers pass explicit timestamps.
#[cfg(target_arch = "wasm32")]
pub fn current_unix_secs() -> Option<u64> {
    None
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockHeader {
    pub height: u64,
    pub hash: String,
    pub version: u32,
    pub previous_hash: String,
    pub merkle_root: String,
    pub time: u32,
    pub bits: u32,
    pub nonce: u32,
}

impl BlockHeader {
    /// Serialize the canonical 80-byte Bitcoin block header.
    pub fn serialize_80(&self) -> Result<[u8; 80], BitcoinError> {
        let prev = decode_hex(&self.previous_hash)
            .map_err(|e| BitcoinError::InvalidHeader(e.to_string()))?;
        let root = decode_hex(&self.merkle_root)
            .map_err(|e| BitcoinError::InvalidHeader(e.to_string()))?;
        if prev.len() != 32 || root.len() != 32 {
            return Err(BitcoinError::InvalidHeader(
                "previous_hash and merkle_root must be 32 bytes".into(),
            ));
        }
        let mut prev32 = [0u8; 32];
        prev32.copy_from_slice(&prev);
        let mut root32 = [0u8; 32];
        root32.copy_from_slice(&root);

        let mut out = [0u8; 80];
        out[0..4].copy_from_slice(&self.version.to_le_bytes());
        out[4..36].copy_from_slice(&reverse_32(prev32));
        out[36..68].copy_from_slice(&reverse_32(root32));
        out[68..72].copy_from_slice(&self.time.to_le_bytes());
        out[72..76].copy_from_slice(&self.bits.to_le_bytes());
        out[76..80].copy_from_slice(&self.nonce.to_le_bytes());
        Ok(out)
    }

    /// Compute the big-endian display block hash from the 80 header bytes.
    pub fn computed_hash(&self) -> Result<String, BitcoinError> {
        let bytes = self.serialize_80()?;
        Ok(encode_hex(&reverse_32(double_sha256(&bytes))))
    }

    /// Verify 80-byte hash match, compact target decoding, `pow_limit_be` ceiling,
    /// `hash <= target`, and timestamp bounds (post-genesis & <= `now + 2h`).
    pub fn verify_pow(
        &self,
        pow_limit_be: &[u8; 32],
        now_secs: Option<u64>,
    ) -> Result<(), BitcoinError> {
        let bytes = self.serialize_80()?;
        let hash_be = reverse_32(double_sha256(&bytes));
        let advertised = self.hash.trim().to_ascii_lowercase();
        if encode_hex(&hash_be) != advertised {
            return Err(BitcoinError::InvalidHeader("header hash mismatch".into()));
        }
        let target_be = target_from_bits(self.bits).ok_or_else(|| {
            BitcoinError::InvalidHeader(format!("invalid compact bits 0x{:08x}", self.bits))
        })?;
        if target_be > *pow_limit_be {
            return Err(BitcoinError::InvalidHeader(format!(
                "target 0x{:08x} exceeds PoW limit",
                self.bits
            )));
        }
        if hash_be > target_be {
            return Err(BitcoinError::InvalidHeader(
                "block hash does not meet compact PoW target".into(),
            ));
        }
        if self.time < BSV_GENESIS_TIME_MAINNET {
            return Err(BitcoinError::InvalidHeader(format!(
                "block timestamp {} predates Bitcoin genesis",
                self.time
            )));
        }
        if let Some(now) = now_secs {
            if (self.time as u64) > now.saturating_add(BSV_MAX_FUTURE_SECS) {
                return Err(BitcoinError::InvalidHeader(format!(
                    "block timestamp {} exceeds max future skew",
                    self.time
                )));
            }
        }
        Ok(())
    }

    /// Expected proof-of-work contributed by this header.
    pub fn work(&self) -> ChainWork {
        header_work(self.bits)
    }

    /// True iff 80-byte hash matches `self.hash`, compact target satisfies `BSV_POW_LIMIT_BE`,
    /// `hash <= target(bits)`, and timestamp is within valid bounds.
    ///
    /// Note: necessary but NOT sufficient for canonical chain membership; canonical
    /// verification requires `HeaderChain` linkage to hardcoded checkpoints.
    pub fn self_proving(&self) -> bool {
        self.verify_pow(&BSV_POW_LIMIT_BE, current_unix_secs())
            .is_ok()
    }
}

/// Hardcoded Bitcoin/BSV genesis block header for `network`.
pub fn genesis_header(network: Network) -> BlockHeader {
    match network {
        Network::Mainnet => BlockHeader {
            height: 0,
            hash: "000000000019d6689c085ae165831e934ff763ae46a2a6c172b3f1b60a8ce26f".into(),
            version: 1,
            previous_hash: "00".repeat(32),
            merkle_root: "4a5e1e4baab89f3a32518a88c31bc87f618f76673e2cc77ab2127b7afdeda33b".into(),
            time: BSV_GENESIS_TIME_MAINNET,
            bits: 0x1d00_ffff,
            nonce: 2_083_236_893,
        },
        Network::Testnet => BlockHeader {
            height: 0,
            hash: "000000000933ea01ad0ee984209779baaec3ced90fa3f408719526f8d77f4943".into(),
            version: 1,
            previous_hash: "00".repeat(32),
            merkle_root: "4a5e1e4baab89f3a32518a88c31bc87f618f76673e2cc77ab2127b7afdeda33b".into(),
            time: BSV_GENESIS_TIME_TESTNET,
            bits: 0x1d00_ffff,
            nonce: 414_098_458,
        },
    }
}

/// Verified BSV mainnet checkpoint (block 961,050; matches `src/wallet/bsvHeaderChain.ts`).
pub fn mainnet_checkpoint() -> BlockHeader {
    BlockHeader {
        height: 961_050,
        hash: "00000000000000000e2e62982f87d12ca324601202d2756e647ed563814bc1d5".into(),
        version: 570_425_344,
        previous_hash: "0000000000000000294da54b46a24f633c993c08c4d39f2ee77e8a79f9372928".into(),
        merkle_root: "9eeba4783ae30192259095ce3f7d80838ef776687e40057aaa2f184fd8b116cb".into(),
        time: 1_785_984_619,
        bits: 0x182a_891d,
        nonce: 2_362_473_015,
    }
}

/// Verified BSV testnet checkpoint (anchored at testnet3 genesis).
pub fn testnet_checkpoint() -> BlockHeader {
    genesis_header(Network::Testnet)
}

/// All hardcoded immutable checkpoints for `network` (genesis + recent checkpoint).
pub fn checkpoints_for_network(network: Network) -> Vec<BlockHeader> {
    match network {
        Network::Mainnet => vec![genesis_header(Network::Mainnet), mainnet_checkpoint()],
        Network::Testnet => vec![genesis_header(Network::Testnet)],
    }
}

/// Verify that if `header.height` matches a hardcoded checkpoint for `network`,
/// its hash and merkle root match the immutable checkpoint.
pub fn verify_checkpoint_consistency(
    header: &BlockHeader,
    network: Network,
) -> Result<(), BitcoinError> {
    for cp in checkpoints_for_network(network) {
        if header.height == cp.height
            && (!header.hash.trim().eq_ignore_ascii_case(&cp.hash)
                || !header
                    .merkle_root
                    .trim()
                    .eq_ignore_ascii_case(&cp.merkle_root))
        {
            return Err(BitcoinError::InvalidHeader(format!(
                "header at checkpoint height {} does not match hardcoded checkpoint",
                cp.height
            )));
        }
    }
    Ok(())
}

/// Read-only view of verified best-chain headers used by `verify_beef_spv`.
pub trait HeaderChainView {
    /// Return a verified best-chain header at `height`, if known and anchored.
    fn verified_header(&self, height: u64) -> Option<BlockHeader>;
}

/// Closure adapter implementing [`HeaderChainView`].
pub struct FnHeaderChain<F>(pub F);

impl<F> HeaderChainView for FnHeaderChain<F>
where
    F: Fn(u64) -> Option<BlockHeader>,
{
    fn verified_header(&self, height: u64) -> Option<BlockHeader> {
        (self.0)(height)
    }
}

/// Anchored BSV PoW header chain enforcing `BSV_POW_LIMIT`, `previous_hash` linkage,
/// timestamp/MTP bounds, and strictly greater cumulative chainwork on reorgs.
#[derive(Debug, Clone)]
pub struct HeaderChain {
    network: Network,
    checkpoint: BlockHeader,
    pow_limit: [u8; 32],
    by_height: BTreeMap<u64, BlockHeader>,
    work_by_height: BTreeMap<u64, ChainWork>,
    tip_height: u64,
    lowest_height: u64,
}

impl HeaderChain {
    /// Create a chain anchored to the hardcoded checkpoint for `network`.
    pub fn for_network(network: Network) -> Self {
        let checkpoint = match network {
            Network::Mainnet => mainnet_checkpoint(),
            Network::Testnet => testnet_checkpoint(),
        };
        Self::with_checkpoint_and_network(checkpoint, network, BSV_POW_LIMIT_BE)
            .expect("hardcoded checkpoint must satisfy PoW")
    }

    /// Create a chain anchored to a caller-supplied checkpoint and PoW limit.
    pub fn with_checkpoint(
        checkpoint: BlockHeader,
        pow_limit: [u8; 32],
    ) -> Result<Self, BitcoinError> {
        Self::with_checkpoint_and_network(checkpoint, Network::Mainnet, pow_limit)
    }

    pub fn with_checkpoint_and_network(
        checkpoint: BlockHeader,
        network: Network,
        pow_limit: [u8; 32],
    ) -> Result<Self, BitcoinError> {
        checkpoint.verify_pow(&pow_limit, None)?;
        let height = checkpoint.height;
        let work = checkpoint.work();
        let mut by_height = BTreeMap::new();
        let mut work_by_height = BTreeMap::new();
        by_height.insert(height, checkpoint.clone());
        work_by_height.insert(height, work);
        Ok(Self {
            network,
            checkpoint,
            pow_limit,
            by_height,
            work_by_height,
            tip_height: height,
            lowest_height: height,
        })
    }

    pub fn network(&self) -> Network {
        self.network
    }

    pub fn checkpoint(&self) -> &BlockHeader {
        &self.checkpoint
    }

    pub fn tip(&self) -> &BlockHeader {
        self.by_height
            .get(&self.tip_height)
            .expect("HeaderChain always contains tip")
    }

    pub fn tip_work(&self) -> ChainWork {
        self.work_by_height
            .get(&self.tip_height)
            .copied()
            .unwrap_or(ChainWork::ZERO)
    }

    pub fn lowest_height(&self) -> u64 {
        self.lowest_height
    }

    pub fn get_header(&self, height: u64) -> Option<&BlockHeader> {
        self.by_height.get(&height)
    }

    fn median_time_past(&self, parent_height: u64, overlay: &BTreeMap<u64, BlockHeader>) -> Option<u32> {
        let mut times = Vec::with_capacity(MTP_WINDOW);
        for offset in 0..MTP_WINDOW as u64 {
            let Some(h) = parent_height.checked_sub(offset) else {
                break;
            };
            let hdr = overlay.get(&h).or_else(|| self.by_height.get(&h))?;
            times.push(hdr.time);
        }
        if times.len() < MTP_WINDOW {
            return None;
        }
        times.sort_unstable();
        Some(times[times.len() / 2])
    }

    /// Append one header immediately above `self.tip()`, enforcing `previous_hash` linkage,
    /// PoW limit, timestamp/MTP bounds, and checkpoint consistency.
    pub fn append_header(
        &mut self,
        header: BlockHeader,
        now_secs: Option<u64>,
    ) -> Result<(), BitcoinError> {
        if header.height != self.tip_height.saturating_add(1) {
            return Err(BitcoinError::InvalidHeader(format!(
                "header height {} is not tip+1 ({})",
                header.height,
                self.tip_height.saturating_add(1)
            )));
        }
        let parent = self.tip();
        if !header
            .previous_hash
            .trim()
            .eq_ignore_ascii_case(&parent.hash)
        {
            return Err(BitcoinError::InvalidHeader(format!(
                "header at height {} does not link to parent hash {}",
                header.height, parent.hash
            )));
        }
        header.verify_pow(&self.pow_limit, now_secs)?;
        if self.pow_limit == BSV_POW_LIMIT_BE {
            verify_checkpoint_consistency(&header, self.network)?;
        }
        let empty = BTreeMap::new();
        if let Some(mtp) = self.median_time_past(parent.height, &empty) {
            if header.time <= mtp {
                return Err(BitcoinError::InvalidHeader(format!(
                    "header timestamp {} is not greater than MTP {}",
                    header.time, mtp
                )));
            }
        }
        let new_work = self.tip_work().saturating_add(header.work());
        let height = header.height;
        self.by_height.insert(height, header);
        self.work_by_height.insert(height, new_work);
        self.tip_height = height;
        Ok(())
    }

    /// Evaluate a contiguous candidate branch forking from an anchored ancestor above
    /// `self.checkpoint`. Replaces the active chain ONLY when every header passes PoW,
    /// `previous_hash` linkage, and timestamp bounds AND cumulative chainwork strictly
    /// exceeds the current best chain.
    pub fn submit_branch(
        &mut self,
        headers: &[BlockHeader],
        now_secs: Option<u64>,
    ) -> Result<bool, BitcoinError> {
        if headers.is_empty() {
            return Err(BitcoinError::InvalidHeader("empty candidate branch".into()));
        }
        let first = &headers[0];
        let fork_height = first.height.checked_sub(1).ok_or_else(|| {
            BitcoinError::InvalidHeader("candidate branch cannot fork below height 0".into())
        })?;
        if fork_height < self.checkpoint.height {
            return Err(BitcoinError::InvalidHeader(
                "cannot reorg below immutable checkpoint".into(),
            ));
        }
        if self.tip_height.saturating_sub(fork_height) > BSV_MAX_REORG {
            return Err(BitcoinError::InvalidHeader(format!(
                "reorg depth {} exceeds maximum {}",
                self.tip_height.saturating_sub(fork_height),
                BSV_MAX_REORG
            )));
        }
        let ancestor = self
            .by_height
            .get(&fork_height)
            .cloned()
            .ok_or_else(|| {
                BitcoinError::InvalidHeader(format!(
                    "unanchored fork height {fork_height} missing from chain"
                ))
            })?;
        let mut branch_work = self
            .work_by_height
            .get(&fork_height)
            .copied()
            .unwrap_or(ChainWork::ZERO);

        let mut prev = ancestor;
        let mut overlay: BTreeMap<u64, BlockHeader> = BTreeMap::new();
        for hdr in headers {
            if hdr.height != prev.height.saturating_add(1) {
                return Err(BitcoinError::InvalidHeader("non-contiguous branch heights".into()));
            }
            if !hdr
                .previous_hash
                .trim()
                .eq_ignore_ascii_case(&prev.hash)
            {
                return Err(BitcoinError::InvalidHeader(format!(
                    "broken previous_hash link at branch height {}",
                    hdr.height
                )));
            }
            hdr.verify_pow(&self.pow_limit, now_secs)?;
            if self.pow_limit == BSV_POW_LIMIT_BE {
                verify_checkpoint_consistency(hdr, self.network)?;
            }
            if let Some(mtp) = self.median_time_past(prev.height, &overlay) {
                if hdr.time <= mtp {
                    return Err(BitcoinError::InvalidHeader(format!(
                        "branch timestamp {} is not greater than MTP {}",
                        hdr.time, mtp
                    )));
                }
            }
            branch_work = branch_work.saturating_add(hdr.work());
            overlay.insert(hdr.height, hdr.clone());
            prev = hdr.clone();
        }

        let current_work = self.tip_work();
        if branch_work <= current_work {
            return Err(BitcoinError::InvalidHeader(
                "candidate branch cumulative chainwork does not exceed active chain".into(),
            ));
        }

        let reorged = fork_height < self.tip_height;
        for h in (fork_height + 1)..=self.tip_height {
            self.by_height.remove(&h);
            self.work_by_height.remove(&h);
        }
        let mut running_work = self
            .work_by_height
            .get(&fork_height)
            .copied()
            .unwrap_or(ChainWork::ZERO);
        for hdr in headers {
            running_work = running_work.saturating_add(hdr.work());
            self.by_height.insert(hdr.height, hdr.clone());
            self.work_by_height.insert(hdr.height, running_work);
        }
        if let Some(last) = headers.last() {
            self.tip_height = last.height;
        }
        Ok(reorged)
    }

    /// Link a historical header below `self.checkpoint` by cryptographic `previous_hash`
    /// commitment from its already-verified child (`height + 1`).
    pub fn link_below_checkpoint(&mut self, header: BlockHeader) -> Result<(), BitcoinError> {
        if header.height >= self.checkpoint.height {
            return Err(BitcoinError::InvalidHeader(
                "header is not below checkpoint".into(),
            ));
        }
        if self.checkpoint.height.saturating_sub(header.height) > BSV_MAX_BACK_LINK {
            return Err(BitcoinError::InvalidHeader(
                "header exceeds back-link depth limit".into(),
            ));
        }
        let child = self
            .by_height
            .get(&(header.height + 1))
            .ok_or_else(|| {
                BitcoinError::InvalidHeader(format!(
                    "missing verified child header at height {}",
                    header.height + 1
                ))
            })?;
        header.verify_pow(&self.pow_limit, None)?;
        let computed = header.computed_hash()?;
        if !computed.eq_ignore_ascii_case(&child.previous_hash) {
            return Err(BitcoinError::InvalidHeader(format!(
                "header at height {} hash {} does not match child previous_hash {}",
                header.height, computed, child.previous_hash
            )));
        }
        if header.height < self.lowest_height {
            self.lowest_height = header.height;
        }
        self.by_height.insert(header.height, header);
        Ok(())
    }
}

impl HeaderChainView for HeaderChain {
    fn verified_header(&self, height: u64) -> Option<BlockHeader> {
        if let Some(h) = self.by_height.get(&height) {
            return Some(h.clone());
        }
        // Hardcoded immutable genesis/checkpoints are always trusted when matching network.
        if self.pow_limit == BSV_POW_LIMIT_BE {
            for cp in checkpoints_for_network(self.network) {
                if cp.height == height {
                    return Some(cp);
                }
            }
        }
        None
    }
}

/// Convert Bitcoin compact `bits` into a 256-bit big-endian target array.
/// Returns `None` for zero, negative, or overflowing targets.
pub fn target_from_bits(bits: u32) -> Option<[u8; 32]> {
    let exponent = (bits >> 24) as usize;
    let mantissa = bits & 0x00ff_ffff;
    if mantissa == 0 || (mantissa & 0x0080_0000) != 0 {
        return None;
    }
    let mut target = [0u8; 32];
    if exponent <= 3 {
        let shifted = mantissa >> (8 * (3 - exponent));
        if shifted == 0 {
            return None;
        }
        target[29] = ((shifted >> 16) & 0xff) as u8;
        target[30] = ((shifted >> 8) & 0xff) as u8;
        target[31] = (shifted & 0xff) as u8;
    } else {
        if exponent > 32 {
            return None;
        }
        // `mantissa << (8 * (exponent - 3))` places the 3 mantissa bytes ending at byte `32 - (exponent - 3)`.
        let start = 32 - exponent;
        target[start] = ((mantissa >> 16) & 0xff) as u8;
        target[start + 1] = ((mantissa >> 8) & 0xff) as u8;
        target[start + 2] = (mantissa & 0xff) as u8;
    }
    Some(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Mine a synthetic block header under an easy test-only `pow_limit` (e.g. `0x207fffff`).
    fn mine_test_header(
        height: u64,
        previous_hash: &str,
        merkle_root: &str,
        time: u32,
        bits: u32,
    ) -> BlockHeader {
        let target = target_from_bits(bits).expect("valid test bits");
        let mut hdr = BlockHeader {
            height,
            hash: String::new(),
            version: 1,
            previous_hash: previous_hash.to_string(),
            merkle_root: merkle_root.to_string(),
            time,
            bits,
            nonce: 0,
        };
        for nonce in 0..u32::MAX {
            hdr.nonce = nonce;
            let bytes = hdr.serialize_80().unwrap();
            let hash_be = reverse_32(double_sha256(&bytes));
            if hash_be <= target {
                hdr.hash = encode_hex(&hash_be);
                return hdr;
            }
        }
        panic!("failed to mine test header");
    }

    #[test]
    fn verifies_bitcoin_genesis_block_header_pow_and_rejects_tampered() {
        let genesis = genesis_header(Network::Mainnet);
        assert!(genesis.self_proving());

        let testnet_gen = genesis_header(Network::Testnet);
        assert!(testnet_gen.self_proving());

        let cp = mainnet_checkpoint();
        assert!(cp.self_proving());

        // Tampered nonce fails hash match & PoW.
        let mut tampered = genesis.clone();
        tampered.nonce += 1;
        assert!(!tampered.self_proving());

        // Forged hash claiming impossible difficulty target fails PoW.
        let mut fake_bits = genesis;
        fake_bits.bits = 0x0300_0001;
        fake_bits.hash = fake_bits.computed_hash().unwrap();
        assert!(!fake_bits.self_proving());
    }

    #[test]
    fn rejects_forged_low_difficulty_header_above_bsv_pow_limit() {
        // Regtest-like trivial bits `0x207fffff` mines in 1-2 hashes but violates BSV_POW_LIMIT.
        let forged = mine_test_header(
            961_051,
            &mainnet_checkpoint().hash,
            &"aa".repeat(32),
            1_785_985_000,
            0x207f_ffff,
        );
        assert_eq!(forged.computed_hash().unwrap(), forged.hash);
        assert!(!forged.self_proving(), "low-difficulty header must fail BSV_POW_LIMIT");
        let err = forged
            .verify_pow(&BSV_POW_LIMIT_BE, Some(1_785_985_100))
            .unwrap_err();
        assert!(err.to_string().contains("PoW limit"));

        // Also reject `0x1f7fffff` (above BSV_POW_LIMIT, fast to mine in debug) and verify `0x1e00ffff` exceeds limit.
        let slightly_easy = mine_test_header(
            961_051,
            &mainnet_checkpoint().hash,
            &"bb".repeat(32),
            1_785_985_000,
            0x1f7f_ffff,
        );
        assert!(!slightly_easy.self_proving());
        assert!(target_from_bits(0x1e00_ffff).unwrap() > BSV_POW_LIMIT_BE);
    }

    #[test]
    fn enforces_timestamp_bounds_and_exact_genesis_chainwork() {
        // Bitcoin Core exact genesis work for 0x1d00ffff is 0x00..000100010001.
        assert_eq!(
            header_work(0x1d00_ffff).to_hex(),
            "0000000000000000000000000000000000000000000000000000000100010001"
        );
        assert!(header_work(0x182a_891d) > header_work(0x1d00_ffff));

        // Future timestamp > now + 2h is rejected.
        let cp = mainnet_checkpoint();
        let now = (cp.time as u64).saturating_sub(BSV_MAX_FUTURE_SECS + 60);
        let err = cp.verify_pow(&BSV_POW_LIMIT_BE, Some(now)).unwrap_err();
        assert!(err.to_string().contains("future"));

        // Timestamp within 2h is accepted.
        assert!(cp
            .verify_pow(&BSV_POW_LIMIT_BE, Some((cp.time as u64) - 60))
            .is_ok());

        // Pre-genesis timestamp is rejected even under permissive test pow_limit.
        let pre_genesis = mine_test_header(
            1,
            &"00".repeat(32),
            &"cc".repeat(32),
            BSV_GENESIS_TIME_MAINNET - 1,
            0x207f_ffff,
        );
        let err = pre_genesis.verify_pow(&[0xffu8; 32], None).unwrap_err();
        assert!(err.to_string().contains("predates"));
    }

    #[test]
    fn header_chain_enforces_linkage_cumulative_work_and_rejects_unanchored_reorgs() {
        let test_limit = [0xffu8; 32];
        let base_time = 1_700_000_000u32;
        let cp = mine_test_header(100, &"00".repeat(32), &"11".repeat(32), base_time, 0x207f_ffff);
        let mut chain = HeaderChain::with_checkpoint(cp.clone(), test_limit).unwrap();

        // Unlinked previous_hash is rejected.
        let unlinked = mine_test_header(
            101,
            &"ff".repeat(32),
            &"22".repeat(32),
            base_time + 600,
            0x207f_ffff,
        );
        assert!(chain.append_header(unlinked, Some(base_time as u64 + 1200)).is_err());

        // Properly linked block 101 and 102 advance tip.
        let b101 = mine_test_header(101, &cp.hash, &"22".repeat(32), base_time + 600, 0x207f_ffff);
        let b102 = mine_test_header(102, &b101.hash, &"33".repeat(32), base_time + 1200, 0x207f_ffff);
        chain.append_header(b101.clone(), Some(base_time as u64 + 3600)).unwrap();
        chain.append_header(b102.clone(), Some(base_time as u64 + 3600)).unwrap();
        assert_eq!(chain.tip().height, 102);

        // Competing equal-work fork (1 block from 101) MUST be rejected.
        let equal_fork_102 = mine_test_header(102, &b101.hash, &"44".repeat(32), base_time + 1201, 0x207f_ffff);
        let err = chain
            .submit_branch(std::slice::from_ref(&equal_fork_102), Some(base_time as u64 + 3600))
            .unwrap_err();
        assert!(err.to_string().contains("chainwork"));
        assert_eq!(chain.get_header(102).unwrap().hash, b102.hash);

        // Unanchored fork (starting from unknown height 105) MUST be rejected.
        let unanchored = mine_test_header(106, &"aa".repeat(32), &"55".repeat(32), base_time + 1800, 0x207f_ffff);
        assert!(chain.submit_branch(&[unanchored], Some(base_time as u64 + 3600)).is_err());

        // Strictly heavier fork (2 blocks from 101 -> 102', 103') wins the reorg.
        let fork_103 = mine_test_header(
            103,
            &equal_fork_102.hash,
            &"66".repeat(32),
            base_time + 1800,
            0x207f_ffff,
        );
        let reorged = chain
            .submit_branch(&[equal_fork_102.clone(), fork_103.clone()], Some(base_time as u64 + 3600))
            .unwrap();
        assert!(reorged);
        assert_eq!(chain.tip().height, 103);
        assert_eq!(chain.get_header(102).unwrap().hash, equal_fork_102.hash);
        assert_eq!(chain.get_header(103).unwrap().hash, fork_103.hash);
    }
}
