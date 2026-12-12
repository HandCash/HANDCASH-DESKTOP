// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! BRC-105 HTTP micropayment (HTTP 402 Payment Required / pay-per-request) client
//! operating over HandCash Desktop's local BRC-100 bridge.
//!
//! Wire protocol follows BRC-105 (`x-bsv-payment-version: 1.0`,
//! `x-bsv-payment-satoshis-required`, `x-bsv-auth-identity-key`,
//! `x-bsv-payment-derivation-prefix`, optional `x-bsv-payment-transports` and
//! `x-bsv-payment-known-txids`) and BRC-29 (`protocolID: [2, "3241645161d8"]`)
//! P2PKH output derivation.
//!
//! Security invariants:
//! - Bounded `--max-sats` guard (default 1,000 sats) enforced BEFORE any bridge call.
//! - `--dry-run` / `probe` inspects 402 challenges with zero wallet mutations.
//! - Two-phase `createAction` (`noSend: true` -> transport build -> `sendWith: [txid]`)
//!   with best-effort `abortAction` cleanup if transport preparation fails.
//! - Never automatically creates a second payment if the paid retry still returns 402.
//! - Automatic redirects are disabled so `x-bsv-payment` cannot leak across origins.
//! - Structured JSON output never exposes raw BEEF bytes, private keys, raw
//!   `derivationPrefix`/`derivationSuffix` secrets, or sensitive HTTP headers.

use crate::bridge::{BridgeClient, CliError};
use crate::config::RuntimeConfig;
use crate::output::{format_sats, Printer};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use k256::PublicKey;
use rand::rngs::OsRng;
use rand::RngCore;
use reqwest::blocking::Client;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::redirect::Policy;
use reqwest::Method;
use ripemd::Ripemd160;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::time::Duration;

pub const HTTP_BRC105_SCHEMA: &str = "handcash.http.brc105.v1";
pub const HTTP_BRC105_SCHEMA_VERSION: u32 = 1;

pub const BRC105_PAYMENT_VERSION: &str = "1.0";
pub const BRC29_PROTOCOL_SECURITY_LEVEL: u8 = 2;
pub const BRC29_PROTOCOL_ID: &str = "3241645161d8";

pub const HEADER_PAYMENT: &str = "x-bsv-payment";
pub const HEADER_PAYMENT_VERSION: &str = "x-bsv-payment-version";
pub const HEADER_PAYMENT_SATOSHIS_REQUIRED: &str = "x-bsv-payment-satoshis-required";
pub const HEADER_PAYMENT_SATOSHIS_PAID: &str = "x-bsv-payment-satoshis-paid";
pub const HEADER_PAYMENT_DERIVATION_PREFIX: &str = "x-bsv-payment-derivation-prefix";
pub const HEADER_PAYMENT_TRANSPORTS: &str = "x-bsv-payment-transports";
pub const HEADER_PAYMENT_KNOWN_TXIDS: &str = "x-bsv-payment-known-txids";
pub const HEADER_AUTH_IDENTITY_KEY: &str = "x-bsv-auth-identity-key";

pub const DEFAULT_MAX_SATS: u64 = 1_000;
pub const DEFAULT_MAX_BODY_BYTES: usize = 262_144; // 256 KiB
pub const DEFAULT_MAX_PAYMENT_HEADER_BYTES: usize = 8_192;
pub const DEFAULT_MAX_REQUEST_HEADER_BYTES: usize = 16_384;
pub const DEFAULT_MAX_PAYMENT_BYTES: usize = 4 * 1024 * 1024;
pub const DEFAULT_MAX_MULTIPART_BODY_BYTES: usize = 7 * 1024 * 1024;
pub const MAX_KNOWN_TXIDS: usize = 256;
pub const MAX_DERIVATION_PART_LEN: usize = 128;

const REDACTED_MARKER: &str = "[REDACTED]";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PaymentTransport {
    Header,
    Multipart,
}

impl PaymentTransport {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Header => "header",
            Self::Multipart => "multipart",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaymentOutcomeStatus {
    NotRequired,
    DryRunUnpaid,
    Paid,
    PaidHttpError,
    RejectedByServer,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Brc105Challenge {
    pub payment_version: String,
    pub satoshis_required: u64,
    pub server_identity_key: String,
    pub derivation_prefix: String,
    pub known_txids: Vec<String>,
    pub transports: BTreeSet<PaymentTransport>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedactedChallengeView {
    pub payment_version: String,
    pub satoshis_required: u64,
    pub server_identity_key: String,
    pub derivation_prefix_present: bool,
    pub derivation_prefix_sha256: String,
    pub supported_transports: Vec<String>,
    pub known_txids_count: usize,
    pub within_budget: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HttpRequestSummary {
    pub method: String,
    pub url: String,
    pub header_names: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    pub body_bytes: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HttpResponseSummary {
    pub status: u16,
    pub ok: bool,
    pub headers: BTreeMap<String, String>,
    pub redacted_headers: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    pub body_bytes: usize,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body_base64: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub json: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saved_to: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PaymentSummary {
    pub required: bool,
    pub status: PaymentOutcomeStatus,
    pub dry_run: bool,
    pub max_sats: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub satoshis_required: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub satoshis_paid: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub txid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transport: Option<PaymentTransport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_identity_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_identity_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payment_bytes: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payment_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remittance_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub challenge: Option<RedactedChallengeView>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Brc105HttpReport {
    pub schema: String,
    pub schema_version: u32,
    pub request: HttpRequestSummary,
    pub initial_status: u16,
    pub payment: PaymentSummary,
    pub response: HttpResponseSummary,
}

#[derive(Debug, Clone)]
pub struct HttpRequestArgs {
    pub url: String,
    pub method: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub content_type: Option<String>,
    pub max_sats: u64,
    pub dry_run: bool,
    pub labels: Vec<String>,
    pub description: String,
    pub max_body_bytes: usize,
    pub max_payment_header_bytes: usize,
    pub out_path: Option<String>,
}

impl Default for HttpRequestArgs {
    fn default() -> Self {
        Self {
            url: String::new(),
            method: "GET".to_string(),
            headers: Vec::new(),
            body: None,
            content_type: None,
            max_sats: DEFAULT_MAX_SATS,
            dry_run: false,
            labels: Vec::new(),
            description: "BRC-105 HTTP request payment".to_string(),
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
            max_payment_header_bytes: DEFAULT_MAX_PAYMENT_HEADER_BYTES,
            out_path: None,
        }
    }
}

#[derive(Debug, Clone)]
struct PreparedWireRequest {
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
    transport: PaymentTransport,
}

#[derive(Debug)]
struct RawHttpResponse {
    status: u16,
    headers: HeaderMap,
    body: Vec<u8>,
    truncated: bool,
}

pub fn run_http(
    args: &[String],
    client: &BridgeClient,
    cfg: &RuntimeConfig,
    printer: Printer,
) -> Result<(), CliError> {
    let (forced_dry_run, rest) = match args.first().map(String::as_str) {
        Some("fetch") => (false, &args[1..]),
        Some("probe") => (true, &args[1..]),
        Some(first) if looks_like_http_url(first) || first.starts_with('-') => (false, args),
        Some(other) => {
            return Err(CliError::usage(format!(
                "Unknown http subcommand '{other}'. Expected 'fetch', 'probe', or an http(s):// URL."
            )));
        }
        None => {
            return Err(CliError::usage(
                "Usage: handcash http <fetch|probe> <url> [--method METHOD] [--max-sats N] [--dry-run]",
            ));
        }
    };

    let mut opts = parse_http_args(rest)?;
    if forced_dry_run {
        opts.dry_run = true;
    }

    let report = execute_brc105_request(client, cfg, &opts)?;
    if printer.is_json() {
        printer.print_json(&json!(report));
    } else {
        print_human_report(&report, printer);
    }
    Ok(())
}

fn looks_like_http_url(s: &str) -> bool {
    let lower = s.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

pub fn parse_http_args(args: &[String]) -> Result<HttpRequestArgs, CliError> {
    let mut opts = HttpRequestArgs::default();
    let mut url: Option<String> = None;
    let mut explicit_method = false;
    let mut data_inline: Option<String> = None;
    let mut data_file: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-X" | "--method" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| CliError::usage("Missing value for --method"))?;
                opts.method = validate_http_method(raw)?;
                explicit_method = true;
                i += 2;
            }
            "-H" | "--header" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| CliError::usage("Missing value for --header"))?;
                let (name, val) = parse_header_arg(raw)?;
                opts.headers.push((name, val));
                i += 2;
            }
            "-d" | "--data" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| CliError::usage("Missing value for --data"))?;
                data_inline = Some(raw.clone());
                i += 2;
            }
            "--data-file" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| CliError::usage("Missing value for --data-file"))?;
                data_file = Some(raw.clone());
                i += 2;
            }
            "--content-type" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| CliError::usage("Missing value for --content-type"))?;
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return Err(CliError::usage("--content-type cannot be empty"));
                }
                opts.content_type = Some(trimmed.to_string());
                i += 2;
            }
            "--max-sats" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| CliError::usage("Missing value for --max-sats"))?;
                opts.max_sats = raw.parse::<u64>().map_err(|_| {
                    CliError::usage(format!(
                        "Invalid --max-sats '{raw}': expected a non-negative integer"
                    ))
                })?;
                i += 2;
            }
            "--dry-run" => {
                opts.dry_run = true;
                i += 1;
            }
            "--label" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| CliError::usage("Missing value for --label"))?;
                let trimmed = raw.trim();
                if !trimmed.is_empty() {
                    opts.labels.push(trimmed.to_string());
                }
                i += 2;
            }
            "--description" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| CliError::usage("Missing value for --description"))?;
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return Err(CliError::usage("--description cannot be empty"));
                }
                opts.description = trimmed.to_string();
                i += 2;
            }
            "--max-body-bytes" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| CliError::usage("Missing value for --max-body-bytes"))?;
                let parsed: usize = raw.parse().map_err(|_| {
                    CliError::usage(format!(
                        "Invalid --max-body-bytes '{raw}': expected positive integer"
                    ))
                })?;
                if parsed == 0 {
                    return Err(CliError::usage("--max-body-bytes must be >= 1"));
                }
                opts.max_body_bytes = parsed;
                i += 2;
            }
            "--out" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| CliError::usage("Missing value for --out"))?;
                if raw.trim().is_empty() {
                    return Err(CliError::usage("--out path cannot be empty"));
                }
                opts.out_path = Some(raw.clone());
                i += 2;
            }
            flag if flag.starts_with('-') => {
                return Err(CliError::usage(format!("Unknown flag '{flag}' for http")));
            }
            positional => {
                if url.is_some() {
                    return Err(CliError::usage(format!(
                        "Unexpected extra positional argument '{positional}'"
                    )));
                }
                url = Some(positional.to_string());
                i += 1;
            }
        }
    }

    let target = url.ok_or_else(|| {
        CliError::usage("Missing target URL. Usage: handcash http fetch <url> [--max-sats N]")
    })?;
    opts.url = validate_target_url(&target)?;

    if data_inline.is_some() && data_file.is_some() {
        return Err(CliError::usage(
            "Specify either --data or --data-file, not both",
        ));
    }
    if let Some(raw) = data_inline {
        opts.body = Some(raw.into_bytes());
    } else if let Some(path) = data_file {
        let bytes = fs::read(&path)
            .map_err(|e| CliError::runtime(format!("Failed to read --data-file '{path}': {e}")))?;
        opts.body = Some(bytes);
    }

    if !explicit_method && opts.body.is_some() {
        opts.method = "POST".to_string();
    }
    if opts.body.is_some() && matches!(opts.method.as_str(), "GET" | "HEAD") {
        return Err(CliError::usage(format!(
            "HTTP {} requests cannot carry a request body",
            opts.method
        )));
    }

    // Validate duplicate headers and forbid caller-supplied x-bsv-payment.
    let mut seen_headers = BTreeSet::new();
    for (name, _) in &opts.headers {
        let lower = name.to_ascii_lowercase();
        if lower == HEADER_PAYMENT {
            return Err(CliError::usage(
                "Do not supply 'x-bsv-payment' manually; HandCash generates it from the 402 challenge",
            ));
        }
        if !seen_headers.insert(lower.clone()) {
            return Err(CliError::usage(format!(
                "Duplicate request header '{name}'"
            )));
        }
    }

    if let Some(ct) = &opts.content_type {
        if !seen_headers.contains("content-type") {
            opts.headers.push(("Content-Type".to_string(), ct.clone()));
        }
    } else if opts.body.is_some() && !seen_headers.contains("content-type") {
        // Default to application/json when inline body looks like JSON, else octet-stream.
        let default_ct = match opts.body.as_deref() {
            Some(bytes) if serde_json::from_slice::<Value>(bytes).is_ok() => "application/json",
            _ => "application/octet-stream",
        };
        opts.headers
            .push(("Content-Type".to_string(), default_ct.to_string()));
        opts.content_type = Some(default_ct.to_string());
    } else if opts.content_type.is_none() {
        opts.content_type = opts
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .map(|(_, v)| v.clone());
    }

    Ok(opts)
}

