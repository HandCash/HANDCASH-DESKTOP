// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Multi-chain coin derivation, address encoding (Bech32, CashAddr, Base58Check, EIP-55),
//! recipient address validation, and display/parsing helpers with 1:1 parity to TypeScript:
//! - `src/wallet/coins/coinChains.ts`
//! - `src/wallet/ltc/litecoin.ts` + `src/wallet/ltc/ltcWallet.ts`
//! - `src/wallet/bch/bitcoincash.ts` + `src/wallet/bch/bchWallet.ts`
//! - `src/wallet/btc/bitcoin.ts` + `src/wallet/btc/btcWallet.ts`
//! - `src/wallet/doge/dogecoin.ts` + `src/wallet/doge/dogeWallet.ts`
//! - `src/wallet/arcUsdc/address.ts` + `src/wallet/arcUsdc/arcUsdWallet.ts`

use crate::machines::MarketCoin;
use handcash_primitives::encoding::{encode_hex, sha256};
use handcash_primitives::keys::{hash160, Counterparty, KeyDeriver, SecretKeyBytes};
use handcash_primitives::standard_hd::{
    derive_standard_secp256k1_key_from_account_root, derive_stealth_output, StandardCoin,
    StealthKeyPair, StealthMetaAddress, StealthOutput,
};

/// Map a [`MarketCoin`] to its standard BIP-44/84 / SLIP-0010 [`StandardCoin`] (None for BSV).
pub const fn standard_coin_for(coin: MarketCoin) -> Option<StandardCoin> {
    match coin {
        MarketCoin::Bsv => None,
        MarketCoin::Btc => Some(StandardCoin::Btc),
        MarketCoin::Ltc => Some(StandardCoin::Ltc),
        MarketCoin::Bch => Some(StandardCoin::Bch),
        MarketCoin::Doge => Some(StandardCoin::Doge),
        MarketCoin::ArcUsd => Some(StandardCoin::ArcUsd),
        MarketCoin::Sol => Some(StandardCoin::Sol),
    }
}

/// Legacy pre-migration BRC-42 protocol & key IDs — retained strictly for read-only
/// recovery and sweeping of existing balances created before the BIP-44/84 migration.
pub fn coin_derivation_spec(coin: MarketCoin) -> Option<((u8, &'static str), &'static str)> {
    match coin {
        MarketCoin::Bsv => None, // Account root P2PKH address
        MarketCoin::Ltc => Some(((2, "wltc reserve"), "1")),
        MarketCoin::Bch => Some(((2, "bch coin"), "1")),
        MarketCoin::Btc => Some(((2, "btc coin"), "1")),
        MarketCoin::Doge => Some(((2, "doge coin"), "1")),
        MarketCoin::ArcUsd => Some(((2, "arc usd"), "1")),
        MarketCoin::Sol => None, // Derived exclusively in crate::solana (Ed25519)
    }
}

/// Confirmation depth required before received coins become spendable (`COIN_INFO`).
pub const fn coin_confirmations(coin: MarketCoin) -> u32 {
    match coin {
        MarketCoin::Bsv | MarketCoin::ArcUsd | MarketCoin::Sol => 0,
        MarketCoin::Ltc | MarketCoin::Bch => 6,
        MarketCoin::Btc => 3,
        MarketCoin::Doge => 20,
    }
}

/// Human-readable payment ETA matching TS `NATIVE_BSV_ETA` / `*_PAYMENT_ETA`.
pub const fn coin_payment_eta(coin: MarketCoin) -> &'static str {
    match coin {
        MarketCoin::Bsv => "Instant",
        MarketCoin::ArcUsd => "Instant",
        MarketCoin::Sol => "Instant",
        MarketCoin::Ltc => "One Litecoin block, about 2.5 min",
        MarketCoin::Bch => "One Bitcoin Cash block, about 10 min",
        MarketCoin::Btc => "One Bitcoin block, about 10 min",
        MarketCoin::Doge => "One Dogecoin block, about 1 min",
    }
}

/// Short detail string for `NetworkPicker` / `ReceivePanel`.
pub fn coin_picker_detail(coin: MarketCoin) -> String {
    let confs = coin_confirmations(coin);
    if confs == 0 {
        "Instant".to_string()
    } else {
        format!("{confs} confirmations")
    }
}

/// Placeholder hint for send destination input (`COIN_INFO[chain].addressHint`).
pub const fn coin_address_hint(coin: MarketCoin) -> &'static str {
    match coin {
        MarketCoin::Bsv => "Friend, $handle, PeerPay, identity key, or 1… address",
        MarketCoin::Ltc => "ltc1… or L…",
        MarketCoin::Bch => "bitcoincash:q…",
        MarketCoin::Btc => "bc1… or 3…",
        MarketCoin::Doge => "D… or A…",
        MarketCoin::ArcUsd => "0x… Arc address",
        MarketCoin::Sol => "Solana address (base58)",
    }
}

