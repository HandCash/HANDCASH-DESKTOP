// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pure-Rust Activity row display helpers (zero Dioxus dependency).
//!
//! Used by `native_ui` (pure `aeon-native` renderer) so `native_ui` has zero
//! imports from legacy Dioxus `crate::ui::*`.

use crate::machines::{DisplayCurrency, FiatCode};
use crate::state::{ActivityDisplayMeta, FxRates};
use handcash_storage::ActivityRow;

fn is_spent(row: &ActivityRow) -> bool {
    let dir = row.direction.to_ascii_lowercase();
    dir == "out" || dir == "outgoing" || dir == "spent" || row.satoshis < 0
}

fn is_failed(row: &ActivityRow) -> bool {
    let s = row.status.to_ascii_lowercase();
    s.contains("fail")
        || s.contains("error")
        || s.contains("reject")
        || s.contains("invalidat")
        || s == "abandoned"
}

fn is_pending(row: &ActivityRow) -> bool {
    let s = row.status.to_ascii_lowercase();
    s.contains("pending") || s.contains("unconfirmed") || s.contains("unproven")
}

/// True when a method/kind name identifies a wallet or BRC-100 action/event
/// rather than a direct BSV/item/token value transfer.
pub fn is_event_method(method_or_kind: &str) -> bool {
    let raw = method_or_kind.trim().to_ascii_lowercase();
    let method = raw.strip_prefix("solana:").unwrap_or(&raw);
    matches!(
        method,
        "event"
            | "utxo-heal"
            | "connect"
            | "approve"
            | "connect-deny"
            | "deny"
            | "disconnect"
            | "device-removed"
            | "device-added"
            | "add-friend"
            | "forget-collectable"
            | "index-install"
            | "index-sync"
            | "createaction"
            | "signaction"
            | "abortaction"
            | "internalizeaction"
            | "createsignature"
            | "verifysignature"
            | "signmessage"
            | "createhmac"
            | "verifyhmac"
            | "encrypt"
            | "decrypt"
            | "acquirecertificate"
            | "provecertificate"
            | "relinquishcertificate"
            | "createadminidentityproof"
            | "revealcounterpartykeylinkage"
            | "revealspecifickeylinkage"
            | "listoutputs"
            | "relinquishoutput"
            | "listactions"
            | "listcertificates"
            | "listcoins"
            | "listltcdeposits"
            | "listarcusd"
            | "getbalance"
            | "discoverbyidentitykey"
            | "discoverbyattributes"
            | "clearclaimedcloudhandle"
            | "claimcloudhandle"
            | "issuehandle"
            | "getpublickey"
            | "isauthenticated"
            | "waitforauthentication"
            | "getnetwork"
            | "getversion"
            | "getheight"
            | "getheaderforheight"
            | "market-list"
            | "direct-offer-list"
            | "market-cancel"
            | "direct-offer-cancel"
            | "createcancelmarketlistingadvert"
            | "canceldirectoffer"
            | "createdirectoffer"
            | "createmarketpurchaseintent"
    )
}

/// True when a BRC-100 method can legitimately carry a non-zero BSV transfer
/// (payment or receive) rather than being purely a wallet action/event.
pub fn is_value_transfer_method(method_or_kind: &str) -> bool {
    let raw = method_or_kind.trim().to_ascii_lowercase();
    let method = raw.strip_prefix("solana:").unwrap_or(&raw);
    matches!(method, "internalizeaction" | "createaction" | "signaction")
}

/// True when an Activity row should render as a wallet/BRC-100 action rather
/// than a plain coin transfer — including non-transfer method rows merged with
/// a txid or carrying a fee / `out` direction.
///
/// Value-transfer BRC-100 methods (`internalizeAction`, `createAction`,
/// `signAction`) with non-zero satoshis are money movements and must show
/// their currency/amount rather than collapsing to `"Accepted"` / `"Created"` /
/// `"Signed"`.
pub fn is_event_row(row: &ActivityRow, meta: Option<&ActivityDisplayMeta>) -> bool {
    if meta.is_some_and(|m| m.is_item || m.is_token) {
        return false;
    }
    let method_opt = meta
        .and_then(|m| m.method.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let method_is_event = method_opt.is_some_and(is_event_method);
    let kind_is_event = is_event_method(&row.kind);
    if method_is_event && !is_value_transfer_method(method_opt.unwrap_or_default()) {
        return true;
    }
    if kind_is_event && !is_value_transfer_method(&row.kind) {
        return true;
    }
    if row.satoshis != 0
        && (method_opt.is_some_and(is_value_transfer_method)
            || is_value_transfer_method(&row.kind))
    {
        return false;
    }
    if method_is_event || kind_is_event {
        return true;
    }
    row.satoshis == 0 && !is_spent(row)
}

fn is_event(row: &ActivityRow) -> bool {
    if row.satoshis != 0 && is_value_transfer_method(&row.kind) {
        return false;
    }
    is_event_method(&row.kind) || (row.satoshis == 0 && !is_spent(row))
}

fn starts_with_burn_verb(text: &str) -> bool {
    let low = text.trim().to_ascii_lowercase();
    matches!(low.as_str(), "burn" | "burned" | "burning")
        || low.starts_with("burn ")
        || low.starts_with("burned ")
        || low.starts_with("burning ")
}

/// True when an Activity row represents a burn transaction across both new
/// (`burn-*` method/kind) and legacy (`send-*` / `transfer-*` with burn holder or verb) records.
pub fn is_burn_activity(row: &ActivityRow, meta: Option<&ActivityDisplayMeta>) -> bool {
    let method_low = meta
        .and_then(|m| m.method.as_deref())
        .unwrap_or(row.kind.as_str())
        .trim()
        .to_ascii_lowercase();
    let kind_low = row.kind.trim().to_ascii_lowercase();
    if method_low.contains("burn") || kind_low.contains("burn") {
        return true;
    }
    if row
        .counterparty
        .as_deref()
        .is_some_and(|cp| cp.trim().eq_ignore_ascii_case(crate::bnt_native::BNT_BURN_HOLDER))
    {
        return true;
    }
    if starts_with_burn_verb(&row.title) {
        return true;
    }
    meta.and_then(|m| m.note.as_deref())
        .is_some_and(starts_with_burn_verb)
}

/// Canonical Aeon lifecycle state for an Activity row (mirrors TS `activityRowState.ts`).
pub fn activity_lifecycle_state(
    row: &ActivityRow,
    meta: Option<&ActivityDisplayMeta>,
) -> &'static str {
    let status_low = meta
        .and_then(|m| m.tx_status.as_deref())
        .unwrap_or(row.status.as_str())
        .to_ascii_lowercase();
    let row_low = row.status.to_ascii_lowercase();
    let arc_low = meta
        .and_then(|m| m.arc_status.as_deref())
        .unwrap_or("")
        .to_ascii_uppercase();
    if status_low == "reorg_orphaned" || row_low == "reorg_orphaned" || row_low.contains("orphan") {
        return "orphaned";
    }
    if arc_low == "DOUBLE_SPEND_ATTEMPTED" || meta.is_some_and(|m| m.conflict_txid.is_some()) {
        return "invalidated";
    }
    let is_arc_mined = matches!(arc_low.as_str(), "MINED" | "IMMUTABLE");
    let is_arc_seen = matches!(
        arc_low.as_str(),
        "SEEN_ON_NETWORK" | "SEEN_MULTIPLE_NODES" | "ACCEPTED_BY_NETWORK" | "STUMP_PROCESSING"
    );
    if matches!(status_low.as_str(), "mined" | "confirmed" | "complete" | "completed")
        || matches!(row_low.as_str(), "mined" | "confirmed" | "complete" | "completed")
        || is_arc_mined
        || meta.and_then(|m| m.block_height).is_some_and(|h| h > 0)
    {
        return "settled";
    }
    let outbox_queued = meta
        .and_then(|m| m.outbox_status.as_deref())
        .is_some_and(|s| s.eq_ignore_ascii_case("queued"));
    let outbox_has_retry_signal = meta.is_some_and(|m| {
        m.outbox_attempts > 0
            || m.outbox_last_error
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
    });
    let retrying = (outbox_queued && outbox_has_retry_signal)
        || status_low == "queued"
        || row_low == "queued"
        || row_low.contains("retry");
    let has_failure_reason = meta
        .and_then(|m| m.failure_reason.as_deref())
        .is_some_and(|s| !s.trim().is_empty());
    if status_low == "invalidated"
        || status_low == "proven_rejected"
        || row_low == "invalidated"
        || row_low == "proven_rejected"
        || (arc_low == "REJECTED" && (!retrying || has_failure_reason))
    {
        return "invalidated";
    }
    if is_failed(row) {
        return "failed";
    }
    if retrying && !is_arc_seen && status_low != "seen" {
        return "retrying";
    }
    if status_low == "seen" || row_low == "seen" || is_arc_seen {
        return "seen";
    }
    if matches!(
        status_low.as_str(),
        "accepted" | "broadcast" | "broadcasting" | "sent" | "sending" | "signed"
    ) || matches!(
        row_low.as_str(),
        "accepted" | "broadcast" | "broadcasting" | "sent" | "sending" | "signed"
    ) || matches!(
        arc_low.as_str(),
        "STORED" | "ANNOUNCED_TO_NETWORK" | "SENT_TO_NETWORK"
    ) || (is_pending(row) && row.txid.is_some())
    {
        return "sent";
    }
    "pending"
}

