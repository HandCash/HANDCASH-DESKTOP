// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Native media & OAuth recovery services:
//! - QR scan from image file or clipboard (`QrScanner` parity)
//! - GLB/glTF 2.0 binary mesh parser & real orthographic SVG wireframe projection (`DeferredModelViewer` parity)
//! - BRC-250 Google OAuth loopback PKCE server (`GoogleLoginPanel` parity)
//! - Native screenshot capture to OS clipboard (`ScreenshotToast` parity)

use base64::Engine as _;
use handcash_primitives::encoding::sha256;
use handcash_primitives::keys::SecretKeyBytes;
use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// Native QR Scanner (Image File / Clipboard)
// ---------------------------------------------------------------------------

fn decode_qr_from_path_or_clipboard(path: Option<std::path::PathBuf>) -> Result<String, String> {
    if let Some(path) = path {
        let path_str = path.to_string_lossy().to_string();
        if let Ok(out) = Command::new("zbarimg")
            .args(["--quiet", "--raw", &path_str])
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !text.is_empty() {
                    return Ok(text);
                }
            }
        }
        return Err("Could not decode QR from image (install zbar-tools or paste payload below).".into());
    }
    let text = crate::platform::read_clipboard_text()?;
    let trimmed = text.trim().to_string();
    if trimmed.is_empty() {
        return Err("No QR payload found in clipboard.".into());
    }
    Ok(trimmed)
}

/// Attempt to decode a QR payload from a local image file via `zbarimg`,
/// or fall back to reading a QR payload directly from the system clipboard.
pub fn scan_qr_from_file_or_clipboard() -> Result<String, String> {
    let path = crate::platform::pick_file(
        Some("Images"),
        &["png", "jpg", "jpeg", "webp", "bmp"],
    );
    decode_qr_from_path_or_clipboard(path)
}

/// Non-blocking variant of [`scan_qr_from_file_or_clipboard`] for UI handlers.
pub async fn scan_qr_from_file_or_clipboard_async() -> Result<String, String> {
    let path = crate::platform::pick_file_async(
        Some("Images"),
        &["png", "jpg", "jpeg", "webp", "bmp"],
    )
    .await;
    tokio::task::spawn_blocking(move || decode_qr_from_path_or_clipboard(path))
        .await
        .map_err(|e| format!("QR scan failed: {e}"))?
}

// ---------------------------------------------------------------------------
// Native GLB/glTF 2.0 Inspector & Real Geometry Orthographic Wireframe SVG
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GlbSummary {
    pub version: u32,
    pub mesh_count: usize,
    pub node_count: usize,
    pub vertex_count: usize,
}

struct ParsedGlb {
    summary: GlbSummary,
    vertices: Vec<[f32; 3]>,
    edges: Vec<(usize, usize)>,
}

