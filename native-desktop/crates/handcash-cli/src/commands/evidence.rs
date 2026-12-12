// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Scoped, read-only AI-agent evidence query commands (`handcash evidence ...`).
//!
//! Talks exclusively to HandCash Desktop over its local BRC-100 HTTP bridge using
//! a strict read-only method allowlist. Explicitly distinguishes verified/settled
//! evidence (confirmed / Merkle- or BEEF-backed / BRC-150 origin-verified) from
//! unconfirmed, proposed/draft, failed, or unknown state, and strips/redacts all
//! private keys, derivation secrets, certificate keyrings, and raw BEEF payloads.

use crate::bridge::{BridgeClient, CliError};
use crate::commands::trust::{LEGACY_HANDCASH_CERTIFIER_KEY, PINNED_HANDCASH_ROOT_KEY};
use crate::config::RuntimeConfig;
use crate::output::{format_sats, OutputFormat, Printer};
use handcash_primitives::encoding::sha256;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
use std::time::{SystemTime, UNIX_EPOCH};

pub const EVIDENCE_SCHEMA_VERSION: u32 = 1;
pub const SUMMARY_SCHEMA: &str = "handcash.evidence.summary.v1";
pub const RECEIPTS_SCHEMA: &str = "handcash.evidence.receipts.v1";
pub const HOLDINGS_SCHEMA: &str = "handcash.evidence.holdings.v1";
pub const CERTIFICATES_SCHEMA: &str = "handcash.evidence.certificates.v1";

const MAX_RECEIPTS_LIMIT: u64 = 200;
const MAX_HOLDINGS_LIMIT: u64 = 500;
const MAX_CERTS_LIMIT: u64 = 200;

/// Strict allowlist of BRC-100 bridge methods permitted in read-only evidence mode.
pub const READ_ONLY_BRIDGE_METHODS: &[&str] = &[
    "health",
    "getVersion",
    "getNetwork",
    "isAuthenticated",
    "getHeight",
    "getPublicKey",
    "getBalance",
    "listActions",
    "listOutputs",
    "listCertificates",
    "listBntAssets",
    "listCountersignedAssets",
];

/// Thin guard enforcing that `handcash evidence` can never invoke a write, signing,
/// decryption, or secret-exposing BRC-100 bridge method.
#[derive(Debug, Clone, Copy)]
pub struct ReadOnlyBridge<'a> {
    inner: &'a BridgeClient,
}

impl<'a> ReadOnlyBridge<'a> {
    pub fn new(inner: &'a BridgeClient) -> Self {
        Self { inner }
    }

    pub fn validate_call(method: &str, body: &Value) -> Result<(), CliError> {
        let endpoint = method.trim_start_matches('/');
        if !READ_ONLY_BRIDGE_METHODS.contains(&endpoint) {
            return Err(CliError::runtime(format!(
                "Refused non-read-only bridge method '{endpoint}' in evidence mode"
            )));
        }
        if endpoint == "getPublicKey" {
            let is_identity = body
                .get("identityKey")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if !is_identity || body.get("protocolID").is_some() || body.get("keyID").is_some() {
                return Err(CliError::runtime(
                    "Evidence mode only permits getPublicKey with identityKey=true",
                ));
            }
        }
        if endpoint == "listOutputs" {
            if body
                .get("includeCustomInstructions")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                return Err(CliError::runtime(
                    "Evidence mode refuses includeCustomInstructions=true to protect custody secrets",
                ));
            }
            if let Some(inc) = body.get("include").and_then(Value::as_str) {
                let lower = inc.to_ascii_lowercase();
                if lower.contains("script") || lower.contains("transaction") {
                    return Err(CliError::runtime(
                        "Evidence mode refuses raw script/transaction dumps on listOutputs",
                    ));
                }
            }
        }
        Ok(())
    }

    pub fn call(&self, method: &str, body: Value) -> Result<Value, CliError> {
        Self::validate_call(method, &body)?;
        self.inner.call(method, body)
    }
}

/// Canonical evidence classification separating settled facts from proposals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceState {
    /// Confirmed on-chain, completed with Merkle/BEEF backing, or BRC-150 origin-verified.
    VerifiedSettled,
    /// Broadcast / in-flight / local unverified projection without settlement proof.
    Unconfirmed,
    /// Local draft, unsigned, nosend, or pending proposal that has not settled.
    Proposed,
    /// Failed, aborted, rejected, revoked, or double-spent.
    Failed,
    /// Fail-closed fallback for unrecognized or missing state metadata.
    Unknown,
}