/// Receive address subtitle (`ReceivePanel.tsx`).
pub const fn coin_receive_subtitle(coin: MarketCoin, peerpay_mode: bool) -> &'static str {
    match coin {
        MarketCoin::Bsv => {
            if peerpay_mode {
                "PeerPay link"
            } else {
                "BSV address"
            }
        }
        MarketCoin::Ltc => "LTC address · send only LTC",
        MarketCoin::Bch => "BCH address · send only BCH",
        MarketCoin::Btc => "BTC address · send only BTC",
        MarketCoin::Doge => "DOGE address · send only DOGE",
        MarketCoin::ArcUsd => "USDC on Arc · send only USDC",
        MarketCoin::Sol => "Solana address · receives SOL and SPL tokens",
    }
}

/// Derive the account's native private key for a non-BSV coin at `(change, index)` using
/// standard pre-2016 BIP-44/84 derivation (zero BRC-42), or the account root for BSV.
pub fn derive_coin_private_key_at(
    root: &SecretKeyBytes,
    coin: MarketCoin,
    change: u32,
    index: u32,
) -> Result<SecretKeyBytes, String> {
    match standard_coin_for(coin) {
        None => Ok(root.clone()),
        Some(StandardCoin::Sol) => {
            Err("Solana keys are derived via SLIP-0010 in crate::solana".to_string())
        }
        Some(std_coin) => derive_standard_secp256k1_key_from_account_root(root, std_coin, change, index)
            .map_err(|e| format!("{} BIP-44/84 key derivation failed: {e}", coin.code())),
    }
}

/// Derive the account's primary native private key for a non-BSV coin (`change = 0, index = 0`)
/// using standard BIP-44/84 (or account root for BSV).
pub fn derive_coin_private_key(
    root: &SecretKeyBytes,
    coin: MarketCoin,
) -> Result<SecretKeyBytes, String> {
    derive_coin_private_key_at(root, coin, 0, 0)
}

/// Read-only recovery/sweep helper: derive the legacy pre-migration BRC-42 private key
/// for a non-BSV coin so existing funds can always be watched and swept.
pub fn derive_legacy_brc42_coin_private_key(
    root: &SecretKeyBytes,
    coin: MarketCoin,
) -> Result<SecretKeyBytes, String> {
    let Some((protocol, key_id)) = coin_derivation_spec(coin) else {
        return Ok(root.clone());
    };
    let deriver = KeyDeriver::new(root.clone());
    deriver
        .derive_private_key(protocol, key_id, Counterparty::parse(Some("self"), true))
        .map_err(|e| format!("{} legacy BRC-42 key derivation failed: {e}", coin.code()))
}

/// Encode a compressed 33-byte secp256k1 pubkey as the native address for `coin`.
pub fn encode_coin_address_from_pubkey(
    pubkey_compressed: &[u8; 33],
    coin: MarketCoin,
    testnet: bool,
) -> Result<String, String> {
    match coin {
        MarketCoin::Bsv => {
            Ok(handcash_primitives::keys::p2pkh_address_from_pubkey(pubkey_compressed, testnet))
        }
        MarketCoin::Ltc => {
            let h = hash160(pubkey_compressed);
            encode_segwit_address("ltc", 0, &h)
                .ok_or_else(|| "LTC bech32 encode failed".to_string())
        }
        MarketCoin::Bch => {
            let h = hash160(pubkey_compressed);
            encode_cashaddr(CashAddrKind::P2pkh, &h)
                .ok_or_else(|| "BCH CashAddr encode failed".to_string())
        }
        MarketCoin::Btc => {
            let h = hash160(pubkey_compressed);
            encode_segwit_address("bc", 0, &h)
                .ok_or_else(|| "BTC bech32 encode failed".to_string())
        }
        MarketCoin::Doge => {
            let h = hash160(pubkey_compressed);
            Ok(base58check_encode(0x1e, &h))
        }
        MarketCoin::ArcUsd => {
            Err("Arc USDC requires uncompressed 65-byte secp256k1 pubkey".to_string())
        }
        MarketCoin::Sol => Err("Solana addresses are derived exclusively in crate::solana".to_string()),
    }
}

fn encode_coin_address_from_key(
    key: &SecretKeyBytes,
    coin: MarketCoin,
    testnet: bool,
) -> Result<String, String> {
    match coin {
        MarketCoin::ArcUsd => {
            let pub_uncompressed = key
                .public_key_uncompressed()
                .map_err(|e| format!("Arc USDC pubkey failed: {e}"))?;
            eth_address_from_uncompressed_pubkey(&pub_uncompressed)
        }
        MarketCoin::Sol => Err("Solana addresses are derived exclusively in crate::solana".to_string()),
        _ => {
            let pk = key
                .public_key_compressed()
                .map_err(|e| format!("{} pubkey failed: {e}", coin.code()))?;
            encode_coin_address_from_pubkey(&pk, coin, testnet)
        }
    }
}

/// Derive the account's native address at `(change, index)` using standard BIP-44/84
/// (`ltc1q…`, `bitcoincash:q…`, `bc1q…`, `D…`, `0x…`, `1…`).
pub fn derive_native_coin_address_at(
    root: &SecretKeyBytes,
    coin: MarketCoin,
    change: u32,
    index: u32,
    testnet: bool,
) -> Result<String, String> {
    let key = derive_coin_private_key_at(root, coin, change, index)?;
    encode_coin_address_from_key(&key, coin, testnet)
}