fn parse_glb_geometry(bytes: &[u8]) -> Result<ParsedGlb, String> {
    if bytes.len() < 20 {
        return Err("GLB buffer too short".into());
    }
    let magic = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    if magic != 0x4654_6C67 {
        return Err("Not a valid GLB (glTF binary) file".into());
    }
    let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let chunk_len = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]) as usize;
    let chunk_type = u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    if chunk_type != 0x4E4F_534A || 20 + chunk_len > bytes.len() {
        return Err("Missing or truncated GLB JSON chunk".into());
    }
    let json_val: serde_json::Value =
        serde_json::from_slice(&bytes[20..20 + chunk_len]).map_err(|e| e.to_string())?;
    let meshes = json_val.get("meshes").and_then(|v| v.as_array());
    let mesh_count = meshes.map(Vec::len).unwrap_or(0);
    let node_count = json_val
        .get("nodes")
        .and_then(|v| v.as_array())
        .map(Vec::len)
        .unwrap_or(0);

    let bin_start = 20 + chunk_len;
    let bin_data: Option<&[u8]> = if bin_start + 8 <= bytes.len() {
        let blen = u32::from_le_bytes([
            bytes[bin_start],
            bytes[bin_start + 1],
            bytes[bin_start + 2],
            bytes[bin_start + 3],
        ]) as usize;
        let btype = u32::from_le_bytes([
            bytes[bin_start + 4],
            bytes[bin_start + 5],
            bytes[bin_start + 6],
            bytes[bin_start + 7],
        ]);
        if btype == 0x004E_4942 && bin_start + 8 + blen <= bytes.len() {
            Some(&bytes[bin_start + 8..bin_start + 8 + blen])
        } else {
            None
        }
    } else {
        None
    };

    let accessors = json_val.get("accessors").and_then(|v| v.as_array());
    let buffer_views = json_val.get("bufferViews").and_then(|v| v.as_array());

    let mut vertices: Vec<[f32; 3]> = Vec::new();
    let mut edge_set: BTreeSet<(usize, usize)> = BTreeSet::new();
    const MAX_EDGES: usize = 600;

    if let (Some(bin), Some(meshes), Some(accessors), Some(views)) =
        (bin_data, meshes, accessors, buffer_views)
    {
        for mesh in meshes {
            let Some(prims) = mesh.get("primitives").and_then(|v| v.as_array()) else {
                continue;
            };
            for prim in prims {
                let Some(pos_idx) = prim
                    .get("attributes")
                    .and_then(|a| a.get("POSITION"))
                    .and_then(|v| v.as_u64())
                    .map(|v| v as usize)
                else {
                    continue;
                };
                let Some(pos_acc) = accessors.get(pos_idx) else {
                    continue;
                };
                if pos_acc.get("componentType").and_then(|v| v.as_u64()) != Some(5126)
                    || pos_acc.get("type").and_then(|v| v.as_str()) != Some("VEC3")
                {
                    continue;
                }
                let count = pos_acc.get("count").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                let acc_offset = pos_acc.get("byteOffset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                let Some(bv_idx) = pos_acc.get("bufferView").and_then(|v| v.as_u64()).map(|v| v as usize) else {
                    continue;
                };
                let Some(bv) = views.get(bv_idx) else { continue };
                let bv_offset = bv.get("byteOffset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                let stride = bv.get("byteStride").and_then(|v| v.as_u64()).unwrap_or(12) as usize;
                if stride < 12 {
                    continue;
                }
                let base_vertex = vertices.len();
                for i in 0..count {
                    let off = bv_offset + acc_offset + i * stride;
                    if off + 12 > bin.len() {
                        break;
                    }
                    let x = f32::from_le_bytes([bin[off], bin[off + 1], bin[off + 2], bin[off + 3]]);
                    let y = f32::from_le_bytes([bin[off + 4], bin[off + 5], bin[off + 6], bin[off + 7]]);
                    let z = f32::from_le_bytes([bin[off + 8], bin[off + 9], bin[off + 10], bin[off + 11]]);
                    if x.is_finite() && y.is_finite() && z.is_finite() {
                        vertices.push([x, y, z]);
                    }
                }
                let prim_verts = vertices.len() - base_vertex;
                if prim_verts < 3 {
                    continue;
                }
                let mut indices: Vec<usize> = Vec::new();
                if let Some(idx_acc_i) = prim.get("indices").and_then(|v| v.as_u64()).map(|v| v as usize) {
                    if let Some(idx_acc) = accessors.get(idx_acc_i) {
                        let icount = idx_acc.get("count").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                        let comp = idx_acc.get("componentType").and_then(|v| v.as_u64()).unwrap_or(0);
                        let ioff = idx_acc.get("byteOffset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                        if let Some(ibv_i) = idx_acc.get("bufferView").and_then(|v| v.as_u64()).map(|v| v as usize) {
                            if let Some(ibv) = views.get(ibv_i) {
                                let ibv_off = ibv.get("byteOffset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                                let start = ibv_off + ioff;
                                match comp {
                                    5121 => {
                                        for k in 0..icount {
                                            if let Some(&b) = bin.get(start + k) {
                                                indices.push(b as usize);
                                            }
                                        }
                                    }
                                    5123 => {
                                        for k in 0..icount {
                                            let o = start + k * 2;
                                            if o + 2 <= bin.len() {
                                                indices.push(u16::from_le_bytes([bin[o], bin[o + 1]]) as usize);
                                            }
                                        }
                                    }
                                    5125 => {
                                        for k in 0..icount {
                                            let o = start + k * 4;
                                            if o + 4 <= bin.len() {
                                                indices.push(u32::from_le_bytes([bin[o], bin[o + 1], bin[o + 2], bin[o + 3]]) as usize);
                                            }
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                } else {
                    indices.extend(0..prim_verts);
                }

                for tri in indices.chunks_exact(3) {
                    if edge_set.len() >= MAX_EDGES {
                        break;
                    }
                    let (a, b, c) = (tri[0], tri[1], tri[2]);
                    if a < prim_verts && b < prim_verts && c < prim_verts {
                        for (u, v) in [(a, b), (b, c), (c, a)] {
                            let g_u = base_vertex + u;
                            let g_v = base_vertex + v;
                            let pair = if g_u < g_v { (g_u, g_v) } else { (g_v, g_u) };
                            edge_set.insert(pair);
                            if edge_set.len() >= MAX_EDGES {
                                break;
                            }
                        }
                    }
                }
            }
        }
    }

    let summary = GlbSummary {
        version,
        mesh_count,
        node_count,
        vertex_count: vertices.len(),
    };
    Ok(ParsedGlb {
        summary,
        vertices,
        edges: edge_set.into_iter().collect(),
    })
}

/// Parse a binary GLB (`glTF` 2.0) header, JSON chunk, and vertex count.
pub fn inspect_glb_bytes(bytes: &[u8]) -> Result<GlbSummary, String> {
    parse_glb_geometry(bytes).map(|p| p.summary)
}

/// Decode a `data:...;base64,...` URI carrying raw GLB bytes.
pub fn decode_glb_data_uri(src: &str) -> Option<Vec<u8>> {
    let trimmed = src.trim();
    if !trimmed.starts_with("data:") {
        return None;
    }
    let (_, payload) = trimmed.split_once(";base64,")?;
    base64::engine::general_purpose::STANDARD
        .decode(payload.trim())
        .ok()
}

/// Project real GLB 3D mesh geometry into an isometric orthographic SVG wireframe.
pub fn render_glb_wireframe_svg(bytes: &[u8], label: &str) -> Result<(GlbSummary, String), String> {
    let parsed = parse_glb_geometry(bytes)?;
    let clean = label
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace(34 as char, "&quot;");
    let mut svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 240 160" width="240" height="160" role="img" aria-label="{clean}">
  <rect width="240" height="160" rx="12" fill="rgba(255,255,255,0.03)" stroke="rgba(255,255,255,0.12)"/>
"##
    );
    if !parsed.vertices.is_empty() && !parsed.edges.is_empty() {
        let projected: Vec<(f32, f32)> = parsed
            .vertices
            .iter()
            .map(|&[x, y, z]| (
                (x - z) * std::f32::consts::FRAC_1_SQRT_2,
                (x + z) * 0.4082 - y * 0.8165,
            ))
            .collect();
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for &(px, py) in &projected {
            min_x = min_x.min(px);
            max_x = max_x.max(px);
            min_y = min_y.min(py);
            max_y = max_y.max(py);
        }
        let span_x = (max_x - min_x).max(1e-5);
        let span_y = (max_y - min_y).max(1e-5);
        let scale = (200.0 / span_x).min(120.0 / span_y);
        let cx = (min_x + max_x) * 0.5;
        let cy = (min_y + max_y) * 0.5;
        for &(u, v) in &parsed.edges {
            let (x1, y1) = projected[u];
            let (x2, y2) = projected[v];
            let sx1 = 120.0 + (x1 - cx) * scale;
            let sy1 = 80.0 + (y1 - cy) * scale;
            let sx2 = 120.0 + (x2 - cx) * scale;
            let sy2 = 80.0 + (y2 - cy) * scale;
            svg.push_str(&format!(
                r##"  <line x1="{sx1:.1}" y1="{sy1:.1}" x2="{sx2:.1}" y2="{sy2:.1}" stroke="#38cb7c" stroke-width="1.1" stroke-opacity="0.85"/>
"##
            ));
        }
    } else {
        svg.push_str(&format!(
            r##"  <text x="120" y="84" text-anchor="middle" fill="rgba(255,255,255,0.65)" font-size="11">glTF v{} · {} meshes · {} nodes</text>
"##,
            parsed.summary.version, parsed.summary.mesh_count, parsed.summary.node_count
        ));
    }
    svg.push_str("</svg>");
    Ok((parsed.summary, svg))
}

// ---------------------------------------------------------------------------
// Native Google BRC-250 OAuth Loopback Server (PKCE S256)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoogleOAuthSession {
    pub auth_url: String,
    pub redirect_uri: String,
    pub state: String,
    pub comparison_code: String,
    pub port: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OAuthCallbackResult {
    pub code: String,
    pub state: String,
    pub code_verifier: String,
    pub redirect_uri: String,
}

pub struct GoogleOAuthHandle {
    pub session: GoogleOAuthSession,
    rx: mpsc::Receiver<Result<OAuthCallbackResult, String>>,
    shutdown: Arc<AtomicBool>,
}

impl GoogleOAuthHandle {
    pub fn wait_for_callback(&self, timeout: Duration) -> Result<OAuthCallbackResult, String> {
        match self.rx.recv_timeout(timeout) {
            Ok(res) => res,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.cancel();
                Err("Google OAuth loopback timed out before callback arrived.".into())
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err("Google OAuth loopback listener closed unexpectedly.".into())
            }
        }
    }

    pub fn cancel(&self) {
        self.shutdown.store(true, Ordering::Relaxed);
    }
}

impl Drop for GoogleOAuthHandle {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex_str, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn parse_query_params(target: &str) -> Vec<(String, String)> {
    let Some((_, query)) = target.split_once('?') else {
        return Vec::new();
    };
    query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|pair| {
            if let Some((k, v)) = pair.split_once('=') {
                (percent_decode(k), percent_decode(v))
            } else {
                (percent_decode(pair), String::new())
            }
        })
        .collect()
}

/// Bind a live local loopback HTTP listener and prepare a PKCE S256 Google OAuth session.
pub fn start_google_oauth_session(client_id: &str) -> Result<GoogleOAuthHandle, String> {
    let client_id = client_id.trim();
    if client_id.is_empty() {
        return Err("Google OAuth client ID is required.".into());
    }
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("Could not bind loopback OAuth port: {e}"))?;
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("Could not configure loopback OAuth socket: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| e.to_string())?
        .port();
    let redirect_uri = format!("http://127.0.0.1:{port}/oauth/callback");
    let verifier_sk = SecretKeyBytes::random();
    let verifier = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(verifier_sk.as_bytes());
    let challenge =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sha256(verifier.as_bytes()));
    let state_bytes = sha256(format!("brc250:{port}:{verifier}").as_bytes());
    let state = hex::encode(&state_bytes[..16]);
    let code_num =
        u32::from_be_bytes([state_bytes[0], state_bytes[1], state_bytes[2], state_bytes[3]])
            % 100_000_000;
    let comparison_code = format!("{:04} {:04}", code_num / 10_000, code_num % 10_000);
    let auth_url = format!(
        "https://accounts.google.com/o/oauth2/v2/auth?response_type=code&client_id={client_id}&redirect_uri={redirect_uri}&scope=openid%20email&state={state}&code_challenge={challenge}&code_challenge_method=S256"
    );

    let (tx, rx) = mpsc::channel();
    let shutdown = Arc::new(AtomicBool::new(false));
    let shutdown_thread = Arc::clone(&shutdown);
    let expected_state = state.clone();
    let redirect_clone = redirect_uri.clone();
    let verifier_clone = verifier.clone();

    std::thread::Builder::new()
        .name("handcash-oauth-loopback".into())
        .spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(300);
            while !shutdown_thread.load(Ordering::Relaxed) && Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                        let mut buf = [0u8; 4096];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let first_line = req.lines().next().unwrap_or("");
                        let target = first_line.split_whitespace().nth(1).unwrap_or("/");
                        if !target.starts_with("/oauth/callback") {
                            let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nNot Found");
                            continue;
                        }
                        let params = parse_query_params(target);
                        let find = |k: &str| {
                            params.iter().find(|(pk, _)| pk == k).map(|(_, v)| v.clone())
                        };
                        if let Some(err) = find("error") {
                            let body = "<html><body><h2>Sign-in cancelled</h2><p>You can close this tab and return to HandCash.</p></body></html>";
                            let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                            let _ = stream.write_all(resp.as_bytes());
                            let _ = tx.send(Err(format!("Google OAuth returned error: {err}")));
                            return;
                        }
                        let code = find("code").unwrap_or_default();
                        let got_state = find("state").unwrap_or_default();
                        if got_state != expected_state || code.is_empty() {
                            let body = "<html><body><h2>Invalid OAuth callback</h2><p>State mismatch or missing code.</p></body></html>";
                            let resp = format!("HTTP/1.1 400 Bad Request\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                            let _ = stream.write_all(resp.as_bytes());
                            let _ = tx.send(Err("Google OAuth callback rejected (state mismatch or missing code).".into()));
                            return;
                        }
                        let body = "<html><body><h2>Sign-in received</h2><p>You can close this tab and return to HandCash Desktop.</p></body></html>";
                        let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = tx.send(Ok(OAuthCallbackResult {
                            code,
                            state: got_state,
                            code_verifier: verifier_clone,
                            redirect_uri: redirect_clone,
                        }));
                        return;
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(25));
                    }
                    Err(e) => {
                        let _ = tx.send(Err(format!("OAuth loopback accept error: {e}")));
                        return;
                    }
                }
            }
        })
        .map_err(|e| format!("Could not spawn OAuth loopback listener: {e}"))?;

    Ok(GoogleOAuthHandle {
        session: GoogleOAuthSession {
            auth_url,
            redirect_uri,
            state,
            comparison_code,
            port,
        },
        rx,
        shutdown,
    })
}

