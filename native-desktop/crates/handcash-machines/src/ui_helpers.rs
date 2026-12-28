// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Wave T6 pure UI/component/feature helper parity ported 1:1 from TypeScript:
//! - `src/components/middleEllipsis.ts`
//! - `src/components/amountPadKey.ts`
//! - `src/components/searchKeyAction.ts`
//! - `src/components/activity/batchCountLabel.ts`
//! - `src/components/auth/authModes.ts`
//! - `src/apps/launcherTiles.ts`
//! - `src/wallet/settlementCopy.ts`
//! - `src/features/activity/activityRowState.ts`

use crate::action_lifecycle::ActionStage;
use std::collections::HashSet;

const TAIL_CHARS: usize = 6;
const MAX_TAIL_CHARS: usize = 10;

/// Splits a label so it can shorten in the middle: the head takes the ellipsis
/// and the tail always shows (`#number` or trailing space+number when present).
pub fn middle_ellipsis_parts(label: &str) -> (String, String) {
    let chars: Vec<char> = label.chars().collect();
    let mut alnum_start = chars.len();
    while alnum_start > 0 && chars[alnum_start - 1].is_ascii_alphanumeric() {
        alnum_start -= 1;
    }
    if alnum_start < chars.len() && chars[alnum_start].is_ascii_digit() {
        let mut prefix_start = alnum_start;
        while prefix_start > 0 && chars[prefix_start - 1].is_whitespace() {
            prefix_start -= 1;
        }
        let matched_idx = if prefix_start > 0 && chars[prefix_start - 1] == '#' {
            Some(prefix_start - 1)
        } else if prefix_start < alnum_start {
            Some(alnum_start - 1)
        } else {
            None
        };
        if let Some(idx) = matched_idx {
            let tail_len = chars.len() - idx;
            if idx > 0 && tail_len <= MAX_TAIL_CHARS {
                return (
                    chars[..idx].iter().collect(),
                    chars[idx..].iter().collect(),
                );
            }
        }
    }
    if chars.len() <= TAIL_CHARS * 2 {
        return (label.to_string(), String::new());
    }
    let split = chars.len() - TAIL_CHARS;
    (
        chars[..split].iter().collect(),
        chars[split..].iter().collect(),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AmountPadKey {
    Digit(char),
    Dot,
    Back,
}

pub fn apply_amount_pad_key(value: &str, key: AmountPadKey) -> String {
    match key {
        AmountPadKey::Back => {
            let mut chars: Vec<char> = value.chars().collect();
            chars.pop();
            chars.into_iter().collect()
        }
        AmountPadKey::Dot => {
            if value.contains('.') {
                value.to_string()
            } else if value.is_empty() {
                "0.".to_string()
            } else {
                format!("{value}.")
            }
        }
        AmountPadKey::Digit(d) => {
            if value == "0" {
                d.to_string()
            } else {
                format!("{value}{d}")
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchKeyAction {
    Clear,
    Leave,
}

pub fn search_key_action(key: &str, value: &str) -> Option<SearchKeyAction> {
    if key != "Escape" {
        return None;
    }
    Some(if value.is_empty() {
        SearchKeyAction::Leave
    } else {
        SearchKeyAction::Clear
    })
}

pub fn batch_count_label(count: i64) -> String {
    let n = count.max(0) as u64;
    if n < 1_000 {
        return n.to_string();
    }
    if n < 10_000 {
        let tenths = n / 100;
        if tenths.is_multiple_of(10) {
            return format!("{}k", tenths / 10);
        }
        return format!("{}.{}k", tenths / 10, tenths % 10);
    }
    format!("{}k", n / 1_000)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestoreMethod {
    Phrase,
    Shares,
    Key,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormMode {
    Entry,
    Create,
    Unlock,
    Signin,
    Restore(RestoreMethod),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SigninStep {
    Scan,
    Email,
}

pub const RESTORE_METHODS: [RestoreMethod; 3] = [
    RestoreMethod::Phrase,
    RestoreMethod::Shares,
    RestoreMethod::Key,
];
pub const EXISTING_WALLET_MODE: FormMode = FormMode::Signin;
pub const OTHER_SIGNIN_MODE: FormMode = FormMode::Restore(RestoreMethod::Phrase);

pub fn first_signin_step(lan_urls: &[&str]) -> SigninStep {
    if lan_urls.is_empty() {
        SigninStep::Email
    } else {
        SigninStep::Scan
    }
}

pub fn is_restore_method(mode: FormMode) -> bool {
    matches!(mode, FormMode::Restore(_))
}

pub fn initial_form_mode(locked: bool, recovery_only: bool) -> FormMode {
    if recovery_only {
        FormMode::Restore(RestoreMethod::Phrase)
    } else if locked {
        FormMode::Unlock
    } else {
        FormMode::Entry
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChartAppTileInput {
    pub id: String,
    pub name: String,
    pub verified: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerAppTileInput {
    pub origin: String,
    pub name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LauncherTile {
    Native { id: String, app_id: String, label: String },
    Chart { id: String, app_id: String, label: String },
    Peer { id: String, origin: String, label: String },
}

pub fn launcher_tiles(charts: &[ChartAppTileInput], peers: &[PeerAppTileInput]) -> Vec<LauncherTile> {
    let mut out = vec![LauncherTile::Native {
        id: "native:notes".to_string(),
        app_id: "notes".to_string(),
        label: "Notes".to_string(),
    }];
    for c in charts {
        if c.verified {
            out.push(LauncherTile::Chart {
                id: format!("chart:{}", c.id),
                app_id: c.id.clone(),
                label: c.name.clone(),
            });
        }
    }
    for p in peers {
        let label = p
            .name
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&p.origin)
            .to_string();
        out.push(LauncherTile::Peer {
            id: format!("peer:{}", p.origin),
            origin: p.origin.clone(),
            label,
        });
    }
    out
}

pub const LIVE_ROW_PREFIX: &str = "live:";
pub const WALLET_ACTIVITY_ORIGIN: &str = "wallet";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChainProof {
    Unconfirmed,
    HeaderProven,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArcStatus {
    Stored,
    AnnouncedToNetwork,
    SeenOnNetwork,
    Mined,
    Rejected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivityKind {
    Spent,
    Earned,
    Event,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivityStatus {
    Pending,
    Complete,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveFace {
    Stage(ActionStage),
    Settled,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivityEntry {
    pub id: String,
    pub origin: String,
    pub kind: ActivityKind,
    pub sats: u64,
    pub at: u64,
    pub method: String,
    pub status: ActivityStatus,
    pub pending_id: Option<String>,
    pub txid: Option<String>,
    pub note: Option<String>,
    pub failure_reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveAction {
    pub id: String,
    pub origin: String,
    pub method: String,
    pub description: Option<String>,
    pub txid: Option<String>,
    pub started_at: u64,
    pub face: LiveFace,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivityRowState {
    Stage(ActionStage),
    Receiving,
    Signed,
    Sent,
    Seen,
    Settled,
    Failed,
}

pub fn confirmations_from_heights(mined_height: Option<i64>, tip_height: Option<i64>) -> Option<u64> {
    let (mined, tip) = (mined_height?, tip_height?);
    if mined <= 0 || tip < mined {
        return None;
    }
    Some((tip - mined + 1) as u64)
}

pub fn live_action_for_entry<'a>(
    entry: &ActivityEntry,
    live: &'a [LiveAction],
) -> Option<&'a LiveAction> {
    if live.is_empty() {
        return None;
    }
    if let Some(id) = entry.id.strip_prefix(LIVE_ROW_PREFIX) {
        return live.iter().find(|a| a.id == id);
    }
    let pending_id = entry
        .pending_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let txid = entry
        .txid
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    live.iter().find(|a| {
        pending_id.is_some_and(|pid| a.id == pid)
            || txid.as_deref().is_some_and(|t| a.txid.as_deref() == Some(t))
    })
}

pub fn activity_row_state(
    entry: &ActivityEntry,
    live: Option<&LiveAction>,
    chain_proof: Option<ChainProof>,
    arc_status: Option<ArcStatus>,
) -> ActivityRowState {
    if let Some(action) = live {
        if let LiveFace::Stage(stage) = action.face {
            if action.txid.is_none() {
                return ActivityRowState::Stage(stage);
            }
        }
    }
    if entry.status == ActivityStatus::Failed {
        return ActivityRowState::Failed;
    }
    if live.is_some_and(|a| a.face == LiveFace::Failed) && entry.status != ActivityStatus::Complete
    {
        return ActivityRowState::Failed;
    }
    if entry.kind == ActivityKind::Earned && entry.status == ActivityStatus::Pending {
        return ActivityRowState::Receiving;
    }
    if chain_proof == Some(ChainProof::HeaderProven) {
        return ActivityRowState::Settled;
    }
    if arc_status == Some(ArcStatus::SeenOnNetwork) {
        return ActivityRowState::Seen;
    }
    if matches!(
        arc_status,
        Some(ArcStatus::Stored | ArcStatus::AnnouncedToNetwork)
    ) || chain_proof == Some(ChainProof::Unconfirmed)
    {
        return ActivityRowState::Sent;
    }
    if entry.txid.is_some() {
        return ActivityRowState::Signed;
    }
    ActivityRowState::Settled
}

pub fn activity_row_state_label(state: ActivityRowState) -> Option<&'static str> {
    match state {
        ActivityRowState::Stage(stage) => Some(stage.label()),
        ActivityRowState::Receiving => Some("Receiving"),
        ActivityRowState::Settled => None,
        ActivityRowState::Failed => Some("Failed"),
        ActivityRowState::Signed => Some("Sent"),
        ActivityRowState::Sent => Some("Sent"),
        ActivityRowState::Seen => Some("Seen on chain"),
    }
}

pub fn live_action_is_feed_row(action: &LiveAction) -> bool {
    !matches!(
        action.face,
        LiveFace::Stage(ActionStage::Approving) | LiveFace::Settled
    )
}

fn is_key_only_method(method: &str) -> bool {
    matches!(
        method,
        "createSignature"
            | "encrypt"
            | "decrypt"
            | "createHmac"
            | "revealCounterpartyKeyLinkage"
            | "revealSpecificKeyLinkage"
            | "acquireCertificate"
            | "proveCertificate"
            | "relinquishCertificate"
    )
}

fn action_method_word(method: &str) -> &'static str {
    match method {
        "createAction" => "transaction",
        "signAction" | "createSignature" => "signature",
        "internalizeAction" => "payment",
        "encrypt" => "encryption",
        "decrypt" => "decryption",
        "createHmac" => "HMAC",
        _ => "request",
    }
}

pub fn live_action_title(action: &LiveAction) -> String {
    if let Some(desc) = &action.description {
        return desc.clone();
    }
    let origin = if action.origin.is_empty() {
        WALLET_ACTIVITY_ORIGIN
    } else {
        action.origin.as_str()
    };
    let who = if origin == WALLET_ACTIVITY_ORIGIN {
        "Wallet"
    } else {
        origin
    };
    format!("{who} {}", action_method_word(&action.method))
}

pub fn live_action_entry(action: &LiveAction) -> ActivityEntry {
    ActivityEntry {
        id: format!("{LIVE_ROW_PREFIX}{}", action.id),
        origin: if action.origin.is_empty() {
            WALLET_ACTIVITY_ORIGIN.to_string()
        } else {
            action.origin.clone()
        },
        kind: if is_key_only_method(&action.method) {
            ActivityKind::Event
        } else {
            ActivityKind::Spent
        },
        sats: 0,
        at: action.started_at,
        method: action.method.clone(),
        status: if action.face == LiveFace::Failed {
            ActivityStatus::Failed
        } else {
            ActivityStatus::Pending
        },
        pending_id: Some(action.id.clone()),
        txid: action.txid.clone(),
        note: Some(live_action_title(action)),
        failure_reason: if action.face == LiveFace::Failed {
            action.error.clone()
        } else {
            None
        },
    }
}

pub fn merge_live_actions(entries: &[ActivityEntry], live: &[LiveAction]) -> Vec<ActivityEntry> {
    let durable: Vec<ActivityEntry> = entries
        .iter()
        .filter(|e| !e.id.starts_with(LIVE_ROW_PREFIX))
        .cloned()
        .collect();
    if live.is_empty() {
        return durable;
    }
    let mut claimed = HashSet::new();
    for entry in &durable {
        if let Some(action) = live_action_for_entry(entry, live) {
            claimed.insert(action.id.as_str());
        }
    }
    let mut out: Vec<ActivityEntry> = live
        .iter()
        .filter(|a| !claimed.contains(a.id.as_str()) && live_action_is_feed_row(a))
        .map(live_action_entry)
        .collect();
    out.extend(durable);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn middle_ellipsis_parts_matches_ts_vectors() {
        assert_eq!(
            middle_ellipsis_parts("Pixel Foxes #9999992"),
            ("Pixel Foxes ".into(), "#9999992".into())
        );
        assert_eq!(
            middle_ellipsis_parts("Pixel Foxes #7"),
            ("Pixel Foxes ".into(), "#7".into())
        );
        assert_eq!(
            middle_ellipsis_parts("Bubblemint Genesis 042"),
            ("Bubblemint Genesis".into(), " 042".into())
        );
        assert_eq!(
            middle_ellipsis_parts("Pixel Foxes #12345678901"),
            ("Pixel Foxes #12345".into(), "678901".into())
        );
        assert_eq!(
            middle_ellipsis_parts("Bubblemint Genesis Pass"),
            ("Bubblemint Genesi".into(), "s Pass".into())
        );
        assert_eq!(middle_ellipsis_parts("Fox"), ("Fox".into(), "".into()));
        assert_eq!(middle_ellipsis_parts("#12"), ("#12".into(), "".into()));
    }

    #[test]
    fn amount_pad_key_matches_ts_vectors() {
        assert_eq!(apply_amount_pad_key("", AmountPadKey::Digit('1')), "1");
        assert_eq!(apply_amount_pad_key("12", AmountPadKey::Digit('3')), "123");
        assert_eq!(apply_amount_pad_key("0", AmountPadKey::Digit('5')), "5");
        assert_eq!(apply_amount_pad_key("0.", AmountPadKey::Digit('0')), "0.0");
        assert_eq!(apply_amount_pad_key("", AmountPadKey::Dot), "0.");
        assert_eq!(apply_amount_pad_key("1.5", AmountPadKey::Dot), "1.5");
        assert_eq!(apply_amount_pad_key("1.5", AmountPadKey::Back), "1.");
        assert_eq!(apply_amount_pad_key("", AmountPadKey::Back), "");
    }

    #[test]
    fn search_key_action_matches_ts_vectors() {
        assert_eq!(search_key_action("Escape", "ape"), Some(SearchKeyAction::Clear));
        assert_eq!(search_key_action("Escape", ""), Some(SearchKeyAction::Leave));
        assert_eq!(search_key_action("Enter", "ape"), None);
        assert_eq!(search_key_action("a", ""), None);
    }

    #[test]
    fn batch_count_label_matches_ts_vectors() {
        assert_eq!(batch_count_label(2), "2");
        assert_eq!(batch_count_label(57), "57");
        assert_eq!(batch_count_label(999), "999");
        assert_eq!(batch_count_label(1_000), "1k");
        assert_eq!(batch_count_label(1_250), "1.2k");
        assert_eq!(batch_count_label(9_999), "9.9k");
        assert_eq!(batch_count_label(10_000), "10k");
        assert_eq!(batch_count_label(217_900), "217k");
        assert_eq!(batch_count_label(1_999), "1.9k");
        assert_eq!(batch_count_label(19_999), "19k");
    }

    #[test]
    fn auth_modes_defaults_and_no_google_recovery() {
        assert_eq!(initial_form_mode(false, false), FormMode::Entry);
        assert_eq!(initial_form_mode(true, false), FormMode::Unlock);
        assert_eq!(initial_form_mode(false, true), FormMode::Restore(RestoreMethod::Phrase));
        assert_eq!(EXISTING_WALLET_MODE, FormMode::Signin);
        assert_eq!(first_signin_step(&["http://192.168.1.20:3340"]), SigninStep::Scan);
        assert_eq!(first_signin_step(&[]), SigninStep::Email);
        assert_eq!(OTHER_SIGNIN_MODE, FormMode::Restore(RestoreMethod::Phrase));
        assert!(is_restore_method(OTHER_SIGNIN_MODE));
        assert_eq!(RESTORE_METHODS, [RestoreMethod::Phrase, RestoreMethod::Shares, RestoreMethod::Key]);
    }

    #[test]
    fn launcher_tiles_orders_native_verified_charts_then_peers() {
        let charts = vec![
            ChartAppTileInput { id: "ok".into(), name: "Ok Chart".into(), verified: true },
            ChartAppTileInput { id: "bad".into(), name: "Bad Chart".into(), verified: false },
        ];
        let peers = vec![PeerAppTileInput {
            origin: "https://game.example".into(),
            name: Some("Game".into()),
        }];
        let tiles = launcher_tiles(&charts, &peers);
        assert_eq!(tiles.len(), 3);
        assert!(matches!(&tiles[0], LauncherTile::Native { id, label, .. } if id == "native:notes" && label == "Notes"));
        assert!(matches!(&tiles[1], LauncherTile::Chart { id, label, .. } if id == "chart:ok" && label == "Ok Chart"));
        assert!(matches!(&tiles[2], LauncherTile::Peer { origin, label, .. } if origin == "https://game.example" && label == "Game"));
    }

    #[test]
    fn activity_row_state_and_live_merge_match_ts_rules() {
        let mk_entry = |status, kind, pending_id: Option<&str>, txid: Option<&str>| ActivityEntry {
            id: "row-1".into(),
            origin: WALLET_ACTIVITY_ORIGIN.into(),
            kind,
            sats: 500,
            at: 10,
            method: "send".into(),
            status,
            pending_id: pending_id.map(ToString::to_string),
            txid: txid.map(ToString::to_string),
            note: None,
            failure_reason: None,
        };
        let mk_live = |id: &str, face, txid: Option<&str>| LiveAction {
            id: id.into(),
            origin: "mint.example".into(),
            method: "createAction".into(),
            description: None,
            txid: txid.map(ToString::to_string),
            started_at: 5,
            face,
            error: None,
        };

        let signing = mk_live("action:1", LiveFace::Stage(ActionStage::Signing), None);
        assert_eq!(
            activity_row_state(&mk_entry(ActivityStatus::Pending, ActivityKind::Spent, Some("send-1"), None), Some(&signing), None, None),
            ActivityRowState::Stage(ActionStage::Signing)
        );
        assert_eq!(activity_row_state_label(ActivityRowState::Stage(ActionStage::Signing)), Some("Signing"));
        assert_eq!(activity_row_state_label(ActivityRowState::Stage(ActionStage::Settling)), Some("Verifying"));

        let txid = "cd".repeat(32);
        let bcast = mk_live("action:1", LiveFace::Stage(ActionStage::Broadcasting), Some(&txid));
        assert_eq!(
            activity_row_state(&mk_entry(ActivityStatus::Complete, ActivityKind::Spent, Some("send-1"), Some(&txid)), Some(&bcast), None, None),
            ActivityRowState::Signed
        );
        assert_eq!(
            activity_row_state(&mk_entry(ActivityStatus::Failed, ActivityKind::Spent, Some("send-1"), Some(&txid)), Some(&bcast), None, None),
            ActivityRowState::Failed
        );

        let inbound = mk_entry(ActivityStatus::Pending, ActivityKind::Earned, None, Some(&txid));
        assert_eq!(
            activity_row_state(&inbound, None, Some(ChainProof::Unconfirmed), Some(ArcStatus::SeenOnNetwork)),
            ActivityRowState::Receiving
        );
        assert_eq!(activity_row_state_label(ActivityRowState::Receiving), Some("Receiving"));
        assert_eq!(activity_row_state_label(ActivityRowState::Settled), None);
        assert_eq!(activity_row_state_label(ActivityRowState::Signed), Some("Sent"));
        assert_eq!(activity_row_state_label(ActivityRowState::Sent), Some("Sent"));
        assert_eq!(activity_row_state_label(ActivityRowState::Seen), Some("Seen on chain"));

        let durable = vec![mk_entry(ActivityStatus::Complete, ActivityKind::Spent, None, Some(&"ab".repeat(32)))];
        let approving = mk_live("action:1", LiveFace::Stage(ActionStage::Approving), None);
        assert_eq!(merge_live_actions(&durable, &[approving]).len(), 1);
        let preparing = mk_live("action:1", LiveFace::Stage(ActionStage::Preparing), None);
        let merged = merge_live_actions(&durable, &[preparing]);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].id, "live:action:1");

        let mut key_fail = mk_live("action:2", LiveFace::Failed, None);
        key_fail.method = "createSignature".into();
        key_fail.error = Some("Reserved".into());
        let row = live_action_entry(&key_fail);
        assert_eq!(row.kind, ActivityKind::Event);
        assert_eq!(row.status, ActivityStatus::Failed);
        assert_eq!(row.failure_reason.as_deref(), Some("Reserved"));

        assert_eq!(confirmations_from_heights(Some(100), Some(102)), Some(3));
        assert_eq!(confirmations_from_heights(Some(100), Some(99)), None);
    }
}
