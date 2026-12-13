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
use wry::{NewWindowResponse, PageLoadEvent, WebViewBuilder};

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
    TitleChanged { title: String },
    Closed,
    Error { message: String },
}

#[derive(Debug)]
enum UserEvent {
    Command(HostCommand),
    EvalScript(String),
    NavigationChanged(String),
    PageLoadStarted(String),
    PageLoadFinished(String),
    TitleChanged(String),
    OpenUrl(String),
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
    #[serde(default)]
    challenge: Option<String>,
    #[serde(default)]
    discover_challenge: Option<String>,
    #[serde(default)]
    epoch: Option<String>,
    #[serde(default)]
    instance_id: Option<String>,
    #[serde(default)]
    continuity_key: Option<String>,
    #[serde(default)]
    method: Option<String>,
    #[serde(default)]
    ipc_nonce: Option<String>,
}

fn emit_event(ev: &HelperEvent) {
    if let Ok(line) = serde_json::to_string(ev) {
        let mut out = io::stdout().lock();
        let _ = writeln!(out, "{line}");
        let _ = out.flush();
    }
}

fn is_loopback_domain(domain: &str) -> bool {
    let d = domain.trim().to_ascii_lowercase();
    let d = d.strip_suffix('.').unwrap_or(&d);
    if d == "localhost" {
        return true;
    }
    let Some(prefix) = d.strip_suffix(".localhost") else {
        return false;
    };
    !prefix.is_empty()
        && prefix.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

fn is_loopback_host(host: &str) -> bool {
    let raw = host.trim();
    if raw.is_empty() || raw.contains('@') || raw.contains('/') || raw.as_bytes().contains(&92) {
        return false;
    }
    let unbracketed = if raw.starts_with('[') && raw.ends_with(']') && raw.len() >= 2 {
        &raw[1..raw.len() - 1]
    } else {
        raw
    };
    if is_loopback_domain(unbracketed) {
        return true;
    }
    unbracketed
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

fn parse_allowed_web_url(raw: &str) -> Option<reqwest::Url> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|b| b.is_ascii_control()) {
        return None;
    }
    let url = reqwest::Url::parse(trimmed).ok()?;
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let host = url.host_str()?;
    if host.is_empty() {
        return None;
    }
    match url.scheme() {
        "https" => Some(url),
        "http" if is_loopback_host(host) => Some(url),
        _ => None,
    }
}

fn is_allowed_web_url(raw: &str) -> bool {
    parse_allowed_web_url(raw).is_some()
}

fn is_allowed_bridge_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|b| b.is_ascii_control()) {
        return false;
    }
    let Ok(url) = reqwest::Url::parse(trimmed) else {
        return false;
    };
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some_and(is_loopback_host)
}

fn extract_origin(url: &str) -> Option<String> {
    let parsed = parse_allowed_web_url(url)?;
    let serialized = parsed.origin().ascii_serialization();
    (serialized != "null").then_some(serialized)
}