fn validate_http_method(raw: &str) -> Result<String, CliError> {
    let upper = raw.trim().to_ascii_uppercase();
    match upper.as_str() {
        "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" => Ok(upper),
        _ => Err(CliError::usage(format!(
            "Unsupported HTTP method '{raw}'. Expected GET, POST, PUT, PATCH, DELETE, or HEAD."
        ))),
    }
}

fn parse_header_arg(raw: &str) -> Result<(String, String), CliError> {
    let (name, value) = raw.split_once(':').ok_or_else(|| {
        CliError::usage(format!(
            "Invalid --header '{raw}': expected 'Name: Value'"
        ))
    })?;
    let name = name.trim();
    let value = value.trim();
    if name.is_empty() {
        return Err(CliError::usage("Header name cannot be empty"));
    }
    HeaderName::from_bytes(name.as_bytes())
        .map_err(|_| CliError::usage(format!("Invalid HTTP header name '{name}'")))?;
    HeaderValue::from_str(value)
        .map_err(|_| CliError::usage(format!("Invalid HTTP header value for '{name}'")))?;
    Ok((name.to_string(), value.to_string()))
}

pub fn validate_target_url(raw: &str) -> Result<String, CliError> {
    let trimmed = raw.trim();
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|e| CliError::usage(format!("Invalid URL '{trimmed}': {e}")))?;
    match parsed.scheme() {
        "http" | "https" => {}
        other => {
            return Err(CliError::usage(format!(
                "Unsupported URL scheme '{other}': only http:// and https:// are allowed"
            )));
        }
    }
    if parsed.host_str().is_none() {
        return Err(CliError::usage(format!("URL '{trimmed}' is missing a host")));
    }
    Ok(parsed.to_string())
}

/// Strip credentials (`user:pass@`) before surfacing a URL in logs or JSON reports.
pub fn sanitize_url_for_report(raw: &str) -> String {
    let Ok(mut parsed) = reqwest::Url::parse(raw) else {
        return "[invalid-url]".to_string();
    };
    let _ = parsed.set_username("");
    let _ = parsed.set_password(None);
    parsed.to_string()
}

/// Parse and strictly validate BRC-105 payment challenge headers from an HTTP 402 response.
pub fn parse_brc105_challenge(headers: &HeaderMap) -> Result<Brc105Challenge, CliError> {
    let payment_version = header_str(headers, HEADER_PAYMENT_VERSION).ok_or_else(|| {
        CliError::runtime("HTTP 402 response missing required 'x-bsv-payment-version' header")
    })?;
    if payment_version != BRC105_PAYMENT_VERSION {
        return Err(CliError::runtime(format!(
            "Unsupported x-bsv-payment-version '{payment_version}' (client supports '{BRC105_PAYMENT_VERSION}')"
        )));
    }

    let raw_sats = header_str(headers, HEADER_PAYMENT_SATOSHIS_REQUIRED).ok_or_else(|| {
        CliError::runtime(
            "HTTP 402 response missing required 'x-bsv-payment-satoshis-required' header",
        )
    })?;
    let satoshis_required = parse_positive_u64_strict(raw_sats).ok_or_else(|| {
        CliError::runtime(format!(
            "Invalid x-bsv-payment-satoshis-required header '{raw_sats}': expected a positive integer"
        ))
    })?;

    let server_key_raw = header_str(headers, HEADER_AUTH_IDENTITY_KEY).ok_or_else(|| {
        CliError::runtime("HTTP 402 response missing required 'x-bsv-auth-identity-key' header")
    })?;
    let server_identity_key = validate_compressed_pubkey_hex(server_key_raw).map_err(|reason| {
        CliError::runtime(format!("Invalid x-bsv-auth-identity-key header: {reason}"))
    })?;

    let derivation_prefix =
        header_str(headers, HEADER_PAYMENT_DERIVATION_PREFIX).ok_or_else(|| {
            CliError::runtime(
                "HTTP 402 response missing required 'x-bsv-payment-derivation-prefix' header",
            )
        })?;
    validate_derivation_part(derivation_prefix, "x-bsv-payment-derivation-prefix")?;

    let transports = parse_payment_transports(header_str(headers, HEADER_PAYMENT_TRANSPORTS))?;
    if transports.is_empty() {
        return Err(CliError::runtime(
            "Server advertised no supported BRC-105 payment transport in 'x-bsv-payment-transports'",
        ));
    }

    let known_txids = parse_known_txids_header(header_str(headers, HEADER_PAYMENT_KNOWN_TXIDS));

    Ok(Brc105Challenge {
        payment_version: payment_version.to_string(),
        satoshis_required,
        server_identity_key,
        derivation_prefix: derivation_prefix.to_string(),
        known_txids,
        transports,
    })
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn parse_positive_u64_strict(raw: &str) -> Option<u64> {
    let bytes = raw.as_bytes();
    if bytes.is_empty() || bytes[0] == b'0' || !bytes.iter().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u64>().ok().filter(|&n| n > 0)
}

fn validate_derivation_part(part: &str, label: &str) -> Result<(), CliError> {
    if part.is_empty()
        || part.len() > MAX_DERIVATION_PART_LEN
        || part.bytes().any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return Err(CliError::runtime(format!(
            "Invalid {label}: must be 1..={MAX_DERIVATION_PART_LEN} non-whitespace printable chars"
        )));
    }
    Ok(())
}

