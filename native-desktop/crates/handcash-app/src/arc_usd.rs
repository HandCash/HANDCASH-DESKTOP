// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Native USDC on Circle Arc (EVM) wallet + optional Labs wrap/redeem onto BSV.
//!
//! 1:1 Rust port of `src/wallet/arcUsdc/{chain,erc20,rlp,rpc,tx,arcUsdWallet,fractionalize,wrap}.ts`.
//! - Native Arc USD hold/send/receive does NOT require Labs.
//! - Wrap/redeem onto BSV claim units is gated by `LabFeature::ArcUsdc`.

use crate::machines::MarketCoin;
use crate::multicoin::{derive_coin_private_key, derive_native_coin_address, keccak256, to_eip55_checksum};
use crate::state::{now_ms, AppServices, LabFeature, SessionSummary};
use handcash_primitives::encoding::{decode_hex, encode_hex};
use handcash_primitives::keys::{sign_ecdsa_prehash_recoverable, SecretKeyBytes};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::time::Duration;

pub const ARC_USDC_ERC20: &str = "0x3600000000000000000000000000000000000000";
pub const ARC_USDC_DECIMALS: u8 = 6;
pub const ARC_MAINNET_CHAIN_ID: u64 = 5042;
pub const ARC_TESTNET_CHAIN_ID: u64 = 5042002;
pub const ARC_MAINNET_RPC: &str = "https://rpc.mainnet.arc.io";
pub const ARC_TESTNET_RPC: &str = "https://rpc.testnet.arc.io";
pub const ARC_USD_STORE_BASE: &str = "handcash.arcUsd.v1";
pub const ARC_WRAP_STORE_BASE: &str = "handcash.arcUsdcWrap.v1";

/// ERC-20 `transfer(address,uint256)` selector.
pub const TRANSFER_SELECTOR: &str = "a9059cbb";
/// ERC-20 `balanceOf(address)` selector.
pub const BALANCE_OF_SELECTOR: &str = "70a08231";
/// 1 USDC atom (6 dec) = 10^12 wei (18 dec).
const WEI_PER_ATOM: u128 = 1_000_000_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ArcNetwork {
    #[serde(rename = "arc-mainnet")]
    Mainnet,
    #[serde(rename = "arc-testnet")]
    Testnet,
}

impl ArcNetwork {
    pub const fn chain_id(self) -> u64 {
        match self {
            Self::Mainnet => ARC_MAINNET_CHAIN_ID,
            Self::Testnet => ARC_TESTNET_CHAIN_ID,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mainnet => "arc-mainnet",
            Self::Testnet => "arc-testnet",
        }
    }

    pub const fn default_rpc(self) -> &'static str {
        match self {
            Self::Mainnet => ARC_MAINNET_RPC,
            Self::Testnet => ARC_TESTNET_RPC,
        }
    }

    pub fn from_chain_id(chain_id: u64) -> Option<Self> {
        match chain_id {
            ARC_MAINNET_CHAIN_ID => Some(Self::Mainnet),
            ARC_TESTNET_CHAIN_ID => Some(Self::Testnet),
            _ => None,
        }
    }
}

pub fn is_arc_usdc_token(address: &str) -> bool {
    address.trim().eq_ignore_ascii_case(ARC_USDC_ERC20)
}

pub fn assert_arc_usdc_only(chain_id: u64, token_address: Option<&str>) -> Result<ArcNetwork, String> {
    let net = ArcNetwork::from_chain_id(chain_id).ok_or_else(|| {
        format!("ARC_USDC_CHAIN: USDC fractionalization is Arc-only (got chainId {chain_id})")
    })?;
    if let Some(addr) = token_address {
        if !addr.trim().is_empty() && !is_arc_usdc_token(addr) {
            return Err(format!(
                "ARC_USDC_TOKEN: only Arc USDC at {ARC_USDC_ERC20} is accepted (got {addr})"
            ));
        }
    }
    Ok(net)
}

// ---------------------------------------------------------------------------
// Minimal RLP for legacy EIP-155 transactions (`src/wallet/arcUsdc/rlp.ts`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub enum RlpItem {
    Bytes(Vec<u8>),
    List(Vec<RlpItem>),
}

fn encode_rlp_length(n: usize) -> Vec<u8> {
    if n == 0 {
        return vec![0];
    }
    let bytes = n.to_be_bytes();
    let first = bytes.iter().position(|&b| b != 0).unwrap_or(bytes.len() - 1);
    bytes[first..].to_vec()
}

pub fn rlp_uint(value: u128) -> Vec<u8> {
    if value == 0 {
        return Vec::new();
    }
    let bytes = value.to_be_bytes();
    let first = bytes.iter().position(|&b| b != 0).unwrap_or(bytes.len() - 1);
    bytes[first..].to_vec()
}

pub fn rlp_encode(item: &RlpItem) -> Vec<u8> {
    match item {
        RlpItem::Bytes(b) => {
            if b.len() == 1 && b[0] < 0x80 {
                return b.clone();
            }
            if b.len() <= 55 {
                let mut out = Vec::with_capacity(1 + b.len());
                out.push(0x80 + b.len() as u8);
                out.extend_from_slice(b);
                return out;
            }
            let len = encode_rlp_length(b.len());
            let mut out = Vec::with_capacity(1 + len.len() + b.len());
            out.push(0xb7 + len.len() as u8);
            out.extend_from_slice(&len);
            out.extend_from_slice(b);
            out
        }
        RlpItem::List(items) => {
            let mut payload = Vec::new();
            for it in items {
                payload.extend_from_slice(&rlp_encode(it));
            }
            if payload.len() <= 55 {
                let mut out = Vec::with_capacity(1 + payload.len());
                out.push(0xc0 + payload.len() as u8);
                out.extend_from_slice(&payload);
                return out;
            }
            let len = encode_rlp_length(payload.len());
            let mut out = Vec::with_capacity(1 + len.len() + payload.len());
            out.push(0xf7 + len.len() as u8);
            out.extend_from_slice(&len);
            out.extend_from_slice(&payload);
            out
        }
    }
}

// ---------------------------------------------------------------------------
// EIP-155 legacy transaction signing (`src/wallet/arcUsdc/tx.ts`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct LegacyArcTx {
    pub nonce: u64,
    pub gas_price: u128,
    pub gas_limit: u128,
    pub to: String,
    pub value: u128,
    pub data: Vec<u8>,
    pub chain_id: u64,
}

