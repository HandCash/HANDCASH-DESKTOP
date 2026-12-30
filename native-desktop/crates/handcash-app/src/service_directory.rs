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
    anyone_private_key, sign_ecdsa_compact, sign_ecdsa_der, verify_ecdsa_der, Counterparty,
    KeyDeriver, SecretKeyBytes,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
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
pub const HANDCASH_MESSAGEBOX_SERVICE_ID: &str = "handcash-messagebox";

/// Canonical HandCash official BRC-33 messagebox endpoint via `https://handcash.io/services`.
pub const DEFAULT_HANDCASH_MESSAGEBOX_URL: &str = "https://handcash.io/services/v1/messagebox";

/// BRC-211 service ids for HandCash-hosted Toolbox wallet storage (main / test).
pub const HANDCASH_WALLET_STORAGE_SERVICE_ID_MAIN: &str = "handcash-wallet-storage";
pub const HANDCASH_WALLET_STORAGE_SERVICE_ID_TEST: &str = "handcash-wallet-storage-test";

/// Legacy standalone Cloudflare HandCash wallet-storage identity public keys
/// (retained as transition/migration fallbacks for pre-rotation workers and
/// existing dev-key wallets that pinned these keys before BRC-52 delegation
/// under [`HANDCASH_SERVICE_ROOT_KEY`]).
pub const HANDCASH_WALLET_STORAGE_IDENTITY_KEY_MAIN: &str =
    "0219f4d6dd298ff417997787de5ab7704630c4f6c3d4421d77647f8b2e3b7086bf";
pub const HANDCASH_WALLET_STORAGE_IDENTITY_KEY_TEST: &str =
    "0268c52d48e5ba57fa21b2369d79cda201646e4a8ea01d64bfa9821f61fff7f9dc";

/// Bootstrap transport hints for first-party HandCash wallet-storage identities.
/// Never a trust anchor: connections pin the target identity key (or verify a
/// BRC-52 `serverCertificate` signed by [`HANDCASH_SERVICE_ROOT_KEY`]) on
/// BRC-103/104 and `makeAvailable().storageIdentityKey`, and signed BRC-211
/// manifests or pluggable providers take precedence.
pub const BOOTSTRAP_WALLET_STORAGE_URL_MAIN: &str =
    "https://handcash.io/services/v1/wallet-storage";
pub const BOOTSTRAP_WALLET_STORAGE_URL_TEST: &str =
    "https://handcash-wallet-storage-test.bcryderman.workers.dev";

/// True when `identity_key` is one of HandCash's legacy standalone
/// wallet-storage worker keys (pre-BRC-52 delegation).
pub fn is_legacy_handcash_wallet_storage_identity_key(identity_key: &str) -> bool {
    let trimmed = identity_key.trim();
    trimmed.eq_ignore_ascii_case(HANDCASH_WALLET_STORAGE_IDENTITY_KEY_MAIN)
        || trimmed.eq_ignore_ascii_case(HANDCASH_WALLET_STORAGE_IDENTITY_KEY_TEST)
}

/// True when `identity_key` is HandCash's root authority or a legacy
/// standalone HandCash wallet-storage worker identity key.
pub fn is_handcash_wallet_storage_identity_key(identity_key: &str) -> bool {
    identity_key.trim().eq_ignore_ascii_case(HANDCASH_SERVICE_ROOT_KEY)
        || is_legacy_handcash_wallet_storage_identity_key(identity_key)
}

/// Default HandCash wallet-storage trust anchor: the pinned HandCash root
/// authority (`HANDCASH_SERVICE_ROOT_KEY`), which delegates to the active
/// worker dev key via a BRC-52 `serverCertificate` (with safe transition
/// fallback to the legacy standalone worker key).
pub fn default_handcash_wallet_storage_identity_key(_chain: &str) -> &'static str {
    HANDCASH_SERVICE_ROOT_KEY
}

pub fn wallet_storage_service_id_for_chain(chain: &str) -> &'static str {
    if chain == "main" {
        HANDCASH_WALLET_STORAGE_SERVICE_ID_MAIN
    } else {
        HANDCASH_WALLET_STORAGE_SERVICE_ID_TEST
    }
}

pub fn bootstrap_wallet_storage_endpoints_by_identity_for_chain(
    identity_key: &str,
    chain: Option<&str>,
) -> &'static [&'static str] {
    let lower = identity_key.trim();
    if lower.eq_ignore_ascii_case(HANDCASH_SERVICE_ROOT_KEY) {
        if matches!(chain, Some(c) if c.eq_ignore_ascii_case("test")) {
            &[BOOTSTRAP_WALLET_STORAGE_URL_TEST]
        } else {
            &[BOOTSTRAP_WALLET_STORAGE_URL_MAIN]
        }
    } else if lower.eq_ignore_ascii_case(HANDCASH_WALLET_STORAGE_IDENTITY_KEY_MAIN) {
        &[BOOTSTRAP_WALLET_STORAGE_URL_MAIN]
    } else if lower.eq_ignore_ascii_case(HANDCASH_WALLET_STORAGE_IDENTITY_KEY_TEST) {
        &[BOOTSTRAP_WALLET_STORAGE_URL_TEST]
    } else {
        &[]
    }
}

pub fn bootstrap_wallet_storage_endpoints_by_identity(identity_key: &str) -> &'static [&'static str] {
    bootstrap_wallet_storage_endpoints_by_identity_for_chain(identity_key, None)
}

/// Map a previously persisted HandCash wallet-storage URL (including legacy
/// `workers.dev` or nonexistent `wallet-storage.handcash.io` entries) to its
/// canonical identity public key.
pub fn known_wallet_storage_identity_key_for_url(url: &str) -> Option<&'static str> {
    let norm = normalize_https_service_base_url(url)?;
    match norm.to_ascii_lowercase().as_str() {
        BOOTSTRAP_WALLET_STORAGE_URL_MAIN
        | "https://handcash-wallet-storage.bcryderman.workers.dev"
        | "https://wallet-storage.handcash.io" => Some(HANDCASH_SERVICE_ROOT_KEY),
        BOOTSTRAP_WALLET_STORAGE_URL_TEST
        | "https://wallet-storage-test.handcash.io" => Some(HANDCASH_WALLET_STORAGE_IDENTITY_KEY_TEST),
        _ => None,
    }
}

