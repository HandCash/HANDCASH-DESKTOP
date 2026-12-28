// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Cryptographic app identity for the BRC-100 bridge (1:1 parity with
//! `src/wallet/appIdentityCert.ts`).
//!
//! Supports:
//! - Path A: origin-bound signed app certificate (`X-HandCash-App-Cert`)
//! - Path B: live single-use challenge handshake (`/appAuthChallenge` + `/appAuthVerify`
//!   → `X-HandCash-App-Session`, or per-request key/challenge/signature headers),
//!   including offline/distributed TOFU install keys (`tier = SessionBound`).

use crate::service_directory::{
    get_trusted_handcash_app_certifiers, is_compressed_secp256k1_hex, is_revoked_app_cert_serial,
    normalize_exact_origin, verify_trust_root_or_compact_sig,
};
use crate::state::{now_ms, AppServices};
use base64::engine::general_purpose::{STANDARD as BASE64, URL_SAFE_NO_PAD};
use base64::Engine as _;
use handcash_primitives::encoding::encode_hex;
use handcash_primitives::keys::{sign_ecdsa_compact, SecretKeyBytes};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

pub const APP_PRINCIPAL_PREFIX: &str = "app:";
pub const APP_CERT_HEADER: &str = "x-handcash-app-cert";
pub const APP_SESSION_HEADER: &str = "x-handcash-app-session";
pub const APP_KEY_HEADER: &str = "x-handcash-app-key";
pub const APP_CHALLENGE_HEADER: &str = "x-handcash-app-challenge";
pub const APP_SIGNATURE_HEADER: &str = "x-handcash-app-signature";

const MAX_CERT_HEADER_CHARS: usize = 16_384;
const MAX_CLOCK_SKEW_MS: i64 = 5 * 60 * 1000;
const MAX_REMEMBERED_APP_NAMES: usize = 256;
const CHALLENGE_TTL_MS: i64 = 2 * 60 * 1000;
const SESSION_TTL_MS: i64 = 12 * 60 * 60 * 1000;
const MAX_PENDING_CHALLENGES: usize = 256;
const MAX_ACTIVE_SESSIONS: usize = 256;

