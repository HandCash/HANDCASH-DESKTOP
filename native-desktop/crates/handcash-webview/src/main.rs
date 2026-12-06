// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Process-isolated embedded webview helper for `handcash-app`'s `AppBrowserPanel`.
//!
//! Runs platform WebView (WebKitGTK on Linux, WKWebView on macOS, WebView2 on Windows)
//! via `tao` + `wry` in its own OS process so:
//! - `handcash-aeon` stays 100% pure Rust (zero WebKitGTK linkage, zero winit/tao conflict)
//! - Web content is crash-isolated from wallet custody
//! - Page `Origin` is verified by the Rust host from the WebView URL before forwarding
//!   BRC-100 or (when Solana Lab is enabled) Solana Wallet Standard requests to the
//!   local wallet bridge.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::WindowBuilder;
use wry::WebViewBuilder;

#[derive(Debug, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
enum HostCommand {
    Navigate { url: String },
    Back,
    Forward,
    Reload,
    Stop,
    Focus,
    Close,
}

#[derive(Debug, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum HelperEvent {
    Ready { url: String },
    Loading { url: String },
    Loaded { url: String },
    Navigated { url: String },
    Closed,
    Error { message: String },
}

#[derive(Debug)]
enum UserEvent {
    Command(HostCommand),
    EvalScript(String),
    NavigationChanged(String),
}

#[derive(Debug, Deserialize)]
struct PageIpcMessage {
    kind: String,
    id: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    action: Option<String>,
    #[serde(default)]
    body: Option<Value>,
}

fn emit_event(ev: &HelperEvent) {
    if let Ok(line) = serde_json::to_string(ev) {
        let mut out = io::stdout().lock();
        let _ = writeln!(out, "{line}");
        let _ = out.flush();
    }
}

fn is_allowed_web_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("https://")
        || lower.starts_with("http://localhost")
        || lower.starts_with("http://127.0.0.1")
        || lower.starts_with("http://[::1]")
}

