// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pure-Rust handles market (`src/wallet/handleMarket.ts` parity).
//!
//! Buy a handle priced by length from BRC-CLOUD and have it issued to an
//! identity key this wallet signs with:
//! - BRC-CLOUD holds the only price list and opens an order with its pay-to address.
//! - Validates handle syntax, minimum length, active signing key, and availability.
//! - Shows the quoted price in the wallet payment prompt before paying.
//! - Persists paid purchases durably until issued or refund-owed so lost replies
//!   resume with the same order and never pay twice.
//! - Retries fulfilment with bounded backoff (`1s`, `3s`, `10s`), stopping early on
//!   final 4xx refusals (except 429 and `payment-not-found`) or non-retryable
//!   issuance errors.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;

/// Client-side handle market gate. BRC-CLOUD remains the live authority and
/// refuses with `handle-market-off` whenever the server market is closed.
pub const HANDLE_MARKET_ENABLED: bool = true;

/// Minimum handle local-part length sold in the market.
pub const HANDLE_MARKET_MIN_LENGTH: usize = 3;

/// Signed-request scope for BRC-CLOUD `/v1/handle-market/*`.
pub const HANDLE_MARKET_SCOPE: &str = "handle-market";

/// Canonical BRC-169 home handle namespace.
pub use handcash_primitives::PUBLIC_BRC_CLOUD_HOST as HOME_HANDLE_DOMAIN;

/// Durable storage key prefix (scoped per account as `{key}:wallet:{chain}:{idx}:{ik}`).
pub const HANDLE_PURCHASES_STORAGE_KEY: &str = "handcash.handleMarket.purchases.v1";

/// Waits between fulfilment asks once paid; total attempts = `FULFIL_RETRY_DELAYS_MS.len() + 1`.
pub const FULFIL_RETRY_DELAYS_MS: &[u64] = &[1_000, 3_000, 10_000];

/// Boxed future type for platform-neutral async dependency injection.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Normalize a raw handle input: trim, strip leading `@$`, `$`, `@`, lowercase.
pub fn normalize_handle_name(raw: &str) -> String {
    let t = raw.trim();
    let stripped = t
        .strip_prefix("@$")
        .or_else(|| t.strip_prefix('$'))
        .or_else(|| t.strip_prefix('@'))
        .unwrap_or(t);
    stripped.to_ascii_lowercase()
}

/// Fully-qualified BRC-169 display form (`@handle@domain`).
pub fn display_handle(handle: &str) -> String {
    format!("@{handle}@{HOME_HANDLE_DOMAIN}")
}

/// Validate handle local-part: `^[a-z0-9]([a-z0-9._-]{0,62}[a-z0-9])?$`.
pub fn is_valid_handle(handle: &str) -> bool {
    let bytes = handle.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    let is_alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    let is_mid = |b: u8| is_alnum(b) || matches!(b, b'.' | b'_' | b'-');
    if !is_alnum(bytes[0]) || !is_alnum(bytes[bytes.len() - 1]) {
        return false;
    }
    bytes.iter().all(|&b| is_mid(b))
}

/// Validate compressed secp256k1 identity public key (`^0[23][0-9a-f]{64}$`).
pub fn is_valid_identity_key(key: &str) -> bool {
    let b = key.as_bytes();
    b.len() == 66
        && b[0] == b'0'
        && (b[1] == b'2' || b[1] == b'3')
        && b[2..].iter().all(|&c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

/// Validate lowercase 64-hex-char txid (`^[0-9a-f]{64}$`).
pub fn is_valid_txid(txid: &str) -> bool {
    let b = txid.as_bytes();
    b.len() == 64 && b.iter().all(|&c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

/// Scope of a handle purchase / issuance request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HandleIssueScope {
    pub handle: String,
    pub identity_key: String,
}

/// Parse and validate `(handle, identity_key)` scope.
pub fn parse_handle_issue_scope(
    raw_handle: &str,
    raw_identity_key: &str,
) -> Result<HandleIssueScope, HandleMarketError> {
    let handle = normalize_handle_name(raw_handle);
    if !is_valid_handle(&handle) {
        return Err(HandleMarketError::new(
            HandleMarketErrorCode::Invalid,
            "Name a valid handle to issue.",
        ));
    }
    let identity_key = raw_identity_key.trim().to_ascii_lowercase();
    if !is_valid_identity_key(&identity_key) {
        return Err(HandleMarketError::new(
            HandleMarketErrorCode::Invalid,
            "Name the identity key that should own the handle, as a compressed public key.",
        ));
    }
    Ok(HandleIssueScope {
        handle,
        identity_key,
    })
}

/// Order lifecycle state returned by BRC-CLOUD.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HandleOrderState {
    Quoted,
    Paid,
    Issued,
    RefundOwed,
    Refunded,
    Expired,
}

impl HandleOrderState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Quoted => "quoted",
            Self::Paid => "paid",
            Self::Issued => "issued",
            Self::RefundOwed => "refund-owed",
            Self::Refunded => "refunded",
            Self::Expired => "expired",
        }
    }
}

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    let opt = Option::deserialize(deserializer)?;
    Ok(opt.unwrap_or_default())
}

/// Order quoted or fulfilled by BRC-CLOUD.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HandleMarketOrder {
    pub id: String,
    pub handle: String,
    pub identity_key: String,
    pub price_sats: u64,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub pay_to: String,
    pub state: HandleOrderState,
    pub expires_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payment_txid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refund_reason: Option<String>,
}

/// Fulfilment response from BRC-CLOUD `/v1/handle-market/orders/:id/fulfil`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HandleMarketFulfilment {
    pub order: HandleMarketOrder,
}

/// Local durable purchase state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HandlePurchaseState {
    /// Payment was started and its outcome was never recorded.
    Paying,
    /// Payment succeeded and has a verified txid; awaiting issuance.
    Paid,
    /// BRC-CLOUD could not issue the handle after payment and owes a refund.
    RefundOwed,
}

/// Durable record of an in-flight or refund-owed handle purchase.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HandlePurchase {
    pub order_id: String,
    pub handle: String,
    pub identity_key: String,
    pub price_sats: u64,
    pub pay_to: String,
    pub state: HandlePurchaseState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub txid: Option<String>,
    /// Hex-encoded Atomic BEEF for BRC-CLOUD SPV payment verification on fulfil.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub beef: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refund_reason: Option<String>,
}

/// Result of claiming/issuing a BRC-169 handle certificate (and embedded 3D handle card IPT).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HandleIssueResult {
    pub handle: String,
    pub domain: String,
    pub display: String,
    pub identity_key: String,
    pub certificate: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipt_asset_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipt_txid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipt_outpoint: Option<String>,
}

