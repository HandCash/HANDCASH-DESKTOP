// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pure `aeon-native` (`AeonTree`) projection of HandCash Auth & Onboarding screens
//! (Entry, Unlock with masked password input, Create wallet, Restore wallet).

use crate::machines::AuthFormMode;
use crate::native_ui::bootstrap::project_brand_header;
use crate::native_ui::{ActionRegistry, InputField, TreeAction};
use aeon_native::{ImageAttr, NodeId, TreeBuilder};

#[derive(Debug, Clone)]
pub struct AuthFormState {
    pub mode: AuthFormMode,
    pub handle: String,
    pub password: String,
    pub mnemonic: String,
    pub error: Option<String>,
}

impl Default for AuthFormState {
    fn default() -> Self {
        Self {
            mode: AuthFormMode::Entry,
            handle: String::new(),
            password: String::new(),
            mnemonic: String::new(),
            error: None,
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
    logo: Option<ImageAttr>,
    actions: &mut ActionRegistry,
) {
    let state_attr = match form.mode {
        AuthFormMode::Entry | AuthFormMode::Signin => "entry",
        AuthFormMode::Unlock => "unlock",
        AuthFormMode::Create => "create",
        AuthFormMode::Phrase | AuthFormMode::Shares | AuthFormMode::Key => "restore",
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
                            .inline_style("display:flex;flex-direction:column;gap:16px;width:352px;max-width:100%;")
                            .children(|b, content| {
                                project_brand_header(b, content, logo);
                                if let Some(ref err) = form.error {
                                    b.div(content)
                                        .class("auth-error")
                                        .role("alert")
                                        .inline_style("padding:10px 12px;border-radius:10px;background:rgba(239,68,68,0.14);color:#fca5a5;font-size:13px;")
                                        .text(err.clone());
                                }
                                match form.mode {
                                    AuthFormMode::Entry | AuthFormMode::Signin => {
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
                                        let sign_in_id = b
                                            .button(content)
                                            .class("btn btn-ghost")
                                            .clickable()
                                            .text("Sign in")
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
                                    AuthFormMode::Unlock => {
                                        b.h2(content)
                                            .inline_style("margin:0;font-size:18px;")
                                            .text("Unlock wallet");
                                        let pw_id = b
                                            .input(content)
                                            .class("field-input")
                                            .attr("type", "password")
                                            .attr("placeholder", "Wallet password")
                                            .attr("aria-label", "Wallet password")
                                            .input_value(form.password.clone())
                                            .listener("input")
                                            .listener("submit")
                                            .finish();
                                        actions.on_input(pw_id, InputField::AuthPassword);
                                        actions.on_submit(pw_id, TreeAction::SubmitUnlock);

                                        let unlock_id = b
                                            .button(content)
                                            .class("btn btn-primary")
                                            .clickable()
                                            .text("Unlock")
                                            .finish();
                                        actions.on_click(unlock_id, TreeAction::SubmitUnlock);

                                        let back_id = b
                                            .button(content)
                                            .class("btn btn-ghost")
                                            .clickable()
                                            .text("Restore another wallet")
                                            .finish();
                                        actions.on_click(
                                            back_id,
                                            TreeAction::SetAuthMode(AuthFormMode::Phrase),
                                        );
                                    }
                                    AuthFormMode::Create => {
                                        b.h2(content)
                                            .inline_style("margin:0;font-size:18px;")
                                            .text("Create new wallet");
                                        let handle_id = b
                                            .input(content)
                                            .class("field-input")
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
                                            .attr("type", "password")
                                            .attr("placeholder", "Password (min 8 chars)")
                                            .attr("aria-label", "Password")
                                            .input_value(form.password.clone())
                                            .listener("input")
                                            .listener("submit")
                                            .finish();
                                        actions.on_input(pw_id, InputField::AuthPassword);
                                        actions.on_submit(pw_id, TreeAction::SubmitCreate);

                                        let submit_id = b
                                            .button(content)
                                            .class("btn btn-primary")
                                            .clickable()
                                            .text("Create wallet")
                                            .finish();
                                        actions.on_click(submit_id, TreeAction::SubmitCreate);

                                        let back_id = b
                                            .button(content)
                                            .class("btn btn-ghost")
                                            .clickable()
                                            .text("Back")
                                            .finish();
                                        actions.on_click(
                                            back_id,
                                            TreeAction::SetAuthMode(AuthFormMode::Entry),
                                        );
                                    }
                                    AuthFormMode::Phrase | AuthFormMode::Shares | AuthFormMode::Key => {
                                        b.h2(content)
                                            .inline_style("margin:0;font-size:18px;")
                                            .text("Restore wallet");
                                        let handle_id = b
                                            .input(content)
                                            .class("field-input")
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
                                            .attr("type", "password")
                                            .attr("placeholder", "New local password")
                                            .attr("aria-label", "New local password")
                                            .input_value(form.password.clone())
                                            .listener("input")
                                            .listener("submit")
                                            .finish();
                                        actions.on_input(pw_id, InputField::AuthPassword);
                                        actions.on_submit(pw_id, TreeAction::SubmitRestore);

                                        let submit_id = b
                                            .button(content)
                                            .class("btn btn-primary")
                                            .clickable()
                                            .text("Restore wallet")
                                            .finish();
                                        actions.on_click(submit_id, TreeAction::SubmitRestore);

                                        let back_id = b
                                            .button(content)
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
                                    }
                                }
                            });
                    });
            });
        });
}
