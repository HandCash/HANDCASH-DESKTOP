// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Pure `aeon-native` (`AeonTree` + `AeonTreeApp` + `run_tree_app`) UI layer —
//! zero Dioxus, zero `VirtualDom`, zero WebKitGTK.
//!
//! Architecture (`UI = f(statechart)`):
//! 1. Statecharts (`BootstrapMachine`, `AppMachine`) run inside [`MachineHost`]
//!    over `aeon_primitives::Actor` with no-op suppression.
//! 2. [`HandCashTreeApp`] implements [`aeon_native::AeonTreeApp`] and projects the
//!    active screen directly into [`aeon_native::AeonTree`] via [`aeon_native::TreeBuilder`].
//! 3. Background startup & service updates wake Winit directly via [`aeon_native::AeonWakeHandle`].

pub mod auth;
pub mod bootstrap;
pub mod dashboard;

use crate::css_scope::{PLATFORM, ROOT_CLASSES, SCOPED_SHEETS};
use crate::machines::{
    session_to_wallet_profile, AuthFormMode, DisplayCurrency, FiatCode, NavChild, NavSection,
    ToastNotice,
};
use crate::native_ui::auth::{project_auth, AuthFormState};
use crate::native_ui::bootstrap::{
    project_bootstrap, BootstrapEvent, BootstrapMachine, BootstrapState,
};
use crate::native_ui::dashboard::{project_dashboard, DashboardViewModel, SendDraft};
use crate::startup::StartupPhase;
use crate::state::{AppServices, FxRates, SessionSummary, WalletSnapshot};
use crate::theme::{
    cached_theme_override_css, read_resolved_theme, AppearancePreference, HANDCASH_AEON_CSS,
};
use aeon_native::{
    AeonTreeApp, EventResponse, ImageAttr, ImagePixels, Key, NativeEvent, NodeId, TreeAppContext,
    TreeBuilder,
};
use aeon_primitives::{Actor, Snapshot, Statechart};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

/// Pure Rust statechart host replacing `aeon_dioxus::use_aeon_machine`.
/// Reports whether a transition actually changed the snapshot so no-op events
/// never trigger tree rebuilds.
#[derive(Debug, Clone)]
pub struct MachineHost<M: Statechart> {
    actor: Actor<M>,
}

impl<M: Statechart> Default for MachineHost<M> {
    fn default() -> Self {
        Self::new(M::Input::default())
    }
}

impl<M: Statechart> MachineHost<M> {
    pub fn new(input: M::Input) -> Self {
        Self {
            actor: Actor::new(input),
        }
    }

    pub fn snapshot(&self) -> &Snapshot<M::State, M::Context> {
        self.actor.snapshot()
    }

    pub fn state(&self) -> &M::State {
        self.actor.state()
    }

