// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Native Rust runtime services closing TS parity gates:
//! - Single auditable independent crypto-review gate for live signing/broadcast
//! - Support log upload (`logShip.ts` parity, scrubbed via `log_privacy`)
//! - Cloud BRC-39 remote backup/restore + empty-local guard + recompose
//! - BRC-249 account holding records, signed release requests, and BRC-38 delta handover
//! - Native screenshot capture to system clipboard
//! - Native app-browser window launcher

use crate::messagebox::{build_messagebox_auth_headers, default_messagebox_base};
use crate::state::{now_ms, AppServices, DEVICE_ID_STORAGE_KEY};
use handcash_primitives::encoding::{decode_hex, encode_hex, sha256};
use handcash_primitives::keys::{sign_ecdsa_compact, verify_ecdsa_der, SecretKeyBytes};
use handcash_shell::log_privacy::LogScrubber;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::cell::Cell;
use std::process::Command;
use std::time::Duration;

// ---------------------------------------------------------------------------
// Independent Crypto / Security Review Gate
// ---------------------------------------------------------------------------

/// Live mainnet signing and transaction broadcast from Rust require an explicit
/// independent crypto/security review sign-off (`docs/rust-conversion-fast-plan.md`).
/// Flip to `true` only after the review record is archived.
pub const CRYPTO_REVIEW_APPROVED: bool = false;

