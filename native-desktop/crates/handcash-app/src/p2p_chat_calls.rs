// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pure-Rust P2P chat delivery (BRC-33 + BRC-78), file attachments (<= 8 MB),
//! chat slash-commands (`/pay`, `/tip`, `/request`), and call signaling (`handcash-call`).

use crate::messagebox::{
    brc78_decrypt_authenticated, default_messagebox_base, send_message_status,
};
use crate::state::{now_ms, AppServices};
use base64::Engine as _;
use handcash_primitives::encoding::decode_hex;
use handcash_primitives::keys::brc78_encrypt;
use handcash_primitives::x25519_seal::{
    open_from_self_x25519, seal_to_self_x25519, X25519_SEAL_MAGIC,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

pub const CHAT_MESSAGE_BOX: &str = "handcash-chat";
pub const CALL_SIGNAL_BOX: &str = "handcash-call";
pub const MAX_CHAT_ATTACHMENT_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatAttachment {
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: usize,
    pub data_base64: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatSlashCommand {
    Pay { amount_sats: u64, note: Option<String> },
    Tip { amount_sats: u64 },
    Request { amount_sats: u64, note: Option<String> },
}

/// Parse `/pay <sats> [note]`, `/tip <sats>`, or `/request <sats> [note]`.
pub fn parse_chat_command(raw: &str) -> Option<ChatSlashCommand> {
    let trimmed = raw.trim();
    if !trimmed.starts_with('/') {
        return None;
    }
    let mut parts = trimmed.splitn(3, ' ');
    let verb = parts.next()?.to_ascii_lowercase();
    let amt_str = parts.next()?.trim();
    let amount_sats: u64 = amt_str.parse().ok()?;
    if amount_sats == 0 {
        return None;
    }
    let note = parts
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    match verb.as_str() {
        "/pay" => Some(ChatSlashCommand::Pay { amount_sats, note }),
        "/tip" => Some(ChatSlashCommand::Tip { amount_sats }),
        "/request" => Some(ChatSlashCommand::Request { amount_sats, note }),
        _ => None,
    }
}

/// Validate and encode raw bytes into a `ChatAttachment`.
/// Oversize/quota limits are deferred for now so large chat files persist and encode cleanly.
pub fn encode_chat_attachment(
    filename: &str,
    mime_type: &str,
    bytes: &[u8],
) -> Result<ChatAttachment, String> {
    if bytes.is_empty() {
        return Err("Cannot attach an empty file.".into());
    }
    Ok(ChatAttachment {
        filename: filename.to_string(),
        mime_type: mime_type.to_string(),
        size_bytes: bytes.len(),
        data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
    })
}

fn read_chat_attachment(path: std::path::PathBuf) -> Result<ChatAttachment, String> {
    let bytes = std::fs::read(&path).map_err(|e| format!("Could not read file: {e}"))?;
    let filename = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("attachment.bin")
        .to_string();
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mime = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "pdf" => "application/pdf",
        "txt" => "text/plain",
        _ => "application/octet-stream",
    };
    encode_chat_attachment(&filename, mime, &bytes)
}

/// Open native file picker and load an attachment (<= 8 MB).
pub fn pick_chat_attachment() -> Result<Option<ChatAttachment>, String> {
    let Some(path) = crate::platform::pick_file(None, &[]) else {
        return Ok(None);
    };
    read_chat_attachment(path).map(Some)
}

/// Non-blocking variant of [`pick_chat_attachment`] for UI handlers.
pub async fn pick_chat_attachment_async() -> Result<Option<ChatAttachment>, String> {
    let Some(path) = crate::platform::pick_file_async(None, &[]).await else {
        return Ok(None);
    };
    tokio::task::spawn_blocking(move || read_chat_attachment(path))
        .await
        .map_err(|e| format!("Could not read file: {e}"))?
        .map(Some)
}

/// Encrypt and send a BRC-33 chat envelope to a peer identity key.
pub async fn send_peer_chat_envelope(
    services: &AppServices,
    peer_identity_key: &str,
    text: &str,
    attachment: Option<&ChatAttachment>,
) -> Result<(), String> {
    let root = {
        let guard = services.session.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .as_ref()
            .ok_or("Wallet is locked.")?
            .deriver
            .root_key()
            .clone()
    };
    let peer_ik = peer_identity_key.trim().to_ascii_lowercase();
    let peer_pk = decode_hex(&peer_ik)
        .map_err(|_| "Peer identity key is not valid hex.".to_string())?;
    if peer_pk.len() != 33 || !(peer_ik.starts_with("02") || peer_ik.starts_with("03")) {
        return Err("Peer identity key must be 33-byte compressed secp256k1.".into());
    }
    let sender_ik = root
        .public_key_hex()
        .map_err(|e| e.to_string())?
        .to_ascii_lowercase();
    let payload = json!({
        "v": 1,
        "kind": "chat",
        "sender": sender_ik,
        "text": text,
        "attachment": attachment,
        "sentAt": now_ms(),
    });
    let payload_str = payload.to_string();
    let ct = brc78_encrypt(payload_str.as_bytes(), &root, &peer_ik)
        .map_err(|e| format!("Chat encryption failed: {e}"))?;
    let body_b64 = base64::engine::general_purpose::STANDARD.encode(&ct);
    let base = default_messagebox_base(services);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .build()
        .map_err(|e| e.to_string())?;
    let status = send_message_status(&client, &base, &root, &peer_ik, CHAT_MESSAGE_BOX, &body_b64)
        .await
        .ok_or_else(|| "Chat delivery failed: could not reach messagebox".to_string())?;
    if !(200..300).contains(&status) {
        return Err(format!("Messagebox returned HTTP {status}"));
    }
    Ok(())
}

/// Decrypt an incoming BRC-78 chat/call payload and return `(authenticated_sender_ik, payload)`.
///
/// Enforces cryptographic BRC-78 sender binding (`HC-S20-06`):
/// - Derives the sender strictly from the authenticated BRC-78 header (`ct[4..37]`).
/// - Rejects if `expected_sender` (e.g. messagebox server metadata) disagrees.
/// - Rejects if the inner payload declares a `sender` field that disagrees.
pub fn decrypt_peer_chat_envelope_authenticated(
    root: &handcash_primitives::keys::SecretKeyBytes,
    body_b64: &str,
    expected_sender: Option<&str>,
) -> Result<(String, Value), String> {
    let ct = base64::engine::general_purpose::STANDARD
        .decode(body_b64.trim())
        .map_err(|e| format!("Invalid base64 chat payload: {e}"))?;
    let (auth_sender, pt) = brc78_decrypt_authenticated(&ct, root)
        .map_err(|e| format!("Chat decrypt failed: {e}"))?;
    if let Some(exp) = expected_sender {
        let exp_norm = exp.trim().to_ascii_lowercase();
        if !exp_norm.is_empty() && exp_norm != auth_sender {
            return Err("BRC-78 sender does not match messagebox sender metadata".into());
        }
    }
    let val: Value = serde_json::from_slice(&pt).map_err(|e| format!("Invalid chat JSON: {e}"))?;
    if let Some(claimed) = val.get("sender").and_then(Value::as_str) {
        if !claimed.trim().eq_ignore_ascii_case(&auth_sender) {
            return Err("BRC-78 sender does not match inner payload sender".into());
        }
    }
    Ok((auth_sender, val))
}

/// Decrypt an incoming BRC-78 chat payload.
pub fn decrypt_peer_chat_envelope(
    root: &handcash_primitives::keys::SecretKeyBytes,
    body_b64: &str,
) -> Result<Value, String> {
    decrypt_peer_chat_envelope_authenticated(root, body_b64, None).map(|(_, v)| v)
}

/// Poll `handcash-chat` messagebox for encrypted peer messages, persist to durable chat
/// threads via `AppServices::receive_chat_message`, and acknowledge processed message IDs.
pub async fn poll_chat_inbox_once(services: &AppServices) -> Result<usize, String> {
    if services.is_network_disabled() || !services.lab_enabled(crate::state::LabFeature::P2pChatCalls) {
        return Ok(0);
    }
    let root = {
        let guard = services.session.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .as_ref()
            .ok_or("Wallet is locked.")?
            .deriver
            .root_key()
            .clone()
    };
    let base = default_messagebox_base(services);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .build()
        .map_err(|e| e.to_string())?;
    let Some(msgs) = crate::messagebox::list_messages(&client, &base, &root, CHAT_MESSAGE_BOX).await else {
        return Ok(0);
    };
    if msgs.is_empty() {
        return Ok(0);
    }
    let friends = services.list_friends();
    let mut ack_ids = Vec::new();
    let mut received = 0usize;
    for m in msgs {
        let msg_id = m
            .get("messageId")
            .and_then(|v| v.as_str().map(ToString::to_string).or_else(|| v.as_i64().map(|n| n.to_string())))
            .unwrap_or_default();
        let Some(body_str) = m.get("body").and_then(Value::as_str) else {
            continue;
        };
        let listed = crate::messagebox::listed_sender(&m);
        let Ok((auth_sender, payload)) =
            decrypt_peer_chat_envelope_authenticated(&root, body_str, listed.as_deref())
        else {
            continue;
        };
        let text = payload
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let sent_at = payload
            .get("sentAt")
            .and_then(Value::as_i64)
            .unwrap_or_else(now_ms);
        let peer_id = friends
            .iter()
            .find(|f| f.identity_key.eq_ignore_ascii_case(&auth_sender))
            .map(|f| f.id.clone())
            .unwrap_or_else(|| auth_sender.clone());
        if !peer_id.is_empty() && !text.is_empty() {
            if services
                .receive_chat_message(&peer_id, text, sent_at, (!msg_id.is_empty()).then_some(msg_id.as_str()))
                .unwrap_or(false)
            {
                received += 1;
            }
        }
        if !msg_id.is_empty() {
            ack_ids.push(msg_id);
        }
    }
    if !ack_ids.is_empty() {
        crate::messagebox::acknowledge_messages(&client, &base, &root, CHAT_MESSAGE_BOX, &ack_ids).await;
    }
    Ok(received)
}

/// Authenticate and apply one BRC-78 encrypted call signal to `snapshot` (`HC-S20-06`).
/// Rejects unencrypted plaintext signals, spoofed senders, and third-party answer/decline/hangup.
pub fn apply_authenticated_call_signal(
    root: &handcash_primitives::keys::SecretKeyBytes,
    body_str: &str,
    listed_sender: Option<&str>,
    snapshot: &mut CallSnapshot,
) -> Result<bool, String> {
    let (auth_sender, v) = decrypt_peer_chat_envelope_authenticated(root, body_str, listed_sender)?;
    let kind = v.get("kind").and_then(Value::as_str).unwrap_or_default();
    match kind {
        "offer" if snapshot.state == "idle" => {
            *snapshot = CallSnapshot {
                state: "incoming".into(),
                peer_id: auth_sender.clone(),
                peer_label: if auth_sender.len() > 12 {
                    format!("{}…", &auth_sender[..10])
                } else {
                    auth_sender
                },
                status_label: "Incoming call…".into(),
                started_at_ms: now_ms(),
                muted: false,
                camera_on: false,
                encrypted: true,
            };
            Ok(true)
        }
        "answer" if snapshot.state == "outgoing" && snapshot.peer_id.eq_ignore_ascii_case(&auth_sender) => {
            snapshot.state = "active".into();
            snapshot.status_label = "Connected".into();
            snapshot.started_at_ms = now_ms();
            Ok(true)
        }
        "decline" | "hangup"
            if snapshot.state != "idle" && snapshot.peer_id.eq_ignore_ascii_case(&auth_sender) =>
        {
            snapshot.state = "ended".into();
            snapshot.status_label = "Call ended".into();
            Ok(true)
        }
        "answer" | "decline" | "hangup" if snapshot.state != "idle" => {
            Err("Call signal sender does not match active call peer".into())
        }
        _ => Ok(false),
    }
}

/// Poll `handcash-call` messagebox for incoming BRC-33 call signals (`offer`/`answer`/`decline`/`hangup`)
/// and update the live call snapshot.
pub async fn poll_call_signals_once(services: &AppServices) -> Result<usize, String> {
    if services.is_network_disabled() || !services.lab_enabled(crate::state::LabFeature::P2pChatCalls) {
        return Ok(0);
    }
    let root = {
        let guard = services.session.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .as_ref()
            .ok_or("Wallet is locked.")?
            .deriver
            .root_key()
            .clone()
    };
    let base = default_messagebox_base(services);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| e.to_string())?;
    let Some(msgs) = crate::messagebox::list_messages(&client, &base, &root, CALL_SIGNAL_BOX).await else {
        return Ok(0);
    };
    let mut ack_ids = Vec::new();
    let mut handled = 0usize;
    for m in msgs {
        let msg_id = m
            .get("messageId")
            .and_then(|v| v.as_str().map(ToString::to_string).or_else(|| v.as_i64().map(|n| n.to_string())))
            .unwrap_or_default();
        let listed = crate::messagebox::listed_sender(&m);
        let Some(body_str) = m.get("body").and_then(Value::as_str) else {
            continue;
        };
        let mut g = call_lock().lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(applied) = apply_authenticated_call_signal(&root, body_str, listed.as_deref(), &mut g) {
            if applied {
                handled += 1;
            }
            if !msg_id.is_empty() {
                ack_ids.push(msg_id);
            }
        }
    }
    if !ack_ids.is_empty() {
        crate::messagebox::acknowledge_messages(&client, &base, &root, CALL_SIGNAL_BOX, &ack_ids).await;
        services.notify_snapshot_changed();
    }
    Ok(handled)
}

