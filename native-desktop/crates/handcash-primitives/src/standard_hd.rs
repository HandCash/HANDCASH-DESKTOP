// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Standard pre-2016 multi-chain key derivation (BIP-32/44/84 + SLIP-0010 Ed25519)
//! and 2013/2014 Ephemeral Stealth Addresses (CryptoNote / Peter Todd Stealth)
//! for non-BSV chains (BTC, LTC, BCH, DOGE, Arc USDC, Solana).
//!
//! Design properties:
//! - Zero BRC-42, zero BRC-2 (`V2C * P2S`), and zero sender-master-key derivation.
//! - Standard BIP-39 -> BIP-32/44/84 & SLIP-0010 paths interoperable with mainstream
//!   wallets (Sparrow, Electrum, MetaMask, Phantom) for BRC-157 mnemonic vaults.
//! - Deterministic domain-separated fallback seeds for legacy raw-key (`Brc42`) vaults
//!   and per-account unlocked sessions.
//! - Ephemeral Stealth Addresses use a fresh random one-time secret `r` per payment
//!   (2013/2014 prior art) so `$handle` UTXO payments stay private and work offline
//!   without address reuse or on-chain `OP_RETURN` bloat.

use crate::encoding::{decode_hex, encode_hex, hkdf_sha256_32, sha256};
use crate::keys::{Bip32Node, KeyError, SecretKeyBytes, VaultMaster};
use bip39::{Language, Mnemonic};
use hmac::{Hmac, Mac};
use k256::elliptic_curve::ops::Reduce;
use k256::elliptic_curve::sec1::ToEncodedPoint;
use k256::elliptic_curve::Group;
use k256::{AffinePoint, EncodedPoint, ProjectivePoint, PublicKey, Scalar, U256};
use serde::{Deserialize, Serialize};
use sha2::Sha512;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

type HmacSha512 = Hmac<Sha512>;

const HARDENED_OFFSET: u32 = 0x8000_0000;
const LEGACY_VAULT_HD_SEED_DOMAIN: &[u8] = b"handcash-standard-hd-seed-v1";
const ACCOUNT_ROOT_HD_SEED_DOMAIN: &[u8] = b"handcash-standard-hd-account-seed-v1";
const SLIP0010_ED25519_KEY: &[u8] = b"ed25519 seed";
const STEALTH_TWEAK_DOMAIN: &[u8] = b"handcash-ephemeral-stealth-v1:";

/// Supported non-BSV coins derived with standard BIP-44/84 or SLIP-0010 paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StandardCoin {
    /// Bitcoin mainnet native SegWit (BIP-84 `m/84'/0'/account'/change/index`).
    Btc,
    /// Litecoin mainnet native SegWit (BIP-84 `m/84'/2'/account'/change/index`).
    Ltc,
    /// Bitcoin Cash CashAddr P2PKH (BIP-44 `m/44'/145'/account'/change/index`).
    Bch,
    /// Dogecoin mainnet P2PKH (BIP-44 `m/44'/3'/account'/change/index`).
    Doge,
    /// Circle Arc USDC / EVM (BIP-44 `m/44'/60'/account'/0/index`).
    ArcUsd,
    /// Solana Ed25519 (SLIP-0010 `m/44'/501'/account'/index'`).
    Sol,
}

impl StandardCoin {
    /// Standard BIP-43 purpose (`84` for native SegWit BTC/LTC, `44` for BCH/DOGE/EVM/Solana).
    pub const fn bip_purpose(self) -> u32 {
        match self {
            Self::Btc | Self::Ltc => 84,
            Self::Bch | Self::Doge | Self::ArcUsd | Self::Sol => 44,
        }
    }

    /// SLIP-0044 coin type index.
    pub const fn coin_type(self) -> u32 {
        match self {
            Self::Btc => 0,
            Self::Ltc => 2,
            Self::Doge => 3,
            Self::ArcUsd => 60,
            Self::Bch => 145,
            Self::Sol => 501,
        }
    }

    /// Canonical human-readable BIP-32/44/84/SLIP-0010 path string.
    pub fn derivation_path(self, account: u32, change: u32, index: u32) -> String {
        match self {
            Self::Sol => format!("m/44'/501'/{account}'/{index}'"),
            _ => format!(
                "m/{}'/{}'/{}'/{change}/{index}",
                self.bip_purpose(),
                self.coin_type(),
                account
            ),
        }
    }

