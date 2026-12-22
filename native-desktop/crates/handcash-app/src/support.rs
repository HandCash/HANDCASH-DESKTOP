// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Local Support & Troubleshooting knowledge base and strictly read-only wallet diagnostics.
//!
//! Enforces the wallet-layer boundary:
//! - `custody` (vault keys & recovery backup)
//! - `localState` (Toolbox SQLite/WAL, managed change, baskets, remittance)
//! - `chainIngest` (Refresh: network -> localState only; never restores BRC-39 history)
//! - `historyReplica` (BRC-39 backup / local write-once archive; separate from Refresh)
//! - `balanceView` (spendable / pending change / displayed totals from localState)

use crate::brc100_native::{pending_import_reviews, pending_permission_diagnostics, PendingPermissionsDiagnostics};
use crate::health::{dependency_health_alert, DependencyHealthSnapshot, HealthAlert, ProbeStatus};
use crate::machines::SettingSubpage;
use crate::state::{
    AppServices, SessionSummary, WalletSnapshot, APP_VERSION, BACKUP_CONFIRMED_KEY,
    SUGGESTED_HISTORY_BACKUP_BASE_URL,
};
use handcash_machines::support_assistant::SupportCategory;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FaqTopic {
    pub id: &'static str,
    pub title: &'static str,
    pub category: SupportCategory,
    pub wallet_layer: &'static str,
    pub summary: &'static str,
    pub body: &'static str,
    pub steps: &'static [&'static str],
    pub keywords: &'static [&'static str],
    pub related_setting: Option<SettingSubpage>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FaqMatch {
    pub topic: &'static FaqTopic,
    pub score: u32,
}