fn extract_origin(url: &str) -> Option<String> {
    let trimmed = url.trim();
    let (scheme, rest) = trimmed.split_once("://")?;
    let scheme_lower = scheme.to_ascii_lowercase();
    if scheme_lower != "https" && scheme_lower != "http" {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() {
        return None;
    }
    Some(format!("{scheme_lower}://{authority}"))
}

fn build_init_script(solana_enabled: bool) -> String {
    let solana_flag = if solana_enabled { "true" } else { "false" };
    format!(
        r#"(function() {{
  if (window.__handcashEmbeddedBridgeInstalled) return;
  window.__handcashEmbeddedBridgeInstalled = true;

  const pending = new Map();
  let seq = 0;

  window.__handcashIpcResolve = function(id, ok, payload) {{
    const entry = pending.get(id);
    if (!entry) return;
    pending.delete(id);
    if (ok) entry.resolve(payload);
    else entry.reject(new Error((payload && payload.description) || (payload && payload.message) || String(payload || 'Request failed')));
  }};

  function callHost(kind, extra) {{
    return new Promise((resolve, reject) => {{
      const id = 'hc-' + (++seq) + '-' + Date.now();
      pending.set(id, {{ resolve, reject }});
      try {{
        window.ipc.postMessage(JSON.stringify(Object.assign({{ kind, id }}, extra)));
      }} catch (err) {{
        pending.delete(id);
        reject(err);
      }}
    }});
  }}

  // 1. BRC-100 in-app bridge (complements direct http://localhost:3321 WalletClient)
  const brc100Call = (path, body) => callHost('brc100', {{ path, body: body ?? {{}} }});
  const brc100Methods = [
    'isAuthenticated', 'waitForAuthentication', 'getVersion', 'getNetwork',
    'getHeight', 'getHeaderForHeight', 'getPublicKey', 'createSignature',
    'verifySignature', 'createHmac', 'verifyHmac', 'encrypt', 'decrypt',
    'createAction', 'signAction', 'abortAction', 'listActions',
    'internalizeAction', 'listOutputs', 'relinquishOutput',
    'acquireCertificate', 'listCertificates', 'proveCertificate',
    'relinquishCertificate', 'discoverByIdentityKey', 'discoverByAttributes',
    'revealCounterpartyKeyLinkage', 'revealSpecificKeyLinkage'
  ];
  const cwi = {{}};
  for (const m of brc100Methods) {{
    cwi[m] = (args) => brc100Call('/' + m, args || {{}});
  }}
  if (!window.CWI) window.CWI = cwi;
  window.handcash = Object.assign(window.handcash || {{}}, {{
    embedded: true,
    brc100: cwi,
    solanaLabEnabled: {solana_flag}
  }});

  // 2. Solana Wallet Standard provider (ONLY registered when Solana Lab is enabled)
  if ({solana_flag}) {{
    const listeners = new Set();
    let connectedAccount = null;

    const toBytes = (arr) => arr instanceof Uint8Array ? arr : new Uint8Array(arr || []);
    const fromBytes = (u8) => Array.from(u8 instanceof Uint8Array ? u8 : new Uint8Array(u8 || []));

    function emitChange() {{
      const accounts = connectedAccount ? [connectedAccount] : [];
      for (const fn of Array.from(listeners)) {{
        try {{ fn({{ accounts }}); }} catch (_) {{}}
      }}
    }}

    const solanaCall = (action, body) => callHost('solana', {{ action, body: body ?? {{}} }});

    const wallet = Object.freeze({{
      version: '1.0.0',
      name: 'HandCash',
      icon: 'data:image/svg+xml;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHZpZXdCb3g9IjAgMCAzMiAzMiI+PHJlY3Qgd2lkdGg9IjMyIiBoZWlnaHQ9IjMyIiByeD0iOCIgZmlsbD0iIzM4Qzc3QSIvPjxwYXRoIGQ9Ik05IDloNHY1aDZWOXg0djE0aC00di01aC02djVIOXoiIGZpbGw9IiMwQjBEMEoiLz48L3N2Zz4=',
      chains: ['solana:mainnet'],
      get accounts() {{
        return connectedAccount ? [connectedAccount] : [];
      }},
      features: {{
        'standard:connect': {{
          version: '1.0.0',
          async connect() {{
            const res = await solanaCall('connect', {{}});
            connectedAccount = Object.freeze({{
              address: res.address,
              publicKey: toBytes(res.publicKey),
              chains: res.chains || ['solana:mainnet'],
              features: [
                'solana:signMessage',
                'solana:signTransaction',
                'solana:signAndSendTransaction'
              ]
            }});
            emitChange();
            return {{ accounts: [connectedAccount] }};
          }}
        }},
        'standard:disconnect': {{
          version: '1.0.0',
          async disconnect() {{
            await solanaCall('disconnect', {{}}).catch(() => {{}});
            connectedAccount = null;
            emitChange();
          }}
        }},
        'standard:events': {{
          version: '1.0.0',
          on(event, listener) {{
            if (event !== 'change' || typeof listener !== 'function') return () => {{}};
            listeners.add(listener);
            return () => listeners.delete(listener);
          }}
        }},
        'solana:signMessage': {{
          version: '1.0.0',
          async signMessage(...inputs) {{
            const outputs = [];
            for (const input of inputs) {{
              const msgBytes = fromBytes(input.message);
              const res = await solanaCall('signMessage', {{ message: msgBytes }});
              outputs.push({{
                signedMessage: toBytes(res.signedMessage || msgBytes),
                signature: toBytes(res.signature)
              }});
            }}
            return outputs;
          }}
        }},
        'solana:signTransaction': {{
          version: '1.0.0',
          supportedTransactionVersions: ['legacy', 0],
          async signTransaction(...inputs) {{
            const outputs = [];
            for (const input of inputs) {{
              const txBytes = fromBytes(input.transaction);
              const res = await solanaCall('signTransaction', {{ transaction: txBytes }});
              outputs.push({{
                signedTransaction: toBytes(res.signedTransaction)
              }});
            }}
            return outputs;
          }}
        }},
        'solana:signAndSendTransaction': {{
          version: '1.0.0',
          supportedTransactionVersions: ['legacy', 0],
          async signAndSendTransaction(...inputs) {{
            const outputs = [];
            for (const input of inputs) {{
              const txBytes = fromBytes(input.transaction);
              const res = await solanaCall('signAndSendTransaction', {{ transaction: txBytes }});
              outputs.push({{
                signature: toBytes(res.signatureBytes)
              }});
            }}
            return outputs;
          }}
        }}
      }}
    }});

    const register = (api) => {{
      try {{ if (api && typeof api.register === 'function') api.register(wallet); }} catch (_) {{}}
    }};
    window.addEventListener('wallet-standard:app-ready', (ev) => register(ev && ev.detail));
    try {{
      window.dispatchEvent(new CustomEvent('wallet-standard:register-wallet', {{
        detail: Object.freeze({{ register }})
      }}));
    }} catch (_) {{}}
  }}
}})();"#
    )
}