    /// Whether this coin uses UTXO secp256k1 ephemeral stealth addresses.
    pub const fn supports_stealth(self) -> bool {
        matches!(self, Self::Btc | Self::Ltc | Self::Bch | Self::Doge)
    }
}

fn hmac_sha512(key: &[u8], data: &[u8]) -> [u8; 64] {
    let mut mac = <HmacSha512 as Mac>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().into()
}

/// Derive the 64-byte master seed for standard BIP-32/44/84 & SLIP-0010 derivation.
///
/// - For `VaultMaster::Brc157` (BIP-39 mnemonic vaults): returns the exact standard
///   BIP-39 64-byte seed (`mnemonic.to_seed("")`), matching Sparrow/Electrum/MetaMask/Phantom.
/// - For legacy `VaultMaster::Brc42` raw-key vaults: returns a domain-separated
///   `HMAC-SHA512("handcash-standard-hd-seed-v1", root_key_bytes)`.
pub fn standard_seed_from_vault_master(vault: &VaultMaster) -> Result<Zeroizing<[u8; 64]>, KeyError> {
    match vault {
        VaultMaster::Brc157 {
            key_hex,
            entropy_length,
        } => {
            let full = SecretKeyBytes::from_hex(key_hex)?;
            let cut = 32usize.saturating_sub(*entropy_length);
            let entropy = &full.as_bytes()[cut..];
            let mn = Mnemonic::from_entropy_in(Language::English, entropy)
                .map_err(|e| KeyError::InvalidMnemonic(e.to_string()))?;
            Ok(Zeroizing::new(mn.to_seed("")))
        }
        VaultMaster::Brc42 { key_hex } => {
            let root = SecretKeyBytes::from_hex(key_hex)?;
            Ok(Zeroizing::new(hmac_sha512(
                LEGACY_VAULT_HD_SEED_DOMAIN,
                root.as_bytes(),
            )))
        }
    }
}

/// Derive a deterministic 64-byte HD seed from an isolated per-account 32-byte root key.
/// Used when only the unlocked account root (not the vault mnemonic) is in scope.
pub fn standard_seed_from_account_root(account_root: &SecretKeyBytes) -> Zeroizing<[u8; 64]> {
    Zeroizing::new(hmac_sha512(
        ACCOUNT_ROOT_HD_SEED_DOMAIN,
        account_root.as_bytes(),
    ))
}

/// Derive a standard BIP-44/84 secp256k1 private key from a 64-byte master seed.
///
/// Paths:
/// - BTC: `m/84'/0'/account'/change/index`
/// - LTC: `m/84'/2'/account'/change/index`
/// - BCH: `m/44'/145'/account'/change/index`
/// - DOGE: `m/44'/3'/account'/change/index`
/// - Arc USDC (EVM): `m/44'/60'/account'/0/index`
pub fn derive_standard_secp256k1_key(
    seed: &[u8],
    coin: StandardCoin,
    account: u32,
    change: u32,
    index: u32,
) -> Result<SecretKeyBytes, KeyError> {
    if coin == StandardCoin::Sol {
        return Err(KeyError::InvalidPrivateKey(
            "Solana uses SLIP-0010 Ed25519; call derive_solana_ed25519_seed".into(),
        ));
    }
    if account >= HARDENED_OFFSET || change >= HARDENED_OFFSET || index >= HARDENED_OFFSET {
        return Err(KeyError::InvalidPrivateKey("BIP-32 index out of range".into()));
    }
    let effective_change = if coin == StandardCoin::ArcUsd { 0 } else { change };
    let master = Bip32Node::from_seed(seed)?;
    let node = master
        .derive_child(coin.bip_purpose() | HARDENED_OFFSET)?
        .derive_child(coin.coin_type() | HARDENED_OFFSET)?
        .derive_child(account | HARDENED_OFFSET)?
        .derive_child(effective_change)?
        .derive_child(index)?;
    node.private_key()
}

/// Derive a standard BIP-44/84 secp256k1 key directly from a [`VaultMaster`].
pub fn derive_standard_secp256k1_key_from_vault(
    vault: &VaultMaster,
    coin: StandardCoin,
    account: u32,
    change: u32,
    index: u32,
) -> Result<SecretKeyBytes, KeyError> {
    let seed = standard_seed_from_vault_master(vault)?;
    derive_standard_secp256k1_key(&*seed, coin, account, change, index)
}