/// Derive the account's primary native deposit address for any supported [`MarketCoin`]
/// using standard BIP-44/84 (`change = 0, index = 0`).
pub fn derive_native_coin_address(
    root: &SecretKeyBytes,
    coin: MarketCoin,
    testnet: bool,
) -> Result<String, String> {
    derive_native_coin_address_at(root, coin, 0, 0, testnet)
}

/// Read-only recovery/sweep helper: derive the legacy pre-migration BRC-42 deposit address
/// for a non-BSV coin so pre-migration funds remain discoverable and spendable.
pub fn derive_legacy_brc42_coin_address(
    root: &SecretKeyBytes,
    coin: MarketCoin,
    testnet: bool,
) -> Result<String, String> {
    let key = derive_legacy_brc42_coin_private_key(root, coin)?;
    encode_coin_address_from_key(&key, coin, testnet)
}

/// Derive the account's 2013/2014 Ephemeral Stealth keypair `(scan, spend)` for a UTXO coin
/// (`BTC`, `LTC`, `BCH`, `DOGE`) from standard BIP-32 (zero BRC-42).
pub fn derive_coin_stealth_keys(
    root: &SecretKeyBytes,
    coin: MarketCoin,
) -> Result<StealthKeyPair, String> {
    let std_coin = standard_coin_for(coin)
        .ok_or_else(|| format!("{} does not use non-BSV stealth keys", coin.code()))?;
    StealthKeyPair::derive_from_account_root(root, std_coin)
        .map_err(|e| format!("{} stealth key derivation failed: {e}", coin.code()))
}

/// Sender side: derive a fresh unlinkable one-time native address and ephemeral pubkey `R`
/// for a receiver's published [`StealthMetaAddress`] on `BTC`, `LTC`, `BCH`, or `DOGE`.
pub fn derive_coin_stealth_address(
    meta: &StealthMetaAddress,
    coin: MarketCoin,
    testnet: bool,
) -> Result<(String, StealthOutput), String> {
    if !standard_coin_for(coin).is_some_and(StandardCoin::supports_stealth) {
        return Err(format!("{} does not support UTXO stealth addresses", coin.code()));
    }
    let out = derive_stealth_output(meta)
        .map_err(|e| format!("{} stealth output derivation failed: {e}", coin.code()))?;
    let addr = encode_coin_address_from_pubkey(&out.one_time_pub, coin, testnet)?;
    Ok((addr, out))
}

/// Receiver side: recover the spending key for an incoming ephemeral stealth payment.
pub fn recover_coin_stealth_key(
    root: &SecretKeyBytes,
    coin: MarketCoin,
    ephemeral_pub: &[u8; 33],
    expected_one_time_pub: Option<&[u8; 33]>,
) -> Result<SecretKeyBytes, String> {
    let kp = derive_coin_stealth_keys(root, coin)?;
    kp.recover_private_key(ephemeral_pub, expected_one_time_pub)
        .map_err(|e| format!("{} stealth recovery failed: {e}", coin.code()))
}

/// Validate a recipient address for a given coin, returning the normalized address.
/// Mirrors TS `ltcOutputScript`, `bchOutputScript`, `btcOutputScript`, `dogeOutputScript`,
/// `assertEthAddress`, and `isBsvAddress`.
pub fn validate_coin_address(coin: MarketCoin, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Address is required.".into());
    }
    match coin {
        MarketCoin::Bsv => {
            let (ver, data) = base58check_decode(trimmed)
                .ok_or_else(|| "Not a valid BSV address.".to_string())?;
            if ver == 0x00 && data.len() == 20 {
                Ok(trimmed.to_string())
            } else if ver == 0x6f && data.len() == 20 {
                Err("Testnet BSV address (0x6f) is not valid for mainnet transfers or swaps.".into())
            } else {
                Err("Not a valid BSV address.".into())
            }
        }
        MarketCoin::Ltc => {
            let lower = trimmed.to_ascii_lowercase();
            if lower.starts_with("ltc1") {
                let (ver, prog) = decode_segwit_address("ltc", trimmed)
                    .ok_or_else(|| "Not a valid ltc1 Litecoin address.".to_string())?;
                if ver == 0 && (prog.len() == 20 || prog.len() == 32) {
                    return Ok(lower);
                }
                if ver == 1 && prog.len() == 32 {
                    return Ok(lower);
                }
                return Err(format!("Unsupported Litecoin segwit version {ver}."));
            }
            let (ver, data) = base58check_decode(trimmed)
                .ok_or_else(|| "Not a valid Litecoin address.".to_string())?;
            if data.len() == 20 && matches!(ver, 0x30 | 0x32 | 0x05) {
                Ok(trimmed.to_string())
            } else {
                Err("Not a Litecoin mainnet address.".into())
            }
        }
        MarketCoin::Bch => {
            let (kind, hash) = decode_cashaddr(trimmed)
                .ok_or_else(|| "Not a valid Bitcoin Cash CashAddr address.".to_string())?;
            encode_cashaddr(kind, &hash)
                .ok_or_else(|| "Failed to normalize Bitcoin Cash address.".to_string())
        }
        MarketCoin::Btc => {
            if trimmed.starts_with('1') {
                return Err("A 1… address is also a BSV address; ask for a bc1 or 3… Bitcoin address.".into());
            }
            let lower = trimmed.to_ascii_lowercase();
            if lower.starts_with("bc1") {
                let (ver, prog) = decode_segwit_address("bc", trimmed)
                    .ok_or_else(|| "Not a valid bc1 Bitcoin address.".to_string())?;
                if ver == 0 && (prog.len() == 20 || prog.len() == 32) {
                    return Ok(lower);
                }
                if ver == 1 && prog.len() == 32 {
                    return Ok(lower);
                }
                return Err(format!("Unsupported Bitcoin segwit version {ver}."));
            }
            let (ver, data) = base58check_decode(trimmed)
                .ok_or_else(|| "Not a valid Bitcoin address.".to_string())?;
            if ver == 0x05 && data.len() == 20 {
                Ok(trimmed.to_string())
            } else {
                Err("Not a Bitcoin mainnet address (use bc1… or 3…).".into())
            }
        }
        MarketCoin::Doge => {
            let (ver, data) = base58check_decode(trimmed)
                .ok_or_else(|| "Not a valid Dogecoin address.".to_string())?;
            if data.len() == 20 && matches!(ver, 0x1e | 0x16) {
                Ok(trimmed.to_string())
            } else {
                Err("Not a Dogecoin mainnet address (use D… or A…).".into())
            }
        }
        MarketCoin::ArcUsd => to_eip55_checksum(trimmed),
        MarketCoin::Sol => {
            if crate::solana::is_solana_address(trimmed) {
                Ok(trimmed.to_string())
            } else {
                Err("Not a valid Solana address.".to_string())
            }
        }
    }
}

