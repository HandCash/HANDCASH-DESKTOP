// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pure-Rust BRC-33 messagebox client for peer identity card exchange
//! (`handcash-identity-card:` / `handcash-identity-card-request:v1`) and
//! vault-scoped encrypted identity bundle sync (`vault-identities` own-box).
//! Wire-compatible with `src/wallet/messageboxAuth.ts`, `messageEnvelope.ts`,
//! `identityCard.ts`, `identityCardShare.ts`, and `identityPeerSync.ts`.

use crate::device_peer::{
    export_local_identity_bundle_with_limit, merge_remote_identity_bundle, IdentityMergeStats,
};
use crate::state::{AppServices, SessionSummary};
use base64::Engine as _;
use handcash_bitcoin::issuer::{
    normalize_bap_id, normalize_issuer_identity_key, verify_and_decrypt_profile_certificate,
    verify_issuer_identity_package,
};
use handcash_primitives::encoding::{decode_hex, encode_hex, sha256};
use handcash_primitives::keys::{
    anyone_private_key, brc78_decrypt, brc78_encrypt, p2pkh_address_from_pubkey,
    sign_ecdsa_compact, sign_ecdsa_der, verify_bsm, verify_ecdsa_der, Counterparty, KeyDeriver,
    SecretKeyBytes,
};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const IDENTITY_CARD_PREFIX: &str = "handcash-identity-card:";
pub const IDENTITY_CARD_REQUEST: &str = "handcash-identity-card-request:v1";
pub const VAULT_IDENTITIES_BOX: &str = "vault-identities";
pub const BNT_BOX: &str = "bnt";
pub const IPT_BOX: &str = "ipt";
pub const WIRE_MESSAGE_PREFIX: &str = "handcash-message:";
const BRC29_NOTICES_KEY_PREFIX: &str = "handcash.brc29.notices.v1";
const BRC29_ITEM_NOTICES_KEY_PREFIX: &str = "handcash.brc29.item-notices.v1";
const ASSET_NOTICES_KEY_PREFIX: &str = "handcash.asset-notices.v1";
const DELIVERY_RECEIPT_TYPE: &str = "receipt";
const UNACKED_AUTO_RESEND_DELAY_MS: i64 = 24 * 60 * 60 * 1000;
const MAX_ASSET_WIRE_BODY_BYTES: usize = 240_000;
const MAX_INLINE_BEEF_BYTES: usize = 160_000;
const WALLET_CONFIG_KEY: &str = "handcash.brc100.walletConfig.v1";
const PEER_ENVELOPE_VERSION: &str = "1.0";
const MAX_CARD_WIRE_CHARS: usize = 240_000;
const MAX_OWN_BOX_BUNDLE_BYTES: usize = 180_000;
const FUTURE_SKEW_MS: i64 = 10 * 60 * 1000;
const CARD_REQUEST_COOLDOWN_MS: i64 = 6 * 60 * 60 * 1000;
const MANUAL_CARD_REQUEST_COOLDOWN_MS: i64 = 60 * 1000;
const CARD_REQUEST_CACHE_KEY: &str = "handcash.identityCardReq.v1";
const MAX_INBOX_DRAIN_PAGES: usize = 10;
const OWN_BOX_STALE_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const PROTOCOL_CARD_V1: (u8, &str) = (2, "bap identity card");
const PROTOCOL_CARD_V2: (u8, &str) = (2, "identity card");
const CARD_KEY_ID: &str = "1";

const LAST_CARD_REQUESTED_MAX: usize = 256;
const LAST_PUSHED_BUNDLE_HASH_MAX: usize = 64;
const MESSAGEBOX_PEER_MODES_MAX: usize = 128;

static LAST_CARD_REQUESTED: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();
static LAST_PUSHED_BUNDLE_HASH: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();

use crate::state::now_ms;

/// Format Unix epoch milliseconds as canonical ISO-8601 UTC (`YYYY-MM-DDTHH:MM:SS.mmmZ`),
/// matching JS `new Date(ms).toISOString()`.
pub fn iso_utc_from_ms(ms: i64) -> String {
    let clamped = ms.max(0);
    let millis = clamped % 1000;
    let total_secs = clamped / 1000;
    let secs = total_secs % 60;
    let total_mins = total_secs / 60;
    let mins = total_mins % 60;
    let total_hours = total_mins / 60;
    let hours = total_hours % 24;
    let days = total_hours / 24;
    // Howard Hinnant's civil-from-days algorithm (exact for all proleptic Gregorian dates).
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
    format!(
        "{year:04}-{m:02}-{d:02}T{hours:02}:{mins:02}:{secs:02}.{millis:03}Z"
    )
}

/// Parse canonical ISO-8601 UTC (`YYYY-MM-DDTHH:MM:SS(.mmm)?Z`) into epoch milliseconds.
fn parse_iso_utc_ms(s: &str) -> Option<i64> {
    let s = s.trim();
    if !s.ends_with('Z') || s.len() < 20 {
        return None;
    }
    let body = &s[..s.len() - 1];
    let (date_part, time_part) = body.split_once('T')?;
    let mut dp = date_part.split('-');
    let year: i64 = dp.next()?.parse().ok()?;
    let month: u32 = dp.next()?.parse().ok()?;
    let day: u32 = dp.next()?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let (hms, frac) = match time_part.split_once('.') {
        Some((a, b)) => (a, b),
        None => (time_part, "0"),
    };
    let mut tp = hms.split(':');
    let hour: i64 = tp.next()?.parse().ok()?;
    let min: i64 = tp.next()?.parse().ok()?;
    let sec: i64 = tp.next()?.parse().ok()?;
    if hour > 23 || min > 59 || sec > 59 {
        return None;
    }
    let mut ms_str = frac.chars().take(3).collect::<String>();
    while ms_str.len() < 3 {
        ms_str.push('0');
    }
    let millis: i64 = ms_str.parse().ok()?;
    // Days from civil (inverse of civil_from_days)
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m_adj = if month > 2 { month - 3 } else { month + 9 } as u64;
    let doy = (153 * m_adj + 2) / 5 + (day as u64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + (doe as i64) - 719_468;
    Some((((days * 24 + hour) * 60 + min) * 60 + sec) * 1000 + millis)
}

/// Resolve default BRC-33 messagebox base URL from custom Services override (identity key or URL),
/// custom `walletConfig.v1` host, or HandCash's official identity (`https://handcash.io/services/v1/messagebox`).
pub fn default_messagebox_base(services: &AppServices) -> String {
    let ensure_suffix = |raw: &str| -> String {
        let trimmed = raw.trim().trim_end_matches('/');
        if trimmed.ends_with("/messagebox") {
            trimmed.to_string()
        } else {
            format!("{trimmed}/v1/messagebox")
        }
    };

    if let Some(custom) = crate::service_directory::configured_messagebox_provider(services) {
        if crate::service_directory::is_compressed_pubkey_hex(&custom) {
            let resolved = crate::service_directory::resolve_messagebox_endpoint(services, &custom);
            if !resolved.url.is_empty() {
                return ensure_suffix(&resolved.url);
            }
            return crate::service_directory::DEFAULT_HANDCASH_MESSAGEBOX_URL.to_string();
        }
        return ensure_suffix(&custom);
    }

    let custom_wallet_config_origin = services
        .durable
        .get(WALLET_CONFIG_KEY)
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| {
            v.get("historyBaseUrl")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| handcash_shell::bridge_protocol::is_allowed_https_or_loopback_url(s))
                .filter(|s| !crate::service_directory::is_known_handcash_messagebox_url(s))
                .map(ToString::to_string)
        });
    if let Some(origin) = custom_wallet_config_origin {
        return ensure_suffix(&origin);
    }

    let resolved = crate::service_directory::resolve_messagebox_endpoint(
        services,
        crate::service_directory::HANDCASH_SERVICE_ROOT_KEY,
    );
    if !resolved.url.is_empty() {
        return ensure_suffix(&resolved.url);
    }
    crate::service_directory::DEFAULT_HANDCASH_MESSAGEBOX_URL.to_string()
}

/// True when `base_url` is a known HandCash BRC-CLOUD origin (`https://handcash.io/services`,
/// `brc-cloud.bcryderman.workers.dev`, or `brc-cloud.handcash.io`), which accepts `X-BRC103-*` and
/// `HandCash-request-v1` (`X-HandCash-*`) headers (`src/wallet/messageTransport.ts:messageboxHostAllowsAuthrite`).
pub fn messagebox_host_allows_authrite(base_url: &str) -> bool {
    let trimmed = base_url.trim();
    if trimmed.starts_with('/') && !trimmed.starts_with("//") {
        return true;
    }
    let Some(url) = handcash_shell::bridge_protocol::parse_strict_https_or_loopback_url(trimmed)
    else {
        return false;
    };
    let is_handcash_proxy = url
        .host_str()
        .is_some_and(|h| h.eq_ignore_ascii_case("handcash.io"))
        && (url.path() == "/services" || url.path().starts_with("/services/"));
    url.scheme() == "https"
        && (is_handcash_proxy
            || url.host_str().is_some_and(|h| {
                h.eq_ignore_ascii_case(handcash_primitives::PUBLIC_BRC_CLOUD_HOST)
                    || h.eq_ignore_ascii_case("brc-cloud.handcash.io")
            }))
}

/// Build exact `X-BRC33-*` and `X-BRC103-*` auth headers matching `src/wallet/messageboxAuth.ts`.
pub fn build_messagebox_auth_headers(
    root: &SecretKeyBytes,
    method: &str,
    message_box: &str,
    timestamp_ms: i64,
) -> Result<Vec<(&'static str, String)>, String> {
    if !matches!(
        method,
        "sendMessage" | "listMessages" | "acknowledgeMessage" | "files"
    ) {
        return Err(format!("Invalid BRC-33 messagebox method: {method}"));
    }
    let box_name = message_box.trim();
    if box_name.is_empty() || box_name.bytes().any(|b| b.is_ascii_control()) {
        return Err("Invalid BRC-33 messageBox name".to_string());
    }
    let ik = root
        .public_key_hex()
        .map_err(|e| e.to_string())?
        .to_ascii_lowercase();
    let nonce_key = SecretKeyBytes::random();
    let nonce = encode_hex(&nonce_key.as_bytes()[..16]);
    let preimage = format!("BRC-33-lite\n{method}\n{box_name}\n{timestamp_ms}");
    let authrite_preimage =
        format!("BRC-103-identity\n{method}\n{box_name}\n{timestamp_ms}\n{nonce}");
    let sig = sign_ecdsa_compact(root, preimage.as_bytes()).map_err(|e| e.to_string())?;
    let authrite_sig =
        sign_ecdsa_compact(root, authrite_preimage.as_bytes()).map_err(|e| e.to_string())?;
    Ok(vec![
        ("X-BRC33-Identity", ik.clone()),
        ("X-BRC33-Timestamp", timestamp_ms.to_string()),
        ("X-BRC33-Signature", encode_hex(&sig)),
        ("X-BRC103-Identity", ik),
        ("X-BRC103-Timestamp", timestamp_ms.to_string()),
        ("X-BRC103-Nonce", nonce),
        ("X-BRC103-Signature", encode_hex(&authrite_sig)),
    ])
}

/// RFC 8785 deterministic JSON serialization matching `canonicalizeJson` in `messageEnvelope.ts`.
pub fn canonicalize_json(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(b) => if *b { "true" } else { "false" }.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string()),
        Value::Array(arr) => {
            let parts: Vec<String> = arr.iter().map(canonicalize_json).collect();
            format!("[{}]", parts.join(","))
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .into_iter()
                .map(|k| {
                    let k_json = serde_json::to_string(k).unwrap_or_else(|_| "\"\"".into());
                    format!("{k_json}:{}", canonicalize_json(&map[k]))
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
    }
}

/// Seal a BRC-169 §7 + BRC-78 peer envelope matching `sealPeerMessage` in `messageEnvelope.ts`.
pub fn seal_peer_message(
    sender: &SecretKeyBytes,
    recipient_identity_key: &str,
    plaintext: &str,
    created_iso: &str,
) -> Result<String, String> {
    let sender_ik = sender.public_key_hex().map_err(|e| e.to_string())?;
    let recipient_ik = normalize_issuer_identity_key(recipient_identity_key)
        .ok_or_else(|| "Invalid recipient identity key".to_string())?;
    let cipher = brc78_encrypt(plaintext.as_bytes(), sender, &recipient_ik)
        .map_err(|e| e.to_string())?;
    let meta = json!({
        "metanetHandles": PEER_ENVELOPE_VERSION,
        "recipient": { "identityKey": recipient_ik },
        "sender": { "identityKey": sender_ik },
        "created": created_iso,
        "payment": Value::Null,
    });
    let preimage = canonicalize_json(&meta);
    let digest = sha256(preimage.as_bytes());
    let sig_der = sign_ecdsa_der(sender, &digest).map_err(|e| e.to_string())?;
    let env = json!({
        "metanetHandles": PEER_ENVELOPE_VERSION,
        "recipient": { "identityKey": recipient_ik },
        "sender": { "identityKey": sender_ik },
        "created": created_iso,
        "payment": Value::Null,
        "content": base64::engine::general_purpose::STANDARD.encode(cipher),
        "signature": encode_hex(&sig_der),
    });
    serde_json::to_string(&env).map_err(|e| e.to_string())
}

/// Decrypt a BRC-78 ciphertext and return `(authenticated_sender_pubkey_hex, plaintext)` (`HC-S20-06`).
///
/// Because BRC-78 derives the symmetric decryption key from `ECDH(recipient_priv, sender_pub)`
/// and authenticates the payload with AES-GCM, a successful decrypt cryptographically binds
/// the plaintext to `sender_pub = ciphertext[4..37]`.
pub fn brc78_decrypt_authenticated(
    ciphertext: &[u8],
    recipient: &SecretKeyBytes,
) -> Result<(String, Vec<u8>), String> {
    if ciphertext.len() < 4 + 33 + 33 + 32 + 48 {
        return Err("BRC-78 ciphertext too short".into());
    }
    if ciphertext[0..4] != [0x42, 0x42, 0x10, 0x33] {
        return Err("BRC-78 version mismatch".into());
    }
    let sender_hex = encode_hex(&ciphertext[4..37]);
    let sender_ik = normalize_issuer_identity_key(&sender_hex)
        .ok_or_else(|| "Invalid BRC-78 sender public key".to_string())?;
    let plaintext = brc78_decrypt(ciphertext, recipient).map_err(|e| e.to_string())?;
    Ok((sender_ik, plaintext))
}

/// Open a BRC-169 §7 + BRC-78 peer envelope matching `openPeerMessage` in `messageEnvelope.ts`.
/// Returns `Ok((plaintext, sealed))`; returns `Err(reason)` when an envelope fails
/// signature, recipient, sender, or decryption verification.
pub fn open_peer_message_detailed(
    recipient: &SecretKeyBytes,
    body: &str,
    expected_sender: Option<&str>,
) -> Result<(String, bool), String> {
    let trimmed = body.trim();
    let parsed = if trimmed.starts_with('{') {
        serde_json::from_str::<Value>(trimmed).ok()
    } else {
        None
    };
    let is_envelope = parsed.as_ref().is_some_and(|v| {
        v.get("metanetHandles").and_then(Value::as_str) == Some(PEER_ENVELOPE_VERSION)
            && v.get("content").and_then(Value::as_str).is_some()
            && v.get("signature").and_then(Value::as_str).is_some()
            && v.get("sender")
                .and_then(|s| s.get("identityKey"))
                .and_then(Value::as_str)
                .is_some()
            && v.get("recipient")
                .and_then(|r| r.get("identityKey"))
                .and_then(Value::as_str)
                .is_some()
    });
    if !is_envelope {
        return Ok((body.to_string(), false));
    }
    let env = parsed.ok_or_else(|| "envelope JSON missing after detection".to_string())?;
    let recipient_ik = env
        .get("recipient")
        .and_then(|r| r.get("identityKey"))
        .and_then(Value::as_str)
        .and_then(normalize_issuer_identity_key)
        .ok_or_else(|| "invalid recipient.identityKey in peer envelope".to_string())?;
    let sender_ik = env
        .get("sender")
        .and_then(|s| s.get("identityKey"))
        .and_then(Value::as_str)
        .and_then(normalize_issuer_identity_key)
        .ok_or_else(|| "invalid sender.identityKey in peer envelope".to_string())?;
    if let Some(exp) = expected_sender {
        let exp_norm = normalize_issuer_identity_key(exp);
        if exp_norm.as_deref() != Some(sender_ik.as_str()) {
            return Err(format!(
                "envelope sender {sender_ik} does not match expected sender {exp}"
            ));
        }
    }
    let self_ik = recipient
        .public_key_hex()
        .map_err(|e| format!("failed to derive recipient pubkey: {e}"))?
        .to_ascii_lowercase();
    if recipient_ik != self_ik {
        return Err(format!(
            "envelope recipient {recipient_ik} does not match active identity {self_ik}"
        ));
    }
    let created = env
        .get("created")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing created timestamp in peer envelope".to_string())?;
    if !env.get("payment").is_some_and(Value::is_null) {
        return Err("peer envelope payment field must be null".to_string());
    }
    let sig_hex = env
        .get("signature")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing signature in peer envelope".to_string())?;
    let sig_der = decode_hex(sig_hex)
        .map_err(|_| "invalid hex signature in peer envelope".to_string())?;
    let sender_pub_bytes = decode_hex(&sender_ik)
        .map_err(|_| "invalid hex sender pubkey in peer envelope".to_string())?;
    let meta = json!({
        "metanetHandles": PEER_ENVELOPE_VERSION,
        "recipient": { "identityKey": recipient_ik },
        "sender": { "identityKey": sender_ik },
        "created": created,
        "payment": Value::Null,
    });
    let digest = sha256(canonicalize_json(&meta).as_bytes());
    if !verify_ecdsa_der(&sender_pub_bytes, &digest, &sig_der).unwrap_or(false) {
        return Err("peer envelope ECDSA metadata signature verification failed".to_string());
    }
    let content_b64 = env
        .get("content")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing content in peer envelope".to_string())?;
    let ct = base64::engine::general_purpose::STANDARD
        .decode(content_b64)
        .map_err(|_| "invalid base64 content in peer envelope".to_string())?;
    let (brc78_sender, pt) = brc78_decrypt_authenticated(&ct, recipient)
        .map_err(|e| format!("BRC-78 decryption failed: {e}"))?;
    // HC-S20-06: Cryptographically bind the BRC-78 ciphertext sender key to the signed envelope sender.
    if brc78_sender != sender_ik {
        return Err(format!(
            "BRC-78 ciphertext sender {brc78_sender} does not match signed envelope sender {sender_ik}"
        ));
    }
    let text = String::from_utf8(pt)
        .map_err(|_| "decrypted peer envelope plaintext is not valid UTF-8".to_string())?;
    Ok((text, true))
}

/// Open a BRC-169 §7 + BRC-78 peer envelope matching `openPeerMessage` in `messageEnvelope.ts`.
/// Returns `Some((plaintext, sealed))`; logs with `log::warn!` and returns `None` if verification fails.
pub fn open_peer_message(
    recipient: &SecretKeyBytes,
    body: &str,
    expected_sender: Option<&str>,
) -> Option<(String, bool)> {
    match open_peer_message_detailed(recipient, body, expected_sender) {
        Ok(opened) => Some(opened),
        Err(reason) => {
            log::warn!("[messagebox] open_peer_message rejected: {reason}");
            None
        }
    }
}

fn card_statement_bytes(v: u64, identity_key: &str, target_key: &str, target_val: Value, issued_at: &str) -> Vec<u8> {
    // Exact field order matching TS `identityCardStatement` (`JSON.stringify({ v, identityKey, presents|bapId, issuedAt })`).
    let target_json = serde_json::to_string(&target_val).unwrap_or_else(|_| "null".into());
    let ik_json = serde_json::to_string(identity_key).unwrap_or_else(|_| "\"\"".into());
    let ts_json = serde_json::to_string(issued_at).unwrap_or_else(|_| "\"\"".into());
    format!("{{{{\"v\":{v},\"identityKey\":{ik_json},\"{target_key}\":{target_json},\"issuedAt\":{ts_json}}}}}").into_bytes()
}

fn verify_card_brc3(version: u64, statement: &[u8], signer_ik: &str, sig_hex: &str) -> bool {
    let Ok(sig_der) = decode_hex(sig_hex) else {
        return false;
    };
    let protocol = if version == 1 {
        PROTOCOL_CARD_V1
    } else {
        PROTOCOL_CARD_V2
    };
    let anyone = KeyDeriver::new(anyone_private_key());
    anyone
        .verify_signature(
            protocol,
            CARD_KEY_ID,
            Counterparty::PublicKeyHex(signer_ik.to_string()),
            false,
            Some(statement),
            None,
            &sig_der,
        )
        .unwrap_or(false)
}

/// Store a verified self-published BRC-248 profile if newer than any stored entry.
fn store_verified_profile(
    services: &AppServices,
    chain: &str,
    verified: &handcash_bitcoin::issuer::VerifiedSelfProfile,
    now: i64,
) -> bool {
    let ik = &verified.identity_key;
    let entry_key = format!("handcash.identityProfiles.v1:{chain}:{ik}");
    let existing_issued = services
        .durable
        .get(&entry_key)
        .and_then(|r| serde_json::from_str::<Value>(&r).ok())
        .and_then(|v| v.get("issuedAt").and_then(Value::as_str).map(ToString::to_string));
    if let Some(ref prev) = existing_issued {
        if !prev.is_empty() && prev.as_str() >= verified.issued_at.as_str() {
            return false;
        }
    }
    let mut rec = serde_json::Map::new();
    rec.insert("certificate".into(), verified.certificate.clone());
    if let Some(ref img) = verified.image {
        rec.insert("image".into(), img.clone());
    }
    let stored = json!({
        "record": Value::Object(rec),
        "name": verified.name,
        "description": verified.description,
        "issuedAt": verified.issued_at,
    });
    let Ok(raw) = serde_json::to_string(&stored) else {
        return false;
    };
    if !services.durable.set(&entry_key, &raw, false) {
        return false;
    }
    let idx_key = format!("handcash.identityProfiles.v1:{chain}");
    let mut idx = services
        .durable
        .get(&idx_key)
        .and_then(|r| serde_json::from_str::<Value>(&r).ok())
        .unwrap_or_else(|| json!({ "version": 1, "entries": [] }));
    if let Some(entries) = idx.get_mut("entries").and_then(Value::as_array_mut) {
        let was_pinned = entries
            .iter()
            .find(|e| e.get("identityKey").and_then(Value::as_str) == Some(ik.as_str()))
            .and_then(|e| e.get("pinned").and_then(Value::as_bool))
            .unwrap_or(false);
        entries.retain(|e| e.get("identityKey").and_then(Value::as_str) != Some(ik.as_str()));
        let mut row = json!({ "identityKey": ik, "storedAt": now });
        if was_pinned {
            row["pinned"] = Value::Bool(true);
        }
        entries.push(row);
        if let Ok(idx_raw) = serde_json::to_string(&idx) {
            let _ = services.durable.set(&idx_key, &idx_raw, false);
        }
    }
    true
}

/// Store a verified BAP issuer package (`{ v: 1, bapId, beefB64 }`).
fn store_verified_bap_package(
    services: &AppServices,
    chain: &str,
    pkg: &Value,
    now: i64,
) -> Option<handcash_bitcoin::issuer::VerifiedBapIdentity> {
    let verified = verify_issuer_identity_package(pkg)?;
    let bap_id = &verified.bap_id;
    let entry_key = format!("handcash.issuerIdentities.v1:{chain}:{bap_id}");
    let raw = serde_json::to_string(pkg).ok()?;
    if services.durable.get(&entry_key).as_deref() != Some(raw.as_str())
        && services.durable.set(&entry_key, &raw, false)
    {
        let idx_key = format!("handcash.issuerIdentities.v1:{chain}");
        let mut idx = services
            .durable
            .get(&idx_key)
            .and_then(|r| serde_json::from_str::<Value>(&r).ok())
            .unwrap_or_else(|| json!({ "version": 1, "entries": [] }));
        if let Some(entries) = idx.get_mut("entries").and_then(Value::as_array_mut) {
            let was_pinned = entries
                .iter()
                .find(|e| e.get("bapId").and_then(Value::as_str) == Some(bap_id.as_str()))
                .and_then(|e| e.get("pinned").and_then(Value::as_bool))
                .unwrap_or(false);
            entries.retain(|e| e.get("bapId").and_then(Value::as_str) != Some(bap_id.as_str()));
            let mut row = json!({ "bapId": bap_id, "storedAt": now });
            if was_pinned {
                row["pinned"] = Value::Bool(true);
            }
            entries.push(row);
            if let Ok(idx_raw) = serde_json::to_string(&idx) {
                let _ = services.durable.set(&idx_key, &idx_raw, false);
            }
        }
    }
    Some(verified)
}

/// Ingest a delivered v1 BAP or v2 BRC-248 `IdentityKeyPackage` (from identity card or payment `meta.identities`).
pub fn ingest_delivered_identity_package(
    services: &AppServices,
    chain: &str,
    pkg: &Value,
    now: i64,
) -> IdentityMergeStats {
    let mut stats = IdentityMergeStats::default();
    match pkg.get("v").and_then(Value::as_u64) {
        Some(1) => {
            if store_verified_bap_package(services, chain, pkg, now).is_some() {
                stats.bap_packages_added += 1;
            }
        }
        Some(2) => {
            let Some(ik) = pkg
                .get("identityKey")
                .and_then(Value::as_str)
                .and_then(normalize_issuer_identity_key)
            else {
                return stats;
            };
            let images = pkg
                .get("images")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if let Some(certs) = pkg.get("certificates").and_then(Value::as_array) {
                let mut best: Option<handcash_bitcoin::issuer::VerifiedSelfProfile> = None;
                for cert in certs.iter().take(8) {
                    if let Some(v) = verify_and_decrypt_profile_certificate(&ik, cert, &images) {
                        if best
                            .as_ref()
                            .is_none_or(|b| v.issued_at > b.issued_at)
                        {
                            best = Some(v);
                        }
                    }
                }
                if let Some(verified) = best {
                    if store_verified_profile(services, chain, &verified, now) {
                        stats.profiles_added += 1;
                    }
                }
            }
            if let Some(bap_obj) = pkg.get("bap").and_then(Value::as_object) {
                if let (Some(bap_id), Some(beef_b64)) = (
                    bap_obj.get("bapId").and_then(Value::as_str),
                    bap_obj.get("beefB64").and_then(Value::as_str),
                ) {
                    let wrapped = json!({ "v": 1, "bapId": bap_id, "beefB64": beef_b64 });
                    if store_verified_bap_package(services, chain, &wrapped, now).is_some() {
                        stats.bap_packages_added += 1;
                    }
                }
            }
        }
        _ => {}
    }
    stats
}

/// Verify and store a v1 or v2 `IdentityCard` (1:1 with `rememberIdentityCard` in `identityCard.ts`).
pub fn ingest_identity_card(
    services: &AppServices,
    chain: &str,
    raw: &Value,
    expected_sender: Option<&str>,
) -> IdentityMergeStats {
    let mut stats = IdentityMergeStats::default();
    let Some(version) = raw.get("v").and_then(Value::as_u64) else {
        return stats;
    };
    if version != 1 && version != 2 {
        return stats;
    }
    let Some(identity_key) = raw
        .get("identityKey")
        .and_then(Value::as_str)
        .and_then(normalize_issuer_identity_key)
    else {
        return stats;
    };
    if let Some(exp) = expected_sender {
        if normalize_issuer_identity_key(exp).as_deref() != Some(identity_key.as_str()) {
            return stats;
        }
    }
    let Some(issued_at) = raw.get("issuedAt").and_then(Value::as_str) else {
        return stats;
    };
    let Some(issued_ms) = parse_iso_utc_ms(issued_at) else {
        return stats;
    };
    let now = now_ms();
    if issued_ms > now + FUTURE_SKEW_MS {
        return stats;
    }
    let Some(id_sig) = raw.get("identitySignature").and_then(Value::as_str) else {
        return stats;
    };

    let cards_key = format!("handcash.identityCards.v1:{chain}");
    let mut cards_doc = services
        .durable
        .get(&cards_key)
        .and_then(|r| serde_json::from_str::<Value>(&r).ok())
        .unwrap_or_else(|| json!({ "version": 1, "links": {} }));
    if let Some(prior_issued) = cards_doc
        .get("links")
        .and_then(|l| l.get(&identity_key))
        .and_then(|r| r.get("issuedAt"))
        .and_then(Value::as_str)
    {
        if let Some(prior_ms) = parse_iso_utc_ms(prior_issued) {
            if issued_ms < prior_ms {
                return stats;
            }
        }
    }

    if version == 2 {
        let presents = raw.get("presents");
        if presents.is_some_and(Value::is_null) {
            let stmt = card_statement_bytes(2, &identity_key, "presents", Value::Null, issued_at);
            if !verify_card_brc3(2, &stmt, &identity_key, id_sig) {
                return stats;
            }
            if let Some(links) = cards_doc.get_mut("links").and_then(Value::as_object_mut) {
                links.insert(
                    identity_key,
                    json!({ "issuedAt": issued_at, "receivedAt": now }),
                );
                if let Ok(s) = serde_json::to_string(&cards_doc) {
                    let _ = services.durable.set(&cards_key, &s, false);
                }
                stats.cards_added += 1;
            }
            return stats;
        }
        let Some(presents_ik) = presents
            .and_then(Value::as_str)
            .and_then(normalize_issuer_identity_key)
        else {
            return stats;
        };
        let stmt = card_statement_bytes(
            2,
            &identity_key,
            "presents",
            Value::String(presents_ik.clone()),
            issued_at,
        );
        if !verify_card_brc3(2, &stmt, &identity_key, id_sig) {
            return stats;
        }
        if presents_ik != identity_key {
            let Some(pres_sig) = raw.get("presentedSignature").and_then(Value::as_str) else {
                return stats;
            };
            if !verify_card_brc3(2, &stmt, &presents_ik, pres_sig) {
                return stats;
            }
        }
        let Some(pkg) = raw.get("package") else {
            return stats;
        };
        if pkg
            .get("identityKey")
            .and_then(Value::as_str)
            .and_then(normalize_issuer_identity_key)
            .as_deref()
            != Some(presents_ik.as_str())
        {
            return stats;
        }
        let pkg_stats = ingest_delivered_identity_package(services, chain, pkg, now);
        stats.profiles_added += pkg_stats.profiles_added;
        stats.bap_packages_added += pkg_stats.bap_packages_added;
        let has_resolved = services.identity_profile_for(chain, &presents_ik).is_some()
            || services
                .linked_bap_identity_for_key(chain, &presents_ik)
                .is_some();
        if !has_resolved {
            return stats;
        }
        if let Some(links) = cards_doc.get_mut("links").and_then(Value::as_object_mut) {
            let changed = links
                .get(&identity_key)
                .and_then(|p| p.get("issuedAt").and_then(Value::as_str))
                != Some(issued_at)
                || links
                    .get(&identity_key)
                    .and_then(|p| p.get("key").and_then(Value::as_str))
                    != Some(presents_ik.as_str());
            links.insert(
                identity_key,
                json!({ "key": presents_ik, "issuedAt": issued_at, "receivedAt": now }),
            );
            if let Ok(s) = serde_json::to_string(&cards_doc) {
                let _ = services.durable.set(&cards_key, &s, false);
            }
            if changed {
                stats.cards_added += 1;
            }
        }
        return stats;
    }

    // Version 1 card (presents a BAP ID countersigned by its active BAP key).
    let bap_val = raw.get("bapId");
    if bap_val.is_some_and(Value::is_null) {
        let stmt = card_statement_bytes(1, &identity_key, "bapId", Value::Null, issued_at);
        if !verify_card_brc3(1, &stmt, &identity_key, id_sig) {
            return stats;
        }
        if let Some(links) = cards_doc.get_mut("links").and_then(Value::as_object_mut) {
            links.insert(
                identity_key,
                json!({ "issuedAt": issued_at, "receivedAt": now }),
            );
            if let Ok(s) = serde_json::to_string(&cards_doc) {
                let _ = services.durable.set(&cards_key, &s, false);
            }
            stats.cards_added += 1;
        }
        return stats;
    }
    let Some(bap_id) = bap_val.and_then(Value::as_str).and_then(normalize_bap_id) else {
        return stats;
    };
    let Some(bap_signer) = raw
        .get("bapSigner")
        .and_then(Value::as_str)
        .and_then(normalize_issuer_identity_key)
    else {
        return stats;
    };
    let Some(bap_sig_b64) = raw.get("bapSignature").and_then(Value::as_str) else {
        return stats;
    };
    let Ok(bap_sig) = base64::engine::general_purpose::STANDARD.decode(bap_sig_b64) else {
        return stats;
    };
    let Ok(bap_signer_bytes) = decode_hex(&bap_signer) else {
        return stats;
    };
    let signer_addr = p2pkh_address_from_pubkey(&bap_signer_bytes, false);
    let stmt = card_statement_bytes(1, &identity_key, "bapId", Value::String(bap_id.clone()), issued_at);
    if !verify_card_brc3(1, &stmt, &identity_key, id_sig)
        || !verify_bsm(&stmt, &bap_sig, &signer_addr)
    {
        return stats;
    }
    let Some(pkg) = raw.get("package") else {
        return stats;
    };
    let Some(verified_bap) = store_verified_bap_package(services, chain, pkg, now) else {
        return stats;
    };
    if verified_bap.bap_id != bap_id
        || verified_bap.revoked
        || verified_bap.active_address != signer_addr
    {
        return stats;
    }
    stats.bap_packages_added += 1;
    if let Some(links) = cards_doc.get_mut("links").and_then(Value::as_object_mut) {
        links.insert(
            identity_key,
            json!({ "bapId": bap_id, "issuedAt": issued_at, "receivedAt": now }),
        );
        if let Ok(s) = serde_json::to_string(&cards_doc) {
            let _ = services.durable.set(&cards_key, &s, false);
        }
        stats.cards_added += 1;
    }
    stats
}

/// Build a signed v2 `IdentityCard` for any locally held vault account so we can answer sibling/friend card requests.
pub fn build_account_identity_card_v2(
    services: &AppServices,
    root: &SecretKeyBytes,
    chain: &str,
    account_index: u32,
) -> Option<Value> {
    let ik = root.public_key_hex().ok()?;
    let ik_lower = ik.to_ascii_lowercase();
    let prof_key = format!("handcash.identityProfiles.v1:{chain}:{ik_lower}");
    let prof_stored = services
        .durable
        .get(&prof_key)
        .and_then(|r| serde_json::from_str::<Value>(&r).ok());
    let pub_store = [
        format!("handcash.publicIdentities.v1:wallet:{chain}:{account_index}:{ik}"),
        format!("handcash.publicIdentities.v1:wallet:{chain}:{account_index}:{ik_lower}"),
    ]
    .iter()
    .find_map(|k| services.durable.get(k))
    .and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
    let bap_pkg = pub_store
        .as_ref()
        .and_then(|v| v.get("identities").and_then(Value::as_array))
        .and_then(|rows| {
            rows.iter().find_map(|row| {
                let row_ik = row.get("identityKey").and_then(Value::as_str)?;
                if !row_ik.trim().eq_ignore_ascii_case(&ik_lower) {
                    return None;
                }
                let bap_id = row.get("published").and_then(Value::as_str)?;
                let entry_key = format!("handcash.issuerIdentities.v1:{chain}:{bap_id}");
                services
                    .durable
                    .get(&entry_key)
                    .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            })
        });
    if prof_stored.is_none() && bap_pkg.is_none() {
        return None;
    }
    let mut pkg = serde_json::Map::new();
    pkg.insert("v".into(), Value::from(2));
    pkg.insert("identityKey".into(), Value::String(ik_lower.clone()));
    let mut issued_at = iso_utc_from_ms(now_ms());
    if let Some(ref ps) = prof_stored {
        if let Some(ts) = ps.get("issuedAt").and_then(Value::as_str) {
            if parse_iso_utc_ms(ts).is_some() {
                issued_at = ts.to_string();
            }
        }
        if let Some(rec) = ps.get("record") {
            if let Some(cert) = rec.get("certificate") {
                // Only attach certificates that pass real BRC-52 verification
                let imgs: Vec<Value> = rec.get("image").cloned().into_iter().collect();
                if verify_and_decrypt_profile_certificate(&ik_lower, cert, &imgs).is_some() {
                    pkg.insert("certificates".into(), Value::Array(vec![cert.clone()]));
                    if !imgs.is_empty() {
                        pkg.insert("images".into(), Value::Array(imgs));
                    }
                }
            }
        }
    }
    if let Some(ref bp) = bap_pkg {
        if let (Some(bap_id), Some(beef_b64)) = (
            bp.get("bapId").and_then(Value::as_str),
            bp.get("beefB64").and_then(Value::as_str),
        ) {
            pkg.insert(
                "bap".into(),
                json!({ "bapId": bap_id, "beefB64": beef_b64 }),
            );
        }
    }
    if !pkg.contains_key("certificates") && !pkg.contains_key("bap") {
        return None;
    }
    let stmt = card_statement_bytes(
        2,
        &ik_lower,
        "presents",
        Value::String(ik_lower.clone()),
        &issued_at,
    );
    let kd = KeyDeriver::new(root.clone());
    let sig_der = kd
        .create_signature(
            PROTOCOL_CARD_V2,
            CARD_KEY_ID,
            Counterparty::Anyone,
            Some(&stmt),
            None,
        )
        .ok()?;
    let mut card = json!({
        "v": 2,
        "identityKey": ik_lower,
        "presents": ik_lower,
        "issuedAt": issued_at,
        "identitySignature": encode_hex(&sig_der),
        "package": Value::Object(pkg.clone()),
    });
    if format!("{IDENTITY_CARD_PREFIX}{card}").len() > MAX_CARD_WIRE_CHARS {
        pkg.remove("bap");
        if !pkg.contains_key("certificates") {
            return None;
        }
        card["package"] = Value::Object(pkg);
    }
    Some(card)
}

/// Build a signed v2 `IdentityCard` for the active account so we can answer sibling/friend card requests.
pub fn build_own_identity_card_v2(
    services: &AppServices,
    root: &SecretKeyBytes,
    summary: &SessionSummary,
) -> Option<Value> {
    build_account_identity_card_v2(services, root, &summary.chain, summary.account_index)
}

use crate::dev_keys::BRC104_AUTH_VERSION;
const BRC104_INTERIM_RECHECK_MS: i64 = 30 * 60 * 1000;

#[derive(Clone, Debug)]
pub struct Brc104PeerSession {
    pub peer_identity_key: String,
    pub peer_nonce: String,
}

#[derive(Clone, Debug)]
enum MessageboxAuthMode {
    Brc104(Brc104PeerSession),
    Interim { checked_at_ms: i64 },
}

fn insert_peer_mode(cache_key: String, mode: MessageboxAuthMode, overwrite_brc104: bool) {
    if let Ok(mut g) = peer_modes().lock() {
        if !overwrite_brc104 && matches!(g.get(&cache_key), Some(MessageboxAuthMode::Brc104(_))) {
            return;
        }
        if g.len() >= MESSAGEBOX_PEER_MODES_MAX && !g.contains_key(&cache_key) {
            let evict_key = g
                .iter()
                .filter_map(|(k, v)| match v {
                    MessageboxAuthMode::Interim { checked_at_ms } => Some((k.clone(), *checked_at_ms)),
                    MessageboxAuthMode::Brc104(_) => None,
                })
                .min_by_key(|(_, ts)| *ts)
                .map(|(k, _)| k)
                .or_else(|| g.keys().next().cloned());
            if let Some(k) = evict_key {
                g.remove(&k);
            }
        }
        g.insert(cache_key, mode);
    }
}

static MESSAGEBOX_PEER_MODES: OnceLock<Mutex<HashMap<String, MessageboxAuthMode>>> =
    OnceLock::new();

fn peer_modes() -> &'static Mutex<HashMap<String, MessageboxAuthMode>> {
    MESSAGEBOX_PEER_MODES.get_or_init(Default::default)
}

#[cfg(test)]
pub fn reset_messagebox_peer_auth_for_test() {
    if let Ok(mut g) = peer_modes().lock() {
        g.clear();
    }
}

fn write_brc104_varint(out: &mut Vec<u8>, value: i64) {
    if value < 0 {
        out.push(0xff);
        out.extend_from_slice(&(value as u64).to_le_bytes());
        return;
    }
    let v = value as u64;
    if v < 0xfd {
        out.push(v as u8);
    } else if v <= 0xffff {
        out.push(0xfd);
        out.extend_from_slice(&(v as u16).to_le_bytes());
    } else if v <= 0xffff_ffff {
        out.push(0xfe);
        out.extend_from_slice(&(v as u32).to_le_bytes());
    } else {
        out.push(0xff);
        out.extend_from_slice(&v.to_le_bytes());
    }
}

fn write_brc104_optional_text(out: &mut Vec<u8>, s: &str) {
    if s.is_empty() {
        write_brc104_varint(out, -1);
    } else {
        write_brc104_varint(out, s.len() as i64);
        out.extend_from_slice(s.as_bytes());
    }
}

pub fn serialize_brc104_request(
    request_id: &[u8; 32],
    method: &str,
    pathname: &str,
    search: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(64 + body.len());
    out.extend_from_slice(request_id);
    write_brc104_varint(&mut out, method.len() as i64);
    out.extend_from_slice(method.as_bytes());
    write_brc104_optional_text(&mut out, pathname);
    write_brc104_optional_text(&mut out, search);
    let mut sorted: Vec<(String, &str)> = headers
        .iter()
        .map(|(k, v)| (k.to_ascii_lowercase(), *v))
        .collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    write_brc104_varint(&mut out, sorted.len() as i64);
    for (k, v) in sorted {
        write_brc104_varint(&mut out, k.len() as i64);
        out.extend_from_slice(k.as_bytes());
        write_brc104_varint(&mut out, v.len() as i64);
        out.extend_from_slice(v.as_bytes());
    }
    if body.is_empty() {
        write_brc104_varint(&mut out, -1);
    } else {
        write_brc104_varint(&mut out, body.len() as i64);
        out.extend_from_slice(body);
    }
    out
}

pub fn serialize_brc104_response(
    request_id: &[u8; 32],
    status_code: u16,
    headers: &[(String, String)],
    body: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(64 + body.len());
    out.extend_from_slice(request_id);
    write_brc104_varint(&mut out, status_code as i64);
    let mut sorted: Vec<(String, String)> = headers
        .iter()
        .filter_map(|(k, v)| {
            let kl = k.to_ascii_lowercase();
            if kl.starts_with("x-bsv-") && !kl.starts_with("x-bsv-auth") {
                Some((kl, v.clone()))
            } else {
                None
            }
        })
        .collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    write_brc104_varint(&mut out, sorted.len() as i64);
    for (k, v) in sorted {
        write_brc104_varint(&mut out, k.len() as i64);
        out.extend_from_slice(k.as_bytes());
        write_brc104_varint(&mut out, v.len() as i64);
        out.extend_from_slice(v.as_bytes());
    }
    if body.is_empty() {
        write_brc104_varint(&mut out, -1);
    } else {
        write_brc104_varint(&mut out, body.len() as i64);
        out.extend_from_slice(body);
    }
    out
}

/// Verify a BRC-103 `initialResponse` from a messagebox server (`HC-S20-01`).
///
/// Enforces version, `yourNonce == client_nonce`, valid compressed `identityKey`,
/// zero requested certificates, and cryptographic BRC-103 ECDSA signature verification
/// over `base64_decode(client_nonce) || base64_decode(server_nonce)`.
pub fn verify_brc103_initial_response(
    root: &SecretKeyBytes,
    client_nonce_b64: &str,
    init_resp: &Value,
) -> Result<Brc104PeerSession, String> {
    if init_resp.get("version").and_then(Value::as_str) != Some(BRC104_AUTH_VERSION) {
        return Err("BRC-103 server response version mismatch".into());
    }
    if init_resp.get("messageType").and_then(Value::as_str) != Some("initialResponse") {
        return Err("BRC-103 server response is not initialResponse".into());
    }
    // Refuse any server asking for identity certificates during messagebox auth.
    if let Some(req_certs) = init_resp.get("requestedCertificates").and_then(Value::as_object) {
        let has_certifiers = req_certs
            .get("certifiers")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());
        let has_types = req_certs
            .get("types")
            .and_then(Value::as_object)
            .is_some_and(|m| !m.is_empty());
        if has_certifiers || has_types {
            return Err("BRC-103 server requested certificates, which messagebox sessions never reveal".into());
        }
    }
    let peer_ik = init_resp
        .get("identityKey")
        .and_then(Value::as_str)
        .and_then(normalize_issuer_identity_key)
        .ok_or_else(|| "BRC-103 server response missing valid identityKey".to_string())?;
    let server_nonce = init_resp
        .get("initialNonce")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "BRC-103 server response missing initialNonce".to_string())?;
    let your_nonce = init_resp
        .get("yourNonce")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if your_nonce != client_nonce_b64 {
        return Err("BRC-103 server yourNonce mismatch".into());
    }
    let sig_hex = init_resp
        .get("signature")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "BRC-103 server response missing signature".to_string())?;
    let sig_der = decode_hex(sig_hex)
        .map_err(|_| "BRC-103 server response signature is not valid hex".to_string())?;
    let client_nonce_bytes = base64::engine::general_purpose::STANDARD
        .decode(client_nonce_b64)
        .map_err(|_| "Invalid client initialNonce base64".to_string())?;
    let server_nonce_bytes = base64::engine::general_purpose::STANDARD
        .decode(server_nonce)
        .map_err(|_| "Invalid server initialNonce base64".to_string())?;
    let mut preimage = Vec::with_capacity(client_nonce_bytes.len() + server_nonce_bytes.len());
    preimage.extend_from_slice(&client_nonce_bytes);
    preimage.extend_from_slice(&server_nonce_bytes);
    let deriver = KeyDeriver::new(root.clone());
    let key_id = format!("{client_nonce_b64} {server_nonce}");
    let sig_ok = deriver
        .verify_signature(
            (2, "auth message signature"),
            &key_id,
            Counterparty::PublicKeyHex(peer_ik.clone()),
            false,
            Some(&preimage),
            None,
            &sig_der,
        )
        .unwrap_or(false);
    if !sig_ok {
        return Err("BRC-103 server handshake signature verification failed".into());
    }
    Ok(Brc104PeerSession {
        peer_identity_key: peer_ik,
        peer_nonce: server_nonce.to_string(),
    })
}

/// Verify a BRC-104 authenticated HTTP response against `session`, `request_nonce`, and `request_id` (`HC-S20-01`).
pub fn verify_brc104_response_headers(
    root: &SecretKeyBytes,
    session: &Brc104PeerSession,
    request_nonce: &str,
    request_id: &[u8; 32],
    status_code: u16,
    headers: &[(String, String)],
    body: &[u8],
) -> Result<(), String> {
    let find_hdr = |name: &str| -> Option<&str> {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.trim())
    };
    let resp_ik = find_hdr("x-bsv-auth-identity-key")
        .and_then(normalize_issuer_identity_key)
        .ok_or_else(|| "BRC-104 response missing valid x-bsv-auth-identity-key".to_string())?;
    if resp_ik != session.peer_identity_key {
        return Err("BRC-104 response identity key does not match authenticated server".into());
    }
    let resp_your_nonce = find_hdr("x-bsv-auth-your-nonce").unwrap_or_default();
    if resp_your_nonce != request_nonce {
        return Err("BRC-104 response your-nonce mismatch".into());
    }
    let expected_req_id = base64::engine::general_purpose::STANDARD.encode(request_id);
    let resp_req_id = find_hdr("x-bsv-auth-request-id").unwrap_or_default();
    if resp_req_id != expected_req_id {
        return Err("BRC-104 response request-id mismatch".into());
    }
    let resp_nonce = find_hdr("x-bsv-auth-nonce")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "BRC-104 response missing x-bsv-auth-nonce".to_string())?;
    let sig_hex = find_hdr("x-bsv-auth-signature")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "BRC-104 response missing x-bsv-auth-signature".to_string())?;
    let sig_der = decode_hex(sig_hex)
        .map_err(|_| "BRC-104 response signature is not valid hex".to_string())?;
    let payload = serialize_brc104_response(request_id, status_code, headers, body);
    let deriver = KeyDeriver::new(root.clone());
    let key_id = format!("{request_nonce} {resp_nonce}");
    let sig_ok = deriver
        .verify_signature(
            (2, "auth message signature"),
            &key_id,
            Counterparty::PublicKeyHex(session.peer_identity_key.clone()),
            false,
            Some(&payload),
            None,
            &sig_der,
        )
        .unwrap_or(false);
    if !sig_ok {
        return Err("BRC-104 response signature verification failed".into());
    }
    Ok(())
}

async fn resolve_messagebox_auth_mode(
    client: &reqwest::Client,
    origin: &str,
    root: &SecretKeyBytes,
) -> Result<MessageboxAuthMode, String> {
    if messagebox_host_allows_authrite(origin) {
        return Ok(MessageboxAuthMode::Interim {
            checked_at_ms: now_ms(),
        });
    }
    let own_ik = root
        .public_key_hex()
        .map_err(|e| e.to_string())?
        .to_ascii_lowercase();
    let cache_key = format!("{origin}|{own_ik}");
    if let Ok(g) = peer_modes().lock() {
        if let Some(mode) = g.get(&cache_key) {
            match mode {
                MessageboxAuthMode::Brc104(_) => return Ok(mode.clone()),
                MessageboxAuthMode::Interim { checked_at_ms }
                    if now_ms().saturating_sub(*checked_at_ms) < BRC104_INTERIM_RECHECK_MS =>
                {
                    return Ok(mode.clone());
                }
                _ => {}
            }
        }
    }

    let nonce_key = SecretKeyBytes::random();
    let client_nonce = base64::engine::general_purpose::STANDARD.encode(nonce_key.as_bytes());
    let auth_url = format!("{}/.well-known/auth", origin.trim_end_matches('/'));
    let init_req = json!({
        "version": BRC104_AUTH_VERSION,
        "messageType": "initialRequest",
        "identityKey": own_ik,
        "initialNonce": client_nonce,
        "requestedCertificates": { "certifiers": [], "types": {} },
    });
    let resp = match client
        .post(&auth_url)
        .header("content-type", "application/json")
        .header("accept", "application/json")
        .json(&init_req)
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => {
            let mode = MessageboxAuthMode::Interim {
                checked_at_ms: now_ms(),
            };
            insert_peer_mode(cache_key, mode.clone(), false);
            return Ok(mode);
        }
    };
    let has_auth_hdr = resp
        .headers()
        .keys()
        .any(|k| k.as_str().to_ascii_lowercase().starts_with("x-bsv-auth"));
    let status_ok = resp.status().is_success();
    let parsed_json = resp.json::<Value>().await.ok();
    let claims_brc104 = has_auth_hdr
        || parsed_json
            .as_ref()
            .and_then(|v| v.get("messageType").and_then(Value::as_str))
            == Some("initialResponse");
    if !claims_brc104 {
        let mode = MessageboxAuthMode::Interim {
            checked_at_ms: now_ms(),
        };
        insert_peer_mode(cache_key, mode.clone(), false);
        return Ok(mode);
    }
    if !status_ok {
        return Err("BRC-104 handshake returned error status".into());
    }
    let Some(init_resp) = parsed_json else {
        return Err("BRC-104 handshake returned non-JSON body".into());
    };
    // Fail closed: a box that claims BRC-104 and fails verification is refused, never downgraded.
    let session = verify_brc103_initial_response(root, &client_nonce, &init_resp)?;
    let mode = MessageboxAuthMode::Brc104(session);
    insert_peer_mode(cache_key, mode.clone(), true);
    Ok(mode)
}

/// Send an authenticated BRC-33 POST request using BRC-103/104 when supported (failing closed
/// on spoofed server responses) or interim `X-BRC33-*` proof for non-BRC-104 boxes.
pub(crate) async fn post_messagebox_authenticated(
    client: &reqwest::Client,
    base_url: &str,
    method: &str,
    message_box: &str,
    root: &SecretKeyBytes,
    body_bytes: Vec<u8>,
) -> Result<(u16, Vec<u8>), String> {
    let parsed_base = handcash_shell::bridge_protocol::parse_strict_https_or_loopback_url(base_url)
        .ok_or_else(|| "Rejected insecure or malformed messagebox base URL".to_string())?;
    let origin = parsed_base.origin().ascii_serialization();
    let url = format!("{}/{method}", base_url.trim_end_matches('/'));
    let parsed_url = handcash_shell::bridge_protocol::parse_strict_https_or_loopback_url(&url)
        .ok_or_else(|| "Rejected insecure or malformed messagebox endpoint URL".to_string())?;

    match resolve_messagebox_auth_mode(client, &origin, root).await? {
        MessageboxAuthMode::Brc104(session) => {
            let own_ik = root
                .public_key_hex()
                .map_err(|e| e.to_string())?
                .to_ascii_lowercase();
            let req_id_key = SecretKeyBytes::random();
            let mut request_id = [0u8; 32];
            request_id.copy_from_slice(req_id_key.as_bytes());
            let req_nonce_key = SecretKeyBytes::random();
            let request_nonce =
                base64::engine::general_purpose::STANDARD.encode(req_nonce_key.as_bytes());
            let request_id_b64 = base64::engine::general_purpose::STANDARD.encode(request_id);
            let pathname = parsed_url.path();
            let search = parsed_url
                .query()
                .map(|q| format!("?{q}"))
                .unwrap_or_default();
            let payload = serialize_brc104_request(
                &request_id,
                "POST",
                pathname,
                &search,
                &[("content-type", "application/json")],
                &body_bytes,
            );
            let deriver = KeyDeriver::new(root.clone());
            let sig_der = deriver
                .create_signature(
                    (2, "auth message signature"),
                    &format!("{request_nonce} {}", session.peer_nonce),
                    Counterparty::PublicKeyHex(session.peer_identity_key.clone()),
                    Some(&payload),
                    None,
                )
                .map_err(|e| format!("BRC-104 request signing failed: {e}"))?;
            let resp = client
                .post(&url)
                .header("content-type", "application/json")
                .header("x-bsv-auth-version", BRC104_AUTH_VERSION)
                .header("x-bsv-auth-identity-key", &own_ik)
                .header("x-bsv-auth-nonce", &request_nonce)
                .header("x-bsv-auth-your-nonce", &session.peer_nonce)
                .header("x-bsv-auth-signature", encode_hex(&sig_der))
                .header("x-bsv-auth-request-id", &request_id_b64)
                .body(body_bytes)
                .send()
                .await
                .map_err(|e| format!("BRC-104 request failed: {e}"))?;
            let status = resp.status().as_u16();
            let resp_headers: Vec<(String, String)> = resp
                .headers()
                .iter()
                .filter_map(|(k, v)| Some((k.as_str().to_string(), v.to_str().ok()?.to_string())))
                .collect();
            let resp_body = resp
                .bytes()
                .await
                .map_err(|e| format!("BRC-104 response body failed: {e}"))?
                .to_vec();
            verify_brc104_response_headers(
                root,
                &session,
                &request_nonce,
                &request_id,
                status,
                &resp_headers,
                &resp_body,
            )?;
            Ok((status, resp_body))
        }
        MessageboxAuthMode::Interim { .. } => {
            let ts = now_ms();
            let headers = build_messagebox_auth_headers(root, method, message_box, ts)?;
            let allow_authrite = messagebox_host_allows_authrite(base_url);
            let mut req = client
                .post(&url)
                .header("content-type", "application/json")
                .header("accept", "application/json");
            for (k, v) in headers {
                if k.starts_with("X-BRC103-") && !allow_authrite {
                    continue;
                }
                req = req.header(k, v);
            }
            if allow_authrite {
                let id_headers = crate::native_services::signed_identity_request_headers(
                    root,
                    "messagebox",
                    "POST",
                    &url,
                    "application/json",
                    &body_bytes,
                    ts,
                    "",
                    "",
                    "",
                )?;
                for (k, v) in id_headers {
                    req = req.header(k, v);
                }
            }
            let resp = req
                .body(body_bytes)
                .send()
                .await
                .map_err(|e| format!("Messagebox request failed: {e}"))?;
            let status = resp.status().as_u16();
            let resp_body = resp.bytes().await.unwrap_or_default().to_vec();
            Ok((status, resp_body))
        }
    }
}

pub(crate) async fn list_messages(
    client: &reqwest::Client,
    base_url: &str,
    root: &SecretKeyBytes,
    message_box: &str,
) -> Option<Vec<Value>> {
    let body_bytes = match serde_json::to_vec(&json!({ "messageBox": message_box })) {
        Ok(b) => b,
        Err(e) => {
            log::warn!("[messagebox] listMessages serialize failed (box={message_box}): {e}");
            return None;
        }
    };
    let (status, resp_body) = match post_messagebox_authenticated(
        client,
        base_url,
        "listMessages",
        message_box,
        root,
        body_bytes,
    )
    .await
    {
        Ok(res) => res,
        Err(e) => {
            log::warn!("[messagebox] listMessages request failed (box={message_box}, base={base_url}): {e}");
            return None;
        }
    };
    if !(200..300).contains(&status) {
        log::warn!("[messagebox] listMessages HTTP {status} (box={message_box}, base={base_url})");
        return None;
    }
    let val = match serde_json::from_slice::<Value>(&resp_body) {
        Ok(v) => v,
        Err(e) => {
            log::warn!("[messagebox] listMessages invalid JSON (box={message_box}, bytes={}): {e}", resp_body.len());
            return None;
        }
    };
    let Some(msgs) = val.get("messages").and_then(Value::as_array).cloned() else {
        log::warn!("[messagebox] listMessages response missing messages array (box={message_box})");
        return None;
    };
    if message_box == BNT_BOX || message_box == IPT_BOX {
        log::info!("[messagebox] listMessages box={message_box} returned {} message(s)", msgs.len());
    }
    Some(msgs)
}

fn send_message_request(
    root: &SecretKeyBytes,
    recipient: &str,
    message_box: &str,
    body: &str,
    payment: Option<&StoredPeerBrc29Notice>,
) -> Option<Vec<u8>> {
    let recipient = recipient.trim().to_ascii_lowercase();
    let mut message = json!({
        "recipient": recipient,
        "messageBox": message_box,
        "body": body,
    });
    if let Some(notice) = payment {
        // Both channels cover one output. Keep their IDs distinct, but reuse
        // each ID when re-sealing, resending, or dropping inline BEEF on 413.
        let txid = notice.txid.trim().to_ascii_lowercase();
        if txid.len() != 64 || !txid.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let key = serde_json::to_vec(&(
            "peerpay-notice-v1",
            root.public_key_hex().ok()?,
            recipient,
            txid,
            notice.output_index,
            message_box,
        ))
        .ok()?;
        message["messageId"] = json!(encode_hex(&sha256(&key)));
    }
    serde_json::to_vec(&json!({ "message": message })).ok()
}

pub(crate) async fn send_message_status(
    client: &reqwest::Client,
    base_url: &str,
    root: &SecretKeyBytes,
    recipient: &str,
    message_box: &str,
    body: &str,
) -> Option<u16> {
    send_message_status_inner(client, base_url, root, recipient, message_box, body, None).await
}

async fn send_message_status_inner(
    client: &reqwest::Client,
    base_url: &str,
    root: &SecretKeyBytes,
    recipient: &str,
    message_box: &str,
    body: &str,
    payment: Option<&StoredPeerBrc29Notice>,
) -> Option<u16> {
    let body_bytes = match send_message_request(root, recipient, message_box, body, payment) {
        Some(b) => b,
        None => {
            log::warn!(
                "[messagebox] sendMessage serialize failed (box={message_box}, body_bytes={})",
                body.len()
            );
            return None;
        }
    };
    let req_len = body_bytes.len();
    let (status, resp_body) = match post_messagebox_authenticated(
        client,
        base_url,
        "sendMessage",
        message_box,
        root,
        body_bytes,
    )
    .await
    {
        Ok(res) => res,
        Err(e) => {
            log::warn!(
                "[messagebox] sendMessage transport/auth failed (box={message_box}, req_bytes={req_len}): {e}"
            );
            return None;
        }
    };
    if !(200..300).contains(&status) {
        let preview = String::from_utf8_lossy(&resp_body);
        let preview: String = preview.chars().take(300).collect();
        log::warn!(
            "[messagebox] sendMessage rejected (HTTP {status}, box={message_box}, req_bytes={req_len}): {preview}"
        );
    }
    Some(status)
}

pub(crate) async fn send_message(
    client: &reqwest::Client,
    base_url: &str,
    root: &SecretKeyBytes,
    recipient: &str,
    message_box: &str,
    body: &str,
) -> bool {
    send_message_status(client, base_url, root, recipient, message_box, body)
        .await
        .is_some_and(|code| (200..300).contains(&code))
}

pub(crate) async fn acknowledge_messages(
    client: &reqwest::Client,
    base_url: &str,
    root: &SecretKeyBytes,
    message_box: &str,
    message_ids: &[String],
) {
    if message_ids.is_empty() {
        return;
    }
    let Ok(body_bytes) = serde_json::to_vec(&json!({
        "messageBox": message_box,
        "messageIds": message_ids,
    })) else {
        return;
    };
    let _ = post_messagebox_authenticated(
        client,
        base_url,
        "acknowledgeMessage",
        message_box,
        root,
        body_bytes,
    )
    .await;
}

pub(crate) fn listed_sender(msg: &Value) -> Option<String> {
    msg.get("sender")
        .or_else(|| msg.get("senderIdentityKey"))
        .and_then(Value::as_str)
        .and_then(normalize_issuer_identity_key)
}

/// Poll `inbox` of one locally held account for identity cards, card requests,
/// and passive `meta.identities` inside payment messages. Never ACKs non-card messages.
fn should_send_card_request(services: &AppServices, sender_ik: &str, peer_ik: &str, manual: bool, now: i64) -> bool {
    let cooldown = if manual {
        MANUAL_CARD_REQUEST_COOLDOWN_MS
    } else {
        CARD_REQUEST_COOLDOWN_MS
    };
    let key = format!("{sender_ik}:{peer_ik}");
    let map = LAST_CARD_REQUESTED.get_or_init(|| Mutex::new(HashMap::new()));
    let mut g = map.lock().unwrap_or_else(|e| e.into_inner());
    let mut persisted: HashMap<String, i64> = services
        .durable
        .get(CARD_REQUEST_CACHE_KEY)
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    let prev = g
        .get(&key)
        .copied()
        .unwrap_or(0)
        .max(persisted.get(&key).copied().unwrap_or(0));
    if prev > 0 && now.saturating_sub(prev) < cooldown {
        g.insert(key, prev);
        return false;
    }
    g.insert(key.clone(), now);
    if g.len() > LAST_CARD_REQUESTED_MAX {
        if let Some(oldest) = g.iter().min_by_key(|(_, ts)| **ts).map(|(k, _)| k.clone()) {
            g.remove(&oldest);
        }
    }
    persisted.insert(key, now);
    if persisted.len() > 256 {
        let mut items: Vec<(String, i64)> = persisted.into_iter().collect();
        items.sort_by(|a, b| b.1.cmp(&a.1));
        items.truncate(256);
        persisted = items.into_iter().collect();
    }
    if let Ok(json_str) = serde_json::to_string(&persisted) {
        let _ = services.durable.set(CARD_REQUEST_CACHE_KEY, &json_str, false);
    }
    true
}

async fn poll_account_inbox_cards(
    services: &AppServices,
    client: &reqwest::Client,
    base_url: &str,
    account_root: &SecretKeyBytes,
    chain: &str,
    account_index: u32,
    known_peers: &HashSet<String>,
) -> IdentityMergeStats {
    let mut stats = IdentityMergeStats::default();
    let mut replied_peers: HashSet<String> = HashSet::new();
    for _page in 0..MAX_INBOX_DRAIN_PAGES {
        let Some(messages) = list_messages(client, base_url, account_root, "inbox").await else {
            break;
        };
        if messages.is_empty() {
            break;
        }
        let mut ack_ids: Vec<String> = Vec::new();
        for m in messages {
            let msg_id = m
                .get("messageId")
                .and_then(|v| v.as_str().map(ToString::to_string).or_else(|| v.as_i64().map(|n| n.to_string())));
            let Some(body) = m.get("body").and_then(Value::as_str) else {
                continue;
            };
            let sender = listed_sender(&m);
            let Some((inner, _sealed)) = open_peer_message(account_root, body, sender.as_deref()) else {
                continue;
            };
            if inner == IDENTITY_CARD_REQUEST {
                if let Some(ref peer_ik) = sender {
                    if known_peers.contains(peer_ik) && replied_peers.insert(peer_ik.clone()) {
                        if let Some(card) =
                            build_account_identity_card_v2(services, account_root, chain, account_index)
                        {
                            let wire = format!("{IDENTITY_CARD_PREFIX}{card}");
                            if let Ok(sealed) = seal_peer_message(
                                account_root,
                                peer_ik,
                                &wire,
                                &iso_utc_from_ms(now_ms()),
                            ) {
                                let _ = send_message(client, base_url, account_root, peer_ik, "inbox", &sealed).await;
                            }
                        }
                    }
                }
                if let Some(id) = msg_id {
                    ack_ids.push(id);
                }
                continue;
            }
            if let Some(card_json) = inner.strip_prefix(IDENTITY_CARD_PREFIX) {
                if inner.len() <= MAX_CARD_WIRE_CHARS {
                    if let Ok(card_val) = serde_json::from_str::<Value>(card_json) {
                        let merged =
                            ingest_identity_card(services, chain, &card_val, sender.as_deref());
                        stats.profiles_added += merged.profiles_added;
                        stats.bap_packages_added += merged.bap_packages_added;
                        stats.cards_added += merged.cards_added;
                    }
                }
                if let Some(id) = msg_id {
                    ack_ids.push(id);
                }
                continue;
            }
            // Passively extract `meta.identities` from `handcash-message:` without ACKing the message.
            if let Some(payload_json) = inner.strip_prefix("handcash-message:") {
                if let Ok(payload) = serde_json::from_str::<Value>(payload_json) {
                    if let Some(ids) = payload.get("identities").and_then(Value::as_array) {
                        let now = now_ms();
                        for entry in ids {
                            let merged = ingest_delivered_identity_package(services, chain, entry, now);
                            stats.profiles_added += merged.profiles_added;
                            stats.bap_packages_added += merged.bap_packages_added;
                        }
                    }
                }
            }
        }
        if ack_ids.is_empty() {
            break;
        }
        acknowledge_messages(client, base_url, account_root, "inbox", &ack_ids).await;
    }
    stats
}

/// Sync identity profiles, BAP packages, and card links across connected same-vault devices
/// over BRC-33 messagebox (`inbox` identity cards + vault-level own-box `vault-identities`).
pub async fn sync_messagebox_identities(
    services: &Arc<AppServices>,
    manual: bool,
) -> Result<IdentityMergeStats, String> {
    if services.is_network_disabled() {
        return Err("Network access is disabled.".into());
    }
    let accounts = services.list_vault_accounts();
    let (held_accounts, vault_root, summary) = {
        let guard = services.session.lock().map_err(|e| e.to_string())?;
        let Some(ref active) = *guard else {
            return Err("Unlock HandCash first.".into());
        };
        let vault_root = active.vault.master.account_private_key(0).ok();
        let mut held: Vec<(u32, String, SecretKeyBytes)> = Vec::new();
        let mut seen = HashSet::new();
        let active_held_here = accounts
            .iter()
            .find(|a| a.index == active.summary.account_index)
            .map(|a| a.held_here)
            .unwrap_or(true);
        if active_held_here {
            let k = active.deriver.root_key().clone();
            if let Ok(ik) = k.public_key_hex() {
                let ik_l = ik.to_ascii_lowercase();
                if seen.insert(ik_l.clone()) {
                    held.push((active.summary.account_index, ik_l, k));
                }
            }
        }
        // Include every other locally held vault account — never open, sign or ACK accounts held elsewhere.
        for acc in &accounts {
            if !acc.held_here {
                continue;
            }
            if let Ok(k) = active.vault.master.account_private_key(acc.index) {
                if let Ok(ik) = k.public_key_hex() {
                    let ik_l = ik.to_ascii_lowercase();
                    if seen.insert(ik_l.clone()) {
                        held.push((acc.index, ik_l, k));
                    }
                }
            }
        }
        (held, vault_root, active.summary.clone())
    };

    let mut known_peers: HashSet<String> = HashSet::new();
    let mut request_targets: Vec<String> = Vec::new();
    for acc in &accounts {
        if let Some(ik) = normalize_issuer_identity_key(&acc.identity_key) {
            known_peers.insert(ik.clone());
            // Ask sibling accounts (especially those held on other devices) for their identity card.
            if !acc.held_here
                || services
                    .account_profile_for(&summary.chain, acc.index, &ik)
                    .is_none()
            {
                request_targets.push(ik);
            }
        }
    }
    for fr in services.list_all_vault_friends(&summary.chain, &accounts) {
        if let Some(ik) = normalize_issuer_identity_key(&fr.identity_key) {
            known_peers.insert(ik.clone());
            if services.identity_profile_for(&summary.chain, &ik).is_none()
                && services.peer_identity_for(&summary.chain, &ik).is_none()
            {
                request_targets.push(ik);
            }
        }
    }
    request_targets.sort();
    request_targets.dedup();

    let base_url = default_messagebox_base(services);
    let client = crate::native_services::shared_http_client()?;

    let mut totals = IdentityMergeStats::default();

    // 1. Poll `inbox` for every locally held vault account (never accounts held elsewhere).
    for (acc_idx, _acc_ik, acc_root) in &held_accounts {
        let first = poll_account_inbox_cards(
            services,
            client,
            &base_url,
            acc_root,
            &summary.chain,
            *acc_idx,
            &known_peers,
        )
        .await;
        totals.profiles_added += first.profiles_added;
        totals.bap_packages_added += first.bap_packages_added;
        totals.cards_added += first.cards_added;
    }

    // Send identity-card requests from the active (or first locally held) account to all missing siblings/friends.
    if let Some((sender_idx, sender_ik, sender_root)) = held_accounts.first() {
        let now = now_ms();
        let mut sent_any = false;
        for peer_ik in &request_targets {
            if peer_ik == sender_ik {
                continue;
            }
            if !should_send_card_request(services, sender_ik, peer_ik, manual, now) {
                continue;
            }
            if let Ok(sealed) = seal_peer_message(
                sender_root,
                peer_ik,
                IDENTITY_CARD_REQUEST,
                &iso_utc_from_ms(now),
            ) {
                if send_message(&client, &base_url, sender_root, peer_ik, "inbox", &sealed).await {
                    sent_any = true;
                }
            }
        }

        if manual && sent_any {
            tokio::time::sleep(Duration::from_millis(2_500)).await;
            let second = poll_account_inbox_cards(
                services,
                &client,
                &base_url,
                sender_root,
                &summary.chain,
                *sender_idx,
                &known_peers,
            )
            .await;
            totals.profiles_added += second.profiles_added;
            totals.bap_packages_added += second.bap_packages_added;
            totals.cards_added += second.cards_added;
        }
    }

    // 2. Vault-level own-box `vault-identities` (BRC-78 sealed to self on vault identity,
    //    same vault-coordination boundary as `vault-link`).
    if let Some(ref vroot) = vault_root {
        if let Ok(vault_ik) = vroot.public_key_hex() {
            let local_device_id = services.get_or_create_device_id();
            let now = now_ms();
            let mut own_msg_ids: Vec<(i64, String)> = Vec::new();
            let mut stale_ids: Vec<String> = Vec::new();
            let mut latest_own_hash: Option<String> = None;
            if let Some(messages) =
                list_messages(&client, &base_url, vroot, VAULT_IDENTITIES_BOX).await
            {
                for m in messages {
                    let msg_id = m
                        .get("messageId")
                        .and_then(|v| v.as_str().map(ToString::to_string).or_else(|| v.as_i64().map(|n| n.to_string())));
                    let Some(body) = m.get("body").and_then(Value::as_str) else {
                        continue;
                    };
                    let Some((inner, sealed)) = open_peer_message(vroot, body, Some(&vault_ik)) else {
                        continue;
                    };
                    if !sealed {
                        continue;
                    }
                    let Ok(frame) = serde_json::from_str::<Value>(&inner) else {
                        continue;
                    };
                    if frame.get("type").and_then(Value::as_str) != Some("vault-identity-snapshot") {
                        continue;
                    }
                    let frame_chain = frame.get("chain").and_then(Value::as_str).unwrap_or("");
                    let frame_dev = frame.get("deviceId").and_then(Value::as_str).unwrap_or("");
                    let created_at = m.get("createdAt").and_then(Value::as_i64).unwrap_or(0);
                    if frame_chain == summary.chain {
                        if let Some(bundle) = frame.get("bundle") {
                            let merged =
                                merge_remote_identity_bundle(services, &summary.chain, bundle);
                            totals.profiles_added += merged.profiles_added;
                            totals.bap_packages_added += merged.bap_packages_added;
                            totals.cards_added += merged.cards_added;
                        }
                    }
                    if let Some(id) = msg_id {
                        if frame_dev == local_device_id && frame_chain == summary.chain {
                            own_msg_ids.push((created_at, id));
                            if let Some(h) = frame.get("bundleHash").and_then(Value::as_str) {
                                latest_own_hash = Some(h.to_string());
                            }
                        } else if created_at > 0 && now.saturating_sub(created_at) > OWN_BOX_STALE_MS {
                            stale_ids.push(id);
                        }
                    }
                }
            }
            // Publish our own local bundle if non-empty and changed since our last snapshot.
            let bundle =
                export_local_identity_bundle_with_limit(services, &summary, MAX_OWN_BOX_BUNDLE_BYTES);
            let has_data = bundle
                .get("profiles")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty())
                || bundle
                    .get("bapPackages")
                    .and_then(Value::as_array)
                    .is_some_and(|a| !a.is_empty())
                || bundle
                    .get("cards")
                    .and_then(Value::as_object)
                    .is_some_and(|o| !o.is_empty())
                || bundle
                    .get("accountPresentations")
                    .and_then(Value::as_array)
                    .is_some_and(|a| !a.is_empty())
                || bundle
                    .get("accountNames")
                    .and_then(Value::as_object)
                    .is_some_and(|o| !o.is_empty());
            if has_data {
                // Hash stable fields (excluding `exportedAt`) so unchanged bundles are not re-posted.
                let mut stable = bundle.clone();
                if let Some(obj) = stable.as_object_mut() {
                    obj.remove("exportedAt");
                }
                let bundle_hash = encode_hex(&sha256(canonicalize_json(&stable).as_bytes()));
                let cache_key = format!("{vault_ik}:{}", summary.chain);
                let prev_cached = {
                    let map = LAST_PUSHED_BUNDLE_HASH.get_or_init(|| Mutex::new(HashMap::new()));
                    map.lock().unwrap_or_else(|e| e.into_inner()).get(&cache_key).cloned()
                };
                let already_published = prev_cached.as_deref() == Some(bundle_hash.as_str())
                    || latest_own_hash.as_deref() == Some(bundle_hash.as_str());
                if !already_published {
                    let frame = json!({
                        "type": "vault-identity-snapshot",
                        "v": 1,
                        "deviceId": local_device_id,
                        "chain": summary.chain,
                        "bundleHash": bundle_hash,
                        "bundle": bundle,
                    });
                    if let Ok(frame_str) = serde_json::to_string(&frame) {
                        if let Ok(sealed) =
                            seal_peer_message(vroot, &vault_ik, &frame_str, &iso_utc_from_ms(now))
                        {
                            if send_message(
                                &client,
                                &base_url,
                                vroot,
                                &vault_ik,
                                VAULT_IDENTITIES_BOX,
                                &sealed,
                            )
                            .await
                            {
                                let map = LAST_PUSHED_BUNDLE_HASH
                                    .get_or_init(|| Mutex::new(HashMap::new()));
                                let mut g = map.lock().unwrap_or_else(|e| e.into_inner());
                                if g.len() >= LAST_PUSHED_BUNDLE_HASH_MAX && !g.contains_key(&cache_key) {
                                    if let Some(evict) = g.keys().next().cloned() {
                                        g.remove(&evict);
                                    }
                                }
                                g.insert(cache_key, bundle_hash);
                                // Retire all previous snapshots from this device now that the new one landed.
                                for (_, old_id) in own_msg_ids.drain(..) {
                                    stale_ids.push(old_id);
                                }
                            }
                        }
                    }
                } else if own_msg_ids.len() > 1 {
                    own_msg_ids.sort_by_key(|(ts, _)| *ts);
                    for (_, old_id) in own_msg_ids.into_iter().rev().skip(1) {
                        stale_ids.push(old_id);
                    }
                }
            }
            if !stale_ids.is_empty() {
                acknowledge_messages(&client, &base_url, vroot, VAULT_IDENTITIES_BOX, &stale_ids)
                    .await;
            }
        }
    }

    // 3. Also poll incoming BRC-29 payment notices, BNT/IPT transfers (`bnt` box), and flush pending outbound notices.
    let _ = flush_pending_brc29_payment_notices(services).await;
    let _ = poll_active_inboxes(services, InboxPollScope::Payments).await;

    Ok(totals)
}

/// Scope for the unified inbound messagebox poller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboxPollScope {
    /// Poll BRC-29 and BNT/IPT payment inboxes (used by background sync & recovery).
    Payments,
    /// Poll BRC-29, BNT/IPT, coin-payment, and chat inboxes (used by recompose).
    All,
}

/// Counts returned by [`poll_active_inboxes`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InboxPollStats {
    pub brc29: usize,
    pub bnt: usize,
    pub coin_payments: usize,
    pub chat: usize,
}

/// Unified inbound messagebox poller dispatching active account inboxes in parallel.
/// `poll_active_account_bnt_inbox` internally chains the `ipt` box poll.
pub async fn poll_active_inboxes(services: &AppServices, scope: InboxPollScope) -> InboxPollStats {
    match scope {
        InboxPollScope::Payments => {
            let (brc29, bnt) = tokio::join!(
                poll_active_account_brc29_inbox(services),
                poll_active_account_bnt_inbox(services),
            );
            InboxPollStats {
                brc29,
                bnt,
                coin_payments: 0,
                chat: 0,
            }
        }
        InboxPollScope::All => {
            let (brc29, bnt, coin_res, chat_res) = tokio::join!(
                poll_active_account_brc29_inbox(services),
                poll_active_account_bnt_inbox(services),
                crate::coin_wallet::poll_coin_payment_box(services, None),
                crate::p2p_chat_calls::poll_chat_inbox_once(services),
            );
            InboxPollStats {
                brc29,
                bnt,
                coin_payments: coin_res.unwrap_or(0),
                chat: chat_res.unwrap_or(0),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// BRC-29 P2P payment notices (`handcash-message:` kind=`pay-sent` on `inbox`)
// Wire-compatible with `src/wallet/messageTransport.ts:notifyPeerBrc29Payment`.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredPeerBrc29Notice {
    pub txid: String,
    pub output_index: u32,
    pub satoshis: u64,
    pub recipient_identity_key: String,
    pub derivation_prefix: String,
    pub derivation_suffix: String,
    #[serde(default)]
    pub messagebox: Option<String>,
    #[serde(default)]
    pub memo: String,
    pub status: String, // "pending" | "inbox_only" | "delivered" | "void"
    pub created_at_ms: i64,
    #[serde(default)]
    pub delivered_at_ms: Option<i64>,
}

/// Unified durable delivery, retry backoff, and recipient ACK metadata across all
/// asset classes (`bsv`, `1sat`, `bnt`, `ipt`, `coin`). Keeps legacy BRC-29 notice
/// stores backwards-compatible while unifying retry/ACK/UI state in one place.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredAssetNotice {
    pub txid: String,
    pub kind: String,
    pub box_name: String,
    pub recipient_identity_key: String,
    #[serde(default)]
    pub messagebox: Option<String>,
    #[serde(default)]
    pub label: String,
    pub status: String, // "pending" | "delivered" | "acked" | "void"
    pub created_at_ms: i64,
    #[serde(default)]
    pub delivered_at_ms: Option<i64>,
    #[serde(default)]
    pub recipient_acked_at_ms: Option<i64>,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default)]
    pub next_retry_at_ms: Option<i64>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub auto_resent_after_delivery: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wire_body: Option<String>,
}

/// UI-facing summary of an outbound notice for both Transaction Details and Recover UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundNoticeRow {
    pub txid: String,
    pub kind: String,
    pub label: String,
    pub status: String, // "pending" | "delivered" | "acked" | "void"
    pub created_at_ms: i64,
    pub delivered_at_ms: Option<i64>,
    pub recipient_acked_at_ms: Option<i64>,
    pub attempts: u32,
    pub last_error: Option<String>,
}

impl OutboundNoticeRow {
    pub fn is_acked(&self) -> bool {
        self.recipient_acked_at_ms.is_some() || self.status == "acked"
    }

    pub fn is_void(&self) -> bool {
        self.status == "void"
    }

    pub fn status_label(&self) -> String {
        if self.is_void() {
            return "Cancelled".into();
        }
        if self.is_acked() {
            return "Received by recipient".into();
        }
        if self.delivered_at_ms.is_some() || self.status == "delivered" {
            return "Sent · waiting for recipient".into();
        }
        if let Some(ref err) = self.last_error {
            if !err.trim().is_empty() {
                return format!("Queued · retry pending ({err})");
            }
        }
        "Queued · retrying automatically".into()
    }
}

fn asset_notices_storage_key(chain: &str, own_ik: &str) -> String {
    format!(
        "{ASSET_NOTICES_KEY_PREFIX}:{}:{}",
        chain.trim().to_ascii_lowercase(),
        own_ik.trim().to_ascii_lowercase()
    )
}

pub(crate) fn load_asset_notice_map(
    services: &AppServices,
    chain: &str,
    own_ik: &str,
) -> HashMap<String, StoredAssetNotice> {
    let key = asset_notices_storage_key(chain, own_ik);
    services
        .durable
        .get(&key)
        .and_then(|raw| serde_json::from_str::<HashMap<String, StoredAssetNotice>>(&raw).ok())
        .unwrap_or_default()
}

fn persist_asset_notice_map(
    services: &AppServices,
    chain: &str,
    own_ik: &str,
    map: &HashMap<String, StoredAssetNotice>,
) {
    let key = asset_notices_storage_key(chain, own_ik);
    if let Ok(raw) = serde_json::to_string(map) {
        let _ = services.durable.set(&key, &raw, false);
    }
}

fn compact_oversized_asset_wire_body(raw: &str, max_bytes: usize) -> Option<String> {
    let mut val = serde_json::from_str::<Value>(raw).ok()?;
    if val.get("proof").and_then(Value::as_object).is_none() {
        return None;
    }
    if let Some(deploys) = val
        .get_mut("proof")
        .and_then(|p| p.get_mut("deploys"))
        .and_then(Value::as_array_mut)
    {
        deploys.clear();
    }
    let after_deploys = val.to_string();
    if after_deploys.len() <= max_bytes {
        return Some(after_deploys);
    }
    let txs_len = val
        .get("proof")
        .and_then(|p| p.get("txs"))
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    if txs_len > 1 {
        if let Some(txs) = val
            .get_mut("proof")
            .and_then(|p| p.get_mut("txs"))
            .and_then(Value::as_array_mut)
        {
            txs.truncate(1);
        }
        let after_ancestors = val.to_string();
        if after_ancestors.len() <= max_bytes {
            return Some(after_ancestors);
        }
    }
    if txs_len > 0 {
        if let Some(txs) = val
            .get_mut("proof")
            .and_then(|p| p.get_mut("txs"))
            .and_then(Value::as_array_mut)
        {
            txs.clear();
        }
        let after_txs = val.to_string();
        if after_txs.len() <= max_bytes {
            return Some(after_txs);
        }
    }
    None
}

pub fn upsert_asset_notice(
    services: &AppServices,
    chain: &str,
    own_ik: &str,
    mut notice: StoredAssetNotice,
) {
    notice.txid = notice.txid.trim().to_ascii_lowercase();
    notice.recipient_identity_key = notice.recipient_identity_key.trim().to_ascii_lowercase();
    if let Some(ref wb) = notice.wire_body {
        if wb.len() > MAX_ASSET_WIRE_BODY_BYTES {
            if let Some(compacted) = compact_oversized_asset_wire_body(wb, MAX_ASSET_WIRE_BODY_BYTES) {
                log::info!(
                    "[messagebox] compacted oversized asset notice wire_body for {} ({} -> {} bytes)",
                    &notice.txid[..notice.txid.len().min(12)],
                    wb.len(),
                    compacted.len()
                );
                notice.wire_body = Some(compacted);
            } else {
                log::warn!(
                    "[messagebox] asset notice wire_body for {} exceeds {MAX_ASSET_WIRE_BODY_BYTES} bytes ({} bytes) and could not be compacted; dropping oversized body",
                    &notice.txid[..notice.txid.len().min(12)],
                    wb.len()
                );
                notice.wire_body = None;
            }
        }
    }
    let mut map = load_asset_notice_map(services, chain, own_ik);
    if let Some(existing) = map.get(&notice.txid) {
        // Never let a generic BRC-29 `bsv` notice clobber an existing `bnt` / `ipt` asset notice
        // (prevents leaked payment-notice saves from corrupting BNT/IPT ownership metadata).
        if matches!(existing.kind.to_ascii_lowercase().as_str(), "bnt" | "ipt")
            && !matches!(notice.kind.to_ascii_lowercase().as_str(), "bnt" | "ipt")
        {
            return;
        }
        // Never regress a recipient ACK or lose retry history.
        if existing.recipient_acked_at_ms.is_some() {
            notice.recipient_acked_at_ms = existing.recipient_acked_at_ms;
            notice.status = "acked".into();
        }
        if notice.delivered_at_ms.is_none() {
            notice.delivered_at_ms = existing.delivered_at_ms;
        }
        if notice.wire_body.is_none() && existing.wire_body.is_some() {
            notice.wire_body = existing.wire_body.clone();
        }
        notice.auto_resent_after_delivery =
            notice.auto_resent_after_delivery || existing.auto_resent_after_delivery;
    }
    map.insert(notice.txid.clone(), notice);
    persist_asset_notice_map(services, chain, own_ik, &map);
}

pub fn load_asset_notice(
    services: &AppServices,
    chain: &str,
    own_ik: &str,
    txid: &str,
) -> Option<StoredAssetNotice> {
    let needle = txid.trim().to_ascii_lowercase();
    load_asset_notice_map(services, chain, own_ik).remove(&needle)
}

pub fn record_asset_notice_delivered(
    services: &AppServices,
    chain: &str,
    own_ik: &str,
    txid: &str,
    mark_auto_resent: bool,
) {
    let needle = txid.trim().to_ascii_lowercase();
    let now = now_ms();
    let mut map = load_asset_notice_map(services, chain, own_ik);
    if let Some(entry) = map.get_mut(&needle) {
        if entry.status != "acked" && entry.status != "void" {
            entry.status = "delivered".into();
        }
        if entry.delivered_at_ms.is_none() {
            entry.delivered_at_ms = Some(now);
        }
        if mark_auto_resent {
            entry.auto_resent_after_delivery = true;
        }
        entry.next_retry_at_ms = None;
        entry.last_error = None;
        persist_asset_notice_map(services, chain, own_ik, &map);
    }
}

pub fn record_asset_notice_failure(
    services: &AppServices,
    chain: &str,
    own_ik: &str,
    txid: &str,
    err: &str,
    now: i64,
) -> (u32, i64) {
    let needle = txid.trim().to_ascii_lowercase();
    let mut map = load_asset_notice_map(services, chain, own_ik);
    if let Some(entry) = map.get_mut(&needle) {
        let next_attempts = entry.attempts.saturating_add(1);
        let delay = brc29_retry_backoff_ms(next_attempts);
        entry.attempts = next_attempts;
        entry.next_retry_at_ms = Some(now.saturating_add(delay));
        entry.last_error = Some(err.chars().take(120).collect());
        persist_asset_notice_map(services, chain, own_ik, &map);
        return (next_attempts, delay);
    }
    (1, brc29_retry_backoff_ms(1))
}

pub fn record_asset_notice_void(
    services: &AppServices,
    chain: &str,
    own_ik: &str,
    txid: &str,
) {
    let needle = txid.trim().to_ascii_lowercase();
    let mut map = load_asset_notice_map(services, chain, own_ik);
    if let Some(entry) = map.get_mut(&needle) {
        entry.status = "void".into();
        entry.next_retry_at_ms = None;
        persist_asset_notice_map(services, chain, own_ik, &map);
    }
}

pub fn record_asset_notice_acked(
    services: &AppServices,
    chain: &str,
    own_ik: &str,
    txid: &str,
    sender_ik: &str,
) -> bool {
    let needle = txid.trim().to_ascii_lowercase();
    let sender_low = sender_ik.trim().to_ascii_lowercase();
    let now = now_ms();
    let mut matched_recipient = false;
    let mut map = load_asset_notice_map(services, chain, own_ik);
    if let Some(entry) = map.get_mut(&needle) {
        if entry.recipient_identity_key.eq_ignore_ascii_case(&sender_low) {
            entry.recipient_acked_at_ms = Some(now);
            entry.status = "acked".into();
            entry.next_retry_at_ms = None;
            entry.last_error = None;
            if entry.delivered_at_ms.is_none() {
                entry.delivered_at_ms = Some(now);
            }
            matched_recipient = true;
            persist_asset_notice_map(services, chain, own_ik, &map);
        }
    }
    if !matched_recipient {
        // Backfill meta row for legacy BSV/1Sat notices sent before asset-notices.v1 existed.
        if let Some(pay) = load_brc29_payment_notice(services, chain, own_ik, &needle) {
            if pay.recipient_identity_key.eq_ignore_ascii_case(&sender_low) {
                upsert_asset_notice(
                    services,
                    chain,
                    own_ik,
                    StoredAssetNotice {
                        txid: needle.clone(),
                        kind: "bsv".into(),
                        box_name: "inbox".into(),
                        recipient_identity_key: pay.recipient_identity_key.clone(),
                        messagebox: pay.messagebox.clone(),
                        label: format!("{} sats", pay.satoshis),
                        status: "acked".into(),
                        created_at_ms: pay.created_at_ms,
                        delivered_at_ms: pay.delivered_at_ms.or(Some(now)),
                        recipient_acked_at_ms: Some(now),
                        attempts: 0,
                        next_retry_at_ms: None,
                        last_error: None,
                        auto_resent_after_delivery: false,
                        wire_body: None,
                    },
                );
                matched_recipient = true;
            }
        } else if let Some(item) = load_brc29_item_notice(services, chain, own_ik, &needle) {
            if item.recipient_identity_key.eq_ignore_ascii_case(&sender_low) {
                let label = item
                    .items
                    .first()
                    .map(|it| format!("{} (1Sat)", it.name))
                    .unwrap_or_else(|| "Collectable (1Sat)".into());
                upsert_asset_notice(
                    services,
                    chain,
                    own_ik,
                    StoredAssetNotice {
                        txid: needle.clone(),
                        kind: "1sat".into(),
                        box_name: "inbox".into(),
                        recipient_identity_key: item.recipient_identity_key.clone(),
                        messagebox: item.messagebox.clone(),
                        label,
                        status: "acked".into(),
                        created_at_ms: item.created_at_ms,
                        delivered_at_ms: item.delivered_at_ms.or(Some(now)),
                        recipient_acked_at_ms: Some(now),
                        attempts: 0,
                        next_retry_at_ms: None,
                        last_error: None,
                        auto_resent_after_delivery: false,
                        wire_body: None,
                    },
                );
                matched_recipient = true;
            }
        }
    }
    matched_recipient
}

/// Send an authenticated encrypted delivery receipt to the sender's `inbox`
/// (never `bnt`, so legacy BNT pollers never quarantine unknown receipt shapes).
pub(crate) async fn send_delivery_receipt(
    services: &AppServices,
    root: &SecretKeyBytes,
    recipient_ik: &str,
    txid: &str,
    kind: &str,
) -> bool {
    if services.is_network_disabled() {
        return false;
    }
    let peer = recipient_ik.trim().to_ascii_lowercase();
    let tx_low = txid.trim().to_ascii_lowercase();
    if peer.len() != 66 || tx_low.len() != 64 {
        return false;
    }
    let wire = json!({
        "v": 1,
        "t": DELIVERY_RECEIPT_TYPE,
        "txid": tx_low,
        "kind": kind,
    })
    .to_string();
    let Ok(sealed) = seal_peer_message(root, &peer, &wire, &iso_utc_from_ms(now_ms())) else {
        return false;
    };
    let Ok(client) = crate::native_services::shared_http_client() else {
        return false;
    };
    let fallback = default_messagebox_base(services);
    let base_url = resolve_peer_messagebox_base_for_recipient(services, client, None, &peer, &fallback).await;
    let sent = send_message(client, &base_url, root, &peer, "inbox", &sealed).await;
    if !sent && base_url != fallback {
        return send_message(client, &fallback, root, &peer, "inbox", &sealed).await;
    }
    sent
}

fn parse_delivery_receipt(inner: &str) -> Option<(String, String)> {
    let val: Value = serde_json::from_str(inner.trim()).ok()?;
    if val.get("t").and_then(Value::as_str) != Some(DELIVERY_RECEIPT_TYPE) {
        return None;
    }
    let txid = val
        .get("txid")
        .and_then(Value::as_str)?
        .trim()
        .to_ascii_lowercase();
    if txid.len() != 64 || !txid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let kind = val
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("bsv")
        .trim()
        .to_ascii_lowercase();
    Some((txid, kind))
}

/// Deliver a stored `bnt`, `ipt`, or `coin` outbound notice with peer messagebox lookup,
/// fallback host retry, and durable status/backoff updates.
pub async fn deliver_stored_asset_notice(
    services: &AppServices,
    sender_root: &SecretKeyBytes,
    chain: &str,
    own_ik: &str,
    notice: &StoredAssetNotice,
    mark_auto_resent: bool,
) -> bool {
    if services.is_network_disabled() {
        return false;
    }
    let Some(ref wire) = notice.wire_body else {
        return false;
    };
    let Ok(sealed) = seal_peer_message(
        sender_root,
        &notice.recipient_identity_key,
        wire,
        &iso_utc_from_ms(now_ms()),
    ) else {
        record_asset_notice_failure(services, chain, own_ik, &notice.txid, "seal failed", now_ms());
        return false;
    };
    let Ok(client) = crate::native_services::shared_http_client() else {
        return false;
    };
    let fallback = default_messagebox_base(services);
    let base_url = resolve_peer_messagebox_base_for_recipient(
        services,
        client,
        notice.messagebox.as_deref(),
        &notice.recipient_identity_key,
        &fallback,
    )
    .await;
    let mut ok = send_message(
        client,
        &base_url,
        sender_root,
        &notice.recipient_identity_key,
        &notice.box_name,
        &sealed,
    )
    .await;
    if !ok && base_url != fallback {
        ok = send_message(
            client,
            &fallback,
            sender_root,
            &notice.recipient_identity_key,
            &notice.box_name,
            &sealed,
        )
        .await;
    }
    if ok {
        record_asset_notice_delivered(services, chain, own_ik, &notice.txid, mark_auto_resent);
        return true;
    }
    record_asset_notice_failure(
        services,
        chain,
        own_ik,
        &notice.txid,
        "messagebox delivery failed",
        now_ms(),
    );
    false
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundBrc29Payment {
    pub txid: String,
    pub satoshis: Option<u64>,
    pub derivation_prefix: String,
    pub derivation_suffix: String,
    pub output_index: u32,
    pub beef_bytes: Option<Vec<u8>>,
    pub memo: Option<String>,
}

fn notices_storage_key(chain: &str, own_ik: &str) -> String {
    format!(
        "{BRC29_NOTICES_KEY_PREFIX}:{}:{}",
        chain.trim().to_ascii_lowercase(),
        own_ik.trim().to_ascii_lowercase()
    )
}

fn load_notice_map(
    services: &AppServices,
    chain: &str,
    own_ik: &str,
) -> HashMap<String, StoredPeerBrc29Notice> {
    let key = notices_storage_key(chain, own_ik);
    services
        .durable
        .get(&key)
        .and_then(|raw| serde_json::from_str::<HashMap<String, StoredPeerBrc29Notice>>(&raw).ok())
        .unwrap_or_default()
}

fn persist_notice_map(
    services: &AppServices,
    chain: &str,
    own_ik: &str,
    map: &HashMap<String, StoredPeerBrc29Notice>,
) {
    let key = notices_storage_key(chain, own_ik);
    if let Ok(raw) = serde_json::to_string(map) {
        let _ = services.durable.set(&key, &raw, false);
    }
}

pub fn save_brc29_payment_notice(
    services: &AppServices,
    chain: &str,
    own_ik: &str,
    mut notice: StoredPeerBrc29Notice,
) {
    notice.txid = notice.txid.trim().to_ascii_lowercase();
    let txid_saved = notice.txid.clone();
    let recipient_ik = notice.recipient_identity_key.trim().to_ascii_lowercase();
    let mut map = load_notice_map(services, chain, own_ik);
    map.insert(notice.txid.clone(), notice);
    persist_notice_map(services, chain, own_ik, &map);
    if !recipient_ik.is_empty() {
        crate::native_services::invalidate_viewed_readonly_snapshot_cache(chain, &recipient_ik);
    }
    if let Some(saved) = map.get(&txid_saved) {
        upsert_asset_notice(
            services,
            chain,
            own_ik,
            StoredAssetNotice {
                txid: saved.txid.clone(),
                kind: "bsv".into(),
                box_name: "inbox".into(),
                recipient_identity_key: saved.recipient_identity_key.clone(),
                messagebox: saved.messagebox.clone(),
                label: format!("{} sats", saved.satoshis),
                status: saved.status.clone(),
                created_at_ms: saved.created_at_ms,
                delivered_at_ms: saved.delivered_at_ms,
                recipient_acked_at_ms: None,
                attempts: 0,
                next_retry_at_ms: None,
                last_error: None,
                auto_resent_after_delivery: false,
                wire_body: None,
            },
        );
    }
}

/// Read-only lookup of non-void, non-rejected same-vault outbound BRC-29 payment notices
/// targeting `recipient_ik`. Never mutates sibling storage or opens a signing engine.
pub(crate) fn collect_same_vault_brc29_notices_for_recipient(
    services: &AppServices,
    chain: &str,
    recipient_ik: &str,
) -> Vec<StoredPeerBrc29Notice> {
    let target = recipient_ik.trim().to_ascii_lowercase();
    if target.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut seen_txids: HashSet<String> = HashSet::new();
    for sibling in services.list_vault_accounts() {
        let sibling_ik = sibling.identity_key.trim().to_ascii_lowercase();
        if sibling_ik.is_empty() || sibling_ik == target {
            continue;
        }
        let sibling_account_id = format!("{chain}:{sibling_ik}");
        let matching: Vec<StoredPeerBrc29Notice> = load_notice_map(services, chain, &sibling_ik)
            .into_values()
            .filter(|n| {
                n.status != "void"
                    && n.satoshis > 0
                    && n.recipient_identity_key
                        .trim()
                        .eq_ignore_ascii_case(&target)
            })
            .collect();
        if matching.is_empty() {
            continue;
        }
        let txids: Vec<String> = matching.iter().map(|n| n.txid.clone()).collect();
        let lifecycle = services
            .engine
            .read_tx_lifecycle_map_for_account(&sibling_account_id, &txids)
            .unwrap_or_default();
        for notice in matching {
            let txid_lower = notice.txid.trim().to_ascii_lowercase();
            if txid_lower.is_empty() || !seen_txids.insert(txid_lower.clone()) {
                continue;
            }
            if let Some(lc) = lifecycle.get(&notice.txid).or_else(|| lifecycle.get(&txid_lower)) {
                if handcash_net::is_permanent_rejection_reason(
                    &lc.status,
                    lc.failure_reason.as_deref(),
                ) {
                    continue;
                }
            }
            out.push(notice);
        }
    }
    out
}

pub fn load_brc29_payment_notice(
    services: &AppServices,
    chain: &str,
    own_ik: &str,
    txid: &str,
) -> Option<StoredPeerBrc29Notice> {
    let needle = txid.trim().to_ascii_lowercase();
    load_notice_map(services, chain, own_ik).remove(&needle)
}

/// List all saved outbound BRC-29 payment notices for an account, newest first.
pub fn list_brc29_payment_notices(
    services: &AppServices,
    chain: &str,
    own_ik: &str,
) -> Vec<StoredPeerBrc29Notice> {
    let mut list: Vec<StoredPeerBrc29Notice> =
        load_notice_map(services, chain, own_ik).into_values().collect();
    list.sort_by(|a, b| b.created_at_ms.cmp(&a.created_at_ms));
    list
}

#[derive(Debug, Clone)]
struct JournalOwedOutput {
    txid: String,
    vout: u32,
    satoshis: u64,
    payee: String,
    prefix: String,
    suffix: String,
    asset_kind: Option<String>,
    beef_bytes: Option<Vec<u8>>,
}

fn collect_owed_journal_outputs(
    services: &AppServices,
    chain: &str,
    sender_ik: &str,
) -> Vec<JournalOwedOutput> {
    let mut out = Vec::new();
    for entry in crate::native_services::notice_journal_entries(services, chain, sender_ik) {
        if entry.get("k").and_then(Value::as_str) != Some("owed") {
            continue;
        }
        let Some(op) = entry.get("op").and_then(Value::as_str) else {
            continue;
        };
        let Some((raw_txid, raw_vout)) = op.split_once('.') else {
            continue;
        };
        let txid = raw_txid.trim().to_ascii_lowercase();
        let Ok(vout) = raw_vout.trim().parse::<u32>() else {
            continue;
        };
        let Some(payee) = entry
            .get("payee")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Some(prefix) = entry
            .get("prefix")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Some(suffix) = entry
            .get("suffix")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let satoshis = entry.get("sats").and_then(Value::as_u64).unwrap_or(0);
        let asset_kind = entry
            .get("assetKind")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let beef_bytes = entry
            .get("beef")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|b64| base64::engine::general_purpose::STANDARD.decode(b64).ok())
            .filter(|b| !b.is_empty());
        out.push(JournalOwedOutput {
            txid,
            vout,
            satoshis,
            payee,
            prefix: prefix.to_string(),
            suffix: suffix.to_string(),
            asset_kind,
            beef_bytes,
        });
    }
    out
}

fn collect_owed_journal_outputs_for_txid(
    services: &AppServices,
    chain: &str,
    sender_ik: &str,
    txid: &str,
) -> Vec<JournalOwedOutput> {
    let target = txid.trim().to_ascii_lowercase();
    collect_owed_journal_outputs(services, chain, sender_ik)
        .into_iter()
        .filter(|e| e.txid == target)
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Brc29RecoveryOutput {
    pub vout: Option<u32>,
    pub derivation_prefix: String,
    pub derivation_suffix: String,
    pub origin: Option<String>,
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Brc29RecoverySpec {
    pub txid: String,
    pub sender_identity_key: String,
    pub outputs: Vec<Brc29RecoveryOutput>,
    pub memo: Option<String>,
    pub beef_bytes: Option<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoverTxInput {
    Txid(String),
    Brc29(Brc29RecoverySpec),
}

/// Parse user input for "Recover from transaction": accepts either a 64-hex txid/URL
/// or a BRC-29 derivation metadata payload (exported recovery JSON, HandCash wire body,
/// or PeerPay JSON with `senderIdentityKey`).
pub fn parse_brc29_recovery_input(raw: &str) -> Result<RecoverTxInput, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter a transaction ID or BRC-29 recovery JSON.".into());
    }
    if trimmed.starts_with(WIRE_MESSAGE_PREFIX) {
        if let Some(item_tx) = parse_inbound_brc29_item(trimmed) {
            let sender_ik = item_tx
                .sender_identity_key
                .ok_or_else(|| "BRC-29 item recovery payload is missing senderIdentityKey.".to_string())?;
            let outputs = item_tx
                .outputs
                .into_iter()
                .map(|o| Brc29RecoveryOutput {
                    vout: Some(o.vout),
                    derivation_prefix: o.derivation_prefix,
                    derivation_suffix: o.derivation_suffix,
                    origin: (!o.origin.trim().is_empty()).then_some(o.origin),
                    name: (!o.name.trim().is_empty()).then_some(o.name),
                })
                .collect();
            return Ok(RecoverTxInput::Brc29(Brc29RecoverySpec {
                txid: item_tx.txid,
                sender_identity_key: sender_ik,
                outputs,
                memo: None,
                beef_bytes: item_tx.beef_bytes,
            }));
        }
    }
    if trimmed.starts_with('{') {
        let val: Value = serde_json::from_str(trimmed)
            .map_err(|e| format!("Invalid BRC-29 recovery JSON: {e}"))?;
        let raw_txid = val
            .get("txid")
            .and_then(Value::as_str)
            .ok_or_else(|| "BRC-29 recovery JSON is missing txid.".to_string())?;
        let txid = handcash_bitcoin::recover::parse_recover_txid(raw_txid)?;
        let sender_raw = val
            .get("senderIdentityKey")
            .or_else(|| val.get("sender"))
            .or_else(|| {
                val.get("asset")
                    .and_then(|a| a.get("remittance"))
                    .and_then(|r| r.get("senderIdentityKey"))
            })
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "BRC-29 recovery JSON is missing senderIdentityKey.".to_string())?;
        let sender_identity_key = if sender_raw.eq_ignore_ascii_case("self") {
            "self".to_string()
        } else {
            normalize_issuer_identity_key(sender_raw)
                .ok_or_else(|| "BRC-29 recovery JSON has an invalid senderIdentityKey.".to_string())?
        };
        let mut outputs: Vec<Brc29RecoveryOutput> = Vec::new();
        if let Some(arr) = val.get("outputs").and_then(Value::as_array) {
            for entry in arr {
                let prefix = entry
                    .get("derivationPrefix")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let suffix = entry
                    .get("derivationSuffix")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let (Some(p), Some(s)) = (prefix, suffix) {
                    let vout = entry
                        .get("vout")
                        .or_else(|| entry.get("outputIndex"))
                        .and_then(Value::as_u64)
                        .and_then(|v| u32::try_from(v).ok());
                    let origin = entry
                        .get("origin")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                        .map(ToString::to_string);
                    let name = entry
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                        .map(ToString::to_string);
                    outputs.push(Brc29RecoveryOutput {
                        vout,
                        derivation_prefix: p.to_string(),
                        derivation_suffix: s.to_string(),
                        origin,
                        name,
                    });
                }
            }
        }
        if outputs.is_empty() {
            let prefix = val
                .get("derivationPrefix")
                .or_else(|| val.get("brc29").and_then(|b| b.get("derivationPrefix")))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let suffix = val
                .get("derivationSuffix")
                .or_else(|| val.get("brc29").and_then(|b| b.get("derivationSuffix")))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let (Some(p), Some(s)) = (prefix, suffix) {
                let vout = val
                    .get("outputIndex")
                    .or_else(|| val.get("vout"))
                    .or_else(|| val.get("brc29").and_then(|b| b.get("outputIndex")))
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok());
                let origin = val
                    .get("origin")
                    .or_else(|| val.get("itemOrigin"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(ToString::to_string);
                let name = val
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(ToString::to_string);
                outputs.push(Brc29RecoveryOutput {
                    vout,
                    derivation_prefix: p.to_string(),
                    derivation_suffix: s.to_string(),
                    origin,
                    name,
                });
            }
        }
        if outputs.is_empty() {
            return Err("BRC-29 recovery JSON is missing derivationPrefix/derivationSuffix.".into());
        }
        let memo = val
            .get("memo")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let beef_bytes = val
            .get("beefB64")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|b64| base64::engine::general_purpose::STANDARD.decode(b64).ok())
            .filter(|b| !b.is_empty());
        return Ok(RecoverTxInput::Brc29(Brc29RecoverySpec {
            txid,
            sender_identity_key,
            outputs,
            memo,
            beef_bytes,
        }));
    }
    Ok(RecoverTxInput::Txid(
        handcash_bitcoin::recover::parse_recover_txid(trimmed)?,
    ))
}

/// Select the original payment and its ancestry before applying the inline limit.
/// A raw transaction or an envelope declaring another subject cannot supply the proof.
pub(crate) fn notice_atomic_beef(txid: &str, bytes: Vec<u8>) -> Option<Vec<u8>> {
    let atomic = handcash_bitcoin::beef::Beef::normalize_atomic_bytes(txid, bytes).ok()?;
    (atomic.len() <= MAX_INLINE_BEEF_BYTES).then_some(atomic)
}

/// Retry only missing notice channels. Older records may say delivered without
/// per-channel receipts, so use the receipts rather than inferring both succeeded.
async fn retry_payment_notice(
    services: &AppServices,
    summary: &SessionSummary,
    sender_root: &SecretKeyBytes,
    notice: &StoredPeerBrc29Notice,
) -> Result<String, String> {
    let txid = notice.txid.trim().to_ascii_lowercase();
    if notice.status == "void" {
        return Err("This payment notice was canceled.".into());
    }
    let settle = || {
        crate::native_services::settle_journal_notice(
            services, &summary.chain, &summary.identity_key, &txid, notice.output_index,
        );
        clear_brc29_retry_backoff(&summary.chain, &summary.identity_key, "pay", &txid);
        clear_brc29_retry_backoff(&summary.chain, &summary.identity_key, "journal", &txid);
    };
    let previous = payment_receipts(services, &summary.chain, &summary.identity_key, notice);
    if previous.inbox && previous.payment_inbox {
        if notice.status != "delivered" {
            mark_brc29_payment_notice_status(
                services, &summary.chain, &summary.identity_key, &txid, "delivered",
            );
        }
        settle();
        return Ok("Both inboxes already accepted this notice. Nothing was sent again.".into());
    }
    let mut atomic_beef = services
        .engine
        .get_tx_source_bytes(&summary.account_id, summary.generation, &txid)
        .ok()
        .flatten()
        .filter(|(kind, _)| kind == "beef")
        .and_then(|(_, bytes)| notice_atomic_beef(&txid, bytes))
        .or_else(|| {
            journal_beef_for_txid(services, &summary.chain, &summary.identity_key, &txid)
                .and_then(|bytes| notice_atomic_beef(&txid, bytes))
        });
    if atomic_beef.is_none() {
        if let Ok(Some((handcash_net::TxSourceKind::Beef, bytes))) = services
            .engine
            .fetch_tx_bytes_for_ingest(&summary.account_id, summary.generation, &txid)
            .await
        {
            atomic_beef = notice_atomic_beef(&txid, bytes);
        }
    }
    let ok = deliver_brc29_payment_notice(
        services,
        sender_root,
        &summary.chain,
        &summary.identity_key,
        notice,
        atomic_beef.as_deref(),
    )
    .await;
    if !ok {
        return Err("Delivery is unconfirmed. Retry the notice only. Do not pay again.".into());
    }
    settle();
    let short_tx = txid.get(..12).unwrap_or(&txid);
    let outcome = if atomic_beef.is_none() && !previous.payment_inbox {
        "HandCash inbox only. The PeerPay proof isn't ready. Retry the notice later."
    } else {
        "Both inboxes accepted the notice."
    };
    Ok(format!(
        "{outcome} No new payment was sent ({short_tx}… · {} sats).",
        notice.satoshis
    ))
}

/// Retry missing payment channels or re-deliver an outbound collectable notice.
/// Reconstruct missing notices from unsettled journal entries when possible.
pub async fn resend_brc29_payment_notice(
    services: &AppServices,
    raw_txid: &str,
) -> Result<String, String> {
    if let Some(refusal) = services.active_account_spend_refusal() {
        return Err(refusal);
    }
    let txid = raw_txid.trim().to_ascii_lowercase();
    if txid.len() != 64 || !txid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Enter a 64-character hexadecimal transaction ID.".into());
    }
    let (summary, deriver) = {
        let guard = services.session.lock().map_err(|_| "Session lock error".to_string())?;
        let active = guard
            .as_ref()
            .ok_or_else(|| "Unlock the wallet first.".to_string())?;
        (active.summary.clone(), active.deriver.clone())
    };
    if let Ok(map) = services
        .engine
        .read_tx_lifecycle_map_for_account(&summary.account_id, std::slice::from_ref(&txid))
    {
        if let Some(lc) = map.get(&txid) {
            if handcash_net::is_permanent_rejection_reason(&lc.status, lc.failure_reason.as_deref()) {
                return Err("Transaction was permanently rejected on chain; cannot resend notice.".into());
            }
        }
    }
    if let Some(notice) = load_brc29_payment_notice(services, &summary.chain, &summary.identity_key, &txid) {
        return retry_payment_notice(services, &summary, deriver.root_key(), &notice).await;
    }
    let short_tx = &txid[..12];
    // Keep collectable delivery separate. Only fetch its source for a collectable.
    let item_proof = async {
        let mut atomic_beef = services
            .engine
            .get_tx_source_bytes(&summary.account_id, summary.generation, &txid)
            .ok()
            .flatten()
            .map(|(_, b)| b)
            .filter(|b| !b.is_empty());
        if atomic_beef.is_none() {
            atomic_beef = journal_beef_for_txid(services, &summary.chain, &summary.identity_key, &txid);
        }
        if atomic_beef.is_none() {
            if let Ok(Some((_, bytes))) = services
                .engine
                .fetch_tx_bytes_for_ingest(&summary.account_id, summary.generation, &txid)
                .await
            {
                if !bytes.is_empty() {
                    atomic_beef = Some(bytes);
                }
            }
        }
        atomic_beef
    };
    if let Some(item_notice) = load_brc29_item_notice(services, &summary.chain, &summary.identity_key, &txid) {
        let ok = deliver_brc29_item_notice(
            services,
            deriver.root_key(),
            &summary.chain,
            &summary.identity_key,
            &item_notice,
            item_proof.await.as_deref(),
        )
        .await;
        if !ok {
            return Err("Failed to deliver collectable notice to recipient messagebox (network or auth error).".into());
        }
        for item_out in &item_notice.items {
            crate::native_services::settle_journal_notice(
                services,
                &summary.chain,
                &summary.identity_key,
                &item_notice.txid,
                item_out.vout,
            );
        }
        clear_brc29_retry_backoff(&summary.chain, &summary.identity_key, "item", &txid);
        return Ok(format!(
            "Resent BRC-29 collectable notice for {short_tx}… ({} item(s)).",
            item_notice.items.len()
        ));
    }
    let journal_entries =
        collect_owed_journal_outputs_for_txid(services, &summary.chain, &summary.identity_key, &txid);
    let atomic_beef = item_proof.await;
    if let Some(mut asset_notice) = load_asset_notice(services, &summary.chain, &summary.identity_key, &txid) {
        if asset_notice.wire_body.is_none() && matches!(asset_notice.kind.as_str(), "bnt" | "ipt") {
            if let (Some(ref beef), Some(first)) = (atomic_beef.as_deref(), journal_entries.first()) {
                if let Some((rebuilt_wire, rebuilt_label, _)) =
                    crate::bnt_native::rebuild_bnt_transfer_wire_from_local_tx(
                        services,
                        &summary,
                        &txid,
                        &first.prefix,
                        &first.suffix,
                        beef,
                    )
                {
                    asset_notice.wire_body = Some(rebuilt_wire);
                    if asset_notice.label.trim().is_empty() {
                        asset_notice.label = rebuilt_label;
                    }
                    upsert_asset_notice(
                        services,
                        &summary.chain,
                        &summary.identity_key,
                        asset_notice.clone(),
                    );
                }
            }
        }
        if asset_notice.wire_body.is_some() {
            let ok = deliver_stored_asset_notice(
                services,
                deriver.root_key(),
                &summary.chain,
                &summary.identity_key,
                &asset_notice,
                true,
            )
            .await;
            if !ok {
                return Err(format!(
                    "Failed to deliver {} notice to recipient messagebox (network or auth error).",
                    asset_notice.kind.to_ascii_uppercase()
                ));
            }
            return Ok(format!(
                "Resent {} notice for {short_tx}… ({}).",
                asset_notice.kind.to_ascii_uppercase(),
                asset_notice.label
            ));
        }
    }
    if !journal_entries.is_empty() {
        if let (Some(ref beef), Some(first)) = (atomic_beef.as_deref(), journal_entries.first()) {
            if let Some((rebuilt_wire, rebuilt_label, mode_kind)) =
                crate::bnt_native::rebuild_bnt_transfer_wire_from_local_tx(
                    services,
                    &summary,
                    &txid,
                    &first.prefix,
                    &first.suffix,
                    beef,
                )
            {
                let box_name = if mode_kind == "ipt" { IPT_BOX } else { BNT_BOX };
                let asset_notice = StoredAssetNotice {
                    txid: txid.clone(),
                    kind: mode_kind.clone(),
                    box_name: box_name.into(),
                    recipient_identity_key: first.payee.to_ascii_lowercase(),
                    messagebox: None,
                    label: rebuilt_label.clone(),
                    status: "pending".into(),
                    created_at_ms: now_ms(),
                    delivered_at_ms: None,
                    recipient_acked_at_ms: None,
                    attempts: 0,
                    next_retry_at_ms: None,
                    last_error: None,
                    auto_resent_after_delivery: false,
                    wire_body: Some(rebuilt_wire),
                };
                upsert_asset_notice(
                    services,
                    &summary.chain,
                    &summary.identity_key,
                    asset_notice.clone(),
                );
                let ok = deliver_stored_asset_notice(
                    services,
                    deriver.root_key(),
                    &summary.chain,
                    &summary.identity_key,
                    &asset_notice,
                    true,
                )
                .await;
                if !ok {
                    return Err(format!(
                        "Failed to deliver {} notice to recipient messagebox (network or auth error).",
                        mode_kind.to_ascii_uppercase()
                    ));
                }
                for e in &journal_entries {
                    crate::native_services::settle_journal_notice(
                        services,
                        &summary.chain,
                        &summary.identity_key,
                        &txid,
                        e.vout,
                    );
                }
                return Ok(format!(
                    "Resent {} notice for {short_tx}… ({rebuilt_label}).",
                    mode_kind.to_ascii_uppercase()
                ));
            }
        }
        let is_items = journal_entries
            .iter()
            .all(|e| e.asset_kind.as_deref() == Some("1sat") || (e.asset_kind.is_none() && e.satoshis == 1));
        if is_items {
            let payee = journal_entries[0].payee.clone();
            let items: Vec<StoredPeerItemOutput> = journal_entries
                .iter()
                .map(|e| StoredPeerItemOutput {
                    vout: e.vout,
                    name: "Collectable".into(),
                    origin: format!("{txid}_{}", e.vout),
                    derivation_prefix: e.prefix.clone(),
                    derivation_suffix: e.suffix.clone(),
                    collection_id: None,
                    provenance: None,
                })
                .collect();
            let item_notice = StoredPeerItemNotice {
                txid: txid.clone(),
                recipient_identity_key: payee,
                messagebox: None,
                items,
                status: "pending".into(),
                created_at_ms: now_ms(),
                delivered_at_ms: None,
            };
            let ok = deliver_brc29_item_notice(
                services,
                deriver.root_key(),
                &summary.chain,
                &summary.identity_key,
                &item_notice,
                atomic_beef.as_deref(),
            )
            .await;
            if !ok {
                return Err("Failed to deliver collectable notice to recipient messagebox (network or auth error).".into());
            }
            save_brc29_item_notice(services, &summary.chain, &summary.identity_key, item_notice.clone());
            mark_brc29_item_notice_status(services, &summary.chain, &summary.identity_key, &txid, "delivered");
            for item_out in &item_notice.items {
                crate::native_services::settle_journal_notice(
                    services,
                    &summary.chain,
                    &summary.identity_key,
                    &txid,
                    item_out.vout,
                );
            }
            clear_brc29_retry_backoff(&summary.chain, &summary.identity_key, "journal-item", &txid);
            return Ok(format!(
                "Resent BRC-29 collectable notice for {short_tx}… ({} item(s)).",
                item_notice.items.len()
            ));
        } else if let [first] = journal_entries.as_slice() {
            let notice = StoredPeerBrc29Notice {
                txid: txid.clone(),
                output_index: first.vout,
                satoshis: first.satoshis,
                recipient_identity_key: first.payee.clone(),
                derivation_prefix: first.prefix.clone(),
                derivation_suffix: first.suffix.clone(),
                messagebox: None,
                memo: String::new(),
                status: "pending".into(),
                created_at_ms: now_ms(),
                delivered_at_ms: None,
            };
            save_brc29_payment_notice(services, &summary.chain, &summary.identity_key, notice.clone());
            return retry_payment_notice(services, &summary, deriver.root_key(), &notice).await;
        }
        return Err("There are several payments on this transaction. Leave the wallet open to retry each notice separately.".into());
    }
    if let Some(ref beef) = atomic_beef {
        let mut candidate_recipient: Option<String> =
            load_asset_notice(services, &summary.chain, &summary.identity_key, &txid)
                .map(|n| n.recipient_identity_key);
        let mut candidate_ts: Option<i64> =
            load_asset_notice(services, &summary.chain, &summary.identity_key, &txid)
                .map(|n| n.created_at_ms);
        if candidate_recipient.is_none() || candidate_ts.is_none() {
            for act in services.read_app_activity_rows(&summary) {
                let row_tx = act
                    .get("txid")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_ascii_lowercase());
                if row_tx.as_deref() != Some(txid.as_str()) {
                    continue;
                }
                if act.get("kind").and_then(Value::as_str) != Some("spent") {
                    continue;
                }
                let method = act.get("method").and_then(Value::as_str).unwrap_or_default();
                if method.starts_with("burn-") {
                    continue;
                }
                if candidate_recipient.is_none() {
                    candidate_recipient = act
                        .get("counterparty")
                        .and_then(Value::as_str)
                        .map(|s| s.trim().to_ascii_lowercase())
                        .filter(|s| s.len() == 66);
                }
                if candidate_ts.is_none() {
                    candidate_ts = act.get("at").and_then(Value::as_i64);
                }
                if candidate_recipient.is_some() && candidate_ts.is_some() {
                    break;
                }
            }
        }
        if let (Some(recipient_ik), Some(approx_ts_ms)) = (candidate_recipient, candidate_ts) {
            let recovered = crate::bnt_native::recover_bnt_transfer_wire_from_activity(
                services,
                &summary,
                &deriver,
                &txid,
                &recipient_ik,
                approx_ts_ms,
                beef,
            );
            if let Some((rebuilt_wire, rebuilt_label, mode_kind, prefix, suffix)) = recovered {
                let box_name = if mode_kind == "ipt" { IPT_BOX } else { BNT_BOX };
                let existing = load_asset_notice(services, &summary.chain, &summary.identity_key, &txid);
                let asset_notice = StoredAssetNotice {
                    txid: txid.clone(),
                    kind: mode_kind.clone(),
                    box_name: box_name.into(),
                    recipient_identity_key: recipient_ik.clone(),
                    messagebox: existing.as_ref().and_then(|n| n.messagebox.clone()),
                    label: existing
                        .as_ref()
                        .map(|n| n.label.clone())
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| rebuilt_label.clone()),
                    status: existing
                        .as_ref()
                        .map(|n| n.status.clone())
                        .unwrap_or_else(|| "pending".into()),
                    created_at_ms: existing.as_ref().map(|n| n.created_at_ms).unwrap_or(approx_ts_ms),
                    delivered_at_ms: existing.as_ref().and_then(|n| n.delivered_at_ms),
                    recipient_acked_at_ms: existing.as_ref().and_then(|n| n.recipient_acked_at_ms),
                    attempts: existing.as_ref().map(|n| n.attempts).unwrap_or(0),
                    next_retry_at_ms: existing.as_ref().and_then(|n| n.next_retry_at_ms),
                    last_error: existing.as_ref().and_then(|n| n.last_error.clone()),
                    auto_resent_after_delivery: existing
                        .as_ref()
                        .is_some_and(|n| n.auto_resent_after_delivery),
                    wire_body: Some(rebuilt_wire),
                };
                upsert_asset_notice(
                    services,
                    &summary.chain,
                    &summary.identity_key,
                    asset_notice.clone(),
                );
                crate::native_services::journal_owed_notice_typed(
                    services,
                    &summary.chain,
                    &summary.identity_key,
                    &txid,
                    0,
                    1,
                    &recipient_ik,
                    &prefix,
                    &suffix,
                    None,
                    Some(&mode_kind),
                );
                let ok = deliver_stored_asset_notice(
                    services,
                    deriver.root_key(),
                    &summary.chain,
                    &summary.identity_key,
                    &asset_notice,
                    true,
                )
                .await;
                if !ok {
                    return Err(format!(
                        "Failed to deliver {} notice to recipient messagebox (network or auth error).",
                        mode_kind.to_ascii_uppercase()
                    ));
                }
                crate::native_services::settle_journal_notice(
                    services,
                    &summary.chain,
                    &summary.identity_key,
                    &txid,
                    0,
                );
                return Ok(format!(
                    "Resent {} notice for {short_tx}… ({rebuilt_label}).",
                    mode_kind.to_ascii_uppercase()
                ));
            }
        }
    }
    Err("No outbound BRC-29 payment or collectable notice found for this transaction in the active account.".to_string())
}

/// Targeted same-vault BRC-29 recovery for a specific `txid`: scans sibling accounts' local
/// durable notice maps & journals (read-only on siblings held elsewhere per BRC-249) for
/// notices addressed to the active locally held account and ingests them immediately.
pub async fn ingest_same_vault_brc29_notice_by_txid(
    services: &AppServices,
    raw_txid: &str,
) -> Result<usize, String> {
    if let Some(refusal) = services.active_account_spend_refusal() {
        return Err(refusal);
    }
    let target_txid = raw_txid.trim().to_ascii_lowercase();
    let (summary, deriver) = {
        let guard = services.session.lock().map_err(|_| "Session lock error".to_string())?;
        let active = guard
            .as_ref()
            .ok_or_else(|| "Unlock the wallet first.".to_string())?;
        (active.summary.clone(), active.deriver.clone())
    };
    let active_ik = summary.identity_key.trim().to_ascii_lowercase();
    let accounts = services.list_vault_accounts();
    let mut ingested = 0usize;
    for sibling in &accounts {
        let sibling_ik = sibling.identity_key.trim().to_ascii_lowercase();
        if sibling_ik.is_empty() || sibling_ik == active_ik {
            continue;
        }
        let sibling_account_id = format!("{}:{sibling_ik}", summary.chain);
        if let Some(notice) = load_brc29_payment_notice(services, &summary.chain, &sibling_ik, &target_txid) {
            if notice.recipient_identity_key.trim().eq_ignore_ascii_case(&active_ik) {
                if let Ok(map) = services
                    .engine
                    .read_tx_lifecycle_map_for_account(&sibling_account_id, std::slice::from_ref(&target_txid))
                {
                    if let Some(lc) = map.get(&target_txid) {
                        if handcash_net::is_permanent_rejection_reason(&lc.status, lc.failure_reason.as_deref()) {
                            continue;
                        }
                    }
                }
                let beef_bytes = services
                    .engine
                    .get_tx_source_bytes_for_account(&sibling_account_id, &target_txid)
                    .ok()
                    .flatten()
                    .map(|(_, b)| b)
                    .filter(|b| !b.is_empty())
                    .or_else(|| journal_beef_for_txid(services, &summary.chain, &sibling_ik, &target_txid));
                let payment = InboundBrc29Payment {
                    txid: target_txid.clone(),
                    satoshis: (notice.satoshis > 0).then_some(notice.satoshis),
                    derivation_prefix: notice.derivation_prefix.clone(),
                    derivation_suffix: notice.derivation_suffix.clone(),
                    output_index: notice.output_index,
                    beef_bytes,
                    memo: (!notice.memo.trim().is_empty()).then_some(notice.memo.clone()),
                };
                if let Ok(true) = ingest_inbound_brc29_payment(services, &summary, &deriver, &sibling_ik, &payment, true).await {
                    ingested += 1;
                }
            }
        }
        if let Some(item_notice) = load_brc29_item_notice(services, &summary.chain, &sibling_ik, &target_txid) {
            if item_notice.recipient_identity_key.trim().eq_ignore_ascii_case(&active_ik) {
                let rejected = services
                    .engine
                    .read_tx_lifecycle_map_for_account(&sibling_account_id, std::slice::from_ref(&target_txid))
                    .ok()
                    .and_then(|map| map.get(&target_txid).cloned())
                    .is_some_and(|lc| handcash_net::is_permanent_rejection_reason(&lc.status, lc.failure_reason.as_deref()));
                if !rejected {
                    let beef_bytes = services
                        .engine
                        .get_tx_source_bytes_for_account(&sibling_account_id, &target_txid)
                        .ok()
                        .flatten()
                        .map(|(_, b)| b)
                        .filter(|b| !b.is_empty())
                        .or_else(|| journal_beef_for_txid(services, &summary.chain, &sibling_ik, &target_txid));
                    let transfer = InboundBrc29ItemTransfer {
                        txid: target_txid.clone(),
                        sender_identity_key: Some(sibling_ik.clone()),
                        outputs: item_notice
                            .items
                            .iter()
                            .map(|it| InboundBrc29ItemOutput {
                                vout: it.vout,
                                name: it.name.clone(),
                                origin: it.origin.clone(),
                                derivation_prefix: it.derivation_prefix.clone(),
                                derivation_suffix: it.derivation_suffix.clone(),
                            })
                            .collect(),
                        beef_bytes,
                    };
                    if let Ok(added) = ingest_inbound_brc29_item(services, &summary, &deriver, &sibling_ik, &transfer, true).await {
                        ingested += added;
                    }
                }
            }
        }
        if let Some(asset_notice) = load_asset_notice(services, &summary.chain, &sibling_ik, &target_txid) {
            if matches!(asset_notice.kind.as_str(), "bnt" | "ipt")
                && asset_notice.recipient_identity_key.trim().eq_ignore_ascii_case(&active_ik)
            {
                if let Some(ref wire_body) = asset_notice.wire_body {
                    match crate::bnt_native::ingest_inbound_bnt_transfer_wire(
                        services,
                        &summary,
                        &deriver,
                        &sibling_ik,
                        wire_body,
                    ) {
                        Ok(true) => {
                            ingested += 1;
                        }
                        Ok(false) => {}
                        Err(e) => {
                            services.host_log.append(
                                "warn",
                                "recover-tx",
                                &format!("same-vault {} ingest failed for {}: {e}", asset_notice.kind, &target_txid[..target_txid.len().min(12)]),
                            );
                        }
                    }
                }
            }
        }
        for owed in collect_owed_journal_outputs_for_txid(services, &summary.chain, &sibling_ik, &target_txid) {
            if !owed.payee.eq_ignore_ascii_case(&active_ik) {
                continue;
            }
            let beef_bytes = owed.beef_bytes.or_else(|| {
                services
                    .engine
                    .get_tx_source_bytes_for_account(&sibling_account_id, &target_txid)
                    .ok()
                    .flatten()
                    .map(|(_, b)| b)
                    .filter(|b| !b.is_empty())
            });
            if owed.satoshis == 1 {
                let transfer = InboundBrc29ItemTransfer {
                    txid: target_txid.clone(),
                    sender_identity_key: Some(sibling_ik.clone()),
                    outputs: vec![InboundBrc29ItemOutput {
                        vout: owed.vout,
                        name: "Collectable".into(),
                        origin: format!("{target_txid}_{}", owed.vout),
                        derivation_prefix: owed.prefix,
                        derivation_suffix: owed.suffix,
                    }],
                    beef_bytes,
                };
                if let Ok(added) = ingest_inbound_brc29_item(services, &summary, &deriver, &sibling_ik, &transfer, true).await {
                    ingested += added;
                }
            } else if owed.satoshis > 1 {
                let payment = InboundBrc29Payment {
                    txid: target_txid.clone(),
                    satoshis: Some(owed.satoshis),
                    derivation_prefix: owed.prefix,
                    derivation_suffix: owed.suffix,
                    output_index: owed.vout,
                    beef_bytes,
                    memo: None,
                };
                if let Ok(true) = ingest_inbound_brc29_payment(services, &summary, &deriver, &sibling_ik, &payment, true).await {
                    ingested += 1;
                }
            }
        }
    }
    if ingested > 0 {
        if let Ok(bal) = services.engine.read_balance(&summary.account_id, summary.generation).await {
            services.persist_last_trusted_balance(&summary, bal.displayed_sats);
        }
        services.mark_history_backup_dirty();
        services.bump_patch();
    }
    Ok(ingested)
}

impl AppServices {
    /// List saved outbound BRC-29 payment notices for the active account, newest first.
    pub fn list_outbound_brc29_notices(&self) -> Vec<StoredPeerBrc29Notice> {
        let Some(summary) = self.current_session_summary() else {
            return Vec::new();
        };
        list_brc29_payment_notices(self, &summary.chain, &summary.identity_key)
    }

    /// List all outbound asset notices (BSV, 1Sat items, BNT, IPT, Coin) newest first,
    /// merging unified `asset-notices.v1` with any legacy BRC-29 payment/item rows.
    pub fn list_outbound_asset_notices(&self) -> Vec<OutboundNoticeRow> {
        let Some(summary) = self.current_session_summary() else {
            return Vec::new();
        };
        let mut by_tx: HashMap<String, OutboundNoticeRow> = HashMap::new();
        for n in load_asset_notice_map(self, &summary.chain, &summary.identity_key).into_values() {
            by_tx.insert(
                n.txid.clone(),
                OutboundNoticeRow {
                    txid: n.txid,
                    kind: n.kind,
                    label: n.label,
                    status: n.status,
                    created_at_ms: n.created_at_ms,
                    delivered_at_ms: n.delivered_at_ms,
                    recipient_acked_at_ms: n.recipient_acked_at_ms,
                    attempts: n.attempts,
                    last_error: n.last_error,
                },
            );
        }
        for pay in list_brc29_payment_notices(self, &summary.chain, &summary.identity_key) {
            by_tx.entry(pay.txid.clone()).or_insert_with(|| OutboundNoticeRow {
                txid: pay.txid,
                kind: "bsv".into(),
                label: format!("{} sats", pay.satoshis),
                status: pay.status,
                created_at_ms: pay.created_at_ms,
                delivered_at_ms: pay.delivered_at_ms,
                recipient_acked_at_ms: None,
                attempts: 0,
                last_error: None,
            });
        }
        for item in load_item_notice_map(self, &summary.chain, &summary.identity_key).into_values() {
            let label = item
                .items
                .first()
                .map(|it| format!("{} (1Sat)", it.name))
                .unwrap_or_else(|| "Collectable (1Sat)".into());
            by_tx.entry(item.txid.clone()).or_insert_with(|| OutboundNoticeRow {
                txid: item.txid,
                kind: "1sat".into(),
                label,
                status: item.status,
                created_at_ms: item.created_at_ms,
                delivered_at_ms: item.delivered_at_ms,
                recipient_acked_at_ms: None,
                attempts: 0,
                last_error: None,
            });
        }
        for owed in collect_owed_journal_outputs(self, &summary.chain, &summary.identity_key) {
            let kind = owed
                .asset_kind
                .clone()
                .unwrap_or_else(|| if owed.satoshis == 1 { "1sat".into() } else { "bsv".into() });
            let label = match kind.as_str() {
                "bnt" => "BNT transfer".into(),
                "ipt" => "IPT transfer".into(),
                "1sat" => "Collectable (1Sat)".into(),
                _ => format!("{} sats", owed.satoshis),
            };
            by_tx.entry(owed.txid.clone()).or_insert_with(|| OutboundNoticeRow {
                txid: owed.txid,
                kind,
                label,
                status: "pending".into(),
                created_at_ms: now_ms(),
                delivered_at_ms: None,
                recipient_acked_at_ms: None,
                attempts: 0,
                last_error: None,
            });
        }
        for act in self.read_app_activity_rows(&summary) {
            if act.get("kind").and_then(Value::as_str) != Some("spent") {
                continue;
            }
            let method = act.get("method").and_then(Value::as_str).unwrap_or_default();
            if !matches!(method, "send-collectable" | "send-token") {
                continue;
            }
            let Some(txid) = act
                .get("txid")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| s.len() == 64)
            else {
                continue;
            };
            let Some(counterparty) = act
                .get("counterparty")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| s.len() == 66)
            else {
                continue;
            };
            if counterparty.eq_ignore_ascii_case(&summary.identity_key)
                || counterparty.eq_ignore_ascii_case(crate::bnt_native::BNT_BURN_HOLDER)
            {
                continue;
            }
            let label = act
                .get("description")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("BNT transfer")
                .to_string();
            let created_at_ms = act.get("at").and_then(Value::as_i64).unwrap_or_else(now_ms);
            by_tx.entry(txid.clone()).or_insert_with(|| OutboundNoticeRow {
                txid,
                kind: "bnt".into(),
                label,
                status: "pending".into(),
                created_at_ms,
                delivered_at_ms: None,
                recipient_acked_at_ms: None,
                attempts: 0,
                last_error: None,
            });
        }
        let mut rows: Vec<OutboundNoticeRow> = by_tx.into_values().collect();
        rows.sort_by(|a, b| b.created_at_ms.cmp(&a.created_at_ms));
        rows
    }

    /// Whether the active account has a non-void outbound notice (or unsettled owed journal
    /// entry) for `raw_txid` that can be resent from Transaction Details or Recover.
    pub fn can_resend_outbound_notice_for_tx(&self, raw_txid: &str) -> bool {
        self.outbound_notice_status_for_tx(raw_txid)
            .is_some_and(|n| !n.is_void())
    }

    /// Lookup delivery/ACK status for a single outgoing transaction ID.
    pub fn outbound_notice_status_for_tx(&self, raw_txid: &str) -> Option<OutboundNoticeRow> {
        let needle = raw_txid.trim().to_ascii_lowercase();
        if needle.len() != 64 {
            return None;
        }
        self.list_outbound_asset_notices()
            .into_iter()
            .find(|row| row.txid == needle)
    }

    /// Export non-secret BRC-29 derivation metadata for an outbound payment or collectable
    /// transaction so the recipient can paste it into "Recover from transaction" if P2P
    /// messagebox delivery was missed.
    pub fn export_brc29_notice_metadata(&self, raw_txid: &str) -> Result<String, String> {
        let txid = handcash_bitcoin::recover::parse_recover_txid(raw_txid)?;
        let summary = self
            .current_session_summary()
            .ok_or_else(|| "Unlock the wallet first.".to_string())?;
        let own_ik = summary.identity_key.trim().to_ascii_lowercase();
        if let Some(notice) = load_brc29_payment_notice(self, &summary.chain, &own_ik, &txid) {
            let mut doc = json!({
                "v": 1,
                "txid": txid,
                "senderIdentityKey": own_ik,
                "outputs": [{
                    "vout": notice.output_index,
                    "satoshis": notice.satoshis,
                    "derivationPrefix": notice.derivation_prefix,
                    "derivationSuffix": notice.derivation_suffix,
                }],
            });
            if !notice.memo.trim().is_empty() {
                doc["memo"] = Value::String(notice.memo);
            }
            return serde_json::to_string(&doc).map_err(|e| e.to_string());
        }
        if let Some(item_notice) = load_brc29_item_notice(self, &summary.chain, &own_ik, &txid) {
            let outputs: Vec<Value> = item_notice
                .items
                .iter()
                .map(|it| {
                    json!({
                        "vout": it.vout,
                        "satoshis": 1,
                        "derivationPrefix": it.derivation_prefix,
                        "derivationSuffix": it.derivation_suffix,
                        "origin": it.origin,
                        "name": it.name,
                    })
                })
                .collect();
            let doc = json!({
                "v": 1,
                "txid": txid,
                "senderIdentityKey": own_ik,
                "outputs": outputs,
            });
            return serde_json::to_string(&doc).map_err(|e| e.to_string());
        }
        let owed = collect_owed_journal_outputs_for_txid(self, &summary.chain, &own_ik, &txid);
        if !owed.is_empty() {
            let outputs: Vec<Value> = owed
                .iter()
                .map(|e| {
                    let mut obj = json!({
                        "vout": e.vout,
                        "satoshis": e.satoshis,
                        "derivationPrefix": e.prefix,
                        "derivationSuffix": e.suffix,
                    });
                    if e.satoshis == 1 {
                        obj["origin"] = Value::String(format!("{txid}_{}", e.vout));
                        obj["name"] = Value::String("Collectable".into());
                    }
                    obj
                })
                .collect();
            let doc = json!({
                "v": 1,
                "txid": txid,
                "senderIdentityKey": own_ik,
                "outputs": outputs,
            });
            return serde_json::to_string(&doc).map_err(|e| e.to_string());
        }
        Err("No outbound BRC-29 payment or collectable metadata found for this transaction.".into())
    }

    /// Retry missing payment channels or re-deliver a collectable notice.
    pub async fn resend_brc29_payment_notice_async(&self, raw_txid: &str) -> Result<String, String> {
        resend_brc29_payment_notice(self, raw_txid).await
    }

    /// Full transaction recovery for the active locally held account:
    /// 1. Accepts either a plain 64-hex txid OR a pasted BRC-29 recovery JSON / wire payload.
    /// 2. When BRC-29 derivation metadata is provided, derives the expected BRC-29 P2PKH key(s),
    ///    matches outputs on the transaction (even when `vout` is omitted), and recovers both
    ///    1-sat collectables (`1sat` basket) and BSV payments.
    /// 3. For a plain txid, polls the BRC-29 inbox (when online), checks same-vault sibling
    ///    notices (payments, items, and owed journal entries), scans root + rotating BSV receive
    ///    addresses, and claims 1-sat root outputs.
    pub async fn recover_from_tx_async(&self, raw_input: &str) -> Result<String, String> {
        let parsed_input = parse_brc29_recovery_input(raw_input)?;
        let (summary, deriver) = {
            let guard = self.session.lock().map_err(|_| "Session lock error".to_string())?;
            let active = guard
                .as_ref()
                .ok_or_else(|| "Unlock the wallet first.".to_string())?;
            (active.summary.clone(), active.deriver.clone())
        };
        if let Some(refusal) = self.active_account_spend_refusal() {
            return Err(refusal);
        }

        let (txid, explicit_brc29) = match parsed_input {
            RecoverTxInput::Txid(t) => (t, None),
            RecoverTxInput::Brc29(spec) => (spec.txid.clone(), Some(spec)),
        };

        let mut parts: Vec<String> = Vec::new();
        let tx_short = &txid[..txid.len().min(12)];

        // 1. If a plain txid was entered while online, poll BRC-29 inbox first in case the sender
        //    just resent the notice, then check same-vault sibling BRC-29 notices.
        let mut polled_brc29 = 0usize;
        let mut polled_bnt = 0usize;
        let network_disabled = self.is_network_disabled();
        if explicit_brc29.is_none() && !network_disabled {
            let polled = poll_active_inboxes(self, InboxPollScope::Payments).await;
            polled_brc29 = polled.brc29;
            polled_bnt = polled.bnt;
            if polled.brc29 > 0 {
                parts.push(format!("{} BRC-29 inbox item/payment(s)", polled.brc29));
            }
            if polled.bnt > 0 {
                parts.push(format!("{} BNT/IPT inbox notice(s)", polled.bnt));
            }
        }
        let brc29_ingested = ingest_same_vault_brc29_notice_by_txid(self, &txid)
            .await
            .unwrap_or(0);
        if brc29_ingested > 0 {
            parts.push(format!("{brc29_ingested} same-vault output(s)"));
        }
        self.host_log.append(
            "info",
            "recover-tx",
            &format!(
                "tx={tx_short} account=#{} network_disabled={network_disabled} polled_brc29={polled_brc29} polled_bnt={polled_bnt} same_vault_ingested={brc29_ingested}",
                summary.account_index
            ),
        );

        // 2. Fetch transaction bytes (explicit BEEF first, then local store / chain fetchers).
        let fetched = if let Some(beef) = explicit_brc29.as_ref().and_then(|s| s.beef_bytes.clone()) {
            Some((handcash_net::TxSourceKind::Beef, beef))
        } else {
            let hydrated = self
                .engine
                .hydrate_input_txids(&summary.account_id, summary.generation, vec![txid.clone()], true)
                .await
                .map_err(|e| e.to_string())?;
            if let Some(entry) = hydrated.found.get(&txid) {
                let raw_bytes = base64::engine::general_purpose::STANDARD
                    .decode(&entry.bytes_base64)
                    .map_err(|e| e.to_string())?;
                let kind = if entry.kind == "beef" {
                    handcash_net::TxSourceKind::Beef
                } else {
                    handcash_net::TxSourceKind::RawTx
                };
                Some((kind, raw_bytes))
            } else {
                None
            }
        };
        let Some((source_kind, raw_bytes)) = fetched else {
            if !parts.is_empty() {
                return Ok(format!("Recovered {}.", parts.join(" · ")));
            }
            return Err("Transaction not found on chain.".into());
        };
        let tx = if source_kind == handcash_net::TxSourceKind::Beef {
            handcash_bitcoin::beef::Beef::from_bytes(&raw_bytes)
                .map_err(|e| e.to_string())?
                .find_tx(&txid)
                .cloned()
                .ok_or_else(|| "Transaction missing from its BEEF.".to_string())?
        } else {
            handcash_bitcoin::tx::Transaction::from_bytes(&raw_bytes)
                .map_err(|e| e.to_string())?
        };
        if tx.txid_hex().map_err(|e| e.to_string())? != txid {
            return Err("Fetched transaction does not match the txid.".into());
        }

        // 2b. When explicit BRC-29 derivation metadata was supplied, derive each expected P2PKH
        //     locking script and match against the transaction outputs (supporting both 1-sat
        //     collectables and >1-sat BSV payments, with or without an explicit vout).
        if let Some(spec) = explicit_brc29 {
            let own_ik = summary.identity_key.trim().to_ascii_lowercase();
            let is_self = spec.sender_identity_key.eq_ignore_ascii_case("self")
                || spec.sender_identity_key.eq_ignore_ascii_case(&own_ik);
            let sender_key_for_ingest = if is_self {
                own_ik.clone()
            } else {
                spec.sender_identity_key.clone()
            };
            let counterparty = if is_self {
                Counterparty::SelfParty
            } else {
                Counterparty::PublicKeyHex(sender_key_for_ingest.clone())
            };
            let mut brc29_matched = 0usize;
            let mut brc29_pay_imported = 0usize;
            let mut brc29_pay_sats = 0u64;
            let mut brc29_items_to_ingest: Vec<InboundBrc29ItemOutput> = Vec::new();

            for req in &spec.outputs {
                let key_id = format!("{} {}", req.derivation_prefix, req.derivation_suffix);
                let derived_pub = deriver
                    .derive_public_key(
                        handcash_engine::send::BRC29_PROTOCOL,
                        &key_id,
                        counterparty.clone(),
                        true,
                    )
                    .map_err(|e| format!("BRC-29 key derivation failed: {e}"))?;
                let expected_script =
                    handcash_bitcoin::signer::p2pkh_locking_script_from_pubkey(&derived_pub);
                let matched_vout = req
                    .vout
                    .and_then(|idx| {
                        tx.outputs
                            .get(idx as usize)
                            .filter(|o| o.locking_script == expected_script)
                            .map(|_| idx)
                    })
                    .or_else(|| {
                        tx.outputs
                            .iter()
                            .position(|o| o.locking_script == expected_script)
                            .map(|idx| idx as u32)
                    });
                let Some(vout) = matched_vout else {
                    continue;
                };
                brc29_matched += 1;
                let out = &tx.outputs[vout as usize];
                if out.satoshis == 1 {
                    brc29_items_to_ingest.push(InboundBrc29ItemOutput {
                        vout,
                        name: req
                            .name
                            .clone()
                            .unwrap_or_else(|| "Collectable".into()),
                        origin: req
                            .origin
                            .clone()
                            .unwrap_or_else(|| format!("{txid}_{vout}")),
                        derivation_prefix: req.derivation_prefix.clone(),
                        derivation_suffix: req.derivation_suffix.clone(),
                    });
                } else if out.satoshis > 1 {
                    let payment = InboundBrc29Payment {
                        txid: txid.clone(),
                        satoshis: Some(out.satoshis),
                        derivation_prefix: req.derivation_prefix.clone(),
                        derivation_suffix: req.derivation_suffix.clone(),
                        output_index: vout,
                        beef_bytes: Some(raw_bytes.clone()),
                        memo: spec.memo.clone(),
                    };
                    match ingest_inbound_brc29_payment(
                        self,
                        &summary,
                        &deriver,
                        &sender_key_for_ingest,
                        &payment,
                        !network_disabled,
                    )
                    .await
                    {
                        Ok(true) => {
                            brc29_pay_imported += 1;
                            brc29_pay_sats = brc29_pay_sats.saturating_add(out.satoshis);
                        }
                        Ok(false) => {}
                        Err(e) => {
                            self.host_log.append(
                                "warn",
                                "recover-tx",
                                &format!("BRC-29 payment recovery failed for {}:{vout}: {e}", &txid[..12]),
                            );
                            return Err(format!("BRC-29 payment recovery failed: {e}"));
                        }
                    }
                }
            }

            let mut brc29_items_imported = 0usize;
            if !brc29_items_to_ingest.is_empty() {
                let transfer = InboundBrc29ItemTransfer {
                    txid: txid.clone(),
                    sender_identity_key: Some(sender_key_for_ingest.clone()),
                    outputs: brc29_items_to_ingest,
                    beef_bytes: Some(raw_bytes.clone()),
                };
                match ingest_inbound_brc29_item(
                    self,
                    &summary,
                    &deriver,
                    &sender_key_for_ingest,
                    &transfer,
                    !network_disabled,
                )
                .await
                {
                    Ok(added) => {
                        brc29_items_imported += added;
                    }
                    Err(e) => {
                        self.host_log.append(
                            "warn",
                            "recover-tx",
                            &format!("BRC-29 collectable recovery failed for {}: {e}", &txid[..12]),
                        );
                        return Err(format!("BRC-29 collectable recovery failed: {e}"));
                    }
                }
            }

            if brc29_pay_imported > 0 || brc29_items_imported > 0 {
                if let Ok(bal) = self
                    .engine
                    .read_balance(&summary.account_id, summary.generation)
                    .await
                {
                    self.persist_last_trusted_balance(&summary, bal.displayed_sats);
                }
                self.mark_history_backup_dirty();
                self.bump_patch();
                if brc29_pay_imported > 0 {
                    parts.push(format!(
                        "{brc29_pay_imported} BRC-29 BSV output(s) (+{brc29_pay_sats} sats)"
                    ));
                }
                if brc29_items_imported > 0 {
                    parts.push(format!("{brc29_items_imported} BRC-29 collectable(s)"));
                }
                return Ok(format!("Recovered {}.", parts.join(" · ")));
            }
            if brc29_matched > 0 {
                return Ok("This wallet already holds the matching BRC-29 output(s) from this transaction.".into());
            }
            return Err("BRC-29 derivation metadata did not match any output in this transaction for the active account.".into());
        }

        // 3. Collect all own BSV receive targets: root legacy P2PKH + issued rotating receive addresses.
        let root_lock = handcash_bitcoin::signer::address_to_locking_script(&summary.address)
            .map_err(|e| e.to_string())?;
        let mut targets: Vec<(String, Vec<u8>, Option<String>)> =
            vec![(summary.address.clone(), root_lock.clone(), None)];
        if let Ok(issued) = crate::coin_wallet::list_issued_bsv_receive_addresses(
            self,
            crate::coin_wallet::BSV_RECEIVE_LOOKAHEAD,
        ) {
            for (idx, addr, _) in issued {
                if let Ok(script) = handcash_bitcoin::signer::address_to_locking_script(&addr) {
                    targets.push((
                        addr,
                        script,
                        Some(handcash_engine::background::bsv_receive_derivation_json(idx)),
                    ));
                }
            }
        }

        let mut funding_matched = 0usize;
        let mut funding_imported = 0usize;
        let mut funding_sats = 0u64;
        let mut one_sat_matches = 0usize;

        for (vout, out) in tx.outputs.iter().enumerate() {
            if out.satoshis == 1
                && handcash_bitcoin::recover::script_pays_lock(&out.locking_script, &root_lock)
            {
                one_sat_matches += 1;
                continue;
            }
            if out.satoshis <= 1 {
                continue;
            }
            if let Some((addr, _, deriv)) =
                targets.iter().find(|(_, script, _)| *script == out.locking_script)
            {
                funding_matched += 1;
                match self
                    .engine
                    .ingest_tx_address_output_with_derivation(
                        &summary.account_id,
                        summary.generation,
                        addr,
                        &txid,
                        vout as u32,
                        out.satoshis,
                        source_kind,
                        &raw_bytes,
                        deriv.clone(),
                    )
                    .await
                {
                    Ok(true) => {
                        funding_imported += 1;
                        funding_sats = funding_sats.saturating_add(out.satoshis);
                    }
                    Ok(false) => {}
                    Err(e) => {
                        self.host_log.append(
                            "warn",
                            "recover-tx",
                            &format!("funding ingest failed for {}:{vout}: {e}", &txid[..12]),
                        );
                    }
                }
            }
        }

        if funding_imported > 0 {
            let _ = self
                .engine
                .probe_and_reconcile_spent_utxos(&summary.account_id, summary.generation, 32)
                .await;
            if let Ok(bal) = self
                .engine
                .read_balance(&summary.account_id, summary.generation)
                .await
            {
                self.persist_last_trusted_balance(&summary, bal.displayed_sats);
            }
            self.mark_history_backup_dirty();
            self.bump_patch();
            parts.push(format!("{funding_imported} BSV output(s) (+{funding_sats} sats)"));
        }

        if one_sat_matches > 0 {
            if let Ok(item_msg) = self.claim_recover_tx(&txid).await {
                parts.push(item_msg);
            }
        }

        if !parts.is_empty() {
            return Ok(format!("Recovered {}.", parts.join(" · ")));
        }
        if funding_matched > 0 {
            return Ok(
                "This wallet already holds the matching BSV output(s) from this transaction.".into(),
            );
        }
        if load_brc29_payment_notice(self, &summary.chain, &summary.identity_key, &txid).is_some()
            || load_brc29_item_notice(self, &summary.chain, &summary.identity_key, &txid).is_some()
            || !collect_owed_journal_outputs_for_txid(self, &summary.chain, &summary.identity_key, &txid).is_empty()
        {
            return Ok("This account is the sender of this BRC-29 transaction. Use Resend notice (or sync) to re-deliver the derivation metadata to the recipient, or export its recovery JSON for them.".into());
        }
        let bnt_outputs = crate::bnt_native::inspect_tx_bnt_outputs(self, &summary, &txid, &tx);
        if !bnt_outputs.is_empty() {
            let summary_list = bnt_outputs
                .iter()
                .map(|o| format!("{} · {}", o.label, o.amount_display))
                .collect::<Vec<_>>()
                .join(", ");
            if load_asset_notice(self, &summary.chain, &summary.identity_key, &txid).is_some() {
                self.host_log.append(
                    "info",
                    "recover-tx",
                    &format!("tx={tx_short} outcome=sender-owned bnt_outputs={}", bnt_outputs.len()),
                );
                return Ok(format!(
                    "This account is the sender of this BNT/IPT transaction ({summary_list}). Use Resend notice (or sync) to re-deliver the derivation metadata to the recipient."
                ));
            }
            let quarantined_match = list_quarantined_bnt_messages(self, &summary)
                .into_iter()
                .find(|q| {
                    q.subject_txid
                        .as_deref()
                        .is_some_and(|s| s.eq_ignore_ascii_case(&txid))
                        || q.raw_body.to_ascii_lowercase().contains(&txid)
                });
            if let Some(q) = quarantined_match {
                self.host_log.append(
                    "warn",
                    "recover-tx",
                    &format!("tx={tx_short} outcome=quarantined error={}", q.error),
                );
                return Ok(format!(
                    "Detected {} BNT/IPT output(s) in this transaction ({summary_list}), but the sender's notice was quarantined and could not be ingested: {}",
                    bnt_outputs.len(),
                    q.error
                ));
            }
            self.host_log.append(
                "info",
                "recover-tx",
                &format!("tx={tx_short} outcome=no-bnt-notice bnt_outputs={}", bnt_outputs.len()),
            );
            return Ok(format!(
                "Detected {} BNT/IPT output(s) in this transaction ({summary_list}). BNT/IPT outputs use derived holder keys, so they require the sender's BNT notice (polled during this scan). If they were not imported, ask the sender to open/sync their wallet to resend the notice.",
                bnt_outputs.len()
            ));
        }
        Ok("Transaction found on chain, but no output matches this account's receive addresses or local sibling notices. If this was a peer BRC-29 payment or collectable, ask the sender to open/sync their wallet to auto-resend, or paste their BRC-29 recovery JSON here.".into())
    }
}

pub fn mark_brc29_payment_notice_status(
    services: &AppServices,
    chain: &str,
    own_ik: &str,
    txid: &str,
    status: &str,
) {
    let needle = txid.trim().to_ascii_lowercase();
    let mut map = load_notice_map(services, chain, own_ik);
    if let Some(entry) = map.get_mut(&needle) {
        entry.status = status.to_string();
        if status == "delivered" {
            entry.delivered_at_ms = Some(now_ms());
            record_asset_notice_delivered(services, chain, own_ik, &needle, false);
        } else if status == "inbox_only" {
            entry.delivered_at_ms = None;
        } else if status == "void" {
            record_asset_notice_void(services, chain, own_ik, &needle);
        }
        persist_notice_map(services, chain, own_ik, &map);
    }
}

pub(crate) fn normalize_peer_messagebox_base(peer_url: Option<&str>, fallback: &str) -> String {
    let Some(raw) = peer_url
        .map(str::trim)
        .filter(|s| handcash_shell::bridge_protocol::is_allowed_https_or_loopback_url(s))
    else {
        return fallback.to_string();
    };
    let trimmed = raw.trim_end_matches('/');
    if trimmed.ends_with("/messagebox") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/v1/messagebox")
    }
}

/// Encode a BRC-29 payment notice matching TS `encodeMessageBody` + `withOptionalBeefB64`.
pub fn build_brc29_payment_wire_body(
    notice: &StoredPeerBrc29Notice,
    atomic_beef: Option<&[u8]>,
) -> String {
    let text = if !notice.memo.trim().is_empty() {
        notice.memo.trim().to_string()
    } else if notice.satoshis > 0 {
        format!("Pay {} sats", notice.satoshis)
    } else {
        "Payment".to_string()
    };
    let mut meta = serde_json::Map::new();
    meta.insert("txid".into(), Value::String(notice.txid.trim().to_ascii_lowercase()));
    if notice.satoshis > 0 {
        meta.insert("sats".into(), json!(notice.satoshis));
    }
    meta.insert("status".into(), Value::String("Incoming".into()));
    if !notice.memo.trim().is_empty() {
        meta.insert("memo".into(), Value::String(notice.memo.trim().to_string()));
    }
    meta.insert(
        "brc29".into(),
        json!({
            "derivationPrefix": notice.derivation_prefix,
            "derivationSuffix": notice.derivation_suffix,
            "outputIndex": notice.output_index,
        }),
    );
    if let Some(beef) = atomic_beef.filter(|b| !b.is_empty() && b.len() <= MAX_INLINE_BEEF_BYTES) {
        meta.insert(
            "beefB64".into(),
            Value::String(base64::engine::general_purpose::STANDARD.encode(beef)),
        );
    }
    let wire = json!({
        "version": 1,
        "kind": "pay-sent",
        "text": text,
        "meta": Value::Object(meta),
    });
    format!("{WIRE_MESSAGE_PREFIX}{wire}")
}

/// Parse a BRC-29 payment notice (`pay-sent` or `tip`) from an opened `inbox` message.
pub fn parse_inbound_brc29_payment(inner: &str) -> Option<InboundBrc29Payment> {
    let json_str = if let Some(rest) = inner.strip_prefix(WIRE_MESSAGE_PREFIX) {
        rest
    } else if inner.starts_with("handcash-market:") {
        return None;
    } else if let Some((tag, rest)) = inner.split_once(':') {
        if !tag.is_empty()
            && tag.len() <= 64
            && tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && rest.starts_with('{')
        {
            rest
        } else {
            return None;
        }
    } else if inner.starts_with('{') {
        inner
    } else {
        return None;
    };
    let parsed = serde_json::from_str::<Value>(json_str).ok()?;
    if parsed.get("version").and_then(Value::as_u64) != Some(1) {
        return None;
    }
    let kind = parsed.get("kind").and_then(Value::as_str)?;
    if kind != "pay-sent" && kind != "tip" {
        return None;
    }
    let meta = parsed.get("meta")?.as_object()?;
    if meta.get("item").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let txid = meta.get("txid")?.as_str()?.trim().to_ascii_lowercase();
    if txid.len() != 64 || !txid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let brc29 = meta.get("brc29")?.as_object()?;
    let derivation_prefix = brc29
        .get("derivationPrefix")?
        .as_str()?
        .trim()
        .to_string();
    let derivation_suffix = brc29
        .get("derivationSuffix")?
        .as_str()?
        .trim()
        .to_string();
    if derivation_prefix.is_empty() || derivation_suffix.is_empty() {
        return None;
    }
    let output_index = brc29
        .get("outputIndex")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0);
    let satoshis = meta.get("sats").and_then(Value::as_u64).filter(|&s| s > 0);
    let beef_bytes = meta
        .get("beefB64")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|b64| base64::engine::general_purpose::STANDARD.decode(b64).ok())
        .filter(|b| !b.is_empty());
    let memo = meta
        .get("memo")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    Some(InboundBrc29Payment {
        txid,
        satoshis,
        derivation_prefix,
        derivation_suffix,
        output_index,
        beef_bytes,
        memo,
    })
}

/// Encode a standard PeerPay (`@bsv/message-box-client`) JSON payment notice for `payment_inbox`.
pub fn build_peerpay_wire_body(
    notice: &StoredPeerBrc29Notice,
    atomic_beef: Option<&[u8]>,
) -> Option<String> {
    let beef = atomic_beef.filter(|b| !b.is_empty() && b.len() <= MAX_INLINE_BEEF_BYTES)?;
    let mut obj = serde_json::Map::new();
    obj.insert(
        "customInstructions".into(),
        json!({
            "derivationPrefix": notice.derivation_prefix,
            "derivationSuffix": notice.derivation_suffix,
        }),
    );
    obj.insert("derivationPrefix".into(), Value::String(notice.derivation_prefix.clone()));
    obj.insert("derivationSuffix".into(), Value::String(notice.derivation_suffix.clone()));
    obj.insert(
        "transaction".into(),
        Value::String(base64::engine::general_purpose::STANDARD.encode(beef)),
    );
    if notice.satoshis > 0 {
        obj.insert("amount".into(), json!(notice.satoshis));
    }
    obj.insert("outputIndex".into(), json!(notice.output_index));
    serde_json::to_string(&Value::Object(obj)).ok()
}

/// Encrypt a standard `@bsv/message-box-client` `{"encryptedMessage": "<base64>"}` envelope
/// (BRC-2 protocol `[1, "messagebox"]`, keyID `"1"`, counterparty = recipient identity key).
pub fn encrypt_peerpay_encrypted_message(
    deriver: &handcash_primitives::keys::KeyDeriver,
    recipient_ik: &str,
    plaintext: &str,
) -> Option<String> {
    let ct = deriver
        .encrypt(
            (1, "messagebox"),
            "1",
            handcash_primitives::keys::Counterparty::PublicKeyHex(recipient_ik.to_string()),
            plaintext.as_bytes(),
        )
        .ok()?;
    Some(
        json!({
            "encryptedMessage": base64::engine::general_purpose::STANDARD.encode(ct),
        })
        .to_string(),
    )
}

/// Decrypt a standard `@bsv/message-box-client` `{"encryptedMessage": "<base64>"}` envelope
/// (BRC-2 protocol `[1, "messagebox"]`, keyID `"1"`, counterparty = sender identity key).
pub fn decrypt_peerpay_encrypted_message(
    deriver: &handcash_primitives::keys::KeyDeriver,
    sender_ik: &str,
    raw: &str,
) -> Option<String> {
    let trimmed = raw.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    let parsed = serde_json::from_str::<Value>(trimmed).ok()?;
    let enc_b64 = parsed.get("encryptedMessage")?.as_str()?.trim();
    if enc_b64.is_empty() {
        return None;
    }
    let ct = base64::engine::general_purpose::STANDARD.decode(enc_b64).ok()?;
    let pt = deriver
        .decrypt(
            (1, "messagebox"),
            "1",
            handcash_primitives::keys::Counterparty::PublicKeyHex(sender_ik.to_string()),
            &ct,
        )
        .ok()?;
    String::from_utf8(pt).ok()
}

/// Parse a standard PeerPay JSON payment notice from `payment_inbox`.
pub fn parse_inbound_peerpay_payment(raw: &str) -> Option<InboundBrc29Payment> {
    let trimmed = raw.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    let parsed = serde_json::from_str::<Value>(trimmed).ok()?;
    // Reject HandCash envelopes (handled by parse_inbound_brc29_payment).
    if parsed.get("version").is_some() && parsed.get("meta").is_some() {
        return None;
    }
    let ci = parsed.get("customInstructions");
    let derivation_prefix = ci
        .and_then(|c| c.get("derivationPrefix"))
        .or_else(|| parsed.get("derivationPrefix"))?
        .as_str()?
        .trim()
        .to_string();
    let derivation_suffix = ci
        .and_then(|c| c.get("derivationSuffix"))
        .or_else(|| parsed.get("derivationSuffix"))?
        .as_str()?
        .trim()
        .to_string();
    if derivation_prefix.is_empty() || derivation_suffix.is_empty() {
        return None;
    }
    let beef_bytes = match parsed.get("transaction")? {
        Value::String(s) => base64::engine::general_purpose::STANDARD
            .decode(s.trim())
            .ok()?,
        Value::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for v in arr {
                out.push(u8::try_from(v.as_u64()?).ok()?);
            }
            out
        }
        _ => return None,
    };
    if beef_bytes.is_empty() {
        return None;
    }
    let txid = parsed
        .get("txid")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .or_else(|| {
            handcash_bitcoin::beef::Beef::from_bytes(&beef_bytes)
                .ok()
                .and_then(|b| b.atomic_txid.map(|t| t.to_ascii_lowercase()))
        })?;
    let output_index = parsed
        .get("outputIndex")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0);
    let satoshis = parsed.get("amount").and_then(Value::as_u64).filter(|&s| s > 0);
    let memo = parsed
        .get("note")
        .or_else(|| parsed.get("memo"))
        .or_else(|| parsed.get("description"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    Some(InboundBrc29Payment {
        txid,
        satoshis,
        derivation_prefix,
        derivation_suffix,
        output_index,
        beef_bytes: Some(beef_bytes),
        memo,
    })
}

const DEFAULT_LS_MESSAGEBOX_LOOKUP_URL: &str = "https://messagebox.babbage.systems/lookup";
const BRC29_NOTICE_CHANNELS_KEY_PREFIX: &str = "brc29_notice_channels";

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct NoticeChannelDelivery {
    #[serde(default)]
    inbox: bool,
    #[serde(default)]
    payment_inbox: bool,
}

impl NoticeChannelDelivery {
    // A successful lean notice still settles the HandCash journal. Never report
    // PeerPay delivery without its own receipt. Keep failed posts retryable.
    fn settled_status(&self, peerpay_available: bool) -> Option<&'static str> {
        match (self.inbox, self.payment_inbox) {
            (true, true) => Some("delivered"),
            (true, false) if !peerpay_available => Some("inbox_only"),
            _ => None,
        }
    }
}

fn payment_receipt_key(notice: &StoredPeerBrc29Notice) -> String {
    format!("{}.{}", notice.txid.trim().to_ascii_lowercase(), notice.output_index)
}

fn payment_receipts(
    services: &AppServices,
    chain: &str,
    own_ik: &str,
    notice: &StoredPeerBrc29Notice,
) -> NoticeChannelDelivery {
    let receipts = load_notice_channel(services, chain, own_ik, &payment_receipt_key(notice));
    if receipts.inbox || receipts.payment_inbox {
        return receipts;
    }
    // Legacy txid-only receipts must never suppress another payee's output.
    if load_brc29_payment_notice(services, chain, own_ik, &notice.txid).is_some_and(|saved| {
        saved.output_index == notice.output_index
            && saved.recipient_identity_key.eq_ignore_ascii_case(&notice.recipient_identity_key)
    }) {
        return load_notice_channel(services, chain, own_ik, &notice.txid);
    }
    receipts
}

fn notice_channels_storage_key(chain: &str, own_ik: &str) -> String {
    format!(
        "{BRC29_NOTICE_CHANNELS_KEY_PREFIX}:{}:{}",
        chain.trim().to_ascii_lowercase(),
        own_ik.trim().to_ascii_lowercase()
    )
}

fn load_notice_channel(
    services: &AppServices,
    chain: &str,
    own_ik: &str,
    txid: &str,
) -> NoticeChannelDelivery {
    let key = notice_channels_storage_key(chain, own_ik);
    let needle = txid.trim().to_ascii_lowercase();
    services
        .durable
        .get(&key)
        .and_then(|raw| serde_json::from_str::<HashMap<String, NoticeChannelDelivery>>(&raw).ok())
        .and_then(|map| map.get(&needle).cloned())
        .unwrap_or_default()
}

fn save_notice_channel(
    services: &AppServices,
    chain: &str,
    own_ik: &str,
    txid: &str,
    state: &NoticeChannelDelivery,
) {
    let key = notice_channels_storage_key(chain, own_ik);
    let needle = txid.trim().to_ascii_lowercase();
    let mut map: HashMap<String, NoticeChannelDelivery> = services
        .durable
        .get(&key)
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    map.insert(needle, state.clone());
    if let Ok(raw) = serde_json::to_string(&map) {
        let _ = services.durable.set(&key, &raw, false);
    }
}

/// Extract a validated HTTPS/loopback message box host URL from an `ls_messagebox` lookup response.
pub fn parse_ls_messagebox_host(body: &Value) -> Option<String> {
    let candidate = |v: &Value| {
        v.as_str()
            .map(str::trim)
            .filter(|s| handcash_shell::bridge_protocol::is_allowed_https_or_loopback_url(s))
            .map(ToString::to_string)
    };
    for field in ["host", "messagebox", "url"] {
        if let Some(u) = body.get(field).and_then(candidate) {
            return Some(u);
        }
    }
    if let Some(outputs) = body.get("outputs").and_then(Value::as_array) {
        for item in outputs {
            for field in ["host", "messagebox", "url"] {
                if let Some(u) = item.get(field).and_then(candidate) {
                    return Some(u);
                }
            }
        }
    }
    None
}

async fn resolve_peer_messagebox_base_for_recipient(
    services: &AppServices,
    client: &reqwest::Client,
    explicit_messagebox: Option<&str>,
    recipient_identity_key: &str,
    fallback: &str,
) -> String {
    if explicit_messagebox
        .map(str::trim)
        .is_some_and(|s| handcash_shell::bridge_protocol::is_allowed_https_or_loopback_url(s))
    {
        return normalize_peer_messagebox_base(explicit_messagebox, fallback);
    }
    if !services.is_network_disabled() {
        let payload = json!({
            "service": "ls_messagebox",
            "query": { "identityKey": recipient_identity_key },
        });
        if let Ok(resp) = client
            .post(DEFAULT_LS_MESSAGEBOX_LOOKUP_URL)
            .timeout(Duration::from_secs(4))
            .json(&payload)
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(body) = resp.json::<Value>().await {
                    if let Some(host) = parse_ls_messagebox_host(&body) {
                        return normalize_peer_messagebox_base(Some(&host), fallback);
                    }
                }
            }
        }
    }
    fallback.to_string()
}

#[derive(Debug, Clone, Copy)]
struct Brc29RetryState {
    attempts: u32,
    next_retry_after_ms: i64,
}

const BRC29_FLUSH_BACKOFF_MAX: usize = 256;
static BRC29_FLUSH_BACKOFF: OnceLock<Mutex<HashMap<String, Brc29RetryState>>> = OnceLock::new();

fn brc29_retry_key(chain: &str, own_ik: &str, kind: &str, txid: &str) -> String {
    format!(
        "{}:{}:{}:{}",
        chain.trim().to_ascii_lowercase(),
        own_ik.trim().to_ascii_lowercase(),
        kind,
        txid.trim().to_ascii_lowercase()
    )
}

fn brc29_retry_backoff_ms(attempts: u32) -> i64 {
    match attempts {
        0 | 1 => 30_000,
        2 => 60_000,
        3 => 120_000,
        4 => 300_000,
        5 => 900_000,
        _ => 1_800_000,
    }
}

fn brc29_retry_due(chain: &str, own_ik: &str, kind: &str, txid: &str, now: i64) -> bool {
    let key = brc29_retry_key(chain, own_ik, kind, txid);
    let map = BRC29_FLUSH_BACKOFF.get_or_init(|| Mutex::new(HashMap::new()));
    map.lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .map(|s| now >= s.next_retry_after_ms)
        .unwrap_or(true)
}

fn record_brc29_retry_failure(chain: &str, own_ik: &str, kind: &str, txid: &str, now: i64) -> (u32, i64) {
    let key = brc29_retry_key(chain, own_ik, kind, txid);
    let map = BRC29_FLUSH_BACKOFF.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    let next_attempts = guard.get(&key).map(|s| s.attempts.saturating_add(1)).unwrap_or(1);
    let delay = brc29_retry_backoff_ms(next_attempts);
    if !guard.contains_key(&key) && guard.len() >= BRC29_FLUSH_BACKOFF_MAX {
        guard.retain(|_, s| s.next_retry_after_ms > now);
        while guard.len() >= BRC29_FLUSH_BACKOFF_MAX {
            let Some(evict_key) = guard
                .iter()
                .min_by_key(|(_, s)| s.next_retry_after_ms)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            guard.remove(&evict_key);
        }
    }
    guard.insert(
        key,
        Brc29RetryState {
            attempts: next_attempts,
            next_retry_after_ms: now.saturating_add(delay),
        },
    );
    (next_attempts, delay)
}

fn clear_brc29_retry_backoff(chain: &str, own_ik: &str, kind: &str, txid: &str) {
    let key = brc29_retry_key(chain, own_ik, kind, txid);
    let map = BRC29_FLUSH_BACKOFF.get_or_init(|| Mutex::new(HashMap::new()));
    map.lock().unwrap_or_else(|e| e.into_inner()).remove(&key);
}

#[cfg(test)]
fn clear_all_brc29_retry_backoff_for_tests() {
    if let Some(map) = BRC29_FLUSH_BACKOFF.get() {
        map.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

fn url_host_label(url: &str) -> String {
    handcash_shell::bridge_protocol::parse_strict_https_or_loopback_url(url)
        .and_then(|u| u.host_str().map(ToString::to_string))
        .unwrap_or_else(|| "unknown".into())
}

/// Seal and deliver a BRC-29 payment notice to the recipient's BRC-33 `inbox`
/// and (independently, encrypted) to standard PeerPay `payment_inbox` (#69).
/// Retries `inbox` without inline BEEF if the peer's box returns HTTP 413, and falls back
/// to the default BRC-CLOUD messagebox if a peer-specific messagebox host fails.
/// Tracks both channels separately so neither gates the other and failures are logged and retried.
pub async fn deliver_brc29_payment_notice(
    services: &AppServices,
    sender_root: &SecretKeyBytes,
    chain: &str,
    own_ik: &str,
    notice: &StoredPeerBrc29Notice,
    atomic_beef: Option<&[u8]>,
) -> bool {
    deliver_brc29_payment_notice_with_options(
        services,
        sender_root,
        chain,
        own_ik,
        notice,
        atomic_beef,
        false,
    )
    .await
}

pub async fn deliver_brc29_payment_notice_with_options(
    services: &AppServices,
    sender_root: &SecretKeyBytes,
    chain: &str,
    own_ik: &str,
    notice: &StoredPeerBrc29Notice,
    atomic_beef: Option<&[u8]>,
    force_resend: bool,
) -> bool {
    if services.is_network_disabled() {
        return false;
    }
    let Ok(client) = crate::native_services::shared_http_client() else {
        return false;
    };
    let fallback = default_messagebox_base(services);
    let base_url = resolve_peer_messagebox_base_for_recipient(
        services,
        client,
        notice.messagebox.as_deref(),
        &notice.recipient_identity_key,
        &fallback,
    )
    .await;
    let host = url_host_label(&base_url);
    let short_tx = &notice.txid[..notice.txid.len().min(12)];

    let mut ch = if force_resend {
        NoticeChannelDelivery::default()
    } else {
        payment_receipts(services, chain, own_ik, notice)
    };

    // 1. HandCash BRC-33 `inbox` channel.
    if !ch.inbox {
        let wire = build_brc29_payment_wire_body(notice, atomic_beef);
        if let Ok(sealed) = seal_peer_message(
            sender_root,
            &notice.recipient_identity_key,
            &wire,
            &iso_utc_from_ms(now_ms()),
        ) {
            let mut code = send_message_status_inner(
                &client,
                &base_url,
                sender_root,
                &notice.recipient_identity_key,
                "inbox",
                &sealed,
                Some(notice),
            )
            .await;
            if code == Some(413) && atomic_beef.is_some() {
                let lean_wire = build_brc29_payment_wire_body(notice, None);
                if let Ok(lean_sealed) = seal_peer_message(
                    sender_root,
                    &notice.recipient_identity_key,
                    &lean_wire,
                    &iso_utc_from_ms(now_ms()),
                ) {
                    code = send_message_status_inner(
                        &client,
                        &base_url,
                        sender_root,
                        &notice.recipient_identity_key,
                        "inbox",
                        &lean_sealed,
                        Some(notice),
                    )
                    .await;
                }
            }
            let mut used_host = host.clone();
            if !code.is_some_and(|c| (200..300).contains(&c)) && base_url != fallback {
                let fb_host = url_host_label(&fallback);
                let detail = code
                    .map(|c| format!("HTTP {c}"))
                    .unwrap_or_else(|| "network/DNS error".into());
                services.host_log.append(
                    "warn",
                    "brc29-notice",
                    &format!(
                        "payment notice {short_tx} failed on peer box {host} ({detail}); retrying fallback {fb_host}"
                    ),
                );
                code = send_message_status_inner(
                    &client,
                    &fallback,
                    sender_root,
                    &notice.recipient_identity_key,
                    "inbox",
                    &sealed,
                    Some(notice),
                )
                .await;
                if code == Some(413) && atomic_beef.is_some() {
                    let lean_wire = build_brc29_payment_wire_body(notice, None);
                    if let Ok(lean_sealed) = seal_peer_message(
                        sender_root,
                        &notice.recipient_identity_key,
                        &lean_wire,
                        &iso_utc_from_ms(now_ms()),
                    ) {
                        code = send_message_status_inner(
                            &client,
                            &fallback,
                            sender_root,
                            &notice.recipient_identity_key,
                            "inbox",
                            &lean_sealed,
                            Some(notice),
                        )
                        .await;
                    }
                }
                used_host = fb_host;
            }
            if code.is_some_and(|c| (200..300).contains(&c)) {
                ch.inbox = true;
                save_notice_channel(services, chain, own_ik, &payment_receipt_key(notice), &ch);
                services.host_log.append(
                    "info",
                    "brc29-notice",
                    &format!("payment notice {short_tx} delivered to inbox via {used_host}"),
                );
            } else {
                let detail = code
                    .map(|c| format!("HTTP {c}"))
                    .unwrap_or_else(|| "network/DNS error".into());
                services.host_log.append(
                    "warn",
                    "brc29-notice",
                    &format!("payment notice {short_tx} delivery failed ({detail}) via {used_host}"),
                );
            }
        } else {
            services.host_log.append(
                "warn",
                "brc29-notice",
                &format!("payment notice {short_tx} sealing failed for inbox via {host}"),
            );
        }
    }

    // 2. Standard PeerPay `payment_inbox` channel (independent of `inbox`, encrypted).
    let peerpay_body = build_peerpay_wire_body(notice, atomic_beef);
    let peerpay_needed = peerpay_body.is_some();
    if peerpay_needed && !ch.payment_inbox {
        let deriver = handcash_primitives::keys::KeyDeriver::new(sender_root.clone());
        match encrypt_peerpay_encrypted_message(
            &deriver,
            &notice.recipient_identity_key,
            peerpay_body.as_deref().unwrap_or_default(),
        ) {
            Some(sealed_peerpay) => {
                let mut pp_code = send_message_status_inner(
                    &client,
                    &base_url,
                    sender_root,
                    &notice.recipient_identity_key,
                    "payment_inbox",
                    &sealed_peerpay,
                    Some(notice),
                )
                .await;
                let mut used_host = host.clone();
                if !pp_code.is_some_and(|c| (200..300).contains(&c)) && base_url != fallback {
                    pp_code = send_message_status_inner(
                        &client,
                        &fallback,
                        sender_root,
                        &notice.recipient_identity_key,
                        "payment_inbox",
                        &sealed_peerpay,
                        Some(notice),
                    )
                    .await;
                    used_host = url_host_label(&fallback);
                }
                if pp_code.is_some_and(|c| (200..300).contains(&c)) {
                    ch.payment_inbox = true;
                    save_notice_channel(services, chain, own_ik, &payment_receipt_key(notice), &ch);
                } else {
                    let detail = pp_code
                        .map(|c| format!("HTTP {c}"))
                        .unwrap_or_else(|| "network/DNS error".into());
                    services.host_log.append(
                        "warn",
                        "brc29-notice",
                        &format!("PeerPay payment_inbox {short_tx} delivery failed ({detail}) via {used_host}"),
                    );
                }
            }
            None => {
                services.host_log.append(
                    "warn",
                    "brc29-notice",
                    &format!("PeerPay payment_inbox {short_tx} encryption failed via {host}"),
                );
            }
        }
    }

    if let Some(status) = ch.settled_status(peerpay_needed) {
        mark_brc29_payment_notice_status(services, chain, own_ik, &notice.txid, status);
        return true;
    }
    false
}

fn journal_beef_for_txid(
    services: &AppServices,
    chain: &str,
    sender_ik: &str,
    txid: &str,
) -> Option<Vec<u8>> {
    let target = txid.trim().to_ascii_lowercase();
    crate::native_services::notice_journal_entries(services, chain, sender_ik)
        .into_iter()
        .find_map(|entry| {
            if entry.get("k").and_then(Value::as_str) != Some("owed") {
                return None;
            }
            let op = entry.get("op").and_then(Value::as_str)?.to_ascii_lowercase();
            let (op_txid, _) = op.split_once('.')?;
            if op_txid != target {
                return None;
            }
            let b64 = entry.get("beef").and_then(Value::as_str)?.trim();
            if b64.is_empty() {
                return None;
            }
            base64::engine::general_purpose::STANDARD
                .decode(b64)
                .ok()
                .filter(|b| !b.is_empty())
        })
}

/// Retry any pending or unconfirmed outbound BRC-29 payment and item notices across all locally
/// held accounts in the unlocked vault (never touching accounts held elsewhere per BRC-249),
/// including existing historical sends whose delivery was never confirmed (`delivered_at_ms`
/// missing or `notice_journal` still `owed`), with per-notice exponential backoff and logging.
pub async fn flush_pending_brc29_payment_notices(services: &AppServices) -> usize {
    flush_pending_brc29_payment_notices_with_options(services, false).await
}

pub async fn flush_pending_brc29_payment_notices_with_options(
    services: &AppServices,
    force_retry: bool,
) -> usize {
    if services.is_network_disabled() {
        return 0;
    }
    let accounts = services.list_vault_accounts();
    let (chain, held_accounts): (String, Vec<(String, String, SecretKeyBytes)>) = {
        let Ok(guard) = services.session.lock() else {
            return 0;
        };
        let Some(ref active) = *guard else {
            return 0;
        };
        let chain = active.summary.chain.clone();
        let mut seen = HashSet::new();
        let mut list = Vec::new();
        let active_held = accounts
            .iter()
            .find(|a| a.index == active.summary.account_index)
            .map(|a| a.held_here)
            .unwrap_or(true);
        if active_held {
            let ik_l = active.summary.identity_key.trim().to_ascii_lowercase();
            if seen.insert(ik_l.clone()) {
                list.push((
                    active.summary.account_id.clone(),
                    ik_l,
                    active.deriver.root_key().clone(),
                ));
            }
        }
        for acc in &accounts {
            if !acc.held_here {
                continue;
            }
            if let Ok(k) = active.vault.master.account_private_key(acc.index) {
                if let Ok(ik) = k.public_key_hex() {
                    let ik_l = ik.to_ascii_lowercase();
                    if seen.insert(ik_l.clone()) {
                        list.push((format!("{chain}:{ik_l}"), ik_l, k));
                    }
                }
            }
        }
        (chain, list)
    };
    let now = now_ms();
    let mut delivered = 0usize;
    for (account_id, account_ik, root) in held_accounts {
        let owed_entries = collect_owed_journal_outputs(services, &chain, &account_ik);
        let owed_ops: HashSet<String> = owed_entries
            .iter()
            .map(|e| format!("{}.{}", e.txid, e.vout))
            .collect();

        // Never recreate a canceled payment from its journal. A retry may
        // bypass the timer, but must retain each channel's receipt.
        let asset_meta_map = load_asset_notice_map(services, &chain, &account_ik);
        let mut bnt_ipt_txids: HashSet<String> = asset_meta_map
            .iter()
            .filter(|(_, m)| matches!(m.kind.to_ascii_lowercase().as_str(), "bnt" | "ipt"))
            .map(|(k, _)| k.trim().to_ascii_lowercase())
            .collect();
        // Also include txids marked `bnt`/`ipt` in the durable notice journal so existing
        // wallets whose `asset_notice_map` was previously overwritten to `bsv` still skip them.
        for e in &owed_entries {
            if matches!(e.asset_kind.as_deref(), Some("bnt") | Some("ipt")) {
                bnt_ipt_txids.insert(e.txid.trim().to_ascii_lowercase());
            }
        }
        let saved = load_notice_map(services, &chain, &account_ik);
        let mut covered_txids: HashSet<String> = saved.keys().cloned().collect();
        let pending: Vec<StoredPeerBrc29Notice> = saved
            .into_values()
            .filter(|n| {
                if n.status == "void" {
                    return false;
                }
                let tx_low = n.txid.trim().to_ascii_lowercase();
                if bnt_ipt_txids.contains(&tx_low) {
                    return false;
                }
                let meta = asset_meta_map.get(&tx_low);
                if meta.is_some_and(|m| m.recipient_acked_at_ms.is_some() || m.status == "acked") {
                    return false;
                }
                let op = format!("{tx_low}.{}", n.output_index);
                let unconfirmed_historical =
                    n.status != "pending" && (n.delivered_at_ms.is_none() || owed_ops.contains(&op));
                let unacked_24h = n.delivered_at_ms.is_some_and(|d| {
                    now.saturating_sub(d) >= UNACKED_AUTO_RESEND_DELAY_MS
                }) && !meta.is_some_and(|m| m.auto_resent_after_delivery);
                n.status == "pending" || unconfirmed_historical || unacked_24h
            })
            .collect();
        let pending_items: Vec<StoredPeerItemNotice> =
            load_item_notice_map(services, &chain, &account_ik)
                .into_values()
                .filter(|n| {
                    if n.status == "void" {
                        return false;
                    }
                    let tx_low = n.txid.trim().to_ascii_lowercase();
                    if bnt_ipt_txids.contains(&tx_low) {
                        return false;
                    }
                    let meta = asset_meta_map.get(&tx_low);
                    if meta.is_some_and(|m| m.recipient_acked_at_ms.is_some() || m.status == "acked") {
                        return false;
                    }
                    let any_owed = n.items.iter().any(|it| {
                        owed_ops.contains(&format!("{tx_low}.{}", it.vout))
                    });
                    let unacked_24h = n.delivered_at_ms.is_some_and(|d| {
                        now.saturating_sub(d) >= UNACKED_AUTO_RESEND_DELAY_MS
                    }) && !meta.is_some_and(|m| m.auto_resent_after_delivery);
                    n.status == "pending" || n.delivered_at_ms.is_none() || any_owed || unacked_24h
                })
                .collect();

        let pending_asset_notices: Vec<(StoredAssetNotice, bool)> =
            load_asset_notice_map(services, &chain, &account_ik)
                .into_values()
                .filter_map(|n| {
                    if n.wire_body.is_none() || n.status == "void" || n.status == "acked" || n.recipient_acked_at_ms.is_some() {
                        return None;
                    }
                    if n.status == "pending" || n.delivered_at_ms.is_none() {
                        let due = n.next_retry_at_ms.map(|t| now >= t).unwrap_or(true);
                        if force_retry || due {
                            return Some((n, false));
                        }
                        return None;
                    }
                    // Once HTTP 2xx succeeded without recipient ACK, allow at most ONE gentle
                    // auto-resend after 24 h so legacy wallets that don't emit receipts aren't spammed.
                    // Honor durable backoff if a previous auto-resend attempt failed.
                    if !n.auto_resent_after_delivery {
                        if let Some(del_ms) = n.delivered_at_ms {
                            if now.saturating_sub(del_ms) >= UNACKED_AUTO_RESEND_DELAY_MS {
                                let due = n.next_retry_at_ms.map(|t| now >= t).unwrap_or(true);
                                if force_retry || due {
                                    return Some((n, true));
                                }
                            }
                        }
                    }
                    None
                })
                .collect();
        for (asset_notice, mark_auto_resent) in pending_asset_notices {
            if deliver_stored_asset_notice(
                services,
                &root,
                &chain,
                &account_ik,
                &asset_notice,
                mark_auto_resent,
            )
            .await
            {
                delivered += 1;
            }
        }

        // Group any remaining unsettled `owed` journal entries whose txid is not in either map.
        for n in &pending_items {
            covered_txids.insert(n.txid.trim().to_ascii_lowercase());
        }
        let mut orphan_journal_by_txid: std::collections::BTreeMap<String, Vec<JournalOwedOutput>> =
            std::collections::BTreeMap::new();
        for e in owed_entries {
            // BNT/IPT transfers use `bnt holder`/`ipt holder` derivation and are owned by
            // `asset_notice_map` (`bnt`/`ipt` boxes); never emit bogus BRC-29 payment notices for them.
            if matches!(e.asset_kind.as_deref(), Some("bnt") | Some("ipt"))
                || bnt_ipt_txids.contains(&e.txid)
            {
                continue;
            }
            if !covered_txids.contains(&e.txid) {
                orphan_journal_by_txid
                    .entry(e.txid.clone())
                    .or_default()
                    .push(e);
            }
        }

        if pending.is_empty() && pending_items.is_empty() && orphan_journal_by_txid.is_empty() {
            continue;
        }
        let mut txids: Vec<String> = pending.iter().map(|n| n.txid.clone()).collect();
        for n in &pending_items {
            if !txids.contains(&n.txid) {
                txids.push(n.txid.clone());
            }
        }
        for txid in orphan_journal_by_txid.keys() {
            if !txids.contains(txid) {
                txids.push(txid.clone());
            }
        }
        let lifecycle = services
            .engine
            .read_tx_lifecycle_map_for_account(&account_id, &txids)
            .unwrap_or_default();
        for notice in pending {
            if let Some(lc) = lifecycle.get(&notice.txid) {
                if handcash_net::is_permanent_rejection_reason(
                    &lc.status,
                    lc.failure_reason.as_deref(),
                ) {
                    mark_brc29_payment_notice_status(
                        services,
                        &chain,
                        &account_ik,
                        &notice.txid,
                        "void",
                    );
                    crate::native_services::settle_journal_notice(
                        services,
                        &chain,
                        &account_ik,
                        &notice.txid,
                        notice.output_index,
                    );
                    clear_brc29_retry_backoff(&chain, &account_ik, "pay", &notice.txid);
                    continue;
                }
            }
            if !force_retry && !brc29_retry_due(&chain, &account_ik, "pay", &notice.txid, now) {
                continue;
            }
            let beef = services
                .engine
                .get_tx_source_bytes_for_account(&account_id, &notice.txid)
                .ok()
                .flatten()
                .filter(|(k, _)| k == "beef")
                .and_then(|(_, bytes)| notice_atomic_beef(&notice.txid, bytes))
                .or_else(|| {
                    journal_beef_for_txid(services, &chain, &account_ik, &notice.txid)
                        .and_then(|bytes| notice_atomic_beef(&notice.txid, bytes))
                });
            if notice.status == "inbox_only" && beef.is_none() {
                continue;
            }
            if deliver_brc29_payment_notice(
                services,
                &root,
                &chain,
                &account_ik,
                &notice,
                beef.as_deref(),
            )
            .await
            {
                crate::native_services::settle_journal_notice(
                    services,
                    &chain,
                    &account_ik,
                    &notice.txid,
                    notice.output_index,
                );
                record_asset_notice_delivered(services, &chain, &account_ik, &notice.txid, force_retry);
                clear_brc29_retry_backoff(&chain, &account_ik, "pay", &notice.txid);
                delivered += 1;
            } else {
                let (attempts, delay_ms) =
                    record_brc29_retry_failure(&chain, &account_ik, "pay", &notice.txid, now);
                let _ = record_asset_notice_failure(services, &chain, &account_ik, &notice.txid, "messagebox delivery failed", now);
                services.host_log.append(
                    "warn",
                    "brc29-notice",
                    &format!(
                        "payment notice {} retry #{attempts} deferred; next attempt in {}s",
                        &notice.txid[..notice.txid.len().min(12)],
                        delay_ms / 1000
                    ),
                );
            }
        }
        for notice in pending_items {
            if let Some(lc) = lifecycle.get(&notice.txid) {
                if handcash_net::is_permanent_rejection_reason(
                    &lc.status,
                    lc.failure_reason.as_deref(),
                ) {
                    mark_brc29_item_notice_status(
                        services,
                        &chain,
                        &account_ik,
                        &notice.txid,
                        "void",
                    );
                    for item_out in &notice.items {
                        crate::native_services::settle_journal_notice(
                            services,
                            &chain,
                            &account_ik,
                            &notice.txid,
                            item_out.vout,
                        );
                    }
                    clear_brc29_retry_backoff(&chain, &account_ik, "item", &notice.txid);
                    continue;
                }
            }
            if !force_retry && !brc29_retry_due(&chain, &account_ik, "item", &notice.txid, now) {
                continue;
            }
            let beef = services
                .engine
                .get_tx_source_bytes_for_account(&account_id, &notice.txid)
                .ok()
                .flatten()
                .filter(|(k, _)| k == "beef")
                .map(|(_, b)| b)
                .or_else(|| journal_beef_for_txid(services, &chain, &account_ik, &notice.txid));
            if deliver_brc29_item_notice(
                services,
                &root,
                &chain,
                &account_ik,
                &notice,
                beef.as_deref(),
            )
            .await
            {
                for item_out in &notice.items {
                    crate::native_services::settle_journal_notice(
                        services,
                        &chain,
                        &account_ik,
                        &notice.txid,
                        item_out.vout,
                    );
                }
                clear_brc29_retry_backoff(&chain, &account_ik, "item", &notice.txid);
                record_asset_notice_delivered(services, &chain, &account_ik, &notice.txid, notice.delivered_at_ms.is_some());
                delivered += 1;
            } else {
                let (attempts, delay_ms) =
                    record_brc29_retry_failure(&chain, &account_ik, "item", &notice.txid, now);
                let _ = record_asset_notice_failure(services, &chain, &account_ik, &notice.txid, "messagebox delivery failed", now);
                services.host_log.append(
                    "warn",
                    "brc29-notice",
                    &format!(
                        "item notice {} retry #{attempts} deferred; next attempt in {}s",
                        &notice.txid[..notice.txid.len().min(12)],
                        delay_ms / 1000
                    ),
                );
            }
        }
        for (txid, entries) in orphan_journal_by_txid {
            if let Some(lc) = lifecycle.get(&txid) {
                if handcash_net::is_permanent_rejection_reason(
                    &lc.status,
                    lc.failure_reason.as_deref(),
                ) {
                    for e in &entries {
                        crate::native_services::settle_journal_notice(
                            services,
                            &chain,
                            &account_ik,
                            &txid,
                            e.vout,
                        );
                    }
                    clear_brc29_retry_backoff(&chain, &account_ik, "journal", &txid);
                    continue;
                }
            }
            if !force_retry && !brc29_retry_due(&chain, &account_ik, "journal", &txid, now) {
                continue;
            }
            let beef = services
                .engine
                .get_tx_source_bytes_for_account(&account_id, &txid)
                .ok()
                .flatten()
                .filter(|(k, _)| k == "beef")
                .map(|(_, b)| b)
                .or_else(|| entries.iter().find_map(|e| e.beef_bytes.clone()));
            let is_items = entries
                .iter()
                .all(|e| e.asset_kind.as_deref() == Some("1sat") || (e.asset_kind.is_none() && e.satoshis == 1));
            if is_items {
                let payee = entries[0].payee.clone();
                let items: Vec<StoredPeerItemOutput> = entries
                    .iter()
                    .map(|e| StoredPeerItemOutput {
                        vout: e.vout,
                        name: "Collectable".into(),
                        origin: format!("{txid}_{}", e.vout),
                        derivation_prefix: e.prefix.clone(),
                        derivation_suffix: e.suffix.clone(),
                        collection_id: None,
                        provenance: None,
                    })
                    .collect();
                let notice = StoredPeerItemNotice {
                    txid: txid.clone(),
                    recipient_identity_key: payee,
                    messagebox: None,
                    items,
                    status: "pending".into(),
                    created_at_ms: now,
                    delivered_at_ms: None,
                };
                if deliver_brc29_item_notice(
                    services,
                    &root,
                    &chain,
                    &account_ik,
                    &notice,
                    beef.as_deref(),
                )
                .await
                {
                    save_brc29_item_notice(services, &chain, &account_ik, notice);
                    mark_brc29_item_notice_status(services, &chain, &account_ik, &txid, "delivered");
                    for e in &entries {
                        crate::native_services::settle_journal_notice(
                            services,
                            &chain,
                            &account_ik,
                            &txid,
                            e.vout,
                        );
                    }
                    clear_brc29_retry_backoff(&chain, &account_ik, "journal", &txid);
                    delivered += 1;
                } else {
                    let (attempts, delay_ms) =
                        record_brc29_retry_failure(&chain, &account_ik, "journal", &txid, now);
                    services.host_log.append(
                        "warn",
                        "brc29-notice",
                        &format!(
                            "journal item notice {} retry #{attempts} deferred; next attempt in {}s",
                            &txid[..txid.len().min(12)],
                            delay_ms / 1000
                        ),
                    );
                }
            } else {
                let beef = beef.and_then(|bytes| notice_atomic_beef(&txid, bytes)).or_else(|| {
                    entries.iter().find_map(|e| notice_atomic_beef(&txid, e.beef_bytes.clone()?))
                });
                let mut all_ok = true;
                for e in &entries {
                    let notice = StoredPeerBrc29Notice {
                        txid: txid.clone(),
                        output_index: e.vout,
                        satoshis: e.satoshis,
                        recipient_identity_key: e.payee.clone(),
                        derivation_prefix: e.prefix.clone(),
                        derivation_suffix: e.suffix.clone(),
                        messagebox: None,
                        memo: String::new(),
                        status: "pending".into(),
                        created_at_ms: now,
                        delivered_at_ms: None,
                    };
                    if deliver_brc29_payment_notice(
                        services,
                        &root,
                        &chain,
                        &account_ik,
                        &notice,
                        beef.as_deref(),
                    )
                    .await
                    {
                        // The notice map is keyed by txid. Do not record one
                        // output as the whole transaction for a multi-payee send.
                        if entries.len() == 1 {
                            let ch = payment_receipts(services, &chain, &account_ik, &notice);
                            let status = if ch.payment_inbox { "delivered" } else { "inbox_only" };
                            save_brc29_payment_notice(services, &chain, &account_ik, notice);
                            mark_brc29_payment_notice_status(services, &chain, &account_ik, &txid, status);
                        }
                        crate::native_services::settle_journal_notice(
                            services,
                            &chain,
                            &account_ik,
                            &txid,
                            e.vout,
                        );
                        delivered += 1;
                    } else {
                        all_ok = false;
                    }
                }
                if all_ok {
                    clear_brc29_retry_backoff(&chain, &account_ik, "journal", &txid);
                } else {
                    let (attempts, delay_ms) =
                        record_brc29_retry_failure(&chain, &account_ik, "journal", &txid, now);
                    services.host_log.append(
                        "warn",
                        "brc29-notice",
                        &format!(
                            "journal payment notice {} retry #{attempts} deferred; next attempt in {}s",
                            &txid[..txid.len().min(12)],
                            delay_ms / 1000
                        ),
                    );
                }
            }
        }
    }
    delivered
}

/// Ingest any pending BRC-29 payment or collectable notices stored locally by
/// sibling accounts in the same vault that are addressed to the active locally-held
/// account. Never signs with or mutates accounts held elsewhere (BRC-249).
pub async fn ingest_same_vault_pending_brc29_notices(services: &AppServices) -> usize {
    ingest_same_vault_pending_brc29_notices_with_options(services, false).await
}

/// Same-vault local BRC-29 notice ingest. When `include_unrejected_voids` is true
/// (manual sync/heal), also retries notices previously marked `void` whose sender
/// transaction lifecycle is not permanently rejected.
pub async fn ingest_same_vault_pending_brc29_notices_with_options(
    services: &AppServices,
    include_unrejected_voids: bool,
) -> usize {
    let (summary, deriver) = {
        let Ok(guard) = services.session.lock() else {
            return 0;
        };
        let Some(ref active) = *guard else {
            return 0;
        };
        (active.summary.clone(), active.deriver.clone())
    };
    let accounts = services.list_vault_accounts();
    let active_held = accounts
        .iter()
        .find(|a| a.index == summary.account_index)
        .map(|a| a.held_here)
        .unwrap_or(true);
    if !active_held {
        return 0;
    }
    let active_ik = summary.identity_key.trim().to_ascii_lowercase();
    let broadcast_unconfirmed = !services.is_network_disabled();
    let mut ingested = 0usize;

    for sibling in &accounts {
        let sibling_ik = sibling.identity_key.trim().to_ascii_lowercase();
        if sibling_ik.is_empty() || sibling_ik == active_ik {
            continue;
        }
        let sibling_held = sibling.held_here;
        let sibling_account_id = format!("{}:{sibling_ik}", summary.chain);

        let sibling_journal_entries = crate::native_services::notice_journal_entries(
            services,
            &summary.chain,
            &sibling_ik,
        );
        let mut sibling_bnt_ipt_txids: HashSet<String> =
            load_asset_notice_map(services, &summary.chain, &sibling_ik)
                .into_iter()
                .filter(|(_, m)| matches!(m.kind.to_ascii_lowercase().as_str(), "bnt" | "ipt"))
                .map(|(k, _)| k.trim().to_ascii_lowercase())
                .collect();
        for entry in &sibling_journal_entries {
            if matches!(
                entry
                    .get("assetKind")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_ascii_lowercase())
                    .as_deref(),
                Some("bnt") | Some("ipt")
            ) {
                if let Some(txid) = entry
                    .get("op")
                    .and_then(Value::as_str)
                    .and_then(|op| op.split_once('.'))
                    .map(|(t, _)| t.trim().to_ascii_lowercase())
                {
                    sibling_bnt_ipt_txids.insert(txid);
                }
            }
        }

        // 1. Payment notices saved in sibling's local durable notice map.
        //    Reading local durable notices/tx blobs is strictly read-only; mutations
        //    (status/journal updates) are gated on `sibling_held` per BRC-249.
        let payment_notices: Vec<StoredPeerBrc29Notice> =
            load_notice_map(services, &summary.chain, &sibling_ik)
                .into_values()
                .filter(|n| {
                    let tx_low = n.txid.trim().to_ascii_lowercase();
                    !sibling_bnt_ipt_txids.contains(&tx_low)
                        && (n.status != "void" || include_unrejected_voids)
                        && n.recipient_identity_key
                            .trim()
                            .eq_ignore_ascii_case(&active_ik)
                })
                .collect();
        let mut seen_payment_txids: HashSet<String> = HashSet::new();
        if !payment_notices.is_empty() {
            let txids: Vec<String> = payment_notices.iter().map(|n| n.txid.clone()).collect();
            let lifecycle = services
                .engine
                .read_tx_lifecycle_map_for_account(&sibling_account_id, &txids)
                .unwrap_or_default();
            for notice in payment_notices {
                seen_payment_txids.insert(notice.txid.to_ascii_lowercase());
                if let Some(lc) = lifecycle.get(&notice.txid) {
                    if handcash_net::is_permanent_rejection_reason(
                        &lc.status,
                        lc.failure_reason.as_deref(),
                    ) {
                        if sibling_held && notice.status != "void" {
                            mark_brc29_payment_notice_status(
                                services,
                                &summary.chain,
                                &sibling_ik,
                                &notice.txid,
                                "void",
                            );
                            crate::native_services::settle_journal_notice(
                                services,
                                &summary.chain,
                                &sibling_ik,
                                &notice.txid,
                                notice.output_index,
                            );
                        }
                        continue;
                    }
                }
                let beef_bytes = services
                    .engine
                    .get_tx_source_bytes_for_account(&sibling_account_id, &notice.txid)
                    .ok()
                    .flatten()
                    .map(|(_, b)| b)
                    .or_else(|| {
                        journal_beef_for_txid(services, &summary.chain, &sibling_ik, &notice.txid)
                    });
                let payment = InboundBrc29Payment {
                    txid: notice.txid.clone(),
                    satoshis: (notice.satoshis > 0).then_some(notice.satoshis),
                    derivation_prefix: notice.derivation_prefix.clone(),
                    derivation_suffix: notice.derivation_suffix.clone(),
                    output_index: notice.output_index,
                    beef_bytes,
                    memo: (!notice.memo.trim().is_empty()).then(|| notice.memo.clone()),
                };
                match ingest_inbound_brc29_payment(
                    services,
                    &summary,
                    &deriver,
                    &sibling_ik,
                    &payment,
                    broadcast_unconfirmed,
                )
                .await
                {
                    Ok(newly_added) => {
                        if newly_added {
                            ingested += 1;
                        }
                        if sibling_held {
                            if matches!(notice.status.as_str(), "pending" | "inbox_only" | "void") {
                                mark_brc29_payment_notice_status(
                                    services,
                                    &summary.chain,
                                    &sibling_ik,
                                    &notice.txid,
                                    "delivered",
                                );
                            }
                            crate::native_services::settle_journal_notice(
                                services,
                                &summary.chain,
                                &sibling_ik,
                                &notice.txid,
                                notice.output_index,
                            );
                        }
                    }
                    Err(e) if e.starts_with("PERMANENT_REJECTED:") => {
                        if sibling_held {
                            mark_brc29_payment_notice_status(
                                services,
                                &summary.chain,
                                &sibling_ik,
                                &notice.txid,
                                "void",
                            );
                            crate::native_services::settle_journal_notice(
                                services,
                                &summary.chain,
                                &sibling_ik,
                                &notice.txid,
                                notice.output_index,
                            );
                        }
                    }
                    Err(e) => {
                        services.host_log.append(
                            "warn",
                            "brc29-ingest",
                            &format!(
                                "same-vault payment notice {} deferred for a{}: {e}",
                                &notice.txid[..notice.txid.len().min(12)],
                                summary.account_index
                            ),
                        );
                    }
                }
            }
        }

        // 2. Owed entries in sibling's durable notice journal not already covered above.
        for entry in sibling_journal_entries {
            if entry.get("k").and_then(Value::as_str) != Some("owed") {
                continue;
            }
            if matches!(
                entry
                    .get("assetKind")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_ascii_lowercase())
                    .as_deref(),
                Some("bnt") | Some("ipt")
            ) {
                continue;
            }
            let Some(payee) = entry.get("payee").and_then(Value::as_str) else {
                continue;
            };
            if !payee.trim().eq_ignore_ascii_case(&active_ik) {
                continue;
            }
            let Some(op) = entry.get("op").and_then(Value::as_str) else {
                continue;
            };
            let Some((raw_txid, raw_vout)) = op.split_once('.') else {
                continue;
            };
            let txid = raw_txid.trim().to_ascii_lowercase();
            let Ok(output_index) = raw_vout.trim().parse::<u32>() else {
                continue;
            };
            if seen_payment_txids.contains(&txid) || sibling_bnt_ipt_txids.contains(&txid) {
                continue;
            }
            let Some(prefix) = entry
                .get("prefix")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let Some(suffix) = entry
                .get("suffix")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let satoshis = entry.get("sats").and_then(Value::as_u64).filter(|&s| s > 0);
            let beef_bytes = entry
                .get("beef")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .and_then(|b64| base64::engine::general_purpose::STANDARD.decode(b64).ok())
                .filter(|b| !b.is_empty())
                .or_else(|| {
                    services
                        .engine
                        .get_tx_source_bytes_for_account(&sibling_account_id, &txid)
                        .ok()
                        .flatten()
                        .map(|(_, b)| b)
                });
            let payment = InboundBrc29Payment {
                txid: txid.clone(),
                satoshis,
                derivation_prefix: prefix.to_string(),
                derivation_suffix: suffix.to_string(),
                output_index,
                beef_bytes,
                memo: None,
            };
            match ingest_inbound_brc29_payment(
                services,
                &summary,
                &deriver,
                &sibling_ik,
                &payment,
                broadcast_unconfirmed,
            )
            .await
            {
                Ok(newly_added) => {
                    if newly_added {
                        ingested += 1;
                    }
                    if sibling_held {
                        crate::native_services::settle_journal_notice(
                            services,
                            &summary.chain,
                            &sibling_ik,
                            &txid,
                            output_index,
                        );
                    }
                }
                Err(e) if e.starts_with("PERMANENT_REJECTED:") => {
                    if sibling_held {
                        crate::native_services::settle_journal_notice(
                            services,
                            &summary.chain,
                            &sibling_ik,
                            &txid,
                            output_index,
                        );
                    }
                }
                Err(e) => {
                    services.host_log.append(
                        "warn",
                        "brc29-ingest",
                        &format!(
                            "same-vault owed notice {} deferred for a{}: {e}",
                            &txid[..txid.len().min(12)],
                            summary.account_index
                        ),
                    );
                }
            }
        }

        // 3. Collectable item notices saved in sibling's local durable item notice map.
        let item_notices: Vec<StoredPeerItemNotice> =
            load_item_notice_map(services, &summary.chain, &sibling_ik)
                .into_values()
                .filter(|n| {
                    (n.status != "void" || include_unrejected_voids)
                        && n.recipient_identity_key
                            .trim()
                            .eq_ignore_ascii_case(&active_ik)
                })
                .collect();
        for notice in item_notices {
            let beef_bytes = services
                .engine
                .get_tx_source_bytes_for_account(&sibling_account_id, &notice.txid)
                .ok()
                .flatten()
                .map(|(_, b)| b);
            let transfer = InboundBrc29ItemTransfer {
                txid: notice.txid.clone(),
                sender_identity_key: Some(sibling_ik.clone()),
                outputs: notice
                    .items
                    .iter()
                    .map(|it| InboundBrc29ItemOutput {
                        vout: it.vout,
                        name: it.name.clone(),
                        origin: it.origin.clone(),
                        derivation_prefix: it.derivation_prefix.clone(),
                        derivation_suffix: it.derivation_suffix.clone(),
                    })
                    .collect(),
                beef_bytes,
            };
            match ingest_inbound_brc29_item(
                services,
                &summary,
                &deriver,
                &sibling_ik,
                &transfer,
                broadcast_unconfirmed,
            )
            .await
            {
                Ok(newly_added) => {
                    ingested += newly_added;
                    if sibling_held && (notice.status == "pending" || notice.status == "void") {
                        mark_brc29_item_notice_status(
                            services,
                            &summary.chain,
                            &sibling_ik,
                            &notice.txid,
                            "delivered",
                        );
                    }
                }
                Err(e) if e.starts_with("PERMANENT_REJECTED:") => {
                    if sibling_held {
                        mark_brc29_item_notice_status(
                            services,
                            &summary.chain,
                            &sibling_ik,
                            &notice.txid,
                            "void",
                        );
                    }
                }
                Err(_) => {}
            }
        }
    }

    if ingested > 0 {
        if let Ok(bal) = services
            .engine
            .read_balance(&summary.account_id, summary.generation)
            .await
        {
            services.persist_last_trusted_balance(&summary, bal.displayed_sats);
        }
        services.bump_patch();
    }
    ingested
}

/// Classify whether a `validate_incoming_beef` / `validate_incoming_raw_tx` error is a
/// permanent cryptographic/structural/rejection failure (safe to ACK/void) versus a
/// transient error (missing header, missing parent while offline, stale generation, I/O)
/// that must stay un-ACKed and retry on the next poll/sync/heal.
fn is_permanent_spv_validation_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    if lower.contains("missing verified header")
        || (lower.contains("header") && lower.contains("missing"))
        || lower.contains("missing tx ")
        || lower.contains("missing transaction body")
        || lower.contains("missing parent")
        || lower.contains("txid-only stub")
        || lower.contains("unconfirmed")
        || lower.contains("not broadcast")
        || lower.contains("not yet confirmed")
        || lower.contains("stale generation")
        || lower.contains("stale account generation")
        || lower.contains("no active account")
        || lower.contains("storage error")
        || lower.contains("timeout")
        || lower.contains("rate-limit")
        || lower.contains("network")
    {
        return false;
    }
    lower.contains("rejected")
        || lower.contains("invalidated")
        || lower.contains("abandoned")
        || lower.contains("signature")
        || lower.contains("bip-143")
        || lower.contains("sighash")
        || lower.contains("merkle")
        || lower.contains("spoofed")
        || lower.contains("exceed")
        || lower.contains("conservation")
        || lower.contains("does not match")
        || lower.contains("mismatches")
        || lower.contains("non-final")
        || lower.contains("cycle detected")
        || lower.contains("duplicate input")
        || lower.contains("invalid beef")
        || lower.contains("invalid raw transaction")
        || lower.contains("invalid bump")
}

fn map_spv_validation_err(err: impl std::fmt::Display) -> String {
    let msg = err.to_string();
    if is_permanent_spv_validation_error(&msg) {
        format!("PERMANENT_REJECTED: {msg}")
    } else {
        msg
    }
}

/// Verify and internalize a single inbound BRC-29 payment into the active account's engine.
/// Fails closed if the locking script does not match the BRC-29 derived pubkey or if the
/// unconfirmed transaction is permanently rejected by the network.
pub async fn ingest_inbound_brc29_payment(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    sender_ik: &str,
    payment: &InboundBrc29Payment,
    broadcast_unconfirmed: bool,
) -> Result<bool, String> {
    let sender_norm = normalize_issuer_identity_key(sender_ik)
        .ok_or_else(|| "Invalid sender identity key".to_string())?;
    let key_id = format!("{} {}", payment.derivation_prefix, payment.derivation_suffix);
    let derived_pub = deriver
        .derive_public_key(
            handcash_engine::send::BRC29_PROTOCOL,
            &key_id,
            Counterparty::PublicKeyHex(sender_norm.clone()),
            true,
        )
        .map_err(|e| format!("BRC-29 key derivation failed: {e}"))?;
    let expected_script =
        handcash_bitcoin::signer::p2pkh_locking_script_from_pubkey(&derived_pub);

    let source_bytes = if let Some(ref b) = payment.beef_bytes {
        b.clone()
    } else {
        match services
            .engine
            .fetch_tx_bytes_for_ingest(&summary.account_id, summary.generation, &payment.txid)
            .await
            .map_err(|e| e.to_string())?
        {
            Some((_, bytes)) => bytes,
            None => return Err("Transaction body unavailable for inbound payment".into()),
        }
    };

    let (parsed_tx, source_bytes, is_beef, is_confirmed) =
        if let Ok(mut beef) = handcash_bitcoin::beef::Beef::from_bytes(&source_bytes) {
            let Some(tx) = beef.find_tx(&payment.txid).cloned() else {
                return Err("BEEF does not contain announced payment txid".into());
            };
            beef.link_matching_bumps();
            let confirmed = beef.has_matching_bump(&payment.txid);
            // Providers like GorillaPool/WhatsOnChain return standard BRC-62 BEEF without
            // the AtomicBEEF prefix; normalize to AtomicBEEF for `payment.txid` before SPV
            // validation and storage so lean notices never fail as non-atomic.
            let normalized = if beef.atomic_txid.is_none() {
                beef.to_atomic_bytes(&payment.txid)
                    .map_err(|e| format!("AtomicBEEF wrap failed: {e}"))?
            } else {
                source_bytes
            };
            (tx, normalized, true, confirmed)
        } else if let Ok(tx) = handcash_bitcoin::tx::Transaction::from_bytes(&source_bytes) {
            let actual_txid = tx.txid_hex().map_err(|e| format!("txid hash failed: {e}"))?;
            if !actual_txid.eq_ignore_ascii_case(&payment.txid) {
                return Err("Raw tx hash does not match announced txid".into());
            }
            (tx, source_bytes, false, false)
        } else {
            return Err("Invalid transaction payload in payment notice".into());
        };

    let matched = parsed_tx
        .outputs
        .get(payment.output_index as usize)
        .filter(|o| o.locking_script == expected_script && o.satoshis > 0)
        .map(|o| (payment.output_index, o.satoshis))
        .or_else(|| {
            parsed_tx
                .outputs
                .iter()
                .enumerate()
                .find(|(_, o)| o.locking_script == expected_script && o.satoshis > 0)
                .map(|(idx, o)| (idx as u32, o.satoshis))
        });
    let Some((vout, satoshis)) = matched else {
        if parsed_tx
            .txid_hex()
            .is_ok_and(|h| h.eq_ignore_ascii_case(&payment.txid))
        {
            return Err("PERMANENT_REJECTED: No output in transaction matches derived BRC-29 script".into());
        }
        return Err("No output in transaction matches derived BRC-29 script".into());
    };

    let outpoint = format!("{}.{vout}", payment.txid);
    if !services
        .engine
        .get_utxos_by_outpoints(&summary.account_id, summary.generation, &[outpoint.clone()])
        .map_err(|e| e.to_string())?
        .is_empty()
    {
        return Ok(false);
    }

    if is_beef {
        services
            .engine
            .validate_incoming_beef(&summary.account_id, summary.generation, &source_bytes)
            .map_err(map_spv_validation_err)?;
    } else {
        services
            .engine
            .validate_incoming_raw_tx(&summary.account_id, summary.generation, &source_bytes)
            .map_err(map_spv_validation_err)?;
    }

    if !is_confirmed && is_beef && broadcast_unconfirmed {
        if let Ok(handcash_net::BroadcastVerdict::ProvenRejected { reason, .. }) = services
            .engine
            .broadcast_beef_bytes(&summary.account_id, summary.generation, &source_bytes)
            .await
        {
            if !handcash_net::is_transient_arcade_reason(&reason) {
                return Err(format!("PERMANENT_REJECTED: {reason}"));
            }
        }
    }

    if is_beef {
        services
            .engine
            .compact_and_store_internalized_beef(
                &summary.account_id,
                summary.generation,
                payment.txid.clone(),
                source_bytes,
            )
            .await
            .map_err(|e| e.to_string())?;
    } else {
        services
            .engine
            .upsert_tx_blob(
                &summary.account_id,
                summary.generation,
                payment.txid.clone(),
                "raw_tx".into(),
                source_bytes,
            )
            .await
            .map_err(|e| e.to_string())?;
    }

    let is_self_sender = sender_norm == summary.identity_key.trim().to_ascii_lowercase();
    let provenance = if is_self_sender {
        "identity_rooted"
    } else {
        "unexposed_counterparty"
    };
    let privacy_context = if is_self_sender {
        "identity_self".to_string()
    } else {
        format!("counterparty:{sender_norm}")
    };
    let deriv_json = json!({
        "protocol": "wallet payment",
        "derivationPrefix": payment.derivation_prefix,
        "derivationSuffix": payment.derivation_suffix,
        "senderIdentityKey": sender_norm,
        "hygieneTier": "tier1_counterparty_hash_locked",
        "provenance": provenance,
        "privacyContext": privacy_context,
    })
    .to_string();
    let utxo = handcash_storage::UtxoRecord {
        outpoint: outpoint.clone(),
        txid: payment.txid.clone(),
        vout,
        satoshis,
        basket: "default".into(),
        state: handcash_storage::UtxoState::Spendable,
        is_change: true,
        derivation_json: Some(deriv_json),
        script_blob_hash: None,
        spent_by_txid: None,
    };
    services
        .engine
        .upsert_utxo_with_script(
            &summary.account_id,
            summary.generation,
            utxo,
            Some(expected_script.clone()),
        )
        .await
        .map_err(|e| e.to_string())?;
    if let Some(pkh) = handcash_storage::pub_key_hash_hex_from_p2pkh(&expected_script) {
        if let Ok(key_state) = services.engine.record_incoming_key_funding(
            &summary.account_id,
            summary.generation,
            &pkh,
            "tier1_counterparty_hash_locked",
            provenance,
            Some("brc29_inbox"),
            Some(&privacy_context),
        ) {
            let policy = handcash_engine::BillPolicy::default();
            if key_state == "exposed" && satoshis < policy.dust_threshold_sats {
                let _ = services.engine.quarantine_utxo(
                    &summary.account_id,
                    summary.generation,
                    &outpoint,
                );
            }
        }
    }
    let title = payment
        .memo
        .clone()
        .unwrap_or_else(|| format!("Received {satoshis} sats"));
    let _ = services
        .engine
        .record_received_activity_if_missing(
            &summary.account_id,
            summary.generation,
            payment.txid.clone(),
            satoshis,
            title,
            Some(sender_norm),
            is_confirmed,
        )
        .await;
    Ok(true)
}

/// Poll `inbox` for the active locally held account and ingest any verified BRC-29
/// payments (`pay-sent` / `tip`). Checks local same-vault pending notices from
/// sibling accounts first (works even offline), then polls the remote
/// messagebox. Never ACKs a payment until ingest succeeds (or is permanently rejected).
pub async fn poll_active_account_brc29_inbox(services: &AppServices) -> usize {
    poll_active_account_brc29_inbox_with_options(services, false).await
}

pub async fn poll_active_account_brc29_inbox_with_options(
    services: &AppServices,
    include_unrejected_voids: bool,
) -> usize {
    poll_active_account_brc29_inbox_inner(services, include_unrejected_voids, true).await
}

async fn poll_active_account_brc29_inbox_inner(
    services: &AppServices,
    include_unrejected_voids: bool,
    broadcast_unconfirmed: bool,
) -> usize {
    let mut ingested =
        ingest_same_vault_pending_brc29_notices_with_options(services, include_unrejected_voids)
            .await;
    if services.is_network_disabled() {
        return ingested;
    }
    let (summary, deriver) = {
        let Ok(guard) = services.session.lock() else {
            return ingested;
        };
        let Some(ref active) = *guard else {
            return ingested;
        };
        (active.summary.clone(), active.deriver.clone())
    };
    let accounts = services.list_vault_accounts();
    let held_here = accounts
        .iter()
        .find(|a| a.index == summary.account_index)
        .map(|a| a.held_here)
        .unwrap_or(true);
    if !held_here {
        return ingested;
    }
    let base_url = default_messagebox_base(services);
    let Ok(client) = crate::native_services::shared_http_client() else {
        return ingested;
    };
    let root = deriver.root_key();
    let mut known_peers: HashSet<String> = accounts
        .iter()
        .map(|a| a.identity_key.trim().to_ascii_lowercase())
        .filter(|ik| !ik.is_empty())
        .collect();
    for friend in services.list_friends() {
        let norm = friend.identity_key.trim().to_ascii_lowercase();
        if !norm.is_empty() {
            known_peers.insert(norm);
        }
    }
    let mut replied_peers: HashSet<String> = HashSet::new();
    let mut remote_ingested = 0usize;
    // Drain up to MAX_INBOX_DRAIN_PAGES pages so older identity-card control messages
    // can never head-of-line block newer BRC-29 payments past BRC-CLOUD's LIMIT 100.
    for _page in 0..MAX_INBOX_DRAIN_PAGES {
        let Some(messages) = list_messages(&client, &base_url, root, "inbox").await else {
            break;
        };
        if messages.is_empty() {
            break;
        }
        let mut ack_ids: Vec<String> = Vec::new();
        for m in messages {
            let msg_id = m.get("messageId").and_then(|v| {
                v.as_str()
                    .map(ToString::to_string)
                    .or_else(|| v.as_i64().map(|n| n.to_string()))
            });
            let Some(body) = m.get("body").and_then(Value::as_str) else {
                continue;
            };
            let Some(sender) = listed_sender(&m) else {
                continue;
            };
            let Some((inner, _sealed)) = open_peer_message(root, body, Some(&sender)) else {
                continue;
            };
            if inner == IDENTITY_CARD_REQUEST {
                if known_peers.contains(&sender) && replied_peers.insert(sender.clone()) {
                    if let Some(card) = build_account_identity_card_v2(
                        services,
                        root,
                        &summary.chain,
                        summary.account_index,
                    ) {
                        let wire = format!("{IDENTITY_CARD_PREFIX}{card}");
                        if let Ok(sealed) = seal_peer_message(
                            root,
                            &sender,
                            &wire,
                            &iso_utc_from_ms(now_ms()),
                        ) {
                            let _ = send_message(&client, &base_url, root, &sender, "inbox", &sealed).await;
                        }
                    }
                }
                if let Some(id) = msg_id {
                    ack_ids.push(id);
                }
                continue;
            }
            if let Some(card_json) = inner.strip_prefix(IDENTITY_CARD_PREFIX) {
                if inner.len() <= MAX_CARD_WIRE_CHARS {
                    if let Ok(card_val) = serde_json::from_str::<Value>(card_json) {
                        let _ = ingest_identity_card(services, &summary.chain, &card_val, Some(&sender));
                    }
                }
                if let Some(id) = msg_id {
                    ack_ids.push(id);
                }
                continue;
            }
            if let Some((acked_txid, _kind)) = parse_delivery_receipt(&inner) {
                if record_asset_notice_acked(
                    services,
                    &summary.chain,
                    &summary.identity_key,
                    &acked_txid,
                    &sender,
                ) {
                    // Settle any matching notice_journal outputs for the acked tx.
                    for entry in collect_owed_journal_outputs_for_txid(
                        services,
                        &summary.chain,
                        &summary.identity_key,
                        &acked_txid,
                    ) {
                        crate::native_services::settle_journal_notice(
                            services,
                            &summary.chain,
                            &summary.identity_key,
                            &acked_txid,
                            entry.vout,
                        );
                    }
                    clear_brc29_retry_backoff(&summary.chain, &summary.identity_key, "pay", &acked_txid);
                    clear_brc29_retry_backoff(&summary.chain, &summary.identity_key, "item", &acked_txid);
                    services.bump_patch();
                }
                if let Some(id) = msg_id {
                    ack_ids.push(id);
                }
                continue;
            }
            if let Some(payment) = parse_inbound_brc29_payment(&inner) {
                match ingest_inbound_brc29_payment(services, &summary, &deriver, &sender, &payment, broadcast_unconfirmed)
                    .await
                {
                    Ok(newly_added) => {
                        if newly_added {
                            remote_ingested += 1;
                        }
                        let _ = send_delivery_receipt(services, root, &sender, &payment.txid, "bsv").await;
                        if let Some(id) = msg_id {
                            ack_ids.push(id);
                        }
                    }
                    Err(e) if e.starts_with("PERMANENT_REJECTED:") => {
                        if let Some(id) = msg_id {
                            ack_ids.push(id);
                        }
                    }
                    Err(e) => {
                        services.host_log.append(
                            "warn",
                            "brc29-ingest",
                            &format!(
                                "inbox payment {} deferred for a{}: {e}",
                                &payment.txid[..payment.txid.len().min(12)],
                                summary.account_index
                            ),
                        );
                        // Keep un-ACKed so transient network/fetch issues retry on the next tick.
                    }
                }
                continue;
            }
            if let Some(item_tx) = parse_inbound_brc29_item(&inner) {
                match ingest_inbound_brc29_item(services, &summary, &deriver, &sender, &item_tx, broadcast_unconfirmed)
                    .await
                {
                    Ok(newly_added) => {
                        if newly_added > 0 {
                            remote_ingested += newly_added;
                        }
                        let _ = send_delivery_receipt(services, root, &sender, &item_tx.txid, "1sat").await;
                        if let Some(id) = msg_id {
                            ack_ids.push(id);
                        }
                    }
                    Err(e) if e.starts_with("PERMANENT_REJECTED:") => {
                        if let Some(id) = msg_id {
                            ack_ids.push(id);
                        }
                    }
                    Err(e) => {
                        services.host_log.append(
                            "warn",
                            "brc29-ingest",
                            &format!(
                                "inbox item {} deferred for a{}: {e}",
                                &item_tx.txid[..item_tx.txid.len().min(12)],
                                summary.account_index
                            ),
                        );
                        // Keep un-ACKed so transient network/fetch issues retry on the next tick.
                    }
                }
            }
        }
        if ack_ids.is_empty() {
            break;
        }
        acknowledge_messages(&client, &base_url, root, "inbox", &ack_ids).await;
    }
    // Also drain standard PeerPay `payment_inbox` for lossless cross-wallet interop (#69).
    for _page in 0..MAX_INBOX_DRAIN_PAGES {
        let Some(messages) = list_messages(&client, &base_url, root, "payment_inbox").await else {
            break;
        };
        if messages.is_empty() {
            break;
        }
        let mut ack_ids: Vec<String> = Vec::new();
        for m in messages {
            let msg_id = m.get("messageId").and_then(|v| {
                v.as_str()
                    .map(ToString::to_string)
                    .or_else(|| v.as_i64().map(|n| n.to_string()))
            });
            let Some(body) = m.get("body").and_then(Value::as_str) else {
                continue;
            };
            let Some(sender) = listed_sender(&m) else {
                continue;
            };
            let inner = open_peer_message(root, body, Some(&sender))
                .map(|(text, _)| text)
                .unwrap_or_else(|| body.to_string());
            let inner = decrypt_peerpay_encrypted_message(&deriver, &sender, &inner)
                .unwrap_or(inner);
            let Some(payment) = parse_inbound_peerpay_payment(&inner)
                .or_else(|| parse_inbound_brc29_payment(&inner))
            else {
                continue;
            };
            match ingest_inbound_brc29_payment(
                services,
                &summary,
                &deriver,
                &sender,
                &payment,
                broadcast_unconfirmed,
            )
            .await
            {
                Ok(newly_added) => {
                    if newly_added {
                        remote_ingested += 1;
                    }
                    if let Some(id) = msg_id {
                        ack_ids.push(id);
                    }
                }
                Err(e) if e.starts_with("PERMANENT_REJECTED:") => {
                    if let Some(id) = msg_id {
                        ack_ids.push(id);
                    }
                }
                Err(e) => {
                    services.host_log.append(
                        "warn",
                        "brc29-ingest",
                        &format!(
                            "payment_inbox {} deferred for a{}: {e}",
                            &payment.txid[..payment.txid.len().min(12)],
                            summary.account_index
                        ),
                    );
                }
            }
        }
        if ack_ids.is_empty() {
            break;
        }
        acknowledge_messages(&client, &base_url, root, "payment_inbox", &ack_ids).await;
    }
    ingested += remote_ingested;
    if remote_ingested > 0 {
        if let Ok(bal) = services
            .engine
            .read_balance(&summary.account_id, summary.generation)
            .await
        {
            services.persist_last_trusted_balance(&summary, bal.displayed_sats);
        }
        services.bump_patch();
    }
    ingested
}

/// Account-scoped durable quarantine key for rejected/undigestable inbound `bnt` / `handle-delivery` messages.
pub const BNT_QUARANTINE_STORAGE_KEY: &str = "handcash.messagebox.bntQuarantine.v1";
const BNT_QUARANTINE_MAX_ENTRIES: usize = 100;
const BNT_QUARANTINE_MAX_BODY_BYTES: usize = 64 * 1024;
const BNT_QUARANTINE_PREVIEW_CHARS: usize = 240;

/// Local quarantine record for a rejected or undigestable inbound `bnt` messagebox message.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuarantinedBntMessage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    pub box_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sender_ik: Option<String>,
    pub kind: String,
    pub error: String,
    pub received_at_ms: i64,
    pub last_seen_at_ms: i64,
    pub attempts: u32,
    pub body_sha256: String,
    pub body_preview: String,
    pub raw_body: String,
    pub body_truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_txid: Option<String>,
}

fn extract_bnt_subject_txid(raw_body: &str) -> Option<String> {
    let val = serde_json::from_str::<Value>(raw_body).ok()?;
    let candidate = val
        .get("proof")
        .and_then(|p| p.get("subject"))
        .and_then(Value::as_str)
        .or_else(|| val.get("txid").and_then(Value::as_str))
        .map(|s| s.trim().to_ascii_lowercase())?;
    (candidate.len() == 64 && candidate.bytes().all(|b| b.is_ascii_hexdigit())).then_some(candidate)
}

fn bnt_quarantine_storage_key(summary: &crate::state::SessionSummary) -> String {
    let ik = summary.identity_key.trim().to_ascii_lowercase();
    format!(
        "{BNT_QUARANTINE_STORAGE_KEY}:wallet:{}:{}:{ik}",
        summary.chain, summary.account_index
    )
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> (String, bool) {
    if s.len() <= max_bytes {
        return (s.to_string(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    (s[..end].to_string(), true)
}

/// Read locally quarantined inbound `bnt` / `handle-delivery` messages for an account.
pub fn list_quarantined_bnt_messages(
    services: &AppServices,
    summary: &crate::state::SessionSummary,
) -> Vec<QuarantinedBntMessage> {
    let key = bnt_quarantine_storage_key(summary);
    services
        .durable
        .get(&key)
        .and_then(|raw| serde_json::from_str::<Vec<QuarantinedBntMessage>>(&raw).ok())
        .unwrap_or_default()
}

pub(crate) fn quarantine_bnt_message(
    services: &AppServices,
    summary: &crate::state::SessionSummary,
    message_id: Option<&str>,
    sender_ik: Option<&str>,
    kind: &str,
    error: &str,
    raw_body: &str,
) {
    let key = bnt_quarantine_storage_key(summary);
    let now = now_ms();
    let body_sha256 = encode_hex(&sha256(raw_body.as_bytes()));
    let body_preview: String = raw_body.chars().take(BNT_QUARANTINE_PREVIEW_CHARS).collect();
    let subject_txid = extract_bnt_subject_txid(raw_body);
    let (stored_body, body_truncated) = truncate_utf8_bytes(raw_body, BNT_QUARANTINE_MAX_BODY_BYTES);
    let msg_id_owned = message_id.map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string);
    let sender_owned = sender_ik.map(str::trim).filter(|s| !s.is_empty()).map(str::to_ascii_lowercase);
    let _ = services.durable.update(&key, |existing| {
        let mut items: Vec<QuarantinedBntMessage> = existing
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or_default();
        if let Some(entry) = items.iter_mut().find(|item| {
            if let (Some(a), Some(b)) = (item.message_id.as_deref(), msg_id_owned.as_deref()) {
                a == b
            } else {
                item.body_sha256 == body_sha256
                    && item.kind == kind
                    && item.sender_ik == sender_owned
            }
        }) {
            entry.error = error.to_string();
            entry.last_seen_at_ms = now;
            entry.attempts = entry.attempts.saturating_add(1);
            if entry.subject_txid.is_none() {
                entry.subject_txid = subject_txid;
            }
        } else {
            items.push(QuarantinedBntMessage {
                message_id: msg_id_owned,
                box_name: BNT_BOX.to_string(),
                sender_ik: sender_owned,
                kind: kind.to_string(),
                error: error.to_string(),
                received_at_ms: now,
                last_seen_at_ms: now,
                attempts: 1,
                body_sha256,
                body_preview,
                raw_body: stored_body,
                body_truncated,
                subject_txid,
            });
            if items.len() > BNT_QUARANTINE_MAX_ENTRIES {
                let excess = items.len() - BNT_QUARANTINE_MAX_ENTRIES;
                items.drain(0..excess);
            }
        }
        serde_json::to_string(&items)
            .map(Some)
            .map_err(|e| e.to_string())
    });
}

pub(crate) fn remove_quarantined_bnt_message(
    services: &AppServices,
    summary: &crate::state::SessionSummary,
    message_id: &str,
) {
    let trimmed = message_id.trim();
    if trimmed.is_empty() {
        return;
    }
    let key = bnt_quarantine_storage_key(summary);
    let _ = services.durable.update(&key, |existing| {
        let Some(raw) = existing.as_deref() else {
            return Ok(None);
        };
        let mut items: Vec<QuarantinedBntMessage> =
            serde_json::from_str(raw).unwrap_or_default();
        let before = items.len();
        items.retain(|item| item.message_id.as_deref() != Some(trimmed));
        if items.len() == before {
            return Ok(Some(raw.to_string()));
        }
        if items.is_empty() {
            return Ok(None);
        }
        serde_json::to_string(&items)
            .map(Some)
            .map_err(|e| e.to_string())
    });
}

/// Poll `bnt` (BRC-255 §8 / BRC-253 §11) for the active locally held account and ingest
/// any verified inbound BNT/IPT transfers or server-issued `handle-delivery` bindings.
/// Never ACKs a message until it is filed or already present; rejected/undigestable messages
/// are logged with `log::warn!` and quarantined locally with metadata and error reason.
pub async fn poll_active_account_bnt_inbox(services: &AppServices) -> usize {
    if services.is_network_disabled() {
        return 0;
    }
    let (summary, deriver) = {
        let Ok(guard) = services.session.lock() else {
            return 0;
        };
        let Some(ref active) = *guard else {
            return 0;
        };
        (active.summary.clone(), active.deriver.clone())
    };
    let accounts = services.list_vault_accounts();
    let held_here = accounts
        .iter()
        .find(|a| a.index == summary.account_index)
        .map(|a| a.held_here)
        .unwrap_or(true);
    if !held_here {
        return 0;
    }
    let base_url = default_messagebox_base(services);
    let Ok(client) = crate::native_services::shared_http_client() else {
        return 0;
    };
    let root = deriver.root_key();
    let Some(messages) = list_messages(client, &base_url, root, BNT_BOX).await else {
        return 0;
    };
    let mut ack_ids: Vec<String> = Vec::new();
    let mut ingested = 0usize;
    for m in messages {
        let msg_id = m.get("messageId").and_then(|v| {
            v.as_str()
                .map(ToString::to_string)
                .or_else(|| v.as_i64().map(|n| n.to_string()))
        });
        let id_disp = msg_id.as_deref().unwrap_or("<none>");
        let Some(body) = m.get("body").and_then(Value::as_str) else {
            let reason = "missing body field in bnt messagebox row";
            log::warn!("[messagebox] bnt inbox quarantined malformed message (id={id_disp}): {reason}");
            services.host_log.append(
                "warn",
                "messagebox",
                &format!("bnt inbox quarantined malformed message (id={id_disp}): {reason}"),
            );
            quarantine_bnt_message(
                services,
                &summary,
                msg_id.as_deref(),
                listed_sender(&m).as_deref(),
                "malformed",
                reason,
                &m.to_string(),
            );
            continue;
        };
        let Some(sender) = listed_sender(&m) else {
            let reason = "missing or invalid sender identityKey in bnt messagebox row";
            log::warn!("[messagebox] bnt inbox quarantined malformed message (id={id_disp}): {reason}");
            services.host_log.append(
                "warn",
                "messagebox",
                &format!("bnt inbox quarantined malformed message (id={id_disp}): {reason}"),
            );
            quarantine_bnt_message(
                services,
                &summary,
                msg_id.as_deref(),
                None,
                "malformed",
                reason,
                body,
            );
            continue;
        };
        let (inner, _sealed) = match open_peer_message_detailed(root, body, Some(&sender)) {
            Ok(opened) => opened,
            Err(reason) => {
                log::warn!(
                    "[messagebox] open_peer_message rejected bnt message (id={id_disp}, sender={sender}): {reason}"
                );
                services.host_log.append(
                    "warn",
                    "messagebox",
                    &format!("open_peer_message rejected bnt message (id={id_disp}, sender={sender}): {reason}"),
                );
                quarantine_bnt_message(
                    services,
                    &summary,
                    msg_id.as_deref(),
                    Some(&sender),
                    "open-envelope",
                    &reason,
                    body,
                );
                continue;
            }
        };
        let is_handle_delivery = crate::handle_market_native::is_handle_delivery_wire(&inner);
        let kind = if is_handle_delivery {
            "handle-delivery"
        } else {
            "bnt-transfer"
        };
        let run_ingest = || {
            if is_handle_delivery {
                crate::handle_market_native::ingest_inbound_handle_delivery_wire(
                    services,
                    &summary,
                    &deriver,
                    &sender,
                    &inner,
                )
            } else {
                crate::bnt_native::ingest_inbound_bnt_transfer_wire(
                    services,
                    &summary,
                    &deriver,
                    &sender,
                    &inner,
                )
            }
        };
        let ingest_res = if tokio::runtime::Handle::try_current()
            .is_ok_and(|h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread)
        {
            tokio::task::block_in_place(run_ingest)
        } else {
            run_ingest()
        };
        match ingest_res {
            Ok(newly_added) => {
                if newly_added {
                    ingested += 1;
                }
                if !is_handle_delivery {
                    if let Some(txid) = serde_json::from_str::<Value>(&inner)
                        .ok()
                        .and_then(|v| {
                            v.get("proof")
                                .and_then(|p| p.get("subject"))
                                .and_then(Value::as_str)
                                .map(ToString::to_string)
                        })
                    {
                        let _ = send_delivery_receipt(services, root, &sender, &txid, "bnt").await;
                    }
                }
                if let Some(id) = msg_id {
                    remove_quarantined_bnt_message(services, &summary, &id);
                    ack_ids.push(id);
                }
            }
            Err(e) => {
                log::warn!(
                    "[messagebox] bnt inbox quarantined rejected {kind} message (id={id_disp}, sender={sender}): {e}"
                );
                services.host_log.append(
                    "warn",
                    "messagebox",
                    &format!("bnt inbox quarantined rejected {kind} message (id={id_disp}, sender={sender}): {e}"),
                );
                quarantine_bnt_message(
                    services,
                    &summary,
                    msg_id.as_deref(),
                    Some(&sender),
                    kind,
                    &e,
                    &inner,
                );
                // Never silently ACK & delete rejected/undigestable inbound messages:
                // retain them locally in quarantine and leave un-ACKed on the server.
            }
        }
    }
    if !ack_ids.is_empty() {
        acknowledge_messages(&client, &base_url, root, BNT_BOX, &ack_ids).await;
    }
    if ingested > 0 {
        services.bump_patch();
    }
    let ipt_handled = poll_active_account_ipt_inbox(services).await;
    if ipt_handled > 0 {
        services.bump_patch();
    }
    ingested + ipt_handled
}

/// Send an authenticated BRC-78 IPT wire message to a peer's `ipt` messagebox (`BRC-253 §§5-10`).
pub async fn send_ipt_wire_message(
    services: &AppServices,
    root: &SecretKeyBytes,
    recipient_ik: &str,
    plaintext_json: &str,
    override_base_url: Option<&str>,
) -> bool {
    if services.is_network_disabled() {
        return false;
    }
    let base_url = override_base_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| default_messagebox_base(services));
    let Ok(sealed) = seal_peer_message(root, recipient_ik, plaintext_json, &iso_utc_from_ms(now_ms())) else {
        return false;
    };
    let Ok(client) = crate::native_services::shared_http_client() else {
        return false;
    };
    send_message(client, &base_url, root, recipient_ik, IPT_BOX, &sealed).await
}

/// Poll the active account's `ipt` messagebox (`BRC-253 §§5-10`) for countersign requests,
/// acceptances, cosignatures, refusals, cancellations, and recipient transfer deliveries.
pub async fn poll_active_account_ipt_inbox(services: &AppServices) -> usize {
    if services.is_network_disabled() {
        return 0;
    }
    let (summary, deriver) = {
        let Ok(guard) = services.session.lock() else {
            return 0;
        };
        let Some(ref active) = *guard else {
            return 0;
        };
        (active.summary.clone(), active.deriver.clone())
    };
    let accounts = services.list_vault_accounts();
    let held_here = accounts
        .iter()
        .find(|a| a.index == summary.account_index)
        .map(|a| a.held_here)
        .unwrap_or(true);
    if !held_here {
        return 0;
    }
    let base_url = default_messagebox_base(services);
    let Ok(client) = crate::native_services::shared_http_client() else {
        return 0;
    };
    let root = deriver.root_key();
    let Some(messages) = list_messages(client, &base_url, root, IPT_BOX).await else {
        return 0;
    };
    let mut ack_ids: Vec<String> = Vec::new();
    let mut handled = 0usize;
    for m in messages {
        let msg_id = m.get("messageId").and_then(|v| {
            v.as_str()
                .map(ToString::to_string)
                .or_else(|| v.as_i64().map(|n| n.to_string()))
        });
        let Some(body) = m.get("body").and_then(Value::as_str) else {
            continue;
        };
        let Some(sender) = listed_sender(&m) else {
            continue;
        };
        let Some((inner, _sealed)) = open_peer_message(root, body, Some(&sender)) else {
            continue;
        };
        let (outcome, replies) = crate::bnt_native::handle_inbound_ipt_wire_with_replies(
            services,
            &summary,
            &deriver,
            &sender,
            &inner,
        );
        if !replies.is_empty() && !services.is_network_disabled() {
            for (to_ik, wire) in replies {
                if let Ok(json_str) = serde_json::to_string(&wire) {
                    let _ = send_ipt_wire_message(services, root, &to_ik, &json_str, None).await;
                }
            }
        }
        match outcome {
            crate::bnt_native::IptInboundOutcome::Handled => {
                handled += 1;
                if let Some(id) = msg_id {
                    ack_ids.push(id);
                }
            }
            crate::bnt_native::IptInboundOutcome::Ignored
            | crate::bnt_native::IptInboundOutcome::Invalid => {
                if let Some(id) = msg_id {
                    ack_ids.push(id);
                }
            }
            crate::bnt_native::IptInboundOutcome::Held => {
                // Keep un-ACKed so reserved/pending requests can replay on the next tick.
            }
        }
    }
    if !ack_ids.is_empty() {
        acknowledge_messages(&client, &base_url, root, IPT_BOX, &ack_ids).await;
    }
    handled
}

// ---------------------------------------------------------------------------
// BRC-29 P2P collectable item notices (`handcash-message:` kind=`tip`, `meta.item: true`)
// Wire-compatible with `src/wallet/messageTransport.ts:notifyPeerItemIncoming`.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredPeerItemOutput {
    pub vout: u32,
    pub name: String,
    pub origin: String,
    pub derivation_prefix: String,
    pub derivation_suffix: String,
    #[serde(default)]
    pub collection_id: Option<String>,
    /// Optional verified BRC-150 v2 provenance remittance (`HC-S30-03`). Omitted when unproven or oversized.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredPeerItemNotice {
    pub txid: String,
    pub recipient_identity_key: String,
    #[serde(default)]
    pub messagebox: Option<String>,
    pub items: Vec<StoredPeerItemOutput>,
    pub status: String, // "pending" | "delivered" | "void"
    pub created_at_ms: i64,
    #[serde(default)]
    pub delivered_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundBrc29ItemOutput {
    pub vout: u32,
    pub name: String,
    pub origin: String,
    pub derivation_prefix: String,
    pub derivation_suffix: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundBrc29ItemTransfer {
    pub txid: String,
    pub sender_identity_key: Option<String>,
    pub outputs: Vec<InboundBrc29ItemOutput>,
    pub beef_bytes: Option<Vec<u8>>,
}

fn item_notices_storage_key(chain: &str, own_ik: &str) -> String {
    format!(
        "{BRC29_ITEM_NOTICES_KEY_PREFIX}:{}:{}",
        chain.trim().to_ascii_lowercase(),
        own_ik.trim().to_ascii_lowercase()
    )
}

fn load_item_notice_map(
    services: &AppServices,
    chain: &str,
    own_ik: &str,
) -> HashMap<String, StoredPeerItemNotice> {
    let key = item_notices_storage_key(chain, own_ik);
    services
        .durable
        .get(&key)
        .and_then(|raw| serde_json::from_str::<HashMap<String, StoredPeerItemNotice>>(&raw).ok())
        .unwrap_or_default()
}

fn persist_item_notice_map(
    services: &AppServices,
    chain: &str,
    own_ik: &str,
    map: &HashMap<String, StoredPeerItemNotice>,
) {
    let key = item_notices_storage_key(chain, own_ik);
    if let Ok(raw) = serde_json::to_string(map) {
        let _ = services.durable.set(&key, &raw, false);
    }
}

pub fn save_brc29_item_notice(
    services: &AppServices,
    chain: &str,
    own_ik: &str,
    mut notice: StoredPeerItemNotice,
) {
    notice.txid = notice.txid.trim().to_ascii_lowercase();
    let txid_saved = notice.txid.clone();
    let mut map = load_item_notice_map(services, chain, own_ik);
    map.insert(notice.txid.clone(), notice);
    persist_item_notice_map(services, chain, own_ik, &map);
    if let Some(saved) = map.get(&txid_saved) {
        let label = saved
            .items
            .first()
            .map(|it| format!("{} (1Sat)", it.name))
            .unwrap_or_else(|| "Collectable (1Sat)".into());
        upsert_asset_notice(
            services,
            chain,
            own_ik,
            StoredAssetNotice {
                txid: saved.txid.clone(),
                kind: "1sat".into(),
                box_name: "inbox".into(),
                recipient_identity_key: saved.recipient_identity_key.clone(),
                messagebox: saved.messagebox.clone(),
                label,
                status: saved.status.clone(),
                created_at_ms: saved.created_at_ms,
                delivered_at_ms: saved.delivered_at_ms,
                recipient_acked_at_ms: None,
                attempts: 0,
                next_retry_at_ms: None,
                last_error: None,
                auto_resent_after_delivery: false,
                wire_body: None,
            },
        );
    }
}

pub fn load_brc29_item_notice(
    services: &AppServices,
    chain: &str,
    own_ik: &str,
    txid: &str,
) -> Option<StoredPeerItemNotice> {
    let needle = txid.trim().to_ascii_lowercase();
    load_item_notice_map(services, chain, own_ik).remove(&needle)
}

pub fn mark_brc29_item_notice_status(
    services: &AppServices,
    chain: &str,
    own_ik: &str,
    txid: &str,
    status: &str,
) {
    let needle = txid.trim().to_ascii_lowercase();
    let mut map = load_item_notice_map(services, chain, own_ik);
    if let Some(entry) = map.get_mut(&needle) {
        entry.status = status.to_string();
        if status == "delivered" {
            entry.delivered_at_ms = Some(now_ms());
            record_asset_notice_delivered(services, chain, own_ik, &needle, false);
        } else if status == "void" {
            record_asset_notice_void(services, chain, own_ik, &needle);
        }
        persist_item_notice_map(services, chain, own_ik, &map);
    }
}

/// Encode a BRC-29 collectable transfer notice matching TS `notifyPeerItemIncoming`.
pub fn build_brc29_item_wire_body(
    notice: &StoredPeerItemNotice,
    sender_ik: &str,
    atomic_beef: Option<&[u8]>,
) -> String {
    build_brc29_item_wire_body_with_options(notice, sender_ik, atomic_beef, true)
}

pub fn build_brc29_item_wire_body_with_options(
    notice: &StoredPeerItemNotice,
    sender_ik: &str,
    atomic_beef: Option<&[u8]>,
    include_provenance: bool,
) -> String {
    let first = notice.items.first();
    let label = if notice.items.len() > 1 {
        format!("{} collectables", notice.items.len())
    } else {
        first
            .map(|i| i.name.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("item")
            .to_string()
    };
    let mut meta = serde_json::Map::new();
    meta.insert("txid".into(), Value::String(notice.txid.trim().to_ascii_lowercase()));
    meta.insert("sats".into(), json!(1));
    meta.insert("status".into(), Value::String("Incoming".into()));
    meta.insert("memo".into(), Value::String(label.clone()));
    meta.insert("item".into(), Value::Bool(true));
    if let Some(f) = first {
        if !f.origin.trim().is_empty() {
            meta.insert("itemOrigin".into(), Value::String(f.origin.trim().to_string()));
        }
        if let Some(ref cid) = f.collection_id {
            if !cid.trim().is_empty() {
                meta.insert("itemCollectionId".into(), Value::String(cid.trim().to_string()));
            }
        }
        meta.insert("itemOutputIndex".into(), json!(f.vout));
        meta.insert(
            "brc29".into(),
            json!({
                "derivationPrefix": f.derivation_prefix,
                "derivationSuffix": f.derivation_suffix,
                "outputIndex": f.vout,
            }),
        );
    }
    if notice.items.len() > 1 {
        let members: Vec<Value> = notice
            .items
            .iter()
            .take(25)
            .map(|it| {
                let mut obj = serde_json::Map::new();
                obj.insert("outputIndex".into(), json!(it.vout));
                obj.insert("name".into(), Value::String(it.name.clone()));
                obj.insert(
                    "origin".into(),
                    Value::String(it.origin.trim().replace('.', "_").to_ascii_lowercase()),
                );
                if let Some(ref cid) = it.collection_id {
                    if !cid.trim().is_empty() {
                        obj.insert("collectionId".into(), Value::String(cid.trim().to_string()));
                    }
                }
                Value::Object(obj)
            })
            .collect();
        meta.insert("items".into(), Value::Array(members));
    }
    let remit_outputs: Vec<Value> = notice
        .items
        .iter()
        .map(|it| {
            let mut obj = json!({
                "vout": it.vout,
                "derivationPrefix": it.derivation_prefix,
                "derivationSuffix": it.derivation_suffix,
            });
            if include_provenance {
                if let Some(ref prov) = it.provenance {
                    obj["provenance"] = prov.clone();
                }
            }
            obj
        })
        .collect();
    if include_provenance && notice.items.len() == 1 {
        if let Some(ref prov) = notice.items[0].provenance {
            meta.insert("provenance".into(), prov.clone());
        }
    }
    meta.insert(
        "asset".into(),
        json!({
            "kind": "collectable",
            "remittance": {
                "senderIdentityKey": sender_ik.trim().to_ascii_lowercase(),
                "outputs": remit_outputs,
            },
        }),
    );
    if let Some(beef) = atomic_beef.filter(|b| !b.is_empty() && b.len() <= MAX_INLINE_BEEF_BYTES) {
        meta.insert(
            "beefB64".into(),
            Value::String(base64::engine::general_purpose::STANDARD.encode(beef)),
        );
    }
    let wire = json!({
        "version": 1,
        "kind": "tip",
        "text": format!("Sent you {label}"),
        "meta": Value::Object(meta),
    });
    format!("{WIRE_MESSAGE_PREFIX}{wire}")
}

/// Parse a BRC-29 collectable transfer notice (`meta.item == true`) from an opened `inbox` message.
pub fn parse_inbound_brc29_item(inner: &str) -> Option<InboundBrc29ItemTransfer> {
    let json_str = if let Some(rest) = inner.strip_prefix(WIRE_MESSAGE_PREFIX) {
        rest
    } else if inner.starts_with("handcash-market:") {
        return None;
    } else if let Some((tag, rest)) = inner.split_once(':') {
        if !tag.is_empty()
            && tag.len() <= 64
            && tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && rest.starts_with('{')
        {
            rest
        } else {
            return None;
        }
    } else if inner.starts_with('{') {
        inner
    } else {
        return None;
    };
    let parsed = serde_json::from_str::<Value>(json_str).ok()?;
    if parsed.get("version").and_then(Value::as_u64) != Some(1) {
        return None;
    }
    let kind = parsed.get("kind").and_then(Value::as_str)?;
    if kind != "pay-sent" && kind != "tip" {
        return None;
    }
    let meta = parsed.get("meta")?.as_object()?;
    if meta.get("item").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let txid = meta.get("txid")?.as_str()?.trim().to_ascii_lowercase();
    if txid.len() != 64 || !txid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let default_name = meta
        .get("memo")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Collectable")
        .to_string();
    let default_origin = meta
        .get("itemOrigin")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.replace('_', ".").to_ascii_lowercase());
    let mut member_meta: HashMap<u32, (String, String)> = HashMap::new();
    if let Some(arr) = meta.get("items").and_then(Value::as_array) {
        for m in arr {
            if let Some(vout) = m.get("outputIndex").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok()) {
                let name = m
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&default_name)
                    .to_string();
                let origin = m
                    .get("origin")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.replace('_', ".").to_ascii_lowercase())
                    .unwrap_or_else(|| format!("{txid}.{vout}"));
                member_meta.insert(vout, (name, origin));
            }
        }
    }
    let mut sender_identity_key: Option<String> = None;
    let mut outputs: Vec<InboundBrc29ItemOutput> = Vec::new();
    if let Some(remit) = meta
        .get("asset")
        .and_then(|a| a.get("remittance"))
        .and_then(Value::as_object)
    {
        sender_identity_key = remit
            .get("senderIdentityKey")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        if let Some(arr) = remit.get("outputs").and_then(Value::as_array) {
            for o in arr {
                let Some(vout) = o.get("vout").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok()) else {
                    continue;
                };
                let Some(prefix) = o.get("derivationPrefix").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
                    continue;
                };
                let Some(suffix) = o.get("derivationSuffix").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
                    continue;
                };
                let (name, origin) = member_meta
                    .get(&vout)
                    .cloned()
                    .unwrap_or_else(|| {
                        (
                            default_name.clone(),
                            default_origin
                                .clone()
                                .unwrap_or_else(|| format!("{txid}.{vout}")),
                        )
                    });
                outputs.push(InboundBrc29ItemOutput {
                    vout,
                    name,
                    origin,
                    derivation_prefix: prefix.to_string(),
                    derivation_suffix: suffix.to_string(),
                });
            }
        }
    }
    if outputs.is_empty() {
        if let Some(brc29) = meta.get("brc29").and_then(Value::as_object) {
            let prefix = brc29.get("derivationPrefix").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
            let suffix = brc29.get("derivationSuffix").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
            if let (Some(prefix), Some(suffix)) = (prefix, suffix) {
                let vout = meta
                    .get("itemOutputIndex")
                    .or_else(|| brc29.get("outputIndex"))
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok())
                    .unwrap_or(0);
                outputs.push(InboundBrc29ItemOutput {
                    vout,
                    name: default_name,
                    origin: default_origin.unwrap_or_else(|| format!("{txid}.{vout}")),
                    derivation_prefix: prefix.to_string(),
                    derivation_suffix: suffix.to_string(),
                });
            }
        }
    }
    if outputs.is_empty() {
        return None;
    }
    let beef_bytes = meta
        .get("beefB64")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|b64| base64::engine::general_purpose::STANDARD.decode(b64).ok())
        .filter(|b| !b.is_empty());
    Some(InboundBrc29ItemTransfer {
        txid,
        sender_identity_key,
        outputs,
        beef_bytes,
    })
}

async fn send_brc29_item_to_base(
    client: &reqwest::Client,
    base_url: &str,
    sender_root: &SecretKeyBytes,
    own_ik: &str,
    notice: &StoredPeerItemNotice,
    atomic_beef: Option<&[u8]>,
) -> Result<Option<u16>, String> {
    let wire = build_brc29_item_wire_body_with_options(notice, own_ik, atomic_beef, true);
    let sealed = seal_peer_message(
        sender_root,
        &notice.recipient_identity_key,
        &wire,
        &iso_utc_from_ms(now_ms()),
    )
    .map_err(|e| format!("sealing failed: {e}"))?;
    let mut code = send_message_status(
        client,
        base_url,
        sender_root,
        &notice.recipient_identity_key,
        "inbox",
        &sealed,
    )
    .await;
    if code == Some(413) && atomic_beef.is_some() {
        let lean_wire = build_brc29_item_wire_body_with_options(notice, own_ik, None, true);
        if let Ok(lean_sealed) = seal_peer_message(
            sender_root,
            &notice.recipient_identity_key,
            &lean_wire,
            &iso_utc_from_ms(now_ms()),
        ) {
            code = send_message_status(
                client,
                base_url,
                sender_root,
                &notice.recipient_identity_key,
                "inbox",
                &lean_sealed,
            )
            .await;
        }
    }
    let has_provenance = notice.items.iter().any(|it| it.provenance.is_some());
    if code == Some(413) && has_provenance {
        let minimal_wire = build_brc29_item_wire_body_with_options(notice, own_ik, None, false);
        if let Ok(minimal_sealed) = seal_peer_message(
            sender_root,
            &notice.recipient_identity_key,
            &minimal_wire,
            &iso_utc_from_ms(now_ms()),
        ) {
            code = send_message_status(
                client,
                base_url,
                sender_root,
                &notice.recipient_identity_key,
                "inbox",
                &minimal_sealed,
            )
            .await;
        }
    }
    Ok(code)
}

/// Seal and deliver a BRC-29 collectable transfer notice to the recipient's BRC-33 `inbox`.
/// Resolves the peer's messagebox via `ls_messagebox` if omitted, strips inline BEEF and then
/// BRC-150 provenance on HTTP 413 so BRC-29 derivation metadata still arrives, falls back to
/// the default BRC-CLOUD messagebox if a peer-specific box fails, and logs all outcomes.
pub async fn deliver_brc29_item_notice(
    services: &AppServices,
    sender_root: &SecretKeyBytes,
    chain: &str,
    own_ik: &str,
    notice: &StoredPeerItemNotice,
    atomic_beef: Option<&[u8]>,
) -> bool {
    if services.is_network_disabled() {
        return false;
    }
    let Ok(client) = crate::native_services::shared_http_client() else {
        return false;
    };
    let fallback = default_messagebox_base(services);
    let base_url = resolve_peer_messagebox_base_for_recipient(
        services,
        client,
        notice.messagebox.as_deref(),
        &notice.recipient_identity_key,
        &fallback,
    )
    .await;
    let host = url_host_label(&base_url);
    let short_tx = &notice.txid[..notice.txid.len().min(12)];

    let mut used_host = host.clone();
    let mut code = match send_brc29_item_to_base(&client, &base_url, sender_root, own_ik, notice, atomic_beef).await {
        Ok(c) => c,
        Err(err) => {
            services.host_log.append(
                "warn",
                "brc29-notice",
                &format!("item notice {short_tx} {err} via {host}"),
            );
            return false;
        }
    };
    if !code.is_some_and(|c| (200..300).contains(&c)) && base_url != fallback {
        let fb_host = url_host_label(&fallback);
        let detail = code
            .map(|c| format!("HTTP {c}"))
            .unwrap_or_else(|| "network/DNS error".into());
        services.host_log.append(
            "warn",
            "brc29-notice",
            &format!(
                "item notice {short_tx} failed on peer box {host} ({detail}); retrying fallback {fb_host}"
            ),
        );
        match send_brc29_item_to_base(&client, &fallback, sender_root, own_ik, notice, atomic_beef).await {
            Ok(c) => {
                code = c;
                used_host = fb_host;
            }
            Err(err) => {
                services.host_log.append(
                    "warn",
                    "brc29-notice",
                    &format!("item notice {short_tx} fallback {err} via {fb_host}"),
                );
                return false;
            }
        }
    }
    if code.is_some_and(|c| (200..300).contains(&c)) {
        mark_brc29_item_notice_status(services, chain, own_ik, &notice.txid, "delivered");
        services.host_log.append(
            "info",
            "brc29-notice",
            &format!(
                "item notice {short_tx} ({} item(s)) delivered to inbox via {used_host}",
                notice.items.len()
            ),
        );
        return true;
    }
    let detail = code
        .map(|c| format!("HTTP {c}"))
        .unwrap_or_else(|| "network/DNS error".into());
    services.host_log.append(
        "warn",
        "brc29-notice",
        &format!("item notice {short_tx} delivery failed ({detail}) via {used_host}"),
    );
    false
}

/// Verify and internalize an inbound BRC-29 collectable transfer into the active account's `1sat` basket.
/// Never promotes unverified items to `brc150` — items enter as `unproven` until BRC-150 lineage verifies.
pub async fn ingest_inbound_brc29_item(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &KeyDeriver,
    sender_ik: &str,
    transfer: &InboundBrc29ItemTransfer,
    broadcast_unconfirmed: bool,
) -> Result<usize, String> {
    let sender_norm = normalize_issuer_identity_key(
        transfer
            .sender_identity_key
            .as_deref()
            .unwrap_or(sender_ik),
    )
    .ok_or_else(|| "Invalid sender identity key".to_string())?;

    let source_bytes = if let Some(ref b) = transfer.beef_bytes {
        b.clone()
    } else {
        match services
            .engine
            .fetch_tx_bytes_for_ingest(&summary.account_id, summary.generation, &transfer.txid)
            .await
            .map_err(|e| e.to_string())?
        {
            Some((_, bytes)) => bytes,
            None => return Err("Transaction body unavailable for inbound collectable".into()),
        }
    };

    let (parsed_tx, source_bytes, is_beef, is_confirmed) =
        if let Ok(mut beef) = handcash_bitcoin::beef::Beef::from_bytes(&source_bytes) {
            let Some(tx) = beef.find_tx(&transfer.txid).cloned() else {
                return Err("BEEF does not contain announced item txid".into());
            };
            beef.link_matching_bumps();
            let confirmed = beef.has_matching_bump(&transfer.txid);
            let normalized = if beef.atomic_txid.is_none() {
                beef.to_atomic_bytes(&transfer.txid)
                    .map_err(|e| format!("AtomicBEEF wrap failed: {e}"))?
            } else {
                source_bytes
            };
            (tx, normalized, true, confirmed)
        } else if let Ok(tx) = handcash_bitcoin::tx::Transaction::from_bytes(&source_bytes) {
            let actual_txid = tx.txid_hex().map_err(|e| format!("txid hash failed: {e}"))?;
            if !actual_txid.eq_ignore_ascii_case(&transfer.txid) {
                return Err("Raw tx hash does not match announced txid".into());
            }
            (tx, source_bytes, false, false)
        } else {
            return Err("Invalid transaction payload in item notice".into());
        };

    let mut verified_outputs: Vec<(&InboundBrc29ItemOutput, Vec<u8>)> = Vec::new();
    for out in &transfer.outputs {
        let key_id = format!("{} {}", out.derivation_prefix, out.derivation_suffix);
        let derived_pub = deriver
            .derive_public_key(
                handcash_engine::send::BRC29_PROTOCOL,
                &key_id,
                Counterparty::PublicKeyHex(sender_norm.clone()),
                true,
            )
            .map_err(|e| format!("BRC-29 item key derivation failed: {e}"))?;
        let expected_script =
            handcash_bitcoin::signer::p2pkh_locking_script_from_pubkey(&derived_pub);
        let matched = parsed_tx
            .outputs
            .get(out.vout as usize)
            .is_some_and(|o| o.locking_script == expected_script && o.satoshis == 1);
        if !matched {
            return Err(format!(
                "Output {}:{} does not match derived 1-sat BRC-29 script",
                transfer.txid, out.vout
            ));
        }
        verified_outputs.push((out, expected_script));
    }
    if verified_outputs.is_empty() {
        return Err("No verified item outputs in transfer notice".into());
    }

    let outpoints: Vec<String> = verified_outputs
        .iter()
        .map(|(o, _)| format!("{}.{}", transfer.txid, o.vout))
        .collect();
    let existing: HashSet<String> = services
        .engine
        .get_utxos_by_outpoints(&summary.account_id, summary.generation, &outpoints)
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|u| u.outpoint)
        .collect();
    if existing.len() == outpoints.len() {
        return Ok(0);
    }

    if is_beef {
        services
            .engine
            .validate_incoming_beef(&summary.account_id, summary.generation, &source_bytes)
            .map_err(map_spv_validation_err)?;
    } else {
        services
            .engine
            .validate_incoming_raw_tx(&summary.account_id, summary.generation, &source_bytes)
            .map_err(map_spv_validation_err)?;
    }

    if !is_confirmed && is_beef && broadcast_unconfirmed {
        if let Ok(handcash_net::BroadcastVerdict::ProvenRejected { reason, .. }) = services
            .engine
            .broadcast_beef_bytes(&summary.account_id, summary.generation, &source_bytes)
            .await
        {
            if !handcash_net::is_transient_arcade_reason(&reason) {
                return Err(format!("PERMANENT_REJECTED: {reason}"));
            }
        }
    }

    if is_beef {
        services
            .engine
            .compact_and_store_internalized_beef(
                &summary.account_id,
                summary.generation,
                transfer.txid.clone(),
                source_bytes,
            )
            .await
            .map_err(|e| e.to_string())?;
    } else {
        services
            .engine
            .upsert_tx_blob(
                &summary.account_id,
                summary.generation,
                transfer.txid.clone(),
                "raw_tx".into(),
                source_bytes,
            )
            .await
            .map_err(|e| e.to_string())?;
    }

    let now = now_ms();
    let mut added = 0usize;
    for (out, script) in verified_outputs {
        let outpoint = format!("{}.{}", transfer.txid, out.vout);
        if existing.contains(&outpoint) {
            continue;
        }
        let deriv_json = json!({
            "type": "brc29",
            "protocol": "wallet payment",
            "derivationPrefix": out.derivation_prefix,
            "derivationSuffix": out.derivation_suffix,
            "senderIdentityKey": sender_norm,
            "origin": out.origin,
            "name": out.name,
        })
        .to_string();
        let utxo = handcash_storage::UtxoRecord {
            outpoint: outpoint.clone(),
            txid: transfer.txid.clone(),
            vout: out.vout,
            satoshis: 1,
            basket: "1sat".into(),
            state: handcash_storage::UtxoState::Spendable,
            is_change: false,
            derivation_json: Some(deriv_json),
            script_blob_hash: None,
            spent_by_txid: None,
        };
        services
            .engine
            .upsert_utxo_with_script(&summary.account_id, summary.generation, utxo, Some(script))
            .await
            .map_err(|e| e.to_string())?;
        let card = handcash_storage::ItemCardRow {
            outpoint,
            origin_outpoint: out.origin.clone(),
            basket: "1sat".into(),
            authenticity_status: "unproven".into(),
            authenticity_reason: None,
            verified_at_ms: None,
            issuer_key: None,
            name: out.name.clone(),
            mime: String::new(),
            art_blob_hash: None,
            sort_key: now,
        };
        services
            .engine
            .upsert_item_with_art(&summary.account_id, summary.generation, card, None)
            .await
            .map_err(|e| e.to_string())?;
        added += 1;
    }
    if added > 0 {
        let title = if added == 1 {
            format!("Received {}", transfer.outputs[0].name)
        } else {
            format!("Received {added} collectables")
        };
        let _ = services
            .engine
            .record_received_activity_if_missing(
                &summary.account_id,
                summary.generation,
                transfer.txid.clone(),
                added as u64,
                title,
                Some(sender_norm),
                is_confirmed,
            )
            .await;
    }
    Ok(added)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("hc-mb-{tag}-{nanos}"))
    }

    #[test]
    fn payment_message_ids_survive_resealing_and_distinguish_channels_and_outputs() {
        let sender = SecretKeyBytes::random();
        let mut notice = StoredPeerBrc29Notice {
            txid: "ab".repeat(32),
            output_index: 1,
            satoshis: 29,
            recipient_identity_key: SecretKeyBytes::random().public_key_hex().unwrap(),
            derivation_prefix: "prefix".into(),
            derivation_suffix: "suffix".into(),
            messagebox: None,
            memo: String::new(),
            status: "pending".into(),
            created_at_ms: 0,
            delivered_at_ms: None,
        };
        let request = |root, n: &StoredPeerBrc29Notice, channel, body| {
            let bytes =
                send_message_request(root, &n.recipient_identity_key, channel, body, Some(n)).unwrap();
            serde_json::from_slice::<Value>(&bytes).unwrap()["message"].clone()
        };
        let primary = request(&sender, &notice, "inbox", "sealed");
        let id = primary["messageId"].as_str().unwrap();
        assert_eq!(id.len(), 64);
        assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
        let recipient = notice.recipient_identity_key.clone();
        notice.recipient_identity_key.make_ascii_uppercase();
        notice.txid.make_ascii_uppercase();
        let retry = request(&sender, &notice, "inbox", "lean");
        assert_eq!(retry["messageId"], id);
        assert_eq!(retry["body"], "lean");
        assert_eq!(retry["recipient"], recipient);

        let peer = request(&sender, &notice, "payment_inbox", "encrypted");
        assert_eq!(peer["messageBox"], "payment_inbox");
        assert_ne!(peer["messageId"].as_str().unwrap(), id);
        let retry = request(&sender, &notice, "payment_inbox", "re-encrypted");
        assert_eq!(peer["messageId"], retry["messageId"]);
        let other = SecretKeyBytes::random();
        assert_ne!(request(&other, &notice, "inbox", "")["messageId"], id);
        notice.output_index = 0;
        assert_ne!(request(&sender, &notice, "inbox", "")["messageId"], id);
        notice.output_index = 1;
        notice.txid = "cd".repeat(32);
        assert_ne!(request(&sender, &notice, "inbox", "")["messageId"], id);
        notice.txid = "ab".repeat(32);
        notice.recipient_identity_key = other.public_key_hex().unwrap();
        assert_ne!(request(&sender, &notice, "inbox", "")["messageId"], id);

        let bytes = send_message_request(&sender, &recipient, "inbox", "chat", None).unwrap();
        let plain: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(plain["message"].get("messageId").is_none());
        notice.txid.clear();
        assert!(send_message_request(&sender, &recipient, "inbox", "sealed", Some(&notice)).is_none());
    }

    #[test]
    fn iso_utc_formats_and_parses_epoch_timestamps() {
        assert_eq!(iso_utc_from_ms(0), "1970-01-01T00:00:00.000Z");
        let ts = "2026-11-24T22:36:31.456Z";
        let ms = parse_iso_utc_ms(ts).unwrap();
        assert_eq!(iso_utc_from_ms(ms), ts);
    }

    #[test]
    fn peer_envelope_seal_open_and_tamper_rejection() {
        let alice = SecretKeyBytes::from_hex(&"11".repeat(32)).unwrap();
        let bob = SecretKeyBytes::from_hex(&"22".repeat(32)).unwrap();
        let alice_ik = alice.public_key_hex().unwrap();
        let bob_ik = bob.public_key_hex().unwrap();
        let sealed = seal_peer_message(
            &alice,
            &bob_ik,
            IDENTITY_CARD_REQUEST,
            "2026-11-24T12:00:00.000Z",
        )
        .unwrap();
        let (pt, was_sealed) = open_peer_message(&bob, &sealed, Some(&alice_ik)).unwrap();
        assert!(was_sealed);
        assert_eq!(pt, IDENTITY_CARD_REQUEST);
        // Wrong expected sender rejected
        assert!(open_peer_message(&bob, &sealed, Some(&bob_ik)).is_none());
        // Tampered metadata rejected
        let tampered = sealed.replace("2026-11-24T12:00:00.000Z", "2026-11-24T12:00:01.000Z");
        assert!(open_peer_message(&bob, &tampered, Some(&alice_ik)).is_none());
    }

    #[test]
    fn identity_card_v2_roundtrip_between_sibling_accounts_resolves_account_profile() {
        let dir_a = temp_dir("card-a");
        let dir_b = temp_dir("card-b");
        let svc_a = AppServices::open_in(dir_a, false).unwrap();
        let svc_b = AppServices::open_in(dir_b, false).unwrap();
        let phrase = "absurd avoid scissors anxiety gather lottery category door army half long cage bachelor another expect people blade school educate curtain scrub monitor lady beyond";
        let sum_a0 = svc_a
            .restore_vault(
                "alice",
                phrase,
                "",
                "Pass1234!",
                "main",
                handcash_primitives::keys::MnemonicScheme::Brc157,
            )
            .unwrap();
        let _sum_b0 = svc_b
            .restore_vault(
                "alice",
                phrase,
                "",
                "Pass1234!",
                "main",
                handcash_primitives::keys::MnemonicScheme::Brc157,
            )
            .unwrap();
        // Device B creates and switches to Account 1 while Device A holds Account 0 with a saved profile + avatar.
        let (_row_b1, _sum_b1) = svc_b.create_vault_account().unwrap();
        let png_b64 = base64::engine::general_purpose::STANDARD.encode(b"\x89PNG\r\n\x1a\navatar");
        let img_url = format!("data:image/png;base64,{png_b64}");
        svc_a
            .save_public_identity_profile(
                &sum_a0,
                &sum_a0.identity_key,
                "Primary Creator",
                "On another device",
                Some(&img_url),
            )
            .unwrap();
        assert!(svc_b
            .account_profile_for(&sum_a0.chain, 0, &sum_a0.identity_key)
            .is_none());

        let root_a0 = svc_a
            .session
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .deriver
            .root_key()
            .clone();
        let card = build_own_identity_card_v2(&svc_a, &root_a0, &sum_a0)
            .expect("signed v2 identity card built");
        let stats = ingest_identity_card(&svc_b, &sum_a0.chain, &card, Some(&sum_a0.identity_key));
        assert_eq!(stats.profiles_added, 1);
        assert_eq!(stats.cards_added, 1);

        // Device B now resolves Account 0's profile & avatar via account_profile_for!
        let resolved = svc_b
            .account_profile_for(&sum_a0.chain, 0, &sum_a0.identity_key)
            .expect("remote sibling account profile resolves on Device B");
        assert_eq!(resolved.name, "Primary Creator");
        assert_eq!(resolved.description, "On another device");
        assert_eq!(resolved.image_data_url.as_deref(), Some(img_url.as_str()));
    }

    #[test]
    fn build_account_identity_card_v2_serves_non_selected_held_wallet() {
        let dir_a = temp_dir("non-sel-a");
        let dir_b = temp_dir("non-sel-b");
        let svc_a = AppServices::open_in(dir_a, false).unwrap();
        let svc_b = AppServices::open_in(dir_b, false).unwrap();
        let phrase = "absurd avoid scissors anxiety gather lottery category door army half long cage bachelor another expect people blade school educate curtain scrub monitor lady beyond";
        let _sum_a0 = svc_a
            .restore_vault(
                "alice",
                phrase,
                "",
                "Pass1234!",
                "main",
                handcash_primitives::keys::MnemonicScheme::Brc157,
            )
            .unwrap();
        let _sum_b0 = svc_b
            .restore_vault(
                "alice",
                phrase,
                "",
                "Pass1234!",
                "main",
                handcash_primitives::keys::MnemonicScheme::Brc157,
            )
            .unwrap();

        // Device A creates Account 1, saves a profile on it, then switches back to Account 0.
        let (_acc_a1, sum_a1) = svc_a.create_vault_account().unwrap();
        svc_a
            .save_public_identity_profile(&sum_a1, &sum_a1.identity_key, "Vault Two", "Idle held wallet", None)
            .unwrap();
        svc_a.switch_vault_account(0).unwrap();

        let root_a1 = svc_a
            .session
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .vault
            .master
            .account_private_key(1)
            .unwrap();
        let card = build_account_identity_card_v2(&svc_a, &root_a1, "main", 1)
            .expect("signed v2 card built for non-selected locally held account");
        let stats = ingest_identity_card(&svc_b, "main", &card, Some(&sum_a1.identity_key));
        assert_eq!(stats.profiles_added, 1);
        assert_eq!(stats.cards_added, 1);

        let resolved = svc_b
            .account_profile_for("main", 1, &sum_a1.identity_key)
            .expect("non-selected account profile resolved on Device B");
        assert_eq!(resolved.name, "Vault Two");
        assert_eq!(resolved.description, "Idle held wallet");
    }

    #[test]
    fn brc29_payment_notice_wire_roundtrip_and_recipient_ingest_verify_script() {
        use handcash_bitcoin::beef::Beef;
        use handcash_bitcoin::signer::p2pkh_locking_script_from_pubkey;
        use handcash_bitcoin::tx::{Transaction, TxInput, TxOutput};
        let dir_a = temp_dir("brc29-send");
        let dir_b = temp_dir("brc29-recv");
        let svc_a = AppServices::open_in(dir_a, true).unwrap();
        let svc_b = AppServices::open_in(dir_b, true).unwrap();
        let phrase = "absurd avoid scissors anxiety gather lottery category door army half long cage bachelor another expect people blade school educate curtain scrub monitor lady beyond";
        let sum_a = svc_a
            .restore_vault(
                "alice",
                phrase,
                "",
                "Pass1234!",
                "test",
                handcash_primitives::keys::MnemonicScheme::Brc157,
            )
            .unwrap();
        let _sum_b0 = svc_b
            .restore_vault(
                "bob",
                phrase,
                "",
                "Pass1234!",
                "test",
                handcash_primitives::keys::MnemonicScheme::Brc157,
            )
            .unwrap();
        let (_acc_b1, sum_b) = svc_b.create_vault_account().unwrap();

        let deriver_a = svc_a.session.lock().unwrap().as_ref().unwrap().deriver.clone();
        let deriver_b = svc_b.session.lock().unwrap().as_ref().unwrap().deriver.clone();
        let (script, cp, self_spec, remit_opt) = svc_a
            .resolve_send_recipient_detailed(&sum_b.identity_key, 250_000, &sum_a, &deriver_a)
            .unwrap();
        assert!(self_spec.is_none());
        assert_eq!(cp.as_deref(), Some(sum_b.identity_key.as_str()));
        let remit = remit_opt.expect("peer send must return BRC-29 remittance");

        // Build a synthetic SPV-valid tx anchored on genesis where the recipient's output was shuffled to vout 1.
        let genesis_hex = concat!(
            "01000000010000000000000000000000000000000000000000000000000000000000000000ffffffff4d",
            "04ffff001d0104455468652054696d65732030332f4a616e2f32303039204368616e63656c6c6f72206f6e206272696e6b206f66207365636f6e64206261696c6f757420666f722062616e6b73",
            "ffffffff0100f2052a0100000043",
            "4104678afdb0fe5548271967f1a67130b7105cd6a828e03909a67962e0ea1f61deb649f6bc3f4cef38c4f35504e51ec112de5c384df7ba0b8d578a4c702b6bf11d5fac00000000"
        );
        let genesis_raw = decode_hex(genesis_hex).unwrap();
        let genesis_tx = Transaction::from_bytes(&genesis_raw).unwrap();
        let genesis_txid = genesis_tx.txid_hex().unwrap();
        let genesis_bump = handcash_bitcoin::bump::Bump {
            block_height: 0,
            path: vec![vec![handcash_bitcoin::bump::BumpLeaf {
                offset: 0,
                hash: Some(genesis_tx.txid_internal_bytes().unwrap()),
                txid: true,
                duplicate: false,
            }]],
        };
        let dummy_pk = decode_hex(&deriver_a.root_key().public_key_hex().unwrap()).unwrap();
        let dummy_change_script = p2pkh_locking_script_from_pubkey(&dummy_pk);
        let tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: genesis_txid,
                prev_vout: 0,
                unlocking_script: vec![0x51],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![
                TxOutput { satoshis: 10_000, locking_script: dummy_change_script },
                TxOutput { satoshis: 250_000, locking_script: script.clone() },
            ],
            lock_time: 0,
        };
        let raw = tx.to_bytes().unwrap();
        let mut beef = Beef::default();
        beef.merge_raw_tx(&genesis_raw).unwrap();
        beef.bumps.push(genesis_bump);
        let txid = beef.merge_raw_tx(&raw).unwrap();
        beef.link_matching_bumps();
        let atomic = beef.to_atomic_bytes(&txid).unwrap();

        let notice = StoredPeerBrc29Notice {
            txid: txid.clone(),
            output_index: 1,
            satoshis: 250_000,
            recipient_identity_key: sum_b.identity_key.clone(),
            derivation_prefix: remit.derivation_prefix.clone(),
            derivation_suffix: remit.derivation_suffix.clone(),
            messagebox: None,
            memo: "Dinner split".into(),
            status: "pending".into(),
            created_at_ms: now_ms(),
            delivered_at_ms: None,
        };
        let wire = build_brc29_payment_wire_body(&notice, Some(&atomic));
        assert!(wire.starts_with(WIRE_MESSAGE_PREFIX));
        let sealed = seal_peer_message(
            deriver_a.root_key(),
            &sum_b.identity_key,
            &wire,
            &iso_utc_from_ms(now_ms()),
        )
        .unwrap();
        let (opened, is_sealed) =
            open_peer_message(deriver_b.root_key(), &sealed, Some(&sum_a.identity_key))
                .expect("recipient opens sealed payment notice");
        assert!(is_sealed);
        let parsed = parse_inbound_brc29_payment(&opened).expect("valid BRC-29 notice");
        assert_eq!(parsed.txid, txid);
        assert_eq!(parsed.output_index, 1);
        assert_eq!(parsed.satoshis, Some(250_000));

        // Recipient verifies script & ingests into WalletEngine (offline unit test: broadcast_unconfirmed=false).
        let added = svc_b
            .engine
            .block_on(ingest_inbound_brc29_payment(
                &svc_b,
                &sum_b,
                &deriver_b,
                &sum_a.identity_key,
                &parsed,
                false,
            ))
            .unwrap();
        assert!(added);
        let bal = svc_b
            .engine
            .block_on(svc_b.engine.read_balance(&sum_b.account_id, sum_b.generation))
            .unwrap();
        assert_eq!(bal.displayed_sats, 250_000);

        // Second ingest is idempotent (returns Ok(false)).
        let added_again = svc_b
            .engine
            .block_on(ingest_inbound_brc29_payment(
                &svc_b,
                &sum_b,
                &deriver_b,
                &sum_a.identity_key,
                &parsed,
                false,
            ))
            .unwrap();
        assert!(!added_again);

        // Wrong derivation prefix must fail closed.
        let mut bad = parsed.clone();
        bad.derivation_prefix = "AAAAAAAAAAAAAAAA".into();
        assert!(svc_b
            .engine
            .block_on(ingest_inbound_brc29_payment(
                &svc_b,
                &sum_b,
                &deriver_b,
                &sum_a.identity_key,
                &bad,
                false,
            ))
            .is_err());
    }

    #[test]
    fn peer_item_transfer_notice_wire_and_ingest_round_trip() {
        let dir_a = temp_dir("item-a");
        let dir_b = temp_dir("item-b");
        let svc_a = AppServices::open_in(dir_a, false).unwrap();
        let svc_b = AppServices::open_in(dir_b, false).unwrap();
        let (sum_a, _) = svc_a.create_vault("alice", "pass1234", "main").unwrap();
        let (sum_b, _) = svc_b.create_vault("bob", "pass1234", "main").unwrap();
        let deriver_a = svc_a.session.lock().unwrap().as_ref().unwrap().deriver.clone();
        let deriver_b = svc_b.session.lock().unwrap().as_ref().unwrap().deriver.clone();

        let prefix = "aXRlbXByZWZpeA==";
        let suffix = "aXRlbXN1ZmZpeA==";
        let key_id = format!("{prefix} {suffix}");
        let dest_pk = deriver_a
            .derive_public_key(
                handcash_engine::send::BRC29_PROTOCOL,
                &key_id,
                Counterparty::PublicKeyHex(sum_b.identity_key.clone()),
                false,
            )
            .unwrap();
        let dest_script = handcash_bitcoin::signer::p2pkh_locking_script_from_pubkey(&dest_pk);

        // Build a synthetic SPV-valid 1-sat item transfer tx + parent tx anchored on genesis in AtomicBEEF.
        let genesis_hex = concat!(
            "01000000010000000000000000000000000000000000000000000000000000000000000000ffffffff4d",
            "04ffff001d0104455468652054696d65732030332f4a616e2f32303039204368616e63656c6c6f72206f6e206272696e6b206f66207365636f6e64206261696c6f757420666f722062616e6b73",
            "ffffffff0100f2052a0100000043",
            "4104678afdb0fe5548271967f1a67130b7105cd6a828e03909a67962e0ea1f61deb649f6bc3f4cef38c4f35504e51ec112de5c384df7ba0b8d578a4c702b6bf11d5fac00000000"
        );
        let genesis_raw = handcash_primitives::encoding::decode_hex(genesis_hex).unwrap();
        let genesis_tx = handcash_bitcoin::tx::Transaction::from_bytes(&genesis_raw).unwrap();
        let genesis_txid = genesis_tx.txid_hex().unwrap();
        let genesis_bump = handcash_bitcoin::bump::Bump {
            block_height: 0,
            path: vec![vec![handcash_bitcoin::bump::BumpLeaf {
                offset: 0,
                hash: Some(genesis_tx.txid_internal_bytes().unwrap()),
                txid: true,
                duplicate: false,
            }]],
        };
        let parent_sk = deriver_a.root_key();
        let parent_pk = parent_sk.public_key_compressed().unwrap();
        let parent_script = handcash_bitcoin::signer::p2pkh_locking_script_from_pubkey(&parent_pk);
        let parent_tx = handcash_bitcoin::tx::Transaction {
            version: 1,
            inputs: vec![handcash_bitcoin::tx::TxInput {
                prev_txid: genesis_txid,
                prev_vout: 0,
                unlocking_script: vec![0x51],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![handcash_bitcoin::tx::TxOutput {
                satoshis: 1,
                locking_script: parent_script.clone(),
            }],
            lock_time: 0,
        };
        let parent_raw = parent_tx.to_bytes().unwrap();
        let parent_txid = parent_tx.txid_hex().unwrap();
        let mut xfer_tx = handcash_bitcoin::tx::Transaction {
            version: 1,
            inputs: vec![handcash_bitcoin::tx::TxInput {
                prev_txid: parent_txid.clone(),
                prev_vout: 0,
                unlocking_script: Vec::new(),
                sequence: 0xffff_ffff,
            }],
            outputs: vec![handcash_bitcoin::tx::TxOutput {
                satoshis: 1,
                locking_script: dest_script,
            }],
            lock_time: 0,
        };
        handcash_bitcoin::signer::sign_p2pkh_input(
            &mut xfer_tx,
            0,
            parent_sk,
            &parent_script,
            1,
            handcash_bitcoin::signer::SIGHASH_ALL_FORKID,
        )
        .unwrap();
        let xfer_raw = xfer_tx.to_bytes().unwrap();
        let mut beef = handcash_bitcoin::beef::Beef::default();
        beef.merge_raw_tx(&genesis_raw).unwrap();
        beef.bumps.push(genesis_bump);
        beef.merge_raw_tx(&parent_raw).unwrap();
        let txid = beef.merge_raw_tx(&xfer_raw).unwrap();
        beef.link_matching_bumps();
        let atomic = beef.to_atomic_bytes(&txid).unwrap();

        let origin = format!("{parent_txid}.0");
        let notice = StoredPeerItemNotice {
            txid: txid.clone(),
            recipient_identity_key: sum_b.identity_key.clone(),
            messagebox: None,
            items: vec![StoredPeerItemOutput {
                vout: 0,
                name: "Alpha Sword".into(),
                origin: origin.clone(),
                derivation_prefix: prefix.into(),
                derivation_suffix: suffix.into(),
                collection_id: None,
                provenance: None,
            }],
            status: "pending".into(),
            created_at_ms: now_ms(),
            delivered_at_ms: None,
        };
        let wire = build_brc29_item_wire_body(&notice, &sum_a.identity_key, Some(&atomic));
        assert!(wire.starts_with(WIRE_MESSAGE_PREFIX));
        // Must not be mis-parsed as a BSV payment.
        assert!(parse_inbound_brc29_payment(&wire).is_none());

        let sealed = seal_peer_message(
            deriver_a.root_key(),
            &sum_b.identity_key,
            &wire,
            &iso_utc_from_ms(now_ms()),
        )
        .unwrap();
        let (opened, is_sealed) =
            open_peer_message(deriver_b.root_key(), &sealed, Some(&sum_a.identity_key)).unwrap();
        assert!(is_sealed);
        let parsed = parse_inbound_brc29_item(&opened).expect("valid BRC-29 item notice");
        assert_eq!(parsed.txid, txid);
        assert_eq!(parsed.outputs.len(), 1);
        assert_eq!(parsed.outputs[0].name, "Alpha Sword");
        assert_eq!(parsed.outputs[0].origin, origin);

        let added = svc_b
            .engine
            .block_on(ingest_inbound_brc29_item(
                &svc_b,
                &sum_b,
                &deriver_b,
                &sum_a.identity_key,
                &parsed,
                false,
            ))
            .unwrap();
        assert_eq!(added, 1);
        let page = svc_b
            .engine
            .block_on(svc_b.engine.read_items_page(&sum_b.account_id, sum_b.generation, "1sat".into(), None, 20))
            .unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].name, "Alpha Sword");
        assert_eq!(page.items[0].authenticity_status, "unproven");

        // Idempotent second ingest.
        let again = svc_b
            .engine
            .block_on(ingest_inbound_brc29_item(
                &svc_b,
                &sum_b,
                &deriver_b,
                &sum_a.identity_key,
                &parsed,
                false,
            ))
            .unwrap();
        assert_eq!(again, 0);
    }

    #[test]
    fn messagebox_url_validation_and_authrite_host_check_enforce_strict_rules() {
        assert!(messagebox_host_allows_authrite("https://handcash.io/services/v1/messagebox"));
        assert!(messagebox_host_allows_authrite("https://brc-cloud.bcryderman.workers.dev/v1/messagebox"));
        assert!(messagebox_host_allows_authrite("https://brc-cloud.handcash.io/v1/messagebox"));
        assert!(messagebox_host_allows_authrite("/v1/messagebox"));
        assert!(!messagebox_host_allows_authrite("https://handcash.io/other/v1/messagebox"));
        assert!(!messagebox_host_allows_authrite("https://handcash.io/services2/v1/messagebox"));
        assert!(!messagebox_host_allows_authrite("http://handcash.io/services/v1/messagebox"));
        assert!(!messagebox_host_allows_authrite("https://user@handcash.io/services/v1/messagebox"));
        assert!(!messagebox_host_allows_authrite("https://evil.example/v1/messagebox"));
        assert!(!messagebox_host_allows_authrite("http://brc-cloud.bcryderman.workers.dev/v1/messagebox"));
        assert!(!messagebox_host_allows_authrite("http://brc-cloud.handcash.io/v1/messagebox"));
        assert!(!messagebox_host_allows_authrite("https://user@brc-cloud.bcryderman.workers.dev/v1/messagebox"));
        assert!(!messagebox_host_allows_authrite("//evil.example/v1/messagebox"));

        let dir = std::env::temp_dir().join(format!("hc-msgbox-default-{}", now_ms()));
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        assert_eq!(
            default_messagebox_base(&svc),
            "https://handcash.io/services/v1/messagebox"
        );
        // Setting HandCash's official identity key or legacy workers.dev URL heals to handcash.io/services.
        assert_eq!(
            crate::service_directory::set_messagebox_provider(
                &svc,
                Some(crate::service_directory::HANDCASH_SERVICE_ROOT_KEY)
            )
            .unwrap(),
            None
        );
        assert_eq!(
            crate::service_directory::set_messagebox_provider(
                &svc,
                Some("https://brc-cloud.bcryderman.workers.dev/v1/messagebox")
            )
            .unwrap(),
            None
        );
        assert_eq!(
            default_messagebox_base(&svc),
            "https://handcash.io/services/v1/messagebox"
        );
        // Custom HTTPS override is honored and resettable.
        assert_eq!(
            crate::service_directory::set_messagebox_provider(&svc, Some("https://mb.example"))
                .unwrap(),
            Some("https://mb.example".to_string())
        );
        assert_eq!(default_messagebox_base(&svc), "https://mb.example/v1/messagebox");
        assert_eq!(crate::service_directory::set_messagebox_provider(&svc, None).unwrap(), None);
        let _ = std::fs::remove_dir_all(&dir);

        let fb = "https://brc-cloud.bcryderman.workers.dev/v1/messagebox";
        assert_eq!(
            normalize_peer_messagebox_base(Some("https://peer.example"), fb),
            "https://peer.example/v1/messagebox"
        );
        assert_eq!(
            normalize_peer_messagebox_base(Some("http://127.0.0.1:4444"), fb),
            "http://127.0.0.1:4444/v1/messagebox"
        );
        for bad in [
            "http://evil.example",
            "http://127.0.0.1.evil.tld",
            "http://localhost@evil.example",
            "https://user:pass@peer.example",
            "javascript:alert(1)",
        ] {
            assert_eq!(normalize_peer_messagebox_base(Some(bad), fb), fb, "must fall back for {bad}");
        }
    }

    #[test]
    fn brc33_auth_headers_reject_invalid_methods_and_open_peer_message_binds_brc78_sender() {
        let alice = SecretKeyBytes::random();
        let bob = SecretKeyBytes::random();
        let eve = SecretKeyBytes::random();
        assert!(build_messagebox_auth_headers(&alice, "POST", "inbox", 1000).is_err());
        assert!(build_messagebox_auth_headers(&alice, "sendMessage", "", 1000).is_err());
        assert!(build_messagebox_auth_headers(&alice, "sendMessage", "inbox", 1000).is_ok());

        let alice_ik = alice.public_key_hex().unwrap().to_ascii_lowercase();
        let bob_ik = bob.public_key_hex().unwrap().to_ascii_lowercase();
        let sealed = seal_peer_message(&alice, &bob_ik, "hello bob", "2026-01-01T00:00:00.000Z").unwrap();
        assert_eq!(
            open_peer_message(&bob, &sealed, Some(&alice_ik)),
            Some(("hello bob".to_string(), true))
        );

        // Splice Eve's BRC-78 ciphertext into Alice's signed metadata envelope -> MUST be rejected.
        let mut spliced: Value = serde_json::from_str(&sealed).unwrap();
        let eve_ct = brc78_encrypt(b"spoofed from eve", &eve, &bob_ik).unwrap();
        spliced["content"] = Value::String(base64::engine::general_purpose::STANDARD.encode(&eve_ct));
        let spliced_str = spliced.to_string();
        assert!(open_peer_message(&bob, &spliced_str, Some(&alice_ik)).is_none());
        assert!(open_peer_message(&bob, &spliced_str, None).is_none());
    }

    #[test]
    fn brc103_initial_response_and_brc104_response_verify_and_reject_forgeries() {
        let client_sk = SecretKeyBytes::random();
        let server_sk = SecretKeyBytes::random();
        let client_ik = client_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let server_ik = server_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let server_deriver = KeyDeriver::new(server_sk);

        let client_nonce_raw = [0x11u8; 32];
        let server_nonce_raw = [0x22u8; 32];
        let client_nonce = base64::engine::general_purpose::STANDARD.encode(client_nonce_raw);
        let server_nonce = base64::engine::general_purpose::STANDARD.encode(server_nonce_raw);
        let mut preimage = Vec::with_capacity(64);
        preimage.extend_from_slice(&client_nonce_raw);
        preimage.extend_from_slice(&server_nonce_raw);
        let sig = server_deriver
            .create_signature(
                (2, "auth message signature"),
                &format!("{client_nonce} {server_nonce}"),
                Counterparty::PublicKeyHex(client_ik.clone()),
                Some(&preimage),
                None,
            )
            .unwrap();
        let valid_resp = json!({
            "version": "0.1",
            "messageType": "initialResponse",
            "identityKey": server_ik,
            "initialNonce": server_nonce,
            "yourNonce": client_nonce,
            "signature": encode_hex(&sig),
        });
        let session = verify_brc103_initial_response(&client_sk, &client_nonce, &valid_resp).unwrap();
        assert_eq!(session.peer_identity_key, server_ik);

        // Tampered signature must fail closed.
        let mut bad_sig = valid_resp.clone();
        bad_sig["signature"] = json!("3044022000");
        assert!(verify_brc103_initial_response(&client_sk, &client_nonce, &bad_sig).is_err());

        // Wrong yourNonce must fail closed.
        let mut bad_nonce = valid_resp.clone();
        bad_nonce["yourNonce"] = json!("AAAA");
        assert!(verify_brc103_initial_response(&client_sk, &client_nonce, &bad_nonce).is_err());

        // Server requesting certificates must be refused.
        let mut cert_req = valid_resp.clone();
        cert_req["requestedCertificates"] = json!({ "certifiers": [server_ik], "types": {} });
        assert!(verify_brc103_initial_response(&client_sk, &client_nonce, &cert_req).is_err());

        // BRC-104 response signature verification.
        let req_id = [0x33u8; 32];
        let req_nonce = base64::engine::general_purpose::STANDARD.encode([0x44u8; 32]);
        let resp_nonce = base64::engine::general_purpose::STANDARD.encode([0x55u8; 32]);
        let resp_body = br#"{"messages":[]}"#;
        let payload = serialize_brc104_response(&req_id, 200, &[], resp_body);
        let resp_sig = server_deriver
            .create_signature(
                (2, "auth message signature"),
                &format!("{req_nonce} {resp_nonce}"),
                Counterparty::PublicKeyHex(client_ik),
                Some(&payload),
                None,
            )
            .unwrap();
        let headers = vec![
            ("x-bsv-auth-identity-key".into(), session.peer_identity_key.clone()),
            ("x-bsv-auth-your-nonce".into(), req_nonce.clone()),
            ("x-bsv-auth-nonce".into(), resp_nonce),
            ("x-bsv-auth-request-id".into(), base64::engine::general_purpose::STANDARD.encode(req_id)),
            ("x-bsv-auth-signature".into(), encode_hex(&resp_sig)),
        ];
        assert!(verify_brc104_response_headers(&client_sk, &session, &req_nonce, &req_id, 200, &headers, resp_body).is_ok());
        assert!(verify_brc104_response_headers(&client_sk, &session, &req_nonce, &req_id, 200, &headers, b"{\"messages\":[1]}").is_err());
    }

    #[test]
    fn card_request_cooldown_persists_across_in_memory_reset() {
        let dir = temp_dir("card-req-cooldown");
        let svc = AppServices::open_in(dir, true).unwrap();
        let sender_ik = "02".to_string() + &"aa".repeat(32);
        let peer_ik = "03".to_string() + &"bb".repeat(32);
        let t0 = 1_700_000_000_000i64;
        assert!(should_send_card_request(&svc, &sender_ik, &peer_ik, false, t0));
        // 10 minutes later: blocked under 6-hour auto cooldown.
        assert!(!should_send_card_request(&svc, &sender_ik, &peer_ik, false, t0 + 10 * 60 * 1000));
        // Simulate process restart by clearing in-memory cache: durable cache still blocks flood.
        if let Some(m) = LAST_CARD_REQUESTED.get() {
            m.lock().unwrap().clear();
        }
        assert!(!should_send_card_request(&svc, &sender_ik, &peer_ik, false, t0 + 30 * 60 * 1000));
        // After full 6-hour cooldown: allowed again.
        assert!(should_send_card_request(&svc, &sender_ik, &peer_ik, false, t0 + CARD_REQUEST_COOLDOWN_MS + 1));
    }

    #[test]
    fn poll_brc29_inbox_drains_past_100_identity_card_messages_and_ingests_payment() {
        use handcash_bitcoin::beef::Beef;
        use handcash_bitcoin::signer::p2pkh_locking_script_from_pubkey;
        use handcash_bitcoin::tx::{Transaction, TxInput, TxOutput};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let dir_a = temp_dir("inbox-drain-a");
        let dir_b = temp_dir("inbox-drain-b");
        let svc_a = AppServices::open_in(dir_a, false).unwrap();
        let svc_b = AppServices::open_in(dir_b, false).unwrap();
        let phrase = "absurd avoid scissors anxiety gather lottery category door army half long cage bachelor another expect people blade school educate curtain scrub monitor lady beyond";
        let sum_a = svc_a
            .restore_vault(
                "alice",
                phrase,
                "",
                "Pass1234!",
                "main",
                handcash_primitives::keys::MnemonicScheme::Brc157,
            )
            .unwrap();
        let _sum_b0 = svc_b
            .restore_vault(
                "bob",
                phrase,
                "",
                "Pass1234!",
                "main",
                handcash_primitives::keys::MnemonicScheme::Brc157,
            )
            .unwrap();
        let (_acc_b1, sum_b) = svc_b.create_vault_account().unwrap();

        let deriver_a = svc_a.session.lock().unwrap().as_ref().unwrap().deriver.clone();
        let (script, _, _, remit_opt) = svc_a
            .resolve_send_recipient_detailed(&sum_b.identity_key, 139_082, &sum_a, &deriver_a)
            .unwrap();
        let remit = remit_opt.unwrap();

        // Build a synthetic SPV-valid tx anchored on genesis.
        let genesis_hex = concat!(
            "01000000010000000000000000000000000000000000000000000000000000000000000000ffffffff4d",
            "04ffff001d0104455468652054696d65732030332f4a616e2f32303039204368616e63656c6c6f72206f6e206272696e6b206f66207365636f6e64206261696c6f757420666f722062616e6b73",
            "ffffffff0100f2052a0100000043",
            "4104678afdb0fe5548271967f1a67130b7105cd6a828e03909a67962e0ea1f61deb649f6bc3f4cef38c4f35504e51ec112de5c384df7ba0b8d578a4c702b6bf11d5fac00000000"
        );
        let genesis_raw = decode_hex(genesis_hex).unwrap();
        let genesis_tx = Transaction::from_bytes(&genesis_raw).unwrap();
        let genesis_txid = genesis_tx.txid_hex().unwrap();
        let genesis_bump = handcash_bitcoin::bump::Bump {
            block_height: 0,
            path: vec![vec![handcash_bitcoin::bump::BumpLeaf {
                offset: 0,
                hash: Some(genesis_tx.txid_internal_bytes().unwrap()),
                txid: true,
                duplicate: false,
            }]],
        };
        let dummy_pk = decode_hex(&deriver_a.root_key().public_key_hex().unwrap()).unwrap();
        let tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: genesis_txid,
                prev_vout: 0,
                unlocking_script: vec![0x51],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![
                TxOutput { satoshis: 10_000, locking_script: p2pkh_locking_script_from_pubkey(&dummy_pk) },
                TxOutput { satoshis: 139_082, locking_script: script },
            ],
            lock_time: 0,
        };
        let mut beef = Beef::default();
        beef.merge_raw_tx(&genesis_raw).unwrap();
        beef.bumps.push(genesis_bump);
        let txid = beef.merge_raw_tx(&tx.to_bytes().unwrap()).unwrap();
        beef.link_matching_bumps();
        let atomic = beef.to_atomic_bytes(&txid).unwrap();
        assert!(notice_atomic_beef(&txid, tx.to_bytes().unwrap()).is_none());
        assert!(notice_atomic_beef(&"01".repeat(32), atomic.clone()).is_none());
        assert_eq!(notice_atomic_beef(&txid, beef.to_bytes().unwrap()), Some(atomic.clone()));
        assert_eq!(notice_atomic_beef(&txid, atomic.clone()), Some(atomic.clone()));

        // Seed 105 identity-card spam messages BEFORE the BRC-29 payment notice (row #106, past LIMIT 100).
        let mut seeded: Vec<Value> = Vec::new();
        let card_req_sealed = seal_peer_message(
            deriver_a.root_key(),
            &sum_b.identity_key,
            IDENTITY_CARD_REQUEST,
            "2026-12-17T10:00:00.000Z",
        )
        .unwrap();
        for i in 0..105 {
            seeded.push(json!({
                "messageId": format!("spam-{i}"),
                "sender": sum_a.identity_key,
                "body": card_req_sealed,
                "createdAt": 1_797_000_000_000i64 + i,
            }));
        }
        let notice = StoredPeerBrc29Notice {
            txid: txid.clone(),
            output_index: 1,
            satoshis: 139_082,
            recipient_identity_key: sum_b.identity_key.clone(),
            derivation_prefix: remit.derivation_prefix.clone(),
            derivation_suffix: remit.derivation_suffix.clone(),
            messagebox: None,
            memo: "Past-100 payment".into(),
            status: "delivered".into(),
            created_at_ms: now_ms(),
            delivered_at_ms: Some(now_ms()),
        };
        let pay_wire = build_brc29_payment_wire_body(&notice, Some(&atomic));
        let pay_sealed = seal_peer_message(
            deriver_a.root_key(),
            &sum_b.identity_key,
            &pay_wire,
            "2026-12-17T10:05:00.000Z",
        )
        .unwrap();
        seeded.push(json!({
            "messageId": "pay-106",
            "sender": sum_a.identity_key,
            "body": pay_sealed,
            "createdAt": 1_797_500_000_000i64,
        }));

        let inbox_state = Arc::new(Mutex::new(seeded));
        let send_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let inbox_srv = Arc::clone(&inbox_state);
        let sends_srv = Arc::clone(&send_count);

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = tokio::spawn(async move {
                loop {
                    let Ok((mut sock, _)) = listener.accept().await else { break };
                    let inbox = Arc::clone(&inbox_srv);
                    let sends = Arc::clone(&sends_srv);
                    tokio::spawn(async move {
                        let mut buf = vec![0u8; 65_536];
                        let mut total = 0usize;
                        loop {
                            let Ok(n) = sock.read(&mut buf[total..]).await else { return };
                            if n == 0 { break; }
                            total += n;
                            let text = String::from_utf8_lossy(&buf[..total]);
                            if let Some(hdr_end) = text.find("\r\n\r\n") {
                                let cl: usize = text[..hdr_end]
                                    .lines()
                                    .find_map(|l| {
                                        let (k, v) = l.split_once(':')?;
                                        k.trim().eq_ignore_ascii_case("content-length").then(|| v.trim().parse().ok()).flatten()
                                    })
                                    .unwrap_or(0);
                                if total >= hdr_end + 4 + cl {
                                    break;
                                }
                            }
                        }
                        let req = String::from_utf8_lossy(&buf[..total]);
                        let first_line = req.lines().next().unwrap_or("");
                        let body_str = req.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");
                        let (status, resp_body) = if first_line.contains("/v1/messagebox/listMessages") {
                            let g = inbox.lock().unwrap();
                            let page: Vec<Value> = g.iter().take(100).cloned().collect();
                            ("200 OK", json!({ "status": "success", "messages": page }).to_string())
                        } else if first_line.contains("/v1/messagebox/acknowledgeMessage") {
                            let parsed: Value = serde_json::from_str(body_str).unwrap_or(Value::Null);
                            let ids: HashSet<String> = parsed
                                .get("messageIds")
                                .and_then(Value::as_array)
                                .map(|a| a.iter().filter_map(|v| v.as_str().map(ToString::to_string)).collect())
                                .unwrap_or_default();
                            let mut g = inbox.lock().unwrap();
                            g.retain(|m| !m.get("messageId").and_then(Value::as_str).is_some_and(|id| ids.contains(id)));
                            ("200 OK", json!({ "status": "success" }).to_string())
                        } else if first_line.contains("/v1/messagebox/sendMessage") {
                            sends.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            ("200 OK", json!({ "status": "success", "messageId": "sent-1" }).to_string())
                        } else {
                            ("404 Not Found", json!({ "error": "not-found" }).to_string())
                        };
                        let http = format!(
                            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                            resp_body.len()
                        );
                        let _ = sock.write_all(http.as_bytes()).await;
                    });
                }
            });

            let base = format!("http://127.0.0.1:{port}");
            let _ = svc_b.durable.set(WALLET_CONFIG_KEY, &json!({ "historyBaseUrl": base }).to_string(), false);
            let _ = svc_a.durable.set(WALLET_CONFIG_KEY, &json!({ "historyBaseUrl": base }).to_string(), false);

            // 1. Poll Bob's inbox: must drain all 105 identity-card messages AND ingest row #106!
            let ingested = poll_active_account_brc29_inbox_inner(&svc_b, false, false).await;
            assert_eq!(ingested, 1, "BRC-29 payment at row #106 must be ingested past 100 card requests");
            assert!(inbox_state.lock().unwrap().is_empty(), "all 106 inbox messages must be ACKed");
            assert!(send_count.load(std::sync::atomic::Ordering::SeqCst) <= 1, "duplicate card requests must trigger at most 1 reply");
            let bal = svc_b.engine.read_balance(&sum_b.account_id, sum_b.generation).await.unwrap();
            assert_eq!(bal.spendable_sats, 139_082);

            // 2. Resend an already-delivered outbound BRC-29 notice from Alice.
            let before_sends = send_count.load(std::sync::atomic::Ordering::SeqCst);
            let mut notice = notice;
            notice.messagebox = Some(base);
            save_brc29_payment_notice(&svc_a, &sum_a.chain, &sum_a.identity_key, notice);
            let resend_msg = resend_brc29_payment_notice(&svc_a, &txid).await.unwrap();
            assert!(resend_msg.contains("139082 sats"));
            assert!(resend_msg.contains("HandCash inbox only"));
            let saved =
                load_brc29_payment_notice(&svc_a, &sum_a.chain, &sum_a.identity_key, &txid).unwrap();
            assert_eq!(saved.status, "inbox_only");
            assert_eq!(saved.delivered_at_ms, None);
            assert_eq!(send_count.load(std::sync::atomic::Ordering::SeqCst), before_sends + 1);

            // A forced background sweep must not re-send the accepted channel.
            flush_pending_brc29_payment_notices_with_options(&svc_a, true).await;
            assert_eq!(send_count.load(std::sync::atomic::Ordering::SeqCst), before_sends + 1);

            // A proof becomes available. Retry just the missing notice, then no-op.
            assert!(crate::native_services::notice_journal_settled(
                &svc_a, &sum_a.chain, &sum_a.identity_key, &txid, saved.output_index,
            ));
            svc_a.engine.upsert_tx_blob(
                &sum_a.account_id, sum_a.generation, txid.clone(), "beef".into(), atomic,
            ).await.unwrap();
            let sent = resend_brc29_payment_notice(&svc_a, &txid).await.unwrap();
            assert!(sent.contains("Both inboxes accepted"));
            let final_notice =
                load_brc29_payment_notice(&svc_a, &sum_a.chain, &sum_a.identity_key, &txid).unwrap();
            assert_eq!(final_notice.status, "delivered");
            let channels = payment_receipts(&svc_a, &sum_a.chain, &sum_a.identity_key, &final_notice);
            assert!(channels.inbox && channels.payment_inbox);
            let mut another = final_notice.clone();
            another.output_index += 1;
            assert_eq!(
                payment_receipts(&svc_a, &sum_a.chain, &sum_a.identity_key, &another),
                NoticeChannelDelivery::default(),
            );
            assert!(final_notice.delivered_at_ms.is_some());
            let done = resend_brc29_payment_notice(&svc_a, &txid).await.unwrap();
            assert!(done.contains("already accepted"));
            assert_eq!(send_count.load(std::sync::atomic::Ordering::SeqCst), before_sends + 2);

            server.abort();
        });
    }

    #[test]
    fn lean_notice_settles_without_claiming_peerpay_delivery() {
        let mut ch = NoticeChannelDelivery::default();
        assert_eq!(ch.settled_status(false), None);
        ch.inbox = true;
        assert_eq!(ch.settled_status(false), Some("inbox_only"));
        assert_eq!(ch.settled_status(true), None);
        ch.payment_inbox = true;
        assert_eq!(ch.settled_status(true), Some("delivered"));
        assert_eq!(ch.settled_status(false), Some("delivered"));
        ch.inbox = false;
        assert_eq!(ch.settled_status(true), None);
    }

    #[test]
    fn notice_recovery_prunes_only_unrelated_history_and_keeps_valid_bytes() {
        use handcash_bitcoin::beef::{Beef, ATOMIC_BEEF_PREFIX, BEEF_V1_MAGIC};
        use handcash_bitcoin::tx::{Transaction, TxInput, TxOutput};

        let parent = Transaction {
            version: 1,
            inputs: vec![],
            outputs: vec![TxOutput { satoshis: 10, locking_script: vec![0x51] }],
            lock_time: 0,
        };
        let payment = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: parent.txid_hex().unwrap(),
                prev_vout: 0,
                unlocking_script: vec![],
                sequence: u32::MAX,
            }],
            outputs: vec![TxOutput { satoshis: 9, locking_script: vec![0x51] }],
            lock_time: 0,
        };
        let txid = payment.txid_hex().unwrap();
        let mut graph = Beef::default();
        let parent_id = graph.merge_raw_tx(&parent.to_bytes().unwrap()).unwrap();
        graph.merge_raw_tx(&payment.to_bytes().unwrap()).unwrap();
        let exact = graph.to_atomic_bytes(&txid).unwrap();
        let mut header = ATOMIC_BEEF_PREFIX.to_vec();
        header.extend(payment.txid_internal_bytes().unwrap());

        // A v1 envelope would change if we unnecessarily serialized it as v2.
        let mut v1 = header.clone();
        v1.extend(BEEF_V1_MAGIC);
        v1.extend([0, 2]); // No BUMPs, two transactions.
        for tx in [&parent, &payment] {
            v1.extend(tx.to_bytes().unwrap());
            v1.push(0);
        }
        assert_eq!(notice_atomic_beef(&txid, v1.clone()), Some(v1.clone()));
        let mut duplicate = header.clone();
        duplicate.extend(BEEF_V1_MAGIC);
        duplicate.extend([0, 2]); // Two entries for one transaction.
        for _ in 0..2 {
            duplicate.extend(payment.to_bytes().unwrap());
            duplicate.push(0);
        }

        let mut missing = header.clone();
        missing.extend(BEEF_V1_MAGIC);
        missing.extend([0, 1]);
        missing.extend(parent.to_bytes().unwrap());
        missing.push(0);

        // Neither a missing parent nor a txid-only stub is a portable proof.
        let mut partial = Beef::default();
        partial.merge_raw_tx(&payment.to_bytes().unwrap()).unwrap();
        assert!(notice_atomic_beef(&txid, partial.to_bytes().unwrap()).is_none());
        partial.fill_missing_inputs_as_txid_only(&txid);
        assert!(notice_atomic_beef(&txid, partial.to_atomic_bytes(&txid).unwrap()).is_none());

        let mut two_inputs = payment.clone();
        let mut second = payment.inputs[0].clone();
        second.prev_txid = "12".repeat(32);
        two_inputs.inputs.push(second);
        let mut split = graph.clone();
        let split_id = split.merge_raw_tx(&two_inputs.to_bytes().unwrap()).unwrap();
        assert!(notice_atomic_beef(&split_id, split.to_bytes().unwrap()).is_none());

        // The oversized historical envelope still contains a small usable proof.
        let other = Transaction {
            outputs: vec![TxOutput { satoshis: 1, locking_script: vec![0x51; MAX_INLINE_BEEF_BYTES] }],
            ..parent
        };
        let other_id = graph.merge_raw_tx(&other.to_bytes().unwrap()).unwrap();
        let mut historical = header;
        historical.extend(graph.to_bytes().unwrap());
        assert!(historical.len() > MAX_INLINE_BEEF_BYTES);
        assert_eq!(notice_atomic_beef(&txid, historical.clone()), Some(exact.clone()));
        assert_eq!(notice_atomic_beef(&txid, graph.to_bytes().unwrap()), Some(exact));
        assert!(notice_atomic_beef(&parent_id, historical.clone()).is_none());
        assert!(notice_atomic_beef(&other_id, graph.to_bytes().unwrap()).is_none());
        assert!(notice_atomic_beef(&txid, duplicate).is_none());
        assert!(notice_atomic_beef(&txid, missing).is_none());
        assert!(notice_atomic_beef(&txid, v1[..v1.len() - 1].to_vec()).is_none());
        historical.push(0);
        assert!(notice_atomic_beef(&txid, historical).is_none());
    }

    #[test]
    fn peerpay_wire_roundtrip_and_byte_array_parse() {
        let txid = "11".repeat(32);
        let notice = StoredPeerBrc29Notice {
            txid: txid.clone(),
            recipient_identity_key: "02".to_string() + &"aa".repeat(32),
            messagebox: None,
            derivation_prefix: "pfx-1".into(),
            derivation_suffix: "sfx-1".into(),
            output_index: 1,
            satoshis: 4200,
            memo: "coffee".into(),
            created_at_ms: 0,
            delivered_at_ms: None,
            status: "pending".into(),
        };
        let beef = vec![0x01, 0x02, 0x03, 0x04];
        assert!(build_peerpay_wire_body(&notice, None).is_none());
        assert!(build_peerpay_wire_body(&notice, Some(&[])).is_none());
        let padded = vec![1; MAX_INLINE_BEEF_BYTES + 1];
        assert!(build_peerpay_wire_body(&notice, Some(&padded)).is_none());
        assert!(build_peerpay_wire_body(&notice, Some(&padded[..MAX_INLINE_BEEF_BYTES])).is_some());
        let encoded = build_peerpay_wire_body(&notice, Some(&beef)).expect("peerpay json");
        // Without explicit txid on non-AtomicBEEF stub, returns None.
        assert!(parse_inbound_peerpay_payment(&encoded).is_none());
        // With explicit txid (or AtomicBEEF in production), parses cleanly.
        let mut val: Value = serde_json::from_str(&encoded).unwrap();
        val["txid"] = Value::String(txid.clone());
        let parsed = parse_inbound_peerpay_payment(&val.to_string()).expect("parsed peerpay");
        assert_eq!(parsed.txid, txid);
        assert_eq!(parsed.derivation_prefix, "pfx-1");
        assert_eq!(parsed.derivation_suffix, "sfx-1");
        assert_eq!(parsed.output_index, 1);
        assert_eq!(parsed.satoshis, Some(4200));
        assert_eq!(parsed.beef_bytes, Some(beef.clone()));
        // Also accepts `transaction` as JSON byte array.
        val["transaction"] = json!([1, 2, 3, 4]);
        let parsed_arr = parse_inbound_peerpay_payment(&val.to_string()).expect("parsed byte array");
        assert_eq!(parsed_arr.beef_bytes, Some(beef));
        // Rejects HandCash v1 envelopes.
        assert!(parse_inbound_peerpay_payment(&build_brc29_payment_wire_body(&notice, None)).is_none());
    }

    #[test]
    fn peerpay_custom_instructions_and_encrypted_message_roundtrip() {
        let sender_sk = SecretKeyBytes::from_hex(&"a1".repeat(32)).unwrap();
        let sender_pk = sender_sk.public_key_hex().unwrap();
        let recip_sk = SecretKeyBytes::from_hex(&"b2".repeat(32)).unwrap();
        let recip_pk = recip_sk.public_key_hex().unwrap();
        let sender_deriver = handcash_primitives::keys::KeyDeriver::new(sender_sk);
        let recip_deriver = handcash_primitives::keys::KeyDeriver::new(recip_sk);
        let txid = "22".repeat(32);
        let token = json!({
            "customInstructions": {
                "derivationPrefix": "std-pfx",
                "derivationSuffix": "std-sfx"
            },
            "transaction": [1, 2, 3, 4],
            "txid": txid,
            "amount": 2500,
            "outputIndex": 0,
            "note": "thanks"
        })
        .to_string();
        let ct = sender_deriver
            .encrypt(
                (1, "messagebox"),
                "1",
                handcash_primitives::keys::Counterparty::PublicKeyHex(recip_pk),
                token.as_bytes(),
            )
            .unwrap();
        let envelope = json!({
            "encryptedMessage": base64::engine::general_purpose::STANDARD.encode(ct)
        })
        .to_string();
        let decrypted = decrypt_peerpay_encrypted_message(&recip_deriver, &sender_pk, &envelope)
            .expect("decrypt standard PeerPay encryptedMessage");
        let parsed = parse_inbound_peerpay_payment(&decrypted).expect("parse customInstructions token");
        assert_eq!(parsed.txid, txid);
        assert_eq!(parsed.derivation_prefix, "std-pfx");
        assert_eq!(parsed.derivation_suffix, "std-sfx");
        assert_eq!(parsed.satoshis, Some(2500));
        assert_eq!(parsed.memo.as_deref(), Some("thanks"));
    }

    #[test]
    fn peerpay_encrypt_helper_and_ls_messagebox_host_parser() {
        let sender_sk = SecretKeyBytes::from_hex(&"c3".repeat(32)).unwrap();
        let sender_pk = sender_sk.public_key_hex().unwrap();
        let recip_sk = SecretKeyBytes::from_hex(&"d4".repeat(32)).unwrap();
        let recip_pk = recip_sk.public_key_hex().unwrap();
        let sender_deriver = handcash_primitives::keys::KeyDeriver::new(sender_sk);
        let recip_deriver = handcash_primitives::keys::KeyDeriver::new(recip_sk);
        let envelope = encrypt_peerpay_encrypted_message(&sender_deriver, &recip_pk, r#"{"ok":true}"#)
            .expect("encrypt peerpay envelope");
        let decrypted = decrypt_peerpay_encrypted_message(&recip_deriver, &sender_pk, &envelope)
            .expect("decrypt peerpay envelope");
        assert_eq!(decrypted, r#"{"ok":true}"#);

        assert_eq!(
            parse_ls_messagebox_host(&json!({ "outputs": [{ "host": "https://mb.example.com" }] })),
            Some("https://mb.example.com".into())
        );
        assert_eq!(
            parse_ls_messagebox_host(&json!({ "host": "http://insecure.example.com" })),
            None
        );
    }

    #[test]
    fn open_peer_message_detailed_reports_reasons_and_bnt_quarantine_retains_rejected_messages() {
        let sender_sk = SecretKeyBytes::from_hex(&"1a".repeat(32)).unwrap();
        let sender_pk = sender_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let recip_sk = SecretKeyBytes::from_hex(&"2b".repeat(32)).unwrap();
        let recip_pk = recip_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let other_sk = SecretKeyBytes::from_hex(&"3c".repeat(32)).unwrap();
        let other_pk = other_sk.public_key_hex().unwrap().to_ascii_lowercase();

        let sample_payload = json!({"v": 1, "t": "handle-delivery"}).to_string();
        let sealed = seal_peer_message(&sender_sk, &recip_pk, &sample_payload, "2026-12-27T00:00:00Z")
            .expect("seal peer message");

        // Wrong expected sender produces a descriptive error.
        let err_sender = open_peer_message_detailed(&recip_sk, &sealed, Some(&other_pk))
            .expect_err("mismatched expected_sender should fail");
        assert!(err_sender.contains("does not match expected sender"), "unexpected err: {err_sender}");

        // Wrong recipient produces a descriptive error.
        let err_recip = open_peer_message_detailed(&other_sk, &sealed, Some(&sender_pk))
            .expect_err("wrong recipient should fail");
        assert!(err_recip.contains("does not match active identity"), "unexpected err: {err_recip}");

        // Quarantine retains rejected messages with metadata & error reason and deduplicates by message_id.
        let dir = std::env::temp_dir().join(format!("hc-bnt-quarantine-{}", now_ms()));
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (profile, _) = svc
            .create_vault("quarantine_v", "passphrase123", "test")
            .unwrap();
        quarantine_bnt_message(
            &svc,
            &profile,
            Some("msg-123"),
            Some(&sender_pk),
            "handle-delivery",
            "INVALID: handle-delivery walletCertificate failed verification",
            &sample_payload,
        );
        quarantine_bnt_message(
            &svc,
            &profile,
            Some("msg-123"),
            Some(&sender_pk),
            "handle-delivery",
            "INVALID: handle-delivery walletCertificate failed verification",
            &sample_payload,
        );
        let items = list_quarantined_bnt_messages(&svc, &profile);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].message_id.as_deref(), Some("msg-123"));
        assert_eq!(items[0].sender_ik.as_deref(), Some(sender_pk.as_str()));
        assert_eq!(items[0].kind, "handle-delivery");
        assert_eq!(items[0].attempts, 2);
        assert!(items[0].error.contains("walletCertificate"));

        remove_quarantined_bnt_message(&svc, &profile, "msg-123");
        assert!(list_quarantined_bnt_messages(&svc, &profile).is_empty());

        // Large (>64 KiB) BNT wire body keeps subject_txid extracted before truncation.
        let big_txid = "ab".repeat(32);
        let big_payload = json!({
            "v": 1,
            "t": "transfer",
            "beef": "A".repeat(70 * 1024),
            "proof": { "subject": big_txid }
        })
        .to_string();
        quarantine_bnt_message(
            &svc,
            &profile,
            Some("msg-big"),
            Some(&sender_pk),
            "bnt-transfer",
            "INVALID: deploy tx has no input signed ALL|FORKID",
            &big_payload,
        );
        let big_items = list_quarantined_bnt_messages(&svc, &profile);
        assert_eq!(big_items.len(), 1);
        assert!(big_items[0].body_truncated);
        assert!(!big_items[0].raw_body.contains(&big_txid));
        assert_eq!(big_items[0].subject_txid.as_deref(), Some(big_txid.as_str()));

        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn brc29_item_delivery_retries_413_stripping_provenance_and_falls_back_to_default_box() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let dir_a = temp_dir("item-413-a");
        let dir_b = temp_dir("item-413-b");
        let svc_a = AppServices::open_in(dir_a.clone(), false).unwrap();
        let svc_b = AppServices::open_in(dir_b.clone(), false).unwrap();
        let sum_a = svc_a
            .create_vault("bukake", "Pass1234!", "main")
            .unwrap()
            .0;
        let sum_b = svc_b
            .create_vault("gerard", "Pass1234!", "main")
            .unwrap()
            .0;
        let root_a = svc_a
            .session
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .deriver
            .root_key()
            .clone();
        let root_b = svc_b
            .session
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .deriver
            .root_key()
            .clone();

        let txid = "4f896aed".to_string() + &"aa".repeat(28);
        let huge_prov = json!({ "version": 2, "beefB64": "A".repeat(12_000) });
        let notice = StoredPeerItemNotice {
            txid: txid.clone(),
            recipient_identity_key: sum_b.identity_key.clone(),
            // Deliberately point peer messagebox at an unreachable loopback port so fallback is exercised.
            messagebox: Some("http://127.0.0.1:9".into()),
            items: vec![StoredPeerItemOutput {
                vout: 0,
                name: "Candy Cane".into(),
                origin: format!("{txid}_0"),
                derivation_prefix: "pfx-candy".into(),
                derivation_suffix: "sfx-candy".into(),
                collection_id: None,
                provenance: Some(huge_prov),
            }],
            status: "pending".into(),
            created_at_ms: now_ms(),
            delivered_at_ms: None,
        };
        save_brc29_item_notice(&svc_a, &sum_a.chain, &sum_a.identity_key, notice.clone());

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let received_bodies: std::sync::Arc<Mutex<Vec<String>>> =
                std::sync::Arc::new(Mutex::new(Vec::new()));
            let rx_clone = std::sync::Arc::clone(&received_bodies);
            let server = tokio::spawn(async move {
                while let Ok((mut sock, _)) = listener.accept().await {
                    let rx = std::sync::Arc::clone(&rx_clone);
                    tokio::spawn(async move {
                        let mut buf = vec![0u8; 256 * 1024];
                        let mut total = 0usize;
                        while let Ok(n) = sock.read(&mut buf[total..]).await {
                            if n == 0 {
                                break;
                            }
                            total += n;
                            if let Some(hdr_end) = buf[..total].windows(4).position(|w| w == b"\r\n\r\n") {
                                let hdr = String::from_utf8_lossy(&buf[..hdr_end]);
                                let cl: usize = hdr
                                    .lines()
                                    .find_map(|l| {
                                        let (k, v) = l.split_once(':')?;
                                        k.trim().eq_ignore_ascii_case("content-length").then(|| v.trim().parse().ok()).flatten()
                                    })
                                    .unwrap_or(0);
                                if total >= hdr_end + 4 + cl {
                                    break;
                                }
                            }
                        }
                        let req = String::from_utf8_lossy(&buf[..total]);
                        let first_line = req.lines().next().unwrap_or("");
                        let body_str = req.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");
                        // Ignore BRC-104 auth probes (/.well-known/auth) and only record /sendMessage calls.
                        let (status, resp_body) = if !first_line.contains("/sendMessage") {
                            ("404 Not Found", json!({ "error": "not-found" }).to_string())
                        } else if body_str.len() > 4000 {
                            // Reject payloads > 4000 bytes with HTTP 413 (simulates strict box limit when BEEF or provenance is inline).
                            ("413 Payload Too Large", json!({ "error": "too large" }).to_string())
                        } else {
                            rx.lock().unwrap().push(body_str.to_string());
                            ("200 OK", json!({ "status": "success", "messageId": "m-ok" }).to_string())
                        };
                        let http = format!(
                            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                            resp_body.len()
                        );
                        let _ = sock.write_all(http.as_bytes()).await;
                    });
                }
            });

            let base = format!("http://127.0.0.1:{port}");
            let _ = svc_a.durable.set(WALLET_CONFIG_KEY, &json!({ "historyBaseUrl": base }).to_string(), false);
            let fake_beef = vec![0xABu8; 6_000];
            let ok = deliver_brc29_item_notice(
                &svc_a,
                &root_a,
                &sum_a.chain,
                &sum_a.identity_key,
                &notice,
                Some(&fake_beef),
            )
            .await;
            assert!(ok, "item notice must recover via default box fallback + 413 provenance strip");
            let stored = load_brc29_item_notice(&svc_a, &sum_a.chain, &sum_a.identity_key, &txid).unwrap();
            assert_eq!(stored.status, "delivered");
            assert!(stored.delivered_at_ms.is_some());

            let bodies = received_bodies.lock().unwrap();
            assert_eq!(bodies.len(), 1);
            let req_val: Value = serde_json::from_str(&bodies[0]).unwrap();
            let sealed_body = req_val
                .pointer("/message/body")
                .or_else(|| req_val.get("body"))
                .and_then(Value::as_str)
                .unwrap();
            let (plain, _) = open_peer_message(&root_b, sealed_body, Some(&sum_a.identity_key)).unwrap();
            let parsed = parse_inbound_brc29_item(&plain).expect("minimal derivation-only item wire parses");
            assert_eq!(parsed.txid, txid);
            assert_eq!(parsed.outputs.len(), 1);
            assert_eq!(parsed.outputs[0].derivation_prefix, "pfx-candy");
            assert_eq!(parsed.outputs[0].derivation_suffix, "sfx-candy");
            assert_eq!(parsed.outputs[0].name, "Candy Cane");
            server.abort();
        });
        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
    }

    #[test]
    fn brc29_auto_flush_retries_historical_unconfirmed_and_owed_journal_with_backoff_and_idempotency() {
        use handcash_bitcoin::beef::Beef;
        use handcash_bitcoin::signer::p2pkh_locking_script_from_pubkey;
        use handcash_bitcoin::tx::{Transaction, TxInput, TxOutput};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        clear_all_brc29_retry_backoff_for_tests();
        let dir_a = temp_dir("autoflush-a");
        let dir_b = temp_dir("autoflush-b");
        let svc_a = AppServices::open_in(dir_a.clone(), false).unwrap();
        let svc_b = AppServices::open_in(dir_b.clone(), false).unwrap();
        let sum_a = svc_a
            .create_vault("bukake", "Pass1234!", "main")
            .unwrap()
            .0;
        let sum_b = svc_b
            .create_vault("gerard", "Pass1234!", "main")
            .unwrap()
            .0;
        let deriver_a = svc_a.session.lock().unwrap().as_ref().unwrap().deriver.clone();

        // Build a valid 1-sat BRC-29 Candy Cane transfer from $bukake -> $gerard.
        let prefix = "hist-pfx-1";
        let suffix = "hist-sfx-1";
        let key_id = format!("{prefix} {suffix}");
        let recip_pub = deriver_a
            .derive_public_key(
                handcash_engine::send::BRC29_PROTOCOL,
                &key_id,
                Counterparty::PublicKeyHex(sum_b.identity_key.clone()),
                false,
            )
            .unwrap();
        // Build a synthetic SPV-valid 1-sat BRC-29 Candy Cane transfer anchored on genesis.
        let genesis_hex = concat!(
            "01000000010000000000000000000000000000000000000000000000000000000000000000ffffffff4d",
            "04ffff001d0104455468652054696d65732030332f4a616e2f32303039204368616e63656c6c6f72206f6e206272696e6b206f66207365636f6e64206261696c6f757420666f722062616e6b73",
            "ffffffff0100f2052a0100000043",
            "4104678afdb0fe5548271967f1a67130b7105cd6a828e03909a67962e0ea1f61deb649f6bc3f4cef38c4f35504e51ec112de5c384df7ba0b8d578a4c702b6bf11d5fac00000000"
        );
        let genesis_raw = handcash_primitives::encoding::decode_hex(genesis_hex).unwrap();
        let genesis_tx = Transaction::from_bytes(&genesis_raw).unwrap();
        let genesis_txid = genesis_tx.txid_hex().unwrap();
        let genesis_bump = handcash_bitcoin::bump::Bump {
            block_height: 0,
            path: vec![vec![handcash_bitcoin::bump::BumpLeaf {
                offset: 0,
                hash: Some(genesis_tx.txid_internal_bytes().unwrap()),
                txid: true,
                duplicate: false,
            }]],
        };
        let tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: genesis_txid,
                prev_vout: 0,
                unlocking_script: vec![0x51],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 1,
                locking_script: p2pkh_locking_script_from_pubkey(&recip_pub),
            }],
            lock_time: 0,
        };
        let mut beef = Beef::default();
        beef.merge_raw_tx(&genesis_raw).unwrap();
        beef.bumps.push(genesis_bump);
        let txid = beef.merge_raw_tx(&tx.to_bytes().unwrap()).unwrap();
        beef.link_matching_bumps();
        let beef_bytes = beef.to_atomic_bytes(&txid).unwrap();
        let beef_b64 = base64::engine::general_purpose::STANDARD.encode(&beef_bytes);

        // Simulate historical state: item notice marked `delivered` WITHOUT `delivered_at_ms`
        // AND still `owed` in notice_journal (e.g. previous version dropped or never confirmed delivery).
        let hist_notice = StoredPeerItemNotice {
            txid: txid.clone(),
            recipient_identity_key: sum_b.identity_key.clone(),
            messagebox: None,
            items: vec![StoredPeerItemOutput {
                vout: 0,
                name: "Candy Cane".into(),
                origin: format!("{txid}_0"),
                derivation_prefix: prefix.into(),
                derivation_suffix: suffix.into(),
                collection_id: None,
                provenance: None,
            }],
            status: "delivered".into(),
            created_at_ms: 1_700_000_000_000,
            delivered_at_ms: None,
        };
        save_brc29_item_notice(&svc_a, &sum_a.chain, &sum_a.identity_key, hist_notice);
        assert!(crate::native_services::journal_owed_notice(
            &svc_a,
            &sum_a.chain,
            &sum_a.identity_key,
            &txid,
            0,
            1,
            &sum_b.identity_key,
            prefix,
            suffix,
            Some(&beef_b64),
        ));

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let fail_mode = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
            let send_attempts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let inbox: std::sync::Arc<Mutex<Vec<Value>>> = std::sync::Arc::new(Mutex::new(Vec::new()));

            let fm_c = std::sync::Arc::clone(&fail_mode);
            let sa_c = std::sync::Arc::clone(&send_attempts);
            let in_c = std::sync::Arc::clone(&inbox);
            let sender_ik_c = sum_a.identity_key.clone();
            let server = tokio::spawn(async move {
                while let Ok((mut sock, _)) = listener.accept().await {
                    let fm = std::sync::Arc::clone(&fm_c);
                    let sa = std::sync::Arc::clone(&sa_c);
                    let inbox = std::sync::Arc::clone(&in_c);
                    let sender_ik = sender_ik_c.clone();
                    tokio::spawn(async move {
                        let mut buf = vec![0u8; 128 * 1024];
                        let mut total = 0usize;
                        while let Ok(n) = sock.read(&mut buf[total..]).await {
                            if n == 0 {
                                break;
                            }
                            total += n;
                            if let Some(hdr_end) = buf[..total].windows(4).position(|w| w == b"\r\n\r\n") {
                                let hdr = String::from_utf8_lossy(&buf[..hdr_end]);
                                let cl: usize = hdr
                                    .lines()
                                    .find_map(|l| {
                                        let (k, v) = l.split_once(':')?;
                                        k.trim().eq_ignore_ascii_case("content-length").then(|| v.trim().parse().ok()).flatten()
                                    })
                                    .unwrap_or(0);
                                if total >= hdr_end + 4 + cl {
                                    break;
                                }
                            }
                        }
                        let req = String::from_utf8_lossy(&buf[..total]);
                        let first_line = req.lines().next().unwrap_or("");
                        let body_str = req.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");
                        let (status, resp_body) = if first_line.contains("/v1/messagebox/sendMessage") {
                            sa.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            if fm.load(std::sync::atomic::Ordering::SeqCst) {
                                ("503 Service Unavailable", json!({ "error": "down" }).to_string())
                            } else {
                                let parsed: Value = serde_json::from_str(body_str).unwrap_or(Value::Null);
                                let body = parsed
                                    .pointer("/message/body")
                                    .or_else(|| parsed.get("body"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                                inbox.lock().unwrap().push(json!({
                                    "messageId": "msg-candy-1",
                                    "sender": sender_ik,
                                    "body": body,
                                }));
                                ("200 OK", json!({ "status": "success", "messageId": "msg-candy-1" }).to_string())
                            }
                        } else if first_line.contains("/v1/messagebox/listMessages") {
                            let g = inbox.lock().unwrap();
                            ("200 OK", json!({ "status": "success", "messages": *g }).to_string())
                        } else if first_line.contains("/v1/messagebox/acknowledgeMessage") {
                            inbox.lock().unwrap().clear();
                            ("200 OK", json!({ "status": "success" }).to_string())
                        } else {
                            ("404 Not Found", json!({ "error": "not-found" }).to_string())
                        };
                        let http = format!(
                            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                            resp_body.len()
                        );
                        let _ = sock.write_all(http.as_bytes()).await;
                    });
                }
            });

            let base = format!("http://127.0.0.1:{port}");
            let _ = svc_a.durable.set(WALLET_CONFIG_KEY, &json!({ "historyBaseUrl": base }).to_string(), false);
            let _ = svc_b.durable.set(WALLET_CONFIG_KEY, &json!({ "historyBaseUrl": base }).to_string(), false);

            // 1. First flush fails (503) -> records backoff.
            assert_eq!(flush_pending_brc29_payment_notices(&svc_a).await, 0);
            assert_eq!(send_attempts.load(std::sync::atomic::Ordering::SeqCst), 1);

            // 2. Immediate second flush respects backoff -> 0 additional HTTP calls.
            assert_eq!(flush_pending_brc29_payment_notices(&svc_a).await, 0);
            assert_eq!(send_attempts.load(std::sync::atomic::Ordering::SeqCst), 1);

            // 3. Server recovers + startup/backoff expiry -> auto-delivers and settles journal.
            fail_mode.store(false, std::sync::atomic::Ordering::SeqCst);
            clear_all_brc29_retry_backoff_for_tests();
            assert_eq!(flush_pending_brc29_payment_notices(&svc_a).await, 1);
            assert_eq!(send_attempts.load(std::sync::atomic::Ordering::SeqCst), 2);
            assert!(crate::native_services::notice_journal_settled(&svc_a, &sum_a.chain, &sum_a.identity_key, &txid, 0));
            let updated = load_brc29_item_notice(&svc_a, &sum_a.chain, &sum_a.identity_key, &txid).unwrap();
            assert_eq!(updated.status, "delivered");
            assert!(updated.delivered_at_ms.is_some());

            // 4. Subsequent flush is idempotent -> 0 extra sends.
            assert_eq!(flush_pending_brc29_payment_notices(&svc_a).await, 0);
            assert_eq!(send_attempts.load(std::sync::atomic::Ordering::SeqCst), 2);

            // 5. Recipient ($gerard) polls inbox and receives Candy Cane in the `1sat` basket!
            let ingested = poll_active_account_brc29_inbox_inner(&svc_b, false, false).await;
            assert_eq!(ingested, 1);
            let snap_b = svc_b.read_snapshot();
            assert!(snap_b.items.iter().any(|it| it.outpoint == format!("{txid}.0") && it.name == "Candy Cane"));

            server.abort();
        });
        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
    }

    #[test]
    fn recover_from_tx_with_exported_brc29_metadata_recovers_1sat_collectable_and_bsv_payment() {
        use handcash_bitcoin::beef::Beef;
        use handcash_bitcoin::signer::p2pkh_locking_script_from_pubkey;
        use handcash_bitcoin::tx::{Transaction, TxInput, TxOutput};

        let dir_a = temp_dir("rec-brc29-a");
        let dir_b = temp_dir("rec-brc29-b");
        let dir_c = temp_dir("rec-brc29-c");
        let svc_a = AppServices::open_in(dir_a.clone(), false).unwrap();
        let svc_b = AppServices::open_in(dir_b.clone(), false).unwrap();
        let svc_c = AppServices::open_in(dir_c.clone(), false).unwrap();
        svc_a.set_network_disabled(true);
        svc_b.set_network_disabled(true);
        svc_c.set_network_disabled(true);
        let sum_a = svc_a.create_vault("bukake", "Pass1234!", "main").unwrap().0;
        let sum_b = svc_b.create_vault("gerard", "Pass1234!", "main").unwrap().0;
        let _sum_c = svc_c.create_vault("other", "Pass1234!", "main").unwrap().0;
        let deriver_a = svc_a.session.lock().unwrap().as_ref().unwrap().deriver.clone();

        // 1. Build 1-sat BRC-29 Candy Cane tx on vout 1 (with unrelated change on vout 0).
        let item_pfx = "candy-pfx";
        let item_sfx = "candy-sfx";
        let item_pub = deriver_a
            .derive_public_key(
                handcash_engine::send::BRC29_PROTOCOL,
                &format!("{item_pfx} {item_sfx}"),
                Counterparty::PublicKeyHex(sum_b.identity_key.clone()),
                false,
            )
            .unwrap();
        // Anchor both synthetic txs on genesis so SPV validation passes.
        let genesis_hex = concat!(
            "01000000010000000000000000000000000000000000000000000000000000000000000000ffffffff4d",
            "04ffff001d0104455468652054696d65732030332f4a616e2f32303039204368616e63656c6c6f72206f6e206272696e6b206f66207365636f6e64206261696c6f757420666f722062616e6b73",
            "ffffffff0100f2052a0100000043",
            "4104678afdb0fe5548271967f1a67130b7105cd6a828e03909a67962e0ea1f61deb649f6bc3f4cef38c4f35504e51ec112de5c384df7ba0b8d578a4c702b6bf11d5fac00000000"
        );
        let genesis_raw = handcash_primitives::encoding::decode_hex(genesis_hex).unwrap();
        let genesis_tx = Transaction::from_bytes(&genesis_raw).unwrap();
        let genesis_txid = genesis_tx.txid_hex().unwrap();
        let make_genesis_bump = || handcash_bitcoin::bump::Bump {
            block_height: 0,
            path: vec![vec![handcash_bitcoin::bump::BumpLeaf {
                offset: 0,
                hash: Some(genesis_tx.txid_internal_bytes().unwrap()),
                txid: true,
                duplicate: false,
            }]],
        };
        let item_tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: genesis_txid.clone(),
                prev_vout: 0,
                unlocking_script: vec![0x51],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![
                TxOutput {
                    satoshis: 5000,
                    locking_script: vec![0x6a, 0x01, 0x00],
                },
                TxOutput {
                    satoshis: 1,
                    locking_script: p2pkh_locking_script_from_pubkey(&item_pub),
                },
            ],
            lock_time: 0,
        };
        let mut item_beef_obj = Beef::default();
        item_beef_obj.merge_raw_tx(&genesis_raw).unwrap();
        item_beef_obj.bumps.push(make_genesis_bump());
        let item_txid = item_beef_obj.merge_raw_tx(&item_tx.to_bytes().unwrap()).unwrap();
        item_beef_obj.link_matching_bumps();
        let item_beef = item_beef_obj.to_atomic_bytes(&item_txid).unwrap();

        save_brc29_item_notice(
            &svc_a,
            &sum_a.chain,
            &sum_a.identity_key,
            StoredPeerItemNotice {
                txid: item_txid.clone(),
                recipient_identity_key: sum_b.identity_key.clone(),
                messagebox: None,
                items: vec![StoredPeerItemOutput {
                    vout: 1,
                    name: "Candy Cane".into(),
                    origin: format!("{item_txid}_1"),
                    derivation_prefix: item_pfx.into(),
                    derivation_suffix: item_sfx.into(),
                    collection_id: None,
                    provenance: None,
                }],
                status: "pending".into(),
                created_at_ms: now_ms(),
                delivered_at_ms: None,
            },
        );

        // Sender exports non-secret BRC-29 recovery JSON.
        let exported_item_json = svc_a.export_brc29_notice_metadata(&item_txid).unwrap();

        // 2. Build a >1-sat BRC-29 BSV payment tx, and test recovery with `vout` omitted (derived-key scan).
        let pay_pfx = "pay-pfx";
        let pay_sfx = "pay-sfx";
        let pay_pub = deriver_a
            .derive_public_key(
                handcash_engine::send::BRC29_PROTOCOL,
                &format!("{pay_pfx} {pay_sfx}"),
                Counterparty::PublicKeyHex(sum_b.identity_key.clone()),
                false,
            )
            .unwrap();
        let pay_tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: genesis_txid,
                prev_vout: 0,
                unlocking_script: vec![0x51],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![
                TxOutput {
                    satoshis: 999,
                    locking_script: vec![0x6a, 0x01, 0x01],
                },
                TxOutput {
                    satoshis: 12_345,
                    locking_script: p2pkh_locking_script_from_pubkey(&pay_pub),
                },
            ],
            lock_time: 0,
        };
        let mut pay_beef_obj = Beef::default();
        pay_beef_obj.merge_raw_tx(&genesis_raw).unwrap();
        pay_beef_obj.bumps.push(make_genesis_bump());
        let pay_txid = pay_beef_obj.merge_raw_tx(&pay_tx.to_bytes().unwrap()).unwrap();
        pay_beef_obj.link_matching_bumps();
        let pay_beef = pay_beef_obj.to_atomic_bytes(&pay_txid).unwrap();

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            // Stage tx bytes locally on recipient (simulating chain fetch without live network).
            svc_b.engine.upsert_tx_blob(&sum_b.account_id, sum_b.generation, item_txid.clone(), "beef".into(), item_beef.clone()).await.unwrap();
            svc_b.engine.upsert_tx_blob(&sum_b.account_id, sum_b.generation, pay_txid.clone(), "beef".into(), pay_beef.clone()).await.unwrap();

            // Recipient recovers Candy Cane collectable using exported BRC-29 JSON!
            let msg = svc_b.recover_from_tx_async(&exported_item_json).await.unwrap();
            assert!(msg.contains("1 BRC-29 collectable(s)"), "unexpected msg: {msg}");
            let snap_b = svc_b.read_snapshot();
            assert!(snap_b.items.iter().any(|it| it.outpoint == format!("{item_txid}.1") && it.name == "Candy Cane"));

            // Re-running is idempotent.
            let again = svc_b.recover_from_tx_async(&exported_item_json).await.unwrap();
            assert!(again.contains("already holds"), "unexpected msg: {again}");

            // Recipient recovers BRC-29 BSV payment even when `vout` is omitted (derived-key scan across all outputs).
            let pay_meta_no_vout = json!({
                "txid": pay_txid,
                "senderIdentityKey": sum_a.identity_key,
                "derivationPrefix": pay_pfx,
                "derivationSuffix": pay_sfx,
            })
            .to_string();
            let pay_msg = svc_b.recover_from_tx_async(&pay_meta_no_vout).await.unwrap();
            assert!(pay_msg.contains("+12345 sats"), "unexpected pay msg: {pay_msg}");
            let bal = svc_b.engine.read_balance(&sum_b.account_id, sum_b.generation).await.unwrap();
            assert_eq!(bal.spendable_sats, 12_345);

            // Wrong recipient fails closed.
            let sum_c = svc_c.current_session_summary().unwrap();
            svc_c.engine.upsert_tx_blob(&sum_c.account_id, sum_c.generation, item_txid.clone(), "beef".into(), item_beef).await.unwrap();
            let err = svc_c.recover_from_tx_async(&exported_item_json).await.unwrap_err();
            assert!(err.contains("did not match any output"), "unexpected err: {err}");
        });
        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
        let _ = std::fs::remove_dir_all(&dir_c);
    }

    #[test]
    fn asset_notice_backoff_ack_and_receipt_guards() {
        // 1. Retry backoff is strictly bounded (max 30 minutes).
        assert_eq!(brc29_retry_backoff_ms(0), 30_000);
        assert_eq!(brc29_retry_backoff_ms(1), 30_000);
        assert_eq!(brc29_retry_backoff_ms(2), 60_000);
        assert_eq!(brc29_retry_backoff_ms(3), 120_000);
        assert_eq!(brc29_retry_backoff_ms(4), 300_000);
        assert_eq!(brc29_retry_backoff_ms(5), 900_000);
        assert_eq!(brc29_retry_backoff_ms(6), 1_800_000);
        assert_eq!(brc29_retry_backoff_ms(u32::MAX), 1_800_000);

        // 2. Delivery receipt parser validates type and 64-hex txid.
        let txid = "ab".repeat(32);
        assert_eq!(
            parse_delivery_receipt(&json!({ "v": 1, "t": "receipt", "txid": txid.to_ascii_uppercase(), "kind": "BNT" }).to_string()),
            Some((txid.clone(), "bnt".to_string()))
        );
        assert_eq!(
            parse_delivery_receipt(&json!({ "v": 1, "t": "other", "txid": txid }).to_string()),
            None
        );
        assert_eq!(
            parse_delivery_receipt(&json!({ "v": 1, "t": "receipt", "txid": "not-hex" }).to_string()),
            None
        );

        // 3. Durable asset notice store: backoff, sender-verified ACK, no ACK regression.
        let dir = temp_dir("asset-notice-guards");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let own_ik = "02".to_string() + &"11".repeat(32);
        let peer_ik = "03".to_string() + &"22".repeat(32);
        let wrong_ik = "03".to_string() + &"33".repeat(32);

        upsert_asset_notice(
            &svc,
            "main",
            &own_ik,
            StoredAssetNotice {
                txid: txid.clone(),
                kind: "bnt".into(),
                box_name: BNT_BOX.into(),
                recipient_identity_key: peer_ik.clone(),
                messagebox: None,
                label: "10 TOKEN".into(),
                status: "pending".into(),
                created_at_ms: 1_000,
                delivered_at_ms: None,
                recipient_acked_at_ms: None,
                attempts: 0,
                next_retry_at_ms: None,
                last_error: None,
                auto_resent_after_delivery: false,
                wire_body: Some("{}".into()),
            },
        );

        let (att1, delay1) = record_asset_notice_failure(&svc, "main", &own_ik, &txid, "timeout", 5_000);
        assert_eq!((att1, delay1), (1, 30_000));
        let (_, delay2) = record_asset_notice_failure(&svc, "main", &own_ik, &txid, "timeout", 40_000);
        assert_eq!(delay2, 60_000);
        let after_fail = load_asset_notice(&svc, "main", &own_ik, &txid).unwrap();
        assert_eq!(after_fail.attempts, 2);
        assert_eq!(after_fail.next_retry_at_ms, Some(100_000));

        // Wrong sender cannot ACK someone else's notice.
        assert!(!record_asset_notice_acked(&svc, "main", &own_ik, &txid, &wrong_ik));
        assert_eq!(load_asset_notice(&svc, "main", &own_ik, &txid).unwrap().status, "pending");

        // Matching recipient ACKs and clears retry backoff.
        assert!(record_asset_notice_acked(&svc, "main", &own_ik, &txid, &peer_ik));
        let acked = load_asset_notice(&svc, "main", &own_ik, &txid).unwrap();
        assert_eq!(acked.status, "acked");
        assert!(acked.recipient_acked_at_ms.is_some());
        assert!(acked.next_retry_at_ms.is_none());
        assert!(acked.last_error.is_none());

        // Subsequent upsert as pending must never regress an ACK.
        let mut stale = acked.clone();
        stale.status = "pending".into();
        stale.recipient_acked_at_ms = None;
        upsert_asset_notice(&svc, "main", &own_ik, stale);
        assert_eq!(load_asset_notice(&svc, "main", &own_ik, &txid).unwrap().status, "acked");

        // UI status labels.
        let row = OutboundNoticeRow {
            txid,
            kind: "bnt".into(),
            label: "10 TOKEN".into(),
            status: "acked".into(),
            created_at_ms: 1_000,
            delivered_at_ms: Some(2_000),
            recipient_acked_at_ms: Some(3_000),
            attempts: 0,
            last_error: None,
        };
        assert_eq!(row.status_label(), "Received by recipient");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn upsert_asset_notice_compacts_oversized_bnt_proof_and_preserves_existing_wire_body() {
        let dir = temp_dir("asset-notice-wire-body");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let own_ik = "02".to_string() + &"11".repeat(32);
        let peer_ik = "03".to_string() + &"22".repeat(32);
        let txid = "44".repeat(32);

        let oversized_wire = json!({
            "v": 1,
            "t": "transfer",
            "asset": "ab".repeat(20),
            "beef": "AQID",
            "proof": {
                "v": 1,
                "subject": txid,
                "txs": ["bb".repeat(100)],
                "deploys": ["aa".repeat(200_000)],
            },
        })
        .to_string();
        assert!(oversized_wire.len() > MAX_ASSET_WIRE_BODY_BYTES);

        upsert_asset_notice(
            &svc,
            "main",
            &own_ik,
            StoredAssetNotice {
                txid: txid.clone(),
                kind: "bnt".into(),
                box_name: BNT_BOX.into(),
                recipient_identity_key: peer_ik.clone(),
                messagebox: None,
                label: "Candy Cane (BNT)".into(),
                status: "pending".into(),
                created_at_ms: 1_000,
                delivered_at_ms: None,
                recipient_acked_at_ms: None,
                attempts: 0,
                next_retry_at_ms: None,
                last_error: None,
                auto_resent_after_delivery: false,
                wire_body: Some(oversized_wire),
            },
        );
        let stored = load_asset_notice(&svc, "main", &own_ik, &txid).unwrap();
        let compacted = stored.wire_body.expect("compacted wire_body must remain retryable");
        assert!(compacted.len() <= MAX_ASSET_WIRE_BODY_BYTES);
        let parsed: Value = serde_json::from_str(&compacted).unwrap();
        assert_eq!(parsed["proof"]["deploys"].as_array().unwrap().len(), 0);
        assert_eq!(parsed["proof"]["txs"].as_array().unwrap().len(), 1);
        assert_eq!(parsed["beef"].as_str().unwrap(), "AQID");

        // Upserting an uncompactable oversized body must preserve the existing valid wire_body.
        let uncompactable = "x".repeat(MAX_ASSET_WIRE_BODY_BYTES + 10_000);
        upsert_asset_notice(
            &svc,
            "main",
            &own_ik,
            StoredAssetNotice {
                txid: txid.clone(),
                kind: "bnt".into(),
                box_name: BNT_BOX.into(),
                recipient_identity_key: peer_ik,
                messagebox: None,
                label: "Candy Cane (BNT)".into(),
                status: "pending".into(),
                created_at_ms: 2_000,
                delivered_at_ms: None,
                recipient_acked_at_ms: None,
                attempts: 1,
                next_retry_at_ms: None,
                last_error: Some("messagebox delivery failed".into()),
                auto_resent_after_delivery: false,
                wire_body: Some(uncompactable),
            },
        );
        let after = load_asset_notice(&svc, "main", &own_ik, &txid).unwrap();
        assert_eq!(after.wire_body.as_deref(), Some(compacted.as_str()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bnt_and_ipt_owed_journal_entries_never_leak_into_brc29_payment_notices_and_mismatch_is_permanent() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let dir = temp_dir("bnt-no-brc29-leak");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let phrase = "absurd avoid scissors anxiety gather lottery category door army half long cage bachelor another expect people blade school educate curtain scrub monitor lady beyond";
        let sum_a = svc
            .restore_vault(
                "alice",
                phrase,
                "",
                "Pass1234!",
                "main",
                handcash_primitives::keys::MnemonicScheme::Brc157,
            )
            .unwrap();
        let (_row_b, sum_b) = svc.create_vault_account().unwrap();
        let deriver_a = svc.session.lock().unwrap().as_ref().unwrap().deriver.clone();
        let bnt_txid = "55".repeat(32);
        let ipt_txid = "66".repeat(32);
        // Point messagebox at a closed loopback port so this test never touches live handcash.io.
        let _ = svc.durable.set(
            "handcash.walletConfig.v1",
            &serde_json::json!({ "messageboxUrl": "http://127.0.0.1:1/v1/messagebox" }).to_string(),
            false,
        );

        // Record owed journal entries with explicit bnt/ipt assetKind and a leaked brc29 notice for bnt_txid.
        assert!(crate::native_services::journal_owed_notice_typed(
            &svc,
            &sum_a.chain,
            &sum_a.identity_key,
            &bnt_txid,
            0,
            1,
            &sum_b.identity_key,
            "pfx-bnt",
            "sfx-bnt",
            None,
            Some("bnt"),
        ));
        assert!(crate::native_services::journal_owed_notice_typed(
            &svc,
            &sum_a.chain,
            &sum_a.identity_key,
            &ipt_txid,
            0,
            1,
            &sum_b.identity_key,
            "pfx-ipt",
            "sfx-ipt",
            None,
            Some("ipt"),
        ));
        upsert_asset_notice(
            &svc,
            &sum_a.chain,
            &sum_a.identity_key,
            StoredAssetNotice {
                txid: bnt_txid.clone(),
                kind: "bnt".into(),
                box_name: BNT_BOX.into(),
                recipient_identity_key: sum_b.identity_key.clone(),
                messagebox: None,
                label: "Golden Ladybug (BNT)".into(),
                status: "delivered".into(),
                created_at_ms: 1_000,
                delivered_at_ms: Some(2_000),
                recipient_acked_at_ms: None,
                attempts: 0,
                next_retry_at_ms: None,
                last_error: None,
                auto_resent_after_delivery: false,
                wire_body: None,
            },
        );
        save_brc29_payment_notice(
            &svc,
            &sum_a.chain,
            &sum_a.identity_key,
            StoredPeerBrc29Notice {
                txid: bnt_txid.clone(),
                output_index: 0,
                satoshis: 1,
                recipient_identity_key: sum_b.identity_key.clone(),
                derivation_prefix: "pfx-bnt".into(),
                derivation_suffix: "sfx-bnt".into(),
                messagebox: None,
                memo: String::new(),
                status: "pending".into(),
                created_at_ms: 1_000,
                delivered_at_ms: None,
            },
        );

        // Verify save_brc29_payment_notice did not overwrite the existing `bnt` asset notice kind.
        assert_eq!(
            load_asset_notice(&svc, &sum_a.chain, &sum_a.identity_key, &bnt_txid)
                .unwrap()
                .kind,
            "bnt"
        );
        // Also simulate an already-corrupted legacy record where asset_notice_map kind became `bsv`:
        // the owed journal entry's `assetKind: "bnt"` must still prevent flush and same-vault ingest.
        let mut corrupted = load_asset_notice_map(&svc, &sum_a.chain, &sum_a.identity_key);
        if let Some(entry) = corrupted.get_mut(&bnt_txid) {
            entry.kind = "bsv".into();
            entry.box_name = "inbox".into();
        }
        persist_asset_notice_map(&svc, &sum_a.chain, &sum_a.identity_key, &corrupted);

        // Even with a dead/unroutable messagebox, flushing must emit 0 deliveries for bnt/ipt entries.
        let flushed = rt.block_on(flush_pending_brc29_payment_notices_with_options(&svc, true));
        assert_eq!(flushed, 0);

        // Switch to recipient account #1: same-vault ingest must skip both bnt/ipt owed entries and leaked notice.
        let _ = svc.switch_vault_account(1).unwrap();
        let same_vault = rt.block_on(ingest_same_vault_pending_brc29_notices(&svc));
        assert_eq!(same_vault, 0);

        // An immutable raw tx matching payment.txid with no matching BRC-29 script must return PERMANENT_REJECTED.
        let other_tx = handcash_bitcoin::tx::Transaction {
            version: 1,
            inputs: vec![handcash_bitcoin::tx::TxInput {
                prev_txid: "aa".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x51],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![handcash_bitcoin::tx::TxOutput {
                satoshis: 1,
                locking_script: vec![0x6a, 0x03, b'b', b'n', b't'],
            }],
            lock_time: 0,
        };
        let other_raw = other_tx.to_bytes().unwrap();
        let other_txid = other_tx.txid_hex().unwrap();
        let mismatch_err = rt
            .block_on(ingest_inbound_brc29_payment(
                &svc,
                &sum_b,
                &deriver_a,
                &sum_a.identity_key,
                &InboundBrc29Payment {
                    txid: other_txid,
                    satoshis: Some(1),
                    derivation_prefix: "pfx-bnt".into(),
                    derivation_suffix: "sfx-bnt".into(),
                    output_index: 0,
                    beef_bytes: Some(other_raw),
                    memo: None,
                },
                false,
            ))
            .unwrap_err();
        assert!(
            mismatch_err.starts_with("PERMANENT_REJECTED:"),
            "expected PERMANENT_REJECTED prefix, got: {mismatch_err}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
