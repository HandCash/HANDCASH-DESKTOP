// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pure-Rust BRC-CLOUD handles market wiring for `handcash-app`.
//!
//! Connects `handcash_engine::handle_market` to:
//! - BRC-CLOUD `/v1/handle-market/quote`, `/v1/handle-market/orders/:id/fulfil`,
//!   `/.well-known/metanet-handles/resolve`, and `/v1/claim/challenge` + `/v1/claim`
//!   with `HandCash-request-v1` identity signatures.
//! - The native wallet payment prompt (`brc100_native::request_wallet_payment_consent`).
//! - Native BSV payment (`AppServices::send_bsv_async`).
//! - Account-scoped durable storage (`services.durable`) so paid purchases survive
//!   restarts and resume without ever paying twice.

use crate::brc100_native;
use crate::health::PUBLIC_BRC_CLOUD_ORIGIN;
use crate::native_services::signed_identity_request_headers;
use crate::state::{now_ms, AppServices, SessionSummary};
use handcash_engine::handle_market::{
    buy_handle, display_handle, parse_purchases_json, resume_handle_purchases,
    serialize_purchases_json, BoxFuture, HandleIssueError, HandleIssueErrorCode,
    HandleIssueResult, HandleIssueScope, HandleMarketError, HandleMarketErrorCode,
    HandleMarketFulfilment, HandleMarketOrder, HandleMarketProvider, HandleMarketServerError,
    HandlePurchase, HandlePurchaseOutcome, HandlePurchaseResult, HandlePurchaseStore,
    HANDLE_MARKET_ENABLED, HANDLE_MARKET_SCOPE, HANDLE_PURCHASES_STORAGE_KEY,
    HOME_HANDLE_DOMAIN,
};
use handcash_primitives::keys::SecretKeyBytes;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

const WALLET_ORIGIN: &str = "https://handcash.io";
const PAYMENT_PROMPT_TIMEOUT: Duration = Duration::from_secs(120);

/// Canonical legacy handle redemption page (`items-market /claim-handle`).
/// Override with `HANDCASH_CLAIM_HANDLE_URL` when testing preprod or local hosts.
pub fn claim_handle_url() -> String {
    std::env::var("HANDCASH_CLAIM_HANDLE_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "https://market.handcash.io/claim-handle".to_string())
}

/// Browser handle market page hosted via the HandCash services proxy.
pub fn handle_market_web_url() -> String {
    format!("{}/handles", handcash_primitives::HANDCASH_SERVICES_PROXY_URL)
}

/// Whether the handles market is enabled on the client (BRC-CLOUD remains the live gate).
pub fn handle_market_enabled() -> bool {
    match std::env::var("HANDCASH_HANDLE_MARKET_ENABLED").ok().as_deref() {
        Some("0" | "false" | "FALSE") => false,
        Some("1" | "true" | "TRUE") => true,
        _ => HANDLE_MARKET_ENABLED,
    }
}

/// Account-scoped durable key for pending / refund-owed handle purchases.
pub fn handle_purchases_storage_key(chain: &str, account_index: u32, identity_key: &str) -> String {
    let ik = identity_key.trim().to_ascii_lowercase();
    format!("{HANDLE_PURCHASES_STORAGE_KEY}:wallet:{chain}:{account_index}:{ik}")
}

/// Read all durable pending or refund-owed handle purchases for `profile`.
pub fn list_pending_handle_purchases(
    services: &AppServices,
    profile: &SessionSummary,
) -> Vec<HandlePurchase> {
    let key =
        handle_purchases_storage_key(&profile.chain, profile.account_index, &profile.identity_key);
    parse_purchases_json(services.durable.get(&key).as_deref())
}

/// Persist a newly issued/claimed handle into durable storage (appending/upserting
/// into the multi-handle store without overwriting previously owned handles) so
/// `IdentityPanel` and `WalletAccountMenu` immediately display all owned handles.
pub fn save_claimed_handle_record(
    services: &AppServices,
    profile: &SessionSummary,
    issued: &HandleIssueResult,
) {
    save_claimed_handle_record_with_ipt(services, profile, issued, None);
}

fn save_claimed_handle_record_with_ipt(
    services: &AppServices,
    profile: &SessionSummary,
    issued: &HandleIssueResult,
    server_ipt: Option<&brc100_native::ClaimedHandleIpt>,
) {
    let ipt = server_ipt.cloned().or_else(|| {
        match (issued.ipt_asset_id.as_deref(), issued.ipt_outpoint.as_deref()) {
            (Some(asset_id), Some(outpoint)) => Some(brc100_native::ClaimedHandleIpt {
                asset_id: asset_id.to_string(),
                outpoint: outpoint.to_string(),
                txid: issued.ipt_txid.clone(),
                deploy_outpoint: None,
                beacon_outpoint: None,
                issuer_identity_key: None,
                fee_mode: None,
            }),
            _ => None,
        }
    });
    let state = brc100_native::ClaimedHandleState {
        handle: issued.handle.trim().trim_start_matches(['$', '@']).to_ascii_lowercase(),
        display: issued.display.clone(),
        identity_key: issued.identity_key.trim().to_ascii_lowercase(),
        claimed_at: now_ms(),
        certificate: Some(issued.certificate.clone()),
        ipt,
    };
    brc100_native::upsert_claimed_cloud_handle(services, profile, &state);
}

/// Returns `true` when `wire_json` is a BRC-CLOUD `bnt` messagebox
/// server-issued handle binding delivery (`v: 1, t: "handle-delivery"`).
pub(crate) fn is_handle_delivery_wire(wire_json: &str) -> bool {
    serde_json::from_str::<Value>(wire_json).is_ok_and(|wire| {
        wire.get("v").and_then(Value::as_u64) == Some(1)
            && wire.get("t").and_then(Value::as_str) == Some("handle-delivery")
    })
}

/// Ingest a server-delivered BRC-169 / BRC-253 handle binding received via the `bnt`
/// messagebox. Cryptographically verifies the handle certificate against the pinned
/// domain certifier (with optional `serverCertificate` delegation), verifies and stores
/// `walletCertificate` if present (also supporting `serverCertificate` delegation),
/// verifies compact `iptnft` metadata, persists the handle record, and records activity.
pub(crate) fn ingest_inbound_handle_delivery_wire(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &handcash_primitives::keys::KeyDeriver,
    sender_ik: &str,
    wire_json: &str,
) -> Result<bool, String> {
    ingest_inbound_handle_delivery_wire_with_pinned(
        services,
        summary,
        deriver,
        sender_ik,
        wire_json,
        brc100_native::HOME_HANDLE_CERTIFIER_PUB,
    )
}

fn ingest_inbound_handle_delivery_wire_with_pinned(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &handcash_primitives::keys::KeyDeriver,
    sender_ik: &str,
    wire_json: &str,
    pinned_certifier: &str,
) -> Result<bool, String> {
    let res = ingest_inbound_handle_delivery_wire_inner(
        services,
        summary,
        deriver,
        sender_ik,
        wire_json,
        pinned_certifier,
    );
    if let Err(ref err) = res {
        log::warn!(
            "[handle-delivery] ingest_inbound_handle_delivery_wire rejected (sender={}): {err}",
            sender_ik.trim()
        );
        services.host_log.append(
            "warn",
            "handle-delivery",
            &format!("rejected (sender={}): {err}", sender_ik.trim()),
        );
    }
    res
}

fn ingest_inbound_handle_delivery_wire_inner(
    services: &AppServices,
    summary: &SessionSummary,
    deriver: &handcash_primitives::keys::KeyDeriver,
    sender_ik: &str,
    wire_json: &str,
    pinned_certifier: &str,
) -> Result<bool, String> {
    let wire: Value = serde_json::from_str(wire_json)
        .map_err(|_| "INVALID: malformed handle-delivery JSON".to_string())?;
    if wire.get("v").and_then(Value::as_u64) != Some(1)
        || wire.get("t").and_then(Value::as_str) != Some("handle-delivery")
    {
        return Err("INVALID: unsupported handle-delivery message type".to_string());
    }
    let raw_handle = wire
        .get("handle")
        .and_then(Value::as_str)
        .ok_or_else(|| "INVALID: missing handle in handle-delivery".to_string())?;
    let handle = brc100_native::normalize_handle_name(raw_handle);
    if handle.is_empty() {
        return Err("INVALID: empty handle in handle-delivery".to_string());
    }
    let identity_key = wire
        .get("identityKey")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let active_ik = summary.identity_key.trim().to_ascii_lowercase();
    if identity_key.is_empty() || identity_key != active_ik {
        return Err("INVALID: handle-delivery identityKey does not match active account".to_string());
    }
    let domain = wire
        .get("domain")
        .and_then(Value::as_str)
        .unwrap_or(brc100_native::HOME_HANDLE_DOMAIN)
        .trim()
        .to_ascii_lowercase();
    let display = wire
        .get("display")
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("@{handle}@{domain}"));
    let raw_certificate = wire
        .get("certificate")
        .cloned()
        .filter(|v| !v.is_null())
        .ok_or_else(|| "INVALID: handle-delivery missing certificate".to_string())?;
    let is_home_domain =
        domain == brc100_native::HOME_HANDLE_DOMAIN || domain == HOME_HANDLE_DOMAIN;
    let pinned = is_home_domain.then_some(pinned_certifier);
    let verified_cert = match brc100_native::verify_handle_certificate_with_server_cert(
        &raw_certificate,
        &handle,
        &domain,
        &identity_key,
        pinned,
        wire.get("serverCertificate"),
    ) {
        brc100_native::HandleCertificateVerdict::Verified(c) => c,
        brc100_native::HandleCertificateVerdict::Refused(reason) => {
            return Err(format!(
                "INVALID: handle-delivery certificate verification failed ({reason})"
            ));
        }
    };
    let sender_norm = sender_ik.trim().to_ascii_lowercase();
    let certifier_norm = verified_cert
        .get("certifier")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let pinned_norm = pinned_certifier.trim().to_ascii_lowercase();
    if sender_norm.is_empty() || (sender_norm != certifier_norm && sender_norm != pinned_norm) {
        return Err("INVALID: handle-delivery sender is not the handle certifier".to_string());
    }
    if let Some(wc) = wire.get("walletCertificate").filter(|v| !v.is_null()) {
        if !brc100_native::sync_held_handle_certificate_with_server_cert(
            services,
            &identity_key,
            Some(wc),
            pinned_certifier,
            wire.get("serverCertificate"),
            Some(deriver),
        ) {
            return Err("INVALID: handle-delivery walletCertificate failed verification".to_string());
        }
    }
    let has_iptnft = wire.get("iptnft").is_some_and(Value::is_object);
    let server_ipt = brc100_native::parse_claimed_handle_ipt(&wire, &handle, &identity_key);
    if has_iptnft && server_ipt.is_none() {
        return Err("INVALID: handle-delivery iptnft failed verification".to_string());
    }
    let existing = brc100_native::read_claimed_cloud_handles(services, summary)
        .into_iter()
        .find(|h| h.handle.eq_ignore_ascii_case(&handle));
    let already_present = existing.as_ref().is_some_and(|e| {
        let cert_matches = e.certificate.as_ref() == Some(&verified_cert);
        let ipt_matches = match (&e.ipt, &server_ipt) {
            (_, None) => true,
            (Some(a), Some(b)) => a.outpoint == b.outpoint && a.asset_id == b.asset_id,
            (None, Some(_)) => false,
        };
        cert_matches && ipt_matches
    });
    let issued = HandleIssueResult {
        handle: handle.clone(),
        domain,
        display,
        identity_key,
        certificate: verified_cert,
        ipt_asset_id: server_ipt.as_ref().map(|i| i.asset_id.clone()),
        ipt_txid: server_ipt.as_ref().and_then(|i| i.txid.clone()),
        ipt_outpoint: server_ipt.as_ref().map(|i| i.outpoint.clone()),
    };
    save_claimed_handle_record_with_ipt(services, summary, &issued, server_ipt.as_ref());
    if !already_present {
        if let Some(ref ipt_info) = server_ipt {
            brc100_native::record_claimed_handle_ipt_activity(
                services,
                summary,
                &issued.handle,
                ipt_info,
                WALLET_ORIGIN,
            );
        }
    }
    Ok(!already_present)
}

