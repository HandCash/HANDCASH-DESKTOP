// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! In-process Rust BRC-100 HTTP/HTTPS direct handler for `handcash-native`.
//!
//! Answers BRC-100 requests on `:3321` / `:2121` directly using `KeyDeriver` and
//! `WalletEngine` with zero WebView round-trips.

use crate::state::{AppServices, APP_VERSION};
use handcash_primitives::encoding::encode_hex;
use handcash_primitives::keys::{reserved_key_refusal, Counterparty};
use handcash_shell::bridge_protocol::BridgeReply;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

pub fn install_direct_handler(services: &Arc<AppServices>) {
    let svc = Arc::clone(services);
    services
        .brc100
        .set_direct_handler(move |method, path, headers, body| {
            handle_brc100_request(&svc, method, path, headers, body)
        });
}

/// BRC-100 `/getVersion` string guaranteed to satisfy `@bsv/sdk`'s
/// `WalletResultValidation` length constraint (7..=30 UTF-8 bytes) even if
/// `HANDCASH_PACKAGE_VERSION` is a short semver like `0.1.0` or `2.0.0`.
pub fn brc100_version() -> String {
    let raw = format!("handcash-{APP_VERSION}");
    if raw.len() <= 30 {
        raw
    } else {
        raw.chars().take(30).collect()
    }
}

fn json_reply(status: u16, value: Value) -> BridgeReply {
    BridgeReply {
        status,
        body: value.to_string(),
    }
}