/// Launch Google OAuth BRC-250 recovery using a configured client ID and live loopback listener.
pub fn launch_google_oauth_recovery() -> Result<GoogleOAuthHandle, String> {
    let client_id = std::env::var("HANDCASH_GOOGLE_OAUTH_CLIENT_ID")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .ok_or_else(|| {
            "Google OAuth is not configured on this build (HANDCASH_GOOGLE_OAUTH_CLIENT_ID not set).".to_string()
        })?;
    let handle = start_google_oauth_session(&client_id)?;
    if let Err(e) = crate::platform::open_external_url(&handle.session.auth_url) {
        handle.cancel();
        return Err(format!("Could not open browser for Google OAuth: {e}"));
    }
    Ok(handle)
}

// ---------------------------------------------------------------------------
// Native Screenshot Capture to OS Clipboard
// ---------------------------------------------------------------------------

/// RAII guard for private screenshot temp file & directory (`HC-S40-03`).
/// Overwrites the file with zeros before unlinking and removes the private `0700` directory.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
struct PrivateScreenshotTemp {
    dir: std::path::PathBuf,
    file: std::path::PathBuf,
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
impl PrivateScreenshotTemp {
    fn create() -> Result<Self, String> {
        let nonce_key = SecretKeyBytes::random();
        let hex = &nonce_key.to_hex()[..32];
        let dir = std::env::temp_dir().join(format!("handcash-shot-{hex}"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&dir)
                .map_err(|e| format!("Could not create private screenshot dir: {e}"))?;
        }
        #[cfg(not(unix))]
        {
            std::fs::create_dir(&dir)
                .map_err(|e| format!("Could not create private screenshot dir: {e}"))?;
        }
        let file = dir.join("capture.png");
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let _ = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&file);
        }
        Ok(Self { dir, file })
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
impl Drop for PrivateScreenshotTemp {
    fn drop(&mut self) {
        if let Ok(meta) = std::fs::metadata(&self.file) {
            let len = meta.len().min(64 * 1024 * 1024) as usize;
            if len > 0 {
                if let Ok(mut f) = std::fs::OpenOptions::new().write(true).open(&self.file) {
                    let zeros = vec![0u8; len.min(65536)];
                    let mut rem = len;
                    while rem > 0 {
                        let chunk = rem.min(zeros.len());
                        if f.write_all(&zeros[..chunk]).is_err() {
                            break;
                        }
                        rem -= chunk;
                    }
                    let _ = f.flush();
                }
            }
        }
        let _ = std::fs::remove_file(&self.file);
        let _ = std::fs::remove_dir(&self.dir);
    }
}

/// Capture a desktop screenshot as PNG, decode to RGBA8, copy directly to the OS clipboard,
/// and surface the `ScreenshotToast` badge.
/// Avoids world-readable `/tmp` leaks (`HC-S40-03`): uses in-memory stdout (`grim -`) when
/// available and otherwise a `0700`/`0600` CSPRNG-named temp file scrubbed on Drop.
pub fn capture_screenshot_to_clipboard() -> Result<usize, String> {
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        return Err("Screenshot capture is only supported on desktop platforms.".into());
    }
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    {
        // Prefer zero-disk stdout capture on Linux Wayland (`grim -`).
        #[cfg(target_os = "linux")]
        if let Ok(out) = Command::new("grim").arg("-").output() {
            if out.status.success() && !out.stdout.is_empty() {
                let mut bytes = out.stdout;
                let len = bytes.len();
                let res = copy_png_bytes_to_clipboard(&bytes);
                bytes.fill(0);
                res?;
                crate::p2p_chat_calls::set_screenshot_toast(Some(
                    env!("CARGO_PKG_VERSION").to_string(),
                ));
                return Ok(len);
            }
        }

        let temp = PrivateScreenshotTemp::create()?;
        let tmp_str = temp.file.to_string_lossy().to_string();
        let captured = if cfg!(target_os = "macos") {
            Command::new("screencapture")
                .args(["-x", &tmp_str])
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        } else if cfg!(target_os = "windows") {
            let escaped = tmp_str.replace(39 as char, "''");
            let ps = format!(
                "Add-Type -AssemblyName System.Windows.Forms,System.Drawing; $b=[System.Windows.Forms.Screen]::PrimaryScreen.Bounds; $bmp=New-Object System.Drawing.Bitmap($b.Width,$b.Height); $g=[System.Drawing.Graphics]::FromImage($bmp); $g.CopyFromScreen($b.Location,[System.Drawing.Point]::Empty,$b.Size); $bmp.Save('{escaped}',[System.Drawing.Imaging.ImageFormat]::Png)"
            );
            Command::new("powershell")
                .args(["-NoProfile", "-Command", &ps])
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        } else {
            Command::new("scrot")
                .args(["-o", &tmp_str])
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        };
        let mut bytes = std::fs::read(&temp.file).map_err(|_| {
            if captured {
                "Screenshot tool ran but produced no PNG output.".to_string()
            } else {
                "No screenshot tool available (install grim or scrot on Linux).".to_string()
            }
        })?;
        drop(temp);
        if bytes.is_empty() {
            return Err("Screenshot tool produced empty PNG output.".to_string());
        }
        let len = bytes.len();
        let res = copy_png_bytes_to_clipboard(&bytes);
        bytes.fill(0);
        res?;
        crate::p2p_chat_calls::set_screenshot_toast(Some(env!("CARGO_PKG_VERSION").to_string()));
        Ok(len)
    }
}