/// True when this transaction has a confirmed double-spend conflict.
pub fn activity_is_double_spent(
    row: &ActivityRow,
    meta: Option<&ActivityDisplayMeta>,
) -> bool {
    let arc = meta
        .and_then(|m| m.arc_status.as_deref())
        .unwrap_or("")
        .to_ascii_uppercase();
    let raw_reason = meta
        .and_then(|m| m.failure_reason.as_deref())
        .unwrap_or("")
        .to_ascii_lowercase();
    let _ = row;
    meta.is_some_and(|m| m.conflict_txid.is_some() || !m.double_spent_outpoints.is_empty())
        || arc == "DOUBLE_SPEND_ATTEMPTED"
        || raw_reason.contains("double")
        || raw_reason.contains("already spent")
        || raw_reason.contains("utxo_spent")
}

fn is_incoming_or_mint(row: &ActivityRow, meta: Option<&ActivityDisplayMeta>) -> bool {
    if !is_spent(row) {
        return true;
    }
    let method = meta
        .and_then(|m| m.method.as_deref())
        .unwrap_or(row.kind.as_str())
        .trim()
        .to_ascii_lowercase();
    method.contains("mint") || method.contains("issue")
}

/// Human-readable status label for the canonical progression:
/// Outgoing: `Sent` -> `Seen on chain` -> `Confirmed` (row shows timestamp).
/// Incoming / mint: `Unconfirmed` -> `Seen on chain` -> `Confirmed` (row shows timestamp).
pub fn activity_status_label(
    row: &ActivityRow,
    meta: Option<&ActivityDisplayMeta>,
) -> String {
    match activity_lifecycle_state(row, meta) {
        "orphaned" => "Orphaned".into(),
        "invalidated" => {
            if activity_is_double_spent(row, meta) {
                "Double-spent".into()
            } else {
                "Invalidated".into()
            }
        }
        "failed" => "Failed".into(),
        "retrying" => {
            let attempts = meta.map(|m| m.outbox_attempts).unwrap_or(0);
            if attempts > 0 {
                format!("Retrying ({attempts})")
            } else {
                "Retrying broadcast".into()
            }
        }
        "seen" => "Seen on chain".into(),
        "sent" | "signed" => {
            if is_incoming_or_mint(row, meta) {
                "Unconfirmed".into()
            } else {
                "Sent".into()
            }
        }
        "settled" => {
            if let Some(h) = meta.and_then(|m| m.block_height) {
                format!("Confirmed · block #{h}")
            } else {
                let row_low = row.status.to_ascii_lowercase();
                if row_low == "complete" || row_low == "completed" {
                    "Complete".into()
                } else {
                    "Confirmed".into()
                }
            }
        }
        _ => "Unconfirmed".into(),
    }
}

/// True when the transaction is confirmed/mined on chain (and not reorg-orphaned).
pub fn activity_is_confirmed(
    row: &ActivityRow,
    meta: Option<&ActivityDisplayMeta>,
) -> bool {
    let status_low = meta
        .and_then(|m| m.tx_status.as_deref())
        .unwrap_or(row.status.as_str())
        .to_ascii_lowercase();
    let row_low = row.status.to_ascii_lowercase();
    if status_low == "reorg_orphaned"
        || row_low == "reorg_orphaned"
        || row_low.contains("orphan")
    {
        return false;
    }
    let arc_low = meta
        .and_then(|m| m.arc_status.as_deref())
        .unwrap_or("")
        .to_ascii_uppercase();
    matches!(
        status_low.as_str(),
        "mined" | "confirmed" | "complete" | "completed"
    ) || matches!(
        row_low.as_str(),
        "mined" | "confirmed" | "complete" | "completed"
    ) || arc_low == "MINED"
        || meta.and_then(|m| m.block_height).is_some_and(|h| h > 0)
}

/// Whether the user can safely click "Retry broadcast now" on this row without creating a new spend.
pub fn activity_can_rebroadcast(
    row: &ActivityRow,
    meta: Option<&ActivityDisplayMeta>,
) -> bool {
    let Some(txid) = row.txid.as_deref() else {
        return false;
    };
    if txid.len() != 64 || !txid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    if activity_network_label(row, meta).is_some() {
        return false;
    }
    if activity_is_confirmed(row, meta) {
        return false;
    }
    let state = activity_lifecycle_state(row, meta);
    let has_beef = meta.is_some_and(|m| m.has_beef);
    let is_double_spent = activity_is_double_spent(row, meta);
    let transient_rejection = meta
        .and_then(|m| m.failure_reason.as_deref())
        .is_some_and(handcash_net::is_transient_arcade_reason);
    let is_proven_rejected = row.status.eq_ignore_ascii_case("proven_rejected")
        || meta
            .and_then(|m| m.tx_status.as_deref())
            .is_some_and(|s| s.eq_ignore_ascii_case("proven_rejected"));
    if matches!(state, "settled") || is_double_spent {
        return false;
    }
    if matches!(state, "invalidated" | "failed") {
        return has_beef && (transient_rejection || is_proven_rejected);
    }
    let outbox_queued = meta
        .and_then(|m| m.outbox_status.as_deref())
        .is_some_and(|s| s.eq_ignore_ascii_case("queued"));
    outbox_queued || (has_beef && matches!(state, "retrying" | "orphaned" | "signed" | "sent"))
}

/// Action mark identifier for an Activity row.
pub fn action_mark(row: &ActivityRow, meta: Option<&ActivityDisplayMeta>) -> Option<&'static str> {
    let raw_method = meta
        .and_then(|m| m.method.as_deref())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(row.kind.as_str());
    let kind = raw_method.to_ascii_lowercase();
    let named = match kind.as_str() {
        "market-list" | "direct-offer-list" => Some("list"),
        "market-cancel" | "direct-offer-cancel" => Some("cancel"),
        "market-sale" | "market-sale-proceeds" | "direct-offer-sale" => Some("sale"),
        "market-purchase" | "market-purchase-receive" | "direct-offer-buy" => Some("purchase"),
        _ => None,
    };
    if named.is_none() && is_event_row(row, meta) {
        return None;
    }
    if is_failed(row) {
        return Some("failed");
    }
    if named.is_some() {
        return named;
    }
    if is_burn_activity(row, meta) {
        return Some("burn");
    }
    if kind.contains("mint") {
        return Some("mint");
    }
    Some(if is_spent(row) { "send" } else { "receive" })
}

/// TS `showSending` label in `HistoryIconCluster`.
pub fn pending_mark_label(row: &ActivityRow, mark: Option<&str>) -> Option<&'static str> {
    if !is_pending(row) || is_failed(row) {
        return None;
    }
    match mark {
        Some("burn") => Some("Burning"),
        Some("list") => Some("Listing"),
        Some("cancel") => Some("Cancelling"),
        _ if is_spent(row) && !is_event(row) => Some("Sending"),
        _ => None,
    }
}

pub fn action_mark_label(mark: &str) -> &'static str {
    match mark {
        "failed" => "Failed",
        "list" => "Listing",
        "cancel" => "Cancel listing",
        "sale" => "Sold",
        "purchase" => "Purchase",
        "burn" => "Burn",
        "mint" => "Mint",
        "send" => "Send",
        _ => "Receive",
    }
}

/// Compact status text for the right-side state slot in the Activity list.
pub fn activity_row_state_label(
    row: &ActivityRow,
    meta: Option<&ActivityDisplayMeta>,
) -> Option<String> {
    match activity_lifecycle_state(row, meta) {
        "settled" => None,
        _ => Some(activity_status_label(row, meta)),
    }
}

