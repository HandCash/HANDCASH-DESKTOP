// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pure-Rust LAN device-peer server (`/handcash-device/v1/*`) and connected-device
//! identity sync client. Wire-compatible with `src/wallet/devicePeerAuth.ts`,
//! `devicePeerHandler.ts`, `devicePeer.ts`, and `identityPeerSync.ts`.

use crate::state::{AppServices, SessionSummary, DEVICE_ID_STORAGE_KEY, DEVICE_WALLETS_STORAGE_KEY};
use base64::Engine as _;
use handcash_bitcoin::issuer::{
    normalize_bap_id, normalize_issuer_identity_key, verify_and_decrypt_profile_certificate,
    verify_issuer_identity_package,
};
use handcash_primitives::encoding::{decode_hex, encode_hex};
use handcash_primitives::keys::{Counterparty, KeyDeriver, SecretKeyBytes};
use handcash_primitives::x25519_seal::{
    device_peer_auth_hmac, open_device_peer_v2, seal_device_peer_v2,
    verify_device_peer_auth_hmac, DEVICE_PEER_SEAL_MAGIC,
};
use handcash_shell::bridge_protocol::BridgeReply;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const DEVICE_PEER_PROTOCOL: (u8, &str) = (2, "handcash device peer");
pub const DEVICE_PEER_AUTH_HEADER: &str = "x-handcash-device-auth";
pub const DEVICE_PEER_AUTH_WINDOW_MS: i64 = 60_000;
/// BRC-249 overall direct-dial bound before falling back to the `account-holding` box.
pub const DIRECT_HOLDING_FALLBACK_TIMEOUT: Duration = Duration::from_secs(8);
/// Per-request timeout cap for a single direct holding dial attempt.
pub const DIRECT_HOLDING_PER_REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
/// Overall bound for LAN peer identity sync before falling through to BRC-33 messagebox sync.
pub const PEER_IDENTITY_SYNC_TIMEOUT: Duration = Duration::from_secs(8);
/// Per-request timeout cap for a single LAN identity sync attempt.
pub const PEER_IDENTITY_SYNC_PER_REQUEST_TIMEOUT: Duration = Duration::from_secs(6);
/// Maximum concurrent peer probes in flight during direct peer dials.
const MAX_CONCURRENT_PEER_PROBES: usize = 4;
const AUTH_KEY_ID: &str = "request v1";
const MAX_LAN_BUNDLE_BYTES: usize = 1_200_000;

use crate::state::now_ms;

/// Hard upper bound on nonces retained within the replay window to prevent memory exhaustion.
pub const MAX_REPLAY_CACHE_ENTRIES: usize = 4_096;
/// Sliding window used for per-route/per-peer device-peer rate limiting.
pub const DEVICE_PEER_RATE_WINDOW_MS: i64 = 60_000;
/// Hard upper bound on distinct rate-limiter buckets tracked in memory.
pub const MAX_DEVICE_PEER_RATE_BUCKETS: usize = 256;
const MAX_DEVICE_PEER_REQ_PER_WINDOW: usize = 120;
const MAX_DEVICE_PEER_HOLDING_PER_WINDOW: usize = 30;
const MAX_DEVICE_PEER_SCAN_LOGIN_PER_WINDOW: usize = 20;
const MAX_DEVICE_PEER_AUTH_FAIL_PER_WINDOW: usize = 12;

#[derive(Default)]
pub struct DeviceAuthReplayCache {
    seen: HashMap<String, i64>,
}

impl DeviceAuthReplayCache {
    pub fn check_and_insert(&mut self, nonce: &str, ts: i64, now: i64) -> bool {
        self.seen
            .retain(|_, seen_ts| (now - *seen_ts).abs() <= DEVICE_PEER_AUTH_WINDOW_MS);
        if self.seen.contains_key(nonce) {
            return false;
        }
        if self.seen.len() >= MAX_REPLAY_CACHE_ENTRIES {
            return false;
        }
        self.seen.insert(nonce.to_string(), ts);
        true
    }
}

/// Bounded sliding-window rate limiter for LAN device-peer routes.
#[derive(Default)]
pub struct DevicePeerRateLimiter {
    buckets: HashMap<String, std::collections::VecDeque<i64>>,
}

impl DevicePeerRateLimiter {
    pub fn allow(&mut self, bucket: &str, max_per_window: usize, now: i64) -> bool {
        let cutoff = now.saturating_sub(DEVICE_PEER_RATE_WINDOW_MS);
        if let Some(entries) = self.buckets.get_mut(bucket) {
            while entries.front().is_some_and(|&ts| ts < cutoff) {
                entries.pop_front();
            }
            if entries.len() >= max_per_window {
                return false;
            }
            entries.push_back(now);
            return true;
        }
        self.buckets.retain(|_, entries| {
            while entries.front().is_some_and(|&ts| ts < cutoff) {
                entries.pop_front();
            }
            !entries.is_empty()
        });
        if self.buckets.len() >= MAX_DEVICE_PEER_RATE_BUCKETS {
            return false;
        }
        let mut entries = std::collections::VecDeque::with_capacity(max_per_window.min(32));
        entries.push_back(now);
        self.buckets.insert(bucket.to_string(), entries);
        true
    }
}

fn proof_data(method: &str, path: &str, ts: i64, nonce: &str) -> String {
    format!("{} {} {} {}", method.to_ascii_uppercase(), path, ts, nonce)
}

/// Build an HKDF-SHA-256 + HMAC-SHA-256 `x-handcash-device-auth` header and its single-use nonce
/// (zero BRC-2 `V2C * P2S`).
pub fn create_device_auth(
    root: &SecretKeyBytes,
    method: &str,
    path: &str,
    now: i64,
) -> Result<(String, String), String> {
    let rand_key = SecretKeyBytes::random();
    let nonce = encode_hex(&rand_key.as_bytes()[..16]);
    let data = proof_data(method, path, now, &nonce);
    let hmac = device_peer_auth_hmac(root, data.as_bytes());
    Ok((format!("{now}.{nonce}.{}", encode_hex(&hmac)), nonce))
}

/// Verify `x-handcash-device-auth` proof and return its nonce on success.
/// Verifies HKDF-HMAC v2 first (zero BRC-2) with read-only legacy BRC-2 fallback for older peers.
pub fn verify_device_auth(
    root: &SecretKeyBytes,
    header: Option<&str>,
    method: &str,
    path: &str,
    replay: &Mutex<DeviceAuthReplayCache>,
    now: i64,
) -> Option<String> {
    let raw = header?.trim();
    let mut parts = raw.split('.');
    let ts_str = parts.next()?;
    let nonce = parts.next()?;
    let hmac_hex = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    if ts_str.is_empty()
        || ts_str.len() > 15
        || !ts_str.bytes().all(|b| b.is_ascii_digit())
        || nonce.len() != 32
        || !nonce.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        || hmac_hex.len() != 64
        || !hmac_hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    let ts: i64 = ts_str.parse().ok()?;
    if (now - ts).abs() > DEVICE_PEER_AUTH_WINDOW_MS {
        return None;
    }
    let hmac_bytes = decode_hex(hmac_hex).ok()?;
    let data = proof_data(method, path, ts, nonce);
    let valid = if verify_device_peer_auth_hmac(root, data.as_bytes(), &hmac_bytes) {
        true
    } else {
        let kd = KeyDeriver::new(root.clone());
        kd.verify_hmac(
            DEVICE_PEER_PROTOCOL,
            AUTH_KEY_ID,
            Counterparty::SelfParty,
            data.as_bytes(),
            &hmac_bytes,
        )
        .ok()
        .unwrap_or(false)
    };
    if !valid {
        return None;
    }
    let mut guard = replay.lock().ok()?;
    if !guard.check_and_insert(nonce, ts, now) {
        return None;
    }
    Some(nonce.to_string())
}

/// Seal a JSON value to `nonce` using HKDF-SHA-256 + AES-256-GCM (`HDP2`, zero BRC-2 `V2C * P2S`).
pub fn seal_for_peer(root: &SecretKeyBytes, nonce: &str, value: &Value) -> Result<String, String> {
    let json = serde_json::to_string(value).map_err(|e| e.to_string())?;
    let ct = seal_device_peer_v2(root, nonce, json.as_bytes()).map_err(|e| e.to_string())?;
    Ok(base64::engine::general_purpose::STANDARD.encode(&ct))
}

/// Decrypt a base64 sealed device-peer response (`HDP2` HKDF+AES-GCM first, with legacy BRC-2 fallback).
pub fn open_from_peer(
    root: &SecretKeyBytes,
    nonce: &str,
    sealed_b64: &str,
) -> Result<Value, String> {
    let ct = base64::engine::general_purpose::STANDARD
        .decode(sealed_b64.trim())
        .map_err(|e| e.to_string())?;
    let pt = if ct.starts_with(&DEVICE_PEER_SEAL_MAGIC) {
        open_device_peer_v2(root, nonce, &ct).map_err(|e| e.to_string())?
    } else {
        let kd = KeyDeriver::new(root.clone());
        kd.decrypt(DEVICE_PEER_PROTOCOL, nonce, Counterparty::SelfParty, &ct)
            .map_err(|e| e.to_string())?
    };
    serde_json::from_slice(&pt).map_err(|e| e.to_string())
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IdentityMergeStats {
    pub profiles_added: usize,
    pub bap_packages_added: usize,
    pub cards_added: usize,
}

fn local_device_id(services: &AppServices) -> String {
    if let Some(id) = services
        .durable
        .get(DEVICE_ID_STORAGE_KEY)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        return id;
    }
    let id = format!("dev-{}", encode_hex(&SecretKeyBytes::random().as_bytes()[..8]));
    let _ = services.durable.set(DEVICE_ID_STORAGE_KEY, &id, false);
    id
}

fn local_platform() -> &'static str {
    crate::platform::PLATFORM
}

/// Export this device's verified identity profiles, BAP issuer packages, identity card links,
/// and non-secret own-presentation metadata in the shared `/handcash-device/v1/identities` schema.
pub fn export_local_identity_bundle(services: &AppServices, summary: &SessionSummary) -> Value {
    export_local_identity_bundle_with_limit(services, summary, MAX_LAN_BUNDLE_BYTES)
}

/// Constant-time authenticated comparison-code verification for device pairing (`HC-S31-04`, `HC-S43-02`).
pub fn verify_pairing_comparison_code(
    secret_hex: &str,
    approver_key: &str,
    nonce: &str,
    code: &str,
    presented_proof_hex: &str,
) -> bool {
    handcash_machines::pairing_code::verify_pairing_confirm_proof(
        secret_hex,
        approver_key,
        nonce,
        code,
        presented_proof_hex,
    )
}

/// Validate a LAN/peer device URL using strict `url::Url` + `IpAddr` rules.
/// Rejects userinfo (`user@host`), non-http(s) schemes, and plaintext `http://` to public hosts.
pub fn is_allowed_device_peer_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|b| b.is_ascii_control()) {
        return false;
    }
    let Ok(url) = reqwest::Url::parse(trimmed) else {
        return false;
    };
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    match url.scheme() {
        "https" => !host.is_empty(),
        "http" => {
            if handcash_shell::bridge_protocol::is_loopback_origin_host(host) {
                return true;
            }
            let unbracketed = host.trim_matches(|c| c == '[' || c == ']');
            if let Ok(ip) = unbracketed.parse::<std::net::IpAddr>() {
                match ip {
                    std::net::IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
                    std::net::IpAddr::V6(v6) => {
                        v6.is_loopback()
                            || ((v6.segments()[0] & 0xfe00) == 0xfc00)
                            || ((v6.segments()[0] & 0xffc0) == 0xfe80)
                    }
                }
            } else {
                let low = unbracketed.to_ascii_lowercase();
                low.ends_with(".local")
                    && !low.starts_with('.')
                    && !low.contains("..")
                    && low
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
            }
        }
        _ => false,
    }
}

