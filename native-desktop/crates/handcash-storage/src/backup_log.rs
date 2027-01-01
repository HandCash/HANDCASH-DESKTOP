// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Draft BRC-279: Hash-linked encrypted backup delta log with periodic compacted
//! BRC-39 checkpoints.
//!
//! Layer boundary: strictly `historyReplica` (never triggered by `chainIngest` /
//! Dashboard Refresh). Reuses `handcash_primitives::delta_seal::DeltaSessionKey`
//! (`HCD1`, HKDF-SHA-256 + AES-256-GCM) so hot appends seal in microseconds while
//! compacted checkpoints remain canonical exit-portable BRC-39 (`WDAT`) blobs.

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use handcash_primitives::delta_seal::{DeltaSealError, DeltaSessionKey};
use handcash_primitives::encoding::{encode_hex, sha256};
use serde::{Deserialize, Serialize};
use std::fmt;

pub const BACKUP_LOG_VERSION: u32 = 1;
pub const BACKUP_LOG_HASH_DOMAIN: &[u8] = b"handcash.backup-log.v1";
pub const ENTRY_HASH_PREFIX_LEN: usize = 16;

/// Default compaction trigger: fold after 32 deltas (matches custody-journal fold cadence).
pub const DEFAULT_COMPACT_MAX_DELTAS: usize = 32;
/// Default compaction trigger: fold after 4 MiB of uncompacted delta payload bytes.
pub const DEFAULT_COMPACT_MAX_BYTES: usize = 4 * 1024 * 1024;
/// Default compaction trigger: refresh the exit-portable BRC-39 checkpoint every 24 hours.
pub const DEFAULT_COMPACT_MAX_AGE_MS: u64 = 24 * 60 * 60 * 1000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupLogError {
    InvalidAccount,
    UnsupportedVersion(u32),
    EmptyLog,
    SequenceGap { expected: u64, found: u64 },
    HashLinkMismatch { seq: u64 },
    EntryHashMismatch { seq: u64 },
    PayloadHashMismatch { seq: u64 },
    InvalidCheckpointBase { seq: u64 },
    ForkDetected { seq: u64 },
    RollbackDetected { local_seq: u64, remote_seq: u64 },
    Malformed(String),
    Seal(DeltaSealError),
}

impl fmt::Display for BackupLogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidAccount => write!(f, "backup log account mismatch or empty"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported backup log version: {v}"),
            Self::EmptyLog => write!(f, "backup log is empty"),
            Self::SequenceGap { expected, found } => {
                write!(f, "backup log sequence gap: expected {expected}, found {found}")
            }
            Self::HashLinkMismatch { seq } => write!(f, "backup log prevHash mismatch at seq {seq}"),
            Self::EntryHashMismatch { seq } => {
                write!(f, "backup log entryHash mismatch at seq {seq}")
            }
            Self::PayloadHashMismatch { seq } => {
                write!(f, "backup log payload digest mismatch at seq {seq}")
            }
            Self::InvalidCheckpointBase { seq } => {
                write!(f, "invalid backup log checkpoint anchor at seq {seq}")
            }
            Self::ForkDetected { seq } => {
                write!(f, "backup log fork/equivocation detected at seq {seq}")
            }
            Self::RollbackDetected {
                local_seq,
                remote_seq,
            } => write!(
                f,
                "backup log rollback detected: local seq {local_seq} > remote seq {remote_seq}"
            ),
            Self::Malformed(msg) => write!(f, "malformed backup log entry: {msg}"),
            Self::Seal(e) => write!(f, "backup log seal error: {e}"),
        }
    }
}

impl std::error::Error for BackupLogError {}