/// Known HandCash backup origins (canonical `handcash.io/services` proxy, legacy workers.dev, and staged domain).
pub const KNOWN_HANDCASH_BACKUP_ORIGINS: &[&str] = &[
    handcash_primitives::HANDCASH_SERVICES_PROXY_URL,
    crate::health::PUBLIC_BRC_CLOUD_ORIGIN,
    "https://brc-cloud.handcash.io",
];

/// Default customizable services overlay URL (maps HandCash identity keys to service endpoints).
pub const DEFAULT_SERVICES_OVERLAY_URL: &str = handcash_primitives::HANDCASH_SERVICES_PROXY_URL;

const STORAGE_KEY: &str = "handcash.serviceDirectory.v1";
const REACHABILITY_STORAGE_KEY: &str = "handcash.reachabilityManifests.v1";
const SERVICES_OVERLAY_URL_STORAGE_KEY: &str = "handcash.servicesOverlayUrl.v1";
const SERVICES_OVERLAY_CACHE_STORAGE_KEY: &str = "handcash.servicesOverlayCache.v1";
const WALLET_STORAGE_PROVIDER_OVERRIDE_KEY: &str = "handcash.services.walletStorage.v1";
const MESSAGEBOX_PROVIDER_OVERRIDE_KEY: &str = "handcash.services.messageboxUrl.v1";
const DIRECTORY_PATH: &str = "/.well-known/handcash-service.json";
const REACHABILITY_DOMAIN: &str = "bsv-reachability-v1";
const REACHABILITY_READER_VERSION: i64 = 1;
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
    {
        return None;
    }
    match parsed.scheme() {
        "https" | "http" if parsed.path() == "/" => {
            let serialized = parsed.origin().ascii_serialization();
            (serialized != "null").then(|| serialized.to_ascii_lowercase())
        }
        "chrome-extension" | "moz-extension" | "safari-web-extension"
            if parsed.path().is_empty() && parsed.port().is_none() =>
        {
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
/// backup service (proxy, legacy workers.dev, or canonical), redirect to the latest
/// root-signed service directory endpoint and normalize legacy `brc-cloud.*.workers.dev`
/// URLs to `https://handcash.io/services`. Custom user hosts are returned verbatim.
pub fn resolve_history_backup_url(services: &AppServices, configured: &str) -> String {
    let trimmed = configured.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return String::new();
    }
    if is_handcash_backup_service_url(services, trimmed) {
        if let Some(dir) = load_cached_service_directory(services) {
            let dir_url = dir.services.history_backup.base_url.trim().trim_end_matches('/');
            if dir_url.eq_ignore_ascii_case(crate::health::PUBLIC_BRC_CLOUD_ORIGIN) {
                return handcash_primitives::HANDCASH_SERVICES_PROXY_URL.to_string();
            }
            return dir_url.to_string();
        }
        if trimmed.eq_ignore_ascii_case(crate::health::PUBLIC_BRC_CLOUD_ORIGIN) {
            return handcash_primitives::HANDCASH_SERVICES_PROXY_URL.to_string();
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

// ── BRC-211 Signed Reachability Manifests ────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReachabilityEndpoint {
    pub kind: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReachabilityManifestPayload {
    pub v: i64,
    pub service: String,
    pub seq: i64,
    pub updated_at: i64,
    pub endpoints: Vec<ReachabilityEndpoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_reader: Option<i64>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredReachabilityEntry {
    token: String,
    service: String,
    identity_key: String,
    seq: i64,
    updated_at: i64,
}

const JS_MAX_SAFE_INT: i64 = (1i64 << 53) - 1;

fn reachability_kind_rank(kind: &str) -> u8 {
    match kind {
        "bsv" => 0,
        "onion" => 1,
        "https" => 2,
        "ip" => 3,
        "ipfs" => 4,
        "nostr" => 5,
        _ => 99,
    }
}

/// BRC-211 §5 canonical JSON: recursively sorted object keys (UTF-16 code unit order),
/// no whitespace, raw UTF-8 non-ASCII, and safe-integer-only numbers.
pub fn canonicalize_reachability_json(value: &Value) -> Result<String, &'static str> {
    match value {
        Value::Null => Ok("null".to_string()),
        Value::Bool(b) => Ok(if *b { "true" } else { "false" }.to_string()),
        Value::Number(n) => {
            let i = n.as_i64().ok_or("malformed manifest")?;
            if !(-JS_MAX_SAFE_INT..=JS_MAX_SAFE_INT).contains(&i) {
                return Err("malformed manifest");
            }
            Ok(i.to_string())
        }
        Value::String(s) => serde_json::to_string(s).map_err(|_| "malformed manifest"),
        Value::Array(items) => {
            let mut out = String::from("[");
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                out.push_str(&canonicalize_reachability_json(item)?);
            }
            out.push(']');
            Ok(out)
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
            let mut out = String::from("{");
            for (idx, k) in keys.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                let k_json = serde_json::to_string(k).map_err(|_| "malformed manifest")?;
                out.push_str(&k_json);
                out.push(':');
                out.push_str(&canonicalize_reachability_json(&map[*k])?);
            }
            out.push('}');
            Ok(out)
        }
    }
}

/// BRC-211 §6 signed message bytes: `bsv-reachability-v1 || 0x00 || canonical(P)`.
pub fn reachability_signed_bytes(value: &Value) -> Result<Vec<u8>, &'static str> {
    let canonical = canonicalize_reachability_json(value)?;
    let mut out = Vec::with_capacity(REACHABILITY_DOMAIN.len() + 1 + canonical.len());
    out.extend_from_slice(REACHABILITY_DOMAIN.as_bytes());
    out.push(0x00);
    out.extend_from_slice(canonical.as_bytes());
    Ok(out)
}

/// Sign a BRC-211 reachability manifest payload into `BASE64URL_NOPAD(wire_json).DER_SIG_HEX`.
pub fn sign_reachability_manifest(
    issuer_key: &SecretKeyBytes,
    payload: &ReachabilityManifestPayload,
) -> Result<String, String> {
    let val = serde_json::to_value(payload).map_err(|e| e.to_string())?;
    let signed = reachability_signed_bytes(&val).map_err(|e| e.to_string())?;
    let digest = sha256(&signed);
    let der = sign_ecdsa_der(issuer_key, &digest).map_err(|e| e.to_string())?;
    let wire = serde_json::to_vec(payload).map_err(|e| e.to_string())?;
    Ok(format!("{}.{}", URL_SAFE_NO_PAD.encode(&wire), encode_hex(&der)))
}

/// BRC-211 §7 verification against one or more pinned issuer public keys.
pub fn verify_reachability_manifest(
    token: &str,
    issuer_keys: &[String],
    expected_service: Option<&str>,
    min_seq: Option<i64>,
) -> Result<(ReachabilityManifestPayload, String), &'static str> {
    let dot = token.rfind('.').ok_or("malformed manifest")?;
    if dot == 0 || dot + 1 >= token.len() {
        return Err("malformed manifest");
    }
    let payload_b64 = &token[..dot];
    let sig_hex = &token[dot + 1..];
    if sig_hex.is_empty() || sig_hex.len() % 2 != 0 || !sig_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("malformed manifest");
    }
    if payload_b64.is_empty()
        || !payload_b64
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("malformed manifest");
    }
    let payload_bytes = URL_SAFE_NO_PAD
        .decode(payload_b64.as_bytes())
        .map_err(|_| "malformed manifest")?;
    if payload_bytes.len() > MAX_DIRECTORY_BYTES {
        return Err("malformed manifest");
    }
    let raw_val: Value = serde_json::from_slice(&payload_bytes).map_err(|_| "malformed manifest")?;
    if !raw_val.is_object() {
        return Err("malformed manifest");
    }
    let signed = reachability_signed_bytes(&raw_val)?;
    let digest = sha256(&signed);
    let sig_der = decode_hex(sig_hex).map_err(|_| "manifest signature does not verify")?;

    let mut matched_signer: Option<String> = None;
    for raw_key in issuer_keys {
        let key_lower = raw_key.trim().to_ascii_lowercase();
        if !is_compressed_secp256k1_hex(&key_lower) {
            continue;
        }
        let Ok(pk) = decode_hex(&key_lower) else {
            continue;
        };
        if verify_ecdsa_der(&pk, &digest, &sig_der).unwrap_or(false) {
            matched_signer = Some(key_lower);
            break;
        }
    }
    let signer = matched_signer.ok_or("manifest signature does not verify")?;

    let v = raw_val
        .get("v")
        .and_then(Value::as_i64)
        .ok_or("unsupported manifest version")?;
    if v < 1 {
        return Err("unsupported manifest version");
    }
    if let Some(min_reader_val) = raw_val.get("min_reader").filter(|v| !v.is_null()) {
        let min_reader = min_reader_val.as_i64().ok_or("newer reader required")?;
        if min_reader > REACHABILITY_READER_VERSION {
            return Err("newer reader required");
        }
    }
    let service = raw_val
        .get("service")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or("malformed manifest")?;
    if raw_val.get("endpoints").and_then(Value::as_array).is_none() {
        return Err("malformed manifest");
    }
    if let Some(exp) = expected_service {
        if service != exp {
            return Err("manifest is for a different service");
        }
    }
    let seq = raw_val
        .get("seq")
        .and_then(Value::as_i64)
        .ok_or("malformed manifest")?;
    if let Some(min) = min_seq {
        if seq < min {
            return Err("manifest is older than the last-seen (rollback rejected)");
        }
    }
    let manifest: ReachabilityManifestPayload =
        serde_json::from_value(raw_val).map_err(|_| "malformed manifest")?;
    Ok((manifest, signer))
}

