// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! BRC-62 / BRC-95 / BRC-96 BEEF & AtomicBEEF parser, merger, and SPV verifier.

use crate::bump::Bump;
use crate::header::BlockHeader;
use crate::tx::Transaction;
use crate::{reverse_32, BitcoinError, Reader};
use handcash_primitives::encoding::encode_hex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// Wire version magic constants (LE u32: `0xefbe0001` / `0xefbe0002` / `0x01010101`).
pub const BEEF_V1_MAGIC: [u8; 4] = [0x01, 0x00, 0xbe, 0xef];
pub const BEEF_V2_MAGIC: [u8; 4] = [0x02, 0x00, 0xbe, 0xef];
pub const ATOMIC_BEEF_PREFIX: [u8; 4] = [0x01, 0x01, 0x01, 0x01];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BeefTx {
    pub txid: String,
    pub tx: Option<Transaction>,
    pub bump_index: Option<usize>,
    pub is_txid_only: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Beef {
    pub atomic_txid: Option<String>,
    pub bumps: Vec<Bump>,
    pub txs: HashMap<String, BeefTx>,
}

fn txid_raw(txid_hex: &str) -> Result<[u8; 32], BitcoinError> {
    let v = handcash_primitives::encoding::decode_hex(txid_hex)
        .map_err(|_| BitcoinError::InvalidHex("txid".into()))?;
    v.try_into()
        .map_err(|_| BitcoinError::InvalidHex("txid length".into()))
}

impl Beef {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, BitcoinError> {
        let mut r = Reader::new(bytes);
        let mut atomic_txid = None;

        let mut magic = r.read_exact::<4>()?;
        if magic == ATOMIC_BEEF_PREFIX {
            let subj_raw = r.read_exact::<32>()?;
            atomic_txid = Some(encode_hex(&reverse_32(subj_raw)));
            magic = r.read_exact::<4>()?;
        }

        let is_v2 = match magic {
            BEEF_V1_MAGIC => false,
            BEEF_V2_MAGIC => true,
            other => {
                return Err(BitcoinError::InvalidMagic(encode_hex(&other)));
            }
        };

        let n_bumps = r.read_varint()? as usize;
        if n_bumps > 100_000 {
            return Err(BitcoinError::InvalidVarint);
        }
        let mut bumps = Vec::with_capacity(n_bumps.min(256));
        for _ in 0..n_bumps {
            bumps.push(Bump::read_from(&mut r)?);
        }

        let n_txs = r.read_varint()? as usize;
        if n_txs > 100_000 {
            return Err(BitcoinError::InvalidVarint);
        }
        let mut txs = HashMap::with_capacity(n_txs.min(256));

        for _ in 0..n_txs {
            if is_v2 {
                let format = r.read_u8()?;
                match format {
                    0 => {
                        // Raw tx without BUMP
                        let tx = Transaction::read_from(&mut r)?;
                        let txid = tx.txid_hex()?;
                        txs.insert(
                            txid.clone(),
                            BeefTx {
                                txid,
                                tx: Some(tx),
                                bump_index: None,
                                is_txid_only: false,
                            },
                        );
                    }
                    1 => {
                        // Raw tx with BUMP index
                        let bump_index = r.read_varint()? as usize;
                        if bump_index >= bumps.len() {
                            return Err(BitcoinError::InvalidBump("bump_index out of range".into()));
                        }
                        let tx = Transaction::read_from(&mut r)?;
                        let txid = tx.txid_hex()?;
                        txs.insert(
                            txid.clone(),
                            BeefTx {
                                txid,
                                tx: Some(tx),
                                bump_index: Some(bump_index),
                                is_txid_only: false,
                            },
                        );
                    }
                    2 => {
                        // TXID only (knownTxid stub)
                        let raw_id = r.read_exact::<32>()?;
                        let txid = encode_hex(&reverse_32(raw_id));
                        txs.entry(txid.clone()).or_insert(BeefTx {
                            txid,
                            tx: None,
                            bump_index: None,
                            is_txid_only: true,
                        });
                    }
                    other => {
                        return Err(BitcoinError::InvalidMagic(format!(
                            "unknown BEEF v2 tx format {other}"
                        )));
                    }
                }
            } else {
                // BEEF v1: raw tx followed by has_bump flag (0 or 1) + optional bump_index
                let tx = Transaction::read_from(&mut r)?;
                let txid = tx.txid_hex()?;
                let has_bump = r.read_u8()?;
                let bump_index = if has_bump != 0 {
                    let idx = r.read_varint()? as usize;
                    if idx >= bumps.len() {
                        return Err(BitcoinError::InvalidBump("bump_index out of range".into()));
                    }
                    Some(idx)
                } else {
                    None
                };
                txs.insert(
                    txid.clone(),
                    BeefTx {
                        txid,
                        tx: Some(tx),
                        bump_index,
                        is_txid_only: false,
                    },
                );
            }
        }

        Ok(Self {
            atomic_txid,
            bumps,
            txs,
        })
    }

    pub fn merge_raw_tx(&mut self, raw: &[u8]) -> Result<String, BitcoinError> {
        let tx = Transaction::from_bytes(raw)?;
        let txid = tx.txid_hex()?;
        self.txs
            .entry(txid.clone())
            .and_modify(|e| {
                if e.tx.is_none() {
                    e.tx = Some(tx.clone());
                    e.is_txid_only = false;
                }
            })
            .or_insert(BeefTx {
                txid: txid.clone(),
                tx: Some(tx),
                bump_index: None,
                is_txid_only: false,
            });
        Ok(txid)
    }

    pub fn merge_beef(&mut self, other: Beef) {
        let offset = self.bumps.len();
        self.bumps.extend(other.bumps);
        for (txid, mut entry) in other.txs {
            if let Some(idx) = entry.bump_index {
                entry.bump_index = Some(idx + offset);
            }
            self.txs
                .entry(txid)
                .and_modify(|existing| {
                    if existing.tx.is_none() && entry.tx.is_some() {
                        existing.tx = entry.tx.clone();
                        existing.is_txid_only = false;
                    }
                    if existing.bump_index.is_none() && entry.bump_index.is_some() {
                        existing.bump_index = entry.bump_index;
                    }
                })
                .or_insert(entry);
        }
        self.link_matching_bumps();
    }

    /// Link any unproven transaction in `self.txs` to a matching BUMP already present in
    /// `self.bumps`, and ensure the matching level-0 leaf has `txid = true` (matching
    /// `@bsv/sdk` `#tryToValidateBumpIndex`).
    pub fn link_matching_bumps(&mut self) {
        let mut txid_to_bump: HashMap<[u8; 32], usize> = HashMap::new();
        for (idx, bump) in self.bumps.iter().enumerate() {
            if let Some(level0) = bump.path.first() {
                for leaf in level0 {
                    if let Some(h) = leaf.hash {
                        txid_to_bump.entry(h).or_insert(idx);
                    }
                }
            }
        }
        for (txid, entry) in &mut self.txs {
            let Ok(raw) = txid_raw(txid) else {
                continue;
            };
            let target_le = reverse_32(raw);
            let valid_existing = entry
                .bump_index
                .and_then(|idx| self.bumps.get(idx))
                .and_then(|b| b.path.first())
                .is_some_and(|l0| l0.iter().any(|leaf| leaf.hash == Some(target_le)));
            if !valid_existing {
                entry.bump_index = txid_to_bump.get(&target_le).copied();
            }
            if let Some(idx) = entry.bump_index {
                if let Some(level0) = self.bumps.get_mut(idx).and_then(|b| b.path.first_mut()) {
                    for leaf in level0.iter_mut() {
                        if leaf.hash == Some(target_le) {
                            leaf.txid = true;
                        }
                    }
                }
            }
        }
    }

    pub fn find_tx(&self, txid: &str) -> Option<&Transaction> {
        self.txs
            .get(&txid.trim().to_ascii_lowercase())
            .and_then(|e| e.tx.as_ref())
    }

    /// Extended Format bytes for `txid`, taking each input's source output from the parent
    /// carried in this bundle. Errors when a parent is absent or txid-only (TS `toHexEF`).
    pub fn ef_bytes_for(&self, txid: &str) -> Result<Vec<u8>, BitcoinError> {
        let tx = self
            .find_tx(txid)
            .ok_or_else(|| BitcoinError::InvalidHex("transaction not found in beef".into()))?;
        let mut prevouts = Vec::with_capacity(tx.inputs.len());
        for inp in &tx.inputs {
            let parent = self.find_tx(&inp.prev_txid).ok_or_else(|| {
                BitcoinError::InvalidHex("source transaction not in beef".into())
            })?;
            let out = parent
                .outputs
                .get(inp.prev_vout as usize)
                .ok_or_else(|| BitcoinError::InvalidHex("source output out of range".into()))?;
            prevouts.push((out.satoshis, out.locking_script.as_slice()));
        }
        tx.to_ef_bytes(&prevouts)
    }

    /// BEEF v2 (BRC-96) bytes with transactions ordered parents-first.
    pub fn to_bytes(&self) -> Result<Vec<u8>, BitcoinError> {
        let mut out = Vec::new();
        out.extend_from_slice(&BEEF_V2_MAGIC);
        crate::write_varint(&mut out, self.bumps.len() as u64);
        for b in &self.bumps {
            out.extend_from_slice(&b.to_bytes());
        }
        let order = self.parents_first_order();
        crate::write_varint(&mut out, order.len() as u64);
        for txid in order {
            let e = &self.txs[txid];
            match (&e.tx, e.bump_index) {
                (Some(tx), Some(idx)) => {
                    out.push(1);
                    crate::write_varint(&mut out, idx as u64);
                    out.extend_from_slice(&tx.to_bytes()?);
                }
                (Some(tx), None) => {
                    out.push(0);
                    out.extend_from_slice(&tx.to_bytes()?);
                }
                (None, _) => {
                    out.push(2);
                    out.extend_from_slice(&reverse_32(txid_raw(txid)?));
                }
            }
        }
        Ok(out)
    }

    /// Returns true iff `txid` has a `bump_index` pointing to a BUMP in `self.bumps`
    /// whose level-0 path actually contains `txid` (matches `@bsv/sdk` `#hasMatchingBump`).
    pub fn has_matching_bump(&self, txid: &str) -> bool {
        let key = txid.trim().to_ascii_lowercase();
        let Some(entry) = self.txs.get(&key) else {
            return false;
        };
        let Some(idx) = entry.bump_index else {
            return false;
        };
        let Some(bump) = self.bumps.get(idx) else {
            return false;
        };
        let Ok(raw) = txid_raw(&key) else {
            return false;
        };
        let target_le = reverse_32(raw);
        bump.path
            .first()
            .is_some_and(|level0| level0.iter().any(|leaf| leaf.hash == Some(target_le)))
    }

    /// Insert BRC-96 txid-only stubs (`format = 2`) for any input txids referenced by
    /// unproven transactions reachable from `subject_txid` that are absent from `self.txs`.
    ///
    /// Used when an overlay/consumer validates with `Beef.verifyValid(true)` (`allowTxidOnly`)
    /// and an unconfirmed/raw-hydrated parent tx does not carry its own grandparents.
    pub fn fill_missing_inputs_as_txid_only(&mut self, subject_txid: &str) {
        let subject = subject_txid.trim().to_ascii_lowercase();
        if !self.txs.contains_key(&subject) {
            return;
        }
        let mut visited: HashSet<String> = HashSet::new();
        let mut stack = vec![subject];
        let mut missing: Vec<String> = Vec::new();
        while let Some(cur) = stack.pop() {
            if !visited.insert(cur.clone()) {
                continue;
            }
            if self.has_matching_bump(&cur) {
                continue;
            }
            let Some(entry) = self.txs.get(&cur) else {
                continue;
            };
            if entry.is_txid_only {
                continue;
            }
            let Some(tx) = entry.tx.as_ref() else {
                continue;
            };
            for inp in &tx.inputs {
                let prev = inp.prev_txid.trim().to_ascii_lowercase();
                if self.txs.contains_key(&prev) {
                    if !visited.contains(&prev) {
                        stack.push(prev);
                    }
                } else {
                    missing.push(prev);
                }
            }
        }
        for txid in missing {
            self.txs.entry(txid.clone()).or_insert(BeefTx {
                txid,
                tx: None,
                bump_index: None,
                is_txid_only: true,
            });
        }
    }

    /// Project `self` to the BRC-95 atomic dependency subgraph for `subject_txid`:
    /// includes only `subject_txid` and transactions recursively reachable through
    /// inputs of unproven transactions (stopping at any tx with a matching BUMP or
    /// txid-only stub), plus only the BUMPs referenced by those included transactions.
    fn atomic_subgraph(&self, subject_txid: &str) -> Result<Beef, BitcoinError> {
        let subject = subject_txid.trim().to_ascii_lowercase();
        if self.find_tx(&subject).is_none() {
            return Err(BitcoinError::InvalidHex("atomic subject not in beef".into()));
        }
        let mut included: HashSet<String> = HashSet::new();
        let mut stack = vec![subject.clone()];
        while let Some(cur) = stack.pop() {
            if !included.insert(cur.clone()) {
                continue;
            }
            if self.has_matching_bump(&cur) {
                continue;
            }
            let Some(entry) = self.txs.get(&cur) else {
                continue;
            };
            if entry.is_txid_only {
                continue;
            }
            if let Some(tx) = entry.tx.as_ref() {
                for inp in &tx.inputs {
                    let prev = inp.prev_txid.trim().to_ascii_lowercase();
                    if self.txs.contains_key(&prev) && !included.contains(&prev) {
                        stack.push(prev);
                    }
                }
            }
        }

        let mut sorted_ids: Vec<String> = included.into_iter().collect();
        sorted_ids.sort_unstable();

        let mut bump_map: HashMap<usize, usize> = HashMap::new();
        let mut bumps = Vec::new();
        let mut txs = HashMap::with_capacity(sorted_ids.len());
        for txid in sorted_ids {
            let Some(entry) = self.txs.get(&txid) else {
                continue;
            };
            let mapped_bump = if self.has_matching_bump(&txid) {
                let old_idx = entry.bump_index.unwrap();
                let new_idx = *bump_map.entry(old_idx).or_insert_with(|| {
                    let next = bumps.len();
                    bumps.push(self.bumps[old_idx].clone());
                    next
                });
                Some(new_idx)
            } else {
                None
            };
            txs.insert(
                txid,
                BeefTx {
                    txid: entry.txid.clone(),
                    tx: entry.tx.clone(),
                    bump_index: mapped_bump,
                    is_txid_only: entry.is_txid_only,
                },
            );
        }

        Ok(Beef {
            atomic_txid: Some(subject),
            bumps,
            txs,
        })
    }

    /// AtomicBEEF (BRC-95): `01010101` + subject txid (wire order) + pruned BEEF v2.
    pub fn to_atomic_bytes(&self, subject_txid: &str) -> Result<Vec<u8>, BitcoinError> {
        let subject = subject_txid.trim().to_ascii_lowercase();
        let pruned = self.atomic_subgraph(&subject)?;
        let mut out = Vec::new();
        out.extend_from_slice(&ATOMIC_BEEF_PREFIX);
        out.extend_from_slice(&reverse_32(txid_raw(&subject)?));
        out.extend_from_slice(&pruned.to_bytes()?);
        Ok(out)
    }

    /// Return `(unproven_txids, missing_or_txid_only_txids)` in the dependency closure of
    /// `root_txids`. Proven transactions (those with a matching BUMP) terminate traversal.
    /// Unproven transactions are recorded in `unproven_txids` and all of their inputs are
    /// traversed recursively.
    pub fn closure_unproven_and_missing(&self, root_txids: &[String]) -> (Vec<String>, Vec<String>) {
        let mut visited: HashSet<String> = HashSet::new();
        let mut stack: Vec<String> = root_txids
            .iter()
            .map(|id| id.trim().to_ascii_lowercase())
            .filter(|id| !id.is_empty())
            .collect();
        let mut unproven = Vec::new();
        let mut missing = Vec::new();
        while let Some(cur) = stack.pop() {
            if !visited.insert(cur.clone()) {
                continue;
            }
            let Some(entry) = self.txs.get(&cur) else {
                missing.push(cur);
                continue;
            };
            if entry.is_txid_only || entry.tx.is_none() {
                missing.push(cur);
                continue;
            }
            if self.has_matching_bump(&cur) {
                continue;
            }
            unproven.push(cur.clone());
            if let Some(tx) = entry.tx.as_ref() {
                for inp in &tx.inputs {
                    let prev = inp.prev_txid.trim().to_ascii_lowercase();
                    if !visited.contains(&prev) {
                        stack.push(prev);
                    }
                }
            }
        }
        (unproven, missing)
    }

    /// Return `(frontier_unproven_txids, missing_or_txid_only_txids)` in the dependency closure
    /// of `root_txids`.
    ///
    /// Proven transactions (those with a matching BUMP) terminate traversal.
    /// `missing` contains every deduplicated referenced txid absent from `self.txs` or stored as
    /// `txid_only`. `frontier_unproven` contains only unproven transactions that directly reference
    /// at least one missing/txid-only input: upgrading a confirmed frontier tx to BEEF prunes its
    /// missing subtree, whereas descendants of an unconfirmed frontier tx cannot be confirmed
    /// (Bitcoin DAG monotonicity).
    pub fn closure_frontier_and_missing(
        &self,
        root_txids: &[String],
    ) -> (Vec<String>, Vec<String>) {
        let mut visited: HashSet<String> = HashSet::new();
        let mut stack: Vec<String> = root_txids
            .iter()
            .map(|id| id.trim().to_ascii_lowercase())
            .filter(|id| !id.is_empty())
            .collect();
        let mut frontier_unproven = Vec::new();
        let mut missing = Vec::new();
        let mut missing_seen: HashSet<String> = HashSet::new();

        while let Some(cur) = stack.pop() {
            if !visited.insert(cur.clone()) {
                continue;
            }
            let Some(entry) = self.txs.get(&cur) else {
                if missing_seen.insert(cur.clone()) {
                    missing.push(cur);
                }
                continue;
            };
            if entry.is_txid_only || entry.tx.is_none() {
                if missing_seen.insert(cur.clone()) {
                    missing.push(cur);
                }
                continue;
            }
            if self.has_matching_bump(&cur) {
                continue;
            }
            if let Some(tx) = entry.tx.as_ref() {
                let mut has_missing_input = false;
                for inp in &tx.inputs {
                    let prev = inp.prev_txid.trim().to_ascii_lowercase();
                    let prev_present = self
                        .txs
                        .get(&prev)
                        .is_some_and(|e| !e.is_txid_only && e.tx.is_some());
                    if !prev_present {
                        has_missing_input = true;
                        if missing_seen.insert(prev.clone()) {
                            missing.push(prev);
                        }
                    } else if !visited.contains(&prev) {
                        stack.push(prev);
                    }
                }
                if has_missing_input {
                    frontier_unproven.push(cur);
                }
            }
        }
        (frontier_unproven, missing)
    }

    /// Project `self` to a plain (non-atomic) BEEF v2 containing ONLY the exact dependency
    /// closure of `root_txids` (stopping at any tx with a matching BUMP), dropping any
    /// `txid_only` stubs, unreachable transactions, and unused BUMPs, and ensuring every
    /// included proven tx has `leaf.txid = true` in its remapped BUMP.
    pub fn prune_for_roots(&self, root_txids: &[String]) -> Result<Beef, BitcoinError> {
        let mut included: HashSet<String> = HashSet::new();
        let mut stack: Vec<String> = root_txids
            .iter()
            .map(|id| id.trim().to_ascii_lowercase())
            .filter(|id| !id.is_empty())
            .collect();
        if stack.is_empty() {
            return Err(BitcoinError::SpvFailed("no root txids to prune".into()));
        }
        while let Some(cur) = stack.pop() {
            if !included.insert(cur.clone()) {
                continue;
            }
            let entry = self.txs.get(&cur).ok_or_else(|| {
                BitcoinError::SpvFailed(format!("missing tx {cur} in provenance closure"))
            })?;
            if entry.is_txid_only || entry.tx.is_none() {
                return Err(BitcoinError::SpvFailed(format!(
                    "txid-only stub {cur} in provenance closure"
                )));
            }
            if self.has_matching_bump(&cur) {
                continue;
            }
            if let Some(tx) = entry.tx.as_ref() {
                for inp in &tx.inputs {
                    let prev = inp.prev_txid.trim().to_ascii_lowercase();
                    if !included.contains(&prev) {
                        stack.push(prev);
                    }
                }
            }
        }

        let mut sorted_ids: Vec<String> = included.into_iter().collect();
        sorted_ids.sort_unstable();

        let mut bump_map: HashMap<usize, usize> = HashMap::new();
        let mut bumps: Vec<Bump> = Vec::new();
        let mut txs = HashMap::with_capacity(sorted_ids.len());
        for txid in sorted_ids {
            let entry = &self.txs[&txid];
            let mapped_bump = if self.has_matching_bump(&txid) {
                let old_idx = entry.bump_index.unwrap();
                let new_idx = *bump_map.entry(old_idx).or_insert_with(|| {
                    let next = bumps.len();
                    bumps.push(self.bumps[old_idx].clone());
                    next
                });
                if let Ok(raw) = txid_raw(&txid) {
                    let target_le = reverse_32(raw);
                    if let Some(level0) = bumps[new_idx].path.first_mut() {
                        for leaf in level0.iter_mut() {
                            if leaf.hash == Some(target_le) {
                                leaf.txid = true;
                            }
                        }
                    }
                }
                Some(new_idx)
            } else {
                None
            };
            txs.insert(
                txid,
                BeefTx {
                    txid: entry.txid.clone(),
                    tx: entry.tx.clone(),
                    bump_index: mapped_bump,
                    is_txid_only: false,
                },
            );
        }

        Ok(Beef {
            atomic_txid: None,
            bumps,
            txs,
        })
    }

    /// Structural BEEF validation matching `@bsv/sdk` `Beef.verifyValid(allowTxidOnly)`.
    pub fn verify_structural(
        &self,
        allow_txid_only: bool,
    ) -> Result<HashMap<u64, String>, BitcoinError> {
        if self.txs.is_empty() {
            return Err(BitcoinError::SpvFailed("empty BEEF".into()));
        }

        let mut roots: HashMap<u64, String> = HashMap::new();
        for bump in &self.bumps {
            let Some(level0) = bump.path.first() else {
                return Err(BitcoinError::InvalidBump("empty BUMP path".into()));
            };
            for leaf in level0 {
                if !leaf.txid {
                    continue;
                }
                let Some(h) = leaf.hash else {
                    continue;
                };
                let txid_hex = encode_hex(&reverse_32(h));
                let root = bump.compute_merkle_root(&txid_hex)?;
                if let Some(prev) = roots.get(&bump.block_height) {
                    if prev != &root {
                        return Err(BitcoinError::SpvFailed(format!(
                            "conflicting merkle roots at block height {}",
                            bump.block_height
                        )));
                    }
                } else {
                    roots.insert(bump.block_height, root);
                }
            }
        }

        let mut valid: HashSet<String> = HashSet::new();
        let mut unproven: Vec<String> = Vec::new();
        for (txid, entry) in &self.txs {
            if entry.is_txid_only || entry.tx.is_none() {
                if !allow_txid_only {
                    return Err(BitcoinError::SpvFailed(format!(
                        "txid-only entry not allowed: {txid}"
                    )));
                }
                valid.insert(txid.clone());
                continue;
            }
            if let Some(idx) = entry.bump_index {
                if idx >= self.bumps.len() || !self.has_matching_bump(txid) {
                    return Err(BitcoinError::SpvFailed(format!(
                        "invalid bump_index {idx} for tx {txid}"
                    )));
                }
                let bump = &self.bumps[idx];
                let root = bump.compute_merkle_root(txid)?;
                if let Some(prev) = roots.get(&bump.block_height) {
                    if prev != &root {
                        return Err(BitcoinError::SpvFailed(format!(
                            "conflicting merkle roots at block height {}",
                            bump.block_height
                        )));
                    }
                } else {
                    roots.insert(bump.block_height, root);
                }
                valid.insert(txid.clone());
            } else {
                unproven.push(txid.clone());
            }
        }

        unproven.sort_unstable();
        let mut progress = true;
        while progress && !unproven.is_empty() {
            progress = false;
            let mut next = Vec::new();
            for txid in unproven {
                let tx = self.txs[&txid].tx.as_ref().unwrap();
                let all_inputs_valid = !tx.inputs.is_empty()
                    && tx
                        .inputs
                        .iter()
                        .all(|inp| valid.contains(&inp.prev_txid.trim().to_ascii_lowercase()));
                if all_inputs_valid {
                    valid.insert(txid);
                    progress = true;
                } else {
                    next.push(txid);
                }
            }
            unproven = next;
        }

        if let Some(bad) = unproven.first() {
            return Err(BitcoinError::SpvFailed(format!(
                "unproven tx {bad} has missing or unverified inputs"
            )));
        }

        Ok(roots)
    }

    /// Deterministic topological order: every in-bundle parent precedes its children.
    fn parents_first_order(&self) -> Vec<&str> {
        let mut ids: Vec<&str> = self.txs.keys().map(String::as_str).collect();
        ids.sort_unstable();
        let mut done: HashSet<&str> = HashSet::new();
        let mut order = Vec::with_capacity(ids.len());
        for id in ids {
            self.visit_parents_first(id, &mut done, &mut order);
        }
        order
    }

    fn visit_parents_first<'a>(
        &'a self,
        id: &'a str,
        done: &mut HashSet<&'a str>,
        order: &mut Vec<&'a str>,
    ) {
        if !done.insert(id) {
            return;
        }
        if let Some(tx) = self.txs.get(id).and_then(|e| e.tx.as_ref()) {
            // Proven txs need no ancestry, but ordering their in-bundle parents first is harmless.
            for inp in &tx.inputs {
                if let Some((pid, _)) = self.txs.get_key_value(inp.prev_txid.as_str()) {
                    self.visit_parents_first(pid.as_str(), done, order);
                }
            }
        }
        order.push(id);
    }

    pub fn find_bump(&self, txid: &str) -> Option<&Bump> {
        let entry = self.txs.get(&txid.trim().to_ascii_lowercase())?;
        let idx = entry.bump_index?;
        self.bumps.get(idx)
    }

    /// Recursively SPV-verify `subject_txid` against PoW-verified block headers.
    /// A transaction is valid iff:
    /// - It carries a BUMP verified against a self-proving block header at `bump.block_height`, OR
    /// - Every one of its inputs has its parent transaction present in `self` and recursively valid
    ///   (and unconfirmed txs satisfy BRC-67 finality).
    pub fn verify_spv<F>(&self, subject_txid: &str, get_header: &F) -> Result<(), BitcoinError>
    where
        F: Fn(u64) -> Option<BlockHeader>,
    {
        let mut visited = HashSet::new();
        self.verify_tx_recursive(&subject_txid.trim().to_ascii_lowercase(), get_header, &mut visited)
    }

    fn verify_tx_recursive<F>(
        &self,
        txid: &str,
        get_header: &F,
        visited: &mut HashSet<String>,
    ) -> Result<(), BitcoinError>
    where
        F: Fn(u64) -> Option<BlockHeader>,
    {
        if !visited.insert(txid.to_string()) {
            return Ok(());
        }
        let entry = self
            .txs
            .get(txid)
            .ok_or_else(|| BitcoinError::SpvFailed(format!("missing tx {txid} in BEEF")))?;
        if let Some(bump_idx) = entry.bump_index {
            let bump = self
                .bumps
                .get(bump_idx)
                .ok_or_else(|| BitcoinError::InvalidBump("bump_index out of range".into()))?;
            let header = get_header(bump.block_height).ok_or_else(|| {
                BitcoinError::SpvFailed(format!("missing header for height {}", bump.block_height))
            })?;
            bump.verify_against_header(txid, &header)?;
            return Ok(());
        }
        let tx = entry
            .tx
            .as_ref()
            .ok_or_else(|| BitcoinError::SpvFailed(format!("txid-only stub {txid} has no proof")))?;
        if !tx.is_final() {
            return Err(BitcoinError::SpvFailed(format!(
                "unconfirmed tx {txid} is not final (BRC-67)"
            )));
        }
        if tx.inputs.is_empty() {
            return Err(BitcoinError::SpvFailed(format!(
                "unproven tx {txid} has no inputs"
            )));
        }
        for inp in &tx.inputs {
            self.verify_tx_recursive(&inp.prev_txid, get_header, visited)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bump::BumpLeaf;
    use crate::tx::{TxInput, TxOutput};
    use crate::write_varint;

    #[test]
    fn parses_beef_v2_and_atomic_beef_and_rejects_unproven_unfinal_tx() {
        let tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "11".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x51],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 1,
                locking_script: vec![0x76, 0xa9],
            }],
            lock_time: 0,
        };
        let tx_bytes = tx.to_bytes().unwrap();
        let txid_internal = tx.txid_internal_bytes().unwrap();
        let txid_hex = tx.txid_hex().unwrap();

        let bump = Bump {
            block_height: 0,
            path: vec![vec![BumpLeaf {
                offset: 0,
                hash: Some(txid_internal),
                txid: true,
                duplicate: false,
            }]],
        };
        let bump_bytes = bump.to_bytes();

        // Build AtomicBEEF(v2) manually.
        let mut raw = Vec::new();
        raw.extend_from_slice(&ATOMIC_BEEF_PREFIX);
        raw.extend_from_slice(&txid_internal);
        raw.extend_from_slice(&BEEF_V2_MAGIC);
        write_varint(&mut raw, 1); // 1 bump
        raw.extend_from_slice(&bump_bytes);
        write_varint(&mut raw, 1); // 1 tx
        raw.push(1); // format=1 (raw tx + bump index)
        write_varint(&mut raw, 0); // bump index 0
        raw.extend_from_slice(&tx_bytes);

        let parsed = Beef::from_bytes(&raw).unwrap();
        assert_eq!(parsed.atomic_txid.as_deref(), Some(txid_hex.as_str()));
        assert!(parsed.find_tx(&txid_hex).is_some());
        assert!(parsed.find_bump(&txid_hex).is_some());

        // Serializer reproduces the hand-built wire bytes exactly.
        assert_eq!(parsed.to_atomic_bytes(&txid_hex).unwrap(), raw);

        // Child spending the proven parent: parents-first order, EF, and round-trip.
        let child = Transaction {
            version: 1,
            inputs: vec![crate::tx::TxInput {
                prev_txid: txid_hex.clone(),
                prev_vout: 0,
                unlocking_script: vec![0x51],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 1,
                locking_script: vec![0x6a],
            }],
            lock_time: 0,
        };
        let mut bundle = parsed.clone();
        let child_id = bundle.merge_raw_tx(&child.to_bytes().unwrap()).unwrap();
        let atomic = bundle.to_atomic_bytes(&child_id).unwrap();
        let back = Beef::from_bytes(&atomic).unwrap();
        assert_eq!(back.atomic_txid.as_deref(), Some(child_id.as_str()));
        assert_eq!(back.txs.len(), 2);
        assert!(back.find_bump(&txid_hex).is_some());
        let parent_pos = atomic
            .windows(tx_bytes.len())
            .position(|w| w == tx_bytes.as_slice())
            .unwrap();
        let child_pos = atomic
            .windows(child.to_bytes().unwrap().len())
            .position(|w| w == child.to_bytes().unwrap().as_slice())
            .unwrap();
        assert!(parent_pos < child_pos);
        let ef = back.ef_bytes_for(&child_id).unwrap();
        assert_eq!(&ef[4..10], &[0, 0, 0, 0, 0, 0xef]);
        assert!(bundle.to_atomic_bytes(&"00".repeat(32)).is_err());
    }

    fn make_bump_for(tx: &Transaction, block_height: u64) -> Bump {
        Bump {
            block_height,
            path: vec![vec![BumpLeaf {
                offset: 0,
                hash: Some(tx.txid_internal_bytes().unwrap()),
                txid: true,
                duplicate: false,
            }]],
        }
    }

    #[test]
    fn to_atomic_bytes_prunes_unreachable_provenance_and_unused_bumps() {
        let origin = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "aa".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x51],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 1,
                locking_script: vec![0x76, 0xa9],
            }],
            lock_time: 0,
        };
        let origin_id = origin.txid_hex().unwrap();

        let tip = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: origin_id.clone(),
                prev_vout: 0,
                unlocking_script: vec![0x52],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 1,
                locking_script: vec![0x76, 0xa9],
            }],
            lock_time: 0,
        };
        let tip_id = tip.txid_hex().unwrap();

        let funding = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "bb".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x53],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 5000,
                locking_script: vec![0x76, 0xa9],
            }],
            lock_time: 0,
        };
        let funding_id = funding.txid_hex().unwrap();

        let listing = Transaction {
            version: 1,
            inputs: vec![
                TxInput {
                    prev_txid: tip_id.clone(),
                    prev_vout: 0,
                    unlocking_script: vec![0x54],
                    sequence: 0xffff_ffff,
                },
                TxInput {
                    prev_txid: funding_id.clone(),
                    prev_vout: 0,
                    unlocking_script: vec![0x55],
                    sequence: 0xffff_ffff,
                },
            ],
            outputs: vec![TxOutput {
                satoshis: 1,
                locking_script: vec![0x76, 0xa9],
            }],
            lock_time: 0,
        };
        let listing_id = listing.txid_hex().unwrap();

        // Build a merged BEEF containing full provenance (origin -> tip) + funding + listing.
        let mut merged = Beef::default();
        merged.bumps.push(make_bump_for(&origin, 100));
        merged.bumps.push(make_bump_for(&tip, 101));
        merged.bumps.push(make_bump_for(&funding, 102));
        merged.txs.insert(origin_id.clone(), BeefTx { txid: origin_id.clone(), tx: Some(origin), bump_index: Some(0), is_txid_only: false });
        merged.txs.insert(tip_id.clone(), BeefTx { txid: tip_id.clone(), tx: Some(tip), bump_index: Some(1), is_txid_only: false });
        merged.txs.insert(funding_id.clone(), BeefTx { txid: funding_id.clone(), tx: Some(funding), bump_index: Some(2), is_txid_only: false });
        merged.merge_raw_tx(&listing.to_bytes().unwrap()).unwrap();

        let atomic = merged.to_atomic_bytes(&listing_id).unwrap();
        let back = Beef::from_bytes(&atomic).unwrap();
        assert_eq!(back.atomic_txid.as_deref(), Some(listing_id.as_str()));
        // Provenance ancestor `origin` beyond proven `tip` MUST be pruned for BRC-95 isAtomic().
        assert_eq!(back.txs.len(), 3);
        assert!(back.find_tx(&origin_id).is_none());
        assert!(back.find_tx(&tip_id).is_some());
        assert!(back.find_tx(&funding_id).is_some());
        assert!(back.find_tx(&listing_id).is_some());
        // Only bumps for tip and funding remain, remapped cleanly.
        assert_eq!(back.bumps.len(), 2);
        assert!(back.has_matching_bump(&tip_id));
        assert!(back.has_matching_bump(&funding_id));
    }

    #[test]
    fn fill_missing_inputs_as_txid_only_completes_unproven_parents() {
        let gp_txid = "cc".repeat(32);
        let tip = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "dd".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x51],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 1,
                locking_script: vec![0x76, 0xa9],
            }],
            lock_time: 0,
        };
        let tip_id = tip.txid_hex().unwrap();

        let unproven_funding = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: gp_txid.clone(),
                prev_vout: 0,
                unlocking_script: vec![0x52],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 5000,
                locking_script: vec![0x76, 0xa9],
            }],
            lock_time: 0,
        };
        let funding_id = unproven_funding.txid_hex().unwrap();

        let listing = Transaction {
            version: 1,
            inputs: vec![
                TxInput {
                    prev_txid: tip_id.clone(),
                    prev_vout: 0,
                    unlocking_script: vec![0x53],
                    sequence: 0xffff_ffff,
                },
                TxInput {
                    prev_txid: funding_id.clone(),
                    prev_vout: 0,
                    unlocking_script: vec![0x54],
                    sequence: 0xffff_ffff,
                },
            ],
            outputs: vec![TxOutput {
                satoshis: 1,
                locking_script: vec![0x76, 0xa9],
            }],
            lock_time: 0,
        };
        let listing_id = listing.txid_hex().unwrap();

        let mut bundle = Beef::default();
        bundle.bumps.push(make_bump_for(&tip, 200));
        bundle.txs.insert(tip_id.clone(), BeefTx { txid: tip_id.clone(), tx: Some(tip), bump_index: Some(0), is_txid_only: false });
        bundle.merge_raw_tx(&unproven_funding.to_bytes().unwrap()).unwrap();
        bundle.merge_raw_tx(&listing.to_bytes().unwrap()).unwrap();

        bundle.fill_missing_inputs_as_txid_only(&listing_id);
        let atomic = bundle.to_atomic_bytes(&listing_id).unwrap();
        let back = Beef::from_bytes(&atomic).unwrap();
        assert_eq!(back.txs.len(), 4);
        let gp = back.txs.get(&gp_txid).expect("grandparent txid-only stub");
        assert!(gp.is_txid_only);
        assert!(gp.tx.is_none());
        assert!(back.find_tx(&funding_id).is_some());
        assert!(back.find_tx(&tip_id).is_some());
        assert!(back.ef_bytes_for(&listing_id).is_ok());
        assert!(back.verify_structural(true).is_ok());
        assert!(back.verify_structural(false).is_err());
    }

    #[test]
    fn prune_for_roots_drops_txid_only_and_dangling_txs_and_passes_verify_structural_false() {
        let origin = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "aa".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x51],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 1,
                locking_script: vec![0x00, 0x63, 3, b'o', b'r', b'd', 0x51, 1, b'a', 0x00, 1, b'b', 0x68],
            }],
            lock_time: 0,
        };
        let origin_id = origin.txid_hex().unwrap();

        let preceding_fund = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "bb".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x52],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 500,
                locking_script: vec![0x76, 0xa9],
            }],
            lock_time: 0,
        };
        let preceding_fund_id = preceding_fund.txid_hex().unwrap();

        // Confirmed hop: vin 0 = preceding_fund (500), vin 1 = origin (1) -> vout 0 = 500, vout 1 = 1.
        let mid = Transaction {
            version: 1,
            inputs: vec![
                TxInput {
                    prev_txid: preceding_fund_id.clone(),
                    prev_vout: 0,
                    unlocking_script: vec![0x53],
                    sequence: 0xffff_ffff,
                },
                TxInput {
                    prev_txid: origin_id.clone(),
                    prev_vout: 0,
                    unlocking_script: vec![0x54],
                    sequence: 0xffff_ffff,
                },
            ],
            outputs: vec![
                TxOutput { satoshis: 500, locking_script: vec![0x76, 0xa9] },
                TxOutput { satoshis: 1, locking_script: vec![0x76, 0xa9] },
            ],
            lock_time: 0,
        };
        let mid_id = mid.txid_hex().unwrap();

        let tip_fund = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "cc".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x55],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput { satoshis: 1000, locking_script: vec![0x76, 0xa9] }],
            lock_time: 0,
        };
        let tip_fund_id = tip_fund.txid_hex().unwrap();

        // Unconfirmed tip: vin 0 = mid.1 (1 sat), vin 1 = tip_fund (1000 sats).
        let tip = Transaction {
            version: 1,
            inputs: vec![
                TxInput {
                    prev_txid: mid_id.clone(),
                    prev_vout: 1,
                    unlocking_script: vec![0x56],
                    sequence: 0xffff_ffff,
                },
                TxInput {
                    prev_txid: tip_fund_id.clone(),
                    prev_vout: 0,
                    unlocking_script: vec![0x57],
                    sequence: 0xffff_ffff,
                },
            ],
            outputs: vec![
                TxOutput { satoshis: 1, locking_script: vec![0x76, 0xa9] },
                TxOutput { satoshis: 900, locking_script: vec![0x76, 0xa9] },
            ],
            lock_time: 0,
        };
        let tip_id = tip.txid_hex().unwrap();

        // Unrelated dangling unproven tx and a txid-only stub that would fail verifyValid(false).
        let dangling = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "dd".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x58],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput { satoshis: 42, locking_script: vec![0x51] }],
            lock_time: 0,
        };
        let dangling_id = dangling.txid_hex().unwrap();
        let stub_id = "ee".repeat(32);

        let mut dirty = Beef::default();
        // Mark origin bump with txid=false initially to verify prune_for_roots fixes it.
        let mut origin_bump = make_bump_for(&origin, 100);
        origin_bump.path[0][0].txid = false;
        dirty.bumps.push(origin_bump);
        dirty.bumps.push(make_bump_for(&preceding_fund, 101));
        dirty.bumps.push(make_bump_for(&mid, 102));
        dirty.bumps.push(make_bump_for(&tip_fund, 103));
        dirty.bumps.push(make_bump_for(&dangling, 104)); // unused once dangling is dropped
        dirty.txs.insert(origin_id.clone(), BeefTx { txid: origin_id.clone(), tx: Some(origin), bump_index: Some(0), is_txid_only: false });
        dirty.txs.insert(preceding_fund_id.clone(), BeefTx { txid: preceding_fund_id.clone(), tx: Some(preceding_fund), bump_index: Some(1), is_txid_only: false });
        dirty.txs.insert(mid_id.clone(), BeefTx { txid: mid_id.clone(), tx: Some(mid), bump_index: Some(2), is_txid_only: false });
        dirty.txs.insert(tip_fund_id.clone(), BeefTx { txid: tip_fund_id.clone(), tx: Some(tip_fund), bump_index: Some(3), is_txid_only: false });
        dirty.merge_raw_tx(&tip.to_bytes().unwrap()).unwrap();
        dirty.merge_raw_tx(&dangling.to_bytes().unwrap()).unwrap();
        dirty.txs.insert(stub_id.clone(), BeefTx { txid: stub_id.clone(), tx: None, bump_index: None, is_txid_only: true });

        // Before pruning: dirty fails verify_structural(false) due to txid-only stub and dangling unproven tx.
        assert!(dirty.verify_structural(false).is_err());

        let roots = crate::brc150::required_lineage_txids(&format!("{tip_id}.0"), &dirty, 32);
        assert!(roots.contains(&tip_id));
        assert!(roots.contains(&mid_id));
        assert!(roots.contains(&preceding_fund_id));
        assert!(roots.contains(&origin_id));

        let pruned = dirty.prune_for_roots(&roots).expect("prune");
        assert!(pruned.atomic_txid.is_none());
        assert!(pruned.find_tx(&dangling_id).is_none());
        assert!(!pruned.txs.contains_key(&stub_id));
        // Unconfirmed tip pulls in tip_fund automatically.
        assert!(pruned.find_tx(&tip_fund_id).is_some());
        assert_eq!(pruned.txs.len(), 5);
        assert_eq!(pruned.bumps.len(), 4);
        // Origin BUMP leaf now has txid=true.
        let origin_b = pruned.find_bump(&origin_id).unwrap();
        assert!(origin_b.path[0][0].txid);

        let bytes = pruned.to_bytes().unwrap();
        let reparsed = Beef::from_bytes(&bytes).unwrap();
        assert!(reparsed.verify_structural(false).is_ok());
    }

    #[test]
    fn closure_frontier_and_missing_targets_only_boundary_unproven_txs() {
        let missing_base = "aa".repeat(32);
        let mut prev_id = missing_base.clone();
        let mut chain_ids = Vec::new();
        let mut beef = Beef::default();

        // Build a 10-tx unconfirmed chain on top of a missing confirmed base.
        for i in 0u8..10 {
            let tx = Transaction {
                version: 1,
                inputs: vec![TxInput {
                    prev_txid: prev_id.clone(),
                    prev_vout: 0,
                    unlocking_script: vec![i],
                    sequence: 0xffff_ffff,
                }],
                outputs: vec![TxOutput {
                    satoshis: 1000,
                    locking_script: vec![0x51],
                }],
                lock_time: 0,
            };
            let id = beef.merge_raw_tx(&tx.to_bytes().unwrap()).unwrap();
            chain_ids.push(id.clone());
            prev_id = id;
        }

        let tip_id = chain_ids.last().unwrap().clone();
        let frontier_id = chain_ids.first().unwrap().clone();

        // Full closure lists all 10 unproven txs, but frontier lists ONLY the boundary tx.
        let (all_unproven, all_missing) = beef.closure_unproven_and_missing(&[tip_id.clone()]);
        assert_eq!(all_unproven.len(), 10);
        assert_eq!(all_missing, vec![missing_base.clone()]);

        let (frontier, missing) = beef.closure_frontier_and_missing(&[tip_id.clone()]);
        assert_eq!(frontier, vec![frontier_id.clone()]);
        assert_eq!(missing, vec![missing_base]);

        // Once the frontier tx gets a matching BUMP, both frontier and missing become empty.
        let frontier_tx = beef.find_tx(&frontier_id).unwrap().clone();
        beef.bumps.push(make_bump_for(&frontier_tx, 500));
        beef.link_matching_bumps();
        let (frontier2, missing2) = beef.closure_frontier_and_missing(&[tip_id]);
        assert!(frontier2.is_empty());
        assert!(missing2.is_empty());
    }
}
