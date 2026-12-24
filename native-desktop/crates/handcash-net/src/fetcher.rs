// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Singleflight, rate-limited, hedged BEEF & rawTx fetcher running off the UI thread.

use crate::rate_limit::HostRateLimiter;
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use handcash_primitives::encoding::decode_hex;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, Mutex};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TxSourceKind {
    Beef,
    RawTx,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedTxSource {
    pub txid: String,
    pub kind: TxSourceKind,
    pub bytes: Vec<u8>,
    pub provider: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddressUnspentRow {
    pub txid: String,
    pub vout: u32,
    pub satoshis: u64,
    pub height: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProvenanceBatchStatus {
    Ready,
    Hydrating,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProvenanceBatchItem {
    pub outpoint: String,
    pub status: ProvenanceBatchStatus,
    #[serde(default)]
    pub atomic_beef_b64: Option<String>,
    #[serde(default)]
    pub origin_outpoint: Option<String>,
    #[serde(default)]
    pub origin_txid: Option<String>,
    #[serde(default)]
    pub hop_count: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProvenanceBatchResponse {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub items: Vec<ProvenanceBatchItem>,
    #[serde(default)]
    pub shared_origins: HashMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchError {
    InvalidTxid(String),
    NotFound(String),
    Transport(String),
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTxid(id) => write!(f, "invalid txid: {id}"),
            Self::NotFound(id) => write!(f, "source transaction not found: {id}"),
            Self::Transport(msg) => write!(f, "network error: {msg}"),
        }
    }
}

impl std::error::Error for FetchError {}

type InflightSlot = broadcast::Sender<Result<FetchedTxSource, FetchError>>;

/// Shared async HTTP chain fetcher with singleflight deduplication and per-host pacing.
#[derive(Clone)]
pub struct ChainFetcher {
    client: Client,
    limiter: HostRateLimiter,
    inflight: Arc<Mutex<HashMap<String, InflightSlot>>>,
    chain: &'static str,
}

/// Parse integer-seconds `Retry-After` header (capped at 60s).
fn parse_retry_after_header(resp: &reqwest::Response) -> Option<Duration> {
    let raw = resp.headers().get(reqwest::header::RETRY_AFTER)?.to_str().ok()?.trim();
    let secs: u64 = raw.parse().ok()?;
    Some(Duration::from_secs(secs.min(60)))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutpointSpentInfo {
    pub txid: String,
    pub vin: u32,
    pub confirmed: bool,
}

impl ChainFetcher {
    pub fn new(testnet: bool) -> Result<Self, FetchError> {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(DEFAULT_TIMEOUT)
            .pool_max_idle_per_host(6)
            .build()
            .map_err(|e| FetchError::Transport(e.to_string()))?;
        Ok(Self {
            client,
            limiter: HostRateLimiter::new(),
            inflight: Arc::new(Mutex::new(HashMap::new())),
            chain: if testnet { "test" } else { "main" },
        })
    }

    pub fn with_testnet(&self, testnet: bool) -> Self {
        let want = if testnet { "test" } else { "main" };
        if self.chain == want {
            return self.clone();
        }
        Self {
            client: self.client.clone(),
            limiter: self.limiter.clone(),
            inflight: Arc::new(Mutex::new(HashMap::new())),
            chain: want,
        }
    }

    pub fn limiter(&self) -> &HostRateLimiter {
        &self.limiter
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    pub fn is_testnet(&self) -> bool {
        self.chain == "test"
    }

    /// Fetch a single transaction's BEEF (or raw tx when `allow_raw` is true),
    /// deduplicating concurrent requests for the same txid via singleflight.
    pub async fn fetch_tx_source(
        &self,
        txid: &str,
        allow_raw: bool,
    ) -> Result<FetchedTxSource, FetchError> {
        let key = txid.trim().to_ascii_lowercase();
        if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(FetchError::InvalidTxid(txid.to_string()));
        }

        let inflight_key = format!("{key}:{}", if allow_raw { "raw" } else { "beef" });
        let mut rx_opt = None;
        let tx_slot = {
            let mut map = self.inflight.lock().await;
            if let Some(existing) = map.get(&inflight_key) {
                rx_opt = Some(existing.subscribe());
                None
            } else {
                let (tx, _) = broadcast::channel(1);
                map.insert(inflight_key.clone(), tx.clone());
                Some(tx)
            }
        };

        if let Some(mut rx) = rx_opt {
            return rx
                .recv()
                .await
                .map_err(|_| FetchError::Transport("singleflight cancelled".into()))?;
        }

        let res = self.fetch_uncached(&key, allow_raw).await;
        {
            let mut map = self.inflight.lock().await;
            map.remove(&inflight_key);
        }
        if let Some(tx) = tx_slot {
            let _ = tx.send(res.clone());
        }
        res
    }

    async fn fetch_uncached(
        &self,
        txid: &str,
        allow_raw: bool,
    ) -> Result<FetchedTxSource, FetchError> {
        // 1. Primary: WhatsOnChain BEEF.
        if let Ok(found) = self.fetch_woc_beef(txid).await {
            return Ok(found);
        }

        // 2. Optional raw fallback: Bitails -> WhatsOnChain /hex.
        if allow_raw {
            if let Ok(raw) = self.fetch_raw_fallback(txid).await {
                return Ok(raw);
            }
        }

        Err(FetchError::NotFound(txid.to_string()))
    }

    /// Fetch a raw transaction directly from non-GorillaPool chain providers
    /// (Bitails -> WhatsOnChain), deduplicated via singleflight.
    pub async fn fetch_raw_tx_direct(&self, txid: &str) -> Result<FetchedTxSource, FetchError> {
        let key = txid.trim().to_ascii_lowercase();
        if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(FetchError::InvalidTxid(txid.to_string()));
        }

        let inflight_key = format!("{key}:raw_direct");
        let mut rx_opt = None;
        let tx_slot = {
            let mut map = self.inflight.lock().await;
            if let Some(existing) = map.get(&inflight_key) {
                rx_opt = Some(existing.subscribe());
                None
            } else {
                let (tx, _) = broadcast::channel(1);
                map.insert(inflight_key.clone(), tx.clone());
                Some(tx)
            }
        };

        if let Some(mut rx) = rx_opt {
            return rx
                .recv()
                .await
                .map_err(|_| FetchError::Transport("singleflight cancelled".into()))?;
        }

        let res = match self.fetch_bitails_raw(&key).await {
            Ok(raw) => Ok(raw),
            Err(_) => self.fetch_woc_raw(&key).await,
        };
        {
            let mut map = self.inflight.lock().await;
            map.remove(&inflight_key);
        }
        if let Some(tx) = tx_slot {
            let _ = tx.send(res.clone());
        }
        res
    }

    async fn fetch_raw_fallback(&self, txid: &str) -> Result<FetchedTxSource, FetchError> {
        if let Ok(raw) = self.fetch_bitails_raw(txid).await {
            return Ok(raw);
        }
        self.fetch_woc_raw(txid).await
    }

    async fn fetch_woc_beef(&self, txid: &str) -> Result<FetchedTxSource, FetchError> {
        let host = "api.whatsonchain.com";
        let _permit = self
            .limiter
            .acquire(host, Duration::from_secs(8))
            .await
            .map_err(|_| FetchError::Transport("whatsonchain rate-limited".into()))?;
        let url = format!("https://{host}/v1/bsv/{}/tx/{txid}/beef", self.chain);
        let resp = self
            .client
            .get(&url)
            .header("Accept", "text/plain")
            .send()
            .await
            .map_err(|e| FetchError::Transport(e.to_string()))?;
        if resp.status().as_u16() == 429 || resp.status().is_server_error() {
            self.limiter.note_rate_limited(host, None).await;
            return Err(FetchError::Transport(format!("woc {}", resp.status())));
        }
        if !resp.status().is_success() {
            return Err(FetchError::NotFound(txid.to_string()));
        }
        self.limiter.note_success(host).await;
        let body = resp
            .text()
            .await
            .map_err(|e| FetchError::Transport(e.to_string()))?;
        let trimmed = body.trim();
        let bytes = if trimmed.len() % 2 == 0 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
            decode_hex(trimmed).map_err(|e| FetchError::Transport(e.to_string()))?
        } else {
            BASE64
                .decode(trimmed)
                .map_err(|e| FetchError::Transport(e.to_string()))?
        };
        if bytes.is_empty() {
            return Err(FetchError::NotFound(txid.to_string()));
        }
        Ok(FetchedTxSource {
            txid: txid.to_string(),
            kind: TxSourceKind::Beef,
            bytes,
            provider: "whatsonchain",
        })
    }

    async fn fetch_bitails_raw(&self, txid: &str) -> Result<FetchedTxSource, FetchError> {
        let host = if self.chain == "test" {
            "test-api.bitails.io"
        } else {
            "api.bitails.io"
        };
        let _permit = self
            .limiter
            .acquire(host, Duration::from_secs(8))
            .await
            .map_err(|_| FetchError::Transport("bitails rate-limited".into()))?;
        let url = format!("https://{host}/download/tx/{txid}/hex");
        let resp = self
            .client
            .get(&url)
            .header("Accept", "text/plain")
            .send()
            .await
            .map_err(|e| FetchError::Transport(e.to_string()))?;
        if resp.status().as_u16() == 429 || resp.status().is_server_error() {
            self.limiter.note_rate_limited(host, None).await;
            return Err(FetchError::Transport(format!("bitails {}", resp.status())));
        }
        if !resp.status().is_success() {
            return Err(FetchError::NotFound(txid.to_string()));
        }
        self.limiter.note_success(host).await;
        let text = resp
            .text()
            .await
            .map_err(|e| FetchError::Transport(e.to_string()))?;
        let bytes =
            decode_hex(text.trim()).map_err(|e| FetchError::Transport(e.to_string()))?;
        if bytes.is_empty() {
            return Err(FetchError::NotFound(txid.to_string()));
        }
        Ok(FetchedTxSource {
            txid: txid.to_string(),
            kind: TxSourceKind::RawTx,
            bytes,
            provider: "bitails",
        })
    }

    async fn fetch_woc_raw(&self, txid: &str) -> Result<FetchedTxSource, FetchError> {
        let host = "api.whatsonchain.com";
        let _permit = self
            .limiter
            .acquire(host, Duration::from_secs(8))
            .await
            .map_err(|_| FetchError::Transport("whatsonchain rate-limited".into()))?;
        let url = format!("https://{host}/v1/bsv/{}/tx/{txid}/hex", self.chain);
        let resp = self
            .client
            .get(&url)
            .header("Accept", "text/plain")
            .send()
            .await
            .map_err(|e| FetchError::Transport(e.to_string()))?;
        if resp.status().as_u16() == 429 || resp.status().is_server_error() {
            self.limiter.note_rate_limited(host, None).await;
            return Err(FetchError::Transport(format!("woc hex {}", resp.status())));
        }
        if !resp.status().is_success() {
            return Err(FetchError::NotFound(txid.to_string()));
        }
        self.limiter.note_success(host).await;
        let text = resp
            .text()
            .await
            .map_err(|e| FetchError::Transport(e.to_string()))?;
        let bytes =
            decode_hex(text.trim()).map_err(|e| FetchError::Transport(e.to_string()))?;
        if bytes.is_empty() {
            return Err(FetchError::NotFound(txid.to_string()));
        }
        Ok(FetchedTxSource {
            txid: txid.to_string(),
            kind: TxSourceKind::RawTx,
            bytes,
            provider: "whatsonchain-raw",
        })
    }

    /// Hydrate a batch of unique txids with bounded concurrency (max 3 in flight).
    pub async fn fetch_batch(
        &self,
        txids: &[String],
        allow_raw: bool,
    ) -> (HashMap<String, FetchedTxSource>, Vec<String>) {
        let mut unique: Vec<String> = txids
            .iter()
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .collect();
        unique.sort();
        unique.dedup();

        let sem = Arc::new(tokio::sync::Semaphore::new(3));
        let mut handles = Vec::with_capacity(unique.len());
        for txid in unique {
            let fetcher = self.clone();
            let sem = Arc::clone(&sem);
            handles.push(tokio::spawn(async move {
                let _permit = sem.acquire_owned().await.ok()?;
                let res = fetcher.fetch_tx_source(&txid, allow_raw).await;
                Some((txid, res))
            }));
        }

        let mut found = HashMap::new();
        let mut missing = Vec::new();
        for handle in handles {
            if let Ok(Some((txid, res))) = handle.await {
                match res {
                    Ok(src) => {
                        found.insert(txid, src);
                    }
                    Err(_) => missing.push(txid),
                }
            }
        }
        (found, missing)
    }

    /// Batch-fetch BRC-150 provenance BEEF bundles from the BRC-CLOUD provenance overlay.
    /// Returns an empty response on testnet or when `outpoints` is empty.
    pub async fn fetch_provenance_beef_batch(
        &self,
        outpoints: &[String],
    ) -> Result<ProvenanceBatchResponse, FetchError> {
        if outpoints.is_empty() || self.is_testnet() {
            return Ok(ProvenanceBatchResponse::default());
        }
        self.fetch_brc_cloud_provenance_beef_batch(
            handcash_primitives::PUBLIC_BRC_CLOUD_ORIGIN,
            outpoints,
        )
        .await
    }

    pub async fn fetch_brc_cloud_provenance_beef_batch(
        &self,
        base_url: &str,
        outpoints: &[String],
    ) -> Result<ProvenanceBatchResponse, FetchError> {
        if outpoints.is_empty() {
            return Ok(ProvenanceBatchResponse::default());
        }
        let capped: Vec<&str> = outpoints.iter().take(50).map(|s| s.as_str()).collect();
        let base = base_url.trim_end_matches('/');
        let host = base
            .split("://")
            .nth(1)
            .unwrap_or(base)
            .split('/')
            .next()
            .unwrap_or(base);
        let _permit = self
            .limiter
            .acquire(host, Duration::from_secs(6))
            .await
            .map_err(|_| FetchError::Transport("brc-cloud rate-limited".into()))?;
        let url = format!("{base}/v1/provenance/beef-batch");
        let body = serde_json::json!({
            "outpoints": capped,
            "dedupeOrigins": true,
        });
        let resp = self
            .client
            .post(&url)
            .timeout(Duration::from_secs(15))
            .json(&body)
            .send()
            .await
            .map_err(|e| FetchError::Transport(e.to_string()))?;
        if resp.status().as_u16() == 429 || resp.status().is_server_error() {
            let retry_after = parse_retry_after_header(&resp);
            self.limiter.note_rate_limited(host, retry_after).await;
            return Err(FetchError::Transport(format!(
                "brc-cloud provenance batch {}",
                resp.status()
            )));
        }
        if !resp.status().is_success() {
            return Err(FetchError::Transport(format!(
                "brc-cloud provenance batch {}",
                resp.status()
            )));
        }
        let parsed: ProvenanceBatchResponse = resp
            .json()
            .await
            .map_err(|e| FetchError::Transport(format!("brc-cloud provenance batch json: {e}")))?;
        if !parsed.ok {
            return Err(FetchError::Transport(
                "brc-cloud provenance batch returned ok=false".into(),
            ));
        }
        Ok(parsed)
    }

    /// Fetch unspent UTXOs for a P2PKH `address` (BRC-CLOUD worker primary, Bitails secondary, rate-limited WhatsOnChain fallback).
    pub async fn fetch_address_unspent(
        &self,
        address: &str,
    ) -> Result<Vec<AddressUnspentRow>, FetchError> {
        let addr = address.trim();
        if addr.is_empty() {
            return Err(FetchError::InvalidTxid("empty address".into()));
        }
        if let Ok(rows) = self
            .fetch_brc_cloud_address_unspent(handcash_primitives::PUBLIC_BRC_CLOUD_ORIGIN, addr)
            .await
        {
            return Ok(rows);
        }
        if let Ok(rows) = self.fetch_bitails_address_unspent(addr).await {
            return Ok(rows);
        }
        self.fetch_woc_address_unspent(addr).await
    }

    pub async fn fetch_brc_cloud_address_unspent(
        &self,
        base_url: &str,
        address: &str,
    ) -> Result<Vec<AddressUnspentRow>, FetchError> {
        let base = base_url.trim_end_matches('/');
        let host = base
            .split("://")
            .nth(1)
            .unwrap_or(base)
            .split('/')
            .next()
            .unwrap_or(base);
        let _permit = self
            .limiter
            .acquire(host, Duration::from_secs(6))
            .await
            .map_err(|_| FetchError::Transport("brc-cloud rate-limited".into()))?;
        let url = format!("{base}/v1/chain/address/{address}/unspent?chain={}", self.chain);
        let resp = self
            .client
            .get(&url)
            .send()
            .await
            .map_err(|e| FetchError::Transport(e.to_string()))?;
        if resp.status().as_u16() == 429 || resp.status().is_server_error() {
            let retry_after = parse_retry_after_header(&resp);
            self.limiter.note_rate_limited(host, retry_after).await;
            return Err(FetchError::Transport(format!("brc-cloud unspent {}", resp.status())));
        }
        if !resp.status().is_success() {
            return Err(FetchError::Transport(format!("brc-cloud unspent {}", resp.status())));
        }
        self.limiter.note_success(host).await;
        let val: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| FetchError::Transport(e.to_string()))?;
        parse_brc_cloud_unspent_json(&val)
            .ok_or_else(|| FetchError::Transport("brc-cloud unspent invalid json".into()))
    }

    async fn fetch_bitails_address_unspent(
        &self,
        address: &str,
    ) -> Result<Vec<AddressUnspentRow>, FetchError> {
        let host = if self.chain == "test" {
            "test-api.bitails.io"
        } else {
            "api.bitails.io"
        };
        let _permit = self
            .limiter
            .acquire(host, Duration::from_secs(6))
            .await
            .map_err(|_| FetchError::Transport("bitails rate-limited".into()))?;
        let url = format!("https://{host}/address/{address}/unspent");
        let resp = self
            .client
            .get(&url)
            .send()
            .await
            .map_err(|e| FetchError::Transport(e.to_string()))?;
        if resp.status().as_u16() == 429 || resp.status().is_server_error() {
            let retry_after = parse_retry_after_header(&resp);
            self.limiter.note_rate_limited(host, retry_after).await;
            return Err(FetchError::Transport(format!("bitails unspent {}", resp.status())));
        }
        if !resp.status().is_success() {
            return Err(FetchError::Transport(format!("bitails unspent {}", resp.status())));
        }
        self.limiter.note_success(host).await;
        let val: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| FetchError::Transport(e.to_string()))?;
        Ok(parse_bitails_unspent_json(&val))
    }

    async fn fetch_woc_address_unspent(
        &self,
        address: &str,
    ) -> Result<Vec<AddressUnspentRow>, FetchError> {
        let host = "api.whatsonchain.com";
        let _permit = self
            .limiter
            .acquire(host, Duration::from_secs(8))
            .await
            .map_err(|_| FetchError::Transport("whatsonchain rate-limited".into()))?;
        let url = format!("https://{host}/v1/bsv/{}/address/{address}/unspent", self.chain);
        let resp = self
            .client
            .get(&url)
            .send()
            .await
            .map_err(|e| FetchError::Transport(e.to_string()))?;
        if resp.status().as_u16() == 429 || resp.status().is_server_error() {
            let retry_after = parse_retry_after_header(&resp);
            self.limiter.note_rate_limited(host, retry_after).await;
            return Err(FetchError::Transport(format!("woc unspent {}", resp.status())));
        }
        if !resp.status().is_success() {
            return Err(FetchError::Transport(format!("woc unspent {}", resp.status())));
        }
        self.limiter.note_success(host).await;
        let val: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| FetchError::Transport(e.to_string()))?;
        Ok(parse_woc_unspent_json(&val))
    }

    /// Query WhatsOnChain `/tx/{txid}/{vout}/spent` to check whether an outpoint has
    /// already been spent on chain. Returns `Ok(None)` when unspent (404 / empty JSON);
    /// callers must check `info.confirmed` before treating a spend as final.
    pub async fn fetch_outpoint_spent(
        &self,
        txid: &str,
        vout: u32,
    ) -> Result<Option<OutpointSpentInfo>, FetchError> {
        let needle = txid.trim().to_ascii_lowercase();
        if needle.len() != 64 || !needle.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(FetchError::InvalidTxid(needle));
        }
        let host = "api.whatsonchain.com";
        let _permit = self
            .limiter
            .acquire(host, Duration::from_secs(6))
            .await
            .map_err(|_| FetchError::Transport("whatsonchain rate-limited".into()))?;
        let url = format!(
            "https://{host}/v1/bsv/{}/tx/{needle}/{vout}/spent",
            self.chain
        );
        let resp = self
            .client
            .get(&url)
            .send()
            .await
            .map_err(|e| FetchError::Transport(e.to_string()))?;
        let code = resp.status().as_u16();
        if code == 404 {
            self.limiter.note_success(host).await;
            return Ok(None);
        }
        if code == 429 || resp.status().is_server_error() {
            let retry_after = parse_retry_after_header(&resp);
            self.limiter.note_rate_limited(host, retry_after).await;
            return Err(FetchError::Transport(format!("woc spent {code}")));
        }
        if !resp.status().is_success() {
            return Err(FetchError::Transport(format!("woc spent {code}")));
        }
        self.limiter.note_success(host).await;
        let text = resp
            .text()
            .await
            .map_err(|e| FetchError::Transport(e.to_string()))?;
        let trimmed = text.trim();
        if trimmed.is_empty() || trimmed == "null" || trimmed == "{}" {
            return Ok(None);
        }
        let val: serde_json::Value = serde_json::from_str(trimmed)
            .map_err(|e| FetchError::Transport(format!("woc spent invalid json: {e}")))?;
        Ok(parse_woc_outpoint_spent_json(&val))
    }
}