/// BRC-211 §8 highest-valid-seq selection across candidate tokens.
pub fn select_current_reachability_manifest(
    tokens: &[String],
    issuer_keys: &[String],
    expected_service: &str,
    min_seq: Option<i64>,
) -> Option<(ReachabilityManifestPayload, String, String)> {
    let mut best: Option<(ReachabilityManifestPayload, String, String)> = None;
    for token in tokens {
        let Ok((manifest, signer)) =
            verify_reachability_manifest(token, issuer_keys, Some(expected_service), min_seq)
        else {
            continue;
        };
        if best.as_ref().is_none_or(|b| manifest.seq > b.0.seq) {
            best = Some((manifest, token.clone(), signer));
        }
    }
    best
}

fn normalize_reachability_https_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    normalize_https_service_base_url(&candidate)
}

/// BRC-211 §10 endpoint ordering: filter allowed kinds, sort by `(priority, kind rank, url)`.
pub fn order_reachability_endpoints(
    manifest: &ReachabilityManifestPayload,
    allowed_kinds: Option<&[&str]>,
) -> Vec<ReachabilityEndpoint> {
    let mut out: Vec<ReachabilityEndpoint> = manifest
        .endpoints
        .iter()
        .filter(|ep| !ep.kind.is_empty() && !ep.url.trim().is_empty())
        .filter(|ep| allowed_kinds.is_none_or(|allowed| allowed.contains(&ep.kind.as_str())))
        .cloned()
        .collect();
    out.sort_by(|a, b| {
        let pa = a.priority.unwrap_or(100);
        let pb = b.priority.unwrap_or(100);
        pa.cmp(&pb)
            .then_with(|| reachability_kind_rank(&a.kind).cmp(&reachability_kind_rank(&b.kind)))
            .then_with(|| a.url.cmp(&b.url))
    });
    out
}

fn reachability_slot(identity_key: &str, service: &str) -> String {
    format!("{}:{}", identity_key.trim().to_ascii_lowercase(), service.trim())
}

