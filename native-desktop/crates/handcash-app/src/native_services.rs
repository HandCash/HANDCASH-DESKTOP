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
use handcash_primitives::encoding::{decode_hex, encode_hex, sha256};
use handcash_primitives::keys::{sign_ecdsa_compact, verify_ecdsa_der, SecretKeyBytes};
use handcash_shell::log_privacy::LogScrubber;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::time::{Duration, Instant};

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

pub fn validate_log_upload_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter a support upload URL first.".into());
    }
    let lower = trimmed.to_ascii_lowercase();
    let is_local = lower.starts_with("http://127.0.0.1:")
        || lower.starts_with("http://localhost:")
        || lower.starts_with("http://[::1]:");
    if !lower.starts_with("https://") && !is_local {
        return Err("Upload URL must use https:// (or localhost for testing).".into());
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err("Upload URL cannot contain whitespace.".into());
    }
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

pub async fn upload_support_logs(
    upload_url: &str,
    raw_logs: &str,
    app_version: &str,
) -> Result<LogUploadReceipt, String> {
    let url = validate_log_upload_url(upload_url)?;
    let (body, lines_sent) = prepare_scrubbed_log_payload(raw_logs);
    if body.is_empty() {
        return Err("No session log lines to upload.".into());
    }
    let bytes_sent = body.len();
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;
    let resp = client
        .post(&url)
        .header("Content-Type", "text/plain; charset=utf-8")
        .header("X-HandCash-Version", app_version)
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
    let lower = trimmed.to_ascii_lowercase();
    let ok_scheme = lower.starts_with("https://")
        || lower.starts_with("http://localhost")
        || lower.starts_with("http://127.0.0.1");
    if !ok_scheme {
        return Err("Only https:// or localhost URLs may be opened.".into());
    }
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

pub fn resolved_history_base_url(services: &AppServices) -> String {
    let prefs = services.load_history_backup_prefs();
    let candidate = prefs.effective_base_url().trim();
    if candidate.starts_with("https://")
        || candidate.starts_with("http://127.0.0.1")
        || candidate.starts_with("http://localhost")
    {
        candidate.trim_end_matches('/').to_string()
    } else {
        crate::state::SUGGESTED_HISTORY_BACKUP_BASE_URL.to_string()
    }
}

/// Canonical BRC-39 object URL (`src/wallet/historyBackupPrefs.ts:historyBackupObjectUrl`).
pub fn history_backup_object_url(base_url: &str, identity_key: &str) -> String {
    format!(
        "{}/v1/wallets/{}/wallet.brc39",
        base_url.trim_end_matches('/'),
        identity_key.trim()
    )
}

fn url_path_and_query(url: &str) -> &str {
    if let Some(rest) = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")) {
        if let Some(pos) = rest.find('/') {
            return &rest[pos..];
        }
    }
    "/"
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
    let body_hash = encode_hex(&sha256(body_bytes));
    let nonce = encode_hex(&SecretKeyBytes::random().as_bytes()[..16]);
    let path_q = url_path_and_query(url);
    let bound = json!([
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
    ]);
    let text = json!([
        "HandCash-request-v1",
        scope,
        method.to_ascii_uppercase(),
        path_q,
        timestamp_ms,
        nonce,
        body_hash,
        bound,
    ])
    .to_string();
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
    let base = resolved_history_base_url(services);
    upload_brc39_cloud_with_base(services, &base, ciphertext_bytes, held_here, force_manual).await
}