/// Parse a WhatsOnChain `/tx/{txid}/{vout}/spent` JSON response.
pub fn parse_woc_outpoint_spent_json(val: &serde_json::Value) -> Option<OutpointSpentInfo> {
    let obj = val.as_object()?;
    let txid = obj
        .get("txid")
        .and_then(|v| v.as_str())?
        .trim()
        .to_ascii_lowercase();
    if txid.len() != 64 || !txid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let vin = obj.get("vin").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
    let confirmed = obj
        .get("status")
        .and_then(|v| v.as_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("confirmed"));
    Some(OutpointSpentInfo {
        txid,
        vin,
        confirmed,
    })
}

fn dedup_unspent_rows(rows: Vec<AddressUnspentRow>) -> Vec<AddressUnspentRow> {
    let mut seen = std::collections::HashSet::with_capacity(rows.len());
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        if row.satoshis == 0 || row.txid.len() != 64 || !row.txid.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        if seen.insert((row.txid.clone(), row.vout)) {
            out.push(row);
        }
    }
    out
}

pub fn parse_brc_cloud_unspent_json(val: &serde_json::Value) -> Option<Vec<AddressUnspentRow>> {
    let arr = val.get("utxos")?.as_array()?;
    let rows = arr
        .iter()
        .filter_map(|item| {
            let txid = item
                .get("txid")
                .or_else(|| item.get("tx_hash"))
                .and_then(|v| v.as_str())?
                .trim()
                .to_ascii_lowercase();
            let vout = item
                .get("vout")
                .or_else(|| item.get("tx_pos"))
                .and_then(|v| v.as_u64())? as u32;
            let satoshis = item
                .get("satoshis")
                .or_else(|| item.get("value"))
                .and_then(|v| v.as_u64())?;
            let height = item
                .get("height")
                .or_else(|| item.get("blockheight"))
                .and_then(|v| v.as_u64())
                .filter(|&h| h > 0);
            Some(AddressUnspentRow {
                txid,
                vout,
                satoshis,
                height,
            })
        })
        .collect();
    Some(dedup_unspent_rows(rows))
}

