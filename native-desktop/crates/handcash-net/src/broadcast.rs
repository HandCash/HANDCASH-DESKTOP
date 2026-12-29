// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Durable transaction broadcaster mirroring the TS wallet-engine `Arcade` provider
//! (`POST {base}/tx` with `{ rawTx: <EF hex> }`, 2xx = queued submit) with a Bitails
//! fallback in toolbox `UntilSuccess` order. Network silence stays separate from
//! proven node rejections.

use crate::rate_limit::HostRateLimiter;
use handcash_primitives::encoding::encode_hex;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::time::Duration;

const ARCADE_V2_MAIN: &str = "https://arcade-v2-us-1.bsvblockchain.tech";
const ARCADE_V2_TEST: &str = "https://arcade-v2-testnet-us-1.bsvblockchain.tech";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "camelCase")]
pub enum BroadcastVerdict {
    Accepted { provider: String, status_code: u16 },
    ProvenRejected {
        provider: String,
        status_code: u16,
        reason: String,
        #[serde(default)]
        conflict_txid: Option<String>,
        #[serde(default)]
        conflict_outpoints: Vec<String>,
    },
    Retryable { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ArcadeTxQueryStatus {
    SeenOnNetwork { status: String },
    Sent { status: String },
    PendingRetry { status: String, reason: String },
    Rejected {
        status: String,
        reason: String,
        conflict_txid: Option<String>,
        #[serde(default)]
        conflict_outpoints: Vec<String>,
    },
    Unknown,
}

#[derive(Clone)]
pub struct Broadcaster {
    client: Client,
    limiter: HostRateLimiter,
    testnet: bool,
}

impl Broadcaster {
    pub fn new(client: Client, limiter: HostRateLimiter, testnet: bool) -> Self {
        Self {
            client,
            limiter,
            testnet,
        }
    }

    pub fn is_testnet(&self) -> bool {
        self.testnet
    }

    pub fn with_testnet(&self, testnet: bool) -> Self {
        if self.testnet == testnet {
            return self.clone();
        }
        Self {
            client: self.client.clone(),
            limiter: self.limiter.clone(),
            testnet,
        }
    }

    /// Broadcast unproven ancestors in topological parent-before-child order, then the
    /// subject transaction of an AtomicBEEF/BEEF payload.
    ///
    /// Returns `(subject_verdict, rejected_ancestor)` where `rejected_ancestor` is `Some((txid, verdict))`
    /// if an unproven ancestor received a permanent consensus rejection from Arcade.
    pub async fn post_beef_chain(
        &self,
        beef_bytes: &[u8],
    ) -> (BroadcastVerdict, Option<(String, BroadcastVerdict)>) {
        let Ok(beef) = handcash_bitcoin::beef::Beef::from_bytes(beef_bytes) else {
            return (
                BroadcastVerdict::ProvenRejected {
                    provider: "local".into(),
                    status_code: 0,
                    reason: "payload is not BEEF".into(),
                    conflict_txid: None,
                    conflict_outpoints: Vec::new(),
                },
                None,
            );
        };
        let Some(subject) = subject_txid(&beef) else {
            return (
                BroadcastVerdict::ProvenRejected {
                    provider: "local".into(),
                    status_code: 0,
                    reason: "BEEF has no subject transaction".into(),
                    conflict_txid: None,
                    conflict_outpoints: Vec::new(),
                },
                None,
            );
        };

        // Submit unproven ancestors parent-before-child to Arcade before the subject so
        // transiently dropped intermediate parents land and permanently invalid roots
        // surface immediately.
        let chain = raw_tx_chain_for_subject(&beef, &subject);
        for (anc_txid, _raw_hex) in &chain {
            if anc_txid == &subject {
                continue;
            }
            if let Ok(ef) = beef.ef_bytes_for(anc_txid) {
                let anc_verdict = self.post_arcade(&encode_hex(&ef)).await;
                if let BroadcastVerdict::ProvenRejected {
                    ref provider,
                    status_code,
                    ref reason,
                    ref conflict_txid,
                    ref conflict_outpoints,
                } = anc_verdict
                {
                    let confirmed_ds = conflict_txid.is_some()
                        || !conflict_outpoints.is_empty()
                        || is_explicit_double_spend_reason(reason);
                    let permanent_consensus = is_definite_permanent_consensus_rejection(reason);
                    if (confirmed_ds || permanent_consensus) && !is_transient_arcade_reason(reason) {
                        let short = &anc_txid[..anc_txid.len().min(12)];
                        let blocked = BroadcastVerdict::ProvenRejected {
                            provider: provider.clone(),
                            status_code,
                            reason: format!("Blocked by rejected ancestor {short}: {reason}"),
                            conflict_txid: None,
                            conflict_outpoints: Vec::new(),
                        };
                        return (blocked, Some((anc_txid.clone(), anc_verdict)));
                    }
                    // Non-consensus / Arcade-only policy rejection on an unproven ancestor:
                    // fall through to Bitails/WoC instead of permanently killing the child.
                    if let Some(fb) = self.broadcast_via_fallbacks(&beef, &subject).await {
                        return (fb, None);
                    }
                    return (
                        BroadcastVerdict::Retryable {
                            reason: format!("ancestor {anc_txid} rejected by {provider}: {reason}"),
                        },
                        None,
                    );
                }
            }
        }

        (self.post_beef(beef_bytes).await, None)
    }

    /// Broadcast the subject transaction of an AtomicBEEF/BEEF payload.
    ///
    /// Arcade first (EF at `/tx`, as TS `Arcade.postBeef`), then Bitails raw hex on mainnet;
    /// like toolbox `UntilSuccess`, any non-success moves on to the next provider. A node's
    /// rejection is only reported when no provider accepted. Network errors are `Retryable`.
    pub async fn post_beef(&self, beef_bytes: &[u8]) -> BroadcastVerdict {
        let Ok(beef) = handcash_bitcoin::beef::Beef::from_bytes(beef_bytes) else {
            return BroadcastVerdict::ProvenRejected {
                provider: "local".into(),
                status_code: 0,
                reason: "payload is not BEEF".into(),
                conflict_txid: None,
                conflict_outpoints: Vec::new(),
            };
        };
        let Some(subject) = subject_txid(&beef) else {
            return BroadcastVerdict::ProvenRejected {
                provider: "local".into(),
                status_code: 0,
                reason: "BEEF has no subject transaction".into(),
                conflict_txid: None,
                conflict_outpoints: Vec::new(),
            };
        };

        let mut rejection: Option<BroadcastVerdict> = None;
        let mut retry_reason = "broadcasters unreachable or busy".to_string();

        // EF needs every direct parent in full; without it Arcade cannot be used (TS records a
        // service error and falls through to the next provider).
        if let Ok(ef) = beef.ef_bytes_for(&subject) {
            match self.post_arcade(&encode_hex(&ef)).await {
                v @ BroadcastVerdict::Accepted { .. } => return v,
                v @ BroadcastVerdict::ProvenRejected { .. } => rejection = Some(v),
                BroadcastVerdict::Retryable { reason } => retry_reason = reason,
            }
        }

        if let Some(v) = self.broadcast_via_fallbacks(&beef, &subject).await {
            return v;
        }

        rejection.unwrap_or(BroadcastVerdict::Retryable {
            reason: retry_reason,
        })
    }

    /// Broadcast via non-Arcade fallback miners (Bitails on mainnet, then WhatsOnChain),
    /// relaying unproven parents first when present in the BEEF. Used when Arcade is stalled
    /// or its backing Teranode is syncing.
    pub async fn post_beef_fallback(&self, beef_bytes: &[u8]) -> BroadcastVerdict {
        let Ok(beef) = handcash_bitcoin::beef::Beef::from_bytes(beef_bytes) else {
            return BroadcastVerdict::ProvenRejected {
                provider: "local".into(),
                status_code: 0,
                reason: "payload is not BEEF".into(),
                conflict_txid: None,
                conflict_outpoints: Vec::new(),
            };
        };
        let Some(subject) = subject_txid(&beef) else {
            return BroadcastVerdict::ProvenRejected {
                provider: "local".into(),
                status_code: 0,
                reason: "BEEF has no subject transaction".into(),
                conflict_txid: None,
                conflict_outpoints: Vec::new(),
            };
        };
        if let Some(v) = self.broadcast_via_fallbacks(&beef, &subject).await {
            return v;
        }
        BroadcastVerdict::Retryable {
            reason: "fallback broadcasters unreachable or busy".into(),
        }
    }

    async fn broadcast_via_fallbacks(
        &self,
        beef: &handcash_bitcoin::beef::Beef,
        subject: &str,
    ) -> Option<BroadcastVerdict> {
        let chain = raw_tx_chain_for_subject(beef, subject);
        if chain.is_empty() {
            return None;
        }
        if !self.testnet {
            let mut last_ok = None;
            for (txid, raw_hex) in &chain {
                let res = self.post_bitails(raw_hex).await;
                if txid == subject {
                    last_ok = res;
                }
            }
            if let Some(v) = last_ok {
                return Some(v);
            }
        }
        let mut last_ok = None;
        for (txid, raw_hex) in &chain {
            let res = self.post_woc(raw_hex).await;
            if txid == subject {
                last_ok = res;
            }
        }
        last_ok
    }

    async fn post_arcade(&self, ef_hex: &str) -> BroadcastVerdict {
        let (base, host) = if self.testnet {
            (ARCADE_V2_TEST, "arcade-v2-testnet-us-1.bsvblockchain.tech")
        } else {
            (ARCADE_V2_MAIN, "arcade-v2-us-1.bsvblockchain.tech")
        };
        if self
            .limiter
            .acquire(host, Duration::from_secs(6))
            .await
            .is_err()
        {
            return BroadcastVerdict::Retryable {
                reason: "arcade busy".into(),
            };
        }
        let resp = self
            .client
            .post(format!("{base}/tx"))
            .header("Content-Type", "application/json")
            .json(&serde_json::json!({ "rawTx": ef_hex }))
            .timeout(Duration::from_secs(30))
            .send()
            .await;
        let Ok(resp) = resp else {
            self.limiter.note_rate_limited(host, None).await;
            return BroadcastVerdict::Retryable {
                reason: "arcade unreachable".into(),
            };
        };
        let code = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        let verdict = classify_arcade_post(code, &body);
        match &verdict {
            BroadcastVerdict::Accepted { .. } => self.limiter.note_success(host).await,
            BroadcastVerdict::Retryable { .. } if code == 429 || code >= 500 => {
                self.limiter.note_rate_limited(host, None).await
            }
            _ => {}
        }
        verdict
    }

    /// Query Arcade `GET /tx/{txid}` to learn whether a previously queued tx
    /// has reached the network (`SEEN_ON_NETWORK`), is still retrying, or was
    /// proven rejected / double-spent (including any reported competing txid).
    pub async fn fetch_arcade_tx_status(&self, txid: &str) -> ArcadeTxQueryStatus {
        let needle = txid.trim().to_ascii_lowercase();
        if needle.len() != 64 || !needle.bytes().all(|b| b.is_ascii_hexdigit()) {
            return ArcadeTxQueryStatus::Unknown;
        }
        let (base, host) = if self.testnet {
            (ARCADE_V2_TEST, "arcade-v2-testnet-us-1.bsvblockchain.tech")
        } else {
            (ARCADE_V2_MAIN, "arcade-v2-us-1.bsvblockchain.tech")
        };
        if self
            .limiter
            .acquire(host, Duration::from_secs(6))
            .await
            .is_err()
        {
            return ArcadeTxQueryStatus::Unknown;
        }
        let Ok(resp) = self
            .client
            .get(format!("{base}/tx/{needle}"))
            .timeout(Duration::from_secs(15))
            .send()
            .await
        else {
            return ArcadeTxQueryStatus::Unknown;
        };
        let code = resp.status().as_u16();
        if code == 429 || code >= 500 {
            self.limiter.note_rate_limited(host, None).await;
            return ArcadeTxQueryStatus::Unknown;
        }
        if !(200..300).contains(&code) {
            return ArcadeTxQueryStatus::Unknown;
        }
        self.limiter.note_success(host).await;
        let body = resp.text().await.unwrap_or_default();
        classify_arcade_tx_query(&body)
    }

    async fn post_bitails(&self, raw_hex: &str) -> Option<BroadcastVerdict> {
        let _permit = self
            .limiter
            .acquire("api.bitails.io", Duration::from_secs(6))
            .await
            .ok()?;
        let resp = self
            .client
            .post("https://api.bitails.io/tx/broadcast")
            .json(&serde_json::json!({ "raw": raw_hex }))
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .ok()?;
        let code = resp.status().as_u16();
        let body = match resp.text().await {
            Ok(body) => body,
            Err(_) => {
                if code == 429 || code >= 500 {
                    self.limiter.note_rate_limited("api.bitails.io", None).await;
                }
                return None;
            }
        };
        if let Some(verdict) = classify_bitails_post(code, &body) {
            self.limiter.note_success("api.bitails.io").await;
            return Some(verdict);
        }
        if code == 429 || code >= 500 {
            self.limiter.note_rate_limited("api.bitails.io", None).await;
        }
        None
    }

    async fn post_woc(&self, raw_hex: &str) -> Option<BroadcastVerdict> {
        let host = "api.whatsonchain.com";
        let _permit = self
            .limiter
            .acquire(host, Duration::from_secs(6))
            .await
            .ok()?;
        let net = if self.testnet { "test" } else { "main" };
        let resp = self
            .client
            .post(format!("https://{host}/v1/bsv/{net}/tx/raw"))
            .json(&serde_json::json!({ "txhex": raw_hex }))
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .ok()?;
        let code = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        if (200..300).contains(&code) || is_already_known_tx_body(&body) {
            self.limiter.note_success(host).await;
            return Some(BroadcastVerdict::Accepted {
                provider: "whatsonchain".into(),
                status_code: code,
            });
        }
        if code == 429 || code >= 500 {
            self.limiter.note_rate_limited(host, None).await;
        }
        None
    }
}

/// True when a node/indexer response means the transaction is already known or in the mempool.
pub fn is_already_known_tx_body(body: &str) -> bool {
    let low = body.to_ascii_lowercase();
    low.contains("txn-already-known")
        || low.contains("txn-already-in-mempool")
        || low.contains("already in mempool")
        || low.contains("already known")
}

/// True when a broadcast error indicates inputs are missing, already spent, or conflicting.
pub fn is_missing_or_spent_broadcast_error(err: &str) -> bool {
    let low = err.to_ascii_lowercase();
    low.contains("missing inputs")
        || low.contains("missing-inputs")
        || low.contains("missingorspent")
        || low.contains("bad-txns-inputs-missingorspent")
        || low.contains("bad-txns-inputs-spent")
        || low.contains("utxo_spent")
        || low.contains("txn-mempool-conflict")
        || low.contains("already spent")
        || low.contains("already-spent")
        || low.contains("inputs spent")
        || low.contains("has no output")
        || low.contains("parent rejected")
}

/// True when a broadcast error indicates the unconfirmed mempool ancestor chain limit was hit.
pub fn is_too_long_mempool_chain_error(err: &str) -> bool {
    let low = err.to_ascii_lowercase();
    low.contains("too-long-mempool-chain")
        || low.contains("too many unconfirmed ancestors")
        || low.contains("ancestor limit")
        || low.contains("mempool chain")
}

fn body_means_already_known(body: &str) -> bool {
    is_already_known_tx_body(body)
}

/// Classify Bitails `POST /tx/broadcast` response.
///
/// Bitails returns HTTP 201 even when the node rejects the transaction, embedding
/// `{"error": {"code": -25, "message": "missing-inputs"}}` in the JSON body.
/// Only responses with no error (or `error.code == -27` / already-in-mempool) count as accepted.
pub fn classify_bitails_post(code: u16, body: &str) -> Option<BroadcastVerdict> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return None;
    }
    let Ok(json) = serde_json::from_str::<serde_json::Value>(trimmed) else {
        // Never treat unreadable, empty, or malformed JSON (e.g. truncated HTTP 201
        // rejection payload) as broadcast success.
        return if !trimmed.starts_with('{')
            && !trimmed.starts_with('[')
            && body_means_already_known(trimmed)
        {
            Some(BroadcastVerdict::Accepted {
                provider: "bitails".into(),
                status_code: code,
            })
        } else {
            None
        };
    };
    let obj = json.as_object()?;
    if let Some(err) = obj.get("error").filter(|v| !v.is_null()) {
        let err_code = err.get("code").and_then(|v| v.as_i64());
        let err_msg = err
            .get("message")
            .and_then(|v| v.as_str())
            .or_else(|| err.as_str())
            .unwrap_or("");
        if err_code == Some(-27) || body_means_already_known(err_msg) {
            return Some(BroadcastVerdict::Accepted {
                provider: "bitails".into(),
                status_code: code,
            });
        }
        return None;
    }
    if (200..300).contains(&code) {
        let has_txid = obj
            .get("txid")
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.trim().is_empty());
        if has_txid {
            return Some(BroadcastVerdict::Accepted {
                provider: "bitails".into(),
                status_code: code,
            });
        }
        return None;
    }
    if obj
        .get("message")
        .and_then(|v| v.as_str())
        .is_some_and(body_means_already_known)
    {
        return Some(BroadcastVerdict::Accepted {
            provider: "bitails".into(),
            status_code: code,
        });
    }
    None
}

