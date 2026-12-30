// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! BRC-185: Wallet Substrate Discovery, Selection, and Encrypted Mobile Connections.
//!
//! Implements the wallet-side discovery descriptor & proof signing (RFC 8032 Ed25519 + RFC 8785 JCS),
//! per-origin persistent continuity keys, HTTP epoch binding & account-change invalidation,
//! strict JSON duplicate-key rejection, WHATWG origin / loopback Host validation, and
//! deterministic confirmation-code / record-framing helpers verified against BRC-185 vectors.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use reqwest::Url;
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{Ed25519KeyPair, KeyPair, UnparsedPublicKey, ED25519};
use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Number, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;

pub const BRC185_MAX_DESCRIPTOR_RESPONSE_BYTES: usize = 16_384;
pub const BRC185_MAX_PAIRING_OFFER_BYTES: usize = 4096;
pub const BRC185_PAIRING_MAX_FUTURE_SECS: u64 = 330;
pub const BRC185_DEFAULT_PORT_OFFSETS: u16 = 63;

/// All 28 mandatory BRC-100 wallet methods (BRC-185 Section 11).
pub const BRC100_CANONICAL_METHODS: [&str; 28] = [
    "createAction",
    "signAction",
    "abortAction",
    "listActions",
    "internalizeAction",
    "listOutputs",
    "relinquishOutput",
    "getPublicKey",
    "revealCounterpartyKeyLinkage",
    "revealSpecificKeyLinkage",
    "encrypt",
    "decrypt",
    "createHmac",
    "verifyHmac",
    "createSignature",
    "verifySignature",
    "acquireCertificate",
    "listCertificates",
    "proveCertificate",
    "relinquishCertificate",
    "discoverByIdentityKey",
    "discoverByAttributes",
    "isAuthenticated",
    "waitForAuthentication",
    "getHeight",
    "getHeaderForHeight",
    "getNetwork",
    "getVersion",
];

pub fn is_canonical_brc100_method(name: &str) -> bool {
    BRC100_CANONICAL_METHODS.contains(&name)
}
pub const BRC185_MAX_RETIRED_EPOCHS: usize = 4096;
pub const BRC185_VENDOR: &str = "io.handcash.desktop";
pub const BRC185_NAME: &str = "HandCash";

pub const BRC185_MAX_NOISE_CIPHERTEXT: usize = 65_535;
pub const BRC185_MAX_PLAINTEXT: usize = 65_519;
pub const BRC185_PLAINTEXT_HEADER: usize = 25;
pub const BRC185_MAX_FRAGMENT: usize = 65_494;
pub const BRC185_MAX_MESSAGE: usize = 67_108_864;

const CONTINUITY_FILE_NAME: &str = "brc185_continuity.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointRecord {
    pub id: String,
    #[serde(rename = "type")]
    pub endpoint_type: String,
    pub address: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WalletDescriptor {
    pub version: u32,
    pub instance_id: String,
    pub name: String,
    pub instance_label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    pub vendor: String,
    pub continuity_key: String,
    pub endpoints: Vec<EndpointRecord>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DescriptorProof {
    pub descriptor: WalletDescriptor,
    pub challenge: String,
    pub signature: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectProof {
    pub epoch: String,
    pub descriptor: WalletDescriptor,
    pub challenge: String,
    pub signature: String,
}

/// BRC-185 Section 6 connection-layer error shape.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionError {
    pub domain: String,
    pub code: String,
    pub message: String,
    pub delivery: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub epoch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
}

impl ConnectionError {
    pub fn provider_changed(message: impl Into<String>, epoch: Option<String>, cause: Option<String>) -> Self {
        Self {
            domain: "brc185".to_string(),
            code: "PROVIDER_CHANGED".to_string(),
            message: message.into(),
            delivery: "not-sent".to_string(),
            epoch,
            cause,
        }
    }

    pub fn protocol_error(message: impl Into<String>, epoch: Option<String>) -> Self {
        Self {
            domain: "brc185".to_string(),
            code: "PROTOCOL_ERROR".to_string(),
            message: message.into(),
            delivery: "not-sent".to_string(),
            epoch,
            cause: None,
        }
    }

    pub fn pairing_expired(message: impl Into<String>) -> Self {
        Self {
            domain: "brc185".to_string(),
            code: "PAIRING_EXPIRED".to_string(),
            message: message.into(),
            delivery: "not-sent".to_string(),
            epoch: None,
            cause: None,
        }
    }

    pub fn connection_closed(message: impl Into<String>, epoch: Option<String>, cause: Option<String>) -> Self {
        Self {
            domain: "brc185".to_string(),
            code: "CONNECTION_CLOSED".to_string(),
            message: message.into(),
            delivery: "not-sent".to_string(),
            epoch,
            cause,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallerContext {
    /// Full application context (serialized WHATWG web origin or BRC-185-Context header).
    pub application_context: String,
    /// Exact web Origin to reflect in CORS, or None for non-web callers.
    pub cors_origin: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Brc185HttpError {
    pub status: u16,
    pub body: String,
}

/// Strict JSON parser that rejects duplicate object property names anywhere in the document
/// (BRC-185 Section 3).
pub fn parse_strict_json(bytes: &[u8]) -> Result<Value, String> {
    let s = std::str::from_utf8(bytes).map_err(|e| format!("invalid UTF-8 JSON: {e}"))?;
    let mut de = serde_json::Deserializer::from_str(s);
    let val = StrictValueSeed
        .deserialize(&mut de)
        .map_err(|e| format!("invalid JSON: {e}"))?;
    de.end().map_err(|e| format!("trailing characters in JSON: {e}"))?;
    Ok(val)
}

struct StrictValueSeed;

impl<'de> DeserializeSeed<'de> for StrictValueSeed {
    type Value = Value;

    fn deserialize<D>(self, deserializer: D) -> Result<Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_any(StrictValueVisitor)
    }
}

struct StrictValueVisitor;

impl<'de> Visitor<'de> for StrictValueVisitor {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any valid JSON value without duplicate object keys")
    }

    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(Value::Bool(v))
    }

    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(Value::Number(Number::from(v)))
    }

    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(Value::Number(Number::from(v)))
    }

    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Value, E> {
        if !v.is_finite() {
            return Err(de::Error::custom("nonfinite number"));
        }
        Number::from_f64(v)
            .map(Value::Number)
            .ok_or_else(|| de::Error::custom("nonfinite number"))
    }

    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        Ok(Value::String(v.to_string()))
    }

    fn visit_string<E>(self, v: String) -> Result<Value, E> {
        Ok(Value::String(v))
    }

    fn visit_none<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut vec = Vec::new();
        while let Some(elem) = seq.next_element_seed(StrictValueSeed)? {
            vec.push(elem);
        }
        Ok(Value::Array(vec))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut obj = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if obj.contains_key(&key) {
                return Err(de::Error::custom(format!("duplicate JSON key: {key}")));
            }
            let val = map.next_value_seed(StrictValueSeed)?;
            obj.insert(key, val);
        }
        Ok(Value::Object(obj))
    }
}

