// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pure-Rust multi-coin UTXO transaction, HTLC script/signing/presigning, and
//! chain client engine with 1:1 parity to TypeScript (`src/wallet/swap/htlc.ts`,
//! `claimTower.ts`, `legChains.ts`, `ltc/litecoin.ts`, `coins/coinChains.ts`).

use crate::health::PUBLIC_BRC_CLOUD_ORIGIN;
use crate::machines::MarketCoin;
use crate::multicoin::{
    base58check_decode, base58check_encode, decode_cashaddr, decode_segwit_address,
    derive_coin_private_key, derive_native_coin_address, encode_cashaddr, encode_segwit_address,
    eth_address_from_uncompressed_pubkey, keccak256, CashAddrKind,
};
use handcash_bitcoin::signer::{address_to_locking_script, push_script_data};
use handcash_primitives::encoding::{decode_hex, double_sha256, encode_hex, sha256};
use handcash_primitives::keys::{
    decompress_pubkey, hash160, sign_ecdsa_der, verify_ecdsa_der, SecretKeyBytes,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

pub const SIGHASH_ALL: u32 = 0x01;
pub const SIGHASH_ALL_FORKID: u32 = 0x41;
pub const LOCKTIME_THRESHOLD: u32 = 500_000_000;
pub const SECRET_BYTES: usize = 32;
pub const BSV_FEE_PER_BYTE: f64 = handcash_engine::send::DEFAULT_SAT_PER_KB as f64 / 1000.0;

/// Required block confirmations (burial depth) matching `COIN_INFO` in `coinChains.ts`.
pub const fn coin_confirmations(coin: MarketCoin) -> u32 {
    match coin {
        MarketCoin::Bsv | MarketCoin::ArcUsd | MarketCoin::Sol => 1,
        MarketCoin::Ltc => 6,
        MarketCoin::Bch => 6,
        MarketCoin::Btc => 3,
        MarketCoin::Doge => 20,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HtlcKind {
    Bare,
    P2wsh,
    P2sh,
    Erc20,
}

pub const fn htlc_kind(coin: MarketCoin) -> HtlcKind {
    match coin {
        MarketCoin::Bsv => HtlcKind::Bare,
        MarketCoin::Ltc | MarketCoin::Btc => HtlcKind::P2wsh,
        MarketCoin::Bch | MarketCoin::Doge => HtlcKind::P2sh,
        MarketCoin::ArcUsd | MarketCoin::Sol => HtlcKind::Erc20,
    }
}

pub const fn sighash_type_for(coin: MarketCoin) -> u32 {
    match coin {
        MarketCoin::Bsv | MarketCoin::Bch => SIGHASH_ALL_FORKID,
        _ => SIGHASH_ALL,
    }
}

// ---------------------------------------------------------------------------
// Bitcoin-family Transaction Model (Non-Witness + BIP-144 SegWit)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoinTxInput {
    /// Lowercase 64-hex display-order txid.
    pub txid: String,
    pub vout: u32,
    pub script_sig: Vec<u8>,
    pub sequence: u32,
    pub witness: Vec<Vec<u8>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoinTxOutput {
    pub value: u64,
    pub script_pub_key: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoinTx {
    pub version: u32,
    pub inputs: Vec<CoinTxInput>,
    pub outputs: Vec<CoinTxOutput>,
    pub locktime: u32,
}

fn write_varint(buf: &mut Vec<u8>, n: u64) {
    if n < 0xfd {
        buf.push(n as u8);
    } else if n <= 0xffff {
        buf.push(0xfd);
        buf.extend_from_slice(&(n as u16).to_le_bytes());
    } else if n <= 0xffff_ffff {
        buf.push(0xfe);
        buf.extend_from_slice(&(n as u32).to_le_bytes());
    } else {
        buf.push(0xff);
        buf.extend_from_slice(&n.to_le_bytes());
    }
}

fn read_varint(bytes: &[u8], pos: &mut usize) -> Result<u64, String> {
    if *pos >= bytes.len() {
        return Err("unexpected EOF reading varint".into());
    }
    let first = bytes[*pos];
    *pos += 1;
    match first {
        0..=0xfc => Ok(first as u64),
        0xfd => {
            if *pos + 2 > bytes.len() {
                return Err("unexpected EOF reading u16 varint".into());
            }
            let v = u16::from_le_bytes([bytes[*pos], bytes[*pos + 1]]) as u64;
            *pos += 2;
            Ok(v)
        }
        0xfe => {
            if *pos + 4 > bytes.len() {
                return Err("unexpected EOF reading u32 varint".into());
            }
            let v = u32::from_le_bytes([
                bytes[*pos],
                bytes[*pos + 1],
                bytes[*pos + 2],
                bytes[*pos + 3],
            ]) as u64;
            *pos += 4;
            Ok(v)
        }
        0xff => {
            if *pos + 8 > bytes.len() {
                return Err("unexpected EOF reading u64 varint".into());
            }
            let mut arr = [0u8; 8];
            arr.copy_from_slice(&bytes[*pos..*pos + 8]);
            *pos += 8;
            Ok(u64::from_le_bytes(arr))
        }
    }
}

fn read_slice<'a>(bytes: &'a [u8], pos: &mut usize, len: usize) -> Result<&'a [u8], String> {
    if *pos + len > bytes.len() {
        return Err("unexpected EOF reading tx bytes".into());
    }
    let out = &bytes[*pos..*pos + len];
    *pos += len;
    Ok(out)
}

fn reverse_bytes32(mut b: [u8; 32]) -> [u8; 32] {
    b.reverse();
    b
}

impl CoinTx {
    /// Parse a legacy or BIP-144 SegWit transaction from raw bytes.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        let mut pos = 0usize;
        let ver_b = read_slice(bytes, &mut pos, 4)?;
        let version = u32::from_le_bytes([ver_b[0], ver_b[1], ver_b[2], ver_b[3]]);
        let mut has_witness = false;
        if pos + 2 <= bytes.len() && bytes[pos] == 0x00 && bytes[pos + 1] != 0x00 {
            has_witness = true;
            pos += 2;
        }
        let in_count = read_varint(bytes, &mut pos)? as usize;
        if in_count > 100_000 {
            return Err("too many tx inputs".into());
        }
        let mut inputs = Vec::with_capacity(in_count.min(256));
        for _ in 0..in_count {
            let prev = read_slice(bytes, &mut pos, 32)?;
            let mut arr = [0u8; 32];
            arr.copy_from_slice(prev);
            let txid = encode_hex(&reverse_bytes32(arr));
            let vout_b = read_slice(bytes, &mut pos, 4)?;
            let vout = u32::from_le_bytes([vout_b[0], vout_b[1], vout_b[2], vout_b[3]]);
            let script_len = read_varint(bytes, &mut pos)? as usize;
            let script_sig = read_slice(bytes, &mut pos, script_len)?.to_vec();
            let seq_b = read_slice(bytes, &mut pos, 4)?;
            let sequence = u32::from_le_bytes([seq_b[0], seq_b[1], seq_b[2], seq_b[3]]);
            inputs.push(CoinTxInput {
                txid,
                vout,
                script_sig,
                sequence,
                witness: Vec::new(),
            });
        }
        let out_count = read_varint(bytes, &mut pos)? as usize;
        if out_count > 100_000 {
            return Err("too many tx outputs".into());
        }
        let mut outputs = Vec::with_capacity(out_count.min(256));
        for _ in 0..out_count {
            let val_b = read_slice(bytes, &mut pos, 8)?;
            let mut val_arr = [0u8; 8];
            val_arr.copy_from_slice(val_b);
            let value = u64::from_le_bytes(val_arr);
            let spk_len = read_varint(bytes, &mut pos)? as usize;
            let script_pub_key = read_slice(bytes, &mut pos, spk_len)?.to_vec();
            outputs.push(CoinTxOutput {
                value,
                script_pub_key,
            });
        }
        if has_witness {
            for inp in &mut inputs {
                let w_count = read_varint(bytes, &mut pos)? as usize;
                if w_count > 10_000 {
                    return Err("too many witness items".into());
                }
                let mut stack = Vec::with_capacity(w_count.min(16));
                for _ in 0..w_count {
                    let item_len = read_varint(bytes, &mut pos)? as usize;
                    stack.push(read_slice(bytes, &mut pos, item_len)?.to_vec());
                }
                inp.witness = stack;
            }
        }
        let lt_b = read_slice(bytes, &mut pos, 4)?;
        let locktime = u32::from_le_bytes([lt_b[0], lt_b[1], lt_b[2], lt_b[3]]);
        if pos != bytes.len() {
            return Err(format!("trailing {} bytes in transaction", bytes.len() - pos));
        }
        Ok(Self {
            version,
            inputs,
            outputs,
            locktime,
        })
    }

    pub fn from_hex(hex_str: &str) -> Result<Self, String> {
        let raw = decode_hex(hex_str.trim()).map_err(|e| format!("invalid tx hex: {e}"))?;
        Self::from_bytes(&raw)
    }

    pub fn serialize_no_witness(&self) -> Result<Vec<u8>, String> {
        let mut buf = Vec::with_capacity(128);
        buf.extend_from_slice(&self.version.to_le_bytes());
        write_varint(&mut buf, self.inputs.len() as u64);
        for inp in &self.inputs {
            let raw = decode_hex(&inp.txid).map_err(|e| format!("bad input txid: {e}"))?;
            if raw.len() != 32 {
                return Err("input txid must be 32 bytes".into());
            }
            let mut arr = [0u8; 32];
            arr.copy_from_slice(&raw);
            buf.extend_from_slice(&reverse_bytes32(arr));
            buf.extend_from_slice(&inp.vout.to_le_bytes());
            write_varint(&mut buf, inp.script_sig.len() as u64);
            buf.extend_from_slice(&inp.script_sig);
            buf.extend_from_slice(&inp.sequence.to_le_bytes());
        }
        write_varint(&mut buf, self.outputs.len() as u64);
        for out in &self.outputs {
            buf.extend_from_slice(&out.value.to_le_bytes());
            write_varint(&mut buf, out.script_pub_key.len() as u64);
            buf.extend_from_slice(&out.script_pub_key);
        }
        buf.extend_from_slice(&self.locktime.to_le_bytes());
        Ok(buf)
    }

    pub fn serialize_witness(&self) -> Result<Vec<u8>, String> {
        let has_w = self.inputs.iter().any(|i| !i.witness.is_empty());
        if !has_w {
            return self.serialize_no_witness();
        }
        let mut buf = Vec::with_capacity(192);
        buf.extend_from_slice(&self.version.to_le_bytes());
        buf.push(0x00);
        buf.push(0x01);
        write_varint(&mut buf, self.inputs.len() as u64);
        for inp in &self.inputs {
            let raw = decode_hex(&inp.txid).map_err(|e| format!("bad input txid: {e}"))?;
            if raw.len() != 32 {
                return Err("input txid must be 32 bytes".into());
            }
            let mut arr = [0u8; 32];
            arr.copy_from_slice(&raw);
            buf.extend_from_slice(&reverse_bytes32(arr));
            buf.extend_from_slice(&inp.vout.to_le_bytes());
            write_varint(&mut buf, inp.script_sig.len() as u64);
            buf.extend_from_slice(&inp.script_sig);
            buf.extend_from_slice(&inp.sequence.to_le_bytes());
        }
        write_varint(&mut buf, self.outputs.len() as u64);
        for out in &self.outputs {
            buf.extend_from_slice(&out.value.to_le_bytes());
            write_varint(&mut buf, out.script_pub_key.len() as u64);
            buf.extend_from_slice(&out.script_pub_key);
        }
        for inp in &self.inputs {
            write_varint(&mut buf, inp.witness.len() as u64);
            for item in &inp.witness {
                write_varint(&mut buf, item.len() as u64);
                buf.extend_from_slice(item);
            }
        }
        buf.extend_from_slice(&self.locktime.to_le_bytes());
        Ok(buf)
    }

    pub fn txid(&self) -> Result<String, String> {
        let base = self.serialize_no_witness()?;
        let h = double_sha256(&base);
        Ok(encode_hex(&reverse_bytes32(h)))
    }

    pub fn serialize_for_chain(&self, coin: MarketCoin) -> Result<(String, String), String> {
        let raw = if htlc_kind(coin) == HtlcKind::P2wsh
            && self.inputs.iter().any(|i| !i.witness.is_empty())
        {
            self.serialize_witness()?
        } else {
            self.serialize_no_witness()?
        };
        Ok((encode_hex(&raw), self.txid()?))
    }

    pub fn vsize_for_chain(&self, coin: MarketCoin) -> Result<usize, String> {
        let base = self.serialize_no_witness()?.len();
        if htlc_kind(coin) != HtlcKind::P2wsh || !self.inputs.iter().any(|i| !i.witness.is_empty()) {
            return Ok(base);
        }
        let total = self.serialize_witness()?.len();
        Ok((base * 3 + total).div_ceil(4))
    }
}

/// Compute BIP-143 preimage for `CoinTx` (BSV, BCH, LTC SegWit, BTC SegWit).
pub fn coin_bip143_preimage(
    tx: &CoinTx,
    vin: usize,
    script_code: &[u8],
    amount: u64,
    sighash_type: u32,
) -> Result<Vec<u8>, String> {
    let input = tx
        .inputs
        .get(vin)
        .ok_or_else(|| "input index out of range".to_string())?;
    let mut prevouts_buf = Vec::with_capacity(tx.inputs.len() * 36);
    let mut seq_buf = Vec::with_capacity(tx.inputs.len() * 4);
    for inp in &tx.inputs {
        let raw = decode_hex(&inp.txid).map_err(|e| format!("bad input txid: {e}"))?;
        if raw.len() != 32 {
            return Err("input txid must be 32 bytes".into());
        }
        let mut arr = [0u8; 32];
        arr.copy_from_slice(&raw);
        prevouts_buf.extend_from_slice(&reverse_bytes32(arr));
        prevouts_buf.extend_from_slice(&inp.vout.to_le_bytes());
        seq_buf.extend_from_slice(&inp.sequence.to_le_bytes());
    }
    let hash_prevouts = double_sha256(&prevouts_buf);
    let hash_sequence = double_sha256(&seq_buf);

    let mut out_buf = Vec::new();
    for out in &tx.outputs {
        out_buf.extend_from_slice(&out.value.to_le_bytes());
        write_varint(&mut out_buf, out.script_pub_key.len() as u64);
        out_buf.extend_from_slice(&out.script_pub_key);
    }
    let hash_outputs = double_sha256(&out_buf);

    let raw_prev = decode_hex(&input.txid).map_err(|e| format!("bad input txid: {e}"))?;
    let mut prev_arr = [0u8; 32];
    prev_arr.copy_from_slice(&raw_prev);

    let mut pre = Vec::with_capacity(156 + script_code.len());
    pre.extend_from_slice(&tx.version.to_le_bytes());
    pre.extend_from_slice(&hash_prevouts);
    pre.extend_from_slice(&hash_sequence);
    pre.extend_from_slice(&reverse_bytes32(prev_arr));
    pre.extend_from_slice(&input.vout.to_le_bytes());
    write_varint(&mut pre, script_code.len() as u64);
    pre.extend_from_slice(script_code);
    pre.extend_from_slice(&amount.to_le_bytes());
    pre.extend_from_slice(&input.sequence.to_le_bytes());
    pre.extend_from_slice(&hash_outputs);
    pre.extend_from_slice(&tx.locktime.to_le_bytes());
    pre.extend_from_slice(&sighash_type.to_le_bytes());
    Ok(pre)
}

/// Compute legacy Bitcoin sighash (used by Dogecoin P2PKH and P2SH).
pub fn coin_legacy_sighash(
    tx: &CoinTx,
    vin: usize,
    script_code: &[u8],
    sighash_type: u32,
) -> Result<[u8; 32], String> {
    if vin >= tx.inputs.len() {
        return Err("input index out of range".into());
    }
    let mut stripped = tx.clone();
    for (idx, inp) in stripped.inputs.iter_mut().enumerate() {
        inp.script_sig = if idx == vin {
            script_code.to_vec()
        } else {
            Vec::new()
        };
        inp.witness.clear();
    }
    let mut bytes = stripped.serialize_no_witness()?;
    bytes.extend_from_slice(&sighash_type.to_le_bytes());
    Ok(double_sha256(&bytes))
}

pub fn htlc_sighash(
    coin: MarketCoin,
    tx: &CoinTx,
    vin: usize,
    script: &[u8],
    amount: u64,
) -> Result<[u8; 32], String> {
    if coin == MarketCoin::Doge {
        return coin_legacy_sighash(tx, vin, script, SIGHASH_ALL);
    }
    let pre = coin_bip143_preimage(tx, vin, script, amount, sighash_type_for(coin))?;
    Ok(double_sha256(&pre))
}

pub fn htlc_signature(
    coin: MarketCoin,
    tx: &CoinTx,
    vin: usize,
    script: &[u8],
    amount: u64,
    key: &SecretKeyBytes,
) -> Result<Vec<u8>, String> {
    let digest = htlc_sighash(coin, tx, vin, script, amount)?;
    let mut sig = sign_ecdsa_der(key, &digest).map_err(|e| e.to_string())?;
    sig.push((sighash_type_for(coin) & 0xff) as u8);
    Ok(sig)
}

pub fn htlc_signature_valid(
    coin: MarketCoin,
    tx: &CoinTx,
    vin: usize,
    script: &[u8],
    amount: u64,
    pubkey: &[u8; 33],
    sig: &[u8],
) -> bool {
    let expected_ht = (sighash_type_for(coin) & 0xff) as u8;
    if sig.len() < 9 || sig[sig.len() - 1] != expected_ht {
        return false;
    }
    let Ok(digest) = htlc_sighash(coin, tx, vin, script, amount) else {
        return false;
    };
    verify_ecdsa_der(pubkey, &digest, &sig[..sig.len() - 1]).unwrap_or(false)
}

// ---------------------------------------------------------------------------
// Full Multi-Chain HTLC Script Builder (1:1 parity with `src/wallet/swap/htlc.ts`)
// ---------------------------------------------------------------------------

const SECP_N_BE: [u8; 32] = [
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    0xfe, 0xba, 0xae, 0xdc, 0xe6, 0xaf, 0x48, 0xa0, 0x3b, 0xbf, 0xd2, 0x5e, 0x8c, 0xd0, 0x36,
    0x41, 0x41,
];
const SECP_HALF_N_BE: [u8; 32] = [
    0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    0xff, 0x5d, 0x57, 0x6e, 0x73, 0x57, 0xa4, 0x50, 0x1d, 0xdf, 0xe9, 0x2f, 0x46, 0x68, 0x1b,
    0x20, 0xa0,
];
const SECP_GX_BE: [u8; 32] = [
    0x79, 0xbe, 0x66, 0x7e, 0xf9, 0xdc, 0xbb, 0xac, 0x55, 0xa0, 0x62, 0x95, 0xce, 0x87, 0x0b,
    0x07, 0x02, 0x9b, 0xfc, 0xdb, 0x2d, 0xce, 0x28, 0xd9, 0x59, 0xf2, 0x81, 0x5b, 0x16, 0xf8,
    0x17, 0x98,
];
const G_PUB_COMPRESSED: [u8; 33] = [
    0x02, 0x79, 0xbe, 0x66, 0x7e, 0xf9, 0xdc, 0xbb, 0xac, 0x55, 0xa0, 0x62, 0x95, 0xce, 0x87,
    0x0b, 0x07, 0x02, 0x9b, 0xfc, 0xdb, 0x2d, 0xce, 0x28, 0xd9, 0x59, 0xf2, 0x81, 0x5b, 0x16,
    0xf8, 0x17, 0x98,
];
const PREIMAGE_SIG_PREFIX: [u8; 38] = [
    0x30, 0x44, 0x02, 0x20, 0x79, 0xbe, 0x66, 0x7e, 0xf9, 0xdc, 0xbb, 0xac, 0x55, 0xa0, 0x62,
    0x95, 0xce, 0x87, 0x0b, 0x07, 0x02, 0x9b, 0xfc, 0xdb, 0x2d, 0xce, 0x28, 0xd9, 0x59, 0xf2,
    0x81, 0x5b, 0x16, 0xf8, 0x17, 0x98, 0x02, 0x20,
];

fn script_num_u64(mut v: u64) -> Vec<u8> {
    if v == 0 {
        return Vec::new();
    }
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

/// Minimal positive script number for a big-endian 256-bit integer.
fn script_num_be32(be: &[u8; 32]) -> Vec<u8> {
    let mut le = Vec::with_capacity(33);
    for &b in be.iter().rev() {
        le.push(b);
    }
    while le.last() == Some(&0) {
        le.pop();
    }
    if le.last().copied().unwrap_or(0) & 0x80 != 0 {
        le.push(0x00);
    }
    le
}

/// Compute `(a + b) mod SECP_N` for two 256-bit big-endian unsigned integers.
fn add_mod_secp_n(a: &[u8; 32], b: &[u8; 32]) -> [u8; 32] {
    let mut sum = [0u8; 32];
    let mut carry = 0u16;
    for i in (0..32).rev() {
        let s = (a[i] as u16) + (b[i] as u16) + carry;
        sum[i] = (s & 0xff) as u8;
        carry = s >> 8;
    }
    // Reduce modulo SECP_N while carry > 0 || sum >= SECP_N
    while carry > 0 || sum >= SECP_N_BE {
        let mut borrow = 0i16;
        for i in (0..32).rev() {
            let diff = (sum[i] as i16) - (SECP_N_BE[i] as i16) - borrow;
            if diff < 0 {
                sum[i] = (diff + 256) as u8;
                borrow = 1;
            } else {
                sum[i] = diff as u8;
                borrow = 0;
            }
        }
        carry = carry.saturating_sub(borrow as u16);
    }
    sum
}

/// Whether `s = (hash256(preimage) + Gx) mod n` encodes as a strict-DER 32-byte low-S scalar.
pub fn preimage_sig_encodes(preimage: &[u8]) -> bool {
    let z = double_sha256(preimage);
    let sv = add_mod_secp_n(&z, &SECP_GX_BE);
    // sv >= 1 << 248 (top byte >= 0x01) && sv <= SECP_N / 2
    sv[0] >= 0x01 && sv <= SECP_HALF_N_BE
}

fn append_reverse_32(s: &mut Vec<u8>) {
    for _ in 0..31 {
        s.push(0x51); // OP_1
        s.push(0x7f); // OP_SPLIT
    }
    for _ in 0..31 {
        s.push(0x7c); // OP_SWAP
        s.push(0x7e); // OP_CAT
    }
}

fn bsv_refund_path(refund_pub: &[u8; 33], locktime: u32) -> Vec<u8> {
    let mut s = Vec::with_capacity(280);
    s.extend_from_slice(&[0x76, 0x82, 0x58, 0x94, 0x7f, 0x54, 0x7f, 0x75]); // DUP SIZE 8 SUB SPLIT 4 SPLIT DROP
    push_script_data(&mut s, &[0x00]);
    s.extend_from_slice(&[0x7e, 0x81]); // CAT BIN2NUM
    push_script_data(&mut s, &script_num_u64(locktime as u64));
    s.extend_from_slice(&[0xa2, 0x69, 0x82]); // GREATERTHANOREQUAL VERIFY SIZE
    push_script_data(&mut s, &[32]);
    s.extend_from_slice(&[0x94, 0x7f, 0x75, 0x82, 0x54, 0x94, 0x7f, 0x77]); // SUB SPLIT DROP SIZE 4 SUB SPLIT NIP
    push_script_data(&mut s, &[0xff, 0xff, 0xff, 0xff]);
    s.extend_from_slice(&[0x87, 0x91, 0x69, 0xaa]); // EQUAL NOT VERIFY HASH256
    append_reverse_32(&mut s);
    push_script_data(&mut s, &[0x00]);
    s.extend_from_slice(&[0x7e, 0x81]); // CAT BIN2NUM
    push_script_data(&mut s, &script_num_be32(&SECP_GX_BE));
    s.push(0x93); // OP_ADD
    push_script_data(&mut s, &script_num_be32(&SECP_N_BE));
    s.push(0x97); // OP_MOD
    push_script_data(&mut s, &[32]);
    s.push(0x80); // OP_NUM2BIN
    append_reverse_32(&mut s);
    push_script_data(&mut s, &PREIMAGE_SIG_PREFIX);
    s.extend_from_slice(&[0x7c, 0x7e]); // SWAP CAT
    push_script_data(&mut s, &[SIGHASH_ALL_FORKID as u8]);
    s.push(0x7e); // OP_CAT
    push_script_data(&mut s, &G_PUB_COMPRESSED);
    s.push(0xad); // OP_CHECKSIGVERIFY
    push_script_data(&mut s, refund_pub);
    s.push(0xac); // OP_CHECKSIG
    s
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HtlcTerms {
    pub hash: [u8; 32],
    pub claim_pub: [u8; 33],
    pub refund_pub: [u8; 33],
    pub locktime: u32,
    pub cosign_pub: Option<[u8; 33]>,
}

fn eth_addr20_of_pub(pub33: &[u8; 33]) -> Result<[u8; 20], String> {
    let uncomp = decompress_pubkey(pub33).map_err(|e| format!("HTLC pubkey decompress: {e}"))?;
    let addr_hex = eth_address_from_uncompressed_pubkey(&uncomp)?;
    let raw = decode_hex(addr_hex.trim_start_matches("0x")).map_err(|e| e.to_string())?;
    let mut out = [0u8; 20];
    out.copy_from_slice(&raw);
    Ok(out)
}

/// Build the HTLC script matching `htlcScript` in `src/wallet/swap/htlc.ts` byte-for-byte.
pub fn htlc_script(coin: MarketCoin, t: &HtlcTerms) -> Result<Vec<u8>, String> {
    if t.locktime < LOCKTIME_THRESHOLD {
        return Err("HTLC: locktime must be a unix timestamp".into());
    }
    if coin != MarketCoin::Bsv && t.cosign_pub.is_some() {
        return Err("HTLC: only a BSV HTLC has a refund co-signer".into());
    }
    if coin == MarketCoin::ArcUsd {
        let mut out = Vec::with_capacity(77);
        out.push(0x01);
        out.extend_from_slice(&t.hash);
        out.extend_from_slice(&eth_addr20_of_pub(&t.claim_pub)?);
        out.extend_from_slice(&eth_addr20_of_pub(&t.refund_pub)?);
        out.extend_from_slice(&t.locktime.to_be_bytes());
        return Ok(out);
    }
    let mut secret_check = Vec::with_capacity(42);
    secret_check.push(0x82); // OP_SIZE
    push_script_data(&mut secret_check, &[SECRET_BYTES as u8]);
    secret_check.extend_from_slice(&[0x88, 0xa8]); // OP_EQUALVERIFY OP_SHA256
    push_script_data(&mut secret_check, &t.hash);
    secret_check.push(0x88); // OP_EQUALVERIFY

    if coin == MarketCoin::Bsv {
        let mut s = Vec::with_capacity(340);
        s.push(0x63); // OP_IF
        s.extend_from_slice(&secret_check);
        push_script_data(&mut s, &t.claim_pub);
        s.extend_from_slice(&[0xac, 0x67]); // OP_CHECKSIG OP_ELSE
        if let Some(cosign) = t.cosign_pub {
            push_script_data(&mut s, &t.refund_pub);
            s.push(0xad); // OP_CHECKSIGVERIFY
            push_script_data(&mut s, &cosign);
            s.push(0xac); // OP_CHECKSIG
        } else {
            s.extend_from_slice(&bsv_refund_path(&t.refund_pub, t.locktime));
        }
        s.push(0x68); // OP_ENDIF
        return Ok(s);
    }
    let mut s = Vec::with_capacity(120);
    s.push(0x63); // OP_IF
    s.extend_from_slice(&secret_check);
    push_script_data(&mut s, &t.claim_pub);
    s.push(0x67); // OP_ELSE
    push_script_data(&mut s, &script_num_u64(t.locktime as u64));
    s.extend_from_slice(&[0xb1, 0x75]); // OP_CHECKLOCKTIMEVERIFY OP_DROP
    push_script_data(&mut s, &t.refund_pub);
    s.extend_from_slice(&[0x68, 0xac]); // OP_ENDIF OP_CHECKSIG
    Ok(s)
}

/// Derive the output scriptPubKey and optional locking address matching `htlcOutput`.
pub fn htlc_output(coin: MarketCoin, script: &[u8]) -> Result<(Vec<u8>, Option<String>), String> {
    match htlc_kind(coin) {
        HtlcKind::Bare => Ok((script.to_vec(), None)),
        HtlcKind::Erc20 => {
            let h = keccak256(script);
            Ok((script.to_vec(), Some(format!("0x{}", encode_hex(&h[12..32])))))
        }
        HtlcKind::P2wsh => {
            let prog = sha256(script);
            let mut spk = Vec::with_capacity(34);
            spk.push(0x00);
            spk.push(0x20);
            spk.extend_from_slice(&prog);
            let hrp = if coin == MarketCoin::Ltc { "ltc" } else { "bc" };
            let addr = encode_segwit_address(hrp, 0, &prog)
                .ok_or_else(|| "bech32 P2WSH encode failed".to_string())?;
            Ok((spk, Some(addr)))
        }
        HtlcKind::P2sh => {
            let h = hash160(script);
            let mut spk = Vec::with_capacity(23);
            spk.push(0xa9);
            push_script_data(&mut spk, &h);
            spk.push(0x87);
            let addr = if coin == MarketCoin::Bch {
                encode_cashaddr(CashAddrKind::P2sh, &h)
                    .ok_or_else(|| "CashAddr P2SH encode failed".to_string())?
            } else {
                base58check_encode(0x16, &h)
            };
            Ok((spk, Some(addr)))
        }
    }
}

#[derive(Clone, Debug)]
pub struct HtlcCoin {
    pub txid: String,
    pub vout: u32,
    pub amount: u64,
    pub script: Vec<u8>,
}

#[derive(Clone, Debug)]
pub enum HtlcSpendPath {
    Claim {
        preimage: [u8; 32],
    },
    Refund {
        locktime: u32,
        cosigs: Option<Vec<Vec<u8>>>,
    },
}

#[derive(Clone, Debug)]
pub struct SignedHtlcSpend {
    pub tx: CoinTx,
    pub hex: String,
    pub txid: String,
    pub value: u64,
    pub fee: u64,
}

pub fn htlc_spend_tx(
    coin: MarketCoin,
    coins: &[HtlcCoin],
    to_script: &[u8],
    value: u64,
    is_refund: bool,
    locktime: u32,
) -> Result<CoinTx, String> {
    if coins.is_empty() {
        return Err("HTLC: nothing to spend".into());
    }
    if is_refund && locktime < LOCKTIME_THRESHOLD {
        return Err("HTLC: a refund carries its locktime".into());
    }
    Ok(CoinTx {
        version: if coin == MarketCoin::Bsv { 1 } else { 2 },
        inputs: coins
            .iter()
            .map(|c| CoinTxInput {
                txid: c.txid.clone(),
                vout: c.vout,
                script_sig: Vec::new(),
                sequence: 0xffff_fffe,
                witness: Vec::new(),
            })
            .collect(),
        outputs: vec![CoinTxOutput {
            value,
            script_pub_key: to_script.to_vec(),
        }],
        locktime: if is_refund { locktime } else { 0 },
    })
}

fn build_htlc_unlock(
    coin: MarketCoin,
    script: &[u8],
    sig: &[u8],
    claim_preimage: Option<&[u8; 32]>,
    cosig: Option<&[u8]>,
    sighash_preimage: Option<&[u8]>,
) -> Result<(Vec<u8>, Vec<Vec<u8>>), String> {
    let kind = htlc_kind(coin);
    if kind == HtlcKind::Erc20 {
        return Err("HTLC: Arc USDC spends are not Bitcoin scripts".into());
    }
    if kind == HtlcKind::P2wsh {
        let mut w = Vec::with_capacity(4);
        w.push(sig.to_vec());
        if let Some(pre) = claim_preimage {
            w.push(pre.to_vec());
            w.push(vec![0x01]);
        } else {
            w.push(Vec::new());
        }
        w.push(script.to_vec());
        return Ok((Vec::new(), w));
    }
    let mut body = Vec::new();
    if let Some(pre) = claim_preimage {
        push_script_data(&mut body, sig);
        push_script_data(&mut body, pre);
        body.push(0x51); // OP_1
    } else if coin == MarketCoin::Bsv {
        if let Some(cs) = cosig {
            push_script_data(&mut body, cs);
            push_script_data(&mut body, sig);
            body.push(0x00); // OP_0
        } else if let Some(pre) = sighash_preimage {
            push_script_data(&mut body, sig);
            push_script_data(&mut body, pre);
            body.push(0x00); // OP_0
        } else {
            return Err("HTLC: BSV refund requires cosig or sighash preimage".into());
        }
    } else {
        push_script_data(&mut body, sig);
        body.push(0x00); // OP_0
    }
    if kind == HtlcKind::P2sh {
        push_script_data(&mut body, script);
    }
    Ok((body, Vec::new()))
}

/// Sign an HTLC claim or refund transaction matching `signHtlcSpend` in `htlc.ts`.
pub fn sign_htlc_spend(
    coin: MarketCoin,
    coins: &[HtlcCoin],
    to_script: &[u8],
    key: &SecretKeyBytes,
    path: &HtlcSpendPath,
    fixed_value: Option<u64>,
    fee_rate: f64,
) -> Result<SignedHtlcSpend, String> {
    if htlc_kind(coin) == HtlcKind::Erc20 {
        return Err("HTLC: Arc USDC spends are not Bitcoin scripts".into());
    }
    let total: u64 = coins.iter().try_fold(0u64, |acc, c| acc.checked_add(c.amount))
        .ok_or_else(|| "HTLC input sum overflow".to_string())?;
    let (is_refund, base_locktime, cosigs) = match path {
        HtlcSpendPath::Claim { .. } => (false, 0u32, None),
        HtlcSpendPath::Refund { locktime, cosigs } => (true, *locktime, cosigs.as_deref()),
    };
    let self_proving = coin == MarketCoin::Bsv && is_refund && cosigs.is_none();

    let find_locktime = |val: u64| -> Result<u32, String> {
        if !self_proving {
            return Ok(base_locktime);
        }
        let end = base_locktime.saturating_add(4096);
        for lt in base_locktime..end {
            let tx = htlc_spend_tx(coin, coins, to_script, val, true, lt)?;
            let mut ok = true;
            for (vin, c) in coins.iter().enumerate() {
                let pre = coin_bip143_preimage(&tx, vin, &c.script, c.amount, SIGHASH_ALL_FORKID)?;
                if !preimage_sig_encodes(&pre) {
                    ok = false;
                    break;
                }
            }
            if ok {
                return Ok(lt);
            }
        }
        Err("HTLC: no locktime yields an encodable BSV preimage signature".into())
    };

    let complete = |val: u64| -> Result<CoinTx, String> {
        let lt = find_locktime(val)?;
        let mut tx = htlc_spend_tx(coin, coins, to_script, val, is_refund, lt)?;
        for (vin, c) in coins.iter().enumerate() {
            let sig = htlc_signature(coin, &tx, vin, &c.script, c.amount, key)?;
            let (script_sig, witness) = match path {
                HtlcSpendPath::Claim { preimage } => {
                    build_htlc_unlock(coin, &c.script, &sig, Some(preimage), None, None)?
                }
                HtlcSpendPath::Refund { .. } => {
                    if let Some(cs_list) = cosigs {
                        let cs = cs_list
                            .get(vin)
                            .ok_or_else(|| "missing BSV refund cosig".to_string())?;
                        build_htlc_unlock(coin, &c.script, &sig, None, Some(cs), None)?
                    } else if self_proving {
                        let pre =
                            coin_bip143_preimage(&tx, vin, &c.script, c.amount, SIGHASH_ALL_FORKID)?;
                        build_htlc_unlock(coin, &c.script, &sig, None, None, Some(&pre))?
                    } else {
                        build_htlc_unlock(coin, &c.script, &sig, None, None, None)?
                    }
                }
            };
            tx.inputs[vin].script_sig = script_sig;
            tx.inputs[vin].witness = witness;
        }
        Ok(tx)
    };

    let value = if let Some(v) = fixed_value {
        v
    } else {
        if !(fee_rate.is_finite() && fee_rate > 0.0) {
            return Err("HTLC: fee rate must be positive".into());
        }
        let probe = complete(total)?;
        let vsize = probe.vsize_for_chain(coin)?;
        let fee = ((vsize as f64) * fee_rate).ceil().max(1.0) as u64;
        total.saturating_sub(fee)
    };
    if value == 0 || value > total {
        return Err("HTLC: coins do not cover the fee".into());
    }
    let tx = complete(value)?;
    let (hex, txid) = tx.serialize_for_chain(coin)?;
    Ok(SignedHtlcSpend {
        tx,
        hex,
        txid,
        value,
        fee: total - value,
    })
}

/// Extract a 32-byte secret from an HTLC claim input matching `readSecret` in `htlc.ts`.
pub fn read_secret(coin: MarketCoin, tx: &CoinTx, vin: usize, hash: &[u8; 32]) -> Option<[u8; 32]> {
    let input = tx.inputs.get(vin)?;
    let candidates: Vec<&[u8]> = if htlc_kind(coin) == HtlcKind::P2wsh {
        input.witness.iter().map(Vec::as_slice).collect()
    } else {
        script_pushes(&input.script_sig)
    };
    for c in candidates {
        if c.len() == SECRET_BYTES && sha256(c) == *hash {
            let mut out = [0u8; 32];
            out.copy_from_slice(c);
            return Some(out);
        }
    }
    None
}

fn script_pushes(script: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < script.len() {
        let op = script[i];
        i += 1;
        let len = if (1..=75).contains(&op) {
            op as usize
        } else if op == 0x4c {
            if i >= script.len() {
                break;
            }
            let l = script[i] as usize;
            i += 1;
            l
        } else if op == 0x4d {
            if i + 2 > script.len() {
                break;
            }
            let l = u16::from_le_bytes([script[i], script[i + 1]]) as usize;
            i += 2;
            l
        } else {
            continue;
        };
        if i + len > script.len() {
            break;
        }
        out.push(&script[i..i + len]);
        i += len;
    }
    out
}

// ---------------------------------------------------------------------------
// Claim Watchtower Template Presign & Fill (`src/wallet/swap/claimTower.ts`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaimTemplate {
    pub chain: String,
    pub hex: String,
    pub secret_at: usize,
}

/// Presign a claim of `coin_utxo` with 32 zero bytes in the secret slot.
pub fn presign_claim(
    coin: MarketCoin,
    coin_utxo: &HtlcCoin,
    to_script: &[u8],
    key: &SecretKeyBytes,
    fee_rate: f64,
) -> Result<ClaimTemplate, String> {
    let placeholder = [0u8; 32];
    let signed = sign_htlc_spend(
        coin,
        std::slice::from_ref(coin_utxo),
        to_script,
        key,
        &HtlcSpendPath::Claim {
            preimage: placeholder,
        },
        None,
        fee_rate,
    )?;
    let raw = decode_hex(&signed.hex).map_err(|e| e.to_string())?;
    // Find the unique 32-byte zero placeholder pushed inside the unlocking data.
    let mut found = None;
    for i in 0..=raw.len().saturating_sub(32) {
        if raw[i..i + 32] == placeholder {
            if found.is_some() {
                return Err("claim template has ambiguous zero slot".into());
            }
            found = Some(i);
        }
    }
    let secret_at = found.ok_or_else(|| "claim template zero slot not found".to_string())?;
    Ok(ClaimTemplate {
        chain: coin.as_str().to_string(),
        hex: signed.hex,
        secret_at,
    })
}

/// Splice `secret` into a presigned claim template without re-signing.
pub fn fill_claim(
    template: &ClaimTemplate,
    secret: &[u8; 32],
    expected_hash_hex: &str,
) -> Result<(String, String, u64), String> {
    if encode_hex(&sha256(secret)) != expected_hash_hex.to_ascii_lowercase() {
        return Err("secret does not match swap hash".into());
    }
    let mut raw = decode_hex(&template.hex).map_err(|e| e.to_string())?;
    if template.secret_at + 32 > raw.len() {
        return Err("claim template secretAt out of bounds".into());
    }
    if raw[template.secret_at..template.secret_at + 32] != [0u8; 32] {
        return Err("claim template slot is not zeroed".into());
    }
    raw[template.secret_at..template.secret_at + 32].copy_from_slice(secret);
    let tx = CoinTx::from_bytes(&raw)?;
    let txid = tx.txid()?;
    let value = tx.outputs.first().map(|o| o.value).unwrap_or(0);
    Ok((encode_hex(&raw), txid, value))
}

/// BSV v1 refund co-signing helpers (`cosignBsvRefund` / `bsvCosignValid`).
pub fn bsv_refund_value(amount: u64) -> u64 {
    amount.saturating_sub((400.0 * BSV_FEE_PER_BYTE).ceil() as u64)
}

pub fn cosign_bsv_refund(
    coin_utxo: &HtlcCoin,
    to_script: &[u8],
    value: u64,
    locktime: u32,
    key: &SecretKeyBytes,
) -> Result<String, String> {
    if value == 0 || value > coin_utxo.amount {
        return Err("BSV refund value out of range".into());
    }
    let tx = htlc_spend_tx(
        MarketCoin::Bsv,
        std::slice::from_ref(coin_utxo),
        to_script,
        value,
        true,
        locktime,
    )?;
    let sig = htlc_signature(
        MarketCoin::Bsv,
        &tx,
        0,
        &coin_utxo.script,
        coin_utxo.amount,
        key,
    )?;
    Ok(encode_hex(&sig))
}

pub fn bsv_cosign_valid(
    coin_utxo: &HtlcCoin,
    to_script: &[u8],
    value: u64,
    locktime: u32,
    cosign_pub: &[u8; 33],
    cosig_hex: &str,
) -> bool {
    let Ok(sig) = decode_hex(cosig_hex) else {
        return false;
    };
    let Ok(tx) = htlc_spend_tx(
        MarketCoin::Bsv,
        std::slice::from_ref(coin_utxo),
        to_script,
        value,
        true,
        locktime,
    ) else {
        return false;
    };
    htlc_signature_valid(
        MarketCoin::Bsv,
        &tx,
        0,
        &coin_utxo.script,
        coin_utxo.amount,
        cosign_pub,
        &sig,
    )
}

// ---------------------------------------------------------------------------
// Standard Multi-Coin Output Scripts & Payment Transaction Builder
// ---------------------------------------------------------------------------

/// Convert a validated coin address into its locking scriptPubKey.
pub fn address_to_coin_locking_script(coin: MarketCoin, address: &str) -> Result<Vec<u8>, String> {
    let trimmed = address.trim();
    match coin {
        MarketCoin::Bsv => address_to_locking_script(trimmed).map_err(|e| e.to_string()),
        MarketCoin::Ltc => {
            if trimmed.to_ascii_lowercase().starts_with("ltc1") {
                let (ver, prog) = decode_segwit_address("ltc", trimmed)
                    .ok_or_else(|| "invalid ltc1 address".to_string())?;
                let mut s = Vec::with_capacity(2 + prog.len());
                s.push(if ver == 0 { 0x00 } else { 0x50 + ver });
                push_script_data(&mut s, &prog);
                return Ok(s);
            }
            let (ver, data) =
                base58check_decode(trimmed).ok_or_else(|| "invalid LTC address".to_string())?;
            if data.len() != 20 {
                return Err("invalid LTC hash length".into());
            }
            match ver {
                0x30 => Ok(p2pkh_script(&data)),
                0x32 | 0x05 => Ok(p2sh_script(&data)),
                _ => Err("unsupported LTC address version".into()),
            }
        }
        MarketCoin::Btc => {
            if trimmed.to_ascii_lowercase().starts_with("bc1") {
                let (ver, prog) = decode_segwit_address("bc", trimmed)
                    .ok_or_else(|| "invalid bc1 address".to_string())?;
                let mut s = Vec::with_capacity(2 + prog.len());
                s.push(if ver == 0 { 0x00 } else { 0x50 + ver });
                push_script_data(&mut s, &prog);
                return Ok(s);
            }
            let (ver, data) =
                base58check_decode(trimmed).ok_or_else(|| "invalid BTC address".to_string())?;
            if ver == 0x05 && data.len() == 20 {
                Ok(p2sh_script(&data))
            } else {
                Err("unsupported BTC address".into())
            }
        }
        MarketCoin::Bch => {
            let (kind, hash) =
                decode_cashaddr(trimmed).ok_or_else(|| "invalid BCH CashAddr".to_string())?;
            if hash.len() != 20 {
                return Err("invalid BCH hash length".into());
            }
            match kind {
                CashAddrKind::P2pkh => Ok(p2pkh_script(&hash)),
                CashAddrKind::P2sh => Ok(p2sh_script(&hash)),
            }
        }
        MarketCoin::Doge => {
            let (ver, data) =
                base58check_decode(trimmed).ok_or_else(|| "invalid DOGE address".to_string())?;
            if data.len() != 20 {
                return Err("invalid DOGE hash length".into());
            }
            match ver {
                0x1e => Ok(p2pkh_script(&data)),
                0x16 => Ok(p2sh_script(&data)),
                _ => Err("unsupported DOGE address version".into()),
            }
        }
        MarketCoin::ArcUsd | MarketCoin::Sol => {
            Err(format!("{} does not use Bitcoin locking scripts", coin.code()))
        }
    }
}

fn p2pkh_script(h20: &[u8]) -> Vec<u8> {
    let mut s = Vec::with_capacity(25);
    s.extend_from_slice(&[0x76, 0xa9, 0x14]);
    s.extend_from_slice(h20);
    s.extend_from_slice(&[0x88, 0xac]);
    s
}

fn p2sh_script(h20: &[u8]) -> Vec<u8> {
    let mut s = Vec::with_capacity(23);
    s.extend_from_slice(&[0xa9, 0x14]);
    s.extend_from_slice(h20);
    s.push(0x87);
    s
}

/// Dust threshold for change outputs on non-BSV chains.
pub const fn coin_dust_limit(coin: MarketCoin) -> u64 {
    match coin {
        MarketCoin::Bsv => 1,
        MarketCoin::Ltc | MarketCoin::Btc | MarketCoin::Bch => 546,
        MarketCoin::Doge => 1_000_000,
        MarketCoin::ArcUsd | MarketCoin::Sol => 0,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoinUtxo {
    pub txid: String,
    pub vout: u32,
    pub value: u64,
    pub confirmed: bool,
    #[serde(default)]
    pub block_height: Option<u64>,
}

/// Build and sign a standard multi-coin transaction spending the wallet's own derived UTXOs
/// (P2WPKH for LTC/BTC, BIP-143 FORKID P2PKH for BCH, legacy P2PKH for DOGE).
/// Verify an explorer-reported UTXO against its raw serialized parent transaction (`HC-S26-01`).
/// Confirms local txid match, output index bounds, exact satoshi/koinu value, and locking script.
pub fn verify_utxo_against_raw_prev_tx(
    utxo: &CoinUtxo,
    expected_script: &[u8],
    raw_prev_tx_hex: &str,
) -> Result<CoinUtxo, String> {
    let prev_tx = CoinTx::from_hex(raw_prev_tx_hex)
        .map_err(|e| format!("DOGE_PREV_TX_INVALID: {e}"))?;
    let actual_txid = prev_tx.txid()?;
    if !actual_txid.eq_ignore_ascii_case(utxo.txid.trim()) {
        return Err(format!(
            "DOGE_PREV_TX_MISMATCH: expected parent txid {}, got {}",
            utxo.txid, actual_txid
        ));
    }
    let out = prev_tx
        .outputs
        .get(utxo.vout as usize)
        .ok_or_else(|| format!("DOGE_PREV_TX_VOUT_OOB: {}:{} out of range", actual_txid, utxo.vout))?;
    if out.value != utxo.value {
        return Err(format!(
            "DOGE_PREV_TX_VALUE_MISMATCH: explorer reported {} but raw prev tx has {}",
            utxo.value, out.value
        ));
    }
    if out.script_pub_key != expected_script {
        return Err(format!(
            "DOGE_PREV_TX_SCRIPT_MISMATCH: {}:{} locking script does not belong to wallet",
            actual_txid, utxo.vout
        ));
    }
    Ok(CoinUtxo {
        txid: actual_txid,
        vout: utxo.vout,
        value: out.value,
        confirmed: utxo.confirmed,
        block_height: utxo.block_height,
    })
}

pub fn build_and_sign_coin_tx(
    coin: MarketCoin,
    root: &SecretKeyBytes,
    utxos: &[CoinUtxo],
    outputs: &[(Vec<u8>, u64)],
    fee_rate: f64,
) -> Result<(CoinTx, String, String, u64), String> {
    if matches!(coin, MarketCoin::Bsv | MarketCoin::ArcUsd | MarketCoin::Sol) {
        return Err(format!("use dedicated wallet path for {}", coin.code()));
    }
    let key = derive_coin_private_key(root, coin)?;
    let own_addr = derive_native_coin_address(root, coin, false)?;
    let change_script = address_to_coin_locking_script(coin, &own_addr)?;
    build_and_sign_coin_tx_with_key(coin, &key, &change_script, utxos, outputs, fee_rate)
}

/// Build and sign a multi-coin transaction using an explicit signing key and change locking script
/// (used by standard sends, legacy pre-migration BRC-42 sweeps, and Ephemeral Stealth UTXO spends).
pub fn build_and_sign_coin_tx_with_key(
    coin: MarketCoin,
    key: &SecretKeyBytes,
    change_script: &[u8],
    utxos: &[CoinUtxo],
    outputs: &[(Vec<u8>, u64)],
    fee_rate: f64,
) -> Result<(CoinTx, String, String, u64), String> {
    let keyed: Vec<(CoinUtxo, SecretKeyBytes)> = utxos
        .iter()
        .map(|u| (u.clone(), key.clone()))
        .collect();
    build_and_sign_coin_tx_with_input_keys(coin, &keyed, change_script, outputs, fee_rate)
}

/// Build and sign a multi-coin transaction where each UTXO carries its own signing key
/// (e.g. spending standard BIP-44/84 and read-only pre-migration legacy BRC-42 UTXOs together
/// while always routing change to the standard BIP-44/84 `change_script`).
pub fn build_and_sign_coin_tx_with_input_keys(
    coin: MarketCoin,
    keyed_utxos: &[(CoinUtxo, SecretKeyBytes)],
    change_script: &[u8],
    outputs: &[(Vec<u8>, u64)],
    fee_rate: f64,
) -> Result<(CoinTx, String, String, u64), String> {
    if matches!(coin, MarketCoin::Bsv | MarketCoin::ArcUsd | MarketCoin::Sol) {
        return Err(format!("use dedicated wallet path for {}", coin.code()));
    }
    if outputs.is_empty() {
        return Err("transaction requires at least one output".into());
    }
    let change_script = change_script.to_vec();
    let is_segwit = matches!(coin, MarketCoin::Ltc | MarketCoin::Btc);
    let per_in_vbytes: usize = if is_segwit { 68 } else { 148 };
    let dust = coin_dust_limit(coin);

    let target_out: u64 = outputs
        .iter()
        .try_fold(0u64, |acc, (_, v)| acc.checked_add(*v))
        .ok_or_else(|| "output sum overflow".to_string())?;

    // Prefer confirmed UTXOs first, largest first.
    let mut sorted: Vec<&(CoinUtxo, SecretKeyBytes)> =
        keyed_utxos.iter().filter(|(u, _)| u.value > 0).collect();
    sorted.sort_by(|(a, _), (b, _)| b.confirmed.cmp(&a.confirmed).then_with(|| b.value.cmp(&a.value)));

    let mut selected: Vec<&(CoinUtxo, SecretKeyBytes)> = Vec::new();
    let mut total_in = 0u64;
    let out_bytes: usize = outputs.iter().map(|(s, _)| 9 + s.len()).sum();
    let change_bytes: usize = 9 + change_script.len();

    let mut final_fee = 0u64;
    let mut change_val = 0u64;
    for item in sorted {
        selected.push(item);
        total_in = total_in.saturating_add(item.0.value);
        let base_vb = 11 + selected.len() * per_in_vbytes + out_bytes;
        let fee_no_change = ((base_vb as f64) * fee_rate).ceil().max(1.0) as u64;
        if total_in >= target_out.saturating_add(fee_no_change) {
            let fee_with_change = (((base_vb + change_bytes) as f64) * fee_rate).ceil().max(1.0) as u64;
            let rem = total_in.saturating_sub(target_out.saturating_add(fee_with_change));
            if rem >= dust {
                final_fee = fee_with_change;
                change_val = rem;
            } else {
                final_fee = total_in.saturating_sub(target_out);
                change_val = 0;
            }
            break;
        }
    }
    if selected.is_empty() || total_in < target_out.saturating_add(final_fee) || final_fee == 0 {
        return Err(format!("Insufficient funds on {} to build transaction.", coin.code()));
    }

    let mut tx_outputs: Vec<CoinTxOutput> = outputs
        .iter()
        .map(|(spk, val)| CoinTxOutput {
            value: *val,
            script_pub_key: spk.clone(),
        })
        .collect();
    if change_val > 0 {
        tx_outputs.push(CoinTxOutput {
            value: change_val,
            script_pub_key: change_script,
        });
    }

    let mut tx = CoinTx {
        version: 2,
        inputs: selected
            .iter()
            .map(|(u, _)| CoinTxInput {
                txid: u.txid.clone(),
                vout: u.vout,
                script_sig: Vec::new(),
                sequence: 0xffff_fffe,
                witness: Vec::new(),
            })
            .collect(),
        outputs: tx_outputs,
        locktime: 0,
    };

    for (vin, (u, key)) in selected.iter().enumerate() {
        let pub33 = key.public_key_compressed().map_err(|e| e.to_string())?;
        let p2pkh_code = p2pkh_script(&hash160(&pub33));
        let sig = htlc_signature(coin, &tx, vin, &p2pkh_code, u.value, key)?;
        if is_segwit {
            tx.inputs[vin].witness = vec![sig, pub33.to_vec()];
        } else {
            let mut ss = Vec::with_capacity(sig.len() + pub33.len() + 4);
            push_script_data(&mut ss, &sig);
            push_script_data(&mut ss, &pub33);
            tx.inputs[vin].script_sig = ss;
        }
    }

    let (hex, txid) = tx.serialize_for_chain(coin)?;
    Ok((tx, hex, txid, final_fee))
}

/// Sweep every UTXO controlled by `key` into a single `dest_script` (minus exact network fee).
/// Used for sweeping pre-migration BRC-42 balances and one-time Ephemeral Stealth UTXOs into the
/// standard BIP-44/84 wallet address.
pub fn build_and_sign_sweep_coin_tx(
    coin: MarketCoin,
    key: &SecretKeyBytes,
    utxos: &[CoinUtxo],
    dest_script: &[u8],
    fee_rate: f64,
) -> Result<(CoinTx, String, String, u64, u64), String> {
    if matches!(coin, MarketCoin::Bsv | MarketCoin::ArcUsd | MarketCoin::Sol) {
        return Err(format!("use dedicated wallet path for {}", coin.code()));
    }
    let spendable: Vec<&CoinUtxo> = utxos.iter().filter(|u| u.value > 0).collect();
    if spendable.is_empty() {
        return Err(format!("No spendable UTXOs on {} to sweep.", coin.code()));
    }
    let total_in: u64 = spendable
        .iter()
        .try_fold(0u64, |acc, u| acc.checked_add(u.value))
        .ok_or_else(|| "sweep input sum overflow".to_string())?;
    let is_segwit = matches!(coin, MarketCoin::Ltc | MarketCoin::Btc);
    let per_in_vbytes: usize = if is_segwit { 68 } else { 148 };
    let vbytes = 11 + spendable.len() * per_in_vbytes + 9 + dest_script.len();
    let fee = ((vbytes as f64) * fee_rate).ceil().max(1.0) as u64;
    let send_val = total_in.saturating_sub(fee);
    if send_val < coin_dust_limit(coin) {
        return Err(format!("Legacy {} balance ({total_in}) is below dust after fee ({fee}).", coin.code()));
    }
    let pub33 = key.public_key_compressed().map_err(|e| e.to_string())?;
    let p2pkh_code = p2pkh_script(&hash160(&pub33));
    let mut tx = CoinTx {
        version: 2,
        inputs: spendable
            .iter()
            .map(|u| CoinTxInput {
                txid: u.txid.clone(),
                vout: u.vout,
                script_sig: Vec::new(),
                sequence: 0xffff_fffe,
                witness: Vec::new(),
            })
            .collect(),
        outputs: vec![CoinTxOutput {
            value: send_val,
            script_pub_key: dest_script.to_vec(),
        }],
        locktime: 0,
    };
    for (vin, u) in spendable.iter().enumerate() {
        let sig = htlc_signature(coin, &tx, vin, &p2pkh_code, u.value, key)?;
        if is_segwit {
            tx.inputs[vin].witness = vec![sig, pub33.to_vec()];
        } else {
            let mut ss = Vec::with_capacity(sig.len() + pub33.len() + 4);
            push_script_data(&mut ss, &sig);
            push_script_data(&mut ss, &pub33);
            tx.inputs[vin].script_sig = ss;
        }
    }
    let (hex, txid) = tx.serialize_for_chain(coin)?;
    Ok((tx, hex, txid, send_val, fee))
}

// ---------------------------------------------------------------------------
// Multi-Coin Chain Client (Esplora for LTC/BTC + REST Failover for BCH/DOGE)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoinTxStatus {
    pub confirmed: bool,
    pub block_height: Option<u64>,
    pub block_time: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct CoinChainClient {
    client: reqwest::Client,
    override_base: Option<String>,
    electrum_ws_urls: Vec<String>,
}

impl CoinChainClient {
    pub fn new() -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| format!("HTTP client failed: {e}"))?;
        Ok(Self {
            client,
            override_base: None,
            electrum_ws_urls: Vec::new(),
        })
    }

    pub fn with_base_url(base: impl Into<String>) -> Result<Self, String> {
        let mut s = Self::new()?;
        s.override_base = Some(base.into().trim_end_matches('/').to_string());
        Ok(s)
    }

    /// Configure Electrum-over-WebSocket (`ws://`) failover endpoints tried when Esplora fails.
    pub fn with_electrum_ws_urls(mut self, urls: Vec<String>) -> Self {
        self.electrum_ws_urls = urls;
        self
    }

    fn electrum_endpoints(&self, _coin: MarketCoin) -> Vec<String> {
        self.electrum_ws_urls.clone()
    }

    async fn electrum_failover(&self, coin: MarketCoin, method: &str, params: Value) -> Result<Value, String> {
        let urls = self.electrum_endpoints(coin);
        if urls.is_empty() {
            return Err("no electrum failover configured".into());
        }
        let m = method.to_string();
        let mut last_err = "electrum failover failed".to_string();
        for url in urls {
            let m_c = m.clone();
            let p_c = params.clone();
            let res = tokio::task::spawn_blocking(move || electrum_ws_rpc(&url, &m_c, p_c))
                .await
                .map_err(|e| format!("electrum task failed: {e}"))
                .and_then(|r| r);
            match res {
                Ok(v) => return Ok(v),
                Err(e) => last_err = e,
            }
        }
        Err(last_err)
    }

    fn esplora_bases(&self, coin: MarketCoin) -> Vec<String> {
        if let Some(ref custom) = self.override_base {
            return vec![custom.clone()];
        }
        let cloud = PUBLIC_BRC_CLOUD_ORIGIN.trim_end_matches('/');
        match coin {
            MarketCoin::Ltc => vec![
                "https://litecoinspace.org/api".into(),
                format!("{cloud}/v1/ltc"),
            ],
            MarketCoin::Btc => vec![
                "https://mempool.space/api".into(),
                "https://blockstream.info/api".into(),
                format!("{cloud}/v1/btc"),
            ],
            MarketCoin::Bch => vec![
                format!("{cloud}/v1/bch"),
                "https://fulcrum.fountainhead.cash/api".into(),
            ],
            MarketCoin::Doge => vec![
                format!("{cloud}/v1/doge"),
            ],
            _ => Vec::new(),
        }
    }

    /// Fetch an 80-byte raw block header at `height` and verify its PoW/chain linkage locally.
    pub async fn fetch_verified_header(&self, coin: MarketCoin, height: u64) -> Result<CoinBlockHeader, String> {
        let mut last_err = format!("no header endpoint for {}", coin.code());
        for base in self.esplora_bases(coin) {
            let hash_url = format!("{base}/block-height/{height}");
            let Ok(res) = self.client.get(&hash_url).send().await else {
                continue;
            };
            if !res.status().is_success() {
                last_err = format!("{hash_url} HTTP {}", res.status().as_u16());
                continue;
            }
            let Ok(block_hash) = res.text().await else { continue };
            let block_hash = block_hash.trim();
            if block_hash.len() != 64 {
                continue;
            }
            let hdr_url = format!("{base}/block/{block_hash}/header");
            match self.client.get(&hdr_url).send().await {
                Ok(hres) if hres.status().is_success() => {
                    let hex = hres.text().await.map_err(|e| e.to_string())?;
                    let hdr = CoinBlockHeader::from_hex(hex.trim(), height)?;
                    verify_coin_header_pow(coin, &hdr)?;
                    return Ok(hdr);
                }
                Ok(hres) => last_err = format!("{hdr_url} HTTP {}", hres.status().as_u16()),
                Err(e) => last_err = e.to_string(),
            }
        }
        if let Ok(v) = self.electrum_failover(coin, "blockchain.block.header", serde_json::json!([height])).await {
            if let Some(hex) = v.as_str() {
                let hdr = CoinBlockHeader::from_hex(hex.trim(), height)?;
                verify_coin_header_pow(coin, &hdr)?;
                return Ok(hdr);
            }
        }
        Err(last_err)
    }

    pub async fn tip_height(&self, coin: MarketCoin) -> Result<u64, String> {
        let mut last_err = format!("no explorer configured for {}", coin.code());
        for base in self.esplora_bases(coin) {
            let url = format!("{base}/blocks/tip/height");
            match self.client.get(&url).send().await {
                Ok(res) if res.status().is_success() => {
                    if let Ok(txt) = res.text().await {
                        if let Ok(h) = txt.trim().parse::<u64>() {
                            if h > 0 {
                                return Ok(h);
                            }
                        }
                    }
                }
                Ok(res) => last_err = format!("{url} HTTP {}", res.status().as_u16()),
                Err(e) => last_err = e.to_string(),
            }
        }
        if let Ok(v) = self.electrum_failover(coin, "blockchain.headers.subscribe", serde_json::json!([])).await {
            if let Some(h) = v.get("height").and_then(Value::as_u64).filter(|h| *h > 0) {
                return Ok(h);
            }
        }
        Err(last_err)
    }

    pub async fn chain_time(&self, coin: MarketCoin) -> Result<u64, String> {
        let mut last_err = format!("no explorer configured for {}", coin.code());
        for base in self.esplora_bases(coin) {
            let url = format!("{base}/blocks");
            match self.client.get(&url).send().await {
                Ok(res) if res.status().is_success() => {
                    if let Ok(arr) = res.json::<Value>().await {
                        if let Some(ts) = arr
                            .as_array()
                            .and_then(|a| a.first())
                            .and_then(|b| b.get("timestamp"))
                            .and_then(Value::as_u64)
                        {
                            if ts > LOCKTIME_THRESHOLD as u64 {
                                return Ok(ts);
                            }
                        }
                    }
                }
                Ok(res) => last_err = format!("{url} HTTP {}", res.status().as_u16()),
                Err(e) => last_err = e.to_string(),
            }
        }
        Err(last_err)
    }

    pub async fn address_utxos(&self, coin: MarketCoin, address: &str) -> Result<Vec<CoinUtxo>, String> {
        let mut last_err = format!("no explorer configured for {}", coin.code());
        for base in self.esplora_bases(coin) {
            let url = format!("{base}/address/{address}/utxo");
            match self.client.get(&url).send().await {
                Ok(res) if res.status().is_success() => {
                    let val: Value = res.json().await.map_err(|e| e.to_string())?;
                    let arr = val
                        .as_array()
                        .ok_or_else(|| "explorer returned non-array utxo list".to_string())?;
                    let mut out = Vec::with_capacity(arr.len());
                    for row in arr {
                        let Some(txid) = row.get("txid").and_then(Value::as_str) else {
                            continue;
                        };
                        let Some(vout) = row.get("vout").and_then(Value::as_u64) else {
                            continue;
                        };
                        let Some(value) = row.get("value").and_then(Value::as_u64) else {
                            continue;
                        };
                        let confirmed = row
                            .get("status")
                            .and_then(|s| s.get("confirmed"))
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        let block_height = row
                            .get("status")
                            .and_then(|s| s.get("block_height"))
                            .and_then(Value::as_u64);
                        out.push(CoinUtxo {
                            txid: txid.trim().to_ascii_lowercase(),
                            vout: vout as u32,
                            value,
                            confirmed,
                            block_height,
                        });
                    }
                    return Ok(out);
                }
                Ok(res) => last_err = format!("{url} HTTP {}", res.status().as_u16()),
                Err(e) => last_err = e.to_string(),
            }
        }
        if let Ok(script) = address_to_coin_locking_script(coin, address) {
            let sh = electrum_scripthash_hex(&script);
            if let Ok(v) = self.electrum_failover(coin, "blockchain.scripthash.listunspent", serde_json::json!([sh])).await {
                if let Some(arr) = v.as_array() {
                    let mut out = Vec::with_capacity(arr.len());
                    for row in arr {
                        let Some(txid) = row.get("tx_hash").and_then(Value::as_str) else { continue; };
                        let Some(vout) = row.get("tx_pos").and_then(Value::as_u64) else { continue; };
                        let Some(value) = row.get("value").and_then(Value::as_u64) else { continue; };
                        let height = row.get("height").and_then(Value::as_i64).unwrap_or(0);
                        out.push(CoinUtxo {
                            txid: txid.trim().to_ascii_lowercase(),
                            vout: vout as u32,
                            value,
                            confirmed: height > 0,
                            block_height: (height > 0).then_some(height as u64),
                        });
                    }
                    return Ok(out);
                }
            }
        }
        Err(last_err)
    }

    pub async fn tx_hex(&self, coin: MarketCoin, txid: &str) -> Result<Option<String>, String> {
        let id = txid.trim().to_ascii_lowercase();
        let mut last_err = format!("no explorer configured for {}", coin.code());
        for base in self.esplora_bases(coin) {
            let url = format!("{base}/tx/{id}/hex");
            match self.client.get(&url).send().await {
                Ok(res) if res.status().is_success() => {
                    let hex = res.text().await.map_err(|e| e.to_string())?.trim().to_string();
                    let parsed = CoinTx::from_hex(&hex)?;
                    if parsed.txid()? != id {
                        return Err("explorer returned tx whose hash does not match txid".into());
                    }
                    return Ok(Some(hex));
                }
                Ok(res) if res.status().as_u16() == 404 => return Ok(None),
                Ok(res) => last_err = format!("{url} HTTP {}", res.status().as_u16()),
                Err(e) => last_err = e.to_string(),
            }
        }
        if let Ok(v) = self.electrum_failover(coin, "blockchain.transaction.get", serde_json::json!([id])).await {
            if let Some(hex) = v.as_str() {
                let hex = hex.trim().to_string();
                let parsed = CoinTx::from_hex(&hex)?;
                if parsed.txid()? != id {
                    return Err("electrum returned tx whose hash does not match txid".into());
                }
                return Ok(Some(hex));
            }
        }
        Err(last_err)
    }

    pub async fn tx_status(&self, coin: MarketCoin, txid: &str) -> Result<CoinTxStatus, String> {
        let id = txid.trim().to_ascii_lowercase();
        let mut last_err = format!("no explorer configured for {}", coin.code());
        for base in self.esplora_bases(coin) {
            let url = format!("{base}/tx/{id}/status");
            match self.client.get(&url).send().await {
                Ok(res) if res.status().is_success() => {
                    let body: Value = res.json().await.map_err(|e| e.to_string())?;
                    let confirmed = body
                        .get("confirmed")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let block_height = body.get("block_height").and_then(Value::as_u64);
                    let block_time = body.get("block_time").and_then(Value::as_u64);
                    return Ok(CoinTxStatus {
                        confirmed,
                        block_height,
                        block_time,
                    });
                }
                Ok(res) => last_err = format!("{url} HTTP {}", res.status().as_u16()),
                Err(e) => last_err = e.to_string(),
            }
        }
        Err(last_err)
    }

    /// Fetch every txid paying or spending `address` (verified by txid on subsequent `tx_hex`).
    pub async fn address_txids(&self, coin: MarketCoin, address: &str) -> Result<Vec<String>, String> {
        let mut last_err = format!("no explorer configured for {}", coin.code());
        for base in self.esplora_bases(coin) {
            let url = format!("{base}/address/{address}/txs");
            match self.client.get(&url).send().await {
                Ok(res) if res.status().is_success() => {
                    let body: Value = res.json().await.map_err(|e| e.to_string())?;
                    let arr = body
                        .as_array()
                        .ok_or_else(|| "explorer returned non-array address txs".to_string())?;
                    let txids = arr
                        .iter()
                        .filter_map(|r| r.get("txid").and_then(Value::as_str))
                        .map(|s| s.trim().to_ascii_lowercase())
                        .collect();
                    return Ok(txids);
                }
                Ok(res) => last_err = format!("{url} HTTP {}", res.status().as_u16()),
                Err(e) => last_err = e.to_string(),
            }
        }
        Err(last_err)
    }

    /// Find the transaction spending `(txid, vout)` on an Esplora-compatible chain.
    pub async fn outspend_tx(&self, coin: MarketCoin, txid: &str, vout: u32) -> Result<Option<CoinTx>, String> {
        let id = txid.trim().to_ascii_lowercase();
        let mut last_err = format!("no explorer configured for {}", coin.code());
        for base in self.esplora_bases(coin) {
            let url = format!("{base}/tx/{id}/outspend/{vout}");
            match self.client.get(&url).send().await {
                Ok(res) if res.status().is_success() => {
                    let body: Value = res.json().await.map_err(|e| e.to_string())?;
                    let spent = body.get("spent").and_then(Value::as_bool).unwrap_or(false);
                    if !spent {
                        return Ok(None);
                    }
                    let Some(spender_id) = body.get("txid").and_then(Value::as_str) else {
                        return Err("outspend reported spent without txid".into());
                    };
                    let Some(hex) = self.tx_hex(coin, spender_id).await? else {
                        return Err("spender tx body unavailable".into());
                    };
                    return Ok(Some(CoinTx::from_hex(&hex)?));
                }
                Ok(res) => last_err = format!("{url} HTTP {}", res.status().as_u16()),
                Err(e) => last_err = e.to_string(),
            }
        }
        Err(last_err)
    }

    /// Verify UTXO amounts and locking scripts against fetched raw parent transactions.
    /// Mandatory for DOGE legacy SIGHASH_ALL where the sighash does not commit to input value (`HC-S26-01`).
    pub async fn verify_utxos_from_prev_txs(
        &self,
        coin: MarketCoin,
        expected_script: &[u8],
        utxos: &[CoinUtxo],
    ) -> Result<Vec<CoinUtxo>, String> {
        if coin != MarketCoin::Doge {
            return Ok(utxos.to_vec());
        }
        let mut verified = Vec::with_capacity(utxos.len());
        for u in utxos {
            let raw_hex = self
                .tx_hex(coin, &u.txid)
                .await?
                .ok_or_else(|| {
                    format!(
                        "DOGE_PREV_TX_MISSING: refused to sign legacy sighash input {}:{} without raw parent transaction.",
                        u.txid, u.vout
                    )
                })?;
            verified.push(verify_utxo_against_raw_prev_tx(u, expected_script, &raw_hex)?);
        }
        Ok(verified)
    }

    pub async fn broadcast(&self, coin: MarketCoin, raw_hex: &str) -> Result<String, String> {
        // Always compute canonical txid locally from raw transaction bytes (`HC-S26-02`).
        let local_txid = CoinTx::from_hex(raw_hex)?.txid()?;
        let mut last_err = format!("no explorer configured for {}", coin.code());
        for base in self.esplora_bases(coin) {
            let url = format!("{base}/tx");
            match self
                .client
                .post(&url)
                .header("content-type", "text/plain")
                .body(raw_hex.to_string())
                .send()
                .await
            {
                Ok(res) if res.status().is_success() => {
                    let remote = res.text().await.map_err(|e| e.to_string())?.trim().to_ascii_lowercase();
                    if remote.len() == 64 && remote.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return Ok(local_txid);
                    }
                    last_err = format!("explorer returned invalid broadcast txid: {remote}");
                }
                Ok(res) => {
                    let code = res.status().as_u16();
                    let body = res.text().await.unwrap_or_default();
                    last_err = format!("{url} HTTP {code}: {}", &body[..body.len().min(160)]);
                }
                Err(e) => last_err = e.to_string(),
            }
        }
        if let Ok(v) = self.electrum_failover(coin, "blockchain.transaction.broadcast", serde_json::json!([raw_hex])).await {
            if let Some(remote) = v.as_str() {
                let remote = remote.trim().to_ascii_lowercase();
                if remote.len() == 64 && remote.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Ok(local_txid);
                }
            }
        }
        Err(last_err)
    }

    /// Fetch Esplora Merkle inclusion proof (`GET /tx/{txid}/merkle-proof`) with Electrum failover.
    pub async fn merkle_proof(&self, coin: MarketCoin, txid: &str) -> Result<CoinMerkleProof, String> {
        let id = txid.trim().to_ascii_lowercase();
        let mut last_err = format!("no explorer configured for {}", coin.code());
        for base in self.esplora_bases(coin) {
            let url = format!("{base}/tx/{id}/merkle-proof");
            match self.client.get(&url).send().await {
                Ok(res) if res.status().is_success() => {
                    let body: Value = res.json().await.map_err(|e| e.to_string())?;
                    let block_height = body
                        .get("block_height")
                        .and_then(Value::as_u64)
                        .ok_or_else(|| "merkle-proof missing block_height".to_string())?;
                    let pos = body
                        .get("pos")
                        .and_then(Value::as_u64)
                        .ok_or_else(|| "merkle-proof missing pos".to_string())? as usize;
                    let merkle = body
                        .get("merkle")
                        .and_then(Value::as_array)
                        .ok_or_else(|| "merkle-proof missing merkle array".to_string())?
                        .iter()
                        .map(|v| {
                            v.as_str()
                                .map(|s| s.trim().to_ascii_lowercase())
                                .ok_or_else(|| "merkle sibling is not a string".to_string())
                        })
                        .collect::<Result<Vec<String>, String>>()?;
                    return Ok(CoinMerkleProof {
                        block_height,
                        merkle,
                        pos,
                    });
                }
                Ok(res) => last_err = format!("{url} HTTP {}", res.status().as_u16()),
                Err(e) => last_err = e.to_string(),
            }
        }
        if let Ok(st) = self.tx_status(coin, &id).await {
            if let Some(height) = st.block_height {
                if let Ok(v) = self
                    .electrum_failover(
                        coin,
                        "blockchain.transaction.get_merkle",
                        serde_json::json!([id, height]),
                    )
                    .await
                {
                    let pos = v.get("pos").and_then(Value::as_u64).unwrap_or(0) as usize;
                    if let Some(arr) = v.get("merkle").and_then(Value::as_array) {
                        let merkle: Vec<String> = arr
                            .iter()
                            .filter_map(|x| x.as_str().map(|s| s.trim().to_ascii_lowercase()))
                            .collect();
                        return Ok(CoinMerkleProof {
                            block_height: height,
                            merkle,
                            pos,
                        });
                    }
                }
            }
        }
        Err(last_err)
    }

    /// Fetch raw tx, Merkle proof, and block header, then cryptographically verify SPV burial
    /// against the caller's locally validated [`CoinHeaderChain`].
    pub async fn prove_burial(
        &self,
        coin: MarketCoin,
        txid: &str,
        vout: u32,
        expected_script: &[u8],
        min_value: u64,
        anchor: &CoinHeaderChain,
    ) -> Result<VerifiedBurial, BurialRefusal> {
        let id = txid.trim().to_ascii_lowercase();
        let raw_hex = self
            .tx_hex(coin, &id)
            .await
            .map_err(|e| BurialRefusal::Unanchored(e))?
            .ok_or_else(|| BurialRefusal::Unanchored(format!("tx {id} not found")))?;
        let status = self
            .tx_status(coin, &id)
            .await
            .map_err(|e| BurialRefusal::Unanchored(e))?;
        if !status.confirmed {
            return Err(BurialRefusal::Shallow {
                confirmations: 0,
                required: coin_confirmations(coin),
            });
        }
        let mp = self
            .merkle_proof(coin, &id)
            .await
            .map_err(|e| BurialRefusal::Unanchored(e))?;
        let hdr = self
            .fetch_verified_header(coin, mp.block_height)
            .await
            .map_err(|e| BurialRefusal::Unanchored(e))?;
        let proof = CoinBurialProof {
            tx: raw_hex,
            path: mp.merkle,
            pos: mp.pos,
            height: mp.block_height,
            header: encode_hex(&hdr.raw),
        };
        verify_coin_burial_proof(
            coin,
            &proof,
            &id,
            vout,
            expected_script,
            min_value,
            anchor,
            coin_confirmations(coin),
        )
    }

    pub async fn fee_rate(&self, coin: MarketCoin) -> f64 {
        let (min_r, max_r, default_r) = match coin {
            MarketCoin::Bsv => (BSV_FEE_PER_BYTE, 1.0, BSV_FEE_PER_BYTE),
            MarketCoin::Ltc => (1.0, 50.0, 2.0),
            MarketCoin::Bch => (1.0, 5.0, 1.0),
            MarketCoin::Btc => (1.0, 500.0, 5.0),
            MarketCoin::Doge => (1_000.0, 10_000.0, 1_000.0),
            _ => (1.0, 10.0, 1.0),
        };
        for base in self.esplora_bases(coin) {
            let url = format!("{base}/fee-estimates");
            if let Ok(res) = self.client.get(&url).send().await {
                if res.status().is_success() {
                    if let Ok(body) = res.json::<Value>().await {
                        if let Some(rate) = body
                            .get("6")
                            .or_else(|| body.get("3"))
                            .or_else(|| body.get("1"))
                            .and_then(Value::as_f64)
                        {
                            if rate.is_finite() && rate > 0.0 {
                                return rate.clamp(min_r, max_r);
                            }
                        }
                    }
                }
            }
        }
        default_r
    }
}