/// Non-secret presentation metadata for one vault account (never includes sealedKey).
fn read_account_presentation(
    services: &AppServices,
    chain: &str,
    account_index: u32,
    identity_key: &str,
) -> Option<Value> {
    let ik_trim = identity_key.trim();
    let ik_lower = normalize_issuer_identity_key(ik_trim)?;
    let v = [
        format!("handcash.publicIdentities.v1:wallet:{chain}:{account_index}:{ik_trim}"),
        format!("handcash.publicIdentities.v1:wallet:{chain}:{account_index}:{ik_lower}"),
    ]
    .iter()
    .find_map(|k| services.durable.get(k))
    .and_then(|r| serde_json::from_str::<Value>(&r).ok())?;

    let mut published = serde_json::Map::new();
    if let Some(arr) = v.get("identities").and_then(Value::as_array) {
        for row in arr {
            if let (Some(ik), Some(bap)) = (
                row.get("identityKey")
                    .and_then(Value::as_str)
                    .and_then(normalize_issuer_identity_key),
                row.get("published")
                    .and_then(Value::as_str)
                    .and_then(normalize_bap_id),
            ) {
                published.insert(ik, Value::String(bap));
            }
        }
    }
    let mut obj = serde_json::Map::new();
    obj.insert("owner".into(), Value::String(ik_lower));
    if let Some(s) = v
        .get("selected")
        .and_then(Value::as_str)
        .and_then(normalize_issuer_identity_key)
    {
        obj.insert("selected".into(), Value::String(s));
    }
    if let Some(p) = v
        .get("presented")
        .and_then(Value::as_str)
        .and_then(normalize_issuer_identity_key)
    {
        obj.insert("presented".into(), Value::String(p));
    }
    if let Some(pa) = v.get("presentedAt").and_then(Value::as_str) {
        obj.insert("presentedAt".into(), Value::String(pa.to_string()));
    }
    if v.get("unsigned").and_then(Value::as_bool) == Some(true) {
        obj.insert("unsigned".into(), Value::Bool(true));
    }
    if !published.is_empty() {
        obj.insert("published".into(), Value::Object(published));
    }
    Some(Value::Object(obj))
}

/// Export local identity bundle capped at `max_bytes` (e.g. 1.2 MB over LAN, 180 KB over messagebox).
pub fn export_local_identity_bundle_with_limit(
    services: &AppServices,
    summary: &SessionSummary,
    max_bytes: usize,
) -> Value {
    let chain = &summary.chain;
    let mut profiles: Vec<Value> = Vec::new();
    let mut bap_packages: Vec<Value> = Vec::new();

    let cards_key = format!("handcash.identityCards.v1:{chain}");
    let cards_map = services
        .durable
        .get(&cards_key)
        .and_then(|r| serde_json::from_str::<Value>(&r).ok())
        .and_then(|v| v.get("links").cloned())
        .filter(|v| v.as_object().is_some_and(|m| !m.is_empty()));

    // Non-secret presentation metadata for active account + all locally held vault accounts,
    // plus synced VaultAccount.name map and own-account key priority sets.
    let own_presentation =
        read_account_presentation(services, chain, summary.account_index, &summary.identity_key);
    let mut account_presentations: Vec<Value> = Vec::new();
    let mut account_names = serde_json::Map::new();
    let mut seen_owners = std::collections::HashSet::new();
    let mut own_keys = std::collections::HashSet::new();
    let mut own_bap_ids = std::collections::HashSet::new();
    if let Some(ik) = normalize_issuer_identity_key(&summary.identity_key) {
        own_keys.insert(ik);
    }
    let record_pres_keys = |pres: &Value, own_keys: &mut std::collections::HashSet<String>, own_bap_ids: &mut std::collections::HashSet<String>| {
        for field in ["owner", "selected", "presented"] {
            if let Some(k) = pres.get(field).and_then(Value::as_str).and_then(normalize_issuer_identity_key) {
                own_keys.insert(k);
            }
        }
        if let Some(pub_map) = pres.get("published").and_then(Value::as_object) {
            for (k, v) in pub_map {
                if let Some(nk) = normalize_issuer_identity_key(k) {
                    own_keys.insert(nk);
                }
                if let Some(nb) = v.as_str().and_then(normalize_bap_id) {
                    own_bap_ids.insert(nb);
                }
            }
        }
    };
    if let Some(ref own) = own_presentation {
        if let Some(owner) = own.get("owner").and_then(Value::as_str) {
            seen_owners.insert(owner.to_string());
        }
        record_pres_keys(own, &mut own_keys, &mut own_bap_ids);
        account_presentations.push(own.clone());
    }
    // Read nameUpdatedAt metadata from the durable vault-accounts store.
    let mut name_updated_map: HashMap<String, i64> = HashMap::new();
    if let Ok(guard) = services.session.lock() {
        if let Some(ref active) = *guard {
            let store_key = format!("{}{}", crate::state::VAULT_ACCOUNTS_PREFIX, active.vault.record.identity_key);
            if let Some(raw) = services.durable.get(&store_key) {
                if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                    if let Some(arr) = v.get("accounts").and_then(Value::as_array) {
                        for item in arr {
                            if let Some(ik) = item.get("identityKey").and_then(Value::as_str).and_then(normalize_issuer_identity_key) {
                                let updated_at = item.get("nameUpdatedAt").and_then(Value::as_i64).unwrap_or(0).max(0);
                                name_updated_map.insert(ik, updated_at);
                            }
                        }
                    }
                }
            }
        }
    }
    for acc in services.list_vault_accounts() {
        let Some(owner) = normalize_issuer_identity_key(&acc.identity_key) else {
            continue;
        };
        own_keys.insert(owner.clone());
        let trimmed_name = acc.name.trim();
        if !trimmed_name.is_empty() {
            let truncated: String = trimmed_name.chars().take(80).collect();
            let updated_at = name_updated_map.get(&owner).copied().unwrap_or(0);
            account_names.insert(
                owner.clone(),
                json!({ "name": truncated, "updatedAt": updated_at }),
            );
        }
        if !acc.held_here {
            continue;
        }
        if !seen_owners.insert(owner) {
            continue;
        }
        if let Some(pres) = read_account_presentation(services, chain, acc.index, &acc.identity_key) {
            record_pres_keys(&pres, &mut own_keys, &mut own_bap_ids);
            account_presentations.push(pres);
        }
    }

    let mut used_bytes = 512usize;
    if let Some(ref c) = cards_map {
        used_bytes += c.to_string().len();
    }
    if !account_presentations.is_empty() {
        used_bytes += Value::Array(account_presentations.clone()).to_string().len();
    }
    if !account_names.is_empty() {
        used_bytes += Value::Object(account_names.clone()).to_string().len();
    }

    // Prioritize own-account profiles before third-party profiles so the 180 KB
    // bundle cap never drops this vault's own identities.
    let prof_idx_key = format!("handcash.identityProfiles.v1:{chain}");
    if let Some(mut entries) = services
        .durable
        .get(&prof_idx_key)
        .and_then(|r| serde_json::from_str::<Value>(&r).ok())
        .and_then(|v| v.get("entries").and_then(Value::as_array).cloned())
    {
        entries.sort_by_key(|e| {
            let is_own = e
                .get("identityKey")
                .and_then(Value::as_str)
                .and_then(normalize_issuer_identity_key)
                .is_some_and(|ik| own_keys.contains(&ik));
            if is_own { 0u8 } else { 1u8 }
        });
        for e in entries {
            let Some(ik) = e
                .get("identityKey")
                .and_then(Value::as_str)
                .and_then(normalize_issuer_identity_key)
            else {
                continue;
            };
            let entry_key = format!("handcash.identityProfiles.v1:{chain}:{ik}");
            let Some(stored) = services
                .durable
                .get(&entry_key)
                .and_then(|r| serde_json::from_str::<Value>(&r).ok())
            else {
                continue;
            };
            let Some(record) = stored.get("record").cloned() else {
                continue;
            };
            let Some(name) = stored
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let description = stored
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("");
            let issued_at = stored
                .get("issuedAt")
                .and_then(Value::as_str)
                .unwrap_or("");
            let item = json!({
                "identityKey": ik,
                "record": record,
                "name": name,
                "description": description,
                "issuedAt": issued_at,
            });
            let sz = item.to_string().len() + 2;
            if used_bytes + sz <= max_bytes {
                profiles.push(item);
                used_bytes += sz;
            }
        }
    }

    let bap_idx_key = format!("handcash.issuerIdentities.v1:{chain}");
    if let Some(mut entries) = services
        .durable
        .get(&bap_idx_key)
        .and_then(|r| serde_json::from_str::<Value>(&r).ok())
        .and_then(|v| v.get("entries").and_then(Value::as_array).cloned())
    {
        entries.sort_by_key(|e| {
            let is_own = e
                .get("bapId")
                .and_then(Value::as_str)
                .and_then(normalize_bap_id)
                .is_some_and(|bid| own_bap_ids.contains(&bid));
            if is_own { 0u8 } else { 1u8 }
        });
        for e in entries {
            let Some(bap_id) = e
                .get("bapId")
                .and_then(Value::as_str)
                .and_then(normalize_bap_id)
            else {
                continue;
            };
            let entry_key = format!("handcash.issuerIdentities.v1:{chain}:{bap_id}");
            let Some(pkg) = services
                .durable
                .get(&entry_key)
                .and_then(|r| serde_json::from_str::<Value>(&r).ok())
            else {
                continue;
            };
            if verify_issuer_identity_package(&pkg).is_none() {
                continue;
            }
            let sz = pkg.to_string().len() + 2;
            if used_bytes + sz <= max_bytes {
                bap_packages.push(pkg);
                used_bytes += sz;
            }
        }
    }

    let mut out = json!({
        "v": 1,
        "chain": chain,
        "identityKey": summary.identity_key,
        "exportedAt": now_ms(),
        "profiles": profiles,
        "bapPackages": bap_packages,
    });
    if let Some(obj) = out.as_object_mut() {
        if let Some(c) = cards_map {
            obj.insert("cards".into(), c);
        }
        if let Some(p) = own_presentation {
            obj.insert("ownPresentation".into(), p);
        }
        if !account_presentations.is_empty() {
            obj.insert(
                "accountPresentations".into(),
                Value::Array(account_presentations),
            );
        }
        if !account_names.is_empty() {
            obj.insert("accountNames".into(), Value::Object(account_names));
        }
    }
    out
}

