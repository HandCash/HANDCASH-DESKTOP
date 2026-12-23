// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Solana (SOL) & SPL / Token-2022 Lab wallet module.
//!
//! 1:1 Rust port of `src/wallet/solana/*`:
//! - Pure-Rust RFC 8032 Ed25519 + `is_on_ed25519_curve` (zero Open BSV dependency)
//! - Canonical Base58 encoding and Solana address validation
//! - Per-account Ed25519 key derivation from the active account root via SLIP-0010 `m/44'/501'/0'/0'` (zero BRC-2), with read-only legacy recovery detection
//! - Solana Program Derived Address (PDA) & Associated Token Account (ATA) derivation
//! - Legacy transaction compilation & signing (SOL transfer, SPL TransferChecked, ATA CreateIdempotent)
//! - Offline SPL token metadata registry & decimal formatting
//! - Direct Solana JSON-RPC 2.0 client (never routed through HandCash servers)

use base64::Engine as _;
use handcash_primitives::keys::{Counterparty, KeyDeriver, SecretKeyBytes};
use handcash_primitives::standard_hd::derive_solana_ed25519_seed_from_account_root;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256, Sha512};
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

/// RFC 2104 HMAC-SHA512 using `sha2::Sha512` (no extra crate dependency).
fn hmac_sha512(key: &[u8], data: &[u8]) -> [u8; 64] {
    const BLOCK: usize = 128;
    let mut k_block = [0u8; BLOCK];
    if key.len() > BLOCK {
        let digest = Sha512::digest(key);
        k_block[..64].copy_from_slice(&digest);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut i_pad = [0x36u8; BLOCK];
    let mut o_pad = [0x5cu8; BLOCK];
    for i in 0..BLOCK {
        i_pad[i] ^= k_block[i];
        o_pad[i] ^= k_block[i];
    }
    let mut inner = Sha512::new();
    inner.update(i_pad);
    inner.update(data);
    let inner_hash = inner.finalize();
    let mut outer = Sha512::new();
    outer.update(o_pad);
    outer.update(inner_hash);
    outer.finalize().into()
}

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

pub const SOLANA_KEY_PROTOCOL: (u8, &str) = (2, "solana");
pub const SOLANA_KEY_ID: &str = "1";
const ED25519_DOMAIN: &[u8] = b"handcash-solana-ed25519-v1";

pub const SYSTEM_PROGRAM_ID: &str = "11111111111111111111111111111111";
pub const TOKEN_PROGRAM_ID: &str = "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA";
pub const TOKEN_2022_PROGRAM_ID: &str = "TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb";
pub const ASSOCIATED_TOKEN_PROGRAM_ID: &str = "ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL";
pub const COMPUTE_BUDGET_PROGRAM_ID: &str = "ComputeBudget111111111111111111111111111111";
pub const MEMO_PROGRAM_ID: &str = "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr";
pub const MEMO_V1_PROGRAM_ID: &str = "Memo1UhkJRfHyvLMcVucJwxXeuD728EqVDDwQDxFMNo";

/// Official Solana off-chain message signing domain prefix (`HC-S25-02`).
/// The leading `0xff` byte can never collide with a valid Solana legacy (< 0x80)
/// or versioned v0 (`0x80`) transaction message header.
pub const SOLANA_OFFCHAIN_SIGNING_DOMAIN: &[u8] = b"\xffsolana offchain";
pub const SOLANA_OFFCHAIN_HEADER_VERSION: u8 = 0;
pub const SOLANA_OFFCHAIN_MAX_MESSAGE_LEN: usize = 65_535;

pub const DEFAULT_SOLANA_RPC_URL: &str = "https://api.mainnet-beta.solana.com";
pub const SOLANA_RPC_URL_STORAGE_KEY: &str = "handcash.solana.rpcUrl.v1";
pub const SOLANA_STORE_KEY_BASE: &str = "handcash.solana.v1";
const RPC_TIMEOUT_SECS: u64 = 15;

pub const SOL_DECIMALS: u32 = 9;
pub const LAMPORTS_PER_SOL: u64 = 1_000_000_000;
/// Typical single-signature Solana base fee (5,000 lamports = 0.000005 SOL).
pub const SOL_BASE_FEE_LAMPORTS: u64 = 5_000;
/// Standard SPL token account (165 bytes) rent-exempt minimum fallback.
pub const SPL_ATA_RENT_FALLBACK_LAMPORTS: u64 = 2_039_280;
pub const SPL_ACCOUNT_BYTES: u64 = 165;
pub const SOLANA_PAYMENT_ETA: &str = "Instant";
pub const SPL_ASSET_PREFIX: &str = "spl:";

const PDA_MARKER: &[u8] = b"ProgramDerivedAddress";
const MAX_PDA_SEED_LEN: usize = 32;
const MAX_PDA_SEEDS: usize = 16;

// ---------------------------------------------------------------------------
// Pure-Rust RFC 8032 Ed25519 (GF(2^255 - 19) + twisted Edwards curve)
// ---------------------------------------------------------------------------

const MASK51: u64 = (1u64 << 51) - 1;

/// Field element in GF(2^255 - 19) stored in 5 radix-2^51 limbs.
#[derive(Clone, Copy, Debug)]
struct Fe([u64; 5]);

impl Fe {
    const ZERO: Self = Self([0, 0, 0, 0, 0]);
    const ONE: Self = Self([1, 0, 0, 0, 0]);

    const fn from_u64(v: u64) -> Self {
        Self([v & MASK51, v >> 51, 0, 0, 0])
    }

    #[inline]
    fn reduce(mut l: [u64; 5]) -> Self {
        for _ in 0..2 {
            let c0 = l[0] >> 51;
            l[0] &= MASK51;
            l[1] += c0;
            let c1 = l[1] >> 51;
            l[1] &= MASK51;
            l[2] += c1;
            let c2 = l[2] >> 51;
            l[2] &= MASK51;
            l[3] += c2;
            let c3 = l[3] >> 51;
            l[3] &= MASK51;
            l[4] += c3;
            let c4 = l[4] >> 51;
            l[4] &= MASK51;
            l[0] += c4 * 19;
        }
        Self(l)
    }

    fn add(self, rhs: Self) -> Self {
        Self::reduce([
            self.0[0] + rhs.0[0],
            self.0[1] + rhs.0[1],
            self.0[2] + rhs.0[2],
            self.0[3] + rhs.0[3],
            self.0[4] + rhs.0[4],
        ])
    }

    fn sub(self, rhs: Self) -> Self {
        // Add 2*p to avoid underflow before subtracting rhs (each limb < 2^52).
        const P0_2: u64 = 2 * ((1u64 << 51) - 19);
        const PN_2: u64 = 2 * ((1u64 << 51) - 1);
        Self::reduce([
            self.0[0] + P0_2 - rhs.0[0],
            self.0[1] + PN_2 - rhs.0[1],
            self.0[2] + PN_2 - rhs.0[2],
            self.0[3] + PN_2 - rhs.0[3],
            self.0[4] + PN_2 - rhs.0[4],
        ])
    }

    fn neg(self) -> Self {
        Self::ZERO.sub(self)
    }

    fn mul(self, rhs: Self) -> Self {
        let a = self.0;
        let b = rhs.0;
        let b1_19 = (b[1] as u128) * 19;
        let b2_19 = (b[2] as u128) * 19;
        let b3_19 = (b[3] as u128) * 19;
        let b4_19 = (b[4] as u128) * 19;

        let mut t0: u128 = (a[0] as u128) * (b[0] as u128)
            + (a[1] as u128) * b4_19
            + (a[2] as u128) * b3_19
            + (a[3] as u128) * b2_19
            + (a[4] as u128) * b1_19;
        let mut t1: u128 = (a[0] as u128) * (b[1] as u128)
            + (a[1] as u128) * (b[0] as u128)
            + (a[2] as u128) * b4_19
            + (a[3] as u128) * b3_19
            + (a[4] as u128) * b2_19;
        let mut t2: u128 = (a[0] as u128) * (b[2] as u128)
            + (a[1] as u128) * (b[1] as u128)
            + (a[2] as u128) * (b[0] as u128)
            + (a[3] as u128) * b4_19
            + (a[4] as u128) * b3_19;
        let mut t3: u128 = (a[0] as u128) * (b[3] as u128)
            + (a[1] as u128) * (b[2] as u128)
            + (a[2] as u128) * (b[1] as u128)
            + (a[3] as u128) * (b[0] as u128)
            + (a[4] as u128) * b4_19;
        let mut t4: u128 = (a[0] as u128) * (b[4] as u128)
            + (a[1] as u128) * (b[3] as u128)
            + (a[2] as u128) * (b[2] as u128)
            + (a[3] as u128) * (b[1] as u128)
            + (a[4] as u128) * (b[0] as u128);

        let mask = MASK51 as u128;
        t1 += t0 >> 51;
        t0 &= mask;
        t2 += t1 >> 51;
        t1 &= mask;
        t3 += t2 >> 51;
        t2 &= mask;
        t4 += t3 >> 51;
        t3 &= mask;
        t0 += (t4 >> 51) * 19;
        t4 &= mask;
        t1 += t0 >> 51;
        t0 &= mask;

        Self::reduce([t0 as u64, t1 as u64, t2 as u64, t3 as u64, t4 as u64])
    }

    fn square(self) -> Self {
        self.mul(self)
    }

    fn pow_le(self, exp: &[u8; 32]) -> Self {
        let mut res = Self::ONE;
        let mut base = self;
        for &byte in exp.iter() {
            for bit in 0..8 {
                if (byte >> bit) & 1 == 1 {
                    res = res.mul(base);
                }
                base = base.square();
            }
        }
        res
    }

    fn inv(self) -> Self {
        // p - 2 = 2^255 - 21
        let mut exp = [0xffu8; 32];
        exp[0] = 0xeb;
        exp[31] = 0x7f;
        self.pow_le(&exp)
    }

    fn pow_p_minus_5_div_8(self) -> Self {
        // (p - 5) / 8 = 2^252 - 3
        let mut exp = [0xffu8; 32];
        exp[0] = 0xfd;
        exp[31] = 0x0f;
        self.pow_le(&exp)
    }

    fn to_bytes(self) -> [u8; 32] {
        let mut l = Self::reduce(self.0).0;
        // Canonical reduction mod p = 2^255 - 19
        let mut q = (l[0] + 19) >> 51;
        q = (l[1] + q) >> 51;
        q = (l[2] + q) >> 51;
        q = (l[3] + q) >> 51;
        q = (l[4] + q) >> 51;

        l[0] += 19 * q;
        let c0 = l[0] >> 51;
        l[0] &= MASK51;
        l[1] += c0;
        let c1 = l[1] >> 51;
        l[1] &= MASK51;
        l[2] += c1;
        let c2 = l[2] >> 51;
        l[2] &= MASK51;
        l[3] += c2;
        let c3 = l[3] >> 51;
        l[3] &= MASK51;
        l[4] += c3;
        l[4] &= MASK51;

        let mut out = [0u8; 32];
        // Pack 5 x 51-bit limbs into 32 little-endian bytes
        let mut acc: u128 = 0;
        let mut bits: u32 = 0;
        let mut idx = 0usize;
        for &limb in &l {
            acc |= (limb as u128) << bits;
            bits += 51;
            while bits >= 8 && idx < 32 {
                out[idx] = (acc & 0xff) as u8;
                acc >>= 8;
                bits -= 8;
                idx += 1;
            }
        }
        if idx < 32 {
            out[idx] = (acc & 0xff) as u8;
        }
        out
    }

    /// Parse canonical 255-bit integer (< p) from 32 LE bytes (top bit must already be cleared).
    fn from_canonical_bytes(bytes: &[u8; 32]) -> Option<Self> {
        // Check y < 2^255 - 19 (bytes[31] top bit is 0).
        let is_ge_p = bytes[31] == 0x7f
            && bytes[1..31].iter().all(|&b| b == 0xff)
            && bytes[0] >= 0xed;
        if is_ge_p {
            return None;
        }
        let load8 = |off: usize| -> u64 {
            u64::from_le_bytes([
                bytes[off],
                bytes[off + 1],
                bytes[off + 2],
                bytes[off + 3],
                bytes[off + 4],
                bytes[off + 5],
                bytes[off + 6],
                bytes[off + 7],
            ])
        };
        let l0 = load8(0) & MASK51;
        let l1 = (load8(6) >> 3) & MASK51;
        let l2 = (load8(12) >> 6) & MASK51;
        let l3 = (load8(19) >> 1) & MASK51;
        let l4 = (load8(24) >> 12) & MASK51;
        Some(Self([l0, l1, l2, l3, l4]))
    }

    fn is_zero(self) -> bool {
        self.to_bytes() == [0u8; 32]
    }

    fn is_odd(self) -> bool {
        (self.to_bytes()[0] & 1) == 1
    }

    fn eq_fe(self, rhs: Self) -> bool {
        self.to_bytes() == rhs.to_bytes()
    }
}

fn ed25519_d() -> Fe {
    // d = -121665 / 121666 mod p
    Fe::from_u64(121_665)
        .neg()
        .mul(Fe::from_u64(121_666).inv())
}

fn ed25519_sqrt_m1() -> Fe {
    // sqrt(-1) = 2^((p - 1) / 4) mod p; (p - 1)/4 = 2^253 - 5
    let mut exp = [0xffu8; 32];
    exp[0] = 0xfb;
    exp[31] = 0x1f;
    Fe::from_u64(2).pow_le(&exp)
}

#[derive(Clone, Copy)]
struct ExtPoint {
    x: Fe,
    y: Fe,
    z: Fe,
    t: Fe,
}

impl ExtPoint {
    const ZERO: Self = Self {
        x: Fe::ZERO,
        y: Fe::ONE,
        z: Fe::ONE,
        t: Fe::ZERO,
    };

    fn base() -> Self {
        // Basepoint y = 4/5 mod p, x positive (even)
        let by = Fe::from_u64(4).mul(Fe::from_u64(5).inv());
        let by_bytes = by.to_bytes();
        decode_point(&by_bytes).expect("Ed25519 basepoint is on curve")
    }

    fn add(self, p2: Self) -> Self {
        let d2 = ed25519_d().add(ed25519_d());
        let a = self.y.sub(self.x).mul(p2.y.sub(p2.x));
        let b = self.y.add(self.x).mul(p2.y.add(p2.x));
        let c = d2.mul(self.t).mul(p2.t);
        let d = Fe::from_u64(2).mul(self.z).mul(p2.z);
        let e = b.sub(a);
        let f = d.sub(c);
        let g = d.add(c);
        let h = b.add(a);
        Self {
            x: e.mul(f),
            y: g.mul(h),
            t: e.mul(h),
            z: f.mul(g),
        }
    }

    fn scalar_mul(self, scalar_le: &[u8; 32]) -> Self {
        let mut res = Self::ZERO;
        let mut addend = self;
        for &byte in scalar_le.iter() {
            for bit in 0..8 {
                if (byte >> bit) & 1 == 1 {
                    res = res.add(addend);
                }
                addend = addend.add(addend);
            }
        }
        res
    }

    fn encode(self) -> [u8; 32] {
        let z_inv = self.z.inv();
        let x = self.x.mul(z_inv);
        let y = self.y.mul(z_inv);
        let mut out = y.to_bytes();
        if x.is_odd() {
            out[31] |= 0x80;
        }
        out
    }

    fn eq_point(self, other: Self) -> bool {
        self.x.mul(other.z).eq_fe(other.x.mul(self.z))
            && self.y.mul(other.z).eq_fe(other.y.mul(self.z))
    }
}

fn decode_point(bytes: &[u8; 32]) -> Option<ExtPoint> {
    let sign = (bytes[31] >> 7) & 1;
    let mut y_bytes = *bytes;
    y_bytes[31] &= 0x7f;
    let y = Fe::from_canonical_bytes(&y_bytes)?;
    let y2 = y.square();
    let u = y2.sub(Fe::ONE);
    let v = ed25519_d().mul(y2).add(Fe::ONE);
    let v3 = v.square().mul(v);
    let v7 = v3.square().mul(v);
    let mut x = u.mul(v3).mul(u.mul(v7).pow_p_minus_5_div_8());
    let vx2 = v.mul(x.square());
    if !vx2.eq_fe(u) {
        if !vx2.eq_fe(u.neg()) {
            return None;
        }
        x = x.mul(ed25519_sqrt_m1());
    }
    if x.is_zero() && sign == 1 {
        return None;
    }
    if (x.is_odd() as u8) != sign {
        x = x.neg();
    }
    Some(ExtPoint {
        x,
        y,
        z: Fe::ONE,
        t: x.mul(y),
    })
}

// Ed25519 group order L = 2^252 + 27742317777372353535851937790883648493 (little-endian u64 limbs)
const L_LIMBS: [u64; 4] = [
    0x5812_631a_5cf5_d3ed,
    0x14de_f9de_a2f7_9cd6,
    0x0000_0000_0000_0000,
    0x1000_0000_0000_0000,
];

fn ge_l(a: &[u64; 4]) -> bool {
    for i in (0..4).rev() {
        if a[i] != L_LIMBS[i] {
            return a[i] > L_LIMBS[i];
        }
    }
    true
}

fn sub_l_if_ge(mut a: [u64; 4]) -> [u64; 4] {
    if !ge_l(&a) {
        return a;
    }
    let mut borrow: u128 = 0;
    for i in 0..4 {
        let lhs = a[i] as u128;
        let rhs = L_LIMBS[i] as u128 + borrow;
        if lhs >= rhs {
            a[i] = (lhs - rhs) as u64;
            borrow = 0;
        } else {
            a[i] = ((1u128 << 64) + lhs - rhs) as u64;
            borrow = 1;
        }
    }
    a
}

fn add_mod_l(a: [u64; 4], b: [u64; 4]) -> [u64; 4] {
    let mut out = [0u64; 4];
    let mut carry: u128 = 0;
    for i in 0..4 {
        let s = a[i] as u128 + b[i] as u128 + carry;
        out[i] = s as u64;
        carry = s >> 64;
    }
    // Since a, b < L < 2^253, carry is always 0, and out < 2*L.
    sub_l_if_ge(out)
}

fn limbs_to_le_bytes(a: [u64; 4]) -> [u8; 32] {
    let mut out = [0u8; 32];
    for i in 0..4 {
        out[i * 8..(i + 1) * 8].copy_from_slice(&a[i].to_le_bytes());
    }
    out
}

fn le_bytes_to_limbs(b: &[u8; 32]) -> [u64; 4] {
    [
        u64::from_le_bytes(std::array::from_fn(|j| b[j])),
        u64::from_le_bytes(std::array::from_fn(|j| b[8 + j])),
        u64::from_le_bytes(std::array::from_fn(|j| b[16 + j])),
        u64::from_le_bytes(std::array::from_fn(|j| b[24 + j])),
    ]
}

/// Reduce arbitrary little-endian byte slice modulo L.
fn reduce_le_mod_l(bytes: &[u8]) -> [u64; 4] {
    let mut acc = [0u64; 4];
    for &byte in bytes.iter().rev() {
        for bit in (0..8).rev() {
            acc = add_mod_l(acc, acc);
            if (byte >> bit) & 1 == 1 {
                acc = add_mod_l(acc, [1, 0, 0, 0]);
            }
        }
    }
    acc
}

fn mul_mod_l(a: [u64; 4], b: [u64; 4]) -> [u64; 4] {
    let mut acc = [0u64; 4];
    let mut addend = a;
    for limb in b {
        for bit in 0..64 {
            if (limb >> bit) & 1 == 1 {
                acc = add_mod_l(acc, addend);
            }
            addend = add_mod_l(addend, addend);
        }
    }
    acc
}

fn clamp_scalar_bytes(hash_prefix: &[u8]) -> [u8; 32] {
    let mut clamped = [0u8; 32];
    clamped.copy_from_slice(&hash_prefix[..32]);
    clamped[0] &= 248;
    clamped[31] &= 127;
    clamped[31] |= 64;
    clamped
}

/// Derive the 32-byte Ed25519 public key from a 32-byte seed (RFC 8032).
pub fn ed25519_public_key(seed: &[u8; 32]) -> [u8; 32] {
    let h = Sha512::digest(seed);
    let a = clamp_scalar_bytes(&h);
    ExtPoint::base().scalar_mul(&a).encode()
}

/// Sign a message deterministically per RFC 8032 using a 32-byte Ed25519 seed.
pub fn ed25519_sign(message: &[u8], seed: &[u8; 32]) -> [u8; 64] {
    let h = Sha512::digest(seed);
    let a_bytes = clamp_scalar_bytes(&h);
    let prefix = &h[32..64];
    let base = ExtPoint::base();
    let pub_key = base.scalar_mul(&a_bytes).encode();

    let mut r_hasher = Sha512::new();
    r_hasher.update(prefix);
    r_hasher.update(message);
    let r_limbs = reduce_le_mod_l(&r_hasher.finalize());
    let r_bytes = limbs_to_le_bytes(r_limbs);
    let cap_r = base.scalar_mul(&r_bytes).encode();

    let mut k_hasher = Sha512::new();
    k_hasher.update(cap_r);
    k_hasher.update(pub_key);
    k_hasher.update(message);
    let k_limbs = reduce_le_mod_l(&k_hasher.finalize());

    let a_limbs = reduce_le_mod_l(&a_bytes);
    let s_limbs = add_mod_l(r_limbs, mul_mod_l(k_limbs, a_limbs));
    let s_bytes = limbs_to_le_bytes(s_limbs);

    let mut sig = [0u8; 64];
    sig[..32].copy_from_slice(&cap_r);
    sig[32..].copy_from_slice(&s_bytes);
    sig
}

/// Verify an RFC 8032 Ed25519 signature.
pub fn ed25519_verify(signature: &[u8; 64], message: &[u8], public_key: &[u8; 32]) -> bool {
    let cap_r_bytes: [u8; 32] = std::array::from_fn(|j| signature[j]);
    let s_bytes: [u8; 32] = std::array::from_fn(|j| signature[32 + j]);
    let Some(cap_r) = decode_point(&cap_r_bytes) else {
        return false;
    };
    let Some(cap_a) = decode_point(public_key) else {
        return false;
    };
    let s_limbs = le_bytes_to_limbs(&s_bytes);
    if ge_l(&s_limbs) {
        return false;
    }
    let mut k_hasher = Sha512::new();
    k_hasher.update(cap_r_bytes);
    k_hasher.update(public_key);
    k_hasher.update(message);
    let k_bytes = limbs_to_le_bytes(reduce_le_mod_l(&k_hasher.finalize()));

    let lhs = ExtPoint::base().scalar_mul(&s_bytes);
    let rhs = cap_r.add(cap_a.scalar_mul(&k_bytes));
    lhs.eq_point(rhs)
}

/// True when 32 bytes decompress to a valid point on the Ed25519 curve (used by Solana PDA derivation).
pub fn is_on_ed25519_curve(bytes: &[u8; 32]) -> bool {
    decode_point(bytes).is_some()
}

// ---------------------------------------------------------------------------
// Base58 & Solana address validation
// ---------------------------------------------------------------------------

pub fn encode_base58(bytes: &[u8]) -> String {
    bs58::encode(bytes).into_string()
}

pub fn decode_base58(input: &str) -> Result<Vec<u8>, String> {
    if input.is_empty() {
        return Err("Invalid Base58 string".into());
    }
    bs58::decode(input)
        .into_vec()
        .map_err(|_| "Invalid Base58 character".to_string())
}

/// True when `value` is a canonical Base58-encoded 32-byte Solana public key / address.
pub fn is_solana_address(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.len() < 32 || trimmed.len() > 44 {
        return false;
    }
    match decode_base58(trimmed) {
        Ok(bytes) => bytes.len() == 32 && encode_base58(&bytes) == trimmed,
        Err(_) => false,
    }
}

pub fn assert_solana_address(value: &str) -> Result<String, String> {
    if !is_solana_address(value) {
        return Err("Invalid Solana address".into());
    }
    Ok(value.trim().to_string())
}

pub fn solana_public_key_bytes(address: &str) -> Result<[u8; 32], String> {
    let canonical = assert_solana_address(address)?;
    let bytes = decode_base58(&canonical)?;
    bytes
        .try_into()
        .map_err(|_| "Invalid Solana address".to_string())
}

// ---------------------------------------------------------------------------
// Per-account Ed25519 key derivation (1:1 with src/wallet/solana/keys.ts)
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq, Eq)]
pub struct SolanaKeypair {
    pub seed: [u8; 32],
    pub public_key: [u8; 32],
    pub address: String,
}

