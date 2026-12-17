// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Trust-root, signed service directory, and first-party app identity certificate
//! commands (`handcash trust <whoami|sign-directory|sign-app-cert|verify>`).
//!
//! All signing talks exclusively to the running HandCash Desktop app over the local
//! BRC-100 HTTP bridge (`createSignature` with BRC-3 counterparty `anyone`) — this
//! module never reads vault keys from disk.

use crate::bridge::{BridgeClient, CliError};
use crate::config::RuntimeConfig;
use crate::output::{OutputFormat, Printer};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use handcash_primitives::encoding::sha256;
use handcash_primitives::keys::{verify_ecdsa_der, Counterparty, KeyDeriver, SecretKeyBytes};
use k256::ecdsa::signature::hazmat::PrehashVerifier;
use k256::ecdsa::{Signature as K256Signature, VerifyingKey};
use k256::PublicKey as K256PublicKey;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::io::{self, Read};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// Pinned HandCash trust-root public key (dedicated 6th derived Vault Account).
pub const PINNED_HANDCASH_ROOT_KEY: &str =
    "03e89e3d48736fb60577fb7f19f5d7e78317cb5dad64ba5148bf4bff9938b409e1";

/// Legacy HandCash handle certifier key (`HANDLE_CERTIFIERS[HOME_HANDLE_DOMAIN]`).
pub const LEGACY_HANDCASH_CERTIFIER_KEY: &str =
    "027bf8f661e41618907329e78a0460ffe4a9b3c59dbc9fda49ccb4e08317b7de55";

/// Logical service identifier for HandCash-hosted BRC-39 wallet history backup.
pub const HANDCASH_BACKUP_SERVICE_ID: &str = "handcash-brc39-backup";

/// Current default HTTPS endpoint for HandCash BRC-39 backup.
pub const DEFAULT_BACKUP_URL: &str = "https://brc-cloud.bcryderman.workers.dev";

/// BRC-3 protocol & key ID matching `src/wallet/handcashTrustRoot.ts`.
pub const HANDCASH_TRUST_ROOT_PROTOCOL: (u8, &str) = (2, "handcash trust root");
pub const HANDCASH_TRUST_ROOT_KEY_ID: &str = "1";

const KNOWN_FIRST_PARTY_CAPABILITIES: &[&str] = &[
    "migration",
    "handle-claim",
    "tx-bounce",
    "ops-admin",
];

const MAX_DOCUMENT_BYTES: usize = 32 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureScheme {
    Brc3,
    Compact,
    DirectDer,
}

