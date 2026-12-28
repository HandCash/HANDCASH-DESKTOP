// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pure `aeon-native` (`AeonTree`) projection of HandCash Auth & Onboarding screens:
//! Entry, BRC-100 Migration, QR Sign-in, Create, Save Recovery Backup (24-word Phrase + BRC-140 Key Slices),
//! 5 Services Configured, Backup Options (HandCash recommended), What to Accept, Fiat Currency,
//! Protect This Device, Restore (Phrase / Shares / Key + Restore Role), History Recovery (6-stage chart),
//! and Unlock (password, device progress, holding-blocked, unlock/restore fallback).

use crate::machines::{
    AuthFormMode, FiatCode, OnboardBackupMode, OnboardFlowContext, OnboardFlowState,
    OnboardProtectMode, OnboardStep, RestoreRole, DEFAULT_ONBOARD_SERVICES,
};
use crate::native_ui::bootstrap::project_brand_header;
use crate::native_ui::{ActionRegistry, InputField, TreeAction};
use crate::scan_login::{
    format_comparison_code, render_qr_aeon_image_attr, ScanLoginEndReason, ScanLoginPhase,
};
use crate::state::{AcceptedCoins, SessionSummary};
use aeon_native::{ImageAttr, NodeId, TreeBuilder};
use aeon_primitives::{Snapshot, Statechart};
use handcash_machines::history_recovery::{
    history_restore_progress, history_restore_stage_face, HistoryRecoveryContext,
    HistoryRecoveryMachine, HistoryRecoveryState, HistoryRestoreStageFace, HISTORY_RESTORE_STAGES,
};
use handcash_machines::unlock::{UnlockContext, UnlockFailReason, UnlockState};
use handcash_primitives::brc140::{
    extract_brc140_shares, Brc140IssuedSet, BRC140_MAX_RECOVERY_SHARES,
};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeysBackupKind {
    #[default]
    Split,
    Phrase,
}

#[derive(Clone)]
pub struct AuthFormState {
    pub mode: AuthFormMode,
    pub handle: String,
    pub password: String,
    pub mnemonic: String,
    pub error: Option<String>,
    /// Toolbox has funds/data without a vault: creation is blocked, restore only.
    pub recovery_only: bool,
    /// After an unlock error or mismatch, expose Unlock | Restore tabs on the lock screen.
    pub offer_restore_on_lock: bool,
    /// An external BRC-100 app requested access while locked.
    pub unlock_nudge: bool,
    /// User entered Create via "Recover an old HandCash wallet" / BRC-100 migration.
    pub migration_armed: bool,
    /// Restore disposition (`Replace old device` vs `Keep both`).
    pub restore_role: RestoreRole,
    /// BRC-140 shares identity confirmation preview `(identity_key, address, integrity, matched_count)`.
    pub brc140_preview: Option<(String, String, String, usize)>,
    /// Post-create / post-restore vault awaiting onboarding completion.
    pub pending_summary: Option<SessionSummary>,
    /// Generated wrap password sealing the vault until `OnboardStep::Protect` finalizes lock mode.
    pub pending_wrap_password: String,
    /// Newly generated 24-word recovery phrase awaiting backup step (`HC-S45-05`).
    pub pending_backup_phrase: Option<String>,
    pub pending_backup_copied: bool,
    pub backup_kind: KeysBackupKind,
    pub brc140_set: Option<Brc140IssuedSet>,
    pub saved_slices: BTreeSet<usize>,
    pub expanded_slice: Option<usize>,
    /// Backup options choice (`HandCash` recommended by default vs `LocalOnly`).
    pub backup_option: OnboardBackupMode,
    /// Accepted coins choice (`Just Bitcoin SV` default vs `All supported coins`).
    pub accept_coins: AcceptedCoins,
    /// Selected display fiat currency on onboarding.
    pub fiat_code: FiatCode,
    /// Device protection mode on `OnboardStep::Protect`.
    pub protect_mode: OnboardProtectMode,
    pub protect_none_allowed: bool,
    pub protect_device_available: bool,
    pub protect_device_label: String,
    pub protect_busy: bool,
    pub protect_password: String,
    pub protect_confirm: String,
    /// Device biometric unlock availability on the lock screen.
    pub unlock_device_available: bool,
    pub unlock_device_label: String,
    pub unlock_has_password: bool,
    /// One-time password for legacy encrypted BRC-39 cloud backup during `OnboardStep::History`.
    pub history_legacy_password: String,
}

impl std::fmt::Debug for AuthFormState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthFormState")
            .field("mode", &self.mode)
            .field("handle", &self.handle)
            .field("password", &"[REDACTED]")
            .field("mnemonic", &"[REDACTED]")
            .field("error", &self.error)
            .field("recovery_only", &self.recovery_only)
            .field("offer_restore_on_lock", &self.offer_restore_on_lock)
            .field("unlock_nudge", &self.unlock_nudge)
            .field("migration_armed", &self.migration_armed)
            .field("restore_role", &self.restore_role)
            .field("pending_summary", &self.pending_summary)
            .field("pending_backup_phrase", &self.pending_backup_phrase.as_ref().map(|_| "[REDACTED]"))
            .field("pending_backup_copied", &self.pending_backup_copied)
            .field("backup_kind", &self.backup_kind)
            .field("backup_option", &self.backup_option)
            .field("accept_coins", &self.accept_coins)
            .field("fiat_code", &self.fiat_code)
            .field("protect_mode", &self.protect_mode)
            .finish()
    }
}

impl Default for AuthFormState {
    fn default() -> Self {
        Self {
            mode: AuthFormMode::Entry,
            handle: String::new(),
            password: String::new(),
            mnemonic: String::new(),
            error: None,
            recovery_only: false,
            offer_restore_on_lock: false,
            unlock_nudge: false,
            migration_armed: false,
            restore_role: RestoreRole::Replace,
            brc140_preview: None,
            pending_summary: None,
            pending_wrap_password: String::new(),
            pending_backup_phrase: None,
            pending_backup_copied: false,
            backup_kind: KeysBackupKind::Split,
            brc140_set: None,
            saved_slices: BTreeSet::new(),
            expanded_slice: Some(0),
            backup_option: OnboardBackupMode::HandCash,
            accept_coins: AcceptedCoins::Bitcoin,
            fiat_code: FiatCode::Usd,
            protect_mode: OnboardProtectMode::None,
            protect_none_allowed: true,
            protect_device_available: false,
            protect_device_label: "Device unlock".to_string(),
            protect_busy: false,
            protect_password: String::new(),
            protect_confirm: String::new(),
            unlock_device_available: false,
            unlock_device_label: "Device unlock".to_string(),
            unlock_has_password: true,
            history_legacy_password: String::new(),
        }
    }
}

impl AuthFormState {
    pub fn new(has_vault: bool) -> Self {
        Self {
            mode: if has_vault {
                AuthFormMode::Unlock
            } else {
                AuthFormMode::Entry
            },
            ..Default::default()
        }
    }

    pub fn can_confirm_keys_backup(&self) -> bool {
        match self.backup_kind {
            KeysBackupKind::Phrase => self.pending_backup_copied,
            KeysBackupKind::Split => {
                let threshold = self.brc140_set.as_ref().map(|s| s.threshold).unwrap_or(2);
                self.saved_slices.len() >= threshold
            }
        }
    }
}

const NO_KEYSTORE_COPY: &str = "Needs a system keyring on this computer, or anyone who can read its files could open this wallet.";
const AUTH_ENTRY_TAGLINE: &str = "Exchange directly with peers.";

