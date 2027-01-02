//! BRC-100 bridge protocol helpers: deadlines, BRC-326 wallet failure enrichment,
//! 1Sat app capabilities, CORS headers, and device-peer origin policy.
//!
//! Direct parity with `electron/bridgeDeadline.ts`, `electron/walletFailure.ts`,
//! `electron/oneSatAppCapabilities.ts`, `electron/appConnectGuardrails.ts`, and
//! `electron/devicePeerOrigin.ts`.

use serde_json::{json, Value};

pub const BRIDGE_DEADLINE_MS: u64 = 120_000;
pub const SPEND_DEADLINE_MS: u64 = 300_000;

/// Methods known to change nothing in the wallet, so a timeout means nothing ran.
/// Anything else (including future methods) counts as a spend (`WALLET_BRIDGE_PENDING`).
const READ_METHODS: &[&str] = &[
    "health",
    "appauthchallenge",
    "appauthverify",
    "getversion",
    "getnetwork",
    "getheight",
    "getheaderforheight",
    "isauthenticated",
    "waitforauthentication",
    "getpublickey",
    "listactions",
    "listoutputs",
    "getbalance",
    "listcertificates",
    "provecertificate",
    "discoverbyidentitykey",
    "discoverbyattributes",
    "revealcounterpartykeylinkage",
    "revealspecifickeylinkage",
    "encrypt",
    "decrypt",
    "createhmac",
    "verifyhmac",
    "createsignature",
    "verifysignature",
    "createadminrequestsignature",
    "getlegacyaddress",
    "listmigrationtxids",
    "openkeyrecovery",
    "beginhandcashimport",
    "verifymarketlistingprovenance",
    "getmarketsettlementreceipt",
    "getmarketlistingstatus",
    "listbntassets",
    "listdirectoffers",
    "getltcdepositaddress",
    "listltcdeposits",
    "getcoinaddress",
    "listcoins",
    "listassetprofiles",
    "getclaimedcloudhandle",
    "getarcusdaddress",
    "listarcusd",
    "listarcusdcwrapclaims",
    "getarcusdcwrapspendable",
    "planarcusdcfractionalize",
    "planarcusdcredeem",
];

fn method_of(path: &str) -> String {
    path.split('?')
        .next()
        .unwrap_or(path)
        .trim()
        .to_ascii_lowercase()
        .trim_matches('/')
        .to_string()
}

pub fn is_spend_method_path(path: &str) -> bool {
    let m = method_of(path);
    !READ_METHODS.iter().any(|&known| known == m)
}

pub fn bridge_deadline_ms(path: &str) -> u64 {
    if is_spend_method_path(path) {
        SPEND_DEADLINE_MS
    } else {
        BRIDGE_DEADLINE_MS
    }
}

pub fn bridge_deadline_code(path: &str) -> &'static str {
    if is_spend_method_path(path) {
        "WALLET_BRIDGE_PENDING"
    } else {
        "WALLET_BRIDGE_TIMEOUT"
    }
}

