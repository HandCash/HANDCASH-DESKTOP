// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! 1:1 port of `src/components/AuthShell.tsx`, `src/components/OnboardEntryPanel.tsx`,
//! `src/components/AuthScreen.tsx`, `src/components/CreateKeysBackupPanel.tsx`,
//! `src/components/OnboardAcceptPanel.tsx`, `src/components/OnboardFiatPanel.tsx`,
//! `src/components/OnboardProtectPanel.tsx`, `src/components/HistoryRecoveryPanel.tsx`,
//! `src/components/DeviceSignInPanel.tsx`, `src/components/PasswordField.tsx`, and
//! `src/components/auth/AuthEntryTaglines.tsx`.

use crate::icons::{EyeIcon, EyeOffIcon, ExpandMoreIcon, TickerCoinMark};
use crate::machines::{
    session_to_wallet_profile, AuthFormMode, FiatCode, OnboardStep, RestoreRole, ToastNotice,
};
use crate::state::{AcceptedCoins, AppServices, SessionSummary, WalletSnapshot};
use crate::ui::BrandLogo;
use aeon_dioxus::{use_aeon_machine, AeonMachineHandle};
use aeon_ui::{button, field, list_row};
use dioxus::prelude::*;
use handcash_machines::app::{AppEvent, AppMachine};
use handcash_machines::unlock::{
    password_progress, UnlockEvent, UnlockMachine, UnlockSetupFactor, UnlockState as MachineUnlockState,
};
use handcash_primitives::brc140::{
    create_brc140_shares, extract_brc140_shares, share_download_filename, slice_set_label,
    Brc140IssuedSet, BRC140_DEFAULT_THRESHOLD, BRC140_DEFAULT_TOTAL, BRC140_DESTINATION_HINTS,
};
use handcash_primitives::keys::MnemonicScheme;
use std::collections::BTreeSet;
use std::sync::Arc;

#[cfg(test)]
mod onboarding_completion_tests {
    use super::*;
    use handcash_machines::{app::AppState, EffectActor};

    #[test]
    fn scan_signin_and_recovery_finish_protection_from_onboarding_or_locked() {
        for (has_vault, orphaned_toolbox) in [(false, false), (false, true), (true, false)] {
            let pending = PendingOnboard {
                profile: SessionSummary {
                    handle: "synthetic".into(),
                    chain: "main".into(),
                    address: "synthetic-address".into(),
                    identity_key: "synthetic-identity".into(),
                    account_id: "acct-0".into(),
                    account_index: 0,
                    toolbox_db_name: "synthetic".into(),
                    generation: 1,
                    has_mnemonic: false,
                    derivation: "brc157".into(),
                },
                balance_sats: 42,
                wrap_password: "synthetic-only".into(),
                mnemonic: None,
                step: OnboardStep::Protect,
            };
            let mut actor = EffectActor::<AppMachine>::default();
            actor.send(AppEvent::Bootstrapped {
                has_vault,
                version: "test".into(),
                orphaned_toolbox,
            });
            actor.send(pending.completion_event());
            assert_eq!(*actor.state(), AppState::Ready);
            assert_eq!(actor.context().balance_sats, 42);
            assert_eq!(actor.context().profile.as_ref().unwrap().handle, "synthetic");
            assert!(!actor.context().recovery_only);
            assert_eq!(actor.context().error, None);
        }
    }
}

/// Route legacy HandCash recovery / BRC-100 migration entry actions.
/// Under `recovery_only`, wallet creation is blocked so migration routes to phrase restore.
/// Otherwise, arms the durable `handcash.cloud.migrationIntent.v1` checkpoint before entering
/// wallet creation (1:1 with `src/components/AuthScreen.tsx:startBrc100Migration`).
pub(crate) fn resolve_migration_entry_action(
    services: &AppServices,
    recovery_only: bool,
) -> Result<AuthFormMode, String> {
    if recovery_only {
        services.cancel_cloud_migration_intent();
        return Ok(AuthFormMode::Shares);
    }
    if !services.arm_cloud_migration_intent() {
        return Err("The migration checkpoint could not be saved. Check device storage and try again.".into());
    }
    Ok(AuthFormMode::Create)
}

/// Derive a standalone 2-of-3 BRC-140 slice set from a mnemonic when `CreateKeysBackupPanel`
/// is rendered outside an unlocked `AppServices` context.
pub(crate) fn issue_brc140_set_from_mnemonic(mnemonic: &str) -> Result<Brc140IssuedSet, String> {
    let unlocked = handcash_primitives::vault::restore_vault_from_mnemonic(
        "",
        mnemonic,
        "",
        "temp-brc140-preview-wrap",
        "main",
        MnemonicScheme::Brc157,
    )
    .map_err(|e| e.to_string())?;
    let split = create_brc140_shares(
        unlocked.master.key_hex(),
        BRC140_DEFAULT_THRESHOLD,
        BRC140_DEFAULT_TOTAL,
    )
    .map_err(|e| e.to_string())?;
    Ok(Brc140IssuedSet {
        threshold: split.threshold,
        total_shares: split.total_shares,
        shares: split.shares.clone(),
        integrity: split.integrity.clone(),
        issued_at: crate::state::now_ms(),
        origin: "issued".into(),
    })
}

const AUTH_ENTRY_TAGLINES: &[&str] = &[
    "Exchange directly with peers.",
    "Value that moves between people.",
    "Settle with anyone, anywhere.",
    "Send and receive as equals.",
    "Define your own business.",
    "Shape how your business appears.",
    "Set the terms of your trade.",
    "Present your business your way.",
];

const ACCEPT_ALL_COINS: &[&str] = &["bsv", "ltc", "bch", "btc", "doge", "arc-usd"];
const NO_KEYSTORE_TEXT: &str = "Needs a system keyring on this computer, or anyone who can read its files could open this wallet.";

#[derive(Clone)]
struct PendingOnboard {
    profile: SessionSummary,
    balance_sats: u64,
    wrap_password: String,
    mnemonic: Option<String>,
    step: OnboardStep,
}

impl std::fmt::Debug for PendingOnboard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingOnboard")
            .field("balance_sats", &self.balance_sats)
            .field("wrap_password", &"[REDACTED]")
            .field("mnemonic", &self.mnemonic.as_ref().map(|_| "[REDACTED]"))
            .field("step", &self.step)
            .finish_non_exhaustive()
    }
}

impl PendingOnboard {
    fn completion_event(&self) -> AppEvent {
        // Sign-in and recovery also finish onboarding, where Unlocked is ignored.
        AppEvent::Created {
            profile: session_to_wallet_profile(&self.profile),
            balance_sats: self.balance_sats,
        }
    }
}

const MESH_VIEW_W: f32 = 1200.0;
const MESH_VIEW_H: f32 = 800.0;
const MESH_PAN_PAD: f32 = 180.0;
const MESH_NODE_COUNT: usize = 96;
const MESH_MAX_DIST: f32 = 140.0;
#[allow(dead_code)]
const MESH_NODE_DAMPING: f32 = 0.9982;
#[allow(dead_code)]
const MESH_NODE_DRIFT: f32 = 0.055;
#[allow(dead_code)]
const MESH_NODE_MAX_SPEED: f32 = 1.35;
#[allow(dead_code)]
const MESH_PULSE_SPEED_MIN: f32 = 0.01;
#[allow(dead_code)]
const MESH_PULSE_SPEED_MAX: f32 = 0.035;
const MESH_MAX_PULSES: usize = 18;
#[allow(dead_code)]
const MESH_PULSE_SPAWN_INTERVAL: u32 = 10;
#[allow(dead_code)]
const MESH_SPLIT_CHANCE: f32 = 0.28;
#[allow(dead_code)]
const MESH_SPLIT_COUNT_MIN: usize = 3;
#[allow(dead_code)]
const MESH_SPLIT_COUNT_MAX: usize = 6;

#[derive(Clone, Copy)]
#[allow(dead_code)]
struct MeshNode {
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    radius: f32,
}

#[derive(Clone, Copy)]
#[allow(dead_code)]
struct MeshPulse {
    from_idx: usize,
    to_idx: usize,
    progress: f32,
    speed: f32,
    ease_kind: u8,
}

#[allow(dead_code)]
struct AuthMeshState {
    nodes: Vec<MeshNode>,
    pulses: Vec<MeshPulse>,
    frame_count: u32,
    rng: u64,
}

#[allow(dead_code)]
impl AuthMeshState {
    fn new() -> Self {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x5EED_CAFE_1234_5678)
            | 1;
        let mut state = Self {
            nodes: Vec::with_capacity(MESH_NODE_COUNT),
            pulses: Vec::with_capacity(MESH_MAX_PULSES),
            frame_count: 0,
            rng: seed,
        };
        let span_x = MESH_VIEW_W + MESH_PAN_PAD * 2.0;
        let span_y = MESH_VIEW_H + MESH_PAN_PAD * 2.0;
        for _ in 0..MESH_NODE_COUNT {
            let x = state.next_f32() * span_x - MESH_PAN_PAD;
            let y = state.next_f32() * span_y - MESH_PAN_PAD;
            let vx = (state.next_f32() - 0.5) * 1.4;
            let vy = (state.next_f32() - 0.5) * 1.4;
            let radius = state.next_f32() * 1.2 + 0.6;
            state.nodes.push(MeshNode { x, y, vx, vy, radius });
        }
        state
    }

    fn next_f32(&mut self) -> f32 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng = x;
        ((x >> 40) as f32) / ((1u32 << 24) as f32)
    }

    fn next_usize(&mut self, upper: usize) -> usize {
        if upper <= 1 {
            return 0;
        }
        ((self.next_f32() * (upper as f32)) as usize).min(upper - 1)
    }

    fn ease(kind: u8, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        match kind {
            0 => 1.0 - (1.0 - t).powi(4),
            1 => t.powi(4),
            2 => {
                if t < 0.5 {
                    4.0 * t.powi(3)
                } else {
                    1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
                }
            }
            _ => {
                let c1 = 1.2_f32;
                let c3 = c1 + 1.0;
                (1.0 + c3 * (t - 1.0).powi(3) + c1 * (t - 1.0).powi(2)).clamp(0.0, 1.0)
            }
        }
    }

    fn step(&mut self) {
        let min_x = -MESH_PAN_PAD;
        let max_x = MESH_VIEW_W + MESH_PAN_PAD;
        let min_y = -MESH_PAN_PAD;
        let max_y = MESH_VIEW_H + MESH_PAN_PAD;
        for i in 0..self.nodes.len() {
            let dx_r = (self.next_f32() - 0.5) * MESH_NODE_DRIFT;
            let dy_r = (self.next_f32() - 0.5) * MESH_NODE_DRIFT;
            let n = &mut self.nodes[i];
            n.vx = n.vx * MESH_NODE_DAMPING + dx_r;
            n.vy = n.vy * MESH_NODE_DAMPING + dy_r;
            let speed = (n.vx * n.vx + n.vy * n.vy).sqrt();
            if speed > MESH_NODE_MAX_SPEED {
                n.vx = (n.vx / speed) * MESH_NODE_MAX_SPEED;
                n.vy = (n.vy / speed) * MESH_NODE_MAX_SPEED;
            }
            n.x += n.vx;
            n.y += n.vy;
            if n.x < min_x {
                n.x = min_x;
                n.vx = n.vx.abs();
            } else if n.x > max_x {
                n.x = max_x;
                n.vx = -n.vx.abs();
            }
            if n.y < min_y {
                n.y = min_y;
                n.vy = n.vy.abs();
            } else if n.y > max_y {
                n.y = max_y;
                n.vy = -n.vy.abs();
            }
        }

        self.frame_count = self.frame_count.wrapping_add(1);
        if self.frame_count.is_multiple_of(MESH_PULSE_SPAWN_INTERVAL)
            && self.pulses.len() < MESH_MAX_PULSES
        {
            let from_idx = self.next_usize(self.nodes.len());
            let from = self.nodes[from_idx];
            let is_split = self.next_f32() < MESH_SPLIT_CHANCE;
            let num_targets = if is_split {
                MESH_SPLIT_COUNT_MIN
                    + self.next_usize(MESH_SPLIT_COUNT_MAX - MESH_SPLIT_COUNT_MIN + 1)
            } else {
                1
            };
            let mut used = vec![from_idx];
            for _ in 0..num_targets {
                if self.pulses.len() >= MESH_MAX_PULSES {
                    break;
                }
                let mut to_idx = self.next_usize(self.nodes.len());
                for _ in 0..20 {
                    if !used.contains(&to_idx) {
                        break;
                    }
                    to_idx = self.next_usize(self.nodes.len());
                }
                if used.contains(&to_idx) {
                    continue;
                }
                used.push(to_idx);
                let to = self.nodes[to_idx];
                let dist = (from.x - to.x).hypot(from.y - to.y);
                if dist < MESH_MAX_DIST * 1.6 {
                    let speed = MESH_PULSE_SPEED_MIN
                        + self.next_f32() * (MESH_PULSE_SPEED_MAX - MESH_PULSE_SPEED_MIN);
                    let ease_kind = self.next_usize(4) as u8;
                    self.pulses.push(MeshPulse {
                        from_idx,
                        to_idx,
                        progress: 0.0,
                        speed,
                        ease_kind,
                    });
                }
            }
        }

        let mut i = self.pulses.len();
        while i > 0 {
            i -= 1;
            self.pulses[i].progress += self.pulses[i].speed;
            if self.pulses[i].progress >= 1.0 {
                self.pulses.swap_remove(i);
            }
        }
    }
}