/// Native Vello payment-mesh + emerald ambient glow backdrop for Auth & Bootstrap screens.
///
/// `aeon-native`'s CSS parser accepts one `radial-gradient(...)` per element, so the three
/// ambient glows are stacked as individual absolute layers behind an inline SVG payment mesh
/// (lines, nodes, and glowing pulse dots) sized for portrait mobile or landscape desktop.
pub(crate) fn project_auth_backdrop(b: &mut TreeBuilder<'_>, auth_shell: NodeId, dark_mode: bool) {
    let (vw, vh, node_count, max_dist) = if cfg!(any(target_os = "android", target_os = "ios")) {
        (420.0_f32, 840.0_f32, 28usize, 132.0_f32)
    } else {
        (1200.0_f32, 800.0_f32, 34usize, 185.0_f32)
    };

    let mut rng: u64 = 0x5A17_C0DE_9E37_79B9;
    let mut next_f32 = || -> f32 {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        ((rng >> 40) as f32) / ((1u32 << 24) as f32)
    };
    let mut nodes: Vec<(f32, f32, f32)> = Vec::with_capacity(node_count);
    for _ in 0..node_count {
        let x = next_f32() * vw;
        let y = next_f32() * vh;
        let r = next_f32() * 1.4 + 1.1;
        nodes.push((x, y, r));
    }
    let mut edges: Vec<(f32, f32, f32, f32, f32)> = Vec::with_capacity(96);
    let mut pulses: Vec<(f32, f32)> = Vec::with_capacity(8);
    let max_d2 = max_dist * max_dist;
    let edge_alpha_mul = if dark_mode { 0.28_f32 } else { 0.22_f32 };
    for i in 0..nodes.len() {
        let (ax, ay, _) = nodes[i];
        for j in (i + 1)..nodes.len() {
            let (bx, by, _) = nodes[j];
            let dx = ax - bx;
            let dy = ay - by;
            let d2 = dx * dx + dy * dy;
            if d2 < max_d2 {
                let alpha = (1.0 - d2.sqrt() / max_dist) * edge_alpha_mul;
                if alpha > 0.025 {
                    edges.push((ax, ay, bx, by, alpha));
                    if pulses.len() < 7 && (i + j) % 7 == 0 {
                        let t = 0.28 + ((i * 13 + j * 7) % 5) as f32 * 0.12;
                        pulses.push((ax + (bx - ax) * t, ay + (by - ay) * t));
                    }
                }
            }
        }
    }

    let (edge_color, node_color, pulse_core) = if dark_mode {
        ("rgb(100,255,160)", "rgb(100,255,160)", "rgba(255,255,255,0.92)")
    } else {
        ("rgb(16,120,70)", "rgb(56,203,123)", "rgba(10,18,14,0.85)")
    };

    b.div(auth_shell)
        .class("auth-shell-mesh")
        .attr("aria-hidden", "true")
        .attr("data-aeon-part", "backdrop")
        .inline_style("position:absolute;inset:0;pointer-events:none;z-index:0;overflow:hidden;")
        .children(|b, mesh| {
            // Single radial-gradient per layer so aeon-native parses and paints every glow.
            b.div(mesh)
                .attr("aria-hidden", "true")
                .inline_style("position:absolute;inset:0;pointer-events:none;background:radial-gradient(at 18% 22%, rgba(56,251,148,0.20) 0%, rgba(56,251,148,0.05) 42%, transparent 72%);");
            b.div(mesh)
                .attr("aria-hidden", "true")
                .inline_style("position:absolute;inset:0;pointer-events:none;background:radial-gradient(at 84% 78%, rgba(56,251,148,0.16) 0%, rgba(16,185,129,0.04) 44%, transparent 72%);");
            b.div(mesh)
                .attr("aria-hidden", "true")
                .inline_style("position:absolute;inset:0;pointer-events:none;background:radial-gradient(at 52% 48%, rgba(56,251,148,0.07) 0%, transparent 66%);");
            b.svg(mesh)
                .class("auth-mesh-canvas")
                .attr("aria-hidden", "true")
                .attr("data-aeon-part", "mesh")
                .attr("viewBox", format!("0 0 {vw:.0} {vh:.0}"))
                .attr("fill", "none")
                .inline_style("position:absolute;inset:0;width:100%;height:100%;pointer-events:none;")
                .children(|b, svg| {
                    b.el(svg, "g")
                        .attr("stroke", edge_color)
                        .attr("stroke-width", "1")
                        .children(|b, g| {
                            for (x1, y1, x2, y2, alpha) in &edges {
                                b.el(g, "line")
                                    .attr("x1", format!("{x1:.1}"))
                                    .attr("y1", format!("{y1:.1}"))
                                    .attr("x2", format!("{x2:.1}"))
                                    .attr("y2", format!("{y2:.1}"))
                                    .attr("stroke-opacity", format!("{alpha:.3}"));
                            }
                        });
                    b.el(svg, "g").children(|b, g| {
                        for (px, py) in &pulses {
                            b.el(g, "circle")
                                .attr("cx", format!("{px:.1}"))
                                .attr("cy", format!("{py:.1}"))
                                .attr("r", "13")
                                .attr("fill", node_color)
                                .attr("fill-opacity", "0.18");
                            b.el(g, "circle")
                                .attr("cx", format!("{px:.1}"))
                                .attr("cy", format!("{py:.1}"))
                                .attr("r", "6")
                                .attr("fill", node_color)
                                .attr("fill-opacity", "0.48");
                            b.el(g, "circle")
                                .attr("cx", format!("{px:.1}"))
                                .attr("cy", format!("{py:.1}"))
                                .attr("r", "2.5")
                                .attr("fill", pulse_core);
                        }
                    });
                    b.el(svg, "g")
                        .attr("fill", node_color)
                        .attr("fill-opacity", "0.46")
                        .children(|b, g| {
                            for (nx, ny, nr) in &nodes {
                                b.el(g, "circle")
                                    .attr("cx", format!("{nx:.1}"))
                                    .attr("cy", format!("{ny:.1}"))
                                    .attr("r", format!("{nr:.2}"));
                            }
                        });
                });
        });
    b.div(auth_shell)
        .class("auth-shell-scrim")
        .attr("aria-hidden", "true")
        .attr("data-aeon-part", "scrim")
        .inline_style("position:absolute;inset:0;pointer-events:none;z-index:1;background:radial-gradient(at 50% 45%, rgba(8,12,10,0.18) 0%, rgba(8,12,10,0.52) 100%);");
}

pub fn project_auth(
    builder: &mut TreeBuilder<'_>,
    shell_parent: NodeId,
    form: &AuthFormState,
    has_vault: bool,
    scan_phase: &ScanLoginPhase,
    unlock_snap: &Snapshot<UnlockState, UnlockContext>,
    onboard_snap: &Snapshot<OnboardFlowState, OnboardFlowContext>,
    history_snap: &Snapshot<HistoryRecoveryState, HistoryRecoveryContext>,
    logo: Option<ImageAttr>,
    actions: &mut ActionRegistry,
) {
    let active_step = match onboard_snap.value {
        OnboardFlowState::Step(step) => Some(step),
        _ if form.pending_backup_phrase.is_some() => Some(OnboardStep::KeysBackup),
        _ => None,
    };

    let holding_blocked = unlock_snap.value == UnlockState::Failed
        && unlock_snap.context.reason == Some(UnlockFailReason::HoldingBlocked);

    let state_attr = if let Some(step) = active_step {
        step.as_attr()
    } else {
        match form.mode {
            AuthFormMode::Entry => if form.recovery_only { "recovery-only" } else { "entry" },
            AuthFormMode::Migration => "migration",
            AuthFormMode::Signin => scan_phase.state_attr(),
            AuthFormMode::Unlock => match unlock_snap.value {
                UnlockState::AwaitingDevice => "awaitingDevice",
                UnlockState::Opening => "opening",
                UnlockState::Failed if holding_blocked => "holding-blocked",
                _ => "unlock",
            },
            AuthFormMode::Create => "create",
            AuthFormMode::Phrase | AuthFormMode::Shares | AuthFormMode::Key => "restore",
        }
    };

    builder
        .div(shell_parent)
        .class("app-shell")
        .attr("data-app-state", "auth")
        .children(|b, app_shell| {
            b.main(app_shell).class("stage stage-auth").children(|b, stage| {
                b.div(stage)
                    .class("auth-shell")
                    .scope("auth-shell")
                    .state(state_attr)
                    .children(|b, auth_shell| {
                        // Payment-mesh backdrop & scrim matching `ui/auth.rs` / `AuthMeshBackground.tsx`
                        project_auth_backdrop(b, auth_shell, true);
                        b.div(auth_shell)
                            .class("auth-shell-content")
                            .inline_style("position:relative;z-index:2;display:flex;flex-direction:column;gap:14px;width:384px;max-width:100%;min-width:0;box-sizing:border-box;")
                            .children(|b, content| {
                                project_brand_header(b, content, logo);
                                if let Some(ref err) = form.error {
                                    b.div(content)
                                        .class("auth-error")
                                        .role("alert")
                                        .text(err.clone());
                                }

                                if let Some(step) = active_step {
                                    match step {
                                        OnboardStep::KeysBackup => project_keys_backup(b, content, form, actions),
                                        OnboardStep::Services => project_services_step(b, content, actions),
                                        OnboardStep::BackupOptions => project_backup_options(b, content, form, actions),
                                        OnboardStep::Accept => project_accept_step(b, content, form, actions),
                                        OnboardStep::Fiat => project_fiat_step(b, content, form, actions),
                                        OnboardStep::Protect => project_protect_step(b, content, form, actions),
                                        OnboardStep::History => project_history_recovery(b, content, form, history_snap, actions),
                                    }
                                } else {
                                    match form.mode {
                                        AuthFormMode::Entry => project_entry(b, content, form, has_vault, actions),
                                        AuthFormMode::Migration => project_migration(b, content, actions),
                                        AuthFormMode::Signin => project_scan_login(b, content, scan_phase, actions),
                                        AuthFormMode::Unlock => project_unlock(b, content, form, unlock_snap, holding_blocked, actions),
                                        AuthFormMode::Create => project_create(b, content, form, actions),
                                        AuthFormMode::Phrase | AuthFormMode::Shares | AuthFormMode::Key => {
                                            project_restore(b, content, form, has_vault, actions)
                                        }
                                    }
                                }
                            });
                    });
            });
        });
}