/// Successful handle purchase result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HandlePurchaseResult {
    pub order_id: String,
    pub handle: String,
    pub identity_key: String,
    pub price_sats: u64,
    pub txid: String,
    /// `None` when BRC-CLOUD already had the handle bound to this key (lost earlier reply).
    pub issued: Option<HandleIssueResult>,
}

/// Outcome of resuming one stored purchase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandlePurchaseOutcome {
    pub order_id: String,
    pub result: Result<HandlePurchaseResult, HandleMarketError>,
}

/// Stable error codes matching `HandleMarketErrorCode` in TS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HandleMarketErrorCode {
    #[serde(rename = "HANDLE_MARKET_OFF")]
    Off,
    #[serde(rename = "HANDLE_MARKET_INVALID")]
    Invalid,
    #[serde(rename = "HANDLE_MARKET_TOO_SHORT")]
    TooShort,
    #[serde(rename = "HANDLE_MARKET_WRONG_KEY")]
    WrongKey,
    #[serde(rename = "HANDLE_MARKET_TAKEN")]
    Taken,
    #[serde(rename = "HANDLE_MARKET_HELD")]
    Held,
    #[serde(rename = "HANDLE_MARKET_UNPRICED")]
    Unpriced,
    #[serde(rename = "HANDLE_MARKET_UNAVAILABLE")]
    Unavailable,
    #[serde(rename = "HANDLE_MARKET_REFUSED")]
    Refused,
    #[serde(rename = "HANDLE_MARKET_PAYMENT_FAILED")]
    PaymentFailed,
    #[serde(rename = "HANDLE_MARKET_ISSUE_PENDING")]
    IssuePending,
    #[serde(rename = "HANDLE_MARKET_REFUND_OWED")]
    RefundOwed,
}

impl HandleMarketErrorCode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Off => "HANDLE_MARKET_OFF",
            Self::Invalid => "HANDLE_MARKET_INVALID",
            Self::TooShort => "HANDLE_MARKET_TOO_SHORT",
            Self::WrongKey => "HANDLE_MARKET_WRONG_KEY",
            Self::Taken => "HANDLE_MARKET_TAKEN",
            Self::Held => "HANDLE_MARKET_HELD",
            Self::Unpriced => "HANDLE_MARKET_UNPRICED",
            Self::Unavailable => "HANDLE_MARKET_UNAVAILABLE",
            Self::Refused => "HANDLE_MARKET_REFUSED",
            Self::PaymentFailed => "HANDLE_MARKET_PAYMENT_FAILED",
            Self::IssuePending => "HANDLE_MARKET_ISSUE_PENDING",
            Self::RefundOwed => "HANDLE_MARKET_REFUND_OWED",
        }
    }
}

/// Structured error returned by `buy_handle` / `complete_handle_purchase`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandleMarketError {
    pub code: HandleMarketErrorCode,
    pub message: String,
    /// Set once the price has been paid (or payment was started with unknown outcome).
    pub purchase: Option<Box<HandlePurchase>>,
}

impl HandleMarketError {
    pub fn new(code: HandleMarketErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            purchase: None,
        }
    }

    pub fn with_purchase(
        code: HandleMarketErrorCode,
        message: impl Into<String>,
        purchase: HandlePurchase,
    ) -> Self {
        Self {
            code,
            message: message.into(),
            purchase: Some(Box::new(purchase)),
        }
    }
}

impl std::fmt::Display for HandleMarketError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for HandleMarketError {}

/// A refusal or transport error returned by BRC-CLOUD.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandleMarketServerError {
    pub code: String,
    pub status: u16,
    pub message: String,
}

impl HandleMarketServerError {
    pub fn new(code: impl Into<String>, status: u16, message: impl Into<String>) -> Self {
        let code = code.into();
        let msg = message.into();
        let message = if msg.is_empty() { code.clone() } else { msg };
        Self {
            code,
            status,
            message,
        }
    }

    pub fn transport(message: impl Into<String>) -> Self {
        Self {
            code: "network-error".into(),
            status: 0,
            message: message.into(),
        }
    }

    /// A refusal after which asking again cannot help without someone changing something.
    pub fn is_final_refusal(&self) -> bool {
        self.status >= 400
            && self.status < 500
            && self.status != 429
            && self.code != "payment-not-found"
    }
}

impl std::fmt::Display for HandleMarketServerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for HandleMarketServerError {}

/// Error codes from the handle issuance / claim path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandleIssueErrorCode {
    Invalid,
    WrongKey,
    Refused,
    GrantExpired,
    GrantUsed,
    GrantRevoked,
    ChallengeRejected,
    Taken,
    Failed,
}

impl HandleIssueErrorCode {
    /// Issuance failures the next fulfil request settles: fresh challenge, `issued`, or `refund-owed`.
    pub fn is_retryable(&self) -> bool {
        matches!(self, Self::ChallengeRejected | Self::Taken | Self::Failed)
    }
}

/// Error returned by the handle issuance step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandleIssueError {
    pub code: HandleIssueErrorCode,
    pub message: String,
    pub reason: Option<String>,
}

impl HandleIssueError {
    pub fn new(code: HandleIssueErrorCode, message: impl Into<String>, reason: Option<String>) -> Self {
        Self {
            code,
            message: message.into(),
            reason,
        }
    }
}

impl std::fmt::Display for HandleIssueError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for HandleIssueError {}

/// Durable per-account store for in-flight / refund-owed handle purchases.
pub trait HandlePurchaseStore: Send + Sync {
    fn load(&self) -> Vec<HandlePurchase>;
    fn save(&self, purchase: HandlePurchase);
    fn remove(&self, order_id: &str);
}

/// Parse durable JSON array of purchases (fail-safe to empty vec on corruption).
pub fn parse_purchases_json(raw: Option<&str>) -> Vec<HandlePurchase> {
    raw.and_then(|s| serde_json::from_str::<Vec<HandlePurchase>>(s).ok())
        .unwrap_or_default()
}

/// Serialize purchases array for durable storage.
pub fn serialize_purchases_json(purchases: &[HandlePurchase]) -> String {
    serde_json::to_string(purchases).unwrap_or_else(|_| "[]".into())
}

/// In-memory `HandlePurchaseStore` for deterministic unit tests.
#[derive(Default)]
pub struct InMemoryHandlePurchaseStore {
    items: Mutex<Vec<HandlePurchase>>,
}

impl InMemoryHandlePurchaseStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl HandlePurchaseStore for InMemoryHandlePurchaseStore {
    fn load(&self) -> Vec<HandlePurchase> {
        self.items
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn save(&self, purchase: HandlePurchase) {
        let mut guard = self.items.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|p| p.order_id != purchase.order_id);
        guard.push(purchase);
    }