const KNOWN_FIRST_PARTY_CAPABILITIES: &[&str] =
    &["migration", "handle-claim", "tx-bounce", "ops-admin"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AppTrustTier {
    HandcashFirstParty,
    CertifiedApp,
    SessionBound,
}

impl AppTrustTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::HandcashFirstParty => "handcash-first-party",
            Self::CertifiedApp => "certified-app",
            Self::SessionBound => "session-bound",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::HandcashFirstParty => "Verified HandCash app",
            Self::CertifiedApp => "Creator-certified app",
            Self::SessionBound => "Key-authenticated app (TOFU)",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppIdentityCertificate {
    pub v: u32,
    pub app_key: String,
    pub name: String,
    pub origins: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    pub issued_at: i64,
    pub expires_at: i64,
    pub serial_number: String,
    pub certifier: String,
    pub signature: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedAppIdentity {
    pub app_key: String,
    pub principal_key: String,
    pub name: Option<String>,
    pub certifier: Option<String>,
    pub tier: AppTrustTier,
    pub capabilities: Vec<String>,
    pub bound_origin: Option<String>,
    pub auth_mode: &'static str,
    pub serial_number: Option<String>,
}

impl VerifiedAppIdentity {
    pub fn has_first_party_capability(&self, capability: &str) -> bool {
        self.tier == AppTrustTier::HandcashFirstParty
            && self.capabilities.iter().any(|c| c == capability)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppIdentityResolution {
    None,
    Verified(VerifiedAppIdentity),
    Refuse {
        code: &'static str,
        reason: &'static str,
        description: &'static str,
    },
}

pub fn is_app_principal_key(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix(APP_PRINCIPAL_PREFIX)
        .is_some_and(is_compressed_secp256k1_hex)
}

pub fn format_app_principal_key(app_key: &str) -> String {
    format!("{APP_PRINCIPAL_PREFIX}{}", app_key.trim().to_ascii_lowercase())
}

pub fn parse_app_principal_key(principal: &str) -> Option<String> {
    let rest = principal.trim().strip_prefix(APP_PRINCIPAL_PREFIX)?;
    is_compressed_secp256k1_hex(rest).then(|| rest.to_ascii_lowercase())
}

fn random_hex(byte_len: usize) -> String {
    let mut buf = vec![0u8; byte_len];
    let _ = SystemRandom::new().fill(&mut buf);
    encode_hex(&buf)
}

pub fn app_cert_preimage(cert: &AppIdentityCertificate) -> String {
    json!([
        "HandCash-app-cert-v1",
        cert.v,
        cert.app_key.to_ascii_lowercase(),
        cert.name,
        cert.origins,
        cert.capabilities,
        cert.issued_at,
        cert.expires_at,
        cert.serial_number,
        cert.certifier.to_ascii_lowercase(),
    ])
    .to_string()
}

pub fn sign_app_identity_certificate(
    signer: &SecretKeyBytes,
    mut cert: AppIdentityCertificate,
) -> Result<AppIdentityCertificate, String> {
    cert.certifier = signer
        .public_key_hex()
        .map_err(|e| e.to_string())?
        .to_ascii_lowercase();
    cert.app_key = cert.app_key.trim().to_ascii_lowercase();
    cert.origins = cert
        .origins
        .into_iter()
        .map(|o| normalize_exact_origin(&o).unwrap_or_else(|| o.trim().to_ascii_lowercase()))
        .collect();
    let preimage = app_cert_preimage(&cert);
    let sig = sign_ecdsa_compact(signer, preimage.as_bytes()).map_err(|e| e.to_string())?;
    cert.signature = encode_hex(&sig);
    Ok(cert)
}

pub fn encode_app_cert_header(cert: &AppIdentityCertificate) -> String {
    let raw = serde_json::to_vec(cert).unwrap_or_default();
    URL_SAFE_NO_PAD.encode(&raw)
}

pub fn decode_app_cert_header(raw: &str) -> Option<Value> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_CERT_HEADER_CHARS {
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
    if text.len() > MAX_CERT_HEADER_CHARS {
        return None;
    }
    serde_json::from_str::<Value>(&text).ok()
}

fn refuse_cert(reason: &'static str, description: &'static str) -> AppIdentityResolution {
    AppIdentityResolution::Refuse {
        code: "INVALID_APP_CERT",
        reason,
        description,
    }
}

fn refuse_auth(reason: &'static str, description: &'static str) -> AppIdentityResolution {
    AppIdentityResolution::Refuse {
        code: "INVALID_APP_AUTH",
        reason,
        description,
    }
}

pub fn verify_app_identity_certificate(
    raw: &Value,
    browser_origin: Option<&str>,
    require_origin_match: bool,
    now: i64,
    trusted_certifiers: &[String],
    revoked_serials: Option<&HashSet<String>>,
    services: Option<&AppServices>,
) -> Result<VerifiedAppIdentity, (&'static str, &'static str)> {
    let mut cert: AppIdentityCertificate =
        serde_json::from_value(raw.clone()).map_err(|_| ("malformed", "Malformed app identity certificate."))?;
    if cert.v != 1
        || !is_compressed_secp256k1_hex(&cert.app_key)
        || !is_compressed_secp256k1_hex(&cert.certifier)
        || cert.name.trim().is_empty()
        || cert.name.trim().len() > 80
        || cert.serial_number.trim().is_empty()
        || cert.serial_number.len() > 128
        || cert.expires_at <= cert.issued_at
        || cert.origins.len() > 32
        || cert.capabilities.len() > 16
    {
        return Err(("malformed", "Malformed app identity certificate."));
    }
    let sig_len = cert.signature.trim().len();
    if !(128..=148).contains(&sig_len) || sig_len % 2 != 0 || !cert.signature.trim().bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(("malformed", "Malformed app identity certificate signature."));
    }
    let mut norm_origins = Vec::with_capacity(cert.origins.len());
    for o in &cert.origins {
        if o.contains('*') {
            return Err(("wildcard-origin-forbidden", "App identity certificates must bind exact origins; wildcard origins are not allowed."));
        }
        let norm = normalize_exact_origin(o)
            .ok_or(("malformed", "App identity certificate contains an invalid origin."))?;
        norm_origins.push(norm);
    }
    cert.origins = norm_origins;
    cert.app_key = cert.app_key.trim().to_ascii_lowercase();
    cert.certifier = cert.certifier.trim().to_ascii_lowercase();
    cert.name = cert.name.trim().to_string();
    cert.serial_number = cert.serial_number.trim().to_string();
    cert.signature = cert.signature.trim().to_ascii_lowercase();

    if cert.issued_at > now + MAX_CLOCK_SKEW_MS {
        return Err(("not-yet-valid", "App identity certificate is not yet valid."));
    }
    if now >= cert.expires_at {
        return Err(("expired", "App identity certificate has expired."));
    }
    let is_revoked = match revoked_serials {
        Some(set) => set.contains(&cert.serial_number),
        None => services
            .map(|s| is_revoked_app_cert_serial(s, &cert.serial_number))
            .unwrap_or(false),
    };
    if is_revoked {
        return Err(("revoked", "App identity certificate has been revoked."));
    }

    let is_handcash_certified = trusted_certifiers
        .iter()
        .any(|k| k.eq_ignore_ascii_case(&cert.certifier));
    let is_self_signed = cert.certifier == cert.app_key;
    if !is_handcash_certified && !is_self_signed {
        return Err(("untrusted-certifier", "App identity certificate signer is not trusted."));
    }

    let preimage = app_cert_preimage(&cert);
    if !verify_trust_root_or_compact_sig(&cert.certifier, &preimage, &cert.signature) {
        return Err(("bad-signature", "App identity certificate signature is invalid."));
    }

    let norm_browser = browser_origin.and_then(normalize_exact_origin);
    if require_origin_match {
        let Some(ref bo) = norm_browser else {
            return Err(("origin-required", "Origin-bound app certificates require a browser Origin header. Native apps should use /appAuthChallenge."));
        };
        if !cert.origins.contains(bo) {
            return Err(("origin-mismatch", "App identity certificate does not cover this origin."));
        }
    } else if let Some(ref bo) = norm_browser {
        if !cert.origins.is_empty() && !cert.origins.contains(bo) {
            return Err(("origin-mismatch", "App identity certificate does not cover this origin."));
        }
    }

    let granted_caps = if is_handcash_certified {
        cert.capabilities
            .iter()
            .filter(|c| KNOWN_FIRST_PARTY_CAPABILITIES.contains(&c.as_str()))
            .cloned()
            .collect()
    } else {
        Vec::new()
    };

    Ok(VerifiedAppIdentity {
        principal_key: format_app_principal_key(&cert.app_key),
        app_key: cert.app_key,
        name: Some(cert.name),
        certifier: Some(cert.certifier),
        tier: if is_handcash_certified {
            AppTrustTier::HandcashFirstParty
        } else {
            AppTrustTier::CertifiedApp
        },
        capabilities: granted_caps,
        bound_origin: norm_browser,
        auth_mode: "origin-cert",
        serial_number: Some(cert.serial_number),
    })
}

#[derive(Clone, Debug)]
struct PendingChallenge {
    bound_origin: String,
    expires_at: i64,
}

#[derive(Clone, Debug)]
struct ActiveSession {
    identity: VerifiedAppIdentity,
    bound_origin: String,
    expires_at: i64,
}

fn pending_challenges() -> &'static Mutex<HashMap<String, PendingChallenge>> {
    static MAP: OnceLock<Mutex<HashMap<String, PendingChallenge>>> = OnceLock::new();
    MAP.get_or_init(Default::default)
}

fn active_sessions() -> &'static Mutex<HashMap<String, ActiveSession>> {
    static MAP: OnceLock<Mutex<HashMap<String, ActiveSession>>> = OnceLock::new();
    MAP.get_or_init(Default::default)
}

fn remembered_app_names() -> &'static Mutex<HashMap<String, (String, bool)>> {
    static MAP: OnceLock<Mutex<HashMap<String, (String, bool)>>> = OnceLock::new();
    MAP.get_or_init(Default::default)
}

