// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! BRC-263: Wallet Version Strings with Capability Flags.
//!
//! Format: `[vendor]-[major].[minor].[patch]` or `[vendor]-[major].[minor].[patch]~[flags]`
//! within BRC-100's 7..=30 UTF-8 byte bound.

use std::collections::BTreeSet;
use std::fmt;

pub const BRC263_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
pub const BRC263_MIN_BYTES: usize = 7;
pub const BRC263_MAX_BYTES: usize = 30;
pub const BRC263_MAX_VENDOR_BYTES: usize = 12;
pub const BRC263_MIN_SEMVER_BYTES: usize = 5;
pub const BRC263_MAX_SEMVER_BYTES: usize = 8;
pub const BRC263_REGISTRY_LIMIT: u8 = 48;

/// BRC-263 Section 5 registered capability flag indexes.
pub mod flags {
    /// Flag 0: BRC-207 1Color wallet module, capability revision 4 (`brc207-color=4`).
    pub const BRC207_COLOR_V4: u8 = 0;
    /// Flag 1: BRC-207 Default attested admission profile, all four trust modes, revision 1.
    pub const BRC207_COLOR_ATTESTED_V1: u8 = 1;
    /// Flag 2: BRC-175 Offline bundle acceptance, revision 2 (`brc175-offline=2`).
    pub const BRC175_OFFLINE_V2: u8 = 2;
    /// Flag 3: BRC-177 `noSend` expiry, batches and `never`, revision 2 (`brc177-nosend=2`).
    pub const BRC177_NOSEND_V2: u8 = 3;

    /// Currently assigned flag indexes in the BRC-263 registry.
    pub const ASSIGNED: &[u8] = &[
        BRC207_COLOR_V4,
        BRC207_COLOR_ATTESTED_V1,
        BRC175_OFFLINE_V2,
        BRC177_NOSEND_V2,
    ];

    pub fn is_assigned(index: u8) -> bool {
        ASSIGNED.contains(&index)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Brc263Error {
    UnregisteredFlag(u8),
    InvalidVendor(String),
    InvalidSemver(String),
    OutOfBounds(usize),
}

impl fmt::Display for Brc263Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnregisteredFlag(i) => write!(f, "BRC-263 flag {i} is unregistered"),
            Self::InvalidVendor(v) => write!(f, "invalid BRC-263 vendor: {v}"),
            Self::InvalidSemver(s) => write!(f, "invalid BRC-263 semver: {s}"),
            Self::OutOfBounds(n) => write!(f, "BRC-263 version length {n} outside 7..=30 bytes"),
        }
    }
}

impl std::error::Error for Brc263Error {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedBrc263Version {
    /// Outside BRC-100's 7..=30 UTF-8 byte bound.
    OutOfBounds,
    /// Valid 7..=30-byte BRC-100 version string that does not match BRC-263 §1; no flags.
    Legacy,
    /// Conforming BRC-263 version string.
    Conforming {
        vendor: String,
        semver: String,
        /// All decoded bit positions (including unregistered ones, for inspection).
        raw_flags: BTreeSet<u16>,
        /// Registered flags known in BRC-263 Section 5 (0..48 and currently assigned).
        registered_flags: BTreeSet<u8>,
    },
}

fn is_valid_vendor(vendor: &str) -> bool {
    let b = vendor.as_bytes();
    !b.is_empty()
        && b.len() <= BRC263_MAX_VENDOR_BYTES
        && b.iter().all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9'))
}

fn is_canonical_uint(part: &str) -> bool {
    let b = part.as_bytes();
    if b.is_empty() || !b.iter().all(|c| c.is_ascii_digit()) {
        return false;
    }
    b.len() == 1 || b[0] != b'0'
}

fn is_valid_semver(semver: &str) -> bool {
    let len = semver.len();
    if !(BRC263_MIN_SEMVER_BYTES..=BRC263_MAX_SEMVER_BYTES).contains(&len) {
        return false;
    }
    let mut parts = semver.split('.');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(maj), Some(min), Some(pat), None) => {
            is_canonical_uint(maj) && is_canonical_uint(min) && is_canonical_uint(pat)
        }
        _ => false,
    }
}

fn alphabet_index(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(26 + (b - b'a')),
        b'0'..=b'9' => Some(52 + (b - b'0')),
        b'-' => Some(62),
        b'_' => Some(63),
        _ => None,
    }
}

/// Encode BRC-263 capability flag indexes (0..48, assigned only for emitting wallets).
/// Omits trailing `A` digits per BRC-263 §4.5.
pub fn encode_flags(indexes: &[u8]) -> Result<String, Brc263Error> {
    encode_flags_with_limit(indexes, true)
}

/// Encode any flag index in 0..48 (used by conformance tests checking the full 48-flag budget).
pub fn encode_flags_registry_range(indexes: &[u8]) -> Result<String, Brc263Error> {
    encode_flags_with_limit(indexes, false)
}