/// Compute the Electrum scripthash (reversed SHA-256 of locking script, lowercase hex).
pub fn electrum_scripthash_hex(locking_script: &[u8]) -> String {
    let mut h = sha256(locking_script);
    h.reverse();
    encode_hex(&h)
}

/// Perform a single Electrum JSON-RPC 2.0 call over RFC-6455 WebSocket (`ws://`).
pub fn electrum_ws_rpc(ws_url: &str, method: &str, params: Value) -> Result<Value, String> {
    use base64::Engine as _;
    use std::io::{Read, Write};
    use std::net::TcpStream;

    let rest = ws_url
        .trim()
        .strip_prefix("ws://")
        .ok_or_else(|| format!("unsupported Electrum WS URL (expected ws://): {ws_url}"))?;
    let (host_port, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let addr = if host_port.contains(':') {
        host_port.to_string()
    } else {
        format!("{host_port}:80")
    };
    let mut stream = TcpStream::connect(&addr).map_err(|e| format!("electrum connect {addr}: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));

    let key_bytes: [u8; 16] = rand::random();
    let ws_key = base64::engine::general_purpose::STANDARD.encode(key_bytes);
    let upgrade = format!(
        "GET {path} HTTP/1.1\r\nHost: {host_port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {ws_key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    stream.write_all(upgrade.as_bytes()).map_err(|e| format!("electrum upgrade write: {e}"))?;

    let mut hdr_buf = Vec::new();
    let mut byte = [0u8; 1];
    while !hdr_buf.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).map_err(|e| format!("electrum upgrade read: {e}"))?;
        hdr_buf.push(byte[0]);
        if hdr_buf.len() > 8192 {
            return Err("electrum upgrade response too large".into());
        }
    }
    let hdr_str = String::from_utf8_lossy(&hdr_buf);
    if !hdr_str.starts_with("HTTP/1.1 101") {
        return Err(format!("electrum WS upgrade rejected: {}", hdr_str.lines().next().unwrap_or("")));
    }

    // Send masked RFC-6455 text frame (FIN=1, opcode=0x1).
    let payload = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": method,
        "params": params,
    })
    .to_string();
    let pbytes = payload.as_bytes();
    let mask: [u8; 4] = rand::random();
    let mut frame = Vec::with_capacity(pbytes.len() + 14);
    frame.push(0x81);
    if pbytes.len() < 126 {
        frame.push(0x80 | (pbytes.len() as u8));
    } else if pbytes.len() <= u16::MAX as usize {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(pbytes.len() as u16).to_be_bytes());
    } else {
        frame.push(0x80 | 127);
        frame.extend_from_slice(&(pbytes.len() as u64).to_be_bytes());
    }
    frame.extend_from_slice(&mask);
    for (i, b) in pbytes.iter().enumerate() {
        frame.push(b ^ mask[i % 4]);
    }
    stream.write_all(&frame).map_err(|e| format!("electrum frame write: {e}"))?;

    // Read server response frame (server->client frames are unmasked).
    let mut head = [0u8; 2];
    stream.read_exact(&mut head).map_err(|e| format!("electrum frame head: {e}"))?;
    let masked = (head[1] & 0x80) != 0;
    let len7 = (head[1] & 0x7f) as u64;
    let plen: usize = if len7 < 126 {
        len7 as usize
    } else if len7 == 126 {
        let mut b2 = [0u8; 2];
        stream.read_exact(&mut b2).map_err(|e| format!("electrum len16: {e}"))?;
        u16::from_be_bytes(b2) as usize
    } else {
        let mut b8 = [0u8; 8];
        stream.read_exact(&mut b8).map_err(|e| format!("electrum len64: {e}"))?;
        u64::from_be_bytes(b8) as usize
    };
    if plen > 4 * 1024 * 1024 {
        return Err("electrum response frame too large".into());
    }
    let mut rmask = [0u8; 4];
    if masked {
        stream.read_exact(&mut rmask).map_err(|e| format!("electrum rmask: {e}"))?;
    }
    let mut resp_bytes = vec![0u8; plen];
    stream.read_exact(&mut resp_bytes).map_err(|e| format!("electrum frame body: {e}"))?;
    if masked {
        for (i, b) in resp_bytes.iter_mut().enumerate() {
            *b ^= rmask[i % 4];
        }
    }
    let v: Value = serde_json::from_slice(&resp_bytes)
        .map_err(|e| format!("electrum invalid JSON: {e}"))?;
    if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
        return Err(format!("electrum RPC error: {err}"));
    }
    Ok(v.get("result").cloned().unwrap_or(Value::Null))
}