pub async fn upload_brc39_cloud_with_base(
    services: &AppServices,
    base: &str,
    ciphertext_bytes: &[u8],
    held_here: bool,
    force_manual: bool,
) -> Result<String, String> {
    let (root, identity_key, account_id, generation, master_ik, account_index) = {
        let guard = services.session.lock().unwrap_or_else(|e| e.into_inner());
        let active = guard.as_ref().ok_or("Wallet is locked.")?;
        (
            active.deriver.root_key().clone(),
            active.summary.identity_key.clone(),
            active.summary.account_id.clone(),
            active.summary.generation,
            active.vault.record.identity_key.clone(),
            active.summary.account_index,
        )
    };
    // Never allow a displaced holder to overwrite the new holder's backup (BRC-249).
    let actually_held = match read_local_holding(services, &master_ik, account_index) {
        LocalHolding::Elsewhere { device_id: Some(_), .. } => false,
        _ => held_here,
    };
    let bal = services
        .engine
        .read_balance(&account_id, generation)
        .await
        .map_err(|e| e.to_string())?;
    let act = services
        .engine
        .read_activity_page(&account_id, generation, None, 1)
        .await
        .map_err(|e| e.to_string())?;
    let local_outputs = if bal.displayed_sats > 0 { 1 } else { 0 };
    let url = history_backup_object_url(base, &identity_key);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())?;
    // Signed HEAD probe for empty-local, thin-overwrite, and conditional If-Match ETag guard.
    let head_headers = signed_identity_request_headers(&root, "history", "HEAD", &url, "", &[], now_ms(), "", "", "")?;
    let mut head_req = client.head(&url);
    for (k, v) in head_headers {
        head_req = head_req.header(k, v);
    }
    let (remote_non_empty, remote_etag, remote_bytes, remote_sats, remote_actions) = match head_req.send().await {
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
                return Err(format!(
                    "Refused BRC-39 upload: remote metadata is unavailable ({e})."
                ));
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
            local_spendable_sats: bal.spendable_sats,
            local_action_count: act.total,
            remote_spendable_sats: remote_sats,
            remote_action_count: remote_actions,
            high_water_spendable_sats: None,
            high_water_action_count: None,
            force: force_manual,
        },
    );
    if push_gate.refuse_push {
        return Err(push_gate
            .reason
            .unwrap_or_else(|| "Refused thin BRC-39 overwrite.".into()));
    }
    let ts = now_ms();
    let exported_at = ts.to_string();
    let sats_str = bal.spendable_sats.to_string();
    let act_str = act.total.to_string();
    let if_match_val = remote_etag.as_deref().unwrap_or("");
    let headers = signed_identity_request_headers_with_if_match(
        &root,
        "history",
        "PUT",
        &url,
        BRC39_MEDIA,
        ciphertext_bytes,
        ts,
        &exported_at,
        &sats_str,
        &act_str,
        if_match_val,
    )?;
    let mut req = client
        .put(&url)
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
    let resp = req.send().await.map_err(|e| format!("Cloud backup upload failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Cloud backup server returned HTTP {}", resp.status().as_u16()));
    }
    Ok(format!("Uploaded {} bytes to cloud backup", ciphertext_bytes.len()))
}

/// Download a BRC-39 cloud backup for a specific account key (read-only; never activates an engine).
pub async fn download_brc39_cloud_for_key(
    services: &AppServices,
    root: &SecretKeyBytes,
) -> Result<Vec<u8>, String> {
    let identity_key = root.public_key_hex().map_err(|e| e.to_string())?.to_ascii_lowercase();
    let base = resolved_history_base_url(services);
    let url = history_backup_object_url(&base, &identity_key);
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(180))
        .build()
        .map_err(|e| e.to_string())?;
    let headers = signed_identity_request_headers(&root, "history", "GET", &url, "", &[], now_ms(), "", "", "")?;
    let mut req = client
        .get(&url)
        .header("Accept", format!("{BRC39_MEDIA}, application/octet-stream, */*"));
    for (k, v) in headers {
        req = req.header(k, v);
    }
    let resp = req.send().await.map_err(|e| format!("Cloud backup download failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("No cloud backup available (HTTP {}).", resp.status().as_u16()));
    }
    resp.bytes().await.map(|b| b.to_vec()).map_err(|e| e.to_string())
}

pub async fn download_brc39_cloud(services: &AppServices) -> Result<Vec<u8>, String> {
    let root = {
        let guard = services.session.lock().unwrap_or_else(|e| e.into_inner());
        let active = guard.as_ref().ok_or("Wallet is locked.")?;
        active.deriver.root_key().clone()
    };
    download_brc39_cloud_for_key(services, &root).await
}