fn ct_eq_str(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn generate_ipc_nonce() -> String {
    let mut buf = [0u8; 32];
    let mut filled = false;
    #[cfg(unix)]
    {
        use std::io::Read;
        if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
            filled = f.read_exact(&mut buf).is_ok();
        }
    }
    if !filled {
        use std::collections::hash_map::RandomState;
        use std::hash::{BuildHasher, Hasher};
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let pid = std::process::id() as u64;
        for chunk in buf.chunks_mut(8) {
            let mut h = RandomState::new().build_hasher();
            h.write_u128(now);
            h.write_u64(pid);
            chunk.copy_from_slice(&h.finish().to_le_bytes());
        }
    }
    let mut hex = String::with_capacity(64);
    for b in buf {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

/// Authorize a WebView IPC message strictly for the top-level main frame (`HC-S37-01`).
///
/// Enforces BOTH:
/// 1. The private main-frame `ipc_nonce` capability (blocks subframes on Linux/Android where
///    `wry`'s `req.uri()` reflects the main frame, and blocks uninjected frames).
/// 2. Exact origin match between the IPC request URI (`req.uri()`) and the verified top-level
///    page URL (blocks cross-origin iframes on macOS/Windows).
fn authorize_top_frame_ipc(
    req_uri: &str,
    top_level_url: &str,
    expected_nonce: &str,
    msg_nonce: Option<&str>,
) -> Result<String, &'static str> {
    if expected_nonce.is_empty() {
        return Err("IPC channel not initialized");
    }
    let Some(given_nonce) = msg_nonce else {
        return Err("Subframe or unauthorized IPC rejected");
    };
    if !ct_eq_str(expected_nonce, given_nonce) {
        return Err("Subframe or unauthorized IPC rejected");
    }
    let Some(top_origin) = extract_origin(top_level_url) else {
        return Err("Invalid top-level page origin");
    };
    let Some(req_origin) = extract_origin(req_uri) else {
        return Err("Invalid IPC frame origin");
    };
    if req_origin != top_origin {
        return Err("Cross-origin subframe IPC rejected");
    }
    Ok(top_origin)
}

fn build_init_script(solana_enabled: bool, ipc_nonce: &str) -> String {
    let solana_flag = if solana_enabled { "true" } else { "false" };
    let ipc_nonce_js = serde_json::to_string(ipc_nonce).unwrap_or_else(|_| "\"\"".into());
    format!(
        r#"(function() {{
  // HC-S37-01: Never inject wallet providers or IPC bridge into subframes.
  try {{
    if (window !== window.top || window.self !== window.top) return;
  }} catch (_) {{
    return;
  }}
  if (window.__handcashEmbeddedBridgeInstalled) return;
  window.__handcashEmbeddedBridgeInstalled = true;

  const ipcNonce = {ipc_nonce_js};
  const pending = new Map();
  let seq = 0;

  window.__handcashIpcResolve = function(id, ok, payload) {{
    const entry = pending.get(id);
    if (!entry) return;
    pending.delete(id);
    if (ok) entry.resolve(payload);
    else {{
      const err = new Error((payload && payload.description) || (payload && payload.message) || String(payload || 'Request failed'));
      if (payload && typeof payload === 'object') {{
        if (payload.domain) err.domain = payload.domain;
        if (payload.code) err.code = payload.code;
        if (payload.delivery) err.delivery = payload.delivery;
        if (payload.epoch) err.epoch = payload.epoch;
        if (payload.cause) err.cause = payload.cause;
      }}
      entry.reject(err);
    }}
  }};

  function callHost(kind, extra) {{
    return new Promise((resolve, reject) => {{
      try {{
        if (window !== window.top || window.self !== window.top) {{
          reject(new Error('Wallet bridge is restricted to the top-level frame'));
          return;
        }}
      }} catch (_) {{
        reject(new Error('Wallet bridge is restricted to the top-level frame'));
        return;
      }}
      const id = 'hc-' + (++seq) + '-' + Date.now();
      pending.set(id, {{ resolve, reject }});
      try {{
        window.ipc.postMessage(JSON.stringify(Object.assign({{ kind, id, ipc_nonce: ipcNonce }}, extra)));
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

  // 1b. BRC-185 Section 4.2 window provider announcement (host-derived origin, epoch-bound)
  (function installBrc185Provider() {{
    const seenRequests = new Set();
    const bindings = new Map();

    function randomChallenge32() {{
      const bytes = new Uint8Array(32);
      crypto.getRandomValues(bytes);
      let bin = '';
      for (let i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]);
      return btoa(bin).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
    }}

    function closeReasonOf(err) {{
      const cause = err && err.cause;
      if (cause === 'account-changed' || cause === 'revoked' || cause === 'lost') return cause;
      return 'lost';
    }}

    function isValidUuidV4(v) {{
      return typeof v === 'string' && /^[0-9a-f]{{8}}-[0-9a-f]{{4}}-4[0-9a-f]{{3}}-[89ab][0-9a-f]{{3}}-[0-9a-f]{{12}}$/.test(v);
    }}

    const handle = Object.freeze({{
      describe(_origin, challenge) {{
        // Host derives origin from the verified WebView URL; page-supplied origin is ignored.
        return callHost('brc185_describe', {{ challenge: String(challenge || '') }});
      }},
      async connect(_origin, epoch, onClose) {{
        const ep = String(epoch || '');
        const info = await callHost('brc185_connect', {{
          epoch: ep,
          discover_challenge: randomChallenge32(),
          challenge: randomChallenge32(),
        }});
        const state = {{
          epoch: ep,
          instanceId: info.instanceId,
          continuityKey: info.continuityKey,
          onClose: typeof onClose === 'function' ? onClose : null,
          closed: false,
          closeCode: 'CONNECTION_CLOSED',
          closeCause: null,
        }};
        bindings.set(ep, state);
        function notifyClosed(reason, code, cause) {{
          if (state.closed) return;
          state.closed = true;
          state.closeCode = code || 'CONNECTION_CLOSED';
          state.closeCause = cause || null;
          bindings.delete(ep);
          if (state.onClose) {{
            try {{ state.onClose(reason); }} catch (_) {{}}
          }}
        }}
        const boundWallet = {{}};
        for (const m of brc100Methods) {{
          boundWallet[m] = async (args) => {{
            if (state.closed) {{
              const err = new Error('BRC-185 connection is closed');
              err.domain = 'brc185';
              err.code = state.closeCode;
              err.delivery = 'not-sent';
              err.epoch = ep;
              if (state.closeCause) err.cause = state.closeCause;
              throw err;
            }}
            try {{
              return await callHost('brc185_rpc', {{
                method: m,
                epoch: ep,
                instance_id: state.instanceId,
                continuity_key: state.continuityKey,
                body: args || {{}},
              }});
            }} catch (err) {{
              if (err && err.domain === 'brc185' && err.code === 'PROVIDER_CHANGED') {{
                notifyClosed(closeReasonOf(err), 'PROVIDER_CHANGED', err.cause || null);
              }}
              throw err;
            }}
          }};
        }}
        return Object.freeze(boundWallet);
      }},
      async disconnect(epoch) {{
        const ep = String(epoch || '');
        const state = bindings.get(ep);
        if (!state) return;
        state.closed = true;
        state.closeCode = 'CONNECTION_CLOSED';
        state.closeCause = null;
        bindings.delete(ep);
        await callHost('brc185_disconnect', {{
          epoch: ep,
          instance_id: state.instanceId,
          continuity_key: state.continuityKey,
        }}).catch(() => {{}});
      }},
    }});

    window.addEventListener('brc185:request-provider', function(ev) {{
      const detail = ev && ev.detail;
      if (!detail || detail.version !== 1 || !isValidUuidV4(detail.requestId)) return;
      if (seenRequests.has(detail.requestId)) return;
      if (seenRequests.size >= 2048) seenRequests.clear();
      seenRequests.add(detail.requestId);
      try {{
        window.dispatchEvent(new CustomEvent('brc185:announce-provider', {{
          detail: Object.freeze({{ version: 1, requestId: detail.requestId, handle }})
        }}));
      }} catch (_) {{}}
    }});
  }})();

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

fn is_valid_b64url_token(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 128
        && raw
            .bytes()
            .all(|b| matches!(b, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_'))
}

fn is_valid_method_token(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 64
        && raw.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn is_valid_uuid_token(raw: &str) -> bool {
    raw.len() == 36
        && raw
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f' | b'-'))
}

fn forward_bridge_request(
    bridge_url: &str,
    http_method: reqwest::Method,
    path_and_query: &str,
    origin: &str,
    extra_headers: &[(&str, &str)],
    body: Option<&Value>,
) -> Result<Value, Value> {
    let clean_path = if path_and_query.starts_with('/') {
        path_and_query.to_string()
    } else {
        format!("/{path_and_query}")
    };
    let target = format!("{}{}", bridge_url.trim_end_matches('/'), clean_path);
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|e| json!({ "description": format!("Bridge HTTP client error: {e}") }))?;
    let mut req = client.request(http_method, &target).header("Origin", origin);
    for (k, v) in extra_headers {
        req = req.header(*k, *v);
    }
    if let Some(payload) = body {
        req = req.header("Content-Type", "application/json").json(payload);
    }
    let resp = req
        .send()
        .map_err(|e| json!({ "description": format!("Bridge request failed: {e}") }))?;
    let status = resp.status();
    if status.as_u16() == 204 {
        return Ok(Value::Null);
    }
    let text = resp.text().unwrap_or_default();
    let parsed: Value = serde_json::from_str(&text)
        .unwrap_or_else(|_| json!({ "description": text }));
    if status.is_success() {
        Ok(parsed)
    } else {
        Err(parsed)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ActiveBrc185Binding {
    origin: String,
    epoch: String,
    instance_id: String,
    continuity_key: String,
}

fn drain_bindings_not_matching_origin(
    bindings: &mut Vec<ActiveBrc185Binding>,
    next_origin: Option<&str>,
) -> Vec<ActiveBrc185Binding> {
    let mut stale = Vec::new();
    bindings.retain(|b| {
        if next_origin == Some(b.origin.as_str()) {
            true
        } else {
            stale.push(b.clone());
            false
        }
    });
    stale
}

fn forward_bridge_post(
    bridge_url: &str,
    path: &str,
    origin: &str,
    token: Option<&str>,
    body: &Value,
) -> Result<Value, Value> {
    let mut headers: Vec<(&str, &str)> = Vec::new();
    if let Some(tok) = token {
        headers.push(("X-HandCash-Webview-Token", tok));
    }
    forward_bridge_request(
        bridge_url,
        reqwest::Method::POST,
        path,
        origin,
        &headers,
        Some(body),
    )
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
    if !is_allowed_bridge_url(&bridge_url) {
        emit_event(&HelperEvent::Error {
            message: "Embedded webview bridge URL must be a loopback address.".into(),
        });
        std::process::exit(2);
    }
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
    let active_brc185_bindings: Arc<Mutex<Vec<ActiveBrc185Binding>>> =
        Arc::new(Mutex::new(Vec::new()));
    let nav_url_ref = Arc::clone(&current_url);
    let nav_bindings_ref = Arc::clone(&active_brc185_bindings);
    let nav_bridge_url = bridge_url.clone();
    let nav_proxy = proxy.clone();
    let load_proxy = proxy.clone();
    let title_proxy = proxy.clone();
    let popup_proxy = proxy.clone();
    let ipc_url_ref = Arc::clone(&current_url);
    let ipc_bindings_ref = Arc::clone(&active_brc185_bindings);
    let ipc_proxy = proxy.clone();
    let ipc_bridge_url = bridge_url.clone();
    let ipc_token = bridge_token.clone();

    let ipc_nonce = generate_ipc_nonce();
    let ipc_nonce_expected = ipc_nonce.clone();
    let init_script = build_init_script(solana_enabled, &ipc_nonce);

    let webview = WebViewBuilder::new()
        .with_url(&initial_url)
        .with_initialization_script_for_main_only(&init_script, true)
        .with_on_page_load_handler(move |event, url| {
            match event {
                PageLoadEvent::Started => {
                    let _ = load_proxy.send_event(UserEvent::PageLoadStarted(url));
                }
                PageLoadEvent::Finished => {
                    let _ = load_proxy.send_event(UserEvent::PageLoadFinished(url));
                }
            }
        })
        .with_document_title_changed_handler(move |doc_title| {
            let trimmed = doc_title.trim().to_string();
            if !trimmed.is_empty() {
                let _ = title_proxy.send_event(UserEvent::TitleChanged(trimmed));
            }
        })
        .with_new_window_req_handler(move |url, _features| {
            if is_allowed_web_url(&url) {
                let _ = popup_proxy.send_event(UserEvent::OpenUrl(url));
            }
            NewWindowResponse::Deny
        })
        .with_navigation_handler(move |url| {
            if !is_allowed_web_url(&url) {
                return false;
            }
            let next_origin = extract_origin(&url);
            let stale_bindings = nav_bindings_ref
                .lock()
                .map(|mut guard| drain_bindings_not_matching_origin(&mut guard, next_origin.as_deref()))
                .unwrap_or_default();
            if !stale_bindings.is_empty() {
                let bridge_url = nav_bridge_url.clone();
                std::thread::spawn(move || {
                    for b in stale_bindings {
                        let path = format!("/.well-known/brc-wallet/connect/{}", b.epoch);
                        let headers = [
                            ("BRC-185-Epoch", b.epoch.as_str()),
                            ("BRC-185-Instance", b.instance_id.as_str()),
                            ("BRC-185-Key", b.continuity_key.as_str()),
                        ];
                        let _ = forward_bridge_request(
                            &bridge_url,
                            reqwest::Method::DELETE,
                            &path,
                            &b.origin,
                            &headers,
                            None,
                        );
                    }
                });
            }
            if let Ok(mut guard) = nav_url_ref.lock() {
                *guard = url.clone();
            }
            let _ = nav_proxy.send_event(UserEvent::NavigationChanged(url));
            true
        })
        .with_ipc_handler(move |req| {
            let req_uri = req.uri().to_string();
            let raw = req.body().to_string();
            let Ok(msg) = serde_json::from_str::<PageIpcMessage>(&raw) else {
                return;
            };
            let page_url = ipc_url_ref
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default();
            let origin = match authorize_top_frame_ipc(
                &req_uri,
                &page_url,
                &ipc_nonce_expected,
                msg.ipc_nonce.as_deref(),
            ) {
                Ok(origin) => origin,
                Err(_) => {
                    // Silently drop unauthorized/subframe IPC without calling into the page or bridge.
                    return;
                }
            };
            let bridge_url = ipc_bridge_url.clone();
            let bindings_bg = Arc::clone(&ipc_bindings_ref);
            let token = ipc_token.clone();
            let proxy_bg = ipc_proxy.clone();
            std::thread::spawn(move || {
                let result = match msg.kind.as_str() {
                    "brc100" => {
                        let path = msg.path.as_deref().unwrap_or("/isAuthenticated");
                        let body = msg.body.unwrap_or_else(|| json!({}));
                        forward_bridge_post(&bridge_url, path, &origin, None, &body)
                    }
                    "brc185_describe" => {
                        let challenge = msg.challenge.as_deref().unwrap_or("");
                        if !is_valid_b64url_token(challenge) {
                            Err(json!({ "domain": "brc185", "code": "PROTOCOL_ERROR", "message": "Invalid BRC-185 challenge", "delivery": "not-sent" }))
                        } else {
                            let path = format!("/.well-known/brc-wallet?challenge={challenge}");
                            forward_bridge_request(&bridge_url, reqwest::Method::GET, &path, &origin, &[], None)
                        }
                    }
                    "brc185_connect" => {
                        let epoch = msg.epoch.as_deref().unwrap_or("");
                        let discover_challenge = msg.discover_challenge.as_deref().unwrap_or("");
                        let challenge = msg.challenge.as_deref().unwrap_or("");
                        if !is_valid_uuid_token(epoch)
                            || !is_valid_b64url_token(discover_challenge)
                            || !is_valid_b64url_token(challenge)
                        {
                            Err(json!({ "domain": "brc185", "code": "PROTOCOL_ERROR", "message": "Invalid BRC-185 connect parameters", "delivery": "not-sent" }))
                        } else {
                            let desc_path = format!("/.well-known/brc-wallet?challenge={discover_challenge}");
                            match forward_bridge_request(&bridge_url, reqwest::Method::GET, &desc_path, &origin, &[], None) {
                                Ok(proof_val) => {
                                    let instance_id = proof_val
                                        .get("descriptor")
                                        .and_then(|d| d.get("instanceId"))
                                        .and_then(Value::as_str)
                                        .unwrap_or("")
                                        .to_string();
                                    let continuity_key = proof_val
                                        .get("descriptor")
                                        .and_then(|d| d.get("continuityKey"))
                                        .and_then(Value::as_str)
                                        .unwrap_or("")
                                        .to_string();
                                    let connect_body = json!({
                                        "epoch": epoch,
                                        "challenge": challenge,
                                        "instanceId": instance_id,
                                        "continuityKey": continuity_key,
                                    });
                                    forward_bridge_request(
                                        &bridge_url,
                                        reqwest::Method::POST,
                                        "/.well-known/brc-wallet/connect",
                                        &origin,
                                        &[],
                                        Some(&connect_body),
                                    )
                                    .map(|connect_proof| {
                                        if let Ok(mut guard) = bindings_bg.lock() {
                                            guard.push(ActiveBrc185Binding {
                                                origin: origin.clone(),
                                                epoch: epoch.to_string(),
                                                instance_id: instance_id.clone(),
                                                continuity_key: continuity_key.clone(),
                                            });
                                        }
                                        json!({
                                            "epoch": epoch,
                                            "instanceId": instance_id,
                                            "continuityKey": continuity_key,
                                            "proof": connect_proof,
                                        })
                                    })
                                }
                                Err(e) => Err(e),
                            }
                        }
                    }
                    "brc185_rpc" => {
                        let method = msg.method.as_deref().unwrap_or("");
                        let epoch = msg.epoch.as_deref().unwrap_or("");
                        let instance_id = msg.instance_id.as_deref().unwrap_or("");
                        let continuity_key = msg.continuity_key.as_deref().unwrap_or("");
                        if !is_valid_method_token(method) || !is_valid_uuid_token(epoch) {
                            Err(json!({ "domain": "brc185", "code": "PROTOCOL_ERROR", "message": "Invalid BRC-185 RPC request", "delivery": "not-sent" }))
                        } else {
                            let path = format!("/brc185/v1/rpc/{method}");
                            let body = msg.body.unwrap_or_else(|| json!({}));
                            let headers = [
                                ("BRC-185-Epoch", epoch),
                                ("BRC-185-Instance", instance_id),
                                ("BRC-185-Key", continuity_key),
                            ];
                            forward_bridge_request(&bridge_url, reqwest::Method::POST, &path, &origin, &headers, Some(&body))
                        }
                    }
                    "brc185_disconnect" => {
                        let epoch = msg.epoch.as_deref().unwrap_or("");
                        let instance_id = msg.instance_id.as_deref().unwrap_or("");
                        let continuity_key = msg.continuity_key.as_deref().unwrap_or("");
                        if !is_valid_uuid_token(epoch) {
                            Err(json!({ "domain": "brc185", "code": "PROTOCOL_ERROR", "message": "Invalid BRC-185 epoch", "delivery": "not-sent" }))
                        } else {
                            if let Ok(mut guard) = bindings_bg.lock() {
                                guard.retain(|b| !(b.epoch == epoch && b.origin == origin));
                            }
                            let path = format!("/.well-known/brc-wallet/connect/{epoch}");
                            let headers = [
                                ("BRC-185-Epoch", epoch),
                                ("BRC-185-Instance", instance_id),
                                ("BRC-185-Key", continuity_key),
                            ];
                            forward_bridge_request(&bridge_url, reqwest::Method::DELETE, &path, &origin, &headers, None)
                        }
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
    emit_event(&HelperEvent::Loading { url: initial_url });

    let loop_url_ref = Arc::clone(&current_url);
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
            Event::UserEvent(UserEvent::PageLoadStarted(url)) => {
                if is_allowed_web_url(&url) {
                    if let Ok(mut guard) = loop_url_ref.lock() {
                        *guard = url.clone();
                    }
                    emit_event(&HelperEvent::Loading { url });
                }
            }
            Event::UserEvent(UserEvent::PageLoadFinished(url)) => {
                if is_allowed_web_url(&url) {
                    if let Ok(mut guard) = loop_url_ref.lock() {
                        *guard = url.clone();
                    }
                    emit_event(&HelperEvent::Loaded { url });
                }
            }
            Event::UserEvent(UserEvent::TitleChanged(doc_title)) => {
                window.set_title(&format!("{doc_title} — HandCash"));
                emit_event(&HelperEvent::TitleChanged { title: doc_title });
            }
            Event::UserEvent(UserEvent::OpenUrl(url)) => {
                if is_allowed_web_url(&url) {
                    if let Ok(mut guard) = loop_url_ref.lock() {
                        *guard = url.clone();
                    }
                    emit_event(&HelperEvent::Loading { url: url.clone() });
                    let _ = webview.load_url(&url);
                }
            }
            Event::UserEvent(UserEvent::EvalScript(script)) => {
                let _ = webview.evaluate_script(&script);
            }
            Event::UserEvent(UserEvent::Command(cmd)) => match cmd {
                HostCommand::Navigate { url } => {
                    if is_allowed_web_url(&url) {
                        if let Ok(mut guard) = loop_url_ref.lock() {
                            *guard = url.clone();
                        }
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
    fn url_and_origin_validation_blocks_unsafe_schemes_and_bypass_tricks() {
        assert!(is_allowed_web_url("https://market.handcash.io/items"));
        assert!(is_allowed_web_url("http://localhost:5173"));
        assert!(is_allowed_web_url("http://127.0.0.1:8080/test"));
        assert!(is_allowed_web_url("http://[::1]:8080/test"));
        for bad in [
            "http://example.com",
            "http://127.0.0.1.evil.tld/",
            "http://localhost.evil.tld/",
            "http://localhost@evil.example/",
            "https://localhost@evil.example/",
            "https://user:pass@market.handcash.io/",
            "http://127.0.0.1@evil.example/",
            "http://[::1]@evil.example/",
            "http://0.0.0.0:3321/",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "data:text/html,hi",
        ] {
            assert!(!is_allowed_web_url(bad), "must reject {bad}");
            assert!(extract_origin(bad).is_none(), "must not extract origin for {bad}");
        }
        assert_eq!(
            extract_origin("https://market.handcash.io/items?q=1").as_deref(),
            Some("https://market.handcash.io")
        );
        assert_eq!(
            extract_origin("http://localhost:5173/app").as_deref(),
            Some("http://localhost:5173")
        );
        assert!(is_allowed_bridge_url("http://127.0.0.1:3321"));
        assert!(is_allowed_bridge_url("http://[::1]:3321"));
        assert!(!is_allowed_bridge_url("https://evil.example"));
        assert!(!is_allowed_bridge_url("http://127.0.0.1.evil.tld:3321"));
    }

    #[test]
    fn init_script_gates_solana_wallet_standard_and_top_frame_only() {
        let nonce = "deadbeef";
        let brc_only = build_init_script(false, nonce);
        assert!(brc_only.contains("window !== window.top"));
        assert!(!brc_only.contains("window.ipcNonce"));
        assert!(brc_only.contains("window.CWI"));
        assert!(brc_only.contains("brc185:request-provider"));
        assert!(brc_only.contains("brc185:announce-provider"));
        assert!(brc_only.contains("brc185_describe"));
        assert!(brc_only.contains("brc185_connect"));
        assert!(brc_only.contains("brc185_rpc"));
        assert!(brc_only.contains("brc185_disconnect"));
        assert!(brc_only.contains("CONNECTION_CLOSED"));
        assert!(brc_only.contains("isValidUuidV4"));
        assert!(brc_only.contains("solanaLabEnabled: false"));
        assert!(brc_only.contains("if (false)"));

        let with_solana = build_init_script(true, nonce);
        assert!(with_solana.contains("solanaLabEnabled: true"));
        assert!(with_solana.contains("wallet-standard:register-wallet"));
        assert!(with_solana.contains("solana:signTransaction"));
        assert!(with_solana.contains("solana:signAndSendTransaction"));
    }

    #[test]
    fn subframe_and_unauthenticated_ipc_are_denied() {
        let nonce = "0123456789abcdef0123456789abcdef";
        let top = "https://market.handcash.io/items";
        assert_eq!(
            authorize_top_frame_ipc(top, top, nonce, Some(nonce)).as_deref(),
            Ok("https://market.handcash.io")
        );
        // Cross-origin iframe sending IPC (macOS/Windows req.uri() is iframe URL)
        assert!(authorize_top_frame_ipc("https://evil-ad.example/frame", top, nonce, Some(nonce)).is_err());
        // Same-origin or Linux iframe calling window.ipc.postMessage without private main-frame nonce
        assert!(authorize_top_frame_ipc(top, top, nonce, None).is_err());
        assert!(authorize_top_frame_ipc(top, top, nonce, Some("wrong-nonce")).is_err());
        // Unsafe scheme / bypass URL in req_uri or top_level_url
        assert!(authorize_top_frame_ipc("http://127.0.0.1.evil.tld/", top, nonce, Some(nonce)).is_err());
        assert!(authorize_top_frame_ipc("http://localhost@evil.example/", "http://localhost@evil.example/", nonce, Some(nonce)).is_err());
    }

    #[test]
    fn brc185_ipc_token_validators_reject_injection() {
        assert!(is_valid_b64url_token("AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8"));
        assert!(!is_valid_b64url_token("abc&foo=bar"));
        assert!(!is_valid_b64url_token(""));
        assert!(is_valid_method_token("getVersion"));
        assert!(!is_valid_method_token("../getVersion"));
        assert!(is_valid_uuid_token("11111111-1111-4111-8111-111111111111"));
        assert!(!is_valid_uuid_token("../connect"));
    }

    #[test]
    fn cross_origin_navigation_drains_stale_brc185_bindings() {
        let mut bindings = vec![
            ActiveBrc185Binding {
                origin: "https://a.example".into(),
                epoch: "11111111-1111-4111-8111-111111111111".into(),
                instance_id: "inst-a".into(),
                continuity_key: "key-a".into(),
            },
            ActiveBrc185Binding {
                origin: "https://b.example".into(),
                epoch: "22222222-2222-4222-8222-222222222222".into(),
                instance_id: "inst-b".into(),
                continuity_key: "key-b".into(),
            },
        ];
        let stale = drain_bindings_not_matching_origin(&mut bindings, Some("https://a.example"));
        assert_eq!(stale.len(), 1);
        assert_eq!(stale[0].origin, "https://b.example");
        assert_eq!(bindings.len(), 1);
        assert_eq!(bindings[0].origin, "https://a.example");

        let stale_all = drain_bindings_not_matching_origin(&mut bindings, Some("https://c.example"));
        assert_eq!(stale_all.len(), 1);
        assert!(bindings.is_empty());
    }
}