/// Account-scoped durable `HandlePurchaseStore` backed by `services.durable`.
pub struct AppHandlePurchaseStore {
    services: Arc<AppServices>,
    storage_key: String,
}

impl AppHandlePurchaseStore {
    pub fn for_profile(services: Arc<AppServices>, profile: &SessionSummary) -> Self {
        let storage_key = handle_purchases_storage_key(
            &profile.chain,
            profile.account_index,
            &profile.identity_key,
        );
        Self {
            services,
            storage_key,
        }
    }

    fn write_updated<F>(&self, mutate: F)
    where
        F: FnOnce(&mut Vec<HandlePurchase>),
    {
        let _ = self.services.durable.update(&self.storage_key, |existing| {
            let mut items = parse_purchases_json(existing.as_deref());
            mutate(&mut items);
            Ok(Some(serialize_purchases_json(&items)))
        });
    }
}

impl HandlePurchaseStore for AppHandlePurchaseStore {
    fn load(&self) -> Vec<HandlePurchase> {
        parse_purchases_json(self.services.durable.get(&self.storage_key).as_deref())
    }

    fn save(&self, purchase: HandlePurchase) {
        self.write_updated(|items| {
            items.retain(|p| p.order_id != purchase.order_id);
            items.push(purchase);
        });
    }

    fn remove(&self, order_id: &str) {
        self.write_updated(|items| {
            items.retain(|p| p.order_id != order_id);
        });
    }
}

type PayOverride = Arc<dyn Fn(&str, u64, &str) -> Result<String, String> + Send + Sync>;
type PayBeefOverride =
    Arc<dyn Fn(&str, u64, &str) -> Result<(String, Option<String>), String> + Send + Sync>;

/// Live BRC-CLOUD + wallet provider for `handcash_engine::handle_market`.
pub struct WalletHandleMarketProvider {
    services: Arc<AppServices>,
    store: AppHandlePurchaseStore,
    base_url: String,
    pinned_certifier: String,
    enabled: bool,
    client: reqwest::Client,
    sleep_scale_ms: Option<u64>,
    pay_override: Option<PayOverride>,
    pay_beef_override: Option<PayBeefOverride>,
    require_card_ipt: bool,
}

impl WalletHandleMarketProvider {
    pub fn new(services: Arc<AppServices>, profile: &SessionSummary) -> Self {
        let store = AppHandlePurchaseStore::for_profile(Arc::clone(&services), profile);
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            services,
            store,
            base_url: PUBLIC_BRC_CLOUD_ORIGIN.trim_end_matches('/').to_string(),
            pinned_certifier: brc100_native::HOME_HANDLE_CERTIFIER_PUB.to_string(),
            enabled: handle_market_enabled(),
            client,
            sleep_scale_ms: None,
            pay_override: None,
            pay_beef_override: None,
            require_card_ipt: false,
        }
    }

    /// Fail claim if fetching BRC-CLOUD 3D handle card assets or minting the IPT fails.
    pub fn with_require_card_ipt(mut self, require: bool) -> Self {
        self.require_card_ipt = require;
        self
    }

    /// Configure a custom BRC-CLOUD base URL (used by integration tests and dev hosts).
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into().trim_end_matches('/').to_string();
        self
    }

    /// Override the pinned BRC-169 certifier public key (used by hermetic tests).
    pub fn with_pinned_certifier(mut self, certifier_pub: impl Into<String>) -> Self {
        self.pinned_certifier = certifier_pub.into().trim().to_ascii_lowercase();
        self
    }

    /// Explicitly override whether the market is enabled.
    pub fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Cap retry sleep duration (ms) for fast deterministic tests.
    pub fn with_sleep_cap_ms(mut self, cap_ms: u64) -> Self {
        self.sleep_scale_ms = Some(cap_ms);
        self
    }

    /// Override the payment step for hermetic tests that mock ARC broadcast.
    pub fn with_pay_override<F>(mut self, f: F) -> Self
    where
        F: Fn(&str, u64, &str) -> Result<String, String> + Send + Sync + 'static,
    {
        self.pay_override = Some(Arc::new(f));
        self
    }

    /// Override the payment step returning `(txid, optional hex Atomic BEEF)`.
    pub fn with_pay_beef_override<F>(mut self, f: F) -> Self
    where
        F: Fn(&str, u64, &str) -> Result<(String, Option<String>), String> + Send + Sync + 'static,
    {
        self.pay_beef_override = Some(Arc::new(f));
        self
    }

    fn active_root_and_summary(
        &self,
        expected_ik: &str,
    ) -> Result<(SecretKeyBytes, SessionSummary), HandleMarketServerError> {
        let guard = self
            .services
            .session
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some(active) = guard.as_ref() else {
            return Err(HandleMarketServerError::new(
                "wrong-identity",
                403,
                "HandCash is locked",
            ));
        };
        if !active
            .summary
            .identity_key
            .eq_ignore_ascii_case(expected_ik)
        {
            return Err(HandleMarketServerError::new(
                "wrong-identity",
                403,
                "HandCash is not signing with that identity key",
            ));
        }
        Ok((active.deriver.root_key().clone(), active.summary.clone()))
    }

    async fn market_post_json(
        &self,
        path: &str,
        scope_ik: &str,
        request_scope: &str,
        body: &Value,
    ) -> Result<Value, HandleMarketServerError> {
        if !handcash_shell::bridge_protocol::is_allowed_https_or_loopback_url(&self.base_url) {
            return Err(HandleMarketServerError::new(
                "invalid-url",
                400,
                "Handle market base URL must be https:// or loopback http://",
            ));
        }
        let (root, _) = self.active_root_and_summary(scope_ik)?;
        let url = format!("{}{path}", self.base_url);
        let body_bytes = serde_json::to_vec(body).unwrap_or_default();
        let headers = signed_identity_request_headers(
            &root,
            request_scope,
            "POST",
            &url,
            "application/json",
            &body_bytes,
            now_ms(),
            "",
            "",
            "",
        )
        .map_err(|e| HandleMarketServerError::new("wrong-identity", 403, e))?;

        let mut req = self
            .client
            .post(&url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json");
        for (k, v) in headers {
            req = req.header(k, v);
        }
        let res = req
            .body(body_bytes)
            .send()
            .await
            .map_err(|e| HandleMarketServerError::transport(e.to_string()))?;
        let status = res.status().as_u16();
        let text = res.text().await.unwrap_or_default();
        let data: Option<Value> = serde_json::from_str(&text).ok();
        if !(200..300).contains(&status) {
            let (code, msg) = extract_error_code_and_message(data.as_ref(), status, &text);
            return Err(HandleMarketServerError::new(code, status, msg));
        }
        data.ok_or_else(|| {
            HandleMarketServerError::new("invalid-json", status, "Invalid JSON from BRC-CLOUD")
        })
    }
}

fn extract_error_code_and_message(data: Option<&Value>, status: u16, raw: &str) -> (String, String) {
    if let Some(d) = data {
        if let Some(err) = d.get("error") {
            if let Some(s) = err.as_str() {
                return (s.to_string(), s.to_string());
            }
            if let Some(obj) = err.as_object() {
                let code = obj
                    .get("code")
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
                    .unwrap_or_else(|| format!("http-{status}"));
                let msg = obj
                    .get("message")
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
                    .unwrap_or_else(|| code.clone());
                return (code, msg);
            }
        }
        if let Some(msg) = d.get("message").and_then(Value::as_str) {
            return (format!("http-{status}"), msg.to_string());
        }
    }
    let fallback = if raw.trim().is_empty() {
        format!("http-{status}")
    } else {
        raw.chars().take(160).collect()
    };
    (format!("http-{status}"), fallback)
}

fn url_encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

impl HandleMarketProvider for WalletHandleMarketProvider {
    fn enabled(&self) -> bool {
        self.enabled
    }