pub fn remember_app_name(principal_or_key: &str, name: &str, trusted_first_party: bool) {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return;
    }
    let key = parse_app_principal_key(principal_or_key)
        .map(|k| format_app_principal_key(&k))
        .unwrap_or_else(|| principal_or_key.trim().to_ascii_lowercase());
    let mut map = remembered_app_names()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if map.len() >= MAX_REMEMBERED_APP_NAMES && !map.contains_key(&key) {
        if let Some(evict_key) = map.keys().next().cloned() {
            map.remove(&evict_key);
        }
    }
    map.insert(key, (trimmed.to_string(), trusted_first_party));
}

pub fn lookup_remembered_app_name(principal: &str) -> Option<(String, bool)> {
    remembered_app_names()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&principal.trim().to_ascii_lowercase())
        .cloned()
}

pub fn app_auth_handshake_preimage(
    challenge: &str,
    browser_origin: Option<&str>,
    app_key: &str,
) -> String {
    let norm_origin = browser_origin
        .and_then(normalize_exact_origin)
        .unwrap_or_default();
    json!([
        "HandCash-app-auth-v1",
        challenge,
        norm_origin,
        app_key.to_ascii_lowercase(),
    ])
    .to_string()
}

pub fn issue_app_auth_challenge(browser_origin: Option<&str>, now: i64) -> (String, i64) {
    let mut map = pending_challenges().lock().unwrap_or_else(|e| e.into_inner());
    map.retain(|_, v| v.expires_at > now);
    if map.len() >= MAX_PENDING_CHALLENGES {
        if let Some(first_key) = map.keys().next().cloned() {
            map.remove(&first_key);
        }
    }
    let challenge = random_hex(32);
    let bound_origin = browser_origin
        .and_then(normalize_exact_origin)
        .unwrap_or_default();
    let expires_at = now + CHALLENGE_TTL_MS;
    map.insert(
        challenge.clone(),
        PendingChallenge {
            bound_origin,
            expires_at,
        },
    );
    (challenge, expires_at)
}