/// Verify and merge an incoming identity bundle from a connected peer device.
pub fn merge_remote_identity_bundle(
    services: &AppServices,
    chain: &str,
    bundle: &Value,
) -> IdentityMergeStats {
    let mut stats = IdentityMergeStats::default();
    if bundle.get("v").and_then(Value::as_u64) != Some(1)
        || bundle.get("chain").and_then(Value::as_str) != Some(chain)
    {
        return stats;
    }
    let now = now_ms();

    // 1. Merge self-published BRC-248 profiles (newer `issuedAt` wins).
    if let Some(arr) = bundle.get("profiles").and_then(Value::as_array) {
        let idx_key = format!("handcash.identityProfiles.v1:{chain}");
        let mut idx = services
            .durable
            .get(&idx_key)
            .and_then(|r| serde_json::from_str::<Value>(&r).ok())
            .unwrap_or_else(|| json!({ "version": 1, "entries": [] }));
        let mut idx_changed = false;
        for item in arr {
            let Some(ik) = item
                .get("identityKey")
                .and_then(Value::as_str)
                .and_then(normalize_issuer_identity_key)
            else {
                continue;
            };
            let Some(record) = item.get("record") else {
                continue;
            };
            let Some(cert) = record.get("certificate") else {
                continue;
            };
            let cert_sub = cert
                .get("subject")
                .and_then(Value::as_str)
                .and_then(normalize_issuer_identity_key);
            let cert_iss = cert
                .get("certifier")
                .and_then(Value::as_str)
                .and_then(normalize_issuer_identity_key);
            if cert_sub.as_deref() != Some(ik.as_str()) || cert_iss.as_deref() != Some(ik.as_str()) {
                continue;
            }
            // HC-S15-05 / HC-S16-01: Never accept unverified self-profile certificates without cryptographic verification.
            let imgs: Vec<Value> = record.get("image").cloned().into_iter().collect();
            let Some(verified) = verify_and_decrypt_profile_certificate(&ik, cert, &imgs) else {
                continue;
            };
            let mut rec_obj = serde_json::Map::new();
            rec_obj.insert("certificate".into(), verified.certificate);
            if let Some(img) = verified.image {
                rec_obj.insert("image".into(), img);
            }
            let (final_name, final_desc, final_issued, final_record) = (
                verified.name,
                verified.description,
                verified.issued_at,
                Value::Object(rec_obj),
            );
            let entry_key = format!("handcash.identityProfiles.v1:{chain}:{ik}");
            let existing_issued = services
                .durable
                .get(&entry_key)
                .and_then(|r| serde_json::from_str::<Value>(&r).ok())
                .and_then(|v| v.get("issuedAt").and_then(Value::as_str).map(ToString::to_string));
            if let Some(ref prev) = existing_issued {
                if prev.as_str() >= final_issued.as_str() && !prev.is_empty() {
                    continue;
                }
            }
            let stored = json!({
                "record": final_record,
                "name": final_name,
                "description": final_desc,
                "issuedAt": final_issued,
            });
            if let Ok(raw) = serde_json::to_string(&stored) {
                if services.durable.set(&entry_key, &raw, false) {
                    stats.profiles_added += 1;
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
                        idx_changed = true;
                    }
                }
            }
        }
        if idx_changed {
            if let Ok(raw) = serde_json::to_string(&idx) {
                let _ = services.durable.set(&idx_key, &raw, false);
            }
        }
    }

    // 2. Verify and merge BAP issuer packages.
    if let Some(arr) = bundle.get("bapPackages").and_then(Value::as_array) {
        let idx_key = format!("handcash.issuerIdentities.v1:{chain}");
        let mut idx = services
            .durable
            .get(&idx_key)
            .and_then(|r| serde_json::from_str::<Value>(&r).ok())
            .unwrap_or_else(|| json!({ "version": 1, "entries": [] }));
        let mut idx_changed = false;
        for pkg in arr {
            let Some(verified) = verify_issuer_identity_package(pkg) else {
                continue;
            };
            let bap_id = verified.bap_id;
            let entry_key = format!("handcash.issuerIdentities.v1:{chain}:{bap_id}");
            let existing_raw = services.durable.get(&entry_key);
            if let Ok(raw) = serde_json::to_string(pkg) {
                if existing_raw.as_deref() == Some(raw.as_str()) {
                    continue;
                }
                if services.durable.set(&entry_key, &raw, false) {
                    stats.bap_packages_added += 1;
                    if let Some(entries) = idx.get_mut("entries").and_then(Value::as_array_mut) {
                        entries.retain(|e| e.get("bapId").and_then(Value::as_str) != Some(bap_id.as_str()));
                        entries.push(json!({ "bapId": bap_id, "storedAt": now }));
                        idx_changed = true;
                    }
                }
            }
        }
        if idx_changed {
            if let Ok(raw) = serde_json::to_string(&idx) {
                let _ = services.durable.set(&idx_key, &raw, false);
            }
        }
    }

    // 3. Merge identity card links (`handcash.identityCards.v1:{chain}`).
    if let Some(incoming_cards) = bundle.get("cards").and_then(Value::as_object) {
        let cards_key = format!("handcash.identityCards.v1:{chain}");
        let mut doc = services
            .durable
            .get(&cards_key)
            .and_then(|r| serde_json::from_str::<Value>(&r).ok())
            .unwrap_or_else(|| json!({ "version": 1, "links": {} }));
        if let Some(links) = doc.get_mut("links").and_then(Value::as_object_mut) {
            for (wallet_key, row) in incoming_cards {
                let Some(owner) = normalize_issuer_identity_key(wallet_key) else {
                    continue;
                };
                let Some(issued_at) = row.get("issuedAt").and_then(Value::as_str) else {
                    continue;
                };
                let prior_issued = links
                    .get(&owner)
                    .and_then(|p| p.get("issuedAt").and_then(Value::as_str))
                    .unwrap_or("");
                if prior_issued >= issued_at && !prior_issued.is_empty() {
                    continue;
                }
                links.insert(owner, row.clone());
                stats.cards_added += 1;
            }
            if stats.cards_added > 0 {
                if let Ok(raw) = serde_json::to_string(&doc) {
                    let _ = services.durable.set(&cards_key, &raw, false);
                }
            }
        }
    }

    // 4. Link verified presented identities from `ownPresentation` + `accountPresentations`
    //    into `handcash.identityCards.v1:{chain}` so every connected vault account resolves
    //    its presented profile/BAP without writing custody stores.
    let mut presentations: Vec<&Value> = Vec::new();
    if let Some(p) = bundle.get("ownPresentation") {
        presentations.push(p);
    }
    if let Some(arr) = bundle.get("accountPresentations").and_then(Value::as_array) {
        for p in arr {
            presentations.push(p);
        }
    }
    if !presentations.is_empty() {
        let fallback_issued = crate::messagebox::iso_utc_from_ms(
            bundle
                .get("exportedAt")
                .and_then(Value::as_i64)
                .filter(|t| *t > 0)
                .unwrap_or(now),
        );
        let cards_key = format!("handcash.identityCards.v1:{chain}");
        let mut doc = services
            .durable
            .get(&cards_key)
            .and_then(|r| serde_json::from_str::<Value>(&r).ok())
            .unwrap_or_else(|| json!({ "version": 1, "links": {} }));
        let mut pres_added = 0usize;
        if let Some(links) = doc.get_mut("links").and_then(Value::as_object_mut) {
            for pres in presentations {
                let Some(owner) = pres
                    .get("owner")
                    .and_then(Value::as_str)
                    .and_then(normalize_issuer_identity_key)
                else {
                    continue;
                };
                let presented_key = pres
                    .get("presented")
                    .and_then(Value::as_str)
                    .and_then(normalize_issuer_identity_key)
                    .unwrap_or_else(|| owner.clone());
                let published_bap = pres
                    .get("published")
                    .and_then(Value::as_object)
                    .and_then(|m| {
                        m.get(&presented_key)
                            .or_else(|| m.get(&owner))
                            .and_then(Value::as_str)
                            .and_then(normalize_bap_id)
                    });
                let has_key_profile = services.identity_profile_for(chain, &presented_key).is_some()
                    || services
                        .linked_bap_identity_for_key(chain, &presented_key)
                        .is_some();
                let verified_bap = published_bap
                    .as_deref()
                    .filter(|bid| services.bap_identity_for(chain, bid).is_some());
                if !has_key_profile && verified_bap.is_none() {
                    continue;
                }
                let issued_at = pres
                    .get("presentedAt")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&fallback_issued);
                let prior_issued = links
                    .get(&owner)
                    .and_then(|p| p.get("issuedAt").and_then(Value::as_str))
                    .unwrap_or("");
                if !prior_issued.is_empty() && prior_issued >= issued_at {
                    continue;
                }
                let link_val = if has_key_profile {
                    json!({ "key": presented_key, "issuedAt": issued_at, "receivedAt": now })
                } else if let Some(bap_id) = verified_bap {
                    json!({ "bapId": bap_id, "issuedAt": issued_at, "receivedAt": now })
                } else {
                    continue;
                };
                links.insert(owner, link_val);
                pres_added += 1;
            }
        }
        if pres_added > 0 {
            if let Ok(raw) = serde_json::to_string(&doc) {
                let _ = services.durable.set(&cards_key, &raw, false);
            }
            stats.cards_added += pres_added;
        }
    }

    // 5. Merge synced VaultAccount entries & name updates (newer nameUpdatedAt wins;
    //    custom name beats default; derived sub-accounts created on a peer are listed as elsewhere).
    if let Some(incoming_names) = bundle.get("accountNames").and_then(Value::as_object) {
        let master_ik = services
            .session
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|a| a.vault.record.identity_key.clone()));
        if let Some(master_ik) = master_ik {
            let store_key = format!("{}{master_ik}", crate::state::VAULT_ACCOUNTS_PREFIX);
            let mut store_val = services
                .durable
                .get(&store_key)
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                .unwrap_or_else(|| {
                    json!({
                        "version": 1,
                        "masterIdentityKey": master_ik,
                        "activeIndex": 0,
                        "accounts": [{
                            "index": 0,
                            "name": "Primary",
                            "identityKey": master_ik,
                        }]
                    })
                });
            let mut names_changed = false;
            let mut known_iks: std::collections::HashSet<String> = std::collections::HashSet::new();
            let mut max_idx: u32 = 0;
            if let Some(arr) = store_val.get_mut("accounts").and_then(Value::as_array_mut) {
                for item in arr.iter_mut() {
                    let idx = item.get("index").and_then(Value::as_u64).unwrap_or(0) as u32;
                    max_idx = max_idx.max(idx);
                    let Some(ik) = item
                        .get("identityKey")
                        .and_then(Value::as_str)
                        .and_then(normalize_issuer_identity_key)
                    else {
                        continue;
                    };
                    known_iks.insert(ik.clone());
                    let Some(entry) = incoming_names.get(&ik).and_then(Value::as_object) else {
                        continue;
                    };
                    let Some(next_name) = entry
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    let next_name: String = next_name.chars().take(80).collect();
                    let next_at = entry
                        .get("updatedAt")
                        .and_then(Value::as_i64)
                        .unwrap_or(0)
                        .max(0);
                    let local_at = item
                        .get("nameUpdatedAt")
                        .and_then(Value::as_i64)
                        .unwrap_or(0)
                        .max(0);
                    let local_name = item.get("name").and_then(Value::as_str).unwrap_or("");
                    let is_default = |n: &str| {
                        let t = n.trim();
                        if idx == 0 {
                            t == "Primary" || t == "Wallet 0" || t == "Account 0"
                        } else {
                            t == format!("Wallet {idx}") || t == format!("Account {idx}")
                        }
                    };
                    let should_adopt = next_at > local_at
                        || (local_at == 0 && next_at == 0 && is_default(local_name) && !is_default(&next_name));
                    if !should_adopt {
                        continue;
                    }
                    if local_name != next_name || (next_at > 0 && local_at != next_at) {
                        if let Some(obj) = item.as_object_mut() {
                            obj.insert("name".into(), Value::String(next_name));
                            if next_at > 0 {
                                obj.insert("nameUpdatedAt".into(), Value::from(next_at));
                            }
                            names_changed = true;
                        }
                    }
                }
                // Check if any unknown incoming identity key matches a derived sub-account under
                // this vault master (e.g. an account newly spun up on the peer device).
                let has_unlisted = incoming_names
                    .keys()
                    .filter_map(|k| normalize_issuer_identity_key(k))
                    .any(|k| !known_iks.contains(&k));
                if has_unlisted {
                    let derived_candidates: Vec<(u32, String)> = services
                        .session
                        .lock()
                        .ok()
                        .and_then(|g| {
                            let active = g.as_ref()?;
                            let mut out = Vec::new();
                            for idx in 1..=max_idx.saturating_add(16) {
                                if let Ok(ik) = active.vault.master.account_identity_key(idx) {
                                    out.push((idx, ik.to_ascii_lowercase()));
                                }
                            }
                            Some(out)
                        })
                        .unwrap_or_default();
                    let mut added_any = false;
                    for (idx, derived_ik) in derived_candidates {
                        if known_iks.contains(&derived_ik) {
                            continue;
                        }
                        let Some(entry) = incoming_names
                            .iter()
                            .find(|(k, _)| {
                                normalize_issuer_identity_key(k).as_deref() == Some(derived_ik.as_str())
                            })
                            .and_then(|(_, v)| v.as_object())
                        else {
                            continue;
                        };
                        let next_name = entry
                            .get("name")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(|s| s.chars().take(80).collect::<String>())
                            .unwrap_or_else(|| format!("Wallet {idx}"));
                        let next_at = entry
                            .get("updatedAt")
                            .and_then(Value::as_i64)
                            .unwrap_or(0)
                            .max(0);
                        let mut row = json!({
                            "index": idx,
                            "name": next_name,
                            "identityKey": derived_ik,
                            "holding": { "kind": "elsewhere", "seq": 0, "deviceId": Value::Null },
                        });
                        if next_at > 0 {
                            if let Some(obj) = row.as_object_mut() {
                                obj.insert("nameUpdatedAt".into(), Value::from(next_at));
                            }
                        }
                        arr.push(row);
                        known_iks.insert(derived_ik);
                        added_any = true;
                        names_changed = true;
                    }
                    if added_any {
                        arr.sort_by_key(|a| a.get("index").and_then(Value::as_u64).unwrap_or(0));
                    }
                }
            }
            if names_changed {
                if let Ok(updated) = serde_json::to_string(&store_val) {
                    let _ = services.durable.set(&store_key, &updated, false);
                    services.notify_snapshot_changed();
                }
            }
        }
    }

    stats
}