/// Decode PNG bytes into RGBA8 and copy them to the desktop clipboard via `arboard`.
pub fn copy_png_bytes_to_clipboard(png_bytes: &[u8]) -> Result<(), String> {
    #[cfg(all(
        any(feature = "aeon", feature = "desktop"),
        any(target_os = "linux", target_os = "macos", target_os = "windows")
    ))]
    {
        let img = image::load_from_memory(png_bytes)
            .map_err(|e| format!("Could not decode screenshot PNG: {e}"))?
            .to_rgba8();
        let (width, height) = img.dimensions();
        let mut clipboard = arboard::Clipboard::new()
            .map_err(|e| format!("Could not open clipboard: {e}"))?;
        clipboard
            .set_image(arboard::ImageData {
                width: width as usize,
                height: height as usize,
                bytes: std::borrow::Cow::Owned(img.into_raw()),
            })
            .map_err(|e| format!("Could not copy screenshot to clipboard: {e}"))?;
        Ok(())
    }
    #[cfg(not(all(
        any(feature = "aeon", feature = "desktop"),
        any(target_os = "linux", target_os = "macos", target_os = "windows")
    )))]
    {
        let _ = png_bytes;
        Err("Clipboard image copy requires desktop aeon build.".into())
    }
}

// ---------------------------------------------------------------------------
// Legacy Google Recovery Record Preservation (1:1 port of src/wallet/legacyGoogleRecovery.ts)
// ---------------------------------------------------------------------------