/// RFC 8785 JSON Canonicalization Scheme (JCS) serialization.
pub fn to_jcs_string(value: &Value) -> Result<String, String> {
    let mut out = String::new();
    write_jcs(value, &mut out)?;
    Ok(out)
}

fn write_jcs(value: &Value, out: &mut String) -> Result<(), String> {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                out.push_str(&i.to_string());
            } else if let Some(u) = n.as_u64() {
                out.push_str(&u.to_string());
            } else if let Some(f) = n.as_f64() {
                if !f.is_finite() {
                    return Err("nonfinite number in JCS".into());
                }
                if f == 0.0 {
                    out.push('0');
                } else {
                    out.push_str(&f.to_string());
                }
            } else {
                return Err("unsupported JSON number in JCS".into());
            }
        }
        Value::String(s) => write_jcs_str(s, out),
        Value::Array(arr) => {
            out.push('[');
            for (i, item) in arr.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_jcs(item, out)?;
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            // RFC 8785 Section 3.2.3: sort by UTF-16 code units.
            entries.sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
            out.push('{');
            for (i, (k, v)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_jcs_str(k, out);
                out.push(':');
                write_jcs(v, out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

fn write_jcs_str(s: &str, out: &mut String) {
    out.push(0x22 as char);
    for ch in s.chars() {
        let code = ch as u32;
        match code {
            0x22 => {
                out.push(0x5c as char);
                out.push(0x22 as char);
            }
            0x5c => {
                out.push(0x5c as char);
                out.push(0x5c as char);
            }
            0x08 => {
                out.push(0x5c as char);
                out.push('b');
            }
            0x0c => {
                out.push(0x5c as char);
                out.push('f');
            }
            0x0a => {
                out.push(0x5c as char);
                out.push('n');
            }
            0x0d => {
                out.push(0x5c as char);
                out.push('r');
            }
            0x09 => {
                out.push(0x5c as char);
                out.push('t');
            }
            0x00..=0x1f => {
                out.push(0x5c as char);
                out.push_str(&format!("u{:04x}", code));
            }
            _ => out.push(ch),
        }
    }
    out.push(0x22 as char);
}

pub fn encode_b64url(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn decode_b64url_exact(raw: &str, expected_len: usize) -> Result<Vec<u8>, String> {
    if raw.is_empty() || raw.contains('=') {
        return Err("base64url must be non-empty and unpadded".into());
    }
    let decoded = URL_SAFE_NO_PAD
        .decode(raw.as_bytes())
        .map_err(|_| "invalid canonical base64url".to_string())?;
    if decoded.len() != expected_len {
        return Err(format!("expected {expected_len} bytes, got {}", decoded.len()));
    }
    Ok(decoded)
}

pub fn is_valid_lowercase_uuid_v4(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 36 {
        return false;
    }
    for (i, &c) in b.iter().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            if c != b'-' {
                return false;
            }
        } else if !matches!(c, b'0'..=b'9' | b'a'..=b'f') {
            return false;
        }
    }
    b[14] == b'4' && matches!(b[19], b'8' | b'9' | b'a' | b'b')
}

pub fn generate_uuid_v4() -> String {
    let rng = SystemRandom::new();
    let mut bytes = [0u8; 16];
    rng.fill(&mut bytes).expect("OS CSPRNG");
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3],
        bytes[4], bytes[5],
        bytes[6], bytes[7],
        bytes[8], bytes[9],
        bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    )
}

/// Validate a serialized WHATWG web origin (scheme + ASCII host + nondefault port,
/// no credentials, path, query, or fragment; rejects opaque `null`).
pub fn validate_web_origin(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed != raw || trimmed.eq_ignore_ascii_case("null") {
        return None;
    }
    if trimmed.ends_with('/') {
        return None;
    }
    let url = Url::parse(trimmed).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/"
    {
        return None;
    }
    let serialized = url.origin().ascii_serialization();
    if serialized == "null" || serialized != trimmed {
        return None;
    }
    Some(serialized)
}

fn is_canonical_ipv4_loopback(host: &str) -> bool {
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() != 4 {
        return false;
    }
    let mut octets = [0u8; 4];
    for (idx, p) in parts.iter().enumerate() {
        if p.is_empty() || (p.len() > 1 && p.starts_with('0')) {
            return false;
        }
        let Ok(v) = p.parse::<u8>() else {
            return false;
        };
        octets[idx] = v;
    }
    octets[0] == 127
}

/// BRC-185 Section 1 loopback host definition: `localhost`, canonical dotted-decimal
/// `127.0.0.0/8`, or `[::1]`.
pub fn is_loopback_host(host: &str) -> bool {
    let lower = host.to_ascii_lowercase();
    lower == "localhost" || lower == "[::1]" || is_canonical_ipv4_loopback(&lower)
}

/// Validate HTTP `Host` header against loopback rules and the listening port.
/// Returns the canonical lowercase loopback host literal (e.g. `localhost`, `127.0.0.1`, `[::1]`).
pub fn validate_loopback_host_header(
    host_header: Option<&str>,
    expected_port: u16,
    is_https: bool,
) -> Result<String, String> {
    let raw = host_header
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing Host header".to_string())?;
    let (host, port_opt) = if let Some(rest) = raw.strip_prefix('[') {
        let Some(end) = rest.find(']') else {
            return Err("invalid IPv6 Host header".into());
        };
        let bracketed = format!("[{}]", &rest[..end]);
        let after = &rest[end + 1..];
        if after.is_empty() {
            (bracketed, None)
        } else if let Some(p_str) = after.strip_prefix(':') {
            let p = p_str
                .parse::<u16>()
                .map_err(|_| "invalid port in Host header".to_string())?;
            (bracketed, Some(p))
        } else {
            return Err("invalid Host header".into());
        }
    } else if let Some((h, p_str)) = raw.rsplit_once(':') {
        let p = p_str
            .parse::<u16>()
            .map_err(|_| "invalid port in Host header".to_string())?;
        (h.to_string(), Some(p))
    } else {
        (raw.to_string(), None)
    };

    let lower_host = host.to_ascii_lowercase();
    if !is_loopback_host(&lower_host) {
        return Err("non-loopback Host header".to_string());
    }
    let default_port = if is_https { 443 } else { 80 };
    let effective_port = port_opt.unwrap_or(default_port);
    if expected_port != 0 && effective_port != expected_port {
        return Err(format!(
            "Host port {effective_port} does not match listener port {expected_port}"
        ));
    }
    Ok(lower_host)
}

