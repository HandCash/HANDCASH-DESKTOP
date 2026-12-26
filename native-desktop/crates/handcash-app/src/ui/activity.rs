// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! 1:1 port of `src/components/RecentActivity.tsx`, `src/components/PaymentFiltersPanel.tsx`,
//! and `src/components/PaymentDetailsPanel.tsx`.

use crate::icons::{
    bsv_logo_png_data_uri, ActivityIcon, AppsIcon, CancelListingIcon, CheckIcon, CollectablesIcon,
    CopyIcon, FilterIcon, FireIcon, LaunchIcon, ListingIcon, MintIcon,
    PurchaseIcon, ReceiveIcon, SendIcon, SoldIcon, WarningIcon,
};
use crate::machines::{
    DisplayCurrency, FiatCode, NavChild, NavSection, PaymentFilters, PaymentKindFilter,
    PaymentStatusFilter, PaymentTimeFilter, SettingSubpage, ToastNotice,
};
use crate::state::{
    copy_to_clipboard, format_bsv, now_ms, open_external_url, truncate_mid,
    tx_explorer_url, AccountProfileView, ActivityDisplayMeta, AppServices, FxRates, WalletSnapshot,
};
use crate::ui::artwork::ArtworkImage;
use crate::ui::primitives::LoadingSpinner;
use crate::ui::EmptyState;
use aeon_dioxus::{use_aeon_machine, use_aeon_machine_with};
use aeon_ui::button;
use dioxus::prelude::*;
use handcash_machines::pairing_code::{
    PairingCodeEvent, PairingCodeInput, PairingCodeMachine, PairingCodeState,
};
use handcash_storage::ActivityRow;
use std::collections::BTreeSet;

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

/// Canonical Aeon lifecycle state for an Activity row (mirrors TS `activityRowState.ts`).
/// Returns one of: `orphaned`, `invalidated`, `failed`, `retrying`, `seen`, `sent`, `signed`, `settled`.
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
    if matches!(status_low.as_str(), "mined" | "confirmed" | "complete" | "completed")
        || matches!(row_low.as_str(), "mined" | "confirmed" | "complete" | "completed")
        || arc_low == "MINED"
        || meta.and_then(|m| m.block_height).is_some_and(|h| h > 0)
    {
        return "settled";
    }
    let outbox_queued = meta
        .and_then(|m| m.outbox_status.as_deref())
        .is_some_and(|s| s.eq_ignore_ascii_case("queued"));
    let retrying = outbox_queued || status_low == "queued" || row_low == "queued" || row_low.contains("retry");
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
    if retrying && arc_low != "SEEN_ON_NETWORK" && status_low != "seen" {
        return "retrying";
    }
    if status_low == "seen" || row_low == "seen" || arc_low == "SEEN_ON_NETWORK" {
        return "seen";
    }
    if matches!(status_low.as_str(), "accepted" | "broadcast")
        || matches!(row_low.as_str(), "accepted" | "broadcast")
        || matches!(arc_low.as_str(), "STORED" | "ANNOUNCED_TO_NETWORK" | "SENT_TO_NETWORK")
    {
        return "sent";
    }
    if status_low == "signed" || row_low == "signed" || (is_pending(row) && row.txid.is_some()) {
        return "signed";
    }
    // Fail closed: unknown or empty status defaults to unconfirmed/pending, never Confirmed (HC-S44-01).
    "pending"
}

/// True when this transaction has a confirmed double-spend conflict (competing txid,
/// flagged double-spent inputs, or ARC `DOUBLE_SPEND_ATTEMPTED`).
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

/// Human-readable status label matching TS `settlementCopy.ts` / `activityRowState.ts`.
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
        "seen" => "Seen on network".into(),
        "sent" => {
            if is_incoming_or_mint(row, meta) {
                "Unconfirmed".into()
            } else {
                "Sent".into()
            }
        }
        "signed" => {
            if is_incoming_or_mint(row, meta) {
                "Unconfirmed".into()
            } else {
                "Signed".into()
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

/// Compact status text for the right-side state slot in the Activity list.
/// Returns `None` for confirmed/settled rows so the row keeps its timestamp.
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
    if low_reason.contains("missing inputs") || low_reason.contains("parent") {
        return Some("This transaction spent change from an earlier transaction that was rejected.".into());
    }
    Some(
        raw_reason
            .unwrap_or("The network rejected this transaction.")
            .to_string(),
    )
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

/// Formatted retry diagnostics line (`Attempts: N · Next retry ... · <error>`).
pub fn format_retry_meta_line(meta: Option<&ActivityDisplayMeta>, now_ms_val: i64) -> Option<String> {
    let m = meta?;
    let outbox_delivered = m
        .outbox_status
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case("delivered"));
    if outbox_delivered {
        return None;
    }
    let outbox_queued = m
        .outbox_status
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case("queued"));
    if !outbox_queued && m.outbox_attempts == 0 && m.outbox_last_error.is_none() {
        return None;
    }
    let mut parts = Vec::new();
    if m.outbox_attempts > 0 {
        parts.push(format!("Attempts: {}", m.outbox_attempts));
    } else {
        parts.push("Queued for first retry".to_string());
    }
    if let Some(next_at) = m.outbox_next_retry_at_ms {
        let delta_ms = next_at.saturating_sub(now_ms_val);
        if delta_ms > 1_000 {
            let secs = (delta_ms + 999) / 1_000;
            if secs >= 60 {
                parts.push(format!("Next retry in {}m {}s", secs / 60, secs % 60));
            } else {
                parts.push(format!("Next retry in {secs}s"));
            }
        } else {
            parts.push("Due now".to_string());
        }
    }
    if let Some(ref err) = m.outbox_last_error {
        let trimmed = err.trim();
        if !trimmed.is_empty() {
            parts.push(trimmed.to_string());
        }
    }
    Some(parts.join(" · "))
}

/// TS `activityActionMark` (`src/wallet/activityActionMark.ts`).
pub(crate) fn action_mark(row: &ActivityRow, meta: Option<&ActivityDisplayMeta>) -> Option<&'static str> {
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
    if named.is_none() && is_event(row) && !meta.is_some_and(|m| m.is_item) {
        return None;
    }
    if is_failed(row) {
        return Some("failed");
    }
    if named.is_some() {
        return named;
    }
    if crate::activity_display::is_burn_activity(row, meta) {
        return Some("burn");
    }
    if kind.contains("mint") {
        return Some("mint");
    }
    Some(if is_spent(row) { "send" } else { "receive" })
}

/// TS `batchCountLabel` (`src/components/activity/batchCountLabel.ts`).
fn batch_count_label(count: u32) -> String {
    if count < 1_000 {
        count.to_string()
    } else if count < 10_000 {
        format!("{:.1}k", (count as f64) / 1_000.0)
    } else {
        format!("{}k", count / 1_000)
    }
}

fn is_pending(row: &ActivityRow) -> bool {
    let s = row.status.to_ascii_lowercase();
    s.contains("pending") || s.contains("unconfirmed") || s.contains("unproven")
}

/// TS `showSending` label in `HistoryIconCluster`.
pub(crate) fn pending_mark_label(row: &ActivityRow, mark: Option<&str>) -> Option<&'static str> {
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

/// Network prefix matching TS `activityNetworkLabel(entry)` (`src/wallet/appActivity.ts`):
/// non-BSV native coin rows lead with `On <Chain>`, BSV rows return `None`.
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

/// 1:1 port of TS `RecentActivity.tsx` `withNetwork(network, detail)` subtitle logic:
/// - failure reason when failed
/// - non-wallet app origin only for event rows
/// - item app/collection for item rows
/// - `None` for normal BSV sends/receives (never repeats counterparty or note)
pub fn activity_row_subtitle(row: &ActivityRow, meta: Option<&ActivityDisplayMeta>) -> Option<String> {
    let network = activity_network_label(row, meta);
    let is_item = meta.is_some_and(|m| m.is_item);
    let event = is_event(row) && !is_item;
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

/// A wallet event (connect, approve, …) moves no money.
fn is_event(row: &ActivityRow) -> bool {
    row.satoshis == 0 && !is_spent(row)
}

pub(crate) fn action_mark_label(mark: &str) -> &'static str {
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

/// TS `HistoryActionMarkBadge` (overlay size: glyph 9px).
#[component]
pub fn HistoryActionMarkBadge(mark: String) -> Element {
    let label = action_mark_label(&mark);
    let glyph = match mark.as_str() {
        "failed" => rsx! { WarningIcon { size: 9 } },
        "list" => rsx! { ListingIcon { size: 8 } },
        "cancel" => rsx! { CancelListingIcon { size: 9 } },
        "sale" => rsx! { SoldIcon { size: 10 } },
        "purchase" => rsx! { PurchaseIcon { size: 9 } },
        "burn" => rsx! { FireIcon { size: 8 } },
        "mint" => rsx! { MintIcon { size: 8 } },
        "send" => rsx! { SendIcon { size: 7 } },
        _ => rsx! { ReceiveIcon { size: 9 } },
    };
    rsx! {
        span {
            class: "history-action-badge is-{mark}",
            aria_label: "{label}",
            title: "{label}",
            {glyph}
        }
    }
}

/// How long the Activity row verification checkmark stays visible after drawing/proving.
pub const VERIFY_CHECK_VISIBLE_MS: u64 = 1_100;

/// Compute the Activity row top-right verification mark phase (`busy`, `done`, or `None`).
/// Once the brief checkmark window expires (`check_hidden = true`), `done` clears to `None`.
pub fn verify_mark_phase(
    has_pending_label: bool,
    is_item: bool,
    row_status: &str,
    item_proven: bool,
    check_hidden: bool,
) -> Option<&'static str> {
    if has_pending_label || !is_item {
        None
    } else if row_status.to_ascii_lowercase().contains("verify") {
        Some("busy")
    } else if item_proven && !check_hidden {
        Some("done")
    } else {
        None
    }
}

/// TS `HistoryIconCluster`: subject mark plus all 4 corner subscripts:
/// - top-left: `.history-batch-count` (when `batch_count > 1`)
/// - top-right: `.history-pending-mark` (sending/burning/listing) or `.collectable-verify-mark`
/// - bottom-left: `.history-app-badge` (app-based icon subscript for BRC-100 app activity)
/// - bottom-right: `.history-action-badge` (send/receive/mint/burn/list/cancel/sale/purchase/failed)
#[component]
pub fn HistoryIconCluster(
    row: ActivityRow,
    #[props(default)] meta: Option<ActivityDisplayMeta>,
    #[props(default)] own_profile: Option<AccountProfileView>,
) -> Element {
    let _ = own_profile;
    let event = is_event(&row) && !meta.as_ref().is_some_and(|m| m.is_item);
    let mark = action_mark(&row, meta.as_ref());
    let origin = row
        .app_origin
        .clone()
        .filter(|o| !is_wallet_origin(Some(o)));
    let bsv = bsv_logo_png_data_uri();
    let pending_label = pending_mark_label(&row, mark);
    let is_item = meta.as_ref().is_some_and(|m| m.is_item);
    let is_token = meta.as_ref().is_some_and(|m| m.is_token);
    let token_badge = meta
        .as_ref()
        .and_then(|m| m.token_symbol.as_deref())
        .map(|s| s.trim().chars().take(3).collect::<String>().to_ascii_uppercase())
        .filter(|s| !s.is_empty());
    let item_image = meta.as_ref().and_then(|m| m.item_image.clone());
    let batch_count = meta.as_ref().map(|m| m.batch_count).unwrap_or(0);
    let show_stack = batch_count > 1;
    let batch_label = if show_stack {
        batch_count_label(batch_count)
    } else {
        String::new()
    };
    let stack_images: Vec<String> = meta
        .as_ref()
        .map(|m| m.stack_images.iter().take(2).cloned().collect())
        .unwrap_or_default();

    // Top-right verify mark when not already showing a pending spinner.
    // `done` is shown briefly (~1.1s) when drawn / seen on chain, then unmounted so it never stays stuck.
    let raw_verify_phase = verify_mark_phase(
        pending_label.is_some(),
        is_item,
        &row.status,
        meta.as_ref().is_some_and(|m| m.item_proven),
        false,
    );
    let mut check_hidden_for = use_signal(|| Option::<String>::None);
    let aid_for_effect = row.activity_id.clone();
    use_effect(use_reactive((&aid_for_effect, &raw_verify_phase), move |(aid, phase)| {
        match phase {
            Some("busy") => {
                if check_hidden_for.read().as_deref() == Some(aid.as_str()) {
                    check_hidden_for.set(None);
                }
            }
            Some("done") => {
                if check_hidden_for.read().as_deref() != Some(aid.as_str())
                    && tokio::runtime::Handle::try_current().is_ok()
                {
                    spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_millis(VERIFY_CHECK_VISIBLE_MS)).await;
                        check_hidden_for.set(Some(aid));
                    });
                }
            }
            _ => {}
        }
    }));
    let check_hidden = check_hidden_for.read().as_deref() == Some(row.activity_id.as_str());
    let verify_phase = verify_mark_phase(
        pending_label.is_some(),
        is_item,
        &row.status,
        meta.as_ref().is_some_and(|m| m.item_proven),
        check_hidden,
    );

    let swap_pair = crate::activity_display::activity_swap_pair(&row, meta.as_ref());
    let network_coin: Option<&'static str> = match activity_network_label(&row, meta.as_ref()) {
        Some("On Litecoin") => Some("ltc"),
        Some("On Bitcoin Cash") => Some("bch"),
        Some("On Bitcoin") => Some("btc"),
        Some("On Dogecoin") => Some("doge"),
        _ => None,
    };

    rsx! {
        div { class: "history-icon-wrap",
            if show_stack && !stack_images.is_empty() {
                span { class: "history-icon-stack", aria_hidden: true,
                    for (idx, src) in stack_images.into_iter().enumerate() {
                        span {
                            key: "stack-{idx}",
                            class: "history-icon-stack-face",
                            ArtworkImage { src, width: 28, height: 28 }
                        }
                    }
                }
            }
            div { class: "history-icon",
                if let Some((ref from_coin, ref to_coin)) = swap_pair {
                    span { class: "swap-pair-mark",
                        crate::icons::TickerCoinMark { coin: from_coin.to_ascii_lowercase(), size: 18 }
                        crate::icons::TickerCoinMark { coin: to_coin.to_ascii_lowercase(), size: 18 }
                    }
                } else if let Some(coin) = network_coin {
                    crate::icons::TickerCoinMark { coin: coin.to_string(), size: 28 }
                } else if event {
                    span { class: "history-item-thumb-icon", aria_hidden: true,
                        if origin.is_some() { AppsIcon { size: 18 } } else { ActivityIcon { size: 18 } }
                    }
                } else if is_item {
                    if let Some(src) = item_image {
                        ArtworkImage { src, class: Some("history-item-thumb".into()), width: 34, height: 34 }
                    } else if is_token {
                        span { class: "history-item-thumb-icon", aria_hidden: true,
                            if let Some(ref sym) = token_badge {
                                "{sym}"
                            } else {
                                CollectablesIcon { size: 18 }
                            }
                        }
                    } else {
                        span { class: "history-item-thumb-icon", aria_hidden: true,
                            CollectablesIcon { size: 18 }
                        }
                    }
                } else {
                    img {
                        class: "history-asset-logo",
                        src: "{bsv}",
                        "aeon-image": crate::icons::bsv_logo_image_attr(),
                        alt: "",
                        width: "32",
                        height: "32",
                        draggable: "false",
                    }
                }
            }
            if let Some(phase) = verify_phase {
                span {
                    class: "collectable-verify-mark collectable-verify-mark--{phase}",
                    aria_live: "polite",
                    aria_label: if phase == "busy" { "Verifying authenticity" } else { "Verified" },
                    title: if phase == "busy" { "Verifying authenticity" } else { "Verified" },
                    if phase == "busy" {
                        LoadingSpinner { size: "sm" }
                    } else {
                        CheckIcon { size: 10 }
                    }
                }
            }
            if let Some(label) = pending_label {
                span {
                    class: "history-pending-mark",
                    aria_live: "polite",
                    aria_label: "{label}",
                    title: "{label}",
                    LoadingSpinner { size: "sm" }
                }
            }
            if show_stack {
                span {
                    class: "history-batch-count",
                    "data-aeon-part": "batch-count",
                    "data-aeon-state": if batch_label.len() > 3 { "long" } else { "short" },
                    aria_label: "{batch_count} collectables",
                    title: "{batch_count} collectables",
                    "{batch_label}"
                }
            }
            if let Some(ref orig) = origin {
                {
                    let app_label = activity_app_display_name(orig);
                    rsx! {
                        span {
                            class: "history-app-badge",
                            aria_label: "App: {app_label}",
                            title: "{app_label}",
                            crate::ui::apps::AppAvatar {
                                origin: orig.clone(),
                                name: app_label.clone(),
                                size: "xs",
                                embedded: true,
                            }
                        }
                    }
                }
            }
            if let Some(m) = mark {
                HistoryActionMarkBadge { mark: m.to_string() }
            }
        }
    }
}

/// 1:1 port of TS `formatWhen(at)` (`src/components/RecentActivity.tsx:227-249`).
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

/// 1:1 port of TS `formatBsvSignificant(sats, maxSignificant)` (`src/wallet/session.ts:1118-1142`).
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

pub(crate) fn is_wallet_origin(origin: Option<&str>) -> bool {
    match origin.map(str::trim) {
        None | Some("") => true,
        Some(o) => o.eq_ignore_ascii_case("handcash") || o.eq_ignore_ascii_case("wallet"),
    }
}

