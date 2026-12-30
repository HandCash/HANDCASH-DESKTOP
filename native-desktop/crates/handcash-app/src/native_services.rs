// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Native Rust runtime services closing TS parity gates:
//! - Support log upload (`logShip.ts` parity, scrubbed via `log_privacy`)
//! - Cloud BRC-39 remote backup/restore + empty-local guard + recompose
//! - BRC-249 account holding records, signed release requests, and BRC-38 delta handover
//! - Native screenshot capture to system clipboard
//! - Native app-browser window launcher

use crate::messagebox::{
    acknowledge_messages, build_messagebox_auth_headers, default_messagebox_base, list_messages,
    send_message,
};
use crate::state::{now_ms, AppServices};
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use handcash_primitives::encoding::{decode_hex, encode_hex, sha256};
use handcash_primitives::keys::{
    brc78_decrypt, brc78_encrypt, sign_ecdsa_compact, sign_ecdsa_der, verify_ecdsa_der,
    SecretKeyBytes,
};
use handcash_primitives::x25519_seal::{
    open_from_self_x25519, seal_to_self_x25519, X25519_SEAL_MAGIC,
};
use handcash_shell::log_privacy::LogScrubber;
use hkdf::Hkdf;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::Sha256;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// Bidirectional cross-device protocol & backup version compatibility guard
// ---------------------------------------------------------------------------

/// Result of comparing a peer or backup record's protocol/format version
/// against the range supported by this installation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VersionCompatError {
    /// The remote peer or backup record is older than `local_min` — the other device must update.
    RemoteTooOld {
        remote: u64,
        local_min: u64,
    },
    /// This installation is older than the remote version or the remote's required minimum — this device must update.
    LocalTooOld {
        local_max: u64,
        required: u64,
    },
}

impl VersionCompatError {
    pub const fn error_code(self) -> &'static str {
        match self {
            Self::RemoteTooOld { .. } => "peer-outdated",
            Self::LocalTooOld { .. } => "client-outdated",
        }
    }

    pub fn message(self, surface: &str) -> String {
        match self {
            Self::RemoteTooOld { remote, local_min } => format!(
                "Update the other device before proceeding: its {surface} version (v{remote}) is older than the minimum supported version (v{local_min})."
            ),
            Self::LocalTooOld { local_max, required } => format!(
                "Update HandCash on this device before proceeding: the other device or backup requires {surface} v{required}, but this app only supports up to v{local_max}."
            ),
        }
    }
}

/// Bidirectionally validate a peer/backup record version and optional peer-required
/// minimum version against `[local_min, local_max]`.
pub fn check_version_compat(
    local_min: u64,
    local_max: u64,
    remote_version: u64,
    remote_min_required: Option<u64>,
) -> Result<(), VersionCompatError> {
    if remote_version < local_min {
        return Err(VersionCompatError::RemoteTooOld {
            remote: remote_version,
            local_min,
        });
    }
    if remote_version > local_max {
        return Err(VersionCompatError::LocalTooOld {
            local_max,
            required: remote_version,
        });
    }
    if let Some(req) = remote_min_required {
        if req > local_max {
            return Err(VersionCompatError::LocalTooOld {
                local_max,
                required: req,
            });
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Support Log Upload (`src/wallet/logShip.ts` parity)
// ---------------------------------------------------------------------------

const MAX_LOG_UPLOAD_BYTES: usize = 512 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogUploadReceipt {
    pub status: u16,
    pub bytes_sent: usize,
    pub lines_sent: usize,
}

fn host_is_strict_loopback(host: &str) -> bool {
    let trimmed = host.trim();
    if trimmed.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let ip_candidate = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    ip_candidate
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

/// Strict `url::Url` + `IpAddr::is_loopback()` validation (`HC-S40-02`).
/// Rejects `127.0.0.1.evil.tld`, `localhost@evil`, embedded credentials,
/// non-https schemes, and plaintext non-loopback `http://`.
pub fn validate_https_or_loopback_url(raw: &str) -> Result<reqwest::Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("URL must not be empty.".into());
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("URL cannot contain whitespace or control characters.".into());
    }
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|_| "URL is malformed.".to_string())?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("URL must not contain embedded credentials.".into());
    }
    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| "URL is missing a host.".to_string())?;
    match parsed.scheme() {
        "https" => Ok(parsed),
        "http" if host_is_strict_loopback(host) => Ok(parsed),
        _ => Err("URL must use https:// (or loopback http:// for local testing).".into()),
    }
}

/// Validate a BRC-39 history backup base URL (`HC-S40-02`).
pub fn validate_history_backup_url(raw: &str) -> Result<String, String> {
    let _ = validate_https_or_loopback_url(raw)?;
    Ok(raw.trim().trim_end_matches('/').to_string())
}

pub fn validate_log_upload_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter a support upload URL first.".into());
    }
    validate_https_or_loopback_url(trimmed)
        .map_err(|_| "Upload URL must use https:// (or localhost for testing).".to_string())?;
    Ok(trimmed.to_string())
}

/// Scrub every line through `LogScrubber` and bound total payload before upload.
pub fn prepare_scrubbed_log_payload(raw_logs: &str) -> (String, usize) {
    let scrubber = LogScrubber::new_random();
    let mut out = String::new();
    let mut count = 0usize;
    for line in raw_logs.lines() {
        let clean = scrubber.scrub(line);
        if out.len() + clean.len() + 1 > MAX_LOG_UPLOAD_BYTES {
            break;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&clean);
        count += 1;
    }
    (out, count)
}

pub async fn upload_support_logs_guarded(
    services: &AppServices,
    upload_url: &str,
    raw_logs: &str,
    app_version: &str,
) -> Result<LogUploadReceipt, String> {
    if services.is_network_disabled() {
        return Err("Network access is disabled.".into());
    }
    let root = {
        let guard = services.session.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().map(|a| a.deriver.root_key().clone())
    };
    upload_support_logs_signed(upload_url, raw_logs, app_version, root.as_ref()).await
}

pub async fn upload_support_logs(
    upload_url: &str,
    raw_logs: &str,
    app_version: &str,
) -> Result<LogUploadReceipt, String> {
    upload_support_logs_signed(upload_url, raw_logs, app_version, None).await
}

pub async fn upload_support_logs_signed(
    upload_url: &str,
    raw_logs: &str,
    app_version: &str,
    root: Option<&SecretKeyBytes>,
) -> Result<LogUploadReceipt, String> {
    let url = validate_log_upload_url(upload_url)?;
    let (body, lines_sent) = prepare_scrubbed_log_payload(raw_logs);
    if body.is_empty() {
        return Err("No session log lines to upload.".into());
    }
    let bytes_sent = body.len();
    let client = shared_http_client()?;
    let mut req = client
        .post(&url)
        .timeout(Duration::from_secs(15))
        .header("Content-Type", "text/plain; charset=utf-8")
        .header("X-HandCash-Version", app_version);
    if let Some(sk) = root {
        let headers = signed_identity_request_headers(
            sk,
            "logs",
            "POST",
            &url,
            "text/plain; charset=utf-8",
            body.as_bytes(),
            now_ms(),
            "",
            "",
            "",
        )?;
        for (k, v) in headers {
            req = req.header(k, v);
        }
    }
    let resp = req
        .body(body)
        .send()
        .await
        .map_err(|e| format!("Upload failed: {e}"))?;
    let status = resp.status().as_u16();
    if !resp.status().is_success() {
        return Err(format!("Support server rejected log upload (HTTP {status})."));
    }
    Ok(LogUploadReceipt {
        status,
        bytes_sent,
        lines_sent,
    })
}

// ---------------------------------------------------------------------------
// Native App Browser Window Launcher (`AppBrowserPanel` parity)
// ---------------------------------------------------------------------------

pub fn launch_app_browser_window(url: &str) -> Result<String, String> {
    let trimmed = url.trim();
    validate_https_or_loopback_url(trimmed)
        .map_err(|_| "Only https:// or localhost URLs may be opened.".to_string())?;
    crate::platform::open_external_url(trimmed)?;
    Ok("Opened in browser".into())
}

// ---------------------------------------------------------------------------
// Cloud BRC-39 History Backup, Empty-Local Guard & Recompose
// (`historyBackup.ts`, `historyEmptyGuard.ts`, `recompose.ts` parity)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EmptyGuardDecision {
    Allow,
    RefuseEmptyOverwrite,
    RefuseDisplacedHolder,
}

/// Exact parity with `src/wallet/historyEmptyGuard.ts` + displaced-holder rule.
pub fn check_history_upload_guard(
    local_output_count: usize,
    local_action_count: usize,
    remote_non_empty: bool,
    held_here: bool,
    force_manual: bool,
) -> EmptyGuardDecision {
    if !held_here {
        return EmptyGuardDecision::RefuseDisplacedHolder;
    }
    let local_empty = local_output_count == 0 && local_action_count == 0;
    if local_empty && remote_non_empty && !force_manual {
        return EmptyGuardDecision::RefuseEmptyOverwrite;
    }
    EmptyGuardDecision::Allow
}

const BRC39_MEDIA: &str = "application/vnd.brc39.wallet";

/// Returns true when the vault has never saved explicit history-backup prefs
/// (`HISTORY_BACKUP_PREFS_KEY` absent in durable storage) AND already carries
/// BRC-249 cloud-reconciled holding records (`holding.seq > 0` or `kind == "elsewhere"`).
/// Preserves P0-5: fresh vaults and explicit file-only opt-outs (`baseUrl: ""`) return false.
fn vault_has_cloud_holding_without_optout(services: &AppServices) -> bool {
    if services.has_saved_history_backup_prefs() {
        return false;
    }
    let master_ik = {
        let guard = services.session.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().map(|a| a.vault.record.identity_key.clone())
    };
    let Some(master_ik) = master_ik else {
        return false;
    };
    let store_key = format!("{}{master_ik}", crate::state::VAULT_ACCOUNTS_PREFIX);
    let Some(raw) = services.durable.get(&store_key) else {
        return false;
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    v.get("accounts")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|arr| {
            arr.iter().any(|item| {
                let Some(h) = item.get("holding") else {
                    return false;
                };
                let is_elsewhere = h
                    .get("kind")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|k| k == "elsewhere");
                let has_seq = h.get("seq").and_then(serde_json::Value::as_u64).unwrap_or(0) > 0;
                is_elsewhere || has_seq
            })
        })
}

/// Returns the configured remote BRC-39 backup base URL, or `None` when opted out (file-only mode)
/// or when network access is disabled (`src/wallet/historyBackupPrefs.ts:resolveHistoryBackupBaseUrl`).
/// Enforces strict `url::Url` + `IpAddr::is_loopback()` validation (`HC-S40-02`).
pub fn resolved_history_base_url(services: &AppServices) -> Option<String> {
    if services.is_network_disabled() {
        return None;
    }
    let prefs = services.load_history_backup_prefs();
    let anchored_to_handcash = prefs
        .service_identity_key
        .as_deref()
        .is_some_and(|k| {
            crate::service_directory::HANDCASH_PINNED_ROOT_KEYS
                .iter()
                .any(|root| root.eq_ignore_ascii_case(k))
        });
    let configured = if prefs.effective_base_url().is_empty()
        && (anchored_to_handcash || vault_has_cloud_holding_without_optout(services))
    {
        crate::state::SUGGESTED_HISTORY_BACKUP_BASE_URL
    } else {
        prefs.effective_base_url()
    };
    let resolved = crate::service_directory::resolve_history_backup_url(services, configured);
    validate_history_backup_url(&resolved).ok()
}

/// Resolve the HandCash cloud storage base URL for identity-keyed Settings backups and saved
/// imports (`account-meta.json` and `vault-meta.json`).
///
/// Looked up from the wallet identity against the root-signed HandCash service directory
/// (never gated on a saved or configured `HistoryBackupPrefs.base_url`), while strictly
/// respecting `is_network_disabled()`.
pub fn resolved_identity_metadata_base_url(services: &AppServices) -> Option<String> {
    if services.is_network_disabled() {
        return None;
    }
    if let Some(override_base) = services.metadata_base_override() {
        return validate_history_backup_url(&override_base).ok();
    }
    let resolved = crate::service_directory::resolve_history_backup_url(
        services,
        crate::state::SUGGESTED_HISTORY_BACKUP_BASE_URL,
    );
    validate_history_backup_url(&resolved).ok()
}

/// Pull, CRDT-merge, and push Settings backups and saved imports (`account-meta.json` +
/// `vault-meta.json`) keyed purely by the active wallet's identity key (zero URL setup).
pub async fn sync_identity_metadata_with_base(
    services: &AppServices,
    base: &str,
) -> Result<(
    crate::account_metadata::MetadataSyncOutcome,
    crate::account_metadata::MetadataSyncOutcome,
), String> {
    if services.is_network_disabled() {
        return Err("Network access is disabled.".into());
    }
    let validated_base = validate_history_backup_url(base)?;
    let meta_ctx = {
        let guard = services.session.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().map(|a| {
            let master_key = a
                .vault
                .master
                .account_private_key(0)
                .unwrap_or_else(|_| a.deriver.root_key().clone());
            (
                a.summary.chain.clone(),
                a.summary.account_index,
                a.deriver.root_key().clone(),
                a.summary.identity_key.clone(),
                master_key,
                a.vault.record.identity_key.clone(),
            )
        })
    };
    let Some((chain, acct_idx, root_k, ik, master_k, master_ik)) = meta_ctx else {
        return Err("Wallet is locked.".into());
    };
    let _profile_guard = services.begin_sync_scope(false, false, true, false, false);
    let (acc_res, vault_res) = tokio::join!(
        crate::account_metadata::sync_account_metadata_with_base(
            &services.durable, &validated_base, &chain, acct_idx, &root_k, &ik,
        ),
        crate::account_metadata::sync_vault_metadata_with_base(
            &services.durable, &validated_base, &chain, &master_k, &master_ik,
        ),
    );
    let pulled = matches!(acc_res, Ok(crate::account_metadata::MetadataSyncOutcome::Synced { pulled: true, .. }))
        || matches!(vault_res, Ok(crate::account_metadata::MetadataSyncOutcome::Synced { pulled: true, .. }));
    if pulled {
        services.invalidate_connected_apps_cache();
        services.notify_snapshot_changed();
    }
    let acc_out = acc_res?;
    let vault_out = vault_res?;
    Ok((acc_out, vault_out))
}

/// Sync identity-keyed Settings backups & imports (`account-meta.json` + `vault-meta.json`)
/// using the HandCash cloud storage endpoint resolved by identity (no saved URL required).
pub async fn sync_identity_metadata_now(
    services: &AppServices,
) -> Result<(
    crate::account_metadata::MetadataSyncOutcome,
    crate::account_metadata::MetadataSyncOutcome,
), String> {
    let Some(base) = resolved_identity_metadata_base_url(services) else {
        return Err("Network access is disabled.".into());
    };
    sync_identity_metadata_with_base(services, &base).await
}

/// Canonical BRC-39 object URL (`src/wallet/historyBackupPrefs.ts:historyBackupObjectUrl`).
pub fn history_backup_object_url(base_url: &str, identity_key: &str) -> String {
    format!(
        "{}/v1/wallets/{}/wallet.brc39",
        base_url.trim_end_matches('/'),
        identity_key.trim()
    )
}

/// Reject plaintext JSON or truncated/non-WDAT payloads before BRC-39 restore (`HC-S07-01`, `HC-S41-05`).
pub fn require_brc39_ciphertext_bytes(bytes: &[u8]) -> Result<(), String> {
    if bytes.is_empty() {
        return Err("Backup payload is empty.".into());
    }
    let min_len = handcash_primitives::brc39::HEADER_LENGTH
        + handcash_primitives::brc39::TAG_LENGTH
        + 2;
    if bytes.len() < min_len || bytes[0..4] != handcash_primitives::brc39::MAGIC {
        return Err("Refused unauthenticated backup payload: valid encrypted BRC-39 (WDAT) file required.".into());
    }
    Ok(())
}

pub(crate) fn url_path_and_query(url: &str) -> std::borrow::Cow<'_, str> {
    if let Some(rest) = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")) {
        if let Some(pos) = rest.find('/') {
            let path_q = &rest[pos..];
            // `https://handcash.io/services/*` proxies to BRC-CLOUD after stripping `/services`,
            // so BRC-CLOUD verifies `HandCash-request-v1` against the upstream path without it.
            if url.starts_with("https://") && rest[..pos].eq_ignore_ascii_case("handcash.io") {
                if path_q == "/services" {
                    return std::borrow::Cow::Borrowed("/");
                }
                if path_q.starts_with("/services/") {
                    return std::borrow::Cow::Borrowed(&path_q["/services".len()..]);
                }
                if let Some(q) = path_q.strip_prefix("/services?") {
                    return std::borrow::Cow::Owned(format!("/?{q}"));
                }
            }
            return std::borrow::Cow::Borrowed(path_q);
        }
    }
    std::borrow::Cow::Borrowed("/")
}

fn url_authority_host(url: &str) -> Result<String, String> {
    let parsed = reqwest::Url::parse(url)
        .map_err(|_| "Invalid request URL for HandCash-request-v1 signing".to_string())?;
    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| "Missing host in HandCash-request-v1 URL".to_string())?
        .to_ascii_lowercase();
    Ok(match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host,
    })
}

/// Build the canonical `HandCash-request-v1` signing preimage matching
/// `src/wallet/identityRequestAuth.ts` and `BRC-CLOUD/src/identityRequestAuth.js`.
/// Emits the canonical 8-header `BOUND_HEADERS` list when `spendable_sats` and
/// `action_count` are empty, and `LEGACY_BOUND_HEADERS` (10 headers) otherwise.
#[allow(clippy::too_many_arguments)]
pub fn build_identity_request_preimage(
    scope: &str,
    method: &str,
    url: &str,
    content_type: &str,
    body_bytes: &[u8],
    timestamp_ms: i64,
    nonce: &str,
    exported_at: &str,
    spendable_sats: &str,
    action_count: &str,
    if_match: &str,
) -> Result<String, String> {
    // Validate that the request URL carries a non-empty host authority.
    let _ = url_authority_host(url)?;
    let body_hash = encode_hex(&sha256(body_bytes));
    let path_q = url_path_and_query(url);
    let bound = if spendable_sats.is_empty() && action_count.is_empty() {
        json!([
            ["content-type", content_type],
            ["content-disposition", ""],
            ["x-handcash-recipient", ""],
            ["x-brc33-recipient", ""],
            ["x-handcash-filename", ""],
            ["x-brc33-filename", ""],
            ["x-handcash-exported-at", exported_at],
            ["if-match", if_match],
        ])
    } else {
        json!([
            ["content-type", content_type],
            ["content-disposition", ""],
            ["x-handcash-recipient", ""],
            ["x-brc33-recipient", ""],
            ["x-handcash-filename", ""],
            ["x-brc33-filename", ""],
            ["x-handcash-exported-at", exported_at],
            ["x-handcash-spendable-sats", spendable_sats],
            ["x-handcash-action-count", action_count],
            ["if-match", if_match],
        ])
    };
    Ok(json!([
        "HandCash-request-v1",
        scope,
        method.to_ascii_uppercase(),
        path_q,
        timestamp_ms,
        nonce,
        body_hash,
        bound,
    ])
    .to_string())
}

/// Verify a `HandCash-request-v1` signature against a specific target URL/host (`HC-S41-01`).
#[allow(clippy::too_many_arguments)]
pub fn verify_identity_request_signature(
    identity_key_hex: &str,
    scope: &str,
    method: &str,
    url: &str,
    content_type: &str,
    body_bytes: &[u8],
    timestamp_ms: i64,
    nonce: &str,
    exported_at: &str,
    spendable_sats: &str,
    action_count: &str,
    if_match: &str,
    signature_hex: &str,
) -> bool {
    let Ok(preimage) = build_identity_request_preimage(
        scope,
        method,
        url,
        content_type,
        body_bytes,
        timestamp_ms,
        nonce,
        exported_at,
        spendable_sats,
        action_count,
        if_match,
    ) else {
        return false;
    };
    verify_compact_or_der_sig(identity_key_hex, preimage.as_bytes(), signature_hex)
}

/// Build `HandCash-request-v1` signed request headers matching `src/wallet/identityRequestAuth.ts`.
pub fn signed_identity_request_headers(
    root: &SecretKeyBytes,
    scope: &str,
    method: &str,
    url: &str,
    content_type: &str,
    body_bytes: &[u8],
    timestamp_ms: i64,
    exported_at: &str,
    spendable_sats: &str,
    action_count: &str,
) -> Result<Vec<(&'static str, String)>, String> {
    signed_identity_request_headers_with_if_match(
        root,
        scope,
        method,
        url,
        content_type,
        body_bytes,
        timestamp_ms,
        exported_at,
        spendable_sats,
        action_count,
        "",
    )
}

/// Build `HandCash-request-v1` signed request headers binding `If-Match` (used by `holder.json` PUTs).
#[allow(clippy::too_many_arguments)]
pub fn signed_identity_request_headers_with_if_match(
    root: &SecretKeyBytes,
    scope: &str,
    method: &str,
    url: &str,
    content_type: &str,
    body_bytes: &[u8],
    timestamp_ms: i64,
    exported_at: &str,
    spendable_sats: &str,
    action_count: &str,
    if_match: &str,
) -> Result<Vec<(&'static str, String)>, String> {
    let ik = root.public_key_hex().map_err(|e| e.to_string())?.to_ascii_lowercase();
    let nonce = encode_hex(&SecretKeyBytes::random().as_bytes()[..16]);
    let text = build_identity_request_preimage(
        scope,
        method,
        url,
        content_type,
        body_bytes,
        timestamp_ms,
        &nonce,
        exported_at,
        spendable_sats,
        action_count,
        if_match,
    )?;
    let sig = sign_ecdsa_compact(root, text.as_bytes()).map_err(|e| e.to_string())?;
    Ok(vec![
        ("X-HandCash-Identity", ik),
        ("X-HandCash-Timestamp", timestamp_ms.to_string()),
        ("X-HandCash-Nonce", nonce),
        ("X-HandCash-Request-Signature", encode_hex(&sig)),
    ])
}

pub async fn upload_brc39_cloud(
    services: &AppServices,
    ciphertext_bytes: &[u8],
    held_here: bool,
    force_manual: bool,
) -> Result<String, String> {
    if services.is_network_disabled() {
        return Err("Network access is disabled.".into());
    }
    let Some(base) = resolved_history_base_url(services) else {
        return Err("Cloud history backup is disabled (file-only mode). Set a backup URL first.".into());
    };
    upload_brc39_cloud_with_base(services, &base, ciphertext_bytes, held_here, force_manual).await
}

const HISTORY_BACKUP_META_PREFIX: &str = "handcash.history-backup.meta.v1.";

/// Maximum payload size safely sent through the `https://handcash.io/services` proxy.
/// Vercel Serverless Functions enforce a hard 4.5 MB request/response ceiling (HTTP 413),
/// whereas the direct Cloudflare Worker (`PUBLIC_BRC_CLOUD_ORIGIN`) accepts up to 96 MB
/// against the exact same R2 bucket and `HandCash-request-v1` auth.
const VERCEL_PROXY_SAFE_UPLOAD_BYTES: usize = 3_500_000;

/// Return ordered direct Cloudflare `brc-cloud` fallback origins when `validated_base`
/// is the canonical `https://handcash.io/services` proxy. Prefers any non-proxy HTTPS
/// `fallback_urls` advertised by the root-signed service directory before falling back
/// to `PUBLIC_BRC_CLOUD_ORIGIN`. Custom user backup hosts always return empty.
fn direct_brc_cloud_fallback_bases(services: &AppServices, validated_base: &str) -> Vec<String> {
    let norm = validated_base.trim().trim_end_matches('/');
    if !norm.eq_ignore_ascii_case(handcash_primitives::HANDCASH_SERVICES_PROXY_URL) {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    if let Some(dir) = crate::service_directory::load_cached_service_directory(services) {
        for candidate in std::iter::once(dir.services.history_backup.base_url.as_str())
            .chain(dir.services.history_backup.fallback_urls.iter().map(String::as_str))
        {
            let Ok(valid) = validate_history_backup_url(candidate) else {
                continue;
            };
            if valid.eq_ignore_ascii_case(norm)
                || valid.eq_ignore_ascii_case(crate::health::PUBLIC_BRC_CLOUD_ORIGIN)
            {
                continue;
            }
            if !out.iter().any(|existing| existing.eq_ignore_ascii_case(&valid)) {
                out.push(valid);
            }
        }
    }
    out.push(crate::health::PUBLIC_BRC_CLOUD_ORIGIN.to_string());
    out
}

fn canonical_history_host_label(canonical_base: &str) -> String {
    let trimmed = canonical_base.trim().trim_end_matches('/');
    if let Ok(parsed) = reqwest::Url::parse(trimmed) {
        if let Some(host) = parsed.host_str() {
            let path = parsed.path().trim_end_matches('/');
            if path.is_empty() || path == "/" {
                return host.to_string();
            }
            return format!("{host}{path}");
        }
    }
    "backup host".to_string()
}

/// Format a `reqwest::Error` for history-backup logs and UI without leaking internal
/// fallback origins (such as raw `workers.dev` URLs) or full wallet identity keys,
/// while surfacing the real transport cause (`timeout`, `connect`, or leaf IO error).
fn format_history_transport_error(action: &str, canonical_base: &str, err: &reqwest::Error) -> String {
    let kind = if err.is_timeout() {
        "timeout"
    } else if err.is_connect() {
        "connection error"
    } else if err.is_body() {
        "body transfer error"
    } else if err.is_request() {
        "request error"
    } else {
        "network error"
    };
    let mut leaf: Option<String> = None;
    let mut cur: Option<&(dyn std::error::Error + 'static)> = std::error::Error::source(err);
    while let Some(src) = cur {
        let msg = src.to_string();
        if !msg.trim().is_empty() {
            leaf = Some(msg);
        }
        cur = src.source();
    }
    let host = canonical_history_host_label(canonical_base);
    match leaf {
        Some(detail) if !detail.contains("workers.dev") && !detail.contains("/v1/wallets/") => {
            format!("{action} ({kind} via {host}): {detail}")
        }
        _ => format!("{action} ({kind} via {host})"),
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HistoryBackupMeta {
    pub(crate) last_uploaded_at: i64,
    pub(crate) high_water_spendable_sats: Option<u64>,
    pub(crate) high_water_action_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) retry_after_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) consecutive_413_count: Option<u32>,
}

const HISTORY_BACKUP_413_BASE_BACKOFF_MS: i64 = 15 * 60 * 1000;
const HISTORY_BACKUP_413_MAX_BACKOFF_MS: i64 = 6 * 3600 * 1000;

pub(crate) fn is_http_413_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("http 413") || lower.contains("payload too large")
}

pub(crate) fn compute_http_413_backoff_ms(consecutive_413_count: u32) -> i64 {
    let backoff = handcash_net::ExponentialBackoff::new(
        Duration::from_millis(HISTORY_BACKUP_413_BASE_BACKOFF_MS as u64),
        Duration::from_millis(HISTORY_BACKUP_413_MAX_BACKOFF_MS as u64),
        5,
    );
    backoff
        .delay_for_attempt(consecutive_413_count.saturating_sub(1))
        .as_millis()
        .min(i64::MAX as u128) as i64
}

pub(crate) fn history_backup_413_backoff_active(meta: &HistoryBackupMeta, now_ms: i64) -> bool {
    meta.retry_after_ms.is_some_and(|until| now_ms < until)
}

fn history_backup_meta_key(chain: &str, identity_key: &str) -> String {
    format!(
        "{HISTORY_BACKUP_META_PREFIX}{}.{}",
        chain.trim().to_ascii_lowercase(),
        identity_key.trim().to_ascii_lowercase()
    )
}

pub(crate) fn read_history_backup_meta(
    services: &AppServices,
    chain: &str,
    identity_key: &str,
) -> HistoryBackupMeta {
    let key = history_backup_meta_key(chain, identity_key);
    services
        .durable
        .get(&key)
        .and_then(|raw| serde_json::from_str::<HistoryBackupMeta>(&raw).ok())
        .unwrap_or_default()
}

fn record_history_backup_upload(
    services: &AppServices,
    chain: &str,
    identity_key: &str,
    exported_at: i64,
    spendable_sats: u64,
    action_count: u64,
) -> Result<(), String> {
    let key = history_backup_meta_key(chain, identity_key);
    services
        .durable
        .update_json::<HistoryBackupMeta, _, _>(&key, HistoryBackupMeta::default, |meta| {
            meta.last_uploaded_at = exported_at.max(meta.last_uploaded_at);
            meta.last_error = None;
            meta.retry_after_ms = None;
            meta.consecutive_413_count = None;
            let raise_hw = match (meta.high_water_spendable_sats, meta.high_water_action_count) {
                (None, _) => true,
                (Some(prev_sats), Some(prev_act)) => {
                    spendable_sats >= prev_sats || action_count > prev_act
                }
                (Some(prev_sats), None) => spendable_sats >= prev_sats,
            };
            if raise_hw {
                meta.high_water_spendable_sats = Some(spendable_sats);
                meta.high_water_action_count = Some(action_count);
            }
            Ok(())
        })
}

pub(crate) fn record_history_backup_error(
    services: &AppServices,
    chain: &str,
    identity_key: &str,
    error: &str,
) {
    let trimmed = error.trim();
    let msg = if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.chars().take(240).collect::<String>())
    };
    let key = history_backup_meta_key(chain, identity_key);
    let _ = services
        .durable
        .update_json::<HistoryBackupMeta, _, _>(&key, HistoryBackupMeta::default, |meta| {
            meta.last_error = msg.clone();
            Ok(())
        });
}

pub(crate) fn record_history_backup_413_backoff(
    services: &AppServices,
    chain: &str,
    identity_key: &str,
    now_ms: i64,
) -> (u32, i64) {
    let key = history_backup_meta_key(chain, identity_key);
    let mut out = (1u32, HISTORY_BACKUP_413_BASE_BACKOFF_MS);
    let _ = services
        .durable
        .update_json::<HistoryBackupMeta, _, _>(&key, HistoryBackupMeta::default, |meta| {
            let next_count = meta.consecutive_413_count.unwrap_or(0).saturating_add(1);
            let backoff_ms = compute_http_413_backoff_ms(next_count);
            meta.consecutive_413_count = Some(next_count);
            meta.retry_after_ms = Some(now_ms.saturating_add(backoff_ms));
            out = (next_count, backoff_ms);
            Ok(())
        });
    out
}

pub async fn upload_brc39_cloud_with_base(
    services: &AppServices,
    base: &str,
    ciphertext_bytes: &[u8],
    held_here: bool,
    force_manual: bool,
) -> Result<String, String> {
    if services.is_network_disabled() {
        return Err("Network access is disabled.".into());
    }
    let (root, identity_key, account_id, generation, master_ik, account_index, chain) = {
        let guard = services.session.lock().unwrap_or_else(|e| e.into_inner());
        let active = guard.as_ref().ok_or("Wallet is locked.")?;
        (
            active.deriver.root_key().clone(),
            active.summary.identity_key.clone(),
            active.summary.account_id.clone(),
            active.summary.generation,
            active.vault.record.identity_key.clone(),
            active.summary.account_index,
            active.summary.chain.clone(),
        )
    };
    upload_brc39_cloud_for_account_with_base(
        services,
        base,
        &root,
        &identity_key,
        &account_id,
        generation,
        &master_ik,
        account_index,
        &chain,
        ciphertext_bytes,
        held_here,
        force_manual,
    )
    .await
}