pub fn validate_compressed_pubkey_hex(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.len() != 66 {
        return Err(format!("expected 66 hex chars, got {}", trimmed.len()));
    }
    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with("02") && !lower.starts_with("03") {
        return Err("must start with 02 or 03 compressed prefix".to_string());
    }
    let bytes = hex::decode(&lower).map_err(|_| "invalid hex encoding".to_string())?;
    PublicKey::from_sec1_bytes(&bytes)
        .map_err(|_| "not a valid secp256k1 compressed point".to_string())?;
    Ok(lower)
}

/// Parse `x-bsv-payment-transports` matching `@bsv/sdk` (`paymentTransports`).
/// Absent header defaults to `{"header"}`.
pub fn parse_payment_transports(
    raw: Option<&str>,
) -> Result<BTreeSet<PaymentTransport>, CliError> {
    let mut out = BTreeSet::new();
    let Some(header) = raw else {
        out.insert(PaymentTransport::Header);
        return Ok(out);
    };
    if header.len() > 256 {
        return Err(CliError::runtime(
            "x-bsv-payment-transports header exceeds 256-byte limit",
        ));
    }
    for part in header.split(',') {
        match part.trim() {
            "header" => {
                out.insert(PaymentTransport::Header);
            }
            "multipart" => {
                out.insert(PaymentTransport::Multipart);
            }
            _ => {}
        }
    }
    Ok(out)
}

/// Parse `x-bsv-payment-known-txids` matching `@bsv/sdk` (`parseKnownTxidsHeader`).
/// Leniently drops invalid entries, lowercases, deduplicates, and caps at 256.
pub fn parse_known_txids_header(raw: Option<&str>) -> Vec<String> {
    let Some(header) = raw else {
        return Vec::new();
    };
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for item in header.split(',') {
        let candidate = item.trim().to_ascii_lowercase();
        if candidate.len() == 64
            && candidate.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            && seen.insert(candidate.clone())
        {
            out.push(candidate);
            if out.len() >= MAX_KNOWN_TXIDS {
                break;
            }
        }
    }
    out
}

/// Derive a standard Bitcoin P2PKH locking script hex (`76a914<hash160>88ac`)
/// from a validated 33-byte compressed secp256k1 public key hex string.
pub fn p2pkh_locking_script_hex(compressed_pubkey_hex: &str) -> Result<String, CliError> {
    let canonical = validate_compressed_pubkey_hex(compressed_pubkey_hex).map_err(|reason| {
        CliError::runtime(format!("Derived BRC-29 public key is invalid: {reason}"))
    })?;
    let pubkey_bytes = hex::decode(&canonical)
        .map_err(|e| CliError::runtime(format!("Failed to decode derived public key hex: {e}")))?;
    let sha = Sha256::digest(&pubkey_bytes);
    let hash160 = Ripemd160::digest(sha);
    let mut script = Vec::with_capacity(25);
    script.push(0x76); // OP_DUP
    script.push(0xa9); // OP_HASH160
    script.push(0x14); // PUSHBYTES_20
    script.extend_from_slice(&hash160);
    script.push(0x88); // OP_EQUALVERIFY
    script.push(0xac); // OP_CHECKSIG
    Ok(hex::encode(script))
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn generate_derivation_suffix() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    BASE64.encode(bytes)
}

fn nonce_to_label_hex(nonce: &str) -> String {
    match BASE64.decode(nonce.as_bytes()) {
        Ok(raw) if !raw.is_empty() => hex::encode(raw),
        _ => hex::encode(nonce.as_bytes()),
    }
}

/// Build standard BRC-105 wallet action labels: `brc105 <hexPrefix> <hexSuffix>` plus caller labels.
pub fn build_payment_action_labels(
    derivation_prefix: &str,
    derivation_suffix: &str,
    caller_labels: &[String],
) -> Vec<String> {
    let mut labels = Vec::with_capacity(1 + caller_labels.len());
    labels.push(format!(
        "brc105 {} {}",
        nonce_to_label_hex(derivation_prefix),
        nonce_to_label_hex(derivation_suffix)
    ));
    for l in caller_labels {
        let trimmed = l.trim();
        if !trimmed.is_empty() {
            labels.push(trimmed.to_string());
        }
    }
    labels
}

fn redact_challenge(challenge: &Brc105Challenge, max_sats: u64) -> RedactedChallengeView {
    RedactedChallengeView {
        payment_version: challenge.payment_version.clone(),
        satoshis_required: challenge.satoshis_required,
        server_identity_key: challenge.server_identity_key.clone(),
        derivation_prefix_present: true,
        derivation_prefix_sha256: sha256_hex(challenge.derivation_prefix.as_bytes()),
        supported_transports: challenge
            .transports
            .iter()
            .map(|t| t.as_str().to_string())
            .collect(),
        known_txids_count: challenge.known_txids.len(),
        within_budget: challenge.satoshis_required <= max_sats,
    }
}

fn prepare_payment_wire_request(
    payment_json: &str,
    opts: &HttpRequestArgs,
    transports: &BTreeSet<PaymentTransport>,
    client_identity_key: &str,
) -> Result<PreparedWireRequest, CliError> {
    let payment_bytes = payment_json.len();
    if payment_bytes > DEFAULT_MAX_PAYMENT_BYTES {
        return Err(CliError::runtime(format!(
            "Serialized BRC-105 payment ({payment_bytes} bytes) exceeds maximum limit ({DEFAULT_MAX_PAYMENT_BYTES} bytes)"
        )));
    }

    let mut headers: Vec<(String, String)> = opts
        .headers
        .iter()
        .filter(|(k, _)| {
            !k.eq_ignore_ascii_case(HEADER_PAYMENT)
                && !k.eq_ignore_ascii_case(HEADER_AUTH_IDENTITY_KEY)
        })
        .cloned()
        .collect();
    headers.push((
        HEADER_AUTH_IDENTITY_KEY.to_string(),
        client_identity_key.to_string(),
    ));

    let original_ct = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.clone());
    let original_is_multipart = original_ct
        .as_deref()
        .is_some_and(|ct| ct.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("multipart/form-data"));

    let needs_multipart = payment_bytes > opts.max_payment_header_bytes
        || !transports.contains(&PaymentTransport::Header)
        || original_is_multipart;

    if needs_multipart {
        if !transports.contains(&PaymentTransport::Multipart) {
            return Err(CliError::runtime(format!(
                "BRC-105 payment header ({payment_bytes} bytes) exceeds limit ({} bytes) and server does not advertise 'multipart' transport",
                opts.max_payment_header_bytes
            )));
        }
        if matches!(opts.method.as_str(), "GET" | "HEAD") {
            return Err(CliError::runtime(
                "Cannot carry a multipart BRC-105 payment on GET or HEAD; use a body-bearing method or reduce ancestors",
            ));
        }
        let (mp_ct, mp_body) = build_multipart_payment(
            payment_json,
            opts.body.as_deref(),
            original_ct.as_deref().unwrap_or("application/octet-stream"),
            DEFAULT_MAX_MULTIPART_BODY_BYTES,
        )?;
        headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-type"));
        headers.push(("Content-Type".to_string(), mp_ct));
        check_aggregate_header_budget(&headers)?;
        return Ok(PreparedWireRequest {
            headers,
            body: Some(mp_body),
            transport: PaymentTransport::Multipart,
        });
    }

    headers.push((HEADER_PAYMENT.to_string(), payment_json.to_string()));
    check_aggregate_header_budget(&headers)?;
    Ok(PreparedWireRequest {
        headers,
        body: opts.body.clone(),
        transport: PaymentTransport::Header,
    })
}

fn check_aggregate_header_budget(headers: &[(String, String)]) -> Result<(), CliError> {
    let mut total = 4096usize;
    for (k, v) in headers {
        total = total.saturating_add(k.len() + v.len() + 4);
    }
    if total > DEFAULT_MAX_REQUEST_HEADER_BYTES {
        return Err(CliError::runtime(format!(
            "Paid request headers ({total} bytes) exceed aggregate header budget ({DEFAULT_MAX_REQUEST_HEADER_BYTES} bytes)"
        )));
    }
    Ok(())
}