fn auth_header_value(headers: &HashMap<String, String>) -> Option<&str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(DEVICE_PEER_AUTH_HEADER))
        .map(|(_, v)| v.as_str())
}

fn error_reply(status: u16, code: &str, description: &str) -> BridgeReply {
    BridgeReply {
        status,
        body: json!({ "status": "error", "code": code, "description": description }).to_string(),
    }
}

/// Handle one `/handcash-device/v1/*` request directly inside `handcash-native`.
pub fn handle_direct_device_peer_request(
    services: &AppServices,
    replay: &Mutex<DeviceAuthReplayCache>,
    method: &str,
    path: &str,
    headers: &HashMap<String, String>,
    _body: &str,
) -> BridgeReply {
    if services.is_network_disabled() {
        return error_reply(503, "NETWORK_DISABLED", "Network access is disabled.");
    }
    let method_upper = method.to_ascii_uppercase();
    if method_upper == "OPTIONS" {
        return BridgeReply {
            status: 200,
            body: String::new(),
        };
    }
    let clean_path = path.trim_end_matches('/');
    let route = clean_path
        .find("/handcash-device/v1/")
        .map(|at| &clean_path[at..])
        .unwrap_or(clean_path);
    if crate::scan_login::is_scan_login_path(route) {
        return crate::scan_login::handle_scan_login_request(services, &method_upper, route, _body);
    }
    if !matches!(
        (method_upper.as_str(), route),
        ("GET", "/handcash-device/v1/health")
            | ("GET", "/handcash-device/v1/snapshot")
            | ("GET", "/handcash-device/v1/pair-info")
            | ("GET", "/handcash-device/v1/identities")
    ) {
        return error_reply(404, "NOT_FOUND", "Unknown device-peer route");
    }

    let (auth_candidates, summary) = {
        let Ok(guard) = services.session.lock() else {
            return error_reply(503, "WALLET_LOCKED", "Session unavailable.");
        };
        let Some(ref active) = *guard else {
            return error_reply(503, "WALLET_LOCKED", "Unlock HandCash on this device first.");
        };
        let mut candidates: Vec<SecretKeyBytes> = vec![active.deriver.root_key().clone()];
        if route == "/handcash-device/v1/identities" {
            // Non-custodial identity bundle: accept auth from any locally held account
            // or the vault coordination identity (account 0), matching vault-link.
            let mut seen_iks = std::collections::HashSet::new();
            if let Ok(ik) = active.deriver.root_key().public_key_hex() {
                seen_iks.insert(ik.to_ascii_lowercase());
            }
            let store_key = format!(
                "{}{}",
                crate::state::VAULT_ACCOUNTS_PREFIX,
                active.vault.record.identity_key
            );
            let mut held_indices: Vec<u32> = vec![0];
            if let Some(raw) = services.durable.get(&store_key) {
                if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                    if let Some(arr) = v.get("accounts").and_then(Value::as_array) {
                        for item in arr {
                            let idx = item.get("index").and_then(Value::as_u64).unwrap_or(0) as u32;
                            let held_here = item
                                .get("holding")
                                .and_then(|h| h.get("kind"))
                                .and_then(Value::as_str)
                                .map(|k| k == "here")
                                .unwrap_or(true);
                            if held_here && !held_indices.contains(&idx) {
                                held_indices.push(idx);
                            }
                        }
                    }
                }
            }
            for idx in held_indices {
                if let Ok(k) = active.vault.master.account_private_key(idx) {
                    if let Ok(ik) = k.public_key_hex() {
                        if seen_iks.insert(ik.to_ascii_lowercase()) {
                            candidates.push(k);
                        }
                    }
                }
            }
        }
        (candidates, active.summary.clone())
    };

    let auth_hdr = auth_header_value(headers);
    let now = now_ms();
    let matched = auth_candidates.into_iter().find_map(|key| {
        verify_device_auth(&key, auth_hdr, &method_upper, route, replay, now)
            .map(|nonce| (key, nonce))
    });
    let Some((root_key, nonce)) = matched else {
        return error_reply(
            401,
            "DEVICE_AUTH_REQUIRED",
            "Only devices signed in to this wallet may ask.",
        );
    };

    let device_id = local_device_id(services);
    let platform = local_platform();
    let value = match route {
        "/handcash-device/v1/health" => json!({
            "ok": true,
            "service": "handcash-device-peer",
            "protocolVersion": DEVICE_PEER_PROTOCOL.0,
            "minProtocolVersion": DEVICE_PEER_PROTOCOL.0,
            "deviceId": device_id,
            "identityKey": summary.identity_key,
            "label": format!("HandCash ({platform})"),
            "platform": platform,
        }),
        "/handcash-device/v1/snapshot" => {
            let snap = services.read_snapshot();
            let friends = services.list_friends();
            let collectables: Vec<Value> = snap
                .items
                .iter()
                .map(|c| {
                    json!({
                        "outpoint": c.outpoint,
                        "origin": c.origin_outpoint,
                        "name": c.name,
                        "app": snap.item_meta.get(&c.outpoint).and_then(|m| m.app.clone()),
                        "satoshis": 1,
                    })
                })
                .collect();
            json!({
                "identityKey": summary.identity_key,
                "deviceId": device_id,
                "label": format!("HandCash ({platform})"),
                "platform": platform,
                "balanceSats": snap.balance.displayed_sats,
                "friends": friends,
                "collectables": collectables,
            })
        }
        "/handcash-device/v1/identities" => export_local_identity_bundle(services, &summary),
        _ => {
            let status = services.brc100.status_snapshot();
            let peer_url = status
                .get("devicePeerLanUrls")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(Value::as_str);
            json!({
                "v": 3,
                "minVersion": 1,
                "deviceId": device_id,
                "identityKey": summary.identity_key,
                "address": summary.address,
                "label": format!("HandCash ({platform})"),
                "platform": platform,
                "peerBaseUrl": peer_url,
            })
        }
    };

    match seal_for_peer(&root_key, &nonce, &value) {
        Ok(sealed) => BridgeReply {
            status: 200,
            body: json!({ "sealed": sealed }).to_string(),
        },
        Err(e) => error_reply(500, "SEAL_FAILED", &e),
    }
}

/// Wire the in-process LAN device-peer handler into `Brc100Bridge` (`:3340`).
pub fn install_direct_device_peer_handler(services: &Arc<AppServices>) {
    let svc = Arc::clone(services);
    let replay = Arc::new(Mutex::new(DeviceAuthReplayCache::default()));
    let limiter = Arc::new(Mutex::new(DevicePeerRateLimiter::default()));
    services
        .brc100
        .set_direct_device_peer_handler(move |method, path, headers, body| {
            if svc.is_network_disabled() {
                return error_reply(503, "NETWORK_DISABLED", "Network access is disabled.");
            }
            let clean_path = path.trim_end_matches('/');
            let route = clean_path
                .find("/handcash-device/v1/")
                .map(|at| &clean_path[at..])
                .unwrap_or(clean_path);
            let now = now_ms();
            let (bucket, limit) = if crate::scan_login::is_scan_login_path(route) {
                ("scan-login", MAX_DEVICE_PEER_SCAN_LOGIN_PER_WINDOW)
            } else if method.eq_ignore_ascii_case("POST") && route == "/handcash-device/v1/holding" {
                ("holding", MAX_DEVICE_PEER_HOLDING_PER_WINDOW)
            } else {
                ("peer", MAX_DEVICE_PEER_REQ_PER_WINDOW)
            };
            let allowed = limiter
                .lock()
                .map(|mut l| l.allow(bucket, limit, now))
                .unwrap_or(false);
            if !allowed {
                return error_reply(
                    429,
                    "RATE_LIMITED",
                    "Too many requests. Please try again shortly.",
                );
            }
            let reply = if method.eq_ignore_ascii_case("POST") && route == "/handcash-device/v1/holding" {
                handle_direct_holding_request(&svc, &replay, headers, body)
            } else {
                handle_direct_device_peer_request(&svc, &replay, method, path, headers, body)
            };
            if reply.status == 401 {
                let auth_ok = limiter
                    .lock()
                    .map(|mut l| l.allow("auth-fail", MAX_DEVICE_PEER_AUTH_FAIL_PER_WINDOW, now_ms()))
                    .unwrap_or(false);
                if !auth_ok {
                    return error_reply(
                        429,
                        "RATE_LIMITED",
                        "Too many requests. Please try again shortly.",
                    );
                }
            }
            reply
        });
}

