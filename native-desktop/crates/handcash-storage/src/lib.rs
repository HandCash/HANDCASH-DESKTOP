// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Per-account SQLite (WAL mode) storage engine with hot/cold separation,
//! concurrent read pool, atomic UTXO reservation, append-only content-addressed
//! facts, and BRC-38 bootstrap import.

pub mod brc38_export;
pub mod brc38_import;
pub mod history_guards;
pub mod schema;
pub mod store;
pub mod toolbox_db;

pub use brc38_export::{export_brc38_delta_json, export_brc38_from_toolbox, export_brc38_json};
pub use brc38_import::{
    extract_output_derivation_json, import_brc38_json, replay_custody_journal_entries,
    Brc38ImportStats, CustodyReplayStats,
};
pub use store::{
    pub_key_hash_hex_from_p2pkh, AccountStore, ActivityPage, ActivityRow, ActivityTxAsset,
    BalanceBreakdown, BlockHeaderRow, CommitSignedTx, FactRecord, FactSegment, ItemCardPage,
    ItemCardRow, NewOutputSpec, OutboxEntry, PendingIngestionRecord, ProofRequestRow, ReplicatedProvenItem,
    ReplicatedValidatedToken, SpendingKeyRecord, StorageError, TxFundingMeta, TxLifecycleMeta,
    UtxoRecord, UtxoState, MAX_PAGE_SLICE,
};
pub use toolbox_db::{
    parse_iso8601_utc_ms, parse_timestamp_ms, ToolboxBntOutput, ToolboxDb, ToolboxDbManager,
};