fn read_reachability_store(services: &AppServices) -> BTreeMap<String, StoredReachabilityEntry> {
    services
        .durable
        .get(REACHABILITY_STORAGE_KEY)
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn trusted_signers_for_service_identity(
    services: &AppServices,
    identity_key: &str,
    now: i64,
) -> Vec<String> {
    let lower = identity_key.trim().to_ascii_lowercase();
    let mut keys = Vec::new();
    if is_compressed_secp256k1_hex(&lower) {
        keys.push(lower.clone());
    }
    let backup_id = load_cached_service_directory(services)
        .map(|d| d.services.history_backup.identity_key)
        .unwrap_or_else(|| HANDCASH_SERVICE_ROOT_KEY.to_string());
    let is_first_party = !bootstrap_wallet_storage_endpoints_by_identity(&lower).is_empty()
        || lower.eq_ignore_ascii_case(HANDCASH_SERVICE_ROOT_KEY)
        || lower.eq_ignore_ascii_case(&backup_id);
    if is_first_party {
        for root in active_trusted_roots(services, now) {
            if !keys.contains(&root) {
                keys.push(root);
            }
        }
    }
    keys
}

/// Verify and persist a BRC-211 reachability manifest for `(identity_key, expected_service)`.
/// Enforces a monotonic `seq` floor per slot so older manifests cannot roll back endpoints.
pub fn apply_reachability_manifest(
    services: &AppServices,
    token: &str,
    identity_key: &str,
    expected_service: &str,
    trusted_keys: Option<&[String]>,
    now: i64,
) -> Result<(ReachabilityManifestPayload, String), &'static str> {
    let mut store = read_reachability_store(services);
    let slot = reachability_slot(identity_key, expected_service);
    let min_seq = store.get(&slot).map(|e| e.seq);
    let signers = match trusted_keys {
        Some(k) if !k.is_empty() => k.to_vec(),
        _ => trusted_signers_for_service_identity(services, identity_key, now),
    };
    let (manifest, signer) =
        verify_reachability_manifest(token, &signers, Some(expected_service), min_seq)?;
    store.insert(
        slot,
        StoredReachabilityEntry {
            token: token.to_string(),
            service: expected_service.to_string(),
            identity_key: identity_key.trim().to_ascii_lowercase(),
            seq: manifest.seq,
            updated_at: now,
        },
    );
    if let Ok(json_str) = serde_json::to_string(&store) {
        let _ = services.durable.set(REACHABILITY_STORAGE_KEY, &json_str, false);
    }
    Ok((manifest, signer))
}

/// Return the verified cached BRC-211 manifest for `(identity_key, expected_service)`, re-verifying on load.
pub fn get_cached_reachability_manifest(
    services: &AppServices,
    identity_key: &str,
    expected_service: &str,
    trusted_keys: Option<&[String]>,
) -> Option<ReachabilityManifestPayload> {
    let store = read_reachability_store(services);
    let entry = store.get(&reachability_slot(identity_key, expected_service))?;
    let signers = match trusted_keys {
        Some(k) if !k.is_empty() => k.to_vec(),
        _ => trusted_signers_for_service_identity(services, identity_key, now_ms()),
    };
    verify_reachability_manifest(&entry.token, &signers, Some(expected_service), None)
        .ok()
        .map(|(m, _)| m)
}