pub(crate) fn activity_app_display_name(origin: &str) -> String {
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

/// 1:1 port of TS `eventAmountLabel(entry)` (`src/wallet/activityActionMark.ts`).
pub fn event_amount_label(row: &ActivityRow, meta: Option<&ActivityDisplayMeta>) -> String {
    if crate::activity_display::activity_swap_pair(row, meta).is_some() {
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

/// 1:1 port of TS `activityEntryTitle(entry)` (`src/wallet/appActivity.ts:2878-2995`).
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
    let event = is_event(row) && !is_item;
    let is_burn = crate::activity_display::is_burn_activity(row, meta);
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
                .map(|n| format!("Listing {n}…"))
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
            "Unconfirmed".into()
        } else {
            "Sending…".into()
        };
    }

    if pending && !spent && !event {
        if let Some(n) = item_subject_name() {
            return format!("Receiving {n}…");
        }
        return if row.txid.is_some() {
            "Unconfirmed".into()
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
    if is_event(row) && !is_item {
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
        // Composed market purchase/sale money leg: price the row from its BSV leg.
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

pub use crate::activity_display::group_bnt_mint_rows;

/// 1:1 port of `src/components/PaymentFiltersPanel.tsx`.
#[component]
pub fn PaymentFiltersPanel(mut filters: Signal<PaymentFilters>, origins: Vec<String>) -> Element {
    let cur = filters.read().clone();

    rsx! {
        aside {
            class: "payment-filters",
            "data-aeon-scope": "payment-filters",
            aria_label: "Activity filters",

            div { class: "payment-filter-row",
                span { class: "payment-filter-row-label", "Type" }
                div { class: "payment-filter-options", role: "group", aria_label: "Type",
                    for (opt, label) in [
                        (PaymentKindFilter::All, "All"),
                        (PaymentKindFilter::Spent, "Sent"),
                        (PaymentKindFilter::Earned, "Received"),
                        (PaymentKindFilter::Event, "Actions"),
                    ] {
                        button {
                            r#type: "button",
                            class: if cur.kind == opt { "payment-filter-option is-active" } else { "payment-filter-option" },
                            aria_pressed: cur.kind == opt,
                            onclick: move |_| { crate::sound::click();
                                let mut next = filters.read().clone();
                                next.kind = opt;
                                filters.set(next);
                            },
                            "{label}"
                        }
                    }
                }
            }

            div { class: "payment-filter-row",
                span { class: "payment-filter-row-label", "Status" }
                div { class: "payment-filter-options", role: "group", aria_label: "Status",
                    for (opt, label) in [
                        (PaymentStatusFilter::All, "All"),
                        (PaymentStatusFilter::Success, "Success"),
                        (PaymentStatusFilter::Unconfirmed, "Unconfirmed"),
                        (PaymentStatusFilter::Failed, "Failed"),
                    ] {
                        button {
                            r#type: "button",
                            class: if cur.status == opt { "payment-filter-option is-active" } else { "payment-filter-option" },
                            aria_pressed: cur.status == opt,
                            onclick: move |_| { crate::sound::click();
                                let mut next = filters.read().clone();
                                next.status = opt;
                                filters.set(next);
                            },
                            "{label}"
                        }
                    }
                }
            }

            if !origins.is_empty() {
                div { class: "payment-filter-row",
                    span { class: "payment-filter-row-label", "App" }
                    div { class: "payment-filter-options", role: "group", aria_label: "App",
                        button {
                            r#type: "button",
                            class: if cur.origin.is_none() { "payment-filter-option is-active" } else { "payment-filter-option" },
                            aria_pressed: cur.origin.is_none(),
                            onclick: move |_| { crate::sound::click();
                                let mut next = filters.read().clone();
                                next.origin = None;
                                filters.set(next);
                            },
                            "All"
                        }
                        for origin in origins.iter() {
                            {
                                let orig = origin.clone();
                                let orig_click = origin.clone();
                                let active = cur.origin.as_deref() == Some(orig.as_str());
                                let label = if orig == "wallet" { "HandCash".to_string() } else { orig.clone() };
                                rsx! {
                                    button {
                                        key: "{orig}",
                                        r#type: "button",
                                        class: if active { "payment-filter-option is-active" } else { "payment-filter-option" },
                                        aria_pressed: active,
                                        onclick: move |_| { crate::sound::click();
                                            let mut next = filters.read().clone();
                                            next.origin = Some(orig_click.clone());
                                            filters.set(next);
                                        },
                                        "{label}"
                                    }
                                }
                            }
                        }
                    }
                }
            }

            div { class: "payment-filter-row",
                span { class: "payment-filter-row-label", "When" }
                div { class: "payment-filter-options", role: "group", aria_label: "When",
                    for (opt, label) in [
                        (PaymentTimeFilter::All, "Any time"),
                        (PaymentTimeFilter::H24, "24h"),
                        (PaymentTimeFilter::D7, "7d"),
                        (PaymentTimeFilter::D30, "30d"),
                    ] {
                        button {
                            r#type: "button",
                            class: if cur.time == opt { "payment-filter-option is-active" } else { "payment-filter-option" },
                            aria_pressed: cur.time == opt,
                            onclick: move |_| { crate::sound::click();
                                let mut next = filters.read().clone();
                                next.time = opt;
                                filters.set(next);
                            },
                            "{label}"
                        }
                    }
                }
            }
        }
    }
}

/// 1:1 port of `src/components/RecentActivity.tsx` (`ActivityFeed`, `RecentActivityPanel`, `TransactionsPanel`).
#[component]
pub fn ActivityFeed(
    snap: WalletSnapshot,
    title: String,
    embedded: bool,
    show_view_all: bool,
    #[props(default = false)] show_filters: bool,
    #[props(default)] filters_open_ext: Option<Signal<bool>>,
    #[props(default)] filters_ext: Option<Signal<PaymentFilters>>,
    currency: DisplayCurrency,
    fiat_code: FiatCode,
    fx_rates: FxRates,
    mut nav_section: Signal<NavSection>,
    mut nav_child: Signal<Option<NavChild>>,
) -> Element {
    #[derive(Clone, Copy)]
    struct LocalActivityUi {
        filters_open: bool,
        visible_limit: usize,
    }
    let mut local_ui = use_signal(|| LocalActivityUi {
        filters_open: false,
        visible_limit: 30,
    });
    let local_filters = use_signal(PaymentFilters::default);
    let load_more_chart = use_aeon_machine::<handcash_machines::async_action::AsyncActionMachine>();
    let is_loading_more = matches!(load_more_chart.state(), handcash_machines::async_action::AsyncActionState::Busy);
    let services_ctx = try_use_context::<std::sync::Arc<AppServices>>();
    let mut filters = filters_ext.unwrap_or(local_filters);
    let is_filters_open = filters_open_ext
        .map(|s| *s.read())
        .unwrap_or_else(|| local_ui.read().filters_open);

    let now = now_ms();
    let cur_filters = filters.read().clone();
    let active_filter_count = cur_filters.active_count();
    let cur_visible_limit = local_ui.read().visible_limit;
    let limit = if show_view_all { 15 } else { cur_visible_limit };
    let has_more_older = !show_view_all && snap.activity_next_cursor.is_some();

    let origins: Vec<String> = {
        let mut set = BTreeSet::new();
        for row in snap.activity.iter() {
            set.insert(row.app_origin.clone().unwrap_or_else(|| "wallet".into()));
        }
        set.into_iter().collect()
    };

    let all_filtered: Vec<&ActivityRow> = group_bnt_mint_rows(
        snap.activity
            .iter()
            .filter(|r| !show_filters || cur_filters.matches(r, now))
            .collect(),
        &snap.activity_meta,
    );
    let hidden_loaded_count = all_filtered.len().saturating_sub(limit);
    let filtered_rows: Vec<&ActivityRow> = all_filtered.into_iter().take(limit).collect();

    let body = rsx! {
        if show_filters && is_filters_open {
            PaymentFiltersPanel { filters, origins }
        }
        if filtered_rows.is_empty() && snap.migration_jobs.is_empty() {
            if show_filters && active_filter_count > 0 {
                EmptyState {
                    icon: Some(rsx! { FilterIcon { size: 28 } }),
                    title: "No matching activity",
                    body: Some("Try clearing one of your active filters.".into()),
                    action: Some(rsx! {
                        button::Root {
                            variant: button::ButtonVariant::Ghost,
                            class: "btn btn-ghost",
                            onclick: move |_| { crate::sound::click(); filters.set(PaymentFilters::default()) },
                            button::Label { "Clear filters" }
                        }
                    }),
                }
            } else {
                EmptyState {
                    icon: Some(rsx! { ActivityIcon { size: 28 } }),
                    title: "No activity yet",
                    body: Some("Sends, receives, connections, and other wallet actions show up here.".into()),
                }
            }
        } else {
            ul { class: "history-list",
                for job in snap.migration_jobs.iter() {
                    {
                        let face: &'static str = match job.phase.as_str() {
                            "running" => "running",
                            "waiting" => "waiting",
                            "paused" => "paused",
                            "done" => "done",
                            _ => "error",
                        };
                        let count = match job.phase.as_str() {
                            "done" => Some("Done".to_string()),
                            "paused" => Some("Paused".to_string()),
                            "error" => Some("Retry".to_string()),
                            _ if job.total_items > 0 => Some(format!("{}/{}", job.swept_items, job.total_items)),
                            _ => job.percent.map(|p| format!("{p}%")),
                        };
                        let (progress_value, progress_max) = if let Some(p) = job.percent {
                            (Some(p as u64), Some(100u64))
                        } else if job.total_items > 0 {
                            (Some(job.swept_items as u64), Some(job.total_items as u64))
                        } else {
                            (None, None)
                        };
                        let sid_open = job.source_id.clone();
                        let sid_pause = job.source_id.clone();
                        let sid_dismiss = job.source_id.clone();
                        let is_live = face == "running" || face == "waiting";
                        let svc_pause = services_ctx.clone();
                        let svc_dismiss = services_ctx.clone();
                        let view = WalletJobView {
                            id: job.id.clone(),
                            kind: "legacy-import",
                            face,
                            title: job.title.clone(),
                            count,
                            detail: Some(job.detail.clone()),
                            progress_value,
                            progress_max,
                        };
                        rsx! {
                            WalletJobRow {
                                key: "{job.id}",
                                job: view,
                                on_open: Some(EventHandler::new(move |_| {
                                    crate::legacy_import::request_imported_source(sid_open.clone());
                                    nav_section.set(NavSection::Settings);
                                    nav_child.set(Some(NavChild::Setting(SettingSubpage::Import)));
                                })),
                                on_pause: is_live.then(|| EventHandler::new(move |_| {
                                    if let Some(ref svc) = svc_pause {
                                        svc.pause_legacy_item_import(&sid_pause);
                                    }
                                })),
                                on_dismiss: (!is_live).then(|| EventHandler::new(move |_| {
                                    if let Some(ref svc) = svc_dismiss {
                                        svc.dismiss_legacy_migration_job(&sid_dismiss);
                                    }
                                })),
                            }
                        }
                    }
                }
                for row in filtered_rows.iter() {
                    {
                        let aid = row.activity_id.clone();
                        let failed = is_failed(row);
                        let row_meta = snap.activity_meta.get(&row.activity_id).cloned();
                        let lc_state = activity_lifecycle_state(row, row_meta.as_ref());
                        let display_title = activity_row_title(row, row_meta.as_ref());
                        let amount_str = signed_amount_label(row, row_meta.as_ref(), currency, fiat_code, &fx_rates);
                        let right_sub: Option<String> = activity_row_state_label(row, row_meta.as_ref())
                            .or_else(|| {
                                let w = format_activity_when(row.sort_ts_ms, now);
                                if w != "—" { Some(w) } else { None }
                            });
                        let subtitle: Option<String> = activity_row_subtitle(row, row_meta.as_ref());
                        let row_clone = (*row).clone();
                        let own_prof = snap.own_profile.clone();
                        let is_item_row = row_meta.as_ref().is_some_and(|m| m.is_item);
                        let has_money_leg = is_item_row && row.satoshis.unsigned_abs() > 1 && !row_meta.as_ref().is_some_and(|m| m.is_token);
                        let is_item_or_zero = !has_money_leg
                            && (failed
                                || lc_state == "invalidated"
                                || row.satoshis.unsigned_abs() <= 1
                                || (is_item_row && !row_meta.as_ref().is_some_and(|m| m.is_token)));
                        rsx! {
                            li {
                                key: "{row.activity_id}",
                                "data-aeon-scope": "activity-row",
                                "data-aeon-state": "{lc_state}",
                                "data-activity-failed": if failed || lc_state == "invalidated" { Some("") } else { None },
                                button {
                                    r#type: "button",
                                    class: if failed || lc_state == "invalidated" { "history-row history-row-btn is-failed" } else { "history-row history-row-btn" },
                                    onclick: move |_| { crate::sound::click();
                                        nav_child.set(Some(NavChild::PaymentDetails(aid.clone())));
                                    },
                                    HistoryIconCluster { row: row_clone, meta: row_meta, own_profile: own_prof }
                                    div { class: "history-body history-progress-body",
                                        strong { class: "history-title",
                                            crate::ui::primitives::TextOverflowCarousel {
                                                label: display_title,
                                                class: "history-title-text".to_string(),
                                                max_fit_chars: 28,
                                            }
                                        }
                                        if let Some(ref sub) = subtitle {
                                            span { class: "history-when", title: "{sub}",
                                                crate::ui::primitives::TextOverflowCarousel {
                                                    label: sub.clone(),
                                                    class: "history-when-text".to_string(),
                                                    max_fit_chars: 32,
                                                }
                                            }
                                        }
                                    }
                                    div { class: "history-amount-block",
                                        if !amount_str.is_empty() {
                                            span {
                                                class: if is_item_or_zero {
                                                    "history-amount history-amount-item"
                                                } else {
                                                    "history-amount"
                                                },
                                                "{amount_str}"
                                            }
                                        }
                                        if let Some(ref rs) = right_sub {
                                            span { class: "history-when", "data-aeon-part": "row-state",
                                                "{rs}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if show_view_all {
                    li { class: "history-view-all-row",
                        button {
                            r#type: "button",
                            class: "history-view-all",
                            onclick: move |_| { crate::sound::click();
                                nav_section.set(NavSection::Activity);
                                nav_child.set(None);
                            },
                            "View full activity"
                        }
                    }
                } else if hidden_loaded_count > 0 {
                    li { class: "history-view-all-row",
                        button {
                            r#type: "button",
                            class: "history-view-all",
                            onclick: move |_| { crate::sound::click();
                                local_ui.write().visible_limit = cur_visible_limit.saturating_add(30);
                            },
                            "Show more activity ({hidden_loaded_count} more)"
                        }
                    }
                } else if has_more_older {
                    if let Some(svc_more) = services_ctx.clone() {
                        li { class: "history-view-all-row",
                            button {
                                r#type: "button",
                                class: "history-view-all",
                                disabled: is_loading_more,
                                onclick: move |_| { crate::sound::click();
                                    if matches!(load_more_chart.state(), handcash_machines::async_action::AsyncActionState::Busy) { return; }
                                    local_ui.write().visible_limit = cur_visible_limit.saturating_add(30);
                                    load_more_chart.send(handcash_machines::async_action::AsyncActionEvent::Start { action: "load-more".into() });
                                    let svc = svc_more.clone();
                                    spawn(async move {
                                        let _ = tokio::task::spawn_blocking(move || svc.load_more_activity()).await;
                                        load_more_chart.send(handcash_machines::async_action::AsyncActionEvent::Succeed);
                                    });
                                },
                                if is_loading_more {
                                    "Loading older activity…"
                                } else {
                                    "Load older activity ({snap.activity.len()} of {snap.activity_total})"
                                }
                            }
                        }
                    }
                }
            }
        }
    };

    let head = rsx! {
        div { class: "connected-panel-head",
            h2 { "{title}" }
            if show_filters {
                if embedded {
                    crate::ui::primitives::TitlebarActions {
                        section: crate::machines::NavSection::Activity,
                        class: "connected-panel-head-actions",
                        button {
                            r#type: "button",
                            class: if is_filters_open || active_filter_count > 0 {
                                "wallet-nav-chrome-btn activity-filter-btn is-active"
                            } else {
                                "wallet-nav-chrome-btn activity-filter-btn"
                            },
                            aria_label: if active_filter_count > 0 {
                                format!("Filter activity ({active_filter_count} active)")
                            } else {
                                "Filter activity".into()
                            },
                            aria_expanded: is_filters_open,
                            title: if active_filter_count > 0 {
                                format!("Filters ({active_filter_count})")
                            } else {
                                "Filters".into()
                            },
                            "data-active": if is_filters_open || active_filter_count > 0 { Some("true") } else { None },
                            onclick: move |_| { crate::sound::click();
                                if let Some(mut ext) = filters_open_ext {
                                    let next = !*ext.read();
                                    ext.set(next);
                                } else {
                                    let next = !local_ui.read().filters_open;
                                    local_ui.write().filters_open = next;
                                }
                            },
                            FilterIcon { size: 16 }
                            if active_filter_count > 0 {
                                span { class: "wallet-nav-action-badge", "{active_filter_count}" }
                            }
                        }
                    }
                } else {
                    button {
                        r#type: "button",
                        class: if is_filters_open || active_filter_count > 0 {
                            "btn btn-ghost payment-filter-toggle is-active"
                        } else {
                            "btn btn-ghost payment-filter-toggle"
                        },
                        aria_expanded: is_filters_open,
                        onclick: move |_| { crate::sound::click();
                            if let Some(mut ext) = filters_open_ext {
                                let next = !*ext.read();
                                ext.set(next);
                            } else {
                                let next = !local_ui.read().filters_open;
                                local_ui.write().filters_open = next;
                            }
                        },
                        FilterIcon { size: 15 }
                        if active_filter_count > 0 {
                            span { "Filters ({active_filter_count})" }
                        } else {
                            span { "Filters" }
                        }
                    }
                }
            }
        }
    };

    let has_rows = !filtered_rows.is_empty() || !snap.migration_jobs.is_empty();

    if embedded {
        rsx! {
            div {
                class: "history-embedded history-with-filters",
                "data-aeon-scope": "activity-feed",
                {head}
                {body}
                if has_rows {
                    div { class: "history-bottom-fade", "aria-hidden": "true" }
                }
            }
        }
    } else {
        rsx! {
            section {
                class: "history-panel panel",
                "data-aeon-scope": "recent-activity",
                {head}
                {body}
                if has_rows {
                    div { class: "history-bottom-fade", "aria-hidden": "true" }
                }
            }
        }
    }
}

/// 1:1 port of `src/components/PaymentDetailsPanel.tsx`.
#[component]
pub fn PaymentDetailsPanel(
    entry_id: String,
    chain: String,
    snap: WalletSnapshot,
    currency: DisplayCurrency,
    fiat_code: FiatCode,
    fx_rates: FxRates,
    mut toast: Signal<Option<ToastNotice>>,
    #[props(default)] nav_child: Option<Signal<Option<NavChild>>>,
) -> Element {
    let Some(row) = snap
        .activity
        .iter()
        .find(|r| r.activity_id == entry_id)
        .cloned()
    else {
        return rsx! {
            p { class: "connected-empty-line", "Transaction not found" }
        };
    };

    let meta = snap.activity_meta.get(&row.activity_id).cloned();
    let spent = is_spent(&row);
    let failed = is_failed(&row);
    let abs_sats = row.satoshis.unsigned_abs();
    let is_item = meta.as_ref().is_some_and(|m| m.is_item);
    let is_token = meta.as_ref().is_some_and(|m| m.is_token);
    let batch_count = meta.as_ref().map(|m| m.batch_count).unwrap_or(0);

    let resolve_held_nav = |op: Option<&str>,
                            orig: Option<&str>,
                            tok_id: Option<&str>,
                            sym_hint: Option<&str>,
                            txid_hint: Option<&str>| -> Option<(NavChild, String)> {
        let norm = |s: &str| s.trim().to_ascii_lowercase().replace('.', "_");
        let op_k = op.map(norm).filter(|s| !s.is_empty());
        let orig_k = orig.map(norm).filter(|s| !s.is_empty());
        let tok_k = tok_id.map(norm).filter(|s| !s.is_empty());
        let tx_k = txid_hint
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| t.len() == 64);

        // 1. Check held 1Sat collectables by outpoint, origin, or txid prefix.
        if let Some(it) = snap.items.iter().find(|it| {
            let it_op = norm(&it.outpoint);
            let it_orig = norm(&it.origin_outpoint);
            op_k.as_deref() == Some(it_op.as_str())
                || orig_k.as_deref() == Some(it_orig.as_str())
                || op_k.as_deref() == Some(it_orig.as_str())
                || orig_k.as_deref() == Some(it_op.as_str())
                || tx_k.as_deref().is_some_and(|tx| {
                    it_op.starts_with(tx) || it_orig.starts_with(tx)
                })
        }) {
            let lbl = if it.name.trim().is_empty() {
                "Item".to_string()
            } else {
                it.name.clone()
            };
            return Some((NavChild::CollectableDetails(it.outpoint.clone()), lbl));
        }

        // 2. Check held BNT/IPT NFTs and tokens by asset_id, deploy, txid prefix, or symbol.
        if let Some(asset) = snap.bnt_assets.iter().find(|a| {
            let aid = norm(&a.asset_id);
            let dep = norm(&a.deploy);
            tok_k.as_deref() == Some(aid.as_str())
                || op_k.as_deref() == Some(aid.as_str())
                || orig_k.as_deref() == Some(aid.as_str())
                || op_k.as_deref() == Some(dep.as_str())
                || orig_k.as_deref() == Some(dep.as_str())
                || tx_k.as_deref().is_some_and(|tx| dep.starts_with(tx) || aid.starts_with(tx))
                || sym_hint.is_some_and(|s| {
                    a.sym.as_deref().is_some_and(|x| x.eq_ignore_ascii_case(s))
                        || a.name.as_deref().is_some_and(|x| x.eq_ignore_ascii_case(s))
                })
        }) {
            let lbl = asset
                .name
                .clone()
                .or_else(|| asset.sym.clone())
                .unwrap_or_else(|| "Asset".to_string());
            return Some((NavChild::BntAssetDetails(asset.asset_id.clone()), lbl));
        }
        None
    };
    let primary_held_target = resolve_held_nav(
        meta.as_ref().and_then(|m| m.item_outpoint.as_deref()),
        meta.as_ref().and_then(|m| m.item_origin.as_deref()),
        meta.as_ref().and_then(|m| m.token_id.as_deref()),
        meta.as_ref()
            .and_then(|m| m.token_symbol.as_deref().or(m.item_name.as_deref())),
        row.txid.as_deref(),
    );

    let (primary, secondary) = if is_token {
        let sign = if spent { "−" } else { "+" };
        let p = meta
            .as_ref()
            .and_then(|m| m.token_amount_display.as_deref())
            .map(|d| format!("{sign}{d}"))
            .unwrap_or_else(|| row.title.clone());
        let sym = meta
            .as_ref()
            .and_then(|m| m.token_symbol.as_deref())
            .unwrap_or("Token");
        let verb = if meta.as_ref().and_then(|m| m.method.as_deref()).is_some_and(|m| m.contains("mint")) {
            "Minted"
        } else if spent {
            "Sent"
        } else {
            "Received"
        };
        let s = if abs_sats > 1 {
            format!("{verb} · {sym} · {abs_sats} sats")
        } else {
            format!("{verb} · {sym}")
        };
        (p, s)
    } else if is_item {
        let p = if batch_count > 1 {
            row.title.clone()
        } else {
            meta.as_ref()
                .and_then(|m| m.item_name.clone())
                .unwrap_or_else(|| row.title.clone())
        };
        let base_sub = meta
            .as_ref()
            .and_then(|m| m.item_app.clone())
            .unwrap_or_else(|| {
                if batch_count > 1 {
                    format!("{batch_count} 1Sat collectables")
                } else {
                    "1Sat collectable".into()
                }
            });
        let s = if abs_sats > 1 {
            format!("{base_sub} · {} ({abs_sats} sats)", format_bsv(abs_sats))
        } else {
            base_sub
        };
        (p, s)
    } else {
        let p = if abs_sats == 0 {
            row.kind.clone()
        } else if currency == DisplayCurrency::Usd {
            if let Some(fiat) = fx_rates.format_sats(abs_sats, fiat_code) {
                if spent { format!("−{fiat}") } else { format!("+{fiat}") }
            } else if spent {
                format!("−{}", format_bsv(abs_sats))
            } else {
                format!("+{}", format_bsv(abs_sats))
            }
        } else if spent {
            format!("−{}", format_bsv(abs_sats))
        } else {
            format!("+{}", format_bsv(abs_sats))
        };
        let s = if abs_sats == 0 {
            String::new()
        } else if currency == DisplayCurrency::Usd {
            format!("{} · {abs_sats} sats", format_bsv(abs_sats))
        } else {
            fx_rates
                .format_sats(abs_sats, fiat_code)
                .map(|f| format!("{f} · {abs_sats} sats"))
                .unwrap_or_else(|| format!("{abs_sats} sats"))
        };
        (p, s)
    };
    let when_str = format_activity_when(row.sort_ts_ms, now_ms());
    let detail_title = activity_row_title(&row, meta.as_ref());
    let lc_state = activity_lifecycle_state(&row, meta.as_ref());
    let is_double_spent = activity_is_double_spent(&row, meta.as_ref());
    let status_label = activity_status_label(&row, meta.as_ref());
    let invalidation_reason = activity_invalidation_reason(&row, meta.as_ref());
    let retry_meta_line = if matches!(lc_state, "settled" | "seen") {
        None
    } else {
        format_retry_meta_line(meta.as_ref(), now_ms())
    };
    let conflict_txid = meta.as_ref().and_then(|m| m.conflict_txid.clone());
    let conflict_explorer_url = conflict_txid
        .as_ref()
        .filter(|t| t.len() == 64 && t.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(|t| tx_explorer_url(t, &chain));
    let double_spent_outpoints = meta
        .as_ref()
        .map(|m| m.double_spent_outpoints.clone())
        .unwrap_or_default();
    let can_rebroadcast = activity_can_rebroadcast(&row, meta.as_ref());
    let can_cpfp = crate::activity_display::activity_can_cpfp(&row, meta.as_ref());
    let can_clear = failed || matches!(lc_state, "invalidated" | "failed");
    let show_attempt_banner = matches!(lc_state, "invalidated" | "failed" | "retrying" | "orphaned")
        || can_cpfp
        || can_rebroadcast
        || retry_meta_line.is_some();
    let services_ctx = try_use_context::<std::sync::Arc<AppServices>>();
    let action_chart = use_aeon_machine::<handcash_machines::async_action::AsyncActionMachine>();
    let action_busy = matches!(
        action_chart.state(),
        handcash_machines::async_action::AsyncActionState::Busy
    );
    let explorer_url = row
        .txid
        .as_ref()
        .filter(|t| t.len() == 64 && t.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(|t| tx_explorer_url(t, &chain));
    let network_label = if chain == "test" {
        "Bitcoin SV Testnet"
    } else {
        "Bitcoin SV Mainnet"
    };

    rsx! {
        div {
            class: "nav-child-panel payment-details",
            style: "display:flex;flex-direction:column;align-items:stretch;width:100%;max-width:100%;min-width:0;box-sizing:border-box;overflow-x:hidden;overflow-y:auto;",
            "data-aeon-scope": "payment-details",
            "data-aeon-state": "{lc_state}",

            div { class: "payment-details-hero",
                HistoryIconCluster {
                    row: row.clone(),
                    meta: snap.activity_meta.get(&row.activity_id).cloned(),
                    own_profile: snap.own_profile.clone(),
                }
                div { class: "payment-details-copy",
                    style: "display:flex;flex-direction:column;flex:1;min-width:0;gap:2px;",
                    div { class: "payment-details-title-row",
                        strong { class: "payment-details-title", "{detail_title}" }
                        if let (Some((target, _)), Some(mut nav_sig)) = (primary_held_target.clone(), nav_child) {
                            button {
                                r#type: "button",
                                class: "payment-details-woc",
                                "data-aeon-part": "open-tx-item",
                                onclick: move |_| { crate::sound::click(); nav_sig.set(Some(target.clone())) },
                                CollectablesIcon { size: 14 }
                                span { if is_token { "View asset" } else { "View item" } }
                            }
                        }
                        if let Some(ref url) = explorer_url {
                            {
                                let url_open = url.clone();
                                let svc_open = try_use_context::<std::sync::Arc<AppServices>>();
                                rsx! {
                                    button {
                                        r#type: "button",
                                        class: "payment-details-woc",
                                        onclick: move |_| { crate::sound::click();
                                            let res = if let Some(ref svc) = svc_open {
                                                crate::ui::app_browser::open_url_with_preference(
                                                    svc,
                                                    &url_open,
                                                    Some("WhatsOnChain"),
                                                    nav_child,
                                                )
                                            } else {
                                                open_external_url(&url_open)
                                            };
                                            if let Err(e) = res {
                                                toast.set(Some(ToastNotice {
                                                    title: "Open explorer".into(),
                                                    body: Some(e),
                                                    tone: "error",
                                                }));
                                            }
                                        },
                                        LaunchIcon { size: 14 }
                                        span { "Open in WhatsOnChain" }
                                    }
                                }
                            }
                        }
                    }
                    p { class: "history-when", "{status_label} · {when_str}" }
                }
            }

            div { class: "payment-details-amount",
                style: "display:flex;flex-direction:column;gap:4px;flex-shrink:0;min-width:0;max-width:100%;box-sizing:border-box;",
                strong { "{primary}" }
                if !secondary.is_empty() {
                    span { class: "payment-details-secondary", "{secondary}" }
                }
            }

            if show_attempt_banner {
                div {
                    class: "payment-attempt-actions",
                    style: "margin-bottom:16px;min-width:0;max-width:100%;box-sizing:border-box;",
                    "data-aeon-state": "{lc_state}",
                    if is_double_spent {
                        strong { "Double-spent — conflicting inputs flagged" }
                    }
                    if let Some(ref inv) = invalidation_reason {
                        p { style: "overflow-wrap:anywhere;", "{inv}" }
                    } else if lc_state == "retrying" {
                        p { "HandCash is retrying broadcast automatically in the background. You can also retry right now via another node." }
                    } else if lc_state == "orphaned" {
                        p { "This transaction was orphaned by a chain reorganization. HandCash is watching for re-inclusion." }
                    } else if failed {
                        p { "This transaction did not reach the network." }
                    }
                    if let Some(ref retry_line) = retry_meta_line {
                        p {
                            class: "payment-attempt-meta-line",
                            style: "overflow-wrap:anywhere;",
                            "{retry_line}"
                        }
                    }
                    if can_cpfp || can_rebroadcast || conflict_explorer_url.is_some() || can_clear {
                        div { class: "payment-attempt-buttons",
                            if can_cpfp {
                                if let (Some(txid_cpfp), Some(svc_cpfp)) = (row.txid.clone(), services_ctx.clone()) {
                                    button::Root {
                                        variant: button::ButtonVariant::Solid,
                                        class: "btn btn-primary",
                                        disabled: action_busy,
                                        onclick: move |_| { crate::sound::click();
                                            if matches!(action_chart.state(), handcash_machines::async_action::AsyncActionState::Busy) { return; }
                                            action_chart.send(handcash_machines::async_action::AsyncActionEvent::Start { action: "cpfp".into() });
                                            let svc = svc_cpfp.clone();
                                            let tx = txid_cpfp.clone();
                                            spawn(async move {
                                                let res = tokio::task::spawn_blocking(move || svc.cpfp_tx_now(&tx)).await;
                                                match res {
                                                    Ok(Ok(handcash_engine::CpfpResult::Broadcasted { child_txid, child_fee_sats, package_sat_per_kb, delivery, .. })) => {
                                                        action_chart.send(handcash_machines::async_action::AsyncActionEvent::Succeed);
                                                        let short = if child_txid.len() > 16 { format!("{}…{}", &child_txid[..8], &child_txid[child_txid.len() - 6..]) } else { child_txid };
                                                        let detail = match delivery {
                                                            handcash_engine::SendDeliveryState::Accepted { provider, .. } => format!("Child {short} accepted via {provider} ({child_fee_sats} sat fee, ~{package_sat_per_kb} sat/kB combined)."),
                                                            handcash_engine::SendDeliveryState::QueuedForRetry { reason } => format!("Child {short} queued ({child_fee_sats} sat fee, ~{package_sat_per_kb} sat/kB combined): {reason}"),
                                                            handcash_engine::SendDeliveryState::Rejected { reason, .. } => format!("Child {short} rejected: {reason}"),
                                                            handcash_engine::SendDeliveryState::NotBroadcast => format!("Child {short} created ({child_fee_sats} sat fee)."),
                                                        };
                                                        toast.set(Some(ToastNotice {
                                                            title: "CPFP fee bump submitted".into(),
                                                            body: Some(detail),
                                                            tone: "success",
                                                        }));
                                                    }
                                                    Ok(Ok(handcash_engine::CpfpResult::Unavailable { reason, .. })) => {
                                                        action_chart.send(handcash_machines::async_action::AsyncActionEvent::Fail { error: reason.clone() });
                                                        toast.set(Some(ToastNotice {
                                                            title: "CPFP unavailable".into(),
                                                            body: Some(reason),
                                                            tone: "error",
                                                        }));
                                                    }
                                                    Ok(Err(e)) => {
                                                        action_chart.send(handcash_machines::async_action::AsyncActionEvent::Fail { error: e.clone() });
                                                        toast.set(Some(ToastNotice {
                                                            title: "CPFP failed".into(),
                                                            body: Some(e),
                                                            tone: "error",
                                                        }));
                                                    }
                                                    Err(e) => {
                                                        action_chart.send(handcash_machines::async_action::AsyncActionEvent::Fail { error: e.to_string() });
                                                    }
                                                }
                                            });
                                        },
                                        button::Label { "Speed up (CPFP)" }
                                    }
                                }
                            }
                            if can_rebroadcast {
                                if let (Some(txid_retry), Some(svc_retry)) = (row.txid.clone(), services_ctx.clone()) {
                                    button::Root {
                                        variant: button::ButtonVariant::Solid,
                                        class: "btn btn-primary",
                                        disabled: action_busy,
                                        onclick: move |_| { crate::sound::click();
                                            if matches!(action_chart.state(), handcash_machines::async_action::AsyncActionState::Busy) { return; }
                                            action_chart.send(handcash_machines::async_action::AsyncActionEvent::Start { action: "rebroadcast".into() });
                                            let svc = svc_retry.clone();
                                            let tx = txid_retry.clone();
                                            spawn(async move {
                                                let res = tokio::task::spawn_blocking(move || svc.rebroadcast_tx_now(&tx)).await;
                                                match res {
                                                    Ok(Ok(handcash_engine::RebroadcastResult::Accepted { provider, .. })) => {
                                                        action_chart.send(handcash_machines::async_action::AsyncActionEvent::Succeed);
                                                        toast.set(Some(ToastNotice {
                                                            title: "Broadcast accepted".into(),
                                                            body: Some(format!("Submitted via {provider}.")),
                                                            tone: "success",
                                                        }));
                                                    }
                                                    Ok(Ok(handcash_engine::RebroadcastResult::Queued { last_error, .. })) => {
                                                        action_chart.send(handcash_machines::async_action::AsyncActionEvent::Succeed);
                                                        toast.set(Some(ToastNotice {
                                                            title: "Broadcast queued".into(),
                                                            body: last_error.or_else(|| Some("Will retry automatically.".into())),
                                                            tone: "info",
                                                        }));
                                                    }
                                                    Ok(Ok(handcash_engine::RebroadcastResult::Rejected { reason, .. })) => {
                                                        action_chart.send(handcash_machines::async_action::AsyncActionEvent::Fail { error: reason.clone() });
                                                        toast.set(Some(ToastNotice {
                                                            title: "Broadcast rejected".into(),
                                                            body: Some(reason),
                                                            tone: "error",
                                                        }));
                                                    }
                                                    Ok(Ok(handcash_engine::RebroadcastResult::Unavailable { reason, .. })) => {
                                                        action_chart.send(handcash_machines::async_action::AsyncActionEvent::Fail { error: reason.clone() });
                                                        toast.set(Some(ToastNotice {
                                                            title: "Cannot rebroadcast".into(),
                                                            body: Some(reason),
                                                            tone: "error",
                                                        }));
                                                    }
                                                    Ok(Err(e)) => {
                                                        action_chart.send(handcash_machines::async_action::AsyncActionEvent::Fail { error: e.clone() });
                                                        toast.set(Some(ToastNotice {
                                                            title: "Retry failed".into(),
                                                            body: Some(e),
                                                            tone: "error",
                                                        }));
                                                    }
                                                    Err(e) => {
                                                        action_chart.send(handcash_machines::async_action::AsyncActionEvent::Fail { error: e.to_string() });
                                                    }
                                                }
                                            });
                                        },
                                        button::Label { "Retry broadcast now" }
                                    }
                                }
                            }
                            if let Some(ref c_url) = conflict_explorer_url {
                                {
                                    let c_open = c_url.clone();
                                    let svc_conflict = try_use_context::<std::sync::Arc<AppServices>>();
                                    rsx! {
                                        button::Root {
                                            variant: button::ButtonVariant::Ghost,
                                            class: "btn btn-ghost",
                                            onclick: move |_| { crate::sound::click();
                                                let res = if let Some(ref svc) = svc_conflict {
                                                    crate::ui::app_browser::open_url_with_preference(
                                                        svc,
                                                        &c_open,
                                                        Some("Explorer"),
                                                        nav_child,
                                                    )
                                                } else {
                                                    open_external_url(&c_open)
                                                };
                                                if let Err(e) = res {
                                                    toast.set(Some(ToastNotice {
                                                        title: "Open explorer".into(),
                                                        body: Some(e),
                                                        tone: "error",
                                                    }));
                                                }
                                            },
                                            LaunchIcon { size: 14 }
                                            button::Label { "Inspect conflicting tx" }
                                        }
                                    }
                                }
                            }
                            if can_clear {
                                if let Some(svc_clear) = services_ctx.clone() {
                                    {
                                        let aid_clear = row.activity_id.clone();
                                        let nav_close = nav_child;
                                        rsx! {
                                            button::Root {
                                                variant: button::ButtonVariant::Ghost,
                                                class: "btn btn-ghost",
                                                disabled: action_busy,
                                                onclick: move |_| { crate::sound::click();
                                                    if matches!(action_chart.state(), handcash_machines::async_action::AsyncActionState::Busy) { return; }
                                                    action_chart.send(handcash_machines::async_action::AsyncActionEvent::Start { action: "clear".into() });
                                                    let svc = svc_clear.clone();
                                                    let aid = aid_clear.clone();
                                                    spawn(async move {
                                                        let res = tokio::task::spawn_blocking(move || svc.delete_clearable_activity_row(&aid)).await;
                                                        match res {
                                                            Ok(Ok(true)) => {
                                                                action_chart.send(handcash_machines::async_action::AsyncActionEvent::Succeed);
                                                                if let Some(mut nav) = nav_close {
                                                                    nav.set(None);
                                                                }
                                                            }
                                                            Ok(Ok(false)) => {
                                                                action_chart.send(handcash_machines::async_action::AsyncActionEvent::Succeed);
                                                            }
                                                            Ok(Err(e)) => {
                                                                action_chart.send(handcash_machines::async_action::AsyncActionEvent::Fail { error: e.clone() });
                                                                toast.set(Some(ToastNotice {
                                                                    title: "Clear failed".into(),
                                                                    body: Some(e),
                                                                    tone: "error",
                                                                }));
                                                            }
                                                            Err(e) => {
                                                                action_chart.send(handcash_machines::async_action::AsyncActionEvent::Fail { error: e.to_string() });
                                                            }
                                                        }
                                                    });
                                                },
                                                button::Label { "Clear" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            dl {
                class: "payment-details-meta",
                style: "min-width:0;max-width:100%;box-sizing:border-box;",
                if let Some(ref reason) = meta.as_ref().and_then(|m| m.failure_reason.clone()) {
                    dt { "Reason" }
                    dd { style: "min-width:0;overflow-wrap:anywhere;", "{reason}" }
                }
                if let Some(ref c_txid) = conflict_txid {
                    {
                        let c_copy = c_txid.clone();
                        rsx! {
                            dt { "Conflict" }
                            dd {
                                button {
                                    r#type: "button",
                                    class: "mono payment-tx-id is-link",
                                    title: "Copy conflicting TXID",
                                    onclick: move |_| match copy_to_clipboard(&c_copy) {
                                        Ok(()) => toast.set(Some(ToastNotice {
                                            title: "TXID copied".into(),
                                            body: Some(truncate_mid(&c_copy, 12)),
                                            tone: "success",
                                        })),
                                        Err(e) => toast.set(Some(ToastNotice {
                                            title: "Copy failed".into(),
                                            body: Some(e),
                                            tone: "error",
                                        })),
                                    },
                                    "{truncate_mid(c_txid, 14)}"
                                }
                            }
                        }
                    }
                }
                if !double_spent_outpoints.is_empty() {
                    dt { "Double-spent inputs" }
                    dd { style: "display:flex;flex-direction:column;gap:4px;min-width:0;overflow-wrap:anywhere;",
                        for op in double_spent_outpoints.iter() {
                            {
                                let op_copy = op.clone();
                                rsx! {
                                    button {
                                        key: "{op}",
                                        r#type: "button",
                                        class: "mono payment-tx-id is-link",
                                        title: "Copy double-spent input outpoint",
                                        onclick: move |_| match copy_to_clipboard(&op_copy) {
                                            Ok(()) => toast.set(Some(ToastNotice {
                                                title: "Outpoint copied".into(),
                                                body: Some(truncate_mid(&op_copy, 12)),
                                                tone: "success",
                                            })),
                                            Err(e) => toast.set(Some(ToastNotice {
                                                title: "Copy failed".into(),
                                                body: Some(e),
                                                tone: "error",
                                            })),
                                        },
                                        "{truncate_mid(op, 16)}"
                                    }
                                }
                            }
                        }
                    }
                }

                if let Some(ref note) = meta.as_ref().and_then(|m| m.note.clone()).filter(|n| !n.eq_ignore_ascii_case(&row.title)) {
                    dt { "Note" }
                    dd { "{note}" }
                }

                if is_token {
                    if let Some(ref sym) = meta.as_ref().and_then(|m| m.token_symbol.clone()) {
                        dt { "Token" }
                        dd {
                            if let (Some((target, _)), Some(mut nav_sig)) = (primary_held_target.clone(), nav_child) {
                                button {
                                    r#type: "button",
                                    class: "payment-tx-id is-link",
                                    onclick: move |_| { crate::sound::click(); nav_sig.set(Some(target.clone())) },
                                    "{sym}"
                                }
                            } else {
                                "{sym}"
                            }
                        }
                    }
                    if let Some(ref disp) = meta.as_ref().and_then(|m| m.token_amount_display.clone()) {
                        dt { "Amount" }
                        dd { "{disp}" }
                    }
                    if let Some(ref tid) = meta.as_ref().and_then(|m| m.token_id.clone()) {
                        { let tid_copy = tid.clone(); rsx! {
                            dt { "Token ID" }
                            dd {
                                button {
                                    r#type: "button",
                                    class: "mono payment-tx-id is-link",
                                    title: "Copy token ID",
                                    onclick: move |_| match copy_to_clipboard(&tid_copy) {
                                        Ok(()) => toast.set(Some(ToastNotice {
                                            title: "Token ID copied".into(),
                                            body: Some(truncate_mid(&tid_copy, 12)),
                                            tone: "success",
                                        })),
                                        Err(e) => toast.set(Some(ToastNotice {
                                            title: "Copy failed".into(),
                                            body: Some(e),
                                            tone: "error",
                                        })),
                                    },
                                    "{truncate_mid(tid, 14)}"
                                }
                            }
                        } }
                    }
                } else if is_item {
                    if let Some(ref name) = meta
                        .as_ref()
                        .and_then(|m| m.item_name.clone())
                        .or_else(|| primary_held_target.as_ref().map(|(_, lbl)| lbl.clone()))
                    {
                        dt { "Asset" }
                        dd {
                            if let (Some((target, _)), Some(mut nav_sig)) = (primary_held_target.clone(), nav_child) {
                                button {
                                    r#type: "button",
                                    class: "payment-tx-id is-link",
                                    onclick: move |_| { crate::sound::click(); nav_sig.set(Some(target.clone())) },
                                    "{name}"
                                }
                            } else {
                                "{name}"
                            }
                        }
                    }
                    if let Some(ref app) = meta.as_ref().and_then(|m| m.item_app.clone()) {
                        dt { "Collection" }
                        dd { "{app}" }
                    }
                    dt { "Authenticity" }
                    dd {
                        if meta.as_ref().is_some_and(|m| m.item_proven) {
                            "Verified (1sat)"
                        } else {
                            "Unproven"
                        }
                    }
                    if let Some(ref orig) = meta.as_ref().and_then(|m| m.item_origin.clone()) {
                        { let orig_copy = orig.clone(); rsx! {
                            dt { "Origin" }
                            dd {
                                button {
                                    r#type: "button",
                                    class: "mono payment-tx-id is-link",
                                    title: "Copy origin",
                                    onclick: move |_| match copy_to_clipboard(&orig_copy) {
                                        Ok(()) => toast.set(Some(ToastNotice {
                                            title: "Origin copied".into(),
                                            body: Some(truncate_mid(&orig_copy, 12)),
                                            tone: "success",
                                        })),
                                        Err(e) => toast.set(Some(ToastNotice {
                                            title: "Copy failed".into(),
                                            body: Some(e),
                                            tone: "error",
                                        })),
                                    },
                                    "{truncate_mid(orig, 14)}"
                                }
                            }
                        } }
                    }
                }

                dt { "Type" }
                dd { "{row.kind}" }

                if let Some(m) = action_mark(&row, meta.as_ref()) {
                    dt { "Action" }
                    dd { "data-aeon-part": "tx-action", "{action_mark_label(m)}" }
                }

                dt { "Direction" }
                dd {
                    if spent { "Sent" } else if row.satoshis > 0 { "Received" } else { "Action" }
                }

                dt { "Status" }
                dd { "data-aeon-part": "tx-status", "data-aeon-state": "{lc_state}", "{status_label}" }

                if let Some(p_lbl) = pending_mark_label(&row, action_mark(&row, meta.as_ref())) {
                    dt { "Progress" }
                    dd { "{p_lbl}" }
                }

                if let Some(bc) = meta.as_ref().map(|m| m.batch_count).filter(|&c| c > 1) {
                    dt { "Batch" }
                    dd { "{bc} items" }
                }

                dt { "Network" }
                dd { "{network_label}" }

                {
                    let wallet_id = services_ctx
                        .as_deref()
                        .and_then(crate::ui_helpers::resolve_connect_identity);
                    let own_prof = snap.own_profile.as_ref();
                    if let Some(ref id_info) = wallet_id {
                        rsx! {
                            dt { "Identity" }
                            dd { "data-aeon-part": "tx-identity",
                                span { class: "payment-details-identity-inline",
                                    span { class: "payment-details-identity-avatar", "aria-hidden": "true",
                                        if let Some(ref src) = id_info.shared_avatar {
                                            ArtworkImage { src: src.clone(), width: 16, height: 16 }
                                        } else {
                                            crate::ui::primitives::ProfileIdenticon { id: id_info.shared_key.clone(), size: 16 }
                                        }
                                    }
                                    span { "{id_info.shared_name}" }
                                    if let Some(ref h) = id_info.shared_handle {
                                        span { class: "connect-identity-key", "{h}" }
                                    }
                                    span {
                                        class: "mono connect-identity-key",
                                        title: "{id_info.shared_key}",
                                        "{truncate_mid(&id_info.shared_key, 10)}"
                                    }
                                }
                            }
                            if !id_info.issuer_is_shared() {
                                dt { "Issuer" }
                                dd {
                                    span {
                                        title: "{id_info.issuer_key}",
                                        "{id_info.issuer_name} · {truncate_mid(&id_info.issuer_key, 10)}"
                                    }
                                }
                            }
                        }
                    } else if let Some(prof) = own_prof {
                        rsx! {
                            dt { "Identity" }
                            dd { "data-aeon-part": "tx-identity",
                                span { class: "payment-details-identity-inline",
                                    span { class: "payment-details-identity-avatar", "aria-hidden": "true",
                                        if let Some(ref src) = prof.image_data_url {
                                            ArtworkImage { src: src.clone(), width: 16, height: 16 }
                                        } else {
                                            crate::ui::primitives::ProfileIdenticon { id: prof.identity_key.clone(), size: 16 }
                                        }
                                    }
                                    span { "{prof.name}" }
                                    if !prof.identity_key.trim().is_empty() {
                                        span {
                                            class: "mono connect-identity-key",
                                            title: "{prof.identity_key}",
                                            "{truncate_mid(&prof.identity_key, 10)}"
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        rsx! {}
                    }
                }

                if let Some(ref sender_name) = meta.as_ref().and_then(|m| m.sender_name.as_deref()).map(str::trim).filter(|s| !s.is_empty()) {
                    {
                        let sender_avatar = meta.as_ref().and_then(|m| m.sender_avatar.clone());
                        let sender_id_seed = row.counterparty.clone().unwrap_or_else(|| sender_name.to_string());
                        rsx! {
                            dt { "From" }
                            dd { "data-aeon-part": "tx-sender",
                                span { class: "payment-details-identity-inline",
                                    span { class: "payment-details-identity-avatar", "aria-hidden": "true",
                                        if let Some(ref src) = sender_avatar {
                                            ArtworkImage { src: src.clone(), width: 16, height: 16 }
                                        } else {
                                            crate::ui::primitives::ProfileIdenticon { id: sender_id_seed, size: 16 }
                                        }
                                    }
                                    span { "{sender_name}" }
                                }
                            }
                        }
                    }
                }

                if !is_item && !is_token {
                    if let (Some((target, lbl)), Some(mut nav_sig)) = (primary_held_target.clone(), nav_child) {
                        dt { "Item" }
                        dd {
                            button {
                                r#type: "button",
                                class: "payment-tx-id is-link",
                                onclick: move |_| { crate::sound::click(); nav_sig.set(Some(target.clone())) },
                                "{lbl}"
                            }
                        }
                    }
                }

                if let Some(ref cp) = row.counterparty {
                    {
                        let matched_friend = services_ctx.as_ref().and_then(|svc| {
                            let low = cp.trim().to_ascii_lowercase();
                            svc.list_friends().into_iter().find(|f| {
                                f.label.eq_ignore_ascii_case(cp.trim())
                                    || f.identity_key.eq_ignore_ascii_case(&low)
                            })
                        });
                        rsx! {
                            dt { "Counterparty" }
                            dd {
                                if let (Some(friend), Some(mut nav_sig)) = (matched_friend, nav_child) {
                                    span { class: "payment-details-identity-inline",
                                        button {
                                            r#type: "button",
                                            class: "payment-tx-id is-link",
                                            onclick: move |_| { crate::sound::click(); nav_sig.set(Some(NavChild::FriendDetails(friend.id.clone()))) },
                                            "{friend.label}"
                                        }
                                        if !friend.identity_key.trim().is_empty() {
                                            span {
                                                class: "mono connect-identity-key",
                                                title: "{friend.identity_key}",
                                                "{truncate_mid(&friend.identity_key, 10)}"
                                            }
                                        }
                                    }
                                } else {
                                    span { class: "mono", "{cp}" }
                                }
                            }
                        }
                    }
                }

                if let Some(ref origin) = row.app_origin {
                    {
                        let orig_nav = origin.clone();
                        let is_external_app = !is_wallet_origin(Some(origin));
                        let app_label = activity_app_display_name(origin);
                        rsx! {
                            dt { "App" }
                            dd { "data-aeon-part": "tx-app",
                                if is_external_app {
                                    span { class: "payment-details-app-inline",
                                        crate::ui::apps::AppAvatar {
                                            origin: origin.clone(),
                                            name: app_label.clone(),
                                            size: "xs",
                                        }
                                        if let Some(mut nav_sig) = nav_child {
                                            button {
                                                r#type: "button",
                                                class: "payment-tx-id is-link",
                                                onclick: move |_| { crate::sound::click(); nav_sig.set(Some(NavChild::AppDetails(orig_nav.clone()))) },
                                                "{origin}"
                                            }
                                        } else {
                                            "{origin}"
                                        }
                                    }
                                } else {
                                    "{origin}"
                                }
                            }
                        }
                    }
                }

                if let Some(ref txid) = row.txid {
                    {
                        let tx_copy = txid.clone();
                        rsx! {
                            dt { "Transaction" }
                            dd {
                                button {
                                    r#type: "button",
                                    class: "mono payment-tx-id is-link",
                                    title: "Copy TXID",
                                    onclick: move |_| match copy_to_clipboard(&tx_copy) {
                                        Ok(()) => toast.set(Some(ToastNotice {
                                            title: "TXID copied".into(),
                                            body: Some(truncate_mid(&tx_copy, 12)),
                                            tone: "success",
                                        })),
                                        Err(e) => toast.set(Some(ToastNotice {
                                            title: "Copy failed".into(),
                                            body: Some(e),
                                            tone: "error",
                                        })),
                                    },
                                    "{truncate_mid(txid, 14)}"
                                }
                            }
                        }
                    }
                }
            }

            if let Some(ref m) = meta {
                if m.assets.len() > 1 {
                    div {
                        class: "app-details-section",
                        style: "display:flex;flex-direction:column;gap:8px;margin-top:8px;",
                        h3 { class: "settings-row-title", "Items in this transaction ({m.assets.len()})" }
                        ul { class: "history-list",
                            for (idx, asset) in m.assets.iter().enumerate() {
                                {
                                    let asset_target = resolve_held_nav(
                                        asset.outpoint.as_deref(),
                                        asset.origin.as_deref(),
                                        asset.token_id.as_deref(),
                                        asset.token_symbol.as_deref().or(Some(asset.name.as_str())),
                                        None,
                                    );
                                    let sub = asset
                                        .app
                                        .clone()
                                        .or_else(|| asset.origin.as_deref().map(|o| truncate_mid(o, 12)));
                                    let img = asset.image.clone();
                                    let name = asset.name.clone();
                                    let tok_amt = asset.token_amount_display.clone();
                                    let item_origin_badge = row
                                        .app_origin
                                        .clone()
                                        .filter(|o| !is_wallet_origin(Some(o)));
                                    let item_action_mark = action_mark(&row, meta.as_ref());
                                    rsx! {
                                        li { key: "asset-{idx}", class: "history-row",
                                            div { class: "history-icon-wrap",
                                                div { class: "history-icon",
                                                    if let Some(src) = img {
                                                        ArtworkImage { src, class: Some("history-item-thumb".into()), width: 34, height: 34 }
                                                    } else {
                                                        span { class: "history-item-thumb-icon", aria_hidden: true,
                                                            CollectablesIcon { size: 16 }
                                                        }
                                                    }
                                                }
                                                if let Some(ref orig) = item_origin_badge {
                                                    {
                                                        let app_label = activity_app_display_name(orig);
                                                        rsx! {
                                                            span {
                                                                class: "history-app-badge",
                                                                aria_label: "App: {app_label}",
                                                                title: "{app_label}",
                                                                crate::ui::apps::AppAvatar {
                                                                    origin: orig.clone(),
                                                                    name: app_label.clone(),
                                                                    size: "xs",
                                                                    embedded: true,
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                                if let Some(m) = item_action_mark {
                                                    HistoryActionMarkBadge { mark: m.to_string() }
                                                }
                                            }
                                            div { class: "history-body",
                                                if let (Some((target, _)), Some(mut nav_sig)) = (asset_target, nav_child) {
                                                    button {
                                                        r#type: "button",
                                                        class: "history-title is-link",
                                                        onclick: move |_| { crate::sound::click(); nav_sig.set(Some(target.clone())) },
                                                        "{name}"
                                                    }
                                                } else {
                                                    strong { class: "history-title", "{name}" }
                                                }
                                                if let Some(ref s) = sub {
                                                    span { class: "history-when", "{s}" }
                                                }
                                            }
                                            if let Some(ref amt) = tok_amt {
                                                span { class: "history-amount history-amount-item", "{amt}" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if let Some(ref txid) = row.txid {
                {
                    let tx_copy = txid.clone();
                    rsx! {
                        div { class: "actions",
                            button::Root {
                                variant: button::ButtonVariant::Ghost,
                                class: "btn btn-ghost",
                                onclick: move |_| match copy_to_clipboard(&tx_copy) {
                                    Ok(()) => toast.set(Some(ToastNotice {
                                        title: "TXID copied".into(),
                                        body: Some(truncate_mid(&tx_copy, 12)),
                                        tone: "success",
                                    })),
                                    Err(e) => toast.set(Some(ToastNotice {
                                        title: "Copy failed".into(),
                                        body: Some(e),
                                        tone: "error",
                                    })),
                                },
                                CopyIcon { size: 15 }
                                button::Label { "Copy TXID" }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// View model for [`WalletJobRow`] (`src/components/activity/ActivityJobRows.tsx`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WalletJobView {
    pub id: String,
    pub kind: &'static str,
    pub face: &'static str,
    pub title: String,
    pub count: Option<String>,
    pub detail: Option<String>,
    pub progress_value: Option<u64>,
    pub progress_max: Option<u64>,
}

/// 1:1 port of `WalletJobRow` in `src/components/activity/ActivityJobRows.tsx`.
#[component]
pub fn WalletJobRow(
    job: WalletJobView,
    #[props(default)] on_open: Option<EventHandler<()>>,
    #[props(default)] on_pause: Option<EventHandler<()>>,
    #[props(default)] on_dismiss: Option<EventHandler<()>>,
) -> Element {
    let live = job.face == "running" || job.face == "waiting";
    let mut aria_parts = vec![job.title.clone()];
    if let Some(ref c) = job.count {
        aria_parts.push(c.clone());
    }
    if let Some(ref d) = job.detail {
        aria_parts.push(d.clone());
    }
    let aria_label = aria_parts.join(", ");
    let pct = match (job.progress_value, job.progress_max) {
        (Some(v), Some(m)) if m > 0 => ((v.min(m) as f64 / m as f64) * 100.0).round() as u32,
        _ => 0,
    };
    let indeterminate = job.progress_value.is_none();
    let is_heal = job.kind == "balance-heal";

    rsx! {
        li {
            "data-aeon-scope": "wallet-job",
            "data-aeon-state": job.face,
            "data-aeon-part": job.kind,
            "data-activity-key": "{job.id}",
            "data-activity-pending": if live { Some("") } else { None },
            button {
                r#type: "button",
                class: "history-row history-row-btn",
                aria_label: "{aria_label}",
                onclick: move |_| { crate::sound::click();
                    if let Some(cb) = on_open {
                        cb.call(());
                    }
                },
                div { class: "history-icon-wrap",
                    div { class: "history-icon",
                        span { class: "history-item-thumb-icon", aria_hidden: true,
                            if is_heal {
                                crate::icons::RefreshIcon { size: 18 }
                            } else {
                                crate::icons::CollectablesIcon { size: 18 }
                            }
                        }
                    }
                    if live {
                        span { class: "history-pending-mark", aria_hidden: true,
                            LoadingSpinner { size: "sm".to_string() }
                        }
                    }
                }
                div { class: "history-body history-progress-body",
                    strong { class: "history-title", "{job.title}" }
                    div { class: "history-progress-block",
                        div {
                            class: "history-progress",
                            role: "progressbar",
                            "data-aeon-scope": "progress",
                            "data-aeon-state": if indeterminate { "indeterminate" } else { "determinate" },
                            aria_valuenow: if indeterminate { None } else { Some(pct.to_string()) },
                            aria_valuemin: "0",
                            aria_valuemax: "100",
                            div { class: "history-progress-track",
                                div {
                                    class: "history-progress-range",
                                    style: if indeterminate { "width: 35%;".to_string() } else { format!("width: {pct}%;") },
                                }
                            }
                        }
                    }
                    if let Some(ref detail) = job.detail {
                        span { class: "history-when", title: "{detail}", "{detail}" }
                    }
                }
                if let Some(ref count) = job.count {
                    div { class: "history-amount-block",
                        span { class: "history-amount history-amount-item", "data-aeon-part": "count", "{count}" }
                    }
                }
            }
            if let Some(cb) = on_pause {
                button {
                    r#type: "button",
                    class: "btn btn-ghost btn-sm",
                    style: "margin-top:6px;align-self:flex-end;",
                    onclick: move |evt| {
                        evt.stop_propagation();
                        crate::sound::click();
                        cb.call(());
                    },
                    "Pause"
                }
            } else if let Some(cb) = on_dismiss {
                button {
                    r#type: "button",
                    class: "btn btn-ghost btn-sm",
                    style: "margin-top:6px;align-self:flex-end;",
                    onclick: move |evt| {
                        evt.stop_propagation();
                        crate::sound::click();
                        cb.call(());
                    },
                    "Dismiss"
                }
            }
        }
    }
}

/// 1:1 port of `PendingPhraseImportRow` in `src/components/activity/ActivityJobRows.tsx`.
#[component]
pub fn PendingPhraseImportRow(
    source_address: String,
    moved: u64,
    offset: u64,
    failed: u64,
    skipped: u64,
    stopped_for_funds: bool,
    #[props(default)] on_open: Option<EventHandler<()>>,
) -> Element {
    let mut parts = vec![format!("{moved} imported"), format!("{offset} scanned")];
    if failed > 0 {
        parts.push(format!("{failed} failed"));
    }
    if skipped > 0 {
        parts.push(format!("{skipped} skipped"));
    }
    let detail = parts.join(" · ");
    let status = if stopped_for_funds {
        "Paused — add BSV to continue"
    } else {
        "Paused — review details"
    };
    rsx! {
        li {
            "data-aeon-scope": "phrase-import",
            "data-aeon-state": "paused",
            "data-activity-key": "phrase-import:{source_address}",
            "data-activity-pending": "",
            button {
                r#type: "button",
                class: "history-row history-row-btn",
                aria_label: "Review paused collectable import, {detail}",
                onclick: move |_| { crate::sound::click();
                    if let Some(cb) = on_open {
                        cb.call(());
                    }
                },
                div { class: "history-icon-wrap",
                    div { class: "history-icon",
                        span { class: "history-item-thumb-icon", aria_hidden: true,
                            crate::icons::CollectablesIcon { size: 18 }
                        }
                    }
                    span { class: "history-pending-mark", aria_label: "Import paused", title: "Import paused safely",
                        LoadingSpinner { size: "sm".to_string() }
                    }
                }
                div { class: "history-body history-progress-body",
                    strong { class: "history-title", "Collectable import paused" }
                    span { class: "history-when", title: "{status}. {detail}", "{status} · {detail}" }
                }
                div { class: "history-amount-block",
                    span { class: "history-amount history-amount-item", "Review" }
                }
            }
        }
    }
}

/// Single-digit entry filter mirroring `pairingCodeMachine` (`src/components/activity/PairingCodeEntry.tsx`).
pub fn accept_single_pairing_digit(prev: &str, next: &str, max_len: usize) -> Option<String> {
    if next.len() + 1 == prev.len() && prev.starts_with(next) {
        return Some(next.to_string());
    }
    if next.len() == prev.len() + 1
        && next.len() <= max_len
        && next.starts_with(prev)
        && next.chars().last().is_some_and(|c| c.is_ascii_digit())
    {
        return Some(next.to_string());
    }
    None
}

/// 1:1 port of `src/components/activity/PairingCodeEntry.tsx` (BRC-249).
#[component]
pub fn PairingCodeEntry(
    label: String,
    length: usize,
    attempts_left: usize,
    #[props(default = "idle")] state: &'static str,
    #[props(default)] error: Option<String>,
    #[props(default)] on_complete: Option<EventHandler<String>>,
) -> Element {
    let pairing = use_aeon_machine_with::<PairingCodeMachine>(PairingCodeInput {
        length,
        attempts_left: attempts_left as u32,
    });
    let pairing_state = pairing.state();
    let pairing_ctx = pairing.context();
    let effective_state = if state == "idle" {
        match pairing_state {
            PairingCodeState::Entering => "idle",
            other => other.as_str(),
        }
    } else {
        state
    };
    let busy = effective_state == "verifying" || effective_state == "sending";
    let placeholder = "•".repeat(length);
    let cur_digits = pairing_ctx.digits;
    let shown_attempts = pairing_ctx.attempts_left as usize;
    let attempts_label = if shown_attempts == 1 {
        "1 attempt left".to_string()
    } else {
        format!("{shown_attempts} attempts left")
    };
    let shown_error = error.or(pairing_ctx.error);

    rsx! {
        div { "data-aeon-scope": "pairing-code", "data-aeon-state": effective_state,
            if effective_state == "approved" {
                p { class: "signin-note", role: "status", "{label} is signed in." }
            } else if effective_state == "ended" {
                p { class: "signin-error", role: "alert",
                    {shown_error.unwrap_or_else(|| format!("{label} was not signed in."))}
                }
            } else {
                p { class: "signin-note",
                    if effective_state == "sending" {
                        "Code accepted. Waiting for {label} to install and open its wallet…"
                    } else {
                        "Type the numbers shown on {label} to sign it in."
                    }
                }
                input {
                    class: "signin-code",
                    r#type: "text",
                    inputmode: "numeric",
                    pattern: "[0-9]*",
                    maxlength: "{length}",
                    autocomplete: "off",
                    spellcheck: "false",
                    name: "pairing-code-not-stored",
                    aria_label: "Code shown on {label}",
                    placeholder: "{placeholder}",
                    value: "{cur_digits}",
                    disabled: busy,
                    "data-aeon-part": "digits",
                    oninput: move |e| {
                        let before = pairing.state();
                        pairing.send(PairingCodeEvent::Type { value: e.value() });
                        if before == PairingCodeState::Entering
                            && pairing.state() == PairingCodeState::Verifying
                        {
                            if let Some(cb) = on_complete {
                                cb.call(pairing.context().digits);
                            }
                        }
                    },
                }
                if let Some(ref err) = shown_error {
                    p { class: "signin-error", role: "alert", "{err}" }
                }
                p { class: "signin-note", "data-aeon-part": "attempts", "{attempts_label}" }
            }
        }
    }
}

/// View model for [`SigninApprovalRows`] (`src/components/activity/SigninApprovalRows.tsx`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SigninApprovalView {
    pub key: String,
    pub face: &'static str,
    pub live: bool,
    pub title: String,
    pub detail: String,
    pub label: String,
    pub location: String,
    pub via_local: bool,
    pub code: Option<String>,
    pub pairing_length: Option<usize>,
    pub pairing_attempts: usize,
    pub requested_at: String,
    pub expires_at: String,
}

/// 1:1 port of `SigninApprovalRowItem` in `src/components/activity/SigninApprovalRows.tsx`.
#[component]
pub fn SigninApprovalRows(
    rows: Vec<SigninApprovalView>,
    #[props(default)] on_approve: Option<EventHandler<String>>,
    #[props(default)] on_refuse: Option<EventHandler<String>>,
) -> Element {
    rsx! {
        for row in rows {
            SigninApprovalRowItem {
                key: "{row.key}",
                row,
                on_approve,
                on_refuse,
            }
        }
    }
}

struct SigninRowDisclosure;
impl aeon_primitives::Statechart for SigninRowDisclosure {
    type State = bool;
    type Context = ();
    type Event = ();
    type Input = bool;
    const ID: &'static str = "signinRowDisclosure";
    fn initial(input: Self::Input) -> aeon_primitives::Snapshot<Self::State, Self::Context> {
        aeon_primitives::Snapshot::new(input, ())
    }
    fn transition(
        snapshot: &aeon_primitives::Snapshot<Self::State, Self::Context>,
        _event: Self::Event,
    ) -> aeon_primitives::Snapshot<Self::State, Self::Context> {
        aeon_primitives::Snapshot::new(!snapshot.value, ())
    }
    fn state_value(state: &Self::State) -> aeon_core::StateValue {
        aeon_core::StateValue::leaf(if *state { "open" } else { "closed" })
    }
}

#[component]
pub fn SigninApprovalRowItem(
    row: SigninApprovalView,
    #[props(default)] on_approve: Option<EventHandler<String>>,
    #[props(default)] on_refuse: Option<EventHandler<String>>,
) -> Element {
    let default_open = row.face == "claimed" || row.face == "comparing";
    let expanded = use_aeon_machine_with::<SigninRowDisclosure>(default_open);
    let is_open = expanded.state();
    let loc_text = if row.via_local {
        "Your local network".to_string()
    } else if !row.location.is_empty() {
        format!("{} (approximate, from HandCash's server)", row.location)
    } else {
        "Unknown".to_string()
    };
    let key_approve = row.key.clone();
    let key_refuse = row.key.clone();

    rsx! {
        li {
            "data-aeon-scope": "signin-request",
            "data-aeon-state": row.face,
            "data-activity-key": "{row.key}",
            "data-activity-pending": if row.live { Some("") } else { None },
            button {
                r#type: "button",
                class: "history-row history-row-btn",
                aria_expanded: is_open,
                aria_label: "{row.title}, {row.detail}",
                onclick: move |_| { crate::sound::click(); expanded.send(()) },
                div { class: "history-icon-wrap",
                    div { class: "history-icon",
                        span { class: "history-item-thumb-icon", aria_hidden: true,
                            crate::icons::DevicesIcon { size: 18 }
                        }
                    }
                    if row.live {
                        span { class: "history-pending-mark", aria_hidden: true,
                            LoadingSpinner { size: "sm".to_string() }
                        }
                    }
                }
                div { class: "history-body",
                    strong { class: "history-title", "{row.title}" }
                    span { class: "history-when", "{row.detail}" }
                }
                div { class: "history-amount-block",
                    span { class: "history-when", "{row.requested_at}" }
                }
            }
            if is_open {
                div { class: "signin-detail", "data-aeon-part": "detail",
                    dl { class: "signin-facts",
                        dt { "Device" }
                        dd { "{row.label}" }
                        dt { "Location" }
                        dd { "{loc_text}" }
                        dt { "Requested" }
                        dd { "{row.requested_at}" }
                        if row.live {
                            dt { "Expires" }
                            dd { "{row.expires_at}" }
                        }
                    }
                    if row.face == "comparing" && row.live {
                        if let Some(len) = row.pairing_length {
                            PairingCodeEntry {
                                label: row.label.clone(),
                                length: len,
                                attempts_left: row.pairing_attempts,
                            }
                        } else if let Some(ref code) = row.code {
                            div { class: "signin-code-block",
                                span { class: "signin-code", "{code}" }
                                p { class: "signin-note", "Approve only if {row.label} shows this same code." }
                            }
                        }
                    }
                    if row.face == "claimed" {
                        p { class: "signin-note", "{row.detail}." }
                    }
                    if row.face == "waiting" {
                        p { class: "signin-note", "Getting the code from {row.label}." }
                    }
                    if row.live {
                        div { class: "signin-actions",
                            if row.face == "comparing" && row.pairing_length.is_none() {
                                button {
                                    r#type: "button",
                                    class: "btn btn-primary",
                                    tabindex: "-1",
                                    onclick: move |_| { crate::sound::click();
                                        if let Some(cb) = on_approve {
                                            cb.call(key_approve.clone());
                                        }
                                    },
                                    "Approve"
                                }
                            }
                            button {
                                r#type: "button",
                                class: "btn btn-ghost",
                                tabindex: "-1",
                                onclick: move |_| { crate::sound::click();
                                    if let Some(cb) = on_refuse {
                                        cb.call(key_refuse.clone());
                                    }
                                },
                                "Refuse"
                            }
                        }
                    }
                }
            }
        }
    }
}

/// View model for [`SwapActivityRow`] (`src/components/activity/SwapActivityRow.tsx`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwapActivityView {
    pub id: String,
    pub from_coin: String,
    pub to_coin: String,
    pub title: String,
    pub route_label: String,
    pub status: String,
    pub tone: &'static str,
    pub state: &'static str,
    pub amount: String,
    pub when: Option<String>,
}

/// 1:1 port of `src/components/activity/SwapActivityRow.tsx`.
#[component]
pub fn SwapActivityRow(
    swap: SwapActivityView,
    row_key: String,
    #[props(default)] newest: bool,
    #[props(default)] on_open: Option<EventHandler<String>>,
) -> Element {
    let moving = swap.tone == "moving";
    let refunding = moving && (swap.state == "locktime" || swap.state == "refunding");
    let ended = match swap.tone {
        "returned" => Some("Refunded"),
        "stopped" => Some("Stopped"),
        _ if refunding => Some("Refunding"),
        _ => None,
    };
    let subtitle = format!("{} · {}", swap.route_label, swap.status);
    let id_click = swap.id.clone();
    let amount_display = ended
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("+{}", swap.amount));
    rsx! {
        li {
            "data-activity-key": "{row_key}",
            "data-activity-newest": if newest { Some("") } else { None },
            "data-activity-pending": if moving { Some("") } else { None },
            "data-aeon-scope": "activity-row",
            "data-aeon-part": "swap",
            "data-aeon-state": swap.tone,
            button {
                r#type: "button",
                class: "history-row history-row-btn",
                onclick: move |_| { crate::sound::click();
                    if let Some(cb) = on_open {
                        cb.call(id_click.clone());
                    }
                },
                div { class: "history-icon-wrap",
                    span { class: "swap-pair-mark",
                        crate::icons::TickerCoinMark { coin: swap.from_coin.clone(), size: 18 }
                        crate::icons::TickerCoinMark { coin: swap.to_coin.clone(), size: 18 }
                    }
                    if moving {
                        span {
                            class: "history-pending-mark",
                            aria_live: "polite",
                            aria_label: "Swapping",
                            title: "Swapping",
                            LoadingSpinner { size: "sm".to_string() }
                        }
                    }
                }
                div { class: "history-body history-progress-body",
                    strong { class: "history-title",
                        crate::ui::primitives::TextOverflowCarousel {
                            label: swap.title.clone(),
                            class: "history-title-text".to_string(),
                            max_fit_chars: 28,
                        }
                    }
                    span { class: "history-when", title: "{subtitle}",
                        crate::ui::primitives::TextOverflowCarousel {
                            label: subtitle.clone(),
                            class: "history-when-text".to_string(),
                            max_fit_chars: 32,
                        }
                    }
                }
                div { class: "history-amount-block",
                    span {
                        class: if ended.is_some() { "history-amount history-amount-item" } else { "history-amount" },
                        title: "{swap.amount}",
                        "{amount_display}"
                    }
                    if let Some(ref w) = swap.when {
                        span { class: "history-when", "data-aeon-part": "row-state",
                            if moving && !refunding { "Swapping…" } else { "{w}" }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod activity_subcomponent_tests {
    use super::*;

    #[test]
    fn pairing_code_accepts_only_one_digit_or_backspace() {
        assert_eq!(accept_single_pairing_digit("", "4", 6), Some("4".into()));
        assert_eq!(accept_single_pairing_digit("4", "42", 6), Some("42".into()));
        assert_eq!(accept_single_pairing_digit("42", "4", 6), Some("4".into()));
        // Reject paste of multiple digits or non-digits
        assert_eq!(accept_single_pairing_digit("", "123456", 6), None);
        assert_eq!(accept_single_pairing_digit("4", "4a", 6), None);
        assert_eq!(accept_single_pairing_digit("123456", "1234567", 6), None);
    }

    #[test]
    fn activity_row_subtitle_matches_ts_recent_activity() {
        let base_row = |kind: &str, satoshis: i64, status: &str, origin: Option<&str>| ActivityRow {
            activity_id: "a1".into(),
            txid: Some("00".repeat(32)),
            kind: kind.into(),
            direction: "out".into(),
            satoshis,
            status: status.into(),
            title: "Sent to $bob".into(),
            counterparty: Some("$bob".into()),
            app_origin: origin.map(ToString::to_string),
            sort_ts_ms: 1_700_000_000_000,
        };
        // Normal BSV payment with counterparty/origin/note -> None (never repeats counterparty/note)
        let meta_with_note = ActivityDisplayMeta {
            note: Some("lunch".into()),
            ..Default::default()
        };
        assert_eq!(
            activity_row_subtitle(
                &base_row("payment", -500, "confirmed", Some("https://app.example")),
                Some(&meta_with_note)
            ),
            None
        );
        // Failed row -> failure_reason
        let failed_meta = ActivityDisplayMeta {
            failure_reason: Some("Insufficient funds".into()),
            ..Default::default()
        };
        assert_eq!(
            activity_row_subtitle(&base_row("payment", -500, "failed", None), Some(&failed_meta)),
            Some("Insufficient funds".into())
        );
        // Event row with non-wallet origin -> origin
        let mut ev = base_row("connect", 0, "confirmed", Some("https://arcade.example"));
        ev.direction = "in".into();
        assert_eq!(
            activity_row_subtitle(&ev, None),
            Some("https://arcade.example".into())
        );
        // Item row -> item_app
        let item_meta = ActivityDisplayMeta {
            is_item: true,
            item_app: Some("Haste Arcade".into()),
            ..Default::default()
        };
        assert_eq!(
            activity_row_subtitle(&base_row("item", 1, "confirmed", None), Some(&item_meta)),
            Some("Haste Arcade".into())
        );
        // Native non-BSV coin row -> On <Chain>
        let ltc_meta = ActivityDisplayMeta {
            method: Some("ltc-receive".into()),
            ..Default::default()
        };
        assert_eq!(
            activity_row_subtitle(&base_row("ltc-receive", 1000, "confirmed", None), Some(&ltc_meta)),
            Some("On Litecoin".into())
        );
    }

    #[cfg(feature = "aeon")]
    #[test]
    fn activity_icon_cluster_places_all_four_corner_subscripts_without_overlap() {
        use aeon_native::AeonNativeSession;
        use crate::css_scope::{PLATFORM, ROOT_CLASSES, SCOPED_SHEETS};
        use crate::theme::{build_theme_override_css, read_resolved_theme};

        #[component]
        fn Scene() -> Element {
            let resolved = read_resolved_theme();
            let override_css = build_theme_override_css(&resolved);
            let sheets: &str = &SCOPED_SHEETS;
            let row = ActivityRow {
                activity_id: "act-batch-1".into(),
                txid: Some("a".repeat(64)),
                kind: "spent".into(),
                direction: "out".into(),
                satoshis: -1000,
                status: "pending".into(),
                title: "Sent 5 Pixel Foxes".into(),
                counterparty: None,
                app_origin: Some("https://market.example".into()),
                sort_ts_ms: 1,
            };
            let meta = ActivityDisplayMeta {
                method: Some("market-list".into()),
                is_item: true,
                batch_count: 5,
                ..Default::default()
            };
            let own = AccountProfileView {
                identity_key: "02".repeat(33),
                name: "Alice".into(),
                description: String::new(),
                image_data_url: None,
            };
            rsx! {
                style { "{sheets}" }
                style { "{override_css}" }
                div { class: ROOT_CLASSES, "data-hc": "", "data-aeon-mode": resolved.mode.as_str(), "data-aeon-platform": PLATFORM,
                    div { style: "padding: 24px;",
                        HistoryIconCluster { row, meta: Some(meta), own_profile: Some(own) }
                    }
                }
            }
        }

        let dom = VirtualDom::new(Scene);
        let session = AeonNativeSession::from_virtual_dom(dom, 320.0, 200.0);
        let rect_of = |needle: &str| {
            session
                .tree
                .nodes
                .iter()
                .flatten()
                .find(|n| n.attr("class").is_some_and(|c| c.split_ascii_whitespace().any(|t| t == needle)))
                .and_then(|n| session.layout.get(n.id).map(|l| l.abs_rect))
                .unwrap_or_else(|| panic!("missing node with class `{needle}`"))
        };

        let icon = rect_of("history-icon");
        let top_left = rect_of("history-batch-count");
        let top_right = rect_of("history-pending-mark");
        let bottom_left = rect_of("history-app-badge");
        let bottom_right = rect_of("history-action-badge");

        assert!(top_left.x < icon.x && top_left.y < icon.y, "top-left batch count misplaced: {top_left:?} vs {icon:?}");
        assert!(top_right.x > icon.x && top_right.y < icon.y, "top-right pending mark misplaced: {top_right:?} vs {icon:?}");
        assert!(bottom_left.x < icon.x && bottom_left.y > icon.y, "bottom-left app/profile badge misplaced: {bottom_left:?} vs {icon:?}");
        assert!(bottom_right.x > icon.x && bottom_right.y > icon.y, "bottom-right action badge misplaced: {bottom_right:?} vs {icon:?}");
        // No corner overlaps any other corner
        assert!(top_left.x + top_left.width <= top_right.x);
        assert!(bottom_left.x + bottom_left.width <= bottom_right.x);
        assert!(top_left.y + top_left.height <= bottom_left.y);
        assert!(top_right.y + top_right.height <= bottom_right.y);
    }

    #[test]
    fn payment_details_and_feed_render_nft_batch_and_token_metadata() {
        #[component]
        fn Scene() -> Element {
            let mut snap = WalletSnapshot::default();
            let nft_row = ActivityRow {
                activity_id: "tx:nft1".into(),
                txid: Some("aa".repeat(32)),
                kind: "tx".into(),
                direction: "in".into(),
                satoshis: 0,
                status: "mined".into(),
                title: "2 Pixel Foxes".into(),
                counterparty: None,
                app_origin: None,
                sort_ts_ms: 1_700_000_000_000,
            };
            let tok_row = ActivityRow {
                activity_id: "tx:tok1".into(),
                txid: Some("bb".repeat(32)),
                kind: "mint-token".into(),
                direction: "in".into(),
                satoshis: 1,
                status: "mined".into(),
                title: "Minted REF".into(),
                counterparty: None,
                app_origin: None,
                sort_ts_ms: 1_700_000_001_000,
            };
            let mut meta_map = std::collections::HashMap::new();
            meta_map.insert(
                "tx:nft1".to_string(),
                ActivityDisplayMeta {
                    method: Some("receive-collectable".into()),
                    is_item: true,
                    item_name: Some("Pixel Fox #1".into()),
                    item_app: Some("Pixel Foxes".into()),
                    item_origin: Some(format!("{}_0", "aa".repeat(32))),
                    item_proven: true,
                    note: Some("Import 1Sat ordinal".into()),
                    batch_count: 2,
                    assets: vec![
                        crate::state::ActivityAssetDetail {
                            name: "Pixel Fox #1".into(),
                            origin: Some(format!("{}_0", "aa".repeat(32))),
                            ..Default::default()
                        },
                        crate::state::ActivityAssetDetail {
                            name: "Pixel Fox #2".into(),
                            origin: Some(format!("{}_1", "aa".repeat(32))),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
            );
            meta_map.insert(
                "tx:tok1".to_string(),
                ActivityDisplayMeta {
                    method: Some("mint-token".into()),
                    is_item: true,
                    is_token: true,
                    token_id: Some(format!("{}_0", "bb".repeat(32))),
                    token_symbol: Some("REF".into()),
                    token_amount_display: Some("1,000 REF".into()),
                    ..Default::default()
                },
            );
            snap.activity = std::sync::Arc::new(vec![tok_row, nft_row]);
            snap.activity_meta = std::sync::Arc::new(meta_map);
            snap.activity_total = 2;
            let nav_sec = use_signal(|| NavSection::Activity);
            let nav_ch = use_signal(|| Option::<NavChild>::None);
            let toast = use_signal(|| Option::<ToastNotice>::None);
            rsx! {
                div {
                    ActivityFeed {
                        snap: snap.clone(),
                        title: "Activity".to_string(),
                        embedded: true,
                        show_view_all: false,
                        currency: DisplayCurrency::Usd,
                        fiat_code: FiatCode::Usd,
                        fx_rates: FxRates::default(),
                        nav_section: nav_sec,
                        nav_child: nav_ch,
                    }
                    PaymentDetailsPanel {
                        entry_id: "tx:nft1".to_string(),
                        chain: "main".to_string(),
                        snap: snap.clone(),
                        currency: DisplayCurrency::Usd,
                        fiat_code: FiatCode::Usd,
                        fx_rates: FxRates::default(),
                        toast,
                    }
                    PaymentDetailsPanel {
                        entry_id: "tx:tok1".to_string(),
                        chain: "main".to_string(),
                        snap,
                        currency: DisplayCurrency::Usd,
                        fiat_code: FiatCode::Usd,
                        fx_rates: FxRates::default(),
                        toast,
                    }
                }
            }
        }
        let mut dom = VirtualDom::new(Scene);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("+1,000 REF"), "token amount must render in feed and details");
        assert!(html.contains("Minted 1,000 REF"), "token row title must match TS activityEntryTitle");
        assert!(html.contains("Token ID"), "token details must show Token ID");
        assert!(html.contains("Imported 2 Pixel Foxes"), "NFT batch title must carry TS verb + series count");
        assert!(html.contains(">Item<"), "NFT batch right-side amount must match TS Item label");
        assert!(html.contains("Verified (1sat)"), "NFT details must show 1sat verification status");
        assert!(html.contains("Items in this transaction (2)"), "NFT batch details must list all moved assets");
        assert!(html.contains("Pixel Fox #2"), "breakdown must include second batch asset");
        assert!(html.contains("Import 1Sat ordinal"), "original description must be preserved as Note");
    }

    #[test]
    fn history_icon_cluster_omits_zero_badge_for_raw_pubkey_counterparty() {
        #[component]
        fn RawPubkeyScene() -> Element {
            let row = ActivityRow {
                activity_id: "act-rx-raw".into(),
                txid: Some("c".repeat(64)),
                kind: "earned".into(),
                direction: "in".into(),
                satoshis: 100_000,
                status: "completed".into(),
                title: "Received 100000 sats".into(),
                counterparty: Some(format!("02{}", "ab".repeat(32))),
                app_origin: None,
                sort_ts_ms: 1,
            };
            rsx! { HistoryIconCluster { row, meta: None, own_profile: None } }
        }
        let mut dom = VirtualDom::new(RawPubkeyScene);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(!html.contains("history-app-badge"), "unresolved pubkey counterparty must not render a 0 badge: {html}");

        #[component]
        fn NamedSenderScene() -> Element {
            let row = ActivityRow {
                activity_id: "act-rx-named".into(),
                txid: Some("d".repeat(64)),
                kind: "earned".into(),
                direction: "in".into(),
                satoshis: 100_000,
                status: "completed".into(),
                title: "Received 100000 sats".into(),
                counterparty: Some(format!("02{}", "ab".repeat(32))),
                app_origin: None,
                sort_ts_ms: 1,
            };
            let meta = ActivityDisplayMeta {
                sender_name: Some("Alice".into()),
                ..Default::default()
            };
            rsx! { HistoryIconCluster { row, meta: Some(meta), own_profile: None } }
        }
        let mut dom2 = VirtualDom::new(NamedSenderScene);
        dom2.rebuild_in_place();
        let html2 = dioxus_ssr::render(&dom2);
        assert!(!html2.contains("history-app-badge"), "bottom-left subscript must be app-based, not sender profile: {html2}");

        #[component]
        fn AppOriginScene() -> Element {
            let row = ActivityRow {
                activity_id: "act-app-1".into(),
                txid: Some("e".repeat(64)),
                kind: "spent".into(),
                direction: "out".into(),
                satoshis: -5_000,
                status: "completed".into(),
                title: "Paid app".into(),
                counterparty: None,
                app_origin: Some("https://app.example".into()),
                sort_ts_ms: 1,
            };
            rsx! { HistoryIconCluster { row, meta: None, own_profile: None } }
        }
        let mut dom3 = VirtualDom::new(AppOriginScene);
        dom3.rebuild_in_place();
        let html3 = dioxus_ssr::render(&dom3);
        assert!(html3.contains("history-app-badge"), "app_origin must render app-based subscript: {html3}");
        assert!(html3.contains("App: app.example"), "app subscript must label app origin: {html3}");

        #[component]
        fn DetailsIdentityScene() -> Element {
            let mut snap = WalletSnapshot::default();
            snap.own_profile = Some(AccountProfileView {
                identity_key: format!("03{}", "cd".repeat(32)),
                name: "Bob".into(),
                description: String::new(),
                image_data_url: None,
            });
            let row = ActivityRow {
                activity_id: "tx:id1".into(),
                txid: Some("f".repeat(64)),
                kind: "earned".into(),
                direction: "in".into(),
                satoshis: 100_000,
                status: "completed".into(),
                title: "Received 100000 sats".into(),
                counterparty: Some(format!("02{}", "ab".repeat(32))),
                app_origin: Some("https://app.example".into()),
                sort_ts_ms: 1_700_000_000_000,
            };
            let mut meta_map = std::collections::HashMap::new();
            meta_map.insert(
                "tx:id1".to_string(),
                ActivityDisplayMeta {
                    sender_name: Some("Alice".into()),
                    batch_count: 3,
                    ..Default::default()
                },
            );
            snap.activity = std::sync::Arc::new(vec![row]);
            snap.activity_meta = std::sync::Arc::new(meta_map);
            let toast = use_signal(|| Option::<ToastNotice>::None);
            rsx! {
                PaymentDetailsPanel {
                    entry_id: "tx:id1".to_string(),
                    chain: "main".to_string(),
                    snap,
                    currency: DisplayCurrency::Usd,
                    fiat_code: FiatCode::Usd,
                    fx_rates: FxRates::default(),
                    toast,
                }
            }
        }
        let mut dom4 = VirtualDom::new(DetailsIdentityScene);
        dom4.rebuild_in_place();
        let html4 = dioxus_ssr::render(&dom4);
        assert!(html4.contains("Identity") && html4.contains("Bob"), "tx details must show wallet identity: {html4}");
        assert!(html4.contains("From") && html4.contains("Alice"), "tx details must show sender identity: {html4}");
        assert!(html4.contains("Action") && html4.contains("Receive"), "tx details must show action subscript label: {html4}");
        assert!(html4.contains("Batch") && html4.contains("3 items"), "tx details must show batch subscript count: {html4}");
        assert!(html4.contains("app.example") && html4.contains("app-avatar-xs"), "tx details must show app icon and origin: {html4}");
    }

    #[test]
    fn payment_details_formats_proven_rejected_sync_error_without_raw_status() {
        let row = ActivityRow {
            activity_id: "tx:sync1".into(),
            txid: Some("83ba91a5f9ebebddcfac3dc048f089550b3fbdc8172848c7615f2379ae87ec67".into()),
            kind: "send".into(),
            direction: "out".into(),
            satoshis: -1_000_050,
            status: "proven_rejected".into(),
            title: "Send 1000000 sats".into(),
            counterparty: None,
            app_origin: None,
            sort_ts_ms: now_ms(),
        };
        let reason = "SERVICE_UNAVAILABLE (50): [ProcessTransaction][83ba91a5f9ebebddcfac3dc048f089550b3fbdc8172848c7615f2379ae87ec67] node is syncing, or not yet known to be past its highest checkpoint, and accepts no unmined transactions until it is";
        let meta = ActivityDisplayMeta {
            failure_reason: Some(reason.into()),
            tx_status: Some("proven_rejected".into()),
            arc_status: Some("REJECTED".into()),
            has_beef: true,
            ..Default::default()
        };
        assert_eq!(activity_status_label(&row, Some(&meta)), "Invalidated");
        assert!(activity_can_rebroadcast(&row, Some(&meta)));
        let inv = activity_invalidation_reason(&row, Some(&meta)).unwrap();
        assert!(inv.contains("temporarily syncing"), "expected plain sync explanation, got: {inv}");

        // With a conflict_txid, rebroadcast must remain blocked.
        let mut conflicted = meta.clone();
        conflicted.conflict_txid = Some("aa".repeat(32));
        assert!(!activity_can_rebroadcast(&row, Some(&conflicted)));

        #[component]
        fn RejectedScene() -> Element {
            let mut snap = WalletSnapshot::default();
            let row = ActivityRow {
                activity_id: "tx:sync1".into(),
                txid: Some("83ba91a5f9ebebddcfac3dc048f089550b3fbdc8172848c7615f2379ae87ec67".into()),
                kind: "send".into(),
                direction: "out".into(),
                satoshis: -1_000_050,
                status: "proven_rejected".into(),
                title: "Send 1000000 sats".into(),
                counterparty: None,
                app_origin: None,
                sort_ts_ms: now_ms(),
            };
            let mut meta_map = std::collections::HashMap::new();
            meta_map.insert(
                "tx:sync1".to_string(),
                ActivityDisplayMeta {
                    failure_reason: Some("SERVICE_UNAVAILABLE (50): [ProcessTransaction][83ba91a5f9ebebddcfac3dc048f089550b3fbdc8172848c7615f2379ae87ec67] node is syncing, or not yet known to be past its highest checkpoint, and accepts no unmined transactions until it is".into()),
                    tx_status: Some("proven_rejected".into()),
                    arc_status: Some("REJECTED".into()),
                    has_beef: true,
                    ..Default::default()
                },
            );
            snap.activity = std::sync::Arc::new(vec![row]);
            snap.activity_meta = std::sync::Arc::new(meta_map);
            let toast = use_signal(|| Option::<ToastNotice>::None);
            rsx! {
                PaymentDetailsPanel {
                    entry_id: "tx:sync1".to_string(),
                    chain: "main".to_string(),
                    snap,
                    currency: DisplayCurrency::Usd,
                    fiat_code: FiatCode::Usd,
                    fx_rates: FxRates::default(),
                    toast,
                }
            }
        }
        let mut dom = VirtualDom::new(RejectedScene);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(!html.contains("proven_rejected"), "raw proven_rejected must not appear in PaymentDetailsPanel: {html}");
        assert!(!html.contains("Reclaim funds"), "manual Reclaim funds must not exist in PaymentDetailsPanel: {html}");
        assert!(html.contains("Invalidated"), "human-readable Invalidated status must render");
        assert!(html.contains("temporarily syncing"), "plain-language syncing cause must render");
    }

    #[test]
    fn payment_details_shows_double_spent_status_and_flagged_inputs_without_manual_reclaim() {
        let conflict_tx = "aa".repeat(32);
        let ds_outpoint = format!("{}_3", "bb".repeat(32));
        let row = ActivityRow {
            activity_id: "tx:ds1".into(),
            txid: Some("cc".repeat(32)),
            kind: "send".into(),
            direction: "out".into(),
            satoshis: -50_000,
            status: "invalidated".into(),
            title: "Send 50000 sats".into(),
            counterparty: None,
            app_origin: None,
            sort_ts_ms: now_ms(),
        };
        let meta = ActivityDisplayMeta {
            failure_reason: Some(format!("UTXO_SPENT (70): {}:3 utxo already spent by tx {conflict_tx}[0]", "bb".repeat(32))),
            tx_status: Some("invalidated".into()),
            arc_status: Some("DOUBLE_SPEND_ATTEMPTED".into()),
            conflict_txid: Some(conflict_tx.clone()),
            double_spent_outpoints: vec![ds_outpoint.clone()],
            has_beef: true,
            ..Default::default()
        };
        assert!(activity_is_double_spent(&row, Some(&meta)));
        assert_eq!(activity_status_label(&row, Some(&meta)), "Double-spent");
        assert!(!activity_can_rebroadcast(&row, Some(&meta)), "double-spent tx must not offer rebroadcast");

        #[component]
        fn DoubleSpentScene() -> Element {
            let mut snap = WalletSnapshot::default();
            let conflict_tx = "aa".repeat(32);
            let ds_outpoint = format!("{}_3", "bb".repeat(32));
            let row = ActivityRow {
                activity_id: "tx:ds1".into(),
                txid: Some("cc".repeat(32)),
                kind: "send".into(),
                direction: "out".into(),
                satoshis: -50_000,
                status: "invalidated".into(),
                title: "Send 50000 sats".into(),
                counterparty: None,
                app_origin: None,
                sort_ts_ms: now_ms(),
            };
            let mut meta_map = std::collections::HashMap::new();
            meta_map.insert(
                "tx:ds1".to_string(),
                ActivityDisplayMeta {
                    failure_reason: Some(format!("UTXO_SPENT (70): {}:3 utxo already spent by tx {conflict_tx}[0]", "bb".repeat(32))),
                    tx_status: Some("invalidated".into()),
                    arc_status: Some("DOUBLE_SPEND_ATTEMPTED".into()),
                    conflict_txid: Some(conflict_tx),
                    double_spent_outpoints: vec![ds_outpoint],
                    has_beef: true,
                    ..Default::default()
                },
            );
            snap.activity = std::sync::Arc::new(vec![row]);
            snap.activity_meta = std::sync::Arc::new(meta_map);
            let toast = use_signal(|| Option::<ToastNotice>::None);
            rsx! {
                PaymentDetailsPanel {
                    entry_id: "tx:ds1".to_string(),
                    chain: "main".to_string(),
                    snap,
                    currency: DisplayCurrency::Usd,
                    fiat_code: FiatCode::Usd,
                    fx_rates: FxRates::default(),
                    toast,
                }
            }
        }
        let mut dom = VirtualDom::new(DoubleSpentScene);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("Double-spent — conflicting inputs flagged"), "double-spend banner must render: {html}");
        assert!(html.contains("Double-spent inputs"), "flagged inputs row must render: {html}");
        assert!(html.contains("Inspect conflicting tx"), "conflict explorer action must render: {html}");
        assert!(!html.contains("Reclaim funds"), "manual Reclaim funds must not render: {html}");
        assert!(!html.contains("Retry broadcast now"), "double-spent tx must not render Retry broadcast: {html}");
    }

    #[test]
    fn payment_details_hides_rebroadcast_on_confirmed_transactions() {
        let txid = "dd".repeat(32);
        let make_row = |status: &str| ActivityRow {
            activity_id: "tx:conf1".into(),
            txid: Some(txid.clone()),
            kind: "send".into(),
            direction: "out".into(),
            satoshis: -25_000,
            status: status.into(),
            title: "Send 25000 sats".into(),
            counterparty: None,
            app_origin: None,
            sort_ts_ms: now_ms(),
        };

        // 1. Confirmed via block_height even with stale proven_rejected + transient syncing error + BEEF + queued outbox.
        let stale_rejected_but_mined = ActivityDisplayMeta {
            tx_status: Some("proven_rejected".into()),
            arc_status: Some("REJECTED".into()),
            failure_reason: Some("SERVICE_UNAVAILABLE (50): node is syncing".into()),
            block_height: Some(900_019),
            has_beef: true,
            outbox_status: Some("queued".into()),
            ..Default::default()
        };
        let row_rej = make_row("proven_rejected");
        assert!(activity_is_confirmed(&row_rej, Some(&stale_rejected_but_mined)));
        assert_eq!(activity_lifecycle_state(&row_rej, Some(&stale_rejected_but_mined)), "settled");
        assert!(!activity_can_rebroadcast(&row_rej, Some(&stale_rejected_but_mined)));

        // 2. Confirmed via arc_status == MINED while row status is still signed/queued.
        let arc_mined = ActivityDisplayMeta {
            tx_status: Some("signed".into()),
            arc_status: Some("MINED".into()),
            has_beef: true,
            outbox_status: Some("queued".into()),
            ..Default::default()
        };
        let row_signed = make_row("signed");
        assert!(activity_is_confirmed(&row_signed, Some(&arc_mined)));
        assert_eq!(activity_lifecycle_state(&row_signed, Some(&arc_mined)), "settled");
        assert!(!activity_can_rebroadcast(&row_signed, Some(&arc_mined)));

        // 3. Confirmed via row status even when meta.tx_status is stale proven_rejected.
        let row_confirmed = make_row("confirmed");
        let stale_meta = ActivityDisplayMeta {
            tx_status: Some("proven_rejected".into()),
            has_beef: true,
            outbox_status: Some("queued".into()),
            ..Default::default()
        };
        assert!(activity_is_confirmed(&row_confirmed, Some(&stale_meta)));
        assert_eq!(activity_lifecycle_state(&row_confirmed, Some(&stale_meta)), "settled");
        assert!(!activity_can_rebroadcast(&row_confirmed, Some(&stale_meta)));

        // 4. Genuine reorg-orphaned tx with historical block_height remains eligible for rebroadcast.
        let row_orphan = make_row("reorg_orphaned");
        let orphan_meta = ActivityDisplayMeta {
            tx_status: Some("reorg_orphaned".into()),
            block_height: Some(900_000),
            has_beef: true,
            ..Default::default()
        };
        assert!(!activity_is_confirmed(&row_orphan, Some(&orphan_meta)));
        assert_eq!(activity_lifecycle_state(&row_orphan, Some(&orphan_meta)), "orphaned");
        assert!(activity_can_rebroadcast(&row_orphan, Some(&orphan_meta)));

        // 5. Render check: PaymentDetailsPanel must not render "Retry broadcast now" when confirmed.
        #[component]
        fn ConfirmedScene() -> Element {
            let mut snap = WalletSnapshot::default();
            let row = ActivityRow {
                activity_id: "tx:conf1".into(),
                txid: Some("dd".repeat(32)),
                kind: "send".into(),
                direction: "out".into(),
                satoshis: -25_000,
                status: "proven_rejected".into(),
                title: "Send 25000 sats".into(),
                counterparty: None,
                app_origin: None,
                sort_ts_ms: now_ms(),
            };
            let mut meta_map = std::collections::HashMap::new();
            meta_map.insert(
                "tx:conf1".to_string(),
                ActivityDisplayMeta {
                    tx_status: Some("proven_rejected".into()),
                    arc_status: Some("REJECTED".into()),
                    failure_reason: Some("SERVICE_UNAVAILABLE (50): node is syncing".into()),
                    block_height: Some(900_019),
                    has_beef: true,
                    outbox_status: Some("queued".into()),
                    ..Default::default()
                },
            );
            snap.activity = std::sync::Arc::new(vec![row]);
            snap.activity_meta = std::sync::Arc::new(meta_map);
            let toast = use_signal(|| Option::<ToastNotice>::None);
            rsx! {
                PaymentDetailsPanel {
                    entry_id: "tx:conf1".to_string(),
                    chain: "main".to_string(),
                    snap,
                    currency: DisplayCurrency::Usd,
                    fiat_code: FiatCode::Usd,
                    fx_rates: FxRates::default(),
                    toast,
                }
            }
        }
        let mut dom = VirtualDom::new(ConfirmedScene);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(!html.contains("Retry broadcast now"), "confirmed tx must not render Retry broadcast: {html}");
        assert!(html.contains("Confirmed · block #900019"), "confirmed status must render: {html}");
    }

    #[cfg(feature = "aeon")]
    #[test]
    fn payment_details_long_unbroken_reason_never_clips_or_scrolls_horizontally() {
        use aeon_native::AeonNativeSession;
        use crate::css_scope::{PLATFORM, ROOT_CLASSES, SCOPED_SHEETS};
        use crate::theme::{build_theme_override_css, read_resolved_theme};

        #[component]
        fn Scene() -> Element {
            let resolved = read_resolved_theme();
            let override_css = build_theme_override_css(&resolved);
            let sheets: &str = &SCOPED_SHEETS;
            let mut snap = WalletSnapshot::default();
            let row = ActivityRow {
                activity_id: "tx:sync1".into(),
                txid: Some("83ba91a5f9ebebddcfac3dc048f089550b3fbdc8172848c7615f2379ae87ec67".into()),
                kind: "send".into(),
                direction: "out".into(),
                satoshis: -1_000_050,
                status: "proven_rejected".into(),
                title: "Send 1000000 sats".into(),
                counterparty: None,
                app_origin: None,
                sort_ts_ms: now_ms(),
            };
            let mut meta_map = std::collections::HashMap::new();
            meta_map.insert(
                "tx:sync1".to_string(),
                ActivityDisplayMeta {
                    failure_reason: Some("SERVICE_UNAVAILABLE (50): [ProcessTransaction][83ba91a5f9ebebddcfac3dc048f089550b3fbdc8172848c7615f2379ae87ec67] node is syncing, or not yet known to be past its highest checkpoint, and accepts no unmined transactions until it is".into()),
                    tx_status: Some("proven_rejected".into()),
                    arc_status: Some("REJECTED".into()),
                    has_beef: true,
                    ..Default::default()
                },
            );
            snap.activity = std::sync::Arc::new(vec![row]);
            snap.activity_meta = std::sync::Arc::new(meta_map);
            let toast = use_signal(|| Option::<ToastNotice>::None);
            rsx! {
                style { "{sheets}" }
                style { "{override_css}" }
                div {
                    class: ROOT_CLASSES,
                    "data-hc": "",
                    "data-aeon-mode": resolved.mode.as_str(),
                    "data-aeon-platform": PLATFORM,
                    style: "display:flex;flex-direction:column;width:100%;height:100%;",
                    div { class: "nav-child-body",
                        PaymentDetailsPanel {
                            entry_id: "tx:sync1".to_string(),
                            chain: "main".to_string(),
                            snap,
                            currency: DisplayCurrency::Usd,
                            fiat_code: FiatCode::Usd,
                            fx_rates: FxRates::default(),
                            toast,
                        }
                    }
                }
            }
        }

        for (label, width) in [("desktop-stage", 700.0f32), ("compact", 420.0f32)] {
            let dom = VirtualDom::new(Scene);
            let session = AeonNativeSession::from_virtual_dom(dom, width, 700.0);
            let panel_node = session
                .tree
                .nodes
                .iter()
                .flatten()
                .find(|n| n.attr("class").is_some_and(|c| c.split_ascii_whitespace().any(|t| t == "payment-details")))
                .expect("payment-details node");
            let panel_rect = session.layout.get(panel_node.id).unwrap().abs_rect;
            assert!(
                panel_node.scroll.max_scroll_x() <= 1.0,
                "{label}: payment-details must not scroll horizontally, got max_scroll_x={}",
                panel_node.scroll.max_scroll_x()
            );
            for needle in ["payment-details-hero", "payment-details-amount", "payment-details-meta"] {
                let child = session
                    .tree
                    .nodes
                    .iter()
                    .flatten()
                    .find(|n| n.attr("class").is_some_and(|c| c.split_ascii_whitespace().any(|t| t == needle)))
                    .unwrap_or_else(|| panic!("{label}: missing {needle}"));
                let rect = session.layout.get(child.id).unwrap().abs_rect;
                assert!(
                    rect.x >= panel_rect.x - 0.5,
                    "{label}: {needle} clipped on left: {rect:?} vs {panel_rect:?}"
                );
                assert!(
                    rect.x + rect.width <= panel_rect.x + panel_rect.width + 2.0,
                    "{label}: {needle} overflows right: {rect:?} vs {panel_rect:?}"
                );
            }
            // Every text node inside payment-details-meta must stay within the panel width.
            for n in session.tree.nodes.iter().flatten() {
                if let Some(txt) = n.text() {
                    if txt.contains("SERVICE_UNAVAILABLE") || txt.contains("83ba91a5") {
                        let rect = session.layout.get(n.id).unwrap().abs_rect;
                        assert!(
                            rect.x >= panel_rect.x && rect.x + rect.width <= panel_rect.x + panel_rect.width + 2.0,
                            "{label}: long error text overflows payment-details: {rect:?} vs {panel_rect:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn activity_labels_match_ts_recent_activity_parity() {
        let row = |kind: &str, dir: &str, sats: i64, status: &str, title: &str, cp: Option<&str>, origin: Option<&str>| ActivityRow {
            activity_id: "r1".into(),
            txid: Some("aa".repeat(32)),
            kind: kind.into(),
            direction: dir.into(),
            satoshis: sats,
            status: status.into(),
            title: title.into(),
            counterparty: cp.map(ToString::to_string),
            app_origin: origin.map(ToString::to_string),
            sort_ts_ms: 1_700_000_000_000,
        };

        // Default coin rows match TS Sent coins / Received coins
        assert_eq!(activity_row_title(&row("payment", "out", -5000, "confirmed", "Sent BSV", None, None), None), "Sent coins");
        assert_eq!(activity_row_title(&row("payment", "in", 5000, "confirmed", "Received BSV", None, None), None), "Received coins");

        // Burn classification & titles (new + legacy burn records)
        let burn_cp = crate::bnt_native::BNT_BURN_HOLDER;
        let legacy_burn_item = ActivityDisplayMeta {
            method: Some("send-collectable".into()),
            is_item: true,
            item_name: Some("11".into()),
            ..Default::default()
        };
        let legacy_burn_row = row("send-collectable", "out", -1, "complete", "Burned 11", Some(burn_cp), None);
        assert_eq!(activity_row_title(&legacy_burn_row, Some(&legacy_burn_item)), "Burned 11");
        assert_eq!(action_mark(&legacy_burn_row, Some(&legacy_burn_item)), Some("burn"));
        assert_eq!(activity_row_title(&row("burn", "out", -100, "confirmed", "Burn 11", Some("$ash"), None), None), "Burned to $ash");
        assert_eq!(activity_row_title(&row("transfer-bnt", "out", -100, "confirmed", "Burn 11", Some(burn_cp), None), None), "Burned 11");

        // Verification checkmark phase expires cleanly after brief window
        assert_eq!(VERIFY_CHECK_VISIBLE_MS, 1_100);
        assert_eq!(verify_mark_phase(false, true, "confirmed", true, false), Some("done"));
        assert_eq!(verify_mark_phase(false, true, "confirmed", true, true), None);
        assert_eq!(verify_mark_phase(false, true, "verifying", true, true), Some("busy"));
        assert_eq!(verify_mark_phase(true, true, "confirmed", true, false), None);

        // Recipient & self-send labels
        assert_eq!(activity_row_title(&row("payment", "out", -5000, "confirmed", "Sent BSV", Some("$bob"), None), None), "Sent to $bob");
        assert_eq!(activity_row_title(&row("payment", "out", -5000, "confirmed", "Sent BSV", Some("me"), None), None), "Sent to myself");
        assert_eq!(activity_row_title(&row("payment", "in", 5000, "confirmed", "Received BSV", Some("$alice"), None), None), "Received from $alice");

        // External app payment fallback
        assert_eq!(activity_row_title(&row("payment", "out", -5000, "confirmed", "", None, Some("https://www.market.handcash.io/buy")), None), "Paid market.handcash.io");
        assert_eq!(activity_row_title(&row("payment", "in", 5000, "confirmed", "", None, Some("https://market.handcash.io")), None), "From market.handcash.io");

        // Collectable & batch titles always carry TS verbs
        let item_meta = ActivityDisplayMeta {
            method: Some("send-collectable".into()),
            is_item: true,
            item_name: Some("Pixel Fox #1".into()),
            ..Default::default()
        };
        assert_eq!(activity_row_title(&row("item", "out", -1, "confirmed", "Pixel Fox #1", None, None), Some(&item_meta)), "Sent Pixel Fox #1");
        assert_eq!(signed_amount_label(&row("item", "out", -1, "confirmed", "Pixel Fox #1", None, None), Some(&item_meta), DisplayCurrency::Usd, FiatCode::Usd, &FxRates::default()), "Item");

        // Event amount labels match TS eventAmountLabel
        assert_eq!(signed_amount_label(&row("connect", "event", 0, "confirmed", "Connected", None, Some("app.io")), None, DisplayCurrency::Usd, FiatCode::Usd, &FxRates::default()), "Connected");
        assert_eq!(signed_amount_label(&row("approve", "event", 0, "confirmed", "Approved", None, Some("app.io")), None, DisplayCurrency::Usd, FiatCode::Usd, &FxRates::default()), "Approved");
        assert_eq!(signed_amount_label(&row("deny", "event", 0, "confirmed", "Denied", None, Some("app.io")), None, DisplayCurrency::Usd, FiatCode::Usd, &FxRates::default()), "Denied");
        assert_eq!(signed_amount_label(&row("market-list", "event", 0, "confirmed", "Listed", None, None), None, DisplayCurrency::Usd, FiatCode::Usd, &FxRates::default()), "Listed");
        assert_eq!(signed_amount_label(&row("utxo-heal", "event", 0, "confirmed", "Heal", None, None), None, DisplayCurrency::Usd, FiatCode::Usd, &FxRates::default()), "Heal");
        assert_eq!(signed_amount_label(&row("proveCertificate", "event", 0, "confirmed", "", None, Some("app.io")), None, DisplayCurrency::Usd, FiatCode::Usd, &FxRates::default()), "Proof");
        assert_eq!(signed_amount_label(&row("createSignature", "event", 0, "confirmed", "", None, Some("app.io")), None, DisplayCurrency::Usd, FiatCode::Usd, &FxRates::default()), "Signed");
        assert_eq!(signed_amount_label(&row("solana:signMessage", "event", 0, "confirmed", "", None, Some("app.io")), None, DisplayCurrency::Usd, FiatCode::Usd, &FxRates::default()), "Signed");
        assert_eq!(activity_row_title(&row("connect", "event", 0, "confirmed", "", None, Some("https://market.example")), None), "Connected market.example");
        assert_eq!(activity_row_title(&row("proveCertificate", "event", 0, "confirmed", "Action", None, Some("https://market.example")), None), "Proved certificate");
        assert_eq!(activity_row_title(&row("device-added", "event", 0, "confirmed", "", None, None), None), "Added device");

        // Invalidated overrides amount slot
        assert_eq!(signed_amount_label(&row("payment", "out", -5000, "invalidated", "Sent BSV", None, None), None, DisplayCurrency::Usd, FiatCode::Usd, &FxRates::default()), "Invalidated");

        // BSV significant formatting matches TS formatBsvSignificant
        assert_eq!(format_bsv_significant(500, 4), "500 sats");
        assert_eq!(format_bsv_significant(9_999, 4), "9,999 sats");
        assert_eq!(format_bsv_significant(10_000, 4), "0.0001 BSV");
        assert_eq!(format_bsv_significant(12_345_678, 4), "0.1235 BSV");

        // Relative timestamps match TS formatWhen
        let now = 1_750_000_000_000i64;
        assert_eq!(format_activity_when(now - 10_000, now), "Just now");
        assert_eq!(format_activity_when(now - 60_000, now), "1 minute ago");
        assert_eq!(format_activity_when(now - 5 * 60_000, now), "5 minutes ago");
        assert_eq!(format_activity_when(now - 3_600_000, now), "1 hour ago");

        // HC-S44-01: unrecognized/empty statuses default to Unconfirmed (never Confirmed),
        // and pending rows never default to Confirmed.
        let unknown_row = row("payment", "in", 5000, "", "Incoming", None, None);
        assert_eq!(activity_lifecycle_state(&unknown_row, None), "pending");
        assert_eq!(activity_status_label(&unknown_row, None), "Unconfirmed");
        assert_eq!(activity_row_state_label(&unknown_row, None).as_deref(), Some("Unconfirmed"));
        let unrecognized_row = row("payment", "in", 5000, "unknown_future_state", "Incoming", None, None);
        assert_eq!(activity_lifecycle_state(&unrecognized_row, None), "pending");
        assert_eq!(activity_status_label(&unrecognized_row, None), "Unconfirmed");
        let pending_row = row("payment", "out", -5000, "pending", "Outgoing", None, None);
        assert_eq!(activity_lifecycle_state(&pending_row, None), "signed");
        assert_eq!(activity_status_label(&pending_row, None), "Signed");
        // Incoming and minted items in broadcast/accepted state must not say Sent.
        let outgoing_sent = row("payment", "out", -5000, "broadcast", "Outgoing", None, None);
        assert_eq!(activity_status_label(&outgoing_sent, None), "Sent");
        assert_eq!(crate::activity_display::activity_status_label(&outgoing_sent, None), "Sent");
        let incoming_item = row("item", "in", 1, "broadcast", "Candy Cane", None, None);
        let incoming_item_meta = ActivityDisplayMeta {
            is_item: true,
            is_token: true,
            token_amount_display: Some("1".into()),
            arc_status: Some("SENT_TO_NETWORK".into()),
            ..Default::default()
        };
        assert_eq!(activity_status_label(&incoming_item, Some(&incoming_item_meta)), "Unconfirmed");
        assert_eq!(crate::activity_display::activity_status_label(&incoming_item, Some(&incoming_item_meta)), "Unconfirmed");
        let minted_item = row("bnt-mint", "out", -120, "broadcast", "Candy Cane", None, None);
        let minted_item_meta = ActivityDisplayMeta {
            is_item: true,
            is_token: true,
            method: Some("bnt-mint".into()),
            token_amount_display: Some("1".into()),
            arc_status: Some("SENT_TO_NETWORK".into()),
            ..Default::default()
        };
        assert_eq!(activity_status_label(&minted_item, Some(&minted_item_meta)), "Unconfirmed");
        assert_eq!(crate::activity_display::activity_status_label(&minted_item, Some(&minted_item_meta)), "Unconfirmed");
        // Stale arc_status=REJECTED on an actively queued row with no failure_reason stays retrying.
        let queued_stale_rej = row("sweep", "out", -206, "queued", "Vault sweep", None, None);
        let queued_stale_meta = ActivityDisplayMeta {
            tx_status: Some("queued".into()),
            arc_status: Some("REJECTED".into()),
            failure_reason: None,
            outbox_status: Some("queued".into()),
            outbox_attempts: 4,
            has_beef: true,
            ..Default::default()
        };
        assert_eq!(activity_lifecycle_state(&queued_stale_rej, Some(&queued_stale_meta)), "retrying");
        assert_eq!(activity_status_label(&queued_stale_rej, Some(&queued_stale_meta)), "Retrying (4)");
        assert!(activity_can_rebroadcast(&queued_stale_rej, Some(&queued_stale_meta)));
        assert!(activity_invalidation_reason(&queued_stale_rej, Some(&queued_stale_meta)).is_none());
        assert_eq!(crate::activity_display::activity_lifecycle_state(&queued_stale_rej, Some(&queued_stale_meta)), "retrying");
        let mut pending_no_tx = pending_row.clone();
        pending_no_tx.txid = None;
        assert_eq!(activity_lifecycle_state(&pending_no_tx, None), "pending");
        assert_eq!(activity_status_label(&pending_no_tx, None), "Unconfirmed");
        let confirmed_row = row("payment", "in", 5000, "mined", "Mined", None, None);
        assert_eq!(activity_lifecycle_state(&confirmed_row, None), "settled");
        assert_eq!(activity_status_label(&confirmed_row, None), "Confirmed");
        assert_eq!(format_activity_when(now - 3 * 3_600_000, now), "3 hours ago");
        assert_eq!(format_activity_when(now - 86_400_000, now), "1 day ago");
        assert_eq!(format_activity_when(now - 5 * 86_400_000, now), "5 days ago");
        assert_eq!(format_activity_when(now - 30 * 86_400_000, now), "1 month ago");
        assert_eq!(format_activity_when(now - 65 * 86_400_000, now), "2 months ago");
        assert_eq!(format_activity_when(now - 400 * 86_400_000, now), "1 year ago");
    }

    #[test]
    fn groups_bnt_mint_with_issue_and_tiny_fee_row() {
        let base = 1_750_000_000_000i64;
        let mk = |id: &str, dir: &str, sats: i64, title: &str, origin: Option<&str>, ts: i64| ActivityRow {
            activity_id: id.into(),
            txid: Some("aa".repeat(32)),
            kind: "payment".into(),
            direction: dir.into(),
            satoshis: sats,
            status: "broadcast".into(),
            title: title.into(),
            counterparty: None,
            app_origin: origin.map(ToString::to_string),
            sort_ts_ms: ts,
        };
        let fee = mk("fee-1", "out", -500, "Sent BSV", None, base + 2_000);
        let mint = mk("mint-1", "in", 1, "Minted 1 Golden Ladybug GLB-0001", None, base + 1_000);
        let issue = mk("issue-1", "out", -20_000, "Issue Golden Ladybug GLB-0001 (BNT)", Some("app"), base);
        let unrelated = mk("other-1", "out", -1_000, "Sent BSV", None, base - 10 * 60 * 1000);

        let mut meta = std::collections::HashMap::new();
        meta.insert(
            "mint-1".to_string(),
            ActivityDisplayMeta {
                is_item: true,
                item_name: Some("Golden Ladybug GLB-0001".into()),
                method: Some("mint-collectable".into()),
                ..Default::default()
            },
        );
        meta.insert(
            "issue-1".to_string(),
            ActivityDisplayMeta {
                method: Some("createAction".into()),
                ..Default::default()
            },
        );

        let grouped = group_bnt_mint_rows(vec![&fee, &mint, &issue, &unrelated], &meta);
        let ids: Vec<&str> = grouped.iter().map(|r| r.activity_id.as_str()).collect();
        assert_eq!(ids, vec!["mint-1", "other-1"]);

        let ipt_mint = mk("ipt-mint-1", "in", 0, "Minted $alice identity key", None, base + 1_000);
        let ipt_issue = mk("ipt-issue-1", "out", -250, "Issue $alice identity key (IPT)", Some("handcash"), base);
        let mut ipt_meta = std::collections::HashMap::new();
        ipt_meta.insert(
            "ipt-mint-1".to_string(),
            ActivityDisplayMeta {
                is_item: true,
                item_name: Some("$alice identity key".into()),
                method: Some("mint-collectable".into()),
                ..Default::default()
            },
        );
        let ipt_grouped = group_bnt_mint_rows(vec![&ipt_mint, &ipt_issue, &unrelated], &ipt_meta);
        let ipt_ids: Vec<&str> = ipt_grouped.iter().map(|r| r.activity_id.as_str()).collect();
        assert_eq!(ipt_ids, vec!["ipt-mint-1", "other-1"]);
    }

    #[test]
    fn seen_tx_hides_stale_cpfp_and_delivered_retry_banner() {
        let r = ActivityRow {
            activity_id: "tx:og".into(),
            txid: Some("aa".repeat(32)),
            kind: "payment".into(),
            direction: "out".into(),
            satoshis: -1000,
            status: "queued".into(),
            title: "Sent".into(),
            counterparty: None,
            app_origin: None,
            sort_ts_ms: 1_000,
        };
        let seen_meta = ActivityDisplayMeta {
            tx_status: Some("seen".into()),
            arc_status: Some("SEEN_ON_NETWORK".into()),
            failure_reason: None,
            outbox_status: Some("delivered".into()),
            outbox_attempts: 9,
            outbox_last_error: Some("TX_POLICY (39): insufficient-fee".into()),
            has_beef: true,
            ..Default::default()
        };
        assert_eq!(crate::activity_display::activity_lifecycle_state(&r, Some(&seen_meta)), "seen");
        assert!(!crate::activity_display::activity_can_cpfp(&r, Some(&seen_meta)));
        assert!(!activity_can_rebroadcast(&r, Some(&seen_meta)));
        assert_eq!(format_retry_meta_line(Some(&seen_meta), 2_000), None);

        let mut stale_queued = seen_meta;
        stale_queued.outbox_status = Some("queued".into());
        assert!(!crate::activity_display::activity_can_cpfp(&r, Some(&stale_queued)));
    }
}