fn encode_flags_with_limit(indexes: &[u8], require_assigned: bool) -> Result<String, Brc263Error> {
    let mut digits: Vec<u8> = Vec::new();
    for &i in indexes {
        if i >= BRC263_REGISTRY_LIMIT || (require_assigned && !flags::is_assigned(i)) {
            return Err(Brc263Error::UnregisteredFlag(i));
        }
        let pos = (i / 6) as usize;
        if digits.len() <= pos {
            digits.resize(pos + 1, 0);
        }
        digits[pos] |= 1u8 << (i % 6);
    }
    while matches!(digits.last(), Some(0)) {
        digits.pop();
    }
    let mut out = String::with_capacity(digits.len());
    for d in digits {
        out.push(BRC263_ALPHABET[d as usize] as char);
    }
    Ok(out)
}

/// Format a conforming BRC-263 version string: `[vendor]-[semver]` or `[vendor]-[semver]~[flags]`.
pub fn format_version(
    vendor: &str,
    semver: &str,
    flag_indexes: &[u8],
) -> Result<String, Brc263Error> {
    if !is_valid_vendor(vendor) {
        return Err(Brc263Error::InvalidVendor(vendor.to_string()));
    }
    if !is_valid_semver(semver) {
        return Err(Brc263Error::InvalidSemver(semver.to_string()));
    }
    let encoded = encode_flags(flag_indexes)?;
    let version = if encoded.is_empty() {
        format!("{vendor}-{semver}")
    } else {
        format!("{vendor}-{semver}~{encoded}")
    };
    if !(BRC263_MIN_BYTES..=BRC263_MAX_BYTES).contains(&version.len()) {
        return Err(Brc263Error::OutOfBounds(version.len()));
    }
    Ok(version)
}

/// Format HandCash's BRC-263 version string from a package semver (e.g. `1.3.724` or `1.3.724-beta`).
/// Always returns a conforming BRC-263 string of 7..=30 bytes, omitting `~` when no flags are set.
pub fn format_handcash_version(raw_semver: &str, flag_indexes: &[u8]) -> String {
    let base = raw_semver
        .trim()
        .split(['-', '+', ';', '~', ' '])
        .next()
        .unwrap_or("");
    let semver = if is_valid_semver(base) {
        base
    } else {
        "1.0.0"
    };
    format_version("handcash", semver, flag_indexes)
        .unwrap_or_else(|_| format!("handcash-{semver}"))
}