/// 1:1 port of `src/components/AuthShell.tsx` + `AuthMeshBackground.tsx`.
#[component]
pub fn AuthShell(
    #[props(default = "")] state: &'static str,
    #[props(default = true)] dark_mode: bool,
    children: Element,
) -> Element {
    #[allow(unused_mut)]
    let mut mesh = use_hook(|| Signal::new(AuthMeshState::new()));
    // On aeon-native, mutating a Signal every 33ms triggers TreeMutationWriter ->
    // dirty_layout = true -> full CSS cascade + TaffyTree rebuild + Parley shaping
    // at 30Hz, stalling the Auth/Lock/Onboarding UI thread. Keep the static initial
    // mesh at 0Hz on aeon until compositor-only animation exists.
    #[cfg(not(feature = "aeon"))]
    use_future(move || async move {
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(33)).await;
            mesh.write().step();
        }
    });

    let (edge_rgb, edge_alpha_mul, node_rgb, node_alpha, pulse_core, glow_outer, glow_inner) =
        if dark_mode {
            (
                "rgb(100, 255, 160)",
                0.32_f32,
                "rgb(100, 255, 160)",
                0.50_f32,
                "rgba(255, 255, 255, 0.9)",
                0.24_f32,
                0.58_f32,
            )
        } else {
            (
                "rgb(0, 0, 0)",
                0.28_f32,
                "rgb(56, 203, 123)",
                0.55_f32,
                "rgba(10, 18, 14, 0.85)",
                0.18_f32,
                0.44_f32,
            )
        };

    let (edges, pulse_pts, node_pts) = {
        let st = mesh.read();
        let mut edges = Vec::with_capacity(256);
        let max_d2 = MESH_MAX_DIST * MESH_MAX_DIST;
        for i in 0..st.nodes.len() {
            let a = st.nodes[i];
            for j in (i + 1)..st.nodes.len() {
                let b = st.nodes[j];
                let dx = a.x - b.x;
                let dy = a.y - b.y;
                let d2 = dx * dx + dy * dy;
                if d2 < max_d2 {
                    let alpha = (1.0 - d2.sqrt() / MESH_MAX_DIST) * edge_alpha_mul;
                    if alpha > 0.01 {
                        edges.push((a.x, a.y, b.x, b.y, alpha));
                    }
                }
            }
        }
        let pulse_pts: Vec<(f32, f32)> = st
            .pulses
            .iter()
            .map(|p| {
                let from = st.nodes[p.from_idx];
                let to = st.nodes[p.to_idx];
                let eased = AuthMeshState::ease(p.ease_kind, p.progress);
                (
                    from.x + (to.x - from.x) * eased,
                    from.y + (to.y - from.y) * eased,
                )
            })
            .collect();
        let node_pts: Vec<(f32, f32, f32)> = st.nodes.iter().map(|n| (n.x, n.y, n.radius)).collect();
        (edges, pulse_pts, node_pts)
    };

    rsx! {
        div {
            class: "auth-shell",
            "data-aeon-scope": "auth-shell",
            "data-aeon-state": state,

            // Live animated payment-mesh backdrop mirroring `AuthMeshBackground.tsx`
            div { class: "auth-shell-mesh", "aria-hidden": "true", "data-aeon-part": "backdrop",
                svg {
                    class: "auth-mesh-canvas",
                    "aria-hidden": "true",
                    "data-aeon-part": "mesh",
                    view_box: "0 0 1200 800",
                    width: "100%",
                    height: "100%",
                    preserve_aspect_ratio: "xMidYMid slice",
                    fill: "none",
                    g { stroke: "{edge_rgb}", stroke_width: "1",
                        for (x1, y1, x2, y2, alpha) in edges {
                            line {
                                x1: "{x1:.1}",
                                y1: "{y1:.1}",
                                x2: "{x2:.1}",
                                y2: "{y2:.1}",
                                stroke_opacity: "{alpha:.3}",
                            }
                        }
                    }
                    g {
                        for (px, py) in pulse_pts {
                            circle {
                                cx: "{px:.1}",
                                cy: "{py:.1}",
                                r: "14",
                                fill: "{node_rgb}",
                                fill_opacity: "{glow_outer:.2}",
                            }
                            circle {
                                cx: "{px:.1}",
                                cy: "{py:.1}",
                                r: "7",
                                fill: "{node_rgb}",
                                fill_opacity: "{glow_inner:.2}",
                            }
                            circle {
                                cx: "{px:.1}",
                                cy: "{py:.1}",
                                r: "3",
                                fill: "{pulse_core}",
                            }
                        }
                    }
                    g { fill: "{node_rgb}", fill_opacity: "{node_alpha:.2}",
                        for (nx, ny, nr) in node_pts {
                            circle {
                                cx: "{nx:.1}",
                                cy: "{ny:.1}",
                                r: "{nr:.2}",
                            }
                        }
                    }
                }
            }

            div { class: "auth-shell-scrim", "aria-hidden": "true", "data-aeon-part": "scrim" }
            div { class: "auth-shell-content", "data-aeon-part": "content",
                {children}
            }
        }
    }
}

