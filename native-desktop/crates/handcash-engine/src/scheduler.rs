// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! 4-lane priority scheduler replacing ~25 independent JS setInterval loops and
//! manual `spendPriorityHolds` choreography.
//!
//! - Lane 0 (`Spend`): Serialized, preemptive. Sets `spend_active = true`, cleanly
//!   pausing Lane 2 (`ChainSync`) and Lane 3 (`Maintenance`) at their next yield point.
//! - Lane 1 (`InteractiveRead`): Runs concurrently on SQLite WAL ReadPool; never
//!   waits on Spend, ChainSync, or Maintenance.
//! - Lane 2 (`ChainSync`): Pausable background network/proof sync.
//! - Lane 3 (`Maintenance`): Idle-only CPU-intensive work (`spawn_blocking` Argon2id,
//!   BRC-150 lineage walks, blob GC).

use serde::{Deserialize, Serialize};
use std::future::Future;
use std::sync::Arc;
use tokio::sync::{watch, Mutex};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Lane {
    Spend,
    InteractiveRead,
    ChainSync,
    Maintenance,
}

#[derive(Clone)]
pub struct WorkScheduler {
    spend_lock: Arc<Mutex<()>>,
    spend_tx: Arc<watch::Sender<usize>>,
    spend_rx: watch::Receiver<usize>,
}

impl Default for WorkScheduler {
    fn default() -> Self {
        Self::new()
    }
}

struct SpendWaitGuard<'a> {
    spend_tx: &'a watch::Sender<usize>,
}

impl Drop for SpendWaitGuard<'_> {
    fn drop(&mut self) {
        self.spend_tx.send_if_modified(|n| {
            *n = n.saturating_sub(1);
            *n == 0
        });
    }
}

impl WorkScheduler {
    pub fn new() -> Self {
        let (tx, rx) = watch::channel(0usize);
        Self {
            spend_lock: Arc::new(Mutex::new(())),
            spend_tx: Arc::new(tx),
            spend_rx: rx,
        }
    }

    pub fn is_spend_active(&self) -> bool {
        *self.spend_rx.borrow() > 0
    }

    /// Lane 0: Execute a spend exclusively while signaling background lanes to pause.
    /// Cancel- and panic-safe: dropping the returned future always clears the spend flag.
    pub async fn run_spend<F, Fut, T>(&self, f: F) -> T
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = T>,
    {
        self.spend_tx.send_if_modified(|n| {
            let was_idle = *n == 0;
            *n += 1;
            was_idle
        });
        let _wait_guard = SpendWaitGuard {
            spend_tx: &self.spend_tx,
        };
        let _guard = self.spend_lock.lock().await;
        f().await
    }

    /// Lane 1: Execute an interactive WAL read immediately with zero contention.
    pub async fn run_read<F, T>(&self, f: F) -> Result<T, String>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        tokio::task::spawn_blocking(f)
            .await
            .map_err(|e| format!("read task failed: {e}"))
    }

    /// Wait until Lane 0 (`Spend`) is idle before proceeding with Lane 2/3 work.
    pub async fn wait_until_spend_idle(&self) {
        let mut rx = self.spend_rx.clone();
        while *rx.borrow_and_update() > 0 {
            if rx.changed().await.is_err() {
                break;
            }
        }
    }

    /// Lane 2: Execute pausable background chain sync only when no spend is active.
    pub async fn run_chain_sync<F, Fut, T>(&self, f: F) -> T
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = T>,
    {
        self.wait_until_spend_idle().await;
        f().await
    }

    /// Lane 3: Execute heavy CPU work (e.g. native Argon2id BRC-39) on a blocking OS thread
    /// only after any foreground spend finishes. Never blocks UI or Lane 1 reads.
    pub async fn run_maintenance_blocking<F, T>(&self, f: F) -> Result<T, String>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        self.wait_until_spend_idle().await;
        tokio::task::spawn_blocking(f)
            .await
            .map_err(|e| format!("maintenance task failed: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    #[tokio::test]
    async fn lane0_spend_pauses_lane3_while_lane1_read_runs_unblocked() {
        let sched = WorkScheduler::new();
        let maint_ran_during_spend = Arc::new(AtomicBool::new(false));
        let spend_holding = Arc::new(AtomicBool::new(false));

        let s1 = sched.clone();
        let sh1 = Arc::clone(&spend_holding);
        let spend_task = tokio::spawn(async move {
            s1.run_spend(|| async move {
                sh1.store(true, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(80)).await;
                sh1.store(false, Ordering::SeqCst);
            })
            .await;
        });

        tokio::time::sleep(Duration::from_millis(15)).await;
        assert!(sched.is_spend_active());

        // Lane 1 interactive read completes immediately while Spend is active.
        let read_val = sched.run_read(|| 42u64).await.unwrap();
        assert_eq!(read_val, 42);
        assert!(spend_holding.load(Ordering::SeqCst));

        // Lane 3 maintenance waits until Spend finishes.
        let s3 = sched.clone();
        let sh3 = Arc::clone(&spend_holding);
        let flag = Arc::clone(&maint_ran_during_spend);
        let maint_task = tokio::spawn(async move {
            s3.run_maintenance_blocking(move || {
                if sh3.load(Ordering::SeqCst) {
                    flag.store(true, Ordering::SeqCst);
                }
            })
            .await
            .unwrap();
        });

        spend_task.await.unwrap();
        maint_task.await.unwrap();
        assert!(!maint_ran_during_spend.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn cancelled_run_spend_releases_spend_flag_for_background_lanes() {
        let sched = WorkScheduler::new();
        let s = sched.clone();
        let handle = tokio::spawn(async move {
            s.run_spend(|| async {
                tokio::time::sleep(Duration::from_secs(60)).await;
            })
            .await;
        });
        tokio::time::sleep(Duration::from_millis(15)).await;
        assert!(sched.is_spend_active());
        handle.abort();
        let _ = handle.await;
        assert!(!sched.is_spend_active());
        // Lane 2 must immediately proceed without deadlocking.
        let ran = sched.run_chain_sync(|| async { true }).await;
        assert!(ran);
    }

    #[tokio::test]
    async fn overlapping_spends_never_publish_stale_idle_flag() {
        let sched = WorkScheduler::new();
        let active_spends = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let sync_ran_during_spend = Arc::new(AtomicBool::new(false));

        let mut handles = Vec::new();
        for _ in 0..8 {
            let s = sched.clone();
            let active = Arc::clone(&active_spends);
            handles.push(tokio::spawn(async move {
                for _ in 0..10 {
                    s.run_spend(|| async {
                        active.fetch_add(1, Ordering::SeqCst);
                        tokio::task::yield_now().await;
                        active.fetch_sub(1, Ordering::SeqCst);
                    })
                    .await;
                }
            }));
        }

        let s2 = sched.clone();
        let active2 = Arc::clone(&active_spends);
        let flag = Arc::clone(&sync_ran_during_spend);
        let sync_handle = tokio::spawn(async move {
            for _ in 0..20 {
                s2.run_chain_sync(|| async {
                    if active2.load(Ordering::SeqCst) > 0 {
                        flag.store(true, Ordering::SeqCst);
                    }
                })
                .await;
                tokio::task::yield_now().await;
            }
        });

        for h in handles {
            h.await.unwrap();
        }
        sync_handle.await.unwrap();
        assert!(!sched.is_spend_active());
        assert!(!sync_ran_during_spend.load(Ordering::SeqCst));
    }
}