/// Plain-language invalidation cause matching TS `humanInvalidationCause`.
pub fn activity_invalidation_reason(
    row: &ActivityRow,
    meta: Option<&ActivityDisplayMeta>,
) -> Option<String> {
    if activity_lifecycle_state(row, meta) != "invalidated" {
        return None;
    }
    let raw_reason = meta
        .and_then(|m| m.failure_reason.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let low_reason = raw_reason.unwrap_or("").to_ascii_lowercase();
    if activity_is_double_spent(row, meta) || low_reason.contains("conflict") {
        return Some(
            "Another transaction already spent one or more of these coins. This transaction was automatically voided and its conflicting input(s) are flagged as double-spent.".into(),
        );
    }
    if raw_reason.is_some_and(handcash_net::is_transient_arcade_reason) {
        return Some(
            "A broadcast node was temporarily syncing and could not accept unmined transactions. Retry broadcast to submit via another node.".into(),
        );
    }
    if raw_reason.is_some_and(handcash_net::is_insufficient_fee_reason) {
        return Some(
            "This transaction paid a fee below the network's minimum relay fee. Use Speed up (CPFP) to attach a child transaction that covers the remaining fee.".into(),
        );
    }
    if low_reason.contains("missing inputs") || low_reason.contains("parent") {
        return Some("This transaction spent change from an earlier transaction that was rejected.".into());
    }
    Some(
        raw_reason
            .unwrap_or("The network rejected this transaction.")
            .to_string(),
    )
}

/// True when an unconfirmed BSV transaction failed due to insufficient relay/policy fee
/// (e.g. Arcade `TX_POLICY (39): insufficient-fee`).
pub fn activity_is_insufficient_fee(
    row: &ActivityRow,
    meta: Option<&ActivityDisplayMeta>,
) -> bool {
    if activity_network_label(row, meta).is_some() {
        return false;
    }
    if matches!(activity_lifecycle_state(row, meta), "settled" | "seen")
        || activity_is_double_spent(row, meta)
    {
        return false;
    }
    let failure_matches = meta
        .and_then(|m| m.failure_reason.as_deref())
        .is_some_and(handcash_net::is_insufficient_fee_reason);
    let outbox_queued = meta
        .and_then(|m| m.outbox_status.as_deref())
        .is_some_and(|s| s.eq_ignore_ascii_case("queued"));
    let outbox_matches = outbox_queued
        && meta
            .and_then(|m| m.outbox_last_error.as_deref())
            .is_some_and(handcash_net::is_insufficient_fee_reason);
    failure_matches || outbox_matches
}

/// True when the tx viewer should offer a Child Pays For Parent (CPFP) fee-bump option.
pub fn activity_can_cpfp(
    row: &ActivityRow,
    meta: Option<&ActivityDisplayMeta>,
) -> bool {
    let Some(txid) = row.txid.as_deref() else {
        return false;
    };
    if txid.len() != 64 || !txid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    activity_is_insufficient_fee(row, meta)
}

/// Network prefix matching TS `activityNetworkLabel(entry)`.
pub fn activity_network_label(row: &ActivityRow, meta: Option<&ActivityDisplayMeta>) -> Option<&'static str> {
    let method = meta
        .and_then(|m| m.method.as_deref())
        .unwrap_or(row.kind.as_str())
        .to_ascii_lowercase();
    if method.starts_with("ltc-") || method == "ltc" {
        Some("On Litecoin")
    } else if method.starts_with("bch-") || method == "bch" {
        Some("On Bitcoin Cash")
    } else if method.starts_with("btc-") || method == "btc" {
        Some("On Bitcoin")
    } else if method.starts_with("doge-") || method == "doge" {
        Some("On Dogecoin")
    } else {
        None
    }
}

/// Subtitle logic for Activity rows.
pub fn activity_row_subtitle(row: &ActivityRow, meta: Option<&ActivityDisplayMeta>) -> Option<String> {
    let network = activity_network_label(row, meta);
    let is_item = meta.is_some_and(|m| m.is_item);
    let event = is_event_row(row, meta);
    let failed = is_failed(row);
    let state = activity_lifecycle_state(row, meta);
    let detail: Option<String> = if state == "invalidated" {
        activity_invalidation_reason(row, meta)
    } else if state == "orphaned" {
        Some("Block replaced by a heavier chain".to_string())
    } else if state == "retrying" {
        meta.and_then(|m| m.outbox_last_error.clone())
            .filter(|s| !s.trim().is_empty())
    } else if failed {
        meta.and_then(|m| m.failure_reason.clone())
            .filter(|s| !s.trim().is_empty())
    } else if event {
        row.app_origin
            .clone()
            .filter(|o| !o.trim().is_empty() && o != "wallet" && o != "handcash")
    } else if is_item {
        meta.and_then(|m| m.item_app.clone())
            .filter(|s| !s.trim().is_empty())
    } else if meta
        .and_then(|m| m.dev_wallet_label.as_deref())
        .map(str::trim)
        .is_some_and(|s| !s.is_empty())
    {
        Some("Dev".to_string())
    } else {
        None
    };
    match (network, detail) {
        (Some(n), Some(d)) => Some(format!("{n} · {d}")),
        (Some(n), None) => Some(n.to_string()),
        (None, Some(d)) => Some(d),
        (None, None) => None,
    }
}

/// 1:1 port of TS `formatWhen(at)`.
pub fn format_activity_when(ts_ms: i64, now: i64) -> String {
    const MIN_VALID_EPOCH_MS: i64 = 946_684_800_000;
    if ts_ms <= 0 {
        return "—".into();
    }
    let normalized_ms = if (1_000_000_000..100_000_000_000).contains(&ts_ms) {
        ts_ms.saturating_mul(1000)
    } else {
        ts_ms
    };
    if normalized_ms < MIN_VALID_EPOCH_MS {
        return "—".into();
    }
    let diff_ms = (now - normalized_ms).max(0);
    let minutes = diff_ms / 60_000;
    if minutes < 1 {
        return "Just now".into();
    }
    if minutes == 1 {
        return "1 minute ago".into();
    }
    if minutes < 60 {
        return format!("{minutes} minutes ago");
    }
    let hours = minutes / 60;
    if hours == 1 {
        return "1 hour ago".into();
    }
    if hours < 24 {
        return format!("{hours} hours ago");
    }
    let days = hours / 24;
    if days == 1 {
        return "1 day ago".into();
    }
    if days < 30 {
        return format!("{days} days ago");
    }
    let months = days / 30;
    if months == 1 {
        return "1 month ago".into();
    }
    if months < 12 {
        return format!("{months} months ago");
    }
    let years = days / 365;
    if years <= 1 {
        "1 year ago".into()
    } else {
        format!("{years} years ago")
    }
}

fn format_u64_commas(n: u64) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (idx, &b) in bytes.iter().enumerate() {
        let rem = bytes.len() - idx;
        if idx > 0 && rem % 3 == 0 {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

/// 1:1 port of TS `formatBsvSignificant(sats, maxSignificant)`.
pub fn format_bsv_significant(sats: u64, max_significant: usize) -> String {
    if sats < 10_000 {
        return format!("{} sats", format_u64_commas(sats));
    }
    let bsv = (sats as f64) / 1e8;
    let sig = max_significant.max(1);
    let mag = bsv.abs().log10().floor() as i32;
    let decimals = ((sig as i32) - 1 - mag).max(0) as usize;
    let mut raw = format!("{bsv:.decimals$}");
    if raw.contains('.') {
        while raw.ends_with('0') {
            raw.pop();
        }
        if raw.ends_with('.') {
            raw.pop();
        }
    }
    let (int_part, frac_part) = match raw.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (raw.as_str(), None),
    };
    let grouped = int_part
        .parse::<u64>()
        .map(format_u64_commas)
        .unwrap_or_else(|_| int_part.to_string());
    match frac_part {
        Some(f) => format!("{grouped}.{f} BSV"),
        None => format!("{grouped} BSV"),
    }
}

pub fn is_wallet_origin(origin: Option<&str>) -> bool {
    match origin.map(str::trim) {
        None | Some("") => true,
        Some(o) => o.eq_ignore_ascii_case("handcash") || o.eq_ignore_ascii_case("wallet"),
    }
}

pub fn activity_app_display_name(origin: &str) -> String {
    let trimmed = origin.trim();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let host_port = without_scheme.split('/').next().unwrap_or(without_scheme);
    let host = host_port.split(':').next().unwrap_or(host_port);
    host.strip_prefix("www.").unwrap_or(host).to_string()
}

fn strip_trailing_long_paren(raw: &str) -> String {
    let s = raw.trim();
    if let Some(open) = s.rfind(" (") {
        if s.ends_with(')') {
            let inner = s[open + 2..s.len() - 1].trim();
            if inner.len() >= 34 || (inner.len() == 64 && inner.bytes().all(|b| b.is_ascii_hexdigit())) {
                return s[..open].trim().to_string();
            }
        }
    }
    s.to_string()
}

fn extract_recipient_from_text(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let low = trimmed.to_ascii_lowercase();
    let rest = if low.starts_with("sent ") || low.starts_with("sending ") {
        let idx = low.find(" to ")?;
        trimmed[idx + 4..].trim()
    } else if low.starts_with("received from ") {
        trimmed[14..].trim()
    } else {
        return None;
    };
    let cleaned = strip_trailing_long_paren(rest);
    if cleaned.is_empty() {
        return None;
    }
    if cleaned.eq_ignore_ascii_case("me") {
        Some("myself".into())
    } else {
        Some(cleaned)
    }
}

fn is_raw_compressed_pubkey(s: &str) -> bool {
    let t = s.trim();
    t.len() == 66
        && (t.starts_with("02") || t.starts_with("03"))
        && t.bytes().all(|b| b.is_ascii_hexdigit())
}

fn activity_recipient_label(row: &ActivityRow, meta: Option<&ActivityDisplayMeta>) -> Option<String> {
    if let Some(dev_label) = meta
        .and_then(|m| m.dev_wallet_label.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(dev_label.to_string());
    }
    if let Some(cp) = row.counterparty.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !is_raw_compressed_pubkey(cp) {
            let cleaned = strip_trailing_long_paren(cp);
            if cleaned.eq_ignore_ascii_case("me") {
                return Some("myself".into());
            }
            if !cleaned.is_empty() {
                return Some(cleaned);
            }
        }
    }
    if !is_spent(row) {
        if let Some(sender) = meta
            .and_then(|m| m.sender_name.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(sender.to_string());
        }
    }
    if let Some(note) = meta.and_then(|m| m.note.as_deref()) {
        if let Some(r) = extract_recipient_from_text(note) {
            return Some(r);
        }
    }
    extract_recipient_from_text(&row.title)
}