fn project_entry(
    b: &mut TreeBuilder<'_>,
    content: NodeId,
    form: &AuthFormState,
    has_vault: bool,
    actions: &mut ActionRegistry,
) {
    b.p(content)
        .class("auth-subtitle")
        .inline_style("margin:0;opacity:0.8;font-size:14px;")
        .text("Self-custodial wallet. Your keys stay on this device.");

    if form.recovery_only {
        b.div(content)
            .class("auth-error")
            .role("alert")
            .text("Unlock keys are missing on this device. Restore with BRC-140 key slices (recommended), a 24-word recovery phrase, or an emergency key — creating a new wallet is blocked.");
    }

    if !form.recovery_only {
        let create_id = b
            .button(content)
            .class("btn btn-primary")
            .clickable()
            .text("Create new wallet")
            .finish();
        actions.on_click(create_id, TreeAction::SetAuthMode(AuthFormMode::Create));
    }

    b.p(content)
        .class("auth-entry-section-label")
        .inline_style("margin:6px 0 0;opacity:0.72;font-size:12px;text-align:center;")
        .text("Sign in to an existing HandCash Desktop wallet");

    let qr_id = b
        .button(content)
        .class("btn btn-ghost")
        .attr("data-aeon-part", "sign-in")
        .clickable()
        .text("Sign in with QR")
        .finish();
    actions.on_click(qr_id, TreeAction::StartScanLogin);

    let sign_in_id = b
        .button(content)
        .class("btn btn-link")
        .inline_style("background:transparent;border:none;box-shadow:none;padding:6px 8px;color:var(--hc-text-muted,rgba(245,245,247,0.78));font-size:13px;font-weight:500;text-transform:none;letter-spacing:normal;width:auto;align-self:center;cursor:pointer;")
        .clickable()
        .text(if has_vault {
            "Unlock existing wallet"
        } else {
            "Log in with key slices or mnemonic"
        })
        .finish();
    actions.on_click(
        sign_in_id,
        TreeAction::SetAuthMode(if has_vault {
            AuthFormMode::Unlock
        } else {
            AuthFormMode::Shares
        }),
    );

    if !form.recovery_only {
        b.div(content)
            .class("auth-entry-migrate")
            .inline_style("display:flex;flex-direction:column;align-items:center;gap:6px;margin-top:4px;padding-top:10px;border-top:1px solid var(--hc-border,rgba(255,255,255,0.1));width:100%;")
            .children(|b, mig| {
                let migrate_id = b
                    .button(mig)
                    .class("btn btn-link")
                    .attr("data-aeon-part", "migrate")
                    .inline_style("background:transparent;border:none;box-shadow:none;padding:6px 8px;color:var(--hc-accent,#38cb7c);font-size:13px;font-weight:600;text-transform:none;letter-spacing:normal;width:auto;align-self:center;cursor:pointer;")
                    .clickable()
                    .text("Migrate from handcash.io")
                    .finish();
                actions.on_click(migrate_id, TreeAction::SetAuthMode(AuthFormMode::Migration));
            });
    }

    b.p(content)
        .class("auth-entry-tagline")
        .attr("data-aeon-part", "entry-tagline")
        .text(AUTH_ENTRY_TAGLINE);
}

fn project_migration(
    b: &mut TreeBuilder<'_>,
    content: NodeId,
    actions: &mut ActionRegistry,
) {
    b.div(content)
        .class("auth-copy device-signin")
        .scope("device-signin")
        .state("migration")
        .children(|b, box_id| {
            b.h2(box_id)
                .inline_style("margin:0;font-size:18px;")
                .text("Migrate from handcash.io");
            b.p(box_id)
                .class("auth-subtitle")
                .inline_style("margin:0;opacity:0.85;font-size:13px;line-height:1.45;")
                .text("Moving from an old handcash.io account? Create a receiving HandCash Desktop wallet first, then sign in on handcash.io to import, scan, and sweep your funds.");
            b.div(box_id)
                .class("actions")
                .attr("data-aeon-part", "migration-actions")
                .inline_style("display:flex;flex-direction:column;align-items:stretch;gap:8px;width:100%;")
                .children(|b, col| {
                    let start_id = b
                        .button(col)
                        .class("btn btn-primary")
                        .inline_style("width:100%;")
                        .clickable()
                        .text("Start BRC-100 migration")
                        .finish();
                    actions.on_click(start_id, TreeAction::StartBrc100Migration);
                });
            b.div(box_id)
                .class("actions")
                .attr("data-aeon-part", "exits")
                .inline_style("display:flex;flex-direction:row;flex-wrap:wrap;gap:8px;align-items:center;width:100%;")
                .children(|b, row| {
                    let back_id = b
                        .button(row)
                        .class("btn btn-ghost")
                        .clickable()
                        .text("Back")
                        .finish();
                    actions.on_click(back_id, TreeAction::SetAuthMode(AuthFormMode::Entry));

                    let signin_id = b
                        .button(row)
                        .class("btn btn-ghost")
                        .inline_style("flex:1 1 auto;")
                        .clickable()
                        .text("Sign in to HandCash Desktop instead")
                        .finish();
                    actions.on_click(signin_id, TreeAction::StartScanLogin);
                });
        });
}

fn project_scan_login(
    b: &mut TreeBuilder<'_>,
    content: NodeId,
    scan_phase: &ScanLoginPhase,
    actions: &mut ActionRegistry,
) {
    match scan_phase {
        ScanLoginPhase::Scan { qr_text, .. } => {
            b.h2(content)
                .inline_style("margin:0;font-size:18px;")
                .text("Scan to sign in");
            b.p(content)
                .class("auth-subtitle")
                .inline_style("margin:0;opacity:0.8;font-size:13px;")
                .text("Scan this QR code from a signed-in HandCash Desktop or Mobile wallet to transfer your encrypted vault.");
            if let Some(qr_img) = render_qr_aeon_image_attr(qr_text, 220) {
                b.div(content)
                    .class("scan-login-qr-frame")
                    .inline_style("display:flex;align-items:center;justify-content:center;padding:12px;border-radius:14px;background:#ffffff;width:244px;height:244px;align-self:center;box-sizing:border-box;")
                    .children(|b, frame| {
                        b.img(frame)
                            .class("scan-login-qr-img")
                            .attr("alt", "Sign-in QR code")
                            .inline_style("width:220px;height:220px;")
                            .image(qr_img);
                    });
            }
            b.div(content)
                .class("actions")
                .inline_style("display:flex;flex-direction:row;flex-wrap:wrap;gap:10px;align-items:center;width:100%;")
                .children(|b, row| {
                    let restore_id = b
                        .button(row)
                        .class("btn btn-ghost")
                        .inline_style("flex:1 1 auto;")
                        .clickable()
                        .text("Use key slices or phrase")
                        .finish();
                    actions.on_click(restore_id, TreeAction::SetAuthMode(AuthFormMode::Shares));

                    let back_id = b
                        .button(row)
                        .class("btn btn-ghost")
                        .clickable()
                        .text("Back")
                        .finish();
                    actions.on_click(back_id, TreeAction::CancelScanLogin);
                });
        }
        ScanLoginPhase::ScanComparing { code, approver_label } => {
            b.h2(content)
                .inline_style("margin:0;font-size:18px;")
                .text("Confirm pairing code");
            b.p(content)
                .class("auth-subtitle")
                .inline_style("margin:0;opacity:0.85;font-size:13px;")
                .text(format!("Enter this 6-digit code on {approver_label}:"));
            b.div(content)
                .class("scan-login-code")
                .attr("data-aeon-part", "pairing-code")
                .text(format_comparison_code(code));
            let cancel_id = b
                .button(content)
                .class("btn btn-ghost")
                .clickable()
                .text("Cancel")
                .finish();
            actions.on_click(cancel_id, TreeAction::CancelScanLogin);
        }
        ScanLoginPhase::ScanConfirmed { approver_label } => {
            b.h2(content)
                .inline_style("margin:0;font-size:18px;")
                .text("Code confirmed");
            b.p(content)
                .class("auth-subtitle")
                .inline_style("margin:0;opacity:0.85;font-size:13px;")
                .text(format!("Waiting for {approver_label} to transfer your encrypted vault…"));
            let cancel_id = b
                .button(content)
                .class("btn btn-ghost")
                .clickable()
                .text("Cancel")
                .finish();
            actions.on_click(cancel_id, TreeAction::CancelScanLogin);
        }
        ScanLoginPhase::Restoring | ScanLoginPhase::Installed { .. } => {
            b.h2(content)
                .inline_style("margin:0;font-size:18px;")
                .text("Installing vault…");
            b.p(content)
                .class("auth-subtitle")
                .inline_style("margin:0;opacity:0.85;font-size:13px;")
                .text("Decrypting and saving your vault durably before confirming receipt.");
        }
        ScanLoginPhase::Ended { reason } => {
            let msg = match reason {
                ScanLoginEndReason::Refused => "Sign-in was refused on the approving device.",
                ScanLoginEndReason::Expired => "This sign-in QR code expired.",
                ScanLoginEndReason::Locked => "Too many incorrect pairing codes. Start a new QR code to try again.",
            };
            b.h2(content)
                .inline_style("margin:0;font-size:18px;")
                .text("Sign-in ended");
            b.p(content)
                .class("auth-subtitle")
                .inline_style("margin:0;opacity:0.85;font-size:13px;")
                .text(msg);
            b.div(content)
                .class("actions")
                .inline_style("display:flex;flex-direction:row;flex-wrap:wrap;gap:10px;align-items:center;width:100%;")
                .children(|b, row| {
                    let retry_id = b
                        .button(row)
                        .class("btn btn-primary")
                        .inline_style("flex:1 1 auto;")
                        .clickable()
                        .text("Try again")
                        .finish();
                    actions.on_click(retry_id, TreeAction::StartScanLogin);
                    let back_id = b
                        .button(row)
                        .class("btn btn-ghost")
                        .clickable()
                        .text("Back")
                        .finish();
                    actions.on_click(back_id, TreeAction::CancelScanLogin);
                });
        }
        ScanLoginPhase::Error { message } => {
            b.h2(content)
                .inline_style("margin:0;font-size:18px;")
                .text("Sign-in failed");
            b.div(content)
                .class("auth-error")
                .role("alert")
                .text(message.clone());
            b.div(content)
                .class("actions")
                .inline_style("display:flex;flex-direction:row;flex-wrap:wrap;gap:10px;align-items:center;width:100%;")
                .children(|b, row| {
                    let retry_id = b
                        .button(row)
                        .class("btn btn-primary")
                        .inline_style("flex:1 1 auto;")
                        .clickable()
                        .text("Try again")
                        .finish();
                    actions.on_click(retry_id, TreeAction::StartScanLogin);
                    let back_id = b
                        .button(row)
                        .class("btn btn-ghost")
                        .clickable()
                        .text("Back")
                        .finish();
                    actions.on_click(back_id, TreeAction::CancelScanLogin);
                });
        }
        ScanLoginPhase::Idle => {
            b.p(content)
                .class("auth-subtitle")
                .inline_style("margin:0;opacity:0.8;font-size:13px;")
                .text("Preparing secure sign-in session…");
            let back_id = b
                .button(content)
                .class("btn btn-ghost")
                .clickable()
                .text("Back")
                .finish();
            actions.on_click(back_id, TreeAction::CancelScanLogin);
        }
    }
}

