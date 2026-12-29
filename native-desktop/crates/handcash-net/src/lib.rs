// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pooled, per-host rate-limited, singleflight HTTP chain fetcher, PoW header
//! tracker, and Arcade/Bitails broadcaster for HandCash Wallet Engine.

pub mod broadcast;
pub mod chain_probe;
pub mod fetcher;
pub mod headers;
pub mod rate_limit;

pub use broadcast::{
    classify_arcade_post, classify_arcade_tx_query, extract_conflict_outpoints,
    extract_conflict_txid, is_already_known_tx_body, is_definite_permanent_consensus_rejection,
    is_explicit_double_spend_reason, is_insufficient_fee_reason,
    is_missing_or_spent_broadcast_error, is_permanent_rejection_reason,
    is_too_long_mempool_chain_error, is_transient_arcade_reason, unproven_ancestor_txids,
    ArcadeTxQueryStatus, BroadcastVerdict, Broadcaster,
};
pub use fetcher::{
    AddressUnspentRow, ChainFetcher, FetchError, FetchedTxSource, OutpointSpentInfo,
    ProvenanceBatchItem, ProvenanceBatchResponse, ProvenanceBatchStatus, TxSourceKind,
};
pub use headers::{
    parse_and_verify_header, parse_and_verify_header_for_network, select_agreed_header,
    select_agreed_tip, HeaderFetcher, HeaderQuorumError, DEFAULT_HEADER_QUORUM,
};
pub use rate_limit::{ExponentialBackoff, HostPolicy, HostRateLimiter};