fn build_multipart_payment(
    payment_json: &str,
    payload_body: Option<&[u8]>,
    payload_content_type: &str,
    max_body_bytes: usize,
) -> Result<(String, Vec<u8>), CliError> {
    let mut rand_bytes = [0u8; 16];
    OsRng.fill_bytes(&mut rand_bytes);
    let boundary = format!("----BsvPayment{}", hex::encode(rand_bytes));
    let delimiter = format!("--{boundary}");
    let delim_bytes = delimiter.as_bytes();
    if contains_subslice(payment_json.as_bytes(), delim_bytes)
        || payload_body.is_some_and(|b| contains_subslice(b, delim_bytes))
    {
        return Err(CliError::runtime(
            "Multipart boundary collided with payment or payload bytes",
        ));
    }
    if payload_content_type.is_empty()
        || payload_content_type.len() > 1024
        || payload_content_type
            .bytes()
            .any(|b| !(0x20..=0x7e).contains(&b))
    {
        return Err(CliError::runtime("Invalid payload Content-Type for multipart payment"));
    }

    let mut out = Vec::new();
    out.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"x-bsv-payment\"\r\nContent-Type: application/json\r\n\r\n"
        )
        .as_bytes(),
    );
    out.extend_from_slice(payment_json.as_bytes());
    if let Some(body) = payload_body {
        out.extend_from_slice(
            format!(
                "\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"body\"\r\nContent-Type: {payload_content_type}\r\n\r\n"
            )
            .as_bytes(),
        );
        out.extend_from_slice(body);
    }
    out.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    if out.len() > max_body_bytes {
        return Err(CliError::runtime(format!(
            "Multipart payment body ({} bytes) exceeds maximum limit ({max_body_bytes} bytes)",
            out.len()
        )));
    }
    Ok((format!("multipart/form-data; boundary={boundary}"), out))
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn extract_tx_bytes(created: &Value) -> Result<Vec<u8>, CliError> {
    let tx_val = created
        .get("tx")
        .ok_or_else(|| CliError::runtime("Bridge createAction response missing 'tx' AtomicBEEF payload"))?;
    if let Some(arr) = tx_val.as_array() {
        let mut bytes = Vec::with_capacity(arr.len());
        for v in arr {
            let n = v.as_u64().ok_or_else(|| {
                CliError::runtime("Bridge createAction 'tx' array contains non-byte entry")
            })?;
            if n > 255 {
                return Err(CliError::runtime(
                    "Bridge createAction 'tx' byte value exceeds 255",
                ));
            }
            bytes.push(n as u8);
        }
        if bytes.is_empty() {
            return Err(CliError::runtime("Bridge createAction returned empty 'tx' payload"));
        }
        return Ok(bytes);
    }
    if let Some(s) = tx_val.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err(CliError::runtime("Bridge createAction returned empty 'tx' string"));
        }
        if let Ok(raw) = BASE64.decode(trimmed.as_bytes()) {
            if !raw.is_empty() {
                return Ok(raw);
            }
        }
        if let Ok(raw) = hex::decode(trimmed) {
            if !raw.is_empty() {
                return Ok(raw);
            }
        }
    }
    Err(CliError::runtime(
        "Bridge createAction returned unsupported 'tx' encoding (expected byte array or base64)",
    ))
}

fn is_sensitive_http_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "authorization"
            | "proxy-authorization"
            | "cookie"
            | "set-cookie"
            | "x-api-key"
            | "x-auth-token"
            | "x-bsv-payment"
            | "x-bsv-payment-derivation-prefix"
    )
}

fn build_http_client(timeout_secs: u64) -> Result<Client, CliError> {
    Client::builder()
        .timeout(Duration::from_secs(timeout_secs.max(1)))
        .redirect(Policy::none())
        .build()
        .map_err(|e| CliError::runtime(format!("Failed to initialize HTTP client: {e}")))
}

fn send_http_request(
    http_client: &Client,
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Option<&[u8]>,
    max_body_bytes: usize,
    verbose: bool,
) -> Result<RawHttpResponse, CliError> {
    let parsed_method = Method::from_bytes(method.as_bytes())
        .map_err(|_| CliError::usage(format!("Invalid HTTP method '{method}'")))?;
    if verbose {
        eprintln!("[http] {} {}", parsed_method, sanitize_url_for_report(url));
    }
    let mut req = http_client.request(parsed_method, url);
    for (name, value) in headers {
        req = req.header(name.as_str(), value.as_str());
    }
    if let Some(bytes) = body {
        req = req.body(bytes.to_vec());
    }
    let resp = req
        .send()
        .map_err(|e| CliError::runtime(format!("HTTP request failed: {e}")))?;
    let status = resp.status().as_u16();
    let resp_headers = resp.headers().clone();

    let mut limited = resp.take((max_body_bytes as u64).saturating_add(1));
    let mut buf = Vec::new();
    limited
        .read_to_end(&mut buf)
        .map_err(|e| CliError::runtime(format!("Failed to read HTTP response body: {e}")))?;
    let truncated = buf.len() > max_body_bytes;
    if truncated {
        buf.truncate(max_body_bytes);
    }

    Ok(RawHttpResponse {
        status,
        headers: resp_headers,
        body: buf,
        truncated,
    })
}

fn summarize_response(
    raw: &RawHttpResponse,
    out_path: Option<&str>,
) -> Result<HttpResponseSummary, CliError> {
    let mut headers = BTreeMap::new();
    let mut redacted_headers = BTreeSet::new();
    for (name, val) in &raw.headers {
        let key = name.as_str().to_ascii_lowercase();
        if is_sensitive_http_header(&key) {
            redacted_headers.insert(key.clone());
            headers.insert(key, REDACTED_MARKER.to_string());
        } else if let Ok(text) = val.to_str() {
            headers.insert(key, text.to_string());
        }
    }
    let content_type = headers.get("content-type").cloned();

    let saved_to = if let Some(path) = out_path {
        fs::write(path, &raw.body)
            .map_err(|e| CliError::runtime(format!("Failed to write response to '{path}': {e}")))?;
        Some(path.to_string())
    } else {
        None
    };

    let (body, body_base64, json_body) = if raw.body.is_empty() {
        (None, None, None)
    } else if let Ok(text) = std::str::from_utf8(&raw.body) {
        let parsed_json = if !raw.truncated
            && content_type
                .as_deref()
                .is_some_and(|ct| ct.to_ascii_lowercase().contains("json"))
        {
            serde_json::from_str::<Value>(text).ok()
        } else {
            None
        };
        (Some(text.to_string()), None, parsed_json)
    } else {
        (None, Some(BASE64.encode(&raw.body)), None)
    };

    Ok(HttpResponseSummary {
        status: raw.status,
        ok: (200..300).contains(&raw.status),
        headers,
        redacted_headers: redacted_headers.into_iter().collect(),
        content_type,
        body_bytes: raw.body.len(),
        truncated: raw.truncated,
        body,
        body_base64,
        json: json_body,
        saved_to,
    })
}

fn summarize_request(opts: &HttpRequestArgs) -> HttpRequestSummary {
    let mut header_names: Vec<String> = opts
        .headers
        .iter()
        .map(|(k, _)| k.to_ascii_lowercase())
        .collect();
    header_names.sort();
    header_names.dedup();
    HttpRequestSummary {
        method: opts.method.clone(),
        url: sanitize_url_for_report(&opts.url),
        header_names,
        content_type: opts.content_type.clone(),
        body_bytes: opts.body.as_ref().map_or(0, Vec::len),
    }
}

fn abort_action_best_effort(bridge: &BridgeClient, reference: Option<&str>) {
    if let Some(ref_id) = reference {
        let _ = bridge.call("abortAction", json!({ "reference": ref_id }));
    }
}