/// Extract unproven ancestor txids (parent-before-child topological order, excluding
/// the subject itself) from an AtomicBEEF/BEEF payload.
pub fn unproven_ancestor_txids(beef_bytes: &[u8]) -> Vec<String> {
    let Ok(beef) = handcash_bitcoin::beef::Beef::from_bytes(beef_bytes) else {
        return Vec::new();
    };
    let Some(subject) = subject_txid(&beef) else {
        return Vec::new();
    };
    raw_tx_chain_for_subject(&beef, &subject)
        .into_iter()
        .filter_map(|(txid, _)| (txid != subject).then_some(txid))
        .collect()
}

/// True when a locally stored transaction status + failure reason represents a
/// permanent rejection (consensus failure or double-spend) rather than a transient
/// node outage (`SERVICE_UNAVAILABLE`, `node is syncing`, `parent rejected ... retryable`).
pub fn is_permanent_rejection_reason(status: &str, failure_reason: Option<&str>) -> bool {
    let st = status.trim().to_ascii_lowercase();
    if st == "invalidated" {
        return true;
    }
    if st != "proven_rejected" && st != "rejected" {
        return false;
    }
    match failure_reason.map(str::trim) {
        Some(r) if !r.is_empty() => !is_transient_arcade_reason(r) && !is_insufficient_fee_reason(r),
        _ => false,
    }
}