fn err_reply(status: u16, code: &str, message: &str) -> BridgeReply {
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

pub fn handle_brc100_request(
    services: &AppServices,
    http_method: &str,
    path: &str,
    headers: &HashMap<String, String>,
    body_str: &str,
) -> BridgeReply {
    let endpoint = path.split('?').next().unwrap_or(path).trim_matches('/');
    if matches!(endpoint, "getVersion" | "getNetwork" | "getHeight" | "getHeaderForHeight" | "health") {
        return dispatch_brc100_request(services, http_method, path, headers, body_str);
    }
    let origin = match request_origin(headers) {
        Some(origin) => origin,
        None => return err_reply(403, "INVALID_ORIGIN", "A valid caller origin is required."),
    };
    let Some(owner) = services.current_session_summary() else {
        if endpoint == "isAuthenticated" {
            return json_reply(200, json!({ "authenticated": false }));
        }
        return err_reply(401, "WALLET_LOCKED", "Unlock HandCash first.");
    };
    let origin_host = normalize_origin_host(&origin);
    let session_grant_key = format!(
        "{:p}:{}:{}:{}:{}",
        services, owner.identity_key, owner.account_id, owner.generation, origin_host
    );
    let has_session_grant = connection_grants()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(&session_grant_key);
    let mut persisted_app = if !has_session_grant || endpoint == "internalizeAction" {
        services.find_connected_app_by_host(&origin_host)
    } else {
        None
    };
    let connected = has_session_grant || persisted_app.is_some();
    if endpoint == "isAuthenticated" {
        return json_reply(200, json!({ "authenticated": connected }));
    }
    let body_val: Value = if body_str.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(body_str).unwrap_or_else(|_| json!({}))
    };
    if !connected {
        let outcome = request_consent(services, &origin, "waitForAuthentication", &body_val, false);
        if !outcome.approved {
            return err_reply(403, "PERMISSION_DENIED", "Connection was not approved.");
        }
        // Never persist or grant a late approval onto a different account/session.
        if !services.current_session_summary().is_some_and(|now| {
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
                .insert(session_grant_key);
        } else {
            let now = crate::state::now_ms();
            let record = crate::state::ConnectedAppRecord {
                origin: origin.clone(),
                name: app_display_name(&origin),
                connected_at: now,
                accept_incoming_funds: Some(true),
                expires_at: grant_expiry_ms(duration, now),
            };
            let _ = services.save_connected_app(record.clone());
            persisted_app = Some(record);
            connection_grants()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(session_grant_key);
        }
    }
    if let Some(refusal_reply) = pre_dispatch_refusal(services, &owner, &origin, endpoint, &body_val) {
        return refusal_reply;
    }
    let auto_accept_receive = endpoint == "internalizeAction"
        && persisted_app
            .as_ref()
            .and_then(|a| a.accept_incoming_funds)
            .unwrap_or(true);
    if sensitive_method(endpoint) && !auto_accept_receive {
        let outcome = request_consent(services, &origin, endpoint, &body_val, true);
        if !outcome.approved {
            return err_reply(403, "PERMISSION_DENIED", "Action was not approved.");
        }
    }
    // Never apply a late approval to another account or a newly unlocked session.
    if !services.current_session_summary().is_some_and(|now| {
        now.identity_key == owner.identity_key
            && now.account_id == owner.account_id
            && now.generation == owner.generation
    }) {
        return err_reply(403, "SESSION_CHANGED", "Wallet session changed during approval.");
    }
    dispatch_brc100_request(services, http_method, path, headers, body_str)
}

/// Normalize an origin URL or bare host to a lowercase host[:port] key (1:1 with `normalizeAppHost`).
pub fn normalize_origin_host(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Ok(url) = reqwest::Url::parse(trimmed) {
        if let Some(host) = url.host_str() {
            let h = host.to_ascii_lowercase();
            return match url.port() {
                Some(p) => format!("{h}:{p}"),
                None => h,
            };
        }
    }
    trimmed
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .split('/')
        .next()
        .unwrap_or(trimmed)
        .to_ascii_lowercase()
}

fn app_display_name(origin: &str) -> String {
    let host = normalize_origin_host(origin);
    host.strip_prefix("www.").unwrap_or(&host).to_string()
}

fn plaintext_host_allowed(hostname: &str) -> bool {
    let host = hostname.trim_matches(|c| c == '[' || c == ']').to_ascii_lowercase();
    if host == "localhost" || host.ends_with(".localhost") || host == "::1" || host.ends_with(".local") {
        return true;
    }
    let parts: Vec<u8> = host.split('.').filter_map(|p| p.parse::<u8>().ok()).collect();
    if parts.len() != 4 {
        return false;
    }
    let (a, b) = (parts[0], parts[1]);
    a == 127 || a == 10 || (a == 192 && b == 168) || (a == 172 && (16..=31).contains(&b)) || (a == 169 && b == 254)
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
fn request_origin(headers: &HashMap<String, String>) -> Option<String> {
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
    match url.scheme() {
        "https" => Some(url.origin().ascii_serialization()),
        "http" if plaintext_host_allowed(host) => Some(url.origin().ascii_serialization()),
        _ => None,
    }
}

fn sensitive_method(method: &str) -> bool {
    // Only explicitly connected reads are silent. New methods fail closed.
    !matches!(method, "waitForAuthentication" | "getPublicKey" | "getBalance"
        | "listActions" | "listBntAssets" | "listCountersignedAssets" | "verifyHmac" | "verifySignature" | "listCertificates"
        | "discoverByIdentityKey" | "discoverByAttributes"
        | "verifyMarketListingProvenance" | "getMarketListingStatus"
        | "markMarketListingPublished" | "markMarketListingPublishFailed")
}

/// Refusals that must fail immediately before prompting the user for action consent.
fn pre_dispatch_refusal(
    services: &AppServices,
    summary: &crate::state::SessionSummary,
    origin: &str,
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
    if let Some(reason) = reserved_key_refusal(endpoint, proto_name, cp, Some(identity_key)) {
        return Some(err_reply(
            403,
            "RESERVED_KEY_REFUSED",
            &format!("Refused access to reserved wallet key ({reason})."),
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
        "createMarketListingAdvert" => {
            if let Err(reply) = crate::market_native::preflight_create_market_listing_advert(services, summary, origin, body) {
                return Some(reply);
            }
        }
        "createMarketPurchaseIntent"
        | "verifyMarketListingProvenance"
        | "getMarketListingStatus"
        | "markMarketListingPublished"
        | "markMarketListingPublishFailed" => {
            if let Err(reply) = crate::market_native::preflight_market_origin_only(services, origin) {
                return Some(reply);
            }
        }
        "purchaseMarketListing" => {
            if let Err(reply) = crate::market_native::preflight_purchase_market_listing(services, summary, origin, body) {
                return Some(reply);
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

/// Immediately clear any in-memory session grant for `origin` when disconnected.
pub fn revoke_session_grant(origin: &str) {
    let needle = format!(":{} ", normalize_origin_host(origin));
    let suffix = format!(":{}", normalize_origin_host(origin));
    let _ = needle;
    connection_grants()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|k| !k.ends_with(&suffix));
}

fn dispatch_brc100_request(
    services: &AppServices,
    _http_method: &str,
    path: &str,
    headers: &HashMap<String, String>,
    body_str: &str,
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
            return json_reply(200, json!({ "ok": true, "version": brc100_version() }));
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

    let origin_str = request_origin(headers).unwrap_or_default();
    if let Some(refusal_reply) = pre_dispatch_refusal(services, &summary, &origin_str, &endpoint, &body) {
        return refusal_reply;
    }

    match endpoint.as_str() {
        "getHeight" => {
            match services
                .engine
                .runtime_handle()
                .block_on(
                    services
                        .engine
                        .sync_headers(&summary.account_id, summary.generation),
                )
                .ok()
                .flatten()
            {
                Some(h) if h >= 1 => json_reply(200, json!({ "height": h })),
                _ => err_reply(
                    503,
                    "HEADER_HEIGHT_UNAVAILABLE",
                    "Current block height is not yet available.",
                ),
            }
        }
        "getBalance" => {
            match services.engine.runtime_handle().block_on(
                services
                    .engine
                    .read_balance(&summary.account_id, summary.generation),
            ) {
                Ok(bal) => json_reply(200, json!(bal)),
                Err(e) => err_reply(500, "ENGINE_ERROR", &e.to_string()),
            }
        }
        "getPublicKey" => {
            if body
                .get("identityKey")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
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
            match services
                .engine
                .runtime_handle()
                .block_on(services.engine.read_activity_page(
                    &summary.account_id,
                    summary.generation,
                    None,
                    limit,
                )) {
                Ok(page) => json_reply(
                    200,
                    json!({
                        "totalActions": page.total,
                        "actions": page.rows,
                    }),
                ),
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
                        || c.get("certifier").and_then(Value::as_str).is_some_and(|x| certifiers.iter().any(|q| q == x));
                    let type_ok = types.is_empty()
                        || c.get("type").and_then(Value::as_str).is_some_and(|x| types.iter().any(|q| q == x));
                    cert_ok && type_ok
                })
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
            let serial = body
                .get("serialNumber")
                .and_then(Value::as_str)
                .map(ToString::to_string)
                .unwrap_or_else(|| encode_hex(&handcash_primitives::encoding::sha256(format!("{cert_type}:{certifier}:{}", crate::state::now_ms()).as_bytes())[..16]));
            let cert = json!({
                "type": cert_type,
                "serialNumber": serial,
                "subject": summary.identity_key,
                "certifier": certifier,
                "revocationOutpoint": body.get("revocationOutpoint").cloned().unwrap_or_else(|| json!("0000000000000000000000000000000000000000000000000000000000000000.0")),
                "fields": body.get("fields").cloned().unwrap_or_else(|| json!({})),
                "signature": body.get("signature").cloned().unwrap_or_else(|| json!("")),
            });
            let mut certs = load_certificates(services, &summary.identity_key);
            certs.retain(|c| c.get("serialNumber") != cert.get("serialNumber"));
            certs.push(cert.clone());
            save_certificates(services, &summary.identity_key, &certs);
            json_reply(200, cert)
        }
        "proveCertificate" => {
            let serial = body
                .get("certificate")
                .and_then(|c| c.get("serialNumber"))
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
            let mut keyring = serde_json::Map::new();
            for field in fields_to_reveal {
                let cp = Counterparty::parse(Some(verifier), true);
                let key_id = format!("{serial} {field}");
                if let Ok(mac) = deriver.create_hmac((2, "certificate field encryption"), &key_id, cp, field.as_bytes()) {
                    keyring.insert(field, json!(encode_hex(&mac)));
                }
            }
            json_reply(200, json!({ "keyringForVerifier": keyring }))
        }
        "relinquishCertificate" => {
            let serial = body.get("serialNumber").and_then(Value::as_str).unwrap_or_default();
            let cert_type = body.get("type").and_then(Value::as_str).unwrap_or_default();
            let mut certs = load_certificates(services, &summary.identity_key);
            let before = certs.len();
            certs.retain(|c| {
                !(c.get("serialNumber").and_then(Value::as_str) == Some(serial)
                    && (cert_type.is_empty() || c.get("type").and_then(Value::as_str) == Some(cert_type)))
            });
            save_certificates(services, &summary.identity_key, &certs);
            json_reply(200, json!({ "relinquished": certs.len() < before }))
        }
        "discoverByIdentityKey" => {
            let target_ik = body.get("identityKey").and_then(Value::as_str).unwrap_or_default();
            let certs: Vec<Value> = load_certificates(services, &summary.identity_key)
                .into_iter()
                .filter(|c| c.get("subject").and_then(Value::as_str) == Some(target_ik))
                .collect();
            json_reply(200, json!({ "totalCertificates": certs.len(), "certificates": certs }))
        }
        "discoverByAttributes" => {
            let attrs = body.get("attributes").and_then(Value::as_object);
            let certs: Vec<Value> = load_certificates(services, &summary.identity_key)
                .into_iter()
                .filter(|c| {
                    let Some(want) = attrs else { return true; };
                    let Some(fields) = c.get("fields").and_then(Value::as_object) else { return false; };
                    want.iter().all(|(k, v)| fields.get(k) == Some(v))
                })
                .collect();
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
            let txid = beef
                .atomic_txid
                .clone()
                .or_else(|| beef.txs.keys().next().cloned());
            let subject_tx = txid
                .as_deref()
                .and_then(|id| beef.find_tx(id))
                .or_else(|| beef.txs.keys().next().and_then(|id| beef.find_tx(id)));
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
                let _ = rt.block_on(services.engine.upsert_tx_blob(
                    &summary.account_id,
                    summary.generation,
                    tid.clone(),
                    "beef".into(),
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
                        let prefix = rem.and_then(|r| r.get("derivationPrefix")).and_then(Value::as_str).unwrap_or_default();
                        let suffix = rem.and_then(|r| r.get("derivationSuffix")).and_then(Value::as_str).unwrap_or_default();
                        let sender = rem.and_then(|r| r.get("senderIdentityKey")).and_then(Value::as_str).unwrap_or_default();
                        let deriv_json = json!({
                            "protocol": "wallet payment",
                            "derivationPrefix": prefix,
                            "derivationSuffix": suffix,
                            "senderIdentityKey": sender,
                        })
                        .to_string();
                        let utxo = handcash_storage::UtxoRecord {
                            outpoint: format!("{tid}.{vout}"),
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
                                &tags,
                                Some(description.as_str()),
                                origin.as_deref(),
                                "receive-collectable",
                            );
                            internalized_item_count += 1;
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
            let origin = request_origin(headers).map(|o| normalize_origin_host(&o));
            let reference = encode_hex(&handcash_primitives::encoding::sha256(
                format!("act:{}:{}", summary.identity_key, crate::state::now_ms()).as_bytes(),
            )[..16]);
            if sign_and_process {
                if parsed_outputs.is_empty() {
                    return err_reply(
                        400,
                        "INVALID_PARAM",
                        "createAction requires at least one output when signAndProcess is true.",
                    );
                }
                match execute_brc100_outputs(
                    services,
                    &summary,
                    &parsed_outputs,
                    &description,
                    origin.clone(),
                    !no_send,
                ) {
                    Ok(sent) => {
                        let mut pending = pending_actions().lock().unwrap_or_else(|e| e.into_inner());
                        pending.insert(
                            reference,
                            PendingActionState {
                                signed: true,
                                outputs: parsed_outputs,
                                description,
                                origin,
                                no_send,
                            },
                        );
                        json_reply(200, json!({
                            "txid": sent.txid,
                            "tx": sent.atomic_beef,
                            "noSend": no_send,
                        }))
                    }
                    Err(e) => err_reply(400, "ACTION_FAILED", &e),
                }
            } else {
                let mut pending = pending_actions().lock().unwrap_or_else(|e| e.into_inner());
                pending.insert(
                    reference.clone(),
                    PendingActionState {
                        signed: false,
                        outputs: parsed_outputs,
                        description,
                        origin,
                        no_send,
                    },
                );
                json_reply(200, json!({
                    "signableTransaction": { "reference": reference, "tx": [] },
                }))
            }
        }
        "signAction" => {
            let Some(reference) = body.get("reference").and_then(Value::as_str) else {
                return err_reply(400, "INVALID_PARAM", "reference is required");
            };
            let (outputs, description, origin, no_send) = {
                let pending = pending_actions().lock().unwrap_or_else(|e| e.into_inner());
                let Some(entry) = pending.get(reference) else {
                    return err_reply(404, "UNKNOWN_REFERENCE", "Unknown signableTransaction reference.");
                };
                if entry.signed {
                    return err_reply(409, "ALREADY_SIGNED", "Action has already been signed.");
                }
                (
                    entry.outputs.clone(),
                    entry.description.clone(),
                    entry.origin.clone(),
                    entry.no_send,
                )
            };
            if outputs.is_empty() {
                let mut pending = pending_actions().lock().unwrap_or_else(|e| e.into_inner());
                if let Some(entry) = pending.get_mut(reference) {
                    entry.signed = true;
                }
                return json_reply(200, json!({
                    "txid": encode_hex(&handcash_primitives::encoding::sha256(reference.as_bytes())),
                }));
            }
            match execute_brc100_outputs(
                services,
                &summary,
                &outputs,
                &description,
                origin,
                !no_send,
            ) {
                Ok(sent) => {
                    let mut pending = pending_actions().lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(entry) = pending.get_mut(reference) {
                        entry.signed = true;
                    }
                    json_reply(200, json!({
                        "txid": sent.txid,
                        "tx": sent.atomic_beef,
                    }))
                }
                Err(e) => err_reply(400, "ACTION_FAILED", &e),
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
            }
            let removed = pending.remove(reference).is_some();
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
        "listBntAssets" => crate::bnt_native::list_bnt_assets(services, &summary),
        "listCountersignedAssets" => crate::bnt_native::list_countersigned_assets(services, &summary),
        "createMarketListingAdvert" => crate::market_native::create_market_listing_advert(services, &summary, &deriver, &body),
        "createMarketPurchaseIntent" => crate::market_native::create_market_purchase_intent_endpoint(&summary, &deriver, &body),
        "verifyMarketListingProvenance" => crate::market_native::verify_market_listing_provenance(&body),
        "getMarketListingStatus" => crate::market_native::get_market_listing_status(&body),
        "markMarketListingPublished" => crate::market_native::mark_market_listing_published(&body),
        "markMarketListingPublishFailed" => crate::market_native::mark_market_listing_publish_failed(&body),
        "purchaseMarketListing" => crate::market_native::purchase_market_listing(services, &summary, &deriver, &body),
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
        if matches!(scheme, "1sat" | "bntft" | "bntnft" | "iptft" | "iptnft" | "bsv21") {
            return scheme.to_string();
        }
    }
    if matches!(lower.as_str(), "1sat" | "bntft" | "bntnft" | "iptft" | "iptnft" | "bsv21") {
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

fn persist_and_record_item_output(
    services: &AppServices,
    summary: &crate::state::SessionSummary,
    txid: &str,
    vout: u32,
    basket: &str,
    locking_script: &[u8],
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
    let art_bytes = ord
        .as_ref()
        .filter(|e| e.content_type.to_ascii_lowercase().starts_with("image/") && !e.body.is_empty())
        .map(|e| e.body.clone());
    let item_origin = format!("{txid}_{vout}");
    let outpoint = format!("{txid}.{vout}");
    let now = crate::state::now_ms();
    let item_row = handcash_storage::ItemCardRow {
        outpoint: outpoint.clone(),
        origin_outpoint: item_origin.clone(),
        basket: basket.to_string(),
        authenticity_status: if method == "mint-collectable" {
            "proven_brc150".to_string()
        } else {
            "unproven".to_string()
        },
        authenticity_reason: None,
        verified_at_ms: if method == "mint-collectable" {
            Some(now as u64)
        } else {
            None
        },
        issuer_key: Some(summary.identity_key.clone()),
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
        if bytes.len() <= 256 * 1024 && !mime.is_empty() {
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
        "verified": method == "mint-collectable",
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

fn execute_brc100_outputs(
    services: &AppServices,
    summary: &crate::state::SessionSummary,
    parsed_outputs: &[ParsedBrc100Output],
    description: &str,
    origin: Option<String>,
    broadcast: bool,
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
        .block_on(services.create_brc100_action_with_outputs_async(
            specs,
            extra_new_outputs,
            description.to_string(),
            origin.clone(),
            broadcast,
            mark_items_dirty,
            !has_items,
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
    Connect(crate::ui::permissions::PendingPromptView),
    Action(crate::ui::permissions::PendingPromptView),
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
struct ConsentOutcome {
    approved: bool,
    grant_duration: Option<String>,
}

struct QueuedPrompt {
    id: u64,
    origin_host: String,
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
    let (id, origin_host, is_action) = match &modal {
        PendingPermissionModal::Connect(v) => (v.id, v.origin.clone(), false),
        PendingPermissionModal::Action(v) => (v.id, v.origin.clone(), true),
    };
    let mut state = permission_queue().lock().unwrap_or_else(|e| e.into_inner());
    state.queue.push_back(QueuedPrompt {
        id,
        origin_host,
        is_action,
        modal,
        waiters: Vec::new(),
    });
    pump_permission_queue_locked(&mut state);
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
    id: u64,
    origin: &str,
    method: &str,
    body: &Value,
    action: bool,
) -> crate::ui::permissions::PendingPromptView {
    use crate::ui::permissions::PendingPromptView;
    let app_name = app_display_name(origin);
    if !action {
        return PendingPromptView {
            id,
            kind: "connect".into(),
            origin: origin.into(),
            app_name: app_name.clone(),
            method: method.into(),
            title: format!("Connect to {app_name}"),
            summary: format!("{app_name} wants to connect to this wallet."),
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
        | "purchaseMarketListing" => true,
        _ => false,
    };
    let title = match method {
        "createAction" => if total_sats > 0 { "Pay app" } else { "Create transaction" }.into(),
        "signAction" => "Sign transaction".into(),
        "internalizeAction" => "Accept incoming funds".into(),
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
        "createMarketListingAdvert" => "List collectable".into(),
        "createMarketPurchaseIntent" => "Sign purchase intent".into(),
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
        "listOutputs" => match basket {
            Some("1sat") => "View collectables".into(),
            Some("tokens") | Some("bnt") => "View tokens".into(),
            _ => "View outputs".into(),
        },
        "relinquishOutput" => "Release output".into(),
        "acquireCertificate" => "Acquire certificate".into(),
        "proveCertificate" => "Prove certificate".into(),
        "relinquishCertificate" => "Release certificate".into(),
        "revealCounterpartyKeyLinkage" | "revealSpecificKeyLinkage" => "Reveal key linkage".into(),
        _ => format!("Approve {method}"),
    };
    let summary = desc
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("{app_name} requests {method}. Approve only if you initiated this request."));
    let mut details = Vec::new();
    if let Some(p) = proto_name {
        details.push(format!("Protocol: {p}"));
    }
    if let Some(b) = basket {
        details.push(format!("Basket: {b}"));
    }
    if let Some(outs) = body.get("outputs").and_then(Value::as_array) {
        if !outs.is_empty() {
            details.push(format!("Outputs: {}", outs.len()));
        }
    }
    let market_price_sats = if method == "purchaseMarketListing" || method == "createMarketPurchaseIntent" {
        body.get("listing").and_then(|l| l.get("priceSats")).and_then(Value::as_u64).unwrap_or(0)
    } else if method == "createMarketListingAdvert" {
        body.get("priceSats").and_then(Value::as_u64).unwrap_or(0)
    } else {
        0
    };
    let display_sats = if market_price_sats > 0 { market_price_sats } else { total_sats };
    let amount_primary = if display_sats > 0 {
        Some(format!("{display_sats} sats"))
    } else {
        None
    };
    let (item_outpoint, item_name, item_image_url, preview_kind) = if method == "createMarketListingAdvert" {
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
        amount_secondary: None,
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

fn request_consent(
    services: &AppServices,
    origin: &str,
    method: &str,
    body: &Value,
    action: bool,
) -> ConsentOutcome {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    let origin_host = normalize_origin_host(origin);
    let (tx, rx) = std::sync::mpsc::channel();
    let (id, became_active) = {
        let mut state = permission_queue().lock().unwrap_or_else(|e| e.into_inner());
        // Coalesce concurrent connect prompts for the same origin (1:1 with TS permissions.ts).
        if !action {
            if let Some(cur) = state.current.as_mut() {
                if !cur.is_action && cur.origin_host == origin_host {
                    cur.waiters.push(tx);
                    (cur.id, false)
                } else if let Some(queued) = state
                    .queue
                    .iter_mut()
                    .find(|q| !q.is_action && q.origin_host == origin_host)
                {
                    queued.waiters.push(tx);
                    (queued.id, false)
                } else {
                    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
                    let view = build_prompt_view(id, origin, method, body, false);
                    state.queue.push_back(QueuedPrompt {
                        id,
                        origin_host,
                        is_action: false,
                        modal: PendingPermissionModal::Connect(view),
                        waiters: vec![tx],
                    });
                    pump_permission_queue_locked(&mut state);
                    (id, false)
                }
            } else {
                let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
                let view = build_prompt_view(id, origin, method, body, false);
                state.queue.push_back(QueuedPrompt {
                    id,
                    origin_host,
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
            let view = build_prompt_view(id, origin, method, body, true);
            state.queue.push_back(QueuedPrompt {
                id,
                origin_host,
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
        crate::platform::focus_app_window();
    }
    let outcome = rx
        .recv_timeout(std::time::Duration::from_secs(120))
        .unwrap_or(ConsentOutcome {
            approved: false,
            grant_duration: None,
        });
    // A timed-out request cannot be approved by a later click.
    let _ = resolve_pending_permission(id, false);
    let still_open = current_pending_permission().is_some();
    services.brc100.set_prompt_open(still_open);
    outcome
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
        // Bare Originator host (from @bsv/sdk) is accepted when no Origin header is present.
        let bare = HashMap::from([("originator".into(), "market.handcash.io".into())]);
        assert_eq!(request_origin(&bare).as_deref(), Some("https://market.handcash.io"));
        for method in ["createSignature", "encrypt", "decrypt", "createHmac", "listOutputs",
            "createAction", "signAction", "internalizeAction", "newSensitiveMethod"] {
            assert!(sensitive_method(method), "{method}");
        }
        assert!(!sensitive_method("verifySignature"));
    }

    #[test]
    fn brc100_prompt_raises_and_focuses_window() {
        let _perm_lock = lock_pending_permissions_for_test();
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-brc100-focus-{nanos}"));
        let svc = Arc::new(AppServices::open_in(dir.clone(), false).unwrap());
        svc.create_vault("focususer", "password1234", "main").unwrap();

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
        assert!(resolve_pending_permission(view.id, false));
        assert!(!worker.join().unwrap().approved);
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

        let view3 = loop {
            if let Some(PendingPermissionModal::Action(v)) = current_pending_permission() {
                break v;
            }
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
        let view1 = loop {
            if let Some(PendingPermissionModal::Action(view)) = current_pending_permission() { break view; }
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

        let view2 = loop {
            if let Some(PendingPermissionModal::Action(view)) = current_pending_permission() {
                if view.id != view1.id { break view; }
            }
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
        let connect_id = loop {
            if let Some(PendingPermissionModal::Connect(view)) = current_pending_permission() { break view.id; }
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

        // Acquire, list, discover, prove, and relinquish certificate
        let acq = handle_brc100_request(&svc, "POST", "/acquireCertificate", &headers, &json!({
            "type": "email",
            "certifier": "02",
            "fields": { "email": "carol@example.com" }
        }).to_string());
        assert_eq!(acq.status, 200);
        let cert: Value = serde_json::from_str(&acq.body).unwrap();
        let serial = cert["serialNumber"].as_str().unwrap().to_string();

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
        assert_eq!(proved.status, 200);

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

        // createAction draft + signAction, then verify abortAction refuses already-signed action
        let draft = handle_brc100_request(&svc, "POST", "/createAction", &headers, &json!({
            "options": { "signAndProcess": false }
        }).to_string());
        assert_eq!(draft.status, 200);
        let reference = serde_json::from_str::<Value>(&draft.body).unwrap()["signableTransaction"]["reference"].as_str().unwrap().to_string();

        let signed = handle_brc100_request(&svc, "POST", "/signAction", &headers, &json!({ "reference": reference }).to_string());
        assert_eq!(signed.status, 200);
        let abort_signed = handle_brc100_request(&svc, "POST", "/abortAction", &headers, &json!({ "reference": reference }).to_string());
        assert_eq!(abort_signed.status, 409);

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

        // 2. Two-step createAction (signAndProcess=false) -> signAction spends the BRC-29 change output.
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

        // 3. After a suspension gap, if another device took the account, createAction fails closed.
        *holder_body.lock().unwrap() = serde_json::to_string(&other_rec).unwrap();
        svc.engine.record_holding_gap(FreshnessGap::ServePause);
        let r3 = handle_brc100_request(&svc, "POST", "/createAction", &headers, &req_body);
        assert_eq!(r3.status, 400, "displaced createAction should fail: {}", r3.body);
        assert!(r3.body.contains("held on another device"), "unexpected body: {}", r3.body);
        assert_eq!(get_count.load(Ordering::SeqCst), 2);
        assert!(svc
            .engine
            .holding_needs_check_for(&summary.account_id, summary.generation));

        // 4. Unreachable backup host after a gap on a locally-held account keeps local holding
        //    and marks freshness checked so spending still succeeds.
        server_handle.abort();
        let store_key = format!("{}{}", crate::state::VAULT_ACCOUNTS_PREFIX, summary.identity_key);
        let _ = svc.durable.set(
            &store_key,
            &json!({
                "version": 1,
                "masterIdentityKey": summary.identity_key,
                "activeIndex": 0,
                "accounts": [{
                    "index": 0,
                    "name": "Primary",
                    "identityKey": summary.identity_key,
                    "holding": { "kind": "here", "seq": 1 }
                }]
            })
            .to_string(),
            false,
        );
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
        let r4 = handle_brc100_request(&svc, "POST", "/createAction", &headers, &req_body);
        assert_eq!(r4.status, 200, "unreachable-host createAction failed: {}", r4.body);
        assert!(!svc
            .engine
            .holding_needs_check_for(&summary.account_id, summary.generation));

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
        });
        let admin_resp = super::handle_brc100_request(
            &svc,
            "POST",
            "/createSignature",
            &headers,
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
        });
        let _ = svc.save_connected_app(crate::state::ConnectedAppRecord {
            origin: "https://market.handcash.io".into(),
            name: "market.handcash.io".into(),
            connected_at: crate::state::now_ms(),
            accept_incoming_funds: Some(true),
            expires_at: None,
        });

        // 1. Non-market origin is refused with 403 MARKET_ORIGIN_DENIED before prompting.
        let evil_headers = HashMap::from([("origin".into(), "https://evil.example".into())]);
        let denied = super::handle_brc100_request(
            &svc,
            "POST",
            "/purchaseMarketListing",
            &evil_headers,
            "{}",
        );
        assert_eq!(denied.status, 403);
        assert!(denied.body.contains("MARKET_ORIGIN_DENIED"));
        assert!(!denied.body.contains("UNKNOWN_METHOD"));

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
        });
        let headers = HashMap::from([("origin".into(), "https://brc-demo.example".into())]);

        // 1. internalizeAction (wallet payment) credits 980 sats into utxos + balance + activity.
        let pay_pk = deriver
            .derive_public_key(BRC29_PROTOCOL, "cHJl c3Vm", Counterparty::SelfParty, true)
            .unwrap();
        let pay_tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "11".repeat(32),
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
        pay_beef.merge_raw_tx(&pay_tx.to_bytes().unwrap()).unwrap();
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
                prev_txid: "22".repeat(32),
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
        item_beef.merge_raw_tx(&item_tx.to_bytes().unwrap()).unwrap();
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
        let brc38_doc = serde_json::json!({
            "schema": "bsv-wallet-toolbox-storage-v1",
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }],
                "transactions": [{
                    "transactionId": 1,
                    "txid": funding_txid,
                    "status": "completed",
                    "satoshis": 200_000,
                    "description": "seed funding",
                    "rawTx": funding_raw_b64,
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
}