/// Merge the remote BRC-39 history backup for an account that just moved onto this device
/// before anything spends it (`src/wallet/spendArrival.ts:mergeArrivedForSpend`).
/// Fails closed when the backup host is unreachable or merge fails; succeeds when HTTP 404
/// confirms no remote backup exists.
pub async fn merge_arrived_for_spend(services: &AppServices) -> Result<String, String> {
    let base = resolved_history_base_url(services);
    merge_arrived_for_spend_with_base(services, &base).await
}

pub async fn merge_arrived_for_spend_with_base(
    services: &AppServices,
    base: &str,
) -> Result<String, String> {
    let (root, identity_key, account_id) = {
        let guard = services.session.lock().unwrap_or_else(|e| e.into_inner());
        let active = guard.as_ref().ok_or("Wallet is locked.")?;
        (
            active.deriver.root_key().clone(),
            active.summary.identity_key.clone(),
            active.summary.account_id.clone(),
        )
    };
    let url = history_backup_object_url(base, &identity_key);
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(180))
        .build()
        .map_err(|e| e.to_string())?;
    let headers = signed_identity_request_headers(&root, "history", "GET", &url, "", &[], now_ms(), "", "", "")?;
    let mut req = client
        .get(&url)
        .header("Accept", format!("{BRC39_MEDIA}, application/octet-stream, */*"));
    for (k, v) in headers {
        req = req.header(k, v);
    }
    let resp = req.send().await.map_err(|e| {
        format!("This wallet moved here but its history could not be loaded ({e}), so it was not spent. Check the connection and try again.")
    })?;
    let status = resp.status().as_u16();
    if status == 404 {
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
    let msg = services
        .restore_brc39_backup_bytes_async(&bytes, None)
        .await
        .map_err(|e| {
            format!("This wallet moved here but its history could not be merged ({e}), so it was not spent.")
        })?;
    services.mark_account_hydrated(&account_id);
    services.notify_snapshot_changed();
    Ok(format!("Merged arrived history ({msg})"))
}