/// Collect unproven ancestor transactions reachable from `subject` in topological
/// parent-before-child order so raw-tx fallback broadcasters (Bitails/WoC) can
/// accept unconfirmed parent chains as well as the subject transaction.
fn raw_tx_chain_for_subject(
    beef: &handcash_bitcoin::beef::Beef,
    subject: &str,
) -> Vec<(String, String)> {
    fn visit(
        beef: &handcash_bitcoin::beef::Beef,
        txid: &str,
        is_subject: bool,
        visiting: &mut std::collections::HashSet<String>,
        visited: &mut std::collections::HashSet<String>,
        out: &mut Vec<(String, String)>,
    ) {
        if visited.contains(txid) || visiting.contains(txid) {
            return;
        }
        let Some(entry) = beef.txs.get(txid) else {
            return;
        };
        // Skip already-mined ancestors (they carry a BUMP); always include the subject itself.
        if !is_subject && entry.bump_index.is_some() {
            visited.insert(txid.to_string());
            return;
        }
        let Some(tx) = entry.tx.as_ref() else {
            return;
        };
        visiting.insert(txid.to_string());
        for inp in &tx.inputs {
            visit(beef, &inp.prev_txid, false, visiting, visited, out);
        }
        visiting.remove(txid);
        visited.insert(txid.to_string());
        if let Ok(bytes) = tx.to_bytes() {
            out.push((txid.to_string(), encode_hex(&bytes)));
        }
    }

    let mut visiting = std::collections::HashSet::new();
    let mut visited = std::collections::HashSet::new();
    let mut out = Vec::new();
    visit(beef, subject, true, &mut visiting, &mut visited, &mut out);
    out
}