    pub fn send(&mut self, event: M::Event) -> bool {
        let before = self.actor.snapshot().clone();
        let after = self.actor.send(event);
        *after != before
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputField {
    AuthHandle,
    AuthPassword,
    AuthMnemonic,
    SendRecipient,
    SendAmount,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeAction {
    RetryBootstrap,
    SetAuthMode(AuthFormMode),
    SubmitUnlock,
    SubmitCreate,
    SubmitRestore,
    SelectSection(NavSection),
    OpenChild(NavChild),
    CloseChild,
    ToggleCurrency,
    CycleAppearance,
    ReviewSend,
    LockWallet,
}

#[derive(Default)]
pub struct ActionRegistry {
    clicks: HashMap<NodeId, TreeAction>,
    inputs: HashMap<NodeId, InputField>,
    submits: HashMap<NodeId, TreeAction>,
}

impl ActionRegistry {
    pub fn clear(&mut self) {
        self.clicks.clear();
        self.inputs.clear();
        self.submits.clear();
    }

    pub fn on_click(&mut self, node: NodeId, action: TreeAction) {
        self.clicks.insert(node, action);
    }

    pub fn on_input(&mut self, node: NodeId, field: InputField) {
        self.inputs.insert(node, field);
    }

    pub fn on_submit(&mut self, node: NodeId, action: TreeAction) {
        self.submits.insert(node, action);
    }
}

fn brand_logo_image() -> Option<ImageAttr> {
    static PIXELS: OnceLock<Option<ImagePixels>> = OnceLock::new();
    let pixels = PIXELS
        .get_or_init(|| {
            let decoded = image::load_from_memory(include_bytes!(
                "../../assets/brand/handcash-logo-black-green.png"
            ))
            .ok()?
            .to_rgba8();
            let (w, h) = decoded.dimensions();
            ImagePixels::rgba8(w, h, decoded.into_raw()).ok()
        })
        .clone()?;
    Some(ImageAttr::new(pixels))
}

/// Pure-Rust `AeonTreeApp` hosting HandCash Desktop directly on `aeon-native`
/// (`AeonTree` -> Taffy -> Parley -> Vello, zero Dioxus / zero WebKitGTK).
pub struct HandCashTreeApp {
    startup_rx: Option<tokio::sync::watch::Receiver<StartupPhase>>,
    bootstrap: MachineHost<BootstrapMachine>,
    services: Option<Arc<AppServices>>,
    app_machine: MachineHost<handcash_machines::app::AppMachine>,
    session: Option<SessionSummary>,
    snap: WalletSnapshot,
    fx: FxRates,
    auth_form: AuthFormState,
    nav_section: NavSection,
    nav_child: Option<NavChild>,
    currency: DisplayCurrency,
    fiat_code: FiatCode,
    appearance: AppearancePreference,
    send_draft: SendDraft,
    toast: Option<ToastNotice>,
    actions: ActionRegistry,
}

impl HandCashTreeApp {
    /// Construct a pure-`AeonTree` app driven by the background startup channel.
    pub fn from_startup_rx(rx: tokio::sync::watch::Receiver<StartupPhase>) -> Self {
        let mut app = Self {
            startup_rx: Some(rx),
            bootstrap: MachineHost::default(),
            services: None,
            app_machine: MachineHost::default(),
            session: None,
            snap: WalletSnapshot::default(),
            fx: FxRates::default(),
            auth_form: AuthFormState::default(),
            nav_section: NavSection::Activity,
            nav_child: None,
            currency: DisplayCurrency::Usd,
            fiat_code: FiatCode::Usd,
            appearance: AppearancePreference::System,
            send_draft: SendDraft::default(),
            toast: None,
            actions: ActionRegistry::default(),
        };
        app.sync_from_startup_rx();
        app
    }

    /// Construct a pure-`AeonTree` app directly with initialized [`AppServices`].
    pub fn with_services(services: Arc<AppServices>) -> Self {
        let (_, rx) = tokio::sync::watch::channel(StartupPhase::Ready(services));
        Self::from_startup_rx(rx)
    }

    pub fn bootstrap_state(&self) -> BootstrapState {
        *self.bootstrap.state()
    }

    pub fn app_state(&self) -> handcash_machines::app::AppState {
        *self.app_machine.state()
    }

    pub fn nav_section(&self) -> NavSection {
        self.nav_section
    }

    fn attach_services(&mut self, services: Arc<AppServices>) {
        let has_vault = services.load_vault_record().is_some();
        let existing_session = services
            .current_session_summary()
            .or_else(|| services.try_auto_unlock().and_then(Result::ok));
        let snap = services.read_snapshot();
        let fx = services.current_fx_rates();
        let fiat_code = services.load_fiat_currency();
        let appearance = services.load_appearance();

        self.app_machine.send(handcash_machines::app::AppEvent::Bridge {
            online: snap.bridge_online,
        });
        if let Some(err) = services.vault_open_error() {
            self.app_machine
                .send(handcash_machines::app::AppEvent::Fail { error: err });
        } else {
            let orphaned_toolbox = !has_vault && services.has_orphaned_wallet_data();
            self.app_machine
                .send(handcash_machines::app::AppEvent::Bootstrapped {
                    has_vault,
                    version: env!("CARGO_PKG_VERSION").to_string(),
                    orphaned_toolbox,
                });
            if let Some(ref summary) = existing_session {
                self.app_machine
                    .send(handcash_machines::app::AppEvent::Unlocked {
                        profile: session_to_wallet_profile(summary),
                        balance_sats: snap.balance.displayed_sats,
                    });
            }
        }

        self.auth_form = AuthFormState::new(has_vault);
        self.session = existing_session;
        self.snap = snap;
        self.fx = fx;
        self.fiat_code = fiat_code;
        self.appearance = appearance;
        self.services = Some(services);
    }

    fn sync_from_startup_rx(&mut self) -> bool {
        let Some(phase) = self.startup_rx.as_ref().map(|rx| rx.borrow().clone()) else {
            return false;
        };
        match phase {
            StartupPhase::Loading { label, step, total } => {
                self.bootstrap.send(BootstrapEvent::Progress {
                    label: label.to_string(),
                    step,
                    total,
                })
            }
            StartupPhase::Failed(err) => self.bootstrap.send(BootstrapEvent::Failed(err)),
            StartupPhase::Ready(services) => {
                let changed = self.bootstrap.send(BootstrapEvent::Ready);
                if self.services.is_none() {
                    self.attach_services(services);
                    return true;
                }
                changed
            }
        }
    }

    fn apply_action(&mut self, action: TreeAction) -> bool {
        match action {
            TreeAction::RetryBootstrap => self.bootstrap.send(BootstrapEvent::Retry),
            TreeAction::SetAuthMode(mode) => {
                if self.auth_form.mode != mode || self.auth_form.error.is_some() {
                    self.auth_form.mode = mode;
                    self.auth_form.error = None;
                    true
                } else {
                    false
                }
            }
            TreeAction::SubmitUnlock => {
                let Some(ref svc) = self.services else {
                    return false;
                };
                match svc.unlock_with_password(&self.auth_form.password) {
                    Ok(summary) => {
                        self.auth_form.password.clear();
                        self.auth_form.error = None;
                        self.snap = svc.read_snapshot();
                        self.app_machine
                            .send(handcash_machines::app::AppEvent::Unlocked {
                                profile: session_to_wallet_profile(&summary),
                                balance_sats: self.snap.balance.displayed_sats,
                            });
                        self.session = Some(summary);
                        true
                    }
                    Err(err) => {
                        self.auth_form.error = Some(err);
                        true
                    }
                }
            }
            TreeAction::SubmitCreate => {
                let Some(ref svc) = self.services else {
                    return false;
                };
                let handle = if self.auth_form.handle.trim().is_empty() {
                    "wallet".to_string()
                } else {
                    self.auth_form.handle.trim().to_string()
                };
                match svc.create_vault(&handle, &self.auth_form.password, "main") {
                    Ok((summary, _phrase)) => {
                        self.auth_form.password.clear();
                        self.auth_form.error = None;
                        self.snap = svc.read_snapshot();
                        self.app_machine
                            .send(handcash_machines::app::AppEvent::Unlocked {
                                profile: session_to_wallet_profile(&summary),
                                balance_sats: self.snap.balance.displayed_sats,
                            });
                        self.session = Some(summary);
                        true
                    }
                    Err(err) => {
                        self.auth_form.error = Some(err);
                        true
                    }
                }
            }
            TreeAction::SubmitRestore => {
                let Some(ref svc) = self.services else {
                    return false;
                };
                let handle = if self.auth_form.handle.trim().is_empty() {
                    "wallet".to_string()
                } else {
                    self.auth_form.handle.trim().to_string()
                };
                match svc.restore_vault(
                    &handle,
                    &self.auth_form.mnemonic,
                    "",
                    &self.auth_form.password,
                    "main",
                    handcash_primitives::keys::MnemonicScheme::Brc157,
                ) {
                    Ok(summary) => {
                        self.auth_form.password.clear();
                        self.auth_form.mnemonic.clear();
                        self.auth_form.error = None;
                        self.snap = svc.read_snapshot();
                        self.app_machine
                            .send(handcash_machines::app::AppEvent::Unlocked {
                                profile: session_to_wallet_profile(&summary),
                                balance_sats: self.snap.balance.displayed_sats,
                            });
                        self.session = Some(summary);
                        true
                    }
                    Err(err) => {
                        self.auth_form.error = Some(err);
                        true
                    }
                }
            }
            TreeAction::SelectSection(sec) => {
                if self.nav_section != sec || self.nav_child.is_some() {
                    self.nav_section = sec;
                    self.nav_child = None;
                    true
                } else {
                    false
                }
            }
            TreeAction::OpenChild(child) => {
                self.nav_child = Some(child);
                true
            }
            TreeAction::CloseChild => {
                if self.nav_child.is_some() {
                    self.nav_child = None;
                    true
                } else {
                    false
                }
            }
            TreeAction::ToggleCurrency => {
                self.currency = match self.currency {
                    DisplayCurrency::Usd => DisplayCurrency::Bsv,
                    DisplayCurrency::Bsv => DisplayCurrency::Usd,
                };
                true
            }
            TreeAction::CycleAppearance => {
                self.appearance = match self.appearance {
                    AppearancePreference::System => AppearancePreference::Dark,
                    AppearancePreference::Dark => AppearancePreference::Light,
                    AppearancePreference::Light => AppearancePreference::System,
                };
                if let Some(ref svc) = self.services {
                    svc.save_appearance(self.appearance);
                }
                true
            }
            TreeAction::ReviewSend => {
                let to = self.send_draft.recipient.trim();
                let amt = self.send_draft.amount_sats.trim().parse::<u64>().ok();
                self.send_draft.status = match (to.is_empty(), amt) {
                    (true, _) => Some("Enter a recipient first.".to_string()),
                    (false, None | Some(0)) => Some("Enter a valid satoshi amount.".to_string()),
                    (false, Some(sats)) => Some(format!(
                        "Ready to send {sats} sats to {to} (signing remains gated)."
                    )),
                };
                true
            }
            TreeAction::LockWallet => {
                if let Some(ref svc) = self.services {
                    svc.lock();
                }
                self.session = None;
                self.nav_child = None;
                self.auth_form = AuthFormState::new(true);
                self.app_machine
                    .send(handcash_machines::app::AppEvent::Lock);
                true
            }
        }
    }
}

impl AeonTreeApp for HandCashTreeApp {
    fn init(&mut self, ctx: &mut TreeAppContext<'_>) {
        if let Some(mut rx) = self.startup_rx.clone() {
            let wake = ctx.wake_handle();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    while rx.changed().await.is_ok() {
                        wake.wake();
                        if matches!(
                            *rx.borrow(),
                            StartupPhase::Ready(_) | StartupPhase::Failed(_)
                        ) {
                            break;
                        }
                    }
                });
            }
        }
    }