/// Derive a standard BIP-44/84 secp256k1 key from an isolated per-account root key (`account = 0`).
pub fn derive_standard_secp256k1_key_from_account_root(
    account_root: &SecretKeyBytes,
    coin: StandardCoin,
    change: u32,
    index: u32,
) -> Result<SecretKeyBytes, KeyError> {
    let seed = standard_seed_from_account_root(account_root);
    derive_standard_secp256k1_key(&*seed, coin, 0, change, index)
}

// ─── SLIP-0010 Ed25519 Hierarchical Derivation (Solana `m/44'/501'/acct'/i'`) ───

/// SLIP-0010 Ed25519 HD node (hardened-only per SLIP-0010 specification).
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct Slip0010Node {
    key: [u8; 32],
    chain_code: [u8; 32],
}

impl Slip0010Node {
    /// Master node: `HMAC-SHA512("ed25519 seed", seed)`.
    pub fn from_seed(seed: &[u8]) -> Self {
        let out = hmac_sha512(SLIP0010_ED25519_KEY, seed);
        let mut key = [0u8; 32];
        let mut chain_code = [0u8; 32];
        key.copy_from_slice(&out[0..32]);
        chain_code.copy_from_slice(&out[32..64]);
        Self { key, chain_code }
    }

    /// Derive a hardened child node (`raw_index < 2^31`; hardened bit is set automatically).
    pub fn derive_hardened_child(&self, raw_index: u32) -> Result<Self, KeyError> {
        if raw_index >= HARDENED_OFFSET {
            return Err(KeyError::InvalidPrivateKey(format!(
                "SLIP-0010 child index out of range: {raw_index}"
            )));
        }
        let idx = raw_index | HARDENED_OFFSET;
        let mut data = Zeroizing::new([0u8; 37]);
        data[0] = 0x00;
        data[1..33].copy_from_slice(&self.key);
        data[33..37].copy_from_slice(&idx.to_be_bytes());
        let out = hmac_sha512(&self.chain_code, &*data);
        let mut key = [0u8; 32];
        let mut chain_code = [0u8; 32];
        key.copy_from_slice(&out[0..32]);
        chain_code.copy_from_slice(&out[32..64]);
        Ok(Self { key, chain_code })
    }

    /// Derive an arbitrary hardened-only SLIP-0010 path (e.g. `m/44'/501'/0'/0'`).
    pub fn derive_path(&self, path: &str) -> Result<Self, KeyError> {
        let trimmed = path.trim();
        if trimmed.is_empty() || trimmed == "m" || trimmed == "M" {
            return Ok(self.clone());
        }
        let mut node = self.clone();
        for seg in trimmed.split('/') {
            if seg.is_empty() || seg == "m" || seg == "M" {
                continue;
            }
            let num_str = seg
                .strip_suffix(39u8 as char)
                .or_else(|| seg.strip_suffix('h'))
                .or_else(|| seg.strip_suffix('H'))
                .ok_or_else(|| {
                    KeyError::InvalidPrivateKey(format!(
                        "SLIP-0010 Ed25519 requires hardened path segments (got '{seg}')"
                    ))
                })?;
            let raw: u32 = num_str.parse().map_err(|_| {
                KeyError::InvalidPrivateKey(format!("invalid SLIP-0010 path segment '{seg}'"))
            })?;
            node = node.derive_hardened_child(raw)?;
        }
        Ok(node)
    }

    /// 32-byte Ed25519 private seed.
    pub fn private_seed(&self) -> Zeroizing<[u8; 32]> {
        Zeroizing::new(self.key)
    }

    /// 32-byte SLIP-0010 chain code.
    pub fn chain_code(&self) -> &[u8; 32] {
        &self.chain_code
    }
}

/// Derive a standard Solana Ed25519 32-byte seed at `m/44'/501'/account'/index'` (SLIP-0010).
pub fn derive_solana_ed25519_seed(
    seed: &[u8],
    account: u32,
    index: u32,
) -> Result<Zeroizing<[u8; 32]>, KeyError> {
    let master = Slip0010Node::from_seed(seed);
    let node = master
        .derive_hardened_child(44)?
        .derive_hardened_child(501)?
        .derive_hardened_child(account)?
        .derive_hardened_child(index)?;
    Ok(node.private_seed())
}

/// Derive a standard Solana Ed25519 seed directly from a [`VaultMaster`].
pub fn derive_solana_ed25519_seed_from_vault(
    vault: &VaultMaster,
    account: u32,
    index: u32,
) -> Result<Zeroizing<[u8; 32]>, KeyError> {
    let seed = standard_seed_from_vault_master(vault)?;
    derive_solana_ed25519_seed(&*seed, account, index)
}