/// Execute an HTTP request with BRC-105 402 Payment Required handling over the local BRC-100 bridge.
pub fn execute_brc105_request(
    bridge: &BridgeClient,
    cfg: &RuntimeConfig,
    opts: &HttpRequestArgs,
) -> Result<Brc105HttpReport, CliError> {
    let http_client = build_http_client(cfg.timeout_secs)?;
    let req_summary = summarize_request(opts);

    // Step 1: Send the initial unpaid request.
    let initial = send_http_request(
        &http_client,
        &opts.method,
        &opts.url,
        &opts.headers,
        opts.body.as_deref(),
        opts.max_body_bytes,
        cfg.verbose,
    )?;

    if initial.status != 402 {
        let response = summarize_response(&initial, opts.out_path.as_deref())?;
        return Ok(Brc105HttpReport {
            schema: HTTP_BRC105_SCHEMA.to_string(),
            schema_version: HTTP_BRC105_SCHEMA_VERSION,
            request: req_summary,
            initial_status: initial.status,
            payment: PaymentSummary {
                required: false,
                status: PaymentOutcomeStatus::NotRequired,
                dry_run: opts.dry_run,
                max_sats: opts.max_sats,
                satoshis_required: None,
                satoshis_paid: None,
                txid: None,
                transport: None,
                server_identity_key: None,
                client_identity_key: None,
                payment_bytes: None,
                payment_sha256: None,
                remittance_sha256: None,
                challenge: None,
            },
            response,
        });
    }

    // Step 2: Parse and strictly validate the BRC-105 402 payment challenge.
    let challenge = parse_brc105_challenge(&initial.headers)?;
    let challenge_view = redact_challenge(&challenge, opts.max_sats);

    // Step 3: Dry-run / probe returns the parsed challenge without touching the wallet.
    if opts.dry_run {
        let response = summarize_response(&initial, opts.out_path.as_deref())?;
        return Ok(Brc105HttpReport {
            schema: HTTP_BRC105_SCHEMA.to_string(),
            schema_version: HTTP_BRC105_SCHEMA_VERSION,
            request: req_summary,
            initial_status: 402,
            payment: PaymentSummary {
                required: true,
                status: PaymentOutcomeStatus::DryRunUnpaid,
                dry_run: true,
                max_sats: opts.max_sats,
                satoshis_required: Some(challenge.satoshis_required),
                satoshis_paid: None,
                txid: None,
                transport: None,
                server_identity_key: Some(challenge.server_identity_key),
                client_identity_key: None,
                payment_bytes: None,
                payment_sha256: None,
                remittance_sha256: None,
                challenge: Some(challenge_view),
            },
            response,
        });
    }

    // Step 4: Enforce bounded --max-sats guard BEFORE any bridge or key derivation call.
    if challenge.satoshis_required > opts.max_sats {
        return Err(CliError {
            exit_code: crate::bridge::ExitCode::Error,
            message: format!(
                "BRC-105 payment refused: server requested {} sats, exceeding --max-sats {} (no funds spent)",
                challenge.satoshis_required, opts.max_sats
            ),
            hint: Some(format!(
                "Re-run with --max-sats {} (or higher) to authorize this request, or use --dry-run to inspect.",
                challenge.satoshis_required
            )),
        });
    }

    // Pre-check transport compatibility before reserving wallet UTXOs.
    if !challenge.transports.contains(&PaymentTransport::Header)
        && matches!(opts.method.as_str(), "GET" | "HEAD")
    {
        return Err(CliError::runtime(
            "Server only advertised multipart payment transport, which GET/HEAD cannot carry (no funds spent)",
        ));
    }

    // Step 5: Derive BRC-29 output key for the server via local BRC-100 bridge.
    let client_identity_key = validate_compressed_pubkey_hex(&bridge.get_identity_key()?)
        .map_err(|reason| {
            CliError::runtime(format!("Bridge returned invalid identity key: {reason}"))
        })?;
    let derivation_suffix = generate_derivation_suffix();
    let key_id = format!("{} {}", challenge.derivation_prefix, derivation_suffix);

    let derived_resp = bridge.call(
        "getPublicKey",
        json!({
            "protocolID": [BRC29_PROTOCOL_SECURITY_LEVEL, BRC29_PROTOCOL_ID],
            "keyID": key_id,
            "counterparty": challenge.server_identity_key,
        }),
    )?;
    let derived_pubkey = derived_resp
        .get("publicKey")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CliError::runtime("Bridge getPublicKey response missing 'publicKey' for BRC-29 derivation")
        })?;
    let locking_script = p2pkh_locking_script_hex(derived_pubkey)?;

    // Step 6: Prepare payment transaction with noSend=true so transport validation happens before broadcast.
    let labels = build_payment_action_labels(
        &challenge.derivation_prefix,
        &derivation_suffix,
        &opts.labels,
    );
    let custom_instructions = json!({
        "derivationPrefix": challenge.derivation_prefix,
        "derivationSuffix": derivation_suffix,
        "payee": challenge.server_identity_key,
    })
    .to_string();

    let mut action_options = json!({
        "randomizeOutputs": false,
        "noSend": true,
        "acceptDelayedBroadcast": false,
    });
    if !challenge.known_txids.is_empty() {
        action_options["knownTxids"] = json!(challenge.known_txids);
    }

    let created = bridge.call(
        "createAction",
        json!({
            "description": opts.description,
            "labels": labels,
            "outputs": [
                {
                    "satoshis": challenge.satoshis_required,
                    "lockingScript": locking_script,
                    "customInstructions": custom_instructions,
                    "outputDescription": "HTTP request payment",
                }
            ],
            "options": action_options,
        }),
    )?;

    let txid = created
        .get("txid")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase);
    let reference = created
        .get("signableTransaction")
        .and_then(|v| v.get("reference"))
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .or_else(|| txid.clone());

    let tx_bytes = match extract_tx_bytes(&created) {
        Ok(b) => b,
        Err(err) => {
            abort_action_best_effort(bridge, reference.as_deref());
            return Err(err);
        }
    };
    let tx_base64 = BASE64.encode(&tx_bytes);

    let payment_json = json!({
        "derivationPrefix": challenge.derivation_prefix,
        "derivationSuffix": derivation_suffix,
        "transaction": tx_base64,
    })
    .to_string();
    let payment_bytes = payment_json.len();
    let payment_sha256 = sha256_hex(payment_json.as_bytes());
    let remittance_sha256 = sha256_hex(
        format!(
            "{}:{}:{}",
            client_identity_key, challenge.derivation_prefix, derivation_suffix
        )
        .as_bytes(),
    );

    let prepared = match prepare_payment_wire_request(
        &payment_json,
        opts,
        &challenge.transports,
        &client_identity_key,
    ) {
        Ok(p) => p,
        Err(err) => {
            abort_action_best_effort(bridge, reference.as_deref());
            return Err(err);
        }
    };

    // Step 7: Submit prepared payment via sendWith (if txid present).
    if let Some(ref prepared_txid) = txid {
        let submit = bridge.call(
            "createAction",
            json!({
                "description": "Submit prepared HTTP payment",
                "options": {
                    "sendWith": [prepared_txid],
                    "acceptDelayedBroadcast": false,
                },
            }),
        )?;
        if let Some(results) = submit.get("sendWithResults").and_then(Value::as_array) {
            let accepted = results.iter().any(|r| {
                r.get("txid").and_then(Value::as_str).is_some_and(|t| t.eq_ignore_ascii_case(prepared_txid))
                    && matches!(
                        r.get("status").and_then(Value::as_str),
                        Some("unproven" | "sending" | "completed" | "sent")
                    )
            });
            if !accepted {
                return Err(CliError::runtime(format!(
                    "Prepared payment {prepared_txid} was not affirmatively accepted by sendWith; reconcile before retrying"
                )));
            }
        }
    }

    // Step 8: Send the paid retry request ONCE (never double-spend on a second 402).
    let paid_resp = send_http_request(
        &http_client,
        &opts.method,
        &opts.url,
        &prepared.headers,
        prepared.body.as_deref(),
        opts.max_body_bytes,
        cfg.verbose,
    )?;

    let satoshis_paid = header_str(&paid_resp.headers, HEADER_PAYMENT_SATOSHIS_PAID)
        .and_then(|s| s.parse::<u64>().ok())
        .or(Some(challenge.satoshis_required));

    let outcome = if (200..300).contains(&paid_resp.status) {
        PaymentOutcomeStatus::Paid
    } else if paid_resp.status == 402 {
        PaymentOutcomeStatus::RejectedByServer
    } else {
        PaymentOutcomeStatus::PaidHttpError
    };

    let response = summarize_response(&paid_resp, opts.out_path.as_deref())?;

    Ok(Brc105HttpReport {
        schema: HTTP_BRC105_SCHEMA.to_string(),
        schema_version: HTTP_BRC105_SCHEMA_VERSION,
        request: req_summary,
        initial_status: 402,
        payment: PaymentSummary {
            required: true,
            status: outcome,
            dry_run: false,
            max_sats: opts.max_sats,
            satoshis_required: Some(challenge.satoshis_required),
            satoshis_paid,
            txid,
            transport: Some(prepared.transport),
            server_identity_key: Some(challenge.server_identity_key),
            client_identity_key: Some(client_identity_key),
            payment_bytes: Some(payment_bytes),
            payment_sha256: Some(payment_sha256),
            remittance_sha256: Some(remittance_sha256),
            challenge: Some(challenge_view),
        },
        response,
    })
}