    fn sleep(&self, ms: u64) -> BoxFuture<'_, ()> {
        let wait = self.sleep_scale_ms.map(|c| ms.min(c)).unwrap_or(ms);
        Box::pin(async move {
            if wait > 0 {
                tokio::time::sleep(Duration::from_millis(wait)).await;
            }
        })
    }

    fn active_identity_key(&self) -> Option<String> {
        self.services
            .session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|s| s.summary.identity_key.to_ascii_lowercase())
    }

    fn holder_of(&self, handle: &str) -> BoxFuture<'_, Result<Option<String>, HandleMarketServerError>> {
        let handle = handle.to_string();
        let url = format!(
            "{}/.well-known/metanet-handles/resolve?handle={}",
            self.base_url,
            url_encode_component(&handle)
        );
        let client = self.client.clone();
        Box::pin(async move {
            let res = client
                .get(&url)
                .header("Accept", "application/json")
                .send()
                .await
                .map_err(|e| HandleMarketServerError::transport(e.to_string()))?;
            let status = res.status().as_u16();
            if status == 404 || status == 410 {
                return Ok(None);
            }
            let text = res.text().await.unwrap_or_default();
            let data: Option<Value> = serde_json::from_str(&text).ok();
            if !(200..300).contains(&status) {
                let (code, msg) = extract_error_code_and_message(data.as_ref(), status, &text);
                return Err(HandleMarketServerError::new(code, status, msg));
            }
            let Some(v) = data else {
                return Err(HandleMarketServerError::new(
                    "invalid-resolve",
                    status,
                    "Invalid resolve response",
                ));
            };
            let resolved_handle = v
                .get("handle")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let resolved_ik = v
                .get("identityKey")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !resolved_handle.eq_ignore_ascii_case(&handle) || resolved_ik.is_empty() {
                return Err(HandleMarketServerError::new(
                    "invalid-resolve",
                    status,
                    "Resolve answered for a different handle",
                ));
            }
            Ok(Some(resolved_ik.to_ascii_lowercase()))
        })
    }

    fn quote(&self, scope: &HandleIssueScope) -> BoxFuture<'_, Result<HandleMarketOrder, HandleMarketServerError>> {
        let scope = scope.clone();
        Box::pin(async move {
            let data = self
                .market_post_json(
                    "/v1/handle-market/quote",
                    &scope.identity_key,
                    HANDLE_MARKET_SCOPE,
                    &json!({
                        "handle": scope.handle,
                        "identityKey": scope.identity_key,
                    }),
                )
                .await?;
            let order_val = data.get("order").cloned().unwrap_or(Value::Null);
            serde_json::from_value::<HandleMarketOrder>(order_val).map_err(|e| {
                HandleMarketServerError::new("invalid-order", 502, format!("Invalid order: {e}"))
            })
        })
    }

    fn confirm(&self, order: &HandleMarketOrder) -> BoxFuture<'_, Result<bool, String>> {
        let services = Arc::clone(&self.services);
        let client = self.client.clone();
        let base_url = self.base_url.clone();
        let handle = order.handle.clone();
        let display = display_handle(&order.handle);
        let ik = order.identity_key.clone();
        let short_ik = if ik.len() > 16 {
            format!("{}…{}", &ik[..8], &ik[ik.len() - 8..])
        } else {
            ik.clone()
        };
        let price_sats = order.price_sats;
        let is_free = price_sats == 0;
        let title = if is_free { "Claim free handle" } else { "Buy a handle" };
        let summary = if is_free {
            format!("Claim {display} (free)")
        } else {
            format!("Buy {display}")
        };
        let details = vec![
            format!("Handle: {display}"),
            format!("Owner key: {short_ik}"),
            if is_free {
                "Issued free to this key (no satoshis paid) with embedded 3D handle card IPT".to_string()
            } else {
                "Issued to this key once paid with embedded 3D handle card IPT; refunded if HandCash cannot issue it".to_string()
            },
        ];
        Box::pin(async move {
            // Fetch buyer's live 3D GLB card from BRC-CLOUD and render 3D preview before showing confirmation.
            let glb_bytes = tokio::time::timeout(
                Duration::from_millis(2500),
                crate::handle_card_3d::fetch_handle_card_glb(&client, &base_url, &handle, &ik),
            )
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_else(crate::handle_card_3d::build_minimal_card_glb);
            let preview_uri = tokio::task::spawn_blocking(move || {
                crate::handle_card_3d::render_glb_to_png_data_uri(&glb_bytes, 320, 200, 22.0, -10.0).ok()
            })
            .await
            .map_err(|e| format!("3D preview render task failed: {e}"))?;
            let item_name = Some(format!("${handle} 3D Handle IPT"));
            let preview_kind = Some("handle-card-3d".to_string());
            tokio::task::spawn_blocking(move || {
                brc100_native::request_wallet_payment_consent_with_preview(
                    &services,
                    title,
                    &summary,
                    price_sats,
                    details,
                    item_name,
                    preview_uri,
                    preview_kind,
                    PAYMENT_PROMPT_TIMEOUT,
                )
            })
            .await
            .map_err(|e| e.to_string())
        })
    }

    fn pay(&self, to: &str, satoshis: u64, description: &str) -> BoxFuture<'_, Result<String, String>> {
        let to = to.to_string();
        let description = description.to_string();
        if let Some(override_fn) = self.pay_beef_override.as_ref().map(Arc::clone) {
            return Box::pin(async move { override_fn(&to, satoshis, &description).map(|(txid, _)| txid) });
        }
        if let Some(override_fn) = self.pay_override.as_ref().map(Arc::clone) {
            return Box::pin(async move { override_fn(&to, satoshis, &description) });
        }
        let services = Arc::clone(&self.services);
        Box::pin(async move { services.send_bsv_async(&to, satoshis, &description).await })
    }

    fn pay_with_beef(
        &self,
        to: &str,
        satoshis: u64,
        description: &str,
    ) -> BoxFuture<'_, Result<(String, Option<String>), String>> {
        let to = to.to_string();
        let description = description.to_string();
        if let Some(override_fn) = self.pay_beef_override.as_ref().map(Arc::clone) {
            return Box::pin(async move { override_fn(&to, satoshis, &description) });
        }
        if let Some(override_fn) = self.pay_override.as_ref().map(Arc::clone) {
            return Box::pin(async move { override_fn(&to, satoshis, &description).map(|txid| (txid, None)) });
        }
        let services = Arc::clone(&self.services);
        Box::pin(async move {
            let txid = services.send_bsv_async(&to, satoshis, &description).await?;
            let summary = services.current_session_summary();
            let beef = if let Some(s) = summary {
                services
                    .engine
                    .read_tx_beef(&s.account_id, s.generation, &txid)
                    .await
                    .ok()
                    .flatten()
                    .map(|bytes| handcash_primitives::encoding::encode_hex(&bytes))
            } else {
                None
            };
            Ok((txid, beef))
        })
    }

    fn fulfil(&self, purchase: &HandlePurchase) -> BoxFuture<'_, Result<HandleMarketFulfilment, HandleMarketServerError>> {
        let purchase = purchase.clone();
        let services = Arc::clone(&self.services);
        Box::pin(async move {
            let path = format!(
                "/v1/handle-market/orders/{}/fulfil",
                url_encode_component(&purchase.order_id)
            );
            let mut payload = serde_json::Map::new();
            if let Some(ref txid) = purchase.txid {
                if !txid.is_empty() {
                    payload.insert("txid".into(), json!(txid));
                }
            }
            let beef_hex = if let Some(ref b) = purchase.beef {
                (!b.is_empty()).then(|| b.clone())
            } else if let Some(ref txid) = purchase.txid {
                if let Some(s) = services.current_session_summary() {
                    services
                        .engine
                        .read_tx_beef(&s.account_id, s.generation, txid)
                        .await
                        .ok()
                        .flatten()
                        .map(|bytes| handcash_primitives::encoding::encode_hex(&bytes))
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(beef) = beef_hex {
                payload.insert("beef".into(), json!(beef));
            }
            let data = self
                .market_post_json(
                    &path,
                    &purchase.identity_key,
                    HANDLE_MARKET_SCOPE,
                    &Value::Object(payload),
                )
                .await?;
            serde_json::from_value::<HandleMarketFulfilment>(data).map_err(|e| {
                HandleMarketServerError::new("invalid-fulfil", 502, format!("Invalid fulfil response: {e}"))
            })
        })
    }

    fn issue(&self, _origin: &str, scope: &HandleIssueScope) -> BoxFuture<'_, Result<HandleIssueResult, HandleIssueError>> {
        let scope = scope.clone();
        Box::pin(async move {
            let (_, summary) = self
                .active_root_and_summary(&scope.identity_key)
                .map_err(|e| HandleIssueError::new(HandleIssueErrorCode::WrongKey, e.message, Some(e.code)))?;

            // 1. Fetch single-use claim challenge from BRC-CLOUD.
            let challenge_url = format!("{}/v1/claim/challenge", self.base_url);
            let ch_res = self
                .client
                .post(&challenge_url)
                .header("Content-Type", "application/json")
                .header("Accept", "application/json")
                .json(&json!({
                    "handle": scope.handle,
                    "identityKey": scope.identity_key,
                }))
                .send()
                .await
                .map_err(|e| HandleIssueError::new(HandleIssueErrorCode::Failed, e.to_string(), None))?;
            if !ch_res.status().is_success() {
                return Err(HandleIssueError::new(
                    HandleIssueErrorCode::Failed,
                    format!("Handle claim challenge failed ({})", ch_res.status().as_u16()),
                    None,
                ));
            }
            let ch_json: Value = ch_res
                .json()
                .await
                .map_err(|e| HandleIssueError::new(HandleIssueErrorCode::Failed, e.to_string(), None))?;
            let challenge = ch_json
                .get("challenge")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    HandleIssueError::new(
                        HandleIssueErrorCode::Failed,
                        "Handle claim challenge was not returned",
                        None,
                    )
                })?
                .to_string();

            // 2. Submit signed claim to `/v1/claim` with `handle-claim` scope.
            let claim_data = self
                .market_post_json(
                    "/v1/claim",
                    &scope.identity_key,
                    "handle-claim",
                    &json!({
                        "handle": scope.handle,
                        "identityKey": scope.identity_key,
                        "challenge": challenge,
                    }),
                )
                .await
                .map_err(map_claim_server_error)?;

            let returned_handle = claim_data
                .get("handle")
                .and_then(Value::as_str)
                .unwrap_or(&scope.handle)
                .to_ascii_lowercase();
            let returned_ik = claim_data
                .get("identityKey")
                .and_then(Value::as_str)
                .unwrap_or(&scope.identity_key)
                .to_ascii_lowercase();
            if returned_handle != scope.handle || returned_ik != scope.identity_key {
                return Err(HandleIssueError::new(
                    HandleIssueErrorCode::Failed,
                    "Another handle claim answered instead of this one. Resolve the handle before trying again.",
                    None,
                ));
            }
            let domain = claim_data
                .get("domain")
                .and_then(Value::as_str)
                .unwrap_or(brc100_native::HOME_HANDLE_DOMAIN)
                .to_ascii_lowercase();
            let display = claim_data
                .get("display")
                .and_then(Value::as_str)
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("@{returned_handle}@{domain}"));
            let raw_certificate = claim_data
                .get("certificate")
                .cloned()
                .filter(|v| !v.is_null())
                .ok_or_else(|| {
                    HandleIssueError::new(
                        HandleIssueErrorCode::Failed,
                        "HandCash bound the handle but returned no certificate. Resolve the handle to fetch it.",
                        None,
                    )
                })?;
            // HC-S14-01: Cryptographically verify the BRC-169 / BRC-52 handle certificate before storing.
            let is_home_domain = domain == brc100_native::HOME_HANDLE_DOMAIN || domain == HOME_HANDLE_DOMAIN;
            let pinned = is_home_domain.then_some(self.pinned_certifier.as_str());
            let verified_cert = match brc100_native::verify_handle_certificate_with_server_cert(
                &raw_certificate,
                &returned_handle,
                &domain,
                &returned_ik,
                pinned,
                claim_data.get("serverCertificate"),
            ) {
                brc100_native::HandleCertificateVerdict::Verified(c) => c,
                brc100_native::HandleCertificateVerdict::Refused(reason) => {
                    return Err(HandleIssueError::new(
                        HandleIssueErrorCode::Failed,
                        format!("Handle @{returned_handle}@{domain} failed BRC-169 certificate verification ({reason})."),
                        Some(reason.to_string()),
                    ));
                }
            };
            if let Some(wc) = claim_data.get("walletCertificate").filter(|v| !v.is_null()) {
                let active_deriver = self
                    .services
                    .session
                    .lock()
                    .ok()
                    .and_then(|g| g.as_ref().map(|s| s.deriver.clone()));
                if !brc100_native::sync_held_handle_certificate_with_server_cert(
                    &self.services,
                    &returned_ik,
                    Some(wc),
                    &self.pinned_certifier,
                    claim_data.get("serverCertificate"),
                    active_deriver.as_ref(),
                ) {
                    return Err(HandleIssueError::new(
                        HandleIssueErrorCode::Failed,
                        "Handle walletCertificate failed BRC-52 signature/keyring verification.",
                        Some("invalid-wallet-certificate".to_string()),
                    ));
                }
            }
            let active_deriver = self
                .services
                .session
                .lock()
                .ok()
                .and_then(|g| {
                    g.as_ref().and_then(|s| {
                        (s.summary.account_id == summary.account_id
                            && s.summary.generation == summary.generation
                            && s.summary.identity_key.eq_ignore_ascii_case(&returned_ik))
                            .then(|| s.deriver.clone())
                    })
                });
            let server_ipt =
                brc100_native::parse_claimed_handle_ipt(&claim_data, &returned_handle, &returned_ik);
            let mut ipt_asset_id = server_ipt.as_ref().map(|i| i.asset_id.clone());
            let mut ipt_txid = server_ipt.as_ref().and_then(|i| i.txid.clone());
            let mut ipt_outpoint = server_ipt.as_ref().map(|i| i.outpoint.clone());
            let has_server_iptnft = claim_data.get("iptnft").is_some_and(Value::is_object);
            if server_ipt.is_none() && has_server_iptnft {
                eprintln!("[handle-claim] server returned iptnft that failed handle/identityKey verification; skipping local mint");
            }
            if server_ipt.is_none() && !has_server_iptnft {
                if let Some(deriver) = active_deriver {
                    match crate::handle_card_3d::fetch_handle_card_assets(
                        &self.client,
                        &self.base_url,
                        &returned_handle,
                        &returned_ik,
                    )
                    .await
                    {
                        Ok(assets) => {
                            let svc_mint = Arc::clone(&self.services);
                            let sum_mint = summary.clone();
                            let h_mint = returned_handle.clone();
                            let mint_res = tokio::task::spawn_blocking(move || {
                                crate::bnt_native::issue_handle_card_ipt(
                                    &svc_mint,
                                    &sum_mint,
                                    &deriver,
                                    &h_mint,
                                    assets.glb,
                                    assets.image_media_type,
                                    assets.image_bytes,
                                    Some(WALLET_ORIGIN.to_string()),
                                )
                            })
                            .await
                            .map_err(|e| format!("Handle card IPT mint task failed: {e}"))
                            .and_then(|r| r);
                            match mint_res {
                                Ok(minted) => {
                                    ipt_asset_id = Some(minted.asset_id);
                                    ipt_txid = Some(minted.txid);
                                    ipt_outpoint = Some(minted.outpoint);
                                }
                                Err(err) => {
                                    if self.require_card_ipt {
                                        return Err(HandleIssueError::new(
                                            HandleIssueErrorCode::Failed,
                                            err,
                                            Some("handle-card-ipt-mint-failed".to_string()),
                                        ));
                                    }
                                    eprintln!("[handle-claim] 3D handle card IPT mint skipped: {err}");
                                }
                            }
                        }
                        Err(err) => {
                            if self.require_card_ipt {
                                return Err(HandleIssueError::new(
                                    HandleIssueErrorCode::Failed,
                                    err,
                                    Some("handle-card-assets-failed".to_string()),
                                ));
                            }
                            eprintln!("[handle-claim] 3D handle card asset fetch skipped: {err}");
                        }
                    }
                }
            }
            let issued = HandleIssueResult {
                handle: returned_handle,
                domain,
                display,
                identity_key: returned_ik,
                certificate: verified_cert,
                ipt_asset_id,
                ipt_txid,
                ipt_outpoint,
            };
            save_claimed_handle_record_with_ipt(&self.services, &summary, &issued, server_ipt.as_ref());
            if let Some(ref ipt_info) = server_ipt {
                brc100_native::record_claimed_handle_ipt_activity(
                    &self.services,
                    &summary,
                    &issued.handle,
                    ipt_info,
                    WALLET_ORIGIN,
                );
            }
            Ok(issued)
        })
    }

    fn store(&self) -> &dyn HandlePurchaseStore {
        &self.store
    }
}