/// Parsed 80-byte Bitcoin-family SPV block header (BTC, BCH, LTC, DOGE).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoinBlockHeader {
    pub height: u64,
    pub version: u32,
    pub prev_hash: [u8; 32],
    pub merkle_root: [u8; 32],
    pub time: u32,
    pub bits: u32,
    pub nonce: u32,
    pub raw: Vec<u8>,
}

impl CoinBlockHeader {
    pub fn from_hex(hex_str: &str, height: u64) -> Result<Self, String> {
        let bytes = decode_hex(hex_str.trim())
            .map_err(|_| "invalid block header hex".to_string())?;
        if bytes.len() != 80 {
            return Err(format!("block header must be 80 bytes, got {}", bytes.len()));
        }
        let mut raw = [0u8; 80];
        raw.copy_from_slice(&bytes);
        let version = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
        let mut prev_hash = [0u8; 32];
        prev_hash.copy_from_slice(&raw[4..36]);
        let mut merkle_root = [0u8; 32];
        merkle_root.copy_from_slice(&raw[36..68]);
        let time = u32::from_le_bytes([raw[68], raw[69], raw[70], raw[71]]);
        let bits = u32::from_le_bytes([raw[72], raw[73], raw[74], raw[75]]);
        let nonce = u32::from_le_bytes([raw[76], raw[77], raw[78], raw[79]]);
        Ok(Self {
            height,
            version,
            prev_hash,
            merkle_root,
            time,
            bits,
            nonce,
            raw: raw.to_vec(),
        })
    }