/// The transaction to broadcast: the AtomicBEEF subject, else the one full transaction that
/// no other transaction in the bundle spends.
fn subject_txid(beef: &handcash_bitcoin::beef::Beef) -> Option<String> {
    if let Some(id) = &beef.atomic_txid {
        return Some(id.clone());
    }
    let spent: std::collections::HashSet<&str> = beef
        .txs
        .values()
        .filter_map(|e| e.tx.as_ref())
        .flat_map(|tx| tx.inputs.iter().map(|i| i.prev_txid.as_str()))
        .collect();
    let mut tips = beef
        .txs
        .values()
        .filter(|e| e.tx.is_some() && !spent.contains(e.txid.as_str()));
    let tip = tips.next()?;
    tips.next().is_none().then(|| tip.txid.clone())
}

/// TS `Arcade.postRawTx` response handling. 2xx is accepted unless the body names a double
/// spend; non-2xx is a rejection unless it is a service error (`isArcServiceErrorStatus`).
pub fn classify_arcade_post(code: u16, body: &str) -> BroadcastVerdict {
    let json: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    let field = |k: &str| json.get(k).and_then(|v| v.as_str()).unwrap_or("").trim();
    let tx_status = field("txStatus").to_ascii_uppercase();
    let detail = field("detail");
    let extra = field("extraInfo");
    let body_status = json.get("status").and_then(|v| v.as_u64()).and_then(|n| u16::try_from(n).ok());
    let reason: String = [tx_status.as_str(), extra, detail]
        .iter()
        .filter(|s| !s.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(240)
        .collect();

    let conflict_txid = extract_conflict_txid(&json, detail, extra);
    let conflict_outpoints = extract_conflict_outpoints(&json, detail, extra);

    if (200..300).contains(&code) {
        // HC-S05-03: HTTP 2xx envelopes carrying explicit Arcade failure or stale-block
        // statuses must NEVER classify as Accepted.
        if matches!(tx_status.as_str(), "PENDING_RETRY" | "MINED_IN_STALE_BLOCK") {
            return BroadcastVerdict::Retryable {
                reason: if reason.is_empty() {
                    format!("arcade HTTP {code} {tx_status}")
                } else {
                    reason
                },
            };
        }
        if tx_status == "REJECTED"
            && (body_status.is_some_and(|c| matches!(c, 408 | 429 | 476) || c >= 500)
                || is_transient_arcade_reason(extra)
                || is_transient_arcade_reason(detail))
        {
            return BroadcastVerdict::Retryable {
                reason: if reason.is_empty() {
                    format!("arcade HTTP {code}")
                } else {
                    reason
                },
            };
        }
        if matches!(
            tx_status.as_str(),
            "DOUBLE_SPEND_ATTEMPTED"
                | "SEEN_IN_ORPHAN_MEMPOOL"
                | "REJECTED"
                | "INVALID"
                | "MALFORMED"
        ) {
            return BroadcastVerdict::ProvenRejected {
                provider: "arcade".into(),
                status_code: body_status.unwrap_or(code),
                reason,
                conflict_txid,
                conflict_outpoints,
            };
        }
        if let Some(embedded) = body_status.filter(|&c| c >= 400) {
            if is_arc_service_error_status(embedded, detail, extra) {
                return BroadcastVerdict::Retryable {
                    reason: if reason.is_empty() {
                        format!("arcade HTTP {embedded}")
                    } else {
                        reason
                    },
                };
            }
            return BroadcastVerdict::ProvenRejected {
                provider: "arcade".into(),
                status_code: embedded,
                reason,
                conflict_txid,
                conflict_outpoints,
            };
        }
        return BroadcastVerdict::Accepted {
            provider: "arcade".into(),
            status_code: code,
        };
    }
    if is_arc_service_error_status(code, detail, extra)
        || body_status.is_some_and(|c| matches!(c, 408 | 429 | 476) || c >= 500)
    {
        return BroadcastVerdict::Retryable {
            reason: if reason.is_empty() {
                format!("arcade HTTP {code}")
            } else {
                reason
            },
        };
    }
    BroadcastVerdict::ProvenRejected {
        provider: "arcade".into(),
        status_code: code,
        reason,
        conflict_txid,
        conflict_outpoints,
    }
}

/// Classify Arcade `GET /tx/{txid}` response into landing/retry/invalidation states.
pub fn classify_arcade_tx_query(body: &str) -> ArcadeTxQueryStatus {
    let json: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    let field = |k: &str| json.get(k).and_then(|v| v.as_str()).unwrap_or("").trim();
    let status = field("txStatus").to_ascii_uppercase();
    if status.is_empty() {
        return ArcadeTxQueryStatus::Unknown;
    }
    let extra = field("extraInfo");
    let detail = field("detail");
    let arc_code = json.get("status").and_then(|v| v.as_u64()).and_then(|n| u16::try_from(n).ok());
    let reason: String = [extra, detail, status.as_str()]
        .iter()
        .filter(|s| !s.is_empty())
        .copied()
        .next()
        .unwrap_or("")
        .chars()
        .take(240)
        .collect();
    let conflict_txid = extract_conflict_txid(&json, detail, extra);
    let conflict_outpoints = extract_conflict_outpoints(&json, detail, extra);
    if matches!(
        status.as_str(),
        "SEEN_ON_NETWORK"
            | "SEEN_MULTIPLE_NODES"
            | "ACCEPTED_BY_NETWORK"
            | "STUMP_PROCESSING"
            | "MINED"
            | "IMMUTABLE"
    ) {
        return ArcadeTxQueryStatus::SeenOnNetwork { status };
    }
    if matches!(status.as_str(), "RECEIVED" | "STORED" | "ANNOUNCED_TO_NETWORK" | "SENT_TO_NETWORK") {
        return ArcadeTxQueryStatus::Sent { status };
    }
    if matches!(status.as_str(), "PENDING_RETRY" | "MINED_IN_STALE_BLOCK")
        || (status == "REJECTED"
            && (arc_code.is_some_and(|c| matches!(c, 408 | 429 | 476) || c >= 500)
                || is_transient_arcade_reason(extra)
                || is_transient_arcade_reason(detail)))
    {
        return ArcadeTxQueryStatus::PendingRetry { status, reason };
    }
    if matches!(
        status.as_str(),
        "REJECTED" | "INVALID" | "MALFORMED" | "DOUBLE_SPEND_ATTEMPTED"
    ) {
        return ArcadeTxQueryStatus::Rejected {
            status,
            reason,
            conflict_txid,
            conflict_outpoints,
        };
    }
    ArcadeTxQueryStatus::Unknown
}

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

/// Extract a 64-hex competing spender txid from Arcade JSON (`competingTxs` or `extraInfo`).
pub fn extract_conflict_txid(json: &serde_json::Value, detail: &str, extra: &str) -> Option<String> {
    if let Some(arr) = json.get("competingTxs").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(s) = item.as_str() {
                let low = s.trim().to_ascii_lowercase();
                if low.len() == 64 && low.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Some(low);
                }
            }
        }
    }
    for text in [extra, detail] {
        let lower = text.to_ascii_lowercase();
        for marker in ["already spent by tx ", "spent by tx ", "spent by "] {
            if let Some(idx) = lower.find(marker) {
                let rest = &lower[idx + marker.len()..];
                let cand: String = rest
                    .chars()
                    .take_while(|c| c.is_ascii_hexdigit())
                    .collect();
                if cand.len() == 64 {
                    return Some(cand);
                }
            }
        }
    }
    None
}

