// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pure `aeon-native` (`AeonTree`) projection of HandCash Auth & Onboarding screens
//! (Entry, Unlock with masked password input & UnlockMachine progress, Create wallet, Restore wallet).

use crate::machines::AuthFormMode;
use crate::native_ui::bootstrap::project_brand_header;
use crate::native_ui::{ActionRegistry, InputField, TreeAction};
use crate::scan_login::{
    format_comparison_code, render_qr_aeon_image_attr, ScanLoginEndReason, ScanLoginPhase,
};
use crate::state::SessionSummary;
use aeon_native::{ImageAttr, NodeId, TreeBuilder};
use aeon_primitives::Snapshot;
use handcash_machines::unlock::{UnlockContext, UnlockState};

#[derive(Clone)]
pub struct AuthFormState {
    pub mode: AuthFormMode,
    pub handle: String,
    pub password: String,
    pub mnemonic: String,
    pub error: Option<String>,
    /// Newly generated recovery phrase awaiting onboarding backup confirmation (`HC-S45-05`).
    pub pending_backup_phrase: Option<String>,
    pub pending_backup_summary: Option<SessionSummary>,
    pub pending_backup_copied: bool,
}

impl std::fmt::Debug for AuthFormState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthFormState")
            .field("mode", &self.mode)
            .field("handle", &self.handle)
            .field("password", &"[REDACTED]")
            .field("mnemonic", &"[REDACTED]")
            .field("error", &self.error)
            .field(
                "pending_backup_phrase",
                &self.pending_backup_phrase.as_ref().map(|_| "[REDACTED]"),
            )
            .field("pending_backup_summary", &self.pending_backup_summary)
            .field("pending_backup_copied", &self.pending_backup_copied)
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
            pending_backup_phrase: None,
            pending_backup_summary: None,
            pending_backup_copied: false,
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
}