impl SignatureScheme {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Brc3 => "brc3",
            Self::Compact => "compact",
            Self::DirectDer => "direct-der",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HistoryBackupServiceRecord {
    pub service_id: String,
    pub identity_key: String,
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fallback_urls: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ServiceDirectoryServices {
    pub history_backup: HistoryBackupServiceRecord,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RootKeyRotation {
    pub next_root_key: String,
    pub effective_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SignedServiceDirectory {
    pub v: u32,
    pub seq: u64,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    pub services: ServiceDirectoryServices,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub app_certifiers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub revoked_app_cert_serials: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_rotation: Option<RootKeyRotation>,
    pub signer: String,
    pub signature: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AppIdentityCertificate {
    pub v: u32,
    pub app_key: String,
    pub name: String,
    pub origins: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    pub issued_at: i64,
    pub expires_at: i64,
    pub serial_number: String,
    pub certifier: String,
    pub signature: String,
}

// Ordered helper structs guarantee JSON field order matches JS `JSON.stringify`
// in `src/wallet/serviceDirectory.ts` and `src/wallet/appIdentityCert.ts`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PreimageHistoryBackup<'a> {
    service_id: &'a str,
    identity_key: String,
    base_url: &'a str,
    fallback_urls: &'a [String],
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PreimageServices<'a> {
    history_backup: PreimageHistoryBackup<'a>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PreimageKeyRotation {
    next_root_key: String,
    effective_at: String,
}

/// Canonical UTF-8 preimage matching `serviceDirectoryPreimage` in `src/wallet/serviceDirectory.ts`.
pub fn service_directory_preimage(doc: &SignedServiceDirectory) -> String {
    let certifiers: Vec<String> = doc
        .app_certifiers
        .iter()
        .map(|k| k.to_ascii_lowercase())
        .collect();
    let key_rotation = doc.key_rotation.as_ref().map(|kr| PreimageKeyRotation {
        next_root_key: kr.next_root_key.to_ascii_lowercase(),
        effective_at: kr.effective_at.clone(),
    });
    let tuple = (
        "HandCash-service-directory-v1",
        doc.v,
        doc.seq,
        doc.updated_at.as_str(),
        doc.expires_at.as_deref().unwrap_or(""),
        PreimageServices {
            history_backup: PreimageHistoryBackup {
                service_id: doc.services.history_backup.service_id.as_str(),
                identity_key: doc.services.history_backup.identity_key.to_ascii_lowercase(),
                base_url: doc.services.history_backup.base_url.as_str(),
                fallback_urls: &doc.services.history_backup.fallback_urls,
            },
        },
        certifiers,
        &doc.revoked_app_cert_serials,
        key_rotation,
        doc.signer.to_ascii_lowercase(),
    );
    serde_json::to_string(&tuple).expect("service directory preimage serialization is infallible")
}

/// Canonical UTF-8 preimage matching `appCertPreimage` in `src/wallet/appIdentityCert.ts`.
pub fn app_cert_preimage(cert: &AppIdentityCertificate) -> String {
    let tuple = (
        "HandCash-app-cert-v1",
        cert.v,
        cert.app_key.to_ascii_lowercase(),
        cert.name.as_str(),
        &cert.origins,
        &cert.capabilities,
        cert.issued_at,
        cert.expires_at,
        cert.serial_number.as_str(),
        cert.certifier.to_ascii_lowercase(),
    );
    serde_json::to_string(&tuple).expect("app cert preimage serialization is infallible")
}

pub fn is_compressed_secp256k1_hex(raw: &str) -> bool {
    let s = raw.trim();
    if s.len() != 66 {
        return false;
    }
    let lower = s.to_ascii_lowercase();
    (lower.starts_with("02") || lower.starts_with("03"))
        && lower.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Strict HTTPS-only service base URL validation matching `normalizeHttpsServiceBaseUrl` in TS.
pub fn normalize_https_service_base_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed
            .bytes()
            .any(|b| b <= 0x1f || b == 0x7f || b.is_ascii_whitespace())
    {
        return None;
    }
    if trimmed.contains('?') || trimmed.contains('#') {
        return None;
    }
    let rest = if trimmed.len() >= 8 && trimmed[..8].eq_ignore_ascii_case("https://") {
        &trimmed[8..]
    } else {
        return None;
    };
    let (authority, path_raw) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let (host, port) = split_host_port(authority)?;
    if host.is_empty() {
        return None;
    }
    let origin = match port {
        Some(443) | None => format!("https://{}", host.to_ascii_lowercase()),
        Some(p) => format!("https://{}:{p}", host.to_ascii_lowercase()),
    };
    let clean_path = path_raw.trim_end_matches('/');
    if clean_path.is_empty() {
        Some(origin)
    } else {
        Some(format!("{origin}{clean_path}"))
    }
}

/// Canonicalize a serialized origin (`scheme://host[:port]`) matching `normalizeExactOrigin` in TS.
pub fn normalize_exact_origin(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.ends_with('/')
        || trimmed.contains('*')
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed
            .bytes()
            .any(|b| b <= 0x1f || b == 0x7f || b.is_ascii_whitespace())
    {
        return None;
    }
    let sep = trimmed.find("://")?;
    let scheme = trimmed[..sep].to_ascii_lowercase();
    let authority = &trimmed[sep + 3..];
    if authority.is_empty() || authority.contains('/') || authority.contains('@') {
        return None;
    }
    match scheme.as_str() {
        "https" | "http" => {
            let (host, port) = split_host_port(authority)?;
            if host.is_empty() || host.eq_ignore_ascii_case("null") {
                return None;
            }
            let default_port = if scheme == "https" { 443 } else { 80 };
            match port {
                Some(p) if p != default_port => {
                    Some(format!("{scheme}://{}:{p}", host.to_ascii_lowercase()))
                }
                _ => Some(format!("{scheme}://{}", host.to_ascii_lowercase())),
            }
        }
        "chrome-extension" | "moz-extension" | "safari-web-extension" => {
            Some(format!("{scheme}://{}", authority.to_ascii_lowercase()))
        }
        _ => None,
    }
}

fn split_host_port(authority: &str) -> Option<(&str, Option<u16>)> {
    if authority.starts_with('[') {
        let close = authority.find(']')?;
        let host = &authority[..=close];
        let tail = &authority[close + 1..];
        if tail.is_empty() {
            return Some((host, None));
        }
        let port_str = tail.strip_prefix(':')?;
        let port: u16 = port_str.parse().ok()?;
        return Some((host, Some(port)));
    }
    if let Some(colon) = authority.rfind(':') {
        let host = &authority[..colon];
        let port_str = &authority[colon + 1..];
        if host.contains(':') || host.is_empty() {
            return None;
        }
        let port: u16 = port_str.parse().ok()?;
        return Some((host, Some(port)));
    }
    Some((authority, None))
}

fn anyone_secret_key() -> SecretKeyBytes {
    let mut bytes = [0u8; 32];
    bytes[31] = 1;
    SecretKeyBytes::from_bytes(bytes).expect("scalar 1 is always valid")
}

/// Verify a BRC-3 DER, compact 64-byte secp256k1, or direct DER signature over UTF-8 `preimage`.
/// Matches `verifyTrustRootOrCompactSignature` in `src/wallet/handcashTrustRoot.ts`.
pub fn verify_trust_root_signature(
    pubkey_hex: &str,
    preimage: &str,
    sig_hex: &str,
) -> Option<SignatureScheme> {
    if !is_compressed_secp256k1_hex(pubkey_hex) {
        return None;
    }
    let trimmed_sig = sig_hex.trim();
    if trimmed_sig.is_empty() || !trimmed_sig.len().is_multiple_of(2) {
        return None;
    }
    let sig_bytes = hex::decode(trimmed_sig).ok()?;
    let pub_lower = pubkey_hex.trim().to_ascii_lowercase();
    let pub_bytes = hex::decode(&pub_lower).ok()?;
    let digest = sha256(preimage.as_bytes());

    // 1. Raw 64-byte compact secp256k1 signature (offline/delegated/creator keys).
    if sig_bytes.len() == 64 {
        if let (Ok(pk), Ok(sig)) = (
            K256PublicKey::from_sec1_bytes(&pub_bytes),
            K256Signature::from_slice(&sig_bytes),
        ) {
            let vk = VerifyingKey::from(&pk);
            let norm = sig.normalize_s().unwrap_or(sig);
            if vk.verify_prehash(&digest, &norm).is_ok() {
                return Some(SignatureScheme::Compact);
            }
        }
    }

    // 2. BRC-3 DER signature from HandCash Vault Account `createSignature`
    //    (`protocolID: [2, "handcash trust root"]`, `keyID: "1"`, `counterparty: "anyone"`).
    let deriver = KeyDeriver::new(anyone_secret_key());
    if deriver
        .verify_signature(
            HANDCASH_TRUST_ROOT_PROTOCOL,
            HANDCASH_TRUST_ROOT_KEY_ID,
            Counterparty::PublicKeyHex(pub_lower),
            false,
            Some(preimage.as_bytes()),
            None,
            &sig_bytes,
        )
        .unwrap_or(false)
    {
        return Some(SignatureScheme::Brc3);
    }

    // 3. Direct DER signature under raw `pubkey_hex`.
    if verify_ecdsa_der(&pub_bytes, &digest, &sig_bytes).unwrap_or(false) {
        return Some(SignatureScheme::DirectDer);
    }

    None
}

pub fn encode_base64url_json<T: Serialize>(value: &T) -> Result<String, CliError> {
    let json = serde_json::to_vec(value)
        .map_err(|e| CliError::runtime(format!("Failed to serialize JSON: {e}")))?;
    Ok(URL_SAFE_NO_PAD.encode(json))
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Format Unix epoch milliseconds as UTC ISO-8601 (`YYYY-MM-DDTHH:MM:SS.sssZ`).
pub fn format_utc_iso8601(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let millis = ms.rem_euclid(1000);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let hour = sod / 3600;
    let minute = (sod % 3600) / 60;
    let second = sod % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

fn format_utc_yyyymmdd(ms: i64) -> String {
    let days = ms.div_euclid(1000).div_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}{month:02}{day:02}")
}

// Howard Hinnant's Euclidean affine civil-from-days algorithm.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let d = day as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

/// Parse a UTC RFC-3339 / ISO-8601 timestamp (`YYYY-MM-DDTHH:MM:SS[.sss]Z`) into Unix ms.
pub fn parse_utc_iso8601_ms(raw: &str) -> Option<i64> {
    let s = raw.trim();
    let body = s.strip_suffix('Z').or_else(|| s.strip_suffix('z'))?;
    let (date_part, time_part) = body.split_once('T').or_else(|| body.split_once('t'))?;
    let mut dp = date_part.split('-');
    let year: i64 = dp.next()?.parse().ok()?;
    let month: u32 = dp.next()?.parse().ok()?;
    let day: u32 = dp.next()?.parse().ok()?;
    if dp.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let (hms, frac) = match time_part.split_once('.') {
        Some((a, b)) => (a, Some(b)),
        None => (time_part, None),
    };
    let mut tp = hms.split(':');
    let hour: i64 = tp.next()?.parse().ok()?;
    let minute: i64 = tp.next()?.parse().ok()?;
    let second: i64 = tp.next()?.parse().ok()?;
    if tp.next().is_some()
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=59).contains(&second)
    {
        return None;
    }
    let millis: i64 = match frac {
        None => 0,
        Some(f) if !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()) => {
            let mut padded = f.chars().take(3).collect::<String>();
            while padded.len() < 3 {
                padded.push('0');
            }
            padded.parse().ok()?
        }
        Some(_) => return None,
    };
    let days = days_from_civil(year, month, day);
    // Reject impossible calendar dates (e.g., 2025-02-29).
    if civil_from_days(days) != (year, month, day) {
        return None;
    }
    let secs = days * 86_400 + hour * 3600 + minute * 60 + second;
    Some(secs * 1000 + millis)
}

fn generate_serial(issued_at_ms: i64) -> String {
    let mut buf = [0u8; 4];
    rand::rngs::OsRng.fill_bytes(&mut buf);
    format!("hc-{}-{}", format_utc_yyyymmdd(issued_at_ms), hex::encode(buf))
}

fn is_pinned_root_key(key: &str) -> bool {
    let lower = key.trim().to_ascii_lowercase();
    lower == PINNED_HANDCASH_ROOT_KEY || lower == LEGACY_HANDCASH_CERTIFIER_KEY
}

fn next_flag_value<'a>(args: &'a [String], i: usize, flag: &str) -> Result<&'a str, CliError> {
    args.get(i + 1)
        .map(String::as_str)
        .ok_or_else(|| CliError::usage(format!("Missing value for {flag}")))
}

fn build_bridge_client(cfg: &RuntimeConfig) -> Result<BridgeClient, CliError> {
    BridgeClient::new(&cfg.bridge_url, &cfg.origin, cfg.timeout_secs, cfg.verbose)
}

fn ensure_expected_signer(
    client: &BridgeClient,
    expected_signer: Option<&str>,
    allow_any_signer: bool,
) -> Result<String, CliError> {
    let active = client.get_identity_key()?.trim().to_ascii_lowercase();
    if !is_compressed_secp256k1_hex(&active) {
        return Err(CliError::runtime(format!(
            "Bridge /getPublicKey returned invalid identity key: {active}"
        )));
    }
    if !allow_any_signer {
        let expected = expected_signer
            .unwrap_or(PINNED_HANDCASH_ROOT_KEY)
            .trim()
            .to_ascii_lowercase();
        if !is_compressed_secp256k1_hex(&expected) {
            return Err(CliError::usage(format!(
                "Invalid --expected-signer '{expected}': expected 66-hex compressed secp256k1 key"
            )));
        }
        if active != expected {
            return Err(CliError {
                exit_code: crate::bridge::ExitCode::Error,
                message: format!(
                    "Active HandCash Desktop account is {active}, expected {expected}."
                ),
                hint: Some(
                    "Switch HandCash Desktop to your 6th derived Vault Account (or pass --allow-any-signer)."
                        .to_string(),
                ),
            });
        }
    }
    Ok(active)
}

fn brc3_sign_preimage_via_bridge(
    client: &BridgeClient,
    preimage: &str,
    signer_key: &str,
) -> Result<String, CliError> {
    let data: Vec<u8> = preimage.as_bytes().to_vec();
    let res = client.call(
        "createSignature",
        json!({
            "data": data,
            "protocolID": [HANDCASH_TRUST_ROOT_PROTOCOL.0, HANDCASH_TRUST_ROOT_PROTOCOL.1],
            "keyID": HANDCASH_TRUST_ROOT_KEY_ID,
            "counterparty": "anyone",
        }),
    )?;
    let arr = res
        .get("signature")
        .and_then(Value::as_array)
        .ok_or_else(|| CliError::runtime("Bridge /createSignature response missing signature byte array"))?;
    if arr.is_empty() {
        return Err(CliError::runtime("Bridge /createSignature returned empty signature"));
    }
    let mut sig_bytes = Vec::with_capacity(arr.len());
    for v in arr {
        let n = v
            .as_u64()
            .and_then(|x| u8::try_from(x).ok())
            .ok_or_else(|| CliError::runtime("Bridge /createSignature returned non-byte value"))?;
        sig_bytes.push(n);
    }
    let sig_hex = hex::encode(&sig_bytes);
    let scheme = verify_trust_root_signature(signer_key, preimage, &sig_hex);
    if scheme != Some(SignatureScheme::Brc3) {
        return Err(CliError::runtime(
            "Self-verification failed: bridge signature did not verify as BRC-3 against active identity key.",
        ));
    }
    Ok(sig_hex)
}

fn write_json_file<T: Serialize>(out_path: &str, value: &T) -> Result<(), CliError> {
    let p = Path::new(out_path);
    if let Some(parent) = p.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| CliError::runtime(format!("Failed to create directory for {out_path}: {e}")))?;
        }
    }
    let mut serialized = serde_json::to_string_pretty(value)
        .map_err(|e| CliError::runtime(format!("Failed to serialize JSON: {e}")))?;
    serialized.push('\n');
    fs::write(p, serialized)
        .map_err(|e| CliError::runtime(format!("Failed to write {out_path}: {e}")))
}

