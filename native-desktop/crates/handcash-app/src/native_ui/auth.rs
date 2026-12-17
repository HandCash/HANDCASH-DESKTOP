// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pure `aeon-native` (`AeonTree`) projection of HandCash Auth & Onboarding screens
//! (Entry, Unlock with masked password input, Create wallet, Restore wallet).

use crate::machines::AuthFormMode;
use crate::native_ui::bootstrap::project_brand_header;
use crate::native_ui::{ActionRegistry, InputField, TreeAction};
use crate::scan_login::{
    format_comparison_code, render_qr_aeon_image_attr, ScanLoginEndReason, ScanLoginPhase,
};
use crate::state::SessionSummary;
use aeon_native::{ImageAttr, NodeId, TreeBuilder};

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
            .field("pending_backup_phrase", &self.pending_backup_phrase.as_ref().map(|_| "[REDACTED]"))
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
    logo: Option<ImageAttr>,
    actions: &mut ActionRegistry,
) {
    let state_attr = if form.pending_backup_phrase.is_some() {
        "keys-backup"
    } else {
        match form.mode {
            AuthFormMode::Entry => "entry",
            AuthFormMode::Signin => scan_phase.state_attr(),
            AuthFormMode::Unlock => "unlock",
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
                                        .inline_style("padding:10px 12px;border-radius:10px;background:rgba(239,68,68,0.14);color:#fca5a5;font-size:13px;")
                                        .text(err.clone());
                                }
                                if let Some(ref phrase) = form.pending_backup_phrase {
                                    b.h2(content)
                                        .inline_style("margin:0;font-size:18px;")
                                        .text("Save your recovery phrase");
                                    b.p(content)
                                        .class("settings-row-desc")
                                        .text("Write down these words in order. Anyone with this phrase controls your funds.");
                                    b.div(content)
                                        .class("status-banner")
                                        .attr("data-aeon-part", "onboard-recovery-phrase")
                                        .inline_style("font-family:monospace;padding:12px;border-radius:10px;line-height:1.5;")
                                        .text(phrase.clone());
                                    b.div(content)
                                        .class("actions")
                                        .inline_style("display:flex;flex-direction:column;gap:8px;")
                                        .children(|b, col| {
                                            let copy_id = b
                                                .button(col)
                                                .class("btn btn-secondary")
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
                                                .clickable()
                                                .text("I've saved it — continue")
                                                .finish();
                                            actions.on_click(confirm_id, TreeAction::ConfirmOnboardBackup);

                                            let defer_id = b
                                                .button(col)
                                                .class("btn btn-ghost")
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
                                            .text("Self-custodial BRC-100 wallet on Aeon Native.");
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
                                                    .inline_style("display:flex;flex-direction:row;flex-wrap:wrap;gap:10px;align-items:center;")
                                                    .children(|b, row| {
                                                        let phrase_id = b
                                                            .button(row)
                                                            .class("btn btn-ghost")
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
                                                    .inline_style("font-size:28px;font-weight:700;letter-spacing:0.12em;padding:12px 16px;border-radius:12px;background:rgba(255,255,255,0.06);text-align:center;")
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
                                                    .inline_style("display:flex;flex-direction:row;flex-wrap:wrap;gap:10px;align-items:center;")
                                                    .children(|b, row| {
                                                        let retry_id = b
                                                            .button(row)
                                                            .class("btn btn-primary")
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
                                                    .inline_style("padding:10px 12px;border-radius:10px;background:rgba(239,68,68,0.14);color:#fca5a5;font-size:13px;")
                                                    .text(message.clone());
                                                b.div(content)
                                                    .class("actions")
                                                    .inline_style("display:flex;flex-direction:row;flex-wrap:wrap;gap:10px;align-items:center;")
                                                    .children(|b, row| {
                                                        let retry_id = b
                                                            .button(row)
                                                            .class("btn btn-primary")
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
                                        b.h2(content)
                                            .inline_style("margin:0;font-size:18px;")
                                            .text("Unlock wallet");
                                        let pw_id = b
                                            .input(content)
                                            .class("field-input")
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

                                        b.div(content)
                                            .class("actions")
                                            .inline_style("display:flex;flex-direction:row;flex-wrap:wrap;gap:10px;align-items:center;")
                                            .children(|b, row| {
                                                let unlock_id = b
                                                    .button(row)
                                                    .class("btn btn-primary")
                                                    .clickable()
                                                    .text("Unlock")
                                                    .finish();
                                                actions.on_click(unlock_id, TreeAction::SubmitUnlock);

                                                let back_id = b
                                                    .button(row)
                                                    .class("btn btn-ghost")
                                                    .clickable()
                                                    .text("Restore another wallet")
                                                    .finish();
                                                actions.on_click(
                                                    back_id,
                                                    TreeAction::SetAuthMode(AuthFormMode::Phrase),
                                                );
                                            });
                                    }
                                    AuthFormMode::Create => {
                                        b.h2(content)
                                            .inline_style("margin:0;font-size:18px;")
                                            .text("Create new wallet");
                                        let handle_id = b
                                            .input(content)
                                            .class("field-input")
                                            .inline_style("width:100%;min-width:0;max-width:100%;box-sizing:border-box;")
                                            .attr("type", "text")
                                            .attr("placeholder", "Wallet name (e.g. alice)")
                                            .attr("aria-label", "Wallet name")
                                            .input_value(form.handle.clone())
                                            .listener("input")
                                            .finish();
                                        actions.on_input(handle_id, InputField::AuthHandle);

                                        let pw_id = b
                                            .input(content)
                                            .class("field-input")
                                            .inline_style("width:100%;min-width:0;max-width:100%;box-sizing:border-box;")
                                            .attr("type", "password")
                                            .attr("placeholder", "Password (min 8 chars)")
                                            .attr("aria-label", "Password")
                                            .input_value(form.password.clone())
                                            .listener("input")
                                            .listener("submit")
                                            .finish();
                                        actions.on_input(pw_id, InputField::AuthPassword);
                                        actions.on_submit(pw_id, TreeAction::SubmitCreate);

                                        b.div(content)
                                            .class("actions")
                                            .inline_style("display:flex;flex-direction:row;flex-wrap:wrap;gap:10px;align-items:center;")
                                            .children(|b, row| {
                                                let submit_id = b
                                                    .button(row)
                                                    .class("btn btn-primary")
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
                                        let handle_id = b
                                            .input(content)
                                            .class("field-input")
                                            .inline_style("width:100%;min-width:0;max-width:100%;box-sizing:border-box;")
                                            .attr("type", "text")
                                            .attr("placeholder", "Wallet name")
                                            .attr("aria-label", "Wallet name")
                                            .input_value(form.handle.clone())
                                            .listener("input")
                                            .finish();
                                        actions.on_input(handle_id, InputField::AuthHandle);

                                        let phrase_id = b
                                            .input(content)
                                            .class("field-input")
                                            .inline_style("width:100%;min-width:0;max-width:100%;box-sizing:border-box;")
                                            .attr("type", "text")
                                            .attr("placeholder", "12-word recovery phrase")
                                            .attr("aria-label", "Recovery phrase")
                                            .input_value(form.mnemonic.clone())
                                            .listener("input")
                                            .finish();
                                        actions.on_input(phrase_id, InputField::AuthMnemonic);

                                        let pw_id = b
                                            .input(content)
                                            .class("field-input")
                                            .inline_style("width:100%;min-width:0;max-width:100%;box-sizing:border-box;")
                                            .attr("type", "password")
                                            .attr("placeholder", "New local password")
                                            .attr("aria-label", "New local password")
                                            .input_value(form.password.clone())
                                            .listener("input")
                                            .listener("submit")
                                            .finish();
                                        actions.on_input(pw_id, InputField::AuthPassword);
                                        actions.on_submit(pw_id, TreeAction::SubmitRestore);

                                        b.div(content)
                                            .class("actions")
                                            .inline_style("display:flex;flex-direction:row;flex-wrap:wrap;gap:10px;align-items:center;")
                                            .children(|b, row| {
                                                let submit_id = b
                                                    .button(row)
                                                    .class("btn btn-primary")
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