    fn view(&mut self, builder: &mut TreeBuilder<'_>, root: NodeId) {
        self.actions.clear();
        let resolved = read_resolved_theme();
        let theme_override = cached_theme_override_css(&resolved);
        builder.style_sheet(root, HANDCASH_AEON_CSS.as_str());
        builder.style_sheet(root, SCOPED_SHEETS.as_str());
        builder.style_sheet(root, theme_override.as_ref());

        let logo = brand_logo_image();
        let bootstrap_snap = self.bootstrap.snapshot().clone();

        builder
            .div(root)
            .class(ROOT_CLASSES)
            .flag("data-hc")
            .attr("data-aeon-theme", "handcash")
            .attr("data-aeon-mode", resolved.mode.as_str())
            .attr("data-aeon-platform", PLATFORM)
            .children(|b, hc_root| match bootstrap_snap.value {
                BootstrapState::Loading | BootstrapState::Failed => {
                    project_bootstrap(b, hc_root, &bootstrap_snap, logo, &mut self.actions);
                }
                BootstrapState::Ready => {
                    if let (Some(ref svc), Some(ref profile)) = (&self.services, &self.session) {
                        project_dashboard(
                            b,
                            hc_root,
                            DashboardViewModel {
                                services: svc,
                                profile,
                                snap: &self.snap,
                                fx: &self.fx,
                                nav_section: self.nav_section,
                                nav_child: &self.nav_child,
                                currency: self.currency,
                                fiat_code: self.fiat_code,
                                appearance: self.appearance,
                                send_draft: &self.send_draft,
                                toast: &self.toast,
                                logo,
                            },
                            &mut self.actions,
                        );
                    } else {
                        let has_vault = self
                            .services
                            .as_ref()
                            .is_some_and(|s| s.load_vault_record().is_some());
                        project_auth(
                            b,
                            hc_root,
                            &self.auth_form,
                            has_vault,
                            logo,
                            &mut self.actions,
                        );
                    }
                }
            });
    }