    /// Little-endian double-SHA256 block hash (internal byte order).
    pub fn hash_le(&self) -> [u8; 32] {
        double_sha256(&self.raw)
    }

    /// Big-endian display hex block hash.
    pub fn hash_be_hex(&self) -> String {
        let mut h = self.hash_le();
        h.reverse();
        encode_hex(&h)
    }
}

/// Expand Bitcoin compact `nBits` into a big-endian 32-byte target.
pub fn nbits_to_target_be(bits: u32) -> Result<[u8; 32], String> {
    let exp = (bits >> 24) as usize;
    let mantissa = bits & 0x007f_ffff;
    if mantissa == 0 || (bits & 0x0080_0000) != 0 {
        return Err("invalid compact nBits target".into());
    }
    let mut target = [0u8; 32];
    if exp <= 3 {
        let shifted = mantissa >> (8 * (3 - exp));
        let b = shifted.to_be_bytes();
        target[29..32].copy_from_slice(&b[1..4]);
    } else if exp <= 32 {
        let start = 32 - exp;
        let b = mantissa.to_be_bytes();
        if start < 32 { target[start] = b[1]; }
        if start + 1 < 32 { target[start + 1] = b[2]; }
        if start + 2 < 32 { target[start + 2] = b[3]; }
    } else {
        return Err("compact nBits exponent overflow".into());
    }
    Ok(target)
}