fn forward_bridge_post(
    bridge_url: &str,
    path: &str,
    origin: &str,
    token: Option<&str>,
    body: &Value,
) -> Result<Value, Value> {
    let clean_path = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };
    let target = format!("{}{}", bridge_url.trim_end_matches('/'), clean_path);
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|e| json!({ "description": format!("Bridge HTTP client error: {e}") }))?;
    let mut req = client
        .post(&target)
        .header("Content-Type", "application/json")
        .header("Origin", origin);
    if let Some(tok) = token {
        req = req.header("X-HandCash-Webview-Token", tok);
    }
    let resp = req
        .json(body)
        .send()
        .map_err(|e| json!({ "description": format!("Bridge request failed: {e}") }))?;
    let status = resp.status();
    let text = resp.text().unwrap_or_default();
    let parsed: Value = serde_json::from_str(&text)
        .unwrap_or_else(|_| json!({ "description": text }));
    if status.is_success() {
        Ok(parsed)
    } else {
        Err(parsed)
    }
}

fn main() {
    let initial_url = std::env::var("HANDCASH_WEBVIEW_URL").unwrap_or_default();
    if !is_allowed_web_url(&initial_url) {
        emit_event(&HelperEvent::Error {
            message: "Only https:// or localhost URLs may be opened in the embedded webview.".into(),
        });
        std::process::exit(2);
    }
    let title = std::env::var("HANDCASH_WEBVIEW_TITLE")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "HandCash Browser".into());
    let bridge_url = std::env::var("HANDCASH_WEBVIEW_BRIDGE_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "http://127.0.0.1:3321".into());
    let bridge_token = std::env::var("HANDCASH_WEBVIEW_TOKEN").unwrap_or_default();
    let solana_enabled = std::env::var("HANDCASH_WEBVIEW_SOLANA_ENABLED")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    // Read host commands from stdin (JSON-lines)
    let stdin_proxy = proxy.clone();
    std::thread::Builder::new()
        .name("webview-stdin".into())
        .spawn(move || {
            let stdin = io::stdin();
            for line in stdin.lock().lines().map_while(Result::ok) {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Ok(cmd) = serde_json::from_str::<HostCommand>(trimmed) {
                    let _ = stdin_proxy.send_event(UserEvent::Command(cmd));
                }
            }
            let _ = stdin_proxy.send_event(UserEvent::Command(HostCommand::Close));
        })
        .expect("spawn stdin reader");

    let window = WindowBuilder::new()
        .with_title(&title)
        .with_inner_size(LogicalSize::new(1080.0, 740.0))
        .build(&event_loop)
        .expect("create webview window");

    let current_url = Arc::new(Mutex::new(initial_url.clone()));
    let nav_url_ref = Arc::clone(&current_url);
    let nav_proxy = proxy.clone();
    let ipc_url_ref = Arc::clone(&current_url);
    let ipc_proxy = proxy.clone();
    let ipc_bridge_url = bridge_url.clone();
    let ipc_token = bridge_token.clone();

    let init_script = build_init_script(solana_enabled);

    let webview = WebViewBuilder::new()
        .with_url(&initial_url)
        .with_initialization_script(&init_script)
        .with_navigation_handler(move |url| {
            if !is_allowed_web_url(&url) {
                return false;
            }
            if let Ok(mut guard) = nav_url_ref.lock() {
                *guard = url.clone();
            }
            let _ = nav_proxy.send_event(UserEvent::NavigationChanged(url));
            true
        })
        .with_ipc_handler(move |req| {
            let raw = req.body().to_string();
            let Ok(msg) = serde_json::from_str::<PageIpcMessage>(&raw) else {
                return;
            };
            let page_url = ipc_url_ref
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default();
            let Some(origin) = extract_origin(&page_url) else {
                let script = format!(
                    "window.__handcashIpcResolve({}, false, {});",
                    serde_json::to_string(&msg.id).unwrap_or_else(|_| "\"\"".into()),
                    json!({ "description": "Invalid page origin" }),
                );
                let _ = ipc_proxy.send_event(UserEvent::EvalScript(script));
                return;
            };
            let bridge_url = ipc_bridge_url.clone();
            let token = ipc_token.clone();
            let proxy_bg = ipc_proxy.clone();
            std::thread::spawn(move || {
                let result = match msg.kind.as_str() {
                    "brc100" => {
                        let path = msg.path.as_deref().unwrap_or("/isAuthenticated");
                        let body = msg.body.unwrap_or_else(|| json!({}));
                        forward_bridge_post(&bridge_url, path, &origin, None, &body)
                    }
                    "solana" => {
                        if !solana_enabled {
                            Err(json!({ "code": "SOLANA_LAB_DISABLED", "description": "Enable Settings -> Labs -> Solana & SPL tokens first." }))
                        } else {
                            let action = msg.action.as_deref().unwrap_or("");
                            let path = format!("/solana-wallet-standard/{action}");
                            let body = msg.body.unwrap_or_else(|| json!({}));
                            forward_bridge_post(&bridge_url, &path, &origin, Some(&token), &body)
                        }
                    }
                    _ => Err(json!({ "description": "Unsupported IPC kind" })),
                };
                let (ok, payload) = match result {
                    Ok(v) => (true, v),
                    Err(e) => (false, e),
                };
                let id_js = serde_json::to_string(&msg.id).unwrap_or_else(|_| "\"\"".into());
                let payload_js = serde_json::to_string(&payload).unwrap_or_else(|_| "null".into());
                let script = format!("window.__handcashIpcResolve({id_js}, {ok}, {payload_js});");
                let _ = proxy_bg.send_event(UserEvent::EvalScript(script));
            });
        })
        .build(&window)
        .expect("build wry webview");

    emit_event(&HelperEvent::Ready {
        url: initial_url.clone(),
    });
    emit_event(&HelperEvent::Loaded { url: initial_url });

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                emit_event(&HelperEvent::Closed);
                *control_flow = ControlFlow::Exit;
            }
            Event::UserEvent(UserEvent::NavigationChanged(url)) => {
                emit_event(&HelperEvent::Navigated { url });
            }
            Event::UserEvent(UserEvent::EvalScript(script)) => {
                let _ = webview.evaluate_script(&script);
            }
            Event::UserEvent(UserEvent::Command(cmd)) => match cmd {
                HostCommand::Navigate { url } => {
                    if is_allowed_web_url(&url) {
                        emit_event(&HelperEvent::Loading { url: url.clone() });
                        let _ = webview.load_url(&url);
                    }
                }
                HostCommand::Back => {
                    let _ = webview.evaluate_script("history.back()");
                }
                HostCommand::Forward => {
                    let _ = webview.evaluate_script("history.forward()");
                }
                HostCommand::Reload => {
                    let _ = webview.evaluate_script("location.reload()");
                }
                HostCommand::Stop => {
                    let _ = webview.evaluate_script("window.stop()");
                }
                HostCommand::Focus => {
                    window.set_focus();
                }
                HostCommand::Close => {
                    emit_event(&HelperEvent::Closed);
                    *control_flow = ControlFlow::Exit;
                }
            },
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_and_origin_validation_blocks_unsafe_schemes() {
        assert!(is_allowed_web_url("https://market.handcash.io/items"));
        assert!(is_allowed_web_url("http://localhost:5173"));
        assert!(is_allowed_web_url("http://127.0.0.1:8080/test"));
        assert!(!is_allowed_web_url("http://example.com"));
        assert!(!is_allowed_web_url("javascript:alert(1)"));
        assert!(!is_allowed_web_url("file:///etc/passwd"));
        assert_eq!(
            extract_origin("https://market.handcash.io/items?q=1").as_deref(),
            Some("https://market.handcash.io")
        );
        assert_eq!(
            extract_origin("http://localhost:5173/app").as_deref(),
            Some("http://localhost:5173")
        );
    }

    #[test]
    fn init_script_gates_solana_wallet_standard_on_lab_flag() {
        let brc_only = build_init_script(false);
        assert!(brc_only.contains("window.CWI"));
        assert!(brc_only.contains("solanaLabEnabled: false"));
        assert!(brc_only.contains("if (false)"));

        let with_solana = build_init_script(true);
        assert!(with_solana.contains("solanaLabEnabled: true"));
        assert!(with_solana.contains("wallet-standard:register-wallet"));
        assert!(with_solana.contains("solana:signTransaction"));
        assert!(with_solana.contains("solana:signAndSendTransaction"));
    }
}
