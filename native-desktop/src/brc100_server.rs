//! Pure-Rust BRC-100 HTTP/HTTPS bridge (`127.0.0.1:3321`, `127.0.0.1:2121`, plus
//! best-effort `[::1]`) and LAN device-peer server (`0.0.0.0:3340`).
//!
//! Direct in-process replacement for `electron/bridgeSidecar.ts`, `electron/httpServer.ts`,
//! and `electron/devicePeerServer.ts` — no Node runtime or sidecar process required.

use crate::brc185::{
    brc185_response_headers, decode_b64url_exact, extract_query_param, is_canonical_brc100_method,
    parse_strict_json, resolve_caller_context, sign_connect_proof, sign_descriptor_proof,
    validate_loopback_host_header, validate_web_origin, Brc185State, ConnectionError,
    ContinuityIdentity, EndpointRecord, WalletDescriptor, BRC185_DEFAULT_PORT_OFFSETS, BRC185_NAME,
    BRC185_VENDOR,
};
use crate::bridge_protocol::{
    bridge_cors_headers, bridge_cors_headers_for_origin, bridge_deadline_message, bridge_deadline_ms, bridge_error_reply,
    device_peer_cors_headers, device_peer_origin_allowed, health_json, is_spend_method_path,
    manifest_json, summarize_error_body, validate_bridge_origin, with_wallet_failure, BridgeReply,
};
use crate::host_log::HostLog;
use crate::http_wire::{
    read_http_request, read_http_request_from_reader, write_http_response,
    write_http_response_with_connection, HttpRequest, ParseError,
};
use crate::spend_ledger::{spend_request_key, SpendBegin, SpendLedger};
use crate::tls_cert;
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufReader, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub const BRC100_HTTP_PORT: u16 = 3321;
pub const BRC100_HTTPS_PORT: u16 = 2121;
pub const DEVICE_PEER_PORT: u16 = 3340;

const MAX_BRC100_BODY_BYTES: usize = 50 * 1024 * 1024;
const MAX_DEVICE_PEER_BODY_BYTES: usize = 2 * 1024 * 1024;
const MAX_KEEP_ALIVE_REQUESTS: usize = 256;
const RENDERER_READY_WAIT: Duration = Duration::from_secs(8);
const DEVICE_PEER_TIMEOUT: Duration = Duration::from_secs(30);
const DEVICE_PEER_SCAN_LOGIN_TIMEOUT: Duration = Duration::from_secs(100);

type PushFn = Arc<dyn Fn(&str, Value) + Send + Sync>;
type DirectHandlerFn = Arc<dyn Fn(&str, &str, &HashMap<String, String>, &str) -> BridgeReply + Send + Sync>;

#[derive(Clone, Debug, Default)]
struct BridgeStatusState {
    online: bool,
    http_url: String,
    https_url: String,
    device_peer_port: u16,
    device_peer_lan_urls: Vec<String>,
    device_peer_online: bool,
    error: Option<String>,
}

struct PendingBrc100 {
    tx: mpsc::Sender<Result<BridgeReply, String>>,
    method: String,
    path: String,
}

struct RunningServers {
    running: Arc<AtomicBool>,
    addrs: Vec<SocketAddr>,
    threads: Vec<thread::JoinHandle<()>>,
}

struct RunningDevicePeer {
    running: Arc<AtomicBool>,
    addr: Option<SocketAddr>,
    thread: Option<thread::JoinHandle<()>>,
}

#[derive(Default)]
struct DevicePeerState {
    active_leases: usize,
    listener: Option<RunningDevicePeer>,
}

/// RAII lease keeping the on-demand LAN device-peer listener (`0.0.0.0:3340`) bound
/// while a scan-login or LAN device-pairing session is active. Dropping the last
/// active lease immediately shuts the listener down.
pub struct DevicePeerLease {
    bridge: Arc<Brc100Bridge>,
    released: bool,
}

impl DevicePeerLease {
    pub fn lan_urls(&self) -> Vec<String> {
        self.bridge.device_peer_lan_urls()
    }

    pub fn port(&self) -> u16 {
        self.bridge.device_peer_bound_port()
    }

    pub fn is_online(&self) -> bool {
        self.bridge.is_device_peer_online()
    }
}

impl Drop for DevicePeerLease {
    fn drop(&mut self) {
        if !self.released {
            self.released = true;
            self.bridge.release_device_peer_lease();
        }
    }
}

#[derive(Clone, Debug, Default)]
struct BoundEndpoints {
    http_port: u16,
    http_has_ipv6: bool,
    https_port: u16,
    https_has_ipv6: bool,
}

pub struct Brc100Bridge {
    user_data_dir: PathBuf,
    log: Arc<HostLog>,
    push: Mutex<Option<PushFn>>,
    direct_handler: Mutex<Option<DirectHandlerFn>>,
    direct_device_peer_handler: Mutex<Option<DirectHandlerFn>>,
    status: Mutex<BridgeStatusState>,
    bound_endpoints: Mutex<BoundEndpoints>,
    brc185: Brc185State,
    servers: Mutex<Option<RunningServers>>,
    device_peer_port: Mutex<u16>,
    device_peer: Mutex<DevicePeerState>,
    renderer_ready: Mutex<bool>,
    renderer_ready_cv: Condvar,
    prompt_open: AtomicBool,
    next_brc100_id: AtomicU64,
    next_peer_id: AtomicU64,
    pending_brc100: Mutex<HashMap<u64, PendingBrc100>>,
    pending_peer: Mutex<HashMap<u64, mpsc::Sender<Result<BridgeReply, String>>>>,
    spend_ledger: SpendLedger,
}

impl Brc100Bridge {
    pub fn new(user_data_dir: PathBuf, log: Arc<HostLog>) -> Arc<Self> {
        let brc185 = Brc185State::open(user_data_dir.clone());
        Arc::new(Self {
            user_data_dir,
            log,
            push: Mutex::new(None),
            direct_handler: Mutex::new(None),
            direct_device_peer_handler: Mutex::new(None),
            status: Mutex::new(BridgeStatusState {
                device_peer_port: DEVICE_PEER_PORT,
                ..Default::default()
            }),
            bound_endpoints: Mutex::new(BoundEndpoints::default()),
            brc185,
            servers: Mutex::new(None),
            device_peer_port: Mutex::new(DEVICE_PEER_PORT),
            device_peer: Mutex::new(DevicePeerState::default()),
            renderer_ready: Mutex::new(false),
            renderer_ready_cv: Condvar::new(),
            prompt_open: AtomicBool::new(false),
            next_brc100_id: AtomicU64::new(1),
            next_peer_id: AtomicU64::new(1),
            pending_brc100: Mutex::new(HashMap::new()),
            pending_peer: Mutex::new(HashMap::new()),
            spend_ledger: SpendLedger::default(),
        })
    }

    pub fn set_push_handler<F>(&self, f: F)
    where
        F: Fn(&str, Value) + Send + Sync + 'static,
    {
        *self.push.lock().unwrap() = Some(Arc::new(f));
    }

    /// Install an in-process Rust BRC-100 request handler (used by the pure-Rust
    /// `handcash-native` desktop app so requests never round-trip through a WebView).
    pub fn set_direct_handler<F>(&self, f: F)
    where
        F: Fn(&str, &str, &HashMap<String, String>, &str) -> BridgeReply + Send + Sync + 'static,
    {
        *self.direct_handler.lock().unwrap() = Some(Arc::new(f));
    }

    /// Install an in-process Rust LAN device-peer request handler (`/handcash-device/v1/*`)
    /// so `handcash-native` answers paired devices directly without waiting on a WebView.
    pub fn set_direct_device_peer_handler<F>(&self, f: F)
    where
        F: Fn(&str, &str, &HashMap<String, String>, &str) -> BridgeReply + Send + Sync + 'static,
    {
        *self.direct_device_peer_handler.lock().unwrap() = Some(Arc::new(f));
    }

    /// Update the active internal account context for BRC-185 Section 6 epoch invalidation.
    /// Any change immediately retires all live HTTP epoch bindings with `cause: account-changed`.
    pub fn set_account_context(&self, context: Option<String>) {
        self.brc185.set_account_context(context);
    }

    /// Rotate persisted BRC-185 continuity keys (e.g. on wallet reset) and retire active bindings.
    pub fn reset_brc185_continuity(&self) {
        self.brc185.reset_continuity();
    }

    fn emit(&self, channel: &str, payload: Value) {
        if let Some(cb) = self.push.lock().unwrap().clone() {
            cb(channel, payload);
        }
    }

    pub fn status_snapshot(&self) -> Value {
        let s = self.status.lock().unwrap();
        json!({
            "online": s.online,
            "httpUrl": s.http_url,
            "httpsUrl": s.https_url,
            "devicePeerPort": s.device_peer_port,
            "devicePeerLanUrls": s.device_peer_lan_urls,
            "devicePeerOnline": s.device_peer_online,
            "error": s.error,
        })
    }

    /// Configure the port used when the on-demand LAN device-peer listener binds
    /// (defaults to `DEVICE_PEER_PORT` = 3340; pass `0` for an ephemeral OS port in tests).
    pub fn set_device_peer_port(&self, port: u16) {
        *self.device_peer_port.lock().unwrap() = port;
        let mut s = self.status.lock().unwrap();
        if !s.device_peer_online {
            s.device_peer_port = port;
        }
    }

    pub fn is_device_peer_online(&self) -> bool {
        self.status.lock().unwrap().device_peer_online
    }

    pub fn device_peer_lan_urls(&self) -> Vec<String> {
        self.status.lock().unwrap().device_peer_lan_urls.clone()
    }

    pub fn device_peer_bound_port(&self) -> u16 {
        self.status.lock().unwrap().device_peer_port
    }

    /// Bind the LAN device-peer listener (`0.0.0.0:3340`, or the configured port)
    /// on demand for the lifetime of the returned [`DevicePeerLease`].
    /// Multiple overlapping leases share one listener; dropping the last lease
    /// shuts the listener down immediately.
    pub fn acquire_device_peer_lease(self: &Arc<Self>) -> DevicePeerLease {
        let should_emit = {
            let mut dp = self.device_peer.lock().unwrap();
            dp.active_leases += 1;
            if dp.listener.is_none() {
                let target_port = *self.device_peer_port.lock().unwrap();
                match TcpListener::bind(("0.0.0.0", target_port)) {
                    Ok(listener) => {
                        let bound_addr = listener.local_addr().ok();
                        let bound_port = bound_addr.map(|a| a.port()).unwrap_or(target_port);
                        let urls: Vec<String> = list_lan_ipv4_addresses()
                            .into_iter()
                            .map(|ip| format!("http://{ip}:{bound_port}"))
                            .collect();
                        let running = Arc::new(AtomicBool::new(true));
                        let handle = self.spawn_device_peer_listener(listener, &running);
                        dp.listener = Some(RunningDevicePeer {
                            running,
                            addr: bound_addr,
                            thread: Some(handle),
                        });
                        self.log.append(
                            "info",
                            "device-peer",
                            &format!(
                                "listening on 0.0.0.0:{bound_port} (on-demand; {} LAN addr)",
                                urls.len()
                            ),
                        );
                        let mut s = self.status.lock().unwrap();
                        s.device_peer_port = bound_port;
                        s.device_peer_lan_urls = urls;
                        s.device_peer_online = true;
                        true
                    }
                    Err(e) => {
                        self.log.append(
                            "warn",
                            "device-peer",
                            &format!("Device peer server failed: {e}"),
                        );
                        let mut s = self.status.lock().unwrap();
                        s.device_peer_port = target_port;
                        s.device_peer_lan_urls.clear();
                        s.device_peer_online = false;
                        true
                    }
                }
            } else {
                false
            }
        };
        if should_emit {
            self.emit("bridge-status", self.status_snapshot());
        }
        DevicePeerLease {
            bridge: Arc::clone(self),
            released: false,
        }
    }