/// Derive a standard Solana Ed25519 seed from an isolated per-account root key (`account = 0`).
pub fn derive_solana_ed25519_seed_from_account_root(
    account_root: &SecretKeyBytes,
    index: u32,
) -> Result<Zeroizing<[u8; 32]>, KeyError> {
    let seed = standard_seed_from_account_root(account_root);
    derive_solana_ed25519_seed(&*seed, 0, index)
}

// ─── 2013/2014 Ephemeral Stealth Addresses (CryptoNote / Peter Todd Stealth) ──

/// Public scan + spend keypair published by a receiver for offline private UTXO payments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StealthMetaAddress {
    /// Compressed 33-byte secp256k1 scan public key `S = s * G`.
    pub scan_pub_hex: String,
    /// Compressed 33-byte secp256k1 spend public key `B = b * G`.
    pub spend_pub_hex: String,
}

impl StealthMetaAddress {
    pub fn from_bytes(scan_pub: [u8; 33], spend_pub: [u8; 33]) -> Result<Self, KeyError> {
        parse_compressed_point(&scan_pub)?;
        parse_compressed_point(&spend_pub)?;
        Ok(Self {
            scan_pub_hex: encode_hex(&scan_pub),
            spend_pub_hex: encode_hex(&spend_pub),
        })
    }

    pub fn scan_pub_bytes(&self) -> Result<[u8; 33], KeyError> {
        parse_compressed_hex(&self.scan_pub_hex)
    }

    pub fn spend_pub_bytes(&self) -> Result<[u8; 33], KeyError> {
        parse_compressed_hex(&self.spend_pub_hex)
    }
}

/// Receiver's private scan + spend keys, derived from standard BIP-32 (`.../account'/2'/0'` and `.../2'/1'`).
#[derive(Clone, zeroize::Zeroize, zeroize::ZeroizeOnDrop)]
pub struct StealthKeyPair {
    pub scan_priv: SecretKeyBytes,
    pub spend_priv: SecretKeyBytes,
}

impl std::fmt::Debug for StealthKeyPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StealthKeyPair")
            .field("scan_priv", &"[REDACTED]")
            .field("spend_priv", &"[REDACTED]")
            .finish()
    }
}

/// Sender output for a single private UTXO payment: lock funds to `one_time_pub`,
/// and transmit `ephemeral_pub` inside the encrypted payment notice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StealthOutput {
    /// Fresh one-time compressed 33-byte pubkey `P = B + H(r * S) * G`.
    pub one_time_pub: [u8; 33],
    /// Ephemeral compressed 33-byte pubkey `R = r * G` (random per payment).
    pub ephemeral_pub: [u8; 33],
}

impl StealthOutput {
    pub fn one_time_pub_hex(&self) -> String {
        encode_hex(&self.one_time_pub)
    }

    pub fn ephemeral_pub_hex(&self) -> String {
        encode_hex(&self.ephemeral_pub)
    }
}

fn parse_compressed_point(bytes: &[u8]) -> Result<ProjectivePoint, KeyError> {
    if bytes.len() != 33 {
        return Err(KeyError::InvalidPublicKey(format!(
            "expected 33-byte compressed pubkey, got {}",
            bytes.len()
        )));
    }
    let ep = EncodedPoint::from_bytes(bytes)
        .map_err(|e| KeyError::InvalidPublicKey(e.to_string()))?;
    let pk = PublicKey::from_sec1_bytes(ep.as_bytes())
        .map_err(|e| KeyError::InvalidPublicKey(e.to_string()))?;
    Ok(pk.to_projective())
}

fn parse_compressed_hex(hex_str: &str) -> Result<[u8; 33], KeyError> {
    let raw = decode_hex(hex_str.trim())
        .map_err(|e| KeyError::InvalidPublicKey(e.to_string()))?;
    let arr: [u8; 33] = raw
        .try_into()
        .map_err(|_| KeyError::InvalidPublicKey("expected 33-byte compressed pubkey".into()))?;
    parse_compressed_point(&arr)?;
    Ok(arr)
}

fn compress_point(pt: &ProjectivePoint) -> Result<[u8; 33], KeyError> {
    if bool::from(pt.is_identity()) {
        return Err(KeyError::CryptoFailed("point at infinity".into()));
    }
    let affine = AffinePoint::from(*pt);
    let encoded = affine.to_encoded_point(true);
    let mut out = [0u8; 33];
    out.copy_from_slice(encoded.as_bytes());
    Ok(out)
}

