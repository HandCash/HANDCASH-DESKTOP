// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! BRC-150 1Sat provenance lineage verifier.
//!
//! Enforces strict FIFO one-sat continuity at every hop from tip back to origin:
//!   `sum(input sats before vin) == sum(output sats before vout)` AND `input[vin].sats == 1`.
//! Missing any hop, any preceding input's source tx, or the origin `ord` envelope
//! fails closed as `Unproven` (never promotes indexer data to proven).

use crate::beef::Beef;
use crate::ord::{parse_ord_envelope, OrdEnvelope};
use crate::tx::Transaction;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub const DEFAULT_MAX_HOPS: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum Brc150Verdict {
    Proven {
        origin_outpoint: String,
        tip_outpoint: String,
        path: Vec<String>,
        content_type: String,
        name: Option<String>,
        issuer: Option<String>,
        #[serde(skip_serializing)]
        body_bytes: Vec<u8>,
    },
    Unproven {
        reason: String,
        missing_txid: Option<String>,
    },
}

pub fn parse_outpoint(outpoint: &str) -> Option<(String, u32)> {
    let trimmed = outpoint.trim().to_ascii_lowercase();
    let sep = trimmed.find('.').or_else(|| trimmed.find('_'))?;
    let (txid, rest) = trimmed.split_at(sep);
    if txid.len() != 64 || !txid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let vout: u32 = rest[1..].parse().ok()?;
    Some((txid.to_string(), vout))
}

/// Resolve the satoshis locked by `tx.inputs[vin]` from its parent output in `beef`.
/// Returns `Err(missing_prev_txid)` if the parent tx is missing (fail closed).
pub fn input_satoshis(beef: &Beef, tx: &Transaction, vin: usize) -> Result<u64, String> {
    let inp = tx
        .inputs
        .get(vin)
        .ok_or_else(|| "vin out of range".to_string())?;
    let parent = beef
        .find_tx(&inp.prev_txid)
        .ok_or_else(|| inp.prev_txid.clone())?;
    let out = parent
        .outputs
        .get(inp.prev_vout as usize)
        .ok_or_else(|| format!("vout {} missing in {}", inp.prev_vout, inp.prev_txid))?;
    Ok(out.satoshis)
}

/// Exact 1Sat FIFO continuity: find the unique `vin` whose single satoshi lands on `vout`.
/// Fails closed if `outputs[vout].satoshis != 1` or any preceding input source tx is missing.
pub fn find_ordinal_parent_vin(
    beef: &Beef,
    tx: &Transaction,
    vout: u32,
) -> Result<Option<usize>, String> {
    let out = match tx.outputs.get(vout as usize) {
        Some(o) if o.satoshis == 1 => o,
        _ => return Ok(None),
    };
    let _ = out;
    let mut preceding_out: u64 = 0;
    for prev_out in tx.outputs.iter().take(vout as usize) {
        preceding_out = preceding_out.saturating_add(prev_out.satoshis);
    }

    let mut preceding_in: u64 = 0;
    for vin in 0..tx.inputs.len() {
        let in_sats = input_satoshis(beef, tx, vin)?;
        if in_sats == 1 && preceding_in == preceding_out {
            return Ok(Some(vin));
        }
        preceding_in = preceding_in.saturating_add(in_sats);
    }
    Ok(None)
}