pub const FAQ_TOPICS: &[FaqTopic] = &[
    FaqTopic {
        id: "refresh-vs-history",
        title: "Refresh vs. History backup (BRC-39)",
        category: SupportCategory::WalletLayers,
        wallet_layer: "chainIngest / historyReplica",
        summary: "Dashboard Refresh only syncs on-chain state (chainIngest). It never pulls BRC-39 history or restores P2P remittance.",
        body: "HandCash keeps chain ingest and history replication strictly separate. Refresh reads the chain into your local Toolbox state, while History backup (BRC-39) is how P2P remittance, baskets, and managed-change history leave or return to a device. Recompose (history then chain) only runs during Unlock, History restore, or Pair Sync — never during Refresh.",
        steps: &[
            "Use Refresh (status pill) when waiting for an on-chain confirmation or incoming chain payment.",
            "Open Settings → History to check your BRC-39 backup host, last upload, or merge a .brc39 / BRC-38 backup file.",
            "Do not treat a missing cloud BRC-39 backup as being out of sync with the blockchain.",
        ],
        keywords: &[
            "refresh", "sync", "brc-39", "brc39", "history", "backup", "recompose",
            "chainingest", "historyreplica", "remittance", "managed change", "layers",
        ],
        related_setting: Some(SettingSubpage::HistoryBackup),
    },
    FaqTopic {
        id: "missing-balance-or-change",
        title: "Balance missing or pending change after restore",
        category: SupportCategory::SyncAndHistory,
        wallet_layer: "localState / balanceView",
        summary: "Spendable balance is read from localState; unconfirmed change or missing BRC-39 remittance can hide funds until merged.",
        body: "Your balance view separates spendable sats from pending change sats stored in your local Toolbox database. If you restored a vault on a new device without merging a BRC-39 history backup, P2P remittance and managed change will not appear from Refresh alone.",
        steps: &[
            "Open the Diagnostics tab here to inspect Spendable sats, Pending change sats, and UTXO count.",
            "If Pending change is non-zero, wait for the chain transaction to confirm and click the top status pill to Refresh.",
            "If you restored from a recovery phrase, merge your .brc39 or BRC-38 history backup in Settings → History (merge-only; existing outputs are never deleted).",
        ],
        keywords: &[
            "balance", "missing", "zero", "pending", "change", "utxo", "sats",
            "restore", "merge", "localstate", "balanceview",
        ],
        related_setting: Some(SettingSubpage::HistoryBackup),
    },
    FaqTopic {
        id: "multi-device-holding",
        title: "Account says 'On another device' (Multi-device holding)",
        category: SupportCategory::MultiDevice,
        wallet_layer: "localState / BRC-249",
        summary: "Devices share a vault by holding different accounts. Viewing is read-only; spending moves the account automatically.",
        body: "Account holding (BRC-249) is a cooperative signal between your own installs so two devices do not accidentally double-spend the same account. Every install keeps the keys. Selecting an account held elsewhere opens a read-only view with cached balance and no Toolbox. When you initiate a spend, HandCash requests a quiet device-to-device handover automatically.",
        steps: &[
            "You can view an account held on another device without moving it.",
            "Start a spend whenever you want to use that account here — handover happens automatically with no manual move button.",
            "If the other device is offline, HandCash waits briefly and then takes over cleanly without overwriting unbroadcast history.",
        ],
        keywords: &[
            "device", "multi-device", "holding", "another device", "handover",
            "move", "brc-249", "brc249", "double spend", "vault link",
        ],
        related_setting: Some(SettingSubpage::DeviceHandoff),
    },
    FaqTopic {
        id: "brc100-app-not-connecting",
        title: "Web app cannot connect to HandCash (BRC-100 bridge)",
        category: SupportCategory::Brc100Bridge,
        wallet_layer: "BRC-100 Bridge",
        summary: "Web apps talk to HandCash Desktop over the local BRC-100 HTTP/HTTPS bridge when the wallet is unlocked.",
        body: "HandCash Desktop exposes a local BRC-100 bridge so web apps can request identity, signatures, and actions with origin-scoped permissions. If an app cannot detect the wallet, check that the local bridge is online and no permission prompt is waiting.",
        steps: &[
            "Open the Diagnostics tab to verify the BRC-100 bridge is Online and see its local HTTP/HTTPS URLs.",
            "Make sure the wallet is unlocked (locked wallets defer BRC-100 requests).",
            "Check Pending BRC-100 requests in Diagnostics to see if an approval dialog is waiting for your decision.",
        ],
        keywords: &[
            "brc-100", "brc100", "bridge", "connect", "app", "web", "http",
            "https", "localhost", "3321", "origin", "permission",
        ],
        related_setting: Some(SettingSubpage::WalletHealth),
    },
    FaqTopic {
        id: "pending-permission-stuck",
        title: "App request is waiting or stuck",
        category: SupportCategory::Brc100Bridge,
        wallet_layer: "BRC-100 Bridge",
        summary: "Incoming BRC-100 Connect and Action requests queue in order until approved or declined.",
        body: "When multiple apps send BRC-100 requests at the same time, HandCash queues them one by one so you can review each origin and scope clearly. An unanswered request at the front of the queue holds later requests from the same or other origins.",
        steps: &[
            "Check Pending BRC-100 requests in the Diagnostics tab to see which origin is currently waiting.",
            "Return to the main dashboard or permission prompt to approve or decline the active request.",
            "If the requesting page was closed, declining the stale prompt immediately unblocks the queue.",
        ],
        keywords: &[
            "pending", "stuck", "waiting", "prompt", "queue", "approve",
            "decline", "permission", "action", "brc-100", "brc100",
        ],
        related_setting: None,
    },
    FaqTopic {
        id: "missing-collectable-or-item",
        title: "Missing 1Sat collectable or unproven item",
        category: SupportCategory::ItemsAndTokens,
        wallet_layer: "localState / BRC-150",
        summary: "1Sat items stay in the 1sat basket with BRC-150 provenance; missing items can be claimed by sender txid.",
        body: "Collectables and tokens are stored in your local 1sat basket. HandCash verifies full BRC-150 ancestry and marks indexer-only records as unproven until complete provenance is available. If a sender transferred an item directly on-chain without remittance delivery, you can scan and claim it by its 64-character transaction ID.",
        steps: &[
            "Open Settings → Recover from transaction and paste the sender's 64-character txid.",
            "Scanning only reads the chain; click Claim to add matching 1-sat outputs to your 1sat basket.",
            "Check Settings → Wallet health to verify the 1Sat indexer and chain probes are reachable.",
        ],
        keywords: &[
            "item", "collectable", "nft", "1sat", "token", "brc-150", "brc150",
            "unproven", "provenance", "txid", "claim", "recover",
        ],
        related_setting: Some(SettingSubpage::RecoverTx),
    },
    FaqTopic {
        id: "backup-vs-history",
        title: "Key slices & recovery phrase vs. History backup",
        category: SupportCategory::Recovery,
        wallet_layer: "custody / historyReplica",
        summary: "Your recovery backup (key slices recommended, or 24-word phrase) protects vault custody keys; your History backup preserves BRC-39 remittance and metadata.",
        body: "Custody (BRC-140 key slices — recommended — or your 24-word recovery phrase) proves ownership of your vault keys. History backup (BRC-39) stores encrypted transaction metadata, remittance, and managed-change history so a restored wallet does not lose P2P context.",
        steps: &[
            "Confirm your custody backup in Settings → Recovery backup (key slices recommended, or 24-word recovery phrase).",
            "Confirm your BRC-39 history backup in Settings → History so remittance can be restored on a new device.",
            "Check the Diagnostics tab to verify both custody and historyReplica layers show Confirmed.",
        ],
        keywords: &[
            "recovery", "phrase", "mnemonic", "seed", "brc-140", "shares",
            "custody", "backup", "history", "brc-39", "wipe",
        ],
        related_setting: Some(SettingSubpage::Backup),
    },
    FaqTopic {
        id: "wallet-health-degraded",
        title: "Upstream service degraded or offline",
        category: SupportCategory::SyncAndHistory,
        wallet_layer: "chainIngest",
        summary: "Check Wallet health probes to see which upstream host is slow or unreachable; local custody stays intact.",
        body: "HandCash Desktop is local-first. If a chain broadcaster, indexer, or history host is temporarily unreachable, your local vault keys and Toolbox SQLite store remain safe on this device. Refresh retries chain ingest once connectivity returns.",
        steps: &[
            "Open Settings → Wallet health or click Run check in Diagnostics to re-probe upstream services.",
            "If a probe reports Degraded or Offline, wait and retry — do not wipe the wallet.",
            "Open Settings → Session logs to inspect or copy redacted diagnostic logs.",
        ],
        keywords: &[
            "health", "offline", "degraded", "timeout", "network", "probe",
            "logs", "error", "unreachable", "broadcast",
        ],
        related_setting: Some(SettingSubpage::WalletHealth),
    },
    FaqTopic {
        id: "migration",
        title: "Migrating a legacy HandCash wallet (BRC-100)",
        category: SupportCategory::Brc100Bridge,
        wallet_layer: "custody / localState / BRC-100",
        summary: "Legacy migration transfers encrypted shares over the local BRC-100 bridge with explicit user approval, durable account-bound checkpoints, and post-migration backup checks.",
        body: "HandCash Desktop receives legacy shares over the authenticated local BRC-100 bridge only from allowlisted HandCash origins and only after you explicitly approve the one-time, expiring Packet F import prompt on a held account. Imported sources are sealed to the active account on disk with restart-safe scan and sweep checkpoints. Missing 1Sat items without remittance can be claimed by 64-char txid in Settings → Recover from transaction, and after migrating you should confirm both Custody backup and BRC-39 History backup (Refresh does not back up history).",
        steps: &[
            "Verify in Diagnostics that the BRC-100 bridge is Online, the active account is Held here, and no stale permission prompt is blocking the queue.",
            "Approve the import review prompt when initiated from handcash.io, then open Settings → Import to scan and sweep coins.",
            "If a 1Sat item arrived without remittance, use Settings → Recover from transaction with its 64-char txid.",
            "After migration completes, confirm both Custody backup (Settings → Backup) and BRC-39 History backup (Settings → History).",
        ],
        keywords: &[
            "migration", "migrate", "legacy", "import", "xprv", "sweep", "packet f",
            "brc-100", "brc100", "stuck", "partial", "checkpoint",
        ],
        related_setting: Some(SettingSubpage::Import),
    },
];