    fn remove(&self, order_id: &str) {
        let mut guard = self.items.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|p| p.order_id != order_id);
    }
}

/// Dependency injection boundary for `buy_handle` / `complete_handle_purchase` / `resume_handle_purchases`.
pub trait HandleMarketProvider: Send + Sync {
    fn enabled(&self) -> bool;
    fn sleep(&self, ms: u64) -> BoxFuture<'_, ()>;
    fn active_identity_key(&self) -> Option<String>;
    fn holder_of(&self, handle: &str) -> BoxFuture<'_, Result<Option<String>, HandleMarketServerError>>;
    fn quote(&self, scope: &HandleIssueScope) -> BoxFuture<'_, Result<HandleMarketOrder, HandleMarketServerError>>;
    /// Shows the quoted price prompt. Returns `Ok(true)` if approved, `Ok(false)` if denied.
    fn confirm(&self, order: &HandleMarketOrder) -> BoxFuture<'_, Result<bool, String>>;
    /// Pays `satoshis` to `to` and returns the 64-hex txid.
    fn pay(&self, to: &str, satoshis: u64, description: &str) -> BoxFuture<'_, Result<String, String>>;
    /// Pays `satoshis` to `to` and returns `(txid, optional hex Atomic BEEF)`.
    fn pay_with_beef(
        &self,
        to: &str,
        satoshis: u64,
        description: &str,
    ) -> BoxFuture<'_, Result<(String, Option<String>), String>> {
        let fut = self.pay(to, satoshis, description);
        Box::pin(async move { fut.await.map(|txid| (txid, None)) })
    }
    fn fulfil(&self, purchase: &HandlePurchase) -> BoxFuture<'_, Result<HandleMarketFulfilment, HandleMarketServerError>>;
    fn issue(&self, origin: &str, scope: &HandleIssueScope) -> BoxFuture<'_, Result<HandleIssueResult, HandleIssueError>>;
    fn store(&self) -> &dyn HandlePurchaseStore;
}

fn quote_failure(err: HandleMarketServerError) -> HandleMarketError {
    match err.code.as_str() {
        "handle-market-off" => HandleMarketError::new(
            HandleMarketErrorCode::Off,
            "The handles market is not open.",
        ),
        "handle-too-short" => HandleMarketError::new(
            HandleMarketErrorCode::TooShort,
            format!("Handles are at least {HANDLE_MARKET_MIN_LENGTH} characters."),
        ),
        "handle-taken" | "handle-reserved" => HandleMarketError::new(
            HandleMarketErrorCode::Taken,
            "This handle is taken or being bought by someone else.",
        ),
        "handle-banned" => HandleMarketError::new(
            HandleMarketErrorCode::Taken,
            "This handle is not available.",
        ),
        "ipt-issuance-not-allowed" => HandleMarketError::new(
            HandleMarketErrorCode::Refused,
            if err.message.is_empty() {
                "Handle IPT issuance is restricted to allowlisted identities.".to_string()
            } else {
                err.message
            },
        ),
        "handle-held" => HandleMarketError::new(
            HandleMarketErrorCode::Held,
            "This identity key already holds the handle.",
        ),
        "market-unpriced" => HandleMarketError::new(
            HandleMarketErrorCode::Unpriced,
            "Handles of this length are not for sale yet.",
        ),
        "wrong-identity" => HandleMarketError::new(
            HandleMarketErrorCode::WrongKey,
            "HandCash could not prove it signs with that identity key.",
        ),
        _ => HandleMarketError::new(
            HandleMarketErrorCode::Unavailable,
            format!("The handles market did not answer: {}. Nothing was paid.", err.message),
        ),
    }
}

fn is_free_paid_order(order: &HandleMarketOrder) -> bool {
    order.state == HandleOrderState::Paid && order.price_sats == 0
}

fn same_scope(order: &HandleMarketOrder, scope: &HandleIssueScope) -> bool {
    if order.handle != scope.handle
        || !order.identity_key.eq_ignore_ascii_case(&scope.identity_key)
        || order.id.is_empty()
    {
        return false;
    }
    if is_free_paid_order(order) {
        return true;
    }
    order.state == HandleOrderState::Quoted
        && order.price_sats > 0
        && !order.pay_to.is_empty()
}

fn assert_signing_key(
    provider: &dyn HandleMarketProvider,
    identity_key: &str,
) -> Result<(), HandleMarketError> {
    let active = provider
        .active_identity_key()
        .map(|k| k.trim().to_ascii_lowercase());
    if active.as_deref() != Some(identity_key) {
        return Err(HandleMarketError::new(
            HandleMarketErrorCode::WrongKey,
            "HandCash is not signing with that identity key. Switch to the account that should own the handle.",
        ));
    }
    Ok(())
}

fn pending_error(purchase: HandlePurchase, why: &str) -> HandleMarketError {
    let msg = format!(
        "{} is paid and not issued yet: {why}. HandCash will finish it with the same payment.",
        display_handle(&purchase.handle)
    );
    HandleMarketError::with_purchase(HandleMarketErrorCode::IssuePending, msg, purchase)
}