#[allow(clippy::too_many_arguments)]
pub fn verify_app_auth_handshake(
    services: Option<&AppServices>,
    challenge: &str,
    app_key: &str,
    signature: &str,
    cert: Option<&Value>,
    name: Option<&str>,
    browser_origin: Option<&str>,
    now: i64,
    explicit_certifiers: Option<&[String]>,
) -> Result<(String, i64, VerifiedAppIdentity), (&'static str, &'static str, &'static str)> {
    let trimmed_challenge = challenge.trim();
    if trimmed_challenge.is_empty() {
        return Err(("INVALID_APP_AUTH", "missing-challenge", "Missing app authentication challenge."));
    }
    let entry = {
        let mut map = pending_challenges().lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, v| v.expires_at > now);
        map.remove(trimmed_challenge)
    };
    let Some(entry) = entry else {
        return Err(("INVALID_APP_AUTH", "unknown-challenge", "Unknown or already-used app authentication challenge."));
    };
    if entry.expires_at <= now {
        return Err(("INVALID_APP_AUTH", "challenge-expired", "App authentication challenge expired."));
    }
    let norm_origin = browser_origin
        .and_then(normalize_exact_origin)
        .unwrap_or_default();
    if entry.bound_origin != norm_origin {
        return Err(("INVALID_APP_AUTH", "challenge-origin-mismatch", "App authentication challenge belongs to a different origin."));
    }
    if !is_compressed_secp256k1_hex(app_key) {
        return Err(("INVALID_APP_AUTH", "malformed", "Invalid appKey format."));
    }
    let app_key_lower = app_key.trim().to_ascii_lowercase();
    let preimage = app_auth_handshake_preimage(
        trimmed_challenge,
        if norm_origin.is_empty() { None } else { Some(norm_origin.as_str()) },
        &app_key_lower,
    );
    if !verify_trust_root_or_compact_sig(&app_key_lower, &preimage, signature.trim()) {
        return Err(("INVALID_APP_AUTH", "bad-handshake-signature", "App authentication signature is invalid."));
    }

    let mut identity = VerifiedAppIdentity {
        principal_key: format_app_principal_key(&app_key_lower),
        app_key: app_key_lower.clone(),
        name: name
            .map(str::trim)
            .filter(|n| !n.is_empty() && n.len() <= 80)
            .map(ToString::to_string),
        certifier: None,
        tier: AppTrustTier::SessionBound,
        capabilities: Vec::new(),
        bound_origin: (!norm_origin.is_empty()).then(|| norm_origin.clone()),
        auth_mode: "live-handshake",
        serial_number: None,
    };

    let trusted = match explicit_certifiers {
        Some(c) => c.to_vec(),
        None => services
            .map(|s| get_trusted_handcash_app_certifiers(s, now))
            .unwrap_or_else(|| {
                crate::service_directory::HANDCASH_PINNED_ROOT_KEYS
                    .iter()
                    .map(|s| s.to_string())
                    .collect()
            }),
    };

    if let Some(cert_val) = cert {
        let mut verified_cert = verify_app_identity_certificate(
            cert_val,
            if norm_origin.is_empty() { None } else { Some(norm_origin.as_str()) },
            false,
            now,
            &trusted,
            None,
            services,
        )
        .map_err(|(reason, desc)| ("INVALID_APP_CERT", reason, desc))?;
        if verified_cert.app_key != app_key_lower {
            return Err(("INVALID_APP_CERT", "key-mismatch", "App identity certificate does not match the authenticated app key."));
        }
        verified_cert.auth_mode = "live-handshake";
        identity = verified_cert;
    } else if trusted.iter().any(|k| k.eq_ignore_ascii_case(&app_key_lower)) {
        identity.certifier = Some(app_key_lower.clone());
        identity.tier = AppTrustTier::HandcashFirstParty;
        identity.capabilities = KNOWN_FIRST_PARTY_CAPABILITIES
            .iter()
            .map(|c| (*c).to_string())
            .collect();
        if identity.name.is_none() {
            identity.name = Some("HandCash".to_string());
        }
    }

    if let Some(ref display_name) = identity.name {
        remember_app_name(
            &identity.principal_key,
            display_name,
            identity.tier == AppTrustTier::HandcashFirstParty,
        );
    }

    let token = random_hex(32);
    let expires_at = now + SESSION_TTL_MS;
    let mut sessions = active_sessions().lock().unwrap_or_else(|e| e.into_inner());
    sessions.retain(|_, s| s.expires_at > now);
    if sessions.len() >= MAX_ACTIVE_SESSIONS {
        if let Some(first_key) = sessions.keys().next().cloned() {
            sessions.remove(&first_key);
        }
    }
    sessions.insert(
        token.clone(),
        ActiveSession {
            identity: identity.clone(),
            bound_origin: norm_origin,
            expires_at,
        },
    );
    Ok((token, expires_at, identity))
}