pub fn run_trust(args: &[String], cfg: &RuntimeConfig, printer: Printer) -> Result<(), CliError> {
    let sub = args.first().map(String::as_str).ok_or_else(|| {
        CliError::usage("Usage: handcash trust <whoami|sign-directory|sign-app-cert|verify> [flags]")
    })?;
    let rest = &args[1..];
    match sub {
        "whoami" => run_whoami(rest, cfg, printer),
        "sign-directory" | "directory" => run_sign_directory(rest, cfg, printer),
        "sign-app-cert" | "app-cert" => run_sign_app_cert(rest, cfg, printer),
        "verify" => run_verify(rest, printer),
        other => Err(CliError::usage(format!(
            "Unknown trust subcommand '{other}'. Expected: whoami, sign-directory, sign-app-cert, verify"
        ))),
    }
}

fn run_whoami(args: &[String], cfg: &RuntimeConfig, printer: Printer) -> Result<(), CliError> {
    let mut expected_signer: Option<String> = None;
    let mut strict = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--expected-signer" => {
                expected_signer = Some(next_flag_value(args, i, "--expected-signer")?.to_string());
                i += 2;
            }
            "--strict" => {
                strict = true;
                i += 1;
            }
            other => {
                return Err(CliError::usage(format!("Unknown flag '{other}' for trust whoami")));
            }
        }
    }
    let expected = expected_signer
        .as_deref()
        .unwrap_or(PINNED_HANDCASH_ROOT_KEY)
        .trim()
        .to_ascii_lowercase();
    if !is_compressed_secp256k1_hex(&expected) {
        return Err(CliError::usage(format!(
            "Invalid --expected-signer '{expected}': expected 66-hex compressed secp256k1 key"
        )));
    }

    let client = build_bridge_client(cfg)?;
    let active = client.get_identity_key()?.trim().to_ascii_lowercase();
    let matched = active == expected;

    if printer.is_json() {
        printer.print_json(&json!({
            "activeIdentityKey": active,
            "pinnedRootKey": expected,
            "matched": matched,
            "protocol": [HANDCASH_TRUST_ROOT_PROTOCOL.0, HANDCASH_TRUST_ROOT_PROTOCOL.1],
            "keyId": HANDCASH_TRUST_ROOT_KEY_ID,
        }));
    } else {
        let status = if matched {
            printer.badge_ok("matched (ready to sign)")
        } else {
            printer.badge_warn("mismatch — switch to your 6th derived Vault Account")
        };
        printer.kv_card(
            "Trust Root Account",
            &[
                ("Active Key", printer.abbreviate(&active, 16, 12)),
                ("Pinned Root", printer.abbreviate(&expected, 16, 12)),
                ("Status", status),
                ("Protocol", format!("[2, '{}'] / {}", HANDCASH_TRUST_ROOT_PROTOCOL.1, HANDCASH_TRUST_ROOT_KEY_ID)),
            ],
        );
    }

    if strict && !matched {
        return Err(CliError {
            exit_code: crate::bridge::ExitCode::Error,
            message: format!("Active account {active} does not match expected root key {expected}"),
            hint: Some("Switch HandCash Desktop to your 6th derived Vault Account and retry.".to_string()),
        });
    }
    Ok(())
}