pub fn find_faq_topic(id: &str) -> Option<&'static FaqTopic> {
    FAQ_TOPICS.iter().find(|t| t.id == id)
}

/// Tokenize and keyword-match the integrated FAQ, filtered by `category` and sorted by relevance.
pub fn search_faq(query: &str, category: SupportCategory) -> Vec<FaqMatch> {
    let tokens: Vec<String> = query
        .split(|c: char| !c.is_alphanumeric() && c != '-')
        .map(|s| s.trim_matches('-').to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();

    let mut matches = Vec::new();
    for topic in FAQ_TOPICS {
        if category != SupportCategory::All && topic.category != category {
            continue;
        }
        if tokens.is_empty() {
            matches.push(FaqMatch { topic, score: 1 });
            continue;
        }
        let title_lc = topic.title.to_ascii_lowercase();
        let summary_lc = topic.summary.to_ascii_lowercase();
        let body_lc = topic.body.to_ascii_lowercase();
        let layer_lc = topic.wallet_layer.to_ascii_lowercase();
        let mut score = 0u32;
        let mut matched_tokens = 0usize;
        for tok in &tokens {
            let mut tok_score = 0u32;
            if topic.keywords.iter().any(|k| *k == tok) {
                tok_score += 12;
            } else if topic.keywords.iter().any(|k| k.contains(tok.as_str())) {
                tok_score += 7;
            }
            if title_lc.contains(tok.as_str()) {
                tok_score += 10;
            }
            if layer_lc.contains(tok.as_str()) {
                tok_score += 6;
            }
            if summary_lc.contains(tok.as_str()) {
                tok_score += 4;
            }
            if body_lc.contains(tok.as_str()) {
                tok_score += 2;
            }
            if topic
                .steps
                .iter()
                .any(|step| step.to_ascii_lowercase().contains(tok.as_str()))
            {
                tok_score += 2;
            }
            if tok_score > 0 {
                matched_tokens += 1;
                score += tok_score;
            }
        }
        if matched_tokens > 0 {
            if matched_tokens == tokens.len() && tokens.len() > 1 {
                score += 8;
            }
            matches.push(FaqMatch { topic, score });
        }
    }
    matches.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.topic.title.cmp(b.topic.title)));
    matches
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagnosticTone {
    Ok,
    Warn,
    Error,
    Muted,
}

