// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Root-signed HandCash service directory (1:1 parity with
//! `src/wallet/handcashTrustRoot.ts` and `src/wallet/serviceDirectory.ts`).
//!
//! Anchors trust in the pinned HandCash root identity key so BRC-39 wallet
//! backup and other HandCash services can move domains via signed endpoint
//! updates without breaking existing installs or requiring manual migration.

use crate::state::{now_ms, AppServices};
use base64::engine::general_purpose::{STANDARD as BASE64, URL_SAFE_NO_PAD};
use base64::Engine as _;
use handcash_primitives::encoding::{decode_hex, encode_hex, sha256};
use handcash_primitives::keys::{
    anyone_private_key, sign_ecdsa_compact, verify_ecdsa_der, Counterparty, KeyDeriver,
    SecretKeyBytes,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::time::Duration;

/// Pinned HandCash root authority public key (6th derived HandCash Vault Account).
pub const HANDCASH_SERVICE_ROOT_KEY: &str =
    "03e89e3d48736fb60577fb7f19f5d7e78317cb5dad64ba5148bf4bff9938b409e1";

/// Existing pinned HandCash handle certifier key (`HANDLE_CERTIFIERS[HOME_HANDLE_DOMAIN]`).
pub const LEGACY_HANDCASH_CERTIFIER_KEY: &str =
    "027bf8f661e41618907329e78a0460ffe4a9b3c59dbc9fda49ccb4e08317b7de55";

pub const HANDCASH_PINNED_ROOT_KEYS: &[&str] = &[
    HANDCASH_SERVICE_ROOT_KEY,
    LEGACY_HANDCASH_CERTIFIER_KEY,
];

/// BRC-3 protocol & key ID used when signing trust-root artifacts via HandCash BRC-100 `createSignature`.
pub const HANDCASH_TRUST_ROOT_PROTOCOL: (u8, &str) = (2, "handcash trust root");
pub const HANDCASH_TRUST_ROOT_KEY_ID: &str = "1";

pub const HANDCASH_BACKUP_SERVICE_ID: &str = "handcash-brc39-backup";

/// Known HandCash backup origins (workers.dev today + canonical domain).
pub const KNOWN_HANDCASH_BACKUP_ORIGINS: &[&str] = &[
    "https://brc-cloud.bcryderman.workers.dev",
    "https://brc-cloud.handcash.io",
];

const STORAGE_KEY: &str = "handcash.serviceDirectory.v1";
const DIRECTORY_PATH: &str = "/.well-known/handcash-service.json";
const MAX_DIRECTORY_BYTES: usize = 32 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryBackupServiceRecord {
    pub service_id: String,
    pub identity_key: String,
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fallback_urls: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RootKeyRotation {
    pub next_root_key: String,
    pub effective_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceDirectoryServices {
    pub history_backup: HistoryBackupServiceRecord,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredDirectory {
    directory: SignedServiceDirectory,
    fetched_at: i64,
}

pub fn is_compressed_secp256k1_hex(raw: &str) -> bool {
    let s = raw.trim();
    s.len() == 66
        && (s.starts_with("02") || s.starts_with("03"))
        && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Strict HTTPS-only service base URL validation.
pub fn normalize_https_service_base_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let parsed = reqwest::Url::parse(trimmed).ok()?;
    if parsed.scheme() != "https" {
        return None;
    }
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return None;
    }
    let _host = parsed.host_str().filter(|h| !h.is_empty())?;
    let origin = parsed.origin().ascii_serialization();
    if origin == "null" {
        return None;
    }
    let path = parsed.path().trim_end_matches('/');
    if path.is_empty() {
        Some(origin)
    } else {
        Some(format!("{origin}{path}"))
    }
}

/// Canonical serialized exact origin (`scheme://host[:port]`).
pub fn normalize_exact_origin(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.ends_with('/')
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let parsed = reqwest::Url::parse(trimmed).ok()?;
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || parsed.path() != "/"
    {
        return None;
    }
    match parsed.scheme() {
        "https" | "http" => {
            let serialized = parsed.origin().ascii_serialization();
            (serialized != "null").then(|| serialized.to_ascii_lowercase())
        }
        "chrome-extension" | "moz-extension" | "safari-web-extension" => {
            let host = parsed.host_str().filter(|h| !h.is_empty())?;
            Some(format!("{}://{}", parsed.scheme(), host.to_ascii_lowercase()))
        }
        _ => None,
    }
}

fn compact_64_to_der(sig: &[u8]) -> Vec<u8> {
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
    let mut der = Vec::with_capacity(72);
    der.push(0x30);
    der.push(body.len() as u8);
    der.extend_from_slice(&body);
    der
}

/// Verify a signature over UTF-8 `text` by `pub_hex`:
/// 1. Raw 64-byte compact ECDSA under `pub_hex`
/// 2. BRC-3 DER ECDSA under `KeyDeriver(anyone).derive_public_key((2, "handcash trust root"), "1", pub_hex, false)`
/// 3. Direct DER ECDSA under `pub_hex`
pub fn verify_trust_root_or_compact_sig(pub_hex: &str, text: &str, sig_hex: &str) -> bool {
    let Ok(pk) = decode_hex(pub_hex.trim()) else {
        return false;
    };
    let Ok(sig) = decode_hex(sig_hex.trim()) else {
        return false;
    };
    let digest = sha256(text.as_bytes());
    if sig.len() == 64 {
        let der = compact_64_to_der(&sig);
        if verify_ecdsa_der(&pk, &digest, &der).unwrap_or(false) {
            return true;
        }
    }
    // BRC-3 Vault Account root signature (`counterparty: anyone`).
    if let Ok(brc3_pk) = KeyDeriver::new(anyone_private_key()).derive_public_key(
        HANDCASH_TRUST_ROOT_PROTOCOL,
        HANDCASH_TRUST_ROOT_KEY_ID,
        Counterparty::PublicKeyHex(pub_hex.trim().to_ascii_lowercase()),
        false,
    ) {
        if verify_ecdsa_der(&brc3_pk, &digest, &sig).unwrap_or(false) {
            return true;
        }
    }
    verify_ecdsa_der(&pk, &digest, &sig).unwrap_or(false)
}

/// Canonical UTF-8 preimage matching `src/wallet/serviceDirectory.ts:serviceDirectoryPreimage`.
pub fn service_directory_preimage(doc: &SignedServiceDirectory) -> String {
    let hb = &doc.services.history_backup;
    let certifiers: Vec<String> = doc
        .app_certifiers
        .iter()
        .map(|k| k.to_ascii_lowercase())
        .collect();
    let rot = doc.key_rotation.as_ref().map(|r| {
        json!({
            "nextRootKey": r.next_root_key.to_ascii_lowercase(),
            "effectiveAt": r.effective_at,
        })
    });
    json!([
        "HandCash-service-directory-v1",
        doc.v,
        doc.seq,
        doc.updated_at,
        doc.expires_at.as_deref().unwrap_or(""),
        {
            "historyBackup": {
                "serviceId": hb.service_id,
                "identityKey": hb.identity_key.to_ascii_lowercase(),
                "baseUrl": hb.base_url,
                "fallbackUrls": hb.fallback_urls,
            }
        },
        certifiers,
        doc.revoked_app_cert_serials,
        rot,
        doc.signer.to_ascii_lowercase(),
    ])
    .to_string()
}

/// Parse an ISO-8601 / RFC-3339 UTC timestamp (`YYYY-MM-DDTHH:MM:SS[.fff]Z`) into epoch ms.
fn parse_rfc3339_ms(raw: &str) -> Option<i64> {
    let s = raw.trim();
    let body = s
        .strip_suffix('Z')
        .or_else(|| s.strip_suffix('z'))
        .or_else(|| s.strip_suffix("+00:00"))?;
    let (date, time_full) = body.split_once('T').or_else(|| body.split_once('t'))?;
    let mut d_parts = date.split('-');
    let year: i64 = d_parts.next()?.parse().ok()?;
    let month: u32 = d_parts.next()?.parse().ok()?;
    let day: u32 = d_parts.next()?.parse().ok()?;
    if d_parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let (hms, frac) = match time_full.split_once('.') {
        Some((a, b)) => (a, Some(b)),
        None => (time_full, None),
    };
    let mut t_parts = hms.split(':');
    let hour: u32 = t_parts.next()?.parse().ok()?;
    let min: u32 = t_parts.next()?.parse().ok()?;
    let sec: u32 = t_parts.next()?.parse().ok()?;
    if t_parts.next().is_some() || hour > 23 || min > 59 || sec > 59 {
        return None;
    }
    let millis: i64 = match frac {
        Some(f) if !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()) => {
            let mut padded = f.chars().take(3).collect::<String>();
            while padded.len() < 3 {
                padded.push('0');
            }
            padded.parse().ok()?
        }
        None => 0,
        _ => return None,
    };
    // Howard Hinnant civil-from-days inverse (days since 1970-01-01).
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let d = day as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe as i64 - 719_468;
    let secs = days * 86_400 + (hour as i64) * 3_600 + (min as i64) * 60 + (sec as i64);
    Some(secs * 1_000 + millis)
}

/// Sign a service directory document with a raw secp256k1 root key (tests / tooling).
pub fn sign_service_directory(
    root_key: &SecretKeyBytes,
    mut doc: SignedServiceDirectory,
) -> Result<SignedServiceDirectory, String> {
    doc.signer = root_key
        .public_key_hex()
        .map_err(|e| e.to_string())?
        .to_ascii_lowercase();
    doc.services.history_backup.identity_key =
        doc.services.history_backup.identity_key.to_ascii_lowercase();
    doc.services.history_backup.base_url = doc
        .services
        .history_backup
        .base_url
        .trim()
        .trim_end_matches('/')
        .to_string();
    let preimage = service_directory_preimage(&doc);
    let sig = sign_ecdsa_compact(root_key, preimage.as_bytes()).map_err(|e| e.to_string())?;
    doc.signature = encode_hex(&sig);
    Ok(doc)
}

pub fn verify_service_directory(
    raw: &Value,
    now: i64,
    trusted_roots: &[String],
    min_seq: Option<u64>,
) -> Result<SignedServiceDirectory, &'static str> {
    let mut doc: SignedServiceDirectory =
        serde_json::from_value(raw.clone()).map_err(|_| "malformed")?;
    if doc.v != 1 || doc.seq < 1 {
        return Err("malformed");
    }
    if parse_rfc3339_ms(&doc.updated_at).is_none() {
        return Err("malformed");
    }
    if let Some(ref exp) = doc.expires_at {
        let exp_ms = parse_rfc3339_ms(exp).ok_or("malformed")?;
        if now > 0 && exp_ms <= now {
            return Err("expired");
        }
    }
    if doc.services.history_backup.service_id.trim() != HANDCASH_BACKUP_SERVICE_ID {
        return Err("malformed");
    }
    if !is_compressed_secp256k1_hex(&doc.services.history_backup.identity_key)
        || !is_compressed_secp256k1_hex(&doc.signer)
    {
        return Err("malformed");
    }
    let base_url = normalize_https_service_base_url(&doc.services.history_backup.base_url)
        .ok_or("invalid-url")?;
    doc.services.history_backup.base_url = base_url.clone();
    doc.services.history_backup.identity_key =
        doc.services.history_backup.identity_key.trim().to_ascii_lowercase();
    doc.signer = doc.signer.trim().to_ascii_lowercase();
    doc.signature = doc.signature.trim().to_ascii_lowercase();

    let mut norm_fallbacks = Vec::new();
    if doc.services.history_backup.fallback_urls.len() > 8 {
        return Err("malformed");
    }
    for fb in &doc.services.history_backup.fallback_urls {
        let norm = normalize_https_service_base_url(fb).ok_or("invalid-url")?;
        if norm != base_url && !norm_fallbacks.contains(&norm) {
            norm_fallbacks.push(norm);
        }
    }
    doc.services.history_backup.fallback_urls = norm_fallbacks;

    if doc.app_certifiers.len() > 16 || doc.revoked_app_cert_serials.len() > 256 {
        return Err("malformed");
    }
    for k in &mut doc.app_certifiers {
        if !is_compressed_secp256k1_hex(k) {
            return Err("malformed");
        }
        *k = k.trim().to_ascii_lowercase();
    }
    if let Some(ref mut rot) = doc.key_rotation {
        if !is_compressed_secp256k1_hex(&rot.next_root_key)
            || parse_rfc3339_ms(&rot.effective_at).is_none()
        {
            return Err("malformed");
        }
        rot.next_root_key = rot.next_root_key.trim().to_ascii_lowercase();
    }
    if let Some(min) = min_seq {
        if doc.seq < min {
            return Err("rollback");
        }
    }
    let roots_lower: HashSet<String> = trusted_roots
        .iter()
        .map(|k| k.trim().to_ascii_lowercase())
        .collect();
    if !roots_lower.contains(&doc.signer) {
        return Err("untrusted-signer");
    }
    let preimage = service_directory_preimage(&doc);
    if !verify_trust_root_or_compact_sig(&doc.signer, &preimage, &doc.signature) {
        return Err("bad-signature");
    }
    Ok(doc)
}

fn pinned_roots() -> Vec<String> {
    HANDCASH_PINNED_ROOT_KEYS
        .iter()
        .map(|k| k.to_string())
        .collect()
}

pub fn active_trusted_roots(services: &AppServices, now: i64) -> Vec<String> {
    let mut keys = pinned_roots();
    if let Some(rot) = load_cached_service_directory(services).and_then(|c| c.key_rotation) {
        if parse_rfc3339_ms(&rot.effective_at).is_some_and(|t| t <= now)
            && !keys.contains(&rot.next_root_key)
        {
            keys.push(rot.next_root_key);
        }
    }
    keys
}

pub fn load_cached_service_directory(services: &AppServices) -> Option<SignedServiceDirectory> {
    let raw = services.durable.get(STORAGE_KEY)?;
    let stored: StoredDirectory = serde_json::from_str(&raw).ok()?;
    let val = serde_json::to_value(&stored.directory).ok()?;
    verify_service_directory(&val, 0, &pinned_roots(), None).ok()
}

pub fn apply_signed_service_directory(
    services: &AppServices,
    raw: &Value,
    now: i64,
    explicit_roots: Option<&[String]>,
) -> Result<SignedServiceDirectory, &'static str> {
    let existing = load_cached_service_directory(services);
    let roots = match explicit_roots {
        Some(r) => r.to_vec(),
        None => active_trusted_roots(services, now),
    };
    let verified = verify_service_directory(raw, now, &roots, existing.as_ref().map(|d| d.seq))?;
    let stored = StoredDirectory {
        directory: verified.clone(),
        fetched_at: now,
    };
    if let Ok(json_str) = serde_json::to_string(&stored) {
        let _ = services.durable.set(STORAGE_KEY, &json_str, false);
    }
    Ok(verified)
}

