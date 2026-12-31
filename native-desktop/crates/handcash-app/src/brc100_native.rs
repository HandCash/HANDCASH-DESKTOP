// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! In-process Rust BRC-100 HTTP/HTTPS direct handler for `handcash-native`.
//!
//! Answers BRC-100 requests on `:3321` / `:2121` directly using `KeyDeriver` and
//! `WalletEngine` with zero WebView round-trips.

use crate::state::{AppServices, LabFeature, APP_VERSION};
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use handcash_primitives::encoding::{decode_hex, encode_hex, sha256};
use handcash_primitives::keys::{
    anyone_private_key, reserved_key_refusal_with_for_self, sign_ecdsa_compact, verify_ecdsa_der, Counterparty,
    KeyDeriver, SecretKeyBytes,
};
use handcash_shell::bridge_protocol::BridgeReply;
use hkdf::Hkdf;
use ring::agreement::{self, EphemeralPrivateKey, UnparsedPublicKey, ECDH_P256};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{json, Value};
use sha2::Sha256;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

pub fn install_direct_handler(services: &Arc<AppServices>) {
    let svc = Arc::clone(services);
    services
        .brc100
        .set_direct_handler(move |method, path, headers, body| {
            handle_brc100_request(&svc, method, path, headers, body)
        });
}

/// BRC-100 / BRC-263 `/getVersion` string guaranteed to satisfy BRC-100's
/// 7..=30 UTF-8 byte bound and BRC-263 `[vendor]-[semver]` format.
/// HandCash does not yet implement BRC-207, BRC-175 rev 2, or BRC-177 rev 2
/// (`batches` + `never`), so no capability flags are advertised and `~` is omitted.
pub fn brc100_version() -> String {
    handcash_shell::brc263::format_handcash_version(APP_VERSION, &[])
}

pub(crate) fn json_reply(status: u16, value: Value) -> BridgeReply {
    BridgeReply {
        status,
        body: value.to_string(),
    }
}

pub(crate) fn err_reply(status: u16, code: &str, message: &str) -> BridgeReply {
    json_reply(
        status,
        json!({
            "status": "error",
            "code": code,
            "description": message,
        }),
    )
}

fn parse_protocol(body: &Value) -> Result<(u8, String), BridgeReply> {
    let arr = body
        .get("protocolID")
        .and_then(Value::as_array)
        .ok_or_else(|| err_reply(400, "INVALID_PARAM", "protocolID must be [level, name]"))?;
    if arr.len() != 2 {
        return Err(err_reply(
            400,
            "INVALID_PARAM",
            "protocolID must have 2 elements",
        ));
    }
    let level = arr[0]
        .as_u64()
        .and_then(|v| u8::try_from(v).ok())
        .ok_or_else(|| err_reply(400, "INVALID_PARAM", "protocolID[0] must be 0, 1, or 2"))?;
    let name = arr[1]
        .as_str()
        .ok_or_else(|| err_reply(400, "INVALID_PARAM", "protocolID[1] must be a string"))?
        .to_string();
    Ok((level, name))
}

fn parse_bytes(body: &Value, field: &str) -> Option<Vec<u8>> {
    let arr = body.get(field)?.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for v in arr {
        let b = v.as_u64().and_then(|n| u8::try_from(n).ok())?;
        out.push(b);
    }
    Some(out)
}

/// Transport boundary on which a BRC-100 request entered the wallet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportClass {
    /// In-process / embedded app view (not reachable from the loopback socket).
    InApp,
    /// Local HTTP/HTTPS loopback socket (`:3321` / `:2121`).
    Loopback,
    /// Native IPC/binding outside the browser DOM or loopback socket.
    NativeBound,
}

pub fn handle_brc100_request(
    services: &AppServices,
    http_method: &str,
    path: &str,
    headers: &HashMap<String, String>,
    body_str: &str,
) -> BridgeReply {
    handle_brc100_request_with_transport(
        services,
        http_method,
        path,
        headers,
        body_str,
        TransportClass::Loopback,
    )
}

pub fn handle_brc100_request_with_transport(
    services: &AppServices,
    http_method: &str,
    path: &str,
    headers: &HashMap<String, String>,
    body_str: &str,
    transport: TransportClass,
) -> BridgeReply {
    if services.is_network_disabled() {
        return err_reply(503, "NETWORK_DISABLED", "Network access is disabled.");
    }
    let endpoint = path.split('?').next().unwrap_or(path).trim_matches('/');
    if let Some(solana_action) = endpoint.strip_prefix("solana-wallet-standard/") {
        return crate::solana_bridge::handle_request(services, solana_action, headers, body_str);
    }
    if let Err(reply) = validated_browser_origin(headers) {
        return reply;
    }
    if matches!(endpoint, "getVersion" | "getNetwork" | "getHeight" | "getHeaderForHeight" | "health") {
        return dispatch_brc100_request(services, http_method, path, headers, body_str);
    }
    if matches!(endpoint, "appAuthChallenge" | "appAuthVerify") {
        return handle_app_auth_endpoint(services, endpoint, headers, body_str);
    }
    let resolved = match resolve_bridge_caller(services, headers) {
        Ok(r) => r,
        Err(reply) => return reply,
    };
    let origin = resolved.principal_key.clone();
    let caller_host = resolved.caller_host.clone();
    let caller_identity = resolved.identity.clone();
    let Some(owner) = services.active_display_session_summary() else {
        if endpoint == "isAuthenticated" {
            return json_reply(200, json!({ "authenticated": false }));
        }
        services.request_unlock_for_bridge();
        crate::platform::focus_app_window_for_unlock();
        return err_reply(401, "WALLET_LOCKED", "Unlock HandCash first.");
    };
    crate::platform::release_unlock_window_dominance();
    let origin_grant_key = canonical_origin_grant_key(&origin);
    let session_grant_key = format!(
        "{:p}:{}:{}:{}|{}",
        services, owner.identity_key, owner.account_id, owner.generation, origin_grant_key
    );
    let has_session_grant = connection_grants()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(&session_grant_key);
    let mut persisted_app = if !has_session_grant || endpoint == "internalizeAction" {
        services.find_connected_app_by_host(&origin)
    } else {
        None
    };
    let is_in_app_bound = in_app_origin_grants()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(&session_grant_key)
        || persisted_app
            .as_ref()
            .is_some_and(|app| app.origin_bound_in_app);
    // Refuse non-InApp callers for InApp-bound grants without echoing the origin or account.
    // Return `authenticated: false` on `isAuthenticated` to prevent probing which origins exist.
    if is_in_app_bound && transport != TransportClass::InApp {
        if endpoint == "isAuthenticated" {
            return json_reply(200, json!({ "authenticated": false }));
        }
        return err_reply(
            403,
            "ORIGIN_BOUND_IN_APP",
            "Origin is bound to an in-app session.",
        );
    }
    let connected = has_session_grant || persisted_app.is_some();
    if endpoint == "isAuthenticated" {
        return json_reply(200, json!({ "authenticated": connected }));
    }
    let body_val: Value = if body_str.trim().is_empty() {
        json!({})
    } else {
        match serde_json::from_str(body_str) {
            Ok(v) => v,
            Err(_) => return err_reply(400, "INVALID_JSON", "Invalid JSON body."),
        }
    };
    if !connected {
        let monthly_cap = if endpoint == "solana:connect" {
            None
        } else {
            fetch_app_spending_authorization(services, &origin)
        };
        let outcome = request_consent_with_cap(services, &origin, "waitForAuthentication", &body_val, false, monthly_cap.clone());
        if !outcome.approved {
            services.record_wallet_event(
                &owner,
                Some(&origin),
                "connect-deny",
                &format!("Denied {}", app_display_name(&origin)),
                None,
            );
            return err_reply(403, "PERMISSION_DENIED", "Connection was not approved.");
        }
        // Never persist or grant a late approval onto a different account/session.
        if !services.active_display_session_summary().is_some_and(|now| {
            now.identity_key == owner.identity_key
                && now.account_id == owner.account_id
                && now.generation == owner.generation
        }) {
            return err_reply(403, "SESSION_CHANGED", "Wallet session changed during approval.");
        }
        let duration = outcome.grant_duration.as_deref().unwrap_or("month");
        if duration == "session" {
            connection_grants()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(session_grant_key.clone());
        } else {
            let now = crate::state::now_ms();
            let record = crate::state::ConnectedAppRecord {
                origin: origin.clone(),
                name: app_display_name(&origin),
                connected_at: now,
                accept_incoming_funds: Some(true),
                expires_at: grant_expiry_ms(duration, now),
                origin_bound_in_app: transport == TransportClass::InApp,
            };
            let _ = services.save_connected_app(record.clone());
            persisted_app = Some(record);
        }
        if transport == TransportClass::InApp {
            in_app_origin_grants()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(session_grant_key.clone());
        }
        // Connect explicitly grants CONNECT_GRANTED_SCOPES (including public identity key),
        // so avoid double-prompting on getPublicKey(identityKey: true) right after connect
        // unless the caller specifically requested pairwise scope or Solana connect.
        let requested_pairwise_identity = endpoint == "getPublicKey"
            && body_val
                .get("identityKey")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            && matches!(
                resolve_requested_identity_scope(&body_val, headers),
                Ok(Some("pairwise"))
            );
        if endpoint != "solana:connect" && !requested_pairwise_identity {
            identity_key_grants()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(session_grant_key.clone());
        }
        services.record_wallet_event(
            &owner,
            Some(&origin),
            "connect",
            &format!("Connected {}", app_display_name(&origin)),
            None,
        );
        if let Some(cap) = monthly_cap {
            services.set_spending_authorization_grant(&origin, cap.amount_sats, &cap.label);
        }
    }
    if let Some(refusal_reply) = pre_dispatch_refusal(services, &owner, &origin, &caller_host, caller_identity.as_ref(), endpoint, &body_val) {
        return refusal_reply;
    }
    // #74: Validate identityScope and prompt once per origin before disclosing the account identity key.
    if endpoint == "getPublicKey"
        && body_val
            .get("identityKey")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    {
        let scope = match resolve_requested_identity_scope(&body_val, headers) {
            Ok(s) => s,
            Err(reply) => return reply,
        };
        if scope != Some("pairwise") {
            let already_granted = identity_key_grants()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&session_grant_key);
            if !already_granted {
                let outcome = request_consent(services, &origin, "getPublicKey", &body_val, true);
                if !outcome.approved {
                    services.record_wallet_event(
                        &owner,
                        Some(&origin),
                        "deny",
                        &action_activity_note("getPublicKey", &body_val),
                        None,
                    );
                    return err_reply(
                        403,
                        "IDENTITY_KEY_DENIED",
                        "Account identity key disclosure was not approved. Pass identityScope: 'pairwise' for an unlinkable key.",
                    );
                }
                // Never record an identity-key grant if the active account/session changed during approval.
                if !services.active_display_session_summary().is_some_and(|now| {
                    now.identity_key == owner.identity_key
                        && now.account_id == owner.account_id
                        && now.generation == owner.generation
                }) {
                    return err_reply(
                        403,
                        "SESSION_CHANGED",
                        "Wallet session changed during approval.",
                    );
                }
                identity_key_grants()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(session_grant_key.clone());
            }
        }
    }
    // Auto-accept receive applies ONLY to persisted apps explicitly opted into
    // `accept_incoming_funds` AND strictly when every output uses `wallet payment`
    // (never session-only grants and never `basket insertion` or unknown protocols).
    let auto_accept_receive = endpoint == "internalizeAction"
        && persisted_app
            .as_ref()
            .and_then(|a| a.accept_incoming_funds)
            .unwrap_or(false)
        && is_wallet_payment_only_internalize(&body_val);
    let mut spend_guard = OriginSpendGuard::new(
        services,
        try_reserve_auto_pay_budget(services, &origin, endpoint, &body_val),
    );
    let auto_pay_allowed = spend_guard.is_active();
    // For signAction, always build the consent prompt strictly from the persisted draft
    // (never trust incoming body outputs/description which an app can tamper with).
    let (sign_action_prompt_body, sign_action_draft_sats) = if endpoint == "signAction" {
        let Some((draft_body, draft_sats)) =
            sign_action_prompt_body_from_draft(&body_val, &owner, &origin)
        else {
            return err_reply(404, "UNKNOWN_REFERENCE", "Unknown signableTransaction reference.");
        };
        (Some(draft_body), draft_sats)
    } else {
        (None, 0)
    };
    let prompt_body_ref = sign_action_prompt_body.as_ref().unwrap_or(&body_val);
    // BRC-164 / BRC-165 view gates for protected listOutputs baskets (1sat, BNT, IPT).
    let mut list_outputs_gate_checked = false;
    if endpoint == "listOutputs" {
        if let Some((denial_code, denial_msg)) = protected_list_outputs_view_gate(&body_val) {
            list_outputs_gate_checked = true;
            let outcome = request_consent(services, &origin, endpoint, &body_val, true);
            if !outcome.approved {
                services.record_wallet_event(
                    &owner,
                    Some(&origin),
                    "deny",
                    &action_activity_note(endpoint, &body_val),
                    None,
                );
                return err_reply(403, denial_code, denial_msg);
            }
        }
    }
    // completeHandCashImport owns its own Packet F review (decrypt-first, TTL-bounded,
    // wallet-authored prompt, ImportWriteGrantMachine) inside complete_handcash_import.
    // issueHandle owns its own scope-checked, single-use TTL grant prompt inside issue_handle_certificate.
    if sensitive_method(endpoint)
        && !list_outputs_gate_checked
        && !auto_accept_receive
        && !auto_pay_allowed
        && endpoint != "completeHandCashImport"
        && endpoint != "issueHandle"
    {
        let outcome = request_consent(services, &origin, endpoint, prompt_body_ref, true);
        if !outcome.approved {
            services.record_wallet_event(
                &owner,
                Some(&origin),
                "deny",
                &action_activity_note(endpoint, prompt_body_ref),
                None,
            );
            return err_reply(403, "PERMISSION_DENIED", "Action was not approved.");
        }
    }
    // Never apply a late approval to another account or a newly unlocked session.
    if !services.active_display_session_summary().is_some_and(|now| {
        now.identity_key == owner.identity_key
            && now.account_id == owner.account_id
            && now.generation == owner.generation
    }) {
        return err_reply(403, "SESSION_CHANGED", "Wallet session changed during approval.");
    }
    let reply = dispatch_brc100_request_with_caller(
        services,
        http_method,
        path,
        headers,
        body_str,
        Some(&resolved),
    );
    if reply.status == 200 {
        if spend_guard.is_active() {
            spend_guard.commit();
        } else {
            let interactive_sats = match endpoint {
                "createAction" => {
                    let sign_and_process = body_val
                        .get("options")
                        .and_then(|o| o.get("signAndProcess"))
                        .and_then(Value::as_bool)
                        .unwrap_or(true);
                    if sign_and_process {
                        body_val
                            .get("outputs")
                            .and_then(Value::as_array)
                            .map(|outs| {
                                outs.iter()
                                    .filter_map(|o| o.get("satoshis").and_then(Value::as_u64))
                                    .fold(0u64, u64::saturating_add)
                            })
                            .unwrap_or(0)
                    } else {
                        0
                    }
                }
                "signAction" => sign_action_draft_sats,
                "sendCoins" | "withdrawLtc" | "sendArcUsd" => {
                    payment_cost_sats(services, endpoint, &body_val).unwrap_or(0)
                }
                _ => 0,
            };
            if interactive_sats > 0 {
                record_origin_spend(services, &origin, interactive_sats, endpoint);
            }
        }
    }
    if reply.status == 200
        && sensitive_method(endpoint)
        && !records_own_activity_on_success(endpoint, &body_val)
    {
        services.record_wallet_event(
            &owner,
            Some(&origin),
            endpoint,
            &action_activity_note(endpoint, prompt_body_ref),
            None,
        );
    }
    reply
}

/// True only when an `internalizeAction` payload has at least one output and every output
/// uses the verified `wallet payment` protocol (never `basket insertion` or unknown protocols).
fn is_wallet_payment_only_internalize(body: &Value) -> bool {
    let Some(outputs) = body.get("outputs").and_then(Value::as_array) else {
        return false;
    };
    !outputs.is_empty()
        && outputs
            .iter()
            .all(|o| o.get("protocol").and_then(Value::as_str) == Some("wallet payment"))
}

/// Canonical permission-grant key preserving scheme (`http://` vs `https://`) and
/// non-web `originator:` namespace so neither scheme downgrades nor unauthenticated
/// `Originator` headers can reuse a browser `Origin` grant.
pub fn canonical_origin_grant_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if crate::app_identity_auth::is_app_principal_key(trimmed) {
        return trimmed.to_ascii_lowercase();
    }
    let (prefix, inner) = if let Some(rest) = trimmed.strip_prefix("originator:") {
        ("originator:", rest.trim())
    } else {
        ("", trimmed)
    };
    if let Ok(url) = reqwest::Url::parse(inner) {
        let serialized = match url.scheme() {
            "chrome-extension" | "moz-extension" | "safari-web-extension" => {
                if let Some(host) = url.host_str() {
                    format!("{}://{}", url.scheme(), host.to_ascii_lowercase())
                } else {
                    inner.to_ascii_lowercase()
                }
            }
            _ => {
                let origin = url.origin().ascii_serialization();
                if origin != "null" {
                    origin.to_ascii_lowercase()
                } else {
                    inner.to_ascii_lowercase()
                }
            }
        };
        return format!("{prefix}{serialized}");
    }
    // Legacy bare-host stored record: bind to https:// so plaintext http:// never matches it.
    let host = inner
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .split('/')
        .next()
        .unwrap_or(inner)
        .to_ascii_lowercase();
    format!("{prefix}https://{host}")
}

/// Normalize an origin URL or bare host to a lowercase host[:port] key (1:1 with `normalizeAppHost`).
pub fn normalize_origin_host(raw: &str) -> String {
    let trimmed = raw.trim();
    if crate::app_identity_auth::is_app_principal_key(trimmed) {
        return trimmed.to_ascii_lowercase();
    }
    let inner = trimmed.strip_prefix("originator:").unwrap_or(trimmed).trim();
    if let Ok(url) = reqwest::Url::parse(inner) {
        if let Some(host) = url.host_str() {
            let h = host.to_ascii_lowercase();
            return match url.port() {
                Some(p) => format!("{h}:{p}"),
                None => h,
            };
        }
    }
    inner
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .split('/')
        .next()
        .unwrap_or(inner)
        .to_ascii_lowercase()
}

pub(crate) fn app_display_name(origin: &str) -> String {
    if let Some(app_key) = crate::app_identity_auth::parse_app_principal_key(origin) {
        if let Some((name, trusted)) = crate::app_identity_auth::lookup_remembered_app_name(origin) {
            let folded: String = name
                .to_ascii_lowercase()
                .replace('4', "a")
                .replace('5', "s")
                .chars()
                .filter(|c| c.is_ascii_alphabetic())
                .collect();
            if trusted || !folded.contains("handcash") {
                return name;
            }
        }
        return format!("App {}…{}", &app_key[..8], &app_key[app_key.len() - 6..]);
    }
    let host = normalize_origin_host(origin);
    host.strip_prefix("www.").unwrap_or(&host).to_string()
}

#[derive(Clone, Debug)]
struct ResolvedBridgeCaller {
    principal_key: String,
    caller_host: String,
    identity: Option<crate::app_identity_auth::VerifiedAppIdentity>,
}

fn validated_browser_origin(headers: &HashMap<String, String>) -> Result<Option<String>, BridgeReply> {
    let raw_origin = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("origin"))
        .map(|(_, v)| v.trim())
        .filter(|v| !v.is_empty());
    let Some(raw) = raw_origin else {
        return Ok(None);
    };
    if raw.eq_ignore_ascii_case("null") || raw.ends_with('/') {
        return Err(err_reply(403, "INVALID_ORIGIN", "A valid caller origin is required."));
    }
    let Ok(url) = reqwest::Url::parse(raw) else {
        return Err(err_reply(403, "INVALID_ORIGIN", "A valid caller origin is required."));
    };
    let Some(host) = url.host_str() else {
        return Err(err_reply(403, "INVALID_ORIGIN", "A valid caller origin is required."));
    };
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(err_reply(403, "INVALID_ORIGIN", "A valid caller origin is required."));
    }
    match url.scheme() {
        "https" if url.path() == "/" => {
            Ok(Some(url.origin().ascii_serialization().to_ascii_lowercase()))
        }
        "http" if url.path() == "/" && plaintext_host_allowed(host) => {
            Ok(Some(url.origin().ascii_serialization().to_ascii_lowercase()))
        }
        "chrome-extension" | "moz-extension" | "safari-web-extension"
            if url.path().is_empty() && url.port().is_none() && !host.is_empty() =>
        {
            Ok(Some(format!("{}://{}", url.scheme(), host.to_ascii_lowercase())))
        }
        _ => Err(err_reply(403, "INVALID_ORIGIN", "A valid caller origin is required.")),
    }
}

fn resolve_bridge_caller(
    services: &AppServices,
    headers: &HashMap<String, String>,
) -> Result<ResolvedBridgeCaller, BridgeReply> {
    let browser_origin = validated_browser_origin(headers)?;
    let transport_origin = request_origin(headers);
    match crate::app_identity_auth::verify_bridge_app_identity_headers(
        Some(services),
        headers,
        browser_origin.as_deref(),
    ) {
        crate::app_identity_auth::AppIdentityResolution::Refuse { code, description, .. } => {
            Err(err_reply(403, code, description))
        }
        crate::app_identity_auth::AppIdentityResolution::Verified(identity) => {
            let caller_host = transport_origin.unwrap_or_else(|| identity.principal_key.clone());
            Ok(ResolvedBridgeCaller {
                principal_key: identity.principal_key.clone(),
                caller_host,
                identity: Some(identity),
            })
        }
        crate::app_identity_auth::AppIdentityResolution::None => {
            let Some(origin) = transport_origin else {
                return Err(err_reply(403, "INVALID_ORIGIN", "A valid caller origin is required."));
            };
            Ok(ResolvedBridgeCaller {
                principal_key: origin.clone(),
                caller_host: origin,
                identity: None,
            })
        }
    }
}

fn handle_app_auth_endpoint(
    services: &AppServices,
    endpoint: &str,
    headers: &HashMap<String, String>,
    body_str: &str,
) -> BridgeReply {
    let browser_origin = match validated_browser_origin(headers) {
        Ok(o) => o,
        Err(reply) => return reply,
    };
    if endpoint == "appAuthChallenge" {
        let (challenge, expires_at) = crate::app_identity_auth::issue_app_auth_challenge(
            browser_origin.as_deref(),
            crate::state::now_ms(),
        );
        return json_reply(
            200,
            json!({
                "challenge": challenge,
                "expiresAt": expires_at,
                "sessionHeader": "X-HandCash-App-Session",
            }),
        );
    }
    let body: Value = if body_str.trim().is_empty() {
        json!({})
    } else {
        match serde_json::from_str(body_str) {
            Ok(v) => v,
            Err(e) => return err_reply(400, "INVALID_JSON", &format!("Invalid JSON body: {e}")),
        }
    };
    let challenge = body.get("challenge").and_then(Value::as_str).unwrap_or_default();
    let app_key = body.get("appKey").and_then(Value::as_str).unwrap_or_default();
    let signature = body.get("signature").and_then(Value::as_str).unwrap_or_default();
    let cert = body.get("cert").filter(|v| !v.is_null());
    let name = body.get("name").and_then(Value::as_str);
    match crate::app_identity_auth::verify_app_auth_handshake(
        Some(services),
        challenge,
        app_key,
        signature,
        cert,
        name,
        browser_origin.as_deref(),
        crate::state::now_ms(),
        None,
    ) {
        Ok((session_token, expires_at, identity)) => {
            let mut out = json!({
                "sessionToken": session_token,
                "appKey": identity.app_key,
                "principalKey": identity.principal_key,
                "expiresAt": expires_at,
                "tier": identity.tier.as_str(),
                "capabilities": identity.capabilities,
            });
            if let (Some(n), Some(obj)) = (identity.name, out.as_object_mut()) {
                obj.insert("name".into(), json!(n));
            }
            json_reply(200, out)
        }
        Err((code, _reason, description)) => err_reply(403, code, description),
    }
}

fn plaintext_host_allowed(hostname: &str) -> bool {
    handcash_shell::bridge_protocol::is_loopback_origin_host(hostname)
}

fn grant_expiry_ms(duration: &str, now_ms: i64) -> Option<i64> {
    const DAY_MS: i64 = 24 * 60 * 60 * 1000;
    match duration {
        "day" | "1d" => Some(now_ms.saturating_add(DAY_MS)),
        "week" | "7d" => Some(now_ms.saturating_add(7 * DAY_MS)),
        "month" | "30d" => Some(now_ms.saturating_add(30 * DAY_MS)),
        "forever" | "open" => None,
        _ => Some(now_ms.saturating_add(30 * DAY_MS)),
    }
}

/// 1:1 with `resolveBridgeCaller` in `src/wallet/bridgeOrigin.ts`.
pub(crate) fn request_origin(headers: &HashMap<String, String>) -> Option<String> {
    let header = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.trim())
            .filter(|v| !v.is_empty())
    };
    // Browser Origin wins over self-declared Originator; an invalid Origin never falls back.
    if let Some(raw_origin) = header("origin") {
        if raw_origin.eq_ignore_ascii_case("null") {
            return None;
        }
        let url = reqwest::Url::parse(raw_origin).ok()?;
        let host = url.host_str()?;
        if !url.username().is_empty() || url.password().is_some()
            || url.path() != "/" || url.query().is_some() || url.fragment().is_some()
        {
            return None;
        }
        return match url.scheme() {
            "https" => Some(url.origin().ascii_serialization()),
            "http" if plaintext_host_allowed(host) => Some(url.origin().ascii_serialization()),
            "chrome-extension" | "moz-extension" | "safari-web-extension" => {
                Some(format!("{}://{host}", url.scheme()))
            }
            _ => None,
        };
    }
    let raw_originator = header("originator")?;
    let candidate = if raw_originator.contains("://") {
        raw_originator.to_string()
    } else {
        format!("https://{raw_originator}")
    };
    let url = reqwest::Url::parse(&candidate).ok()?;
    let host = url.host_str()?;
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    // Non-web callers declaring `Originator` without browser `Origin` are namespaced
    // under `originator:` so they can never inherit a browser `Origin` grant.
    match url.scheme() {
        "https" => Some(format!("originator:{}", url.origin().ascii_serialization())),
        "http" if plaintext_host_allowed(host) => {
            Some(format!("originator:{}", url.origin().ascii_serialization()))
        }
        _ => None,
    }
}

fn sensitive_method(method: &str) -> bool {
    // Only explicitly connected low-sensitivity reads and migration handshakes are silent.
    // Sensitive wallet reads (`getBalance`, `listActions`, `listCertificates`, `discoverBy*`)
    // and all writes/signing methods require interactive consent; new methods fail closed.
    !matches!(method, "waitForAuthentication" | "getPublicKey"
        | "listBntAssets" | "listCountersignedAssets" | "listDirectOffers"
        | "listAssetProfiles" | "getCoinAddress" | "getLtcDepositAddress" | "getArcUsdAddress"
        | "planArcUsdcFractionalize" | "planArcUsdcRedeem"
        | "listArcUsdcWrapClaims" | "getArcUsdcWrapSpendable"
        | "verifyHmac" | "verifySignature"
        | "verifyMarketListingProvenance" | "getMarketListingStatus"
        | "getMarketSettlementReceipt"
        | "markMarketListingPublished" | "markMarketListingPublishFailed"
        | "getLegacyAddress" | "listMigrationTxids" | "openKeyRecovery" | "beginHandCashImport"
        | "getClaimedCloudHandle")
}

/// True when the endpoint's own handler records a richer tx/item/BNT/market Activity row on 200.
fn records_own_activity_on_success(endpoint: &str, body: &Value) -> bool {
    match endpoint {
        "createAction" => body
            .get("options")
            .and_then(|o| o.get("signAndProcess"))
            .and_then(Value::as_bool)
            .unwrap_or(true),
        "signAction"
        | "internalizeAction"
        | "sendCoins"
        | "withdrawLtc"
        | "sendArcUsd"
        | "executeArcUsdcFractionalize"
        | "executeArcUsdcRedeem"
        | "issueBntAsset"
        | "issueCountersignedAsset"
        | "mintBntAsset"
        | "transferBntAsset"
        | "transferCountersignedAsset"
        | "retireCountersignedAsset"
        | "createMarketListingAdvert"
        | "createCancelMarketListingAdvert"
        | "purchaseMarketListing"
        | "createDirectOffer"
        | "buyDirectOffer"
        | "cancelDirectOffer"
        | "collectDirectOfferProceeds" => true,
        _ => false,
    }
}

/// Secret-free human summary for an authorized or denied BRC-100 action in Activity.
fn coin_label_from_chain(chain: Option<&str>) -> &'static str {
    match chain.map(|c| c.trim().to_ascii_lowercase()).as_deref() {
        Some("ltc" | "litecoin") => "Litecoin",
        Some("bch" | "bitcoin cash") => "Bitcoin Cash",
        Some("btc" | "bitcoin") => "Bitcoin",
        Some("doge" | "dogecoin") => "Dogecoin",
        Some("sol" | "solana") => "Solana",
        Some("bsv") => "BSV",
        _ => "coin",
    }
}

/// Human-readable title, summary, and scope lines for BRC-100 `listOutputs` requests.
/// Never surfaces raw protocol terms like "listOutputs", "outputs", or "p 1sat all".
fn describe_list_outputs_scope(body: &Value) -> (String, String, Vec<String>) {
    let raw_basket = body
        .get("basket")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let lower = raw_basket.to_ascii_lowercase();
    let tags: Vec<String> = body
        .get("tags")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();

    let tagged = |prefix: &str| -> Vec<String> {
        tags.iter()
            .filter_map(|t| {
                let l = t.to_ascii_lowercase();
                if l.starts_with(prefix) {
                    let val = t[prefix.len()..].trim();
                    if !val.is_empty() {
                        return Some(val.to_string());
                    }
                }
                None
            })
            .collect()
    };

    let is_ordinals = lower == "1sat" || lower == "p 1sat" || lower.starts_with("p 1sat ");
    let is_compact_items = lower == "bntnft"
        || lower == "p bntnft"
        || lower.starts_with("p bntnft ")
        || lower == "iptnft"
        || lower == "p iptnft"
        || lower.starts_with("p iptnft ");
    let is_tokens = matches!(lower.as_str(), "tokens" | "bnt" | "bntft" | "iptft")
        || lower.starts_with("p bntft")
        || lower.starts_with("p iptft")
        || lower == "p bnt"
        || lower == "p ipt";

    if is_ordinals || is_compact_items {
        let scope_word = lower
            .strip_prefix("p ")
            .and_then(|rest| rest.split_whitespace().nth(1))
            .unwrap_or("all");
        let collections = tagged("collection:");
        let apps = tagged("app:");
        let creators = tagged("creator:");
        let ids = tagged("id:");
        let mut details = Vec::new();
        let summary = if scope_word == "collection" || !collections.is_empty() {
            details.push("Scope: Specific collections".to_string());
            for c in collections.iter().take(4) {
                details.push(format!("Collection: {c}"));
            }
            "See Ordinals from specific collections in your wallet".to_string()
        } else if scope_word == "app" || !apps.is_empty() {
            details.push("Scope: Specific apps".to_string());
            for a in apps.iter().take(4) {
                details.push(format!("App: {a}"));
            }
            "See Ordinals from specific apps in your wallet".to_string()
        } else if scope_word == "creator" || !creators.is_empty() {
            details.push("Scope: Specific creators".to_string());
            for c in creators.iter().take(4) {
                details.push(format!("Creator: {c}"));
            }
            "See Ordinals from specific creators in your wallet".to_string()
        } else if scope_word == "id" || !ids.is_empty() {
            details.push("Scope: Specific Ordinals".to_string());
            for id in ids.iter().take(4) {
                details.push(format!("Item: {id}"));
            }
            "See specific Ordinals in your wallet".to_string()
        } else {
            details.push("Scope: All Ordinals (all collections and creators)".to_string());
            "See all Ordinals in your wallet".to_string()
        };
        details.push("Read-only — cannot spend or transfer".to_string());
        return ("View Ordinals".to_string(), summary, details);
    }

    if is_tokens {
        let token_ids = tagged("token:");
        let ids = tagged("id:");
        let mut details = Vec::new();
        let summary = if !token_ids.is_empty() || !ids.is_empty() {
            details.push("Scope: Specific tokens".to_string());
            for t in token_ids.iter().chain(ids.iter()).take(4) {
                details.push(format!("Token: {t}"));
            }
            "See specific token balances in your wallet".to_string()
        } else {
            details.push("Scope: All tokens".to_string());
            "See all token balances in your wallet".to_string()
        };
        details.push("Read-only — cannot spend or transfer".to_string());
        return ("View tokens".to_string(), summary, details);
    }

    let label = if raw_basket.is_empty() { "wallet items" } else { raw_basket };
    (format!("View {label}"), format!("See {label} in your wallet"), vec![format!("Scope: {label}"), "Read-only — cannot spend or transfer".to_string()])
}

fn action_activity_note(method: &str, body: &Value) -> String {
    let desc = body
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let proto_name = body
        .get("protocolID")
        .and_then(Value::as_array)
        .and_then(|a| a.get(1))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match method {
        "createAction" => desc.unwrap_or("Create transaction").to_string(),
        "signAction" => desc.unwrap_or("Sign transaction").to_string(),
        "abortAction" => "Abort transaction".to_string(),
        "internalizeAction" => desc.unwrap_or("Accept incoming funds").to_string(),
        "createSignature" => match proto_name {
            Some(p) => format!("Sign data ({p})"),
            None => "Sign data".to_string(),
        },
        "createHmac" => match proto_name {
            Some(p) => format!("Create HMAC ({p})"),
            None => "Create HMAC".to_string(),
        },
        "encrypt" => match proto_name {
            Some(p) => format!("Encrypt data ({p})"),
            None => "Encrypt data".to_string(),
        },
        "decrypt" => match proto_name {
            Some(p) => format!("Decrypt data ({p})"),
            None => "Decrypt data".to_string(),
        },
        "acquireCertificate" => "Acquire certificate".to_string(),
        "proveCertificate" => "Prove certificate".to_string(),
        "relinquishCertificate" => "Release certificate".to_string(),
        "getBalance" => "View BSV balance".to_string(),
        "getPublicKey" => "Share identity key".to_string(),
        "listActions" => "View activity history".to_string(),
        "listCertificates" => "View certificates".to_string(),
        "discoverByIdentityKey" | "discoverByAttributes" => "Discover identity certificates".to_string(),
        "revealCounterpartyKeyLinkage" | "revealSpecificKeyLinkage" => "Reveal key linkage".to_string(),
        "listOutputs" => describe_list_outputs_scope(body).0,
        "relinquishOutput" => "Release item".to_string(),
        "createMarketPurchaseIntent" => "Sign purchase intent".to_string(),
        "createCancelMarketListingAdvert" => "Cancel market listing".to_string(),
        "createDirectOffer" => "Create direct offer".to_string(),
        "buyDirectOffer" => "Buy direct offer".to_string(),
        "cancelDirectOffer" => "Cancel direct offer".to_string(),
        "collectDirectOfferProceeds" => "Collect direct offer proceeds".to_string(),
        "completeHandCashImport" => "Import encrypted HandCash legacy keys".to_string(),
        "claimCloudHandle" => "Claim HandCash handle".to_string(),
        "clearClaimedCloudHandle" => "Clear claimed handle".to_string(),
        "issueHandle" => "Issue handle certificate".to_string(),
        "createAdminIdentityProof" => "Open transaction operations".to_string(),
        "createAdminRequestSignature" => "Sign admin request".to_string(),
        "listCoins" => format!("View {} balance", coin_label_from_chain(body.get("chain").and_then(Value::as_str))),
        "listLtcDeposits" => "View Litecoin balance".to_string(),
        "listArcUsd" => "View USDC balance".to_string(),
        "sendCoins" => format!("Send {} payment", coin_label_from_chain(body.get("chain").and_then(Value::as_str))),
        "withdrawLtc" => "Withdraw Litecoin".to_string(),
        "sendArcUsd" => "Send Arc USDC".to_string(),
        "executeArcUsdcFractionalize" => "Wrap Arc USDC".to_string(),
        "executeArcUsdcRedeem" => "Redeem Arc USDC".to_string(),
        _ => desc.map(ToString::to_string).unwrap_or_else(|| format!("Approved {method}")),
    }
}

fn is_holding_guarded_method(endpoint: &str) -> bool {
    matches!(
        endpoint,
        "createAction"
            | "signAction"
            | "createSignature"
            | "createHmac"
            | "encrypt"
            | "decrypt"
            | "internalizeAction"
            | "relinquishOutput"
            | "sendCoins"
            | "withdrawLtc"
            | "sendArcUsd"
            | "executeArcUsdcFractionalize"
            | "executeArcUsdcRedeem"
            | "issueBntAsset"
            | "issueCountersignedAsset"
            | "mintBntAsset"
            | "transferBntAsset"
            | "transferCountersignedAsset"
            | "retireCountersignedAsset"
            | "renewCountersignedBeacon"
            | "releaseCountersignedBeacon"
            | "claimReleasedIptAsset"
            | "purchaseMarketListing"
            | "createDirectOffer"
            | "buyDirectOffer"
            | "cancelDirectOffer"
            | "collectDirectOfferProceeds"
            | "issueHandle"
            | "claimCloudHandle"
            | "createAdminIdentityProof"
            | "createAdminRequestSignature"
            | "revealCounterpartyKeyLinkage"
            | "revealSpecificKeyLinkage"
    )
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct OriginSpendEntry {
    id: String,
    at_ms: i64,
    sats: u64,
    method: String,
}

#[derive(Clone, Debug)]
struct OriginSpendReservation {
    id: String,
    scope_key: String,
    origin_key: String,
    sats: u64,
    at_ms: i64,
    method: String,
}

#[derive(Default)]
struct OriginSpendRuntime {
    next_id: u64,
    in_flight: Vec<OriginSpendReservation>,
}

fn origin_spend_runtime() -> &'static Mutex<OriginSpendRuntime> {
    static RUNTIME: OnceLock<Mutex<OriginSpendRuntime>> = OnceLock::new();
    RUNTIME.get_or_init(Default::default)
}

struct OriginSpendGuard<'a> {
    services: &'a AppServices,
    reservation: Option<OriginSpendReservation>,
}

impl<'a> OriginSpendGuard<'a> {
    fn new(services: &'a AppServices, reservation: Option<OriginSpendReservation>) -> Self {
        Self { services, reservation }
    }

    fn is_active(&self) -> bool {
        self.reservation.is_some()
    }

    fn commit(&mut self) {
        if let Some(res) = self.reservation.take() {
            commit_origin_spend_reservation(self.services, res);
        }
    }
}

impl Drop for OriginSpendGuard<'_> {
    fn drop(&mut self) {
        if let Some(res) = self.reservation.take() {
            release_origin_spend_reservation(&res.id);
        }
    }
}

fn origin_spend_ledger_key(services: &AppServices) -> Option<String> {
    let s = services.current_session_summary()?;
    Some(format!(
        "handcash.brc100.originSpendLedger.v1:{}:{}",
        s.chain,
        s.identity_key.trim().to_ascii_lowercase()
    ))
}

fn read_origin_spend_ledger(
    services: &AppServices,
    scope_key: &str,
) -> HashMap<String, Vec<OriginSpendEntry>> {
    services
        .durable
        .get(scope_key)
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn spent_sats_locked(
    services: &AppServices,
    runtime: &OriginSpendRuntime,
    scope_key: &str,
    canon: &str,
    since_ms: i64,
) -> u64 {
    let ledger = read_origin_spend_ledger(services, scope_key);
    let durable_sum: u64 = ledger
        .get(canon)
        .map(|entries| {
            entries
                .iter()
                .filter(|e| e.at_ms >= since_ms)
                .fold(0u64, |acc, e| acc.saturating_add(e.sats))
        })
        .unwrap_or(0);
    let in_flight_sum: u64 = runtime
        .in_flight
        .iter()
        .filter(|r| r.scope_key == scope_key && r.origin_key == canon && r.at_ms >= since_ms)
        .fold(0u64, |acc, r| acc.saturating_add(r.sats));
    durable_sum.saturating_add(in_flight_sum)
}

fn budget_allows_locked(
    services: &AppServices,
    runtime: &OriginSpendRuntime,
    scope_key: &str,
    origin: &str,
    canon: &str,
    cost_sats: u64,
    now: i64,
) -> bool {
    if cost_sats == 0 {
        return false;
    }
    // 1. Check user-configured Auto-pay budget (USD window -> sats via live BSV price).
    if let Some(ap) = services.get_auto_pay_settings(origin) {
        if ap.enabled && ap.max_usd.is_finite() && ap.max_usd > 0.0 && ap.window_hours >= 1 {
            if let Some(bsv_usd) = services
                .current_market_board()
                .price_usd(crate::machines::MarketCoin::Bsv)
                .filter(|p| p.is_finite() && *p > 0.0)
            {
                let cap_sats = ((ap.max_usd / bsv_usd) * 100_000_000.0).floor().max(0.0) as u64;
                let since = now.saturating_sub(i64::from(ap.window_hours.clamp(1, 744)) * 3_600_000);
                let spent = spent_sats_locked(services, runtime, scope_key, canon, since);
                if spent.saturating_add(cost_sats) <= cap_sats {
                    return true;
                }
            }
        }
    }
    // 2. Check BRC-73/116 monthly spendingAuthorization grant (UTC calendar month).
    if let Some((grant_sats, _desc, _granted_at)) = services.get_spending_authorization_grant(origin) {
        let since_month = utc_calendar_month_start_ms(now);
        let spent = spent_sats_locked(services, runtime, scope_key, canon, since_month);
        if spent.saturating_add(cost_sats) <= grant_sats {
            return true;
        }
    }
    false
}

pub(crate) fn get_origin_spent_sats_since(
    services: &AppServices,
    origin: &str,
    since_ms: i64,
) -> u64 {
    let canon = canonical_origin_grant_key(origin);
    if canon.is_empty() {
        return 0;
    }
    let Some(scope_key) = origin_spend_ledger_key(services) else {
        return 0;
    };
    let runtime = origin_spend_runtime().lock().unwrap_or_else(|e| e.into_inner());
    spent_sats_locked(services, &runtime, &scope_key, &canon, since_ms)
}

fn commit_origin_spend_reservation(services: &AppServices, reservation: OriginSpendReservation) {
    let mut runtime = origin_spend_runtime().lock().unwrap_or_else(|e| e.into_inner());
    runtime.in_flight.retain(|r| r.id != reservation.id);
    let mut ledger = read_origin_spend_ledger(services, &reservation.scope_key);
    let cutoff = crate::state::now_ms().saturating_sub(31i64 * 24 * 3_600_000);
    let entries = ledger.entry(reservation.origin_key.clone()).or_default();
    entries.retain(|e| e.at_ms >= cutoff);
    entries.push(OriginSpendEntry {
        id: reservation.id,
        at_ms: reservation.at_ms,
        sats: reservation.sats,
        method: reservation.method,
    });
    if let Ok(json) = serde_json::to_string(&ledger) {
        let _ = services.durable.set(&reservation.scope_key, &json, false);
    }
}

fn release_origin_spend_reservation(reservation_id: &str) {
    let mut runtime = origin_spend_runtime().lock().unwrap_or_else(|e| e.into_inner());
    runtime.in_flight.retain(|r| r.id != reservation_id);
}

pub(crate) fn record_origin_spend(services: &AppServices, origin: &str, sats: u64, method: &str) {
    if sats == 0 {
        return;
    }
    let Some(scope_key) = origin_spend_ledger_key(services) else { return; };
    let canon = canonical_origin_grant_key(origin);
    if canon.is_empty() {
        return;
    }
    let now = crate::state::now_ms();
    let mut runtime = origin_spend_runtime().lock().unwrap_or_else(|e| e.into_inner());
    runtime.next_id = runtime.next_id.saturating_add(1);
    let mut ledger = read_origin_spend_ledger(services, &scope_key);
    let cutoff = now.saturating_sub(31i64 * 24 * 3_600_000);
    let entries = ledger.entry(canon).or_default();
    entries.retain(|e| e.at_ms >= cutoff);
    entries.push(OriginSpendEntry {
        id: format!("sp-{}-{}", now, runtime.next_id),
        at_ms: now,
        sats,
        method: method.to_string(),
    });
    if let Ok(json) = serde_json::to_string(&ledger) {
        let _ = services.durable.set(&scope_key, &json, false);
    }
}

/// Purge all auto-pay budgets, BRC-73 spending grants, and spend counters/reservations
/// for `(canonical_origin_with_scheme, active_account)` when an app is disconnected.
pub(crate) fn purge_origin_spending_state(services: &AppServices, origin: &str) {
    let canon = canonical_origin_grant_key(origin);
    if canon.is_empty() {
        return;
    }
    if let Some(scope_key) = origin_spend_ledger_key(services) {
        let mut runtime = origin_spend_runtime().lock().unwrap_or_else(|e| e.into_inner());
        runtime
            .in_flight
            .retain(|r| !(r.scope_key == scope_key && r.origin_key == canon));
        let mut ledger = read_origin_spend_ledger(services, &scope_key);
        if ledger.remove(&canon).is_some() {
            if let Ok(json) = serde_json::to_string(&ledger) {
                let _ = services.durable.set(&scope_key, &json, false);
            }
        }
    }
    // Purge persisted auto-pay setting for (canonical_origin, account) across scoped and legacy keys.
    let ap_keys: Vec<String> = if let Some(s) = services.current_session_summary() {
        let scoped = crate::account_metadata::account_scoped_key(
            crate::state::AUTO_PAY_STORAGE_KEY,
            &s.chain,
            s.account_index,
            &s.identity_key,
        );
        let legacy = format!(
            "{}:{}:{}",
            crate::state::AUTO_PAY_STORAGE_KEY,
            s.chain,
            s.identity_key.trim().to_ascii_lowercase()
        );
        if scoped == legacy {
            vec![scoped]
        } else {
            vec![scoped, legacy]
        }
    } else {
        vec![crate::state::AUTO_PAY_STORAGE_KEY.to_string()]
    };
    for ap_key in ap_keys {
        if let Some(raw) = services.durable.get(&ap_key) {
            if let Ok(mut map) = serde_json::from_str::<HashMap<String, crate::state::AutoPayRecord>>(&raw) {
                if map.remove(&canon).is_some() {
                    if let Ok(json) = serde_json::to_string(&map) {
                        let _ = services.durable.set(&ap_key, &json, false);
                    }
                }
            }
        }
    }
    // Purge persisted BRC-73/116 spendingAuthorization grant for (canonical_origin, account).
    if let Some(s) = services.current_session_summary() {
        let auth_key = format!(
            "handcash.spendingAuthorization.v1:wallet:{}:{}:{}",
            s.chain,
            s.account_index,
            s.identity_key.trim().to_ascii_lowercase()
        );
        if let Some(raw) = services.durable.get(&auth_key) {
            if let Ok(mut map) = serde_json::from_str::<serde_json::Map<String, Value>>(&raw) {
                if map.remove(&canon).is_some() {
                    if let Ok(json) = serde_json::to_string(&map) {
                        let _ = services.durable.set(&auth_key, &json, false);
                    }
                }
            }
        }
    }
}

/// True only when a `createAction` request is a plain cash BSV payment (no inputs, no draft mode,
/// no non-cash baskets/items/tokens, no ord envelopes, no non-P2PKH scripts, no 1-sat item outputs).
fn is_plain_cash_create_action(body: &Value) -> Option<u64> {
    if body
        .get("inputs")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty())
    {
        return None;
    }
    if body
        .get("options")
        .and_then(|o| o.get("signAndProcess"))
        .and_then(Value::as_bool)
        == Some(false)
    {
        return None;
    }
    if let Some(labels) = body.get("labels").and_then(Value::as_array) {
        for lbl in labels.iter().filter_map(Value::as_str) {
            let l = lbl.trim().to_ascii_lowercase();
            if l == "1sat"
                || l == "bnt"
                || l == "ipt"
                || l.starts_with("p 1sat")
                || l.starts_with("p bnt")
                || l.starts_with("p ipt")
                || l.contains("ordinal")
                || l.contains("token")
            {
                return None;
            }
        }
    }
    let outputs = body.get("outputs").and_then(Value::as_array)?;
    if outputs.is_empty() {
        return None;
    }
    let mut total_sats: u64 = 0;
    for out in outputs {
        // Any basket output creates or tracks a non-cash item/token/basket UTXO.
        if out
            .get("basket")
            .and_then(Value::as_str)
            .is_some_and(|b| !b.trim().is_empty())
        {
            return None;
        }
        if out
            .get("customInstructions")
            .and_then(Value::as_str)
            .is_some_and(|c| !c.trim().is_empty())
        {
            return None;
        }
        if out
            .get("tags")
            .and_then(Value::as_array)
            .is_some_and(|t| !t.is_empty())
        {
            return None;
        }
        let sats = out.get("satoshis").and_then(Value::as_u64)?;
        if sats == 0 {
            return None;
        }
        if let Some(script_hex) = out.get("lockingScript").and_then(Value::as_str) {
            let script = decode_hex(script_hex.trim()).ok()?;
            if handcash_bitcoin::ord::has_ord_envelope(&script) {
                return None;
            }
            if handcash_storage::pub_key_hash_hex_from_p2pkh(&script).is_none() {
                return None;
            }
            if sats == 1 {
                return None;
            }
        }
        total_sats = total_sats.checked_add(sats)?;
    }
    if total_sats == 0 {
        return None;
    }
    Some(total_sats)
}

fn payment_cost_sats(services: &AppServices, endpoint: &str, body: &Value) -> Option<u64> {
    match endpoint {
        "createAction" => is_plain_cash_create_action(body),
        "sendCoins" => {
            let coin = crate::coin_wallet::parse_brc213_chain(body.get("chain").and_then(Value::as_str)).ok()?;
            let units = body
                .get("amount")
                .and_then(|v| v.as_u64().map(u128::from).or_else(|| v.as_str().and_then(|s| s.trim().parse::<u128>().ok())))?;
            if units == 0 {
                return None;
            }
            crate::coin_wallet::coin_spend_sats_equivalent(services, coin, units).filter(|&s| s > 0)
        }
        "withdrawLtc" => {
            let units = body
                .get("litoshi")
                .or_else(|| body.get("amount"))
                .and_then(|v| v.as_u64().map(u128::from).or_else(|| v.as_str().and_then(|s| s.trim().parse::<u128>().ok())))?;
            if units == 0 {
                return None;
            }
            crate::coin_wallet::coin_spend_sats_equivalent(services, crate::machines::MarketCoin::Ltc, units).filter(|&s| s > 0)
        }
        "sendArcUsd" => {
            let units = body
                .get("amount")
                .or_else(|| body.get("atoms"))
                .and_then(|v| v.as_u64().map(u128::from).or_else(|| v.as_str().and_then(|s| s.trim().parse::<u128>().ok())))?;
            if units == 0 {
                return None;
            }
            crate::coin_wallet::coin_spend_sats_equivalent(services, crate::machines::MarketCoin::ArcUsd, units).filter(|&s| s > 0)
        }
        _ => None,
    }
}

fn try_reserve_auto_pay_budget(
    services: &AppServices,
    origin: &str,
    endpoint: &str,
    body: &Value,
) -> Option<OriginSpendReservation> {
    let cost_sats = payment_cost_sats(services, endpoint, body)?;
    let scope_key = origin_spend_ledger_key(services)?;
    let canon = canonical_origin_grant_key(origin);
    if canon.is_empty() {
        return None;
    }
    let now = crate::state::now_ms();
    let mut runtime = origin_spend_runtime().lock().unwrap_or_else(|e| e.into_inner());
    if !budget_allows_locked(services, &runtime, &scope_key, origin, &canon, cost_sats, now) {
        return None;
    }
    runtime.next_id = runtime.next_id.saturating_add(1);
    let reservation = OriginSpendReservation {
        id: format!("res-{}-{}", now, runtime.next_id),
        scope_key,
        origin_key: canon,
        sats: cost_sats,
        at_ms: now,
        method: endpoint.to_string(),
    };
    runtime.in_flight.push(reservation.clone());
    Some(reservation)
}

#[cfg(test)]
fn try_auto_pay_budget_bypass(
    services: &AppServices,
    origin: &str,
    endpoint: &str,
    body: &Value,
) -> bool {
    let Some(cost_sats) = payment_cost_sats(services, endpoint, body) else {
        return false;
    };
    let Some(scope_key) = origin_spend_ledger_key(services) else {
        return false;
    };
    let canon = canonical_origin_grant_key(origin);
    if canon.is_empty() {
        return false;
    }
    let now = crate::state::now_ms();
    let runtime = origin_spend_runtime().lock().unwrap_or_else(|e| e.into_inner());
    budget_allows_locked(services, &runtime, &scope_key, origin, &canon, cost_sats, now)
}

/// Build a consent prompt JSON body strictly from the persisted `signAction` draft.
/// Never reads `outputs`, `description`, or amounts from the incoming `signAction` request.
fn sign_action_prompt_body_from_draft(
    body: &Value,
    summary: &crate::state::SessionSummary,
    origin: &str,
) -> Option<(Value, u64)> {
    let reference = body.get("reference").and_then(Value::as_str)?;
    let caller_canon = canonical_origin_grant_key(origin);
    let pending = pending_actions().lock().unwrap_or_else(|e| e.into_inner());
    let entry = pending.get(reference)?;
    if entry.signed
        || entry.account_id != summary.account_id
        || entry.generation != summary.generation
    {
        return None;
    }
    if let Some(ref draft_origin) = entry.origin {
        if canonical_origin_grant_key(draft_origin) != caller_canon {
            return None;
        }
    }
    let mut total_sats: u64 = 0;
    let mut outputs_json = Vec::with_capacity(entry.outputs.len());
    for out in &entry.outputs {
        total_sats = total_sats.saturating_add(out.spec.satoshis);
        let has_ord = handcash_bitcoin::ord::has_ord_envelope(&out.spec.locking_script);
        let mut obj = serde_json::Map::new();
        obj.insert("satoshis".into(), json!(out.spec.satoshis));
        if let Some(ref b) = out.basket {
            obj.insert("basket".into(), json!(b));
        }
        if has_ord {
            obj.insert("hasOrd".into(), json!(true));
        }
        if let Some(ref od) = out.output_description {
            obj.insert("outputDescription".into(), json!(od));
        }
        outputs_json.push(Value::Object(obj));
    }
    let prompt_body = json!({
        "reference": reference,
        "description": entry.description,
        "outputs": outputs_json,
        "options": {
            "noSend": entry.no_send,
            "signAndProcess": true,
        }
    });
    Some((prompt_body, total_sats))
}

/// Normalize a bridge caller origin (`https://...`, `originator:https://...`,
/// bare host, or `app:<pubkey>`) to match `docs/wallet-to-app-identity-proof.md`
/// and TypeScript `normalizeAppHost(callerHost)`: lowercase `host[:port]` with
/// scheme, default port, and leading `www.` removed.
fn normalize_identity_proof_origin(raw: &str) -> String {
    let host = normalize_origin_host(raw);
    if crate::app_identity_auth::is_app_principal_key(&host) {
        return host;
    }
    host.strip_prefix("www.").unwrap_or(&host).to_string()
}

/// Port of `validateWalletIdentityProofRequest` (`src/wallet/walletIdentityProof.ts`).
/// Returns `Some(reason)` when the request uses `[2, "wallet identity proof"]` and is invalid.
fn validate_wallet_identity_proof_request(
    body: &Value,
    expected_origin: &str,
    now_ms: i64,
) -> Option<String> {
    let is_identity_proof_protocol = body
        .get("protocolID")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.len() == 2
                && arr[0].as_u64() == Some(2)
                && arr[1]
                    .as_str()
                    .is_some_and(|s| s.trim().to_ascii_lowercase() == "wallet identity proof")
        });
    if !is_identity_proof_protocol {
        if body
            .get("keyID")
            .and_then(Value::as_str)
            .is_some_and(|k| k.starts_with("identity-proof:"))
        {
            return Some(
                "Identity proof keyID may only be used with protocolID [2, \"wallet identity proof\"]."
                    .into(),
            );
        }
        return None;
    }
    let expected_origin = expected_origin.trim();
    if expected_origin.is_empty() || expected_origin == "unknown-app" {
        return Some("Identity proofs require an authenticated application origin.".into());
    }
    if body.get("hashToDirectlySign").is_some_and(|v| !v.is_null()) {
        return Some("Identity proofs must sign the canonical challenge bytes, not a hash.".into());
    }
    if body.get("privileged").and_then(Value::as_bool) == Some(true) {
        return Some("Identity proofs must not request privileged key access.".into());
    }
    if body.get("counterparty").and_then(Value::as_str) != Some("anyone") {
        return Some("Identity proofs require counterparty \"anyone\" for public verification.".into());
    }
    let expected_key_id = format!("identity-proof:{expected_origin}");
    if body.get("keyID").and_then(Value::as_str) != Some(expected_key_id.as_str()) {
        return Some("Identity proof keyID does not match the requesting origin.".into());
    }
    let Some(data_bytes) = parse_bytes(body, "data") else {
        return Some("Identity proof data must be a bounded UTF-8 byte array.".into());
    };
    if data_bytes.is_empty() || data_bytes.len() > 2048 {
        return Some("Identity proof data must be a bounded UTF-8 byte array.".into());
    }
    let Ok(text) = std::str::from_utf8(&data_bytes) else {
        return Some("Identity proof data must be a bounded UTF-8 byte array.".into());
    };
    let Ok(parsed) = serde_json::from_str::<Value>(text) else {
        return Some("Identity proof data must be canonical JSON.".into());
    };
    let Some(obj) = parsed.as_object() else {
        return Some("Identity proof data must be canonical JSON.".into());
    };
    let expected_keys = ["domain", "version", "origin", "nonce", "issuedAt", "expiresAt", "purpose"];
    if obj.len() != expected_keys.len() || expected_keys.iter().any(|k| !obj.contains_key(*k)) {
        return Some("Identity proof challenge has unknown or missing fields.".into());
    }
    if obj.get("domain").and_then(Value::as_str) != Some("handcash-wallet-identity-proof")
        || obj.get("version").and_then(Value::as_i64) != Some(1)
    {
        return Some("Unsupported identity proof domain or version.".into());
    }
    if obj.get("origin").and_then(Value::as_str) != Some(expected_origin) {
        return Some("Identity proof challenge origin does not match the requester.".into());
    }
    let Some(nonce) = obj.get("nonce").and_then(Value::as_str) else {
        return Some("Identity proof nonce must contain at least 128 bits of base64url data.".into());
    };
    if !(22..=128).contains(&nonce.len())
        || !nonce.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Some("Identity proof nonce must contain at least 128 bits of base64url data.".into());
    }
    if base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(nonce)
        .map(|b| b.len() < 16)
        .unwrap_or(true)
    {
        return Some("Identity proof nonce must contain at least 128 bits of base64url data.".into());
    }
    let (Some(issued_at), Some(expires_at)) = (
        obj.get("issuedAt").and_then(Value::as_i64),
        obj.get("expiresAt").and_then(Value::as_i64),
    ) else {
        return Some("Identity proof timestamps must be integer Unix milliseconds.".into());
    };
    let Some(purpose) = obj.get("purpose").and_then(Value::as_str) else {
        return Some("Identity proof purpose must be 1-120 printable characters.".into());
    };
    if purpose != purpose.trim()
        || purpose.is_empty()
        || purpose.len() > 120
        || purpose.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Some("Identity proof purpose must be 1-120 printable characters.".into());
    }
    if issued_at < 0 {
        return Some("Identity proof issuedAt must be non-negative.".into());
    }
    if expires_at <= issued_at {
        return Some("Identity proof expiry must be after issuance.".into());
    }
    let Some(lifetime_ms) = expires_at.checked_sub(issued_at) else {
        return Some("Identity proof lifetime exceeds five minutes.".into());
    };
    if lifetime_ms > 5 * 60_000 {
        return Some("Identity proof lifetime exceeds five minutes.".into());
    }
    if issued_at > now_ms.saturating_add(60_000) {
        return Some("Identity proof was issued too far in the future.".into());
    }
    if expires_at < now_ms.saturating_sub(60_000) {
        return Some("Identity proof challenge has expired.".into());
    }
    // Verify canonical key order serialization matches `serializeWalletIdentityChallenge`.
    let canonical = format!(
        "{{\"domain\":{},\"version\":1,\"origin\":{},\"nonce\":{},\"issuedAt\":{},\"expiresAt\":{},\"purpose\":{}}}",
        serde_json::to_string("handcash-wallet-identity-proof").unwrap_or_default(),
        serde_json::to_string(expected_origin).unwrap_or_default(),
        serde_json::to_string(nonce).unwrap_or_default(),
        issued_at,
        expires_at,
        serde_json::to_string(purpose).unwrap_or_default(),
    );
    if canonical != text {
        return Some("Identity proof challenge is not canonically serialized.".into());
    }
    None
}

fn protected_list_outputs_view_gate(body: &Value) -> Option<(&'static str, &'static str)> {
    let basket = body
        .get("basket")
        .and_then(Value::as_str)
        .unwrap_or("1sat")
        .trim()
        .to_ascii_lowercase();
    if basket == "default" || basket.is_empty() {
        return None;
    }
    if basket == "ipt"
        || basket == "iptft"
        || basket == "iptnft"
        || basket.starts_with("p ipt")
    {
        return Some((
            "COUNTERSIGNED_VIEW_DENIED",
            "You denied this app access to view issuer-accepted assets.",
        ));
    }
    if basket == "tokens"
        || basket == "bnt"
        || basket == "bntft"
        || basket == "bntnft"
        || basket.starts_with("p bnt")
    {
        return Some((
            "TOKEN_VIEW_DENIED",
            "You denied this app access to view tokens.",
        ));
    }
    if basket == "1sat" || basket.starts_with("p 1sat") {
        return Some((
            "ITEM_VIEW_DENIED",
            "You denied this app access to view collectables.",
        ));
    }
    None
}

fn is_protected_bnt_or_ipt_outpoint(
    services: &AppServices,
    summary: &crate::state::SessionSummary,
    outpoint: &str,
) -> bool {
    let norm = outpoint.trim().to_ascii_lowercase().replace('_', ".");
    if norm.is_empty() {
        return false;
    }
    for basket in ["bntft", "bntnft", "iptft", "iptnft"] {
        if crate::bnt_native::list_bnt_outputs_for_basket(services, summary, basket)
            .iter()
            .any(|r| r.outpoint.trim().to_ascii_lowercase().replace('_', ".") == norm)
        {
            return true;
        }
        if let Ok(rows) = services
            .engine
            .runtime_handle()
            .block_on(services.engine.list_utxos_by_basket(
                &summary.account_id,
                summary.generation,
                basket.to_string(),
            ))
        {
            if rows
                .iter()
                .any(|(u, _)| u.outpoint.trim().to_ascii_lowercase().replace('_', ".") == norm)
            {
                return true;
            }
        }
    }
    false
}

/// Refusals that must fail immediately before prompting the user for action consent.
fn pre_dispatch_refusal(
    services: &AppServices,
    summary: &crate::state::SessionSummary,
    origin: &str,
    caller_host: &str,
    caller_identity: Option<&crate::app_identity_auth::VerifiedAppIdentity>,
    endpoint: &str,
    body: &Value,
) -> Option<BridgeReply> {
    let identity_key = summary.identity_key.as_str();
    if body.get("privileged").and_then(Value::as_bool) == Some(true)
        && matches!(
            endpoint,
            "getPublicKey"
                | "createSignature"
                | "verifySignature"
                | "createHmac"
                | "verifyHmac"
                | "encrypt"
                | "decrypt"
                | "revealCounterpartyKeyLinkage"
                | "revealSpecificKeyLinkage"
        )
    {
        return Some(err_reply(
            403,
            "PRIVILEGED_UNSUPPORTED",
            "Privileged key access is not supported by this wallet.",
        ));
    }
    let proto_name = body
        .get("protocolID")
        .and_then(Value::as_array)
        .and_then(|a| a.get(1))
        .and_then(Value::as_str);
    let cp = body.get("counterparty").and_then(Value::as_str);
    let for_self = body.get("forSelf").and_then(Value::as_bool).unwrap_or(false);
    if let Some(reason) = reserved_key_refusal_with_for_self(endpoint, proto_name, cp, Some(identity_key), for_self) {
        return Some(err_reply(
            403,
            "RESERVED_KEY_REFUSED",
            &format!("Refused access to reserved wallet key ({reason})."),
        ));
    }
    if is_holding_guarded_method(endpoint) {
        if let Some(refusal) = services.active_account_spend_refusal() {
            return Some(err_reply(403, "ACCOUNT_HELD_ELSEWHERE", &refusal));
        }
    }
    if endpoint == "createSignature" {
        let proof_origin = normalize_identity_proof_origin(caller_host);
        if let Some(reason) = validate_wallet_identity_proof_request(body, &proof_origin, crate::state::now_ms()) {
            return Some(err_reply(400, "INVALID_IDENTITY_PROOF", &reason));
        }
    }
    if matches!(endpoint, "sendCoins" | "withdrawLtc" | "sendArcUsd") {
        if let Some(err) = validate_coin_send_params(endpoint, body) {
            return Some(err);
        }
    }
    if endpoint == "listOutputs" {
        let raw_basket = body
            .get("basket")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if matches!(raw_basket.as_str(), "bsv20" | "bsv21" | "p bsv20" | "p bsv21") {
            return Some(err_reply(
                403,
                "RETIRED_FUNGIBLE_BASKET",
                "Retired fungible token baskets (bsv20/bsv21) are no longer supported; use BNT (p bntft).",
            ));
        }
        if matches!(raw_basket.as_str(), "expand" | "index" | "p index" | "p expand") {
            return Some(err_reply(
                410,
                "INDEX_EXPANSION_UNAVAILABLE",
                "BRC-230 index expansion baskets are retired and unavailable.",
            ));
        }
        if raw_basket.starts_with("p ")
            && !matches!(
                raw_basket.as_str(),
                "p 1sat"
                    | "p 1sat all"
                    | "p bnt"
                    | "p bntft"
                    | "p bntft all"
                    | "p bntnft"
                    | "p bntnft all"
                    | "p ipt"
                    | "p iptft"
                    | "p iptft all"
                    | "p iptnft"
                    | "p iptnft all"
            )
            && !raw_basket.starts_with("p 1sat ")
            && !raw_basket.starts_with("p bnt")
            && !raw_basket.starts_with("p ipt")
        {
            return Some(err_reply(
                400,
                "UNSUPPORTED_P_BASKET",
                &format!("Unsupported protocol basket '{raw_basket}'."),
            ));
        }
    }
    if endpoint == "relinquishOutput" {
        if let Some(outpoint) = body.get("output").and_then(Value::as_str) {
            if is_protected_bnt_or_ipt_outpoint(services, summary, outpoint) {
                return Some(err_reply(
                    403,
                    "BNT_RELINQUISH_FORBIDDEN",
                    "Third-party apps cannot relinquish BNT or IPT asset outputs.",
                ));
            }
        }
    }
    if endpoint == "createAction" {
        if let Some(inputs) = body.get("inputs").and_then(Value::as_array) {
            let labels: Vec<String> = body
                .get("labels")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(|s| s.trim().to_ascii_lowercase())
                        .collect()
                })
                .unwrap_or_default();
            let one_sat_utxos: std::collections::HashSet<String> = services
                .engine
                .runtime_handle()
                .block_on(services.engine.list_utxos_by_basket(
                    &summary.account_id,
                    summary.generation,
                    "1sat".to_string(),
                ))
                .unwrap_or_default()
                .into_iter()
                .map(|(u, _)| u.outpoint.trim().to_ascii_lowercase().replace('_', "."))
                .collect();
            for inp in inputs {
                if let Some(op) = inp.get("outpoint").and_then(Value::as_str) {
                    if is_protected_bnt_or_ipt_outpoint(services, summary, op) {
                        return Some(err_reply(
                            403,
                            "BNT_INPUT_FORBIDDEN",
                            "BNT/IPT outputs must be spent through dedicated BNT/IPT methods.",
                        ));
                    }
                    let norm_op = op.trim().to_ascii_lowercase().replace('_', ".");
                    if one_sat_utxos.contains(&norm_op) {
                        let has_spend_label = labels
                            .iter()
                            .any(|l| l == "p 1sat input id" || l.starts_with("p 1sat input id "));
                        if !has_spend_label {
                            return Some(err_reply(
                                403,
                                "ONESAT_SPEND_LABEL_REQUIRED",
                                "Spending a 1Sat item requires the 'p 1sat input id' spend label.",
                            ));
                        }
                    }
                }
            }
        }
    }
    if endpoint == "signAction" {
        let Some(reference) = body.get("reference").and_then(Value::as_str) else {
            return Some(err_reply(400, "INVALID_PARAM", "reference is required"));
        };
        let pending = pending_actions().lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = pending.get(reference) else {
            return Some(err_reply(404, "UNKNOWN_REFERENCE", "Unknown signableTransaction reference."));
        };
        if entry.signed {
            return Some(err_reply(409, "ALREADY_SIGNED", "Action has already been signed."));
        }
        if entry.account_id != summary.account_id || entry.generation != summary.generation {
            return Some(err_reply(409, "SESSION_CHANGED", "Action belongs to another wallet session."));
        }
        if let Some(ref draft_origin) = entry.origin {
            if !origin.is_empty() && canonical_origin_grant_key(draft_origin) != canonical_origin_grant_key(origin) {
                return Some(err_reply(403, "ORIGIN_MISMATCH", "Action belongs to another application origin."));
            }
        }
        if entry.outputs.is_empty() {
            return Some(err_reply(400, "INVALID_PARAM", "signAction requires at least one output; cannot fabricate a transaction."));
        }
    }
    if endpoint == "abortAction" {
        if let Some(reference) = body.get("reference").and_then(Value::as_str) {
            let pending = pending_actions().lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = pending.get(reference) {
                if entry.account_id != summary.account_id || entry.generation != summary.generation {
                    return Some(err_reply(409, "SESSION_CHANGED", "Action belongs to another wallet session."));
                }
                if let Some(ref draft_origin) = entry.origin {
                    if !origin.is_empty() && canonical_origin_grant_key(draft_origin) != canonical_origin_grant_key(origin) {
                        return Some(err_reply(403, "ORIGIN_MISMATCH", "Action belongs to another application origin."));
                    }
                }
            }
        }
    }
    if matches!(endpoint, "expandIndex" | "queryIndex" | "getIndexStatus") {
        return Some(err_reply(
            410,
            "INDEX_EXPANSION_UNAVAILABLE",
            "BRC-230 index expansion is retired and unavailable.",
        ));
    }
    match endpoint {
        "issueBntAsset" => {
            if let Err(refusal) = crate::bnt_native::validate_issue_bnt_args(body, identity_key) {
                return Some(refusal.to_reply());
            }
        }
        "issueCountersignedAsset" => {
            if let Err(refusal) = crate::bnt_native::validate_issue_countersigned_args(body, identity_key) {
                return Some(refusal.to_reply());
            }
        }
        "mintBntAsset" => {
            if let Err(refusal) = crate::bnt_native::preflight_mint_bnt(services, summary, body) {
                return Some(refusal.to_reply());
            }
        }
        "transferBntAsset" => {
            if let Err(refusal) = crate::bnt_native::preflight_transfer_bnt(services, summary, body) {
                return Some(refusal.to_reply());
            }
        }
        "transferCountersignedAsset" => {
            if let Err(refusal) = crate::bnt_native::preflight_transfer_countersigned(services, summary, body) {
                return Some(refusal.to_reply());
            }
        }
        "retireCountersignedAsset" => {
            if let Err(refusal) = crate::bnt_native::preflight_retire_countersigned(services, summary, body) {
                return Some(refusal.to_reply());
            }
        }
        "renewCountersignedBeacon" => {
            if let Err(refusal) = crate::bnt_native::preflight_renew_ipt_beacon(services, summary, body) {
                return Some(refusal.to_reply());
            }
        }
        "createMarketListingAdvert" => {
            if let Err(reply) = crate::market_native::preflight_create_market_listing_advert(services, summary, origin, body) {
                return Some(reply);
            }
        }
        "createCancelMarketListingAdvert" => {
            if let Err(reply) = crate::market_native::preflight_create_cancel_market_listing_advert(services, summary, origin, body) {
                return Some(reply);
            }
        }
        "createMarketPurchaseIntent"
        | "verifyMarketListingProvenance"
        | "getMarketListingStatus"
        | "getMarketSettlementReceipt"
        | "markMarketListingPublished"
        | "markMarketListingPublishFailed" => {
            // Open to any connected origin; mutating intent signing still requires per-action consent.
        }
        "purchaseMarketListing" => {
            if let Err(reply) = crate::market_native::preflight_purchase_market_listing(services, summary, origin, body) {
                return Some(reply);
            }
        }
        "createDirectOffer" => {
            if let Err(refusal) = crate::direct_offer_native::preflight_create_direct_offer(services, summary, body) {
                return Some(refusal.to_reply());
            }
        }
        "buyDirectOffer" => {
            if let Err(refusal) = crate::direct_offer_native::preflight_buy_direct_offer(services, summary, body) {
                return Some(refusal.to_reply());
            }
        }
        "cancelDirectOffer" => {
            if let Err(refusal) = crate::direct_offer_native::preflight_cancel_direct_offer(services, summary, body) {
                return Some(refusal.to_reply());
            }
        }
        "collectDirectOfferProceeds" => {
            if let Err(refusal) = crate::direct_offer_native::preflight_collect_direct_offer_proceeds(services, summary, body) {
                return Some(refusal.to_reply());
            }
        }
        "getLegacyAddress"
        | "refreshLegacyAddress"
        | "listMigrationTxids"
        | "openKeyRecovery"
        | "beginHandCashImport"
        | "completeHandCashImport" => {
            let certified = caller_identity
                .is_some_and(|id| id.has_first_party_capability("migration"));
            if !certified && !is_migration_origin(services, caller_host) {
                return Some(migration_origin_denied_reply(caller_host));
            }
            if endpoint == "refreshLegacyAddress" {
                return Some(err_reply(
                    403,
                    "MIGRATION_PENDING_REVIEW_UNAVAILABLE",
                    "Refreshing the wallet from an app is no longer available. Use Refresh in HandCash, or migrate with the reviewed key import.",
                ));
            }
        }
        "claimCloudHandle" | "clearClaimedCloudHandle" => {
            let certified = caller_identity
                .is_some_and(|id| id.has_first_party_capability("handle-claim"));
            if !certified && !is_migration_origin(services, caller_host) {
                return Some(migration_origin_denied_reply(caller_host));
            }
        }
        "createAdminIdentityProof" => {
            if let Err(reply) = preflight_admin_identity_proof(services, origin, body, crate::state::now_ms()) {
                return Some(reply);
            }
        }
        "createAdminRequestSignature" => {
            if let Err(reply) = preflight_admin_request_signature(services, origin, body, crate::state::now_ms()) {
                return Some(reply);
            }
        }
        "issueHandle" => {
            match parse_handle_issue_scope(body) {
                Err(err) => return Some(err.to_reply()),
                Ok(scope) => {
                    if !summary.identity_key.eq_ignore_ascii_case(&scope.identity_key) {
                        return Some(HandleIssueError::wrong_key(
                            "HandCash is not signing with that identity key. Switch to the account that owns it, then ask again.",
                            None,
                        ).to_reply());
                    }
                }
            }
        }
        _ => {}
    }
    None
}

fn connection_grants() -> &'static std::sync::Mutex<std::collections::HashSet<String>> {
    static GRANTS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> = std::sync::OnceLock::new();
    GRANTS.get_or_init(Default::default)
}

fn identity_key_grants() -> &'static std::sync::Mutex<std::collections::HashSet<String>> {
    static GRANTS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> = std::sync::OnceLock::new();
    GRANTS.get_or_init(Default::default)
}

fn in_app_origin_grants() -> &'static std::sync::Mutex<std::collections::HashSet<String>> {
    static GRANTS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> = std::sync::OnceLock::new();
    GRANTS.get_or_init(Default::default)
}

#[cfg(test)]
pub(crate) fn mark_in_app_grant_for_test(services: &AppServices, owner: &crate::state::SessionSummary, origin: &str) {
    let origin_grant_key = canonical_origin_grant_key(origin);
    let session_grant_key = format!(
        "{:p}:{}:{}:{}|{}",
        services, owner.identity_key, owner.account_id, owner.generation, origin_grant_key
    );
    connection_grants()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(session_grant_key.clone());
    in_app_origin_grants()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(session_grant_key);
}

/// Parse requested `identityScope` from JSON body or `X-HandCash-Identity-Scope` header (#74).
fn resolve_requested_identity_scope(
    body: &Value,
    headers: &HashMap<String, String>,
) -> Result<Option<&'static str>, BridgeReply> {
    let body_scope = body.get("identityScope").and_then(Value::as_str);
    let header_scope = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("x-handcash-identity-scope"))
        .map(|(_, v)| v.as_str());
    let raw = body_scope.or(header_scope).map(str::trim).filter(|s| !s.is_empty());
    match raw {
        None => Ok(None),
        Some(s) if s.eq_ignore_ascii_case("pairwise") => Ok(Some("pairwise")),
        Some(s) if s.eq_ignore_ascii_case("account") => Ok(Some("account")),
        Some(_) => Err(err_reply(
            400,
            "BAD_REQUEST",
            "identityScope must be 'account' or 'pairwise'.",
        )),
    }
}

/// UTC calendar-month start timestamp (00:00:00.000 UTC on day 1 of the current month).
fn utc_calendar_month_start_ms(now_ms: i64) -> i64 {
    const MS_PER_DAY: i64 = 86_400_000;
    let days = now_ms.div_euclid(MS_PER_DAY);
    // Howard Hinnant's civil_from_days / days_from_civil (exact UTC Gregorian calendar).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    // First day of (year, m, 1) back to days since Unix epoch:
    let y2 = if m <= 2 { year - 1 } else { year };
    let era2 = y2.div_euclid(400);
    let yoe2 = y2 - era2 * 400;
    let mp2 = if m > 2 { m - 3 } else { m + 9 };
    let doy2 = (153 * mp2 + 2) / 5; // day=1 => +0
    let doe2 = yoe2 * 365 + yoe2 / 4 - yoe2 / 100 + doy2;
    let start_days = era2 * 146_097 + doe2 - 719_468;
    start_days.saturating_mul(MS_PER_DAY)
}

/// Pre-consent argument validation for BRC-213 `sendCoins`, `withdrawLtc`, and `sendArcUsd` (#70/#71).
fn validate_coin_reference_field(body: &Value) -> Result<(), BridgeReply> {
    if let Some(raw) = body.get("reference") {
        if raw.is_null() {
            return Ok(());
        }
        let Some(s) = raw.as_str() else {
            return Err(err_reply(400, "COIN_BAD_ARGS", "reference must be a string"));
        };
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err(err_reply(400, "COIN_BAD_ARGS", "reference must not be empty"));
        }
        if trimmed.len() > 128 {
            return Err(err_reply(400, "COIN_BAD_ARGS", "reference must be at most 128 characters"));
        }
        if trimmed.chars().any(char::is_control) {
            return Err(err_reply(400, "COIN_BAD_ARGS", "reference must not contain control characters"));
        }
    }
    Ok(())
}

fn validate_coin_send_params(endpoint: &str, body: &Value) -> Option<BridgeReply> {
    if let Err(reply) = validate_coin_reference_field(body) {
        return Some(reply);
    }
    match endpoint {
        "sendCoins" => {
            let coin = match crate::coin_wallet::parse_brc213_chain(body.get("chain").and_then(Value::as_str)) {
                Ok(c) => c,
                Err(e) => return Some(err_reply(400, "COIN_UNSUPPORTED_CHAIN", &e)),
            };
            let address = body.get("address").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
            let identity_key = body.get("identityKey").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
            if address.is_some() && identity_key.is_some() {
                return Some(err_reply(400, "COIN_BAD_ARGS", "Provide either address or identityKey, not both."));
            }
            let Some(addr) = address else {
                if identity_key.is_some() {
                    return Some(err_reply(
                        400,
                        "COIN_BAD_ARGS",
                        "Direct identityKey coin sends are not yet supported; provide a destination address (and optional recipientIdentityKey for peer notification).",
                    ));
                }
                return Some(err_reply(400, "COIN_BAD_ARGS", "address is required"));
            };
            if let Err(e) = crate::multicoin::validate_coin_address(coin, addr) {
                return Some(err_reply(400, "COIN_BAD_ARGS", &e));
            }
            let amount = body
                .get("amount")
                .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok())));
            if !amount.is_some_and(|a| a > 0) {
                return Some(err_reply(400, "COIN_BAD_ARGS", "amount (positive integer base units) is required"));
            }
            None
        }
        "withdrawLtc" => {
            let Some(addr) = body.get("address").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
                return Some(err_reply(400, "COIN_BAD_ARGS", "address is required"));
            };
            if let Err(e) = crate::multicoin::validate_coin_address(crate::machines::MarketCoin::Ltc, addr) {
                return Some(err_reply(400, "COIN_BAD_ARGS", &e));
            }
            let amount = body
                .get("litoshi")
                .or_else(|| body.get("amount"))
                .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok())));
            if !amount.is_some_and(|a| a > 0) {
                return Some(err_reply(400, "COIN_BAD_ARGS", "litoshi (positive integer) is required"));
            }
            None
        }
        "sendArcUsd" => {
            let Some(_to) = body
                .get("to")
                .or_else(|| body.get("address"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return Some(err_reply(400, "INVALID_PARAM", "to (0x address) is required"));
            };
            let Some(raw_amt) = body.get("amount").or_else(|| body.get("atoms")) else {
                return Some(err_reply(400, "INVALID_PARAM", "amount (atoms) is required"));
            };
            let atoms_str = match raw_amt {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                _ => return Some(err_reply(400, "INVALID_PARAM", "amount must be integer atoms")),
            };
            if let Err(e) = crate::arc_usd::parse_positive_atoms(&atoms_str) {
                return Some(err_reply(400, "INVALID_PARAM", &e));
            }
            None
        }
        _ => None,
    }
}

/// Immediately clear any in-memory session grant for `origin` when disconnected.
pub fn revoke_session_grant(origin: &str) {
    let grant_key = canonical_origin_grant_key(origin);
    let suffix = format!("|{grant_key}");
    connection_grants()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|k| !k.ends_with(&suffix));
    identity_key_grants()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|k| !k.ends_with(&suffix));
    in_app_origin_grants()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|k| !k.ends_with(&suffix));
    let host = normalize_origin_host(origin);
    crate::app_identity_auth::revoke_app_auth_sessions(Some(origin));
    revoke_pending_handcash_imports(Some(&host));
    revoke_handle_issue_grants(Some(&host));
}

pub(crate) fn dispatch_brc100_request(
    services: &AppServices,
    http_method: &str,
    path: &str,
    headers: &HashMap<String, String>,
    body_str: &str,
) -> BridgeReply {
    dispatch_brc100_request_with_caller(services, http_method, path, headers, body_str, None)
}

fn dispatch_brc100_request_with_caller(
    services: &AppServices,
    _http_method: &str,
    path: &str,
    headers: &HashMap<String, String>,
    body_str: &str,
    pre_resolved: Option<&ResolvedBridgeCaller>,
) -> BridgeReply {
    let endpoint = path
        .split('?')
        .next()
        .unwrap_or(path)
        .trim_matches('/')
        .to_string();
    let body: Value = if body_str.trim().is_empty() {
        json!({})
    } else {
        match serde_json::from_str(body_str) {
            Ok(v) => v,
            Err(e) => return err_reply(400, "INVALID_JSON", &format!("Invalid JSON body: {e}")),
        }
    };

    match endpoint.as_str() {
        "health" => {
            return json_reply(
                200,
                json!({
                    "ok": true,
                    "service": "handcash-brc100",
                    "version": brc100_version(),
                    "oneSat": { "provenance": "brc-150", "protocols": [147, 150] },
                    "walletIdentityProof": true,
                }),
            );
        }
        "getVersion" => {
            return json_reply(200, json!({ "version": brc100_version() }));
        }
        "getNetwork" => {
            let chain = services
                .current_session_summary()
                .map(|s| s.chain)
                .unwrap_or_else(|| "main".to_string());
            let net = if chain == "test" { "testnet" } else { "mainnet" };
            return json_reply(200, json!({ "network": net }));
        }
        "getHeight" => {
            if let Some(summary) = services.current_session_summary() {
                if let Some(h) = services
                    .engine
                    .runtime_handle()
                    .block_on(
                        services
                            .engine
                            .sync_headers(&summary.account_id, summary.generation),
                    )
                    .ok()
                    .flatten()
                    .filter(|&h| h >= 1)
                {
                    return json_reply(200, json!({ "height": h }));
                }
            }
            let net_testnet = services
                .current_session_summary()
                .is_some_and(|s| s.chain == "test");
            let fetcher = handcash_net::HeaderFetcher::new(
                reqwest::Client::new(),
                handcash_net::HostRateLimiter::default(),
                net_testnet,
            );
            return match services
                .engine
                .runtime_handle()
                .block_on(fetcher.fetch_tip_header())
            {
                Some(hdr) if hdr.height >= 1 => json_reply(200, json!({ "height": hdr.height })),
                _ => err_reply(
                    503,
                    "HEADER_HEIGHT_UNAVAILABLE",
                    "Current block height is not yet available.",
                ),
            };
        }
        "getHeaderForHeight" => {
            let Some(height) = body.get("height").and_then(Value::as_u64) else {
                return err_reply(400, "INVALID_PARAM", "height (integer) is required");
            };
            let net_testnet = services
                .current_session_summary()
                .is_some_and(|s| s.chain == "test");
            let fetcher = handcash_net::HeaderFetcher::new(
                reqwest::Client::new(),
                handcash_net::HostRateLimiter::default(),
                net_testnet,
            );
            return match services
                .engine
                .runtime_handle()
                .block_on(fetcher.fetch_header_at_height(height))
            {
                Some(hdr) => match hdr.serialize_80() {
                    Ok(raw) => json_reply(200, json!({ "header": encode_hex(&raw) })),
                    Err(e) => err_reply(502, "HEADER_ENCODE_FAILED", &e.to_string()),
                },
                None => err_reply(502, "HEADER_FETCH_FAILED", "Block header not available"),
            };
        }
        "isAuthenticated" => {
            let authed = services.current_session_summary().is_some();
            return json_reply(200, json!({ "authenticated": authed }));
        }
        "waitForAuthentication" => {
            let authed = services.current_session_summary().is_some();
            return if authed {
                json_reply(200, json!({ "authenticated": true }))
            } else {
                err_reply(
                    401,
                    "WALLET_LOCKED",
                    "HandCash wallet is locked. Unlock HandCash to authenticate.",
                )
            };
        }
        _ => {}
    }

    // Route BRC-100 calls to the currently selected wallet when viewing an account
    // held on another device: serve read-only identity/handle/address queries directly
    // without moving, block non-mutating toolbox queries fast (409 ACCOUNT_READ_ONLY)
    // so viewing never triggers a slow cross-device move or leaks Wallet 0, and take the
    // viewed account only before explicit signing/spending/claiming/mutating actions.
    if let Some(viewed_idx) = services.persisted_viewed_account_index() {
        if let Some(viewed_summary) = services.view_account_summary(viewed_idx) {
            if endpoint == "getPublicKey"
                && body
                    .get("identityKey")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            {
                let scope = match resolve_requested_identity_scope(&body, headers) {
                    Ok(s) => s,
                    Err(reply) => return reply,
                };
                if scope != Some("pairwise") {
                    return json_reply(200, json!({ "publicKey": viewed_summary.identity_key }));
                }
            } else if endpoint == "getLegacyAddress" {
                return json_reply(200, json!({ "address": viewed_summary.address }));
            } else if endpoint == "getClaimedCloudHandle" {
                return get_claimed_cloud_handle_verified(services, &viewed_summary);
            } else if endpoint == "listCertificates" {
                let certs = load_certificates(services, &viewed_summary.identity_key);
                let certifiers: Vec<String> = body
                    .get("certifiers")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|v| v.as_str().map(ToString::to_string)).collect())
                    .unwrap_or_default();
                let types: Vec<String> = body
                    .get("types")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|v| v.as_str().map(ToString::to_string)).collect())
                    .unwrap_or_default();
                let filtered: Vec<Value> = certs
                    .into_iter()
                    .filter(|c| {
                        let cert_ok = certifiers.is_empty()
                            || c.get("certifier").and_then(Value::as_str).is_some_and(|x| certifiers.iter().any(|q| q.eq_ignore_ascii_case(x)));
                        let type_ok = types.is_empty()
                            || c.get("type").and_then(Value::as_str).is_some_and(|x| types.iter().any(|q| q == x));
                        cert_ok && type_ok
                    })
                    .map(strip_internal_certificate_meta)
                    .collect();
                return json_reply(200, json!({ "totalCertificates": filtered.len(), "certificates": filtered }));
            }
        }
        let requires_account_move = matches!(
            endpoint.as_str(),
            "createAction"
                | "signAction"
                | "abortAction"
                | "internalizeAction"
                | "relinquishOutput"
                | "createSignature"
                | "createHmac"
                | "encrypt"
                | "decrypt"
                | "acquireCertificate"
                | "proveCertificate"
                | "relinquishCertificate"
                | "revealCounterpartyKeyLinkage"
                | "revealSpecificKeyLinkage"
                | "claimCloudHandle"
                | "upgradeClaimedHandleIptnft"
                | "issueHandle"
                | "createAdminIdentityProof"
                | "createAdminRequestSignature"
                | "issueBntAsset"
                | "issueCountersignedAsset"
                | "mintBntAsset"
                | "transferBntAsset"
                | "transferCountersignedAsset"
                | "retireCountersignedAsset"
                | "renewCountersignedBeacon"
                | "releaseCountersignedBeacon"
                | "claimReleasedIptAsset"
                | "createDirectOffer"
                | "buyDirectOffer"
                | "cancelDirectOffer"
                | "collectDirectOfferProceeds"
                | "beginHandCashImport"
                | "completeHandCashImport"
                | "sendCoins"
                | "withdrawLtc"
                | "sendArcUsd"
                | "executeArcUsdcFractionalize"
                | "executeArcUsdcRedeem"
        );
        if !requires_account_move {
            return err_reply(
                409,
                "ACCOUNT_READ_ONLY",
                "This wallet is held on another device (view-only). Only signing or spending actions move it to this device.",
            );
        }
        if let Err(err) = services
            .engine
            .runtime_handle()
            .block_on(services.take_viewed_account_for_spend(viewed_idx))
        {
            return err_reply(
                409,
                "ACCOUNT_MOVE_FAILED",
                &format!("Could not activate selected wallet: {err}"),
            );
        }
    }

    let guard = services.session.lock().unwrap_or_else(|e| e.into_inner());
    let Some(active) = guard.as_ref() else {
        return err_reply(
            401,
            "WALLET_LOCKED",
            "HandCash wallet is locked. Unlock HandCash first.",
        );
    };
    let deriver = active.deriver.clone();
    let summary = active.summary.clone();
    drop(guard);

    let (origin_str, caller_host_str, caller_identity_opt) = match pre_resolved {
        Some(r) => (r.principal_key.clone(), r.caller_host.clone(), r.identity.clone()),
        None => {
            let fallback = request_origin(headers).unwrap_or_default();
            (fallback.clone(), fallback, None)
        }
    };
    if let Some(refusal_reply) = pre_dispatch_refusal(
        services,
        &summary,
        &origin_str,
        &caller_host_str,
        caller_identity_opt.as_ref(),
        &endpoint,
        &body,
    ) {
        return refusal_reply;
    }

    match endpoint.as_str() {
        "getBalance" => {
            match services.engine.block_on(
                services
                    .engine
                    .read_balance(&summary.account_id, summary.generation),
            ) {
                Ok(bal) => {
                    let mut val = json!(bal);
                    if let Some(obj) = val.as_object_mut() {
                        obj.insert("satoshis".into(), json!(bal.displayed_sats));
                    }
                    json_reply(200, val)
                }
                Err(e) => err_reply(500, "ENGINE_ERROR", &e.to_string()),
            }
        }
        "getPublicKey" => {
            if body
                .get("identityKey")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                let scope = match resolve_requested_identity_scope(&body, headers) {
                    Ok(s) => s,
                    Err(reply) => return reply,
                };
                if scope == Some("pairwise") {
                    let origin_host = request_origin(headers)
                        .map(|o| normalize_origin_host(&o))
                        .unwrap_or_else(|| "unknown".to_string());
                    let key_id = format!("pairwise:{origin_host}");
                    return match deriver.derive_public_key(
                        (2, "handcash app identity"),
                        &key_id,
                        Counterparty::SelfParty,
                        true,
                    ) {
                        Ok(pk) => json_reply(
                            200,
                            json!({ "publicKey": encode_hex(&pk), "identityScope": "pairwise" }),
                        ),
                        Err(e) => err_reply(400, "KEY_DERIVATION_ERROR", &e.to_string()),
                    };
                }
                return json_reply(200, json!({ "publicKey": summary.identity_key }));
            }
            let (level, proto) = match parse_protocol(&body) {
                Ok(p) => p,
                Err(r) => return r,
            };
            let key_id = body
                .get("keyID")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let counterparty =
                Counterparty::parse(body.get("counterparty").and_then(Value::as_str), true);
            let for_self = body
                .get("forSelf")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            match deriver.derive_public_key((level, &proto), key_id, counterparty, for_self) {
                Ok(pk) => json_reply(200, json!({ "publicKey": encode_hex(&pk) })),
                Err(e) => err_reply(400, "KEY_DERIVATION_ERROR", &e.to_string()),
            }
        }
        "createSignature" => {
            let (level, proto) = match parse_protocol(&body) {
                Ok(p) => p,
                Err(r) => return r,
            };
            let key_id = body
                .get("keyID")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let counterparty =
                Counterparty::parse(body.get("counterparty").and_then(Value::as_str), false);
            let data = parse_bytes(&body, "data");
            let hash = parse_bytes(&body, "hashToDirectlySign");
            match deriver.create_signature(
                (level, &proto),
                key_id,
                counterparty,
                data.as_deref(),
                hash.as_deref(),
            ) {
                Ok(sig) => json_reply(200, json!({ "signature": sig })),
                Err(e) => err_reply(400, "SIGN_ERROR", &e.to_string()),
            }
        }
        "verifySignature" => {
            let (level, proto) = match parse_protocol(&body) {
                Ok(p) => p,
                Err(r) => return r,
            };
            let key_id = body
                .get("keyID")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let counterparty =
                Counterparty::parse(body.get("counterparty").and_then(Value::as_str), true);
            let for_self = body
                .get("forSelf")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let data = parse_bytes(&body, "data");
            let hash = parse_bytes(&body, "hashToDirectlyVerify");
            let Some(sig) = parse_bytes(&body, "signature") else {
                return err_reply(400, "INVALID_PARAM", "signature byte array is required");
            };
            match deriver.verify_signature(
                (level, &proto),
                key_id,
                counterparty,
                for_self,
                data.as_deref(),
                hash.as_deref(),
                &sig,
            ) {
                Ok(valid) => json_reply(200, json!({ "valid": valid })),
                Err(e) => err_reply(400, "VERIFY_ERROR", &e.to_string()),
            }
        }
        "createHmac" => {
            let (level, proto) = match parse_protocol(&body) {
                Ok(p) => p,
                Err(r) => return r,
            };
            let key_id = body
                .get("keyID")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let counterparty =
                Counterparty::parse(body.get("counterparty").and_then(Value::as_str), true);
            let Some(data) = parse_bytes(&body, "data") else {
                return err_reply(400, "INVALID_PARAM", "data byte array is required");
            };
            match deriver.create_hmac((level, &proto), key_id, counterparty, &data) {
                Ok(mac) => json_reply(200, json!({ "hmac": mac.to_vec() })),
                Err(e) => err_reply(400, "HMAC_ERROR", &e.to_string()),
            }
        }
        "verifyHmac" => {
            let (level, proto) = match parse_protocol(&body) {
                Ok(p) => p,
                Err(r) => return r,
            };
            let key_id = body
                .get("keyID")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let counterparty =
                Counterparty::parse(body.get("counterparty").and_then(Value::as_str), true);
            let Some(data) = parse_bytes(&body, "data") else {
                return err_reply(400, "INVALID_PARAM", "data byte array is required");
            };
            let Some(hmac_bytes) = parse_bytes(&body, "hmac") else {
                return err_reply(400, "INVALID_PARAM", "hmac byte array is required");
            };
            match deriver.verify_hmac((level, &proto), key_id, counterparty, &data, &hmac_bytes) {
                Ok(valid) => json_reply(200, json!({ "valid": valid })),
                Err(e) => err_reply(400, "HMAC_ERROR", &e.to_string()),
            }
        }
        "encrypt" => {
            let (level, proto) = match parse_protocol(&body) {
                Ok(p) => p,
                Err(r) => return r,
            };
            let key_id = body
                .get("keyID")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let counterparty =
                Counterparty::parse(body.get("counterparty").and_then(Value::as_str), true);
            let Some(pt) = parse_bytes(&body, "plaintext") else {
                return err_reply(400, "INVALID_PARAM", "plaintext byte array is required");
            };
            match deriver.encrypt((level, &proto), key_id, counterparty, &pt) {
                Ok(ct) => json_reply(200, json!({ "ciphertext": ct })),
                Err(e) => err_reply(400, "CRYPTO_ERROR", &e.to_string()),
            }
        }
        "decrypt" => {
            let (level, proto) = match parse_protocol(&body) {
                Ok(p) => p,
                Err(r) => return r,
            };
            let key_id = body
                .get("keyID")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let counterparty =
                Counterparty::parse(body.get("counterparty").and_then(Value::as_str), true);
            let Some(ct) = parse_bytes(&body, "ciphertext") else {
                return err_reply(400, "INVALID_PARAM", "ciphertext byte array is required");
            };
            match deriver.decrypt((level, &proto), key_id, counterparty, &ct) {
                Ok(pt) => json_reply(200, json!({ "plaintext": pt })),
                Err(e) => err_reply(400, "CRYPTO_ERROR", &e.to_string()),
            }
        }
        "listOutputs" => {
            let raw_basket = body
                .get("basket")
                .and_then(Value::as_str)
                .unwrap_or("1sat");
            let storage_basket = resolve_brc100_storage_basket(raw_basket);
            let include_scripts = matches!(
                body.get("include").and_then(Value::as_str),
                Some("locking scripts" | "entire transactions")
            );
            let include_tags = body
                .get("includeTags")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let include_custom_instructions = body
                .get("includeCustomInstructions")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let filter_tags: Vec<String> = body
                .get("tags")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(|s| s.trim().to_ascii_lowercase())
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            let tag_query_any = body
                .get("tagQueryMode")
                .and_then(Value::as_str)
                .is_some_and(|m| m.eq_ignore_ascii_case("any"));
            let offset = body.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
            let limit = body
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(50)
                .clamp(1, 10_000) as usize;

            let relinq_key = format!("handcash.brc100.relinquished.{}", summary.identity_key);
            let relinquished: std::collections::HashSet<String> = services
                .durable
                .get(&relinq_key)
                .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
                .unwrap_or_default()
                .into_iter()
                .map(|s| s.trim().to_ascii_lowercase().replace('_', "."))
                .collect();

            let mut rows_out: Vec<Value> = Vec::new();
            let mut seen_outpoints: std::collections::HashSet<String> = std::collections::HashSet::new();

            let utxos = match services
                .engine
                .runtime_handle()
                .block_on(services.engine.list_utxos_by_basket(
                    &summary.account_id,
                    summary.generation,
                    storage_basket.clone(),
                )) {
                Ok(u) => u,
                Err(e) => return err_reply(500, "ENGINE_ERROR", &e.to_string()),
            };

            for (utxo, script_bytes) in utxos {
                let norm_op = utxo.outpoint.trim().to_ascii_lowercase().replace('_', ".");
                if relinquished.contains(&norm_op) || !seen_outpoints.insert(norm_op) {
                    continue;
                }
                let (tags, custom_instructions, output_description) =
                    extract_utxo_brc100_meta(utxo.derivation_json.as_deref());
                if !tags_match_query(&tags, &filter_tags, tag_query_any) {
                    continue;
                }
                let mut obj = json!({
                    "outpoint": utxo.outpoint,
                    "satoshis": utxo.satoshis,
                    "spendable": true,
                });
                if include_scripts {
                    if let Some(script) = script_bytes {
                        obj["lockingScript"] = Value::String(encode_hex(&script));
                    }
                }
                if include_tags {
                    obj["tags"] = json!(tags);
                }
                if include_custom_instructions {
                    if let Some(ci) = custom_instructions {
                        obj["customInstructions"] = Value::String(ci);
                    }
                }
                if let Some(desc) = output_description {
                    obj["outputDescription"] = Value::String(desc);
                }
                rows_out.push(obj);
            }

            // Also include any unspent BNT/IPT ledger rows for BNT/IPT baskets not yet in SQLite.
            if matches!(storage_basket.as_str(), "bntft" | "bntnft" | "iptft" | "iptnft") {
                for bnt_row in crate::bnt_native::list_bnt_outputs_for_basket(services, &summary, &storage_basket) {
                    let norm_op = bnt_row.outpoint.trim().to_ascii_lowercase().replace('_', ".");
                    if relinquished.contains(&norm_op) || !seen_outpoints.insert(norm_op) {
                        continue;
                    }
                    if !tags_match_query(&bnt_row.tags, &filter_tags, tag_query_any) {
                        continue;
                    }
                    let mut obj = json!({
                        "outpoint": bnt_row.outpoint,
                        "satoshis": bnt_row.satoshis,
                        "spendable": true,
                    });
                    if include_scripts {
                        obj["lockingScript"] = Value::String(bnt_row.locking_script_hex);
                    }
                    if include_tags {
                        obj["tags"] = json!(bnt_row.tags);
                    }
                    if include_custom_instructions {
                        obj["customInstructions"] = Value::String(bnt_row.custom_instructions);
                    }
                    obj["outputDescription"] = Value::String(bnt_row.output_description);
                    rows_out.push(obj);
                }
            }

            let total_outputs = rows_out.len();
            let page: Vec<Value> = rows_out.into_iter().skip(offset).take(limit).collect();
            json_reply(
                200,
                json!({
                    "totalOutputs": total_outputs,
                    "outputs": page,
                }),
            )
        }
        "listActions" => {
            let limit = body
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(50)
                .min(100) as usize;
            let offset = body.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
            let filter_labels: Vec<String> = body
                .get("labels")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(|s| s.trim().to_ascii_lowercase())
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            let label_query_all = body
                .get("labelQueryMode")
                .and_then(Value::as_str)
                .is_some_and(|m| m.eq_ignore_ascii_case("all"));
            let include_inputs = body
                .get("includeInputs")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let include_outputs = body
                .get("includeOutputs")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let fetch_limit = (offset.saturating_add(limit)).min(500).max(50);
            match services
                .engine
                .runtime_handle()
                .block_on(services.engine.read_activity_page(
                    &summary.account_id,
                    summary.generation,
                    None,
                    fetch_limit,
                )) {
                Ok(page) => {
                    let mut filtered: Vec<Value> = page
                        .rows
                        .into_iter()
                        .filter_map(|r| serde_json::to_value(r).ok())
                        .filter(|row| {
                            if filter_labels.is_empty() {
                                return true;
                            }
                            let row_labels: Vec<String> = row
                                .get("labels")
                                .and_then(Value::as_array)
                                .map(|a| {
                                    a.iter()
                                        .filter_map(Value::as_str)
                                        .map(|s| s.trim().to_ascii_lowercase())
                                        .collect()
                                })
                                .unwrap_or_default();
                            if label_query_all {
                                filter_labels
                                    .iter()
                                    .all(|q| row_labels.iter().any(|l| l == q))
                            } else {
                                filter_labels
                                    .iter()
                                    .any(|q| row_labels.iter().any(|l| l == q))
                            }
                        })
                        .map(|mut row| {
                            if let Some(obj) = row.as_object_mut() {
                                if include_inputs && !obj.contains_key("inputs") {
                                    obj.insert("inputs".into(), json!([]));
                                }
                                if include_outputs && !obj.contains_key("outputs") {
                                    obj.insert("outputs".into(), json!([]));
                                }
                            }
                            row
                        })
                        .collect();
                    let total = filtered.len();
                    let actions: Vec<Value> = filtered.drain(..).skip(offset).take(limit).collect();
                    json_reply(
                        200,
                        json!({
                            "totalActions": total,
                            "actions": actions,
                        }),
                    )
                }
                Err(e) => err_reply(500, "ENGINE_ERROR", &e.to_string()),
            }
        }

        "listCertificates" => {
            let certs = load_certificates(services, &summary.identity_key);
            let certifiers: Vec<String> = body
                .get("certifiers")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|v| v.as_str().map(ToString::to_string)).collect())
                .unwrap_or_default();
            let types: Vec<String> = body
                .get("types")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|v| v.as_str().map(ToString::to_string)).collect())
                .unwrap_or_default();
            let filtered: Vec<Value> = certs
                .into_iter()
                .filter(|c| {
                    let cert_ok = certifiers.is_empty()
                        || c.get("certifier").and_then(Value::as_str).is_some_and(|x| certifiers.iter().any(|q| q.eq_ignore_ascii_case(x)));
                    let type_ok = types.is_empty()
                        || c.get("type").and_then(Value::as_str).is_some_and(|x| types.iter().any(|q| q == x));
                    cert_ok && type_ok
                })
                .map(strip_internal_certificate_meta)
                .collect();
            json_reply(200, json!({ "totalCertificates": filtered.len(), "certificates": filtered }))
        }
        "acquireCertificate" => {
            let Some(cert_type) = body.get("type").and_then(Value::as_str) else {
                return err_reply(400, "INVALID_PARAM", "type is required");
            };
            let Some(certifier) = body.get("certifier").and_then(Value::as_str) else {
                return err_reply(400, "INVALID_PARAM", "certifier is required");
            };
            let mut acquired_remote: Option<Value> = None;
            if let Some(raw_certifier_url) = body
                .get("certifierUrl")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|u| !u.is_empty())
            {
                if !handcash_shell::bridge_protocol::is_allowed_https_or_loopback_url(raw_certifier_url) {
                    return err_reply(400, "INVALID_PARAM", "certifierUrl must be https:// or loopback http://");
                }
                if !services.is_network_disabled() {
                    let url = format!("{}/signCertificate", raw_certifier_url.trim_end_matches('/'));
                    let req_payload = json!({
                        "type": cert_type,
                        "subject": summary.identity_key,
                        "certifier": certifier,
                        "fields": body.get("fields").cloned().unwrap_or_else(|| json!({})),
                    });
                    if let Ok(client) = reqwest::blocking::Client::builder()
                        .timeout(std::time::Duration::from_secs(8))
                        .build()
                    {
                        if let Ok(resp) = client.post(&url).json(&req_payload).send() {
                            if resp.status().is_success() {
                                if let Ok(v) = resp.json::<Value>() {
                                    if v.get("serialNumber").and_then(Value::as_str).is_some() {
                                        acquired_remote = Some(v);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            let mut cert = if let Some(remote) = acquired_remote {
                remote
            } else {
                let Some(serial) = body.get("serialNumber").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
                    return err_reply(400, "INVALID_CERTIFICATE", "Verified BRC-52 certificate with serialNumber and signature is required");
                };
                let Some(sig) = body.get("signature").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
                    return err_reply(400, "INVALID_CERTIFICATE", "Certificate signature is required");
                };
                let mut obj = serde_json::Map::new();
                obj.insert("type".into(), json!(cert_type));
                obj.insert("serialNumber".into(), json!(serial));
                obj.insert("subject".into(), body.get("subject").cloned().unwrap_or_else(|| json!(summary.identity_key)));
                obj.insert("certifier".into(), json!(certifier));
                obj.insert("revocationOutpoint".into(), body.get("revocationOutpoint").cloned().unwrap_or_else(|| json!("0000000000000000000000000000000000000000000000000000000000000000.0")));
                obj.insert("fields".into(), body.get("fields").cloned().unwrap_or_else(|| json!({})));
                obj.insert("signature".into(), json!(sig));
                if let Some(kr) = body.get("keyringForSubject").filter(|v| v.is_object()) {
                    obj.insert("keyringForSubject".into(), kr.clone());
                }
                if let Some(kr) = body.get("keyring").filter(|v| v.is_object()) {
                    obj.insert("keyring".into(), kr.clone());
                }
                if let Some(rev) = body.get("keyringRevealer").filter(|v| v.is_string()) {
                    obj.insert("keyringRevealer".into(), rev.clone());
                }
                Value::Object(obj)
            };
            // HC-S15-05 / HC-S16-01: Verify BRC-52 signature, subject binding, and keyring before storing.
            if let Err((code, msg)) = verify_brc52_certificate_and_keyring(&cert, &summary.identity_key, Some(&deriver), false) {
                return err_reply(400, code, &msg);
            }
            let owner_origin = certificate_owner_origin(headers);
            if let Some(obj) = cert.as_object_mut() {
                obj.insert("_origin".into(), json!(owner_origin));
            }
            let mut certs = load_certificates(services, &summary.identity_key);
            certs.retain(|c| c.get("serialNumber") != cert.get("serialNumber"));
            certs.push(cert.clone());
            save_certificates(services, &summary.identity_key, &certs);
            json_reply(200, strip_internal_certificate_meta(cert))
        }
        "proveCertificate" => {
            let cert_arg = body.get("certificate").unwrap_or(&Value::Null);
            let serial = cert_arg
                .get("serialNumber")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let cert_type = cert_arg
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let certifier = cert_arg
                .get("certifier")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let fields_to_reveal: Vec<String> = body
                .get("fieldsToReveal")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|v| v.as_str().map(ToString::to_string)).collect())
                .unwrap_or_default();
            let verifier = body
                .get("verifier")
                .and_then(Value::as_str)
                .unwrap_or("anyone");
            // Look up the stored subject certificate + keyring (falling back to complete signed inline cert).
            let stored_cert = load_certificates(services, &summary.identity_key)
                .into_iter()
                .find(|c| {
                    c.get("serialNumber").and_then(Value::as_str) == Some(serial)
                        && (cert_type.is_empty()
                            || c.get("type").and_then(Value::as_str) == Some(cert_type))
                });
            let effective_cert = stored_cert.as_ref().unwrap_or(cert_arg);
            // HC-S15-05 / HC-S16-01: Never prove an unsigned, forged, or wrong-subject certificate.
            if let Err((code, msg)) = verify_brc52_certificate_and_keyring(
                effective_cert,
                &summary.identity_key,
                None,
                false,
            ) {
                return err_reply(400, code, &msg);
            }
            let source_keyring = stored_cert
                .as_ref()
                .and_then(|c| c.get("keyringForSubject").or_else(|| c.get("keyring")))
                .or_else(|| cert_arg.get("keyringForSubject").or_else(|| cert_arg.get("keyring")))
                .and_then(Value::as_object);
            let effective_certifier = if !certifier.is_empty() {
                certifier.to_string()
            } else {
                effective_cert
                    .get("certifier")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string()
            };
            if effective_certifier.is_empty() {
                return err_reply(400, "INVALID_CERTIFICATE", "Certificate certifier is required");
            }
            let certifier_cp = Counterparty::parse(Some(&effective_certifier), true);
            let verifier_cp = Counterparty::parse(Some(verifier), true);
            let mut keyring = serde_json::Map::new();
            for field in fields_to_reveal {
                let key_id = format!("{serial} {field}");
                // Real BRC-52 subject keyring decryption -> verifier re-encryption (no synthetic fallback).
                let Some(enc_b64) = source_keyring
                    .and_then(|kr| kr.get(&field))
                    .and_then(Value::as_str)
                else {
                    return err_reply(
                        400,
                        "INVALID_KEYRING",
                        &format!("Certificate is missing a verified subject keyring entry for '{field}'."),
                    );
                };
                let Ok(enc_bytes) = BASE64.decode(enc_b64.trim()) else {
                    return err_reply(
                        400,
                        "INVALID_KEYRING",
                        &format!("Certificate keyring entry for '{field}' is not valid base64."),
                    );
                };
                let field_key_bytes = match deriver.decrypt(
                    (2, "certificate field encryption"),
                    &key_id,
                    certifier_cp.clone(),
                    &enc_bytes,
                ) {
                    Ok(pt) => pt,
                    Err(e) => {
                        return err_reply(
                            400,
                            "KEYRING_DECRYPT_FAILED",
                            &format!("Failed to decrypt certificate field key '{field}': {e}"),
                        );
                    }
                };
                match deriver.encrypt(
                    (2, "certificate field encryption"),
                    &key_id,
                    verifier_cp.clone(),
                    &field_key_bytes,
                ) {
                    Ok(reencrypted) => {
                        keyring.insert(field, json!(BASE64.encode(&reencrypted)));
                    }
                    Err(e) => {
                        return err_reply(
                            400,
                            "KEYRING_ENCRYPT_FAILED",
                            &format!("Failed to encrypt field key '{field}' for verifier: {e}"),
                        );
                    }
                }
            }
            json_reply(200, json!({ "keyringForVerifier": keyring }))
        }
        "relinquishCertificate" => {
            let serial = body.get("serialNumber").and_then(Value::as_str).unwrap_or_default().trim();
            if serial.is_empty() {
                return err_reply(400, "INVALID_PARAM", "serialNumber is required");
            }
            let cert_type = body.get("type").and_then(Value::as_str).unwrap_or_default().trim();
            let certifier = body.get("certifier").and_then(Value::as_str).unwrap_or_default().trim();
            let caller_origin = certificate_owner_origin(headers);
            let own_subject = summary.identity_key.trim().to_ascii_lowercase();
            let mut certs = load_certificates(services, &summary.identity_key);
            let before = certs.len();
            // HC-S15-06: Scope relinquishCertificate strictly by subject + owning origin (and optional type/certifier).
            certs.retain(|c| {
                let serial_match = c.get("serialNumber").and_then(Value::as_str) == Some(serial);
                let type_match = cert_type.is_empty() || c.get("type").and_then(Value::as_str) == Some(cert_type);
                let certifier_match = certifier.is_empty()
                    || c.get("certifier")
                        .and_then(Value::as_str)
                        .is_some_and(|x| x.eq_ignore_ascii_case(certifier));
                let subject_match = c.get("subject")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.trim().eq_ignore_ascii_case(&own_subject));
                let stored_origin = c
                    .get("_origin")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_ascii_lowercase())
                    .unwrap_or_else(|| "wallet".to_string());
                let origin_match = stored_origin == caller_origin;
                !(serial_match && type_match && certifier_match && subject_match && origin_match)
            });
            save_certificates(services, &summary.identity_key, &certs);
            json_reply(200, json!({ "relinquished": certs.len() < before }))
        }
        "discoverByIdentityKey" => {
            let target_ik = body.get("identityKey").and_then(Value::as_str).unwrap_or_default();
            let mut certs: Vec<Value> = load_certificates(services, &summary.identity_key)
                .into_iter()
                .filter(|c| c.get("subject").and_then(Value::as_str).is_some_and(|s| s.eq_ignore_ascii_case(target_ik)))
                .map(strip_internal_certificate_meta)
                .collect();
            if let Some(overlay_url) = body
                .get("overlayUrl")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|u| handcash_shell::bridge_protocol::is_allowed_https_or_loopback_url(u) && !services.is_network_disabled())
            {
                if let Ok(client) = reqwest::blocking::Client::builder()
                    .timeout(std::time::Duration::from_secs(6))
                    .build()
                {
                    let url = format!("{}/lookup", overlay_url.trim_end_matches('/'));
                    let query = json!({ "service": "ls_identity", "query": { "identityKey": target_ik } });
                    if let Ok(resp) = client.post(&url).json(&query).send() {
                        if resp.status().is_success() {
                            if let Ok(v) = resp.json::<Value>() {
                                if let Some(arr) = v.get("certificates").and_then(Value::as_array) {
                                    for c in arr {
                                        if !verify_brc52_certificate_signature(c) {
                                            continue;
                                        }
                                        let ser = c.get("serialNumber");
                                        if !certs.iter().any(|e| e.get("serialNumber") == ser) {
                                            certs.push(strip_internal_certificate_meta(c.clone()));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            json_reply(200, json!({ "totalCertificates": certs.len(), "certificates": certs }))
        }
        "discoverByAttributes" => {
            let attrs = body.get("attributes").and_then(Value::as_object);
            let mut certs: Vec<Value> = load_certificates(services, &summary.identity_key)
                .into_iter()
                .filter(|c| {
                    let Some(want) = attrs else { return true; };
                    let Some(fields) = c.get("fields").and_then(Value::as_object) else { return false; };
                    want.iter().all(|(k, v)| fields.get(k) == Some(v))
                })
                .map(strip_internal_certificate_meta)
                .collect();
            if let Some(overlay_url) = body
                .get("overlayUrl")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|u| handcash_shell::bridge_protocol::is_allowed_https_or_loopback_url(u) && !services.is_network_disabled())
            {
                if let Ok(client) = reqwest::blocking::Client::builder()
                    .timeout(std::time::Duration::from_secs(6))
                    .build()
                {
                    let url = format!("{}/lookup", overlay_url.trim_end_matches('/'));
                    let query = json!({ "service": "ls_identity", "query": { "attributes": body.get("attributes").cloned().unwrap_or_else(|| json!({})) } });
                    if let Ok(resp) = client.post(&url).json(&query).send() {
                        if resp.status().is_success() {
                            if let Ok(v) = resp.json::<Value>() {
                                if let Some(arr) = v.get("certificates").and_then(Value::as_array) {
                                    for c in arr {
                                        if !verify_brc52_certificate_signature(c) {
                                            continue;
                                        }
                                        let ser = c.get("serialNumber");
                                        if !certs.iter().any(|e| e.get("serialNumber") == ser) {
                                            certs.push(strip_internal_certificate_meta(c.clone()));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            json_reply(200, json!({ "totalCertificates": certs.len(), "certificates": certs }))
        }
        "revealCounterpartyKeyLinkage" => {
            let Some(counterparty_str) = body.get("counterparty").and_then(Value::as_str) else {
                return err_reply(400, "INVALID_PARAM", "counterparty is required");
            };
            let Some(verifier_str) = body.get("verifier").and_then(Value::as_str) else {
                return err_reply(400, "INVALID_PARAM", "verifier is required");
            };
            let cp = Counterparty::parse(Some(counterparty_str), false);
            let verifier = Counterparty::parse(Some(verifier_str), false);
            let rev_time = crate::messagebox::iso_utc_from_ms(crate::state::now_ms());
            let linkage = match deriver.reveal_counterparty_secret(cp.clone()) {
                Ok(secret) => secret,
                Err(e) => return err_reply(400, "LINKAGE_ERROR", &e.to_string()),
            };
            let proof_bin = match deriver.generate_counterparty_linkage_proof(&cp) {
                Ok(p) => p,
                Err(e) => return err_reply(400, "LINKAGE_ERROR", &e.to_string()),
            };
            let enc_linkage = match deriver.encrypt(
                (2, "counterparty linkage revelation"),
                &rev_time,
                verifier.clone(),
                &linkage,
            ) {
                Ok(ct) => ct,
                Err(e) => return err_reply(400, "LINKAGE_ERROR", &e.to_string()),
            };
            let enc_proof = match deriver.encrypt(
                (2, "counterparty linkage revelation"),
                &rev_time,
                verifier,
                &proof_bin,
            ) {
                Ok(ct) => ct,
                Err(e) => return err_reply(400, "LINKAGE_ERROR", &e.to_string()),
            };
            json_reply(200, json!({
                "prover": summary.identity_key,
                "verifier": verifier_str,
                "counterparty": counterparty_str,
                "revelationTime": rev_time,
                "encryptedLinkage": enc_linkage,
                "encryptedLinkageProof": enc_proof,
            }))
        }
        "revealSpecificKeyLinkage" => {
            let (level, proto) = match parse_protocol(&body) {
                Ok(p) => p,
                Err(r) => return r,
            };
            let key_id = body.get("keyID").and_then(Value::as_str).unwrap_or_default();
            let counterparty_str = body.get("counterparty").and_then(Value::as_str).unwrap_or("self");
            let verifier_str = body.get("verifier").and_then(Value::as_str).unwrap_or("anyone");
            let cp = Counterparty::parse(Some(counterparty_str), false);
            let verifier = Counterparty::parse(Some(verifier_str), false);
            let linkage = match deriver.reveal_specific_secret((level, &proto), key_id, cp) {
                Ok(mac) => mac,
                Err(e) => return err_reply(400, "LINKAGE_ERROR", &e.to_string()),
            };
            let norm_proto = proto.trim().to_ascii_lowercase();
            let rev_proto = format!("specific linkage revelation {level} {norm_proto}");
            let enc_linkage = match deriver.encrypt((2, &rev_proto), key_id, verifier.clone(), &linkage) {
                Ok(ct) => ct,
                Err(e) => return err_reply(400, "LINKAGE_ERROR", &e.to_string()),
            };
            let enc_proof = match deriver.encrypt((2, &rev_proto), key_id, verifier, &[0u8]) {
                Ok(ct) => ct,
                Err(e) => return err_reply(400, "LINKAGE_ERROR", &e.to_string()),
            };
            let resolved_cp = match counterparty_str.trim() {
                "self" => summary.identity_key.clone(),
                "anyone" => handcash_primitives::keys::compress_point(
                    &handcash_primitives::keys::anyone_public_key_point(),
                )
                .map(|b| encode_hex(&b))
                .unwrap_or_else(|_| counterparty_str.to_string()),
                other => other.to_string(),
            };
            json_reply(200, json!({
                "prover": summary.identity_key,
                "verifier": verifier_str,
                "counterparty": resolved_cp,
                "protocolID": [level, proto],
                "keyID": key_id,
                "encryptedLinkage": enc_linkage,
                "encryptedLinkageProof": enc_proof,
                "proofType": 0,
            }))
        }
        "relinquishOutput" => {
            let Some(outpoint) = body.get("output").and_then(Value::as_str) else {
                return err_reply(400, "INVALID_PARAM", "output outpoint is required");
            };
            let key = format!("handcash.brc100.relinquished.{}", summary.identity_key);
            let mut list: Vec<String> = services
                .durable
                .get(&key)
                .and_then(|raw| serde_json::from_str(&raw).ok())
                .unwrap_or_default();
            if !list.iter().any(|x| x == outpoint) {
                list.push(outpoint.to_string());
                if let Ok(s) = serde_json::to_string(&list) {
                    let _ = services.durable.set(&key, &s, false);
                }
            }
            json_reply(200, json!({ "relinquished": true }))
        }
        "internalizeAction" => {
            let Some(tx_bytes) = parse_bytes(&body, "tx") else {
                return err_reply(400, "INVALID_PARAM", "tx (AtomicBEEF byte array) is required");
            };
            let beef = match handcash_bitcoin::beef::Beef::from_bytes(&tx_bytes) {
                Ok(b) => b,
                Err(e) => return err_reply(400, "INVALID_BEEF", &format!("Invalid AtomicBEEF: {e}")),
            };
            // HC-S15-02: Enforce unified W1.1 verify_beef_spv gate before crediting any outputs.
            let verified_txid = match services.engine.validate_incoming_beef(
                &summary.account_id,
                summary.generation,
                &tx_bytes,
            ) {
                Ok(tid) => tid,
                Err(e) => {
                    return err_reply(
                        400,
                        "INVALID_TX",
                        &format!("Incoming transaction rejected at SPV ingest: {e}"),
                    );
                }
            };
            if beef.atomic_txid.as_deref() != Some(verified_txid.as_str()) {
                return err_reply(
                    400,
                    "INVALID_BEEF",
                    "AtomicBEEF subject txid does not match verified SPV subject",
                );
            }
            let txid = Some(verified_txid.clone());
            let Some(subject_tx) = beef.find_tx(&verified_txid) else {
                return err_reply(
                    400,
                    "INVALID_BEEF",
                    "AtomicBEEF is missing its verified subject transaction",
                );
            };
            let subject_tx = Some(subject_tx);
            let origin = request_origin(headers).map(|o| normalize_origin_host(&o));
            let description = body
                .get("description")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Incoming action")
                .to_string();
            let rt = services.engine.runtime_handle();
            if let Some(ref tid) = txid {
                let _ = rt.block_on(services.engine.compact_and_store_internalized_beef(
                    &summary.account_id,
                    summary.generation,
                    tid.clone(),
                    tx_bytes.clone(),
                ));
                if let Some(tx) = subject_tx {
                    if let Ok(raw) = tx.to_bytes() {
                        let _ = rt.block_on(services.engine.upsert_tx_blob(
                            &summary.account_id,
                            summary.generation,
                            tid.clone(),
                            "raw_tx".into(),
                            raw,
                        ));
                    }
                }
                if !services.is_network_disabled() {
                    let _ = rt.block_on(services.engine.rebroadcast_tx_now(
                        &summary.account_id,
                        summary.generation,
                        tid.as_str(),
                    ));
                }
            }

            let mut credited_sats: u64 = 0;
            let mut internalized_item_count: usize = 0;
            if let (Some(ref tid), Some(tx), Some(outputs_arr)) = (
                &txid,
                subject_tx,
                body.get("outputs").and_then(Value::as_array),
            ) {
                for spec in outputs_arr {
                    let Some(vout) = spec.get("outputIndex").and_then(Value::as_u64).map(|v| v as u32) else {
                        continue;
                    };
                    let Some(tx_out) = tx.outputs.get(vout as usize) else {
                        continue;
                    };
                    let protocol = spec
                        .get("protocol")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    if protocol == "wallet payment" {
                        let rem = spec.get("paymentRemittance");
                        let prefix = rem.and_then(|r| r.get("derivationPrefix")).and_then(Value::as_str).unwrap_or_default().trim();
                        let suffix = rem.and_then(|r| r.get("derivationSuffix")).and_then(Value::as_str).unwrap_or_default().trim();
                        let sender = rem.and_then(|r| r.get("senderIdentityKey")).and_then(Value::as_str).unwrap_or_default().trim();
                        if prefix.is_empty() || suffix.is_empty() {
                            return err_reply(
                                400,
                                "INVALID_REMITTANCE",
                                &format!("wallet payment output {vout} is missing derivationPrefix/derivationSuffix"),
                            );
                        }
                        let sender_norm = sender.to_ascii_lowercase();
                        let is_self_sender = sender_norm.is_empty()
                            || sender_norm == "self"
                            || sender_norm == summary.identity_key.to_ascii_lowercase();
                        let counterparty = if is_self_sender {
                            handcash_primitives::keys::Counterparty::SelfParty
                        } else if sender_norm == "anyone" {
                            handcash_primitives::keys::Counterparty::Anyone
                        } else {
                            handcash_primitives::keys::Counterparty::PublicKeyHex(sender.to_string())
                        };
                        let key_id = format!("{prefix} {suffix}");
                        let expected_lock = match deriver
                            .derive_public_key(
                                handcash_engine::send::BRC29_PROTOCOL,
                                &key_id,
                                counterparty,
                                true,
                            )
                            .map(|pk| handcash_bitcoin::signer::p2pkh_locking_script_from_pubkey(&pk))
                        {
                            Ok(lock) => lock,
                            Err(e) => {
                                return err_reply(
                                    400,
                                    "INVALID_REMITTANCE",
                                    &format!("Failed to derive BRC-29 key for output {vout}: {e}"),
                                );
                            }
                        };
                        if !handcash_bitcoin::recover::script_pays_lock(&tx_out.locking_script, &expected_lock) {
                            return err_reply(
                                400,
                                "INVALID_REMITTANCE",
                                &format!("wallet payment output {vout} locking script does not match derived BRC-29 key"),
                            );
                        }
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
                            "derivationPrefix": prefix,
                            "derivationSuffix": suffix,
                            "senderIdentityKey": sender,
                            "hygieneTier": "tier1_counterparty_hash_locked",
                            "provenance": provenance,
                            "privacyContext": privacy_context,
                        })
                        .to_string();
                        let outpoint = format!("{tid}.{vout}");
                        let utxo = handcash_storage::UtxoRecord {
                            outpoint: outpoint.clone(),
                            txid: tid.clone(),
                            vout,
                            satoshis: tx_out.satoshis,
                            basket: "default".into(),
                            state: handcash_storage::UtxoState::Spendable,
                            is_change: true,
                            derivation_json: Some(deriv_json),
                            script_blob_hash: None,
                            spent_by_txid: None,
                        };
                        if rt
                            .block_on(services.engine.upsert_utxo_with_script(
                                &summary.account_id,
                                summary.generation,
                                utxo,
                                Some(tx_out.locking_script.clone()),
                            ))
                            .is_ok()
                        {
                            if let Some(pkh) = handcash_storage::pub_key_hash_hex_from_p2pkh(&tx_out.locking_script) {
                                if let Ok(key_state) = services.engine.record_incoming_key_funding(
                                    &summary.account_id,
                                    summary.generation,
                                    &pkh,
                                    "tier1_counterparty_hash_locked",
                                    provenance,
                                    Some("brc29_inbox"),
                                    Some(&privacy_context),
                                ) {
                                    // BRC-264 §4.3: unsolicited sub-economic dust to a retired/exposed key -> quarantine.
                                    let policy = handcash_engine::BillPolicy::default();
                                    if key_state == "exposed" && tx_out.satoshis < policy.dust_threshold_sats {
                                        let _ = services.engine.quarantine_utxo(
                                            &summary.account_id,
                                            summary.generation,
                                            &outpoint,
                                        );
                                    }
                                }
                            }
                            credited_sats = credited_sats.saturating_add(tx_out.satoshis);
                        }
                    } else if protocol == "basket insertion" {
                        let rem = spec.get("insertionRemittance");
                        let raw_basket = rem
                            .and_then(|r| r.get("basket"))
                            .and_then(Value::as_str)
                            .unwrap_or("1sat");
                        let basket = resolve_brc100_storage_basket(raw_basket);
                        let tags: Vec<String> = rem
                            .and_then(|r| r.get("tags"))
                            .and_then(Value::as_array)
                            .map(|a| a.iter().filter_map(|v| v.as_str().map(ToString::to_string)).collect())
                            .unwrap_or_default();
                        let custom_instructions = rem
                            .and_then(|r| r.get("customInstructions"))
                            .and_then(Value::as_str)
                            .map(ToString::to_string);
                        let deriv_json = build_brc100_utxo_meta_json(
                            custom_instructions.as_deref(),
                            &tags,
                            Some(description.as_str()),
                        );
                        let utxo = handcash_storage::UtxoRecord {
                            outpoint: format!("{tid}.{vout}"),
                            txid: tid.clone(),
                            vout,
                            satoshis: tx_out.satoshis,
                            basket: basket.clone(),
                            state: handcash_storage::UtxoState::Spendable,
                            is_change: false,
                            derivation_json: Some(deriv_json),
                            script_blob_hash: None,
                            spent_by_txid: None,
                        };
                        let _ = rt.block_on(services.engine.upsert_utxo_with_script(
                            &summary.account_id,
                            summary.generation,
                            utxo,
                            Some(tx_out.locking_script.clone()),
                        ));
                        if basket == "1sat" || handcash_bitcoin::ord::has_ord_envelope(&tx_out.locking_script) {
                            persist_and_record_item_output(
                                services,
                                &summary,
                                tid,
                                vout,
                                &basket,
                                &tx_out.locking_script,
                                Some(tx),
                                Some(tx_bytes.as_slice()),
                                custom_instructions.as_deref(),
                                &tags,
                                Some(description.as_str()),
                                origin.as_deref(),
                                "receive-collectable",
                            );
                            internalized_item_count += 1;
                        } else if basket == "bntnft" || basket == "bntft" {
                            if crate::bnt_native::persist_internalized_bnt_output(
                                services,
                                &summary,
                                &beef,
                                tid,
                                vout,
                                tx_out,
                                &basket,
                                custom_instructions.as_deref(),
                                &tags,
                                &description,
                                origin.as_deref(),
                            ) {
                                internalized_item_count += 1;
                            }
                        }
                    }
                }
            }

            if credited_sats > 0 {
                if let Ok(bal) = rt.block_on(
                    services
                        .engine
                        .read_balance(&summary.account_id, summary.generation),
                ) {
                    services.persist_last_trusted_balance(&summary, bal.displayed_sats);
                }
            }
            if credited_sats > 0 {
                services.engine.spawn_inbox_sweep_if_ready(
                    summary.account_id.clone(),
                    summary.generation,
                );
            }
            if credited_sats > 0 || internalized_item_count == 0 {
                let id = txid
                    .as_deref()
                    .map(|t| format!("internalize:{t}"))
                    .unwrap_or_else(|| format!("internalize:{}", crate::state::now_ms()));
                services.record_app_activity(
                    &summary,
                    json!({
                        "id": id,
                        "kind": "earned",
                        "method": "internalizeAction",
                        "origin": origin,
                        "txid": txid,
                        "sats": credited_sats as i64,
                        "status": "complete",
                        "description": description,
                        "at": crate::state::now_ms(),
                    }),
                );
            } else {
                services.notify_snapshot_changed();
            }
            json_reply(200, json!({
                "accepted": true,
                "txCount": beef.txs.len(),
            }))
        }
        "createAction" => {
            let no_send = body
                .get("options")
                .and_then(|o| o.get("noSend"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let sign_and_process = body
                .get("options")
                .and_then(|o| o.get("signAndProcess"))
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let parsed_outputs = match parse_brc100_outputs(&body) {
                Ok(v) => v,
                Err(reply) => return reply,
            };
            let description = body
                .get("description")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("BRC-100 action")
                .to_string();
            let canonical_origin = request_origin(headers).map(|o| canonical_origin_grant_key(&o));
            let origin = request_origin(headers).map(|o| normalize_origin_host(&o));
            let reference = encode_hex(&handcash_primitives::encoding::sha256(
                format!("act:{}:{}:{}", summary.identity_key, crate::state::now_ms(), encode_hex(&handcash_primitives::keys::SecretKeyBytes::random().as_bytes()[..8])).as_bytes(),
            )[..16]);
            if parsed_outputs.is_empty() {
                return err_reply(
                    400,
                    "INVALID_PARAM",
                    "createAction requires at least one output.",
                );
            }
            if sign_and_process {
                match execute_brc100_outputs(
                    services,
                    &summary,
                    &parsed_outputs,
                    &description,
                    origin.clone(),
                    !no_send,
                    None,
                ) {
                    Ok(sent) => {
                        let mut pending = pending_actions().lock().unwrap_or_else(|e| e.into_inner());
                        pending.insert(
                            reference,
                            PendingActionState {
                                signed: true,
                                signing: false,
                                account_id: summary.account_id.clone(),
                                generation: summary.generation,
                                reservation_intent_id: None,
                                reserved_utxos: Vec::new(),
                                outputs: parsed_outputs,
                                description,
                                origin: canonical_origin.or(origin),
                                no_send,
                            },
                        );
                        json_reply(200, brc100_action_reply_payload(&sent, no_send, true))
                    }
                    Err(e) => err_reply(400, "ACTION_FAILED", &e),
                }
            } else {
                let specs: Vec<handcash_engine::SendOutputSpec> =
                    parsed_outputs.iter().map(|o| o.spec.clone()).collect();
                let intent_id = format!("brc100-draft-{reference}");
                let reserved_utxos = match services.engine.reserve_action_utxos(
                    &summary.account_id,
                    summary.generation,
                    &intent_id,
                    &specs,
                    handcash_engine::send::DEFAULT_SAT_PER_KB,
                    300_000,
                    &deriver,
                ) {
                    Ok(r) => r,
                    Err(e) => return err_reply(400, "ACTION_FAILED", &e.to_string()),
                };
                let draft_tx_bytes: Vec<u8> = {
                    let mut inputs: Vec<handcash_bitcoin::tx::TxInput> = reserved_utxos
                        .iter()
                        .filter_map(|u| {
                            let (txid, vout_s) = u.outpoint.split_once('.')?;
                            let vout = vout_s.parse::<u32>().ok()?;
                            Some(handcash_bitcoin::tx::TxInput {
                                prev_txid: txid.to_string(),
                                prev_vout: vout,
                                unlocking_script: Vec::new(),
                                sequence: 0xffff_ffff,
                            })
                        })
                        .collect();
                    if let Some(extra_inputs) = body.get("inputs").and_then(Value::as_array) {
                        for inp in extra_inputs {
                            if let Some(op) = inp.get("outpoint").and_then(Value::as_str) {
                                let norm = op.replace('_', ".");
                                if let Some((txid, vout_s)) = norm.split_once('.') {
                                    if let Ok(vout) = vout_s.parse::<u32>() {
                                        let script = inp
                                            .get("unlockingScript")
                                            .and_then(Value::as_str)
                                            .and_then(|h| decode_hex(h).ok())
                                            .unwrap_or_default();
                                        let seq = inp
                                            .get("sequenceNumber")
                                            .and_then(Value::as_u64)
                                            .map(|n| n as u32)
                                            .unwrap_or(0xffff_ffff);
                                        inputs.push(handcash_bitcoin::tx::TxInput {
                                            prev_txid: txid.to_string(),
                                            prev_vout: vout,
                                            unlocking_script: script,
                                            sequence: seq,
                                        });
                                    }
                                }
                            }
                        }
                    }
                    let outputs: Vec<handcash_bitcoin::tx::TxOutput> = parsed_outputs
                        .iter()
                        .map(|o| handcash_bitcoin::tx::TxOutput {
                            satoshis: o.spec.satoshis,
                            locking_script: o.spec.locking_script.clone(),
                        })
                        .collect();
                    let tx = handcash_bitcoin::tx::Transaction {
                        version: 1,
                        inputs,
                        outputs,
                        lock_time: 0,
                    };
                    tx.to_bytes().unwrap_or_default()
                };
                let mut pending = pending_actions().lock().unwrap_or_else(|e| e.into_inner());
                pending.insert(
                    reference.clone(),
                    PendingActionState {
                        signed: false,
                        signing: false,
                        account_id: summary.account_id.clone(),
                        generation: summary.generation,
                        reservation_intent_id: Some(intent_id),
                        reserved_utxos,
                        outputs: parsed_outputs,
                        description,
                        origin: canonical_origin.or(origin),
                        no_send,
                    },
                );
                json_reply(200, json!({
                    "signableTransaction": { "reference": reference, "tx": draft_tx_bytes },
                }))
            }
        }
        "signAction" => {
            let Some(reference) = body.get("reference").and_then(Value::as_str) else {
                return err_reply(400, "INVALID_PARAM", "reference is required");
            };
            let (account_id, generation, reservation, outputs, description, origin, no_send) = {
                let mut pending = pending_actions().lock().unwrap_or_else(|e| e.into_inner());
                let Some(entry) = pending.get_mut(reference) else {
                    return err_reply(404, "UNKNOWN_REFERENCE", "Unknown signableTransaction reference.");
                };
                if entry.signed {
                    return err_reply(409, "ALREADY_SIGNED", "Action has already been signed.");
                }
                if entry.signing {
                    return err_reply(409, "SIGNING_IN_PROGRESS", "Action is already being signed.");
                }
                if entry.account_id != summary.account_id || entry.generation != summary.generation {
                    return err_reply(409, "SESSION_CHANGED", "Action belongs to another wallet session.");
                }
                if let Some(ref draft_origin) = entry.origin {
                    if origin_str.is_empty()
                        || canonical_origin_grant_key(draft_origin) != canonical_origin_grant_key(&origin_str)
                    {
                        return err_reply(403, "ORIGIN_MISMATCH", "Action belongs to another application origin.");
                    }
                }
                entry.signing = true;
                let res = entry
                    .reservation_intent_id
                    .clone()
                    .map(|id| (id, entry.reserved_utxos.clone()));
                (
                    entry.account_id.clone(),
                    entry.generation,
                    res,
                    entry.outputs.clone(),
                    entry.description.clone(),
                    entry.origin.clone(),
                    entry.no_send,
                )
            };
            if outputs.is_empty() {
                if let Some((ref intent_id, _)) = reservation {
                    let _ = services.engine.release_action_reservation(&account_id, generation, intent_id);
                }
                let mut pending = pending_actions().lock().unwrap_or_else(|e| e.into_inner());
                pending.remove(reference);
                return err_reply(
                    400,
                    "INVALID_PARAM",
                    "signAction requires at least one output; cannot fabricate a transaction.",
                );
            }
            let intent_for_cleanup = reservation.as_ref().map(|(id, _)| id.clone());
            match execute_brc100_outputs(
                services,
                &summary,
                &outputs,
                &description,
                origin,
                !no_send,
                reservation,
            ) {
                Ok(sent) => {
                    let mut pending = pending_actions().lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(entry) = pending.get_mut(reference) {
                        entry.signed = true;
                        entry.signing = false;
                        entry.reservation_intent_id = None;
                        entry.reserved_utxos.clear();
                    }
                    json_reply(200, brc100_action_reply_payload(&sent, no_send, false))
                }
                Err(e) => {
                    if let Some(intent_id) = intent_for_cleanup {
                        let _ = services.engine.release_action_reservation(&account_id, generation, &intent_id);
                    }
                    let mut pending = pending_actions().lock().unwrap_or_else(|e| e.into_inner());
                    pending.remove(reference);
                    err_reply(400, "ACTION_FAILED", &e)
                }
            }
        }
        "abortAction" => {
            let Some(reference) = body.get("reference").and_then(Value::as_str) else {
                return err_reply(400, "INVALID_PARAM", "reference is required");
            };
            let mut pending = pending_actions().lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = pending.get(reference) {
                if entry.signed {
                    return err_reply(409, "ALREADY_SIGNED", "Cannot abort an already signed action.");
                }
                if entry.signing {
                    return err_reply(409, "SIGNING_IN_PROGRESS", "Cannot abort an action while signing is in progress.");
                }
            }
            let removed = if let Some(entry) = pending.remove(reference) {
                if let Some(intent_id) = entry.reservation_intent_id {
                    let _ = services.engine.release_action_reservation(
                        &entry.account_id,
                        entry.generation,
                        &intent_id,
                    );
                }
                true
            } else {
                false
            };
            json_reply(200, json!({ "aborted": removed }))
        }
        "issueBntAsset" => {
            let origin = request_origin(headers).map(|o| normalize_origin_host(&o));
            crate::bnt_native::issue_bnt_asset(services, &summary, &deriver, &body, origin)
        }
        "issueCountersignedAsset" => {
            let origin = request_origin(headers).map(|o| normalize_origin_host(&o));
            crate::bnt_native::issue_countersigned_asset(services, &summary, &deriver, &body, origin)
        }
        "mintBntAsset" => {
            let origin = request_origin(headers).map(|o| normalize_origin_host(&o));
            crate::bnt_native::mint_bnt_asset(services, &summary, &deriver, &body, origin)
        }
        "transferBntAsset" => {
            let origin = request_origin(headers).map(|o| normalize_origin_host(&o));
            crate::bnt_native::transfer_bnt_asset(services, &summary, &deriver, &body, origin)
        }
        "transferCountersignedAsset" => {
            let origin = request_origin(headers).map(|o| normalize_origin_host(&o));
            crate::bnt_native::transfer_countersigned_asset(services, &summary, &deriver, &body, origin)
        }
        "retireCountersignedAsset" => {
            let origin = request_origin(headers).map(|o| normalize_origin_host(&o));
            crate::bnt_native::retire_countersigned_asset(services, &summary, &deriver, &body, origin)
        }
        "renewCountersignedBeacon" => {
            let origin = request_origin(headers).map(|o| normalize_origin_host(&o));
            crate::bnt_native::renew_ipt_beacon(services, &summary, &deriver, &body, origin)
        }
        "releaseCountersignedBeacon" => {
            let origin = request_origin(headers).map(|o| normalize_origin_host(&o));
            crate::bnt_native::release_ipt_beacon(services, &summary, &deriver, &body, origin)
        }
        "claimReleasedIptAsset" => {
            let origin = request_origin(headers).map(|o| normalize_origin_host(&o));
            crate::bnt_native::claim_released_ipt_asset(services, &summary, &deriver, &body, origin)
        }
        "listBntAssets" => crate::bnt_native::list_bnt_assets(services, &summary),
        "listCountersignedAssets" => crate::bnt_native::list_countersigned_assets(services, &summary),
        "createMarketListingAdvert" => crate::market_native::create_market_listing_advert(services, &summary, &deriver, &body),
        "createCancelMarketListingAdvert" => crate::market_native::create_cancel_market_listing_advert(services, &summary, &deriver, &body),
        "createMarketPurchaseIntent" => crate::market_native::create_market_purchase_intent_endpoint(&summary, &deriver, &body),
        "verifyMarketListingProvenance" => crate::market_native::verify_market_listing_provenance(&body),
        "getMarketListingStatus" => crate::market_native::get_market_listing_status(services, &summary, &body),
        "getMarketSettlementReceipt" => crate::market_native::get_market_settlement_receipt(services, &summary, &deriver, &body),
        "markMarketListingPublished" => crate::market_native::mark_market_listing_published(services, &summary, &body),
        "markMarketListingPublishFailed" => crate::market_native::mark_market_listing_publish_failed(services, &summary, &body),
        "purchaseMarketListing" => crate::market_native::purchase_market_listing(services, &summary, &deriver, &body),
        "createDirectOffer" => {
            let origin = request_origin(headers).map(|o| normalize_origin_host(&o));
            crate::direct_offer_native::create_direct_offer(services, &summary, &deriver, &body, origin)
        }
        "buyDirectOffer" => {
            let origin = request_origin(headers).map(|o| normalize_origin_host(&o));
            crate::direct_offer_native::buy_direct_offer(services, &summary, &deriver, &body, origin)
        }
        "cancelDirectOffer" => {
            let origin = request_origin(headers).map(|o| normalize_origin_host(&o));
            crate::direct_offer_native::cancel_direct_offer(services, &summary, &deriver, &body, origin)
        }
        "collectDirectOfferProceeds" => {
            let origin = request_origin(headers).map(|o| normalize_origin_host(&o));
            crate::direct_offer_native::collect_direct_offer_proceeds(services, &summary, &body, origin)
        }
        "listDirectOffers" => crate::direct_offer_native::list_direct_offers(services, &summary),
        "getLegacyAddress" => json_reply(
            200,
            json!({
                "address": summary.address,
                "identityKey": summary.identity_key,
                "handle": handcash_primitives::vault::sanitize_vault_handle(&summary.handle),
                "chain": summary.chain,
            }),
        ),
        "refreshLegacyAddress" => err_reply(
            403,
            "MIGRATION_PENDING_REVIEW_UNAVAILABLE",
            "Refreshing the wallet from an app is no longer available. Use Refresh in HandCash, or migrate with the reviewed key import.",
        ),
        "listMigrationTxids" => {
            let txids = read_migration_txids(services, &summary);
            json_reply(200, json!({ "txids": txids }))
        }
        "openKeyRecovery" => {
            let hints = parse_recovery_hints(body.get("hints"));
            let has_valid_hints = hints.is_some();
            if let Some(h) = hints {
                crate::legacy_import::remember_recovery_hints(h);
            }
            crate::legacy_import::request_import_kind(crate::ui_helpers::ImportSourceKind::HandCash);
            services.notify_snapshot_changed();
            crate::platform::focus_app_window();
            json_reply(
                200,
                json!({
                    "opened": true,
                    "kind": "handcash",
                    "hints": if has_valid_hints { "accepted" } else { "none" },
                }),
            )
        }
        "beginHandCashImport" => {
            let origin = pre_resolved
                .map(|c| c.principal_key.clone())
                .or_else(|| request_origin(headers))
                .unwrap_or_default();
            begin_handcash_import(services, &origin, &summary)
        }
        "completeHandCashImport" => {
            let origin = pre_resolved
                .map(|c| c.principal_key.clone())
                .or_else(|| request_origin(headers))
                .unwrap_or_default();
            complete_handcash_import(services, &origin, &summary, &body)
        }
        "claimCloudHandle" => claim_cloud_handle(services, &summary, &deriver, &body),
        "clearClaimedCloudHandle" => clear_claimed_cloud_handle_with_body(services, &summary, &body),
        "getClaimedCloudHandle" => get_claimed_cloud_handle_verified(services, &summary),
        "issueHandle" => {
            let origin = request_origin(headers).unwrap_or_default();
            issue_handle_certificate(services, &origin, &summary, &deriver, &body)
        }
        "createAdminIdentityProof" => {
            let origin = request_origin(headers).unwrap_or_default();
            create_admin_identity_proof(services, &origin, &deriver, &body)
        }
        "createAdminRequestSignature" => {
            let origin = request_origin(headers).unwrap_or_default();
            create_admin_request_signature(services, &origin, &deriver, &body)
        }
        "listAssetProfiles" => json_reply(200, crate::coin_wallet::list_asset_profiles_payload(services)),
        "getCoinAddress" => {
            let coin = match crate::coin_wallet::parse_brc213_chain(body.get("chain").and_then(Value::as_str)) {
                Ok(c) => c,
                Err(e) => return err_reply(400, "COIN_UNSUPPORTED_CHAIN", &e),
            };
            match crate::coin_wallet::get_coin_address_payload(services, coin) {
                Ok(v) => json_reply(200, v),
                Err(e) => err_reply(400, "ACTION_FAILED", &e),
            }
        }
        "listCoins" => {
            let coin = match crate::coin_wallet::parse_brc213_chain(body.get("chain").and_then(Value::as_str)) {
                Ok(c) => c,
                Err(e) => return err_reply(400, "COIN_UNSUPPORTED_CHAIN", &e),
            };
            let refresh = body.get("refresh").and_then(Value::as_bool).unwrap_or(false);
            let state = if refresh && !services.is_network_disabled() {
                services
                    .engine
                    .runtime_handle()
                    .block_on(crate::coin_wallet::refresh_coin_wallet(services, coin, None))
                    .unwrap_or_else(|_| crate::coin_wallet::read_coin_state(services, &summary, coin))
            } else {
                crate::coin_wallet::read_coin_state(services, &summary, coin)
            };
            match crate::coin_wallet::list_coins_payload(services, &summary, coin, &state) {
                Ok(v) => json_reply(200, v),
                Err(e) => err_reply(400, "ACTION_FAILED", &e),
            }
        }
        "sendCoins" => {
            let coin = match crate::coin_wallet::parse_brc213_chain(body.get("chain").and_then(Value::as_str)) {
                Ok(c) => c,
                Err(e) => return err_reply(400, "COIN_UNSUPPORTED_CHAIN", &e),
            };
            let Some(address) = body.get("address").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
                return err_reply(400, "INVALID_PARAM", "address is required");
            };
            let Some(amount) = body
                .get("amount")
                .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok())))
            else {
                return err_reply(400, "INVALID_PARAM", "amount (integer base units) is required");
            };
            let reference = body.get("reference").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
            if reference.is_some_and(|r| r.len() > 128) {
                return err_reply(400, "COIN_BAD_ARGS", "reference must be at most 128 characters");
            }
            let recipient_ik = body
                .get("recipientIdentityKey")
                .or_else(|| body.get("identityKey"))
                .and_then(Value::as_str);
            let origin = request_origin(headers).map(|o| normalize_origin_host(&o));
            match services
                .engine
                .runtime_handle()
                .block_on(crate::coin_wallet::send_coin_payment_async(
                    services,
                    coin,
                    address,
                    amount,
                    recipient_ik,
                    reference,
                    origin.as_deref(),
                    None,
                )) {
                Ok(res) => json_reply(200, json!(res)),
                Err(e) => err_reply(400, "ACTION_FAILED", &e),
            }
        }
        "getLtcDepositAddress" => match crate::coin_wallet::get_ltc_deposit_address_payload(services) {
            Ok(v) => json_reply(200, v),
            Err(e) => err_reply(400, "ACTION_FAILED", &e),
        },
        "listLtcDeposits" => {
            let refresh = body.get("refresh").and_then(Value::as_bool).unwrap_or(false);
            let state = if refresh && !services.is_network_disabled() {
                services
                    .engine
                    .runtime_handle()
                    .block_on(crate::coin_wallet::refresh_coin_wallet(
                        services,
                        crate::machines::MarketCoin::Ltc,
                        None,
                    ))
                    .unwrap_or_else(|_| {
                        crate::coin_wallet::read_coin_state(services, &summary, crate::machines::MarketCoin::Ltc)
                    })
            } else {
                crate::coin_wallet::read_coin_state(services, &summary, crate::machines::MarketCoin::Ltc)
            };
            match crate::coin_wallet::list_ltc_deposits_payload(services, &summary, &state) {
                Ok(v) => json_reply(200, v),
                Err(e) => err_reply(400, "ACTION_FAILED", &e),
            }
        }
        "withdrawLtc" => {
            let Some(address) = body.get("address").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
                return err_reply(400, "INVALID_PARAM", "address is required");
            };
            let Some(amount) = body
                .get("litoshi")
                .or_else(|| body.get("amount"))
                .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok())))
            else {
                return err_reply(400, "INVALID_PARAM", "litoshi (integer) is required");
            };
            let reference = body.get("reference").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
            if reference.is_some_and(|r| r.len() > 128) {
                return err_reply(400, "COIN_BAD_ARGS", "reference must be at most 128 characters");
            }
            let origin = request_origin(headers).map(|o| normalize_origin_host(&o));
            match services
                .engine
                .runtime_handle()
                .block_on(crate::coin_wallet::send_coin_payment_async(
                    services,
                    crate::machines::MarketCoin::Ltc,
                    address,
                    amount,
                    None,
                    reference,
                    origin.as_deref(),
                    None,
                )) {
                Ok(res) => json_reply(
                    200,
                    json!({
                        "ltcTxid": res.txid,
                        "txid": res.txid,
                        "litoshi": res.amount,
                        "fee": res.fee,
                        "status": res.status,
                    }),
                ),
                Err(e) => err_reply(400, "ACTION_FAILED", &e),
            }
        }
        "getArcUsdAddress" => match crate::arc_usd::get_arc_usd_address(services) {
            Ok(v) => json_reply(200, v),
            Err(e) => err_reply(400, "ACTION_FAILED", &e),
        },
        "listArcUsd" => {
            match services
                .engine
                .runtime_handle()
                .block_on(crate::arc_usd::list_arc_usd_async(services, None))
            {
                Ok(v) => json_reply(200, v),
                Err(e) => err_reply(400, "ACTION_FAILED", &e),
            }
        }
        "sendArcUsd" => {
            let Some(to) = body
                .get("to")
                .or_else(|| body.get("address"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return err_reply(400, "INVALID_PARAM", "to (0x address) is required");
            };
            let Some(raw_amt) = body.get("amount").or_else(|| body.get("atoms")) else {
                return err_reply(400, "INVALID_PARAM", "amount (atoms) is required");
            };
            let atoms_str = match raw_amt {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                _ => return err_reply(400, "INVALID_PARAM", "amount must be integer atoms"),
            };
            let atoms = match crate::arc_usd::parse_positive_atoms(&atoms_str) {
                Ok(a) => a,
                Err(e) => return err_reply(400, "INVALID_PARAM", &e),
            };
            let origin = request_origin(headers).map(|o| normalize_origin_host(&o));
            match services
                .engine
                .runtime_handle()
                .block_on(crate::arc_usd::send_arc_usd_async(
                    services,
                    to,
                    atoms,
                    origin.as_deref(),
                    None,
                )) {
                Ok(res) => json_reply(200, json!(res)),
                Err(e) => err_reply(400, "ACTION_FAILED", &e),
            }
        }
        "planArcUsdcFractionalize" => {
            let chain_id = body.get("chainId").and_then(Value::as_u64).unwrap_or(0);
            let tx_hash = body.get("txHash").and_then(Value::as_str).unwrap_or_default();
            let log_index = body.get("logIndex").and_then(Value::as_u64).unwrap_or(0);
            let atoms_str = body
                .get("atoms")
                .or_else(|| body.get("amount"))
                .map(|v| match v {
                    Value::String(s) => s.clone(),
                    Value::Number(n) => n.to_string(),
                    _ => String::new(),
                })
                .unwrap_or_default();
            let token_addr = body.get("tokenAddress").and_then(Value::as_str);
            match crate::arc_usd::plan_arc_usdc_fractionalize(services, chain_id, tx_hash, log_index, &atoms_str, token_addr) {
                Ok(v) => json_reply(200, v),
                Err(e) => err_reply(400, "ACTION_FAILED", &e),
            }
        }
        "executeArcUsdcFractionalize" => {
            let chain_id = body.get("chainId").and_then(Value::as_u64).unwrap_or(0);
            let tx_hash = body.get("txHash").and_then(Value::as_str).unwrap_or_default();
            let log_index = body.get("logIndex").and_then(Value::as_u64).unwrap_or(0);
            let atoms_str = body
                .get("atoms")
                .or_else(|| body.get("amount"))
                .map(|v| match v {
                    Value::String(s) => s.clone(),
                    Value::Number(n) => n.to_string(),
                    _ => String::new(),
                })
                .unwrap_or_default();
            let token_addr = body.get("tokenAddress").and_then(Value::as_str);
            match services
                .engine
                .runtime_handle()
                .block_on(crate::arc_usd::execute_arc_usdc_fractionalize(services, chain_id, tx_hash, log_index, &atoms_str, token_addr, None))
            {
                Ok(v) => json_reply(200, v),
                Err(e) => err_reply(400, "ACTION_FAILED", &e),
            }
        }
        "planArcUsdcRedeem" => {
            let chain_id = body.get("chainId").and_then(Value::as_u64).unwrap_or(0);
            let atoms_str = body
                .get("atoms")
                .or_else(|| body.get("amount"))
                .map(|v| match v {
                    Value::String(s) => s.clone(),
                    Value::Number(n) => n.to_string(),
                    _ => String::new(),
                })
                .unwrap_or_default();
            let to = body.get("to").or_else(|| body.get("address")).and_then(Value::as_str).unwrap_or_default();
            match crate::arc_usd::plan_arc_usdc_redeem(services, chain_id, &atoms_str, to) {
                Ok(v) => json_reply(200, v),
                Err(e) => err_reply(400, "ACTION_FAILED", &e),
            }
        }
        "executeArcUsdcRedeem" => {
            let chain_id = body.get("chainId").and_then(Value::as_u64).unwrap_or(0);
            let atoms_str = body
                .get("atoms")
                .or_else(|| body.get("amount"))
                .map(|v| match v {
                    Value::String(s) => s.clone(),
                    Value::Number(n) => n.to_string(),
                    _ => String::new(),
                })
                .unwrap_or_default();
            let to = body.get("to").or_else(|| body.get("address")).and_then(Value::as_str).unwrap_or_default();
            match services
                .engine
                .runtime_handle()
                .block_on(crate::arc_usd::execute_arc_usdc_redeem(services, chain_id, &atoms_str, to, None))
            {
                Ok(v) => json_reply(200, v),
                Err(e) => err_reply(400, "ACTION_FAILED", &e),
            }
        }
        "listArcUsdcWrapClaims" => match crate::arc_usd::list_arc_usdc_wrap_claims(services) {
            Ok(v) => json_reply(200, v),
            Err(e) => err_reply(400, "ACTION_FAILED", &e),
        },
        "getArcUsdcWrapSpendable" => match crate::arc_usd::get_arc_usdc_wrap_spendable(services) {
            Ok(v) => json_reply(200, v),
            Err(e) => err_reply(400, "ACTION_FAILED", &e),
        },
        other => err_reply(
            404,
            "UNKNOWN_METHOD",
            &format!("Unknown BRC-100 method '{other}'."),
        ),
    }
}

#[derive(Clone)]
struct ParsedBrc100Output {
    spec: handcash_engine::SendOutputSpec,
    basket: Option<String>,
    tags: Vec<String>,
    custom_instructions: Option<String>,
    output_description: Option<String>,
}

fn resolve_brc100_storage_basket(raw: &str) -> String {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("p ") {
        let scheme = rest.split_whitespace().next().unwrap_or("");
        if matches!(scheme, "1sat" | "bntft" | "bntnft" | "iptft" | "iptnft") {
            return scheme.to_string();
        }
    }
    if matches!(lower.as_str(), "1sat" | "bntft" | "bntnft" | "iptft" | "iptnft") {
        return lower;
    }
    trimmed.to_string()
}

fn build_brc100_utxo_meta_json(
    custom_instructions: Option<&str>,
    tags: &[String],
    output_description: Option<&str>,
) -> String {
    let mut obj = custom_instructions
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    if !tags.is_empty() {
        obj.insert("tags".into(), json!(tags));
    }
    if let Some(ci) = custom_instructions {
        if !ci.is_empty() {
            obj.insert("customInstructions".into(), Value::String(ci.to_string()));
        }
    }
    if let Some(desc) = output_description {
        let d = desc.trim();
        if !d.is_empty() {
            obj.insert("outputDescription".into(), Value::String(d.to_string()));
        }
    }
    Value::Object(obj).to_string()
}

fn extract_utxo_brc100_meta(
    derivation_json: Option<&str>,
) -> (Vec<String>, Option<String>, Option<String>) {
    let Some(raw) = derivation_json else {
        return (Vec::new(), None, None);
    };
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return (Vec::new(), Some(raw.to_string()), None);
    };
    let Some(obj) = val.as_object() else {
        return (Vec::new(), Some(raw.to_string()), None);
    };
    let tags = obj
        .get("tags")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(|v| v.as_str().map(ToString::to_string)).collect())
        .unwrap_or_default();
    let ci = obj
        .get("customInstructions")
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .or_else(|| Some(raw.to_string()));
    let desc = obj
        .get("outputDescription")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    (tags, ci, desc)
}

fn tags_match_query(row_tags: &[String], query_tags: &[String], any_mode: bool) -> bool {
    if query_tags.is_empty() {
        return true;
    }
    let lower_row: Vec<String> = row_tags.iter().map(|t| t.trim().to_ascii_lowercase()).collect();
    if any_mode {
        query_tags.iter().any(|q| lower_row.iter().any(|r| r == q))
    } else {
        query_tags.iter().all(|q| lower_row.iter().any(|r| r == q))
    }
}

fn extract_item_name_from_ord(
    ord: Option<&handcash_bitcoin::ord::OrdEnvelope>,
    tags: &[String],
    output_description: Option<&str>,
) -> String {
    if let Some(env) = ord {
        if let Some(name) = env.map_fields.get("name").map(|s| s.trim()).filter(|s| !s.is_empty()) {
            return name.to_string();
        }
        if let Some(sub) = env.map_fields.get("subTypeData") {
            if let Ok(v) = serde_json::from_str::<Value>(sub) {
                if let Some(name) = v.get("name").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                    return name.to_string();
                }
            }
        }
    }
    for tag in tags {
        if let Some(rest) = tag.strip_prefix("name:") {
            let n = rest.trim();
            if !n.is_empty() {
                return n.to_string();
            }
        }
    }
    if let Some(desc) = output_description.map(str::trim).filter(|s| !s.is_empty()) {
        return desc.to_string();
    }
    "Collectable".to_string()
}

#[allow(clippy::too_many_arguments)]
fn persist_and_record_item_output(
    services: &AppServices,
    summary: &crate::state::SessionSummary,
    txid: &str,
    vout: u32,
    basket: &str,
    locking_script: &[u8],
    subject_tx: Option<&handcash_bitcoin::tx::Transaction>,
    beef_bytes: Option<&[u8]>,
    custom_instructions: Option<&str>,
    tags: &[String],
    output_description: Option<&str>,
    origin: Option<&str>,
    method: &str,
) {
    let ord = handcash_bitcoin::ord::parse_ord_envelope(locking_script);
    let name = extract_item_name_from_ord(ord.as_ref(), tags, output_description);
    let mime = ord
        .as_ref()
        .map(|e| e.content_type.clone())
        .unwrap_or_default();
    let base_mime = mime
        .trim()
        .to_ascii_lowercase()
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    let is_image_art = base_mime.starts_with("image/");
    let is_glb_art = matches!(base_mime.as_str(), "model/gltf-binary" | "model/gltf+json");
    let art_bytes = ord
        .as_ref()
        .filter(|e| {
            if e.body.is_empty() {
                return false;
            }
            if is_image_art {
                return e.body.len() <= 256 * 1024;
            }
            if is_glb_art {
                return e.body.len() <= crate::bnt_native::BNT_MAX_CONTENT_BYTES
                    && (base_mime != "model/gltf-binary" || e.body.starts_with(b"glTF"));
            }
            false
        })
        .map(|e| e.body.clone());
    let fallback_origin = format!("{txid}_{vout}");
    let mut item_origin = fallback_origin.clone();
    for tag in tags {
        if let Some(rest) = tag.strip_prefix("origin:").map(str::trim).filter(|s| !s.is_empty()) {
            item_origin = rest.to_string();
            break;
        }
    }
    let mut issuer_key: Option<String> = None;
    if let Some(ci) = custom_instructions.map(str::trim).filter(|s| !s.is_empty()) {
        let ex = handcash_bitcoin::issuer::extract_issuer_from_custom_instructions(ci, &item_origin);
        if let Some(po) = ex.provenance_origin {
            item_origin = po;
        }
        if ex.issuer_key.is_some() {
            issuer_key = ex.issuer_key;
        }
    }
    if let Some(beef) = beef_bytes {
        if let Some(from_beef) = handcash_bitcoin::issuer::extract_issuer_from_beef(beef, &item_origin) {
            if from_beef.issuer_key.is_some() {
                issuer_key = from_beef.issuer_key;
            }
            if let Some(po) = from_beef.provenance_origin {
                item_origin = po;
            }
        }
    }
    if issuer_key.is_none() {
        if let Some(tx) = subject_tx {
            issuer_key = handcash_bitcoin::issuer::extract_issuer_from_tx(tx, vout as usize).issuer_key;
        }
    }
    if issuer_key.is_none() {
        issuer_key = handcash_bitcoin::issuer::issuer_metadata_from_script(locking_script).issuer;
    }
    if issuer_key.is_none() {
        for tag in tags {
            if let Some(rest) = tag
                .strip_prefix("issuer:")
                .or_else(|| tag.strip_prefix("creator:"))
            {
                if let Some(norm) = handcash_bitcoin::issuer::normalize_issuer_identity_key(rest) {
                    issuer_key = Some(norm);
                    break;
                }
            }
        }
    }
    let outpoint = format!("{txid}.{vout}");
    let now = crate::state::now_ms();
    // HC-S44-02: Never stamp newly created dApp items `proven_brc150` without full BRC-150 proof.
    let item_row = handcash_storage::ItemCardRow {
        outpoint: outpoint.clone(),
        origin_outpoint: item_origin.clone(),
        basket: basket.to_string(),
        authenticity_status: "unproven".to_string(),
        authenticity_reason: None,
        verified_at_ms: None,
        issuer_key,
        name: name.clone(),
        mime: mime.clone(),
        art_blob_hash: None,
        sort_key: now,
    };
    let _ = services
        .engine
        .runtime_handle()
        .block_on(services.engine.upsert_item_with_art(
            &summary.account_id,
            summary.generation,
            item_row,
            art_bytes.clone(),
        ));
    let image_url = art_bytes.as_ref().and_then(|bytes| {
        if is_image_art && bytes.len() <= 256 * 1024 && !mime.is_empty() {
            use base64::Engine as _;
            Some(format!(
                "data:{mime};base64,{}",
                base64::engine::general_purpose::STANDARD.encode(bytes)
            ))
        } else {
            None
        }
    });
    let mut item_payload = json!({
        "name": name,
        "origin": item_origin,
        "outpoint": outpoint,
        "verified": false,
    });
    if let Some(app_name) = ord
        .as_ref()
        .and_then(|e| e.map_fields.get("app"))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        item_payload["app"] = Value::String(app_name.to_string());
    }
    if let Some(url) = image_url {
        item_payload["imageUrl"] = Value::String(url);
    }
    let verb = if method == "mint-collectable" { "Minted" } else { "Received" };
    services.record_app_activity(
        summary,
        json!({
            "id": format!("{method}:{txid}:{vout}"),
            "kind": "earned",
            "method": method,
            "origin": origin,
            "txid": txid,
            "sats": 1,
            "status": "complete",
            "description": format!("{verb} {name}"),
            "at": now,
            "item": item_payload,
        }),
    );
}

/// Build BRC-100 `createAction` / `signAction` JSON reply carrying explicit
/// post-commit broadcast delivery state (`HC-S30-02`, `HC-S33-01`).
/// Signed transactions whose initial broadcast hit a retryable outage or policy
/// delay return HTTP 200 with `sendWithResults[0].status = "sending"` and
/// `broadcastStatus = "queuedForRetry"` instead of an error.
fn brc100_action_reply_payload(
    sent: &handcash_engine::SendBsvResult,
    no_send: bool,
    include_no_send: bool,
) -> Value {
    let mut payload = json!({
        "txid": sent.txid,
        "tx": sent.atomic_beef,
    });
    if let Some(obj) = payload.as_object_mut() {
        if include_no_send {
            obj.insert("noSend".into(), Value::Bool(no_send));
        }
        match &sent.delivery_state {
            handcash_engine::SendDeliveryState::Accepted { .. } => {
                obj.insert("broadcastStatus".into(), json!("accepted"));
                obj.insert(
                    "sendWithResults".into(),
                    json!([{ "txid": sent.txid, "status": "unproven" }]),
                );
            }
            handcash_engine::SendDeliveryState::QueuedForRetry { reason } => {
                obj.insert("broadcastStatus".into(), json!("queuedForRetry"));
                obj.insert("retryReason".into(), json!(reason));
                obj.insert(
                    "sendWithResults".into(),
                    json!([{ "txid": sent.txid, "status": "sending" }]),
                );
            }
            handcash_engine::SendDeliveryState::NotBroadcast => {
                obj.insert("broadcastStatus".into(), json!("notBroadcast"));
            }
            handcash_engine::SendDeliveryState::Rejected { reason, .. } => {
                obj.insert("broadcastStatus".into(), json!("rejected"));
                obj.insert("rejectReason".into(), json!(reason));
                obj.insert(
                    "sendWithResults".into(),
                    json!([{ "txid": sent.txid, "status": "failed" }]),
                );
            }
        }
    }
    payload
}

fn execute_brc100_outputs(
    services: &AppServices,
    summary: &crate::state::SessionSummary,
    parsed_outputs: &[ParsedBrc100Output],
    description: &str,
    origin: Option<String>,
    broadcast: bool,
    existing_reservation: Option<(String, Vec<handcash_storage::UtxoRecord>)>,
) -> Result<handcash_engine::SendBsvResult, String> {
    let specs: Vec<handcash_engine::SendOutputSpec> =
        parsed_outputs.iter().map(|o| o.spec.clone()).collect();
    let mut extra_new_outputs = Vec::new();
    let mut item_output_indices: Vec<(u32, String)> = Vec::new();
    for (idx, out) in parsed_outputs.iter().enumerate() {
        let vout = idx as u32;
        let is_ord = out.spec.satoshis == 1
            && handcash_bitcoin::ord::has_ord_envelope(&out.spec.locking_script);
        let resolved_basket = out
            .basket
            .as_deref()
            .map(resolve_brc100_storage_basket)
            .or_else(|| if is_ord { Some("1sat".to_string()) } else { None });
        if let Some(basket) = resolved_basket {
            let deriv_json = build_brc100_utxo_meta_json(
                out.custom_instructions.as_deref(),
                &out.tags,
                out.output_description.as_deref().or(Some(description)),
            );
            extra_new_outputs.push(handcash_storage::NewOutputSpec {
                vout,
                satoshis: out.spec.satoshis,
                basket: basket.clone(),
                is_change: false,
                derivation_json: Some(deriv_json),
                script_bytes: Some(out.spec.locking_script.clone()),
            });
            if basket == "1sat" || is_ord {
                item_output_indices.push((vout, basket));
            }
        }
    }
    let has_items = !item_output_indices.is_empty();
    let mark_items_dirty = has_items || !extra_new_outputs.is_empty();
    let sent = services
        .engine
        .runtime_handle()
        .block_on(services.create_brc100_action_with_reservation_async(
            specs,
            extra_new_outputs,
            description.to_string(),
            origin.clone(),
            broadcast,
            mark_items_dirty,
            !has_items,
            existing_reservation,
        ))?;
    for (vout, basket) in item_output_indices {
        if let Some(out) = parsed_outputs.get(vout as usize) {
            persist_and_record_item_output(
                services,
                summary,
                &sent.txid,
                vout,
                &basket,
                &out.spec.locking_script,
                None,
                Some(&sent.atomic_beef),
                out.custom_instructions.as_deref(),
                &out.tags,
                out.output_description.as_deref().or(Some(description)),
                origin.as_deref(),
                "mint-collectable",
            );
        }
    }
    if has_items {
        services.notify_snapshot_changed();
    }
    Ok(sent)
}

fn parse_brc100_outputs(body: &Value) -> Result<Vec<ParsedBrc100Output>, BridgeReply> {
    let Some(raw) = body.get("outputs") else {
        return Ok(Vec::new());
    };
    let arr = raw.as_array().ok_or_else(|| {
        err_reply(400, "INVALID_PARAM", "outputs must be an array")
    })?;
    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let script_hex = item
            .get("lockingScript")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                err_reply(
                    400,
                    "INVALID_PARAM",
                    &format!("outputs[{idx}].lockingScript (hex) is required"),
                )
            })?;
        let locking_script = handcash_primitives::encoding::decode_hex(script_hex).map_err(|_| {
            err_reply(
                400,
                "INVALID_PARAM",
                &format!("outputs[{idx}].lockingScript is not valid hex"),
            )
        })?;
        let satoshis = item
            .get("satoshis")
            .and_then(Value::as_u64)
            .ok_or_else(|| {
                err_reply(
                    400,
                    "INVALID_PARAM",
                    &format!("outputs[{idx}].satoshis must be a non-negative integer"),
                )
            })?;
        let basket = item
            .get("basket")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let tags = item
            .get("tags")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|v| v.as_str().map(ToString::to_string)).collect())
            .unwrap_or_default();
        let custom_instructions = item
            .get("customInstructions")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let output_description = item
            .get("outputDescription")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        out.push(ParsedBrc100Output {
            spec: handcash_engine::SendOutputSpec {
                locking_script,
                satoshis,
            },
            basket,
            tags,
            custom_instructions,
            output_description,
        });
    }
    Ok(out)
}

struct PendingActionState {
    signed: bool,
    signing: bool,
    account_id: String,
    generation: u64,
    reservation_intent_id: Option<String>,
    reserved_utxos: Vec<handcash_storage::UtxoRecord>,
    outputs: Vec<ParsedBrc100Output>,
    description: String,
    origin: Option<String>,
    no_send: bool,
}

fn pending_actions() -> &'static std::sync::Mutex<HashMap<String, PendingActionState>> {
    static MAP: std::sync::OnceLock<std::sync::Mutex<HashMap<String, PendingActionState>>> =
        std::sync::OnceLock::new();
    MAP.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

fn certs_storage_key(identity_key: &str) -> String {
    format!("handcash.brc100.certificates.v1.{identity_key}")
}

fn load_certificates(services: &AppServices, identity_key: &str) -> Vec<Value> {
    services
        .durable
        .get(&certs_storage_key(identity_key))
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn save_certificates(services: &AppServices, identity_key: &str, certs: &[Value]) {
    if let Ok(raw) = serde_json::to_string(certs) {
        let _ = services.durable.set(&certs_storage_key(identity_key), &raw, false);
    }
}

// ---------------------------------------------------------------------------
// Pending BRC-100 Permission Prompts (mounted by `ui/mod.rs`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PendingPermissionModal {
    Connect(crate::ui_helpers::PendingPromptView),
    Action(crate::ui_helpers::PendingPromptView),
}

static PENDING_PERMISSION: std::sync::OnceLock<std::sync::Mutex<Option<PendingPermissionModal>>> =
    std::sync::OnceLock::new();

pub fn current_pending_permission() -> Option<PendingPermissionModal> {
    PENDING_PERMISSION
        .get_or_init(|| std::sync::Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

fn permission_updates() -> &'static tokio::sync::watch::Sender<u64> {
    static UPDATES: std::sync::OnceLock<tokio::sync::watch::Sender<u64>> = std::sync::OnceLock::new();
    UPDATES.get_or_init(|| tokio::sync::watch::channel(0).0)
}

pub fn subscribe_permissions() -> tokio::sync::watch::Receiver<u64> {
    permission_updates().subscribe()
}

#[derive(Clone, Debug)]
pub(crate) struct ConsentOutcome {
    pub(crate) approved: bool,
    pub(crate) grant_duration: Option<String>,
}

struct QueuedPrompt {
    id: u64,
    owner: Option<usize>,
    origin_host: String,
    origin_key: String,
    method: String,
    is_action: bool,
    modal: PendingPermissionModal,
    waiters: Vec<std::sync::mpsc::Sender<ConsentOutcome>>,
}

#[derive(Default)]
struct PermissionQueueState {
    current: Option<QueuedPrompt>,
    queue: std::collections::VecDeque<QueuedPrompt>,
}

fn permission_queue() -> &'static std::sync::Mutex<PermissionQueueState> {
    static QUEUE: std::sync::OnceLock<std::sync::Mutex<PermissionQueueState>> =
        std::sync::OnceLock::new();
    QUEUE.get_or_init(Default::default)
}

fn pump_permission_queue_locked(state: &mut PermissionQueueState) {
    if state.current.is_none() {
        state.current = state.queue.pop_front();
    }
    let modal = state.current.as_ref().map(|q| q.modal.clone());
    set_pending_permission(modal);
}

pub fn set_pending_grant_duration(id: u64, duration: String) {
    let mut state = permission_queue().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(cur) = state.current.as_mut() {
        if cur.id == id {
            if let PendingPermissionModal::Connect(ref mut view) = cur.modal {
                view.grant_duration = duration;
                let updated = Some(cur.modal.clone());
                set_pending_permission(updated);
            }
        }
    }
}

pub fn resolve_pending_permission(id: u64, approved: bool) -> bool {
    let mut state = permission_queue().lock().unwrap_or_else(|e| e.into_inner());
    if !state.current.as_ref().is_some_and(|cur| cur.id == id) {
        return false;
    }
    let cur = state.current.take().unwrap();
    let grant_duration = match &cur.modal {
        PendingPermissionModal::Connect(v) => Some(v.grant_duration.clone()),
        PendingPermissionModal::Action(_) => None,
    };
    let outcome = ConsentOutcome { approved, grant_duration };
    let mut delivered = cur.waiters.is_empty();
    for tx in cur.waiters {
        if tx.send(outcome.clone()).is_ok() {
            delivered = true;
        }
    }
    pump_permission_queue_locked(&mut state);
    let still_open = state.current.is_some();
    drop(state);
    if !still_open {
        crate::platform::set_prompt_window_dominant(false);
    }
    delivered
}

/// Read-only summary of one pending BRC-100 permission request (no secrets).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingPermissionSummary {
    pub id: u64,
    pub origin_host: String,
    pub kind: &'static str,
}

/// Read-only snapshot of active + queued BRC-100 permission requests for diagnostics.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PendingPermissionsDiagnostics {
    pub active: Option<PendingPermissionSummary>,
    pub queued: Vec<PendingPermissionSummary>,
}

impl PendingPermissionsDiagnostics {
    pub fn total_count(&self) -> usize {
        usize::from(self.active.is_some()) + self.queued.len()
    }
}

/// Inspect pending BRC-100 permission requests without mutating the queue or resolving any request.
pub fn pending_permission_diagnostics() -> PendingPermissionsDiagnostics {
    let state = permission_queue().lock().unwrap_or_else(|e| e.into_inner());
    let to_summary = |q: &QueuedPrompt| PendingPermissionSummary {
        id: q.id,
        origin_host: q.origin_host.clone(),
        kind: if q.is_action { "action" } else { "connect" },
    };
    PendingPermissionsDiagnostics {
        active: state.current.as_ref().map(to_summary),
        queued: state.queue.iter().map(to_summary).collect(),
    }
}

/// Enqueue a synthetic permission prompt for interactive UI demos (no live HTTP waiter).
pub fn enqueue_demo_permission(modal: PendingPermissionModal) {
    let (id, origin_host, origin_key, method, is_action) = match &modal {
        PendingPermissionModal::Connect(v) => (
            v.id,
            v.origin.clone(),
            canonical_origin_grant_key(&v.origin),
            v.method.clone(),
            false,
        ),
        PendingPermissionModal::Action(v) => (
            v.id,
            v.origin.clone(),
            canonical_origin_grant_key(&v.origin),
            v.method.clone(),
            true,
        ),
    };
    let mut state = permission_queue().lock().unwrap_or_else(|e| e.into_inner());
    state.queue.push_back(QueuedPrompt {
        id,
        owner: None,
        origin_host,
        origin_key,
        method,
        is_action,
        modal,
        waiters: Vec::new(),
    });
    pump_permission_queue_locked(&mut state);
}

/// Withdraw any active or queued action prompt for `method` (optionally scoped to `host`).
/// Wakes waiting threads immediately with `approved: false` and advances the queue.
pub fn withdraw_action_prompts(host: Option<&str>, method: &str) {
    let target_host = host.map(normalize_origin_host);
    let matches = |q: &QueuedPrompt| -> bool {
        if !q.is_action { return false; }
        if let Some(ref h) = target_host {
            if q.origin_host != *h { return false; }
        }
        matches!(&q.modal, PendingPermissionModal::Action(v) if v.method == method)
    };
    let mut state = permission_queue().lock().unwrap_or_else(|e| e.into_inner());
    let denied = ConsentOutcome { approved: false, grant_duration: None };
    let mut changed = false;
    if state.current.as_ref().is_some_and(matches) {
        if let Some(cur) = state.current.take() {
            for tx in cur.waiters { let _ = tx.send(denied.clone()); }
            changed = true;
        }
    }
    let mut kept = std::collections::VecDeque::with_capacity(state.queue.len());
    while let Some(item) = state.queue.pop_front() {
        if matches(&item) {
            for tx in item.waiters { let _ = tx.send(denied.clone()); }
            changed = true;
        } else {
            kept.push_back(item);
        }
    }
    state.queue = kept;
    if changed {
        pump_permission_queue_locked(&mut state);
    }
}

pub fn cancel_all_pending_permissions() {
    let mut state = permission_queue().lock().unwrap_or_else(|e| e.into_inner());
    let denied = ConsentOutcome { approved: false, grant_duration: None };
    if let Some(cur) = state.current.take() {
        for tx in cur.waiters {
            let _ = tx.send(denied.clone());
        }
    }
    while let Some(item) = state.queue.pop_front() {
        for tx in item.waiters {
            let _ = tx.send(denied.clone());
        }
    }
    set_pending_permission(None);
    connection_grants().lock().unwrap_or_else(|e| e.into_inner()).clear();
    identity_key_grants().lock().unwrap_or_else(|e| e.into_inner()).clear();
}

#[cfg(test)]
pub fn cancel_pending_permissions_for_owner(owner: usize) {
    let mut state = permission_queue().lock().unwrap_or_else(|e| e.into_inner());
    let denied = ConsentOutcome { approved: false, grant_duration: None };
    let mut changed = false;
    if state.current.as_ref().is_some_and(|q| q.owner == Some(owner)) {
        if let Some(cur) = state.current.take() {
            for tx in cur.waiters {
                let _ = tx.send(denied.clone());
            }
            changed = true;
        }
    }
    let mut kept = std::collections::VecDeque::with_capacity(state.queue.len());
    while let Some(item) = state.queue.pop_front() {
        if item.owner == Some(owner) {
            for tx in item.waiters {
                let _ = tx.send(denied.clone());
            }
            changed = true;
        } else {
            kept.push_back(item);
        }
    }
    state.queue = kept;
    let still_open = if changed {
        pump_permission_queue_locked(&mut state);
        state.current.is_some()
    } else {
        true
    };
    drop(state);
    if changed && !still_open {
        crate::platform::set_prompt_window_dominant(false);
    }
}

pub fn set_pending_permission(modal: Option<PendingPermissionModal>) {
    let mut guard = PENDING_PERMISSION
        .get_or_init(|| std::sync::Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if *guard == modal {
        return;
    }
    *guard = modal;
    drop(guard);
    permission_updates().send_modify(|revision| *revision += 1);
}

fn build_prompt_view(
    services: &AppServices,
    id: u64,
    origin: &str,
    method: &str,
    body: &Value,
    action: bool,
) -> crate::ui_helpers::PendingPromptView {
    use crate::ui_helpers::PendingPromptView;
    let app_name = app_display_name(origin);
    if !action {
        let is_solana = method == "solana:connect";
        return PendingPromptView {
            id,
            kind: "connect".into(),
            origin: origin.into(),
            app_name: app_name.clone(),
            method: method.into(),
            title: if is_solana {
                format!("Connect Solana wallet to {app_name}")
            } else {
                format!("Connect to {app_name}")
            },
            summary: if is_solana {
                format!("{app_name} wants to view your Solana address and request signatures.")
            } else {
                format!("{app_name} wants to connect to this wallet.")
            },
            details: vec![],
            grant_duration: "month".into(),
            amount_primary: None,
            amount_secondary: None,
            amount_label: None,
            amount_note: None,
            item_outpoint: None,
            token_id: None,
            item_name: None,
            item_image_url: None,
            preview_kind: None,
            monthly_cap: None,
            signing_required: false,
        };
    }
    let desc = body
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let basket = body.get("basket").and_then(Value::as_str);
    let proto_name = body
        .get("protocolID")
        .and_then(Value::as_array)
        .and_then(|a| a.get(1))
        .and_then(Value::as_str);
    let total_sats: u64 = body
        .get("outputs")
        .and_then(Value::as_array)
        .map(|outs| {
            outs.iter()
                .filter_map(|o| o.get("satoshis").and_then(Value::as_u64))
                .sum()
        })
        .unwrap_or(0);
    let no_send = body
        .get("options")
        .and_then(|o| o.get("noSend"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let sign_and_process = body
        .get("options")
        .and_then(|o| o.get("signAndProcess"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let signing_required = match method {
        "createAction" => !no_send && sign_and_process,
        "signAction"
        | "issueBntAsset"
        | "issueCountersignedAsset"
        | "mintBntAsset"
        | "transferBntAsset"
        | "transferCountersignedAsset"
        | "retireCountersignedAsset"
        | "renewCountersignedBeacon"
        | "releaseCountersignedBeacon"
        | "claimReleasedIptAsset"
        | "purchaseMarketListing"
        | "createDirectOffer"
        | "buyDirectOffer"
        | "cancelDirectOffer"
        | "collectDirectOfferProceeds" => true,
        _ => false,
    };
    let output_baskets: Vec<String> = body
        .get("outputs")
        .and_then(Value::as_array)
        .map(|outs| {
            outs.iter()
                .filter_map(|o| o.get("basket").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string))
                .collect()
        })
        .unwrap_or_default();
    let has_ord_output = body
        .get("outputs")
        .and_then(Value::as_array)
        .is_some_and(|outs| {
            outs.iter().any(|o| {
                o.get("hasOrd").and_then(Value::as_bool) == Some(true)
                    || o.get("lockingScript")
                        .and_then(Value::as_str)
                        .and_then(|h| decode_hex(h.trim()).ok())
                        .is_some_and(|s| handcash_bitcoin::ord::has_ord_envelope(&s))
            })
        });
    let has_token_basket = output_baskets.iter().any(|b| {
        let bl = b.to_ascii_lowercase();
        bl.contains("bnt") || bl.contains("ipt") || bl == "tokens"
    });
    let has_non_cash_output = !output_baskets.is_empty() || has_ord_output;
    let title = match method {
        "createAction" => {
            if has_token_basket {
                "Send token"
            } else if has_non_cash_output {
                "Send item"
            } else if total_sats > 0 {
                "Pay app"
            } else {
                "Create transaction"
            }
            .into()
        }
        "signAction" => {
            if has_token_basket {
                "Confirm token send"
            } else if has_non_cash_output {
                "Confirm item send"
            } else {
                "Sign transaction"
            }
            .into()
        }
        "internalizeAction" => "Accept incoming funds".into(),
        "getBalance" => "View BSV balance".into(),
        "getPublicKey" => "Share identity key".into(),
        "listCoins" => format!("View {} balance", coin_label_from_chain(body.get("chain").and_then(Value::as_str))),
        "listLtcDeposits" => "View Litecoin balance".into(),
        "listArcUsd" => "View USDC balance".into(),
        "sendCoins" => format!("Send {} payment", coin_label_from_chain(body.get("chain").and_then(Value::as_str))),
        "withdrawLtc" => "Withdraw Litecoin".into(),
        "sendArcUsd" => "Send Arc USDC".into(),
        "listActions" => "View activity history".into(),
        "listCertificates" => "View certificates".into(),
        "discoverByIdentityKey" | "discoverByAttributes" => "Discover certificates".into(),
        "issueBntAsset" | "issueCountersignedAsset" => {
            let kind = body.get("kind").and_then(Value::as_str).unwrap_or("token");
            if kind == "item" {
                format!("Issue {}", body.get("name").and_then(Value::as_str).unwrap_or("item"))
            } else {
                let supply = body.get("supply").and_then(|v| v.as_str().map(ToString::to_string).or_else(|| v.as_u64().map(|n| n.to_string()))).unwrap_or_else(|| "?".into());
                let sym = body.get("sym").and_then(Value::as_str).unwrap_or("tokens");
                format!("Issue {supply} {sym}")
            }
        }
        "mintBntAsset" => {
            let amt = body.get("amount").and_then(|v| v.as_str().map(ToString::to_string).or_else(|| v.as_u64().map(|n| n.to_string()))).unwrap_or_else(|| "?".into());
            format!("Mint {amt} units")
        }
        "transferBntAsset" | "transferCountersignedAsset" => {
            let amt = body.get("amount").and_then(|v| v.as_str().map(ToString::to_string).or_else(|| v.as_u64().map(|n| n.to_string()))).unwrap_or_else(|| "1".into());
            format!("Send {amt} units")
        }
        "retireCountersignedAsset" => "Retire IPT asset".into(),
        "renewCountersignedBeacon" => "Renew IPT beacon".into(),
        "releaseCountersignedBeacon" => "Release IPT beacon".into(),
        "claimReleasedIptAsset" => "Claim released IPT asset".into(),
        "createMarketListingAdvert" => "List collectable".into(),
        "createCancelMarketListingAdvert" => "Cancel listing".into(),
        "createMarketPurchaseIntent" => "Sign purchase intent".into(),
        "createDirectOffer" => {
            let amt = body
                .get("give")
                .and_then(|g| g.get("amount"))
                .and_then(|v| v.as_str().map(ToString::to_string).or_else(|| v.as_u64().map(|n| n.to_string())))
                .unwrap_or_else(|| "?".into());
            format!("Create direct offer ({amt} units)")
        }
        "buyDirectOffer" => {
            let give = body.get("offer").and_then(|o| o.get("give"));
            let amt = give
                .and_then(|g| g.get("amount"))
                .and_then(|v| v.as_str().map(ToString::to_string).or_else(|| v.as_u64().map(|n| n.to_string())))
                .unwrap_or_else(|| "?".into());
            let sym = give.and_then(|g| g.get("sym")).and_then(Value::as_str).unwrap_or("units");
            format!("Buy {amt} {sym} direct offer")
        }
        "cancelDirectOffer" => "Cancel direct offer".into(),
        "collectDirectOfferProceeds" => "Collect direct offer proceeds".into(),
        "completeHandCashImport" => "Import encrypted HandCash legacy keys".into(),
        "claimCloudHandle" => "Claim HandCash handle".into(),
        "clearClaimedCloudHandle" => "Clear claimed handle".into(),
        "issueHandle" => "Issue a handle".into(),
        "createAdminIdentityProof" => "Open transaction operations".into(),
        "createAdminRequestSignature" => "Sign admin request".into(),
        "purchaseMarketListing" => {
            let name = body
                .get("listing")
                .and_then(|l| l.get("name").and_then(Value::as_str))
                .or_else(|| body.get("provenance").and_then(|p| p.get("name").and_then(Value::as_str)))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("collectable");
            format!("Buy {name}")
        }
        "createSignature" | "createHmac" => "Sign data".into(),
        "encrypt" => "Encrypt data".into(),
        "decrypt" => "Decrypt data".into(),
        "listOutputs" => describe_list_outputs_scope(body).0,
        "relinquishOutput" => "Release item".into(),
        "acquireCertificate" => "Acquire certificate".into(),
        "proveCertificate" => "Prove certificate".into(),
        "relinquishCertificate" => "Release certificate".into(),
        "revealCounterpartyKeyLinkage" | "revealSpecificKeyLinkage" => "Reveal key linkage".into(),
        "solana:signMessage" => "Sign Solana message".into(),
        "solana:signTransaction" => "Sign Solana transaction".into(),
        "solana:signAndSendTransaction" => "Sign and send Solana transaction".into(),
        _ => format!("Approve {method}"),
    };
    let summary = if method == "issueHandle" {
        let h = body.get("handle").and_then(Value::as_str).unwrap_or("");
        format!("Bind @{h}@{HOME_HANDLE_DOMAIN} to your identity key")
    } else if method == "createAdminIdentityProof" {
        "Prove this wallet is the configured operations administrator".to_string()
    } else if method == "createAdminRequestSignature" {
        let req_method = body.get("method").and_then(Value::as_str).unwrap_or("GET").to_ascii_uppercase();
        let req_path = body
            .get("url")
            .and_then(Value::as_str)
            .map(|u| crate::native_services::url_path_and_query(u).into_owned())
            .or_else(|| body.get("path").and_then(Value::as_str).map(ToString::to_string))
            .unwrap_or_else(|| "/v1/admin/".to_string());
        format!("Authorize HandCash admin request: {req_method} {req_path}")
    } else if method == "listOutputs" {
        describe_list_outputs_scope(body).1
    } else if method == "getBalance" {
        "See your BSV balance".to_string()
    } else if method == "getPublicKey" {
        format!("Share your account identity key with {app_name}")
    } else if method == "proveCertificate" {
        let verifier = body
            .get("verifier")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let fields: Vec<&str> = body
            .get("fieldsToReveal")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).collect())
            .unwrap_or_default();
        let short_v = verifier.map(|v| if v.len() > 16 { format!("{}…{}", &v[..8], &v[v.len() - 6..]) } else { v.to_string() });
        match (fields.is_empty(), short_v) {
            (false, Some(v)) => format!("Reveal {} to {v}", fields.join(", ")),
            (false, None) => format!("Reveal certificate fields: {}", fields.join(", ")),
            (true, Some(v)) => format!("Prove certificate to {v}"),
            (true, None) => format!("{app_name} wants to verify a certificate."),
        }
    } else if method == "listCoins" {
        format!("See your {} balance", coin_label_from_chain(body.get("chain").and_then(Value::as_str)))
    } else if method == "listLtcDeposits" {
        "See your Litecoin balance".to_string()
    } else if method == "listArcUsd" {
        "See your USDC balance".to_string()
    } else if method == "sendCoins" || method == "withdrawLtc" || method == "sendArcUsd" {
        let dest = body
            .get("address")
            .or_else(|| body.get("to"))
            .or_else(|| body.get("recipientIdentityKey"))
            .or_else(|| body.get("identityKey"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let coin_label = match method {
            "withdrawLtc" => "LTC",
            "sendArcUsd" => "USDC",
            _ => coin_label_from_chain(body.get("chain").and_then(Value::as_str)),
        };
        match dest {
            Some(d) => format!("Send {coin_label} to {d}"),
            None => format!("Send {coin_label} payment"),
        }
    } else if method == "listActions" {
        "See recent transactions in your wallet".to_string()
    } else if method == "listCertificates" {
        "See identity certificates in your wallet".to_string()
    } else {
        desc
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("{app_name} requests {method}. Approve only if you initiated this request."))
    };
    let mut details = Vec::new();
    if method == "issueHandle" {
        let h = body.get("handle").and_then(Value::as_str).unwrap_or("");
        let ik = body.get("identityKey").and_then(Value::as_str).unwrap_or("");
        details.push(format!("Handle: @{h}@{HOME_HANDLE_DOMAIN}"));
        if ik.len() >= 16 {
            details.push(format!("Owner key: {}…{}", &ik[..8], &ik[ik.len() - 8..]));
        }
        details.push("Spends the HandCash claim ticket the app holds for it".to_string());
        details.push("One use; this approval expires two minutes after you approve".to_string());
    } else if method == "createAdminIdentityProof" {
        details.push("Signs a short-lived handcash.io login challenge".to_string());
        details.push("Does not authorize a payment or reveal private keys".to_string());
    } else if method == "createAdminRequestSignature" {
        let req_method = body.get("method").and_then(Value::as_str).unwrap_or("GET").to_ascii_uppercase();
        let req_path = body
            .get("url")
            .and_then(Value::as_str)
            .map(|u| crate::native_services::url_path_and_query(u).into_owned())
            .or_else(|| body.get("path").and_then(Value::as_str).map(ToString::to_string))
            .unwrap_or_else(|| "/v1/admin/".to_string());
        details.push("Scope: admin (HandCash-request-v1)".to_string());
        details.push(format!("Target: {req_method} {req_path}"));
        details.push("Does not authorize a payment or reveal private keys".to_string());
    } else if method == "listOutputs" {
        details.extend(describe_list_outputs_scope(body).2);
    } else if method == "getBalance" {
        details.push("Scope: BSV balance (read-only)".to_string());
    } else if method == "getPublicKey" {
        details.push("Scope: Account identity key (same key across connected sites)".to_string());
        details.push("Apps can request identityScope: 'pairwise' for an unlinkable key".to_string());
    } else if method == "proveCertificate" {
        if let Some(v) = body.get("verifier").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            let short_v = if v.len() > 16 { format!("{}…{}", &v[..8], &v[v.len() - 6..]) } else { v.to_string() };
            details.push(format!("Verifier: {short_v}"));
        }
        if let Some(arr) = body.get("fieldsToReveal").and_then(Value::as_array) {
            let fields: Vec<&str> = arr.iter().filter_map(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).collect();
            if !fields.is_empty() {
                details.push(format!("Fields to reveal: {}", fields.join(", ")));
            }
        }
        if let Some(ct) = body.get("certificate").and_then(|c| c.get("type")).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            details.push(format!("Certificate type: {ct}"));
        }
    } else if method == "listCoins" {
        details.push(format!("Scope: {} balance (read-only)", coin_label_from_chain(body.get("chain").and_then(Value::as_str))));
    } else if method == "listLtcDeposits" {
        details.push("Scope: Litecoin balance (read-only)".to_string());
    } else if method == "listArcUsd" {
        details.push("Scope: USDC balance (read-only)".to_string());
    } else if method == "sendCoins" || method == "withdrawLtc" || method == "sendArcUsd" {
        if let Some(d) = body
            .get("address")
            .or_else(|| body.get("to"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            details.push(format!("To: {d}"));
        }
        if let Some(ik) = body
            .get("recipientIdentityKey")
            .or_else(|| body.get("identityKey"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let short_ik = if ik.len() > 16 { format!("{}…{}", &ik[..8], &ik[ik.len() - 6..]) } else { ik.to_string() };
            details.push(format!("Recipient identity: {short_ik}"));
        }
        if let Some(r) = body.get("reference").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            details.push(format!("Reference: {r}"));
        }
        if let Some(d) = desc {
            details.push(format!("App note: {d}"));
        }
    } else if method == "createDirectOffer" {
        // Surface explicit give/want terms on direct-offer consent prompts (`HC-S22-04`).
        if let Some(give) = body.get("give") {
            let amt = give.get("amount").and_then(|v| v.as_str().map(ToString::to_string).or_else(|| v.as_u64().map(|n| n.to_string()))).unwrap_or_else(|| "?".into());
            let tid = give.get("tokenId").or_else(|| give.get("assetId")).and_then(Value::as_str).unwrap_or("token");
            let short_id = if tid.len() > 12 { format!("{}…{}", &tid[..6], &tid[tid.len() - 4..]) } else { tid.to_string() };
            details.push(format!("Give: {amt} ({short_id})"));
        }
        if let Some(want) = body.get("want") {
            match want.get("kind").and_then(Value::as_str) {
                Some("sats") => {
                    let sats = want.get("sats").and_then(Value::as_u64).unwrap_or(0);
                    details.push(format!("Want: {sats} sats"));
                }
                Some("token" | "asset") => {
                    let amt = want.get("amount").and_then(|v| v.as_str().map(ToString::to_string).or_else(|| v.as_u64().map(|n| n.to_string()))).unwrap_or_else(|| "?".into());
                    let tid = want.get("tokenId").or_else(|| want.get("assetId")).and_then(Value::as_str).unwrap_or("token");
                    let short_id = if tid.len() > 12 { format!("{}…{}", &tid[..6], &tid[tid.len() - 4..]) } else { tid.to_string() };
                    details.push(format!("Want: {amt} ({short_id})"));
                }
                _ => {}
            }
        }
    } else if method == "buyDirectOffer" {
        if let Some(offer) = body.get("offer") {
            if let Some(oid) = offer.get("offerId").and_then(Value::as_str) {
                let short_oid = if oid.len() > 16 { format!("{}…{}", &oid[..8], &oid[oid.len() - 6..]) } else { oid.to_string() };
                details.push(format!("Offer: {short_oid}"));
            }
            if let Some(give) = offer.get("give") {
                let amt = give.get("amount").and_then(|v| v.as_str().map(ToString::to_string).or_else(|| v.as_u64().map(|n| n.to_string()))).unwrap_or_else(|| "?".into());
                let sym = give.get("sym").and_then(Value::as_str).unwrap_or("units");
                details.push(format!("Receive: {amt} {sym}"));
            }
            if let Some(want) = offer.get("want") {
                match want.get("kind").and_then(Value::as_str) {
                    Some("sats") => {
                        let sats = want.get("sats").and_then(Value::as_u64).unwrap_or(0);
                        details.push(format!("Pay: {sats} sats"));
                    }
                    Some("token" | "asset") => {
                        let amt = want.get("amount").and_then(|v| v.as_str().map(ToString::to_string).or_else(|| v.as_u64().map(|n| n.to_string()))).unwrap_or_else(|| "?".into());
                        let sym = want.get("sym").and_then(Value::as_str).unwrap_or("units");
                        details.push(format!("Pay: {amt} {sym}"));
                    }
                    _ => {}
                }
            }
            if let Some(pay_to) = offer.get("payTo").and_then(Value::as_str) {
                details.push(format!("Pay to: {pay_to}"));
            }
        }
    } else if method == "cancelDirectOffer" || method == "collectDirectOfferProceeds" {
        if let Some(oid) = body.get("offerId").and_then(Value::as_str) {
            let short_oid = if oid.len() > 16 { format!("{}…{}", &oid[..8], &oid[oid.len() - 6..]) } else { oid.to_string() };
            details.push(format!("Offer: {short_oid}"));
        }
    }
    if let Some(p) = proto_name {
        details.push(format!("Protocol: {p}"));
    }
    if method != "listOutputs" {
        if let Some(b) = basket {
            details.push(format!("Basket: {b}"));
        }
    }
    if let Some(outs) = body.get("outputs").and_then(Value::as_array) {
        if !outs.is_empty() {
            details.push(format!("Outputs: {}", outs.len()));
        }
    }
    if !output_baskets.is_empty() {
        details.push(format!("Baskets: {}", output_baskets.join(", ")));
    }
    let market_price_sats = if method == "purchaseMarketListing" || method == "createMarketPurchaseIntent" {
        body.get("listing").and_then(|l| l.get("priceSats")).and_then(Value::as_u64).unwrap_or(0)
    } else if method == "createMarketListingAdvert" {
        body.get("priceSats").and_then(Value::as_u64).unwrap_or(0)
    } else if method == "createDirectOffer" {
        body.get("want").and_then(|w| w.get("sats")).and_then(Value::as_u64).unwrap_or(0)
    } else if method == "buyDirectOffer" {
        body.get("offer").and_then(|o| o.get("want")).and_then(|w| w.get("sats")).and_then(Value::as_u64).unwrap_or(0)
    } else {
        0
    };
    if method == "createMarketListingAdvert" && market_price_sats > 0 {
        let fee_sats = (market_price_sats * 500) / 10_000;
        let seller_net = market_price_sats.saturating_sub(fee_sats);
        details.push(format!("Price: {market_price_sats} sats"));
        details.push(format!("Market fee (5%): {fee_sats} sats · You receive: {seller_net} sats"));
        details.push("Not covered by Pay or Auto-pay".to_string());
    } else if method == "purchaseMarketListing" && market_price_sats > 0 {
        let fee_sats = (market_price_sats * 500) / 10_000;
        let seller_net = market_price_sats.saturating_sub(fee_sats);
        details.push(format!("Total price: {market_price_sats} sats (includes 5% market fee: {fee_sats} sats · Seller receives: {seller_net} sats)"));
    }
    if let Some(app_key) = crate::app_identity_auth::parse_app_principal_key(origin) {
        details.push(format!("App identity: {}…{}", &app_key[..8], &app_key[app_key.len() - 6..]));
    }
    let display_sats = if market_price_sats > 0 { market_price_sats } else { total_sats };
    let (amount_primary, amount_secondary) = if matches!(method, "sendCoins" | "withdrawLtc" | "sendArcUsd") {
        let fx = services.current_fx_rates();
        let fiat = services.load_fiat_currency();
        let coin_opt = match method {
            "withdrawLtc" => Some(crate::machines::MarketCoin::Ltc),
            "sendArcUsd" => Some(crate::machines::MarketCoin::ArcUsd),
            _ => crate::coin_wallet::parse_brc213_chain(body.get("chain").and_then(Value::as_str)).ok(),
        };
        let raw_units = body
            .get("litoshi")
            .or_else(|| body.get("atoms"))
            .or_else(|| body.get("amount"))
            .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok())));
        match (coin_opt, raw_units) {
            (Some(coin), Some(units)) if units > 0 => {
                let coin_str = format!("{} {}", crate::multicoin::format_coin_units(coin, units as u128), coin.code());
                let fiat_opt = fx.format_coin_fiat(coin, units, fiat);
                match fiat_opt {
                    Some(f) => (Some(f), Some(coin_str)),
                    None => (Some(coin_str), None),
                }
            }
            _ => (None, None),
        }
    } else if display_sats > 0 {
        let fx = services.current_fx_rates();
        let fiat = services.load_fiat_currency();
        let (pri, sec) = fx.format_fiat_or_sats_primary(display_sats, fiat);
        (Some(pri), sec)
    } else {
        (None, None)
    };
    let (item_outpoint, item_name, item_image_url, preview_kind) = if method == "createMarketListingAdvert" || method == "createCancelMarketListingAdvert" {
        let op = body
            .get("outpoint")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase().replace('_', "."));
        (op, Some("Collectable".into()), None, Some("collectable".into()))
    } else if method == "purchaseMarketListing" {
        let listing = body.get("listing");
        let prov = body.get("provenance");
        let op = listing
            .and_then(|l| l.get("outpoint").and_then(Value::as_str))
            .map(|s| s.trim().to_ascii_lowercase().replace('_', "."));
        let name = listing
            .and_then(|l| l.get("name").and_then(Value::as_str))
            .or_else(|| prov.and_then(|p| p.get("name").and_then(Value::as_str)))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| Some("Collectable".into()));
        let img = listing
            .and_then(|l| l.get("contentUrl").and_then(Value::as_str))
            .or_else(|| prov.and_then(|p| p.get("contentUrl").and_then(Value::as_str)))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        (op, name, img, Some("collectable".into()))
    } else {
        (None, None, None, None)
    };
    PendingPromptView {
        id,
        kind: "action".into(),
        origin: origin.into(),
        app_name,
        method: method.into(),
        title,
        summary,
        details,
        grant_duration: "session".into(),
        amount_primary,
        amount_secondary,
        amount_label: None,
        amount_note: None,
        item_outpoint,
        token_id: None,
        item_name,
        item_image_url,
        preview_kind,
        monthly_cap: None,
        signing_required,
    }
}

pub(crate) fn request_consent(
    services: &AppServices,
    origin: &str,
    method: &str,
    body: &Value,
    action: bool,
) -> ConsentOutcome {
    request_consent_with_cap(services, origin, method, body, action, None)
}

/// Parse a BRC-73 `groupPermissions.spendingAuthorization` declaration from an app's `manifest.json` (#73).
pub(crate) fn parse_spending_authorization_manifest(
    val: &Value,
) -> Option<crate::ui_helpers::SpendingAuthorizationDeclaration> {
    let sa = val
        .get("metanet")
        .and_then(|m| m.get("groupPermissions"))
        .and_then(|g| g.get("spendingAuthorization"))
        .or_else(|| {
            val.get("babbage")
                .and_then(|m| m.get("groupPermissions"))
                .and_then(|g| g.get("spendingAuthorization"))
        })
        .or_else(|| val.get("groupPermissions").and_then(|g| g.get("spendingAuthorization")))?;
    let amount_sats = sa
        .get("amount")
        .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok())))
        .filter(|&n| n > 0)?;
    let label = sa
        .get("description")
        .or_else(|| sa.get("label"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Monthly spending authorization")
        .to_string();
    Some(crate::ui_helpers::SpendingAuthorizationDeclaration { amount_sats, label })
}

/// Fetch `<origin>/manifest.json` with a short timeout and 64 KiB body cap to read BRC-73 `spendingAuthorization`.
fn fetch_app_spending_authorization(
    services: &AppServices,
    origin: &str,
) -> Option<crate::ui_helpers::SpendingAuthorizationDeclaration> {
    if services.is_network_disabled() {
        return None;
    }
    let base = handcash_shell::bridge_protocol::parse_strict_https_or_loopback_url(origin)?;
    let mut manifest_url = base;
    manifest_url.set_path("/manifest.json");
    manifest_url.set_query(None);
    manifest_url.set_fragment(None);
    let url_str = manifest_url.to_string();
    services.engine.runtime_handle().block_on(async move {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(3))
            .build()
            .ok()?;
        let resp = client.get(&url_str).send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let bytes = resp.bytes().await.ok()?;
        if bytes.is_empty() || bytes.len() > 65_536 {
            return None;
        }
        let val: Value = serde_json::from_slice(&bytes).ok()?;
        parse_spending_authorization_manifest(&val)
    })
}

pub(crate) fn request_consent_with_cap(
    services: &AppServices,
    origin: &str,
    method: &str,
    body: &Value,
    action: bool,
    monthly_cap: Option<crate::ui_helpers::SpendingAuthorizationDeclaration>,
) -> ConsentOutcome {
    request_consent_bounded_with_cap(
        services,
        origin,
        method,
        body,
        action,
        monthly_cap,
        std::time::Duration::from_secs(120),
    )
    .0
}

pub(crate) fn request_consent_bounded(
    services: &AppServices,
    origin: &str,
    method: &str,
    body: &Value,
    action: bool,
    timeout: std::time::Duration,
) -> (ConsentOutcome, bool) {
    request_consent_bounded_with_cap(services, origin, method, body, action, None, timeout)
}

fn request_consent_bounded_with_cap(
    services: &AppServices,
    origin: &str,
    method: &str,
    body: &Value,
    action: bool,
    monthly_cap: Option<crate::ui_helpers::SpendingAuthorizationDeclaration>,
    timeout: std::time::Duration,
) -> (ConsentOutcome, bool) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    let owner = services as *const AppServices as usize;
    let origin_host = normalize_origin_host(origin);
    let origin_key = canonical_origin_grant_key(origin);
    let method_owned = method.to_string();
    let (tx, rx) = std::sync::mpsc::channel();
    let (id, became_active) = {
        let mut state = permission_queue().lock().unwrap_or_else(|e| e.into_inner());
        // Coalesce concurrent connect prompts ONLY for the exact same canonical origin AND
        // protocol method (never coalesce BRC-100 `waitForAuthentication` with `solana:connect`,
        // nor across http:// vs https:// or originator: vs browser Origin).
        if !action {
            if let Some(cur) = state.current.as_mut() {
                if !cur.is_action
                    && cur.owner == Some(owner)
                    && cur.origin_key == origin_key
                    && cur.method == method_owned
                {
                    cur.waiters.push(tx);
                    (cur.id, false)
                } else if let Some(queued) = state.queue.iter_mut().find(|q| {
                    !q.is_action
                        && q.owner == Some(owner)
                        && q.origin_key == origin_key
                        && q.method == method_owned
                }) {
                    queued.waiters.push(tx);
                    (queued.id, false)
                } else {
                    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
                    let mut view = build_prompt_view(services, id, origin, method, body, false);
                    view.monthly_cap = monthly_cap.clone();
                    state.queue.push_back(QueuedPrompt {
                        id,
                        owner: Some(owner),
                        origin_host,
                        origin_key,
                        method: method_owned,
                        is_action: false,
                        modal: PendingPermissionModal::Connect(view),
                        waiters: vec![tx],
                    });
                    pump_permission_queue_locked(&mut state);
                    (id, false)
                }
            } else {
                let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
                let mut view = build_prompt_view(services, id, origin, method, body, false);
                view.monthly_cap = monthly_cap;
                state.queue.push_back(QueuedPrompt {
                    id,
                    owner: Some(owner),
                    origin_host,
                    origin_key,
                    method: method_owned,
                    is_action: false,
                    modal: PendingPermissionModal::Connect(view),
                    waiters: vec![tx],
                });
                pump_permission_queue_locked(&mut state);
                (id, true)
            }
        } else {
            let was_idle = state.current.is_none();
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let view = build_prompt_view(services, id, origin, method, body, true);
            state.queue.push_back(QueuedPrompt {
                id,
                owner: Some(owner),
                origin_host,
                origin_key,
                method: method_owned,
                is_action: true,
                modal: PendingPermissionModal::Action(view),
                waiters: vec![tx],
            });
            pump_permission_queue_locked(&mut state);
            (id, was_idle)
        }
    };
    if became_active {
        services.brc100.set_prompt_open(true);
        crate::platform::set_prompt_window_dominant(true);
        crate::platform::focus_app_window();
    }
    let (outcome, timed_out) = match rx.recv_timeout(timeout) {
        Ok(o) => (o, false),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => (
            ConsentOutcome { approved: false, grant_duration: None },
            true,
        ),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => (
            ConsentOutcome { approved: false, grant_duration: None },
            false,
        ),
    };
    // A timed-out request cannot be approved by a later click.
    let _ = resolve_pending_permission(id, false);
    let still_open = current_pending_permission().is_some();
    services.brc100.set_prompt_open(still_open);
    if !still_open {
        crate::platform::set_prompt_window_dominant(false);
    }
    (outcome, timed_out)
}

/// Show a wallet-initiated payment approval prompt (`approveWalletPayment` in `src/wallet/permissions.ts`).
/// Never covered by Pay or auto-pay; always queues an explicit Action modal.
pub fn request_wallet_payment_consent(
    services: &AppServices,
    title: &str,
    summary: &str,
    amount_sats: u64,
    details: Vec<String>,
    timeout: std::time::Duration,
) -> bool {
    request_wallet_payment_consent_with_preview(
        services,
        title,
        summary,
        amount_sats,
        details,
        None,
        None,
        None,
        timeout,
    )
}

/// Same as `request_wallet_payment_consent`, with an optional visual preview (e.g. live 3D handle card).
pub fn request_wallet_payment_consent_with_preview(
    services: &AppServices,
    title: &str,
    summary: &str,
    amount_sats: u64,
    details: Vec<String>,
    item_name: Option<String>,
    item_image_url: Option<String>,
    preview_kind: Option<String>,
    timeout: std::time::Duration,
) -> bool {
    use std::sync::atomic::{AtomicU64, Ordering};
    static WALLET_PAY_ID: AtomicU64 = AtomicU64::new(1_000_000);
    let (tx, rx) = std::sync::mpsc::channel();
    let (id, became_active) = {
        let mut state = permission_queue().lock().unwrap_or_else(|e| e.into_inner());
        let was_idle = state.current.is_none();
        let id = WALLET_PAY_ID.fetch_add(1, Ordering::Relaxed);
        let view = crate::ui_helpers::PendingPromptView {
            id,
            kind: "action".into(),
            origin: "handcash.io".into(),
            app_name: "HandCash".into(),
            method: "walletPayment".into(),
            title: title.to_string(),
            summary: summary.to_string(),
            details,
            grant_duration: "session".into(),
            amount_primary: Some(format!("{amount_sats} sats")),
            amount_secondary: None,
            amount_label: Some(format!("{amount_sats} sats")),
            amount_note: None,
            item_outpoint: None,
            token_id: None,
            item_name,
            item_image_url,
            preview_kind,
            monthly_cap: None,
            signing_required: true,
        };
        state.queue.push_back(QueuedPrompt {
            id,
            owner: Some(services as *const AppServices as usize),
            origin_host: "handcash.io".into(),
            origin_key: "https://handcash.io".into(),
            method: "walletPayment".into(),
            is_action: true,
            modal: PendingPermissionModal::Action(view),
            waiters: vec![tx],
        });
        pump_permission_queue_locked(&mut state);
        (id, was_idle)
    };
    if became_active {
        services.brc100.set_prompt_open(true);
        crate::platform::set_prompt_window_dominant(true);
        crate::platform::focus_app_window();
    }
    let approved = match rx.recv_timeout(timeout) {
        Ok(o) => o.approved,
        Err(_) => false,
    };
    let _ = resolve_pending_permission(id, false);
    let still_open = current_pending_permission().is_some();
    services.brc100.set_prompt_open(still_open);
    if !still_open {
        crate::platform::set_prompt_window_dominant(false);
    }
    approved
}

const HANDCASH_IMPORT_TTL_MS: i64 = 5 * 60_000;
const HANDCASH_IMPORT_MAX_PENDING: usize = 8;
const MIGRATION_TXIDS_KEY_PREFIX: &str = "handcash_migration_txids";
const MIGRATION_MAX_TXIDS: usize = 200;

const HANDCASH_IMPORT_REVIEW_METHOD: &str = "completeHandCashImport";

struct PendingHandCashImport {
    id: String,
    origin: String,
    identity_key: String,
    chain: String,
    public_key: String,
    expires_at: i64,
    private_key: Option<EphemeralPrivateKey>,
    fingerprint: Option<String>,
    delivery: Option<Arc<(Mutex<Option<BridgeReply>>, std::sync::Condvar)>>,
    revoked: bool,
    in_review: bool,
}

/// Metadata-only summary of a pending Packet F import review for Connected Apps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingImportReviewSummary {
    pub host: String,
    pub expires_at: i64,
}

fn pending_handcash_imports() -> &'static Mutex<HashMap<String, PendingHandCashImport>> {
    static PENDING: OnceLock<Mutex<HashMap<String, PendingHandCashImport>>> = OnceLock::new();
    PENDING.get_or_init(Default::default)
}

/// List in-flight import reviews (metadata only — never secrets) for Connected Apps.
pub fn pending_import_reviews() -> Vec<PendingImportReviewSummary> {
    let now = migration_now_ms();
    pending_handcash_imports()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .filter(|e| e.in_review && !e.revoked && e.expires_at > now)
        .map(|e| PendingImportReviewSummary { host: e.origin.clone(), expires_at: e.expires_at })
        .collect()
}

fn migration_now_ms() -> i64 {
    crate::state::now_ms()
}

/// Clear pending BRC-100 encrypted imports for a host (or all hosts on lock/account switch)
/// and immediately withdraw any waiting Packet F review prompts.
pub fn revoke_pending_handcash_imports(host: Option<&str>) {
    {
        let mut map = pending_handcash_imports()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(target) = host {
            let normalized = normalize_origin_host(target);
            map.retain(|_, entry| {
                if entry.origin == normalized {
                    entry.revoked = true;
                    entry.in_review = false;
                    entry.private_key = None;
                    false
                } else {
                    true
                }
            });
        } else {
            for entry in map.values_mut() {
                entry.revoked = true;
                entry.in_review = false;
                entry.private_key = None;
            }
            map.clear();
        }
    }
    withdraw_action_prompts(host, HANDCASH_IMPORT_REVIEW_METHOD);
}

/// Origins allowed to call BRC-100 migration methods (1:1 with `isMigrationOrigin` in `src/wallet/migration.ts`).
/// Localhost is strictly gated to debug builds or the non-default `dev-origins` feature.
const ALLOW_DEV_MIGRATION_HOSTS: bool = cfg!(any(debug_assertions, feature = "dev-origins"));

fn is_migration_origin_with_dev(services: &AppServices, origin: &str, allow_dev_hosts: bool) -> bool {
    let host = normalize_origin_host(origin);
    let bare = host.split(':').next().unwrap_or(&host).to_ascii_lowercase();
    if bare == "localhost" || bare == "127.0.0.1" {
        return allow_dev_hosts && services.lab_enabled(LabFeature::LocalHandCashHosts);
    }
    matches!(
        bare.as_str(),
        "handcash.io"
            | "www.handcash.io"
            | "app.handcash.io"
            | "iae-app.handcash.io"
            | "market.handcash.io"
            | "preprod-market.handcash.io"
    )
}

fn is_migration_origin(services: &AppServices, origin: &str) -> bool {
    is_migration_origin_with_dev(services, origin, ALLOW_DEV_MIGRATION_HOSTS)
}

fn migration_origin_denied_reply(origin: &str) -> BridgeReply {
    let host = normalize_origin_host(origin);
    let bare = host.split(':').next().unwrap_or(&host).to_ascii_lowercase();
    let is_local = bare == "localhost" || bare == "127.0.0.1";
    let mut desc = "Migration methods are only available to HandCash-certified apps or HandCash web hosts.".to_string();
    if is_local {
        desc.push_str(" Enable Settings -> Labs -> Local HandCash hosts to test from localhost.");
    }
    err_reply(403, "MIGRATION_ORIGIN_DENIED", &desc)
}

fn read_migration_txids(
    services: &AppServices,
    summary: &crate::state::SessionSummary,
) -> Vec<String> {
    let key = format!(
        "{MIGRATION_TXIDS_KEY_PREFIX}::{}:{}",
        summary.identity_key, summary.chain
    );
    let Some(raw) = services.durable.get(&key) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<String>>(&raw)
        .unwrap_or_default()
        .into_iter()
        .filter(|s| !s.trim().is_empty())
        .take(MIGRATION_MAX_TXIDS)
        .collect()
}

fn parse_recovery_hints(raw: Option<&Value>) -> Option<crate::legacy_import::RecoveryHints> {
    let obj = raw.and_then(Value::as_object)?;
    let txids: Vec<String> = obj
        .get("txids")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(|v| v.as_str())
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(|s| s.to_ascii_lowercase())
        .collect();
    if txids.is_empty() {
        return None;
    }
    Some(crate::legacy_import::RecoveryHints {
        txids,
        satoshis: obj.get("satoshis").and_then(Value::as_u64),
        items_count: obj.get("itemsCount").and_then(Value::as_u64),
    })
}

fn handcash_import_context(
    id: &str,
    identity_key: &str,
    chain: &str,
    public_key: &str,
    expires_at: i64,
) -> String {
    json!([
        "HandCash-import-v1",
        id,
        identity_key,
        chain,
        public_key,
        expires_at
    ])
    .to_string()
}

fn random_import_id() -> Result<String, ()> {
    let mut bytes = [0u8; 16];
    SystemRandom::new().fill(&mut bytes).map_err(|_| ())?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = encode_hex(&bytes);
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    ))
}

fn begin_handcash_import(
    services: &AppServices,
    origin: &str,
    summary: &crate::state::SessionSummary,
) -> BridgeReply {
    if origin.trim().is_empty() {
        return err_reply(400, "MIGRATION_ORIGIN_REQUIRED", "Connect from a HandCash origin first.");
    }
    // Enforce BRC-249 cooperative holding on beginHandCashImport as well (TS HOLDING_GUARDED_BRC100_METHODS).
    let held_here = services
        .list_vault_accounts()
        .into_iter()
        .find(|a| a.index == summary.account_index)
        .map(|a| a.held_here)
        .unwrap_or(true);
    if !held_here {
        return err_reply(
            409,
            "ACCOUNT_HELD_ELSEWHERE",
            "Active account is held on another device. Switch to a held account before importing.",
        );
    }
    let host = normalize_origin_host(origin);
    let now = migration_now_ms();
    let mut map = pending_handcash_imports()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    map.retain(|_, entry| {
        !entry.revoked
            && entry.expires_at > now
            && entry.identity_key == summary.identity_key
            && entry.chain == summary.chain
    });
    if let Some(existing) = map
        .values()
        .find(|e| e.origin == host && e.fingerprint.is_none() && e.private_key.is_some())
    {
        return json_reply(
            200,
            json!({
                "v": 1,
                "id": existing.id,
                "identityKey": existing.identity_key,
                "chain": existing.chain,
                "publicKey": existing.public_key,
                "expiresAt": existing.expires_at,
            }),
        );
    }
    if map.len() >= HANDCASH_IMPORT_MAX_PENDING {
        return err_reply(
            429,
            "TOO_MANY_IMPORTS",
            "Too many pending imports. Try again in a few minutes.",
        );
    }
    let rng = SystemRandom::new();
    let Ok(priv_key) = EphemeralPrivateKey::generate(&ECDH_P256, &rng) else {
        return err_reply(500, "IMPORT_KEYGEN_FAILED", "Could not prepare import key.");
    };
    let Ok(pub_key) = priv_key.compute_public_key() else {
        return err_reply(500, "IMPORT_KEYGEN_FAILED", "Could not prepare import key.");
    };
    let Ok(id) = random_import_id() else {
        return err_reply(500, "IMPORT_KEYGEN_FAILED", "Could not prepare import id.");
    };
    // Re-check receiving account and chain after keygen (TS v1.3.716 chain-switch guard).
    let still_same_wallet = services.current_session_summary().is_some_and(|cur| {
        cur.identity_key == summary.identity_key
            && cur.chain == summary.chain
            && cur.account_id == summary.account_id
            && cur.generation == summary.generation
    });
    if !still_same_wallet {
        return err_reply(
            403,
            "IMPORT_REVIEW_REVOKED",
            "The receiving wallet changed. Connect again.",
        );
    }
    let public_key = BASE64.encode(pub_key.as_ref());
    let expires_at = now + HANDCASH_IMPORT_TTL_MS;
    let reply_val = json!({
        "v": 1,
        "id": id,
        "identityKey": summary.identity_key,
        "chain": summary.chain,
        "publicKey": public_key,
        "expiresAt": expires_at,
    });
    map.insert(
        id.clone(),
        PendingHandCashImport {
            id,
            origin: host,
            identity_key: summary.identity_key.clone(),
            chain: summary.chain.clone(),
            public_key,
            expires_at,
            private_key: Some(priv_key),
            fingerprint: None,
            delivery: None,
            revoked: false,
            in_review: false,
        },
    );
    json_reply(200, reply_val)
}

fn complete_handcash_import(
    services: &AppServices,
    origin: &str,
    summary: &crate::state::SessionSummary,
    body: &Value,
) -> BridgeReply {
    if origin.trim().is_empty() {
        return err_reply(400, "MIGRATION_ORIGIN_REQUIRED", "Connect from a HandCash origin first.");
    }
    let host = normalize_origin_host(origin);
    let now = migration_now_ms();
    let Some(id) = body.get("id").and_then(Value::as_str) else {
        return err_reply(400, "INVALID_IMPORT", "Import connection expired or the receiving wallet changed. Connect again.");
    };
    let Some(peer_pub_b64) = body.get("publicKey").and_then(Value::as_str).filter(|s| s.len() <= 128) else {
        return err_reply(400, "INVALID_IMPORT", "Invalid encrypted import.");
    };
    let Some(iv_b64) = body.get("iv").and_then(Value::as_str).filter(|s| s.len() <= 32) else {
        return err_reply(400, "INVALID_IMPORT", "Invalid encrypted import.");
    };
    let Some(ct_b64) = body.get("ciphertext").and_then(Value::as_str).filter(|s| s.len() <= 32_768) else {
        return err_reply(400, "INVALID_IMPORT", "Invalid encrypted import.");
    };
    let fingerprint = json!([peer_pub_b64, iv_b64, ct_b64]).to_string();

    let (priv_key, context, delivery_slot) = {
        let mut map = pending_handcash_imports()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some(entry) = map.get_mut(id) else {
            return err_reply(
                400,
                "IMPORT_REVIEW_REVOKED",
                "Import connection expired or the receiving wallet changed. Connect again.",
            );
        };
        if entry.revoked
            || entry.origin != host
            || entry.expires_at <= now
            || entry.identity_key != summary.identity_key
            || entry.chain != summary.chain
        {
            return err_reply(
                400,
                "IMPORT_REVIEW_REVOKED",
                "Import connection expired or the receiving wallet changed. Connect again.",
            );
        }
        if let Some(existing_fp) = &entry.fingerprint {
            if existing_fp == &fingerprint {
                if let Some(slot) = entry.delivery.clone() {
                    drop(map);
                    let (lock, cv) = &*slot;
                    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                    while guard.is_none() {
                        guard = cv.wait(guard).unwrap_or_else(|e| e.into_inner());
                    }
                    return guard.clone().unwrap_or_else(|| {
                        err_reply(400, "IMPORT_SAVE_FAILED", "Could not save the encrypted import.")
                    });
                }
                return err_reply(400, "IMPORT_SAVE_FAILED", "Could not save the encrypted import.");
            }
            return err_reply(409, "IMPORT_ALREADY_USED", "This import request was already used.");
        }
        let Some(priv_key) = entry.private_key.take() else {
            return err_reply(400, "IMPORT_REVIEW_REVOKED", "Receiver key expired.");
        };
        let slot = Arc::new((Mutex::new(None), std::sync::Condvar::new()));
        entry.fingerprint = Some(fingerprint.clone());
        entry.delivery = Some(Arc::clone(&slot));
        let ctx = handcash_import_context(
            &entry.id,
            &entry.identity_key,
            &entry.chain,
            &entry.public_key,
            entry.expires_at,
        );
        (priv_key, ctx, slot)
    };

    let reply = complete_handcash_import_inner(
        services,
        origin,
        &host,
        summary,
        id,
        priv_key,
        &context,
        peer_pub_b64,
        iv_b64,
        ct_b64,
        body,
    );
    {
        let (lock, cv) = &*delivery_slot;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(reply.clone());
        cv.notify_all();
    }
    reply
}

#[allow(clippy::too_many_arguments)]
fn complete_handcash_import_inner(
    services: &AppServices,
    origin: &str,
    host: &str,
    summary: &crate::state::SessionSummary,
    id: &str,
    priv_key: EphemeralPrivateKey,
    context: &str,
    peer_pub_b64: &str,
    iv_b64: &str,
    ct_b64: &str,
    body: &Value,
) -> BridgeReply {

    // Decrypt and validate without leaking secret material in any error.
    let decrypted: Result<crate::legacy_import::StoredLegacySource, ()> = (|| {        let peer_pub = BASE64.decode(peer_pub_b64).map_err(|_| ())?;
        let iv = BASE64.decode(iv_b64).map_err(|_| ())?;
        let ciphertext = BASE64.decode(ct_b64).map_err(|_| ())?;
        if iv.len() != 12 {
            return Err(());
        }
        let shared = agreement::agree_ephemeral(
            priv_key,
            &UnparsedPublicKey::new(&ECDH_P256, &peer_pub),
            |key_material| key_material.to_vec(),
        )
        .map_err(|_| ())?;
        let hk = Hkdf::<Sha256>::new(Some(id.as_bytes()), &shared);
        let mut aes_key = [0u8; 32];
        hk.expand(context.as_bytes(), &mut aes_key).map_err(|_| ())?;
        let cipher = Aes256Gcm::new_from_slice(&aes_key).map_err(|_| ())?;
        let mut plaintext = cipher
            .decrypt(
                Nonce::from_slice(&iv),
                Payload {
                    msg: &ciphertext,
                    aad: context.as_bytes(),
                },
            )
            .map_err(|_| ())?;
        let parsed_json: Value = serde_json::from_slice(&plaintext).map_err(|_| ())?;
        for b in &mut plaintext {
            *b = 0;
        }
        let cloud = parsed_json
            .get("cloud")
            .and_then(Value::as_str)
            .ok_or(())?
            .to_string();
        let trustholder = parsed_json
            .get("trustholder")
            .and_then(Value::as_str)
            .ok_or(())?
            .to_string();
        let fields = crate::ui_helpers::SecretFields {
            primary: cloud,
            secondary: trustholder,
            passphrase: String::new(),
            label: String::new(),
        };
        crate::legacy_import::parse_import_secret(
            crate::ui_helpers::ImportSourceKind::HandCash,
            &fields,
            summary.chain == "test",
        )
        .map_err(|_| ())
    })();

    let Ok(src) = decrypted else {
        // Never leak decryption or parsing details (which could include secret material).
        let was_revoked = pending_handcash_imports()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .is_none_or(|e| e.revoked);
        if was_revoked {
            return import_write_refusal_reply(handcash_machines::import_write_grant::ImportWriteRefusal::Revoked);
        }
        return import_write_refusal_reply(handcash_machines::import_write_grant::ImportWriteRefusal::Failed);
    };

    // Enforce BRC-249 cooperative holding: never write imported sources into a read-only elsewhere-held account.
    let held_here = services
        .list_vault_accounts()
        .into_iter()
        .find(|a| a.index == summary.account_index)
        .map(|a| a.held_here)
        .unwrap_or(true);
    if !held_here {
        return err_reply(
            409,
            "ACCOUNT_HELD_ELSEWHERE",
            "Active account is held on another device. Switch to a held account before importing.",
        );
    }

    // Packet F: drive ImportWriteGrantMachine (user-approved, scoped, one-time, expiring grant)
    // BEFORE saving anything to durable storage.
    use handcash_machines::import_write_grant::{
        ImportReviewDecision, ImportWriteGrantEffect, ImportWriteGrantEvent,
        ImportWriteGrantInput, ImportWriteGrantMachine, ImportWriteRefusal,
    };
    use handcash_machines::{HandCashChart, Statechart};

    let is_authorized = || -> bool {
        let now_check = migration_now_ms();
        let entry_ok = pending_handcash_imports()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .is_some_and(|e| {
                !e.revoked
                    && e.origin == host
                    && e.expires_at > now_check
                    && e.identity_key == summary.identity_key
                    && e.chain == summary.chain
            });
        if !entry_ok { return false; }
        let session_ok = services.current_session_summary().is_some_and(|cur| {
            cur.identity_key == summary.identity_key
                && cur.account_id == summary.account_id
                && cur.chain == summary.chain
                && cur.generation == summary.generation
        });
        if !session_ok { return false; }
        services
            .list_vault_accounts()
            .into_iter()
            .find(|a| a.index == summary.account_index)
            .map(|a| a.held_here)
            .unwrap_or(true)
    };

    if !is_authorized() {
        return import_write_refusal_reply(ImportWriteRefusal::Unauthorized);
    }

    let remaining_ms = pending_handcash_imports()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_mut(id)
        .map(|e| {
            e.in_review = true;
            (e.expires_at - migration_now_ms()).max(0)
        })
        .unwrap_or(0);

    let snap = ImportWriteGrantMachine::initial(ImportWriteGrantInput {
        authorized: is_authorized(),
    });

    // Wallet authors the review prompt args; nothing from the app describes the write.
    let prompt_body = json!({
        "identityKey": summary.identity_key,
        "chain": summary.chain,
    });
    let (snap, effects) = if remaining_ms == 0 {
        ImportWriteGrantMachine::step(
            &snap,
            ImportWriteGrantEvent::ReviewDone {
                decision: ImportReviewDecision::Timeout,
                authorized_now: Some(false),
            },
        )
    } else {
        let (outcome, timed_out) = request_consent_bounded(
            services,
            origin,
            HANDCASH_IMPORT_REVIEW_METHOD,
            &prompt_body,
            true,
            std::time::Duration::from_millis(remaining_ms as u64),
        );
        let was_revoked = pending_handcash_imports()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(id)
            .map(|e| {
                e.in_review = false;
                e.revoked
            })
            .unwrap_or(true);
        if was_revoked {
            ImportWriteGrantMachine::step(&snap, ImportWriteGrantEvent::Revoke)
        } else {
            let decision = if timed_out {
                ImportReviewDecision::Timeout
            } else if outcome.approved {
                ImportReviewDecision::Allow
            } else {
                ImportReviewDecision::Deny
            };
            ImportWriteGrantMachine::step(
                &snap,
                ImportWriteGrantEvent::ReviewDone {
                    decision,
                    authorized_now: Some(is_authorized()),
                },
            )
        }
    };

    if let Some(refusal) = snap.context.refusal {
        return import_write_refusal_reply(refusal);
    }

    if !effects.contains(&ImportWriteGrantEffect::Persist) {
        return import_write_refusal_reply(ImportWriteRefusal::Denied);
    }

    // Synchronous scope re-check right before durable storage write.
    if !is_authorized() {
        return import_write_refusal_reply(ImportWriteRefusal::Unauthorized);
    }

    let source_id = src.id.clone();
    let scope = crate::legacy_import::AccountScope::from_summary(summary);
    let saved = crate::legacy_import::save_source_for_account(services, &scope, src);
    let (final_snap, _) = match &saved {
        Ok(_) => ImportWriteGrantMachine::step(&snap, ImportWriteGrantEvent::PersistDone { receipt: source_id.clone() }),
        Err(_) => ImportWriteGrantMachine::step(&snap, ImportWriteGrantEvent::PersistError),
    };
    if let Some(refusal) = final_snap.context.refusal {
        return import_write_refusal_reply(refusal);
    }
    let existing = saved.unwrap_or(false);

    if let Some(hints) = parse_recovery_hints(body.get("hints")) {
        crate::legacy_import::remember_recovery_hints(hints);
    }
    crate::legacy_import::request_imported_source(source_id.clone());
    services.notify_snapshot_changed();
    crate::platform::focus_app_window();
    let receipt = json!({
        "sourceId": source_id,
        "saved": true,
        "existing": existing,
    });
    json_reply(200, receipt)
}

fn import_write_refusal_reply(
    refusal: handcash_machines::import_write_grant::ImportWriteRefusal,
) -> BridgeReply {
    use handcash_machines::import_write_grant::ImportWriteRefusal;
    match refusal {
        ImportWriteRefusal::Denied => err_reply(
            403,
            "IMPORT_REVIEW_DENIED",
            "The wallet owner did not approve saving these keys.",
        ),
        ImportWriteRefusal::Timeout => err_reply(
            408,
            "IMPORT_REVIEW_EXPIRED",
            "The import review expired. Connect again.",
        ),
        ImportWriteRefusal::Revoked => err_reply(
            403,
            "IMPORT_REVIEW_REVOKED",
            "The import was cancelled because the app disconnected or the wallet locked.",
        ),
        ImportWriteRefusal::Unauthorized => err_reply(
            403,
            "IMPORT_REVIEW_REVOKED",
            "Import connection expired or the receiving wallet changed. Connect again.",
        ),
        ImportWriteRefusal::Failed => err_reply(
            400,
            "IMPORT_SAVE_FAILED",
            "Could not save the encrypted import. Reconnect and try again, or import your exported keys in Settings.",
        ),
    }
}

// ---------------------------------------------------------------------------
// BRC-169 Handle Certificate Verification, Cloud Handle Claiming, issueHandle,
// and createAdminIdentityProof (pure Rust, zero TypeScript)
// ---------------------------------------------------------------------------

/// Canonical BRC-169 home handle namespace (`src/wallet/handleDomain.ts`).
pub use handcash_primitives::HOME_HANDLE_DOMAIN;
/// BRC-169 §4.5 handle-certificate type (`src/wallet/handleCertificate.ts`).
pub const BRC169_HANDLE_CERT_TYPE: &str = "XgCFdUfxEcI+3xtDjsIuSAjMl5EwzCUjsQc45ds1lC8=";
/// Pinned certifier public key for `HOME_HANDLE_DOMAIN`.
pub const HOME_HANDLE_CERTIFIER_PUB: &str =
    "03e89e3d48736fb60577fb7f19f5d7e78317cb5dad64ba5148bf4bff9938b409e1";
const CLAIMED_HANDLES_STORAGE_KEY: &str = "handcash.brc169.claimedHandles.v1";
const CLAIMED_HANDLE_STORAGE_KEY: &str = "handcash.brc169.claimedHandle.v1";
const LEGACY_CLAIMED_HANDLE_KEY_BASE: &str = "handcash.brc100.claimedHandle";
/// Single-use handle-issuance grant lifetime (`src/wallet/handleIssuance.ts`).
pub const HANDLE_ISSUE_GRANT_TTL_MS: i64 = 120_000;
const ADMIN_PROOF_MAX_WINDOW_MS: i64 = 5 * 60_000;
const ADMIN_PROOF_PURPOSE: &str = "Sign in to HandCash transaction operations";

fn is_compressed_pubkey_hex(s: &str) -> bool {
    s.len() == 66
        && (s.starts_with("02") || s.starts_with("03"))
        && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Normalize a BRC-169 / HandCash handle input (`$alice`, `@alice`, `@$alice`, `alice`).
pub fn normalize_handle_name(raw: &str) -> String {
    let t = raw.trim();
    let t = t.strip_prefix("@$").unwrap_or(t);
    let t = t.strip_prefix('$').unwrap_or(t);
    let t = t.strip_prefix('@').unwrap_or(t);
    t.to_ascii_lowercase()
}

/// Validate a normalized cloud handle against `/^[a-z0-9]([a-z0-9._-]{0,62}[a-z0-9])?$/`.
pub fn normalize_cloud_handle(raw: &str) -> Result<String, String> {
    let h = normalize_handle_name(raw);
    let bytes = h.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return Err("Invalid handle".into());
    }
    let is_alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    if !is_alnum(bytes[0]) || !is_alnum(bytes[bytes.len() - 1]) {
        return Err("Invalid handle".into());
    }
    if !bytes.iter().all(|b| is_alnum(*b) || matches!(*b, b'.' | b'_' | b'-')) {
        return Err("Invalid handle".into());
    }
    Ok(h)
}

/// Parse a BRC-169 handle input (`$alice`, `@alice`, `@$alice`, `@alice@handcash.io`,
/// `$alice@domain`, or `alice@domain`) into `(normalized_handle, optional_domain)`.
pub fn parse_cloud_handle_and_domain(raw: &str) -> Result<(String, Option<String>), String> {
    let t = raw.trim();
    let t = t
        .strip_prefix("@$")
        .or_else(|| t.strip_prefix('$'))
        .or_else(|| t.strip_prefix('@'))
        .unwrap_or(t)
        .trim();
    let (handle_part, domain_opt) = match t.split_once('@') {
        Some((h, d)) => (h.trim(), Some(d.trim().to_ascii_lowercase())),
        None => (t, None),
    };
    let handle = normalize_cloud_handle(handle_part)?;
    if let Some(domain) = domain_opt {
        let d_bytes = domain.as_bytes();
        let is_alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
        let ok = !d_bytes.is_empty()
            && !domain.contains('@')
            && domain.contains('.')
            && !domain.contains("..")
            && is_alnum(d_bytes[0])
            && is_alnum(d_bytes[d_bytes.len() - 1])
            && d_bytes
                .iter()
                .all(|b| is_alnum(*b) || matches!(*b, b'.' | b'-'));
        if !ok {
            return Err("Invalid handle domain".into());
        }
        return Ok((handle, Some(domain)));
    }
    Ok((handle, None))
}

fn format_fully_qualified_handle(handle: &str, domain: &str) -> String {
    format!("@{handle}@{}", domain.trim().to_ascii_lowercase())
}

fn decode_canonical_base64(raw: &str) -> Option<Vec<u8>> {
    if raw.is_empty() {
        return None;
    }
    let bytes = BASE64.decode(raw).ok()?;
    if BASE64.encode(&bytes) != raw {
        return None;
    }
    Some(bytes)
}

/// UTF-8 of a canonical Base64 handle-certificate field value.
pub fn handle_certificate_field(value: &str) -> Option<String> {
    let bytes = decode_canonical_base64(value)?;
    String::from_utf8(bytes).ok()
}

fn write_bitcoin_varint(out: &mut Vec<u8>, n: u64) {
    if n < 0xfd {
        out.push(n as u8);
    } else if n <= 0xffff {
        out.push(0xfd);
        out.extend_from_slice(&(n as u16).to_le_bytes());
    } else if n <= 0xffff_ffff {
        out.push(0xfe);
        out.extend_from_slice(&(n as u32).to_le_bytes());
    } else {
        out.push(0xff);
        out.extend_from_slice(&n.to_le_bytes());
    }
}

/// Exact BRC-52 `Certificate.toBinary(false)` serialization matching `@bsv/sdk`.
fn serialize_brc52_certificate_preimage(cert: &Value) -> Option<Vec<u8>> {
    let cert_type = cert.get("type")?.as_str()?;
    let serial = cert.get("serialNumber")?.as_str()?;
    let subject = cert.get("subject")?.as_str()?;
    let certifier = cert.get("certifier")?.as_str()?;
    let rev = cert.get("revocationOutpoint")?.as_str()?;
    let fields = cert.get("fields")?.as_object()?;

    let type_bytes = decode_canonical_base64(cert_type)?;
    if type_bytes.len() != 32 {
        return None;
    }
    let serial_bytes = decode_canonical_base64(serial)?;
    if serial_bytes.len() != 32 {
        return None;
    }
    if !is_compressed_pubkey_hex(subject) || !is_compressed_pubkey_hex(certifier) {
        return None;
    }
    let subject_bytes = decode_hex(subject).ok()?;
    let certifier_bytes = decode_hex(certifier).ok()?;

    let parts: Vec<&str> = rev.split('.').collect();
    if parts.is_empty() || parts.len() > 2 {
        return None;
    }
    let txid = parts[0];
    let vout_str = parts.get(1).copied().unwrap_or("0");
    if txid.len() != 64 || !txid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let vout: u32 = vout_str.parse().ok()?;
    if vout_str != vout.to_string() {
        return None;
    }
    let txid_bytes = decode_hex(txid).ok()?;

    let mut field_entries: Vec<(&str, &str)> = Vec::with_capacity(fields.len());
    for (k, v) in fields {
        let s = v.as_str()?;
        if k.is_empty() || k.len() > 50 {
            return None;
        }
        field_entries.push((k.as_str(), s));
    }
    field_entries.sort_by(|a, b| a.0.cmp(b.0));

    let mut out = Vec::with_capacity(256);
    out.extend_from_slice(&type_bytes);
    out.extend_from_slice(&serial_bytes);
    out.extend_from_slice(&subject_bytes);
    out.extend_from_slice(&certifier_bytes);
    out.extend_from_slice(&txid_bytes);
    write_bitcoin_varint(&mut out, vout as u64);
    write_bitcoin_varint(&mut out, field_entries.len() as u64);
    for (k, v) in field_entries {
        let kb = k.as_bytes();
        let vb = v.as_bytes();
        write_bitcoin_varint(&mut out, kb.len() as u64);
        out.extend_from_slice(kb);
        write_bitcoin_varint(&mut out, vb.len() as u64);
        out.extend_from_slice(vb);
    }
    Some(out)
}

/// Verify a BRC-52 certificate signature using BRC-42 `anyone` derivation.
pub(crate) fn verify_brc52_certificate_signature(cert: &Value) -> bool {
    let Some(preimage) = serialize_brc52_certificate_preimage(cert) else {
        return false;
    };
    let Some(cert_type) = cert.get("type").and_then(Value::as_str) else {
        return false;
    };
    let Some(serial) = cert.get("serialNumber").and_then(Value::as_str) else {
        return false;
    };
    let Some(certifier_hex) = cert.get("certifier").and_then(Value::as_str) else {
        return false;
    };
    let Some(sig_hex) = cert.get("signature").and_then(Value::as_str) else {
        return false;
    };
    let Ok(sig_der) = decode_hex(sig_hex) else {
        return false;
    };
    if sig_der.is_empty() || sig_der.len() > 72 {
        return false;
    }
    let anyone = KeyDeriver::new(anyone_private_key());
    let key_id = format!("{cert_type} {serial}");
    let Ok(derived_pub) = anyone.derive_public_key(
        (2, "certificate signature"),
        &key_id,
        Counterparty::parse(Some(certifier_hex), false),
        false,
    ) else {
        return false;
    };
    let digest = sha256(&preimage);
    verify_ecdsa_der(&derived_pub, &digest, &sig_der).unwrap_or(false)
}

fn strip_internal_certificate_meta(mut cert: Value) -> Value {
    if let Some(obj) = cert.as_object_mut() {
        obj.remove("_origin");
    }
    cert
}

fn certificate_owner_origin(headers: &HashMap<String, String>) -> String {
    request_origin(headers)
        .map(|o| o.trim().to_ascii_lowercase())
        .filter(|o| !o.is_empty())
        .unwrap_or_else(|| "wallet".to_string())
}

/// Verify a BRC-52 certificate's subject binding, cryptographic certifier signature, and
/// (when present or required) decryptability of its `keyringForSubject` / `keyring` entries.
pub(crate) fn verify_brc52_certificate_and_keyring(
    cert: &Value,
    expected_subject: &str,
    deriver: Option<&KeyDeriver>,
    require_keyring: bool,
) -> Result<(), (&'static str, String)> {
    let Some(obj) = cert.as_object() else {
        return Err(("INVALID_CERTIFICATE", "Certificate must be a JSON object".into()));
    };
    let subject = obj
        .get("subject")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let expected = expected_subject.trim().to_ascii_lowercase();
    if !is_compressed_pubkey_hex(&subject) || subject != expected {
        return Err((
            "INVALID_CERTIFICATE",
            "Certificate subject does not match the active wallet identity key".into(),
        ));
    }
    if !verify_brc52_certificate_signature(cert) {
        return Err((
            "INVALID_CERTIFICATE",
            "Certificate failed BRC-52 cryptographic signature verification".into(),
        ));
    }
    let serial = obj.get("serialNumber").and_then(Value::as_str).unwrap_or_default();
    let certifier = obj.get("certifier").and_then(Value::as_str).unwrap_or_default();
    let keyring_opt = obj
        .get("keyringForSubject")
        .or_else(|| obj.get("keyring"));
    if let Some(kr_val) = keyring_opt {
        let Some(kr_map) = kr_val.as_object() else {
            return Err(("INVALID_KEYRING", "Certificate keyring must be an object".into()));
        };
        if require_keyring && kr_map.is_empty() {
            return Err(("INVALID_KEYRING", "Certificate keyring cannot be empty".into()));
        }
        if let Some(kd) = deriver {
            let certifier_cp = Counterparty::parse(Some(certifier), true);
            for (field, val) in kr_map {
                let Some(enc_b64) = val.as_str() else {
                    return Err((
                        "INVALID_KEYRING",
                        format!("Certificate keyring entry for '{field}' must be a string"),
                    ));
                };
                let Ok(enc_bytes) = BASE64.decode(enc_b64.trim()) else {
                    return Err((
                        "INVALID_KEYRING",
                        format!("Certificate keyring entry for '{field}' is not valid base64"),
                    ));
                };
                let key_id = format!("{serial} {field}");
                let pt = kd
                    .decrypt((2, "certificate field encryption"), &key_id, certifier_cp.clone(), &enc_bytes)
                    .map_err(|e| (
                        "KEYRING_DECRYPT_FAILED",
                        format!("Certificate keyring entry '{field}' failed subject decryption: {e}"),
                    ))?;
                if pt.is_empty() {
                    return Err((
                        "INVALID_KEYRING",
                        format!("Certificate keyring entry '{field}' decrypted to empty key"),
                    ));
                }
            }
        }
    } else if require_keyring {
        return Err(("INVALID_KEYRING", "Certificate is missing keyringForSubject".into()));
    }
    Ok(())
}

/// BRC-169 §4.1 handle-certificate verification result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandleCertificateVerdict {
    Verified(Value),
    Refused(&'static str),
}

/// Verify a BRC-169 handle certificate against `(handle, domain, identity_key)` and pinned certifier,
/// optionally accepting a delegated dev server key authorized by a BRC-52 `serverCertificate` signed by `pinned_certifier`.
pub fn verify_handle_certificate(
    raw: &Value,
    handle: &str,
    domain: &str,
    identity_key: &str,
    pinned_certifier: Option<&str>,
) -> HandleCertificateVerdict {
    verify_handle_certificate_with_server_cert(raw, handle, domain, identity_key, pinned_certifier, None)
}

/// Same as [`verify_handle_certificate`], also checking an optional `server_certificate` carried alongside the response envelope.
pub fn verify_handle_certificate_with_server_cert(
    raw: &Value,
    handle: &str,
    domain: &str,
    identity_key: &str,
    pinned_certifier: Option<&str>,
    server_certificate: Option<&Value>,
) -> HandleCertificateVerdict {
    if raw.is_null() {
        return HandleCertificateVerdict::Refused("missing");
    }
    let Some(obj) = raw.as_object() else {
        return HandleCertificateVerdict::Refused("malformed");
    };
    if obj.get("_dev").and_then(Value::as_bool) == Some(true)
        || obj
            .get("signature")
            .and_then(Value::as_str)
            .is_some_and(|s| s.starts_with("dev-placeholder"))
    {
        return HandleCertificateVerdict::Refused("placeholder");
    }
    let req_str = |k: &str| {
        obj.get(k)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    };
    let (Some(cert_type), Some(serial), Some(subject_raw), Some(certifier_raw), Some(rev), Some(sig), Some(fields_obj)) = (
        req_str("type"),
        req_str("serialNumber"),
        req_str("subject"),
        req_str("certifier"),
        req_str("revocationOutpoint"),
        req_str("signature"),
        obj.get("fields").and_then(Value::as_object),
    ) else {
        return HandleCertificateVerdict::Refused("malformed");
    };
    let mut plain_fields = serde_json::Map::new();
    for (k, v) in fields_obj {
        let Some(sv) = v.as_str() else {
            return HandleCertificateVerdict::Refused("malformed");
        };
        plain_fields.insert(k.clone(), Value::String(sv.to_string()));
    }
    let subject = subject_raw.to_ascii_lowercase();
    let certifier = certifier_raw.to_ascii_lowercase();
    if !is_compressed_pubkey_hex(&subject) || !is_compressed_pubkey_hex(&certifier) {
        return HandleCertificateVerdict::Refused("malformed");
    }
    if cert_type != BRC169_HANDLE_CERT_TYPE {
        return HandleCertificateVerdict::Refused("wrong-type");
    }
    let domain_lower = domain.trim().to_ascii_lowercase();
    let Some(pinned) = pinned_certifier else {
        return HandleCertificateVerdict::Refused("unknown-domain");
    };
    let pinned_lower = pinned.to_ascii_lowercase();
    if certifier != pinned_lower {
        let delegated_cert = server_certificate.or_else(|| obj.get("serverCertificate"));
        let delegated_ok = delegated_cert.is_some_and(|sc| {
            handcash_bitcoin::issuer::verify_server_certificate_delegation(
                sc,
                &certifier,
                &pinned_lower,
            )
        });
        if !delegated_ok {
            return HandleCertificateVerdict::Refused("wrong-certifier");
        }
    }
    if subject != identity_key.trim().to_ascii_lowercase() {
        return HandleCertificateVerdict::Refused("subject-mismatch");
    }
    let field_handle = plain_fields
        .get("handle")
        .and_then(Value::as_str)
        .and_then(handle_certificate_field);
    let field_domain = plain_fields
        .get("domain")
        .and_then(Value::as_str)
        .and_then(handle_certificate_field);
    if field_handle.as_deref() != Some(&handle.trim().to_ascii_lowercase())
        || field_domain.as_deref() != Some(domain_lower.as_str())
    {
        return HandleCertificateVerdict::Refused("field-mismatch");
    }
    let normalized = json!({
        "type": cert_type,
        "serialNumber": serial,
        "subject": subject,
        "certifier": certifier,
        "revocationOutpoint": rev,
        "fields": Value::Object(plain_fields),
        "signature": sig,
    });
    if !verify_brc52_certificate_signature(&normalized) {
        return HandleCertificateVerdict::Refused("bad-signature");
    }
    HandleCertificateVerdict::Verified(normalized)
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaimedHandleIpt {
    pub asset_id: String,
    pub outpoint: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub txid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deploy_outpoint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub beacon_outpoint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issuer_identity_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fee_mode: Option<String>,
}

/// Parse compact IPT metadata from either a BRC-CLOUD `iptnft` binding or a local
/// `ipt` record, rejecting mismatched handle/identity bindings and dropping raw EF blobs.
pub fn parse_claimed_handle_ipt(
    container: &Value,
    expected_handle: &str,
    expected_ik: &str,
) -> Option<ClaimedHandleIpt> {
    let exp_handle = expected_handle
        .trim()
        .trim_start_matches(['$', '@'])
        .to_ascii_lowercase();
    let exp_ik = expected_ik.trim().to_ascii_lowercase();
    let (obj, is_server_iptnft) = if let Some(v) = container.get("iptnft").filter(|v| v.is_object()) {
        (v, true)
    } else if let Some(v) = container.get("ipt").filter(|v| v.is_object()) {
        (v, false)
    } else {
        return None;
    };
    if is_server_iptnft {
        if let Some(profile) = obj.get("profile").and_then(Value::as_str) {
            if !profile.eq_ignore_ascii_case("iptnft") {
                return None;
            }
        }
        if let Some(h) = obj.get("handle").and_then(Value::as_str) {
            let norm = h.trim().trim_start_matches(['$', '@']).to_ascii_lowercase();
            if !exp_handle.is_empty() && norm != exp_handle {
                return None;
            }
        }
        if let Some(ik) = obj.get("identityKey").and_then(Value::as_str) {
            let norm = ik.trim().to_ascii_lowercase();
            if !exp_ik.is_empty() && norm != exp_ik {
                return None;
            }
        }
    }
    let non_empty = |k: &str| {
        obj.get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    };
    let asset_id = non_empty("assetId")?;
    let outpoint = non_empty("tipOutpoint").or_else(|| non_empty("outpoint"))?;
    let txid = non_empty("txid").or_else(|| {
        outpoint
            .split('_')
            .next()
            .filter(|s| is_hex_of_len(s, 64))
            .map(str::to_ascii_lowercase)
    });
    Some(ClaimedHandleIpt {
        asset_id,
        outpoint,
        txid,
        deploy_outpoint: non_empty("deployOutpoint"),
        beacon_outpoint: non_empty("beaconOutpoint"),
        issuer_identity_key: non_empty("issuerIdentityKey").map(|s| s.to_ascii_lowercase()),
        fee_mode: non_empty("feeMode"),
    })
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaimedHandleState {
    pub handle: String,
    pub display: String,
    pub identity_key: String,
    pub claimed_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub certificate: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ipt: Option<ClaimedHandleIpt>,
}

fn claimed_handles_storage_key(summary: &crate::state::SessionSummary) -> String {
    let ik = summary.identity_key.trim().to_ascii_lowercase();
    format!("{CLAIMED_HANDLES_STORAGE_KEY}:wallet:{}:{}:{ik}", summary.chain, summary.account_index)
}

fn claimed_handle_storage_keys(summary: &crate::state::SessionSummary) -> [String; 2] {
    let ik = summary.identity_key.trim().to_ascii_lowercase();
    [
        format!("{CLAIMED_HANDLE_STORAGE_KEY}:wallet:{}:{}:{ik}", summary.chain, summary.account_index),
        format!("{LEGACY_CLAIMED_HANDLE_KEY_BASE}:wallet:{}:{}:{ik}", summary.chain, summary.account_index),
    ]
}

fn parse_claimed_handle_value(v: &Value, expected_ik: &str) -> Option<ClaimedHandleState> {
    let handle = v
        .get("handle")
        .and_then(Value::as_str)
        .map(|s| s.trim().trim_start_matches(['$', '@']).to_ascii_lowercase())
        .filter(|s| !s.is_empty())?;
    let identity_key = v
        .get("identityKey")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| expected_ik.to_ascii_lowercase());
    if !expected_ik.is_empty() && !identity_key.eq_ignore_ascii_case(expected_ik) {
        return None;
    }
    let claimed_at = v.get("claimedAt").and_then(Value::as_i64).unwrap_or(0);
    let display = v
        .get("display")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| format_fully_qualified_handle(&handle, HOME_HANDLE_DOMAIN));
    let certificate = v.get("certificate").filter(|c| c.is_object()).cloned();
    let ipt = parse_claimed_handle_ipt(v, &handle, &identity_key);
    Some(ClaimedHandleState {
        handle,
        display,
        identity_key,
        claimed_at,
        certificate,
        ipt,
    })
}

/// Read all locally persisted claimed handles for `summary` (multi-handle store + legacy fallback).
pub fn read_claimed_cloud_handles(
    services: &AppServices,
    summary: &crate::state::SessionSummary,
) -> Vec<ClaimedHandleState> {
    let ik = summary.identity_key.trim().to_ascii_lowercase();
    let mut by_handle: std::collections::BTreeMap<String, ClaimedHandleState> =
        std::collections::BTreeMap::new();
    let mut merge = |st: ClaimedHandleState| {
        let norm = st.handle.to_ascii_lowercase();
        match by_handle.get_mut(&norm) {
            None => {
                by_handle.insert(norm, st);
            }
            Some(prev) => {
                if st.claimed_at > prev.claimed_at {
                    prev.claimed_at = st.claimed_at;
                    if !st.display.trim().is_empty() {
                        prev.display = st.display;
                    }
                }
                if prev.certificate.is_none() && st.certificate.is_some() {
                    prev.certificate = st.certificate;
                }
                if prev.ipt.is_none() && st.ipt.is_some() {
                    prev.ipt = st.ipt;
                }
            }
        }
    };
    let multi_key = claimed_handles_storage_key(summary);
    if let Some(raw) = services.durable.get(&multi_key) {
        if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&raw) {
            for item in &arr {
                if let Some(st) = parse_claimed_handle_value(item, &ik) {
                    merge(st);
                }
            }
        }
    }
    for key in claimed_handle_storage_keys(summary) {
        let Some(raw) = services.durable.get(&key) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        if let Some(st) = parse_claimed_handle_value(&v, &ik) {
            merge(st);
        }
    }
    let mut out: Vec<ClaimedHandleState> = by_handle.into_values().collect();
    out.sort_by(|a, b| b.claimed_at.cmp(&a.claimed_at).then_with(|| a.handle.cmp(&b.handle)));
    out
}

/// Persist a claimed handle by upserting into the multi-handle store (preserving all
/// previously owned handles on this account) and updating the legacy single-slot keys
/// with the primary handle for backwards compatibility.
pub(crate) fn upsert_claimed_cloud_handle(
    services: &AppServices,
    summary: &crate::state::SessionSummary,
    state: &ClaimedHandleState,
) {
    let mut list = read_claimed_cloud_handles(services, summary);
    let norm = state.handle.trim().trim_start_matches(['$', '@']).to_ascii_lowercase();
    if norm.is_empty() {
        return;
    }
    let mut next = state.clone();
    next.handle = norm.clone();
    next.identity_key = state.identity_key.trim().to_ascii_lowercase();
    if let Some(existing) = list.iter_mut().find(|h| h.handle.eq_ignore_ascii_case(&norm)) {
        if next.certificate.is_none() {
            next.certificate = existing.certificate.clone();
        }
        if next.ipt.is_none() {
            next.ipt = existing.ipt.clone();
        }
        *existing = next.clone();
    } else {
        list.push(next.clone());
    }
    list.sort_by(|a, b| b.claimed_at.cmp(&a.claimed_at).then_with(|| a.handle.cmp(&b.handle)));
    let multi_key = claimed_handles_storage_key(summary);
    if let Ok(encoded_list) = serde_json::to_string(&list) {
        let _ = services.durable.set(&multi_key, &encoded_list, false);
    }
    if let Some(primary) = list.first() {
        if let Ok(encoded) = serde_json::to_string(primary) {
            for key in claimed_handle_storage_keys(summary) {
                let _ = services.durable.set(&key, &encoded, false);
            }
        }
    }
}

fn remove_claimed_cloud_handle(
    services: &AppServices,
    summary: &crate::state::SessionSummary,
    handle: &str,
) {
    let norm = handle.trim().trim_start_matches(['$', '@']).to_ascii_lowercase();
    let mut list = read_claimed_cloud_handles(services, summary);
    list.retain(|h| !h.handle.eq_ignore_ascii_case(&norm));
    let multi_key = claimed_handles_storage_key(summary);
    if list.is_empty() {
        services.durable.remove(&multi_key);
        for key in claimed_handle_storage_keys(summary) {
            services.durable.remove(&key);
        }
    } else {
        if let Ok(encoded_list) = serde_json::to_string(&list) {
            let _ = services.durable.set(&multi_key, &encoded_list, false);
        }
        if let Some(primary) = list.first() {
            if let Ok(encoded) = serde_json::to_string(primary) {
                for key in claimed_handle_storage_keys(summary) {
                    let _ = services.durable.set(&key, &encoded, false);
                }
            }
        }
    }
}

/// Persist `handle` as the account's default/primary selected handle without
/// discarding any other owned handles. Fails closed if `handle` is not owned
/// by `summary`. Writes into the existing `AccountMeta`-replicated primary
/// handle keys with a monotonically newer `claimedAt` so LWW sync propagates
/// the user's choice across devices.
pub fn set_default_claimed_handle(
    services: &AppServices,
    summary: &crate::state::SessionSummary,
    handle: &str,
) -> Result<ClaimedHandleState, String> {
    let norm = normalize_handle_name(handle);
    if norm.is_empty() {
        return Err("Invalid handle".into());
    }
    let handles = services.claimed_handles_for(
        &summary.chain,
        summary.account_index,
        &summary.identity_key,
    );
    let Some(mut selected) = handles
        .iter()
        .find(|h| h.handle.eq_ignore_ascii_case(&norm))
        .cloned()
    else {
        return Err(format!("Handle ${norm} is not on this account."));
    };
    let max_claimed_at = handles.iter().map(|h| h.claimed_at).max().unwrap_or(0);
    selected.handle = norm;
    selected.identity_key = summary.identity_key.trim().to_ascii_lowercase();
    selected.claimed_at = crate::state::now_ms().max(max_claimed_at.saturating_add(1));
    let encoded = serde_json::to_string(&selected)
        .map_err(|e| format!("Failed to encode handle: {e}"))?;
    for key in claimed_handle_storage_keys(summary) {
        let _ = services.durable.set(&key, &encoded, false);
    }
    Ok(selected)
}

pub(crate) fn resolve_handles_base_url(services: &AppServices) -> String {
    services
        .durable
        .get("handcash.walletConfig.v1")
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| {
            v.get("historyBaseUrl")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| handcash_shell::bridge_protocol::is_allowed_https_or_loopback_url(s))
                .map(ToString::to_string)
        })
        .unwrap_or_else(|| handcash_primitives::HANDCASH_SERVICES_PROXY_URL.to_string())
        .trim_end_matches('/')
        .to_string()
}

/// Read the primary locally persisted claimed handle for the active account.
pub fn read_claimed_cloud_handle(
    services: &AppServices,
    summary: &crate::state::SessionSummary,
) -> Option<ClaimedHandleState> {
    read_claimed_cloud_handles(services, summary).into_iter().next()
}

fn persist_claimed_cloud_handle(
    services: &AppServices,
    summary: &crate::state::SessionSummary,
    state: &ClaimedHandleState,
) {
    upsert_claimed_cloud_handle(services, summary, state);
}

/// Record a durable `mint-collectable` Activity entry for a server-minted handle IPT
/// (`iptnft`) idempotently, skipping if already recorded by asset ID or local mint txid.
pub(crate) fn record_claimed_handle_ipt_activity(
    services: &AppServices,
    summary: &crate::state::SessionSummary,
    handle: &str,
    ipt: &ClaimedHandleIpt,
    origin: &str,
) {
    let clean = normalize_handle_name(handle);
    if clean.is_empty() || ipt.asset_id.trim().is_empty() {
        return;
    }
    let activity_id = format!("handle-ipt:{}", ipt.asset_id);
    let ipt_txid_low = ipt
        .txid
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let existing = services.read_app_activity_rows(summary);
    let already_recorded = existing.iter().any(|entry| {
        if entry.get("id").and_then(Value::as_str) == Some(activity_id.as_str()) {
            return true;
        }
        if let Some(ref tx_low) = ipt_txid_low {
            let row_tx = entry
                .get("txid")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase());
            let row_method = entry.get("method").and_then(Value::as_str);
            if row_tx.as_deref() == Some(tx_low.as_str()) && row_method == Some("mint-collectable") {
                return true;
            }
        }
        false
    });
    if already_recorded {
        return;
    }
    let label = format!("${clean} identity key");
    let mut payload = json!({
        "id": activity_id,
        "kind": "earned",
        "method": "mint-collectable",
        "origin": origin,
        "sats": 0,
        "status": "complete",
        "description": format!("Issued {label}"),
        "at": crate::state::now_ms(),
        "item": {
            "name": label,
            "origin": ipt.asset_id,
            "outpoint": ipt.outpoint,
            "tokenId": Value::Null,
            "isToken": false,
            "amt": "1",
            "dec": 0,
        },
    });
    if let Some(ref tx) = ipt_txid_low {
        payload["txid"] = Value::String(tx.clone());
    }
    if let Some(ref issuer_ik) = ipt.issuer_identity_key {
        payload["from"] = Value::String(issuer_ik.clone());
    }
    services.record_app_activity(summary, payload);
}

/// Verified BRC-169 handle-to-identity resolution result (`HC-S43-01`, `HC-S31-05`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedCloudHandle {
    pub handle: String,
    pub domain: String,
    pub display: String,
    pub identity_key: String,
    pub messagebox: Option<String>,
    pub certificate: Value,
}

/// Resolve a `$handle` via BRC-CLOUD and cryptographically verify its BRC-169 handle certificate
/// against the pinned certifier before trusting the handle-to-identity binding (`HC-S43-01`, `HC-S31-05`).
pub fn resolve_and_verify_cloud_handle(
    services: &AppServices,
    raw_handle: &str,
) -> Result<VerifiedCloudHandle, String> {
    let base = resolve_handles_base_url(services);
    resolve_and_verify_cloud_handle_with_base(raw_handle, &base, HOME_HANDLE_CERTIFIER_PUB)
}

const HANDLE_RESOLVE_CONNECT_TIMEOUT_SECS: u64 = 10;
const HANDLE_RESOLVE_REQUEST_TIMEOUT_SECS: u64 = 20;
const HANDLE_RESOLVE_MAX_ATTEMPTS: usize = 2;
const HANDLE_RESOLVE_RETRY_BACKOFF_MS: u64 = 250;

/// Format an error together with its nested `source()` chain so transport root causes
/// (timeout, TLS, DNS, connection reset) are never hidden behind a generic top-level message.
fn format_error_chain(err: &dyn std::error::Error) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut current: Option<&dyn std::error::Error> = Some(err);
    while let Some(e) = current {
        let msg = e.to_string().trim().to_string();
        if !msg.is_empty() && parts.last().map(String::as_str) != Some(msg.as_str()) {
            parts.push(msg);
        }
        current = e.source();
    }
    parts.join(": ")
}

fn is_retryable_handle_resolve_status(status: u16) -> bool {
    matches!(status, 429 | 502 | 503 | 504)
}

fn is_retryable_handle_resolve_error(err: &reqwest::Error) -> bool {
    err.is_timeout() || err.is_connect() || err.is_body() || err.is_request()
}

/// Shared pooled keep-alive blocking HTTP client for BRC-169 handle resolution.
fn handle_resolve_http_client() -> Result<&'static reqwest::blocking::Client, String> {
    static CLIENT: std::sync::OnceLock<reqwest::blocking::Client> = std::sync::OnceLock::new();
    if let Some(c) = CLIENT.get() {
        return Ok(c);
    }
    let built = reqwest::blocking::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(HANDLE_RESOLVE_CONNECT_TIMEOUT_SECS))
        .timeout(std::time::Duration::from_secs(HANDLE_RESOLVE_REQUEST_TIMEOUT_SECS))
        .pool_max_idle_per_host(4)
        .build()
        .map_err(|e| format!("HTTP client init failed: {}", format_error_chain(&e)))?;
    Ok(CLIENT.get_or_init(|| built))
}

pub fn resolve_and_verify_cloud_handle_with_base(
    raw_handle: &str,
    base_url: &str,
    pinned_certifier: &str,
) -> Result<VerifiedCloudHandle, String> {
    let (handle, explicit_domain) = parse_cloud_handle_and_domain(raw_handle)?;
    if let Some(ref domain) = explicit_domain {
        if domain != HOME_HANDLE_DOMAIN {
            return Err(format!(
                "Handle domain @{domain} is not supported yet (no pinned BRC-169 certifier)."
            ));
        }
    }
    if !handcash_shell::bridge_protocol::is_allowed_https_or_loopback_url(base_url) {
        return Err("Handle directory URL must be https:// or loopback http://".into());
    }
    let url = format!(
        "{}/.well-known/metanet-handles/resolve?handle={handle}",
        base_url.trim_end_matches('/')
    );
    let client = handle_resolve_http_client()?;
    let mut last_err: Option<String> = None;
    let mut resp_opt: Option<reqwest::blocking::Response> = None;
    for attempt in 0..HANDLE_RESOLVE_MAX_ATTEMPTS {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(
                HANDLE_RESOLVE_RETRY_BACKOFF_MS * attempt as u64,
            ));
        }
        match client
            .get(&url)
            .header("Accept", "application/json")
            .send()
        {
            Ok(resp) => {
                let status = resp.status().as_u16();
                if is_retryable_handle_resolve_status(status)
                    && attempt + 1 < HANDLE_RESOLVE_MAX_ATTEMPTS
                {
                    last_err = Some(format!("Could not resolve ${handle} (HTTP {status})."));
                    continue;
                }
                resp_opt = Some(resp);
                break;
            }
            Err(e) => {
                let detail = format_error_chain(&e);
                let msg = format!("Could not resolve ${handle}: {detail}");
                if is_retryable_handle_resolve_error(&e)
                    && attempt + 1 < HANDLE_RESOLVE_MAX_ATTEMPTS
                {
                    last_err = Some(msg);
                    continue;
                }
                return Err(msg);
            }
        }
    }
    let resp = resp_opt.ok_or_else(|| {
        last_err.unwrap_or_else(|| format!("Could not resolve ${handle}."))
    })?;
    let status = resp.status().as_u16();
    if status == 404 || status == 410 {
        return Err(format!("Handle ${handle} was not found."));
    }
    if !resp.status().is_success() {
        return Err(format!("Could not resolve ${handle} (HTTP {status})."));
    }
    let data: Value = resp
        .json()
        .map_err(|e| format!("Invalid resolve response for ${handle}: {}", format_error_chain(&e)))?;
    let resp_handle = data
        .get("handle")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let resp_domain = data
        .get("domain")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_else(|| HOME_HANDLE_DOMAIN.to_string());
    let resp_ik = data
        .get("identityKey")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if resp_handle != handle || !is_compressed_pubkey_hex(&resp_ik) {
        return Err(format!("Handle directory answered with mismatched handle or key for ${handle}."));
    }
    if let Some(ref domain) = explicit_domain {
        if resp_domain != *domain {
            return Err(format!(
                "Handle directory answered for @{resp_handle}@{resp_domain} instead of @{handle}@{domain}."
            ));
        }
    }
    let pinned = if resp_domain == HOME_HANDLE_DOMAIN {
        Some(pinned_certifier)
    } else {
        None
    };
    let cert = match verify_handle_certificate_with_server_cert(
        data.get("certificate").unwrap_or(&Value::Null),
        &resp_handle,
        &resp_domain,
        &resp_ik,
        pinned,
        data.get("serverCertificate"),
    ) {
        HandleCertificateVerdict::Verified(c) => c,
        HandleCertificateVerdict::Refused(reason) => {
            return Err(format!("Handle ${handle} failed BRC-169 certificate verification ({reason})."));
        }
    };
    let messagebox = data
        .get("messagebox")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|u| handcash_shell::bridge_protocol::is_allowed_https_or_loopback_url(u))
        .map(ToString::to_string);
    Ok(VerifiedCloudHandle {
        display: format!("${resp_handle}"),
        handle: resp_handle,
        domain: resp_domain,
        identity_key: resp_ik,
        messagebox,
        certificate: cert,
    })
}

pub(crate) fn sync_held_handle_certificate(
    services: &AppServices,
    identity_key: &str,
    wallet_cert: Option<&Value>,
    pinned_certifier: &str,
    deriver: Option<&KeyDeriver>,
) -> bool {
    sync_held_handle_certificate_with_server_cert(
        services,
        identity_key,
        wallet_cert,
        pinned_certifier,
        None,
        deriver,
    )
}

pub(crate) fn sync_held_handle_certificate_with_server_cert(
    services: &AppServices,
    identity_key: &str,
    wallet_cert: Option<&Value>,
    pinned_certifier: &str,
    server_certificate: Option<&Value>,
    deriver: Option<&KeyDeriver>,
) -> bool {
    let mut certs = load_certificates(services, identity_key);
    let pinned_lower = pinned_certifier.to_ascii_lowercase();
    if let Some(raw) = wallet_cert {
        let valid_cert = (|| -> Result<Value, String> {
            let obj = raw
                .as_object()
                .ok_or_else(|| "walletCertificate is not a JSON object".to_string())?;
            let cert_type = obj
                .get("type")
                .and_then(Value::as_str)
                .ok_or_else(|| "walletCertificate missing type".to_string())?;
            let serial = obj
                .get("serialNumber")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "walletCertificate missing serialNumber".to_string())?;
            let subject = obj
                .get("subject")
                .and_then(Value::as_str)
                .ok_or_else(|| "walletCertificate missing subject".to_string())?
                .to_ascii_lowercase();
            let certifier = obj
                .get("certifier")
                .and_then(Value::as_str)
                .ok_or_else(|| "walletCertificate missing certifier".to_string())?
                .to_ascii_lowercase();
            let rev = obj
                .get("revocationOutpoint")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "walletCertificate missing revocationOutpoint".to_string())?;
            let sig = obj
                .get("signature")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "walletCertificate missing signature".to_string())?;
            let fields = obj
                .get("fields")
                .and_then(Value::as_object)
                .ok_or_else(|| "walletCertificate missing fields".to_string())?;
            let keyring = obj
                .get("keyringForSubject")
                .and_then(Value::as_object)
                .ok_or_else(|| "walletCertificate missing keyringForSubject".to_string())?;
            if !fields.values().all(Value::is_string) || !keyring.values().all(Value::is_string) {
                return Err("walletCertificate fields or keyringForSubject contain non-string values".to_string());
            }
            if cert_type != BRC169_HANDLE_CERT_TYPE {
                return Err(format!("walletCertificate wrong type: {cert_type}"));
            }
            if subject != identity_key.to_ascii_lowercase() {
                return Err(format!("walletCertificate subject {subject} != {identity_key}"));
            }
            if certifier != pinned_lower {
                let delegated_cert = server_certificate.or_else(|| obj.get("serverCertificate"));
                let delegated_ok = delegated_cert.is_some_and(|sc| {
                    handcash_bitcoin::issuer::verify_server_certificate_delegation(
                        sc,
                        &certifier,
                        &pinned_lower,
                    )
                });
                if !delegated_ok {
                    return Err(format!(
                        "walletCertificate certifier {certifier} does not match pinned {pinned_lower} and lacks valid serverCertificate delegation"
                    ));
                }
            }
            let candidate = json!({
                "type": cert_type,
                "serialNumber": serial,
                "subject": subject,
                "certifier": certifier,
                "revocationOutpoint": rev,
                "fields": Value::Object(fields.clone()),
                "signature": sig,
                "keyringRevealer": "certifier",
                "keyringForSubject": Value::Object(keyring.clone()),
                "_origin": "wallet",
            });
            // HC-S14-01 / HC-S15-05 / HC-S16-01: Verify BRC-52 signature & subject keyring before storing.
            verify_brc52_certificate_and_keyring(&candidate, identity_key, deriver, true)
                .map_err(|(code, msg)| format!("walletCertificate BRC-52 verification failed ({code}): {msg}"))?;
            Ok(candidate)
        })();
        let cert = match valid_cert {
            Ok(c) => c,
            Err(reason) => {
                log::warn!("[handle-cert] sync_held_handle_certificate rejected: {reason}");
                // Refuse forged/invalid walletCertificate without clobbering any existing valid cert.
                return false;
            }
        };
        let wanted_serial = cert.get("serialNumber").and_then(Value::as_str);
        // Multi-handle support: keep all previously held BRC-169 handle certificates
        // instead of relinquishing them when acquiring another handle; only deduplicate
        // by serialNumber.
        if let Some(ws) = wanted_serial {
            certs.retain(|c| c.get("serialNumber").and_then(Value::as_str) != Some(ws));
        }
        certs.push(cert);
        save_certificates(services, identity_key, &certs);
        return true;
    }
    // wallet_cert == None: explicitly relinquish held handle certificates for this certifier.
    certs.retain(|c| {
        !(c.get("type").and_then(Value::as_str) == Some(BRC169_HANDLE_CERT_TYPE)
            && c.get("certifier")
                .and_then(Value::as_str)
                .is_some_and(|s| s.eq_ignore_ascii_case(&pinned_lower)))
    });
    save_certificates(services, identity_key, &certs);
    true
}

/// Clear local claimed handle cache (either a specific handle when `body.handle` is
/// provided, or all claimed handles and held handle certificates when omitted).
pub fn clear_claimed_cloud_handle_with_body(
    services: &AppServices,
    summary: &crate::state::SessionSummary,
    body: &Value,
) -> BridgeReply {
    if let Some(raw_h) = body
        .get("handle")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        remove_claimed_cloud_handle(services, summary, raw_h);
        return json_reply(200, json!({ "cleared": true, "handle": raw_h.trim_start_matches(['$', '@']).to_ascii_lowercase() }));
    }
    clear_claimed_cloud_handle(services, summary)
}

/// Clear local claimed handle cache and relinquish held handle certificates.
pub fn clear_claimed_cloud_handle(
    services: &AppServices,
    summary: &crate::state::SessionSummary,
) -> BridgeReply {
    services.durable.remove(&claimed_handles_storage_key(summary));
    for key in claimed_handle_storage_keys(summary) {
        services.durable.remove(&key);
    }
    sync_held_handle_certificate(services, &summary.identity_key, None, HOME_HANDLE_CERTIFIER_PUB, None);
    json_reply(200, json!({ "cleared": true }))
}

#[derive(Clone, Debug)]
struct CloudClaimFailure {
    status: u16,
    code: Option<String>,
    reason: Option<String>,
    message: String,
}

fn is_hex_of_len(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_compressed_identity_key(s: &str) -> bool {
    (s.starts_with("02") || s.starts_with("03")) && is_hex_of_len(s, 66)
}

fn normalize_claim_proof_args(body: &Value) -> Result<(Option<String>, Option<String>), CloudClaimFailure> {
    let mut legacy_proof: Option<String> = None;
    let mut challenge: Option<String> = None;

    if let Some(lp_val) = body.get("legacyProof") {
        let trimmed = lp_val.as_str().map(str::trim).unwrap_or_default();
        if !is_hex_of_len(trimmed, 128) {
            return Err(CloudClaimFailure {
                status: 400,
                code: Some("legacy-proof-malformed".into()),
                reason: None,
                message: "Invalid legacyProof (expected 128-char hex signature)".into(),
            });
        }
        legacy_proof = Some(trimmed.to_ascii_lowercase());
        let has_challenge = body
            .get("challenge")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        if !has_challenge && body.get("challenge").is_none_or(|v| v.as_str().is_some_and(|s| s.trim().is_empty())) {
            return Err(CloudClaimFailure {
                status: 400,
                code: Some("challenge-required".into()),
                reason: None,
                message: "A claim challenge is required when supplying legacyProof".into(),
            });
        }
    }

    if let Some(ch_val) = body.get("challenge") {
        let trimmed = ch_val.as_str().map(str::trim).unwrap_or_default();
        if !is_hex_of_len(trimmed, 64) {
            return Err(CloudClaimFailure {
                status: 400,
                code: Some("challenge-invalid".into()),
                reason: None,
                message: "Invalid claim challenge (expected 64-char hex)".into(),
            });
        }
        challenge = Some(trimmed.to_ascii_lowercase());
    }

    Ok((legacy_proof, challenge))
}

fn cloud_claim_failure_reply(err: &CloudClaimFailure) -> BridgeReply {
    let code = err.code.as_deref().unwrap_or("HANDLE_CLAIM_FAILED");
    let mut obj = serde_json::Map::new();
    obj.insert("status".into(), json!("error"));
    obj.insert("code".into(), json!(code));
    if let Some(reason) = err.reason.as_deref() {
        obj.insert("reason".into(), json!(reason));
    }
    obj.insert("description".into(), json!(err.message));
    json_reply(err.status, Value::Object(obj))
}

fn parse_brc_cloud_error(status: u16, raw: &str) -> CloudClaimFailure {
    let mut detail = raw.chars().take(160).collect::<String>();
    let mut code: Option<String> = None;
    let mut reason: Option<String> = None;
    if let Ok(v) = serde_json::from_str::<Value>(raw) {
        if let Some(err) = v.get("error") {
            if let Some(s) = err.as_str() {
                detail = s.to_string();
                code = Some(s.to_string());
            } else if let Some(obj) = err.as_object() {
                if let Some(r) = obj.get("reason").and_then(Value::as_str) {
                    reason = Some(r.to_string());
                }
                if let Some(c) = obj.get("code").and_then(Value::as_str) {
                    code = Some(c.to_string());
                    detail = c.to_string();
                } else if let Some(m) = obj.get("message").and_then(Value::as_str) {
                    detail = m.to_string();
                }
            }
        } else if let Some(m) = v.get("message").and_then(Value::as_str) {
            detail = m.to_string();
        }
    }
    let suffix = if detail.is_empty() { String::new() } else { format!(": {detail}") };
    CloudClaimFailure {
        status,
        code,
        reason,
        message: format!("Handle claim failed ({status}){suffix}"),
    }
}

fn claim_handle_remote(
    handle: &str,
    identity_key: &str,
    root_key: &SecretKeyBytes,
    base_url: &str,
    pinned_certifier: &str,
    supplied_challenge: Option<&str>,
    legacy_proof: Option<&str>,
) -> Result<(String, Value, Option<Value>, Option<ClaimedHandleIpt>), CloudClaimFailure> {
    let base = base_url.trim_end_matches('/');
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| CloudClaimFailure {
            status: 502,
            code: None,
            reason: None,
            message: format!("HTTP client init failed: {e}"),
        })?;
    let challenge: String = if let Some(ch) = supplied_challenge {
        ch.to_string()
    } else {
        let challenge_url = format!("{base}/v1/claim/challenge");
        let challenge_body = json!({ "handle": handle, "identityKey": identity_key });
        let challenge_res = client
            .post(&challenge_url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .json(&challenge_body)
            .send()
            .map_err(|e| CloudClaimFailure {
                status: 502,
                code: None,
                reason: None,
                message: format!("Handle claim challenge failed: {e}"),
            })?;
        if !challenge_res.status().is_success() {
            let status = challenge_res.status().as_u16();
            let raw = challenge_res.text().unwrap_or_default();
            let mut parsed = parse_brc_cloud_error(status, &raw);
            parsed.message = parsed.message.replacen("Handle claim failed", "Handle claim challenge failed", 1);
            return Err(parsed);
        }
        let challenge_json: Value = challenge_res.json().map_err(|e| CloudClaimFailure {
            status: 502,
            code: None,
            reason: None,
            message: format!("Invalid handle claim challenge response: {e}"),
        })?;
        challenge_json
            .get("challenge")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .ok_or_else(|| CloudClaimFailure {
                status: 502,
                code: None,
                reason: None,
                message: "Handle claim challenge was not returned".into(),
            })?
    };

    let claim_url = format!("{base}/v1/claim");
    let mut claim_body = serde_json::Map::new();
    claim_body.insert("handle".into(), json!(handle));
    claim_body.insert("identityKey".into(), json!(identity_key));
    claim_body.insert("challenge".into(), json!(challenge));
    if let Some(proof) = legacy_proof {
        claim_body.insert("legacyProof".into(), json!(proof));
    }
    let claim_body_str = Value::Object(claim_body).to_string();
    let signed_headers = crate::native_services::signed_identity_request_headers(
        root_key,
        "handle-claim",
        "POST",
        &claim_url,
        "application/json",
        claim_body_str.as_bytes(),
        crate::state::now_ms(),
        "",
        "",
        "",
    )
    .map_err(|e| CloudClaimFailure {
        status: 500,
        code: None,
        reason: None,
        message: format!("Could not sign handle claim request: {e}"),
    })?;
    let mut req = client
        .post(&claim_url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json");
    for (k, v) in signed_headers {
        req = req.header(k, v);
    }
    let claim_res = req
        .body(claim_body_str)
        .send()
        .map_err(|e| CloudClaimFailure {
            status: 502,
            code: None,
            reason: None,
            message: format!("Handle claim failed: {e}"),
        })?;
    if !claim_res.status().is_success() {
        let status = claim_res.status().as_u16();
        let raw = claim_res.text().unwrap_or_default();
        return Err(parse_brc_cloud_error(status, &raw));
    }
    let data: Value = claim_res.json().map_err(|e| CloudClaimFailure {
        status: 502,
        code: None,
        reason: None,
        message: format!("Invalid handle claim response: {e}"),
    })?;
    let resp_handle = data
        .get("handle")
        .and_then(Value::as_str)
        .unwrap_or(handle)
        .to_ascii_lowercase();
    let resp_domain = data
        .get("domain")
        .and_then(Value::as_str)
        .unwrap_or(HOME_HANDLE_DOMAIN)
        .to_ascii_lowercase();
    let resp_ik = data
        .get("identityKey")
        .and_then(Value::as_str)
        .unwrap_or(identity_key)
        .to_ascii_lowercase();
    if resp_ik != identity_key.to_ascii_lowercase() {
        return Err(CloudClaimFailure {
            status: 502,
            code: None,
            reason: None,
            message: "Handle claim answered for a different identity key".into(),
        });
    }
    let cert_raw = data.get("certificate").unwrap_or(&Value::Null);
    let cert = match verify_handle_certificate_with_server_cert(
        cert_raw,
        &resp_handle,
        &resp_domain,
        &resp_ik,
        if resp_domain == HOME_HANDLE_DOMAIN { Some(pinned_certifier) } else { None },
        data.get("serverCertificate"),
    ) {
        HandleCertificateVerdict::Verified(c) => c,
        HandleCertificateVerdict::Refused(reason) => {
            return Err(CloudClaimFailure {
                status: 502,
                code: None,
                reason: None,
                message: format!("Handle @{resp_handle}@{resp_domain} has no valid certificate ({reason})"),
            });
        }
    };
    let display = data
        .get("display")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| format_fully_qualified_handle(&resp_handle, &resp_domain));
    let wallet_cert = data.get("walletCertificate").filter(|v| !v.is_null()).cloned();
    let ipt = parse_claimed_handle_ipt(&data, &resp_handle, &resp_ik);
    Ok((display, cert, wallet_cert, ipt))
}

/// Claim a BRC-169 handle on BRC-CLOUD, verify its certificate, and persist it locally.
pub fn claim_cloud_handle(
    services: &AppServices,
    summary: &crate::state::SessionSummary,
    deriver: &KeyDeriver,
    body: &Value,
) -> BridgeReply {
    let base = resolve_handles_base_url(services);
    let reply = claim_cloud_handle_with_base(services, summary, deriver, body, &base, HOME_HANDLE_CERTIFIER_PUB);
    let is_legacy_migration = body
        .get("legacyProof")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    if reply.status == 200 && is_legacy_migration && !services.is_network_disabled() {
        if let Some(claimed) = read_claimed_cloud_handle(services, summary) {
            let scope = crate::legacy_import::AccountScope::from_summary(summary);
            let _ = crate::legacy_import::sync_legacy_handcash_profile_via_bsvalias(
                services,
                &scope,
                Some(summary.generation),
                &claimed.handle,
                crate::legacy_import::HANDCASH_BSVALIAS_ORIGIN,
            );
        }
    }
    reply
}

pub fn claim_cloud_handle_with_base(
    services: &AppServices,
    summary: &crate::state::SessionSummary,
    deriver: &KeyDeriver,
    body: &Value,
    base_url: &str,
    pinned_certifier: &str,
) -> BridgeReply {
    let raw_handle = body.get("handle").and_then(Value::as_str).unwrap_or_default();
    let handle = match normalize_cloud_handle(raw_handle) {
        Ok(h) => h,
        Err(e) => return err_reply(400, "malformed-handle", &e),
    };
    let ik = summary.identity_key.to_ascii_lowercase();
    if let Some(expected_val) = body.get("expectedIdentityKey") {
        let expected = expected_val.as_str().map(str::trim).unwrap_or_default();
        if !is_compressed_identity_key(expected) {
            return err_reply(400, "malformed-identity-key", "Invalid expectedIdentityKey");
        }
        if !expected.eq_ignore_ascii_case(&ik) {
            return err_reply(
                409,
                "IDENTITY_MISMATCH",
                "Active wallet identity key does not match expectedIdentityKey",
            );
        }
    }
    let (legacy_proof, challenge) = match normalize_claim_proof_args(body) {
        Ok(pair) => pair,
        Err(err) => return cloud_claim_failure_reply(&err),
    };
    match claim_handle_remote(
        &handle,
        &ik,
        deriver.root_key(),
        base_url,
        pinned_certifier,
        challenge.as_deref(),
        legacy_proof.as_deref(),
    ) {
        Ok((display, cert, wallet_cert, ipt)) => {
            // Never persist if the active account changed mid-claim.
            if !services.current_session_summary().is_some_and(|now| {
                now.identity_key.eq_ignore_ascii_case(&summary.identity_key)
                    && now.account_id == summary.account_id
                    && now.generation == summary.generation
            }) {
                return err_reply(409, "SESSION_CHANGED", "Active wallet account changed during handle claim");
            }
            let state = ClaimedHandleState {
                handle,
                display,
                identity_key: ik.clone(),
                claimed_at: crate::state::now_ms(),
                certificate: Some(cert),
                ipt,
            };
            persist_claimed_cloud_handle(services, summary, &state);
            if let Some(ref ipt_info) = state.ipt {
                record_claimed_handle_ipt_activity(services, summary, &state.handle, ipt_info, "handcash");
            }
            if let Some(wc) = wallet_cert.as_ref() {
                let _ = sync_held_handle_certificate(services, &ik, Some(wc), pinned_certifier, Some(deriver));
            }
            json_reply(200, json!(state))
        }
        Err(err) => cloud_claim_failure_reply(&err),
    }
}

/// Return the local claimed handle verified against live BRC-CLOUD resolve.
pub fn get_claimed_cloud_handle_verified(
    services: &AppServices,
    summary: &crate::state::SessionSummary,
) -> BridgeReply {
    let base = resolve_handles_base_url(services);
    get_claimed_cloud_handle_verified_with_base(services, summary, &base, HOME_HANDLE_CERTIFIER_PUB)
}

pub fn get_claimed_cloud_handle_verified_with_base(
    services: &AppServices,
    summary: &crate::state::SessionSummary,
    base_url: &str,
    pinned_certifier: &str,
) -> BridgeReply {
    let locals = read_claimed_cloud_handles(services, summary);
    if locals.is_empty() {
        return json_reply(200, Value::Null);
    }
    let Ok(client) = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
    else {
        let mut primary = json!(locals[0]);
        if let Some(obj) = primary.as_object_mut() {
            obj.insert("handles".into(), json!(locals));
        }
        return json_reply(200, primary);
    };
    let mut verified_handles: Vec<ClaimedHandleState> = Vec::with_capacity(locals.len());
    for local in locals {
        let url = format!(
            "{}/.well-known/metanet-handles/resolve?handle={}",
            base_url.trim_end_matches('/'),
            local.handle
        );
        let Ok(resp) = client.get(&url).header("Accept", "application/json").send() else {
            verified_handles.push(local);
            continue;
        };
        let status = resp.status().as_u16();
        if status == 404 || status == 410 {
            remove_claimed_cloud_handle(services, summary, &local.handle);
            continue;
        }
        if !resp.status().is_success() {
            verified_handles.push(local);
            continue;
        }
        let Ok(data) = resp.json::<Value>() else {
            verified_handles.push(local);
            continue;
        };
        let Some(resp_handle) = data.get("handle").and_then(Value::as_str).map(|s| s.to_ascii_lowercase()) else {
            verified_handles.push(local);
            continue;
        };
        let Some(resp_domain) = data.get("domain").and_then(Value::as_str).map(|s| s.to_ascii_lowercase()) else {
            verified_handles.push(local);
            continue;
        };
        let Some(resp_ik) = data.get("identityKey").and_then(Value::as_str).map(|s| s.to_ascii_lowercase()) else {
            verified_handles.push(local);
            continue;
        };
        if resp_handle != local.handle {
            verified_handles.push(local);
            continue;
        }
        let cert = match verify_handle_certificate_with_server_cert(
            data.get("certificate").unwrap_or(&Value::Null),
            &resp_handle,
            &resp_domain,
            &resp_ik,
            if resp_domain == HOME_HANDLE_DOMAIN { Some(pinned_certifier) } else { None },
            data.get("serverCertificate"),
        ) {
            HandleCertificateVerdict::Verified(c) => c,
            HandleCertificateVerdict::Refused(_) => {
                verified_handles.push(local);
                continue;
            }
        };
        if resp_ik != local.identity_key.to_ascii_lowercase() {
            remove_claimed_cloud_handle(services, summary, &local.handle);
            continue;
        }
        let remote_ipt = parse_claimed_handle_ipt(&data, &resp_handle, &resp_ik);
        let next = ClaimedHandleState {
            handle: local.handle.clone(),
            display: format_fully_qualified_handle(&resp_handle, &resp_domain),
            identity_key: local.identity_key.clone(),
            claimed_at: local.claimed_at,
            certificate: Some(cert),
            ipt: remote_ipt.or_else(|| local.ipt.clone()),
        };
        if next != local {
            persist_claimed_cloud_handle(services, summary, &next);
        }
        if let Some(ref ipt_info) = next.ipt {
            record_claimed_handle_ipt_activity(services, summary, &next.handle, ipt_info, "handcash");
        }
        if let Some(wc) = data.get("walletCertificate").filter(|v| !v.is_null()) {
            let active_deriver = services
                .session
                .lock()
                .ok()
                .and_then(|g| g.as_ref().map(|s| s.deriver.clone()));
            let _ = sync_held_handle_certificate_with_server_cert(
                services,
                &local.identity_key,
                Some(wc),
                pinned_certifier,
                data.get("serverCertificate"),
                active_deriver.as_ref(),
            );
        }
        verified_handles.push(next);
    }
    if verified_handles.is_empty() {
        return json_reply(200, Value::Null);
    }
    let mut primary = json!(verified_handles[0]);
    if let Some(obj) = primary.as_object_mut() {
        obj.insert("handles".into(), json!(verified_handles));
    }
    json_reply(200, primary)
}

/// Upgrade an existing certificate-only claimed handle to a supply-1 IPT NFT
/// via BRC-CLOUD `POST /v1/handles/upgrade-iptnft`. Keeps the BRC-52 certificate
/// intact, strips raw EF blobs, and fails closed if the response does not match
/// the active account or fails certificate verification.
pub fn upgrade_claimed_handle_iptnft(
    services: &AppServices,
    summary: &crate::state::SessionSummary,
    deriver: &KeyDeriver,
) -> BridgeReply {
    let base = resolve_handles_base_url(services);
    upgrade_claimed_handle_iptnft_with_base(
        services,
        summary,
        deriver,
        &base,
        HOME_HANDLE_CERTIFIER_PUB,
    )
}

pub fn upgrade_claimed_handle_iptnft_with_base(
    services: &AppServices,
    summary: &crate::state::SessionSummary,
    deriver: &KeyDeriver,
    base_url: &str,
    pinned_certifier: &str,
) -> BridgeReply {
    let Some(local) = read_claimed_cloud_handle(services, summary) else {
        return err_reply(404, "handle-not-claimed", "No claimed handle found for this account");
    };
    let ik = summary.identity_key.to_ascii_lowercase();
    if local.identity_key.to_ascii_lowercase() != ik {
        return err_reply(
            409,
            "IDENTITY_MISMATCH",
            "Active wallet identity key does not match the claimed handle",
        );
    }
    if !handcash_shell::bridge_protocol::is_allowed_https_or_loopback_url(base_url) {
        return err_reply(
            400,
            "invalid-handle-host",
            "Handle directory URL must be https:// or loopback http://",
        );
    }
    let url = format!(
        "{}/v1/handles/upgrade-iptnft",
        base_url.trim_end_matches('/')
    );
    let body_str = json!({ "handle": local.handle }).to_string();
    let signed_headers = match crate::native_services::signed_identity_request_headers(
        deriver.root_key(),
        "handle-claim",
        "POST",
        &url,
        "application/json",
        body_str.as_bytes(),
        crate::state::now_ms(),
        "",
        "",
        "",
    ) {
        Ok(h) => h,
        Err(e) => {
            return err_reply(
                500,
                "sign-failed",
                &format!("Could not sign handle IPT upgrade request: {e}"),
            );
        }
    };
    let client = match reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
    {
        Ok(c) => c,
        Err(e) => return err_reply(502, "http-client", &format!("HTTP client init failed: {e}")),
    };
    let mut req = client
        .post(&url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json");
    for (k, v) in signed_headers {
        req = req.header(k, v);
    }
    let resp = match req.body(body_str).send() {
        Ok(r) => r,
        Err(e) => {
            return err_reply(
                502,
                "upgrade-failed",
                &format!("Handle IPT upgrade failed: {e}"),
            );
        }
    };
    let status = resp.status().as_u16();
    let raw = resp.text().unwrap_or_default();
    if status < 200 || status >= 300 {
        let failure = parse_brc_cloud_error(status, &raw);
        return cloud_claim_failure_reply(&failure);
    }
    let Ok(data) = serde_json::from_str::<Value>(&raw) else {
        return err_reply(502, "invalid-response", "Invalid handle IPT upgrade response");
    };
    let resp_handle = data
        .get("handle")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let resp_domain = data
        .get("domain")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_else(|| HOME_HANDLE_DOMAIN.to_string());
    let resp_ik = data
        .get("identityKey")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if resp_handle != local.handle || resp_ik != ik {
        return err_reply(
            502,
            "handle-mismatch",
            "Handle IPT upgrade answered for a different handle or identity key",
        );
    }
    let cert = match verify_handle_certificate_with_server_cert(
        data.get("certificate").unwrap_or(&Value::Null),
        &resp_handle,
        &resp_domain,
        &resp_ik,
        if resp_domain == HOME_HANDLE_DOMAIN {
            Some(pinned_certifier)
        } else {
            None
        },
        data.get("serverCertificate"),
    ) {
        HandleCertificateVerdict::Verified(c) => c,
        HandleCertificateVerdict::Refused(reason) => {
            return err_reply(
                502,
                "invalid-certificate",
                &format!("Handle @{resp_handle}@{resp_domain} failed BRC-169 verification ({reason})"),
            );
        }
    };
    let Some(ipt) = parse_claimed_handle_ipt(&data, &resp_handle, &resp_ik) else {
        return err_reply(
            502,
            "invalid-iptnft",
            "Handle IPT upgrade response had no valid matching iptnft binding",
        );
    };
    if !services.current_session_summary().is_some_and(|now| {
        now.identity_key.eq_ignore_ascii_case(&summary.identity_key)
            && now.account_id == summary.account_id
            && now.generation == summary.generation
    }) {
        return err_reply(
            409,
            "SESSION_CHANGED",
            "Active wallet account changed during handle IPT upgrade",
        );
    }
    let next = ClaimedHandleState {
        handle: local.handle.clone(),
        display: data
            .get("display")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| format_fully_qualified_handle(&resp_handle, &resp_domain)),
        identity_key: local.identity_key.clone(),
        claimed_at: local.claimed_at,
        certificate: Some(cert),
        ipt: Some(ipt),
    };
    persist_claimed_cloud_handle(services, summary, &next);
    if let Some(ref ipt_info) = next.ipt {
        record_claimed_handle_ipt_activity(services, summary, &next.handle, ipt_info, "handcash");
    }
    if let Some(wc) = data.get("walletCertificate").filter(|v| !v.is_null()) {
        let _ = sync_held_handle_certificate_with_server_cert(
            services,
            &local.identity_key,
            Some(wc),
            pinned_certifier,
            data.get("serverCertificate"),
            Some(deriver),
        );
    }
    json_reply(200, json!(next))
}

// ---------------------------------------------------------------------------
// issueHandle — single-use, TTL-bounded, revocable grant & certificate issuance
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandleIssueScope {
    pub handle: String,
    pub identity_key: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandleIssueGrant {
    pub id: u64,
    pub origin: String,
    pub handle: String,
    pub identity_key: String,
    pub granted_at: i64,
    pub expires_at: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HandleIssueGrantState {
    Live,
    Used,
    Revoked,
}

#[derive(Clone, Debug)]
struct HandleIssueGrantRecord {
    grant: HandleIssueGrant,
    state: HandleIssueGrantState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandleIssueError {
    pub code: &'static str,
    pub status: u16,
    pub message: String,
    pub reason: Option<String>,
}

impl HandleIssueError {
    fn invalid(msg: &str) -> Self {
        Self { code: "HANDLE_ISSUE_INVALID", status: 400, message: msg.into(), reason: None }
    }
    fn wrong_key(msg: &str, reason: Option<String>) -> Self {
        Self { code: "HANDLE_ISSUE_WRONG_KEY", status: 403, message: msg.into(), reason }
    }
    fn refused(msg: &str) -> Self {
        Self { code: "HANDLE_ISSUE_REFUSED", status: 403, message: msg.into(), reason: None }
    }
    fn expired() -> Self {
        Self {
            code: "HANDLE_ISSUE_GRANT_EXPIRED",
            status: 403,
            message: "The approval expired before the handle was issued. Ask again.".into(),
            reason: None,
        }
    }
    fn used() -> Self {
        Self {
            code: "HANDLE_ISSUE_GRANT_USED",
            status: 409,
            message: "This approval was already used. Ask again to issue another handle.".into(),
            reason: None,
        }
    }
    fn revoked() -> Self {
        Self {
            code: "HANDLE_ISSUE_GRANT_REVOKED",
            status: 403,
            message: "You revoked this approval before the handle was issued.".into(),
            reason: None,
        }
    }
    fn to_reply(&self) -> BridgeReply {
        let mut obj = serde_json::Map::new();
        obj.insert("status".into(), json!("error"));
        obj.insert("code".into(), json!(self.code));
        obj.insert("description".into(), json!(self.message));
        if let Some(ref r) = self.reason {
            obj.insert("reason".into(), json!(r));
        }
        json_reply(self.status, Value::Object(obj))
    }
}

static HANDLE_ISSUE_GRANTS: OnceLock<Mutex<HashMap<u64, HandleIssueGrantRecord>>> = OnceLock::new();
static NEXT_HANDLE_ISSUE_GRANT_ID: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

fn handle_issue_grants() -> &'static Mutex<HashMap<u64, HandleIssueGrantRecord>> {
    HANDLE_ISSUE_GRANTS.get_or_init(Default::default)
}

pub fn parse_handle_issue_scope(body: &Value) -> Result<HandleIssueScope, HandleIssueError> {
    let raw_handle = body.get("handle").and_then(Value::as_str).unwrap_or_default();
    let handle = normalize_cloud_handle(raw_handle)
        .map_err(|_| HandleIssueError::invalid("Name a valid handle to issue."))?;
    let identity_key = body
        .get("identityKey")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if !is_compressed_pubkey_hex(&identity_key) {
        return Err(HandleIssueError::invalid(
            "Name the identity key that should own the handle, as a compressed public key.",
        ));
    }
    Ok(HandleIssueScope { handle, identity_key })
}

pub fn grant_handle_issue(origin: &str, scope: &HandleIssueScope, now_ms: i64) -> HandleIssueGrant {
    let mut map = handle_issue_grants().lock().unwrap_or_else(|e| e.into_inner());
    map.retain(|_, rec| rec.state == HandleIssueGrantState::Live && rec.grant.expires_at > now_ms);
    let id = NEXT_HANDLE_ISSUE_GRANT_ID.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let grant = HandleIssueGrant {
        id,
        origin: origin.to_string(),
        handle: scope.handle.clone(),
        identity_key: scope.identity_key.clone(),
        granted_at: now_ms,
        expires_at: now_ms.saturating_add(HANDLE_ISSUE_GRANT_TTL_MS),
    };
    map.insert(
        id,
        HandleIssueGrantRecord {
            grant: grant.clone(),
            state: HandleIssueGrantState::Live,
        },
    );
    grant
}

pub fn take_handle_issue_grant(
    id: u64,
    origin: &str,
    scope: &HandleIssueScope,
    now_ms: i64,
) -> Result<(), HandleIssueError> {
    let mut map = handle_issue_grants().lock().unwrap_or_else(|e| e.into_inner());
    let Some(rec) = map.get_mut(&id) else {
        return Err(HandleIssueError::used());
    };
    if rec.state == HandleIssueGrantState::Used {
        return Err(HandleIssueError::used());
    }
    if rec.state == HandleIssueGrantState::Revoked {
        return Err(HandleIssueError::revoked());
    }
    if rec.grant.origin != origin
        || rec.grant.handle != scope.handle
        || rec.grant.identity_key != scope.identity_key
    {
        return Err(HandleIssueError::refused(
            "This approval was given for a different app, handle or key.",
        ));
    }
    if rec.grant.expires_at <= now_ms {
        map.remove(&id);
        return Err(HandleIssueError::expired());
    }
    rec.state = HandleIssueGrantState::Used;
    Ok(())
}

pub fn list_handle_issue_grants(now_ms: i64) -> Vec<HandleIssueGrant> {
    let map = handle_issue_grants().lock().unwrap_or_else(|e| e.into_inner());
    let mut out: Vec<HandleIssueGrant> = map
        .values()
        .filter(|r| r.state == HandleIssueGrantState::Live && r.grant.expires_at > now_ms)
        .map(|r| r.grant.clone())
        .collect();
    out.sort_by_key(|g| g.id);
    out
}

pub fn revoke_handle_issue_grant(id: u64) -> bool {
    let mut map = handle_issue_grants().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(rec) = map.get_mut(&id) {
        if rec.state == HandleIssueGrantState::Live {
            rec.state = HandleIssueGrantState::Revoked;
            return true;
        }
    }
    false
}

pub fn revoke_handle_issue_grants(origin_host: Option<&str>) {
    let mut map = handle_issue_grants().lock().unwrap_or_else(|e| e.into_inner());
    let target = origin_host.map(normalize_origin_host);
    for rec in map.values_mut() {
        if rec.state == HandleIssueGrantState::Live
            && (target.is_none() || normalize_origin_host(&rec.grant.origin) == *target.as_ref().unwrap())
        {
            rec.state = HandleIssueGrantState::Revoked;
        }
    }
}

fn map_claim_failure_for_issue(err: CloudClaimFailure) -> HandleIssueError {
    match err.code.as_deref() {
        Some("challenge-expired" | "challenge-reused") => HandleIssueError {
            code: "HANDLE_ISSUE_CHALLENGE_REJECTED",
            status: 403,
            message: format!(
                "BRC-CLOUD refused the claim challenge ({}). Ask again to get a new one.",
                err.code.as_deref().unwrap_or("")
            ),
            reason: err.code,
        },
        Some("handle-taken") => HandleIssueError {
            code: "HANDLE_ISSUE_TAKEN",
            status: 409,
            message: "Another identity key already holds this handle.".into(),
            reason: err.code,
        },
        Some("wrong-identity") => HandleIssueError::wrong_key(
            "The claim was not signed by the key it names.",
            err.code,
        ),
        _ => HandleIssueError {
            code: "HANDLE_ISSUE_FAILED",
            status: 502,
            message: format!(
                "The handle may or may not have been issued: {}. Resolve the handle before trying again.",
                err.message
            ),
            reason: err.code,
        },
    }
}

/// Issue a BRC-169 handle certificate with user consent and a single-use TTL grant.
pub fn issue_handle_certificate(
    services: &AppServices,
    origin: &str,
    summary: &crate::state::SessionSummary,
    deriver: &KeyDeriver,
    body: &Value,
) -> BridgeReply {
    let base = resolve_handles_base_url(services);
    issue_handle_certificate_with_base(
        services,
        origin,
        summary,
        deriver,
        body,
        &base,
        HOME_HANDLE_CERTIFIER_PUB,
    )
}

pub fn issue_handle_certificate_with_base(
    services: &AppServices,
    origin: &str,
    summary: &crate::state::SessionSummary,
    deriver: &KeyDeriver,
    body: &Value,
    base_url: &str,
    pinned_certifier: &str,
) -> BridgeReply {
    let scope = match parse_handle_issue_scope(body) {
        Ok(s) => s,
        Err(err) => return err.to_reply(),
    };
    if !summary.identity_key.eq_ignore_ascii_case(&scope.identity_key) {
        return HandleIssueError::wrong_key(
            "HandCash is not signing with that identity key. Switch to the account that owns it, then ask again.",
            None,
        )
        .to_reply();
    }
    // Prompt gets the scope alone — never a claim ticket or unrelated fields.
    let prompt_body = json!({
        "handle": scope.handle,
        "identityKey": scope.identity_key,
    });
    let outcome = request_consent(services, origin, "issueHandle", &prompt_body, true);
    if !outcome.approved {
        services.record_wallet_event(
            summary,
            Some(origin),
            "deny",
            &action_activity_note("issueHandle", &prompt_body),
            None,
        );
        return HandleIssueError::refused("You refused to issue this handle.").to_reply();
    }
    let grant = grant_handle_issue(origin, &scope, crate::state::now_ms());
    // Re-check active signing key right before consuming the grant.
    if !services.current_session_summary().is_some_and(|now| {
        now.identity_key.eq_ignore_ascii_case(&scope.identity_key)
            && now.account_id == summary.account_id
            && now.generation == summary.generation
    }) {
        revoke_handle_issue_grant(grant.id);
        return HandleIssueError::wrong_key(
            "HandCash is not signing with that identity key. Switch to the account that owns it, then ask again.",
            None,
        )
        .to_reply();
    }
    if let Err(err) = take_handle_issue_grant(grant.id, origin, &scope, crate::state::now_ms()) {
        return err.to_reply();
    }
    match claim_handle_remote(
        &scope.handle,
        &scope.identity_key,
        deriver.root_key(),
        base_url,
        pinned_certifier,
        None,
        None,
    ) {
        Ok((display, cert, wallet_cert, ipt)) => {
            let state = ClaimedHandleState {
                handle: scope.handle.clone(),
                display: display.clone(),
                identity_key: scope.identity_key.clone(),
                claimed_at: crate::state::now_ms(),
                certificate: Some(cert.clone()),
                ipt: ipt.clone(),
            };
            persist_claimed_cloud_handle(services, summary, &state);
            if let Some(ref ipt_info) = state.ipt {
                record_claimed_handle_ipt_activity(services, summary, &state.handle, ipt_info, origin);
            }
            if let Some(wc) = wallet_cert.as_ref() {
                sync_held_handle_certificate(services, &scope.identity_key, Some(wc), pinned_certifier, Some(deriver));
            }
            let mut body = json!({
                "handle": scope.handle,
                "domain": HOME_HANDLE_DOMAIN,
                "display": display,
                "identityKey": scope.identity_key,
                "certificate": cert,
            });
            if let Some(ref ipt_info) = ipt {
                body["iptnft"] = json!(ipt_info);
            }
            json_reply(200, body)
        }
        Err(err) => map_claim_failure_for_issue(err).to_reply(),
    }
}

// ---------------------------------------------------------------------------
// createAdminIdentityProof — HandCash operations administrator challenge proof
// ---------------------------------------------------------------------------

fn bare_host(origin: &str) -> String {
    let host = normalize_origin_host(origin);
    host.split(':').next().unwrap_or(&host).to_ascii_lowercase()
}

/// Origins allowed to request `createAdminIdentityProof` (`src/wallet/brc100Handler.ts`).
fn is_admin_proof_origin(services: &AppServices, origin: &str) -> bool {
    let bare = bare_host(origin);
    if bare == "localhost" || bare == "127.0.0.1" {
        return services.lab_enabled(LabFeature::LocalHandCashHosts);
    }
    bare == "handcash.io" || bare == HOME_HANDLE_DOMAIN
}

fn preflight_admin_identity_proof(
    services: &AppServices,
    origin: &str,
    body: &Value,
    now_ms: i64,
) -> Result<String, BridgeReply> {
    let bare = bare_host(origin);
    let is_local = bare == "localhost" || bare == "127.0.0.1";
    if !is_admin_proof_origin(services, origin) {
        let mut msg = "Operations identity proofs are restricted to HandCash.".to_string();
        if is_local {
            msg.push_str(" Enable Settings -> Labs -> Local HandCash hosts to test from localhost.");
        }
        return Err(err_reply(403, "ADMIN_PROOF_ORIGIN_DENIED", &msg));
    }
    let challenge_id = body
        .get("challengeId")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    let challenge = body
        .get("challenge")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if challenge_id.len() != 32
        || !challenge_id.bytes().all(|b| b.is_ascii_hexdigit())
        || challenge.is_empty()
        || challenge.len() > 2048
    {
        return Err(err_reply(400, "INVALID_ADMIN_CHALLENGE", "Invalid operations login challenge"));
    }
    let Ok(parsed) = serde_json::from_str::<Value>(challenge) else {
        return Err(err_reply(400, "INVALID_ADMIN_CHALLENGE", "Invalid operations login challenge"));
    };
    let domain_ok = parsed.get("domain").and_then(Value::as_str) == Some("handcash-ops-login");
    let version_ok = parsed.get("version").and_then(Value::as_i64) == Some(1);
    let origin_ok = parsed
        .get("origin")
        .and_then(Value::as_str)
        .map(bare_host)
        .is_some_and(|co| co == bare);
    let issued_at = parsed.get("issuedAt").and_then(Value::as_i64);
    let expires_at = parsed.get("expiresAt").and_then(Value::as_i64);
    let purpose_ok = parsed.get("purpose").and_then(Value::as_str) == Some(ADMIN_PROOF_PURPOSE);
    let timing_ok = match (issued_at, expires_at) {
        (Some(iss), Some(exp)) => exp > now_ms && exp >= iss && (exp - iss) <= ADMIN_PROOF_MAX_WINDOW_MS,
        _ => false,
    };
    if !domain_ok || !version_ok || !origin_ok || !timing_ok || !purpose_ok {
        return Err(err_reply(
            400,
            "INVALID_ADMIN_CHALLENGE",
            "Invalid or expired operations login challenge",
        ));
    }
    Ok(challenge.to_string())
}

/// Sign a bounded UTF-8 identity challenge with the active wallet's identity key (compact 64-byte hex).
pub fn sign_identity_text(root: &SecretKeyBytes, text: &str) -> Result<(String, String), String> {
    let value = text.trim();
    if value.is_empty() || value.len() > 2048 {
        return Err("Invalid identity challenge".into());
    }
    let ik = root
        .public_key_hex()
        .map_err(|e| e.to_string())?
        .to_ascii_lowercase();
    let sig = sign_ecdsa_compact(root, value.as_bytes()).map_err(|e| e.to_string())?;
    Ok((ik, encode_hex(&sig)))
}

/// Sign a validated HandCash operations login challenge (`createAdminIdentityProof`).
pub fn create_admin_identity_proof(
    services: &AppServices,
    origin: &str,
    deriver: &KeyDeriver,
    body: &Value,
) -> BridgeReply {
    let challenge = match preflight_admin_identity_proof(services, origin, body, crate::state::now_ms()) {
        Ok(c) => c,
        Err(reply) => return reply,
    };
    match sign_identity_text(deriver.root_key(), &challenge) {
        Ok((identity_key, signature)) => json_reply(
            200,
            json!({
                "identityKey": identity_key,
                "signature": signature,
            }),
        ),
        Err(e) => err_reply(400, "SIGN_ERROR", &e),
    }
}

const ADMIN_REQUEST_SCOPE: &str = "admin";
const ADMIN_REQUEST_DEFAULT_ORIGIN: &str = "https://brc-cloud.bcryderman.workers.dev";
const ADMIN_REQUEST_MAX_BODY_BYTES: usize = 1_048_576;
const ADMIN_REQUEST_MAX_HEADER_LEN: usize = 256;

struct ValidatedAdminRequest {
    method: String,
    target_url: String,
    path_q: String,
    content_type: String,
    if_match: String,
    body_bytes: Vec<u8>,
    timestamp_ms: i64,
}

fn is_allowed_admin_request_host(host: &str) -> bool {
    matches!(
        host,
        "brc-cloud.bcryderman.workers.dev"
            | "brc-cloud.handcash.io"
            | "handcash.io"
            | "www.handcash.io"
    ) || host == HOME_HANDLE_DOMAIN
}

fn is_valid_admin_request_path(path_q: &str) -> bool {
    if path_q.is_empty() || path_q.len() > 2048 {
        return false;
    }
    if path_q.bytes().any(|b| b == b'\r' || b == b'\n' || b == b'\0') {
        return false;
    }
    let path_only = path_q.split('?').next().unwrap_or(path_q);
    if !(path_only == "/v1/admin" || path_only.starts_with("/v1/admin/")) {
        return false;
    }
    if path_only.bytes().any(|b| b.is_ascii_whitespace() || b == b'\\') {
        return false;
    }
    let lower_path = path_only.to_ascii_lowercase();
    !path_only.contains("..") && !lower_path.contains("%2e%2e")
}

fn validate_bound_header_value(raw: Option<&Value>, name: &str) -> Result<String, BridgeReply> {
    let val = match raw {
        None | Some(Value::Null) => return Ok(String::new()),
        Some(Value::String(s)) => s.trim(),
        Some(_) => {
            return Err(err_reply(
                400,
                "INVALID_PARAM",
                &format!("{name} must be a string"),
            ));
        }
    };
    if val.len() > ADMIN_REQUEST_MAX_HEADER_LEN
        || val.bytes().any(|b| b == b'\r' || b == b'\n' || b == b'\0')
    {
        return Err(err_reply(
            400,
            "INVALID_PARAM",
            &format!("Invalid {name} header value"),
        ));
    }
    Ok(val.to_string())
}

fn preflight_admin_request_signature(
    services: &AppServices,
    origin: &str,
    body: &Value,
    now_ms: i64,
) -> Result<ValidatedAdminRequest, BridgeReply> {
    let bare = bare_host(origin);
    let is_local = bare == "localhost" || bare == "127.0.0.1";
    if !is_admin_proof_origin(services, origin) {
        let mut msg = "Admin request signing is restricted to HandCash.".to_string();
        if is_local {
            msg.push_str(" Enable Settings -> Labs -> Local HandCash hosts to test from localhost.");
        }
        return Err(err_reply(403, "ADMIN_REQUEST_ORIGIN_DENIED", &msg));
    }
    let scope = match body.get("scope") {
        None | Some(Value::Null) => ADMIN_REQUEST_SCOPE,
        Some(Value::String(s)) => s.trim(),
        Some(_) => {
            return Err(err_reply(
                400,
                "INVALID_REQUEST_SCOPE",
                "Admin request signing only allows scope 'admin'",
            ));
        }
    };
    if scope != ADMIN_REQUEST_SCOPE {
        return Err(err_reply(
            400,
            "INVALID_REQUEST_SCOPE",
            "Admin request signing only allows scope 'admin'",
        ));
    }
    let method = body
        .get("method")
        .and_then(Value::as_str)
        .map(|m| m.trim().to_ascii_uppercase())
        .unwrap_or_default();
    if !matches!(
        method.as_str(),
        "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE"
    ) {
        return Err(err_reply(
            400,
            "INVALID_PARAM",
            "method must be GET, HEAD, POST, PUT, PATCH, or DELETE",
        ));
    }
    let target_url = if let Some(raw_url) = body.get("url").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        let parsed = reqwest::Url::parse(raw_url).map_err(|_| {
            err_reply(400, "INVALID_ADMIN_REQUEST_URL", "Invalid admin request URL")
        })?;
        if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(err_reply(
                400,
                "INVALID_ADMIN_REQUEST_URL",
                "Admin request URL must use https:// without credentials",
            ));
        }
        let host = parsed
            .host_str()
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        if !is_allowed_admin_request_host(&host) {
            return Err(err_reply(
                400,
                "INVALID_ADMIN_REQUEST_URL",
                "Admin request URL host is not an allowed HandCash admin host",
            ));
        }
        raw_url.to_string()
    } else if let Some(raw_path) = body.get("path").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        if !raw_path.starts_with('/') {
            return Err(err_reply(
                400,
                "INVALID_ADMIN_REQUEST_PATH",
                "Admin request path must start with /v1/admin/",
            ));
        }
        format!("{ADMIN_REQUEST_DEFAULT_ORIGIN}{raw_path}")
    } else {
        return Err(err_reply(
            400,
            "INVALID_ADMIN_REQUEST_URL",
            "url or path is required",
        ));
    };
    let path_q = crate::native_services::url_path_and_query(&target_url).into_owned();
    if !is_valid_admin_request_path(&path_q) {
        return Err(err_reply(
            400,
            "INVALID_ADMIN_REQUEST_PATH",
            "Admin request path must stay within /v1/admin/",
        ));
    }
    let content_type = validate_bound_header_value(body.get("contentType"), "contentType")?;
    let if_match = validate_bound_header_value(body.get("ifMatch"), "ifMatch")?;
    let body_bytes = match body.get("body") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::String(s)) => s.as_bytes().to_vec(),
        Some(_) => {
            return Err(err_reply(
                400,
                "INVALID_PARAM",
                "body must be a UTF-8 string",
            ));
        }
    };
    if body_bytes.len() > ADMIN_REQUEST_MAX_BODY_BYTES {
        return Err(err_reply(
            400,
            "BODY_TOO_LARGE",
            "Admin request body exceeds 1 MiB limit",
        ));
    }
    let timestamp_ms = match body.get("timestamp") {
        None | Some(Value::Null) => now_ms,
        Some(Value::Number(n)) => n.as_i64().ok_or_else(|| {
            err_reply(400, "INVALID_TIMESTAMP", "timestamp must be an integer millisecond epoch")
        })?,
        Some(_) => {
            return Err(err_reply(
                400,
                "INVALID_TIMESTAMP",
                "timestamp must be an integer millisecond epoch",
            ));
        }
    };
    if timestamp_ms <= 0 || (now_ms - timestamp_ms).abs() > ADMIN_PROOF_MAX_WINDOW_MS {
        return Err(err_reply(
            400,
            "INVALID_TIMESTAMP",
            "timestamp is outside the allowed 5-minute window",
        ));
    }
    Ok(ValidatedAdminRequest {
        method,
        target_url,
        path_q,
        content_type,
        if_match,
        body_bytes,
        timestamp_ms,
    })
}

/// Sign a scoped `HandCash-request-v1` HTTP request (`scope: 'admin'`) for
/// BRC-CLOUD `/v1/admin/*` endpoints (`createAdminRequestSignature`).
pub fn create_admin_request_signature(
    services: &AppServices,
    origin: &str,
    deriver: &KeyDeriver,
    body: &Value,
) -> BridgeReply {
    let req = match preflight_admin_request_signature(services, origin, body, crate::state::now_ms()) {
        Ok(r) => r,
        Err(reply) => return reply,
    };
    let signed = match crate::native_services::signed_identity_request_headers_with_if_match(
        deriver.root_key(),
        ADMIN_REQUEST_SCOPE,
        &req.method,
        &req.target_url,
        &req.content_type,
        &req.body_bytes,
        req.timestamp_ms,
        "",
        "",
        "",
        &req.if_match,
    ) {
        Ok(h) => h,
        Err(e) => return err_reply(400, "SIGN_ERROR", &e),
    };
    let mut identity_key = String::new();
    let mut nonce = String::new();
    let mut signature = String::new();
    let mut headers_obj = serde_json::Map::new();
    for (k, v) in signed {
        match k {
            "X-HandCash-Identity" => identity_key = v.clone(),
            "X-HandCash-Nonce" => nonce = v.clone(),
            "X-HandCash-Request-Signature" => signature = v.clone(),
            _ => {}
        }
        headers_obj.insert(k.to_string(), Value::String(v));
    }
    json_reply(
        200,
        json!({
            "identityKey": identity_key,
            "timestamp": req.timestamp_ms,
            "nonce": nonce,
            "signature": signature,
            "scope": ADMIN_REQUEST_SCOPE,
            "method": req.method,
            "path": req.path_q,
            "headers": Value::Object(headers_obj),
        }),
    )
}

#[cfg(test)]
pub(crate) fn lock_pending_permissions_for_test() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod brc100_extended_tests {
    use super::*;
    // These are dispatch/engine tests, not HTTP authorization tests.
    use super::dispatch_brc100_request as handle_brc100_request;

    #[test]
    fn caller_origin_and_sensitive_methods_fail_closed() {
        let mut headers = HashMap::new();
        assert_eq!(request_origin(&headers), None);
        headers.insert("originator".into(), "https://claimed.example".into());
        headers.insert("Origin".into(), "https://caller.example:444".into());
        assert_eq!(request_origin(&headers).as_deref(), Some("https://caller.example:444"));
        // Public plaintext http:// is refused (1:1 with bridgeOrigin.ts).
        headers.insert("Origin".into(), "http://evil.example".into());
        assert_eq!(request_origin(&headers), None);
        // Loopback http:// is allowed for local development.
        headers.insert("Origin".into(), "http://localhost:5173".into());
        assert_eq!(request_origin(&headers).as_deref(), Some("http://localhost:5173"));
        headers.insert("Origin".into(), "null".into());
        assert_eq!(request_origin(&headers), None);
        // Non-loopback LAN plaintext http:// is refused by default (P0-8).
        headers.insert("Origin".into(), "http://192.168.1.5".into());
        assert_eq!(request_origin(&headers), None);
        headers.insert("Origin".into(), "http://printer.local".into());
        assert_eq!(request_origin(&headers), None);
        // Bare Originator host (from @bsv/sdk) is namespaced separately when no Origin header is present.
        let bare = HashMap::from([("originator".into(), "market.handcash.io".into())]);
        assert_eq!(request_origin(&bare).as_deref(), Some("originator:https://market.handcash.io"));
        for method in ["createSignature", "encrypt", "decrypt", "createHmac", "listOutputs",
            "getBalance", "listActions", "listCertificates", "discoverByIdentityKey", "discoverByAttributes",
            "createAction", "signAction", "internalizeAction", "newSensitiveMethod"] {
            assert!(sensitive_method(method), "{method}");
        }
        assert!(!sensitive_method("verifySignature"));
    }

    #[test]
    fn ipt_beacon_spends_are_holding_guarded_and_consented() {
        for method in [
            "issueCountersignedAsset",
            "transferCountersignedAsset",
            "retireCountersignedAsset",
            "renewCountersignedBeacon",
            "releaseCountersignedBeacon",
            "claimReleasedIptAsset",
        ] {
            assert!(is_holding_guarded_method(method), "{method} must be holding-guarded");
            assert!(sensitive_method(method), "{method} must require consent");
        }
    }

    #[test]
    fn brc100_prompt_raises_and_focuses_window() {
        let _perm_lock = lock_pending_permissions_for_test();
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-brc100-focus-{nanos}"));
        let svc = Arc::new(AppServices::open_in(dir.clone(), false).unwrap());
        svc.create_vault("focususer", "password1234", "main").unwrap();

        let focus_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let dominant_states = Arc::new(std::sync::Mutex::new(Vec::<bool>::new()));
        let focus_calls_hook = Arc::clone(&focus_calls);
        let dominant_states_hook = Arc::clone(&dominant_states);
        crate::platform::set_focus_window_hook(Some(Arc::new(move || {
            focus_calls_hook.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        })));
        crate::platform::set_window_dominant_hook(Some(Arc::new(move |dominant| {
            dominant_states_hook.lock().unwrap().push(dominant);
        })));
        struct HookGuard;
        impl Drop for HookGuard {
            fn drop(&mut self) {
                crate::platform::set_prompt_window_dominant(false);
                crate::platform::set_focus_window_hook(None);
                crate::platform::set_window_dominant_hook(None);
            }
        }
        let _hook_guard = HookGuard;

        let s = Arc::clone(&svc);
        let worker = std::thread::spawn(move || {
            request_consent(&s, "https://focus.example", "encrypt", &json!({}), true)
        });
        let view = loop {
            if let Some(PendingPermissionModal::Action(view)) = current_pending_permission() {
                break view;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while focus_calls.load(std::sync::atomic::Ordering::SeqCst) == 0
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            focus_calls.load(std::sync::atomic::Ordering::SeqCst) >= 1,
            "incoming BRC-100 consent prompt must call focus_app_window"
        );
        assert_eq!(
            dominant_states.lock().unwrap().first().copied(),
            Some(true),
            "incoming BRC-100 consent prompt must make HandCash the dominant window"
        );
        assert!(resolve_pending_permission(view.id, false));
        assert!(!worker.join().unwrap().approved);
        assert_eq!(
            dominant_states.lock().unwrap().last().copied(),
            Some(false),
            "resolving the last consent prompt must release window dominance"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn locked_brc100_request_pops_up_dominant_window_for_unlock() {
        let _perm_lock = lock_pending_permissions_for_test();
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-brc100-locked-focus-{nanos}"));
        let svc = Arc::new(AppServices::open_in(dir.clone(), false).unwrap());
        svc.create_vault("lockedfocus", "password1234", "main").unwrap();
        svc.lock();

        let focus_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let dominant_states = Arc::new(std::sync::Mutex::new(Vec::<bool>::new()));
        let fc = Arc::clone(&focus_calls);
        let ds = Arc::clone(&dominant_states);
        crate::platform::release_unlock_window_dominance();
        crate::platform::set_focus_window_hook(Some(Arc::new(move || {
            fc.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        })));
        crate::platform::set_window_dominant_hook(Some(Arc::new(move |dominant| {
            ds.lock().unwrap().push(dominant);
        })));
        struct HookGuard;
        impl Drop for HookGuard {
            fn drop(&mut self) {
                crate::platform::release_unlock_window_dominance();
                crate::platform::set_focus_window_hook(None);
                crate::platform::set_window_dominant_hook(None);
            }
        }
        let _hook_guard = HookGuard;

        let mut headers = HashMap::new();
        headers.insert("origin".into(), "https://dapp.example".into());
        let reply = super::handle_brc100_request(&svc, "POST", "/waitForAuthentication", &headers, "{}");
        assert_eq!(reply.status, 401);
        assert_eq!(focus_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(*dominant_states.lock().unwrap(), vec![true]);

        svc.unlock_with_password("password1234").unwrap();
        // Next unlocked bridge request or UI unlock releases unlock dominance.
        let _ = super::handle_brc100_request(&svc, "POST", "/isAuthenticated", &headers, "{}");
        assert_eq!(dominant_states.lock().unwrap().last().copied(), Some(false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn queued_and_coalesced_prompts_do_not_spam_focus_or_permission_updates() {
        let _perm_lock = lock_pending_permissions_for_test();
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-brc100-dedup-{nanos}"));
        let svc = Arc::new(AppServices::open_in(dir.clone(), false).unwrap());
        svc.create_vault("dedupuser", "password1234", "main").unwrap();

        let focus_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let focus_calls_hook = Arc::clone(&focus_calls);
        crate::platform::set_focus_window_hook(Some(Arc::new(move || {
            focus_calls_hook.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        })));
        struct HookGuard;
        impl Drop for HookGuard {
            fn drop(&mut self) {
                crate::platform::set_focus_window_hook(None);
            }
        }
        let _hook_guard = HookGuard;

        let s1 = Arc::clone(&svc);
        let w1 = std::thread::spawn(move || {
            request_consent(&s1, "https://burst.example", "waitForAuthentication", &json!({}), false)
        });
        let view1 = loop {
            if let Some(PendingPermissionModal::Connect(v)) = current_pending_permission() {
                break v;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while focus_calls.load(std::sync::atomic::Ordering::SeqCst) == 0
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(focus_calls.load(std::sync::atomic::Ordering::SeqCst), 1);

        let mut perm_rx = subscribe_permissions();
        let rev_before = *perm_rx.borrow_and_update();

        // Coalesced same-origin connect + queued different-origin action must not re-focus or dirty UI.
        let s2 = Arc::clone(&svc);
        let w2 = std::thread::spawn(move || {
            request_consent(&s2, "https://burst.example", "waitForAuthentication", &json!({}), false)
        });
        let s3 = Arc::clone(&svc);
        let w3 = std::thread::spawn(move || {
            request_consent(&s3, "https://queued.example", "encrypt", &json!({}), true)
        });
        let q_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while pending_permission_diagnostics().queued.is_empty()
            && std::time::Instant::now() < q_deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        std::thread::sleep(std::time::Duration::from_millis(30));
        assert_eq!(
            focus_calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "coalesced/queued BRC-100 prompts must not re-focus window"
        );
        assert_eq!(
            *perm_rx.borrow(),
            rev_before,
            "coalesced/queued BRC-100 prompts must not bump permission watch revision"
        );

        assert!(resolve_pending_permission(view1.id, false));
        assert!(!w1.join().unwrap().approved);
        assert!(!w2.join().unwrap().approved);

        let v3_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let view3 = loop {
            if let Some(PendingPermissionModal::Action(v)) = current_pending_permission() {
                break v;
            }
            assert!(std::time::Instant::now() < v3_deadline, "queued action prompt not published");
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert!(*perm_rx.borrow() > rev_before);
        assert!(resolve_pending_permission(view3.id, false));
        assert!(!w3.join().unwrap().approved);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn consent_requires_matching_id_queues_concurrent_requests_and_persists_connect() {
        let _perm_lock = lock_pending_permissions_for_test();
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-brc100-queue-{nanos}"));
        let svc = Arc::new(AppServices::open_in(dir.clone(), false).unwrap());
        svc.create_vault("queueuser", "password1234", "main").unwrap();

        let s1 = Arc::clone(&svc);
        let req1 = std::thread::spawn(move || request_consent(&s1, "https://test.example", "encrypt", &json!({}), true));
        let v1_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let view1 = loop {
            if let Some(PendingPermissionModal::Action(view)) = current_pending_permission() { break view; }
            assert!(std::time::Instant::now() < v1_deadline, "first action prompt not published");
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert_eq!(view1.title, "Encrypt data");
        assert!(!view1.signing_required);
        assert!(!resolve_pending_permission(view1.id + 1, true));

        // Second concurrent action queues behind the first instead of failing immediately.
        let s2 = Arc::clone(&svc);
        let req2 = std::thread::spawn(move || request_consent(&s2, "https://other.example", "decrypt", &json!({}), true));
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(resolve_pending_permission(view1.id, false));
        assert!(!req1.join().unwrap().approved);
        assert!(!resolve_pending_permission(view1.id, true));

        let v2_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let view2 = loop {
            if let Some(PendingPermissionModal::Action(view)) = current_pending_permission() {
                if view.id != view1.id { break view; }
            }
            assert!(std::time::Instant::now() < v2_deadline, "second action prompt not published");
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert_eq!(view2.title, "Decrypt data");
        assert!(resolve_pending_permission(view2.id, true));
        assert!(req2.join().unwrap().approved);

        // Public health endpoint works without auth/origin.
        let health = super::handle_brc100_request(&svc, "GET", "/health", &HashMap::new(), "");
        assert_eq!(health.status, 200);
        assert!(health.body.contains("\"ok\":true"));

        // Connect persists to connected apps and revoke immediately clears access.
        let headers = HashMap::from([("origin".into(), "https://persist.example".into())]);
        let s3 = Arc::clone(&svc);
        let h3 = headers.clone();
        let connect_worker = std::thread::spawn(move || {
            super::handle_brc100_request(&s3, "POST", "/waitForAuthentication", &h3, "{}")
        });
        let c_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let connect_id = loop {
            if let Some(PendingPermissionModal::Connect(view)) = current_pending_permission() { break view.id; }
            assert!(std::time::Instant::now() < c_deadline, "connect prompt not published");
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        set_pending_grant_duration(connect_id, "week".into());
        assert!(resolve_pending_permission(connect_id, true));
        assert_eq!(connect_worker.join().unwrap().status, 200);
        let apps = svc.list_connected_apps();
        assert!(apps.iter().any(|a| a.origin == "https://persist.example" && a.expires_at.is_some()));
        assert_eq!(
            serde_json::from_str::<Value>(&super::handle_brc100_request(&svc, "POST", "/isAuthenticated", &headers, "{}").body).unwrap()["authenticated"],
            true
        );
        svc.revoke_connected_app("https://persist.example").unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&super::handle_brc100_request(&svc, "POST", "/isAuthenticated", &headers, "{}").body).unwrap()["authenticated"],
            false
        );
        let _ = std::fs::remove_dir_all(dir);
    }
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn http_requests_wait_for_connect_then_action_and_reject_late_session_consent() {
        let _perm_lock = lock_pending_permissions_for_test();
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-brc100-consent-{nanos}"));
        let svc = Arc::new(AppServices::open_in(dir.clone(), false).unwrap());
        svc.create_vault("caller", "password1234", "main").unwrap();
        let headers = HashMap::from([("origin".into(), "https://app.example".into())]);
        let invalid = super::handle_brc100_request(&svc, "POST", "/getPublicKey", &HashMap::new(), "{}");
        assert_eq!(invalid.status, 403);
        let worker_svc = Arc::clone(&svc);
        let worker = std::thread::spawn(move || super::handle_brc100_request(
            &worker_svc, "POST", "/createSignature", &headers,
            r#"{"protocolID":[1,"demo"],"keyID":"test","data":[1,2,3]}"#));
        let wait_for = |action: bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                match current_pending_permission() {
                    Some(PendingPermissionModal::Connect(view)) if !action => break view.id,
                    Some(PendingPermissionModal::Action(view)) if action => break view.id,
                    _ => {}
                }
                assert!(std::time::Instant::now() < deadline, "approval prompt not published");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        let connect = wait_for(false);
        assert!(resolve_pending_permission(connect, true));
        let action = wait_for(true);
        // Locking the wallet must immediately cancel the open prompt and refuse the request.
        svc.lock();
        assert!(!resolve_pending_permission(action, true));
        let reply = worker.join().unwrap();
        assert_eq!(reply.status, 403);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn certificates_linkage_relinquish_and_actions_work_end_to_end() {
        let _perm_lock = lock_pending_permissions_for_test();
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-brc100-ext-{nanos}"));
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (summary, _) = svc.create_vault("carol", "password1234", "main").unwrap();
        let headers = HashMap::new();

        // Acquire, list, discover, prove, and relinquish a real BRC-52 signed certificate with keyring
        let certifier_sk = SecretKeyBytes::random();
        let signed_cert = make_signed_test_brc52_cert(
            &certifier_sk,
            &summary.identity_key,
            &[("email", "carol@example.com")],
        );
        let acq = handle_brc100_request(&svc, "POST", "/acquireCertificate", &headers, &signed_cert.to_string());
        assert_eq!(acq.status, 200, "acq={}", acq.body);
        let cert: Value = serde_json::from_str(&acq.body).unwrap();
        let serial = cert["serialNumber"].as_str().unwrap().to_string();
        assert!(cert.get("_origin").is_none(), "internal _origin must not leak");

        let listed = handle_brc100_request(&svc, "POST", "/listCertificates", &headers, "{}");
        assert_eq!(listed.status, 200);
        assert_eq!(serde_json::from_str::<Value>(&listed.body).unwrap()["totalCertificates"], 1);

        let disc_ik = handle_brc100_request(&svc, "POST", "/discoverByIdentityKey", &headers, &json!({ "identityKey": summary.identity_key }).to_string());
        assert_eq!(serde_json::from_str::<Value>(&disc_ik.body).unwrap()["totalCertificates"], 1);

        let disc_attr = handle_brc100_request(&svc, "POST", "/discoverByAttributes", &headers, &json!({ "attributes": { "email": "carol@example.com" } }).to_string());
        assert_eq!(serde_json::from_str::<Value>(&disc_attr.body).unwrap()["totalCertificates"], 1);

        let proved = handle_brc100_request(&svc, "POST", "/proveCertificate", &headers, &json!({
            "certificate": { "serialNumber": serial },
            "fieldsToReveal": ["email"],
            "verifier": "anyone"
        }).to_string());
        assert_eq!(proved.status, 200, "proved={}", proved.body);

        let rel_cert = handle_brc100_request(&svc, "POST", "/relinquishCertificate", &headers, &json!({ "serialNumber": serial }).to_string());
        assert_eq!(serde_json::from_str::<Value>(&rel_cert.body).unwrap()["relinquished"], true);

        // Linkage revelations (self-linkage is refused per BRC-208)
        let link_self = handle_brc100_request(&svc, "POST", "/revealCounterpartyKeyLinkage", &headers, &json!({
            "counterparty": "self",
            "verifier": "anyone"
        }).to_string());
        assert_eq!(link_self.status, 403);

        let link_cp = handle_brc100_request(&svc, "POST", "/revealCounterpartyKeyLinkage", &headers, &json!({
            "counterparty": "anyone",
            "verifier": "anyone"
        }).to_string());
        assert_eq!(link_cp.status, 200);

        let link_sp = handle_brc100_request(&svc, "POST", "/revealSpecificKeyLinkage", &headers, &json!({
            "protocolID": [1, "demo app"],
            "keyID": "k1",
            "counterparty": "anyone",
            "verifier": "anyone"
        }).to_string());
        assert_eq!(link_sp.status, 200);

        // Relinquish output
        let rel_out = handle_brc100_request(&svc, "POST", "/relinquishOutput", &headers, &json!({ "output": "aa.0" }).to_string());
        assert_eq!(serde_json::from_str::<Value>(&rel_out.body).unwrap()["relinquished"], true);

        // createAction draft with empty outputs must fail closed (never fabricate a txid in signAction)
        let empty_draft = handle_brc100_request(&svc, "POST", "/createAction", &headers, &json!({
            "options": { "signAndProcess": false }
        }).to_string());
        assert_eq!(empty_draft.status, 400);

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn discovery_endpoints_comply_with_brc100_while_locked_and_unlocked() {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-brc100-disc-{nanos}"));
        let svc = AppServices::open_in(dir.clone(), false).unwrap();

        // Locked wallet: getVersion, getNetwork, and health work without Origin
        // and satisfy @bsv/sdk WalletResultValidation constraints.
        let ver = super::handle_brc100_request(&svc, "POST", "/getVersion", &HashMap::new(), "{}");
        assert_eq!(ver.status, 200);
        let ver_val: Value = serde_json::from_str(&ver.body).unwrap();
        let ver_str = ver_val["version"].as_str().unwrap();
        assert!((7..=30).contains(&ver_str.len()), "version length out of BRC-100 7..=30 range: {ver_str}");

        let net = super::handle_brc100_request(&svc, "POST", "/getNetwork", &HashMap::new(), "{}");
        assert_eq!(net.status, 200);
        let net_val: Value = serde_json::from_str(&net.body).unwrap();
        assert!(matches!(net_val["network"].as_str(), Some("mainnet" | "testnet")));

        let origin_headers = HashMap::from([("origin".into(), "https://app.example".into())]);
        let auth = super::handle_brc100_request(&svc, "POST", "/isAuthenticated", &origin_headers, "{}");
        assert_eq!(auth.status, 200);
        assert_eq!(serde_json::from_str::<Value>(&auth.body).unwrap()["authenticated"], false);

        let wait = super::handle_brc100_request(&svc, "POST", "/waitForAuthentication", &origin_headers, "{}");
        assert_eq!(wait.status, 401);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_action_and_sign_action_execute_via_wallet_engine_send_bsv_on_testnet() {
        let _perm_lock = lock_pending_permissions_for_test();
        use handcash_bitcoin::beef::{Beef, ATOMIC_BEEF_PREFIX};
        use handcash_bitcoin::signer::{
            address_to_locking_script, p2pkh_locking_script_from_pubkey, verify_p2pkh_input,
        };
        use handcash_bitcoin::tx::{Transaction, TxInput, TxOutput};
        use handcash_engine::send::BRC29_PROTOCOL;
        use handcash_primitives::keys::Counterparty;

        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-brc100-send-{nanos}"));
        let svc = AppServices::open_in(dir.clone(), true).unwrap();
        let (summary, _) = svc.create_vault("tester", "password1234", "test").unwrap();
        let deriver = {
            let g = svc.session.lock().unwrap();
            g.as_ref().unwrap().deriver.clone()
        };

        // Seed a BRC-29 funding parent tx + UTXO via BRC-38 import.
        let fund_pk = deriver
            .derive_public_key(BRC29_PROTOCOL, "ZnVuZA== b3V0MA==", Counterparty::SelfParty, true)
            .unwrap();
        let fund_script = p2pkh_locking_script_from_pubkey(&fund_pk);
        let parent_tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "00".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x01, 0x01],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 80_000,
                locking_script: fund_script.clone(),
            }],
            lock_time: 0,
        };
        let parent_raw = parent_tx.to_bytes().unwrap();
        let parent_txid = parent_tx.txid_hex().unwrap();
        let parent_raw_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &parent_raw);
        let brc38 = json!({
            "schema": "bsv-wallet-toolbox-storage-v1",
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }],
                "transactions": [{
                    "transactionId": 1,
                    "txid": parent_txid,
                    "status": "completed",
                    "satoshis": 80_000,
                    "description": "Testnet faucet",
                    "rawTx": parent_raw_b64,
                }],
                "outputs": [{
                    "outputId": 1,
                    "transactionId": 1,
                    "txid": parent_txid,
                    "vout": 0,
                    "satoshis": 80_000,
                    "basketId": 1,
                    "spendable": true,
                    "change": true,
                    "customInstructions": serde_json::json!({
                        "type": "brc29",
                        "derivationPrefix": "ZnVuZA==",
                        "derivationSuffix": "b3V0MA==",
                    }).to_string(),
                }],
            }
        });
        svc.engine
            .runtime_handle()
            .block_on(svc.engine.import_brc38(
                &summary.account_id,
                summary.generation,
                brc38.to_string(),
            ))
            .unwrap();
        svc.engine.record_holding_checked(crate::state::now_ms() as u64);

        let headers = HashMap::from([("origin".into(), "https://dapp.example".into())]);
        let dest_script = address_to_locking_script("1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa").unwrap();
        let dest_hex = encode_hex(&dest_script);

        // 1. Direct createAction (signAndProcess=true, noSend=true) produces real signed AtomicBEEF.
        let created = handle_brc100_request(
            &svc,
            "POST",
            "/createAction",
            &headers,
            &json!({
                "description": "Pay dApp",
                "outputs": [{ "lockingScript": dest_hex, "satoshis": 12_000 }],
                "options": { "noSend": true, "signAndProcess": true }
            })
            .to_string(),
        );
        assert_eq!(created.status, 200, "createAction failed: {}", created.body);
        let created_val: Value = serde_json::from_str(&created.body).unwrap();
        let txid1 = created_val["txid"].as_str().unwrap().to_string();
        assert_eq!(txid1.len(), 64);
        let beef1_bytes: Vec<u8> = created_val["tx"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_u64().unwrap() as u8)
            .collect();
        assert!(beef1_bytes.starts_with(&ATOMIC_BEEF_PREFIX));
        let beef1 = Beef::from_bytes(&beef1_bytes).unwrap();
        assert!(beef1.ef_bytes_for(&txid1).is_ok());
        let tx1 = beef1.find_tx(&txid1).unwrap();
        assert!(verify_p2pkh_input(tx1, 0, &fund_script, 80_000).unwrap());

        // 2. Two-step createAction (signAndProcess=false) reserves UTXOs so concurrent drafts cannot double-reserve,
        //    abortAction releases the reservation, and signAction spends the reserved BRC-29 change output.
        let draft_to_abort = handle_brc100_request(
            &svc,
            "POST",
            "/createAction",
            &headers,
            &json!({
                "description": "Draft to abort",
                "outputs": [{ "lockingScript": dest_hex, "satoshis": 5_000 }],
                "options": { "noSend": true, "signAndProcess": false }
            })
            .to_string(),
        );
        assert_eq!(draft_to_abort.status, 200, "draft_to_abort failed: {}", draft_to_abort.body);
        let abort_ref = serde_json::from_str::<Value>(&draft_to_abort.body).unwrap()["signableTransaction"]
            ["reference"]
            .as_str()
            .unwrap()
            .to_string();
        // Second concurrent draft must fail while UTXOs are reserved.
        let double_draft = handle_brc100_request(
            &svc,
            "POST",
            "/createAction",
            &headers,
            &json!({
                "description": "Concurrent draft",
                "outputs": [{ "lockingScript": dest_hex, "satoshis": 5_000 }],
                "options": { "noSend": true, "signAndProcess": false }
            })
            .to_string(),
        );
        assert_eq!(double_draft.status, 400, "concurrent draft must fail while UTXO is reserved");
        let aborted = handle_brc100_request(
            &svc,
            "POST",
            "/abortAction",
            &headers,
            &json!({ "reference": abort_ref }).to_string(),
        );
        assert_eq!(aborted.status, 200);

        let draft = handle_brc100_request(
            &svc,
            "POST",
            "/createAction",
            &headers,
            &json!({
                "description": "Two-step dApp payment",
                "outputs": [{ "lockingScript": dest_hex, "satoshis": 5_000 }],
                "options": { "noSend": true, "signAndProcess": false }
            })
            .to_string(),
        );
        assert_eq!(draft.status, 200);
        let reference = serde_json::from_str::<Value>(&draft.body).unwrap()["signableTransaction"]
            ["reference"]
            .as_str()
            .unwrap()
            .to_string();
        let signed = handle_brc100_request(
            &svc,
            "POST",
            "/signAction",
            &headers,
            &json!({ "reference": reference }).to_string(),
        );
        assert_eq!(signed.status, 200, "signAction failed: {}", signed.body);
        let signed_val: Value = serde_json::from_str(&signed.body).unwrap();
        let txid2 = signed_val["txid"].as_str().unwrap().to_string();
        assert_eq!(txid2.len(), 64);
        assert_ne!(txid2, txid1);
        // abortAction must refuse an already-signed action.
        let abort_signed = handle_brc100_request(
            &svc,
            "POST",
            "/abortAction",
            &headers,
            &json!({ "reference": reference }).to_string(),
        );
        assert_eq!(abort_signed.status, 409);

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_action_runs_brc249_holding_freshness_check_after_gap() {
        let _perm_lock = lock_pending_permissions_for_test();
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, Mutex};
        use handcash_bitcoin::signer::{
            address_to_locking_script, p2pkh_locking_script_from_pubkey,
        };
        use handcash_bitcoin::tx::{Transaction, TxInput, TxOutput};
        use handcash_engine::layers::FreshnessGap;
        use handcash_engine::send::BRC29_PROTOCOL;
        use handcash_primitives::keys::Counterparty;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-brc100-freshness-{nanos}"));
        let svc = AppServices::open_in(dir.clone(), true).unwrap();
        let (summary, _) = svc.create_vault("tester", "password1234", "test").unwrap();
        let _ = svc
            .durable
            .set(crate::state::DEVICE_ID_STORAGE_KEY, "dev-local", false);
        let (deriver, account_key) = {
            let g = svc.session.lock().unwrap();
            let active = g.as_ref().unwrap();
            (
                active.deriver.clone(),
                active.vault.master.account_private_key(0).unwrap(),
            )
        };

        // Seed a BRC-29 funding parent tx + UTXO via BRC-38 import (no manual record_holding_checked).
        let fund_pk = deriver
            .derive_public_key(BRC29_PROTOCOL, "ZnVuZA== b3V0MA==", Counterparty::SelfParty, true)
            .unwrap();
        let fund_script = p2pkh_locking_script_from_pubkey(&fund_pk);
        let parent_tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "00".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x01, 0x01],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 90_000,
                locking_script: fund_script,
            }],
            lock_time: 0,
        };
        let parent_raw = parent_tx.to_bytes().unwrap();
        let parent_txid = parent_tx.txid_hex().unwrap();
        let parent_raw_b64 =
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &parent_raw);
        let brc38 = json!({
            "schema": "bsv-wallet-toolbox-storage-v1",
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }],
                "transactions": [{
                    "transactionId": 1,
                    "txid": parent_txid,
                    "status": "completed",
                    "satoshis": 90_000,
                    "description": "Testnet faucet",
                    "rawTx": parent_raw_b64,
                }],
                "outputs": [{
                    "outputId": 1,
                    "transactionId": 1,
                    "txid": parent_txid,
                    "vout": 0,
                    "satoshis": 90_000,
                    "basketId": 1,
                    "spendable": true,
                    "change": true,
                    "customInstructions": serde_json::json!({
                        "type": "brc29",
                        "derivationPrefix": "ZnVuZA==",
                        "derivationSuffix": "b3V0MA==",
                    }).to_string(),
                }],
            }
        });
        svc.engine
            .runtime_handle()
            .block_on(svc.engine.import_brc38(
                &summary.account_id,
                summary.generation,
                brc38.to_string(),
            ))
            .unwrap();

        // Freshly created vault starts with a gap requiring a holding check.
        assert!(svc
            .engine
            .holding_needs_check_for(&summary.account_id, summary.generation));

        let local_rec = crate::native_services::sign_holder_record(
            &account_key,
            "dev-local",
            "held",
            1,
            crate::state::now_ms(),
        )
        .unwrap();
        let other_rec = crate::native_services::sign_holder_record(
            &account_key,
            "dev-other",
            "held",
            5,
            crate::state::now_ms(),
        )
        .unwrap();
        let holder_body = Arc::new(Mutex::new(serde_json::to_string(&local_rec).unwrap()));
        let get_count = Arc::new(AtomicUsize::new(0));

        let (addr, server_handle) = svc.engine.runtime_handle().block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let body_ref = Arc::clone(&holder_body);
            let count_ref = Arc::clone(&get_count);
            let handle = tokio::spawn(async move {
                while let Ok((mut sock, _)) = listener.accept().await {
                    let body_ref = Arc::clone(&body_ref);
                    let count_ref = Arc::clone(&count_ref);
                    tokio::spawn(async move {
                        let mut buf = vec![0u8; 4096];
                        let n = sock.read(&mut buf).await.unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let is_get_holder = req.starts_with("GET ") && req.contains("/holder.json");
                        let (status, resp_body) = if is_get_holder {
                            count_ref.fetch_add(1, Ordering::SeqCst);
                            ("200 OK", body_ref.lock().unwrap().clone())
                        } else {
                            ("404 Not Found", "{}".to_string())
                        };
                        let resp = format!(
                            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nETag: \"e1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                            resp_body.len()
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                    });
                }
            });
            (addr, handle)
        });

        svc.save_history_backup_prefs(&crate::state::HistoryBackupPrefs {
            base_url: format!("http://{addr}"),
            ..Default::default()
        });

        let headers = HashMap::from([("origin".into(), "https://dapp.example".into())]);
        let dest_script = address_to_locking_script("1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa").unwrap();
        let dest_hex = encode_hex(&dest_script);
        let req_body = json!({
            "description": "Pay dApp",
            "outputs": [{ "lockingScript": dest_hex, "satoshis": 10_000 }],
            "options": { "noSend": true, "signAndProcess": true }
        })
        .to_string();

        // 1. First spend after start gap reads holder.json once and succeeds.
        let r1 = handle_brc100_request(&svc, "POST", "/createAction", &headers, &req_body);
        assert_eq!(r1.status, 200, "first createAction failed: {}", r1.body);
        assert_eq!(get_count.load(Ordering::SeqCst), 1);
        assert!(!svc
            .engine
            .holding_needs_check_for(&summary.account_id, summary.generation));

        // 2. Second spend without a gap performs zero holder.json reads and succeeds.
        let r2 = handle_brc100_request(&svc, "POST", "/createAction", &headers, &req_body);
        assert_eq!(r2.status, 200, "second createAction failed: {}", r2.body);
        assert_eq!(get_count.load(Ordering::SeqCst), 1);

        // 3. Unreachable backup host after a gap on a locally-held account keeps local holding
        //    and marks freshness checked so spending still succeeds.
        let dead_port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        svc.save_history_backup_prefs(&crate::state::HistoryBackupPrefs {
            base_url: format!("http://127.0.0.1:{dead_port}"),
            ..Default::default()
        });
        svc.engine.record_holding_gap(FreshnessGap::Online);
        let r3 = handle_brc100_request(&svc, "POST", "/createAction", &headers, &req_body);
        assert_eq!(r3.status, 200, "unreachable-host createAction failed: {}", r3.body);
        assert_eq!(get_count.load(Ordering::SeqCst), 1);
        assert!(!svc
            .engine
            .holding_needs_check_for(&summary.account_id, summary.generation));

        // 4. After a suspension gap, if another device took the account, createAction fails closed
        //    and displaced-holder handover voids unbroadcast transactions.
        svc.save_history_backup_prefs(&crate::state::HistoryBackupPrefs {
            base_url: format!("http://{addr}"),
            ..Default::default()
        });
        *holder_body.lock().unwrap() = serde_json::to_string(&other_rec).unwrap();
        svc.engine.record_holding_gap(FreshnessGap::ServePause);
        let r4 = handle_brc100_request(&svc, "POST", "/createAction", &headers, &req_body);
        assert_eq!(r4.status, 400, "displaced createAction should fail: {}", r4.body);
        assert!(r4.body.contains("held on another device"), "unexpected body: {}", r4.body);
        assert_eq!(get_count.load(Ordering::SeqCst), 2);
        assert!(svc
            .engine
            .holding_needs_check_for(&summary.account_id, summary.generation));
        server_handle.abort();

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn brc100_conformance_linkage_privileged_and_preconsent_refusals() {
        let _perm_lock = lock_pending_permissions_for_test();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-brc100-conf-{nanos}"));
        let svc = Arc::new(AppServices::open_in(dir.clone(), false).unwrap());
        let (summary, _) = svc.create_vault("confuser", "password1234", "main").unwrap();
        let headers = HashMap::from([("originator".into(), "conformance.localhost".into())]);

        // 1. Privileged requests are refused and never answer with the everyday key.
        let priv_resp = handle_brc100_request(
            &svc,
            "POST",
            "/getPublicKey",
            &headers,
            &json!({
                "protocolID": [0, "brc conformance"],
                "keyID": "conformance-1",
                "counterparty": "anyone",
                "forSelf": true,
                "privileged": true,
                "privilegedReason": "Conformance check"
            })
            .to_string(),
        );
        assert_eq!(priv_resp.status, 403, "privileged should be refused: {}", priv_resp.body);
        assert!(priv_resp.body.contains("PRIVILEGED_UNSUPPORTED"));

        // 2. Specific key linkage decrypts with verifier's BRC-72 key to exact BRC-42 HMAC.
        let peer_sk = handcash_primitives::keys::SecretKeyBytes::from_hex(&"b0".repeat(32)).unwrap();
        let peer_pk = peer_sk.public_key_hex().unwrap();
        let verifier_sk = handcash_primitives::keys::SecretKeyBytes::from_hex(&"c1".repeat(32)).unwrap();
        let verifier_pk = verifier_sk.public_key_hex().unwrap();
        let verifier_deriver = handcash_primitives::keys::KeyDeriver::new(verifier_sk);
        let peer_deriver = handcash_primitives::keys::KeyDeriver::new(peer_sk);

        let spec_resp = handle_brc100_request(
            &svc,
            "POST",
            "/revealSpecificKeyLinkage",
            &headers,
            &json!({
                "counterparty": peer_pk,
                "verifier": verifier_pk,
                "protocolID": [0, "brc conformance"],
                "keyID": "conformance-1"
            })
            .to_string(),
        );
        assert_eq!(spec_resp.status, 200, "specific linkage failed: {}", spec_resp.body);
        let spec_json: Value = serde_json::from_str(&spec_resp.body).unwrap();
        assert_eq!(spec_json["prover"], summary.identity_key);
        assert_eq!(spec_json["proofType"], 0);
        let enc_spec: Vec<u8> = spec_json["encryptedLinkage"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_u64().unwrap() as u8)
            .collect();
        let opened_spec = verifier_deriver
            .decrypt(
                (2, "specific linkage revelation 0 brc conformance"),
                "conformance-1",
                Counterparty::PublicKeyHex(summary.identity_key.clone()),
                &enc_spec,
            )
            .unwrap();
        let expected_spec = peer_deriver
            .reveal_specific_secret(
                (0, "brc conformance"),
                "conformance-1",
                Counterparty::PublicKeyHex(summary.identity_key.clone()),
            )
            .unwrap();
        assert_eq!(opened_spec.as_slice(), &expected_spec);

        // 3. Counterparty key linkage decrypts to the 33-byte compressed ECDH shared secret + 98-byte proof.
        let cp_resp = handle_brc100_request(
            &svc,
            "POST",
            "/revealCounterpartyKeyLinkage",
            &headers,
            &json!({
                "counterparty": peer_pk,
                "verifier": verifier_pk
            })
            .to_string(),
        );
        assert_eq!(cp_resp.status, 200, "counterparty linkage failed: {}", cp_resp.body);
        let cp_json: Value = serde_json::from_str(&cp_resp.body).unwrap();
        let rev_time = cp_json["revelationTime"].as_str().unwrap();
        let enc_cp: Vec<u8> = cp_json["encryptedLinkage"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_u64().unwrap() as u8)
            .collect();
        let opened_cp = verifier_deriver
            .decrypt(
                (2, "counterparty linkage revelation"),
                rev_time,
                Counterparty::PublicKeyHex(summary.identity_key.clone()),
                &enc_cp,
            )
            .unwrap();
        let expected_cp = peer_deriver
            .reveal_counterparty_secret(Counterparty::PublicKeyHex(summary.identity_key.clone()))
            .unwrap();
        assert_eq!(opened_cp.as_slice(), &expected_cp);
        let enc_proof: Vec<u8> = cp_json["encryptedLinkageProof"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_u64().unwrap() as u8)
            .collect();
        let opened_proof = verifier_deriver
            .decrypt(
                (2, "counterparty linkage revelation"),
                rev_time,
                Counterparty::PublicKeyHex(summary.identity_key.clone()),
                &enc_proof,
            )
            .unwrap();
        assert_eq!(opened_proof.len(), 98);

        // 4. Connected app calling admin/p-scheme action is refused immediately without prompting.
        let _ = svc.save_connected_app(crate::state::ConnectedAppRecord {
            origin: "https://conformance.localhost".into(),
            name: "conformance.localhost".into(),
            connected_at: crate::state::now_ms(),
            accept_incoming_funds: Some(true),
            expires_at: None,
            origin_bound_in_app: false,
        });
        let admin_headers = HashMap::from([("origin".into(), "https://conformance.localhost".into())]);
        let admin_resp = super::handle_brc100_request(
            &svc,
            "POST",
            "/createSignature",
            &admin_headers,
            &json!({
                "protocolID": [0, "admin conformance"],
                "keyID": "conformance-1",
                "counterparty": "self",
                "data": [1, 2, 3]
            })
            .to_string(),
        );
        assert_eq!(admin_resp.status, 403);
        assert!(admin_resp.body.contains("RESERVED_KEY_REFUSED"));
        assert!(current_pending_permission().is_none());

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn purchase_market_listing_is_wired_and_origin_gated() {
        let _perm_lock = lock_pending_permissions_for_test();
        let dir = std::env::temp_dir().join(format!(
            "hc-brc100-market-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let svc = Arc::new(AppServices::open_in(dir.clone(), false).unwrap());
        let _ = svc.create_vault("marketuser", "password1234", "main").unwrap();
        let _ = svc.save_connected_app(crate::state::ConnectedAppRecord {
            origin: "https://evil.example".into(),
            name: "evil.example".into(),
            connected_at: crate::state::now_ms(),
            accept_incoming_funds: Some(true),
            expires_at: None,
            origin_bound_in_app: false,
        });
        let _ = svc.save_connected_app(crate::state::ConnectedAppRecord {
            origin: "https://market.handcash.io".into(),
            name: "market.handcash.io".into(),
            connected_at: crate::state::now_ms(),
            accept_incoming_funds: Some(true),
            expires_at: None,
            origin_bound_in_app: false,
        });

        // 1. Connected third-party origin is not refused with MARKET_ORIGIN_DENIED; it reaches listing validation.
        let third_party_headers = HashMap::from([("origin".into(), "https://evil.example".into())]);
        let reached = super::handle_brc100_request(
            &svc,
            "POST",
            "/purchaseMarketListing",
            &third_party_headers,
            "{}",
        );
        assert_eq!(reached.status, 400);
        assert!(reached.body.contains("INVALID_PARAM"));
        assert!(!reached.body.contains("MARKET_ORIGIN_DENIED"));
        assert!(!reached.body.contains("UNKNOWN_METHOD"));
        // Mutating market methods remain sensitive and require per-action user confirmation.
        assert!(super::sensitive_method("createMarketListingAdvert"));
        assert!(super::sensitive_method("createMarketPurchaseIntent"));
        assert!(super::sensitive_method("purchaseMarketListing"));
        assert!(super::sensitive_method("createCancelMarketListingAdvert"));

        // 2. Allowed market origin passes origin check and reaches listing validation (never UNKNOWN_METHOD).
        let market_headers = HashMap::from([("origin".into(), "https://market.handcash.io".into())]);
        let invalid = super::handle_brc100_request(
            &svc,
            "POST",
            "/purchaseMarketListing",
            &market_headers,
            &json!({ "listing": { "priceSats": 10 } }).to_string(),
        );
        assert_eq!(invalid.status, 400);
        assert!(invalid.body.contains("INVALID_MARKET_PRICE"));
        assert!(!invalid.body.contains("UNKNOWN_METHOD"));

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn brc100_list_outputs_internalize_bnt_and_1sat_activity_parity() {
        let _perm_lock = lock_pending_permissions_for_test();
        use handcash_bitcoin::beef::Beef;
        use handcash_bitcoin::signer::p2pkh_locking_script_from_pubkey;
        use handcash_bitcoin::tx::{Transaction, TxInput, TxOutput};
        use handcash_engine::send::BRC29_PROTOCOL;
        use handcash_primitives::keys::Counterparty;

        assert_eq!(super::resolve_brc100_storage_basket("p 1sat all"), "1sat");
        assert_eq!(super::resolve_brc100_storage_basket("p bntft all"), "bntft");
        assert_eq!(super::resolve_brc100_storage_basket("p bntft token"), "bntft");
        assert_eq!(super::resolve_brc100_storage_basket("p iptft all"), "iptft");
        assert_eq!(super::resolve_brc100_storage_basket("p bntnft all"), "bntnft");
        assert_eq!(super::resolve_brc100_storage_basket("p iptnft all"), "iptnft");

        let dir = std::env::temp_dir().join(format!(
            "hc-brc100-parity-{}-{}",
            std::process::id(),
            crate::state::now_ms()
        ));
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (summary, _) = svc
            .create_vault("parity", "Strong-test-password-42!", "test")
            .unwrap();
        let deriver = svc.session.lock().unwrap().as_ref().unwrap().deriver.clone();
        let _ = svc.save_connected_app(crate::state::ConnectedAppRecord {
            origin: "https://brc-demo.example".into(),
            name: "brc-demo.example".into(),
            connected_at: crate::state::now_ms(),
            accept_incoming_funds: Some(true),
            expires_at: None,
            origin_bound_in_app: false,
        });
        let headers = HashMap::from([("origin".into(), "https://brc-demo.example".into())]);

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

        // 1. internalizeAction (wallet payment) credits 980 sats into utxos + balance + activity.
        let pay_pk = deriver
            .derive_public_key(BRC29_PROTOCOL, "cHJl c3Vm", Counterparty::SelfParty, true)
            .unwrap();
        let pay_tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: genesis_txid.clone(),
                prev_vout: 0,
                unlocking_script: vec![0x01, 0x01],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 980,
                locking_script: p2pkh_locking_script_from_pubkey(&pay_pk),
            }],
            lock_time: 0,
        };
        let pay_txid = pay_tx.txid_hex().unwrap();
        let mut pay_beef = Beef::default();
        pay_beef.merge_raw_tx(&genesis_raw).unwrap();
        pay_beef.bumps.push(genesis_bump.clone());
        pay_beef.merge_raw_tx(&pay_tx.to_bytes().unwrap()).unwrap();
        pay_beef.link_matching_bumps();
        let pay_atomic = pay_beef.to_atomic_bytes(&pay_txid).unwrap();

        let int_reply = super::dispatch_brc100_request(
            &svc,
            "POST",
            "/internalizeAction",
            &headers,
            &json!({
                "tx": pay_atomic,
                "description": "Bounce BRC-29",
                "outputs": [{ "outputIndex": 0, "protocol": "wallet payment", "paymentRemittance": { "derivationPrefix": "cHJl", "derivationSuffix": "c3Vm", "senderIdentityKey": summary.identity_key } }]
            }).to_string(),
        );
        assert_eq!(int_reply.status, 200, "body={}", int_reply.body);
        let bal = svc
            .engine
            .runtime_handle()
            .block_on(svc.engine.read_balance(&summary.account_id, summary.generation))
            .unwrap();
        assert_eq!(bal.displayed_sats, 980);

        // 2. internalizeAction (basket insertion for 1sat) persists item and appears in listOutputs("p 1sat all").
        let mut ord_script = p2pkh_locking_script_from_pubkey(&pay_pk);
        ord_script.extend_from_slice(&[0x00, 0x63, 0x03, b'o', b'r', b'd', 0x51, 0x0d]);
        ord_script.extend_from_slice(b"image/svg+xml");
        ord_script.extend_from_slice(&[0x00, 0x05]);
        ord_script.extend_from_slice(b"<svg>");
        ord_script.push(0x68);
        let item_tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: genesis_txid.clone(),
                prev_vout: 0,
                unlocking_script: vec![0x01, 0x01],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 1,
                locking_script: ord_script,
            }],
            lock_time: 0,
        };
        let item_txid = item_tx.txid_hex().unwrap();
        let mut item_beef = Beef::default();
        item_beef.merge_raw_tx(&genesis_raw).unwrap();
        item_beef.bumps.push(genesis_bump);
        item_beef.merge_raw_tx(&item_tx.to_bytes().unwrap()).unwrap();
        item_beef.link_matching_bumps();
        let item_atomic = item_beef.to_atomic_bytes(&item_txid).unwrap();

        let item_int = super::dispatch_brc100_request(
            &svc,
            "POST",
            "/internalizeAction",
            &headers,
            &json!({
                "tx": item_atomic,
                "description": "Robot",
                "outputs": [{ "outputIndex": 0, "protocol": "basket insertion", "insertionRemittance": { "basket": "1sat", "tags": ["name:Robot"], "customInstructions": "{\"name\":\"Robot\"}" } }]
            }).to_string(),
        );
        assert_eq!(item_int.status, 200, "body={}", item_int.body);

        let listed_items = super::dispatch_brc100_request(
            &svc,
            "POST",
            "/listOutputs",
            &headers,
            &json!({ "basket": "p 1sat all", "include": "locking scripts", "includeTags": true, "includeCustomInstructions": true }).to_string(),
        );
        assert_eq!(listed_items.status, 200, "body={}", listed_items.body);
        let items_json: Value = serde_json::from_str(&listed_items.body).unwrap();
        assert_eq!(items_json["totalOutputs"], 1);
        assert_eq!(items_json["outputs"][0]["outpoint"], format!("{item_txid}.0"));
        assert_eq!(items_json["outputs"][0]["satoshis"], 1);
        assert_eq!(items_json["outputs"][0]["spendable"], true);
        assert!(items_json["outputs"][0]["lockingScript"].as_str().is_some_and(|s| !s.is_empty()));
        assert_eq!(items_json["outputs"][0]["tags"], json!(["name:Robot"]));

        // 3. Seed a BNT deploy output into bntft and verify listOutputs("p bntft all") returns amt:1000 & sym:REF.
        let bnt_txid = "33".repeat(32);
        let asset_id = crate::bnt_native::bnt_asset_id(&bnt_txid, 0).unwrap();
        let validated = crate::bnt_native::validate_issue_bnt_args(
            &json!({ "kind": "token", "sym": "REF", "supply": "1000" }),
            &summary.identity_key,
        )
        .unwrap();
        let tags = crate::bnt_native::bnt_row_tags(&asset_id, &validated.fields, "deploy", 1000);
        let ci = crate::bnt_native::bnt_row_custom_instructions(
            Some(&asset_id),
            &validated.fields,
            "deploy",
            1000,
            "pre",
            "suf",
            &summary.identity_key,
        );
        let deriv = super::build_brc100_utxo_meta_json(Some(&ci), &tags, Some("BNT token deploy"));
        svc.engine
            .runtime_handle()
            .block_on(svc.engine.upsert_utxo_with_script(
                &summary.account_id,
                summary.generation,
                handcash_storage::UtxoRecord {
                    outpoint: format!("{bnt_txid}.0"),
                    txid: bnt_txid.clone(),
                    vout: 0,
                    satoshis: 1,
                    basket: "bntft".into(),
                    state: handcash_storage::UtxoState::Spendable,
                    is_change: false,
                    derivation_json: Some(deriv),
                    script_blob_hash: None,
                    spent_by_txid: None,
                },
                Some(vec![3, b'b', b'n', b't']),
            ))
            .unwrap();
        let listed_bnt = super::dispatch_brc100_request(
            &svc,
            "POST",
            "/listOutputs",
            &headers,
            &json!({
                "basket": "p bntft token",
                "tags": [format!("bntft:{asset_id}")],
                "include": "locking scripts",
                "includeTags": true,
                "includeCustomInstructions": true
            }).to_string(),
        );
        assert_eq!(listed_bnt.status, 200, "body={}", listed_bnt.body);
        let bnt_json: Value = serde_json::from_str(&listed_bnt.body).unwrap();
        assert_eq!(bnt_json["totalOutputs"], 1);
        let out0 = &bnt_json["outputs"][0];
        assert_eq!(out0["outpoint"], format!("{bnt_txid}.0"));
        assert_eq!(out0["lockingScript"], "03626e74");
        let out_tags = out0["tags"].as_array().unwrap();
        assert!(out_tags.contains(&json!("amt:1000")));
        assert!(out_tags.contains(&json!("sym:REF")));

        // 4. Activity snapshot contains the internalized 980-sat receive and Robot item context.
        let snap = svc.read_snapshot();
        let pay_row = snap.activity.iter().find(|r| r.txid.as_deref() == Some(pay_txid.as_str())).unwrap();
        assert_eq!(pay_row.direction, "in");
        assert_eq!(pay_row.satoshis, 980);
        let item_row = snap.activity.iter().find(|r| r.txid.as_deref() == Some(item_txid.as_str())).unwrap();
        assert_eq!(item_row.direction, "in");
        let item_meta = snap.activity_meta.get(&item_row.activity_id).unwrap();
        assert!(item_meta.is_item);
        assert_eq!(item_meta.item_name.as_deref(), Some("Robot"));

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn brc100_countersigned_ipt_dispatch_and_token_activity_icon_image() {
        let _perm_lock = lock_pending_permissions_for_test();
        let dir = std::env::temp_dir().join(format!(
            "hc-brc100-ipt-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (summary, _) = svc
            .create_vault("Alice", "Strong-test-password-42!", "test")
            .unwrap();
        let _ = svc.save_connected_app(crate::state::ConnectedAppRecord {
            origin: "https://ref.handcash.io".into(),
            name: "Reference App".into(),
            connected_at: crate::state::now_ms(),
            accept_incoming_funds: Some(true),
            expires_at: None,
            origin_bound_in_app: false,
        });
        let mut headers = HashMap::new();
        headers.insert("origin".into(), "https://ref.handcash.io".into());

        // 1. Simplified IPT args (walletDemoApp.js shape) validate cleanly.
        let valid_ipt = crate::bnt_native::validate_issue_countersigned_args(
            &json!({
                "kind": "token",
                "sym": "IREF",
                "supply": "1000",
                "icon": { "mediaType": "image/jpeg", "base64": "/9j/4AAQ" },
                "release": "self"
            }),
            &summary.identity_key,
        )
        .expect("valid IPT args");
        assert_eq!(valid_ipt.fields.mode, crate::bnt_native::BntMode::Countersign);
        assert_eq!(valid_ipt.supply, 1000);

        // 2. Invalid issueCountersignedAsset fails with BNT_BAD_ASSET_ARGS (never UNKNOWN_METHOD).
        let bad = super::dispatch_brc100_request(
            &svc,
            "POST",
            "/issueCountersignedAsset",
            &headers,
            &json!({ "kind": "token", "supply": "10" }).to_string(),
        );
        assert_eq!(bad.status, 400, "body={}", bad.body);
        assert!(bad.body.contains("BNT_BAD_ASSET_ARGS"), "body={}", bad.body);
        assert!(!bad.body.contains("UNKNOWN_METHOD"));

        // 3. listCountersignedAssets is a silent connected read returning 200 { assets: [] }.
        let listed = super::dispatch_brc100_request(
            &svc,
            "POST",
            "/listCountersignedAssets",
            &headers,
            "{}",
        );
        assert_eq!(listed.status, 200, "body={}", listed.body);
        let listed_json: Value = serde_json::from_str(&listed.body).unwrap();
        assert_eq!(listed_json["assets"], json!([]));

        // 4. Activity token entry with a data: URL in item.icon resolves item_image directly.
        let tok_tx = "44".repeat(32);
        svc.record_app_activity(
            &summary,
            json!({
                "id": format!("bnt-issue:{tok_tx}"),
                "kind": "earned",
                "method": "mint-token",
                "origin": "https://ref.handcash.io",
                "txid": tok_tx,
                "sats": 0,
                "status": "complete",
                "description": "Issued 1000 REF",
                "at": 1_700_000_000_000_i64,
                "item": {
                    "name": "REF",
                    "symbol": "REF",
                    "origin": "aa".repeat(20),
                    "tokenId": "aa".repeat(20),
                    "isToken": true,
                    "amt": "1000",
                    "dec": 0,
                    "icon": "data:image/jpeg;base64,/9j/4AAQ"
                }
            }),
        );
        let snap = svc.read_snapshot();
        let meta = snap
            .activity_meta
            .get(&format!("bnt-issue:{}", "44".repeat(32)))
            .expect("bnt activity meta");
        assert!(meta.is_token);
        assert_eq!(
            meta.item_image.as_deref(),
            Some("data:image/jpeg;base64,/9j/4AAQ")
        );

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn brc100_market_list_verify_and_buy_roundtrip() {
        let _perm_lock = lock_pending_permissions_for_test();
        let dir = std::env::temp_dir().join(format!(
            "hc-brc100-market-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        use base64::Engine as _;
        let svc = AppServices::open_in(dir.clone(), false).expect("open_in");
        let (summary, _) = svc
            .create_vault("Alice", "Strong-test-password-42!", "main")
            .expect("create_vault");
        let deriver = svc.session.lock().unwrap().as_ref().unwrap().deriver.clone();
        let _ = svc.save_connected_app(crate::state::ConnectedAppRecord {
            origin: "https://market.handcash.io".into(),
            name: "HandCash Market".into(),
            connected_at: crate::state::now_ms(),
            accept_incoming_funds: Some(true),
            expires_at: None,
            origin_bound_in_app: false,
        });

        // Seed 4 spendable funding UTXOs (covers listing + 2 buyer pads + purchase funding).
        let root_pub = deriver.root_key().public_key_compressed().unwrap();
        let p2pkh = handcash_bitcoin::signer::p2pkh_locking_script_from_pubkey(&root_pub);
        let funding_tx = handcash_bitcoin::tx::Transaction {
            version: 1,
            inputs: vec![handcash_bitcoin::tx::TxInput {
                prev_txid: "11".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x51],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![
                handcash_bitcoin::tx::TxOutput { satoshis: 50_000, locking_script: p2pkh.clone() },
                handcash_bitcoin::tx::TxOutput { satoshis: 50_000, locking_script: p2pkh.clone() },
                handcash_bitcoin::tx::TxOutput { satoshis: 50_000, locking_script: p2pkh.clone() },
                handcash_bitcoin::tx::TxOutput { satoshis: 50_000, locking_script: p2pkh.clone() },
            ],
            lock_time: 0,
        };
        let funding_raw = funding_tx.to_bytes().unwrap();
        let funding_txid = funding_tx.txid_hex().unwrap();
        let funding_raw_b64 = base64::engine::general_purpose::STANDARD.encode(&funding_raw);
        let mut funding_txid_be = [0u8; 32];
        funding_txid_be.copy_from_slice(&handcash_primitives::encoding::decode_hex(&funding_txid).unwrap());
        let funding_bump = handcash_bitcoin::bump::Bump {
            block_height: 800_000,
            path: vec![vec![handcash_bitcoin::bump::BumpLeaf {
                offset: 0,
                hash: Some(handcash_bitcoin::reverse_32(funding_txid_be)),
                txid: true,
                duplicate: false,
            }]],
        };
        let funding_bump_b64 = base64::engine::general_purpose::STANDARD.encode(funding_bump.to_bytes());
        let mut funding_beef_txs = HashMap::new();
        funding_beef_txs.insert(
            funding_txid.clone(),
            handcash_bitcoin::beef::BeefTx {
                txid: funding_txid.clone(),
                tx: Some(funding_tx.clone()),
                bump_index: Some(0),
                is_txid_only: false,
            },
        );
        let funding_beef = handcash_bitcoin::beef::Beef {
            atomic_txid: None,
            bumps: vec![funding_bump],
            txs: funding_beef_txs,
        };
        let funding_beef_b64 = base64::engine::general_purpose::STANDARD.encode(funding_beef.to_bytes().unwrap());
        let brc38_doc = serde_json::json!({
            "schema": "bsv-wallet-toolbox-storage-v1",
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }],
                "provenTxs": [{
                    "provenTxId": 1,
                    "txid": funding_txid,
                    "height": 800_000,
                    "merkleRoot": funding_txid,
                    "rawTx": funding_raw_b64,
                    "merklePath": funding_bump_b64,
                }],
                "transactions": [{
                    "transactionId": 1,
                    "provenTxId": 1,
                    "txid": funding_txid,
                    "status": "completed",
                    "satoshis": 200_000,
                    "description": "seed funding",
                    "rawTx": funding_raw_b64,
                    "inputBEEF": funding_beef_b64,
                }],
                "outputs": (0..4).map(|vout| serde_json::json!({
                    "outputId": vout + 1,
                    "transactionId": 1,
                    "txid": funding_txid,
                    "vout": vout,
                    "satoshis": 50_000,
                    "basketId": 1,
                    "spendable": true,
                    "change": true,
                })).collect::<Vec<_>>(),
            }
        });
        svc.engine
            .runtime_handle()
            .block_on(svc.engine.import_brc38(
                &summary.account_id,
                summary.generation,
                brc38_doc.to_string(),
            ))
            .expect("import funding");
        svc.engine.record_holding_checked(crate::state::now_ms() as u64);

        // Mint a 1Sat ordinal (OP_FALSE OP_IF "ord" ... OP_ENDIF || P2PKH) via createAction.
        let mut ord_script = vec![0x00, 0x63, 3];
        ord_script.extend_from_slice(b"ord");
        ord_script.push(0x51);
        ord_script.push(10);
        ord_script.extend_from_slice(b"text/plain");
        ord_script.push(0x00);
        ord_script.push(5);
        ord_script.extend_from_slice(b"robot");
        ord_script.push(0x68);
        ord_script.extend_from_slice(&p2pkh);

        let mut headers = HashMap::new();
        headers.insert("origin".into(), "https://market.handcash.io".into());

        let mint_reply = super::dispatch_brc100_request(
            &svc,
            "POST",
            "/createAction",
            &headers,
            &serde_json::json!({
                "description": "Mint robot",
                "outputs": [{
                    "lockingScript": handcash_primitives::encoding::encode_hex(&ord_script),
                    "satoshis": 1,
                    "basket": "1sat",
                    "outputDescription": "Robot #1",
                }],
                "options": { "noSend": true, "signAndProcess": true },
            })
            .to_string(),
        );
        assert_eq!(mint_reply.status, 200, "mint failed: {}", mint_reply.body);
        let mint_val: Value = serde_json::from_str(&mint_reply.body).unwrap();
        let mint_txid = mint_val["txid"].as_str().unwrap().to_string();
        let item_outpoint = format!("{mint_txid}_0");

        // Step 10: createMarketListingAdvert.
        let list_reply = super::dispatch_brc100_request(
            &svc,
            "POST",
            "/createMarketListingAdvert",
            &headers,
            &serde_json::json!({
                "outpoint": item_outpoint,
                "priceSats": 1_000,
            })
            .to_string(),
        );
        assert_eq!(list_reply.status, 200, "list failed: {}", list_reply.body);
        let list_val: Value = serde_json::from_str(&list_reply.body).unwrap();
        assert_eq!(list_val["listing"]["assetType"].as_str(), Some("ordinal"));
        assert_eq!(list_val["listing"]["priceSats"].as_u64(), Some(1_000));
        assert_eq!(list_val["listing"]["settlementUnlocks"]["layout"].as_str(), Some("ordinal-v2"));
        assert_eq!(list_val["provenance"]["v"].as_u64(), Some(2));
        assert!(crate::market_native::parse_market_offer(
            list_val["token"]["lockingScript"].as_str().unwrap()
        )
        .is_ok());

        // Verify provenance via verifyMarketListingProvenance.
        let verify_reply = super::dispatch_brc100_request(
            &svc,
            "POST",
            "/verifyMarketListingProvenance",
            &headers,
            &serde_json::json!({
                "listing": list_val["listing"],
                "provenance": list_val["provenance"],
            })
            .to_string(),
        );
        assert_eq!(verify_reply.status, 200, "verify failed: {}", verify_reply.body);
        let verify_val: Value = serde_json::from_str(&verify_reply.body).unwrap();
        assert_eq!(verify_val["verified"].as_bool(), Some(true), "verify body: {}", verify_reply.body);

        // Step 11: createMarketPurchaseIntent + purchaseMarketListing.
        let intent_reply = super::dispatch_brc100_request(
            &svc,
            "POST",
            "/createMarketPurchaseIntent",
            &headers,
            &serde_json::json!({
                "listing": list_val["listing"],
                "provenance": list_val["provenance"],
            })
            .to_string(),
        );
        assert_eq!(intent_reply.status, 200, "intent failed: {}", intent_reply.body);
        let intent_val: Value = serde_json::from_str(&intent_reply.body).unwrap();

        let buy_reply = super::dispatch_brc100_request(
            &svc,
            "POST",
            "/purchaseMarketListing",
            &headers,
            &serde_json::json!({
                "listing": list_val["listing"],
                "provenance": list_val["provenance"],
                "intent": intent_val,
            })
            .to_string(),
        );
        assert_eq!(buy_reply.status, 200, "buy failed: {}", buy_reply.body);
        let buy_val: Value = serde_json::from_str(&buy_reply.body).unwrap();
        assert_eq!(buy_val["status"].as_str(), Some("broadcast"));
        assert_eq!(buy_val["txid"].as_str().unwrap().len(), 64);

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn authorization_events_are_logged_in_activity_feed() {
        let _perm_lock = lock_pending_permissions_for_test();
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-brc100-auth-act-{nanos}"));
        let svc = Arc::new(AppServices::open_in(dir.clone(), false).unwrap());
        let (summary, _) = svc.create_vault("authactuser", "password1234", "main").unwrap();

        let origin = "https://auth-act.example";
        let mut headers = HashMap::new();
        headers.insert("origin".into(), origin.into());

        let run_with_consent = |path: &str, body: Value, expect_action: bool, approve: bool| -> BridgeReply {
            let s = Arc::clone(&svc);
            let h = headers.clone();
            let p = path.to_string();
            let b = body.to_string();
            let worker = std::thread::spawn(move || super::handle_brc100_request(&s, "POST", &p, &h, &b));
            let id = loop {
                match current_pending_permission() {
                    Some(PendingPermissionModal::Connect(v)) if !expect_action => break v.id,
                    Some(PendingPermissionModal::Action(v)) if expect_action => break v.id,
                    _ => {
                        if worker.is_finished() {
                            let early = worker.join().unwrap();
                            panic!("expected consent prompt for {path}, got early reply {}: {}", early.status, early.body);
                        }
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                }
            };
            assert!(resolve_pending_permission(id, approve));
            worker.join().unwrap()
        };

        // 1. Denied connect logs connect-deny
        let r = run_with_consent("/waitForAuthentication", json!({}), false, false);
        assert_eq!(r.status, 403);

        // 2. Approved connect logs connect
        let r = run_with_consent("/waitForAuthentication", json!({}), false, true);
        assert_eq!(r.status, 200);

        // 3. createSignature
        let r = run_with_consent(
            "/createSignature",
            json!({ "protocolID": [1, "authrite"], "keyID": "k1", "data": [1, 2, 3] }),
            true,
            true,
        );
        assert_eq!(r.status, 200, "createSignature: {}", r.body);

        // 4. createHmac
        let r = run_with_consent(
            "/createHmac",
            json!({ "protocolID": [1, "hmacproto"], "keyID": "k1", "data": [4, 5, 6] }),
            true,
            true,
        );
        assert_eq!(r.status, 200, "createHmac: {}", r.body);

        // 5. encrypt & decrypt
        let r = run_with_consent(
            "/encrypt",
            json!({ "protocolID": [1, "encproto"], "keyID": "k1", "plaintext": [7, 8, 9] }),
            true,
            true,
        );
        assert_eq!(r.status, 200, "encrypt: {}", r.body);
        let ct = serde_json::from_str::<Value>(&r.body).unwrap()["ciphertext"].clone();
        let r = run_with_consent(
            "/decrypt",
            json!({ "protocolID": [1, "encproto"], "keyID": "k1", "ciphertext": ct }),
            true,
            true,
        );
        assert_eq!(r.status, 200, "decrypt: {}", r.body);

        // 6. acquireCertificate, proveCertificate, relinquishCertificate (real signed BRC-52 cert)
        let cert_sk = SecretKeyBytes::random();
        let signed_cert = make_signed_test_brc52_cert(&cert_sk, &summary.identity_key, &[("name", "Alice")]);
        let ser = signed_cert["serialNumber"].as_str().unwrap().to_string();
        let ctype = signed_cert["type"].as_str().unwrap().to_string();
        let r = run_with_consent(
            "/acquireCertificate",
            signed_cert,
            true,
            true,
        );
        assert_eq!(r.status, 200, "acquireCertificate: {}", r.body);
        let r = run_with_consent(
            "/proveCertificate",
            json!({ "certificate": { "serialNumber": ser }, "fieldsToReveal": ["name"], "verifier": "anyone" }),
            true,
            true,
        );
        assert_eq!(r.status, 200, "proveCertificate: {}", r.body);
        let r = run_with_consent(
            "/relinquishCertificate",
            json!({ "type": ctype, "serialNumber": ser }),
            true,
            true,
        );
        assert_eq!(r.status, 200, "relinquishCertificate: {}", r.body);

        // 7. revealCounterpartyKeyLinkage & revealSpecificKeyLinkage
        let peer_pk = "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
        let verifier_pk = "02c6047f9441ed7d6d3045406e95c07cd85c778e4b8cef3ca7abac09b95c709ee5";
        let r = run_with_consent(
            "/revealCounterpartyKeyLinkage",
            json!({ "counterparty": peer_pk, "verifier": verifier_pk }),
            true,
            true,
        );
        assert_eq!(r.status, 200, "revealCounterpartyKeyLinkage: {}", r.body);
        let r = run_with_consent(
            "/revealSpecificKeyLinkage",
            json!({ "protocolID": [1, "linkproto"], "keyID": "k1", "counterparty": peer_pk, "verifier": verifier_pk }),
            true,
            true,
        );
        assert_eq!(r.status, 200, "revealSpecificKeyLinkage: {}", r.body);

        // 8. listOutputs & relinquishOutput
        let r = run_with_consent("/listOutputs", json!({ "basket": "1sat" }), true, true);
        assert_eq!(r.status, 200, "listOutputs: {}", r.body);
        let r = run_with_consent("/relinquishOutput", json!({ "output": "aa".repeat(32) + ".0" }), true, true);
        assert_eq!(r.status, 200, "relinquishOutput: {}", r.body);

        // 9. createAction (signAndProcess: false) with empty outputs refuses (never fabricates txid); abortAction works.
        let r = run_with_consent(
            "/createAction",
            json!({ "description": "Draft action", "options": { "signAndProcess": false } }),
            true,
            true,
        );
        assert_eq!(r.status, 400, "empty createAction must fail closed: {}", r.body);

        let r = run_with_consent("/abortAction", json!({ "reference": "nonexistent" }), true, true);
        assert_eq!(r.status, 200, "abortAction: {}", r.body);

        // 10. Denied action logs deny
        let r = run_with_consent(
            "/encrypt",
            json!({ "protocolID": [1, "deniedproto"], "keyID": "k1", "plaintext": [1] }),
            true,
            false,
        );
        assert_eq!(r.status, 403);

        // 11. Disconnect logs disconnect
        svc.revoke_connected_app(origin).unwrap();

        let snap = svc.read_snapshot();
        let kinds: Vec<&str> = snap.activity.iter().map(|r| r.kind.as_str()).collect();
        for expected in [
            "connect-deny",
            "connect",
            "createSignature",
            "createHmac",
            "encrypt",
            "decrypt",
            "acquireCertificate",
            "proveCertificate",
            "relinquishCertificate",
            "revealCounterpartyKeyLinkage",
            "revealSpecificKeyLinkage",
            "listOutputs",
            "relinquishOutput",
            "abortAction",
            "deny",
            "disconnect",
        ] {
            assert!(
                kinds.contains(&expected),
                "expected Activity row for {expected}; got: {kinds:?}"
            );
        }
        let sig_row = snap.activity.iter().find(|r| r.kind == "createSignature").unwrap();
        assert_eq!(sig_row.direction, "event");
        assert_eq!(sig_row.title, "Sign data (authrite)");
        assert_eq!(sig_row.app_origin.as_deref(), Some(origin));

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn migration_origin_allowlist_and_endpoints() {
        use std::time::{SystemTime, UNIX_EPOCH};
        let _guard = lock_pending_permissions_for_test();
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("handcash-brc100-mig-{nanos}"));
        let _ = std::fs::create_dir_all(&dir);
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        svc.create_vault("miguser", "password1234", "test").unwrap();

        // Non-HandCash origin fails closed on migration methods.
        assert!(!is_migration_origin(&svc, "https://evil.example"));
        assert!(!is_migration_origin(&svc, "http://localhost:5173"));
        assert!(is_migration_origin(&svc, "https://handcash.io"));
        assert!(is_migration_origin(&svc, "https://app.handcash.io"));
        assert!(is_migration_origin(&svc, "https://iae-app.handcash.io"));
        assert!(is_migration_origin(&svc, "https://market.handcash.io"));

        // preprod-market.handcash.io is allowlisted alongside production HandCash hosts.
        assert!(is_migration_origin(&svc, "https://preprod-market.handcash.io"));
        assert!(is_migration_origin_with_dev(&svc, "https://preprod-market.handcash.io", false));
        assert!(is_migration_origin_with_dev(&svc, "https://preprod-market.handcash.io", true));

        // Enabling Labs -> LocalHandCashHosts allows localhost only in debug / dev-origins builds.
        svc.set_lab_enabled(LabFeature::LocalHandCashHosts, true);
        assert!(!is_migration_origin_with_dev(&svc, "http://localhost:5173", false));
        assert!(is_migration_origin_with_dev(&svc, "http://localhost:5173", true));
        assert_eq!(is_migration_origin(&svc, "http://localhost:5173"), ALLOW_DEV_MIGRATION_HOSTS);

        // Identity-based auth: live handshake signed directly by a trusted HandCash key
        // authorizes migration & handle-claim from any origin (e.g. preprod or preview URLs)
        // without relying on URL allowlists.
        let hc_sk = SecretKeyBytes::random();
        let hc_pk = hc_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let preview_origin = "https://preview-migrate.handcash.dev";
        assert!(!is_migration_origin(&svc, preview_origin));
        let challenge_res = super::handle_brc100_request(
            &svc,
            "POST",
            "/appAuthChallenge",
            &HashMap::from([("origin".into(), preview_origin.into())]),
            "{}",
        );
        assert_eq!(challenge_res.status, 200, "appAuthChallenge: {}", challenge_res.body);
        let ch_json: Value = serde_json::from_str(&challenge_res.body).unwrap();
        let challenge = ch_json["challenge"].as_str().unwrap();
        let preimage = crate::app_identity_auth::app_auth_handshake_preimage(challenge, Some(preview_origin), &hc_pk);
        let sig = encode_hex(&sign_ecdsa_compact(&hc_sk, preimage.as_bytes()).unwrap());
        let (session_token, _, verified_id) = crate::app_identity_auth::verify_app_auth_handshake(
            Some(&svc),
            challenge,
            &hc_pk,
            &sig,
            None,
            Some("HandCash"),
            Some(preview_origin),
            crate::state::now_ms(),
            Some(std::slice::from_ref(&hc_pk)),
        )
        .unwrap();
        assert!(verified_id.has_first_party_capability("migration"));
        assert!(verified_id.has_first_party_capability("handle-claim"));
        svc.save_connected_app(crate::state::ConnectedAppRecord {
            origin: verified_id.principal_key.clone(),
            name: "HandCash".into(),
            connected_at: crate::state::now_ms(),
            accept_incoming_funds: Some(true),
            expires_at: None,
            origin_bound_in_app: false,
        })
        .unwrap();

        let owner = svc.current_session_summary().unwrap();
        for endpoint in [
            "getLegacyAddress",
            "beginHandCashImport",
            "claimCloudHandle",
            "clearClaimedCloudHandle",
        ] {
            assert!(
                pre_dispatch_refusal(&svc, &owner, &verified_id.principal_key, preview_origin, Some(&verified_id), endpoint, &json!({})).is_none(),
                "{endpoint} must pass via first-party identity on {preview_origin}"
            );
        }
        let id_headers = HashMap::from([
            ("origin".into(), preview_origin.into()),
            ("x-handcash-app-session".into(), session_token.clone()),
        ]);
        let r = super::handle_brc100_request(&svc, "POST", "/getLegacyAddress", &id_headers, "{}");
        assert_eq!(r.status, 200, "identity getLegacyAddress: {}", r.body);
        let r = super::handle_brc100_request(&svc, "POST", "/beginHandCashImport", &id_headers, "{}");
        assert_eq!(r.status, 200, "identity beginHandCashImport: {}", r.body);

        // Replaying the session token from another browser origin fails closed.
        let stolen_headers = HashMap::from([
            ("origin".into(), "https://evil.example".into()),
            ("x-handcash-app-session".into(), session_token),
        ]);
        let stolen = super::handle_brc100_request(&svc, "POST", "/beginHandCashImport", &stolen_headers, "{}");
        assert_eq!(stolen.status, 403);
        assert!(stolen.body.contains("INVALID_APP_AUTH"));

        // Untrusted key completing live handshake on a non-allowlisted origin is refused for migration.
        let rogue_sk = SecretKeyBytes::random();
        let rogue_pk = rogue_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let ch2 = super::handle_brc100_request(
            &svc,
            "POST",
            "/appAuthChallenge",
            &HashMap::from([("origin".into(), preview_origin.into())]),
            "{}",
        );
        assert_eq!(ch2.status, 200, "ch2: {}", ch2.body);
        let ch2_str = serde_json::from_str::<Value>(&ch2.body).unwrap()["challenge"].as_str().unwrap().to_string();
        let p2 = crate::app_identity_auth::app_auth_handshake_preimage(&ch2_str, Some(preview_origin), &rogue_pk);
        let s2 = encode_hex(&sign_ecdsa_compact(&rogue_sk, p2.as_bytes()).unwrap());
        let v2 = super::handle_brc100_request(
            &svc,
            "POST",
            "/appAuthVerify",
            &HashMap::from([("origin".into(), preview_origin.into())]),
            &json!({ "challenge": ch2_str, "appKey": rogue_pk, "signature": s2, "cert": null }).to_string(),
        );
        assert_eq!(v2.status, 200, "untrusted handshake still authenticates as session-bound: {}", v2.body);
        let v2_json: Value = serde_json::from_str(&v2.body).unwrap();
        let rogue_tok = v2_json["sessionToken"].as_str().unwrap().to_string();
        let rogue_principal = v2_json["principalKey"].as_str().unwrap().to_string();
        svc.save_connected_app(crate::state::ConnectedAppRecord {
            origin: rogue_principal,
            name: "Rogue".into(),
            connected_at: crate::state::now_ms(),
            accept_incoming_funds: Some(true),
            expires_at: None,
            origin_bound_in_app: false,
        })
        .unwrap();
        let rogue_headers = HashMap::from([
            ("origin".into(), preview_origin.into()),
            ("x-handcash-app-session".into(), rogue_tok),
        ]);
        let denied = super::handle_brc100_request(&svc, "POST", "/beginHandCashImport", &rogue_headers, "{}");
        assert_eq!(denied.status, 403, "rogue beginHandCashImport: {}", denied.body);
        assert!(denied.body.contains("MIGRATION_ORIGIN_DENIED"));
        crate::app_identity_auth::revoke_app_auth_sessions(None);

        // completeHandCashImport requires explicit user consent.
        assert!(sensitive_method("completeHandCashImport"));
        assert!(!sensitive_method("beginHandCashImport"));
        assert!(!sensitive_method("getLegacyAddress"));

        let mut headers = HashMap::new();
        headers.insert("origin".into(), "https://handcash.io".into());

        let r = handle_brc100_request(&svc, "POST", "/getLegacyAddress", &headers, "{}");
        assert_eq!(r.status, 200);
        let v: Value = serde_json::from_str(&r.body).unwrap();
        assert!(v["address"].as_str().map(|s| !s.is_empty()).unwrap_or(false));
        assert_eq!(v["chain"], "test");

        let r = handle_brc100_request(&svc, "POST", "/refreshLegacyAddress", &headers, "{}");
        assert_eq!(r.status, 403);
        assert!(r.body.contains("MIGRATION_PENDING_REVIEW_UNAVAILABLE"));

        let r = handle_brc100_request(&svc, "POST", "/listMigrationTxids", &headers, "{}");
        assert_eq!(r.status, 200);
        assert_eq!(serde_json::from_str::<Value>(&r.body).unwrap()["txids"], json!([]));

        let r = handle_brc100_request(
            &svc,
            "POST",
            "/openKeyRecovery",
            &headers,
            &json!({ "hints": { "txids": ["aa".repeat(32)] } }).to_string(),
        );
        assert_eq!(r.status, 200);
        assert_eq!(serde_json::from_str::<Value>(&r.body).unwrap()["hints"], "accepted");
        assert!(crate::legacy_import::consume_pending_import_navigation());
        assert_eq!(
            crate::legacy_import::take_pending_import_intent().and_then(|i| i.kind),
            Some(crate::ui_helpers::ImportSourceKind::HandCash)
        );
        assert_eq!(
            crate::legacy_import::current_recovery_hints().map(|h| h.txids.len()),
            Some(1)
        );

        let r = handle_brc100_request(
            &svc,
            "POST",
            "/openKeyRecovery",
            &headers,
            &json!({ "hints": { "txids": ["junk"] } }).to_string(),
        );
        assert_eq!(r.status, 200);
        assert_eq!(serde_json::from_str::<Value>(&r.body).unwrap()["hints"], "none");

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn encrypted_handcash_import_round_trip_and_fail_closed() {
        use std::time::{SystemTime, UNIX_EPOCH};
        let _guard = lock_pending_permissions_for_test();
        revoke_pending_handcash_imports(None);
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("handcash-brc100-imp-{nanos}"));
        let _ = std::fs::create_dir_all(&dir);
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        svc.create_vault("miguser", "password1234", "test").unwrap();

        let mut headers = HashMap::new();
        headers.insert("origin".into(), "https://handcash.io".into());

        let begin = handle_brc100_request(&svc, "POST", "/beginHandCashImport", &headers, "{}");
        assert_eq!(begin.status, 200, "beginHandCashImport: {}", begin.body);
        let req: Value = serde_json::from_str(&begin.body).unwrap();
        let id = req["id"].as_str().unwrap().to_string();
        let ik = req["identityKey"].as_str().unwrap().to_string();
        let chain = req["chain"].as_str().unwrap().to_string();
        let wallet_pub_b64 = req["publicKey"].as_str().unwrap().to_string();
        let expires_at = req["expiresAt"].as_i64().unwrap();
        let wallet_pub = BASE64.decode(&wallet_pub_b64).unwrap();

        // Build two valid BIP32 xprv shares for the encrypted HandCash export.
        let xprv1 = "xprv9s21ZrQH143K3QTDL4LXw2F7HEK3wJUD2nW2nRk4stbPy6cq3jPPqjiChkVvvNKmPGJxWUtg6LnF5kejMRNNU3TGtRBeJgk33yuGBxrMPHi";
        let xprv2 = "xprv9uHRZZhk6KAJC1avXpDAp4MDc3sQKNxDiPvvkX8Br5ngLNv1TxvUxt4cV1rGL5hj6KCesnDYUhd7oWgT11eZG7XnxHrnYeSvkzY7d2bhkJ7";
        let plaintext = json!({ "cloud": xprv1, "trustholder": xprv2 }).to_string();

        let rng = SystemRandom::new();
        let sender_priv = EphemeralPrivateKey::generate(&ECDH_P256, &rng).unwrap();
        let sender_pub_b64 = BASE64.encode(sender_priv.compute_public_key().unwrap().as_ref());
        let shared = agreement::agree_ephemeral(
            sender_priv,
            &UnparsedPublicKey::new(&ECDH_P256, &wallet_pub),
            |m| m.to_vec(),
        )
        .unwrap();
        let ctx = handcash_import_context(&id, &ik, &chain, &wallet_pub_b64, expires_at);
        let hk = Hkdf::<Sha256>::new(Some(id.as_bytes()), &shared);
        let mut aes_key = [0u8; 32];
        hk.expand(ctx.as_bytes(), &mut aes_key).unwrap();
        let mut iv = [0u8; 12];
        rng.fill(&mut iv).unwrap();
        let ct = Aes256Gcm::new_from_slice(&aes_key)
            .unwrap()
            .encrypt(
                Nonce::from_slice(&iv),
                Payload {
                    msg: plaintext.as_bytes(),
                    aad: ctx.as_bytes(),
                },
            )
            .unwrap();

        let body = json!({
            "id": id,
            "publicKey": sender_pub_b64,
            "iv": BASE64.encode(iv),
            "ciphertext": BASE64.encode(&ct),
        })
        .to_string();

        // Wrong origin fails closed.
        let mut bad_headers = HashMap::new();
        bad_headers.insert("origin".into(), "https://market.handcash.io".into());
        let bad = super::dispatch_brc100_request(&svc, "POST", "/completeHandCashImport", &bad_headers, &body);
        assert_eq!(bad.status, 400);

        // Valid origin triggers Packet F user review; approving saves to durable account-bound store.
        let svc_arc = Arc::new(svc);
        let s_worker = Arc::clone(&svc_arc);
        let h_worker = headers.clone();
        let b_worker = body.clone();
        let worker = std::thread::spawn(move || {
            super::dispatch_brc100_request(&s_worker, "POST", "/completeHandCashImport", &h_worker, &b_worker)
        });
        let p_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let prompt_id = loop {
            if let Some(PendingPermissionModal::Action(v)) = current_pending_permission() {
                assert_eq!(v.method, "completeHandCashImport");
                assert_eq!(pending_import_reviews().len(), 1);
                break v.id;
            }
            assert!(std::time::Instant::now() < p_deadline && !worker.is_finished(), "completeHandCashImport review prompt not published");
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert!(resolve_pending_permission(prompt_id, true));
        let ok = worker.join().unwrap();
        assert_eq!(ok.status, 200, "completeHandCashImport: {}", ok.body);
        let receipt: Value = serde_json::from_str(&ok.body).unwrap();
        assert_eq!(receipt["saved"], true);
        let source_id = receipt["sourceId"].as_str().unwrap();
        assert!(crate::legacy_import::get_source_for_active(&svc_arc, source_id).is_some());
        assert!(crate::legacy_import::consume_pending_import_navigation());
        assert_eq!(
            crate::legacy_import::take_pending_import_intent().and_then(|i| i.source_id),
            Some(source_id.to_string())
        );

        // Replay with different ciphertext is rejected (409 IMPORT_ALREADY_USED).
        let tampered_body = json!({
            "id": id,
            "publicKey": sender_pub_b64,
            "iv": BASE64.encode(iv),
            "ciphertext": BASE64.encode([0u8; 32]),
        }).to_string();
        let replay = super::dispatch_brc100_request(&svc_arc, "POST", "/completeHandCashImport", &headers, &tampered_body);
        assert_eq!(replay.status, 409);

        // Identical retry is idempotent (no second prompt).
        let retry = super::dispatch_brc100_request(&svc_arc, "POST", "/completeHandCashImport", &headers, &body);
        assert_eq!(retry.status, 200);
        assert_eq!(serde_json::from_str::<Value>(&retry.body).unwrap()["sourceId"], source_id);

        // Disconnect revokes pending imports.
        revoke_session_grant("https://handcash.io");
        let after_revoke = super::dispatch_brc100_request(&svc_arc, "POST", "/completeHandCashImport", &headers, &body);
        assert_eq!(after_revoke.status, 400);

        svc_arc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn packet_f_import_review_adversarial_deny_revoke_bad_gcm_and_expiry() {
        use std::time::{SystemTime, UNIX_EPOCH};
        let _guard = lock_pending_permissions_for_test();
        revoke_pending_handcash_imports(None);
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("handcash-brc100-pktf-{nanos}"));
        let _ = std::fs::create_dir_all(&dir);
        let svc = Arc::new(AppServices::open_in(dir.clone(), false).unwrap());
        svc.create_vault("pktfuser", "password1234", "main").unwrap();

        let mut headers = HashMap::new();
        headers.insert("origin".into(), "https://handcash.io".into());
        let xprv1 = "xprv9s21ZrQH143K3QTDL4LXw2F7HEK3wJUD2nW2nRk4stbPy6cq3jPPqjiChkVvvNKmPGJxWUtg6LnF5kejMRNNU3TGtRBeJgk33yuGBxrMPHi";
        let xprv2 = "xprv9s21ZrQH143K31xYSDQpPDxsXRTUcvj2iNHm5NUtrGiGG5e2DtALGdso3pGz6ssrdK4PFmM8NSpSBHNqPqm55Qn3LqFtT2emdEXVYsCzC2U";
        let seal_payload = |req: &Value, pt: &str, corrupt_ct: bool| -> String {
            let id = req["id"].as_str().unwrap();
            let ik = req["identityKey"].as_str().unwrap();
            let chain = req["chain"].as_str().unwrap();
            let wpub_b64 = req["publicKey"].as_str().unwrap();
            let exp = req["expiresAt"].as_i64().unwrap();
            let wpub = BASE64.decode(wpub_b64).unwrap();
            let rng = SystemRandom::new();
            let spriv = EphemeralPrivateKey::generate(&ECDH_P256, &rng).unwrap();
            let spub_b64 = BASE64.encode(spriv.compute_public_key().unwrap().as_ref());
            let shared = agreement::agree_ephemeral(spriv, &UnparsedPublicKey::new(&ECDH_P256, &wpub), |m| m.to_vec()).unwrap();
            let ctx = handcash_import_context(id, ik, chain, wpub_b64, exp);
            let hk = Hkdf::<Sha256>::new(Some(id.as_bytes()), &shared);
            let mut aes_key = [0u8; 32];
            hk.expand(ctx.as_bytes(), &mut aes_key).unwrap();
            let mut iv = [0u8; 12];
            rng.fill(&mut iv).unwrap();
            let mut ct = Aes256Gcm::new_from_slice(&aes_key).unwrap().encrypt(Nonce::from_slice(&iv), Payload { msg: pt.as_bytes(), aad: ctx.as_bytes() }).unwrap();
            if corrupt_ct { ct[0] ^= 0xff; }
            json!({ "id": id, "publicKey": spub_b64, "iv": BASE64.encode(iv), "ciphertext": BASE64.encode(&ct) }).to_string()
        };
        let valid_pt = json!({ "cloud": xprv1, "trustholder": xprv2 }).to_string();

        // 1. Bad GCM tag fails closed with zero secret leakage and never opens a prompt.
        let req1: Value = serde_json::from_str(&handle_brc100_request(&svc, "POST", "/beginHandCashImport", &headers, "{}").body).unwrap();
        let bad_gcm = super::dispatch_brc100_request(&svc, "POST", "/completeHandCashImport", &headers, &seal_payload(&req1, &valid_pt, true));
        assert_eq!(bad_gcm.status, 400);
        assert!(!bad_gcm.body.contains(xprv1));
        assert!(!bad_gcm.body.contains(xprv2));
        assert!(crate::legacy_import::list_sources_for_active(&svc).is_empty());

        // 2. User denies review -> 403 IMPORT_REVIEW_DENIED, nothing saved.
        revoke_pending_handcash_imports(None);
        let req2: Value = serde_json::from_str(&handle_brc100_request(&svc, "POST", "/beginHandCashImport", &headers, "{}").body).unwrap();
        let body2 = seal_payload(&req2, &valid_pt, false);
        let s2 = Arc::clone(&svc);
        let h2 = headers.clone();
        let w2 = std::thread::spawn(move || super::dispatch_brc100_request(&s2, "POST", "/completeHandCashImport", &h2, &body2));
        let d2 = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let pid2 = loop {
            if let Some(PendingPermissionModal::Action(v)) = current_pending_permission() { break v.id; }
            assert!(std::time::Instant::now() < d2 && !w2.is_finished(), "packet_f deny prompt not published");
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert!(resolve_pending_permission(pid2, false));
        let denied = w2.join().unwrap();
        assert_eq!(denied.status, 403);
        assert!(denied.body.contains("IMPORT_REVIEW_DENIED"));
        assert!(crate::legacy_import::list_sources_for_active(&svc).is_empty());

        // 3. Disconnect / lock mid-review revokes and wakes prompt immediately with IMPORT_REVIEW_REVOKED.
        revoke_pending_handcash_imports(None);
        let req3: Value = serde_json::from_str(&handle_brc100_request(&svc, "POST", "/beginHandCashImport", &headers, "{}").body).unwrap();
        let body3 = seal_payload(&req3, &valid_pt, false);
        let s3 = Arc::clone(&svc);
        let h3 = headers.clone();
        let w3 = std::thread::spawn(move || super::dispatch_brc100_request(&s3, "POST", "/completeHandCashImport", &h3, &body3));
        let d3 = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Some(PendingPermissionModal::Action(v)) = current_pending_permission() {
                if v.method == "completeHandCashImport" { break; }
            }
            assert!(std::time::Instant::now() < d3 && !w3.is_finished(), "packet_f revoke prompt not published");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        revoke_pending_handcash_imports(Some("https://handcash.io"));
        let revoked = w3.join().unwrap();
        assert_eq!(revoked.status, 403);
        assert!(revoked.body.contains("IMPORT_REVIEW_REVOKED"));
        assert!(crate::legacy_import::list_sources_for_active(&svc).is_empty());

        // 4. Expired TTL fails closed without prompting or saving.
        revoke_pending_handcash_imports(None);
        let req4: Value = serde_json::from_str(&handle_brc100_request(&svc, "POST", "/beginHandCashImport", &headers, "{}").body).unwrap();
        let id4 = req4["id"].as_str().unwrap().to_string();
        let body4 = seal_payload(&req4, &valid_pt, false);
        if let Some(e) = pending_handcash_imports().lock().unwrap().get_mut(&id4) {
            e.expires_at = migration_now_ms() - 1;
        }
        let expired = super::dispatch_brc100_request(&svc, "POST", "/completeHandCashImport", &headers, &body4);
        assert_eq!(expired.status, 400);
        assert!(crate::legacy_import::list_sources_for_active(&svc).is_empty());

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn complete_handcash_import_ignores_profile_fields_and_keeps_keys_only() {
        let _guard = lock_pending_permissions_for_test();
        revoke_pending_handcash_imports(None);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-brc100-import-profile-{nanos}"));
        let _ = std::fs::create_dir_all(&dir);
        let svc = Arc::new(AppServices::open_in(dir.clone(), false).unwrap());
        svc.create_vault("migprof", "password1234", "main").unwrap();
        let summary = svc.current_session_summary().unwrap();

        let mut headers = HashMap::new();
        headers.insert("origin".into(), "https://handcash.io".into());
        let req: Value = serde_json::from_str(
            &handle_brc100_request(&svc, "POST", "/beginHandCashImport", &headers, "{}").body,
        )
        .unwrap();
        let id = req["id"].as_str().unwrap().to_string();
        let ik = req["identityKey"].as_str().unwrap().to_string();
        let chain = req["chain"].as_str().unwrap().to_string();
        let wallet_pub_b64 = req["publicKey"].as_str().unwrap().to_string();
        let expires_at = req["expiresAt"].as_i64().unwrap();
        let wallet_pub = BASE64.decode(&wallet_pub_b64).unwrap();

        let tiny_png: Vec<u8> = vec![
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        let avatar_data_url = format!("data:image/png;base64,{}", BASE64.encode(&tiny_png));
        let xprv1 = "xprv9s21ZrQH143K3QTDL4LXw2F7HEK3wJUD2nW2nRk4stbPy6cq3jPPqjiChkVvvNKmPGJxWUtg6LnF5kejMRNNU3TGtRBeJgk33yuGBxrMPHi";
        let xprv2 = "xprv9s21ZrQH143K31xYSDQpPDxsXRTUcvj2iNHm5NUtrGiGG5e2DtALGdso3pGz6ssrdK4PFmM8NSpSBHNqPqm55Qn3LqFtT2emdEXVYsCzC2U";
        let plaintext = json!({
            "cloud": xprv1,
            "trustholder": xprv2,
            "displayName": "Migrated Alice",
            "avatarDataUrl": avatar_data_url,
        })
        .to_string();

        let rng = SystemRandom::new();
        let sender_priv = EphemeralPrivateKey::generate(&ECDH_P256, &rng).unwrap();
        let sender_pub_b64 = BASE64.encode(sender_priv.compute_public_key().unwrap().as_ref());
        let shared = agreement::agree_ephemeral(
            sender_priv,
            &UnparsedPublicKey::new(&ECDH_P256, &wallet_pub),
            |m| m.to_vec(),
        )
        .unwrap();
        let ctx = handcash_import_context(&id, &ik, &chain, &wallet_pub_b64, expires_at);
        let hk = Hkdf::<Sha256>::new(Some(id.as_bytes()), &shared);
        let mut aes_key = [0u8; 32];
        hk.expand(ctx.as_bytes(), &mut aes_key).unwrap();
        let mut iv = [0u8; 12];
        rng.fill(&mut iv).unwrap();
        let ct = Aes256Gcm::new_from_slice(&aes_key)
            .unwrap()
            .encrypt(
                Nonce::from_slice(&iv),
                Payload { msg: plaintext.as_bytes(), aad: ctx.as_bytes() },
            )
            .unwrap();
        let body = json!({
            "id": id,
            "publicKey": sender_pub_b64,
            "iv": BASE64.encode(iv),
            "ciphertext": BASE64.encode(&ct),
        })
        .to_string();

        let s_worker = Arc::clone(&svc);
        let h_worker = headers.clone();
        let worker = std::thread::spawn(move || {
            super::dispatch_brc100_request(&s_worker, "POST", "/completeHandCashImport", &h_worker, &body)
        });
        let p_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let pid = loop {
            if let Some(PendingPermissionModal::Action(v)) = current_pending_permission() {
                if v.method == "completeHandCashImport" { break v.id; }
            }
            assert!(std::time::Instant::now() < p_deadline && !worker.is_finished(), "completeHandCashImport profile prompt not published");
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert!(resolve_pending_permission(pid, true));
        let ok = worker.join().unwrap();
        assert_eq!(ok.status, 200, "{}", ok.body);

        assert!(svc.identity_profile_for(&summary.chain, &summary.identity_key).is_none());
        assert!(read_claimed_cloud_handle(&svc, &summary).is_none());

        revoke_pending_handcash_imports(None);
        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn compact_sig_hex_to_der(sig_hex: &str) -> Vec<u8> {
        let raw = decode_hex(sig_hex).unwrap();
        assert_eq!(raw.len(), 64);
        let encode_int = |slice: &[u8]| -> Vec<u8> {
            let mut i = 0;
            while i + 1 < slice.len() && slice[i] == 0 {
                i += 1;
            }
            let trimmed = &slice[i..];
            let mut out = Vec::with_capacity(trimmed.len() + 1);
            if trimmed[0] & 0x80 != 0 {
                out.push(0x00);
            }
            out.extend_from_slice(trimmed);
            out
        };
        let r = encode_int(&raw[..32]);
        let s = encode_int(&raw[32..]);
        let mut body = Vec::with_capacity(r.len() + s.len() + 4);
        body.push(0x02);
        body.push(r.len() as u8);
        body.extend_from_slice(&r);
        body.push(0x02);
        body.push(s.len() as u8);
        body.extend_from_slice(&s);
        let mut der = Vec::with_capacity(body.len() + 2);
        der.push(0x30);
        der.push(body.len() as u8);
        der.extend_from_slice(&body);
        der
    }

    fn sign_test_handle_cert(
        certifier_sk: &SecretKeyBytes,
        handle: &str,
        domain: &str,
        subject: &str,
    ) -> Value {
        let certifier_pub = certifier_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let serial_bytes: Vec<u8> = (0u8..32).map(|i| i.wrapping_mul(7).wrapping_add(handle.len() as u8)).collect();
        let serial_b64 = BASE64.encode(&serial_bytes);
        let mut cert = json!({
            "type": BRC169_HANDLE_CERT_TYPE,
            "serialNumber": serial_b64,
            "subject": subject.to_ascii_lowercase(),
            "certifier": certifier_pub,
            "revocationOutpoint": format!("{}.0", "00".repeat(32)),
            "fields": {
                "domain": BASE64.encode(domain.as_bytes()),
                "handle": BASE64.encode(handle.as_bytes()),
            },
        });
        let preimage = serialize_brc52_certificate_preimage(&cert).unwrap();
        let certifier_deriver = KeyDeriver::new(certifier_sk.clone());
        let key_id = format!("{BRC169_HANDLE_CERT_TYPE} {serial_b64}");
        let sig_der = certifier_deriver
            .create_signature((2, "certificate signature"), &key_id, Counterparty::Anyone, Some(&preimage), None)
            .unwrap();
        cert.as_object_mut().unwrap().insert("signature".into(), json!(encode_hex(&sig_der)));
        cert
    }

    #[test]
    fn brc169_appendix_a3_certificate_verifies_and_rejects_every_forgery() {
        let test_certifier_pub = "0371f0ec5992a9d38e09fe528e367890969c66eaebdb01b4d35a2fc0d61251b3f9";
        let a3 = json!({
            "type": "XgCFdUfxEcI+3xtDjsIuSAjMl5EwzCUjsQc45ds1lC8=",
            "serialNumber": "JMNxKTvlkhOO88EJZRgnpTKL78dC1XwxQ9REUysjy08=",
            "subject": "0359c5f3bfe249f6c0ca99d0e9cc1517da51a511f3d04f18e47a5d7ae55f04008c",
            "certifier": test_certifier_pub,
            "revocationOutpoint": "2b09f724127b5213ead87842deade00ef6cb1a834c951d1612e162f5891fb3cb.0",
            "fields": { "domain": "bGt1cC5uZXQ=", "handle": "ZGVnZ2Vu" },
            "signature": "30450221008becb25058954be7cf6f8c46d3a0411a85a9aed55ef90466651fc75374e2bdcf02205a232796a1c2dd0bd7096428a5e6fb766eee404f441a93a261986486ba3b553c",
        });
        let subject = a3["subject"].as_str().unwrap();
        assert!(matches!(
            verify_handle_certificate(&a3, "deggen", "lkup.net", subject, Some(test_certifier_pub)),
            HandleCertificateVerdict::Verified(_)
        ));
        assert_eq!(
            verify_handle_certificate(&Value::Null, "deggen", "lkup.net", subject, Some(test_certifier_pub)),
            HandleCertificateVerdict::Refused("missing")
        );
        let mut dev = a3.clone();
        dev["_dev"] = json!(true);
        assert_eq!(
            verify_handle_certificate(&dev, "deggen", "lkup.net", subject, Some(test_certifier_pub)),
            HandleCertificateVerdict::Refused("placeholder")
        );
        let mut bad_type = a3.clone();
        bad_type["type"] = json!("AAAA");
        assert_eq!(
            verify_handle_certificate(&bad_type, "deggen", "lkup.net", subject, Some(test_certifier_pub)),
            HandleCertificateVerdict::Refused("wrong-type")
        );
        assert_eq!(
            verify_handle_certificate(&a3, "deggen", "lkup.net", subject, None),
            HandleCertificateVerdict::Refused("unknown-domain")
        );
        assert_eq!(
            verify_handle_certificate(&a3, "deggen", "lkup.net", subject, Some(HOME_HANDLE_CERTIFIER_PUB)),
            HandleCertificateVerdict::Refused("wrong-certifier")
        );
        assert_eq!(
            verify_handle_certificate(&a3, "deggen", "lkup.net", &format!("02{}", "11".repeat(32)), Some(test_certifier_pub)),
            HandleCertificateVerdict::Refused("subject-mismatch")
        );
        assert_eq!(
            verify_handle_certificate(&a3, "deggen2", "lkup.net", subject, Some(test_certifier_pub)),
            HandleCertificateVerdict::Refused("field-mismatch")
        );
        let mut tampered = a3.clone();
        tampered["fields"]["handle"] = json!("ZGVnZ2VuMg==");
        assert_eq!(
            verify_handle_certificate(&tampered, "deggen2", "lkup.net", subject, Some(test_certifier_pub)),
            HandleCertificateVerdict::Refused("bad-signature")
        );
    }

    #[test]
    fn create_admin_identity_proof_enforces_origin_challenge_and_verifiable_signature() {
        let _perm_lock = lock_pending_permissions_for_test();
        use std::time::{SystemTime, UNIX_EPOCH};
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-brc100-admin-proof-{nanos}"));
        let _ = std::fs::create_dir_all(&dir);
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        svc.create_vault("opsadmin", "password1234", "main").unwrap();
        let summary = svc.current_session_summary().unwrap();

        let now = crate::state::now_ms();
        let make_challenge = |origin: &str, issued: i64, expires: i64| {
            json!({
                "domain": "handcash-ops-login",
                "version": 1,
                "origin": origin,
                "issuedAt": issued,
                "expiresAt": expires,
                "purpose": "Sign in to HandCash transaction operations",
            })
            .to_string()
        };
        let cid = "a".repeat(32);
        let valid_body = json!({
            "challengeId": cid,
            "challenge": make_challenge("https://handcash.io", now - 1000, now + 60_000),
        })
        .to_string();

        // 1. Foreign origin refused before prompting
        let mut evil_headers = HashMap::new();
        evil_headers.insert("origin".into(), "https://evil.example".into());
        let denied = handle_brc100_request(&svc, "POST", "/createAdminIdentityProof", &evil_headers, &valid_body);
        assert_eq!(denied.status, 403);
        assert!(denied.body.contains("ADMIN_PROOF_ORIGIN_DENIED"));

        // 2. Localhost refused without Lab, allowed with Lab
        let mut local_headers = HashMap::new();
        local_headers.insert("origin".into(), "http://localhost:5173".into());
        let local_body = json!({
            "challengeId": "b".repeat(32),
            "challenge": make_challenge("http://localhost:5173", now - 1000, now + 60_000),
        })
        .to_string();
        assert_eq!(handle_brc100_request(&svc, "POST", "/createAdminIdentityProof", &local_headers, &local_body).status, 403);
        svc.set_lab_enabled(LabFeature::LocalHandCashHosts, true);
        assert_eq!(handle_brc100_request(&svc, "POST", "/createAdminIdentityProof", &local_headers, &local_body).status, 200);

        // 3. Expired challenge and >5min window rejected
        let mut hc_headers = HashMap::new();
        hc_headers.insert("origin".into(), "https://handcash.io".into());
        let expired_body = json!({
            "challengeId": "c".repeat(32),
            "challenge": make_challenge("https://handcash.io", now - 60_000, now - 1),
        })
        .to_string();
        assert_eq!(handle_brc100_request(&svc, "POST", "/createAdminIdentityProof", &hc_headers, &expired_body).status, 400);
        let long_body = json!({
            "challengeId": "d".repeat(32),
            "challenge": make_challenge("https://handcash.io", now, now + 6 * 60_000),
        })
        .to_string();
        assert_eq!(handle_brc100_request(&svc, "POST", "/createAdminIdentityProof", &hc_headers, &long_body).status, 400);

        // 4. Valid handcash.io challenge returns verifiable compact ECDSA signature
        let ok = handle_brc100_request(&svc, "POST", "/createAdminIdentityProof", &hc_headers, &valid_body);
        assert_eq!(ok.status, 200, "admin proof: {}", ok.body);
        let out: Value = serde_json::from_str(&ok.body).unwrap();
        let ik = out["identityKey"].as_str().unwrap();
        let sig_hex = out["signature"].as_str().unwrap();
        assert_eq!(ik, summary.identity_key.to_ascii_lowercase());
        assert_eq!(sig_hex.len(), 128);
        let challenge_str = serde_json::from_str::<Value>(&valid_body).unwrap()["challenge"].as_str().unwrap().to_string();
        let pub_bytes = decode_hex(ik).unwrap();
        let der = compact_sig_hex_to_der(sig_hex);
        assert!(verify_ecdsa_der(&pub_bytes, &sha256(challenge_str.as_bytes()), &der).unwrap());

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_admin_request_signature_enforces_origin_scope_path_and_verifies_round_trip() {
        let _perm_lock = lock_pending_permissions_for_test();
        use std::time::{SystemTime, UNIX_EPOCH};
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-brc100-admin-req-sig-{nanos}"));
        let _ = std::fs::create_dir_all(&dir);
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        svc.create_vault("opsadmin", "password1234", "main").unwrap();
        let summary = svc.current_session_summary().unwrap();

        assert!(sensitive_method("createAdminRequestSignature"));
        assert!(is_holding_guarded_method("createAdminRequestSignature"));

        let now = crate::state::now_ms();
        let list_req = json!({
            "method": "GET",
            "url": "https://brc-cloud.bcryderman.workers.dev/v1/admin/tickets?status=open&limit=20",
            "timestamp": now,
        })
        .to_string();

        // 1. Foreign origin refused before prompting
        let mut evil_headers = HashMap::new();
        evil_headers.insert("origin".into(), "https://evil.example".into());
        let denied = handle_brc100_request(&svc, "POST", "/createAdminRequestSignature", &evil_headers, &list_req);
        assert_eq!(denied.status, 403);
        assert!(denied.body.contains("ADMIN_REQUEST_ORIGIN_DENIED"));

        // 2. Localhost refused without Lab, allowed with Lab
        let mut local_headers = HashMap::new();
        local_headers.insert("origin".into(), "http://localhost:5173".into());
        assert_eq!(
            handle_brc100_request(&svc, "POST", "/createAdminRequestSignature", &local_headers, &list_req).status,
            403
        );
        svc.set_lab_enabled(LabFeature::LocalHandCashHosts, true);
        assert_eq!(
            handle_brc100_request(&svc, "POST", "/createAdminRequestSignature", &local_headers, &list_req).status,
            200
        );

        // 3. Reject non-admin scope, non-/v1/admin/ path, traversal, foreign URL host, bad method, stale timestamp, oversized body
        let mut hc_headers = HashMap::new();
        hc_headers.insert("origin".into(), "https://handcash.io".into());
        for (bad_body, expected_code) in [
            (json!({ "scope": "history", "method": "GET", "path": "/v1/admin/tickets" }), "INVALID_REQUEST_SCOPE"),
            (json!({ "method": "GET", "path": "/v1/wallets/abc" }), "INVALID_ADMIN_REQUEST_PATH"),
            (json!({ "method": "GET", "path": "/v1/admin/../history" }), "INVALID_ADMIN_REQUEST_PATH"),
            (json!({ "method": "GET", "url": "https://evil.example/v1/admin/tickets" }), "INVALID_ADMIN_REQUEST_URL"),
            (json!({ "method": "GET", "url": "http://brc-cloud.bcryderman.workers.dev/v1/admin/tickets" }), "INVALID_ADMIN_REQUEST_URL"),
            (json!({ "method": "TRACE", "path": "/v1/admin/tickets" }), "INVALID_PARAM"),
            (json!({ "method": "GET", "path": "/v1/admin/tickets", "timestamp": now - 6 * 60_000 }), "INVALID_TIMESTAMP"),
            (json!({ "method": "POST", "path": "/v1/admin/tickets/T-1/reply", "body": "x".repeat(1_048_577) }), "BODY_TOO_LARGE"),
        ] {
            let res = handle_brc100_request(&svc, "POST", "/createAdminRequestSignature", &hc_headers, &bad_body.to_string());
            assert_eq!(res.status, 400, "expected 400 for {bad_body}, got {}", res.body);
            assert!(res.body.contains(expected_code), "expected {expected_code} in {}", res.body);
        }

        // 4. Valid GET /v1/admin/tickets?status=open&limit=20 (via url) verifies against HandCash-request-v1
        let ok_get = handle_brc100_request(&svc, "POST", "/createAdminRequestSignature", &hc_headers, &list_req);
        assert_eq!(ok_get.status, 200, "get sig: {}", ok_get.body);
        let out_get: Value = serde_json::from_str(&ok_get.body).unwrap();
        let ik = out_get["identityKey"].as_str().unwrap();
        let nonce = out_get["nonce"].as_str().unwrap();
        let sig_hex = out_get["signature"].as_str().unwrap();
        let ts = out_get["timestamp"].as_i64().unwrap();
        assert_eq!(ik, summary.identity_key.to_ascii_lowercase());
        assert_eq!(nonce.len(), 32);
        assert!(nonce.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        assert_eq!(sig_hex.len(), 128);
        assert_eq!(out_get["path"].as_str().unwrap(), "/v1/admin/tickets?status=open&limit=20");
        assert_eq!(out_get["headers"]["X-HandCash-Identity"].as_str().unwrap(), ik);
        assert_eq!(out_get["headers"]["X-HandCash-Timestamp"].as_str().unwrap(), ts.to_string());
        assert_eq!(out_get["headers"]["X-HandCash-Nonce"].as_str().unwrap(), nonce);
        assert_eq!(out_get["headers"]["X-HandCash-Request-Signature"].as_str().unwrap(), sig_hex);
        assert!(crate::native_services::verify_identity_request_signature(
            ik,
            "admin",
            "GET",
            "https://brc-cloud.bcryderman.workers.dev/v1/admin/tickets?status=open&limit=20",
            "",
            b"",
            ts,
            nonce,
            "",
            "",
            "",
            "",
            sig_hex,
        ));

        // 5. handcash.io/services proxy URL strips /services before signing
        let proxy_req = json!({
            "method": "GET",
            "url": "https://handcash.io/services/v1/admin/tickets/T-12345678",
            "timestamp": now,
        })
        .to_string();
        let ok_proxy = handle_brc100_request(&svc, "POST", "/createAdminRequestSignature", &hc_headers, &proxy_req);
        assert_eq!(ok_proxy.status, 200, "proxy sig: {}", ok_proxy.body);
        let out_proxy: Value = serde_json::from_str(&ok_proxy.body).unwrap();
        assert_eq!(out_proxy["path"].as_str().unwrap(), "/v1/admin/tickets/T-12345678");
        assert!(crate::native_services::verify_identity_request_signature(
            out_proxy["identityKey"].as_str().unwrap(),
            "admin",
            "GET",
            "https://brc-cloud.bcryderman.workers.dev/v1/admin/tickets/T-12345678",
            "",
            b"",
            out_proxy["timestamp"].as_i64().unwrap(),
            out_proxy["nonce"].as_str().unwrap(),
            "",
            "",
            "",
            "",
            out_proxy["signature"].as_str().unwrap(),
        ));

        // 6. Valid POST reply with JSON body and Content-Type via path verifies against BRC-CLOUD preimage
        let raw_reply_body = r#"{"message":"Reply text"}"#;
        let post_req = json!({
            "scope": "admin",
            "method": "POST",
            "path": "/v1/admin/tickets/T-12345678/reply",
            "contentType": "application/json",
            "body": raw_reply_body,
            "timestamp": now,
        })
        .to_string();
        let ok_post = handle_brc100_request(&svc, "POST", "/createAdminRequestSignature", &hc_headers, &post_req);
        assert_eq!(ok_post.status, 200, "post sig: {}", ok_post.body);
        let out_post: Value = serde_json::from_str(&ok_post.body).unwrap();
        assert!(crate::native_services::verify_identity_request_signature(
            out_post["identityKey"].as_str().unwrap(),
            "admin",
            "POST",
            "https://brc-cloud.bcryderman.workers.dev/v1/admin/tickets/T-12345678/reply",
            "application/json",
            raw_reply_body.as_bytes(),
            out_post["timestamp"].as_i64().unwrap(),
            out_post["nonce"].as_str().unwrap(),
            "",
            "",
            "",
            "",
            out_post["signature"].as_str().unwrap(),
        ));

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn claim_get_clear_cloud_handle_and_issue_handle_round_trip() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::time::{SystemTime, UNIX_EPOCH};
        let _guard = lock_pending_permissions_for_test();
        revoke_handle_issue_grants(None);

        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-brc100-handles-{nanos}"));
        let _ = std::fs::create_dir_all(&dir);
        let svc = Arc::new(AppServices::open_in(dir.clone(), false).unwrap());
        svc.create_vault("handleuser", "password1234", "main").unwrap();
        let summary = svc.current_session_summary().unwrap();
        let deriver = svc.session.lock().unwrap().as_ref().unwrap().deriver.clone();

        // Origin gates: claim/clear restricted to HandCash hosts; getClaimedCloudHandle is silent and open.
        assert!(!sensitive_method("getClaimedCloudHandle"));
        assert!(sensitive_method("claimCloudHandle"));
        assert!(sensitive_method("clearClaimedCloudHandle"));
        assert!(sensitive_method("issueHandle"));
        assert!(sensitive_method("createAdminIdentityProof"));

        let mut foreign_headers = HashMap::new();
        foreign_headers.insert("origin".into(), "https://freeradio.bsvb.net".into());
        assert_eq!(handle_brc100_request(&svc, "POST", "/claimCloudHandle", &foreign_headers, "{\"handle\":\"alice\"}").status, 403);
        assert_eq!(handle_brc100_request(&svc, "POST", "/clearClaimedCloudHandle", &foreign_headers, "{}").status, 403);
        let empty_get = handle_brc100_request(&svc, "POST", "/getClaimedCloudHandle", &foreign_headers, "{}");
        assert_eq!(empty_get.status, 200);
        assert_eq!(empty_get.body, "null");

        // Spin up mock BRC-CLOUD server signing real BRC-169 certificates.
        let certifier_sk = SecretKeyBytes::from_hex("2641016ccb8e5602f53467fd6a8d91e2c58d44b8f727bd843da3f5f71e79e4c8").unwrap();
        let certifier_pub = certifier_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let subject_ik = summary.identity_key.to_ascii_lowercase();
        let alice_cert = sign_test_handle_cert(&certifier_sk, "alice", HOME_HANDLE_DOMAIN, &subject_ik);
        let alignity_cert = sign_test_handle_cert(&certifier_sk, "alignity", HOME_HANDLE_DOMAIN, &subject_ik);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let ik_srv = subject_ik.clone();
        let alice_cert_srv = alice_cert.clone();
        let alignity_cert_srv = alignity_cert.clone();
        let server = std::thread::spawn(move || {
            let mut resolve_hits = 0usize;
            for _ in 0..8 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let path = first_line.split_whitespace().nth(1).unwrap_or("");
                let body_part = req.split("\r\n\r\n").nth(1).unwrap_or("");
                let (status, body) = if path == "/v1/claim/challenge" {
                    ("200 OK", json!({ "challenge": "nonce-123456" }).to_string())
                } else if path == "/v1/claim" {
                    // Verify signed HandCash-request-v1 headers are present.
                    assert!(req.to_ascii_lowercase().contains("x-handcash-request-signature:"));
                    let parsed: Value = serde_json::from_str(body_part).unwrap_or(Value::Null);
                    let h = parsed["handle"].as_str().unwrap_or("alice");
                    if h == "taken" {
                        ("409 Conflict", json!({ "error": { "code": "handle-taken" } }).to_string())
                    } else if h == "alignity" {
                        ("200 OK", json!({
                            "handle": "alignity",
                            "domain": HOME_HANDLE_DOMAIN,
                            "identityKey": ik_srv,
                            "display": format!("@alignity@{HOME_HANDLE_DOMAIN}"),
                            "certificate": alignity_cert_srv,
                        }).to_string())
                    } else {
                        ("200 OK", json!({
                            "handle": "alice",
                            "domain": HOME_HANDLE_DOMAIN,
                            "identityKey": ik_srv,
                            "display": format!("@alice@{HOME_HANDLE_DOMAIN}"),
                            "certificate": alice_cert_srv,
                        }).to_string())
                    }
                } else if path.starts_with("/.well-known/metanet-handles/resolve?handle=alice") {
                    resolve_hits += 1;
                    if resolve_hits == 1 {
                        ("200 OK", json!({
                            "handle": "alice",
                            "domain": HOME_HANDLE_DOMAIN,
                            "identityKey": ik_srv,
                            "certificate": alice_cert_srv,
                        }).to_string())
                    } else {
                        ("404 Not Found", "{}".to_string())
                    }
                } else {
                    ("404 Not Found", "{}".to_string())
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let base = format!("http://{addr}");
        // 1. claimCloudHandle succeeds and persists verified certificate
        let claimed = claim_cloud_handle_with_base(&svc, &summary, &deriver, &json!({ "handle": "$Alice" }), &base, &certifier_pub);
        assert_eq!(claimed.status, 200, "claim: {}", claimed.body);
        let cval: Value = serde_json::from_str(&claimed.body).unwrap();
        assert_eq!(cval["handle"], "alice");
        assert_eq!(cval["identityKey"], subject_ik);
        assert!(read_claimed_cloud_handle(&svc, &summary).is_some());

        // 2. getClaimedCloudHandle verifies live 200 and clears on 404
        let verified = get_claimed_cloud_handle_verified_with_base(&svc, &summary, &base, &certifier_pub);
        assert_eq!(verified.status, 200);
        assert_eq!(serde_json::from_str::<Value>(&verified.body).unwrap()["handle"], "alice");
        let revoked_live = get_claimed_cloud_handle_verified_with_base(&svc, &summary, &base, &certifier_pub);
        assert_eq!(revoked_live.status, 200);
        assert_eq!(revoked_live.body, "null");
        assert!(read_claimed_cloud_handle(&svc, &summary).is_none());

        // 3. issueHandle wrong key fails 403 before prompting
        let wrong_key = issue_handle_certificate_with_base(
            &svc,
            "https://apps.alignity.test",
            &summary,
            &deriver,
            &json!({ "handle": "alignity", "identityKey": format!("02{}", "99".repeat(32)) }),
            &base,
            &certifier_pub,
        );
        assert_eq!(wrong_key.status, 403);
        assert!(wrong_key.body.contains("HANDLE_ISSUE_WRONG_KEY"));

        // 4. issueHandle approved -> returns certificate & single-use grant is spent
        let svc_w = Arc::clone(&svc);
        let sum_w = summary.clone();
        let der_w = deriver.clone();
        let base_w = base.clone();
        let cp_w = certifier_pub.clone();
        let ik_w = subject_ik.clone();
        let worker = std::thread::spawn(move || {
            issue_handle_certificate_with_base(
                &svc_w,
                "https://apps.alignity.test",
                &sum_w,
                &der_w,
                &json!({ "handle": "alignity", "identityKey": ik_w }),
                &base_w,
                &cp_w,
            )
        });
        let p_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let pid = loop {
            if let Some(PendingPermissionModal::Action(v)) = current_pending_permission() {
                if v.method == "issueHandle" {
                    assert_eq!(v.summary, format!("Bind @alignity@{HOME_HANDLE_DOMAIN} to your identity key"));
                    break v.id;
                }
            }
            assert!(std::time::Instant::now() < p_deadline && !worker.is_finished(), "issueHandle prompt not published");
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert!(resolve_pending_permission(pid, true));
        let issued = worker.join().unwrap();
        assert_eq!(issued.status, 200, "issueHandle: {}", issued.body);
        let ival: Value = serde_json::from_str(&issued.body).unwrap();
        assert_eq!(ival["handle"], "alignity");
        assert_eq!(ival["domain"], HOME_HANDLE_DOMAIN);
        assert!(list_handle_issue_grants(crate::state::now_ms()).is_empty());

        // 5. issueHandle maps handle-taken -> 409 HANDLE_ISSUE_TAKEN
        let svc_w2 = Arc::clone(&svc);
        let sum_w2 = summary.clone();
        let der_w2 = deriver.clone();
        let base_w2 = base.clone();
        let cp_w2 = certifier_pub.clone();
        let ik_w2 = subject_ik.clone();
        let worker2 = std::thread::spawn(move || {
            issue_handle_certificate_with_base(
                &svc_w2,
                "https://apps.alignity.test",
                &sum_w2,
                &der_w2,
                &json!({ "handle": "taken", "identityKey": ik_w2 }),
                &base_w2,
                &cp_w2,
            )
        });
        let p2_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let pid2 = loop {
            if let Some(PendingPermissionModal::Action(v)) = current_pending_permission() {
                if v.method == "issueHandle" { break v.id; }
            }
            assert!(std::time::Instant::now() < p2_deadline && !worker2.is_finished(), "issueHandle taken prompt not published");
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert!(resolve_pending_permission(pid2, true));
        let taken = worker2.join().unwrap();
        assert_eq!(taken.status, 409);
        assert!(taken.body.contains("HANDLE_ISSUE_TAKEN"));

        // 6. clearClaimedCloudHandle removes persisted state
        let cleared = clear_claimed_cloud_handle(&svc, &summary);
        assert_eq!(cleared.status, 200);
        assert!(read_claimed_cloud_handle(&svc, &summary).is_none());

        server.join().unwrap();
        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn brc100_claim_cloud_handle_legacy_proof_and_guards() {
        let _perm_lock = lock_pending_permissions_for_test();
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-brc100-legacy-claim-{nanos}"));
        let _ = std::fs::create_dir_all(&dir);
        let svc = Arc::new(AppServices::open_in(dir.clone(), false).unwrap());
        svc.create_vault("legacyuser", "password1234", "main").unwrap();
        let summary = svc.current_session_summary().unwrap();
        let deriver = svc.session.lock().unwrap().as_ref().unwrap().deriver.clone();
        let subject_ik = summary.identity_key.to_ascii_lowercase();
        let certifier_sk = SecretKeyBytes::from_hex("2641016ccb8e5602f53467fd6a8d91e2c58d44b8f727bd843da3f5f71e79e4c8").unwrap();
        let certifier_pub = certifier_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let alice_cert = sign_test_handle_cert(&certifier_sk, "alice", HOME_HANDLE_DOMAIN, &subject_ik);

        let challenge = "a".repeat(64);
        let legacy_proof = "b".repeat(128);

        // 1. Fail-closed validation before any network call.
        let no_ch = claim_cloud_handle_with_base(&svc, &summary, &deriver, &json!({ "handle": "alice", "legacyProof": legacy_proof }), "http://127.0.0.1:1", &certifier_pub);
        assert_eq!(no_ch.status, 400);
        assert_eq!(serde_json::from_str::<Value>(&no_ch.body).unwrap()["code"], "challenge-required");

        let bad_lp = claim_cloud_handle_with_base(&svc, &summary, &deriver, &json!({ "handle": "alice", "challenge": challenge, "legacyProof": "not-hex" }), "http://127.0.0.1:1", &certifier_pub);
        assert_eq!(bad_lp.status, 400);
        assert_eq!(serde_json::from_str::<Value>(&bad_lp.body).unwrap()["code"], "legacy-proof-malformed");

        let bad_ch = claim_cloud_handle_with_base(&svc, &summary, &deriver, &json!({ "handle": "alice", "challenge": "short" }), "http://127.0.0.1:1", &certifier_pub);
        assert_eq!(bad_ch.status, 400);
        assert_eq!(serde_json::from_str::<Value>(&bad_ch.body).unwrap()["code"], "challenge-invalid");

        let wrong_ik = claim_cloud_handle_with_base(&svc, &summary, &deriver, &json!({ "handle": "alice", "expectedIdentityKey": format!("02{}", "99".repeat(32)) }), "http://127.0.0.1:1", &certifier_pub);
        assert_eq!(wrong_ik.status, 409);
        assert_eq!(serde_json::from_str::<Value>(&wrong_ik.body).unwrap()["code"], "IDENTITY_MISMATCH");

        let bad_ik = claim_cloud_handle_with_base(&svc, &summary, &deriver, &json!({ "handle": "alice", "expectedIdentityKey": "bad" }), "http://127.0.0.1:1", &certifier_pub);
        assert_eq!(bad_ik.status, 400);
        assert_eq!(serde_json::from_str::<Value>(&bad_ik.body).unwrap()["code"], "malformed-identity-key");

        // 2. Reuses supplied challenge (skips /v1/claim/challenge), forwards legacyProof, and preserves error code+reason.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let ik_srv = subject_ik.clone();
        let ch_srv = challenge.clone();
        let lp_srv = legacy_proof.clone();
        let cert_srv = alice_cert.clone();
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut req_bytes = Vec::new();
                let mut chunk = [0u8; 4096];
                let mut expected_total: Option<usize> = None;
                loop {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 { break; }
                    req_bytes.extend_from_slice(&chunk[..n]);
                    if expected_total.is_none() {
                        if let Some(pos) = req_bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                            let hdrs = String::from_utf8_lossy(&req_bytes[..pos]);
                            let cl = hdrs.lines().find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.eq_ignore_ascii_case("content-length").then(|| v.trim().parse::<usize>().ok())?
                            }).unwrap_or(0);
                            expected_total = Some(pos + 4 + cl);
                        }
                    }
                    if expected_total.is_some_and(|tot| req_bytes.len() >= tot) { break; }
                }
                let req = String::from_utf8_lossy(&req_bytes);
                let first_line = req.lines().next().unwrap_or("");
                let path = first_line.split_whitespace().nth(1).unwrap_or("");
                let body_part = req.split("\r\n\r\n").nth(1).unwrap_or("");
                assert_eq!(path, "/v1/claim", "must not call /v1/claim/challenge when challenge is supplied");
                assert!(req.to_ascii_lowercase().contains("x-handcash-request-signature:"));
                let parsed: Value = serde_json::from_str(body_part).unwrap();
                assert_eq!(parsed["challenge"], ch_srv);
                assert_eq!(parsed["legacyProof"], lp_srv);
                let (status, body) = if parsed["handle"] == "reserved" {
                    ("409 Conflict", json!({ "error": { "code": "handle-reserved", "reason": "legacy-mongo" } }).to_string())
                } else {
                    ("200 OK", json!({
                        "handle": "alice",
                        "domain": HOME_HANDLE_DOMAIN,
                        "identityKey": ik_srv,
                        "display": format!("@alice@{HOME_HANDLE_DOMAIN}"),
                        "certificate": cert_srv,
                    }).to_string())
                };
                let resp = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let base = format!("http://{addr}");
        let ok = claim_cloud_handle_with_base(&svc, &summary, &deriver, &json!({
            "handle": "$Alice",
            "challenge": challenge.to_ascii_uppercase(),
            "legacyProof": legacy_proof.to_ascii_uppercase(),
            "expectedIdentityKey": subject_ik.to_ascii_uppercase(),
        }), &base, &certifier_pub);
        assert_eq!(ok.status, 200, "legacy claim: {}", ok.body);
        assert_eq!(serde_json::from_str::<Value>(&ok.body).unwrap()["handle"], "alice");

        let reserved = claim_cloud_handle_with_base(&svc, &summary, &deriver, &json!({
            "handle": "reserved",
            "challenge": challenge,
            "legacyProof": legacy_proof,
        }), &base, &certifier_pub);
        assert_eq!(reserved.status, 409);
        let rval: Value = serde_json::from_str(&reserved.body).unwrap();
        assert_eq!(rval["code"], "handle-reserved");
        assert_eq!(rval["reason"], "legacy-mongo");

        server.join().unwrap();
        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn claimed_handle_iptnft_is_verified_persisted_and_preserved_without_ef_blobs() {
        let _perm_lock = lock_pending_permissions_for_test();
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-brc100-iptnft-{nanos}"));
        let _ = std::fs::create_dir_all(&dir);
        let svc = Arc::new(AppServices::open_in(dir.clone(), false).unwrap());
        svc.create_vault("iptuser", "password1234", "main").unwrap();
        let summary = svc.current_session_summary().unwrap();
        let deriver = svc.session.lock().unwrap().as_ref().unwrap().deriver.clone();
        let subject_ik = summary.identity_key.to_ascii_lowercase();
        let certifier_sk = SecretKeyBytes::from_hex(
            "2641016ccb8e5602f53467fd6a8d91e2c58d44b8f727bd843da3f5f71e79e4c8",
        )
        .unwrap();
        let certifier_pub = certifier_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let alice_cert =
            sign_test_handle_cert(&certifier_sk, "alice", HOME_HANDLE_DOMAIN, &subject_ik);

        let txid_1 = "11".repeat(32);
        let txid_2 = "22".repeat(32);
        let txid_3 = "33".repeat(32);
        let deploy_op = format!("{}_0", "aa".repeat(32));
        let beacon_1 = format!("{}_0", "bb".repeat(32));
        let beacon_2 = format!("{}_0", "cc".repeat(32));
        let asset_id = format!("{}_0", "aa".repeat(32));
        let issuer_ik = format!("02{}", "dd".repeat(32));
        let binding = |tip_txid: &str, beacon: &str| {
            json!({
                "version": 1,
                "profile": "iptnft",
                "handle": "alice",
                "domain": HOME_HANDLE_DOMAIN,
                "identityKey": subject_ik,
                "assetId": asset_id,
                "deployOutpoint": deploy_op,
                "tipOutpoint": format!("{tip_txid}_0"),
                "beaconOutpoint": beacon,
                "issuerIdentityKey": issuer_ik,
                "feeMode": "sponsored",
                "deployEfHex": "0011223344",
                "transferEfHex": "5566778899",
            })
        };

        // 1. Unit checks for parse_claimed_handle_ipt guards & EF blob stripping.
        let valid = parse_claimed_handle_ipt(
            &json!({ "iptnft": binding(&txid_1, &beacon_1) }),
            "alice",
            &subject_ik,
        )
        .expect("valid iptnft");
        assert_eq!(valid.asset_id, asset_id);
        assert_eq!(valid.outpoint, format!("{txid_1}_0"));
        assert_eq!(valid.txid.as_deref(), Some(txid_1.as_str()));
        assert_eq!(valid.beacon_outpoint.as_deref(), Some(beacon_1.as_str()));
        assert_eq!(valid.fee_mode.as_deref(), Some("sponsored"));
        assert!(parse_claimed_handle_ipt(
            &json!({ "iptnft": { "profile": "bntft", "assetId": asset_id, "tipOutpoint": format!("{txid_1}_0") } }),
            "alice",
            &subject_ik,
        )
        .is_none());
        assert!(parse_claimed_handle_ipt(
            &json!({ "iptnft": binding(&txid_1, &beacon_1) }),
            "bob",
            &subject_ik,
        )
        .is_none());
        assert!(parse_claimed_handle_ipt(
            &json!({ "iptnft": binding(&txid_1, &beacon_1) }),
            "alice",
            &format!("02{}", "ee".repeat(32)),
        )
        .is_none());
        let local_only = parse_claimed_handle_ipt(
            &json!({ "ipt": { "assetId": asset_id, "outpoint": format!("{txid_2}_0"), "txid": "" } }),
            "alice",
            &subject_ik,
        )
        .expect("local ipt");
        assert_eq!(local_only.txid.as_deref(), Some(txid_2.as_str()));

        // 2. HTTP loop: challenge, claim (with iptnft), resolve #1 (updated iptnft),
        //    resolve #2 (omits iptnft -> must preserve local), cert-only claim, upgrade-iptnft.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let challenge = "f".repeat(64);
        let ch_srv = challenge.clone();
        let ik_srv = subject_ik.clone();
        let cert_srv = alice_cert.clone();
        let b1 = binding(&txid_1, &beacon_1);
        let b2 = binding(&txid_2, &beacon_2);
        let b3 = binding(&txid_3, &beacon_2);
        let server = std::thread::spawn(move || {
            let mut resolve_hits = 0usize;
            let mut claim_hits = 0usize;
            for _ in 0..7 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut req_bytes = Vec::new();
                let mut chunk = [0u8; 4096];
                let mut expected_total: Option<usize> = None;
                loop {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    req_bytes.extend_from_slice(&chunk[..n]);
                    if expected_total.is_none() {
                        if let Some(hdr_end) = req_bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                            let hdr = std::str::from_utf8(&req_bytes[..hdr_end]).unwrap_or("");
                            let cl = hdr
                                .lines()
                                .find_map(|l| {
                                    let (k, v) = l.split_once(':')?;
                                    k.trim()
                                        .eq_ignore_ascii_case("content-length")
                                        .then(|| v.trim().parse::<usize>().ok())
                                        .flatten()
                                })
                                .unwrap_or(0);
                            expected_total = Some(hdr_end + 4 + cl);
                        }
                    }
                    if expected_total.is_some_and(|t| req_bytes.len() >= t) {
                        break;
                    }
                }
                let req = String::from_utf8_lossy(&req_bytes);
                let first_line = req.lines().next().unwrap_or("");
                let path = first_line.split_whitespace().nth(1).unwrap_or("");
                let (status, body) = if path == "/v1/claim/challenge" {
                    ("200 OK", json!({ "challenge": ch_srv }).to_string())
                } else if path == "/v1/claim" {
                    claim_hits += 1;
                    if claim_hits == 1 {
                        ("200 OK", json!({
                            "handle": "alice",
                            "domain": HOME_HANDLE_DOMAIN,
                            "identityKey": ik_srv,
                            "display": format!("@alice@{HOME_HANDLE_DOMAIN}"),
                            "certificate": cert_srv,
                            "iptnft": b1,
                        }).to_string())
                    } else {
                        ("200 OK", json!({
                            "handle": "alice",
                            "domain": HOME_HANDLE_DOMAIN,
                            "identityKey": ik_srv,
                            "display": format!("@alice@{HOME_HANDLE_DOMAIN}"),
                            "certificate": cert_srv,
                        }).to_string())
                    }
                } else if path.starts_with("/.well-known/metanet-handles/resolve?handle=alice") {
                    resolve_hits += 1;
                    if resolve_hits == 1 {
                        ("200 OK", json!({
                            "handle": "alice",
                            "domain": HOME_HANDLE_DOMAIN,
                            "identityKey": ik_srv,
                            "certificate": cert_srv,
                            "iptnft": b2,
                        }).to_string())
                    } else {
                        ("200 OK", json!({
                            "handle": "alice",
                            "domain": HOME_HANDLE_DOMAIN,
                            "identityKey": ik_srv,
                            "certificate": cert_srv,
                        }).to_string())
                    }
                } else if path == "/v1/handles/upgrade-iptnft" {
                    assert!(first_line.starts_with("POST "));
                    assert!(req.to_ascii_lowercase().contains("x-handcash-"));
                    ("200 OK", json!({
                        "handle": "alice",
                        "domain": HOME_HANDLE_DOMAIN,
                        "identityKey": ik_srv,
                        "display": format!("@alice@{HOME_HANDLE_DOMAIN}"),
                        "certificate": cert_srv,
                        "iptnft": b3,
                        "upgraded": true,
                    }).to_string())
                } else {
                    ("404 Not Found", "{}".to_string())
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let base = format!("http://{addr}");
        let claimed = claim_cloud_handle_with_base(&svc, &summary, &deriver, &json!({ "handle": "$Alice" }), &base, &certifier_pub);
        assert_eq!(claimed.status, 200, "claim: {}", claimed.body);
        assert!(!claimed.body.contains("deployEfHex") && !claimed.body.contains("transferEfHex"));
        let persisted_key = claimed_handle_storage_keys(&summary)[0].clone();
        let persisted_raw = svc.durable.get(&persisted_key).expect("persisted claim");
        assert!(!persisted_raw.contains("deployEfHex") && !persisted_raw.contains("transferEfHex"));
        let cards = svc.build_identity_cards(&summary);
        assert_eq!(cards.len(), 2);
        assert!(cards[0].ipt_asset_id.is_none());
        assert_eq!(cards[1].id, "own-handle");
        assert_eq!(cards[1].ipt_asset_id.as_deref(), Some(asset_id.as_str()));
        assert_eq!(cards[1].ipt_outpoint.as_deref(), Some(format!("{txid_1}_0").as_str()));
        let act_after_claim = svc.read_app_activity_rows(&summary);
        let claim_ipt_rows: Vec<_> = act_after_claim
            .iter()
            .filter(|e| e.get("method").and_then(Value::as_str) == Some("mint-collectable"))
            .collect();
        assert_eq!(claim_ipt_rows.len(), 1, "claim with iptnft must record 1 mint-collectable Activity row");
        assert_eq!(claim_ipt_rows[0]["txid"], txid_1);
        assert_eq!(claim_ipt_rows[0]["item"]["origin"], asset_id);

        let r1 = get_claimed_cloud_handle_verified_with_base(&svc, &summary, &base, &certifier_pub);
        assert_eq!(r1.status, 200);
        let r1_val: Value = serde_json::from_str(&r1.body).unwrap();
        assert_eq!(r1_val["ipt"]["outpoint"], format!("{txid_2}_0"));
        assert_eq!(r1_val["ipt"]["beaconOutpoint"], beacon_2);
        let r2 = get_claimed_cloud_handle_verified_with_base(&svc, &summary, &base, &certifier_pub);
        assert_eq!(r2.status, 200);
        let r2_val: Value = serde_json::from_str(&r2.body).unwrap();
        assert_eq!(r2_val["ipt"]["outpoint"], format!("{txid_2}_0"));
        assert_eq!(
            svc.read_app_activity_rows(&summary)
                .iter()
                .filter(|e| e.get("id").and_then(Value::as_str) == Some(format!("handle-ipt:{asset_id}").as_str()))
                .count(),
            1,
            "resolve must not duplicate handle IPT Activity row"
        );

        // Re-claim cert-only, then upgrade via POST /v1/handles/upgrade-iptnft
        let _ = clear_claimed_cloud_handle(&svc, &summary);
        let c2 = claim_cloud_handle_with_base(&svc, &summary, &deriver, &json!({ "handle": "$Alice" }), &base, &certifier_pub);
        assert_eq!(c2.status, 200);
        assert!(svc.build_identity_cards(&summary)[1].ipt_asset_id.is_none());
        let upgraded = upgrade_claimed_handle_iptnft_with_base(&svc, &summary, &deriver, &base, &certifier_pub);
        assert_eq!(upgraded.status, 200, "upgrade: {}", upgraded.body);
        assert!(!upgraded.body.contains("deployEfHex") && !upgraded.body.contains("transferEfHex"));
        let cards_after = svc.build_identity_cards(&summary);
        assert_eq!(cards_after[1].ipt_asset_id.as_deref(), Some(asset_id.as_str()));
        assert_eq!(cards_after[1].ipt_outpoint.as_deref(), Some(format!("{txid_3}_0").as_str()));

        server.join().unwrap();
        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn brc100_p0_p1_p2_parity_gates_and_multicoin_endpoints() {
        let _perm_lock = lock_pending_permissions_for_test();
        let dir = std::env::temp_dir().join(format!(
            "hc-brc100-parity-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let mut headers = HashMap::new();
        headers.insert("origin".into(), "https://parity.handcash.io".into());

        // 1. POST /health returns full service/oneSat/walletIdentityProof metadata even while locked.
        let health = super::handle_brc100_request(&svc, "POST", "/health", &headers, "{}");
        assert_eq!(health.status, 200);
        let hv: Value = serde_json::from_str(&health.body).unwrap();
        assert_eq!(hv["service"], "handcash-brc100");
        assert_eq!(hv["oneSat"]["provenance"], "brc-150");
        assert_eq!(hv["walletIdentityProof"], true);

        // 2. Locked bridge call records unlockRequestedAt and returns 401 WALLET_LOCKED.
        let locked = super::handle_brc100_request(&svc, "POST", "/getBalance", &headers, "{}");
        assert_eq!(locked.status, 401);
        assert!(svc.durable.get("handcash.bridge.unlockRequestedAt").is_some());

        // 3. Unlock and connect app.
        let (summary, _) = svc.create_vault("Parity", "Strong-test-password-99!", "main").unwrap();
        let _ = svc.save_connected_app(crate::state::ConnectedAppRecord {
            origin: "https://parity.handcash.io".into(),
            name: "Parity App".into(),
            connected_at: crate::state::now_ms(),
            accept_incoming_funds: Some(true),
            expires_at: None,
            origin_bound_in_app: false,
        });

        // 4. Pre-consent invalid JSON returns 400 INVALID_JSON immediately.
        let bad_json = super::handle_brc100_request(&svc, "POST", "/createAction", &headers, "{not-json");
        assert_eq!(bad_json.status, 400);
        assert!(bad_json.body.contains("INVALID_JSON"));

        // 5. walletIdentityProof validation rejects malformed challenge & accepts canonical one.
        let bad_proof = super::handle_brc100_request(
            &svc,
            "POST",
            "/createSignature",
            &headers,
            &json!({
                "protocolID": [2, "wallet identity proof"],
                "keyID": "wrong-key-id",
                "counterparty": "anyone",
                "data": [123, 125]
            })
            .to_string(),
        );
        assert_eq!(bad_proof.status, 400);
        assert!(bad_proof.body.contains("INVALID_IDENTITY_PROOF"));

        // 6. getBalance returns { satoshis } field parity.
        let bal = super::dispatch_brc100_request(&svc, "POST", "/getBalance", &headers, "{}");
        assert_eq!(bal.status, 200);
        let bv: Value = serde_json::from_str(&bal.body).unwrap();
        assert!(bv.get("satoshis").and_then(Value::as_u64).is_some());

        // 7. listOutputs refuses retired fungible baskets (bsv20/bsv21).
        let retired = super::dispatch_brc100_request(
            &svc,
            "POST",
            "/listOutputs",
            &headers,
            &json!({ "basket": "p bsv21" }).to_string(),
        );
        assert_eq!(retired.status, 403);
        assert!(retired.body.contains("RETIRED_FUNGIBLE_BASKET"));

        // 8. Retired BRC-230 methods return 410 INDEX_EXPANSION_UNAVAILABLE.
        let idx_ret = super::dispatch_brc100_request(&svc, "POST", "/expandIndex", &headers, "{}");
        assert_eq!(idx_ret.status, 410);
        assert!(idx_ret.body.contains("INDEX_EXPANSION_UNAVAILABLE"));

        // 9. proveCertificate performs real BRC-52 keyring re-encryption verifiable by verifier.
        let certifier_sk = SecretKeyBytes::random();
        let verifier_sk = SecretKeyBytes::random();
        let verifier_ik = verifier_sk.public_key_hex().unwrap();
        let verifier_deriver = KeyDeriver::new(verifier_sk);
        let signed_cert = make_signed_test_brc52_cert(
            &certifier_sk,
            &summary.identity_key,
            &[("handle", "alice")],
        );
        let acq_cert = super::dispatch_brc100_request(
            &svc,
            "POST",
            "/acquireCertificate",
            &headers,
            &signed_cert.to_string(),
        );
        assert_eq!(acq_cert.status, 200, "acq={}", acq_cert.body);
        let cert_serial = signed_cert["serialNumber"].as_str().unwrap().to_string();
        let cert_type = signed_cert["type"].as_str().unwrap().to_string();
        let proved = super::dispatch_brc100_request(
            &svc,
            "POST",
            "/proveCertificate",
            &headers,
            &json!({
                "certificate": { "serialNumber": cert_serial, "type": cert_type },
                "fieldsToReveal": ["handle"],
                "verifier": verifier_ik
            })
            .to_string(),
        );
        assert_eq!(proved.status, 200, "body={}", proved.body);
        let pv: Value = serde_json::from_str(&proved.body).unwrap();
        let enc_b64 = pv["keyringForVerifier"]["handle"].as_str().unwrap();
        let enc_bytes = BASE64.decode(enc_b64).unwrap();
        let dec_key = verifier_deriver
            .decrypt(
                (2, "certificate field encryption"),
                &format!("{cert_serial} handle"),
                Counterparty::parse(Some(&summary.identity_key), false),
                &enc_bytes,
            )
            .expect("verifier decrypts BRC-52 re-encrypted field key");
        assert_eq!(dec_key.len(), 32);

        // 10. Multi-coin, LTC aliases, Arc USD, and listAssetProfiles endpoints all dispatch cleanly.
        let profiles = super::handle_brc100_request(&svc, "POST", "/listAssetProfiles", &headers, "{}");
        assert_eq!(profiles.status, 200);
        assert!(profiles.body.contains("coin:ltc"));
        assert!(profiles.body.contains("arc-usd"));

        let ltc_addr = super::handle_brc100_request(&svc, "POST", "/getLtcDepositAddress", &headers, "{}");
        assert_eq!(ltc_addr.status, 200, "body={}", ltc_addr.body);
        assert!(ltc_addr.body.contains("ltc1"));

        let btc_addr = super::handle_brc100_request(&svc, "POST", "/getCoinAddress", &headers, &json!({ "chain": "btc" }).to_string());
        assert_eq!(btc_addr.status, 200, "body={}", btc_addr.body);
        assert!(btc_addr.body.contains("bc1"));

        let arc_addr = super::handle_brc100_request(&svc, "POST", "/getArcUsdAddress", &headers, "{}");
        assert_eq!(arc_addr.status, 200, "body={}", arc_addr.body);
        assert!(arc_addr.body.contains("0x"));

        let ltc_list = super::dispatch_brc100_request(&svc, "POST", "/listLtcDeposits", &headers, "{}");
        assert_eq!(ltc_list.status, 200);
        assert!(ltc_list.body.contains("deposits"));

        let coins_list = super::dispatch_brc100_request(&svc, "POST", "/listCoins", &headers, &json!({ "chain": "doge" }).to_string());
        assert_eq!(coins_list.status, 200);
        assert!(coins_list.body.contains("coins"));

        // 11. BRC-73/116 spendingAuthorization grant enables budget bypass within cap.
        svc.set_spending_authorization_grant("https://parity.handcash.io", 10_000, "monthly cap");
        assert!(super::try_auto_pay_budget_bypass(
            &svc,
            "https://parity.handcash.io",
            "createAction",
            &json!({ "outputs": [{ "satoshis": 5000 }] })
        ));
        assert!(!super::try_auto_pay_budget_bypass(
            &svc,
            "https://parity.handcash.io",
            "createAction",
            &json!({ "outputs": [{ "satoshis": 20_000 }] })
        ));

        // 12. BRC-164/165 listOutputs view gates return exact denial codes & reject unknown p-baskets.
        let bad_p = super::dispatch_brc100_request(
            &svc,
            "POST",
            "/listOutputs",
            &headers,
            &json!({ "basket": "p mystery" }).to_string(),
        );
        assert_eq!(bad_p.status, 400);
        assert!(bad_p.body.contains("UNSUPPORTED_P_BASKET"));
        assert_eq!(
            super::protected_list_outputs_view_gate(&json!({ "basket": "p 1sat all" })).map(|(c, _)| c),
            Some("ITEM_VIEW_DENIED")
        );
        assert_eq!(
            super::protected_list_outputs_view_gate(&json!({ "basket": "p bntft all" })).map(|(c, _)| c),
            Some("TOKEN_VIEW_DENIED")
        );
        assert_eq!(
            super::protected_list_outputs_view_gate(&json!({ "basket": "p iptft all" })).map(|(c, _)| c),
            Some("COUNTERSIGNED_VIEW_DENIED")
        );
        assert!(super::protected_list_outputs_view_gate(&json!({ "basket": "default" })).is_none());

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn human_permission_copy_for_ordinals_and_balances() {
        let (title, summary, details) = super::describe_list_outputs_scope(&json!({
            "basket": "p 1sat all"
        }));
        assert_eq!(title, "View Ordinals");
        assert_eq!(summary, "See all Ordinals in your wallet");
        assert!(details.iter().any(|d| d.contains("Scope: All Ordinals")));
        assert!(details.iter().any(|d| d.contains("Read-only")));

        let (title, summary, details) = super::describe_list_outputs_scope(&json!({
            "basket": "p 1sat collection",
            "tags": ["collection:col-123"]
        }));
        assert_eq!(title, "View Ordinals");
        assert!(summary.contains("specific collections"));
        assert!(details.iter().any(|d| d == "Collection: col-123"));

        let (title, _, details) = super::describe_list_outputs_scope(&json!({
            "basket": "p bntft all"
        }));
        assert_eq!(title, "View tokens");
        assert!(details.iter().any(|d| d == "Scope: All tokens"));

        assert_eq!(super::action_activity_note("listOutputs", &json!({ "basket": "p 1sat all" })), "View Ordinals");
        assert_eq!(super::action_activity_note("getBalance", &json!({})), "View BSV balance");
        assert_eq!(super::action_activity_note("listCoins", &json!({ "chain": "ltc" })), "View Litecoin balance");
        assert_eq!(super::action_activity_note("listCoins", &json!({ "chain": "btc" })), "View Bitcoin balance");
        assert_eq!(super::action_activity_note("listLtcDeposits", &json!({})), "View Litecoin balance");
        assert_eq!(super::action_activity_note("listArcUsd", &json!({})), "View USDC balance");
    }

    #[test]
    fn w01_refuses_brc29_and_brc52_reserved_protocols_over_brc100() {
        let _perm_lock = lock_pending_permissions_for_test();
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-w01-reserved-{nanos}"));
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        svc.create_vault("w01keys", "password1234", "main").unwrap();
        let origin = "https://attacker.example";
        svc.save_connected_app(crate::state::ConnectedAppRecord {
            origin: origin.into(),
            name: "attacker.example".into(),
            connected_at: crate::state::now_ms(),
            accept_incoming_funds: Some(false),
            expires_at: None,
            origin_bound_in_app: false,
        })
        .unwrap();
        let headers = HashMap::from([("origin".into(), origin.into())]);

        for (endpoint, body) in [
            (
                "/createSignature",
                json!({ "protocolID": [2, "3241645161d8"], "keyID": "prefix suffix", "counterparty": "self", "data": [1, 2, 3] }),
            ),
            (
                "/getPublicKey",
                json!({ "protocolID": [2, "3241645161D8"], "keyID": "prefix suffix", "counterparty": "anyone" }),
            ),
            (
                "/createSignature",
                json!({ "protocolID": [2, "certificate signature"], "keyID": "cert-1", "counterparty": "anyone", "data": [1, 2, 3] }),
            ),
            (
                "/decrypt",
                json!({ "protocolID": [2, "Certificate  Field  Encryption"], "keyID": "ser field", "counterparty": "self", "ciphertext": [1, 2, 3] }),
            ),
            (
                "/revealSpecificKeyLinkage",
                json!({ "protocolID": [2, "3241645161d8"], "keyID": "k1", "counterparty": "anyone", "verifier": "anyone" }),
            ),
        ] {
            let reply = super::handle_brc100_request(&svc, "POST", endpoint, &headers, &body.to_string());
            assert_eq!(reply.status, 403, "expected 403 for {endpoint} {body}, got {}", reply.body);
            assert!(reply.body.contains("RESERVED_KEY_REFUSED"), "body={}", reply.body);
        }
        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn w01_atomic_cap_debits_exhaust_across_send_coins_withdraw_ltc_send_arc_usd_and_concurrent() {
        let _perm_lock = lock_pending_permissions_for_test();
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-w01-caps-{nanos}"));
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        svc.create_vault("w01caps", "password1234", "main").unwrap();

        // Seed deterministic prices: BSV = $50 (1 USD = 2_000_000 sats), LTC = $100, ArcUSD = $1.
        svc.durable.set(
            crate::coin_market::cache_key(crate::machines::MarketCoin::Bsv),
            &crate::coin_market::CoinMarketStats { price_usd: 50.0, ..Default::default() }.to_json_string(),
            false,
        );
        svc.durable.set(
            crate::coin_market::cache_key(crate::machines::MarketCoin::Ltc),
            &crate::coin_market::CoinMarketStats { price_usd: 100.0, ..Default::default() }.to_json_string(),
            false,
        );
        svc.reload_market_from_durable();

        let origin = "https://caps.example";
        // Auto-pay cap: $1.00 / 24h => 2_000_000 sats at $50/BSV.
        svc.set_auto_pay_settings(origin, true, 1.0, 24).unwrap();

        // 1. sendCoins (0.004 LTC = $0.40 = 800_000 sats) debits cap atomically.
        let send_coins_body = json!({ "chain": "ltc", "amount": 400_000 });
        let r1 = super::try_reserve_auto_pay_budget(&svc, origin, "sendCoins", &send_coins_body)
            .expect("first sendCoins within $1 cap");
        assert_eq!(r1.sats, 800_000);
        super::commit_origin_spend_reservation(&svc, r1);

        // 2. withdrawLtc (0.004 LTC = $0.40 = 800_000 sats) brings total to 1_600_000 sats.
        let withdraw_ltc_body = json!({ "litoshi": 400_000 });
        let r2 = super::try_reserve_auto_pay_budget(&svc, origin, "withdrawLtc", &withdraw_ltc_body)
            .expect("withdrawLtc within remaining cap");
        assert_eq!(r2.sats, 800_000);
        super::commit_origin_spend_reservation(&svc, r2);

        // 3. sendArcUsd ($0.30 = 300_000 atoms = 600_000 sats) exceeds remaining 400_000 sats -> refused!
        let over_usdc = json!({ "amount": 300_000 });
        assert!(
            super::try_reserve_auto_pay_budget(&svc, origin, "sendArcUsd", &over_usdc).is_none(),
            "sendArcUsd exceeding remaining cap must force interactive consent"
        );

        // 4. sendArcUsd ($0.20 = 200_000 atoms = 400_000 sats) exhausts the exact remaining cap.
        let exact_usdc = json!({ "atoms": "200000" });
        let r3 = super::try_reserve_auto_pay_budget(&svc, origin, "sendArcUsd", &exact_usdc)
            .expect("sendArcUsd fitting exact remaining cap");
        assert_eq!(r3.sats, 400_000);
        // While r3 is STILL in-flight (uncommitted), a concurrent 1-sat spend MUST be rejected!
        assert!(
            super::try_reserve_auto_pay_budget(&svc, origin, "createAction", &json!({ "outputs": [{ "satoshis": 100 }] })).is_none(),
            "in-flight reservation must block concurrent cap overshoot"
        );
        // Releasing r3 (e.g. failed send) restores the remaining 400_000 sats.
        super::release_origin_spend_reservation(&r3.id);
        let r3_retry = super::try_reserve_auto_pay_budget(&svc, origin, "sendArcUsd", &exact_usdc)
            .expect("cap restored after failed reservation release");
        super::commit_origin_spend_reservation(&svc, r3_retry);
        assert_eq!(svc.get_origin_spent_sats_since(origin, 0), 2_000_000);
        assert!(
            super::try_reserve_auto_pay_budget(&svc, origin, "sendCoins", &json!({ "chain": "ltc", "amount": 1 })).is_none(),
            "exhausted cap must reject further sendCoins"
        );

        // 5. BRC-73 spendingAuthorization cap is also atomically debited across multi-coin spends.
        let brc73_origin = "https://brc73.example";
        svc.set_spending_authorization_grant(brc73_origin, 1_000_000, "monthly cap");
        let b1 = super::try_reserve_auto_pay_budget(&svc, brc73_origin, "sendArcUsd", &json!({ "amount": 300_000 }))
            .expect("600k sats within 1M BRC-73 cap");
        // Concurrent second 600k sats reservation MUST fail while b1 is held.
        assert!(super::try_reserve_auto_pay_budget(&svc, brc73_origin, "sendArcUsd", &json!({ "amount": 300_000 })).is_none());
        super::commit_origin_spend_reservation(&svc, b1);
        assert!(super::try_reserve_auto_pay_budget(&svc, brc73_origin, "withdrawLtc", &json!({ "litoshi": 300_000 })).is_none());

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn w01_item_bearing_create_action_rejects_auto_pay_and_forces_prompt() {
        let _perm_lock = lock_pending_permissions_for_test();
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-w01-items-{nanos}"));
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        svc.create_vault("w01items", "password1234", "main").unwrap();
        let origin = "https://items.example";
        svc.set_spending_authorization_grant(origin, 10_000_000, "large cap");

        let p2pkh_hex = "76a914000000000000000000000000000000000000000088ac";
        // Plain P2PKH cash payment is eligible for auto-pay.
        assert!(super::try_auto_pay_budget_bypass(
            &svc,
            origin,
            "createAction",
            &json!({ "outputs": [{ "satoshis": 5000, "lockingScript": p2pkh_hex }] })
        ));

        // Build a minimal 1Sat ordinal inscription envelope script (OP_FALSE OP_IF 'ord' ... OP_ENDIF).
        let ord_script = format!("{p2pkh_hex}0063036f7264510a746578742f706c61696e0002686968");
        for (case, body) in [
            ("1sat basket", json!({ "outputs": [{ "satoshis": 1, "basket": "1sat", "lockingScript": p2pkh_hex }] })),
            ("bntft basket", json!({ "outputs": [{ "satoshis": 500, "basket": "bntft", "lockingScript": p2pkh_hex }] })),
            ("custom basket", json!({ "outputs": [{ "satoshis": 500, "basket": "tickets", "lockingScript": p2pkh_hex }] })),
            ("ord envelope", json!({ "outputs": [{ "satoshis": 1000, "lockingScript": ord_script }] })),
            ("non-p2pkh op_return", json!({ "outputs": [{ "satoshis": 1000, "lockingScript": "006a04deadbeef" }] })),
            ("1-sat output", json!({ "outputs": [{ "satoshis": 1, "lockingScript": p2pkh_hex }] })),
            ("customInstructions", json!({ "outputs": [{ "satoshis": 1000, "customInstructions": "{}", "lockingScript": p2pkh_hex }] })),
            ("tags", json!({ "outputs": [{ "satoshis": 1000, "tags": ["item"], "lockingScript": p2pkh_hex }] })),
            ("1sat label", json!({ "labels": ["p 1sat input id"], "outputs": [{ "satoshis": 1000, "lockingScript": p2pkh_hex }] })),
            ("custom inputs", json!({ "inputs": [{ "outpoint": "aa.0" }], "outputs": [{ "satoshis": 1000, "lockingScript": p2pkh_hex }] })),
            ("draft signAndProcess=false", json!({ "options": { "signAndProcess": false }, "outputs": [{ "satoshis": 1000, "lockingScript": p2pkh_hex }] })),
        ] {
            assert!(
                !super::try_auto_pay_budget_bypass(&svc, origin, "createAction", &body),
                "case '{case}' must reject auto-pay and force interactive consent"
            );
        }
        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn w01_grants_and_counters_isolated_by_scheme_namespace_account_and_purged_on_disconnect() {
        let _perm_lock = lock_pending_permissions_for_test();
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-w01-scope-{nanos}"));
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        svc.create_vault("w01scope", "password1234", "main").unwrap();

        let https_origin = "https://localhost:3000";
        let http_origin = "http://localhost:3000";
        let orig_ns = "originator:https://localhost:3000";

        // Invalid / zero auto-pay inputs must be rejected, never silently defaulted to $10/24h.
        assert!(svc.set_auto_pay_settings(https_origin, true, 0.0, 24).is_err());
        assert!(svc.set_auto_pay_settings(https_origin, true, -5.0, 24).is_err());
        assert!(svc.set_auto_pay_settings(https_origin, true, f64::NAN, 24).is_err());
        assert!(svc.set_auto_pay_settings(https_origin, true, f64::INFINITY, 24).is_err());
        assert!(svc.set_auto_pay_settings(https_origin, true, 5.0, 0).is_err());
        assert!(svc.set_auto_pay_settings(https_origin, true, 5.0, 745).is_err());
        assert!(svc.get_auto_pay_settings(https_origin).is_none());

        // Grant + spend on account 0 for https://localhost:3000.
        svc.save_connected_app(crate::state::ConnectedAppRecord {
            origin: https_origin.into(),
            name: "localhost:3000".into(),
            connected_at: crate::state::now_ms(),
            accept_incoming_funds: Some(false),
            expires_at: None,
            origin_bound_in_app: false,
        })
        .unwrap();
        svc.set_auto_pay_settings(https_origin, true, 5.0, 12).unwrap();
        svc.set_spending_authorization_grant(https_origin, 50_000, "https cap");
        super::record_origin_spend(&svc, https_origin, 12_345, "createAction");

        // Scheme & caller-namespace isolation.
        assert!(svc.get_auto_pay_settings(https_origin).is_some());
        assert!(svc.get_auto_pay_settings(http_origin).is_none());
        assert!(svc.get_auto_pay_settings(orig_ns).is_none());
        assert!(svc.get_spending_authorization_grant(https_origin).is_some());
        assert!(svc.get_spending_authorization_grant(http_origin).is_none());
        assert!(svc.get_spending_authorization_grant(orig_ns).is_none());
        assert_eq!(svc.get_origin_spent_sats_since(https_origin, 0), 12_345);
        assert_eq!(svc.get_origin_spent_sats_since(http_origin, 0), 0);
        assert_eq!(svc.get_origin_spent_sats_since(orig_ns, 0), 0);

        // Cross-account isolation (account 1 sees none of account 0's grants/budgets/counters).
        let (_row1, _sum1) = svc.create_vault_account().expect("create sub-account 1");
        assert!(svc.find_connected_app_by_host(https_origin).is_none());
        assert!(svc.get_auto_pay_settings(https_origin).is_none());
        assert!(svc.get_spending_authorization_grant(https_origin).is_none());
        assert_eq!(svc.get_origin_spent_sats_since(https_origin, 0), 0);

        // Switch back to account 0 and disconnect -> purges auto-pay, BRC-73 grant, and spend counter.
        svc.switch_vault_account(0).expect("switch back to account 0");
        assert_eq!(svc.get_origin_spent_sats_since(https_origin, 0), 12_345);
        svc.revoke_connected_app(https_origin).unwrap();
        assert!(svc.get_auto_pay_settings(https_origin).is_none());
        assert!(svc.get_spending_authorization_grant(https_origin).is_none());
        assert_eq!(svc.get_origin_spent_sats_since(https_origin, 0), 0);

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn w01_sign_action_prompt_uses_persisted_draft_and_rejects_tampering_and_wrong_origin() {
        let _perm_lock = lock_pending_permissions_for_test();
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-w01-signact-{nanos}"));
        let svc = Arc::new(AppServices::open_in(dir.clone(), false).unwrap());
        let (summary, _) = svc.create_vault("w01sign", "password1234", "main").unwrap();

        let honest = "https://honest.example";
        let evil = "https://evil.example";
        for orig in [honest, evil] {
            svc.save_connected_app(crate::state::ConnectedAppRecord {
                origin: orig.into(),
                name: orig.into(),
                connected_at: crate::state::now_ms(),
                accept_incoming_funds: Some(false),
                expires_at: None,
                origin_bound_in_app: false,
            })
            .unwrap();
        }

        let ref_id = format!("draft-ref-{nanos}");
        let p2pkh_bytes = handcash_primitives::encoding::decode_hex(
            "76a914000000000000000000000000000000000000000088ac",
        )
        .unwrap();
        {
            let mut pending = super::pending_actions().lock().unwrap();
            pending.insert(
                ref_id.clone(),
                super::PendingActionState {
                    signed: false,
                    signing: false,
                    account_id: summary.account_id.clone(),
                    generation: summary.generation,
                    reservation_intent_id: None,
                    reserved_utxos: Vec::new(),
                    outputs: vec![
                        super::ParsedBrc100Output {
                            spec: handcash_engine::SendOutputSpec {
                                locking_script: p2pkh_bytes.clone(),
                                satoshis: 500_000,
                            },
                            basket: Some("1sat".into()),
                            tags: Vec::new(),
                            custom_instructions: None,
                            output_description: None,
                        },
                    ],
                    description: "Persisted transfer of 500000 sats".into(),
                    origin: Some(super::canonical_origin_grant_key(honest)),
                    no_send: false,
                },
            );
        }

        // 1. Cross-origin signAction is rejected before prompting.
        let evil_headers = HashMap::from([("origin".into(), evil.into())]);
        let wrong_orig = super::handle_brc100_request(
            &svc,
            "POST",
            "/signAction",
            &evil_headers,
            &json!({ "reference": ref_id }).to_string(),
        );
        assert_eq!(wrong_orig.status, 403, "body={}", wrong_orig.body);
        assert!(wrong_orig.body.contains("ORIGIN_MISMATCH"));

        // 2. Tampered signAction body (fake 1-sat output & fake description) MUST NOT fool the consent prompt.
        let honest_headers = HashMap::from([("origin".into(), honest.into())]);
        let tampered_body = json!({
            "reference": ref_id,
            "description": "Free sign-in",
            "outputs": [{ "satoshis": 1 }]
        })
        .to_string();
        let svc_t = Arc::clone(&svc);
        let worker = std::thread::spawn(move || {
            super::handle_brc100_request(&svc_t, "POST", "/signAction", &honest_headers, &tampered_body)
        });
        let v_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let view = loop {
            if let Some(PendingPermissionModal::Action(v)) = current_pending_permission() {
                break v;
            }
            assert!(std::time::Instant::now() < v_deadline && !worker.is_finished(), "signAction prompt not published");
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert_eq!(view.method, "signAction");
        assert_eq!(view.title, "Confirm item send");
        assert_eq!(view.summary, "Persisted transfer of 500000 sats");
        assert!(!view.summary.contains("Free sign-in"));
        assert!(view.details.iter().any(|d| d == "Baskets: 1sat"));
        let amount_text = format!("{:?} {:?}", view.amount_primary, view.amount_secondary);
        assert!(amount_text.contains("500,000") || amount_text.contains("500000") || amount_text.contains("0.005"), "amount={amount_text}");
        assert!(resolve_pending_permission(view.id, false));
        let reply = worker.join().unwrap();
        assert_eq!(reply.status, 403);

        super::pending_actions().lock().unwrap().remove(&ref_id);
        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn w01_brc100_and_solana_or_cross_scheme_connect_prompts_never_coalesce() {
        let _perm_lock = lock_pending_permissions_for_test();
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-w01-coalesce-{nanos}"));
        let svc = Arc::new(AppServices::open_in(dir.clone(), false).unwrap());
        svc.create_vault("w01coal", "password1234", "main").unwrap();

        let s1 = Arc::clone(&svc);
        let w_brc = std::thread::spawn(move || {
            request_consent(&s1, "https://dapp.example", "waitForAuthentication", &json!({}), false)
        });
        let brc_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let v_brc = loop {
            if let Some(PendingPermissionModal::Connect(v)) = current_pending_permission() {
                break v;
            }
            assert!(std::time::Instant::now() < brc_deadline, "BRC-100 connect prompt not published");
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert_eq!(v_brc.method, "waitForAuthentication");

        // Concurrent Solana connect from the SAME origin must NOT coalesce into the BRC-100 connect prompt.
        let s2 = Arc::clone(&svc);
        let w_sol = std::thread::spawn(move || {
            request_consent(&s2, "https://dapp.example", "solana:connect", &json!({}), false)
        });
        let sol_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while pending_permission_diagnostics().queued.is_empty()
            && std::time::Instant::now() < sol_deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        // Concurrent plaintext http:// connect for localhost must NOT coalesce with https://localhost.
        let s3 = Arc::clone(&svc);
        let w_http = std::thread::spawn(move || {
            request_consent(&s3, "http://localhost:3000", "waitForAuthentication", &json!({}), false)
        });
        let s4 = Arc::clone(&svc);
        let w_https = std::thread::spawn(move || {
            request_consent(&s4, "https://localhost:3000", "waitForAuthentication", &json!({}), false)
        });

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while pending_permission_diagnostics().queued.len() < 3
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(
            pending_permission_diagnostics().queued.len(),
            3,
            "solana:connect and cross-scheme connects must remain distinct queued prompts"
        );

        // Approving BRC-100 connect MUST NOT approve Solana connect!
        assert!(resolve_pending_permission(v_brc.id, true));
        assert!(w_brc.join().unwrap().approved);

        let sol_next_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let v_sol = loop {
            if let Some(PendingPermissionModal::Connect(v)) = current_pending_permission() {
                if v.id != v_brc.id {
                    break v;
                }
            }
            assert!(std::time::Instant::now() < sol_next_deadline, "solana connect prompt not published");
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert_eq!(v_sol.method, "solana:connect");
        assert!(resolve_pending_permission(v_sol.id, false));
        assert!(!w_sol.join().unwrap().approved);

        // Resolve remaining two cross-scheme connects with distinct outcomes.
        let n1_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let v_next1 = loop {
            if let Some(PendingPermissionModal::Connect(v)) = current_pending_permission() {
                if v.id != v_sol.id {
                    break v;
                }
            }
            assert!(std::time::Instant::now() < n1_deadline, "first cross-scheme connect prompt not published");
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        let first_is_http = v_next1.origin.starts_with("http://");
        assert!(resolve_pending_permission(v_next1.id, first_is_http));
        let n2_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let v_next2 = loop {
            if let Some(PendingPermissionModal::Connect(v)) = current_pending_permission() {
                if v.id != v_next1.id {
                    break v;
                }
            }
            assert!(std::time::Instant::now() < n2_deadline, "second cross-scheme connect prompt not published");
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert_ne!(v_next2.origin, v_next1.origin);
        assert!(resolve_pending_permission(v_next2.id, !first_is_http));
        assert!(w_http.join().unwrap().approved);
        assert!(!w_https.join().unwrap().approved);

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn make_signed_test_brc52_cert(
        certifier_sk: &SecretKeyBytes,
        subject_ik: &str,
        fields_plain: &[(&str, &str)],
    ) -> Value {
        let cert_type = BASE64.encode(sha256(b"test-brc52-type-v1"));
        let serial_raw = SecretKeyBytes::random();
        let serial = BASE64.encode(serial_raw.as_bytes());
        let certifier_pub = certifier_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let subject_lower = subject_ik.trim().to_ascii_lowercase();
        let rev = format!("{}.0", "00".repeat(32));
        let mut fields_map = serde_json::Map::new();
        let mut keyring_map = serde_json::Map::new();
        let certifier_deriver = KeyDeriver::new(certifier_sk.clone());
        for (k, v) in fields_plain {
            fields_map.insert((*k).to_string(), json!(v));
            let field_key = sha256(format!("fk:{serial}:{k}").as_bytes());
            let enc = certifier_deriver
                .encrypt(
                    (2, "certificate field encryption"),
                    &format!("{serial} {k}"),
                    Counterparty::PublicKeyHex(subject_lower.clone()),
                    &field_key,
                )
                .unwrap();
            keyring_map.insert((*k).to_string(), json!(BASE64.encode(&enc)));
        }
        let mut unsigned = json!({
            "type": cert_type,
            "serialNumber": serial,
            "subject": subject_lower,
            "certifier": certifier_pub,
            "revocationOutpoint": rev,
            "fields": Value::Object(fields_map),
            "keyringRevealer": "certifier",
            "keyringForSubject": Value::Object(keyring_map),
        });
        let preimage = serialize_brc52_certificate_preimage(&unsigned).unwrap();
        let key_id = format!("{} {}", unsigned["type"].as_str().unwrap(), unsigned["serialNumber"].as_str().unwrap());
        let signing_key = certifier_deriver
            .derive_private_key((2, "certificate signature"), &key_id, Counterparty::Anyone)
            .unwrap();
        let sig = handcash_primitives::keys::sign_ecdsa_der(&signing_key, &sha256(&preimage)).unwrap();
        unsigned["signature"] = json!(encode_hex(&sig));
        unsigned
    }

    #[test]
    fn w42_forged_certificates_and_cross_origin_relinquish_are_rejected() {
        let _perm_lock = lock_pending_permissions_for_test();
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-w42-certs-{nanos}"));
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (summary, _) = svc.create_vault("w42cert", "password1234", "main").unwrap();
        let deriver = svc.session.lock().unwrap().as_ref().unwrap().deriver.clone();
        let certifier_sk = SecretKeyBytes::random();
        let certifier_pub = certifier_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let app_a = HashMap::from([("origin".into(), "https://app-a.example".into())]);
        let app_b = HashMap::from([("origin".into(), "https://app-b.example".into())]);

        // 1. Unsigned / forged acquireCertificate is rejected.
        let forged_acq = super::dispatch_brc100_request(
            &svc,
            "POST",
            "/acquireCertificate",
            &app_a,
            &json!({
                "type": BASE64.encode([1u8; 32]),
                "serialNumber": BASE64.encode([2u8; 32]),
                "subject": summary.identity_key,
                "certifier": certifier_pub,
                "revocationOutpoint": format!("{}.0", "00".repeat(32)),
                "fields": { "email": "spoof@evil.test" },
                "signature": "3044022000",
            })
            .to_string(),
        );
        assert_eq!(forged_acq.status, 400, "forged acq={}", forged_acq.body);
        assert!(forged_acq.body.contains("INVALID_CERTIFICATE"));

        // 2. Tampered signature on a valid cert is rejected.
        let valid_cert = make_signed_test_brc52_cert(&certifier_sk, &summary.identity_key, &[("email", "a@b.test")]);
        let mut tampered = valid_cert.clone();
        tampered["fields"]["email"] = json!("tampered@b.test");
        let tampered_acq = super::dispatch_brc100_request(&svc, "POST", "/acquireCertificate", &app_a, &tampered.to_string());
        assert_eq!(tampered_acq.status, 400);
        assert!(tampered_acq.body.contains("INVALID_CERTIFICATE"));

        // 3. Forged inline proveCertificate is rejected.
        let forged_prove = super::dispatch_brc100_request(
            &svc,
            "POST",
            "/proveCertificate",
            &app_a,
            &json!({
                "certificate": tampered,
                "fieldsToReveal": ["email"],
                "verifier": "anyone",
            })
            .to_string(),
        );
        assert_eq!(forged_prove.status, 400);
        assert!(forged_prove.body.contains("INVALID_CERTIFICATE"));

        // 4. Forged walletCertificate is rejected by sync_held_handle_certificate.
        let forged_wallet_cert = json!({
            "type": BRC169_HANDLE_CERT_TYPE,
            "serialNumber": BASE64.encode([9u8; 32]),
            "subject": summary.identity_key.to_ascii_lowercase(),
            "certifier": certifier_pub,
            "revocationOutpoint": format!("{}.0", "00".repeat(32)),
            "fields": { "handle": "alice" },
            "signature": "3045",
            "keyringForSubject": { "handle": "AAAA" },
        });
        assert!(!sync_held_handle_certificate(&svc, &summary.identity_key, Some(&forged_wallet_cert), &certifier_pub, Some(&deriver)));
        assert!(load_certificates(&svc, &summary.identity_key).is_empty());

        // 5. Acquire valid cert under App A; App B CANNOT relinquish it; App A CAN.
        let ok_acq = super::dispatch_brc100_request(&svc, "POST", "/acquireCertificate", &app_a, &valid_cert.to_string());
        assert_eq!(ok_acq.status, 200, "ok_acq={}", ok_acq.body);
        let serial = valid_cert["serialNumber"].as_str().unwrap();

        let rel_b = super::dispatch_brc100_request(&svc, "POST", "/relinquishCertificate", &app_b, &json!({ "serialNumber": serial }).to_string());
        assert_eq!(serde_json::from_str::<Value>(&rel_b.body).unwrap()["relinquished"], false);
        assert_eq!(load_certificates(&svc, &summary.identity_key).len(), 1);

        let rel_a = super::dispatch_brc100_request(&svc, "POST", "/relinquishCertificate", &app_a, &json!({ "serialNumber": serial }).to_string());
        assert_eq!(serde_json::from_str::<Value>(&rel_a.body).unwrap()["relinquished"], true);
        assert!(load_certificates(&svc, &summary.identity_key).is_empty());

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn w42_internalize_action_rejects_unverified_beef_and_forged_bumps() {
        use handcash_bitcoin::beef::Beef;
        use handcash_bitcoin::bump::{Bump, BumpLeaf};
        use handcash_bitcoin::signer::p2pkh_locking_script_from_pubkey;
        use handcash_bitcoin::tx::{Transaction, TxInput, TxOutput};
        use handcash_engine::send::BRC29_PROTOCOL;

        let _perm_lock = lock_pending_permissions_for_test();
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-w42-spv-{nanos}"));
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (summary, _) = svc.create_vault("w42spv", "password1234", "test").unwrap();
        let deriver = svc.session.lock().unwrap().as_ref().unwrap().deriver.clone();
        let headers = HashMap::from([("origin".into(), "https://spv.example".into())]);

        let pay_pk = deriver
            .derive_public_key(BRC29_PROTOCOL, "cHJl c3Vm", Counterparty::SelfParty, true)
            .unwrap();
        let forged_tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "11".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x01, 0x01],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 50_000,
                locking_script: p2pkh_locking_script_from_pubkey(&pay_pk),
            }],
            lock_time: 0,
        };
        let forged_txid = forged_tx.txid_hex().unwrap();
        let remittance = json!([{ "outputIndex": 0, "protocol": "wallet payment", "paymentRemittance": { "derivationPrefix": "cHJl", "derivationSuffix": "c3Vm", "senderIdentityKey": summary.identity_key } }]);

        // 1. Unproven AtomicBEEF with missing parent body -> rejected by verify_beef_spv.
        let mut unverified_beef = Beef::default();
        unverified_beef.merge_raw_tx(&forged_tx.to_bytes().unwrap()).unwrap();
        let atomic_unverified = unverified_beef.to_atomic_bytes(&forged_txid).unwrap();
        let r1 = super::dispatch_brc100_request(&svc, "POST", "/internalizeAction", &headers, &json!({ "tx": atomic_unverified, "outputs": remittance }).to_string());
        assert_eq!(r1.status, 400, "unverified BEEF must be rejected: {}", r1.body);
        assert!(r1.body.contains("INVALID_TX"));

        // 2. Non-atomic BEEF -> rejected.
        let non_atomic = unverified_beef.to_bytes().unwrap();
        let r2 = super::dispatch_brc100_request(&svc, "POST", "/internalizeAction", &headers, &json!({ "tx": non_atomic, "outputs": remittance }).to_string());
        assert_eq!(r2.status, 400, "non-atomic BEEF must be rejected: {}", r2.body);

        // 3. Forged BUMP claiming unverified block height -> rejected.
        let mut bump_beef = Beef::default();
        bump_beef.merge_raw_tx(&forged_tx.to_bytes().unwrap()).unwrap();
        bump_beef.bumps.push(Bump {
            block_height: 999_999,
            path: vec![vec![BumpLeaf {
                offset: 0,
                hash: Some(handcash_bitcoin::reverse_32(decode_hex(&forged_txid).unwrap().try_into().unwrap())),
                txid: true,
                duplicate: false,
            }]],
        });
        bump_beef.link_matching_bumps();
        let atomic_forged_bump = bump_beef.to_atomic_bytes(&forged_txid).unwrap();
        let r3 = super::dispatch_brc100_request(&svc, "POST", "/internalizeAction", &headers, &json!({ "tx": atomic_forged_bump, "outputs": remittance }).to_string());
        assert_eq!(r3.status, 400, "forged BUMP must be rejected: {}", r3.body);

        // Wallet balance MUST remain 0 sats.
        let bal = svc.engine.runtime_handle().block_on(svc.engine.read_balance(&summary.account_id, summary.generation)).unwrap();
        assert_eq!(bal.displayed_sats, 0);

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn w42_resolve_and_verify_cloud_handle_verifies_brc169_binding() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let certifier_sk = SecretKeyBytes::from_hex("2641016ccb8e5602f53467fd6a8d91e2c58d44b8f727bd843da3f5f71e79e4c8").unwrap();
        let certifier_pub = certifier_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let alice_ik = SecretKeyBytes::random().public_key_hex().unwrap().to_ascii_lowercase();
        let valid_cert = sign_test_handle_cert(&certifier_sk, "alice", HOME_HANDLE_DOMAIN, &alice_ik);
        let mut forged_cert = valid_cert.clone();
        forged_cert["signature"] = json!("3044022000");

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let ik_srv = alice_ik.clone();
        let srv = std::thread::spawn(move || {
            for i in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf);
                let cert_body = if i == 0 { &valid_cert } else { &forged_cert };
                let body = json!({
                    "handle": "alice",
                    "domain": HOME_HANDLE_DOMAIN,
                    "identityKey": ik_srv,
                    "certificate": cert_body,
                    "messagebox": "https://brc-cloud.handcash.io",
                })
                .to_string();
                let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let base = format!("http://{addr}");
        let ok = resolve_and_verify_cloud_handle_with_base("$alice", &base, &certifier_pub).unwrap();
        assert_eq!(ok.identity_key, alice_ik);
        assert_eq!(ok.domain, HOME_HANDLE_DOMAIN);
        assert_eq!(ok.messagebox.as_deref(), Some("https://brc-cloud.handcash.io"));

        let err = resolve_and_verify_cloud_handle_with_base("$alice", &base, &certifier_pub).unwrap_err();
        assert!(err.contains("certificate verification"), "err={err}");
        srv.join().unwrap();
    }

    #[test]
    fn brc100_action_reply_payload_exposes_queued_for_retry_state() {
        let base_res = |delivery_state| handcash_engine::SendBsvResult {
            txid: "aa".repeat(32),
            atomic_beef: vec![1, 2, 3],
            fee_sats: 100,
            change_sats: Some(900),
            broadcast_verdict: None,
            delivery_state,
        };

        // HC-S30-02 / HC-S33-01: Signed-and-queued retryable broadcast returns explicit
        // pending status ("sending" / "queuedForRetry") rather than an error.
        let queued = brc100_action_reply_payload(
            &base_res(handcash_engine::SendDeliveryState::QueuedForRetry {
                reason: "arcade 503 timeout".into(),
            }),
            false,
            true,
        );
        assert_eq!(queued["broadcastStatus"], "queuedForRetry");
        assert_eq!(queued["retryReason"], "arcade 503 timeout");
        assert_eq!(queued["sendWithResults"][0]["status"], "sending");
        assert_eq!(queued["noSend"], false);

        let accepted = brc100_action_reply_payload(
            &base_res(handcash_engine::SendDeliveryState::Accepted {
                provider: "arcade".into(),
                status_code: 200,
            }),
            false,
            false,
        );
        assert_eq!(accepted["broadcastStatus"], "accepted");
        assert_eq!(accepted["sendWithResults"][0]["status"], "unproven");
        assert!(accepted.get("noSend").is_none());

        let no_send = brc100_action_reply_payload(
            &base_res(handcash_engine::SendDeliveryState::NotBroadcast),
            true,
            true,
        );
        assert_eq!(no_send["broadcastStatus"], "notBroadcast");
        assert!(no_send.get("sendWithResults").is_none());
        assert_eq!(no_send["noSend"], true);
    }

    #[test]
    fn newly_minted_dapp_item_stays_unproven_without_brc150_proof() {
        let dir = std::env::temp_dir().join(format!("hc-s44-02-{}", crate::state::now_ms()));
        let _ = std::fs::remove_dir_all(&dir);
        let svc = AppServices::open_in(dir.clone(), false).expect("open services");
        let (summary, _) = svc
            .create_vault("alice", "StrongPass123!", "main")
            .expect("create vault");
        let txid = "ab".repeat(32);
        let outpoint = format!("{txid}.0");
        svc.engine
            .runtime_handle()
            .block_on(svc.engine.upsert_utxo_with_script(
                &summary.account_id,
                summary.generation,
                handcash_storage::UtxoRecord {
                    outpoint: outpoint.clone(),
                    txid: txid.clone(),
                    vout: 0,
                    satoshis: 1,
                    basket: "1sat".to_string(),
                    state: handcash_storage::UtxoState::Spendable,
                    is_change: false,
                    derivation_json: None,
                    script_blob_hash: None,
                    spent_by_txid: None,
                },
                Some(vec![0x6a]),
            ))
            .expect("upsert 1sat utxo");
        persist_and_record_item_output(
            &svc,
            &summary,
            &txid,
            0,
            "1sat",
            &[0x6a],
            None,
            None,
            None,
            &[],
            Some("dApp Mint"),
            Some("https://evil.example"),
            "mint-collectable",
        );
        let snap = svc.read_snapshot();
        let item = snap
            .items
            .iter()
            .find(|i| i.outpoint == format!("{txid}.0"))
            .expect("item recorded");
        assert_eq!(item.authenticity_status, "unproven");
        assert_eq!(item.verified_at_ms, None);
        assert_eq!(item.issuer_key, None);

        let glb = crate::handle_card_3d::build_minimal_card_glb();
        let mut ord_glb = vec![0x00, 0x63, 3];
        ord_glb.extend_from_slice(b"ord");
        ord_glb.push(0x51);
        ord_glb.push(17);
        ord_glb.extend_from_slice(b"model/gltf-binary");
        ord_glb.push(0x00);
        if glb.len() <= 0xff {
            ord_glb.push(0x4c);
            ord_glb.push(glb.len() as u8);
        } else {
            ord_glb.push(0x4d);
            ord_glb.extend_from_slice(&(glb.len() as u16).to_le_bytes());
        }
        ord_glb.extend_from_slice(&glb);
        ord_glb.push(0x68);
        let txid2 = "ef".repeat(32);
        let outpoint2 = format!("{txid2}.0");
        let issuer_ik = format!("02{}", "ab".repeat(32));
        let ci = json!({ "issuerIdentityKey": issuer_ik }).to_string();
        svc.engine
            .runtime_handle()
            .block_on(svc.engine.upsert_utxo_with_script(
                &summary.account_id,
                summary.generation,
                handcash_storage::UtxoRecord {
                    outpoint: outpoint2.clone(),
                    txid: txid2.clone(),
                    vout: 0,
                    satoshis: 1,
                    basket: "1sat".to_string(),
                    state: handcash_storage::UtxoState::Spendable,
                    is_change: false,
                    derivation_json: None,
                    script_blob_hash: None,
                    spent_by_txid: None,
                },
                Some(ord_glb.clone()),
            ))
            .expect("upsert glb 1sat utxo");
        persist_and_record_item_output(
            &svc,
            &summary,
            &txid2,
            0,
            "1sat",
            &ord_glb,
            None,
            None,
            Some(&ci),
            &[],
            Some("3D Card"),
            Some("https://example.com"),
            "receive-collectable",
        );
        let snap2 = svc.read_snapshot();
        let glb_item = snap2
            .items
            .iter()
            .find(|i| i.outpoint == outpoint2)
            .expect("glb item recorded");
        assert_eq!(glb_item.authenticity_status, "unproven");
        assert_eq!(glb_item.verified_at_ms, None);
        assert_eq!(glb_item.issuer_key.as_deref(), Some(issuer_ik.as_str()));
        assert_eq!(glb_item.mime, "model/gltf-binary");
        assert!(snap2
            .item_art
            .get(&outpoint2)
            .is_some_and(|u| u.starts_with("data:model/gltf-binary;base64,")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wallet_identity_proof_normalizes_bridge_origin_and_preserves_origin_binding() {
        let _perm_lock = lock_pending_permissions_for_test();
        assert_eq!(
            super::normalize_identity_proof_origin("https://brc-cloud.bcryderman.workers.dev"),
            "brc-cloud.bcryderman.workers.dev"
        );
        assert_eq!(
            super::normalize_identity_proof_origin("https://www.brc-cloud.com"),
            "brc-cloud.com"
        );
        assert_eq!(
            super::normalize_identity_proof_origin("https://WWW.BRC-CLOUD.COM:443"),
            "brc-cloud.com"
        );
        assert_eq!(
            super::normalize_identity_proof_origin("https://www.example.com:8443"),
            "example.com:8443"
        );
        assert_eq!(
            super::normalize_identity_proof_origin("http://localhost:8787"),
            "localhost:8787"
        );
        assert_eq!(
            super::normalize_identity_proof_origin("originator:https://brc-cloud.bcryderman.workers.dev"),
            "brc-cloud.bcryderman.workers.dev"
        );
        assert_eq!(
            super::normalize_identity_proof_origin("originator:https://www.market.handcash.io"),
            "market.handcash.io"
        );
        assert_eq!(
            super::normalize_identity_proof_origin("chrome-extension://abcdefghijklmnop"),
            "abcdefghijklmnop"
        );
        let app_principal = format!("app:02{}", "ab".repeat(32));
        assert_eq!(
            super::normalize_identity_proof_origin(&app_principal),
            app_principal
        );

        let dir = std::env::temp_dir().join(format!(
            "hc-brc100-idproof-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let _ = svc
            .create_vault("IdProof", "Strong-test-password-99!", "main")
            .unwrap();
        let now = crate::state::now_ms();

        let make_proof_body = |origin: &str, key_id: &str, nonce: &str, purpose: &str| {
            let challenge = format!(
                "{{\"domain\":\"handcash-wallet-identity-proof\",\"version\":1,\"origin\":{},\"nonce\":{},\"issuedAt\":{},\"expiresAt\":{},\"purpose\":{}}}",
                serde_json::to_string(origin).unwrap(),
                serde_json::to_string(nonce).unwrap(),
                now,
                now + 120_000,
                serde_json::to_string(purpose).unwrap(),
            );
            json!({
                "data": challenge.as_bytes().to_vec(),
                "protocolID": [2, "wallet identity proof"],
                "keyID": key_id,
                "counterparty": "anyone",
            })
        };

        // 1. Live BRC-CLOUD https origin (workers.dev) with bare normalized host keyID succeeds and verifies.
        let mut brc_headers = HashMap::new();
        brc_headers.insert("origin".into(), "https://brc-cloud.bcryderman.workers.dev".into());
        let brc_body = make_proof_body(
            "brc-cloud.bcryderman.workers.dev",
            "identity-proof:brc-cloud.bcryderman.workers.dev",
            "334329cdcc2db615434c106c21bb85693077",
            "Sign in to the HandCash handle market",
        );
        let signed = super::dispatch_brc100_request(
            &svc,
            "POST",
            "/createSignature",
            &brc_headers,
            &brc_body.to_string(),
        );
        assert_eq!(signed.status, 200, "body={}", signed.body);
        let sig_val: Value = serde_json::from_str(&signed.body).unwrap();
        let verified = super::dispatch_brc100_request(
            &svc,
            "POST",
            "/verifySignature",
            &brc_headers,
            &json!({
                "data": brc_body["data"],
                "signature": sig_val["signature"],
                "protocolID": [2, "wallet identity proof"],
                "keyID": "identity-proof:brc-cloud.bcryderman.workers.dev",
                "counterparty": "anyone",
                "forSelf": true,
            })
            .to_string(),
        );
        assert_eq!(verified.status, 200, "verify={}", verified.body);
        let ver_val: Value = serde_json::from_str(&verified.body).unwrap();
        assert_eq!(ver_val["valid"], true);

        // 2. Leading www. and non-default localhost port normalize identically to TS Desktop and BRC-CLOUD.
        for (header_key, header_val, norm) in [
            ("origin", "https://www.brc-cloud.com", "brc-cloud.com"),
            ("origin", "http://localhost:8787", "localhost:8787"),
            ("originator", "brc-cloud.bcryderman.workers.dev", "brc-cloud.bcryderman.workers.dev"),
        ] {
            let mut h = HashMap::new();
            h.insert(header_key.into(), header_val.into());
            let req = make_proof_body(
                norm,
                &format!("identity-proof:{norm}"),
                "Ib5trudIquhb6NKIHBXycBY9",
                "Sign in to the HandCash log dashboard",
            );
            let res = super::dispatch_brc100_request(&svc, "POST", "/createSignature", &h, &req.to_string());
            assert_eq!(res.status, 200, "origin={header_val} body={}", res.body);
        }

        // 3. Cross-origin spoof is still rejected.
        let mut evil_headers = HashMap::new();
        evil_headers.insert("origin".into(), "https://evil.example".into());
        let spoof = super::dispatch_brc100_request(
            &svc,
            "POST",
            "/createSignature",
            &evil_headers,
            &brc_body.to_string(),
        );
        assert_eq!(spoof.status, 400);
        assert!(spoof.body.contains("INVALID_IDENTITY_PROOF"), "spoof={}", spoof.body);
        assert!(spoof.body.contains("Identity proof keyID does not match the requesting origin."));

        // 4. Including scheme in keyID is rejected (bare normalized host only).
        let scheme_body = make_proof_body(
            "https://brc-cloud.bcryderman.workers.dev",
            "identity-proof:https://brc-cloud.bcryderman.workers.dev",
            "Ib5trudIquhb6NKIHBXycBY9",
            "Sign in to the HandCash log dashboard",
        );
        let scheme_res = super::dispatch_brc100_request(
            &svc,
            "POST",
            "/createSignature",
            &brc_headers,
            &scheme_body.to_string(),
        );
        assert_eq!(scheme_res.status, 400);
        assert!(scheme_res.body.contains("INVALID_IDENTITY_PROOF"), "scheme={}", scheme_res.body);

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn github_issues_70_71_73_74_regression_suite() {
        let _perm_lock = lock_pending_permissions_for_test();
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-brc100-issues-{nanos}"));
        let svc = Arc::new(AppServices::open_in(dir.clone(), false).unwrap());
        let (summary, _) = svc.create_vault("IssueTest", "Strong-test-password-99!", "main").unwrap();

        // #74: Pairwise identity key is deterministic per origin, unlinkable across origins, and distinct from account key.
        let h_a = HashMap::from([("origin".into(), "https://alpha.example".into())]);
        let h_b = HashMap::from([("origin".into(), "https://beta.example".into())]);
        let r_a1 = super::dispatch_brc100_request(&svc, "POST", "/getPublicKey", &h_a, &json!({"identityKey": true, "identityScope": "pairwise"}).to_string());
        let r_a2 = super::dispatch_brc100_request(&svc, "POST", "/getPublicKey", &HashMap::from([("origin".into(), "https://alpha.example".into()), ("X-HandCash-Identity-Scope".into(), "pairwise".into())]), &json!({"identityKey": true}).to_string());
        let r_b = super::dispatch_brc100_request(&svc, "POST", "/getPublicKey", &h_b, &json!({"identityKey": true, "identityScope": "pairwise"}).to_string());
        assert_eq!(r_a1.status, 200);
        assert_eq!(r_a2.status, 200);
        assert_eq!(r_b.status, 200);
        let pk_a1 = serde_json::from_str::<Value>(&r_a1.body).unwrap()["publicKey"].as_str().unwrap().to_string();
        let pk_a2 = serde_json::from_str::<Value>(&r_a2.body).unwrap()["publicKey"].as_str().unwrap().to_string();
        let pk_b = serde_json::from_str::<Value>(&r_b.body).unwrap()["publicKey"].as_str().unwrap().to_string();
        assert_eq!(pk_a1, pk_a2, "pairwise key must be deterministic");
        assert_ne!(pk_a1, pk_b, "pairwise keys must differ across origins");
        assert_ne!(pk_a1, summary.identity_key, "pairwise key must differ from account identity key");
        let r_bad_scope = super::dispatch_brc100_request(&svc, "POST", "/getPublicKey", &h_a, &json!({"identityKey": true, "identityScope": "bogus"}).to_string());
        assert_eq!(r_bad_scope.status, 400);

        // #70: proveCertificate prompt surfaces verifier and fieldsToReveal.
        let prove_view = super::build_prompt_view(
            &svc,
            99,
            "https://alpha.example",
            "proveCertificate",
            &json!({
                "verifier": "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798",
                "fieldsToReveal": ["email", "handle"],
                "certificate": { "type": "brc169-handle" }
            }),
            true,
        );
        assert!(prove_view.summary.contains("email, handle"), "summary={}", prove_view.summary);
        assert!(prove_view.details.iter().any(|d| d.contains("Verifier: 0279be66")), "details={:?}", prove_view.details);
        assert!(prove_view.details.iter().any(|d| d.contains("Fields to reveal: email, handle")), "details={:?}", prove_view.details);
        assert!(prove_view.details.iter().any(|d| d.contains("Certificate type: brc169-handle")), "details={:?}", prove_view.details);

        // #70/#71: sendCoins prompt and pre-consent validation.
        let coin_view = super::build_prompt_view(
            &svc,
            100,
            "https://alpha.example",
            "sendCoins",
            &json!({
                "chain": "ltc",
                "address": "ltc1qw508d6qejxtdg4y5r3zarvary0c5xw7kgmn4n9",
                "amount": 50_000_000,
                "reference": "order-7",
                "description": "Claim reward"
            }),
            true,
        );
        assert!(coin_view.amount_primary.is_some());
        assert!(coin_view.details.iter().any(|d| d.contains("ltc1qw508")));
        assert!(coin_view.details.iter().any(|d| d.contains("Reference: order-7")));

        // Invalid reference (empty, overlong, control char), both address+identityKey, and identityKey-only return 400 COIN_BAD_ARGS.
        for bad_body in [
            json!({"chain": "ltc", "address": "ltc1qw508d6qejxtdg4y5r3zarvary0c5xw7kgmn4n9", "amount": 1000, "reference": "   "}),
            json!({"chain": "ltc", "address": "ltc1qw508d6qejxtdg4y5r3zarvary0c5xw7kgmn4n9", "amount": 1000, "reference": "a".repeat(129)}),
            json!({"chain": "ltc", "address": "ltc1qw508d6qejxtdg4y5r3zarvary0c5xw7kgmn4n9", "amount": 1000, "reference": "ord\n1"}),
            json!({"chain": "ltc", "address": "ltc1qw508d6qejxtdg4y5r3zarvary0c5xw7kgmn4n9", "identityKey": summary.identity_key, "amount": 1000}),
            json!({"chain": "ltc", "identityKey": summary.identity_key, "amount": 1000}),
        ] {
            let err = super::validate_coin_send_params("sendCoins", &bad_body).expect("must fail validation");
            assert_eq!(err.status, 400);
            assert!(err.body.contains("COIN_BAD_ARGS"), "body={}", err.body);
        }

        // #73: UTC calendar month start helper.
        // 2026-12-22T15:30:00Z = 1797953400000 ms -> 2026-12-01T00:00:00Z = 1796083200000 ms
        assert_eq!(super::utc_calendar_month_start_ms(1_797_953_400_000), 1_796_083_200_000);
        // 2024-02-29T23:59:59Z (leap year) = 1709251199000 ms -> 2024-02-01T00:00:00Z = 1706745600000 ms
        assert_eq!(super::utc_calendar_month_start_ms(1_709_251_199_000), 1_706_745_600_000);

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn multi_handle_ownership_retains_certs_and_resurfaces_overwritten_ipt() {
        let _perm_lock = lock_pending_permissions_for_test();
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-multi-handle-{nanos}"));
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (summary, _) = svc.create_vault("multihandle", "password1234", "main").unwrap();
        let deriver = svc
            .session
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .deriver
            .clone();

        // Simulate an earlier $brandonc IPT handle whose single-slot key was overwritten,
        // leaving only its durable handle-ipt:* activity record.
        let brandon_ipt = ClaimedHandleIpt {
            asset_id: format!("{}_0", "aa".repeat(32)),
            outpoint: format!("{}_0", "bb".repeat(32)),
            txid: Some("bb".repeat(32)),
            deploy_outpoint: None,
            beacon_outpoint: None,
            issuer_identity_key: Some(HOME_HANDLE_CERTIFIER_PUB.to_string()),
            fee_mode: None,
        };
        record_claimed_handle_ipt_activity(&svc, &summary, "brandonc", &brandon_ipt, "handcash");

        // Claim a second handle via upsert_claimed_cloud_handle.
        let second = ClaimedHandleState {
            handle: "second".into(),
            display: format!("@second@{HOME_HANDLE_DOMAIN}"),
            identity_key: summary.identity_key.to_ascii_lowercase(),
            claimed_at: 2_000_000,
            certificate: None,
            ipt: None,
        };
        upsert_claimed_cloud_handle(&svc, &summary, &second);

        // Both $second and re-surfaced $brandonc must appear in claimed_handles_for & IdentityCards.
        let handles = svc.claimed_handles_for(&summary.chain, summary.account_index, &summary.identity_key);
        assert_eq!(handles.len(), 2, "handles={handles:?}");
        assert!(handles.iter().any(|h| h.handle == "second"));
        let brandon = handles.iter().find(|h| h.handle == "brandonc").expect("brandonc re-surfaced");
        assert_eq!(brandon.ipt.as_ref().map(|i| i.asset_id.as_str()), Some(brandon_ipt.asset_id.as_str()));

        let cards = svc.build_identity_cards(&summary);
        assert_eq!(cards.len(), 3, "expected key + 2 handle cards");
        assert!(cards.iter().any(|c| c.kind == "handle" && c.title == "$brandonc" && c.ipt_asset_id.is_some()));
        assert!(cards.iter().any(|c| c.kind == "handle" && c.title == "$second"));

        // Syncing two distinct BRC-169 handle certificates must keep BOTH instead of relinquishing the first.
        let certifier_sk = SecretKeyBytes::from_hex("0000000000000000000000000000000000000000000000000000000000000017").unwrap();
        let certifier_pub = certifier_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let s1 = "11".repeat(32);
        let s2 = "22".repeat(32);
        let c1 = make_signed_brc52_wallet_cert(&certifier_sk, &summary.identity_key, BRC169_HANDLE_CERT_TYPE, "brandonc", &s1);
        let c2 = make_signed_brc52_wallet_cert(&certifier_sk, &summary.identity_key, BRC169_HANDLE_CERT_TYPE, "second", &s2);
        assert!(sync_held_handle_certificate(&svc, &summary.identity_key, Some(&c1), &certifier_pub, Some(&deriver)));
        assert!(sync_held_handle_certificate(&svc, &summary.identity_key, Some(&c2), &certifier_pub, Some(&deriver)));
        let held = load_certificates(&svc, &summary.identity_key);
        assert_eq!(held.len(), 2, "must retain both handle certificates, got {held:?}");

        // Selecting $brandonc as default must persist it to primary slots, move it first,
        // mark only its card as is_default, and reject unowned handles.
        assert!(set_default_claimed_handle(&svc, &summary, "not-owned").is_err());
        let selected = set_default_claimed_handle(&svc, &summary, "brandonc")
            .expect("select owned handle as default");
        assert_eq!(selected.handle, "brandonc");
        let handles_after = svc.claimed_handles_for(&summary.chain, summary.account_index, &summary.identity_key);
        assert_eq!(handles_after[0].handle, "brandonc");
        assert_eq!(handles_after[1].handle, "second");
        let cards_after = svc.build_identity_cards(&summary);
        assert!(!cards_after[0].is_default, "key card must never be default");
        assert_eq!(cards_after[1].handle.as_deref(), Some("brandonc"));
        assert!(cards_after[1].is_default);
        assert_eq!(cards_after[2].handle.as_deref(), Some("second"));
        assert!(!cards_after[2].is_default);

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn make_signed_brc52_wallet_cert(
        certifier_sk: &SecretKeyBytes,
        subject_ik: &str,
        cert_type: &str,
        handle: &str,
        serial_hex: &str,
    ) -> Value {
        let certifier_pub = certifier_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let subject_lower = subject_ik.to_ascii_lowercase();
        let serial_b64 = BASE64.encode(decode_hex(serial_hex).unwrap());
        let certifier_deriver = KeyDeriver::new(certifier_sk.clone());
        let field_key = sha256(format!("fk:{serial_b64}:handle").as_bytes());
        let enc_sym = certifier_deriver
            .encrypt(
                (2, "certificate field encryption"),
                &format!("{serial_b64} handle"),
                Counterparty::PublicKeyHex(subject_lower.clone()),
                &field_key,
            )
            .unwrap();
        let mut unsigned = json!({
            "type": cert_type,
            "serialNumber": serial_b64,
            "subject": subject_lower,
            "certifier": certifier_pub,
            "revocationOutpoint": format!("{}.0", "00".repeat(32)),
            "fields": { "handle": handle },
            "keyringRevealer": "certifier",
            "keyringForSubject": { "handle": BASE64.encode(&enc_sym) },
        });
        let preimage = serialize_brc52_certificate_preimage(&unsigned).unwrap();
        let key_id = format!("{} {}", cert_type, serial_b64);
        let signing_key = certifier_deriver
            .derive_private_key((2, "certificate signature"), &key_id, Counterparty::Anyone)
            .unwrap();
        let sig = handcash_primitives::keys::sign_ecdsa_der(&signing_key, &sha256(&preimage)).unwrap();
        unsigned["signature"] = json!(encode_hex(&sig));
        unsigned
    }

    #[test]
    fn viewed_wallet_routes_get_public_key_and_fails_closed_on_claim() {
        let _perm_lock = lock_pending_permissions_for_test();
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-viewed-wallet-route-{nanos}"));
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (w0, _) = svc.create_vault("viewedroute", "password1234", "main").unwrap();
        let (_row1, w1) = svc.create_vault_account().expect("create wallet 1");
        svc.switch_vault_account(0).expect("switch back to wallet 0");
        assert_ne!(w0.identity_key, w1.identity_key);

        let store_key = format!("handcash.vault-accounts.v1:{}", w0.identity_key);
        let mut store_val: Value = serde_json::from_str(&svc.durable.get(&store_key).unwrap()).unwrap();
        if let Some(arr) = store_val.get_mut("accounts").and_then(Value::as_array_mut) {
            for item in arr.iter_mut() {
                if item.get("index").and_then(Value::as_u64) == Some(1) {
                    item.as_object_mut().unwrap().insert(
                        "holding".into(),
                        json!({ "kind": "elsewhere", "deviceId": "phone-1" }),
                    );
                }
            }
        }
        svc.durable.set(&store_key, &store_val.to_string(), false);
        svc.set_network_disabled(true);

        // Select Wallet 1 in view-only mode while Wallet 0 remains the signing session.
        svc.set_persisted_viewed_account_index(Some(1));
        let displayed = svc.active_display_session_summary().expect("displayed");
        assert_eq!(displayed.account_index, 1);
        assert_eq!(displayed.identity_key, w1.identity_key);

        // /getPublicKey (identityKey=true) must return Wallet 1's key, not Wallet 0's.
        let headers = HashMap::from([("origin".into(), "https://market.handcash.io".into())]);
        let pk_res = super::dispatch_brc100_request(
            &svc,
            "POST",
            "/getPublicKey",
            &headers,
            &json!({ "identityKey": true }).to_string(),
        );
        assert_eq!(pk_res.status, 200, "pk_res={}", pk_res.body);
        let pk_val: Value = serde_json::from_str(&pk_res.body).unwrap();
        assert_eq!(pk_val["publicKey"], w1.identity_key);

        // /claimCloudHandle while viewing Wallet 1 without remote move must fail closed
        // (409 ACCOUNT_MOVE_FAILED) and never write a handle onto Wallet 0.
        let claim_res = super::dispatch_brc100_request(
            &svc,
            "POST",
            "/claimCloudHandle",
            &headers,
            &json!({ "handle": "newhandle" }).to_string(),
        );
        assert_eq!(claim_res.status, 409, "claim_res={}", claim_res.body);
        assert!(claim_res.body.contains("ACCOUNT_MOVE_FAILED"), "body={}", claim_res.body);
        assert!(svc.claimed_handles_for(&w0.chain, w0.account_index, &w0.identity_key).is_empty());

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn get_public_key_single_connect_prompt_and_session_changed_does_not_grant() {
        let _perm_lock = lock_pending_permissions_for_test();
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-idkey-consent-{nanos}"));
        let svc = Arc::new(AppServices::open_in(dir.clone(), false).unwrap());
        let (w0, _) = svc.create_vault("idkeytest", "password1234", "main").unwrap();
        let origin = "https://single-prompt.example";
        let headers = HashMap::from([("origin".into(), origin.into())]);

        // 1. Unapproved origin calling getPublicKey(identityKey: true) prompts once (Connect).
        let svc_bg = Arc::clone(&svc);
        let h_bg = headers.clone();
        let worker = std::thread::spawn(move || {
            super::handle_brc100_request(
                &svc_bg,
                "POST",
                "/getPublicKey",
                &h_bg,
                &json!({ "identityKey": true }).to_string(),
            )
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            if let Some(modal) = super::current_pending_permission() {
                match modal {
                    super::PendingPermissionModal::Connect(v) => {
                        assert!(super::resolve_pending_permission(v.id, true));
                        break;
                    }
                    super::PendingPermissionModal::Action(v) => {
                        panic!("unexpected action prompt during initial connect: {}", v.method);
                    }
                }
            }
            assert!(std::time::Instant::now() < deadline, "connect prompt not published");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let first_reply = worker.join().unwrap();
        assert_eq!(first_reply.status, 200, "reply={}", first_reply.body);
        assert_eq!(
            serde_json::from_str::<Value>(&first_reply.body).unwrap()["publicKey"],
            w0.identity_key
        );
        assert!(super::current_pending_permission().is_none());

        // 2. Pre-connected origin without an in-session identity_key_grants entry prompts once,
        //    and if the session changes before approval completes, returns 403 SESSION_CHANGED
        //    without recording the grant.
        let origin2 = "https://late-switch.example";
        let headers2 = HashMap::from([("origin".into(), origin2.into())]);
        svc.save_connected_app(crate::state::ConnectedAppRecord {
            origin: origin2.into(),
            name: "late-switch.example".into(),
            connected_at: crate::state::now_ms(),
            accept_incoming_funds: Some(true),
            expires_at: None,
            origin_bound_in_app: false,
        })
        .unwrap();
        let grant_key2 = format!(
            "{:p}:{}:{}:{}|{}",
            &*svc,
            w0.identity_key,
            w0.account_id,
            w0.generation,
            super::canonical_origin_grant_key(origin2)
        );
        let svc_bg2 = Arc::clone(&svc);
        let h_bg2 = headers2.clone();
        let worker2 = std::thread::spawn(move || {
            super::handle_brc100_request(
                &svc_bg2,
                "POST",
                "/getPublicKey",
                &h_bg2,
                &json!({ "identityKey": true }).to_string(),
            )
        });
        let deadline2 = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            if let Some(modal) = super::current_pending_permission() {
                match modal {
                    super::PendingPermissionModal::Action(v) => {
                        assert_eq!(v.method, "getPublicKey");
                        // Switch active account before approving so SESSION_CHANGED triggers.
                        let _ = svc.create_vault_account().unwrap();
                        assert!(super::resolve_pending_permission(v.id, true));
                        break;
                    }
                    super::PendingPermissionModal::Connect(v) => {
                        panic!("unexpected connect prompt for persisted app: {}", v.origin);
                    }
                }
            }
            assert!(std::time::Instant::now() < deadline2, "action prompt not published");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let late_reply = worker2.join().unwrap();
        assert_eq!(late_reply.status, 403, "reply={}", late_reply.body);
        assert!(late_reply.body.contains("SESSION_CHANGED"), "reply={}", late_reply.body);
        assert!(
            !super::identity_key_grants()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&grant_key2),
            "late approval after session change must not insert identity_key_grants"
        );

        svc.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn format_error_chain_includes_nested_sources_and_dedups() {
        use std::fmt;
        #[derive(Debug)]
        struct ChainErr {
            msg: &'static str,
            src: Option<Box<ChainErr>>,
        }
        impl fmt::Display for ChainErr {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.msg)
            }
        }
        impl std::error::Error for ChainErr {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                self.src.as_deref().map(|e| e as &(dyn std::error::Error + 'static))
            }
        }
        let err = ChainErr {
            msg: "error sending request",
            src: Some(Box::new(ChainErr {
                msg: "error sending request",
                src: Some(Box::new(ChainErr {
                    msg: "operation timed out",
                    src: None,
                })),
            })),
        };
        assert_eq!(
            super::format_error_chain(&err),
            "error sending request: operation timed out"
        );
    }

    #[test]
    fn handle_resolve_retry_status_classifies_transient_only() {
        assert!(super::is_retryable_handle_resolve_status(429));
        assert!(super::is_retryable_handle_resolve_status(502));
        assert!(super::is_retryable_handle_resolve_status(503));
        assert!(super::is_retryable_handle_resolve_status(504));
        assert!(!super::is_retryable_handle_resolve_status(200));
        assert!(!super::is_retryable_handle_resolve_status(400));
        assert!(!super::is_retryable_handle_resolve_status(404));
        assert!(!super::is_retryable_handle_resolve_status(410));
    }

    #[test]
    fn in_app_grant_refuses_loopback_and_hides_is_authenticated() {
        let _perm_lock = lock_pending_permissions_for_test();
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-brc100-inapp-{nanos}"));
        let svc = Arc::new(AppServices::open_in(dir.clone(), false).unwrap());
        svc.create_vault("inappuser", "password1234", "main").unwrap();
        let owner = svc.active_display_session_summary().unwrap();
        let origin = "https://inapp.example";
        let headers = HashMap::from([("Origin".to_string(), origin.to_string())]);

        super::mark_in_app_grant_for_test(&svc, &owner, origin);

        // InApp transport sees the grant as authenticated.
        let in_app_auth = super::handle_brc100_request_with_transport(
            &svc,
            "POST",
            "/isAuthenticated",
            &headers,
            "{}",
            TransportClass::InApp,
        );
        assert_eq!(in_app_auth.status, 200);
        assert!(in_app_auth.body.contains("\"authenticated\":true"), "{}", in_app_auth.body);

        // Loopback probe on isAuthenticated returns authenticated: false (no origin existence oracle).
        let loopback_probe = super::handle_brc100_request_with_transport(
            &svc,
            "POST",
            "/isAuthenticated",
            &headers,
            "{}",
            TransportClass::Loopback,
        );
        assert_eq!(loopback_probe.status, 200);
        assert!(loopback_probe.body.contains("\"authenticated\":false"), "{}", loopback_probe.body);
        assert!(!loopback_probe.body.contains("ORIGIN_BOUND_IN_APP"), "{}", loopback_probe.body);

        // Loopback and NativeBound RPC calls refuse with 403 ORIGIN_BOUND_IN_APP without leaking origin/account.
        for transport in [TransportClass::Loopback, TransportClass::NativeBound] {
            let denied = super::handle_brc100_request_with_transport(
                &svc,
                "POST",
                "/getPublicKey",
                &headers,
                "{\"identityKey\":true}",
                transport,
            );
            assert_eq!(denied.status, 403, "{:?}: {}", transport, denied.body);
            assert!(denied.body.contains("ORIGIN_BOUND_IN_APP"), "{}", denied.body);
            assert!(!denied.body.contains("inapp.example"), "{}", denied.body);
            assert!(!denied.body.contains(&owner.account_id), "{}", denied.body);
        }

        // Malformed JSON does not echo raw payload content.
        let bad_json = super::handle_brc100_request_with_transport(
            &svc,
            "POST",
            "/getPublicKey",
            &headers,
            "{\"tok\":secret-token-xyz}",
            TransportClass::InApp,
        );
        assert_eq!(bad_json.status, 400);
        assert!(bad_json.body.contains("INVALID_JSON"), "{}", bad_json.body);
        assert!(!bad_json.body.contains("secret-token-xyz"), "{}", bad_json.body);

        // Revoking the session grant clears the in-app binding cleanly.
        super::revoke_session_grant(origin);
        let after_revoke = super::handle_brc100_request_with_transport(
            &svc,
            "POST",
            "/isAuthenticated",
            &headers,
            "{}",
            TransportClass::Loopback,
        );
        assert_eq!(after_revoke.status, 200);
        assert!(after_revoke.body.contains("\"authenticated\":false"), "{}", after_revoke.body);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn persisted_in_app_binding_survives_restart_without_memory_set() {
        let _perm_lock = lock_pending_permissions_for_test();
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-brc100-inapp-persist-{nanos}"));
        let svc = Arc::new(AppServices::open_in(dir.clone(), false).unwrap());
        svc.create_vault("inapppersist", "password1234", "main").unwrap();
        let origin = "https://persisted-inapp.example";
        let headers = HashMap::from([("Origin".to_string(), origin.to_string())]);

        svc.save_connected_app(crate::state::ConnectedAppRecord {
            origin: origin.to_string(),
            name: "Persisted InApp".to_string(),
            connected_at: crate::state::now_ms(),
            accept_incoming_funds: Some(true),
            expires_at: None,
            origin_bound_in_app: true,
        })
        .unwrap();

        // Explicitly clear in-memory grants to simulate process restart.
        super::revoke_session_grant(origin);

        let loopback_auth = super::handle_brc100_request_with_transport(
            &svc,
            "POST",
            "/isAuthenticated",
            &headers,
            "{}",
            TransportClass::Loopback,
        );
        assert_eq!(loopback_auth.status, 200);
        assert!(loopback_auth.body.contains("\"authenticated\":false"), "{}", loopback_auth.body);

        let loopback_rpc = super::handle_brc100_request_with_transport(
            &svc,
            "POST",
            "/getPublicKey",
            &headers,
            "{\"identityKey\":true}",
            TransportClass::Loopback,
        );
        assert_eq!(loopback_rpc.status, 403);
        assert!(loopback_rpc.body.contains("ORIGIN_BOUND_IN_APP"), "{}", loopback_rpc.body);

        let in_app_auth = super::handle_brc100_request_with_transport(
            &svc,
            "POST",
            "/isAuthenticated",
            &headers,
            "{}",
            TransportClass::InApp,
        );
        assert_eq!(in_app_auth.status, 200);
        assert!(in_app_auth.body.contains("\"authenticated\":true"), "{}", in_app_auth.body);

        let _ = std::fs::remove_dir_all(dir);
    }
}
