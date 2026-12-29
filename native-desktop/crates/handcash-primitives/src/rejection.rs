// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Shared broadcast / consensus rejection classifiers.
//!
//! Single source of truth for `handcash-net` and `handcash-storage` so permanent
//! consensus rejections, double-spends, fee policy refusals, and transient node
//! outages never drift between the broadcaster and SQLite store.

/// True when an Arcade / Teranode rejection string represents a transient node or
/// service outage (e.g. `SERVICE_UNAVAILABLE (50): ... node is syncing`) rather than
/// a consensus/SPV transaction rejection.
pub fn is_transient_arcade_reason(text: &str) -> bool {
    let low = text.trim().to_ascii_lowercase();
    if low.is_empty() {
        return false;
    }
    if low.starts_with("no network verdict after")
        || (low.contains("parent rejected") && low.contains("retryable"))
    {
        return true;
    }
    [
        "service_unavailable",
        "node is syncing",
        "accepts no unmined transactions",
        "highest checkpoint",
        "maximum batch size",
        "too many requests",
        "rate limit",
        "timeout",
        "unreachable",
        "timed out",
        "temporarily",
        "backpressure",
        "unavailable",
        "bad gateway",
        "gateway timeout",
        "connection refused",
        "try again",
    ]
    .iter()
    .any(|p| low.contains(p))
}

/// True when a rejection reason contains an explicit double-spend error code or
/// spent-input proof wording (HC-S12-01).
///
/// Deliberately rejects loose substrings like bare `"conflict"` or `"double"` so
/// unrelated HTTP 409 / lock / policy messages never falsely void a valid spend.
pub fn is_explicit_double_spend_reason(reason: &str) -> bool {
    let low = reason.trim().to_ascii_lowercase();
    if low.is_empty() {
        return false;
    }
    [
        "double_spend_attempted",
        "double spend",
        "double-spend",
        "doublespend",
        "utxo_spent",
        "txn-mempool-conflict",
        "already spent",
        "already-spent",
        "bad-txns-inputs-spent",
    ]
    .iter()
    .any(|code| low.contains(code))
}

/// True when a rejection reason indicates the transaction fee was below a node's
/// minimum relay/policy fee (e.g. Arcade `TX_POLICY (39): insufficient-fee`).
pub fn is_insufficient_fee_reason(reason: &str) -> bool {
    let low = reason.trim().to_ascii_lowercase();
    if low.is_empty() {
        return false;
    }
    [
        "insufficient-fee",
        "insufficient fee",
        "transaction fee is too low",
        "fee is too low",
        "fee too low",
        "mempool min fee not met",
        "min relay fee not met",
        "too-low-fee",
        "absurdly-low-fee",
        "minfee",
    ]
    .iter()
    .any(|marker| low.contains(marker))
}

/// True when a non-double-spend rejection reason represents definite consensus/script
/// invalidity or pre-broadcast rejection (a tx that can never confirm on chain),
/// as opposed to transient outages or node-specific mempool policy refusals (HC-S11-03, HC-S06-04).
pub fn is_definite_permanent_consensus_rejection(reason: &str) -> bool {
    let low = reason.trim().to_ascii_lowercase();
    if low.is_empty()
        || is_transient_arcade_reason(&low)
        || is_explicit_double_spend_reason(&low)
        || low.contains("tx_policy")
        || is_insufficient_fee_reason(&low)
    {
        return false;
    }
    if low.contains("blocked by rejected ancestor") {
        return false;
    }
    [
        "tx_invalid",
        "malformed",
        "failed to parse transaction",
        "tx-decode-failed",
        "script failed",
        "signature must be zero",
        "check(multi)sig",
        "op_equalverify",
        "mandatory-script-verify",
        "non-mandatory-script-verify",
        "bad-txns-vout-negative",
        "bad-txns-vout-toolarge",
        "bad-txns-vin-empty",
        "bad-txns-vout-empty",
        "bad-txns-oversize",
        "bad-txns-in-belowout",
        "bad-txns-nonfinal",
        "pre_broadcast_rejected",
        "pre-broadcast",
        "invalid_script",
        "invalid_signature",
        "sig_verify_failed",
        "unlocking script",
        "payload is not beef",
        "beef has no subject transaction",
    ]
    .iter()
    .any(|marker| low.contains(marker))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unlocking_script_and_ancestor_wrapped_rejections_are_permanent() {
        assert!(is_definite_permanent_consensus_rejection(
            "Transaction unlocking scripts are invalid"
        ));
        let anc = format!(
            "ancestor {} rejected by arcade: Transaction unlocking scripts are invalid",
            "ab".repeat(32)
        );
        assert!(is_definite_permanent_consensus_rejection(&anc));
        assert!(is_definite_permanent_consensus_rejection(
            "non-mandatory-script-verify-flag (Signature must be zero for failed CHECK(MULTI)SIG operation)"
        ));
        assert!(!is_definite_permanent_consensus_rejection(
            "Blocked by rejected ancestor abababababab: Transaction unlocking scripts are invalid"
        ));
        assert!(!is_definite_permanent_consensus_rejection(
            "SERVICE_UNAVAILABLE (50): node is syncing"
        ));
    }
}