pub fn project_auth(
    builder: &mut TreeBuilder<'_>,
    shell_parent: NodeId,
    form: &AuthFormState,
    has_vault: bool,
    scan_phase: &ScanLoginPhase,
    unlock_snap: &Snapshot<UnlockState, UnlockContext>,
    logo: Option<ImageAttr>,
    actions: &mut ActionRegistry,
) {
    let state_attr = if form.pending_backup_phrase.is_some() {
        "keys-backup"
    } else {
        match form.mode {
            AuthFormMode::Entry => "entry",
            AuthFormMode::Signin => scan_phase.state_attr(),
            AuthFormMode::Unlock => match unlock_snap.value {
                UnlockState::AwaitingDevice => "awaitingDevice",
                UnlockState::Opening => "opening",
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
                        b.div(auth_shell)
                            .class("auth-shell-content")
                            .inline_style("display:flex;flex-direction:column;gap:16px;width:352px;max-width:100%;min-width:0;box-sizing:border-box;")
                            .children(|b, content| {
                                project_brand_header(b, content, logo);
                                if let Some(ref err) = form.error {
                                    b.div(content)
                                        .class("auth-error")
                                        .role("alert")
                                        .text(err.clone());
                                }
                                if let Some(ref phrase) = form.pending_backup_phrase {
                                    b.h2(content)
                                        .inline_style("margin:0;font-size:18px;")
                                        .text("Save your recovery phrase");
                                    b.p(content)
                                        .class("settings-row-desc")
                                        .text("Write down these words in order. Anyone with this phrase controls your funds.");
                                    let words: Vec<&str> = phrase.split_whitespace().collect();
                                    b.ul(content)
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
                                    b.div(content)
                                        .class("actions")
                                        .inline_style("display:flex;flex-direction:column;align-items:stretch;gap:8px;width:100%;")
                                        .children(|b, col| {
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
                                                .text("I'll do this later")
                                                .finish();
                                            actions.on_click(defer_id, TreeAction::DeferOnboardBackup);
                                        });
                                } else {
                                    match form.mode {
                                        AuthFormMode::Entry => {
                                            b.p(content)
                                                .class("auth-subtitle")
                                                .inline_style("margin:0;opacity:0.8;font-size:14px;")
                                                .text("Self-custodial wallet. Your keys stay on this device.");
                                            let create_id = b
                                                .button(content)
                                                .class("btn btn-primary")
                                                .clickable()
                                                .text("Create new wallet")
                                                .finish();
                                            actions.on_click(
                                                create_id,
                                                TreeAction::SetAuthMode(AuthFormMode::Create),
                                            );
                                            let qr_id = b
                                                .button(content)
                                                .class("btn btn-ghost")
                                                .clickable()
                                                .text("Sign in with QR")
                                                .finish();
                                            actions.on_click(qr_id, TreeAction::StartScanLogin);
                                            let sign_in_id = b
                                                .button(content)
                                                .class("btn btn-ghost")
                                                .clickable()
                                                .text(if has_vault {
                                                    "Unlock existing wallet"
                                                } else {
                                                    "Sign in with recovery phrase"
                                                })
                                                .finish();
                                            actions.on_click(
                                                sign_in_id,
                                                TreeAction::SetAuthMode(if has_vault {
                                                    AuthFormMode::Unlock
                                                } else {
                                                    AuthFormMode::Phrase
                                                }),
                                            );
                                        }
                                        AuthFormMode::Signin => {
                                            match scan_phase {
                                                ScanLoginPhase::Scan { qr_text, .. } => {
                                                    b.h2(content)
                                                        .inline_style("margin:0;font-size:18px;")
                                                        .text("Scan to sign in");
                                                    b.p(content)
                                                        .class("auth-subtitle")
                                                        .inline_style("margin:0;opacity:0.8;font-size:13px;")
                                                        .text("Scan this QR code from a signed-in HandCash device to transfer your encrypted vault.");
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
                                                            let phrase_id = b
                                                                .button(row)
                                                                .class("btn btn-ghost")
                                                                .inline_style("flex:1 1 auto;")
                                                                .clickable()
                                                                .text("Use recovery phrase")
                                                                .finish();
                                                            actions.on_click(
                                                                phrase_id,
                                                                TreeAction::SetAuthMode(AuthFormMode::Phrase),
                                                            );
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
                                        AuthFormMode::Unlock => {
                                            if matches!(
                                                unlock_snap.value,
                                                UnlockState::Opening | UnlockState::AwaitingDevice
                                            ) {
                                                let (title, lede, pct) = match (
                                                    &unlock_snap.context.progress,
                                                    unlock_snap.value,
                                                ) {
                                                    (Some(p), UnlockState::AwaitingDevice) => (
                                                        p.title.as_str(),
                                                        p.lede.as_str(),
                                                        45u32,
                                                    ),
                                                    (Some(p), _) => (
                                                        p.title.as_str(),
                                                        p.lede.as_str(),
                                                        70u32,
                                                    ),
                                                    (None, UnlockState::AwaitingDevice) => (
                                                        "Unlocking",
                                                        "Confirm with this device…",
                                                        45u32,
                                                    ),
                                                    (None, _) => (
                                                        "Unlocking",
                                                        "Opening your wallet on this device.",
                                                        70u32,
                                                    ),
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
                                                                    .inline_style(format!(
                                                                        "height:100%;width:{pct}%;background:var(--hc-accent, #22c55e);border-radius:999px;"
                                                                    ));
                                                            });
                                                        if unlock_snap.value == UnlockState::AwaitingDevice {
                                                            let fallback_id = b
                                                                .button(card)
                                                                .class("btn btn-ghost")
                                                                .inline_style("width:100%;")
                                                                .clickable()
                                                                .text("Use password instead")
                                                                .finish();
                                                            actions.on_click(
                                                                fallback_id,
                                                                TreeAction::SetAuthMode(AuthFormMode::Unlock),
                                                            );
                                                        }
                                                    });
                                            } else {
                                                b.h2(content)
                                                    .inline_style("margin:0;font-size:18px;")
                                                    .text("Unlock wallet");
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
                                                    .inline_style("display:flex;flex-direction:column;align-items:stretch;gap:8px;width:100%;")
                                                    .children(|b, col| {
                                                        let unlock_id = b
                                                            .button(col)
                                                            .class("btn btn-primary")
                                                            .inline_style("width:100%;")
                                                            .clickable()
                                                            .text("Unlock")
                                                            .finish();
                                                        actions.on_click(unlock_id, TreeAction::SubmitUnlock);

                                                        let back_id = b
                                                            .button(col)
                                                            .class("btn btn-ghost")
                                                            .inline_style("width:100%;")
                                                            .clickable()
                                                            .text("Restore another wallet")
                                                            .finish();
                                                        actions.on_click(
                                                            back_id,
                                                            TreeAction::SetAuthMode(AuthFormMode::Phrase),
                                                        );
                                                    });
                                            }
                                        }
                                        AuthFormMode::Create => {
                                            b.h2(content)
                                                .inline_style("margin:0;font-size:18px;")
                                                .text("Create new wallet");
                                            b.div(content).class("auth-field").children(|b, field| {
                                                b.label(field)
                                                    .attr("for", "auth-create-handle")
                                                    .text("Wallet name");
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
                                                    .finish();
                                                actions.on_input(handle_id, InputField::AuthHandle);
                                            });

                                            b.div(content).class("auth-field").children(|b, field| {
                                                b.label(field)
                                                    .attr("for", "auth-create-password")
                                                    .text("Password");
                                                let pw_id = b
                                                    .input(field)
                                                    .class("field-input")
                                                    .attr("id", "auth-create-password")
                                                    .inline_style("width:100%;min-width:0;max-width:100%;box-sizing:border-box;")
                                                    .attr("type", "password")
                                                    .attr("placeholder", "At least 10 characters (letter + number)")
                                                    .attr("aria-label", "Password")
                                                    .input_value(form.password.clone())
                                                    .listener("input")
                                                    .listener("submit")
                                                    .finish();
                                                actions.on_input(pw_id, InputField::AuthPassword);
                                                actions.on_submit(pw_id, TreeAction::SubmitCreate);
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
                                                    actions.on_click(
                                                        back_id,
                                                        TreeAction::SetAuthMode(AuthFormMode::Entry),
                                                    );
                                                });
                                        }
                                        AuthFormMode::Phrase | AuthFormMode::Shares | AuthFormMode::Key => {
                                            b.h2(content)
                                                .inline_style("margin:0;font-size:18px;")
                                                .text("Restore wallet");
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
                                                    .text("Wallet name");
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
                                                    .finish();
                                                actions.on_input(phrase_id, InputField::AuthMnemonic);
                                            });

                                            b.div(content).class("auth-field").children(|b, field| {
                                                b.label(field)
                                                    .attr("for", "auth-restore-password")
                                                    .text("New local password");
                                                let pw_id = b
                                                    .input(field)
                                                    .class("field-input")
                                                    .attr("id", "auth-restore-password")
                                                    .inline_style("width:100%;min-width:0;max-width:100%;box-sizing:border-box;")
                                                    .attr("type", "password")
                                                    .attr("placeholder", "At least 10 characters (letter + number)")
                                                    .attr("aria-label", "New local password")
                                                    .input_value(form.password.clone())
                                                    .listener("input")
                                                    .listener("submit")
                                                    .finish();
                                                actions.on_input(pw_id, InputField::AuthPassword);
                                                actions.on_submit(pw_id, TreeAction::SubmitRestore);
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
                                    }
                                }
                            });
                    });
            });
        });
}