impl DiagnosticTone {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warn => "warn",
            Self::Error => "error",
            Self::Muted => "muted",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WalletLayerStatus {
    pub id: &'static str,
    pub label: &'static str,
    pub status: String,
    pub detail: String,
    pub tone: DiagnosticTone,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiagnosticFinding {
    pub id: &'static str,
    pub title: String,
    pub detail: String,
    pub tone: DiagnosticTone,
    pub faq_topic_id: Option<&'static str>,
    pub setting: Option<SettingSubpage>,
}

/// Complete strictly read-only local diagnostic snapshot (no private keys, no handle/identity).
#[derive(Clone, Debug, PartialEq)]
pub struct SupportDiagnostics {
    pub app_version: String,
    pub chain: String,
    pub derivation: String,
    pub account_index: u32,
    pub toolbox_db_name: String,
    pub engine_phase: u64,
    pub engine_generation: u64,
    pub spendable_sats: u64,
    pub pending_change_sats: u64,
    pub displayed_sats: u64,
    pub spendable_utxo_count: u64,
    pub item_count: u64,
    pub activity_total: u64,
    pub bridge_online: bool,
    pub bridge_http_url: String,
    pub bridge_https_url: String,
    pub held_here: bool,
    pub total_accounts: usize,
    pub held_elsewhere_count: usize,
    pub custody_backup_confirmed: bool,
    pub history_backup_confirmed: bool,
    pub history_backup_host: String,
    pub history_last_uploaded_at: Option<i64>,
    pub history_last_error: Option<String>,
    pub local_brc39_archives: usize,
    pub health: DependencyHealthSnapshot,
    pub health_alert: HealthAlert,
    pub pending_brc100: PendingPermissionsDiagnostics,
    pub layers: Vec<WalletLayerStatus>,
    pub findings: Vec<DiagnosticFinding>,
}

/// Collect strictly read-only local wallet diagnostics from `AppServices` and `WalletSnapshot`.
/// Never mutates vault state, holding records, SQLite, or triggers network writes.
pub fn collect_local_diagnostics(
    services: &AppServices,
    profile: &SessionSummary,
    snap: &WalletSnapshot,
) -> SupportDiagnostics {
    let health = services.dependency_health();
    let health_alert = dependency_health_alert(&health);
    let pending_brc100 = pending_permission_diagnostics();
    let accounts = services.list_vault_accounts();
    let total_accounts = accounts.len().max(1);
    let held_here = accounts
        .iter()
        .find(|a| a.index == profile.account_index)
        .map(|a| a.held_here)
        .unwrap_or(true);
    let held_elsewhere_count = accounts.iter().filter(|a| !a.held_here).count();

    let custody_backup_confirmed = services
        .durable
        .get(BACKUP_CONFIRMED_KEY)
        .as_deref()
        == Some("1");
    let history_backup_confirmed = services.is_history_backup_confirmed();
    let history_prefs = services.load_history_backup_prefs();
    let history_backup_host = if history_prefs.base_url.trim().is_empty() {
        SUGGESTED_HISTORY_BACKUP_BASE_URL.to_string()
    } else {
        history_prefs.base_url.clone()
    };
    let local_brc39_archives = services.list_local_brc39_archive().len();

    let chain_probe_summary = if health.probes.is_empty() {
        "Not checked yet (click Run check)".to_string()
    } else {
        health.summary.clone()
    };
    let chain_tone = match health_alert {
        HealthAlert::Unknown => DiagnosticTone::Muted,
        HealthAlert::Ok => DiagnosticTone::Ok,
        HealthAlert::Warn => DiagnosticTone::Warn,
        HealthAlert::Error => DiagnosticTone::Error,
    };

    let history_tone = if history_prefs.last_error.is_some() {
        DiagnosticTone::Warn
    } else if history_backup_confirmed || local_brc39_archives > 0 {
        DiagnosticTone::Ok
    } else {
        DiagnosticTone::Muted
    };
    let history_status = if history_prefs.last_error.is_some() {
        "Error".to_string()
    } else if history_backup_confirmed {
        "Backed up".to_string()
    } else if local_brc39_archives > 0 {
        format!("{local_brc39_archives} local")
    } else {
        "Not backed up".to_string()
    };
    let history_detail = if let Some(ref err) = history_prefs.last_error {
        format!("Separate from Refresh · host {history_backup_host} · last error: {err}")
    } else {
        format!(
            "Separate from Refresh · host {history_backup_host} · {local_brc39_archives} local BRC-39 archive(s)"
        )
    };

    let layers = vec![
        WalletLayerStatus {
            id: "custody",
            label: "Custody (vault keys)",
            status: if custody_backup_confirmed {
                "Backed up".into()
            } else {
                "Backup needed".into()
            },
            detail: format!(
                "Unlocked · account #{} · {} · {} · phrase {}",
                profile.account_index,
                profile.chain,
                profile.derivation,
                if profile.has_mnemonic { "present" } else { "root-key only" }
            ),
            tone: if custody_backup_confirmed {
                DiagnosticTone::Ok
            } else {
                DiagnosticTone::Warn
            },
        },
        WalletLayerStatus {
            id: "localState",
            label: "Local state (Toolbox SQLite)",
            status: if held_here {
                "Held here".into()
            } else {
                "On another device".into()
            },
            detail: format!(
                "{} · phase {} gen {} · {} UTXOs · {} 1Sat items · {} activity rows",
                profile.toolbox_db_name,
                snap.engine_phase,
                snap.engine_generation,
                snap.balance.spendable_utxo_count,
                snap.balance.item_count,
                snap.activity_total,
            ),
            tone: if held_here {
                DiagnosticTone::Ok
            } else {
                DiagnosticTone::Warn
            },
        },
        WalletLayerStatus {
            id: "chainIngest",
            label: "Chain ingest (Refresh only)",
            status: match health_alert {
                HealthAlert::Ok => "Healthy".into(),
                HealthAlert::Unknown => "Idle".into(),
                HealthAlert::Warn => "Degraded".into(),
                HealthAlert::Error => "Issue".into(),
            },
            detail: format!(
                "{chain_probe_summary} · Refresh syncs on-chain state only and never pulls BRC-39 history."
            ),
            tone: chain_tone,
        },
        WalletLayerStatus {
            id: "historyReplica",
            label: "History replica (BRC-39 backup)",
            status: history_status,
            detail: history_detail,
            tone: history_tone,
        },
        WalletLayerStatus {
            id: "balanceView",
            label: "Balance view (from localState)",
            status: format!("{} sats", snap.balance.displayed_sats),
            detail: format!(
                "Spendable: {} sats · Pending change: {} sats",
                snap.balance.spendable_sats, snap.balance.pending_change_sats,
            ),
            tone: if snap.balance.pending_change_sats > 0 {
                DiagnosticTone::Warn
            } else {
                DiagnosticTone::Ok
            },
        },
    ];

    let mut findings = Vec::new();
    if !snap.bridge_online {
        findings.push(DiagnosticFinding {
            id: "bridge-offline",
            title: "Local BRC-100 bridge is offline".into(),
            detail: "Web apps cannot connect until the local bridge listener is running.".into(),
            tone: DiagnosticTone::Error,
            faq_topic_id: Some("brc100-app-not-connecting"),
            setting: Some(SettingSubpage::WalletHealth),
        });
    }
    if pending_brc100.total_count() > 0 {
        let active_host = pending_brc100
            .active
            .as_ref()
            .map(|p| p.origin_host.as_str())
            .unwrap_or("an app");
        findings.push(DiagnosticFinding {
            id: "pending-brc100",
            title: format!(
                "{} pending BRC-100 request(s) waiting",
                pending_brc100.total_count()
            ),
            detail: format!("Front of queue: {active_host}. Approve or decline the prompt to unblock queued requests."),
            tone: DiagnosticTone::Warn,
            faq_topic_id: Some("pending-permission-stuck"),
            setting: None,
        });
    }
    if !held_here {
        findings.push(DiagnosticFinding {
            id: "account-held-elsewhere",
            title: "Active account is held on another device".into(),
            detail: "Viewing is read-only; starting a spend requests an automatic handover.".into(),
            tone: DiagnosticTone::Warn,
            faq_topic_id: Some("multi-device-holding"),
            setting: Some(SettingSubpage::DeviceHandoff),
        });
    }
    if !custody_backup_confirmed {
        findings.push(DiagnosticFinding {
            id: "custody-backup-missing",
            title: "Recovery backup not confirmed".into(),
            detail: "Back up your vault key slices (recommended) or 24-word recovery phrase so you can recover custody keys.".into(),
            tone: DiagnosticTone::Warn,
            faq_topic_id: Some("backup-vs-history"),
            setting: Some(SettingSubpage::Backup),
        });
    }
    if let Some(ref err) = history_prefs.last_error {
        findings.push(DiagnosticFinding {
            id: "history-backup-error",
            title: "Last BRC-39 history backup reported an error".into(),
            detail: err.clone(),
            tone: DiagnosticTone::Warn,
            faq_topic_id: Some("refresh-vs-history"),
            setting: Some(SettingSubpage::HistoryBackup),
        });
    } else if !history_backup_confirmed && local_brc39_archives == 0 {
        findings.push(DiagnosticFinding {
            id: "history-backup-not-set",
            title: "No BRC-39 history backup recorded yet".into(),
            detail: "Refresh does not back up P2P remittance or managed change. Configure History backup to preserve it.".into(),
            tone: DiagnosticTone::Muted,
            faq_topic_id: Some("refresh-vs-history"),
            setting: Some(SettingSubpage::HistoryBackup),
        });
    }
    if snap.balance.pending_change_sats > 0 {
        findings.push(DiagnosticFinding {
            id: "pending-change",
            title: format!("Pending change: {} sats", snap.balance.pending_change_sats),
            detail: "Unconfirmed change outputs are tracked in localState until confirmed on-chain.".into(),
            tone: DiagnosticTone::Muted,
            faq_topic_id: Some("missing-balance-or-change"),
            setting: None,
        });
    }
    let degraded_probes: Vec<&str> = health
        .probes
        .iter()
        .filter(|p| matches!(p.status, ProbeStatus::Degraded | ProbeStatus::Down))
        .map(|p| p.label)
        .collect();
    if !degraded_probes.is_empty() {
        findings.push(DiagnosticFinding {
            id: "upstream-degraded",
            title: format!("Upstream service issue: {}", degraded_probes.join(", ")),
            detail: "Local custody and Toolbox state remain intact; retry when upstream recovers.".into(),
            tone: match health_alert {
                HealthAlert::Error => DiagnosticTone::Error,
                _ => DiagnosticTone::Warn,
            },
            faq_topic_id: Some("wallet-health-degraded"),
            setting: Some(SettingSubpage::WalletHealth),
        });
    }
    let pending_imports = pending_import_reviews();
    if !pending_imports.is_empty() {
        findings.push(DiagnosticFinding {
            id: "migration-review-pending",
            title: format!("{} encrypted import review(s) awaiting approval", pending_imports.len()),
            detail: "Approve or decline the active import permission prompt to complete or cancel the migration.".into(),
            tone: DiagnosticTone::Warn,
            faq_topic_id: Some("migration"),
            setting: Some(SettingSubpage::Import),
        });
    }
    let active_scope = crate::legacy_import::AccountScope::from_summary(profile);
    let saved_legacy = crate::legacy_import::list_sources_for_account(services, &active_scope);
    let unswept_sats: u64 = saved_legacy.iter().map(|s| s.cash_sats()).sum();
    let unconfirmed_sweeps: usize = saved_legacy
        .iter()
        .flat_map(|s| s.checkpoint.signed_sweeps.iter())
        .filter(|r| !r.broadcast_confirmed)
        .count();
    if unswept_sats > 0 || unconfirmed_sweeps > 0 {
        findings.push(DiagnosticFinding {
            id: "migration-incomplete",
            title: format!("Legacy migration has {} unswept sats ({} pending sweep(s))", unswept_sats, unconfirmed_sweeps),
            detail: "Open Settings → Import to finish scanning/sweeping, then confirm Custody and BRC-39 History backups.".into(),
            tone: DiagnosticTone::Warn,
            faq_topic_id: Some("migration"),
            setting: Some(SettingSubpage::Import),
        });
    }

    SupportDiagnostics {
        app_version: APP_VERSION.to_string(),
        chain: profile.chain.clone(),
        derivation: profile.derivation.clone(),
        account_index: profile.account_index,
        toolbox_db_name: profile.toolbox_db_name.clone(),
        engine_phase: snap.engine_phase,
        engine_generation: snap.engine_generation,
        spendable_sats: snap.balance.spendable_sats,
        pending_change_sats: snap.balance.pending_change_sats,
        displayed_sats: snap.balance.displayed_sats,
        spendable_utxo_count: snap.balance.spendable_utxo_count,
        item_count: snap.balance.item_count,
        activity_total: snap.activity_total,
        bridge_online: snap.bridge_online,
        bridge_http_url: snap.bridge_http_url.clone(),
        bridge_https_url: snap.bridge_https_url.clone(),
        held_here,
        total_accounts,
        held_elsewhere_count,
        custody_backup_confirmed,
        history_backup_confirmed,
        history_backup_host,
        history_last_uploaded_at: history_prefs.last_uploaded_at,
        history_last_error: history_prefs.last_error,
        local_brc39_archives,
        health,
        health_alert,
        pending_brc100,
        layers,
        findings,
    }
}

/// Format a copyable, identity-free diagnostic summary (no handle, identity key, address, or secrets).
pub fn format_diagnostics_report(diag: &SupportDiagnostics) -> String {
    let mut out = String::new();
    out.push_str(&format!("HandCash Desktop Diagnostics (v{})\n", diag.app_version));
    out.push_str(&format!(
        "Account: #{} | Chain: {} | Derivation: {} | Holding: {}\n",
        diag.account_index,
        diag.chain,
        diag.derivation,
        if diag.held_here { "here" } else { "elsewhere" }
    ));
    out.push_str(&format!(
        "Engine: phase {} gen {} | UTXOs: {} | 1Sat items: {} | Activity: {}\n",
        diag.engine_phase,
        diag.engine_generation,
        diag.spendable_utxo_count,
        diag.item_count,
        diag.activity_total,
    ));
    out.push_str(&format!(
        "BalanceView: displayed={} sats | spendable={} sats | pendingChange={} sats\n",
        diag.displayed_sats, diag.spendable_sats, diag.pending_change_sats
    ));
    out.push_str(&format!(
        "BRC-100 Bridge: {} ({}) | Pending requests: {}\n",
        if diag.bridge_online { "online" } else { "offline" },
        diag.bridge_http_url,
        diag.pending_brc100.total_count()
    ));
    out.push_str(&format!(
        "Custody backup confirmed: {} | History (BRC-39) confirmed: {} | Local archives: {}\n",
        diag.custody_backup_confirmed, diag.history_backup_confirmed, diag.local_brc39_archives
    ));
    out.push_str("\nWallet Layers:\n");
    for layer in &diag.layers {
        out.push_str(&format!("- {}: [{}] {}\n", layer.id, layer.status, layer.detail));
    }
    if !diag.health.probes.is_empty() {
        out.push_str("\nNetwork & Upstream Probes:\n");
        for probe in &diag.health.probes {
            out.push_str(&format!(
                "- {}: [{}] {}\n",
                probe.label,
                probe.status.label(),
                probe.detail
            ));
        }
    }
    if !diag.findings.is_empty() {
        out.push_str("\nFindings:\n");
        for f in &diag.findings {
            out.push_str(&format!("- {}: {}\n", f.title, f.detail));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn faq_keyword_search_matches_refresh_vs_history_and_brc100() {
        let hits = search_faq("brc-39 refresh", SupportCategory::All);
        assert!(!hits.is_empty());
        assert_eq!(hits[0].topic.id, "refresh-vs-history");

        let bridge_hits = search_faq("bridge 3321", SupportCategory::All);
        assert!(!bridge_hits.is_empty());
        assert_eq!(bridge_hits[0].topic.id, "brc100-app-not-connecting");

        let cat_hits = search_faq("", SupportCategory::MultiDevice);
        assert_eq!(cat_hits.len(), 1);
        assert_eq!(cat_hits[0].topic.id, "multi-device-holding");
    }

    #[test]
    fn faq_never_conflates_refresh_with_brc39_history() {
        let topic = find_faq_topic("refresh-vs-history").expect("refresh-vs-history topic");
        assert!(topic.summary.contains("chainIngest"));
        assert!(topic.summary.contains("never pulls BRC-39"));
    }

    #[test]
    fn diagnostics_report_excludes_identity_and_separates_layers() {
        let diag = SupportDiagnostics {
            app_version: "1.3.718".into(),
            chain: "main".into(),
            derivation: "brc157".into(),
            account_index: 0,
            toolbox_db_name: "handcash-toolbox-0".into(),
            engine_phase: 2,
            engine_generation: 1,
            spendable_sats: 1000,
            pending_change_sats: 250,
            displayed_sats: 1250,
            spendable_utxo_count: 2,
            item_count: 3,
            activity_total: 10,
            bridge_online: true,
            bridge_http_url: "http://127.0.0.1:3321".into(),
            bridge_https_url: "https://127.0.0.1:3322".into(),
            held_here: true,
            total_accounts: 1,
            held_elsewhere_count: 0,
            custody_backup_confirmed: true,
            history_backup_confirmed: false,
            history_backup_host: SUGGESTED_HISTORY_BACKUP_BASE_URL.into(),
            history_last_uploaded_at: None,
            history_last_error: None,
            local_brc39_archives: 1,
            health: DependencyHealthSnapshot::default(),
            health_alert: HealthAlert::Unknown,
            pending_brc100: PendingPermissionsDiagnostics::default(),
            layers: vec![
                WalletLayerStatus {
                    id: "chainIngest",
                    label: "Chain ingest (Refresh only)",
                    status: "Idle".into(),
                    detail: "Refresh syncs on-chain state only and never pulls BRC-39 history.".into(),
                    tone: DiagnosticTone::Muted,
                },
                WalletLayerStatus {
                    id: "historyReplica",
                    label: "History replica (BRC-39 backup)",
                    status: "1 local".into(),
                    detail: "Separate from Refresh".into(),
                    tone: DiagnosticTone::Ok,
                },
            ],
            findings: vec![],
        };
        let report = format_diagnostics_report(&diag);
        assert!(report.contains("chainIngest"));
        assert!(report.contains("historyReplica"));
        assert!(report.contains("Pending requests: 0"));
        assert!(!report.contains("handle"));
    }

    #[test]
    fn collect_local_diagnostics_and_support_panel_ssr_work_read_only() {
        use dioxus::prelude::*;
        use std::time::{SystemTime, UNIX_EPOCH};

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-support-test-{nanos}"));
        let services = AppServices::open_in(dir.clone(), false).expect("AppServices::open_in");
        let profile = SessionSummary {
            handle: "$alice".into(),
            chain: "main".into(),
            address: "1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa".into(),
            identity_key: "02deadbeef".into(),
            account_id: "acct-0".into(),
            account_index: 0,
            toolbox_db_name: "handcash-toolbox-0".into(),
            generation: 1,
            has_mnemonic: true,
            derivation: "brc157".into(),
        };
        let snap = services.read_snapshot();
        let diag = collect_local_diagnostics(&services, &profile, &snap);
        let layer_ids: Vec<&str> = diag.layers.iter().map(|l| l.id).collect();
        assert_eq!(
            layer_ids,
            vec!["custody", "localState", "chainIngest", "historyReplica", "balanceView"]
        );
        let report = format_diagnostics_report(&diag);
        assert!(!report.contains("$alice"));
        assert!(!report.contains("02deadbeef"));
        assert!(!report.contains("1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa"));

        #[component]
        fn Harness(profile: SessionSummary, snap: WalletSnapshot) -> Element {
            let nav_child = use_signal(|| Option::<crate::machines::NavChild>::None);
            let toast = use_signal(|| Option::<crate::machines::ToastNotice>::None);
            rsx! {
                crate::ui::support::SupportAssistantPanel {
                    profile,
                    snap,
                    nav_child,
                    toast,
                }
            }
        }

        let mut dom = VirtualDom::new_with_props(Harness, HarnessProps { profile, snap });
        dom.provide_root_context(services);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("data-aeon-scope=\"support-assistant\""));
        assert!(html.contains("data-aeon-state=\"browsingFaq\""));
        assert!(html.contains("Refresh vs. History backup (BRC-39)"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