/// Trades a paid order for its handle. Every answer either issues the handle,
/// records the refund BRC-CLOUD owes, or leaves the paid purchase stored to
/// finish later; none pays again.
pub async fn complete_handle_purchase(
    origin: &str,
    purchase: HandlePurchase,
    provider: &dyn HandleMarketProvider,
) -> Result<HandlePurchaseResult, HandleMarketError> {
    let is_free = purchase.price_sats == 0;
    if purchase.state != HandlePurchaseState::Paid || (!is_free && purchase.txid.is_none()) {
        return Err(pending_error(purchase, "its payment was never recorded"));
    }
    let txid = purchase.txid.clone().unwrap_or_default();

    let done = |issued: Option<HandleIssueResult>| -> HandlePurchaseResult {
        provider.store().remove(&purchase.order_id);
        HandlePurchaseResult {
            order_id: purchase.order_id.clone(),
            handle: purchase.handle.clone(),
            identity_key: purchase.identity_key.clone(),
            price_sats: purchase.price_sats,
            txid: txid.clone(),
            issued,
        }
    };

    let mut last_problem = "HandCash did not answer".to_string();
    for attempt in 0..=FULFIL_RETRY_DELAYS_MS.len() {
        if attempt > 0 {
            provider.sleep(FULFIL_RETRY_DELAYS_MS[attempt - 1]).await;
        }

        let answer = match provider.fulfil(&purchase).await {
            Ok(a) => a,
            Err(err) => {
                last_problem = err.message.clone();
                if err.is_final_refusal() {
                    break;
                }
                continue;
            }
        };

        let order = answer.order;
        if order.id != purchase.order_id {
            last_problem = "HandCash answered for another order".into();
            continue;
        }
        if order.state == HandleOrderState::Issued {
            return Ok(done(None));
        }
        if matches!(
            order.state,
            HandleOrderState::RefundOwed | HandleOrderState::Refunded
        ) {
            let reason = order.refund_reason.clone();
            let owed = HandlePurchase {
                state: HandlePurchaseState::RefundOwed,
                refund_reason: reason.clone(),
                ..purchase.clone()
            };
            provider.store().save(owed.clone());
            let why = reason.as_deref().unwrap_or("refused");
            return Err(HandleMarketError::with_purchase(
                HandleMarketErrorCode::RefundOwed,
                format!(
                    "{} could not be issued ({why}). HandCash owes you a refund of this payment.",
                    display_handle(&purchase.handle)
                ),
                owed,
            ));
        }
        if order.state != HandleOrderState::Paid {
            last_problem = format!("the order is {}", order.state.as_str());
            continue;
        }

        let scope = HandleIssueScope {
            handle: purchase.handle.clone(),
            identity_key: purchase.identity_key.clone(),
        };
        match provider.issue(origin, &scope).await {
            Ok(issued) => return Ok(done(Some(issued))),
            Err(err) => {
                last_problem = err.message.clone();
                if !err.code.is_retryable() {
                    break;
                }
            }
        }
    }

    Err(pending_error(purchase, &last_problem))
}

/// Buy a handle: validate -> check existing paid purchase -> check holder -> quote ->
/// payment prompt -> pay -> durable save -> fulfil & issue.
pub async fn buy_handle(
    origin: &str,
    raw_handle: &str,
    raw_identity_key: &str,
    provider: &dyn HandleMarketProvider,
) -> Result<HandlePurchaseResult, HandleMarketError> {
    if !provider.enabled() {
        return Err(HandleMarketError::new(
            HandleMarketErrorCode::Off,
            "The handles market is not open.",
        ));
    }

    let scope = parse_handle_issue_scope(raw_handle, raw_identity_key)?;
    if scope.handle.len() < HANDLE_MARKET_MIN_LENGTH {
        return Err(HandleMarketError::new(
            HandleMarketErrorCode::TooShort,
            format!("Handles are at least {HANDLE_MARKET_MIN_LENGTH} characters."),
        ));
    }
    assert_signing_key(provider, &scope.identity_key)?;

    if let Some(paid_before) = provider
        .store()
        .load()
        .into_iter()
        .find(|p| {
            p.state == HandlePurchaseState::Paid
                && p.handle == scope.handle
                && p.identity_key.eq_ignore_ascii_case(&scope.identity_key)
        })
    {
        return complete_handle_purchase(origin, paid_before, provider).await;
    }

    let holder = provider
        .holder_of(&scope.handle)
        .await
        .map_err(quote_failure)?;
    if let Some(h) = holder {
        if h.eq_ignore_ascii_case(&scope.identity_key) {
            return Err(HandleMarketError::new(
                HandleMarketErrorCode::Held,
                "This identity key already holds the handle.",
            ));
        }
        return Err(HandleMarketError::new(
            HandleMarketErrorCode::Taken,
            "This handle is taken.",
        ));
    }

    let order = provider.quote(&scope).await.map_err(quote_failure)?;
    if !same_scope(&order, &scope) {
        return Err(HandleMarketError::new(
            HandleMarketErrorCode::Unavailable,
            "The handles market answered with a different order. Nothing was paid.",
        ));
    }

    let approved = provider.confirm(&order).await.map_err(|e| {
        HandleMarketError::new(
            HandleMarketErrorCode::Unavailable,
            format!("Payment prompt failed: {e}. Nothing was paid."),
        )
    })?;
    if !approved {
        return Err(HandleMarketError::new(
            HandleMarketErrorCode::Refused,
            "You did not buy the handle. Nothing was paid.",
        ));
    }

    // The account may have changed while the prompt was open.
    assert_signing_key(provider, &scope.identity_key)?;

    if is_free_paid_order(&order) {
        let free_paid = HandlePurchase {
            order_id: order.id.clone(),
            handle: scope.handle.clone(),
            identity_key: scope.identity_key.clone(),
            price_sats: 0,
            pay_to: String::new(),
            state: HandlePurchaseState::Paid,
            txid: None,
            beef: None,
            refund_reason: None,
        };
        provider.store().save(free_paid.clone());
        return complete_handle_purchase(origin, free_paid, provider).await;
    }

    let paying = HandlePurchase {
        order_id: order.id.clone(),
        handle: scope.handle.clone(),
        identity_key: scope.identity_key.clone(),
        price_sats: order.price_sats,
        pay_to: order.pay_to.clone(),
        state: HandlePurchaseState::Paying,
        txid: None,
        beef: None,
        refund_reason: None,
    };
    provider.store().save(paying.clone());

    let desc = format!("HandCash handle {}", display_handle(&scope.handle));
    let (txid, beef) = match provider.pay_with_beef(&order.pay_to, order.price_sats, &desc).await {
        Ok(pair) => pair,
        Err(err) => {
            provider.store().remove(&order.id);
            return Err(HandleMarketError::new(
                HandleMarketErrorCode::PaymentFailed,
                format!("The payment did not go through, so no handle was issued: {err}"),
            ));
        }
    };

    if !is_valid_txid(&txid) {
        return Err(pending_error(
            paying,
            "the payment returned no transaction id; check Activity",
        ));
    }

    let paid = HandlePurchase {
        state: HandlePurchaseState::Paid,
        txid: Some(txid),
        beef,
        ..paying
    };
    provider.store().save(paid.clone());
    complete_handle_purchase(origin, paid, provider).await
}