pub fn resolve_app_auth_session(
    token: &str,
    browser_origin: Option<&str>,
    now: i64,
) -> AppIdentityResolution {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return refuse_auth("invalid-session", "App authentication session is invalid or expired.");
    }
    let mut sessions = active_sessions().lock().unwrap_or_else(|e| e.into_inner());
    let Some(session) = sessions.get(trimmed).cloned() else {
        return refuse_auth("invalid-session", "App authentication session is invalid or expired.");
    };
    if session.expires_at <= now {
        sessions.remove(trimmed);
        return refuse_auth("session-expired", "App authentication session has expired.");
    }
    let norm_origin = browser_origin
        .and_then(normalize_exact_origin)
        .unwrap_or_default();
    if session.bound_origin != norm_origin {
        return refuse_auth("session-origin-mismatch", "App authentication session belongs to a different origin.");
    }
    AppIdentityResolution::Verified(session.identity)
}

pub fn revoke_app_auth_sessions(principal_or_key: Option<&str>) {
    let mut sessions = active_sessions().lock().unwrap_or_else(|e| e.into_inner());
    match principal_or_key {
        None => {
            sessions.clear();
            pending_challenges().lock().unwrap_or_else(|e| e.into_inner()).clear();
        }
        Some(target) => {
            let target_key = parse_app_principal_key(target)
                .unwrap_or_else(|| target.trim().to_ascii_lowercase());
            sessions.retain(|_, s| {
                s.identity.app_key != target_key && s.identity.principal_key != target.trim().to_ascii_lowercase()
            });
        }
    }
}

fn header_ci<'a>(headers: &'a HashMap<String, String>, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.trim())
        .filter(|v| !v.is_empty())
}