/// Upload a BRC-39 backup explicitly bound to `(root, identity_key, account_id, generation, account_index)`
/// so release flushes never accidentally read or upload whichever account is currently active (`HC-S19-02`).
#[allow(clippy::too_many_arguments)]
async fn upload_brc39_cloud_for_account_with_base(
    services: &AppServices,
    base: &str,
    root: &SecretKeyBytes,
    identity_key: &str,
    account_id: &str,
    generation: u64,
    master_ik: &str,
    account_index: u32,
    chain: &str,
    ciphertext_bytes: &[u8],
    held_here: bool,
    force_manual: bool,
) -> Result<String, String> {
    if services.is_network_disabled() {
        return Err("Network access is disabled.".into());
    }
    let validated_base = validate_history_backup_url(base)?;
    // Never allow ANY displaced or released holder (`Elsewhere { device_id: Some(_) | None }`)
    // to overwrite the new holder's backup (`HC-S19-01`). Fail closed before any network probe.
    let actually_held = match read_local_holding(services, master_ik, account_index) {
        LocalHolding::Elsewhere { .. } => false,
        LocalHolding::Here { .. } => held_here,
    };
    if !actually_held {
        return Err("Refused BRC-39 upload: this account is held on another device.".into());
    }
    let bal = services
        .engine
        .read_balance(account_id, generation)
        .await
        .map_err(|e| e.to_string())?;
    let act = services
        .engine
        .read_activity_page(account_id, generation, None, 1)
        .await
        .map_err(|e| e.to_string())?;
    // Handle 0-sat token/item accounts: any active output in any basket (including 0-sat BNT
    // or 1-sat collectable outputs) means local state is NOT empty.
    let has_any_outputs = bal.displayed_sats > 0
        || bal.spendable_utxo_count > 0
        || bal.item_count > 0
        || services
            .engine
            .has_active_outputs(account_id, generation)
            .unwrap_or(false);
    let local_outputs = if has_any_outputs { 1 } else { 0 };
    let meta = read_history_backup_meta(services, chain, identity_key);
    let direct_fallbacks = direct_brc_cloud_fallback_bases(services, &validated_base);
    let head_client = shared_http_client()?;
    // Signed HEAD probe for empty-local, thin-overwrite, and conditional If-Match ETag guard.
    let mut head_url = history_backup_object_url(&validated_base, identity_key);
    let mut head_res = {
        let head_headers = signed_identity_request_headers(root, "history", "HEAD", &head_url, "", &[], now_ms(), "", "", "")?;
        let mut head_req = head_client.head(&head_url).timeout(Duration::from_secs(20));
        for (k, v) in head_headers {
            head_req = head_req.header(k, v);
        }
        head_req.send().await
    };
    for direct_base in &direct_fallbacks {
        let should_retry_head = match &head_res {
            Err(_) => true,
            Ok(r) => r.status().as_u16() >= 500,
        };
        if !should_retry_head {
            break;
        }
        head_url = history_backup_object_url(direct_base, identity_key);
        let head_headers = signed_identity_request_headers(root, "history", "HEAD", &head_url, "", &[], now_ms(), "", "", "")?;
        let mut head_req = head_client.head(&head_url);
        for (k, v) in head_headers {
            head_req = head_req.header(k, v);
        }
        if let Ok(r) = head_req.send().await {
            head_res = Ok(r);
        }
    }
    let _ = head_url;
    let (remote_non_empty, remote_etag, remote_bytes, remote_sats, remote_actions) = match head_res {
        Ok(r) if r.status().as_u16() == 404 => (false, None, None, None, None),
        Ok(r) if r.status().is_success() => {
            let etag = r
                .headers()
                .get("etag")
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let bytes = r
                .headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.trim().parse::<usize>().ok());
            let sats = r
                .headers()
                .get("x-handcash-spendable-sats")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.trim().parse::<u64>().ok());
            let actions = r
                .headers()
                .get("x-handcash-action-count")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.trim().parse::<u64>().ok());
            (true, etag, bytes, sats, actions)
        }
        Ok(r) => {
            if !force_manual {
                return Err(format!(
                    "Refused BRC-39 upload: remote metadata probe failed (HTTP {}).",
                    r.status().as_u16()
                ));
            }
            (false, None, None, None, None)
        }
        Err(e) => {
            if !force_manual {
                let detail = format_history_transport_error(
                    "remote metadata is unavailable",
                    &validated_base,
                    &e,
                );
                return Err(format!("Refused BRC-39 upload: {detail}."));
            }
            (false, None, None, None, None)
        }
    };
    match check_history_upload_guard(local_outputs, act.total as usize, remote_non_empty, actually_held, force_manual) {
        EmptyGuardDecision::RefuseDisplacedHolder => {
            return Err("Refused BRC-39 upload: this account is held on another device.".into());
        }
        EmptyGuardDecision::RefuseEmptyOverwrite => {
            return Err("Refused BRC-39 upload: local history is empty while cloud backup exists.".into());
        }
        EmptyGuardDecision::Allow => {}
    }
    if !force_manual && remote_non_empty && remote_etag.is_none() {
        return Err("Refused BRC-39 upload: backup host sent no ETag for conditional If-Match.".into());
    }
    let push_gate = handcash_storage::history_guards::decide_history_push(
        handcash_storage::history_guards::HistoryPushArgs {
            remote_exists: remote_non_empty,
            remote_bytes,
            local_looks_empty: local_outputs == 0 && act.total == 0,
            local_spendable_sats: bal.displayed_sats,
            local_action_count: act.total,
            remote_spendable_sats: remote_sats,
            remote_action_count: remote_actions,
            high_water_spendable_sats: meta.high_water_spendable_sats,
            high_water_action_count: meta.high_water_action_count,
            force: force_manual,
        },
    );
    if push_gate.refuse_push {
        return Err(push_gate
            .reason
            .unwrap_or_else(|| "Refused thin BRC-39 overwrite.".into()));
    }
    let put_client = shared_http_client()?;
    let sats_str = bal.displayed_sats.to_string();
    let act_str = act.total.to_string();
    let if_match_val = remote_etag.as_deref().unwrap_or("");
    // Bypass Vercel's 4.5 MB proxy payload limit directly to Cloudflare `brc-cloud` when
    // uploading large HandCash-hosted backups (> 3.5 MB).
    let mut put_bases: Vec<&str> = Vec::new();
    if ciphertext_bytes.len() > VERCEL_PROXY_SAFE_UPLOAD_BYTES && !direct_fallbacks.is_empty() {
        for fb in &direct_fallbacks {
            put_bases.push(fb.as_str());
        }
    } else {
        put_bases.push(validated_base.as_str());
        for fb in &direct_fallbacks {
            put_bases.push(fb.as_str());
        }
    }
    let mut ts = now_ms();
    let mut resp_opt: Option<reqwest::Response> = None;
    let mut last_send_err: Option<String> = None;
    const MAX_ATTEMPTS_PER_BASE: usize = 2;
    let retry_delay = if cfg!(test) {
        Duration::from_millis(50)
    } else {
        Duration::from_millis(1_500)
    };
    'bases: for (base_idx, put_base) in put_bases.iter().enumerate() {
        let has_next_base = base_idx + 1 < put_bases.len();
        for attempt in 0..MAX_ATTEMPTS_PER_BASE {
            let has_retry = attempt + 1 < MAX_ATTEMPTS_PER_BASE;
            ts = now_ms();
            let exported_at = ts.to_string();
            let put_url = history_backup_object_url(put_base, identity_key);
            let headers = signed_identity_request_headers_with_if_match(
                root,
                "history",
                "PUT",
                &put_url,
                BRC39_MEDIA,
                ciphertext_bytes,
                ts,
                &exported_at,
                &sats_str,
                &act_str,
                if_match_val,
            )?;
            let mut req = put_client
                .put(&put_url)
                .timeout(Duration::from_secs(120))
                .header("Content-Type", BRC39_MEDIA)
                .header("X-HandCash-Exported-At", &exported_at)
                .header("X-HandCash-Spendable-Sats", &sats_str)
                .header("X-HandCash-Action-Count", &act_str)
                .body(ciphertext_bytes.to_vec());
            if !if_match_val.is_empty() {
                req = req.header("If-Match", if_match_val);
            }
            for (k, v) in headers {
                req = req.header(k, v);
            }
            match req.send().await {
                Ok(r) => {
                    let st = r.status().as_u16();
                    if st == 413 && has_next_base {
                        break;
                    }
                    if st >= 500 {
                        if has_retry {
                            tokio::time::sleep(retry_delay).await;
                            continue;
                        }
                        if has_next_base {
                            break;
                        }
                    }
                    resp_opt = Some(r);
                    break 'bases;
                }
                Err(e) => {
                    last_send_err = Some(format_history_transport_error(
                        "Cloud backup upload failed",
                        &validated_base,
                        &e,
                    ));
                    if has_retry {
                        tokio::time::sleep(retry_delay).await;
                        continue;
                    }
                    if has_next_base {
                        break;
                    }
                }
            }
        }
    }
    let resp = match resp_opt {
        Some(r) => r,
        None => return Err(last_send_err.unwrap_or_else(|| "Cloud backup upload failed.".into())),
    };
    if let Some(dir_hdr) = resp
        .headers()
        .get("x-handcash-service-directory")
        .and_then(|v| v.to_str().ok())
    {
        let _ = crate::service_directory::try_ingest_service_directory_header(services, dir_hdr);
    }
    let status = resp.status().as_u16();
    if status == 412 {
        return Err("Cloud backup upload rejected (HTTP 412 Precondition Failed: ETag changed).".into());
    }
    if status == 413 {
        let mb = ciphertext_bytes.len() as f64 / (1024.0 * 1024.0);
        return Err(format!(
            "Cloud backup upload rejected (HTTP 413 Payload Too Large: {mb:.1} MB)."
        ));
    }
    if !resp.status().is_success() {
        return Err(format!("Cloud backup server returned HTTP {status}"));
    }
    record_history_backup_upload(services, chain, identity_key, ts, bal.displayed_sats, act.total)?;
    // Also replicate account-meta.json and vault-meta.json alongside wallet.brc39 so Settings
    // backup config, saved imports, accepted coins, and accounts travel with cloud backups.
    let meta_ctx = {
        let guard = services.session.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().map(|a| {
            let master_key = a
                .vault
                .master
                .account_private_key(0)
                .unwrap_or_else(|_| a.deriver.root_key().clone());
            (
                a.summary.account_index,
                master_key,
                a.vault.record.identity_key.clone(),
            )
        })
    };
    if let Some((acct_idx, master_k, master_ik)) = meta_ctx {
        let _ = crate::account_metadata::sync_account_metadata_with_base(
            &services.durable, &validated_base, chain, acct_idx, root, identity_key,
        )
        .await;
        let _ = crate::account_metadata::sync_vault_metadata_with_base(
            &services.durable, &validated_base, chain, &master_k, &master_ik,
        )
        .await;
    }
    Ok(format!("Uploaded {} bytes to cloud backup", ciphertext_bytes.len()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloudBackupDownload {
    pub bytes: Vec<u8>,
    pub etag: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CloudDownloadError {
    NetworkDisabled,
    FileOnlyMode,
    NotFound { status: u16, message: String },
    Http { status: u16, message: String },
    Transport { message: String },
}

impl CloudDownloadError {
    pub fn message(&self) -> &str {
        match self {
            Self::NetworkDisabled => "Network access is disabled.",
            Self::FileOnlyMode => "Cloud history backup is disabled (file-only mode).",
            Self::NotFound { message, .. }
            | Self::Http { message, .. }
            | Self::Transport { message } => message.as_str(),
        }
    }

    pub fn error_kind(&self) -> String {
        match self {
            Self::NetworkDisabled => "network_disabled".into(),
            Self::FileOnlyMode => "file_only".into(),
            Self::NotFound { .. } => "http_404".into(),
            Self::Http { status, .. } => format!("http_{status}"),
            Self::Transport { .. } => "transport".into(),
        }
    }
}

async fn download_brc39_cloud_for_key_typed(
    services: &AppServices,
    root: &SecretKeyBytes,
) -> Result<CloudBackupDownload, CloudDownloadError> {
    if services.is_network_disabled() {
        return Err(CloudDownloadError::NetworkDisabled);
    }
    let identity_key = root
        .public_key_hex()
        .map_err(|e| CloudDownloadError::Transport {
            message: e.to_string(),
        })?
        .to_ascii_lowercase();
    let Some(base) = resolved_history_base_url(services) else {
        return Err(CloudDownloadError::FileOnlyMode);
    };
    let direct_fallbacks = direct_brc_cloud_fallback_bases(services, &base);
    let mut get_bases: Vec<&str> = vec![base.as_str()];
    for direct_base in &direct_fallbacks {
        get_bases.push(direct_base.as_str());
    }
    let client = shared_http_client().map_err(|e| CloudDownloadError::Transport { message: e })?;
    let mut resp_opt: Option<reqwest::Response> = None;
    let mut last_err: Option<String> = None;
    for (idx, get_base) in get_bases.iter().enumerate() {
        let url = history_backup_object_url(get_base, &identity_key);
        let headers = signed_identity_request_headers(
            root,
            "history",
            "GET",
            &url,
            "",
            &[],
            now_ms(),
            "",
            "",
            "",
        )
        .map_err(|e| CloudDownloadError::Transport { message: e })?;
        let mut req = client
            .get(&url)
            .timeout(Duration::from_secs(180))
            .header("Accept", format!("{BRC39_MEDIA}, application/octet-stream, */*"));
        for (k, v) in headers {
            req = req.header(k, v);
        }
        let has_fallback = idx + 1 < get_bases.len();
        match req.send().await {
            Ok(r) => {
                let st = r.status().as_u16();
                if has_fallback && (st == 413 || st >= 500) {
                    continue;
                }
                resp_opt = Some(r);
                break;
            }
            Err(e) => {
                last_err = Some(format_history_transport_error(
                    "Cloud backup download failed",
                    &base,
                    &e,
                ));
                if has_fallback {
                    continue;
                }
            }
        }
    }
    let resp = match resp_opt {
        Some(r) => r,
        None => {
            return Err(CloudDownloadError::Transport {
                message: last_err.unwrap_or_else(|| "Cloud backup download failed.".into()),
            });
        }
    };
    if let Some(dir_hdr) = resp
        .headers()
        .get("x-handcash-service-directory")
        .and_then(|v| v.to_str().ok())
    {
        let _ = crate::service_directory::try_ingest_service_directory_header(services, dir_hdr);
    }
    let status = resp.status();
    if !status.is_success() {
        let code = status.as_u16();
        let message = format!("No cloud backup available (HTTP {code}).");
        if code == 404 {
            return Err(CloudDownloadError::NotFound {
                status: code,
                message,
            });
        }
        return Err(CloudDownloadError::Http {
            status: code,
            message,
        });
    }
    let etag = resp
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let bytes = resp
        .bytes()
        .await
        .map(|b| b.to_vec())
        .map_err(|e| CloudDownloadError::Transport {
            message: e.to_string(),
        })?;
    Ok(CloudBackupDownload { bytes, etag })
}

/// Download a BRC-39 cloud backup for a specific account key (read-only; never activates an engine).
pub async fn download_brc39_cloud_for_key(
    services: &AppServices,
    root: &SecretKeyBytes,
) -> Result<Vec<u8>, String> {
    download_brc39_cloud_for_key_typed(services, root)
        .await
        .map(|d| d.bytes)
        .map_err(|e| e.message().to_string())
}

async fn download_brc39_cloud_typed(
    services: &AppServices,
) -> Result<CloudBackupDownload, CloudDownloadError> {
    let root = {
        let guard = services.session.lock().unwrap_or_else(|e| e.into_inner());
        let active = guard.as_ref().ok_or_else(|| CloudDownloadError::Transport {
            message: "Wallet is locked.".into(),
        })?;
        active.deriver.root_key().clone()
    };
    download_brc39_cloud_for_key_typed(services, &root).await
}

pub async fn download_brc39_cloud(services: &AppServices) -> Result<Vec<u8>, String> {
    download_brc39_cloud_typed(services)
        .await
        .map(|d| d.bytes)
        .map_err(|e| e.message().to_string())
}

/// Merge the remote BRC-39 history backup for an account that just moved onto this device
/// before anything spends it (`src/wallet/spendArrival.ts:mergeArrivedForSpend`).
/// Fails closed when the backup host is unreachable or merge fails; succeeds when HTTP 404
/// confirms no remote backup exists.
pub async fn merge_arrived_for_spend(services: &AppServices) -> Result<String, String> {
    if services.is_network_disabled() {
        return Err("Network access is disabled; cannot load remote history.".into());
    }
    let Some(base) = resolved_history_base_url(services) else {
        return Err("Cloud history backup is disabled (file-only mode); cannot load remote history.".into());
    };
    merge_arrived_for_spend_with_base(services, &base).await
}

pub async fn merge_arrived_for_spend_with_base(
    services: &AppServices,
    base: &str,
) -> Result<String, String> {
    if services.is_network_disabled() {
        return Err("Network access is disabled; cannot load remote history.".into());
    }
    let (root, identity_key, account_id, account_index, chain, master_ik, master_root) = {
        let guard = services.session.lock().unwrap_or_else(|e| e.into_inner());
        let active = guard.as_ref().ok_or("Wallet is locked.")?;
        let master_key = active
            .vault
            .master
            .account_private_key(0)
            .unwrap_or_else(|_| active.deriver.root_key().clone());
        (
            active.deriver.root_key().clone(),
            active.summary.identity_key.clone(),
            active.summary.account_id.clone(),
            active.summary.account_index,
            active.summary.chain.clone(),
            active.vault.record.identity_key.clone(),
            master_key,
        )
    };
    let validated_base = validate_history_backup_url(base)?;
    let direct_fallbacks = direct_brc_cloud_fallback_bases(services, &validated_base);
    let mut get_bases: Vec<&str> = vec![validated_base.as_str()];
    for direct_base in &direct_fallbacks {
        get_bases.push(direct_base.as_str());
    }
    let client = shared_http_client()?;
    let mut resp_opt: Option<reqwest::Response> = None;
    let mut last_err: Option<String> = None;
    for (idx, get_base) in get_bases.iter().enumerate() {
        let url = history_backup_object_url(get_base, &identity_key);
        let headers = signed_identity_request_headers(&root, "history", "GET", &url, "", &[], now_ms(), "", "", "")?;
        let mut req = client
            .get(&url)
            .timeout(Duration::from_secs(180))
            .header("Accept", format!("{BRC39_MEDIA}, application/octet-stream, */*"));
        for (k, v) in headers {
            req = req.header(k, v);
        }
        let has_fallback = idx + 1 < get_bases.len();
        match req.send().await {
            Ok(r) => {
                let st = r.status().as_u16();
                if has_fallback && (st == 413 || st >= 500) {
                    continue;
                }
                resp_opt = Some(r);
                break;
            }
            Err(e) => {
                let detail = format_history_transport_error(
                    "This wallet moved here but its history could not be loaded",
                    &validated_base,
                    &e,
                );
                last_err = Some(format!("{detail}, so it was not spent. Check the connection and try again."));
                if has_fallback {
                    continue;
                }
            }
        }
    }
    let resp = match resp_opt {
        Some(r) => r,
        None => return Err(last_err.unwrap_or_else(|| "This wallet moved here but its history could not be loaded, so it was not spent. Check the connection and try again.".into())),
    };
    let status = resp.status().as_u16();
    if status == 404 {
        let _ = crate::account_metadata::sync_account_metadata_with_base(
            &services.durable, &validated_base, &chain, account_index, &root, &identity_key,
        ).await;
        let _ = crate::account_metadata::sync_vault_metadata_with_base(
            &services.durable, &validated_base, &chain, &master_root, &master_ik,
        ).await;
        // Even with no prior BRC-39 backup, drain the newly held account's BRC-29 inbox
        // and ingest on-chain / same-vault UTXOs (1:1 with TS spendArrival -> recomposeWallet).
        let _ = crate::messagebox::poll_active_account_brc29_inbox(services).await;
        let _ = services.sync_now_async().await;
        services.notify_snapshot_changed();
        return Ok("No remote backup for arrived account".into());
    }
    if !resp.status().is_success() {
        return Err(format!(
            "This wallet moved here but its history could not be loaded (HTTP {status}), so it was not spent. Check the connection and try again."
        ));
    }
    let bytes = resp.bytes().await.map(|b| b.to_vec()).map_err(|e| {
        format!("This wallet moved here but its history download failed ({e}), so it was not spent.")
    })?;
    require_brc39_ciphertext_bytes(&bytes).map_err(|e| {
        format!("This wallet moved here but its history failed authentication ({e}), so it was not spent.")
    })?;
    let msg = services
        .restore_brc39_backup_bytes_async(&bytes, None)
        .await
        .map_err(|e| {
            format!("This wallet moved here but its history could not be merged ({e}), so it was not spent.")
        })?;
    services.set_account_hydration_state(
        &account_id,
        crate::state::AccountHydrationState::CatchingUp,
        None,
        None,
    );
    let _ = crate::account_metadata::sync_account_metadata_with_base(
        &services.durable, &validated_base, &chain, account_index, &root, &identity_key,
    ).await;
    let _ = crate::account_metadata::sync_vault_metadata_with_base(
        &services.durable, &validated_base, &chain, &master_root, &master_ik,
    ).await;
    // After history merge, drain queued BRC-29 inbox notices and ingest chain/same-vault UTXOs
    // that arrived after the previous holder's last BRC-39 upload.
    let _ = crate::messagebox::poll_active_account_brc29_inbox(services).await;
    let _ = services.sync_now_async().await;
    services.mark_account_hydrated(&account_id);
    services.notify_snapshot_changed();
    Ok(format!("Merged arrived history ({msg})"))
}

// ---------------------------------------------------------------------------
// Read-Only Viewed Account Snapshot Overlay (BRC-249 display-only projection)
// ---------------------------------------------------------------------------

const MAX_VIEWED_READONLY_CACHE_ENTRIES: usize = 4;

static VIEWED_READONLY_TICK: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

fn viewed_readonly_cache() -> &'static std::sync::Mutex<HashMap<String, (u64, crate::state::WalletSnapshot)>> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<HashMap<String, (u64, crate::state::WalletSnapshot)>>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

fn viewed_readonly_inflight() -> &'static std::sync::Mutex<HashSet<String>> {
    static INFLIGHT: std::sync::OnceLock<std::sync::Mutex<HashSet<String>>> =
        std::sync::OnceLock::new();
    INFLIGHT.get_or_init(|| std::sync::Mutex::new(HashSet::new()))
}

struct ViewedReadonlyInflightGuard(String);

impl Drop for ViewedReadonlyInflightGuard {
    fn drop(&mut self) {
        if let Ok(mut inflight) = viewed_readonly_inflight().lock() {
            inflight.remove(&self.0);
        }
    }
}

pub fn clear_viewed_readonly_snapshot_cache() {
    if let Ok(mut cache) = viewed_readonly_cache().lock() {
        cache.clear();
    }
    if let Ok(mut inflight) = viewed_readonly_inflight().lock() {
        inflight.clear();
    }
}

pub fn invalidate_viewed_readonly_snapshot_cache(chain: &str, identity_key: &str) {
    let account_id = format!(
        "{}:{}",
        chain.trim().to_ascii_lowercase(),
        identity_key.trim().to_ascii_lowercase()
    );
    if let Ok(mut cache) = viewed_readonly_cache().lock() {
        cache.remove(&account_id);
    }
}

/// Collect every transaction id and output `(txid, vout)` present in a BRC-38 document
/// (both spent and unspent) so read-only chain/notice overlays never double-count or
/// resurrect outputs the holding device already recorded.
pub(crate) fn extract_brc38_seen_txs_and_outpoints(
    json: &str,
) -> (HashSet<String>, HashSet<(String, u32)>) {
    let mut txids = HashSet::new();
    let mut outpoints = HashSet::new();
    let Ok(root) = serde_json::from_str::<serde_json::Value>(json) else {
        return (txids, outpoints);
    };
    let Some(tables) = root.get("tables").and_then(serde_json::Value::as_object) else {
        return (txids, outpoints);
    };
    let mut txid_by_row_id: HashMap<i64, String> = HashMap::new();
    if let Some(rows) = tables.get("transactions").and_then(serde_json::Value::as_array) {
        for row in rows {
            let row_id = row
                .get("transactionId")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(0);
            if let Some(txid) = row
                .get("txid")
                .and_then(serde_json::Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
            {
                txids.insert(txid.clone());
                if row_id > 0 {
                    txid_by_row_id.insert(row_id, txid);
                }
            }
        }
    }
    if let Some(rows) = tables.get("outputs").and_then(serde_json::Value::as_array) {
        for row in rows {
            let tx_row_id = row
                .get("transactionId")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(0);
            let Some(txid) = row
                .get("txid")
                .and_then(serde_json::Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .or_else(|| txid_by_row_id.get(&tx_row_id).cloned())
            else {
                continue;
            };
            let vout = row.get("vout").and_then(serde_json::Value::as_u64).unwrap_or(0) as u32;
            txids.insert(txid.clone());
            outpoints.insert((txid, vout));
        }
    }
    (txids, outpoints)
}

/// Strictly read-only display overlay for a viewed (`elsewhere`) account.
/// Adds confirmed/unspent root P2PKH chain funding (`> 1 sat`) and unspent same-vault
/// outbound BRC-29 notices not yet present in the viewed account's BRC-38 snapshot.
/// Never touches SQLite, never opens a signing engine, and never resurrects spent outputs.
pub(crate) fn apply_viewed_readonly_funds_overlay(
    snap: &mut crate::state::WalletSnapshot,
    known_txids: &mut HashSet<String>,
    known_outpoints: &mut HashSet<(String, u32)>,
    address_utxos: &[handcash_net::AddressUnspentRow],
    unspent_brc29_notices: &[crate::messagebox::StoredPeerBrc29Notice],
) -> u64 {
    let mut added_sats: u64 = 0;
    let mut added_utxos: u64 = 0;
    let mut extra_activity: Vec<handcash_storage::ActivityRow> = Vec::new();

    for utxo in address_utxos {
        if utxo.satoshis <= 1 {
            continue;
        }
        let txid = utxo.txid.trim().to_ascii_lowercase();
        if txid.is_empty() || !known_outpoints.insert((txid.clone(), utxo.vout)) {
            continue;
        }
        added_sats = added_sats.saturating_add(utxo.satoshis);
        added_utxos += 1;
        if known_txids.insert(txid.clone()) {
            extra_activity.push(handcash_storage::ActivityRow {
                activity_id: format!("tx:{txid}"),
                txid: Some(txid),
                kind: "tx".into(),
                direction: "in".into(),
                satoshis: utxo.satoshis as i64,
                status: if utxo.height.unwrap_or(0) > 0 {
                    "mined".into()
                } else {
                    "signed".into()
                },
                title: "Receive BSV".into(),
                counterparty: None,
                app_origin: None,
                // Block height is not a Unix epoch timestamp; store 0 so sorting and
                // `format_activity_when` treat it as missing timestamp rather than 1970.
                sort_ts_ms: 0,
            });
        }
    }

    for notice in unspent_brc29_notices {
        if notice.satoshis == 0 || notice.status == "void" {
            continue;
        }
        let txid = notice.txid.trim().to_ascii_lowercase();
        if txid.is_empty()
            || known_txids.contains(&txid)
            || !known_outpoints.insert((txid.clone(), notice.output_index))
        {
            continue;
        }
        known_txids.insert(txid.clone());
        added_sats = added_sats.saturating_add(notice.satoshis);
        added_utxos += 1;
        let title = if notice.memo.trim().is_empty() {
            "Receive BSV".to_string()
        } else {
            notice.memo.trim().to_string()
        };
        extra_activity.push(handcash_storage::ActivityRow {
            activity_id: format!("tx:{txid}"),
            txid: Some(txid),
            kind: "tx".into(),
            direction: "in".into(),
            satoshis: notice.satoshis as i64,
            status: "mined".into(),
            title,
            counterparty: None,
            app_origin: None,
            sort_ts_ms: notice.created_at_ms,
        });
    }

    if added_sats > 0 {
        snap.balance.spendable_sats = snap.balance.spendable_sats.saturating_add(added_sats);
        snap.balance.displayed_sats = snap.balance.displayed_sats.saturating_add(added_sats);
        snap.balance.spendable_utxo_count =
            snap.balance.spendable_utxo_count.saturating_add(added_utxos);
    }
    if !extra_activity.is_empty() {
        let act = std::sync::Arc::make_mut(&mut snap.activity);
        act.extend(extra_activity);
        act.sort_by_key(|a| std::cmp::Reverse(a.sort_ts_ms));
        snap.activity_total = snap.activity_total.max(act.len() as u64);
        act.truncate(100);
    }
    added_sats
}

/// Read-only snapshot for a viewed (`elsewhere`) account, preferring the live overlaid
/// projection (cloud BRC-39 + unindexed root P2PKH + unspent same-vault BRC-29 notices)
/// whenever available.
pub fn read_viewed_account_snapshot_with_overlay(
    services: &AppServices,
    summary: &crate::state::SessionSummary,
    base: &crate::state::WalletSnapshot,
) -> (crate::state::WalletSnapshot, bool) {
    let (mut snap, mut known) = services.read_viewed_account_snapshot(summary, base);
    if let Ok(mut cache) = viewed_readonly_cache().lock() {
        if let Some((tick, ov)) = cache.get_mut(&summary.account_id) {
            *tick = VIEWED_READONLY_TICK.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            snap.balance = ov.balance.clone();
            snap.items = ov.items.clone();
            snap.items_total = ov.items_total;
            snap.item_art = ov.item_art.clone();
            snap.item_meta = ov.item_meta.clone();
            snap.activity = ov.activity.clone();
            snap.activity_total = ov.activity_total;
            known = true;
        }
    }
    (snap, known)
}

fn persist_viewed_readonly_snapshot(
    services: &AppServices,
    account_id: &str,
    snap: &crate::state::WalletSnapshot,
) {
    let payload = json!({
        "version": 1,
        "cachedAtMs": now_ms(),
        "balance": snap.balance,
        "items": snap.items.as_ref(),
        "itemsTotal": snap.items_total,
        "activity": snap.activity.as_ref(),
        "activityTotal": snap.activity_total,
    });
    if let Ok(json_str) = serde_json::to_string(&payload) {
        let key = format!("{}{account_id}", crate::state::VIEWED_SNAPSHOT_CACHE_PREFIX);
        let _ = services.durable.set(&key, &json_str, false);
    }
}

/// Fetch a viewed (`elsewhere`) account's read-only display snapshot off the UI thread:
/// 1) remote BRC-39 cloud backup (when available), plus
/// 2) strictly read-only chain unspent funding UTXOs on its public root P2PKH address, plus
/// 3) unspent local same-vault outbound BRC-29 notices targeting it.
/// Never opens a signing Toolbox, never mutates SQLite, and never moves ownership.
pub fn spawn_fetch_viewed_account_readonly_snapshot(
    services: &std::sync::Arc<AppServices>,
    target_index: u32,
    force: bool,
) {
    let Some((acc_key, viewed_ik, account_id, chain, address)) = ({ (|| {
        let guard = services.session.lock().unwrap_or_else(|e| e.into_inner());
        let active = guard.as_ref()?;
        let chain = active.vault.record.chain.clone();
        let testnet = chain != "main";
        let acc_key = active.vault.master.account_private_key(target_index).ok()?;
        let ik = acc_key.public_key_hex().ok()?.to_ascii_lowercase();
        let address = if target_index == 0 {
            active.vault.record.address.clone()
        } else {
            acc_key.p2pkh_address(testnet).ok()?
        };
        Some((acc_key, ik.clone(), format!("{chain}:{ik}"), chain, address))
    })() }) else {
        return;
    };
    if !force {
        if let Ok(cache) = viewed_readonly_cache().lock() {
            if cache.contains_key(&account_id) {
                return;
            }
        }
    }
    if let Ok(mut inflight) = viewed_readonly_inflight().lock() {
        if !inflight.insert(account_id.clone()) {
            return;
        }
    }
    let inflight_guard = ViewedReadonlyInflightGuard(account_id.clone());
    let svc = std::sync::Arc::clone(services);
    services.engine.runtime_handle().spawn(async move {
        let _inflight_guard = inflight_guard;
        let cloud_res: Result<(crate::state::WalletSnapshot, HashSet<String>, HashSet<(String, u32)>), String> = async {
            let bytes = download_brc39_cloud_for_key(&svc, &acc_key).await?;
            let root_hex = encode_hex(acc_key.as_bytes());
            let secret = crate::state::history_crypto_secret(&root_hex)?;
            let json_doc = svc
                .engine
                .decrypt_brc39_async(bytes, secret)
                .await
                .map_err(|e| e.to_string())?;
            let snap = crate::state::parse_brc38_readonly_snapshot(&json_doc, &chain)?;
            let (txids, outpoints) = extract_brc38_seen_txs_and_outpoints(&json_doc);
            Ok((snap, txids, outpoints))
        }
        .await;

        let (mut snap, mut known_txids, mut known_outpoints, cloud_ok) = match cloud_res {
            Ok((s, txids, outpoints)) => (s, txids, outpoints, true),
            Err(err) => {
                svc.host_log.append(
                    "info",
                    "viewed-cloud",
                    &format!("read-only cloud view for a{target_index}: {err}"),
                );
                (crate::state::WalletSnapshot::default(), HashSet::new(), HashSet::new(), false)
            }
        };

        let testnet = chain != "main";
        let address_utxos = if !svc.is_network_disabled() && !address.trim().is_empty() {
            match handcash_net::ChainFetcher::new(testnet) {
                Ok(fetcher) => fetcher.fetch_address_unspent(&address).await.unwrap_or_default(),
                Err(_) => Vec::new(),
            }
        } else {
            Vec::new()
        };

        let candidate_notices =
            crate::messagebox::collect_same_vault_brc29_notices_for_recipient(&svc, &chain, &viewed_ik);
        let mut unspent_notices = Vec::new();
        let probe_client = if !testnet && !svc.is_network_disabled() && !candidate_notices.is_empty() {
            shared_http_client().ok().cloned()
        } else {
            None
        };
        for notice in candidate_notices {
            let txid_lower = notice.txid.trim().to_ascii_lowercase();
            if known_txids.contains(&txid_lower)
                || known_outpoints.contains(&(txid_lower.clone(), notice.output_index))
            {
                continue;
            }
            let mut proven_spent = false;
            if let Some(ref client) = probe_client {
                let url = format!(
                    "https://api.bitails.io/tx/{txid_lower}/output/{}/status",
                    notice.output_index
                );
                if let Ok(resp) = client.get(&url).send().await {
                    if resp.status().is_success() {
                        if let Ok(v) = resp.json::<serde_json::Value>().await {
                            if v.get("spent").and_then(serde_json::Value::as_bool) == Some(true) {
                                proven_spent = true;
                            }
                        }
                    }
                }
            }
            if !proven_spent {
                unspent_notices.push(notice);
            }
        }

        let overlay_sats = apply_viewed_readonly_funds_overlay(
            &mut snap,
            &mut known_txids,
            &mut known_outpoints,
            &address_utxos,
            &unspent_notices,
        );

        drop(_inflight_guard);
        if cloud_ok || overlay_sats > 0 {
            if !snap.items.is_empty() {
                svc.prefetch_missing_item_art(&chain, &snap);
                svc.backfill_missing_inscription_metadata(&chain, &snap);
                svc.maybe_sync_missing_identities_from_peers(&chain, &snap);
            }
            persist_viewed_readonly_snapshot(&svc, &account_id, &snap);
            if let Ok(mut cache) = viewed_readonly_cache().lock() {
                while cache.len() >= MAX_VIEWED_READONLY_CACHE_ENTRIES
                    && !cache.contains_key(&account_id)
                {
                    let Some(oldest_key) = cache
                        .iter()
                        .min_by_key(|(_, (t, _))| *t)
                        .map(|(k, _)| k.clone())
                    else {
                        break;
                    };
                    cache.remove(&oldest_key);
                }
                let tick = VIEWED_READONLY_TICK
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                cache.insert(account_id, (tick, snap));
            }
            svc.notify_snapshot_changed();
        }
    });
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryOutcome {
    Merged {
        summary: String,
        etag: Option<String>,
        archive_restored: bool,
    },
    ConfirmedEmpty {
        archive_restored: bool,
    },
    SkippedByPolicy {
        reason: String,
    },
    Failed {
        error: String,
        error_kind: String,
        archive_restored: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecomposeOutcome {
    pub history: HistoryOutcome,
    pub archive_note: Option<String>,
    pub cloud_note: String,
    pub journals_synced: bool,
    pub inbox_polled: bool,
    pub chain_note: String,
}

impl RecomposeOutcome {
    pub fn summary_line(&self) -> String {
        let history_note = match &self.archive_note {
            Some(a) => format!("{a}; {}", self.cloud_note),
            None => self.cloud_note.clone(),
        };
        format!("Recomposed via {history_note}; {}", self.chain_note)
    }
}

/// Recompose wallet: history replica first (download + decrypt + merge), then chain ingest (`src/wallet/layers.ts`).
/// History failure does not skip chain ingest. If cloud download fails while local SQLite is empty,
/// falls back to the newest local BRC-39 archive snapshot for the active identity.
pub async fn recompose_wallet(services: &AppServices) -> Result<RecomposeOutcome, String> {
    let _sync_guard = services.begin_sync_scope(true, true, true, true, false);
    let target_owner = services
        .current_session_summary()
        .map(|s| (s.account_id, s.generation));
    let still_same_owner = || match &target_owner {
        Some((acct_id, target_gen)) => services
            .current_session_summary()
            .is_some_and(|s| s.account_id == *acct_id && s.generation == *target_gen),
        None => false,
    };
    if let Some((ref acct_id, _)) = target_owner {
        services.set_account_hydration_state(
            acct_id,
            crate::state::AccountHydrationState::MergingHistory,
            None,
            None,
        );
    }
    // When local SQLite is completely empty and a local BRC-39 archive exists on disk,
    // restore it first (~2 s) so the user's balance appears immediately while cloud merges on top.
    let mut archive_note: Option<String> = None;
    let mut archive_restored = false;
    let mut archive_error: Option<String> = None;
    let local_empty = services
        .current_session_summary()
        .map(|s| !services.engine.has_wallet_state(&s.account_id, s.generation).unwrap_or(false))
        .unwrap_or(false);
    if local_empty {
        if let Some(latest) = services.list_local_brc39_archive().into_iter().next() {
            if let Some(ik) = services.current_session_summary().map(|s| s.identity_key) {
                if let Ok(val) = services.brc39_archive.read_snapshot(&ik, &latest.id) {
                    if let Some(b64) = val.get("bytesBase64").and_then(serde_json::Value::as_str) {
                        if let Ok(bytes) = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, b64) {
                            match require_brc39_ciphertext_bytes(&bytes) {
                                Ok(()) => match services.restore_brc39_backup_bytes_async(&bytes, None).await {
                                    Ok(msg) => {
                                        services.notify_snapshot_changed();
                                        archive_restored = true;
                                        archive_note = Some(format!("local archive ({msg})"));
                                    }
                                    Err(e) => {
                                        archive_error = Some(e.clone());
                                        archive_note = Some(format!("local archive error: {e}"));
                                    }
                                },
                                Err(e) => {
                                    archive_error = Some(e.clone());
                                    archive_note = Some(format!("local archive error: {e}"));
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    // Run identity/profile metadata sync in parallel with cloud BRC-39 download + restore
    // so profile, handles, friends, and settings appear immediately without waiting for BRC-39.
    let ((history, cloud_note), _meta_res) = tokio::join!(
        async {
            match download_brc39_cloud_typed(services).await {
                Ok(download) => match require_brc39_ciphertext_bytes(&download.bytes) {
                    Ok(()) => match services.restore_brc39_backup_bytes_async(&download.bytes, None).await {
                        Ok(msg) => {
                            services.notify_snapshot_changed();
                            (
                                HistoryOutcome::Merged {
                                    summary: msg.clone(),
                                    etag: download.etag,
                                    archive_restored,
                                },
                                format!("cloud history ({msg})"),
                            )
                        }
                        Err(e) => (
                            HistoryOutcome::Failed {
                                error: e.clone(),
                                error_kind: "merge_failed".into(),
                                archive_restored,
                            },
                            format!("cloud history error: {e}"),
                        ),
                    },
                    Err(e) => (
                        HistoryOutcome::Failed {
                            error: e.clone(),
                            error_kind: "auth_failed".into(),
                            archive_restored,
                        },
                        format!("cloud history error: {e}"),
                    ),
                },
                Err(CloudDownloadError::NotFound { message, .. }) => {
                    let outcome = if let Some(err) = archive_error.clone() {
                        HistoryOutcome::Failed {
                            error: err,
                            error_kind: "local_archive_failed".into(),
                            archive_restored,
                        }
                    } else {
                        HistoryOutcome::ConfirmedEmpty { archive_restored }
                    };
                    (outcome, format!("local history ({message})"))
                }
                Err(CloudDownloadError::NetworkDisabled) => (
                    HistoryOutcome::SkippedByPolicy {
                        reason: "network_disabled".into(),
                    },
                    format!("local history ({})", CloudDownloadError::NetworkDisabled.message()),
                ),
                Err(CloudDownloadError::FileOnlyMode) => (
                    HistoryOutcome::SkippedByPolicy {
                        reason: "file_only".into(),
                    },
                    format!("local history ({})", CloudDownloadError::FileOnlyMode.message()),
                ),
                Err(cloud_err) => {
                    let msg = cloud_err.message().to_string();
                    (
                        HistoryOutcome::Failed {
                            error: msg.clone(),
                            error_kind: cloud_err.error_kind(),
                            archive_restored,
                        },
                        format!("local history ({msg})"),
                    )
                }
            }
        },
        sync_identity_metadata_now(services),
    );
    if still_same_owner() {
        if let Some((ref acct_id, _)) = target_owner {
            match &history {
                HistoryOutcome::Merged { etag, .. } => {
                    services.set_account_hydration_state(
                        acct_id,
                        crate::state::AccountHydrationState::CatchingUp,
                        etag.clone(),
                        None,
                    );
                }
                HistoryOutcome::ConfirmedEmpty { .. } => {
                    services.set_account_hydration_state(
                        acct_id,
                        crate::state::AccountHydrationState::CatchingUp,
                        None,
                        None,
                    );
                }
                HistoryOutcome::Failed { error_kind, .. } => {
                    services.set_account_hydration_state(
                        acct_id,
                        crate::state::AccountHydrationState::NeedsHistory,
                        None,
                        Some(error_kind.clone()),
                    );
                }
                HistoryOutcome::SkippedByPolicy { .. } => {}
            }
        }
    }
    // Pull custody & notice journals when a history backup host is configured.
    let mut journals_synced = false;
    if let Some(history_base) = resolved_history_base_url(services) {
        let journal_ctx = {
            let guard = services.session.lock().unwrap_or_else(|e| e.into_inner());
            guard.as_ref().map(|a| (
                a.summary.chain.clone(),
                a.deriver.root_key().clone(),
                a.summary.identity_key.clone(),
            ))
        };
        if let Some((chain, key, ik)) = journal_ctx {
            let (_, _) = tokio::join!(
                sync_custody_journal_with_base(services, &history_base, &chain, &key, &ik),
                sync_notice_journal_with_base(services, &history_base, &chain, &key, &ik),
            );
            journals_synced = true;
        }
    }
    if !services.is_network_disabled() {
        let _ = crate::messagebox::flush_pending_brc29_payment_notices(services).await;
    }
    let _ = crate::messagebox::poll_active_inboxes(services, crate::messagebox::InboxPollScope::All).await;
    let inbox_polled = true;
    services.notify_snapshot_changed();
    let chain_note = services.sync_now_async().await?;
    services.notify_snapshot_changed();
    Ok(RecomposeOutcome {
        history,
        archive_note,
        cloud_note,
        journals_synced,
        inbox_polled,
        chain_note,
    })
}

// ---------------------------------------------------------------------------
// BRC-249 Account Holding, Signed Release Request, & Move
// (`accountHolding.ts`, `accountMove.ts`, `accountRelease.ts`, `accountHandover.ts`)
// ---------------------------------------------------------------------------

pub const ACCOUNT_HOLDING_BOX: &str = "account-holding";
pub const HOLDING_SERVE_MS: u64 = 5_000;
pub const RELEASE_ACCEPT_TIMEOUT_MS: u64 = 10_000;
pub const RELEASE_COMPLETE_TIMEOUT_MS: u64 = 120_000;
pub const REQUEST_MAX_AGE_MS: i64 = 10 * 60 * 1000;
const MOVE_POLL_INTERVAL_MS: u64 = 1_000;
const MAX_HOLDING_CONFLICTS: usize = 4;
const MAX_MOVE_RESTARTS: usize = 2;

/// Shared pooled keep-alive HTTP client for wallet services (history, metadata,
/// messagebox, swaps, chat, and previews). Pass per-request `.timeout(...)` on
/// requests that need a shorter or longer deadline than the 30 s default.
pub fn shared_http_client() -> Result<&'static reqwest::Client, String> {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    if let Some(c) = CLIENT.get() {
        return Ok(c);
    }
    let built = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;
    Ok(CLIENT.get_or_init(|| built))
}

/// Shared keep-alive HTTP client for BRC-249 holding reads/writes, release requests,
/// and handover flushes. Per-request timeouts can still override the 30 s default.
fn holding_http_client() -> Result<&'static reqwest::Client, String> {
    shared_http_client()
}

fn verify_compact_or_der_sig(pub_hex: &str, message: &[u8], sig_hex: &str) -> bool {
    let Ok(pk) = decode_hex(pub_hex) else { return false; };
    let Ok(sig) = decode_hex(sig_hex) else { return false; };
    let digest = sha256(message);
    if sig.len() == 64 {
        let mut der = Vec::with_capacity(72);
        fn push_int(out: &mut Vec<u8>, bytes: &[u8]) {
            let trimmed = bytes
                .iter()
                .position(|&b| b != 0)
                .map(|i| &bytes[i..])
                .unwrap_or(&[0]);
            let pad = trimmed[0] & 0x80 != 0;
            out.push(0x02);
            out.push((trimmed.len() + usize::from(pad)) as u8);
            if pad {
                out.push(0x00);
            }
            out.extend_from_slice(trimmed);
        }
        let mut body = Vec::with_capacity(70);
        push_int(&mut body, &sig[..32]);
        push_int(&mut body, &sig[32..]);
        der.push(0x30);
        der.push(body.len() as u8);
        der.extend_from_slice(&body);
        verify_ecdsa_der(&pk, &digest, &der).unwrap_or(false)
    } else {
        verify_ecdsa_der(&pk, &digest, &sig).unwrap_or(false)
    }
}

fn valid_device_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128
}

fn valid_nonce(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Wire-compatible BRC-249 holder record (`src/wallet/accountHolding.ts:HolderRecord`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HolderRecord {
    pub v: u8,
    pub identity_key: String,
    pub device_id: String,
    pub state: String, // "held" | "released"
    pub seq: u64,
    pub at: i64,
    pub signature: String,
}

impl HolderRecord {
    pub fn signing_preimage(&self) -> String {
        format!(
            "account-holder\nv1\n{}\n{}\n{}\n{}\n{}",
            self.identity_key, self.device_id, self.state, self.seq, self.at
        )
    }
}

pub fn sign_holder_record(
    root: &SecretKeyBytes,
    device_id: &str,
    state: &str,
    seq: u64,
    at_ms: i64,
) -> Result<HolderRecord, String> {
    let identity_key = root
        .public_key_hex()
        .map_err(|e| e.to_string())?
        .to_ascii_lowercase();
    let mut rec = HolderRecord {
        v: 1,
        identity_key,
        device_id: device_id.to_string(),
        state: state.to_string(),
        seq,
        at: at_ms,
        signature: String::new(),
    };
    let sig = sign_ecdsa_compact(root, rec.signing_preimage().as_bytes())
        .map_err(|e| e.to_string())?;
    rec.signature = encode_hex(&sig);
    Ok(rec)
}

pub fn verify_holder_record(rec: &HolderRecord) -> bool {
    if rec.v != 1 || rec.seq < 1 || rec.at < 0 || !valid_device_id(&rec.device_id) {
        return false;
    }
    if rec.state != "held" && rec.state != "released" {
        return false;
    }
    verify_compact_or_der_sig(&rec.identity_key, rec.signing_preimage().as_bytes(), &rec.signature)
}

pub fn parse_holder_record(raw: &serde_json::Value, identity_key: &str) -> Option<HolderRecord> {
    let rec: HolderRecord = serde_json::from_value(raw.clone()).ok()?;
    let owner = identity_key.trim().to_ascii_lowercase();
    if rec.identity_key != owner {
        return None;
    }
    if verify_holder_record(&rec) {
        Some(rec)
    } else {
        None
    }
}

pub fn holder_object_url(base_url: &str, identity_key: &str) -> String {
    format!(
        "{}/v1/wallets/{}/holder.json",
        base_url.trim_end_matches('/'),
        identity_key.trim().to_ascii_lowercase()
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HolderRead {
    Record { record: HolderRecord, etag: Option<String> },
    Absent,
    Unsupported,
    Unreachable(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HolderCondition {
    Create,
    Replace { etag: Option<String> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HolderWrite {
    Written(HolderRecord),
    Conflict,
    Unsupported,
    Unreachable(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalHolding {
    Here { seq: u64 },
    Elsewhere { seq: u64, device_id: Option<String> },
}

impl LocalHolding {
    pub fn seq(&self) -> u64 {
        match self {
            Self::Here { seq } | Self::Elsewhere { seq, .. } => *seq,
        }
    }

    pub fn is_here(&self) -> bool {
        matches!(self, Self::Here { .. })
    }

    pub fn from_record(record: &HolderRecord, device_id: &str) -> Self {
        if record.state == "held" && record.device_id == device_id {
            Self::Here { seq: record.seq }
        } else {
            Self::Elsewhere {
                seq: record.seq,
                device_id: if record.state == "held" {
                    Some(record.device_id.clone())
                } else {
                    None
                },
            }
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        match self {
            Self::Here { seq } => json!({ "kind": "here", "seq": seq }),
            Self::Elsewhere { seq, device_id } => json!({
                "kind": "elsewhere",
                "seq": seq,
                "deviceId": device_id,
            }),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HoldingStep {
    Keep,
    Adopt(LocalHolding),
    Publish { seq: u64, condition: HolderCondition },
}

/// Exact parity with `src/wallet/accountHolding.ts:decideHoldingStep`.
pub fn decide_holding_step(
    local: &LocalHolding,
    read: &HolderRead,
    device_id: &str,
    takeover: bool,
) -> HoldingStep {
    match read {
        HolderRead::Unsupported | HolderRead::Unreachable(_) => HoldingStep::Keep,
        HolderRead::Absent => match local {
            LocalHolding::Here { seq } => HoldingStep::Publish {
                seq: seq.saturating_add(1),
                condition: HolderCondition::Create,
            },
            LocalHolding::Elsewhere { .. } => HoldingStep::Keep,
        },
        HolderRead::Record { record, etag } => {
            let mine = record.state == "held" && record.device_id == device_id;
            if local.is_here() && takeover && !mine {
                return HoldingStep::Publish {
                    seq: record.seq.max(local.seq()).saturating_add(1),
                    condition: HolderCondition::Replace { etag: etag.clone() },
                };
            }
            if record.seq < local.seq() {
                return if local.is_here() {
                    HoldingStep::Publish {
                        seq: local.seq().saturating_add(1),
                        condition: HolderCondition::Replace { etag: etag.clone() },
                    }
                } else {
                    HoldingStep::Keep
                };
            }
            let next = LocalHolding::from_record(record, device_id);
            if &next == local {
                HoldingStep::Keep
            } else {
                HoldingStep::Adopt(next)
            }
        }
    }
}

pub async fn read_holder_record(
    client: &reqwest::Client,
    history_base: &str,
    root: &SecretKeyBytes,
) -> HolderRead {
    let Ok(ik) = root.public_key_hex() else {
        return HolderRead::Unreachable("invalid account key".into());
    };
    let ik_lower = ik.to_ascii_lowercase();
    let url = holder_object_url(history_base, &ik_lower);
    let Ok(headers) = signed_identity_request_headers(
        root, "history", "GET", &url, "", &[], now_ms(), "", "", "",
    ) else {
        return HolderRead::Unreachable("failed to sign holder read".into());
    };
    let mut req = client.get(&url).header("Accept", "application/json");
    for (k, v) in headers {
        req = req.header(k, v);
    }
    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => return HolderRead::Unreachable(e.to_string()),
    };
    let status = resp.status().as_u16();
    if status == 404 {
        return HolderRead::Absent;
    }
    if status == 405 {
        return HolderRead::Unsupported;
    }
    if !resp.status().is_success() {
        return HolderRead::Unreachable(format!("holder read {status}"));
    }
    let etag = resp
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .map(ToString::to_string);
    let Ok(raw) = resp.json::<serde_json::Value>().await else {
        return HolderRead::Unreachable("holder record is not JSON".into());
    };
    match parse_holder_record(&raw, &ik_lower) {
        Some(record) => HolderRead::Record { record, etag },
        None => HolderRead::Unreachable("holder record failed verification".into()),
    }
}

pub async fn write_holder_record(
    client: &reqwest::Client,
    history_base: &str,
    root: &SecretKeyBytes,
    device_id: &str,
    state: &str,
    seq: u64,
    condition: &HolderCondition,
) -> HolderWrite {
    let Ok(ik) = root.public_key_hex() else {
        return HolderWrite::Unreachable("invalid account key".into());
    };
    let ik_lower = ik.to_ascii_lowercase();
    let url = holder_object_url(history_base, &ik_lower);
    let if_match_val = match condition {
        HolderCondition::Create => "",
        HolderCondition::Replace { etag } => match etag.as_deref().filter(|s| !s.is_empty()) {
            Some(e) => e,
            None => {
                return HolderWrite::Unreachable(
                    "backup host sent no ETag for the holder record".into(),
                );
            }
        },
    };
    let record = match sign_holder_record(root, device_id, state, seq, now_ms()) {
        Ok(r) => r,
        Err(e) => return HolderWrite::Unreachable(e),
    };
    let Ok(body_bytes) = serde_json::to_vec(&record) else {
        return HolderWrite::Unreachable("failed to serialize holder record".into());
    };
    let Ok(headers) = signed_identity_request_headers_with_if_match(
        root,
        "history",
        "PUT",
        &url,
        "application/json",
        &body_bytes,
        now_ms(),
        "",
        "",
        "",
        if_match_val,
    ) else {
        return HolderWrite::Unreachable("failed to sign holder write".into());
    };
    let mut req = client
        .put(&url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json");
    match condition {
        HolderCondition::Create => {
            req = req.header("If-None-Match", "*");
        }
        HolderCondition::Replace { .. } => {
            req = req.header("If-Match", if_match_val);
        }
    }
    for (k, v) in headers {
        req = req.header(k, v);
    }
    let resp = match req.body(body_bytes).send().await {
        Ok(r) => r,
        Err(e) => return HolderWrite::Unreachable(e.to_string()),
    };
    let status = resp.status().as_u16();
    if resp.status().is_success() {
        HolderWrite::Written(record)
    } else if status == 412 || status == 409 {
        HolderWrite::Conflict
    } else if status == 404 || status == 405 {
        HolderWrite::Unsupported
    } else {
        HolderWrite::Unreachable(format!("holder write {status}"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseRequestEnvelope {
    pub v: u8,
    #[serde(rename = "type")]
    pub kind: String,
    pub identity_key: String,
    pub device_id: String,
    pub seq: u64,
    pub nonce: String,
    pub at: i64,
    pub signature: String,
}

impl ReleaseRequestEnvelope {
    pub fn signing_preimage(&self) -> String {
        format!(
            "account-release-request\nv1\n{}\n{}\n{}\n{}\n{}",
            self.identity_key, self.device_id, self.seq, self.nonce, self.at
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseAcceptEnvelope {
    pub v: u8,
    #[serde(rename = "type")]
    pub kind: String,
    pub identity_key: String,
    pub device_id: String,
    pub nonce: String,
    pub at: i64,
    pub signature: String,
}

impl ReleaseAcceptEnvelope {
    pub fn signing_preimage(&self) -> String {
        format!(
            "account-release-accept\nv1\n{}\n{}\n{}\n{}",
            self.identity_key, self.device_id, self.nonce, self.at
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HoldingMessage {
    ReleaseRequest(ReleaseRequestEnvelope),
    ReleaseAccept(ReleaseAcceptEnvelope),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RequestAnswer {
    Accept,
    DropOvertaken,
    DropExpired,
    LeaveNotHolder,
    LeaveNewerRecord,
}

pub fn build_signed_release_request(
    root: &SecretKeyBytes,
    seq: u64,
    requester_device_id: &str,
    requested_at_ms: i64,
) -> Result<ReleaseRequestEnvelope, String> {
    let identity_key = root
        .public_key_hex()
        .map_err(|e| e.to_string())?
        .to_ascii_lowercase();
    let nonce = encode_hex(&SecretKeyBytes::random().as_bytes()[..16]);
    let mut env = ReleaseRequestEnvelope {
        v: 1,
        kind: "release-request".into(),
        identity_key,
        device_id: requester_device_id.to_string(),
        seq,
        nonce,
        at: requested_at_ms,
        signature: String::new(),
    };
    let sig = sign_ecdsa_compact(root, env.signing_preimage().as_bytes())
        .map_err(|e| e.to_string())?;
    env.signature = encode_hex(&sig);
    Ok(env)
}

pub fn build_signed_release_accept(
    root: &SecretKeyBytes,
    holder_device_id: &str,
    nonce: &str,
    accepted_at_ms: i64,
) -> Result<ReleaseAcceptEnvelope, String> {
    let identity_key = root
        .public_key_hex()
        .map_err(|e| e.to_string())?
        .to_ascii_lowercase();
    let mut env = ReleaseAcceptEnvelope {
        v: 1,
        kind: "release-accept".into(),
        identity_key,
        device_id: holder_device_id.to_string(),
        nonce: nonce.to_string(),
        at: accepted_at_ms,
        signature: String::new(),
    };
    let sig = sign_ecdsa_compact(root, env.signing_preimage().as_bytes())
        .map_err(|e| e.to_string())?;
    env.signature = encode_hex(&sig);
    Ok(env)
}

/// Parse and verify a `release-request` or `release-accept` signed by `identity_key`
/// (`src/wallet/accountRelease.ts:parseHoldingMessage`).
pub fn parse_holding_message(body: &str, identity_key: &str) -> Option<HoldingMessage> {
    let raw: serde_json::Value = serde_json::from_str(body).ok()?;
    let owner = identity_key.trim().to_ascii_lowercase();
    if raw.get("v").and_then(serde_json::Value::as_u64) != Some(1) {
        return None;
    }
    if raw.get("identityKey").and_then(serde_json::Value::as_str) != Some(owner.as_str()) {
        return None;
    }
    let device_id = raw.get("deviceId").and_then(serde_json::Value::as_str)?;
    let nonce = raw.get("nonce").and_then(serde_json::Value::as_str)?;
    let at = raw.get("at").and_then(serde_json::Value::as_i64)?;
    if !valid_device_id(device_id) || !valid_nonce(nonce) || at < 0 {
        return None;
    }
    match raw.get("type").and_then(serde_json::Value::as_str)? {
        "release-request" => {
            let req: ReleaseRequestEnvelope = serde_json::from_value(raw).ok()?;
            if verify_compact_or_der_sig(&owner, req.signing_preimage().as_bytes(), &req.signature)
            {
                Some(HoldingMessage::ReleaseRequest(req))
            } else {
                None
            }
        }
        "release-accept" => {
            let acc: ReleaseAcceptEnvelope = serde_json::from_value(raw).ok()?;
            if verify_compact_or_der_sig(&owner, acc.signing_preimage().as_bytes(), &acc.signature)
            {
                Some(HoldingMessage::ReleaseAccept(acc))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Verify that a `release-accept` matches our pending `nonce`, is not from our own device,
/// and — when `holder.json` recorded a holder `device_id` — comes strictly from that recorded
/// holder device (`HC-S32-03`).
pub fn release_accept_matches_holder(
    acc: &ReleaseAcceptEnvelope,
    expected_nonce: &str,
    own_device_id: &str,
    recorded_holder_device: Option<&str>,
) -> bool {
    if acc.nonce != expected_nonce || acc.device_id == own_device_id || acc.device_id.is_empty() {
        return false;
    }
    match recorded_holder_device {
        Some(expected) => !expected.is_empty() && acc.device_id == expected,
        None => true,
    }
}

/// Exact parity with `src/wallet/accountRelease.ts:decideRequestAnswer`.
pub fn decide_request_answer(
    request: &ReleaseRequestEnvelope,
    local: &LocalHolding,
    now_ms: i64,
) -> RequestAnswer {
    let LocalHolding::Here { seq: local_seq } = local else {
        return RequestAnswer::LeaveNotHolder;
    };
    if request.seq > *local_seq {
        return RequestAnswer::LeaveNewerRecord;
    }
    if request.seq < *local_seq {
        return RequestAnswer::DropOvertaken;
    }
    if now_ms.abs_diff(request.at) > REQUEST_MAX_AGE_MS as u64 {
        return RequestAnswer::DropExpired;
    }
    RequestAnswer::Accept
}

/// Build the `/sendMessage` URL, headers, and serialized JSON body for a BRC-249
/// `release-request`, matching `src/wallet/messageTransport.ts:sendToOwnBox` and
/// `src/wallet/messageboxAuth.ts`.
pub fn build_release_request_http_request(
    root: &SecretKeyBytes,
    base_url: &str,
    req_env: &ReleaseRequestEnvelope,
    timestamp_ms: i64,
) -> Result<(String, Vec<(&'static str, String)>, Vec<u8>), String> {
    let send_url = format!("{}/sendMessage", base_url.trim_end_matches('/'));
    let payload = json!({
        "message": {
            "recipient": req_env.identity_key.trim().to_ascii_lowercase(),
            "messageBox": ACCOUNT_HOLDING_BOX,
            "body": serde_json::to_string(req_env).map_err(|e| e.to_string())?,
        }
    });
    let body_bytes = serde_json::to_vec(&payload).map_err(|e| e.to_string())?;
    let mut headers =
        build_messagebox_auth_headers(root, "sendMessage", ACCOUNT_HOLDING_BOX, timestamp_ms)?;
    if crate::messagebox::messagebox_host_allows_authrite(base_url) {
        let id_headers = signed_identity_request_headers(
            root,
            "messagebox",
            "POST",
            &send_url,
            "application/json",
            &body_bytes,
            timestamp_ms,
            "",
            "",
            "",
        )?;
        headers.extend(id_headers);
    }
    Ok((send_url, headers, body_bytes))
}

fn message_id_from_listed(m: &serde_json::Value) -> Option<String> {
    m.get("messageId").and_then(|v| {
        v.as_str()
            .map(ToString::to_string)
            .or_else(|| v.as_i64().map(|n| n.to_string()))
    })
}

pub(crate) fn read_local_holding(services: &AppServices, master_ik: &str, account_index: u32) -> LocalHolding {
    let store_key = format!("{}{master_ik}", crate::state::VAULT_ACCOUNTS_PREFIX);
    let Some(raw) = services.durable.get(&store_key) else {
        return LocalHolding::Here { seq: 0 };
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return LocalHolding::Here { seq: 0 };
    };
    let Some(item) = v
        .get("accounts")
        .and_then(serde_json::Value::as_array)
        .and_then(|arr| {
            arr.iter().find(|item| {
                item.get("index").and_then(serde_json::Value::as_u64)
                    == Some(account_index as u64)
            })
        })
    else {
        return LocalHolding::Here { seq: 0 };
    };
    let Some(h) = item.get("holding") else {
        return LocalHolding::Here { seq: 0 };
    };
    let seq = h.get("seq").and_then(serde_json::Value::as_u64).unwrap_or(0);
    if h.get("kind").and_then(serde_json::Value::as_str) == Some("elsewhere") {
        let device_id = h
            .get("deviceId")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        LocalHolding::Elsewhere { seq, device_id }
    } else {
        LocalHolding::Here { seq }
    }
}

fn set_local_holding(
    services: &AppServices,
    master_ik: &str,
    account_index: u32,
    identity_key: &str,
    holding: &LocalHolding,
) {
    let store_key = format!("{}{master_ik}", crate::state::VAULT_ACCOUNTS_PREFIX);
    let update_res = services.durable.update_with(&store_key, |current| {
        let mut v = match current {
            Some(raw) => serde_json::from_str::<serde_json::Value>(&raw)
                .map_err(|e| format!("corrupt vault accounts JSON for {master_ik}: {e}"))?,
            None => json!({
                "version": 1,
                "masterIdentityKey": master_ik,
                "activeIndex": 0,
                "accounts": []
            }),
        };
        let mut was_here = true;
        let mut found = false;
        if let Some(arr) = v
            .get_mut("accounts")
            .and_then(serde_json::Value::as_array_mut)
        {
            for item in arr.iter_mut() {
                if item.get("index").and_then(serde_json::Value::as_u64)
                    == Some(account_index as u64)
                {
                    if let Some(h) = item.get("holding") {
                        was_here = h.get("kind").and_then(serde_json::Value::as_str)
                            != Some("elsewhere");
                    }
                    if let Some(obj) = item.as_object_mut() {
                        obj.insert("holding".into(), holding.to_json());
                        found = true;
                    }
                }
            }
            if !found {
                let name = if account_index == 0 {
                    "Primary".to_string()
                } else {
                    format!("Wallet {account_index}")
                };
                arr.push(json!({
                    "index": account_index,
                    "name": name,
                    "identityKey": identity_key,
                    "holding": holding.to_json(),
                }));
            }
        }
        let updated = serde_json::to_string(&v).map_err(|e| e.to_string())?;
        Ok((Some(updated), (found, was_here)))
    });
    let (found, was_here) = match update_res {
        Ok(pair) => pair,
        Err(err) => {
            services.host_log.append("warn", "account-holding", &format!("set_local_holding failed: {err}"));
            return;
        }
    };
    if holding.is_here() {
        clear_pending_handover(services, identity_key);
    } else if let Some(chain) = services
            .session
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|a| a.vault.record.chain.clone()))
        {
            let acct_id = format!("{chain}:{}", identity_key.trim().to_ascii_lowercase());
            // BRC-249 displaced-holder safety: immediately stop background broadcast/monitor.
            services.engine.stop_background_for_account(&acct_id);
            services.clear_account_hydrated(&acct_id);
            if (found || account_index == 0) && was_here {
                enqueue_pending_handover(services, master_ik, account_index, identity_key, now_ms());
            }
    }
    services.notify_snapshot_changed();
}

fn read_vault_takeover(services: &AppServices, master_ik: &str) -> bool {
    let store_key = format!("{}{master_ik}", crate::state::VAULT_ACCOUNTS_PREFIX);
    services
        .durable
        .get(&store_key)
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|v| v.get("takeover").and_then(serde_json::Value::as_bool))
        .unwrap_or(false)
}

fn clear_vault_takeover_if_discovered(services: &AppServices, master_ik: &str) {
    let store_key = format!("{}{master_ik}", crate::state::VAULT_ACCOUNTS_PREFIX);
    let _ = services.durable.update(&store_key, |current| {
        let Some(raw) = current else { return Ok(None); };
        let mut v: serde_json::Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        let takeover = v.get("takeover").and_then(serde_json::Value::as_bool).unwrap_or(false);
        let discovered = v.get("discovered").and_then(serde_json::Value::as_bool).unwrap_or(false);
        if takeover && discovered {
            if let Some(obj) = v.as_object_mut() {
                obj.insert("takeover".into(), serde_json::Value::Bool(false));
                return serde_json::to_string(&v).map(Some).map_err(|e| e.to_string());
            }
        }
        Ok(Some(raw))
    });
}

fn read_vault_discovered(services: &AppServices, master_ik: &str) -> bool {
    let store_key = format!("{}{master_ik}", crate::state::VAULT_ACCOUNTS_PREFIX);
    services
        .durable
        .get(&store_key)
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|v| v.get("discovered").and_then(serde_json::Value::as_bool))
        .unwrap_or(false)
}

fn mark_vault_discovered(services: &AppServices, master_ik: &str) {
    let store_key = format!("{}{master_ik}", crate::state::VAULT_ACCOUNTS_PREFIX);
    let _ = services.durable.update(&store_key, |current| {
        let mut v = match current {
            Some(raw) => serde_json::from_str::<serde_json::Value>(&raw).map_err(|e| e.to_string())?,
            None => json!({
                "version": 1,
                "masterIdentityKey": master_ik,
                "activeIndex": 0,
                "accounts": [{
                    "index": 0,
                    "name": "Primary",
                    "identityKey": master_ik,
                }]
            }),
        };
        if let Some(obj) = v.as_object_mut() {
            obj.insert("discovered".into(), serde_json::Value::Bool(true));
        }
        serde_json::to_string(&v).map(Some).map_err(|e| e.to_string())
    });
}

/// Probe whether a remote BRC-39 history backup exists for `identity_key` (`HEAD`).
/// Returns `Some(true)` on 2xx, `Some(false)` on 404, `None` on network/other error.
async fn probe_remote_brc39_present(
    client: &reqwest::Client,
    history_base: &str,
    root: &SecretKeyBytes,
    identity_key: &str,
) -> Option<bool> {
    let url = history_backup_object_url(history_base, identity_key);
    let headers = signed_identity_request_headers(
        root, "history", "HEAD", &url, "", &[], now_ms(), "", "", "",
    )
    .ok()?;
    let mut req = client.head(&url);
    for (k, v) in headers {
        req = req.header(k, v);
    }
    let resp = req.send().await.ok()?;
    let status = resp.status().as_u16();
    if resp.status().is_success() {
        Some(true)
    } else if status == 404 {
        Some(false)
    } else {
        None
    }
}

const DISCOVERY_GAP: usize = 5;
const MAX_DISCOVERY_INDEX: u32 = 1000;
const MAX_INCREMENTAL_DISCOVERY_SCAN: usize = 32;

/// Discover additional BRC-208 vault sub-accounts beyond the highest locally listed index.
///
/// - Before initial discovery completes (`discovered != true`), scans up to `DISCOVERY_GAP`
///   consecutive unused indices (checking both `holder.json` and remote BRC-39 backups).
/// - Once discovered, when `force_probe_next` is true, probes `max_index + 1, ...` stopping
///   on the first absent `holder.json` (1 lightweight request when no new account exists).
pub async fn discover_vault_accounts(services: &AppServices, force_probe_next: bool) -> Vec<u32> {
    if services.is_network_disabled() {
        return Vec::new();
    }
    let Some(history_base) = resolved_history_base_url(services) else {
        return Vec::new();
    };
    discover_vault_accounts_with_url(services, &history_base, force_probe_next).await
}

pub async fn discover_vault_accounts_with_url(
    services: &AppServices,
    history_base: &str,
    force_probe_next: bool,
) -> Vec<u32> {
    if services.is_network_disabled() || history_base.trim().is_empty() {
        return Vec::new();
    }
    let existing = services.list_vault_accounts();
    let (master_ik, start_index) = {
        let guard = services.session.lock().unwrap_or_else(|e| e.into_inner());
        let Some(active) = guard.as_ref() else {
            return Vec::new();
        };
        let next = existing.iter().map(|a| a.index).max().map(|m| m + 1).unwrap_or(1);
        (active.vault.record.identity_key.clone(), next)
    };
    let already_discovered = read_vault_discovered(services, &master_ik);
    if already_discovered && !force_probe_next {
        return Vec::new();
    }
    let takeover = read_vault_takeover(services, &master_ik);
    let device_id = services.get_or_create_device_id();
    let Ok(client) = holding_http_client() else {
        return Vec::new();
    };

    let mut found = Vec::new();
    let mut misses = 0usize;
    let mut scanned = 0usize;
    let mut interrupted = false;
    let mut index = start_index;
    while index <= MAX_DISCOVERY_INDEX {
        if already_discovered && scanned >= MAX_INCREMENTAL_DISCOVERY_SCAN {
            break;
        }
        if !already_discovered && misses >= DISCOVERY_GAP {
            break;
        }
        scanned += 1;
        let (key, ik) = {
            let guard = services.session.lock().unwrap_or_else(|e| e.into_inner());
            let Some(active) = guard.as_ref() else {
                break;
            };
            let Ok(k) = active.vault.master.account_private_key(index) else {
                break;
            };
            let Ok(ik) = k.public_key_hex() else {
                break;
            };
            (k, ik.to_ascii_lowercase())
        };
        match read_holder_record(&client, history_base, &key).await {
            HolderRead::Record { record, .. } => {
                let holding = LocalHolding::from_record(&record, &device_id);
                set_local_holding(services, &master_ik, index, &ik, &holding);
                found.push(index);
                misses = 0;
            }
            HolderRead::Absent => {
                if already_discovered {
                    break;
                }
                match probe_remote_brc39_present(&client, history_base, &key, &ik).await {
                    Some(true) => {
                        let holding = if takeover {
                            LocalHolding::Here { seq: 0 }
                        } else {
                            LocalHolding::Elsewhere {
                                seq: 0,
                                device_id: None,
                            }
                        };
                        set_local_holding(services, &master_ik, index, &ik, &holding);
                        found.push(index);
                        misses = 0;
                    }
                    Some(false) => {
                        misses += 1;
                    }
                    None => {
                        interrupted = true;
                        break;
                    }
                }
            }
            HolderRead::Unreachable(_) | HolderRead::Unsupported => {
                interrupted = true;
                break;
            }
        }
        index = index.saturating_add(1);
    }
    if !already_discovered && !interrupted {
        mark_vault_discovered(services, &master_ik);
    }
    found
}

/// Allocate the next BRC-208 vault account by reserving its `holder.json` remotely with
/// `If-None-Match: *` (`src/wallet/vaultAccountHolding.ts:claimVaultAccount`).
pub async fn claim_vault_account(
    services: &AppServices,
) -> Result<(crate::state::VaultAccountRow, crate::state::SessionSummary), String> {
    let Some(history_base) = resolved_history_base_url(services) else {
        if services.list_vault_accounts().iter().any(|a| !a.held_here) {
            return Err(
                "Another device holds this vault's wallets, and no backup host is configured to reserve a new one."
                    .into(),
            );
        }
        return services.create_vault_account();
    };
    claim_vault_account_with_url(services, &history_base).await
}

pub async fn claim_vault_account_with_url(
    services: &AppServices,
    history_base: &str,
) -> Result<(crate::state::VaultAccountRow, crate::state::SessionSummary), String> {
    let existing = services.list_vault_accounts();
    let (master_ik, mut index) = {
        let guard = services.session.lock().unwrap_or_else(|e| e.into_inner());
        let active = guard
            .as_ref()
            .ok_or_else(|| "Unlock the vault before creating a wallet.".to_string())?;
        let next = existing.iter().map(|a| a.index).max().map(|m| m + 1).unwrap_or(1);
        (active.vault.record.identity_key.clone(), next)
    };
    let device_id = services.get_or_create_device_id();
    let client = holding_http_client()?;

    let mut conflicts = 0usize;
    while conflicts <= MAX_HOLDING_CONFLICTS {
        let (key, ik) = {
            let guard = services.session.lock().unwrap_or_else(|e| e.into_inner());
            let active = guard
                .as_ref()
                .ok_or_else(|| "Unlock the vault before creating a wallet.".to_string())?;
            let k = active
                .vault
                .master
                .account_private_key(index)
                .map_err(|e| e.to_string())?;
            let ik = k.public_key_hex().map_err(|e| e.to_string())?.to_ascii_lowercase();
            (k, ik)
        };
        match read_holder_record(&client, history_base, &key).await {
            HolderRead::Record { record, .. } => {
                let holding = LocalHolding::from_record(&record, &device_id);
                set_local_holding(services, &master_ik, index, &ik, &holding);
                index = index.saturating_add(1);
                continue;
            }
            HolderRead::Unreachable(reason) => {
                return Err(format!(
                    "HandCash could not reach your backup host to reserve a new wallet ({reason}). Check the connection and try again."
                ));
            }
            HolderRead::Unsupported => {
                if services.list_vault_accounts().iter().any(|a| !a.held_here) {
                    return Err(
                        "Another device holds this vault's wallets, and your backup host cannot record which device holds a new one."
                            .into(),
                    );
                }
                return services.create_vault_account();
            }
            HolderRead::Absent => {}
        }
        match write_holder_record(
            &client,
            history_base,
            &key,
            &device_id,
            "held",
            1,
            &HolderCondition::Create,
        )
        .await
        {
            HolderWrite::Written(rec) => {
                let name = format!("Wallet {index}");
                set_local_holding(
                    services,
                    &master_ik,
                    index,
                    &ik,
                    &LocalHolding::Here { seq: rec.seq },
                );
                let summary = services.switch_vault_account(index)?;
                let row = crate::state::VaultAccountRow {
                    index,
                    name,
                    identity_key: ik,
                    held_here: true,
                };
                return Ok((row, summary));
            }
            HolderWrite::Conflict => {
                conflicts += 1;
                continue;
            }
            HolderWrite::Unreachable(reason) => {
                return Err(format!(
                    "HandCash could not reach your backup host to reserve a new wallet ({reason}). Check the connection and try again."
                ));
            }
            HolderWrite::Unsupported => {
                return Err(
                    "Your backup host cannot record which device holds a new wallet.".into(),
                );
            }
        }
    }
    Err("Another device kept reserving the same wallet. Try again.".into())
}

async fn retire_own_requests(
    client: &reqwest::Client,
    messagebox_base: &str,
    root: &SecretKeyBytes,
    identity_key: &str,
    device_id: &str,
    nonces: &[String],
) {
    if nonces.is_empty() {
        return;
    }
    let Some(messages) = list_messages(client, messagebox_base, root, ACCOUNT_HOLDING_BOX).await
    else {
        return;
    };
    let mut ids = Vec::new();
    for m in &messages {
        let Some(body) = m.get("body").and_then(serde_json::Value::as_str) else {
            continue;
        };
        if let Some(HoldingMessage::ReleaseRequest(req)) = parse_holding_message(body, identity_key)
        {
            if req.device_id == device_id && nonces.iter().any(|n| n == &req.nonce) {
                if let Some(id) = message_id_from_listed(m) {
                    ids.push(id);
                }
            }
        }
    }
    if !ids.is_empty() {
        acknowledge_messages(client, messagebox_base, root, ACCOUNT_HOLDING_BOX, &ids).await;
    }
}

async fn take_account_record_from_read(
    client: &reqwest::Client,
    history_base: &str,
    root: &SecretKeyBytes,
    device_id: &str,
    force: bool,
    mut initial_read: Option<(HolderRecord, Option<String>)>,
) -> Result<HolderRecord, String> {
    for _ in 0..=MAX_HOLDING_CONFLICTS {
        let read = match initial_read.take() {
            Some((record, etag)) => HolderRead::Record { record, etag },
            None => read_holder_record(client, history_base, root).await,
        };
        let (seq, condition) = match read {
            HolderRead::Unreachable(reason) => {
                return Err(format!("Could not reach backup host: {reason}"));
            }
            HolderRead::Unsupported => {
                return Err("Your backup host cannot record which device holds a wallet.".into());
            }
            HolderRead::Record { record, etag } => {
                if record.state == "held" && record.device_id == device_id {
                    return Ok(record);
                }
                if record.state == "held" && !force {
                    return Err("Account is still held by another device.".into());
                }
                (record.seq.saturating_add(1), HolderCondition::Replace { etag })
            }
            HolderRead::Absent => {
                if !force {
                    return Err("Account holder record is absent; refusing unforced take.".into());
                }
                (1, HolderCondition::Create)
            }
        };
        match write_holder_record(client, history_base, root, device_id, "held", seq, &condition)
            .await
        {
            HolderWrite::Written(record) => return Ok(record),
            HolderWrite::Conflict => continue,
            HolderWrite::Unsupported => {
                return Err("Your backup host cannot record which device holds a wallet.".into());
            }
            HolderWrite::Unreachable(reason) => {
                return Err(format!("Could not update holder record: {reason}"));
            }
        }
    }
    Err("Another device kept changing this wallet's holder. Try again.".into())
}

async fn release_account_record(
    client: &reqwest::Client,
    history_base: &str,
    root: &SecretKeyBytes,
    device_id: &str,
    local_seq: u64,
) -> Result<LocalHolding, String> {
    for _ in 0..=MAX_HOLDING_CONFLICTS {
        let read = read_holder_record(client, history_base, root).await;
        let (seq, condition) = match read {
            HolderRead::Unreachable(reason) => {
                return Err(format!("Could not reach backup host to release: {reason}"));
            }
            HolderRead::Unsupported => {
                return Err("Backup host does not support holder records.".into());
            }
            HolderRead::Record { record, etag } => {
                if record.seq >= local_seq
                    && !(record.state == "held" && record.device_id == device_id)
                {
                    return Ok(LocalHolding::from_record(&record, device_id));
                }
                (
                    record.seq.max(local_seq).saturating_add(1),
                    HolderCondition::Replace { etag },
                )
            }
            HolderRead::Absent => (local_seq.saturating_add(1), HolderCondition::Create),
        };
        match write_holder_record(
            client,
            history_base,
            root,
            device_id,
            "released",
            seq,
            &condition,
        )
        .await
        {
            HolderWrite::Written(_) => {
                return Ok(LocalHolding::Elsewhere {
                    seq,
                    device_id: None,
                });
            }
            HolderWrite::Conflict => continue,
            HolderWrite::Unsupported => {
                return Err("Backup host does not support holder records.".into());
            }
            HolderWrite::Unreachable(reason) => {
                return Err(format!("Could not publish release record: {reason}"));
            }
        }
    }
    Err("Another device kept changing this wallet's holder during release.".into())
}

async fn release_account_record_with_fallbacks(
    client: &reqwest::Client,
    bases: &[String],
    root: &SecretKeyBytes,
    device_id: &str,
    local_seq: u64,
) -> Result<LocalHolding, String> {
    debug_assert!(!bases.is_empty());
    let mut primary_err: Option<String> = None;
    for (idx, base) in bases.iter().enumerate() {
        let has_next = idx + 1 < bases.len();
        match release_account_record(client, base, root, device_id, local_seq).await {
            Ok(holding) => return Ok(holding),
            Err(err) => {
                let retryable = has_next
                    && (err.starts_with("Could not reach backup host to release:")
                        || err.starts_with("Could not publish release record:")
                        || err.starts_with("Backup host does not support holder records."));
                if !retryable {
                    return Err(err);
                }
                if primary_err.is_none() || idx == 0 {
                    primary_err = Some(err);
                }
            }
        }
    }
    Err(primary_err.unwrap_or_else(|| "Could not reach backup host to release.".into()))
}

async fn read_holder_record_with_fallbacks(
    client: &reqwest::Client,
    bases: &[String],
    preferred_idx: usize,
    root: &SecretKeyBytes,
) -> (HolderRead, usize) {
    debug_assert!(!bases.is_empty());
    let start = preferred_idx.min(bases.len().saturating_sub(1));
    let mut primary_err: Option<(HolderRead, usize)> = None;
    for offset in 0..bases.len() {
        let idx = (start + offset) % bases.len();
        let res = read_holder_record(client, &bases[idx], root).await;
        let should_fallback = offset + 1 < bases.len()
            && matches!(&res, HolderRead::Unreachable(_) | HolderRead::Unsupported);
        if !should_fallback {
            return (res, idx);
        }
        if primary_err.is_none() || idx == 0 {
            primary_err = Some((res, idx));
        }
    }
    primary_err.unwrap_or_else(|| (HolderRead::Unreachable("no backup host configured".into()), 0))
}

async fn take_account_record_with_fallbacks(
    client: &reqwest::Client,
    bases: &[String],
    preferred_idx: usize,
    root: &SecretKeyBytes,
    device_id: &str,
    force: bool,
    mut initial_read: Option<(HolderRecord, Option<String>)>,
) -> Result<(HolderRecord, usize), String> {
    debug_assert!(!bases.is_empty());
    let start = preferred_idx.min(bases.len().saturating_sub(1));
    let mut primary_err: Option<String> = None;
    for offset in 0..bases.len() {
        let idx = (start + offset) % bases.len();
        let has_next = offset + 1 < bases.len();
        let read = initial_read.take();
        match take_account_record_from_read(client, &bases[idx], root, device_id, force, read).await {
            Ok(record) => return Ok((record, idx)),
            Err(err) => {
                let retryable = has_next
                    && (err.starts_with("Could not reach backup host:")
                        || err.starts_with("Could not update holder record:")
                        || err.starts_with("Your backup host cannot record"));
                if !retryable {
                    return Err(err);
                }
                if primary_err.is_none() || idx == 0 {
                    primary_err = Some(err);
                }
            }
        }
    }
    Err(primary_err.unwrap_or_else(|| "Could not reach backup host.".into()))
}

/// Move an account held on another device to this device (BRC-249, `accountMove.ts` + `accountMoveMachine.ts`).
pub async fn move_account_here(services: &AppServices, account_index: u32) -> Result<String, String> {
    if services.is_network_disabled() {
        return Err("Network access is disabled.".into());
    }
    let Some(history_base) = resolved_history_base_url(services) else {
        return Err("Cloud history backup host is not configured (file-only mode).".into());
    };
    let messagebox_base = default_messagebox_base(services);
    move_account_here_with_config(
        services,
        account_index,
        &history_base,
        &messagebox_base,
        RELEASE_ACCEPT_TIMEOUT_MS,
        RELEASE_COMPLETE_TIMEOUT_MS,
        MOVE_POLL_INTERVAL_MS,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn move_account_here_with_config(
    services: &AppServices,
    account_index: u32,
    history_base: &str,
    messagebox_base: &str,
    answer_window_ms: u64,
    release_window_ms: u64,
    poll_interval_ms: u64,
) -> Result<String, String> {
    let mut history_bases: Vec<String> = vec![history_base.to_string()];
    history_bases.extend(direct_brc_cloud_fallback_bases(services, history_base));
    move_account_here_with_bases(
        services,
        account_index,
        &history_bases,
        messagebox_base,
        answer_window_ms,
        release_window_ms,
        poll_interval_ms,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn move_account_here_with_bases(
    services: &AppServices,
    account_index: u32,
    history_bases: &[String],
    messagebox_base: &str,
    answer_window_ms: u64,
    release_window_ms: u64,
    poll_interval_ms: u64,
) -> Result<String, String> {
    let (root, identity_key, master_ik) = {
        let guard = services.session.lock().unwrap_or_else(|e| e.into_inner());
        let active = guard.as_ref().ok_or("Wallet is locked.")?;
        let acc_key = active
            .vault
            .master
            .account_private_key(account_index)
            .map_err(|e| format!("Failed to derive account #{account_index} key: {e}"))?;
        let ik = acc_key
            .public_key_hex()
            .map_err(|e| e.to_string())?
            .to_ascii_lowercase();
        (acc_key, ik, active.vault.record.identity_key.clone())
    };
    let device_id = services.get_or_create_device_id();
    let client = holding_http_client()?;

    let mut sent_nonces: Vec<String> = Vec::new();
    let poll_dur = Duration::from_millis(poll_interval_ms.max(10));
    let answer_dur = Duration::from_millis(answer_window_ms);
    let release_dur = Duration::from_millis(release_window_ms);

    let mut active_base_idx: usize = 0;
    let result: Result<(HolderRecord, bool), String> = async {
        for restart in 0..=MAX_MOVE_RESTARTS {
            // 1. Read authoritative holder.json from backup host (with direct brc-cloud fallback).
            let (read_res, read_idx) =
                read_holder_record_with_fallbacks(&client, history_bases, active_base_idx, &root)
                    .await;
            active_base_idx = read_idx;
            let (asked_seq, expected_holder_device): (u64, Option<String>) = match read_res {
                HolderRead::Unreachable(reason) => {
                    return Err(format!(
                        "Could not reach your backup host to move this wallet: {reason}"
                    ));
                }
                HolderRead::Unsupported => {
                    return Err(
                        "Your backup host cannot record which device holds a wallet.".into(),
                    );
                }
                HolderRead::Record { record, etag }
                    if record.state == "released"
                        || (record.state == "held" && record.device_id == device_id) =>
                {
                    let (taken, _) = take_account_record_with_fallbacks(
                        &client,
                        history_bases,
                        active_base_idx,
                        &root,
                        &device_id,
                        false,
                        Some((record, etag)),
                    )
                    .await?;
                    return Ok((taken, false));
                }
                HolderRead::Record { record, .. } => (record.seq, Some(record.device_id)),
                HolderRead::Absent => (0, None),
            };

            // 2. Ask holder directly over connected peer link first; fall back to BRC-33
            //    account-holding box if no direct peer accepts (fail closed if box send fails).
            let ts = now_ms();
            let req_env = build_signed_release_request(&root, asked_seq, &device_id, ts)?;
            let mut accepted = crate::device_peer::send_direct_release_request(
                services,
                &root,
                &identity_key,
                &req_env,
                expected_holder_device.as_deref(),
            )
            .await
            .is_some_and(|acc| {
                release_accept_matches_holder(
                    &acc,
                    &req_env.nonce,
                    &device_id,
                    expected_holder_device.as_deref(),
                )
            });
            if !accepted {
                let (send_url, headers, body_bytes) =
                    build_release_request_http_request(&root, messagebox_base, &req_env, ts)?;
                let mut req = client
                    .post(&send_url)
                    .header("content-type", "application/json")
                    .header("accept", "application/json");
                for (k, v) in headers {
                    req = req.header(k, v);
                }
                let resp = req.body(body_bytes).send().await.map_err(|e| {
                    format!("Could not deliver release request (move aborted, never forced): {e}")
                })?;
                if !resp.status().is_success() {
                    return Err(format!(
                        "Release request rejected by messagebox (HTTP {}); move not forced.",
                        resp.status().as_u16()
                    ));
                }
                sent_nonces.push(req_env.nonce.clone());
            }

            // 3. Await accept (up to answer_window_ms) while also watching holder.json.
            let mut overtaken = false;
            if !accepted {
                let accept_deadline = Instant::now() + answer_dur;
                loop {
                    if let Some(messages) =
                        list_messages(&client, messagebox_base, &root, ACCOUNT_HOLDING_BOX).await
                    {
                        for m in &messages {
                            let Some(body) = m.get("body").and_then(serde_json::Value::as_str) else {
                                continue;
                            };
                            if let Some(HoldingMessage::ReleaseAccept(acc)) =
                                parse_holding_message(body, &identity_key)
                            {
                                if release_accept_matches_holder(
                                    &acc,
                                    &req_env.nonce,
                                    &device_id,
                                    expected_holder_device.as_deref(),
                                ) {
                                    if let Some(id) = message_id_from_listed(m) {
                                        acknowledge_messages(
                                            &client,
                                            messagebox_base,
                                            &root,
                                            ACCOUNT_HOLDING_BOX,
                                            &[id],
                                        )
                                        .await;
                                    }
                                    accepted = true;
                                    break;
                                }
                            }
                        }
                    }
                    if accepted {
                        break;
                    }
                    let (poll_res, poll_idx) =
                        read_holder_record_with_fallbacks(&client, history_bases, active_base_idx, &root)
                            .await;
                    active_base_idx = poll_idx;
                    match poll_res {
                        HolderRead::Record { record, etag }
                            if record.state == "released"
                                || (record.state == "held" && record.device_id == device_id) =>
                        {
                            let (taken, _) = take_account_record_with_fallbacks(
                                &client,
                                history_bases,
                                active_base_idx,
                                &root,
                                &device_id,
                                false,
                                Some((record, etag)),
                            )
                            .await?;
                            return Ok((taken, false));
                        }
                        HolderRead::Record { record, .. }
                            if record.state == "held" && record.seq > asked_seq =>
                        {
                            overtaken = true;
                            break;
                        }
                        _ => {}
                    }
                    if Instant::now() >= accept_deadline {
                        break;
                    }
                    tokio::time::sleep(poll_dur.min(accept_deadline.saturating_duration_since(Instant::now()))).await;
                }
            }
            if overtaken {
                if restart < MAX_MOVE_RESTARTS {
                    continue;
                }
                return Err("Another device kept moving this wallet. Try again.".into());
            }

            // 4. If accepted, wait up to release_window_ms for holder.json to become released.
            if accepted {
                let release_deadline = Instant::now() + release_dur;
                loop {
                    let (poll_res, poll_idx) =
                        read_holder_record_with_fallbacks(&client, history_bases, active_base_idx, &root)
                            .await;
                    active_base_idx = poll_idx;
                    match poll_res {
                        HolderRead::Record { record, etag }
                            if record.state == "released"
                                || (record.state == "held" && record.device_id == device_id) =>
                        {
                            let (taken, _) = take_account_record_with_fallbacks(
                                &client,
                                history_bases,
                                active_base_idx,
                                &root,
                                &device_id,
                                false,
                                Some((record, etag)),
                            )
                            .await?;
                            return Ok((taken, false));
                        }
                        HolderRead::Record { record, .. }
                            if record.state == "held" && record.seq > asked_seq =>
                        {
                            overtaken = true;
                            break;
                        }
                        _ => {}
                    }
                    if Instant::now() >= release_deadline {
                        break;
                    }
                    tokio::time::sleep(poll_dur.min(release_deadline.saturating_duration_since(Instant::now()))).await;
                }
                if overtaken {
                    if restart < MAX_MOVE_RESTARTS {
                        continue;
                    }
                    return Err("Another device kept moving this wallet. Try again.".into());
                }
            }

            // 5. Holder offline (no accept within answer window) or stalled past release window: force take.
            let (taken, _) = take_account_record_with_fallbacks(
                &client,
                history_bases,
                active_base_idx,
                &root,
                &device_id,
                true,
                None,
            )
            .await?;
            return Ok((taken, true));
        }
        Err("Another device kept moving this wallet. Try again.".into())
    }
    .await;

    // Always retire our own release-request(s) from the holding box.
    retire_own_requests(
        &client,
        messagebox_base,
        &root,
        &identity_key,
        &device_id,
        &sent_nonces,
    )
    .await;

    let (taken, forced) = result?;
    let holder_key = format!("handcash.holding.v1.{account_index}");
    let raw = serde_json::to_string(&taken).map_err(|e| e.to_string())?;
    services.durable.try_set(&holder_key, &raw, false)?;
    set_local_holding(
        services,
        &master_ik,
        account_index,
        &identity_key,
        &LocalHolding::Here { seq: taken.seq },
    );
    // Clear any stale pre-move hydration marker so arriving history is always merged.
    if let Some(chain) = services
        .session
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|a| a.vault.record.chain.clone()))
    {
        let acct_id = format!("{chain}:{identity_key}");
        services.clear_account_hydrated(&acct_id);
    }
    services.host_log.append(
        "info",
        "account-holding",
        &format!(
            "moved a{account_index} here seq={}{}",
            taken.seq,
            if forced { " (forced)" } else { "" }
        ),
    );
    Ok(format!("Moved account #{account_index} to this device"))
}

/// Reconcile local `vault-accounts` holding state against remote `holder.json` records
/// (`src/wallet/vaultAccountHolding.ts:checkVaultAccountHoldings`).
pub async fn reconcile_vault_holdings(services: &AppServices) {
    if services.is_network_disabled() {
        return;
    }
    let Some(history_base) = resolved_history_base_url(services) else {
        return;
    };
    reconcile_vault_holdings_with_url(services, &history_base, None).await;
}

/// Shared spend guard combining local BRC-249 holding refusal check with gap-checked
/// remote freshness (`ensure_holding_fresh`). Never prompts the user.
pub async fn ensure_send_allowed(services: &AppServices) -> Result<(), String> {
    if let Some(refusal) = services.active_account_spend_refusal() {
        return Err(refusal);
    }
    ensure_holding_fresh(services).await
}

/// Synchronous wrapper around [`ensure_send_allowed`] safe to call from both
/// Tokio runtime threads and plain OS threads.
pub fn ensure_send_allowed_sync(services: &AppServices) -> Result<(), String> {
    if let Some(refusal) = services.active_account_spend_refusal() {
        return Err(refusal);
    }
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::scope(|s| {
            s.spawn(|| {
                services
                    .engine
                    .runtime_handle()
                    .block_on(ensure_holding_fresh(services))
            })
            .join()
            .map_err(|_| "Holding guard check failed unexpectedly.".to_string())?
        })
    } else {
        services
            .engine
            .runtime_handle()
            .block_on(ensure_holding_fresh(services))
    }
}

/// Fail closed when a broadcast verdict is `ProvenRejected`; `None` and other verdicts pass.
pub fn reject_if_proven_rejected(
    verdict: Option<&handcash_net::BroadcastVerdict>,
    label: &str,
) -> Result<(), String> {
    if let Some(handcash_net::BroadcastVerdict::ProvenRejected { reason, .. }) = verdict {
        return Err(format!("{label} broadcast rejected: {reason}"));
    }
    Ok(())
}

/// BRC-249 spend-path freshness guard (`src/wallet/accountMove.ts:ensureHoldingFresh`).
/// Reads the active account's `holder.json` at most once per freshness gap, updates local
/// holding, fails closed if held elsewhere, and marks `HoldingFreshness` checked when held
/// here (including when the backup host is unreachable or unsupported, per AGENTS.md).
pub async fn ensure_holding_fresh(services: &AppServices) -> Result<(), String> {
    let history_base = resolved_history_base_url(services).unwrap_or_default();
    ensure_holding_fresh_with_url(services, &history_base).await
}

pub async fn ensure_holding_fresh_with_url(
    services: &AppServices,
    history_base: &str,
) -> Result<(), String> {
    let (account_id, generation, account_index, master_ik) = {
        let guard = services.session.lock().unwrap_or_else(|e| e.into_inner());
        let active = guard
            .as_ref()
            .ok_or_else(|| "Unlock your wallet first.".to_string())?;
        (
            active.summary.account_id.clone(),
            active.summary.generation,
            active.summary.account_index,
            active.vault.record.identity_key.clone(),
        )
    };

    if services
        .engine
        .holding_needs_check_for(&account_id, generation)
    {
        reconcile_vault_holdings_with_url(services, history_base, Some(&[account_index])).await;
    }

    match read_local_holding(services, &master_ik, account_index) {
        LocalHolding::Here { .. } => {
            if services
                .engine
                .holding_needs_check_for(&account_id, generation)
            {
                services.engine.record_holding_checked_for(
                    &account_id,
                    generation,
                    now_ms() as u64,
                );
            }
            Ok(())
        }
        LocalHolding::Elsewhere { .. } => Err(
            "This account is held on another device. Move it here before spending.".into(),
        ),
    }
}

pub async fn reconcile_vault_holdings_with_url(
    services: &AppServices,
    history_base: &str,
    only_indices: Option<&[u32]>,
) {
    if services.is_network_disabled() || history_base.trim().is_empty() {
        return;
    }
    // On full reconciliation (unlock / periodic watch, never single-index spend-path checks),
    // probe for additional accounts spun up on other devices so they appear immediately.
    if only_indices.is_none() {
        let _ = discover_vault_accounts_with_url(services, history_base, true).await;
    }
    let rows = services.list_vault_accounts();
    let indices_to_check: Vec<u32> = match only_indices {
        Some(filter) => filter.to_vec(),
        None => rows.into_iter().map(|r| r.index).collect(),
    };
    let (master_ik, active_account_id, active_generation, active_index, accounts) = {
        let guard = services.session.lock().unwrap_or_else(|e| e.into_inner());
        let Some(active) = guard.as_ref() else {
            return;
        };
        let master_ik = active.vault.record.identity_key.clone();
        let active_account_id = active.summary.account_id.clone();
        let active_generation = active.summary.generation;
        let active_index = active.summary.account_index;
        let mut list = Vec::new();
        for index in indices_to_check {
            if let Ok(key) = active.vault.master.account_private_key(index) {
                if let Ok(ik) = key.public_key_hex() {
                    list.push((index, ik.to_ascii_lowercase(), key));
                }
            }
        }
        (master_ik, active_account_id, active_generation, active_index, list)
    };
    let device_id = services.get_or_create_device_id();
    let Ok(client) = holding_http_client() else {
        return;
    };
    let takeover = read_vault_takeover(services, &master_ik);
    let mut any_incomplete = false;
    for (index, ik, key) in accounts {
        let mut settled = false;
        let mut is_here_after = false;
        for _ in 0..=MAX_HOLDING_CONFLICTS {
            let local = read_local_holding(services, &master_ik, index);
            is_here_after = local.is_here();
            let read = read_holder_record(client, history_base, &key).await;
            // History-before-handover: a takeover install claims a wallet held by another
            // device only once this account's local history is restored/hydrated.
            if takeover && local.is_here() {
                if let HolderRead::Record { ref record, .. } = read {
                    let mine = record.state == "held" && record.device_id == device_id;
                    let history_ready = index == active_index && services.has_persisted_local_state();
                    if !mine && !history_ready {
                        any_incomplete = true;
                        break;
                    }
                }
            }
            match decide_holding_step(&local, &read, &device_id, takeover) {
                HoldingStep::Keep => {
                    if matches!(read, HolderRead::Unreachable(_) | HolderRead::Unsupported) {
                        any_incomplete = true;
                    } else {
                        settled = true;
                    }
                    break;
                }
                HoldingStep::Adopt(next) => {
                    is_here_after = next.is_here();
                    set_local_holding(services, &master_ik, index, &ik, &next);
                    settled = true;
                    break;
                }
                HoldingStep::Publish { seq, condition } => {
                    match write_holder_record(
                        client,
                        history_base,
                        &key,
                        &device_id,
                        "held",
                        seq,
                        &condition,
                    )
                    .await
                    {
                        HolderWrite::Written(rec) => {
                            set_local_holding(
                                services,
                                &master_ik,
                                index,
                                &ik,
                                &LocalHolding::Here { seq: rec.seq },
                            );
                            is_here_after = true;
                            settled = true;
                            break;
                        }
                        HolderWrite::Conflict => continue,
                        HolderWrite::Unsupported | HolderWrite::Unreachable(_) => {
                            any_incomplete = true;
                            break;
                        }
                    }
                }
            }
        }
        if !settled {
            any_incomplete = true;
        }
        if index == active_index && is_here_after {
            services.engine.record_holding_checked_for(
                &active_account_id,
                active_generation,
                now_ms().max(0) as u64,
            );
        }
    }
    if takeover && !any_incomplete && only_indices.is_none() {
        clear_vault_takeover_if_discovered(services, &master_ik);
    }
    // Immediately drain any newly enqueued displaced-holder handovers on full reconciliation.
    // Single-index spend-path gap checks (`ensure_holding_fresh`) perform only the one record read.
    if only_indices.is_none() {
        let mbox_base = default_messagebox_base(services);
        flush_pending_handovers_with_urls(services, history_base, &mbox_base).await;
    }
}

/// Poll `account-holding` once for every locally held account and answer valid `release-request`s
/// automatically (`src/wallet/accountMove.ts:serveHoldingChannel`).
pub async fn serve_holding_channels_once(services: &AppServices) {
    if services.is_network_disabled() {
        return;
    }
    let Some(history_base) = resolved_history_base_url(services) else {
        return;
    };
    let messagebox_base = default_messagebox_base(services);
    serve_holding_channels_with_urls(services, &history_base, &messagebox_base).await;
}

pub async fn serve_holding_channels_with_urls(
    services: &AppServices,
    history_base: &str,
    messagebox_base: &str,
) {
    if services.is_network_disabled() || history_base.trim().is_empty() {
        return;
    }
    // Drive HoldingFreshness from real holding-service ticks so >15 s pauses
    // trigger FreshnessGap::ServePause and force a fresh holder.json check.
    let _ = services.engine.record_holding_serve_tick(now_ms().max(0) as u64);
    // Retry any pending displaced-holder handovers on every serve tick.
    flush_pending_handovers_with_urls(services, history_base, messagebox_base).await;
    let rows = services.list_vault_accounts();
    let (master_ik, active_index, held_accounts) = {
        let guard = services.session.lock().unwrap_or_else(|e| e.into_inner());
        let Some(active) = guard.as_ref() else {
            return;
        };
        let master_ik = active.vault.record.identity_key.clone();
        let active_idx = active.summary.account_index;
        let mut held = Vec::new();
        for row in rows {
            if !row.held_here {
                continue;
            }
            if let Ok(key) = active.vault.master.account_private_key(row.index) {
                if let Ok(ik) = key.public_key_hex() {
                    held.push((row.index, ik.to_ascii_lowercase(), key));
                }
            }
        }
        // Serve the active account first, then every other locally held account.
        held.sort_by_key(|(idx, _, _)| if *idx == active_idx { 0 } else { 1 });
        (master_ik, active_idx, held)
    };
    if held_accounts.is_empty() {
        return;
    }
    let device_id = services.get_or_create_device_id();
    let Ok(client) = holding_http_client() else {
        return;
    };

    for (index, ik, key) in held_accounts {
        let local = read_local_holding(services, &master_ik, index);
        if !local.is_here() {
            continue;
        }
        let Some(messages) = list_messages(&client, messagebox_base, &key, ACCOUNT_HOLDING_BOX).await
        else {
            continue;
        };
        // Merge any complete BRC-249 handover parts from displaced devices before reading release requests.
        let handover_msg_ids = receive_handovers_for_account(
            services,
            &client,
            messagebox_base,
            &key,
            &ik,
            &device_id,
            index == active_index,
            &messages,
        )
        .await;
        let now = now_ms();
        let mut consumed: Vec<String> = Vec::new();
        let mut accepted: Option<(String, ReleaseRequestEnvelope)> = None;
        let mut needs_recheck = false;
        for m in &messages {
            let msg_id = message_id_from_listed(m);
            if msg_id.as_deref().is_some_and(|id| handover_msg_ids.contains(id)) {
                continue;
            }
            let Some(body) = m.get("body").and_then(serde_json::Value::as_str) else {
                continue;
            };
            let Some(HoldingMessage::ReleaseRequest(req)) = parse_holding_message(body, &ik) else {
                continue;
            };
            if req.device_id == device_id {
                if now - req.at > REQUEST_MAX_AGE_MS {
                    if let Some(id) = msg_id {
                        consumed.push(id);
                    }
                }
                continue;
            }
            if services.is_device_revoked(&req.device_id) {
                services.host_log.append(
                    "warn",
                    "account-holding",
                    &format!(
                        "dropped release-request for a{index} from revoked device {}",
                        &req.device_id[..req.device_id.len().min(8)]
                    ),
                );
                if let Some(id) = msg_id {
                    consumed.push(id);
                }
                continue;
            }
            match decide_request_answer(&req, &local, now) {
                RequestAnswer::Accept => {
                    if let Some(id) = msg_id {
                        if accepted.is_none() {
                            accepted = Some((id, req));
                        } else {
                            consumed.push(id);
                        }
                    }
                }
                RequestAnswer::DropOvertaken | RequestAnswer::DropExpired => {
                    if let Some(id) = msg_id {
                        consumed.push(id);
                    }
                }
                RequestAnswer::LeaveNewerRecord => {
                    needs_recheck = true;
                }
                RequestAnswer::LeaveNotHolder => {}
            }
        }

        if needs_recheck {
            reconcile_vault_holdings_with_url(services, history_base, Some(&[index])).await;
        }

        let Some((accepted_id, req)) = accepted else {
            if !consumed.is_empty() {
                acknowledge_messages(&client, messagebox_base, &key, ACCOUNT_HOLDING_BOX, &consumed)
                    .await;
            }
            continue;
        };

        // 1. Send signed release-accept immediately so mover enters awaitingRelease.
        let Ok(acc_env) = build_signed_release_accept(&key, &device_id, &req.nonce, now_ms())
        else {
            continue;
        };
        let Ok(acc_body) = serde_json::to_string(&acc_env) else {
            continue;
        };
        if !send_message(&client, messagebox_base, &key, &ik, ACCOUNT_HOLDING_BOX, &acc_body).await
        {
            continue;
        }
        consumed.push(accepted_id);
        acknowledge_messages(&client, messagebox_base, &key, ACCOUNT_HOLDING_BOX, &consumed).await;

        // 2. Flush backup (if active) and publish holder.json state="released".
        complete_accepted_release_with_client(
            services,
            &client,
            history_base,
            &master_ik,
            index,
            &ik,
            &key,
            &device_id,
            &req.device_id,
            local.seq(),
            index == active_index,
        )
        .await;
    }
}

/// Complete an already-accepted release (called from both direct peer link and box serve).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn complete_accepted_release(
    services: &AppServices,
    master_ik: &str,
    index: u32,
    ik: &str,
    key: &SecretKeyBytes,
    device_id: &str,
    requester_device_id: &str,
    local_seq: u64,
    is_active: bool,
) {
    if services.is_network_disabled() {
        return;
    }
    let Some(history_base) = resolved_history_base_url(services) else {
        return;
    };
    let Ok(client) = holding_http_client() else {
        return;
    };
    complete_accepted_release_with_client(
        services,
        client,
        &history_base,
        master_ik,
        index,
        ik,
        key,
        device_id,
        requester_device_id,
        local_seq,
        is_active,
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
async fn complete_accepted_release_with_client(
    services: &AppServices,
    client: &reqwest::Client,
    history_base: &str,
    master_ik: &str,
    index: u32,
    ik: &str,
    key: &SecretKeyBytes,
    device_id: &str,
    requester_device_id: &str,
    local_seq: u64,
    is_active: bool,
) {
    if is_active {
        // Strictly verify that the active session still matches the specific released account
        // `(index, ik)` before exporting and uploading (`HC-S19-02`) — never flush whichever
        // account happens to be active if the user switched accounts mid-release.
        let target_ctx = {
            let guard = services.session.lock().unwrap_or_else(|e| e.into_inner());
            guard.as_ref().and_then(|active| {
                if active.summary.account_index == index
                    && active.summary.identity_key.eq_ignore_ascii_case(ik)
                {
                    Some((
                        active.summary.account_id.clone(),
                        active.summary.generation,
                        active.summary.chain.clone(),
                    ))
                } else {
                    None
                }
            })
        };
        let Some((acct_id, generation, chain)) = target_ctx else {
            services.host_log.append(
                "warn",
                "account-holding",
                &format!("blocking release a{index}: active account changed before flush"),
            );
            return;
        };
        let brc38_json = match services.engine.export_brc38(&acct_id, generation).await {
            Ok(j) => j,
            Err(err) => {
                services.host_log.append(
                    "warn",
                    "account-holding",
                    &format!("blocking release a{index}: BRC-38 export failed: {err}"),
                );
                return;
            }
        };
        let secret = match crate::state::history_crypto_secret(&encode_hex(key.as_bytes())) {
            Ok(s) => s,
            Err(err) => {
                services.host_log.append(
                    "warn",
                    "account-holding",
                    &format!("blocking release a{index}: history secret derivation failed: {err}"),
                );
                return;
            }
        };
        let bytes = match services.engine.encrypt_brc39_async(brc38_json, secret).await {
            Ok(b) => b,
            Err(err) => {
                services.host_log.append(
                    "warn",
                    "account-holding",
                    &format!("blocking release a{index}: BRC-39 encryption failed: {err}"),
                );
                return;
            }
        };
        if let Err(err) = upload_brc39_cloud_for_account_with_base(
            services,
            history_base,
            key,
            ik,
            &acct_id,
            generation,
            master_ik,
            index,
            &chain,
            &bytes,
            true,
            false,
        )        .await
        {
            services.host_log.append(
                "warn",
                "account-holding",
                &format!("blocking release a{index}: flush upload failed: {err}"),
            );
            return;
        }
        let _ = crate::account_metadata::sync_account_metadata_with_base(
            &services.durable, history_base, &chain, index, key, ik,
        ).await;
    }
    let mut release_bases: Vec<String> = vec![history_base.to_string()];
    release_bases.extend(direct_brc_cloud_fallback_bases(services, history_base));
    match release_account_record_with_fallbacks(client, &release_bases, key, device_id, local_seq)
        .await
    {
        Ok(next_holding) => {
            set_local_holding(services, master_ik, index, ik, &next_holding);
            services.host_log.append(
                "info",
                "account-holding",
                &format!(
                    "released a{index} to {} seq={}",
                    &requester_device_id[..requester_device_id.len().min(8)],
                    next_holding.seq()
                ),
            );
        }
        Err(err) => {
            services.host_log.append(
                "warn",
                "account-holding",
                &format!("release a{index} after accept failed: {err}"),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Custody & Notice Journal Parity (`custodyJournal.ts`, `noticeJournal.ts`, `journalReplica.ts`)
// ---------------------------------------------------------------------------

const CUSTODY_JOURNAL_PREFIX: &str = "handcash.custody-journal.v1.";
const NOTICE_JOURNAL_PREFIX: &str = "handcash.notice-journal.v1.";
const CUSTODY_JOURNAL_OBJECT: &str = "custody.journal";
const NOTICE_JOURNAL_OBJECT: &str = "notices.journal";
const CUSTODY_JOURNAL_INFO: &str = "handcash-custody-journal-v1";
const NOTICE_JOURNAL_INFO: &str = "handcash-notice-journal-v1";
const HANDOVER_PENDING_KEY: &str = "handcash.account-handover.pending.v1";
pub const HANDOVER_PART_CHARS: usize = 150_000;
pub const HANDOVER_MAX_PARTS: usize = 40;
const JOURNAL_CAS_ATTEMPTS: usize = 3;
const JOURNAL_MEDIA: &str = "application/json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SealedJournal {
    pub v: u32,
    pub identity_key: String,
    pub root: String,
    pub iv: String,
    pub ciphertext: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JournalSyncOutcome {
    pub pulled: usize,
    pub pushed: bool,
    pub root: String,
}

fn canonical_json_key(v: &serde_json::Value) -> String {
    fn normalize(val: &serde_json::Value) -> serde_json::Value {
        match val {
            serde_json::Value::Object(map) => {
                let mut sorted: BTreeMap<String, serde_json::Value> = BTreeMap::new();
                for (k, v) in map {
                    sorted.insert(k.clone(), normalize(v));
                }
                let mut out = serde_json::Map::new();
                for (k, v) in sorted {
                    out.insert(k, v);
                }
                serde_json::Value::Object(out)
            }
            serde_json::Value::Array(arr) => {
                serde_json::Value::Array(arr.iter().map(normalize).collect())
            }
            other => other.clone(),
        }
    }
    serde_json::to_string(&normalize(v)).unwrap_or_default()
}

fn journal_entries_root(entries: &[serde_json::Value]) -> String {
    let mut ids: Vec<String> = entries
        .iter()
        .map(|e| encode_hex(&sha256(canonical_json_key(e).as_bytes())))
        .collect();
    ids.sort();
    ids.dedup();
    let joined = ids.concat();
    encode_hex(&sha256(joined.as_bytes()))
}

fn custody_journal_key(chain: &str, identity_key: &str) -> String {
    format!(
        "{CUSTODY_JOURNAL_PREFIX}{}.{}",
        chain.trim().to_ascii_lowercase(),
        identity_key.trim().to_ascii_lowercase()
    )
}

fn notice_journal_key(chain: &str, identity_key: &str) -> String {
    format!(
        "{NOTICE_JOURNAL_PREFIX}{}.{}",
        chain.trim().to_ascii_lowercase(),
        identity_key.trim().to_ascii_lowercase()
    )
}

pub fn custody_journal_entries(
    services: &AppServices,
    chain: &str,
    identity_key: &str,
) -> Vec<serde_json::Value> {
    services
        .durable
        .get(&custody_journal_key(chain, identity_key))
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|v| v.get("e").and_then(serde_json::Value::as_array).cloned())
        .unwrap_or_default()
}

pub fn custody_journal_root(services: &AppServices, chain: &str, identity_key: &str) -> String {
    journal_entries_root(&custody_journal_entries(services, chain, identity_key))
}

/// Union `incoming` custody entries into the local grow-only custody journal atomically.
pub fn append_custody_entries(
    services: &AppServices,
    chain: &str,
    identity_key: &str,
    incoming: &[serde_json::Value],
) -> usize {
    if incoming.is_empty() {
        return 0;
    }
    let key = custody_journal_key(chain, identity_key);
    services
        .durable
        .update_with(&key, |current| {
            let mut entries = match current {
                Some(ref raw) => serde_json::from_str::<serde_json::Value>(raw)
                    .map_err(|e| format!("corrupt custody journal: {e}"))?
                    .get("e")
                    .and_then(serde_json::Value::as_array)
                    .cloned()
                    .unwrap_or_default(),
                None => Vec::new(),
            };
            let mut seen: HashSet<String> = entries.iter().map(canonical_json_key).collect();
            let mut added = 0usize;
            for raw in incoming {
                if !raw.is_object() {
                    continue;
                }
                let k = canonical_json_key(raw);
                if seen.insert(k) {
                    entries.push(raw.clone());
                    added += 1;
                }
            }
            if added == 0 {
                return Ok((current, 0));
            }
            let doc = json!({ "v": 1, "e": entries });
            let encoded = serde_json::to_string(&doc).map_err(|e| e.to_string())?;
            Ok((Some(encoded), added))
        })
        .unwrap_or(0)
}

pub fn notice_journal_entries(
    services: &AppServices,
    chain: &str,
    identity_key: &str,
) -> Vec<serde_json::Value> {
    services
        .durable
        .get(&notice_journal_key(chain, identity_key))
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|v| v.get("e").and_then(serde_json::Value::as_array).cloned())
        .unwrap_or_default()
}

pub fn notice_journal_root(services: &AppServices, chain: &str, identity_key: &str) -> String {
    journal_entries_root(&notice_journal_entries(services, chain, identity_key))
}

/// Union `incoming` notice entries atomically; `done` tombstones supersede and drop matching `owed` entries.
pub fn append_notice_entries(
    services: &AppServices,
    chain: &str,
    identity_key: &str,
    incoming: &[serde_json::Value],
) -> usize {
    if incoming.is_empty() {
        return 0;
    }
    let key = notice_journal_key(chain, identity_key);
    services
        .durable
        .update_with(&key, |current| {
            let existing = match current {
                Some(ref raw) => serde_json::from_str::<serde_json::Value>(raw)
                    .map_err(|e| format!("corrupt notice journal: {e}"))?
                    .get("e")
                    .and_then(serde_json::Value::as_array)
                    .cloned()
                    .unwrap_or_default(),
                None => Vec::new(),
            };
            let mut by_op: BTreeMap<String, serde_json::Value> = BTreeMap::new();
            let mut done_ops: HashSet<String> = HashSet::new();
            for e in existing {
                let Some(op) = e.get("op").and_then(serde_json::Value::as_str).map(str::to_ascii_lowercase) else {
                    continue;
                };
                let kind = e.get("k").and_then(serde_json::Value::as_str).unwrap_or("");
                if kind == "done" {
                    done_ops.insert(op.clone());
                    by_op.insert(op, json!({ "k": "done", "op": e["op"] }));
                } else if kind == "owed" && !done_ops.contains(&op) {
                    by_op.insert(op, e);
                }
            }
            let mut added = 0usize;
            for raw in incoming {
                let Some(op) = raw.get("op").and_then(serde_json::Value::as_str).map(str::to_ascii_lowercase) else {
                    continue;
                };
                let kind = raw.get("k").and_then(serde_json::Value::as_str).unwrap_or("");
                if kind == "done" {
                    if done_ops.insert(op.clone()) {
                        by_op.insert(op.clone(), json!({ "k": "done", "op": op }));
                        added += 1;
                    }
                } else if kind == "owed" && !done_ops.contains(&op) && !by_op.contains_key(&op) {
                    by_op.insert(op, raw.clone());
                    added += 1;
                }
            }
            if added == 0 {
                return Ok((current, 0));
            }
            let entries: Vec<serde_json::Value> = by_op.into_values().collect();
            let doc = json!({ "v": 1, "e": entries });
            let encoded = serde_json::to_string(&doc).map_err(|e| e.to_string())?;
            Ok((Some(encoded), added))
        })
        .unwrap_or(0)
}

/// Mark an owed BRC-29 payment/item notice settled (`done`) in the notice journal (`HC-S19-04`).
pub fn settle_journal_notice(
    services: &AppServices,
    chain: &str,
    identity_key: &str,
    txid: &str,
    vout: u32,
) -> bool {
    let op = format!("{}.{vout}", txid.trim().to_ascii_lowercase());
    append_notice_entries(services, chain, identity_key, &[json!({ "k": "done", "op": op })]) > 0
}

/// Record an owed BRC-29 payment notice (write-ahead of broadcast).
#[allow(clippy::too_many_arguments)]
pub fn journal_owed_notice(
    services: &AppServices,
    chain: &str,
    identity_key: &str,
    txid: &str,
    vout: u32,
    satoshis: u64,
    payee: &str,
    prefix: &str,
    suffix: &str,
    atomic_beef_b64: Option<&str>,
) -> bool {
    journal_owed_notice_typed(
        services,
        chain,
        identity_key,
        txid,
        vout,
        satoshis,
        payee,
        prefix,
        suffix,
        atomic_beef_b64,
        None,
    )
}

/// Record an owed outbound notice with an explicit asset `kind` (e.g. `"bsv"` or `"1sat"`)
/// so orphan recovery does not need to guess from `satoshis == 1`.
#[allow(clippy::too_many_arguments)]
pub fn journal_owed_notice_typed(
    services: &AppServices,
    chain: &str,
    identity_key: &str,
    txid: &str,
    vout: u32,
    satoshis: u64,
    payee: &str,
    prefix: &str,
    suffix: &str,
    atomic_beef_b64: Option<&str>,
    kind: Option<&str>,
) -> bool {
    let op = format!("{txid}.{vout}", txid = txid.trim().to_ascii_lowercase());
    let mut obj = serde_json::Map::new();
    obj.insert("k".into(), json!("owed"));
    obj.insert("op".into(), json!(op));
    obj.insert("sats".into(), json!(satoshis));
    obj.insert("payee".into(), json!(payee));
    obj.insert("prefix".into(), json!(prefix));
    obj.insert("suffix".into(), json!(suffix));
    if let Some(kind_str) = kind.map(str::trim).filter(|s| !s.is_empty()) {
        obj.insert("assetKind".into(), json!(kind_str));
    }
    if let Some(beef) = atomic_beef_b64 {
        if !beef.is_empty() && beef.len() <= 200_000 {
            obj.insert("beef".into(), json!(beef));
        }
    }
    append_notice_entries(services, chain, identity_key, &[serde_json::Value::Object(obj)]) > 0
}

/// Tombstone all journaled notices for `txids` atomically (voided at displaced-holder handover).
/// Returns how many journaled notices these transactions had (owed or already done).
pub fn void_journal_notices(
    services: &AppServices,
    chain: &str,
    identity_key: &str,
    txids: &[String],
) -> usize {
    if txids.is_empty() {
        return 0;
    }
    let id_set: HashSet<String> = txids
        .iter()
        .map(|t| t.trim().to_ascii_lowercase())
        .collect();
    let key = notice_journal_key(chain, identity_key);
    services
        .durable
        .update_with(&key, |current| {
            let Some(ref raw) = current else {
                return Ok((None, 0));
            };
            let existing = serde_json::from_str::<serde_json::Value>(raw)
                .map_err(|e| format!("corrupt notice journal: {e}"))?
                .get("e")
                .and_then(serde_json::Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut by_op: BTreeMap<String, serde_json::Value> = BTreeMap::new();
            let mut done_ops: HashSet<String> = HashSet::new();
            let mut matched_ops: HashSet<String> = HashSet::new();
            let mut mutated = false;
            for e in existing {
                let Some(op_raw) = e.get("op").and_then(serde_json::Value::as_str) else {
                    continue;
                };
                let op = op_raw.to_ascii_lowercase();
                let tx_part = op.split('.').next().unwrap_or("");
                let kind = e.get("k").and_then(serde_json::Value::as_str).unwrap_or("");
                let matches_tx = id_set.contains(tx_part);
                if matches_tx {
                    matched_ops.insert(op.clone());
                }
                if kind == "done" || (matches_tx && kind == "owed") {
                    if matches_tx && kind == "owed" {
                        mutated = true;
                    }
                    done_ops.insert(op.clone());
                    by_op.insert(op.clone(), json!({ "k": "done", "op": op }));
                } else if kind == "owed" && !done_ops.contains(&op) {
                    by_op.insert(op, e);
                }
            }
            if !mutated {
                return Ok((current, matched_ops.len()));
            }
            let entries: Vec<serde_json::Value> = by_op.into_values().collect();
            let doc = json!({ "v": 1, "e": entries });
            let encoded = serde_json::to_string(&doc).map_err(|e| e.to_string())?;
            Ok((Some(encoded), matched_ops.len()))
        })
        .unwrap_or(0)
}

pub fn notice_journal_settled(
    services: &AppServices,
    chain: &str,
    identity_key: &str,
    txid: &str,
    vout: u32,
) -> bool {
    let target = format!("{}.{vout}", txid.trim().to_ascii_lowercase());
    notice_journal_entries(services, chain, identity_key)
        .into_iter()
        .any(|e| {
            e.get("k").and_then(serde_json::Value::as_str) == Some("done")
                && e.get("op")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|op| op.eq_ignore_ascii_case(&target))
        })
}

fn derive_journal_aes_key(
    info: &str,
    root_key: &SecretKeyBytes,
    identity_key: &str,
) -> Result<[u8; 32], String> {
    let hk = Hkdf::<Sha256>::new(Some(identity_key.as_bytes()), root_key.as_bytes());
    let mut out = [0u8; 32];
    hk.expand(info.as_bytes(), &mut out)
        .map_err(|_| "HKDF expand failed".to_string())?;
    Ok(out)
}

/// Seal a grow-only journal with AES-256-GCM under HKDF(account root key), wire-compatible
/// with `src/wallet/journalReplica.ts`.
pub fn seal_journal(
    info: &str,
    root_key: &SecretKeyBytes,
    identity_key: &str,
    root: &str,
    entries: &[serde_json::Value],
) -> Result<SealedJournal, String> {
    let key_bytes = derive_journal_aes_key(info, root_key, identity_key)?;
    let cipher = Aes256Gcm::new_from_slice(&key_bytes).map_err(|e| e.to_string())?;
    let mut iv = [0u8; 12];
    SystemRandom::new()
        .fill(&mut iv)
        .map_err(|_| "RNG failure".to_string())?;
    let plain = serde_json::to_vec(&json!({ "v": 1, "e": entries })).map_err(|e| e.to_string())?;
    let ct = cipher
        .encrypt(Nonce::from_slice(&iv), plain.as_slice())
        .map_err(|_| "AES-GCM encrypt failed".to_string())?;
    Ok(SealedJournal {
        v: 1,
        identity_key: identity_key.to_string(),
        root: root.to_string(),
        iv: BASE64.encode(iv),
        ciphertext: BASE64.encode(ct),
    })
}

/// Open a sealed journal object; fails closed on wrong identity or tampered ciphertext.
pub fn open_journal(
    info: &str,
    root_key: &SecretKeyBytes,
    identity_key: &str,
    sealed: &SealedJournal,
) -> Result<Vec<serde_json::Value>, String> {
    crate::native_services::check_version_compat(1, 1, sealed.v as u64, None)
        .map_err(|e| e.message("sync journal"))?;
    if !sealed.identity_key.eq_ignore_ascii_case(identity_key) {
        return Err("journal belongs to another identity".into());
    }
    let key_bytes = derive_journal_aes_key(info, root_key, identity_key)?;
    let cipher = Aes256Gcm::new_from_slice(&key_bytes).map_err(|e| e.to_string())?;
    let iv = BASE64
        .decode(&sealed.iv)
        .map_err(|e| format!("invalid journal iv: {e}"))?;
    if iv.len() != 12 {
        return Err("invalid journal iv length".into());
    }
    let ct = BASE64
        .decode(&sealed.ciphertext)
        .map_err(|e| format!("invalid journal ciphertext: {e}"))?;
    let plain = cipher
        .decrypt(Nonce::from_slice(&iv), ct.as_slice())
        .map_err(|_| "journal decrypt failed".to_string())?;
    let body: serde_json::Value =
        serde_json::from_slice(&plain).map_err(|e| format!("invalid journal json: {e}"))?;
    Ok(body
        .get("e")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default())
}

fn journal_object_url(base_url: &str, identity_key: &str, object: &str) -> String {
    format!(
        "{}/v1/wallets/{}/{object}",
        base_url.trim_end_matches('/'),
        identity_key.trim().to_ascii_lowercase()
    )
}

#[allow(clippy::too_many_arguments)]
async fn sync_grow_only_journal_with_base(
    services: &AppServices,
    history_base: &str,
    chain: &str,
    key: &SecretKeyBytes,
    identity_key: &str,
    object: &str,
    info: &str,
    is_notice: bool,
) -> Result<JournalSyncOutcome, String> {
    let ik = identity_key.trim().to_ascii_lowercase();
    let url = journal_object_url(history_base, &ik, object);
    let client = shared_http_client()?;
    let mut total_pulled = 0usize;
    for _ in 0..JOURNAL_CAS_ATTEMPTS {
        let get_headers =
            signed_identity_request_headers(key, "history", "GET", &url, "", &[], now_ms(), "", "", "")?;
        let mut get_req = client.get(&url).timeout(Duration::from_secs(10));
        for (k, v) in get_headers {
            get_req = get_req.header(k, v);
        }
        let resp = get_req
            .send()
            .await
            .map_err(|e| format!("journal GET failed: {e}"))?;
        let status = resp.status().as_u16();
        let (remote_etag, remote_root) = if status == 404 {
            (None, None)
        } else if resp.status().is_success() {
            let etag = resp
                .headers()
                .get("etag")
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let sealed: SealedJournal = resp
                .json()
                .await
                .map_err(|e| format!("journal parse failed: {e}"))?;
            let remote_entries = open_journal(info, key, &ik, &sealed)?;
            let added = if is_notice {
                append_notice_entries(services, chain, &ik, &remote_entries)
            } else {
                append_custody_entries(services, chain, &ik, &remote_entries)
            };
            total_pulled += added;
            (etag, Some(sealed.root))
        } else {
            return Err(format!("journal GET returned HTTP {status}"));
        };

        let local_entries = if is_notice {
            notice_journal_entries(services, chain, &ik)
        } else {
            custody_journal_entries(services, chain, &ik)
        };
        let local_root = journal_entries_root(&local_entries);
        if remote_root.as_deref() == Some(local_root.as_str()) || (remote_root.is_none() && local_entries.is_empty()) {
            return Ok(JournalSyncOutcome {
                pulled: total_pulled,
                pushed: false,
                root: local_root,
            });
        }

        let sealed = seal_journal(info, key, &ik, &local_root, &local_entries)?;
        let body = serde_json::to_vec(&sealed).map_err(|e| e.to_string())?;
        let if_match = remote_etag.as_deref().unwrap_or("");
        let put_headers = signed_identity_request_headers_with_if_match(
            key,
            "history",
            "PUT",
            &url,
            JOURNAL_MEDIA,
            &body,
            now_ms(),
            "",
            "",
            "",
            if_match,
        )?;
        let mut put_req = client
            .put(&url)
            .header("Content-Type", JOURNAL_MEDIA)
            .body(body);
        if !if_match.is_empty() {
            put_req = put_req.header("If-Match", if_match);
        } else {
            put_req = put_req.header("If-None-Match", "*");
        }
        for (k, v) in put_headers {
            put_req = put_req.header(k, v);
        }
        let put_resp = put_req
            .send()
            .await
            .map_err(|e| format!("journal PUT failed: {e}"))?;
        let put_status = put_resp.status().as_u16();
        if put_status == 412 {
            continue;
        }
        if !put_resp.status().is_success() {
            return Err(format!("journal PUT returned HTTP {put_status}"));
        }
        return Ok(JournalSyncOutcome {
            pulled: total_pulled,
            pushed: true,
            root: local_root,
        });
    }
    Err("journal sync exceeded CAS retry limit".into())
}

pub async fn sync_notice_journal_with_base(
    services: &AppServices,
    history_base: &str,
    chain: &str,
    key: &SecretKeyBytes,
    identity_key: &str,
) -> Result<JournalSyncOutcome, String> {
    sync_grow_only_journal_with_base(
        services,
        history_base,
        chain,
        key,
        identity_key,
        NOTICE_JOURNAL_OBJECT,
        NOTICE_JOURNAL_INFO,
        true,
    )
    .await
}

pub async fn sync_custody_journal_with_base(
    services: &AppServices,
    history_base: &str,
    chain: &str,
    key: &SecretKeyBytes,
    identity_key: &str,
) -> Result<JournalSyncOutcome, String> {
    sync_grow_only_journal_with_base(
        services,
        history_base,
        chain,
        key,
        identity_key,
        CUSTODY_JOURNAL_OBJECT,
        CUSTODY_JOURNAL_INFO,
        false,
    )
    .await
}

// ---------------------------------------------------------------------------
// Displaced-Holder Handover (`src/wallet/accountHandover.ts` parity)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PendingHandoverRecord {
    master_identity_key: String,
    index: u32,
    identity_key: String,
    until: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HandoverPart {
    pub v: u32,
    #[serde(rename = "type")]
    pub kind_type: String,
    pub identity_key: String,
    pub device_id: String,
    pub handover_id: String,
    pub part: usize,
    pub parts: usize,
    pub data: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

fn read_pending_handovers(services: &AppServices) -> Vec<PendingHandoverRecord> {
    services
        .durable
        .get(HANDOVER_PENDING_KEY)
        .and_then(|raw| serde_json::from_str::<Vec<PendingHandoverRecord>>(&raw).ok())
        .unwrap_or_default()
}

fn enqueue_pending_handover(
    services: &AppServices,
    master_ik: &str,
    index: u32,
    identity_key: &str,
    until: i64,
) {
    let ik = identity_key.trim().to_ascii_lowercase();
    let _ = services.durable.update_json::<Vec<PendingHandoverRecord>, _, _>(
        HANDOVER_PENDING_KEY,
        Vec::new,
        |rows| {
            if rows.iter().any(|r| r.identity_key == ik) {
                return Ok(());
            }
            rows.push(PendingHandoverRecord {
                master_identity_key: master_ik.to_string(),
                index,
                identity_key: ik,
                until,
            });
            Ok(())
        },
    );
}

fn clear_pending_handover(services: &AppServices, identity_key: &str) {
    let ik = identity_key.trim().to_ascii_lowercase();
    let _ = services.durable.update_json::<Vec<PendingHandoverRecord>, _, _>(
        HANDOVER_PENDING_KEY,
        Vec::new,
        |rows| {
            rows.retain(|r| !r.identity_key.eq_ignore_ascii_case(&ik));
            Ok(())
        },
    );
}

/// Format a UTC millisecond timestamp as ISO-8601 (`YYYY-MM-DDTHH:MM:SS.sssZ`)
/// matching JS `new Date().toISOString()` for BRC-169 §7 peer envelopes.
fn iso8601_utc_from_ms(ms: i64) -> String {
    let clamped = ms.max(0) as u64;
    let secs = clamped / 1000;
    let millis = clamped % 1000;
    let days = (secs / 86_400) as i64;
    let sod = secs % 86_400;
    let hour = sod / 3600;
    let min = (sod % 3600) / 60;
    let sec = sod % 60;
    // Howard Hinnant civil-from-days algorithm
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}.{millis:03}Z")
}

/// Canonical RFC-8785 JSON preimage for BRC-169 §7 `PeerEnvelopeWire` metadata.
fn peer_envelope_preimage(created: &str, recipient_ik: &str, sender_ik: &str) -> String {
    let created_json = serde_json::to_string(created).unwrap_or_else(|_| "\"\"".to_string());
    let recip_json = serde_json::to_string(recipient_ik).unwrap_or_else(|_| "\"\"".to_string());
    let sender_json = serde_json::to_string(sender_ik).unwrap_or_else(|_| "\"\"".to_string());
    format!(
        "{{\"created\":{created_json},\"metanetHandles\":\"1.0\",\"payment\":null,\"recipient\":{{\"identityKey\":{recip_json}}},\"sender\":{{\"identityKey\":{sender_json}}}}}"
    )
}

/// Seal `plaintext` into a BRC-169 §7 peer envelope with BRC-78 ciphertext,
/// byte-compatible with TS `src/wallet/messageEnvelope.ts::sealPeerMessage`.
pub fn seal_peer_message(
    sender_key: &SecretKeyBytes,
    recipient_identity_key: &str,
    plaintext: &str,
) -> Result<String, String> {
    let sender_ik = encode_hex(&sender_key.public_key_compressed().map_err(|e| e.to_string())?);
    let recip_ik = recipient_identity_key.trim().to_ascii_lowercase();
    let cipher = brc78_encrypt(plaintext.as_bytes(), sender_key, &recip_ik)
        .map_err(|e| format!("BRC-78 seal failed: {e}"))?;
    let created = iso8601_utc_from_ms(now_ms());
    let preimage = peer_envelope_preimage(&created, &recip_ik, &sender_ik);
    let digest = sha256(preimage.as_bytes());
    let sig_der = sign_ecdsa_der(sender_key, &digest).map_err(|e| e.to_string())?;
    Ok(json!({
        "metanetHandles": "1.0",
        "recipient": { "identityKey": recip_ik },
        "sender": { "identityKey": sender_ik },
        "created": created,
        "payment": serde_json::Value::Null,
        "content": BASE64.encode(&cipher),
        "signature": encode_hex(&sig_der),
    })
    .to_string())
}

/// Verify and open a BRC-169 §7 + BRC-78 peer envelope, byte-compatible with
/// TS `src/wallet/messageEnvelope.ts::openPeerMessage`.
pub fn open_peer_message(
    recipient_key: &SecretKeyBytes,
    sealed_body: &str,
    expected_sender_identity_key: Option<&str>,
) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(sealed_body.trim()).ok()?;
    if v.get("metanetHandles").and_then(serde_json::Value::as_str) != Some("1.0") {
        return None;
    }
    if !v.get("payment").is_none_or(serde_json::Value::is_null) {
        return None;
    }
    let created = v.get("created")?.as_str()?;
    let recipient_ik = v
        .get("recipient")?
        .get("identityKey")?
        .as_str()?
        .trim()
        .to_ascii_lowercase();
    let sender_ik = v
        .get("sender")?
        .get("identityKey")?
        .as_str()?
        .trim()
        .to_ascii_lowercase();
    let content_b64 = v.get("content")?.as_str()?;
    let sig_hex = v.get("signature")?.as_str()?;
    let self_ik = encode_hex(&recipient_key.public_key_compressed().ok()?);
    if recipient_ik != self_ik {
        return None;
    }
    if let Some(expected) = expected_sender_identity_key {
        if sender_ik != expected.trim().to_ascii_lowercase() {
            return None;
        }
    }
    let sender_pk = decode_hex(&sender_ik).ok()?;
    let sig_der = decode_hex(sig_hex.trim()).ok()?;
    let preimage = peer_envelope_preimage(created, &recipient_ik, &sender_ik);
    let digest = sha256(preimage.as_bytes());
    if !verify_ecdsa_der(&sender_pk, &digest, &sig_der).unwrap_or(false) {
        return None;
    }
    let cipher = BASE64.decode(content_b64.trim()).ok()?;
    // Verify BRC-78 sender pubkey matches the signed envelope sender.
    if cipher.len() < 4 + 33 || &cipher[4..37] != sender_pk.as_slice() {
        return None;
    }
    let plain = brc78_decrypt(&cipher, recipient_key).ok()?;
    String::from_utf8(plain).ok()
}

const HANDOVER_X25519_CONTEXT: &[u8] = b"handcash-handover-v2";

/// Seal a BRC-249 handover payload to self using RFC 7748 X25519 + RFC 5869 HKDF-SHA-256
/// + AES-256-GCM (`HCX1`, zero BRC-2 `V2C * P2S`).
pub fn seal_handover_to_self(
    root_key: &SecretKeyBytes,
    _identity_key: &str,
    plaintext: &str,
) -> Result<String, String> {
    let sealed = seal_to_self_x25519(root_key, HANDOVER_X25519_CONTEXT, plaintext.as_bytes())
        .map_err(|e| format!("X25519 handover seal failed: {e}"))?;
    Ok(BASE64.encode(&sealed))
}

/// Open a BRC-249 handover payload sealed to self (`HCX1` X25519 + HKDF-SHA-256 first,
/// with backward-compatible fallback for legacy BRC-169 §7 / raw BRC-78 envelopes).
pub fn open_handover_from_self(
    root_key: &SecretKeyBytes,
    identity_key: &str,
    sealed_body: &str,
) -> Option<String> {
    if let Ok(raw) = BASE64.decode(sealed_body.trim()) {
        if raw.starts_with(&X25519_SEAL_MAGIC) {
            let plain = open_from_self_x25519(root_key, HANDOVER_X25519_CONTEXT, &raw).ok()?;
            return String::from_utf8(plain).ok();
        }
    }
    let self_ik = encode_hex(&root_key.public_key_compressed().ok()?);
    let expected = if identity_key.trim().is_empty() {
        self_ik.as_str()
    } else {
        identity_key.trim()
    };
    if let Some(plain) = open_peer_message(root_key, sealed_body, Some(expected)) {
        return Some(plain);
    }
    // Also accept raw base64 BRC-78 binary sealed directly to self.
    let raw = BASE64.decode(sealed_body.trim()).ok()?;
    if raw.len() >= 4 + 33 && raw[0..4] == [0x42, 0x42, 0x10, 0x33] {
        let expected_pk = decode_hex(expected).ok()?;
        if &raw[4..37] == expected_pk.as_slice() {
            let plain = brc78_decrypt(&raw, root_key).ok()?;
            return String::from_utf8(plain).ok();
        }
    }
    None
}

fn split_handover_parts(
    json_str: &str,
    identity_key: &str,
    device_id: &str,
    handover_id: &str,
    kind: Option<&str>,
) -> Option<Vec<HandoverPart>> {
    let chars: Vec<char> = json_str.chars().collect();
    let total = chars.len().div_ceil(HANDOVER_PART_CHARS).max(1);
    if total > HANDOVER_MAX_PARTS {
        return None;
    }
    let mut out = Vec::with_capacity(total);
    for part in 0..total {
        let start = part * HANDOVER_PART_CHARS;
        let end = ((part + 1) * HANDOVER_PART_CHARS).min(chars.len());
        let chunk: String = chars[start..end].iter().collect();
        out.push(HandoverPart {
            v: 1,
            kind_type: "handover".into(),
            identity_key: identity_key.to_string(),
            device_id: device_id.to_string(),
            handover_id: handover_id.to_string(),
            part,
            parts: total,
            data: chunk,
            kind: kind.map(ToString::to_string),
        });
    }
    Some(out)
}

fn parse_handover_part(plaintext: &str, identity_key: &str) -> Option<HandoverPart> {
    let p: HandoverPart = serde_json::from_str(plaintext).ok()?;
    if p.v != 1 || p.kind_type != "handover" {
        return None;
    }
    if let Some(ref k) = p.kind {
        if k != "custody" && k != "metadata" {
            return None;
        }
    }
    if !p.identity_key.eq_ignore_ascii_case(identity_key) {
        return None;
    }
    if p.parts == 0 || p.parts > HANDOVER_MAX_PARTS || p.part >= p.parts {
        return None;
    }
    Some(p)
}

/// Flush all pending displaced-holder handovers for the active vault:
/// 1. Stop background broadcast for the displaced account.
/// 2. Tombstone BRC-29 notices of unbroadcast txs in the notice journal and push it.
/// 3. Export BRC-38 delta of `(lastUploadedAt, until]` excluding unbroadcast txs.
/// 4. Void those unbroadcast txs locally (`abandoned`, fail outbox, clear proof requests).
/// 5. Seal delta + custody entries to self and post in parts to `account-holding`.
pub async fn flush_pending_handovers_with_urls(
    services: &AppServices,
    history_base: &str,
    messagebox_base: &str,
) {
    let pending_all = read_pending_handovers(services);
    if pending_all.is_empty() {
        return;
    }
    let (master_ik, chain, keys_by_index) = {
        let guard = services.session.lock().unwrap_or_else(|e| e.into_inner());
        let Some(active) = guard.as_ref() else {
            return;
        };
        let master_ik = active.vault.record.identity_key.clone();
        let chain = active.vault.record.chain.clone();
        let mut map = HashMap::new();
        for p in &pending_all {
            if p.master_identity_key == master_ik {
                if let Ok(k) = active.vault.master.account_private_key(p.index) {
                    map.insert(p.index, k);
                }
            }
        }
        (master_ik, chain, map)
    };
    let owed: Vec<PendingHandoverRecord> = pending_all
        .into_iter()
        .filter(|p| p.master_identity_key == master_ik)
        .collect();
    if owed.is_empty() {
        return;
    }
    let device_id = services.get_or_create_device_id();
    let Ok(client) = holding_http_client() else {
        return;
    };
    for entry in owed {
        if read_local_holding(services, &master_ik, entry.index).is_here() {
            clear_pending_handover(services, &entry.identity_key);
            services.host_log.append(
                "info",
                "account-holding",
                &format!("handover a{} cleared (account is held here)", entry.index),
            );
            continue;
        }
        let Some(key) = keys_by_index.get(&entry.index) else {
            continue;
        };
        let acct_id = format!("{chain}:{}", entry.identity_key);
        services.engine.stop_background_for_account(&acct_id);

        // 1. Export BRC-38 delta of (lastUploadedAt, until] excluding unbroadcast txs.
        //    Fail closed BEFORE tombstoning notices or voiding txs (`HC-S19-03`).
        let meta = read_history_backup_meta(services, &chain, &entry.identity_key);
        let delta = match services
            .engine
            .export_brc38_delta_json(&acct_id, meta.last_uploaded_at, entry.until)
        {
            Ok(d) => d,
            Err(err) => {
                services.host_log.append(
                    "warn",
                    "account-holding",
                    &format!("handover a{} deferred (delta export failed): {err}", entry.index),
                );
                continue;
            }
        };

        // 2. Build, chunk, serialize, and seal ALL handover parts BEFORE touching notices
        //    or voiding transactions (`HC-S19-03`).
        let handover_id = format!(
            "{}-{}",
            &entry.identity_key[..entry.identity_key.len().min(16)],
            entry.until
        );
        let mut parts_to_send: Vec<HandoverPart> = Vec::new();
        if let Some(delta_json) = delta {
            let Some(parts) = split_handover_parts(
                &delta_json,
                &entry.identity_key,
                &device_id,
                &handover_id,
                None,
            ) else {
                services.host_log.append(
                    "warn",
                    "account-holding",
                    &format!(
                        "handover a{} deferred (delta {} chars exceeded max {} parts); not voiding",
                        entry.index,
                        delta_json.chars().count(),
                        HANDOVER_MAX_PARTS,
                    ),
                );
                continue;
            };
            parts_to_send.extend(parts);
        }
        let custody = custody_journal_entries(services, &chain, &entry.identity_key);
        if !custody.is_empty() {
            let Ok(custody_json) = serde_json::to_string(&custody) else {
                services.host_log.append(
                    "warn",
                    "account-holding",
                    &format!("handover a{} deferred (custody serialize failed); not voiding", entry.index),
                );
                continue;
            };
            let custody_id = format!("{handover_id}-custody");
            let Some(parts) = split_handover_parts(
                &custody_json,
                &entry.identity_key,
                &device_id,
                &custody_id,
                Some("custody"),
            ) else {
                services.host_log.append(
                    "warn",
                    "account-holding",
                    &format!("handover a{} deferred (custody exceeded max parts); not voiding", entry.index),
                );
                continue;
            };
            parts_to_send.extend(parts);
        }
        match crate::account_metadata::export_handover_metadata_json(
            &services.durable,
            &chain,
            entry.index,
            &entry.identity_key,
        ) {
            Ok(Some(meta_json)) => {
                let meta_id = format!("{handover_id}-metadata");
                let Some(parts) = split_handover_parts(
                    &meta_json,
                    &entry.identity_key,
                    &device_id,
                    &meta_id,
                    Some("metadata"),
                ) else {
                    services.host_log.append(
                        "warn",
                        "account-holding",
                        &format!("handover a{} deferred (metadata exceeded max parts); not voiding", entry.index),
                    );
                    continue;
                };
                parts_to_send.extend(parts);
            }
            Ok(None) => {}
            Err(err) => {
                services.host_log.append(
                    "warn",
                    "account-holding",
                    &format!("handover a{} deferred (metadata export failed): {err}", entry.index),
                );
                continue;
            }
        }
        let mut sealed_parts: Vec<String> = Vec::with_capacity(parts_to_send.len());
        let mut seal_ok = true;
        for part in &parts_to_send {
            let Ok(plain) = serde_json::to_string(part) else {
                seal_ok = false;
                break;
            };
            let Ok(sealed) = seal_handover_to_self(key, &entry.identity_key, &plain) else {
                seal_ok = false;
                break;
            };
            sealed_parts.push(sealed);
        }
        if !seal_ok {
            services.host_log.append(
                "warn",
                "account-holding",
                &format!("handover a{} deferred (part sealing failed); not voiding", entry.index),
            );
            continue;
        }

        // 3. Tombstone notices of unbroadcast txs BEFORE voiding them; if push fails, defer.
        let unbroadcast = match services.engine.list_unbroadcast_txids(&acct_id) {
            Ok(list) => list,
            Err(err) => {
                services.host_log.append(
                    "warn",
                    "account-holding",
                    &format!("handover a{} deferred (list unbroadcast failed): {err}", entry.index),
                );
                continue;
            }
        };
        let settled = void_journal_notices(services, &chain, &entry.identity_key, &unbroadcast);
        if settled > 0 {
            if let Err(err) = sync_notice_journal_with_base(
                services,
                history_base,
                &chain,
                key,
                &entry.identity_key,
            )
            .await
            {
                services.host_log.append(
                    "warn",
                    "account-holding",
                    &format!("handover a{} deferred (notice journal push failed): {err}", entry.index),
                );
                continue;
            }
        }

        // 4. Void unbroadcast txs locally so this install never broadcasts them.
        let voided = match services.engine.void_unbroadcast_transactions(&acct_id, now_ms()) {
            Ok(v) => v,
            Err(err) => {
                services.host_log.append(
                    "warn",
                    "account-holding",
                    &format!("handover a{} deferred (void unbroadcast failed): {err}", entry.index),
                );
                continue;
            }
        };

        let mut all_sent = true;
        for sealed in &sealed_parts {
            if !send_message(
                &client,
                messagebox_base,
                key,
                &entry.identity_key,
                ACCOUNT_HOLDING_BOX,
                sealed,
            )
            .await
            {
                all_sent = false;
                break;
            }
        }
        if all_sent {
            clear_pending_handover(services, &entry.identity_key);
            services.host_log.append(
                "info",
                "account-holding",
                &format!(
                    "handover a{} done: {} part(s), voided {} unbroadcast tx(s)",
                    entry.index,
                    parts_to_send.len(),
                    voided.len()
                ),
            );
        }
    }
}

/// Collect complete sealed handover parts from `account-holding`, merge them into local
/// custody journal or active BRC-38 store, and ACK only after merge succeeds.
#[allow(clippy::too_many_arguments)]
async fn receive_handovers_for_account(
    services: &AppServices,
    client: &reqwest::Client,
    messagebox_base: &str,
    key: &SecretKeyBytes,
    ik: &str,
    device_id: &str,
    is_active: bool,
    messages: &[serde_json::Value],
) -> HashSet<String> {
    let mut seen_ids = HashSet::new();
    struct Group {
        parts: BTreeMap<usize, String>,
        total: usize,
        msg_ids: Vec<String>,
        kind: Option<String>,
    }
    let mut groups: HashMap<String, Group> = HashMap::new();
    for m in messages {
        let Some(body) = m.get("body").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let Some(plain) = open_handover_from_self(key, ik, body) else {
            continue;
        };
        let Some(part) = parse_handover_part(&plain, ik) else {
            continue;
        };
        let Some(msg_id) = message_id_from_listed(m) else {
            continue;
        };
        seen_ids.insert(msg_id.clone());
        if part.device_id == device_id {
            continue;
        }
        if services.is_device_revoked(&part.device_id) {
            services.host_log.append(
                "warn",
                "account-holding",
                &format!(
                    "ignored handover part from revoked device {}",
                    &part.device_id[..part.device_id.len().min(8)]
                ),
            );
            acknowledge_messages(client, messagebox_base, key, ACCOUNT_HOLDING_BOX, &[msg_id])
                .await;
            continue;
        }
        let g = groups.entry(part.handover_id.clone()).or_insert_with(|| Group {
            parts: BTreeMap::new(),
            total: part.parts,
            msg_ids: Vec::new(),
            kind: part.kind.clone(),
        });
        if g.total != part.parts || g.kind != part.kind {
            continue;
        }
        g.parts.insert(part.part, part.data);
        g.msg_ids.push(msg_id);
    }
    let active_ctx = {
        let guard = services.session.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().map(|a| (
            a.summary.chain.clone(),
            a.summary.account_id.clone(),
            a.summary.account_index,
            a.summary.generation,
        ))
    };
    let Some((chain, active_account_id, active_account_index, active_generation)) = active_ctx else {
        return seen_ids;
    };
    for (handover_id, g) in groups {
        if g.parts.len() < g.total {
            continue;
        }
        let assembled: String = (0..g.total)
            .map(|i| g.parts.get(&i).map(String::as_str).unwrap_or(""))
            .collect();
        let merged = if g.kind.as_deref() == Some("custody") {
            match serde_json::from_str::<Vec<serde_json::Value>>(&assembled) {
                Ok(entries) => {
                    append_custody_entries(services, &chain, ik, &entries);
                    Ok(())
                }
                Err(e) => Err(format!("invalid custody handover json: {e}")),
            }
        } else if g.kind.as_deref() == Some("metadata") {
            if is_active {
                crate::account_metadata::merge_handover_metadata_json(
                    &services.durable,
                    &chain,
                    active_account_index,
                    ik,
                    &assembled,
                )
                .map(|_| ())
            } else {
                continue;
            }
        } else if is_active {
            // Bind handover BRC-38 document to owning identity `ik` (`HC-S07-01`).
            let identity_mismatch = serde_json::from_str::<serde_json::Value>(&assembled)
                .ok()
                .and_then(|v| {
                    let top = v
                        .get("identityKey")
                        .or_else(|| v.get("userIdentityKey"))
                        .and_then(serde_json::Value::as_str);
                    top.filter(|decl| !decl.trim().is_empty() && !decl.trim().eq_ignore_ascii_case(ik))
                        .map(ToString::to_string)
                });
            if let Some(other) = identity_mismatch {
                Err(format!("handover BRC-38 identityKey mismatch: {other} != {ik}"))
            } else {
                services
                    .engine
                    .import_brc38(&active_account_id, active_generation, assembled)
                    .await
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            }
        } else {
            // Leave in box until this account is active so we can merge safely.
            continue;
        };
        match merged {
            Ok(()) => {
                acknowledge_messages(client, messagebox_base, key, ACCOUNT_HOLDING_BOX, &g.msg_ids)
                    .await;
                services.host_log.append(
                    "info",
                    "account-holding",
                    &format!("handover {handover_id} merged ({} part(s))", g.total),
                );
            }
            Err(err) => {
                services.host_log.append(
                    "warn",
                    "account-holding",
                    &format!("handover {handover_id} merge failed (leaving unacked): {err}"),
                );
            }
        }
    }
    seen_ids
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_upload_validates_url_and_scrubs_sensitive_lines() {
        assert!(validate_log_upload_url("http://example.com/logs").is_err());
        assert!(validate_log_upload_url("https://cloud.handcash.io/v1/logs/hc-1").is_ok());
        assert!(validate_log_upload_url("http://127.0.0.1:9999/logs").is_ok());
        let txid = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let sample = format!("sent 50000 sats to $alice tx {txid}");
        let (clean, lines) = prepare_scrubbed_log_payload(&sample);
        assert_eq!(lines, 1);
        assert!(!clean.contains("$alice"));
        assert!(!clean.contains("50000 sats"));
        assert!(!clean.contains(txid));
    }

    #[test]
    fn empty_local_guard_blocks_auto_overwrite_and_displaced_holder() {
        assert_eq!(
            check_history_upload_guard(0, 0, true, true, false),
            EmptyGuardDecision::RefuseEmptyOverwrite
        );
        assert_eq!(
            check_history_upload_guard(0, 0, true, true, true),
            EmptyGuardDecision::Allow
        );
        assert_eq!(
            check_history_upload_guard(5, 2, true, false, true),
            EmptyGuardDecision::RefuseDisplacedHolder
        );
    }

    #[test]
    fn holder_record_sign_and_verify_roundtrip() {
        let sk = SecretKeyBytes::random();
        let ik = sk.public_key_hex().unwrap().to_ascii_lowercase();
        let rec = sign_holder_record(&sk, "dev-1", "held", 1, 1_700_000_000_000).unwrap();
        assert_eq!(rec.v, 1);
        assert_eq!(rec.identity_key, ik);
        assert_eq!(rec.device_id, "dev-1");
        assert_eq!(rec.state, "held");
        assert_eq!(rec.seq, 1);
        assert_eq!(rec.at, 1_700_000_000_000);
        assert!(verify_holder_record(&rec));
        let val = serde_json::to_value(&rec).unwrap();
        assert_eq!(val["v"], 1);
        assert_eq!(val["identityKey"], ik);
        assert_eq!(val["deviceId"], "dev-1");
        assert_eq!(val["state"], "held");
        assert_eq!(val["seq"], 1);
        assert_eq!(val["at"], 1_700_000_000_000i64);
        assert!(parse_holder_record(&val, &ik).is_some());
        let mut tampered = rec.clone();
        tampered.device_id = "dev-2".into();
        assert!(!verify_holder_record(&tampered));
    }

    #[test]
    fn release_accept_parse_and_decide_request_answer_match_ts_contract() {
        let sk = SecretKeyBytes::random();
        let ik = sk.public_key_hex().unwrap().to_ascii_lowercase();
        let now = 1_700_000_000_000i64;
        let req = build_signed_release_request(&sk, 3, "dev-b", now).unwrap();
        let req_json = serde_json::to_string(&req).unwrap();
        assert_eq!(
            parse_holding_message(&req_json, &ik),
            Some(HoldingMessage::ReleaseRequest(req.clone()))
        );
        let acc = build_signed_release_accept(&sk, "dev-a", &req.nonce, now + 50).unwrap();
        let acc_json = serde_json::to_string(&acc).unwrap();
        assert_eq!(
            parse_holding_message(&acc_json, &ik),
            Some(HoldingMessage::ReleaseAccept(acc.clone()))
        );
        assert_eq!(
            decide_request_answer(&req, &LocalHolding::Here { seq: 3 }, now),
            RequestAnswer::Accept
        );
        assert_eq!(
            decide_request_answer(&req, &LocalHolding::Here { seq: 4 }, now),
            RequestAnswer::DropOvertaken
        );
        assert_eq!(
            decide_request_answer(&req, &LocalHolding::Here { seq: 2 }, now),
            RequestAnswer::LeaveNewerRecord
        );
        assert_eq!(
            decide_request_answer(
                &req,
                &LocalHolding::Elsewhere { seq: 3, device_id: Some("dev-a".into()) },
                now
            ),
            RequestAnswer::LeaveNotHolder
        );
        assert_eq!(
            decide_request_answer(&req, &LocalHolding::Here { seq: 3 }, now + REQUEST_MAX_AGE_MS + 1),
            RequestAnswer::DropExpired
        );
    }

    #[test]
    fn decide_holding_step_matches_ts_account_holding() {
        let sk = SecretKeyBytes::random();
        let rec_a = sign_holder_record(&sk, "dev-a", "held", 2, 1_700_000_000_000).unwrap();
        let rec_b = sign_holder_record(&sk, "dev-b", "held", 3, 1_700_000_000_100).unwrap();
        assert_eq!(
            decide_holding_step(&LocalHolding::Here { seq: 0 }, &HolderRead::Absent, "dev-a", false),
            HoldingStep::Publish { seq: 1, condition: HolderCondition::Create }
        );
        assert_eq!(
            decide_holding_step(
                &LocalHolding::Here { seq: 2 },
                &HolderRead::Record { record: rec_b.clone(), etag: Some("e3".into()) },
                "dev-a",
                false
            ),
            HoldingStep::Adopt(LocalHolding::Elsewhere { seq: 3, device_id: Some("dev-b".into()) })
        );
        assert_eq!(
            decide_holding_step(
                &LocalHolding::Here { seq: 2 },
                &HolderRead::Record { record: rec_a, etag: Some("e2".into()) },
                "dev-a",
                false
            ),
            HoldingStep::Keep
        );
    }

    #[test]
    fn history_backup_url_and_signed_headers_match_brc_cloud_contract() {
        assert_eq!(
            crate::state::SUGGESTED_HISTORY_BACKUP_BASE_URL,
            handcash_primitives::HANDCASH_SERVICES_PROXY_URL
        );
        let ik = "02abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";
        let url = history_backup_object_url("https://brc-cloud.handcash.io/", ik);
        assert_eq!(
            url,
            format!("https://brc-cloud.handcash.io/v1/wallets/{ik}/wallet.brc39")
        );
        assert_eq!(url_path_and_query(&url).as_ref(), format!("/v1/wallets/{ik}/wallet.brc39"));
        let proxy_url = history_backup_object_url("https://handcash.io/services/", ik);
        assert_eq!(
            proxy_url,
            format!("https://handcash.io/services/v1/wallets/{ik}/wallet.brc39")
        );
        assert_eq!(
            url_path_and_query(&proxy_url).as_ref(),
            format!("/v1/wallets/{ik}/wallet.brc39")
        );
        assert_eq!(
            url_path_and_query("https://handcash.io/services?ping=1").as_ref(),
            "/?ping=1"
        );
        assert_eq!(
            url_path_and_query("https://handcash.io/services2/x").as_ref(),
            "/services2/x"
        );
        assert_eq!(
            url_path_and_query("https://evil.example/services/v1/wallets/a").as_ref(),
            "/services/v1/wallets/a"
        );
        let sk = SecretKeyBytes::random();
        let headers = signed_identity_request_headers(&sk, "history", "GET", &url, "", &[], 1_700_000_000_000, "", "", "").unwrap();
        assert_eq!(headers.len(), 4);
        assert_eq!(headers[0].0, "X-HandCash-Identity");
        assert_eq!(headers[0].1, sk.public_key_hex().unwrap().to_ascii_lowercase());
        assert_eq!(headers[1], ("X-HandCash-Timestamp", "1700000000000".to_string()));
        assert_eq!(headers[2].0, "X-HandCash-Nonce");
        assert_eq!(headers[2].1.len(), 32);
        assert_eq!(headers[3].0, "X-HandCash-Request-Signature");
        assert_eq!(headers[3].1.len(), 128);
    }

    fn verify_compact_sig(pub_hex: &str, message: &[u8], sig_hex: &str) -> bool {
        let Ok(pk) = decode_hex(pub_hex) else { return false; };
        let Ok(sig) = decode_hex(sig_hex) else { return false; };
        if sig.len() != 64 {
            return false;
        }
        let digest = sha256(message);
        fn push_int(out: &mut Vec<u8>, bytes: &[u8]) {
            let trimmed = bytes.iter().position(|&b| b != 0).map(|i| &bytes[i..]).unwrap_or(&[0]);
            let pad = trimmed[0] & 0x80 != 0;
            out.push(0x02);
            out.push((trimmed.len() + usize::from(pad)) as u8);
            if pad { out.push(0x00); }
            out.extend_from_slice(trimmed);
        }
        let mut body = Vec::with_capacity(70);
        push_int(&mut body, &sig[..32]);
        push_int(&mut body, &sig[32..]);
        let mut der = Vec::with_capacity(72);
        der.push(0x30);
        der.push(body.len() as u8);
        der.extend_from_slice(&body);
        verify_ecdsa_der(&pk, &digest, &der).unwrap_or(false)
    }

    #[test]
    fn release_request_wire_and_send_message_auth_match_ts_contract() {
        let sk = SecretKeyBytes::random();
        let ik = sk.public_key_hex().unwrap().to_ascii_lowercase();
        let ts = 1_700_000_000_000i64;
        let env = build_signed_release_request(&sk, 3, "dev-abc", ts).unwrap();
        assert_eq!(env.v, 1);
        assert_eq!(env.kind, "release-request");
        assert_eq!(env.identity_key, ik);
        assert_eq!(env.device_id, "dev-abc");
        assert_eq!(env.seq, 3);
        assert_eq!(env.nonce.len(), 32);
        assert_eq!(env.at, ts);
        assert!(verify_compact_sig(&ik, env.signing_preimage().as_bytes(), &env.signature));

        let env_json: serde_json::Value = serde_json::to_value(&env).unwrap();
        assert_eq!(env_json["v"], 1);
        assert_eq!(env_json["type"], "release-request");
        assert_eq!(env_json["identityKey"], ik);
        assert_eq!(env_json["deviceId"], "dev-abc");
        assert_eq!(env_json["seq"], 3);
        assert_eq!(env_json["at"], ts);

        let base = "https://brc-cloud.handcash.io/v1/messagebox";
        let (url, headers, body_bytes) =
            build_release_request_http_request(&sk, base, &env, ts).unwrap();
        assert_eq!(url, format!("{base}/sendMessage"));

        // Payload must wrap recipient/messageBox/body under `message`
        let payload: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
        assert_eq!(payload["message"]["recipient"], ik);
        assert_eq!(payload["message"]["messageBox"], ACCOUNT_HOLDING_BOX);
        assert!(payload["message"]["body"].as_str().unwrap().contains("\"type\":\"release-request\""));

        let hdr = |name: &str| -> String {
            headers
                .iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        };
        // BRC-33 & BRC-103 signatures must bind method="sendMessage" (never "POST")
        let brc33_preimage = format!("BRC-33-lite\nsendMessage\n{ACCOUNT_HOLDING_BOX}\n{ts}");
        assert_eq!(hdr("X-BRC33-Identity"), ik);
        assert!(verify_compact_sig(&ik, brc33_preimage.as_bytes(), &hdr("X-BRC33-Signature")));
        let brc103_nonce = hdr("X-BRC103-Nonce");
        let brc103_preimage = format!("BRC-103-identity\nsendMessage\n{ACCOUNT_HOLDING_BOX}\n{ts}\n{brc103_nonce}");
        assert!(verify_compact_sig(&ik, brc103_preimage.as_bytes(), &hdr("X-BRC103-Signature")));

        // BRC-CLOUD also receives HandCash-request-v1 headers with scope="messagebox"
        assert_eq!(hdr("X-HandCash-Identity"), ik);
        assert_eq!(hdr("X-HandCash-Timestamp"), ts.to_string());
        assert_eq!(hdr("X-HandCash-Nonce").len(), 32);
        assert_eq!(hdr("X-HandCash-Request-Signature").len(), 128);

        // Non-BRC-CLOUD host omits HandCash-request-v1 headers
        let (_, other_headers, _) = build_release_request_http_request(
            &sk,
            "https://messagebox.example.com/v1/messagebox",
            &env,
            ts,
        )
        .unwrap();
        assert!(!other_headers.iter().any(|(k, _)| *k == "X-HandCash-Identity"));
    }

    #[test]
    fn end_to_end_cooperative_move_offline_force_and_fail_closed() {
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        #[derive(Default)]
        struct MockCloud {
            holders: HashMap<String, (String, String)>, // ik -> (json, etag)
            etag_seq: u64,
            boxes: HashMap<String, Vec<(String, String)>>, // box -> [(id, body)]
            msg_seq: u64,
            fail_send_message: bool,
        }

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let state = Arc::new(Mutex::new(MockCloud::default()));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server_state = Arc::clone(&state);
            let server = tokio::spawn(async move {
                loop {
                    let Ok((mut sock, _)) = listener.accept().await else { break };
                    let st = Arc::clone(&server_state);
                    tokio::spawn(async move {
                        let mut buf = Vec::new();
                        let mut tmp = [0u8; 4096];
                        let header_end = loop {
                            let Ok(n) = sock.read(&mut tmp).await else { return };
                            if n == 0 { return; }
                            buf.extend_from_slice(&tmp[..n]);
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                break pos + 4;
                            }
                        };
                        let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
                        let mut lines = head.lines();
                        let req_line = lines.next().unwrap_or("");
                        let mut parts = req_line.split_whitespace();
                        let method = parts.next().unwrap_or("").to_string();
                        let path = parts.next().unwrap_or("").to_string();
                        let mut hdrs: HashMap<String, String> = HashMap::new();
                        for line in lines {
                            if let Some((k, v)) = line.split_once(':') {
                                hdrs.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                            }
                        }
                        let content_len: usize = hdrs
                            .get("content-length")
                            .and_then(|v| v.parse().ok())
                            .unwrap_or(0);
                        while buf.len() < header_end + content_len {
                            let Ok(n) = sock.read(&mut tmp).await else { return };
                            if n == 0 { break; }
                            buf.extend_from_slice(&tmp[..n]);
                        }
                        let body = &buf[header_end..header_end + content_len.min(buf.len() - header_end)];
                        let (status, extra_hdr, resp_body) = {
                            let mut g = st.lock().unwrap();
                            if let Some(rest) = path.strip_prefix("/v1/wallets/") {
                                if let Some(ik) = rest.strip_suffix("/holder.json") {
                                    let ik = ik.to_ascii_lowercase();
                                    if method == "GET" {
                                        if let Some((json_str, etag)) = g.holders.get(&ik) {
                                            ("200 OK", format!("ETag: {etag}\r\n"), json_str.clone())
                                        } else {
                                            ("404 Not Found", String::new(), "{}".into())
                                        }
                                    } else if method == "PUT" {
                                        let inm = hdrs.get("if-none-match").map(String::as_str);
                                        let im = hdrs.get("if-match").map(String::as_str);
                                        let existing = g.holders.get(&ik).cloned();
                                        let ok = match (inm, im, existing) {
                                            (Some("*"), _, None) => true,
                                            (_, Some(tag), Some((_, cur))) => tag == cur,
                                            _ => false,
                                        };
                                        if !ok {
                                            ("412 Precondition Failed", String::new(), "{}".into())
                                        } else {
                                            g.etag_seq += 1;
                                            let new_etag = format!("\"e{}\"", g.etag_seq);
                                            let body_str = String::from_utf8_lossy(body).to_string();
                                            g.holders.insert(ik, (body_str, new_etag.clone()));
                                            ("200 OK", format!("ETag: {new_etag}\r\n"), "{\"ok\":true}".into())
                                        }
                                    } else {
                                        ("405 Method Not Allowed", String::new(), "{}".into())
                                    }
                                } else {
                                    // wallet.brc39 HEAD/PUT stub
                                    if method == "HEAD" {
                                        ("404 Not Found", String::new(), String::new())
                                    } else {
                                        ("200 OK", String::new(), "{\"ok\":true}".into())
                                    }
                                }
                            } else if path == "/v1/messagebox/sendMessage" {
                                if g.fail_send_message {
                                    ("500 Internal Server Error", String::new(), "{}".into())
                                } else if let Ok(v) = serde_json::from_slice::<serde_json::Value>(body) {
                                    let mbox = v["message"]["messageBox"].as_str().unwrap_or("").to_string();
                                    let mbody = v["message"]["body"].as_str().unwrap_or("").to_string();
                                    g.msg_seq += 1;
                                    let id = format!("m{}", g.msg_seq);
                                    g.boxes.entry(mbox).or_default().push((id, mbody));
                                    ("200 OK", String::new(), "{\"status\":\"success\"}".into())
                                } else {
                                    ("400 Bad Request", String::new(), "{}".into())
                                }
                            } else if path == "/v1/messagebox/listMessages" {
                                let mbox = serde_json::from_slice::<serde_json::Value>(body)
                                    .ok()
                                    .and_then(|v| v.get("messageBox").and_then(|x| x.as_str()).map(ToString::to_string))
                                    .unwrap_or_default();
                                let msgs: Vec<serde_json::Value> = g
                                    .boxes
                                    .get(&mbox)
                                    .cloned()
                                    .unwrap_or_default()
                                    .into_iter()
                                    .map(|(id, b)| json!({ "messageId": id, "body": b }))
                                    .collect();
                                ("200 OK", String::new(), json!({ "status": "success", "messages": msgs }).to_string())
                            } else if path == "/v1/messagebox/acknowledgeMessage" {
                                if let Ok(v) = serde_json::from_slice::<serde_json::Value>(body) {
                                    let mbox = v["messageBox"].as_str().unwrap_or("").to_string();
                                    let ids: Vec<String> = v["messageIds"]
                                        .as_array()
                                        .map(|a| a.iter().filter_map(|x| x.as_str().map(ToString::to_string)).collect())
                                        .unwrap_or_default();
                                    if let Some(list) = g.boxes.get_mut(&mbox) {
                                        list.retain(|(id, _)| !ids.contains(id));
                                    }
                                }
                                ("200 OK", String::new(), "{\"status\":\"success\"}".into())
                            } else {
                                ("404 Not Found", String::new(), "{}".into())
                            }
                        };
                        let resp = format!(
                            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{extra_hdr}Content-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                            resp_body.len()
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                    });
                }
            });

            let history_base = format!("http://{addr}");
            let mbox_base = format!("http://{addr}/v1/messagebox");
            let dir_a = std::env::temp_dir().join(format!("hc-move-a-{}", now_ms()));
            let dir_b = std::env::temp_dir().join(format!("hc-move-b-{}", now_ms()));
            let svc_a = AppServices::open_in(dir_a.clone(), false).unwrap();
            let svc_b = AppServices::open_in(dir_b.clone(), false).unwrap();
            let _ = svc_a.durable.set(crate::state::DEVICE_ID_STORAGE_KEY, "dev-a", false);
            let _ = svc_b.durable.set(crate::state::DEVICE_ID_STORAGE_KEY, "dev-b", false);
            let phrase = "absurd avoid scissors anxiety gather lottery category door army half long cage bachelor another expect people blade school educate curtain scrub monitor lady beyond";
            let sum_a = svc_a
                .restore_vault("alice", phrase, "", "Pass1234!", "main", handcash_primitives::keys::MnemonicScheme::Brc157)
                .unwrap();
            let _sum_b = svc_b
                .restore_vault("alice", phrase, "", "Pass1234!", "main", handcash_primitives::keys::MnemonicScheme::Brc157)
                .unwrap();
            let _ = svc_b.create_vault_account().unwrap();
            // Mark account 0 as held elsewhere on Device B.
            set_local_holding(
                &svc_b,
                &sum_a.identity_key,
                0,
                &sum_a.identity_key,
                &LocalHolding::Elsewhere { seq: 1, device_id: Some("dev-a".into()) },
            );

            // 1. Device A reconciles -> publishes holder.json (state=held, seq=1, deviceId=dev-a).
            reconcile_vault_holdings_with_url(&svc_a, &history_base, Some(&[0])).await;
            assert_eq!(read_local_holding(&svc_a, &sum_a.identity_key, 0), LocalHolding::Here { seq: 1 });

            // 2. Cooperative move: Device B requests account 0 while Device A serves account-holding.
            let svc_a_bg = Arc::clone(&svc_a);
            let hb = history_base.clone();
            let mb = mbox_base.clone();
            let holder_task = tokio::spawn(async move {
                for _ in 0..30 {
                    serve_holding_channels_with_urls(&svc_a_bg, &hb, &mb).await;
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            });
            let moved = move_account_here_with_config(&svc_b, 0, &history_base, &mbox_base, 2_000, 90_000, 25).await;
            holder_task.abort();
            assert!(moved.is_ok(), "cooperative move failed: {moved:?}");
            // Device A released (seq 2), Device B took (seq 3).
            assert!(!read_local_holding(&svc_a, &sum_a.identity_key, 0).is_here());
            assert_eq!(read_local_holding(&svc_b, &sum_a.identity_key, 0), LocalHolding::Here { seq: 3 });
            // Box was cleaned up (request + accept ACKed).
            assert!(state.lock().unwrap().boxes.get(ACCOUNT_HOLDING_BOX).map(|v| v.is_empty()).unwrap_or(true));

            // 3. Fail-closed: if sendMessage fails (HTTP 500), Device A must NOT force or take.
            state.lock().unwrap().fail_send_message = true;
            let failed = move_account_here_with_config(&svc_a, 0, &history_base, &mbox_base, 150, 150, 25).await;
            assert!(failed.is_err());
            assert!(!read_local_holding(&svc_a, &sum_a.identity_key, 0).is_here());

            // 4. Offline holder forced take: Device B is offline; Device A waits answer_window then forces take (seq 4).
            state.lock().unwrap().fail_send_message = false;
            let forced = move_account_here_with_config(&svc_a, 0, &history_base, &mbox_base, 120, 120, 25).await;
            assert!(forced.is_ok(), "offline forced take failed: {forced:?}");
            assert_eq!(read_local_holding(&svc_a, &sum_a.identity_key, 0), LocalHolding::Here { seq: 4 });
            // Own release-request was retired from account-holding.
            assert!(state.lock().unwrap().boxes.get(ACCOUNT_HOLDING_BOX).map(|v| v.is_empty()).unwrap_or(true));

            server.abort();
            let _ = std::fs::remove_dir_all(&dir_a);
            let _ = std::fs::remove_dir_all(&dir_b);
        });
    }

    #[test]
    fn merge_arrived_for_spend_fails_closed_on_unreachable_and_allows_404() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let dir = std::env::temp_dir().join(format!("hc-arrived-test-{}", now_ms()));
            let svc = AppServices::open_in(dir.clone(), false).unwrap();
            let _ = svc.create_vault("alice", "Pass1234!", "main").unwrap();

            // 1. Unreachable host must fail closed.
            let err = merge_arrived_for_spend_with_base(&svc, "http://127.0.0.1:1").await;
            assert!(err.is_err(), "merge_arrived_for_spend must fail closed when host is unreachable");

            // 2. Confirmed HTTP 404 (no remote backup) succeeds.
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                if let Ok((mut sock, _)) = listener.accept().await {
                    let mut buf = [0u8; 2048];
                    let _ = sock.read(&mut buf).await;
                    let _ = sock
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                }
            });
            let ok = merge_arrived_for_spend_with_base(&svc, &format!("http://{addr}")).await;
            assert!(ok.is_ok(), "confirmed 404 should allow spend: {ok:?}");
            server.abort();
            let _ = std::fs::remove_dir_all(&dir);
        });
    }

    #[test]
    fn claim_vault_account_reserves_via_if_none_match_and_skips_taken_index() {
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let dir = std::env::temp_dir().join(format!("hc-claim-test-{}", now_ms()));
            let svc = AppServices::open_in(dir.clone(), false).unwrap();
            let _ = svc.create_vault("alice", "Pass1234!", "main").unwrap();
            let a1_key = {
                let g = svc.session.lock().unwrap();
                g.as_ref().unwrap().vault.master.account_private_key(1).unwrap()
            };
            let a1_ik = a1_key.public_key_hex().unwrap().to_ascii_lowercase();
            let taken_rec = sign_holder_record(&a1_key, "other-dev", "held", 1, now_ms()).unwrap();

            let holders: Arc<Mutex<HashMap<String, String>>> = Arc::new(Mutex::new(HashMap::from([(
                a1_ik.clone(),
                serde_json::to_string(&taken_rec).unwrap(),
            )])));
            let saw_if_none_match = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let h_srv = Arc::clone(&holders);
            let inm_srv = Arc::clone(&saw_if_none_match);
            let server = tokio::spawn(async move {
                loop {
                    let Ok((mut sock, _)) = listener.accept().await else { break };
                    let h_srv = Arc::clone(&h_srv);
                    let inm_srv = Arc::clone(&inm_srv);
                    tokio::spawn(async move {
                        let mut buf = Vec::new();
                        let mut tmp = [0u8; 4096];
                        let header_end = loop {
                            let Ok(n) = sock.read(&mut tmp).await else { return };
                            if n == 0 { return; }
                            buf.extend_from_slice(&tmp[..n]);
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                break pos + 4;
                            }
                        };
                        let hdr_str = String::from_utf8_lossy(&buf[..header_end]).to_string();
                        let cl: usize = hdr_str
                            .lines()
                            .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse().ok()))
                            .unwrap_or(0);
                        while buf.len() < header_end + cl {
                            let Ok(n) = sock.read(&mut tmp).await else { return };
                            if n == 0 { break; }
                            buf.extend_from_slice(&tmp[..n]);
                        }
                        let first = hdr_str.lines().next().unwrap_or("");
                        let mut parts = first.split_whitespace();
                        let method = parts.next().unwrap_or("");
                        let path = parts.next().unwrap_or("");
                        let ik = path.strip_prefix("/v1/wallets/").and_then(|s| s.strip_suffix("/holder.json")).unwrap_or("");
                        let body = &buf[header_end..];
                        let (status, resp_body) = if method == "GET" {
                            let g = h_srv.lock().unwrap();
                            match g.get(ik) {
                                Some(j) => ("200 OK", j.clone()),
                                None => ("404 Not Found", "{}".into()),
                            }
                        } else if method == "PUT" {
                            if hdr_str.to_ascii_lowercase().contains("if-none-match: *") {
                                inm_srv.store(true, std::sync::atomic::Ordering::SeqCst);
                            }
                            let mut g = h_srv.lock().unwrap();
                            if g.contains_key(ik) {
                                ("412 Precondition Failed", "{}".into())
                            } else {
                                g.insert(ik.to_string(), String::from_utf8_lossy(body).to_string());
                                ("200 OK", "{\"ok\":true}".into())
                            }
                        } else {
                            ("404 Not Found", "{}".into())
                        };
                        let resp = format!("HTTP/1.1 {status}\r\nETag: \"e1\"\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}", resp_body.len());
                        let _ = sock.write_all(resp.as_bytes()).await;
                    });
                }
            });

            let (row, sum) = claim_vault_account_with_url(&svc, &format!("http://{addr}")).await.unwrap();
            assert_eq!(row.index, 2, "must skip remotely taken a1 and reserve a2");
            assert_eq!(sum.account_index, 2);
            assert!(saw_if_none_match.load(std::sync::atomic::Ordering::SeqCst), "must send If-None-Match: *");
            server.abort();
            let _ = std::fs::remove_dir_all(&dir);
        });
    }

    #[test]
    fn upload_brc39_enforces_head_fail_closed_etag_cas_thin_guard_and_zero_sat_tokens() {
        use std::sync::{Arc, Mutex};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        #[derive(Default)]
        struct MockMode {
            head_status: u16,
            head_etag: Option<String>,
            head_bytes: Option<usize>,
            head_sats: Option<u64>,
            head_actions: Option<u64>,
            put_status: u16,
            last_if_match: Option<String>,
        }

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let mode = Arc::new(Mutex::new(MockMode {
                head_status: 500,
                put_status: 200,
                ..Default::default()
            }));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let m_srv = Arc::clone(&mode);
            let server = tokio::spawn(async move {
                loop {
                    let Ok((mut sock, _)) = listener.accept().await else { break };
                    let m_srv = Arc::clone(&m_srv);
                    tokio::spawn(async move {
                        let mut buf = Vec::new();
                        let mut tmp = [0u8; 4096];
                        let header_end = loop {
                            let Ok(n) = sock.read(&mut tmp).await else { return };
                            if n == 0 { return; }
                            buf.extend_from_slice(&tmp[..n]);
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                break pos + 4;
                            }
                        };
                        let hdr_str = String::from_utf8_lossy(&buf[..header_end]).to_string();
                        let cl: usize = hdr_str
                            .lines()
                            .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse().ok()))
                            .unwrap_or(0);
                        while buf.len() < header_end + cl {
                            let Ok(n) = sock.read(&mut tmp).await else { return };
                            if n == 0 { break; }
                            buf.extend_from_slice(&tmp[..n]);
                        }
                        let first = hdr_str.lines().next().unwrap_or("");
                        let method = first.split_whitespace().next().unwrap_or("");
                        let resp = {
                            let mut g = m_srv.lock().unwrap();
                            if method == "HEAD" {
                                let mut h = format!("HTTP/1.1 {} Status\r\n", g.head_status);
                                if let Some(ref e) = g.head_etag {
                                    h.push_str(&format!("ETag: {e}\r\n"));
                                }
                                if let Some(b) = g.head_bytes {
                                    h.push_str(&format!("Content-Length: {b}\r\n"));
                                }
                                if let Some(s) = g.head_sats {
                                    h.push_str(&format!("X-HandCash-Spendable-Sats: {s}\r\n"));
                                }
                                if let Some(a) = g.head_actions {
                                    h.push_str(&format!("X-HandCash-Action-Count: {a}\r\n"));
                                }
                                h.push_str("Connection: close\r\n\r\n");
                                h
                            } else {
                                // Only capture If-Match for the wallet.brc39 PUT; subsequent
                                // account-meta.json / vault-meta.json replication PUTs run after it.
                                let path = first.split_whitespace().nth(1).unwrap_or("");
                                if path.contains("brc39") || !path.contains("meta.json") {
                                    g.last_if_match = hdr_str.lines().find_map(|l| {
                                        let (k, v) = l.split_once(':')?;
                                        k.eq_ignore_ascii_case("if-match").then(|| v.trim().to_string())
                                    });
                                }
                                format!("HTTP/1.1 {} Status\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}", g.put_status)
                            }
                        };
                        let _ = sock.write_all(resp.as_bytes()).await;
                    });
                }
            });

            let dir = std::env::temp_dir().join(format!("hc-upload-guards-{}", now_ms()));
            let svc = AppServices::open_in(dir.clone(), true).unwrap();
            let (sum, _) = svc.create_vault("alice", "Pass1234!", "test").unwrap();
            let base = format!("http://{addr}");

            // Import a 0-sat token UTXO in `bntft` (0 displayed sats, 0 activity rows).
            let tok_txid = "33".repeat(32);
            let brc38 = json!({
                "brc": 38,
                "tables": {
                    "outputBaskets": [{ "basketId": 1, "name": "bntft" }],
                    "transactions": [{ "transactionId": 1, "txid": tok_txid, "status": "completed", "satoshis": 0 }],
                    "outputs": [{ "outputId": 1, "transactionId": 1, "txid": tok_txid, "vout": 0, "satoshis": 0, "basketId": 1, "spendable": true, "change": false }]
                }
            });
            svc.engine.import_brc38(&sum.account_id, sum.generation, brc38.to_string()).await.unwrap();

            // 1. HEAD HTTP 500 fails closed.
            let err = upload_brc39_cloud_with_base(&svc, &base, b"payload", true, false).await.unwrap_err();
            assert!(err.contains("remote metadata probe failed"), "got: {err}");

            // 2. HEAD 200 without ETag fails closed.
            {
                let mut g = mode.lock().unwrap();
                g.head_status = 200;
                g.head_etag = None;
                g.head_bytes = Some(1024);
                g.head_sats = Some(0);
                g.head_actions = Some(0);
            }
            let err = upload_brc39_cloud_with_base(&svc, &base, b"payload", true, false).await.unwrap_err();
            assert!(err.contains("no ETag"), "got: {err}");

            // 3. Thin-history overwrite refused when remote has richer balance (50_000 sats vs 0) and at least as many actions.
            {
                let mut g = mode.lock().unwrap();
                g.head_etag = Some("\"e1\"".into());
                g.head_sats = Some(50_000);
                g.head_actions = Some(5);
            }
            let err = upload_brc39_cloud_with_base(&svc, &base, b"payload", true, false).await.unwrap_err();
            assert!(err.contains("thin local overwrite"), "got: {err}");

            // 4. 0-sat token account succeeds when remote is 0 sats + valid ETag, sending If-Match.
            {
                let mut g = mode.lock().unwrap();
                g.head_sats = Some(0);
                g.head_actions = Some(0);
                g.put_status = 200;
            }
            let ok = upload_brc39_cloud_with_base(&svc, &base, b"payload", true, false).await;
            assert!(ok.is_ok(), "0-sat token account upload must succeed: {ok:?}");
            assert_eq!(mode.lock().unwrap().last_if_match.as_deref(), Some("\"e1\""));

            // 5. HTTP 412 CAS conflict surfaces cleanly.
            mode.lock().unwrap().put_status = 412;
            let err = upload_brc39_cloud_with_base(&svc, &base, b"payload", true, false).await.unwrap_err();
            assert!(err.contains("412"), "got: {err}");

            server.abort();
            let _ = std::fs::remove_dir_all(&dir);
        });
    }

    #[test]
    fn upload_failure_blocks_release_and_displaced_handover_settles_journals_and_voids_unbroadcast() {
        use std::sync::{Arc, Mutex};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let saw_holder_put = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let notice_puts = Arc::new(Mutex::new(0usize));
            let mbox_sent = Arc::new(Mutex::new(Vec::<String>::new()));

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let shp = Arc::clone(&saw_holder_put);
            let np = Arc::clone(&notice_puts);
            let ms = Arc::clone(&mbox_sent);
            let server = tokio::spawn(async move {
                loop {
                    let Ok((mut sock, _)) = listener.accept().await else { break };
                    let shp = Arc::clone(&shp);
                    let np = Arc::clone(&np);
                    let ms = Arc::clone(&ms);
                    tokio::spawn(async move {
                        let mut buf = Vec::new();
                        let mut tmp = [0u8; 4096];
                        let header_end = loop {
                            let Ok(n) = sock.read(&mut tmp).await else { return };
                            if n == 0 { return; }
                            buf.extend_from_slice(&tmp[..n]);
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                break pos + 4;
                            }
                        };
                        let hdr_str = String::from_utf8_lossy(&buf[..header_end]).to_string();
                        let cl: usize = hdr_str
                            .lines()
                            .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse().ok()))
                            .unwrap_or(0);
                        while buf.len() < header_end + cl {
                            let Ok(n) = sock.read(&mut tmp).await else { return };
                            if n == 0 { break; }
                            buf.extend_from_slice(&tmp[..n]);
                        }
                        let first = hdr_str.lines().next().unwrap_or("");
                        let mut parts = first.split_whitespace();
                        let method = parts.next().unwrap_or("");
                        let path = parts.next().unwrap_or("");
                        let body = &buf[header_end..];
                        let (status, resp_body) = if path.ends_with("/wallet.brc39") {
                            // Simulate BRC-39 upload failure (HEAD 404, PUT 500)
                            if method == "HEAD" { ("404 Not Found", String::new()) } else { ("500 Internal Server Error", "{}".into()) }
                        } else if path.ends_with("/holder.json") {
                            if method == "PUT" {
                                shp.store(true, std::sync::atomic::Ordering::SeqCst);
                            }
                            ("200 OK", "{\"ok\":true}".into())
                        } else if path.ends_with("/notices.journal") {
                            if method == "GET" {
                                ("404 Not Found", "{}".into())
                            } else {
                                *np.lock().unwrap() += 1;
                                ("200 OK", "{\"ok\":true}".into())
                            }
                        } else if path == "/v1/messagebox/sendMessage" {
                            if let Ok(v) = serde_json::from_slice::<serde_json::Value>(body) {
                                if let Some(b) = v["message"]["body"].as_str() {
                                    ms.lock().unwrap().push(b.to_string());
                                }
                            }
                            ("200 OK", "{\"status\":\"success\"}".into())
                        } else {
                            ("404 Not Found", "{}".into())
                        };
                        let resp = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}", resp_body.len());
                        let _ = sock.write_all(resp.as_bytes()).await;
                    });
                }
            });

            let dir = std::env::temp_dir().join(format!("hc-handover-test-{}", now_ms()));
            let svc = AppServices::open_in(dir.clone(), true).unwrap();
            let (sum, _) = svc.create_vault("alice", "Pass1234!", "test").unwrap();
            let key = {
                let g = svc.session.lock().unwrap();
                g.as_ref().unwrap().vault.master.account_private_key(0).unwrap()
            };
            let base = format!("http://{addr}");
            let mbox_base = format!("http://{addr}/v1/messagebox");
            let client = reqwest::Client::new();

            // 1. Upload failure MUST block release_account_record (holder.json PUT never sent).
            complete_accepted_release_with_client(
                &svc, &client, &base, &sum.identity_key, 0, &sum.identity_key, &key, "dev-a", "dev-b", 1, true,
            ).await;
            assert!(!saw_holder_put.load(std::sync::atomic::Ordering::SeqCst), "upload failure must block holder.json release");
            assert!(read_local_holding(&svc, &sum.identity_key, 0).is_here());

            // 2. Seed an unbroadcast tx + owed BRC-29 notice + custody entry, then mark Elsewhere.
            let unb_txid = "44".repeat(32);
            // Record owed notice and custody entry.
            assert!(journal_owed_notice(&svc, "test", &sum.identity_key, &unb_txid, 0, 1000, "02aa", "p", "s", Some("AQID")));
            assert_eq!(append_custody_entries(&svc, "test", &sum.identity_key, &[json!({ "k": "out", "op": format!("{}.0", "55".repeat(32)), "sats": 1000 })]), 1);

            // Transition to Elsewhere -> enqueues handover and stops background.
            set_local_holding(&svc, &sum.identity_key, 0, &sum.identity_key, &LocalHolding::Elsewhere { seq: 2, device_id: Some("dev-b".into()) });
            assert!(!read_pending_handovers(&svc).is_empty());

            // Flush handover -> pushes sealed custody part to account-holding and clears pending list.
            flush_pending_handovers_with_urls(&svc, &base, &mbox_base).await;
            assert!(read_pending_handovers(&svc).is_empty());
            let sent = mbox_sent.lock().unwrap().clone();
            assert_eq!(sent.len(), 1, "expected 1 sealed custody handover part");
            let sent_raw = BASE64.decode(sent[0].trim()).expect("X25519 handover base64");
            assert_eq!(&sent_raw[0..4], &X25519_SEAL_MAGIC, "handover must seal with X25519 HCX1, not BRC-2/78");
            let wrong_key = SecretKeyBytes::random();
            assert!(open_handover_from_self(&wrong_key, &sum.identity_key, &sent[0]).is_none());
            let opened = open_handover_from_self(&key, &sum.identity_key, &sent[0]).unwrap();
            let part = parse_handover_part(&opened, &sum.identity_key).unwrap();
            assert_eq!(part.kind.as_deref(), Some("custody"));
            // Legacy BRC-78 handover payloads remain readable for cross-version migration.
            let legacy_env = seal_peer_message(&key, &sum.identity_key, &opened).unwrap();
            assert_eq!(open_handover_from_self(&key, &sum.identity_key, &legacy_env).as_deref(), Some(opened.as_str()));

            // Sealed journal round-trip parity check.
            let root = notice_journal_root(&svc, "test", &sum.identity_key);
            let entries = notice_journal_entries(&svc, "test", &sum.identity_key);
            let sealed = seal_journal(NOTICE_JOURNAL_INFO, &key, &sum.identity_key, &root, &entries).unwrap();
            let reopened = open_journal(NOTICE_JOURNAL_INFO, &key, &sum.identity_key, &sealed).unwrap();
            assert_eq!(reopened.len(), entries.len());
            assert_eq!(void_journal_notices(&svc, "test", &sum.identity_key, &[unb_txid.clone()]), 1);
            assert!(notice_journal_settled(&svc, "test", &sum.identity_key, &unb_txid, 0));
            let sync_res = sync_notice_journal_with_base(&svc, &base, "test", &key, &sum.identity_key).await.unwrap();
            assert!(sync_res.pushed);
            assert_eq!(*notice_puts.lock().unwrap(), 1);

            server.abort();
            let _ = std::fs::remove_dir_all(&dir);
        });
    }

    #[test]
    fn reconcile_discovers_newly_spun_up_remote_account_without_clicking_add() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let store: std::sync::Arc<std::sync::Mutex<HashMap<String, (String, String)>>> =
                std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let store_srv = std::sync::Arc::clone(&store);
            let server = tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut seq_etag = 0u64;
                loop {
                    let Ok((mut sock, _)) = listener.accept().await else { break };
                    let st = std::sync::Arc::clone(&store_srv);
                    seq_etag += 1;
                    let etag_num = seq_etag;
                    tokio::spawn(async move {
                        let mut buf = vec![0u8; 65536];
                        let n = sock.read(&mut buf).await.unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let first = req.lines().next().unwrap_or("");
                        let mut parts = first.split_whitespace();
                        let method = parts.next().unwrap_or("GET");
                        let path = parts.next().unwrap_or("/").to_string();
                        let body = req.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("").to_string();
                        let has_inm = req.to_ascii_lowercase().contains("if-none-match: *");
                        let (status, extra_hdr, resp_body) = {
                            let mut g = st.lock().unwrap();
                            if method == "GET" && path.ends_with("/holder.json") {
                                if let Some((b, et)) = g.get(&path) {
                                    ("200 OK", format!("ETag: {et}\r\n"), b.clone())
                                } else {
                                    ("404 Not Found", String::new(), "{}".into())
                                }
                            } else if method == "PUT" && path.ends_with("/holder.json") {
                                if has_inm && g.contains_key(&path) {
                                    ("412 Precondition Failed", String::new(), "{}".into())
                                } else {
                                    let et = format!("\"e{etag_num}\"");
                                    g.insert(path, (body.clone(), et.clone()));
                                    ("200 OK", format!("ETag: {et}\r\n"), body)
                                }
                            } else {
                                ("404 Not Found", String::new(), "{}".into())
                            }
                        };
                        let resp = format!(
                            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{extra_hdr}Content-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                            resp_body.len()
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                    });
                }
            });

            let base = format!("http://{addr}");
            let dir_a = std::env::temp_dir().join(format!("hc-disc-a-{}-{}", std::process::id(), now_ms()));
            let dir_b = std::env::temp_dir().join(format!("hc-disc-b-{}-{}", std::process::id(), now_ms()));
            let svc_a = AppServices::open_in(dir_a.clone(), false).unwrap();
            let svc_b = AppServices::open_in(dir_b.clone(), false).unwrap();
            let _ = svc_a.durable.set(crate::state::DEVICE_ID_STORAGE_KEY, "dev-a", false);
            let _ = svc_b.durable.set(crate::state::DEVICE_ID_STORAGE_KEY, "dev-b", false);
            let phrase = "absurd avoid scissors anxiety gather lottery category door army half long cage bachelor another expect people blade school educate curtain scrub monitor lady beyond";
            let _ = svc_a
                .restore_vault("alice", phrase, "", "Pass1234!", "main", handcash_primitives::keys::MnemonicScheme::Brc157)
                .unwrap();
            let _ = svc_b
                .restore_vault("alice", phrase, "", "Pass1234!", "main", handcash_primitives::keys::MnemonicScheme::Brc157)
                .unwrap();

            // Device A finishes initial reconcile (only account 0 exists; marked discovered).
            reconcile_vault_holdings_with_url(&svc_a, &base, None).await;
            assert_eq!(svc_a.list_vault_accounts().len(), 1);

            // Device B spins up Wallet 1 via claim_vault_account_with_url.
            let (row1, _) = claim_vault_account_with_url(&svc_b, &base).await.unwrap();
            assert_eq!(row1.index, 1);

            // Device A reconciles again (without hitting '+') -> must immediately discover Wallet 1.
            let snap_before = svc_a.read_snapshot();
            reconcile_vault_holdings_with_url(&svc_a, &base, None).await;
            let list_a = svc_a.list_vault_accounts();
            assert_eq!(list_a.len(), 2, "expected Wallet 1 discovered on Device A, got {list_a:?}");
            assert_eq!(list_a[1].index, 1);
            assert!(!list_a[1].held_here);
            assert!(read_pending_handovers(&svc_a).is_empty(), "discovering a remote account must not enqueue a handover");
            let snap_after = svc_a.read_snapshot();
            assert_ne!(snap_before, snap_after);
            assert_eq!(snap_after.vault_accounts.len(), 2);

            server.abort();
            let _ = std::fs::remove_dir_all(&dir_a);
            let _ = std::fs::remove_dir_all(&dir_b);
        });
    }

    #[test]
    fn rejects_history_backup_url_bypasses_and_plaintext_non_loopback() {
        // Must reject host-prefix tricks, userinfo tricks, non-loopback http, and non-http schemes (`HC-S40-02`).
        for bad in [
            "http://127.0.0.1.evil.tld/v1",
            "http://localhost.evil.tld/v1",
            "http://localhost@evil.tld/v1",
            "http://127.0.0.1@evil.tld/v1",
            "https://user:pass@brc-cloud.handcash.io",
            "http://brc-cloud.handcash.io",
            "http://example.com/v1",
            "http://0.0.0.0:8080/v1",
            "http://169.254.169.254/latest",
            "http://[::]:8080/v1",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "",
        ] {
            assert!(
                validate_history_backup_url(bad).is_err(),
                "expected history backup URL to be rejected: {bad}"
            );
            assert!(
                validate_log_upload_url(bad).is_err(),
                "expected log upload URL to be rejected: {bad}"
            );
        }

        // Valid HTTPS and strict loopback HTTP URLs must pass.
        for good in [
            "https://handcash.io/services",
            "https://brc-cloud.handcash.io",
            "https://brc-cloud.handcash.io/",
            "http://127.0.0.1:8080",
            "http://[::1]:8080",
            "http://localhost:8080",
        ] {
            assert!(
                validate_history_backup_url(good).is_ok(),
                "expected valid URL to pass: {good}"
            );
        }
    }

    #[test]
    fn handcash_request_v1_preimage_matches_brc_cloud_and_ts_contract() {
        let sk = SecretKeyBytes::random();
        let ik = sk.public_key_hex().unwrap().to_ascii_lowercase();
        let ts = 1_700_000_000_000i64;
        let msg_url = "https://brc-cloud.bcryderman.workers.dev/v1/messagebox/sendMessage";
        let body = br#"{"message":{"messageBox":"inbox"}}"#;

        // Canonical 8-header BOUND_HEADERS form (matches src/wallet/identityRequestAuth.ts & BRC-CLOUD).
        let headers = signed_identity_request_headers(
            &sk,
            "messagebox",
            "POST",
            msg_url,
            "application/json",
            body,
            ts,
            "",
            "",
            "",
        )
        .unwrap();
        let nonce = &headers[2].1;
        let sig = &headers[3].1;
        let expected_preimage = json!([
            "HandCash-request-v1",
            "messagebox",
            "POST",
            "/v1/messagebox/sendMessage",
            ts,
            nonce,
            encode_hex(&sha256(body)),
            [
                ["content-type", "application/json"],
                ["content-disposition", ""],
                ["x-handcash-recipient", ""],
                ["x-brc33-recipient", ""],
                ["x-handcash-filename", ""],
                ["x-brc33-filename", ""],
                ["x-handcash-exported-at", ""],
                ["if-match", ""],
            ],
        ])
        .to_string();
        let actual_preimage = build_identity_request_preimage(
            "messagebox",
            "POST",
            msg_url,
            "application/json",
            body,
            ts,
            nonce,
            "",
            "",
            "",
            "",
        )
        .unwrap();
        assert_eq!(actual_preimage, expected_preimage);
        assert!(!actual_preimage.contains("[\"host\""));
        assert!(verify_compact_sig(&ik, expected_preimage.as_bytes(), sig));
        assert!(verify_identity_request_signature(
            &ik,
            "messagebox",
            "POST",
            msg_url,
            "application/json",
            body,
            ts,
            nonce,
            "",
            "",
            "",
            "",
            sig,
        ));
        // Tampering scope, path, or body fails verification.
        assert!(!verify_identity_request_signature(
            &ik,
            "history",
            "POST",
            msg_url,
            "application/json",
            body,
            ts,
            nonce,
            "",
            "",
            "",
            "",
            sig,
        ));
        assert!(!verify_identity_request_signature(
            &ik,
            "messagebox",
            "POST",
            msg_url,
            "application/json",
            b"tampered",
            ts,
            nonce,
            "",
            "",
            "",
            "",
            sig,
        ));
        // Legacy 10-header form (when spendable_sats/action_count are sent on PUT) matches BRC-CLOUD LEGACY_BOUND_HEADERS.
        let hist_url = format!("https://brc-cloud.handcash.io/v1/wallets/{ik}/wallet.brc39");
        let put_headers = signed_identity_request_headers(
            &sk,
            "history",
            "PUT",
            &hist_url,
            BRC39_MEDIA,
            b"payload",
            ts,
            "1700000000000",
            "1000",
            "2",
        )
        .unwrap();
        let put_nonce = &put_headers[2].1;
        let put_sig = &put_headers[3].1;
        assert!(verify_identity_request_signature(
            &ik,
            "history",
            "PUT",
            &hist_url,
            BRC39_MEDIA,
            b"payload",
            ts,
            put_nonce,
            "1700000000000",
            "1000",
            "2",
            "",
            put_sig,
        ));
        // Malformed URL without host still fails closed.
        assert!(build_identity_request_preimage(
            "history",
            "GET",
            "/relative/only",
            "",
            &[],
            ts,
            nonce,
            "",
            "",
            "",
            "",
        )
        .is_err());
    }

    #[test]
    fn rejects_plaintext_json_and_non_wdat_backup_payloads() {
        let plain = br#"{"brc":38,"schema":"brc-38","tables":{"outputs":[],"transactions":[]}}"#;
        assert!(require_brc39_ciphertext_bytes(plain).is_err());
        assert!(require_brc39_ciphertext_bytes(b"").is_err());
        assert!(require_brc39_ciphertext_bytes(b"WDATshort").is_err());

        let mut wdat = vec![0u8; 96];
        wdat[0..4].copy_from_slice(&handcash_primitives::brc39::MAGIC);
        assert!(require_brc39_ciphertext_bytes(&wdat).is_ok());
    }

    #[test]
    fn refuses_brc39_upload_when_local_holding_is_released_without_device_id() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let dir = std::env::temp_dir().join(format!("hc-released-upload-{}", now_ms()));
            let svc = AppServices::open_in(dir.clone(), true).unwrap();
            let (sum, _) = svc.create_vault("alice", "Pass1234!", "test").unwrap();
            let master_ik = {
                let g = svc.session.lock().unwrap();
                g.as_ref().unwrap().vault.record.identity_key.clone()
            };
            // Transition local holding to released (`Elsewhere { seq: 2, device_id: None }`).
            set_local_holding(
                &svc,
                &master_ik,
                sum.account_index,
                &sum.identity_key,
                &LocalHolding::Elsewhere { seq: 2, device_id: None },
            );
            // Must refuse upload BEFORE any network call (`HC-S19-01`).
            let err = upload_brc39_cloud_with_base(
                &svc,
                "http://127.0.0.1:9",
                b"payload",
                true,
                true,
            )
            .await
            .unwrap_err();
            assert!(
                err.contains("held on another device"),
                "expected displaced-holder refusal for released holding, got: {err}"
            );
            let _ = std::fs::remove_dir_all(&dir);
        });
    }

    #[test]
    fn release_accept_binding_rejects_non_holder_devices() {
        let sk = SecretKeyBytes::random();
        let nonce = "aa".repeat(16);
        let acc_holder = build_signed_release_accept(&sk, "dev-holder", &nonce, 1_700_000_000_000).unwrap();
        let acc_rogue = build_signed_release_accept(&sk, "dev-rogue", &nonce, 1_700_000_000_000).unwrap();
        let acc_self = build_signed_release_accept(&sk, "dev-mover", &nonce, 1_700_000_000_000).unwrap();

        assert!(release_accept_matches_holder(&acc_holder, &nonce, "dev-mover", Some("dev-holder")));
        assert!(!release_accept_matches_holder(&acc_rogue, &nonce, "dev-mover", Some("dev-holder")));
        assert!(!release_accept_matches_holder(&acc_self, &nonce, "dev-mover", Some("dev-holder")));
        assert!(!release_accept_matches_holder(&acc_holder, &"bb".repeat(16), "dev-mover", Some("dev-holder")));
    }

    #[test]
    fn handover_fails_closed_without_voiding_when_chunking_exceeds_limit() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let dir = std::env::temp_dir().join(format!("hc-handover-failclosed-{}", now_ms()));
            let svc = AppServices::open_in(dir.clone(), true).unwrap();
            let (sum, _) = svc.create_vault("alice", "Pass1234!", "test").unwrap();
            let master_ik = {
                let g = svc.session.lock().unwrap();
                g.as_ref().unwrap().vault.record.identity_key.clone()
            };
            let unb_txid = "99".repeat(32);
            let brc38 = json!({
                "brc": 38,
                "tables": {
                    "outputBaskets": [{ "basketId": 1, "name": "default" }],
                    "transactions": [{ "transactionId": 1, "txid": unb_txid, "status": "unproven", "isOutgoing": true, "satoshis": -1000, "description": "Pending" }],
                    "outputs": []
                }
            });
            svc.engine.import_brc38(&sum.account_id, sum.generation, brc38.to_string()).await.unwrap();
            assert!(journal_owed_notice(&svc, "test", &sum.identity_key, &unb_txid, 0, 1000, "02aa", "p", "s", Some("AQID")));
            assert!(!notice_journal_settled(&svc, "test", &sum.identity_key, &unb_txid, 0));

            // Oversize custody journal entry (> HANDOVER_PART_CHARS * HANDOVER_MAX_PARTS chars) triggers chunking failure.
            let huge = "x".repeat(HANDOVER_PART_CHARS * HANDOVER_MAX_PARTS + 1024);
            append_custody_entries(&svc, "test", &sum.identity_key, &[json!({ "blob": huge })]);

            // Displace account -> enqueues pending handover.
            set_local_holding(
                &svc,
                &master_ik,
                0,
                &sum.identity_key,
                &LocalHolding::Elsewhere { seq: 5, device_id: Some("dev-other".into()) },
            );
            assert!(!read_pending_handovers(&svc).is_empty());

            // Flush must fail closed: do NOT tombstone owed notice, do NOT void unbroadcast tx, keep pending handover (`HC-S19-03`).
            flush_pending_handovers_with_urls(&svc, "http://127.0.0.1:9", "http://127.0.0.1:9").await;
            assert!(!read_pending_handovers(&svc).is_empty(), "pending handover must remain queued");
            assert!(!notice_journal_settled(&svc, "test", &sum.identity_key, &unb_txid, 0), "owed notice must not be tombstoned on chunking failure");
            assert_eq!(svc.engine.list_unbroadcast_txids(&sum.account_id).unwrap(), vec![unb_txid.clone()], "unbroadcast tx must not be voided on chunking failure");

            // Also verify `settle_journal_notice` marks owed notice settled atomically (`HC-S19-04`).
            assert!(settle_journal_notice(&svc, "test", &sum.identity_key, &unb_txid, 0));
            assert!(notice_journal_settled(&svc, "test", &sum.identity_key, &unb_txid, 0));

            let _ = std::fs::remove_dir_all(&dir);
        });
    }

    #[test]
    fn reclaiming_account_here_clears_pending_handover_and_flush_drops_stale_entry() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let dir = std::env::temp_dir().join(format!("hc-handover-reclaim-{}", now_ms()));
            let svc = AppServices::open_in(dir.clone(), true).unwrap();
            let (sum, _) = svc.create_vault("alice", "Pass1234!", "test").unwrap();
            let master_ik = {
                let g = svc.session.lock().unwrap();
                g.as_ref().unwrap().vault.record.identity_key.clone()
            };
            let unb_txid = "aa".repeat(32);
            let brc38 = json!({
                "brc": 38,
                "tables": {
                    "outputBaskets": [{ "basketId": 1, "name": "default" }],
                    "transactions": [{ "transactionId": 1, "txid": unb_txid, "status": "unproven", "isOutgoing": true, "satoshis": -1000, "description": "Pending" }],
                    "outputs": []
                }
            });
            svc.engine.import_brc38(&sum.account_id, sum.generation, brc38.to_string()).await.unwrap();
            assert!(journal_owed_notice(&svc, "test", &sum.identity_key, &unb_txid, 0, 1000, "02aa", "p", "s", Some("AQID")));

            // 1. Displacing enqueues pending handover; reclaiming to Here clears it immediately.
            set_local_holding(
                &svc,
                &master_ik,
                0,
                &sum.identity_key,
                &LocalHolding::Elsewhere { seq: 5, device_id: Some("dev-other".into()) },
            );
            assert_eq!(read_pending_handovers(&svc).len(), 1);
            set_local_holding(
                &svc,
                &master_ik,
                0,
                &sum.identity_key,
                &LocalHolding::Here { seq: 6 },
            );
            assert!(read_pending_handovers(&svc).is_empty(), "reclaiming account here must clear pending handover");

            // 2. Legacy stale entry persisted while account is already Here is cleared on flush without voiding/tombstoning.
            enqueue_pending_handover(&svc, &master_ik, 0, &sum.identity_key, now_ms());
            assert_eq!(read_pending_handovers(&svc).len(), 1);
            flush_pending_handovers_with_urls(&svc, "http://127.0.0.1:9", "http://127.0.0.1:9").await;
            assert!(read_pending_handovers(&svc).is_empty(), "flush must clear stale pending handover when account is held here");
            assert!(!notice_journal_settled(&svc, "test", &sum.identity_key, &unb_txid, 0), "owed notice must not be tombstoned for held account");
            assert_eq!(svc.engine.list_unbroadcast_txids(&sum.account_id).unwrap(), vec![unb_txid], "unbroadcast tx must not be voided for held account");

            let _ = std::fs::remove_dir_all(&dir);
        });
    }

    #[test]
    fn legacy_cloud_holding_vault_resolves_cloud_url_while_explicit_optout_stays_none() {
        let dir = std::env::temp_dir().join(format!("hc-legacy-cloud-hold-{}", now_ms()));
        let _ = std::fs::remove_dir_all(&dir);
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (sum, _) = svc.create_vault("alice", "StrongPass1234!", "main").unwrap();

        // Fresh vault with no cloud holding metadata stays file-only (P0-5).
        assert_eq!(resolved_history_base_url(&svc), None);

        // Seed a legacy pre-opt-out vault-accounts record with an elsewhere account and seq > 0,
        // with NO HISTORY_BACKUP_PREFS_KEY saved.
        let store_key = format!("{}{}", crate::state::VAULT_ACCOUNTS_PREFIX, sum.identity_key);
        let legacy_accounts = json!({
            "version": 1,
            "masterIdentityKey": sum.identity_key,
            "activeIndex": 0,
            "accounts": [
                {"index": 0, "name": "Primary", "identityKey": sum.identity_key, "holding": {"kind": "here", "seq": 3}},
                {"index": 5, "name": "Wallet 5", "identityKey": "03e89e3d48736fb60577fb7f19f5d7e78317cb5dad64ba5148bf4bff9938b409e1", "holding": {"kind": "elsewhere", "deviceId": "dev-other", "seq": 1}}
            ]
        });
        svc.durable.set(&store_key, &legacy_accounts.to_string(), false);

        assert_eq!(
            resolved_history_base_url(&svc).as_deref(),
            Some(crate::state::SUGGESTED_HISTORY_BACKUP_BASE_URL)
        );

        // Explicit file-only opt-out overrides the legacy fallback and stays None.
        svc.save_history_backup_prefs(&crate::state::HistoryBackupPrefs {
            base_url: String::new(),
            ..Default::default()
        });
        assert_eq!(resolved_history_base_url(&svc), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn viewed_readonly_overlay_adds_unindexed_chain_and_brc29_without_double_counting_or_resurrecting_spent() {
        let spent_tx = "aa".repeat(32);
        let existing_tx = "bb".repeat(32);
        let root_p2pkh_tx = "cc".repeat(32);
        let brc29_tx = "dd".repeat(32);
        let brc38 = json!({
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }],
                "transactions": [
                    { "transactionId": 1, "txid": existing_tx, "status": "completed", "isOutgoing": false, "satoshis": 10000, "description": "Existing", "created_at": 1700000001000i64 },
                    { "transactionId": 2, "txid": spent_tx, "status": "completed", "isOutgoing": false, "satoshis": 5000, "description": "Spent", "created_at": 1700000002000i64 }
                ],
                "outputs": [
                    { "transactionId": 1, "vout": 0, "basketId": 1, "satoshis": 10000, "spendable": true },
                    { "transactionId": 2, "vout": 0, "basketId": 1, "satoshis": 5000, "spendable": false, "spentBy": 99 }
                ]
            }
        }).to_string();

        let mut snap = crate::state::parse_brc38_readonly_snapshot(&brc38, "main").unwrap();
        let (mut seen_txs, mut seen_ops) = extract_brc38_seen_txs_and_outpoints(&brc38);
        assert_eq!(snap.balance.displayed_sats, 10_000);

        let addr_utxos = vec![
            handcash_net::AddressUnspentRow { txid: existing_tx.clone(), vout: 0, satoshis: 10_000, height: Some(900_000) }, // duplicate
            handcash_net::AddressUnspentRow { txid: spent_tx.clone(), vout: 0, satoshis: 5_000, height: Some(900_001) },     // spent in BRC-38
            handcash_net::AddressUnspentRow { txid: root_p2pkh_tx.clone(), vout: 3, satoshis: 213_068, height: Some(980_238) }, // new!
            handcash_net::AddressUnspentRow { txid: "ee".repeat(32), vout: 0, satoshis: 1, height: Some(980_238) },             // 1-sat ordinal ignored
        ];
        let notices = vec![
            crate::messagebox::StoredPeerBrc29Notice {
                txid: brc29_tx.clone(),
                output_index: 3,
                satoshis: 1_390_821,
                recipient_identity_key: "03e89e3d48".into(),
                derivation_prefix: "p".into(),
                derivation_suffix: "s".into(),
                messagebox: None,
                memo: "From Wallet 3".into(),
                status: "delivered".into(),
                created_at_ms: 1797092524701,
                delivered_at_ms: Some(1797164647395),
            },
            crate::messagebox::StoredPeerBrc29Notice {
                txid: "ff".repeat(32),
                output_index: 0,
                satoshis: 50_000,
                recipient_identity_key: "03e89e3d48".into(),
                derivation_prefix: "p".into(),
                derivation_suffix: "s".into(),
                messagebox: None,
                memo: String::new(),
                status: "void".into(), // void ignored
                created_at_ms: 1797092524702,
                delivered_at_ms: None,
            },
        ];

        let added = apply_viewed_readonly_funds_overlay(&mut snap, &mut seen_txs, &mut seen_ops, &addr_utxos, &notices);
        assert_eq!(added, 213_068 + 1_390_821);
        assert_eq!(snap.balance.displayed_sats, 10_000 + 213_068 + 1_390_821);
        assert_eq!(snap.balance.spendable_utxo_count, 3);
        assert!(snap.activity.iter().any(|a| a.txid.as_deref() == Some(root_p2pkh_tx.as_str())));
        assert!(snap.activity.iter().any(|a| a.txid.as_deref() == Some(brc29_tx.as_str()) && a.title == "From Wallet 3"));
    }

    #[test]
    fn parse_brc38_readonly_snapshot_includes_unspent_change_for_live_txs() {
        let live_tx = "11".repeat(32);
        let failed_tx = "22".repeat(32);
        let spent_mined_tx = "33".repeat(32);
        let invalidated_tx = "44".repeat(32);
        let brc38 = json!({
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }],
                "transactions": [
                    { "transactionId": 1, "txid": live_tx, "status": "unproven", "isOutgoing": false, "satoshis": 12000 },
                    { "transactionId": 2, "txid": failed_tx, "status": "failed", "isOutgoing": false, "satoshis": 9000 },
                    { "transactionId": 3, "txid": spent_mined_tx, "status": "completed", "isOutgoing": false, "satoshis": 7899555 },
                    { "transactionId": 4, "txid": invalidated_tx, "status": "invalidated", "isOutgoing": false, "satoshis": 2642017 }
                ],
                "outputs": [
                    { "transactionId": 1, "vout": 0, "basketId": 1, "satoshis": 12000, "spendable": false, "change": true },
                    { "transactionId": 1, "vout": 0, "basketId": 1, "satoshis": 12000, "spendable": false, "change": true },
                    { "transactionId": 2, "vout": 0, "basketId": 1, "satoshis": 9000, "spendable": false, "change": true },
                    { "transactionId": 3, "vout": 0, "basketId": 1, "satoshis": 7899555, "spendable": false, "change": true },
                    { "transactionId": 4, "vout": 0, "basketId": 1, "satoshis": 2642017, "spendable": false, "change": true },
                    { "transactionId": 99, "txid": "55".repeat(32), "vout": 0, "basketId": 1, "satoshis": 5000, "spendable": false, "change": true }
                ]
            }
        }).to_string();
        let snap = crate::state::parse_brc38_readonly_snapshot(&brc38, "main").unwrap();
        assert_eq!(snap.balance.spendable_sats, 0);
        assert_eq!(snap.balance.pending_change_sats, 12_000);
        assert_eq!(snap.balance.displayed_sats, 12_000);
        assert_eq!(snap.balance.spendable_utxo_count, 0);
    }

    #[test]
    fn parse_brc38_readonly_snapshot_recovers_transferred_item_metadata_and_origin_art() {
        use base64::Engine as _;
        let origin_tx = "33".repeat(32);
        let tip_tx = "44".repeat(32);
        let bnt_tx = "55".repeat(32);
        let png_bytes = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        // Build minimal 1Sat ord envelope: OP_FALSE OP_IF "ord" OP_1 "image/png" OP_0 <png_bytes> OP_ENDIF
        let mut script = vec![0x00, 0x63, 0x03, b'o', b'r', b'd', 0x51, 0x09];
        script.extend_from_slice(b"image/png");
        script.push(0x00);
        script.push(png_bytes.len() as u8);
        script.extend_from_slice(&png_bytes);
        script.push(0x68);
        let script_b64 = base64::engine::general_purpose::STANDARD.encode(&script);
        let origin_op = format!("{origin_tx}_0");
        let origin_dot = format!("{origin_tx}.0");
        let tip_dot = format!("{tip_tx}.1");
        let bnt_dot = format!("{bnt_tx}.0");

        let brc38 = json!({
            "tables": {
                "outputBaskets": [
                    { "basketId": 1, "name": "1sat" },
                    { "basketId": 2, "name": "bntnft" }
                ],
                "outputTags": [
                    { "outputTagId": 1, "tag": "name:Candy Cane", "isDeleted": false },
                    { "outputTagId": 2, "tag": "bntnft:3185ad86a371e7570ad9e0e70356d02115c34892", "isDeleted": false }
                ],
                "outputTagMap": [
                    { "outputId": 3, "outputTagId": 1, "isDeleted": false },
                    { "outputId": 3, "outputTagId": 2, "isDeleted": false }
                ],
                "transactions": [
                    { "transactionId": 1, "txid": origin_tx, "status": "completed", "isOutgoing": false, "satoshis": 1 },
                    { "transactionId": 2, "txid": tip_tx, "status": "completed", "isOutgoing": false, "satoshis": 1 },
                    { "transactionId": 3, "txid": bnt_tx, "status": "completed", "isOutgoing": false, "satoshis": 1 }
                ],
                "outputs": [
                    {
                        "outputId": 1,
                        "transactionId": 1,
                        "vout": 0,
                        "basketId": 1,
                        "satoshis": 1,
                        "spendable": false,
                        "spentBy": 2,
                        "lockingScript": script_b64
                    },
                    {
                        "outputId": 2,
                        "transactionId": 2,
                        "vout": 1,
                        "basketId": 1,
                        "satoshis": 1,
                        "spendable": true,
                        "customInstructions": serde_json::json!({ "origin": origin_op, "name": "Reference Robot" }).to_string()
                    },
                    {
                        "outputId": 3,
                        "transactionId": 3,
                        "vout": 0,
                        "basketId": 2,
                        "satoshis": 1,
                        "spendable": true
                    }
                ]
            }
        })
        .to_string();

        let snap = crate::state::parse_brc38_readonly_snapshot(&brc38, "main").unwrap();
        assert_eq!(snap.items.len(), 2);
        let robot = snap.items.iter().find(|i| i.outpoint == tip_dot).unwrap();
        assert_eq!(robot.name, "Reference Robot");
        assert_eq!(robot.origin_outpoint, origin_dot);
        assert_eq!(robot.mime, "image/png");
        assert!(snap.item_art.contains_key(&tip_dot));
        let candy = snap.items.iter().find(|i| i.outpoint == bnt_dot).unwrap();
        assert_eq!(candy.name, "Candy Cane");
    }

    #[test]
    fn identity_settings_backup_and_imports_carry_over_to_rust_shell_with_zero_url_setup() {
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        #[derive(Default)]
        struct MockMetaCloud {
            objects: HashMap<String, (String, String)>, // path -> (body, etag)
            etag_seq: u64,
            verified_requests: Vec<(String, String)>, // (method, path)
        }

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let state = Arc::new(Mutex::new(MockMetaCloud::default()));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let base = format!("http://{addr}");
            let server_state = Arc::clone(&state);
            let server_base = base.clone();
            let server = tokio::spawn(async move {
                loop {
                    let Ok((mut sock, _)) = listener.accept().await else { break };
                    let st = Arc::clone(&server_state);
                    let sbase = server_base.clone();
                    tokio::spawn(async move {
                        let mut buf = Vec::new();
                        let mut tmp = [0u8; 4096];
                        let header_end = loop {
                            let Ok(n) = sock.read(&mut tmp).await else { return };
                            if n == 0 { return; }
                            buf.extend_from_slice(&tmp[..n]);
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                break pos + 4;
                            }
                        };
                        let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
                        let mut lines = head.lines();
                        let req_line = lines.next().unwrap_or("");
                        let mut parts = req_line.split_whitespace();
                        let method = parts.next().unwrap_or("").to_string();
                        let path = parts.next().unwrap_or("").to_string();
                        let mut hdrs: HashMap<String, String> = HashMap::new();
                        for line in lines {
                            if let Some((k, v)) = line.split_once(':') {
                                hdrs.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                            }
                        }
                        let content_len: usize = hdrs
                            .get("content-length")
                            .and_then(|v| v.parse().ok())
                            .unwrap_or(0);
                        while buf.len() < header_end + content_len {
                            let Ok(n) = sock.read(&mut tmp).await else { return };
                            if n == 0 { break; }
                            buf.extend_from_slice(&tmp[..n]);
                        }
                        let body = &buf[header_end..header_end + content_len.min(buf.len() - header_end)];
                        let ik_hdr = hdrs.get("x-handcash-identity").cloned().unwrap_or_default();
                        let ts_hdr: i64 = hdrs.get("x-handcash-timestamp").and_then(|v| v.parse().ok()).unwrap_or(0);
                        let nonce_hdr = hdrs.get("x-handcash-nonce").cloned().unwrap_or_default();
                        let sig_hdr = hdrs.get("x-handcash-request-signature").cloned().unwrap_or_default();
                        let ct_hdr = hdrs.get("content-type").cloned().unwrap_or_default();
                        let if_match_hdr = hdrs.get("if-match").cloned().unwrap_or_default();
                        let full_url = format!("{sbase}{path}");
                        let sig_ok = verify_identity_request_signature(
                            &ik_hdr, "history", &method, &full_url, &ct_hdr, body,
                            ts_hdr, &nonce_hdr, "", "", "", &if_match_hdr, &sig_hdr,
                        );
                        let (status, extra_hdr, resp_body) = if !sig_ok {
                            ("401 Unauthorized", String::new(), "{\"error\":\"bad-sig\"}".to_string())
                        } else {
                            let mut g = st.lock().unwrap();
                            g.verified_requests.push((method.clone(), path.clone()));
                            if method == "GET" {
                                if let Some((b, etag)) = g.objects.get(&path) {
                                    ("200 OK", format!("ETag: {etag}\r\n"), b.clone())
                                } else {
                                    ("404 Not Found", String::new(), "{}".to_string())
                                }
                            } else if method == "PUT" {
                                g.etag_seq += 1;
                                let etag = format!("\"v{}\"", g.etag_seq);
                                let text = String::from_utf8_lossy(body).to_string();
                                g.objects.insert(path.clone(), (text, etag.clone()));
                                ("200 OK", format!("ETag: {etag}\r\n"), json!({ "ok": true, "etag": etag }).to_string())
                            } else {
                                ("405 Method Not Allowed", String::new(), "{}".to_string())
                            }
                        };
                        let resp = format!(
                            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{extra_hdr}Content-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                            resp_body.len()
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                    });
                }
            });

            let nanos = now_ms();
            let dir_a = std::env::temp_dir().join(format!("hc-id-meta-a-{nanos}"));
            let dir_b = std::env::temp_dir().join(format!("hc-id-meta-b-{nanos}"));
            let _ = std::fs::remove_dir_all(&dir_a);
            let _ = std::fs::remove_dir_all(&dir_b);

            // Device A: create wallet with ZERO saved backup URL.
            let svc_a = AppServices::open_in(dir_a.clone(), false).unwrap();
            let (sum_a, phrase) = svc_a.create_vault("alice", "StrongPass1234!", "main").unwrap();
            assert_eq!(svc_a.load_history_backup_prefs().effective_base_url(), "");
            assert_eq!(resolved_history_base_url(&svc_a), None);
            // Identity metadata base resolves to HandCash cloud storage even with zero URL setup.
            assert_eq!(
                resolved_identity_metadata_base_url(&svc_a).as_deref(),
                Some(crate::state::SUGGESTED_HISTORY_BACKUP_BASE_URL)
            );
            svc_a.set_metadata_base_override(Some(base.clone()));

            // Save Settings backups + a Legacy Import source on Device A (still zero backup URL).
            svc_a.save_accepted_coins(crate::state::AcceptedCoins::Bitcoin);
            assert!(svc_a.mark_keys_backup_confirmed("phrase"));
            assert!(svc_a.mark_history_backup_confirmed());
            let scope_a = crate::legacy_import::AccountScope {
                chain: sum_a.chain.clone(),
                account_index: sum_a.account_index,
                identity_key: sum_a.identity_key.clone(),
            };
            let imp_sk = SecretKeyBytes::from_bytes([0x55; 32]).unwrap();
            let imp_addr = imp_sk.p2pkh_address(false).unwrap();
            let imp_wif = {
                let mut raw = Vec::with_capacity(34);
                raw.push(0x80u8);
                raw.extend_from_slice(imp_sk.as_bytes());
                raw.push(0x01u8);
                let chk = sha256(&sha256(&raw));
                raw.extend_from_slice(&chk[..4]);
                bs58::encode(raw).into_string()
            };
            let imp_src = crate::legacy_import::StoredLegacySource {
                id: "imp-wif-id-1".into(),
                kind: crate::ui_helpers::ImportSourceKind::Wif,
                label: "Migrated WIF Vault".into(),
                handle: None,
                testnet: false,
                created_at: 1000,
                updated_at: 2000,
                js_secret: Some(json!({ "kind": "wif", "wifs": [imp_wif] })),
                keys: vec![crate::legacy_import::DerivedLegacyKey {
                    address: imp_addr.clone(),
                    privkey: imp_sk,
                    path: "wif[0]".into(),
                }],
                handcash_shares: None,
                cash_utxos: Vec::new(),
                item_utxos: Vec::new(),
                cached_cash_sats: 0,
                cached_item_count: 0,
                has_scan: false,
                scan_complete: false,
                scan_error: None,
                last_sweep_txid: None,
                last_sweep_summary: None,
                checkpoint: Default::default(),
            };
            crate::legacy_import::save_source_for_account(&svc_a, &scope_a, imp_src).unwrap();

            // Sync Device A by identity (zero backup URL saved).
            let (acc_a, vault_a) = sync_identity_metadata_now(&svc_a).await.unwrap();
            assert!(matches!(acc_a, crate::account_metadata::MetadataSyncOutcome::Synced { pushed: true, .. }));
            assert!(matches!(vault_a, crate::account_metadata::MetadataSyncOutcome::Synced { pushed: true, .. }));

            // Device B: brand-new empty Rust/Aeon install restored from same phrase, ZERO URL setup.
            let svc_b = AppServices::open_in(dir_b.clone(), false).unwrap();
            let sum_b = svc_b
                .restore_vault(
                    "alice",
                    phrase.as_deref().unwrap(),
                    "",
                    "StrongPass1234!",
                    "main",
                    handcash_primitives::keys::MnemonicScheme::Brc157,
                )
                .unwrap();
            assert_eq!(sum_b.identity_key, sum_a.identity_key);
            assert_eq!(svc_b.load_history_backup_prefs().effective_base_url(), "");
            assert_eq!(resolved_history_base_url(&svc_b), None);
            assert!(crate::legacy_import::list_sources_for_active(&svc_b).is_empty());
            assert!(!svc_b.is_keys_backup_confirmed());
            assert_eq!(svc_b.load_accepted_coins(), crate::state::AcceptedCoins::All);

            svc_b.set_metadata_base_override(Some(base.clone()));
            let (acc_b, vault_b) = sync_identity_metadata_now(&svc_b).await.unwrap();
            assert!(matches!(acc_b, crate::account_metadata::MetadataSyncOutcome::Synced { pulled: true, .. }));
            assert!(matches!(vault_b, crate::account_metadata::MetadataSyncOutcome::Synced { pulled: true, .. }));

            // Verify Settings backups & saved imports restored purely by wallet identity!
            assert_eq!(svc_b.load_accepted_coins(), crate::state::AcceptedCoins::Bitcoin);
            assert!(svc_b.is_keys_backup_confirmed());
            assert!(svc_b.is_history_backup_confirmed());
            let restored_sources = crate::legacy_import::list_sources_for_active(&svc_b);
            assert_eq!(restored_sources.len(), 1);
            assert_eq!(restored_sources[0].id, "imp-wif-id-1");
            assert_eq!(restored_sources[0].label, "Migrated WIF Vault");
            assert_eq!(restored_sources[0].keys[0].address, imp_addr);

            // Verify the mock server received identity-authenticated paths under /v1/wallets/{ik}/...
            let reqs = state.lock().unwrap().verified_requests.clone();
            let expected_acc_path = format!("/v1/wallets/{}/account-meta.json", sum_a.identity_key);
            let expected_vault_path = format!("/v1/wallets/{}/vault-meta.json", sum_a.identity_key);
            assert!(reqs.iter().any(|(m, p)| m == "PUT" && p == &expected_acc_path));
            assert!(reqs.iter().any(|(m, p)| m == "GET" && p == &expected_acc_path));
            assert!(reqs.iter().any(|(m, p)| m == "PUT" && p == &expected_vault_path));
            assert!(reqs.iter().any(|(m, p)| m == "GET" && p == &expected_vault_path));

            // Hard offline kill-switch (P0-4) still disables identity metadata lookup.
            svc_b.set_network_disabled(true);
            assert_eq!(resolved_identity_metadata_base_url(&svc_b), None);
            assert!(sync_identity_metadata_now(&svc_b).await.is_err());

            server.abort();
            svc_a.lock();
            svc_b.lock();
            let _ = std::fs::remove_dir_all(&dir_a);
            let _ = std::fs::remove_dir_all(&dir_b);
        });
    }

    #[test]
    fn http_413_backoff_scales_exponentially_and_clears_on_upload() {
        assert!(is_http_413_error(
            "Cloud backup upload rejected (HTTP 413 Payload Too Large: 267.6 MB)."
        ));
        assert!(is_http_413_error("payload too large"));
        assert!(!is_http_413_error("Cloud backup server returned HTTP 500"));

        assert_eq!(compute_http_413_backoff_ms(1), 15 * 60 * 1000);
        assert_eq!(compute_http_413_backoff_ms(2), 30 * 60 * 1000);
        assert_eq!(compute_http_413_backoff_ms(3), 60 * 60 * 1000);
        assert_eq!(compute_http_413_backoff_ms(6), 6 * 3600 * 1000);
        assert_eq!(compute_http_413_backoff_ms(99), 6 * 3600 * 1000);

        let dir = std::env::temp_dir().join(format!(
            "hc-413-backoff-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let ik = "02cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

        let (c1, d1) = record_history_backup_413_backoff(&svc, "main", ik, 1_000_000);
        assert_eq!((c1, d1), (1, 15 * 60 * 1000));
        let m1 = read_history_backup_meta(&svc, "main", ik);
        assert!(history_backup_413_backoff_active(&m1, 1_000_000 + d1 - 1));
        assert!(!history_backup_413_backoff_active(&m1, 1_000_000 + d1));

        let (c2, d2) = record_history_backup_413_backoff(&svc, "main", ik, 2_000_000);
        assert_eq!((c2, d2), (2, 30 * 60 * 1000));

        record_history_backup_upload(&svc, "main", ik, 2_500_000, 1000, 1).unwrap();
        let cleared = read_history_backup_meta(&svc, "main", ik);
        assert!(!history_backup_413_backoff_active(&cleared, 2_500_000));
        assert_eq!(cleared.consecutive_413_count, None);
        assert_eq!(cleared.retry_after_ms, None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn history_backup_fallback_bases_and_error_sanitization() {
        let dir = std::env::temp_dir().join(format!(
            "hc-fallback-bases-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let svc = AppServices::open_in(dir.clone(), false).unwrap();

        // Custom user hosts never fall back to HandCash/workers.dev.
        assert!(direct_brc_cloud_fallback_bases(&svc, "https://backup.example.com").is_empty());

        // Canonical proxy falls back to PUBLIC_BRC_CLOUD_ORIGIN when no signed directory is cached.
        assert_eq!(
            direct_brc_cloud_fallback_bases(&svc, handcash_primitives::HANDCASH_SERVICES_PROXY_URL),
            vec![crate::health::PUBLIC_BRC_CLOUD_ORIGIN.to_string()]
        );

        // Canonical host label strips scheme/trailing slash cleanly.
        assert_eq!(
            canonical_history_host_label(handcash_primitives::HANDCASH_SERVICES_PROXY_URL),
            "handcash.io/services"
        );
        assert_eq!(
            canonical_history_host_label("https://backup.example.com/"),
            "backup.example.com"
        );

        // Transport error formatting never leaks raw workers.dev URLs or wallet identity keys.
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let client = reqwest::Client::builder()
                .connect_timeout(Duration::from_millis(200))
                .timeout(Duration::from_millis(200))
                .build()
                .unwrap();
            let err = client
                .put("http://127.0.0.1:1/v1/wallets/5794b9d70694c470e35a0cbac67013f80e24d831257a46b510d2883751b7994839/wallet.brc39")
                .send()
                .await
                .unwrap_err();
            let formatted = format_history_transport_error(
                "Cloud backup upload failed",
                handcash_primitives::HANDCASH_SERVICES_PROXY_URL,
                &err,
            );
            assert!(formatted.contains("handcash.io/services"), "got: {formatted}");
            assert!(!formatted.contains("workers.dev"), "leaked workers.dev: {formatted}");
            assert!(!formatted.contains("/v1/wallets/"), "leaked wallet path: {formatted}");
            assert!(!formatted.contains("5794b9d70694"), "leaked identity key: {formatted}");
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn history_backup_put_retries_transient_503_and_succeeds() {
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let put_attempts = Arc::new(AtomicUsize::new(0));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let put_attempts_srv = Arc::clone(&put_attempts);
            let server = tokio::spawn(async move {
                for _ in 0..8 {
                    let Ok((mut stream, _)) = listener.accept().await else { break; };
                    let mut buf = vec![0u8; 8192];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let resp = if first_line.starts_with("HEAD ") {
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    } else if first_line.starts_with("PUT ") {
                        let prev = put_attempts_srv.fetch_add(1, Ordering::SeqCst);
                        if prev == 0 {
                            "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        } else {
                            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        }
                    } else {
                        "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    };
                    let _ = stream.write_all(resp.as_bytes()).await;
                }
            });

            let dir = std::env::temp_dir().join(format!("hc-put-retry-{}", now_ms()));
            let svc = AppServices::open_in(dir.clone(), true).unwrap();
            let (sum, _) = svc.create_vault("alice", "Pass1234!", "test").unwrap();
            let txid = "44".repeat(32);
            let brc38 = json!({
                "brc": 38,
                "tables": {
                    "outputBaskets": [{ "basketId": 1, "name": "default" }],
                    "transactions": [{ "transactionId": 1, "txid": txid, "status": "completed", "satoshis": 1000 }],
                    "outputs": [{ "outputId": 1, "transactionId": 1, "txid": txid, "vout": 0, "satoshis": 1000, "basketId": 1, "spendable": true, "change": false }]
                }
            });
            svc.engine.import_brc38(&sum.account_id, sum.generation, brc38.to_string()).await.unwrap();

            let base = format!("http://127.0.0.1:{}", addr.port());
            let res = upload_brc39_cloud_with_base(&svc, &base, b"payload", true, false).await;
            assert!(res.is_ok(), "expected retry to recover from transient 503: {res:?}");
            assert_eq!(put_attempts.load(Ordering::SeqCst), 2);

            server.abort();
            let _ = std::fs::remove_dir_all(&dir);
        });
    }

    #[test]
    fn ensure_send_allowed_and_reject_if_proven_rejected_guards() {
        assert!(reject_if_proven_rejected(None, "Listing").is_ok());
        assert!(reject_if_proven_rejected(
            Some(&handcash_net::BroadcastVerdict::Accepted {
                provider: "arcade".into(),
                status_code: 200,
            }),
            "Listing",
        )
        .is_ok());
        assert!(reject_if_proven_rejected(
            Some(&handcash_net::BroadcastVerdict::Retryable {
                reason: "timeout".into(),
            }),
            "Direct offer",
        )
        .is_ok());
        let err = reject_if_proven_rejected(
            Some(&handcash_net::BroadcastVerdict::ProvenRejected {
                provider: "arcade".into(),
                status_code: 400,
                reason: "missing-inputs".into(),
                conflict_txid: None,
                conflict_outpoints: Vec::new(),
            }),
            "Direct offer",
        )
        .unwrap_err();
        assert!(err.contains("Direct offer broadcast rejected"));
        assert!(err.contains("missing-inputs"));

        let dir = std::env::temp_dir().join(format!("hc-send-guard-{}", now_ms()));
        let svc = AppServices::open_in(dir.clone(), true).unwrap();
        let (sum, _) = svc.create_vault("guard", "Pass1234!", "test").unwrap();
        // Held elsewhere must fail closed on both async and sync guards.
        let rec_key = format!(
            "handcash.brc249.holder.{}.{}",
            sum.chain.to_ascii_lowercase(),
            sum.account_index
        );
        let _ = svc.durable.set(
            &rec_key,
            &json!({
                "holding": { "kind": "elsewhere", "seq": 2, "deviceId": "other-device" }
            })
            .to_string(),
            false,
        );
        let sync_res = ensure_send_allowed_sync(&svc);
        if svc.active_account_spend_refusal().is_some() {
            assert!(sync_res.is_err());
            let async_res = svc.engine.runtime_handle().block_on(ensure_send_allowed(&svc));
            assert!(async_res.is_err());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn account_hydration_record_parses_and_lazily_migrates_legacy_markers() {
        use crate::state::{AccountHydrationRecord, AccountHydrationState};

        let (bare, was_legacy) = AccountHydrationRecord::parse_or_migrate("1735000000000").unwrap();
        assert!(was_legacy);
        assert_eq!(bare.state, AccountHydrationState::Ready);
        assert_eq!(bare.last_history_merge_ms, Some(1735000000000));
        assert_eq!(bare.last_history_attempt_ms, Some(1735000000000));
        assert!(bare.is_satisfied());

        let (pending, was_legacy) = AccountHydrationRecord::parse_or_migrate("pending:1735000000001").unwrap();
        assert!(was_legacy);
        assert_eq!(pending.state, AccountHydrationState::NeedsHistory);
        assert_eq!(pending.last_history_attempt_ms, Some(1735000000001));
        assert_eq!(pending.last_error_kind.as_deref(), Some("legacy_pending"));
        assert!(!pending.is_satisfied());

        let (empty, was_legacy) = AccountHydrationRecord::parse_or_migrate("empty:1735000000002").unwrap();
        assert!(was_legacy);
        assert_eq!(empty.state, AccountHydrationState::ConfirmedEmpty);
        assert_eq!(empty.last_history_attempt_ms, Some(1735000000002));
        assert!(empty.is_satisfied());

        let (unknown, was_legacy) = AccountHydrationRecord::parse_or_migrate("garbage").unwrap();
        assert!(was_legacy);
        assert_eq!(unknown.state, AccountHydrationState::NeedsHistory);
        assert_eq!(unknown.last_error_kind.as_deref(), Some("unrecognized_marker"));

        let json = serde_json::to_string(&bare).unwrap();
        let (roundtrip, was_legacy) = AccountHydrationRecord::parse_or_migrate(&json).unwrap();
        assert!(!was_legacy);
        assert_eq!(roundtrip, bare);
    }

    #[test]
    fn apply_recompose_outcome_and_lazy_migration_persist_typed_records() {
        use crate::state::{AccountHydrationState, ACCOUNT_HYDRATED_PREFIX};

        let dir = std::env::temp_dir().join(format!("hc-hydration-record-{}", now_ms()));
        let svc = AppServices::open_in(dir.clone(), true).unwrap();
        let acct = "main:test-acct";
        let key = format!("{ACCOUNT_HYDRATED_PREFIX}{acct}");

        let _ = svc.durable.set(&key, "1735000000123", false);
        let migrated = svc.account_hydration_record(acct).expect("should migrate");
        assert_eq!(migrated.state, AccountHydrationState::Ready);
        let stored = svc.durable.get(&key).expect("json stored");
        assert!(stored.trim_start().starts_with('{'), "expected JSON rewrite, got: {stored}");

        let failed = RecomposeOutcome {
            history: HistoryOutcome::Failed {
                error: "boom".into(),
                error_kind: "transport".into(),
                archive_restored: false,
            },
            archive_note: None,
            cloud_note: "local history (boom)".into(),
            journals_synced: false,
            inbox_polled: true,
            chain_note: "ok".into(),
        };
        svc.apply_recompose_outcome(acct, &failed, true);
        let rec = svc.account_hydration_record(acct).unwrap();
        assert_eq!(rec.state, AccountHydrationState::NeedsHistory);
        assert_eq!(rec.last_error_kind.as_deref(), Some("transport"));

        let merged = RecomposeOutcome {
            history: HistoryOutcome::Merged {
                summary: "ok".into(),
                etag: Some("\"etag-1\"".into()),
                archive_restored: false,
            },
            archive_note: None,
            cloud_note: "cloud history (ok)".into(),
            journals_synced: true,
            inbox_polled: true,
            chain_note: "ok".into(),
        };
        svc.apply_recompose_outcome(acct, &merged, true);
        let rec = svc.account_hydration_record(acct).unwrap();
        assert_eq!(rec.state, AccountHydrationState::Ready);
        assert_eq!(rec.last_history_etag.as_deref(), Some("\"etag-1\""));
        assert_eq!(rec.last_error_kind, None);

        let empty = RecomposeOutcome {
            history: HistoryOutcome::ConfirmedEmpty { archive_restored: false },
            archive_note: None,
            cloud_note: "local history (HTTP 404)".into(),
            journals_synced: true,
            inbox_polled: true,
            chain_note: "ok".into(),
        };
        svc.apply_recompose_outcome(acct, &empty, false);
        assert_eq!(svc.account_hydration_record(acct).unwrap().state, AccountHydrationState::ConfirmedEmpty);
        svc.apply_recompose_outcome(acct, &empty, true);
        assert_eq!(svc.account_hydration_record(acct).unwrap().state, AccountHydrationState::Ready);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn move_account_here_falls_back_from_failing_primary_and_preserves_primary_error() {
        use std::sync::{Arc, atomic::{AtomicBool, AtomicUsize, Ordering}};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let primary_hits = Arc::new(AtomicUsize::new(0));
            let fallback_hits = Arc::new(AtomicUsize::new(0));
            let fail_fallback = Arc::new(AtomicBool::new(false));

            let primary_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let primary_addr = primary_listener.local_addr().unwrap();
            let primary_hits_srv = Arc::clone(&primary_hits);
            let primary_srv = tokio::spawn(async move {
                loop {
                    let Ok((mut sock, _)) = primary_listener.accept().await else { break };
                    let mut buf = [0u8; 4096];
                    let _ = sock.read(&mut buf).await;
                    primary_hits_srv.fetch_add(1, Ordering::SeqCst);
                    let resp = "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            });

            let dir = std::env::temp_dir().join(format!("hc-move-fallback-{}", now_ms()));
            let svc = AppServices::open_in(dir.clone(), false).unwrap();
            let _ = svc.durable.set(crate::state::DEVICE_ID_STORAGE_KEY, "dev-b", false);
            let phrase = "absurd avoid scissors anxiety gather lottery category door army half long cage bachelor another expect people blade school educate curtain scrub monitor lady beyond";
            let sum = svc
                .restore_vault("alice", phrase, "", "Pass1234!", "main", handcash_primitives::keys::MnemonicScheme::Brc157)
                .unwrap();
            let root = {
                let guard = svc.session.lock().unwrap();
                guard.as_ref().unwrap().vault.master.account_private_key(0).unwrap()
            };
            let released_record = sign_holder_record(&root, "dev-a", "released", 1, now_ms()).unwrap();
            let released_json = serde_json::to_string(&released_record).unwrap();

            let fallback_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let fallback_addr = fallback_listener.local_addr().unwrap();
            let fallback_hits_srv = Arc::clone(&fallback_hits);
            let fail_fallback_srv = Arc::clone(&fail_fallback);
            let fallback_srv = tokio::spawn(async move {
                loop {
                    let Ok((mut sock, _)) = fallback_listener.accept().await else { break };
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let header_end = loop {
                        let Ok(n) = sock.read(&mut tmp).await else { return };
                        if n == 0 { return; }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break pos + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&buf[..header_end]);
                    let req_line = head.lines().next().unwrap_or("");
                    let method = req_line.split_whitespace().next().unwrap_or("");
                    fallback_hits_srv.fetch_add(1, Ordering::SeqCst);
                    let resp = if fail_fallback_srv.load(Ordering::SeqCst) {
                        "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    } else if method == "GET" {
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nETag: \"e1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{released_json}",
                            released_json.len()
                        )
                    } else if method == "PUT" {
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}".to_string()
                    } else {
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    };
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            });

            let bases = vec![
                format!("http://{primary_addr}"),
                format!("http://{fallback_addr}"),
            ];
            let mbox_base = format!("http://{primary_addr}/v1/messagebox");

            // 1. Primary returns 503 -> falls back to second base and completes move.
            let moved = move_account_here_with_bases(&svc, 0, &bases, &mbox_base, 120, 120, 25).await;
            assert!(moved.is_ok(), "fallback move failed: {moved:?}");
            assert!(primary_hits.load(Ordering::SeqCst) >= 1);
            assert!(fallback_hits.load(Ordering::SeqCst) >= 2);
            assert_eq!(read_local_holding(&svc, &sum.identity_key, 0), LocalHolding::Here { seq: 2 });

            // 2. Both primary (503) and fallback (500) fail -> fails closed with primary error (no fallback URL leak).
            fail_fallback.store(true, Ordering::SeqCst);
            let err = move_account_here_with_bases(&svc, 0, &bases, &mbox_base, 120, 120, 25).await.unwrap_err();
            assert!(err.contains("503"), "expected primary 503 error, got: {err}");
            assert!(!err.contains(&fallback_addr.to_string()), "leaked fallback addr: {err}");

            primary_srv.abort();
            fallback_srv.abort();
            let _ = std::fs::remove_dir_all(&dir);
        });
    }
}