#[derive(Debug, Default)]
pub struct SignDirectoryArgs {
    pub seq: u64,
    pub backup_url: String,
    pub fallback_urls: Vec<String>,
    pub backup_identity_key: Option<String>,
    pub app_certifiers: Vec<String>,
    pub revoked_serials: Vec<String>,
    pub next_root_key: Option<String>,
    pub rotation_effective_at: Option<String>,
    pub updated_at: Option<String>,
    pub expires_days: Option<u64>,
    pub expected_signer: Option<String>,
    pub allow_any_signer: bool,
    pub out_path: Option<String>,
    pub show_header: bool,
    pub header_only: bool,
}

pub fn build_unsigned_service_directory(
    opts: &SignDirectoryArgs,
    signer_key: &str,
) -> Result<SignedServiceDirectory, CliError> {
    if opts.seq < 1 {
        return Err(CliError::usage("--seq must be an integer >= 1"));
    }
    let base_url = normalize_https_service_base_url(&opts.backup_url).ok_or_else(|| {
        CliError::usage(format!(
            "Invalid --backup-url '{}': must be a strict https:// URL without query/fragment/credentials",
            opts.backup_url
        ))
    })?;
    let mut fallback_urls = Vec::new();
    for raw in &opts.fallback_urls {
        let norm = normalize_https_service_base_url(raw).ok_or_else(|| {
            CliError::usage(format!("Invalid --fallback-url '{raw}': must be a strict https:// URL"))
        })?;
        if norm != base_url && !fallback_urls.contains(&norm) {
            fallback_urls.push(norm);
        }
    }
    if fallback_urls.len() > 8 {
        return Err(CliError::usage("At most 8 --fallback-url values are allowed"));
    }
    let backup_identity_key = opts
        .backup_identity_key
        .as_deref()
        .unwrap_or(signer_key)
        .trim()
        .to_ascii_lowercase();
    if !is_compressed_secp256k1_hex(&backup_identity_key) {
        return Err(CliError::usage(format!(
            "Invalid --backup-identity-key '{backup_identity_key}': expected 66-hex compressed secp256k1 key"
        )));
    }
    let mut app_certifiers = Vec::new();
    for raw in &opts.app_certifiers {
        if !is_compressed_secp256k1_hex(raw) {
            return Err(CliError::usage(format!("Invalid --app-certifier '{raw}'")));
        }
        let lower = raw.trim().to_ascii_lowercase();
        if !app_certifiers.contains(&lower) {
            app_certifiers.push(lower);
        }
    }
    if app_certifiers.len() > 16 {
        return Err(CliError::usage("At most 16 --app-certifier keys are allowed"));
    }
    let mut revoked_app_cert_serials = Vec::new();
    for raw in &opts.revoked_serials {
        let s = raw.trim().to_string();
        if s.is_empty() || s.len() > 128 {
            return Err(CliError::usage(format!("Invalid --revoke serial '{raw}'")));
        }
        if !revoked_app_cert_serials.contains(&s) {
            revoked_app_cert_serials.push(s);
        }
    }
    if revoked_app_cert_serials.len() > 256 {
        return Err(CliError::usage("At most 256 --revoke serials are allowed"));
    }
    let key_rotation = if let Some(next_key) = &opts.next_root_key {
        if !is_compressed_secp256k1_hex(next_key) {
            return Err(CliError::usage(format!("Invalid --next-root-key '{next_key}'")));
        }
        let effective_at = opts
            .rotation_effective_at
            .clone()
            .unwrap_or_else(|| format_utc_iso8601(now_unix_ms()));
        if parse_utc_iso8601_ms(&effective_at).is_none() {
            return Err(CliError::usage(format!(
                "Invalid --rotation-effective-at '{effective_at}': expected UTC ISO-8601 (YYYY-MM-DDTHH:MM:SSZ)"
            )));
        }
        Some(RootKeyRotation {
            next_root_key: next_key.trim().to_ascii_lowercase(),
            effective_at,
        })
    } else {
        None
    };
    let updated_at = opts
        .updated_at
        .clone()
        .unwrap_or_else(|| format_utc_iso8601(now_unix_ms()));
    let updated_ms = parse_utc_iso8601_ms(&updated_at).ok_or_else(|| {
        CliError::usage(format!(
            "Invalid --updated-at '{updated_at}': expected UTC ISO-8601 (YYYY-MM-DDTHH:MM:SSZ)"
        ))
    })?;
    let expires_at = match opts.expires_days {
        Some(0) => return Err(CliError::usage("--expires-days must be >= 1")),
        Some(days) => {
            let delta = (days as i64)
                .checked_mul(86_400_000)
                .ok_or_else(|| CliError::usage("--expires-days overflow"))?;
            Some(format_utc_iso8601(updated_ms + delta))
        }
        None => None,
    };
    Ok(SignedServiceDirectory {
        v: 1,
        seq: opts.seq,
        updated_at,
        expires_at,
        services: ServiceDirectoryServices {
            history_backup: HistoryBackupServiceRecord {
                service_id: HANDCASH_BACKUP_SERVICE_ID.to_string(),
                identity_key: backup_identity_key,
                base_url,
                fallback_urls,
            },
        },
        app_certifiers,
        revoked_app_cert_serials,
        key_rotation,
        signer: signer_key.trim().to_ascii_lowercase(),
        signature: String::new(),
    })
}

pub fn sign_service_directory_via_bridge(
    client: &BridgeClient,
    opts: &SignDirectoryArgs,
) -> Result<SignedServiceDirectory, CliError> {
    let signer = ensure_expected_signer(client, opts.expected_signer.as_deref(), opts.allow_any_signer)?;
    let mut doc = build_unsigned_service_directory(opts, &signer)?;
    let preimage = service_directory_preimage(&doc);
    doc.signature = brc3_sign_preimage_via_bridge(client, &preimage, &signer)?;
    Ok(doc)
}