/// Resolve caller context per BRC-185 Section 4.1:
/// - Web callers use the browser `Origin` header (serialized WHATWG origin, never `null`).
/// - Non-web adapters (no `Origin`) supply `BRC-185-Context` and `Originator`.
pub fn resolve_caller_context(headers: &HashMap<String, String>) -> Result<CallerContext, Brc185HttpError> {
    let get_h = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    };
    if let Some(raw_origin) = get_h("origin") {
        let Some(valid) = validate_web_origin(raw_origin) else {
            return Err(Brc185HttpError {
                status: 403,
                body: serde_json::to_string(&ConnectionError::protocol_error(
                    "Invalid or opaque Origin header",
                    None,
                ))
                .unwrap_or_else(|_| {
                    r#"{"code":101,"message":"Invalid or opaque Origin header"}"#.to_string()
                }),
            });
        };
        return Ok(CallerContext {
            application_context: valid.clone(),
            cors_origin: Some(valid),
        });
    }
    let ctx = get_h("brc-185-context").map(str::trim).unwrap_or("");
    let originator = get_h("originator").map(str::trim).unwrap_or("");
    if ctx.is_empty()
        || ctx.len() > 2048
        || ctx.bytes().any(|b| b < 0x20 || b == 0x7f)
        || originator.is_empty()
        || originator.len() > 250
        || originator.bytes().any(|b| b <= 0x20 || b >= 0x7f)
    {
        return Err(Brc185HttpError {
            status: 403,
            body: serde_json::to_string(&ConnectionError::protocol_error(
                "Origin header or non-web BRC-185-Context + Originator headers are required",
                None,
            ))
            .unwrap_or_else(|_| {
                r#"{"code":101,"message":"Origin header or non-web BRC-185-Context + Originator headers are required"}"#.to_string()
            }),
        });
    }
    Ok(CallerContext {
        application_context: ctx.to_string(),
        cors_origin: None,
    })
}