pub fn try_ingest_service_directory_header(
    services: &AppServices,
    header_val: &str,
) -> Option<SignedServiceDirectory> {
    let trimmed = header_val.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_DIRECTORY_BYTES * 2 {
        return None;
    }
    let text = if trimmed.starts_with('{') {
        trimmed.to_string()
    } else {
        let bytes = URL_SAFE_NO_PAD
            .decode(trimmed.as_bytes())
            .or_else(|_| BASE64.decode(trimmed.as_bytes()))
            .ok()?;
        String::from_utf8(bytes).ok()?
    };
    if text.len() > MAX_DIRECTORY_BYTES {
        return None;
    }
    let val: Value = serde_json::from_str(&text).ok()?;
    apply_signed_service_directory(services, &val, now_ms(), None).ok()
}

pub fn is_handcash_backup_service_url(services: &AppServices, url: &str) -> bool {
    let Some(norm) = normalize_https_service_base_url(url) else {
        return false;
    };
    if KNOWN_HANDCASH_BACKUP_ORIGINS.contains(&norm.as_str()) {
        return true;
    }
    if let Some(dir) = load_cached_service_directory(services) {
        if dir.services.history_backup.base_url == norm {
            return true;
        }
        if dir.services.history_backup.fallback_urls.contains(&norm) {
            return true;
        }
    }
    false
}