fn map_claim_server_error(err: HandleMarketServerError) -> HandleIssueError {
    match err.code.as_str() {
        "challenge-expired" | "challenge-reused" => HandleIssueError::new(
            HandleIssueErrorCode::ChallengeRejected,
            format!("BRC-CLOUD refused the claim challenge ({}). Ask again to get a new one.", err.code),
            Some(err.code),
        ),
        "handle-taken" => HandleIssueError::new(
            HandleIssueErrorCode::Taken,
            "Another identity key already holds this handle.",
            Some(err.code),
        ),
        "wrong-identity" => HandleIssueError::new(
            HandleIssueErrorCode::WrongKey,
            "The claim was not signed by the key it names.",
            Some(err.code),
        ),
        "ipt-issuance-not-allowed" | "handle-banned" | "handle-reserved" | "claims-disabled" => {
            HandleIssueError::new(
                HandleIssueErrorCode::Refused,
                err.message,
                Some(err.code),
            )
        }
        _ => HandleIssueError::new(
            HandleIssueErrorCode::Failed,
            format!("The handle may or may not have been issued: {}. Resolve the handle before trying again.", err.message),
            Some(err.code),
        ),
    }
}

/// Reconcile any durable `Paying` handle purchases before allowing a retry or resume (`HC-S14-02`).
///
/// 1. If the directory already shows this `identity_key` holds the handle, clears the stale `Paying` entry.
/// 2. If local wallet activity already contains a matching outgoing payment transaction for this
///    handle purchase, promotes `Paying` -> `Paid { txid }` atomically so issuance resumes without paying twice.
/// 3. Any still-unresolved `Paying` entries remain stored and block duplicate purchases.
pub async fn reconcile_paying_handle_purchases(
    services: &Arc<AppServices>,
    provider: &WalletHandleMarketProvider,
) -> Vec<HandlePurchase> {
    let purchases = provider.store().load();
    let mut unresolved_paying = Vec::new();
    let svc_snap = Arc::clone(services);
    let snap = services
        .engine
        .runtime_handle()
        .spawn_blocking(move || svc_snap.read_snapshot())
        .await
        .unwrap_or_default();
    for purchase in purchases {
        if purchase.state != handcash_engine::handle_market::HandlePurchaseState::Paying {
            continue;
        }
        if let Ok(Some(holder)) = provider.holder_of(&purchase.handle).await {
            if holder.eq_ignore_ascii_case(&purchase.identity_key) {
                provider.store().remove(&purchase.order_id);
                continue;
            }
        }
        let handle_needle = format!("@{}", purchase.handle.to_ascii_lowercase());
        let expected_sats = -(purchase.price_sats as i64);
        let matched_txid = snap.activity.iter().find_map(|row| {
            let tid = row.txid.as_deref()?.trim().to_ascii_lowercase();
            let valid_tid = tid.len() == 64 && tid.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
            if !valid_tid {
                return None;
            }
            let title_low = row.title.to_ascii_lowercase();
            let memo_matches = title_low.contains("handcash handle") && title_low.contains(&handle_needle);
            let to_matches = row
                .counterparty
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case(&purchase.pay_to));
            let amount_matches = row.satoshis == expected_sats || row.satoshis.unsigned_abs() == purchase.price_sats;
            if memo_matches || (to_matches && amount_matches) {
                Some(tid)
            } else {
                None
            }
        });
        if let Some(txid) = matched_txid {
            let beef = if let Some(s) = services.current_session_summary() {
                services
                    .engine
                    .read_tx_beef(&s.account_id, s.generation, &txid)
                    .await
                    .ok()
                    .flatten()
                    .map(|bytes| handcash_primitives::encoding::encode_hex(&bytes))
            } else {
                None
            };
            let promoted = HandlePurchase {
                state: handcash_engine::handle_market::HandlePurchaseState::Paid,
                txid: Some(txid),
                beef,
                ..purchase
            };
            provider.store().save(promoted);
        } else {
            unresolved_paying.push(purchase);
        }
    }
    unresolved_paying
}

/// Buy a handle after reconciling any in-flight `Paying` purchases so retries never double-pay (`HC-S14-02`).
pub async fn buy_handle_checked(
    origin: &str,
    raw_handle: &str,
    raw_identity_key: &str,
    services: &Arc<AppServices>,
    provider: &WalletHandleMarketProvider,
) -> Result<HandlePurchaseResult, HandleMarketError> {
    let scope = handcash_engine::handle_market::parse_handle_issue_scope(raw_handle, raw_identity_key)?;
    let unresolved = reconcile_paying_handle_purchases(services, provider).await;
    if let Some(in_flight) = unresolved.into_iter().find(|p| {
        p.handle.eq_ignore_ascii_case(&scope.handle)
            && p.identity_key.eq_ignore_ascii_case(&scope.identity_key)
    }) {
        return Err(HandleMarketError::with_purchase(
            HandleMarketErrorCode::IssuePending,
            format!(
                "A previous payment for {} (order {}) is still being reconciled. Check Activity before trying again so you are not charged twice.",
                display_handle(&in_flight.handle),
                in_flight.order_id
            ),
            in_flight,
        ));
    }
    buy_handle(origin, raw_handle, raw_identity_key, provider).await
}

/// Buy a handle for the currently selected active account (taking a viewed account first if needed).
pub async fn buy_handle_for_active_account(
    services: Arc<AppServices>,
    raw_handle: &str,
) -> Result<HandlePurchaseResult, HandleMarketError> {
    if let Some(viewed_idx) = services.persisted_viewed_account_index() {
        services
            .take_viewed_account_for_spend(viewed_idx)
            .await
            .map_err(|e| HandleMarketError::new(HandleMarketErrorCode::WrongKey, e))?;
    }
    let profile = {
        let guard = services
            .session
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard
            .as_ref()
            .map(|s| s.summary.clone())
            .ok_or_else(|| {
                HandleMarketError::new(
                    HandleMarketErrorCode::WrongKey,
                    "Unlock your wallet before buying a handle.",
                )
            })?
    };
    let provider = WalletHandleMarketProvider::new(Arc::clone(&services), &profile);
    buy_handle_checked(WALLET_ORIGIN, raw_handle, &profile.identity_key, &services, &provider).await
}

/// Resume any paid, unissued handle purchases stored for the currently selected active account.
pub async fn resume_handle_purchases_for_active_account(
    services: Arc<AppServices>,
) -> Vec<HandlePurchaseOutcome> {
    if let Some(viewed_idx) = services.persisted_viewed_account_index() {
        if services.take_viewed_account_for_spend(viewed_idx).await.is_err() {
            return Vec::new();
        }
    }
    let profile = {
        let guard = services
            .session
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some(active) = guard.as_ref() else {
            return Vec::new();
        };
        active.summary.clone()
    };
    let provider = WalletHandleMarketProvider::new(Arc::clone(&services), &profile);
    let _ = reconcile_paying_handle_purchases(&services, &provider).await;
    resume_handle_purchases(WALLET_ORIGIN, &provider).await
}

// ---------------------------------------------------------------------------
// BRC-169 §4.3 Handle Forwarding Records (1:1 port of src/wallet/handleForwarding.ts)
// ---------------------------------------------------------------------------

pub const FORWARDING_PROTOCOL: (u8, &str) = (2, "metanet handles envelope");
pub const FORWARDING_KEY_ID: &str = "forward";

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForwardingRecord {
    pub from: String,
    pub to_identity_key: String,
    pub to_handle: String,
    pub created: String,
    pub signature: String,
}

fn is_valid_identity_key(s: &str) -> bool {
    s.len() == 66
        && (s.starts_with("02") || s.starts_with("03"))
        && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_valid_qualified_handle(s: &str) -> bool {
    let Some(rest) = s.strip_prefix('@') else {
        return false;
    };
    let Some((local, domain)) = rest.split_once('@') else {
        return false;
    };
    if local.len() < 2 || local.len() > 64 || domain.contains('@') {
        return false;
    }
    let lb = local.as_bytes();
    let is_alnum = |b: u8| matches!(b, b'a'..=b'z' | b'0'..=b'9');
    if !is_alnum(lb[0]) || !is_alnum(lb[lb.len() - 1]) {
        return false;
    }
    if !lb.iter().all(|&b| is_alnum(b) || b == b'.' || b == b'_' || b == b'-') {
        return false;
    }
    let Some((host_prefix, tld)) = domain.rsplit_once('.') else {
        return false;
    };
    if host_prefix.is_empty() || tld.len() < 2 || !tld.bytes().all(|b| b.is_ascii_lowercase()) {
        return false;
    }
    domain
        .bytes()
        .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'-'))
}

fn is_valid_iso_utc(s: &str) -> bool {
    let Some(base) = s.strip_suffix('Z') else {
        return false;
    };
    let (dt, frac) = match base.split_once('.') {
        Some((d, f)) => (d, Some(f)),
        None => (base, None),
    };
    if let Some(f) = frac {
        if f.is_empty() || f.len() > 3 || !f.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
    }
    let b = dt.as_bytes();
    if b.len() != 19 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' {
        return false;
    }
    let parse_u32 = |r: std::ops::Range<usize>| dt[r].parse::<u32>().ok();
    let (Some(_y), Some(mo), Some(d), Some(h), Some(mi), Some(se)) = (
        parse_u32(0..4),
        parse_u32(5..7),
        parse_u32(8..10),
        parse_u32(11..13),
        parse_u32(14..16),
        parse_u32(17..19),
    ) else {
        return false;
    };
    (1..=12).contains(&mo) && (1..=31).contains(&d) && h <= 23 && mi <= 59 && se <= 59
}