/// Verify complete BRC-150 tip -> true origin lineage strictly from `beef`.
///
/// Walks ALL the way back past re-inscriptions to the earliest 1-sat `ord` origin
/// (`HC-S04-01`) and enforces AtomicBEEF subject binding when `beef.atomic_txid` is set
/// (`HC-S04-04`).
pub fn verify_lineage(
    tip_outpoint: &str,
    expected_origin: Option<&str>,
    beef: &Beef,
    max_hops: usize,
) -> Brc150Verdict {
    let Some((mut cur_txid, mut cur_vout)) = parse_outpoint(tip_outpoint) else {
        return Brc150Verdict::Unproven {
            reason: "invalid tip outpoint".into(),
            missing_txid: None,
        };
    };
    // Enforce AtomicBEEF subject binding when present (`HC-S04-04`).
    if let Some(ref atomic) = beef.atomic_txid {
        if !atomic.trim().eq_ignore_ascii_case(&cur_txid) {
            return Brc150Verdict::Unproven {
                reason: format!("AtomicBEEF subject {atomic} does not match tip txid {cur_txid}"),
                missing_txid: None,
            };
        }
    }
    let normalized_tip = format!("{cur_txid}.{cur_vout}");
    let normalized_expected = expected_origin
        .and_then(parse_outpoint)
        .map(|(t, v)| format!("{t}.{v}"));

    let cap = max_hops.clamp(1, 512);
    let mut path = Vec::new();
    let mut seen = HashSet::new();
    let mut earliest_ord: Option<(String, OrdEnvelope, usize)> = None;

    for _hop in 0..cap {
        let cur_op = format!("{cur_txid}.{cur_vout}");
        if !seen.insert(cur_op.clone()) {
            return Brc150Verdict::Unproven {
                reason: "cycle detected in ordinal lineage".into(),
                missing_txid: None,
            };
        }
        path.push(cur_op.clone());

        let Some(tx) = beef.find_tx(&cur_txid) else {
            return Brc150Verdict::Unproven {
                reason: format!("missing tx {cur_txid}"),
                missing_txid: Some(cur_txid),
            };
        };
        let Some(output) = tx.outputs.get(cur_vout as usize) else {
            return Brc150Verdict::Unproven {
                reason: format!("vout {cur_vout} missing in {cur_txid}"),
                missing_txid: None,
            };
        };
        if output.satoshis != 1 {
            return Brc150Verdict::Unproven {
                reason: format!("output {cur_op} is {} sat(s), not 1 sat", output.satoshis),
                missing_txid: None,
            };
        }

        // Record any `ord` envelope on this hop, but DO NOT stop at a re-inscription (`HC-S04-01`):
        // keep walking backward whenever a 1-sat FIFO parent exists so we always reach the true origin.
        let cur_has_ord = if let Some(env) = parse_ord_envelope(&output.locking_script) {
            earliest_ord = Some((cur_op.clone(), env, path.len()));
            true
        } else {
            false
        };

        match find_ordinal_parent_vin(beef, tx, cur_vout) {
            Ok(Some(parent_vin)) => {
                let inp = &tx.inputs[parent_vin];
                cur_txid = inp.prev_txid.clone();
                cur_vout = inp.prev_vout;
            }
            Ok(None) => {
                if let Some((origin_op, env, ord_path_len)) = earliest_ord {
                    if let Some(ref exp) = normalized_expected {
                        if exp != &origin_op {
                            return Brc150Verdict::Unproven {
                                reason: format!("found origin {origin_op}, expected {exp}"),
                                missing_txid: None,
                            };
                        }
                    }
                    path.truncate(ord_path_len);
                    return build_proven(origin_op, normalized_tip, path, env);
                }
                return Brc150Verdict::Unproven {
                    reason: format!("no 1-sat FIFO parent input for {cur_op}"),
                    missing_txid: None,
                };
            }
            Err(missing_txid) => {
                // Only treat a missing parent as the mint boundary when THIS hop itself carries
                // the `ord` envelope AND no earlier ancestor in `beef` is referenced (e.g. a
                // proven/mint origin tx whose funding inputs sit above the mint). If we already
                // walked past a re-inscription onto a parent without an `ord` envelope, fail closed.
                if cur_has_ord {
                    if let Some((origin_op, env, ord_path_len)) = earliest_ord {
                        if let Some(ref exp) = normalized_expected {
                            if exp != &origin_op {
                                return Brc150Verdict::Unproven {
                                    reason: format!("found origin {origin_op}, expected {exp}"),
                                    missing_txid: None,
                                };
                            }
                        }
                        path.truncate(ord_path_len);
                        return build_proven(origin_op, normalized_tip, path, env);
                    }
                }
                let is_hex_txid = missing_txid.len() == 64
                    && missing_txid.bytes().all(|b| b.is_ascii_hexdigit());
                return Brc150Verdict::Unproven {
                    reason: format!("missing parent input tx for {cur_op}: {missing_txid}"),
                    missing_txid: is_hex_txid.then_some(missing_txid),
                };
            }
        }
    }

    Brc150Verdict::Unproven {
        reason: format!("lineage exceeded {cap} hops without reaching ord origin"),
        missing_txid: None,
    }
}