/// Resolve the effective backup base URL: if `configured` belongs to the HandCash
/// backup service (workers.dev or canonical), redirect to the latest root-signed
/// service directory endpoint; custom user hosts are returned verbatim.
pub fn resolve_history_backup_url(services: &AppServices, configured: &str) -> String {
    let trimmed = configured.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return String::new();
    }
    if is_handcash_backup_service_url(services, trimmed) {
        if let Some(dir) = load_cached_service_directory(services) {
            return dir.services.history_backup.base_url;
        }
    }
    trimmed.to_string()
}

pub fn get_trusted_handcash_app_certifiers(services: &AppServices, now: i64) -> Vec<String> {
    let mut keys = active_trusted_roots(services, now);
    if let Some(dir) = load_cached_service_directory(services) {
        for k in dir.app_certifiers {
            if !keys.contains(&k) {
                keys.push(k);
            }
        }
    }
    keys
}

pub fn is_revoked_app_cert_serial(services: &AppServices, serial: &str) -> bool {
    load_cached_service_directory(services)
        .map(|d| d.revoked_app_cert_serials.iter().any(|s| s == serial.trim()))
        .unwrap_or(false)
}

pub async fn refresh_handcash_service_directory(
    services: &AppServices,
) -> Option<SignedServiceDirectory> {
    if services.is_network_disabled() {
        return load_cached_service_directory(services);
    }
    let mut origins: Vec<String> = Vec::new();
    if let Some(dir) = load_cached_service_directory(services) {
        origins.push(dir.services.history_backup.base_url);
        origins.extend(dir.services.history_backup.fallback_urls);
    }
    for known in KNOWN_HANDCASH_BACKUP_ORIGINS {
        let s = (*known).to_string();
        if !origins.contains(&s) {
            origins.push(s);
        }
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(6))
        .build()
        .ok()?;
    for origin in origins {
        let url = format!("{origin}{DIRECTORY_PATH}");
        let Ok(resp) = client.get(&url).header("Accept", "application/json").send().await else {
            continue;
        };
        if !resp.status().is_success() {
            continue;
        }
        let Ok(text) = resp.text().await else {
            continue;
        };
        if text.len() > MAX_DIRECTORY_BYTES {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        if let Ok(dir) = apply_signed_service_directory(services, &val, now_ms(), None) {
            return Some(dir);
        }
    }
    load_cached_service_directory(services)
}

#[cfg(test)]
mod tests {
    use super::*;
    use handcash_primitives::keys::sign_ecdsa_der;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn sample_dir(signer_hex: &str, seq: u64, base_url: &str) -> SignedServiceDirectory {
        SignedServiceDirectory {
            v: 1,
            seq,
            updated_at: "2026-12-12T00:00:00Z".into(),
            expires_at: Some("2027-12-12T00:00:00Z".into()),
            services: ServiceDirectoryServices {
                history_backup: HistoryBackupServiceRecord {
                    service_id: HANDCASH_BACKUP_SERVICE_ID.into(),
                    identity_key: signer_hex.to_string(),
                    base_url: base_url.into(),
                    fallback_urls: vec!["https://brc-cloud.bcryderman.workers.dev".into()],
                },
            },
            app_certifiers: vec![],
            revoked_app_cert_serials: vec![],
            key_rotation: None,
            signer: signer_hex.to_string(),
            signature: String::new(),
        }
    }

    #[test]
    fn verifies_compact_and_brc3_vault_root_signatures_and_blocks_rollback() {
        let root_sk = SecretKeyBytes::random();
        let root_pk = root_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let doc1 = sign_service_directory(
            &root_sk,
            sample_dir(&root_pk, 1, "https://backup-v2.handcash.io"),
        )
        .unwrap();
        let val1 = serde_json::to_value(&doc1).unwrap();
        let now = parse_rfc3339_ms("2026-12-12T12:00:00Z").unwrap();

        let ok = verify_service_directory(&val1, now, std::slice::from_ref(&root_pk), None).unwrap();
        assert_eq!(ok.services.history_backup.base_url, "https://backup-v2.handcash.io");

        assert_eq!(
            verify_service_directory(&val1, now, std::slice::from_ref(&root_pk), Some(2)),
            Err("rollback")
        );

        let bad_url = sign_service_directory(
            &root_sk,
            sample_dir(&root_pk, 2, "http://insecure.example"),
        )
        .unwrap();
        assert_eq!(
            verify_service_directory(&serde_json::to_value(&bad_url).unwrap(), now, std::slice::from_ref(&root_pk), None),
            Err("invalid-url")
        );

        let mut doc_brc3 = sample_dir(&root_pk, 3, "https://backup-v3.handcash.io");
        let preimage = service_directory_preimage(&doc_brc3);
        let derived_sk = KeyDeriver::new(root_sk.clone())
            .derive_private_key(HANDCASH_TRUST_ROOT_PROTOCOL, HANDCASH_TRUST_ROOT_KEY_ID, Counterparty::Anyone)
            .unwrap();
        let der = sign_ecdsa_der(&derived_sk, &sha256(preimage.as_bytes())).unwrap();
        doc_brc3.signature = encode_hex(&der);
        let ok_brc3 = verify_service_directory(
            &serde_json::to_value(&doc_brc3).unwrap(),
            now,
            std::slice::from_ref(&root_pk),
            Some(2),
        )
        .unwrap();
        assert_eq!(ok_brc3.services.history_backup.base_url, "https://backup-v3.handcash.io");

        let rogue = SecretKeyBytes::random();
        let rogue_pk = rogue.public_key_hex().unwrap().to_ascii_lowercase();
        let bad_doc = sign_service_directory(&rogue, sample_dir(&rogue_pk, 4, "https://evil.example")).unwrap();
        assert_eq!(
            verify_service_directory(&serde_json::to_value(&bad_doc).unwrap(), now, std::slice::from_ref(&root_pk), None),
            Err("untrusted-signer")
        );
    }

    #[test]
    fn preserves_custom_hosts_and_redirects_managed_workers_dev_origin() {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-svc-dir-{nanos}"));
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        assert_eq!(
            resolve_history_backup_url(&svc, "https://my-custom.example"),
            "https://my-custom.example"
        );
        assert_eq!(
            resolve_history_backup_url(&svc, "https://brc-cloud.bcryderman.workers.dev"),
            "https://brc-cloud.bcryderman.workers.dev"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