fn is_generic_title_text(t: &str) -> bool {
    let low = t.trim().to_ascii_lowercase();
    low.is_empty()
        || matches!(
            low.as_str(),
            "tx" | "payment" | "collectable" | "sent bsv" | "received bsv"
                | "sent coins" | "received coins" | "wallet action" | "activity"
                | "import 1sat ordinal" | "sent collectable" | "received collectable"
        )
        || low.starts_with("migrate ordinal ")
}

fn strip_leading_activity_verb(title: &str) -> &str {
    let t = title.trim();
    for prefix in [
        "Sent ", "Received ", "Minted ", "Issued ", "Burned ", "Burn ", "Bought ", "Sold ",
        "Listed ", "Cancelled ", "Imported ", "Sending ", "Receiving ", "Burning ",
        "Listing ", "Cancelling ",
    ] {
        if let Some(rest) = t.strip_prefix(prefix) {
            let rest = rest.trim();
            if !rest.is_empty() {
                return rest;
            }
        }
    }
    t
}

fn bare_token_qty(disp: &str, sym: &str) -> Option<String> {
    let trimmed = disp
        .trim()
        .trim_start_matches('+')
        .trim_start_matches('-')
        .trim_start_matches('−')
        .trim();
    if trimmed.is_empty() {
        return None;
    }
    if !sym.trim().is_empty() {
        let low = trimmed.to_ascii_lowercase();
        let suffix = format!(" {}", sym.trim().to_ascii_lowercase());
        if low.ends_with(&suffix) {
            let num = trimmed[..trimmed.len() - suffix.len()].trim();
            if !num.is_empty() {
                return Some(num.to_string());
            }
        }
    }
    Some(trimmed.to_string())
}

fn extract_sats_price(note: &str) -> Option<&str> {
    let idx = note.find("for ")?;
    let after = &note[idx + 4..];
    let end = after.find(" sats")?;
    let digits = after[..end].trim();
    if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit() || b == b',') {
        Some(digits)
    } else {
        None
    }
}

fn extract_unit_after<'a>(note: &'a str, prefix: &str, suffix: &str) -> Option<&'a str> {
    let idx = note.find(prefix)?;
    let after = &note[idx + prefix.len()..];
    let end = after.find(suffix)?;
    let num = after[..end].trim();
    if !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        Some(num)
    } else {
        None
    }
}

fn is_generic_event_note(note: &str) -> bool {
    matches!(
        note.trim().to_ascii_lowercase().as_str(),
        "" | "action" | "activity" | "allowed" | "approved" | "request" | "event"
    )
}

fn event_fallback_title(method: &str, origin: Option<&str>) -> String {
    let raw = method.trim().to_ascii_lowercase();
    let stripped = raw.strip_prefix("solana:").unwrap_or(&raw);
    let app_name = origin
        .map(str::trim)
        .filter(|o| !o.is_empty() && *o != "wallet" && *o != "handcash")
        .map(crate::brc100_native::app_display_name);
    match stripped {
        "connect" => app_name
            .map(|n| format!("Connected {n}"))
            .unwrap_or_else(|| "Connected app".into()),
        "connect-deny" => app_name
            .map(|n| format!("Denied {n}"))
            .unwrap_or_else(|| "Denied connection".into()),
        "disconnect" => app_name
            .map(|n| format!("Disconnected {n}"))
            .unwrap_or_else(|| "Disconnected app".into()),
        "approve" => app_name
            .map(|n| format!("Approved {n} request"))
            .unwrap_or_else(|| "Approved request".into()),
        "deny" => app_name
            .map(|n| format!("Denied {n} request"))
            .unwrap_or_else(|| "Denied request".into()),
        "add-friend" => "Added friend".into(),
        "forget-collectable" => "Forgot collectable".into(),
        "market-list" | "direct-offer-list" => "Listed item".into(),
        "market-cancel" | "direct-offer-cancel" => "Cancelled listing".into(),
        "device-added" => "Added device".into(),
        "device-removed" => "Removed device".into(),
        "account-send" => "Sent wallet account".into(),
        "account-receive" => "Received wallet account".into(),
        "createaction" => "Created transaction".into(),
        "signaction" => "Signed transaction".into(),
        "abortaction" => "Aborted transaction".into(),
        "internalizeaction" => "Accepted incoming funds".into(),
        "createsignature" | "signmessage" => "Signed data".into(),
        "createhmac" => "Created HMAC".into(),
        "encrypt" => "Encrypted data".into(),
        "decrypt" => "Decrypted data".into(),
        "acquirecertificate" => "Acquired certificate".into(),
        "provecertificate" => "Proved certificate".into(),
        "relinquishcertificate" => "Released certificate".into(),
        "revealcounterpartykeylinkage" | "revealspecifickeylinkage" => "Revealed key linkage".into(),
        "listoutputs" => "Viewed outputs".into(),
        "relinquishoutput" => "Released item".into(),
        "getbalance" => "Viewed balance".into(),
        "listactions" => "Viewed activity history".into(),
        "listcertificates" => "Viewed certificates".into(),
        "discoverbyidentitykey" | "discoverbyattributes" => "Discovered identity certificates".into(),
        "createmarketpurchaseintent" => "Signed purchase intent".into(),
        "createcancelmarketlistingadvert" => "Cancelled market listing".into(),
        "createdirectoffer" => "Created direct offer".into(),
        "buydirectoffer" => "Bought direct offer".into(),
        "canceldirectoffer" => "Cancelled direct offer".into(),
        "collectdirectofferproceeds" => "Collected direct offer proceeds".into(),
        "completehandcashimport" => "Imported HandCash legacy keys".into(),
        "claimcloudhandle" => "Claimed handle".into(),
        "clearclaimedcloudhandle" => "Cleared claimed handle".into(),
        "issuehandle" => "Issued handle certificate".into(),
        "createadminidentityproof" => "Opened transaction operations".into(),
        "payment request" => "Payment request".into(),
        "wltc-proven" => "Verified wLTC".into(),
        "wusdc-proven" => "Verified wUSDC".into(),
        "bnt-transfer" => "Transferred token".into(),
        "swap" => "Swap".into(),
        "index-install" => "Installed catalog".into(),
        "index-sync" => "Synced catalog".into(),
        other if !other.is_empty() && other != "event" => method.trim().to_string(),
        _ => "Activity".into(),
    }
}