/// Extract the `challenge` query parameter from a query string (e.g. `challenge=abc`).
pub fn extract_query_param(query: Option<&str>, name: &str) -> Option<String> {
    let q = query?;
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == name {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// Build pure Ed25519 descriptor proof over `UTF8(BRC-185 descriptor v1 + LF) || JCS({origin, challenge, descriptor})`.
pub fn sign_descriptor_proof(
    origin: &str,
    challenge: &str,
    descriptor: &WalletDescriptor,
    seed: &[u8; 32],
) -> Result<DescriptorProof, String> {
    let _ = decode_b64url_exact(challenge, 32)?;
    let keypair = Ed25519KeyPair::from_seed_unchecked(seed)
        .map_err(|_| "invalid Ed25519 continuity seed".to_string())?;
    let payload = json!({
        "origin": origin,
        "challenge": challenge,
        "descriptor": descriptor,
    });
    let jcs = to_jcs_string(&payload)?;
    let mut preimage = Vec::with_capacity(22 + jcs.len());
    preimage.extend_from_slice(b"BRC-185 descriptor v1");
    preimage.push(0x0a);
    preimage.extend_from_slice(jcs.as_bytes());
    let sig = keypair.sign(&preimage);
    let proof = DescriptorProof {
        descriptor: descriptor.clone(),
        challenge: challenge.to_string(),
        signature: encode_b64url(sig.as_ref()),
    };
    let encoded = serde_json::to_string(&proof).map_err(|e| e.to_string())?;
    if encoded.len() > BRC185_MAX_DESCRIPTOR_RESPONSE_BYTES {
        return Err("descriptor proof exceeds 16384-byte limit".into());
    }
    Ok(proof)
}

/// Verify a BRC-185 Section 3 descriptor proof.
pub fn verify_descriptor_proof(origin: &str, expected_challenge: &str, proof: &DescriptorProof) -> Result<(), String> {
    if proof.challenge != expected_challenge {
        return Err("challenge mismatch".into());
    }
    let _ = decode_b64url_exact(&proof.challenge, 32)?;
    let pubkey = decode_b64url_exact(&proof.descriptor.continuity_key, 32)?;
    let sig = decode_b64url_exact(&proof.signature, 64)?;
    let payload = json!({
        "origin": origin,
        "challenge": proof.challenge,
        "descriptor": proof.descriptor,
    });
    let jcs = to_jcs_string(&payload)?;
    let mut preimage = Vec::with_capacity(22 + jcs.len());
    preimage.extend_from_slice(b"BRC-185 descriptor v1");
    preimage.push(0x0a);
    preimage.extend_from_slice(jcs.as_bytes());
    UnparsedPublicKey::new(&ED25519, &pubkey)
        .verify(&preimage, &sig)
        .map_err(|_| "invalid Ed25519 descriptor signature".to_string())
}

/// Build pure Ed25519 connect proof over `UTF8(BRC-185 connect v1 + LF) || JCS({origin, epoch, challenge, descriptor})`.
pub fn sign_connect_proof(
    origin: &str,
    epoch: &str,
    challenge: &str,
    descriptor: &WalletDescriptor,
    seed: &[u8; 32],
) -> Result<ConnectProof, String> {
    if !is_valid_lowercase_uuid_v4(epoch) {
        return Err("epoch must be a lowercase UUIDv4".into());
    }
    let _ = decode_b64url_exact(challenge, 32)?;
    let keypair = Ed25519KeyPair::from_seed_unchecked(seed)
        .map_err(|_| "invalid Ed25519 continuity seed".to_string())?;
    let payload = json!({
        "origin": origin,
        "epoch": epoch,
        "challenge": challenge,
        "descriptor": descriptor,
    });
    let jcs = to_jcs_string(&payload)?;
    let mut preimage = Vec::with_capacity(19 + jcs.len());
    preimage.extend_from_slice(b"BRC-185 connect v1");
    preimage.push(0x0a);
    preimage.extend_from_slice(jcs.as_bytes());
    let sig = keypair.sign(&preimage);
    Ok(ConnectProof {
        epoch: epoch.to_string(),
        descriptor: descriptor.clone(),
        challenge: challenge.to_string(),
        signature: encode_b64url(sig.as_ref()),
    })
}

/// Verify a BRC-185 Section 4.1 connect proof.
pub fn verify_connect_proof(
    origin: &str,
    expected_epoch: &str,
    expected_challenge: &str,
    proof: &ConnectProof,
) -> Result<(), String> {
    if proof.epoch != expected_epoch || proof.challenge != expected_challenge {
        return Err("epoch or challenge mismatch".into());
    }
    let pubkey = decode_b64url_exact(&proof.descriptor.continuity_key, 32)?;
    let sig = decode_b64url_exact(&proof.signature, 64)?;
    let payload = json!({
        "origin": origin,
        "epoch": proof.epoch,
        "challenge": proof.challenge,
        "descriptor": proof.descriptor,
    });
    let jcs = to_jcs_string(&payload)?;
    let mut preimage = Vec::with_capacity(19 + jcs.len());
    preimage.extend_from_slice(b"BRC-185 connect v1");
    preimage.push(0x0a);
    preimage.extend_from_slice(jcs.as_bytes());
    UnparsedPublicKey::new(&ED25519, &pubkey)
        .verify(&preimage, &sig)
        .map_err(|_| "invalid Ed25519 connect signature".to_string())
}

/// BRC-185 Section 8.3 confirmation code derived from the Noise handshake hash `h`.
pub fn confirmation_code_from_handshake_hash(handshake_hash: &[u8; 32]) -> ([u8; 32], String) {
    let mut hasher = Sha256::new();
    hasher.update(b"BRC-185 confirmation v1");
    hasher.update([0x0a]);
    hasher.update(handshake_hash);
    let digest: [u8; 32] = hasher.finalize().into();
    let num = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 100_000_000;
    let formatted = format!("{:04} {:04}", num / 10_000, num % 10_000);
    (digest, formatted)
}

/// BRC-185 Section 9.2 record AAD, outer header, and plaintext framing helpers.
pub fn build_record_aad(topic: &[u8; 16], direction: u8, sequence: u64) -> Vec<u8> {
    let mut aad = Vec::with_capacity(18 + 16 + 1 + 8);
    aad.extend_from_slice(b"BRC-185 record v1");
    aad.push(0x0a);
    aad.extend_from_slice(topic);
    aad.push(direction);
    aad.extend_from_slice(&sequence.to_be_bytes());
    aad
}

pub fn build_record_outer_header(sequence: u64) -> [u8; 9] {
    let mut out = [0u8; 9];
    out[0] = 0x02;
    out[1..9].copy_from_slice(&sequence.to_be_bytes());
    out
}

pub fn build_record_plaintext(
    kind: u8,
    request_id: &[u8; 16],
    total: u32,
    offset: u32,
    fragment: &[u8],
) -> Result<Vec<u8>, String> {
    if fragment.len() > BRC185_MAX_FRAGMENT {
        return Err("fragment exceeds 65494-byte limit".into());
    }
    if total as usize > BRC185_MAX_MESSAGE {
        return Err("message exceeds 64 MiB limit".into());
    }
    let mut out = Vec::with_capacity(BRC185_PLAINTEXT_HEADER + fragment.len());
    out.push(kind);
    out.extend_from_slice(request_id);
    out.extend_from_slice(&total.to_be_bytes());
    out.extend_from_slice(&offset.to_be_bytes());
    out.extend_from_slice(fragment);
    Ok(out)
}

/// BRC-185 Section 8.2 mobile pairing invitation payload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingOffer {
    pub version: u32,
    pub topic: String,
    pub relay: String,
    pub wallet_token: String,
    pub psk: String,
    pub challenge: String,
    pub origin: String,
    pub originator: String,
    pub mode: String,
    pub expires: u64,
    pub return_url: Option<String>,
    pub return_state: String,
}

/// Encode a BRC-185 Section 8.2 `brc-wallet://pair#<base64url(JCS(offer))>` URI.
pub fn encode_pairing_invitation(offer: &PairingOffer) -> Result<String, String> {
    let val = serde_json::to_value(offer).map_err(|e| e.to_string())?;
    let jcs = to_jcs_string(&val)?;
    if jcs.len() > BRC185_MAX_PAIRING_OFFER_BYTES {
        return Err("pairing offer exceeds 4096-byte limit".into());
    }
    Ok(format!("brc-wallet://pair#{}", encode_b64url(jcs.as_bytes())))
}

/// Parse and validate a BRC-185 Section 8.2 `brc-wallet://pair#...` invitation URI.
pub fn parse_pairing_invitation(uri: &str, now_unix_secs: u64) -> Result<PairingOffer, Box<ConnectionError>> {
    let Some(fragment) = uri.strip_prefix("brc-wallet://pair#") else {
        return Err(Box::new(ConnectionError::protocol_error("Invalid brc-wallet://pair# invitation URI", None)));
    };
    if fragment.is_empty() || fragment.contains('=') || fragment.contains('#') || fragment.contains('?') {
        return Err(Box::new(ConnectionError::protocol_error("Invalid pairing invitation fragment", None)));
    }
    let decoded = URL_SAFE_NO_PAD
        .decode(fragment.as_bytes())
        .map_err(|_| Box::new(ConnectionError::protocol_error("Invalid base64url in pairing invitation", None)))?;
    if decoded.len() > BRC185_MAX_PAIRING_OFFER_BYTES {
        return Err(Box::new(ConnectionError::protocol_error("Pairing offer exceeds 4096-byte limit", None)));
    }
    let val = parse_strict_json(&decoded)
        .map_err(|e| Box::new(ConnectionError::protocol_error(e, None)))?;
    let Value::Object(map) = val else {
        return Err(Box::new(ConnectionError::protocol_error("Pairing offer must be a JSON object", None)));
    };
    const REQUIRED: [&str; 12] = [
        "version", "topic", "relay", "walletToken", "psk", "challenge",
        "origin", "originator", "mode", "expires", "returnUrl", "returnState",
    ];
    if map.len() != REQUIRED.len() || !REQUIRED.iter().all(|k| map.contains_key(*k)) {
        return Err(Box::new(ConnectionError::protocol_error("Pairing offer must contain exactly the 12 BRC-185 fields", None)));
    }
    let version = map.get("version").and_then(Value::as_u64).ok_or_else(|| Box::new(ConnectionError::protocol_error("Invalid version", None)))?;
    if version != 1 {
        return Err(Box::new(ConnectionError::protocol_error("Unsupported pairing offer version", None)));
    }
    let get_str = |k: &str| -> Result<String, Box<ConnectionError>> {
        map.get(k)
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .ok_or_else(|| Box::new(ConnectionError::protocol_error(format!("Field {k} must be a string"), None)))
    };
    let topic = get_str("topic")?;
    let relay = get_str("relay")?;
    let wallet_token = get_str("walletToken")?;
    let psk = get_str("psk")?;
    let challenge = get_str("challenge")?;
    let origin = get_str("origin")?;
    let originator = get_str("originator")?;
    let mode = get_str("mode")?;
    let return_state = get_str("returnState")?;
    let expires = map
        .get("expires")
        .and_then(Value::as_u64)
        .ok_or_else(|| Box::new(ConnectionError::protocol_error("expires must be an integer Unix timestamp", None)))?;
    let return_url = match map.get("returnUrl") {
        Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        _ => return Err(Box::new(ConnectionError::protocol_error("returnUrl must be null or string", None))),
    };

    decode_b64url_exact(&topic, 16).map_err(|e| Box::new(ConnectionError::protocol_error(e, None)))?;
    decode_b64url_exact(&wallet_token, 32).map_err(|e| Box::new(ConnectionError::protocol_error(e, None)))?;
    decode_b64url_exact(&psk, 32).map_err(|e| Box::new(ConnectionError::protocol_error(e, None)))?;
    decode_b64url_exact(&challenge, 32).map_err(|e| Box::new(ConnectionError::protocol_error(e, None)))?;
    decode_b64url_exact(&return_state, 16).map_err(|e| Box::new(ConnectionError::protocol_error(e, None)))?;

    if relay.len() > 2048 {
        return Err(Box::new(ConnectionError::protocol_error("relay exceeds 2048 bytes", None)));
    }
    let relay_url = Url::parse(&relay).map_err(|_| Box::new(ConnectionError::protocol_error("Invalid relay URL", None)))?;
    if relay_url.scheme() != "wss"
        || !relay_url.username().is_empty()
        || relay_url.password().is_some()
        || relay_url.query().is_some()
        || relay_url.fragment().is_some()
    {
        return Err(Box::new(ConnectionError::protocol_error("relay must be a clean wss: URL", None)));
    }

    let Some(valid_origin) = validate_web_origin(&origin) else {
        return Err(Box::new(ConnectionError::protocol_error("Invalid pairing origin", None)));
    };
    let origin_url = Url::parse(&valid_origin).map_err(|_| Box::new(ConnectionError::protocol_error("Invalid pairing origin", None)))?;
    let origin_host = origin_url.host_str().unwrap_or("");
    if origin_url.scheme() == "http" && !is_loopback_host(origin_host) {
        return Err(Box::new(ConnectionError::protocol_error("HTTP pairing origin must be loopback", None)));
    }
    if originator.is_empty() || originator.len() > 250 || !originator.is_ascii() || originator != origin_host {
        return Err(Box::new(ConnectionError::protocol_error("originator must match ASCII hostname of origin", None)));
    }
    if mode != "client" && mode != "backend" {
        return Err(Box::new(ConnectionError::protocol_error("mode must be client or backend", None)));
    }
    if expires <= now_unix_secs {
        return Err(Box::new(ConnectionError::pairing_expired("Pairing invitation has expired")));
    }
    if expires > now_unix_secs.saturating_add(BRC185_PAIRING_MAX_FUTURE_SECS) {
        return Err(Box::new(ConnectionError::protocol_error("Pairing invitation expiry exceeds 330-second bound", None)));
    }
    if let Some(ref ret) = return_url {
        if ret.len() > 2048 {
            return Err(Box::new(ConnectionError::protocol_error("returnUrl exceeds 2048 bytes", None)));
        }
        let ret_url = Url::parse(ret).map_err(|_| Box::new(ConnectionError::protocol_error("Invalid returnUrl", None)))?;
        if ret_url.scheme() != "https"
            || !ret_url.username().is_empty()
            || ret_url.password().is_some()
            || ret_url.fragment().is_some()
            || ret_url.origin().ascii_serialization() != valid_origin
        {
            return Err(Box::new(ConnectionError::protocol_error("returnUrl must be an HTTPS URL matching origin with no credentials or fragment", None)));
        }
    }

    Ok(PairingOffer {
        version: 1,
        topic,
        relay,
        wallet_token,
        psk,
        challenge,
        origin: valid_origin,
        originator,
        mode,
        expires,
        return_url,
        return_state,
    })
}

#[derive(Clone, Serialize, Deserialize)]
struct PersistedIdentity {
    instance_id: String,
    seed_hex: String,
}

impl std::fmt::Debug for PersistedIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PersistedIdentity")
            .field("instance_id", &self.instance_id)
            .field("seed_hex", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone)]