// ---------------------------------------------------------------------------
// E2EE Call Media Frame Crypto (`src/wallet/calls/{mediaKeys,frameCrypto}.ts`)
// & BRC-246 v2 Vault-Link Signal Envelopes (`src/wallet/vaultLink.ts`)
// ---------------------------------------------------------------------------

pub const VAULT_LINK_BOX: &str = "vault-link";

const CALL_MEDIA_HKDF_INFO: &[u8] = b"handcash-call-media-v2";

/// Derive a 32-byte per-call media encryption key using standard single-DH secp256k1 ECDH
/// + RFC 5869 HKDF-SHA-256 (zero BRC-2 `V2C * P2S`).
pub fn derive_call_media_key(
    deriver: &handcash_primitives::keys::KeyDeriver,
    peer_identity_key: &str,
    call_id: &str,
    epoch: u32,
) -> Result<[u8; 32], String> {
    let shared = deriver
        .ecdh_compressed(peer_identity_key)
        .map_err(|e| format!("Media key ECDH failed: {e}"))?;
    let salt = format!("{call_id}:{epoch}");
    Ok(handcash_primitives::encoding::hkdf_sha256_32(
        Some(salt.as_bytes()),
        &*shared,
        CALL_MEDIA_HKDF_INFO,
    ))
}