/// 1:1 port of TS `eventAmountLabel(entry)`.
pub fn event_amount_label(row: &ActivityRow, meta: Option<&ActivityDisplayMeta>) -> String {
    if activity_swap_pair(row, meta).is_some() {
        return "Swap".into();
    }
    let raw_method = meta
        .and_then(|m| m.method.as_deref())
        .unwrap_or(row.kind.as_str())
        .trim()
        .to_ascii_lowercase();
    let method = raw_method.strip_prefix("solana:").unwrap_or(&raw_method);
    let note = meta.and_then(|m| m.note.as_deref()).unwrap_or("");
    match method {
        "utxo-heal" => "Heal".into(),
        "connect" => "Connected".into(),
        "approve" => "Approved".into(),
        "connect-deny" | "deny" => "Denied".into(),
        "disconnect" | "device-removed" | "relinquishcertificate" | "clearclaimedcloudhandle" => "Removed".into(),
        "add-friend" => "Friend".into(),
        "forget-collectable" => "Forgot".into(),
        "market-list" | "direct-offer-list" => "Listed".into(),
        "market-cancel" | "direct-offer-cancel" | "createcancelmarketlistingadvert" | "canceldirectoffer" => "Cancelled".into(),
        "device-added" => "Added".into(),
        "account-send" | "sendcoins" | "sendarcusd" | "arc-usd-send" => "Sent".into(),
        "account-receive" => "Received".into(),
        "index-install" => "Installed".into(),
        "index-sync" => "Synced".into(),
        "wltc-proven" | "wusdc-proven" => "Verified".into(),
        "bnt-transfer" => "Transferred".into(),
        "swap" => "Swap".into(),
        "payment request" => "Request".into(),
        "createaction" => "Created".into(),
        "signaction" | "createsignature" | "signmessage" => "Signed".into(),
        "abortaction" => "Aborted".into(),
        "internalizeaction" => "Accepted".into(),
        "createhmac" => "HMAC".into(),
        "encrypt" => "Encrypted".into(),
        "decrypt" => "Decrypted".into(),
        "acquirecertificate" => "Certificate".into(),
        "provecertificate" | "createadminidentityproof" => "Proof".into(),
        "revealcounterpartykeylinkage" | "revealspecifickeylinkage" => "Revealed".into(),
        "listoutputs" | "getbalance" | "listactions" | "listcertificates" | "listcoins" | "listltcdeposits" | "listarcusd" => "Viewed".into(),
        "relinquishoutput" => "Released".into(),
        "discoverbyidentitykey" | "discoverbyattributes" => "Discovery".into(),
        "createmarketpurchaseintent" => "Purchase".into(),
        "createdirectoffer" => "Offer".into(),
        "buydirectoffer" => "Purchased".into(),
        "collectdirectofferproceeds" => "Proceeds".into(),
        "completehandcashimport" => "Imported".into(),
        "claimcloudhandle" | "issuehandle" => "Handle".into(),
        "withdrawltc" => "Withdrawal".into(),
        "executearcusdcfractionalize" => "Wrapped".into(),
        "executearcusdcredeem" => "Redeemed".into(),
        "wltc-credit" => extract_unit_after(note, "Credited ", " wLTC")
            .map(|n| format!("+{n} wLTC"))
            .unwrap_or_else(|| "Deposit".into()),
        "wltc-withdraw" => extract_unit_after(note, "Withdrew ", " LTC")
            .map(|n| format!("−{n} LTC"))
            .unwrap_or_else(|| "Withdrawal".into()),
        "wusdc-credit" => extract_unit_after(note, "Credited ", " wUSDC")
            .map(|n| format!("+{n} wUSDC"))
            .unwrap_or_else(|| "Deposit".into()),
        "wusdc-withdraw" => extract_unit_after(note, "Withdrew ", " USDC")
            .map(|n| format!("−{n} USDC"))
            .unwrap_or_else(|| "Withdrawal".into()),
        other if other.ends_with("-receive") => "Received".into(),
        other if other.ends_with("-send") => "Sent".into(),
        _ => "Action".into(),
    }
}

/// 1:1 port of TS `activityEntryTitle(entry)`.
pub fn activity_row_title(row: &ActivityRow, meta: Option<&ActivityDisplayMeta>) -> String {
    let method = meta
        .and_then(|m| m.method.as_deref())
        .unwrap_or(row.kind.as_str())
        .trim()
        .to_ascii_lowercase();
    let note = meta
        .and_then(|m| m.note.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let spent = is_spent(row);
    let failed = is_failed(row);
    let pending = is_pending(row);
    let is_item = meta.is_some_and(|m| m.is_item);
    let is_token = meta.is_some_and(|m| m.is_token);
    let event = is_event_row(row, meta);
    let is_burn = is_burn_activity(row, meta);
    let is_mint = method.contains("mint") || method.contains("issue");
    let item_subject_name = || -> Option<String> {
        if let Some(m) = meta {
            if m.batch_count > 1 {
                let stripped = strip_leading_activity_verb(&row.title);
                let expected_prefix = format!("{} ", m.batch_count);
                if stripped.starts_with(&expected_prefix) {
                    return Some(stripped.to_string());
                }
                return Some(format!("{} collectables", m.batch_count));
            }
            if let Some(nm) = m.item_name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                return Some(nm.to_string());
            }
        }
        if is_item && !is_generic_title_text(&row.title) {
            return Some(strip_leading_activity_verb(&row.title).to_string());
        }
        None
    };

    if failed {
        if method == "utxo-heal" {
            return "Balance heal failed".into();
        }
        if is_burn {
            return item_subject_name()
                .map(|n| format!("{n} not burned"))
                .unwrap_or_else(|| "Burn failed".into());
        }
        if method == "market-list" {
            return item_subject_name()
                .map(|n| format!("{n} listing failed"))
                .unwrap_or_else(|| "Listing failed".into());
        }
        if method == "market-cancel" {
            return item_subject_name()
                .map(|n| format!("{n} cancel failed"))
                .unwrap_or_else(|| "Cancel listing failed".into());
        }
        if let Some(n) = item_subject_name() {
            return format!("{n} not sent");
        }
        if event {
            return format!("{} failed", note.unwrap_or("Request"));
        }
        return "Send failed".into();
    }

    if pending && (spent || method == "market-list" || method == "market-cancel") {
        if is_burn {
            return item_subject_name()
                .map(|n| format!("Burning {n}…"))
                .unwrap_or_else(|| "Burning…".into());
        }
        if method == "market-list" {
            return item_subject_name()
                .map(|n| format!("{}…", format!("Listing {n}")))
                .unwrap_or_else(|| "Listing…".into());
        }
        if method == "market-cancel" {
            return item_subject_name()
                .map(|n| format!("Cancelling {n}…"))
                .unwrap_or_else(|| "Cancelling…".into());
        }
        if let Some(n) = item_subject_name() {
            return format!("Sending {n}…");
        }
        if let Some(n) = note {
            return n.to_string();
        }
        if !is_generic_title_text(&row.title) {
            return row.title.trim().to_string();
        }
        return if row.txid.is_some() {
            "Sent BSV".into()
        } else {
            "Sending…".into()
        };
    }

    if pending && !spent && !event {
        if let Some(n) = item_subject_name() {
            return format!("Receiving {n}…");
        }
        return if row.txid.is_some() {
            "Received BSV".into()
        } else {
            "Receiving…".into()
        };
    }

    if pending && event {
        if method == "utxo-heal" {
            return "Healing balance…".into();
        }
        if method == "index-install" {
            return item_subject_name()
                .map(|n| format!("Installing {n}…"))
                .unwrap_or_else(|| "Installing catalog…".into());
        }
        if method == "index-sync" {
            return item_subject_name()
                .map(|n| format!("Syncing {n}…"))
                .unwrap_or_else(|| "Syncing catalog…".into());
        }
    }

    if event {
        if method == "utxo-heal" {
            let abs = row.satoshis.unsigned_abs();
            if abs > 0 {
                return format!("Recovered {} sats", format_u64_commas(abs));
            }
            return note.unwrap_or("Balance heal complete").to_string();
        }
        if method == "market-list" {
            if let Some(name) = item_subject_name().filter(|n| !n.eq_ignore_ascii_case("collectable")) {
                if let Some(price) = note.and_then(extract_sats_price) {
                    return format!("Listed {name} for {price} sats");
                }
                return format!("Listed {name}");
            }
        }
        if method == "wltc-credit" {
            return "Litecoin deposit".into();
        }
        if method == "wusdc-credit" {
            return "USDC deposit".into();
        }
        if let Some(n) = note.filter(|s| !is_generic_event_note(s)) {
            return n.to_string();
        }
        if !is_generic_title_text(&row.title) && !is_generic_event_note(&row.title) {
            return row.title.trim().to_string();
        }
        return event_fallback_title(&method, row.app_origin.as_deref());
    }

    if is_token {
        let name = meta
            .and_then(|m| m.token_symbol.as_deref().or(m.item_name.as_deref()))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Token");
        let qty = meta
            .and_then(|m| m.token_amount_display.as_deref())
            .and_then(|d| bare_token_qty(d, name));
        let with_qty = match qty.as_deref() {
            Some(q) => format!("{q} {name}"),
            None => name.to_string(),
        };
        if method == "wltc-credit" {
            return match qty.as_deref() {
                Some(q) => format!("Deposited {q} LTC"),
                None => "Litecoin deposit".into(),
            };
        }
        if method == "wltc-withdraw" {
            return match qty.as_deref() {
                Some(q) => format!("Withdrew {q} LTC"),
                None => "Litecoin withdrawal".into(),
            };
        }
        if method == "wusdc-credit" {
            return match qty.as_deref() {
                Some(q) => format!("Deposited {q} USDC"),
                None => "USDC deposit".into(),
            };
        }
        if method == "wusdc-withdraw" {
            return match qty.as_deref() {
                Some(q) => format!("Withdrew {q} USDC"),
                None => "USDC withdrawal".into(),
            };
        }
        if is_mint {
            return format!("Minted {with_qty}");
        }
        if is_burn {
            return format!("Burned {with_qty}");
        }
        if method == "market-purchase-receive" {
            return format!("Bought {with_qty}");
        }
        if method == "market-sale" {
            return format!("Sold {with_qty}");
        }
        if method == "market-list" {
            return format!("Listed {with_qty}");
        }
        if spent || method == "send-token" {
            return format!("Sent {with_qty}");
        }
        return format!("Received {with_qty}");
    }

    if is_item {
        let name = item_subject_name().unwrap_or_else(|| "Collectable".into());
        if is_mint {
            return format!("Minted {name}");
        }
        if is_burn {
            return format!("Burned {name}");
        }
        if method == "market-sale" {
            return format!("Sold {name}");
        }
        if method == "market-purchase-receive" {
            return format!("Bought {name}");
        }
        if method == "market-list" {
            return format!("Listed {name}");
        }
        if method == "market-cancel" {
            return format!("Cancelled {name}");
        }
        let is_import = method.contains("import")
            || note.is_some_and(|n| {
                n.eq_ignore_ascii_case("Imported collectable")
                    || n.eq_ignore_ascii_case("Import 1Sat ordinal")
                    || n.to_ascii_lowercase().starts_with("migrate ordinal ")
            });
        if is_import {
            return format!("Imported {name}");
        }
        if is_wallet_origin(row.app_origin.as_deref()) {
            return if spent {
                format!("Sent {name}")
            } else {
                format!("Received {name}")
            };
        }
        if let Some(n) = note.filter(|n| !is_generic_title_text(n)) {
            return n.to_string();
        }
        return if spent {
            format!("Sent {name}")
        } else {
            format!("Received {name}")
        };
    }

    if method == "send-collectable" && !is_burn {
        if let Some(n) = note {
            return n.to_string();
        }
    }

    if is_wallet_origin(row.app_origin.as_deref()) {
        if let Some(recipient) = activity_recipient_label(row, meta) {
            return if is_burn {
                format!("Burned to {recipient}")
            } else if spent {
                format!("Sent to {recipient}")
            } else {
                format!("Received from {recipient}")
            };
        }
        if is_burn {
            if !is_generic_title_text(&row.title) {
                let subject = strip_leading_activity_verb(&row.title);
                return format!("Burned {subject}");
            }
            return "Burned coins".into();
        }
        return if spent {
            "Sent coins".into()
        } else {
            "Received coins".into()
        };
    }

    let app_name = activity_app_display_name(row.app_origin.as_deref().unwrap_or(""));
    if let Some(n) = note.filter(|n| !is_generic_title_text(n)) {
        return n.to_string();
    }
    if !is_generic_title_text(&row.title) {
        return row.title.trim().to_string();
    }
    if spent {
        format!("Paid {app_name}")
    } else {
        format!("From {app_name}")
    }
}