pub struct ContinuityIdentity {
    pub instance_id: String,
    pub continuity_key: String,
    pub seed: [u8; 32],
}

impl std::fmt::Debug for ContinuityIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContinuityIdentity")
            .field("instance_id", &self.instance_id)
            .field("continuity_key", &self.continuity_key)
            .field("seed", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Debug)]
struct LiveBinding {
    origin: String,
    instance_id: String,
    continuity_key: String,
    account_context: Option<String>,
}

struct InnerState {
    identities: HashMap<String, PersistedIdentity>,
    current_account_context: Option<String>,
    live_bindings: HashMap<String, LiveBinding>,
    live_binding_order: VecDeque<String>,
    retired_epochs: HashMap<String, Option<String>>,
    retired_epoch_order: VecDeque<String>,
}

/// Manages persistent per-origin Ed25519 continuity keys and in-memory HTTP epoch bindings.
pub struct Brc185State {
    store_path: PathBuf,
    inner: Mutex<InnerState>,
}

impl Brc185State {
    pub fn open(user_data_dir: PathBuf) -> Self {
        let store_path = user_data_dir.join(CONTINUITY_FILE_NAME);
        let identities = fs::read_to_string(&store_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<HashMap<String, PersistedIdentity>>(&raw).ok())
            .unwrap_or_default();
        Self {
            store_path,
            inner: Mutex::new(InnerState {
                identities,
                current_account_context: None,
                live_bindings: HashMap::new(),
                live_binding_order: VecDeque::new(),
                retired_epochs: HashMap::new(),
                retired_epoch_order: VecDeque::new(),
            }),
        }
    }