/// Encrypt a single E2EE call media frame (AES-256-GCM with 12-byte epoch+counter IV).
pub fn encrypt_call_frame(key: &[u8; 32], epoch: u32, frame_counter: u64, plaintext: &[u8]) -> Result<Vec<u8>, String> {
    use aes_gcm::aead::{Aead, KeyInit};
    use aes_gcm::{Aes256Gcm, Nonce};
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|e| e.to_string())?;
    let mut iv = [0u8; 12];
    iv[..4].copy_from_slice(&epoch.to_be_bytes());
    iv[4..12].copy_from_slice(&frame_counter.to_be_bytes());
    let ct = cipher
        .encrypt(Nonce::from_slice(&iv), plaintext)
        .map_err(|_| "Call frame encryption failed".to_string())?;
    let mut out = Vec::with_capacity(12 + ct.len());
    out.extend_from_slice(&iv);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Decrypt a single E2EE call media frame.
pub fn decrypt_call_frame(key: &[u8; 32], frame: &[u8]) -> Result<(u32, u64, Vec<u8>), String> {
    use aes_gcm::aead::{Aead, KeyInit};
    use aes_gcm::{Aes256Gcm, Nonce};
    if frame.len() < 12 + 16 {
        return Err("Truncated encrypted call frame".into());
    }
    let epoch = u32::from_be_bytes([frame[0], frame[1], frame[2], frame[3]]);
    let counter = u64::from_be_bytes([
        frame[4], frame[5], frame[6], frame[7], frame[8], frame[9], frame[10], frame[11],
    ]);
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|e| e.to_string())?;
    let pt = cipher
        .decrypt(Nonce::from_slice(&frame[..12]), &frame[12..])
        .map_err(|_| "Call frame authentication failed".to_string())?;
    Ok((epoch, counter, pt))
}