/// Handle a direct device-to-device BRC-249 `release-request` over `/handcash-device/v1/holding`.
/// Authenticates using any locally held account key or vault coordination key, validates the
/// signed release request, returns a sealed `release-accept` immediately, and spawns the async
/// backup flush + `holder.json` release.
pub fn handle_direct_holding_request(
    services: &Arc<AppServices>,
    replay: &Mutex<DeviceAuthReplayCache>,
    headers: &HashMap<String, String>,
    body: &str,
) -> BridgeReply {
    if services.is_network_disabled() {
        return error_reply(503, "NETWORK_DISABLED", "Network access is disabled.");
    }
    let route = "/handcash-device/v1/holding";
    let vault_accounts = services.list_vault_accounts();
    let (master_ik, active_index, candidates) = {
        let Ok(guard) = services.session.lock() else {
            return error_reply(503, "WALLET_LOCKED", "Session unavailable.");
        };
        let Some(ref active) = *guard else {
            return error_reply(503, "WALLET_LOCKED", "Unlock HandCash on this device first.");
        };
        let mut candidates: Vec<(Option<u32>, SecretKeyBytes)> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for acc in &vault_accounts {
            if !acc.held_here {
                continue;
            }
            if let Ok(k) = active.vault.master.account_private_key(acc.index) {
                if let Ok(ik) = k.public_key_hex() {
                    if seen.insert(ik.to_ascii_lowercase()) {
                        candidates.push((Some(acc.index), k));
                    }
                }
            }
        }
        if let Ok(vroot) = active.vault.master.account_private_key(0) {
            if let Ok(ik) = vroot.public_key_hex() {
                if seen.insert(ik.to_ascii_lowercase()) {
                    candidates.push((None, vroot));
                }
            }
        }
        (
            active.vault.record.identity_key.clone(),
            active.summary.account_index,
            candidates,
        )
    };

    let auth_hdr = auth_header_value(headers);
    let now = now_ms();
    let matched = candidates.iter().find_map(|(_, key)| {
        verify_device_auth(key, auth_hdr, "POST", route, replay, now)
            .map(|nonce| (key.clone(), nonce))
    });
    let Some((auth_key, nonce)) = matched else {
        return error_reply(401, "DEVICE_AUTH_REQUIRED", "Only devices signed in to this wallet may ask.");
    };

    let Ok(outer) = serde_json::from_str::<Value>(body) else {
        return error_reply(400, "BAD_REQUEST", "Invalid JSON body.");
    };
    let Some(sealed_in) = outer.get("sealed").and_then(Value::as_str) else {
        return error_reply(400, "BAD_REQUEST", "Missing sealed payload.");
    };
    let Ok(inner_val) = open_from_peer(&auth_key, &nonce, sealed_in) else {
        return error_reply(400, "BAD_REQUEST", "Could not decrypt direct holding request.");
    };
    let inner_str = inner_val.to_string();
    let device_id = local_device_id(services);

    // Match against any locally held account whose identity key signed the release-request.
    for (idx_opt, key) in candidates {
        let Some(index) = idx_opt else { continue; };
        let Ok(ik) = key.public_key_hex() else { continue; };
        let ik_lower = ik.to_ascii_lowercase();
        let Some(crate::native_services::HoldingMessage::ReleaseRequest(req)) =
            crate::native_services::parse_holding_message(&inner_str, &ik_lower)
        else {
            continue;
        };
        if req.device_id == device_id {
            return error_reply(400, "SELF_REQUEST", "Ignoring own release request.");
        }
        if services.is_device_revoked(&req.device_id) {
            return error_reply(403, "DEVICE_REVOKED", "This device has been revoked.");
        }
        let local = crate::native_services::read_local_holding(services, &master_ik, index);
        match crate::native_services::decide_request_answer(&req, &local, now) {
            crate::native_services::RequestAnswer::Accept => {
                let Ok(accept_env) = crate::native_services::build_signed_release_accept(
                    &key,
                    &device_id,
                    &req.nonce,
                    now_ms(),
                ) else {
                    return error_reply(500, "SIGN_FAILED", "Failed to sign release-accept.");
                };
                let svc_bg = Arc::clone(services);
                let master_bg = master_ik.clone();
                let ik_bg = ik_lower.clone();
                let key_bg = key.clone();
                let dev_bg = device_id.clone();
                let req_dev = req.device_id.clone();
                let local_seq = local.seq();
                let is_active = index == active_index;
                services.engine.runtime_handle().spawn(async move {
                    crate::native_services::complete_accepted_release(
                        &svc_bg,
                        &master_bg,
                        index,
                        &ik_bg,
                        &key_bg,
                        &dev_bg,
                        &req_dev,
                        local_seq,
                        is_active,
                    )
                    .await;
                });
                let reply_payload = json!({ "ok": true, "accepted": true, "accept": accept_env });
                return match seal_for_peer(&auth_key, &nonce, &reply_payload) {
                    Ok(sealed) => BridgeReply {
                        status: 200,
                        body: json!({ "sealed": sealed }).to_string(),
                    },
                    Err(e) => error_reply(500, "SEAL_FAILED", &e),
                };
            }
            _ => {
                let reply_payload = json!({ "ok": true, "accepted": false });
                return match seal_for_peer(&auth_key, &nonce, &reply_payload) {
                    Ok(sealed) => BridgeReply {
                        status: 200,
                        body: json!({ "sealed": sealed }).to_string(),
                    },
                    Err(e) => error_reply(500, "SEAL_FAILED", &e),
                };
            }
        }
    }
    let reply_payload = json!({ "ok": true, "accepted": false });
    match seal_for_peer(&auth_key, &nonce, &reply_payload) {
        Ok(sealed) => BridgeReply {
            status: 200,
            body: json!({ "sealed": sealed }).to_string(),
        },
        Err(e) => error_reply(500, "SEAL_FAILED", &e),
    }
}

fn remaining_attempt_timeout(
    deadline: tokio::time::Instant,
    per_request_timeout: Duration,
) -> Option<Duration> {
    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    if remaining.is_zero() {
        return None;
    }
    let capped = per_request_timeout.min(remaining);
    if capped.is_zero() {
        None
    } else {
        Some(capped)
    }
}

/// Shared keep-alive HTTP client for direct peer holding probes.
fn direct_holding_http_client() -> Option<&'static reqwest::Client> {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    if let Some(c) = CLIENT.get() {
        return Some(c);
    }
    let built = reqwest::Client::builder()
        .timeout(DIRECT_HOLDING_FALLBACK_TIMEOUT)
        .build()
        .ok()?;
    Some(CLIENT.get_or_init(|| built))
}

struct HoldingProbeContext {
    client: reqwest::Client,
    auth_roots: Vec<SecretKeyBytes>,
    req_val: Value,
    identity_key: String,
    req_nonce: String,
    req_device_id: String,
    expected_holder_device: Option<String>,
    deadline: tokio::time::Instant,
    per_request_timeout: Duration,
}

async fn probe_single_holding_peer(
    ctx: Arc<HoldingProbeContext>,
    base_url: String,
) -> Option<crate::native_services::ReleaseAcceptEnvelope> {
    let route = "/handcash-device/v1/holding";
    let url = format!("{base_url}{route}");
    for auth_root in &ctx.auth_roots {
        let attempt_timeout =
            remaining_attempt_timeout(ctx.deadline, ctx.per_request_timeout)?;
        let Ok((auth_hdr, nonce)) = create_device_auth(auth_root, "POST", route, now_ms()) else {
            continue;
        };
        let Ok(sealed_req) = seal_for_peer(auth_root, &nonce, &ctx.req_val) else {
            continue;
        };
        let Ok(resp) = ctx
            .client
            .post(&url)
            .timeout(attempt_timeout)
            .header(DEVICE_PEER_AUTH_HEADER, auth_hdr)
            .header("content-type", "application/json")
            .header("accept", "application/json")
            .body(json!({ "sealed": sealed_req }).to_string())
            .send()
            .await
        else {
            break;
        };
        if resp.status().as_u16() == 401 {
            continue;
        }
        if !resp.status().is_success() {
            break;
        }
        let Ok(Ok(body_val)) = tokio::time::timeout_at(ctx.deadline, resp.json::<Value>()).await
        else {
            break;
        };
        let Some(sealed_resp) = body_val.get("sealed").and_then(Value::as_str) else {
            break;
        };
        let Ok(reply) = open_from_peer(auth_root, &nonce, sealed_resp) else {
            break;
        };
        if reply.get("accepted").and_then(Value::as_bool) != Some(true) {
            break;
        }
        let Some(accept_val) = reply.get("accept") else {
            break;
        };
        let accept_str = accept_val.to_string();
        if let Some(crate::native_services::HoldingMessage::ReleaseAccept(acc)) =
            crate::native_services::parse_holding_message(&accept_str, &ctx.identity_key)
        {
            if crate::native_services::release_accept_matches_holder(
                &acc,
                &ctx.req_nonce,
                &ctx.req_device_id,
                ctx.expected_holder_device.as_deref(),
            ) {
                return Some(acc);
            }
        }
    }
    None
}

async fn send_direct_release_request_to_peers(
    peers: Vec<String>,
    auth_roots: Vec<SecretKeyBytes>,
    identity_key: &str,
    req_env: &crate::native_services::ReleaseRequestEnvelope,
    expected_holder_device: Option<&str>,
    overall_timeout: Duration,
    per_request_timeout: Duration,
) -> Option<crate::native_services::ReleaseAcceptEnvelope> {
    if peers.is_empty()
        || auth_roots.is_empty()
        || overall_timeout.is_zero()
        || per_request_timeout.is_zero()
    {
        return None;
    }
    let deadline = tokio::time::Instant::now() + overall_timeout;
    let client = direct_holding_http_client()?.clone();
    let req_val = serde_json::to_value(req_env).ok()?;
    let ctx = Arc::new(HoldingProbeContext {
        client,
        auth_roots,
        req_val,
        identity_key: identity_key.to_string(),
        req_nonce: req_env.nonce.clone(),
        req_device_id: req_env.device_id.clone(),
        expected_holder_device: expected_holder_device.map(ToString::to_string),
        deadline,
        per_request_timeout,
    });

    let mut peers_iter = peers.into_iter();
    let mut in_flight = tokio::task::JoinSet::new();
    let max_in_flight = MAX_CONCURRENT_PEER_PROBES.max(1);

    for base_url in peers_iter.by_ref().take(max_in_flight) {
        if remaining_attempt_timeout(deadline, per_request_timeout).is_none() {
            break;
        }
        in_flight.spawn(probe_single_holding_peer(Arc::clone(&ctx), base_url));
    }

    let result = tokio::time::timeout_at(deadline, async {
        while let Some(joined) = in_flight.join_next().await {
            if let Ok(Some(acc)) = joined {
                return Some(acc);
            }
            if remaining_attempt_timeout(deadline, per_request_timeout).is_none() {
                break;
            }
            if let Some(base_url) = peers_iter.next() {
                in_flight.spawn(probe_single_holding_peer(Arc::clone(&ctx), base_url));
            }
        }
        None
    })
    .await
    .ok()
    .flatten();

    in_flight.abort_all();
    result
}

/// Try sending a signed BRC-249 `release-request` directly to connected peer devices over
/// `/handcash-device/v1/holding` before falling back to the BRC-33 `account-holding` box.
/// Strictly bounded by `DIRECT_HOLDING_FALLBACK_TIMEOUT` (8 seconds overall) across all
/// peer and auth-key attempts.
pub async fn send_direct_release_request(
    services: &AppServices,
    account_root: &SecretKeyBytes,
    identity_key: &str,
    req_env: &crate::native_services::ReleaseRequestEnvelope,
    expected_holder_device: Option<&str>,
) -> Option<crate::native_services::ReleaseAcceptEnvelope> {
    if services.is_network_disabled() {
        return None;
    }
    let vault_accounts = services.list_vault_accounts();
    let (vault_account_keys, vault_root) = {
        let guard = services.session.lock().ok()?;
        let active = guard.as_ref()?;
        let mut keys = std::collections::HashSet::new();
        if let Some(ik) = normalize_issuer_identity_key(&active.summary.identity_key) {
            keys.insert(ik);
        }
        if let Some(ik) = normalize_issuer_identity_key(identity_key) {
            keys.insert(ik);
        }
        for acc in &vault_accounts {
            if let Some(ik) = normalize_issuer_identity_key(&acc.identity_key) {
                keys.insert(ik);
            }
        }
        (keys, active.vault.master.account_private_key(0).ok())
    };

    let mut seen_urls = std::collections::HashSet::new();
    let peers: Vec<String> = services
        .durable
        .get(DEVICE_WALLETS_STORAGE_KEY)
        .and_then(|r| serde_json::from_str::<Value>(&r).ok())
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|w| {
            if w.get("isLocal").and_then(Value::as_bool) == Some(true) {
                return None;
            }
            let ik = w
                .get("identityKey")
                .and_then(Value::as_str)
                .and_then(normalize_issuer_identity_key)?;
            if !vault_account_keys.contains(&ik) {
                return None;
            }
            let url = w.get("peerBaseUrl").and_then(Value::as_str)?.trim();
            if !is_allowed_device_peer_url(url) {
                return None;
            }
            let clean = url.trim_end_matches('/').to_string();
            if !seen_urls.insert(clean.clone()) {
                return None;
            }
            Some(clean)
        })
        .collect();
    if peers.is_empty() {
        return None;
    }

    let mut auth_roots: Vec<SecretKeyBytes> = vec![account_root.clone()];
    if let Some(vr) = vault_root {
        if vr.as_bytes() != account_root.as_bytes() {
            auth_roots.push(vr);
        }
    }
    send_direct_release_request_to_peers(
        peers,
        auth_roots,
        identity_key,
        req_env,
        expected_holder_device,
        DIRECT_HOLDING_FALLBACK_TIMEOUT,
        DIRECT_HOLDING_PER_REQUEST_TIMEOUT,
    )
    .await
}