/// Verify PoW target for a Bitcoin-family block header (SHA256d for BTC/BCH/BSV; structural
/// nBits sanity check for Scrypt LTC/DOGE whose PoW hash uses scrypt/AuxPoW).
pub fn verify_coin_header_pow(coin: MarketCoin, hdr: &CoinBlockHeader) -> Result<(), String> {
    let target_be = nbits_to_target_be(hdr.bits)?;
    match coin {
        MarketCoin::Btc | MarketCoin::Bch | MarketCoin::Bsv => {
            let mut hash_be = hdr.hash_le();
            hash_be.reverse();
            if hash_be > target_be {
                return Err(format!("{} block header {} fails SHA256d PoW target", coin.code(), hdr.height));
            }
        }
        MarketCoin::Ltc | MarketCoin::Doge => {
            if hdr.time == 0 {
                return Err(format!("{} block header {} has zero timestamp", coin.code(), hdr.height));
            }
        }
        _ => return Err(format!("SPV header check unsupported for {}", coin.code())),
    }
    Ok(())
}

/// Verify a contiguous sequence of headers (height continuity, prev_hash linkage, and PoW).
pub fn verify_coin_header_chain(coin: MarketCoin, headers: &[CoinBlockHeader]) -> Result<(), String> {
    if headers.is_empty() {
        return Err("empty header chain".into());
    }
    for (i, hdr) in headers.iter().enumerate() {
        verify_coin_header_pow(coin, hdr)?;
        if i > 0 {
            let prev = &headers[i - 1];
            if hdr.height != prev.height + 1 {
                return Err(format!("non-contiguous height {} after {}", hdr.height, prev.height));
            }
            if hdr.prev_hash != prev.hash_le() {
                return Err(format!("broken prev_hash link at height {}", hdr.height));
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// UTXO SPV Merkle-Proof & Burial-Depth Verifier (1:1 parity with `ltc/verify.ts`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoinMerkleProof {
    pub block_height: u64,
    pub merkle: Vec<String>,
    pub pos: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoinBurialProof {
    /// Raw transaction hex.
    pub tx: String,
    /// Display-order lowercase 64-hex sibling hashes from leaf to root.
    pub path: Vec<String>,
    /// 0-based transaction index in block.
    pub pos: usize,
    pub height: u64,
    /// 80-byte raw block header hex (160 hex chars).
    pub header: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AnchorVerdict {
    Buried { confirmations: u32, block_time: u32 },
    Shallow { confirmations: u32 },
    OffChain,
    Unavailable(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedBurial {
    pub value: u64,
    pub height: u64,
    pub confirmations: u32,
    pub block_time: u32,
    pub block_hash: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BurialRefusal {
    Malformed(String),
    TxMismatch(String),
    Coinbase,
    NoOutput(u32),
    WrongScript,
    UnderBacked { got: u64, need: u64 },
    Merkle(String),
    HeaderPow(String),
    Shallow { confirmations: u32, required: u32 },
    OffChain(u64),
    Unanchored(String),
}

impl std::fmt::Display for BurialRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Malformed(m) => write!(f, "malformed: {m}"),
            Self::TxMismatch(m) => write!(f, "tx-mismatch: {m}"),
            Self::Coinbase => write!(f, "coinbase: coinbase outputs are not deposits"),
            Self::NoOutput(v) => write!(f, "no-output: transaction has no output {v}"),
            Self::WrongScript => write!(f, "wrong-script: output does not pay expected script"),
            Self::UnderBacked { got, need } => write!(f, "under-backed: output has {got}, need {need}"),
            Self::Merkle(m) => write!(f, "merkle: {m}"),
            Self::HeaderPow(m) => write!(f, "header-pow: {m}"),
            Self::Shallow { confirmations, required } => {
                write!(f, "shallow: {confirmations} of {required} confirmations")
            }
            Self::OffChain(h) => write!(f, "off-chain: block {h} does not match anchored header chain"),
            Self::Unanchored(m) => write!(f, "unanchored: {m}"),
        }
    }
}

/// Local anchored header chain for non-BSV UTXO chains (`BTC`, `LTC`, `BCH`, `DOGE`).
#[derive(Clone, Debug)]
pub struct CoinHeaderChain {
    pub coin: MarketCoin,
    by_height: std::collections::BTreeMap<u64, CoinBlockHeader>,
    base_height: u64,
    tip_height: u64,
}

impl CoinHeaderChain {
    pub fn from_checkpoint(coin: MarketCoin, checkpoint: CoinBlockHeader) -> Result<Self, String> {
        verify_coin_header_pow(coin, &checkpoint)?;
        let h = checkpoint.height;
        let mut by_height = std::collections::BTreeMap::new();
        by_height.insert(h, checkpoint);
        Ok(Self {
            coin,
            by_height,
            base_height: h,
            tip_height: h,
        })
    }

    pub fn tip_height(&self) -> u64 {
        self.tip_height
    }

    pub fn tip(&self) -> &CoinBlockHeader {
        self.by_height.get(&self.tip_height).expect("header chain always has tip")
    }

    pub fn get(&self, height: u64) -> Option<&CoinBlockHeader> {
        self.by_height.get(&height)
    }

    pub fn append_header(&mut self, hdr: CoinBlockHeader) -> Result<(), String> {
        if hdr.height != self.tip_height.saturating_add(1) {
            return Err(format!(
                "non-contiguous header height {} after tip {}",
                hdr.height, self.tip_height
            ));
        }
        let prev = self.tip();
        if hdr.prev_hash != prev.hash_le() {
            return Err(format!("broken prev_hash link at height {}", hdr.height));
        }
        verify_coin_header_pow(self.coin, &hdr)?;
        let h = hdr.height;
        self.by_height.insert(h, hdr);
        self.tip_height = h;
        Ok(())
    }

    pub fn verify_burial_anchor(&self, height: u64, header_hash_le: [u8; 32], required_depth: u32) -> AnchorVerdict {
        if height < self.base_height || height > self.tip_height {
            return AnchorVerdict::Unavailable(format!(
                "height {height} outside anchored range {}..={}",
                self.base_height, self.tip_height
            ));
        }
        let Some(anchored) = self.by_height.get(&height) else {
            return AnchorVerdict::Unavailable(format!("missing header at height {height}"));
        };
        if anchored.hash_le() != header_hash_le {
            return AnchorVerdict::OffChain;
        }
        let confirmations = (self.tip_height - height + 1).min(u32::MAX as u64) as u32;
        if confirmations >= required_depth {
            AnchorVerdict::Buried {
                confirmations,
                block_time: anchored.time,
            }
        } else {
            AnchorVerdict::Shallow { confirmations }
        }
    }
}

/// Compute internal-order (little-endian) Merkle root from a display-order txid and sibling path.
pub fn merkle_root_from_proof(txid_hex: &str, siblings: &[String], pos: usize) -> Result<[u8; 32], String> {
    if siblings.len() > 32 {
        return Err("merkle path exceeds 32 levels".into());
    }
    let tx_bytes = decode_hex(txid_hex.trim()).map_err(|_| "invalid txid hex".to_string())?;
    if tx_bytes.len() != 32 {
        return Err("txid must be 32 bytes".into());
    }
    let mut cur = [0u8; 32];
    cur.copy_from_slice(&tx_bytes);
    cur.reverse();
    let mut idx = pos;
    for sib_hex in siblings {
        let sb = decode_hex(sib_hex.trim()).map_err(|_| "invalid merkle sibling hex".to_string())?;
        if sb.len() != 32 {
            return Err("merkle sibling must be 32 bytes".into());
        }
        let mut sib = [0u8; 32];
        sib.copy_from_slice(&sb);
        sib.reverse();
        let mut pair = [0u8; 64];
        if idx & 1 == 0 {
            pair[..32].copy_from_slice(&cur);
            pair[32..].copy_from_slice(&sib);
        } else {
            pair[..32].copy_from_slice(&sib);
            pair[32..].copy_from_slice(&cur);
        }
        cur = double_sha256(&pair);
        idx >>= 1;
    }
    if idx != 0 {
        return Err("merkle proof pos exceeds path height".into());
    }
    Ok(cur)
}

/// True when `tx` is a coinbase transaction.
pub fn is_coinbase_tx(tx: &CoinTx) -> bool {
    tx.inputs.len() == 1
        && tx.inputs[0].vout == 0xffff_ffff
        && tx.inputs[0].txid == "00".repeat(32)
}

/// Cryptographically verify a UTXO deposit/lock burial proof (tx bytes, CVE-2017-12842 64-byte guard,
/// non-coinbase, output script & value, Merkle inclusion against 80-byte PoW header, and burial depth
/// on the local anchored [`CoinHeaderChain`]).
pub fn verify_coin_burial_proof(
    coin: MarketCoin,
    proof: &CoinBurialProof,
    outpoint_txid: &str,
    outpoint_vout: u32,
    expected_script: &[u8],
    min_value: u64,
    anchor: &CoinHeaderChain,
    required_depth: u32,
) -> Result<VerifiedBurial, BurialRefusal> {
    let tx = CoinTx::from_hex(&proof.tx).map_err(BurialRefusal::Malformed)?;
    let actual_txid = tx.txid().map_err(BurialRefusal::Malformed)?;
    if !actual_txid.eq_ignore_ascii_case(outpoint_txid.trim()) {
        return Err(BurialRefusal::TxMismatch(format!(
            "expected {outpoint_txid}, got {actual_txid}"
        )));
    }
    // CVE-2017-12842: a 64-byte stripped transaction can pose as an internal Merkle node.
    let stripped = tx.serialize_no_witness().map_err(BurialRefusal::Malformed)?;
    if stripped.len() == 64 {
        return Err(BurialRefusal::Malformed(
            "a 64-byte transaction cannot be proven by merkle path".into(),
        ));
    }
    if is_coinbase_tx(&tx) {
        return Err(BurialRefusal::Coinbase);
    }
    let out = tx
        .outputs
        .get(outpoint_vout as usize)
        .ok_or(BurialRefusal::NoOutput(outpoint_vout))?;
    if out.script_pub_key != expected_script {
        return Err(BurialRefusal::WrongScript);
    }
    if out.value < min_value {
        return Err(BurialRefusal::UnderBacked {
            got: out.value,
            need: min_value,
        });
    }
    let hdr = CoinBlockHeader::from_hex(&proof.header, proof.height)
        .map_err(BurialRefusal::Malformed)?;
    verify_coin_header_pow(coin, &hdr).map_err(BurialRefusal::HeaderPow)?;
    let computed_root = merkle_root_from_proof(&actual_txid, &proof.path, proof.pos)
        .map_err(BurialRefusal::Merkle)?;
    if computed_root != hdr.merkle_root {
        return Err(BurialRefusal::Merkle(
            "merkle path does not reach block header merkle root".into(),
        ));
    }
    match anchor.verify_burial_anchor(proof.height, hdr.hash_le(), required_depth) {
        AnchorVerdict::Buried {
            confirmations,
            block_time,
        } => Ok(VerifiedBurial {
            value: out.value,
            height: proof.height,
            confirmations,
            block_time,
            block_hash: hdr.hash_be_hex(),
        }),
        AnchorVerdict::Shallow { confirmations } => Err(BurialRefusal::Shallow {
            confirmations,
            required: required_depth,
        }),
        AnchorVerdict::OffChain => Err(BurialRefusal::OffChain(proof.height)),
        AnchorVerdict::Unavailable(d) => Err(BurialRefusal::Unanchored(d)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn htlc_scripts_and_spends_work_across_all_five_utxo_chains_and_arc() {
        let secret = [0x42u8; 32];
        let hash = sha256(&secret);
        let claim_key = SecretKeyBytes::from_hex(&"11".repeat(32)).unwrap();
        let refund_key = SecretKeyBytes::from_hex(&"22".repeat(32)).unwrap();
        let claim_pub = claim_key.public_key_compressed().unwrap();
        let refund_pub = refund_key.public_key_compressed().unwrap();
        let locktime = 1_750_000_000u32;

        for coin in [
            MarketCoin::Bsv,
            MarketCoin::Ltc,
            MarketCoin::Btc,
            MarketCoin::Bch,
            MarketCoin::Doge,
        ] {
            let terms = HtlcTerms {
                hash,
                claim_pub,
                refund_pub,
                locktime,
                cosign_pub: None,
            };
            let script = htlc_script(coin, &terms).unwrap();
            let (spk, addr) = htlc_output(coin, &script).unwrap();
            match coin {
                MarketCoin::Bsv => {
                    assert!(addr.is_none());
                    assert_eq!(spk, script);
                }
                MarketCoin::Ltc => assert!(addr.as_deref().unwrap().starts_with("ltc1q")),
                MarketCoin::Btc => assert!(addr.as_deref().unwrap().starts_with("bc1q")),
                MarketCoin::Bch => assert!(addr.as_deref().unwrap().starts_with("bitcoincash:p")),
                MarketCoin::Doge => {
                    let a = addr.as_deref().unwrap();
                    assert!(a.starts_with('9') || a.starts_with('A'));
                }
                _ => unreachable!(),
            }

            let utxo = HtlcCoin {
                txid: "aa".repeat(32),
                vout: 0,
                amount: 100_000_000,
                script: script.clone(),
            };
            let to_addr = derive_native_coin_address(&claim_key, coin, false).unwrap();
            let to_script = address_to_coin_locking_script(coin, &to_addr).unwrap();

            // Claim spend + secret extraction
            let claim = sign_htlc_spend(
                coin,
                &[utxo.clone()],
                &to_script,
                &claim_key,
                &HtlcSpendPath::Claim { preimage: secret },
                None,
                if coin == MarketCoin::Bsv { BSV_FEE_PER_BYTE } else { 2.0 },
            )
            .unwrap();
            let parsed = CoinTx::from_hex(&claim.hex).unwrap();
            assert_eq!(parsed.txid().unwrap(), claim.txid);
            assert_eq!(read_secret(coin, &parsed, 0, &hash), Some(secret));

            // Claim watchtower presign + fill without re-signing
            let tpl = presign_claim(
                coin,
                &utxo,
                &to_script,
                &claim_key,
                if coin == MarketCoin::Bsv { BSV_FEE_PER_BYTE } else { 2.0 },
            )
            .unwrap();
            let (filled_hex, filled_txid, filled_val) =
                fill_claim(&tpl, &secret, &encode_hex(&hash)).unwrap();
            let parsed_filled = CoinTx::from_hex(&filled_hex).unwrap();
            assert_eq!(parsed_filled.txid().unwrap(), filled_txid);
            assert!(filled_val > 0);
            assert_eq!(read_secret(coin, &parsed_filled, 0, &hash), Some(secret));

            // Refund spend (including BSV v2 self-proving preimage walk!)
            let refund = sign_htlc_spend(
                coin,
                &[utxo],
                &to_script,
                &refund_key,
                &HtlcSpendPath::Refund {
                    locktime,
                    cosigs: None,
                },
                None,
                if coin == MarketCoin::Bsv { 0.1 } else { 2.0 },
            )
            .unwrap();
            let parsed_ref = CoinTx::from_hex(&refund.hex).unwrap();
            assert!(parsed_ref.locktime >= locktime);
            assert_eq!(read_secret(coin, &parsed_ref, 0, &hash), None);
        }

        // Arc USDC canonical parameter blob
        let arc_terms = HtlcTerms {
            hash,
            claim_pub,
            refund_pub,
            locktime,
            cosign_pub: None,
        };
        let arc_script = htlc_script(MarketCoin::ArcUsd, &arc_terms).unwrap();
        assert_eq!(arc_script.len(), 77);
        assert_eq!(arc_script[0], 0x01);
        let (_, arc_addr) = htlc_output(MarketCoin::ArcUsd, &arc_script).unwrap();
        assert!(arc_addr.unwrap().starts_with("0x"));
    }

    #[test]
    fn build_and_sign_coin_tx_works_for_ltc_btc_bch_doge() {
        let root = SecretKeyBytes::from_hex(&"33".repeat(32)).unwrap();
        for coin in [MarketCoin::Ltc, MarketCoin::Btc, MarketCoin::Bch, MarketCoin::Doge] {
            let dest_root = SecretKeyBytes::from_hex(&"44".repeat(32)).unwrap();
            let dest_addr = derive_native_coin_address(&dest_root, coin, false).unwrap();
            let dest_script = address_to_coin_locking_script(coin, &dest_addr).unwrap();
            let utxo = CoinUtxo {
                txid: "bb".repeat(32),
                vout: 0,
                value: 500_000_000,
                confirmed: true,
                block_height: Some(100),
            };
            let (tx, hex, txid, fee) = build_and_sign_coin_tx(
                coin,
                &root,
                &[utxo],
                &[(dest_script, 100_000_000)],
                if coin == MarketCoin::Doge { 1000.0 } else { 2.0 },
            )
            .unwrap();
            assert!(fee > 0);
            assert_eq!(tx.outputs.len(), 2); // dest + change
            let reparsed = CoinTx::from_hex(&hex).unwrap();
            assert_eq!(reparsed.txid().unwrap(), txid);
        }
    }

    #[test]
    fn spv_header_pow_verifies_bitcoin_genesis_and_rejects_tampered_nonce() {
        // Real Bitcoin genesis block 80-byte header.
        let genesis_hex = "0100000000000000000000000000000000000000000000000000000000000000000000003ba3edfd7a7b12b27ac72c3e67768f617fc81bc3888a51323a9fb8aa4b1e5e4a29ab5f49ffff001d1dac2b7c";
        let hdr = CoinBlockHeader::from_hex(genesis_hex, 0).unwrap();
        assert_eq!(
            hdr.hash_be_hex(),
            "000000000019d6689c085ae165831e934ff763ae46a2a6c172b3f1b60a8ce26f"
        );
        verify_coin_header_pow(MarketCoin::Btc, &hdr).unwrap();
        verify_coin_header_chain(MarketCoin::Btc, &[hdr.clone()]).unwrap();

        // Flip a nonce byte -> PoW must fail.
        let mut bad = hdr;
        bad.raw[79] ^= 0x01;
        assert!(verify_coin_header_pow(MarketCoin::Btc, &bad).is_err());
    }

    #[test]
    fn electrum_ws_failover_serves_utxos_and_headers() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let genesis_hex = "0100000000000000000000000000000000000000000000000000000000000000000000003ba3edfd7a7b12b27ac72c3e67768f617fc81bc3888a51323a9fb8aa4b1e5e4a29ab5f49ffff001d1dac2b7c";
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut hdr = Vec::new();
                let mut b = [0u8; 1];
                while !hdr.ends_with(b"\r\n\r\n") {
                    stream.read_exact(&mut b).unwrap();
                    hdr.push(b[0]);
                }
                stream
                    .write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: dummy\r\n\r\n")
                    .unwrap();
                let mut fhead = [0u8; 2];
                stream.read_exact(&mut fhead).unwrap();
                let len7 = (fhead[1] & 0x7f) as usize;
                let plen = if len7 == 126 {
                    let mut b2 = [0u8; 2];
                    stream.read_exact(&mut b2).unwrap();
                    u16::from_be_bytes(b2) as usize
                } else {
                    len7
                };
                let mut mask = [0u8; 4];
                stream.read_exact(&mut mask).unwrap();
                let mut body = vec![0u8; plen];
                stream.read_exact(&mut body).unwrap();
                for (i, x) in body.iter_mut().enumerate() {
                    *x ^= mask[i % 4];
                }
                let req: Value = serde_json::from_slice(&body).unwrap();
                let resp = match req["method"].as_str().unwrap_or("") {
                    "blockchain.block.header" => serde_json::json!({ "jsonrpc": "2.0", "id": 1, "result": genesis_hex }),
                    "blockchain.scripthash.listunspent" => serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "result": [{ "tx_hash": "cc".repeat(32), "tx_pos": 1, "value": 42000, "height": 800000 }]
                    }),
                    _ => serde_json::json!({ "jsonrpc": "2.0", "id": 1, "result": null }),
                }
                .to_string();
                let rbytes = resp.as_bytes();
                let mut out = Vec::new();
                out.push(0x81);
                if rbytes.len() < 126 {
                    out.push(rbytes.len() as u8);
                } else {
                    out.push(126);
                    out.extend_from_slice(&(rbytes.len() as u16).to_be_bytes());
                }
                out.extend_from_slice(rbytes);
                stream.write_all(&out).unwrap();
            }
        });

        // Dead Esplora base -> must automatically fail over to Electrum WS.
        let client = CoinChainClient::with_base_url("http://127.0.0.1:1")
            .unwrap()
            .with_electrum_ws_urls(vec![format!("ws://{addr}/")]);
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let hdr = client.fetch_verified_header(MarketCoin::Btc, 0).await.unwrap();
            assert_eq!(hdr.height, 0);
            let root = SecretKeyBytes::from_hex(&"55".repeat(32)).unwrap();
            let btc_addr = derive_native_coin_address(&root, MarketCoin::Btc, false).unwrap();
            let utxos = client.address_utxos(MarketCoin::Btc, &btc_addr).await.unwrap();
            assert_eq!(utxos.len(), 1);
            assert_eq!(utxos[0].value, 42000);
            assert!(utxos[0].confirmed);
        });
        srv.join().unwrap();
    }

    #[test]
    fn doge_prev_tx_verification_rejects_mismatched_amount_or_txid_and_local_txid_is_canonical() {
        let root = SecretKeyBytes::from_hex(&"44".repeat(32)).unwrap();
        let doge_addr = derive_native_coin_address(&root, MarketCoin::Doge, false).unwrap();
        let doge_spk = address_to_coin_locking_script(MarketCoin::Doge, &doge_addr).unwrap();

        let prev_tx = CoinTx {
            version: 1,
            inputs: vec![CoinTxInput {
                txid: "00".repeat(32),
                vout: 0,
                script_sig: vec![0x51],
                sequence: 0xffff_ffff,
                witness: Vec::new(),
            }],
            outputs: vec![CoinTxOutput {
                value: 10_000_000_000,
                script_pub_key: doge_spk.clone(),
            }],
            locktime: 0,
        };
        let (raw_hex, actual_txid) = prev_tx.serialize_for_chain(MarketCoin::Doge).unwrap();

        // Exact match succeeds (`HC-S26-01`).
        let ok_utxo = CoinUtxo {
            txid: actual_txid.clone(),
            vout: 0,
            value: 10_000_000_000,
            confirmed: true,
            block_height: Some(100),
        };
        let verified = verify_utxo_against_raw_prev_tx(&ok_utxo, &doge_spk, &raw_hex).unwrap();
        assert_eq!(verified.txid, actual_txid);
        assert_eq!(verified.value, 10_000_000_000);

        // Explorer lying about DOGE UTXO amount (fee-drain attack) MUST fail (`HC-S26-01`).
        let lying_amount = CoinUtxo { value: 100_000_000, ..ok_utxo.clone() };
        let err_amt = verify_utxo_against_raw_prev_tx(&lying_amount, &doge_spk, &raw_hex).unwrap_err();
        assert!(err_amt.contains("DOGE_PREV_TX_VALUE_MISMATCH"));

        // Explorer returning mismatched parent txid MUST fail (`HC-S26-01`).
        let wrong_txid = CoinUtxo { txid: "ff".repeat(32), ..ok_utxo.clone() };
        let err_tx = verify_utxo_against_raw_prev_tx(&wrong_txid, &doge_spk, &raw_hex).unwrap_err();
        assert!(err_tx.contains("DOGE_PREV_TX_MISMATCH"));

        // Explorer returning mismatched script MUST fail.
        let err_sc = verify_utxo_against_raw_prev_tx(&ok_utxo, &[0x51], &raw_hex).unwrap_err();
        assert!(err_sc.contains("DOGE_PREV_TX_SCRIPT_MISMATCH"));

        // Broadcast MUST return locally computed txid even if explorer responds with a spoofed txid (`HC-S26-02`).
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let spoofed = "de".repeat(32);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                spoofed.len(),
                spoofed
            );
            stream.write_all(resp.as_bytes()).unwrap();
        });
        let client = CoinChainClient::with_base_url(format!("http://{addr}")).unwrap();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let returned = rt.block_on(client.broadcast(MarketCoin::Doge, &raw_hex)).unwrap();
        assert_eq!(returned, actual_txid);
        srv.join().unwrap();
    }

    #[test]
    fn v1_bsv_refund_cosign_roundtrip_and_tamper_rejection() {
        let secret = [0x33u8; 32];
        let hash = sha256(&secret);
        let claim_key = SecretKeyBytes::from_hex(&"11".repeat(32)).unwrap();
        let refund_key = SecretKeyBytes::from_hex(&"22".repeat(32)).unwrap();
        let claim_pub = claim_key.public_key_compressed().unwrap();
        let refund_pub = refund_key.public_key_compressed().unwrap();
        let locktime = 1_750_000_500u32;
        let terms = HtlcTerms {
            hash,
            claim_pub,
            refund_pub,
            locktime,
            cosign_pub: Some(claim_pub),
        };
        let script = htlc_script(MarketCoin::Bsv, &terms).unwrap();
        let coin = HtlcCoin {
            txid: "ab".repeat(32),
            vout: 0,
            amount: 50_000,
            script: script.clone(),
        };
        let to_script = p2pkh_script(&hash160(&refund_pub));
        let val = bsv_refund_value(coin.amount);
        assert!(val > 0 && val < coin.amount);

        let cosig_hex = cosign_bsv_refund(&coin, &to_script, val, locktime, &claim_key).unwrap();
        assert!(bsv_cosign_valid(&coin, &to_script, val, locktime, &claim_pub, &cosig_hex));
        // Tampering value, locktime, script, or txid must invalidate cosig (`HC-S23-04`).
        assert!(!bsv_cosign_valid(&coin, &to_script, val - 1, locktime, &claim_pub, &cosig_hex));
        assert!(!bsv_cosign_valid(&coin, &to_script, val, locktime + 1, &claim_pub, &cosig_hex));
        assert!(!bsv_cosign_valid(&coin, &[0x51], val, locktime, &claim_pub, &cosig_hex));
        let other_coin = HtlcCoin { txid: "cd".repeat(32), ..coin.clone() };
        assert!(!bsv_cosign_valid(&other_coin, &to_script, val, locktime, &claim_pub, &cosig_hex));

        // Build full signed v1 BSV refund tx and verify both signatures & scriptSig order [cosig, sig, OP_0].
        let cosig = decode_hex(&cosig_hex).unwrap();
        let signed = sign_htlc_spend(
            MarketCoin::Bsv,
            &[coin.clone()],
            &to_script,
            &refund_key,
            &HtlcSpendPath::Refund {
                locktime,
                cosigs: Some(vec![cosig.clone()]),
            },
            Some(val),
            BSV_FEE_PER_BYTE,
        )
        .unwrap();
        assert_eq!(signed.tx.locktime, locktime);
        assert_eq!(signed.tx.outputs[0].value, val);
        let pushes = script_pushes(&signed.tx.inputs[0].script_sig);
        assert_eq!(pushes.len(), 2);
        assert_eq!(pushes[0], cosig.as_slice());
        assert_eq!(signed.tx.inputs[0].script_sig.last().copied(), Some(0x00)); // OP_0 selects OP_ELSE refund branch
        assert!(htlc_signature_valid(MarketCoin::Bsv, &signed.tx, 0, &script, coin.amount, &claim_pub, pushes[0]));
        assert!(htlc_signature_valid(MarketCoin::Bsv, &signed.tx, 0, &script, coin.amount, &refund_pub, pushes[1]));
    }
}