impl std::fmt::Debug for SolanaKeypair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SolanaKeypair")
            .field("seed", &"[REDACTED]")
            .field("address", &self.address)
            .finish()
    }
}

/// Derive a standard SLIP-0010 Ed25519 Solana seed at `m/44'/501'/0'/index'` (zero BRC-42).
pub fn derive_solana_seed_at(root: &SecretKeyBytes, index: u32) -> Result<[u8; 32], String> {
    let seed = derive_solana_ed25519_seed_from_account_root(root, index)
        .map_err(|e| format!("Solana SLIP-0010 key derivation failed: {e}"))?;
    Ok(*seed)
}

/// Derive the account's primary SLIP-0010 Solana Ed25519 seed (`index = 0`).
pub fn derive_solana_seed(root: &SecretKeyBytes) -> Result<[u8; 32], String> {
    derive_solana_seed_at(root, 0)
}

/// Derive the account's primary SLIP-0010 Solana keypair (`index = 0`).
pub fn solana_keypair_from_root(root: &SecretKeyBytes) -> Result<SolanaKeypair, String> {
    solana_keypair_from_root_at(root, 0)
}

/// Derive a SLIP-0010 Solana keypair at `index`.
pub fn solana_keypair_from_root_at(
    root: &SecretKeyBytes,
    index: u32,
) -> Result<SolanaKeypair, String> {
    let seed = derive_solana_seed_at(root, index)?;
    let public_key = ed25519_public_key(&seed);
    let address = encode_base58(&public_key);
    Ok(SolanaKeypair {
        seed,
        public_key,
        address,
    })
}

/// Read-only recovery/sweep helper: derive the legacy pre-migration BRC-42 Solana seed
/// so existing pre-migration SOL/SPL balances remain discoverable and sweepable.
pub fn derive_legacy_brc42_solana_seed(root: &SecretKeyBytes) -> Result<[u8; 32], String> {
    let deriver = KeyDeriver::new(root.clone());
    let derived = deriver
        .derive_private_key(
            SOLANA_KEY_PROTOCOL,
            SOLANA_KEY_ID,
            Counterparty::parse(Some("self"), true),
        )
        .map_err(|e| format!("Legacy BRC-42 Solana key derivation failed: {e}"))?;
    let digest = hmac_sha512(ED25519_DOMAIN, derived.as_bytes());
    let mut seed = [0u8; 32];
    seed.copy_from_slice(&digest[..32]);
    Ok(seed)
}

/// Read-only recovery/sweep helper for legacy pre-migration BRC-42 Solana accounts.
pub fn legacy_brc42_solana_keypair_from_root(root: &SecretKeyBytes) -> Result<SolanaKeypair, String> {
    let seed = derive_legacy_brc42_solana_seed(root)?;
    let public_key = ed25519_public_key(&seed);
    let address = encode_base58(&public_key);
    Ok(SolanaKeypair {
        seed,
        public_key,
        address,
    })
}

// ---------------------------------------------------------------------------
// PDA & ATA derivation (1:1 with src/wallet/solana/pda.ts)
// ---------------------------------------------------------------------------

pub fn create_program_address(
    seeds: &[&[u8]],
    program_id: &[u8; 32],
) -> Result<Option<[u8; 32]>, String> {
    if seeds.len() > MAX_PDA_SEEDS {
        return Err("Max PDA seed count exceeded".into());
    }
    for seed in seeds {
        if seed.len() > MAX_PDA_SEED_LEN {
            return Err("Max PDA seed length exceeded".into());
        }
    }
    let mut hasher = Sha256::new();
    for seed in seeds {
        hasher.update(seed);
    }
    hasher.update(program_id);
    hasher.update(PDA_MARKER);
    let hash: [u8; 32] = hasher.finalize().into();
    if is_on_ed25519_curve(&hash) {
        Ok(None)
    } else {
        Ok(Some(hash))
    }
}

pub fn find_program_address(
    seeds: &[&[u8]],
    program_id: &[u8; 32],
) -> Result<([u8; 32], u8), String> {
    for bump in (0u8..=255u8).rev() {
        let bump_slice = [bump];
        let mut with_bump: Vec<&[u8]> = Vec::with_capacity(seeds.len() + 1);
        with_bump.extend_from_slice(seeds);
        with_bump.push(&bump_slice);
        if let Some(pda) = create_program_address(&with_bump, program_id)? {
            return Ok((pda, bump));
        }
    }
    Err("Unable to find a viable program address nonce".into())
}

pub fn derive_associated_token_address(
    owner: &str,
    mint: &str,
    token_program_id: &str,
) -> Result<String, String> {
    let owner_bytes = solana_public_key_bytes(owner)?;
    let mint_bytes = solana_public_key_bytes(mint)?;
    let token_program_bytes = solana_public_key_bytes(token_program_id)?;
    let ata_program_bytes = solana_public_key_bytes(ASSOCIATED_TOKEN_PROGRAM_ID)?;
    let (pda, _bump) = find_program_address(
        &[&owner_bytes, &token_program_bytes, &mint_bytes],
        &ata_program_bytes,
    )?;
    Ok(encode_base58(&pda))
}