pub fn signed_amount_label(
    row: &ActivityRow,
    meta: Option<&ActivityDisplayMeta>,
    currency: DisplayCurrency,
    fiat_code: FiatCode,
    fx_rates: &FxRates,
) -> String {
    let lc_state = activity_lifecycle_state(row, meta);
    if lc_state == "invalidated" {
        return "Invalidated".into();
    }
    if is_failed(row) {
        return "Failed".into();
    }
    let method = meta
        .and_then(|m| m.method.as_deref())
        .unwrap_or(row.kind.as_str())
        .trim()
        .to_ascii_lowercase();
    let abs_sats = row.satoshis.unsigned_abs();
    let utxo_heal_done = method == "utxo-heal" && abs_sats > 0;
    if utxo_heal_done {
        let primary = if currency == DisplayCurrency::Usd {
            fx_rates
                .format_sats(abs_sats, fiat_code)
                .unwrap_or_else(|| "—".into())
        } else {
            format_bsv_significant(abs_sats, 4)
        };
        return if primary == "—" {
            primary
        } else {
            format!("+{primary}")
        };
    }
    let is_item = meta.is_some_and(|m| m.is_item);
    let is_token = meta.is_some_and(|m| m.is_token);
    if is_event_row(row, meta) {
        return event_amount_label(row, meta);
    }
    if is_token {
        let is_mint = method.contains("mint") || method.contains("issue");
        if let Some(disp) = meta.and_then(|m| m.token_amount_display.as_deref()).filter(|s| !s.trim().is_empty()) {
            let sign = if is_mint || !is_spent(row) { "+" } else { "−" };
            return format!("{sign}{disp}");
        }
        if is_mint {
            return "Minted".into();
        }
        return if is_spent(row) { "Sent".into() } else { "Received".into() };
    }
    if is_item {
        if abs_sats <= 1 {
            return "Item".into();
        }
        let sign = if is_spent(row) { "−" } else { "+" };
        if currency == DisplayCurrency::Usd {
            return fx_rates
                .format_sats(abs_sats, fiat_code)
                .map(|f| format!("{sign}{f}"))
                .unwrap_or_else(|| "—".into());
        }
        return format!("{sign}{}", format_bsv_significant(abs_sats, 4));
    }
    if abs_sats == 0 {
        if is_pending(row) {
            return "…".into();
        }
        return event_amount_label(row, meta);
    }
    let sign = if is_spent(row) { "−" } else { "+" };
    if currency == DisplayCurrency::Usd {
        return fx_rates
            .format_sats(abs_sats, fiat_code)
            .map(|f| format!("{sign}{f}"))
            .unwrap_or_else(|| "—".into());
    }
    format!("{sign}{}", format_bsv_significant(abs_sats, 4))
}

/// Time window used to fold companion BNT/IPT `Issue <label> (BNT|IPT)` and fee `Sent coins`
/// rows into their primary `Minted ...` row in the Activity feed projection.
const BNT_MINT_GROUP_WINDOW_MS: i64 = 5 * 60 * 1000;
const BNT_MINT_FEE_MAX_SATS: i64 = 5_000;

fn bnt_issue_label(row: &ActivityRow) -> Option<String> {
    let title = row.title.trim();
    let rest = title.strip_prefix("Issue ")?;
    let inner = rest
        .strip_suffix(" (BNT)")
        .or_else(|| rest.strip_suffix(" (IPT)"))?
        .trim();
    if inner.is_empty() {
        None
    } else {
        Some(inner.to_ascii_lowercase())
    }
}

fn bnt_mint_subject_lower(row: &ActivityRow, meta: Option<&ActivityDisplayMeta>) -> Option<String> {
    let rendered = activity_row_title(row, meta);
    let subject = rendered.strip_prefix("Minted ")?.trim();
    if subject.is_empty() {
        None
    } else {
        Some(subject.to_ascii_lowercase())
    }
}

fn bnt_label_matches_mint(issue_label: &str, mint_subject: &str, meta: Option<&ActivityDisplayMeta>) -> bool {
    if mint_subject.contains(issue_label) || issue_label.contains(mint_subject) {
        return true;
    }
    if let Some(m) = meta {
        for field in [m.item_name.as_deref(), m.token_symbol.as_deref()].into_iter().flatten() {
            let f = field.trim().to_ascii_lowercase();
            if !f.is_empty() && (f.contains(issue_label) || issue_label.contains(&f)) {
                return true;
            }
        }
    }
    false
}

fn is_tiny_wallet_fee_row(row: &ActivityRow, meta: Option<&ActivityDisplayMeta>) -> bool {
    row.direction == "out"
        && row.satoshis.abs() <= BNT_MINT_FEE_MAX_SATS
        && is_wallet_origin(row.app_origin.as_deref())
        && activity_row_title(row, meta) == "Sent coins"
}

