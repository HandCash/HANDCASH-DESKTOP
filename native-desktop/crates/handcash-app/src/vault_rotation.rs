// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Durable journal, retired read-only vault index, and approval-gated account
//! transfer queue for vault root key rotation (`docs/specs/vault-rotation.md`).
//!
//! Storage keys match `src/storage/registry.ts` and `src/wallet/vault.ts` 1:1:
//! - `handcash.vault.migrationJournal.v1`
//! - `handcash.vault.pendingTransfers.v1`
//! - `handcash.brc100.vault.retired.v1:<oldIk>`
//! - `handcash.brc100.vault.retired.index.v1`

use handcash_machines::vault_migration::{
    transition_inbound_transfer, InboundTransferEvent, InboundTransferStatus,
    OutboundTransferStatus, VaultRotationState,
};
use serde::{Deserialize, Serialize};

use crate::state::AppServices;

pub const VAULT_MIGRATION_TARGET_KEY: &str = "handcash.brc100.vault.migration-target.v1";
pub const VAULT_RETIRED_PREFIX: &str = "handcash.brc100.vault.retired.v1:";
pub const VAULT_RETIRED_INDEX_KEY: &str = "handcash.brc100.vault.retired.index.v1";
pub const VAULT_MIGRATION_JOURNAL_KEY: &str = "handcash.vault.migrationJournal.v1";
pub const PENDING_ACCOUNT_TRANSFERS_KEY: &str = "handcash.vault.pendingTransfers.v1";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SweepItemKind {
    Bsv,
    Token,
    Item,
    DevRecovery,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SweepItemStatus {
    Pending,
    Signed,
    Broadcast,
    Confirmed,
    Failed,
    Uneconomical,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultSweepJournalEntry {
    pub id: String,
    pub account_index: u32,
    pub kind: SweepItemKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub txid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub satoshis: Option<u64>,
    pub status: SweepItemStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub updated_at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultMigrationJournalRecord {
    pub version: u32,
    pub state: VaultRotationState,
    #[serde(default)]
    pub items: Vec<VaultSweepJournalEntry>,
    #[serde(default)]
    pub uneconomical_outpoints: Vec<String>,
    pub updated_at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RetiredVaultSummary {
    pub identity_key: String,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub retired_at: Option<u64>,
    #[serde(default)]
    pub replaced_by_identity_key: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "direction", rename_all = "camelCase")]
pub enum PendingAccountTransfer {
    Inbound(PendingIncomingTransfer),
    Outbound(PendingOutgoingTransfer),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingIncomingTransfer {
    pub transfer_id: String,
    pub account_index: u32,
    pub account_name: String,
    pub account_identity_key: String,
    pub from_identity_key: String,
    pub to_identity_key: String,
    pub status: InboundTransferStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_summary: Option<String>,
    pub created_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingOutgoingTransfer {
    pub transfer_id: String,
    pub account_index: u32,
    pub account_name: String,
    pub account_identity_key: String,
    pub from_identity_key: String,
    pub to_identity_key: String,
    pub status: OutboundTransferStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_summary: Option<String>,
    pub created_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_reason: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferStore {
    pub version: u32,
    #[serde(default)]
    pub transfers: Vec<PendingAccountTransfer>,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn read_vault_migration_journal(services: &AppServices) -> Option<VaultMigrationJournalRecord> {
    let raw = services.durable.get(VAULT_MIGRATION_JOURNAL_KEY)?;
    let parsed: VaultMigrationJournalRecord = serde_json::from_str(&raw).ok()?;
    if parsed.version != 1 {
        return None;
    }
    Some(parsed)
}

pub fn write_vault_migration_journal(
    services: &AppServices,
    record: &VaultMigrationJournalRecord,
) -> Result<(), String> {
    let mut next = record.clone();
    next.version = 1;
    next.updated_at = now_ms();
    let json = serde_json::to_string(&next).map_err(|e| format!("serialize journal: {e}"))?;
    if !services
        .durable
        .set(VAULT_MIGRATION_JOURNAL_KEY, &json, false)
    {
        return Err("Failed to persist vault migration journal.".to_string());
    }
    services.bump_patch();
    Ok(())
}

pub fn has_active_vault_migration(services: &AppServices) -> bool {
    read_vault_migration_journal(services).is_some_and(|j| {
        j.state.phase != handcash_machines::vault_migration::VaultRotationPhase::Idle
            && !j.state.is_terminal()
    })
}

pub fn list_retired_vault_keys(services: &AppServices) -> Vec<String> {
    let Some(raw) = services.durable.get(VAULT_RETIRED_INDEX_KEY) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<String>>(&raw).unwrap_or_default()
}

pub fn is_vault_retired(services: &AppServices, identity_key: &str) -> bool {
    let ik = identity_key.trim().to_ascii_lowercase();
    if ik.is_empty() {
        return false;
    }
    if list_retired_vault_keys(services)
        .iter()
        .any(|k| k.trim().eq_ignore_ascii_case(&ik))
    {
        return true;
    }
    services
        .durable
        .get(&format!("{VAULT_RETIRED_PREFIX}{ik}"))
        .is_some()
}

pub fn vault_retired_spend_refusal(services: &AppServices, identity_key: &str) -> Option<String> {
    if is_vault_retired(services, identity_key) {
        Some("This vault has been retired (read-only) after key rotation and cannot spend or sign.".to_string())
    } else {
        None
    }
}

fn read_transfer_store(services: &AppServices) -> Result<TransferStore, String> {
    let Some(raw) = services.durable.get(PENDING_ACCOUNT_TRANSFERS_KEY) else {
        return Ok(TransferStore {
            version: 1,
            transfers: Vec::new(),
        });
    };
    match serde_json::from_str::<TransferStore>(&raw) {
        Ok(v) if v.version == 1 => Ok(v),
        Ok(v) => Err(format!(
            "Unsupported pending account transfer store version ({}). Refusing to overwrite.",
            v.version
        )),
        Err(e) => Err(format!(
            "Corrupt pending account transfer store ({e}). Refusing to overwrite."
        )),
    }
}

fn write_transfer_store(services: &AppServices, store: &TransferStore) -> Result<(), String> {
    let next = TransferStore {
        version: 1,
        transfers: store.transfers.clone(),
    };
    let json = serde_json::to_string(&next).map_err(|e| format!("serialize transfers: {e}"))?;
    if !services
        .durable
        .set(PENDING_ACCOUNT_TRANSFERS_KEY, &json, false)
    {
        return Err("Failed to persist pending account transfers.".to_string());
    }
    services.bump_patch();
    Ok(())
}

pub fn try_list_all_account_transfers(
    services: &AppServices,
) -> Result<Vec<PendingAccountTransfer>, String> {
    Ok(read_transfer_store(services)?.transfers)
}

pub fn list_all_account_transfers(services: &AppServices) -> Vec<PendingAccountTransfer> {
    try_list_all_account_transfers(services).unwrap_or_default()
}

pub fn try_list_pending_incoming_transfers(
    services: &AppServices,
    now: u64,
) -> Result<Vec<PendingIncomingTransfer>, String> {
    Ok(read_transfer_store(services)?
        .transfers
        .into_iter()
        .filter_map(|t| match t {
            PendingAccountTransfer::Inbound(inb)
                if inb.status == InboundTransferStatus::PendingApproval
                    && inb.expires_at.is_none_or(|exp| exp > now) =>
            {
                Some(inb)
            }
            _ => None,
        })
        .collect())
}

pub fn list_pending_incoming_transfers(services: &AppServices, now: u64) -> Vec<PendingIncomingTransfer> {
    try_list_pending_incoming_transfers(services, now).unwrap_or_default()
}

/// Record an incoming transfer offer from another identity.
/// ALWAYS stores as `PendingApproval` — NEVER auto-imports or activates an account.
pub fn record_incoming_transfer_offer(
    services: &AppServices,
    offer: PendingIncomingTransfer,
) -> Result<PendingIncomingTransfer, String> {
    let mut store = read_transfer_store(services)?;
    if let Some(existing) = store.transfers.iter().find(|t| match t {
        PendingAccountTransfer::Inbound(i) => i.transfer_id == offer.transfer_id,
        PendingAccountTransfer::Outbound(o) => o.transfer_id == offer.transfer_id,
    }) {
        return match existing {
            PendingAccountTransfer::Inbound(i) if i.status == InboundTransferStatus::PendingApproval => {
                Ok(i.clone())
            }
            PendingAccountTransfer::Inbound(i) => Err(format!(
                "Transfer {} has already been decided ({}).",
                i.transfer_id,
                i.status.as_str()
            )),
            PendingAccountTransfer::Outbound(o) => Err(format!(
                "Transfer {} already exists as an outbound transfer.",
                o.transfer_id
            )),
        };
    }
    let normalized = PendingIncomingTransfer {
        transfer_id: offer.transfer_id.trim().to_string(),
        account_index: offer.account_index,
        account_name: if offer.account_name.trim().is_empty() {
            format!("Wallet {}", offer.account_index)
        } else {
            offer.account_name.trim().chars().take(80).collect()
        },
        account_identity_key: offer.account_identity_key.trim().to_ascii_lowercase(),
        from_identity_key: offer.from_identity_key.trim().to_ascii_lowercase(),
        to_identity_key: offer.to_identity_key.trim().to_ascii_lowercase(),
        status: InboundTransferStatus::PendingApproval,
        asset_summary: offer.asset_summary,
        created_at: if offer.created_at == 0 {
            now_ms()
        } else {
            offer.created_at
        },
        expires_at: offer.expires_at,
        decided_at: None,
        decision_reason: None,
    };
    store
        .transfers
        .push(PendingAccountTransfer::Inbound(normalized.clone()));
    write_transfer_store(services, &store)?;
    Ok(normalized)
}

/// Explicit user Accept / Decline decision on an incoming transfer.
/// Accepting transitions to `Approved` (eligible for import); it does NOT
/// activate the account inside this module.
pub fn decide_incoming_transfer(
    services: &AppServices,
    transfer_id: &str,
    accept: bool,
    user_confirmed: bool,
    reason: Option<String>,
) -> Result<PendingIncomingTransfer, String> {
    if !user_confirmed {
        return Err("Explicit user confirmation is required to decide an incoming transfer.".to_string());
    }
    let mut store = read_transfer_store(services)?;
    let now = now_ms();
    let idx = store
        .transfers
        .iter()
        .position(|t| match t {
            PendingAccountTransfer::Inbound(i) => i.transfer_id == transfer_id,
            _ => false,
        })
        .ok_or_else(|| format!("Incoming transfer {transfer_id} not found."))?;
    let current = match &store.transfers[idx] {
        PendingAccountTransfer::Inbound(i) => i.clone(),
        _ => unreachable!(),
    };
    if current.status == InboundTransferStatus::PendingApproval
        && current.expires_at.is_some_and(|exp| exp <= now)
    {
        let mut expired = current.clone();
        expired.status = InboundTransferStatus::Expired;
        expired.decided_at = Some(now);
        expired.decision_reason = Some("Transfer offer expired.".to_string());
        store.transfers[idx] = PendingAccountTransfer::Inbound(expired);
        write_transfer_store(services, &store)?;
        return Err("Transfer offer has expired.".to_string());
    }
    let event = if accept {
        InboundTransferEvent::Approve {
            user_confirmed: true,
        }
    } else {
        InboundTransferEvent::Decline
    };
    let next_status = transition_inbound_transfer(current.status, event)?;
    let mut updated = current;
    updated.status = next_status;
    updated.decided_at = Some(now);
    updated.decision_reason = reason;
    store.transfers[idx] = PendingAccountTransfer::Inbound(updated.clone());
    write_transfer_store(services, &store)?;
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use handcash_machines::vault_migration::{
        transition_vault_rotation, VaultRotationEvent, VaultRotationPhase,
        VaultRotationState,
    };

    #[test]
    fn journal_round_trips_and_tracks_active_migration() {
        let dir = std::env::temp_dir().join(format!(
            "hc-vault-rotation-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let services = AppServices::open_in(dir.clone(), false).expect("open services");
        assert!(!has_active_vault_migration(&services));

        let s = transition_vault_rotation(
            &VaultRotationState::initial(),
            VaultRotationEvent::StartPreflight {
                old_identity_key: "02aaa".into(),
                new_identity_key: "02bbb".into(),
            },
        )
        .unwrap();
        let record = VaultMigrationJournalRecord {
            version: 1,
            state: s,
            items: Vec::new(),
            uneconomical_outpoints: Vec::new(),
            updated_at: 0,
        };
        write_vault_migration_journal(&services, &record).unwrap();
        assert!(has_active_vault_migration(&services));
        let loaded = read_vault_migration_journal(&services).unwrap();
        assert_eq!(loaded.state.phase, VaultRotationPhase::Preflight);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn incoming_transfer_never_auto_activates_and_accept_decline_gate() {
        let dir = std::env::temp_dir().join(format!(
            "hc-vault-transfer-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let services = AppServices::open_in(dir.clone(), false).expect("open services");
        let offer = PendingIncomingTransfer {
            transfer_id: "txf-1".into(),
            account_index: 1,
            account_name: "Savings".into(),
            account_identity_key: "02111".into(),
            from_identity_key: "02aaa".into(),
            to_identity_key: "02bbb".into(),
            status: InboundTransferStatus::Active, // even if caller tries to spoof Active
            asset_summary: Some("1200 sats".into()),
            created_at: 10,
            expires_at: None,
            decided_at: None,
            decision_reason: None,
        };
        let saved = record_incoming_transfer_offer(&services, offer).unwrap();
        assert_eq!(saved.status, InboundTransferStatus::PendingApproval);
        assert_eq!(list_pending_incoming_transfers(&services, 20).len(), 1);

        // Cannot decide without explicit user confirmation.
        assert!(decide_incoming_transfer(&services, "txf-1", true, false, None).is_err());

        // Accept moves to Approved (not Active).
        let approved = decide_incoming_transfer(&services, "txf-1", true, true, None).unwrap();
        assert_eq!(approved.status, InboundTransferStatus::Approved);
        assert!(list_pending_incoming_transfers(&services, 20).is_empty());

        // Duplicate offer after decision is rejected.
        let dup = PendingIncomingTransfer {
            transfer_id: "txf-1".into(),
            account_index: 1,
            account_name: "Savings".into(),
            account_identity_key: "02111".into(),
            from_identity_key: "02aaa".into(),
            to_identity_key: "02bbb".into(),
            status: InboundTransferStatus::PendingApproval,
            asset_summary: None,
            created_at: 25,
            expires_at: None,
            decided_at: None,
            decision_reason: None,
        };
        assert!(record_incoming_transfer_offer(&services, dup).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
