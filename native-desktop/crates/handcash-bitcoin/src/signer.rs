// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pure-Rust BSV BIP-143 sighash, P2PKH / BRC-29 locking & unlocking scripts,
//! transaction fee estimation, and low-S ECDSA transaction signing.

use crate::tx::{Transaction, TxInput, TxOutput};
use crate::{reverse_32, write_varint, BitcoinError};
use handcash_primitives::encoding::{decode_hex, double_sha256};
use handcash_primitives::keys::{
    decode_p2pkh_address, hash160, sign_ecdsa_der, verify_ecdsa_der, SecretKeyBytes,
};

pub const SIGHASH_ALL: u32 = 0x01;
pub const SIGHASH_NONE: u32 = 0x02;
pub const SIGHASH_SINGLE: u32 = 0x03;
pub const SIGHASH_FORKID: u32 = 0x40;
pub const SIGHASH_ANYONECANPAY: u32 = 0x80;
pub const SIGHASH_ALL_FORKID: u32 = SIGHASH_ALL | SIGHASH_FORKID; // 0x41

/// Build a canonical P2PKH locking script (`OP_DUP OP_HASH160 <20> OP_EQUALVERIFY OP_CHECKSIG`).
pub fn p2pkh_locking_script(pubkey_hash: &[u8; 20]) -> Vec<u8> {
    let mut script = Vec::with_capacity(25);
    script.push(0x76); // OP_DUP
    script.push(0xa9); // OP_HASH160
    script.push(0x14); // push 20 bytes
    script.extend_from_slice(pubkey_hash);
    script.push(0x88); // OP_EQUALVERIFY
    script.push(0xac); // OP_CHECKSIG
    script
}

/// Build a P2PKH locking script directly from a 33-byte compressed public key.
pub fn p2pkh_locking_script_from_pubkey(pubkey: &[u8]) -> Vec<u8> {
    p2pkh_locking_script(&hash160(pubkey))
}

/// Decode a Base58Check Bitcoin address into its P2PKH locking script.
pub fn address_to_locking_script(address: &str) -> Result<Vec<u8>, BitcoinError> {
    let (_, h160) = decode_p2pkh_address(address)
        .map_err(|e| BitcoinError::InvalidHex(e.to_string()))?;
    Ok(p2pkh_locking_script(&h160))
}

/// Push data using canonical Bitcoin script minimal push opcodes.
pub fn push_script_data(out: &mut Vec<u8>, data: &[u8]) {
    let len = data.len();
    if len <= 75 {
        out.push(len as u8);
    } else if len <= 0xff {
        out.push(0x4c);
        out.push(len as u8);
    } else if len <= 0xffff {
        out.push(0x4d);
        out.extend_from_slice(&(len as u16).to_le_bytes());
    } else {
        out.push(0x4e);
        out.extend_from_slice(&(len as u32).to_le_bytes());
    }
    out.extend_from_slice(data);
}

/// Enforce strict BSV BIP-143 sighash flags (`HC-S03-04`):
/// - `SIGHASH_FORKID` (`0x40`) is mandatory.
/// - Base scope (`sighash_type & 0x1f`) must be `SIGHASH_ALL` (1), `SIGHASH_NONE` (2), or `SIGHASH_SINGLE` (3).
/// - Undefined flag bits (`0x20`) and non-zero upper fork-id bits (`>= 0x100`) are rejected.
pub fn validate_bsv_sighash_type(sighash_type: u32) -> Result<(), BitcoinError> {
    if (sighash_type & SIGHASH_FORKID) == 0 {
        return Err(BitcoinError::SpvFailed(format!(
            "sighash type 0x{sighash_type:02x} is missing mandatory SIGHASH_FORKID"
        )));
    }
    let base_scope = sighash_type & 0x1f;
    if !matches!(base_scope, SIGHASH_ALL | SIGHASH_NONE | SIGHASH_SINGLE) {
        return Err(BitcoinError::SpvFailed(format!(
            "sighash type 0x{sighash_type:02x} has invalid base scope 0x{base_scope:02x}"
        )));
    }
    let allowed_mask = 0x03 | SIGHASH_FORKID | SIGHASH_ANYONECANPAY;
    if (sighash_type & !allowed_mask) != 0 {
        return Err(BitcoinError::SpvFailed(format!(
            "sighash type 0x{sighash_type:02x} contains undefined or non-BSV flag bits"
        )));
    }
    Ok(())
}