/// Fetch missing identity profiles, BAP packages, and card links from all connected
/// devices: LAN peers in `handcash.deviceWallets.v1` and same-vault BRC-33 messagebox
/// (`inbox` identity cards + own-box `vault-identities`).
pub async fn sync_identities_from_connected_peers(
    services: &Arc<AppServices>,
) -> Result<IdentityMergeStats, String> {
    sync_identities_inner(services, false).await
}

/// Manual sync triggered by user action (requests fresh identity cards from sibling accounts
/// and friends immediately and performs a short follow-up inbox poll).
pub async fn sync_identities_from_connected_peers_manual(
    services: &Arc<AppServices>,
) -> Result<IdentityMergeStats, String> {
    sync_identities_inner(services, true).await
}

async fn sync_identities_inner(
    services: &Arc<AppServices>,
    manual: bool,
) -> Result<IdentityMergeStats, String> {
    if services.is_network_disabled() {
        return Err("Network access is disabled.".into());
    }
    let accounts = services.list_vault_accounts();
    let (summary, vault_account_keys, auth_candidates) = {
        let guard = services.session.lock().map_err(|e| e.to_string())?;
        let Some(ref active) = *guard else {
            return Err("Unlock HandCash first.".into());
        };
        let mut vault_keys = std::collections::HashSet::new();
        if let Some(ik) = normalize_issuer_identity_key(&active.summary.identity_key) {
            vault_keys.insert(ik);
        }
        if let Some(ik) = normalize_issuer_identity_key(&active.vault.record.identity_key) {
            vault_keys.insert(ik);
        }
        for acc in &accounts {
            if let Some(ik) = normalize_issuer_identity_key(&acc.identity_key) {
                vault_keys.insert(ik);
            }
        }
        // Auth keys for non-custodial /identities fetches: locally held accounts + vault identity (account 0).
        let mut candidates: Vec<(String, SecretKeyBytes)> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let active_held = accounts
            .iter()
            .find(|a| a.index == active.summary.account_index)
            .map(|a| a.held_here)
            .unwrap_or(true);
        if active_held {
            let k = active.deriver.root_key().clone();
            if let Ok(ik) = k.public_key_hex() {
                let ik_l = ik.to_ascii_lowercase();
                if seen.insert(ik_l.clone()) {
                    candidates.push((ik_l, k));
                }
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
                        candidates.push((ik_l, k));
                    }
                }
            }
        }
        if let Ok(vroot) = active.vault.master.account_private_key(0) {
            if let Ok(ik) = vroot.public_key_hex() {
                let ik_l = ik.to_ascii_lowercase();
                if seen.insert(ik_l.clone()) {
                    candidates.push((ik_l, vroot));
                }
            }
        }
        (active.summary.clone(), vault_keys, candidates)
    };

    let mut seen_urls = std::collections::HashSet::new();
    let peers: Vec<(String, String)> = services
        .durable
        .get(DEVICE_WALLETS_STORAGE_KEY)
        .and_then(|r| serde_json::from_str::<Value>(&r).ok())
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|w| {
            if w.get("isLocal").and_then(Value::as_bool) == Some(true) {
                return None;
            }
            let ik = w
                .get("identityKey")
                .and_then(Value::as_str)
                .and_then(normalize_issuer_identity_key)?;
            if !vault_account_keys.contains(&ik) {
                return None;
            }
            let url = w.get("peerBaseUrl").and_then(Value::as_str)?.trim();
            if !is_allowed_device_peer_url(url) {
                return None;
            }
            let clean = url.trim_end_matches('/').to_string();
            if !seen_urls.insert(clean.clone()) {
                return None;
            }
            Some((clean, ik))
        })
        .collect();

    let mut totals = IdentityMergeStats::default();

    if !peers.is_empty() && !auth_candidates.is_empty() {
        let bundles = fetch_peer_identity_bundles(
            peers,
            auth_candidates,
            vault_account_keys,
            PEER_IDENTITY_SYNC_TIMEOUT,
            PEER_IDENTITY_SYNC_PER_REQUEST_TIMEOUT,
        )
        .await?;
        for bundle in bundles {
            let merged = merge_remote_identity_bundle(services, &summary.chain, &bundle);
            totals.profiles_added += merged.profiles_added;
            totals.bap_packages_added += merged.bap_packages_added;
            totals.cards_added += merged.cards_added;
        }
    }

    // Always sync via BRC-33 messagebox (`inbox` identity cards + vault-level `vault-identities`),
    // which reaches connected same-vault devices even without LAN pairing or WebRTC.
    if let Ok(mb_stats) = crate::messagebox::sync_messagebox_identities(services, manual).await {
        totals.profiles_added += mb_stats.profiles_added;
        totals.bap_packages_added += mb_stats.bap_packages_added;
        totals.cards_added += mb_stats.cards_added;
    }

    if totals.profiles_added > 0 || totals.bap_packages_added > 0 || totals.cards_added > 0 {
        crate::ui::friends::notify_friends_changed(services);
    }
    Ok(totals)
}

struct IdentityProbeContext {
    client: reqwest::Client,
    auth_candidates: Vec<(String, SecretKeyBytes)>,
    vault_account_keys: std::collections::HashSet<String>,
    deadline: tokio::time::Instant,
    per_request_timeout: Duration,
}

async fn probe_single_identity_peer(
    ctx: Arc<IdentityProbeContext>,
    base_url: String,
    peer_expected_ik: String,
) -> Option<Value> {
    let route = "/handcash-device/v1/identities";
    // Try the candidate matching the peer's recorded identityKey first, then other vault keys.
    let mut ordered: Vec<&SecretKeyBytes> = Vec::with_capacity(ctx.auth_candidates.len());
    for (ik, k) in &ctx.auth_candidates {
        if *ik == peer_expected_ik {
            ordered.push(k);
        }
    }
    for (ik, k) in &ctx.auth_candidates {
        if *ik != peer_expected_ik {
            ordered.push(k);
        }
    }
    let url = format!("{base_url}{route}");
    for root_key in ordered {
        let attempt_timeout =
            remaining_attempt_timeout(ctx.deadline, ctx.per_request_timeout)?;
        let Ok((auth_hdr, nonce)) = create_device_auth(root_key, "GET", route, now_ms()) else {
            continue;
        };
        let Ok(resp) = ctx
            .client
            .get(&url)
            .timeout(attempt_timeout)
            .header(DEVICE_PEER_AUTH_HEADER, auth_hdr)
            .header("accept", "application/json")
            .send()
            .await
        else {
            break;
        };
        if resp.status().as_u16() == 401 {
            continue;
        }
        if !resp.status().is_success() {
            break;
        }
        let Ok(Ok(body_val)) = tokio::time::timeout_at(ctx.deadline, resp.json::<Value>()).await
        else {
            break;
        };
        let Some(sealed) = body_val.get("sealed").and_then(Value::as_str) else {
            break;
        };
        let Ok(bundle) = open_from_peer(root_key, &nonce, sealed) else {
            break;
        };
        let peer_ik = bundle
            .get("identityKey")
            .and_then(Value::as_str)
            .and_then(normalize_issuer_identity_key);
        if !peer_ik.is_some_and(|ik| ctx.vault_account_keys.contains(&ik)) {
            break;
        }
        return Some(bundle);
    }
    None
}