// ── Modular Identity -> Endpoint Resolver ────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceEndpointQuery {
    pub identity_key: String,
    pub service_type: String,
    pub chain: Option<String>,
    pub fallback_url: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceEndpointSource {
    ReachabilityManifest,
    ServiceDirectory,
    Provider,
    Bootstrap,
    LegacyUrl,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedServiceEndpoint {
    pub identity_key: Option<String>,
    pub url: String,
    pub candidates: Vec<String>,
    pub source: ServiceEndpointSource,
}

/// Pluggable resolver provider hook (e.g. future BRC-88/BRC-24 SLAP overlay or
/// BRC-180 `/manifest.json` lookup) registered without changing callers.
pub trait ServiceEndpointProvider: Send + Sync {
    fn name(&self) -> &str;
    fn resolve(&self, query: &ServiceEndpointQuery) -> Option<Vec<String>>;
}

fn dedupe_https<'a, I>(urls: I, allow_bare_locator: bool) -> Vec<String>
where
    I: IntoIterator<Item = &'a str>,
{
    let mut out = Vec::new();
    for raw in urls {
        let norm = if allow_bare_locator {
            normalize_reachability_https_url(raw)
        } else {
            normalize_https_service_base_url(raw)
        };
        if let Some(u) = norm {
            if !out.contains(&u) {
                out.push(u);
            }
        }
    }
    out
}

fn dedupe_https_or_loopback<'a, I>(urls: I) -> Vec<String>
where
    I: IntoIterator<Item = &'a str>,
{
    let mut out = Vec::new();
    for raw in urls {
        let trimmed = raw.trim();
        let norm = normalize_https_service_base_url(trimmed).or_else(|| {
            let parsed = handcash_shell::bridge_protocol::parse_strict_https_or_loopback_url(trimmed)?;
            if !parsed.username().is_empty()
                || parsed.password().is_some()
                || parsed.query().is_some()
                || parsed.fragment().is_some()
            {
                return None;
            }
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
        });
        if let Some(u) = norm {
            if !out.contains(&u) {
                out.push(u);
            }
        }
    }
    out
}

/// Resolve HTTPS endpoint(s) for a service identity key through the modular chain:
/// 1. Verified BRC-211 reachability manifest (signed by service key or pinned trust root).
/// 2. Verified HandCash signed service directory (v1 `historyBackup` compatibility).
/// 3. Optional pluggable providers (e.g. future BRC-88/24 SLAP overlay).
/// 4. First-party bootstrap transport hint (still BRC-103/104 identity-pinned on connect).
/// 5. Caller-supplied `fallback_url` (legacy/custom URL).
pub fn resolve_service_endpoint_with_providers(
    services: &AppServices,
    query: &ServiceEndpointQuery,
    providers: &[&dyn ServiceEndpointProvider],
) -> ResolvedServiceEndpoint {
    let identity_key = query.identity_key.trim().to_ascii_lowercase();
    if !is_compressed_secp256k1_hex(&identity_key) {
        let legacy = dedupe_https(query.fallback_url.as_deref(), false);
        return ResolvedServiceEndpoint {
            identity_key: None,
            url: legacy.first().cloned().unwrap_or_default(),
            candidates: legacy,
            source: ServiceEndpointSource::LegacyUrl,
        };
    }

    if let Some(manifest) =
        get_cached_reachability_manifest(services, &identity_key, &query.service_type, None)
    {
        let ordered = order_reachability_endpoints(&manifest, Some(&["https"]));
        let candidates = dedupe_https(ordered.iter().map(|e| e.url.as_str()), true);
        if !candidates.is_empty() {
            return ResolvedServiceEndpoint {
                identity_key: Some(identity_key),
                url: candidates[0].clone(),
                candidates,
                source: ServiceEndpointSource::ReachabilityManifest,
            };
        }
    }

    if query.service_type == HANDCASH_BACKUP_SERVICE_ID {
        if let Some(dir) = load_cached_service_directory(services) {
            if dir.services.history_backup.identity_key.eq_ignore_ascii_case(&identity_key) {
                let mut raw_urls = vec![dir.services.history_backup.base_url.as_str()];
                raw_urls.extend(dir.services.history_backup.fallback_urls.iter().map(String::as_str));
                let candidates = dedupe_https(raw_urls, false);
                if !candidates.is_empty() {
                    return ResolvedServiceEndpoint {
                        identity_key: Some(identity_key),
                        url: candidates[0].clone(),
                        candidates,
                        source: ServiceEndpointSource::ServiceDirectory,
                    };
                }
            }
        }
    }

    let norm_query = ServiceEndpointQuery {
        identity_key: identity_key.clone(),
        service_type: query.service_type.clone(),
        chain: query.chain.clone(),
        fallback_url: query.fallback_url.clone(),
    };
    for provider in providers {
        if let Some(found) = provider.resolve(&norm_query) {
            let candidates = dedupe_https(found.iter().map(String::as_str), false);
            if !candidates.is_empty() {
                return ResolvedServiceEndpoint {
                    identity_key: Some(identity_key),
                    url: candidates[0].clone(),
                    candidates,
                    source: ServiceEndpointSource::Provider,
                };
            }
        }
    }

    if query.service_type == HANDCASH_WALLET_STORAGE_SERVICE_ID_MAIN
        || query.service_type == HANDCASH_WALLET_STORAGE_SERVICE_ID_TEST
    {
        let bootstrap = dedupe_https(
            bootstrap_wallet_storage_endpoints_by_identity_for_chain(
                &identity_key,
                query.chain.as_deref(),
            )
            .iter()
            .copied(),
            false,
        );
        if !bootstrap.is_empty() {
            return ResolvedServiceEndpoint {
                identity_key: Some(identity_key),
                url: bootstrap[0].clone(),
                candidates: bootstrap,
                source: ServiceEndpointSource::Bootstrap,
            };
        }
    }

    let fallback = dedupe_https_or_loopback(query.fallback_url.as_deref());
    ResolvedServiceEndpoint {
        identity_key: Some(identity_key),
        url: fallback.first().cloned().unwrap_or_default(),
        candidates: fallback,
        source: ServiceEndpointSource::LegacyUrl,
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ServicesOverlayCache {
    overlay_url: String,
    fetched_at: i64,
    endpoints: BTreeMap<String, Vec<String>>,
}

/// Build the canonical cache key for an `(identity_key, service_type)` pair
/// in [`store_services_overlay_entries`].
pub fn overlay_cache_key(identity_key: &str, service_type: &str) -> String {
    format!(
        "{}:{}",
        identity_key.trim().to_ascii_lowercase(),
        service_type.trim()
    )
}

/// Return the currently configured HTTPS services overlay URL, defaulting to
/// [`DEFAULT_SERVICES_OVERLAY_URL`] (`https://handcash.io/services`).
pub fn configured_services_overlay_url(services: &AppServices) -> String {
    services
        .durable
        .get(SERVICES_OVERLAY_URL_STORAGE_KEY)
        .and_then(|raw| normalize_https_service_base_url(&raw))
        .unwrap_or_else(|| DEFAULT_SERVICES_OVERLAY_URL.to_string())
}

/// Persist a custom HTTPS services overlay URL, or clear it (`None` / empty / HandCash root ID)
/// to revert to [`DEFAULT_SERVICES_OVERLAY_URL`].
pub fn set_services_overlay_url(
    services: &AppServices,
    raw_url: Option<&str>,
) -> Result<String, &'static str> {
    let trimmed = raw_url.map(str::trim).unwrap_or("");
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(HANDCASH_SERVICE_ROOT_KEY) {
        let _ = services.durable.remove(SERVICES_OVERLAY_URL_STORAGE_KEY);
        return Ok(DEFAULT_SERVICES_OVERLAY_URL.to_string());
    }
    let norm = normalize_https_service_base_url(trimmed).ok_or("invalid-url")?;
    if norm.eq_ignore_ascii_case(DEFAULT_SERVICES_OVERLAY_URL) {
        let _ = services.durable.remove(SERVICES_OVERLAY_URL_STORAGE_KEY);
        return Ok(DEFAULT_SERVICES_OVERLAY_URL.to_string());
    }
    let _ = services.durable.set(SERVICES_OVERLAY_URL_STORAGE_KEY, &norm, false);
    Ok(norm)
}

pub fn is_compressed_pubkey_hex(raw: &str) -> bool {
    let s = raw.trim();
    s.len() == 66
        && (s.starts_with("02") || s.starts_with("03"))
        && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// True when `url` points to a known HandCash BRC-CLOUD / services origin
/// (with or without the `/v1/messagebox` suffix).
pub fn is_known_handcash_messagebox_url(url: &str) -> bool {
    let Some(norm) = normalize_https_service_base_url(url) else {
        return false;
    };
    let stripped = norm
        .trim_end_matches('/')
        .strip_suffix("/v1/messagebox")
        .unwrap_or(norm.trim_end_matches('/'));
    KNOWN_HANDCASH_BACKUP_ORIGINS
        .iter()
        .any(|origin| stripped.eq_ignore_ascii_case(origin.trim_end_matches('/')))
}

/// Return the configured wallet-storage provider override (custom identity key or HTTPS URL),
/// or `None` when using the default HandCash official wallet storage identity & endpoint.
pub fn configured_wallet_storage_override(services: &AppServices) -> Option<String> {
    let raw = services.durable.get(WALLET_STORAGE_PROVIDER_OVERRIDE_KEY)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if is_compressed_pubkey_hex(trimmed) {
        let lower = trimmed.to_ascii_lowercase();
        if is_handcash_wallet_storage_identity_key(&lower) {
            return None;
        }
        return Some(lower);
    }
    let norm = normalize_https_service_base_url(trimmed)?;
    if known_wallet_storage_identity_key_for_url(&norm).is_some() {
        return None;
    }
    Some(norm)
}

/// Persist a custom wallet-storage provider (compressed 66-hex identity public key or HTTPS URL),
/// or clear (`None` / empty) to revert to HandCash's official wallet storage.
pub fn set_wallet_storage_provider(
    services: &AppServices,
    raw: Option<&str>,
) -> Result<Option<String>, &'static str> {
    let trimmed = raw.map(str::trim).unwrap_or("");
    if trimmed.is_empty() {
        let _ = services.durable.remove(WALLET_STORAGE_PROVIDER_OVERRIDE_KEY);
        return Ok(None);
    }
    if is_compressed_pubkey_hex(trimmed) {
        let lower = trimmed.to_ascii_lowercase();
        if is_handcash_wallet_storage_identity_key(&lower) {
            let _ = services.durable.remove(WALLET_STORAGE_PROVIDER_OVERRIDE_KEY);
            return Ok(None);
        }
        let _ = services.durable.set(WALLET_STORAGE_PROVIDER_OVERRIDE_KEY, &lower, false);
        return Ok(Some(lower));
    }
    let norm = normalize_https_service_base_url(trimmed).ok_or("Enter an https:// URL or 66-char compressed identity key.")?;
    if known_wallet_storage_identity_key_for_url(&norm).is_some() {
        let _ = services.durable.remove(WALLET_STORAGE_PROVIDER_OVERRIDE_KEY);
        return Ok(None);
    }
    let _ = services.durable.set(WALLET_STORAGE_PROVIDER_OVERRIDE_KEY, &norm, false);
    Ok(Some(norm))
}

/// Return a custom messagebox override (compressed 66-hex identity key or HTTPS URL),
/// or `None` when using HandCash's official identity & `https://handcash.io/services/v1/messagebox`.
pub fn configured_messagebox_provider(services: &AppServices) -> Option<String> {
    let raw = services.durable.get(MESSAGEBOX_PROVIDER_OVERRIDE_KEY)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if is_compressed_pubkey_hex(trimmed) {
        let lower = trimmed.to_ascii_lowercase();
        if lower == HANDCASH_SERVICE_ROOT_KEY {
            return None;
        }
        return Some(lower);
    }
    let norm = normalize_https_service_base_url(trimmed)?;
    if is_known_handcash_messagebox_url(&norm) {
        return None;
    }
    Some(norm)
}

/// Persist a custom messagebox provider (compressed 66-hex identity public key or HTTPS URL),
/// or clear (`None` / empty) to revert to HandCash's official identity (`handcash.io/services`).
pub fn set_messagebox_provider(
    services: &AppServices,
    raw: Option<&str>,
) -> Result<Option<String>, &'static str> {
    let trimmed = raw.map(str::trim).unwrap_or("");
    if trimmed.is_empty() {
        let _ = services.durable.remove(MESSAGEBOX_PROVIDER_OVERRIDE_KEY);
        return Ok(None);
    }
    if is_compressed_pubkey_hex(trimmed) {
        let lower = trimmed.to_ascii_lowercase();
        if lower == HANDCASH_SERVICE_ROOT_KEY {
            let _ = services.durable.remove(MESSAGEBOX_PROVIDER_OVERRIDE_KEY);
            return Ok(None);
        }
        let _ = services.durable.set(MESSAGEBOX_PROVIDER_OVERRIDE_KEY, &lower, false);
        return Ok(Some(lower));
    }
    let norm = normalize_https_service_base_url(trimmed)
        .ok_or("Enter an https:// URL or 66-char compressed identity key.")?;
    if is_known_handcash_messagebox_url(&norm) {
        let _ = services.durable.remove(MESSAGEBOX_PROVIDER_OVERRIDE_KEY);
        return Ok(None);
    }
    let _ = services.durable.set(MESSAGEBOX_PROVIDER_OVERRIDE_KEY, &norm, false);
    Ok(Some(norm))
}

/// Resolve a messagebox endpoint for a service identity key via reachability manifests,
/// the services overlay, or the canonical HandCash proxy (`https://handcash.io/services/v1/messagebox`).
pub fn resolve_messagebox_endpoint(
    services: &AppServices,
    identity_key: &str,
) -> ResolvedServiceEndpoint {
    let fallback = if identity_key.trim().eq_ignore_ascii_case(HANDCASH_SERVICE_ROOT_KEY) {
        Some(DEFAULT_HANDCASH_MESSAGEBOX_URL.to_string())
    } else {
        None
    };
    resolve_service_endpoint(
        services,
        &ServiceEndpointQuery {
            identity_key: identity_key.trim().to_ascii_lowercase(),
            service_type: HANDCASH_MESSAGEBOX_SERVICE_ID.to_string(),
            chain: None,
            fallback_url: fallback,
        },
    )
}

/// Persist normalized HTTPS endpoint mappings fetched from a services overlay,
/// keyed by `"{identity_key}:{service_type}"`.
pub fn store_services_overlay_entries(
    services: &AppServices,
    overlay_url: &str,
    entries: BTreeMap<String, Vec<String>>,
    fetched_at: i64,
) -> Result<(), &'static str> {
    let norm_overlay = normalize_https_service_base_url(overlay_url).ok_or("invalid-url")?;
    let mut endpoints = BTreeMap::new();
    for (key, urls) in entries {
        let norm_key = match key.split_once(':') {
            Some((id, svc)) => overlay_cache_key(id, svc),
            None => key.trim().to_string(),
        };
        let cleaned = dedupe_https(urls.iter().map(String::as_str), false);
        if !cleaned.is_empty() && !norm_key.is_empty() {
            endpoints.insert(norm_key, cleaned);
        }
    }
    let cache = ServicesOverlayCache {
        overlay_url: norm_overlay,
        fetched_at,
        endpoints,
    };
    let json = serde_json::to_string(&cache).map_err(|_| "serialize-error")?;
    let _ = services.durable.set(SERVICES_OVERLAY_CACHE_STORAGE_KEY, &json, false);
    Ok(())
}