/// Build the BIP-143 signature preimage (BSV `SIGHASH_FORKID`) for `input_index`.
pub fn bip143_preimage(
    tx: &Transaction,
    input_index: usize,
    prev_locking_script: &[u8],
    prev_satoshis: u64,
    sighash_type: u32,
) -> Result<Vec<u8>, BitcoinError> {
    validate_bsv_sighash_type(sighash_type)?;
    let input = tx
        .inputs
        .get(input_index)
        .ok_or(BitcoinError::UnexpectedEof)?;
    let base_scope = sighash_type & 0x1f;
    let anyone_can_pay = (sighash_type & SIGHASH_ANYONECANPAY) != 0;

    let hash_prevouts = if anyone_can_pay {
        [0u8; 32]
    } else {
        let mut buf = Vec::with_capacity(tx.inputs.len() * 36);
        for inp in &tx.inputs {
            let raw = decode_hex(&inp.prev_txid)
                .map_err(|e| BitcoinError::InvalidHex(e.to_string()))?;
            if raw.len() != 32 {
                return Err(BitcoinError::InvalidHex("prev_txid must be 32 bytes".into()));
            }
            let mut arr = [0u8; 32];
            arr.copy_from_slice(&raw);
            buf.extend_from_slice(&reverse_32(arr));
            buf.extend_from_slice(&inp.prev_vout.to_le_bytes());
        }
        double_sha256(&buf)
    };

    let hash_sequence = if anyone_can_pay
        || base_scope == SIGHASH_SINGLE
        || base_scope == SIGHASH_NONE
    {
        [0u8; 32]
    } else {
        let mut buf = Vec::with_capacity(tx.inputs.len() * 4);
        for inp in &tx.inputs {
            buf.extend_from_slice(&inp.sequence.to_le_bytes());
        }
        double_sha256(&buf)
    };

    let hash_outputs = if base_scope != SIGHASH_SINGLE && base_scope != SIGHASH_NONE {
        let mut buf = Vec::new();
        for o in &tx.outputs {
            buf.extend_from_slice(&o.satoshis.to_le_bytes());
            write_varint(&mut buf, o.locking_script.len() as u64);
            buf.extend_from_slice(&o.locking_script);
        }
        double_sha256(&buf)
    } else if base_scope == SIGHASH_SINGLE && input_index < tx.outputs.len() {
        let o = &tx.outputs[input_index];
        let mut buf = Vec::new();
        buf.extend_from_slice(&o.satoshis.to_le_bytes());
        write_varint(&mut buf, o.locking_script.len() as u64);
        buf.extend_from_slice(&o.locking_script);
        double_sha256(&buf)
    } else {
        [0u8; 32]
    };

    let raw_prev = decode_hex(&input.prev_txid)
        .map_err(|e| BitcoinError::InvalidHex(e.to_string()))?;
    if raw_prev.len() != 32 {
        return Err(BitcoinError::InvalidHex("prev_txid must be 32 bytes".into()));
    }
    let mut prev_arr = [0u8; 32];
    prev_arr.copy_from_slice(&raw_prev);

    let mut preimage = Vec::with_capacity(156 + prev_locking_script.len());
    preimage.extend_from_slice(&tx.version.to_le_bytes());
    preimage.extend_from_slice(&hash_prevouts);
    preimage.extend_from_slice(&hash_sequence);
    preimage.extend_from_slice(&reverse_32(prev_arr));
    preimage.extend_from_slice(&input.prev_vout.to_le_bytes());
    write_varint(&mut preimage, prev_locking_script.len() as u64);
    preimage.extend_from_slice(prev_locking_script);
    preimage.extend_from_slice(&prev_satoshis.to_le_bytes());
    preimage.extend_from_slice(&input.sequence.to_le_bytes());
    preimage.extend_from_slice(&hash_outputs);
    preimage.extend_from_slice(&tx.lock_time.to_le_bytes());
    preimage.extend_from_slice(&sighash_type.to_le_bytes());
    Ok(preimage)
}

/// Precomputed transaction-wide BIP-143 digests for `O(N)` multi-input signing.
/// Covers the common `SIGHASH_ALL` (without `ANYONECANPAY`) case; other sighash modes
/// fall back to `bip143_preimage`.
#[derive(Clone, Debug)]
pub struct Bip143DigestCache {
    hash_prevouts: [u8; 32],
    hash_sequence: [u8; 32],
    hash_outputs: [u8; 32],
    prev_txids: Vec<[u8; 32]>,
}