fn project_create(
    b: &mut TreeBuilder<'_>,
    content: NodeId,
    form: &AuthFormState,
    actions: &mut ActionRegistry,
) {
    let (title, lede) = if form.migration_armed {
        (
            "Migrate from handcash.io",
            "Create a receiving wallet first. HandCash will open Import next so you can sign in on handcash.io, scan, and sweep your funds.",
        )
    } else {
        (
            "Create wallet",
            "Your keys stay on this device. You’ll back up with key slices (recommended) or a 24-word phrase, then choose how to lock this device.",
        )
    };
    b.h2(content)
        .inline_style("margin:0;font-size:18px;")
        .text(title);
    b.p(content)
        .class("auth-subtitle")
        .inline_style("margin:0;opacity:0.82;font-size:13px;line-height:1.45;")
        .text(lede);

    b.div(content).class("auth-field").children(|b, field| {
        b.label(field)
            .attr("for", "auth-create-handle")
            .text("Wallet name (optional)");
        let handle_id = b
            .input(field)
            .class("field-input")
            .attr("id", "auth-create-handle")
            .inline_style("width:100%;min-width:0;max-width:100%;box-sizing:border-box;")
            .attr("type", "text")
            .attr("placeholder", "e.g. alice")
            .attr("aria-label", "Wallet name")
            .input_value(form.handle.clone())
            .listener("input")
            .listener("submit")
            .finish();
        actions.on_input(handle_id, InputField::AuthHandle);
        actions.on_submit(handle_id, TreeAction::SubmitCreate);
    });

    b.div(content)
        .class("actions")
        .inline_style("display:flex;flex-direction:row;flex-wrap:wrap;gap:10px;align-items:center;width:100%;")
        .children(|b, row| {
            let submit_id = b
                .button(row)
                .class("btn btn-primary")
                .inline_style("flex:1 1 auto;")
                .clickable()
                .text("Create wallet")
                .finish();
            actions.on_click(submit_id, TreeAction::SubmitCreate);

            let back_id = b
                .button(row)
                .class("btn btn-ghost")
                .clickable()
                .text("Back")
                .finish();
            actions.on_click(back_id, TreeAction::SetAuthMode(AuthFormMode::Entry));
        });

    if !form.migration_armed {
        let migrate_id = b
            .button(content)
            .class("btn btn-ghost auth-alt-btn")
            .attr("data-aeon-part", "existing-wallet")
            .clickable()
            .text("Moving from handcash.io? Migrate from handcash.io")
            .finish();
        actions.on_click(migrate_id, TreeAction::SetAuthMode(AuthFormMode::Migration));
    }
}

fn project_keys_backup(
    b: &mut TreeBuilder<'_>,
    content: NodeId,
    form: &AuthFormState,
    actions: &mut ActionRegistry,
) {
    let phrase = form.pending_backup_phrase.as_deref().unwrap_or("");
    let words: Vec<&str> = phrase.split_whitespace().collect();
    let is_split = form.backup_kind == KeysBackupKind::Split;

    b.div(content)
        .class("keys-backup")
        .scope("create-keys-backup")
        .state(if is_split { "split" } else { "phrase" })
        .inline_style("display:flex;flex-direction:column;gap:8px;width:100%;min-width:0;")
        .children(|b, wrap| {
            b.h2(wrap)
                .inline_style("margin:0;font-size:18px;")
                .text("Save recovery backup");
            b.div(wrap)
                .class("auth-mode-switch")
                .role("tablist")
                .attr("aria-label", "Backup kind")
                .children(|b, tabs| {
                    let slices_tab = b
                        .button(tabs)
                        .class("auth-mode-tab")
                        .role("tab")
                        .attr("aria-selected", if is_split { "true" } else { "false" })
                        .attr("data-aeon-state", if is_split { "selected" } else { "idle" })
                        .clickable()
                        .text("Key slices")
                        .finish();
                    actions.on_click(slices_tab, TreeAction::SetOnboardBackupKind(KeysBackupKind::Split));

                    let phrase_tab = b
                        .button(tabs)
                        .class("auth-mode-tab")
                        .role("tab")
                        .attr("aria-selected", if !is_split { "true" } else { "false" })
                        .attr("data-aeon-state", if !is_split { "selected" } else { "idle" })
                        .clickable()
                        .text("24-word phrase")
                        .finish();
                    actions.on_click(phrase_tab, TreeAction::SetOnboardBackupKind(KeysBackupKind::Phrase));
                });

            if is_split {
                b.div(wrap)
                    .class("onboard-option-head")
                    .inline_style("display:flex;align-items:center;justify-content:space-between;gap:8px;")
                    .children(|b, head| {
                        b.span(head)
                            .class("settings-row-desc")
                            .inline_style("margin:0;font-size:12px;")
                            .text("Save 2 of 3 slices separately.");
                        b.span(head)
                            .class("onboard-recommended-badge")
                            .text("Recommended");
                    });
            }

            if !is_split {
                b.p(wrap)
                    .class("settings-row-desc")
                    .inline_style("margin:0;")
                    .text("Write down these 24 words in order. Anyone with this single phrase controls your funds — key slices are recommended instead.");
                b.ul(wrap)
                    .class("recovery-phrase-grid")
                    .attr("data-words", words.len().to_string())
                    .attr("data-aeon-part", "onboard-recovery-phrase")
                    .children(|b, grid| {
                        for (idx, word) in words.iter().enumerate() {
                            b.li(grid).children(|b, cell| {
                                b.span(cell)
                                    .class("recovery-phrase-index")
                                    .text(format!("{}", idx + 1));
                                b.span(cell)
                                    .class("recovery-phrase-word")
                                    .text(*word);
                            });
                        }
                    });
            } else if let Some(ref set) = form.brc140_set {
                let saved_count = form.saved_slices.len();
                let threshold = set.threshold.max(1);
                let total = set.shares.len();
                let pct = ((saved_count.min(threshold) * 100) / threshold).min(100);

                b.div(wrap)
                    .class("key-slice-progress-block")
                    .attr("data-aeon-part", "progress")
                    .children(|b, prog| {
                        b.div(prog)
                            .inline_style("display:flex;flex-direction:row;align-items:center;justify-content:space-between;gap:8px;width:100%;")
                            .children(|b, meta| {
                                b.span(meta)
                                    .class("settings-row-desc")
                                    .inline_style("margin:0;font-size:12px;")
                                    .text(if saved_count >= threshold {
                                        format!("Ready · {saved_count}/{total} saved")
                                    } else {
                                        format!("{saved_count}/{threshold} saved")
                                    });
                                b.span(meta)
                                    .class("settings-row-desc")
                                    .inline_style("margin:0;font-size:11px;opacity:0.72;white-space:nowrap;")
                                    .text(format!("Integrity {}", set.integrity));
                            });
                        b.div(prog)
                            .class("key-slice-progress-track")
                            .role("progressbar")
                            .attr("aria-valuenow", saved_count.min(threshold).to_string())
                            .attr("aria-valuemin", "0")
                            .attr("aria-valuemax", threshold.to_string())
                            .children(|b, track| {
                                b.div(track)
                                    .class("key-slice-progress-fill")
                                    .inline_style(format!("width:{pct}%;"));
                            });
                    });

                for (index, share) in set.shares.iter().enumerate() {
                    let saved = form.saved_slices.contains(&index);
                    let expanded = form.expanded_slice == Some(index);
                    let destination = match index {
                        0 => "Email",
                        1 => "Password manager",
                        2 => "USB or paper",
                        _ => "Separate device",
                    };
                    b.div(wrap)
                        .class("key-slice-card")
                        .attr("data-aeon-state", if saved { "saved" } else { "pending" })
                        .children(|b, card| {
                            let header_btn = b
                                .button(card)
                                .class("key-slice-header")
                                .attr("aria-expanded", if expanded { "true" } else { "false" })
                                .clickable()
                                .children(|b, btn| {
                                    b.span(btn)
                                        .class("key-slice-title")
                                        .text(format!("Slice {} · {destination}", index + 1));
                                    b.span(btn)
                                        .class("onboard-service-badge")
                                        .text(if saved { "Saved" } else { "Open" });
                                })
                                .finish();
                            actions.on_click(header_btn, TreeAction::ToggleOnboardSliceExpand(index));

                            if expanded {
                                b.div(card).class("key-slice-code").text(share.clone());
                                b.div(card)
                                    .class("actions")
                                    .inline_style("display:flex;flex-direction:row;flex-wrap:wrap;gap:6px;width:100%;")
                                    .children(|b, row| {
                                        let copy_id = b
                                            .button(row)
                                            .class("btn btn-secondary")
                                            .inline_style("flex:1 1 auto;min-height:30px;padding:4px 10px;font-size:12px;")
                                            .clickable()
                                            .text("Copy")
                                            .finish();
                                        actions.on_click(copy_id, TreeAction::CopyOnboardSlice(index));

                                        let confirm_slice = b
                                            .button(row)
                                            .class(if saved { "btn btn-ghost" } else { "btn btn-primary" })
                                            .inline_style("flex:1 1 auto;min-height:30px;padding:4px 10px;font-size:12px;")
                                            .clickable()
                                            .text(if saved { "Saved" } else { "Mark saved" })
                                            .finish();
                                        actions.on_click(confirm_slice, TreeAction::ConfirmOnboardSlice(index));
                                    });
                            }
                        });
                }

                let rotate_id = b
                    .button(wrap)
                    .class("btn btn-ghost")
                    .inline_style("align-self:flex-start;min-height:28px;padding:4px 8px;font-size:12px;")
                    .clickable()
                    .text("Replace slice set")
                    .finish();
                actions.on_click(rotate_id, TreeAction::RotateOnboardSlices);
            }

            b.div(wrap)
                .class("actions")
                .inline_style("display:flex;flex-direction:column;align-items:stretch;gap:6px;width:100%;")
                .children(|b, col| {
                    if !is_split {
                        let copy_id = b
                            .button(col)
                            .class("btn btn-secondary")
                            .inline_style("width:100%;")
                            .clickable()
                            .text(if form.pending_backup_copied {
                                "Copied (auto-clears in 60s)"
                            } else {
                                "Copy phrase"
                            })
                            .finish();
                        actions.on_click(copy_id, TreeAction::CopyOnboardPhrase);
                    }

                    let confirm_id = b
                        .button(col)
                        .class("btn btn-primary")
                        .inline_style("width:100%;")
                        .clickable()
                        .text("I've saved it — continue")
                        .finish();
                    actions.on_click(confirm_id, TreeAction::ConfirmOnboardBackup);

                    let defer_id = b
                        .button(col)
                        .class("btn btn-ghost")
                        .inline_style("width:100%;")
                        .clickable()
                        .text("Set up keys later")
                        .finish();
                    actions.on_click(defer_id, TreeAction::DeferOnboardBackup);
                });
        });
}