fn stealth_tweak_scalar(shared_compressed: &[u8; 33]) -> Result<Scalar, KeyError> {
    let mut preimage = Zeroizing::new(Vec::with_capacity(STEALTH_TWEAK_DOMAIN.len() + 33));
    preimage.extend_from_slice(STEALTH_TWEAK_DOMAIN);
    preimage.extend_from_slice(shared_compressed);
    let digest = Zeroizing::new(sha256(&preimage));
    let s = <Scalar as Reduce<U256>>::reduce(U256::from_be_slice(&*digest));
    if bool::from(s.is_zero()) {
        return Err(KeyError::CryptoFailed("stealth tweak reduced to zero".into()));
    }
    Ok(s)
}

impl StealthKeyPair {
    /// Derive scan & spend keys from a 64-byte BIP-32 seed under `m/purpose'/coin'/account'/2'/0'` and `.../2'/1'`.
    pub fn derive(seed: &[u8], coin: StandardCoin, account: u32) -> Result<Self, KeyError> {
        if !coin.supports_stealth() {
            return Err(KeyError::InvalidPrivateKey(format!(
                "{coin:?} does not use secp256k1 UTXO stealth addresses"
            )));
        }
        if account >= HARDENED_OFFSET {
            return Err(KeyError::InvalidPrivateKey("BIP-32 account out of range".into()));
        }
        let master = Bip32Node::from_seed(seed)?;
        let branch = master
            .derive_child(coin.bip_purpose() | HARDENED_OFFSET)?
            .derive_child(coin.coin_type() | HARDENED_OFFSET)?
            .derive_child(account | HARDENED_OFFSET)?
            .derive_child(2 | HARDENED_OFFSET)?;
        let scan_priv = branch.derive_child(HARDENED_OFFSET)?.private_key()?;
        let spend_priv = branch.derive_child(1 | HARDENED_OFFSET)?.private_key()?;
        Ok(Self {
            scan_priv,
            spend_priv,
        })
    }

    /// Derive stealth keys directly from a [`VaultMaster`].
    pub fn derive_from_vault(
        vault: &VaultMaster,
        coin: StandardCoin,
        account: u32,
    ) -> Result<Self, KeyError> {
        let seed = standard_seed_from_vault_master(vault)?;
        Self::derive(&*seed, coin, account)
    }

    /// Derive stealth keys from an isolated per-account root key (`account = 0`).
    pub fn derive_from_account_root(
        account_root: &SecretKeyBytes,
        coin: StandardCoin,
    ) -> Result<Self, KeyError> {
        let seed = standard_seed_from_account_root(account_root);
        Self::derive(&*seed, coin, 0)
    }

    /// Public `(scan_pub, spend_pub)` meta-address safe to advertise on a `$handle`.
    pub fn meta_address(&self) -> Result<StealthMetaAddress, KeyError> {
        StealthMetaAddress::from_bytes(
            self.scan_priv.public_key_compressed()?,
            self.spend_priv.public_key_compressed()?,
        )
    }

    /// Recover the one-time spending private key `p = (b + H(s * R)) mod n` from a sender's
    /// ephemeral pubkey `R`. When `expected_one_time_pub` is supplied, fails closed unless
    /// `p * G == expected_one_time_pub`.
    pub fn recover_private_key(
        &self,
        ephemeral_pub: &[u8; 33],
        expected_one_time_pub: Option<&[u8; 33]>,
    ) -> Result<SecretKeyBytes, KeyError> {
        let r_pt = parse_compressed_point(ephemeral_pub)?;
        let s_scalar = self.scan_priv.scalar()?;
        let shared = compress_point(&(r_pt * s_scalar))?;
        let tweak = stealth_tweak_scalar(&shared)?;
        let spend_scalar = self.spend_priv.scalar()?;
        let one_time_scalar = spend_scalar + tweak;
        if bool::from(one_time_scalar.is_zero()) {
            return Err(KeyError::CryptoFailed("recovered zero stealth spending scalar".into()));
        }
        let mut priv_bytes = Zeroizing::new([0u8; 32]);
        priv_bytes.copy_from_slice(&one_time_scalar.to_bytes());
        let priv_key = SecretKeyBytes::from_bytes(*priv_bytes)?;
        if let Some(expected) = expected_one_time_pub {
            let actual = priv_key.public_key_compressed()?;
            if &actual != expected {
                return Err(KeyError::InvalidPublicKey(
                    "recovered stealth key does not match expected one-time pubkey".into(),
                ));
            }
        }
        Ok(priv_key)
    }
}