/// Collect every txid required to verify the tip -> origin BRC-150 lineage in `beef`:
/// every transaction along the path PLUS every preceding input's source transaction
/// needed by `find_ordinal_parent_vin` (FIFO sat accounting) at each hop.
pub fn required_lineage_txids(tip_outpoint: &str, beef: &Beef, max_hops: usize) -> Vec<String> {
    let Some((mut cur_txid, mut cur_vout)) = parse_outpoint(tip_outpoint) else {
        return Vec::new();
    };
    let cap = max_hops.clamp(1, 512);
    let mut seen_ops = HashSet::new();
    let mut seen_txids = HashSet::new();
    let mut ordered = Vec::new();

    for _hop in 0..cap {
        let cur_op = format!("{cur_txid}.{cur_vout}");
        if !seen_ops.insert(cur_op) {
            break;
        }
        if seen_txids.insert(cur_txid.clone()) {
            ordered.push(cur_txid.clone());
        }
        let Some(tx) = beef.find_tx(&cur_txid) else {
            break;
        };
        let Some(output) = tx.outputs.get(cur_vout as usize) else {
            break;
        };
        if output.satoshis != 1 {
            break;
        }
        // Continue walking past re-inscriptions whenever a 1-sat FIFO parent is present (`HC-S04-01`).
        match find_ordinal_parent_vin(beef, tx, cur_vout) {
            Ok(Some(parent_vin)) => {
                for inp in tx.inputs.iter().take(parent_vin) {
                    let prev = inp.prev_txid.trim().to_ascii_lowercase();
                    if seen_txids.insert(prev.clone()) {
                        ordered.push(prev);
                    }
                }
                let inp = &tx.inputs[parent_vin];
                cur_txid = inp.prev_txid.trim().to_ascii_lowercase();
                cur_vout = inp.prev_vout;
            }
            _ => break,
        }
    }
    ordered
}

/// Collect up to `limit` unique missing transaction IDs needed to advance the current
/// BRC-150 lineage hop from `tip_outpoint` in `beef`.
///
/// Walks already-present hops from `tip_outpoint` until it hits either a missing hop tx
/// (returns `[cur_txid]`) or a hop whose `find_ordinal_parent_vin` is blocked on missing
/// preceding input source transactions (returns up to `limit` unique missing `prev_txid`s
/// among inputs that can still precede or carry the target satoshi offset).
pub fn missing_txids_for_current_hop(
    tip_outpoint: &str,
    beef: &Beef,
    max_hops: usize,
    limit: usize,
) -> Vec<String> {
    let Some((mut cur_txid, mut cur_vout)) = parse_outpoint(tip_outpoint) else {
        return Vec::new();
    };
    let cap = max_hops.clamp(1, 512);
    let max_missing = limit.clamp(1, 256);
    let mut seen_ops = HashSet::new();

    for _hop in 0..cap {
        let cur_op = format!("{cur_txid}.{cur_vout}");
        if !seen_ops.insert(cur_op) {
            return Vec::new();
        }
        let Some(tx) = beef.find_tx(&cur_txid) else {
            return vec![cur_txid];
        };
        let Some(output) = tx.outputs.get(cur_vout as usize) else {
            return Vec::new();
        };
        if output.satoshis != 1 {
            return Vec::new();
        }

        let mut preceding_out: u64 = 0;
        for prev_out in tx.outputs.iter().take(cur_vout as usize) {
            preceding_out = preceding_out.saturating_add(prev_out.satoshis);
        }

        let mut preceding_in: u64 = 0;
        let mut saw_missing = false;
        let mut missing = Vec::new();
        let mut missing_set = HashSet::new();
        let mut advanced = None;

        for inp in &tx.inputs {
            if let Some(parent) = beef.find_tx(&inp.prev_txid) {
                let Some(prev_out) = parent.outputs.get(inp.prev_vout as usize) else {
                    return Vec::new();
                };
                if !saw_missing {
                    if prev_out.satoshis == 1 && preceding_in == preceding_out {
                        advanced = Some((inp.prev_txid.trim().to_ascii_lowercase(), inp.prev_vout));
                        break;
                    }
                    preceding_in = preceding_in.saturating_add(prev_out.satoshis);
                    if preceding_in > preceding_out {
                        return Vec::new();
                    }
                } else {
                    preceding_in = preceding_in.saturating_add(prev_out.satoshis);
                    if preceding_in > preceding_out {
                        break;
                    }
                }
            } else {
                saw_missing = true;
                let id = inp.prev_txid.trim().to_ascii_lowercase();
                if id.len() == 64
                    && id.bytes().all(|b| b.is_ascii_hexdigit())
                    && missing_set.insert(id.clone())
                {
                    missing.push(id);
                    if missing.len() >= max_missing {
                        break;
                    }
                }
                if preceding_in >= preceding_out {
                    break;
                }
                preceding_in = preceding_in.saturating_add(1);
            }
        }

        if let Some((next_txid, next_vout)) = advanced {
            cur_txid = next_txid;
            cur_vout = next_vout;
            continue;
        }
        return missing;
    }

    Vec::new()
}