pub fn verify_bridge_app_identity_headers(
    services: Option<&AppServices>,
    headers: &HashMap<String, String>,
    browser_origin: Option<&str>,
) -> AppIdentityResolution {
    let now = now_ms();
    if let Some(token) = header_ci(headers, APP_SESSION_HEADER) {
        return resolve_app_auth_session(token, browser_origin, now);
    }
    let app_key = header_ci(headers, APP_KEY_HEADER);
    let challenge = header_ci(headers, APP_CHALLENGE_HEADER);
    let signature = header_ci(headers, APP_SIGNATURE_HEADER);
    let cert_header = header_ci(headers, APP_CERT_HEADER);

    if app_key.is_some() || challenge.is_some() || signature.is_some() {
        let (Some(ak), Some(ch), Some(sig)) = (app_key, challenge, signature) else {
            return refuse_auth("malformed", "Incomplete app authentication headers.");
        };
        let cert_val = match cert_header {
            Some(h) => match decode_app_cert_header(h) {
                Some(v) => Some(v),
                None => return refuse_cert("malformed", "Malformed app identity certificate header."),
            },
            None => None,
        };
        return match verify_app_auth_handshake(
            services,
            ch,
            ak,
            sig,
            cert_val.as_ref(),
            None,
            browser_origin,
            now,
            None,
        ) {
            Ok((_, _, identity)) => AppIdentityResolution::Verified(identity),
            Err((code, reason, description)) => AppIdentityResolution::Refuse {
                code,
                reason,
                description,
            },
        };
    }

    if let Some(raw_cert) = cert_header {
        let Some(val) = decode_app_cert_header(raw_cert) else {
            return refuse_cert("malformed", "Malformed app identity certificate header.");
        };
        let trusted = services
            .map(|s| get_trusted_handcash_app_certifiers(s, now))
            .unwrap_or_else(|| {
                crate::service_directory::HANDCASH_PINNED_ROOT_KEYS
                    .iter()
                    .map(|s| s.to_string())
                    .collect()
            });
        return match verify_app_identity_certificate(
            &val,
            browser_origin,
            true,
            now,
            &trusted,
            None,
            services,
        ) {
            Ok(identity) => {
                if let Some(ref name) = identity.name {
                    remember_app_name(
                        &identity.principal_key,
                        name,
                        identity.tier == AppTrustTier::HandcashFirstParty,
                    );
                }
                AppIdentityResolution::Verified(identity)
            }
            Err((reason, description)) => refuse_cert(reason, description),
        };
    }

    AppIdentityResolution::None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_bound_cert_prevents_replay_and_gates_first_party_capabilities() {
        let creator_sk = SecretKeyBytes::random();
        let creator_pk = creator_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let hc_root_sk = SecretKeyBytes::random();
        let hc_root_pk = hc_root_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let now = 1_760_000_000_000i64;

        let creator_cert = sign_app_identity_certificate(
            &creator_sk,
            AppIdentityCertificate {
                v: 1,
                app_key: creator_pk.clone(),
                name: "Indie Game".into(),
                origins: vec!["https://game.example".into(), "https://preview.game.example".into()],
                capabilities: vec!["migration".into()],
                issued_at: now - 1000,
                expires_at: now + 60_000,
                serial_number: "ser-1".into(),
                certifier: creator_pk.clone(),
                signature: String::new(),
            },
        )
        .unwrap();
        let val = serde_json::to_value(&creator_cert).unwrap();
        let verified = verify_app_identity_certificate(
            &val,
            Some("https://preview.game.example"),
            true,
            now,
            std::slice::from_ref(&hc_root_pk),
            None,
            None,
        )
        .unwrap();
        assert_eq!(verified.tier, AppTrustTier::CertifiedApp);
        assert!(verified.capabilities.is_empty());
        assert_eq!(verified.principal_key, format_app_principal_key(&creator_pk));

        assert_eq!(
            verify_app_identity_certificate(&val, Some("https://evil.example"), true, now, std::slice::from_ref(&hc_root_pk), None, None).unwrap_err().0,
            "origin-mismatch"
        );
        assert_eq!(
            verify_app_identity_certificate(&val, None, true, now, std::slice::from_ref(&hc_root_pk), None, None).unwrap_err().0,
            "origin-required"
        );

        let hc_cert = sign_app_identity_certificate(
            &hc_root_sk,
            AppIdentityCertificate {
                v: 1,
                app_key: creator_pk.clone(),
                name: "HandCash Migrate".into(),
                origins: vec!["https://next-migrate.handcash.dev".into()],
                capabilities: vec!["migration".into(), "handle-claim".into()],
                issued_at: now - 1000,
                expires_at: now + 60_000,
                serial_number: "hc-ser-1".into(),
                certifier: hc_root_pk.clone(),
                signature: String::new(),
            },
        )
        .unwrap();
        let hc_verified = verify_app_identity_certificate(
            &serde_json::to_value(&hc_cert).unwrap(),
            Some("https://next-migrate.handcash.dev"),
            true,
            now,
            std::slice::from_ref(&hc_root_pk),
            None,
            None,
        )
        .unwrap();
        assert_eq!(hc_verified.tier, AppTrustTier::HandcashFirstParty);
        assert!(hc_verified.has_first_party_capability("migration"));
        assert!(hc_verified.has_first_party_capability("handle-claim"));
    }

    #[test]
    fn live_handshake_challenge_is_single_use_and_supports_tofu_offline_apps() {
        let app_sk = SecretKeyBytes::random();
        let app_pk = app_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let now = 1_760_000_000_000i64;

        let (challenge, _) = issue_app_auth_challenge(None, now);
        let preimage = app_auth_handshake_preimage(&challenge, None, &app_pk);
        let sig = encode_hex(&sign_ecdsa_compact(&app_sk, preimage.as_bytes()).unwrap());

        let (token, _, identity) = verify_app_auth_handshake(
            None,
            &challenge,
            &app_pk,
            &sig,
            None,
            Some("Offline Space Game"),
            None,
            now,
            None,
        )
        .unwrap();
        assert_eq!(identity.tier, AppTrustTier::SessionBound);
        assert_eq!(identity.principal_key, format_app_principal_key(&app_pk));

        assert!(verify_app_auth_handshake(None, &challenge, &app_pk, &sig, None, None, None, now, None).is_err());

        assert!(matches!(resolve_app_auth_session(&token, None, now), AppIdentityResolution::Verified(_)));
        assert!(matches!(
            resolve_app_auth_session(&token, Some("https://evil.example"), now),
            AppIdentityResolution::Refuse { reason: "session-origin-mismatch", .. }
        ));

        revoke_app_auth_sessions(Some(&identity.principal_key));
        assert!(matches!(
            resolve_app_auth_session(&token, None, now),
            AppIdentityResolution::Refuse { reason: "invalid-session", .. }
        ));
    }

    #[test]
    fn direct_handshake_with_trusted_handcash_key_grants_first_party_on_any_origin() {
        let hc_sk = SecretKeyBytes::random();
        let hc_pk = hc_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let now = 1_760_000_000_000i64;
        let origin = "https://preprod-market.handcash.io";

        let (challenge, _) = issue_app_auth_challenge(Some(origin), now);
        let preimage = app_auth_handshake_preimage(&challenge, Some(origin), &hc_pk);
        let sig = encode_hex(&sign_ecdsa_compact(&hc_sk, preimage.as_bytes()).unwrap());

        let (token, _, identity) = verify_app_auth_handshake(
            None,
            &challenge,
            &hc_pk,
            &sig,
            None,
            None,
            Some(origin),
            now,
            Some(std::slice::from_ref(&hc_pk)),
        )
        .unwrap();
        assert_eq!(identity.tier, AppTrustTier::HandcashFirstParty);
        assert_eq!(identity.name.as_deref(), Some("HandCash"));
        assert!(identity.has_first_party_capability("migration"));
        assert!(identity.has_first_party_capability("handle-claim"));

        assert!(matches!(
            resolve_app_auth_session(&token, Some(origin), now),
            AppIdentityResolution::Verified(ref id) if id.has_first_party_capability("migration")
        ));
        assert!(matches!(
            resolve_app_auth_session(&token, Some("https://evil.example"), now),
            AppIdentityResolution::Refuse { reason: "session-origin-mismatch", .. }
        ));

        revoke_app_auth_sessions(Some(&identity.principal_key));
    }
}
