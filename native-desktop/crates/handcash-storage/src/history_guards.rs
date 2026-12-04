// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Isolated empty-local x remote-BRC-39 edge case, thin-overwrite guard, and
//! replace-from-cloud verdict.
//! 1:1 port of `src/wallet/historyEmptyGuard.ts` and `src/wallet/historyReplaceGuard.ts`.

/// Remote blobs smaller than this are treated as empty stubs (safe to replace).
pub const MIN_REMOTE_BYTES_TO_PROTECT: usize = 256;

/// Allow tiny balance drift (fees / rounding) before treating local as thinner.
pub const SPENDABLE_COMPARE_MARGIN_SATS: u64 = 2_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryOverwriteDecision {
    pub refuse_push: bool,
    pub reason: Option<String>,
}

impl HistoryOverwriteDecision {
    pub fn allow() -> Self {
        Self {
            refuse_push: false,
            reason: None,
        }
    }

    pub fn refuse(reason: impl Into<String>) -> Self {
        Self {
            refuse_push: true,
            reason: Some(reason.into()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmptyHistoryOverwriteArgs {
    pub remote_exists: bool,
    pub remote_bytes: Option<usize>,
    pub local_looks_empty: bool,
    pub force: bool,
}

/// True when auto-sync must not PUT empty localState over a protected remote BRC-39.
pub fn decide_empty_history_overwrite(args: EmptyHistoryOverwriteArgs) -> HistoryOverwriteDecision {
    if args.force || !args.local_looks_empty {
        return HistoryOverwriteDecision::allow();
    }
    let remote_protected = args.remote_exists
        && args
            .remote_bytes
            .is_none_or(|b| b >= MIN_REMOTE_BYTES_TO_PROTECT);
    if !remote_protected {
        return HistoryOverwriteDecision::allow();
    }
    HistoryOverwriteDecision::refuse("refuse empty localState overwrite of remote BRC-39")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThinHistoryOverwriteArgs {
    pub local_spendable_sats: u64,
    pub local_action_count: u64,
    pub remote_spendable_sats: Option<u64>,
    pub remote_action_count: Option<u64>,
    pub high_water_spendable_sats: Option<u64>,
    pub high_water_action_count: Option<u64>,
    pub force: bool,
    pub margin_sats: Option<u64>,
}

/// Refuse auto-push when local managed spendable is thinner than a known richer
/// baseline, unless `local_action_count` proves coins were spent (dispensed).
pub fn decide_thin_history_overwrite(args: ThinHistoryOverwriteArgs) -> HistoryOverwriteDecision {
    if args.force {
        return HistoryOverwriteDecision::allow();
    }
    let margin = args.margin_sats.unwrap_or(SPENDABLE_COMPARE_MARGIN_SATS);
    let local_sats = args.local_spendable_sats;
    let local_actions = args.local_action_count;

    let against = |baseline_sats: Option<u64>,
                   baseline_actions: Option<u64>,
                   label: &str| -> Option<HistoryOverwriteDecision> {
        let rich = baseline_sats?;
        if local_sats.saturating_add(margin) >= rich {
            return None;
        }
        if let Some(prior_actions) = baseline_actions {
            if local_actions > prior_actions {
                return None;
            }
        }
        let prior_label = baseline_actions
            .map(|n| n.to_string())
            .unwrap_or_else(|| "?".into());
        Some(HistoryOverwriteDecision::refuse(format!(
            "refuse thin local overwrite of {label} (local {local_sats} sats / {local_actions} actions vs {rich} sats / {prior_label} actions)"
        )))
    };

    if let Some(vs_remote) = against(
        args.remote_spendable_sats,
        args.remote_action_count,
        "richer remote BRC-39",
    ) {
        return vs_remote;
    }
    if let Some(vs_high) = against(
        args.high_water_spendable_sats,
        args.high_water_action_count,
        "spendable high-water",
    ) {
        return vs_high;
    }
    HistoryOverwriteDecision::allow()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryPushArgs {
    pub remote_exists: bool,
    pub remote_bytes: Option<usize>,
    pub local_looks_empty: bool,
    pub local_spendable_sats: u64,
    pub local_action_count: u64,
    pub remote_spendable_sats: Option<u64>,
    pub remote_action_count: Option<u64>,
    pub high_water_spendable_sats: Option<u64>,
    pub high_water_action_count: Option<u64>,
    pub force: bool,
}

/// Empty-local + incomplete-richness + thin-overwrite in one fail-closed decision.
pub fn decide_history_push(args: HistoryPushArgs) -> HistoryOverwriteDecision {
    let empty = decide_empty_history_overwrite(EmptyHistoryOverwriteArgs {
        remote_exists: args.remote_exists,
        remote_bytes: args.remote_bytes,
        local_looks_empty: args.local_looks_empty,
        force: args.force,
    });
    if empty.refuse_push {
        return empty;
    }

    let protected_remote = args.remote_exists
        && args
            .remote_bytes
            .is_none_or(|b| b >= MIN_REMOTE_BYTES_TO_PROTECT);
    if !args.force
        && protected_remote
        && (args.remote_spendable_sats.is_none() || args.remote_action_count.is_none())
    {
        return HistoryOverwriteDecision::refuse(
            "refuse overwrite of remote BRC-39 with incomplete richness metadata",
        );
    }

    decide_thin_history_overwrite(ThinHistoryOverwriteArgs {
        local_spendable_sats: args.local_spendable_sats,
        local_action_count: args.local_action_count,
        remote_spendable_sats: args.remote_spendable_sats,
        remote_action_count: args.remote_action_count,
        high_water_spendable_sats: args.high_water_spendable_sats,
        high_water_action_count: args.high_water_action_count,
        force: args.force,
        margin_sats: None,
    })
}

/// Reasons that may pull remote into an empty localState.
pub fn allow_empty_local_history_pull(reason: &str) -> bool {
    matches!(
        reason,
        "unlock"
            | "create"
            | "restore"
            | "recompose"
            | "account-switch"
            | "restore-url"
            | "import-file"
            | "pair-sync"
    )
}

// ─── historyReplaceGuard.ts ─────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CloudHistoryMeta {
    pub exists: bool,
    pub exported_at: Option<i64>,
    pub spendable_sats: Option<u64>,
    pub action_count: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalHistoryMeta {
    pub action_count: u64,
    pub spendable_sats: u64,
    pub default_output_count: u64,
    pub looks_empty: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplaceVerdict {
    Allowed,
    Refused { reason: String },
}

fn format_with_commas(n: u64) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

/// Replace from cloud is allowed only when the cloud copy is known to hold at
/// least as many actions and as many spendable sats as this device.
pub fn replace_from_cloud_verdict(
    remote: Option<CloudHistoryMeta>,
    local: Option<LocalHistoryMeta>,
) -> ReplaceVerdict {
    let Some(remote) = remote else {
        return ReplaceVerdict::Refused {
            reason: "History host unreachable".into(),
        };
    };
    if !remote.exists {
        return ReplaceVerdict::Refused {
            reason: "No cloud copy yet".into(),
        };
    }
    let Some(local) = local else {
        return ReplaceVerdict::Refused {
            reason: "This device’s history could not be read".into(),
        };
    };
    let (Some(remote_actions), Some(remote_sats)) = (remote.action_count, remote.spendable_sats)
    else {
        return ReplaceVerdict::Refused {
            reason: "The cloud copy does not report its size; restore merges instead".into(),
        };
    };
    if local.action_count > remote_actions {
        let extra = local.action_count - remote_actions;
        let suffix = if extra == 1 { "" } else { "s" };
        return ReplaceVerdict::Refused {
            reason: format!(
                "This device has {} action{suffix} the cloud copy lacks. Back up first.",
                format_with_commas(extra)
            ),
        };
    }
    if local.spendable_sats > remote_sats {
        let extra = local.spendable_sats - remote_sats;
        return ReplaceVerdict::Refused {
            reason: format!(
                "This device holds {} more spendable sats than the cloud copy. Back up first.",
                format_with_commas(extra)
            ),
        };
    }
    ReplaceVerdict::Allowed
}

/// One line per side, e.g. `"12 actions · 4,000 sats"`.
pub fn describe_history_side(
    side: Option<(Option<u64>, Option<u64>)>,
) -> String {
    let Some((action_count, spendable_sats)) = side else {
        return "Unknown".into();
    };
    let actions = match action_count {
        None => "? actions".into(),
        Some(n) => format!("{} actions", format_with_commas(n)),
    };
    let sats = match spendable_sats {
        None => "unknown balance".into(),
        Some(n) => format!("{} sats", format_with_commas(n)),
    };
    format!("{actions} · {sats}")
}

#[cfg(test)]
mod tests {
    use super::*;

    // Ported 1:1 from `src/wallet/historyEmptyGuard.test.ts`
    #[test]
    fn empty_history_overwrite_guard_matches_ts() {
        let d = decide_empty_history_overwrite(EmptyHistoryOverwriteArgs {
            remote_exists: true,
            remote_bytes: Some(10_000),
            local_looks_empty: true,
            force: false,
        });
        assert!(d.refuse_push);
        assert!(d.reason.as_deref().unwrap().to_ascii_lowercase().contains("refuse empty"));

        assert!(!decide_empty_history_overwrite(EmptyHistoryOverwriteArgs {
            remote_exists: true,
            remote_bytes: Some(10_000),
            local_looks_empty: false,
            force: false,
        })
        .refuse_push);

        assert!(!decide_empty_history_overwrite(EmptyHistoryOverwriteArgs {
            remote_exists: false,
            remote_bytes: None,
            local_looks_empty: true,
            force: false,
        })
        .refuse_push);

        assert!(!decide_empty_history_overwrite(EmptyHistoryOverwriteArgs {
            remote_exists: true,
            remote_bytes: Some(MIN_REMOTE_BYTES_TO_PROTECT - 1),
            local_looks_empty: true,
            force: false,
        })
        .refuse_push);

        assert!(!decide_empty_history_overwrite(EmptyHistoryOverwriteArgs {
            remote_exists: true,
            remote_bytes: Some(10_000),
            local_looks_empty: true,
            force: true,
        })
        .refuse_push);
    }

    #[test]
    fn thin_history_overwrite_guard_matches_ts() {
        let d = decide_thin_history_overwrite(ThinHistoryOverwriteArgs {
            local_spendable_sats: 91_024,
            local_action_count: 32,
            remote_spendable_sats: Some(1_127_770),
            remote_action_count: Some(40),
            high_water_spendable_sats: None,
            high_water_action_count: None,
            force: false,
            margin_sats: None,
        });
        assert!(d.refuse_push);
        assert!(d.reason.as_deref().unwrap().contains("richer remote"));

        // Allows spend-down when action count rises
        assert!(!decide_thin_history_overwrite(ThinHistoryOverwriteArgs {
            local_spendable_sats: 100_000,
            local_action_count: 41,
            remote_spendable_sats: Some(1_127_770),
            remote_action_count: Some(40),
            high_water_spendable_sats: Some(1_127_770),
            high_water_action_count: Some(40),
            force: false,
            margin_sats: None,
        })
        .refuse_push);

        // Refuses drop below high-water without new spends
        let hw = decide_thin_history_overwrite(ThinHistoryOverwriteArgs {
            local_spendable_sats: 91_024,
            local_action_count: 32,
            remote_spendable_sats: None,
            remote_action_count: None,
            high_water_spendable_sats: Some(1_127_770),
            high_water_action_count: Some(40),
            force: false,
            margin_sats: None,
        });
        assert!(hw.refuse_push);
        assert!(hw.reason.as_deref().unwrap().contains("high-water"));

        // Allows within margin of richer baseline
        let rich = 100_000;
        assert!(!decide_thin_history_overwrite(ThinHistoryOverwriteArgs {
            local_spendable_sats: rich - SPENDABLE_COMPARE_MARGIN_SATS,
            local_action_count: 10,
            remote_spendable_sats: Some(rich),
            remote_action_count: Some(10),
            high_water_spendable_sats: None,
            high_water_action_count: None,
            force: false,
            margin_sats: None,
        })
        .refuse_push);

        // Allows forced manual overwrite
        assert!(!decide_thin_history_overwrite(ThinHistoryOverwriteArgs {
            local_spendable_sats: 1,
            local_action_count: 1,
            remote_spendable_sats: Some(1_000_000),
            remote_action_count: Some(50),
            high_water_spendable_sats: Some(1_000_000),
            high_water_action_count: Some(50),
            force: true,
            margin_sats: None,
        })
        .refuse_push);
    }

    #[test]
    fn decide_history_push_and_empty_pull_match_ts() {
        let empty = decide_history_push(HistoryPushArgs {
            remote_exists: true,
            remote_bytes: Some(10_000),
            local_looks_empty: true,
            local_spendable_sats: 0,
            local_action_count: 0,
            remote_spendable_sats: Some(1_000_000),
            remote_action_count: Some(10),
            high_water_spendable_sats: None,
            high_water_action_count: None,
            force: false,
        });
        assert!(empty.reason.as_deref().unwrap().contains("empty"));

        let legacy = decide_history_push(HistoryPushArgs {
            remote_exists: true,
            remote_bytes: Some(26_000_000),
            local_looks_empty: false,
            local_spendable_sats: 710_091,
            local_action_count: 97,
            remote_spendable_sats: None,
            remote_action_count: None,
            high_water_spendable_sats: None,
            high_water_action_count: None,
            force: false,
        });
        assert!(legacy.refuse_push);
        assert!(legacy
            .reason
            .as_deref()
            .unwrap()
            .contains("incomplete richness metadata"));

        let forced = decide_history_push(HistoryPushArgs {
            remote_exists: true,
            remote_bytes: Some(26_000_000),
            local_looks_empty: false,
            local_spendable_sats: 710_091,
            local_action_count: 97,
            remote_spendable_sats: None,
            remote_action_count: None,
            high_water_spendable_sats: None,
            high_water_action_count: None,
            force: true,
        });
        assert!(!forced.refuse_push);

        assert!(allow_empty_local_history_pull("unlock"));
        assert!(allow_empty_local_history_pull("restore"));
        assert!(allow_empty_local_history_pull("recompose"));
        assert!(allow_empty_local_history_pull("account-switch"));
        assert!(!allow_empty_local_history_pull("createAction"));
        assert!(!allow_empty_local_history_pull("send"));
    }

    // Ported 1:1 from `src/wallet/historyReplaceGuard.test.ts`
    #[test]
    fn replace_from_cloud_verdict_and_describe_side_match_ts() {
        let local = |action_count: u64, spendable_sats: u64| LocalHistoryMeta {
            action_count,
            spendable_sats,
            default_output_count: 0,
            looks_empty: action_count == 0,
        };
        let remote = |action_count: Option<u64>, spendable_sats: Option<u64>| CloudHistoryMeta {
            exists: true,
            exported_at: Some(1),
            action_count,
            spendable_sats,
        };

        assert!(matches!(
            replace_from_cloud_verdict(None, Some(local(1, 1))),
            ReplaceVerdict::Refused { .. }
        ));
        let mut missing = remote(Some(1), Some(1));
        missing.exists = false;
        assert!(matches!(
            replace_from_cloud_verdict(Some(missing), Some(local(1, 1))),
            ReplaceVerdict::Refused { .. }
        ));
        assert!(matches!(
            replace_from_cloud_verdict(Some(remote(Some(1), Some(1))), None),
            ReplaceVerdict::Refused { .. }
        ));
        assert!(matches!(
            replace_from_cloud_verdict(Some(remote(None, Some(5))), Some(local(0, 0))),
            ReplaceVerdict::Refused { .. }
        ));
        assert!(matches!(
            replace_from_cloud_verdict(Some(remote(Some(5), None)), Some(local(0, 0))),
            ReplaceVerdict::Refused { .. }
        ));

        match replace_from_cloud_verdict(Some(remote(Some(3), Some(100))), Some(local(5, 100))) {
            ReplaceVerdict::Refused { reason } => assert!(reason.contains("2 actions")),
            ReplaceVerdict::Allowed => panic!("expected Refused"),
        }
        match replace_from_cloud_verdict(Some(remote(Some(5), Some(100))), Some(local(5, 150))) {
            ReplaceVerdict::Refused { reason } => {
                assert!(reason.contains("50 more spendable sats"));
            }
            ReplaceVerdict::Allowed => panic!("expected Refused"),
        }

        assert_eq!(
            replace_from_cloud_verdict(Some(remote(Some(5), Some(100))), Some(local(5, 100))),
            ReplaceVerdict::Allowed
        );
        assert_eq!(
            replace_from_cloud_verdict(Some(remote(Some(9), Some(200))), Some(local(5, 100))),
            ReplaceVerdict::Allowed
        );

        assert_eq!(
            describe_history_side(Some((Some(2), Some(1000)))),
            "2 actions · 1,000 sats"
        );
        assert_eq!(
            describe_history_side(Some((None, None))),
            "? actions · unknown balance"
        );
        assert_eq!(describe_history_side(None), "Unknown");
    }
}