fn project_services_step(
    b: &mut TreeBuilder<'_>,
    content: NodeId,
    actions: &mut ActionRegistry,
) {
    b.div(content)
        .class("wallet-setup-config")
        .scope("onboard-services")
        .state("configured")
        .inline_style("display:flex;flex-direction:column;gap:12px;width:100%;min-width:0;")
        .children(|b, wrap| {
            b.h2(wrap)
                .inline_style("margin:0;font-size:18px;")
                .text(format!("{} services configured", DEFAULT_ONBOARD_SERVICES.len()));
            b.p(wrap)
                .class("auth-subtitle")
                .inline_style("margin:0;opacity:0.82;font-size:13px;line-height:1.45;")
                .text("Your wallet is ready with HandCash’s default infrastructure. Your keys stay on this device — you can inspect or change services anytime in Settings.");
            b.div(wrap)
                .class("onboard-services-list")
                .attr("data-aeon-part", "services-list")
                .children(|b, list| {
                    for svc in DEFAULT_ONBOARD_SERVICES {
                        b.div(list)
                            .class("onboard-service-row")
                            .attr("data-service-id", svc.id)
                            .children(|b, row| {
                                b.div(row).class("onboard-service-copy").children(|b, copy| {
                                    b.span(copy).class("onboard-service-name").text(svc.name);
                                    b.span(copy).class("onboard-service-role").text(svc.role);
                                });
                                b.span(row)
                                    .class("onboard-service-badge")
                                    .text("Configured");
                            });
                    }
                });
            let next_id = b
                .button(wrap)
                .class("btn btn-primary")
                .inline_style("width:100%;")
                .clickable()
                .text("Continue")
                .finish();
            actions.on_click(next_id, TreeAction::OnboardNext);
        });
}

fn project_backup_options(
    b: &mut TreeBuilder<'_>,
    content: NodeId,
    form: &AuthFormState,
    actions: &mut ActionRegistry,
) {
    let hc_selected = form.backup_option == OnboardBackupMode::HandCash;
    let local_selected = form.backup_option == OnboardBackupMode::LocalOnly;
    b.div(content)
        .class("wallet-setup-config")
        .scope("onboard-backup-options")
        .state(form.backup_option.as_str())
        .inline_style("display:flex;flex-direction:column;gap:12px;width:100%;min-width:0;")
        .children(|b, wrap| {
            b.h2(wrap)
                .inline_style("margin:0;font-size:18px;")
                .text("Backup options");
            b.p(wrap)
                .class("auth-subtitle")
                .inline_style("margin:0;opacity:0.82;font-size:13px;line-height:1.45;")
                .text("Choose how encrypted transaction history, friends, and spend locks are backed up. Custody keys stay only on your devices.");
            b.div(wrap)
                .class("onboard-option-list")
                .role("radiogroup")
                .attr("aria-label", "Backup options")
                .children(|b, list| {
                    let hc_btn = b
                        .button(list)
                        .class(if hc_selected {
                            "onboard-option-card is-selected"
                        } else {
                            "onboard-option-card"
                        })
                        .role("radio")
                        .attr("aria-checked", if hc_selected { "true" } else { "false" })
                        .clickable()
                        .children(|b, card| {
                            b.div(card).class("onboard-option-head").children(|b, head| {
                                b.span(head)
                                    .class("onboard-option-title")
                                    .text("HandCash encrypted backup");
                                b.span(head)
                                    .class("onboard-recommended-badge")
                                    .text("Recommended");
                            });
                            b.span(card)
                                .class("onboard-option-desc")
                                .text("Automatic encrypted BRC-39 history, friends, and spend locks across devices via HandCash Cloud. Keys never leave your devices.");
                        })
                        .finish();
                    actions.on_click(
                        hc_btn,
                        TreeAction::SetOnboardBackupMode(OnboardBackupMode::HandCash),
                    );

                    let local_btn = b
                        .button(list)
                        .class(if local_selected {
                            "onboard-option-card is-selected"
                        } else {
                            "onboard-option-card"
                        })
                        .role("radio")
                        .attr("aria-checked", if local_selected { "true" } else { "false" })
                        .clickable()
                        .children(|b, card| {
                            b.div(card).class("onboard-option-head").children(|b, head| {
                                b.span(head)
                                    .class("onboard-option-title")
                                    .text("More advanced — no backup services");
                            });
                            b.span(card)
                                .class("onboard-option-desc")
                                .text("Local vault only. You are responsible for saving your BRC-140 key slices (or 24-word phrase) and .brc39 history exports.");
                        })
                        .finish();
                    actions.on_click(
                        local_btn,
                        TreeAction::SetOnboardBackupMode(OnboardBackupMode::LocalOnly),
                    );
                });

            if local_selected {
                b.div(wrap)
                    .class("onboard-warning-box")
                    .attr("data-aeon-part", "local-only-warning")
                    .text("No remote recovery or device handoff. Losing this device without an offline backup means losing transaction history and metadata.");
            }

            b.div(wrap)
                .class("actions")
                .inline_style("display:flex;flex-direction:row;flex-wrap:wrap;gap:10px;align-items:center;width:100%;")
                .children(|b, row| {
                    let next_id = b
                        .button(row)
                        .class("btn btn-primary")
                        .inline_style("flex:1 1 auto;")
                        .clickable()
                        .text("Continue")
                        .finish();
                    actions.on_click(next_id, TreeAction::OnboardNext);

                    let back_id = b
                        .button(row)
                        .class("btn btn-ghost")
                        .clickable()
                        .text("Back")
                        .finish();
                    actions.on_click(back_id, TreeAction::OnboardBack);
                });
        });
}

fn project_accept_step(
    b: &mut TreeBuilder<'_>,
    content: NodeId,
    form: &AuthFormState,
    actions: &mut ActionRegistry,
) {
    b.div(content)
        .class("wallet-setup-config")
        .scope("onboard-accept")
        .state(form.accept_coins.as_str())
        .inline_style("display:flex;flex-direction:column;gap:12px;width:100%;min-width:0;")
        .children(|b, wrap| {
            b.h2(wrap)
                .inline_style("margin:0;font-size:18px;")
                .text("What do you want to accept?");
            b.p(wrap)
                .class("auth-subtitle")
                .inline_style("margin:0;opacity:0.82;font-size:13px;line-height:1.45;")
                .text("Just Bitcoin SV is the default. You can change this later in Settings.");
            b.div(wrap)
                .class("onboard-option-list")
                .role("radiogroup")
                .attr("aria-label", "Accept")
                .children(|b, list| {
                    for opt in AcceptedCoins::CHOICES {
                        let selected = form.accept_coins == opt;
                        let coins_line = match opt {
                            AcceptedCoins::Bitcoin => "BSV",
                            AcceptedCoins::All => "BSV · LTC · BCH · BTC · DOGE · USDC",
                        };
                        let btn = b
                            .button(list)
                            .class(if selected {
                                "onboard-option-card is-selected"
                            } else {
                                "onboard-option-card"
                            })
                            .role("radio")
                            .attr("aria-checked", if selected { "true" } else { "false" })
                            .clickable()
                            .children(|b, card| {
                                b.div(card).class("onboard-option-head").children(|b, head| {
                                    b.span(head).class("onboard-option-title").text(opt.title());
                                    b.span(head).class("onboard-service-badge").text(coins_line);
                                });
                                b.span(card).class("onboard-option-desc").text(opt.description());
                            })
                            .finish();
                        actions.on_click(btn, TreeAction::SetOnboardAcceptedCoins(opt));
                    }
                });
            b.div(wrap)
                .class("actions")
                .inline_style("display:flex;flex-direction:row;flex-wrap:wrap;gap:10px;align-items:center;width:100%;")
                .children(|b, row| {
                    let next_id = b
                        .button(row)
                        .class("btn btn-primary")
                        .inline_style("flex:1 1 auto;")
                        .clickable()
                        .text("Continue")
                        .finish();
                    actions.on_click(next_id, TreeAction::OnboardNext);

                    let back_id = b
                        .button(row)
                        .class("btn btn-ghost")
                        .clickable()
                        .text("Back")
                        .finish();
                    actions.on_click(back_id, TreeAction::OnboardBack);
                });
        });
}

