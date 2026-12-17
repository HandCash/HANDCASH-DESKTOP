// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Process-isolated embedded webview session manager for `AppBrowserPanel`.
//!
//! Spawns and communicates with the `handcash-webview` helper binary over
//! newline-delimited JSON on stdin/stdout so `handcash-aeon` remains 100%
//! pure Rust with zero WebKitGTK linkage and crash-isolated web content.

use handcash_primitives::keys::SecretKeyBytes;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

/// Durable preference key for opening apps and web links in the isolated `handcash-webview`.
pub const IN_APP_BROWSER_PREF_KEY: &str = "handcash.browser.inApp";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmbeddedWebviewMode {
    External,
    InApp,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EmbeddedWebviewStatus {
    Idle,
    Launching,
    Loading,
    Ready,
    Failed(String),
    Closed,
}

impl EmbeddedWebviewStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Launching => "launching",
            Self::Loading => "loading",
            Self::Ready => "ready",
            Self::Failed(_) => "failed",
            Self::Closed => "closed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmbeddedWebviewSnapshot {
    pub origin: String,
    pub url: String,
    pub title: String,
    pub status: EmbeddedWebviewStatus,
    pub solana_enabled: bool,
    pub active: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum WebviewCommand {
    Navigate { url: String },
    Back,
    Forward,
    Reload,
    Stop,
    Focus,
    Close,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum HelperEvent {
    Ready { url: String },
    Loading { url: String },
    Loaded { url: String },
    Navigated { url: String },
    TitleChanged { title: String },
    Closed,
    Error { message: String },
}

struct ActiveSession {
    child: Child,
    stdin: ChildStdin,
    snapshot: EmbeddedWebviewSnapshot,
}

pub struct EmbeddedWebviewManager {
    bridge_token: String,
    sessions: Arc<Mutex<HashMap<String, ActiveSession>>>,
    rev_tx: watch::Sender<u64>,
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn helper_binary_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "handcash-webview.exe"
    } else {
        "handcash-webview"
    }
}

/// Locate the process-isolated `handcash-webview` helper binary.
pub fn resolve_helper_binary() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("HANDCASH_WEBVIEW_BIN") {
        let p = PathBuf::from(explicit.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    let bin = helper_binary_name();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(bin);
            if sibling.is_file() {
                return Some(sibling);
            }
            // Dev builds: sibling target profiles
            if let Some(target_dir) = dir.parent() {
                for profile in ["debug", "local-install", "release"] {
                    let cand = target_dir.join(profile).join(bin);
                    if cand.is_file() {
                        return Some(cand);
                    }
                }
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        for rel in [
            format!("native-desktop/target/local-install/{bin}"),
            format!("native-desktop/target/release/{bin}"),
            format!("native-desktop/target/debug/{bin}"),
            format!("target/local-install/{bin}"),
            format!("target/release/{bin}"),
            format!("target/debug/{bin}"),
        ] {
            let cand = cwd.join(rel);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

pub fn is_embedded_webview_available() -> bool {
    resolve_helper_binary().is_some()
}

pub fn is_allowed_embedded_url(raw: &str) -> bool {
    handcash_shell::bridge_protocol::is_allowed_https_or_loopback_url(raw)
}

pub fn is_allowed_bridge_url(raw: &str) -> bool {
    handcash_shell::bridge_protocol::is_strict_loopback_http_url(raw)
}

/// Normalize a web URL via the canonical `appBrowser` statechart rule into `(safe_url, origin, host)`.
pub fn origin_and_host_for_url(raw: &str) -> Option<(String, String, String)> {
    match handcash_machines::app_browser::decide_app_browser_target(raw) {
        handcash_machines::app_browser::AppBrowserTarget::Open { url, host } => {
            let origin = url
                .split_once("://")
                .map(|(scheme, _)| format!("{scheme}://{host}"))
                .unwrap_or_else(|| format!("https://{host}"));
            Some((url, origin, host))
        }
        handcash_machines::app_browser::AppBrowserTarget::Refuse { .. } => None,
    }
}

pub fn is_in_app_browser_enabled(services: &crate::state::AppServices) -> bool {
    services.lab_enabled(crate::state::LabFeature::InAppBrowser)
        && services.durable.get(IN_APP_BROWSER_PREF_KEY).as_deref() == Some("1")
}

pub fn set_in_app_browser_enabled(services: &crate::state::AppServices, enabled: bool) {
    let _ = services.durable.set(
        IN_APP_BROWSER_PREF_KEY,
        if enabled { "1" } else { "0" },
        false,
    );
    services.bump_patch();
}

pub fn preferred_browser_mode(services: &crate::state::AppServices) -> EmbeddedWebviewMode {
    if is_in_app_browser_enabled(services) && is_embedded_webview_available() {
        EmbeddedWebviewMode::InApp
    } else {
        EmbeddedWebviewMode::External
    }
}

/// Open a web URL using the user's preferred browser surface (`InApp` or `External`).
pub fn open_preferred_url(
    services: &crate::state::AppServices,
    url: &str,
    title: Option<&str>,
) -> Result<EmbeddedWebviewMode, String> {
    let trimmed = url.trim();
    if preferred_browser_mode(services) == EmbeddedWebviewMode::InApp
        && is_allowed_embedded_url(trimmed)
    {
        let (safe_url, origin, host) = origin_and_host_for_url(trimmed)
            .unwrap_or_else(|| (trimmed.to_string(), trimmed.to_string(), trimmed.to_string()));
        let label = title
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&host);
        let bridge_url = services.local_bridge_http_url();
        let solana = crate::solana::is_enabled(services);
        services
            .webview
            .open(&origin, label, &safe_url, &bridge_url, solana)?;
        return Ok(EmbeddedWebviewMode::InApp);
    }
    crate::state::open_external_url(trimmed)?;
    Ok(EmbeddedWebviewMode::External)
}

impl EmbeddedWebviewManager {
    pub fn new() -> Self {
        let token = encode_hex(SecretKeyBytes::random().as_bytes());
        let (rev_tx, _) = watch::channel(0u64);
        Self {
            bridge_token: token,
            sessions: Arc::new(Mutex::new(HashMap::new())),
            rev_tx,
        }
    }

    pub fn bridge_token(&self) -> &str {
        &self.bridge_token
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.rev_tx.subscribe()
    }

    fn bump_rev(rev_tx: &watch::Sender<u64>) {
        let next = rev_tx.borrow().wrapping_add(1);
        let _ = rev_tx.send(next);
    }

    pub fn snapshot(&self, origin: &str) -> Option<EmbeddedWebviewSnapshot> {
        let guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        guard.get(origin).map(|s| s.snapshot.clone())
    }

    pub fn active_sessions(&self) -> Vec<EmbeddedWebviewSnapshot> {
        let guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<EmbeddedWebviewSnapshot> = guard
            .values()
            .filter(|s| s.snapshot.active)
            .map(|s| s.snapshot.clone())
            .collect();
        out.sort_by(|a, b| a.origin.cmp(&b.origin));
        out
    }

    pub fn active_session_count(&self) -> usize {
        let guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        guard.values().filter(|s| s.snapshot.active).count()
    }

    pub fn open(
        &self,
        origin: &str,
        title: &str,
        url: &str,
        bridge_url: &str,
        solana_enabled: bool,
    ) -> Result<(), String> {
        let trimmed_url = url.trim();
        if !is_allowed_embedded_url(trimmed_url) {
            return Err("Only https:// or localhost URLs may be opened in-app.".into());
        }
        let trimmed_bridge = bridge_url.trim();
        if !is_allowed_bridge_url(trimmed_bridge) {
            return Err("Embedded webview bridge URL must be a loopback address.".into());
        }

        // Reuse an existing active session for this origin if it is still running
        // with the same Solana Lab state.
        {
            let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = guard.get_mut(origin) {
                let alive = existing.child.try_wait().ok().flatten().is_none();
                if alive && existing.snapshot.solana_enabled == solana_enabled {
                    let _ = write_cmd(&mut existing.stdin, &WebviewCommand::Navigate { url: trimmed_url.to_string() });
                    let _ = write_cmd(&mut existing.stdin, &WebviewCommand::Focus);
                    existing.snapshot.url = trimmed_url.to_string();
                    existing.snapshot.status = EmbeddedWebviewStatus::Loading;
                    existing.snapshot.active = true;
                    Self::bump_rev(&self.rev_tx);
                    return Ok(());
                }
                if alive {
                    let _ = write_cmd(&mut existing.stdin, &WebviewCommand::Close);
                    let _ = existing.child.kill();
                }
                let _ = existing.child.wait();
                guard.remove(origin);
            }
        }

        let helper = resolve_helper_binary().ok_or_else(|| {
            "Embedded webview helper (handcash-webview) is not installed alongside HandCash.".to_string()
        })?;

        let mut child = Command::new(&helper)
            .env("HANDCASH_WEBVIEW_URL", trimmed_url)
            .env("HANDCASH_WEBVIEW_TITLE", title)
            .env("HANDCASH_WEBVIEW_BRIDGE_URL", trimmed_bridge)
            .env("HANDCASH_WEBVIEW_TOKEN", &self.bridge_token)
            .env(
                "HANDCASH_WEBVIEW_SOLANA_ENABLED",
                if solana_enabled { "1" } else { "0" },
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Failed to start embedded webview: {e}"))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "Failed to open embedded webview command pipe.".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "Failed to open embedded webview event pipe.".to_string())?;

        let snapshot = EmbeddedWebviewSnapshot {
            origin: origin.to_string(),
            url: trimmed_url.to_string(),
            title: title.to_string(),
            status: EmbeddedWebviewStatus::Launching,
            solana_enabled,
            active: true,
        };

        {
            let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            guard.insert(
                origin.to_string(),
                ActiveSession {
                    child,
                    stdin,
                    snapshot,
                },
            );
        }
        Self::bump_rev(&self.rev_tx);

        let sessions_ref = Arc::clone(&self.sessions);
        let rev_tx = self.rev_tx.clone();
        let origin_key = origin.to_string();
        std::thread::Builder::new()
            .name(format!("webview-events-{origin_key}"))
            .spawn(move || {
                let reader = BufReader::new(stdout);
                for line in reader.lines().map_while(Result::ok) {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if let Ok(ev) = serde_json::from_str::<HelperEvent>(trimmed) {
                        let mut guard = sessions_ref.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(sess) = guard.get_mut(&origin_key) {
                            apply_helper_event(&mut sess.snapshot, ev);
                        }
                        drop(guard);
                        Self::bump_rev(&rev_tx);
                    }
                }
                let mut guard = sessions_ref.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(sess) = guard.get_mut(&origin_key) {
                    let _ = sess.child.try_wait();
                    sess.snapshot.active = false;
                    if !matches!(sess.snapshot.status, EmbeddedWebviewStatus::Failed(_)) {
                        sess.snapshot.status = EmbeddedWebviewStatus::Closed;
                    }
                }
                drop(guard);
                Self::bump_rev(&rev_tx);
            })
            .ok();

        Ok(())
    }

    pub fn send_command(&self, origin: &str, cmd: WebviewCommand) -> Result<(), String> {
        if let WebviewCommand::Navigate { ref url } = cmd {
            if !is_allowed_embedded_url(url) {
                return Err("Only https:// or localhost URLs may be opened in-app.".into());
            }
        }
        let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let Some(sess) = guard.get_mut(origin) else {
            return Err("No active in-app webview for this tab.".into());
        };
        if sess.child.try_wait().ok().flatten().is_some() {
            sess.snapshot.active = false;
            sess.snapshot.status = EmbeddedWebviewStatus::Closed;
            Self::bump_rev(&self.rev_tx);
            return Err("In-app webview has closed.".into());
        }
        write_cmd(&mut sess.stdin, &cmd)?;
        if matches!(cmd, WebviewCommand::Close) {
            sess.snapshot.active = false;
            sess.snapshot.status = EmbeddedWebviewStatus::Closed;
            Self::bump_rev(&self.rev_tx);
        }
        Ok(())
    }

    pub fn close(&self, origin: &str) {
        let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut sess) = guard.remove(origin) {
            let _ = write_cmd(&mut sess.stdin, &WebviewCommand::Close);
            let _ = sess.child.kill();
            let _ = sess.child.wait();
        }
        drop(guard);
        Self::bump_rev(&self.rev_tx);
    }

    pub fn close_all(&self) {
        let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        for (_, mut sess) in guard.drain() {
            let _ = write_cmd(&mut sess.stdin, &WebviewCommand::Close);
            let _ = sess.child.kill();
            let _ = sess.child.wait();
        }
        drop(guard);
        Self::bump_rev(&self.rev_tx);
    }
}

impl Default for EmbeddedWebviewManager {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for EmbeddedWebviewManager {
    fn drop(&mut self) {
        self.close_all();
    }
}

fn write_cmd(stdin: &mut ChildStdin, cmd: &WebviewCommand) -> Result<(), String> {
    let line = serde_json::to_string(cmd).map_err(|e| format!("Serialize webview command: {e}"))?;
    writeln!(stdin, "{line}").map_err(|e| format!("Send webview command: {e}"))?;
    stdin.flush().map_err(|e| format!("Flush webview command: {e}"))
}

fn apply_helper_event(snap: &mut EmbeddedWebviewSnapshot, ev: HelperEvent) {
    match ev {
        HelperEvent::Ready { url } => {
            snap.url = url;
            snap.status = EmbeddedWebviewStatus::Ready;
            snap.active = true;
        }
        HelperEvent::Loading { url } => {
            snap.url = url;
            snap.status = EmbeddedWebviewStatus::Loading;
            snap.active = true;
        }
        HelperEvent::Loaded { url } => {
            snap.url = url;
            snap.status = EmbeddedWebviewStatus::Ready;
            snap.active = true;
        }
        HelperEvent::Navigated { url } => {
            snap.url = url;
            snap.status = EmbeddedWebviewStatus::Ready;
            snap.active = true;
        }
        HelperEvent::TitleChanged { title } => {
            let trimmed = title.trim();
            if !trimmed.is_empty() {
                snap.title = trimmed.to_string();
            }
        }
        HelperEvent::Closed => {
            snap.status = EmbeddedWebviewStatus::Closed;
            snap.active = false;
        }
        HelperEvent::Error { message } => {
            snap.status = EmbeddedWebviewStatus::Failed(message);
            snap.active = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manager_generates_unique_64_hex_bridge_tokens() {
        let a = EmbeddedWebviewManager::new();
        let b = EmbeddedWebviewManager::new();
        assert_eq!(a.bridge_token().len(), 64);
        assert_eq!(b.bridge_token().len(), 64);
        assert_ne!(a.bridge_token(), b.bridge_token());
    }

    #[test]
    fn allowed_url_policy_matches_webview_helper() {
        assert!(is_allowed_embedded_url("https://market.handcash.io"));
        assert!(is_allowed_embedded_url("http://localhost:5173"));
        assert!(is_allowed_embedded_url("http://127.0.0.1:3000"));
        assert!(is_allowed_embedded_url("http://[::1]:3000/app"));
        for rejected in [
            "http://evil.example",
            "http://127.0.0.1.evil.tld/",
            "http://localhost.evil.tld/",
            "http://localhost@evil.example/",
            "https://localhost@evil.example/",
            "https://user:pass@market.handcash.io/",
            "http://[::1]@evil.example/",
            "http://0.0.0.0:3321/",
            "javascript:alert(1)",
            "file:///etc/passwd",
        ] {
            assert!(!is_allowed_embedded_url(rejected), "must reject {rejected}");
        }
        assert!(is_allowed_bridge_url("http://127.0.0.1:3321"));
        assert!(is_allowed_bridge_url("http://localhost:3321"));
        assert!(is_allowed_bridge_url("http://[::1]:3321"));
        assert!(!is_allowed_bridge_url("https://evil.example"));
        assert!(!is_allowed_bridge_url("http://127.0.0.1.evil.tld:3321"));
        assert!(!is_allowed_bridge_url("http://127.0.0.1@evil.example:3321"));
    }

    #[test]
    fn helper_event_updates_snapshot_state() {
        let mut snap = EmbeddedWebviewSnapshot {
            origin: "https://market.handcash.io".into(),
            url: "https://market.handcash.io".into(),
            title: "Market".into(),
            status: EmbeddedWebviewStatus::Launching,
            solana_enabled: true,
            active: true,
        };
        apply_helper_event(
            &mut snap,
            serde_json::from_str(r#"{"event":"navigated","url":"https://market.handcash.io/items"}"#).unwrap(),
        );
        assert_eq!(snap.url, "https://market.handcash.io/items");
        assert_eq!(snap.status, EmbeddedWebviewStatus::Ready);
        assert!(snap.active);

        apply_helper_event(
            &mut snap,
            serde_json::from_str(r#"{"event":"title_changed","title":"HandCash Market — Items"}"#).unwrap(),
        );
        assert_eq!(snap.title, "HandCash Market — Items");

        apply_helper_event(
            &mut snap,
            serde_json::from_str(r#"{"event":"closed"}"#).unwrap(),
        );
        assert_eq!(snap.status, EmbeddedWebviewStatus::Closed);
        assert!(!snap.active);
    }

    #[test]
    fn empty_manager_reports_zero_active_sessions() {
        let mgr = EmbeddedWebviewManager::new();
        assert_eq!(mgr.active_session_count(), 0);
        assert!(mgr.active_sessions().is_empty());
    }

    #[test]
    fn origin_and_host_normalizes_valid_urls_and_rejects_unsafe() {
        let (url, origin, host) = origin_and_host_for_url("market.handcash.io/items").unwrap();
        assert_eq!(url, "https://market.handcash.io/items");
        assert_eq!(origin, "https://market.handcash.io");
        assert_eq!(host, "market.handcash.io");
        let (lurl, lorig, lhost) = origin_and_host_for_url("http://localhost:5173/app").unwrap();
        assert_eq!(lurl, "http://localhost:5173/app");
        assert_eq!(lorig, "http://localhost:5173");
        assert_eq!(lhost, "localhost:5173");
        assert!(origin_and_host_for_url("javascript:alert(1)").is_none());
        assert!(origin_and_host_for_url("").is_none());
    }

    #[test]
    fn in_app_browser_preference_defaults_off_and_persists_in_durable_store() {
        let dir = std::env::temp_dir().join(format!(
            "hc-inapp-pref-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let services = crate::state::AppServices::open_in(dir.clone(), false).expect("open services");
        assert!(!is_in_app_browser_enabled(&services));
        // Even if the raw preference is set, in-app browser stays off while LabFeature::InAppBrowser is disabled.
        set_in_app_browser_enabled(&services, true);
        assert!(!is_in_app_browser_enabled(&services));
        assert_eq!(preferred_browser_mode(&services), EmbeddedWebviewMode::External);
        services.set_lab_enabled(crate::state::LabFeature::InAppBrowser, true);
        assert!(is_in_app_browser_enabled(&services));
        set_in_app_browser_enabled(&services, false);
        assert!(!is_in_app_browser_enabled(&services));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