pub const LEGACY_GOOGLE_RECOVERY_KEY: &str = "handcash.brc250.emailRecovery.v1";

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "derivation")]
pub enum LegacyGoogleMaster {
    #[serde(rename = "brc-42")]
    Brc42,
    #[serde(rename = "brc-157")]
    Brc157 {
        #[serde(rename = "entropyLength")]
        entropy_length: u32,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyGoogleEnrollment {
    pub v: u32,
    pub host: String,
    pub email: String,
    pub authority_key: String,
    pub attester_key: String,
    pub master: LegacyGoogleMaster,
    pub mailbox_confirmed: bool,
    pub enrolled_at: u64,
}

fn legacy_google_storage_key(vault_id: Option<&str>) -> String {
    match vault_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(vid) => format!("{LEGACY_GOOGLE_RECOVERY_KEY}:{vid}"),
        None => LEGACY_GOOGLE_RECOVERY_KEY.to_string(),
    }
}

/// Read a saved retired BRC-250 Google recovery enrollment record safely (v == 1 only).
pub fn get_legacy_google_enrollment(
    durable: &handcash_shell::durable::DurableStore,
    vault_id: Option<&str>,
) -> Option<LegacyGoogleEnrollment> {
    let scoped = legacy_google_storage_key(vault_id);
    let raw = durable
        .get(&scoped)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            if scoped != LEGACY_GOOGLE_RECOVERY_KEY {
                durable.get(LEGACY_GOOGLE_RECOVERY_KEY).filter(|s| !s.trim().is_empty())
            } else {
                None
            }
        })?;
    let parsed: LegacyGoogleEnrollment = serde_json::from_str(&raw).ok()?;
    (parsed.v == 1).then_some(parsed)
}