impl Bip143DigestCache {
    pub fn new(tx: &Transaction) -> Result<Self, BitcoinError> {
        let mut prevouts_buf = Vec::with_capacity(tx.inputs.len() * 36);
        let mut seq_buf = Vec::with_capacity(tx.inputs.len() * 4);
        let mut prev_txids = Vec::with_capacity(tx.inputs.len());
        for inp in &tx.inputs {
            let raw = decode_hex(&inp.prev_txid)
                .map_err(|e| BitcoinError::InvalidHex(e.to_string()))?;
            if raw.len() != 32 {
                return Err(BitcoinError::InvalidHex("prev_txid must be 32 bytes".into()));
            }
            let mut arr = [0u8; 32];
            arr.copy_from_slice(&raw);
            let rev = reverse_32(arr);
            prevouts_buf.extend_from_slice(&rev);
            prevouts_buf.extend_from_slice(&inp.prev_vout.to_le_bytes());
            seq_buf.extend_from_slice(&inp.sequence.to_le_bytes());
            prev_txids.push(rev);
        }
        let mut outputs_buf = Vec::with_capacity(tx.outputs.len() * 34);
        for o in &tx.outputs {
            outputs_buf.extend_from_slice(&o.satoshis.to_le_bytes());
            write_varint(&mut outputs_buf, o.locking_script.len() as u64);
            outputs_buf.extend_from_slice(&o.locking_script);
        }
        Ok(Self {
            hash_prevouts: double_sha256(&prevouts_buf),
            hash_sequence: double_sha256(&seq_buf),
            hash_outputs: double_sha256(&outputs_buf),
            prev_txids,
        })
    }
}

/// Compute the 32-byte BIP-143 sighash reusing `cache` when signing `SIGHASH_ALL` without `ANYONECANPAY`.
pub fn bip143_sighash_cached(
    tx: &Transaction,
    cache: &Bip143DigestCache,
    input_index: usize,
    prev_locking_script: &[u8],
    prev_satoshis: u64,
    sighash_type: u32,
) -> Result<[u8; 32], BitcoinError> {
    validate_bsv_sighash_type(sighash_type)?;
    let base_scope = sighash_type & 0x1f;
    let anyone_can_pay = (sighash_type & SIGHASH_ANYONECANPAY) != 0;
    if anyone_can_pay || base_scope != SIGHASH_ALL {
        return bip143_sighash(tx, input_index, prev_locking_script, prev_satoshis, sighash_type);
    }
    let input = tx
        .inputs
        .get(input_index)
        .ok_or(BitcoinError::UnexpectedEof)?;
    let prev_rev = cache
        .prev_txids
        .get(input_index)
        .ok_or(BitcoinError::UnexpectedEof)?;
    let mut preimage = Vec::with_capacity(156 + prev_locking_script.len());
    preimage.extend_from_slice(&tx.version.to_le_bytes());
    preimage.extend_from_slice(&cache.hash_prevouts);
    preimage.extend_from_slice(&cache.hash_sequence);
    preimage.extend_from_slice(prev_rev);
    preimage.extend_from_slice(&input.prev_vout.to_le_bytes());
    write_varint(&mut preimage, prev_locking_script.len() as u64);
    preimage.extend_from_slice(prev_locking_script);
    preimage.extend_from_slice(&prev_satoshis.to_le_bytes());
    preimage.extend_from_slice(&input.sequence.to_le_bytes());
    preimage.extend_from_slice(&cache.hash_outputs);
    preimage.extend_from_slice(&tx.lock_time.to_le_bytes());
    preimage.extend_from_slice(&sighash_type.to_le_bytes());
    Ok(double_sha256(&preimage))
}

/// Compute the 32-byte BIP-143 sighash (`double_sha256(preimage)`).
pub fn bip143_sighash(
    tx: &Transaction,
    input_index: usize,
    prev_locking_script: &[u8],
    prev_satoshis: u64,
    sighash_type: u32,
) -> Result<[u8; 32], BitcoinError> {
    let pre = bip143_preimage(tx, input_index, prev_locking_script, prev_satoshis, sighash_type)?;
    Ok(double_sha256(&pre))
}