/// Extract normalized conflicting input outpoints (`<64hex>_<vout>`) from Arcade JSON
/// (`conflictingOutpoints`, or `extraInfo`/`detail` like `<txid>:<vout> utxo already spent by tx ...`).
pub fn extract_conflict_outpoints(
    json: &serde_json::Value,
    detail: &str,
    extra: &str,
) -> Vec<String> {
    let mut seen = std::collections::BTreeSet::new();
    let mut push_norm = |raw: &str| {
        let trimmed = raw.trim().to_ascii_lowercase();
        let bytes = trimmed.as_bytes();
        if bytes.len() >= 66
            && bytes[..64].iter().all(|b| b.is_ascii_hexdigit())
            && matches!(bytes[64], b':' | b'.' | b'_')
        {
            let vout_part: String = trimmed[65..]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if !vout_part.is_empty() {
                seen.insert(format!("{}_{vout_part}", &trimmed[..64]));
            }
        }
    };
    for key in ["conflictingOutpoints", "doubleSpentOutpoints", "outpoints"] {
        if let Some(arr) = json.get(key).and_then(|v| v.as_array()) {
            for item in arr {
                if let Some(s) = item.as_str() {
                    push_norm(s);
                }
            }
        }
    }
    for text in [extra, detail] {
        let lower = text.to_ascii_lowercase();
        let bytes = lower.as_bytes();
        let mut i = 0usize;
        while i + 66 <= bytes.len() {
            if bytes[i..i + 64].iter().all(|b| b.is_ascii_hexdigit())
                && matches!(bytes[i + 64], b':' | b'.' | b'_')
                && bytes[i + 65].is_ascii_digit()
            {
                let preceded_by_hex = i > 0 && bytes[i - 1].is_ascii_hexdigit();
                if !preceded_by_hex {
                    push_norm(&lower[i..]);
                    i += 66;
                    continue;
                }
            }
            i += 1;
        }
    }
    seen.into_iter().collect()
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
        "payload is not beef",
        "beef has no subject transaction",
    ]
    .iter()
    .any(|marker| low.contains(marker))
}