pub fn parse_bitails_unspent_json(val: &serde_json::Value) -> Vec<AddressUnspentRow> {
    let items = val
        .get("unspent")
        .and_then(|v| v.as_array())
        .or_else(|| val.as_array());
    let Some(arr) = items else {
        return Vec::new();
    };
    let rows = arr
        .iter()
        .filter_map(|item| {
            let txid = item
                .get("txid")
                .or_else(|| item.get("tx_hash"))
                .and_then(|v| v.as_str())?
                .trim()
                .to_ascii_lowercase();
            let vout = item
                .get("vout")
                .or_else(|| item.get("tx_pos"))
                .and_then(|v| v.as_u64())? as u32;
            let satoshis = item
                .get("satoshis")
                .or_else(|| item.get("value"))
                .and_then(|v| v.as_u64())?;
            let height = item
                .get("blockheight")
                .or_else(|| item.get("height"))
                .and_then(|v| v.as_u64())
                .filter(|&h| h > 0);
            Some(AddressUnspentRow {
                txid,
                vout,
                satoshis,
                height,
            })
        })
        .collect();
    dedup_unspent_rows(rows)
}

pub fn parse_woc_unspent_json(val: &serde_json::Value) -> Vec<AddressUnspentRow> {
    let Some(arr) = val.as_array() else {
        return Vec::new();
    };
    let rows = arr
        .iter()
        .filter_map(|item| {
            let txid = item
                .get("tx_hash")
                .or_else(|| item.get("txid"))
                .and_then(|v| v.as_str())?
                .trim()
                .to_ascii_lowercase();
            let vout = item
                .get("tx_pos")
                .or_else(|| item.get("vout"))
                .and_then(|v| v.as_u64())? as u32;
            let satoshis = item
                .get("value")
                .or_else(|| item.get("satoshis"))
                .and_then(|v| v.as_u64())?;
            let height = item
                .get("height")
                .and_then(|v| v.as_u64())
                .filter(|&h| h > 0);
            Some(AddressUnspentRow {
                txid,
                vout,
                satoshis,
                height,
            })
        })
        .collect();
    dedup_unspent_rows(rows)
}

