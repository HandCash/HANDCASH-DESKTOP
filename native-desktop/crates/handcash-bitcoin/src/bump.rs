// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! BRC-74 BUMP (Bitcoin Unified Merkle Path) parser & SPV merkle-root verifier.

use crate::header::BlockHeader;
use crate::{reverse_32, write_varint, BitcoinError, Reader};
use handcash_primitives::encoding::{decode_hex, double_sha256, encode_hex};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub const FLAG_HASH: u8 = 0x00;
pub const FLAG_DUPLICATE: u8 = 0x01;
pub const FLAG_TXID: u8 = 0x02;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BumpLeaf {
    pub offset: u64,
    pub hash: Option<[u8; 32]>, // internal wire byte order
    pub txid: bool,
    pub duplicate: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Bump {
    pub block_height: u64,
    pub path: Vec<Vec<BumpLeaf>>,
}

impl Bump {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, BitcoinError> {
        let mut r = Reader::new(bytes);
        let bump = Self::read_from(&mut r)?;
        if r.remaining() > 0 {
            return Err(BitcoinError::TrailingBytes(r.remaining()));
        }
        Ok(bump)
    }

    pub fn read_from(r: &mut Reader<'_>) -> Result<Self, BitcoinError> {
        let block_height = r.read_varint()?;
        let tree_height = r.read_u8()? as usize;
        if tree_height == 0 || tree_height > 64 {
            return Err(BitcoinError::InvalidBump(format!(
                "invalid tree height {tree_height}"
            )));
        }
        let mut path = Vec::with_capacity(tree_height);
        for _ in 0..tree_height {
            let n_leaves = r.read_varint()?;
            if n_leaves > 100_000 {
                return Err(BitcoinError::InvalidBump("too many leaves".into()));
            }
            let mut level = Vec::with_capacity((n_leaves as usize).min(256));
            for _ in 0..n_leaves {
                let offset = r.read_varint()?;
                let flags = r.read_u8()?;
                if (flags & !(FLAG_DUPLICATE | FLAG_TXID)) != 0 {
                    return Err(BitcoinError::InvalidBump(format!(
                        "unknown BUMP leaf flags 0x{flags:02x}"
                    )));
                }
                let duplicate = (flags & FLAG_DUPLICATE) != 0;
                let txid = (flags & FLAG_TXID) != 0;
                if duplicate && txid {
                    return Err(BitcoinError::InvalidBump(
                        "BUMP leaf cannot be both duplicate and txid".into(),
                    ));
                }
                let hash = if duplicate {
                    None
                } else {
                    Some(r.read_exact::<32>()?)
                };
                level.push(BumpLeaf {
                    offset,
                    hash,
                    txid,
                    duplicate,
                });
            }
            path.push(level);
        }
        Ok(Self { block_height, path })
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        write_varint(&mut out, self.block_height);
        out.push(self.path.len() as u8);
        for level in &self.path {
            write_varint(&mut out, level.len() as u64);
            for leaf in level {
                write_varint(&mut out, leaf.offset);
                let mut flags = FLAG_HASH;
                if leaf.duplicate {
                    flags |= FLAG_DUPLICATE;
                }
                if leaf.txid {
                    flags |= FLAG_TXID;
                }
                out.push(flags);
                if !leaf.duplicate {
                    if let Some(h) = leaf.hash {
                        out.extend_from_slice(&h);
                    }
                }
            }
        }
        out
    }

    /// Compute the display-order lowercase 64-hex merkle root for `txid_hex` from this BUMP.
    pub fn compute_merkle_root(&self, txid_hex: &str) -> Result<String, BitcoinError> {
        let decoded =
            decode_hex(txid_hex.trim()).map_err(|e| BitcoinError::InvalidHex(e.to_string()))?;
        if decoded.len() != 32 {
            return Err(BitcoinError::InvalidHex("txid must be 32 bytes".into()));
        }
        let mut txid_be = [0u8; 32];
        txid_be.copy_from_slice(&decoded);
        let txid_le = reverse_32(txid_be);

        if self.path.is_empty() || self.path.len() > 64 {
            return Err(BitcoinError::InvalidBump(format!(
                "invalid BUMP tree height {}",
                self.path.len()
            )));
        }
        let level0 = &self.path[0];
        let mut matching_leaves = level0
            .iter()
            .filter(|l| !l.duplicate && l.hash == Some(txid_le));
        let start_leaf = matching_leaves.next().ok_or_else(|| {
            BitcoinError::SpvFailed(format!("txid {txid_hex} not found at BUMP level 0"))
        })?;
        if matching_leaves.next().is_some() {
            return Err(BitcoinError::InvalidBump(
                "duplicate txid leaf at BUMP level 0".into(),
            ));
        }

        // Special case: single-tx coinbase block (tree_height == 1 and offset == 0).
        if self.path.len() == 1 && level0.len() == 1 && start_leaf.offset == 0 {
            return Ok(encode_hex(&reverse_32(txid_le)));
        }

        let mut levels: Vec<HashMap<u64, &BumpLeaf>> = Vec::with_capacity(self.path.len());
        for (depth, level) in self.path.iter().enumerate() {
            let mut by_offset: HashMap<u64, &BumpLeaf> = HashMap::with_capacity(level.len());
            for leaf in level {
                if by_offset.insert(leaf.offset, leaf).is_some() {
                    return Err(BitcoinError::InvalidBump(format!(
                        "duplicate offset {} at BUMP level {depth}",
                        leaf.offset
                    )));
                }
            }
            levels.push(by_offset);
        }

        let mut memo: HashMap<(usize, u64), [u8; 32]> = HashMap::new();
        let mut working_offset = start_leaf.offset;
        let mut working_hash = txid_le;

        for depth in 0..levels.len() {
            let sibling_offset = working_offset ^ 1;
            let sibling_hash = if let Some(sibling) = levels[depth].get(&sibling_offset) {
                if sibling.duplicate {
                    // Only an odd (right-hand) sibling may duplicate its left neighbor in Bitcoin Merkle trees.
                    if (sibling_offset & 1) == 0 {
                        return Err(BitcoinError::InvalidBump(format!(
                            "duplicate flag on even sibling offset {sibling_offset} at level {depth}"
                        )));
                    }
                    working_hash
                } else {
                    sibling.hash.ok_or_else(|| {
                        BitcoinError::InvalidBump("non-duplicate leaf missing hash".into())
                    })?
                }
            } else if depth > 0 {
                Self::resolve_node(&levels, depth, sibling_offset, &mut memo).map_err(|err| {
                    match err {
                        BitcoinError::SpvFailed(_) => BitcoinError::SpvFailed(format!(
                            "missing sibling at offset {sibling_offset} in BUMP"
                        )),
                        other => other,
                    }
                })?
            } else {
                return Err(BitcoinError::SpvFailed(format!(
                    "missing sibling at offset {sibling_offset} in BUMP"
                )));
            };
            let mut pair = [0u8; 64];
            if (working_offset & 1) == 0 {
                pair[0..32].copy_from_slice(&working_hash);
                pair[32..64].copy_from_slice(&sibling_hash);
            } else {
                pair[0..32].copy_from_slice(&sibling_hash);
                pair[32..64].copy_from_slice(&working_hash);
            }
            working_hash = double_sha256(&pair);
            working_offset >>= 1;
        }

        if working_offset != 0 {
            return Err(BitcoinError::SpvFailed(format!(
                "BUMP path terminated at non-root offset {working_offset}"
            )));
        }

        Ok(encode_hex(&reverse_32(working_hash)))
    }

    /// Resolve an intermediate or leaf node in a BRC-74 compound BUMP, computing omitted
    /// internal nodes recursively from their lower-level children.
    fn resolve_node(
        levels: &[HashMap<u64, &BumpLeaf>],
        depth: usize,
        offset: u64,
        memo: &mut HashMap<(usize, u64), [u8; 32]>,
    ) -> Result<[u8; 32], BitcoinError> {
        if let Some(&cached) = memo.get(&(depth, offset)) {
            return Ok(cached);
        }
        if memo.len() > 200_000 {
            return Err(BitcoinError::InvalidBump(
                "BUMP compound node expansion limit exceeded".into(),
            ));
        }
        if let Some(leaf) = levels[depth].get(&offset) {
            let hash = if leaf.duplicate {
                if (offset & 1) == 0 {
                    return Err(BitcoinError::InvalidBump(format!(
                        "duplicate flag on even sibling offset {offset} at level {depth}"
                    )));
                }
                Self::resolve_node(levels, depth, offset - 1, memo)?
            } else {
                leaf.hash.ok_or_else(|| {
                    BitcoinError::InvalidBump("non-duplicate leaf missing hash".into())
                })?
            };
            memo.insert((depth, offset), hash);
            return Ok(hash);
        }
        if depth == 0 {
            return Err(BitcoinError::SpvFailed(format!(
                "missing sibling at offset {offset} in BUMP"
            )));
        }
        let left_offset = offset
            .checked_mul(2)
            .ok_or_else(|| BitcoinError::InvalidBump("BUMP offset overflow".into()))?;
        let right_offset = left_offset
            .checked_add(1)
            .ok_or_else(|| BitcoinError::InvalidBump("BUMP offset overflow".into()))?;
        let left = Self::resolve_node(levels, depth - 1, left_offset, memo)?;
        let right = if levels[depth - 1]
            .get(&right_offset)
            .is_some_and(|l| l.duplicate)
        {
            left
        } else {
            Self::resolve_node(levels, depth - 1, right_offset, memo)?
        };
        let mut pair = [0u8; 64];
        pair[0..32].copy_from_slice(&left);
        pair[32..64].copy_from_slice(&right);
        let hash = double_sha256(&pair);
        memo.insert((depth, offset), hash);
        Ok(hash)
    }

    /// Cryptographically verify `txid_hex` against a self-proving `BlockHeader`.
    pub fn verify_against_header(
        &self,
        txid_hex: &str,
        header: &BlockHeader,
    ) -> Result<String, BitcoinError> {
        if !header.self_proving() {
            return Err(BitcoinError::SpvFailed(
                "block header failed PoW self-verification".into(),
            ));
        }
        if header.height != self.block_height {
            return Err(BitcoinError::SpvFailed(format!(
                "BUMP height {} does not match header height {}",
                self.block_height, header.height
            )));
        }
        let computed = self.compute_merkle_root(txid_hex)?;
        if computed != header.merkle_root.trim().to_ascii_lowercase() {
            return Err(BitcoinError::SpvFailed(format!(
                "computed merkle root {computed} != header merkle root {}",
                header.merkle_root
            )));
        }
        Ok(computed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_bump_and_computes_exact_merkle_root() {
        let tx0 = [0x11u8; 32];
        let tx1 = [0x22u8; 32];
        let tx2 = [0x33u8; 32];

        let mut p01 = [0u8; 64];
        p01[0..32].copy_from_slice(&tx0);
        p01[32..64].copy_from_slice(&tx1);
        let h01 = double_sha256(&p01);

        let mut p22 = [0u8; 64];
        p22[0..32].copy_from_slice(&tx2);
        p22[32..64].copy_from_slice(&tx2);
        let h22 = double_sha256(&p22);

        let mut root_pair = [0u8; 64];
        root_pair[0..32].copy_from_slice(&h01);
        root_pair[32..64].copy_from_slice(&h22);
        let expected_root = encode_hex(&reverse_32(double_sha256(&root_pair)));

        let bump = Bump {
            block_height: 850_000,
            path: vec![
                vec![
                    BumpLeaf {
                        offset: 2,
                        hash: Some(tx2),
                        txid: true,
                        duplicate: false,
                    },
                    BumpLeaf {
                        offset: 3,
                        hash: None,
                        txid: false,
                        duplicate: true,
                    },
                ],
                vec![BumpLeaf {
                    offset: 0,
                    hash: Some(h01),
                    txid: false,
                    duplicate: false,
                }],
            ],
        };

        let raw = bump.to_bytes();
        let parsed = Bump::from_bytes(&raw).unwrap();
        assert_eq!(parsed, bump);

        let tx2_display = encode_hex(&reverse_32(tx2));
        assert_eq!(
            parsed.compute_merkle_root(&tx2_display).unwrap(),
            expected_root
        );
    }

    #[test]
    fn rejects_spoofed_bumps_duplicate_offsets_even_duplicate_and_non_root_termination() {
        let tx0 = [0x11u8; 32];
        let tx0_hex = encode_hex(&reverse_32(tx0));

        // 1. Non-root termination: offset 4 with tree height 1 terminates at offset 2 != 0.
        let short_bump = Bump {
            block_height: 850_000,
            path: vec![vec![
                BumpLeaf { offset: 4, hash: Some(tx0), txid: true, duplicate: false },
                BumpLeaf { offset: 5, hash: Some([0x22; 32]), txid: false, duplicate: false },
            ]],
        };
        let err = short_bump.compute_merkle_root(&tx0_hex).unwrap_err();
        assert!(err.to_string().contains("non-root"), "unexpected: {err}");

        // 2. Duplicate flag on even (left) sibling offset 0 is invalid in Bitcoin Merkle trees.
        let even_dup_bump = Bump {
            block_height: 850_000,
            path: vec![vec![
                BumpLeaf { offset: 0, hash: None, txid: false, duplicate: true },
                BumpLeaf { offset: 1, hash: Some(tx0), txid: true, duplicate: false },
            ]],
        };
        let err = even_dup_bump.compute_merkle_root(&tx0_hex).unwrap_err();
        assert!(err.to_string().contains("even sibling"), "unexpected: {err}");

        // 3. Duplicate offsets in the same BUMP level must be rejected.
        let dup_offset_bump = Bump {
            block_height: 850_000,
            path: vec![vec![
                BumpLeaf { offset: 0, hash: Some(tx0), txid: true, duplicate: false },
                BumpLeaf { offset: 1, hash: Some([0x22; 32]), txid: false, duplicate: false },
                BumpLeaf { offset: 1, hash: Some([0x33; 32]), txid: false, duplicate: false },
            ]],
        };
        let err = dup_offset_bump.compute_merkle_root(&tx0_hex).unwrap_err();
        assert!(err.to_string().contains("duplicate offset"), "unexpected: {err}");
    }

    #[test]
    fn verifies_brc74_compound_bump_with_omitted_intermediate_nodes() {
        let h = |a: &[u8; 32], b: &[u8; 32]| -> [u8; 32] {
            let mut pair = [0u8; 64];
            pair[0..32].copy_from_slice(a);
            pair[32..64].copy_from_slice(b);
            double_sha256(&pair)
        };

        // 4-tx block: tx0..tx3, compound BUMP proves tx0 and tx2 in one structure.
        // Level 1 is completely empty because both (1,0) and (1,1) are computable from level 0.
        let tx0 = [0x01u8; 32];
        let tx1 = [0x02u8; 32];
        let tx2 = [0x03u8; 32];
        let tx3 = [0x04u8; 32];
        let h01 = h(&tx0, &tx1);
        let h23 = h(&tx2, &tx3);
        let expected_root = encode_hex(&reverse_32(h(&h01, &h23)));

        let compound = Bump {
            block_height: 981_742,
            path: vec![
                vec![
                    BumpLeaf { offset: 0, hash: Some(tx0), txid: true, duplicate: false },
                    BumpLeaf { offset: 1, hash: Some(tx1), txid: false, duplicate: false },
                    BumpLeaf { offset: 2, hash: Some(tx2), txid: true, duplicate: false },
                    BumpLeaf { offset: 3, hash: Some(tx3), txid: false, duplicate: false },
                ],
                vec![], // Both offset 0 and offset 1 omitted per BRC-74 compound BUMP!
            ],
        };

        let tx0_hex = encode_hex(&reverse_32(tx0));
        let tx2_hex = encode_hex(&reverse_32(tx2));
        assert_eq!(compound.compute_merkle_root(&tx0_hex).unwrap(), expected_root);
        assert_eq!(compound.compute_merkle_root(&tx2_hex).unwrap(), expected_root);

        // Also verify a 3-level compound BUMP where sibling offset 0 at level 2 is computed
        // from level 0 + level 1, and a duplicate right-hand leaf appears in the computed subtree.
        let tx4 = [0x05u8; 32];
        let h44 = h(&tx4, &tx4);
        let root3 = encode_hex(&reverse_32(h(&h(&h01, &h23), &h(&h44, &h44))));
        let compound3 = Bump {
            block_height: 981_742,
            path: vec![
                vec![
                    BumpLeaf { offset: 0, hash: Some(tx0), txid: true, duplicate: false },
                    BumpLeaf { offset: 1, hash: Some(tx1), txid: false, duplicate: false },
                    BumpLeaf { offset: 4, hash: Some(tx4), txid: true, duplicate: false },
                    BumpLeaf { offset: 5, hash: None, txid: false, duplicate: true },
                ],
                vec![
                    BumpLeaf { offset: 1, hash: Some(h23), txid: false, duplicate: false },
                    BumpLeaf { offset: 3, hash: None, txid: false, duplicate: true },
                ],
                vec![], // Both (2,0) and (2,1) omitted and computed recursively.
            ],
        };
        let tx4_hex = encode_hex(&reverse_32(tx4));
        assert_eq!(compound3.compute_merkle_root(&tx0_hex).unwrap(), root3);
        assert_eq!(compound3.compute_merkle_root(&tx4_hex).unwrap(), root3);
    }
}