/// Sign a single P2PKH input using precomputed BIP-143 digests and a precomputed compressed pubkey.
pub fn sign_p2pkh_input_cached_with_pubkey(
    tx: &mut Transaction,
    cache: &Bip143DigestCache,
    input_index: usize,
    privkey: &SecretKeyBytes,
    pubkey: &[u8],
    prev_locking_script: &[u8],
    prev_satoshis: u64,
    sighash_type: u32,
) -> Result<(), BitcoinError> {
    let digest = bip143_sighash_cached(tx, cache, input_index, prev_locking_script, prev_satoshis, sighash_type)?;
    let mut sig = sign_ecdsa_der(privkey, &digest)
        .map_err(|e| BitcoinError::SpvFailed(e.to_string()))?;
    sig.push((sighash_type & 0xff) as u8);
    let mut unlocking = Vec::with_capacity(sig.len() + pubkey.len() + 4);
    push_script_data(&mut unlocking, &sig);
    push_script_data(&mut unlocking, pubkey);
    tx.inputs[input_index].unlocking_script = unlocking;
    Ok(())
}

/// Sign a single P2PKH input using precomputed BIP-143 digests.
pub fn sign_p2pkh_input_cached(
    tx: &mut Transaction,
    cache: &Bip143DigestCache,
    input_index: usize,
    privkey: &SecretKeyBytes,
    prev_locking_script: &[u8],
    prev_satoshis: u64,
    sighash_type: u32,
) -> Result<(), BitcoinError> {
    let pubkey = privkey
        .public_key_compressed()
        .map_err(|e| BitcoinError::SpvFailed(e.to_string()))?;
    sign_p2pkh_input_cached_with_pubkey(
        tx,
        cache,
        input_index,
        privkey,
        &pubkey,
        prev_locking_script,
        prev_satoshis,
        sighash_type,
    )
}

/// Sign a single P2PKH input with low-S DER ECDSA + `sighash_type` byte + compressed pubkey.
pub fn sign_p2pkh_input(
    tx: &mut Transaction,
    input_index: usize,
    privkey: &SecretKeyBytes,
    prev_locking_script: &[u8],
    prev_satoshis: u64,
    sighash_type: u32,
) -> Result<(), BitcoinError> {
    let digest = bip143_sighash(tx, input_index, prev_locking_script, prev_satoshis, sighash_type)?;
    let mut sig = sign_ecdsa_der(privkey, &digest)
        .map_err(|e| BitcoinError::SpvFailed(e.to_string()))?;
    sig.push((sighash_type & 0xff) as u8);
    let pubkey = privkey
        .public_key_compressed()
        .map_err(|e| BitcoinError::SpvFailed(e.to_string()))?;
    let mut unlocking = Vec::with_capacity(sig.len() + pubkey.len() + 4);
    push_script_data(&mut unlocking, &sig);
    push_script_data(&mut unlocking, &pubkey);
    tx.inputs[input_index].unlocking_script = unlocking;
    Ok(())
}

/// Verify a P2PKH input's unlocking signature using precomputed BIP-143 digests (`O(N)` for multi-input txs).
pub fn verify_p2pkh_input_cached(
    tx: &Transaction,
    cache: &Bip143DigestCache,
    input_index: usize,
    prev_locking_script: &[u8],
    prev_satoshis: u64,
) -> Result<bool, BitcoinError> {
    let unlocking = &tx
        .inputs
        .get(input_index)
        .ok_or(BitcoinError::UnexpectedEof)?
        .unlocking_script;
    if unlocking.len() < 40 {
        return Ok(false);
    }
    let sig_len = unlocking[0] as usize;
    if !(9..=73).contains(&sig_len) || unlocking.len() < 1 + sig_len + 1 {
        return Ok(false);
    }
    let sig_full = &unlocking[1..1 + sig_len];
    let sighash_type = sig_full[sig_full.len() - 1] as u32;
    validate_bsv_sighash_type(sighash_type)?;
    let der = &sig_full[..sig_full.len() - 1];
    let pk_len = unlocking[1 + sig_len] as usize;
    if (pk_len != 33 && pk_len != 65) || unlocking.len() != 1 + sig_len + 1 + pk_len {
        return Ok(false);
    }
    let pk = &unlocking[2 + sig_len..];
    let expected_lock = p2pkh_locking_script_from_pubkey(pk);
    if !crate::recover::script_pays_lock(prev_locking_script, &expected_lock) {
        return Ok(false);
    }
    let digest = bip143_sighash_cached(tx, cache, input_index, prev_locking_script, prev_satoshis, sighash_type)?;
    verify_ecdsa_der(pk, &digest, der).map_err(|e| BitcoinError::SpvFailed(e.to_string()))
}