#[cfg(test)]
mod unspent_tests {
    use super::*;

    #[test]
    fn parses_bitails_and_woc_unspent_payloads_and_dedups() {
        let txid = "a".repeat(64);
        let bitails = serde_json::json!({
            "unspent": [
                {"txid": txid.to_uppercase(), "vout": 1, "satoshis": 5000, "blockheight": 900123},
                {"txid": txid, "vout": 1, "satoshis": 5000, "blockheight": 900123},
                {"txid": txid, "vout": 2, "satoshis": 0, "blockheight": 0}
            ]
        });
        let b = parse_bitails_unspent_json(&bitails);
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].txid, txid);
        assert_eq!(b[0].vout, 1);
        assert_eq!(b[0].satoshis, 5000);
        assert_eq!(b[0].height, Some(900123));

        let woc = serde_json::json!([
            {"tx_hash": txid, "tx_pos": 0, "value": 1200, "height": 0}
        ]);
        let w = parse_woc_unspent_json(&woc);
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].vout, 0);
        assert_eq!(w[0].satoshis, 1200);
        assert_eq!(w[0].height, None);

        let cloud = serde_json::json!({
            "address": "1abc",
            "chain": "main",
            "sats": 2500,
            "utxos": [
                {"outpoint": format!("{txid}.0"), "txid": txid, "vout": 0, "satoshis": 2500, "height": 900200}
            ],
            "source": "bitails"
        });
        let c = parse_brc_cloud_unspent_json(&cloud).expect("valid cloud payload");
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].satoshis, 2500);
        assert_eq!(c[0].height, Some(900200));
        assert!(parse_brc_cloud_unspent_json(&serde_json::json!({"error": "unavailable"})).is_none());
    }

    #[test]
    fn parses_woc_outpoint_spent_json_strictly() {
        let spender = "b".repeat(64);
        let conf = serde_json::json!({ "txid": spender.to_uppercase(), "vin": 2, "status": "confirmed" });
        let parsed = parse_woc_outpoint_spent_json(&conf).expect("confirmed spend");
        assert_eq!(parsed.txid, spender);
        assert_eq!(parsed.vin, 2);
        assert!(parsed.confirmed);

        let mempool = serde_json::json!({ "txid": spender, "vin": 0, "status": "unconfirmed" });
        let parsed_unconf = parse_woc_outpoint_spent_json(&mempool).expect("unconfirmed spend");
        assert!(!parsed_unconf.confirmed);

        assert!(parse_woc_outpoint_spent_json(&serde_json::json!({})).is_none());
        assert!(parse_woc_outpoint_spent_json(&serde_json::json!({ "txid": "not-hex", "status": "confirmed" })).is_none());
    }
}