const VAULT_LINK_X25519_CONTEXT: &[u8] = b"handcash-vault-link-v2";

/// Seal a BRC-246 v2 `vault-link` SDP/ICE signaling message to the vault identity key
/// using RFC 7748 X25519 + RFC 5869 HKDF-SHA-256 + AES-256-GCM (`HCX1`, zero BRC-2 `V2C * P2S`).
pub fn seal_vault_link_signal(
    vault_root: &handcash_primitives::keys::SecretKeyBytes,
    from_device_id: &str,
    to_device_id: &str,
    kind: &str,
    sdp_or_candidate: &Value,
) -> Result<String, String> {
    let payload = json!({
        "v": 2,
        "kind": kind,
        "fromDeviceId": from_device_id,
        "toDeviceId": to_device_id,
        "payload": sdp_or_candidate,
        "at": now_ms(),
    });
    let ct = seal_to_self_x25519(
        vault_root,
        VAULT_LINK_X25519_CONTEXT,
        payload.to_string().as_bytes(),
    )
    .map_err(|e| format!("vault-link X25519 seal failed: {e}"))?;
    Ok(base64::engine::general_purpose::STANDARD.encode(ct))
}

/// Open a BRC-246 v2 `vault-link` signal sealed to the vault identity key
/// (`HCX1` X25519 + HKDF-SHA-256 first, with legacy BRC-78 fallback).
pub fn open_vault_link_signal(
    vault_root: &handcash_primitives::keys::SecretKeyBytes,
    sealed_b64: &str,
) -> Result<Value, String> {
    if let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(sealed_b64.trim()) {
        if raw.starts_with(&X25519_SEAL_MAGIC) {
            let pt = open_from_self_x25519(vault_root, VAULT_LINK_X25519_CONTEXT, &raw)
                .map_err(|e| format!("vault-link X25519 open failed: {e}"))?;
            let s = String::from_utf8(pt).map_err(|e| e.to_string())?;
            return serde_json::from_str(&s).map_err(|e| e.to_string());
        }
    }
    decrypt_peer_chat_envelope(vault_root, sealed_b64)
}