/// Group BNT/IPT mint companion rows (`Issue <label> (BNT|IPT)` and adjacent tiny `Sent coins`
/// fee tx) under the primary `Minted ...` row at feed-projection time.
/// Underlying SQLite records remain untouched for accounting and tx history.
pub fn group_bnt_mint_rows<'a>(
    rows: Vec<&'a ActivityRow>,
    meta_map: &std::collections::HashMap<String, ActivityDisplayMeta>,
) -> Vec<&'a ActivityRow> {
    let mut folded = vec![false; rows.len()];
    for (i, mint_row) in rows.iter().enumerate() {
        let mint_meta = meta_map.get(&mint_row.activity_id);
        let Some(subject) = bnt_mint_subject_lower(mint_row, mint_meta) else {
            continue;
        };
        let mut matched_issue_ts: Option<i64> = None;
        for (j, cand) in rows.iter().enumerate() {
            if j == i || folded[j] {
                continue;
            }
            if cand.sort_ts_ms.abs_diff(mint_row.sort_ts_ms) > BNT_MINT_GROUP_WINDOW_MS as u64 {
                continue;
            }
            let Some(issue_label) = bnt_issue_label(cand) else {
                continue;
            };
            if bnt_label_matches_mint(&issue_label, &subject, mint_meta) {
                folded[j] = true;
                matched_issue_ts = Some(cand.sort_ts_ms);
                break;
            }
        }
        if let Some(issue_ts) = matched_issue_ts {
            let lo = mint_row.sort_ts_ms.min(issue_ts).saturating_sub(BNT_MINT_GROUP_WINDOW_MS);
            let hi = mint_row.sort_ts_ms.max(issue_ts).saturating_add(BNT_MINT_GROUP_WINDOW_MS);
            for (k, cand) in rows.iter().enumerate() {
                if k == i || folded[k] {
                    continue;
                }
                if cand.sort_ts_ms < lo || cand.sort_ts_ms > hi {
                    continue;
                }
                if is_tiny_wallet_fee_row(cand, meta_map.get(&cand.activity_id)) {
                    folded[k] = true;
                    break;
                }
            }
        }
    }
    rows.into_iter()
        .enumerate()
        .filter_map(|(i, row)| (!folded[i]).then_some(row))
        .collect()
}