fn is_valid_der_hex(s: &str) -> bool {
    s.len() >= 14
        && s.len() <= 142
        && s.len() % 2 == 0
        && s.starts_with("30")
        && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Canonical UTF-8 signing preimage for a BRC-169 §4.3 forwarding record.
pub fn forwarding_preimage(from: &str, to_identity_key: &str, to_handle: &str, created: &str) -> String {
    format!("{from}\n{to_identity_key}\n{to_handle}\n{created}\n")
}

/// Parse and validate a BRC-169 §4.3 forwarding record from JSON.
pub fn parse_forwarding_record(raw: &Value) -> Option<ForwardingRecord> {
    let obj = raw.as_object()?;
    let text = |k: &str| obj.get(k).and_then(Value::as_str).map(|s| s.trim()).unwrap_or_default();
    let record = ForwardingRecord {
        from: text("from").to_ascii_lowercase(),
        to_identity_key: text("toIdentityKey").to_ascii_lowercase(),
        to_handle: text("toHandle").to_ascii_lowercase(),
        created: text("created").to_string(),
        signature: text("signature").to_ascii_lowercase(),
    };
    if !is_valid_qualified_handle(&record.from) || !is_valid_qualified_handle(&record.to_handle) {
        return None;
    }
    if record.from == record.to_handle || !is_valid_identity_key(&record.to_identity_key) {
        return None;
    }
    if !is_valid_iso_utc(&record.created) || !is_valid_der_hex(&record.signature) {
        return None;
    }
    Some(record)
}

fn format_unix_iso_utc(secs: u64) -> String {
    // Howard Hinnant civil-from-days algorithm (UTC, zero external deps).
    let days = (secs / 86_400) as i64;
    let sod = secs % 86_400;
    let hh = sod / 3600;
    let mm = (sod % 3600) / 60;
    let ss = sod % 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    format!("{year:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z")
}

/// Sign a BRC-169 §4.3 forwarding record with the departing handle subject's root key.
pub fn sign_forwarding_record(
    root_key_hex: &str,
    from: &str,
    to_identity_key: &str,
    to_handle: &str,
    created: Option<&str>,
) -> Result<ForwardingRecord, String> {
    use handcash_primitives::encoding::{encode_hex, sha256};
    use handcash_primitives::keys::{sign_ecdsa_der, Counterparty, KeyDeriver};
    let from_n = from.trim().to_ascii_lowercase();
    let to_ik_n = to_identity_key.trim().to_ascii_lowercase();
    let to_handle_n = to_handle.trim().to_ascii_lowercase();
    let created_n = match created {
        Some(c) => c.trim().to_string(),
        None => format_unix_iso_utc((now_ms().max(0) as u64) / 1000),
    };
    let root = SecretKeyBytes::from_hex(root_key_hex.trim()).map_err(|e| e.to_string())?;
    let signer = KeyDeriver::new(root)
        .derive_private_key(FORWARDING_PROTOCOL, FORWARDING_KEY_ID, Counterparty::Anyone)
        .map_err(|e| e.to_string())?;
    let preimage = forwarding_preimage(&from_n, &to_ik_n, &to_handle_n, &created_n);
    let digest = sha256(preimage.as_bytes());
    let sig_der = sign_ecdsa_der(&signer, &digest).map_err(|e| e.to_string())?;
    let val = json!({
        "from": from_n,
        "toIdentityKey": to_ik_n,
        "toHandle": to_handle_n,
        "created": created_n,
        "signature": encode_hex(&sig_der),
    });
    parse_forwarding_record(&val)
        .ok_or_else(|| "Forwarding target is not a fully-qualified handle and identity key".to_string())
}

/// Return the parsed record iff `previous_identity_key` (the departing subject) signed it.
pub fn verified_forwarding(raw: &Value, previous_identity_key: &str) -> Option<ForwardingRecord> {
    use handcash_primitives::encoding::{decode_hex, sha256};
    use handcash_primitives::keys::{anyone_private_key, verify_ecdsa_der, Counterparty, KeyDeriver};
    let record = parse_forwarding_record(raw)?;
    let subject = previous_identity_key.trim().to_ascii_lowercase();
    if !is_valid_identity_key(&subject) {
        return None;
    }
    let signer_pub = KeyDeriver::new(anyone_private_key())
        .derive_public_key(
            FORWARDING_PROTOCOL,
            FORWARDING_KEY_ID,
            Counterparty::PublicKeyHex(subject),
            false,
        )
        .ok()?;
    let sig_bytes = decode_hex(&record.signature).ok()?;
    let preimage = forwarding_preimage(
        &record.from,
        &record.to_identity_key,
        &record.to_handle,
        &record.created,
    );
    let digest = sha256(preimage.as_bytes());
    if verify_ecdsa_der(&signer_pub, &digest, &sig_bytes).ok()? {
        Some(record)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use handcash_engine::handle_market::HandlePurchaseState;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("hc-handle-market-{tag}-{nanos}"))
    }

    fn spawn_mock_brc_cloud(
        fulfil_not_found_once: bool,
    ) -> (String, Arc<AtomicUsize>, Arc<AtomicUsize>, std::thread::JoinHandle<()>) {
        let server = tiny_http::Server::http("127.0.0.1:0").expect("bind mock server");
        let addr = server.server_addr().to_ip().expect("ip addr");
        let base_url = format!("http://{addr}");
        let fulfil_calls = Arc::new(AtomicUsize::new(0));
        let claim_calls = Arc::new(AtomicUsize::new(0));
        let f_cnt = Arc::clone(&fulfil_calls);
        let c_cnt = Arc::clone(&claim_calls);

        let handle = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while std::time::Instant::now() < deadline {
                let Ok(Some(mut req)) = server.recv_timeout(Duration::from_millis(50)) else {
                    continue;
                };
                let url = req.url().to_string();
                let mut body = String::new();
                let _ = req.as_reader().read_to_string(&mut body);
                let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                let has_sig = req
                    .headers()
                    .iter()
                    .any(|h| h.field.equiv("X-HandCash-Request-Signature"));

                let (status, resp_body) = if url.starts_with("/.well-known/metanet-handles/resolve") {
                    (404, json!({ "error": "not-found" }).to_string())
                } else if url == "/v1/handle-market/quote" {
                    assert!(has_sig, "quote must carry HandCash-request-v1 signature");
                    let h = parsed["handle"].as_str().unwrap_or("alice");
                    let ik = parsed["identityKey"].as_str().unwrap_or("");
                    (
                        200,
                        json!({
                            "order": {
                                "id": "ord-live-1",
                                "handle": h,
                                "identityKey": ik,
                                "priceSats": 2500,
                                "payTo": "1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa",
                                "state": "quoted",
                                "expiresAt": now_ms() + 600_000,
                            }
                        })
                        .to_string(),
                    )
                } else if url.starts_with("/v1/handle-market/orders/") && url.ends_with("/fulfil") {
                    assert!(has_sig, "fulfil must carry HandCash-request-v1 signature");
                    let n = f_cnt.fetch_add(1, Ordering::SeqCst);
                    if fulfil_not_found_once && n == 0 {
                        (
                            409,
                            json!({ "error": { "code": "payment-not-found", "message": "tx not seen yet" } })
                                .to_string(),
                        )
                    } else {
                        let txid = parsed["txid"].as_str().unwrap_or("");
                        let order_id = url
                            .trim_start_matches("/v1/handle-market/orders/")
                            .trim_end_matches("/fulfil");
                        (
                            200,
                            json!({
                                "order": {
                                    "id": order_id,
                                    "handle": "alice",
                                    "identityKey": "02",
                                    "priceSats": 2500,
                                    "payTo": "1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa",
                                    "state": "paid",
                                    "expiresAt": now_ms() + 600_000,
                                    "paymentTxid": txid,
                                }
                            })
                            .to_string(),
                        )
                    }
                } else if url == "/v1/claim/challenge" {
                    (200, json!({ "challenge": "chal-123" }).to_string())
                } else if url == "/v1/claim" {
                    assert!(has_sig, "claim must carry HandCash-request-v1 signature");
                    c_cnt.fetch_add(1, Ordering::SeqCst);
                    let h = parsed["handle"].as_str().unwrap_or("alice");
                    let ik = parsed["identityKey"].as_str().unwrap_or("");
                    let certifier_sk = SecretKeyBytes::from_hex("2641016ccb8e5602f53467fd6a8d91e2c58d44b8f727bd843da3f5f71e79e4c8").unwrap();
                    let cert = sign_test_brc169_cert(&certifier_sk, h, brc100_native::HOME_HANDLE_DOMAIN, ik);
                    (   
                        200,
                        json!({
                            "handle": h,
                            "domain": brc100_native::HOME_HANDLE_DOMAIN,
                            "display": format!("@{h}@{}", brc100_native::HOME_HANDLE_DOMAIN),
                            "identityKey": ik,
                            "certificate": cert
                        })
                        .to_string(),
                    )
                } else {
                    (404, "{}".to_string())
                };

                let resp = tiny_http::Response::from_string(resp_body)
                    .with_status_code(status)
                    .with_header(
                        tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..])
                            .unwrap(),
                    );
                let _ = req.respond(resp);
            }
        });

        (base_url, fulfil_calls, claim_calls, handle)
    }

    #[test]
    fn durable_store_persists_per_account_and_isolates_accounts() {
        let dir = temp_dir("store");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (p0, _) = svc.create_vault("user0", "passphrase123", "main").unwrap();
        let (_, p1) = svc.create_vault_account().unwrap();

        let store0 = AppHandlePurchaseStore::for_profile(Arc::clone(&svc), &p0);
        let store1 = AppHandlePurchaseStore::for_profile(Arc::clone(&svc), &p1);

        let rec = HandlePurchase {
            order_id: "ord-1".into(),
            handle: "alice".into(),
            identity_key: p0.identity_key.to_ascii_lowercase(),
            price_sats: 1500,
            pay_to: "1PayTo".into(),
            state: HandlePurchaseState::Paid,
            txid: Some("a".repeat(64)),
            beef: None,
            refund_reason: None,
        };
        store0.save(rec.clone());
        assert_eq!(list_pending_handle_purchases(&svc, &p0), vec![rec]);
        assert!(list_pending_handle_purchases(&svc, &p1).is_empty());
        assert!(store1.load().is_empty());

        store0.remove("ord-1");
        assert!(list_pending_handle_purchases(&svc, &p0).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn end_to_end_quote_prompt_pay_retry_fulfil_and_claim_persists_handle() {
        let _perm_lock = brc100_native::lock_pending_permissions_for_test();
        let dir = temp_dir("e2e");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (profile, _) = svc.create_vault("alice_v", "passphrase123", "test").unwrap();
        let (base_url, fulfil_calls, claim_calls, _server) = spawn_mock_brc_cloud(true);

        // Auto-approve the wallet payment prompt when it appears.
        let approver = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            while std::time::Instant::now() < deadline {
                if let Some(brc100_native::PendingPermissionModal::Action(view)) =
                    brc100_native::current_pending_permission()
                {
                    assert_eq!(view.method, "walletPayment");
                    assert_eq!(view.title, "Buy a handle");
                    assert_eq!(view.amount_primary.as_deref(), Some("2500 sats"));
                    assert!(brc100_native::resolve_pending_permission(view.id, true));
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("wallet payment prompt never appeared");
        });

        let pay_calls = Arc::new(AtomicUsize::new(0));
        let pay_cnt = Arc::clone(&pay_calls);
        let certifier_pub = SecretKeyBytes::from_hex("2641016ccb8e5602f53467fd6a8d91e2c58d44b8f727bd843da3f5f71e79e4c8")
            .unwrap()
            .public_key_hex()
            .unwrap();
        let provider = WalletHandleMarketProvider::new(Arc::clone(&svc), &profile)
            .with_base_url(base_url)
            .with_pinned_certifier(certifier_pub)
            .with_enabled(true)
            .with_sleep_cap_ms(10)
            .with_pay_override(move |_to, sats, _desc| {
                assert_eq!(sats, 2500);
                pay_cnt.fetch_add(1, Ordering::SeqCst);
                Ok("b".repeat(64))
            });

        let rt = tokio::runtime::Runtime::new().unwrap();
        let res = rt
            .block_on(buy_handle(
                WALLET_ORIGIN,
                "$Alice",
                &profile.identity_key,
                &provider,
            ))
            .unwrap();
        approver.join().unwrap();

        assert_eq!(res.order_id, "ord-live-1");
        assert_eq!(res.handle, "alice");
        assert_eq!(res.price_sats, 2500);
        assert_eq!(res.txid, "b".repeat(64));
        assert_eq!(pay_calls.load(Ordering::SeqCst), 1);
        assert_eq!(fulfil_calls.load(Ordering::SeqCst), 2, "409 payment-not-found must retry");
        assert_eq!(claim_calls.load(Ordering::SeqCst), 1);
        assert!(list_pending_handle_purchases(&svc, &profile).is_empty());
        assert_eq!(
            svc.claimed_handle_for(&profile.chain, profile.account_index, &profile.identity_key)
                .as_deref(),
            Some("$alice")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn payment_prompt_denial_pays_nothing() {
        let _perm_lock = brc100_native::lock_pending_permissions_for_test();
        let dir = temp_dir("deny");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (profile, _) = svc.create_vault("deny_v", "passphrase123", "test").unwrap();
        let (base_url, _, _, _server) = spawn_mock_brc_cloud(false);

        let denier = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            while std::time::Instant::now() < deadline {
                if let Some(brc100_native::PendingPermissionModal::Action(view)) =
                    brc100_native::current_pending_permission()
                {
                    assert!(brc100_native::resolve_pending_permission(view.id, false));
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("wallet payment prompt never appeared");
        });

        let pay_calls = Arc::new(AtomicUsize::new(0));
        let pay_cnt = Arc::clone(&pay_calls);
        let provider = WalletHandleMarketProvider::new(Arc::clone(&svc), &profile)
            .with_base_url(base_url)
            .with_enabled(true)
            .with_pay_override(move |_, _, _| {
                pay_cnt.fetch_add(1, Ordering::SeqCst);
                Ok("c".repeat(64))
            });

        let rt = tokio::runtime::Runtime::new().unwrap();
        let err = rt
            .block_on(buy_handle(
                WALLET_ORIGIN,
                "alice",
                &profile.identity_key,
                &provider,
            ))
            .unwrap_err();
        denier.join().unwrap();

        assert_eq!(err.code, HandleMarketErrorCode::Refused);
        assert_eq!(pay_calls.load(Ordering::SeqCst), 0);
        assert!(list_pending_handle_purchases(&svc, &profile).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn durable_pending_purchase_recovers_after_restart_without_repaying() {
        let dir = temp_dir("recover");
        let profile = {
            let svc = AppServices::open_in(dir.clone(), false).unwrap();
            let (profile, _) = svc.create_vault("rec_v", "passphrase123", "test").unwrap();
            let store = AppHandlePurchaseStore::for_profile(Arc::clone(&svc), &profile);
            store.save(HandlePurchase {
                order_id: "ord-crash-7".into(),
                handle: "alice".into(),
                identity_key: profile.identity_key.to_ascii_lowercase(),
                price_sats: 2500,
                pay_to: "1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa".into(),
                state: HandlePurchaseState::Paid,
                txid: Some("d".repeat(64)),
                beef: Some("0100beef".into()),
                refund_reason: None,
            });
            profile
        };

        // Reopen fresh AppServices from disk and unlock.
        let svc2 = AppServices::open_in(dir.clone(), false).unwrap();
        svc2.unlock_with_password("passphrase123").unwrap();
        assert_eq!(list_pending_handle_purchases(&svc2, &profile).len(), 1);

        let (base_url, fulfil_calls, claim_calls, _server) = spawn_mock_brc_cloud(false);
        let pay_calls = Arc::new(AtomicUsize::new(0));
        let pay_cnt = Arc::clone(&pay_calls);
        let certifier_pub = SecretKeyBytes::from_hex("2641016ccb8e5602f53467fd6a8d91e2c58d44b8f727bd843da3f5f71e79e4c8")
            .unwrap()
            .public_key_hex()
            .unwrap();
        let provider = WalletHandleMarketProvider::new(Arc::clone(&svc2), &profile)
            .with_base_url(base_url)
            .with_pinned_certifier(certifier_pub)
            .with_enabled(true)
            .with_sleep_cap_ms(10)
            .with_pay_override(move |_, _, _| {
                pay_cnt.fetch_add(1, Ordering::SeqCst);
                Ok("e".repeat(64))
            });

        let rt = tokio::runtime::Runtime::new().unwrap();
        let outcomes = rt.block_on(resume_handle_purchases(WALLET_ORIGIN, &provider));
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].order_id, "ord-crash-7");
        assert!(outcomes[0].result.is_ok());
        assert_eq!(pay_calls.load(Ordering::SeqCst), 0, "recovery must never pay again");
        assert_eq!(fulfil_calls.load(Ordering::SeqCst), 1);
        assert_eq!(claim_calls.load(Ordering::SeqCst), 1);
        assert!(list_pending_handle_purchases(&svc2, &profile).is_empty());
        assert_eq!(
            svc2.claimed_handle_for(&profile.chain, profile.account_index, &profile.identity_key)
                .as_deref(),
            Some("$alice")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn identity_panel_omits_buy_handle_and_renders_pending_recovery_ui() {
        use crate::machines::ToastNotice;
        use dioxus::prelude::*;

        let dir = temp_dir("ui");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (profile, _) = svc.create_vault("ui_v", "passphrase123", "main").unwrap();
        let store = AppHandlePurchaseStore::for_profile(Arc::clone(&svc), &profile);
        store.save(HandlePurchase {
            order_id: "ord-paid-1".into(),
            handle: "nova".into(),
            identity_key: profile.identity_key.to_ascii_lowercase(),
            price_sats: 1500,
            pay_to: "1PayTo".into(),
            state: HandlePurchaseState::Paid,
            txid: Some("f".repeat(64)),
            beef: None,
            refund_reason: None,
        });
        store.save(HandlePurchase {
            order_id: "ord-refund-2".into(),
            handle: "taken".into(),
            identity_key: profile.identity_key.to_ascii_lowercase(),
            price_sats: 2000,
            pay_to: "1PayTo".into(),
            state: HandlePurchaseState::RefundOwed,
            txid: Some("e".repeat(64)),
            beef: None,
            refund_reason: Some("handle-taken".into()),
        });

        #[component]
        fn Host(profile: SessionSummary) -> Element {
            let toast = use_signal(|| Option::<ToastNotice>::None);
            rsx! {
                crate::ui::panels::IdentityPanel { profile, toast }
            }
        }

        let mut dom = VirtualDom::new_with_props(Host, HostProps { profile });
        dom.provide_root_context(Arc::clone(&svc));
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);

        assert!(!html.contains("data-aeon-part=\"buy-handle\""));
        assert!(!html.contains("Buy a handle"));
        assert!(!html.contains("Buy handle"));
        assert!(html.contains("data-aeon-part=\"pending-handle-purchases\""));
        assert!(html.contains("$nova"));
        assert!(html.contains("Resume issuance"));
        assert!(html.contains("Refund owed for order ord-refund-2 (handle-taken)"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn brc169_forwarding_verifies_appendix_a8_vector_and_roundtrips() {
        // Official BRC-169 Appendix A.8 vector.
        let vector = json!({
            "from": "@deggen@lkup.net",
            "toIdentityKey": "033cef496cd596a9dab13b36335cf51383322056f118c91e71d80be69b87e5db66",
            "toHandle": "@deggen@nexus.example",
            "created": "2027-01-15T00:00:00Z",
            "signature": "3045022100ca5e7b3d97bd589c6b248f789ecef175f8d673631a5a6f653be0c9693ee1b9050220528235f3a2d27334afedcd25f745b1d445cbb746a07919addbf4dd4137f4b048",
        });
        let subject = "0359c5f3bfe249f6c0ca99d0e9cc1517da51a511f3d04f18e47a5d7ae55f04008c";

        let verified = verified_forwarding(&vector, subject).expect("A.8 vector must verify");
        assert_eq!(verified.from, "@deggen@lkup.net");
        assert_eq!(verified.to_handle, "@deggen@nexus.example");
        assert!(verified_forwarding(&vector, &verified.to_identity_key).is_none());

        let mut tampered = vector.clone();
        tampered["toHandle"] = json!("@deggen@evil.example");
        assert!(verified_forwarding(&tampered, subject).is_none());

        // Sign and verify a fresh record.
        let root = SecretKeyBytes::from_hex(&"11".repeat(32)).unwrap();
        let next_ik = SecretKeyBytes::from_hex(&"22".repeat(32))
            .unwrap()
            .public_key_hex()
            .unwrap();
        let signed = sign_forwarding_record(
            &root.to_hex(),
            "@Alice@brc-cloud.handcash.io",
            &next_ik,
            "@alice2@brc-cloud.handcash.io",
            None,
        )
        .unwrap();
        assert_eq!(signed.from, "@alice@brc-cloud.handcash.io");
        let signed_val = serde_json::to_value(&signed).unwrap();
        assert_eq!(
            verified_forwarding(&signed_val, &root.public_key_hex().unwrap()),
            Some(signed)
        );
        assert!(verified_forwarding(&signed_val, &next_ik).is_none());

        // Reject malformed records.
        assert!(parse_forwarding_record(&Value::Null).is_none());
        assert!(sign_forwarding_record(&root.to_hex(), "@a1@x.example", &next_ik, "not a handle", None).is_err());
    }

    fn sign_test_brc169_cert(
        certifier_sk: &SecretKeyBytes,
        handle: &str,
        domain: &str,
        subject_ik: &str,
    ) -> Value {
        use base64::Engine as _;
        use handcash_primitives::encoding::{decode_hex, encode_hex, sha256};
        use handcash_primitives::keys::{sign_ecdsa_der, Counterparty, KeyDeriver};
        let cert_type = brc100_native::BRC169_HANDLE_CERT_TYPE;
        let serial_bytes = sha256(format!("serial:{handle}:{domain}:{subject_ik}").as_bytes());
        let serial = base64::engine::general_purpose::STANDARD.encode(serial_bytes);
        let certifier_pub = certifier_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let rev = format!("{}.0", "00".repeat(32));
        let fields_domain = base64::engine::general_purpose::STANDARD.encode(domain.as_bytes());
        let fields_handle = base64::engine::general_purpose::STANDARD.encode(handle.as_bytes());

        let mut pre = Vec::new();
        pre.extend_from_slice(&base64::engine::general_purpose::STANDARD.decode(cert_type).unwrap());
        pre.extend_from_slice(&serial_bytes);
        pre.extend_from_slice(&decode_hex(subject_ik).unwrap());
        pre.extend_from_slice(&decode_hex(&certifier_pub).unwrap());
        pre.extend_from_slice(&[0u8; 32]);
        pre.push(0u8); // vout = 0
        pre.push(2u8); // 2 fields sorted: domain, handle
        for (k, v) in [("domain", fields_domain.as_str()), ("handle", fields_handle.as_str())] {
            pre.push(k.len() as u8);
            pre.extend_from_slice(k.as_bytes());
            pre.push(v.len() as u8);
            pre.extend_from_slice(v.as_bytes());
        }
        let key_id = format!("{cert_type} {serial}");
        let derived = KeyDeriver::new(certifier_sk.clone())
            .derive_private_key((2, "certificate signature"), &key_id, Counterparty::Anyone)
            .unwrap();
        let sig = sign_ecdsa_der(&derived, &sha256(&pre)).unwrap();
        json!({
            "type": cert_type,
            "serialNumber": serial,
            "subject": subject_ik.to_ascii_lowercase(),
            "certifier": certifier_pub,
            "revocationOutpoint": rev,
            "fields": { "domain": fields_domain, "handle": fields_handle },
            "signature": encode_hex(&sig),
        })
    }

    #[test]
    fn forged_handle_certificate_is_rejected_and_never_stored() {
        let dir = temp_dir("forged-cert");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (profile, _) = svc.create_vault("forged_v", "passphrase123", "test").unwrap();
        let (base_url, _, _, _server) = spawn_mock_brc_cloud(false);

        // Provider pins a DIFFERENT certifier key than the mock server uses -> MUST reject!
        let other_certifier = SecretKeyBytes::random().public_key_hex().unwrap();
        let provider = WalletHandleMarketProvider::new(Arc::clone(&svc), &profile)
            .with_base_url(base_url)
            .with_pinned_certifier(other_certifier)
            .with_enabled(true);
        let scope = HandleIssueScope {
            handle: "alice".into(),
            identity_key: profile.identity_key.to_ascii_lowercase(),
        };
        let rt = tokio::runtime::Runtime::new().unwrap();
        let err = rt.block_on(provider.issue(WALLET_ORIGIN, &scope)).unwrap_err();
        assert_eq!(err.code, HandleIssueErrorCode::Failed);
        assert!(err.message.contains("certificate verification"), "msg={}", err.message);
        assert!(svc.claimed_handle_for(&profile.chain, profile.account_index, &profile.identity_key).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unresolved_paying_handle_purchase_blocks_duplicate_retry() {
        let dir = temp_dir("paying-block");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (profile, _) = svc.create_vault("pay_v", "passphrase123", "test").unwrap();
        let store = AppHandlePurchaseStore::for_profile(Arc::clone(&svc), &profile);
        store.save(HandlePurchase {
            order_id: "ord-inflight-9".into(),
            handle: "alice".into(),
            identity_key: profile.identity_key.to_ascii_lowercase(),
            price_sats: 2500,
            pay_to: "1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa".into(),
            state: HandlePurchaseState::Paying,
            txid: None,
            beef: None,
            refund_reason: None,
        });
        let (base_url, _, _, _server) = spawn_mock_brc_cloud(false);
        let pay_calls = Arc::new(AtomicUsize::new(0));
        let pay_cnt = Arc::clone(&pay_calls);
        let provider = WalletHandleMarketProvider::new(Arc::clone(&svc), &profile)
            .with_base_url(base_url)
            .with_enabled(true)
            .with_pay_override(move |_, _, _| {
                pay_cnt.fetch_add(1, Ordering::SeqCst);
                Ok("a".repeat(64))
            });
        let rt = tokio::runtime::Runtime::new().unwrap();
        let err = rt
            .block_on(buy_handle_checked(WALLET_ORIGIN, "$alice", &profile.identity_key, &svc, &provider))
            .unwrap_err();
        assert_eq!(err.code, HandleMarketErrorCode::IssuePending);
        assert_eq!(pay_calls.load(Ordering::SeqCst), 0, "must not double-pay while Paying purchase is unreconciled");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn paid_purchase_forwards_atomic_beef_and_free_order_skips_payment() {
        let _perm_lock = brc100_native::lock_pending_permissions_for_test();
        let dir = temp_dir("beef-and-free");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (profile, _) = svc.create_vault("bf_v", "passphrase123", "test").unwrap();

        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", server.server_addr());
        let seen_beef = Arc::new(std::sync::Mutex::new(Option::<String>::None));
        let seen_beef_srv = Arc::clone(&seen_beef);
        let certifier_sk = SecretKeyBytes::from_hex("2641016ccb8e5602f53467fd6a8d91e2c58d44b8f727bd843da3f5f71e79e4c8").unwrap();
        let certifier_pub = certifier_sk.public_key_hex().unwrap();
        let certifier_sk_srv = certifier_sk.clone();

        let _srv = std::thread::spawn(move || {
            for mut req in server.incoming_requests() {
                let url = req.url().to_string();
                let mut body = String::new();
                let _ = req.as_reader().read_to_string(&mut body);
                let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                let (status, resp_body) = if url.starts_with("/.well-known/metanet-handles/resolve") {
                    (404, json!({ "error": "not-found" }).to_string())
                } else if url == "/v1/handle-market/quote" {
                    let h = parsed["handle"].as_str().unwrap_or("");
                    let ik = parsed["identityKey"].as_str().unwrap_or("");
                    if h.starts_with("longfree") {
                        (200, json!({
                            "order": {
                                "id": "ord-free-1",
                                "handle": h,
                                "identityKey": ik,
                                "priceSats": 0,
                                "payTo": null,
                                "state": "paid",
                                "freeReason": "daily-free-10plus",
                                "expiresAt": now_ms() + 600_000,
                            }
                        }).to_string())
                    } else {
                        (200, json!({
                            "order": {
                                "id": "ord-paid-beef",
                                "handle": h,
                                "identityKey": ik,
                                "priceSats": 1500,
                                "payTo": "1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa",
                                "state": "quoted",
                                "expiresAt": now_ms() + 600_000,
                            }
                        }).to_string())
                    }
                } else if url.starts_with("/v1/handle-market/orders/") && url.ends_with("/fulfil") {
                    let order_id = url
                        .trim_start_matches("/v1/handle-market/orders/")
                        .trim_end_matches("/fulfil");
                    if order_id == "ord-free-1" {
                        (200, json!({
                            "order": {
                                "id": order_id,
                                "handle": "longfree01",
                                "identityKey": "02",
                                "priceSats": 0,
                                "payTo": null,
                                "state": "paid",
                                "expiresAt": now_ms() + 600_000,
                            }
                        }).to_string())
                    } else {
                        let beef = parsed["beef"].as_str().map(ToString::to_string);
                        *seen_beef_srv.lock().unwrap() = beef.clone();
                        if beef.is_none() {
                            (400, json!({ "error": { "code": "payment-beef-required" } }).to_string())
                        } else {
                            (200, json!({
                                "order": {
                                    "id": order_id,
                                    "handle": "alice",
                                    "identityKey": "02",
                                    "priceSats": 1500,
                                    "payTo": "1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa",
                                    "state": "paid",
                                    "paymentTxid": parsed["txid"],
                                    "expiresAt": now_ms() + 600_000,
                                }
                            }).to_string())
                        }
                    }
                } else if url == "/v1/claim/challenge" {
                    (200, json!({ "challenge": "a".repeat(64) }).to_string())
                } else if url == "/v1/claim" {
                    let h = parsed["handle"].as_str().unwrap_or("alice");
                    let ik = parsed["identityKey"].as_str().unwrap_or("");
                    let cert = sign_test_brc169_cert(&certifier_sk_srv, h, brc100_native::HOME_HANDLE_DOMAIN, ik);
                    (200, json!({
                        "handle": h,
                        "domain": brc100_native::HOME_HANDLE_DOMAIN,
                        "display": format!("@{h}@{}", brc100_native::HOME_HANDLE_DOMAIN),
                        "identityKey": ik,
                        "certificate": cert,
                    }).to_string())
                } else {
                    (404, "{}".to_string())
                };
                let resp = tiny_http::Response::from_string(resp_body)
                    .with_status_code(status)
                    .with_header(tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap());
                let _ = req.respond(resp);
            }
        });

        // 1. Paid purchase forwards Atomic BEEF on /fulfil
        let approver1 = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            while std::time::Instant::now() < deadline {
                if let Some(brc100_native::PendingPermissionModal::Action(view)) =
                    brc100_native::current_pending_permission()
                {
                    assert!(brc100_native::resolve_pending_permission(view.id, true));
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("paid handle prompt never appeared");
        });
        let provider = WalletHandleMarketProvider::new(Arc::clone(&svc), &profile)
            .with_base_url(base_url.clone())
            .with_pinned_certifier(certifier_pub.clone())
            .with_enabled(true)
            .with_sleep_cap_ms(5)
            .with_pay_beef_override(|_, _, _| Ok(("a".repeat(64), Some("0100beef01".to_string()))));
        let rt = tokio::runtime::Runtime::new().unwrap();
        let paid_res = rt
            .block_on(buy_handle(WALLET_ORIGIN, "alice", &profile.identity_key, &provider))
            .unwrap();
        approver1.join().unwrap();
        assert_eq!(paid_res.handle, "alice");
        assert_eq!(seen_beef.lock().unwrap().as_deref(), Some("0100beef01"));

        // 2. Free order (payTo: null, priceSats: 0, state: paid) issues without calling pay
        let approver2 = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            while std::time::Instant::now() < deadline {
                if let Some(brc100_native::PendingPermissionModal::Action(view)) =
                    brc100_native::current_pending_permission()
                {
                    assert_eq!(view.title, "Claim free handle");
                    assert!(brc100_native::resolve_pending_permission(view.id, true));
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("free handle prompt never appeared");
        });
        let free_pay_calls = Arc::new(AtomicUsize::new(0));
        let free_pay_cnt = Arc::clone(&free_pay_calls);
        let free_provider = WalletHandleMarketProvider::new(Arc::clone(&svc), &profile)
            .with_base_url(base_url)
            .with_pinned_certifier(certifier_pub)
            .with_enabled(true)
            .with_sleep_cap_ms(5)
            .with_pay_override(move |_, _, _| {
                free_pay_cnt.fetch_add(1, Ordering::SeqCst);
                Ok("f".repeat(64))
            });
        let free_res = rt
            .block_on(buy_handle(WALLET_ORIGIN, "longfree01", &profile.identity_key, &free_provider))
            .unwrap();
        approver2.join().unwrap();
        assert_eq!(free_res.handle, "longfree01");
        assert_eq!(free_res.price_sats, 0);
        assert_eq!(free_pay_calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            svc.claimed_handle_for(&profile.chain, profile.account_index, &profile.identity_key)
                .as_deref(),
            Some("$longfree01")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn buy_handle_shows_3d_card_preview_and_mints_embedded_glb_and_image_ipt_on_claim() {
        let _perm_lock = brc100_native::lock_pending_permissions_for_test();
        let (dir, svc, profile, _deriver) = crate::bnt_native::tests::seed_test_funding_wallet("handle-card-ipt-e2e");
        let expected_glb = crate::handle_card_3d::build_minimal_card_glb();
        let expected_svg = b"<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 856 540'><text>$alice</text></svg>".to_vec();
        let glb_srv = expected_glb.clone();
        let svg_srv = expected_svg.clone();

        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", server.server_addr());
        let certifier_sk = SecretKeyBytes::from_hex("2641016ccb8e5602f53467fd6a8d91e2c58d44b8f727bd843da3f5f71e79e4c8").unwrap();
        let certifier_pub = certifier_sk.public_key_hex().unwrap();
        let certifier_sk_srv = certifier_sk.clone();
        let glb_fetches = Arc::new(AtomicUsize::new(0));
        let svg_fetches = Arc::new(AtomicUsize::new(0));
        let glb_cnt = Arc::clone(&glb_fetches);
        let svg_cnt = Arc::clone(&svg_fetches);

        let _srv = std::thread::spawn(move || {
            for mut req in server.incoming_requests() {
                let url = req.url().to_string();
                let mut body = String::new();
                let _ = req.as_reader().read_to_string(&mut body);
                let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                if url.starts_with("/v1/handle-market/card.glb") {
                    glb_cnt.fetch_add(1, Ordering::SeqCst);
                    let resp = tiny_http::Response::from_data(glb_srv.clone())
                        .with_status_code(200)
                        .with_header(
                            tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"model/gltf-binary"[..]).unwrap(),
                        );
                    let _ = req.respond(resp);
                    continue;
                }
                if url.starts_with("/v1/handle-market/card.svg") {
                    svg_cnt.fetch_add(1, Ordering::SeqCst);
                    let resp = tiny_http::Response::from_data(svg_srv.clone())
                        .with_status_code(200)
                        .with_header(
                            tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"image/svg+xml; charset=utf-8"[..]).unwrap(),
                        );
                    let _ = req.respond(resp);
                    continue;
                }
                let (status, resp_body) = if url.starts_with("/.well-known/metanet-handles/resolve") {
                    (404, json!({ "error": "not-found" }).to_string())
                } else if url == "/v1/handle-market/quote" {
                    let h = parsed["handle"].as_str().unwrap_or("");
                    let ik = parsed["identityKey"].as_str().unwrap_or("");
                    (200, json!({
                        "order": {
                            "id": "ord-card-1",
                            "handle": h,
                            "identityKey": ik,
                            "priceSats": 2500,
                            "payTo": "1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa",
                            "state": "quoted",
                            "expiresAt": now_ms() + 600_000,
                        }
                    }).to_string())
                } else if url.starts_with("/v1/handle-market/orders/") && url.ends_with("/fulfil") {
                    (200, json!({
                        "order": {
                            "id": "ord-card-1",
                            "handle": "alice",
                            "identityKey": "02",
                            "priceSats": 2500,
                            "payTo": "1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa",
                            "state": "paid",
                            "paymentTxid": "b".repeat(64),
                            "expiresAt": now_ms() + 600_000,
                        }
                    }).to_string())
                } else if url == "/v1/claim/challenge" {
                    (200, json!({ "challenge": "c".repeat(64) }).to_string())
                } else if url == "/v1/claim" {
                    let h = parsed["handle"].as_str().unwrap_or("alice");
                    let ik = parsed["identityKey"].as_str().unwrap_or("");
                    let cert = sign_test_brc169_cert(&certifier_sk_srv, h, brc100_native::HOME_HANDLE_DOMAIN, ik);
                    (200, json!({
                        "handle": h,
                        "domain": brc100_native::HOME_HANDLE_DOMAIN,
                        "identityKey": ik,
                        "display": format!("@{h}@{}", brc100_native::HOME_HANDLE_DOMAIN),
                        "certificate": cert,
                    }).to_string())
                } else {
                    (404, json!({ "error": "unknown" }).to_string())
                };
                let resp = tiny_http::Response::from_string(resp_body)
                    .with_status_code(status)
                    .with_header(
                        tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap(),
                    );
                let _ = req.respond(resp);
            }
        });

        let approver = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while std::time::Instant::now() < deadline {
                if let Some(brc100_native::PendingPermissionModal::Action(view)) =
                    brc100_native::current_pending_permission()
                {
                    assert_eq!(view.title, "Buy a handle");
                    assert_eq!(view.preview_kind.as_deref(), Some("handle-card-3d"));
                    assert_eq!(view.item_name.as_deref(), Some("$alice 3D Handle IPT"));
                    let img = view.item_image_url.as_deref().expect("confirmation prompt must show 3D card preview");
                    assert!(img.starts_with("data:image/png;base64,"));
                    assert!(brc100_native::resolve_pending_permission(view.id, true));
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("handle card preview confirmation prompt never appeared");
        });

        let provider = WalletHandleMarketProvider::new(Arc::clone(&svc), &profile)
            .with_base_url(base_url)
            .with_pinned_certifier(certifier_pub)
            .with_enabled(true)
            .with_require_card_ipt(true)
            .with_sleep_cap_ms(5)
            .with_pay_beef_override(|_, _, _| Ok(("b".repeat(64), Some("0100beef".to_string()))));

        let rt = tokio::runtime::Runtime::new().unwrap();
        let res = rt
            .block_on(buy_handle(WALLET_ORIGIN, "$Alice", &profile.identity_key, &provider))
            .expect("buy_handle with embedded 3D card IPT");
        approver.join().unwrap();

        let issued = res.issued.expect("issued handle result");
        let asset_id = issued.ipt_asset_id.as_deref().expect("minted handle IPT assetId");
        let ipt_txid = issued.ipt_txid.as_deref().expect("minted handle IPT txid");
        assert_eq!(issued.ipt_outpoint.as_deref(), Some(format!("{ipt_txid}_0").as_str()));
        assert!(glb_fetches.load(Ordering::SeqCst) >= 2, "GLB fetched for both 3D preview and IPT mint");
        assert_eq!(svg_fetches.load(Ordering::SeqCst), 1, "SVG card image fetched at claim time");

        // Read back embedded GLB and card image directly from the minted on-chain token.
        let token = crate::bnt_native::read_handle_card_token(&svc, &profile, asset_id)
            .expect("read minted handle card IPT token back from wallet");
        assert_eq!(token.handle, "alice");
        assert_eq!(token.model_media_type, crate::bnt_native::HANDLE_CARD_MODEL_TYPE);
        assert_eq!(token.glb, expected_glb);
        assert_eq!(token.image_media_type, "image/svg+xml");
        assert_eq!(token.image_bytes, expected_svg);

        // Confirm the raw on-chain deploy tx output 0 also decodes identically.
        let (_, beef_bytes) = svc
            .engine
            .get_tx_source_bytes(&profile.account_id, profile.generation, ipt_txid)
            .unwrap()
            .expect("deploy tx beef");
        let beef = handcash_bitcoin::beef::Beef::from_bytes(&beef_bytes).unwrap();
        let deploy_tx = beef
            .txs
            .values()
            .find_map(|e| e.tx.as_ref().filter(|t| t.txid_hex().ok().as_deref() == Some(ipt_txid)))
            .expect("deploy tx in beef");
        let from_tx = crate::bnt_native::read_handle_card_from_deploy_script(&deploy_tx.outputs[0].locking_script)
            .expect("decode hybrid GLB ref + image from deploy tx output 0");
        assert!(from_tx.glb.is_empty(), "hybrid on-chain script omits inline GLB bytes");
        assert_eq!(from_tx.name, token.name);
        assert_eq!(from_tx.handle, token.handle);
        assert_eq!(from_tx.model_media_type, token.model_media_type);
        assert_eq!(from_tx.model_sha256, token.model_sha256);
        assert_eq!(from_tx.model_byte_len, token.model_byte_len);
        assert_eq!(from_tx.image_media_type, token.image_media_type);
        assert_eq!(from_tx.image_bytes, token.image_bytes);

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn sign_test_brc169_wallet_cert(
        certifier_sk: &SecretKeyBytes,
        handle: &str,
        domain: &str,
        subject_ik: &str,
    ) -> Value {
        use base64::Engine as _;
        use handcash_primitives::encoding::{decode_hex, encode_hex, sha256};
        use handcash_primitives::keys::{sign_ecdsa_der, Counterparty, KeyDeriver};
        let cert_type = brc100_native::BRC169_HANDLE_CERT_TYPE;
        let serial_bytes = sha256(format!("wallet-serial:{handle}:{domain}:{subject_ik}").as_bytes());
        let serial = base64::engine::general_purpose::STANDARD.encode(serial_bytes);
        let certifier_pub = certifier_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let rev = format!("{}.0", "00".repeat(32));
        let kd = KeyDeriver::new(certifier_sk.clone());
        let subject_cp = Counterparty::PublicKeyHex(subject_ik.to_ascii_lowercase());
        let mut fields_map = serde_json::Map::new();
        let mut keyring_map = serde_json::Map::new();
        let mut pre = Vec::new();
        pre.extend_from_slice(&base64::engine::general_purpose::STANDARD.decode(cert_type).unwrap());
        pre.extend_from_slice(&serial_bytes);
        pre.extend_from_slice(&decode_hex(subject_ik).unwrap());
        pre.extend_from_slice(&decode_hex(&certifier_pub).unwrap());
        pre.extend_from_slice(&[0u8; 32]);
        pre.push(0u8);
        pre.push(2u8);
        for (k, plain) in [("domain", domain), ("handle", handle)] {
            let sym_key = sha256(format!("sym:{k}:{plain}").as_bytes());
            let key_id = format!("{serial} {k}");
            let enc_key = kd
                .encrypt((2, "certificate field encryption"), &key_id, subject_cp.clone(), &sym_key)
                .unwrap();
            let enc_val_b64 = base64::engine::general_purpose::STANDARD.encode(plain.as_bytes());
            let enc_key_b64 = base64::engine::general_purpose::STANDARD.encode(enc_key);
            pre.push(k.len() as u8);
            pre.extend_from_slice(k.as_bytes());
            pre.push(enc_val_b64.len() as u8);
            pre.extend_from_slice(enc_val_b64.as_bytes());
            fields_map.insert(k.to_string(), Value::String(enc_val_b64));
            keyring_map.insert(k.to_string(), Value::String(enc_key_b64));
        }
        let sig_key_id = format!("{cert_type} {serial}");
        let derived = kd
            .derive_private_key((2, "certificate signature"), &sig_key_id, Counterparty::Anyone)
            .unwrap();
        let sig = sign_ecdsa_der(&derived, &sha256(&pre)).unwrap();
        json!({
            "type": cert_type,
            "serialNumber": serial,
            "subject": subject_ik.to_ascii_lowercase(),
            "certifier": certifier_pub,
            "revocationOutpoint": rev,
            "fields": Value::Object(fields_map),
            "keyringForSubject": Value::Object(keyring_map),
            "signature": encode_hex(&sig),
        })
    }

    fn sign_test_server_delegation_cert(
        root_sk: &SecretKeyBytes,
        server_pub: &str,
    ) -> Value {
        use base64::Engine as _;
        use handcash_primitives::encoding::{decode_hex, encode_hex, sha256};
        use handcash_primitives::keys::{Counterparty, KeyDeriver};
        let cert_type = handcash_bitcoin::issuer::dev_server_cert_type();
        let type_bytes = base64::engine::general_purpose::STANDARD.decode(&cert_type).unwrap();
        let serial_bytes = sha256(format!("server-serial:{server_pub}").as_bytes());
        let serial_b64 = base64::engine::general_purpose::STANDARD.encode(serial_bytes);
        let root_pub = root_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let kd = KeyDeriver::new(root_sk.clone());
        let mut fields_map = serde_json::Map::new();
        let mut keyring_map = serde_json::Map::new();
        let mut pre = Vec::new();
        pre.extend_from_slice(&type_bytes);
        pre.extend_from_slice(&serial_bytes);
        pre.extend_from_slice(&decode_hex(server_pub).unwrap());
        pre.extend_from_slice(&decode_hex(&root_pub).unwrap());
        pre.extend_from_slice(&[0u8; 32]);
        pre.push(0u8);
        pre.push(1u8);
        let fname = "role";
        let sym_key = sha256(b"role-sym-key");
        let enc_field = handcash_primitives::keys::encrypt_brc2(&sym_key, b"server-wallet").unwrap();
        let enc_field_b64 = base64::engine::general_purpose::STANDARD.encode(&enc_field);
        let enc_key = kd
            .encrypt(
                (2, "certificate field encryption"),
                &format!("{serial_b64} {fname}"),
                Counterparty::Anyone,
                &sym_key,
            )
            .unwrap();
        let enc_key_b64 = base64::engine::general_purpose::STANDARD.encode(&enc_key);
        pre.push(fname.len() as u8);
        pre.extend_from_slice(fname.as_bytes());
        pre.push(enc_field_b64.len() as u8);
        pre.extend_from_slice(enc_field_b64.as_bytes());
        fields_map.insert(fname.to_string(), Value::String(enc_field_b64));
        keyring_map.insert(fname.to_string(), Value::String(enc_key_b64));
        let sig_der = kd
            .create_signature(
                (2, "certificate signature"),
                &format!("{cert_type} {serial_b64}"),
                Counterparty::Anyone,
                Some(&pre),
                None,
            )
            .unwrap();
        json!({
            "type": cert_type,
            "serialNumber": serial_b64,
            "subject": server_pub.to_ascii_lowercase(),
            "certifier": root_pub,
            "revocationOutpoint": format!("{}.0", "00".repeat(32)),
            "fields": Value::Object(fields_map),
            "keyring": Value::Object(keyring_map),
            "signature": encode_hex(&sig_der),
        })
    }

    #[test]
    fn handle_delivery_wire_verifies_delegated_cert_wallet_cert_and_ipt() {
        let dir = temp_dir("handle-delivery-delegated");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (profile, _) = svc
            .create_vault("delivery_v", "passphrase123", "test")
            .unwrap();
        let deriver = {
            let guard = svc.session.lock().unwrap();
            guard.as_ref().unwrap().deriver.clone()
        };
        let root_sk = SecretKeyBytes::from_bytes([0x31u8; 32]).unwrap();
        let root_pub = root_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let server_sk = SecretKeyBytes::from_bytes([0x32u8; 32]).unwrap();
        let server_pub = server_sk.public_key_hex().unwrap().to_ascii_lowercase();
        let server_cert = sign_test_server_delegation_cert(&root_sk, &server_pub);
        let cert = sign_test_brc169_cert(
            &server_sk,
            "handcash",
            brc100_native::HOME_HANDLE_DOMAIN,
            &profile.identity_key,
        );
        let wallet_cert = sign_test_brc169_wallet_cert(
            &server_sk,
            "handcash",
            brc100_native::HOME_HANDLE_DOMAIN,
            &profile.identity_key,
        );
        let wire_obj = json!({
            "v": 1,
            "t": "handle-delivery",
            "handle": "handcash",
            "domain": brc100_native::HOME_HANDLE_DOMAIN,
            "display": format!("@handcash@{}", brc100_native::HOME_HANDLE_DOMAIN),
            "identityKey": profile.identity_key,
            "certificate": cert,
            "walletCertificate": wallet_cert,
            "serverCertificate": server_cert,
            "iptnft": {
                "version": 1,
                "profile": "iptnft",
                "handle": "handcash",
                "domain": brc100_native::HOME_HANDLE_DOMAIN,
                "identityKey": profile.identity_key,
                "assetId": "b7d2f8268d734b6f6a2a61484247cf07b10224c0",
                "deployOutpoint": format!("{}_0", "a".repeat(64)),
                "tipOutpoint": format!("{}_0", "b".repeat(64)),
                "beaconOutpoint": format!("{}_0", "c".repeat(64)),
                "issuerIdentityKey": server_pub,
                "feeMode": "user-paid"
            }
        });
        let wire = wire_obj.to_string();
        assert!(is_handle_delivery_wire(&wire));

        // Spoofed sender is rejected.
        let attacker_pub = SecretKeyBytes::from_bytes([0x44u8; 32])
            .unwrap()
            .public_key_hex()
            .unwrap()
            .to_ascii_lowercase();
        let err = ingest_inbound_handle_delivery_wire_with_pinned(
            &svc,
            &profile,
            &deriver,
            &attacker_pub,
            &wire,
            &root_pub,
        )
        .unwrap_err();
        assert!(err.starts_with("INVALID:"), "expected INVALID, got {err}");

        // Missing serverCertificate fails closed for delegated certifier.
        let mut missing_sc = wire_obj.clone();
        missing_sc.as_object_mut().unwrap().remove("serverCertificate");
        let err_missing_sc = ingest_inbound_handle_delivery_wire_with_pinned(
            &svc,
            &profile,
            &deriver,
            &server_pub,
            &missing_sc.to_string(),
            &root_pub,
        )
        .unwrap_err();
        assert!(err_missing_sc.starts_with("INVALID:"), "expected INVALID without serverCertificate, got {err_missing_sc}");

        // Delegated server certifier with valid serverCertificate + walletCertificate + iptnft succeeds.
        let added = ingest_inbound_handle_delivery_wire_with_pinned(
            &svc,
            &profile,
            &deriver,
            &server_pub,
            &wire,
            &root_pub,
        )
        .expect("delegated handle-delivery should ingest");
        assert!(added);
        let handles = brc100_native::read_claimed_cloud_handles(&svc, &profile);
        assert_eq!(handles.len(), 1);
        assert_eq!(handles[0].handle, "handcash");
        assert_eq!(
            handles[0].ipt.as_ref().map(|i| i.asset_id.as_str()),
            Some("b7d2f8268d734b6f6a2a61484247cf07b10224c0")
        );

        // Idempotent re-delivery returns Ok(false).
        let duplicate = ingest_inbound_handle_delivery_wire_with_pinned(
            &svc,
            &profile,
            &deriver,
            &server_pub,
            &wire,
            &root_pub,
        )
        .expect("idempotent re-delivery");
        assert!(!duplicate);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