async fn fetch_peer_identity_bundles(
    peers: Vec<(String, String)>,
    auth_candidates: Vec<(String, SecretKeyBytes)>,
    vault_account_keys: std::collections::HashSet<String>,
    overall_timeout: Duration,
    per_request_timeout: Duration,
) -> Result<Vec<Value>, String> {
    if peers.is_empty()
        || auth_candidates.is_empty()
        || overall_timeout.is_zero()
        || per_request_timeout.is_zero()
    {
        return Ok(Vec::new());
    }
    let deadline = tokio::time::Instant::now() + overall_timeout;
    let client = reqwest::Client::builder()
        .timeout(per_request_timeout.min(overall_timeout))
        .build()
        .map_err(|e| e.to_string())?;
    let ctx = Arc::new(IdentityProbeContext {
        client,
        auth_candidates,
        vault_account_keys,
        deadline,
        per_request_timeout,
    });

    let mut peers_iter = peers.into_iter();
    let mut in_flight = tokio::task::JoinSet::new();
    let max_in_flight = MAX_CONCURRENT_PEER_PROBES.max(1);

    for (base_url, peer_expected_ik) in peers_iter.by_ref().take(max_in_flight) {
        if remaining_attempt_timeout(deadline, per_request_timeout).is_none() {
            break;
        }
        in_flight.spawn(probe_single_identity_peer(
            Arc::clone(&ctx),
            base_url,
            peer_expected_ik,
        ));
    }

    let mut bundles = Vec::new();
    let _ = tokio::time::timeout_at(deadline, async {
        while let Some(joined) = in_flight.join_next().await {
            if let Ok(Some(bundle)) = joined {
                bundles.push(bundle);
            }
            if remaining_attempt_timeout(deadline, per_request_timeout).is_none() {
                break;
            }
            if let Some((base_url, peer_expected_ik)) = peers_iter.next() {
                in_flight.spawn(probe_single_identity_peer(
                    Arc::clone(&ctx),
                    base_url,
                    peer_expected_ik,
                ));
            }
        }
    })
    .await;
    in_flight.abort_all();
    Ok(bundles)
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
        std::env::temp_dir().join(format!("hc-dev-peer-{tag}-{nanos}"))
    }

    #[test]
    fn device_auth_and_sealing_roundtrip_and_reject_replay_or_wrong_key() {
        let root = SecretKeyBytes::from_hex(&"22".repeat(32)).unwrap();
        let stranger = SecretKeyBytes::from_hex(&"33".repeat(32)).unwrap();
        let replay = Mutex::new(DeviceAuthReplayCache::default());
        let now = now_ms();
        let route = "/handcash-device/v1/identities";

        let (hdr, nonce) = create_device_auth(&root, "GET", route, now).unwrap();
        assert_eq!(
            verify_device_auth(&root, Some(&hdr), "GET", route, &replay, now),
            Some(nonce.clone())
        );
        // Replay refused
        assert_eq!(
            verify_device_auth(&root, Some(&hdr), "GET", route, &replay, now),
            None
        );
        // Wrong key refused
        let (hdr2, _) = create_device_auth(&stranger, "GET", route, now).unwrap();
        assert_eq!(
            verify_device_auth(&root, Some(&hdr2), "GET", route, &replay, now),
            None
        );

        // Seal & open
        let payload = json!({ "hello": "world", "count": 3 });
        let sealed = seal_for_peer(&root, &nonce, &payload).unwrap();
        assert_eq!(open_from_peer(&root, &nonce, &sealed).unwrap(), payload);
        assert!(open_from_peer(&stranger, &nonce, &sealed).is_err());
    }

    #[test]
    fn direct_identities_endpoint_syncs_profiles_between_two_devices() {
        let dir_a = temp_dir("a");
        let dir_b = temp_dir("b");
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
        let sum_b = svc_b
            .restore_vault(
                "alice",
                phrase,
                "",
                "Pass1234!",
                "main",
                handcash_primitives::keys::MnemonicScheme::Brc157,
            )
            .unwrap();
        assert_eq!(sum_a.identity_key, sum_b.identity_key);

        // Verify canonical BAP ID matches bap_id_for_deriver on both devices
        let expected_bap = handcash_primitives::keys::bap_id_for_deriver(
            &svc_a.session.lock().unwrap().as_ref().unwrap().deriver,
        )
        .unwrap();
        let view_a = svc_a.list_public_identities_view(&sum_a);
        assert_eq!(view_a.rows[0].bap_id, expected_bap);

        // Device A saves a profile; Device B does not have it.
        svc_a
            .save_public_identity_profile(&sum_a, &sum_a.identity_key, "Atlas Studio", "Creators", None)
            .unwrap();
        assert!(svc_b.identity_profile_for(&sum_b.chain, &sum_b.identity_key).is_none());
        let before = svc_b.resolve_issuer_display(&sum_b.chain, &sum_b.identity_key, None, true);
        assert_eq!(before.state, "key");

        let root_b = svc_b.session.lock().unwrap().as_ref().unwrap().deriver.root_key().clone();
        let route = "/handcash-device/v1/identities";
        let (hdr, nonce) = create_device_auth(&root_b, "GET", route, now_ms()).unwrap();
        let mut headers = HashMap::new();
        headers.insert(DEVICE_PEER_AUTH_HEADER.to_string(), hdr);

        let replay_a = Mutex::new(DeviceAuthReplayCache::default());
        let reply = handle_direct_device_peer_request(&svc_a, &replay_a, "GET", route, &headers, "");
        assert_eq!(reply.status, 200);
        assert!(!reply.body.contains("Atlas Studio"));

        let body_val: Value = serde_json::from_str(&reply.body).unwrap();
        let sealed = body_val.get("sealed").and_then(Value::as_str).unwrap();
        let bundle = open_from_peer(&root_b, &nonce, sealed).unwrap();
        let stats = merge_remote_identity_bundle(&svc_b, &sum_b.chain, &bundle);
        assert_eq!(stats.profiles_added, 1);

        let synced = svc_b
            .identity_profile_for(&sum_b.chain, &sum_b.identity_key)
            .expect("profile synced to device B");
        assert_eq!(synced.name, "Atlas Studio");
        assert_eq!(synced.description, "Creators");

        // After sync, resolve_issuer_display resolves the profile and verified trust state
        let after = svc_b.resolve_issuer_display(&sum_b.chain, &sum_b.identity_key, None, true);
        assert_eq!(after.label, "Atlas Studio");
        assert_eq!(after.state, "verified");
    }

    #[test]
    fn direct_identities_syncs_all_held_wallets_across_different_selected_accounts() {
        let dir_a = temp_dir("multi-a");
        let dir_b = temp_dir("multi-b");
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

        // Device A creates Account 1, saves a profile on Account 1, then switches back to Account 0.
        let (acc_a1, sum_a1) = svc_a.create_vault_account().unwrap();
        svc_a
            .save_public_identity_profile(
                &sum_a1,
                &sum_a1.identity_key,
                "Secondary Wallet",
                "Not selected on A",
                None,
            )
            .unwrap();
        svc_a.switch_vault_account(0).unwrap();
        svc_a
            .save_public_identity_profile(&sum_a0, &sum_a0.identity_key, "Primary Wallet", "Selected on A", None)
            .unwrap();

        // Device B creates and selects Account 1 (different selected account than Device A!).
        let (_acc_b1, sum_b1) = svc_b.create_vault_account().unwrap();
        assert_eq!(sum_b1.identity_key, acc_a1.identity_key);
        assert!(svc_b.account_profile_for(&sum_b1.chain, 0, &sum_a0.identity_key).is_none());
        assert!(svc_b.account_profile_for(&sum_b1.chain, 1, &sum_a1.identity_key).is_none());

        // Device B authenticates with its active Account 1 key while Device A has Account 0 selected.
        let root_b1 = svc_b.session.lock().unwrap().as_ref().unwrap().deriver.root_key().clone();
        let route = "/handcash-device/v1/identities";
        let (hdr, nonce) = create_device_auth(&root_b1, "GET", route, now_ms()).unwrap();
        let mut headers = HashMap::new();
        headers.insert(DEVICE_PEER_AUTH_HEADER.to_string(), hdr);

        let replay_a = Mutex::new(DeviceAuthReplayCache::default());
        let reply = handle_direct_device_peer_request(&svc_a, &replay_a, "GET", route, &headers, "");
        assert_eq!(reply.status, 200);

        let body_val: Value = serde_json::from_str(&reply.body).unwrap();
        let sealed = body_val.get("sealed").and_then(Value::as_str).unwrap();
        let bundle = open_from_peer(&root_b1, &nonce, sealed).unwrap();
        let pres = bundle
            .get("accountPresentations")
            .and_then(Value::as_array)
            .expect("accountPresentations exported for all held accounts");
        assert!(pres.len() >= 2);

        let stats = merge_remote_identity_bundle(&svc_b, &sum_b1.chain, &bundle);
        assert_eq!(stats.profiles_added, 2);
        assert!(stats.cards_added >= 2);

        let p0 = svc_b
            .account_profile_for(&sum_b1.chain, 0, &sum_a0.identity_key)
            .expect("Account 0 profile synced");
        assert_eq!(p0.name, "Primary Wallet");
        let p1 = svc_b
            .account_profile_for(&sum_b1.chain, 1, &sum_a1.identity_key)
            .expect("Account 1 profile synced");
        assert_eq!(p1.name, "Secondary Wallet");
    }

    #[test]
    fn peer_identity_bundle_lists_newly_created_peer_subaccount_as_elsewhere() {
        let dir_a = std::env::temp_dir().join(format!("hc-peer-newacct-a-{}-{}", std::process::id(), now_ms()));
        let dir_b = std::env::temp_dir().join(format!("hc-peer-newacct-b-{}-{}", std::process::id(), now_ms()));
        let svc_a = AppServices::open_in(dir_a.clone(), true).unwrap();
        let svc_b = AppServices::open_in(dir_b.clone(), true).unwrap();
        let phrase = "absurd avoid scissors anxiety gather lottery category door army half long cage bachelor another expect people blade school educate curtain scrub monitor lady beyond";
        let _sum_a0 = svc_a
            .restore_vault(
                "alice",
                phrase,
                "",
                "Pass1234!",
                "test",
                handcash_primitives::keys::MnemonicScheme::Brc157,
            )
            .unwrap();
        let sum_b0 = svc_b
            .restore_vault(
                "alice",
                phrase,
                "",
                "Pass1234!",
                "test",
                handcash_primitives::keys::MnemonicScheme::Brc157,
            )
            .unwrap();

        // Device A spins up Wallet 1 while Device B only knows Primary (account 0).
        let (acc_a1, _) = svc_a.create_vault_account().unwrap();
        assert_eq!(acc_a1.index, 1);
        assert_eq!(svc_b.list_vault_accounts().len(), 1);

        let root_b = svc_b.session.lock().unwrap().as_ref().unwrap().deriver.root_key().clone();
        let route = "/handcash-device/v1/identities";
        let (hdr, nonce) = create_device_auth(&root_b, "GET", route, now_ms()).unwrap();
        let mut headers = HashMap::new();
        headers.insert(DEVICE_PEER_AUTH_HEADER.to_string(), hdr);

        let replay_a = Mutex::new(DeviceAuthReplayCache::default());
        let reply = handle_direct_device_peer_request(&svc_a, &replay_a, "GET", route, &headers, "");
        assert_eq!(reply.status, 200);

        let body_val: Value = serde_json::from_str(&reply.body).unwrap();
        let sealed = body_val.get("sealed").and_then(Value::as_str).unwrap();
        let bundle = open_from_peer(&root_b, &nonce, sealed).unwrap();
        let _ = merge_remote_identity_bundle(&svc_b, &sum_b0.chain, &bundle);

        let accounts_b = svc_b.list_vault_accounts();
        assert_eq!(accounts_b.len(), 2, "expected Wallet 1 synced from peer, got {accounts_b:?}");
        assert_eq!(accounts_b[1].index, 1);
        assert_eq!(accounts_b[1].identity_key.to_ascii_lowercase(), acc_a1.identity_key.to_ascii_lowercase());
        assert!(!accounts_b[1].held_here, "peer-discovered account must be marked elsewhere");
        assert_eq!(svc_b.read_snapshot().vault_accounts.len(), 2);

        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
    }

    #[test]
    fn device_peer_url_validation_pairing_proof_and_forged_profile_rejection() {
        assert!(is_allowed_device_peer_url("https://peer.handcash.io:3340"));
        assert!(is_allowed_device_peer_url("http://127.0.0.1:3340"));
        assert!(is_allowed_device_peer_url("http://192.168.1.42:3340"));
        assert!(is_allowed_device_peer_url("http://macbook.local:3340"));
        for bad in [
            "http://evil.example:3340",
            "http://127.0.0.1.evil.tld:3340",
            "http://localhost@evil.example:3340",
            "https://user:pass@peer.handcash.io:3340",
            "javascript:alert(1)",
        ] {
            assert!(!is_allowed_device_peer_url(bad), "must reject {bad}");
        }

        // Authenticated comparison-code verification.
        let secret = "33".repeat(32);
        let approver = SecretKeyBytes::random().public_key_hex().unwrap().to_ascii_lowercase();
        let nonce = "0123456789abcdef0123456789abcdef";
        let proof = handcash_machines::pairing_code::compute_pairing_confirm_proof(&secret, &approver, nonce, "778899").unwrap();
        assert!(verify_pairing_comparison_code(&secret, &approver, nonce, "778899", &proof));
        assert!(!verify_pairing_comparison_code(&secret, &approver, nonce, "778898", &proof));

        // Unverified profile certificate without valid BRC-52 signature/keyring MUST be rejected.
        let dir = std::env::temp_dir().join(format!("hc-peer-forged-prof-{}-{}", std::process::id(), now_ms()));
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (sum, _) = svc.create_vault("prof", "Pass1234!", "test").unwrap();
        let fake_ik = SecretKeyBytes::random().public_key_hex().unwrap().to_ascii_lowercase();
        let forged_bundle = json!({
            "v": 1,
            "chain": sum.chain,
            "identityKey": sum.identity_key,
            "profiles": [{
                "identityKey": fake_ik,
                "name": "Spoofed User",
                "description": "Unsigned",
                "issuedAt": "2026-01-01T00:00:00.000Z",
                "record": {
                    "certificate": {
                        "subject": fake_ik,
                        "certifier": fake_ik,
                        "signature": "",
                    }
                }
            }]
        });
        let stats = merge_remote_identity_bundle(&svc, &sum.chain, &forged_bundle);
        assert_eq!(stats.profiles_added, 0, "forged unsigned profile must not be merged");
        let _ = std::fs::remove_dir_all(&dir);
    }

    async fn read_mock_http_request(
        stream: &mut tokio::net::TcpStream,
    ) -> Option<(HashMap<String, String>, String)> {
        use tokio::io::AsyncReadExt;
        let mut buf = Vec::with_capacity(4096);
        let mut chunk = [0u8; 2048];
        let header_end = loop {
            let n = stream.read(&mut chunk).await.ok()?;
            if n == 0 {
                return None;
            }
            buf.extend_from_slice(&chunk[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
            if buf.len() > 65_536 {
                return None;
            }
        };
        let header_str = std::str::from_utf8(&buf[..header_end]).ok()?;
        let mut headers = HashMap::new();
        let mut content_len = 0usize;
        for line in header_str.lines().skip(1) {
            if let Some((k, v)) = line.split_once(':') {
                let k_low = k.trim().to_ascii_lowercase();
                let v_trim = v.trim().to_string();
                if k_low == "content-length" {
                    content_len = v_trim.parse().unwrap_or(0);
                }
                headers.insert(k_low, v_trim);
            }
        }
        while buf.len() < header_end + content_len {
            let n = stream.read(&mut chunk).await.ok()?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        let end = buf.len().min(header_end + content_len);
        let body = String::from_utf8_lossy(&buf[header_end..end]).to_string();
        Some((headers, body))
    }

    async fn write_mock_http_json(stream: &mut tokio::net::TcpStream, body: &str) {
        use tokio::io::AsyncWriteExt;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(resp.as_bytes()).await;
        let _ = stream.flush().await;
        let _ = stream.shutdown().await;
    }

    async fn spawn_blackhole_peer(
        accepted: Arc<std::sync::atomic::AtomicUsize>,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = listener.accept().await {
                accepted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                held.push(stream);
            }
        });
        (format!("http://127.0.0.1:{}", addr.port()), handle)
    }

    #[test]
    fn direct_holding_fallback_enforces_overall_deadline_across_hanging_peers() {
        // Verify BRC-249 8s overall direct-dial fallback bound constants.
        assert_eq!(DIRECT_HOLDING_FALLBACK_TIMEOUT, Duration::from_secs(8));
        assert_eq!(DIRECT_HOLDING_PER_REQUEST_TIMEOUT, Duration::from_secs(2));
        assert_eq!(PEER_IDENTITY_SYNC_TIMEOUT, Duration::from_secs(8));

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            // Verify per-attempt timeout capping against remaining deadline budget.
            let now = tokio::time::Instant::now();
            assert_eq!(
                remaining_attempt_timeout(now + Duration::from_secs(5), Duration::from_secs(2)),
                Some(Duration::from_secs(2))
            );
            let capped = remaining_attempt_timeout(
                now + Duration::from_millis(400),
                Duration::from_secs(2),
            )
            .expect("remaining budget under cap");
            assert!(capped <= Duration::from_millis(400) && !capped.is_zero());
            assert_eq!(remaining_attempt_timeout(now, Duration::from_secs(2)), None);
            assert_eq!(
                remaining_attempt_timeout(now + Duration::from_secs(5), Duration::ZERO),
                None
            );

            // 10 hanging peers × 200ms per-request would take >= 2000ms serially;
            // overall 350ms deadline must terminate probing well before serial sum.
            let accepted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let mut peers = Vec::new();
            let mut handles = Vec::new();
            for _ in 0..10 {
                let (url, h) = spawn_blackhole_peer(Arc::clone(&accepted)).await;
                peers.push(url);
                handles.push(h);
            }

            let root = SecretKeyBytes::from_hex(&"44".repeat(32)).unwrap();
            let vault_root = SecretKeyBytes::from_hex(&"55".repeat(32)).unwrap();
            let ik = root.public_key_hex().unwrap().to_ascii_lowercase();
            let req_env = crate::native_services::build_signed_release_request(
                &root,
                1,
                "dev-requester",
                now_ms(),
            )
            .unwrap();

            let started = std::time::Instant::now();
            let res = send_direct_release_request_to_peers(
                peers,
                vec![root, vault_root],
                &ik,
                &req_env,
                None,
                Duration::from_millis(350),
                Duration::from_millis(200),
            )
            .await;
            let elapsed = started.elapsed();

            for h in handles {
                h.abort();
            }

            assert!(res.is_none(), "all hanging peers must fall back to None");
            assert!(
                accepted.load(std::sync::atomic::Ordering::SeqCst) >= MAX_CONCURRENT_PEER_PROBES,
                "expected peers to actually receive dial attempts"
            );
            assert!(
                elapsed >= Duration::from_millis(300),
                "expected dial to wait on hanging peers until deadline, got {elapsed:?}"
            );
            assert!(
                elapsed < Duration::from_millis(900),
                "overall fallback deadline exceeded: {elapsed:?} (unbounded serial would be >= 2s)"
            );
        });
    }

    #[test]
    fn direct_holding_succeeds_from_live_peer_behind_hanging_peers_within_deadline() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let root = SecretKeyBytes::from_hex(&"66".repeat(32)).unwrap();
            let ik = root.public_key_hex().unwrap().to_ascii_lowercase();
            let req_env = crate::native_services::build_signed_release_request(
                &root,
                3,
                "dev-requester",
                now_ms(),
            )
            .unwrap();

            let accepted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let mut peers = Vec::new();
            let mut handles = Vec::new();
            for _ in 0..5 {
                let (url, h) = spawn_blackhole_peer(Arc::clone(&accepted)).await;
                peers.push(url);
                handles.push(h);
            }

            // Put a live responding peer at the tail behind 5 hanging peers.
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let live_addr = listener.local_addr().unwrap();
            let root_srv = root.clone();
            let expected_nonce = req_env.nonce.clone();
            let live_handle = tokio::spawn(async move {
                let replay = Mutex::new(DeviceAuthReplayCache::default());
                if let Ok((mut stream, _)) = listener.accept().await {
                    if let Some((headers, _body)) = read_mock_http_request(&mut stream).await {
                        let auth_hdr = headers.get(DEVICE_PEER_AUTH_HEADER).map(String::as_str);
                        if let Some(nonce) = verify_device_auth(
                            &root_srv,
                            auth_hdr,
                            "POST",
                            "/handcash-device/v1/holding",
                            &replay,
                            now_ms(),
                        ) {
                            let accept_env = crate::native_services::build_signed_release_accept(
                                &root_srv,
                                "dev-holder",
                                &expected_nonce,
                                now_ms(),
                            )
                            .unwrap();
                            let payload = json!({
                                "ok": true,
                                "accepted": true,
                                "accept": accept_env
                            });
                            let sealed = seal_for_peer(&root_srv, &nonce, &payload).unwrap();
                            let resp_body = json!({ "sealed": sealed }).to_string();
                            write_mock_http_json(&mut stream, &resp_body).await;
                        }
                    }
                }
            });
            peers.push(format!("http://127.0.0.1:{}", live_addr.port()));
            handles.push(live_handle);

            let started = std::time::Instant::now();
            let got = send_direct_release_request_to_peers(
                peers,
                vec![root],
                &ik,
                &req_env,
                None,
                Duration::from_secs(2),
                Duration::from_millis(150),
            )
            .await;
            let elapsed = started.elapsed();

            for h in handles {
                h.abort();
            }

            let acc = got.expect("live peer behind hanging peers should accept within deadline");
            assert_eq!(acc.nonce, req_env.nonce);
            assert_eq!(acc.device_id, "dev-holder");
            assert!(
                elapsed < Duration::from_secs(1),
                "expected bounded concurrent probing to reach live peer quickly, got {elapsed:?}"
            );
        });
    }

    #[test]
    fn peer_identity_sync_enforces_overall_deadline_and_keeps_fast_peer_bundles() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let root = SecretKeyBytes::from_hex(&"77".repeat(32)).unwrap();
            let ik = root.public_key_hex().unwrap().to_ascii_lowercase();

            // Fast live peer first, followed by 6 hanging peers.
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let live_addr = listener.local_addr().unwrap();
            let root_srv = root.clone();
            let ik_srv = ik.clone();
            let live_handle = tokio::spawn(async move {
                let replay = Mutex::new(DeviceAuthReplayCache::default());
                if let Ok((mut stream, _)) = listener.accept().await {
                    if let Some((headers, _body)) = read_mock_http_request(&mut stream).await {
                        let auth_hdr = headers.get(DEVICE_PEER_AUTH_HEADER).map(String::as_str);
                        if let Some(nonce) = verify_device_auth(
                            &root_srv,
                            auth_hdr,
                            "GET",
                            "/handcash-device/v1/identities",
                            &replay,
                            now_ms(),
                        ) {
                            let bundle = json!({
                                "v": 1,
                                "chain": "main",
                                "identityKey": ik_srv,
                                "profiles": []
                            });
                            let sealed = seal_for_peer(&root_srv, &nonce, &bundle).unwrap();
                            let resp_body = json!({ "sealed": sealed }).to_string();
                            write_mock_http_json(&mut stream, &resp_body).await;
                        }
                    }
                }
            });

            let accepted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let mut peers = vec![(format!("http://127.0.0.1:{}", live_addr.port()), ik.clone())];
            let mut handles = vec![live_handle];
            for _ in 0..6 {
                let (url, h) = spawn_blackhole_peer(Arc::clone(&accepted)).await;
                peers.push((url, ik.clone()));
                handles.push(h);
            }

            let mut vault_keys = std::collections::HashSet::new();
            vault_keys.insert(ik.clone());

            let started = std::time::Instant::now();
            let bundles = fetch_peer_identity_bundles(
                peers,
                vec![(ik.clone(), root)],
                vault_keys,
                Duration::from_millis(350),
                Duration::from_millis(250),
            )
            .await
            .unwrap();
            let elapsed = started.elapsed();

            for h in handles {
                h.abort();
            }

            assert_eq!(
                bundles.len(),
                1,
                "fast peer bundle must be preserved when slower peers hit overall deadline"
            );
            assert!(
                elapsed >= Duration::from_millis(300) && elapsed < Duration::from_millis(900),
                "identity sync probing must honor overall deadline, got {elapsed:?}"
            );
        });
    }

    #[test]
    fn replay_cache_is_bounded_and_prunes_expired_entries() {
        let mut cache = DeviceAuthReplayCache::default();
        let base = 1_000_000;
        for i in 0..MAX_REPLAY_CACHE_ENTRIES {
            assert!(cache.check_and_insert(&format!("n-{i}"), base, base));
        }
        // At capacity within the active window, new nonces fail closed.
        assert!(!cache.check_and_insert("overflow", base, base));
        // Once the window expires, expired entries are pruned and new nonces succeed.
        let later = base + DEVICE_PEER_AUTH_WINDOW_MS + 1;
        assert!(cache.check_and_insert("fresh", later, later));
    }

    #[test]
    fn rate_limiter_enforces_window_and_bucket_caps() {
        let mut limiter = DevicePeerRateLimiter::default();
        let now = 500_000;
        assert!(limiter.allow("holding", 2, now));
        assert!(limiter.allow("holding", 2, now + 10));
        assert!(!limiter.allow("holding", 2, now + 20));
        // Window rollover restores budget.
        assert!(limiter.allow("holding", 2, now + DEVICE_PEER_RATE_WINDOW_MS + 1));
        // Distinct bucket cap fails closed.
        for i in 0..MAX_DEVICE_PEER_RATE_BUCKETS {
            limiter.allow(&format!("b-{i}"), 1, now + DEVICE_PEER_RATE_WINDOW_MS + 1);
        }
        assert!(!limiter.allow("overflow-bucket", 1, now + DEVICE_PEER_RATE_WINDOW_MS + 1));
    }
}