/// Finishes every paid purchase this account left unissued. Does nothing while the market is off.
pub async fn resume_handle_purchases(
    origin: &str,
    provider: &dyn HandleMarketProvider,
) -> Vec<HandlePurchaseOutcome> {
    if !provider.enabled() {
        return Vec::new();
    }
    let mut outcomes = Vec::new();
    for purchase in provider.store().load() {
        if purchase.state != HandlePurchaseState::Paid {
            continue;
        }
        let active = provider
            .active_identity_key()
            .map(|k| k.trim().to_ascii_lowercase());
        if active.as_deref() != Some(purchase.identity_key.to_ascii_lowercase().as_str()) {
            continue;
        }
        let order_id = purchase.order_id.clone();
        let result = complete_handle_purchase(origin, purchase, provider).await;
        outcomes.push(HandlePurchaseOutcome { order_id, result });
    }
    outcomes
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    const ORIGIN: &str = "https://handcash.io";

    fn key_a() -> String {
        format!("02{}", "a".repeat(64))
    }

    fn key_b() -> String {
        format!("03{}", "b".repeat(64))
    }

    fn txid_for(n: u32) -> String {
        format!("{n:064x}")
    }

    type QuoteFn = Box<dyn FnMut(&HandleIssueScope, usize) -> Result<HandleMarketOrder, HandleMarketServerError> + Send>;
    type ConfirmFn = Box<dyn FnMut(&HandleMarketOrder) -> Result<bool, String> + Send>;
    type PayFn = Box<dyn FnMut(&str, u64, &str, usize) -> Result<String, String> + Send>;

    struct FakeProvider {
        enabled: bool,
        active_key: Mutex<Option<String>>,
        holder: Mutex<Result<Option<String>, HandleMarketServerError>>,
        quote_fn: Mutex<QuoteFn>,
        confirm_fn: Mutex<ConfirmFn>,
        pay_fn: Mutex<PayFn>,
        fulfil_queue: Mutex<VecDeque<Result<HandleMarketFulfilment, HandleMarketServerError>>>,
        issue_queue: Mutex<VecDeque<Result<HandleIssueResult, HandleIssueError>>>,
        store: Arc<InMemoryHandlePurchaseStore>,
        calls: Mutex<Vec<&'static str>>,
        sleeps: Mutex<Vec<u64>>,
        quote_count: AtomicUsize,
        pay_count: AtomicUsize,
        fulfil_count: AtomicUsize,
        issue_count: AtomicUsize,
        last_pay: Mutex<Option<(String, u64, String)>>,
    }

    impl FakeProvider {
        fn new() -> Self {
            let default_order = |scope: &HandleIssueScope, n: usize| -> Result<HandleMarketOrder, HandleMarketServerError> {
                Ok(HandleMarketOrder {
                    id: format!("order-{n}"),
                    handle: scope.handle.clone(),
                    identity_key: scope.identity_key.clone(),
                    price_sats: 1_000,
                    pay_to: format!("1PayTo{n}"),
                    state: HandleOrderState::Quoted,
                    expires_at: 1_700_000_000_000 + 600_000,
                    free_reason: None,
                    payment_txid: None,
                    refund_reason: None,
                })
            };
            Self {
                enabled: true,
                active_key: Mutex::new(Some(key_a())),
                holder: Mutex::new(Ok(None)),
                quote_fn: Mutex::new(Box::new(default_order)),
                confirm_fn: Mutex::new(Box::new(|_| Ok(true))),
                pay_fn: Mutex::new(Box::new(|_, _, _, n| Ok(txid_for(n as u32)))),
                fulfil_queue: Mutex::new(VecDeque::new()),
                issue_queue: Mutex::new(VecDeque::new()),
                store: Arc::new(InMemoryHandlePurchaseStore::new()),
                calls: Mutex::new(Vec::new()),
                sleeps: Mutex::new(Vec::new()),
                quote_count: AtomicUsize::new(0),
                pay_count: AtomicUsize::new(0),
                fulfil_count: AtomicUsize::new(0),
                issue_count: AtomicUsize::new(0),
                last_pay: Mutex::new(None),
            }
        }

        fn paid_order(p: &HandlePurchase, state: HandleOrderState, refund_reason: Option<String>) -> HandleMarketFulfilment {
            HandleMarketFulfilment {
                order: HandleMarketOrder {
                    id: p.order_id.clone(),
                    handle: p.handle.clone(),
                    identity_key: p.identity_key.clone(),
                    price_sats: p.price_sats,
                    pay_to: p.pay_to.clone(),
                    state,
                    expires_at: 1_700_000_000_000 + 600_000,
                    free_reason: None,
                    payment_txid: p.txid.clone(),
                    refund_reason,
                },
            }
        }
    }

    impl HandleMarketProvider for FakeProvider {
        fn enabled(&self) -> bool {
            self.enabled
        }

        fn sleep(&self, ms: u64) -> BoxFuture<'_, ()> {
            self.sleeps.lock().unwrap().push(ms);
            Box::pin(async {})
        }

        fn active_identity_key(&self) -> Option<String> {
            self.active_key.lock().unwrap().clone()
        }

        fn holder_of(&self, _handle: &str) -> BoxFuture<'_, Result<Option<String>, HandleMarketServerError>> {
            self.calls.lock().unwrap().push("holderOf");
            let res = self.holder.lock().unwrap().clone();
            Box::pin(async move { res })
        }

        fn quote(&self, scope: &HandleIssueScope) -> BoxFuture<'_, Result<HandleMarketOrder, HandleMarketServerError>> {
            self.calls.lock().unwrap().push("quote");
            let n = self.quote_count.fetch_add(1, Ordering::SeqCst) + 1;
            let res = (self.quote_fn.lock().unwrap())(scope, n);
            Box::pin(async move { res })
        }

        fn confirm(&self, order: &HandleMarketOrder) -> BoxFuture<'_, Result<bool, String>> {
            self.calls.lock().unwrap().push("confirm");
            let res = (self.confirm_fn.lock().unwrap())(order);
            Box::pin(async move { res })
        }

        fn pay(&self, to: &str, satoshis: u64, description: &str) -> BoxFuture<'_, Result<String, String>> {
            self.calls.lock().unwrap().push("pay");
            let n = self.pay_count.fetch_add(1, Ordering::SeqCst) + 1;
            *self.last_pay.lock().unwrap() = Some((to.to_string(), satoshis, description.to_string()));
            let res = (self.pay_fn.lock().unwrap())(to, satoshis, description, n);
            Box::pin(async move { res })
        }

        fn fulfil(&self, purchase: &HandlePurchase) -> BoxFuture<'_, Result<HandleMarketFulfilment, HandleMarketServerError>> {
            self.calls.lock().unwrap().push("fulfil");
            self.fulfil_count.fetch_add(1, Ordering::SeqCst);
            let res = self
                .fulfil_queue
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Ok(Self::paid_order(purchase, HandleOrderState::Paid, None)));
            Box::pin(async move { res })
        }

        fn issue(&self, _origin: &str, scope: &HandleIssueScope) -> BoxFuture<'_, Result<HandleIssueResult, HandleIssueError>> {
            self.calls.lock().unwrap().push("issue");
            self.issue_count.fetch_add(1, Ordering::SeqCst);
            let res = self
                .issue_queue
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| {
                    Ok(HandleIssueResult {
                        handle: scope.handle.clone(),
                        domain: HOME_HANDLE_DOMAIN.into(),
                        display: display_handle(&scope.handle),
                        identity_key: scope.identity_key.clone(),
                        certificate: serde_json::json!({}),
                        ipt_asset_id: None,
                        ipt_txid: None,
                        ipt_outpoint: None,
                    })
                });
            Box::pin(async move { res })
        }

        fn store(&self) -> &dyn HandlePurchaseStore {
            self.store.as_ref()
        }
    }

    #[tokio::test]
    async fn market_is_enabled_by_default_and_refuses_when_disabled() {
        const { assert!(HANDLE_MARKET_ENABLED) };
        let mut p = FakeProvider::new();
        p.enabled = false;
        let err = buy_handle(ORIGIN, "abc", &key_a(), &p).await.unwrap_err();
        assert_eq!(err.code, HandleMarketErrorCode::Off);
        assert!(resume_handle_purchases(ORIGIN, &p).await.is_empty());
        assert_eq!(p.quote_count.load(Ordering::SeqCst), 0);
        assert_eq!(p.pay_count.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn checks_shows_price_pays_then_issues_and_clears_store() {
        let p = FakeProvider::new();
        let res = buy_handle(ORIGIN, "$Alice", &key_a().to_uppercase(), &p)
            .await
            .unwrap();
        assert_eq!(
            *p.calls.lock().unwrap(),
            vec!["holderOf", "quote", "confirm", "pay", "fulfil", "issue"]
        );
        let last = p.last_pay.lock().unwrap().clone().unwrap();
        assert_eq!(last.0, "1PayTo1");
        assert_eq!(last.1, 1_000);
        assert!(last.2.contains("@alice@"));
        assert_eq!(res.handle, "alice");
        assert_eq!(res.identity_key, key_a());
        assert_eq!(res.txid, txid_for(1));
        assert_eq!(res.issued.as_ref().unwrap().handle, "alice");
        assert!(p.store.load().is_empty());
    }

    #[tokio::test]
    async fn refuses_short_or_invalid_handle_before_quoting() {
        let p = FakeProvider::new();
        for short in ["ab", "a"] {
            let err = buy_handle(ORIGIN, short, &key_a(), &p).await.unwrap_err();
            assert_eq!(err.code, HandleMarketErrorCode::TooShort);
        }
        let err = buy_handle(ORIGIN, "no spaces", &key_a(), &p).await.unwrap_err();
        assert_eq!(err.code, HandleMarketErrorCode::Invalid);
        assert_eq!(p.quote_count.load(Ordering::SeqCst), 0);
        assert_eq!(p.pay_count.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn refuses_taken_held_and_server_quote_errors_without_paying() {
        let p = FakeProvider::new();
        *p.holder.lock().unwrap() = Ok(Some(key_b()));
        assert_eq!(
            buy_handle(ORIGIN, "taken", &key_a(), &p).await.unwrap_err().code,
            HandleMarketErrorCode::Taken
        );
        assert_eq!(p.quote_count.load(Ordering::SeqCst), 0);

        *p.holder.lock().unwrap() = Ok(Some(key_a()));
        assert_eq!(
            buy_handle(ORIGIN, "mine", &key_a(), &p).await.unwrap_err().code,
            HandleMarketErrorCode::Held
        );

        for (code, status, expected) in [
            ("handle-taken", 409, HandleMarketErrorCode::Taken),
            ("handle-reserved", 409, HandleMarketErrorCode::Taken),
            ("handle-too-short", 400, HandleMarketErrorCode::TooShort),
            ("market-unpriced", 503, HandleMarketErrorCode::Unpriced),
            ("handle-market-off", 404, HandleMarketErrorCode::Off),
        ] {
            let p = FakeProvider::new();
            *p.quote_fn.lock().unwrap() = Box::new(move |_, _| Err(HandleMarketServerError::new(code, status, code)));
            assert_eq!(
                buy_handle(ORIGIN, "abc", &key_a(), &p).await.unwrap_err().code,
                expected
            );
            assert_eq!(p.pay_count.load(Ordering::SeqCst), 0);
        }
    }

    #[tokio::test]
    async fn refuses_wrong_signing_key_before_and_after_prompt() {
        let p = FakeProvider::new();
        *p.active_key.lock().unwrap() = Some(key_b());
        assert_eq!(
            buy_handle(ORIGIN, "abc", &key_a(), &p).await.unwrap_err().code,
            HandleMarketErrorCode::WrongKey
        );
        assert_eq!(p.quote_count.load(Ordering::SeqCst), 0);

        let switched_key = Arc::new(Mutex::new(Some(key_a())));
        let p = FakeProvider::new();
        let sk_clone = Arc::clone(&switched_key);
        // Switch key inside confirm
        let active_ref = &p.active_key as *const Mutex<Option<String>> as usize;
        let _ = (sk_clone, active_ref);
        // Use a dedicated wrapper to switch key during confirm safely:
        struct SwitchDuringConfirm {
            inner: FakeProvider,
        }
        impl HandleMarketProvider for SwitchDuringConfirm {
            fn enabled(&self) -> bool { self.inner.enabled() }
            fn sleep(&self, ms: u64) -> BoxFuture<'_, ()> { self.inner.sleep(ms) }
            fn active_identity_key(&self) -> Option<String> { self.inner.active_identity_key() }
            fn holder_of(&self, h: &str) -> BoxFuture<'_, Result<Option<String>, HandleMarketServerError>> { self.inner.holder_of(h) }
            fn quote(&self, s: &HandleIssueScope) -> BoxFuture<'_, Result<HandleMarketOrder, HandleMarketServerError>> { self.inner.quote(s) }
            fn confirm(&self, _o: &HandleMarketOrder) -> BoxFuture<'_, Result<bool, String>> {
                *self.inner.active_key.lock().unwrap() = Some(key_b());
                Box::pin(async { Ok(true) })
            }
            fn pay(&self, to: &str, sats: u64, d: &str) -> BoxFuture<'_, Result<String, String>> { self.inner.pay(to, sats, d) }
            fn fulfil(&self, pu: &HandlePurchase) -> BoxFuture<'_, Result<HandleMarketFulfilment, HandleMarketServerError>> { self.inner.fulfil(pu) }
            fn issue(&self, o: &str, s: &HandleIssueScope) -> BoxFuture<'_, Result<HandleIssueResult, HandleIssueError>> { self.inner.issue(o, s) }
            fn store(&self) -> &dyn HandlePurchaseStore { self.inner.store() }
        }
        let sw = SwitchDuringConfirm { inner: FakeProvider::new() };
        assert_eq!(
            buy_handle(ORIGIN, "abc", &key_a(), &sw).await.unwrap_err().code,
            HandleMarketErrorCode::WrongKey
        );
        assert_eq!(sw.inner.pay_count.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn pays_nothing_when_refused_or_mismatched_quote() {
        let p = FakeProvider::new();
        *p.confirm_fn.lock().unwrap() = Box::new(|_| Ok(false));
        assert_eq!(
            buy_handle(ORIGIN, "abc", &key_a(), &p).await.unwrap_err().code,
            HandleMarketErrorCode::Refused
        );
        assert_eq!(p.pay_count.load(Ordering::SeqCst), 0);

        for bad_kind in ["other_handle", "other_key", "zero_price", "empty_pay_to"] {
            let p = FakeProvider::new();
            *p.quote_fn.lock().unwrap() = Box::new(move |scope, n| {
                let mut order = HandleMarketOrder {
                    id: format!("order-{n}"),
                    handle: scope.handle.clone(),
                    identity_key: scope.identity_key.clone(),
                    price_sats: 1_000,
                    pay_to: "1PayTo1".into(),
                    state: HandleOrderState::Quoted,
                    expires_at: 1_700_000_600_000,
                    free_reason: None,
                    payment_txid: None,
                    refund_reason: None,
                };
                match bad_kind {
                    "other_handle" => order.handle = "other".into(),
                    "other_key" => order.identity_key = key_b(),
                    "zero_price" => order.price_sats = 0,
                    "empty_pay_to" => order.pay_to.clear(),
                    _ => {}
                }
                Ok(order)
            });
            assert_eq!(
                buy_handle(ORIGIN, "abc", &key_a(), &p).await.unwrap_err().code,
                HandleMarketErrorCode::Unavailable
            );
            assert_eq!(p.pay_count.load(Ordering::SeqCst), 0);
        }
    }

    #[tokio::test]
    async fn failed_payment_leaves_nothing_to_resume() {
        let p = FakeProvider::new();
        *p.pay_fn.lock().unwrap() = Box::new(|_, _, _, _| Err("Insufficient funds".into()));
        let err = buy_handle(ORIGIN, "abc", &key_a(), &p).await.unwrap_err();
        assert_eq!(err.code, HandleMarketErrorCode::PaymentFailed);
        assert!(err.message.contains("Insufficient funds"));
        assert!(err.purchase.is_none());
        assert_eq!(p.fulfil_count.load(Ordering::SeqCst), 0);
        assert_eq!(p.issue_count.load(Ordering::SeqCst), 0);
        assert!(p.store.load().is_empty());
    }

    #[tokio::test]
    async fn retries_challenge_and_failed_issuance_and_pays_once() {
        let p = FakeProvider::new();
        p.issue_queue.lock().unwrap().push_back(Err(HandleIssueError::new(
            HandleIssueErrorCode::ChallengeRejected,
            "expired",
            Some("challenge-expired".into()),
        )));
        p.issue_queue.lock().unwrap().push_back(Err(HandleIssueError::new(
            HandleIssueErrorCode::Failed,
            "reply lost",
            None,
        )));
        let res = buy_handle(ORIGIN, "abc", &key_a(), &p).await.unwrap();
        assert_eq!(res.issued.unwrap().handle, "abc");
        assert_eq!(p.pay_count.load(Ordering::SeqCst), 1);
        assert_eq!(p.issue_count.load(Ordering::SeqCst), 3);
        assert_eq!(*p.sleeps.lock().unwrap(), vec![1_000, 3_000]);
        assert!(p.store.load().is_empty());
    }

    #[tokio::test]
    async fn lost_reply_after_binding_ends_as_issued_without_repaying() {
        let p = FakeProvider::new();
        p.issue_queue.lock().unwrap().push_back(Err(HandleIssueError::new(
            HandleIssueErrorCode::Failed,
            "reply lost",
            None,
        )));
        let base_purchase = HandlePurchase {
            order_id: "order-1".into(),
            handle: "abc".into(),
            identity_key: key_a(),
            price_sats: 1_000,
            pay_to: "1PayTo1".into(),
            state: HandlePurchaseState::Paid,
            txid: Some(txid_for(1)),
            beef: None,
            refund_reason: None,
        };
        p.fulfil_queue.lock().unwrap().push_back(Ok(FakeProvider::paid_order(
            &base_purchase,
            HandleOrderState::Paid,
            None,
        )));
        p.fulfil_queue.lock().unwrap().push_back(Ok(FakeProvider::paid_order(
            &base_purchase,
            HandleOrderState::Issued,
            None,
        )));
        let res = buy_handle(ORIGIN, "abc", &key_a(), &p).await.unwrap();
        assert!(res.issued.is_none());
        assert_eq!(p.issue_count.load(Ordering::SeqCst), 1);
        assert_eq!(p.pay_count.load(Ordering::SeqCst), 1);
        assert!(p.store.load().is_empty());
    }

    #[tokio::test]
    async fn handle_taken_after_payment_becomes_refund_owed() {
        let p = FakeProvider::new();
        p.issue_queue.lock().unwrap().push_back(Err(HandleIssueError::new(
            HandleIssueErrorCode::Taken,
            "taken",
            Some("handle-taken".into()),
        )));
        let base_purchase = HandlePurchase {
            order_id: "order-1".into(),
            handle: "abc".into(),
            identity_key: key_a(),
            price_sats: 1_000,
            pay_to: "1PayTo1".into(),
            state: HandlePurchaseState::Paid,
            txid: Some(txid_for(1)),
            beef: None,
            refund_reason: None,
        };
        p.fulfil_queue.lock().unwrap().push_back(Ok(FakeProvider::paid_order(
            &base_purchase,
            HandleOrderState::Paid,
            None,
        )));
        p.fulfil_queue.lock().unwrap().push_back(Ok(FakeProvider::paid_order(
            &base_purchase,
            HandleOrderState::RefundOwed,
            Some("handle-taken".into()),
        )));
        let err = buy_handle(ORIGIN, "abc", &key_a(), &p).await.unwrap_err();
        assert_eq!(err.code, HandleMarketErrorCode::RefundOwed);
        let owed = err.purchase.unwrap();
        assert_eq!(owed.state, HandlePurchaseState::RefundOwed);
        assert_eq!(owed.refund_reason.as_deref(), Some("handle-taken"));
        assert_eq!(p.store.load().len(), 1);
        assert_eq!(p.store.load()[0].state, HandlePurchaseState::RefundOwed);
        assert!(resume_handle_purchases(ORIGIN, &p).await.is_empty());
    }

    #[tokio::test]
    async fn keeps_paid_purchase_on_persistent_failure_and_resumes_without_paying_again() {
        let p = FakeProvider::new();
        for _ in 0..4 {
            p.issue_queue.lock().unwrap().push_back(Err(HandleIssueError::new(
                HandleIssueErrorCode::Failed,
                "HandCash is down",
                None,
            )));
        }
        let err = buy_handle(ORIGIN, "abc", &key_a(), &p).await.unwrap_err();
        assert_eq!(err.code, HandleMarketErrorCode::IssuePending);
        assert_eq!(err.purchase.as_ref().unwrap().state, HandlePurchaseState::Paid);
        assert_eq!(p.issue_count.load(Ordering::SeqCst), 4);
        assert_eq!(*p.sleeps.lock().unwrap(), vec![1_000, 3_000, 10_000]);

        // Now issue succeeds on resume
        let outcomes = resume_handle_purchases(ORIGIN, &p).await;
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].order_id, "order-1");
        let ok = outcomes[0].result.as_ref().unwrap();
        assert_eq!(ok.handle, "abc");
        assert_eq!(ok.txid, txid_for(1));
        assert_eq!(p.pay_count.load(Ordering::SeqCst), 1);
        assert!(p.store.load().is_empty());
    }

    #[tokio::test]
    async fn buying_already_paid_handle_resumes_existing_order_without_paying_twice() {
        let p = FakeProvider::new();
        for _ in 0..4 {
            p.fulfil_queue
                .lock()
                .unwrap()
                .push_back(Err(HandleMarketServerError::transport("Failed to fetch")));
        }
        let err = buy_handle(ORIGIN, "abc", &key_a(), &p).await.unwrap_err();
        assert_eq!(err.code, HandleMarketErrorCode::IssuePending);
        assert_eq!(p.pay_count.load(Ordering::SeqCst), 1);

        // Second buy_handle call with healthy server resumes order-1 directly
        let res = buy_handle(ORIGIN, "abc", &key_a(), &p).await.unwrap();
        assert_eq!(res.order_id, "order-1");
        assert_eq!(p.pay_count.load(Ordering::SeqCst), 1);
        assert_eq!(p.quote_count.load(Ordering::SeqCst), 1);
        assert!(p.store.load().is_empty());
    }

    #[tokio::test]
    async fn stops_early_on_final_4xx_or_non_retryable_issue_error_and_waits_out_payment_not_found() {
        let p = FakeProvider::new();
        p.fulfil_queue
            .lock()
            .unwrap()
            .push_back(Err(HandleMarketServerError::new(
                "payment-not-to-order",
                400,
                "wrong output",
            )));
        let err = buy_handle(ORIGIN, "abc", &key_a(), &p).await.unwrap_err();
        assert_eq!(err.code, HandleMarketErrorCode::IssuePending);
        assert_eq!(p.fulfil_count.load(Ordering::SeqCst), 1);
        assert_eq!(p.store.load().len(), 1);

        let p2 = FakeProvider::new();
        p2.issue_queue.lock().unwrap().push_back(Err(HandleIssueError::new(
            HandleIssueErrorCode::WrongKey,
            "locked",
            None,
        )));
        let err2 = buy_handle(ORIGIN, "abc", &key_a(), &p2).await.unwrap_err();
        assert_eq!(err2.code, HandleMarketErrorCode::IssuePending);
        assert_eq!(p2.issue_count.load(Ordering::SeqCst), 1);

        // payment-not-found (409) IS retried
        let p3 = FakeProvider::new();
        p3.fulfil_queue
            .lock()
            .unwrap()
            .push_back(Err(HandleMarketServerError::new(
                "payment-not-found",
                409,
                "not seen yet",
            )));
        let res = buy_handle(ORIGIN, "abc", &key_a(), &p3).await.unwrap();
        assert_eq!(res.issued.unwrap().handle, "abc");
        assert_eq!(p3.sleeps.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn resumes_only_purchases_of_active_signing_account() {
        let p = FakeProvider::new();
        *p.active_key.lock().unwrap() = Some(key_b());
        p.store.save(HandlePurchase {
            order_id: "order-9".into(),
            handle: "abc".into(),
            identity_key: key_a(),
            price_sats: 1,
            pay_to: "1X".into(),
            state: HandlePurchaseState::Paid,
            txid: Some(txid_for(9)),
            beef: None,
            refund_reason: None,
        });
        assert!(resume_handle_purchases(ORIGIN, &p).await.is_empty());
        assert_eq!(p.fulfil_count.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn home_handle_domain_matches_live_brc_cloud_host() {
        assert_eq!(HOME_HANDLE_DOMAIN, "brc-cloud.bcryderman.workers.dev");
        assert_eq!(display_handle("alice"), "@alice@brc-cloud.bcryderman.workers.dev");
    }

    #[tokio::test]
    async fn free_paid_order_with_null_pay_to_issues_without_paying() {
        let order: HandleMarketOrder = serde_json::from_value(serde_json::json!({
            "id": "ord-free-1",
            "handle": "longhandle01",
            "identityKey": key_a(),
            "priceSats": 0,
            "payTo": null,
            "state": "paid",
            "freeReason": "daily-free-10plus",
            "expiresAt": 1_700_000_600_000_i64,
        }))
        .unwrap();
        assert_eq!(order.pay_to, "");
        assert_eq!(order.free_reason.as_deref(), Some("daily-free-10plus"));

        let p = FakeProvider::new();
        let order_clone = order.clone();
        *p.quote_fn.lock().unwrap() = Box::new(move |_, _| Ok(order_clone.clone()));
        let res = buy_handle(ORIGIN, "longhandle01", &key_a(), &p).await.unwrap();
        assert_eq!(res.price_sats, 0);
        assert_eq!(res.txid, "");
        assert_eq!(res.issued.unwrap().handle, "longhandle01");
        assert_eq!(p.pay_count.load(Ordering::SeqCst), 0);
        assert!(p.store.load().is_empty());

        let p_banned = FakeProvider::new();
        *p_banned.quote_fn.lock().unwrap() =
            Box::new(|_, _| Err(HandleMarketServerError::new("handle-banned", 409, "banned")));
        assert_eq!(
            buy_handle(ORIGIN, "abc", &key_a(), &p_banned).await.unwrap_err().code,
            HandleMarketErrorCode::Taken
        );

        let p_gated = FakeProvider::new();
        *p_gated.quote_fn.lock().unwrap() = Box::new(|_, _| {
            Err(HandleMarketServerError::new(
                "ipt-issuance-not-allowed",
                403,
                "Allowlisted only",
            ))
        });
        let err = buy_handle(ORIGIN, "abc", &key_a(), &p_gated).await.unwrap_err();
        assert_eq!(err.code, HandleMarketErrorCode::Refused);
        assert!(err.message.contains("Allowlisted only"));
    }
}