/// Normalize a numeric amount string with thousands-vs-decimal comma handling.
/// Rejects any characters other than ASCII digits, `.`, and `,`.
pub fn normalize_decimal_input(raw: &str) -> Option<String> {
    let cleaned = raw.trim();
    if cleaned.is_empty() {
        return None;
    }
    if !cleaned
        .bytes()
        .all(|b| b.is_ascii_digit() || b == b'.' || b == b',')
    {
        return None;
    }
    if cleaned.contains('.') && cleaned.contains(',') {
        let last_dot = cleaned.rfind('.');
        let last_comma = cleaned.rfind(',');
        if last_comma > last_dot {
            // e.g. "1.234,56" — dots are thousands separators, comma is decimal.
            Some(cleaned.replace('.', "").replace(',', "."))
        } else {
            // e.g. "1,234.56" — commas are thousands separators, dot is decimal.
            Some(cleaned.replace(',', ""))
        }
    } else if cleaned.contains(',') {
        let parts: Vec<&str> = cleaned.split(',').collect();
        let looks_like_grouping = parts.len() > 1
            && !parts[0].is_empty()
            && parts[1..]
                .iter()
                .all(|p| p.len() == 3 && p.bytes().all(|b| b.is_ascii_digit()));
        if looks_like_grouping {
            Some(cleaned.replace(',', ""))
        } else if parts.len() == 2 {
            Some(cleaned.replace(',', "."))
        } else {
            None
        }
    } else {
        Some(cleaned.to_string())
    }
}