/// Extract `(from_coin, to_coin)` ticker symbols for a swap/wrap Activity row, if present.
/// Used to render the overlapping two-coin facepile in both Activity renderers.
pub fn activity_swap_pair(
    row: &ActivityRow,
    meta: Option<&ActivityDisplayMeta>,
) -> Option<(String, String)> {
    const KNOWN_COINS: &[&str] = &[
        "BSV", "BTC", "LTC", "BCH", "WBCH", "DOGE", "WDOGE", "USDC", "WUSDC", "USDT", "SOL", "ETH", "USD",
    ];
    let method = meta
        .and_then(|m| m.method.as_deref())
        .unwrap_or(row.kind.as_str())
        .trim()
        .to_ascii_lowercase();
    if method == "wltc-credit" {
        return Some(("LTC".into(), "WLTC".into()));
    }
    if method == "wltc-withdraw" {
        return Some(("WLTC".into(), "LTC".into()));
    }
    if method == "wusdc-credit" {
        return Some(("USDC".into(), "WUSDC".into()));
    }
    if method == "wusdc-withdraw" {
        return Some(("WUSDC".into(), "USDC".into()));
    }
    let is_swap = method.contains("swap")
        || row.title.to_ascii_lowercase().contains("swap")
        || meta
            .and_then(|m| m.note.as_deref())
            .is_some_and(|n| n.to_ascii_lowercase().contains("swap"));
    if !is_swap {
        return None;
    }
    let candidates = [
        meta.and_then(|m| m.note.as_deref()).unwrap_or(""),
        row.title.as_str(),
    ];
    for text in candidates {
        for sep in ["→", "->", " to ", " TO ", " To ", "/"] {
            if let Some((left, right)) = text.split_once(sep) {
                let from = left
                    .split(|c: char| !c.is_ascii_alphanumeric())
                    .filter(|t| !t.is_empty() && t.bytes().any(|b| b.is_ascii_alphabetic()))
                    .next_back()
                    .unwrap_or("");
                let to = right
                    .split(|c: char| !c.is_ascii_alphanumeric())
                    .filter(|t| !t.is_empty() && t.bytes().any(|b| b.is_ascii_alphabetic()))
                    .next()
                    .unwrap_or("");
                if !from.is_empty() && !to.is_empty() && from.len() <= 8 && to.len() <= 8 {
                    let f = from.to_ascii_uppercase();
                    let t = to.to_ascii_uppercase();
                    if f != t {
                        return Some((f, t));
                    }
                }
            }
        }
    }
    // Fallback: pick first two distinct known coin symbols mentioned in note/title.
    let mut found: Vec<String> = Vec::with_capacity(2);
    for text in candidates {
        for tok in text.split(|c: char| !c.is_ascii_alphanumeric()) {
            let up = tok.to_ascii_uppercase();
            if KNOWN_COINS.contains(&up.as_str()) && !found.contains(&up) {
                found.push(up);
                if found.len() == 2 {
                    return Some((found.remove(0), found.remove(0)));
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_row(kind: &str, dir: &str, sats: i64, status: &str, title: &str, cp: Option<&str>) -> ActivityRow {
        ActivityRow {
            activity_id: "act-1".into(),
            txid: Some("aa".repeat(32)),
            kind: kind.into(),
            direction: dir.into(),
            satoshis: sats,
            status: status.into(),
            title: title.into(),
            counterparty: cp.map(ToString::to_string),
            app_origin: None,
            sort_ts_ms: 1_750_000_000_000,
        }
    }

    #[test]
    fn burn_activity_titles_never_render_as_sent() {
        // New burn-token method
        let burn_tok_meta = ActivityDisplayMeta {
            method: Some("burn-token".into()),
            is_item: true,
            is_token: true,
            token_symbol: Some("FOO".into()),
            token_amount_display: Some("11 FOO".into()),
            ..Default::default()
        };
        assert_eq!(
            activity_row_title(&mk_row("burn-token", "out", 0, "complete", "Burned 11 FOO", None), Some(&burn_tok_meta)),
            "Burned 11 FOO"
        );

        // Legacy send-token row whose counterparty is BNT_BURN_HOLDER
        let legacy_tok_meta = ActivityDisplayMeta {
            method: Some("send-token".into()),
            is_item: true,
            is_token: true,
            token_symbol: Some("FOO".into()),
            token_amount_display: Some("11 FOO".into()),
            ..Default::default()
        };
        let cp = crate::bnt_native::BNT_BURN_HOLDER;
        assert_eq!(
            activity_row_title(&mk_row("send-token", "out", 0, "complete", "Sent 11 FOO", Some(cp)), Some(&legacy_tok_meta)),
            "Burned 11 FOO"
        );

        // Wallet-origin burn without item/token metadata and with recipient label
        assert_eq!(
            activity_row_title(&mk_row("burn", "out", -100, "confirmed", "Burn 11", Some("$ash")), None),
            "Burned to $ash"
        );

        // Wallet-origin burn without recipient keeps subject instead of "Sent coins"
        assert_eq!(
            activity_row_title(&mk_row("transfer-bnt", "out", -100, "confirmed", "Burn 11", Some(cp)), None),
            "Burned 11"
        );

        // Unrelated send must remain "Sent to ..."
        assert_eq!(
            activity_row_title(&mk_row("payment", "out", -5000, "confirmed", "Sent BSV", Some("$bob")), None),
            "Sent to $bob"
        );
    }

    #[test]
    fn status_lifecycle_progresses_sent_seen_on_chain_confirmed() {
        // Freshly signed tx with queued outbox (0 attempts, no error) is Sent, not Retrying/Unconfirmed.
        let signed_row = mk_row("payment", "out", -5000, "signed", "Sent BSV", Some("$bob"));
        let fresh_outbox = ActivityDisplayMeta {
            tx_status: Some("signed".into()),
            outbox_status: Some("queued".into()),
            outbox_attempts: 0,
            ..Default::default()
        };
        assert_eq!(activity_lifecycle_state(&signed_row, Some(&fresh_outbox)), "sent");
        assert_eq!(activity_status_label(&signed_row, Some(&fresh_outbox)), "Sent");
        assert_eq!(activity_row_state_label(&signed_row, Some(&fresh_outbox)).as_deref(), Some("Sent"));

        // Broadcasting / sent / accepted / pending-with-txid all map to Sent (never Unconfirmed -> Sent).
        for st in ["broadcasting", "sending", "sent", "broadcast", "accepted", "pending"] {
            let r = mk_row("payment", "out", -5000, st, "Sent BSV", None);
            assert_eq!(activity_lifecycle_state(&r, None), "sent", "status {st}");
            assert_eq!(activity_status_label(&r, None), "Sent", "status {st}");
        }

        // Seen on chain
        let seen_row = mk_row("payment", "out", -5000, "seen", "Sent BSV", None);
        let seen_meta = ActivityDisplayMeta {
            tx_status: Some("seen".into()),
            arc_status: Some("SEEN_ON_NETWORK".into()),
            ..Default::default()
        };
        assert_eq!(activity_lifecycle_state(&seen_row, Some(&seen_meta)), "seen");
        assert_eq!(activity_status_label(&seen_row, Some(&seen_meta)), "Seen on chain");
        assert_eq!(activity_row_state_label(&seen_row, Some(&seen_meta)).as_deref(), Some("Seen on chain"));

        // Confirmed / mined returns row slot to timestamp (None) and details to Confirmed.
        let mined_row = mk_row("payment", "out", -5000, "mined", "Sent BSV", None);
        let mined_meta = ActivityDisplayMeta {
            tx_status: Some("mined".into()),
            block_height: Some(900_001),
            ..Default::default()
        };
        assert_eq!(activity_lifecycle_state(&mined_row, Some(&mined_meta)), "settled");
        assert_eq!(activity_status_label(&mined_row, Some(&mined_meta)), "Confirmed · block #900001");
        assert_eq!(activity_row_state_label(&mined_row, Some(&mined_meta)), None);
    }

    #[test]
    fn incoming_receive_and_mint_never_label_as_sent_and_progress_to_seen_and_timestamp() {
        // Incoming receives (e.g. lilb.it casino payout with green down arrow) must never say "Sent".
        for st in ["unconfirmed", "pending", "accepted", "signed", "broadcast"] {
            let incoming = mk_row("earned", "in", 22_000, st, "lilb.it casino payout", None);
            assert_eq!(activity_status_label(&incoming, None), "Unconfirmed", "incoming status {st}");
            assert_eq!(
                activity_row_state_label(&incoming, None).as_deref(),
                Some("Unconfirmed"),
                "incoming row slot {st}"
            );
        }
        // Incoming receive advances to Seen on chain on any Arcade seen status.
        for arc in ["SEEN_ON_NETWORK", "SEEN_MULTIPLE_NODES", "ACCEPTED_BY_NETWORK", "STUMP_PROCESSING"] {
            let incoming = mk_row("earned", "in", 22_000, "accepted", "lilb.it casino payout", None);
            let meta = ActivityDisplayMeta {
                tx_status: Some("accepted".into()),
                arc_status: Some(arc.into()),
                ..Default::default()
            };
            assert_eq!(activity_lifecycle_state(&incoming, Some(&meta)), "seen", "arc {arc}");
            assert_eq!(activity_status_label(&incoming, Some(&meta)), "Seen on chain", "arc {arc}");
            assert_eq!(
                activity_row_state_label(&incoming, Some(&meta)).as_deref(),
                Some("Seen on chain"),
                "arc {arc}"
            );
        }
        // Incoming receive settles to timestamp (None in row slot) once mined or IMMUTABLE.
        let incoming_imm = mk_row("earned", "in", 22_000, "seen", "lilb.it casino payout", None);
        let imm_meta = ActivityDisplayMeta {
            tx_status: Some("seen".into()),
            arc_status: Some("IMMUTABLE".into()),
            ..Default::default()
        };
        assert_eq!(activity_lifecycle_state(&incoming_imm, Some(&imm_meta)), "settled");
        assert_eq!(activity_row_state_label(&incoming_imm, Some(&imm_meta)), None);

        // Minting / issuing with negative fee sats must also not say "Sent".
        let mint = mk_row("bnt-mint", "out", -120, "accepted", "Mint item", None);
        let mint_meta = ActivityDisplayMeta {
            method: Some("bnt-mint".into()),
            tx_status: Some("accepted".into()),
            arc_status: Some("STORED".into()),
            ..Default::default()
        };
        assert_eq!(activity_status_label(&mint, Some(&mint_meta)), "Unconfirmed");
    }

    #[test]
    fn value_transfer_brc100_rows_show_currency_and_amount_not_accepted_or_created() {
        let fx = FxRates {
            usd_per_bsv: 50.0,
            ..Default::default()
        };
        let expected_in_usd = format!("+{}", fx.format_sats(2_000_000, FiatCode::Usd).unwrap());
        let expected_out_usd = format!("−{}", fx.format_sats(2_000_000, FiatCode::Usd).unwrap());

        // internalizeAction with credited sats shows amount/currency instead of "Accepted".
        let internalize_row = mk_row("internalizeAction", "in", 2_000_000, "complete", "Daily reward", None);
        let internalize_meta = ActivityDisplayMeta {
            method: Some("internalizeAction".into()),
            ..Default::default()
        };
        assert!(!is_event_row(&internalize_row, Some(&internalize_meta)));
        assert_eq!(
            signed_amount_label(&internalize_row, Some(&internalize_meta), DisplayCurrency::Usd, FiatCode::Usd, &fx),
            expected_in_usd
        );
        assert_eq!(
            signed_amount_label(&internalize_row, Some(&internalize_meta), DisplayCurrency::Bsv, FiatCode::Usd, &fx),
            "+0.02 BSV"
        );
        assert_eq!(action_mark(&internalize_row, Some(&internalize_meta)), Some("receive"));
        assert_eq!(activity_row_subtitle(&internalize_row, Some(&internalize_meta)), None);

        // createAction and signAction with non-zero sats also show amount/currency.
        let create_row = mk_row("createAction", "out", -2_000_000, "complete", "Tip jar", None);
        let create_meta = ActivityDisplayMeta {
            method: Some("createAction".into()),
            ..Default::default()
        };
        assert!(!is_event_row(&create_row, Some(&create_meta)));
        assert_eq!(
            signed_amount_label(&create_row, Some(&create_meta), DisplayCurrency::Usd, FiatCode::Usd, &fx),
            expected_out_usd
        );
        assert_eq!(action_mark(&create_row, Some(&create_meta)), Some("send"));

        let sign_row = mk_row("signAction", "out", -980, "complete", "App spend", None);
        let sign_meta = ActivityDisplayMeta {
            method: Some("signAction".into()),
            ..Default::default()
        };
        assert!(!is_event_row(&sign_row, Some(&sign_meta)));
        assert_eq!(
            signed_amount_label(&sign_row, Some(&sign_meta), DisplayCurrency::Bsv, FiatCode::Usd, &fx),
            "−980 sats"
        );

        // Zero-sat BRC-100 rows remain event actions with verb labels.
        let zero_int = mk_row("internalizeAction", "in", 0, "complete", "Accept", None);
        assert!(is_event_row(&zero_int, Some(&internalize_meta)));
        assert_eq!(
            signed_amount_label(&zero_int, Some(&internalize_meta), DisplayCurrency::Usd, FiatCode::Usd, &fx),
            "Accepted"
        );
        let zero_create = mk_row("createAction", "out", 0, "complete", "Create", None);
        assert!(is_event_row(&zero_create, Some(&create_meta)));
        assert_eq!(
            signed_amount_label(&zero_create, Some(&create_meta), DisplayCurrency::Usd, FiatCode::Usd, &fx),
            "Created"
        );

        // Pure non-transfer events with a fee stay events, even if merged with createAction.
        let list_row = mk_row("market-list", "out", -15, "complete", "Listed item", None);
        assert!(is_event_row(&list_row, Some(&create_meta)));
        assert_eq!(
            signed_amount_label(&list_row, Some(&create_meta), DisplayCurrency::Usd, FiatCode::Usd, &fx),
            "Created"
        );
        let list_only_meta = ActivityDisplayMeta {
            method: Some("market-list".into()),
            ..Default::default()
        };
        assert!(is_event_row(&list_row, Some(&list_only_meta)));
        assert_eq!(
            signed_amount_label(&list_row, Some(&list_only_meta), DisplayCurrency::Usd, FiatCode::Usd, &fx),
            "Listed"
        );

        // PaymentKindFilter::Event excludes value-transfer BRC-100 rows with non-zero sats.
        let event_filter = crate::machines::PaymentFilters {
            kind: crate::machines::PaymentKindFilter::Event,
            ..Default::default()
        };
        assert!(!event_filter.matches(&internalize_row, 1_750_000_000_000));
        assert!(!event_filter.matches(&create_row, 1_750_000_000_000));
        assert!(event_filter.matches(&zero_int, 1_750_000_000_000));
        assert!(event_filter.matches(&list_row, 1_750_000_000_000));
    }
}