    fn release_device_peer_lease(&self) {
        let stopped = {
            let mut dp = self.device_peer.lock().unwrap();
            dp.active_leases = dp.active_leases.saturating_sub(1);
            if dp.active_leases == 0 {
                if let Some(peer) = dp.listener.take() {
                    self.stop_device_peer_locked(peer);
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        if stopped {
            self.emit("bridge-status", self.status_snapshot());
        }
    }

    fn stop_device_peer_locked(&self, peer: RunningDevicePeer) {
        peer.running.store(false, Ordering::Relaxed);
        if let Some(addr) = peer.addr {
            let wake = match addr.ip() {
                IpAddr::V4(v4) if v4.is_unspecified() => {
                    SocketAddr::from(([127, 0, 0, 1], addr.port()))
                }
                _ => addr,
            };
            let _ = TcpStream::connect_timeout(&wake, Duration::from_millis(100));
        }
        if let Some(handle) = peer.thread {
            let _ = handle.join();
        }
        let mut pending = self.pending_peer.lock().unwrap();
        for (_, tx) in pending.drain() {
            let _ = tx.send(Err("DEVICE_PEER_SHUTDOWN".into()));
        }
        drop(pending);
        let configured_port = *self.device_peer_port.lock().unwrap();
        {
            let mut s = self.status.lock().unwrap();
            s.device_peer_online = false;
            s.device_peer_port = configured_port;
            s.device_peer_lan_urls.clear();
        }
        self.log
            .append("info", "device-peer", "stopped on-demand listener");
    }

    pub fn mark_renderer_ready(&self) {
        let mut ready = self.renderer_ready.lock().unwrap();
        let was_ready = *ready;
        *ready = true;
        self.renderer_ready_cv.notify_all();
        drop(ready);
        if !was_ready {
            self.emit("bridge-status", self.status_snapshot());
        }
    }

    pub fn set_prompt_open(&self, open: bool) {
        self.prompt_open.store(open, Ordering::Relaxed);
    }

    pub fn deliver_http_response(&self, payload: &Value) {
        let Some(request_id) = payload.get("request_id").and_then(|v| v.as_u64()) else {
            return;
        };
        let status = payload
            .get("status")
            .and_then(|v| v.as_u64())
            .and_then(|s| u16::try_from(s).ok())
            .unwrap_or(200);
        let body = match payload.get("body") {
            Some(Value::String(s)) => s.clone(),
            Some(other) if !other.is_null() => other.to_string(),
            _ => String::new(),
        };
        let reply = BridgeReply { status, body };
        self.spend_ledger.settle(request_id, reply.clone());
        let pending = self.pending_brc100.lock().unwrap().remove(&request_id);
        match pending {
            Some(entry) => {
                let _ = entry.tx.send(Ok(reply));
            }
            None => {
                self.log.append(
                    "warn",
                    "brc100",
                    &format!(
                        "[HTTP] late renderer reply request_id={request_id} status={status} — HTTP call already answered"
                    ),
                );
            }
        }
    }

    pub fn deliver_device_peer_response(&self, payload: &Value) {
        let Some(request_id) = payload.get("request_id").and_then(|v| v.as_u64()) else {
            return;
        };
        let status = payload
            .get("status")
            .and_then(|v| v.as_u64())
            .and_then(|s| u16::try_from(s).ok())
            .unwrap_or(200);
        let body = match payload.get("body") {
            Some(Value::String(s)) => s.clone(),
            Some(other) if !other.is_null() => other.to_string(),
            _ => String::new(),
        };
        if let Some(tx) = self.pending_peer.lock().unwrap().remove(&request_id) {
            let _ = tx.send(Ok(BridgeReply { status, body }));
        }
    }

    pub fn start_if_needed(self: &Arc<Self>) {
        self.start_with_ports(BRC100_HTTP_PORT, BRC100_HTTPS_PORT, DEVICE_PEER_PORT, true);
    }

    pub fn start_with_ports(
        self: &Arc<Self>,
        http_port: u16,
        https_port: u16,
        peer_port: u16,
        bind_ipv6: bool,
    ) {
        {
            if self.servers.lock().unwrap().is_some() {
                return;
            }
        }

        let tls_config = match tls_cert::load_or_create_cert(&self.user_data_dir)
            .and_then(|m| tls_cert::build_server_config(&m.cert_der, &m.key_der))
        {
            Ok(cfg) => cfg,
            Err(e) => {
                let msg = format!("TLS certificate error: {e}");
                self.log.append("error", "brc100", &msg);
                let mut s = self.status.lock().unwrap();
                s.online = false;
                s.error = Some(msg);
                drop(s);
                self.emit("bridge-status", self.status_snapshot());
                return;
            }
        };

        let (https_v4, https_v6, actual_https_port) =
            match Self::bind_loopback_ascending(https_port, bind_ipv6) {
                Ok(bound) => bound,
                Err(e) => {
                    let msg = if e.kind() == std::io::ErrorKind::AddrInUse {
                        format!("BRC-100 HTTPS ports {https_port}..={} are all in use", https_port.saturating_add(BRC185_DEFAULT_PORT_OFFSETS))
                    } else {
                        format!("BRC-100 HTTPS bind failed: {e}")
                    };
                    self.log.append("error", "brc100", &msg);
                    let mut s = self.status.lock().unwrap();
                    s.online = false;
                    s.error = Some(msg);
                    drop(s);
                    self.emit("bridge-status", self.status_snapshot());
                    return;
                }
            };

        let (http_v4, http_v6, actual_http_port) =
            match Self::bind_loopback_ascending(http_port, bind_ipv6) {
                Ok(bound) => bound,
                Err(e) => {
                    let msg = if e.kind() == std::io::ErrorKind::AddrInUse {
                        format!("BRC-100 HTTP ports {http_port}..={} are all in use", http_port.saturating_add(BRC185_DEFAULT_PORT_OFFSETS))
                    } else {
                        format!("BRC-100 HTTP bind failed: {e}")
                    };
                    self.log.append("error", "brc100", &msg);
                    let mut s = self.status.lock().unwrap();
                    s.online = false;
                    s.error = Some(msg);
                    drop(s);
                    self.emit("bridge-status", self.status_snapshot());
                    return;
                }
            };

        let https_has_ipv6 = https_v6.is_some();
        let http_has_ipv6 = http_v6.is_some();
        {
            let mut ep = self.bound_endpoints.lock().unwrap();
            ep.http_port = actual_http_port;
            ep.http_has_ipv6 = http_has_ipv6;
            ep.https_port = actual_https_port;
            ep.https_has_ipv6 = https_has_ipv6;
        }

        let running = Arc::new(AtomicBool::new(true));
        let mut addrs = Vec::new();
        let mut threads = Vec::new();

        // Spawn IPv4 HTTPS + HTTP listeners.
        self.spawn_brc100_listener(https_v4, Some(Arc::clone(&tls_config)), &running, &mut addrs, &mut threads);
        self.spawn_brc100_listener(http_v4, None, &running, &mut addrs, &mut threads);

        self.log.append(
            "info",
            "brc100",
            &format!("BRC-100 HTTPS on https://127.0.0.1:{actual_https_port}"),
        );
        self.log.append(
            "info",
            "brc100",
            &format!("BRC-100 HTTP on http://127.0.0.1:{actual_http_port}"),
        );

        // Spawn matching IPv6 loopback listeners when reserved on the same ports.
        if let Some(l) = https_v6 {
            self.spawn_brc100_listener(l, Some(Arc::clone(&tls_config)), &running, &mut addrs, &mut threads);
            self.log
                .append("info", "brc100", &format!("BRC-100 also on [::1]:{actual_https_port}"));
        }
        if let Some(l) = http_v6 {
            self.spawn_brc100_listener(l, None, &running, &mut addrs, &mut threads);
            self.log
                .append("info", "brc100", &format!("BRC-100 also on [::1]:{actual_http_port}"));
        }

        // Record the configured LAN device-peer port; 0.0.0.0:<port> is bound only on demand
        // while a scan-login or LAN device-pairing session holds a DevicePeerLease.
        *self.device_peer_port.lock().unwrap() = peer_port;

        *self.servers.lock().unwrap() = Some(RunningServers {
            running,
            addrs,
            threads,
        });

        {
            let mut s = self.status.lock().unwrap();
            s.online = true;
            s.http_url = format!("http://127.0.0.1:{actual_http_port}");
            s.https_url = format!("https://127.0.0.1:{actual_https_port}");
            if !s.device_peer_online {
                s.device_peer_port = peer_port;
                s.device_peer_lan_urls.clear();
            }
            s.error = None;
        }
        self.emit("bridge-status", self.status_snapshot());
    }

    pub fn stop(&self) {
        self.prompt_open.store(false, Ordering::Relaxed);
        self.brc185.clear_all_bindings();
        self.fail_all_pending("WALLET_BRIDGE_UNAVAILABLE: HTTP server shutting down");
        if let Some(srv) = self.servers.lock().unwrap().take() {
            srv.running.store(false, Ordering::Relaxed);
            for addr in &srv.addrs {
                let wake = match addr.ip() {
                    IpAddr::V4(v4) if v4.is_unspecified() => {
                        SocketAddr::from(([127, 0, 0, 1], addr.port()))
                    }
                    _ => *addr,
                };
                let _ = TcpStream::connect_timeout(&wake, Duration::from_millis(100));
            }
            for handle in srv.threads {
                let _ = handle.join();
            }
        }
        {
            let mut dp = self.device_peer.lock().unwrap();
            if let Some(peer) = dp.listener.take() {
                self.stop_device_peer_locked(peer);
            }
        }
        {
            let mut s = self.status.lock().unwrap();
            s.online = false;
            s.device_peer_online = false;
            s.device_peer_lan_urls.clear();
        }
        self.emit("bridge-status", self.status_snapshot());
    }

    fn fail_all_pending(&self, reason: &str) {
        self.spend_ledger.lose_all(bridge_error_reply(
            &format!(
                "WALLET_BRIDGE_PENDING: the wallet stopped ({reason}) while a spend was in it — it may have completed; reconcile before retrying"
            ),
            "",
        ));
        let mut brc = self.pending_brc100.lock().unwrap();
        for (_, entry) in brc.drain() {
            let msg = if is_spend_method_path(&entry.path) {
                format!(
                    "WALLET_BRIDGE_PENDING: {} {} was in the wallet when it stopped ({reason}) — it may have completed; reconcile before retrying",
                    entry.method, entry.path
                )
            } else {
                reason.to_string()
            };
            let _ = entry.tx.send(Err(msg));
        }
        let mut peer = self.pending_peer.lock().unwrap();
        for (_, tx) in peer.drain() {
            let _ = tx.send(Err("DEVICE_PEER_SHUTDOWN".into()));
        }
    }

    fn wait_renderer_ready(&self) -> Result<(), String> {
        let mut ready = self.renderer_ready.lock().unwrap();
        if *ready {
            return Ok(());
        }
        let deadline = Instant::now() + RENDERER_READY_WAIT;
        while !*ready {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                return Err(
                    "WALLET_BRIDGE_UNAVAILABLE: wallet window is still loading (renderer-not-ready)"
                        .into(),
                );
            };
            let (guard, timeout_res) = self.renderer_ready_cv.wait_timeout(ready, rem).unwrap();
            ready = guard;
            if timeout_res.timed_out() && !*ready {
                return Err(
                    "WALLET_BRIDGE_UNAVAILABLE: wallet window is still loading (renderer-not-ready)"
                        .into(),
                );
            }
        }
        Ok(())
    }

    /// BRC-185 Section 4.1 ascending localhost allocation.
    /// Attempts exclusive bind at `start_port` and increments on `AddrInUse` up to the default
    /// discovery offset ceiling (63). When `bind_ipv6` is true, reserves both `127.0.0.1` and
    /// `[::1]` on the same port; if `[::1]` returns `AddrInUse`, advances to the next port so
    /// `localhost` never splits traffic across two wallets.
    fn bind_loopback_ascending(
        start_port: u16,
        bind_ipv6: bool,
    ) -> std::io::Result<(TcpListener, Option<TcpListener>, u16)> {
        if start_port == 0 {
            let v4 = TcpListener::bind(("127.0.0.1", 0))?;
            let port = v4.local_addr()?.port();
            let v6 = if bind_ipv6 {
                TcpListener::bind(("::1", port)).ok()
            } else {
                None
            };
            return Ok((v4, v6, port));
        }
        let mut last_err = None;
        for offset in 0..=BRC185_DEFAULT_PORT_OFFSETS {
            let Some(port) = start_port.checked_add(offset) else {
                break;
            };
            let v4 = match TcpListener::bind(("127.0.0.1", port)) {
                Ok(l) => l,
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                    last_err = Some(e);
                    continue;
                }
                Err(e) => return Err(e),
            };
            if !bind_ipv6 {
                return Ok((v4, None, port));
            }
            match TcpListener::bind(("::1", port)) {
                Ok(v6) => return Ok((v4, Some(v6), port)),
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                    // Another listener holds [::1]:port — release IPv4 and try the next port.
                    drop(v4);
                    last_err = Some(e);
                    continue;
                }
                Err(_) => {
                    // IPv6 loopback not available on this host; advertise 127.0.0.1 explicitly.
                    return Ok((v4, None, port));
                }
            }
        }
        Err(last_err.unwrap_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::AddrInUse, "no free loopback port")
        }))
    }

    fn spawn_brc100_listener(
        self: &Arc<Self>,
        listener: TcpListener,
        tls: Option<Arc<ServerConfig>>,
        running: &Arc<AtomicBool>,
        addrs: &mut Vec<SocketAddr>,
        threads: &mut Vec<thread::JoinHandle<()>>,
    ) {
        let local_port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
        if let Ok(addr) = listener.local_addr() {
            addrs.push(addr);
        }
        let run_flag = Arc::clone(running);
        let this = Arc::clone(self);
        let handle = thread::spawn(move || {
            while run_flag.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if !run_flag.load(Ordering::Relaxed) {
                            break;
                        }
                        let bridge = Arc::clone(&this);
                        let tls_cfg = tls.clone();
                        let conn_run = Arc::clone(&run_flag);
                        thread::spawn(move || {
                            let _ = stream.set_nodelay(true);
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
                            let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
                            if let Some(cfg) = tls_cfg {
                                let Ok(conn) = ServerConnection::new(cfg) else {
                                    return;
                                };
                                let mut tls_stream = StreamOwned::new(conn, stream);
                                bridge.handle_brc100_stream(&mut tls_stream, &conn_run, true, local_port);
                            } else {
                                let mut plain = stream;
                                bridge.handle_brc100_stream(&mut plain, &conn_run, false, local_port);
                            }
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => {
                        if !run_flag.load(Ordering::Relaxed) {
                            break;
                        }
                        thread::sleep(Duration::from_millis(25));
                    }
                }
            }
        });
        threads.push(handle);
    }

    fn spawn_device_peer_listener(
        self: &Arc<Self>,
        listener: TcpListener,
        running: &Arc<AtomicBool>,
    ) -> thread::JoinHandle<()> {
        let run_flag = Arc::clone(running);
        let this = Arc::clone(self);
        thread::spawn(move || {
            while run_flag.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        if !run_flag.load(Ordering::Relaxed) {
                            break;
                        }
                        let bridge = Arc::clone(&this);
                        thread::spawn(move || {
                            let _ = stream.set_nodelay(true);
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
                            let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
                            bridge.handle_device_peer_stream(&mut stream);
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => {
                        if !run_flag.load(Ordering::Relaxed) {
                            break;
                        }
                        thread::sleep(Duration::from_millis(25));
                    }
                }
            }
        })
    }

    fn handle_brc100_stream<S: Read + Write>(&self, stream: &mut S, running: &AtomicBool, is_https: bool, local_port: u16) {
        let cors = bridge_cors_headers();
        let mut reader = BufReader::new(stream);
        for served in 0..MAX_KEEP_ALIVE_REQUESTS {
            if !running.load(Ordering::Relaxed) {
                return;
            }
            let req = match read_http_request_from_reader(&mut reader, MAX_BRC100_BODY_BYTES) {
                Ok(r) => r,
                Err(ParseError::Eof) => return,
                Err(ParseError::BodyTooLarge) => {
                    let body = with_wallet_failure(
                        413,
                        r#"{"status":"error","code":"BODY_TOO_LARGE","description":"Request body too large"}"#,
                        "",
                    );
                    let _ = write_http_response(
                        reader.get_mut(),
                        413,
                        "application/json",
                        &cors,
                        body.as_bytes(),
                    );
                    return;
                }
                Err(ParseError::BadRequest(msg)) => {
                    let body = with_wallet_failure(
                        400,
                        &json!({ "status": "error", "code": "BAD_REQUEST", "description": msg }).to_string(),
                        "",
                    );
                    let _ = write_http_response(
                        reader.get_mut(),
                        400,
                        "application/json",
                        &cors,
                        body.as_bytes(),
                    );
                    return;
                }
            };

            let keep_alive =
                req.keep_alive && served + 1 < MAX_KEEP_ALIVE_REQUESTS && running.load(Ordering::Relaxed);

            self.log
                .append("info", "brc100", &format!("[HTTP] {} {}", req.method, req.path));

            let write_res = if Self::is_brc185_path(&req.path) {
                self.handle_brc185_request(reader.get_mut(), &req, is_https, local_port, keep_alive)
            } else {
                // Legacy routes enforce loopback Host validation and strict exact-origin CORS reflection
                // (never wildcard `*`, never opaque `Origin: null`).
                if let Err(msg) = validate_loopback_host_header(
                    req.headers.get("host").map(String::as_str),
                    0,
                    is_https,
                ) {
                    let body = with_wallet_failure(
                        403,
                        &json!({
                            "status": "error",
                            "code": "INVALID_HOST",
                            "description": msg,
                        })
                        .to_string(),
                        &req.path,
                    );
                    write_http_response_with_connection(
                        reader.get_mut(),
                        403,
                        "application/json",
                        &cors,
                        body.as_bytes(),
                        keep_alive,
                    )
                } else {
                    let validated_origin = match req.headers.get("origin") {
                        Some(raw_origin) => match validate_bridge_origin(raw_origin) {
                            Some(valid) => Ok(Some(valid)),
                            None => Err(()),
                        },
                        None => Ok(None),
                    };
                    match validated_origin {
                        Err(()) => {
                            let body = with_wallet_failure(
                                403,
                                &json!({
                                    "status": "error",
                                    "code": "INVALID_ORIGIN",
                                    "description": "Invalid or opaque Origin header",
                                })
                                .to_string(),
                                &req.path,
                            );
                            write_http_response_with_connection(
                                reader.get_mut(),
                                403,
                                "application/json",
                                &cors,
                                body.as_bytes(),
                                keep_alive,
                            )
                        }
                        Ok(ref origin_opt) => {
                            let cors_owned = bridge_cors_headers_for_origin(origin_opt.as_deref());
                            let cors_refs: Vec<(&str, &str)> = cors_owned
                                .iter()
                                .map(|(k, v)| (*k, v.as_str()))
                                .collect();
                            if req.method == "OPTIONS" {
                                write_http_response_with_connection(
                                    reader.get_mut(),
                                    200,
                                    "text/plain; charset=utf-8",
                                    &cors_refs,
                                    b"OK",
                                    keep_alive,
                                )
                            } else if req.method == "GET" && req.path == "/manifest.json" {
                                let body = manifest_json();
                                write_http_response_with_connection(
                                    reader.get_mut(),
                                    200,
                                    "application/json",
                                    &cors_refs,
                                    body.as_bytes(),
                                    keep_alive,
                                )
                            } else if req.method == "GET" && req.path == "/health" {
                                let body = health_json();
                                write_http_response_with_connection(
                                    reader.get_mut(),
                                    200,
                                    "application/json",
                                    &cors_refs,
                                    body.as_bytes(),
                                    keep_alive,
                                )
                            } else if req.method != "POST" {
                                let body = with_wallet_failure(
                                    405,
                                    &json!({
                                        "status": "error",
                                        "code": "METHOD_NOT_ALLOWED",
                                        "description": format!("HTTP {} is not allowed for {}; use POST.", req.method, req.path),
                                    })
                                    .to_string(),
                                    &req.path,
                                );
                                let mut headers = cors_refs.clone();
                                headers.push(("Allow", "POST, OPTIONS"));
                                write_http_response_with_connection(
                                    reader.get_mut(),
                                    405,
                                    "application/json",
                                    &headers,
                                    body.as_bytes(),
                                    keep_alive,
                                )
                            } else {
                                let reply = self.dispatch_brc100_request(&req);
                                let final_body = with_wallet_failure(reply.status, &reply.body, &req.path);
                                write_http_response_with_connection(
                                    reader.get_mut(),
                                    reply.status,
                                    "application/json",
                                    &cors_refs,
                                    final_body.as_bytes(),
                                    keep_alive,
                                )
                            }
                        }
                    }
                }
            };

            if !keep_alive || write_res.is_err() {
                return;
            }
        }
    }

    fn is_brc185_path(path: &str) -> bool {
        path == "/.well-known/brc-wallet"
            || path == "/.well-known/brc-wallet/connect"
            || path.starts_with("/.well-known/brc-wallet/connect/")
            || path.starts_with("/brc185/v1/rpc/")
    }

    fn build_brc185_descriptor(
        &self,
        identity: &ContinuityIdentity,
        responding_host: &str,
        responding_port: u16,
        responding_https: bool,
    ) -> WalletDescriptor {
        let ep = self.bound_endpoints.lock().unwrap().clone();
        let mut endpoints = Vec::new();
        if ep.http_port != 0 {
            let host = if !responding_https {
                responding_host
            } else if ep.http_has_ipv6 {
                "localhost"
            } else {
                "127.0.0.1"
            };
            endpoints.push(EndpointRecord {
                id: "http-json".to_string(),
                endpoint_type: "http-json".to_string(),
                address: format!("http://{host}:{}", ep.http_port),
            });
        }
        if ep.https_port != 0 {
            let host = if responding_https {
                responding_host
            } else if ep.https_has_ipv6 {
                "localhost"
            } else {
                "127.0.0.1"
            };
            endpoints.push(EndpointRecord {
                id: "https-json".to_string(),
                endpoint_type: "https-json".to_string(),
                address: format!("https://{host}:{}", ep.https_port),
            });
        }
        if endpoints.is_empty() && responding_port != 0 {
            let (scheme, id, ty) = if responding_https {
                ("https", "https-json", "https-json")
            } else {
                ("http", "http-json", "http-json")
            };
            endpoints.push(EndpointRecord {
                id: id.to_string(),
                endpoint_type: ty.to_string(),
                address: format!("{scheme}://{responding_host}:{responding_port}"),
            });
        }
        WalletDescriptor {
            version: 1,
            instance_id: identity.instance_id.clone(),
            name: BRC185_NAME.to_string(),
            instance_label: String::new(),
            icon: None,
            vendor: BRC185_VENDOR.to_string(),
            continuity_key: identity.continuity_key.clone(),
            endpoints,
        }
    }

    fn write_brc185_response<S: Read + Write>(
        stream: &mut S,
        status: u16,
        cors_origin: Option<&str>,
        is_preflight: bool,
        body: &[u8],
        keep_alive: bool,
    ) -> std::io::Result<()> {
        let owned = brc185_response_headers(cors_origin, is_preflight);
        let refs: Vec<(&str, &str)> = owned.iter().map(|(k, v)| (*k, v.as_str())).collect();
        write_http_response_with_connection(
            stream,
            status,
            "application/json",
            &refs,
            body,
            keep_alive,
        )
    }

    fn handle_brc185_request<S: Read + Write>(
        &self,
        stream: &mut S,
        req: &HttpRequest,
        is_https: bool,
        local_port: u16,
        keep_alive: bool,
    ) -> std::io::Result<()> {
        let responding_host = match validate_loopback_host_header(
            req.headers.get("host").map(String::as_str),
            local_port,
            is_https,
        ) {
            Ok(h) => h,
            Err(msg) => {
                let body = serde_json::to_string(&ConnectionError::protocol_error(msg, None)).unwrap();
                return Self::write_brc185_response(stream, 403, None, false, body.as_bytes(), keep_alive);
            }
        };

        if req.method == "OPTIONS" {
            if let Some(raw_origin) = req.headers.get("origin") {
                let Some(valid_origin) = validate_web_origin(raw_origin) else {
                    let body = serde_json::to_string(&ConnectionError::protocol_error(
                        "Invalid or opaque Origin header",
                        None,
                    ))
                    .unwrap();
                    return Self::write_brc185_response(stream, 403, None, false, body.as_bytes(), keep_alive);
                };
                return Self::write_brc185_response(stream, 204, Some(&valid_origin), true, b"", keep_alive);
            }
            return Self::write_brc185_response(stream, 204, None, true, b"", keep_alive);
        }

        let ctx = match resolve_caller_context(&req.headers) {
            Ok(c) => c,
            Err(err) => {
                return Self::write_brc185_response(stream, err.status, None, false, err.body.as_bytes(), keep_alive);
            }
        };
        let cors = ctx.cors_origin.as_deref();

        if req.path == "/.well-known/brc-wallet" {
            if req.method != "GET" {
                let body = serde_json::to_string(&ConnectionError::protocol_error(
                    "Use GET for /.well-known/brc-wallet",
                    None,
                ))
                .unwrap();
                return Self::write_brc185_response(stream, 405, cors, false, body.as_bytes(), keep_alive);
            }
            let Some(challenge) = extract_query_param(req.query.as_deref(), "challenge") else {
                let body = serde_json::to_string(&ConnectionError::protocol_error(
                    "Missing challenge query parameter",
                    None,
                ))
                .unwrap();
                return Self::write_brc185_response(stream, 400, cors, false, body.as_bytes(), keep_alive);
            };
            if decode_b64url_exact(&challenge, 32).is_err() {
                let body = serde_json::to_string(&ConnectionError::protocol_error(
                    "challenge must be 32-byte canonical unpadded base64url",
                    None,
                ))
                .unwrap();
                return Self::write_brc185_response(stream, 400, cors, false, body.as_bytes(), keep_alive);
            }
            let identity = self.brc185.identity_for_context(&ctx.application_context);
            let descriptor =
                self.build_brc185_descriptor(&identity, &responding_host, local_port, is_https);
            return match sign_descriptor_proof(
                &ctx.application_context,
                &challenge,
                &descriptor,
                &identity.seed,
            ) {
                Ok(proof) => {
                    let body = serde_json::to_string(&proof).unwrap();
                    Self::write_brc185_response(stream, 200, cors, false, body.as_bytes(), keep_alive)
                }
                Err(msg) => {
                    let body = serde_json::to_string(&ConnectionError::protocol_error(msg, None)).unwrap();
                    Self::write_brc185_response(stream, 500, cors, false, body.as_bytes(), keep_alive)
                }
            };
        }

        if req.path == "/.well-known/brc-wallet/connect" {
            if req.method != "POST" {
                let body = serde_json::to_string(&ConnectionError::protocol_error(
                    "Use POST for /.well-known/brc-wallet/connect",
                    None,
                ))
                .unwrap();
                return Self::write_brc185_response(stream, 405, cors, false, body.as_bytes(), keep_alive);
            }
            let parsed = match parse_strict_json(&req.body) {
                Ok(Value::Object(map)) => map,
                Ok(_) => {
                    let body = serde_json::to_string(&ConnectionError::protocol_error(
                        "Connect body must be a JSON object",
                        None,
                    ))
                    .unwrap();
                    return Self::write_brc185_response(stream, 400, cors, false, body.as_bytes(), keep_alive);
                }
                Err(msg) => {
                    let body = serde_json::to_string(&ConnectionError::protocol_error(msg, None)).unwrap();
                    return Self::write_brc185_response(stream, 400, cors, false, body.as_bytes(), keep_alive);
                }
            };
            // BRC-185 Section 3 & 4.1: reject unknown fields.
            let exact_keys = parsed.len() == 4
                && parsed.contains_key("epoch")
                && parsed.contains_key("challenge")
                && parsed.contains_key("instanceId")
                && parsed.contains_key("continuityKey");
            if !exact_keys {
                let body = serde_json::to_string(&ConnectionError::protocol_error(
                    "Connect body must contain exactly epoch, challenge, instanceId, and continuityKey",
                    None,
                ))
                .unwrap();
                return Self::write_brc185_response(stream, 400, cors, false, body.as_bytes(), keep_alive);
            }
            let (Some(epoch), Some(challenge), Some(instance_id), Some(continuity_key)) = (
                parsed.get("epoch").and_then(Value::as_str),
                parsed.get("challenge").and_then(Value::as_str),
                parsed.get("instanceId").and_then(Value::as_str),
                parsed.get("continuityKey").and_then(Value::as_str),
            ) else {
                let body = serde_json::to_string(&ConnectionError::protocol_error(
                    "Connect fields must all be strings",
                    None,
                ))
                .unwrap();
                return Self::write_brc185_response(stream, 400, cors, false, body.as_bytes(), keep_alive);
            };
            if decode_b64url_exact(challenge, 32).is_err() {
                let body = serde_json::to_string(&ConnectionError::protocol_error(
                    "challenge must be 32-byte canonical unpadded base64url",
                    Some(epoch.to_string()),
                ))
                .unwrap();
                return Self::write_brc185_response(stream, 400, cors, false, body.as_bytes(), keep_alive);
            }
            let identity = match self.brc185.bind_epoch(
                &ctx.application_context,
                epoch,
                instance_id,
                continuity_key,
            ) {
                Ok(id) => id,
                Err(conn_err) => {
                    let status = if conn_err.code == "PROTOCOL_ERROR" { 400 } else { 412 };
                    let body = serde_json::to_string(&conn_err).unwrap();
                    return Self::write_brc185_response(stream, status, cors, false, body.as_bytes(), keep_alive);
                }
            };
            let descriptor =
                self.build_brc185_descriptor(&identity, &responding_host, local_port, is_https);
            return match sign_connect_proof(
                &ctx.application_context,
                epoch,
                challenge,
                &descriptor,
                &identity.seed,
            ) {
                Ok(proof) => {
                    let body = serde_json::to_string(&proof).unwrap();
                    Self::write_brc185_response(stream, 200, cors, false, body.as_bytes(), keep_alive)
                }
                Err(msg) => {
                    let body = serde_json::to_string(&ConnectionError::protocol_error(
                        msg,
                        Some(epoch.to_string()),
                    ))
                    .unwrap();
                    Self::write_brc185_response(stream, 500, cors, false, body.as_bytes(), keep_alive)
                }
            };
        }

        if let Some(path_epoch) = req.path.strip_prefix("/.well-known/brc-wallet/connect/") {
            if req.method != "DELETE" {
                let body = serde_json::to_string(&ConnectionError::protocol_error(
                    "Use DELETE for /.well-known/brc-wallet/connect/<epoch>",
                    None,
                ))
                .unwrap();
                return Self::write_brc185_response(stream, 405, cors, false, body.as_bytes(), keep_alive);
            }
            let (Some(epoch), Some(instance_id), Some(continuity_key)) = (
                req.headers.get("brc-185-epoch").map(String::as_str),
                req.headers.get("brc-185-instance").map(String::as_str),
                req.headers.get("brc-185-key").map(String::as_str),
            ) else {
                let body = serde_json::to_string(&ConnectionError::provider_changed(
                    "Missing BRC-185 binding headers",
                    Some(path_epoch.to_string()),
                    None,
                ))
                .unwrap();
                return Self::write_brc185_response(stream, 412, cors, false, body.as_bytes(), keep_alive);
            };
            if epoch != path_epoch {
                let body = serde_json::to_string(&ConnectionError::provider_changed(
                    "BRC-185-Epoch header does not match path epoch",
                    Some(path_epoch.to_string()),
                    None,
                ))
                .unwrap();
                return Self::write_brc185_response(stream, 412, cors, false, body.as_bytes(), keep_alive);
            }
            return match self.brc185.close_binding(
                &ctx.application_context,
                epoch,
                instance_id,
                continuity_key,
            ) {
                Ok(()) => Self::write_brc185_response(stream, 204, cors, false, b"", keep_alive),
                Err(conn_err) => {
                    let body = serde_json::to_string(&conn_err).unwrap();
                    Self::write_brc185_response(stream, 412, cors, false, body.as_bytes(), keep_alive)
                }
            };
        }

        if let Some(method_name) = req.path.strip_prefix("/brc185/v1/rpc/") {
            if req.method != "POST" {
                let body = serde_json::to_string(&ConnectionError::protocol_error(
                    "Use POST for /brc185/v1/rpc/<methodName>",
                    None,
                ))
                .unwrap();
                return Self::write_brc185_response(stream, 405, cors, false, body.as_bytes(), keep_alive);
            }
            if !is_canonical_brc100_method(method_name) {
                let body = serde_json::to_string(&ConnectionError::protocol_error(
                    "Unknown BRC-100 method",
                    None,
                ))
                .unwrap();
                return Self::write_brc185_response(stream, 404, cors, false, body.as_bytes(), keep_alive);
            }
            let (Some(epoch), Some(instance_id), Some(continuity_key)) = (
                req.headers.get("brc-185-epoch").map(String::as_str),
                req.headers.get("brc-185-instance").map(String::as_str),
                req.headers.get("brc-185-key").map(String::as_str),
            ) else {
                let body = serde_json::to_string(&ConnectionError::provider_changed(
                    "Missing BRC-185 binding headers",
                    None,
                    None,
                ))
                .unwrap();
                return Self::write_brc185_response(stream, 412, cors, false, body.as_bytes(), keep_alive);
            };
            if let Err(conn_err) = self.brc185.validate_rpc_binding(
                &ctx.application_context,
                epoch,
                instance_id,
                continuity_key,
            ) {
                let body = serde_json::to_string(&conn_err).unwrap();
                return Self::write_brc185_response(stream, 412, cors, false, body.as_bytes(), keep_alive);
            }
            if !req.body.is_empty() {
                match parse_strict_json(&req.body) {
                    Ok(Value::Object(_)) => {}
                    Ok(_) => {
                        let body = serde_json::to_string(&ConnectionError::protocol_error(
                            "BRC-185 RPC body must be a JSON object",
                            Some(epoch.to_string()),
                        ))
                        .unwrap();
                        return Self::write_brc185_response(stream, 400, cors, false, body.as_bytes(), keep_alive);
                    }
                    Err(msg) => {
                        let body = serde_json::to_string(&ConnectionError::protocol_error(
                            msg,
                            Some(epoch.to_string()),
                        ))
                        .unwrap();
                        return Self::write_brc185_response(stream, 400, cors, false, body.as_bytes(), keep_alive);
                    }
                }
            }
            let rpc_req = HttpRequest {
                method: "POST".to_string(),
                path: format!("/{method_name}"),
                query: req.query.clone(),
                headers: req.headers.clone(),
                body: req.body.clone(),
                keep_alive: req.keep_alive,
            };
            let reply = self.dispatch_brc100_request(&rpc_req);
            let final_body = with_wallet_failure(reply.status, &reply.body, &rpc_req.path);
            return Self::write_brc185_response(
                stream,
                reply.status,
                cors,
                false,
                final_body.as_bytes(),
                keep_alive,
            );
        }

        let body = serde_json::to_string(&ConnectionError::protocol_error("Unknown BRC-185 route", None)).unwrap();
        Self::write_brc185_response(stream, 404, cors, false, body.as_bytes(), keep_alive)
    }

    fn dispatch_brc100_request(&self, req: &HttpRequest) -> BridgeReply {
        let request_id = self.next_brc100_id.fetch_add(1, Ordering::Relaxed);
        let body_str = String::from_utf8_lossy(&req.body).into_owned();
        let is_spend_post = req.method == "POST" && is_spend_method_path(&req.path);

        if is_spend_post {
            let origin = req
                .headers
                .get("origin")
                .or_else(|| req.headers.get("originator"))
                .map(String::as_str);
            let key = spend_request_key(origin, &req.path, &body_str);
            match self.spend_ledger.begin(key, request_id) {
                SpendBegin::Replay(reply) => {
                    self.log.append(
                        "warn",
                        "brc100",
                        &format!(
                            "[HTTP] request_id={request_id} {} {} repeats a spend that already ran — answering with that run, not paying again",
                            req.method, req.path
                        ),
                    );
                    return reply;
                }
                SpendBegin::Join { waiter_id, key, rx } => {
                    self.log.append(
                        "warn",
                        "brc100",
                        &format!(
                            "[HTTP] request_id={request_id} {} {} repeats a spend still in the wallet — waiting on that run, not paying again",
                            req.method, req.path
                        ),
                    );
                    let deadline = Duration::from_millis(bridge_deadline_ms(&req.path));
                    return match rx.recv_timeout(deadline) {
                        Ok(reply) => reply,
                        Err(_) => {
                            self.spend_ledger.leave_waiter(&key, waiter_id);
                            let msg = bridge_deadline_message(&req.method, &req.path);
                            self.log
                                .append("warn", "brc100", &format!("[HTTP] bridge error: {msg}"));
                            bridge_error_reply(&msg, &req.path)
                        }
                    };
                }
                SpendBegin::Dispatch => {}
            }
        }

        if let Some(handler) = self.direct_handler.lock().unwrap().clone() {
            let reply = handler(&req.method, &req.path, &req.headers, &body_str);
            self.spend_ledger.settle(request_id, reply.clone());
            self.spend_ledger.done(request_id);
            if reply.status >= 400 {
                self.log.append(
                    "warn",
                    "brc100",
                    &format!(
                        "[HTTP] ← native request_id={request_id} {} {} error: {}",
                        req.method,
                        req.path,
                        summarize_error_body(&reply.body)
                    ),
                );
            }
            return reply;
        }

        if let Err(msg) = self.wait_renderer_ready() {
            self.spend_ledger.done(request_id);
            self.log
                .append("warn", "brc100", &format!("[HTTP] bridge error: {msg}"));
            return bridge_error_reply(&msg, &req.path);
        }

        let (tx, rx) = mpsc::channel();
        self.pending_brc100.lock().unwrap().insert(
            request_id,
            PendingBrc100 {
                tx,
                method: req.method.clone(),
                path: req.path.clone(),
            },
        );

        self.log.append(
            "info",
            "brc100",
            &format!(
                "[HTTP] → renderer request_id={request_id} {} {}",
                req.method, req.path
            ),
        );

        let headers_val: serde_json::Map<String, Value> = req
            .headers
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect();
        self.emit(
            "http-request",
            json!({
                "method": req.method,
                "path": req.path,
                "headers": Value::Object(headers_val),
                "body": body_str,
                "request_id": request_id,
            }),
        );

        let deadline = Duration::from_millis(bridge_deadline_ms(&req.path));
        let mut held_for_prompt = false;
        let outcome = loop {
            match rx.recv_timeout(deadline) {
                Ok(res) => break res,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if self.prompt_open.load(Ordering::Relaxed) {
                        if !held_for_prompt {
                            held_for_prompt = true;
                            self.log.append(
                                "info",
                                "brc100",
                                &format!(
                                    "[HTTP] request_id={request_id} {} deadline held — a permission prompt is open",
                                    req.path
                                ),
                            );
                        }
                        continue;
                    }
                    self.pending_brc100.lock().unwrap().remove(&request_id);
                    self.spend_ledger.orphan(request_id);
                    self.emit(
                        "http-request-cancelled",
                        json!({ "request_id": request_id, "reason": "WALLET_BRIDGE_TIMEOUT" }),
                    );
                    break Err(bridge_deadline_message(&req.method, &req.path));
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.pending_brc100.lock().unwrap().remove(&request_id);
                    self.spend_ledger.orphan(request_id);
                    break Err("WALLET_BRIDGE_UNAVAILABLE: bridge channel closed".into());
                }
            }
        };

        match outcome {
            Ok(reply) => {
                self.log.append(
                    "info",
                    "brc100",
                    &format!("[HTTP] ← renderer request_id={request_id} status={}", reply.status),
                );
                if reply.status >= 400 {
                    self.log.append(
                        "warn",
                        "brc100",
                        &format!(
                            "[HTTP] ← renderer request_id={request_id} {} {} error: {}",
                            req.method,
                            req.path,
                            summarize_error_body(&reply.body)
                        ),
                    );
                }
                self.spend_ledger.done(request_id);
                reply
            }
            Err(msg) => {
                self.log
                    .append("warn", "brc100", &format!("[HTTP] bridge error: {msg}"));
                bridge_error_reply(&msg, &req.path)
            }
        }
    }

    fn handle_device_peer_stream(&self, stream: &mut TcpStream) {
        let req = match read_http_request(&mut *stream, MAX_DEVICE_PEER_BODY_BYTES) {
            Ok(r) => r,
            Err(ParseError::Eof) => return,
            Err(ParseError::BodyTooLarge) => {
                let _ = write_http_response(
                    stream,
                    413,
                    "application/json",
                    &[],
                    br#"{"status":"error","code":"BODY_TOO_LARGE","description":"Request body too large"}"#,
                );
                return;
            }
            Err(ParseError::BadRequest(msg)) => {
                let body = json!({ "status": "error", "code": "BAD_REQUEST", "description": msg })
                    .to_string();
                let _ = write_http_response(stream, 400, "application/json", &[], body.as_bytes());
                return;
            }
        };

        let origin = req.headers.get("origin").map(String::as_str);
        if !device_peer_origin_allowed(origin) {
            self.log.append(
                "warn",
                "device-peer",
                &format!("refused origin {}", origin.unwrap_or("")),
            );
            let _ = write_http_response(
                stream,
                403,
                "application/json",
                &[],
                br#"{"status":"error","code":"ORIGIN_REFUSED","description":"Not a HandCash app"}"#,
            );
            return;
        }

        let cors_owned = device_peer_cors_headers(origin);
        let cors_refs: Vec<(&str, &str)> = cors_owned
            .iter()
            .map(|(k, v)| (*k, v.as_str()))
            .collect();

        if req.method == "OPTIONS" {
            let _ = write_http_response(stream, 200, "text/plain; charset=utf-8", &cors_refs, b"OK");
            return;
        }

        if !req.path.starts_with("/handcash-device/v1/") {
            let _ = write_http_response(
                stream,
                404,
                "application/json",
                &cors_refs,
                br#"{"status":"error","description":"Not a device-peer route"}"#,
            );
            return;
        }

        let direct_peer = self.direct_device_peer_handler.lock().unwrap().clone();
        if let Some(handler) = direct_peer {
            let body_str = String::from_utf8_lossy(&req.body).into_owned();
            let reply = handler(&req.method, &req.path, &req.headers, &body_str);
            let _ = write_http_response(
                stream,
                reply.status,
                "application/json",
                &cors_refs,
                reply.body.as_bytes(),
            );
            return;
        }

        if let Err(msg) = self.wait_renderer_ready() {
            let body = json!({
                "status": "error",
                "code": "DEVICE_PEER_UNAVAILABLE",
                "description": msg,
            })
            .to_string();
            let _ =
                write_http_response(stream, 503, "application/json", &cors_refs, body.as_bytes());
            return;
        }

        let request_id = self.next_peer_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        self.pending_peer.lock().unwrap().insert(request_id, tx);

        let headers_val: serde_json::Map<String, Value> = req
            .headers
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect();
        let body_str = String::from_utf8_lossy(&req.body).into_owned();
        self.emit(
            "device-peer-http-request",
            json!({
                "method": req.method,
                "path": req.path,
                "headers": Value::Object(headers_val),
                "body": body_str,
                "request_id": request_id,
            }),
        );

        let timeout = if req.path.ends_with("/scan-login/vault") {
            DEVICE_PEER_SCAN_LOGIN_TIMEOUT
        } else {
            DEVICE_PEER_TIMEOUT
        };

        match rx.recv_timeout(timeout) {
            Ok(Ok(reply)) => {
                let _ = write_http_response(
                    stream,
                    reply.status,
                    "application/json",
                    &cors_refs,
                    reply.body.as_bytes(),
                );
            }
            Ok(Err(msg)) => {
                let body = json!({
                    "status": "error",
                    "code": "DEVICE_PEER_UNAVAILABLE",
                    "description": msg,
                })
                .to_string();
                let _ = write_http_response(
                    stream,
                    503,
                    "application/json",
                    &cors_refs,
                    body.as_bytes(),
                );
            }
            Err(_) => {
                self.pending_peer.lock().unwrap().remove(&request_id);
                let body = json!({
                    "status": "error",
                    "code": "DEVICE_PEER_UNAVAILABLE",
                    "description": "DEVICE_PEER_TIMEOUT",
                })
                .to_string();
                let _ = write_http_response(
                    stream,
                    503,
                    "application/json",
                    &cors_refs,
                    body.as_bytes(),
                );
            }
        }
    }
}