// ---------------------------------------------------------------------------
// Legacy transaction builder & signer (1:1 with src/wallet/solana/tx.ts)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountMeta {
    pub pubkey: String,
    pub is_signer: bool,
    pub is_writable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SolanaInstruction {
    pub program_id: String,
    pub keys: Vec<AccountMeta>,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct SignedSolanaTx {
    pub message: Vec<u8>,
    pub signature: [u8; 64],
    pub signature_base58: String,
    pub serialized: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct SignedSplTx {
    pub tx: SignedSolanaTx,
    pub source_ata: String,
    pub destination_ata: String,
}

pub fn encode_compact_u16(value: u16) -> Vec<u8> {
    let mut out = Vec::with_capacity(3);
    let mut rem = value as u32;
    loop {
        let mut elem = (rem & 0x7f) as u8;
        rem >>= 7;
        if rem == 0 {
            out.push(elem);
            break;
        }
        elem |= 0x80;
        out.push(elem);
    }
    out
}

pub fn system_transfer_instruction(from: &str, to: &str, lamports: u64) -> SolanaInstruction {
    let mut data = Vec::with_capacity(12);
    data.extend_from_slice(&2u32.to_le_bytes());
    data.extend_from_slice(&lamports.to_le_bytes());
    SolanaInstruction {
        program_id: SYSTEM_PROGRAM_ID.to_string(),
        keys: vec![
            AccountMeta {
                pubkey: from.to_string(),
                is_signer: true,
                is_writable: true,
            },
            AccountMeta {
                pubkey: to.to_string(),
                is_signer: false,
                is_writable: true,
            },
        ],
        data,
    }
}

pub fn create_associated_token_account_idempotent_instruction(
    payer: &str,
    ata: &str,
    owner: &str,
    mint: &str,
    token_program_id: &str,
) -> SolanaInstruction {
    SolanaInstruction {
        program_id: ASSOCIATED_TOKEN_PROGRAM_ID.to_string(),
        keys: vec![
            AccountMeta {
                pubkey: payer.to_string(),
                is_signer: true,
                is_writable: true,
            },
            AccountMeta {
                pubkey: ata.to_string(),
                is_signer: false,
                is_writable: true,
            },
            AccountMeta {
                pubkey: owner.to_string(),
                is_signer: false,
                is_writable: false,
            },
            AccountMeta {
                pubkey: mint.to_string(),
                is_signer: false,
                is_writable: false,
            },
            AccountMeta {
                pubkey: SYSTEM_PROGRAM_ID.to_string(),
                is_signer: false,
                is_writable: false,
            },
            AccountMeta {
                pubkey: token_program_id.to_string(),
                is_signer: false,
                is_writable: false,
            },
        ],
        data: vec![1u8],
    }
}

pub fn spl_transfer_checked_instruction(
    source_ata: &str,
    mint: &str,
    destination_ata: &str,
    owner: &str,
    amount: u64,
    decimals: u8,
    token_program_id: &str,
) -> SolanaInstruction {
    let mut data = Vec::with_capacity(10);
    data.push(12u8);
    data.extend_from_slice(&amount.to_le_bytes());
    data.push(decimals);
    SolanaInstruction {
        program_id: token_program_id.to_string(),
        keys: vec![
            AccountMeta {
                pubkey: source_ata.to_string(),
                is_signer: false,
                is_writable: true,
            },
            AccountMeta {
                pubkey: mint.to_string(),
                is_signer: false,
                is_writable: false,
            },
            AccountMeta {
                pubkey: destination_ata.to_string(),
                is_signer: false,
                is_writable: true,
            },
            AccountMeta {
                pubkey: owner.to_string(),
                is_signer: true,
                is_writable: false,
            },
        ],
        data,
    }
}

pub fn compile_legacy_message(
    fee_payer: &str,
    recent_blockhash: &str,
    instructions: &[SolanaInstruction],
) -> Result<Vec<u8>, String> {
    let blockhash_bytes = decode_base58(recent_blockhash)?;
    if blockhash_bytes.len() != 32 {
        return Err("Invalid Solana recentBlockhash".into());
    }
    // Preserve insertion order for deterministic compilation matching JS Map iteration order.
    let mut order: Vec<String> = Vec::new();
    let mut meta_map: HashMap<String, (bool, bool)> = HashMap::new();
    let mut merge = |pubkey: &str, is_signer: bool, is_writable: bool| {
        if let Some(entry) = meta_map.get_mut(pubkey) {
            entry.0 |= is_signer;
            entry.1 |= is_writable;
        } else {
            order.push(pubkey.to_string());
            meta_map.insert(pubkey.to_string(), (is_signer, is_writable));
        }
    };

    merge(fee_payer, true, true);
    for ix in instructions {
        for k in &ix.keys {
            merge(&k.pubkey, k.is_signer, k.is_writable);
        }
        merge(&ix.program_id, false, false);
    }

    let mut writable_signers: Vec<String> = vec![fee_payer.to_string()];
    let mut readonly_signers: Vec<String> = Vec::new();
    let mut writable_non_signers: Vec<String> = Vec::new();
    let mut readonly_non_signers: Vec<String> = Vec::new();

    for pk in &order {
        if pk == fee_payer {
            continue;
        }
        let (is_signer, is_writable) = meta_map[pk];
        if is_signer && is_writable {
            writable_signers.push(pk.clone());
        } else if is_signer {
            readonly_signers.push(pk.clone());
        } else if is_writable {
            writable_non_signers.push(pk.clone());
        } else {
            readonly_non_signers.push(pk.clone());
        }
    }

    let mut account_keys: Vec<String> = Vec::with_capacity(order.len());
    account_keys.extend(writable_signers.iter().cloned());
    account_keys.extend(readonly_signers.iter().cloned());
    account_keys.extend(writable_non_signers.iter().cloned());
    account_keys.extend(readonly_non_signers.iter().cloned());

    let index_of: HashMap<&str, u8> = account_keys
        .iter()
        .enumerate()
        .map(|(i, k)| (k.as_str(), i as u8))
        .collect();

    let mut out = Vec::new();
    out.push((writable_signers.len() + readonly_signers.len()) as u8);
    out.push(readonly_signers.len() as u8);
    out.push(readonly_non_signers.len() as u8);
    out.extend_from_slice(&encode_compact_u16(account_keys.len() as u16));
    for key in &account_keys {
        out.extend_from_slice(&solana_public_key_bytes(key)?);
    }
    out.extend_from_slice(&blockhash_bytes);
    out.extend_from_slice(&encode_compact_u16(instructions.len() as u16));
    for ix in instructions {
        out.push(index_of[ix.program_id.as_str()]);
        out.extend_from_slice(&encode_compact_u16(ix.keys.len() as u16));
        for k in &ix.keys {
            out.push(index_of[k.pubkey.as_str()]);
        }
        out.extend_from_slice(&encode_compact_u16(ix.data.len() as u16));
        out.extend_from_slice(&ix.data);
    }
    Ok(out)
}

pub fn sign_solana_message(message: Vec<u8>, seed: &[u8; 32]) -> SignedSolanaTx {
    let signature = ed25519_sign(&message, seed);
    let mut serialized = Vec::with_capacity(1 + 64 + message.len());
    serialized.extend_from_slice(&encode_compact_u16(1));
    serialized.extend_from_slice(&signature);
    serialized.extend_from_slice(&message);
    SignedSolanaTx {
        message,
        signature,
        signature_base58: encode_base58(&signature),
        serialized,
    }
}

pub fn build_sol_transfer_tx(
    from_seed: &[u8; 32],
    to: &str,
    lamports: u64,
    recent_blockhash: &str,
) -> Result<SignedSolanaTx, String> {
    let from = encode_base58(&ed25519_public_key(from_seed));
    let ix = system_transfer_instruction(&from, to, lamports);
    let message = compile_legacy_message(&from, recent_blockhash, &[ix])?;
    Ok(sign_solana_message(message, from_seed))
}

#[allow(clippy::too_many_arguments)]
pub fn build_spl_transfer_tx(
    from_seed: &[u8; 32],
    to: &str,
    mint: &str,
    amount: u64,
    decimals: u8,
    token_program_id: &str,
    create_recipient_ata: bool,
    recent_blockhash: &str,
) -> Result<SignedSplTx, String> {
    let from = encode_base58(&ed25519_public_key(from_seed));
    let source_ata = derive_associated_token_address(&from, mint, token_program_id)?;
    let destination_ata = derive_associated_token_address(to, mint, token_program_id)?;
    let mut instructions = Vec::with_capacity(2);
    if create_recipient_ata {
        instructions.push(create_associated_token_account_idempotent_instruction(
            &from,
            &destination_ata,
            to,
            mint,
            token_program_id,
        ));
    }
    instructions.push(spl_transfer_checked_instruction(
        &source_ata,
        mint,
        &destination_ata,
        &from,
        amount,
        decimals,
        token_program_id,
    ));
    let message = compile_legacy_message(&from, recent_blockhash, &instructions)?;
    let tx = sign_solana_message(message, from_seed);
    Ok(SignedSplTx {
        tx,
        source_ata,
        destination_ata,
    })
}

// ---------------------------------------------------------------------------
// Off-chain message domain separation (`HC-S25-02`)
// ---------------------------------------------------------------------------

/// Encode a Solana off-chain message with the explicit `\xffsolana offchain`
/// domain-separation header so arbitrary serialized transaction bytes can never
/// be signed as a valid Solana transaction signature (`HC-S25-02`).
pub fn encode_solana_offchain_message(message: &[u8]) -> Result<Vec<u8>, String> {
    if message.is_empty() {
        return Err("Solana off-chain message must not be empty.".into());
    }
    if message.len() > SOLANA_OFFCHAIN_MAX_MESSAGE_LEN {
        return Err(format!(
            "Solana off-chain message exceeds maximum length of {SOLANA_OFFCHAIN_MAX_MESSAGE_LEN} bytes."
        ));
    }
    let format_byte: u8 = if message.len() <= 1232
        && message.iter().all(|&b| (0x20..=0x7e).contains(&b))
    {
        0 // Restricted ASCII
    } else if std::str::from_utf8(message).is_ok() {
        if message.len() <= 1232 { 1 } else { 2 } // UTF-8
    } else {
        3 // Domain-separated opaque payload
    };
    let mut out = Vec::with_capacity(SOLANA_OFFCHAIN_SIGNING_DOMAIN.len() + 4 + message.len());
    out.extend_from_slice(SOLANA_OFFCHAIN_SIGNING_DOMAIN);
    out.push(SOLANA_OFFCHAIN_HEADER_VERSION);
    out.push(format_byte);
    out.extend_from_slice(&(message.len() as u16).to_le_bytes());
    out.extend_from_slice(message);
    Ok(out)
}

/// Sign an off-chain Solana message with explicit domain separation (`HC-S25-02`).
/// Returns `(signed_message_bytes, signature)` where `signed_message_bytes` is the
/// domain-separated envelope that was actually signed.
pub fn sign_solana_offchain_message(
    message: &[u8],
    kp: &SolanaKeypair,
) -> Result<(Vec<u8>, [u8; 64]), String> {
    let signed_message = encode_solana_offchain_message(message)?;
    let signature = ed25519_sign(&signed_message, &kp.seed);
    Ok((signed_message, signature))
}

/// Verify a domain-separated Solana off-chain message signature.
pub fn verify_solana_offchain_message(
    signed_message: &[u8],
    signature: &[u8; 64],
    public_key: &[u8; 32],
) -> bool {
    signed_message.starts_with(SOLANA_OFFCHAIN_SIGNING_DOMAIN)
        && ed25519_verify(signature, signed_message, public_key)
}

// ---------------------------------------------------------------------------
// Solana wire transaction decoder & blind-sign guard (`HC-S25-01`)
// ---------------------------------------------------------------------------

pub fn read_compact_u16(bytes: &[u8], offset: &mut usize) -> Result<usize, String> {
    let mut val: usize = 0;
    let mut shift: u32 = 0;
    for i in 0..3 {
        let b = *bytes
            .get(*offset)
            .ok_or_else(|| "Truncated Solana compact-u16.".to_string())?;
        *offset += 1;
        val |= ((b & 0x7f) as usize) << shift;
        if (b & 0x80) == 0 {
            if i > 0 && b == 0 {
                return Err("Non-canonical Solana compact-u16.".into());
            }
            if val > u16::MAX as usize {
                return Err("Solana compact-u16 overflow.".into());
            }
            return Ok(val);
        }
        shift += 7;
    }
    Err("Invalid Solana compact-u16.".into())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum DecodedSolanaInstruction {
    SystemTransfer {
        from: String,
        to: String,
        lamports: u64,
    },
    SystemCreateAccount {
        from: String,
        new_account: String,
        lamports: u64,
        space: u64,
        owner: String,
    },
    SystemAssign {
        account: String,
        owner: String,
    },
    SystemTransferWithSeed {
        from: String,
        to: String,
        lamports: u64,
    },
    SplTransfer {
        program_id: String,
        source: String,
        destination: String,
        authority: String,
        amount: u64,
        mint: Option<String>,
        decimals: Option<u8>,
        symbol: Option<String>,
    },
    SplApprove {
        program_id: String,
        source: String,
        delegate: String,
        owner: String,
        amount: u64,
        mint: Option<String>,
        decimals: Option<u8>,
        symbol: Option<String>,
    },
    SplRevoke {
        program_id: String,
        source: String,
        owner: String,
    },
    SplSetAuthority {
        program_id: String,
        account: String,
        current_authority: String,
        authority_type: u8,
    },
    SplCloseAccount {
        program_id: String,
        account: String,
        destination: String,
        owner: String,
    },
    SplBurn {
        program_id: String,
        account: String,
        mint: String,
        authority: String,
        amount: u64,
        decimals: Option<u8>,
    },
    CreateAssociatedTokenAccount {
        payer: String,
        ata: String,
        owner: String,
        mint: String,
        token_program: String,
        idempotent: bool,
    },
    ComputeBudget {
        action: String,
        value: u64,
    },
    Memo {
        text: String,
    },
    Unknown {
        program_id: String,
        account_count: usize,
        data_len: usize,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SolanaSplDelta {
    pub program_id: String,
    pub mint: Option<String>,
    pub symbol: Option<String>,
    pub decimals: Option<u8>,
    pub source: String,
    pub destination: String,
    pub amount: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedSolanaTransaction {
    pub is_versioned_v0: bool,
    pub signature_count: usize,
    pub sigs_start: usize,
    pub message_offset: usize,
    pub num_required_signatures: usize,
    pub fee_payer: String,
    pub required_signers: Vec<String>,
    pub account_keys: Vec<String>,
    pub recent_blockhash: String,
    pub instructions: Vec<DecodedSolanaInstruction>,
    pub recipients: Vec<String>,
    pub sol_deltas: BTreeMap<String, i128>,
    pub spl_deltas: Vec<SolanaSplDelta>,
    pub estimated_fee_lamports: u64,
    pub address_table_lookup_count: usize,
    pub has_undecodable_instructions: bool,
    pub high_risk_warnings: Vec<String>,
}

fn short_sol_addr(addr: &str) -> String {
    if addr.len() <= 12 {
        addr.to_string()
    } else {
        format!("{}…{}", &addr[..6], &addr[addr.len() - 4..])
    }
}

fn push_unique_recipient(recipients: &mut Vec<String>, addr: &str) {
    if !recipients.iter().any(|r| r == addr) {
        recipients.push(addr.to_string());
    }
}

impl DecodedSolanaTransaction {
    /// Net SOL lamport delta for `wallet_address` across decoded instructions, including
    /// estimated base transaction fee when `wallet_address` is the fee payer.
    pub fn wallet_sol_delta(&self, wallet_address: &str) -> i128 {
        let mut delta = *self.sol_deltas.get(wallet_address).unwrap_or(&0);
        if self.fee_payer == wallet_address {
            delta -= self.estimated_fee_lamports as i128;
        }
        delta
    }

    /// Fail closed on any transaction whose recipients, programs, or balance deltas
    /// cannot be fully decoded offline (`HC-S25-01`).
    pub fn refuse_if_blind_sign(&self) -> Result<(), String> {
        if self.address_table_lookup_count > 0 {
            return Err(
                "BLIND_SIGN_REFUSED: Versioned Solana transaction uses unresolved Address Lookup Tables; refusing blind signature."
                    .into(),
            );
        }
        if self.has_undecodable_instructions {
            return Err(
                "BLIND_SIGN_REFUSED: Solana transaction contains undecodable or unknown program instructions; refusing blind signature."
                    .into(),
            );
        }
        Ok(())
    }

    /// Human-readable consent summary derived solely from decoded transaction bytes.
    pub fn consent_summary(&self, wallet_address: &str) -> String {
        let mut parts: Vec<String> = Vec::new();
        let payer_label = if self.fee_payer == wallet_address {
            format!("this wallet ({})", short_sol_addr(&self.fee_payer))
        } else {
            short_sol_addr(&self.fee_payer)
        };
        parts.push(format!(
            "Fee payer: {payer_label} (est. fee {} SOL)",
            format_lamports(self.estimated_fee_lamports)
        ));

        let net_sol = self.wallet_sol_delta(wallet_address);
        if net_sol < 0 {
            parts.push(format!("Wallet SOL delta: -{} SOL", format_lamports((-net_sol) as u64)));
        } else if net_sol > 0 {
            parts.push(format!("Wallet SOL delta: +{} SOL", format_lamports(net_sol as u64)));
        }

        for ix in &self.instructions {
            match ix {
                DecodedSolanaInstruction::SystemTransfer { to, lamports, .. }
                | DecodedSolanaInstruction::SystemTransferWithSeed { to, lamports, .. } => {
                    parts.push(format!(
                        "Send {} SOL -> {}",
                        format_lamports(*lamports),
                        to
                    ));
                }
                DecodedSolanaInstruction::SystemCreateAccount { new_account, lamports, .. } => {
                    parts.push(format!(
                        "Create account {} ({} SOL)",
                        new_account,
                        format_lamports(*lamports)
                    ));
                }
                DecodedSolanaInstruction::SystemAssign { account, owner } => {
                    parts.push(format!("Assign account {} to program {}", short_sol_addr(account), short_sol_addr(owner)));
                }
                DecodedSolanaInstruction::SplTransfer { destination, amount, mint, decimals, symbol, .. } => {
                    let amt_str = match decimals {
                        Some(d) => format_units(*amount as u128, *d as u32),
                        None => format!("{amount} raw units"),
                    };
                    let tok = symbol
                        .clone()
                        .or_else(|| mint.as_deref().map(short_mint_label))
                        .unwrap_or_else(|| "SPL".to_string());
                    parts.push(format!("Send {amt_str} {tok} -> {destination}"));
                }
                DecodedSolanaInstruction::SplApprove { delegate, amount, decimals, symbol, .. } => {
                    let amt_str = match decimals {
                        Some(d) => format_units(*amount as u128, *d as u32),
                        None => format!("{amount} raw units"),
                    };
                    let tok = symbol.as_deref().unwrap_or("SPL");
                    parts.push(format!("Approve delegate {delegate} for {amt_str} {tok}"));
                }
                DecodedSolanaInstruction::SplRevoke { source, .. } => {
                    parts.push(format!("Revoke token delegate on {}", short_sol_addr(source)));
                }
                DecodedSolanaInstruction::SplSetAuthority { account, authority_type, .. } => {
                    parts.push(format!("Change SPL authority (type {authority_type}) on {}", short_sol_addr(account)));
                }
                DecodedSolanaInstruction::SplCloseAccount { account, destination, .. } => {
                    parts.push(format!("Close token account {} -> {}", short_sol_addr(account), destination));
                }
                DecodedSolanaInstruction::SplBurn { amount, decimals, mint, .. } => {
                    let amt_str = match decimals {
                        Some(d) => format_units(*amount as u128, *d as u32),
                        None => format!("{amount} raw units"),
                    };
                    parts.push(format!("Burn {amt_str} of {}", short_mint_label(mint)));
                }
                DecodedSolanaInstruction::CreateAssociatedTokenAccount { owner, mint, .. } => {
                    let tok = KNOWN_SPL_TOKENS
                        .iter()
                        .find(|t| t.mint == mint)
                        .map(|t| t.symbol.to_string())
                        .unwrap_or_else(|| short_mint_label(mint));
                    parts.push(format!("Create {tok} token account for {owner}"));
                }
                DecodedSolanaInstruction::ComputeBudget { action, value } => {
                    parts.push(format!("ComputeBudget {action}={value}"));
                }
                DecodedSolanaInstruction::Memo { text } => {
                    let preview: String = text.chars().take(64).collect();
                    parts.push(format!("Memo: {preview}"));
                }
                DecodedSolanaInstruction::Unknown { program_id, .. } => {
                    parts.push(format!("Unknown program {program_id}"));
                }
            }
        }

        for warn in &self.high_risk_warnings {
            parts.push(format!("WARNING: {warn}"));
        }

        parts.join(" · ")
    }

    pub fn to_consent_json(&self, wallet_address: &str) -> Value {
        json!({
            "version": if self.is_versioned_v0 { "v0" } else { "legacy" },
            "feePayer": self.fee_payer,
            "requiredSigners": self.required_signers,
            "recentBlockhash": self.recent_blockhash,
            "recipients": self.recipients,
            "estimatedFeeLamports": self.estimated_fee_lamports,
            "walletSolDeltaLamports": self.wallet_sol_delta(wallet_address).to_string(),
            "solDeltas": self.sol_deltas.iter().map(|(k, v)| (k.clone(), v.to_string())).collect::<BTreeMap<_, _>>(),
            "splDeltas": self.spl_deltas,
            "instructions": self.instructions,
            "warnings": self.high_risk_warnings,
        })
    }
}

/// Strictly decode a serialized Solana legacy or versioned v0 transaction into
/// validated instructions, recipients, fee payer, and SOL/SPL balance deltas (`HC-S25-01`).
pub fn decode_solana_transaction(tx_bytes: &[u8]) -> Result<DecodedSolanaTransaction, String> {
    if tx_bytes.len() < 68 {
        return Err("Solana transaction is too short.".into());
    }
    let mut off = 0usize;
    let sig_count = read_compact_u16(tx_bytes, &mut off)?;
    if sig_count == 0 || sig_count > 64 {
        return Err("Invalid Solana signature count.".into());
    }
    let sigs_start = off;
    let message_offset = sigs_start
        .checked_add(sig_count * 64)
        .ok_or_else(|| "Solana signature section overflow.".to_string())?;
    if message_offset >= tx_bytes.len() {
        return Err("Truncated Solana transaction signatures.".into());
    }
    let message = &tx_bytes[message_offset..];
    let mut msg_off = 0usize;
    let first = *message
        .first()
        .ok_or_else(|| "Empty Solana transaction message.".to_string())?;
    let is_versioned_v0 = if (first & 0x80) != 0 {
        if first == 0xff {
            return Err("BLIND_SIGN_REFUSED: Off-chain message payload is not a valid Solana transaction.".into());
        }
        let version = first & 0x7f;
        if version != 0 {
            return Err(format!("Unsupported Solana transaction version v{version}."));
        }
        msg_off += 1;
        true
    } else {
        false
    };
    if message.len() < msg_off + 3 {
        return Err("Truncated Solana message header.".into());
    }
    let num_required_signatures = message[msg_off] as usize;
    let num_readonly_signed = message[msg_off + 1] as usize;
    let num_readonly_unsigned = message[msg_off + 2] as usize;
    msg_off += 3;
    if num_required_signatures == 0 || num_required_signatures != sig_count {
        return Err("Mismatched Solana signature header.".into());
    }
    if num_readonly_signed >= num_required_signatures {
        return Err("Invalid Solana message header: fee payer cannot be readonly.".into());
    }
    let key_count = read_compact_u16(message, &mut msg_off)?;
    if key_count < num_required_signatures {
        return Err("Solana message has fewer account keys than required signers.".into());
    }
    if key_count > 256 {
        return Err("Solana message exceeds maximum static account keys.".into());
    }
    if num_readonly_unsigned > key_count - num_required_signatures {
        return Err("Invalid Solana message header: readonly unsigned accounts exceed unsigned keys.".into());
    }
    let keys_end = msg_off
        .checked_add(key_count * 32)
        .ok_or_else(|| "Solana account keys overflow.".to_string())?;
    if keys_end > message.len() {
        return Err("Truncated Solana account keys.".into());
    }
    let mut account_keys = Vec::with_capacity(key_count);
    for i in 0..key_count {
        let start = msg_off + i * 32;
        account_keys.push(encode_base58(&message[start..start + 32]));
    }
    msg_off = keys_end;

    // Recent blockhash (32 bytes)
    let bh_end = msg_off
        .checked_add(32)
        .ok_or_else(|| "Solana blockhash offset overflow.".to_string())?;
    if bh_end > message.len() {
        return Err("Truncated Solana recent blockhash.".into());
    }
    let recent_blockhash = encode_base58(&message[msg_off..bh_end]);
    msg_off = bh_end;

    // Compiled instructions
    let ix_count = read_compact_u16(message, &mut msg_off)?;
    if ix_count > 64 {
        return Err("Solana transaction exceeds maximum instruction count.".into());
    }
    let mut raw_instructions: Vec<(usize, Vec<usize>, Vec<u8>)> = Vec::with_capacity(ix_count);
    for _ in 0..ix_count {
        let program_idx = *message
            .get(msg_off)
            .ok_or_else(|| "Truncated Solana instruction program_id_index.".to_string())?
            as usize;
        msg_off += 1;
        let acct_len = read_compact_u16(message, &mut msg_off)?;
        let acct_end = msg_off
            .checked_add(acct_len)
            .ok_or_else(|| "Solana instruction accounts overflow.".to_string())?;
        if acct_end > message.len() {
            return Err("Truncated Solana instruction account indices.".into());
        }
        let accts: Vec<usize> = message[msg_off..acct_end]
            .iter()
            .map(|&b| b as usize)
            .collect();
        msg_off = acct_end;
        let data_len = read_compact_u16(message, &mut msg_off)?;
        let data_end = msg_off
            .checked_add(data_len)
            .ok_or_else(|| "Solana instruction data overflow.".to_string())?;
        if data_end > message.len() {
            return Err("Truncated Solana instruction data.".into());
        }
        let data = message[msg_off..data_end].to_vec();
        msg_off = data_end;
        raw_instructions.push((program_idx, accts, data));
    }

    // Versioned v0 Address Table Lookups
    let mut address_table_lookup_count = 0usize;
    let mut alt_extra_keys = 0usize;
    if is_versioned_v0 {
        address_table_lookup_count = read_compact_u16(message, &mut msg_off)?;
        for _ in 0..address_table_lookup_count {
            let table_end = msg_off
                .checked_add(32)
                .ok_or_else(|| "Solana ALT pubkey overflow.".to_string())?;
            if table_end > message.len() {
                return Err("Truncated Solana address table lookup pubkey.".into());
            }
            msg_off = table_end;
            let w_len = read_compact_u16(message, &mut msg_off)?;
            let w_end = msg_off
                .checked_add(w_len)
                .ok_or_else(|| "Solana ALT writable indices overflow.".to_string())?;
            if w_end > message.len() {
                return Err("Truncated Solana ALT writable indices.".into());
            }
            msg_off = w_end;
            let r_len = read_compact_u16(message, &mut msg_off)?;
            let r_end = msg_off
                .checked_add(r_len)
                .ok_or_else(|| "Solana ALT readonly indices overflow.".to_string())?;
            if r_end > message.len() {
                return Err("Truncated Solana ALT readonly indices.".into());
            }
            msg_off = r_end;
            alt_extra_keys = alt_extra_keys.saturating_add(w_len).saturating_add(r_len);
        }
    }

    if msg_off != message.len() {
        return Err("Malformed Solana transaction: unexpected trailing bytes.".into());
    }

    let total_keys = key_count.saturating_add(alt_extra_keys);
    let resolve_key = |idx: usize| -> Result<String, String> {
        if idx < key_count {
            Ok(account_keys[idx].clone())
        } else if idx < total_keys {
            Ok(format!("alt#{idx}"))
        } else {
            Err(format!("Malformed Solana instruction: account index {idx} out of bounds."))
        }
    };

    let mut instructions = Vec::with_capacity(raw_instructions.len());
    let mut recipients = Vec::new();
    let mut sol_deltas: BTreeMap<String, i128> = BTreeMap::new();
    let mut spl_deltas = Vec::new();
    let mut has_undecodable_instructions = false;
    let mut high_risk_warnings = Vec::new();

    for (program_idx, accts, data) in raw_instructions {
        if program_idx >= key_count {
            return Err(format!("Malformed Solana instruction: program_id index {program_idx} out of bounds."));
        }
        let program_id = account_keys[program_idx].as_str();
        let mut resolved = Vec::with_capacity(accts.len());
        for idx in accts {
            resolved.push(resolve_key(idx)?);
        }

        match program_id {
            SYSTEM_PROGRAM_ID => {
                if data.len() < 4 {
                    return Err("Malformed System Program instruction: truncated discriminant.".into());
                }
                let disc = u32::from_le_bytes(std::array::from_fn(|j| data[j]));
                match disc {
                    0 => {
                        if data.len() != 52 || resolved.len() < 2 {
                            return Err("Malformed System::CreateAccount instruction.".into());
                        }
                        let lamports = u64::from_le_bytes(std::array::from_fn(|j| data[4 + j]));
                        let space = u64::from_le_bytes(std::array::from_fn(|j| data[12 + j]));
                        let owner = encode_base58(&data[20..52]);
                        let from = resolved[0].clone();
                        let new_account = resolved[1].clone();
                        *sol_deltas.entry(from.clone()).or_insert(0) -= lamports as i128;
                        *sol_deltas.entry(new_account.clone()).or_insert(0) += lamports as i128;
                        push_unique_recipient(&mut recipients, &new_account);
                        instructions.push(DecodedSolanaInstruction::SystemCreateAccount {
                            from,
                            new_account,
                            lamports,
                            space,
                            owner,
                        });
                    }
                    1 => {
                        if data.len() != 36 || resolved.is_empty() {
                            return Err("Malformed System::Assign instruction.".into());
                        }
                        let owner = encode_base58(&data[4..36]);
                        let account = resolved[0].clone();
                        high_risk_warnings.push(format!("Reassigns owner of {} to {}", short_sol_addr(&account), short_sol_addr(&owner)));
                        instructions.push(DecodedSolanaInstruction::SystemAssign { account, owner });
                    }
                    2 => {
                        if data.len() != 12 || resolved.len() < 2 {
                            return Err("Malformed System::Transfer instruction.".into());
                        }
                        let lamports = u64::from_le_bytes(std::array::from_fn(|j| data[4 + j]));
                        let from = resolved[0].clone();
                        let to = resolved[1].clone();
                        *sol_deltas.entry(from.clone()).or_insert(0) -= lamports as i128;
                        *sol_deltas.entry(to.clone()).or_insert(0) += lamports as i128;
                        push_unique_recipient(&mut recipients, &to);
                        instructions.push(DecodedSolanaInstruction::SystemTransfer { from, to, lamports });
                    }
                    11 => {
                        if data.len() < 52 || resolved.len() < 3 {
                            return Err("Malformed System::TransferWithSeed instruction.".into());
                        }
                        let lamports = u64::from_le_bytes(std::array::from_fn(|j| data[4 + j]));
                        let seed_len = u64::from_le_bytes(std::array::from_fn(|j| data[12 + j])) as usize;
                        if data.len() != 52usize.saturating_add(seed_len) {
                            return Err("Malformed System::TransferWithSeed seed length.".into());
                        }
                        let from = resolved[0].clone();
                        let to = resolved[2].clone();
                        *sol_deltas.entry(from.clone()).or_insert(0) -= lamports as i128;
                        *sol_deltas.entry(to.clone()).or_insert(0) += lamports as i128;
                        push_unique_recipient(&mut recipients, &to);
                        instructions.push(DecodedSolanaInstruction::SystemTransferWithSeed { from, to, lamports });
                    }
                    _ => {
                        has_undecodable_instructions = true;
                        instructions.push(DecodedSolanaInstruction::Unknown {
                            program_id: program_id.to_string(),
                            account_count: resolved.len(),
                            data_len: data.len(),
                        });
                    }
                }
            }
            TOKEN_PROGRAM_ID | TOKEN_2022_PROGRAM_ID => {
                let Some(&tag) = data.first() else {
                    return Err("Malformed SPL Token instruction: empty data.".into());
                };
                match tag {
                    3 => {
                        if data.len() != 9 || resolved.len() < 3 {
                            return Err("Malformed SPL Token::Transfer instruction.".into());
                        }
                        let amount = u64::from_le_bytes(std::array::from_fn(|j| data[1 + j]));
                        let source = resolved[0].clone();
                        let destination = resolved[1].clone();
                        let authority = resolved[2].clone();
                        push_unique_recipient(&mut recipients, &destination);
                        spl_deltas.push(SolanaSplDelta {
                            program_id: program_id.to_string(),
                            mint: None,
                            symbol: None,
                            decimals: None,
                            source: source.clone(),
                            destination: destination.clone(),
                            amount,
                        });
                        instructions.push(DecodedSolanaInstruction::SplTransfer {
                            program_id: program_id.to_string(),
                            source,
                            destination,
                            authority,
                            amount,
                            mint: None,
                            decimals: None,
                            symbol: None,
                        });
                    }
                    4 => {
                        if data.len() != 9 || resolved.len() < 3 {
                            return Err("Malformed SPL Token::Approve instruction.".into());
                        }
                        let amount = u64::from_le_bytes(std::array::from_fn(|j| data[1 + j]));
                        let source = resolved[0].clone();
                        let delegate = resolved[1].clone();
                        let owner = resolved[2].clone();
                        push_unique_recipient(&mut recipients, &delegate);
                        high_risk_warnings.push(format!("Grants SPL delegate spending authority to {}", short_sol_addr(&delegate)));
                        instructions.push(DecodedSolanaInstruction::SplApprove {
                            program_id: program_id.to_string(),
                            source,
                            delegate,
                            owner,
                            amount,
                            mint: None,
                            decimals: None,
                            symbol: None,
                        });
                    }
                    5 => {
                        if data.len() != 1 || resolved.len() < 2 {
                            return Err("Malformed SPL Token::Revoke instruction.".into());
                        }
                        instructions.push(DecodedSolanaInstruction::SplRevoke {
                            program_id: program_id.to_string(),
                            source: resolved[0].clone(),
                            owner: resolved[1].clone(),
                        });
                    }
                    6 => {
                        if data.len() < 3 || resolved.len() < 2 {
                            return Err("Malformed SPL Token::SetAuthority instruction.".into());
                        }
                        let authority_type = data[1];
                        let account = resolved[0].clone();
                        let current_authority = resolved[1].clone();
                        high_risk_warnings.push(format!("Changes SPL token authority (type {authority_type}) on {}", short_sol_addr(&account)));
                        instructions.push(DecodedSolanaInstruction::SplSetAuthority {
                            program_id: program_id.to_string(),
                            account,
                            current_authority,
                            authority_type,
                        });
                    }
                    8 => {
                        if data.len() != 9 || resolved.len() < 3 {
                            return Err("Malformed SPL Token::Burn instruction.".into());
                        }
                        let amount = u64::from_le_bytes(std::array::from_fn(|j| data[1 + j]));
                        instructions.push(DecodedSolanaInstruction::SplBurn {
                            program_id: program_id.to_string(),
                            account: resolved[0].clone(),
                            mint: resolved[1].clone(),
                            authority: resolved[2].clone(),
                            amount,
                            decimals: None,
                        });
                    }
                    9 => {
                        if data.len() != 1 || resolved.len() < 3 {
                            return Err("Malformed SPL Token::CloseAccount instruction.".into());
                        }
                        let account = resolved[0].clone();
                        let destination = resolved[1].clone();
                        let owner = resolved[2].clone();
                        push_unique_recipient(&mut recipients, &destination);
                        high_risk_warnings.push(format!("Closes SPL token account {} and sends rent to {}", short_sol_addr(&account), short_sol_addr(&destination)));
                        instructions.push(DecodedSolanaInstruction::SplCloseAccount {
                            program_id: program_id.to_string(),
                            account,
                            destination,
                            owner,
                        });
                    }
                    12 => {
                        if data.len() != 10 || resolved.len() < 4 {
                            return Err("Malformed SPL Token::TransferChecked instruction.".into());
                        }
                        let amount = u64::from_le_bytes(std::array::from_fn(|j| data[1 + j]));
                        let decimals = data[9];
                        let source = resolved[0].clone();
                        let mint = resolved[1].clone();
                        let destination = resolved[2].clone();
                        let authority = resolved[3].clone();
                        let symbol = KNOWN_SPL_TOKENS
                            .iter()
                            .find(|t| t.mint == mint)
                            .map(|t| t.symbol.to_string());
                        push_unique_recipient(&mut recipients, &destination);
                        spl_deltas.push(SolanaSplDelta {
                            program_id: program_id.to_string(),
                            mint: Some(mint.clone()),
                            symbol: symbol.clone(),
                            decimals: Some(decimals),
                            source: source.clone(),
                            destination: destination.clone(),
                            amount,
                        });
                        instructions.push(DecodedSolanaInstruction::SplTransfer {
                            program_id: program_id.to_string(),
                            source,
                            destination,
                            authority,
                            amount,
                            mint: Some(mint),
                            decimals: Some(decimals),
                            symbol,
                        });
                    }
                    13 => {
                        if data.len() != 10 || resolved.len() < 4 {
                            return Err("Malformed SPL Token::ApproveChecked instruction.".into());
                        }
                        let amount = u64::from_le_bytes(std::array::from_fn(|j| data[1 + j]));
                        let decimals = data[9];
                        let source = resolved[0].clone();
                        let mint = resolved[1].clone();
                        let delegate = resolved[2].clone();
                        let owner = resolved[3].clone();
                        let symbol = KNOWN_SPL_TOKENS
                            .iter()
                            .find(|t| t.mint == mint)
                            .map(|t| t.symbol.to_string());
                        push_unique_recipient(&mut recipients, &delegate);
                        high_risk_warnings.push(format!("Grants SPL delegate spending authority to {}", short_sol_addr(&delegate)));
                        instructions.push(DecodedSolanaInstruction::SplApprove {
                            program_id: program_id.to_string(),
                            source,
                            delegate,
                            owner,
                            amount,
                            mint: Some(mint),
                            decimals: Some(decimals),
                            symbol,
                        });
                    }
                    15 => {
                        if data.len() != 10 || resolved.len() < 3 {
                            return Err("Malformed SPL Token::BurnChecked instruction.".into());
                        }
                        let amount = u64::from_le_bytes(std::array::from_fn(|j| data[1 + j]));
                        let decimals = data[9];
                        instructions.push(DecodedSolanaInstruction::SplBurn {
                            program_id: program_id.to_string(),
                            account: resolved[0].clone(),
                            mint: resolved[1].clone(),
                            authority: resolved[2].clone(),
                            amount,
                            decimals: Some(decimals),
                        });
                    }
                    _ => {
                        has_undecodable_instructions = true;
                        instructions.push(DecodedSolanaInstruction::Unknown {
                            program_id: program_id.to_string(),
                            account_count: resolved.len(),
                            data_len: data.len(),
                        });
                    }
                }
            }
            ASSOCIATED_TOKEN_PROGRAM_ID => {
                if !(data.is_empty() || data == [0] || data == [1]) || resolved.len() < 6 {
                    return Err("Malformed Associated Token Account instruction.".into());
                }
                instructions.push(DecodedSolanaInstruction::CreateAssociatedTokenAccount {
                    payer: resolved[0].clone(),
                    ata: resolved[1].clone(),
                    owner: resolved[2].clone(),
                    mint: resolved[3].clone(),
                    token_program: resolved[5].clone(),
                    idempotent: data == [1],
                });
            }
            COMPUTE_BUDGET_PROGRAM_ID => {
                let Some(&tag) = data.first() else {
                    return Err("Malformed ComputeBudget instruction: empty data.".into());
                };
                match tag {
                    2 => {
                        if data.len() != 5 {
                            return Err("Malformed ComputeBudget::SetComputeUnitLimit instruction.".into());
                        }
                        let units = u32::from_le_bytes(std::array::from_fn(|j| data[1 + j])) as u64;
                        instructions.push(DecodedSolanaInstruction::ComputeBudget {
                            action: "setComputeUnitLimit".into(),
                            value: units,
                        });
                    }
                    3 => {
                        if data.len() != 9 {
                            return Err("Malformed ComputeBudget::SetComputeUnitPrice instruction.".into());
                        }
                        let micro_lamports = u64::from_le_bytes(std::array::from_fn(|j| data[1 + j]));
                        instructions.push(DecodedSolanaInstruction::ComputeBudget {
                            action: "setComputeUnitPrice".into(),
                            value: micro_lamports,
                        });
                    }
                    _ => {
                        has_undecodable_instructions = true;
                        instructions.push(DecodedSolanaInstruction::Unknown {
                            program_id: program_id.to_string(),
                            account_count: resolved.len(),
                            data_len: data.len(),
                        });
                    }
                }
            }
            MEMO_PROGRAM_ID | MEMO_V1_PROGRAM_ID => {
                let text = std::str::from_utf8(&data)
                    .map_err(|_| "Malformed Solana Memo instruction: invalid UTF-8.".to_string())?
                    .to_string();
                instructions.push(DecodedSolanaInstruction::Memo { text });
            }
            _ => {
                has_undecodable_instructions = true;
                instructions.push(DecodedSolanaInstruction::Unknown {
                    program_id: program_id.to_string(),
                    account_count: resolved.len(),
                    data_len: data.len(),
                });
            }
        }
    }

    let fee_payer = account_keys[0].clone();
    let required_signers = account_keys[..num_required_signatures].to_vec();
    let estimated_fee_lamports = (sig_count as u64).saturating_mul(SOL_BASE_FEE_LAMPORTS);

    Ok(DecodedSolanaTransaction {
        is_versioned_v0,
        signature_count: sig_count,
        sigs_start,
        message_offset,
        num_required_signatures,
        fee_payer,
        required_signers,
        account_keys,
        recent_blockhash,
        instructions,
        recipients,
        sol_deltas,
        spl_deltas,
        estimated_fee_lamports,
        address_table_lookup_count,
        has_undecodable_instructions,
        high_risk_warnings,
    })
}

// ---------------------------------------------------------------------------
// Offline SPL token metadata registry & formatting (1:1 with tokens.ts)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KnownSplToken {
    pub mint: &'static str,
    pub symbol: &'static str,
    pub name: &'static str,
    pub decimals: u8,
    pub usd_peg: Option<f64>,
    pub accent: Option<&'static str>,
}

pub const KNOWN_SPL_TOKENS: &[KnownSplToken] = &[
    KnownSplToken {
        mint: "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v",
        symbol: "USDC",
        name: "USDC",
        decimals: 6,
        usd_peg: Some(1.0),
        accent: Some("#2775ca"),
    },
    KnownSplToken {
        mint: "Es9vMFrzaCERmJfrF4H2FYD4KCoNkY11McCe8BenwNYB",
        symbol: "USDT",
        name: "Tether USD",
        decimals: 6,
        usd_peg: Some(1.0),
        accent: Some("#26a17b"),
    },
    KnownSplToken {
        mint: "JUPyiwrYJFskUPiHa7hkeR8VUtAeFoSYbKedZNsDvCN",
        symbol: "JUP",
        name: "Jupiter",
        decimals: 6,
        usd_peg: None,
        accent: Some("#19fb9b"),
    },
    KnownSplToken {
        mint: "DezXAZ8z7PnrnRJjz3wXBoRgixCa6xjnB7YaB1pPB263",
        symbol: "BONK",
        name: "Bonk",
        decimals: 5,
        usd_peg: None,
        accent: Some("#f7931a"),
    },
    KnownSplToken {
        mint: "EKpQGSJtjMFqKZ9KQanSqYXRcF8fBopzLHYxdM65zcjm",
        symbol: "WIF",
        name: "dogwifhat",
        decimals: 6,
        usd_peg: None,
        accent: Some("#d97706"),
    },
    KnownSplToken {
        mint: "HZ1JovNiVvGrGNiiYvEozEVgZ58xaU3RKwX8eACQBCt3",
        symbol: "PYTH",
        name: "Pyth Network",
        decimals: 6,
        usd_peg: None,
        accent: Some("#6366f1"),
    },
    KnownSplToken {
        mint: "4k3Dyjzvzp8eMZWUXbBCjEvwSkkk59S5iCNLY3QrkX6R",
        symbol: "RAY",
        name: "Raydium",
        decimals: 6,
        usd_peg: None,
        accent: Some("#38bdf8"),
    },
    KnownSplToken {
        mint: "mSoLzYCxHdYgdzU16g5QSh3i5K3z3KZK7ytfqcJm7So",
        symbol: "mSOL",
        name: "Marinade staked SOL",
        decimals: 9,
        usd_peg: None,
        accent: Some("#14b8a6"),
    },
    KnownSplToken {
        mint: "J1toso1uCk3RLmjorhTtrVwY9HJ7X8V9yYac6Y7kGCPn",
        symbol: "JitoSOL",
        name: "Jito Staked SOL",
        decimals: 9,
        usd_peg: None,
        accent: Some("#84cc16"),
    },
];

pub fn spl_asset_id(mint: &str) -> String {
    format!("{SPL_ASSET_PREFIX}{mint}")
}

pub fn spl_mint_from_asset_id(asset_id: &str) -> Option<&str> {
    let rest = asset_id.strip_prefix(SPL_ASSET_PREFIX)?.trim();
    if rest.is_empty() { None } else { Some(rest) }
}

pub fn short_mint_label(mint: &str) -> String {
    if mint.len() <= 10 {
        return mint.to_string();
    }
    format!("{}…{}", &mint[..4], &mint[mint.len() - 4..])
}

pub fn resolve_spl_token_meta(mint: &str) -> (String, String, Option<f64>, Option<String>) {
    if let Some(known) = KNOWN_SPL_TOKENS.iter().find(|k| k.mint == mint) {
        return (
            known.symbol.to_string(),
            known.name.to_string(),
            known.usd_peg,
            known.accent.map(str::to_string),
        );
    }
    let label = short_mint_label(mint);
    (label.clone(), format!("Token {label}"), None, None)
}

/// Maximum token decimal places supported when formatting untrusted metadata (`HC-S44-03`).
pub const MAX_TOKEN_DECIMALS: u32 = 18;

pub fn format_units(units: u128, decimals: u32) -> String {
    let decimals = decimals.min(MAX_TOKEN_DECIMALS);
    if decimals == 0 {
        return units.to_string();
    }
    let scale = 10u128.pow(decimals);
    let whole = units / scale;
    let frac_num = units % scale;
    if frac_num == 0 {
        return whole.to_string();
    }
    let frac = format!("{frac_num:0width$}", width = decimals as usize);
    let frac = frac.trim_end_matches('0');
    if frac.is_empty() {
        whole.to_string()
    } else {
        format!("{whole}.{frac}")
    }
}

pub fn format_units_short(units: u128, decimals: u32) -> String {
    let decimals = decimals.min(MAX_TOKEN_DECIMALS);
    if units == 0 {
        return "0".to_string();
    }
    let value = units as f64 / 10f64.powi(decimals as i32);
    if !value.is_finite() || value <= 0.0 {
        return format_units(units, decimals);
    }
    let magnitude = value.abs().log10().floor() as i32;
    let places = (3 - magnitude).max(0) as usize;
    let s = format!("{value:.places$}");
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        s
    }
}

pub fn format_lamports(lamports: u64) -> String {
    format_units(lamports as u128, SOL_DECIMALS)
}

pub fn format_sol_short(lamports: u64) -> String {
    format_units_short(lamports as u128, SOL_DECIMALS)
}

pub fn parse_units_decimal(raw: &str, decimals: u32) -> Option<u64> {
    let trimmed = crate::multicoin::normalize_decimal_input(raw)?;
    if trimmed.is_empty() || trimmed.starts_with('-') {
        return None;
    }
    let mut parts = trimmed.split('.');
    let whole_s = parts.next().unwrap_or_default();
    let frac_s = parts.next().unwrap_or_default();
    if parts.next().is_some() {
        return None;
    }
    if whole_s.is_empty() && frac_s.is_empty() {
        return None;
    }
    if !whole_s.bytes().all(|b| b.is_ascii_digit()) || !frac_s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let dec = decimals as usize;
    if frac_s.len() > dec {
        return None;
    }
    let scale = 10u128.pow(decimals);
    let whole: u128 = if whole_s.is_empty() {
        0
    } else {
        whole_s.parse().ok()?
    };
    let mut frac_padded = frac_s.to_string();
    while frac_padded.len() < dec {
        frac_padded.push('0');
    }
    let frac: u128 = if frac_padded.is_empty() {
        0
    } else {
        frac_padded.parse().ok()?
    };
    let total = whole.checked_mul(scale)?.checked_add(frac)?;
    if total == 0 || total > u64::MAX as u128 {
        return None;
    }
    Some(total as u64)
}

// ---------------------------------------------------------------------------
// Durable Solana store model (compatible with TS handcash.solana.v1)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SolanaTokenHolding {
    pub mint: String,
    pub ata: String,
    pub amount: String,
    pub decimals: u8,
    pub token_program: String,
    pub symbol: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usd_peg: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accent: Option<String>,
}

impl SolanaTokenHolding {
    pub fn amount_u64(&self) -> u64 {
        self.amount.trim().parse::<u64>().unwrap_or(0)
    }

    pub fn amount_u128(&self) -> u128 {
        self.amount.trim().parse::<u128>().unwrap_or(0)
    }
}

/// Read-only notice surfaced when funds are discovered at a legacy pre-fix Solana derivation path (`HC-S25-03`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SolanaLegacyRecoveryNotice {
    pub kind: String,
    pub address: String,
    pub lamports: String,
    pub token_count: usize,
    pub message: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SolanaStore {
    pub lamports: String,
    #[serde(default)]
    pub tokens: Vec<SolanaTokenHolding>,
    #[serde(default)]
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub legacy_recovery_notices: Vec<SolanaLegacyRecoveryNotice>,
}

impl SolanaStore {
    pub fn empty() -> Self {
        Self {
            lamports: "0".to_string(),
            tokens: Vec::new(),
            updated_at: 0,
            legacy_recovery_notices: Vec::new(),
        }
    }

    pub fn lamports_u64(&self) -> u64 {
        self.lamports.trim().parse::<u64>().unwrap_or(0)
    }

    pub fn parse(raw: &str) -> Self {
        let Ok(v) = serde_json::from_str::<SolanaStore>(raw) else {
            return Self::empty();
        };
        let tokens = v
            .tokens
            .into_iter()
            .filter(|t| !t.mint.is_empty() && !t.amount.is_empty())
            .collect();
        Self {
            lamports: if v.lamports.trim().is_empty() {
                "0".to_string()
            } else {
                v.lamports
            },
            tokens,
            updated_at: v.updated_at,
            legacy_recovery_notices: v.legacy_recovery_notices,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SendSolanaResult {
    pub signature: String,
    pub amount: String,
    pub fee_lamports: String,
    pub ata_rent_lamports: Option<String>,
}

// ---------------------------------------------------------------------------
// Direct Solana JSON-RPC client (1:1 with src/wallet/solana/rpc.ts)
// ---------------------------------------------------------------------------

pub fn is_valid_solana_rpc_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Ok(url) = reqwest::Url::parse(trimmed) else {
        return false;
    };
    match url.scheme() {
        "https" => url.host_str().is_some(),
        "http" => matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")),
        _ => false,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SolanaTokenAccountInfo {
    pub pubkey: String,
    pub mint: String,
    pub amount: String,
    pub decimals: u8,
    pub token_program: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SolanaAccountInfo {
    pub exists: bool,
    pub lamports: u64,
    pub owner: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SolanaBlockhash {
    pub blockhash: String,
    pub last_valid_block_height: u64,
}

#[derive(Clone)]
pub struct SolanaRpcClient {
    endpoint: String,
    http: reqwest::Client,
}

impl SolanaRpcClient {
    pub fn new(endpoint: String) -> Result<Self, String> {
        let trimmed = endpoint.trim().to_string();
        if !is_valid_solana_rpc_url(&trimmed) {
            return Err("Solana RPC URL must use https:// (or http://localhost for a local node).".into());
        }
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(RPC_TIMEOUT_SECS))
            .build()
            .map_err(|e| format!("Solana RPC client init failed: {e}"))?;
        Ok(Self {
            endpoint: trimmed,
            http,
        })
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    async fn rpc_call(&self, method: &str, params: Value) -> Result<Value, String> {
        let body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params,
        });
        let resp = self
            .http
            .post(&self.endpoint)
            .header("Content-Type", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("Solana RPC request failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("Solana RPC HTTP {}", resp.status().as_u16()));
        }
        let parsed: Value = resp
            .json()
            .await
            .map_err(|e| format!("Solana RPC invalid JSON: {e}"))?;
        if let Some(err) = parsed.get("error") {
            let msg = err
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| {
                    let code = err
                        .get("code")
                        .and_then(Value::as_i64)
                        .map(|c| c.to_string())
                        .unwrap_or_else(|| "unknown".to_string());
                    format!("Solana RPC error ({code})")
                });
            return Err(msg);
        }
        Ok(parsed.get("result").cloned().unwrap_or(Value::Null))
    }

    pub async fn get_balance(&self, address: &str) -> Result<u64, String> {
        let res = self
            .rpc_call("getBalance", json!([address, { "commitment": "confirmed" }]))
            .await?;
        Ok(res.get("value").and_then(Value::as_u64).unwrap_or(0))
    }

    pub async fn get_token_accounts_by_owner(
        &self,
        owner: &str,
        program_id: &str,
    ) -> Result<Vec<SolanaTokenAccountInfo>, String> {
        let res = self
            .rpc_call(
                "getTokenAccountsByOwner",
                json!([
                    owner,
                    { "programId": program_id },
                    { "encoding": "jsonParsed", "commitment": "confirmed" }
                ]),
            )
            .await?;
        let mut out = Vec::new();
        if let Some(items) = res.get("value").and_then(Value::as_array) {
            for item in items {
                let pubkey = item.get("pubkey").and_then(Value::as_str);
                let info = item
                    .pointer("/account/data/parsed/info");
                let mint = info.and_then(|i| i.get("mint")).and_then(Value::as_str);
                let amount = info
                    .and_then(|i| i.pointer("/tokenAmount/amount"))
                    .and_then(Value::as_str);
                let decimals = info
                    .and_then(|i| i.pointer("/tokenAmount/decimals"))
                    .and_then(Value::as_u64);
                if let (Some(pubkey), Some(mint), Some(amount), Some(decimals)) =
                    (pubkey, mint, amount, decimals)
                {
                    out.push(SolanaTokenAccountInfo {
                        pubkey: pubkey.to_string(),
                        mint: mint.to_string(),
                        amount: amount.to_string(),
                        decimals: decimals as u8,
                        token_program: program_id.to_string(),
                    });
                }
            }
        }
        Ok(out)
    }

    pub async fn fetch_all_spl_token_accounts(
        &self,
        owner: &str,
    ) -> Result<Vec<SolanaTokenAccountInfo>, String> {
        let legacy = self
            .get_token_accounts_by_owner(owner, TOKEN_PROGRAM_ID)
            .await?;
        let token2022 = self
            .get_token_accounts_by_owner(owner, TOKEN_2022_PROGRAM_ID)
            .await
            .unwrap_or_default();
        let mut all = legacy;
        all.extend(token2022);
        Ok(all)
    }

    pub async fn get_account_info(&self, address: &str) -> Result<SolanaAccountInfo, String> {
        let res = self
            .rpc_call(
                "getAccountInfo",
                json!([address, { "encoding": "base64", "commitment": "confirmed" }]),
            )
            .await?;
        let Some(val) = res.get("value").filter(|v| !v.is_null()) else {
            return Ok(SolanaAccountInfo {
                exists: false,
                lamports: 0,
                owner: None,
            });
        };
        Ok(SolanaAccountInfo {
            exists: true,
            lamports: val.get("lamports").and_then(Value::as_u64).unwrap_or(0),
            owner: val.get("owner").and_then(Value::as_str).map(str::to_string),
        })
    }

    pub async fn get_latest_blockhash(&self) -> Result<SolanaBlockhash, String> {
        let res = self
            .rpc_call(
                "getLatestBlockhash",
                json!([{ "commitment": "confirmed" }]),
            )
            .await?;
        let blockhash = res
            .pointer("/value/blockhash")
            .and_then(Value::as_str)
            .ok_or_else(|| "Solana RPC did not return a blockhash".to_string())?
            .to_string();
        let last_valid_block_height = res
            .pointer("/value/lastValidBlockHeight")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        Ok(SolanaBlockhash {
            blockhash,
            last_valid_block_height,
        })
    }

    pub async fn get_minimum_balance_for_rent_exemption(&self, data_length: u64) -> Result<u64, String> {
        let res = self
            .rpc_call("getMinimumBalanceForRentExemption", json!([data_length]))
            .await?;
        Ok(res.as_u64().unwrap_or(0))
    }

    pub async fn send_transaction(&self, serialized_tx: &[u8]) -> Result<String, String> {
        let encoded = base64::engine::general_purpose::STANDARD.encode(serialized_tx);
        let res = self
            .rpc_call(
                "sendTransaction",
                json!([encoded, { "encoding": "base64", "preflightCommitment": "confirmed" }]),
            )
            .await?;
        res.as_str()
            .map(str::to_string)
            .ok_or_else(|| "Solana RPC did not return a transaction signature".to_string())
    }
}

/// Aggregate raw SPL/Token-2022 accounts into sorted non-zero `SolanaTokenHolding` rows.
pub fn aggregate_spl_holdings(accounts: Vec<SolanaTokenAccountInfo>) -> Vec<SolanaTokenHolding> {
    let mut by_mint: HashMap<String, SolanaTokenHolding> = HashMap::new();
    for acct in accounts {
        let amt: u128 = acct.amount.trim().parse().unwrap_or(0);
        if amt == 0 {
            continue;
        }
        if let Some(prev) = by_mint.get_mut(&acct.mint) {
            let next = prev.amount_u128().saturating_add(amt);
            prev.amount = next.to_string();
        } else {
            let (symbol, name, usd_peg, accent) = resolve_spl_token_meta(&acct.mint);
            by_mint.insert(
                acct.mint.clone(),
                SolanaTokenHolding {
                    mint: acct.mint,
                    ata: acct.pubkey,
                    amount: amt.to_string(),
                    decimals: acct.decimals,
                    token_program: acct.token_program,
                    symbol,
                    name,
                    usd_peg,
                    accent,
                },
            );
        }
    }
    let mut tokens: Vec<SolanaTokenHolding> = by_mint.into_values().collect();
    tokens.sort_by(|a, b| a.symbol.cmp(&b.symbol));
    tokens
}

// ---------------------------------------------------------------------------
// Core Solana & SPL wallet service facade.
// Basic balance/receive/send/account flows work without Labs; `LabFeature::Solana`
// gates only the experimental in-app webview Solana Wallet Standard dApp bridge.
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SplFeeEstimate {
    pub fee_lamports: u64,
    pub ata_rent_lamports: u64,
    pub needs_ata_creation: bool,
}

/// Returns true only when `Settings -> Labs -> Solana dApp bridge` is enabled.
/// Gates the experimental in-app webview Solana Wallet Standard bridge (`solana_bridge.rs`).
pub fn is_enabled(services: &crate::state::AppServices) -> bool {
    services.lab_enabled(crate::state::LabFeature::Solana)
}

/// Returns true for `"sol"` or any `"spl:<mint>"` asset identifier.
pub fn is_solana_asset_id(asset_id: &str) -> bool {
    asset_id == "sol" || spl_mint_from_asset_id(asset_id).is_some()
}

/// Market coins visible in ticker/coin selector. Always includes `MarketCoin::Sol`.
pub fn visible_market_coins(_solana_enabled: bool) -> Vec<crate::machines::MarketCoin> {
    let mut coins = crate::machines::MarketCoin::ALL.to_vec();
    coins.push(crate::machines::MarketCoin::Sol);
    coins
}

/// Direct Solana JSON-RPC endpoint configured on this device (defaults to Solana mainnet-beta).
pub fn rpc_url(services: &crate::state::AppServices) -> String {
    services
        .durable
        .get(SOLANA_RPC_URL_STORAGE_KEY)
        .map(|s| s.trim().to_string())
        .filter(|s| is_valid_solana_rpc_url(s))
        .unwrap_or_else(|| DEFAULT_SOLANA_RPC_URL.to_string())
}

/// Persist (or reset to default when empty) the direct Solana JSON-RPC endpoint.
pub fn set_rpc_url(services: &crate::state::AppServices, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == DEFAULT_SOLANA_RPC_URL {
        let _ = services.durable.remove(SOLANA_RPC_URL_STORAGE_KEY);
        services.bump_patch();
        return Ok(DEFAULT_SOLANA_RPC_URL.to_string());
    }
    if !is_valid_solana_rpc_url(trimmed) {
        return Err(
            "Invalid Solana RPC URL. Use https:// or http://localhost for a local node."
                .to_string(),
        );
    }
    let _ = services
        .durable
        .set(SOLANA_RPC_URL_STORAGE_KEY, trimmed, false);
    services.bump_patch();
    Ok(trimmed.to_string())
}

fn store_key_for(summary: &crate::state::SessionSummary) -> String {
    format!(
        "{SOLANA_STORE_KEY_BASE}:wallet:{}:{}:{}",
        summary.chain,
        summary.account_index,
        summary.identity_key.trim()
    )
}

fn store_key_lower_for(summary: &crate::state::SessionSummary) -> String {
    format!(
        "{SOLANA_STORE_KEY_BASE}:wallet:{}:{}:{}",
        summary.chain,
        summary.account_index,
        summary.identity_key.trim().to_ascii_lowercase()
    )
}

/// Derive the active account's SLIP-0010 Solana keypair from the active account root
/// (matching `solana_bridge.rs` and Mobile — zero BRC-2 on non-BSV coins, `HC-S25-03`).
fn active_keypair(services: &crate::state::AppServices) -> Result<SolanaKeypair, String> {
    let root = services
        .active_root_secret()
        .ok_or_else(|| "Wallet is locked.".to_string())?;
    solana_keypair_from_root(&root)
}

/// Read-only list of legacy Solana derivation addresses for the active account that
/// differ from the current account-root SLIP-0010 address (`HC-S25-03`):
/// - `legacy_vault_master`: previous UI bug derived from vault master (account #0) on sub-accounts
/// - `legacy_brc42`: pre-SLIP-0010 BRC-42 read-only sweep path
pub fn legacy_recovery_addresses(
    services: &crate::state::AppServices,
) -> Result<Vec<(String, String)>, String> {
    let summary = services
        .current_session_summary()
        .ok_or_else(|| "Wallet is locked.".to_string())?;
    let active_root = services
        .active_root_secret()
        .ok_or_else(|| "Wallet is locked.".to_string())?;
    let active_addr = solana_keypair_from_root(&active_root)?.address;
    let mut out: Vec<(String, String)> = Vec::new();

    if summary.account_index > 0 {
        if let Some(vault_hex) = services.current_root_key_hex() {
            if let Ok(vault_root) = SecretKeyBytes::from_hex(&vault_hex) {
                if let Ok(legacy_kp) = solana_keypair_from_root(&vault_root) {
                    if legacy_kp.address != active_addr {
                        out.push(("legacy_vault_master".to_string(), legacy_kp.address));
                    }
                }
            }
        }
    }
    if let Ok(legacy_brc42) = legacy_brc42_solana_keypair_from_root(&active_root) {
        if legacy_brc42.address != active_addr
            && !out.iter().any(|(_, a)| a == &legacy_brc42.address)
        {
            out.push(("legacy_brc42".to_string(), legacy_brc42.address));
        }
    }
    Ok(out)
}

/// Read-only RPC check for funds at legacy Solana derivation paths (`HC-S25-03`).
/// Never signs, sweeps, or modifies state — returns informational notices only.
pub async fn check_legacy_recovery_notices_async(
    services: &crate::state::AppServices,
    client: &SolanaRpcClient,
) -> Vec<SolanaLegacyRecoveryNotice> {
    let Ok(candidates) = legacy_recovery_addresses(services) else {
        return Vec::new();
    };
    let mut notices = Vec::new();
    for (kind, address) in candidates {
        let lamports = client.get_balance(&address).await.unwrap_or(0);
        let tokens = client
            .fetch_all_spl_token_accounts(&address)
            .await
            .map(aggregate_spl_holdings)
            .unwrap_or_default();
        if lamports > 0 || !tokens.is_empty() {
            let message = match kind.as_str() {
                "legacy_vault_master" => format!(
                    "Legacy Solana funds detected at account #0 vault-master path ({address}): {} SOL, {} SPL token(s). Switch to Account #0 to access or move them safely.",
                    format_lamports(lamports),
                    tokens.len()
                ),
                _ => format!(
                    "Legacy pre-migration Solana funds detected at read-only recovery path ({address}): {} SOL, {} SPL token(s).",
                    format_lamports(lamports),
                    tokens.len()
                ),
            };
            notices.push(SolanaLegacyRecoveryNotice {
                kind,
                address,
                lamports: lamports.to_string(),
                token_count: tokens.len(),
                message,
            });
        }
    }
    notices
}

/// Cooperative BRC-249 holding guard for Solana sign/send (`HC-S25-04`).
/// Enforces local holding and gap-checked remote freshness without manual UI prompts.
pub(crate) async fn enforce_solana_holding_guard_async(
    services: &crate::state::AppServices,
) -> Result<(), String> {
    if let Some(refusal) = services.active_account_spend_refusal() {
        return Err(refusal);
    }
    crate::native_services::ensure_holding_fresh(services).await?;
    Ok(())
}

/// Derive the active account's Solana base58 address.
pub fn active_address(services: &crate::state::AppServices) -> Result<String, String> {
    Ok(active_keypair(services)?.address)
}

/// Read the cached `SolanaStore` for `summary`.
pub fn read_cached_store(
    services: &crate::state::AppServices,
    summary: &crate::state::SessionSummary,
) -> Option<SolanaStore> {
    let raw = services
        .durable
        .get(&store_key_for(summary))
        .or_else(|| services.durable.get(&store_key_lower_for(summary)))?;
    Some(SolanaStore::parse(&raw))
}

fn persist_store(
    services: &crate::state::AppServices,
    summary: &crate::state::SessionSummary,
    store: &SolanaStore,
) {
    if let Ok(raw) = serde_json::to_string(store) {
        let _ = services.durable.set(&store_key_for(summary), &raw, false);
        services.bump_patch();
    }
}

/// NetworkPicker options for Solana & held SPL tokens.
pub fn network_options(
    services: &crate::state::AppServices,
    summary: Option<&crate::state::SessionSummary>,
) -> Vec<crate::ui_helpers::NetworkAssetOption> {
    let mut opts = vec![crate::ui_helpers::NetworkAssetOption {
        value: "sol".to_string(),
        name: "Solana".to_string(),
        sym: "SOL".to_string(),
        detail: Some(SOLANA_PAYMENT_ETA.to_string()),
        disabled: false,
    }];
    if let Some(s) = summary {
        if let Some(store) = read_cached_store(services, s) {
            for tok in store.tokens {
                opts.push(crate::ui_helpers::NetworkAssetOption {
                    value: spl_asset_id(&tok.mint),
                    name: format!("{} · Solana", tok.symbol),
                    sym: tok.symbol,
                    detail: Some(SOLANA_PAYMENT_ETA.to_string()),
                    disabled: false,
                });
            }
        }
    }
    opts
}

/// Fetch live SOL balance + SPL / Token-2022 accounts directly from the configured Solana RPC.
pub async fn refresh_wallet_async(
    services: std::sync::Arc<crate::state::AppServices>,
) -> Result<SolanaStore, String> {
    let summary = services
        .current_session_summary()
        .ok_or_else(|| "Wallet is locked.".to_string())?;
    let kp = active_keypair(&services)?;
    let client = SolanaRpcClient::new(rpc_url(&services))?;
    let lamports = client.get_balance(&kp.address).await?;
    let accounts = client.fetch_all_spl_token_accounts(&kp.address).await?;
    let tokens = aggregate_spl_holdings(accounts);
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let legacy_recovery_notices = check_legacy_recovery_notices_async(&services, &client).await;
    let store = SolanaStore {
        lamports: lamports.to_string(),
        tokens,
        updated_at: now_ms,
        legacy_recovery_notices,
    };
    persist_store(&services, &summary, &store);
    Ok(store)
}

/// Estimate network fee + optional recipient ATA creation rent for an SPL send.
pub async fn estimate_spl_send_fee_async(
    services: std::sync::Arc<crate::state::AppServices>,
    to: &str,
    mint: &str,
    token_program: &str,
) -> Result<SplFeeEstimate, String> {
    let to = to.trim();
    if !is_solana_address(to) {
        return Err("Not a valid Solana recipient address.".to_string());
    }
    let dest_ata = derive_associated_token_address(to, mint, token_program)?;
    let client = SolanaRpcClient::new(rpc_url(&services))?;
    let exists = client
        .get_account_info(&dest_ata)
        .await
        .map(|i| i.exists)
        .unwrap_or(false);
    if exists {
        return Ok(SplFeeEstimate {
            fee_lamports: SOL_BASE_FEE_LAMPORTS,
            ata_rent_lamports: 0,
            needs_ata_creation: false,
        });
    }
    let rent = client
        .get_minimum_balance_for_rent_exemption(SPL_ACCOUNT_BYTES)
        .await
        .unwrap_or(SPL_ATA_RENT_FALLBACK_LAMPORTS);
    Ok(SplFeeEstimate {
        fee_lamports: SOL_BASE_FEE_LAMPORTS,
        ata_rent_lamports: rent,
        needs_ata_creation: true,
    })
}

/// Build, sign, and submit a native SOL transfer directly to the configured Solana RPC.
pub async fn send_sol_async(
    services: std::sync::Arc<crate::state::AppServices>,
    to: &str,
    lamports: u64,
) -> Result<SendSolanaResult, String> {
    enforce_solana_holding_guard_async(&services).await?;
    if lamports == 0 {
        return Err("Amount must be greater than 0.".to_string());
    }
    let to = to.trim();
    if !is_solana_address(to) {
        return Err("Not a valid Solana recipient address.".to_string());
    }
    let kp = active_keypair(&services)?;
    if to == kp.address {
        return Err("Cannot send SOL to your own Solana address.".to_string());
    }
    let client = SolanaRpcClient::new(rpc_url(&services))?;
    let balance = client.get_balance(&kp.address).await?;
    let needed = lamports.saturating_add(SOL_BASE_FEE_LAMPORTS);
    if balance < needed {
        return Err(format!(
            "Insufficient SOL balance (need {} SOL including fee, have {} SOL).",
            format_lamports(needed),
            format_lamports(balance)
        ));
    }
    let bh = client.get_latest_blockhash().await?;
    let built = build_sol_transfer_tx(&kp.seed, to, lamports, &bh.blockhash)?;
    let sig = client.send_transaction(&built.serialized).await?;
    let _ = refresh_wallet_async(services).await;
    Ok(SendSolanaResult {
        signature: sig,
        amount: lamports.to_string(),
        fee_lamports: SOL_BASE_FEE_LAMPORTS.to_string(),
        ata_rent_lamports: None,
    })
}

/// Build, sign, and submit an SPL / Token-2022 TransferChecked directly to the configured Solana RPC.
pub async fn send_spl_async(
    services: std::sync::Arc<crate::state::AppServices>,
    to: &str,
    mint: &str,
    amount: u64,
    decimals: u8,
    token_program: &str,
) -> Result<SendSolanaResult, String> {
    enforce_solana_holding_guard_async(&services).await?;
    if amount == 0 {
        return Err("Amount must be greater than 0.".to_string());
    }
    let to = to.trim();
    if !is_solana_address(to) {
        return Err("Not a valid Solana recipient address.".to_string());
    }
    let kp = active_keypair(&services)?;
    if to == kp.address {
        return Err("Cannot send SPL tokens to your own Solana address.".to_string());
    }
    let dest_ata = derive_associated_token_address(to, mint, token_program)?;
    let client = SolanaRpcClient::new(rpc_url(&services))?;
    let dest_exists = client
        .get_account_info(&dest_ata)
        .await
        .map(|i| i.exists)
        .unwrap_or(false);
    let ata_rent = if dest_exists {
        0
    } else {
        client
            .get_minimum_balance_for_rent_exemption(SPL_ACCOUNT_BYTES)
            .await
            .unwrap_or(SPL_ATA_RENT_FALLBACK_LAMPORTS)
    };
    let sol_balance = client.get_balance(&kp.address).await?;
    let sol_needed = SOL_BASE_FEE_LAMPORTS.saturating_add(ata_rent);
    if sol_balance < sol_needed {
        return Err(format!(
            "Insufficient SOL for network fee{} (need {} SOL, have {} SOL).",
            if ata_rent > 0 { " + recipient token account rent" } else { "" },
            format_lamports(sol_needed),
            format_lamports(sol_balance)
        ));
    }
    let bh = client.get_latest_blockhash().await?;
    let built = build_spl_transfer_tx(
        &kp.seed,
        to,
        mint,
        amount,
        decimals,
        token_program,
        !dest_exists,
        &bh.blockhash,
    )?;
    let sig = client.send_transaction(&built.tx.serialized).await?;
    let _ = refresh_wallet_async(services).await;
    Ok(SendSolanaResult {
        signature: sig,
        amount: amount.to_string(),
        fee_lamports: SOL_BASE_FEE_LAMPORTS.to_string(),
        ata_rent_lamports: if ata_rent > 0 {
            Some(ata_rent.to_string())
        } else {
            None
        },
    })
}

// ---------------------------------------------------------------------------
// Aeon Statecharts for isolated Solana UI (0 ad-hoc use_signal calls)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SolanaRpcFormState {
    Idle,
    Saved,
    Error,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SolanaRpcFormContext {
    pub saved: String,
    pub draft: String,
    pub message: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SolanaRpcFormEvent {
    Edit(String),
    Saved { url: String, message: String },
    Error(String),
}

pub struct SolanaRpcFormMachine;

impl handcash_machines::Statechart for SolanaRpcFormMachine {
    type State = SolanaRpcFormState;
    type Context = SolanaRpcFormContext;
    type Event = SolanaRpcFormEvent;
    type Input = String;

    const ID: &'static str = "solanaRpcForm";

    fn initial(saved_url: Self::Input) -> handcash_machines::Snapshot<Self::State, Self::Context> {
        handcash_machines::Snapshot::new(
            SolanaRpcFormState::Idle,
            SolanaRpcFormContext {
                saved: saved_url.clone(),
                draft: saved_url,
                message: None,
            },
        )
    }

    fn transition(
        snapshot: &handcash_machines::Snapshot<Self::State, Self::Context>,
        event: Self::Event,
    ) -> handcash_machines::Snapshot<Self::State, Self::Context> {
        let mut ctx = snapshot.context.clone();
        match event {
            SolanaRpcFormEvent::Edit(draft) => {
                ctx.draft = draft;
                ctx.message = None;
                handcash_machines::Snapshot::new(SolanaRpcFormState::Idle, ctx)
            }
            SolanaRpcFormEvent::Saved { url, message } => {
                ctx.saved = url.clone();
                ctx.draft = url;
                ctx.message = Some(message);
                handcash_machines::Snapshot::new(SolanaRpcFormState::Saved, ctx)
            }
            SolanaRpcFormEvent::Error(err) => {
                ctx.message = Some(err);
                handcash_machines::Snapshot::new(SolanaRpcFormState::Error, ctx)
            }
        }
    }

    fn state_value(state: &Self::State) -> handcash_machines::StateValue {
        match state {
            SolanaRpcFormState::Idle => handcash_machines::StateValue::leaf("idle"),
            SolanaRpcFormState::Saved => handcash_machines::StateValue::leaf("saved"),
            SolanaRpcFormState::Error => handcash_machines::StateValue::leaf("error"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SolanaSendState {
    Editing,
    Confirming,
    Sending,
    Failure,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SolanaSendContext {
    pub recipient: String,
    pub amount: String,
    pub fiat_mode: bool,
    pub spl_fee: Option<SplFeeEstimate>,
    pub error: Option<String>,
}

impl Default for SolanaSendContext {
    fn default() -> Self {
        Self {
            recipient: String::new(),
            amount: String::new(),
            fiat_mode: true,
            spl_fee: None,
            error: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SolanaSendEvent {
    EditRecipient(String),
    EditAmount(String),
    SetFiatMode(bool),
    SetSplFee(Option<SplFeeEstimate>),
    Review,
    Back,
    Submit,
    Fail(String),
    Reset,
}

pub struct SolanaSendMachine;

impl handcash_machines::Statechart for SolanaSendMachine {
    type State = SolanaSendState;
    type Context = SolanaSendContext;
    type Event = SolanaSendEvent;
    type Input = ();

    const ID: &'static str = "solanaSend";

    fn initial(_input: Self::Input) -> handcash_machines::Snapshot<Self::State, Self::Context> {
        handcash_machines::Snapshot::new(SolanaSendState::Editing, SolanaSendContext::default())
    }

    fn transition(
        snapshot: &handcash_machines::Snapshot<Self::State, Self::Context>,
        event: Self::Event,
    ) -> handcash_machines::Snapshot<Self::State, Self::Context> {
        let mut ctx = snapshot.context.clone();
        match event {
            SolanaSendEvent::EditRecipient(recipient) => {
                ctx.recipient = recipient;
                ctx.spl_fee = None;
                ctx.error = None;
                handcash_machines::Snapshot::new(SolanaSendState::Editing, ctx)
            }
            SolanaSendEvent::EditAmount(amount) => {
                ctx.amount = amount;
                ctx.error = None;
                handcash_machines::Snapshot::new(SolanaSendState::Editing, ctx)
            }
            SolanaSendEvent::SetFiatMode(fiat_mode) => {
                ctx.fiat_mode = fiat_mode;
                handcash_machines::Snapshot::new(snapshot.value, ctx)
            }
            SolanaSendEvent::SetSplFee(fee) => {
                ctx.spl_fee = fee;
                handcash_machines::Snapshot::new(snapshot.value, ctx)
            }
            SolanaSendEvent::Review => {
                ctx.error = None;
                handcash_machines::Snapshot::new(SolanaSendState::Confirming, ctx)
            }
            SolanaSendEvent::Back => {
                ctx.error = None;
                handcash_machines::Snapshot::new(SolanaSendState::Editing, ctx)
            }
            SolanaSendEvent::Submit => {
                ctx.error = None;
                handcash_machines::Snapshot::new(SolanaSendState::Sending, ctx)
            }
            SolanaSendEvent::Fail(err) => {
                ctx.error = Some(err);
                handcash_machines::Snapshot::new(SolanaSendState::Failure, ctx)
            }
            SolanaSendEvent::Reset => {
                handcash_machines::Snapshot::new(SolanaSendState::Editing, SolanaSendContext::default())
            }
        }
    }

    fn state_value(state: &Self::State) -> handcash_machines::StateValue {
        match state {
            SolanaSendState::Editing => handcash_machines::StateValue::leaf("editing"),
            SolanaSendState::Confirming => handcash_machines::StateValue::leaf("confirming"),
            SolanaSendState::Sending => handcash_machines::StateValue::leaf("sending"),
            SolanaSendState::Failure => handcash_machines::StateValue::leaf("failure"),
        }
    }
}

// ---------------------------------------------------------------------------
// Tests (RFC 8032 vectors, Base58, per-account derivation, PDA/ATA, Tx, RPC)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn hex32(h: &str) -> [u8; 32] {
        hex::decode(h).unwrap().try_into().unwrap()
    }

    #[test]
    fn ed25519_matches_rfc8032_test_1() {
        let seed = hex32("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60");
        let expected_pub = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
        let expected_sig = concat!(
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155",
            "5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
        );
        let pub_key = ed25519_public_key(&seed);
        assert_eq!(hex::encode(pub_key), expected_pub);
        assert!(is_on_ed25519_curve(&pub_key));
        let sig = ed25519_sign(&[], &seed);
        assert_eq!(hex::encode(sig), expected_sig);
        assert!(ed25519_verify(&sig, &[], &pub_key));
        assert!(!ed25519_verify(&sig, &[0], &pub_key));
        let mut bad_sig = sig;
        bad_sig[0] ^= 1;
        assert!(!ed25519_verify(&bad_sig, &[], &pub_key));
    }

    #[test]
    fn ed25519_matches_rfc8032_test_2() {
        let seed = hex32("4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb");
        let expected_pub = "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c";
        let expected_sig = concat!(
            "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da",
            "085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00"
        );
        let msg = [0x72u8];
        let pub_key = ed25519_public_key(&seed);
        assert_eq!(hex::encode(pub_key), expected_pub);
        let sig = ed25519_sign(&msg, &seed);
        assert_eq!(hex::encode(sig), expected_sig);
        assert!(ed25519_verify(&sig, &msg, &pub_key));
    }

    #[test]
    fn ed25519_matches_rfc8032_test_3() {
        let seed = hex32("c5aa8df43f9f837bedb7442f31dcb7b166d38535076f094b85ce3a2e0b4458f7");
        let expected_pub = "fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025";
        let expected_sig = concat!(
            "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac",
            "18ff9b538d16f290ae67f760984dc6594a7c15e9716ed28dc027beceea1ec40a"
        );
        let msg = [0xafu8, 0x82u8];
        let pub_key = ed25519_public_key(&seed);
        assert_eq!(hex::encode(pub_key), expected_pub);
        let sig = ed25519_sign(&msg, &seed);
        assert_eq!(hex::encode(sig), expected_sig);
        assert!(ed25519_verify(&sig, &msg, &pub_key));
    }

    #[test]
    fn base58_and_per_account_key_derivation() {
        let zero32 = [0u8; 32];
        assert_eq!(encode_base58(&zero32), "1".repeat(32));
        assert_eq!(decode_base58(&"1".repeat(32)).unwrap(), zero32);
        assert!(is_solana_address(SYSTEM_PROGRAM_ID));
        assert!(is_solana_address("EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v"));
        assert!(!is_solana_address("0x0000000000000000000000000000000000000000"));
        assert!(!is_solana_address("short"));

        let root_a = SecretKeyBytes::from_hex(&"11".repeat(32)).unwrap();
        let root_b = SecretKeyBytes::from_hex(&"22".repeat(32)).unwrap();
        let kp_a1 = solana_keypair_from_root(&root_a).unwrap();
        let kp_a2 = solana_keypair_from_root(&root_a).unwrap();
        let kp_b = solana_keypair_from_root(&root_b).unwrap();
        assert_eq!(kp_a1.address, kp_a2.address);
        assert_eq!(derive_solana_seed(&root_a).unwrap(), kp_a1.seed);
        assert_ne!(kp_a1.address, kp_b.address);
        assert!(is_solana_address(&kp_a1.address));
        assert!(is_on_ed25519_curve(&kp_a1.public_key));
        // SLIP-0010 is distinct from legacy BRC-42 sweep key, which remains recoverable
        let legacy = legacy_brc42_solana_keypair_from_root(&root_a).unwrap();
        assert_ne!(kp_a1.address, legacy.address);
        assert!(is_solana_address(&legacy.address));
        assert_ne!(solana_keypair_from_root_at(&root_a, 1).unwrap().address, kp_a1.address);
    }

    #[test]
    fn pda_and_ata_derivation_off_curve() {
        let owner = "vines1vzrYbzLMRdu58ou5XTby4qAqVRLmqo36NKPTg";
        let usdc_mint = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";
        let ata = derive_associated_token_address(owner, usdc_mint, TOKEN_PROGRAM_ID).unwrap();
        assert!(is_solana_address(&ata));
        assert!(!is_on_ed25519_curve(&solana_public_key_bytes(&ata).unwrap()));
        assert_eq!(
            derive_associated_token_address(owner, usdc_mint, TOKEN_PROGRAM_ID).unwrap(),
            ata
        );
        let ata2022 = derive_associated_token_address(owner, usdc_mint, TOKEN_2022_PROGRAM_ID).unwrap();
        assert_ne!(ata2022, ata);
        assert!(!is_on_ed25519_curve(&solana_public_key_bytes(&ata2022).unwrap()));

        let prog: [u8; 32] = decode_base58("BPFLoaderUpgradeab1e11111111111111111111111")
            .unwrap()
            .try_into()
            .unwrap();
        let (pda, _bump) = find_program_address(&[b""], &prog).unwrap();
        assert!(!is_on_ed25519_curve(&pda));
    }

    #[test]
    fn compact_u16_and_legacy_tx_builder() {
        assert_eq!(encode_compact_u16(0), vec![0]);
        assert_eq!(encode_compact_u16(127), vec![0x7f]);
        assert_eq!(encode_compact_u16(128), vec![0x80, 0x01]);
        assert_eq!(encode_compact_u16(16383), vec![0xff, 0x7f]);
        assert_eq!(encode_compact_u16(16384), vec![0x80, 0x80, 0x01]);

        let seed = hex32("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60");
        let pub_key = ed25519_public_key(&seed);
        let recipient = "vines1vzrYbzLMRdu58ou5XTby4qAqVRLmqo36NKPTg";
        let usdc_mint = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";
        let blockhash = encode_base58(&[7u8; 32]);

        let sol_tx = build_sol_transfer_tx(&seed, recipient, 1_500_000, &blockhash).unwrap();
        assert!(ed25519_verify(&sol_tx.signature, &sol_tx.message, &pub_key));
        assert_eq!(sol_tx.serialized[0], 1);
        assert_eq!(sol_tx.serialized.len(), 1 + 64 + sol_tx.message.len());
        assert_eq!(&sol_tx.message[..3], &[1, 0, 1]);

        let spl_no_ata = build_spl_transfer_tx(
            &seed,
            recipient,
            usdc_mint,
            2_500_000,
            6,
            TOKEN_PROGRAM_ID,
            false,
            &blockhash,
        )
        .unwrap();
        assert!(ed25519_verify(&spl_no_ata.tx.signature, &spl_no_ata.tx.message, &pub_key));
        assert_ne!(spl_no_ata.source_ata, spl_no_ata.destination_ata);

        let spl_with_ata = build_spl_transfer_tx(
            &seed,
            recipient,
            usdc_mint,
            2_500_000,
            6,
            TOKEN_PROGRAM_ID,
            true,
            &blockhash,
        )
        .unwrap();
        assert!(ed25519_verify(&spl_with_ata.tx.signature, &spl_with_ata.tx.message, &pub_key));
        assert!(spl_with_ata.tx.message.len() > spl_no_ata.tx.message.len());
    }

    #[test]
    fn rpc_url_validation_and_token_formatting() {
        assert!(is_valid_solana_rpc_url(DEFAULT_SOLANA_RPC_URL));
        assert!(is_valid_solana_rpc_url("http://localhost:8899"));
        assert!(is_valid_solana_rpc_url("http://127.0.0.1:8899"));
        assert!(!is_valid_solana_rpc_url("http://rpc.example.com"));
        assert!(!is_valid_solana_rpc_url(""));
        assert!(!is_valid_solana_rpc_url("not-a-url"));

        assert_eq!(format_lamports(1_500_000_000), "1.5");
        assert_eq!(format_lamports(5_000), "0.000005");
        assert_eq!(format_units(2_500_000, 6), "2.5");
        assert_eq!(parse_units_decimal("1.5", 9), Some(1_500_000_000));
        assert_eq!(parse_units_decimal("2.5", 6), Some(2_500_000));
        assert_eq!(parse_units_decimal("0", 9), None);
        assert_eq!(spl_asset_id("EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v"), "spl:EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v");
        assert_eq!(spl_mint_from_asset_id("spl:abc"), Some("abc"));
        assert_eq!(spl_mint_from_asset_id("sol"), None);
        assert!(is_solana_asset_id("sol"));
        assert!(is_solana_asset_id("spl:abc"));
        assert!(!is_solana_asset_id("bsv"));
    }

    #[test]
    fn visible_market_coins_always_includes_sol() {
        let off = visible_market_coins(false);
        assert!(off.contains(&crate::machines::MarketCoin::Sol));
        assert_eq!(off.len(), crate::machines::MarketCoin::ALL.len() + 1);

        let on = visible_market_coins(true);
        assert!(on.contains(&crate::machines::MarketCoin::Sol));
        assert_eq!(on.len(), crate::machines::MarketCoin::ALL.len() + 1);
    }

    #[test]
    fn basic_solana_wallet_works_without_labs_flag() {
        let dir = std::env::temp_dir().join(format!(
            "hc-solana-no-labs-{}-{}",
            std::process::id(),
            crate::state::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let svc = crate::state::AppServices::open_in(dir.clone(), false).unwrap();
        let (summary, _) = svc
            .restore_vault_root_key_onboard("sol-no-labs", &"99".repeat(32), "main")
            .unwrap();
        assert!(!is_enabled(&svc));
        let addr = active_address(&svc).expect("active_address must work without Labs");
        assert!(is_solana_address(&addr));
        let opts = network_options(&svc, Some(&summary));
        assert!(opts.iter().any(|o| o.value == "sol"));
        let store = SolanaStore {
            lamports: "420000".to_string(),
            tokens: Vec::new(),
            updated_at: 123,
            legacy_recovery_notices: Vec::new(),
        };
        persist_store(&svc, &summary, &store);
        let loaded = read_cached_store(&svc, &summary).expect("read_cached_store must work without Labs");
        assert_eq!(loaded.lamports_u64(), 420_000);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decodes_sol_and_spl_transactions_with_recipients_and_deltas_hc_s25_01() {
        let kp = solana_keypair_from_root(&SecretKeyBytes::from_hex(&"11".repeat(32)).unwrap()).unwrap();
        let dest = solana_keypair_from_root(&SecretKeyBytes::from_hex(&"22".repeat(32)).unwrap()).unwrap();
        let blockhash = encode_base58(&[7u8; 32]);
        let usdc_mint = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";

        let sol_tx = build_sol_transfer_tx(&kp.seed, &dest.address, 250_000_000, &blockhash).unwrap();
        let decoded_sol = decode_solana_transaction(&sol_tx.serialized).unwrap();
        assert!(decoded_sol.refuse_if_blind_sign().is_ok());
        assert_eq!(decoded_sol.fee_payer, kp.address);
        assert_eq!(decoded_sol.recipients, vec![dest.address.clone()]);
        assert_eq!(decoded_sol.sol_deltas.get(&kp.address), Some(&-250_000_000));
        assert_eq!(decoded_sol.sol_deltas.get(&dest.address), Some(&250_000_000));
        assert_eq!(decoded_sol.wallet_sol_delta(&kp.address), -(250_000_000 + SOL_BASE_FEE_LAMPORTS as i128));
        let summary_sol = decoded_sol.consent_summary(&kp.address);
        assert!(summary_sol.contains(&dest.address) && summary_sol.contains("0.25 SOL"));

        let spl_tx = build_spl_transfer_tx(
            &kp.seed,
            &dest.address,
            usdc_mint,
            3_500_000,
            6,
            TOKEN_PROGRAM_ID,
            true,
            &blockhash,
        )
        .unwrap();
        let decoded_spl = decode_solana_transaction(&spl_tx.tx.serialized).unwrap();
        assert!(decoded_spl.refuse_if_blind_sign().is_ok());
        assert_eq!(decoded_spl.fee_payer, kp.address);
        assert_eq!(decoded_spl.instructions.len(), 2);
        assert_eq!(decoded_spl.spl_deltas.len(), 1);
        assert_eq!(decoded_spl.spl_deltas[0].amount, 3_500_000);
        assert_eq!(decoded_spl.spl_deltas[0].symbol.as_deref(), Some("USDC"));
        assert_eq!(decoded_spl.spl_deltas[0].destination, spl_tx.destination_ata);
        let summary_spl = decoded_spl.consent_summary(&kp.address);
        assert!(summary_spl.contains("3.5 USDC") && summary_spl.contains(&spl_tx.destination_ata));
    }

    #[test]
    fn offchain_message_domain_separation_blocks_tx_forgery_hc_s25_02() {
        let kp = solana_keypair_from_root(&SecretKeyBytes::from_hex(&"33".repeat(32)).unwrap()).unwrap();
        let dest = solana_keypair_from_root(&SecretKeyBytes::from_hex(&"44".repeat(32)).unwrap()).unwrap();
        let blockhash = encode_base58(&[9u8; 32]);
        let tx = build_sol_transfer_tx(&kp.seed, &dest.address, 1_000_000, &blockhash).unwrap();

        let (signed_msg, sig) = sign_solana_offchain_message(&tx.message, &kp).unwrap();
        assert!(signed_msg.starts_with(SOLANA_OFFCHAIN_SIGNING_DOMAIN));
        assert!(verify_solana_offchain_message(&signed_msg, &sig, &kp.public_key));
        // Signature must NOT validate over raw transaction message bytes
        assert!(!ed25519_verify(&sig, &tx.message, &kp.public_key));
        // And wrapping signed_msg into a wire transaction must be refused by the tx decoder
        let mut forged_wire = vec![1u8];
        forged_wire.extend_from_slice(&sig);
        forged_wire.extend_from_slice(&signed_msg);
        let err = decode_solana_transaction(&forged_wire).unwrap_err();
        assert!(err.contains("BLIND_SIGN_REFUSED"), "got: {err}");
    }

    #[test]
    fn ui_keys_match_active_account_root_and_detect_legacy_recovery_funds_hc_s25_03() {
        let dir = std::env::temp_dir().join(format!(
            "hc-solana-acct-root-{}-{}",
            std::process::id(),
            crate::state::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let svc = crate::state::AppServices::open_in(dir.clone(), false).unwrap();
        let (_sum0, _) = svc
            .restore_vault_root_key_onboard("sol-acct-test", &"66".repeat(32), "main")
            .unwrap();
        svc.set_lab_enabled(crate::state::LabFeature::Solana, true);

        let addr_acct0 = active_address(&svc).unwrap();
        let bridge_acct0 = solana_keypair_from_root(&svc.active_root_secret().unwrap()).unwrap().address;
        assert_eq!(addr_acct0, bridge_acct0);

        // Create & switch to sub-account #1: UI address MUST match active sub-account root, NOT vault master!
        let (_row1, sum1) = svc.create_vault_account().unwrap();
        assert_eq!(sum1.account_index, 1);
        let addr_acct1 = active_address(&svc).unwrap();
        let bridge_acct1 = solana_keypair_from_root(&svc.active_root_secret().unwrap()).unwrap().address;
        assert_eq!(addr_acct1, bridge_acct1, "UI and bridge Solana keys must match on sub-accounts");
        assert_ne!(addr_acct1, addr_acct0, "sub-account #1 must not reuse vault master account #0 Solana key");

        // Read-only legacy recovery addresses include both legacy_vault_master (acct #0) and legacy_brc42
        let legacy_addrs = legacy_recovery_addresses(&svc).unwrap();
        assert!(legacy_addrs.iter().any(|(k, a)| k == "legacy_vault_master" && a == &addr_acct0));
        assert!(legacy_addrs.iter().any(|(k, _)| k == "legacy_brc42"));

        // Spin up a tiny mock Solana HTTP RPC on localhost reporting 1.5 SOL at legacy_vault_master
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let legacy_funded = addr_acct0.clone();
        let server = std::thread::spawn(move || {
            use std::io::{Read, Write};
            for _ in 0..8 {
                let Ok((mut stream, _)) = listener.accept() else { break; };
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let body = if req.contains("getBalance") && req.contains(&legacy_funded) {
                    r#"{"jsonrpc":"2.0","id":1,"result":{"value":1500000000}}"#
                } else if req.contains("getBalance") {
                    r#"{"jsonrpc":"2.0","id":1,"result":{"value":0}}"#
                } else {
                    r#"{"jsonrpc":"2.0","id":1,"result":{"value":[]}}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let client = SolanaRpcClient::new(format!("http://127.0.0.1:{port}")).unwrap();
        let notices = svc
            .engine
            .runtime_handle()
            .block_on(check_legacy_recovery_notices_async(&svc, &client));
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].kind, "legacy_vault_master");
        assert_eq!(notices[0].address, addr_acct0);
        assert_eq!(notices[0].lamports, "1500000000");
        assert!(notices[0].message.contains("1.5 SOL"));

        drop(server);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn enforces_brc249_holding_guard_on_solana_send_hc_s25_04() {
        let dir = std::env::temp_dir().join(format!(
            "hc-solana-holding-{}-{}",
            std::process::id(),
            crate::state::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let svc = crate::state::AppServices::open_in(dir.clone(), false).unwrap();
        let (summary, _) = svc
            .restore_vault_root_key_onboard("sol-hold-test", &"77".repeat(32), "main")
            .unwrap();
        svc.set_lab_enabled(crate::state::LabFeature::Solana, true);
        let key = format!("{}{}", crate::state::VAULT_ACCOUNTS_PREFIX, summary.identity_key);
        assert!(svc.durable.set(
            &key,
            &json!({
                "accounts": [{
                    "index": summary.account_index,
                    "identityKey": summary.identity_key,
                    "holding": { "kind": "elsewhere", "seq": 4, "deviceId": "peer-device" }
                }]
            })
            .to_string(),
            false,
        ));

        let dest = solana_keypair_from_root(&SecretKeyBytes::from_hex(&"88".repeat(32)).unwrap()).unwrap();
        let rt = svc.engine.runtime_handle();
        let err_sol = rt
            .block_on(send_sol_async(std::sync::Arc::clone(&svc), &dest.address, 10_000))
            .unwrap_err();
        assert!(err_sol.contains("ACCOUNT_HELD_ELSEWHERE"), "got: {err_sol}");

        let err_spl = rt
            .block_on(send_spl_async(
                std::sync::Arc::clone(&svc),
                &dest.address,
                "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v",
                1_000,
                6,
                TOKEN_PROGRAM_ID,
            ))
            .unwrap_err();
        assert!(err_spl.contains("ACCOUNT_HELD_ELSEWHERE"), "got: {err_spl}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