/// Derive a fresh one-time UTXO pubkey for `meta` using a newly generated random ephemeral secret `r`.
pub fn derive_stealth_output(meta: &StealthMetaAddress) -> Result<StealthOutput, KeyError> {
    let ephemeral = SecretKeyBytes::random();
    derive_stealth_output_with_ephemeral(meta, &ephemeral)
}

/// Deterministic helper: derive a stealth output from a caller-supplied ephemeral secret `r`.
pub fn derive_stealth_output_with_ephemeral(
    meta: &StealthMetaAddress,
    ephemeral_secret: &SecretKeyBytes,
) -> Result<StealthOutput, KeyError> {
    let scan_pt = parse_compressed_point(&meta.scan_pub_bytes()?)?;
    let spend_pt = parse_compressed_point(&meta.spend_pub_bytes()?)?;
    let r_scalar = ephemeral_secret.scalar()?;
    let ephemeral_pub = ephemeral_secret.public_key_compressed()?;
    let shared = compress_point(&(scan_pt * r_scalar))?;
    let tweak = stealth_tweak_scalar(&shared)?;
    let one_time_pub = compress_point(&(spend_pt + ProjectivePoint::GENERATOR * tweak))?;
    Ok(StealthOutput {
        one_time_pub,
        ephemeral_pub,
    })
}

fn dh_stealth_tweak_scalar(
    shared_compressed: &[u8; 33],
    salt: &[u8],
    info: &[u8],
) -> Result<Scalar, KeyError> {
    let mut attempt: u8 = 0;
    loop {
        let mut full_info = Vec::with_capacity(info.len() + 1);
        full_info.extend_from_slice(info);
        if attempt > 0 {
            full_info.push(attempt);
        }
        let digest = Zeroizing::new(hkdf_sha256_32(
            if salt.is_empty() { None } else { Some(salt) },
            shared_compressed,
            &full_info,
        ));
        let s = <Scalar as Reduce<U256>>::reduce(U256::from_be_slice(&*digest));
        if !bool::from(s.is_zero()) {
            return Ok(s);
        }
        attempt = attempt
            .checked_add(1)
            .ok_or_else(|| KeyError::CryptoFailed("DH stealth tweak reduced to zero".into()))?;
    }
}

/// Derive a counterparty-bound stealth private key `(self_sk + HKDF(ECDH(self_sk, peer_pub))) mod n`
/// using standard single-DH secp256k1 ECDH + RFC 5869 HKDF-SHA-256 (zero BRC-42).
pub fn derive_dh_stealth_private_key(
    self_sk: &SecretKeyBytes,
    peer_pub_hex: &str,
    salt: &[u8],
    info: &[u8],
) -> Result<SecretKeyBytes, KeyError> {
    let peer_bytes = parse_compressed_hex(peer_pub_hex)?;
    let peer_pt = parse_compressed_point(&peer_bytes)?;
    let self_scalar = self_sk.scalar()?;
    let shared = compress_point(&(peer_pt * self_scalar))?;
    let tweak = dh_stealth_tweak_scalar(&shared, salt, info)?;
    let child_scalar = self_scalar + tweak;
    if bool::from(child_scalar.is_zero()) {
        return Err(KeyError::CryptoFailed("derived zero DH stealth scalar".into()));
    }
    let mut priv_bytes = Zeroizing::new([0u8; 32]);
    priv_bytes.copy_from_slice(&child_scalar.to_bytes());
    SecretKeyBytes::from_bytes(*priv_bytes)
}

