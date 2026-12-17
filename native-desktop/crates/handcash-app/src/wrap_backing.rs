// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! BRC-255 / BRC-212 backed-token & Arc USDC wrapping proof verification.
//!
//! 1:1 Rust parity with `src/wallet/bnt/backing.ts` and `src/wallet/arcUsdc/backing.ts`:
//! - Canonical `OP_FALSE OP_RETURN "bntb" <deposit_txid_le || vout_u32le> <asset_id | OP_0>`
//!   backing script builder and parser.
//! - Strict `ArcReceiptProof` verifier (EVM `Transfer(address,address,uint256)` to reserve).
//! - UTXO PoW `CoinBurialProof` verifier against a local anchored [`CoinHeaderChain`].
//! - Deposit-uniqueness registry ensuring one deposit backs at most one issuance.

use crate::arc_usd::{decode_uint256_u128, is_arc_usdc_token, ARC_USDC_ERC20, ERC20_TRANSFER_TOPIC};
use crate::coin_tx::{
    coin_confirmations, verify_coin_burial_proof, BurialRefusal, CoinBurialProof, CoinHeaderChain,
};
use crate::machines::MarketCoin;
use crate::multicoin::to_eip55_checksum;
use handcash_primitives::encoding::{decode_hex, encode_hex};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// `OP_FALSE OP_RETURN 0x04 "bntb"` hex prefix.
const BNTB_PREFIX: &str = "006a04626e7462";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackingOutpoint {
    /// Lowercase 64-hex display-order txid (UTXO) or 64-hex Arc tx hash without `0x`.
    pub txid: String,
    /// UTXO output index or ERC-20 `logIndex`.
    pub vout: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackingChain {
    Ltc,
    Btc,
    Bch,
    Doge,
    Arc,
}

impl BackingChain {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ltc => "ltc",
            Self::Btc => "btc",
            Self::Bch => "bch",
            Self::Doge => "doge",
            Self::Arc => "arc",
        }
    }

    pub const fn market_coin(self) -> MarketCoin {
        match self {
            Self::Ltc => MarketCoin::Ltc,
            Self::Btc => MarketCoin::Btc,
            Self::Bch => MarketCoin::Bch,
            Self::Doge => MarketCoin::Doge,
            Self::Arc => MarketCoin::ArcUsd,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BntBackingSpec {
    pub chain: BackingChain,
    /// UTXO: locking scriptPubKey hex. Arc: 20-byte Eth address hex without `0x`.
    pub reserve: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackingOutputRef {
    pub vout: usize,
    pub deposit: BackingOutpoint,
    /// `None` denotes the deploy this transaction itself writes (`OP_0`).
    pub asset_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArcReceiptLog {
    pub address: String,
    pub topics: Vec<String>,
    pub data: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArcReceiptProof {
    pub kind: String,
    pub tx_hash: String,
    pub log_index: u32,
    pub status: String,
    pub log: ArcReceiptLog,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_number: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_hash: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum BntBackingProof {
    ArcReceipt(ArcReceiptProof),
    UtxoBurial(CoinBurialProof),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackingCheckResult {
    Ok,
    Failed { detail: String, missing: bool },
}

/// Build a canonical BRC-255 `bntb` OP_RETURN locking script hex matching `src/wallet/bnt/backing.ts`.
pub fn bnt_backing_script(deposit: &BackingOutpoint, asset_id: Option<&str>) -> Result<String, String> {
    let tx_bytes = decode_hex(deposit.txid.trim()).map_err(|_| "BNTB: invalid deposit txid hex".to_string())?;
    if tx_bytes.len() != 32 {
        return Err("BNTB: deposit txid must be 32 bytes".into());
    }
    let mut le = tx_bytes;
    le.reverse();
    let vout_le = deposit.vout.to_le_bytes();
    let tail = match asset_id {
        Some(id) => {
            let id_bytes = decode_hex(id.trim()).map_err(|_| "BNTB: invalid assetId hex".to_string())?;
            if id_bytes.len() != 20 {
                return Err("BNTB: assetId must be 20 bytes".into());
            }
            format!("14{}", encode_hex(&id_bytes))
        }
        None => "00".to_string(),
    };
    Ok(format!("{BNTB_PREFIX}24{}{}{tail}", encode_hex(&le), encode_hex(&vout_le)))
}

/// Parse every valid `bntb` backing output from a slice of locking script bytes.
pub fn read_backing_outputs(scripts: &[&[u8]]) -> Vec<BackingOutputRef> {
    let mut out = Vec::new();
    for (vout, script) in scripts.iter().enumerate() {
        let hex = encode_hex(script);
        let Some(body) = hex.strip_prefix(BNTB_PREFIX) else {
            continue;
        };
        if !body.starts_with("24") || body.len() < 76 {
            continue;
        }
        let outpoint_hex = &body[2..74];
        let rest = &body[74..];
        let asset_id = if rest == "00" {
            None
        } else if rest.len() == 42 && rest.starts_with("14") {
            Some(rest[2..].to_string())
        } else {
            continue;
        };
        let Ok(bytes) = decode_hex(outpoint_hex) else {
            continue;
        };
        if bytes.len() != 36 {
            continue;
        }
        let mut txid_be = bytes[..32].to_vec();
        txid_be.reverse();
        let vo = u32::from_le_bytes([bytes[32], bytes[33], bytes[34], bytes[35]]);
        out.push(BackingOutputRef {
            vout,
            deposit: BackingOutpoint {
                txid: encode_hex(&txid_be),
                vout: vo,
            },
            asset_id,
        });
    }
    out
}

/// Canonical deposit-uniqueness key (`{chain}:{reserve}:{txid}:{vout}`).
pub fn backing_deposit_key(spec: &BntBackingSpec, deposit: &BackingOutpoint) -> String {
    format!(
        "{}:{}:{}:{}",
        spec.chain.as_str(),
        spec.reserve.trim().to_ascii_lowercase(),
        deposit.txid.trim().to_ascii_lowercase(),
        deposit.vout
    )
}

/// Build a [`BackingOutpoint`] from an Arc `0x...` tx hash and ERC-20 `logIndex`.
pub fn arc_deposit_outpoint(tx_hash: &str, log_index: u64) -> Result<BackingOutpoint, String> {
    let clean = tx_hash.trim().to_ascii_lowercase();
    if clean.len() != 66 || !clean.starts_with("0x") || !clean[2..].bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("ARC_USDC_TX: deposit txHash must be 0x + 64 hex".into());
    }
    let vout = u32::try_from(log_index).map_err(|_| "ARC_USDC_LOG: logIndex must fit a u32".to_string())?;
    Ok(BackingOutpoint {
        txid: clean[2..].to_string(),
        vout,
    })
}

/// Normalize an Arc reserve 0x address to 40 lowercase hex chars without `0x`.
pub fn arc_reserve_hex(address: &str) -> Result<String, String> {
    let norm = to_eip55_checksum(address)?;
    Ok(norm[2..].to_ascii_lowercase())
}

/// Verify an [`ArcReceiptProof`] against `reserve_hex`, `deposit`, and `minted_atoms`.
pub fn check_arc_receipt_proof(
    reserve_hex: &str,
    proof: &ArcReceiptProof,
    deposit: &BackingOutpoint,
    minted_atoms: u128,
) -> BackingCheckResult {
    if proof.kind != "arc-receipt" {
        return BackingCheckResult::Failed {
            detail: "ARC_USDC_PROOF: expected kind arc-receipt".into(),
            missing: false,
        };
    }
    if !proof.status.eq_ignore_ascii_case("0x1") {
        return BackingCheckResult::Failed {
            detail: "ARC_USDC_TX: receipt status is not 0x1".into(),
            missing: false,
        };
    }
    let got_tx = proof.tx_hash.trim().strip_prefix("0x").unwrap_or(proof.tx_hash.trim()).to_ascii_lowercase();
    if got_tx != deposit.txid.trim().to_ascii_lowercase() {
        return BackingCheckResult::Failed {
            detail: format!("ARC_USDC_TX: proof tx {got_tx} != deposit {}", deposit.txid),
            missing: false,
        };
    }
    if proof.log_index != deposit.vout {
        return BackingCheckResult::Failed {
            detail: format!("ARC_USDC_LOG: proof logIndex {} != deposit vout {}", proof.log_index, deposit.vout),
            missing: false,
        };
    }
    let topic0 = proof.log.topics.first().map(String::as_str).unwrap_or_default();
    if !topic0.eq_ignore_ascii_case(ERC20_TRANSFER_TOPIC) {
        return BackingCheckResult::Failed {
            detail: "ARC_USDC_LOG: expected Transfer topic0".into(),
            missing: false,
        };
    }
    if !is_arc_usdc_token(&proof.log.address) {
        return BackingCheckResult::Failed {
            detail: format!("ARC_USDC_TOKEN: log address {} is not {ARC_USDC_ERC20}", proof.log.address),
            missing: false,
        };
    }
    let to_topic = proof.log.topics.get(2).map(String::as_str).unwrap_or_default();
    if to_topic.len() < 66 {
        return BackingCheckResult::Failed {
            detail: "ARC_USDC_LOG: Transfer missing `to` topic".into(),
            missing: false,
        };
    }
    let to_hex = to_topic[26..].to_ascii_lowercase();
    let want_reserve = reserve_hex.trim().strip_prefix("0x").unwrap_or(reserve_hex.trim()).to_ascii_lowercase();
    if to_hex != want_reserve {
        return BackingCheckResult::Failed {
            detail: format!("ARC_USDC_TO: Transfer to {to_hex} != reserve {want_reserve}"),
            missing: false,
        };
    }
    let atoms = match decode_uint256_u128(&proof.log.data) {
        Ok(v) => v,
        Err(e) => {
            return BackingCheckResult::Failed {
                detail: format!("ARC_USDC_ATOMS: {e}"),
                missing: false,
            };
        }
    };
    if atoms < minted_atoms {
        return BackingCheckResult::Failed {
            detail: format!("ARC_USDC_ATOMS: Transfer {atoms} < minted {minted_atoms}"),
            missing: false,
        };
    }
    BackingCheckResult::Ok
}

/// Verify any [`BntBackingProof`] (Arc EVM receipt OR UTXO PoW SPV burial proof against an anchored header chain).
pub fn check_backing_proof(
    spec: &BntBackingSpec,
    proof: &BntBackingProof,
    deposit: &BackingOutpoint,
    minted: u128,
    utxo_anchor: Option<&CoinHeaderChain>,
) -> BackingCheckResult {
    match (spec.chain, proof) {
        (BackingChain::Arc, BntBackingProof::ArcReceipt(arc_proof)) => {
            if spec.reserve.trim().len() != 40 {
                return BackingCheckResult::Failed {
                    detail: "ARC_USDC_RESERVE: Arc reserve must be 20-byte hex (40 chars)".into(),
                    missing: false,
                };
            }
            check_arc_receipt_proof(&spec.reserve, arc_proof, deposit, minted)
        }
        (BackingChain::Arc, BntBackingProof::UtxoBurial(_)) => BackingCheckResult::Failed {
            detail: "ARC_USDC_PROOF: Arc backing requires an arc-receipt proof".into(),
            missing: false,
        },
        (utxo_chain, BntBackingProof::UtxoBurial(burial)) => {
            let Some(anchor) = utxo_anchor else {
                return BackingCheckResult::Failed {
                    detail: format!("missing anchored header chain for {}", utxo_chain.as_str()),
                    missing: true,
                };
            };
            let Ok(reserve_script) = decode_hex(spec.reserve.trim()) else {
                return BackingCheckResult::Failed {
                    detail: "invalid reserve script hex".into(),
                    missing: false,
                };
            };
            let Ok(min_u64) = u64::try_from(minted) else {
                return BackingCheckResult::Failed {
                    detail: "minted amount exceeds u64".into(),
                    missing: false,
                };
            };
            let coin = utxo_chain.market_coin();
            match verify_coin_burial_proof(
                coin,
                burial,
                &deposit.txid,
                deposit.vout,
                &reserve_script,
                min_u64,
                anchor,
                coin_confirmations(coin),
            ) {
                Ok(_) => BackingCheckResult::Ok,
                Err(BurialRefusal::Shallow { confirmations, required }) => BackingCheckResult::Failed {
                    detail: format!("shallow: {confirmations} of {required} confirmations"),
                    missing: true,
                },
                Err(BurialRefusal::Unanchored(d)) => BackingCheckResult::Failed {
                    detail: format!("unanchored: {d}"),
                    missing: true,
                },
                Err(other) => BackingCheckResult::Failed {
                    detail: other.to_string(),
                    missing: false,
                },
            }
        }
        (utxo_chain, BntBackingProof::ArcReceipt(_)) => BackingCheckResult::Failed {
            detail: format!("{} backing requires a UTXO burial proof, not an Arc receipt", utxo_chain.as_str()),
            missing: false,
        },
    }
}

/// Tracks which deposit outpoint has already backed an issuance, enforcing BRC-212 §1 uniqueness.
#[derive(Clone, Debug, Default)]
pub struct BackingDepositRegistry {
    issuance_by_deposit: BTreeMap<String, String>,
}

impl BackingDepositRegistry {
    pub fn claim_deposit(
        &mut self,
        spec: &BntBackingSpec,
        deposit: &BackingOutpoint,
        issuance_txid: &str,
    ) -> Result<(), String> {
        let key = backing_deposit_key(spec, deposit);
        if let Some(existing) = self.issuance_by_deposit.get(&key) {
            if !existing.eq_ignore_ascii_case(issuance_txid) {
                return Err(format!("deposit {key} already backs {existing}"));
            }
        }
        self.issuance_by_deposit.insert(key, issuance_txid.to_ascii_lowercase());
        Ok(())
    }

    pub fn issuance_of(&self, spec: &BntBackingSpec, deposit: &BackingOutpoint) -> Option<&str> {
        let key = backing_deposit_key(spec, deposit);
        self.issuance_by_deposit.get(&key).map(String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bnt_backing_script_roundtrips_with_and_without_asset_id() {
        let dep = BackingOutpoint {
            txid: "ab".repeat(32),
            vout: 7,
        };
        let deploy_hex = bnt_backing_script(&dep, None).unwrap();
        let mint_hex = bnt_backing_script(&dep, Some(&"cd".repeat(20))).unwrap();
        let d_bytes = decode_hex(&deploy_hex).unwrap();
        let m_bytes = decode_hex(&mint_hex).unwrap();
        let parsed = read_backing_outputs(&[&d_bytes, &m_bytes]);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].vout, 0);
        assert_eq!(parsed[0].deposit, dep);
        assert_eq!(parsed[0].asset_id, None);
        assert_eq!(parsed[1].vout, 1);
        assert_eq!(parsed[1].deposit, dep);
        assert_eq!(parsed[1].asset_id.as_deref(), Some("cd".repeat(20).as_str()));
    }
}