fn run_sign_directory(args: &[String], cfg: &RuntimeConfig, printer: Printer) -> Result<(), CliError> {
    let mut opts = SignDirectoryArgs {
        seq: 1,
        backup_url: DEFAULT_BACKUP_URL.to_string(),
        ..SignDirectoryArgs::default()
    };
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--seq" => {
                let v = next_flag_value(args, i, "--seq")?;
                opts.seq = v
                    .parse()
                    .map_err(|_| CliError::usage(format!("Invalid --seq '{v}'")))?;
                i += 2;
            }
            "--backup-url" => {
                opts.backup_url = next_flag_value(args, i, "--backup-url")?.to_string();
                i += 2;
            }
            "--fallback-url" => {
                opts.fallback_urls.push(next_flag_value(args, i, "--fallback-url")?.to_string());
                i += 2;
            }
            "--backup-identity-key" => {
                opts.backup_identity_key = Some(next_flag_value(args, i, "--backup-identity-key")?.to_string());
                i += 2;
            }
            "--app-certifier" => {
                opts.app_certifiers.push(next_flag_value(args, i, "--app-certifier")?.to_string());
                i += 2;
            }
            "--revoke" => {
                opts.revoked_serials.push(next_flag_value(args, i, "--revoke")?.to_string());
                i += 2;
            }
            "--next-root-key" => {
                opts.next_root_key = Some(next_flag_value(args, i, "--next-root-key")?.to_string());
                i += 2;
            }
            "--rotation-effective-at" => {
                opts.rotation_effective_at = Some(next_flag_value(args, i, "--rotation-effective-at")?.to_string());
                i += 2;
            }
            "--updated-at" => {
                opts.updated_at = Some(next_flag_value(args, i, "--updated-at")?.to_string());
                i += 2;
            }
            "--expires-days" => {
                let v = next_flag_value(args, i, "--expires-days")?;
                opts.expires_days = Some(
                    v.parse()
                        .map_err(|_| CliError::usage(format!("Invalid --expires-days '{v}'")))?,
                );
                i += 2;
            }
            "--expected-signer" => {
                opts.expected_signer = Some(next_flag_value(args, i, "--expected-signer")?.to_string());
                i += 2;
            }
            "--allow-any-signer" => {
                opts.allow_any_signer = true;
                i += 1;
            }
            "--out" => {
                opts.out_path = Some(next_flag_value(args, i, "--out")?.to_string());
                i += 2;
            }
            "--header" => {
                opts.show_header = true;
                i += 1;
            }
            "--header-only" => {
                opts.header_only = true;
                i += 1;
            }
            other => {
                return Err(CliError::usage(format!("Unknown flag '{other}' for trust sign-directory")));
            }
        }
    }

    let client = build_bridge_client(cfg)?;
    let signed = sign_service_directory_via_bridge(&client, &opts)?;
    if let Some(ref out_path) = opts.out_path {
        write_json_file(out_path, &signed)?;
    }
    let header_val = if opts.show_header || opts.header_only {
        Some(encode_base64url_json(&signed)?)
    } else {
        None
    };

    if opts.header_only {
        println!("{}", header_val.unwrap_or_default());
        return Ok(());
    }
    if printer.is_json() {
        printer.print_json(&signed);
        if let Some(hdr) = header_val {
            eprintln!("X-HandCash-Service-Directory: {hdr}");
        }
        return Ok(());
    }

    let mut rows = vec![
        ("Sequence", signed.seq.to_string()),
        ("Signer", printer.abbreviate(&signed.signer, 16, 12)),
        ("Backup URL", signed.services.history_backup.base_url.clone()),
        ("Updated At", signed.updated_at.clone()),
        ("Scheme", "brc3".to_string()),
        ("Signature", printer.abbreviate(&signed.signature, 16, 12)),
    ];
    if !signed.services.history_backup.fallback_urls.is_empty() {
        rows.push(("Fallbacks", signed.services.history_backup.fallback_urls.join(", ")));
    }
    if !signed.app_certifiers.is_empty() {
        rows.push(("App Certifiers", signed.app_certifiers.len().to_string()));
    }
    if let Some(ref path) = opts.out_path {
        rows.push(("Written", path.clone()));
    }
    if let Some(hdr) = header_val {
        rows.push(("Header", hdr));
    }
    printer.kv_card("Signed Service Directory", &rows);
    Ok(())
}

#[derive(Debug, Default)]
pub struct SignAppCertArgs {
    pub app_key: String,
    pub name: String,
    pub origins: Vec<String>,
    pub capabilities: Vec<String>,
    pub serial: Option<String>,
    pub issued_at: Option<i64>,
    pub expires_at: Option<i64>,
    pub expires_days: Option<u64>,
    pub expected_signer: Option<String>,
    pub allow_any_signer: bool,
    pub out_path: Option<String>,
    pub show_header: bool,
    pub header_only: bool,
}

pub fn build_unsigned_app_cert(
    opts: &SignAppCertArgs,
    certifier_key: &str,
) -> Result<AppIdentityCertificate, CliError> {
    if !is_compressed_secp256k1_hex(&opts.app_key) {
        return Err(CliError::usage(format!(
            "Invalid --app-key '{}': expected 66-hex compressed secp256k1 key",
            opts.app_key
        )));
    }
    let name = opts.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 80 {
        return Err(CliError::usage("Invalid --name: required, 1..=80 characters"));
    }
    let mut origins = Vec::new();
    for raw in &opts.origins {
        let norm = normalize_exact_origin(raw).ok_or_else(|| {
            CliError::usage(format!(
                "Invalid --origin '{raw}': must be an exact origin without wildcards or path"
            ))
        })?;
        if !origins.contains(&norm) {
            origins.push(norm);
        }
    }
    if origins.len() > 32 {
        return Err(CliError::usage("At most 32 --origin values are allowed"));
    }
    let mut capabilities = Vec::new();
    for raw in &opts.capabilities {
        let cap = raw.trim().to_string();
        if !KNOWN_FIRST_PARTY_CAPABILITIES.contains(&cap.as_str()) {
            return Err(CliError::usage(format!(
                "Unknown --capability '{cap}' (allowed: {})",
                KNOWN_FIRST_PARTY_CAPABILITIES.join(", ")
            )));
        }
        if !capabilities.contains(&cap) {
            capabilities.push(cap);
        }
    }
    let issued_at = opts.issued_at.unwrap_or_else(now_unix_ms);
    let expires_at = match (opts.expires_at, opts.expires_days) {
        (Some(ts), _) => ts,
        (None, Some(0)) => return Err(CliError::usage("--expires-days must be >= 1")),
        (None, Some(days)) => issued_at
            .checked_add((days as i64).saturating_mul(86_400_000))
            .ok_or_else(|| CliError::usage("--expires-days overflow"))?,
        (None, None) => issued_at + 365 * 86_400_000,
    };
    if expires_at <= issued_at {
        return Err(CliError::usage("Certificate expiry must be greater than issuedAt"));
    }
    let serial_number = match &opts.serial {
        Some(s) => {
            let trimmed = s.trim().to_string();
            if trimmed.is_empty() || trimmed.len() > 128 {
                return Err(CliError::usage("Invalid --serial: must be 1..=128 characters"));
            }
            trimmed
        }
        None => generate_serial(issued_at),
    };
    Ok(AppIdentityCertificate {
        v: 1,
        app_key: opts.app_key.trim().to_ascii_lowercase(),
        name,
        origins,
        capabilities,
        issued_at,
        expires_at,
        serial_number,
        certifier: certifier_key.trim().to_ascii_lowercase(),
        signature: String::new(),
    })
}

pub fn sign_app_cert_via_bridge(
    client: &BridgeClient,
    opts: &SignAppCertArgs,
) -> Result<AppIdentityCertificate, CliError> {
    let certifier = ensure_expected_signer(client, opts.expected_signer.as_deref(), opts.allow_any_signer)?;
    let mut cert = build_unsigned_app_cert(opts, &certifier)?;
    let preimage = app_cert_preimage(&cert);
    cert.signature = brc3_sign_preimage_via_bridge(client, &preimage, &certifier)?;
    Ok(cert)
}