/// Pluggable [`ServiceEndpointProvider`] backed by the customizable
/// `handcash.io/services` overlay cache.
pub struct ServicesOverlayProvider<'a> {
    services: &'a AppServices,
}

impl<'a> ServicesOverlayProvider<'a> {
    pub fn new(services: &'a AppServices) -> Self {
        Self { services }
    }
}

impl ServiceEndpointProvider for ServicesOverlayProvider<'_> {
    fn name(&self) -> &str {
        "handcash-services-overlay"
    }

    fn resolve(&self, query: &ServiceEndpointQuery) -> Option<Vec<String>> {
        let raw = self.services.durable.get(SERVICES_OVERLAY_CACHE_STORAGE_KEY)?;
        let cache: ServicesOverlayCache = serde_json::from_str(&raw).ok()?;
        let active_overlay = configured_services_overlay_url(self.services);
        if !cache.overlay_url.eq_ignore_ascii_case(&active_overlay) {
            return None;
        }
        let key = overlay_cache_key(&query.identity_key, &query.service_type);
        let urls = cache.endpoints.get(&key)?;
        let cleaned = dedupe_https(urls.iter().map(String::as_str), false);
        (!cleaned.is_empty()).then_some(cleaned)
    }
}

pub fn resolve_service_endpoint(
    services: &AppServices,
    query: &ServiceEndpointQuery,
) -> ResolvedServiceEndpoint {
    let overlay = ServicesOverlayProvider::new(services);
    let providers: [&dyn ServiceEndpointProvider; 1] = [&overlay];
    resolve_service_endpoint_with_providers(services, query, &providers)
}