impl From<DeltaSealError> for BackupLogError {
    fn from(e: DeltaSealError) -> Self {
        Self::Seal(e)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupEntryKind {
    Genesis,
    Delta,
    Checkpoint,
}

impl BackupEntryKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Genesis => "genesis",
            Self::Delta => "delta",
            Self::Checkpoint => "checkpoint",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BackupPayloadFormat {
    #[serde(rename = "brc38-delta")]
    Brc38Delta,
    #[serde(rename = "fact-segment")]
    FactSegment,
    #[serde(rename = "brc39-checkpoint")]
    Brc39Checkpoint,
}

impl BackupPayloadFormat {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Brc38Delta => "brc38-delta",
            Self::FactSegment => "fact-segment",
            Self::Brc39Checkpoint => "brc39-checkpoint",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupLogEntry {
    pub v: u32,
    pub kind: BackupEntryKind,
    pub account_id: String,
    pub seq: u64,
    pub prev_hash: Option<String>,
    pub created_at_ms: u64,
    pub payload_format: BackupPayloadFormat,
    pub payload_sha256: String,
    pub checkpoint_base_seq: Option<u64>,
    pub fact_count: u64,
    pub entry_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SealedEnvelopePayload {
    entry: BackupLogEntry,
    payload_b64: String,
}

/// Write-once encrypted entry artifact stored at `backup-log/entries/<seq>-<prefix>.hcd1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedBackupEntry {
    pub seq: u64,
    pub entry_hash: String,
    pub sealed_bytes: Vec<u8>,
}

/// Mutable CAS pointer stored at `backup-log/head.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupLogHead {
    pub v: u32,
    pub account_id: String,
    pub seq: u64,
    pub entry_hash: String,
    pub checkpoint_seq: Option<u64>,
    pub checkpoint_hash: Option<String>,
    pub checkpoint_brc39_sha256: Option<String>,
    pub epoch: u64,
}

/// Device-local high-water mark used to detect silent host rollbacks or forks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupHighWater {
    pub seq: u64,
    pub entry_hash: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompactionPolicy {
    pub max_deltas: usize,
    pub max_bytes: usize,
    pub max_age_ms: u64,
}

impl Default for CompactionPolicy {
    fn default() -> Self {
        Self {
            max_deltas: DEFAULT_COMPACT_MAX_DELTAS,
            max_bytes: DEFAULT_COMPACT_MAX_BYTES,
            max_age_ms: DEFAULT_COMPACT_MAX_AGE_MS,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactionResult {
    pub checkpoint_entry: BackupLogEntry,
    pub pruned_entries: Vec<BackupLogEntry>,
}

/// Compute the deterministic BRC-279 §3 binary-preimage SHA-256 hash of a log entry.
pub fn compute_entry_hash(entry: &BackupLogEntry) -> String {
    let mut preimage = Vec::with_capacity(256);
    preimage.extend_from_slice(BACKUP_LOG_HASH_DOMAIN);
    preimage.push(0x00);
    preimage.extend_from_slice(entry.kind.as_str().as_bytes());
    preimage.push(0x00);
    preimage.extend_from_slice(entry.account_id.as_bytes());
    preimage.push(0x00);
    preimage.extend_from_slice(&entry.seq.to_be_bytes());
    preimage.push(0x00);
    if let Some(prev) = entry.prev_hash.as_deref() {
        preimage.extend_from_slice(prev.as_bytes());
    }
    preimage.push(0x00);
    preimage.extend_from_slice(&entry.created_at_ms.to_be_bytes());
    preimage.push(0x00);
    preimage.extend_from_slice(entry.payload_format.as_str().as_bytes());
    preimage.push(0x00);
    preimage.extend_from_slice(entry.payload_sha256.as_bytes());
    preimage.push(0x00);
    match entry.checkpoint_base_seq {
        None => preimage.push(0x00),
        Some(base) => {
            preimage.push(0x01);
            preimage.extend_from_slice(&base.to_be_bytes());
        }
    }
    preimage.push(0x00);
    preimage.extend_from_slice(&entry.fact_count.to_be_bytes());
    encode_hex(&sha256(&preimage))
}

/// Canonical write-once object name relative to `/v1/wallets/<accountIk>/`.
pub fn entry_object_name(entry: &BackupLogEntry) -> String {
    let prefix = &entry.entry_hash[..entry.entry_hash.len().min(ENTRY_HASH_PREFIX_LEN)];
    format!("backup-log/entries/{}-{prefix}.hcd1", entry.seq)
}

/// Canonical write-once checkpoint object name relative to `/v1/wallets/<accountIk>/`.
pub fn checkpoint_object_name(entry: &BackupLogEntry) -> String {
    let prefix = &entry.entry_hash[..entry.entry_hash.len().min(ENTRY_HASH_PREFIX_LEN)];
    format!("backup-log/checkpoints/{}-{prefix}.brc39", entry.seq)
}

/// Seal a log entry and its payload bytes with `HCD1` bound to `{accountId}:{entryHash}`.
pub fn seal_entry(
    key: &DeltaSessionKey,
    entry: &BackupLogEntry,
    payload: &[u8],
) -> Result<SealedBackupEntry, BackupLogError> {
    verify_entry_integrity(entry, &entry.account_id)?;
    if !matches!(entry.kind, BackupEntryKind::Checkpoint) {
        let digest = encode_hex(&sha256(payload));
        if digest != entry.payload_sha256 {
            return Err(BackupLogError::PayloadHashMismatch { seq: entry.seq });
        }
    }
    let env = SealedEnvelopePayload {
        entry: entry.clone(),
        payload_b64: if matches!(entry.kind, BackupEntryKind::Checkpoint) {
            String::new()
        } else {
            BASE64_STANDARD.encode(payload)
        },
    };
    let plaintext =
        serde_json::to_vec(&env).map_err(|e| BackupLogError::Malformed(e.to_string()))?;
    let sealed_bytes = key.seal(&entry.entry_hash, &plaintext)?;
    Ok(SealedBackupEntry {
        seq: entry.seq,
        entry_hash: entry.entry_hash.clone(),
        sealed_bytes,
    })
}

/// Open and verify a sealed `HCD1` entry against `expected_account_id` and `expected_entry_hash`.
/// AEAD authentication completes before any JSON field is trusted.
pub fn open_sealed_entry(
    key: &DeltaSessionKey,
    expected_account_id: &str,
    expected_entry_hash: &str,
    sealed_bytes: &[u8],
) -> Result<(BackupLogEntry, Vec<u8>), BackupLogError> {
    let plaintext = key.open(expected_entry_hash, sealed_bytes)?;
    let env: SealedEnvelopePayload =
        serde_json::from_slice(&plaintext).map_err(|e| BackupLogError::Malformed(e.to_string()))?;
    verify_entry_integrity(&env.entry, expected_account_id)?;
    if env.entry.entry_hash != expected_entry_hash {
        return Err(BackupLogError::EntryHashMismatch { seq: env.entry.seq });
    }
    let payload = if env.payload_b64.is_empty() {
        Vec::new()
    } else {
        BASE64_STANDARD
            .decode(&env.payload_b64)
            .map_err(|e| BackupLogError::Malformed(e.to_string()))?
    };
    if !matches!(env.entry.kind, BackupEntryKind::Checkpoint) {
        let digest = encode_hex(&sha256(&payload));
        if digest != env.entry.payload_sha256 {
            return Err(BackupLogError::PayloadHashMismatch { seq: env.entry.seq });
        }
    }
    Ok((env.entry, payload))
}

fn verify_entry_integrity(
    entry: &BackupLogEntry,
    expected_account_id: &str,
) -> Result<(), BackupLogError> {
    if expected_account_id.is_empty() || entry.account_id != expected_account_id {
        return Err(BackupLogError::InvalidAccount);
    }
    if entry.v != BACKUP_LOG_VERSION {
        return Err(BackupLogError::UnsupportedVersion(entry.v));
    }
    if matches!(entry.kind, BackupEntryKind::Checkpoint)
        && entry.checkpoint_base_seq != Some(entry.seq)
    {
        return Err(BackupLogError::InvalidCheckpointBase { seq: entry.seq });
    }
    let expected_hash = compute_entry_hash(entry);
    if expected_hash != entry.entry_hash {
        return Err(BackupLogError::EntryHashMismatch { seq: entry.seq });
    }
    Ok(())
}

/// Verify a contiguous slice of entries belonging to `expected_account_id`.
/// The first entry must be either `seq == 0` with `prev_hash == None` or a `Checkpoint` anchor.
pub fn verify_chain(
    expected_account_id: &str,
    entries: &[BackupLogEntry],
) -> Result<(), BackupLogError> {
    let Some(first) = entries.first() else {
        return Ok(());
    };
    verify_entry_integrity(first, expected_account_id)?;
    let valid_anchor = (first.seq == 0 && first.prev_hash.is_none())
        || matches!(first.kind, BackupEntryKind::Checkpoint);
    if !valid_anchor {
        return Err(BackupLogError::InvalidCheckpointBase { seq: first.seq });
    }
    for pair in entries.windows(2) {
        let prev = &pair[0];
        let next = &pair[1];
        verify_entry_integrity(next, expected_account_id)?;
        if next.seq != prev.seq.saturating_add(1) {
            return Err(BackupLogError::SequenceGap {
                expected: prev.seq.saturating_add(1),
                found: next.seq,
            });
        }
        if next.prev_hash.as_deref() != Some(prev.entry_hash.as_str()) {
            return Err(BackupLogError::HashLinkMismatch { seq: next.seq });
        }
    }
    Ok(())
}

/// Validate a remote `head.json` transition against an install's local high-water mark.
pub fn validate_head_transition(
    expected_account_id: &str,
    local_high_water: Option<&BackupHighWater>,
    remote_head: &BackupLogHead,
) -> Result<(), BackupLogError> {
    if expected_account_id.is_empty() || remote_head.account_id != expected_account_id {
        return Err(BackupLogError::InvalidAccount);
    }
    if remote_head.v != BACKUP_LOG_VERSION {
        return Err(BackupLogError::UnsupportedVersion(remote_head.v));
    }
    if let Some(hw) = local_high_water {
        if remote_head.seq < hw.seq {
            return Err(BackupLogError::RollbackDetected {
                local_seq: hw.seq,
                remote_seq: remote_head.seq,
            });
        }
        if remote_head.seq == hw.seq && remote_head.entry_hash != hw.entry_hash {
            return Err(BackupLogError::ForkDetected { seq: hw.seq });
        }
    }
    Ok(())
}

/// In-memory verified hash-linked backup delta log for one account.
#[derive(Debug, Clone)]
pub struct BackupLog {
    account_id: String,
    entries: Vec<BackupLogEntry>,
    uncompacted_bytes: usize,
    epoch: u64,
}

impl BackupLog {
    pub fn new(account_id: impl Into<String>) -> Result<Self, BackupLogError> {
        let account_id = account_id.into();
        if account_id.is_empty() {
            return Err(BackupLogError::InvalidAccount);
        }
        Ok(Self {
            account_id,
            entries: Vec::new(),
            uncompacted_bytes: 0,
            epoch: 0,
        })
    }

    pub fn from_verified_entries(
        account_id: impl Into<String>,
        entries: Vec<BackupLogEntry>,
        epoch: u64,
    ) -> Result<Self, BackupLogError> {
        let account_id = account_id.into();
        verify_chain(&account_id, &entries)?;
        Ok(Self {
            account_id,
            entries,
            uncompacted_bytes: 0,
            epoch,
        })
    }

    pub fn account_id(&self) -> &str {
        &self.account_id
    }

    pub fn entries(&self) -> &[BackupLogEntry] {
        &self.entries
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn uncompacted_bytes(&self) -> usize {
        self.uncompacted_bytes
    }

    /// Append a new delta (or genesis if the log is empty) and return the signed-hash entry.
    pub fn append_delta(
        &mut self,
        payload_format: BackupPayloadFormat,
        payload: &[u8],
        fact_count: u64,
        created_at_ms: u64,
    ) -> Result<BackupLogEntry, BackupLogError> {
        if matches!(payload_format, BackupPayloadFormat::Brc39Checkpoint) {
            return Err(BackupLogError::Malformed(
                "use compact_with_checkpoint for brc39-checkpoint payloads".into(),
            ));
        }
        let (kind, seq, prev_hash) = match self.entries.last() {
            None => (BackupEntryKind::Genesis, 0, None),
            Some(prev) => (
                BackupEntryKind::Delta,
                prev.seq.saturating_add(1),
                Some(prev.entry_hash.clone()),
            ),
        };
        let checkpoint_base_seq = self.latest_checkpoint().map(|c| c.seq);
        let mut entry = BackupLogEntry {
            v: BACKUP_LOG_VERSION,
            kind,
            account_id: self.account_id.clone(),
            seq,
            prev_hash,
            created_at_ms,
            payload_format,
            payload_sha256: encode_hex(&sha256(payload)),
            checkpoint_base_seq,
            fact_count,
            entry_hash: String::new(),
        };
        entry.entry_hash = compute_entry_hash(&entry);
        self.entries.push(entry.clone());
        self.uncompacted_bytes = self.uncompacted_bytes.saturating_add(payload.len());
        Ok(entry)
    }

    /// Append a verified existing entry (e.g., pulled from remote) with fork detection.
    pub fn push_verified_entry(&mut self, entry: BackupLogEntry) -> Result<bool, BackupLogError> {
        verify_entry_integrity(&entry, &self.account_id)?;
        if let Some(existing) = self.entries.iter().find(|e| e.seq == entry.seq) {
            if existing.entry_hash == entry.entry_hash {
                return Ok(false); // idempotent duplicate
            }
            return Err(BackupLogError::ForkDetected { seq: entry.seq });
        }
        match self.entries.last() {
            None => {
                let valid_anchor = (entry.seq == 0 && entry.prev_hash.is_none())
                    || matches!(entry.kind, BackupEntryKind::Checkpoint);
                if !valid_anchor {
                    return Err(BackupLogError::InvalidCheckpointBase { seq: entry.seq });
                }
            }
            Some(prev) => {
                if entry.seq != prev.seq.saturating_add(1) {
                    return Err(BackupLogError::SequenceGap {
                        expected: prev.seq.saturating_add(1),
                        found: entry.seq,
                    });
                }
                if entry.prev_hash.as_deref() != Some(prev.entry_hash.as_str()) {
                    return Err(BackupLogError::HashLinkMismatch { seq: entry.seq });
                }
            }
        }
        if matches!(entry.kind, BackupEntryKind::Checkpoint) {
            self.epoch = self.epoch.saturating_add(1);
            self.uncompacted_bytes = 0;
        }
        self.entries.push(entry);
        Ok(true)
    }

    /// Latest checkpoint entry currently retained in this log.
    pub fn latest_checkpoint(&self) -> Option<&BackupLogEntry> {
        self
            .entries
            .iter()
            .rev()
            .find(|e| matches!(e.kind, BackupEntryKind::Checkpoint))
    }

    /// Count of entries strictly after the latest checkpoint (or all entries if none).
    pub fn deltas_since_checkpoint(&self) -> usize {
        match self
            .entries
            .iter()
            .rposition(|e| matches!(e.kind, BackupEntryKind::Checkpoint))
        {
            Some(idx) => self.entries.len().saturating_sub(idx + 1),
            None => self.entries.len(),
        }
    }

    /// Entries strictly after the latest checkpoint, ready for `O(tail)` replay.
    pub fn tail_after_checkpoint(&self) -> &[BackupLogEntry] {
        match self
            .entries
            .iter()
            .rposition(|e| matches!(e.kind, BackupEntryKind::Checkpoint))
        {
            Some(idx) => &self.entries[idx + 1..],
            None => &self.entries[..],
        }
    }

    /// True when the log meets any compaction threshold.
    pub fn needs_compaction(&self, policy: CompactionPolicy, now_ms: u64) -> bool {
        let tail_count = self.deltas_since_checkpoint();
        if tail_count == 0 {
            return false;
        }
        if tail_count >= policy.max_deltas {
            return true;
        }
        if self.uncompacted_bytes >= policy.max_bytes {
            return true;
        }
        let anchor_ts = self
            .latest_checkpoint()
            .map(|c| c.created_at_ms)
            .or_else(|| self.entries.first().map(|e| e.created_at_ms));
        anchor_ts.is_some_and(|ts| now_ms.saturating_sub(ts) >= policy.max_age_ms)
    }

    /// Anchor a freshly encrypted canonical BRC-39 checkpoint blob and return the older
    /// entries eligible for safe pruning once the checkpoint + head update are durable.
    pub fn compact_with_checkpoint(
        &mut self,
        checkpoint_brc39_bytes: &[u8],
        covered_fact_count: u64,
        created_at_ms: u64,
    ) -> Result<CompactionResult, BackupLogError> {
        if checkpoint_brc39_bytes.is_empty() {
            return Err(BackupLogError::Malformed(
                "checkpoint BRC-39 blob cannot be empty".into(),
            ));
        }
        let (seq, prev_hash) = match self.entries.last() {
            None => (0, None),
            Some(prev) => (prev.seq.saturating_add(1), Some(prev.entry_hash.clone())),
        };
        let mut checkpoint_entry = BackupLogEntry {
            v: BACKUP_LOG_VERSION,
            kind: BackupEntryKind::Checkpoint,
            account_id: self.account_id.clone(),
            seq,
            prev_hash,
            created_at_ms,
            payload_format: BackupPayloadFormat::Brc39Checkpoint,
            payload_sha256: encode_hex(&sha256(checkpoint_brc39_bytes)),
            checkpoint_base_seq: Some(seq),
            fact_count: covered_fact_count,
            entry_hash: String::new(),
        };
        checkpoint_entry.entry_hash = compute_entry_hash(&checkpoint_entry);
        let pruned_entries = std::mem::replace(&mut self.entries, vec![checkpoint_entry.clone()]);
        self.uncompacted_bytes = 0;
        self.epoch = self.epoch.saturating_add(1);
        Ok(CompactionResult {
            checkpoint_entry,
            pruned_entries,
        })
    }

    /// Build the current `head.json` pointer.
    pub fn head(&self) -> Result<BackupLogHead, BackupLogError> {
        let tip = self.entries.last().ok_or(BackupLogError::EmptyLog)?;
        let cp = self.latest_checkpoint();
        Ok(BackupLogHead {
            v: BACKUP_LOG_VERSION,
            account_id: self.account_id.clone(),
            seq: tip.seq,
            entry_hash: tip.entry_hash.clone(),
            checkpoint_seq: cp.map(|c| c.seq),
            checkpoint_hash: cp.map(|c| c.entry_hash.clone()),
            checkpoint_brc39_sha256: cp.map(|c| c.payload_sha256.clone()),
            epoch: self.epoch,
        })
    }

    /// Reconstruct and verify a compacted log from its anchor checkpoint + subsequent deltas.
    pub fn restore_from_checkpoint_and_tail(
        account_id: impl Into<String>,
        checkpoint_entry: BackupLogEntry,
        checkpoint_brc39_bytes: &[u8],
        deltas_with_payloads: &[(BackupLogEntry, Vec<u8>)],
        epoch: u64,
    ) -> Result<Self, BackupLogError> {
        let account_id = account_id.into();
        if !matches!(checkpoint_entry.kind, BackupEntryKind::Checkpoint) {
            return Err(BackupLogError::InvalidCheckpointBase {
                seq: checkpoint_entry.seq,
            });
        }
        verify_entry_integrity(&checkpoint_entry, &account_id)?;
        let cp_digest = encode_hex(&sha256(checkpoint_brc39_bytes));
        if cp_digest != checkpoint_entry.payload_sha256 {
            return Err(BackupLogError::PayloadHashMismatch {
                seq: checkpoint_entry.seq,
            });
        }
        let mut log = Self {
            account_id,
            entries: vec![checkpoint_entry],
            uncompacted_bytes: 0,
            epoch,
        };
        for (entry, payload) in deltas_with_payloads {
            let digest = encode_hex(&sha256(payload));
            if digest != entry.payload_sha256 {
                return Err(BackupLogError::PayloadHashMismatch { seq: entry.seq });
            }
            log.push_verified_entry(entry.clone())?;
            log.uncompacted_bytes = log.uncompacted_bytes.saturating_add(payload.len());
        }
        Ok(log)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACCT_A: &str = "02aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const ACCT_B: &str = "03bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    #[test]
    fn canonical_hash_is_deterministic_and_sensitive_to_every_field() {
        let mut log = BackupLog::new(ACCT_A).unwrap();
        let base = log
            .append_delta(BackupPayloadFormat::FactSegment, br#"{"facts":[1]}"#, 1, 1_000)
            .unwrap();
        assert_eq!(compute_entry_hash(&base), base.entry_hash);
        assert_eq!(base.entry_hash.len(), 64);

        let mut mutated = base.clone();
        mutated.seq = 1;
        assert_ne!(compute_entry_hash(&mutated), base.entry_hash);
        mutated = base.clone();
        mutated.created_at_ms = 1_001;
        assert_ne!(compute_entry_hash(&mutated), base.entry_hash);
        mutated = base.clone();
        mutated.fact_count = 2;
        assert_ne!(compute_entry_hash(&mutated), base.entry_hash);
        mutated = base.clone();
        mutated.payload_format = BackupPayloadFormat::Brc38Delta;
        assert_ne!(compute_entry_hash(&mutated), base.entry_hash);
        mutated = base.clone();
        mutated.checkpoint_base_seq = Some(0);
        assert_ne!(compute_entry_hash(&mutated), base.entry_hash);
    }

    #[test]
    fn append_verify_chain_and_object_names() {
        let mut log = BackupLog::new(ACCT_A).unwrap();
        let e0 = log
            .append_delta(BackupPayloadFormat::FactSegment, b"d0", 2, 100)
            .unwrap();
        let e1 = log
            .append_delta(BackupPayloadFormat::Brc38Delta, b"d1", 5, 200)
            .unwrap();
        let e2 = log
            .append_delta(BackupPayloadFormat::FactSegment, b"d2", 1, 300)
            .unwrap();

        assert_eq!(e0.kind, BackupEntryKind::Genesis);
        assert_eq!(e0.seq, 0);
        assert_eq!(e0.prev_hash, None);
        assert_eq!(e1.kind, BackupEntryKind::Delta);
        assert_eq!(e1.seq, 1);
        assert_eq!(e1.prev_hash.as_deref(), Some(e0.entry_hash.as_str()));
        assert_eq!(e2.seq, 2);
        assert_eq!(e2.prev_hash.as_deref(), Some(e1.entry_hash.as_str()));

        verify_chain(ACCT_A, log.entries()).unwrap();
        assert!(entry_object_name(&e0).starts_with("backup-log/entries/0-"));
        assert!(entry_object_name(&e0).ends_with(".hcd1"));
        assert_eq!(log.deltas_since_checkpoint(), 3);
    }

    #[test]
    fn seal_and_open_roundtrip_binds_account_and_entry_hash() {
        let key_a = DeltaSessionKey::derive(b"root-key-32-bytes-for-testing!!!", ACCT_A);
        let key_b = DeltaSessionKey::derive(b"root-key-32-bytes-for-testing!!!", ACCT_B);
        let mut log = BackupLog::new(ACCT_A).unwrap();
        let payload = br#"{"delta":"ok"}"#;
        let entry = log
            .append_delta(BackupPayloadFormat::Brc38Delta, payload, 3, 500)
            .unwrap();

        let sealed = seal_entry(&key_a, &entry, payload).unwrap();
        let (opened_entry, opened_payload) =
            open_sealed_entry(&key_a, ACCT_A, &entry.entry_hash, &sealed.sealed_bytes).unwrap();
        assert_eq!(opened_entry, entry);
        assert_eq!(opened_payload, payload);

        // Wrong expected hash fails closed via AEAD AAD.
        assert!(matches!(
            open_sealed_entry(&key_a, ACCT_A, "wrong-hash", &sealed.sealed_bytes),
            Err(BackupLogError::Seal(DeltaSealError::AuthenticationFailed))
        ));
        // Cross-account key fails closed.
        assert!(matches!(
            open_sealed_entry(&key_b, ACCT_B, &entry.entry_hash, &sealed.sealed_bytes),
            Err(BackupLogError::Seal(DeltaSealError::AuthenticationFailed))
        ));
        // Sealing refuses mismatched payload digest.
        assert!(matches!(
            seal_entry(&key_a, &entry, b"tampered"),
            Err(BackupLogError::PayloadHashMismatch { seq: 0 })
        ));
    }

    #[test]
    fn verify_chain_rejects_tampered_hash_gap_wrong_account_and_bad_link() {
        let mut log = BackupLog::new(ACCT_A).unwrap();
        log.append_delta(BackupPayloadFormat::FactSegment, b"a", 1, 10)
            .unwrap();
        log.append_delta(BackupPayloadFormat::FactSegment, b"b", 1, 20)
            .unwrap();
        let good = log.entries().to_vec();

        assert_eq!(
            verify_chain(ACCT_B, &good),
            Err(BackupLogError::InvalidAccount)
        );

        let mut tampered_hash = good.clone();
        tampered_hash[1].fact_count = 99;
        assert_eq!(
            verify_chain(ACCT_A, &tampered_hash),
            Err(BackupLogError::EntryHashMismatch { seq: 1 })
        );

        let mut gap = good.clone();
        gap[1].seq = 2;
        gap[1].entry_hash = compute_entry_hash(&gap[1]);
        assert_eq!(
            verify_chain(ACCT_A, &gap),
            Err(BackupLogError::SequenceGap {
                expected: 1,
                found: 2
            })
        );

        let mut bad_link = good.clone();
        bad_link[1].prev_hash = Some("00".repeat(32));
        bad_link[1].entry_hash = compute_entry_hash(&bad_link[1]);
        assert_eq!(
            verify_chain(ACCT_A, &bad_link),
            Err(BackupLogError::HashLinkMismatch { seq: 1 })
        );

        // Non-checkpoint tail starting at seq > 0 is rejected.
        assert_eq!(
            verify_chain(ACCT_A, &good[1..]),
            Err(BackupLogError::InvalidCheckpointBase { seq: 1 })
        );
    }

    #[test]
    fn fork_and_rollback_detection_fail_closed() {
        let mut log_a = BackupLog::new(ACCT_A).unwrap();
        log_a
            .append_delta(BackupPayloadFormat::FactSegment, b"base", 1, 10)
            .unwrap();
        let mut log_b = log_a.clone();
        let ea = log_a
            .append_delta(BackupPayloadFormat::FactSegment, b"branch-a", 1, 20)
            .unwrap();
        let eb = log_b
            .append_delta(BackupPayloadFormat::FactSegment, b"branch-b", 1, 20)
            .unwrap();

        // Idempotent duplicate returns Ok(false).
        assert_eq!(log_a.push_verified_entry(ea.clone()), Ok(false));
        // Conflicting entry at same seq fails with ForkDetected.
        assert_eq!(
            log_a.push_verified_entry(eb),
            Err(BackupLogError::ForkDetected { seq: 1 })
        );

        let hw = BackupHighWater {
            seq: ea.seq,
            entry_hash: ea.entry_hash.clone(),
        };
        let head_a = log_a.head().unwrap();
        validate_head_transition(ACCT_A, Some(&hw), &head_a).unwrap();

        let mut rollback = head_a.clone();
        rollback.seq = 0;
        assert_eq!(
            validate_head_transition(ACCT_A, Some(&hw), &rollback),
            Err(BackupLogError::RollbackDetected {
                local_seq: 1,
                remote_seq: 0
            })
        );

        let mut fork_head = head_a;
        fork_head.entry_hash = "ff".repeat(32);
        assert_eq!(
            validate_head_transition(ACCT_A, Some(&hw), &fork_head),
            Err(BackupLogError::ForkDetected { seq: 1 })
        );
    }

    #[test]
    fn compaction_policy_triggers_on_count_bytes_and_age() {
        let policy = CompactionPolicy {
            max_deltas: 3,
            max_bytes: 10,
            max_age_ms: 1_000,
        };
        let mut log = BackupLog::new(ACCT_A).unwrap();
        assert!(!log.needs_compaction(policy, 5_000));

        log.append_delta(BackupPayloadFormat::FactSegment, b"abc", 1, 100)
            .unwrap();
        assert!(!log.needs_compaction(policy, 500));
        assert!(log.needs_compaction(policy, 1_100)); // age trigger

        log.append_delta(BackupPayloadFormat::FactSegment, b"def", 1, 200)
            .unwrap();
        log.append_delta(BackupPayloadFormat::FactSegment, b"ghi", 1, 300)
            .unwrap();
        assert!(log.needs_compaction(policy, 300)); // count trigger

        let mut byte_log = BackupLog::new(ACCT_A).unwrap();
        byte_log
            .append_delta(BackupPayloadFormat::FactSegment, b"0123456789", 1, 100)
            .unwrap();
        assert!(byte_log.needs_compaction(policy, 100)); // bytes trigger
    }

    #[test]
    fn compaction_anchors_checkpoint_prunes_older_and_supports_tail_restore() {
        let mut log = BackupLog::new(ACCT_A).unwrap();
        log.append_delta(BackupPayloadFormat::FactSegment, b"d0", 1, 100)
            .unwrap();
        log.append_delta(BackupPayloadFormat::FactSegment, b"d1", 2, 200)
            .unwrap();
        let cp_blob = b"WDAT-synthetic-canonical-brc39-checkpoint-bytes";
        let compacted = log.compact_with_checkpoint(cp_blob, 3, 300).unwrap();

        assert_eq!(compacted.pruned_entries.len(), 2);
        assert_eq!(compacted.checkpoint_entry.seq, 2);
        assert_eq!(compacted.checkpoint_entry.checkpoint_base_seq, Some(2));
        assert_eq!(log.entries().len(), 1);
        assert_eq!(log.deltas_since_checkpoint(), 0);
        assert!(checkpoint_object_name(&compacted.checkpoint_entry)
            .starts_with("backup-log/checkpoints/2-"));
        assert!(checkpoint_object_name(&compacted.checkpoint_entry).ends_with(".brc39"));

        let d3_bytes = b"d3-after-checkpoint".to_vec();
        let d3 = log
            .append_delta(BackupPayloadFormat::Brc38Delta, &d3_bytes, 4, 400)
            .unwrap();
        assert_eq!(d3.checkpoint_base_seq, Some(2));
        assert_eq!(log.tail_after_checkpoint(), std::slice::from_ref(&d3));

        let head = log.head().unwrap();
        assert_eq!(head.seq, 3);
        assert_eq!(head.checkpoint_seq, Some(2));
        assert_eq!(head.epoch, 1);

        // O(tail) restore verifies checkpoint blob + tail delta payload.
        let restored = BackupLog::restore_from_checkpoint_and_tail(
            ACCT_A,
            compacted.checkpoint_entry.clone(),
            cp_blob,
            &[(d3.clone(), d3_bytes)],
            head.epoch,
        )
        .unwrap();
        assert_eq!(restored.head().unwrap(), head);

        // Tampered checkpoint or delta payload fails closed.
        assert_eq!(
            BackupLog::restore_from_checkpoint_and_tail(
                ACCT_A,
                compacted.checkpoint_entry.clone(),
                b"tampered-cp",
                &[],
                1,
            )
            .unwrap_err(),
            BackupLogError::PayloadHashMismatch { seq: 2 }
        );
        assert_eq!(
            BackupLog::restore_from_checkpoint_and_tail(
                ACCT_A,
                compacted.checkpoint_entry,
                cp_blob,
                &[(d3, b"tampered-delta".to_vec())],
                1,
            )
            .unwrap_err(),
            BackupLogError::PayloadHashMismatch { seq: 3 }
        );
    }
}