/// Verify a P2PKH input's unlocking signature against `prev_locking_script` and `prev_satoshis`.
pub fn verify_p2pkh_input(
    tx: &Transaction,
    input_index: usize,
    prev_locking_script: &[u8],
    prev_satoshis: u64,
) -> Result<bool, BitcoinError> {
    let unlocking = &tx
        .inputs
        .get(input_index)
        .ok_or(BitcoinError::UnexpectedEof)?
        .unlocking_script;
    if unlocking.len() < 40 {
        return Ok(false);
    }
    let sig_len = unlocking[0] as usize;
    // Standard minimal pushdata for DER ECDSA signature (8..=72 bytes) + 1 sighash byte.
    if !(9..=73).contains(&sig_len) || unlocking.len() < 1 + sig_len + 1 {
        return Ok(false);
    }
    let sig_full = &unlocking[1..1 + sig_len];
    let sighash_type = sig_full[sig_full.len() - 1] as u32;
    validate_bsv_sighash_type(sighash_type)?;
    let der = &sig_full[..sig_full.len() - 1];
    let pk_len = unlocking[1 + sig_len] as usize;
    if (pk_len != 33 && pk_len != 65) || unlocking.len() != 1 + sig_len + 1 + pk_len {
        return Ok(false);
    }
    let pk = &unlocking[2 + sig_len..];
    let expected_lock = p2pkh_locking_script_from_pubkey(pk);
    if !crate::recover::script_pays_lock(prev_locking_script, &expected_lock) {
        return Ok(false);
    }
    let digest = bip143_sighash(tx, input_index, prev_locking_script, prev_satoshis, sighash_type)?;
    verify_ecdsa_der(pk, &digest, der).map_err(|e| BitcoinError::SpvFailed(e.to_string()))
}

/// Input specification for building & signing a P2PKH / BRC-29 BSV transaction.
pub struct SigningInputSpec {
    pub prev_txid: String,
    pub prev_vout: u32,
    pub satoshis: u64,
    pub locking_script: Vec<u8>,
    pub privkey: SecretKeyBytes,
}

/// Standard economic dust floor for BSV P2PKH change outputs (matches `BillPolicy::default`).
pub const DEFAULT_BSV_DUST_THRESHOLD_SATS: u64 = 546;

/// Exact Bitcoin CompactSize varint byte length.
pub fn varint_len(n: usize) -> usize {
    if n < 0xfd {
        1
    } else if n <= 0xffff {
        3
    } else if n <= 0xffff_ffff {
        5
    } else {
        9
    }
}

/// Estimate exact serialized transaction fee at `sat_per_kb` given per-input unlocking
/// script byte estimates and outputs (including exact varint lengths for counts and scripts).
pub fn estimate_tx_fee_with_input_sizes(
    input_unlock_sizes: &[usize],
    outputs: &[TxOutput],
    sat_per_kb: u64,
) -> u64 {
    let mut bytes = 4usize + varint_len(input_unlock_sizes.len());
    for &unlock_len in input_unlock_sizes {
        bytes += 36 + varint_len(unlock_len) + unlock_len + 4;
    }
    bytes += varint_len(outputs.len());
    for o in outputs {
        bytes += 8 + varint_len(o.locking_script.len()) + o.locking_script.len();
    }
    bytes += 4; // lock_time
    let fee = ((bytes as u64).saturating_mul(sat_per_kb)).div_ceil(1000);
    fee.max(1)
}

/// Estimate fee at `sat_per_kb` (default BSV fee rate: 100 sat/kB = 0.1 sat/byte, minimum 1 sat).
pub fn estimate_p2pkh_fee(num_inputs: usize, outputs: &[TxOutput], sat_per_kb: u64) -> u64 {
    // Standard compressed P2PKH scriptSig: push(<=73) + DER+sighash(73) + push(33) + pubkey(33) = 107 bytes.
    let unlock_sizes = vec![107usize; num_inputs];
    estimate_tx_fee_with_input_sizes(&unlock_sizes, outputs, sat_per_kb)
}