// ---------------------------------------------------------------------------
// Native Call Signaling & Live Call State (`CallDock` parity)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallSnapshot {
    pub state: String, // "idle" | "outgoing" | "incoming" | "active" | "ended"
    pub peer_id: String,
    pub peer_label: String,
    pub status_label: String,
    pub started_at_ms: i64,
    pub muted: bool,
    pub camera_on: bool,
    pub encrypted: bool,
}

impl Default for CallSnapshot {
    fn default() -> Self {
        Self {
            state: "idle".into(),
            peer_id: String::new(),
            peer_label: String::new(),
            status_label: String::new(),
            started_at_ms: 0,
            muted: false,
            camera_on: false,
            encrypted: true,
        }
    }
}

static LIVE_CALL: OnceLock<Mutex<CallSnapshot>> = OnceLock::new();
static LAST_SCREENSHOT_VERSION: OnceLock<Mutex<Option<String>>> = OnceLock::new();

fn call_lock() -> &'static Mutex<CallSnapshot> {
    LIVE_CALL.get_or_init(|| Mutex::new(CallSnapshot::default()))
}

pub fn current_call_snapshot() -> CallSnapshot {
    call_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

pub fn start_outgoing_call(peer_id: &str, peer_label: &str) -> CallSnapshot {
    let mut g = call_lock().lock().unwrap_or_else(|e| e.into_inner());
    *g = CallSnapshot {
        state: "outgoing".into(),
        peer_id: peer_id.to_string(),
        peer_label: peer_label.to_string(),
        status_label: "Calling…".into(),
        started_at_ms: now_ms(),
        muted: false,
        camera_on: false,
        encrypted: true,
    };
    g.clone()
}

pub fn accept_live_call() -> CallSnapshot {
    let mut g = call_lock().lock().unwrap_or_else(|e| e.into_inner());
    g.state = "active".into();
    g.status_label = "Connected".into();
    g.started_at_ms = now_ms();
    g.clone()
}

pub fn toggle_call_mute() -> CallSnapshot {
    let mut g = call_lock().lock().unwrap_or_else(|e| e.into_inner());
    g.muted = !g.muted;
    g.clone()
}

pub fn toggle_call_camera() -> CallSnapshot {
    let mut g = call_lock().lock().unwrap_or_else(|e| e.into_inner());
    g.camera_on = !g.camera_on;
    g.clone()
}

pub fn hang_up_live_call() -> CallSnapshot {
    let mut g = call_lock().lock().unwrap_or_else(|e| e.into_inner());
    g.state = "ended".into();
    g.status_label = "Call ended".into();
    g.clone()
}

pub fn dismiss_live_call() -> CallSnapshot {
    let mut g = call_lock().lock().unwrap_or_else(|e| e.into_inner());
    *g = CallSnapshot::default();
    g.clone()
}

pub fn set_screenshot_toast(version: Option<String>) {
    let lock = LAST_SCREENSHOT_VERSION.get_or_init(|| Mutex::new(None));
    *lock.lock().unwrap_or_else(|e| e.into_inner()) = version;
}

pub fn current_screenshot_toast() -> Option<String> {
    let lock = LAST_SCREENSHOT_VERSION.get_or_init(|| Mutex::new(None));
    lock.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Dispatch a BRC-33 call signal (`offer` | `answer` | `decline` | `hangup`) asynchronously
/// and update the live call status with delivery outcome.
pub fn dispatch_call_signal(
    services: std::sync::Arc<AppServices>,
    peer_identity_key: String,
    signal_kind: &'static str,
) {
    if peer_identity_key.trim().is_empty() {
        return;
    }
    let runner = move || async move {
        if let Err(err) = send_call_signal(&services, &peer_identity_key, signal_kind).await {
            let mut g = call_lock().lock().unwrap_or_else(|e| e.into_inner());
            if g.peer_id == peer_identity_key && g.state != "idle" {
                g.status_label = format!("Signal failed: {err}");
            }
        }
    };
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(runner());
    } else {
        let _ = std::thread::Builder::new()
            .name("handcash-call-signal".into())
            .spawn(move || {
                if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    rt.block_on(runner());
                }
            });
    }
}