impl EvidenceState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::VerifiedSettled => "verified_settled",
            Self::Unconfirmed => "unconfirmed",
            Self::Proposed => "proposed",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
        }
    }

    pub const fn is_settled(self) -> bool {
        matches!(self, Self::VerifiedSettled)
    }

    pub const fn is_proposal(self) -> bool {
        matches!(self, Self::Proposed)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateFilter {
    All,
    Settled,
    Unconfirmed,
    Proposed,
    Failed,
}

impl StateFilter {
    pub fn parse(raw: &str) -> Result<Self, CliError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "all" => Ok(Self::All),
            "settled" | "verified" | "verified_settled" => Ok(Self::Settled),
            "unconfirmed" | "pending" => Ok(Self::Unconfirmed),
            "proposed" | "proposal" | "draft" => Ok(Self::Proposed),
            "failed" | "revoked" => Ok(Self::Failed),
            other => Err(CliError::usage(format!(
                "Invalid --state '{other}'. Expected one of: all, settled, unconfirmed, proposed, failed"
            ))),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Settled => "settled",
            Self::Unconfirmed => "unconfirmed",
            Self::Proposed => "proposed",
            Self::Failed => "failed",
        }
    }

    pub fn matches(self, state: EvidenceState) -> bool {
        match self {
            Self::All => true,
            Self::Settled => state == EvidenceState::VerifiedSettled,
            Self::Unconfirmed => matches!(state, EvidenceState::Unconfirmed | EvidenceState::Unknown),
            Self::Proposed => state == EvidenceState::Proposed,
            Self::Failed => state == EvidenceState::Failed,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RedactionReport {
    pub private_keys_excluded: bool,
    pub raw_secrets_excluded: bool,
    pub raw_beef_excluded: bool,
    pub custom_instructions_excluded: bool,
    pub certificate_keyrings_excluded: bool,
    pub redacted_fields_count: usize,
    pub redacted_field_names: Vec<String>,
}

impl RedactionReport {
    pub fn from_names(names: &BTreeSet<String>, count: usize) -> Self {
        Self {
            private_keys_excluded: true,
            raw_secrets_excluded: true,
            raw_beef_excluded: true,
            custom_instructions_excluded: true,
            certificate_keyrings_excluded: true,
            redacted_fields_count: count,
            redacted_field_names: names.iter().cloned().collect(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceScope {
    pub bridge_url: String,
    pub origin: String,
    pub network: String,
    pub chain_height: Option<u64>,
    pub authenticated: bool,
    pub identity_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state_filter: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub baskets: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub certifiers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub types: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub txid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include_tokens: Option<bool>,
    pub settled_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BalanceEvidence {
    pub confirmed_sats: Option<i64>,
    pub spendable_sats: i64,
    pub unconfirmed_sats: i64,
    pub total_sats: i64,
    pub basis: String,
    pub confirmed_split_explicit: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReceiptEvidence {
    pub txid: Option<String>,
    pub raw_status: String,
    pub evidence_state: EvidenceState,
    pub is_settled: bool,
    pub is_proposal: bool,
    pub verification_basis: Vec<String>,
    pub beef_backed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub beef_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub block_height: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirmations: Option<u64>,
    pub satoshis: i64,
    pub direction: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub redacted_fields: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReceiptCounts {
    pub total_reported: u64,
    pub returned: usize,
    pub verified_settled: usize,
    pub unconfirmed: usize,
    pub proposed: usize,
    pub failed: usize,
    pub unknown: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReceiptsEvidenceReport {
    pub schema: String,
    pub schema_version: u32,
    pub read_only: bool,
    pub generated_at: String,
    pub scope: EvidenceScope,
    pub redaction: RedactionReport,
    pub counts: ReceiptCounts,
    pub receipts: Vec<ReceiptEvidence>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProvenanceEvidence {
    pub authenticity: String,
    pub origin_verified: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proven_origin: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HoldingEvidence {
    pub basket: String,
    pub outpoint: String,
    pub satoshis: i64,
    pub spendable: bool,
    pub evidence_state: EvidenceState,
    pub is_settled: bool,
    pub is_proposal: bool,
    pub verification_basis: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provenance: Option<ProvenanceEvidence>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub redacted_fields: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BasketHoldingsEvidence {
    pub basket: String,
    pub total_outputs_reported: u64,
    pub returned: usize,
    pub verified_settled: usize,
    pub unconfirmed: usize,
    pub proposed: usize,
    pub items: Vec<HoldingEvidence>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TokenHoldingEvidence {
    pub kind: String,
    pub asset_id: String,
    pub symbol: String,
    pub balance: String,
    pub evidence_state: EvidenceState,
    pub is_settled: bool,
    pub is_proposal: bool,
    pub verification_basis: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub redacted_fields: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TokenHoldingsEvidence {
    pub bnt: Vec<TokenHoldingEvidence>,
    pub ipt: Vec<TokenHoldingEvidence>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unavailable_endpoints: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HoldingsCounts {
    pub total_outputs_reported: u64,
    pub returned: usize,
    pub verified_settled: usize,
    pub unconfirmed: usize,
    pub proposed: usize,
    pub brc150_proven: usize,
    pub unproven_items: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HoldingsEvidenceReport {
    pub schema: String,
    pub schema_version: u32,
    pub read_only: bool,
    pub generated_at: String,
    pub scope: EvidenceScope,
    pub redaction: RedactionReport,
    pub balance: BalanceEvidence,
    pub counts: HoldingsCounts,
    pub baskets: Vec<BasketHoldingsEvidence>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens: Option<TokenHoldingsEvidence>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CertificateEvidence {
    pub certificate_type: String,
    pub serial_number: String,
    pub subject: String,
    pub certifier: String,
    pub certifier_trust: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revocation_outpoint: Option<String>,
    pub revoked: bool,
    pub signature_present: bool,
    pub evidence_state: EvidenceState,
    pub is_settled: bool,
    pub is_proposal: bool,
    pub verification_basis: Vec<String>,
    pub field_names: Vec<String>,
    pub field_count: usize,
    pub fields_redacted: bool,
    pub keyring_redacted: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub redacted_fields: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CertificateCounts {
    pub total_reported: u64,
    pub returned: usize,
    pub verified_settled: usize,
    pub unconfirmed: usize,
    pub proposed: usize,
    pub revoked: usize,
    pub handcash_certified: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CertificatesEvidenceReport {
    pub schema: String,
    pub schema_version: u32,
    pub read_only: bool,
    pub generated_at: String,
    pub scope: EvidenceScope,
    pub redaction: RedactionReport,
    pub counts: CertificateCounts,
    pub certificates: Vec<CertificateEvidence>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TrustEvidenceSummary {
    pub bridge_version: String,
    pub active_identity_key: Option<String>,
    pub matches_pinned_handcash_root: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReceiptsSummary {
    pub total_reported: u64,
    pub inspected: usize,
    pub verified_settled: usize,
    pub unconfirmed: usize,
    pub proposed: usize,
    pub failed: usize,
    pub unknown: usize,
    pub verified_settled_net_sats: i64,
    pub unconfirmed_net_sats: i64,
    pub proposed_net_sats: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BasketSummaryRow {
    pub basket: String,
    pub total_outputs_reported: u64,
    pub inspected: usize,
    pub verified_settled: usize,
    pub unconfirmed: usize,
    pub proposed: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HoldingsSummary {
    pub baskets: Vec<BasketSummaryRow>,
    pub total_outputs_reported: u64,
    pub verified_settled_outputs: usize,
    pub unconfirmed_outputs: usize,
    pub proposed_outputs: usize,
    pub brc150_proven_items: usize,
    pub unproven_items: usize,
    pub tokens_queried: bool,
    pub bnt_count: usize,
    pub ipt_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unavailable_endpoints: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SummaryEvidenceReport {
    pub schema: String,
    pub schema_version: u32,
    pub read_only: bool,
    pub generated_at: String,
    pub scope: EvidenceScope,
    pub redaction: RedactionReport,
    pub trust: TrustEvidenceSummary,
    pub balance: BalanceEvidence,
    pub receipts: ReceiptsSummary,
    pub holdings: HoldingsSummary,
    pub certificates: CertificateCounts,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Entry point for `handcash evidence <summary|receipts|holdings|certificates>`.
pub fn run_evidence(
    args: &[String],
    client: &BridgeClient,
    cfg: &RuntimeConfig,
    printer: Printer,
) -> Result<(), CliError> {
    let ro = ReadOnlyBridge::new(client);
    let (sub, sub_args) = match args.first().map(String::as_str) {
        None => ("summary", &args[0..]),
        Some(first) if first.starts_with('-') => ("summary", args),
        Some(first) => (first, &args[1..]),
    };

    // Evidence commands are designed for AI assistants and default to structured JSON
    // unless the caller explicitly asked for `--format table` or `--format plain`.
    let emit_json = !cfg.format_explicit || printer.format == OutputFormat::Json;

    match sub {
        "summary" => {
            let opts = parse_summary_args(sub_args)?;
            let report = build_summary_report(&ro, cfg, &opts)?;
            if emit_json {
                printer.print_json(&report);
            } else {
                render_summary_human(&report, printer);
            }
            Ok(())
        }
        "receipts" => {
            let opts = parse_receipts_args(sub_args)?;
            let report = build_receipts_report(&ro, cfg, &opts)?;
            if emit_json {
                printer.print_json(&report);
            } else {
                render_receipts_human(&report, printer);
            }
            Ok(())
        }
        "holdings" => {
            let opts = parse_holdings_args(sub_args)?;
            let report = build_holdings_report(&ro, cfg, &opts)?;
            if emit_json {
                printer.print_json(&report);
            } else {
                render_holdings_human(&report, printer);
            }
            Ok(())
        }
        "certificates" | "certs" => {
            let opts = parse_certificates_args(sub_args)?;
            let report = build_certificates_report(&ro, cfg, &opts)?;
            if emit_json {
                printer.print_json(&report);
            } else {
                render_certificates_human(&report, printer);
            }
            Ok(())
        }
        other => Err(CliError::usage(format!(
            "Unknown evidence subcommand '{other}'. Expected: summary, receipts, holdings, certificates"
        ))),
    }
}

#[derive(Debug, Clone)]
pub struct SummaryArgs {
    pub limit: u64,
    pub baskets: Vec<String>,
    pub labels: Vec<String>,
    pub include_tokens: bool,
    pub settled_only: bool,
}

impl Default for SummaryArgs {
    fn default() -> Self {
        Self {
            limit: 25,
            baskets: vec!["default".to_string(), "1sat".to_string()],
            labels: Vec::new(),
            include_tokens: false,
            settled_only: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ReceiptsArgs {
    pub limit: u64,
    pub offset: u64,
    pub labels: Vec<String>,
    pub txid: Option<String>,
    pub state: StateFilter,
}

impl Default for ReceiptsArgs {
    fn default() -> Self {
        Self {
            limit: 25,
            offset: 0,
            labels: Vec::new(),
            txid: None,
            state: StateFilter::All,
        }
    }
}

#[derive(Debug, Clone)]
pub struct HoldingsArgs {
    pub baskets: Vec<String>,
    pub limit: u64,
    pub offset: u64,
    pub tags: Vec<String>,
    pub include_tokens: bool,
    pub state: StateFilter,
}

impl Default for HoldingsArgs {
    fn default() -> Self {
        Self {
            baskets: vec!["default".to_string(), "1sat".to_string()],
            limit: 50,
            offset: 0,
            tags: Vec::new(),
            include_tokens: false,
            state: StateFilter::All,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CertificatesArgs {
    pub certifiers: Vec<String>,
    pub types: Vec<String>,
    pub limit: u64,
    pub offset: u64,
    pub state: StateFilter,
}

impl Default for CertificatesArgs {
    fn default() -> Self {
        Self {
            certifiers: Vec::new(),
            types: Vec::new(),
            limit: 50,
            offset: 0,
            state: StateFilter::All,
        }
    }
}

fn parse_bounded_u64(raw: &str, flag: &str, max: u64) -> Result<u64, CliError> {
    let val: u64 = raw
        .parse()
        .map_err(|_| CliError::usage(format!("Invalid {flag} '{raw}': expected non-negative integer")))?;
    if val == 0 || val > max {
        return Err(CliError::usage(format!(
            "Invalid {flag} '{raw}': expected integer between 1 and {max}"
        )));
    }
    Ok(val)
}

fn parse_summary_args(args: &[String]) -> Result<SummaryArgs, CliError> {
    let mut opts = SummaryArgs::default();
    let mut custom_baskets = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--limit" | "-n" => {
                let v = args.get(i + 1).ok_or_else(|| CliError::usage("Missing value for --limit"))?;
                opts.limit = parse_bounded_u64(v, "--limit", MAX_RECEIPTS_LIMIT)?;
                i += 2;
            }
            "--basket" | "-b" => {
                let v = args.get(i + 1).ok_or_else(|| CliError::usage("Missing value for --basket"))?;
                if !v.trim().is_empty() {
                    custom_baskets.push(v.trim().to_string());
                }
                i += 2;
            }
            "--label" => {
                let v = args.get(i + 1).ok_or_else(|| CliError::usage("Missing value for --label"))?;
                if !v.trim().is_empty() {
                    opts.labels.push(v.trim().to_string());
                }
                i += 2;
            }
            "--include-tokens" => {
                opts.include_tokens = true;
                i += 1;
            }
            "--settled-only" => {
                opts.settled_only = true;
                i += 1;
            }
            other => return Err(CliError::usage(format!("Unknown flag '{other}' for evidence summary"))),
        }
    }
    if !custom_baskets.is_empty() {
        opts.baskets = dedup_preserve_order(custom_baskets);
    }
    Ok(opts)
}

fn parse_receipts_args(args: &[String]) -> Result<ReceiptsArgs, CliError> {
    let mut opts = ReceiptsArgs::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--limit" | "-n" => {
                let v = args.get(i + 1).ok_or_else(|| CliError::usage("Missing value for --limit"))?;
                opts.limit = parse_bounded_u64(v, "--limit", MAX_RECEIPTS_LIMIT)?;
                i += 2;
            }
            "--offset" => {
                let v = args.get(i + 1).ok_or_else(|| CliError::usage("Missing value for --offset"))?;
                opts.offset = v
                    .parse()
                    .map_err(|_| CliError::usage(format!("Invalid --offset '{v}'")))?;
                i += 2;
            }
            "--label" => {
                let v = args.get(i + 1).ok_or_else(|| CliError::usage("Missing value for --label"))?;
                if !v.trim().is_empty() {
                    opts.labels.push(v.trim().to_string());
                }
                i += 2;
            }
            "--txid" => {
                let v = args.get(i + 1).ok_or_else(|| CliError::usage("Missing value for --txid"))?;
                let trimmed = v.trim().to_ascii_lowercase();
                if !is_hex_len(&trimmed, 64) {
                    return Err(CliError::usage(format!(
                        "Invalid --txid '{v}': expected 64-character hex txid"
                    )));
                }
                opts.txid = Some(trimmed);
                i += 2;
            }
            "--state" => {
                let v = args.get(i + 1).ok_or_else(|| CliError::usage("Missing value for --state"))?;
                opts.state = StateFilter::parse(v)?;
                i += 2;
            }
            "--settled-only" => {
                opts.state = StateFilter::Settled;
                i += 1;
            }
            other => return Err(CliError::usage(format!("Unknown flag '{other}' for evidence receipts"))),
        }
    }
    Ok(opts)
}

fn parse_holdings_args(args: &[String]) -> Result<HoldingsArgs, CliError> {
    let mut opts = HoldingsArgs::default();
    let mut custom_baskets = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--basket" | "-b" => {
                let v = args.get(i + 1).ok_or_else(|| CliError::usage("Missing value for --basket"))?;
                if !v.trim().is_empty() {
                    custom_baskets.push(v.trim().to_string());
                }
                i += 2;
            }
            "--limit" | "-n" => {
                let v = args.get(i + 1).ok_or_else(|| CliError::usage("Missing value for --limit"))?;
                opts.limit = parse_bounded_u64(v, "--limit", MAX_HOLDINGS_LIMIT)?;
                i += 2;
            }
            "--offset" => {
                let v = args.get(i + 1).ok_or_else(|| CliError::usage("Missing value for --offset"))?;
                opts.offset = v
                    .parse()
                    .map_err(|_| CliError::usage(format!("Invalid --offset '{v}'")))?;
                i += 2;
            }
            "--tag" => {
                let v = args.get(i + 1).ok_or_else(|| CliError::usage("Missing value for --tag"))?;
                if !v.trim().is_empty() {
                    opts.tags.push(v.trim().to_string());
                }
                i += 2;
            }
            "--include-tokens" => {
                opts.include_tokens = true;
                i += 1;
            }
            "--state" => {
                let v = args.get(i + 1).ok_or_else(|| CliError::usage("Missing value for --state"))?;
                opts.state = StateFilter::parse(v)?;
                i += 2;
            }
            "--settled-only" => {
                opts.state = StateFilter::Settled;
                i += 1;
            }
            other => return Err(CliError::usage(format!("Unknown flag '{other}' for evidence holdings"))),
        }
    }
    if !custom_baskets.is_empty() {
        opts.baskets = dedup_preserve_order(custom_baskets);
    }
    Ok(opts)
}

fn parse_certificates_args(args: &[String]) -> Result<CertificatesArgs, CliError> {
    let mut opts = CertificatesArgs::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--certifier" => {
                let v = args.get(i + 1).ok_or_else(|| CliError::usage("Missing value for --certifier"))?;
                if !v.trim().is_empty() {
                    opts.certifiers.push(v.trim().to_string());
                }
                i += 2;
            }
            "--type" => {
                let v = args.get(i + 1).ok_or_else(|| CliError::usage("Missing value for --type"))?;
                if !v.trim().is_empty() {
                    opts.types.push(v.trim().to_string());
                }
                i += 2;
            }
            "--limit" | "-n" => {
                let v = args.get(i + 1).ok_or_else(|| CliError::usage("Missing value for --limit"))?;
                opts.limit = parse_bounded_u64(v, "--limit", MAX_CERTS_LIMIT)?;
                i += 2;
            }
            "--offset" => {
                let v = args.get(i + 1).ok_or_else(|| CliError::usage("Missing value for --offset"))?;
                opts.offset = v
                    .parse()
                    .map_err(|_| CliError::usage(format!("Invalid --offset '{v}'")))?;
                i += 2;
            }
            "--state" => {
                let v = args.get(i + 1).ok_or_else(|| CliError::usage("Missing value for --state"))?;
                opts.state = StateFilter::parse(v)?;
                i += 2;
            }
            "--settled-only" => {
                opts.state = StateFilter::Settled;
                i += 1;
            }
            other => return Err(CliError::usage(format!("Unknown flag '{other}' for evidence certificates"))),
        }
    }
    Ok(opts)
}

fn dedup_preserve_order(items: Vec<String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for item in items {
        if seen.insert(item.clone()) {
            out.push(item);
        }
    }
    out
}

struct ContextSnapshot {
    bridge_version: String,
    network: String,
    authenticated: bool,
    identity_key: Option<String>,
    chain_height: Option<u64>,
}

fn fetch_context(ro: &ReadOnlyBridge<'_>) -> Result<ContextSnapshot, CliError> {
    let health = ro.call("health", json!({})).ok();
    let bridge_version = health
        .as_ref()
        .and_then(|v| v.get("version").and_then(Value::as_str))
        .map(ToString::to_string)
        .or_else(|| {
            ro.call("getVersion", json!({}))
                .ok()
                .and_then(|v| v.get("version").and_then(Value::as_str).map(ToString::to_string))
        })
        .unwrap_or_else(|| "unknown".to_string());

    let authenticated = ro
        .call("isAuthenticated", json!({}))?
        .get("authenticated")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let network = ro
        .call("getNetwork", json!({}))
        .ok()
        .and_then(|v| v.get("network").and_then(Value::as_str).map(ToString::to_string))
        .unwrap_or_else(|| "unknown".to_string());

    let identity_key = if authenticated {
        ro.call("getPublicKey", json!({ "identityKey": true }))
            .ok()
            .and_then(|v| v.get("publicKey").and_then(Value::as_str).map(ToString::to_string))
    } else {
        None
    };

    let chain_height = if authenticated {
        ro.call("getHeight", json!({}))
            .ok()
            .and_then(|v| v.get("height").and_then(Value::as_u64))
    } else {
        None
    };

    Ok(ContextSnapshot {
        bridge_version,
        network,
        authenticated,
        identity_key,
        chain_height,
    })
}

pub fn build_summary_report(
    ro: &ReadOnlyBridge<'_>,
    cfg: &RuntimeConfig,
    opts: &SummaryArgs,
) -> Result<SummaryEvidenceReport, CliError> {
    let ctx = fetch_context(ro)?;
    let mut redacted_names = BTreeSet::new();
    let mut redacted_count = 0usize;
    let mut warnings = Vec::new();

    let bal_val = ro.call("getBalance", json!({}))?;
    let balance = classify_balance(&bal_val, &mut redacted_names, &mut redacted_count);
    if !balance.confirmed_split_explicit {
        warnings.push(
            "Bridge getBalance did not expose an explicit confirmedSats/unconfirmedSats split; treat spendableSats as local wallet balance until confirmed via receipts."
                .to_string(),
        );
    }

    let mut action_body = json!({
        "limit": opts.limit,
        "includeLabels": true,
    });
    if !opts.labels.is_empty() {
        action_body["labels"] = json!(opts.labels);
    }
    let actions_val = ro.call("listActions", action_body)?;
    let (total_actions, all_receipts) =
        parse_receipts_response(&actions_val, &mut redacted_names, &mut redacted_count);
    let receipts_for_summary: Vec<ReceiptEvidence> = if opts.settled_only {
        all_receipts
            .into_iter()
            .filter(|r| r.evidence_state == EvidenceState::VerifiedSettled)
            .collect()
    } else {
        all_receipts
    };

    let mut r_settled = 0usize;
    let mut r_unconfirmed = 0usize;
    let mut r_proposed = 0usize;
    let mut r_failed = 0usize;
    let mut r_unknown = 0usize;
    let mut settled_net_sats = 0i64;
    let mut unconfirmed_net_sats = 0i64;
    let mut proposed_net_sats = 0i64;
    for r in &receipts_for_summary {
        match r.evidence_state {
            EvidenceState::VerifiedSettled => {
                r_settled += 1;
                settled_net_sats = settled_net_sats.saturating_add(r.satoshis);
            }
            EvidenceState::Unconfirmed => {
                r_unconfirmed += 1;
                unconfirmed_net_sats = unconfirmed_net_sats.saturating_add(r.satoshis);
            }
            EvidenceState::Proposed => {
                r_proposed += 1;
                proposed_net_sats = proposed_net_sats.saturating_add(r.satoshis);
            }
            EvidenceState::Failed => r_failed += 1,
            EvidenceState::Unknown => r_unknown += 1,
        }
    }
    if r_proposed > 0 {
        warnings.push(format!(
            "{r_proposed} receipt(s) are unbroadcast/proposed drafts (nosend/unsigned) and must not be treated as settled evidence."
        ));
    }
    if r_unconfirmed > 0 {
        warnings.push(format!(
            "{r_unconfirmed} receipt(s) are unconfirmed (mempool/unproven) and await block settlement."
        ));
    }

    let mut basket_rows = Vec::new();
    let mut total_outputs_reported = 0u64;
    let mut h_settled = 0usize;
    let mut h_unconfirmed = 0usize;
    let mut h_proposed = 0usize;
    let mut brc150_proven = 0usize;
    let mut unproven_items = 0usize;
    for basket in &opts.baskets {
        let resp = ro.call(
            "listOutputs",
            json!({
                "basket": basket,
                "limit": opts.limit,
                "offset": 0,
                "includeTags": true,
            }),
        )?;
        let parsed = parse_basket_outputs(
            basket,
            &resp,
            if opts.settled_only { StateFilter::Settled } else { StateFilter::All },
            &mut redacted_names,
            &mut redacted_count,
        );
        total_outputs_reported = total_outputs_reported.saturating_add(parsed.total_outputs_reported);
        h_settled += parsed.verified_settled;
        h_unconfirmed += parsed.unconfirmed;
        h_proposed += parsed.proposed;
        for item in &parsed.items {
            if item.is_proposal {
                continue;
            }
            if let Some(prov) = &item.provenance {
                if item.is_settled && prov.origin_verified {
                    brc150_proven += 1;
                } else {
                    unproven_items += 1;
                }
            }
        }
        basket_rows.push(BasketSummaryRow {
            basket: parsed.basket,
            total_outputs_reported: parsed.total_outputs_reported,
            inspected: parsed.returned,
            verified_settled: parsed.verified_settled,
            unconfirmed: parsed.unconfirmed,
            proposed: parsed.proposed,
        });
    }

    let (bnt_count, ipt_count, unavailable_endpoints) = if opts.include_tokens {
        let tokens = fetch_tokens(
            ro,
            if opts.settled_only { StateFilter::Settled } else { StateFilter::All },
            &mut redacted_names,
            &mut redacted_count,
        );
        (tokens.bnt.len(), tokens.ipt.len(), tokens.unavailable_endpoints)
    } else {
        (0, 0, Vec::new())
    };

    let certs_val = ro.call(
        "listCertificates",
        json!({ "certifiers": [], "types": [], "limit": opts.limit, "offset": 0 }),
    )?;
    let (cert_counts, _) = parse_certificates_response(
        &certs_val,
        if opts.settled_only { StateFilter::Settled } else { StateFilter::All },
        &mut redacted_names,
        &mut redacted_count,
    );

    let matches_pinned_root = ctx
        .identity_key
        .as_deref()
        .is_some_and(|k| k.eq_ignore_ascii_case(PINNED_HANDCASH_ROOT_KEY));

    Ok(SummaryEvidenceReport {
        schema: SUMMARY_SCHEMA.to_string(),
        schema_version: EVIDENCE_SCHEMA_VERSION,
        read_only: true,
        generated_at: now_utc_iso8601(),
        scope: EvidenceScope {
            bridge_url: cfg.bridge_url.clone(),
            origin: cfg.origin.clone(),
            network: ctx.network,
            chain_height: ctx.chain_height,
            authenticated: ctx.authenticated,
            identity_key: ctx.identity_key.clone(),
            state_filter: if opts.settled_only {
                Some("settled".to_string())
            } else {
                Some("all".to_string())
            },
            limit: Some(opts.limit),
            offset: Some(0),
            baskets: opts.baskets.clone(),
            labels: opts.labels.clone(),
            tags: Vec::new(),
            certifiers: Vec::new(),
            types: Vec::new(),
            txid: None,
            include_tokens: Some(opts.include_tokens),
            settled_only: opts.settled_only,
        },
        redaction: RedactionReport::from_names(&redacted_names, redacted_count),
        trust: TrustEvidenceSummary {
            bridge_version: ctx.bridge_version,
            active_identity_key: ctx.identity_key,
            matches_pinned_handcash_root: matches_pinned_root,
        },
        balance,
        receipts: ReceiptsSummary {
            total_reported: total_actions,
            inspected: receipts_for_summary.len(),
            verified_settled: r_settled,
            unconfirmed: r_unconfirmed,
            proposed: r_proposed,
            failed: r_failed,
            unknown: r_unknown,
            verified_settled_net_sats: settled_net_sats,
            unconfirmed_net_sats,
            proposed_net_sats,
        },
        holdings: HoldingsSummary {
            baskets: basket_rows,
            total_outputs_reported,
            verified_settled_outputs: h_settled,
            unconfirmed_outputs: h_unconfirmed,
            proposed_outputs: h_proposed,
            brc150_proven_items: brc150_proven,
            unproven_items,
            tokens_queried: opts.include_tokens,
            bnt_count,
            ipt_count,
            unavailable_endpoints,
        },
        certificates: cert_counts,
        warnings,
    })
}

pub fn build_receipts_report(
    ro: &ReadOnlyBridge<'_>,
    cfg: &RuntimeConfig,
    opts: &ReceiptsArgs,
) -> Result<ReceiptsEvidenceReport, CliError> {
    let ctx = fetch_context(ro)?;
    let mut redacted_names = BTreeSet::new();
    let mut redacted_count = 0usize;

    let mut body = json!({
        "limit": opts.limit,
        "offset": opts.offset,
        "includeLabels": true,
    });
    if !opts.labels.is_empty() {
        body["labels"] = json!(opts.labels);
    }
    let resp = ro.call("listActions", body)?;
    let (total_reported, all) =
        parse_receipts_response(&resp, &mut redacted_names, &mut redacted_count);

    let filtered: Vec<ReceiptEvidence> = all
        .into_iter()
        .filter(|r| opts.state.matches(r.evidence_state))
        .filter(|r| match &opts.txid {
            Some(want) => r
                .txid
                .as_deref()
                .is_some_and(|got| got.eq_ignore_ascii_case(want)),
            None => true,
        })
        .collect();

    let mut counts = ReceiptCounts {
        total_reported,
        returned: filtered.len(),
        verified_settled: 0,
        unconfirmed: 0,
        proposed: 0,
        failed: 0,
        unknown: 0,
    };
    for r in &filtered {
        match r.evidence_state {
            EvidenceState::VerifiedSettled => counts.verified_settled += 1,
            EvidenceState::Unconfirmed => counts.unconfirmed += 1,
            EvidenceState::Proposed => counts.proposed += 1,
            EvidenceState::Failed => counts.failed += 1,
            EvidenceState::Unknown => counts.unknown += 1,
        }
    }

    Ok(ReceiptsEvidenceReport {
        schema: RECEIPTS_SCHEMA.to_string(),
        schema_version: EVIDENCE_SCHEMA_VERSION,
        read_only: true,
        generated_at: now_utc_iso8601(),
        scope: EvidenceScope {
            bridge_url: cfg.bridge_url.clone(),
            origin: cfg.origin.clone(),
            network: ctx.network,
            chain_height: ctx.chain_height,
            authenticated: ctx.authenticated,
            identity_key: ctx.identity_key,
            state_filter: Some(opts.state.as_str().to_string()),
            limit: Some(opts.limit),
            offset: Some(opts.offset),
            baskets: Vec::new(),
            labels: opts.labels.clone(),
            tags: Vec::new(),
            certifiers: Vec::new(),
            types: Vec::new(),
            txid: opts.txid.clone(),
            include_tokens: None,
            settled_only: opts.state == StateFilter::Settled,
        },
        redaction: RedactionReport::from_names(&redacted_names, redacted_count),
        counts,
        receipts: filtered,
    })
}

pub fn build_holdings_report(
    ro: &ReadOnlyBridge<'_>,
    cfg: &RuntimeConfig,
    opts: &HoldingsArgs,
) -> Result<HoldingsEvidenceReport, CliError> {
    let ctx = fetch_context(ro)?;
    let mut redacted_names = BTreeSet::new();
    let mut redacted_count = 0usize;

    let bal_val = ro.call("getBalance", json!({}))?;
    let balance = classify_balance(&bal_val, &mut redacted_names, &mut redacted_count);

    let mut baskets_out = Vec::new();
    let mut counts = HoldingsCounts {
        total_outputs_reported: 0,
        returned: 0,
        verified_settled: 0,
        unconfirmed: 0,
        proposed: 0,
        brc150_proven: 0,
        unproven_items: 0,
    };

    for basket in &opts.baskets {
        let mut body = json!({
            "basket": basket,
            "limit": opts.limit,
            "offset": opts.offset,
            "includeTags": true,
        });
        if !opts.tags.is_empty() {
            body["tags"] = json!(opts.tags);
        }
        let resp = ro.call("listOutputs", body)?;
        let parsed = parse_basket_outputs(
            basket,
            &resp,
            opts.state,
            &mut redacted_names,
            &mut redacted_count,
        );
        counts.total_outputs_reported = counts
            .total_outputs_reported
            .saturating_add(parsed.total_outputs_reported);
        counts.returned += parsed.returned;
        counts.verified_settled += parsed.verified_settled;
        counts.unconfirmed += parsed.unconfirmed;
        counts.proposed += parsed.proposed;
        for item in &parsed.items {
            if item.is_proposal {
                continue;
            }
            if let Some(prov) = &item.provenance {
                if item.is_settled && prov.origin_verified {
                    counts.brc150_proven += 1;
                } else {
                    counts.unproven_items += 1;
                }
            }
        }
        baskets_out.push(parsed);
    }

    let tokens = if opts.include_tokens {
        Some(fetch_tokens(
            ro,
            opts.state,
            &mut redacted_names,
            &mut redacted_count,
        ))
    } else {
        None
    };

    Ok(HoldingsEvidenceReport {
        schema: HOLDINGS_SCHEMA.to_string(),
        schema_version: EVIDENCE_SCHEMA_VERSION,
        read_only: true,
        generated_at: now_utc_iso8601(),
        scope: EvidenceScope {
            bridge_url: cfg.bridge_url.clone(),
            origin: cfg.origin.clone(),
            network: ctx.network,
            chain_height: ctx.chain_height,
            authenticated: ctx.authenticated,
            identity_key: ctx.identity_key,
            state_filter: Some(opts.state.as_str().to_string()),
            limit: Some(opts.limit),
            offset: Some(opts.offset),
            baskets: opts.baskets.clone(),
            labels: Vec::new(),
            tags: opts.tags.clone(),
            certifiers: Vec::new(),
            types: Vec::new(),
            txid: None,
            include_tokens: Some(opts.include_tokens),
            settled_only: opts.state == StateFilter::Settled,
        },
        redaction: RedactionReport::from_names(&redacted_names, redacted_count),
        balance,
        counts,
        baskets: baskets_out,
        tokens,
    })
}

pub fn build_certificates_report(
    ro: &ReadOnlyBridge<'_>,
    cfg: &RuntimeConfig,
    opts: &CertificatesArgs,
) -> Result<CertificatesEvidenceReport, CliError> {
    let ctx = fetch_context(ro)?;
    let mut redacted_names = BTreeSet::new();
    let mut redacted_count = 0usize;

    let resp = ro.call(
        "listCertificates",
        json!({
            "certifiers": opts.certifiers,
            "types": opts.types,
            "limit": opts.limit,
            "offset": opts.offset,
        }),
    )?;
    let (counts, certificates) = parse_certificates_response(
        &resp,
        opts.state,
        &mut redacted_names,
        &mut redacted_count,
    );

    Ok(CertificatesEvidenceReport {
        schema: CERTIFICATES_SCHEMA.to_string(),
        schema_version: EVIDENCE_SCHEMA_VERSION,
        read_only: true,
        generated_at: now_utc_iso8601(),
        scope: EvidenceScope {
            bridge_url: cfg.bridge_url.clone(),
            origin: cfg.origin.clone(),
            network: ctx.network,
            chain_height: ctx.chain_height,
            authenticated: ctx.authenticated,
            identity_key: ctx.identity_key,
            state_filter: Some(opts.state.as_str().to_string()),
            limit: Some(opts.limit),
            offset: Some(opts.offset),
            baskets: Vec::new(),
            labels: Vec::new(),
            tags: Vec::new(),
            certifiers: opts.certifiers.clone(),
            types: opts.types.clone(),
            txid: None,
            include_tokens: None,
            settled_only: opts.state == StateFilter::Settled,
        },
        redaction: RedactionReport::from_names(&redacted_names, redacted_count),
        counts,
        certificates,
    })
}

fn classify_balance(
    raw: &Value,
    redacted_names: &mut BTreeSet<String>,
    redacted_count: &mut usize,
) -> BalanceEvidence {
    if let Some(map) = raw.as_object() {
        for k in collect_sensitive_keys(map) {
            redacted_names.insert(k);
            *redacted_count += 1;
        }
    }
    let explicit_confirmed = raw.get("confirmedSats").and_then(Value::as_i64);
    let spendable = raw
        .get("spendableSats")
        .or_else(|| raw.get("spendable"))
        .or_else(|| raw.get("confirmedSats"))
        .or_else(|| raw.get("satoshis"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let unconfirmed = raw
        .get("unconfirmedSats")
        .or_else(|| raw.get("pendingSats"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let total = raw
        .get("totalSats")
        .or_else(|| raw.get("total"))
        .and_then(Value::as_i64)
        .unwrap_or_else(|| spendable.saturating_add(unconfirmed));
    let confirmed_split_explicit = explicit_confirmed.is_some();
    let basis = if confirmed_split_explicit {
        "bridge-getBalance-confirmed-split".to_string()
    } else {
        "bridge-getBalance-spendable-only".to_string()
    };
    BalanceEvidence {
        confirmed_sats: explicit_confirmed,
        spendable_sats: spendable,
        unconfirmed_sats: unconfirmed,
        total_sats: total,
        basis,
        confirmed_split_explicit,
    }
}

fn parse_receipts_response(
    resp: &Value,
    redacted_names: &mut BTreeSet<String>,
    redacted_count: &mut usize,
) -> (u64, Vec<ReceiptEvidence>) {
    if let Some(map) = resp.as_object() {
        for k in collect_sensitive_keys(map) {
            redacted_names.insert(k);
            *redacted_count += 1;
        }
    }
    let arr = resp
        .get("actions")
        .and_then(Value::as_array)
        .or_else(|| resp.as_array());
    let total = resp
        .get("totalActions")
        .and_then(Value::as_u64)
        .unwrap_or_else(|| arr.map(|a| a.len() as u64).unwrap_or(0));
    let mut out = Vec::new();
    if let Some(items) = arr {
        for item in items {
            let receipt = classify_receipt_action(item);
            for k in &receipt.redacted_fields {
                redacted_names.insert(k.clone());
                *redacted_count += 1;
            }
            out.push(receipt);
        }
    }
    (total, out)
}

/// Classify a single BRC-100 `listActions` entry into settled vs unconfirmed vs proposed.
pub fn classify_receipt_action(raw: &Value) -> ReceiptEvidence {
    let mut redacted_fields = BTreeSet::new();
    if let Some(map) = raw.as_object() {
        for k in collect_sensitive_keys(map) {
            redacted_fields.insert(k);
        }
    }

    let txid = raw
        .get("txid")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let raw_status = raw
        .get("status")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown")
        .to_string();
    let status_lower = raw_status.to_ascii_lowercase();

    let block_height = raw
        .get("blockHeight")
        .or_else(|| raw.get("height"))
        .and_then(Value::as_u64)
        .filter(|&h| h > 0);
    let confirmations = raw
        .get("confirmations")
        .and_then(Value::as_u64)
        .filter(|&c| c > 0);
    let has_merkle_path = value_is_nonempty(raw.get("merklePath"))
        || value_is_nonempty(raw.get("bump"))
        || raw.get("hasMerklePath").and_then(Value::as_bool).unwrap_or(false);
    let explicit_confirmed = raw.get("confirmed").and_then(Value::as_bool);

    let beef_val = raw
        .get("beef")
        .or_else(|| raw.get("BEEF"))
        .or_else(|| raw.get("atomicBeef"));
    let beef_sha256 = beef_val.and_then(hash_beef_payload);
    let beef_backed = beef_sha256.is_some()
        || has_merkle_path
        || raw.get("beefBacked").and_then(Value::as_bool).unwrap_or(false)
        || raw.get("beefVerified").and_then(Value::as_bool).unwrap_or(false);

    let mut basis = Vec::new();
    let evidence_state = match status_lower.as_str() {
        "failed" | "aborted" | "cancelled" | "canceled" | "rejected" | "doublespend"
        | "double_spend" | "double-spend" | "voided" | "expired" => {
            basis.push(format!("brc100-status:{status_lower}"));
            EvidenceState::Failed
        }
        "nosend" | "no_send" | "no-send" | "unsigned" | "nonfinal" | "non_final"
        | "non-final" | "draft" | "proposed" | "proposal" | "staged" | "intent"
        | "pending_signature" | "pending-signature" => {
            basis.push(format!("local-proposal:{status_lower}"));
            EvidenceState::Proposed
        }
        "unproven" | "sending" | "unprocessed" | "unfail" | "broadcast" | "pending"
        | "mempool" | "confirming" | "unconfirmed" => {
            basis.push(format!("unconfirmed-status:{status_lower}"));
            if beef_sha256.is_some() {
                basis.push("beef-present-awaiting-merkle-proof".to_string());
            }
            EvidenceState::Unconfirmed
        }
        "completed" | "confirmed" | "settled" | "mined" => {
            basis.push(format!("brc100-status:{status_lower}"));
            if has_merkle_path {
                basis.push("merkle-path".to_string());
            }
            if beef_backed {
                basis.push("beef-backed".to_string());
            }
            if let Some(h) = block_height {
                basis.push(format!("block-height:{h}"));
            }
            if let Some(c) = confirmations {
                basis.push(format!("confirmations:{c}"));
            }
            EvidenceState::VerifiedSettled
        }
        _ => {
            if has_merkle_path || block_height.is_some() || confirmations.is_some() || explicit_confirmed == Some(true) {
                if has_merkle_path {
                    basis.push("merkle-path".to_string());
                }
                if let Some(h) = block_height {
                    basis.push(format!("block-height:{h}"));
                }
                if let Some(c) = confirmations {
                    basis.push(format!("confirmations:{c}"));
                }
                if explicit_confirmed == Some(true) {
                    basis.push("explicit-confirmed".to_string());
                }
                if beef_backed {
                    basis.push("beef-backed".to_string());
                }
                EvidenceState::VerifiedSettled
            } else {
                basis.push(format!("unverified-status:{status_lower}"));
                EvidenceState::Unknown
            }
        }
    };

    let satoshis = raw.get("satoshis").and_then(Value::as_i64).unwrap_or(0);
    let direction = match raw.get("isOutgoing").and_then(Value::as_bool) {
        Some(true) => "outgoing".to_string(),
        Some(false) => "incoming".to_string(),
        None if satoshis < 0 => "outgoing".to_string(),
        None if satoshis > 0 => "incoming".to_string(),
        None => "unknown".to_string(),
    };

    let raw_desc = raw.get("description").and_then(Value::as_str).unwrap_or("");
    let (description, desc_redacted) = sanitize_free_text(raw_desc);
    if desc_redacted {
        redacted_fields.insert("description".to_string());
    }

    let mut labels = Vec::new();
    if let Some(arr) = raw.get("labels").and_then(Value::as_array) {
        for l in arr.iter().filter_map(Value::as_str) {
            let (clean, was_redacted) = sanitize_free_text(l);
            if was_redacted {
                redacted_fields.insert("labels".to_string());
            }
            labels.push(clean);
        }
    }

    ReceiptEvidence {
        txid,
        raw_status,
        evidence_state,
        is_settled: evidence_state.is_settled(),
        is_proposal: evidence_state.is_proposal(),
        verification_basis: basis,
        beef_backed,
        beef_sha256,
        block_height,
        confirmations,
        satoshis,
        direction,
        description,
        labels,
        redacted_fields: redacted_fields.into_iter().collect(),
    }
}

fn parse_basket_outputs(
    basket: &str,
    resp: &Value,
    filter: StateFilter,
    redacted_names: &mut BTreeSet<String>,
    redacted_count: &mut usize,
) -> BasketHoldingsEvidence {
    let basket_has_beef = resp
        .get("BEEF")
        .or_else(|| resp.get("beef"))
        .is_some_and(|v| hash_beef_payload(v).is_some());
    if let Some(map) = resp.as_object() {
        for k in collect_sensitive_keys(map) {
            redacted_names.insert(k);
            *redacted_count += 1;
        }
    }
    let arr = resp.get("outputs").and_then(Value::as_array);
    let total_reported = resp
        .get("totalOutputs")
        .and_then(Value::as_u64)
        .unwrap_or_else(|| arr.map(|a| a.len() as u64).unwrap_or(0));

    let mut items = Vec::new();
    let mut verified_settled = 0usize;
    let mut unconfirmed = 0usize;
    let mut proposed = 0usize;

    if let Some(outputs) = arr {
        for raw in outputs {
            let holding = classify_holding_output(basket, raw, basket_has_beef);
            for k in &holding.redacted_fields {
                redacted_names.insert(k.clone());
                *redacted_count += 1;
            }
            if !filter.matches(holding.evidence_state) {
                continue;
            }
            match holding.evidence_state {
                EvidenceState::VerifiedSettled => verified_settled += 1,
                EvidenceState::Proposed => proposed += 1,
                _ => unconfirmed += 1,
            }
            items.push(holding);
        }
    }

    BasketHoldingsEvidence {
        basket: basket.to_string(),
        total_outputs_reported: total_reported,
        returned: items.len(),
        verified_settled,
        unconfirmed,
        proposed,
        items,
    }
}

/// Classify a single `listOutputs` holding entry, strictly enforcing BRC-150 provenance
/// rules (never promoting indexer-only or unverified UTXOs to `verified_settled`).
pub fn classify_holding_output(basket: &str, raw: &Value, basket_has_beef: bool) -> HoldingEvidence {
    let mut redacted_fields = BTreeSet::new();
    if let Some(map) = raw.as_object() {
        for k in collect_sensitive_keys(map) {
            redacted_fields.insert(k);
        }
    }

    let outpoint = raw
        .get("outpoint")
        .and_then(Value::as_str)
        .unwrap_or("-")
        .to_string();
    let satoshis = raw.get("satoshis").and_then(Value::as_i64).unwrap_or(0);
    let spendable = raw.get("spendable").and_then(Value::as_bool).unwrap_or(true);

    let mut tags = Vec::new();
    let mut has_proposed_tag = false;
    let mut has_unconfirmed_tag = false;
    if let Some(arr) = raw.get("tags").and_then(Value::as_array) {
        for t in arr.iter().filter_map(Value::as_str) {
            let lower = t.trim().to_ascii_lowercase();
            if matches!(lower.as_str(), "proposed" | "nosend" | "unsigned" | "draft" | "intent") {
                has_proposed_tag = true;
            }
            if matches!(lower.as_str(), "unconfirmed" | "unproven" | "pending" | "mempool") {
                has_unconfirmed_tag = true;
            }
            let (clean, was_redacted) = sanitize_free_text(t);
            if was_redacted {
                redacted_fields.insert("tags".to_string());
            }
            tags.push(clean);
        }
    }

    let status_lower = raw
        .get("status")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase());
    let is_proposed_status = status_lower.as_deref().is_some_and(|s| {
        matches!(
            s,
            "nosend"
                | "no_send"
                | "no-send"
                | "unsigned"
                | "nonfinal"
                | "draft"
                | "proposed"
                | "proposal"
                | "staged"
                | "intent"
        )
    });
    let is_unconfirmed_status = status_lower.as_deref().is_some_and(|s| {
        matches!(
            s,
            "unproven" | "unconfirmed" | "pending" | "sending" | "mempool" | "confirming"
        )
    });
    let is_settled_status = status_lower
        .as_deref()
        .is_some_and(|s| matches!(s, "completed" | "confirmed" | "settled" | "mined"));

    let explicit_confirmed = raw.get("confirmed").and_then(Value::as_bool);
    let block_height = raw
        .get("blockHeight")
        .or_else(|| raw.get("height"))
        .and_then(Value::as_u64)
        .filter(|&h| h > 0);
    let confirmations = raw
        .get("confirmations")
        .and_then(Value::as_u64)
        .filter(|&c| c > 0);
    let has_merkle_path = value_is_nonempty(raw.get("merklePath"))
        || raw.get("hasMerklePath").and_then(Value::as_bool).unwrap_or(false);
    let row_beef_backed = raw
        .get("beefVerified")
        .or_else(|| raw.get("beefBacked"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || raw.get("beef").is_some_and(|v| hash_beef_payload(v).is_some())
        || raw.get("BEEF").is_some_and(|v| hash_beef_payload(v).is_some());

    // Collectables / 1sat authenticity follows oneSatAuthenticity.ts strictly:
    // complete BRC-150 (or legacy brc156 pin) + originVerified=true -> proven;
    // indexer-only metadata is NEVER promoted to proven.
    let is_collectable = basket.eq_ignore_ascii_case("1sat")
        || raw.get("authenticity").is_some()
        || raw.get("originVerified").is_some()
        || raw.get("provenOrigin").is_some();
    let provenance = if is_collectable {
        let raw_auth = raw
            .get("authenticity")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_else(|| "unproven".to_string());
        let normalized_auth = match raw_auth.as_str() {
            "brc150" | "brc-150" | "brc156" | "brc-156" => "brc150",
            _ => "unproven",
        };
        let origin_verified = normalized_auth == "brc150"
            && raw
                .get("originVerified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let proven_origin = if origin_verified {
            raw.get("provenOrigin")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        } else {
            None
        };
        Some(ProvenanceEvidence {
            authenticity: if origin_verified {
                "brc150".to_string()
            } else {
                "unproven".to_string()
            },
            origin_verified,
            proven_origin,
        })
    } else {
        None
    };

    let mut basis = Vec::new();
    let evidence_state = if is_proposed_status || has_proposed_tag {
        basis.push("local-proposal-output".to_string());
        EvidenceState::Proposed
    } else if explicit_confirmed == Some(false) || is_unconfirmed_status || has_unconfirmed_tag {
        basis.push("unconfirmed-output".to_string());
        EvidenceState::Unconfirmed
    } else if let Some(prov) = &provenance {
        if prov.origin_verified && spendable {
            basis.push("brc150-origin-verified".to_string());
            if row_beef_backed || basket_has_beef {
                basis.push("beef-backed".to_string());
            }
            if let Some(h) = block_height {
                basis.push(format!("block-height:{h}"));
            }
            EvidenceState::VerifiedSettled
        } else {
            if !prov.origin_verified {
                basis.push("provenance-unproven".to_string());
            }
            if !spendable {
                basis.push("not-spendable".to_string());
            }
            EvidenceState::Unconfirmed
        }
    } else if spendable
        && (explicit_confirmed == Some(true)
            || is_settled_status
            || has_merkle_path
            || block_height.is_some()
            || confirmations.is_some()
            || row_beef_backed
            || basket_has_beef)
    {
        if explicit_confirmed == Some(true) || is_settled_status {
            basis.push("confirmed-output".to_string());
        }
        if has_merkle_path {
            basis.push("merkle-path".to_string());
        }
        if row_beef_backed || basket_has_beef {
            basis.push("beef-backed".to_string());
        }
        if let Some(h) = block_height {
            basis.push(format!("block-height:{h}"));
        }
        if let Some(c) = confirmations {
            basis.push(format!("confirmations:{c}"));
        }
        EvidenceState::VerifiedSettled
    } else {
        if !spendable {
            basis.push("not-spendable".to_string());
        } else {
            basis.push("local-utxo-unproven-no-beef".to_string());
        }
        EvidenceState::Unconfirmed
    };

    HoldingEvidence {
        basket: basket.to_string(),
        outpoint,
        satoshis,
        spendable,
        evidence_state,
        is_settled: evidence_state.is_settled(),
        is_proposal: evidence_state.is_proposal(),
        verification_basis: basis,
        provenance,
        tags,
        redacted_fields: redacted_fields.into_iter().collect(),
    }
}

fn fetch_tokens(
    ro: &ReadOnlyBridge<'_>,
    filter: StateFilter,
    redacted_names: &mut BTreeSet<String>,
    redacted_count: &mut usize,
) -> TokenHoldingsEvidence {
    let mut bnt = Vec::new();
    let mut ipt = Vec::new();
    let mut unavailable = Vec::new();

    for (kind, endpoint, dest) in [
        ("bnt", "listBntAssets", &mut bnt),
        ("ipt", "listCountersignedAssets", &mut ipt),
    ] {
        match ro.call(endpoint, json!({})) {
            Ok(val) => {
                if let Some(map) = val.as_object() {
                    for k in collect_sensitive_keys(map) {
                        redacted_names.insert(k);
                        *redacted_count += 1;
                    }
                }
                let arr = val
                    .get("assets")
                    .and_then(Value::as_array)
                    .or_else(|| val.as_array());
                if let Some(items) = arr {
                    for item in items {
                        let tok = classify_token_asset(kind, item);
                        for k in &tok.redacted_fields {
                            redacted_names.insert(k.clone());
                            *redacted_count += 1;
                        }
                        if filter.matches(tok.evidence_state) {
                            dest.push(tok);
                        }
                    }
                }
            }
            Err(_) => unavailable.push(endpoint.to_string()),
        }
    }

    TokenHoldingsEvidence {
        bnt,
        ipt,
        unavailable_endpoints: unavailable,
    }
}

pub fn classify_token_asset(kind: &str, raw: &Value) -> TokenHoldingEvidence {
    let mut redacted_fields = BTreeSet::new();
    if let Some(map) = raw.as_object() {
        for k in collect_sensitive_keys(map) {
            redacted_fields.insert(k);
        }
    }

    let asset_id = raw
        .get("assetId")
        .or_else(|| raw.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("-")
        .to_string();
    let raw_sym = raw
        .get("symbol")
        .or_else(|| raw.get("ticker"))
        .or_else(|| raw.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("-");
    let (symbol, sym_redacted) = sanitize_free_text(raw_sym);
    if sym_redacted {
        redacted_fields.insert("symbol".to_string());
    }
    let balance = raw
        .get("balance")
        .or_else(|| raw.get("amount"))
        .map(|v| match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        })
        .unwrap_or_else(|| "0".to_string());

    let status_lower = raw
        .get("status")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase());
    let pending_proposal = raw
        .get("pendingProposal")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let explicit_proven = raw
        .get("proven")
        .or_else(|| raw.get("verified"))
        .or_else(|| raw.get("confirmed"))
        .or_else(|| raw.get("settled"))
        .or_else(|| raw.get("beefVerified"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut basis = Vec::new();
    let evidence_state = if pending_proposal
        || status_lower.as_deref().is_some_and(|s| {
            matches!(
                s,
                "proposed" | "proposal" | "draft" | "nosend" | "unsigned" | "pending_countersign"
            )
        })
    {
        basis.push("token-proposal-unsettled".to_string());
        EvidenceState::Proposed
    } else if explicit_proven
        || status_lower
            .as_deref()
            .is_some_and(|s| matches!(s, "completed" | "confirmed" | "settled" | "verified"))
    {
        basis.push(format!("{kind}-verified-settled"));
        EvidenceState::VerifiedSettled
    } else {
        basis.push(format!("{kind}-unverified-projection"));
        EvidenceState::Unconfirmed
    };

    TokenHoldingEvidence {
        kind: kind.to_string(),
        asset_id,
        symbol,
        balance,
        evidence_state,
        is_settled: evidence_state.is_settled(),
        is_proposal: evidence_state.is_proposal(),
        verification_basis: basis,
        redacted_fields: redacted_fields.into_iter().collect(),
    }
}

fn parse_certificates_response(
    resp: &Value,
    filter: StateFilter,
    redacted_names: &mut BTreeSet<String>,
    redacted_count: &mut usize,
) -> (CertificateCounts, Vec<CertificateEvidence>) {
    if let Some(map) = resp.as_object() {
        for k in collect_sensitive_keys(map) {
            redacted_names.insert(k);
            *redacted_count += 1;
        }
    }
    let arr = resp
        .get("certificates")
        .and_then(Value::as_array)
        .or_else(|| resp.as_array());
    let total_reported = resp
        .get("totalCertificates")
        .and_then(Value::as_u64)
        .unwrap_or_else(|| arr.map(|a| a.len() as u64).unwrap_or(0));

    let mut certs = Vec::new();
    let mut counts = CertificateCounts {
        total_reported,
        returned: 0,
        verified_settled: 0,
        unconfirmed: 0,
        proposed: 0,
        revoked: 0,
        handcash_certified: 0,
    };

    if let Some(items) = arr {
        for item in items {
            let cert = classify_certificate(item);
            for k in &cert.redacted_fields {
                redacted_names.insert(k.clone());
                *redacted_count += 1;
            }
            if !filter.matches(cert.evidence_state) {
                continue;
            }
            counts.returned += 1;
            if cert.revoked {
                counts.revoked += 1;
            }
            if cert.certifier_trust != "external" {
                counts.handcash_certified += 1;
            }
            match cert.evidence_state {
                EvidenceState::VerifiedSettled => counts.verified_settled += 1,
                EvidenceState::Proposed => counts.proposed += 1,
                EvidenceState::Failed => {}
                _ => counts.unconfirmed += 1,
            }
            certs.push(cert);
        }
    }

    (counts, certs)
}

/// Classify and redact a single BRC-52 certificate entry.
pub fn classify_certificate(raw: &Value) -> CertificateEvidence {
    let mut redacted_fields = BTreeSet::new();
    let mut keyring_redacted = false;

    if let Some(map) = raw.as_object() {
        for k in collect_sensitive_keys(map) {
            if k.to_ascii_lowercase().contains("keyring") {
                keyring_redacted = true;
            }
            redacted_fields.insert(k);
        }
    }

    let certificate_type = raw
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("-")
        .to_string();
    let serial_number = raw
        .get("serialNumber")
        .and_then(Value::as_str)
        .unwrap_or("-")
        .to_string();
    let subject = raw
        .get("subject")
        .and_then(Value::as_str)
        .unwrap_or("-")
        .to_string();
    let certifier = raw
        .get("certifier")
        .and_then(Value::as_str)
        .unwrap_or("-")
        .to_string();
    let certifier_trust = if certifier.eq_ignore_ascii_case(PINNED_HANDCASH_ROOT_KEY) {
        "handcash_root".to_string()
    } else if certifier.eq_ignore_ascii_case(LEGACY_HANDCASH_CERTIFIER_KEY) {
        "handcash_legacy_certifier".to_string()
    } else {
        "external".to_string()
    };

    let revocation_outpoint = raw
        .get("revocationOutpoint")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let status_lower = raw
        .get("status")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase());
    let revoked = raw.get("revoked").and_then(Value::as_bool).unwrap_or(false)
        || status_lower.as_deref() == Some("revoked");
    let signature_present = raw
        .get("signature")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());

    // Retain field NAMES only; NEVER expose raw or encrypted certificate field values.
    let mut field_names = Vec::new();
    if let Some(fields_obj) = raw.get("fields").and_then(Value::as_object) {
        let mut sorted: Vec<String> = fields_obj.keys().cloned().collect();
        sorted.sort();
        if !sorted.is_empty() {
            redacted_fields.insert("fields".to_string());
        }
        field_names = sorted;
    }
    let field_count = field_names.len();
    let fields_redacted = field_count > 0;

    let explicit_verified = raw
        .get("verified")
        .or_else(|| raw.get("settled"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut basis = Vec::new();
    let evidence_state = if revoked {
        basis.push("certificate-revoked".to_string());
        EvidenceState::Failed
    } else if !signature_present
        || status_lower.as_deref().is_some_and(|s| {
            matches!(s, "draft" | "proposed" | "unsigned" | "requested" | "pending_signature")
        })
    {
        basis.push("unsigned-or-proposed-certificate".to_string());
        EvidenceState::Proposed
    } else if status_lower
        .as_deref()
        .is_some_and(|s| matches!(s, "unconfirmed" | "unproven" | "pending"))
    {
        basis.push("unconfirmed-certificate".to_string());
        EvidenceState::Unconfirmed
    } else if explicit_verified || revocation_outpoint.is_some() {
        basis.push("brc52-signed-certificate".to_string());
        if revocation_outpoint.is_some() {
            basis.push("revocation-outpoint-present".to_string());
        }
        if explicit_verified {
            basis.push("explicit-verified".to_string());
        }
        if certifier_trust != "external" {
            basis.push(format!("certifier-trust:{certifier_trust}"));
        }
        EvidenceState::VerifiedSettled
    } else {
        basis.push("brc52-signed-no-revocation-outpoint".to_string());
        EvidenceState::Unconfirmed
    };

    CertificateEvidence {
        certificate_type,
        serial_number,
        subject,
        certifier,
        certifier_trust,
        revocation_outpoint,
        revoked,
        signature_present,
        evidence_state,
        is_settled: evidence_state.is_settled(),
        is_proposal: evidence_state.is_proposal(),
        verification_basis: basis,
        field_names,
        field_count,
        fields_redacted,
        keyring_redacted,
        redacted_fields: redacted_fields.into_iter().collect(),
    }
}

/// Returns true if an object key name indicates private key material, secrets,
/// custody derivation instructions, certificate keyrings, or raw BEEF/script payloads.
pub fn is_sensitive_field_name(key: &str) -> bool {
    let lower = key.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "privatekey"
            | "private_key"
            | "privkey"
            | "priv_key"
            | "rootkey"
            | "root_key"
            | "rootkeyhex"
            | "root_key_hex"
            | "masterkey"
            | "master_key"
            | "holderkey"
            | "holder_key"
            | "signingkey"
            | "signing_key"
            | "secretkey"
            | "secret_key"
            | "sharedsecret"
            | "shared_secret"
            | "secret"
            | "xprv"
            | "tprv"
            | "wif"
            | "seed"
            | "mnemonic"
            | "passphrase"
            | "password"
            | "pin"
            | "custominstructions"
            | "custom_instructions"
            | "derivationprefix"
            | "derivation_prefix"
            | "derivationsuffix"
            | "derivation_suffix"
            | "remittance"
            | "beef"
            | "atomicbeef"
            | "atomic_beef"
            | "rawtx"
            | "raw_tx"
            | "lockingscript"
            | "locking_script"
            | "unlockingscript"
            | "unlocking_script"
            | "scriptsig"
            | "keyring"
            | "masterkeyring"
            | "master_keyring"
            | "keyringforsubject"
            | "keyring_for_subject"
            | "publiclyrevealedkeyring"
            | "publicly_revealed_keyring"
            | "encryptedfields"
            | "decryptedfields"
            | "authorization"
            | "cookie"
            | "accesstoken"
            | "access_token"
            | "refreshtoken"
            | "refresh_token"
            | "sessiontoken"
            | "session_token"
            | "apikey"
            | "api_key"
            | "bearer"
    ) || lower.contains("privkey")
        || lower.contains("private_key")
        || lower.contains("privatekey")
        || lower.contains("keyring")
        || lower.contains("mnemonic")
        || lower.contains("passphrase")
}

fn collect_sensitive_keys(map: &Map<String, Value>) -> Vec<String> {
    let mut found = Vec::new();
    for (k, v) in map {
        if is_sensitive_field_name(k) && !v.is_null() {
            found.push(k.clone());
        }
    }
    found.sort();
    found
}

/// Scrub secret patterns (WIF, xprv/tprv, PEM private keys, Bearer tokens, and
/// explicit secret assignments) out of free-text fields such as descriptions/labels.
pub fn sanitize_free_text(raw: &str) -> (String, bool) {
    if raw.is_empty() {
        return (String::new(), false);
    }
    let lower = raw.to_ascii_lowercase();
    if lower.contains("-----begin") && lower.contains("private key") {
        return ("[REDACTED]".to_string(), true);
    }
    if lower.contains("mnemonic:")
        || lower.contains("mnemonic=")
        || lower.contains("seed:")
        || lower.contains("seed=")
    {
        return ("[REDACTED]".to_string(), true);
    }

    let mut redacted = false;
    let mut out_tokens = Vec::new();
    let mut prev_was_bearer = false;
    for token in raw.split_whitespace() {
        let trimmed = token.trim_matches(|c: char| {
            matches!(c, ',' | ';' | ')' | '(' | '[' | ']' | '{' | '}')
                || c == 34 as char
                || c == 39 as char
        });
        if prev_was_bearer {
            out_tokens.push("[REDACTED]".to_string());
            redacted = true;
            prev_was_bearer = false;
            continue;
        }
        if trimmed.eq_ignore_ascii_case("bearer") {
            out_tokens.push("Bearer".to_string());
            prev_was_bearer = true;
            continue;
        }
        if looks_like_extended_privkey(trimmed)
            || looks_like_wif(trimmed)
            || looks_like_secret_assignment(trimmed)
        {
            out_tokens.push("[REDACTED]".to_string());
            redacted = true;
        } else {
            out_tokens.push(token.to_string());
        }
    }
    if !redacted {
        return (raw.to_string(), false);
    }
    (out_tokens.join(" "), true)
}

fn looks_like_extended_privkey(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    (lower.starts_with("xprv")
        || lower.starts_with("tprv")
        || lower.starts_with("yprv")
        || lower.starts_with("zprv"))
        && s.len() >= 20
        && s.bytes().all(is_base58_byte)
}

fn looks_like_wif(s: &str) -> bool {
    let bytes = s.as_bytes();
    if !(bytes.len() == 51 || bytes.len() == 52) {
        return false;
    }
    let valid_prefix = match bytes[0] {
        b'5' | b'9' => bytes.len() == 51,
        b'K' | b'L' | b'c' => bytes.len() == 52,
        _ => false,
    };
    valid_prefix && bytes.iter().copied().all(is_base58_byte)
}

fn is_base58_byte(b: u8) -> bool {
    matches!(b, b'1'..=b'9' | b'A'..=b'H' | b'J'..=b'N' | b'P'..=b'Z' | b'a'..=b'k' | b'm'..=b'z')
}

fn looks_like_secret_assignment(token: &str) -> bool {
    let Some((lhs, rhs)) = token.split_once('=').or_else(|| token.split_once(':')) else {
        return false;
    };
    if rhs.trim().is_empty() {
        return false;
    }
    let key = lhs.trim().to_ascii_lowercase();
    matches!(
        key.as_str(),
        "wif"
            | "privkey"
            | "privatekey"
            | "private_key"
            | "rootkey"
            | "root_key"
            | "rootkeyhex"
            | "secret"
            | "secretkey"
            | "secret_key"
            | "xprv"
            | "tprv"
            | "seed"
            | "mnemonic"
            | "password"
            | "passphrase"
            | "token"
            | "api_key"
            | "apikey"
            | "authorization"
            | "derivationprefix"
            | "derivationsuffix"
    )
}

fn is_hex_len(s: &str, expected_len: usize) -> bool {
    s.len() == expected_len && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn value_is_nonempty(val: Option<&Value>) -> bool {
    match val {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(m)) => !m.is_empty(),
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(_)) => true,
    }
}

/// Compute a SHA-256 digest of a BEEF payload (byte array or hex string) so callers
/// can verify BEEF presence/identity without raw BEEF bytes ever leaving the boundary.
fn hash_beef_payload(val: &Value) -> Option<String> {
    match val {
        Value::Array(arr) if !arr.is_empty() => {
            let bytes: Option<Vec<u8>> = arr
                .iter()
                .map(|v| v.as_u64().and_then(|n| u8::try_from(n).ok()))
                .collect();
            bytes.map(|b| hex::encode(sha256(&b)))
        }
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return None;
            }
            if let Ok(decoded) = hex::decode(trimmed) {
                if !decoded.is_empty() {
                    return Some(hex::encode(sha256(&decoded)));
                }
            }
            Some(hex::encode(sha256(trimmed.as_bytes())))
        }
        _ => None,
    }
}

fn now_utc_iso8601() -> String {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    format_utc_iso8601(ms)
}

fn format_utc_iso8601(unix_ms: i64) -> String {
    let secs = unix_ms.div_euclid(1000);
    let ms = unix_ms.rem_euclid(1000);
    let days = secs.div_euclid(86_400);
    let secs_of_day = secs.rem_euclid(86_400);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{ms:03}Z")
}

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
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}

fn render_summary_human(report: &SummaryEvidenceReport, printer: Printer) {
    let mut rows = vec![
        ("Schema", report.schema.clone()),
        ("Read-Only", report.read_only.to_string()),
        ("Network", report.scope.network.clone()),
        (
            "Height",
            report
                .scope
                .chain_height
                .map(|h| h.to_string())
                .unwrap_or_else(|| "-".to_string()),
        ),
        ("Spendable", format_sats(report.balance.spendable_sats)),
        ("Unconfirmed", format_sats(report.balance.unconfirmed_sats)),
        (
            "Receipts",
            format!(
                "{} settled / {} unconfirmed / {} proposed / {} failed",
                report.receipts.verified_settled,
                report.receipts.unconfirmed,
                report.receipts.proposed,
                report.receipts.failed
            ),
        ),
        (
            "Holdings",
            format!(
                "{} settled / {} unconfirmed / {} proposed (BRC-150 proven: {})",
                report.holdings.verified_settled_outputs,
                report.holdings.unconfirmed_outputs,
                report.holdings.proposed_outputs,
                report.holdings.brc150_proven_items
            ),
        ),
        (
            "Certificates",
            format!(
                "{} settled / {} unconfirmed / {} proposed ({} HandCash)",
                report.certificates.verified_settled,
                report.certificates.unconfirmed,
                report.certificates.proposed,
                report.certificates.handcash_certified
            ),
        ),
        (
            "Redacted",
            format!("{} field(s) scrubbed", report.redaction.redacted_fields_count),
        ),
    ];
    if let Some(pk) = &report.trust.active_identity_key {
        rows.insert(4, ("Identity", printer.abbreviate(pk, 12, 10)));
    }
    printer.kv_card("HandCash Evidence Summary (Read-Only)", &rows);
}

fn render_receipts_human(report: &ReceiptsEvidenceReport, printer: Printer) {
    let rows: Vec<Vec<String>> = report
        .receipts
        .iter()
        .map(|r| {
            vec![
                r.txid
                    .as_deref()
                    .map(|t| printer.abbreviate(t, 10, 8))
                    .unwrap_or_else(|| "(no-txid)".to_string()),
                r.evidence_state.as_str().to_string(),
                r.raw_status.clone(),
                format_sats(r.satoshis),
                if r.beef_backed { "yes" } else { "no" }.to_string(),
                r.description.clone(),
            ]
        })
        .collect();
    printer.table(
        &["TXID", "EVIDENCE", "STATUS", "AMOUNT", "BEEF", "DESCRIPTION"],
        &rows,
        "No matching receipts.",
    );
}

fn render_holdings_human(report: &HoldingsEvidenceReport, printer: Printer) {
    let mut rows = Vec::new();
    for b in &report.baskets {
        for item in &b.items {
            let prov = item
                .provenance
                .as_ref()
                .map(|p| {
                    if p.origin_verified {
                        "brc150:proven"
                    } else {
                        "unproven"
                    }
                })
                .unwrap_or("-");
            rows.push(vec![
                item.basket.clone(),
                printer.abbreviate(&item.outpoint, 12, 10),
                item.evidence_state.as_str().to_string(),
                item.satoshis.to_string(),
                prov.to_string(),
            ]);
        }
    }
    printer.table(
        &["BASKET", "OUTPOINT", "EVIDENCE", "SATS", "PROVENANCE"],
        &rows,
        "No matching holdings.",
    );
}

fn render_certificates_human(report: &CertificatesEvidenceReport, printer: Printer) {
    let rows: Vec<Vec<String>> = report
        .certificates
        .iter()
        .map(|c| {
            vec![
                printer.abbreviate(&c.certificate_type, 12, 6),
                printer.abbreviate(&c.serial_number, 10, 6),
                c.evidence_state.as_str().to_string(),
                c.certifier_trust.clone(),
                c.field_names.join(", "),
            ]
        })
        .collect();
    printer.table(
        &["TYPE", "SERIAL", "EVIDENCE", "TRUST", "FIELDS (REDACTED)"],
        &rows,
        "No matching certificates.",
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::thread;

    const SAMPLE_TXID_SETTLED: &str =
        "1111111111111111111111111111111111111111111111111111111111111111";
    const SAMPLE_TXID_UNCONFIRMED: &str =
        "2222222222222222222222222222222222222222222222222222222222222222";
    const SAMPLE_TXID_PROPOSED: &str =
        "3333333333333333333333333333333333333333333333333333333333333333";
    const SAMPLE_TXID_FAILED: &str =
        "4444444444444444444444444444444444444444444444444444444444444444";
    const SAMPLE_WIF: &str = "KwDiBf89QgGbjEhKnhXJuH7LrciVrZi3qYjgd9M7rFU73sVHnoWn";
    const SAMPLE_XPRV: &str = "xprv9s21ZrQH143K3QTDL4LXw2F7HEK3wJUD2nW2nRk4stbPy6cq3jPPqjiChkVvvNKmPGJxWUtg6LnF5kejMRNNU3TGtRBeJgk33yuGBxrMPHi";
    const SAMPLE_ROOT_HEX: &str =
        "deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef";
    const SAMPLE_SECRET_FIELD_VAL: &str = "SUPER-SECRET-EMAIL-VALUE-991122";
    const SAMPLE_KEYRING_SECRET: &str = "AES-KEYRING-CIPHERTEXT-DO-NOT-LEAK";

    fn sample_custom_instructions() -> String {
        json!({
            "derivationPrefix": "TOPSECRET-PREFIX",
            "derivationSuffix": "TOPSECRET-SUFFIX"
        })
        .to_string()
    }

    fn test_runtime_config(bridge_url: &str) -> RuntimeConfig {
        RuntimeConfig {
            profile_name: "default".to_string(),
            bridge_url: bridge_url.to_string(),
            origin: "http://localhost".to_string(),
            format: OutputFormat::Json,
            format_explicit: false,
            timeout_secs: 5,
            quiet: false,
            verbose: false,
            no_color: true,
            full: false,
        }
    }

    fn spawn_multi_mock_bridge<F>(expected_requests: usize, handler: F) -> String
    where
        F: Fn(&str, &Value) -> (u16, Value) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handler = Arc::new(handler);
        thread::spawn(move || {
            for _ in 0..expected_requests {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buf = vec![0u8; 65536];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req_str = String::from_utf8_lossy(&buf[..n]);
                let first_line = req_str.lines().next().unwrap_or("");
                let path = first_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .trim_start_matches('/');
                let body_str = req_str.split("\r\n\r\n").nth(1).unwrap_or("{}");
                let body: Value = serde_json::from_str(body_str).unwrap_or_else(|_| json!({}));
                let (status, resp_val) = handler(path, &body);
                let resp_body = resp_val.to_string();
                let resp = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                    resp_body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        format!("http://{addr}")
    }

    fn mock_rich_bridge_handler(path: &str, body: &Value) -> (u16, Value) {
        let custom_instr = sample_custom_instructions();
        match path {
            "health" => (200, json!({ "ok": true, "version": "1.3.725" })),
            "isAuthenticated" => (200, json!({ "authenticated": true })),
            "getNetwork" => (200, json!({ "network": "mainnet" })),
            "getPublicKey" => (200, json!({ "publicKey": PINNED_HANDCASH_ROOT_KEY })),
            "getHeight" => (200, json!({ "height": 890_123 })),
            "getBalance" => (
                200,
                json!({
                    "confirmedSats": 150_000,
                    "spendableSats": 150_000,
                    "pendingSats": 25_000,
                    "totalSats": 175_000,
                    "rootKeyHex": SAMPLE_ROOT_HEX
                }),
            ),
            "listActions" => (
                200,
                json!({
                    "totalActions": 5,
                    "actions": [
                        {
                            "txid": SAMPLE_TXID_SETTLED,
                            "status": "completed",
                            "satoshis": -12000,
                            "isOutgoing": true,
                            "blockHeight": 890100,
                            "confirmations": 23,
                            "merklePath": "01020304",
                            "beef": [1, 2, 3, 4, 5, 6],
                            "rawTx": "0100000001abcdef",
                            "privateKey": SAMPLE_ROOT_HEX,
                            "description": "Invoice #42 settled",
                            "labels": ["invoice", "agent-slice"]
                        },
                        {
                            "txid": SAMPLE_TXID_UNCONFIRMED,
                            "status": "unproven",
                            "satoshis": 25000,
                            "isOutgoing": false,
                            "beef": [9, 8, 7],
                            "description": format!("Incoming with leaked {SAMPLE_WIF} token"),
                            "labels": ["incoming", "Bearer secret-jwt-123"]
                        },
                        {
                            "txid": SAMPLE_TXID_PROPOSED,
                            "status": "nosend",
                            "satoshis": -5000,
                            "isOutgoing": true,
                            "description": format!("Draft proposal xprv={SAMPLE_XPRV}"),
                            "labels": ["draft"]
                        },
                        {
                            "txid": SAMPLE_TXID_FAILED,
                            "status": "doubleSpend",
                            "satoshis": -900,
                            "isOutgoing": true,
                            "description": "Conflicting spend"
                        },
                        {
                            "status": "mystery_custom_state",
                            "satoshis": 100,
                            "description": "Unrecognized status must fail closed"
                        }
                    ]
                }),
            ),
            "listOutputs" => {
                let basket = body.get("basket").and_then(Value::as_str).unwrap_or("default");
                if basket == "1sat" {
                    (
                        200,
                        json!({
                            "totalOutputs": 3,
                            "outputs": [
                                {
                                    "outpoint": format!("{SAMPLE_TXID_SETTLED}.0"),
                                    "satoshis": 1,
                                    "spendable": true,
                                    "authenticity": "brc150",
                                    "originVerified": true,
                                    "provenOrigin": format!("{SAMPLE_TXID_SETTLED}_0"),
                                    "customInstructions": custom_instr,
                                    "lockingScript": "76a914deadbeef88ac",
                                    "tags": ["collection:fox"]
                                },
                                {
                                    "outpoint": format!("{SAMPLE_TXID_UNCONFIRMED}.0"),
                                    "satoshis": 1,
                                    "spendable": true,
                                    "authenticity": "indexer",
                                    "originVerified": false,
                                    "provenOrigin": format!("{SAMPLE_TXID_UNCONFIRMED}_0"),
                                    "tags": ["unverified"]
                                },
                                {
                                    "outpoint": format!("{SAMPLE_TXID_PROPOSED}.0"),
                                    "satoshis": 1,
                                    "spendable": false,
                                    "status": "nosend",
                                    "authenticity": "brc150",
                                    "originVerified": true,
                                    "tags": ["proposed"]
                                }
                            ]
                        }),
                    )
                } else {
                    (
                        200,
                        json!({
                            "totalOutputs": 3,
                            "outputs": [
                                {
                                    "outpoint": format!("{SAMPLE_TXID_SETTLED}.1"),
                                    "satoshis": 150000,
                                    "spendable": true,
                                    "confirmed": true,
                                    "blockHeight": 890100,
                                    "customInstructions": custom_instr,
                                    "tags": ["change"]
                                },
                                {
                                    "outpoint": format!("{SAMPLE_TXID_UNCONFIRMED}.1"),
                                    "satoshis": 25000,
                                    "spendable": true,
                                    "tags": ["change"]
                                },
                                {
                                    "outpoint": format!("{SAMPLE_TXID_PROPOSED}.1"),
                                    "satoshis": 5000,
                                    "spendable": false,
                                    "status": "proposed",
                                    "tags": ["draft"]
                                }
                            ]
                        }),
                    )
                }
            }
            "listCertificates" => (
                200,
                json!({
                    "totalCertificates": 3,
                    "certificates": [
                        {
                            "type": "handcash-handle-v1",
                            "serialNumber": "ser-001",
                            "subject": PINNED_HANDCASH_ROOT_KEY,
                            "certifier": LEGACY_HANDCASH_CERTIFIER_KEY,
                            "revocationOutpoint": format!("{SAMPLE_TXID_SETTLED}.2"),
                            "signature": "30440220abcd",
                            "fields": {
                                "email": SAMPLE_SECRET_FIELD_VAL,
                                "handle": "$alice"
                            },
                            "keyring": { "email": SAMPLE_KEYRING_SECRET },
                            "masterKeyring": { "email": SAMPLE_KEYRING_SECRET }
                        },
                        {
                            "type": "kyc-draft",
                            "serialNumber": "ser-002",
                            "subject": PINNED_HANDCASH_ROOT_KEY,
                            "certifier": "02aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                            "signature": "",
                            "fields": { "ssn": "123-45-6789" }
                        },
                        {
                            "type": "old-cert",
                            "serialNumber": "ser-003",
                            "subject": PINNED_HANDCASH_ROOT_KEY,
                            "certifier": PINNED_HANDCASH_ROOT_KEY,
                            "revocationOutpoint": format!("{SAMPLE_TXID_FAILED}.0"),
                            "signature": "30440220dead",
                            "revoked": true,
                            "fields": {}
                        }
                    ]
                }),
            ),
            "listBntAssets" => (
                200,
                json!({
                    "assets": [
                        {
                            "assetId": "bnt-gold-1",
                            "symbol": "GOLD",
                            "balance": "1000",
                            "settled": true,
                            "holderKey": SAMPLE_ROOT_HEX
                        }
                    ]
                }),
            ),
            "listCountersignedAssets" => (
                200,
                json!({
                    "assets": [
                        {
                            "assetId": "ipt-handle-1",
                            "symbol": "$alice",
                            "balance": "1",
                            "status": "pending_countersign"
                        }
                    ]
                }),
            ),
            _ => (404, json!({ "status": "error", "message": "not found" })),
        }
    }

    fn assert_json_contains_no_secrets(serialized: &str) {
        for forbidden in [
            SAMPLE_WIF,
            SAMPLE_XPRV,
            SAMPLE_ROOT_HEX,
            SAMPLE_SECRET_FIELD_VAL,
            SAMPLE_KEYRING_SECRET,
            "TOPSECRET-PREFIX",
            "TOPSECRET-SUFFIX",
            "secret-jwt-123",
            "123-45-6789",
            "0100000001abcdef",
            "76a914deadbeef88ac",
        ] {
            assert!(
                !serialized.contains(forbidden),
                "Secret material '{forbidden}' leaked into evidence JSON: {serialized}"
            );
        }
    }

    #[test]
    fn read_only_guard_blocks_write_sign_and_secret_reads() {
        for allowed in READ_ONLY_BRIDGE_METHODS {
            let body = if *allowed == "getPublicKey" {
                json!({ "identityKey": true })
            } else {
                json!({})
            };
            assert!(ReadOnlyBridge::validate_call(allowed, &body).is_ok());
        }

        for blocked in [
            "createAction",
            "signAction",
            "abortAction",
            "internalizeAction",
            "relinquishOutput",
            "relinquishCertificate",
            "createSignature",
            "decrypt",
            "encrypt",
            "createHmac",
            "sendCoins",
            "transferBntAsset",
        ] {
            assert!(
                ReadOnlyBridge::validate_call(blocked, &json!({})).is_err(),
                "Expected '{blocked}' to be refused in read-only evidence mode"
            );
        }

        assert!(ReadOnlyBridge::validate_call(
            "getPublicKey",
            &json!({ "protocolID": [2, "foo"], "keyID": "1" })
        )
        .is_err());

        assert!(ReadOnlyBridge::validate_call(
            "listOutputs",
            &json!({ "basket": "1sat", "includeCustomInstructions": true })
        )
        .is_err());
        assert!(ReadOnlyBridge::validate_call(
            "listOutputs",
            &json!({ "basket": "default", "include": "locking scripts" })
        )
        .is_err());
    }

    #[test]
    fn receipts_classify_settled_vs_unconfirmed_vs_proposed_and_redact_secrets() {
        let url = spawn_multi_mock_bridge(6, mock_rich_bridge_handler);
        let client = BridgeClient::new(&url, "http://localhost", 5, false).unwrap();
        let cfg = test_runtime_config(&url);
        let ro = ReadOnlyBridge::new(&client);

        let report = build_receipts_report(&ro, &cfg, &ReceiptsArgs::default()).unwrap();
        assert_eq!(report.schema, RECEIPTS_SCHEMA);
        assert_eq!(report.schema_version, EVIDENCE_SCHEMA_VERSION);
        assert!(report.read_only);
        assert_eq!(report.counts.total_reported, 5);
        assert_eq!(report.counts.returned, 5);
        assert_eq!(report.counts.verified_settled, 1);
        assert_eq!(report.counts.unconfirmed, 1);
        assert_eq!(report.counts.proposed, 1);
        assert_eq!(report.counts.failed, 1);
        assert_eq!(report.counts.unknown, 1);

        let settled = &report.receipts[0];
        assert_eq!(settled.evidence_state, EvidenceState::VerifiedSettled);
        assert!(settled.is_settled);
        assert!(!settled.is_proposal);
        assert!(settled.beef_backed);
        assert_eq!(settled.beef_sha256.as_deref().map(str::len), Some(64));
        assert_eq!(settled.block_height, Some(890100));
        assert_eq!(settled.confirmations, Some(23));

        // Unconfirmed receipt even WITH beef array MUST NOT be promoted to settled.
        let unconf = &report.receipts[1];
        assert_eq!(unconf.evidence_state, EvidenceState::Unconfirmed);
        assert!(!unconf.is_settled);
        assert!(!unconf.is_proposal);
        assert!(unconf.description.contains("[REDACTED]"));
        assert!(unconf.labels.iter().any(|l| l.contains("[REDACTED]")));

        let proposed = &report.receipts[2];
        assert_eq!(proposed.evidence_state, EvidenceState::Proposed);
        assert!(!proposed.is_settled);
        assert!(proposed.is_proposal);

        assert_eq!(report.receipts[3].evidence_state, EvidenceState::Failed);
        assert!(!report.receipts[3].is_settled);
        assert_eq!(report.receipts[4].evidence_state, EvidenceState::Unknown);
        assert!(!report.receipts[4].is_settled);

        assert!(report.redaction.private_keys_excluded);
        assert!(report.redaction.raw_beef_excluded);
        assert!(report.redaction.redacted_fields_count > 0);

        let serialized = serde_json::to_string_pretty(&report).unwrap();
        assert_json_contains_no_secrets(&serialized);
    }

    #[test]
    fn holdings_separate_settled_proven_vs_unconfirmed_vs_proposed_and_redact_custody_rows() {
        let url = spawn_multi_mock_bridge(10, mock_rich_bridge_handler);
        let client = BridgeClient::new(&url, "http://localhost", 5, false).unwrap();
        let cfg = test_runtime_config(&url);
        let ro = ReadOnlyBridge::new(&client);

        let opts = HoldingsArgs {
            include_tokens: true,
            ..HoldingsArgs::default()
        };
        let report = build_holdings_report(&ro, &cfg, &opts).unwrap();
        assert_eq!(report.schema, HOLDINGS_SCHEMA);
        assert!(report.read_only);
        assert_eq!(report.balance.confirmed_sats, Some(150_000));
        assert_eq!(report.balance.unconfirmed_sats, 25_000);
        assert_eq!(report.balance.total_sats, 175_000);

        let default_basket = &report.baskets[0];
        assert_eq!(default_basket.basket, "default");
        assert_eq!(default_basket.verified_settled, 1);
        assert_eq!(default_basket.unconfirmed, 1);
        assert_eq!(default_basket.proposed, 1);
        assert_eq!(default_basket.items[0].evidence_state, EvidenceState::VerifiedSettled);
        assert_eq!(default_basket.items[1].evidence_state, EvidenceState::Unconfirmed);
        assert_eq!(default_basket.items[2].evidence_state, EvidenceState::Proposed);

        let one_sat = &report.baskets[1];
        assert_eq!(one_sat.basket, "1sat");
        assert_eq!(one_sat.verified_settled, 1);
        assert_eq!(one_sat.unconfirmed, 1);
        assert_eq!(one_sat.proposed, 1);
        assert!(one_sat.items[0].provenance.as_ref().unwrap().origin_verified);
        assert!(!one_sat.items[1].provenance.as_ref().unwrap().origin_verified);
        assert_eq!(one_sat.items[1].provenance.as_ref().unwrap().authenticity, "unproven");
        assert_eq!(one_sat.items[2].evidence_state, EvidenceState::Proposed);
        assert_eq!(report.counts.brc150_proven, 1);
        assert_eq!(report.counts.unproven_items, 1);

        let tokens = report.tokens.as_ref().unwrap();
        assert_eq!(tokens.bnt.len(), 1);
        assert_eq!(tokens.bnt[0].evidence_state, EvidenceState::VerifiedSettled);
        assert_eq!(tokens.ipt.len(), 1);
        assert_eq!(tokens.ipt[0].evidence_state, EvidenceState::Proposed);
        assert!(tokens.ipt[0].is_proposal);

        let serialized = serde_json::to_string_pretty(&report).unwrap();
        assert_json_contains_no_secrets(&serialized);
    }

    #[test]
    fn certificates_redact_keyrings_and_field_values_and_classify_trust() {
        let url = spawn_multi_mock_bridge(6, mock_rich_bridge_handler);
        let client = BridgeClient::new(&url, "http://localhost", 5, false).unwrap();
        let cfg = test_runtime_config(&url);
        let ro = ReadOnlyBridge::new(&client);

        let report = build_certificates_report(&ro, &cfg, &CertificatesArgs::default()).unwrap();
        assert_eq!(report.schema, CERTIFICATES_SCHEMA);
        assert!(report.read_only);
        assert_eq!(report.counts.total_reported, 3);
        assert_eq!(report.counts.verified_settled, 1);
        assert_eq!(report.counts.proposed, 1);
        assert_eq!(report.counts.revoked, 1);
        assert_eq!(report.counts.handcash_certified, 2);

        let settled_cert = &report.certificates[0];
        assert_eq!(settled_cert.evidence_state, EvidenceState::VerifiedSettled);
        assert_eq!(settled_cert.certifier_trust, "handcash_legacy_certifier");
        assert_eq!(settled_cert.field_names, vec!["email", "handle"]);
        assert!(settled_cert.fields_redacted);
        assert!(settled_cert.keyring_redacted);

        let draft_cert = &report.certificates[1];
        assert_eq!(draft_cert.evidence_state, EvidenceState::Proposed);
        assert!(draft_cert.is_proposal);
        assert!(!draft_cert.signature_present);
        assert_eq!(draft_cert.field_names, vec!["ssn"]);

        let revoked_cert = &report.certificates[2];
        assert_eq!(revoked_cert.evidence_state, EvidenceState::Failed);
        assert!(revoked_cert.revoked);
        assert_eq!(revoked_cert.certifier_trust, "handcash_root");

        let serialized = serde_json::to_string_pretty(&report).unwrap();
        assert_json_contains_no_secrets(&serialized);
    }

    #[test]
    fn summary_report_aggregates_all_slices_and_flags_proposals_and_unconfirmed() {
        let url = spawn_multi_mock_bridge(12, mock_rich_bridge_handler);
        let client = BridgeClient::new(&url, "http://localhost", 5, false).unwrap();
        let cfg = test_runtime_config(&url);
        let ro = ReadOnlyBridge::new(&client);

        let opts = SummaryArgs {
            include_tokens: true,
            ..SummaryArgs::default()
        };
        let report = build_summary_report(&ro, &cfg, &opts).unwrap();
        assert_eq!(report.schema, SUMMARY_SCHEMA);
        assert_eq!(report.schema_version, 1);
        assert!(report.read_only);
        assert!(report.trust.matches_pinned_handcash_root);
        assert_eq!(report.receipts.verified_settled, 1);
        assert_eq!(report.receipts.unconfirmed, 1);
        assert_eq!(report.receipts.proposed, 1);
        assert_eq!(report.receipts.verified_settled_net_sats, -12_000);
        assert_eq!(report.receipts.unconfirmed_net_sats, 25_000);
        assert_eq!(report.receipts.proposed_net_sats, -5_000);
        assert_eq!(report.holdings.verified_settled_outputs, 2);
        assert_eq!(report.holdings.brc150_proven_items, 1);
        assert_eq!(report.holdings.unproven_items, 1);
        assert_eq!(report.holdings.bnt_count, 1);
        assert_eq!(report.holdings.ipt_count, 1);
        assert!(report.warnings.iter().any(|w| w.contains("proposed")));
        assert!(report.warnings.iter().any(|w| w.contains("unconfirmed")));

        let serialized = serde_json::to_string_pretty(&report).unwrap();
        assert_json_contains_no_secrets(&serialized);
    }

    #[test]
    fn settled_only_and_txid_filters_scope_results() {
        let url = spawn_multi_mock_bridge(6, mock_rich_bridge_handler);
        let client = BridgeClient::new(&url, "http://localhost", 5, false).unwrap();
        let cfg = test_runtime_config(&url);
        let ro = ReadOnlyBridge::new(&client);

        let opts = parse_receipts_args(&[
            "--settled-only".to_string(),
            "--txid".to_string(),
            SAMPLE_TXID_SETTLED.to_string(),
        ])
        .unwrap();
        let report = build_receipts_report(&ro, &cfg, &opts).unwrap();
        assert!(report.scope.settled_only);
        assert_eq!(report.receipts.len(), 1);
        assert_eq!(report.receipts[0].txid.as_deref(), Some(SAMPLE_TXID_SETTLED));
        assert!(report.receipts[0].is_settled);

        assert_eq!(
            parse_receipts_args(&["--txid".to_string(), "not-a-txid".to_string()])
                .unwrap_err()
                .exit_code,
            crate::bridge::ExitCode::Usage
        );
        assert_eq!(
            parse_receipts_args(&["--state".to_string(), "bogus".to_string()])
                .unwrap_err()
                .exit_code,
            crate::bridge::ExitCode::Usage
        );
    }

    #[test]
    fn legacy_brc156_pin_maps_to_brc150_without_promoting_indexer_data() {
        let brc156_proven = json!({
            "outpoint": format!("{SAMPLE_TXID_SETTLED}.0"),
            "satoshis": 1,
            "spendable": true,
            "authenticity": "brc156",
            "originVerified": true,
            "provenOrigin": format!("{SAMPLE_TXID_SETTLED}_0")
        });
        let h1 = classify_holding_output("1sat", &brc156_proven, false);
        assert_eq!(h1.evidence_state, EvidenceState::VerifiedSettled);
        assert_eq!(h1.provenance.as_ref().unwrap().authenticity, "brc150");
        assert!(h1.provenance.as_ref().unwrap().origin_verified);

        let indexer_spoof = json!({
            "outpoint": format!("{SAMPLE_TXID_UNCONFIRMED}.0"),
            "satoshis": 1,
            "spendable": true,
            "authenticity": "indexer",
            "originVerified": true,
            "provenOrigin": format!("{SAMPLE_TXID_UNCONFIRMED}_0")
        });
        let h2 = classify_holding_output("1sat", &indexer_spoof, false);
        assert_eq!(h2.evidence_state, EvidenceState::Unconfirmed);
        assert!(!h2.is_settled);
        assert!(!h2.provenance.as_ref().unwrap().origin_verified);
        assert_eq!(h2.provenance.as_ref().unwrap().authenticity, "unproven");
    }

    #[test]
    fn free_text_sanitizer_redacts_pem_wif_xprv_bearer_and_secret_assignments() {
        let (pem, r1) = sanitize_free_text("-----BEGIN PRIVATE KEY-----\nMIIE...\n-----END PRIVATE KEY-----");
        assert!(r1);
        assert_eq!(pem, "[REDACTED]");

        let (wif, r2) = sanitize_free_text(&format!("backup {SAMPLE_WIF} ok"));
        assert!(r2);
        assert_eq!(wif, "backup [REDACTED] ok");

        let (xprv, r3) = sanitize_free_text(&format!("key {SAMPLE_XPRV}"));
        assert!(r3);
        assert_eq!(xprv, "key [REDACTED]");

        let (bearer, r4) = sanitize_free_text("Authorization Bearer tok_live_987654");
        assert!(r4);
        assert_eq!(bearer, "Authorization Bearer [REDACTED]");

        let (assign, r5) = sanitize_free_text("note privateKey=abcd1234 done");
        assert!(r5);
        assert_eq!(assign, "note [REDACTED] done");

        let (mnem, r6) = sanitize_free_text("mnemonic: abandon abandon abandon");
        assert!(r6);
        assert_eq!(mnem, "[REDACTED]");

        let (safe, r7) = sanitize_free_text("Payment for coffee #1234 (0.01 BSV)");
        assert!(!r7);
        assert_eq!(safe, "Payment for coffee #1234 (0.01 BSV)");
    }
}