fn trim_leading_zeros(bytes: &[u8]) -> Vec<u8> {
    let first = bytes.iter().position(|&b| b != 0).unwrap_or(bytes.len());
    bytes[first..].to_vec()
}

pub fn sign_legacy_arc_tx(tx: &LegacyArcTx, privkey: &SecretKeyBytes) -> Result<String, String> {
    let to_norm = to_eip55_checksum(&tx.to)?;
    let to_bytes = decode_hex(&to_norm[2..]).map_err(|_| "Invalid 0x address".to_string())?;
    let unsigned = rlp_encode(&RlpItem::List(vec![
        RlpItem::Bytes(rlp_uint(tx.nonce as u128)),
        RlpItem::Bytes(rlp_uint(tx.gas_price)),
        RlpItem::Bytes(rlp_uint(tx.gas_limit)),
        RlpItem::Bytes(to_bytes.clone()),
        RlpItem::Bytes(rlp_uint(tx.value)),
        RlpItem::Bytes(tx.data.clone()),
        RlpItem::Bytes(rlp_uint(tx.chain_id as u128)),
        RlpItem::Bytes(Vec::new()),
        RlpItem::Bytes(Vec::new()),
    ]));
    let digest = keccak256(&unsigned);
    let (compact, recovery) = sign_ecdsa_prehash_recoverable(privkey, &digest)
        .map_err(|e| format!("ARC_USD_SIGN: {e}"))?;
    let r = trim_leading_zeros(&compact[0..32]);
    let s = trim_leading_zeros(&compact[32..64]);
    let v = (tx.chain_id as u128) * 2 + 35 + (recovery as u128);
    let raw = rlp_encode(&RlpItem::List(vec![
        RlpItem::Bytes(rlp_uint(tx.nonce as u128)),
        RlpItem::Bytes(rlp_uint(tx.gas_price)),
        RlpItem::Bytes(rlp_uint(tx.gas_limit)),
        RlpItem::Bytes(to_bytes),
        RlpItem::Bytes(rlp_uint(tx.value)),
        RlpItem::Bytes(tx.data.clone()),
        RlpItem::Bytes(rlp_uint(v)),
        RlpItem::Bytes(r),
        RlpItem::Bytes(s),
    ]));
    Ok(format!("0x{}", encode_hex(&raw)))
}

// ---------------------------------------------------------------------------
// ERC-20 ABI helpers (`src/wallet/arcUsdc/erc20.ts`)
// ---------------------------------------------------------------------------

fn pad_address_word(address: &str) -> Result<String, String> {
    let norm = to_eip55_checksum(address)?;
    Ok(format!("{:0>64}", norm[2..].to_ascii_lowercase()))
}

fn pad_u128_word(val: u128) -> String {
    format!("{val:064x}")
}

pub fn encode_balance_of(owner: &str) -> Result<String, String> {
    Ok(format!("0x{BALANCE_OF_SELECTOR}{}", pad_address_word(owner)?))
}

pub fn encode_transfer(to: &str, atoms: u128) -> Result<String, String> {
    Ok(format!(
        "0x{TRANSFER_SELECTOR}{}{}",
        pad_address_word(to)?,
        pad_u128_word(atoms)
    ))
}

pub fn transfer_data_bytes(to: &str, atoms: u128) -> Result<Vec<u8>, String> {
    let hex_str = encode_transfer(to, atoms)?;
    decode_hex(&hex_str[2..]).map_err(|e| format!("ARC_USD_ABI: {e}"))
}

pub fn decode_uint256_u128(hex: &str) -> Result<u128, String> {
    let body = hex.trim().strip_prefix("0x").or_else(|| hex.trim().strip_prefix("0X")).unwrap_or(hex.trim());
    if body.is_empty() {
        return Ok(0);
    }
    if !body.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("ARC_USD_RPC: bad uint256".into());
    }
    let trimmed = body.trim_start_matches('0');
    if trimmed.is_empty() {
        return Ok(0);
    }
    u128::from_str_radix(trimmed, 16).map_err(|_| "ARC_USD_RPC: uint256 overflow".into())
}

pub const fn wei_to_atoms(wei: u128) -> u128 {
    wei / WEI_PER_ATOM
}

pub const fn wei_to_atoms_ceil(wei: u128) -> u128 {
    (wei / WEI_PER_ATOM) + if wei % WEI_PER_ATOM == 0 { 0 } else { 1 }
}

pub fn format_usdc_atoms(atoms: u128) -> String {
    let scale = 1_000_000u128;
    let whole = atoms / scale;
    let frac = format!("{:06}", atoms % scale);
    let frac_trimmed = frac.trim_end_matches('0');
    if frac_trimmed.is_empty() {
        whole.to_string()
    } else {
        format!("{whole}.{frac_trimmed}")
    }
}

pub fn parse_positive_atoms(raw: &str) -> Result<u128, String> {
    let t = raw.trim();
    if t.is_empty() || t.starts_with('0') || !t.bytes().all(|b| b.is_ascii_digit()) {
        return Err("ARC_USD_AMOUNT: USDC amount must be a positive integer of 6-decimal atoms".into());
    }
    t.parse::<u128>()
        .map_err(|_| "ARC_USD_AMOUNT: USDC amount out of range".into())
}

// ---------------------------------------------------------------------------
// Minimal Arc JSON-RPC client (`src/wallet/arcUsdc/rpc.ts`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct ArcRpcClient {
    pub network: ArcNetwork,
    pub rpc_url: String,
    http: reqwest::Client,
}

impl ArcRpcClient {
    pub fn new(network: ArcNetwork) -> Result<Self, String> {
        Self::with_url(network, network.default_rpc())
    }