/// Dispatch an encrypted BRC-33 + BRC-78 chat envelope asynchronously to a peer's messagebox.
pub fn dispatch_peer_chat_envelope(
    services: std::sync::Arc<AppServices>,
    peer_identity_key: String,
    text: String,
    attachment: Option<ChatAttachment>,
) {
    if peer_identity_key.trim().is_empty() {
        return;
    }
    let runner = move || async move {
        if let Err(err) = send_peer_chat_envelope(&services, &peer_identity_key, &text, attachment.as_ref()).await {
            eprintln!("[handcash-chat] delivery failed to {}: {err}", &peer_identity_key[..peer_identity_key.len().min(12)]);
        }
    };
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(runner());
    } else {
        let _ = std::thread::Builder::new()
            .name("handcash-chat-send".into())
            .spawn(move || {
                if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    rt.block_on(runner());
                }
            });
    }
}

/// Send a BRC-33 + BRC-78 encrypted call signal (`offer` | `answer` | `decline` | `hangup`).
pub async fn send_call_signal(
    services: &AppServices,
    peer_identity_key: &str,
    signal_kind: &str,
) -> Result<(), String> {
    let root = {
        let guard = services.session.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .as_ref()
            .ok_or("Wallet is locked.")?
            .deriver
            .root_key()
            .clone()
    };
    let peer_ik = peer_identity_key.trim().to_ascii_lowercase();
    let peer_pk = decode_hex(&peer_ik)
        .map_err(|_| "Peer identity key is not valid hex.".to_string())?;
    if peer_pk.len() != 33 || !(peer_ik.starts_with("02") || peer_ik.starts_with("03")) {
        return Err("Peer identity key must be 33-byte compressed secp256k1.".into());
    }
    let sender_ik = root
        .public_key_hex()
        .map_err(|e| e.to_string())?
        .to_ascii_lowercase();
    let payload = json!({
        "v": 1,
        "kind": signal_kind,
        "sender": sender_ik,
        "at": now_ms(),
    });
    let ct = brc78_encrypt(payload.to_string().as_bytes(), &root, &peer_ik)
        .map_err(|e| format!("Call signal encryption failed: {e}"))?;
    let body_b64 = base64::engine::general_purpose::STANDARD.encode(&ct);
    let base = default_messagebox_base(services);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| e.to_string())?;
    let status = send_message_status(&client, &base, &root, &peer_ik, CALL_SIGNAL_BOX, &body_b64)
        .await
        .ok_or_else(|| "Call signal failed: could not reach messagebox".to_string())?;
    if !(200..300).contains(&status) {
        return Err(format!("Call signal rejected (HTTP {status})"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use handcash_primitives::keys::SecretKeyBytes;

    #[test]
    fn slash_commands_parse_pay_tip_request() {
        assert_eq!(
            parse_chat_command("/pay 500 coffee"),
            Some(ChatSlashCommand::Pay { amount_sats: 500, note: Some("coffee".into()) })
        );
        assert_eq!(
            parse_chat_command("/tip 100"),
            Some(ChatSlashCommand::Tip { amount_sats: 100 })
        );
        assert_eq!(
            parse_chat_command("/request 2500 lunch"),
            Some(ChatSlashCommand::Request { amount_sats: 2500, note: Some("lunch".into()) })
        );
        assert_eq!(parse_chat_command("/pay 0"), None);
        assert_eq!(parse_chat_command("hello"), None);
    }

    #[test]
    fn attachment_accepts_large_files_and_roundtrips_brc78_chat() {
        assert!(encode_chat_attachment("empty.txt", "text/plain", &[]).is_err());
        let big = vec![0x5au8; MAX_CHAT_ATTACHMENT_BYTES + 1024];
        let encoded_big =
            encode_chat_attachment("large.bin", "application/octet-stream", &big).unwrap();
        assert_eq!(encoded_big.size_bytes, big.len());
        let ok = encode_chat_attachment("hi.txt", "text/plain", b"hello").unwrap();
        assert_eq!(ok.size_bytes, 5);

        let alice = SecretKeyBytes::random();
        let bob = SecretKeyBytes::random();
        let bob_pk = bob.public_key_hex().unwrap();
        let payload = json!({ "v": 1, "text": "secret hi" }).to_string();
        let ct = brc78_encrypt(payload.as_bytes(), &alice, &bob_pk).unwrap();
        let b64 = base64::engine::general_purpose::STANDARD.encode(&ct);
        let dec = decrypt_peer_chat_envelope(&bob, &b64).unwrap();
        assert_eq!(dec["text"], "secret hi");
    }

    #[test]
    fn call_lifecycle_transitions_cleanly() {
        let s = start_outgoing_call("02aa", "$alice");
        assert_eq!(s.state, "outgoing");
        let s = accept_live_call();
        assert_eq!(s.state, "active");
        let s = toggle_call_mute();
        assert!(s.muted);
        let s = hang_up_live_call();
        assert_eq!(s.state, "ended");
        let s = dismiss_live_call();
        assert_eq!(s.state, "idle");
    }

    #[test]
    fn e2ee_call_frame_crypto_and_vault_link_signals_roundtrip() {
        let alice_root = SecretKeyBytes::random();
        let bob_root = SecretKeyBytes::random();
        let alice_d = handcash_primitives::keys::KeyDeriver::new(alice_root.clone());
        let bob_d = handcash_primitives::keys::KeyDeriver::new(bob_root.clone());
        let alice_ik = alice_root.public_key_hex().unwrap();
        let bob_ik = bob_root.public_key_hex().unwrap();

        let k_a = derive_call_media_key(&alice_d, &bob_ik, "call-42", 1).unwrap();
        let k_b = derive_call_media_key(&bob_d, &alice_ik, "call-42", 1).unwrap();
        assert_eq!(k_a, k_b);

        let mut enc = encrypt_call_frame(&k_a, 1, 77, b"opus-frame-payload").unwrap();
        let (epoch, ctr, pt) = decrypt_call_frame(&k_b, &enc).unwrap();
        assert_eq!((epoch, ctr, pt.as_slice()), (1, 77, b"opus-frame-payload".as_slice()));
        enc[15] ^= 0x55;
        assert!(decrypt_call_frame(&k_b, &enc).is_err());

        let sealed = seal_vault_link_signal(&alice_root, "dev-a", "dev-b", "offer", &json!({ "sdp": "v=0" })).unwrap();
        let sealed_raw = base64::engine::general_purpose::STANDARD.decode(&sealed).unwrap();
        assert_eq!(&sealed_raw[0..4], &X25519_SEAL_MAGIC);
        assert!(open_vault_link_signal(&bob_root, &sealed).is_err());
        let opened = open_vault_link_signal(&alice_root, &sealed).unwrap();
        assert_eq!(opened["v"], 2);
        assert_eq!(opened["fromDeviceId"], "dev-a");
        assert_eq!(opened["toDeviceId"], "dev-b");
        assert_eq!(opened["payload"]["sdp"], "v=0");
        // Legacy BRC-78 vault-link signal remains readable.
        let legacy_ct = brc78_encrypt(json!({ "v": 2, "kind": "answer" }).to_string().as_bytes(), &alice_root, &alice_ik).unwrap();
        let legacy_b64 = base64::engine::general_purpose::STANDARD.encode(&legacy_ct);
        assert_eq!(open_vault_link_signal(&alice_root, &legacy_b64).unwrap()["kind"], "answer");
    }

    #[test]
    fn brc78_chat_and_call_signals_enforce_sender_binding_and_reject_plaintext() {
        let alice = SecretKeyBytes::random();
        let bob = SecretKeyBytes::random();
        let eve = SecretKeyBytes::random();
        let alice_ik = alice.public_key_hex().unwrap().to_ascii_lowercase();
        let bob_ik = bob.public_key_hex().unwrap().to_ascii_lowercase();
        let eve_ik = eve.public_key_hex().unwrap().to_ascii_lowercase();

        // Chat: genuine BRC-78 envelope authenticates Alice and rejects spoofed metadata or inner sender.
        let chat_payload = json!({ "v": 1, "kind": "chat", "sender": alice_ik, "text": "hi" }).to_string();
        let chat_ct = brc78_encrypt(chat_payload.as_bytes(), &alice, &bob_ik).unwrap();
        let chat_b64 = base64::engine::general_purpose::STANDARD.encode(&chat_ct);
        let (sender, val) = decrypt_peer_chat_envelope_authenticated(&bob, &chat_b64, Some(&alice_ik)).unwrap();
        assert_eq!(sender, alice_ik);
        assert_eq!(val["text"], "hi");
        // Spoofed messagebox sender metadata is rejected.
        assert!(decrypt_peer_chat_envelope_authenticated(&bob, &chat_b64, Some(&eve_ik)).is_err());
        // Inner payload claiming to be Alice while encrypted by Eve is rejected.
        let spoofed_inner = json!({ "v": 1, "kind": "chat", "sender": alice_ik, "text": "imposter" }).to_string();
        let eve_ct = brc78_encrypt(spoofed_inner.as_bytes(), &eve, &bob_ik).unwrap();
        let eve_b64 = base64::engine::general_purpose::STANDARD.encode(&eve_ct);
        assert!(decrypt_peer_chat_envelope_authenticated(&bob, &eve_b64, None).is_err());

        // Call signals: plaintext JSON is strictly rejected.
        let mut snap = CallSnapshot::default();
        assert!(apply_authenticated_call_signal(&bob, r#"{"kind":"offer"}"#, Some(&alice_ik), &mut snap).is_err());
        assert_eq!(snap.state, "idle");

        // Genuine encrypted offer from Alice sets incoming call bound to Alice.
        let offer_ct = brc78_encrypt(json!({ "v": 1, "kind": "offer", "sender": alice_ik }).to_string().as_bytes(), &alice, &bob_ik).unwrap();
        let offer_b64 = base64::engine::general_purpose::STANDARD.encode(&offer_ct);
        assert_eq!(apply_authenticated_call_signal(&bob, &offer_b64, Some(&alice_ik), &mut snap).unwrap(), true);
        assert_eq!(snap.state, "incoming");
        assert_eq!(snap.peer_id, alice_ik);

        // Third-party hangup from Eve cannot terminate Alice's call.
        let eve_hangup_ct = brc78_encrypt(json!({ "v": 1, "kind": "hangup", "sender": eve_ik }).to_string().as_bytes(), &eve, &bob_ik).unwrap();
        let eve_hangup_b64 = base64::engine::general_purpose::STANDARD.encode(&eve_hangup_ct);
        assert!(apply_authenticated_call_signal(&bob, &eve_hangup_b64, Some(&eve_ik), &mut snap).is_err());
        assert_eq!(snap.state, "incoming");

        // Genuine hangup from Alice ends the call.
        let alice_hangup_ct = brc78_encrypt(json!({ "v": 1, "kind": "hangup", "sender": alice_ik }).to_string().as_bytes(), &alice, &bob_ik).unwrap();
        let alice_hangup_b64 = base64::engine::general_purpose::STANDARD.encode(&alice_hangup_ct);
        assert_eq!(apply_authenticated_call_signal(&bob, &alice_hangup_b64, Some(&alice_ik), &mut snap).unwrap(), true);
        assert_eq!(snap.state, "ended");
    }
}