    fn persist_identities(&self, map: &HashMap<String, PersistedIdentity>) {
        if let Some(parent) = self.store_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let Ok(json_str) = serde_json::to_string_pretty(map) else {
            return;
        };
        let tmp = self.store_path.with_extension("json.tmp");
        if fs::write(&tmp, json_str.as_bytes()).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
            }
            let _ = fs::rename(&tmp, &self.store_path);
        }
    }

    /// Get or create a persistent per-context `(instanceId, Ed25519 continuityKey)`.
    pub fn identity_for_context(&self, application_context: &str) -> ContinuityIdentity {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = guard.identities.get(application_context) {
            if let Ok(seed_vec) = hex::decode(&existing.seed_hex) {
                if seed_vec.len() == 32 && is_valid_lowercase_uuid_v4(&existing.instance_id) {
                    let mut seed = [0u8; 32];
                    seed.copy_from_slice(&seed_vec);
                    if let Ok(kp) = Ed25519KeyPair::from_seed_unchecked(&seed) {
                        return ContinuityIdentity {
                            instance_id: existing.instance_id.clone(),
                            continuity_key: encode_b64url(kp.public_key().as_ref()),
                            seed,
                        };
                    }
                }
            }
        }
        let rng = SystemRandom::new();
        let mut seed = [0u8; 32];
        rng.fill(&mut seed).expect("OS CSPRNG");
        let kp = Ed25519KeyPair::from_seed_unchecked(&seed).expect("Ed25519 seed");
        let instance_id = generate_uuid_v4();
        let continuity_key = encode_b64url(kp.public_key().as_ref());
        guard.identities.insert(
            application_context.to_string(),
            PersistedIdentity {
                instance_id: instance_id.clone(),
                seed_hex: hex::encode(seed),
            },
        );
        self.persist_identities(&guard.identities);
        ContinuityIdentity {
            instance_id,
            continuity_key,
            seed,
        }
    }

    /// Rotate/clear persisted continuity keys (e.g. on wallet reset) and retire all bindings.
    pub fn reset_continuity(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.identities.clear();
        guard.live_binding_order.clear();
        let live_epochs: Vec<String> = guard.live_bindings.drain().map(|(k, _)| k).collect();
        for ep in live_epochs {
            retire_epoch(&mut guard, ep, None);
        }
        let _ = fs::remove_file(&self.store_path);
    }

    /// Update the active internal account context. Any change immediately invalidates
    /// all live epoch bindings with `cause: account-changed` (BRC-185 Section 6).
    /// Returns `true` when the active account context changed.
    pub fn set_account_context(&self, next: Option<String>) -> bool {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.current_account_context == next {
            return false;
        }
        guard.current_account_context = next;
        guard.live_binding_order.clear();
        let live_epochs: Vec<String> = guard.live_bindings.drain().map(|(k, _)| k).collect();
        for ep in live_epochs {
            retire_epoch(&mut guard, ep, Some("account-changed".to_string()));
        }
        true
    }

    pub fn current_account_context(&self) -> Option<String> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .current_account_context
            .clone()
    }

    /// Invalidate all in-memory bindings on listener stop/restart while keeping persisted continuity.
    pub fn clear_all_bindings(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.live_binding_order.clear();
        let live_epochs: Vec<String> = guard.live_bindings.drain().map(|(k, _)| k).collect();
        for ep in live_epochs {
            retire_epoch(&mut guard, ep, None);
        }
    }

    /// Validate identity and bind a fresh epoch to `(origin, current_account_context)`.
    pub fn bind_epoch(
        &self,
        origin: &str,
        epoch: &str,
        instance_id: &str,
        continuity_key: &str,
    ) -> Result<ContinuityIdentity, Box<ConnectionError>> {
        if !is_valid_lowercase_uuid_v4(epoch) {
            return Err(Box::new(ConnectionError::protocol_error(
                "epoch must be a lowercase UUIDv4",
                Some(epoch.to_string()),
            )));
        }
        let identity = self.identity_for_context(origin);
        if identity.instance_id != instance_id || identity.continuity_key != continuity_key {
            return Err(Box::new(ConnectionError::provider_changed(
                "Descriptor identity does not match this wallet instance",
                Some(epoch.to_string()),
                None,
            )));
        }
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.live_bindings.contains_key(epoch) || guard.retired_epochs.contains_key(epoch) {
            return Err(Box::new(ConnectionError::provider_changed(
                "Epoch is already bound or retired and cannot be rebound",
                Some(epoch.to_string()),
                None,
            )));
        }
        let account_context = guard.current_account_context.clone();
        const MAX_LIVE_BINDINGS: usize = 256;
        const MAX_LIVE_BINDINGS_PER_ORIGIN: usize = 16;
        let origin_count = guard
            .live_bindings
            .values()
            .filter(|b| b.origin == origin)
            .count();
        if origin_count >= MAX_LIVE_BINDINGS_PER_ORIGIN {
            if let Some(pos) = guard
                .live_binding_order
                .iter()
                .position(|k| guard.live_bindings.get(k).is_some_and(|b| b.origin == origin))
            {
                if let Some(evict) = guard.live_binding_order.remove(pos) {
                    guard.live_bindings.remove(&evict);
                    retire_epoch(&mut guard, evict, None);
                }
            }
        }
        while guard.live_bindings.len() >= MAX_LIVE_BINDINGS {
            let Some(evict) = guard.live_binding_order.pop_front() else {
                break;
            };
            if guard.live_bindings.remove(&evict).is_some() {
                retire_epoch(&mut guard, evict, None);
            }
        }
        guard.live_binding_order.push_back(epoch.to_string());
        guard.live_bindings.insert(
            epoch.to_string(),
            LiveBinding {
                origin: origin.to_string(),
                instance_id: identity.instance_id.clone(),
                continuity_key: identity.continuity_key.clone(),
                account_context,
            },
        );
        Ok(identity)
    }

    /// Validate `(origin, epoch, instanceId, continuityKey)` before dispatching `/brc185/v1/rpc/<method>`.
    pub fn validate_rpc_binding(
        &self,
        origin: &str,
        epoch: &str,
        instance_id: &str,
        continuity_key: &str,
    ) -> Result<(), Box<ConnectionError>> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(binding) = guard.live_bindings.get(epoch) {
            if binding.origin == origin
                && binding.instance_id == instance_id
                && binding.continuity_key == continuity_key
                && binding.account_context == guard.current_account_context
            {
                return Ok(());
            }
            let cause = if binding.account_context != guard.current_account_context {
                Some("account-changed".to_string())
            } else {
                None
            };
            return Err(Box::new(ConnectionError::provider_changed(
                "BRC-185 binding does not match active session or caller context",
                Some(epoch.to_string()),
                cause,
            )));
        }
        let cause = guard.retired_epochs.get(epoch).cloned().flatten();
        Err(Box::new(ConnectionError::provider_changed(
            "BRC-185 binding is unknown or retired",
            Some(epoch.to_string()),
            cause,
        )))
    }

    /// Close a live binding via `DELETE /.well-known/brc-wallet/connect/<epoch>`.
    pub fn close_binding(
        &self,
        origin: &str,
        epoch: &str,
        instance_id: &str,
        continuity_key: &str,
    ) -> Result<(), Box<ConnectionError>> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let matches = guard.live_bindings.get(epoch).is_some_and(|b| {
            b.origin == origin
                && b.instance_id == instance_id
                && b.continuity_key == continuity_key
        });
        if !matches {
            let cause = guard.retired_epochs.get(epoch).cloned().flatten();
            return Err(Box::new(ConnectionError::provider_changed(
                "BRC-185 binding not found or mismatched",
                Some(epoch.to_string()),
                cause,
            )));
        }
        guard.live_bindings.remove(epoch);
        guard.live_binding_order.retain(|k| k != epoch);
        retire_epoch(&mut guard, epoch.to_string(), None);
        Ok(())
    }
}