fn project_fiat_step(
    b: &mut TreeBuilder<'_>,
    content: NodeId,
    form: &AuthFormState,
    actions: &mut ActionRegistry,
) {
    b.div(content)
        .class("wallet-setup-config")
        .scope("onboard-fiat")
        .state(form.fiat_code.as_str())
        .inline_style("display:flex;flex-direction:column;gap:12px;width:100%;min-width:0;")
        .children(|b, wrap| {
            b.h2(wrap)
                .inline_style("margin:0;font-size:18px;")
                .text("Show balances in");
            b.p(wrap)
                .class("auth-subtitle")
                .inline_style("margin:0;opacity:0.82;font-size:13px;line-height:1.45;")
                .text("Government currency for totals on the home screen. You can change this anytime from Activity.");
            b.div(wrap)
                .class("onboard-fiat-grid")
                .role("listbox")
                .attr("aria-label", "Government currency")
                .attr("data-aeon-part", "fiat")
                .children(|b, grid| {
                    for code in FiatCode::ALL {
                        let selected = form.fiat_code == code;
                        let chip = b
                            .button(grid)
                            .class(if selected {
                                "onboard-fiat-chip is-selected"
                            } else {
                                "onboard-fiat-chip"
                            })
                            .role("option")
                            .attr("aria-selected", if selected { "true" } else { "false" })
                            .attr("aria-label", format!("{} — {}", code.iso(), code.name()))
                            .attr("data-aeon-state", if selected { "selected" } else { "idle" })
                            .clickable()
                            .text(code.iso())
                            .finish();
                        actions.on_click(chip, TreeAction::SetOnboardFiat(code));
                    }
                });
            b.div(wrap)
                .class("actions")
                .inline_style("display:flex;flex-direction:row;flex-wrap:wrap;gap:10px;align-items:center;width:100%;")
                .children(|b, row| {
                    let next_id = b
                        .button(row)
                        .class("btn btn-primary")
                        .inline_style("flex:1 1 auto;")
                        .clickable()
                        .text("Continue")
                        .finish();
                    actions.on_click(next_id, TreeAction::OnboardNext);

                    let back_id = b
                        .button(row)
                        .class("btn btn-ghost")
                        .clickable()
                        .text("Back")
                        .finish();
                    actions.on_click(back_id, TreeAction::OnboardBack);
                });
        });
}

fn project_protect_step(
    b: &mut TreeBuilder<'_>,
    content: NodeId,
    form: &AuthFormState,
    actions: &mut ActionRegistry,
) {
    let needs_password = form.protect_mode.needs_password();
    b.div(content)
        .class("wallet-setup-config")
        .scope("onboard-protect")
        .state(form.protect_mode.as_str())
        .inline_style("display:flex;flex-direction:column;gap:12px;width:100%;min-width:0;")
        .children(|b, wrap| {
            b.h2(wrap)
                .inline_style("margin:0;font-size:18px;")
                .text("Protect this device");
            b.p(wrap)
                .class("auth-subtitle")
                .inline_style("margin:0;opacity:0.82;font-size:13px;line-height:1.45;")
                .text("Choose how HandCash unlocks on this device. You can change this later in Settings.");
            b.div(wrap)
                .class("onboard-option-list")
                .role("radiogroup")
                .attr("aria-label", "Device lock")
                .children(|b, list| {
                    for opt in OnboardProtectMode::ALL {
                        let no_keystore = opt == OnboardProtectMode::None && !form.protect_none_allowed;
                        let unavailable_device = opt.needs_device() && !form.protect_device_available;
                        let disabled = no_keystore || unavailable_device || form.protect_busy;
                        let selected = form.protect_mode == opt;
                        let title = opt.title_with_label(&form.protect_device_label);
                        let desc = if no_keystore {
                            NO_KEYSTORE_COPY.to_string()
                        } else if unavailable_device {
                            format!("{} is not available on this device", form.protect_device_label)
                        } else {
                            opt.description().to_string()
                        };
                        let cls = match (selected, disabled) {
                            (true, true) => "onboard-option-card is-selected is-disabled",
                            (true, false) => "onboard-option-card is-selected",
                            (false, true) => "onboard-option-card is-disabled",
                            (false, false) => "onboard-option-card",
                        };
                        let mut btn_b = b
                            .button(list)
                            .class(cls)
                            .role("radio")
                            .attr("aria-checked", if selected { "true" } else { "false" })
                            .attr("aria-disabled", if disabled { "true" } else { "false" });
                        if !disabled {
                            btn_b = btn_b.clickable();
                        }
                        let btn_id = btn_b
                            .children(|b, card| {
                                b.div(card).class("onboard-option-head").children(|b, head| {
                                    b.span(head).class("onboard-option-title").text(title);
                                });
                                b.span(card).class("onboard-option-desc").text(desc);
                            })
                            .finish();
                        if !disabled {
                            actions.on_click(btn_id, TreeAction::SetOnboardProtectMode(opt));
                        }
                    }
                });

            if needs_password {
                b.div(wrap).class("auth-field").children(|b, field| {
                    b.label(field)
                        .attr("for", "onboard-lock-password")
                        .text("HandCash password");
                    let pw_id = b
                        .input(field)
                        .class("field-input")
                        .attr("id", "onboard-lock-password")
                        .inline_style("width:100%;min-width:0;max-width:100%;box-sizing:border-box;")
                        .attr("type", "password")
                        .attr("placeholder", "10+ chars, letter and number")
                        .attr("aria-label", "HandCash password")
                        .input_value(form.protect_password.clone())
                        .listener("input")
                        .finish();
                    actions.on_input(pw_id, InputField::OnboardProtectPassword);
                });
                b.div(wrap).class("auth-field").children(|b, field| {
                    b.label(field)
                        .attr("for", "onboard-lock-password-confirm")
                        .text("Confirm password");
                    let cpw_id = b
                        .input(field)
                        .class("field-input")
                        .attr("id", "onboard-lock-password-confirm")
                        .inline_style("width:100%;min-width:0;max-width:100%;box-sizing:border-box;")
                        .attr("type", "password")
                        .attr("placeholder", "Type it again")
                        .attr("aria-label", "Confirm password")
                        .input_value(form.protect_confirm.clone())
                        .listener("input")
                        .listener("submit")
                        .finish();
                    actions.on_input(cpw_id, InputField::OnboardProtectConfirm);
                    actions.on_submit(cpw_id, TreeAction::SubmitOnboardProtect);
                });
            }

            b.div(wrap)
                .class("actions")
                .inline_style("display:flex;flex-direction:row;flex-wrap:wrap;gap:10px;align-items:center;width:100%;")
                .children(|b, row| {
                    let mut finish_b = b
                        .button(row)
                        .class("btn btn-primary")
                        .inline_style("flex:1 1 auto;");
                    if !form.protect_busy {
                        finish_b = finish_b.clickable();
                    }
                    let finish_id = finish_b
                        .text(if form.protect_busy { "Confirm on device…" } else { "Continue" })
                        .finish();
                    if !form.protect_busy {
                        actions.on_click(finish_id, TreeAction::SubmitOnboardProtect);
                    }

                    let back_id = b
                        .button(row)
                        .class("btn btn-ghost")
                        .clickable()
                        .text("Back")
                        .finish();
                    actions.on_click(back_id, TreeAction::OnboardBack);
                });
        });
}