    fn on_event(&mut self, event: NativeEvent, _ctx: &mut TreeAppContext<'_>) -> EventResponse {
        match event {
            NativeEvent::Wake => {
                if self.sync_from_startup_rx() {
                    EventResponse::rebuild()
                } else {
                    EventResponse::ignored()
                }
            }
            NativeEvent::Click {
                target, ancestors, ..
            } => {
                let hit = std::iter::once(target)
                    .chain(ancestors)
                    .find_map(|id| self.actions.clicks.get(&id).cloned());
                if let Some(action) = hit {
                    if self.apply_action(action) {
                        return EventResponse::rebuild();
                    }
                }
                EventResponse::ignored()
            }
            NativeEvent::Input { target, value } => {
                if let Some(field) = self.actions.inputs.get(&target).copied() {
                    match field {
                        InputField::AuthHandle => self.auth_form.handle = value,
                        InputField::AuthPassword => self.auth_form.password = value,
                        InputField::AuthMnemonic => self.auth_form.mnemonic = value,
                        InputField::SendRecipient => self.send_draft.recipient = value,
                        InputField::SendAmount => self.send_draft.amount_sats = value,
                    }
                }
                EventResponse::ignored()
            }
            NativeEvent::Submit { target, .. } => {
                if let Some(action) = self.actions.submits.get(&target).cloned() {
                    if self.apply_action(action) {
                        return EventResponse::rebuild();
                    }
                }
                EventResponse::ignored()
            }
            NativeEvent::KeyDown { key, .. } if key == Key::Escape => {
                if self.nav_child.is_some() {
                    self.nav_child = None;
                    return EventResponse::rebuild().with_prevent_default();
                }
                EventResponse::ignored()
            }
            _ => EventResponse::ignored(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aeon_native::AeonTreeHost;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("hc-tree-ui-{tag}-{nanos}"))
    }

    fn find_button_by_text(host: &AeonTreeHost<HandCashTreeApp>, label: &str) -> NodeId {
        host.session
            .tree
            .nodes
            .iter()
            .flatten()
            .find(|n| {
                matches!(&n.kind, aeon_native::NodeKind::Element { tag } if tag == "button")
                    && n.children.iter().any(|&cid| {
                        host.session.tree.get(cid).is_some_and(|c| {
                            matches!(&c.kind, aeon_native::NodeKind::Text { content } if content == label)
                        })
                    })
            })
            .map(|n| n.id)
            .unwrap_or_else(|| panic!("button `{label}` not found in AeonTree"))
    }

    fn find_input_by_label(host: &AeonTreeHost<HandCashTreeApp>, aria_label: &str) -> NodeId {
        host.session
            .tree
            .nodes
            .iter()
            .flatten()
            .find(|n| n.attr("aria-label") == Some(aria_label))
            .map(|n| n.id)
            .unwrap_or_else(|| panic!("input `{aria_label}` not found in AeonTree"))
    }

    fn tree_contains_text(host: &AeonTreeHost<HandCashTreeApp>, needle: &str) -> bool {
        host.session.tree.nodes.iter().flatten().any(|n| {
            matches!(&n.kind, aeon_native::NodeKind::Text { content } if content.contains(needle))
        })
    }

    fn click_node(host: &mut AeonTreeHost<HandCashTreeApp>, id: NodeId) {
        let rect = host
            .session
            .layout
            .nodes
            .get(&id)
            .unwrap_or_else(|| panic!("node {id:?} missing from computed layout"))
            .abs_rect;
        let cx = rect.x + rect.width * 0.5;
        let cy = rect.y + rect.height * 0.5;
        assert!(rect.width > 0.0 && rect.height > 0.0, "node {id:?} has zero layout rect {rect:?}");
        host.click(cx, cy);
    }

    fn type_into(host: &mut AeonTreeHost<HandCashTreeApp>, id: NodeId, text: &str) {
        click_node(host, id);
        for ch in text.chars() {
            let s = ch.to_string();
            host.key_down(
                Key::Character(s.clone()),
                aeon_native::Code::Unidentified,
                Some(&s),
                false,
            );
        }
    }

    #[test]
    fn bootstrap_machine_projects_loading_error_and_ready_without_virtual_dom() {
        let (tx, rx) = tokio::sync::watch::channel(StartupPhase::Loading {
            label: "Opening wallet storage…",
            step: 1,
            total: 3,
        });
        let mut host = AeonTreeHost::new(HandCashTreeApp::from_startup_rx(rx), 1120.0, 760.0);
        assert_eq!(host.app.bootstrap_state(), BootstrapState::Loading);
        assert!(tree_contains_text(&host, "Opening wallet storage…"));

        tx.send(StartupPhase::Failed("disk full".into())).unwrap();
        host.wake();
        assert_eq!(host.app.bootstrap_state(), BootstrapState::Failed);
        assert!(tree_contains_text(&host, "disk full"));

        let retry = find_button_by_text(&host, "Retry");
        click_node(&mut host, retry);
        assert_eq!(host.app.bootstrap_state(), BootstrapState::Loading);
    }

    #[test]
    fn pure_aeon_tree_create_dashboard_tabs_lock_and_masked_unlock() {
        let dir = temp_dir("e2e");
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let mut host = AeonTreeHost::new(HandCashTreeApp::with_services(svc), 1120.0, 760.0);

        assert!(tree_contains_text(&host, "Create new wallet"));
        let create_btn = find_button_by_text(&host, "Create new wallet");
        click_node(&mut host, create_btn);

        let handle_in = find_input_by_label(&host, "Wallet name");
        let pw_in = find_input_by_label(&host, "Password");
        assert_eq!(host.session.tree.get(pw_in).unwrap().attr("type"), Some("password"));
        type_into(&mut host, handle_in, "alice");
        type_into(&mut host, pw_in, "supersecret123");
        let submit = find_button_by_text(&host, "Create wallet");
        click_node(&mut host, submit);

        assert!(tree_contains_text(&host, "Your activity"));
        assert!(tree_contains_text(&host, "Bitcoin SV"));

        for (sec, expected) in [
            (NavSection::Apps, "Connected apps"),
            (NavSection::Collectables, "Collectables (0)"),
            (NavSection::Friends, "Friends"),
            (NavSection::Identity, "Handle: alice"),
            (NavSection::Settings, "Settings"),
            (NavSection::Activity, "Your activity"),
        ] {
            let tab = find_button_by_text(&host, sec.label());
            click_node(&mut host, tab);
            assert_eq!(host.app.nav_section(), sec);
            assert!(tree_contains_text(&host, expected), "missing `{expected}` on {sec:?}");
        }

        let recv = find_button_by_text(&host, "RECEIVE");
        click_node(&mut host, recv);
        assert!(tree_contains_text(&host, "Address:"));
        host.key_down(Key::Escape, aeon_native::Code::Escape, None, false);
        assert!(tree_contains_text(&host, "Your activity"));

        let lock = find_button_by_text(&host, "Lock");
        click_node(&mut host, lock);
        assert!(tree_contains_text(&host, "Unlock wallet"));
        let unlock_pw = find_input_by_label(&host, "Wallet password");
        assert_eq!(host.session.tree.get(unlock_pw).unwrap().attr("type"), Some("password"));
        type_into(&mut host, unlock_pw, "supersecret123");
        let unlock_btn = find_button_by_text(&host, "Unlock");
        click_node(&mut host, unlock_btn);
        assert!(tree_contains_text(&host, "Your activity"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