fn retire_epoch(state: &mut InnerState, epoch: String, cause: Option<String>) {
    if !state.retired_epochs.contains_key(&epoch) {
        while state.retired_epochs.len() >= BRC185_MAX_RETIRED_EPOCHS {
            if let Some(oldest) = state.retired_epoch_order.pop_front() {
                state.retired_epochs.remove(&oldest);
            } else {
                break;
            }
        }
        state.retired_epoch_order.push_back(epoch.clone());
    }
    state.retired_epochs.insert(epoch, cause);
}

/// Build strict BRC-185 CORS + non-cache headers (never `*`, never `null`, no credentials).
pub fn brc185_response_headers(cors_origin: Option<&str>, is_preflight: bool) -> Vec<(&'static str, String)> {
    let mut headers = vec![
        ("Cache-Control", "no-store".to_string()),
        ("Vary", "Origin".to_string()),
        ("Access-Control-Allow-Private-Network", "true".to_string()),
    ];
    if let Some(origin) = cors_origin {
        headers.push(("Access-Control-Allow-Origin", origin.to_string()));
        if is_preflight {
            headers.push(("Access-Control-Allow-Methods", "GET, POST, DELETE, OPTIONS".to_string()));
            headers.push((
                "Access-Control-Allow-Headers",
                "Content-Type, BRC-185-Epoch, BRC-185-Instance, BRC-185-Key, BRC-185-Context, Originator, X-HandCash-App-Cert, X-HandCash-App-Session, X-HandCash-App-Key, X-HandCash-App-Challenge, X-HandCash-App-Signature".to_string(),
            ));
        }
    }
    headers
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn matches_official_brc185_descriptor_proof_vector() {
        let seed_bytes = hex::decode("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60").unwrap();
        let mut seed = [0u8; 32];
        seed.copy_from_slice(&seed_bytes);
        let kp = Ed25519KeyPair::from_seed_unchecked(&seed).unwrap();
        assert_eq!(
            hex::encode(kp.public_key().as_ref()),
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
        );
        assert_eq!(
            encode_b64url(kp.public_key().as_ref()),
            "11qYAYKxCrfVS_7TyWQHOg7hcvPapiMlrwIaaPcHURo"
        );

        let descriptor = WalletDescriptor {
            version: 1,
            instance_id: "11111111-1111-4111-8111-111111111111".into(),
            name: "Example Wallet".into(),
            instance_label: String::new(),
            icon: None,
            vendor: "example.wallet".into(),
            continuity_key: "11qYAYKxCrfVS_7TyWQHOg7hcvPapiMlrwIaaPcHURo".into(),
            endpoints: vec![EndpointRecord {
                id: "wire".into(),
                endpoint_type: "http-wire".into(),
                address: "http://localhost:3302".into(),
            }],
        };
        let origin = "https://app.example";
        let challenge = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8";

        let jcs = to_jcs_string(&json!({
            "origin": origin,
            "challenge": challenge,
            "descriptor": descriptor,
        }))
        .unwrap();
        let expected_jcs = r#"{"challenge":"AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8","descriptor":{"continuityKey":"11qYAYKxCrfVS_7TyWQHOg7hcvPapiMlrwIaaPcHURo","endpoints":[{"address":"http://localhost:3302","id":"wire","type":"http-wire"}],"instanceId":"11111111-1111-4111-8111-111111111111","instanceLabel":"","name":"Example Wallet","vendor":"example.wallet","version":1},"origin":"https://app.example"}"#;
        assert_eq!(jcs, expected_jcs);

        let proof = sign_descriptor_proof(origin, challenge, &descriptor, &seed).unwrap();
        assert_eq!(
            proof.signature,
            "QJK8mC5s_STpsfSIolI3SpWPFOaeICv5Tz49O42IhC6u6Go36Xqp0GwoDvilT4TVt7yd7KE57y7OUxE_FfqpDg"
        );
        verify_descriptor_proof(origin, challenge, &proof).unwrap();
        assert!(verify_descriptor_proof("https://other.example", challenge, &proof).is_err());
    }

    #[test]
    fn matches_official_brc185_confirmation_code_and_framing_vectors() {
        let h_bytes = hex::decode("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f").unwrap();
        let mut h = [0u8; 32];
        h.copy_from_slice(&h_bytes);
        let (digest, display) = confirmation_code_from_handshake_hash(&h);
        assert_eq!(
            hex::encode(digest),
            "f9fe8beb228344cce21e20c50aca893ac3f0a9b73c775402aa96636ac1e8ca27"
        );
        assert_eq!(display, "9420 8747");

        let req_id_vec = hex::decode("000102030405060708090a0b0c0d0e0f").unwrap();
        let mut req_id = [0u8; 16];
        req_id.copy_from_slice(&req_id_vec);
        let brc100_req = hex::decode("1c0b6170702e6578616d706c65").unwrap();
        let pt = build_record_plaintext(0x10, &req_id, brc100_req.len() as u32, 0, &brc100_req).unwrap();
        assert_eq!(
            hex::encode(pt),
            "10000102030405060708090a0b0c0d0e0f0000000d000000001c0b6170702e6578616d706c65"
        );

        let topic_vec = hex::decode("101112131415161718191a1b1c1d1e1f").unwrap();
        let mut topic = [0u8; 16];
        topic.copy_from_slice(&topic_vec);
        let aad = build_record_aad(&topic, 0, 0);
        assert_eq!(
            hex::encode(aad),
            "4252432d313835207265636f72642076310a101112131415161718191a1b1c1d1e1f000000000000000000"
        );
        assert_eq!(hex::encode(build_record_outer_header(0)), "020000000000000000");
    }

    #[test]
    fn rejects_duplicate_json_keys_and_invalid_origins() {
        assert!(parse_strict_json(br#"{"a":1,"a":2}"#).is_err());
        assert!(parse_strict_json(br#"{"nested":{"x":1,"x":2}}"#).is_err());
        assert!(parse_strict_json(br#"{"a":1,"b":2}"#).is_ok());

        assert_eq!(validate_web_origin("https://app.example"), Some("https://app.example".into()));
        assert_eq!(validate_web_origin("http://localhost:3000"), Some("http://localhost:3000".into()));
        assert_eq!(validate_web_origin("null"), None);
        assert_eq!(validate_web_origin("https://app.example/"), None);
        assert_eq!(validate_web_origin("https://app.example:443"), None);
        assert_eq!(validate_web_origin("https://user@app.example"), None);
        assert_eq!(validate_web_origin("https://app.example?x=1"), None);

        assert!(validate_loopback_host_header(Some("localhost:3321"), 3321, false).is_ok());
        assert!(validate_loopback_host_header(Some("127.0.0.1:3321"), 3321, false).is_ok());
        assert!(validate_loopback_host_header(Some("[::1]:3321"), 3321, false).is_ok());
        assert!(validate_loopback_host_header(Some("evil.example:3321"), 3321, false).is_err());
        assert!(!validate_loopback_host_header(Some("evil.example:3321"), 3321, false).unwrap_err().contains("evil.example"));
        assert!(validate_loopback_host_header(Some("127.0.0.01:3321"), 3321, false).is_err());
        assert!(validate_loopback_host_header(Some("localhost:9999"), 3321, false).is_err());
    }

    #[test]
    fn per_origin_continuity_persists_and_account_change_invalidates_bindings() {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-brc185-{stamp}"));
        let state = Brc185State::open(dir.clone());

        let id_a = state.identity_for_context("https://a.example");
        let id_b = state.identity_for_context("https://b.example");
        assert_ne!(id_a.instance_id, id_b.instance_id);
        assert_ne!(id_a.continuity_key, id_b.continuity_key);

        // Persists across restart.
        let reopened = Brc185State::open(dir.clone());
        let id_a2 = reopened.identity_for_context("https://a.example");
        assert_eq!(id_a.instance_id, id_a2.instance_id);
        assert_eq!(id_a.continuity_key, id_a2.continuity_key);

        // Bind epoch and verify RPC validation, account change invalidation, and no-rebind.
        let epoch = generate_uuid_v4();
        reopened.set_account_context(Some("acct-1".into()));
        reopened
            .bind_epoch("https://a.example", &epoch, &id_a2.instance_id, &id_a2.continuity_key)
            .unwrap();
        reopened
            .validate_rpc_binding("https://a.example", &epoch, &id_a2.instance_id, &id_a2.continuity_key)
            .unwrap();
        // Wrong origin fails.
        assert!(reopened
            .validate_rpc_binding("https://b.example", &epoch, &id_a2.instance_id, &id_a2.continuity_key)
            .is_err());
        // Account change invalidates epoch with cause account-changed.
        reopened.set_account_context(Some("acct-2".into()));
        let err = reopened
            .validate_rpc_binding("https://a.example", &epoch, &id_a2.instance_id, &id_a2.continuity_key)
            .unwrap_err();
        assert_eq!(err.code, "PROVIDER_CHANGED");
        assert_eq!(err.delivery, "not-sent");
        assert_eq!(err.cause.as_deref(), Some("account-changed"));
        // Retired epoch cannot be rebound.
        assert!(reopened
            .bind_epoch("https://a.example", &epoch, &id_a2.instance_id, &id_a2.continuity_key)
            .is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn validates_canonical_28_brc100_methods_and_pairing_invitations() {
        assert_eq!(BRC100_CANONICAL_METHODS.len(), 28);
        assert!(is_canonical_brc100_method("createAction"));
        assert!(is_canonical_brc100_method("getVersion"));
        assert!(!is_canonical_brc100_method("health"));
        assert!(!is_canonical_brc100_method("notAMethod"));

        let offer = PairingOffer {
            version: 1,
            topic: encode_b64url(&[0x11; 16]),
            relay: "wss://relay.example/v1".into(),
            wallet_token: encode_b64url(&[0x22; 32]),
            psk: encode_b64url(&[0x33; 32]),
            challenge: encode_b64url(&[0x44; 32]),
            origin: "https://app.example".into(),
            originator: "app.example".into(),
            mode: "client".into(),
            expires: 1_700_000_200,
            return_url: Some("https://app.example/callback?step=1".into()),
            return_state: encode_b64url(&[0x55; 16]),
        };
        let uri = encode_pairing_invitation(&offer).unwrap();
        assert!(uri.starts_with("brc-wallet://pair#"));
        let parsed = parse_pairing_invitation(&uri, 1_700_000_000).unwrap();
        assert_eq!(parsed, offer);

        // Expired invitation yields PAIRING_EXPIRED.
        let exp_err = parse_pairing_invitation(&uri, 1_700_000_200).unwrap_err();
        assert_eq!(exp_err.code, "PAIRING_EXPIRED");
        assert_eq!(exp_err.delivery, "not-sent");

        // >330 seconds in future yields PROTOCOL_ERROR.
        let future_err = parse_pairing_invitation(&uri, 1_699_999_800).unwrap_err();
        assert_eq!(future_err.code, "PROTOCOL_ERROR");

        // Non-wss relay or cross-origin returnUrl rejected.
        let mut bad_relay = offer.clone();
        bad_relay.relay = "https://relay.example/v1".into();
        assert_eq!(parse_pairing_invitation(&encode_pairing_invitation(&bad_relay).unwrap(), 1_700_000_000).unwrap_err().code, "PROTOCOL_ERROR");

        let mut bad_ret = offer.clone();
        bad_ret.return_url = Some("https://evil.example/cb".into());
        assert_eq!(parse_pairing_invitation(&encode_pairing_invitation(&bad_ret).unwrap(), 1_700_000_000).unwrap_err().code, "PROTOCOL_ERROR");
    }
}