/// Recompose wallet: history replica first (download + decrypt + merge), then chain ingest (`src/wallet/layers.ts`).
/// History failure does not skip chain ingest. If cloud download fails while local SQLite is empty,
/// falls back to the newest local BRC-39 archive snapshot for the active identity.
pub async fn recompose_wallet(services: &AppServices) -> Result<String, String> {
    // When local SQLite is completely empty and a local BRC-39 archive exists on disk,
    // restore it first (~2 s) so the user's balance appears immediately while cloud merges on top.
    let mut archive_note: Option<String> = None;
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
                            match services.restore_brc39_backup_bytes_async(&bytes, None).await {
                                Ok(msg) => {
                                    services.notify_snapshot_changed();
                                    archive_note = Some(format!("local archive ({msg})"));
                                }
                                Err(e) => {
                                    archive_note = Some(format!("local archive error: {e}"));
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    let cloud_note = match download_brc39_cloud(services).await {
        Ok(bytes) => match services.restore_brc39_backup_bytes_async(&bytes, None).await {
            Ok(msg) => {
                services.notify_snapshot_changed();
                format!("cloud history ({msg})")
            }
            Err(e) => format!("cloud history error: {e}"),
        },
        Err(cloud_err) => format!("local history ({cloud_err})"),
    };
    let history_note = match archive_note {
        Some(a) => format!("{a}; {cloud_note}"),
        None => cloud_note,
    };
    let chain_note = services.sync_now_async().await?;
    services.notify_snapshot_changed();
    Ok(format!("Recomposed via {history_note}; {chain_note}"))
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
    if now_ms - request.at > REQUEST_MAX_AGE_MS || request.at - now_ms > REQUEST_MAX_AGE_MS {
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
    let mut v = services
        .durable
        .get(&store_key)
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .unwrap_or_else(|| {
            json!({
                "version": 1,
                "masterIdentityKey": master_ik,
                "activeIndex": 0,
                "accounts": []
            })
        });
    let mut found = false;
    if let Some(arr) = v
        .get_mut("accounts")
        .and_then(serde_json::Value::as_array_mut)
    {
        for item in arr.iter_mut() {
            if item.get("index").and_then(serde_json::Value::as_u64) == Some(account_index as u64)
            {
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
    if let Ok(updated) = serde_json::to_string(&v) {
        let _ = services.durable.set(&store_key, &updated, false);
    }
    if !holding.is_here() {
        if let Some(chain) = services
            .session
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|a| a.vault.record.chain.clone()))
        {
            let acct_id = format!("{chain}:{}", identity_key.trim().to_ascii_lowercase());
            services.clear_account_hydrated(&acct_id);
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
    let Some(raw) = services.durable.get(&store_key) else { return; };
    let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&raw) else { return; };
    let takeover = v.get("takeover").and_then(serde_json::Value::as_bool).unwrap_or(false);
    let discovered = v.get("discovered").and_then(serde_json::Value::as_bool).unwrap_or(false);
    if takeover && discovered {
        if let Some(obj) = v.as_object_mut() {
            obj.insert("takeover".into(), serde_json::Value::Bool(false));
            if let Ok(updated) = serde_json::to_string(&v) {
                let _ = services.durable.set(&store_key, &updated, false);
            }
        }
    }
}

/// Allocate the next BRC-208 vault account by reserving its `holder.json` remotely with
/// `If-None-Match: *` (`src/wallet/vaultAccountHolding.ts:claimVaultAccount`).
pub async fn claim_vault_account(
    services: &AppServices,
) -> Result<(crate::state::VaultAccountRow, crate::state::SessionSummary), String> {
    let history_base = resolved_history_base_url(services);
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
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| e.to_string())?;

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

async fn take_account_record(
    client: &reqwest::Client,
    history_base: &str,
    root: &SecretKeyBytes,
    device_id: &str,
    force: bool,
) -> Result<HolderRecord, String> {
    for _ in 0..=MAX_HOLDING_CONFLICTS {
        let read = read_holder_record(client, history_base, root).await;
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

/// Move an account held on another device to this device (BRC-249, `accountMove.ts` + `accountMoveMachine.ts`).
pub async fn move_account_here(services: &AppServices, account_index: u32) -> Result<String, String> {
    let history_base = resolved_history_base_url(services);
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
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| e.to_string())?;

    let mut sent_nonces: Vec<String> = Vec::new();
    let poll_dur = Duration::from_millis(poll_interval_ms.max(10));
    let answer_dur = Duration::from_millis(answer_window_ms);
    let release_dur = Duration::from_millis(release_window_ms);

    let result: Result<(HolderRecord, bool), String> = async {
        for restart in 0..=MAX_MOVE_RESTARTS {
            // 1. Read authoritative holder.json from backup host.
            let asked_seq = match read_holder_record(&client, history_base, &root).await {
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
                HolderRead::Record { record, .. }
                    if record.state == "released"
                        || (record.state == "held" && record.device_id == device_id) =>
                {
                    let taken =
                        take_account_record(&client, history_base, &root, &device_id, false).await?;
                    return Ok((taken, false));
                }
                HolderRead::Record { record, .. } => record.seq,
                HolderRead::Absent => 0,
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
            )
            .await
            .is_some();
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
                                if acc.nonce == req_env.nonce && acc.device_id != device_id {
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
                    match read_holder_record(&client, history_base, &root).await {
                        HolderRead::Record { record, .. }
                            if record.state == "released"
                                || (record.state == "held" && record.device_id == device_id) =>
                        {
                            let taken =
                                take_account_record(&client, history_base, &root, &device_id, false)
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
                    match read_holder_record(&client, history_base, &root).await {
                        HolderRead::Record { record, .. }
                            if record.state == "released"
                                || (record.state == "held" && record.device_id == device_id) =>
                        {
                            let taken = take_account_record(
                                &client,
                                history_base,
                                &root,
                                &device_id,
                                false,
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
            let taken =
                take_account_record(&client, history_base, &root, &device_id, true).await?;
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
    if let Ok(raw) = serde_json::to_string(&taken) {
        let _ = services.durable.set(&holder_key, &raw, false);
    }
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
    let history_base = resolved_history_base_url(services);
    reconcile_vault_holdings_with_url(services, &history_base, None).await;
}

/// BRC-249 spend-path freshness guard (`src/wallet/accountMove.ts:ensureHoldingFresh`).
/// Reads the active account's `holder.json` at most once per freshness gap, updates local
/// holding, fails closed if held elsewhere, and marks `HoldingFreshness` checked when held
/// here (including when the backup host is unreachable or unsupported, per AGENTS.md).
pub async fn ensure_holding_fresh(services: &AppServices) -> Result<(), String> {
    let history_base = resolved_history_base_url(services);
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
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .build()
    else {
        return;
    };
    let takeover = read_vault_takeover(services, &master_ik);
    let mut any_incomplete = false;
    for (index, ik, key) in accounts {
        let mut settled = false;
        for _ in 0..=MAX_HOLDING_CONFLICTS {
            let local = read_local_holding(services, &master_ik, index);
            let read = read_holder_record(&client, history_base, &key).await;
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
                    set_local_holding(services, &master_ik, index, &ik, &next);
                    settled = true;
                    break;
                }
                HoldingStep::Publish { seq, condition } => {
                    match write_holder_record(
                        &client,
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
        if index == active_index
            && read_local_holding(services, &master_ik, index).is_here()
        {
            services.engine.record_holding_checked_for(
                &active_account_id,
                active_generation,
                now_ms() as u64,
            );
        }
    }
    if takeover && !any_incomplete && only_indices.is_none() {
        clear_vault_takeover_if_discovered(services, &master_ik);
    }
}

/// Poll `account-holding` once for every locally held account and answer valid `release-request`s
/// automatically (`src/wallet/accountMove.ts:serveHoldingChannel`).
pub async fn serve_holding_channels_once(services: &AppServices) {
    let history_base = resolved_history_base_url(services);
    let messagebox_base = default_messagebox_base(services);
    serve_holding_channels_with_urls(services, &history_base, &messagebox_base).await;
}

pub async fn serve_holding_channels_with_urls(
    services: &AppServices,
    history_base: &str,
    messagebox_base: &str,
) {
    // Drive HoldingFreshness from real holding-service ticks so >15 s pauses
    // trigger FreshnessGap::ServePause and force a fresh holder.json check.
    let _ = services.engine.record_holding_serve_tick(now_ms() as u64);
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
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
    else {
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
        let now = now_ms();
        let mut consumed: Vec<String> = Vec::new();
        let mut accepted: Option<(String, ReleaseRequestEnvelope)> = None;
        let mut needs_recheck = false;
        for m in &messages {
            let Some(body) = m.get("body").and_then(serde_json::Value::as_str) else {
                continue;
            };
            let Some(HoldingMessage::ReleaseRequest(req)) = parse_holding_message(body, &ik) else {
                continue;
            };
            let msg_id = message_id_from_listed(m);
            if req.device_id == device_id {
                if now - req.at > REQUEST_MAX_AGE_MS {
                    if let Some(id) = msg_id {
                        consumed.push(id);
                    }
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
    let history_base = resolved_history_base_url(services);
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
    else {
        return;
    };
    complete_accepted_release_with_client(
        services,
        &client,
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
        if let Ok(bytes) = services.create_brc39_backup_bytes_async().await {
            if let Err(err) = upload_brc39_cloud_with_base(services, history_base, &bytes, true, false).await {
                services.host_log.append(
                    "warn",
                    "account-holding",
                    &format!("flush before release a{index} failed: {err}"),
                );
            }
        }
    }
    match release_account_record(client, history_base, key, device_id, local_seq).await {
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
            crate::health::PUBLIC_BRC_CLOUD_ORIGIN
        );
        let ik = "02abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";
        let url = history_backup_object_url("https://brc-cloud.bcryderman.workers.dev/", ik);
        assert_eq!(
            url,
            format!("https://brc-cloud.bcryderman.workers.dev/v1/wallets/{ik}/wallet.brc39")
        );
        assert_eq!(url_path_and_query(&url), format!("/v1/wallets/{ik}/wallet.brc39"));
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

        let base = "https://brc-cloud.bcryderman.workers.dev/v1/messagebox";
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
            let _ = svc_b.switch_vault_account(1).unwrap();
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
            let moved = move_account_here_with_config(&svc_b, 0, &history_base, &mbox_base, 2_000, 20_000, 25).await;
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
}