fn run_sign_app_cert(args: &[String], cfg: &RuntimeConfig, printer: Printer) -> Result<(), CliError> {
    let mut opts = SignAppCertArgs::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--app-key" => {
                opts.app_key = next_flag_value(args, i, "--app-key")?.to_string();
                i += 2;
            }
            "--name" => {
                opts.name = next_flag_value(args, i, "--name")?.to_string();
                i += 2;
            }
            "--origin" => {
                opts.origins.push(next_flag_value(args, i, "--origin")?.to_string());
                i += 2;
            }
            "--capability" => {
                opts.capabilities.push(next_flag_value(args, i, "--capability")?.to_string());
                i += 2;
            }
            "--serial" => {
                opts.serial = Some(next_flag_value(args, i, "--serial")?.to_string());
                i += 2;
            }
            "--issued-at" => {
                let v = next_flag_value(args, i, "--issued-at")?;
                opts.issued_at = Some(
                    v.parse()
                        .map_err(|_| CliError::usage(format!("Invalid --issued-at '{v}'")))?,
                );
                i += 2;
            }
            "--expires-at" => {
                let v = next_flag_value(args, i, "--expires-at")?;
                opts.expires_at = Some(
                    v.parse()
                        .map_err(|_| CliError::usage(format!("Invalid --expires-at '{v}'")))?,
                );
                i += 2;
            }
            "--expires-days" => {
                let v = next_flag_value(args, i, "--expires-days")?;
                opts.expires_days = Some(
                    v.parse()
                        .map_err(|_| CliError::usage(format!("Invalid --expires-days '{v}'")))?,
                );
                i += 2;
            }
            "--expected-signer" => {
                opts.expected_signer = Some(next_flag_value(args, i, "--expected-signer")?.to_string());
                i += 2;
            }
            "--allow-any-signer" => {
                opts.allow_any_signer = true;
                i += 1;
            }
            "--out" => {
                opts.out_path = Some(next_flag_value(args, i, "--out")?.to_string());
                i += 2;
            }
            "--header" => {
                opts.show_header = true;
                i += 1;
            }
            "--header-only" => {
                opts.header_only = true;
                i += 1;
            }
            other => {
                return Err(CliError::usage(format!("Unknown flag '{other}' for trust sign-app-cert")));
            }
        }
    }

    if opts.app_key.is_empty() || opts.name.is_empty() {
        return Err(CliError::usage(
            "Usage: handcash trust sign-app-cert --app-key <HEX> --name <NAME> [--origin URL]... [--capability CAP]...",
        ));
    }

    let client = build_bridge_client(cfg)?;
    let signed = sign_app_cert_via_bridge(&client, &opts)?;
    if let Some(ref out_path) = opts.out_path {
        write_json_file(out_path, &signed)?;
    }
    let header_val = encode_base64url_json(&signed)?;

    if opts.header_only {
        println!("{header_val}");
        return Ok(());
    }
    if printer.is_json() {
        printer.print_json(&signed);
        if opts.show_header {
            eprintln!("X-HandCash-App-Cert: {header_val}");
        }
        return Ok(());
    }

    let mut rows = vec![
        ("Serial", signed.serial_number.clone()),
        ("Name", signed.name.clone()),
        ("App Key", printer.abbreviate(&signed.app_key, 16, 12)),
        ("Certifier", printer.abbreviate(&signed.certifier, 16, 12)),
        ("Origins", if signed.origins.is_empty() { "(none — live handshake only)".to_string() } else { signed.origins.join(", ") }),
        ("Capabilities", if signed.capabilities.is_empty() { "(none)".to_string() } else { signed.capabilities.join(", ") }),
        ("Expires At", format_utc_iso8601(signed.expires_at)),
        ("Scheme", "brc3".to_string()),
    ];
    if let Some(ref path) = opts.out_path {
        rows.push(("Written", path.clone()));
    }
    if opts.show_header || printer.format == OutputFormat::Plain {
        rows.push(("Header", header_val));
    }
    printer.kv_card("Signed App Identity Certificate", &rows);
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedDocumentSummary {
    pub kind: &'static str,
    pub signer: String,
    pub scheme: SignatureScheme,
    pub pinned_root: bool,
    pub detail_label: String,
    pub detail_value: String,
}

pub fn decode_json_or_base64url(raw: &str) -> Result<Value, CliError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CliError::usage("Empty input document"));
    }
    if trimmed.len() > MAX_DOCUMENT_BYTES * 2 {
        return Err(CliError::usage("Document exceeds maximum allowed size"));
    }
    if trimmed.starts_with('{') {
        return serde_json::from_str(trimmed)
            .map_err(|e| CliError::runtime(format!("Invalid JSON document: {e}")));
    }
    let stripped = trimmed.trim_end_matches('=');
    let decoded = URL_SAFE_NO_PAD
        .decode(stripped)
        .map_err(|e| CliError::runtime(format!("Input is neither JSON nor valid base64url: {e}")))?;
    serde_json::from_slice(&decoded)
        .map_err(|e| CliError::runtime(format!("Decoded base64url payload is not valid JSON: {e}")))
}

pub fn verify_document_value(
    value: &Value,
    expected_signer: Option<&str>,
) -> Result<VerifiedDocumentSummary, CliError> {
    let expected_lower = match expected_signer {
        Some(k) => {
            if !is_compressed_secp256k1_hex(k) {
                return Err(CliError::usage(format!(
                    "Invalid --expected-signer '{k}': expected 66-hex compressed secp256k1 key"
                )));
            }
            Some(k.trim().to_ascii_lowercase())
        }
        None => None,
    };

    let is_directory = value
        .get("services")
        .and_then(|s| s.get("historyBackup"))
        .is_some();
    let is_app_cert = value.get("appKey").is_some() && value.get("certifier").is_some();

    if is_directory {
        let doc: SignedServiceDirectory = serde_json::from_value(value.clone())
            .map_err(|e| CliError::runtime(format!("Malformed service directory: {e}")))?;
        if doc.v != 1 || doc.seq < 1 {
            return Err(CliError::runtime("Invalid service directory version or seq"));
        }
        if doc.services.history_backup.service_id != HANDCASH_BACKUP_SERVICE_ID {
            return Err(CliError::runtime("Unexpected historyBackup.serviceId"));
        }
        if normalize_https_service_base_url(&doc.services.history_backup.base_url).is_none() {
            return Err(CliError::runtime("Invalid non-HTTPS historyBackup.baseUrl"));
        }
        for fb in &doc.services.history_backup.fallback_urls {
            if normalize_https_service_base_url(fb).is_none() {
                return Err(CliError::runtime(format!("Invalid non-HTTPS fallbackUrl '{fb}'")));
            }
        }
        let signer = doc.signer.trim().to_ascii_lowercase();
        if let Some(ref exp) = expected_lower {
            if &signer != exp {
                return Err(CliError::runtime(format!(
                    "Signer mismatch: document signed by {signer}, expected {exp}"
                )));
            }
        }
        let preimage = service_directory_preimage(&doc);
        let scheme = verify_trust_root_signature(&signer, &preimage, &doc.signature).ok_or_else(|| {
            CliError::runtime("Service directory signature verification FAILED")
        })?;
        return Ok(VerifiedDocumentSummary {
            kind: "service-directory",
            pinned_root: is_pinned_root_key(&signer),
            signer,
            scheme,
            detail_label: "Sequence / Backup URL".to_string(),
            detail_value: format!("seq={} ({})", doc.seq, doc.services.history_backup.base_url),
        });
    }

    if is_app_cert {
        let cert: AppIdentityCertificate = serde_json::from_value(value.clone())
            .map_err(|e| CliError::runtime(format!("Malformed app identity certificate: {e}")))?;
        if cert.v != 1 || cert.expires_at <= cert.issued_at {
            return Err(CliError::runtime("Invalid app certificate version or timestamps"));
        }
        if !is_compressed_secp256k1_hex(&cert.app_key) {
            return Err(CliError::runtime("Malformed appKey in app certificate"));
        }
        for o in &cert.origins {
            if normalize_exact_origin(o).is_none() {
                return Err(CliError::runtime(format!("Invalid origin '{o}' in app certificate")));
            }
        }
        let certifier = cert.certifier.trim().to_ascii_lowercase();
        if let Some(ref exp) = expected_lower {
            if &certifier != exp {
                return Err(CliError::runtime(format!(
                    "Certifier mismatch: certificate signed by {certifier}, expected {exp}"
                )));
            }
        }
        let preimage = app_cert_preimage(&cert);
        let scheme = verify_trust_root_signature(&certifier, &preimage, &cert.signature)
            .ok_or_else(|| CliError::runtime("App certificate signature verification FAILED"))?;
        return Ok(VerifiedDocumentSummary {
            kind: "app-cert",
            pinned_root: is_pinned_root_key(&certifier),
            signer: certifier,
            scheme,
            detail_label: "Serial / Name".to_string(),
            detail_value: format!("{} ({})", cert.serial_number, cert.name),
        });
    }

    Err(CliError::runtime(
        "Unrecognized document: expected a HandCash service directory or app identity certificate",
    ))
}