fn project_history_recovery(
    b: &mut TreeBuilder<'_>,
    content: NodeId,
    form: &AuthFormState,
    history_snap: &Snapshot<HistoryRecoveryState, HistoryRecoveryContext>,
    actions: &mut ActionRegistry,
) {
    let h_state_attr = HistoryRecoveryMachine::state_attr(&history_snap.value);
    let restoring = matches!(history_snap.value, HistoryRecoveryState::Restoring(_));
    let is_done = history_snap.value == HistoryRecoveryState::Done;
    let is_legacy = history_snap.value == HistoryRecoveryState::Legacy;
    let can_restore = matches!(
        history_snap.value,
        HistoryRecoveryState::Found
            | HistoryRecoveryState::Unreachable
            | HistoryRecoveryState::Legacy
            | HistoryRecoveryState::Failure
    );
    let can_skip = !restoring;
    let status_text = match history_snap.value {
        HistoryRecoveryState::Probing => "Checking for an encrypted history backup…".to_string(),
        HistoryRecoveryState::Found => match history_snap.context.bytes {
            Some(bytes) => format!("{} KB encrypted history backup found on HandCash Cloud. Restore it now to recover activity, friends, and managed change.", (bytes / 1024).max(1)),
            None => "An encrypted history backup was found. Restore it now to recover activity, friends, and managed change.".to_string(),
        },
        HistoryRecoveryState::Missing => "No cloud history backup was found for this wallet. You can continue and scan the chain, or import a .brc39 file later in Settings → History.".to_string(),
        HistoryRecoveryState::Unreachable => history_snap
            .context
            .error
            .clone()
            .unwrap_or_else(|| "Could not reach the history backup host. Retry or continue without history.".into()),
        HistoryRecoveryState::Restoring(stage) => stage.label().to_string(),
        HistoryRecoveryState::Legacy => history_snap
            .context
            .error
            .clone()
            .unwrap_or_else(|| "This cloud backup was encrypted with an older unlock password. Enter that password once below — we’ll re-seal it to your wallet key.".into()),
        HistoryRecoveryState::Failure => history_snap
            .context
            .error
            .clone()
            .unwrap_or_else(|| "History restore failed. Retry or continue without history.".into()),
        HistoryRecoveryState::Done => "History restored and verified.".to_string(),
    };

    b.div(content)
        .class("wallet-setup-config")
        .scope("history-recovery")
        .state(h_state_attr.clone())
        .inline_style("display:flex;flex-direction:column;gap:12px;width:100%;min-width:0;")
        .children(|b, wrap| {
            b.h2(wrap)
                .inline_style("margin:0;font-size:18px;")
                .text("Restore your history");
            b.p(wrap)
                .class("auth-subtitle")
                .inline_style("margin:0;opacity:0.82;font-size:13px;line-height:1.45;")
                .text("Keys are on this device. Activity, UTXOs, friends, and peer apps live in your encrypted history backup — sealed to this wallet’s key, not your unlock password.");

            if matches!(history_snap.value, HistoryRecoveryState::Failure | HistoryRecoveryState::Unreachable) {
                b.div(wrap)
                    .class("auth-error")
                    .role("alert")
                    .text(status_text.clone());
            } else {
                b.p(wrap)
                    .class("settings-row-desc")
                    .attr("role", "status")
                    .inline_style("margin:0;")
                    .text(status_text.clone());
            }

            if let Some(progress) = history_restore_progress(history_snap) {
                let pct = ((progress.value / (progress.max.max(1) as f64)) * 100.0).round().clamp(0.0, 100.0) as u32;
                b.div(wrap)
                    .class("history-recovery-progress")
                    .attr("data-aeon-part", "restore-progress")
                    .attr("data-aeon-state", h_state_attr.clone())
                    .children(|b, box_id| {
                        b.div(box_id)
                            .class("key-slice-progress-track")
                            .role("progressbar")
                            .attr("aria-label", "Restore progress")
                            .attr("aria-valuenow", pct.to_string())
                            .attr("aria-valuemin", "0")
                            .attr("aria-valuemax", "100")
                            .children(|b, track| {
                                b.div(track)
                                    .class("key-slice-progress-fill")
                                    .inline_style(format!("width:{pct}%;"));
                            });
                        b.ul(box_id)
                            .class("history-recovery-stages")
                            .attr("data-aeon-part", "restore-stages")
                            .children(|b, list| {
                                for stage in HISTORY_RESTORE_STAGES {
                                    let face = history_restore_stage_face(history_snap, stage);
                                    let face_str = match face {
                                        HistoryRestoreStageFace::Done => "done",
                                        HistoryRestoreStageFace::Active => "active",
                                        HistoryRestoreStageFace::Pending => "pending",
                                    };
                                    b.li(list)
                                        .class("history-recovery-stage")
                                        .attr("data-aeon-part", "stage")
                                        .attr("data-aeon-state", face_str)
                                        .children(|b, row| {
                                            b.span(row).class("history-recovery-dot");
                                            b.span(row).text(stage.label());
                                        });
                                }
                            });
                    });
            }

            if is_legacy {
                b.div(wrap).class("auth-field").children(|b, field| {
                    b.label(field)
                        .attr("for", "history-legacy-password")
                        .text("Previous unlock password (one-time)");
                    let lpw_id = b
                        .input(field)
                        .class("field-input")
                        .attr("id", "history-legacy-password")
                        .inline_style("width:100%;min-width:0;max-width:100%;box-sizing:border-box;")
                        .attr("type", "password")
                        .attr("placeholder", "Password that encrypted the old backup")
                        .attr("aria-label", "Previous unlock password (one-time)")
                        .input_value(form.history_legacy_password.clone())
                        .listener("input")
                        .listener("submit")
                        .finish();
                    actions.on_input(lpw_id, InputField::HistoryLegacyPassword);
                    actions.on_submit(lpw_id, TreeAction::StartHistoryRestore);
                });
            }

            b.div(wrap)
                .class("actions")
                .attr("data-aeon-part", "history-recovery-actions")
                .inline_style("display:flex;flex-direction:row;flex-wrap:wrap;gap:10px;align-items:center;width:100%;")
                .children(|b, row| {
                    if can_restore {
                        let restore_id = b
                            .button(row)
                            .class("btn btn-primary")
                            .inline_style("flex:1 1 auto;")
                            .clickable()
                            .text(if is_legacy {
                                "Restore with this password"
                            } else {
                                "Restore history"
                            })
                            .finish();
                        actions.on_click(restore_id, TreeAction::StartHistoryRestore);
                    } else if is_done {
                        let cont_id = b
                            .button(row)
                            .class("btn btn-primary")
                            .inline_style("flex:1 1 auto;")
                            .clickable()
                            .text("Continue")
                            .finish();
                        actions.on_click(cont_id, TreeAction::OnboardNext);
                    }

                    if can_skip && !is_done {
                        let skip_id = b
                            .button(row)
                            .class("btn btn-ghost")
                            .inline_style(if can_restore { "" } else { "flex:1 1 auto;" })
                            .clickable()
                            .text(if history_snap.value == HistoryRecoveryState::Missing {
                                "Continue without history"
                            } else {
                                "Skip for now"
                            })
                            .finish();
                        actions.on_click(skip_id, TreeAction::SkipHistoryRestore);
                    }
                });
        });
}

fn project_unlock(
    b: &mut TreeBuilder<'_>,
    content: NodeId,
    form: &AuthFormState,
    unlock_snap: &Snapshot<UnlockState, UnlockContext>,
    holding_blocked: bool,
    actions: &mut ActionRegistry,
) {
    if matches!(unlock_snap.value, UnlockState::Opening | UnlockState::AwaitingDevice) {
        let (title, lede, pct) = match (&unlock_snap.context.progress, unlock_snap.value) {
            (Some(p), UnlockState::AwaitingDevice) => (p.title.as_str(), p.lede.as_str(), 45u32),
            (Some(p), _) => (p.title.as_str(), p.lede.as_str(), 70u32),
            (None, UnlockState::AwaitingDevice) => ("Unlocking", "Confirm with this device…", 45u32),
            (None, _) => ("Unlocking", "Opening your wallet on this device.", 70u32),
        };
        b.div(content)
            .class("unlock-progress-card")
            .attr("data-aeon-part", "unlock-progress")
            .children(|b, card| {
                b.h2(card)
                    .inline_style("margin:0;font-size:18px;")
                    .text(title);
                b.p(card)
                    .class("auth-subtitle")
                    .inline_style("margin:0;opacity:0.85;font-size:13px;")
                    .text(lede);
                b.div(card)
                    .class("startup-progress-track")
                    .role("progressbar")
                    .attr("aria-valuenow", pct.to_string())
                    .attr("aria-valuemin", "0")
                    .attr("aria-valuemax", "100")
                    .inline_style("width:200px;height:4px;border-radius:999px;background:rgba(128,128,128,0.22);overflow:hidden;")
                    .children(|b, track| {
                        b.div(track)
                            .class("startup-progress-fill")
                            .inline_style(format!("height:100%;width:{pct}%;background:var(--hc-accent, #22c55e);border-radius:999px;"));
                    });
                if unlock_snap.value == UnlockState::AwaitingDevice {
                    let fallback_id = b
                        .button(card)
                        .class("btn btn-ghost")
                        .inline_style("width:100%;")
                        .clickable()
                        .text(if form.unlock_has_password {
                            "Use password instead"
                        } else {
                            "Cancel"
                        })
                        .finish();
                    actions.on_click(fallback_id, TreeAction::CancelDeviceUnlock);
                }
            });
        return;
    }

    if holding_blocked {
        b.div(content)
            .class("auth-holding-card")
            .attr("data-aeon-part", "holding-blocked")
            .children(|b, card| {
                b.h2(card)
                    .inline_style("margin:0;font-size:18px;")
                    .text("Another device holds your wallets");
                b.div(card)
                    .class("auth-error")
                    .role("alert")
                    .text("This device is unlocked, but no wallet is open yet. Your backup host cannot record which device holds a new wallet, so a second device could pick the same one.");
                b.p(card)
                    .class("auth-subtitle")
                    .inline_style("margin:0;opacity:0.82;font-size:13px;line-height:1.45;")
                    .text("Add a new wallet on this device, try again once the host is reachable, or restore with your recovery phrase. Your existing wallets and keys are not touched.");
                b.div(card)
                    .class("actions")
                    .inline_style("display:flex;flex-direction:column;align-items:stretch;gap:8px;width:100%;")
                    .children(|b, col| {
                        let new_id = b
                            .button(col)
                            .class("btn btn-primary")
                            .inline_style("width:100%;")
                            .clickable()
                            .text("Use a new wallet on this device")
                            .finish();
                        actions.on_click(new_id, TreeAction::UnlockUseNewWalletHere);

                        let retry_id = b
                            .button(col)
                            .class("btn btn-ghost")
                            .inline_style("width:100%;")
                            .clickable()
                            .text("Try again")
                            .finish();
                        actions.on_click(retry_id, TreeAction::UnlockRetryHolding);

                        let restore_id = b
                            .button(col)
                            .class("btn btn-ghost")
                            .inline_style("width:100%;")
                            .clickable()
                            .text("Restore with key slices or phrase")
                            .finish();
                        actions.on_click(restore_id, TreeAction::SetAuthMode(AuthFormMode::Shares));
                    });
            });
        return;
    }

    b.h2(content)
        .inline_style("margin:0;font-size:18px;")
        .text("Unlock wallet");

    if form.unlock_nudge {
        b.p(content)
            .class("auth-nudge")
            .attr("role", "status")
            .text("An app needs this wallet — unlock to continue.");
    }

    if form.offer_restore_on_lock {
        b.div(content)
            .class("auth-mode-switch")
            .role("tablist")
            .attr("aria-label", "Wallet access")
            .children(|b, tabs| {
                let u_tab = b
                    .button(tabs)
                    .class("auth-mode-tab")
                    .role("tab")
                    .attr("aria-selected", "true")
                    .attr("data-aeon-state", "selected")
                    .clickable()
                    .text("Unlock")
                    .finish();
                actions.on_click(u_tab, TreeAction::SetAuthMode(AuthFormMode::Unlock));

                let r_tab = b
                    .button(tabs)
                    .class("auth-mode-tab")
                    .role("tab")
                    .attr("aria-selected", "false")
                    .attr("data-aeon-state", "idle")
                    .clickable()
                    .text("Restore")
                    .finish();
                actions.on_click(r_tab, TreeAction::SetAuthMode(AuthFormMode::Shares));
            });
    }

    if form.unlock_device_available {
        let bio_label = if form.unlock_device_label.trim().is_empty() {
            "Unlock with biometrics".to_string()
        } else {
            format!("Unlock with {}", form.unlock_device_label)
        };
        let bio_id = b
            .button(content)
            .class("btn btn-primary")
            .inline_style("width:100%;")
            .clickable()
            .text(bio_label)
            .finish();
        actions.on_click(bio_id, TreeAction::StartDeviceUnlock);
    }

    if form.unlock_has_password || !form.unlock_device_available {
        b.div(content).class("auth-field").children(|b, field| {
            b.label(field)
                .attr("for", "auth-unlock-password")
                .text("Wallet password");
            let pw_id = b
                .input(field)
                .class("field-input")
                .attr("id", "auth-unlock-password")
                .inline_style("width:100%;min-width:0;max-width:100%;box-sizing:border-box;")
                .attr("type", "password")
                .attr("placeholder", "Wallet password")
                .attr("aria-label", "Wallet password")
                .input_value(form.password.clone())
                .listener("input")
                .listener("submit")
                .finish();
            actions.on_input(pw_id, InputField::AuthPassword);
            actions.on_submit(pw_id, TreeAction::SubmitUnlock);
        });

        b.div(content)
            .class("actions")
            .inline_style("display:flex;flex-direction:row;flex-wrap:wrap;gap:10px;align-items:center;width:100%;")
            .children(|b, row| {
                let submit_cls = if form.unlock_device_available {
                    "btn btn-ghost"
                } else {
                    "btn btn-primary"
                };
                let submit_id = b
                    .button(row)
                    .class(submit_cls)
                    .inline_style("flex:1 1 auto;")
                    .clickable()
                    .text("Unlock")
                    .finish();
                actions.on_click(submit_id, TreeAction::SubmitUnlock);
            });
    } else if !form.offer_restore_on_lock {
        let restore_id = b
            .button(content)
            .class("btn btn-ghost")
            .inline_style("width:100%;")
            .clickable()
            .text("Restore from backup")
            .finish();
        actions.on_click(restore_id, TreeAction::SetAuthMode(AuthFormMode::Shares));
    }
}