fn print_human_report(report: &Brc105HttpReport, printer: Printer) {
    let status_badge = if report.response.ok {
        printer.badge_ok(&format!("HTTP {}", report.response.status))
    } else if report.response.status == 402 {
        printer.badge_warn("HTTP 402 Payment Required")
    } else {
        printer.badge_err(&format!("HTTP {}", report.response.status))
    };

    let payment_str = match report.payment.status {
        PaymentOutcomeStatus::NotRequired => "none (free)".to_string(),
        PaymentOutcomeStatus::DryRunUnpaid => format!(
            "dry-run ({} required; max {} sats)",
            format_sats(report.payment.satoshis_required.unwrap_or(0) as i64),
            report.payment.max_sats
        ),
        PaymentOutcomeStatus::Paid => format!(
            "paid {} via {}",
            format_sats(report.payment.satoshis_paid.unwrap_or(0) as i64),
            report
                .payment
                .transport
                .map_or("header", PaymentTransport::as_str)
        ),
        PaymentOutcomeStatus::PaidHttpError => format!(
            "paid {} (server returned HTTP {})",
            format_sats(report.payment.satoshis_paid.unwrap_or(0) as i64),
            report.response.status
        ),
        PaymentOutcomeStatus::RejectedByServer => format!(
            "rejected by server (txid: {}, not retried)",
            report.payment.txid.as_deref().unwrap_or("-")
        ),
    };

    let mut rows = vec![
        ("Request", format!("{} {}", report.request.method, report.request.url)),
        ("Status", status_badge),
        ("Payment", payment_str),
    ];
    if let Some(txid) = &report.payment.txid {
        rows.push(("TxID", printer.abbreviate(txid, 14, 12)));
    }
    if let Some(path) = &report.response.saved_to {
        rows.push(("Saved", path.clone()));
    }
    printer.kv_card("BRC-105 HTTP Response", &rows);

    if let Some(body) = &report.response.body {
        println!("{body}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read as IoRead, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::thread;

    // Canonical secp256k1 generator point G (compressed) and 2*G (compressed).
    const SERVER_PUBKEY: &str =
        "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
    const CLIENT_PUBKEY: &str =
        "02c6047f9441ed7d6d3045406e95c07cd85c778e4b8cef3ca7abac09b95c709ee5";
    const DERIVED_PUBKEY: &str =
        "02f9308a019258c31049344f85f89d5229b531c845836f99b08601f113bce036f9";
    const SAMPLE_TXID: &str =
        "1111111111111111111111111111111111111111111111111111111111111111";
    const KNOWN_TXID_A: &str =
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const KNOWN_TXID_B: &str =
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    #[derive(Debug, Clone)]
    struct RecordedHttpRequest {
        method: String,
        path: String,
        headers: BTreeMap<String, String>,
        body: Vec<u8>,
    }

    fn read_http_request(stream: &mut std::net::TcpStream) -> RecordedHttpRequest {
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut request_line = String::new();
        reader.read_line(&mut request_line).unwrap();
        let mut parts = request_line.split_whitespace();
        let method = parts.next().unwrap_or("GET").to_string();
        let path = parts.next().unwrap_or("/").to_string();
        let mut headers = BTreeMap::new();
        let mut content_length = 0usize;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let trimmed = line.trim_end();
            if trimmed.is_empty() {
                break;
            }
            if let Some((k, v)) = trimmed.split_once(':') {
                let key = k.trim().to_ascii_lowercase();
                let val = v.trim().to_string();
                if key == "content-length" {
                    content_length = val.parse().unwrap_or(0);
                }
                headers.insert(key, val);
            }
        }
        let mut body = vec![0u8; content_length];
        if content_length > 0 {
            reader.read_exact(&mut body).unwrap();
        }
        RecordedHttpRequest {
            method,
            path,
            headers,
            body,
        }
    }

    fn spawn_scripted_http_server<F>(
        expected_requests: usize,
        handler: F,
    ) -> (String, Arc<Mutex<Vec<RecordedHttpRequest>>>)
    where
        F: Fn(usize, &RecordedHttpRequest) -> (u16, Vec<(String, String)>, Vec<u8>)
            + Send
            + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let rec_clone = Arc::clone(&recorded);
        thread::spawn(move || {
            for idx in 0..expected_requests {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let req = read_http_request(&mut stream);
                let (status, resp_headers, resp_body) = handler(idx, &req);
                rec_clone.lock().unwrap().push(req);
                let reason = match status {
                    200 => "OK",
                    402 => "Payment Required",
                    500 => "Internal Server Error",
                    _ => "Status",
                };
                let mut raw = format!("HTTP/1.1 {status} {reason}\r\n");
                for (k, v) in resp_headers {
                    raw.push_str(&format!("{k}: {v}\r\n"));
                }
                raw.push_str(&format!(
                    "Content-Length: {}\r\nConnection: close\r\n\r\n",
                    resp_body.len()
                ));
                let _ = stream.write_all(raw.as_bytes());
                let _ = stream.write_all(&resp_body);
            }
        });
        (format!("http://{addr}"), recorded)
    }

    type BridgeCallLog = Arc<Mutex<Vec<(String, Value)>>>;

    fn spawn_recording_bridge<F>(
        expected_calls: usize,
        handler: F,
    ) -> (String, BridgeCallLog)
    where
        F: Fn(&str, &Value) -> (u16, Value) + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let calls_clone = Arc::clone(&calls);
        thread::spawn(move || {
            for _ in 0..expected_calls {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let req = read_http_request(&mut stream);
                let endpoint = req.path.trim_start_matches('/').to_string();
                let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
                let (status, resp_val) = handler(&endpoint, &body);
                calls_clone.lock().unwrap().push((endpoint, body));
                let resp_str = resp_val.to_string();
                let raw = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_str}",
                    resp_str.len()
                );
                let _ = stream.write_all(raw.as_bytes());
            }
        });
        (format!("http://{addr}"), calls)
    }

    fn test_runtime_config(bridge_url: &str) -> RuntimeConfig {
        RuntimeConfig {
            profile_name: "test".to_string(),
            bridge_url: bridge_url.to_string(),
            origin: "http://localhost".to_string(),
            format: crate::output::OutputFormat::Json,
            format_explicit: true,
            timeout_secs: 5,
            no_color: true,
            quiet: false,
            verbose: false,
            full: false,
        }
    }

    #[test]
    fn p2pkh_locking_script_matches_bitcoin_generator_vector() {
        // HASH160(0279be66...1798) == 751e76e8199196d454941c45d1b3a323f1433bd6
        let script = p2pkh_locking_script_hex(SERVER_PUBKEY).unwrap();
        assert_eq!(script, "76a914751e76e8199196d454941c45d1b3a323f1433bd688ac");
        assert!(p2pkh_locking_script_hex("04deadbeef").is_err());
        assert!(p2pkh_locking_script_hex("not-a-key").is_err());
    }

    #[test]
    fn parses_and_validates_brc105_challenge_headers_strictly() {
        let mut h = HeaderMap::new();
        h.insert(HEADER_PAYMENT_VERSION, HeaderValue::from_static("1.0"));
        h.insert(HEADER_PAYMENT_SATOSHIS_REQUIRED, HeaderValue::from_static("250"));
        h.insert(HEADER_AUTH_IDENTITY_KEY, HeaderValue::from_static(SERVER_PUBKEY));
        h.insert(HEADER_PAYMENT_DERIVATION_PREFIX, HeaderValue::from_static("cHJlZml4LTE="));
        h.insert(HEADER_PAYMENT_TRANSPORTS, HeaderValue::from_static("header, multipart, ignored"));
        h.insert(
            HEADER_PAYMENT_KNOWN_TXIDS,
            HeaderValue::from_str(&format!("{}, invalid, {}, {}", KNOWN_TXID_A.to_uppercase(), KNOWN_TXID_B, KNOWN_TXID_A)).unwrap(),
        );

        let c = parse_brc105_challenge(&h).unwrap();
        assert_eq!(c.payment_version, "1.0");
        assert_eq!(c.satoshis_required, 250);
        assert_eq!(c.server_identity_key, SERVER_PUBKEY);
        assert_eq!(c.derivation_prefix, "cHJlZml4LTE=");
        assert!(c.transports.contains(&PaymentTransport::Header));
        assert!(c.transports.contains(&PaymentTransport::Multipart));
        assert_eq!(c.known_txids, vec![KNOWN_TXID_A.to_string(), KNOWN_TXID_B.to_string()]);

        // Unsupported version fails.
        let mut bad_ver = h.clone();
        bad_ver.insert(HEADER_PAYMENT_VERSION, HeaderValue::from_static("2.0"));
        assert!(parse_brc105_challenge(&bad_ver).is_err());

        // Zero satoshis fails.
        let mut bad_sats = h.clone();
        bad_sats.insert(HEADER_PAYMENT_SATOSHIS_REQUIRED, HeaderValue::from_static("0"));
        assert!(parse_brc105_challenge(&bad_sats).is_err());

        // Leading zero or negative satoshis fails.
        bad_sats.insert(HEADER_PAYMENT_SATOSHIS_REQUIRED, HeaderValue::from_static("010"));
        assert!(parse_brc105_challenge(&bad_sats).is_err());
        bad_sats.insert(HEADER_PAYMENT_SATOSHIS_REQUIRED, HeaderValue::from_static("-5"));
        assert!(parse_brc105_challenge(&bad_sats).is_err());

        // Invalid pubkey fails.
        let mut bad_key = h.clone();
        bad_key.insert(HEADER_AUTH_IDENTITY_KEY, HeaderValue::from_static("02zzzz"));
        assert!(parse_brc105_challenge(&bad_key).is_err());

        // Whitespace in derivation prefix fails.
        let mut bad_prefix = h.clone();
        bad_prefix.insert(HEADER_PAYMENT_DERIVATION_PREFIX, HeaderValue::from_static("bad prefix"));
        assert!(parse_brc105_challenge(&bad_prefix).is_err());

        // Empty supported transports fails.
        let mut bad_transport = h.clone();
        bad_transport.insert(HEADER_PAYMENT_TRANSPORTS, HeaderValue::from_static("carrier-pigeon"));
        assert!(parse_brc105_challenge(&bad_transport).is_err());
    }

    #[test]
    fn max_sats_guard_blocks_oversized_challenge_with_zero_bridge_calls() {
        let (http_url, http_reqs) = spawn_scripted_http_server(1, |_, _| {
            (
                402,
                vec![
                    (HEADER_PAYMENT_VERSION.to_string(), "1.0".to_string()),
                    (HEADER_PAYMENT_SATOSHIS_REQUIRED.to_string(), "5000".to_string()),
                    (HEADER_AUTH_IDENTITY_KEY.to_string(), SERVER_PUBKEY.to_string()),
                    (HEADER_PAYMENT_DERIVATION_PREFIX.to_string(), "cHJlZml4".to_string()),
                ],
                b"payment required".to_vec(),
            )
        });
        let (bridge_url, bridge_calls) = spawn_recording_bridge(0, |_, _| (500, json!({})));
        let bridge = BridgeClient::new(&bridge_url, "http://localhost", 5, false).unwrap();
        let cfg = test_runtime_config(&bridge_url);

        let opts = HttpRequestArgs {
            url: format!("{http_url}/paid"),
            max_sats: 1000,
            ..HttpRequestArgs::default()
        };
        let err = execute_brc105_request(&bridge, &cfg, &opts).unwrap_err();
        assert!(err.message.contains("5000"));
        assert!(err.message.contains("1000"));
        assert!(err.message.contains("no funds spent"));
        assert_eq!(http_reqs.lock().unwrap().len(), 1);
        assert_eq!(bridge_calls.lock().unwrap().len(), 0);
    }

    #[test]
    fn dry_run_returns_redacted_challenge_without_touching_wallet() {
        let raw_prefix = "c2VjcmV0LXByZWZpeC0xMjM=";
        let (http_url, _) = spawn_scripted_http_server(1, move |_, _| {
            (
                402,
                vec![
                    (HEADER_PAYMENT_VERSION.to_string(), "1.0".to_string()),
                    (HEADER_PAYMENT_SATOSHIS_REQUIRED.to_string(), "42".to_string()),
                    (HEADER_AUTH_IDENTITY_KEY.to_string(), SERVER_PUBKEY.to_string()),
                    (HEADER_PAYMENT_DERIVATION_PREFIX.to_string(), raw_prefix.to_string()),
                    ("Set-Cookie".to_string(), "session=topsecret".to_string()),
                ],
                br#"{"error":"payment_required"}"#.to_vec(),
            )
        });
        let (bridge_url, bridge_calls) = spawn_recording_bridge(0, |_, _| (500, json!({})));
        let bridge = BridgeClient::new(&bridge_url, "http://localhost", 5, false).unwrap();
        let cfg = test_runtime_config(&bridge_url);

        let opts = HttpRequestArgs {
            url: format!("{http_url}/quote"),
            max_sats: 100,
            dry_run: true,
            ..HttpRequestArgs::default()
        };
        let report = execute_brc105_request(&bridge, &cfg, &opts).unwrap();
        assert_eq!(report.schema, HTTP_BRC105_SCHEMA);
        assert_eq!(report.initial_status, 402);
        assert_eq!(report.response.status, 402);
        assert_eq!(report.payment.status, PaymentOutcomeStatus::DryRunUnpaid);
        assert_eq!(report.payment.satoshis_required, Some(42));
        assert!(report.payment.txid.is_none());
        assert!(report.payment.challenge.as_ref().unwrap().within_budget);
        assert_eq!(bridge_calls.lock().unwrap().len(), 0);

        let serialized = serde_json::to_string(&report).unwrap();
        assert!(!serialized.contains(raw_prefix));
        assert!(!serialized.contains("session=topsecret"));
    }

    #[test]
    fn end_to_end_402_payment_over_header_transport_and_redacted_json() {
        let raw_prefix = "cHJlZml4LWhlYWRlcg==";
        let fake_beef: Vec<u8> = vec![0x01, 0x00, 0xbe, 0xef, 0xde, 0xad, 0xbe, 0xef];
        let fake_beef_b64 = BASE64.encode(&fake_beef);

        let (http_url, http_reqs) = spawn_scripted_http_server(2, move |idx, req| {
            if idx == 0 {
                (
                    402,
                    vec![
                        (HEADER_PAYMENT_VERSION.to_string(), "1.0".to_string()),
                        (HEADER_PAYMENT_SATOSHIS_REQUIRED.to_string(), "125".to_string()),
                        (HEADER_AUTH_IDENTITY_KEY.to_string(), SERVER_PUBKEY.to_string()),
                        (HEADER_PAYMENT_DERIVATION_PREFIX.to_string(), raw_prefix.to_string()),
                        (HEADER_PAYMENT_KNOWN_TXIDS.to_string(), KNOWN_TXID_A.to_string()),
                    ],
                    b"pay me".to_vec(),
                )
            } else {
                let pay_hdr = req.headers.get(HEADER_PAYMENT).expect("missing x-bsv-payment");
                assert_eq!(req.method, "GET");
                let pay_json: Value = serde_json::from_str(pay_hdr).unwrap();
                assert_eq!(pay_json["derivationPrefix"], json!(raw_prefix));
                assert!(pay_json["derivationSuffix"].as_str().unwrap().len() >= 16);
                assert_eq!(pay_json["transaction"], json!(fake_beef_b64));
                assert_eq!(
                    req.headers.get(HEADER_AUTH_IDENTITY_KEY).map(String::as_str),
                    Some(CLIENT_PUBKEY)
                );
                (
                    200,
                    vec![
                        ("Content-Type".to_string(), "application/json".to_string()),
                        (HEADER_PAYMENT_SATOSHIS_PAID.to_string(), "125".to_string()),
                    ],
                    br#"{"result":"premium-data","ok":true}"#.to_vec(),
                )
            }
        });

        let fake_beef_for_bridge = fake_beef.clone();
        let (bridge_url, bridge_calls) = spawn_recording_bridge(4, move |endpoint, body| {
            match endpoint {
                "getPublicKey" => {
                    if body.get("identityKey").and_then(Value::as_bool) == Some(true) {
                        (200, json!({ "publicKey": CLIENT_PUBKEY }))
                    } else {
                        assert_eq!(body["protocolID"], json!([2, "3241645161d8"]));
                        assert_eq!(body["counterparty"], json!(SERVER_PUBKEY));
                        (200, json!({ "publicKey": DERIVED_PUBKEY }))
                    }
                }
                "createAction" => {
                    if body["options"].get("sendWith").is_some() {
                        assert_eq!(body["options"]["sendWith"], json!([SAMPLE_TXID]));
                        (
                            200,
                            json!({
                                "sendWithResults": [{"txid": SAMPLE_TXID, "status": "unproven"}]
                            }),
                        )
                    } else {
                        assert_eq!(body["outputs"][0]["satoshis"], json!(125));
                        let expected_script = p2pkh_locking_script_hex(DERIVED_PUBKEY).unwrap();
                        assert_eq!(body["outputs"][0]["lockingScript"], json!(expected_script));
                        assert_eq!(body["options"]["noSend"], json!(true));
                        assert_eq!(body["options"]["knownTxids"], json!([KNOWN_TXID_A]));
                        let label0 = body["labels"][0].as_str().unwrap();
                        assert!(label0.starts_with("brc105 "));
                        (
                            200,
                            json!({
                                "txid": SAMPLE_TXID,
                                "tx": fake_beef_for_bridge,
                            }),
                        )
                    }
                }
                other => panic!("unexpected bridge call: {other}"),
            }
        });

        let bridge = BridgeClient::new(&bridge_url, "http://localhost", 5, false).unwrap();
        let cfg = test_runtime_config(&bridge_url);
        let opts = HttpRequestArgs {
            url: format!("{http_url}/v1/data"),
            headers: vec![("Authorization".to_string(), "Bearer super-secret-jwt".to_string())],
            max_sats: 500,
            labels: vec!["ai-agent".to_string()],
            ..HttpRequestArgs::default()
        };

        let report = execute_brc105_request(&bridge, &cfg, &opts).unwrap();
        assert_eq!(report.schema, HTTP_BRC105_SCHEMA);
        assert_eq!(report.initial_status, 402);
        assert_eq!(report.response.status, 200);
        assert!(report.response.ok);
        assert_eq!(report.payment.status, PaymentOutcomeStatus::Paid);
        assert_eq!(report.payment.satoshis_required, Some(125));
        assert_eq!(report.payment.satoshis_paid, Some(125));
        assert_eq!(report.payment.txid.as_deref(), Some(SAMPLE_TXID));
        assert_eq!(report.payment.transport, Some(PaymentTransport::Header));
        assert_eq!(report.response.json, Some(json!({ "result": "premium-data", "ok": true })));
        assert_eq!(http_reqs.lock().unwrap().len(), 2);
        assert_eq!(bridge_calls.lock().unwrap().len(), 4);

        // Ensure raw BEEF, raw derivationPrefix, and Authorization secret never leak.
        let serialized = serde_json::to_string(&report).unwrap();
        assert!(!serialized.contains(raw_prefix));
        assert!(!serialized.contains(&BASE64.encode(&fake_beef)));
        assert!(!serialized.contains("super-secret-jwt"));
    }

    #[test]
    fn multipart_fallback_works_when_payment_exceeds_header_limit() {
        let large_beef = vec![0x42u8; 256];
        let (http_url, http_reqs) = spawn_scripted_http_server(2, |idx, req| {
            if idx == 0 {
                (
                    402,
                    vec![
                        (HEADER_PAYMENT_VERSION.to_string(), "1.0".to_string()),
                        (HEADER_PAYMENT_SATOSHIS_REQUIRED.to_string(), "50".to_string()),
                        (HEADER_AUTH_IDENTITY_KEY.to_string(), SERVER_PUBKEY.to_string()),
                        (HEADER_PAYMENT_DERIVATION_PREFIX.to_string(), "bXBfMQ==".to_string()),
                        (HEADER_PAYMENT_TRANSPORTS.to_string(), "header, multipart".to_string()),
                    ],
                    b"pay".to_vec(),
                )
            } else {
                assert_eq!(req.method, "POST");
                assert!(!req.headers.contains_key(HEADER_PAYMENT));
                let ct = req.headers.get("content-type").unwrap();
                assert!(ct.starts_with("multipart/form-data; boundary=----BsvPayment"));
                let body_str = String::from_utf8_lossy(&req.body);
                assert!(body_str.contains("name=\"x-bsv-payment\""));
                assert!(body_str.contains("name=\"body\""));
                assert!(body_str.contains("hello-payload"));
                (
                    200,
                    vec![("Content-Type".to_string(), "text/plain".to_string())],
                    b"accepted-multipart".to_vec(),
                )
            }
        });
        let (bridge_url, _) = spawn_recording_bridge(4, move |endpoint, body| match endpoint {
            "getPublicKey" => {
                if body.get("identityKey").and_then(Value::as_bool) == Some(true) {
                    (200, json!({ "publicKey": CLIENT_PUBKEY }))
                } else {
                    (200, json!({ "publicKey": DERIVED_PUBKEY }))
                }
            }
            "createAction" => {
                if body["options"].get("sendWith").is_some() {
                    (200, json!({ "sendWithResults": [{"txid": SAMPLE_TXID, "status": "unproven"}] }))
                } else {
                    (200, json!({ "txid": SAMPLE_TXID, "tx": large_beef }))
                }
            }
            _ => (500, json!({})),
        });

        let bridge = BridgeClient::new(&bridge_url, "http://localhost", 5, false).unwrap();
        let cfg = test_runtime_config(&bridge_url);
        let opts = HttpRequestArgs {
            url: format!("{http_url}/submit"),
            method: "POST".to_string(),
            headers: vec![("Content-Type".to_string(), "text/plain".to_string())],
            body: Some(b"hello-payload".to_vec()),
            content_type: Some("text/plain".to_string()),
            max_sats: 100,
            max_payment_header_bytes: 64, // force multipart fallback
            ..HttpRequestArgs::default()
        };

        let report = execute_brc105_request(&bridge, &cfg, &opts).unwrap();
        assert_eq!(report.payment.transport, Some(PaymentTransport::Multipart));
        assert_eq!(report.payment.status, PaymentOutcomeStatus::Paid);
        assert_eq!(report.response.body.as_deref(), Some("accepted-multipart"));
        assert_eq!(http_reqs.lock().unwrap().len(), 2);
    }

    #[test]
    fn aborts_prepared_action_if_header_overflows_without_multipart() {
        let large_beef = vec![0x99u8; 256];
        let (http_url, _) = spawn_scripted_http_server(1, |_, _| {
            (
                402,
                vec![
                    (HEADER_PAYMENT_VERSION.to_string(), "1.0".to_string()),
                    (HEADER_PAYMENT_SATOSHIS_REQUIRED.to_string(), "50".to_string()),
                    (HEADER_AUTH_IDENTITY_KEY.to_string(), SERVER_PUBKEY.to_string()),
                    (HEADER_PAYMENT_DERIVATION_PREFIX.to_string(), "b25seS1oZWFkZXI=".to_string()),
                ],
                b"pay".to_vec(),
            )
        });
        let (bridge_url, bridge_calls) =
            spawn_recording_bridge(4, move |endpoint, body| match endpoint {
                "getPublicKey" => {
                    if body.get("identityKey").and_then(Value::as_bool) == Some(true) {
                        (200, json!({ "publicKey": CLIENT_PUBKEY }))
                    } else {
                        (200, json!({ "publicKey": DERIVED_PUBKEY }))
                    }
                }
                "createAction" => (200, json!({ "txid": SAMPLE_TXID, "tx": large_beef })),
                "abortAction" => (200, json!({ "aborted": true })),
                _ => (500, json!({})),
            });

        let bridge = BridgeClient::new(&bridge_url, "http://localhost", 5, false).unwrap();
        let cfg = test_runtime_config(&bridge_url);
        let opts = HttpRequestArgs {
            url: format!("{http_url}/too-big"),
            max_sats: 100,
            max_payment_header_bytes: 64,
            ..HttpRequestArgs::default()
        };

        let err = execute_brc105_request(&bridge, &cfg, &opts).unwrap_err();
        assert!(err.message.contains("multipart"));
        let calls = bridge_calls.lock().unwrap();
        assert_eq!(calls.len(), 4);
        assert_eq!(calls[3].0, "abortAction");
        assert_eq!(calls[3].1["reference"], json!(SAMPLE_TXID));
    }

    #[test]
    fn second_402_never_triggers_double_payment() {
        let fake_beef = vec![1u8, 2, 3, 4];
        let (http_url, http_reqs) = spawn_scripted_http_server(2, |_, _| {
            (
                402,
                vec![
                    (HEADER_PAYMENT_VERSION.to_string(), "1.0".to_string()),
                    (HEADER_PAYMENT_SATOSHIS_REQUIRED.to_string(), "20".to_string()),
                    (HEADER_AUTH_IDENTITY_KEY.to_string(), SERVER_PUBKEY.to_string()),
                    (HEADER_PAYMENT_DERIVATION_PREFIX.to_string(), "cHJl".to_string()),
                ],
                b"still 402".to_vec(),
            )
        });
        let (bridge_url, bridge_calls) =
            spawn_recording_bridge(4, move |endpoint, body| match endpoint {
                "getPublicKey" => {
                    if body.get("identityKey").and_then(Value::as_bool) == Some(true) {
                        (200, json!({ "publicKey": CLIENT_PUBKEY }))
                    } else {
                        (200, json!({ "publicKey": DERIVED_PUBKEY }))
                    }
                }
                "createAction" => {
                    if body["options"].get("sendWith").is_some() {
                        (200, json!({ "sendWithResults": [{"txid": SAMPLE_TXID, "status": "unproven"}] }))
                    } else {
                        (200, json!({ "txid": SAMPLE_TXID, "tx": fake_beef }))
                    }
                }
                _ => (500, json!({})),
            });

        let bridge = BridgeClient::new(&bridge_url, "http://localhost", 5, false).unwrap();
        let cfg = test_runtime_config(&bridge_url);
        let opts = HttpRequestArgs {
            url: format!("{http_url}/flaky"),
            max_sats: 100,
            ..HttpRequestArgs::default()
        };

        let report = execute_brc105_request(&bridge, &cfg, &opts).unwrap();
        assert_eq!(report.response.status, 402);
        assert_eq!(report.payment.status, PaymentOutcomeStatus::RejectedByServer);
        assert_eq!(report.payment.txid.as_deref(), Some(SAMPLE_TXID));
        assert_eq!(http_reqs.lock().unwrap().len(), 2);
        assert_eq!(bridge_calls.lock().unwrap().len(), 4);
    }

    #[test]
    fn free_200_passthrough_skips_bridge_entirely_and_arg_parser_enforces_guards() {
        let (http_url, _) = spawn_scripted_http_server(1, |_, _| {
            (
                200,
                vec![("Content-Type".to_string(), "application/json".to_string())],
                br#"{"free":true}"#.to_vec(),
            )
        });
        let (bridge_url, bridge_calls) = spawn_recording_bridge(0, |_, _| (500, json!({})));
        let bridge = BridgeClient::new(&bridge_url, "http://localhost", 5, false).unwrap();
        let cfg = test_runtime_config(&bridge_url);

        let opts = HttpRequestArgs {
            url: format!("{http_url}/free"),
            ..HttpRequestArgs::default()
        };
        let report = execute_brc105_request(&bridge, &cfg, &opts).unwrap();
        assert_eq!(report.payment.status, PaymentOutcomeStatus::NotRequired);
        assert!(!report.payment.required);
        assert_eq!(report.response.json, Some(json!({ "free": true })));
        assert_eq!(bridge_calls.lock().unwrap().len(), 0);

        // URL scheme & x-bsv-payment header guards.
        assert!(parse_http_args(&["file:///etc/passwd".to_string()]).is_err());
        assert!(parse_http_args(&[
            "https://example.com/api".to_string(),
            "-H".to_string(),
            "x-bsv-payment: fake".to_string(),
        ])
        .is_err());
        assert_eq!(
            sanitize_url_for_report("https://alice:hunter2@api.example.com/v1?x=1"),
            "https://api.example.com/v1?x=1"
        );

        // Inline JSON body defaults method to POST and Content-Type to application/json.
        let parsed = parse_http_args(&[
            "https://api.example.com/v1".to_string(),
            "--data".to_string(),
            r#"{"hello":1}"#.to_string(),
            "--max-sats".to_string(),
            "250".to_string(),
        ])
        .unwrap();
        assert_eq!(parsed.method, "POST");
        assert_eq!(parsed.max_sats, 250);
        assert_eq!(parsed.content_type.as_deref(), Some("application/json"));
    }
}