/// Persist or clear a saved retired BRC-250 Google recovery enrollment record.
pub fn set_legacy_google_enrollment(
    durable: &handcash_shell::durable::DurableStore,
    vault_id: Option<&str>,
    enrollment: Option<&LegacyGoogleEnrollment>,
) -> bool {
    let key = legacy_google_storage_key(vault_id);
    match enrollment {
        Some(rec) => match serde_json::to_string(rec) {
            Ok(json) => durable.set(&key, &json, false),
            Err(_) => false,
        },
        None => durable.set(&key, "", false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpStream;

    fn build_triangle_glb() -> Vec<u8> {
        let mut bin = Vec::new();
        for f in [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
            bin.extend_from_slice(&f.to_le_bytes());
        }
        for i in [0u16, 1, 2, 0] {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        let json_str = format!(
            r##"{{"asset":{{"version":"2.0"}},"meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}},"indices":1}}]}}],"nodes":[{{"mesh":0}}],"accessors":[{{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"}},{{"bufferView":1,"componentType":5123,"count":3,"type":"SCALAR"}}],"bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":36}},{{"buffer":0,"byteOffset":36,"byteLength":6}}]}}"##
        );
        let mut json_bytes = json_str.into_bytes();
        while json_bytes.len() % 4 != 0 {
            json_bytes.push(b' ');
        }
        let total_len = 12 + 8 + json_bytes.len() + 8 + bin.len();
        let mut buf = Vec::with_capacity(total_len);
        buf.extend_from_slice(&0x4654_6C67u32.to_le_bytes());
        buf.extend_from_slice(&2u32.to_le_bytes());
        buf.extend_from_slice(&(total_len as u32).to_le_bytes());
        buf.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        buf.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
        buf.extend_from_slice(&json_bytes);
        buf.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        buf.extend_from_slice(&0x004E_4942u32.to_le_bytes());
        buf.extend_from_slice(&bin);
        buf
    }

    #[test]
    fn glb_inspector_and_wireframe_project_real_geometry() {
        assert!(inspect_glb_bytes(b"not-a-glb").is_err());
        let glb = build_triangle_glb();
        let (summary, svg) = render_glb_wireframe_svg(&glb, "Test <Model>").unwrap();
        assert_eq!(
            summary,
            GlbSummary {
                version: 2,
                mesh_count: 1,
                node_count: 1,
                vertex_count: 3,
            }
        );
        assert!(svg.contains("<svg"));
        assert!(svg.contains("Test &lt;Model&gt;"));
        assert_eq!(svg.matches("<line ").count(), 3, "triangle has 3 projected edges");
    }

    #[test]
    fn google_oauth_loopback_receives_callback_and_rejects_bad_state() {
        let handle = start_google_oauth_session("test-client").unwrap();
        assert!(handle.session.redirect_uri.starts_with("http://127.0.0.1:"));
        assert!(handle.session.auth_url.contains("code_challenge_method=S256"));
        assert!(handle.session.auth_url.contains(&format!("state={}", handle.session.state)));
        assert_eq!(handle.session.comparison_code.len(), 9);

        let mut stream = TcpStream::connect(format!("127.0.0.1:{}", handle.session.port)).unwrap();
        let req = format!(
            "GET /oauth/callback?code=auth-code-42&state={} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            handle.session.state
        );
        stream.write_all(req.as_bytes()).unwrap();
        let mut resp = String::new();
        let _ = stream.read_to_string(&mut resp);
        assert!(resp.contains("200 OK"));

        let cb = handle.wait_for_callback(Duration::from_secs(2)).unwrap();
        assert_eq!(cb.code, "auth-code-42");
        assert_eq!(cb.state, handle.session.state);

        let handle2 = start_google_oauth_session("test-client").unwrap();
        let mut stream2 = TcpStream::connect(format!("127.0.0.1:{}", handle2.session.port)).unwrap();
        stream2
            .write_all(b"GET /oauth/callback?code=evil&state=wrong HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut resp2 = String::new();
        let _ = stream2.read_to_string(&mut resp2);
        assert!(resp2.contains("400 Bad Request"));
        assert!(handle2.wait_for_callback(Duration::from_secs(2)).is_err());
    }

    #[test]
    fn legacy_google_enrollment_reads_v1_and_rejects_corrupt_or_unknown_versions() {
        let dir = std::env::temp_dir().join(format!("hc-legacy-google-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let durable = handcash_shell::durable::DurableStore::open(dir.clone()).unwrap();
        let saved = LegacyGoogleEnrollment {
            v: 1,
            host: "https://brc250-google.example".into(),
            email: "ann@gmail.com".into(),
            authority_key: "02aa".into(),
            attester_key: "02bb".into(),
            master: LegacyGoogleMaster::Brc42,
            mailbox_confirmed: true,
            enrolled_at: 1,
        };
        assert!(get_legacy_google_enrollment(&durable, None).is_none());
        assert!(set_legacy_google_enrollment(&durable, None, Some(&saved)));
        assert_eq!(get_legacy_google_enrollment(&durable, None), Some(saved.clone()));
        assert!(set_legacy_google_enrollment(&durable, None, None));
        assert!(get_legacy_google_enrollment(&durable, None).is_none());
        durable.set(LEGACY_GOOGLE_RECOVERY_KEY, "{not json", false);
        assert!(get_legacy_google_enrollment(&durable, None).is_none());
        let v2 = LegacyGoogleEnrollment { v: 2, ..saved };
        assert!(set_legacy_google_enrollment(&durable, None, Some(&v2)));
        assert!(get_legacy_google_enrollment(&durable, None).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