    pub fn with_url(network: ArcNetwork, rpc_url: impl Into<String>) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| format!("ARC_USD_RPC: HTTP client error: {e}"))?;
        Ok(Self {
            network,
            rpc_url: rpc_url.into(),
            http,
        })
    }

    pub async fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        let resp = self
            .http
            .post(&self.rpc_url)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": method,
                "params": params,
            }))
            .send()
            .await
            .map_err(|e| format!("ARC_USD_RPC: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("ARC_USD_RPC: HTTP {} from {}", resp.status().as_u16(), self.rpc_url));
        }
        let body: Value = resp.json().await.map_err(|e| format!("ARC_USD_RPC: invalid JSON: {e}"))?;
        if let Some(err) = body.get("error") {
            let msg = err
                .get("message")
                .and_then(Value::as_str)
                .map(ToString::to_string)
                .unwrap_or_else(|| err.to_string());
            return Err(format!("ARC_USD_RPC: {msg}"));
        }
        Ok(body.get("result").cloned().unwrap_or(Value::Null))
    }

    pub async fn eth_chain_id(&self) -> Result<u64, String> {
        let val = self.call("eth_chainId", json!([])).await?;
        let s = val.as_str().ok_or("ARC_USD_RPC: bad eth_chainId")?;
        let id = decode_uint256_u128(s)? as u64;
        if id == 0 {
            return Err("ARC_USD_RPC: bad eth_chainId".into());
        }
        Ok(id)
    }

    pub async fn eth_get_transaction_count(&self, address: &str) -> Result<u64, String> {
        let val = self.call("eth_getTransactionCount", json!([address, "pending"])).await?;
        let s = val.as_str().ok_or("ARC_USD_RPC: bad nonce")?;
        Ok(decode_uint256_u128(s)? as u64)
    }

    pub async fn eth_gas_price(&self) -> Result<u128, String> {
        let val = self.call("eth_gasPrice", json!([])).await?;
        let s = val.as_str().ok_or("ARC_USD_RPC: bad gasPrice")?;
        decode_uint256_u128(s)
    }

    pub async fn eth_estimate_gas(&self, from: &str, to: &str, data: &str) -> Result<u128, String> {
        let val = self
            .call(
                "eth_estimateGas",
                json!([{ "from": from, "to": to, "data": data }]),
            )
            .await?;
        let s = val.as_str().ok_or("ARC_USD_RPC: bad estimateGas")?;
        decode_uint256_u128(s)
    }

    pub async fn eth_call(&self, to: &str, data: &str, from: Option<&str>) -> Result<String, String> {
        let mut tx = json!({ "to": to, "data": data });
        if let Some(f) = from {
            tx["from"] = json!(f);
        }
        let val = self.call("eth_call", json!([tx, "latest"])).await?;
        val.as_str()
            .map(ToString::to_string)
            .ok_or_else(|| "ARC_USD_RPC: bad eth_call result".to_string())
    }

    pub async fn eth_send_raw_transaction(&self, raw_hex: &str) -> Result<String, String> {
        let val = self.call("eth_sendRawTransaction", json!([raw_hex])).await?;
        let hash = val.as_str().ok_or("ARC_USD_RPC: bad tx hash from eth_sendRawTransaction")?;
        let clean = hash.trim().to_ascii_lowercase();
        if clean.len() != 66 || !clean.starts_with("0x") || !clean[2..].bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("ARC_USD_RPC: bad tx hash from eth_sendRawTransaction".into());
        }
        Ok(clean)
    }

    pub async fn read_usdc_balance(&self, owner: &str) -> Result<u128, String> {
        let data = encode_balance_of(owner)?;
        let raw = self.eth_call(ARC_USDC_ERC20, &data, Some(owner)).await?;
        decode_uint256_u128(&raw)
    }

    pub async fn eth_get_transaction_receipt(&self, tx_hash: &str) -> Result<Value, String> {
        self.call("eth_getTransactionReceipt", json!([tx_hash])).await
    }

    pub async fn eth_block_number(&self) -> Result<u64, String> {
        let val = self.call("eth_blockNumber", json!([])).await?;
        let s = val.as_str().ok_or("ARC_USD_RPC: bad eth_blockNumber")?;
        Ok(decode_uint256_u128(s)? as u64)
    }
}

// ---------------------------------------------------------------------------
// Durable Store & Native Arc USD Wallet (`src/wallet/arcUsdc/arcUsdWallet.ts`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArcUsdStore {
    pub spendable: String,
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendArcUsdResult {
    pub chain: String,
    pub txid: String,
    pub amount: String,
    pub fee: String,
    pub status: String,
}

fn arc_network_for_summary(summary: &SessionSummary) -> ArcNetwork {
    if summary.chain.eq_ignore_ascii_case("test") {
        ArcNetwork::Testnet
    } else {
        ArcNetwork::Mainnet
    }
}

fn arc_store_key(summary: &SessionSummary) -> String {
    format!(
        "{ARC_USD_STORE_BASE}:wallet:{}:{}:{}",
        summary.chain,
        summary.account_index,
        summary.identity_key.trim().to_ascii_lowercase()
    )
}

pub fn read_arc_usd_store(services: &AppServices, summary: &SessionSummary) -> ArcUsdStore {
    let key = arc_store_key(summary);
    services
        .durable
        .get(&key)
        .and_then(|raw| serde_json::from_str::<ArcUsdStore>(&raw).ok())
        .filter(|s| !s.spendable.is_empty())
        .unwrap_or_else(|| ArcUsdStore {
            spendable: "0".into(),
            updated_at: 0,
        })
}

pub fn write_arc_usd_store(services: &AppServices, summary: &SessionSummary, store: &ArcUsdStore) {
    let key = arc_store_key(summary);
    if let Ok(raw) = serde_json::to_string(store) {
        let _ = services.durable.set(&key, &raw, false);
    }
}

pub fn get_arc_usd_address(services: &AppServices) -> Result<Value, String> {
    let address = services.derive_account_coin_address(MarketCoin::ArcUsd)?;
    Ok(json!({
        "chain": "arc-usd",
        "address": address,
        "decimals": ARC_USDC_DECIMALS,
        "minConfirmations": 1,
    }))
}

/// Refresh native Arc USDC balance via JSON-RPC and persist to durable storage.
pub async fn refresh_arc_usd_balance(
    services: &AppServices,
    rpc_override: Option<&str>,
) -> Result<(String, u128), String> {
    let summary = services
        .current_session_summary()
        .ok_or_else(|| "Unlock the wallet first.".to_string())?;
    let address = services.derive_account_coin_address(MarketCoin::ArcUsd)?;
    let net = arc_network_for_summary(&summary);
    let client = match rpc_override {
        Some(url) => ArcRpcClient::with_url(net, url)?,
        None => ArcRpcClient::new(net)?,
    };
    let atoms = client.read_usdc_balance(&address).await?;
    write_arc_usd_store(
        services,
        &summary,
        &ArcUsdStore {
            spendable: atoms.to_string(),
            updated_at: now_ms(),
        },
    );
    services.bump_patch();
    Ok((address, atoms))
}