/// 1:1 port of `src/components/OnboardEntryPanel.tsx` + `src/components/AuthScreen.tsx`.
#[component]
pub fn AuthFlow(
    is_locked: bool,
    mut auth_mode: Signal<AuthFormMode>,
    app_machine: AeonMachineHandle<AppMachine>,
    mut snapshot: Signal<WalletSnapshot>,
    mut fiat_code: Signal<FiatCode>,
    mut fresh_mnemonic: Signal<Option<String>>,
    mut toast: Signal<Option<ToastNotice>>,
    #[props(default)] on_keys_backup: Option<EventHandler<bool>>,
) -> Element {
    let services = use_context::<Arc<AppServices>>();

    let unlock_chart = use_aeon_machine::<UnlockMachine>();
    let mut error_msg = use_signal(|| Option::<String>::None);
    let mut password = use_signal(String::new);
    let handle = use_signal(String::new);
    let mut mnemonic_input = use_signal(String::new);
    let mut shares_input = use_signal(String::new);
    let mut brc140_preview = use_signal(|| Option::<(String, String, String, usize)>::None);
    let mut root_key_input = use_signal(String::new);
    let mut restore_role = use_signal(RestoreRole::default);
    let mut offer_restore_on_lock = use_signal(|| false);
    let passphrase_input = use_signal(String::new);
    let scheme = use_signal(|| "brc157".to_string());
    let chain = use_signal(|| "main".to_string());
    let mut pending_onboard = use_signal(|| Option::<PendingOnboard>::None);
    let mut phrase_copied = use_signal(|| false);
    let mut backup_kind = use_signal(|| "split");
    let mut onboard_shares = use_signal(|| Option::<Brc140IssuedSet>::None);
    let mut saved_slices = use_signal(BTreeSet::<usize>::new);
    let mut accept_choice = use_signal(|| AcceptedCoins::Bitcoin);
    let mut protect_mode = use_signal(|| {
        let dev = services.device_auth_status();
        if handcash_platform::IS_MOBILE && dev.available {
            "device".to_string()
        } else if services.os_key_storage_available() {
            "none".to_string()
        } else {
            "password".to_string()
        }
    });
    let mut protect_pw = use_signal(String::new);
    let mut protect_confirm = use_signal(String::new);
    let mut protect_error = use_signal(|| Option::<String>::None);
    let mut protect_busy = use_signal(|| false);
    let mut device_unlock_auto_fired = use_signal(|| false);

    use_effect(move || {
        let is_keys_backup = matches!(
            pending_onboard.read().as_ref().map(|p| p.step),
            Some(OnboardStep::KeysBackup)
        );
        if let Some(cb) = on_keys_backup {
            cb.call(is_keys_backup);
        }
    });

    // ── Post-create / post-restore onboarding steps (`src/components/AuthScreen.tsx` lines 817-895) ──
    if let Some(pending) = pending_onboard.read().clone() {
        match pending.step {
            OnboardStep::History => {
                let p_next = pending.clone();
                let p_skip = pending.clone();
                let svc_hist = Arc::clone(&services);
                let local_snaps = services.list_local_brc39_archive();
                let has_local_snap = local_snaps.first().cloned();
                let has_snap = has_local_snap.is_some();
                let snap_state = if has_snap { "ready" } else { "missing" };
                return rsx! {
                    section {
                        class: "auth-screen",
                        "data-aeon-scope": "auth",
                        "data-aeon-state": "history-recovery",
                        div {
                            class: "wallet-setup-config",
                            "data-aeon-scope": "history-recovery",
                            "data-aeon-state": snap_state,
                            h2 { "Restore your history" }
                            p { class: "auth-lede",
                                "Keys are on this device. Activity, UTXOs, friends, and peer apps live in your encrypted history backup — sealed to this wallet’s key, not your unlock password."
                            }
                            if let Some(ref snap_meta) = has_local_snap {
                                p { class: "auth-lede", role: "status",
                                    "Found an on-device history snapshot ({snap_meta.bytes / 1024} KB). Restore it now or choose a backup file."
                                }
                            } else {
                                p { class: "auth-lede", role: "status",
                                    "Choose a .brc39 or .json history backup file if you saved one, or enter with a chain scan and check Settings → History later."
                                }
                            }
                            div {
                                class: "auth-actions",
                                style: "display: flex; gap: 8px; flex-wrap: wrap;",
                                "data-aeon-part": "history-recovery-actions",
                                "data-aeon-state": snap_state,
                                button::Root {
                                    variant: button::ButtonVariant::Solid,
                                    class: "btn btn-primary primary",
                                    onclick: move |_| { crate::sound::click();
                                        if let Some(ref meta) = has_local_snap {
                                            let msg = match svc_hist.restore_local_brc39_snapshot(&meta.id, None) {
                                                Ok(msg) => msg,
                                                Err(e) => {
                                                    toast.set(Some(ToastNotice { title: "Restore failed".into(), body: Some(e), tone: "error" }));
                                                    return;
                                                }
                                            };
                                            {
                                                snapshot.set(svc_hist.read_snapshot());
                                                toast.set(Some(ToastNotice {
                                                    title: "History restored".into(),
                                                    body: Some(msg),
                                                    tone: "success",
                                                }));
                                            }
                                        } else {
                                            let svc_hist = Arc::clone(&svc_hist);
                                            let p_next = p_next.clone();
                                            spawn(async move {
                                                let Some(path) = crate::platform::pick_file_async(
                                                    Some("HandCash History Backup"),
                                                    &["brc39", "json"],
                                                )
                                                .await
                                                else {
                                                    return;
                                                };
                                                let bytes = match std::fs::read(&path) {
                                                    Ok(bytes) => bytes,
                                                    Err(e) => {
                                                        toast.set(Some(ToastNotice { title: "Couldn’t read backup".into(), body: Some(e.to_string()), tone: "error" }));
                                                        return;
                                                    }
                                                };
                                                match svc_hist.restore_brc39_backup_bytes(&bytes, None) {
                                                    Ok(msg) => {
                                                        snapshot.set(svc_hist.read_snapshot());
                                                        toast.set(Some(ToastNotice {
                                                            title: "History restored".into(),
                                                            body: Some(msg),
                                                            tone: "success",
                                                        }));
                                                    }
                                                    Err(e) => {
                                                        toast.set(Some(ToastNotice {
                                                            title: "Restore failed".into(),
                                                            body: Some(e),
                                                            tone: "error",
                                                        }));
                                                        return;
                                                    }
                                                }
                                                let mut next = p_next;
                                                next.balance_sats = snapshot.read().balance.displayed_sats;
                                                next.step = OnboardStep::Protect;
                                                pending_onboard.set(Some(next));
                                            });
                                            return;
                                        }
                                        let mut next = p_next.clone();
                                        next.balance_sats = snapshot.read().balance.displayed_sats;
                                        next.step = OnboardStep::Protect;
                                        pending_onboard.set(Some(next));
                                    },
                                    button::Label { "Restore history" }
                                }
                                button::Root {
                                    variant: button::ButtonVariant::Ghost,
                                    class: "btn btn-ghost",
                                    onclick: move |_| { crate::sound::click();
                                        let mut next = p_skip.clone();
                                        next.step = OnboardStep::Protect;
                                        pending_onboard.set(Some(next));
                                    },
                                    button::Label { "Continue without history" }
                                }
                            }
                        }
                    }
                };
            }
            OnboardStep::KeysBackup => {
                let cur_kind = *backup_kind.read();
                let phrase_text = pending.mnemonic.clone().unwrap_or_default();
                let words: Vec<String> = phrase_text
                    .split_whitespace()
                    .map(ToString::to_string)
                    .collect();
                let threshold = onboard_shares
                    .read()
                    .as_ref()
                    .map(|s| s.threshold)
                    .unwrap_or(2);
                let can_confirm = if cur_kind == "split" {
                    saved_slices.read().len() >= threshold
                } else {
                    *phrase_copied.read()
                };
                let svc_confirm = Arc::clone(&services);
                let svc_defer = Arc::clone(&services);
                let svc_slices = Arc::clone(&services);
                let svc_rotate = Arc::clone(&services);
                let p_confirm = pending.clone();
                let p_defer = pending.clone();
                let phrase_for_copy = phrase_text.clone();
                let share_set_opt = onboard_shares.read().clone();
                return rsx! {
                    section {
                        class: "auth-screen",
                        "data-aeon-scope": "auth",
                        "data-aeon-state": "keys-backup",
                        div {
                            class: "wallet-setup-config keys-backup",
                            "data-aeon-scope": "create-keys-backup",
                            header { class: "keys-backup-head",
                                h2 { "Save recovery backup" }
                                div { class: "keys-backup-tabs", role: "tablist", aria_label: "Backup kind",
                                    button {
                                        r#type: "button",
                                        role: "tab",
                                        aria_selected: if cur_kind == "split" { "true" } else { "false" },
                                        class: if cur_kind == "split" {
                                            "btn btn-primary keys-backup-tab"
                                        } else {
                                            "btn btn-ghost keys-backup-tab"
                                        },
                                        onclick: move |_| { crate::sound::click();
                                            match svc_slices.load_or_issue_brc140_set() {
                                                Ok(set) => {
                                                    saved_slices.set(BTreeSet::new());
                                                    onboard_shares.set(Some(set));
                                                    backup_kind.set("split");
                                                }
                                                Err(e) => toast.set(Some(ToastNotice {
                                                    title: "Couldn’t prepare slices".into(),
                                                    body: Some(e),
                                                    tone: "error",
                                                })),
                                            }
                                        },
                                        "Key slices (Recommended)"
                                    }
                                    button {
                                        r#type: "button",
                                        role: "tab",
                                        aria_selected: if cur_kind == "phrase" { "true" } else { "false" },
                                        class: if cur_kind == "phrase" {
                                            "btn btn-primary keys-backup-tab"
                                        } else {
                                            "btn btn-ghost keys-backup-tab"
                                        },
                                        onclick: move |_| { crate::sound::click();
                                            backup_kind.set("phrase");
                                            onboard_shares.set(None);
                                            saved_slices.set(BTreeSet::new());
                                        },
                                        "24-word phrase"
                                    }
                                }
                            }
                            div { class: "keys-backup-body", "data-aeon-scroll": "hover",
                                if cur_kind == "phrase" {
                                    div { class: "split-backup-shares",
                                        ol {
                                            class: "recovery-phrase-grid",
                                            "data-words": "{words.len()}",
                                            for (i, word) in words.iter().enumerate() {
                                                li { key: "{i}-{word}",
                                                    span { class: "recovery-phrase-index", "{i + 1}" }
                                                    span { class: "recovery-phrase-word", "{word}" }
                                                }
                                            }
                                        }
                                    }
                                } else if let Some(set) = share_set_opt {
                                    div { class: "split-backup-shares",
                                        KeySliceList {
                                            set,
                                            saved_indices: saved_slices,
                                            toast,
                                            on_rotate: move |_| {
                                                match svc_rotate.rotate_brc140_set() {
                                                    Ok(next_set) => {
                                                        saved_slices.set(BTreeSet::new());
                                                        onboard_shares.set(Some(next_set));
                                                        toast.set(Some(ToastNotice {
                                                            title: "New slice set".into(),
                                                            body: Some("Slices from the previous set will not combine with these.".into()),
                                                            tone: "success",
                                                        }));
                                                    }
                                                    Err(e) => toast.set(Some(ToastNotice {
                                                        title: "Rotate failed".into(),
                                                        body: Some(e),
                                                        tone: "error",
                                                    })),
                                                }
                                            },
                                        }
                                    }
                                }
                            }
                            footer { class: "keys-backup-foot",
                                if cur_kind == "phrase" {
                                    button::Root {
                                        variant: button::ButtonVariant::Ghost,
                                        class: "btn btn-ghost",
                                        onclick: move |_| { crate::sound::click();
                                            if let Err(e) = crate::state::copy_secret_to_clipboard(&phrase_for_copy) {
                                                toast.set(Some(ToastNotice { title: "Copy failed".into(), body: Some(e), tone: "error" }));
                                                return;
                                            }
                                            toast.set(Some(ToastNotice {
                                                title: "Copied recovery phrase".into(),
                                                body: Some("Clipboard auto-clears in 60s.".into()),
                                                tone: "success",
                                            }));
                                            phrase_copied.set(true);
                                        },
                                        button::Label { "Copy phrase" }
                                    }
                                }
                                button::Root {
                                    variant: button::ButtonVariant::Solid,
                                    class: "btn btn-primary",
                                    disabled: !can_confirm,
                                    onclick: move |_| { crate::sound::click();
                                        if !svc_confirm.mark_keys_backup_confirmed(cur_kind) {
                                            toast.set(Some(ToastNotice { title: "Couldn’t save backup confirmation".into(), body: None, tone: "error" }));
                                            return;
                                        }
                                        toast.set(Some(ToastNotice {
                                            title: "Recovery backup saved".into(),
                                            body: None,
                                            tone: "success",
                                        }));
                                        let mut next = p_confirm.clone();
                                        next.step = OnboardStep::Accept;
                                        if let Some(cb) = on_keys_backup {
                                            cb.call(false);
                                        }
                                        pending_onboard.set(Some(next));
                                    },
                                    button::Label { "I’ve saved it — continue" }
                                }
                                button::Root {
                                    variant: button::ButtonVariant::Ghost,
                                    class: "btn btn-ghost",
                                    "data-aeon-part": "backup-later",
                                    onclick: move |_| { crate::sound::click();
                                        svc_defer.mark_keys_backup_deferred();
                                        let mut next = p_defer.clone();
                                        next.step = OnboardStep::Accept;
                                        if let Some(cb) = on_keys_backup {
                                            cb.call(false);
                                        }
                                        pending_onboard.set(Some(next));
                                    },
                                    button::Label { "Set up keys later" }
                                }
                            }
                        }
                    }
                };
            }
            OnboardStep::Accept => {
                let choice = *accept_choice.read();
                let svc_accept = Arc::clone(&services);
                let p_accept = pending.clone();
                return rsx! {
                    section {
                        class: "auth-screen",
                        "data-aeon-scope": "auth",
                        "data-aeon-state": "accept",
                        div {
                            class: "wallet-setup-config",
                            "data-aeon-scope": "onboard-accept",
                            "data-aeon-state": choice.as_str(),
                            h2 { "What do you want to accept?" }
                            p { class: "auth-lede",
                                "Just Bitcoin SV is the default. You can change this later in Settings."
                            }
                            div {
                                class: "wallet-setup-options onboard-accept-options",
                                role: "radiogroup",
                                aria_label: "Accept",
                                for opt in AcceptedCoins::CHOICES {
                                    {
                                        let active = choice == opt;
                                        let cls = if active {
                                            "wallet-setup-option onboard-accept-option is-selected"
                                        } else {
                                            "wallet-setup-option onboard-accept-option"
                                        };
                                        let coins: &[&str] = match opt {
                                            AcceptedCoins::Bitcoin => &["bsv"],
                                            AcceptedCoins::All => ACCEPT_ALL_COINS,
                                        };
                                        let svc_opt = Arc::clone(&svc_accept);
                                        rsx! {
                                            label { key: "{opt.as_str()}", class: "{cls}",
                                                input {
                                                    r#type: "radio",
                                                    name: "onboard-accept",
                                                    value: opt.as_str(),
                                                    checked: active,
                                                    onchange: move |_| {
                                                        accept_choice.set(opt);
                                                        svc_opt.save_accepted_coins(opt);
                                                    },
                                                }
                                                span { class: "onboard-accept-icons", aria_hidden: "true",
                                                    for coin in coins.iter().copied() {
                                                        span {
                                                            key: "{coin}",
                                                            class: "onboard-accept-icon",
                                                            "data-coin": "{coin}",
                                                            TickerCoinMark { coin, size: 28 }
                                                        }
                                                    }
                                                }
                                                span { class: "wallet-setup-option-body",
                                                    strong { "{opt.title()}" }
                                                    span { "{opt.description()}" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            div {
                                class: "auth-actions",
                                style: "margin-top: 16px;",
                                "data-aeon-part": "onboard-accept-actions",
                                button::Root {
                                    variant: button::ButtonVariant::Solid,
                                    class: "btn btn-primary auth-submit",
                                    onclick: move |_| { crate::sound::click();
                                        services.save_accepted_coins(*accept_choice.read());
                                        let mut next = p_accept.clone();
                                        next.step = OnboardStep::Fiat;
                                        pending_onboard.set(Some(next));
                                    },
                                    button::Label { "Continue" }
                                }
                            }
                        }
                    }
                };
            }
            OnboardStep::Fiat => {
                let current_fiat = *fiat_code.read();
                let svc_fiat = Arc::clone(&services);
                let p_fiat = pending.clone();
                return rsx! {
                    section {
                        class: "auth-screen",
                        "data-aeon-scope": "auth",
                        "data-aeon-state": "fiat",
                        div {
                            class: "wallet-setup-config",
                            "data-aeon-scope": "onboard-fiat",
                            "data-aeon-state": current_fiat.as_str(),
                            h2 { "Show balances in" }
                            p { class: "auth-lede",
                                "Government currency for totals on the home screen. You can change this anytime from Activity."
                            }
                            div {
                                class: "onboard-fiat-options",
                                role: "listbox",
                                aria_label: "Government currency",
                                "data-aeon-part": "fiat",
                                for code in FiatCode::ALL {
                                    {
                                        let selected = code == current_fiat;
                                        let state_attr = if selected { "selected" } else { "idle" };
                                        let svc_pick = Arc::clone(&svc_fiat);
                                        rsx! {
                                            button {
                                                key: "{code.as_str()}",
                                                r#type: "button",
                                                role: "option",
                                                class: "onboard-fiat-option",
                                                aria_selected: if selected { "true" } else { "false" },
                                                aria_label: "{code.iso()} — {code.name()}",
                                                "data-aeon-state": state_attr,
                                                onclick: move |_| { crate::sound::click();
                                                    fiat_code.set(code);
                                                    svc_pick.save_fiat_currency(code);
                                                },
                                                span { class: "onboard-fiat-flag", aria_hidden: "true",
                                                    crate::icons::FiatFlagIcon { code, size: 22 }
                                                }
                                                span { class: "onboard-fiat-iso", "{code.iso()}" }
                                            }
                                        }
                                    }
                                }
                            }
                            div {
                                class: "auth-actions",
                                style: "margin-top: 16px;",
                                "data-aeon-part": "onboard-fiat-actions",
                                button::Root {
                                    variant: button::ButtonVariant::Solid,
                                    class: "btn btn-primary auth-submit",
                                    onclick: move |_| { crate::sound::click();
                                        let mut next = p_fiat.clone();
                                        next.step = OnboardStep::Protect;
                                        pending_onboard.set(Some(next));
                                    },
                                    button::Label { "Continue" }
                                }
                            }
                        }
                    }
                };
            }
            OnboardStep::Services | OnboardStep::BackupOptions => {
                let p_adv = pending.clone();
                return rsx! {
                    section {
                        class: "auth-screen",
                        "data-aeon-scope": "auth",
                        "data-aeon-state": pending.step.as_attr(),
                        div { class: "wallet-setup-config",
                            h2 { "Wallet services ready" }
                            button::Root {
                                variant: button::ButtonVariant::Solid,
                                class: "btn btn-primary auth-submit",
                                onclick: move |_| { crate::sound::click();
                                    let mut next = p_adv.clone();
                                    next.step = OnboardStep::Accept;
                                    pending_onboard.set(Some(next));
                                },
                                button::Label { "Continue" }
                            }
                        }
                    }
                };
            }
            OnboardStep::Protect => {
                let none_allowed = services.os_key_storage_available();
                let dev_status = services.device_auth_status();
                let device_available = dev_status.available;
                let device_label = dev_status
                    .biometry_label
                    .unwrap_or_else(|| "Fingerprint / device lock".to_string());
                let both_label = format!("Password + {device_label}");
                let device_unavail_text = format!("{device_label} is not available on this device");
                let cur_mode = protect_mode.read().clone();
                let needs_password = cur_mode == "password" || cur_mode == "both";
                let busy = *protect_busy.read();
                let svc_protect = Arc::clone(&services);
                let p_protect = pending.clone();
                let options: [(&str, &str, &str, bool); 4] = [
                    (
                        "none",
                        "None",
                        "Open this wallet on this device without a prompt.",
                        false,
                    ),
                    (
                        "password",
                        "Password",
                        "Unlock with a HandCash password you choose.",
                        false,
                    ),
                    (
                        "device",
                        device_label.as_str(),
                        "Unlock with this device’s fingerprint or lock screen.",
                        true,
                    ),
                    (
                        "both",
                        both_label.as_str(),
                        "Either your password or this device can unlock.",
                        true,
                    ),
                ];
                return rsx! {
                    section {
                        class: "auth-screen",
                        "data-aeon-scope": "auth",
                        "data-aeon-state": "protect",
                        div {
                            class: "wallet-setup-config",
                            "data-aeon-scope": "onboard-protect",
                            h2 { "Protect this device" }
                            p { class: "auth-lede",
                                "Choose how HandCash unlocks on this computer. You can change this later in Settings."
                            }
                            div {
                                class: "wallet-setup-options",
                                role: "radiogroup",
                                aria_label: "Device lock",
                                for (id, title, desc, needs_device) in options {
                                    {
                                        let no_keystore = id == "none" && !none_allowed;
                                        let disabled = (needs_device && !device_available) || no_keystore;
                                        let active = cur_mode == id;
                                        let cls = match (active, disabled) {
                                            (true, true) => "wallet-setup-option is-selected is-disabled",
                                            (true, false) => "wallet-setup-option is-selected",
                                            (false, true) => "wallet-setup-option is-disabled",
                                            (false, false) => "wallet-setup-option",
                                        };
                                        let sub = if no_keystore {
                                            NO_KEYSTORE_TEXT
                                        } else if disabled {
                                            device_unavail_text.as_str()
                                        } else {
                                            desc
                                        };
                                        let id_owned = id.to_string();
                                        rsx! {
                                            label { key: "{id}", class: "{cls}",
                                                input {
                                                    r#type: "radio",
                                                    name: "onboard-lock",
                                                    value: "{id}",
                                                    checked: active,
                                                    disabled: disabled,
                                                    onchange: move |_| {
                                                        if !disabled {
                                                            protect_error.set(None);
                                                            protect_mode.set(id_owned.clone());
                                                        }
                                                    },
                                                }
                                                span { class: "wallet-setup-option-body",
                                                    strong { "{title}" }
                                                    span { "{sub}" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            if needs_password {
                                div { class: "auth-form", style: "margin-top: 8px;",
                                    PasswordField {
                                        id: "onboard-lock-password",
                                        label: "HandCash password",
                                        placeholder: "10+ chars, letter and number",
                                        value: protect_pw,
                                    }
                                    p { class: "password-hint",
                                        "This password unlocks the wallet on this device. Don’t forget it."
                                    }
                                    PasswordField {
                                        id: "onboard-lock-password-confirm",
                                        label: "Confirm password",
                                        placeholder: "Type it again",
                                        value: protect_confirm,
                                    }
                                }
                            }
                            if let Some(ref err) = *protect_error.read() {
                                p { class: "error auth-error", role: "alert", "{err}" }
                            }
                            div {
                                class: "auth-actions",
                                style: "margin-top: 16px;",
                                "data-aeon-part": "onboard-protect-actions",
                                "data-aeon-state": "idle",
                                button::Root {
                                    variant: button::ButtonVariant::Solid,
                                    class: "btn btn-primary auth-submit",
                                    disabled: busy,
                                    onclick: move |_| { crate::sound::click();
                                        if *protect_busy.read() {
                                            return;
                                        }
                                        protect_error.set(None);
                                        let m = protect_mode.read().clone();
                                        let pw = protect_pw.read().clone();
                                        let cpw = protect_confirm.read().clone();
                                        if (m == "password" || m == "both") && pw != cpw {
                                            protect_error.set(Some("Passwords do not match".into()));
                                            return;
                                        }
                                        let user_pw = if m == "password" || m == "both" {
                                            Some(pw)
                                        } else {
                                            None
                                        };
                                        protect_busy.set(true);
                                        let svc = Arc::clone(&svc_protect);
                                        let wrap_pw = p_protect.wrap_password.clone();
                                        let completion = p_protect.completion_event();
                                        spawn(async move {
                                            let res = tokio::task::spawn_blocking(move || {
                                                svc.apply_onboard_lock(&wrap_pw, &m, user_pw.as_deref())
                                            })
                                            .await;
                                            protect_busy.set(false);
                                            match res {
                                                Ok(Ok(())) => {
                                                    protect_pw.set(String::new());
                                                    protect_confirm.set(String::new());
                                                    app_machine.send(completion);
                                                    pending_onboard.set(None);
                                                }
                                                Ok(Err(e)) => {
                                                    protect_error.set(Some(e));
                                                }
                                                Err(e) => {
                                                    protect_error.set(Some(format!("Lock setup failed: {e}")));
                                                }
                                            }
                                        });
                                    },
                                    button::Label { if busy { "Working…" } else { "Continue" } }
                                }
                            }
                        }
                    }
                };
            }
        }
    }

    // Wiping returns the app to onboarding without remounting this form.
    // An old unlock selection is only valid while a vault is locked.
    let mode = match (*auth_mode.read(), is_locked) {
        (AuthFormMode::Unlock, false) => AuthFormMode::Entry,
        (mode, _) => mode,
    };

    // ── OnboardEntryPanel (`src/components/OnboardEntryPanel.tsx`) ──
    if !is_locked && mode == AuthFormMode::Entry {
        let tagline = AUTH_ENTRY_TAGLINES[0];
        let app_ctx = app_machine.context();
        let recovery_only = app_ctx.recovery_only;
        let recovery_notice = if recovery_only { app_ctx.error.clone() } else { None };
        let svc_migrate_entry = Arc::clone(&services);
        return rsx! {
            section {
                class: "auth-screen",
                "data-aeon-scope": "auth",
                "data-aeon-state": if recovery_only { "recovery-only" } else { "onboard-entry" },
                div { class: "auth-entry-brand", "data-aeon-part": "entry-brand",
                    BrandLogo { size: 48, show_wordmark: true }
                }
                if let Some(ref notice) = recovery_notice {
                    p { class: "error auth-error", "{notice}" }
                }
                div { class: "auth-entry-actions", "data-aeon-part": "entry-actions",
                    button::Root {
                        variant: button::ButtonVariant::Solid,
                        class: "btn btn-primary auth-entry-primary",
                        "data-aeon-part": "sign-in",
                        onclick: move |_| { crate::sound::click();
                            error_msg.set(None);
                            auth_mode.set(AuthFormMode::Signin);
                        },
                        button::Label { "Sign in to HandCash Desktop" }
                    }
                    if !recovery_only {
                        button::Root {
                            variant: button::ButtonVariant::Ghost,
                            class: "btn btn-ghost auth-entry-secondary",
                            "data-aeon-part": "create",
                            onclick: move |_| { crate::sound::click();
                                error_msg.set(None);
                                auth_mode.set(AuthFormMode::Create);
                            },
                            button::Label { "Create new wallet" }
                        }
                    }
                }
                p { class: "auth-alt",
                    button::Root {
                        variant: button::ButtonVariant::Ghost,
                        class: "auth-alt-link",
                        "data-aeon-part": "migrate",
                        onclick: move |_| { crate::sound::click();
                            error_msg.set(None);
                            match resolve_migration_entry_action(&svc_migrate_entry, recovery_only) {
                                Ok(next_mode) => auth_mode.set(next_mode),
                                Err(err) => error_msg.set(Some(err)),
                            }
                        },
                        button::Label { "Migrate from handcash.io" }
                    }
                }
                p {
                    aria_live: "polite",
                    class: "auth-entry-tagline is-in",
                    "data-aeon-part": "entry-tagline",
                    "{tagline}"
                }
            }
        };
    }

    // ── DeviceSignInPanel (`src/components/DeviceSignInPanel.tsx`) ──
    if !is_locked && mode == AuthFormMode::Signin {
        let recovery_only = app_machine.context().recovery_only;
        let svc_migrate_signin = Arc::clone(&services);
        return rsx! {
            section {
                class: "auth-screen",
                "data-aeon-scope": "auth",
                "data-aeon-state": "signin",
                DeviceSignInPanel {
                    on_start_migration: move |_| {
                        error_msg.set(None);
                        match resolve_migration_entry_action(&svc_migrate_signin, recovery_only) {
                            Ok(next_mode) => auth_mode.set(next_mode),
                            Err(err) => error_msg.set(Some(err)),
                        }
                    },
                    on_other_ways: move |_| {
                        error_msg.set(None);
                        auth_mode.set(AuthFormMode::Shares);
                    },
                    on_recovery: move |_| {
                        error_msg.set(None);
                        auth_mode.set(AuthFormMode::Shares);
                    },
                    on_cancel: move |_| {
                        error_msg.set(None);
                        auth_mode.set(AuthFormMode::Entry);
                    },
                }
            }
        };
    }

    let is_restore = mode.is_restore_method();
    let migration_armed = mode == AuthFormMode::Create && services.peek_cloud_migration_intent();
    let title = if is_restore {
        "Restore on this device"
    } else if migration_armed {
        "Migrate from handcash.io"
    } else if mode == AuthFormMode::Create {
        "Create wallet"
    } else {
        "Welcome back"
    };

    let lede = match mode {
        AuthFormMode::Phrase => {
            "Enter your recovery phrase, 12 or 24 words. Same phrase = same identity on Desktop or Mobile."
        }
        AuthFormMode::Shares => {
            "Recommended — paste at least 2 BRC-140 key slices from the same set, one per line. HandCash matches them automatically."
        }
        AuthFormMode::Key => "Paste your emergency root key (64 hex chars).",
        AuthFormMode::Create if migration_armed => {
            "Create a receiving wallet first. HandCash will open Import next so you can sign in on handcash.io, scan, and sweep your funds."
        }
        AuthFormMode::Create => "Your keys stay on this device.",
        AuthFormMode::Unlock | AuthFormMode::Entry | AuthFormMode::Signin | AuthFormMode::Migration => {
            if (services.should_auto_unlock() || services.is_no_device_lock())
                && unlock_chart.state() != MachineUnlockState::Failed
            {
                "Opening your wallet on this device."
            } else if services.can_unlock_with_device() && services.has_memorable_password() {
                "Unlock with this device or your HandCash password."
            } else if services.can_unlock_with_device() {
                "Unlock with this device’s fingerprint or lock screen."
            } else if services.has_memorable_password() {
                "Enter your HandCash password to unlock."
            } else {
                "Unlock with this device, or restore from a backup."
            }
        }
    };

    let can_device_unlock = is_locked && mode == AuthFormMode::Unlock && services.can_unlock_with_device();
    let has_mem_pw = services.has_memorable_password();
    let device_label = services
        .device_auth_status()
        .biometry_label
        .unwrap_or_else(|| "Fingerprint / device lock".to_string());

    let svc_auto_dev = Arc::clone(&services);
    use_effect(move || {
        let cur_mode = match (*auth_mode.read(), is_locked) {
            (AuthFormMode::Unlock, false) => AuthFormMode::Entry,
            (m, _) => m,
        };
        if !is_locked || cur_mode != AuthFormMode::Unlock {
            device_unlock_auto_fired.set(false);
            return;
        }
        if *device_unlock_auto_fired.read()
            || !svc_auto_dev.can_unlock_with_device()
            || unlock_chart.state() == MachineUnlockState::Opening
        {
            return;
        }
        device_unlock_auto_fired.set(true);
        error_msg.set(None);
        if unlock_chart.state() == MachineUnlockState::Failed {
            unlock_chart.send(UnlockEvent::Retry);
        }
        unlock_chart.send(UnlockEvent::Start {
            factor: UnlockSetupFactor::Approved,
            progress: password_progress(),
        });
        let svc_run = Arc::clone(&svc_auto_dev);
        let svc_post = Arc::clone(&svc_auto_dev);
        spawn(async move {
            let res = tokio::task::spawn_blocking(move || {
                let sum = svc_run.unlock_with_device("Unlock HandCash")?;
                let snap = svc_run.read_snapshot();
                Ok::<(SessionSummary, WalletSnapshot), String>((sum, snap))
            })
            .await;
            match res {
                Ok(Ok((sum, snap))) => {
                    crate::platform::release_unlock_window_dominance();
                    password.set(String::new());
                    unlock_chart.send(UnlockEvent::Success);
                    let sats = snap.balance.displayed_sats;
                    snapshot.set(snap);
                    app_machine.send(AppEvent::Unlocked {
                        profile: session_to_wallet_profile(&sum),
                        balance_sats: sats,
                    });
                    svc_post.spawn_sync_identities_from_peers();
                    svc_post.spawn_recompose_if_empty(false);
                    svc_post.spawn_holding_service();
                }
                Ok(Err(err)) => {
                    let cancelled = err.to_lowercase().contains("cancel");
                    unlock_chart.send(UnlockEvent::Fail {
                        error: err.clone(),
                        cancelled,
                        blocked: false,
                    });
                    offer_restore_on_lock.set(true);
                    if !cancelled {
                        error_msg.set(Some(err));
                    }
                }
                Err(e) => {
                    let err = format!("Device unlock failed: {e}");
                    unlock_chart.send(UnlockEvent::Fail {
                        error: err.clone(),
                        cancelled: false,
                        blocked: false,
                    });
                    error_msg.set(Some(err));
                }
            }
        });
    });

    let primary_label = if is_restore {
        "Restore".to_string()
    } else if mode == AuthFormMode::Create {
        "Create".to_string()
    } else if can_device_unlock && !has_mem_pw {
        format!("Unlock with {device_label}")
    } else {
        "Unlock".to_string()
    };

    let submitting = unlock_chart.state() == MachineUnlockState::Opening;
    let unlock_state_attr = unlock_chart.state_attr();
    let submit_label = if submitting {
        "Working…".to_string()
    } else {
        primary_label
    };
    let svc_submit = Arc::clone(&services);
    let svc_dev_btn = Arc::clone(&services);
    let shares_found = extract_brc140_shares(&shares_input.read()).len();

    rsx! {
        section {
            class: "auth-screen",
            "data-aeon-scope": "auth",
            "data-aeon-state": "{unlock_state_attr}",

            div { class: "auth-copy",
                h1 { class: "auth-title", "{title}" }
                p { class: "auth-lede", "{lede}" }
            }

            form {
                class: "auth-form",
                "data-aeon-part": "form",
                onsubmit: move |e| {
                    e.prevent_default();
                    error_msg.set(None);
                    if unlock_chart.state() == MachineUnlockState::Failed {
                        unlock_chart.send(UnlockEvent::Retry);
                    }
                    let setup_factor = match mode {
                        AuthFormMode::Create => UnlockSetupFactor::Create,
                        AuthFormMode::Phrase | AuthFormMode::Key | AuthFormMode::Shares => {
                            UnlockSetupFactor::Restore
                        }
                        _ => UnlockSetupFactor::Approved,
                    };
                    unlock_chart.send(UnlockEvent::Start {
                        factor: setup_factor,
                        progress: password_progress(),
                    });

                    match mode {
                        AuthFormMode::Unlock | AuthFormMode::Entry | AuthFormMode::Signin | AuthFormMode::Migration => {
                            let pw = password.read().clone();
                            if pw.is_empty() && svc_submit.can_unlock_with_device() {
                                let svc_run = Arc::clone(&svc_submit);
                                let svc_post = Arc::clone(&svc_submit);
                                spawn(async move {
                                    let res = tokio::task::spawn_blocking(move || {
                                        let sum = svc_run.unlock_with_device("Unlock HandCash")?;
                                        let snap = svc_run.read_snapshot();
                                        Ok::<(SessionSummary, WalletSnapshot), String>((sum, snap))
                                    })
                                    .await;
                                    match res {
                                        Ok(Ok((sum, snap))) => {
                                            crate::platform::release_unlock_window_dominance();
                                            password.set(String::new());
                                            unlock_chart.send(UnlockEvent::Success);
                                            let sats = snap.balance.displayed_sats;
                                            snapshot.set(snap);
                                            app_machine.send(AppEvent::Unlocked {
                                                profile: session_to_wallet_profile(&sum),
                                                balance_sats: sats,
                                            });
                                            svc_post.spawn_sync_identities_from_peers();
                                            svc_post.spawn_recompose_if_empty(false);
                                            svc_post.spawn_holding_service();
                                        }
                                        Ok(Err(err)) => {
                                            let cancelled = err.to_lowercase().contains("cancel");
                                            unlock_chart.send(UnlockEvent::Fail {
                                                error: err.clone(),
                                                cancelled,
                                                blocked: false,
                                            });
                                            offer_restore_on_lock.set(true);
                                            if !cancelled {
                                                error_msg.set(Some(err));
                                            }
                                        }
                                        Err(e) => {
                                            let err = format!("Device unlock failed: {e}");
                                            unlock_chart.send(UnlockEvent::Fail {
                                                error: err.clone(),
                                                cancelled: false,
                                                blocked: false,
                                            });
                                            error_msg.set(Some(err));
                                        }
                                    }
                                });
                                return;
                            }
                            let unlock_res = if pw.is_empty() && svc_submit.is_no_device_lock() {
                                svc_submit.try_auto_unlock().unwrap_or_else(|| {
                                    Err("This wallet has no unlock factor on this device. Restore from a backup.".into())
                                })
                            } else if pw.is_empty() && !svc_submit.has_memorable_password() {
                                Err("This wallet has no unlock factor on this device. Restore from a backup.".into())
                            } else {
                                svc_submit.unlock_with_password(&pw)
                            };
                            match unlock_res {
                                Ok(sum) => {
                                    crate::platform::release_unlock_window_dominance();
                                    password.set(String::new());
                                    unlock_chart.send(UnlockEvent::Success);
                                    let snap = svc_submit.read_snapshot();
                                    let sats = snap.balance.displayed_sats;
                                    snapshot.set(snap);
                                    app_machine.send(AppEvent::Unlocked {
                                        profile: session_to_wallet_profile(&sum),
                                        balance_sats: sats,
                                    });
                                    svc_submit.spawn_sync_identities_from_peers();
                                    svc_submit.spawn_recompose_if_empty(false);
                                    svc_submit.spawn_holding_service();
                                }
                                Err(err) => {
                                    unlock_chart.send(UnlockEvent::Fail {
                                        error: err.clone(),
                                        cancelled: false,
                                        blocked: false,
                                    });
                                    offer_restore_on_lock.set(true);
                                    error_msg.set(Some(err));
                                }
                            }
                        }
                        AuthFormMode::Create => {
                            let eff_handle = handle.read().trim().to_string();
                            let c = chain.read().clone();
                            match svc_submit.create_vault_onboard(&eff_handle, &c) {
                                Ok((sum, phrase, wrap_pw)) => {
                                    fresh_mnemonic.set(phrase.clone());
                                    phrase_copied.set(false);
                                    saved_slices.set(BTreeSet::new());
                                    match svc_submit.load_or_issue_brc140_set() {
                                        Ok(set) => {
                                            onboard_shares.set(Some(set));
                                            backup_kind.set("split");
                                        }
                                        Err(_) => {
                                            onboard_shares.set(None);
                                            backup_kind.set("phrase");
                                        }
                                    }
                                    unlock_chart.send(UnlockEvent::Success);
                                    let snap = svc_submit.read_snapshot();
                                    let sats = snap.balance.displayed_sats;
                                    snapshot.set(snap);
                                    if let Some(cb) = on_keys_backup {
                                        cb.call(true);
                                    }
                                    pending_onboard.set(Some(PendingOnboard {
                                        profile: sum,
                                        balance_sats: sats,
                                        wrap_password: wrap_pw,
                                        mnemonic: phrase,
                                        step: OnboardStep::KeysBackup,
                                    }));
                                }
                                Err(err) => {
                                    unlock_chart.send(UnlockEvent::Fail {
                                        error: err.clone(),
                                        cancelled: false,
                                        blocked: false,
                                    });
                                    error_msg.set(Some(err));
                                }
                            }
                        }
                        AuthFormMode::Phrase => {
                            let eff_handle = handle.read().trim().to_string();
                            let m = mnemonic_input.read().clone();
                            let pass = passphrase_input.read().clone();
                            let c = chain.read().clone();
                            let sch = match scheme.read().as_str() {
                                "brc75" => MnemonicScheme::Brc75,
                                "legacy" => MnemonicScheme::LegacyHd,
                                _ => MnemonicScheme::Brc157,
                            };
                            match svc_submit.restore_vault_onboard(&eff_handle, &m, &pass, &c, sch) {
                                Ok((sum, wrap_pw)) => {
                                    mnemonic_input.set(String::new());
                                    unlock_chart.send(UnlockEvent::Success);
                                    svc_submit.spawn_sync_identities_from_peers();
                                    svc_submit.spawn_recompose_if_empty(false);
                                    svc_submit.spawn_holding_service();
                                    let snap = svc_submit.read_snapshot();
                                    let sats = snap.balance.displayed_sats;
                                    snapshot.set(snap);
                                    pending_onboard.set(Some(PendingOnboard {
                                        profile: sum,
                                        balance_sats: sats,
                                        wrap_password: wrap_pw,
                                        mnemonic: None,
                                        step: OnboardStep::History,
                                    }));
                                }
                                Err(err) => {
                                    unlock_chart.send(UnlockEvent::Fail {
                                        error: err.clone(),
                                        cancelled: false,
                                        blocked: false,
                                    });
                                    error_msg.set(Some(err));
                                }
                            }
                        }
                        AuthFormMode::Key => {
                            let eff_handle = handle.read().trim().to_string();
                            let rk = root_key_input.read().clone();
                            let c = chain.read().clone();
                            match svc_submit.restore_vault_root_key_onboard(&eff_handle, &rk, &c) {
                                Ok((sum, wrap_pw)) => {
                                    root_key_input.set(String::new());
                                    unlock_chart.send(UnlockEvent::Success);
                                    svc_submit.spawn_sync_identities_from_peers();
                                    svc_submit.spawn_recompose_if_empty(false);
                                    svc_submit.spawn_holding_service();
                                    let snap = svc_submit.read_snapshot();
                                    let sats = snap.balance.displayed_sats;
                                    snapshot.set(snap);
                                    pending_onboard.set(Some(PendingOnboard {
                                        profile: sum,
                                        balance_sats: sats,
                                        wrap_password: wrap_pw,
                                        mnemonic: None,
                                        step: OnboardStep::History,
                                    }));
                                }
                                Err(err) => {
                                    unlock_chart.send(UnlockEvent::Fail {
                                        error: err.clone(),
                                        cancelled: false,
                                        blocked: false,
                                    });
                                    error_msg.set(Some(err));
                                }
                            }
                        }
                        AuthFormMode::Shares => {
                            let eff_handle = handle.read().trim().to_string();
                            let raw_shares = shares_input.read().clone();
                            let c = chain.read().clone();
                            // Require explicit user confirmation of the recovered wallet identity before restoring (`HC-S02-01`).
                            let confirmed_ik = brc140_preview.read().as_ref().map(|p| p.0.clone());
                            let Some(expected_ik) = confirmed_ik else {
                                match AppServices::preview_brc140_shares_recovery(&raw_shares) {
                                    Ok(rec) => {
                                        brc140_preview.set(Some((
                                            rec.identity_key.clone(),
                                            rec.address.clone(),
                                            rec.integrity.clone(),
                                            rec.shares_used.len(),
                                        )));
                                        unlock_chart.send(UnlockEvent::Fail {
                                            error: "Verify the recovered wallet identity below, then click Restore again to confirm.".into(),
                                            cancelled: true,
                                            blocked: false,
                                        });
                                    }
                                    Err(err) => {
                                        unlock_chart.send(UnlockEvent::Fail {
                                            error: err.clone(),
                                            cancelled: false,
                                            blocked: false,
                                        });
                                        error_msg.set(Some(err));
                                    }
                                }
                                return;
                            };
                            match svc_submit.restore_vault_brc140_shares_onboard_confirmed(
                                &eff_handle,
                                &raw_shares,
                                &c,
                                &expected_ik,
                            ) {
                                Ok((sum, wrap_pw)) => {
                                    shares_input.set(String::new());
                                    brc140_preview.set(None);
                                    unlock_chart.send(UnlockEvent::Success);
                                    svc_submit.spawn_sync_identities_from_peers();
                                    svc_submit.spawn_recompose_if_empty(false);
                                    svc_submit.spawn_holding_service();
                                    let snap = svc_submit.read_snapshot();
                                    let sats = snap.balance.displayed_sats;
                                    snapshot.set(snap);
                                    pending_onboard.set(Some(PendingOnboard {
                                        profile: sum,
                                        balance_sats: sats,
                                        wrap_password: wrap_pw,
                                        mnemonic: None,
                                        step: OnboardStep::History,
                                    }));
                                }
                                Err(err) => {
                                    unlock_chart.send(UnlockEvent::Fail {
                                        error: err.clone(),
                                        cancelled: false,
                                        blocked: false,
                                    });
                                    error_msg.set(Some(err));
                                }
                            }
                        }
                    }
                },

                // Mode switch on locked screen (Unlock / Restore)
                if is_locked && (*offer_restore_on_lock.read() || is_restore) {
                    div { class: "auth-mode-switch", role: "tablist", aria_label: "Wallet access",
                        button {
                            r#type: "button",
                            role: "tab",
                            class: "auth-mode-tab",
                            "data-aeon-state": if mode == AuthFormMode::Unlock { "selected" } else { "idle" },
                            onclick: move |_| { crate::sound::click();
                                error_msg.set(None);
                                auth_mode.set(AuthFormMode::Unlock);
                            },
                            "Unlock"
                        }
                        button {
                            r#type: "button",
                            role: "tab",
                            class: "auth-mode-tab",
                            "data-aeon-state": if is_restore { "selected" } else { "idle" },
                            onclick: move |_| { crate::sound::click();
                                error_msg.set(None);
                                auth_mode.set(AuthFormMode::Shares);
                            },
                            "Restore"
                        }
                    }
                }

                // Restore method tabs (`Phrase | Key slices | Emergency key`)
                if is_restore {
                    div { class: "auth-mode-switch", role: "tablist", aria_label: "Restore method",
                        for (m_id, m_label) in AuthFormMode::RESTORE_METHODS {
                            button {
                                key: "{m_label}",
                                r#type: "button",
                                role: "tab",
                                aria_selected: if mode == m_id { "true" } else { "false" },
                                class: "auth-mode-tab",
                                "data-aeon-state": if mode == m_id { "selected" } else { "idle" },
                                onclick: move |_| { crate::sound::click();
                                    error_msg.set(None);
                                    auth_mode.set(m_id);
                                },
                                "{m_label}"
                            }
                        }
                    }
                }

                // Recovery phrase field
                if mode == AuthFormMode::Phrase {
                    field::Root { class: "field",
                        field::Label { r#for: "mnemonic", "Recovery phrase" }
                        textarea {
                            id: "mnemonic",
                            rows: "3",
                            "data-aeon-part": "textarea",
                            placeholder: "12 or 24 words separated by spaces",
                            value: "{mnemonic_input}",
                            oninput: move |e| mnemonic_input.set(e.value()),
                        }
                    }
                }

                // Key slices field
                if mode == AuthFormMode::Shares {
                    field::Root { class: "field",
                        field::Label { "BRC-140 key slices" }
                        textarea {
                            id: "shares",
                            rows: "5",
                            placeholder: "x.y.2.integrity\nx.y.2.integrity",
                            value: "{shares_input}",
                            oninput: move |e| {
                                shares_input.set(e.value());
                                brc140_preview.set(None);
                            },
                        }
                        if let Some((ref ik, ref addr, ref tag, matched)) = *brc140_preview.read() {
                            div { class: "status-banner", "data-tone": "warn", "data-aeon-part": "brc140-identity-confirm",
                                strong { "Confirm recovered wallet identity" }
                                p { class: "field-hint mono", "Identity key: {ik}" }
                                p { class: "field-hint mono", "Address: {addr} · integrity {tag} ({matched} slices matched)" }
                                p { class: "field-hint", "Click Restore again if this matches your wallet." }
                            }
                        }
                        p { class: "field-hint", "data-aeon-part": "shares-count",
                            if shares_found == 0 {
                                "Slices from different sets of one wallet will not combine — add every one you saved."
                            } else if shares_found == 1 {
                                "1 slice found"
                            } else {
                                "{shares_found} slices found"
                            }
                        }
                    }
                }

                // Emergency root key field
                if mode == AuthFormMode::Key {
                    field::Root { class: "field",
                        field::Label { "Emergency root key" }
                        textarea {
                            id: "root-key",
                            rows: "2",
                            placeholder: "64 hex characters",
                            value: "{root_key_input}",
                            oninput: move |e| root_key_input.set(e.value()),
                        }
                    }
                }

                // Restore role radio group (`Replace old device` | `Keep both`)
                if is_restore {
                    div { class: "field", "data-aeon-part": "restore-role",
                        div { class: "auth-mode-switch", role: "radiogroup", aria_label: "Your other device",
                            for (r_id, r_label, _) in RestoreRole::ALL {
                                button {
                                    key: "{r_label}",
                                    r#type: "button",
                                    role: "radio",
                                    aria_checked: if *restore_role.read() == r_id { "true" } else { "false" },
                                    class: "auth-mode-tab",
                                    "data-aeon-state": if *restore_role.read() == r_id { "selected" } else { "idle" },
                                    onclick: move |_| { crate::sound::click(); restore_role.set(r_id) },
                                    "{r_label}"
                                }
                            }
                        }
                        p { class: "field-hint",
                            {
                                let cur = *restore_role.read();
                                RestoreRole::ALL
                                    .iter()
                                    .find(|(id, _, _)| *id == cur)
                                    .map(|(_, _, hint)| *hint)
                                    .unwrap_or("")
                            }
                        }
                    }
                }

                // Password field on Unlock (only when memorable password lock is active)
                if mode == AuthFormMode::Unlock && services.has_memorable_password() {
                    PasswordField {
                        id: "password",
                        label: "HandCash password",
                        placeholder: "Your password",
                        value: password,
                    }
                }

                if let Some(ref err) = *error_msg.read() {
                    p { class: "error auth-error", role: "alert", "{err}" }
                }

                if can_device_unlock && has_mem_pw {
                    button::Root {
                        variant: button::ButtonVariant::Solid,
                        button_type: "button",
                        class: "btn btn-primary auth-submit",
                        "data-aeon-part": "device-unlock-trigger",
                        disabled: submitting,
                        onclick: move |_| {
                            crate::sound::click();
                            error_msg.set(None);
                            if unlock_chart.state() == MachineUnlockState::Failed {
                                unlock_chart.send(UnlockEvent::Retry);
                            }
                            unlock_chart.send(UnlockEvent::Start {
                                factor: UnlockSetupFactor::Approved,
                                progress: password_progress(),
                            });
                            let svc_run = Arc::clone(&svc_dev_btn);
                            let svc_post = Arc::clone(&svc_dev_btn);
                            spawn(async move {
                                let res = tokio::task::spawn_blocking(move || {
                                    let sum = svc_run.unlock_with_device("Unlock HandCash")?;
                                    let snap = svc_run.read_snapshot();
                                    Ok::<(SessionSummary, WalletSnapshot), String>((sum, snap))
                                })
                                .await;
                                match res {
                                    Ok(Ok((sum, snap))) => {
                                        crate::platform::release_unlock_window_dominance();
                                        password.set(String::new());
                                        unlock_chart.send(UnlockEvent::Success);
                                        let sats = snap.balance.displayed_sats;
                                        snapshot.set(snap);
                                        app_machine.send(AppEvent::Unlocked {
                                            profile: session_to_wallet_profile(&sum),
                                            balance_sats: sats,
                                        });
                                        svc_post.spawn_sync_identities_from_peers();
                                        svc_post.spawn_recompose_if_empty(false);
                                        svc_post.spawn_holding_service();
                                    }
                                    Ok(Err(err)) => {
                                        let cancelled = err.to_lowercase().contains("cancel");
                                        unlock_chart.send(UnlockEvent::Fail {
                                            error: err.clone(),
                                            cancelled,
                                            blocked: false,
                                        });
                                        offer_restore_on_lock.set(true);
                                        if !cancelled {
                                            error_msg.set(Some(err));
                                        }
                                    }
                                    Err(e) => {
                                        let err = format!("Device unlock failed: {e}");
                                        unlock_chart.send(UnlockEvent::Fail {
                                            error: err.clone(),
                                            cancelled: false,
                                            blocked: false,
                                        });
                                        error_msg.set(Some(err));
                                    }
                                }
                            });
                        },
                        button::Label { "Unlock with {device_label}" }
                    }
                }

                button::Root {
                    variant: button::ButtonVariant::Solid,
                    button_type: "submit",
                    class: "btn btn-primary auth-submit",
                    "data-aeon-part": "trigger",
                    "data-aeon-state": "{unlock_state_attr}",
                    disabled: submitting,
                    button::Label { "{submit_label}" }
                }

                if !is_locked && mode == AuthFormMode::Create {
                    p { class: "auth-alt",
                        span { class: "auth-alt-sep", "Already have a wallet?" }
                        button {
                            r#type: "button",
                            class: "auth-alt-link",
                            "data-aeon-part": "existing-wallet",
                            onclick: move |_| { crate::sound::click();
                                error_msg.set(None);
                                auth_mode.set(AuthFormMode::Signin);
                            },
                            "Migrate via BRC-100"
                        }
                    }
                }

                if !is_locked && is_restore {
                    p { class: "auth-alt",
                        button {
                            r#type: "button",
                            class: "auth-alt-link",
                            onclick: move |_| { crate::sound::click();
                                error_msg.set(None);
                                auth_mode.set(AuthFormMode::Signin);
                            },
                            "Migrate via BRC-100"
                        }
                        span { class: "auth-alt-sep", "· New here?" }
                        button {
                            r#type: "button",
                            class: "auth-alt-link",
                            onclick: move |_| { crate::sound::click();
                                error_msg.set(None);
                                auth_mode.set(AuthFormMode::Create);
                            },
                            "Create a wallet"
                        }
                    }
                }

                if is_restore {
                    p { class: "auth-lede auth-restore-note",
                        "Next you’ll restore history, then choose how this device unlocks."
                    }
                }
            }
        }
    }
}

/// Standalone `src/components/OnboardEntryPanel.tsx` for direct rendering & DOM parity tests.
#[component]
pub fn OnboardEntryPanel(
    on_sign_in: EventHandler<()>,
    on_create: EventHandler<()>,
    on_migrate: EventHandler<()>,
) -> Element {
    let tagline = AUTH_ENTRY_TAGLINES[0];
    rsx! {
        section {
            class: "auth-screen",
            "data-aeon-scope": "auth",
            "data-aeon-state": "onboard-entry",
            div { class: "auth-entry-brand", "data-aeon-part": "entry-brand",
                BrandLogo { size: 48, show_wordmark: true }
            }
            div { class: "auth-entry-actions", "data-aeon-part": "entry-actions",
                button::Root {
                    variant: button::ButtonVariant::Solid,
                    class: "btn btn-primary auth-entry-primary",
                    "data-aeon-part": "sign-in",
                    onclick: move |_| { crate::sound::click(); on_sign_in.call(()) },
                    button::Label { "Sign in to HandCash Desktop" }
                }
                button::Root {
                    variant: button::ButtonVariant::Ghost,
                    class: "btn btn-ghost auth-entry-secondary",
                    "data-aeon-part": "create",
                    onclick: move |_| { crate::sound::click(); on_create.call(()) },
                    button::Label { "Create new wallet" }
                }
            }
            p { class: "auth-alt",
                button::Root {
                    variant: button::ButtonVariant::Ghost,
                    class: "auth-alt-link",
                    "data-aeon-part": "migrate",
                    onclick: move |_| { crate::sound::click(); on_migrate.call(()) },
                    button::Label { "Migrate from handcash.io" }
                }
            }
            p {
                aria_live: "polite",
                class: "auth-entry-tagline is-in",
                "data-aeon-part": "entry-tagline",
                "{tagline}"
            }
        }
    }
}

/// Standalone `src/components/CreateKeysBackupPanel.tsx`.
#[component]
pub fn CreateKeysBackupPanel(
    mnemonic: String,
    #[props(default)] on_done: Option<EventHandler<()>>,
) -> Element {
    let services = try_use_context::<Arc<AppServices>>();
    let initial_share_set = if let Some(ref svc) = services {
        svc.load_or_issue_brc140_set().ok()
    } else {
        issue_brc140_set_from_mnemonic(&mnemonic).ok()
    };
    let initial_kind = if initial_share_set.is_some() { "split" } else { "phrase" };
    let mut backup_kind = use_signal(move || initial_kind);
    let mut phrase_copied = use_signal(|| false);
    let mut share_set = use_signal(move || initial_share_set);
    let mut split_error = use_signal(|| Option::<String>::None);
    let mut saved_slices = use_signal(BTreeSet::<usize>::new);
    let toast = use_signal(|| Option::<ToastNotice>::None);

    let cur_kind = *backup_kind.read();
    let words: Vec<String> = mnemonic.split_whitespace().map(ToString::to_string).collect();
    let share_set_opt = share_set.read().clone();
    let can_confirm = if cur_kind == "split" {
        share_set_opt
            .as_ref()
            .is_some_and(|set| saved_slices.read().len() >= set.threshold)
    } else {
        *phrase_copied.read()
    };
    let phrase_for_copy = mnemonic.clone();
    let mnemonic_for_split = mnemonic.clone();
    let mnemonic_for_rotate = mnemonic.clone();
    let svc_for_split = services.clone();
    let svc_for_rotate = services.clone();
    let svc_for_confirm = services.clone();
    rsx! {
        div {
            class: "wallet-setup-config keys-backup",
            "data-aeon-scope": "create-keys-backup",
            header { class: "keys-backup-head",
                h2 { "Save recovery backup" }
                div { class: "keys-backup-tabs", role: "tablist", aria_label: "Backup kind",
                    button {
                        r#type: "button",
                        role: "tab",
                        aria_selected: if cur_kind == "split" { "true" } else { "false" },
                        class: if cur_kind == "split" { "btn btn-primary keys-backup-tab" } else { "btn btn-ghost keys-backup-tab" },
                        onclick: move |_| { crate::sound::click();
                            split_error.set(None);
                            if share_set.read().is_none() {
                                let res = if let Some(ref svc) = svc_for_split {
                                    svc.load_or_issue_brc140_set()
                                } else {
                                    issue_brc140_set_from_mnemonic(&mnemonic_for_split)
                                };
                                match res {
                                    Ok(set) => {
                                        saved_slices.set(BTreeSet::new());
                                        share_set.set(Some(set));
                                    }
                                    Err(err) => split_error.set(Some(err)),
                                }
                            }
                            backup_kind.set("split");
                        },
                        "Key slices (Recommended)"
                    }
                    button {
                        r#type: "button",
                        role: "tab",
                        aria_selected: if cur_kind == "phrase" { "true" } else { "false" },
                        class: if cur_kind == "phrase" { "btn btn-primary keys-backup-tab" } else { "btn btn-ghost keys-backup-tab" },
                        onclick: move |_| { crate::sound::click();
                            split_error.set(None);
                            backup_kind.set("phrase");
                        },
                        "24-word phrase"
                    }
                }
            }
            div { class: "keys-backup-body", "data-aeon-scroll": "hover",
                if cur_kind == "phrase" {
                    div { class: "split-backup-shares",
                        ol { class: "recovery-phrase-grid", "data-words": "{words.len()}",
                            for (i, word) in words.iter().enumerate() {
                                li { key: "{i}-{word}",
                                    span { class: "recovery-phrase-index", "{i + 1}" }
                                    span { class: "recovery-phrase-word", "{word}" }
                                }
                            }
                        }
                    }
                } else if let Some(set) = share_set_opt {
                    div { class: "split-backup-shares",
                        KeySliceList {
                            set,
                            saved_indices: saved_slices,
                            toast,
                            on_rotate: move |_| {
                                let res = if let Some(ref svc) = svc_for_rotate {
                                    svc.rotate_brc140_set()
                                } else {
                                    issue_brc140_set_from_mnemonic(&mnemonic_for_rotate)
                                };
                                match res {
                                    Ok(next_set) => {
                                        saved_slices.set(BTreeSet::new());
                                        share_set.set(Some(next_set));
                                        split_error.set(None);
                                    }
                                    Err(err) => split_error.set(Some(err)),
                                }
                            },
                        }
                    }
                } else if let Some(ref err) = *split_error.read() {
                    p { class: "error", role: "alert", "{err}" }
                }
            }
            footer { class: "keys-backup-foot",
                if cur_kind == "phrase" {
                    button::Root {
                        variant: button::ButtonVariant::Ghost,
                        class: "btn btn-ghost",
                        onclick: move |_| { crate::sound::click();
                            let _ = crate::state::copy_secret_to_clipboard(&phrase_for_copy);
                            phrase_copied.set(true);
                        },
                        button::Label { "Copy phrase" }
                    }
                }
                button::Root {
                    variant: button::ButtonVariant::Solid,
                    class: "btn btn-primary",
                    disabled: !can_confirm,
                    onclick: move |_| { crate::sound::click();
                        if let Some(ref svc) = svc_for_confirm {
                            let _ = svc.mark_keys_backup_confirmed(cur_kind);
                        }
                        if let Some(cb) = on_done {
                            cb.call(());
                        }
                    },
                    button::Label { "I’ve saved it — continue" }
                }
                button::Root {
                    variant: button::ButtonVariant::Ghost,
                    class: "btn btn-ghost",
                    "data-aeon-part": "backup-later",
                    onclick: move |_| { crate::sound::click();
                        if let Some(cb) = on_done {
                            cb.call(());
                        }
                    },
                    button::Label { "I’ll do this later" }
                }
            }
        }
    }
}

/// Standalone `src/components/OnboardAcceptPanel.tsx`.
#[component]
pub fn OnboardAcceptPanel(
    #[props(default)] initial_choice: Option<AcceptedCoins>,
    #[props(default)] bsv_ready: bool,
    #[props(default)] on_done: Option<EventHandler<AcceptedCoins>>,
) -> Element {
    let mut choice_sig = use_signal(move || initial_choice.unwrap_or(AcceptedCoins::Bitcoin));
    let choice = *choice_sig.read();
    rsx! {
        div {
            class: "wallet-setup-config",
            "data-aeon-scope": "onboard-accept",
            "data-aeon-state": choice.as_str(),
            h2 { "What do you want to accept?" }
            p { class: "auth-lede",
                "Just Bitcoin SV is the default. You can change this later in Settings."
            }
            div {
                class: "wallet-setup-options onboard-accept-options",
                role: "radiogroup",
                aria_label: "Accept",
                for opt in AcceptedCoins::CHOICES {
                    {
                        let active = choice == opt;
                        let cls = if active {
                            "wallet-setup-option onboard-accept-option is-selected"
                        } else {
                            "wallet-setup-option onboard-accept-option"
                        };
                        let coins: &[&str] = match opt {
                            AcceptedCoins::Bitcoin => &["bsv"],
                            AcceptedCoins::All => ACCEPT_ALL_COINS,
                        };
                        rsx! {
                            label { key: "{opt.as_str()}", class: "{cls}",
                                input {
                                    r#type: "radio",
                                    name: "onboard-accept",
                                    value: opt.as_str(),
                                    checked: active,
                                    onchange: move |_| choice_sig.set(opt),
                                }
                                span { class: "onboard-accept-icons", aria_hidden: "true",
                                    for coin in coins.iter().copied() {
                                        span {
                                            key: "{coin}",
                                            class: "onboard-accept-icon",
                                            "data-coin": "{coin}",
                                            if coin == "bsv" {
                                                crate::ui::primitives::DeferredImage {
                                                    src: Some(crate::icons::bsv_logo_png_data_uri().to_string()),
                                                    alt: String::new(),
                                                    ready: bsv_ready,
                                                }
                                            } else {
                                                TickerCoinMark { coin, size: 28 }
                                            }
                                        }
                                    }
                                }
                                span { class: "wallet-setup-option-body",
                                    strong { "{opt.title()}" }
                                    span { "{opt.description()}" }
                                }
                            }
                        }
                    }
                }
            }
            div {
                class: "auth-actions",
                "data-aeon-part": "onboard-accept-actions",
                button::Root {
                    variant: button::ButtonVariant::Solid,
                    class: "btn btn-primary auth-submit",
                    onclick: move |_| { crate::sound::click();
                        if let Some(cb) = on_done {
                            cb.call(*choice_sig.read());
                        }
                    },
                    button::Label { "Continue" }
                }
            }
        }
    }
}

/// Standalone `src/components/OnboardFiatPanel.tsx`.
#[component]
pub fn OnboardFiatPanel(
    #[props(default = FiatCode::Usd)] initial_fiat: FiatCode,
    #[props(default)] on_done: Option<EventHandler<FiatCode>>,
) -> Element {
    let mut fiat_sig = use_signal(move || initial_fiat);
    let current_fiat = *fiat_sig.read();
    rsx! {
        div {
            class: "wallet-setup-config",
            "data-aeon-scope": "onboard-fiat",
            "data-aeon-state": current_fiat.as_str(),
            h2 { "Show balances in" }
            p { class: "auth-lede",
                "Government currency for totals on the home screen. You can change this anytime from Activity."
            }
            div {
                class: "onboard-fiat-options",
                role: "listbox",
                aria_label: "Government currency",
                "data-aeon-part": "fiat",
                for code in FiatCode::ALL {
                    {
                        let selected = code == current_fiat;
                        rsx! {
                            button {
                                key: "{code.as_str()}",
                                r#type: "button",
                                role: "option",
                                class: "onboard-fiat-option",
                                aria_selected: if selected { "true" } else { "false" },
                                aria_label: "{code.iso()} — {code.name()}",
                                "data-aeon-state": if selected { "selected" } else { "idle" },
                                onclick: move |_| { crate::sound::click(); fiat_sig.set(code) },
                                span { class: "onboard-fiat-flag", aria_hidden: "true",
                                    crate::icons::FiatFlagIcon { code, size: 22 }
                                }
                                span { class: "onboard-fiat-iso", "{code.iso()}" }
                            }
                        }
                    }
                }
            }
            div {
                class: "auth-actions",
                "data-aeon-part": "onboard-fiat-actions",
                button::Root {
                    variant: button::ButtonVariant::Solid,
                    class: "btn btn-primary auth-submit",
                    onclick: move |_| { crate::sound::click();
                        if let Some(cb) = on_done {
                            cb.call(*fiat_sig.read());
                        }
                    },
                    button::Label { "Continue" }
                }
            }
        }
    }
}

/// Standalone `src/components/OnboardProtectPanel.tsx`.
#[component]
pub fn OnboardProtectPanel(
    #[props(default = true)] none_allowed: bool,
    #[props(default = "none".to_string())] default_mode: String,
    #[props(default)] on_done: Option<EventHandler<String>>,
) -> Element {
    let mut mode_sig = use_signal(move || default_mode);
    let cur_mode = mode_sig.read().clone();
    let options: [(&str, &str, &str, bool); 4] = [
        ("none", "None", "Open this wallet on this computer without a prompt.", false),
        ("password", "Password", "Unlock with a HandCash password you choose.", false),
        ("device", "Touch ID", "Unlock with this device’s fingerprint or lock screen.", true),
        ("both", "Password + Touch ID", "Either your password or this device can unlock.", true),
    ];
    rsx! {
        div {
            class: "wallet-setup-config",
            "data-aeon-scope": "onboard-protect",
            h2 { "Protect this device" }
            p { class: "auth-lede",
                "Choose how HandCash unlocks on this computer. You can change this later in Settings."
            }
            div {
                class: "wallet-setup-options",
                role: "radiogroup",
                aria_label: "Device lock",
                for (id, title, desc, needs_device) in options {
                    {
                        let no_keystore = id == "none" && !none_allowed;
                        let disabled = needs_device || no_keystore;
                        let active = cur_mode == id;
                        let cls = match (active, disabled) {
                            (true, true) => "wallet-setup-option is-selected is-disabled",
                            (true, false) => "wallet-setup-option is-selected",
                            (false, true) => "wallet-setup-option is-disabled",
                            (false, false) => "wallet-setup-option",
                        };
                        let sub = if no_keystore {
                            NO_KEYSTORE_TEXT
                        } else if disabled {
                            "Touch ID is not available on this device"
                        } else {
                            desc
                        };
                        let id_owned = id.to_string();
                        rsx! {
                            label { key: "{id}", class: "{cls}",
                                input {
                                    r#type: "radio",
                                    name: "onboard-lock",
                                    value: "{id}",
                                    checked: active,
                                    disabled: disabled,
                                    onchange: move |_| {
                                        if !disabled {
                                            mode_sig.set(id_owned.clone());
                                        }
                                    },
                                }
                                span { class: "wallet-setup-option-body",
                                    strong { "{title}" }
                                    span { "{sub}" }
                                }
                            }
                        }
                    }
                }
            }
            div {
                class: "auth-actions",
                "data-aeon-part": "onboard-protect-actions",
                "data-aeon-state": "idle",
                button::Root {
                    variant: button::ButtonVariant::Solid,
                    class: "btn btn-primary auth-submit",
                    onclick: move |_| { crate::sound::click();
                        if let Some(cb) = on_done {
                            cb.call(mode_sig.read().clone());
                        }
                    },
                    button::Label { "Continue" }
                }
            }
        }
    }
}

/// 1:1 port of `src/components/DeviceSignInPanel.tsx`.
///
/// Legacy app sign-in (scan-to-login / email code) is retired. Existing
/// HandCash wallets migrate via the BRC-100 secure migration flow from
/// HandCash on the web or another HandCash app, or restore via recovery
/// phrase, key shares, or root key.
#[component]
fn DeviceSignInPanel(
    on_start_migration: EventHandler<()>,
    on_other_ways: EventHandler<()>,
    on_recovery: EventHandler<()>,
    on_cancel: EventHandler<()>,
) -> Element {
    rsx! {
        div {
            class: "auth-copy device-signin",
            "data-aeon-scope": "device-signin",
            "data-aeon-state": "migration",
            h1 { class: "auth-title", "Sign in to HandCash Desktop" }
            p { class: "auth-lede",
                "Sign in to an existing HandCash Desktop wallet with your key slices or recovery phrase, or start a BRC-100 migration from an old handcash.io account."
            }
            div { class: "actions", "data-aeon-part": "migration-actions",
                button::Root {
                    variant: button::ButtonVariant::Solid,
                    class: "btn btn-primary",
                    onclick: move |_| { crate::sound::click(); on_start_migration.call(()) },
                    button::Label { "Start BRC-100 migration" }
                }
                button::Root {
                    variant: button::ButtonVariant::Ghost,
                    class: "btn btn-ghost",
                    onclick: move |_| { crate::sound::click(); on_recovery.call(()) },
                    button::Label { "Use recovery phrase" }
                }
            }
            div { class: "actions", "data-aeon-part": "exits",
                button::Root {
                    variant: button::ButtonVariant::Ghost,
                    class: "btn btn-ghost",
                    onclick: move |_| { crate::sound::click(); on_cancel.call(()) },
                    button::Label { "Back" }
                }
                button::Root {
                    variant: button::ButtonVariant::Ghost,
                    class: "btn btn-ghost",
                    onclick: move |_| { crate::sound::click(); on_other_ways.call(()) },
                    button::Label { "Other restore methods" }
                }
            }
        }
    }
}

/// 1:1 port of `src/components/PasswordField.tsx`.
#[component]
pub fn PasswordField(
    id: String,
    label: String,
    placeholder: String,
    mut value: Signal<String>,
) -> Element {
    let mut visible = use_signal(|| false);
    let is_vis = *visible.read();

    rsx! {
        field::Root { class: "field",
            field::Label { "{label}" }
            div { class: "password-field",
                input {
                    id: "{id}",
                    r#type: if is_vis { "text" } else { "password" },
                    placeholder: "{placeholder}",
                    value: "{value}",
                    oninput: move |e| value.set(e.value()),
                }
                button {
                    r#type: "button",
                    class: "password-field-toggle",
                    aria_label: if is_vis { "Hide password" } else { "Show password" },
                    onclick: move |_| { crate::sound::click(); visible.set(!is_vis) },
                    if is_vis {
                        EyeOffIcon { size: 18 }
                    } else {
                        EyeIcon { size: 18 }
                    }
                }
            }
        }
    }
}

/// 1:1 port of `src/components/KeySliceList.tsx`.
#[component]
pub fn KeySliceList(
    set: Brc140IssuedSet,
    mut saved_indices: Signal<BTreeSet<usize>>,
    mut toast: Signal<Option<ToastNotice>>,
    on_rotate: EventHandler<MouseEvent>,
) -> Element {
    let mut open_idx = use_signal(|| Some(0usize));
    let saved_set = saved_indices.read().clone();
    let saved_count = saved_set.len();
    let threshold = set.threshold;
    let total = set.shares.len();
    let complete = saved_count >= threshold;
    let pct = ((saved_count.min(threshold) * 100) / threshold.max(1)).min(100);
    let issued_label = slice_set_label(set.issued_at);

    rsx! {
        div {
            class: "key-slice-list",
            "data-aeon-scope": "key-slice-list",
            "data-aeon-state": if complete { "complete" } else { "pending" },

            div { class: "key-slice-progress-block", "data-aeon-part": "progress",
                div { class: "key-slice-progress-meta",
                    span { class: "key-slice-progress-label",
                        if complete {
                            "Ready — {saved_count} of {total} slices confirmed saved"
                        } else {
                            "{saved_count} of {threshold} required slices confirmed saved"
                        }
                    }
                    span { class: "key-slice-progress-count mono", "{saved_count}/{threshold}" }
                }
                div {
                    class: "key-slice-progress",
                    role: "progressbar",
                    aria_valuenow: "{saved_count.min(threshold)}",
                    aria_valuemin: "0",
                    aria_valuemax: "{threshold}",
                    div { class: "key-slice-progress-track",
                        div {
                            class: "key-slice-progress-range",
                            style: "width: {pct}%;",
                        }
                    }
                }
                p { class: "settings-row-desc",
                    "{issued_label} · Integrity "
                    span { class: "mono", "{set.integrity}" }
                    " · any {threshold} of {total} from this set restore the wallet"
                }
            }

            div { class: "key-slice-accordion",
                for (index, share) in set.shares.iter().enumerate() {
                    {
                        let saved = saved_set.contains(&index);
                        let is_open = *open_idx.read() == Some(index);
                        let destination = BRC140_DESTINATION_HINTS
                            .get(index)
                            .copied()
                            .unwrap_or("Separate account or device");
                        let share_copy = share.clone();
                        let share_save = share.clone();
                        let integrity_save = set.integrity.clone();
                        let issued_save = issued_label.clone();
                        rsx! {
                            div {
                                key: "{share}",
                                class: "key-slice-item",
                                "data-aeon-state": if saved { "saved" } else { "pending" },
                                button {
                                    r#type: "button",
                                    class: "key-slice-trigger",
                                    aria_expanded: is_open,
                                    onclick: move |_| { crate::sound::click();
                                        let cur = *open_idx.read();
                                        open_idx.set(if cur == Some(index) { None } else { Some(index) });
                                    },
                                    list_row::Root { class: "key-slice-row",
                                        list_row::Leading { class: "key-slice-leading", "{index + 1}" }
                                        span { class: "key-slice-row-text",
                                            list_row::Label { class: "key-slice-label", "Slice {index + 1}" }
                                            list_row::Description { class: "key-slice-desc", "{destination}" }
                                        }
                                        list_row::Trailing { class: "key-slice-trailing",
                                            span {
                                                class: "key-slice-status",
                                                "data-aeon-state": if saved { "saved" } else { "pending" },
                                                if saved { "Confirmed" } else { "Open" }
                                            }
                                            ExpandMoreIcon { size: 16 }
                                        }
                                    }
                                }
                                if is_open {
                                    div { class: "key-slice-body",
                                        code { class: "mono split-backup-share", "{share}" }
                                        div { class: "actions split-backup-item-actions",
                                            button::Root {
                                                variant: button::ButtonVariant::Solid,
                                                class: "btn btn-primary",
                                                onclick: move |_| { crate::sound::click();
                                                    match crate::state::copy_secret_to_clipboard(&share_copy) {
                                                        Ok(()) => {
                                                            toast.set(Some(ToastNotice {
                                                                title: "Slice copied".into(),
                                                                body: Some(format!("{destination} — clipboard auto-clears in 60s.")),
                                                                tone: "success",
                                                            }));
                                                        }
                                                        Err(e) => {
                                                            toast.set(Some(ToastNotice {
                                                                title: "Copy failed".into(),
                                                                body: Some(e),
                                                                tone: "error",
                                                            }));
                                                        }
                                                    }
                                                },
                                                button::Label { "Copy slice" }
                                            }
                                            button::Root {
                                                variant: button::ButtonVariant::Ghost,
                                                class: "btn btn-ghost",
                                                onclick: move |_| { crate::sound::click();
                                                    let fname = share_download_filename(index, total, &integrity_save);
                                                    let content = format!(
                                                        "# {destination}\n# integrity {integrity_save}\n# {issued_save}\n{share_save}\n"
                                                    );
                                                    spawn(async move {
                                                        if let Some(path) = crate::platform::save_file_async(
                                                            &fname,
                                                            None,
                                                            &[],
                                                        )
                                                        .await
                                                        {
                                                            if std::fs::write(&path, content).is_ok() {
                                                                let mut next = saved_indices.read().clone();
                                                                next.insert(index);
                                                                saved_indices.set(next);
                                                                toast.set(Some(ToastNotice {
                                                                    title: format!("Slice {} saved", index + 1),
                                                                    body: Some(path.display().to_string()),
                                                                    tone: "success",
                                                                }));
                                                            }
                                                        }
                                                    });
                                                },
                                                button::Label { "Save file" }
                                            }
                                        }
                                        div { class: "actions split-backup-item-actions",
                                            button::Root {
                                                variant: button::ButtonVariant::Ghost,
                                                class: if saved { "btn btn-ghost" } else { "btn btn-primary" },
                                                disabled: saved,
                                                onclick: move |_| { crate::sound::click();
                                                    let mut next = saved_indices.read().clone();
                                                    next.insert(index);
                                                    saved_indices.set(next);
                                                    toast.set(Some(ToastNotice {
                                                        title: format!("Slice {} confirmed", index + 1),
                                                        body: Some("Keep it separate from your other slice.".into()),
                                                        tone: "success",
                                                    }));
                                                },
                                                button::Label {
                                                    if saved { "Saved — confirmed" } else { "I saved this slice" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            div { class: "actions",
                button::Root {
                    variant: button::ButtonVariant::Ghost,
                    class: "btn btn-ghost",
                    title: "Replace this set. Slices from the old set will not combine with the new ones.",
                    onclick: move |evt| { crate::sound::click(); on_rotate.call(evt) },
                    button::Label { "Replace slice set" }
                }
            }
        }
    }
}