pub fn list_lan_ipv4_addresses() -> Vec<String> {
    let Ok(ifaces) = if_addrs::get_if_addrs() else {
        return vec![];
    };
    let mut out = Vec::new();
    for iface in ifaces {
        if iface.is_loopback() {
            continue;
        }
        if let IpAddr::V4(v4) = iface.ip() {
            if !v4.is_link_local() && !v4.is_unspecified() {
                let s = v4.to_string();
                if !out.contains(&s) {
                    out.push(s);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::{ClientConfig, ClientConnection, RootCertStore};
    use rustls_pki_types::{CertificateDer, ServerName};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn raw_http_request(addr: &str, req: &str) -> String {
        let mut s = TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(req.as_bytes()).unwrap();
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        out
    }

    #[test]
    fn brc100_http_https_and_device_peer_end_to_end() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-brc100-srv-{stamp}"));
        let log = HostLog::open(dir.join("logs"));
        let bridge = Brc100Bridge::new(dir.clone(), log);

        let bridge_for_push = Arc::clone(&bridge);
        bridge.set_push_handler(move |channel, payload| {
            if channel == "http-request" {
                let req_id = payload["request_id"].as_u64().unwrap();
                let path = payload["path"].as_str().unwrap_or("");
                let resp_body = json!({ "echoPath": path }).to_string();
                bridge_for_push.deliver_http_response(&json!({
                    "request_id": req_id,
                    "status": 200,
                    "body": resp_body,
                }));
            } else if channel == "device-peer-http-request" {
                let req_id = payload["request_id"].as_u64().unwrap();
                bridge_for_push.deliver_device_peer_response(&json!({
                    "request_id": req_id,
                    "status": 200,
                    "body": r#"{"peer":"ok"}"#,
                }));
            }
        });

        bridge.start_with_ports(0, 0, 0, false);
        bridge.mark_renderer_ready();

        let status = bridge.status_snapshot();
        assert_eq!(status["online"], Value::Bool(true));
        // Device-peer listener must NOT be bound at startup.
        assert_eq!(status["devicePeerOnline"], Value::Bool(false));
        assert_eq!(status["devicePeerLanUrls"].as_array().unwrap().len(), 0);
        let http_addr = status["httpUrl"]
            .as_str()
            .unwrap()
            .trim_start_matches("http://");
        let https_addr = status["httpsUrl"]
            .as_str()
            .unwrap()
            .trim_start_matches("https://");

        // 1. /health over HTTP
        let health = raw_http_request(
            http_addr,
            "GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        );
        assert!(health.contains("200 OK"), "{health}");
        assert!(health.contains("handcash-brc100"), "{health}");
        assert!(health.contains("Access-Control-Allow-Private-Network: true"), "{health}");

        // 2. /manifest.json over real TLS (HTTPS)
        let mat = tls_cert::load_or_create_cert(&dir).unwrap();
        let mut roots = RootCertStore::empty();
        roots.add(CertificateDer::from(mat.cert_der)).unwrap();
        let client_cfg = Arc::new(
            ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        );
        let tcp = TcpStream::connect(https_addr).unwrap();
        tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let conn = ClientConnection::new(client_cfg, ServerName::try_from("localhost").unwrap()).unwrap();
        let mut tls = StreamOwned::new(conn, tcp);
        tls.write_all(b"GET /manifest.json HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut tls_out = String::new();
        let _ = tls.read_to_string(&mut tls_out);
        assert!(tls_out.contains("200 OK"), "{tls_out}");
        assert!(tls_out.contains("HandCash Desktop"), "{tls_out}");

        // 3. Renderer round-trip for /getVersion
        let ver = raw_http_request(
            http_addr,
            "POST /getVersion HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
        );
        assert!(ver.contains("200 OK"), "{ver}");
        assert!(ver.contains(r#""echoPath":"/getVersion""#), "{ver}");

        // 3b. OPTIONS CORS preflight reflects validated exact Origin (never wildcard `*`),
        // rejects opaque Origin: null and non-loopback Host, and non-POST BRC-100 verbs return 405.
        let preflight = raw_http_request(
            http_addr,
            "OPTIONS /getVersion HTTP/1.1\r\nHost: localhost\r\nOrigin: https://app.example\r\nConnection: close\r\n\r\n",
        );
        assert!(preflight.contains("200 OK"), "{preflight}");
        assert!(preflight.contains("Access-Control-Allow-Origin: https://app.example"), "{preflight}");
        assert!(!preflight.contains("Access-Control-Allow-Origin: *"), "{preflight}");

        let no_origin_preflight = raw_http_request(
            http_addr,
            "OPTIONS /getVersion HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        );
        assert!(no_origin_preflight.contains("200 OK"), "{no_origin_preflight}");
        assert!(!no_origin_preflight.contains("Access-Control-Allow-Origin:"), "{no_origin_preflight}");

        let null_origin = raw_http_request(
            http_addr,
            "OPTIONS /getVersion HTTP/1.1\r\nHost: localhost\r\nOrigin: null\r\nConnection: close\r\n\r\n",
        );
        assert!(null_origin.contains("403 Forbidden"), "{null_origin}");
        assert!(!null_origin.contains("Access-Control-Allow-Origin:"), "{null_origin}");

        let evil_host = raw_http_request(
            http_addr,
            "POST /getVersion HTTP/1.1\r\nHost: evil.example\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
        );
        assert!(evil_host.contains("403 Forbidden"), "{evil_host}");
        assert!(evil_host.contains("INVALID_HOST"), "{evil_host}");

        let bad_get = raw_http_request(
            http_addr,
            "GET /getVersion HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        );
        assert!(bad_get.contains("405 Method Not Allowed"), "{bad_get}");
        assert!(bad_get.contains("Allow: POST, OPTIONS"), "{bad_get}");
        assert!(bad_get.contains("METHOD_NOT_ALLOWED"), "{bad_get}");

        let bad_put = raw_http_request(
            http_addr,
            "PUT /createAction HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
        );
        assert!(bad_put.contains("405 Method Not Allowed"), "{bad_put}");
        assert!(bad_put.contains("METHOD_NOT_ALLOWED"), "{bad_put}");

        // 4. Device-peer binds only on demand when a lease is acquired.
        let lease1 = bridge.acquire_device_peer_lease();
        assert!(lease1.is_online());
        let peer_status = bridge.status_snapshot();
        assert_eq!(peer_status["devicePeerOnline"], Value::Bool(true));
        let peer_port = peer_status["devicePeerPort"].as_u64().unwrap();
        assert!(peer_port > 0, "ephemeral port must be bound: {peer_status}");
        let peer_addr = format!("127.0.0.1:{peer_port}");

        // Overlapping lease shares the same listener without rebinding.
        let lease2 = bridge.acquire_device_peer_lease();
        assert_eq!(lease2.port() as u64, peer_port);

        // Device-peer refuses foreign browser Origin with 403 ORIGIN_REFUSED.
        let refused = raw_http_request(
            &peer_addr,
            "POST /handcash-device/v1/ping HTTP/1.1\r\nHost: localhost\r\nOrigin: https://evil.example\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
        );
        assert!(refused.contains("403 Forbidden"), "{refused}");
        assert!(refused.contains("ORIGIN_REFUSED"), "{refused}");

        // 5. Device-peer allows HandCash origin and forwards to renderer.
        let allowed = raw_http_request(
            &peer_addr,
            "POST /handcash-device/v1/ping HTTP/1.1\r\nHost: localhost\r\nOrigin: http://localhost:5173\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
        );
        assert!(allowed.contains("200 OK"), "{allowed}");
        assert!(allowed.contains(r#"{"peer":"ok"}"#), "{allowed}");

        // Dropping one of two leases keeps the listener online.
        drop(lease1);
        assert!(bridge.is_device_peer_online());
        let still_ok = raw_http_request(
            &peer_addr,
            "POST /handcash-device/v1/ping HTTP/1.1\r\nHost: localhost\r\nOrigin: http://localhost:5173\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
        );
        assert!(still_ok.contains("200 OK"), "{still_ok}");

        // Dropping the last lease shuts down the listener immediately.
        drop(lease2);
        assert!(!bridge.is_device_peer_online());
        let after_drop = bridge.status_snapshot();
        assert_eq!(after_drop["devicePeerOnline"], Value::Bool(false));
        assert_eq!(after_drop["devicePeerLanUrls"].as_array().unwrap().len(), 0);
        assert!(
            TcpStream::connect(&peer_addr).is_err(),
            "port {peer_port} must be closed after last DevicePeerLease drops"
        );

        // Re-acquiring a lease binds again cleanly and is torn down by bridge.stop().
        let lease3 = bridge.acquire_device_peer_lease();
        assert!(lease3.is_online());
        let rebound_port = lease3.port();
        assert!(rebound_port > 0);
        let rebound_addr = format!("127.0.0.1:{rebound_port}");
        let rebound_ok = raw_http_request(
            &rebound_addr,
            "POST /handcash-device/v1/ping HTTP/1.1\r\nHost: localhost\r\nOrigin: http://localhost:5173\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
        );
        assert!(rebound_ok.contains("200 OK"), "{rebound_ok}");

        bridge.stop();
        assert!(!bridge.is_device_peer_online());
        assert!(
            TcpStream::connect(&rebound_addr).is_err(),
            "bridge.stop() must close any active on-demand device-peer listener"
        );
        drop(lease3);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn brc100_http_keep_alive_reuses_connection_without_accept_polling_lag() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-brc100-ka-{stamp}"));
        let log = HostLog::open(dir.join("logs"));
        let bridge = Brc100Bridge::new(dir.clone(), log);
        bridge.set_direct_handler(|_method, path, _headers, _body| BridgeReply {
            status: 200,
            body: json!({ "ok": true, "path": path }).to_string(),
        });
        bridge.start_with_ports(0, 0, 0, false);
        let status = bridge.status_snapshot();
        let http_addr = status["httpUrl"]
            .as_str()
            .unwrap()
            .trim_start_matches("http://");

        use std::io::BufRead as _;
        let s = TcpStream::connect(http_addr).unwrap();
        s.set_nodelay(true).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut reader = BufReader::new(s);

        let started = Instant::now();
        for i in 0..20 {
            let conn = if i == 19 { "close" } else { "keep-alive" };
            let req = format!(
                "POST /getPublicKey HTTP/1.1\r\nHost: localhost\r\nConnection: {conn}\r\nContent-Length: 2\r\n\r\n{{}}"
            );
            reader.get_mut().write_all(req.as_bytes()).unwrap();
            reader.get_mut().flush().unwrap();

            let mut status_line = String::new();
            reader.read_line(&mut status_line).unwrap();
            assert!(status_line.contains("200 OK"), "iter {i}: {status_line}");
            let mut content_len: usize = 0;
            loop {
                let mut hdr = String::new();
                reader.read_line(&mut hdr).unwrap();
                if hdr == "\r\n" || hdr == "\n" || hdr.is_empty() {
                    break;
                }
                if let Some((k, v)) = hdr.split_once(':') {
                    if k.trim().eq_ignore_ascii_case("content-length") {
                        content_len = v.trim().parse().unwrap();
                    }
                }
            }
            let mut body = vec![0u8; content_len];
            reader.read_exact(&mut body).unwrap();
            let body_str = String::from_utf8(body).unwrap();
            assert!(body_str.contains(r#""path":"/getPublicKey""#), "{body_str}");
        }
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "20 keep-alive BRC-100 requests took too long: {:?}",
            started.elapsed()
        );
        bridge.stop();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn brc185_discovery_connect_rpc_account_change_and_disconnect() {
        use crate::brc185::{
            generate_uuid_v4, verify_connect_proof, verify_descriptor_proof, ConnectProof,
            DescriptorProof,
        };

        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-brc185-srv-{stamp}"));
        let log = HostLog::open(dir.join("logs"));
        let bridge = Brc100Bridge::new(dir.clone(), log);
        bridge.set_direct_handler(|_method, path, _headers, _body| {
            if path == "/getVersion" {
                BridgeReply {
                    status: 200,
                    body: json!({ "version": "handcash-1.3.724" }).to_string(),
                }
            } else {
                BridgeReply {
                    status: 200,
                    body: json!({ "echo": path }).to_string(),
                }
            }
        });
        bridge.start_with_ports(0, 0, 0, false);
        let status = bridge.status_snapshot();
        let http_addr = status["httpUrl"].as_str().unwrap().trim_start_matches("http://");
        let origin = "https://app.example";
        let challenge = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8";

        // 1. Preflight reflects exact Origin (never * or null), includes PNA and BRC-185 headers.
        let preflight = raw_http_request(
            http_addr,
            &format!(
                "OPTIONS /.well-known/brc-wallet HTTP/1.1\r\nHost: {http_addr}\r\nOrigin: {origin}\r\nConnection: close\r\n\r\n"
            ),
        );
        assert!(preflight.contains("204 No Content"), "{preflight}");
        assert!(preflight.contains(&format!("Access-Control-Allow-Origin: {origin}")), "{preflight}");
        assert!(!preflight.contains("Access-Control-Allow-Origin: *"), "{preflight}");
        assert!(preflight.contains("Access-Control-Allow-Private-Network: true"), "{preflight}");
        assert!(preflight.contains("Cache-Control: no-store"), "{preflight}");
        assert!(preflight.contains("Vary: Origin"), "{preflight}");
        assert!(preflight.contains("DELETE"), "{preflight}");
        assert!(preflight.contains("BRC-185-Epoch"), "{preflight}");

        // 1b. Opaque null origin and non-loopback Host are rejected.
        let bad_origin = raw_http_request(
            http_addr,
            &format!(
                "GET /.well-known/brc-wallet?challenge={challenge} HTTP/1.1\r\nHost: {http_addr}\r\nOrigin: null\r\nConnection: close\r\n\r\n"
            ),
        );
        assert!(bad_origin.contains("403 Forbidden"), "{bad_origin}");
        assert!(!bad_origin.contains("Access-Control-Allow-Origin"), "{bad_origin}");

        let bad_host = raw_http_request(
            http_addr,
            &format!(
                "GET /.well-known/brc-wallet?challenge={challenge} HTTP/1.1\r\nHost: evil.example:3321\r\nOrigin: {origin}\r\nConnection: close\r\n\r\n"
            ),
        );
        assert!(bad_host.contains("403 Forbidden"), "{bad_host}");

        // 2. GET /.well-known/brc-wallet returns verified Ed25519 descriptor proof.
        let disc = raw_http_request(
            http_addr,
            &format!(
                "GET /.well-known/brc-wallet?challenge={challenge} HTTP/1.1\r\nHost: {http_addr}\r\nOrigin: {origin}\r\nConnection: close\r\n\r\n"
            ),
        );
        assert!(disc.contains("200 OK"), "{disc}");
        assert!(disc.contains("Cache-Control: no-store"), "{disc}");
        assert!(disc.contains("Vary: Origin"), "{disc}");
        let (_, disc_body) = disc.split_once("\r\n\r\n").unwrap();
        let proof: DescriptorProof = serde_json::from_str(disc_body).unwrap();
        verify_descriptor_proof(origin, challenge, &proof).unwrap();
        assert_eq!(proof.descriptor.version, 1);
        assert_eq!(proof.descriptor.vendor, "io.handcash.desktop");
        assert!(proof
            .descriptor
            .endpoints
            .iter()
            .any(|e| e.endpoint_type == "http-json" && e.address == format!("http://{http_addr}")));

        // 3. POST /.well-known/brc-wallet/connect rejects duplicate keys and unknown fields.
        let epoch = generate_uuid_v4();
        let dup_body = format!(
            r#"{{"epoch":"{epoch}","epoch":"{epoch}","challenge":"{challenge}","instanceId":"{}","continuityKey":"{}"}}"# ,
            proof.descriptor.instance_id, proof.descriptor.continuity_key
        );
        let dup_res = raw_http_request(
            http_addr,
            &format!(
                "POST /.well-known/brc-wallet/connect HTTP/1.1\r\nHost: {http_addr}\r\nOrigin: {origin}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{dup_body}",
                dup_body.len()
            ),
        );
        assert!(dup_res.contains("400 Bad Request"), "{dup_res}");

        // 3b. Valid connect returns verified connect proof.
        let connect_challenge = "AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA";
        let connect_body = json!({
            "epoch": epoch,
            "challenge": connect_challenge,
            "instanceId": proof.descriptor.instance_id,
            "continuityKey": proof.descriptor.continuity_key,
        })
        .to_string();
        let conn_res = raw_http_request(
            http_addr,
            &format!(
                "POST /.well-known/brc-wallet/connect HTTP/1.1\r\nHost: {http_addr}\r\nOrigin: {origin}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{connect_body}",
                connect_body.len()
            ),
        );
        assert!(conn_res.contains("200 OK"), "{conn_res}");
        let (_, conn_body) = conn_res.split_once("\r\n\r\n").unwrap();
        let conn_proof: ConnectProof = serde_json::from_str(conn_body).unwrap();
        verify_connect_proof(origin, &epoch, connect_challenge, &conn_proof).unwrap();

        // 4. Bound RPC POST /brc185/v1/rpc/getVersion succeeds with matching headers.
        let rpc_ok = raw_http_request(
            http_addr,
            &format!(
                "POST /brc185/v1/rpc/getVersion HTTP/1.1\r\nHost: {http_addr}\r\nOrigin: {origin}\r\nBRC-185-Epoch: {epoch}\r\nBRC-185-Instance: {}\r\nBRC-185-Key: {}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
                proof.descriptor.instance_id, proof.descriptor.continuity_key
            ),
        );
        assert!(rpc_ok.contains("200 OK"), "{rpc_ok}");
        assert!(rpc_ok.contains("handcash-1.3.724"), "{rpc_ok}");

        // 4b. Wrong Origin returns 412 PROVIDER_CHANGED not-sent.
        let rpc_wrong_origin = raw_http_request(
            http_addr,
            &format!(
                "POST /brc185/v1/rpc/getVersion HTTP/1.1\r\nHost: {http_addr}\r\nOrigin: https://other.example\r\nBRC-185-Epoch: {epoch}\r\nBRC-185-Instance: {}\r\nBRC-185-Key: {}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
                proof.descriptor.instance_id, proof.descriptor.continuity_key
            ),
        );
        assert!(rpc_wrong_origin.contains("412 Precondition Failed"), "{rpc_wrong_origin}");
        assert!(rpc_wrong_origin.contains("PROVIDER_CHANGED"), "{rpc_wrong_origin}");
        assert!(rpc_wrong_origin.contains("not-sent"), "{rpc_wrong_origin}");

        // 5. Account context change invalidates the epoch with cause: account-changed.
        bridge.set_account_context(Some("acct-2:1:2".into()));
        let rpc_after_switch = raw_http_request(
            http_addr,
            &format!(
                "POST /brc185/v1/rpc/getVersion HTTP/1.1\r\nHost: {http_addr}\r\nOrigin: {origin}\r\nBRC-185-Epoch: {epoch}\r\nBRC-185-Instance: {}\r\nBRC-185-Key: {}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
                proof.descriptor.instance_id, proof.descriptor.continuity_key
            ),
        );
        assert!(rpc_after_switch.contains("412 Precondition Failed"), "{rpc_after_switch}");
        assert!(rpc_after_switch.contains("account-changed"), "{rpc_after_switch}");

        // 6. Fresh epoch binds and DELETE closes it with 204 No Content.
        let epoch2 = generate_uuid_v4();
        let connect2 = json!({
            "epoch": epoch2,
            "challenge": connect_challenge,
            "instanceId": proof.descriptor.instance_id,
            "continuityKey": proof.descriptor.continuity_key,
        })
        .to_string();
        let conn2_res = raw_http_request(
            http_addr,
            &format!(
                "POST /.well-known/brc-wallet/connect HTTP/1.1\r\nHost: {http_addr}\r\nOrigin: {origin}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{connect2}",
                connect2.len()
            ),
        );
        assert!(conn2_res.contains("200 OK"), "{conn2_res}");

        let del_res = raw_http_request(
            http_addr,
            &format!(
                "DELETE /.well-known/brc-wallet/connect/{epoch2} HTTP/1.1\r\nHost: {http_addr}\r\nOrigin: {origin}\r\nBRC-185-Epoch: {epoch2}\r\nBRC-185-Instance: {}\r\nBRC-185-Key: {}\r\nConnection: close\r\n\r\n",
                proof.descriptor.instance_id, proof.descriptor.continuity_key
            ),
        );
        assert!(del_res.contains("204 No Content"), "{del_res}");

        let after_del = raw_http_request(
            http_addr,
            &format!(
                "POST /brc185/v1/rpc/getVersion HTTP/1.1\r\nHost: {http_addr}\r\nOrigin: {origin}\r\nBRC-185-Epoch: {epoch2}\r\nBRC-185-Instance: {}\r\nBRC-185-Key: {}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
                proof.descriptor.instance_id, proof.descriptor.continuity_key
            ),
        );
        assert!(after_del.contains("412 Precondition Failed"), "{after_del}");

        bridge.stop();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn brc185_ascending_localhost_port_allocation() {
        // Occupy a free base port and verify bind_loopback_ascending advances to base + 1.
        let blocker = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let base_port = blocker.local_addr().unwrap().port();
        let (bound_v4, _v6, allocated_port) =
            Brc100Bridge::bind_loopback_ascending(base_port, false).unwrap();
        assert!(allocated_port > base_port, "expected port > {base_port}, got {allocated_port}");
        assert!(allocated_port <= base_port.saturating_add(BRC185_DEFAULT_PORT_OFFSETS));
        drop(bound_v4);
        drop(blocker);
    }

    #[test]
    fn brc185_and_brc325_preflight_nonweb_strict_json_and_canonical_method_guards() {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-brc185-guard-{stamp}"));
        let log = HostLog::open(dir.join("logs"));
        let bridge = Brc100Bridge::new(dir.clone(), log);
        // Intentionally start with no direct handler first to verify BRC-325 eliciting discovery
        // succeeds non-interactively even before wallet unlock / handler registration.
        bridge.start_with_ports(0, 0, 0, false);
        let status = bridge.status_snapshot();
        let http_addr = status["httpUrl"].as_str().unwrap().trim_start_matches("http://");
        let origin = "https://dapp.example";

        // 1. BRC-185 §4.1 + BRC-325 CORS/PNA preflight: 204, exact origin, PNA allowed, no credentials.
        let preflight = raw_http_request(
            http_addr,
            &format!(
                "OPTIONS /.well-known/brc-wallet HTTP/1.1\r\nHost: {http_addr}\r\nOrigin: {origin}\r\nAccess-Control-Request-Method: DELETE\r\nAccess-Control-Request-Private-Network: true\r\nConnection: close\r\n\r\n"
            ),
        );
        assert!(preflight.contains("204 No Content"), "{preflight}");
        assert!(preflight.contains(&format!("Access-Control-Allow-Origin: {origin}")), "{preflight}");
        assert!(preflight.contains("Access-Control-Allow-Private-Network: true"), "{preflight}");
        assert!(preflight.contains("DELETE"), "{preflight}");
        assert!(preflight.contains("BRC-185-Epoch"), "{preflight}");
        assert!(preflight.contains("Cache-Control: no-store"), "{preflight}");
        assert!(preflight.contains("Vary: Origin"), "{preflight}");
        assert!(!preflight.contains("Access-Control-Allow-Credentials"), "{preflight}");

        // Opaque Origin: null must be rejected with 403 and never reflected.
        let null_preflight = raw_http_request(
            http_addr,
            &format!(
                "OPTIONS /.well-known/brc-wallet HTTP/1.1\r\nHost: {http_addr}\r\nOrigin: null\r\nConnection: close\r\n\r\n"
            ),
        );
        assert!(null_preflight.contains("403 Forbidden"), "{null_preflight}");
        assert!(!null_preflight.contains("Access-Control-Allow-Origin: null"), "{null_preflight}");

        // 2. Non-web caller using BRC-185-Context + Originator (no Origin) discovers, connects, and invokes RPC.
        let challenge = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8";
        let disc = raw_http_request(
            http_addr,
            &format!(
                "GET /.well-known/brc-wallet?challenge={challenge} HTTP/1.1\r\nHost: {http_addr}\r\nBRC-185-Context: cli://handcash-test\r\nOriginator: handcash-test.local\r\nConnection: close\r\n\r\n"
            ),
        );
        assert!(disc.contains("200 OK"), "{disc}");
        assert!(!disc.contains("Access-Control-Allow-Origin:"), "{disc}");
        let (_, disc_body) = disc.split_once("\r\n\r\n").unwrap();
        let proof: crate::brc185::DescriptorProof = serde_json::from_str(disc_body).unwrap();
        crate::brc185::verify_descriptor_proof("cli://handcash-test", challenge, &proof).unwrap();

        let epoch = crate::brc185::generate_uuid_v4();
        // Unknown field in connect body must fail with 400 PROTOCOL_ERROR.
        let bad_connect = json!({
            "epoch": epoch,
            "challenge": challenge,
            "instanceId": proof.descriptor.instance_id,
            "continuityKey": proof.descriptor.continuity_key,
            "extra": true,
        })
        .to_string();
        let bad_conn_res = raw_http_request(
            http_addr,
            &format!(
                "POST /.well-known/brc-wallet/connect HTTP/1.1\r\nHost: {http_addr}\r\nBRC-185-Context: cli://handcash-test\r\nOriginator: handcash-test.local\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{bad_connect}",
                bad_connect.len()
            ),
        );
        assert!(bad_conn_res.contains("400 Bad Request"), "{bad_conn_res}");
        assert!(bad_conn_res.contains("PROTOCOL_ERROR"), "{bad_conn_res}");

        // Valid connect for non-web context.
        let connect_body = json!({
            "epoch": epoch,
            "challenge": challenge,
            "instanceId": proof.descriptor.instance_id,
            "continuityKey": proof.descriptor.continuity_key,
        })
        .to_string();
        let conn_res = raw_http_request(
            http_addr,
            &format!(
                "POST /.well-known/brc-wallet/connect HTTP/1.1\r\nHost: {http_addr}\r\nBRC-185-Context: cli://handcash-test\r\nOriginator: handcash-test.local\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{connect_body}",
                connect_body.len()
            ),
        );
        assert!(conn_res.contains("200 OK"), "{conn_res}");

        // 3. Unknown/non-canonical method on /brc185/v1/rpc/<method> is rejected with 404 PROTOCOL_ERROR before dispatch.
        let unknown_rpc = raw_http_request(
            http_addr,
            &format!(
                "POST /brc185/v1/rpc/health HTTP/1.1\r\nHost: {http_addr}\r\nBRC-185-Context: cli://handcash-test\r\nOriginator: handcash-test.local\r\nBRC-185-Epoch: {epoch}\r\nBRC-185-Instance: {}\r\nBRC-185-Key: {}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
                proof.descriptor.instance_id, proof.descriptor.continuity_key
            ),
        );
        assert!(unknown_rpc.contains("404 Not Found"), "{unknown_rpc}");
        assert!(unknown_rpc.contains("PROTOCOL_ERROR"), "{unknown_rpc}");

        // 4. Duplicate JSON keys on /brc185/v1/rpc/getVersion are rejected with 400 PROTOCOL_ERROR before dispatch.
        let dup_body = "{\"a\":1,\"a\":2}";
        let dup_rpc = raw_http_request(
            http_addr,
            &format!(
                "POST /brc185/v1/rpc/getVersion HTTP/1.1\r\nHost: {http_addr}\r\nBRC-185-Context: cli://handcash-test\r\nOriginator: handcash-test.local\r\nBRC-185-Epoch: {epoch}\r\nBRC-185-Instance: {}\r\nBRC-185-Key: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{dup_body}",
                proof.descriptor.instance_id, proof.descriptor.continuity_key, dup_body.len()
            ),
        );
        assert!(dup_rpc.contains("400 Bad Request"), "{dup_rpc}");
        assert!(dup_rpc.contains("PROTOCOL_ERROR"), "{dup_rpc}");

        bridge.stop();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn legacy_bridge_routes_reject_wildcard_cors_null_origin_and_non_loopback_host() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("hc-brc100-p0-8-{stamp}"));
        let log = HostLog::open(dir.join("logs"));
        let bridge = Brc100Bridge::new(dir.clone(), log);
        bridge.set_direct_handler(|_m, _p, _h, _b| BridgeReply {
            status: 200,
            body: json!({ "version": "test" }).to_string(),
        });
        bridge.start_with_ports(0, 0, 0, false);
        bridge.mark_renderer_ready();
        let status = bridge.status_snapshot();
        let http_addr = status["httpUrl"]
            .as_str()
            .unwrap()
            .trim_start_matches("http://");
        let crlf = format!("{}{}", char::from(13u8), char::from(10u8));

        // 1. Legacy OPTIONS preflight reflects validated exact origin, never wildcard *.
        let opt_ok = raw_http_request(
            http_addr,
            &format!("OPTIONS /getVersion HTTP/1.1{crlf}Host: {http_addr}{crlf}Origin: https://app.example{crlf}Connection: close{crlf}{crlf}"),
        );
        assert!(opt_ok.contains("204 No Content") || opt_ok.contains("200 OK"), "{opt_ok}");
        assert!(opt_ok.contains("Access-Control-Allow-Origin: https://app.example"), "{opt_ok}");
        assert!(!opt_ok.contains("Access-Control-Allow-Origin: *"), "{opt_ok}");

        // 2. Legacy POST with Origin: null is rejected (403) and never emits wildcard CORS.
        let null_post = raw_http_request(
            http_addr,
            &format!("POST /getVersion HTTP/1.1{crlf}Host: {http_addr}{crlf}Origin: null{crlf}Content-Length: 2{crlf}Connection: close{crlf}{crlf}{{}}"),
        );
        assert!(null_post.contains("403 Forbidden"), "{null_post}");
        assert!(!null_post.contains("Access-Control-Allow-Origin:"), "{null_post}");

        // 3. Legacy POST with non-loopback Host header (DNS rebinding) is rejected (403).
        let rebind = raw_http_request(
            http_addr,
            &format!("POST /getVersion HTTP/1.1{crlf}Host: evil.example:3321{crlf}Origin: https://app.example{crlf}Content-Length: 2{crlf}Connection: close{crlf}{crlf}{{}}"),
        );
        assert!(rebind.contains("403 Forbidden"), "{rebind}");
        assert!(!rebind.contains("Access-Control-Allow-Origin:"), "{rebind}");

        // 4. Legacy GET /health never emits wildcard CORS *.
        let health = raw_http_request(
            http_addr,
            &format!("GET /health HTTP/1.1{crlf}Host: {http_addr}{crlf}Connection: close{crlf}{crlf}"),
        );
        assert!(health.contains("200 OK"), "{health}");
        assert!(!health.contains("Access-Control-Allow-Origin: *"), "{health}");

        bridge.stop();
        let _ = std::fs::remove_dir_all(dir);
    }
}