/// Resolve a developer-key wallet storage target from its persisted identity key
/// (or heal a previously saved HandCash storage URL to its identity key).
pub fn resolve_wallet_storage_endpoint(
    services: &AppServices,
    storage_identity_key: Option<&str>,
    storage_url: Option<&str>,
    chain: &str,
) -> ResolvedServiceEndpoint {
    let explicit_key = storage_identity_key
        .map(str::trim)
        .filter(|s| is_compressed_secp256k1_hex(s))
        .map(str::to_ascii_lowercase);
    let known_from_url = storage_url.and_then(known_wallet_storage_identity_key_for_url);
    if let Some(healed_key) = explicit_key.or_else(|| known_from_url.map(str::to_string)) {
        return resolve_service_endpoint(
            services,
            &ServiceEndpointQuery {
                identity_key: healed_key,
                service_type: wallet_storage_service_id_for_chain(chain).to_string(),
                chain: Some(chain.to_string()),
                fallback_url: if known_from_url.is_some() {
                    None
                } else {
                    storage_url.map(str::to_string)
                },
            },
        );
    }
    let legacy = dedupe_https_or_loopback(storage_url);
    ResolvedServiceEndpoint {
        identity_key: None,
        url: legacy.first().cloned().unwrap_or_default(),
        candidates: legacy,
        source: ServiceEndpointSource::LegacyUrl,
    }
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
            handcash_primitives::HANDCASH_SERVICES_PROXY_URL
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    struct MockOverlayProvider;
    impl ServiceEndpointProvider for MockOverlayProvider {
        fn name(&self) -> &str {
            "mock-slap-overlay"
        }
        fn resolve(&self, query: &ServiceEndpointQuery) -> Option<Vec<String>> {
            if query.identity_key == HANDCASH_WALLET_STORAGE_IDENTITY_KEY_MAIN {
                Some(vec!["https://slap-storage.handcash.io".into()])
            } else {
                None
            }
        }
    }

    #[test]
    fn brc211_reachability_manifest_and_modular_resolver_work_and_block_rollback() {
        let canonical = canonicalize_reachability_json(&json!({
            "z": 1,
            "a": { "c": 2, "b": [true, null, "hi"] }
        }))
        .unwrap();
        assert_eq!(canonical, "{\"a\":{\"b\":[true,null,\"hi\"],\"c\":2},\"z\":1}");
        assert!(canonicalize_reachability_json(&json!({ "bad": 1.5 })).is_err());

        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-brc211-{nanos}"));
        let svc = AppServices::open_in(dir.clone(), false).unwrap();

        // Legacy wallet-storage.handcash.io heals to HandCash root authority + handcash.io proxy bootstrap
        let healed = resolve_wallet_storage_endpoint(
            &svc,
            None,
            Some("https://wallet-storage.handcash.io"),
            "main",
        );
        assert_eq!(
            healed.identity_key.as_deref(),
            Some(HANDCASH_SERVICE_ROOT_KEY)
        );
        assert_eq!(healed.url, BOOTSTRAP_WALLET_STORAGE_URL_MAIN);
        assert_eq!(healed.source, ServiceEndpointSource::Bootstrap);

        // Legacy workers.dev URL also heals to HandCash root authority and handcash.io proxy bootstrap
        let healed_workers = resolve_wallet_storage_endpoint(
            &svc,
            None,
            Some("https://handcash-wallet-storage.bcryderman.workers.dev"),
            "main",
        );
        assert_eq!(
            healed_workers.identity_key.as_deref(),
            Some(HANDCASH_SERVICE_ROOT_KEY)
        );
        assert_eq!(healed_workers.url, "https://handcash.io/services/v1/wallet-storage");
        assert_eq!(healed_workers.source, ServiceEndpointSource::Bootstrap);

        // Existing pinned legacy standalone worker key (0219f4d6...) still resolves cleanly to handcash.io proxy
        let legacy_pinned = resolve_wallet_storage_endpoint(
            &svc,
            Some(HANDCASH_WALLET_STORAGE_IDENTITY_KEY_MAIN),
            None,
            "main",
        );
        assert_eq!(
            legacy_pinned.identity_key.as_deref(),
            Some(HANDCASH_WALLET_STORAGE_IDENTITY_KEY_MAIN)
        );
        assert_eq!(legacy_pinned.url, BOOTSTRAP_WALLET_STORAGE_URL_MAIN);
        assert_eq!(legacy_pinned.source, ServiceEndpointSource::Bootstrap);

        // Messagebox on HANDCASH_SERVICE_ROOT_KEY still resolves to messagebox, not wallet storage
        let mb = resolve_messagebox_endpoint(&svc, HANDCASH_SERVICE_ROOT_KEY);
        assert_eq!(mb.url, DEFAULT_HANDCASH_MESSAGEBOX_URL);

        // Legacy Babbage stays legacy-url with no HandCash identity key
        let babbage = resolve_wallet_storage_endpoint(
            &svc,
            None,
            Some("https://storage.babbage.systems"),
            "main",
        );
        assert_eq!(babbage.identity_key, None);
        assert_eq!(babbage.url, "https://storage.babbage.systems");
        assert_eq!(babbage.source, ServiceEndpointSource::LegacyUrl);

        // Pluggable provider overrides bootstrap
        let provider = MockOverlayProvider;
        let providers: [&dyn ServiceEndpointProvider; 1] = [&provider];
        let from_provider = resolve_service_endpoint_with_providers(
            &svc,
            &ServiceEndpointQuery {
                identity_key: HANDCASH_WALLET_STORAGE_IDENTITY_KEY_MAIN.into(),
                service_type: HANDCASH_WALLET_STORAGE_SERVICE_ID_MAIN.into(),
                chain: Some("main".into()),
                fallback_url: None,
            },
            &providers,
        );
        assert_eq!(from_provider.source, ServiceEndpointSource::Provider);
        assert_eq!(from_provider.url, "https://slap-storage.handcash.io");

        // Verified BRC-211 reachability manifest takes top precedence and enforces monotonic seq
        let svc_sk = SecretKeyBytes::random();
        let svc_pk = svc_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let payload_v2 = ReachabilityManifestPayload {
            v: 1,
            service: HANDCASH_WALLET_STORAGE_SERVICE_ID_MAIN.into(),
            seq: 2,
            updated_at: 1_760_000_000,
            endpoints: vec![
                ReachabilityEndpoint {
                    kind: "https".into(),
                    url: "storage-b.example".into(),
                    priority: Some(20),
                },
                ReachabilityEndpoint {
                    kind: "onion".into(),
                    url: "example.onion".into(),
                    priority: Some(5),
                },
                ReachabilityEndpoint {
                    kind: "https".into(),
                    url: "https://storage-a.example".into(),
                    priority: Some(10),
                },
            ],
            min_reader: None,
            extra: BTreeMap::new(),
        };
        let token_v2 = sign_reachability_manifest(&svc_sk, &payload_v2).unwrap();
        assert!(apply_reachability_manifest(
            &svc,
            &token_v2,
            &svc_pk,
            HANDCASH_WALLET_STORAGE_SERVICE_ID_MAIN,
            None,
            1_760_000_001_000,
        )
        .is_ok());

        let resolved = resolve_wallet_storage_endpoint(&svc, Some(&svc_pk), None, "main");
        assert_eq!(resolved.source, ServiceEndpointSource::ReachabilityManifest);
        assert_eq!(resolved.url, "https://storage-a.example");
        assert_eq!(
            resolved.candidates,
            vec![
                "https://storage-a.example".to_string(),
                "https://storage-b.example".to_string()
            ]
        );

        // Rollback to seq=1 rejected
        let mut payload_v1 = payload_v2.clone();
        payload_v1.seq = 1;
        let token_v1 = sign_reachability_manifest(&svc_sk, &payload_v1).unwrap();
        assert!(apply_reachability_manifest(
            &svc,
            &token_v1,
            &svc_pk,
            HANDCASH_WALLET_STORAGE_SERVICE_ID_MAIN,
            None,
            1_760_000_002_000,
        )
        .is_err());

        // Wrong service & unsupported min_reader rejected
        assert!(verify_reachability_manifest(
            &token_v2,
            std::slice::from_ref(&svc_pk),
            Some("other-service"),
            None,
        )
        .is_err());
        let mut future_reader = payload_v2;
        future_reader.seq = 3;
        future_reader.min_reader = Some(99);
        let future_token = sign_reachability_manifest(&svc_sk, &future_reader).unwrap();
        assert!(verify_reachability_manifest(
            &future_token,
            std::slice::from_ref(&svc_pk),
            Some(HANDCASH_WALLET_STORAGE_SERVICE_ID_MAIN),
            None,
        )
        .is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn services_overlay_provider_resolves_customizable_overlay_and_ignores_stale_urls() {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-overlay-{nanos}"));
        let svc = AppServices::open_in(dir.clone(), false).unwrap();

        assert_eq!(configured_services_overlay_url(&svc), DEFAULT_SERVICES_OVERLAY_URL);
        assert!(set_services_overlay_url(&svc, Some("http://insecure.example")).is_err());

        let mut entries = BTreeMap::new();
        entries.insert(
            overlay_cache_key(
                HANDCASH_WALLET_STORAGE_IDENTITY_KEY_MAIN,
                HANDCASH_WALLET_STORAGE_SERVICE_ID_MAIN,
            ),
            vec![
                "http://insecure.example".into(),
                "https://storage.handcash.io".into(),
            ],
        );
        store_services_overlay_entries(&svc, DEFAULT_SERVICES_OVERLAY_URL, entries, 1_760_000_000_000)
            .unwrap();

        // Wired into resolve_service_endpoint automatically, overriding workers.dev bootstrap
        let resolved = resolve_wallet_storage_endpoint(
            &svc,
            Some(HANDCASH_WALLET_STORAGE_IDENTITY_KEY_MAIN),
            None,
            "main",
        );
        assert_eq!(resolved.source, ServiceEndpointSource::Provider);
        assert_eq!(resolved.url, "https://storage.handcash.io");
        assert_eq!(resolved.candidates, vec!["https://storage.handcash.io".to_string()]);

        // Switching overlay URL prevents stale entries from the previous overlay being returned
        assert_eq!(
            set_services_overlay_url(&svc, Some("https://custom-overlay.example/services")).unwrap(),
            "https://custom-overlay.example/services"
        );
        let fallback = resolve_wallet_storage_endpoint(
            &svc,
            Some(HANDCASH_WALLET_STORAGE_IDENTITY_KEY_MAIN),
            None,
            "main",
        );
        assert_eq!(fallback.source, ServiceEndpointSource::Bootstrap);
        assert_eq!(fallback.url, BOOTSTRAP_WALLET_STORAGE_URL_MAIN);

        // Clearing restores default overlay and its matching cached entry
        assert_eq!(
            set_services_overlay_url(&svc, None).unwrap(),
            DEFAULT_SERVICES_OVERLAY_URL
        );
        let restored = resolve_wallet_storage_endpoint(
            &svc,
            Some(HANDCASH_WALLET_STORAGE_IDENTITY_KEY_MAIN),
            None,
            "main",
        );
        assert_eq!(restored.source, ServiceEndpointSource::Provider);
        assert_eq!(restored.url, "https://storage.handcash.io");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn normalize_exact_origin_accepts_extension_origins_and_rejects_invalid() {
        assert_eq!(
            normalize_exact_origin("https://Market.HandCash.io:443"),
            Some("https://market.handcash.io".to_string())
        );
        assert_eq!(normalize_exact_origin("https://market.handcash.io/"), None);
        assert_eq!(
            normalize_exact_origin("chrome-extension://abcdefghijklmnop"),
            Some("chrome-extension://abcdefghijklmnop".to_string())
        );
        assert_eq!(
            normalize_exact_origin("moz-extension://550e8400-e29b-41d4-a716-446655440000"),
            Some("moz-extension://550e8400-e29b-41d4-a716-446655440000".to_string())
        );
        assert_eq!(
            normalize_exact_origin("safari-web-extension://550e8400-e29b-41d4-a716-446655440000"),
            Some("safari-web-extension://550e8400-e29b-41d4-a716-446655440000".to_string())
        );
        assert_eq!(normalize_exact_origin("moz-extension://550e8400-e29b-41d4-a716-446655440000/"), None);
        assert_eq!(normalize_exact_origin("moz-extension://550e8400-e29b-41d4-a716-446655440000/popup.html"), None);
        assert_eq!(normalize_exact_origin("moz-extension://550e8400-e29b-41d4-a716-446655440000:8080"), None);
    }
}