/// Derive a peer's matching stealth public key `peer_pub + HKDF(ECDH(self_sk, peer_pub)) * G`
/// using standard single-DH secp256k1 ECDH + RFC 5869 HKDF-SHA-256 (zero BRC-42).
pub fn derive_dh_stealth_public_key(
    self_sk: &SecretKeyBytes,
    peer_pub_hex: &str,
    salt: &[u8],
    info: &[u8],
) -> Result<[u8; 33], KeyError> {
    let peer_bytes = parse_compressed_hex(peer_pub_hex)?;
    let peer_pt = parse_compressed_point(&peer_bytes)?;
    let self_scalar = self_sk.scalar()?;
    let shared = compress_point(&(peer_pt * self_scalar))?;
    let tweak = dh_stealth_tweak_scalar(&shared, salt, info)?;
    compress_point(&(peer_pt + ProjectivePoint::GENERATOR * tweak))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::MnemonicScheme;

    // Official SLIP-0010 Ed25519 Test Vector 1 (satoshilabs/slips slip-0010.md)
    #[test]
    fn slip0010_ed25519_matches_official_test_vector_1() {
        let seed = decode_hex("000102030405060708090a0b0c0d0e0f").unwrap();
        let m = Slip0010Node::from_seed(&seed);
        assert_eq!(
            encode_hex(&*m.private_seed()),
            "2b4be7f19ee27bbf30c667b642d5f4aa69fd169872f8fc3059c08ebae2eb19e7"
        );
        assert_eq!(
            encode_hex(m.chain_code()),
            "90046a93de5380a72b5e45010748567d5ea02bbf6522f979e05c0d8d8ca9fffb"
        );

        let m_0h = m.derive_path("m/0'").unwrap();
        assert_eq!(
            encode_hex(&*m_0h.private_seed()),
            "68e0fe46dfb67e368c75379acec591dad19df3cde26e63b93a8e704f1dade7a3"
        );
        assert_eq!(
            encode_hex(m_0h.chain_code()),
            "8b59aa11380b624e81507a27fedda59fea6d0b779a778918a2fd3590e16e9c69"
        );

        let m_0h_1h_2h = m.derive_path("m/0'/1'/2'").unwrap();
        assert_eq!(
            encode_hex(&*m_0h_1h_2h.private_seed()),
            "92a5b23c0b8a99e37d07df3fb9966917f5d06e02ddbd909c7e184371463e9fc9"
        );
        assert_eq!(
            encode_hex(m_0h_1h_2h.chain_code()),
            "2e69929e00b5ab250f49c3fb1c12f252de4fed2c1db88387094a0f8c4c9ccd6c"
        );
    }

    #[test]
    fn slip0010_rejects_non_hardened_segments() {
        let seed = decode_hex("000102030405060708090a0b0c0d0e0f").unwrap();
        let m = Slip0010Node::from_seed(&seed);
        assert!(m.derive_path("m/44'/501'/0/0'").is_err());
    }

    // Official BIP-84 Test Vector (`abandon ... about`, empty passphrase)
    #[test]
    fn bip84_btc_matches_official_vector() {
        let phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let seed = crate::keys::mnemonic_to_seed(phrase, "").unwrap();
        let k0 = derive_standard_secp256k1_key(&*seed, StandardCoin::Btc, 0, 0, 0).unwrap();
        let k1 = derive_standard_secp256k1_key(&*seed, StandardCoin::Btc, 0, 0, 1).unwrap();
        let c0 = derive_standard_secp256k1_key(&*seed, StandardCoin::Btc, 0, 1, 0).unwrap();
        // Official BIP-84 pubkey for m/84'/0'/0'/0/0 -> bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu
        assert_eq!(
            k0.public_key_hex().unwrap(),
            "0330d54fd0dd420a6e5f8d3624f5f3482cae350f79d5f0753bf5beef9c2d91af3c"
        );
        // m/84'/0'/0'/0/1 -> bc1qnjg0jd8228aq7egyzacy8cys32f9kx0xx052e4
        assert_eq!(
            k1.public_key_hex().unwrap(),
            "03e775fd51f0dfb8cd865d9ff1cca2a158cf651fe997fdc9fee9c1d3b5e995ea77"
        );
        // m/84'/0'/0'/1/0 -> bc1q8c6fshw2dlwun7ekn9qwf37cu2rn755upcp6el
        assert_eq!(
            c0.public_key_hex().unwrap(),
            "03025324888e429ab8e3dbaf1f7802648b9cd01e9b418485c5fa4c1b9b5700e1a6"
        );

        // Also verify VaultMaster::Brc157 roundtrip matches mnemonic_to_seed directly
        let non_zero_phrase = "legal winner thank year wave sausage worth useful legal winner thank yellow";
        let vault = VaultMaster::from_mnemonic(non_zero_phrase, "", MnemonicScheme::Brc157).unwrap();
        let direct_seed = crate::keys::mnemonic_to_seed(non_zero_phrase, "").unwrap();
        assert_eq!(
            derive_standard_secp256k1_key_from_vault(&vault, StandardCoin::Btc, 0, 0, 0).unwrap().to_hex(),
            derive_standard_secp256k1_key(&*direct_seed, StandardCoin::Btc, 0, 0, 0).unwrap().to_hex()
        );
        assert_eq!(
            derive_solana_ed25519_seed_from_vault(&vault, 0, 0).unwrap().as_slice(),
            derive_solana_ed25519_seed(&*direct_seed, 0, 0).unwrap().as_slice()
        );
    }

    #[test]
    fn all_standard_coins_derive_distinct_keys_and_arc_ignores_change() {
        let root = SecretKeyBytes::from_hex(&"22".repeat(32)).unwrap();
        let btc = derive_standard_secp256k1_key_from_account_root(&root, StandardCoin::Btc, 0, 0).unwrap();
        let ltc = derive_standard_secp256k1_key_from_account_root(&root, StandardCoin::Ltc, 0, 0).unwrap();
        let bch = derive_standard_secp256k1_key_from_account_root(&root, StandardCoin::Bch, 0, 0).unwrap();
        let doge = derive_standard_secp256k1_key_from_account_root(&root, StandardCoin::Doge, 0, 0).unwrap();
        let arc0 = derive_standard_secp256k1_key_from_account_root(&root, StandardCoin::ArcUsd, 0, 0).unwrap();
        let arc1 = derive_standard_secp256k1_key_from_account_root(&root, StandardCoin::ArcUsd, 1, 0).unwrap();
        let sol = derive_solana_ed25519_seed_from_account_root(&root, 0).unwrap();

        assert_ne!(btc.to_hex(), ltc.to_hex());
        assert_ne!(btc.to_hex(), bch.to_hex());
        assert_ne!(btc.to_hex(), doge.to_hex());
        assert_ne!(btc.to_hex(), arc0.to_hex());
        assert_eq!(arc0.to_hex(), arc1.to_hex()); // EVM uses change=0
        assert_ne!(&*sol, btc.as_bytes());
    }

    #[test]
    fn ephemeral_stealth_roundtrips_and_fails_closed_on_wrong_key_or_tamper() {
        let receiver_root = SecretKeyBytes::from_hex(&"33".repeat(32)).unwrap();
        let other_root = SecretKeyBytes::from_hex(&"44".repeat(32)).unwrap();
        let receiver = StealthKeyPair::derive_from_account_root(&receiver_root, StandardCoin::Ltc).unwrap();
        let other = StealthKeyPair::derive_from_account_root(&other_root, StandardCoin::Ltc).unwrap();
        let meta = receiver.meta_address().unwrap();

        let out1 = derive_stealth_output(&meta).unwrap();
        let out2 = derive_stealth_output(&meta).unwrap();
        // Fresh random ephemeral key -> unlinkable one-time outputs
        assert_ne!(out1.one_time_pub, out2.one_time_pub);
        assert_ne!(out1.ephemeral_pub, out2.ephemeral_pub);

        // Receiver recovers exact spending key matching one_time_pub
        let recovered = receiver
            .recover_private_key(&out1.ephemeral_pub, Some(&out1.one_time_pub))
            .unwrap();
        assert_eq!(recovered.public_key_compressed().unwrap(), out1.one_time_pub);

        // Wrong receiver fails closed
        assert!(other
            .recover_private_key(&out1.ephemeral_pub, Some(&out1.one_time_pub))
            .is_err());

        // Mismatched expected one-time pub fails closed
        assert!(receiver
            .recover_private_key(&out1.ephemeral_pub, Some(&out2.one_time_pub))
            .is_err());
    }

    #[test]
    fn dh_stealth_key_derivation_matches_between_maker_and_taker() {
        let maker_sk = SecretKeyBytes::from_hex(&"55".repeat(32)).unwrap();
        let taker_sk = SecretKeyBytes::from_hex(&"66".repeat(32)).unwrap();
        let maker_pub = maker_sk.public_key_hex().unwrap();
        let taker_pub = taker_sk.public_key_hex().unwrap();
        let salt = b"0123456789abcdef0123456789abcdef";
        let info = b"handcash-swap-settle-maker-v2";

        let derived_sk = derive_dh_stealth_private_key(&maker_sk, &taker_pub, salt, info).unwrap();
        let derived_pub = derive_dh_stealth_public_key(&taker_sk, &maker_pub, salt, info).unwrap();
        assert_eq!(derived_sk.public_key_compressed().unwrap(), derived_pub);

        let derived_pub_other_salt = derive_dh_stealth_public_key(&taker_sk, &maker_pub, b"other", info).unwrap();
        assert_ne!(derived_pub, derived_pub_other_salt);
    }
}