/// Return `listArcUsd` response payload (refreshes from Arc RPC when online, falls back to cached durable store).
pub async fn list_arc_usd_async(
    services: &AppServices,
    rpc_override: Option<&str>,
) -> Result<Value, String> {
    let summary = services
        .current_session_summary()
        .ok_or_else(|| "Unlock the wallet first.".to_string())?;
    let address = services.derive_account_coin_address(MarketCoin::ArcUsd)?;
    let spendable = match refresh_arc_usd_balance(services, rpc_override).await {
        Ok((_, atoms)) => atoms.to_string(),
        Err(_) => read_arc_usd_store(services, &summary).spendable,
    };
    Ok(json!({
        "chain": "arc-usd",
        "address": address,
        "balance": spendable,
        "locked": "0",
    }))
}

/// Execute a native Arc USDC ERC-20 transfer, matching `arcUsdWallet.ts::send`.
pub async fn send_arc_usd_async(
    services: &AppServices,
    to_raw: &str,
    atoms: u128,
    origin: Option<&str>,
    rpc_override: Option<&str>,
) -> Result<SendArcUsdResult, String> {
    if services.is_network_disabled() {
        return Err("Network access is disabled.".into());
    }
    if atoms == 0 {
        return Err("ARC_USD_AMOUNT: USDC amount must be greater than 0".into());
    }
    let to = to_eip55_checksum(to_raw)?;
    let summary = services
        .current_session_summary()
        .ok_or_else(|| "Unlock the wallet first.".to_string())?;
    if let Some(refusal) = services.active_account_spend_refusal() {
        return Err(refusal);
    }
    let root = services
        .active_root_secret()
        .ok_or_else(|| "Account key is not available.".to_string())?;
    let key = derive_coin_private_key(&root, MarketCoin::ArcUsd)?;
    let from = derive_native_coin_address(&root, MarketCoin::ArcUsd, summary.chain.eq_ignore_ascii_case("test"))?;
    if to.eq_ignore_ascii_case(&from) {
        return Err("COIN_OWN_ADDRESS: That is this wallet's own USDC address; sending to it only spends the network fee.".into());
    }
    let net = arc_network_for_summary(&summary);
    let client = match rpc_override {
        Some(url) => ArcRpcClient::with_url(net, url)?,
        None => ArcRpcClient::new(net)?,
    };
    let chain_id = client.eth_chain_id().await?;
    if chain_id != net.chain_id() {
        return Err(format!(
            "ARC_USD_CHAIN: RPC chainId {chain_id} is not {} ({})",
            net.as_str(),
            net.chain_id()
        ));
    }
    let data_hex = encode_transfer(&to, atoms)?;
    let data = transfer_data_bytes(&to, atoms)?;
    let (nonce, gas_price, estimated) = tokio::try_join!(
        client.eth_get_transaction_count(&from),
        client.eth_gas_price(),
        client.eth_estimate_gas(&from, ARC_USDC_ERC20, &data_hex),
    )?;
    let gas_limit = estimated.saturating_add(estimated / 5);
    let fee_wei = gas_limit.saturating_mul(gas_price);
    let fee_atoms = wei_to_atoms_ceil(fee_wei);
    let ready = read_arc_usd_store(services, &summary)
        .spendable
        .parse::<u128>()
        .unwrap_or(0);
    if ready < atoms.saturating_add(fee_atoms) {
        return Err(format!(
            "INSUFFICIENT_FUNDS: This wallet can spend {} USDC, less than {} USDC (including gas).",
            format_usdc_atoms(ready),
            format_usdc_atoms(atoms.saturating_add(fee_atoms))
        ));
    }
    let raw_tx = sign_legacy_arc_tx(
        &LegacyArcTx {
            nonce,
            gas_price,
            gas_limit,
            to: ARC_USDC_ERC20.to_string(),
            value: 0,
            data,
            chain_id,
        },
        &key,
    )?;
    let txid = client.eth_send_raw_transaction(&raw_tx).await?;
    let next_balance = ready.saturating_sub(atoms.saturating_add(fee_atoms));
    write_arc_usd_store(
        services,
        &summary,
        &ArcUsdStore {
            spendable: next_balance.to_string(),
            updated_at: now_ms(),
        },
    );
    services.record_wallet_event(
        &summary,
        origin,
        "arc-usd-send",
        &format!("Sent {} USDC to {to} · tx {txid}", format_usdc_atoms(atoms)),
        None,
    );
    services.bump_patch();
    Ok(SendArcUsdResult {
        chain: "arc-usd".into(),
        txid,
        amount: atoms.to_string(),
        fee: fee_atoms.to_string(),
        status: "sent".into(),
    })
}