/// TS `isArcServiceErrorStatus` extended to inspect both `detail` and `extraInfo`.
fn is_arc_service_error_status(code: u16, detail: &str, extra: &str) -> bool {
    if matches!(code, 408 | 429 | 476) || code >= 500 {
        return true;
    }
    is_transient_arcade_reason(detail) || is_transient_arcade_reason(extra)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arcade_post_classification_matches_ts() {
        assert!(matches!(
            classify_arcade_post(202, r#"{"txStatus":"RECEIVED"}"#),
            BroadcastVerdict::Accepted { status_code: 202, .. }
        ));
        assert!(matches!(
            classify_arcade_post(200, r#"{"txStatus":"DOUBLE_SPEND_ATTEMPTED"}"#),
            BroadcastVerdict::ProvenRejected { .. }
        ));
        assert!(matches!(
            classify_arcade_post(400, r#"{"detail":"failed to parse transaction"}"#),
            BroadcastVerdict::ProvenRejected { status_code: 400, .. }
        ));
        assert!(matches!(
            classify_arcade_post(466, ""),
            BroadcastVerdict::ProvenRejected { status_code: 466, .. }
        ));
        for code in [408, 429, 476, 500, 503] {
            assert!(matches!(
                classify_arcade_post(code, ""),
                BroadcastVerdict::Retryable { .. }
            ));
        }
        assert!(matches!(
            classify_arcade_post(400, r#"{"detail":"service temporarily unavailable"}"#),
            BroadcastVerdict::Retryable { .. }
        ));
        // Teranode syncing SERVICE_UNAVAILABLE reported in extraInfo must be retryable, never ProvenRejected.
        let syncing_body = r#"{"txid":"83ba91a5f9ebebddcfac3dc048f089550b3fbdc8172848c7615f2379ae87ec67","txStatus":"REJECTED","extraInfo":"SERVICE_UNAVAILABLE (50): [ProcessTransaction][83ba91a5f9ebebddcfac3dc048f089550b3fbdc8172848c7615f2379ae87ec67] node is syncing, or not yet known to be past its highest checkpoint, and accepts no unmined transactions until it is"}"#;
        assert!(matches!(
            classify_arcade_post(460, syncing_body),
            BroadcastVerdict::Retryable { .. }
        ));
        assert!(matches!(
            classify_arcade_post(200, syncing_body),
            BroadcastVerdict::Retryable { .. }
        ));
    }

    #[test]
    fn arcade_tx_query_treats_node_syncing_service_unavailable_as_pending_retry() {
        let syncing_body = r#"{"txid":"83ba91a5f9ebebddcfac3dc048f089550b3fbdc8172848c7615f2379ae87ec67","txStatus":"REJECTED","timestamp":"2026-12-09T22:10:42.471056Z","extraInfo":"SERVICE_UNAVAILABLE (50): [ProcessTransaction][83ba91a5f9ebebddcfac3dc048f089550b3fbdc8172848c7615f2379ae87ec67] node is syncing, or not yet known to be past its highest checkpoint, and accepts no unmined transactions until it is"}"#;
        assert!(matches!(
            classify_arcade_tx_query(syncing_body),
            ArcadeTxQueryStatus::PendingRetry { .. }
        ));
        // Genuine double-spend conflict remains Rejected with conflict_txid + conflict_outpoints.
        let parent = "bb".repeat(32);
        let spender = "aa".repeat(32);
        let conflict = serde_json::json!({
            "txStatus": "REJECTED",
            "status": 466,
            "extraInfo": format!("UTXO_SPENT (70): {parent}:3 utxo already spent by tx {spender}[0]")
        })
        .to_string();
        match classify_arcade_tx_query(&conflict) {
            ArcadeTxQueryStatus::Rejected {
                conflict_txid,
                conflict_outpoints,
                ..
            } => {
                assert_eq!(conflict_txid.as_deref(), Some(spender.as_str()));
                assert_eq!(conflict_outpoints, vec![format!("{parent}_3")]);
            }
            other => panic!("expected Rejected with conflict outpoint, got {other:?}"),
        }
    }

    #[test]
    fn bitails_post_rejects_http_201_error_payloads_and_accepts_already_in_mempool() {
        assert!(matches!(
            classify_bitails_post(201, r#"{"txid":"abcd"}"#),
            Some(BroadcastVerdict::Accepted { provider, status_code: 201 }) if provider == "bitails"
        ));
        assert!(matches!(
            classify_bitails_post(
                201,
                r#"{"txid":"abcd","error":{"code":-27,"message":"txn-already-in-mempool"}}"#
            ),
            Some(BroadcastVerdict::Accepted { provider, status_code: 201 }) if provider == "bitails"
        ));
        assert_eq!(
            classify_bitails_post(
                201,
                r#"{"txid":"abcd","error":{"code":-25,"message":"missing-inputs"}}"#
            ),
            None
        );
        assert_eq!(
            classify_bitails_post(
                201,
                r#"{"error":{"code":16,"message":"mandatory-script-verify-flag-failed"}}"#
            ),
            None
        );
        assert_eq!(classify_bitails_post(201, ""), None);
        assert_eq!(classify_bitails_post(201, "   "), None);
        assert_eq!(classify_bitails_post(201, r#"{"error":{"code":-25,"message":"missing"#), None);
        assert_eq!(classify_bitails_post(201, r#"{"error":{"code":-25,"message":"already known"#), None);
        assert_eq!(classify_bitails_post(201, "<html>502 Bad Gateway</html>"), None);
        assert_eq!(classify_bitails_post(201, r#"{}"#), None);
        assert_eq!(classify_bitails_post(201, r#"{"status":"rejected"}"#), None);
        assert_eq!(classify_bitails_post(201, r#"{"txid":""}"#), None);
        assert!(matches!(
            classify_bitails_post(201, r#"{"txid":"abcd","error":null}"#),
            Some(BroadcastVerdict::Accepted { provider, status_code: 201 }) if provider == "bitails"
        ));
        assert!(matches!(
            classify_bitails_post(400, "txn-already-in-mempool"),
            Some(BroadcastVerdict::Accepted { provider, status_code: 400 }) if provider == "bitails"
        ));
    }

    #[test]
    fn permanent_rejection_classifier_distinguishes_consensus_from_transient() {
        assert!(is_permanent_rejection_reason("invalidated", None));
        assert!(is_permanent_rejection_reason(
            "proven_rejected",
            Some("TX_INVALID (31): Script failed an OP_EQUALVERIFY operation")
        ));
        assert!(!is_permanent_rejection_reason(
            "proven_rejected",
            Some("SERVICE_UNAVAILABLE (50): node is syncing")
        ));
        assert!(!is_permanent_rejection_reason(
            "proven_rejected",
            Some("parent rejected (ancestor abc): retryable — resubmit after the ancestor is accepted")
        ));
        assert!(!is_permanent_rejection_reason("proven_rejected", None));
        assert!(!is_permanent_rejection_reason("accepted", Some("TX_INVALID (31)")));
        let wrapped_fee = "TX_INVALID (31): GoBDK fail to ValidateTransaction -> TX_POLICY (39): transaction fee is too low -> TX_POLICY (39): insufficient-fee";
        assert!(is_insufficient_fee_reason(wrapped_fee));
        assert!(!is_definite_permanent_consensus_rejection(wrapped_fee));
        assert!(!is_permanent_rejection_reason("proven_rejected", Some(wrapped_fee)));
        assert!(is_definite_permanent_consensus_rejection("TX_INVALID (31): Script failed an OP_EQUALVERIFY operation"));
    }

    #[test]
    fn arcade_2xx_rejections_and_stale_block_never_classify_as_accepted() {
        for (status, body) in [
            (200, r#"{"txStatus":"REJECTED","extraInfo":"TX_INVALID (31): script failed"}"#),
            (200, r#"{"txStatus":"INVALID","detail":"invalid transaction"}"#),
            (201, r#"{"txStatus":"MALFORMED","detail":"bad wire format"}"#),
            (202, r#"{"txStatus":"REJECTED"}"#),
            (200, r#"{"status":460,"detail":"TX_INVALID"}"#),
        ] {
            let v = classify_arcade_post(status, body);
            assert!(
                matches!(v, BroadcastVerdict::ProvenRejected { .. }),
                "expected ProvenRejected for HTTP {status} {body}, got {v:?}"
            );
        }

        let stale = classify_arcade_post(200, r#"{"txStatus":"MINED_IN_STALE_BLOCK"}"#);
        assert!(
            !matches!(stale, BroadcastVerdict::Accepted { .. }),
            "MINED_IN_STALE_BLOCK must never classify as Accepted: {stale:?}"
        );
        assert!(matches!(stale, BroadcastVerdict::Retryable { .. }));

        let pending_retry = classify_arcade_post(200, r#"{"txStatus":"PENDING_RETRY"}"#);
        assert!(matches!(pending_retry, BroadcastVerdict::Retryable { .. }));

        assert!(matches!(
            classify_arcade_tx_query(r#"{"txStatus":"MINED_IN_STALE_BLOCK"}"#),
            ArcadeTxQueryStatus::PendingRetry { .. }
        ));
        assert!(matches!(
            classify_arcade_tx_query(r#"{"txStatus":"MALFORMED","detail":"bad tx"}"#),
            ArcadeTxQueryStatus::Rejected { .. }
        ));
    }

    #[test]
    fn explicit_double_spend_classifier_rejects_loose_conflict_substring() {
        assert!(!is_explicit_double_spend_reason("HTTP 409 Conflict"));
        assert!(!is_explicit_double_spend_reason("policy conflict on relay"));
        assert!(!is_explicit_double_spend_reason("storage lock conflict"));
        assert!(!is_explicit_double_spend_reason("double check fee rate"));

        assert!(is_explicit_double_spend_reason("DOUBLE_SPEND_ATTEMPTED"));
        assert!(is_explicit_double_spend_reason("UTXO_SPENT (70): already spent"));
        assert!(is_explicit_double_spend_reason("txn-mempool-conflict"));
        assert!(is_explicit_double_spend_reason("double-spend detected"));
        assert!(is_explicit_double_spend_reason("bad-txns-inputs-spent"));
    }

    #[test]
    fn shared_broadcast_matchers_cover_known_missing_and_chain_limit() {
        assert!(is_already_known_tx_body("txn-already-in-mempool"));
        assert!(is_already_known_tx_body("Transaction already known"));
        assert!(!is_already_known_tx_body("missing-inputs"));

        assert!(is_missing_or_spent_broadcast_error("25: bad-txns-inputs-missingorspent"));
        assert!(is_missing_or_spent_broadcast_error("txn-mempool-conflict"));
        assert!(is_missing_or_spent_broadcast_error("parent rejected by node"));
        assert!(!is_missing_or_spent_broadcast_error("service unavailable"));

        assert!(is_too_long_mempool_chain_error("too-long-mempool-chain"));
        assert!(is_too_long_mempool_chain_error("too many unconfirmed ancestors"));
        assert!(!is_too_long_mempool_chain_error("insufficient fee"));
    }
}