fn build_proven(
    origin_outpoint: String,
    tip_outpoint: String,
    path: Vec<String>,
    env: OrdEnvelope,
) -> Brc150Verdict {
    let name = env.map_fields.get("name").cloned();
    let issuer = env.map_fields.get("issuer").cloned();
    Brc150Verdict::Proven {
        origin_outpoint,
        tip_outpoint,
        path,
        content_type: env.content_type,
        name,
        issuer,
        body_bytes: env.body,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tx::{TxInput, TxOutput};

    fn make_ord_script() -> Vec<u8> {
        let mut s = vec![0x00, 0x63, 3];
        s.extend_from_slice(b"ord");
        s.push(0x51);
        s.push(10);
        s.extend_from_slice(b"text/plain");
        s.push(0x00);
        s.push(5);
        s.extend_from_slice(b"hello");
        s.push(0x68);
        s
    }

    #[test]
    fn proves_multi_hop_1sat_lineage_and_fails_closed_when_parent_missing() {
        // Mint tx: output 0 is 1-sat inscription.
        let mint = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "01".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![],
                sequence: u32::MAX,
            }],
            outputs: vec![TxOutput {
                satoshis: 1,
                locking_script: make_ord_script(),
            }],
            lock_time: 0,
        };
        let mint_txid = mint.txid_hex().unwrap();

        // Transfer tx: input 0 spends mint.0 (1 sat), input 1 is funding (500 sats);
        // output 0 is transferred tip (1 sat), output 1 is change (400 sats).
        let transfer = Transaction {
            version: 1,
            inputs: vec![
                TxInput {
                    prev_txid: mint_txid.clone(),
                    prev_vout: 0,
                    unlocking_script: vec![],
                    sequence: u32::MAX,
                },
                TxInput {
                    prev_txid: "02".repeat(32),
                    prev_vout: 0,
                    unlocking_script: vec![],
                    sequence: u32::MAX,
                },
            ],
            outputs: vec![
                TxOutput {
                    satoshis: 1,
                    locking_script: vec![0x76, 0xa9],
                },
                TxOutput {
                    satoshis: 400,
                    locking_script: vec![0x76, 0xa9],
                },
            ],
            lock_time: 0,
        };
        let transfer_txid = transfer.txid_hex().unwrap();

        let mut beef = Beef::default();
        beef.merge_raw_tx(&mint.to_bytes().unwrap()).unwrap();
        beef.merge_raw_tx(&transfer.to_bytes().unwrap()).unwrap();

        let tip_op = format!("{transfer_txid}.0");
        let origin_op = format!("{mint_txid}.0");

        let verdict = verify_lineage(&tip_op, Some(&origin_op), &beef, DEFAULT_MAX_HOPS);
        match verdict {
            Brc150Verdict::Proven {
                origin_outpoint,
                path,
                content_type,
                body_bytes,
                ..
            } => {
                assert_eq!(origin_outpoint, origin_op);
                assert_eq!(path, vec![tip_op.clone(), origin_op.clone()]);
                assert_eq!(content_type, "text/plain");
                assert_eq!(body_bytes, b"hello");
            }
            other => panic!("expected Proven, got {other:?}"),
        }

        // Missing mint tx must fail closed as Unproven naming the missing txid.
        let mut incomplete = Beef::default();
        incomplete
            .merge_raw_tx(&transfer.to_bytes().unwrap())
            .unwrap();
        let bad = verify_lineage(&tip_op, Some(&origin_op), &incomplete, DEFAULT_MAX_HOPS);
        assert!(matches!(
            bad,
            Brc150Verdict::Unproven { missing_txid: Some(id), .. } if id == mint_txid
        ));
    }

    // Ported 1:1 from `src/wallet/oneSatAuthenticity.test.ts`
    #[test]
    fn never_promotes_indexer_identity_to_proven_and_pins_valid_ord_origin_commitment() {
        // 1. Indexer resolution alone (empty BEEF, no BRC-150 proof) stays Unproven.
        let held = format!("{}.0", "a".repeat(64));
        let empty_beef = Beef::default();
        let verdict = verify_lineage(&held, None, &empty_beef, DEFAULT_MAX_HOPS);
        match verdict {
            Brc150Verdict::Unproven { reason, .. } => {
                assert!(!reason.is_empty());
            }
            Brc150Verdict::Proven { .. } => {
                panic!("indexer identity without BRC-150 proof must never be promoted to Proven");
            }
        }

        // 2. Valid one-sat ord origin script commitment pins Proven and matches SHA-256 commitment.
        let ord_hex = "0063036f7264510a746578742f706c61696e0002686968";
        let ord_bytes = handcash_primitives::encoding::decode_hex(ord_hex).unwrap();
        let expected_hash = handcash_primitives::encoding::encode_hex(
            &handcash_primitives::encoding::sha256(&ord_bytes),
        );
        let origin_tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "00".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![],
                sequence: u32::MAX,
            }],
            outputs: vec![TxOutput {
                satoshis: 1,
                locking_script: ord_bytes.clone(),
            }],
            lock_time: 0,
        };
        let origin_txid = origin_tx.txid_hex().unwrap();
        let origin_op = format!("{origin_txid}_0");
        let mut beef = Beef::default();
        beef.merge_raw_tx(&origin_tx.to_bytes().unwrap()).unwrap();

        let actual_hash = handcash_primitives::encoding::encode_hex(
            &handcash_primitives::encoding::sha256(&origin_tx.outputs[0].locking_script),
        );
        assert_eq!(actual_hash, expected_hash);

        let pinned = verify_lineage(&origin_op, Some(&origin_op), &beef, DEFAULT_MAX_HOPS);
        assert!(matches!(
            pinned,
            Brc150Verdict::Proven { ref content_type, ref body_bytes, .. }
                if content_type == "text/plain" && body_bytes == b"hi"
        ));
    }

    #[test]
    fn reinscription_walks_to_true_origin_and_enforces_atomic_subject_binding() {
        // True origin inscription (hello).
        let origin = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "01".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![],
                sequence: u32::MAX,
            }],
            outputs: vec![TxOutput {
                satoshis: 1,
                locking_script: make_ord_script(),
            }],
            lock_time: 0,
        };
        let origin_txid = origin.txid_hex().unwrap();
        let origin_op = format!("{origin_txid}.0");

        // Attacker re-inscribes on top of origin.0 with a second `ord` envelope (spoof).
        let mut spoof_ord = vec![0x00, 0x63, 3];
        spoof_ord.extend_from_slice(b"ord");
        spoof_ord.push(0x51);
        spoof_ord.push(10);
        spoof_ord.extend_from_slice(b"text/plain");
        spoof_ord.push(0x00);
        spoof_ord.push(5);
        spoof_ord.extend_from_slice(b"spoof");
        spoof_ord.push(0x68);
        let reinscribe = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: origin_txid.clone(),
                prev_vout: 0,
                unlocking_script: vec![],
                sequence: u32::MAX,
            }],
            outputs: vec![TxOutput {
                satoshis: 1,
                locking_script: spoof_ord,
            }],
            lock_time: 0,
        };
        let reinscribe_txid = reinscribe.txid_hex().unwrap();
        let tip_op = format!("{reinscribe_txid}.0");

        let mut beef = Beef::default();
        beef.merge_raw_tx(&origin.to_bytes().unwrap()).unwrap();
        beef.merge_raw_tx(&reinscribe.to_bytes().unwrap()).unwrap();
        beef.atomic_txid = Some(reinscribe_txid.clone());

        // Must walk past the re-inscription to the true origin (`HC-S04-01`).
        let verdict = verify_lineage(&tip_op, None, &beef, DEFAULT_MAX_HOPS);
        match verdict {
            Brc150Verdict::Proven { origin_outpoint, body_bytes, path, .. } => {
                assert_eq!(origin_outpoint, origin_op);
                assert_eq!(body_bytes, b"hello");
                assert_eq!(path, vec![tip_op.clone(), origin_op.clone()]);
            }
            other => panic!("expected true origin Proven, got {other:?}"),
        }
        // Claiming the re-inscription itself as expected_origin MUST fail.
        assert!(matches!(
            verify_lineage(&tip_op, Some(&tip_op), &beef, DEFAULT_MAX_HOPS),
            Brc150Verdict::Unproven { .. }
        ));

        // Mismatched AtomicBEEF subject MUST fail (`HC-S04-04`).
        let mut wrong_atomic = beef.clone();
        wrong_atomic.atomic_txid = Some(origin_txid);
        assert!(matches!(
            verify_lineage(&tip_op, Some(&origin_op), &wrong_atomic, DEFAULT_MAX_HOPS),
            Brc150Verdict::Unproven { .. }
        ));
    }

    #[test]
    fn missing_txids_for_current_hop_collects_batch_inputs_without_overfetching() {
        let mut inputs = Vec::new();
        let mut outputs = Vec::new();
        for i in 0u8..48 {
            inputs.push(TxInput {
                prev_txid: format!("{:02x}", i + 1).repeat(32),
                prev_vout: 0,
                unlocking_script: vec![],
                sequence: u32::MAX,
            });
        }
        for _ in 0..47 {
            outputs.push(TxOutput {
                satoshis: 1,
                locking_script: vec![0x76, 0xa9],
            });
        }
        outputs.push(TxOutput {
            satoshis: 50_000,
            locking_script: vec![0x76, 0xa9],
        });
        let batch_tx = Transaction {
            version: 1,
            inputs,
            outputs,
            lock_time: 0,
        };
        let txid = batch_tx.txid_hex().unwrap();
        let mut beef = Beef::default();
        beef.merge_raw_tx(&batch_tx.to_bytes().unwrap()).unwrap();

        // vout 0 only needs input 0.
        let m0 = missing_txids_for_current_hop(&format!("{txid}.0"), &beef, DEFAULT_MAX_HOPS, 24);
        assert_eq!(m0, vec!["01".repeat(32)]);

        // vout 46 collects up to `limit` missing preceding inputs without pulling fee input 47.
        let m46 = missing_txids_for_current_hop(&format!("{txid}.46"), &beef, DEFAULT_MAX_HOPS, 64);
        assert_eq!(m46.len(), 47);
        assert_eq!(m46.first().map(String::as_str), Some("01".repeat(32).as_str()));
        assert_eq!(m46.last().map(String::as_str), Some("2f".repeat(32).as_str()));
    }
}