/// Build and sign a complete BSV transaction with optional change output.
pub fn build_and_sign_p2pkh_tx(
    inputs: &[SigningInputSpec],
    mut outputs: Vec<TxOutput>,
    change_locking_script: Option<Vec<u8>>,
    sat_per_kb: u64,
) -> Result<(Transaction, u64, Option<u64>), BitcoinError> {
    if inputs.is_empty() {
        return Err(BitcoinError::InvalidHex("transaction requires at least one input".into()));
    }
    let total_in: u64 = inputs.iter().map(|i| i.satoshis).sum();
    let total_out: u64 = outputs.iter().map(|o| o.satoshis).sum();

    let fee_no_change = estimate_p2pkh_fee(inputs.len(), &outputs, sat_per_kb);
    if total_in < total_out.saturating_add(fee_no_change) {
        return Err(BitcoinError::SpvFailed(format!(
            "insufficient funds: have {total_in} sats, need {} sats",
            total_out.saturating_add(fee_no_change)
        )));
    }

    let mut change_sats = None;
    let fee;
    if let Some(change_script) = change_locking_script {
        let mut with_change = outputs.clone();
        with_change.push(TxOutput {
            satoshis: 0,
            locking_script: change_script.clone(),
        });
        let fee_with_change = estimate_p2pkh_fee(inputs.len(), &with_change, sat_per_kb);
        let remainder = total_in.saturating_sub(total_out.saturating_add(fee_with_change));
        if remainder >= DEFAULT_BSV_DUST_THRESHOLD_SATS {
            outputs.push(TxOutput {
                satoshis: remainder,
                locking_script: change_script,
            });
            change_sats = Some(remainder);
            fee = fee_with_change;
        } else {
            fee = total_in.saturating_sub(total_out);
        }
    } else {
        fee = total_in.saturating_sub(total_out);
    }

    let mut tx = Transaction {
        version: 1,
        inputs: inputs
            .iter()
            .map(|i| TxInput {
                prev_txid: i.prev_txid.clone(),
                prev_vout: i.prev_vout,
                unlocking_script: Vec::new(),
                sequence: 0xffff_ffff,
            })
            .collect(),
        outputs,
        lock_time: 0,
    };

    let cache = Bip143DigestCache::new(&tx)?;
    for (idx, spec) in inputs.iter().enumerate() {
        sign_p2pkh_input_cached(
            &mut tx,
            &cache,
            idx,
            &spec.privkey,
            &spec.locking_script,
            spec.satoshis,
            SIGHASH_ALL_FORKID,
        )?;
    }

    Ok((tx, fee, change_sats))
}

#[cfg(test)]
mod tests {
    use super::*;
    use handcash_primitives::encoding::encode_hex;

