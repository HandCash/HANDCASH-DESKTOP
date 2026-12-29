// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Platform-neutral pure-Rust HandCash Wallet Engine (`handcash-engine`).
//!
//! Coordinates per-account SQLite WAL storage, 4-lane priority scheduling,
//! unified background services (headers, SPV proof monitor, broadcast outbox,
//! BRC-249 holding clock, BRC-150 lineage worker, delta fact sealer),
//! compile-time-safe transaction hydration/signing, native Argon2id BRC-39
//! encryption, and coalesced view projections.

pub mod background;
pub mod bills;
pub mod contract;
pub mod collectables;
pub mod collectable_send_run;
pub mod engine;
pub mod handle_market;
pub mod inbox_sweep;
pub mod ingestion;
pub mod layers;
pub mod projector;
pub mod scheduler;
pub mod send;
pub mod spend_pipeline;

pub use background::{
    apply_verified_reorg_branch, detect_reorg_orphans_for_header, BackgroundHandle,
    BackgroundStats, Lane2SyncSummary,
};
pub use ingestion::{
    discover_address_utxos, drain_pending_ingestions, ingest_receive_address_utxos,
    ingest_single_tx_address_output, verify_and_persist_output,
    verify_and_persist_output_with_fallback, AddressIngestSummary,
};
pub use bills::{
    brc100_output_hygiene_tags, classify_utxo_hygiene, decompose_into_bills, extract_p2pkh_hash,
    is_bare_p2pk_script, issue_denominated_receive_template, shuffle_with_csprng,
    BillDecomposition, BillPolicy, DenominatedReceiveTemplate, DenominationInventory, HygieneTier,
    KeyProvenance, ReceiveBillOutput, UtxoHygiene, DEFAULT_BILL_LADDER,
};
pub use engine::{
    ActivateAccountResult, BeefVerifyResult, EngineError, HydratedSourcesResult,
    RebroadcastResult, RevertInvalidTxResult, WalletEngine,
};
pub use handle_market::{
    buy_handle, complete_handle_purchase, display_handle, normalize_handle_name,
    parse_handle_issue_scope, resume_handle_purchases, HandleIssueError, HandleIssueErrorCode,
    HandleIssueResult, HandleIssueScope, HandleMarketError, HandleMarketErrorCode,
    HandleMarketFulfilment, HandleMarketOrder, HandleMarketProvider, HandleMarketServerError,
    HandleOrderState, HandlePurchase, HandlePurchaseOutcome, HandlePurchaseResult,
    HandlePurchaseState, HandlePurchaseStore, InMemoryHandlePurchaseStore, HANDLE_MARKET_ENABLED,
    HANDLE_MARKET_MIN_LENGTH, HANDLE_MARKET_SCOPE, HANDLE_PURCHASES_STORAGE_KEY,
    HOME_HANDLE_DOMAIN,
};
pub use inbox_sweep::{
    build_consolidation_proposal, plan_inbox_sweeps, ConsolidationApprovalConfig,
    ConsolidationApprovalState, ConsolidationProposal, DeferredDustEntry, PlannedSweep,
    SweepKind, SweepPassSummary, SweepPlan,
};
pub use projector::{DirtySlices, EngineViewPatch, ViewProjector};
pub use scheduler::{Lane, WorkScheduler};
pub use send::{
    compute_cpfp_child_sat_per_kb, BurnCollectablesRequest, CancelMarketListingRequest,
    CoinSelection, CpfpResult, CustomInputAuth, CustomTxInput, ExecuteCustomInputsTxRequest,
    PurchaseMarketListingRequest, PurchaseTokenMarketListingRequest, SendBsvRequest,
    SendBsvResult, SendDeliveryState, SendOutputSpec, TransferCollectablesRequest,
};
pub use handcash_bitcoin::{verify_beef_spv, VerifiedBeef};
pub use spend_pipeline::{
    is_confirmed_double_spend_rejection, validate_beef_unproven_txs, validate_raw_tx_against_store,
    verify_beef_spv_in_store, BeefValidationError, DraftPlan, HydratedPlan, SignedTx, SpendInput,
    SpendPipelineError, StoreHeaderChain, VerifiedPlan,
};