pub fn bridge_deadline_message(method: &str, path: &str) -> String {
    let code = bridge_deadline_code(path);
    let ms = bridge_deadline_ms(path);
    let clean_path = path.split('?').next().unwrap_or(path);
    if code == "WALLET_BRIDGE_PENDING" {
        format!("{code}: {method} {clean_path} is still running in the wallet after {ms}ms — it may still complete; reconcile before retrying")
    } else {
        format!("{code}: no renderer reply for {method} {clean_path} within {ms}ms")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WalletFailure {
    pub class: &'static str,
    pub fault: &'static str,
    pub retry: &'static str,
}

const INSUFFICIENT: WalletFailure = WalletFailure { class: "insufficient-funds", fault: "none", retry: "check-first" };
const LOCKED: WalletFailure = WalletFailure { class: "locked", fault: "none", retry: "safe" };
const DENIED: WalletFailure = WalletFailure { class: "permission-denied", fault: "user", retry: "unsafe" };
const POLICY: WalletFailure = WalletFailure { class: "policy-blocked", fault: "none", retry: "unsafe" };
const UNREACHABLE: WalletFailure = WalletFailure { class: "unreachable", fault: "none", retry: "safe" };
const INVALID: WalletFailure = WalletFailure { class: "invalid-request", fault: "application", retry: "unsafe" };
const UNCERTAIN: WalletFailure = WalletFailure { class: "uncertain-delivery", fault: "none", retry: "check-first" };
const LATER: WalletFailure = WalletFailure { class: "unavailable", fault: "wallet", retry: "safe" };
const NOT_HERE: WalletFailure = WalletFailure { class: "unavailable", fault: "wallet", retry: "unsafe" };
const CHECK: WalletFailure = WalletFailure { class: "unavailable", fault: "wallet", retry: "check-first" };
const GRANT_EXPIRED: WalletFailure = WalletFailure { class: "permission-denied", fault: "none", retry: "safe" };

const FAILURE_CLASSES: &[&str] = &[
    "insufficient-funds",
    "locked",
    "permission-denied",
    "policy-blocked",
    "unreachable",
    "invalid-request",
    "uncertain-delivery",
    "unavailable",
];

pub fn wallet_failure_for(code: Option<&str>, status: u16, path: &str) -> WalletFailure {
    if let Some(c) = code {
        match c {
            "INSUFFICIENT_FUNDS" => return INSUFFICIENT,
            "WALLET_LOCKED" | "NOT_AUTHENTICATED" => return LOCKED,
            "PERMISSION_DENIED"
            | "ACTION_DENIED"
            | "TOKEN_VIEW_DENIED"
            | "ITEM_VIEW_DENIED"
            | "COUNTERSIGNED_VIEW_DENIED"
            | "HANDLE_ISSUE_REFUSED"
            | "HANDLE_ISSUE_GRANT_REVOKED"
            | "IMPORT_REVIEW_DENIED" => return DENIED,
            "HANDLE_ISSUE_GRANT_EXPIRED" | "IMPORT_REVIEW_EXPIRED" => return GRANT_EXPIRED,
            "ORIGIN_REFUSED"
            | "INVALID_ORIGIN"
            | "INVALID_APP_CERT"
            | "INVALID_APP_AUTH"
            | "MARKET_ORIGIN_DENIED"
            | "MIGRATION_ORIGIN_DENIED"
            | "MIGRATION_ORIGIN_REQUIRED"
            | "IMPORT_REVIEW_REVOKED"
            | "PROTOCOL_REFUSE"
            | "RESERVED_KEY"
            | "RESERVED_KEY_REFUSED"
            | "PRIVILEGED_UNSUPPORTED"
            | "ORIGIN_BOUND_IN_APP"
            | "HANDLE_ISSUE_GRANT_USED"
            | "HANDLE_ISSUE_TAKEN"
            | "ARC_USDC_LAB"
            | "ARC_USDC_CHAIN"
            | "ARC_USDC_TOKEN"
            | "BNT_RELINQUISH_REFUSED"
            | "BNT_RELINQUISH_FORBIDDEN"
            | "BNT_INPUT_FORBIDDEN"
            | "ONESAT_SPEND_LABEL_REQUIRED"
            | "ACCOUNT_HELD_ELSEWHERE" => return POLICY,
            "WALLET_BRIDGE_UNAVAILABLE" => return UNREACHABLE,
            "BAD_REQUEST"
            | "INVALID_PARAM"
            | "INVALID_JSON"
            | "INVALID_TX"
            | "INVALID_BEEF"
            | "INVALID_REMITTANCE"
            | "UNKNOWN_METHOD"
            | "UNKNOWN_REFERENCE"
            | "ALREADY_SIGNED"
            | "BODY_TOO_LARGE"
            | "INVALID_SATOSHIS"
            | "INVALID_TOKEN_SCOPE"
            | "INVALID_P1SAT_SCOPE"
            | "INVALID_COUNTERSIGNED_SCOPE"
            | "INVALID_IDENTITY_PROOF"
            | "MISSING_TOKEN_SCOPE_TAG"
            | "MISSING_P1SAT_SCOPE_TAG"
            | "MISSING_COUNTERSIGNED_SCOPE_TAG"
            | "USE_TOKEN_SCOPE"
            | "USE_P1SAT_SCOPE"
            | "USE_COUNTERSIGNED_SCOPE"
            | "UNSUPPORTED_P_BASKET"
            | "EMPTY_INPUTS"
            | "DUST_OUTPUT"
            | "COIN_OWN_ADDRESS"
            | "LTC_OWN_ADDRESS"
            | "COIN_BAD_ARGS"
            | "LTC_BAD_ARGS"
            | "ARC_USD_AMOUNT"
            | "ARC_USDC_ATOMS"
            | "ARC_USDC_TX"
            | "ARC_USDC_LOG"
            | "ARC_USDC_TO"
            | "ARC_WRAP_ALREADY_WRAPPED"
            | "ARC_WRAP_DEPOSIT_MISMATCH"
            | "SIGN_ERROR"
            | "KEY_DERIVATION_ERROR"
            | "CRYPTO_ERROR"
            | "LINKAGE_ERROR"
            | "HANDLE_ISSUE_INVALID"
            | "HANDLE_ISSUE_WRONG_KEY"
            | "INVALID_KEYRING"
            | "KEYRING_DECRYPT_FAILED"
            | "KEYRING_ENCRYPT_FAILED"
            | "KEYRING_ERROR"
            | "INVALID_IMPORT"
            | "IMPORT_ALREADY_USED"
            | "HANDLE_ISSUE_CHALLENGE_REJECTED" => return INVALID,
            "WALLET_BRIDGE_PENDING"
            | "ACTION_IN_PROGRESS"
            | "ACTION_FAILED"
            | "SPEND_REGION_ABANDONED"
            | "INSUFFICIENT_OR_STALE_FUNDS" => return UNCERTAIN,
            "WALLET_BRIDGE_TIMEOUT"
            | "WALLET_BALANCE_TIMEOUT"
            | "SESSION_CHANGED"
            | "HEADER_HEIGHT_UNAVAILABLE"
            | "HEADER_FETCH_FAILED"
            | "NETWORK_DISABLED"
            | "ARC_USD_RPC"
            | "INPUTS_UNVERIFIED"
            | "OFFLINE_PAYMENTS_DISABLED"
            | "CHANGE_CHAINING_REQUIRED"
            | "TOO_MANY_IMPORTS"
            | "IMPORT_SAVE_FAILED"
            | "IMPORT_KEYGEN_FAILED"
            | "SPENDING_BUDGET_UNAVAILABLE" => return LATER,
            "UNIMPLEMENTED"
            | "MIGRATION_PENDING_REVIEW_UNAVAILABLE"
            | "INDEX_EXPANSION_UNAVAILABLE"
            | "ASSET_PROTOCOL_RETIRED"
            | "RETIRED_FUNGIBLE_BASKET"
            | "COIN_UNSUPPORTED_CHAIN"
            | "LTC_UNSUPPORTED_CHAIN"
            | "BNT_WALLET_ONLY"
            | "COUNTERSIGNED_WALLET_ONLY"
            | "MARKET_LISTING_REFUSED"
            | "ITEM_ORIGIN_UNPROVEN"
            | "BEEF_ANCESTRY_INCOMPLETE"
            | "FEE_TOO_LOW"
            | "ARCADE_HARD_REJECT" => return NOT_HERE,
            "DOUBLE_SPENT" | "HANDLE_ISSUE_FAILED" => return CHECK,
            _ => {}
        }
    }
    if status == 404 {
        return INVALID;
    }
    if is_spend_method_path(path) {
        UNCERTAIN
    } else {
        LATER
    }
}

pub fn with_wallet_failure(status: u16, body: &str, path: &str) -> String {
    if status < 400 {
        return body.to_string();
    }
    let Ok(Value::Object(mut obj)) = serde_json::from_str::<Value>(body) else {
        return body.to_string();
    };
    if obj
        .get("class")
        .and_then(|v| v.as_str())
        .is_some_and(|c| FAILURE_CLASSES.contains(&c))
    {
        return body.to_string();
    }
    let code = obj.get("code").and_then(|v| v.as_str()).map(str::to_string);
    let failure = wallet_failure_for(code.as_deref(), status, path);
    obj.entry("status").or_insert_with(|| Value::String("error".into()));
    obj.insert("class".into(), Value::String(failure.class.into()));
    obj.insert("fault".into(), Value::String(failure.fault.into()));
    obj.insert("retry".into(), Value::String(failure.retry.into()));
    Value::Object(obj).to_string()
}

pub fn bridge_failure_description(code: &str, message: &str, path: &str) -> &'static str {
    if code == "WALLET_BRIDGE_UNAVAILABLE" {
        if message.contains("app-quitting") {
            return "HandCash is closing. Try again once it is open.";
        }
        if message.contains("window-unavailable") {
            return "HandCash could not open its window. Try again in a moment.";
        }
        if message.contains("renderer-not-ready") {
            return "HandCash is still starting. Try again in a moment.";
        }
        return "HandCash could not be reached just now. Try again in a moment.";
    }
    if code == "WALLET_BRIDGE_TIMEOUT" {
        return "HandCash took too long to answer and nothing changed. Try again in a moment.";
    }
    if code == "WALLET_BRIDGE_PENDING" || is_spend_method_path(path) {
        return "HandCash may still finish this. Check your balance and activity before trying again.";
    }
    "HandCash could not finish this request. Try again in a moment."
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BridgeReply {
    pub status: u16,
    pub body: String,
}

pub fn bridge_error_reply(message: &str, path: &str) -> BridgeReply {
    let is_unavailable = message.contains("WALLET_BRIDGE_UNAVAILABLE");
    let is_pending = message.contains("WALLET_BRIDGE_PENDING");
    let is_timeout = message.contains("WALLET_BRIDGE_TIMEOUT");
    let code = if is_pending {
        "WALLET_BRIDGE_PENDING"
    } else if is_timeout {
        "WALLET_BRIDGE_TIMEOUT"
    } else if is_unavailable {
        "WALLET_BRIDGE_UNAVAILABLE"
    } else {
        "HTTP_BRIDGE_ERROR"
    };
    let status = if is_unavailable || is_pending || is_timeout {
        503
    } else {
        500
    };
    let failure = wallet_failure_for(Some(code), status, path);
    BridgeReply {
        status,
        body: json!({
            "status": "error",
            "code": code,
            "description": bridge_failure_description(code, message, path),
            "class": failure.class,
            "fault": failure.fault,
            "retry": failure.retry,
        })
        .to_string(),
    }
}

pub fn is_loopback_domain(domain: &str) -> bool {
    let d = domain.trim().to_ascii_lowercase();
    let d = d.strip_suffix('.').unwrap_or(&d);
    if d == "localhost" {
        return true;
    }
    let Some(prefix) = d.strip_suffix(".localhost") else {
        return false;
    };
    !prefix.is_empty()
        && prefix.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

pub fn is_loopback_origin_host(host: &str) -> bool {
    let raw = host.trim();
    if raw.is_empty() || raw.contains('@') || raw.contains('/') || raw.as_bytes().contains(&92) {
        return false;
    }
    let unbracketed = if raw.starts_with('[') && raw.ends_with(']') && raw.len() >= 2 {
        &raw[1..raw.len() - 1]
    } else {
        raw
    };
    if is_loopback_domain(unbracketed) {
        return true;
    }
    unbracketed
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

fn is_loopback_parsed_url(url: &reqwest::Url) -> bool {
    url.host_str().is_some_and(is_loopback_origin_host)
}

/// Strict `url::Url` + `IpAddr::is_loopback()` parser allowing only `https://` or loopback `http://`.
/// Rejects userinfo (`user@host`), non-loopback plaintext `http://`, and host-prefix bypasses
/// such as `http://127.0.0.1.evil.tld` or `http://localhost@evil.com` (`HC-S10-01`, `HC-S20-03`).
pub fn parse_strict_https_or_loopback_url(raw: &str) -> Option<reqwest::Url> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|b| b.is_ascii_control()) {
        return None;
    }
    let url = reqwest::Url::parse(trimmed).ok()?;
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let host = url.host_str()?;
    if host.is_empty() {
        return None;
    }
    match url.scheme() {
        "https" => Some(url),
        "http" if is_loopback_parsed_url(&url) => Some(url),
        _ => None,
    }
}

pub fn is_allowed_https_or_loopback_url(raw: &str) -> bool {
    parse_strict_https_or_loopback_url(raw).is_some()
}

/// Strict loopback-only `http://` or `https://` URL validator (no userinfo, loopback host only).
pub fn is_strict_loopback_http_url(raw: &str) -> bool {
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
    matches!(url.scheme(), "http" | "https") && is_loopback_parsed_url(&url)
}

/// Extract a canonical serialized web origin (`scheme://host[:port]`) from a strictly validated URL.
pub fn extract_strict_web_origin(raw: &str) -> Option<String> {
    let url = parse_strict_https_or_loopback_url(raw)?;
    let serialized = url.origin().ascii_serialization();
    (serialized != "null").then_some(serialized)
}

pub fn validate_bridge_origin(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed != raw
        || trimmed.eq_ignore_ascii_case("null")
        || trimmed.ends_with('/')
        || trimmed.bytes().any(|b| b.is_ascii_control())
    {
        return None;
    }
    let url = reqwest::Url::parse(trimmed).ok()?;
    let host = url.host_str()?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    match url.scheme() {
        "https" if url.path() == "/" => {
            let serialized = url.origin().ascii_serialization();
            (serialized != "null" && serialized == trimmed).then_some(serialized)
        }
        "http" if url.path() == "/" && is_loopback_parsed_url(&url) => {
            let serialized = url.origin().ascii_serialization();
            (serialized != "null" && serialized == trimmed).then_some(serialized)
        }
        "chrome-extension" | "moz-extension" | "safari-web-extension"
            if url.path().is_empty() && url.port().is_none() && !host.is_empty() =>
        {
            let serialized = format!("{}://{}", url.scheme(), host.to_ascii_lowercase());
            (serialized == trimmed).then_some(serialized)
        }
        _ => None,
    }
}

pub const BRIDGE_ALLOWED_HEADERS: &str = "Content-Type, BRC-185-Epoch, BRC-185-Instance, BRC-185-Key, BRC-185-Context, Originator, X-HandCash-App-Cert, X-HandCash-App-Session, X-HandCash-App-Key, X-HandCash-App-Challenge, X-HandCash-App-Signature";
pub const DEVICE_PEER_ALLOWED_HEADERS: &str = "Content-Type, Originator, X-HandCash-Device-Auth";

pub fn bridge_cors_headers_for_origin(origin: Option<&str>) -> Vec<(&'static str, String)> {
    let mut headers = vec![
        ("Access-Control-Allow-Private-Network", "true".to_string()),
        ("Vary", "Origin".to_string()),
    ];
    if let Some(o) = origin {
        headers.push(("Access-Control-Allow-Origin", o.to_string()));
        headers.push(("Access-Control-Allow-Headers", BRIDGE_ALLOWED_HEADERS.to_string()));
        headers.push(("Access-Control-Allow-Methods", "GET, POST, OPTIONS".to_string()));
    }
    headers
}

pub fn bridge_cors_headers() -> Vec<(&'static str, &'static str)> {
    vec![
        ("Access-Control-Allow-Private-Network", "true"),
        ("Vary", "Origin"),
    ]
}

pub fn one_sat_app_capabilities() -> Value {
    json!({
        "brcs": ["147", "150", "164", "165"],
        "baskets": ["1sat"],
        "permissions": {
            "protocol": "p 1sat",
            "viewScopes": ["all", "collection", "app", "creator", "id"],
            "spendLabel": "p 1sat input id <key>",
        },
        "provenanceVerify": ["v2"],
        "walletIdentityProof": {
            "version": 1,
            "methods": ["waitForAuthentication", "getPublicKey", "createSignature"],
            "protocolID": [2, "wallet identity proof"],
            "keyID": "identity-proof:<normalized-origin>",
            "counterparty": "anyone",
            "challenge": {
                "domain": "handcash-wallet-identity-proof",
                "encoding": "canonical-json-utf8",
                "maxTtlMs": 300000,
                "minNonceBits": 128,
            }
        }
    })
}

pub fn manifest_json() -> String {
    json!({
        "short_name": "HandCash",
        "name": "HandCash Desktop",
        "start_url": ".",
        "display": "standalone",
        "theme_color": "#00d46a",
        "background_color": "#07140f",
        "icons": [{ "src": "favicon.ico", "sizes": "64x64 32x32 24x24 16x16", "type": "image/x-icon" }],
        "babbage": {
            "trust": {
                "name": "HandCash",
                "note": "Official HandCash Desktop — keys stay on your machine",
                "icon": "https://localhost:2121/favicon.ico",
            },
            "oneSat": one_sat_app_capabilities(),
        }
    })
    .to_string()
}

pub fn health_json() -> String {
    json!({
        "ok": true,
        "service": "handcash-brc100",
        "bridge": "http",
        "oneSat": one_sat_app_capabilities(),
    })
    .to_string()
}

const WALLET_ORIGINS_PROD: &[&str] = &[
    "https://localhost",
    "capacitor://localhost",
];

const WALLET_ORIGINS_DEV: &[&str] = &["http://localhost:5173"];

const ALLOW_DEV_ORIGINS: bool = cfg!(any(debug_assertions, feature = "dev-origins"));

pub fn device_peer_origin_allowed_with_dev(origin: Option<&str>, allow_dev: bool) -> bool {
    match origin {
        None => true,
        Some(o) => {
            WALLET_ORIGINS_PROD.contains(&o)
                || (allow_dev && WALLET_ORIGINS_DEV.contains(&o))
        }
    }
}

pub fn device_peer_origin_allowed(origin: Option<&str>) -> bool {
    device_peer_origin_allowed_with_dev(origin, ALLOW_DEV_ORIGINS)
}

pub fn device_peer_cors_headers(origin: Option<&str>) -> Vec<(&'static str, String)> {
    let Some(o) = origin else {
        return vec![("Vary", "Origin".into())];
    };
    if !device_peer_origin_allowed(Some(o)) {
        return vec![("Vary", "Origin".into())];
    }
    vec![
        ("Access-Control-Allow-Origin", o.to_string()),
        ("Access-Control-Allow-Headers", DEVICE_PEER_ALLOWED_HEADERS.into()),
        ("Access-Control-Allow-Methods", "GET, POST, OPTIONS".into()),
        ("Access-Control-Allow-Private-Network", "true".into()),
        ("Vary", "Origin".into()),
    ]
}

pub fn summarize_error_body(body: &str) -> String {
    if body.is_empty() {
        return "(empty body)".into();
    }
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(body) {
        let code = map.get("code").and_then(|v| v.as_str());
        let desc = map
            .get("description")
            .or_else(|| map.get("message"))
            .and_then(|v| v.as_str());
        let mut parts = Vec::new();
        if let Some(c) = code {
            if !c.is_empty() {
                parts.push(c);
            }
        }
        if let Some(d) = desc {
            if !d.is_empty() {
                parts.push(d);
            }
        }
        if !parts.is_empty() {
            return truncate_for_log(&parts.join(": "));
        }
    }
    truncate_for_log(body)
}

fn truncate_for_log(text: &str) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > 300 {
        let mut s: String = flat.chars().take(300).collect();
        s.push('…');
        s
    } else {
        flat
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_reads_vs_spends_and_deadlines() {
        assert!(!is_spend_method_path("/getVersion"));
        assert!(!is_spend_method_path("/listOutputs/"));
        assert!(is_spend_method_path("/createAction"));
        assert!(is_spend_method_path("/sendCoins"));
        assert!(is_spend_method_path("/unknownFutureWriteMethod"));
        assert_eq!(bridge_deadline_ms("/getVersion"), BRIDGE_DEADLINE_MS);
        assert_eq!(bridge_deadline_ms("/createAction"), SPEND_DEADLINE_MS);
        assert_eq!(bridge_deadline_code("/createAction"), "WALLET_BRIDGE_PENDING");
        assert_eq!(bridge_deadline_code("/getVersion"), "WALLET_BRIDGE_TIMEOUT");
    }

    #[test]
    fn enriches_brc326_wallet_failures_without_overwriting_existing_class() {
        let out = with_wallet_failure(400, r#"{"code":"INSUFFICIENT_FUNDS"}"#, "/createAction");
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["class"], json!("insufficient-funds"));
        assert_eq!(parsed["retry"], json!("check-first"));

        // Unknown error on a spend path must be uncertain-delivery.
        let unknown_spend = with_wallet_failure(500, r#"{"description":"boom"}"#, "/createAction");
        let parsed2: Value = serde_json::from_str(&unknown_spend).unwrap();
        assert_eq!(parsed2["class"], json!("uncertain-delivery"));
        assert_eq!(parsed2["retry"], json!("check-first"));

        // Existing valid class passes untouched.
        let raw = r#"{"class":"locked","fault":"none","retry":"safe"}"#;
        assert_eq!(with_wallet_failure(403, raw, "/createAction"), raw);
    }

    #[test]
    fn enforces_device_peer_origin_allowlist() {
        assert!(device_peer_origin_allowed(None));
        assert!(device_peer_origin_allowed(Some("https://localhost")));
        assert!(device_peer_origin_allowed(Some("capacitor://localhost")));
        assert!(!device_peer_origin_allowed(Some("null")));
        assert_eq!(device_peer_cors_headers(Some("null")), vec![("Vary", "Origin".into())]);
        assert!(!device_peer_origin_allowed(Some("https://evil.example")));
        assert_eq!(device_peer_cors_headers(Some("https://evil.example")), vec![("Vary", "Origin".into())]);
        // Dev Vite origin is only allowed when debug_assertions or dev-origins feature is active.
        assert!(device_peer_origin_allowed_with_dev(Some("http://localhost:5173"), true));
        assert!(!device_peer_origin_allowed_with_dev(Some("http://localhost:5173"), false));
        assert!(device_peer_origin_allowed_with_dev(Some("https://localhost"), false));
        if ALLOW_DEV_ORIGINS {
            assert!(device_peer_origin_allowed(Some("http://localhost:5173")));
            assert!(!device_peer_cors_headers(Some("http://localhost:5173")).is_empty());
        } else {
            assert!(!device_peer_origin_allowed(Some("http://localhost:5173")));
            assert_eq!(device_peer_cors_headers(Some("http://localhost:5173")), vec![("Vary", "Origin".into())]);
        }
    }

    #[test]
    fn strict_url_and_loopback_validation_fuzz_table() {
        for allowed in [
            "https://handcash.io",
            "https://brc-cloud.handcash.io/v1/messagebox",
            "https://market.handcash.io:8443/items?q=1",
            "http://localhost",
            "http://localhost:5173/app",
            "http://sub.localhost:3000/",
            "http://127.0.0.1:3321",
            "http://127.0.0.2:8080/api",
            "http://[::1]:3321/health",
        ] {
            assert!(is_allowed_https_or_loopback_url(allowed), "expected allowed: {allowed}");
            assert!(extract_strict_web_origin(allowed).is_some(), "expected origin for: {allowed}");
        }

        for rejected in [
            "",
            "http://evil.com",
            "http://127.0.0.1.evil.tld",
            "http://127.0.0.1.evil.tld:3321/api",
            "http://localhost.evil.tld",
            "http://localhost.evil.tld:5173",
            "http://localhost@evil.com",
            "http://127.0.0.1@evil.com",
            "http://[::1]@evil.com",
            "https://localhost@evil.com",
            "https://user:pass@handcash.io",
            "http://user:pass@127.0.0.1:3321",
            "http://0.0.0.0:3321",
            "http://169.254.169.254/latest/meta-data",
            "http://[::ffff:127.0.0.1]:3321",
            "http://-bad.localhost:3000",
            "http://..localhost:3000",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "data:text/html,<script>alert(1)</script>",
            "ws://localhost:3321",
            "http://localhost\r\n@evil.com",
        ] {
            assert!(!is_allowed_https_or_loopback_url(rejected), "must reject URL: {rejected}");
            assert!(extract_strict_web_origin(rejected).is_none(), "must not extract origin: {rejected}");
            assert!(validate_bridge_origin(rejected).is_none(), "must reject bridge origin: {rejected}");
        }

        assert!(is_strict_loopback_http_url("http://127.0.0.1:3321"));
        assert!(is_strict_loopback_http_url("https://localhost:3321"));
        assert!(is_strict_loopback_http_url("http://[::1]:3321"));
        assert!(!is_strict_loopback_http_url("https://handcash.io"));
        assert!(!is_strict_loopback_http_url("http://127.0.0.1.evil.tld:3321"));
        assert!(!is_strict_loopback_http_url("http://127.0.0.1@evil.com:3321"));
        assert_eq!(validate_bridge_origin("http://127.0.0.1:3321").as_deref(), Some("http://127.0.0.1:3321"));
        assert_eq!(validate_bridge_origin("https://market.handcash.io").as_deref(), Some("https://market.handcash.io"));
        assert_eq!(
            validate_bridge_origin("moz-extension://550e8400-e29b-41d4-a716-446655440000").as_deref(),
            Some("moz-extension://550e8400-e29b-41d4-a716-446655440000")
        );
        assert_eq!(
            validate_bridge_origin("chrome-extension://abcdefghijklmnop").as_deref(),
            Some("chrome-extension://abcdefghijklmnop")
        );
        assert_eq!(
            validate_bridge_origin("safari-web-extension://550e8400-e29b-41d4-a716-446655440000").as_deref(),
            Some("safari-web-extension://550e8400-e29b-41d4-a716-446655440000")
        );
        for bad_ext in [
            "moz-extension://",
            "moz-extension://550e8400-e29b-41d4-a716-446655440000/",
            "moz-extension://550e8400-e29b-41d4-a716-446655440000/popup.html",
            "moz-extension://550e8400-e29b-41d4-a716-446655440000?q=1",
            "moz-extension://550e8400-e29b-41d4-a716-446655440000#frag",
            "moz-extension://user:pass@550e8400-e29b-41d4-a716-446655440000",
            "moz-extension://550e8400-e29b-41d4-a716-446655440000:8080",
            "moz-extension://550E8400-E29B-41D4-A716-446655440000",
            "chrome-extension://abcdefghijklmnop/popup.html",
        ] {
            assert!(validate_bridge_origin(bad_ext).is_none(), "must reject extension origin: {bad_ext}");
        }
    }

    #[test]
    fn migration_bridge_methods_and_failure_classes() {
        assert!(!is_spend_method_path("/beginHandCashImport"));
        assert!(!is_spend_method_path("/openKeyRecovery"));
        assert!(!is_spend_method_path("/getLegacyAddress"));
        assert!(!is_spend_method_path("/listMigrationTxids"));
        assert!(is_spend_method_path("/completeHandCashImport"));
        assert_eq!(wallet_failure_for(Some("IMPORT_REVIEW_DENIED"), 403, "/completeHandCashImport"), DENIED);
        assert_eq!(wallet_failure_for(Some("IMPORT_REVIEW_EXPIRED"), 408, "/completeHandCashImport"), GRANT_EXPIRED);
        assert_eq!(wallet_failure_for(Some("IMPORT_REVIEW_REVOKED"), 403, "/completeHandCashImport"), POLICY);
        assert_eq!(wallet_failure_for(Some("IMPORT_ALREADY_USED"), 409, "/completeHandCashImport"), INVALID);
        assert_eq!(wallet_failure_for(Some("MIGRATION_PENDING_REVIEW_UNAVAILABLE"), 403, "/refreshLegacyAddress"), NOT_HERE);
        assert_eq!(wallet_failure_for(Some("IMPORT_SAVE_FAILED"), 400, "/completeHandCashImport"), LATER);
    }

    #[test]
    fn manifest_json_never_embeds_secp256k1_generator_point() {
        let body = manifest_json();
        assert!(!body.contains("0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798"));
        let parsed: Value = serde_json::from_str(&body).unwrap();
        assert!(parsed["babbage"]["trust"].get("publicKey").is_none());
    }

    #[test]
    fn bridge_and_device_peer_cors_use_explicit_allowlist_and_never_allow_credentials() {
        let b = bridge_cors_headers_for_origin(Some("https://app.example"));
        assert!(b.iter().any(|(k, v)| *k == "Access-Control-Allow-Origin" && v == "https://app.example"));
        assert!(b.iter().any(|(k, v)| *k == "Access-Control-Allow-Headers" && v == BRIDGE_ALLOWED_HEADERS));
        assert!(b.iter().any(|(k, v)| *k == "Vary" && v == "Origin"));
        assert!(!b.iter().any(|(k, v)| *k == "Access-Control-Allow-Headers" && v == "*"));
        assert!(!b.iter().any(|(k, v)| *k == "Access-Control-Expose-Headers" && v == "*"));
        assert!(!b.iter().any(|(k, _)| k.eq_ignore_ascii_case("Access-Control-Allow-Credentials")));

        let no_origin = bridge_cors_headers_for_origin(None);
        assert!(no_origin.iter().any(|(k, v)| *k == "Vary" && v == "Origin"));
        assert!(!no_origin.iter().any(|(k, _)| *k == "Access-Control-Allow-Origin"));
        assert!(!no_origin.iter().any(|(k, _)| k.eq_ignore_ascii_case("Access-Control-Allow-Credentials")));

        let dp = device_peer_cors_headers(Some("https://localhost"));
        assert!(dp.iter().any(|(k, v)| *k == "Access-Control-Allow-Headers" && v == DEVICE_PEER_ALLOWED_HEADERS));
        assert!(dp.iter().any(|(k, v)| *k == "Vary" && v == "Origin"));
        assert!(!dp.iter().any(|(k, v)| *k == "Access-Control-Allow-Headers" && v == "*"));
        assert!(!dp.iter().any(|(k, _)| k.eq_ignore_ascii_case("Access-Control-Allow-Credentials")));

        let dp_none = device_peer_cors_headers(None);
        assert!(dp_none.iter().any(|(k, v)| *k == "Vary" && v == "Origin"));
        let dp_bad = device_peer_cors_headers(Some("https://evil.example"));
        assert!(dp_bad.iter().any(|(k, v)| *k == "Vary" && v == "Origin"));
        assert!(!dp_bad.iter().any(|(k, _)| *k == "Access-Control-Allow-Origin"));
    }

    #[test]
    fn bridge_deadline_message_strips_query_strings() {
        let spend = bridge_deadline_message("POST", "/createAction?token=secret-tok");
        assert!(spend.starts_with("WALLET_BRIDGE_PENDING:"), "{spend}");
        assert!(spend.contains("/createAction"), "{spend}");
        assert!(!spend.contains("secret-tok"), "{spend}");
        assert!(!spend.contains("?"), "{spend}");

        let read = bridge_deadline_message("GET", "/getVersion?challenge=secret-q");
        assert!(read.starts_with("WALLET_BRIDGE_TIMEOUT:"), "{read}");
        assert!(read.contains("/getVersion"), "{read}");
        assert!(!read.contains("secret-q"), "{read}");
        assert!(!read.contains("?"), "{read}");
    }
}