    #[test]
    fn bip143_sighash_and_p2pkh_signing_match_bsv_sdk_golden_vector() {
        let root = SecretKeyBytes::from_hex(&"11".repeat(32)).unwrap();
        let peer = SecretKeyBytes::from_hex(&"22".repeat(32)).unwrap();

        let prev_script = address_to_locking_script(&root.p2pkh_address(false).unwrap()).unwrap();
        let out_script = address_to_locking_script(&peer.p2pkh_address(false).unwrap()).unwrap();
        assert_eq!(
            encode_hex(&prev_script),
            "76a914fc7250a211deddc70ee5a2738de5f07817351cef88ac"
        );
        assert_eq!(
            encode_hex(&out_script),
            "76a914531260aa2a199e228c537dfa42c82bea2c7c1f4d88ac"
        );

        let mut tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "aa".repeat(32),
                prev_vout: 1,
                unlocking_script: vec![],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 49_500,
                locking_script: out_script,
            }],
            lock_time: 0,
        };

        let sighash =
            bip143_sighash(&tx, 0, &prev_script, 50_000, SIGHASH_ALL_FORKID).unwrap();
        assert_eq!(
            encode_hex(&sighash),
            "ad79aea002e472193e819f305073812e5b1174aa5345f19bdb1b2dd8e8b78e7d"
        );

        sign_p2pkh_input(&mut tx, 0, &root, &prev_script, 50_000, SIGHASH_ALL_FORKID).unwrap();
        assert!(verify_p2pkh_input(&tx, 0, &prev_script, 50_000).unwrap());

        // End-to-end builder + change output verification
        let (built, fee, change) = build_and_sign_p2pkh_tx(
            &[SigningInputSpec {
                prev_txid: "bb".repeat(32),
                prev_vout: 0,
                satoshis: 10_000,
                locking_script: prev_script.clone(),
                privkey: root,
            }],
            vec![TxOutput {
                satoshis: 4_000,
                locking_script: address_to_locking_script(&peer.p2pkh_address(false).unwrap())
                    .unwrap(),
            }],
            Some(prev_script.clone()),
            100,
        )
        .unwrap();
        assert!(fee > 0 && fee < 100);
        assert_eq!(change, Some(10_000 - 4_000 - fee));
        assert_eq!(built.outputs.len(), 2);
        assert!(verify_p2pkh_input(&built, 0, &prev_script, 10_000).unwrap());
    }

    #[test]
    fn verify_p2pkh_input_rejects_valid_sig_from_wrong_pubkey() {
        let root = SecretKeyBytes::from_hex(&"11".repeat(32)).unwrap();
        let wrong = SecretKeyBytes::from_hex(&"22".repeat(32)).unwrap();
        let prev_script = address_to_locking_script(&root.p2pkh_address(false).unwrap()).unwrap();
        let out_script = address_to_locking_script(&wrong.p2pkh_address(false).unwrap()).unwrap();
        let mut tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "aa".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 4_000,
                locking_script: out_script,
            }],
            lock_time: 0,
        };
        // Sign with `wrong` against `root`'s locking script: ECDSA sig is valid for `wrong`,
        // but `hash160(wrong_pk)` does not match `prev_script`.
        sign_p2pkh_input(&mut tx, 0, &wrong, &prev_script, 5_000, SIGHASH_ALL_FORKID).unwrap();
        assert!(!verify_p2pkh_input(&tx, 0, &prev_script, 5_000).unwrap());
    }

    #[test]
    fn enforces_mandatory_sighash_forkid_and_rejects_invalid_sighash_flags() {
        let root = SecretKeyBytes::from_hex(&"11".repeat(32)).unwrap();
        let prev_script = address_to_locking_script(&root.p2pkh_address(false).unwrap()).unwrap();
        let tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "aa".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 4_000,
                locking_script: prev_script.clone(),
            }],
            lock_time: 0,
        };

        // All 6 valid BSV SIGHASH_FORKID combinations succeed.
        for valid in [
            SIGHASH_ALL | SIGHASH_FORKID,
            SIGHASH_NONE | SIGHASH_FORKID,
            SIGHASH_SINGLE | SIGHASH_FORKID,
            SIGHASH_ALL | SIGHASH_FORKID | SIGHASH_ANYONECANPAY,
            SIGHASH_NONE | SIGHASH_FORKID | SIGHASH_ANYONECANPAY,
            SIGHASH_SINGLE | SIGHASH_FORKID | SIGHASH_ANYONECANPAY,
        ] {
            assert!(validate_bsv_sighash_type(valid).is_ok(), "expected 0x{valid:x} valid");
            assert!(bip143_sighash(&tx, 0, &prev_script, 5_000, valid).is_ok());
        }

        // Missing FORKID, invalid base scope (0 or 4), reserved bit (0x20), or non-zero upper fork id MUST fail.
        for invalid in [0x00, 0x01, 0x02, 0x03, 0x40, 0x44, 0x61, 0x81, 0xc0, 0xc4, 0x141, 0xff] {
            assert!(validate_bsv_sighash_type(invalid).is_err(), "expected 0x{invalid:x} rejected");
            assert!(bip143_sighash(&tx, 0, &prev_script, 5_000, invalid).is_err());
        }

        // Tampering the sighash byte on a signed input from 0x41 -> 0x01 (stripping FORKID) MUST fail verify.
        let mut signed = tx.clone();
        sign_p2pkh_input(&mut signed, 0, &root, &prev_script, 5_000, SIGHASH_ALL_FORKID).unwrap();
        let sig_len = signed.inputs[0].unlocking_script[0] as usize;
        signed.inputs[0].unlocking_script[sig_len] = SIGHASH_ALL as u8;
        assert!(verify_p2pkh_input(&signed, 0, &prev_script, 5_000).is_err());
    }

    #[test]
    fn fee_estimator_accounts_for_varints_and_custom_unlocks_and_absorbs_sub_dust_change() {
        // Large custom unlocking script + >252-byte locking script increases byte estimate.
        let small_out = vec![TxOutput {
            satoshis: 1_000,
            locking_script: vec![0x6a; 25],
        }];
        let large_out = vec![TxOutput {
            satoshis: 1_000,
            locking_script: vec![0x6a; 300],
        }];
        assert!(estimate_tx_fee_with_input_sizes(&[400], &small_out, 100) > estimate_p2pkh_fee(1, &small_out, 100));
        // Exact byte size for 1 input (unlock=400, varint=3) + 1 output (script=300, varint=3):
        // 4 + 1 + (36 + 3 + 400 + 4) + 1 + (8 + 3 + 300) + 4 = 764 -> ceil(764 * 1000 / 1000) = 764
        assert_eq!(estimate_tx_fee_with_input_sizes(&[400], &large_out, 1000), 764);

        // Sub-dust change (< 546 sats) is absorbed into fee instead of emitting a 1-sat output.
        let root = SecretKeyBytes::from_hex(&"11".repeat(32)).unwrap();
        let prev_script = address_to_locking_script(&root.p2pkh_address(false).unwrap()).unwrap();
        let (built, fee, change) = build_and_sign_p2pkh_tx(
            &[SigningInputSpec {
                prev_txid: "cc".repeat(32),
                prev_vout: 0,
                satoshis: 1_200,
                locking_script: prev_script.clone(),
                privkey: root,
            }],
            vec![TxOutput {
                satoshis: 1_000,
                locking_script: prev_script.clone(),
            }],
            Some(prev_script),
            100,
        )
        .unwrap();
        assert_eq!(change, None);
        assert_eq!(fee, 200);
        assert_eq!(built.outputs.len(), 1);
    }

    #[test]
    fn bip143_digest_cache_matches_uncached_multi_input_sighash() {
        let root = SecretKeyBytes::from_hex(&"11".repeat(32)).unwrap();
        let peer = SecretKeyBytes::from_hex(&"22".repeat(32)).unwrap();
        let script_a = address_to_locking_script(&root.p2pkh_address(false).unwrap()).unwrap();
        let script_b = address_to_locking_script(&peer.p2pkh_address(false).unwrap()).unwrap();
        let tx = Transaction {
            version: 1,
            inputs: vec![
                TxInput { prev_txid: "aa".repeat(32), prev_vout: 0, unlocking_script: vec![], sequence: 0xffff_ffff },
                TxInput { prev_txid: "bb".repeat(32), prev_vout: 2, unlocking_script: vec![], sequence: 0xffff_fffe },
                TxInput { prev_txid: "cc".repeat(32), prev_vout: 1, unlocking_script: vec![], sequence: 0xffff_ffff },
            ],
            outputs: vec![
                TxOutput { satoshis: 1, locking_script: script_b.clone() },
                TxOutput { satoshis: 1, locking_script: script_b.clone() },
                TxOutput { satoshis: 5_000, locking_script: script_a.clone() },
            ],
            lock_time: 0,
        };
        let cache = Bip143DigestCache::new(&tx).unwrap();
        for idx in 0..tx.inputs.len() {
            for &flag in &[
                SIGHASH_ALL_FORKID,
                SIGHASH_SINGLE | SIGHASH_FORKID,
                SIGHASH_ALL_FORKID | SIGHASH_ANYONECANPAY,
            ] {
                let uncached = bip143_sighash(&tx, idx, &script_a, 10_000 + idx as u64, flag).unwrap();
                let cached = bip143_sighash_cached(&tx, &cache, idx, &script_a, 10_000 + idx as u64, flag).unwrap();
                assert_eq!(cached, uncached, "mismatch idx={idx} flag=0x{flag:x}");
            }
        }
    }

    #[test]
    fn cached_sign_and_verify_with_pubkey_matches_uncached_multi_input() {
        let root = SecretKeyBytes::from_hex(&"11".repeat(32)).unwrap();
        let pubkey = root.public_key_compressed().unwrap();
        let lock = p2pkh_locking_script_from_pubkey(&pubkey);
        let inputs: Vec<TxInput> = (0u32..32)
            .map(|i| TxInput {
                prev_txid: format!("{i:064x}"),
                prev_vout: i % 3,
                unlocking_script: Vec::new(),
                sequence: 0xffff_ffff,
            })
            .collect();
        let base = Transaction {
            version: 1,
            inputs,
            outputs: vec![TxOutput { satoshis: 32, locking_script: lock.clone() }],
            lock_time: 0,
        };
        let mut tx_uncached = base.clone();
        let mut tx_cached = base;
        let cache = Bip143DigestCache::new(&tx_cached).unwrap();
        for idx in 0..32 {
            let sats = 1000 + idx as u64;
            sign_p2pkh_input(&mut tx_uncached, idx, &root, &lock, sats, SIGHASH_ALL_FORKID).unwrap();
            sign_p2pkh_input_cached_with_pubkey(
                &mut tx_cached,
                &cache,
                idx,
                &root,
                &pubkey,
                &lock,
                sats,
                SIGHASH_ALL_FORKID,
            )
            .unwrap();
            assert!(verify_p2pkh_input(&tx_uncached, idx, &lock, sats).unwrap());
            assert!(verify_p2pkh_input_cached(&tx_cached, &cache, idx, &lock, sats).unwrap());
        }
        assert_eq!(tx_cached.to_bytes().unwrap(), tx_uncached.to_bytes().unwrap());
    }
}