fn run_verify(args: &[String], printer: Printer) -> Result<(), CliError> {
    let mut target: Option<String> = None;
    let mut expected_signer: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--expected-signer" => {
                expected_signer = Some(next_flag_value(args, i, "--expected-signer")?.to_string());
                i += 2;
            }
            other if other.starts_with('-') && other != "-" => {
                return Err(CliError::usage(format!("Unknown flag '{other}' for trust verify")));
            }
            pos => {
                if target.is_some() {
                    return Err(CliError::usage("Usage: handcash trust verify <file|-> [--expected-signer KEY]"));
                }
                target = Some(pos.to_string());
                i += 1;
            }
        }
    }
    let path = target.ok_or_else(|| {
        CliError::usage("Usage: handcash trust verify <file|-> [--expected-signer KEY]")
    })?;
    let raw = if path == "-" {
        let mut buf = String::new();
        io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| CliError::runtime(format!("Failed to read stdin: {e}")))?;
        buf
    } else {
        fs::read_to_string(&path)
            .map_err(|e| CliError::runtime(format!("Failed to read {path}: {e}")))?
    };

    let value = decode_json_or_base64url(&raw)?;
    let summary = verify_document_value(&value, expected_signer.as_deref())?;

    if printer.is_json() {
        printer.print_json(&json!({
            "valid": true,
            "kind": summary.kind,
            "signer": summary.signer,
            "scheme": summary.scheme.as_str(),
            "pinnedRoot": summary.pinned_root,
            "detail": summary.detail_value,
        }));
    } else {
        let trust_badge = if summary.pinned_root {
            printer.badge_ok("pinned HandCash root")
        } else {
            printer.badge_warn("valid signature (non-pinned key)")
        };
        printer.kv_card(
            "Trust Verification",
            &[
                ("Status", printer.badge_ok("valid")),
                ("Kind", summary.kind.to_string()),
                ("Scheme", summary.scheme.as_str().to_string()),
                ("Signer", printer.abbreviate(&summary.signer, 16, 12)),
                ("Trust", trust_badge),
                (summary.detail_label.as_str(), summary.detail_value),
            ],
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use handcash_primitives::keys::sign_ecdsa_der;
    use k256::ecdsa::signature::hazmat::PrehashSigner;
    use k256::ecdsa::SigningKey;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    fn spawn_brc3_mock_bridge(root_priv_hex: &str, expected_requests: usize) -> (String, String) {
        let priv_key = SecretKeyBytes::from_hex(root_priv_hex).unwrap();
        let pub_hex = priv_key.public_key_hex().unwrap();
        let deriver = KeyDeriver::new(priv_key);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let pub_clone = pub_hex.clone();

        thread::spawn(move || {
            for _ in 0..expected_requests {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buf = vec![0u8; 65536];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req_str = String::from_utf8_lossy(&buf[..n]);
                let first_line = req_str.lines().next().unwrap_or("");
                let body_str = req_str.split("\r\n\r\n").nth(1).unwrap_or("{}");
                let body: Value = serde_json::from_str(body_str).unwrap_or_else(|_| json!({}));

                let resp_body = if first_line.contains("/getPublicKey") {
                    json!({ "publicKey": pub_clone }).to_string()
                } else if first_line.contains("/createSignature") {
                    let data: Vec<u8> = body["data"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|v| v.as_u64().unwrap() as u8)
                        .collect();
                    let level = body["protocolID"][0].as_u64().unwrap() as u8;
                    let proto = body["protocolID"][1].as_str().unwrap();
                    let key_id = body["keyID"].as_str().unwrap();
                    let cp = Counterparty::parse(body["counterparty"].as_str(), false);
                    let sig = deriver
                        .create_signature((level, proto), key_id, cp, Some(&data), None)
                        .unwrap();
                    json!({ "signature": sig }).to_string()
                } else {
                    json!({ "status": "error", "description": "unsupported" }).to_string()
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                    resp_body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        (format!("http://{addr}"), pub_hex)
    }

    #[test]
    fn service_directory_preimage_matches_ts_json_stringify_exact_key_order() {
        let doc = SignedServiceDirectory {
            v: 1,
            seq: 1,
            updated_at: "2026-12-12T12:00:00.000Z".to_string(),
            expires_at: None,
            services: ServiceDirectoryServices {
                history_backup: HistoryBackupServiceRecord {
                    service_id: HANDCASH_BACKUP_SERVICE_ID.to_string(),
                    identity_key: PINNED_HANDCASH_ROOT_KEY.to_ascii_uppercase(),
                    base_url: DEFAULT_BACKUP_URL.to_string(),
                    fallback_urls: vec!["https://brc-cloud.handcash.io".to_string()],
                },
            },
            app_certifiers: vec![LEGACY_HANDCASH_CERTIFIER_KEY.to_ascii_uppercase()],
            revoked_app_cert_serials: vec![],
            key_rotation: Some(RootKeyRotation {
                next_root_key: LEGACY_HANDCASH_CERTIFIER_KEY.to_ascii_uppercase(),
                effective_at: "2027-01-01T00:00:00.000Z".to_string(),
            }),
            signer: PINNED_HANDCASH_ROOT_KEY.to_ascii_uppercase(),
            signature: String::new(),
        };
        let expected = format!(
            r#"["HandCash-service-directory-v1",1,1,"2026-12-12T12:00:00.000Z","",{{"historyBackup":{{"serviceId":"handcash-brc39-backup","identityKey":"{}","baseUrl":"https://brc-cloud.bcryderman.workers.dev","fallbackUrls":["https://brc-cloud.handcash.io"]}}}},["{}"],[],{{"nextRootKey":"{}","effectiveAt":"2027-01-01T00:00:00.000Z"}},"{}"]"#,
            PINNED_HANDCASH_ROOT_KEY,
            LEGACY_HANDCASH_CERTIFIER_KEY,
            LEGACY_HANDCASH_CERTIFIER_KEY,
            PINNED_HANDCASH_ROOT_KEY
        );
        assert_eq!(service_directory_preimage(&doc), expected);
    }

    #[test]
    fn app_cert_preimage_matches_ts_json_stringify_exact_order() {
        let cert = AppIdentityCertificate {
            v: 1,
            app_key: LEGACY_HANDCASH_CERTIFIER_KEY.to_ascii_uppercase(),
            name: "HandCash".to_string(),
            origins: vec!["https://handcash.io".to_string()],
            capabilities: vec!["handle-claim".to_string(), "migration".to_string()],
            issued_at: 1_765_540_800_000,
            expires_at: 1_797_076_800_000,
            serial_number: "hc-20261212-0001".to_string(),
            certifier: PINNED_HANDCASH_ROOT_KEY.to_ascii_uppercase(),
            signature: String::new(),
        };
        let expected = format!(
            r#"["HandCash-app-cert-v1",1,"{}","HandCash",["https://handcash.io"],["handle-claim","migration"],1765540800000,1797076800000,"hc-20261212-0001","{}"]"#,
            LEGACY_HANDCASH_CERTIFIER_KEY, PINNED_HANDCASH_ROOT_KEY
        );
        assert_eq!(app_cert_preimage(&cert), expected);
    }

    #[test]
    fn signs_and_verifies_service_directory_over_brc100_bridge() {
        let root_hex = "11".repeat(32);
        let (url, pub_hex) = spawn_brc3_mock_bridge(&root_hex, 2);
        let client = BridgeClient::new(&url, "http://localhost", 5, false).unwrap();
        let opts = SignDirectoryArgs {
            seq: 1,
            backup_url: DEFAULT_BACKUP_URL.to_string(),
            fallback_urls: vec!["https://brc-cloud.handcash.io".to_string()],
            app_certifiers: vec![LEGACY_HANDCASH_CERTIFIER_KEY.to_string()],
            updated_at: Some("2026-12-12T12:00:00.000Z".to_string()),
            expected_signer: Some(pub_hex.clone()),
            ..SignDirectoryArgs::default()
        };
        let signed = sign_service_directory_via_bridge(&client, &opts).unwrap();
        assert_eq!(signed.signer, pub_hex);
        assert_eq!(signed.services.history_backup.base_url, DEFAULT_BACKUP_URL);

        let val = serde_json::to_value(&signed).unwrap();
        let summary = verify_document_value(&val, Some(&pub_hex)).unwrap();
        assert_eq!(summary.kind, "service-directory");
        assert_eq!(summary.scheme, SignatureScheme::Brc3);

        // Base64url header roundtrip decodes and verifies.
        let b64 = encode_base64url_json(&signed).unwrap();
        let decoded = decode_json_or_base64url(&b64).unwrap();
        assert_eq!(verify_document_value(&decoded, Some(&pub_hex)).unwrap().scheme, SignatureScheme::Brc3);

        // Tampering fails verification.
        let mut tampered = signed.clone();
        tampered.seq = 2;
        let tampered_val = serde_json::to_value(&tampered).unwrap();
        assert!(verify_document_value(&tampered_val, Some(&pub_hex)).is_err());
    }

    #[test]
    fn refuses_to_sign_when_active_account_does_not_match_pinned_root() {
        let root_hex = "11".repeat(32);
        let (url, _pub_hex) = spawn_brc3_mock_bridge(&root_hex, 1);
        let client = BridgeClient::new(&url, "http://localhost", 5, false).unwrap();
        let opts = SignDirectoryArgs {
            seq: 1,
            backup_url: DEFAULT_BACKUP_URL.to_string(),
            ..SignDirectoryArgs::default()
        };
        let err = sign_service_directory_via_bridge(&client, &opts).unwrap_err();
        assert_eq!(err.exit_code, crate::bridge::ExitCode::Error);
        assert!(err.hint.as_deref().unwrap_or("").contains("6th derived Vault Account"));
    }

    #[test]
    fn signs_and_verifies_app_cert_over_brc100_bridge() {
        let root_hex = "11".repeat(32);
        let app_priv = SecretKeyBytes::from_hex(&"22".repeat(32)).unwrap();
        let app_pub = app_priv.public_key_hex().unwrap();
        let (url, pub_hex) = spawn_brc3_mock_bridge(&root_hex, 2);
        let client = BridgeClient::new(&url, "http://localhost", 5, false).unwrap();
        let opts = SignAppCertArgs {
            app_key: app_pub.clone(),
            name: "HandCash".to_string(),
            origins: vec!["https://handcash.io".to_string(), "https://market.handcash.io".to_string()],
            capabilities: vec!["handle-claim".to_string(), "migration".to_string()],
            serial: Some("hc-20261212-0001".to_string()),
            issued_at: Some(1_765_540_800_000),
            expires_days: Some(365),
            expected_signer: Some(pub_hex.clone()),
            ..SignAppCertArgs::default()
        };
        let cert = sign_app_cert_via_bridge(&client, &opts).unwrap();
        assert_eq!(cert.certifier, pub_hex);
        assert_eq!(cert.capabilities, vec!["handle-claim", "migration"]);

        let val = serde_json::to_value(&cert).unwrap();
        let summary = verify_document_value(&val, Some(&pub_hex)).unwrap();
        assert_eq!(summary.kind, "app-cert");
        assert_eq!(summary.scheme, SignatureScheme::Brc3);
    }

    #[test]
    fn rejects_wildcard_origins_and_unknown_capabilities() {
        let app_pub = SecretKeyBytes::from_hex(&"22".repeat(32))
            .unwrap()
            .public_key_hex()
            .unwrap();
        let bad_origin = SignAppCertArgs {
            app_key: app_pub.clone(),
            name: "HandCash".to_string(),
            origins: vec!["https://*.handcash.io".to_string()],
            ..SignAppCertArgs::default()
        };
        assert!(build_unsigned_app_cert(&bad_origin, PINNED_HANDCASH_ROOT_KEY).is_err());

        let bad_cap = SignAppCertArgs {
            app_key: app_pub,
            name: "HandCash".to_string(),
            origins: vec!["https://handcash.io".to_string()],
            capabilities: vec!["root-all".to_string()],
            ..SignAppCertArgs::default()
        };
        assert!(build_unsigned_app_cert(&bad_cap, PINNED_HANDCASH_ROOT_KEY).is_err());
    }

    #[test]
    fn verifies_compact_64byte_and_direct_der_signatures() {
        let priv_key = SecretKeyBytes::from_hex(&"33".repeat(32)).unwrap();
        let pub_hex = priv_key.public_key_hex().unwrap();
        let preimage = "HandCash-compact-and-der-test";
        let digest = sha256(preimage.as_bytes());

        let sk = SigningKey::from_slice(priv_key.as_bytes()).unwrap();
        let sig: K256Signature = sk.sign_prehash(&digest).unwrap();
        let compact_hex = hex::encode(sig.normalize_s().unwrap_or(sig).to_bytes());
        assert_eq!(
            verify_trust_root_signature(&pub_hex, preimage, &compact_hex),
            Some(SignatureScheme::Compact)
        );

        let der_hex = hex::encode(sign_ecdsa_der(&priv_key, &digest).unwrap());
        assert_eq!(
            verify_trust_root_signature(&pub_hex, preimage, &der_hex),
            Some(SignatureScheme::DirectDer)
        );
    }

    #[test]
    fn normalizes_urls_origins_and_utc_timestamps() {
        assert_eq!(
            normalize_https_service_base_url("https://BRC-Cloud.HandCash.io:443/"),
            Some("https://brc-cloud.handcash.io".to_string())
        );
        assert_eq!(normalize_https_service_base_url("http://example.com"), None);
        assert_eq!(normalize_https_service_base_url("https://user:pass@example.com"), None);
        assert_eq!(normalize_https_service_base_url("https://example.com/?a=1"), None);

        assert_eq!(
            normalize_exact_origin("https://Market.HandCash.io:443"),
            Some("https://market.handcash.io".to_string())
        );
        assert_eq!(normalize_exact_origin("https://*.handcash.io"), None);
        assert_eq!(normalize_exact_origin("https://handcash.io/"), None);
        assert_eq!(normalize_exact_origin("https://handcash.io/path"), None);

        assert_eq!(format_utc_iso8601(0), "1970-01-01T00:00:00.000Z");
        let leap = parse_utc_iso8601_ms("2024-02-29T23:59:59.500Z").unwrap();
        assert_eq!(format_utc_iso8601(leap), "2024-02-29T23:59:59.500Z");
        assert!(parse_utc_iso8601_ms("2025-02-29T00:00:00.000Z").is_none());
    }
}