/// Parse a BRC-100 `getVersion` result per BRC-263 Section 6.
pub fn parse_version(version: &str) -> ParsedBrc263Version {
    let byte_len = version.len();
    if !(BRC263_MIN_BYTES..=BRC263_MAX_BYTES).contains(&byte_len) {
        return ParsedBrc263Version::OutOfBounds;
    }
    let Some((vendor, rest)) = version.split_once('-') else {
        return ParsedBrc263Version::Legacy;
    };
    if !is_valid_vendor(vendor) {
        return ParsedBrc263Version::Legacy;
    }
    let (semver, flags_part) = match rest.split_once('~') {
        Some((sv, fl)) => {
            if fl.is_empty() || fl.contains('~') {
                return ParsedBrc263Version::Legacy;
            }
            (sv, Some(fl))
        }
        None => (rest, None),
    };
    if !is_valid_semver(semver) {
        return ParsedBrc263Version::Legacy;
    }
    let mut raw_flags = BTreeSet::new();
    let mut registered_flags = BTreeSet::new();
    if let Some(digits) = flags_part {
        for (pos, &b) in digits.as_bytes().iter().enumerate() {
            let Some(val) = alphabet_index(b) else {
                return ParsedBrc263Version::Legacy;
            };
            for bit in 0..6u16 {
                if ((val >> bit) & 1) != 0 {
                    let idx = (pos as u16) * 6 + bit;
                    raw_flags.insert(idx);
                    if idx < BRC263_REGISTRY_LIMIT as u16 && flags::is_assigned(idx as u8) {
                        registered_flags.insert(idx as u8);
                    }
                }
            }
        }
    }
    ParsedBrc263Version::Conforming {
        vendor: vendor.to_string(),
        semver: semver.to_string(),
        raw_flags,
        registered_flags,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(items: &[u8]) -> BTreeSet<u8> {
        items.iter().copied().collect()
    }

    fn raw_set(items: &[u16]) -> BTreeSet<u16> {
        items.iter().copied().collect()
    }

    #[test]
    fn brc263_conformance_table_vectors() {
        // All 23 conformance cases from BRC-263 specification.
        assert_eq!(
            parse_version("example-1.2.3"),
            ParsedBrc263Version::Conforming {
                vendor: "example".into(),
                semver: "1.2.3".into(),
                raw_flags: raw_set(&[]),
                registered_flags: set(&[]),
            }
        );
        assert_eq!(
            parse_version("example-1.2.3~B"),
            ParsedBrc263Version::Conforming {
                vendor: "example".into(),
                semver: "1.2.3".into(),
                raw_flags: raw_set(&[0]),
                registered_flags: set(&[0]),
            }
        );
        assert_eq!(
            parse_version("example-1.2.3~I"),
            ParsedBrc263Version::Conforming {
                vendor: "example".into(),
                semver: "1.2.3".into(),
                raw_flags: raw_set(&[3]),
                registered_flags: set(&[3]),
            }
        );
        assert_eq!(
            parse_version("example-1.2.3~F"),
            ParsedBrc263Version::Conforming {
                vendor: "example".into(),
                semver: "1.2.3".into(),
                raw_flags: raw_set(&[0, 2]),
                registered_flags: set(&[0, 2]),
            }
        );
        assert_eq!(
            parse_version("example-1.2.3~P"),
            ParsedBrc263Version::Conforming {
                vendor: "example".into(),
                semver: "1.2.3".into(),
                raw_flags: raw_set(&[0, 1, 2, 3]),
                registered_flags: set(&[0, 1, 2, 3]),
            }
        );
        assert_eq!(
            parse_version("example-1.2.3~PAA"),
            ParsedBrc263Version::Conforming {
                vendor: "example".into(),
                semver: "1.2.3".into(),
                raw_flags: raw_set(&[0, 1, 2, 3]),
                registered_flags: set(&[0, 1, 2, 3]),
            }
        );
        assert_eq!(
            parse_version("example-1.2.3~AB"),
            ParsedBrc263Version::Conforming {
                vendor: "example".into(),
                semver: "1.2.3".into(),
                raw_flags: raw_set(&[6]),
                registered_flags: set(&[]),
            }
        );
        assert_eq!(
            parse_version("example-1.2.3~7B"),
            ParsedBrc263Version::Conforming {
                vendor: "example".into(),
                semver: "1.2.3".into(),
                raw_flags: raw_set(&[0, 1, 3, 4, 5, 6]),
                registered_flags: set(&[0, 1, 3]),
            }
        );
        let all48: Vec<u16> = (0..48).collect();
        assert_eq!(
            parse_version("abcdefghijkl-10.20.30~________"),
            ParsedBrc263Version::Conforming {
                vendor: "abcdefghijkl".into(),
                semver: "10.20.30".into(),
                raw_flags: all48.into_iter().collect(),
                registered_flags: set(&[0, 1, 2, 3]),
            }
        );
        assert_eq!(
            parse_version("x-1.0.0~AAAAAAAAB"),
            ParsedBrc263Version::Conforming {
                vendor: "x".into(),
                semver: "1.0.0".into(),
                raw_flags: raw_set(&[48]),
                registered_flags: set(&[]),
            }
        );

        // Legacy cases: valid 7..=30-byte BRC-100 strings that carry no flags.
        for legacy in [
            "wallet-brc100-1.0.0",
            "abcdefghijklm-1.0.0~P",
            "Example-1.2.3~P",
            "example-01.2.3~P",
            "example-100.200.300~P",
            "example-1.2.3-beta",
            "example-1.2.3~",
            "example-1.2.3~e.",
            "example-1.2.3~P~B",
            "example-1.2.3+P",
            "example-1.2.3; brc212=P;",
            "1.0.0.0",
        ] {
            assert_eq!(
                parse_version(legacy),
                ParsedBrc263Version::Legacy,
                "expected legacy for {legacy}"
            );
        }

        // Outside BRC-100's 7..=30-byte bound.
        assert_eq!(
            parse_version("abcdefghijkl-10.20.30~_________"),
            ParsedBrc263Version::OutOfBounds
        );
        assert_eq!(parse_version("a-1.0"), ParsedBrc263Version::OutOfBounds);
    }

    #[test]
    fn brc263_encode_and_format_rules() {
        assert_eq!(format_version("example", "1.2.3", &[]).unwrap(), "example-1.2.3");
        assert_eq!(format_version("example", "1.2.3", &[0]).unwrap(), "example-1.2.3~B");
        assert_eq!(format_version("example", "1.2.3", &[3]).unwrap(), "example-1.2.3~I");
        assert_eq!(format_version("example", "1.2.3", &[0, 2]).unwrap(), "example-1.2.3~F");
        assert_eq!(format_version("example", "1.2.3", &[0, 1, 2, 3]).unwrap(), "example-1.2.3~P");
        assert_eq!(
            encode_flags_registry_range(&(0..48).collect::<Vec<_>>()).unwrap(),
            "________"
        );
        // Unassigned or out-of-range flags must be refused by wallet encoder.
        assert!(format_version("handcash", "1.3.724", &[4]).is_err());
        assert!(format_version("handcash", "1.3.724", &[48]).is_err());
        // HandCash formatter normalizes prerelease suffixes and stays conforming.
        assert_eq!(format_handcash_version("1.3.724", &[]), "handcash-1.3.724");
        assert_eq!(format_handcash_version("1.3.724-beta.1", &[]), "handcash-1.3.724");
        assert_eq!(format_handcash_version("100.200.300", &[]), "handcash-1.0.0");
    }
}