/// Parse a human decimal amount string into base units for `coin` (8 dec for UTXO, 6 dec for USDC).
pub fn parse_coin_decimal(coin: MarketCoin, raw: &str) -> Option<u64> {
    let text = normalize_decimal_input(raw)?;
    let mut parts = text.split('.');
    let whole_str = parts.next()?;
    let frac_str = parts.next();
    if parts.next().is_some() {
        return None;
    }
    if whole_str.is_empty() && frac_str.map_or(true, str::is_empty) {
        return None;
    }
    if !whole_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let frac_s = frac_str.unwrap_or("");
    if !frac_s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let decimals = coin.decimals() as usize;
    if frac_s.len() > decimals {
        return None;
    }
    let scale = 10u128.pow(decimals as u32);
    let whole: u128 = if whole_str.is_empty() {
        0
    } else {
        whole_str.parse().ok()?
    };
    let mut frac_padded = String::with_capacity(decimals);
    for ch in frac_s.chars() {
        frac_padded.push(ch);
    }
    while frac_padded.len() < decimals {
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

/// Format base units of `coin` as a clean decimal string without trailing zeros.
pub fn format_coin_units(coin: MarketCoin, units: u128) -> String {
    let d = coin.decimals() as usize;
    let scale = 10u128.pow(d as u32);
    let whole = units / scale;
    let frac = units % scale;
    if frac == 0 {
        return whole.to_string();
    }
    let frac_str = format!("{frac:0width$}", width = d);
    let trimmed = frac_str.trim_end_matches('0');
    format!("{whole}.{trimmed}")
}

// ---------------------------------------------------------------------------
// Base58Check helpers
// ---------------------------------------------------------------------------

pub fn base58check_encode(version: u8, payload: &[u8]) -> String {
    let mut buf = Vec::with_capacity(1 + payload.len() + 4);
    buf.push(version);
    buf.extend_from_slice(payload);
    let cksum = sha256(&sha256(&buf));
    buf.extend_from_slice(&cksum[..4]);
    bs58::encode(buf).into_string()
}

pub fn base58check_decode(raw: &str) -> Option<(u8, Vec<u8>)> {
    let decoded = bs58::decode(raw.trim()).into_vec().ok()?;
    if decoded.len() < 5 {
        return None;
    }
    let (body, cksum) = decoded.split_at(decoded.len() - 4);
    let expected = sha256(&sha256(body));
    if &expected[..4] != cksum {
        return None;
    }
    Some((body[0], body[1..].to_vec()))
}

// ---------------------------------------------------------------------------
// Bech32 / Bech32m (BIP173 / BIP350)
// ---------------------------------------------------------------------------

const BECH32_CHARSET: &[u8] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";
const BECH32_CONST: u32 = 1;
const BECH32M_CONST: u32 = 0x2bc8_30a3;
const BECH32_GEN: [u32; 5] = [0x3b6a_57b2, 0x2650_8e6d, 0x1ea1_19fa, 0x3d42_33dd, 0x2a14_62b3];

fn bech32_polymod(values: &[u8]) -> u32 {
    let mut chk = 1u32;
    for &v in values {
        let top = chk >> 25;
        chk = ((chk & 0x01ff_ffff) << 5) ^ (v as u32);
        for (i, &g) in BECH32_GEN.iter().enumerate() {
            if (top >> i) & 1 != 0 {
                chk ^= g;
            }
        }
    }
    chk
}

fn bech32_hrp_expand(hrp: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(hrp.len() * 2 + 1);
    for b in hrp.bytes() {
        out.push(b >> 5);
    }
    out.push(0);
    for b in hrp.bytes() {
        out.push(b & 31);
    }
    out
}

fn convert_bits(data: &[u8], from: u32, to: u32, pad: bool) -> Option<Vec<u8>> {
    let mut acc = 0u32;
    let mut bits = 0u32;
    let mut out = Vec::new();
    let maxv = (1u32 << to) - 1;
    for &v in data {
        let val = v as u32;
        if (val >> from) != 0 {
            return None;
        }
        acc = (acc << from) | val;
        bits += from;
        while bits >= to {
            bits -= to;
            out.push(((acc >> bits) & maxv) as u8);
        }
    }
    if pad {
        if bits > 0 {
            out.push(((acc << (to - bits)) & maxv) as u8);
        }
    } else if bits >= from || ((acc << (to - bits)) & maxv) != 0 {
        return None;
    }
    Some(out)
}

pub fn encode_segwit_address(hrp: &str, version: u8, program: &[u8]) -> Option<String> {
    if version > 16 || program.len() < 2 || program.len() > 40 {
        return None;
    }
    let mut data = vec![version];
    data.extend(convert_bits(program, 8, 5, true)?);
    let mut values = bech32_hrp_expand(hrp);
    values.extend_from_slice(&data);
    values.extend_from_slice(&[0u8; 6]);
    let spec = if version == 0 {
        BECH32_CONST
    } else {
        BECH32M_CONST
    };
    let polymod = bech32_polymod(&values) ^ spec;
    let mut out = String::with_capacity(hrp.len() + 1 + data.len() + 6);
    out.push_str(hrp);
    out.push('1');
    for d in data {
        out.push(BECH32_CHARSET[d as usize] as char);
    }
    for i in 0..6 {
        let c = ((polymod >> (5 * (5 - i))) & 31) as usize;
        out.push(BECH32_CHARSET[c] as char);
    }
    Some(out)
}

pub fn decode_segwit_address(expected_hrp: &str, address: &str) -> Option<(u8, Vec<u8>)> {
    let s = address.trim();
    let has_lower = s.bytes().any(|b| b.is_ascii_lowercase());
    let has_upper = s.bytes().any(|b| b.is_ascii_uppercase());
    if has_lower && has_upper {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    let pos = lower.rfind('1')?;
    if pos < 1 || pos + 8 > lower.len() || lower.len() > 90 {
        return None;
    }
    let hrp = &lower[..pos];
    if hrp != expected_hrp {
        return None;
    }
    let mut data = Vec::with_capacity(lower.len() - pos - 1);
    for b in lower[pos + 1..].bytes() {
        let idx = BECH32_CHARSET.iter().position(|&c| c == b)?;
        data.push(idx as u8);
    }
    let mut values = bech32_hrp_expand(hrp);
    values.extend_from_slice(&data);
    let check = bech32_polymod(&values);
    let version = data[0];
    if version > 16 {
        return None;
    }
    let expected_spec = if version == 0 {
        BECH32_CONST
    } else {
        BECH32M_CONST
    };
    if check != expected_spec || data.len() <= 6 {
        return None;
    }
    let payload = &data[1..data.len() - 6];
    let prog = convert_bits(payload, 5, 8, false)?;
    if prog.len() < 2 || prog.len() > 40 {
        return None;
    }
    if version == 0 && prog.len() != 20 && prog.len() != 32 {
        return None;
    }
    Some((version, prog))
}

// ---------------------------------------------------------------------------
// Bitcoin Cash CashAddr
// ---------------------------------------------------------------------------

pub const BCH_PREFIX: &str = "bitcoincash";
const CASHADDR_GEN: [u64; 5] = [
    0x98f2_bc8e_61,
    0x79b7_6d99_e2,
    0xf33e_5fb3_c4,
    0xae2e_abe2_a8,
    0x1e4f_43e4_70,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CashAddrKind {
    P2pkh,
    P2sh,
}

fn cashaddr_polymod(values: &[u8]) -> u64 {
    let mut c = 1u64;
    for &d in values {
        let c0 = c >> 35;
        c = ((c & 0x07_ffff_ffff) << 5) ^ (d as u64);
        for (i, &g) in CASHADDR_GEN.iter().enumerate() {
            if (c0 >> i) & 1 != 0 {
                c ^= g;
            }
        }
    }
    c ^ 1
}

fn cashaddr_prefix_data(prefix: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(prefix.len() + 1);
    for b in prefix.bytes() {
        out.push(b & 0x1f);
    }
    out.push(0);
    out
}

pub fn encode_cashaddr(kind: CashAddrKind, hash: &[u8]) -> Option<String> {
    let size_code = match hash.len() {
        20 => 0u8,
        32 => 3u8,
        _ => return None,
    };
    let type_bits = match kind {
        CashAddrKind::P2pkh => 0u8,
        CashAddrKind::P2sh => 1u8,
    };
    let mut raw = Vec::with_capacity(1 + hash.len());
    raw.push((type_bits << 3) | size_code);
    raw.extend_from_slice(hash);
    let payload = convert_bits(&raw, 8, 5, true)?;
    let mut values = cashaddr_prefix_data(BCH_PREFIX);
    values.extend_from_slice(&payload);
    values.extend_from_slice(&[0u8; 8]);
    let mod_val = cashaddr_polymod(&values);
    let mut out = String::with_capacity(BCH_PREFIX.len() + 1 + payload.len() + 8);
    out.push_str(BCH_PREFIX);
    out.push(':');
    for d in payload {
        out.push(BECH32_CHARSET[d as usize] as char);
    }
    for i in 0..8 {
        let c = ((mod_val >> (5 * (7 - i))) & 31) as usize;
        out.push(BECH32_CHARSET[c] as char);
    }
    Some(out)
}

pub fn decode_cashaddr(address: &str) -> Option<(CashAddrKind, Vec<u8>)> {
    let text = address.trim();
    let has_lower = text.bytes().any(|b| b.is_ascii_lowercase());
    let has_upper = text.bytes().any(|b| b.is_ascii_uppercase());
    if has_lower && has_upper {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    let (prefix, body) = match lower.rfind(':') {
        Some(pos) => (&lower[..pos], &lower[pos + 1..]),
        None => (BCH_PREFIX, lower.as_str()),
    };
    if prefix != BCH_PREFIX || body.len() < 9 {
        return None;
    }
    let mut data = Vec::with_capacity(body.len());
    for b in body.bytes() {
        let idx = BECH32_CHARSET.iter().position(|&c| c == b)?;
        data.push(idx as u8);
    }
    let mut values = cashaddr_prefix_data(prefix);
    values.extend_from_slice(&data);
    if cashaddr_polymod(&values) != 0 {
        return None;
    }
    let payload = &data[..data.len() - 8];
    let decoded = convert_bits(payload, 5, 8, false)?;
    if decoded.is_empty() {
        return None;
    }
    let version = decoded[0];
    let kind = match (version >> 3) & 0x0f {
        0 | 2 => CashAddrKind::P2pkh,
        1 | 3 => CashAddrKind::P2sh,
        _ => return None,
    };
    let expected_len = match version & 0x07 {
        0 => 20,
        3 => 32,
        _ => return None,
    };
    let hash = decoded[1..].to_vec();
    if hash.len() != expected_len {
        return None;
    }
    Some((kind, hash))
}

// ---------------------------------------------------------------------------
// Pure-Rust Keccak-256 & EIP-55 Checksummed EVM Address (Arc USDC)
// ---------------------------------------------------------------------------

const KECCAK_RC: [u64; 24] = [
    0x0000_0000_0000_0001, 0x0000_0000_0000_8082,
    0x8000_0000_0000_808a, 0x8000_0000_8000_8000,
    0x0000_0000_0000_808b, 0x0000_0000_8000_0001,
    0x8000_0000_8000_8081, 0x8000_0000_0000_8009,
    0x0000_0000_0000_008a, 0x0000_0000_0000_0088,
    0x0000_0000_8000_8009, 0x0000_0000_8000_000a,
    0x0000_0000_8000_808b, 0x8000_0000_0000_008b,
    0x8000_0000_0000_8089, 0x8000_0000_0000_8003,
    0x8000_0000_0000_8002, 0x8000_0000_0000_0080,
    0x0000_0000_0000_800a, 0x8000_0000_8000_000a,
    0x8000_0000_8000_8081, 0x8000_0000_0000_8080,
    0x0000_0000_8000_0001, 0x8000_0000_8000_8008,
];

const KECCAK_RHO: [u32; 25] = [
    0, 1, 62, 28, 27, 36, 44, 6, 55, 20, 3, 10, 43, 25, 39, 41, 45, 15, 21, 8, 18, 2, 61, 56, 14,
];

fn keccak_f1600(st: &mut [u64; 25]) {
    for &rc in &KECCAK_RC {
        let mut c = [0u64; 5];
        for x in 0..5 {
            c[x] = st[x] ^ st[x + 5] ^ st[x + 10] ^ st[x + 15] ^ st[x + 20];
        }
        for x in 0..5 {
            let d = c[(x + 4) % 5] ^ c[(x + 1) % 5].rotate_left(1);
            for y in 0..5 {
                st[x + 5 * y] ^= d;
            }
        }
        let mut b = [0u64; 25];
        for x in 0..5 {
            for y in 0..5 {
                let idx = x + 5 * y;
                b[y + 5 * ((2 * x + 3 * y) % 5)] = st[idx].rotate_left(KECCAK_RHO[idx]);
            }
        }
        for x in 0..5 {
            for y in 0..5 {
                st[x + 5 * y] = b[x + 5 * y] ^ ((!b[((x + 1) % 5) + 5 * y]) & b[((x + 2) % 5) + 5 * y]);
            }
        }
        st[0] ^= rc;
    }
}

/// Standard Ethereum Keccak-256 (0x01 padding, NOT NIST SHA3-256).
pub fn keccak256(input: &[u8]) -> [u8; 32] {
    const RATE: usize = 136; // 1088 bits
    let mut st = [0u64; 25];
    let mut offset = 0;
    while offset + RATE <= input.len() {
        for i in 0..(RATE / 8) {
            let chunk = u64::from_le_bytes(std::array::from_fn(|j| input[offset + i * 8 + j]));
            st[i] ^= chunk;
        }
        keccak_f1600(&mut st);
        offset += RATE;
    }
    let mut block = [0u8; RATE];
    let rem = input.len() - offset;
    block[..rem].copy_from_slice(&input[offset..]);
    block[rem] ^= 0x01;
    block[RATE - 1] ^= 0x80;
    for i in 0..(RATE / 8) {
        let chunk = u64::from_le_bytes(std::array::from_fn(|j| block[i * 8 + j]));
        st[i] ^= chunk;
    }
    keccak_f1600(&mut st);
    let mut out = [0u8; 32];
    for i in 0..4 {
        out[i * 8..(i + 1) * 8].copy_from_slice(&st[i].to_le_bytes());
    }
    out
}

pub fn to_eip55_checksum(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let hex_body = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .ok_or_else(|| "Arc address must start with 0x.".to_string())?;
    if hex_body.len() != 40 || !hex_body.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Arc address must be 0x followed by 40 hex characters.".into());
    }
    let has_lower = hex_body.bytes().any(|b| matches!(b, b'a'..=b'f'));
    let has_upper = hex_body.bytes().any(|b| matches!(b, b'A'..=b'F'));
    let lower = hex_body.to_ascii_lowercase();
    let hash_hex = encode_hex(&keccak256(lower.as_bytes()));
    let mut out = String::with_capacity(42);
    out.push_str("0x");
    for (ch, hch) in lower.chars().zip(hash_hex.chars()) {
        let nibble = hch.to_digit(16).unwrap_or(0);
        if nibble >= 8 && ch.is_ascii_alphabetic() {
            out.push(ch.to_ascii_uppercase());
        } else {
            out.push(ch);
        }
    }
    if has_lower && has_upper && &out[2..] != hex_body {
        return Err("Invalid EIP-55 checksum for Arc address.".into());
    }
    Ok(out)
}

pub fn eth_address_from_uncompressed_pubkey(pubkey: &[u8; 65]) -> Result<String, String> {
    if pubkey[0] != 0x04 {
        return Err("Expected uncompressed secp256k1 public key (0x04 prefix).".into());
    }
    let hash = keccak256(&pubkey[1..]);
    let raw = format!("0x{}", encode_hex(&hash[12..]));
    to_eip55_checksum(&raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keccak256_matches_ethereum_golden_vectors() {
        assert_eq!(
            encode_hex(&keccak256(b"")),
            "c5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470"
        );
        assert_eq!(
            encode_hex(&keccak256(b"abc")),
            "4e03657aea45a94fc7d47ba826c8d667c0d1e6e33a64a036ec44f58fa12d6c45"
        );
        assert_eq!(
            to_eip55_checksum("0x5aaeb6053f3e94c9b9a09f33669435e7ef1beaed").unwrap(),
            "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed"
        );
    }

    #[test]
    fn derives_ts_parity_addresses_for_all_six_coins() {
        let root = SecretKeyBytes::from_hex(&"11".repeat(32)).unwrap();
        let bsv = derive_native_coin_address(&root, MarketCoin::Bsv, false).unwrap();
        let ltc = derive_native_coin_address(&root, MarketCoin::Ltc, false).unwrap();
        let bch = derive_native_coin_address(&root, MarketCoin::Bch, false).unwrap();
        let btc = derive_native_coin_address(&root, MarketCoin::Btc, false).unwrap();
        let doge = derive_native_coin_address(&root, MarketCoin::Doge, false).unwrap();
        let usdc = derive_native_coin_address(&root, MarketCoin::ArcUsd, false).unwrap();

        assert!(bsv.starts_with('1'));
        assert!(ltc.starts_with("ltc1q"));
        assert!(bch.starts_with("bitcoincash:q"));
        assert!(btc.starts_with("bc1q"));
        assert!(doge.starts_with('D'));
        assert!(usdc.starts_with("0x") && usdc.len() == 42);

        assert!(validate_coin_address(MarketCoin::Bsv, &bsv).is_ok());
        // HC-S24-03: mainnet-only validator must reject 0x6f testnet BSV addresses (e.g. Exolix deposit)
        let bsv_testnet = derive_native_coin_address(&root, MarketCoin::Bsv, true).unwrap();
        assert!(validate_coin_address(MarketCoin::Bsv, &bsv_testnet).is_err());
        assert!(validate_coin_address(MarketCoin::Ltc, &ltc).is_ok());
        assert!(validate_coin_address(MarketCoin::Bch, &bch).is_ok());
        assert!(validate_coin_address(MarketCoin::Bch, bch.strip_prefix("bitcoincash:").unwrap()).is_ok());
        assert!(validate_coin_address(MarketCoin::Btc, &btc).is_ok());
        // BTC must refuse 1... addresses because they collide with BSV
        assert!(validate_coin_address(MarketCoin::Btc, &bsv).is_err());
        // Standard BIP-44/84 derivation is distinct from legacy BRC-42 recovery addresses,
        // while legacy BRC-42 addresses remain valid for read-only sweeping.
        for coin in [
            MarketCoin::Btc,
            MarketCoin::Ltc,
            MarketCoin::Bch,
            MarketCoin::Doge,
            MarketCoin::ArcUsd,
        ] {
            let std_addr = derive_native_coin_address(&root, coin, false).unwrap();
            let legacy_addr = derive_legacy_brc42_coin_address(&root, coin, false).unwrap();
            assert_ne!(std_addr, legacy_addr);
            assert!(validate_coin_address(coin, &legacy_addr).is_ok());
            let next_addr = derive_native_coin_address_at(&root, coin, 0, 1, false).unwrap();
            assert_ne!(std_addr, next_addr);
            assert!(validate_coin_address(coin, &next_addr).is_ok());
        }

        // Ephemeral stealth addresses work on all 4 UTXO coins and recover spending keys
        for coin in [MarketCoin::Btc, MarketCoin::Ltc, MarketCoin::Bch, MarketCoin::Doge] {
            let kp = derive_coin_stealth_keys(&root, coin).unwrap();
            let meta = kp.meta_address().unwrap();
            let (addr, out) = derive_coin_stealth_address(&meta, coin, false).unwrap();
            assert!(validate_coin_address(coin, &addr).is_ok());
            let recovered = recover_coin_stealth_key(&root, coin, &out.ephemeral_pub, Some(&out.one_time_pub)).unwrap();
            assert_eq!(recovered.public_key_compressed().unwrap(), out.one_time_pub);
        }
    }

    #[test]
    fn parse_and_format_coin_decimals() {
        assert_eq!(parse_coin_decimal(MarketCoin::Bsv, "0.5"), Some(50_000_000));
        assert_eq!(parse_coin_decimal(MarketCoin::ArcUsd, "12.34"), Some(12_340_000));
        assert_eq!(parse_coin_decimal(MarketCoin::Ltc, "0"), None);
        assert_eq!(format_coin_units(MarketCoin::ArcUsd, 12_340_000), "12.34");
        assert_eq!(format_coin_units(MarketCoin::Btc, 100_000_000), "1");
    }

    #[test]
    fn rejects_short_bech32m_and_bad_eip55_checksum() {
        // #59: short bech32m address with no payload must return None, not panic.
        assert_eq!(decode_segwit_address("ltc", "ltc1pdtjxt"), None);
        // #40: valid mixed-case, all-lower, and all-upper pass; bad mixed-case fails.
        assert_eq!(
            to_eip55_checksum("0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed").unwrap(),
            "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed"
        );
        assert!(to_eip55_checksum("0x5aaeb6053f3e94c9b9a09f33669435e7ef1beaed").is_ok());
        assert!(to_eip55_checksum("0x5AAEB6053F3E94C9B9A09F33669435E7EF1BEAED").is_ok());
        assert!(to_eip55_checksum("0x5AAeb6053F3E94C9b9A09f33669435E7Ef1BeAed").is_err());
        assert!(to_eip55_checksum("0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAee").is_err());
    }

    #[test]
    fn normalize_decimal_input_handles_us_and_eu_separators() {
        assert_eq!(normalize_decimal_input("1,234.56").as_deref(), Some("1234.56"));
        assert_eq!(normalize_decimal_input("1.234,56").as_deref(), Some("1234.56"));
        assert_eq!(normalize_decimal_input("1.234.567,89").as_deref(), Some("1234567.89"));
        assert_eq!(normalize_decimal_input("1,234,567.89").as_deref(), Some("1234567.89"));
        assert_eq!(normalize_decimal_input("12,5").as_deref(), Some("12.5"));
        assert_eq!(normalize_decimal_input("-5"), None);
    }
}
