// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Top-level `WalletEngine` runtime: generation-fenced per-account SQLite WAL
//! stores, 4-lane scheduler, unified Phase 2 background services, off-thread
//! BEEF/SPV + BRC-150 verification, native Rust BRC-39 encryption, and
//! coalesced view projection.

use crate::background::{
    load_or_fetch_verified_header,
    run_brc150_pass, run_lane2_sync_pass, spawn_background_runtime, verify_brc150_with_hydration,
    verify_brc150_with_hydration_and_beef, AddressIngestSummary, BackgroundContext,
    BackgroundHandle, BackgroundStats, Lane2SyncSummary,
};
use crate::bills::{
    classify_utxo_hygiene, extract_p2pkh_hash, issue_denominated_receive_template, BillPolicy,
    DenominatedReceiveTemplate, DenominationInventory,
};
use crate::contract::{
    AuthenticatedSession, PermissionGrant, RequestGuard, RequestRejection, ScopedRequest,
};
use crate::layers::{FreshnessGap, HoldingFreshness};
use crate::projector::{DirtySlices, EngineViewPatch, ViewProjector};
use crate::scheduler::WorkScheduler;
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use handcash_bitcoin::beef::Beef;
use handcash_bitcoin::brc150::Brc150Verdict;
use handcash_net::{BroadcastVerdict, Broadcaster, ChainFetcher, HeaderFetcher, TxSourceKind};
use handcash_primitives::brc39::{decrypt_brc39, encrypt_brc39};
use handcash_primitives::encoding::{encode_hex, sha256};
use handcash_primitives::keys::{KeyDeriver, UnexposedBillRoot};
use handcash_storage::{
    import_brc38_json, AccountStore, ActivityPage, BalanceBreakdown, Brc38ImportStats,
    FactSegment, ItemCardPage, StorageError, TxLifecycleMeta,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum RevertInvalidTxResult {
    Reverted {
        txid: String,
        reason: String,
        restored_inputs: usize,
        quarantined_outputs: usize,
    },
    Refused {
        txid: String,
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum RebroadcastResult {
    Accepted {
        txid: String,
        provider: String,
    },
    Queued {
        txid: String,
        attempts: u32,
        next_retry_at_ms: i64,
        last_error: Option<String>,
    },
    Rejected {
        txid: String,
        reason: String,
        conflict_txid: Option<String>,
    },
    Unavailable {
        txid: String,
        reason: String,
    },
}

#[derive(Debug)]
pub enum EngineError {
    NoActiveAccount,
    WrongAccount,
    StaleGeneration { expected: u64, got: u64 },
    Storage(StorageError),
    Brc39(String),
    Network(String),
    InvalidParam(String),
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoActiveAccount => write!(f, "no active wallet account"),
            Self::WrongAccount => write!(f, "account mismatch"),
            Self::StaleGeneration { expected, got } => {
                write!(f, "stale account generation (expected {expected}, got {got})")
            }
            Self::Storage(e) => write!(f, "{e}"),
            Self::Brc39(msg) => write!(f, "{msg}"),
            Self::Network(msg) => write!(f, "{msg}"),
            Self::InvalidParam(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for EngineError {}

impl From<StorageError> for EngineError {
    fn from(e: StorageError) -> Self {
        Self::Storage(e)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivateAccountResult {
    pub account_id: String,
    pub generation: u64,
    pub balance: BalanceBreakdown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HydratedSourcesResult {
    pub found: HashMap<String, HydratedSourceEntry>,
    pub missing: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HydratedSourceEntry {
    pub kind: String,
    pub bytes_base64: String,
    pub from_cache: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BeefVerifyResult {
    pub valid: bool,
    pub subject_txid: Option<String>,
    pub tx_count: usize,
    pub bump_count: usize,
    pub error: Option<String>,
}

pub(crate) struct ActiveRuntime {
    pub(crate) account_id: String,
    pub(crate) generation: u64,
    pub(crate) store: Arc<AccountStore>,
    pub(crate) holding: Arc<Mutex<HoldingFreshness>>,
    pub(crate) active_keys: Arc<Mutex<Option<(KeyDeriver, UnexposedBillRoot)>>>,
    #[allow(dead_code)]
    pub(crate) background: BackgroundHandle,
}

/// Authoritative Rust wallet engine shared across Desktop hosts and future Mobile FFI.
pub struct WalletEngine {
    accounts_dir: PathBuf,
    pub(crate) active: Mutex<Option<ActiveRuntime>>,
    generation_seq: Mutex<u64>,
    scheduler: WorkScheduler,
    pub(crate) fetcher: ChainFetcher,
    headers: HeaderFetcher,
    pub(crate) broadcaster: Broadcaster,
    pub(crate) projector: ViewProjector,
    request_guard: Mutex<RequestGuard>,
    rt: tokio::runtime::Runtime,
}

impl WalletEngine {
    pub fn open(user_data_dir: impl AsRef<Path>, testnet: bool) -> Result<Arc<Self>, EngineError> {
        let accounts_dir = user_data_dir.as_ref().join("engine-accounts");
        std::fs::create_dir_all(&accounts_dir)
            .map_err(|e| EngineError::Storage(StorageError::Io(e)))?;

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .thread_name("handcash-engine")
            .enable_all()
            .build()
            .map_err(|e| EngineError::InvalidParam(format!("tokio runtime failed: {e}")))?;

        let fetcher =
            ChainFetcher::new(testnet).map_err(|e| EngineError::Network(e.to_string()))?;
        let headers = HeaderFetcher::new(fetcher.client().clone(), fetcher.limiter().clone(), testnet);
        let broadcaster =
            Broadcaster::new(fetcher.client().clone(), fetcher.limiter().clone(), testnet);
        let projector = ViewProjector::new();
        projector.spawn_flusher(rt.handle());

        Ok(Arc::new(Self {
            accounts_dir,
            active: Mutex::new(None),
            generation_seq: Mutex::new(0),
            scheduler: WorkScheduler::new(),
            fetcher,
            headers,
            broadcaster,
            projector,
            request_guard: Mutex::new(RequestGuard::default()),
            rt,
        }))
    }

    pub fn runtime_handle(&self) -> &tokio::runtime::Handle {
        self.rt.handle()
    }

    /// Safely block on a future using this engine's Tokio runtime, even when called
    /// from a thread already inside another Tokio runtime (such as `dioxus-desktop`).
    pub fn block_on<F>(&self, fut: F) -> F::Output
    where
        F: std::future::Future + Send,
        F::Output: Send,
    {
        let rt = self.rt.handle();
        if tokio::runtime::Handle::try_current().is_ok() {
            std::thread::scope(|s| {
                s.spawn(move || rt.block_on(fut))
                    .join()
                    .expect("WalletEngine::block_on scoped thread panicked")
            })
        } else {
            rt.block_on(fut)
        }
    }

    pub fn scheduler(&self) -> &WorkScheduler {
        &self.scheduler
    }

    pub fn set_push_handler<F>(&self, handler: F)
    where
        F: Fn(EngineViewPatch) + Send + Sync + 'static,
    {
        self.projector.set_push_handler(handler);
    }

    pub fn validate_request(
        &self,
        req: &ScopedRequest,
        session: &AuthenticatedSession,
        grant: &PermissionGrant,
        now_ms: u64,
    ) -> Result<(), RequestRejection> {
        let mut guard = self.request_guard.lock().unwrap_or_else(|e| e.into_inner());
        guard.validate(req, session, grant, now_ms)
    }

    fn db_path_for_account(&self, account_id: &str) -> PathBuf {
        let hash = encode_hex(&sha256(account_id.trim().as_bytes()));
        self.accounts_dir.join(&hash[..24]).join("wallet.sqlite3")
    }

    /// Strictly read-only balance summary from an existing local `wallet.sqlite3` for a
    /// viewed (elsewhere-held) account; never opens a writer or activates the signing engine.
    pub fn read_account_balance_readonly(&self, account_id: &str) -> Option<BalanceBreakdown> {
        let trimmed = account_id.trim();
        if trimmed.is_empty() || trimmed.len() > 256 {
            return None;
        }
        let db_path = self.db_path_for_account(trimmed);
        AccountStore::balance_summary_readonly(&db_path)
    }

    /// Activate an account: opens SQLite WAL, bumps monotonic generation, cancels
    /// any previous account's background runtime, and starts the new one.
    pub fn activate_account(&self, account_id: &str) -> Result<ActivateAccountResult, EngineError> {
        let trimmed = account_id.trim();
        if trimmed.is_empty() || trimmed.len() > 256 {
            return Err(EngineError::InvalidParam("invalid accountId".into()));
        }
        let db_path = self.db_path_for_account(trimmed);
        let store = Arc::new(AccountStore::open(&db_path, 3)?);
        let _ = store.release_expired_reservations(now_ms());
        let balance = store.balance_summary()?;

        let generation = {
            let mut gen = self.generation_seq.lock().unwrap_or_else(|e| e.into_inner());
            *gen = gen.saturating_add(1);
            *gen
        };

        let mut holding_val = HoldingFreshness::default();
        holding_val.record_gap(FreshnessGap::AccountSwitch);
        let holding = Arc::new(Mutex::new(holding_val));
        let active_keys = Arc::new(Mutex::new(None));

        let bg_ctx = BackgroundContext {
            account_id: trimmed.to_string(),
            generation,
            store: Arc::clone(&store),
            holding: Arc::clone(&holding),
            active_keys: Arc::clone(&active_keys),
            scheduler: self.scheduler.clone(),
            fetcher: self.fetcher.clone(),
            headers: self.headers.clone(),
            broadcaster: self.broadcaster.clone(),
            projector: self.projector.clone(),
        };
        let background = spawn_background_runtime(self.rt.handle(), bg_ctx);

        let old = {
            let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
            active.replace(ActiveRuntime {
                account_id: trimmed.to_string(),
                generation,
                store,
                holding,
                active_keys,
                background,
            })
        };
        if let Some(old) = old {
            // Cancel background tasks immediately, then drop the previous AccountStore
            // off the calling thread so closing a large SQLite WAL never stalls switching.
            old.background.stop();
            self.rt.handle().spawn_blocking(move || drop(old));
        }

        self.projector
            .mark_dirty(trimmed, generation, DirtySlices::all(), Some(balance.clone()));

        Ok(ActivateAccountResult {
            account_id: trimmed.to_string(),
            generation,
            balance,
        })
    }

    /// Attach the active account's `KeyDeriver` and BRC-264/265 `UnexposedBillRoot`
    /// so outbound spends use `R_unexposed / change_bills` and background Lane 3
    /// automatically sweeps eligible `TIER_1` BRC-29 inbox UTXOs into `vault_bills`.
    pub fn set_active_keys(
        &self,
        account_id: &str,
        generation: u64,
        deriver: KeyDeriver,
        bill_root: UnexposedBillRoot,
    ) -> Result<(), EngineError> {
        let guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
        let active = guard.as_ref().ok_or(EngineError::NoActiveAccount)?;
        if active.account_id != account_id {
            return Err(EngineError::WrongAccount);
        }
        if active.generation != generation {
            return Err(EngineError::StaleGeneration {
                expected: active.generation,
                got: generation,
            });
        }
        *active.active_keys.lock().unwrap_or_else(|e| e.into_inner()) = Some((deriver, bill_root));
        Ok(())
    }

    /// Retrieve a clone of the active account's `UnexposedBillRoot` if registered.
    pub fn active_bill_root(&self, account_id: &str, generation: u64) -> Option<UnexposedBillRoot> {
        let guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
        let active = guard.as_ref()?;
        if active.account_id != account_id || active.generation != generation {
            return None;
        }
        let out = active
            .active_keys
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|(_, r)| r.clone());
        out
    }

    /// Generate a BRC-265 §3 hash-only denominated receive template for the active account.
    pub fn issue_denominated_receive_template(
        &self,
        account_id: &str,
        generation: u64,
        amount_sats: u64,
        policy: Option<&BillPolicy>,
    ) -> Result<DenominatedReceiveTemplate, EngineError> {
        let (store, deriver, bill_root) = {
            let guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
            let active = guard.as_ref().ok_or(EngineError::NoActiveAccount)?;
            if active.account_id != account_id {
                return Err(EngineError::WrongAccount);
            }
            if active.generation != generation {
                return Err(EngineError::StaleGeneration {
                    expected: active.generation,
                    got: generation,
                });
            }
            let keys = active
                .active_keys
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
                .ok_or_else(|| EngineError::InvalidParam("active bill root not initialized".into()))?;
            (Arc::clone(&active.store), keys.0, keys.1)
        };
        let utxos = store.list_spendable_funding_utxos_with_scripts()?;
        let key_map: HashMap<String, handcash_storage::SpendingKeyRecord> = store
            .list_spending_keys()?
            .into_iter()
            .map(|r| (r.pub_key_hash.clone(), r))
            .collect();
        let id_hex = deriver.root_key().public_key_hex().ok();
        let classified: Vec<(&handcash_storage::UtxoRecord, crate::bills::UtxoHygiene)> = utxos
            .iter()
            .map(|(u, s, _)| {
                let pkh = s.as_deref().and_then(extract_p2pkh_hash).map(|h| encode_hex(&h));
                let kr = pkh.as_deref().and_then(|k| key_map.get(k));
                (u, classify_utxo_hygiene(u, s.as_deref(), kr, id_hex.as_deref()))
            })
            .collect();
        let inventory = DenominationInventory::from_utxos(classified.iter().map(|(u, h)| (*u, h)));
        let default_policy = BillPolicy::default();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        issue_denominated_receive_template(
            &bill_root,
            &store,
            amount_sats,
            &inventory,
            policy.unwrap_or(&default_policy),
            now,
        )
    }

    /// Record incoming funding to a `pubKeyHash` in `spending_keys` (BRC-264 §1 & §4.3).
    #[allow(clippy::too_many_arguments)]
    pub fn record_incoming_key_funding(
        &self,
        account_id: &str,
        generation: u64,
        pub_key_hash: &str,
        hygiene_tier: &str,
        provenance: &str,
        role: Option<&str>,
        privacy_context: Option<&str>,
    ) -> Result<String, EngineError> {
        let store = {
            let guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
            let active = guard.as_ref().ok_or(EngineError::NoActiveAccount)?;
            if active.account_id != account_id {
                return Err(EngineError::WrongAccount);
            }
            if active.generation != generation {
                return Err(EngineError::StaleGeneration {
                    expected: active.generation,
                    got: generation,
                });
            }
            Arc::clone(&active.store)
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        Ok(store.record_incoming_key_funding(
            pub_key_hash,
            hygiene_tier,
            provenance,
            role,
            privacy_context,
            now,
        )?)
    }

    /// Quarantine an output (e.g. `EXPOSED_DUST` on a retired key).
    pub fn quarantine_utxo(
        &self,
        account_id: &str,
        generation: u64,
        outpoint: &str,
    ) -> Result<(), EngineError> {
        let store = {
            let guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
            let active = guard.as_ref().ok_or(EngineError::NoActiveAccount)?;
            if active.account_id != account_id {
                return Err(EngineError::WrongAccount);
            }
            if active.generation != generation {
                return Err(EngineError::StaleGeneration {
                    expected: active.generation,
                    got: generation,
                });
            }
            Arc::clone(&active.store)
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        Ok(store.quarantine_utxo(outpoint, now)?)
    }

    /// Look up a spending key lifecycle record for the active account.
    pub fn get_spending_key(
        &self,
        account_id: &str,
        generation: u64,
        pub_key_hash: &str,
    ) -> Result<Option<handcash_storage::SpendingKeyRecord>, EngineError> {
        let store = {
            let guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
            let active = guard.as_ref().ok_or(EngineError::NoActiveAccount)?;
            if active.account_id != account_id {
                return Err(EngineError::WrongAccount);
            }
            if active.generation != generation {
                return Err(EngineError::StaleGeneration {
                    expected: active.generation,
                    got: generation,
                });
            }
            Arc::clone(&active.store)
        };
        Ok(store.get_spending_key(pub_key_hash)?)
    }

    /// List all tracked spending key lifecycle records for the active account.
    pub fn list_spending_keys(
        &self,
        account_id: &str,
        generation: u64,
    ) -> Result<Vec<handcash_storage::SpendingKeyRecord>, EngineError> {
        let store = {
            let guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
            let active = guard.as_ref().ok_or(EngineError::NoActiveAccount)?;
            if active.account_id != account_id {
                return Err(EngineError::WrongAccount);
            }
            if active.generation != generation {
                return Err(EngineError::StaleGeneration {
                    expected: active.generation,
                    got: generation,
                });
            }
            Arc::clone(&active.store)
        };
        Ok(store.list_spending_keys()?)
    }

    /// Fire-and-forget post-receipt BRC-29 inbox sweep on the engine's Tokio runtime.
    ///
    /// Currently disabled so the wallet never auto-consolidates on open or receipt.
    /// Manual/explicit callers should continue to call [`Self::run_inbox_sweep_pass`];
    /// a future approval-based consolidation flow can hook in here.
    pub fn spawn_inbox_sweep_if_ready(self: &Arc<Self>, _account_id: String, _generation: u64) {
    }

    /// Lock / deactivate the current account runtime and cancel all background tasks.
    pub fn lock(&self) {
        let mut gen = self.generation_seq.lock().unwrap_or_else(|e| e.into_inner());
        *gen = gen.saturating_add(1);
        let old = {
            let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
            active.take()
        };
        if let Some(old) = old {
            old.background.stop();
            self.rt.handle().spawn_blocking(move || drop(old));
        }
    }

    fn fenced_context(&self, account_id: &str, generation: u64) -> Result<BackgroundContext, EngineError> {
        let active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        let Some(rt) = active.as_ref() else {
            return Err(EngineError::NoActiveAccount);
        };
        if rt.account_id != account_id {
            return Err(EngineError::WrongAccount);
        }
        if rt.generation != generation {
            return Err(EngineError::StaleGeneration {
                expected: rt.generation,
                got: generation,
            });
        }
        Ok(BackgroundContext {
            account_id: rt.account_id.clone(),
            generation: rt.generation,
            store: Arc::clone(&rt.store),
            holding: Arc::clone(&rt.holding),
            active_keys: Arc::clone(&rt.active_keys),
            scheduler: self.scheduler.clone(),
            fetcher: self.fetcher.clone(),
            headers: self.headers.clone(),
            broadcaster: self.broadcaster.clone(),
            projector: self.projector.clone(),
        })
    }

    pub(crate) fn fenced_store(&self, account_id: &str, generation: u64) -> Result<Arc<AccountStore>, EngineError> {
        Ok(self.fenced_context(account_id, generation)?.store)
    }

    /// Lane 1 interactive WAL read: instant balance breakdown (<1 ms).
    pub async fn read_balance(
        &self,
        account_id: &str,
        generation: u64,
    ) -> Result<BalanceBreakdown, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        self.scheduler
            .run_read(move || store.balance_summary())
            .await
            .map_err(EngineError::InvalidParam)?
            .map_err(EngineError::Storage)
    }

    /// Direct synchronous WAL read for instant balance lookup without Tokio `block_on`.
    pub fn read_balance_sync(
        &self,
        account_id: &str,
        generation: u64,
    ) -> Result<BalanceBreakdown, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        store.balance_summary().map_err(EngineError::Storage)
    }

    /// Direct synchronous WAL read for a small indexed basket page (e.g. `iptnft`) without Tokio `block_on`.
    pub fn read_items_page_sync(
        &self,
        account_id: &str,
        generation: u64,
        basket: &str,
        limit: usize,
    ) -> Result<ItemCardPage, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        store
            .read_items_page(basket, None, limit)
            .map_err(EngineError::Storage)
    }

    /// Direct synchronous WAL read for a cursor-paged basket slice without Tokio `block_on`.
    pub fn read_items_page_cursor_sync(
        &self,
        account_id: &str,
        generation: u64,
        basket: &str,
        cursor: Option<(i64, &str)>,
        limit: usize,
    ) -> Result<ItemCardPage, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        store
            .read_items_page(basket, cursor, limit)
            .map_err(EngineError::Storage)
    }

    /// Direct synchronous WAL read for a cursor-paged Activity slice without Tokio `block_on`.
    pub fn read_activity_page_sync(
        &self,
        account_id: &str,
        generation: u64,
        cursor: Option<(i64, &str)>,
        limit: usize,
    ) -> Result<ActivityPage, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        store
            .read_activity_page(cursor, limit)
            .map_err(EngineError::Storage)
    }

    /// Direct synchronous WAL read for one content-addressed blob without Tokio `block_on`.
    pub fn read_blob_sync(
        &self,
        account_id: &str,
        generation: u64,
        sha256_hex: &str,
    ) -> Result<Option<Vec<u8>>, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        store.get_blob(sha256_hex).map_err(EngineError::Storage)
    }

    /// Direct synchronous WAL read for one content-addressed blob capped at `max_bytes`.
    pub fn read_blob_capped_sync(
        &self,
        account_id: &str,
        generation: u64,
        sha256_hex: &str,
        max_bytes: usize,
    ) -> Result<Option<Vec<u8>>, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        store
            .get_blob_capped(sha256_hex, max_bytes)
            .map_err(EngineError::Storage)
    }

    /// Direct synchronous single-query WAL read for an account's item catalog snapshot.
    pub fn read_items_all_sync(
        &self,
        account_id: &str,
        generation: u64,
        basket: &str,
        max_rows: usize,
    ) -> Result<(Vec<handcash_storage::ItemCardRow>, u64), EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        store
            .read_items_all_for_basket(basket, max_rows)
            .map_err(EngineError::Storage)
    }

    /// Direct synchronous WAL read for BNT/IPT basket UTXOs without nested `block_on`.
    pub fn list_all_bnt_basket_utxos_sync(
        &self,
        account_id: &str,
        generation: u64,
    ) -> Result<Vec<(handcash_storage::UtxoRecord, Option<Vec<u8>>)>, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        store.list_all_bnt_basket_utxos().map_err(EngineError::Storage)
    }

    /// Direct synchronous WAL read for activity tx assets without nested `block_on`.
    pub fn read_activity_tx_assets_sync(
        &self,
        account_id: &str,
        generation: u64,
        txids: &[String],
    ) -> Result<Vec<handcash_storage::ActivityTxAsset>, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        store
            .read_activity_tx_assets(txids)
            .map_err(EngineError::Storage)
    }

    /// Direct synchronous WAL read for transaction lifecycle metadata without nested `block_on`.
    pub fn read_tx_lifecycle_map_sync(
        &self,
        account_id: &str,
        generation: u64,
        txids: &[String],
    ) -> Result<HashMap<String, TxLifecycleMeta>, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        store
            .list_tx_lifecycle_map(txids)
            .map_err(EngineError::Storage)
    }

    /// Lane 1 interactive WAL read: cursor-paged item cards (clamped <= 100 rows, <1 ms).
    pub async fn read_items_page(
        &self,
        account_id: &str,
        generation: u64,
        basket: String,
        cursor: Option<(i64, String)>,
        limit: usize,
    ) -> Result<ItemCardPage, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        self.scheduler
            .run_read(move || {
                let cur = cursor.as_ref().map(|(k, op)| (*k, op.as_str()));
                store.read_items_page(&basket, cur, limit)
            })
            .await
            .map_err(EngineError::InvalidParam)?
            .map_err(EngineError::Storage)
    }

    /// Lane 1 interactive WAL read: cursor-paged Activity feed (clamped <= 100 rows, <1 ms).
    pub async fn read_activity_page(
        &self,
        account_id: &str,
        generation: u64,
        cursor: Option<(i64, String)>,
        limit: usize,
    ) -> Result<ActivityPage, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        self.scheduler
            .run_read(move || {
                let cur = cursor.as_ref().map(|(ts, id)| (*ts, id.as_str()));
                store.read_activity_page(cur, limit)
            })
            .await
            .map_err(EngineError::InvalidParam)?
            .map_err(EngineError::Storage)
    }

    /// Lane 1 interactive WAL read: fetch all `1sat`, `bsv21`, and `bnt` assets
    /// created or spent by a set of activity transaction IDs.
    pub async fn read_activity_tx_assets(
        &self,
        account_id: &str,
        generation: u64,
        txids: Vec<String>,
    ) -> Result<Vec<handcash_storage::ActivityTxAsset>, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        self.scheduler
            .run_read(move || store.read_activity_tx_assets(&txids))
            .await
            .map_err(EngineError::InvalidParam)?
            .map_err(EngineError::Storage)
    }

    /// Lane 1 interactive WAL read: batch-fetch transaction lifecycle and outbox retry metadata.
    pub async fn read_tx_lifecycle_map(
        &self,
        account_id: &str,
        generation: u64,
        txids: Vec<String>,
    ) -> Result<HashMap<String, TxLifecycleMeta>, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        self.scheduler
            .run_read(move || store.list_tx_lifecycle_map(&txids))
            .await
            .map_err(EngineError::InvalidParam)?
            .map_err(EngineError::Storage)
    }

    /// Revert a transaction ONLY when local cryptographic validation proves the transaction
    /// (or an unproven ancestor in its BEEF) is invalid. Strictly refuses to revert any
    /// signed, valid transaction even if a node rejected it, as well as mined, seen, or
    /// double-spent transactions (respecting `no-manual-reclaim-signed-tx`).
    pub async fn revert_invalid_tx_now(
        &self,
        account_id: &str,
        generation: u64,
        txid: &str,
    ) -> Result<RevertInvalidTxResult, EngineError> {
        let needle = txid.trim().to_ascii_lowercase();
        if needle.len() != 64 || !needle.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(RevertInvalidTxResult::Refused {
                txid: needle,
                reason: "Invalid transaction ID.".into(),
            });
        }
        let ctx = self.fenced_context(account_id, generation)?;
        if ctx
            .store
            .find_seen_or_mined_descendant(&needle)
            .ok()
            .flatten()
            .is_some()
        {
            return Ok(RevertInvalidTxResult::Refused {
                txid: needle,
                reason: "Cannot revert: a descendant transaction is already seen or mined on the network.".into(),
            });
        }
        let Some((kind, bytes)) = ctx
            .store
            .get_tx_source_bytes_capped(&needle, crate::send::MAX_SPEND_BEEF_BYTES)
            .map_err(EngineError::Storage)?
        else {
            return Ok(RevertInvalidTxResult::Refused {
                txid: needle,
                reason: "Cannot verify invalidity: signed transaction payload is not stored locally.".into(),
            });
        };
        let mut beef = if kind == "beef" {
            match handcash_bitcoin::beef::Beef::from_bytes(&bytes) {
                Ok(b) => b,
                Err(e) => {
                    let reason = format!("Malformed stored BEEF payload: {e}");
                    let (restored_inputs, quarantined_outputs) = ctx
                        .store
                        .revert_verifiably_invalid_tx(&needle, &reason, now_ms())
                        .map_err(EngineError::Storage)?;
                    ctx.projector.mark_dirty(
                        account_id,
                        generation,
                        DirtySlices {
                            balance: true,
                            items: true,
                            activity: true,
                            sync: true,
                        },
                        ctx.store.balance_summary().ok(),
                    );
                    return Ok(RevertInvalidTxResult::Reverted {
                        txid: needle,
                        reason,
                        restored_inputs,
                        quarantined_outputs,
                    });
                }
            }
        } else {
            let mut b = handcash_bitcoin::beef::Beef::default();
            if let Err(e) = b.merge_raw_tx(&bytes) {
                let reason = format!("Malformed stored raw transaction: {e}");
                let (restored_inputs, quarantined_outputs) = ctx
                    .store
                    .revert_verifiably_invalid_tx(&needle, &reason, now_ms())
                    .map_err(EngineError::Storage)?;
                ctx.projector.mark_dirty(
                    account_id,
                    generation,
                    DirtySlices {
                        balance: true,
                        items: true,
                        activity: true,
                        sync: true,
                    },
                    ctx.store.balance_summary().ok(),
                );
                return Ok(RevertInvalidTxResult::Reverted {
                    txid: needle,
                    reason,
                    restored_inputs,
                    quarantined_outputs,
                });
            }
            b
        };
        beef.link_matching_bumps();
        crate::spend_pipeline::upgrade_beef_from_local_store(
            &ctx.store,
            &mut beef,
            std::slice::from_ref(&needle),
        );
        match crate::spend_pipeline::validate_beef_unproven_txs(
            &ctx.store,
            &beef,
            std::slice::from_ref(&needle),
        ) {
            Ok(()) => Ok(RevertInvalidTxResult::Refused {
                txid: needle,
                reason: "Refused to revert: this transaction is signed and cryptographically valid. Valid signed transactions cannot be reverted even if a node rejected them.".into(),
            }),
            Err(verr) => {
                let reason = verr.to_string();
                let (restored_inputs, quarantined_outputs) = match ctx
                    .store
                    .revert_verifiably_invalid_tx(&needle, &reason, now_ms())
                {
                    Ok(stats) => stats,
                    Err(e) => {
                        return Ok(RevertInvalidTxResult::Refused {
                            txid: needle,
                            reason: e.to_string(),
                        });
                    }
                };
                ctx.projector.mark_dirty(
                    account_id,
                    generation,
                    DirtySlices {
                        balance: true,
                        items: true,
                        activity: true,
                        sync: true,
                    },
                    ctx.store.balance_summary().ok(),
                );
                Ok(RevertInvalidTxResult::Reverted {
                    txid: needle,
                    reason,
                    restored_inputs,
                    quarantined_outputs,
                })
            }
        }
    }

    /// Re-submit an already-signed transaction's original BEEF through the broadcaster
    /// without creating a new transaction. Refuses mined, invalidated, or missing-BEEF rows.
    pub async fn rebroadcast_tx_now(
        &self,
        account_id: &str,
        generation: u64,
        txid: &str,
    ) -> Result<RebroadcastResult, EngineError> {
        let needle = txid.trim().to_ascii_lowercase();
        if needle.len() != 64 || !needle.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(RebroadcastResult::Unavailable {
                txid: needle,
                reason: "Invalid transaction ID.".into(),
            });
        }
        let ctx = self.fenced_context(account_id, generation)?;
        let now = now_ms();
        if ctx
            .store
            .find_seen_or_mined_descendant(&needle)
            .ok()
            .flatten()
            .is_some()
        {
            let _ = ctx.store.mark_tx_seen_with_ancestors(
                &needle,
                Some("SEEN_ON_NETWORK"),
                &[],
                now,
            );
            ctx.projector.mark_dirty(
                account_id,
                generation,
                DirtySlices {
                    balance: true,
                    items: false,
                    activity: true,
                    sync: true,
                },
                ctx.store.balance_summary().ok(),
            );
            return Ok(RebroadcastResult::Unavailable {
                txid: needle,
                reason: "This transaction is already on the network via a descendant transaction.".into(),
            });
        }
        let entry = ctx
            .store
            .requeue_outbox_broadcast_now(&needle, now)
            .map_err(EngineError::Storage)?;
        let Some(entry) = entry else {
            return Ok(RebroadcastResult::Unavailable {
                txid: needle,
                reason: "This transaction cannot be rebroadcast (already mined, invalidated, or signed payload unavailable).".into(),
            });
        };
        let Some(beef_bytes) = ctx
            .store
            .get_blob(&entry.payload_blob_hash)
            .map_err(EngineError::Storage)?
        else {
            return Ok(RebroadcastResult::Unavailable {
                txid: needle,
                reason: "Signed transaction payload is not stored locally.".into(),
            });
        };
        // Pre-flight: if any unproven ancestor embedded in this BEEF is already permanently
        // rejected (e.g. TX_INVALID or invalidated), fail closed immediately instead of
        // letting Arcade's async STORED response falsely report acceptance.
        if let Some((anc_txid, anc_reason)) =
            crate::background::find_permanently_rejected_ancestor(&ctx.store, &beef_bytes)
        {
            let ts = now_ms();
            let _ = ctx.store.mark_tx_blocked_by_rejected_ancestor(
                &needle,
                &anc_txid,
                &anc_reason,
                ts,
            );
            let short = &anc_txid[..anc_txid.len().min(12)];
            let reason = format!("Blocked by rejected ancestor {short}: {anc_reason}");
            ctx.projector.mark_dirty(
                account_id,
                generation,
                DirtySlices {
                    balance: true,
                    items: false,
                    activity: true,
                    sync: true,
                },
                ctx.store.balance_summary().ok(),
            );
            return Ok(RebroadcastResult::Rejected {
                txid: needle,
                reason,
                conflict_txid: None,
            });
        }
        let prev_failure = ctx.store.get_tx_failure_reason(&needle).ok().flatten();
        let prefer_fallback = prev_failure
            .as_deref()
            .is_some_and(handcash_net::is_transient_arcade_reason);
        let (mut verdict, rejected_anc) = if prefer_fallback {
            match ctx.broadcaster.post_beef_fallback(&beef_bytes).await {
                v @ BroadcastVerdict::Accepted { .. } => (v, None),
                _ => ctx.broadcaster.post_beef_chain(&beef_bytes).await,
            }
        } else {
            ctx.broadcaster.post_beef_chain(&beef_bytes).await
        };
        if let Some((anc_txid, BroadcastVerdict::ProvenRejected {
            reason: anc_reason,
            conflict_txid,
            conflict_outpoints,
            ..
        })) = rejected_anc
        {
            let ts = now_ms();
            let _ = ctx.store.mark_tx_rejected_with_conflicts(
                &anc_txid,
                "proven_rejected",
                &anc_reason,
                conflict_txid.as_deref(),
                &conflict_outpoints,
                ts,
            );
            let _ = ctx.store.mark_tx_blocked_by_rejected_ancestor(
                &needle,
                &anc_txid,
                &anc_reason,
                ts,
            );
            let short = &anc_txid[..anc_txid.len().min(12)];
            ctx.projector.mark_dirty(
                account_id,
                generation,
                DirtySlices {
                    balance: true,
                    items: false,
                    activity: true,
                    sync: true,
                },
                ctx.store.balance_summary().ok(),
            );
            return Ok(RebroadcastResult::Rejected {
                txid: needle,
                reason: format!("Blocked by rejected ancestor {short}: {anc_reason}"),
                conflict_txid: None,
            });
        }
        // Arcade V2 POST /tx is asynchronous (HTTP 200 STORED/RECEIVED before validation).
        // Pause briefly and poll GET /tx/{txid} once so immediate async rejections
        // (e.g. parent rejected / TX_INVALID) are surfaced truthfully instead of toasting
        // a false "Broadcast accepted".
        let mut seen_arc_status: Option<String> = None;
        if matches!(&verdict, BroadcastVerdict::Accepted { provider, .. } if provider == "arcade") {
            tokio::time::sleep(std::time::Duration::from_millis(450)).await;
            match ctx.broadcaster.fetch_arcade_tx_status(&needle).await {
                handcash_net::ArcadeTxQueryStatus::SeenOnNetwork { status } => {
                    seen_arc_status = Some(status);
                }
                handcash_net::ArcadeTxQueryStatus::Rejected {
                    reason,
                    conflict_txid,
                    conflict_outpoints,
                    ..
                } => {
                    verdict = BroadcastVerdict::ProvenRejected {
                        provider: "arcade".into(),
                        status_code: 460,
                        reason,
                        conflict_txid,
                        conflict_outpoints,
                    };
                }
                handcash_net::ArcadeTxQueryStatus::PendingRetry { reason, .. } => {
                    verdict = match ctx.broadcaster.post_beef_fallback(&beef_bytes).await {
                        v @ BroadcastVerdict::Accepted { .. } => v,
                        _ => BroadcastVerdict::Retryable { reason },
                    };
                }
                _ => {}
            }
        }
        let ts = now_ms();
        let result = match verdict {
            BroadcastVerdict::Accepted { provider, .. } => {
                let _ = ctx.store.mark_outbox_delivered(&entry.id, ts);
                if let Some(ref seen_st) = seen_arc_status {
                    let _ = ctx.store.mark_tx_seen_with_ancestors(&needle, Some(seen_st), &[], ts);
                    let _ = ctx.store.enqueue_proof_request(&needle, ts);
                } else {
                    let arc_tag = if provider == "arcade" { "STORED" } else { "ANNOUNCED_TO_NETWORK" };
                    let _ = ctx.store.mark_tx_broadcast_accepted(&needle, Some(arc_tag), ts);
                }
                RebroadcastResult::Accepted {
                    txid: needle.clone(),
                    provider,
                }
            }
            BroadcastVerdict::ProvenRejected { reason, conflict_txid, conflict_outpoints, .. } => {
                let _ = ctx.store.mark_tx_rejected_with_conflicts(
                    &needle,
                    "proven_rejected",
                    &reason,
                    conflict_txid.as_deref(),
                    &conflict_outpoints,
                    ts,
                );
                RebroadcastResult::Rejected {
                    txid: needle.clone(),
                    reason,
                    conflict_txid,
                }
            }
            BroadcastVerdict::Retryable { reason } => {
                let next_attempts = entry.attempts.saturating_add(1);
                let backoff_ms = 15_000i64 * (1i64 << entry.attempts.min(5));
                let next_retry_at_ms = ts + backoff_ms;
                let _ = ctx.store.update_tx_status_with_arc(&needle, "queued", Some("PENDING_RETRY"), ts);
                let _ = ctx
                    .store
                    .bump_outbox_retry_with_error(&entry.id, next_retry_at_ms, &reason, ts);
                RebroadcastResult::Queued {
                    txid: needle.clone(),
                    attempts: next_attempts,
                    next_retry_at_ms,
                    last_error: Some(reason),
                }
            }
        };
        let balance_changed = matches!(result, RebroadcastResult::Rejected { .. } | RebroadcastResult::Accepted { .. });
        ctx.projector.mark_dirty(
            account_id,
            generation,
            DirtySlices {
                balance: balance_changed,
                items: false,
                activity: true,
                sync: true,
            },
            ctx.store.balance_summary().ok(),
        );
        Ok(result)
    }

    /// Remove a single clearable failed/invalidated/abandoned activity row.
    pub async fn delete_clearable_activity_row(
        &self,
        account_id: &str,
        generation: u64,
        activity_id: &str,
    ) -> Result<bool, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        let id_owned = activity_id.to_string();
        let deleted = self
            .scheduler
            .run_maintenance_blocking(move || store.delete_clearable_activity_row(&id_owned))
            .await
            .map_err(EngineError::InvalidParam)?
            .map_err(EngineError::Storage)?;
        if deleted {
            self.projector.mark_dirty(
                account_id,
                generation,
                DirtySlices {
                    balance: false,
                    items: false,
                    activity: true,
                    sync: false,
                },
                None,
            );
        }
        Ok(deleted)
    }

    /// Lane 1 interactive WAL read: fetch one content-addressed blob (e.g. item art or chat file) by SHA-256 hex.
    pub async fn read_blob(
        &self,
        account_id: &str,
        generation: u64,
        sha256_hex: String,
    ) -> Result<Option<Vec<u8>>, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        self.scheduler
            .run_read(move || store.get_blob(&sha256_hex))
            .await
            .map_err(EngineError::InvalidParam)?
            .map_err(EngineError::Storage)
    }

    /// Store an arbitrary content-addressed blob (e.g. chat attachment, item art, BEEF) in
    /// the active account's SQLite cold blob store and return its lowercase SHA-256 hex key.
    pub async fn write_blob(
        &self,
        account_id: &str,
        generation: u64,
        kind: String,
        data: Vec<u8>,
    ) -> Result<String, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        let now = now_ms();
        self.scheduler
            .run_maintenance_blocking(move || store.put_blob(&kind, &data, now))
            .await
            .map_err(EngineError::InvalidParam)?
            .map_err(EngineError::Storage)
    }

    /// List all active UTXOs in `basket` along with optional locking script bytes (for BRC-100 `listOutputs`).
    pub async fn list_utxos_by_basket(
        &self,
        account_id: &str,
        generation: u64,
        basket: String,
    ) -> Result<Vec<(handcash_storage::UtxoRecord, Option<Vec<u8>>)>, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        self.scheduler
            .run_read(move || store.list_utxos_by_basket(&basket))
            .await
            .map_err(EngineError::InvalidParam)?
            .map_err(EngineError::Storage)
    }

    /// List all UTXOs (including spent deploy outputs) in BNT/IPT baskets with locking scripts.
    pub async fn list_all_bnt_basket_utxos(
        &self,
        account_id: &str,
        generation: u64,
    ) -> Result<Vec<(handcash_storage::UtxoRecord, Option<Vec<u8>>)>, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        self.scheduler
            .run_read(move || store.list_all_bnt_basket_utxos())
            .await
            .map_err(EngineError::InvalidParam)?
            .map_err(EngineError::Storage)
    }

    /// Persist a transaction BEEF or raw tx blob in SQLite (used by BRC-100 `internalizeAction`).
    pub async fn upsert_tx_blob(
        &self,
        account_id: &str,
        generation: u64,
        txid: String,
        kind: String,
        bytes: Vec<u8>,
    ) -> Result<String, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        let now = now_ms();
        self.scheduler
            .run_maintenance_blocking(move || store.upsert_tx_blob(&txid, &kind, &bytes, now))
            .await
            .map_err(EngineError::InvalidParam)?
            .map_err(EngineError::Storage)
    }

    /// Read the locally stored Atomic BEEF bytes for a transaction, if present.
    pub async fn read_tx_beef(
        &self,
        account_id: &str,
        generation: u64,
        txid: &str,
    ) -> Result<Option<Vec<u8>>, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        let txid = txid.trim().to_ascii_lowercase();
        let found = self
            .scheduler
            .run_read(move || store.get_tx_source_bytes(&txid))
            .await
            .map_err(EngineError::InvalidParam)?
            .map_err(EngineError::Storage)?;
        Ok(found.and_then(|(kind, bytes)| (kind == "beef" && !bytes.is_empty()).then_some(bytes)))
    }

    /// Compact an internalized AtomicBEEF against locally stored BUMPs before persisting it,
    /// and enqueue a background proof request if the subject tx is still unconfirmed so Lane 2
    /// settles its BUMP once mined (preventing bounce/receive ancestry snowballing).
    pub async fn compact_and_store_internalized_beef(
        &self,
        account_id: &str,
        generation: u64,
        txid: String,
        tx_bytes: Vec<u8>,
    ) -> Result<String, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        let now = now_ms();
        self.scheduler
            .run_maintenance_blocking(move || {
                let (compact_bytes, is_proven) =
                    match handcash_bitcoin::beef::Beef::from_bytes(&tx_bytes) {
                        Ok(mut beef) => {
                            beef.link_matching_bumps();
                            crate::spend_pipeline::upgrade_beef_from_local_store(
                                &store,
                                &mut beef,
                                std::slice::from_ref(&txid),
                            );
                            let proven = crate::spend_pipeline::verify_beef_spv_in_store(
                                &store,
                                &beef,
                                Some(&txid),
                                handcash_bitcoin::Network::Mainnet,
                                HashMap::new(),
                            )
                            .or_else(|_| {
                                crate::spend_pipeline::verify_beef_spv_in_store(
                                    &store,
                                    &beef,
                                    Some(&txid),
                                    handcash_bitcoin::Network::Testnet,
                                    HashMap::new(),
                                )
                            })
                            .is_ok_and(|v| v.mined_block_height.is_some());
                            let compact = beef
                                .to_atomic_bytes(&txid)
                                .unwrap_or_else(|_| tx_bytes.clone());
                            (compact, proven)
                        }
                        Err(_) => (tx_bytes, false),
                    };
                let hash = store.upsert_tx_blob(&txid, "beef", &compact_bytes, now)?;
                if !is_proven {
                    let _ = store.enqueue_proof_request(&txid, now);
                }
                Ok(hash)
            })
            .await
            .map_err(EngineError::InvalidParam)?
            .map_err(EngineError::Storage)
    }

    /// Return true if any spendable/unconfirmed funding UTXO lacks `derivation_json`.
    pub fn has_unkeyed_funding_utxos(&self, account_id: &str, generation: u64) -> Result<bool, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        store.has_unkeyed_funding_utxos().map_err(EngineError::Storage)
    }

    /// Backfill missing `derivation_json` on existing UTXOs (e.g. from legacy `ToolboxDb`).
    pub async fn backfill_utxo_derivations(
        &self,
        account_id: &str,
        generation: u64,
        entries: Vec<(String, String)>,
    ) -> Result<usize, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        let now = now_ms();
        self.scheduler
            .run_maintenance_blocking(move || store.backfill_utxo_derivations(&entries, now))
            .await
            .map_err(EngineError::InvalidParam)?
            .map_err(EngineError::Storage)
    }

    /// Validate an incoming AtomicBEEF payload through the unified `verify_beef_spv` gate
    /// before crediting any outputs as spendable (`HC-S03-01`, `HC-S12-02`, `HC-S12-04`).
    ///
    /// Enforces strict AtomicBEEF subject binding (never `HashMap` iteration order),
    /// complete ancestry (no missing bodies or `txid_only` stubs), full BUMP Merkle-root
    /// verification against verified headers, BIP-143 `SIGHASH_FORKID` P2PKH verification,
    /// value conservation, and rejected-ancestor checks.
    pub fn validate_incoming_beef(
        &self,
        account_id: &str,
        generation: u64,
        beef_bytes: &[u8],
    ) -> Result<String, EngineError> {
        let ctx = self.fenced_context(account_id, generation)?;
        let mut beef = handcash_bitcoin::beef::Beef::from_bytes(beef_bytes)
            .map_err(|e| EngineError::InvalidParam(format!("Invalid BEEF: {e}")))?;
        beef.link_matching_bumps();
        let txid = beef.atomic_txid.clone().ok_or_else(|| {
            EngineError::InvalidParam(
                "Non-atomic BEEF rejected: AtomicBEEF subject txid is required".into(),
            )
        })?;
        crate::spend_pipeline::upgrade_beef_from_local_store(
            &ctx.store,
            &mut beef,
            std::slice::from_ref(&txid),
        );
        let network = ctx.headers.network();
        let local_chain = crate::spend_pipeline::StoreHeaderChain::new(&ctx.store, network);
        let mut missing_heights: Vec<u64> = Vec::new();
        for bump in &beef.bumps {
            if !missing_heights.contains(&bump.block_height)
                && handcash_bitcoin::HeaderChainView::verified_header(
                    &local_chain,
                    bump.block_height,
                )
                .is_none()
            {
                missing_heights.push(bump.block_height);
            }
        }
        let mut fetched_headers = HashMap::new();
        if !missing_heights.is_empty() {
            let ctx_clone = ctx.clone();
            fetched_headers = self.block_on(async move {
                let mut map = HashMap::new();
                for h in missing_heights {
                    if let Some(hdr) = load_or_fetch_verified_header(&ctx_clone, h).await {
                        map.insert(h, hdr);
                    }
                }
                map
            });
        }
        let verified = crate::spend_pipeline::verify_beef_spv_in_store(
            &ctx.store,
            &beef,
            Some(&txid),
            network,
            fetched_headers,
        )
        .map_err(|e| EngineError::InvalidParam(e.to_string()))?;
        Ok(verified.subject_txid)
    }

    /// Verify a BUMP/MerklePath hex against anchored PoW block headers (`StoreHeaderChain` +
    /// verified header fetch). Used by BRC-253 §11.6 IPT release verification so callers can
    /// never forge an unmined release via a boolean flag.
    pub fn verify_tx_merkle_path_hex(
        &self,
        account_id: &str,
        generation: u64,
        txid: &str,
        merkle_path_hex: &str,
    ) -> Result<u64, EngineError> {
        let ctx = self.fenced_context(account_id, generation)?;
        let raw = handcash_primitives::encoding::decode_hex(merkle_path_hex.trim())
            .map_err(|e| EngineError::InvalidParam(format!("Invalid BUMP hex: {e}")))?;
        let bump = handcash_bitcoin::bump::Bump::from_bytes(&raw)
            .map_err(|e| EngineError::InvalidParam(format!("Invalid BUMP bytes: {e}")))?;
        if bump.block_height == 0 {
            return Err(EngineError::InvalidParam("BUMP block_height must be > 0".into()));
        }
        let computed_root = bump
            .compute_merkle_root(txid.trim())
            .map_err(|e| EngineError::InvalidParam(format!("BUMP merkle root calculation failed: {e}")))?;
        let network = ctx.headers.network();
        let local_chain = crate::spend_pipeline::StoreHeaderChain::new(&ctx.store, network);
        let header = handcash_bitcoin::HeaderChainView::verified_header(&local_chain, bump.block_height)
            .or_else(|| {
                let ctx_clone = ctx.clone();
                let height = bump.block_height;
                self.block_on(async move { load_or_fetch_verified_header(&ctx_clone, height).await })
            })
            .ok_or_else(|| {
                EngineError::InvalidParam(format!(
                    "Verified block header at height {} is unavailable",
                    bump.block_height
                ))
            })?;
        if !header.merkle_root.eq_ignore_ascii_case(&computed_root) {
            return Err(EngineError::InvalidParam(format!(
                "BUMP merkle root mismatch at height {}",
                bump.block_height
            )));
        }
        Ok(bump.block_height)
    }

    /// Check whether `txid` already has a verified mined BUMP stored locally in SQLite.
    pub fn verify_tx_mined_in_store(
        &self,
        account_id: &str,
        generation: u64,
        txid: &str,
    ) -> Result<Option<u64>, EngineError> {
        let ctx = self.fenced_context(account_id, generation)?;
        let norm = txid.trim().to_ascii_lowercase();
        let Some((kind, bytes)) = ctx.store.get_tx_source_bytes(&norm)? else {
            return Ok(None);
        };
        if kind != "beef" {
            return Ok(None);
        }
        let beef = handcash_bitcoin::beef::Beef::from_bytes(&bytes)
            .map_err(|e| EngineError::InvalidParam(format!("Stored BEEF parse failed: {e}")))?;
        let Some(tx_entry) = beef.txs.get(&norm) else {
            return Ok(None);
        };
        let Some(bump_idx) = tx_entry.bump_index else {
            return Ok(None);
        };
        let Some(bump) = beef.bumps.get(bump_idx) else {
            return Ok(None);
        };
        let bump_hex = handcash_primitives::encoding::encode_hex(&bump.to_bytes());
        self.verify_tx_merkle_path_hex(account_id, generation, &norm, &bump_hex).map(Some)
    }

    /// Validate an incoming raw transaction before crediting any outputs as spendable (`HC-S12-03`).
    ///
    /// Requires complete parent verification (hydrating missing parents locally or from network),
    /// full unified `verify_beef_spv` verification (including strict BIP-143 `SIGHASH_FORKID`
    /// P2PKH signatures and value conservation), AND verified confirmation or accepted broadcast
    /// before crediting.
    pub fn validate_incoming_raw_tx(
        &self,
        account_id: &str,
        generation: u64,
        raw_bytes: &[u8],
    ) -> Result<String, EngineError> {
        let ctx = self.fenced_context(account_id, generation)?;
        let tx = handcash_bitcoin::tx::Transaction::from_bytes(raw_bytes)
            .map_err(|e| EngineError::InvalidParam(format!("Invalid raw transaction: {e}")))?;
        let txid = tx
            .txid_hex()
            .map_err(|e| EngineError::InvalidParam(format!("txid calculation failed: {e}")))?;
        let mut beef = handcash_bitcoin::beef::Beef::default();
        beef.merge_raw_tx(raw_bytes)
            .map_err(|e| EngineError::InvalidParam(format!("Invalid raw transaction: {e}")))?;
        crate::spend_pipeline::upgrade_beef_from_local_store(
            &ctx.store,
            &mut beef,
            std::slice::from_ref(&txid),
        );

        // Hydrate any missing parent transactions before SPV verification.
        let (_unproven, missing_parents) =
            beef.closure_unproven_and_missing(std::slice::from_ref(&txid));
        if !missing_parents.is_empty() {
            let ctx_clone = ctx.clone();
            let (fetched, _still_missing) = self
                .block_on(async move { ctx_clone.fetcher.fetch_batch(&missing_parents, true).await });
            let ts = now_ms();
            for (pid, src) in fetched {
                let kind_label = match src.kind {
                    TxSourceKind::Beef => "beef",
                    TxSourceKind::RawTx => "raw_tx",
                };
                let _ = ctx.store.upsert_tx_blob(&pid, kind_label, &src.bytes, ts);
                match src.kind {
                    TxSourceKind::Beef => {
                        if let Ok(parsed) = Beef::from_bytes(&src.bytes) {
                            beef.merge_beef(parsed);
                        }
                    }
                    TxSourceKind::RawTx => {
                        let _ = beef.merge_raw_tx(&src.bytes);
                    }
                }
            }
            beef.link_matching_bumps();
            crate::spend_pipeline::upgrade_beef_from_local_store(
                &ctx.store,
                &mut beef,
                std::slice::from_ref(&txid),
            );
        }

        // Resolve verified headers for all BUMPs in the hydrated ancestry.
        let network = ctx.headers.network();
        let local_chain = crate::spend_pipeline::StoreHeaderChain::new(&ctx.store, network);
        let mut missing_heights: Vec<u64> = Vec::new();
        for bump in &beef.bumps {
            if !missing_heights.contains(&bump.block_height)
                && handcash_bitcoin::HeaderChainView::verified_header(
                    &local_chain,
                    bump.block_height,
                )
                .is_none()
            {
                missing_heights.push(bump.block_height);
            }
        }
        let mut fetched_headers = HashMap::new();
        if !missing_heights.is_empty() {
            let ctx_clone = ctx.clone();
            fetched_headers = self.block_on(async move {
                let mut map = HashMap::new();
                for h in missing_heights {
                    if let Some(hdr) = load_or_fetch_verified_header(&ctx_clone, h).await {
                        map.insert(h, hdr);
                    }
                }
                map
            });
        }

        let verified = crate::spend_pipeline::verify_beef_spv_in_store(
            &ctx.store,
            &beef,
            Some(&txid),
            network,
            fetched_headers,
        )
        .map_err(|e| EngineError::InvalidParam(e.to_string()))?;

        // Unless already mined or accepted on the network, broadcast BEFORE crediting.
        let already_accepted = verified.mined_block_height.is_some()
            || ctx
                .store
                .list_tx_statuses_and_reasons(std::slice::from_ref(&txid))
                .ok()
                .and_then(|m| m.get(&txid).map(|(s, _)| s.to_ascii_lowercase()))
                .is_some_and(|s| matches!(s.as_str(), "accepted" | "seen" | "mined"));
        if !already_accepted {
            let atomic_bytes = beef.to_atomic_bytes(&txid).map_err(|e| {
                EngineError::InvalidParam(format!(
                    "Failed to build AtomicBEEF for raw tx broadcast: {e}"
                ))
            })?;
            let ctx_clone = ctx.clone();
            let (verdict, _) = self.block_on(async move {
                ctx_clone.broadcaster.post_beef_chain(&atomic_bytes).await
            });
            match verdict {
                BroadcastVerdict::Accepted { .. } => {
                    let _ = ctx.store.update_tx_status_with_arc(
                        &txid,
                        "accepted",
                        Some("STORED"),
                        now_ms(),
                    );
                }
                BroadcastVerdict::ProvenRejected { reason, .. } => {
                    return Err(EngineError::InvalidParam(format!(
                        "Raw transaction rejected by broadcast: {reason}"
                    )));
                }
                BroadcastVerdict::Retryable { reason } => {
                    return Err(EngineError::InvalidParam(format!(
                        "Raw transaction could not be broadcast-verified before credit: {reason}"
                    )));
                }
            }
        }
        Ok(txid)
    }

    /// Persist an incoming or newly created UTXO (optionally storing its locking script blob)
    /// and mark balance/items projections dirty.
    pub async fn upsert_utxo_with_script(
        &self,
        account_id: &str,
        generation: u64,
        mut rec: handcash_storage::UtxoRecord,
        script_bytes: Option<Vec<u8>>,
    ) -> Result<(), EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        let is_change = rec.is_change;
        let is_item_basket = matches!(
            rec.basket.as_str(),
            "1sat" | "bntft" | "bntnft" | "iptft" | "iptnft" | "bsv21" | "bnt"
        );
        let now = now_ms();
        let store_for_dirty = Arc::clone(&store);
        self.scheduler
            .run_maintenance_blocking(move || {
                if let Some(script) = script_bytes {
                    if !script.is_empty() {
                        let hash = store.put_blob("script", &script, now)?;
                        rec.script_blob_hash = Some(hash);
                    }
                }
                store.upsert_utxo(&rec, now)
            })
            .await
            .map_err(EngineError::InvalidParam)?
            .map_err(EngineError::Storage)?;
        self.projector.mark_dirty(
            account_id,
            generation,
            crate::projector::DirtySlices {
                balance: is_change,
                items: is_item_basket,
                activity: true,
                sync: false,
            },
            store_for_dirty.balance_summary().ok(),
        );
        Ok(())
    }

    /// Persist an item card (optionally storing its art blob) and mark the items projection dirty.
    pub async fn upsert_item_with_art(
        &self,
        account_id: &str,
        generation: u64,
        mut item: handcash_storage::ItemCardRow,
        art_bytes: Option<Vec<u8>>,
    ) -> Result<(), EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        let now = now_ms();
        self.scheduler
            .run_maintenance_blocking(move || {
                if let Some(art) = art_bytes {
                    if !art.is_empty() {
                        let hash = store.put_blob("art", &art, now)?;
                        item.art_blob_hash = Some(hash);
                    }
                }
                store.upsert_item(&item, now)
            })
            .await
            .map_err(EngineError::InvalidParam)?
            .map_err(EngineError::Storage)?;
        self.projector.mark_dirty(
            account_id,
            generation,
            crate::projector::DirtySlices {
                balance: false,
                items: true,
                activity: true,
                sync: false,
            },
            None,
        );
        Ok(())
    }

    /// Export the account's SQLite WAL store as a canonical BRC-38 JSON document (no null fields).
    pub async fn export_brc38(
        &self,
        account_id: &str,
        generation: u64,
    ) -> Result<String, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        let now = now_ms();
        self.scheduler
            .run_maintenance_blocking(move || handcash_storage::export_brc38_json(&store, now))
            .await
            .map_err(EngineError::InvalidParam)?
            .map_err(EngineError::Storage)
    }

    /// Non-destructive bootstrap import of a BRC-38 JSON document into SQLite WAL.
    pub async fn import_brc38(
        &self,
        account_id: &str,
        generation: u64,
        json: String,
    ) -> Result<Brc38ImportStats, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        let now_ms = now_ms();
        let (stats, balance) = self
            .scheduler
            .run_maintenance_blocking(
                move || -> Result<(Brc38ImportStats, BalanceBreakdown), StorageError> {
                    let stats = import_brc38_json(&store, &json, now_ms)?;
                    let balance = store.balance_summary()?;
                    Ok((stats, balance))
                },
            )
            .await
            .map_err(EngineError::InvalidParam)?
            .map_err(EngineError::Storage)?;

        if self.fenced_store(account_id, generation).is_ok() {
            self.projector
                .mark_dirty(account_id, generation, DirtySlices::all(), Some(balance));
        }
        Ok(stats)
    }

    /// Lane 3 native Rust BRC-39 encryption (128 MiB / 7-pass Argon2id + AES-256-GCM).
    pub async fn encrypt_brc39_async(
        &self,
        json: String,
        password: String,
    ) -> Result<Vec<u8>, EngineError> {
        self.scheduler
            .run_maintenance_blocking(move || encrypt_brc39(&json, &password))
            .await
            .map_err(EngineError::Brc39)?
            .map_err(|e| EngineError::Brc39(e.to_string()))
    }

    /// Lane 3 native Rust BRC-39 decryption.
    pub async fn decrypt_brc39_async(
        &self,
        bytes: Vec<u8>,
        password: String,
    ) -> Result<String, EngineError> {
        self.scheduler
            .run_maintenance_blocking(move || decrypt_brc39(&bytes, &password))
            .await
            .map_err(EngineError::Brc39)?
            .map_err(|e| EngineError::Brc39(e.to_string()))
    }

    /// Fetch raw transaction bytes directly from non-GorillaPool chain providers
    /// (Bitails -> WhatsOnChain) without requiring a local account SQLite store.
    pub async fn fetch_raw_tx_direct(
        &self,
        chain: &str,
        txid: &str,
    ) -> Result<Option<Vec<u8>>, EngineError> {
        let key = txid.trim().to_ascii_lowercase();
        if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(None);
        }
        let fetcher = self.fetcher.with_testnet(chain != "main");
        match fetcher.fetch_raw_tx_direct(&key).await {
            Ok(src) => Ok(Some(src.bytes)),
            Err(_) => Ok(None),
        }
    }

    /// Hydrate a single transaction's bytes from local SQLite cold blobs first, falling back
    /// to non-GorillaPool raw tx providers (Bitails -> WhatsOnChain) and caching in SQLite.
    pub async fn hydrate_tx_bytes_direct(
        &self,
        account_id: &str,
        generation: u64,
        txid: &str,
    ) -> Result<Option<(String, Vec<u8>)>, EngineError> {
        let key = txid.trim().to_ascii_lowercase();
        if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(None);
        }
        let store = self.fenced_store(account_id, generation)?;
        let store_read = store.clone();
        let key_read = key.clone();
        let local = tokio::task::spawn_blocking(move || {
            // Prefer raw_tx first (single tx, never an oversized ancestor BEEF) and cap BEEF fallback
            // so a 100+ MB BEEF blob cannot spike RSS during art/metadata prefetch.
            if let Some(raw) = store_read.get_tx_raw_bytes(&key_read)? {
                return Ok(Some(("raw_tx".to_string(), raw)));
            }
            store_read.get_tx_source_bytes_capped(&key_read, crate::send::MAX_SPEND_BEEF_BYTES)
        })
        .await
        .map_err(|e| EngineError::InvalidParam(format!("hydrate read join error: {e}")))??;
        if let Some((kind, bytes)) = local {
            return Ok(Some((kind, bytes)));
        }
        match self.fetcher.fetch_raw_tx_direct(&key).await {
            Ok(src) => {
                let store_write = store.clone();
                let key_write = key.clone();
                let bytes_write = src.bytes.clone();
                let ts = now_ms();
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = store_write.upsert_tx_blob(&key_write, "raw_tx", &bytes_write, ts);
                })
                .await;
                Ok(Some(("raw_tx".into(), src.bytes)))
            }
            Err(_) => Ok(None),
        }
    }

    /// Persist extracted inscription artwork bytes onto an existing item row in SQLite.
    pub async fn attach_item_art_blob(
        &self,
        account_id: &str,
        generation: u64,
        outpoint: String,
        content_type: String,
        art_bytes: Vec<u8>,
    ) -> Result<bool, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        let now = now_ms();
        let changed = self
            .scheduler
            .run_maintenance_blocking(move || {
                store.attach_item_art_blob(&outpoint, &content_type, &art_bytes, now)
            })
            .await
            .map_err(EngineError::InvalidParam)?
            .map_err(EngineError::Storage)?;
        if changed {
            self.projector.mark_dirty(
                account_id,
                generation,
                crate::projector::DirtySlices {
                    balance: false,
                    items: true,
                    activity: false,
                    sync: false,
                },
                None,
            );
        }
        Ok(changed)
    }

    /// Hydrate source tx bytes for a spend/burn: SQLite cold blobs first, then rate-limited ChainFetcher.
    pub async fn hydrate_input_txids(
        &self,
        account_id: &str,
        generation: u64,
        txids: Vec<String>,
        allow_raw: bool,
    ) -> Result<HydratedSourcesResult, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        let mut found = HashMap::new();
        let mut missing = Vec::new();

        for raw_txid in txids {
            let key = raw_txid.trim().to_ascii_lowercase();
            if key.len() != 64 || found.contains_key(&key) {
                continue;
            }
            if let Some((kind, bytes)) = store.get_tx_source_bytes(&key)? {
                found.insert(
                    key,
                    HydratedSourceEntry {
                        kind,
                        bytes_base64: BASE64.encode(&bytes),
                        from_cache: true,
                    },
                );
            } else {
                missing.push(key);
            }
        }

        if !missing.is_empty() {
            let (fetched, still_missing) = self.fetcher.fetch_batch(&missing, allow_raw).await;
            let ts = now_ms();
            for (txid, src) in fetched {
                let kind_str = match src.kind {
                    TxSourceKind::Beef => "beef",
                    TxSourceKind::RawTx => "raw_tx",
                };
                let _ = store.upsert_tx_blob(&txid, kind_str, &src.bytes, ts);
                found.insert(
                    txid,
                    HydratedSourceEntry {
                        kind: kind_str.into(),
                        bytes_base64: BASE64.encode(&src.bytes),
                        from_cache: false,
                    },
                );
            }
            missing = still_missing;
        }

        Ok(HydratedSourcesResult { found, missing })
    }

    /// Phase 2: Parse and cryptographically SPV-verify a BEEF/AtomicBEEF payload off the UI thread.
    pub async fn verify_beef_spv(
        &self,
        account_id: &str,
        generation: u64,
        beef_bytes: Vec<u8>,
        subject_txid: Option<String>,
    ) -> Result<BeefVerifyResult, EngineError> {
        let ctx = self.fenced_context(account_id, generation)?;
        let mut beef = match Beef::from_bytes(&beef_bytes) {
            Ok(b) => b,
            Err(e) => {
                return Ok(BeefVerifyResult {
                    valid: false,
                    subject_txid,
                    tx_count: 0,
                    bump_count: 0,
                    error: Some(e.to_string()),
                });
            }
        };
        beef.link_matching_bumps();

        let explicit_subj = subject_txid.filter(|s| !s.trim().is_empty());
        let tx_count = beef.txs.len();
        let bump_count = beef.bumps.len();

        // Pre-fetch & PoW-verify every block height referenced by BUMPs inside this BEEF.
        let mut header_map = HashMap::new();
        for bump in &beef.bumps {
            if let std::collections::hash_map::Entry::Vacant(entry) =
                header_map.entry(bump.block_height)
            {
                if let Some(h) = load_or_fetch_verified_header(&ctx, bump.block_height).await {
                    entry.insert(h);
                }
            }
        }

        match crate::spend_pipeline::verify_beef_spv_in_store(
            &ctx.store,
            &beef,
            explicit_subj.as_deref(),
            ctx.headers.network(),
            header_map,
        ) {
            Ok(verified) => Ok(BeefVerifyResult {
                valid: true,
                subject_txid: Some(verified.subject_txid),
                tx_count,
                bump_count,
                error: None,
            }),
            Err(e) => Ok(BeefVerifyResult {
                valid: false,
                subject_txid: explicit_subj.or_else(|| beef.atomic_txid.clone()),
                tx_count,
                bump_count,
                error: Some(e.to_string()),
            }),
        }
    }

    /// Cryptographically SPV-verify a BEEF/AtomicBEEF payload for `subject_txid` using the
    /// active account's anchored header store and cross-source PoW header fetcher (`HC-S23-01`).
    ///
    /// When `allow_network_upgrade` is `true` and the subject is not yet mined in the supplied
    /// BEEF, attempts to upgrade with a mined BEEF from local store or `ChainFetcher` before
    /// running the unified [`crate::spend_pipeline::verify_beef_spv_in_store`] gate.
    /// Returns `(verified, verified_block_time_secs)`.
    pub async fn verify_beef_spv_for_active(
        &self,
        beef_bytes: Vec<u8>,
        subject_txid: &str,
        allow_network_upgrade: bool,
    ) -> Result<(handcash_bitcoin::VerifiedBeef, Option<u64>), EngineError> {
        let (account_id, generation) = {
            let guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
            let active = guard.as_ref().ok_or(EngineError::NoActiveAccount)?;
            (active.account_id.clone(), active.generation)
        };
        let ctx = self.fenced_context(&account_id, generation)?;
        let norm = subject_txid.trim().to_ascii_lowercase();
        if norm.len() != 64 || !norm.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(EngineError::InvalidParam(format!("invalid subject txid: {subject_txid}")));
        }
        let mut beef = Beef::from_bytes(&beef_bytes)
            .map_err(|e| EngineError::InvalidParam(format!("invalid BEEF: {e}")))?;
        beef.link_matching_bumps();

        if !beef.has_matching_bump(&norm) {
            crate::spend_pipeline::upgrade_beef_from_local_store(
                &ctx.store,
                &mut beef,
                std::slice::from_ref(&norm),
            );
            if allow_network_upgrade && !beef.has_matching_bump(&norm) {
                let (fetched, _missing) = ctx.fetcher.fetch_batch(std::slice::from_ref(&norm), false).await;
                if let Some(src) = fetched.get(&norm) {
                    if src.kind == TxSourceKind::Beef {
                        if let Ok(mut mined) = Beef::from_bytes(&src.bytes) {
                            mined.link_matching_bumps();
                            if mined.has_matching_bump(&norm) {
                                beef.merge_beef(mined);
                            }
                        }
                    }
                }
            }
        }

        let mut header_map = HashMap::new();
        for bump in &beef.bumps {
            if let std::collections::hash_map::Entry::Vacant(entry) =
                header_map.entry(bump.block_height)
            {
                if let Some(h) = load_or_fetch_verified_header(&ctx, bump.block_height).await {
                    entry.insert(h);
                }
            }
        }

        let network = ctx.headers.network();
        let verified = crate::spend_pipeline::verify_beef_spv_in_store(
            &ctx.store,
            &beef,
            Some(&norm),
            network,
            header_map.clone(),
        )
        .map_err(|e| EngineError::InvalidParam(e.to_string()))?;

        let block_time = verified.mined_block_height.and_then(|height| {
            header_map
                .get(&height)
                .map(|h| h.time as u64)
                .or_else(|| ctx.store.get_header(height).ok().flatten().map(|h| h.time as u64))
                .or_else(|| {
                    handcash_bitcoin::header::checkpoints_for_network(network)
                        .into_iter()
                        .find(|cp| cp.height == height)
                        .map(|cp| cp.time as u64)
                })
        });
        Ok((verified, block_time))
    }

    /// Read exact UTXO rows by indexed outpoint (`txid.vout`) for the active account.
    pub fn get_utxos_by_outpoints(
        &self,
        account_id: &str,
        generation: u64,
        outpoints: &[String],
    ) -> Result<Vec<handcash_storage::UtxoRecord>, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        Ok(store.get_utxos_by_outpoints(outpoints)?)
    }

    /// Read a locally persisted transaction source (`beef` or `raw_tx`) from SQLite cold blobs.
    pub fn get_tx_source_bytes(
        &self,
        account_id: &str,
        generation: u64,
        txid: &str,
    ) -> Result<Option<(String, Vec<u8>)>, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        Ok(store.get_tx_source_bytes(txid)?)
    }

    /// Return lowercase `txid_vout` input outpoints proven spent by locally stored,
    /// SPV-verified mined transactions in the active account's `AccountStore`.
    pub fn spv_spent_input_outpoints(
        &self,
        account_id: &str,
        generation: u64,
        candidates: &[String],
    ) -> Result<std::collections::BTreeSet<String>, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        let filter: std::collections::BTreeSet<String> = candidates
            .iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        spv_spent_input_outpoints_in_store(&store, &filter)
    }

    /// Submit an AtomicBEEF/BEEF payload through the active account's broadcaster (used when
    /// verifying/relaying an inbound P2P BRC-29 payment before crediting it).
    pub async fn broadcast_beef_bytes(
        &self,
        account_id: &str,
        generation: u64,
        beef_bytes: &[u8],
    ) -> Result<BroadcastVerdict, EngineError> {
        let ctx = self.fenced_context(account_id, generation)?;
        let (verdict, _) = ctx.broadcaster.post_beef_chain(beef_bytes).await;
        Ok(verdict)
    }

    /// Fetch BEEF or raw transaction bytes from chain providers for inbound P2P payment ingest.
    pub async fn fetch_tx_bytes_for_ingest(
        &self,
        account_id: &str,
        generation: u64,
        txid: &str,
    ) -> Result<Option<(handcash_net::TxSourceKind, Vec<u8>)>, EngineError> {
        let ctx = self.fenced_context(account_id, generation)?;
        match ctx.fetcher.fetch_tx_source(txid, true).await {
            Ok(src) => Ok(Some((src.kind, src.bytes))),
            Err(_) => Ok(None),
        }
    }

    /// Record an incoming receive activity row if none exists yet for `txid` and mark activity dirty.
    #[allow(clippy::too_many_arguments)]
    pub async fn record_received_activity_if_missing(
        &self,
        account_id: &str,
        generation: u64,
        txid: String,
        satoshis: u64,
        title: String,
        counterparty: Option<String>,
        confirmed: bool,
    ) -> Result<bool, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        let store_for_dirty = Arc::clone(&store);
        let now = now_ms();
        let inserted = self
            .scheduler
            .run_maintenance_blocking(move || {
                store.record_received_activity_if_missing(
                    &txid,
                    satoshis,
                    &title,
                    counterparty.as_deref(),
                    confirmed,
                    now,
                )
            })
            .await
            .map_err(EngineError::InvalidParam)?
            .map_err(EngineError::Storage)?;
        if inserted {
            self.projector.mark_dirty(
                account_id,
                generation,
                DirtySlices {
                    balance: true,
                    items: false,
                    activity: true,
                    sync: false,
                },
                store_for_dirty.balance_summary().ok(),
            );
        }
        Ok(inserted)
    }

    /// Verify BRC-150 lineage and return both the verdict and the full hydrated BEEF bytes.
    pub async fn build_brc150_provenance_beef(
        &self,
        account_id: &str,
        generation: u64,
        tip_outpoint: String,
        expected_origin: Option<String>,
        seed_beef_bytes: Option<Vec<u8>>,
    ) -> Result<(Brc150Verdict, Vec<u8>), EngineError> {
        let ctx = self.fenced_context(account_id, generation)?;
        let (verdict, full_beef) = verify_brc150_with_hydration_and_beef(
            &ctx,
            &tip_outpoint,
            expected_origin.as_deref(),
            seed_beef_bytes.as_deref(),
        )
        .await;

        if let Brc150Verdict::Proven {
            ref origin_outpoint,
            ref content_type,
            ref name,
            ref issuer,
            ref body_bytes,
            ..
        } = verdict
        {
            let _ = ctx.store.mark_item_proven_brc150(
                &tip_outpoint,
                origin_outpoint,
                content_type,
                name.as_deref(),
                issuer.as_deref(),
                Some(body_bytes),
                now_ms(),
            );
            ctx.projector.mark_dirty(
                account_id,
                generation,
                DirtySlices {
                    balance: false,
                    items: true,
                    activity: false,
                    sync: false,
                },
                None,
            );
        }

        Ok((verdict, full_beef))
    }

    /// Phase 2: Off-thread BRC-150 lineage verifier (SQLite cold blobs + rate-limited ChainFetcher).
    pub async fn verify_brc150(
        &self,
        account_id: &str,
        generation: u64,
        tip_outpoint: String,
        expected_origin: Option<String>,
        seed_beef_bytes: Option<Vec<u8>>,
    ) -> Result<Brc150Verdict, EngineError> {
        let ctx = self.fenced_context(account_id, generation)?;
        let verdict = verify_brc150_with_hydration(
            &ctx,
            &tip_outpoint,
            expected_origin.as_deref(),
            seed_beef_bytes.as_deref(),
        )
        .await;

        if let Brc150Verdict::Proven {
            ref origin_outpoint,
            ref content_type,
            ref name,
            ref issuer,
            ref body_bytes,
            ..
        } = verdict
        {
            let _ = ctx.store.mark_item_proven_brc150(
                &tip_outpoint,
                origin_outpoint,
                content_type,
                name.as_deref(),
                issuer.as_deref(),
                Some(body_bytes),
                now_ms(),
            );
            ctx.projector.mark_dirty(
                account_id,
                generation,
                DirtySlices {
                    balance: false,
                    items: true,
                    activity: false,
                    sync: false,
                },
                None,
            );
        }

        Ok(verdict)
    }

    /// Phase 2: Fetch & PoW-verify the current chain tip header into SQLite.
    pub async fn sync_headers(
        &self,
        account_id: &str,
        generation: u64,
    ) -> Result<Option<u64>, EngineError> {
        let ctx = self.fenced_context(account_id, generation)?;
        if let Some(tip) = ctx.headers.fetch_tip_header().await {
            let _ = crate::background::sync_tip_header_with_reorg_check(&ctx, &tip, now_ms()).await;
            return Ok(ctx.store.latest_header_height()?);
        }
        Ok(ctx.store.latest_header_height()?)
    }

    /// Phase 2: Run one Lane 2 pass on demand (headers + broadcast outbox + proof monitor).
    pub async fn run_proof_poll(
        &self,
        account_id: &str,
        generation: u64,
    ) -> Result<Lane2SyncSummary, EngineError> {
        let ctx = self.fenced_context(account_id, generation)?;
        Ok(self
            .scheduler
            .run_chain_sync(|| run_lane2_sync_pass(&ctx))
            .await)
    }

    /// Scan `address` for unspent BSV funding UTXOs not yet in local SQLite and ingest them.
    pub async fn ingest_receive_address_utxos(
        &self,
        account_id: &str,
        generation: u64,
        address: &str,
    ) -> Result<AddressIngestSummary, EngineError> {
        self.ingest_receive_address_utxos_with_derivation(account_id, generation, address, None)
            .await
    }

    /// Scan `address` for unspent BSV funding UTXOs and persist each with explicit `derivation_json`
    /// (e.g. rotating `[2, "bsv receive address"]` BRC-42 metadata).
    pub async fn ingest_receive_address_utxos_with_derivation(
        &self,
        account_id: &str,
        generation: u64,
        address: &str,
        derivation_json: Option<String>,
    ) -> Result<AddressIngestSummary, EngineError> {
        let ctx = self.fenced_context(account_id, generation)?;
        self.scheduler
            .run_chain_sync(|| {
                crate::background::ingest_receive_address_utxos_with_derivation(
                    &ctx,
                    address,
                    derivation_json.clone(),
                )
            })
            .await
            .map_err(EngineError::InvalidParam)
    }

    /// Ingest one discovered BSV funding output (`satoshis > 1`) from an already-fetched BEEF or
    /// raw transaction for `address` (legacy root or rotating BSV receive address).
    #[allow(clippy::too_many_arguments)]
    pub async fn ingest_tx_address_output_with_derivation(
        &self,
        account_id: &str,
        generation: u64,
        address: &str,
        txid: &str,
        vout: u32,
        expected_satoshis: u64,
        source_kind: handcash_net::TxSourceKind,
        source_bytes: &[u8],
        derivation_json: Option<String>,
    ) -> Result<bool, EngineError> {
        let ctx = self.fenced_context(account_id, generation)?;
        crate::background::ingest_single_tx_address_output_with_context(
            &ctx,
            address,
            txid,
            vout,
            expected_satoshis,
            source_kind,
            source_bytes,
            derivation_json,
        )
        .await
        .map_err(EngineError::InvalidParam)
    }

    /// Phase 2: Run one Lane 3 idle BRC-150 pass on demand.
    pub async fn run_brc150_pass(
        &self,
        account_id: &str,
        generation: u64,
        max_items: usize,
    ) -> Result<u64, EngineError> {
        let ctx = self.fenced_context(account_id, generation)?;
        Ok(run_brc150_pass(&ctx, max_items.clamp(1, 10)).await)
    }

    /// True when the active account's SQLite WAL store has any active (spendable / reserved /
    /// unconfirmed_change) UTXOs in any basket, including 0-sat token/item outputs.
    pub fn has_active_outputs(&self, account_id: &str, generation: u64) -> Result<bool, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        Ok(store.has_active_outputs()?)
    }

    /// True when the active account's SQLite WAL store has at least one row in `utxos` (any state).
    pub fn has_any_outputs(&self, account_id: &str, generation: u64) -> Result<bool, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        Ok(store.has_any_outputs()?)
    }

    /// Stop the background runtime (header/outbox broadcast/proof/sweep workers) immediately
    /// when an account is displaced (`LocalHolding::Elsewhere`). Returns true if an active
    /// runtime for `account_id` was stopped.
    pub fn stop_background_for_account(&self, account_id: &str) -> bool {
        let guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rt) = guard.as_ref() {
            if rt.account_id == account_id {
                rt.background.stop();
                return true;
            }
        }
        false
    }

    fn store_for_account_if_exists(
        &self,
        account_id: &str,
    ) -> Result<Option<Arc<AccountStore>>, EngineError> {
        {
            let guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(rt) = guard.as_ref() {
                if rt.account_id == account_id {
                    return Ok(Some(Arc::clone(&rt.store)));
                }
            }
        }
        let trimmed = account_id.trim();
        if trimmed.is_empty() || trimmed.len() > 256 {
            return Ok(None);
        }
        let db_path = self.db_path_for_account(trimmed);
        if !db_path.is_file() {
            return Ok(None);
        }
        Ok(Some(Arc::new(AccountStore::open(&db_path, 3)?)))
    }

    /// Read a persisted transaction source (`beef` or `raw_tx`) for any locally stored account
    /// without activating or mutating it (used for same-vault locally-held BRC-29 notice handoff).
    pub fn get_tx_source_bytes_for_account(
        &self,
        account_id: &str,
        txid: &str,
    ) -> Result<Option<(String, Vec<u8>)>, EngineError> {
        let Some(store) = self.store_for_account_if_exists(account_id)? else {
            return Ok(None);
        };
        Ok(store.get_tx_source_bytes(txid)?)
    }

    /// Read transaction lifecycle rows for any locally stored account without activating it.
    pub fn read_tx_lifecycle_map_for_account(
        &self,
        account_id: &str,
        txids: &[String],
    ) -> Result<std::collections::HashMap<String, handcash_storage::TxLifecycleMeta>, EngineError> {
        let Some(store) = self.store_for_account_if_exists(account_id)? else {
            return Ok(std::collections::HashMap::new());
        };
        Ok(store.list_tx_lifecycle_map(txids)?)
    }

    /// List unbroadcast transaction IDs (`draft` / `signed` / `queued`) for an account.
    pub fn list_unbroadcast_txids(&self, account_id: &str) -> Result<Vec<String>, EngineError> {
        let Some(store) = self.store_for_account_if_exists(account_id)? else {
            return Ok(Vec::new());
        };
        Ok(store.list_unbroadcast_txids()?)
    }

    /// Void all unbroadcast transactions for an account (`abandoned`, fail outbox rows, clear
    /// pending proof requests) so a displaced install never broadcasts them.
    pub fn void_unbroadcast_transactions(
        &self,
        account_id: &str,
        now_ms: i64,
    ) -> Result<Vec<String>, EngineError> {
        let Some(store) = self.store_for_account_if_exists(account_id)? else {
            return Ok(Vec::new());
        };
        Ok(store.void_unbroadcast_transactions(now_ms)?)
    }

    /// Export a BRC-38 delta of `(since_ms, until_ms]` excluding unbroadcast/voided txs.
    pub fn export_brc38_delta_json(
        &self,
        account_id: &str,
        since_ms: i64,
        until_ms: i64,
    ) -> Result<Option<String>, EngineError> {
        let Some(store) = self.store_for_account_if_exists(account_id)? else {
            return Ok(None);
        };
        Ok(handcash_storage::export_brc38_delta_json(&store, since_ms, until_ms)?)
    }

    /// True when the active account's SQLite WAL store has any persisted wallet rows
    /// (including spent UTXOs or historical transactions).
    pub fn has_wallet_state(&self, account_id: &str, generation: u64) -> Result<bool, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        Ok(store.has_wallet_state()?)
    }

    /// Mark confirmed-spent outpoints as `spent` in local wallet storage and push a view patch
    /// so UI balances and item lists immediately unpopulate spent outputs.
    pub fn reconcile_spent_outpoints(
        &self,
        account_id: &str,
        generation: u64,
        spent: &[(String, Option<String>)],
    ) -> Result<usize, EngineError> {
        let ctx = self.fenced_context(account_id, generation)?;
        let now = now_ms();
        let mut updated = 0usize;
        for (outpoint, spent_by) in spent {
            if ctx
                .store
                .mark_outpoint_spent(outpoint, spent_by.as_deref(), now)?
            {
                updated += 1;
            }
        }
        if updated > 0 {
            let bal = ctx.store.balance_summary().ok();
            ctx.projector.mark_dirty(
                account_id,
                generation,
                DirtySlices {
                    balance: true,
                    items: true,
                    activity: false,
                    sync: true,
                },
                bal,
            );
        }
        Ok(updated)
    }

    /// Probe active local UTXOs against chain spent status (Bitails on mainnet) and mark
    /// confirmed-spent outputs directly in local storage. Fails closed on unknown/network errors.
    pub async fn probe_and_reconcile_spent_utxos(
        &self,
        account_id: &str,
        generation: u64,
        max_outpoints: usize,
    ) -> Result<usize, EngineError> {
        let ctx = self.fenced_context(account_id, generation)?;
        if ctx.fetcher.is_testnet() {
            return Ok(0);
        }
        let outpoints = ctx.store.list_active_outpoints()?;
        if outpoints.is_empty() {
            return Ok(0);
        }
        let mut confirmed_spent: Vec<(String, Option<String>)> = Vec::new();
        let client = ctx.fetcher.client().clone();
        let limiter = ctx.fetcher.limiter().clone();
        for (outpoint, txid, vout) in outpoints.into_iter().take(max_outpoints.clamp(1, 512)) {
            let Ok(_permit) = limiter
                .acquire("api.bitails.io", std::time::Duration::from_secs(3))
                .await
            else {
                break;
            };
            let url = format!("https://api.bitails.io/tx/{txid}/output/{vout}/status");
            let Ok(resp) = client
                .get(&url)
                .timeout(std::time::Duration::from_secs(5))
                .send()
                .await
            else {
                continue;
            };
            if resp.status().as_u16() == 429 {
                limiter.note_rate_limited("api.bitails.io", None).await;
                break;
            }
            if !resp.status().is_success() {
                continue;
            }
            limiter.note_success("api.bitails.io").await;
            let Ok(body) = resp.json::<Value>().await else {
                continue;
            };
            let status_str = body.get("status").and_then(Value::as_str);
            let spent_flag = body.get("spent").and_then(Value::as_bool);
            if handcash_net::chain_probe::classify_bitails_utxo_status(status_str, spent_flag)
                == handcash_net::chain_probe::OutpointSpentStatus::Spent
            {
                let spent_by = body
                    .get("spendingTxid")
                    .or_else(|| body.get("spentTxid"))
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty());
                confirmed_spent.push((outpoint, spent_by));
            }
        }
        if confirmed_spent.is_empty() {
            return Ok(0);
        }
        self.reconcile_spent_outpoints(account_id, generation, &confirmed_spent)
    }

    /// Phase 2: Seal pending append-only facts into one immutable, tamper-evident segment.
    pub async fn seal_delta_segment(
        &self,
        account_id: &str,
        generation: u64,
    ) -> Result<Option<FactSegment>, EngineError> {
        let store = self.fenced_store(account_id, generation)?;
        let now = now_ms();
        let sealed = self
            .scheduler
            .run_maintenance_blocking(move || store.seal_fact_segment(256, now))
            .await
            .map_err(EngineError::InvalidParam)?
            .map_err(EngineError::Storage)?;
        Ok(sealed.map(|(seg, _)| seg))
    }

    pub fn holding_needs_check_for(&self, account_id: &str, generation: u64) -> bool {
        let active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        match active.as_ref() {
            Some(rt) if rt.account_id == account_id && rt.generation == generation => rt
                .holding
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .needs_check(),
            _ => true,
        }
    }

    pub fn record_holding_checked(&self, now_ms: u64) {
        let active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rt) = active.as_ref() {
            let mut h = rt.holding.lock().unwrap_or_else(|e| e.into_inner());
            h.mark_checked(now_ms);
        }
    }

    pub fn record_holding_checked_for(&self, account_id: &str, generation: u64, now_ms: u64) {
        let active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rt) = active.as_ref() {
            if rt.account_id == account_id && rt.generation == generation {
                let mut h = rt.holding.lock().unwrap_or_else(|e| e.into_inner());
                h.mark_checked(now_ms);
            }
        }
    }

    pub fn record_holding_gap(&self, gap: FreshnessGap) {
        let active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rt) = active.as_ref() {
            let mut h = rt.holding.lock().unwrap_or_else(|e| e.into_inner());
            h.record_gap(gap);
        }
    }

    /// Record one real holding-service tick for the active account (`HoldingFreshness::record_serve_tick`).
    /// Returns `true` when a suspension/serve pause (>15 s) was detected and marked a freshness gap.
    pub fn record_holding_serve_tick(&self, now_ms: u64) -> bool {
        let active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rt) = active.as_ref() {
            let mut h = rt.holding.lock().unwrap_or_else(|e| e.into_inner());
            return h.record_serve_tick(now_ms);
        }
        false
    }

    pub fn status(&self) -> Value {
        let active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        let bg_stats: BackgroundStats = active
            .as_ref()
            .map(|r| r.background.stats())
            .unwrap_or_default();
        let holding_needs_check = active
            .as_ref()
            .map(|r| {
                r.holding
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .needs_check()
            })
            .unwrap_or(true);
        json!({
            "engine": "handcash-wallet-core",
            "phase": 2,
            "storage": "sqlite-wal",
            "scheduler": "4-lane-tokio",
            "spendActive": self.scheduler.is_spend_active(),
            "activeAccount": active.as_ref().map(|r| r.account_id.clone()),
            "generation": active.as_ref().map(|r| r.generation).unwrap_or(0),
            "holdingNeedsCheck": holding_needs_check,
            "background": bg_stats,
        })
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Maximum BEEF blob size loaded during offline SPV spent-input scans.
const MAX_SPV_SPENT_BEEF_BYTES: usize = 32 * 1024 * 1024;

/// Inspect locally mined transactions in `store`, verify each transaction's BUMP against
/// the cached PoW-verified `block_headers` row (plus matching txid), and return every
/// input outpoint (`lowercase txid_vout`) proven spent by those transactions.
/// If `candidates` is non-empty, only matching outpoints are returned.
pub fn spv_spent_input_outpoints_in_store(
    store: &AccountStore,
    candidates: &std::collections::BTreeSet<String>,
) -> Result<std::collections::BTreeSet<String>, EngineError> {
    let mut spent = std::collections::BTreeSet::new();
    let mined = store.list_mined_txs_from_height(1)?;
    for (raw_txid, _height, _mr) in mined {
        let txid = raw_txid.trim().to_ascii_lowercase();
        if txid.len() != 64 {
            continue;
        }
        let Some((source_kind, source_bytes)) =
            store.get_tx_source_bytes_capped(&txid, MAX_SPV_SPENT_BEEF_BYTES)?
        else {
            continue;
        };
        let bump_from_col = store
            .get_tx_bump_bytes(&txid)?
            .and_then(|b| handcash_bitcoin::bump::Bump::from_bytes(&b).ok());
        let (tx, bump_opt) = if source_kind == "raw" {
            let Ok(tx) = handcash_bitcoin::tx::Transaction::from_bytes(&source_bytes) else {
                continue;
            };
            (tx, bump_from_col)
        } else {
            let Ok(beef) = Beef::from_bytes(&source_bytes) else {
                continue;
            };
            let Some(entry) = beef.txs.get(&txid) else {
                continue;
            };
            let Some(tx) = entry.tx.clone() else {
                continue;
            };
            let bump = bump_from_col
                .or_else(|| entry.bump_index.and_then(|idx| beef.bumps.get(idx).cloned()));
            (tx, bump)
        };
        let Some(bump) = bump_opt else {
            continue;
        };
        if bump.block_height == 0 {
            continue;
        }
        let Some(header) = store.get_header(bump.block_height)? else {
            continue;
        };
        let Ok(computed_root) = bump.compute_merkle_root(&txid) else {
            continue;
        };
        if !header.merkle_root.eq_ignore_ascii_case(&computed_root) {
            continue;
        }
        let Ok(computed_txid) = tx.txid_hex() else {
            continue;
        };
        if !computed_txid.eq_ignore_ascii_case(&txid) {
            continue;
        }
        for inp in &tx.inputs {
            let key = format!("{}_{}", inp.prev_txid.trim().to_ascii_lowercase(), inp.prev_vout);
            if candidates.is_empty() || candidates.contains(&key) {
                spent.insert(key);
            }
        }
    }
    Ok(spent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use handcash_bitcoin::tx::{TxInput, TxOutput};

    #[test]
    fn spv_spent_input_outpoints_requires_verified_bump_and_matching_txid() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-engine-spv-spent-{nanos}"));
        let _ = std::fs::create_dir_all(&dir);
        let store = AccountStore::open(&dir.join("wallet.sqlite3"), 1).unwrap();

        let prev_a = "aa".repeat(32);
        let prev_b = "bb".repeat(32);
        let tx = handcash_bitcoin::tx::Transaction {
            version: 1,
            inputs: vec![
                TxInput {
                    prev_txid: prev_a.clone(),
                    prev_vout: 0,
                    unlocking_script: vec![],
                    sequence: 0xffff_ffff,
                },
                TxInput {
                    prev_txid: prev_b.clone(),
                    prev_vout: 3,
                    unlocking_script: vec![],
                    sequence: 0xffff_ffff,
                },
            ],
            outputs: vec![TxOutput {
                satoshis: 1,
                locking_script: vec![0x51],
            }],
            lock_time: 0,
        };
        let raw = tx.to_bytes().unwrap();
        let txid = tx.txid_hex().unwrap();
        let txid_raw = handcash_primitives::encoding::decode_hex(&txid).unwrap();
        let mut txid_le = [0u8; 32];
        for (i, b) in txid_raw.iter().rev().enumerate() {
            txid_le[i] = *b;
        }
        let sibling = [0x42u8; 32];
        let height = 900_001u64;
        let bump = handcash_bitcoin::bump::Bump {
            block_height: height,
            path: vec![vec![
                handcash_bitcoin::bump::BumpLeaf {
                    offset: 0,
                    hash: Some(txid_le),
                    txid: true,
                    duplicate: false,
                },
                handcash_bitcoin::bump::BumpLeaf {
                    offset: 1,
                    hash: Some(sibling),
                    txid: false,
                    duplicate: false,
                },
            ]],
        };
        let bump_bytes = bump.to_bytes();
        let merkle_root = bump.compute_merkle_root(&txid).unwrap();

        store.upsert_tx_blob(&txid, "raw", &raw, 1_000).unwrap();
        store
            .mark_tx_mined(&txid, height, &merkle_root, &bump_bytes, 2_000)
            .unwrap();

        // 1. Missing block header -> fail closed (nothing excluded).
        let all = std::collections::BTreeSet::new();
        assert!(spv_spent_input_outpoints_in_store(&store, &all).unwrap().is_empty());

        // 2. Wrong merkle root in header -> fail closed.
        store
            .put_verified_header(
                &handcash_storage::BlockHeaderRow {
                    height,
                    hash: "11".repeat(32),
                    version: 1,
                    previous_hash: "00".repeat(32),
                    merkle_root: "ff".repeat(32),
                    time: 1,
                    bits: 1,
                    nonce: 1,
                },
                3_000,
            )
            .unwrap();
        assert!(spv_spent_input_outpoints_in_store(&store, &all).unwrap().is_empty());

        // 3. Matching PoW-verified header at a fresh height -> excludes spent inputs.
        let height_ok = 900_002u64;
        let bump_ok = handcash_bitcoin::bump::Bump {
            block_height: height_ok,
            path: bump.path.clone(),
        };
        let bump_ok_bytes = bump_ok.to_bytes();
        let merkle_root_ok = bump_ok.compute_merkle_root(&txid).unwrap();
        store
            .put_verified_header(
                &handcash_storage::BlockHeaderRow {
                    height: height_ok,
                    hash: "22".repeat(32),
                    version: 1,
                    previous_hash: "11".repeat(32),
                    merkle_root: merkle_root_ok.clone(),
                    time: 2,
                    bits: 1,
                    nonce: 2,
                },
                4_000,
            )
            .unwrap();
        store
            .mark_tx_mined(&txid, height_ok, &merkle_root_ok, &bump_ok_bytes, 4_000)
            .unwrap();
        let spent = spv_spent_input_outpoints_in_store(&store, &all).unwrap();
        assert!(spent.contains(&format!("{prev_a}_0")));
        assert!(spent.contains(&format!("{prev_b}_3")));
        assert_eq!(spent.len(), 2);

        // 4. Candidate filter narrows results.
        let mut only_a = std::collections::BTreeSet::new();
        only_a.insert(format!("{prev_a}_0"));
        let filtered = spv_spent_input_outpoints_in_store(&store, &only_a).unwrap();
        assert_eq!(filtered, only_a);

        // 5. Mismatched raw_tx bytes vs stored txid -> fail closed.
        let bad_txid = "cc".repeat(32);
        let bad_txid_raw = handcash_primitives::encoding::decode_hex(&bad_txid).unwrap();
        let mut bad_txid_le = [0u8; 32];
        for (i, b) in bad_txid_raw.iter().rev().enumerate() {
            bad_txid_le[i] = *b;
        }
        let bad_bump = handcash_bitcoin::bump::Bump {
            block_height: 900_003,
            path: vec![vec![
                handcash_bitcoin::bump::BumpLeaf {
                    offset: 0,
                    hash: Some(bad_txid_le),
                    txid: true,
                    duplicate: false,
                },
                handcash_bitcoin::bump::BumpLeaf {
                    offset: 1,
                    hash: Some(sibling),
                    txid: false,
                    duplicate: false,
                },
            ]],
        };
        let bad_mr = bad_bump.compute_merkle_root(&bad_txid).unwrap();
        store
            .put_verified_header(
                &handcash_storage::BlockHeaderRow {
                    height: 900_003,
                    hash: "33".repeat(32),
                    version: 1,
                    previous_hash: "22".repeat(32),
                    merkle_root: bad_mr.clone(),
                    time: 3,
                    bits: 1,
                    nonce: 3,
                },
                5_000,
            )
            .unwrap();
        store.upsert_tx_blob(&bad_txid, "raw", &raw, 5_000).unwrap();
        store
            .mark_tx_mined(&bad_txid, 900_003, &bad_mr, &bad_bump.to_bytes(), 5_000)
            .unwrap();
        assert_eq!(spv_spent_input_outpoints_in_store(&store, &all).unwrap().len(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn engine_activates_imports_brc38_reads_wal_and_fences_generations() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-engine-test-{nanos}"));
        let engine = WalletEngine::open(&dir, false).unwrap();

        let a1 = engine.activate_account("acct-alpha").unwrap();
        assert_eq!(a1.generation, 1);
        assert_eq!(a1.balance.spendable_sats, 0);

        let doc = serde_json::json!({
            "brc": 38,
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }, { "basketId": 2, "name": "1sat" }],
                "transactions": [{ "transactionId": 1, "txid": "11".repeat(32), "status": "completed", "isOutgoing": false, "satoshis": 77777, "description": "Seed" }],
                "outputs": [
                    { "outputId": 1, "transactionId": 1, "vout": 0, "satoshis": 77777, "basketId": 1, "spendable": true, "change": true },
                    { "outputId": 2, "transactionId": 1, "vout": 1, "satoshis": 1, "basketId": 2, "spendable": true, "change": false }
                ]
            }
        });

        let stats = engine
            .runtime_handle()
            .block_on(engine.import_brc38("acct-alpha", a1.generation, doc.to_string()))
            .unwrap();
        assert_eq!(stats.utxos, 2);
        assert_eq!(stats.items, 1);

        let bal = engine
            .runtime_handle()
            .block_on(engine.read_balance("acct-alpha", a1.generation))
            .unwrap();
        assert_eq!(bal.spendable_sats, 77_777);
        assert_eq!(bal.item_count, 1);

        let page = engine
            .runtime_handle()
            .block_on(engine.read_items_page("acct-alpha", a1.generation, "1sat".into(), None, 50))
            .unwrap();
        assert_eq!(page.items.len(), 1);

        // Switching accounts immediately stops old background runtime and invalidates gen 1.
        let a2 = engine.activate_account("acct-beta").unwrap();
        assert_eq!(a2.generation, 2);
        let stale = engine
            .runtime_handle()
            .block_on(engine.read_balance("acct-alpha", a1.generation));
        assert!(matches!(stale, Err(EngineError::WrongAccount)));

        engine.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn phase2_brc150_verifies_from_local_sqlite_cold_blobs_and_upgrades_item() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-engine-p2-{nanos}"));
        let engine = WalletEngine::open(&dir, false).unwrap();
        let a1 = engine.activate_account("acct-brc150").unwrap();

        // Construct a real 2-hop 1Sat mint -> transfer pair stored in SQLite cold blobs.
        let mut ord_script = vec![0x00, 0x63, 3];
        ord_script.extend_from_slice(b"ord");
        ord_script.push(0x51);
        ord_script.push(9);
        ord_script.extend_from_slice(b"image/png");
        ord_script.push(0x00);
        ord_script.push(4);
        ord_script.extend_from_slice(&[0x89, 0x50, 0x4e, 0x47]);
        ord_script.push(0x68);

        let mint = handcash_bitcoin::tx::Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "01".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![],
                sequence: u32::MAX,
            }],
            outputs: vec![TxOutput {
                satoshis: 1,
                locking_script: ord_script,
            }],
            lock_time: 0,
        };
        let mint_bytes = mint.to_bytes().unwrap();
        let mint_txid = mint.txid_hex().unwrap();

        let transfer = handcash_bitcoin::tx::Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: mint_txid.clone(),
                prev_vout: 0,
                unlocking_script: vec![],
                sequence: u32::MAX,
            }],
            outputs: vec![TxOutput {
                satoshis: 1,
                locking_script: vec![0x76, 0xa9],
            }],
            lock_time: 0,
        };
        let transfer_bytes = transfer.to_bytes().unwrap();
        let transfer_txid = transfer.txid_hex().unwrap();

        // Seed BRC-38 containing both raw txs and the transferred 1sat output.
        let doc = serde_json::json!({
            "brc": 38,
            "tables": {
                "outputBaskets": [{ "basketId": 2, "name": "1sat" }],
                "transactions": [
                    { "transactionId": 1, "txid": mint_txid, "status": "completed", "isOutgoing": false, "satoshis": 1, "rawTx": BASE64.encode(&mint_bytes) },
                    { "transactionId": 2, "txid": transfer_txid, "status": "completed", "isOutgoing": false, "satoshis": 1, "rawTx": BASE64.encode(&transfer_bytes) }
                ],
                "outputs": [
                    { "outputId": 10, "transactionId": 2, "vout": 0, "satoshis": 1, "basketId": 2, "spendable": true, "change": false }
                ]
            }
        });
        engine
            .runtime_handle()
            .block_on(engine.import_brc38("acct-brc150", a1.generation, doc.to_string()))
            .unwrap();

        // Run Lane 3 BRC-150 pass — proves the item offline from SQLite cold blobs + seals delta fact!
        let proven = engine
            .runtime_handle()
            .block_on(engine.run_brc150_pass("acct-brc150", a1.generation, 5))
            .unwrap();
        assert_eq!(proven, 1);

        let page = engine
            .runtime_handle()
            .block_on(engine.read_items_page("acct-brc150", a1.generation, "1sat".into(), None, 10))
            .unwrap();
        assert_eq!(page.items[0].authenticity_status, "proven_brc150");
        assert_eq!(page.items[0].origin_outpoint, format!("{mint_txid}.0"));
        assert_eq!(page.items[0].mime, "image/png");
        assert!(page.items[0].art_blob_hash.is_some());

        let seg = engine
            .runtime_handle()
            .block_on(engine.seal_delta_segment("acct-brc150", a1.generation))
            .unwrap()
            .unwrap();
        assert_eq!(seg.fact_count, 1);

        engine.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn holding_freshness_helpers_fence_by_account_and_generation() {
        let dir = std::env::temp_dir().join(format!("hc-engine-fresh-fence-{}", now_ms()));
        let _ = std::fs::remove_dir_all(&dir);
        let engine = WalletEngine::open(&dir, false).unwrap();
        let a1 = engine.activate_account("acct-a").unwrap();
        assert!(engine.holding_needs_check_for("acct-a", a1.generation));

        // Stale generation or wrong account must not mark the active account checked.
        engine.record_holding_checked_for("acct-b", a1.generation, 1_000);
        engine.record_holding_checked_for("acct-a", a1.generation + 1, 1_000);
        assert!(engine.holding_needs_check_for("acct-a", a1.generation));

        // Matching account + generation marks fresh.
        engine.record_holding_checked_for("acct-a", a1.generation, 1_000);
        assert!(!engine.holding_needs_check_for("acct-a", a1.generation));

        // Recording a gap requires a check again.
        engine.record_holding_gap(FreshnessGap::ServePause);
        assert!(engine.holding_needs_check_for("acct-a", a1.generation));

        // Switching accounts starts with a fresh gap; old generation cannot clear it.
        let a2 = engine.activate_account("acct-b").unwrap();
        assert!(engine.holding_needs_check_for("acct-b", a2.generation));
        engine.record_holding_checked_for("acct-a", a1.generation, 2_000);
        assert!(engine.holding_needs_check_for("acct-b", a2.generation));

        engine.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stop_background_and_action_reservation_prevent_double_reserve() {
        let dir = std::env::temp_dir().join(format!("hc-engine-custody-{}", now_ms()));
        let _ = std::fs::remove_dir_all(&dir);
        let engine = WalletEngine::open(&dir, true).unwrap();
        let a1 = engine.activate_account("test:acct-res").unwrap();
        let sk = handcash_primitives::keys::SecretKeyBytes::random();
        let deriver = KeyDeriver::new(sk);
        let pk = handcash_primitives::encoding::decode_hex(&deriver.root_key().public_key_hex().unwrap()).unwrap();
        let script = handcash_bitcoin::signer::p2pkh_locking_script_from_pubkey(&pk);
        let tx = handcash_bitcoin::tx::Transaction {
            version: 1,
            inputs: vec![handcash_bitcoin::tx::TxInput {
                prev_txid: "00".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x01, 0x01],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![handcash_bitcoin::tx::TxOutput {
                satoshis: 50_000,
                locking_script: script.clone(),
            }],
            lock_time: 0,
        };
        let raw_b64 = BASE64.encode(tx.to_bytes().unwrap());
        let txid = tx.txid_hex().unwrap();
        let brc38 = json!({
            "brc": 38,
            "schema": "bsv-wallet-toolbox-storage-v1",
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }],
                "transactions": [{ "transactionId": 1, "txid": txid, "status": "completed", "satoshis": 50_000, "rawTx": raw_b64 }],
                "outputs": [{ "outputId": 1, "transactionId": 1, "txid": txid, "vout": 0, "satoshis": 50_000, "basketId": 1, "spendable": true, "change": true }]
            }
        });
        engine
            .runtime_handle()
            .block_on(engine.import_brc38("test:acct-res", a1.generation, brc38.to_string()))
            .unwrap();

        let out = vec![crate::SendOutputSpec { locking_script: script, satoshis: 10_000 }];
        // 1. Reserve succeeds.
        let reserved = engine
            .reserve_action_utxos("test:acct-res", a1.generation, "draft-1", &out, 100, 60_000, &deriver)
            .unwrap();
        assert_eq!(reserved.len(), 1);

        // 2. Concurrent reserve fails (UTXO is already reserved).
        assert!(engine
            .reserve_action_utxos("test:acct-res", a1.generation, "draft-2", &out, 100, 60_000, &deriver)
            .is_err());

        // 3. Releasing draft-1 frees the UTXO so draft-2 succeeds.
        assert_eq!(engine.release_action_reservation("test:acct-res", a1.generation, "draft-1").unwrap(), 1);
        let reserved2 = engine
            .reserve_action_utxos("test:acct-res", a1.generation, "draft-2", &out, 100, 60_000, &deriver)
            .unwrap();
        assert_eq!(reserved2.len(), 1);

        // 4. Stopping background for this account marks background stopped.
        assert!(engine.stop_background_for_account("test:acct-res"));
        assert!(!engine.stop_background_for_account("test:other"));

        engine.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn activate_account_reaps_expired_reservations_into_balance() {
        let dir = std::env::temp_dir().join(format!("hc-engine-reap-{}", now_ms()));
        let _ = std::fs::remove_dir_all(&dir);
        let engine = WalletEngine::open(&dir, true).unwrap();
        let a1 = engine.activate_account("test:acct-reap").unwrap();
        let txid = "ab".repeat(32);
        let brc38 = json!({
            "brc": 38,
            "schema": "bsv-wallet-toolbox-storage-v1",
            "tables": {
                "outputBaskets": [{ "basketId": 1, "name": "default" }],
                "transactions": [{ "transactionId": 1, "txid": txid, "status": "completed", "satoshis": 500_000 }],
                "outputs": [{ "outputId": 1, "transactionId": 1, "txid": txid, "vout": 0, "satoshis": 500_000, "basketId": 1, "spendable": true, "change": true }]
            }
        });
        engine
            .runtime_handle()
            .block_on(engine.import_brc38("test:acct-reap", a1.generation, brc38.to_string()))
            .unwrap();

        // Simulate an abandoned sweep reservation whose 60s TTL already expired before restart.
        let db_path = engine.db_path_for_account("test:acct-reap");
        let store = handcash_storage::AccountStore::open(&db_path, 1).unwrap();
        let op = format!("{txid}.0");
        store.reserve_utxos("sweep-crashed", &[op], 1_000, 60_000).unwrap();
        let while_reserved = store.balance_summary().unwrap();
        assert_eq!(while_reserved.spendable_sats, 0);
        assert_eq!(while_reserved.displayed_sats, 500_000);
        drop(store);
        engine.lock();

        // Re-activating the account must reap the expired reservation immediately before reporting balance.
        let a2 = engine.activate_account("test:acct-reap").unwrap();
        assert_eq!(a2.balance.spendable_sats, 500_000);
        assert_eq!(a2.balance.displayed_sats, 500_000);

        engine.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rebroadcast_tx_now_rejects_child_of_permanently_rejected_ancestor() {
        use handcash_bitcoin::beef::Beef;
        use handcash_bitcoin::tx::{Transaction, TxInput, TxOutput};
        let dir = std::env::temp_dir().join(format!("hc-engine-rebroad-anc-{}", now_ms()));
        let _ = std::fs::remove_dir_all(&dir);
        let engine = WalletEngine::open(&dir, true).unwrap();
        let a1 = engine.activate_account("test:acct-rebroad").unwrap();

        // Build a 2-tx unproven chain: parent -> child.
        let parent_tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: "11".repeat(32),
                prev_vout: 0,
                unlocking_script: vec![0x51],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 100_000,
                locking_script: vec![0x51],
            }],
            lock_time: 0,
        };
        let parent_raw = parent_tx.to_bytes().unwrap();
        let mut beef = Beef::default();
        let parent_txid = beef.merge_raw_tx(&parent_raw).unwrap();
        let child_tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: parent_txid.clone(),
                prev_vout: 0,
                unlocking_script: vec![0x51],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 99_900,
                locking_script: vec![0x51],
            }],
            lock_time: 0,
        };
        let child_raw = child_tx.to_bytes().unwrap();
        let child_txid = beef.merge_raw_tx(&child_raw).unwrap();
        let atomic_beef = beef.to_atomic_bytes(&child_txid).unwrap();

        let db_path = engine.db_path_for_account("test:acct-rebroad");
        let store = handcash_storage::AccountStore::open(&db_path, 1).unwrap();
        let _ = store.upsert_tx_blob(&parent_txid, "raw_tx", &parent_raw, 1_000).unwrap();
        store
            .mark_tx_rejected(
                &parent_txid,
                "proven_rejected",
                "TX_INVALID (31): Script failed an OP_EQUALVERIFY operation",
                None,
                1_500,
            )
            .unwrap();
        let _ = store.upsert_tx_blob(&child_txid, "beef", &atomic_beef, 2_000).unwrap();
        store
            .mark_tx_broadcast_accepted(&child_txid, Some("STORED"), 2_100)
            .unwrap();
        drop(store);

        let res = engine
            .runtime_handle()
            .block_on(engine.rebroadcast_tx_now("test:acct-rebroad", a1.generation, &child_txid))
            .unwrap();
        match res {
            RebroadcastResult::Rejected { reason, .. } => {
                assert!(reason.contains("Blocked by rejected ancestor"), "unexpected reason: {reason}");
                assert!(reason.contains("OP_EQUALVERIFY"), "should preserve ancestor cause: {reason}");
            }
            other => panic!("expected Rejected for child of permanently rejected ancestor, got {other:?}"),
        }
        let meta = engine
            .runtime_handle()
            .block_on(engine.read_tx_lifecycle_map("test:acct-rebroad", a1.generation, vec![child_txid.clone()]))
            .unwrap();
        assert_eq!(meta.get(&child_txid).unwrap().status, "proven_rejected");

        engine.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_incoming_beef_rejects_non_atomic_spoofed_bump_and_accepts_genesis_anchored_atomic() {
        use handcash_bitcoin::bump::{Bump, BumpLeaf};
        use handcash_bitcoin::tx::{Transaction, TxInput, TxOutput};
        let dir = std::env::temp_dir().join(format!("hc-engine-spv-gate-{}", now_ms()));
        let _ = std::fs::remove_dir_all(&dir);
        let engine = WalletEngine::open(&dir, false).unwrap();
        let a1 = engine.activate_account("acct-spv").unwrap();

        let genesis_hex = concat!(
            "01000000010000000000000000000000000000000000000000000000000000000000000000ffffffff4d",
            "04ffff001d0104455468652054696d65732030332f4a616e2f32303039204368616e63656c6c6f72206f6e206272696e6b206f66207365636f6e64206261696c6f757420666f722062616e6b73",
            "ffffffff0100f2052a0100000043",
            "4104678afdb0fe5548271967f1a67130b7105cd6a828e03909a67962e0ea1f61deb649f6bc3f4cef38c4f35504e51ec112de5c384df7ba0b8d578a4c702b6bf11d5fac00000000"
        );
        let genesis_raw = handcash_primitives::encoding::decode_hex(genesis_hex).unwrap();
        let genesis_tx = Transaction::from_bytes(&genesis_raw).unwrap();
        let genesis_txid = genesis_tx.txid_hex().unwrap();
        let genesis_bump = Bump {
            block_height: 0,
            path: vec![vec![BumpLeaf {
                offset: 0,
                hash: Some(genesis_tx.txid_internal_bytes().unwrap()),
                txid: true,
                duplicate: false,
            }]],
        };
        let child_tx = Transaction {
            version: 1,
            inputs: vec![TxInput {
                prev_txid: genesis_txid.clone(),
                prev_vout: 0,
                unlocking_script: vec![0x51],
                sequence: 0xffff_ffff,
            }],
            outputs: vec![TxOutput {
                satoshis: 10_000,
                locking_script: vec![0x51],
            }],
            lock_time: 0,
        };
        let child_txid = child_tx.txid_hex().unwrap();
        let mut beef = Beef::default();
        beef.merge_raw_tx(&genesis_raw).unwrap();
        beef.bumps.push(genesis_bump);
        beef.merge_raw_tx(&child_tx.to_bytes().unwrap()).unwrap();
        beef.link_matching_bumps();

        // 1. Non-atomic multi-tx BEEF MUST be rejected (never picks HashMap iteration order).
        let plain_bytes = beef.to_bytes().unwrap();
        assert!(engine
            .validate_incoming_beef("acct-spv", a1.generation, &plain_bytes)
            .is_err());

        // 2. Valid AtomicBEEF anchored to genesis passes validate_incoming_beef.
        let atomic_bytes = beef.to_atomic_bytes(&child_txid).unwrap();
        let ok_txid = engine
            .validate_incoming_beef("acct-spv", a1.generation, &atomic_bytes)
            .unwrap();
        assert_eq!(ok_txid, child_txid);

        // 3. AtomicBEEF with spoofed BUMP (child claiming height 0) MUST be rejected.
        let mut spoofed = Beef::default();
        spoofed.merge_raw_tx(&child_tx.to_bytes().unwrap()).unwrap();
        spoofed.bumps.push(Bump {
            block_height: 0,
            path: vec![vec![BumpLeaf {
                offset: 0,
                hash: Some(child_tx.txid_internal_bytes().unwrap()),
                txid: true,
                duplicate: false,
            }]],
        });
        spoofed.link_matching_bumps();
        let spoofed_atomic = spoofed.to_atomic_bytes(&child_txid).unwrap();
        assert!(engine
            .validate_incoming_beef("acct-spv", a1.generation, &spoofed_atomic)
            .is_err());

        engine.lock();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