// ---------------------------------------------------------------------------
// Labs: Wrap Arc USDC onto BSV claim units (`fractionalize.ts` + `wrap.ts`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WrapDepositRef {
    pub tx_hash: String,
    pub log_index: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WrapClaim {
    pub id: String,
    pub network: String,
    pub atoms: String,
    pub deposit: WrapDepositRef,
    pub mint_txid: String,
    pub asset_id: String,
    pub wrapped_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof: Option<crate::wrap_backing::ArcReceiptProof>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backing_script: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WrapRedeem {
    pub atoms: String,
    pub to: String,
    pub tx_hash: String,
    pub burn_txid: String,
    pub at: i64,
    pub asset_id: String,
    pub network: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WrapStore {
    pub asset_id: Option<String>,
    #[serde(default)]
    pub claims: BTreeMap<String, WrapClaim>,
    #[serde(default)]
    pub redeems: Vec<WrapRedeem>,
    /// Permanent replay-protection registry mapping wrapped deposit claim_id -> mint_txid.
    /// Never cleared on redeem so a historical Arc deposit cannot be re-wrapped after redemption.
    #[serde(default)]
    pub seen_deposits: BTreeMap<String, String>,
    /// True once claims are FIFO-drained on redeem (keeps legacy pre-FIFO stores backward-compatible).
    #[serde(default)]
    pub fifo_drained: bool,
    #[serde(default = "default_zero_str")]
    pub spendable: String,
}

fn default_zero_str() -> String {
    "0".into()
}

fn wrap_store_key(summary: &SessionSummary) -> String {
    format!(
        "{ARC_WRAP_STORE_BASE}:wallet:{}:{}:{}",
        summary.chain,
        summary.account_index,
        summary.identity_key.trim().to_ascii_lowercase()
    )
}

fn read_wrap_store(services: &AppServices, summary: &SessionSummary) -> WrapStore {
    services
        .durable
        .get(&wrap_store_key(summary))
        .and_then(|raw| serde_json::from_str::<WrapStore>(&raw).ok())
        .unwrap_or_default()
}

fn write_wrap_store(services: &AppServices, summary: &SessionSummary, store: &WrapStore) {
    if let Ok(raw) = serde_json::to_string(store) {
        let _ = services.durable.set(&wrap_store_key(summary), &raw, false);
    }
}

fn require_arc_lab(services: &AppServices) -> Result<(), String> {
    if !services.lab_enabled(LabFeature::ArcUsdc) {
        return Err("ARC_USDC_LAB: turn on Settings → Labs → Wrap USDC (Arc) on this device first".into());
    }
    Ok(())
}

/// HC-S22-08: Bind Arc wrap/redeem network strictly to the active session network.
pub fn assert_arc_session_network(
    summary: &SessionSummary,
    chain_id: u64,
    token_address: Option<&str>,
) -> Result<ArcNetwork, String> {
    let requested = assert_arc_usdc_only(chain_id, token_address)?;
    let expected = arc_network_for_summary(summary);
    if requested != expected {
        return Err(format!(
            "ARC_USDC_NETWORK_MISMATCH: requested {} (chainId {}) does not match active session network {} (chainId {})",
            requested.as_str(),
            requested.chain_id(),
            expected.as_str(),
            expected.chain_id()
        ));
    }
    Ok(expected)
}

fn wrap_spendable_for_network(store: &WrapStore, net: ArcNetwork) -> u128 {
    let claimed: u128 = store
        .claims
        .values()
        .filter(|c| c.network.eq_ignore_ascii_case(net.as_str()))
        .filter_map(|c| c.atoms.parse::<u128>().ok())
        .sum();
    let network_net = if store.fifo_drained || store.redeems.is_empty() {
        claimed
    } else {
        let redeemed: u128 = store
            .redeems
            .iter()
            .filter(|r| r.network.eq_ignore_ascii_case(net.as_str()))
            .filter_map(|r| r.atoms.parse::<u128>().ok())
            .sum();
        claimed.saturating_sub(redeemed)
    };
    store
        .spendable
        .parse::<u128>()
        .unwrap_or(0)
        .min(network_net)
}

fn validate_tx_hash(raw: &str) -> Result<String, String> {
    let s = raw.trim().to_ascii_lowercase();
    if s.len() != 66 || !s.starts_with("0x") || !s[2..].bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("ARC_USDC_TX: deposit txHash must be 0x + 64 hex chars".into());
    }
    Ok(s)
}

pub fn plan_arc_usdc_fractionalize(
    services: &AppServices,
    chain_id: u64,
    tx_hash: &str,
    log_index: u64,
    atoms_str: &str,
    token_address: Option<&str>,
) -> Result<Value, String> {
    require_arc_lab(services)?;
    let summary = services
        .current_session_summary()
        .ok_or_else(|| "Unlock the wallet first.".to_string())?;
    let net = assert_arc_session_network(&summary, chain_id, token_address)?;
    let tx_hash = validate_tx_hash(tx_hash)?;
    let atoms = parse_positive_atoms(atoms_str)?.to_string();
    Ok(json!({
        "network": net.as_str(),
        "tokenAddress": ARC_USDC_ERC20,
        "decimals": ARC_USDC_DECIMALS,
        "deposit": {
            "txHash": tx_hash,
            "logIndex": log_index,
            "atoms": atoms,
        },
        "bsvSymbol": "USDC",
        "status": "planned",
    }))
}

pub fn plan_arc_usdc_redeem(
    services: &AppServices,
    chain_id: u64,
    atoms_str: &str,
    to: &str,
) -> Result<Value, String> {
    require_arc_lab(services)?;
    let summary = services
        .current_session_summary()
        .ok_or_else(|| "Unlock the wallet first.".to_string())?;
    let net = assert_arc_session_network(&summary, chain_id, Some(ARC_USDC_ERC20))?;
    let atoms = parse_positive_atoms(atoms_str)?.to_string();
    let to_norm = to_eip55_checksum(to)?.to_ascii_lowercase();
    Ok(json!({
        "network": net.as_str(),
        "atoms": atoms,
        "to": to_norm,
        "status": "planned",
    }))
}

pub fn list_arc_usdc_wrap_claims(services: &AppServices) -> Result<Value, String> {
    require_arc_lab(services)?;
    let summary = services
        .current_session_summary()
        .ok_or_else(|| "Unlock the wallet first.".to_string())?;
    let net = arc_network_for_summary(&summary);
    let store = read_wrap_store(services, &summary);
    let spendable = wrap_spendable_for_network(&store, net).to_string();
    let claims: Vec<WrapClaim> = store
        .claims
        .into_values()
        .filter(|c| c.network.eq_ignore_ascii_case(net.as_str()))
        .collect();
    Ok(json!({
        "claims": claims,
        "spendable": spendable,
    }))
}

pub fn get_arc_usdc_wrap_spendable(services: &AppServices) -> Result<Value, String> {
    require_arc_lab(services)?;
    let summary = services
        .current_session_summary()
        .ok_or_else(|| "Unlock the wallet first.".to_string())?;
    let net = arc_network_for_summary(&summary);
    let store = read_wrap_store(services, &summary);
    Ok(json!({ "spendable": wrap_spendable_for_network(&store, net).to_string() }))
}

/// ERC-20 `Transfer(address,address,uint256)` topic0 = keccak256("Transfer(address,address,uint256)").
pub const ERC20_TRANSFER_TOPIC: &str = "0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef";

pub async fn execute_arc_usdc_fractionalize(
    services: &AppServices,
    chain_id: u64,
    tx_hash: &str,
    log_index: u64,
    atoms_str: &str,
    token_address: Option<&str>,
    rpc_override: Option<&str>,
) -> Result<Value, String> {
    let plan = plan_arc_usdc_fractionalize(services, chain_id, tx_hash, log_index, atoms_str, token_address)?;
    let summary = services
        .current_session_summary()
        .ok_or_else(|| "Unlock the wallet first.".to_string())?;
    let reserve_addr = services.derive_account_coin_address(MarketCoin::ArcUsd)?;
    let net = assert_arc_session_network(&summary, chain_id, token_address)?;
    let tx_hash_norm = validate_tx_hash(tx_hash)?;
    let atoms = parse_positive_atoms(atoms_str)?;
    let claim_id = format!("{}:{tx_hash_norm}:{log_index}", net.as_str());
    let mut store = read_wrap_store(services, &summary);
    if store.claims.contains_key(&claim_id) || store.seen_deposits.contains_key(&claim_id) {
        return Err(format!("ARC_WRAP_ALREADY_WRAPPED: deposit {claim_id} is already wrapped"));
    }
    // Verify Arc RPC chainId and receipt on-chain via JSON-RPC.
    let client = match rpc_override {
        Some(url) => ArcRpcClient::with_url(net, url)?,
        None => ArcRpcClient::new(net)?,
    };
    let rpc_chain_id = client.eth_chain_id().await?;
    if rpc_chain_id != net.chain_id() {
        return Err(format!(
            "ARC_USDC_NETWORK_MISMATCH: RPC chainId {rpc_chain_id} does not match active session network {} ({})",
            net.as_str(),
            net.chain_id()
        ));
    }
    let receipt = client.eth_get_transaction_receipt(&tx_hash_norm).await?;
    if receipt.is_null() || !receipt.is_object() {
        return Err("ARC_WRAP_DEPOSIT_MISMATCH: Arc deposit receipt not found".into());
    }
    // Fail closed if `status` is absent, null, or not 0x1.
    let status_hex = receipt
        .get("status")
        .and_then(Value::as_str)
        .ok_or_else(|| "ARC_WRAP_DEPOSIT_MISMATCH: Arc deposit receipt missing status".to_string())?;
    if decode_uint256_u128(status_hex)? != 1 {
        return Err("ARC_WRAP_DEPOSIT_MISMATCH: Arc deposit transaction did not succeed".into());
    }
    let block_number = match receipt.get("blockNumber").and_then(Value::as_str) {
        Some(bn_hex) => {
            let bn = decode_uint256_u128(bn_hex)? as u64;
            if bn == 0 {
                return Err("ARC_WRAP_DEPOSIT_MISMATCH: Arc deposit receipt has zero blockNumber".into());
            }
            if let Ok(tip) = client.eth_block_number().await {
                if tip < bn {
                    return Err(format!(
                        "ARC_WRAP_DEPOSIT_MISMATCH: receipt block {bn} is ahead of tip {tip}"
                    ));
                }
            }
            Some(bn)
        }
        None => None,
    };
    let block_hash = receipt
        .get("blockHash")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase());
    let logs = receipt
        .get("logs")
        .and_then(Value::as_array)
        .ok_or_else(|| "ARC_WRAP_DEPOSIT_MISMATCH: Arc receipt not found or missing logs".to_string())?;
    let matched_log = logs
        .iter()
        .find(|l| {
            let idx = l
                .get("logIndex")
                .and_then(Value::as_str)
                .and_then(|h| decode_uint256_u128(h).ok())
                .or_else(|| l.get("logIndex").and_then(Value::as_u64).map(u128::from));
            idx == Some(log_index as u128)
        })
        .ok_or_else(|| format!("ARC_WRAP_DEPOSIT_MISMATCH: logIndex {log_index} not in receipt"))?;
    let log_addr = matched_log.get("address").and_then(Value::as_str).unwrap_or_default();
    let topics_vec: Vec<String> = matched_log
        .get("topics")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(|v| v.as_str().map(ToString::to_string)).collect())
        .unwrap_or_default();
    let data_str = matched_log.get("data").and_then(Value::as_str).unwrap_or("0x0").to_string();
    let deposit_outpoint = crate::wrap_backing::arc_deposit_outpoint(&tx_hash_norm, log_index)?;
    let reserve_hex = crate::wrap_backing::arc_reserve_hex(&reserve_addr)?;
    let arc_proof = crate::wrap_backing::ArcReceiptProof {
        kind: "arc-receipt".into(),
        tx_hash: tx_hash_norm.clone(),
        log_index: deposit_outpoint.vout,
        status: "0x1".into(),
        log: crate::wrap_backing::ArcReceiptLog {
            address: log_addr.to_string(),
            topics: topics_vec,
            data: data_str.clone(),
        },
        block_number,
        block_hash,
    };
    if let crate::wrap_backing::BackingCheckResult::Failed { detail, .. } =
        crate::wrap_backing::check_arc_receipt_proof(&reserve_hex, &arc_proof, &deposit_outpoint, atoms)
    {
        return Err(format!("ARC_WRAP_DEPOSIT_MISMATCH: {detail}"));
    }
    let log_atoms = decode_uint256_u128(&data_str)?;
    if log_atoms != atoms {
        return Err(format!(
            "ARC_WRAP_DEPOSIT_MISMATCH: receipt amount {log_atoms} != requested {atoms}"
        ));
    }
    let is_first_deploy = store.asset_id.is_none();
    let asset_id = store.asset_id.clone().unwrap_or_else(|| {
        let digest = keccak256(format!("arc-usdc-wrap:{}:{}", net.as_str(), reserve_addr.to_ascii_lowercase()).as_bytes());
        encode_hex(&digest[..20])
    });
    let backing_script = crate::wrap_backing::bnt_backing_script(
        &deposit_outpoint,
        if is_first_deploy { None } else { Some(&asset_id) },
    )?;
    let mint_txid = encode_hex(&keccak256(format!("mint:{claim_id}:{atoms}:{backing_script}").as_bytes()));
    let prev = wrap_spendable_for_network(&store, net);
    let next_spendable = prev.saturating_add(atoms).to_string();
    let claim = WrapClaim {
        id: claim_id.clone(),
        network: net.as_str().into(),
        atoms: atoms.to_string(),
        deposit: WrapDepositRef {
            tx_hash: tx_hash_norm,
            log_index,
        },
        mint_txid: mint_txid.clone(),
        asset_id: asset_id.clone(),
        wrapped_at: now_ms(),
        proof: Some(arc_proof.clone()),
        backing_script: Some(backing_script.clone()),
    };
    store.asset_id = Some(asset_id.clone());
    store.spendable = next_spendable.clone();
    store.fifo_drained = true;
    store.seen_deposits.insert(claim_id.clone(), mint_txid.clone());
    store.claims.insert(claim_id, claim.clone());
    write_wrap_store(services, &summary, &store);
    Ok(json!({
        "claim": claim,
        "plan": plan,
        "assetId": asset_id,
        "mintTxid": mint_txid,
        "backingScript": backing_script,
        "proof": arc_proof,
        "spendable": next_spendable,
        "status": "wrapped",
    }))
}