fn project_restore(
    b: &mut TreeBuilder<'_>,
    content: NodeId,
    form: &AuthFormState,
    has_vault: bool,
    actions: &mut ActionRegistry,
) {
    b.h2(content)
        .inline_style("margin:0;font-size:18px;")
        .text("Restore on this device");

    let lede = match form.mode {
        AuthFormMode::Shares => "Recommended — paste at least 2 BRC-140 key slices from the same set, one per line. HandCash matches them automatically.",
        AuthFormMode::Key => "Paste your emergency root key (64 hex chars).",
        _ => "Enter your recovery phrase, 12 or 24 words. Same phrase = same identity on Desktop or Mobile.",
    };
    b.p(content)
        .class("auth-subtitle")
        .inline_style("margin:0;opacity:0.82;font-size:13px;line-height:1.4;")
        .text(lede);

    b.div(content)
        .class("auth-mode-switch")
        .role("tablist")
        .attr("aria-label", "Restore method")
        .children(|b, tabs| {
            for (m_id, m_label) in AuthFormMode::RESTORE_METHODS {
                let selected = form.mode == m_id;
                let tab_id = b
                    .button(tabs)
                    .class("auth-mode-tab")
                    .role("tab")
                    .attr("aria-selected", if selected { "true" } else { "false" })
                    .attr("data-aeon-state", if selected { "selected" } else { "idle" })
                    .clickable()
                    .text(m_label)
                    .finish();
                actions.on_click(tab_id, TreeAction::SetAuthMode(m_id));
            }
        });

    b.div(content).class("auth-field").children(|b, field| {
        b.label(field)
            .attr("for", "auth-restore-handle")
            .text("Wallet name (optional)");
        let handle_id = b
            .input(field)
            .class("field-input")
            .attr("id", "auth-restore-handle")
            .inline_style("width:100%;min-width:0;max-width:100%;box-sizing:border-box;")
            .attr("type", "text")
            .attr("placeholder", "e.g. alice")
            .attr("aria-label", "Wallet name")
            .input_value(form.handle.clone())
            .listener("input")
            .finish();
        actions.on_input(handle_id, InputField::AuthHandle);
    });

    let (secret_label, secret_placeholder, secret_aria) = match form.mode {
        AuthFormMode::Shares => (
            "BRC-140 key slices",
            "Paste key slices (x.y.2.integrity)",
            "BRC-140 key slices",
        ),
        AuthFormMode::Key => (
            "Emergency root key",
            "64 hex characters",
            "Emergency root key",
        ),
        _ => (
            "Recovery phrase",
            "12 or 24 words separated by spaces",
            "Recovery phrase",
        ),
    };
    b.div(content).class("auth-field").children(|b, field| {
        b.label(field)
            .attr("for", "auth-restore-secret")
            .text(secret_label);
        let phrase_id = b
            .input(field)
            .class("field-input")
            .attr("id", "auth-restore-secret")
            .inline_style("width:100%;min-width:0;max-width:100%;box-sizing:border-box;")
            .attr("type", "text")
            .attr("placeholder", secret_placeholder)
            .attr("aria-label", secret_aria)
            .input_value(form.mnemonic.clone())
            .listener("input")
            .listener("submit")
            .finish();
        actions.on_input(phrase_id, InputField::AuthMnemonic);
        actions.on_submit(phrase_id, TreeAction::SubmitRestore);
    });

    if form.mode == AuthFormMode::Shares {
        let shares_found = extract_brc140_shares(&form.mnemonic).len();
        let count_copy = if shares_found == 0 {
            "Slices from different sets of one wallet will not combine — add every one you saved.".to_string()
        } else if shares_found > BRC140_MAX_RECOVERY_SHARES {
            format!("{shares_found} slices found — use at most {BRC140_MAX_RECOVERY_SHARES}")
        } else if shares_found == 1 {
            "1 slice found".to_string()
        } else {
            format!("{shares_found} slices found")
        };
        b.p(content)
            .class("settings-row-desc")
            .attr("data-aeon-part", "shares-count")
            .inline_style("margin:0;font-size:12px;")
            .text(count_copy);

        if let Some((ref ik, ref addr, ref tag, matched)) = form.brc140_preview {
            b.div(content)
                .class("onboard-warning-box")
                .attr("data-aeon-part", "brc140-identity-confirm")
                .text(format!(
                    "Confirm recovered wallet identity — Key: {} · Address: {} · integrity {tag} ({matched} slices matched). Click Restore wallet again to confirm.",
                    crate::state::truncate_mid(ik, 10),
                    crate::state::truncate_mid(addr, 10)
                ));
        }
    }

    b.div(content)
        .class("auth-field")
        .attr("data-aeon-part", "restore-role")
        .children(|b, field| {
            b.div(field)
                .class("auth-mode-switch")
                .role("radiogroup")
                .attr("aria-label", "Your other device")
                .children(|b, group| {
                    for (r_id, r_label, _) in RestoreRole::ALL {
                        let selected = form.restore_role == r_id;
                        let r_btn = b
                            .button(group)
                            .class("auth-mode-tab")
                            .role("radio")
                            .attr("aria-checked", if selected { "true" } else { "false" })
                            .attr("data-aeon-state", if selected { "selected" } else { "idle" })
                            .clickable()
                            .text(r_label)
                            .finish();
                        actions.on_click(r_btn, TreeAction::SetRestoreRole(r_id));
                    }
                });
            let hint = RestoreRole::ALL
                .iter()
                .find(|(id, _, _)| *id == form.restore_role)
                .map(|(_, _, h)| *h)
                .unwrap_or("");
            b.p(field)
                .class("settings-row-desc")
                .inline_style("margin:0;font-size:12px;")
                .text(hint);
        });

    b.p(content)
        .class("settings-row-desc")
        .inline_style("margin:0;font-size:12px;")
        .text("Next you’ll restore history, then choose how this device unlocks.");

    b.div(content)
        .class("actions")
        .inline_style("display:flex;flex-direction:row;flex-wrap:wrap;gap:10px;align-items:center;width:100%;")
        .children(|b, row| {
            let submit_id = b
                .button(row)
                .class("btn btn-primary")
                .inline_style("flex:1 1 auto;")
                .clickable()
                .text("Restore wallet")
                .finish();
            actions.on_click(submit_id, TreeAction::SubmitRestore);

            let back_id = b
                .button(row)
                .class("btn btn-ghost")
                .clickable()
                .text("Back")
                .finish();
            actions.on_click(
                back_id,
                TreeAction::SetAuthMode(if has_vault {
                    AuthFormMode::Unlock
                } else {
                    AuthFormMode::Entry
                }),
            );
        });
}