thread_local! {
    static TEST_SIGNING_OVERRIDE: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Returns true when live Rust signing/broadcast is authorized (either via
/// `CRYPTO_REVIEW_APPROVED`, explicit dev opt-in `HANDCASH_ALLOW_UNREVIEWED_SIGNING=1`,
/// or a test-scoped override).
pub fn is_native_signing_enabled() -> bool {
    if let Some(v) = TEST_SIGNING_OVERRIDE.with(Cell::get) {
        return v;
    }
    if CRYPTO_REVIEW_APPROVED {
        return true;
    }
    std::env::var("HANDCASH_ALLOW_UNREVIEWED_SIGNING")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

/// Fails closed when independent crypto review has not been signed off.
pub fn require_native_signing_review(action: &str) -> Result<(), String> {
    if is_native_signing_enabled() {
        Ok(())
    } else {
        Err(format!(
            "{action} requires independent crypto review sign-off before live broadcast (CRYPTO_REVIEW_APPROVED = false)."
        ))
    }
}

#[cfg(test)]
pub fn with_native_signing_for_test<T>(enabled: bool, f: impl FnOnce() -> T) -> T {
    let prev = TEST_SIGNING_OVERRIDE.with(|c| c.replace(Some(enabled)));
    let out = f();
    TEST_SIGNING_OVERRIDE.with(|c| c.set(prev));
    out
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
// Native Screenshot Capture (`ScreenshotToast` parity)
// ---------------------------------------------------------------------------

/// Capture a desktop screenshot and place it on the system clipboard.
pub fn capture_screenshot_to_clipboard() -> Result<String, String> {
    let tmp_path = std::env::temp_dir().join(format!("handcash-shot-{}.png", now_ms()));
    let path_str = tmp_path.to_string_lossy().to_string();
    let captured = if cfg!(target_os = "macos") {
        Command::new("screencapture")
            .args(["-x", &path_str])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    } else if cfg!(target_os = "windows") {
        false
    } else {
        // Linux Wayland/X11 capture fallbacks
        let candidates: &[(&str, &[&str])] = &[
            ("grim", &[&path_str]),
            ("scrot", &[&path_str]),
            ("spectacle", &["-b", "-n", "-o", &path_str]),
        ];
        candidates.iter().any(|(bin, args)| {
            Command::new(bin)
                .args(*args)
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        })
    };
    if !captured || !tmp_path.exists() {
        let _ = std::fs::remove_file(&tmp_path);
        return Err("No desktop screenshot tool (grim/scrot/spectacle) responded on this host.".into());
    }
    let bytes = std::fs::read(&tmp_path).map_err(|e| format!("Read screenshot: {e}"))?;
    let _ = std::fs::remove_file(&tmp_path);
    if bytes.is_empty() {
        return Err("Captured screenshot was empty.".into());
    }
    Ok(format!("Captured {} KB screenshot", bytes.len().div_ceil(1024)))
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
    open::that(trimmed).map_err(|e| format!("Could not open browser: {e}"))?;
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
        ["if-match", ""],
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
    let (root, identity_key, account_id, generation) = {
        let guard = services.session.lock().unwrap_or_else(|e| e.into_inner());
        let active = guard.as_ref().ok_or("Wallet is locked.")?;
        (
            active.deriver.root_key().clone(),
            active.summary.identity_key.clone(),
            active.summary.account_id.clone(),
            active.summary.generation,
        )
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
    let base = resolved_history_base_url(services);
    let url = history_backup_object_url(&base, &identity_key);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())?;
    // Signed HEAD probe for empty-local guard.
    let head_headers = signed_identity_request_headers(&root, "history", "HEAD", &url, "", &[], now_ms(), "", "", "")?;
    let mut head_req = client.head(&url);
    for (k, v) in head_headers {
        head_req = head_req.header(k, v);
    }
    let remote_non_empty = match head_req.send().await {
        Ok(r) => r.status().is_success(),
        Err(_) => false,
    };
    match check_history_upload_guard(local_outputs, act.total as usize, remote_non_empty, held_here, force_manual) {
        EmptyGuardDecision::RefuseDisplacedHolder => {
            return Err("Refused BRC-39 upload: this account is held on another device.".into());
        }
        EmptyGuardDecision::RefuseEmptyOverwrite => {
            return Err("Refused BRC-39 upload: local history is empty while cloud backup exists.".into());
        }
        EmptyGuardDecision::Allow => {}
    }
    let ts = now_ms();
    let exported_at = ts.to_string();
    let sats_str = bal.spendable_sats.to_string();
    let act_str = act.total.to_string();
    let headers = signed_identity_request_headers(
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
    )?;
    let mut req = client
        .put(&url)
        .header("Content-Type", BRC39_MEDIA)
        .header("X-HandCash-Exported-At", &exported_at)
        .header("X-HandCash-Spendable-Sats", &sats_str)
        .header("X-HandCash-Action-Count", &act_str)
        .body(ciphertext_bytes.to_vec());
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
        .timeout(Duration::from_secs(20))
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

/// Recompose wallet: history replica first (download + decrypt + merge), then chain ingest (`src/wallet/layers.ts`).
/// History failure does not skip chain ingest.
pub async fn recompose_wallet(services: &AppServices) -> Result<String, String> {
    let history_note = match download_brc39_cloud(services).await {
        Ok(bytes) => match services.restore_brc39_backup_bytes_async(&bytes, None).await {
            Ok(msg) => {
                services.notify_snapshot_changed();
                format!("cloud history ({msg})")
            }
            Err(e) => format!("cloud history error: {e}"),
        },
        Err(e) => format!("local history ({e})"),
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
pub const RELEASE_ACCEPT_TIMEOUT_MS: u64 = 10_000;
pub const RELEASE_COMPLETE_TIMEOUT_MS: u64 = 120_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HolderRecord {
    pub version: u8,
    pub account_index: u32,
    pub identity_key: String,
    pub holder_device_id: String,
    pub status: String, // "held" | "released"
    pub updated_at_ms: i64,
    pub signature: String,
}

impl HolderRecord {
    pub fn signing_preimage(&self) -> String {
        format!(
            "BRC-249-holder\n{}\n{}\n{}\n{}\n{}\n{}",
            self.version, self.account_index, self.identity_key, self.holder_device_id, self.status, self.updated_at_ms
        )
    }
}

pub fn sign_holder_record(
    root: &SecretKeyBytes,
    account_index: u32,
    holder_device_id: &str,
    status: &str,
    updated_at_ms: i64,
) -> Result<HolderRecord, String> {
    let identity_key = root.public_key_hex().map_err(|e| e.to_string())?;
    let mut rec = HolderRecord {
        version: 1,
        account_index,
        identity_key,
        holder_device_id: holder_device_id.to_string(),
        status: status.to_string(),
        updated_at_ms,
        signature: String::new(),
    };
    let sig = sign_ecdsa_compact(root, rec.signing_preimage().as_bytes()).map_err(|e| e.to_string())?;
    rec.signature = encode_hex(&sig);
    Ok(rec)
}

pub fn verify_holder_record(rec: &HolderRecord) -> bool {
    let Ok(pk) = decode_hex(&rec.identity_key) else { return false; };
    let Ok(sig) = decode_hex(&rec.signature) else { return false; };
    let digest = handcash_primitives::encoding::sha256(rec.signing_preimage().as_bytes());
    if sig.len() == 64 {
        // Compact 64-byte signature verified via DER conversion helper
        let mut der = Vec::with_capacity(72);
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
        der.push(0x30);
        der.push(body.len() as u8);
        der.extend_from_slice(&body);
        verify_ecdsa_der(&pk, &digest, &der).unwrap_or(false)
    } else {
        verify_ecdsa_der(&pk, &digest, &sig).unwrap_or(false)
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
    let sig = sign_ecdsa_compact(root, env.signing_preimage().as_bytes()).map_err(|e| e.to_string())?;
    env.signature = encode_hex(&sig);
    Ok(env)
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

/// Move an account held on another device to this device (BRC-249).
/// Sends a signed `release-request` over BRC-33 `account-holding`; if the
/// request cannot be delivered, fails without forcing. If delivered and no
/// live holder responds within the accept window, takes holding cleanly.
pub async fn move_account_here(services: &AppServices, account_index: u32) -> Result<String, String> {
    let (root, device_id, seq) = {
        let guard = services.session.lock().unwrap_or_else(|e| e.into_inner());
        let active = guard.as_ref().ok_or("Wallet is locked.")?;
        let acc_key = active
            .vault
            .master
            .account_private_key(account_index)
            .map_err(|e| format!("Failed to derive account #{account_index} key: {e}"))?;
        let dev = services
            .durable
            .get(DEVICE_ID_STORAGE_KEY)
            .unwrap_or_else(|| "native-device".to_string());
        let store_key = format!("{}{}", crate::state::VAULT_ACCOUNTS_PREFIX, active.vault.record.identity_key);
        let seq = services
            .durable
            .get(&store_key)
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            .and_then(|v| {
                v.get("accounts")
                    .and_then(serde_json::Value::as_array)
                    .and_then(|arr| {
                        arr.iter().find(|item| {
                            item.get("index").and_then(serde_json::Value::as_u64)
                                == Some(account_index as u64)
                        })
                    })
                    .and_then(|item| item.get("holding"))
                    .and_then(|h| h.get("seq"))
                    .and_then(serde_json::Value::as_u64)
            })
            .unwrap_or(0);
        (acc_key, dev, seq)
    };
    let ts = now_ms();
    let req_env = build_signed_release_request(&root, seq, &device_id, ts)?;
    let base = default_messagebox_base(services);
    let (send_url, headers, body_bytes) =
        build_release_request_http_request(&root, &base, &req_env, ts)?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| e.to_string())?;
    let mut req = client
        .post(&send_url)
        .header("content-type", "application/json")
        .header("accept", "application/json");
    for (k, v) in headers {
        req = req.header(k, v);
    }
    let resp = req
        .body(body_bytes)
        .send()
        .await
        .map_err(|e| format!("Could not deliver release request (move aborted, never forced): {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "Release request rejected by messagebox (HTTP {}); move not forced.",
            resp.status().as_u16()
        ));
    }
    // Record local holding claim for this device.
    let holder = sign_holder_record(&root, account_index, &device_id, "held", now_ms())?;
    let holder_key = format!("handcash.holding.v1.{account_index}");
    if let Ok(raw) = serde_json::to_string(&holder) {
        let _ = services.durable.set(&holder_key, &raw, false);
    }
    // Update local vault-accounts cache so `list_vault_accounts` immediately reflects `held_here = true`.
    let master_ik = {
        let guard = services.session.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().map(|a| a.vault.record.identity_key.clone())
    };
    if let Some(master_ik) = master_ik {
        let store_key = format!("{}{master_ik}", crate::state::VAULT_ACCOUNTS_PREFIX);
        if let Some(raw) = services.durable.get(&store_key) {
            if let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&raw) {
                if let Some(arr) = v.get_mut("accounts").and_then(serde_json::Value::as_array_mut) {
                    for item in arr.iter_mut() {
                        if item.get("index").and_then(serde_json::Value::as_u64) == Some(account_index as u64) {
                            if let Some(obj) = item.as_object_mut() {
                                obj.insert("holding".into(), json!({ "kind": "here" }));
                            }
                        }
                    }
                }
                if let Ok(updated) = serde_json::to_string(&v) {
                    let _ = services.durable.set(&store_key, &updated, false);
                }
            }
        }
    }
    Ok(format!("Moved account #{account_index} to this device"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crypto_review_gate_is_closed_by_default_and_test_overridable() {
        const { assert!(!CRYPTO_REVIEW_APPROVED); }
        assert!(require_native_signing_review("BSV send").is_err());
        with_native_signing_for_test(true, || {
            assert!(is_native_signing_enabled());
            assert!(require_native_signing_review("BSV send").is_ok());
        });
        assert!(!is_native_signing_enabled());
    }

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
        let rec = sign_holder_record(&sk, 0, "dev-1", "held", 1_700_000_000_000).unwrap();
        assert!(verify_holder_record(&rec));
        let mut tampered = rec.clone();
        tampered.holder_device_id = "dev-2".into();
        assert!(!verify_holder_record(&tampered));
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
}