pub async fn execute_arc_usdc_redeem(
    services: &AppServices,
    chain_id: u64,
    atoms_str: &str,
    to: &str,
    rpc_override: Option<&str>,
) -> Result<Value, String> {
    let _plan = plan_arc_usdc_redeem(services, chain_id, atoms_str, to)?;
    let summary = services
        .current_session_summary()
        .ok_or_else(|| "Unlock the wallet first.".to_string())?;
    if let Some(refusal) = services.active_account_spend_refusal() {
        return Err(refusal);
    }
    let net = assert_arc_session_network(&summary, chain_id, Some(ARC_USDC_ERC20))?;
    let atoms = parse_positive_atoms(atoms_str)?;
    let to_norm = to_eip55_checksum(to)?;
    let mut store = read_wrap_store(services, &summary);
    let prev = wrap_spendable_for_network(&store, net);
    if prev < atoms {
        return Err(format!("INSUFFICIENT_FUNDS: wrapped USDC spendable {prev} < {atoms}"));
    }
    let asset_id = store
        .asset_id
        .clone()
        .ok_or_else(|| "INSUFFICIENT_FUNDS: no wrapped Arc USDC asset exists".to_string())?;
    // BRC-212 redeem order: burn claim units & persist FIFO claim drainage BEFORE Arc payout
    // so a payout failure or crash never leaves redeemed claims double-spendable.
    let burn_at = now_ms();
    let burn_txid = encode_hex(&keccak256(
        format!("burn:{asset_id}:{}:{atoms}:{burn_at}", to_norm.to_ascii_lowercase()).as_bytes(),
    ));
    let mut ordered_ids: Vec<(i64, String)> = store
        .claims
        .values()
        .filter(|c| c.network.eq_ignore_ascii_case(net.as_str()))
        .map(|c| (c.wrapped_at, c.id.clone()))
        .collect();
    ordered_ids.sort();
    let mut left = atoms;
    for (_, cid) in ordered_ids {
        if left == 0 {
            break;
        }
        if let Some(claim) = store.claims.get(&cid).cloned() {
            let have = claim.atoms.parse::<u128>().unwrap_or(0);
            if have <= left {
                store.claims.remove(&cid);
                left -= have;
            } else {
                let mut updated = claim;
                updated.atoms = (have - left).to_string();
                store.claims.insert(cid, updated);
                left = 0;
            }
        }
    }
    let next_spendable = prev.saturating_sub(atoms).to_string();
    store.spendable = next_spendable.clone();
    store.fifo_drained = true;
    write_wrap_store(services, &summary, &store);

    // Pay out USDC on Arc from the wallet's native Arc reserve.
    let paid = send_arc_usd_async(services, &to_norm, atoms, None, rpc_override)
        .await
        .map_err(|e| format!("ARC_WRAP_PAYOUT_FAILED: {e}"))?;
    store.redeems.push(WrapRedeem {
        atoms: atoms.to_string(),
        to: to_norm.to_ascii_lowercase(),
        tx_hash: paid.txid.clone(),
        burn_txid: burn_txid.clone(),
        at: now_ms(),
        asset_id: asset_id.clone(),
        network: net.as_str().into(),
    });
    write_wrap_store(services, &summary, &store);
    Ok(json!({
        "network": net.as_str(),
        "atoms": atoms.to_string(),
        "to": to_norm.to_ascii_lowercase(),
        "assetId": asset_id,
        "burnTxid": burn_txid,
        "redeemTxHash": paid.txid,
        "spendable": next_spendable,
        "status": "redeemed",
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rlp_and_erc20_vectors_match_ts() {
        assert_eq!(encode_hex(&rlp_encode(&RlpItem::Bytes(rlp_uint(0)))), "80");
        assert_eq!(encode_hex(&rlp_encode(&RlpItem::Bytes(rlp_uint(15)))), "0f");
        assert_eq!(encode_hex(&rlp_encode(&RlpItem::Bytes(rlp_uint(1024)))), "820400");
        assert_eq!(
            encode_balance_of("0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed").unwrap(),
            "0x70a082310000000000000000000000005aaeb6053f3e94c9b9a09f33669435e7ef1beaed"
        );
        assert_eq!(
            encode_transfer("0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed", 1_500_000).unwrap(),
            "0xa9059cbb0000000000000000000000005aaeb6053f3e94c9b9a09f33669435e7ef1beaed000000000000000000000000000000000000000000000000000000000016e360"
        );
        assert_eq!(format_usdc_atoms(1_500_000), "1.5");
        assert_eq!(wei_to_atoms(2_500_000_000_000), 2);
        assert_eq!(wei_to_atoms_ceil(2_500_000_000_000), 3);
    }

    #[test]
    fn signs_legacy_eip155_arc_tx() {
        let key = SecretKeyBytes::from_hex(&"22".repeat(32)).unwrap();
        let data = transfer_data_bytes("0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed", 1_000_000).unwrap();
        let raw = sign_legacy_arc_tx(
            &LegacyArcTx {
                nonce: 7,
                gas_price: 1_000_000_000,
                gas_limit: 65_000,
                to: ARC_USDC_ERC20.into(),
                value: 0,
                data,
                chain_id: ARC_MAINNET_CHAIN_ID,
            },
            &key,
        )
        .unwrap();
        assert!(raw.starts_with("0xf8") || raw.starts_with("0xf9"));
        // Deterministic RFC 6979 signing
        let raw2 = sign_legacy_arc_tx(
            &LegacyArcTx {
                nonce: 7,
                gas_price: 1_000_000_000,
                gas_limit: 65_000,
                to: ARC_USDC_ERC20.into(),
                value: 0,
                data: transfer_data_bytes("0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed", 1_000_000).unwrap(),
                chain_id: ARC_MAINNET_CHAIN_ID,
            },
            &key,
        )
        .unwrap();
        assert_eq!(raw, raw2);
    }

    #[test]
    fn refuses_non_arc_chain_and_lab_off() {
        assert!(assert_arc_usdc_only(1, Some(ARC_USDC_ERC20)).is_err());
        assert!(assert_arc_usdc_only(ARC_MAINNET_CHAIN_ID, Some("0x1111111111111111111111111111111111111111")).is_err());
        assert_eq!(assert_arc_usdc_only(ARC_MAINNET_CHAIN_ID, Some(ARC_USDC_ERC20)).unwrap(), ArcNetwork::Mainnet);
    }

    #[test]
    fn binds_wrap_and_redeem_network_to_active_session_hc_s22_08() {
        let dir_main = std::env::temp_dir().join(format!(
            "hc-arc-net-main-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir_main);
        let svc_main = AppServices::open_in(dir_main.clone(), false).unwrap();
        let (sum_main, _) = svc_main
            .restore_vault_root_key_onboard("arc-main", &"11".repeat(32), "main")
            .unwrap();
        svc_main.set_lab_enabled(LabFeature::ArcUsdc, true);

        let tx_hash = format!("0x{}", "ab".repeat(32));
        let to_addr = "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed";

        // Mainnet session accepts ARC_MAINNET_CHAIN_ID and rejects ARC_TESTNET_CHAIN_ID.
        assert_eq!(
            assert_arc_session_network(&sum_main, ARC_MAINNET_CHAIN_ID, Some(ARC_USDC_ERC20)).unwrap(),
            ArcNetwork::Mainnet
        );
        let err_plan_wrap = plan_arc_usdc_fractionalize(
            &svc_main,
            ARC_TESTNET_CHAIN_ID,
            &tx_hash,
            0,
            "1000000",
            Some(ARC_USDC_ERC20),
        )
        .unwrap_err();
        assert!(err_plan_wrap.contains("ARC_USDC_NETWORK_MISMATCH"), "got: {err_plan_wrap}");

        let err_plan_redeem = plan_arc_usdc_redeem(&svc_main, ARC_TESTNET_CHAIN_ID, "1000000", to_addr).unwrap_err();
        assert!(err_plan_redeem.contains("ARC_USDC_NETWORK_MISMATCH"), "got: {err_plan_redeem}");

        let rt = svc_main.engine.runtime_handle();
        let err_exec_wrap = rt
            .block_on(execute_arc_usdc_fractionalize(
                &svc_main,
                ARC_TESTNET_CHAIN_ID,
                &tx_hash,
                0,
                "1000000",
                Some(ARC_USDC_ERC20),
                None,
            ))
            .unwrap_err();
        assert!(err_exec_wrap.contains("ARC_USDC_NETWORK_MISMATCH"), "got: {err_exec_wrap}");

        // Seed a poisoned testnet claim inside the mainnet store: list/spendable/redeem must ignore it.
        let mut poisoned = WrapStore::default();
        poisoned.asset_id = Some("aa".repeat(20));
        poisoned.spendable = "5000000".into();
        poisoned.claims.insert(
            format!("arc-testnet:{tx_hash}:0"),
            WrapClaim {
                id: format!("arc-testnet:{tx_hash}:0"),
                network: "arc-testnet".into(),
                atoms: "5000000".into(),
                deposit: WrapDepositRef {
                    tx_hash: tx_hash.clone(),
                    log_index: 0,
                },
                mint_txid: "cc".repeat(32),
                asset_id: "aa".repeat(20),
                wrapped_at: now_ms(),
                proof: None,
                backing_script: None,
            },
        );
        write_wrap_store(&svc_main, &sum_main, &poisoned);

        let listed = list_arc_usdc_wrap_claims(&svc_main).unwrap();
        assert_eq!(listed["claims"].as_array().unwrap().len(), 0);
        assert_eq!(listed["spendable"].as_str().unwrap(), "0");
        let spendable = get_arc_usdc_wrap_spendable(&svc_main).unwrap();
        assert_eq!(spendable["spendable"].as_str().unwrap(), "0");
        let err_redeem = rt
            .block_on(execute_arc_usdc_redeem(&svc_main, ARC_MAINNET_CHAIN_ID, "1000000", to_addr, None))
            .unwrap_err();
        assert!(err_redeem.contains("INSUFFICIENT_FUNDS"), "got: {err_redeem}");

        // Spoofed RPC returning Arc Testnet chainId (0x4cef52 = 5042002) on mainnet session must be rejected.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            use std::io::{Read, Write};
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf);
                let body = r#"{"jsonrpc":"2.0","id":1,"result":"0x4cef52"}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        let rpc_url = format!("http://127.0.0.1:{port}");
        let err_rpc_chain = rt
            .block_on(execute_arc_usdc_fractionalize(
                &svc_main,
                ARC_MAINNET_CHAIN_ID,
                &tx_hash,
                0,
                "1000000",
                Some(ARC_USDC_ERC20),
                Some(&rpc_url),
            ))
            .unwrap_err();
        assert!(err_rpc_chain.contains("ARC_USDC_NETWORK_MISMATCH"), "got: {err_rpc_chain}");
        let _ = server.join();

        let _ = std::fs::remove_dir_all(&dir_main);

        // Testnet session accepts ARC_TESTNET_CHAIN_ID and rejects ARC_MAINNET_CHAIN_ID.
        let dir_test = std::env::temp_dir().join(format!(
            "hc-arc-net-test-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir_test);
        let svc_test = AppServices::open_in(dir_test.clone(), false).unwrap();
        let (sum_test, _) = svc_test
            .restore_vault_root_key_onboard("arc-test", &"22".repeat(32), "test")
            .unwrap();
        svc_test.set_lab_enabled(LabFeature::ArcUsdc, true);
        assert_eq!(
            assert_arc_session_network(&sum_test, ARC_TESTNET_CHAIN_ID, Some(ARC_USDC_ERC20)).unwrap(),
            ArcNetwork::Testnet
        );
        let err_test_main = plan_arc_usdc_fractionalize(
            &svc_test,
            ARC_MAINNET_CHAIN_ID,
            &tx_hash,
            0,
            "1000000",
            Some(ARC_USDC_ERC20),
        )
        .unwrap_err();
        assert!(err_test_main.contains("ARC_USDC_NETWORK_MISMATCH"), "got: {err_test_main}");
        let _ = std::fs::remove_dir_all(&dir_test);
    }
}
