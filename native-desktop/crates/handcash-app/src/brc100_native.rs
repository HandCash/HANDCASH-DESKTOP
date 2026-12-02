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
    let persisted_app = services
        .list_connected_apps()
        .into_iter()
        .find(|a| normalize_origin_host(&a.origin) == origin_host);
    let connected = persisted_app.is_some()
        || connection_grants()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&session_grant_key);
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
            let _ = services.save_connected_app(record);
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
        && services
            .list_connected_apps()
            .into_iter()
            .find(|a| normalize_origin_host(&a.origin) == origin_host)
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
        | "listActions" | "listBntAssets" | "verifyHmac" | "verifySignature" | "listCertificates"
        | "discoverByIdentityKey" | "discoverByAttributes")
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
            let basket = body
                .get("basket")
                .and_then(Value::as_str)
                .unwrap_or("1sat")
                .to_string();
            let limit = body
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(50)
                .min(100) as usize;
            match services
                .engine
                .runtime_handle()
                .block_on(services.engine.read_items_page(
                    &summary.account_id,
                    summary.generation,
                    basket,
                    None,
                    limit,
                )) {
                Ok(page) => json_reply(
                    200,
                    json!({
                        "totalOutputs": page.total,
                        "outputs": page.items,
                    }),
                ),
                Err(e) => err_reply(500, "ENGINE_ERROR", &e.to_string()),
            }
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
            match handcash_bitcoin::beef::Beef::from_bytes(&tx_bytes) {
                Ok(beef) => {
                    let txid = beef
                        .atomic_txid
                        .clone()
                        .or_else(|| beef.txs.keys().next().cloned());
                    let origin = request_origin(headers).map(|o| normalize_origin_host(&o));
                    let description = body
                        .get("description")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("Incoming action")
                        .to_string();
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
                            "sats": 0,
                            "status": "complete",
                            "description": description,
                            "at": crate::state::now_ms(),
                        }),
                    );
                    json_reply(200, json!({
                        "accepted": true,
                        "txCount": beef.txs.len(),
                    }))
                }
                Err(e) => err_reply(400, "INVALID_BEEF", &format!("Invalid AtomicBEEF: {e}")),
            }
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
            let outputs = match parse_brc100_outputs(&body) {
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
                if outputs.is_empty() {
                    return err_reply(
                        400,
                        "INVALID_PARAM",
                        "createAction requires at least one output when signAndProcess is true.",
                    );
                }
                let res = services
                    .engine
                    .runtime_handle()
                    .block_on(services.create_brc100_action_async(
                        outputs.clone(),
                        description.clone(),
                        origin.clone(),
                        !no_send,
                    ));
                match res {
                    Ok(sent) => {
                        let mut pending = pending_actions().lock().unwrap_or_else(|e| e.into_inner());
                        pending.insert(
                            reference,
                            PendingActionState {
                                signed: true,
                                outputs,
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
                        outputs,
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
            let res = services
                .engine
                .runtime_handle()
                .block_on(services.create_brc100_action_async(
                    outputs,
                    description,
                    origin,
                    !no_send,
                ));
            match res {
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
        "mintBntAsset" => {
            let origin = request_origin(headers).map(|o| normalize_origin_host(&o));
            crate::bnt_native::mint_bnt_asset(services, &summary, &deriver, &body, origin)
        }
        "transferBntAsset" => {
            let origin = request_origin(headers).map(|o| normalize_origin_host(&o));
            crate::bnt_native::transfer_bnt_asset(services, &summary, &deriver, &body, origin)
        }
        "listBntAssets" => crate::bnt_native::list_bnt_assets(services, &summary),
        "purchaseMarketListing" => crate::market_native::purchase_market_listing(services, &summary, &deriver, &body),
        other => err_reply(
            404,
            "UNKNOWN_METHOD",
            &format!("Unknown BRC-100 method '{other}'."),
        ),
    }
}

fn parse_brc100_outputs(body: &Value) -> Result<Vec<handcash_engine::SendOutputSpec>, BridgeReply> {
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
        out.push(handcash_engine::SendOutputSpec {
            locking_script,
            satoshis,
        });
    }
    Ok(out)
}

struct PendingActionState {
    signed: bool,
    outputs: Vec<handcash_engine::SendOutputSpec>,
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
    *PENDING_PERMISSION
        .get_or_init(|| std::sync::Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = modal;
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
        "signAction" | "issueBntAsset" | "mintBntAsset" | "transferBntAsset" | "purchaseMarketListing" => true,
        _ => false,
    };
    let title = match method {
        "createAction" => if total_sats > 0 { "Pay app" } else { "Create transaction" }.into(),
        "signAction" => "Sign transaction".into(),
        "internalizeAction" => "Accept incoming funds".into(),
        "issueBntAsset" => {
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
        "transferBntAsset" => {
            let amt = body.get("amount").and_then(|v| v.as_str().map(ToString::to_string).or_else(|| v.as_u64().map(|n| n.to_string()))).unwrap_or_else(|| "1".into());
            format!("Send {amt} units")
        }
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
    let market_price_sats = if method == "purchaseMarketListing" {
        body.get("listing").and_then(|l| l.get("priceSats")).and_then(Value::as_u64).unwrap_or(0)
    } else {
        0
    };
    let display_sats = if market_price_sats > 0 { market_price_sats } else { total_sats };
    let amount_primary = if display_sats > 0 {
        Some(format!("{display_sats} sats"))
    } else {
        None
    };
    let (item_outpoint, item_name, item_image_url, preview_kind) = if method == "purchaseMarketListing" {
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
    let id = {
        let mut state = permission_queue().lock().unwrap_or_else(|e| e.into_inner());
        // Coalesce concurrent connect prompts for the same origin (1:1 with TS permissions.ts).
        if !action {
            if let Some(cur) = state.current.as_mut() {
                if !cur.is_action && cur.origin_host == origin_host {
                    cur.waiters.push(tx);
                    cur.id
                } else if let Some(queued) = state
                    .queue
                    .iter_mut()
                    .find(|q| !q.is_action && q.origin_host == origin_host)
                {
                    queued.waiters.push(tx);
                    queued.id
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
                    id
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
                id
            }
        } else {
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
            id
        }
    };
    services.brc100.set_prompt_open(true);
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
}
