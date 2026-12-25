//! Verified release updates with secp256k1 (BRC-100 identity-derived) manifest signatures,
//! SHA-256 checksums, atomic in-place binary replacement, and relaunch — while keeping wallet data isolated.
//!
//! Security (HC-S10-02): every release update MUST carry a pinned GitHub release URL,
//! a valid secp256k1 ECDSA signature over `handcash-release-manifest.json`, and a matching
//! SHA-256 checksum for the downloaded platform archive before staging, replacing,
//! or revealing it.
use crate::durable::DurableStore;
use base64::Engine as _;
use k256::ecdsa::{signature::Verifier, Signature, VerifyingKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

const KEY: &str = "handcash.update.mode";
const LIMIT: u64 = 2 * 1024 * 1024;
const MAX_MANIFEST_BYTES: u64 = 256 * 1024;
const MAX_SIG_BYTES: u64 = 1024;
const MAX_ARTIFACT_BYTES: u64 = 512 * 1024 * 1024;
const PREFIX: &str = "https://github.com/HandCash/HANDCASH-DESKTOP/releases/download/";

pub const RELEASE_MANIFEST_ASSET: &str = "handcash-release-manifest.json";
pub const RELEASE_MANIFEST_SIG_ASSET: &str = "handcash-release-manifest.json.sig";
pub const MANIFEST_SIGNING_DOMAIN: &[u8] = b"handcash-release-manifest-v1\n";

/// Fail-closed nothing-up-my-sleeve placeholder key (never valid for real manifest verification).
/// Kept separate from [`DEFAULT_RELEASE_SIGNING_PUBLIC_KEY_HEX`] so pinning a real key does not
/// make [`is_placeholder_signing_key_hex`] reject that real key.
pub const PLACEHOLDER_RELEASE_SIGNING_PUBLIC_KEY_HEX: &str =
    "026c9f4d8e2b71a035e4c8192f6b0d5a47f2e3819c4b5d6e7a8091a2b3c4d5e6f7";

/// Pinned secp256k1 compressed release-signing public key (33 bytes, 66-char hex).
/// Derived from the HandCash identity key under BRC-100 so release signing is identity-linked,
/// isolated, and revocable. Defaults to [`PLACEHOLDER_RELEASE_SIGNING_PUBLIC_KEY_HEX`] so unsigned
/// or unprovisioned builds fail closed until replaced with the real derived public key
/// (either directly or via `HANDCASH_RELEASE_SIGNING_PUBLIC_KEY_HEX` at release build time).
pub const DEFAULT_RELEASE_SIGNING_PUBLIC_KEY_HEX: &str =
    "036c453a2cb76a33d92b795ed24bfc3168a9174c9aa59e151091e9930e3720c453";

const SECP256K1_GENERATOR_EVEN: &str =
    "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
const SECP256K1_GENERATOR_ODD: &str =
    "0379be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";

/// Returns the active default secp256k1 release-signing public key hex (compile-time override if
/// provisioned in CI via `HANDCASH_RELEASE_SIGNING_PUBLIC_KEY_HEX`, else fail-closed placeholder).
pub fn active_default_signing_public_key_hex() -> &'static str {
    match option_env!("HANDCASH_RELEASE_SIGNING_PUBLIC_KEY_HEX") {
        Some(k) if !k.trim().is_empty() => k.trim(),
        _ => DEFAULT_RELEASE_SIGNING_PUBLIC_KEY_HEX,
    }
}

/// True when the provided key hex is the unprovisioned fail-closed NUMS placeholder.
pub fn is_placeholder_signing_key_hex(hex_str: &str) -> bool {
    hex_str
        .trim()
        .eq_ignore_ascii_case(PLACEHOLDER_RELEASE_SIGNING_PUBLIC_KEY_HEX)
}

type Push = Arc<dyn Fn(Value) + Send + Sync>;
type Fetch = Arc<dyn Fn() -> Result<Value, String> + Send + Sync>;
type FetchBytes = Arc<dyn Fn(&str, u64) -> Result<Vec<u8>, String> + Send + Sync>;
type OpenArtifact = Arc<dyn Fn(&Path) -> Result<(), String> + Send + Sync>;
type Relaunch = Arc<dyn Fn(&Path) -> Result<(), String> + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq)]
struct ReleaseCandidate {
    version: String,
    tag: String,
    asset_name: String,
    asset_url: String,
    manifest_url: String,
    sig_url: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingRelease {
    version: String,
    tag: String,
    asset_name: String,
    url: String,
    expected_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct StagedRelease {
    version: String,
    archive_sha256: String,
    primary_bin_name: String,
    primary_sha256: String,
    webview_bin_name: Option<String>,
}

struct State {
    status: Value,
    pending: Option<PendingRelease>,
    staged: Option<StagedRelease>,
    checking: bool,
    downloading: bool,
    installing: bool,
    generation: u64,
}

pub struct ReleaseUpdater {
    state: Mutex<State>,
    push: Mutex<Option<Push>>,
    store: Arc<DurableStore>,
    started: std::sync::atomic::AtomicBool,
    fetch: Fetch,
    fetch_bytes: FetchBytes,
    open_artifact: OpenArtifact,
    relaunch_fn: Relaunch,
    signing_public_key: Mutex<[u8; 33]>,
    download_dir: PathBuf,
    staging_dir: PathBuf,
    os: String,
    arch: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PreIdent {
    Num(u64),
    Text(String),
}

impl Ord for PreIdent {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        match (self, other) {
            (Self::Num(a), Self::Num(b)) => a.cmp(b),
            (Self::Num(_), Self::Text(_)) => std::cmp::Ordering::Less,
            (Self::Text(_), Self::Num(_)) => std::cmp::Ordering::Greater,
            (Self::Text(a), Self::Text(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreIdent {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ParsedVersion {
    core: [u64; 3],
    prerelease: Vec<PreIdent>,
}

impl Ord for ParsedVersion {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        match self.core.cmp(&other.core) {
            std::cmp::Ordering::Equal => match (self.prerelease.is_empty(), other.prerelease.is_empty()) {
                (true, true) => std::cmp::Ordering::Equal,
                // Stable release ranks higher than prerelease of the same core version
                // (e.g. 1.3.736 > 1.3.736-nightly.42).
                (true, false) => std::cmp::Ordering::Greater,
                (false, true) => std::cmp::Ordering::Less,
                (false, false) => self.prerelease.cmp(&other.prerelease),
            },
            ord => ord,
        }
    }
}

impl PartialOrd for ParsedVersion {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

pub fn is_nightly_version(s: &str) -> bool {
    let trimmed = s.trim();
    let stripped = trimmed.strip_prefix('v').unwrap_or(trimmed);
    let Some((_, suffix)) = stripped.split_once('-') else {
        return false;
    };
    suffix
        .split('.')
        .next()
        .is_some_and(|head| head.eq_ignore_ascii_case("nightly"))
}

fn parse_version(s: &str) -> Option<ParsedVersion> {
    let s = s.trim().strip_prefix('v').unwrap_or(s.trim());
    let mut parts = s.splitn(2, '-');
    let numbers = parts.next()?;
    let mut prerelease = Vec::new();
    if let Some(suffix) = parts.next() {
        if suffix.is_empty()
            || !suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        {
            return None;
        }
        for seg in suffix.split('.') {
            if seg.is_empty() {
                return None;
            }
            if seg.bytes().all(|b| b.is_ascii_digit()) {
                prerelease.push(PreIdent::Num(seg.parse().ok()?));
            } else {
                prerelease.push(PreIdent::Text(seg.to_ascii_lowercase()));
            }
        }
    }
    let values: Vec<_> = numbers.split('.').collect();
    if values.len() != 3
        || values
            .iter()
            .any(|s| s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    Some(ParsedVersion {
        core: [values[0].parse().ok()?, values[1].parse().ok()?, values[2].parse().ok()?],
        prerelease,
    })
}

#[cfg(test)]
fn version(s: &str) -> Option<[u64; 3]> {
    parse_version(s).map(|v| v.core)
}

fn parse_hex_32(hex_str: &str, label: &str) -> Result<[u8; 32], String> {
    let trimmed = hex_str.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("Invalid {label}"));
    }
    let bytes = hex::decode(trimmed).map_err(|_| format!("Invalid {label}"))?;
    let arr: [u8; 32] = bytes.try_into().map_err(|_| format!("Invalid {label}"))?;
    Ok(arr)
}

fn parse_signing_public_key(hex_str: &str) -> Result<[u8; 33], String> {
    let trimmed = hex_str.trim();
    if trimmed.len() != 66 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Invalid release signing public key (expected 33-byte compressed secp256k1 hex)".into());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower == SECP256K1_GENERATOR_EVEN || lower == SECP256K1_GENERATOR_ODD {
        return Err("Release signing public key must not be the secp256k1 generator point".into());
    }
    let bytes = hex::decode(&lower).map_err(|_| "Invalid release signing public key".to_string())?;
    let arr: [u8; 33] = bytes
        .try_into()
        .map_err(|_| "Invalid release signing public key".to_string())?;
    if arr[0] != 0x02 && arr[0] != 0x03 {
        return Err("Invalid release signing public key prefix (expected 02 or 03)".into());
    }
    if is_placeholder_signing_key_hex(&lower) {
        return Ok(arr);
    }
    VerifyingKey::from_sec1_bytes(&arr)
        .map_err(|_| "Invalid secp256k1 release signing public key".to_string())?;
    Ok(arr)
}

/// Domain-separated message signed by the HandCash BRC-100 derived secp256k1 signing key.
pub fn manifest_signing_message(manifest_bytes: &[u8]) -> Vec<u8> {
    let mut msg = Vec::with_capacity(MANIFEST_SIGNING_DOMAIN.len() + manifest_bytes.len());
    msg.extend_from_slice(MANIFEST_SIGNING_DOMAIN);
    msg.extend_from_slice(manifest_bytes);
    msg
}

/// Decode a secp256k1 ECDSA signature from raw 64-byte compact/DER bytes, hex, or base64 text.
pub fn decode_secp256k1_signature(raw: &[u8]) -> Result<Signature, String> {
    if raw.len() == 64 {
        if let Ok(sig) = Signature::from_slice(raw) {
            return Ok(sig);
        }
    }
    if let Ok(sig) = Signature::from_der(raw) {
        return Ok(sig);
    }
    let text = std::str::from_utf8(raw)
        .map_err(|_| "Malformed release manifest signature".to_string())?
        .trim();
    if text.is_empty() {
        return Err("Missing release manifest signature".into());
    }
    let decoded = if text.len() % 2 == 0 && text.bytes().all(|b| b.is_ascii_hexdigit()) {
        hex::decode(text).map_err(|_| "Malformed release manifest signature".to_string())?
    } else {
        base64::engine::general_purpose::STANDARD
            .decode(text)
            .map_err(|_| "Malformed release manifest signature".to_string())?
    };
    if decoded.len() == 64 {
        Signature::from_slice(&decoded)
            .map_err(|_| "Invalid release manifest signature".to_string())
    } else {
        Signature::from_der(&decoded)
            .map_err(|_| "Invalid release manifest signature".to_string())
    }
}

/// Verify a secp256k1 ECDSA signature over `MANIFEST_SIGNING_DOMAIN || manifest_bytes`.
pub fn verify_manifest_signature(
    manifest_bytes: &[u8],
    raw_sig: &[u8],
    public_key: &[u8; 33],
) -> Result<(), String> {
    if *public_key == [0u8; 33] {
        return Err("Release signing public key is unconfigured".into());
    }
    let pub_hex = hex::encode(public_key);
    if is_placeholder_signing_key_hex(&pub_hex) {
        return Err("Release signing public key is unconfigured placeholder".into());
    }
    if manifest_bytes.is_empty() {
        return Err("Empty release manifest".into());
    }
    let sig = decode_secp256k1_signature(raw_sig)?;
    let vk = VerifyingKey::from_sec1_bytes(public_key)
        .map_err(|_| "Invalid secp256k1 release signing public key".to_string())?;
    let msg = manifest_signing_message(manifest_bytes);
    vk.verify(&msg, &sig)
        .map_err(|_| "Release manifest signature verification failed".to_string())
}

/// Verify the manifest secp256k1 signature first, then validate tag/version binding and
/// return the expected lowercase 64-hex SHA-256 checksum for `expected_asset_name`.
pub fn verify_signed_manifest(
    manifest_bytes: &[u8],
    raw_sig: &[u8],
    public_key: &[u8; 33],
    expected_tag: &str,
    expected_version: &str,
    expected_asset_name: &str,
) -> Result<String, String> {
    verify_manifest_signature(manifest_bytes, raw_sig, public_key)?;
    let parsed: Value = serde_json::from_slice(manifest_bytes)
        .map_err(|_| "Invalid release manifest JSON".to_string())?;
    let obj = parsed
        .as_object()
        .ok_or_else(|| "Invalid release manifest JSON".to_string())?;
    let tag = obj
        .get("tag")
        .and_then(Value::as_str)
        .ok_or_else(|| "Release manifest missing tag".to_string())?;
    if tag != expected_tag {
        return Err("Release manifest tag mismatch".into());
    }
    let ver = obj
        .get("version")
        .and_then(Value::as_str)
        .ok_or_else(|| "Release manifest missing version".to_string())?;
    if ver != expected_version {
        return Err("Release manifest version mismatch".into());
    }
    let artifacts = obj
        .get("artifacts")
        .and_then(Value::as_object)
        .ok_or_else(|| "Release manifest missing artifacts".to_string())?;
    let entry = artifacts
        .get(expected_asset_name)
        .ok_or_else(|| "Release manifest missing artifact checksum".to_string())?;
    let raw_sha = entry
        .get("sha256")
        .and_then(Value::as_str)
        .or_else(|| entry.as_str())
        .ok_or_else(|| "Release manifest missing artifact sha256".to_string())?;
    let sha_bytes = parse_hex_32(raw_sha, "artifact sha256")?;
    Ok(hex::encode(sha_bytes))
}

/// Stream-verify an artifact reader against `expected_sha256_hex` (bounded by `max_bytes`).
pub fn verify_artifact_sha256(
    reader: impl Read,
    expected_sha256_hex: &str,
    max_bytes: u64,
) -> Result<Vec<u8>, String> {
    let expected = parse_hex_32(expected_sha256_hex, "expected artifact sha256")?;
    let mut limited = reader.take(max_bytes.saturating_add(1));
    let mut hasher = Sha256::new();
    let mut out = Vec::new();
    let mut chunk = [0u8; 64 * 1024];
    loop {
        let n = limited
            .read(&mut chunk)
            .map_err(|_| "Release artifact could not be read".to_string())?;
        if n == 0 {
            break;
        }
        if (out.len() as u64).saturating_add(n as u64) > max_bytes {
            return Err("Release artifact too large".into());
        }
        hasher.update(&chunk[..n]);
        out.extend_from_slice(&chunk[..n]);
    }
    let actual = hasher.finalize();
    let mut diff = actual.len() ^ expected.len();
    for (&a, &b) in actual.iter().zip(expected.iter()) {
        diff |= usize::from(a ^ b);
    }
    if diff != 0 {
        return Err("Release checksum mismatch — download rejected.".to_string());
    }
    Ok(out)
}

fn select_candidate(
    releases: &Value,
    current: &str,
    os: &str,
    arch: &str,
    include_nightly: bool,
) -> Option<ReleaseCandidate> {
    let current = parse_version(current)?;
    let mut best: Option<(ParsedVersion, ReleaseCandidate)> = None;
    for release in releases.as_array()? {
        if release["draft"] == true {
            continue;
        }
        let Some(tag) = release["tag_name"].as_str() else {
            continue;
        };
        let tag = tag.trim();
        let v = tag.strip_prefix('v').unwrap_or(tag);
        if !include_nightly && is_nightly_version(v) {
            continue;
        }
        let Some(parsed) = parse_version(v) else {
            continue;
        };
        if parsed <= current || best.as_ref().is_some_and(|b| parsed <= b.0) {
            continue;
        }
        let asset_name = format!("HandCash-{v}-{arch}-{os}.zip");
        let expected_asset_url = format!("{PREFIX}{tag}/{asset_name}");
        let expected_manifest_url = format!("{PREFIX}{tag}/{RELEASE_MANIFEST_ASSET}");
        let expected_sig_url = format!("{PREFIX}{tag}/{RELEASE_MANIFEST_SIG_ASSET}");
        let Some(assets) = release["assets"].as_array() else {
            continue;
        };
        let mut asset_url: Option<String> = None;
        let mut manifest_url: Option<String> = None;
        let mut sig_url: Option<String> = None;
        for asset in assets {
            let Some(name) = asset["name"].as_str() else {
                continue;
            };
            let Some(url) = asset["browser_download_url"].as_str() else {
                continue;
            };
            // Exact repository, tag and asset; no arbitrary URLs from release metadata.
            if name == asset_name && url == expected_asset_url {
                asset_url = Some(url.to_string());
            } else if name == RELEASE_MANIFEST_ASSET && url == expected_manifest_url {
                manifest_url = Some(url.to_string());
            } else if name == RELEASE_MANIFEST_SIG_ASSET && url == expected_sig_url {
                sig_url = Some(url.to_string());
            }
        }
        if let (Some(asset_url), Some(manifest_url), Some(sig_url)) =
            (asset_url, manifest_url, sig_url)
        {
            best = Some((
                parsed,
                ReleaseCandidate {
                    version: v.into(),
                    tag: tag.into(),
                    asset_name,
                    asset_url,
                    manifest_url,
                    sig_url,
                },
            ));
        }
    }
    best.map(|(_, c)| c)
}

fn read_json(reader: impl Read) -> Result<Value, String> {
    let mut bytes = Vec::new();
    reader
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "Release response could not be read")?;
    if bytes.len() as u64 > LIMIT {
        return Err("Release response too large".into());
    }
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| "Invalid release response")?;
    if !value.is_array() {
        return Err("Invalid release response".into());
    }
    Ok(value)
}

fn read_bounded(reader: impl Read, limit: u64) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    reader
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| "Release asset could not be read")?;
    if bytes.len() as u64 > limit {
        return Err("Release asset too large".into());
    }
    Ok(bytes)
}

fn is_allowed_release_redirect_host(host: &str) -> bool {
    matches!(
        host.to_ascii_lowercase().as_str(),
        "github.com" | "objects.githubusercontent.com" | "release-assets.githubusercontent.com"
    )
}

fn fetch() -> Result<Value, String> {
    let client = reqwest::blocking::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(25))
        .connect_timeout(Duration::from_secs(10))
        .user_agent("HandCash-Desktop")
        .build()
        .map_err(|_| "Update client unavailable")?;
    let response = client
        .get("https://api.github.com/repos/HandCash/HANDCASH-DESKTOP/releases?per_page=20")
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .send()
        .map_err(|_| "Update check failed or timed out")?;
    if !response.status().is_success() {
        return Err(format!("GitHub release check failed ({})", response.status().as_u16()));
    }
    read_json(response)
}

fn fetch_pinned_bytes(url: &str, limit: u64) -> Result<Vec<u8>, String> {
    if !url.starts_with(PREFIX) {
        return Err("Release URL is outside the pinned repository prefix".into());
    }
    let redirect_policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 3 {
            return attempt.error("Too many release redirects");
        }
        let next = attempt.url();
        if next.scheme() != "https" {
            return attempt.error("Release redirect must use HTTPS");
        }
        let Some(host) = next.host_str() else {
            return attempt.error("Release redirect missing host");
        };
        if !is_allowed_release_redirect_host(host) {
            return attempt.error("Release redirect host not pinned");
        }
        attempt.follow()
    });
    let client = reqwest::blocking::Client::builder()
        .https_only(true)
        .redirect(redirect_policy)
        .timeout(Duration::from_secs(60))
        .connect_timeout(Duration::from_secs(10))
        .user_agent("HandCash-Desktop")
        .build()
        .map_err(|_| "Update client unavailable")?;
    let response = client
        .get(url)
        .send()
        .map_err(|_| "Release asset download failed or timed out")?;
    if !response.status().is_success() {
        return Err(format!("Release asset fetch failed ({})", response.status().as_u16()));
    }
    read_bounded(response, limit)
}

fn default_open_artifact(path: &Path) -> Result<(), String> {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    {
        let target = path.parent().unwrap_or(path);
        open::that(target).map_err(|_| "Verified download could not be opened.".to_string())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = path;
        Err("Opening external downloads is not supported on this platform.".to_string())
    }
}

fn write_verified_artifact(dir: &Path, asset_name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    if asset_name.is_empty()
        || asset_name.contains('/')
        || asset_name.contains('\\')
        || asset_name.contains("..")
    {
        return Err("Invalid release artifact filename".into());
    }
    if let Ok(meta) = std::fs::symlink_metadata(dir) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err("Refusing to write verified update into unsafe download path".into());
        }
    }
    std::fs::create_dir_all(dir)
        .map_err(|_| "Could not prepare verified update folder".to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    let dest = dir.join(asset_name);
    let tmp = dir.join(format!(".{asset_name}.tmp-verify"));
    for p in [&tmp, &dest] {
        if let Ok(meta) = std::fs::symlink_metadata(p) {
            if meta.file_type().is_symlink() {
                return Err("Refusing to overwrite symlinked update artifact".into());
            }
        }
    }
    std::fs::write(&tmp, bytes)
        .map_err(|_| "Could not save verified release archive".to_string())?;
    if std::fs::rename(&tmp, &dest).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return Err("Could not finalize verified release archive".into());
    }
    Ok(dest)
}

struct ExtractedBinaries {
    primary_name: String,
    primary_bytes: Vec<u8>,
    webview: Option<(String, Vec<u8>)>,
}

fn expected_binary_names(os: &str) -> Option<(&'static str, &'static str)> {
    match os {
        "linux" => Some(("handcash-aeon", "handcash-webview")),
        "win" => Some(("handcash-aeon.exe", "handcash-webview.exe")),
        _ => None,
    }
}

/// Validates and normalizes a ZIP central-directory entry path to POSIX `'/'`
/// separators so legacy Windows archives using relative `'\'` separators can
/// still update safely, while strictly rejecting NUL bytes, leading `'/'` or
/// `'\'`, Windows drive prefixes (such as `C:`), and `'..'` traversal segments.
fn normalize_safe_zip_entry_name(name: &str) -> Option<std::borrow::Cow<'_, str>> {
    if name.is_empty()
        || name.starts_with('/')
        || name.starts_with('\\')
        || name.bytes().any(|b| b == 0)
    {
        return None;
    }
    let bytes = name.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return None;
    }
    let normalized = if name.contains('\\') {
        std::borrow::Cow::Owned(name.replace('\\', "/"))
    } else {
        std::borrow::Cow::Borrowed(name)
    };
    for part in normalized.split('/') {
        if part == ".." {
            return None;
        }
        let pb = part.as_bytes();
        if pb.len() >= 2 && pb[0].is_ascii_alphabetic() && pb[1] == b':' {
            return None;
        }
    }
    Some(normalized)
}

#[cfg(test)]
fn is_safe_zip_entry_name(name: &str) -> bool {
    normalize_safe_zip_entry_name(name).is_some()
}

fn read_u16_le(buf: &[u8], off: usize) -> Option<u16> {
    let b: [u8; 2] = buf.get(off..off.checked_add(2)?)?.try_into().ok()?;
    Some(u16::from_le_bytes(b))
}

fn read_u32_le(buf: &[u8], off: usize) -> Option<u32> {
    let b: [u8; 4] = buf.get(off..off.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_le_bytes(b))
}

/// Extracts the verified HandCash Desktop executable (and optional `handcash-webview`
/// companion) from a SHA-256-verified ZIP archive. Pure Rust (Stored + Deflate via
/// `flate2`), rejecting zip-slip paths, symlinks, and oversized entries.
///
/// Returns `Ok(None)` when the archive is not an in-place-replaceable ZIP (for example
/// macOS `.app` bundles or non-zip sideload packages), so the caller can fall back to
/// revealing the verified archive.
fn extract_verified_release_binaries(
    zip_bytes: &[u8],
    os: &str,
) -> Result<Option<ExtractedBinaries>, String> {
    let Some((primary_name, webview_name)) = expected_binary_names(os) else {
        return Ok(None);
    };
    if zip_bytes.len() < 22 {
        return Ok(None);
    }
    let min_pos = zip_bytes.len().saturating_sub(22 + 65535);
    let mut eocd_pos = None;
    let mut i = zip_bytes.len() - 22;
    loop {
        if read_u32_le(zip_bytes, i) == Some(0x0605_4b50) {
            let comment_len = read_u16_le(zip_bytes, i + 20).unwrap_or(0) as usize;
            if i + 22 + comment_len == zip_bytes.len() {
                eocd_pos = Some(i);
                break;
            }
        }
        if i == min_pos {
            break;
        }
        i -= 1;
    }
    let Some(eocd) = eocd_pos else {
        return Ok(None);
    };
    let cd_entries = read_u16_le(zip_bytes, eocd + 10).ok_or("Malformed release zip EOCD")? as usize;
    let cd_size = read_u32_le(zip_bytes, eocd + 12).ok_or("Malformed release zip EOCD")? as usize;
    let cd_offset = read_u32_le(zip_bytes, eocd + 16).ok_or("Malformed release zip EOCD")? as usize;
    let cd_end = cd_offset
        .checked_add(cd_size)
        .filter(|&end| end <= eocd)
        .ok_or("Malformed release zip central directory")?;

    let primary_nested = format!("HandCash/{primary_name}");
    let webview_nested = format!("HandCash/{webview_name}");

    let mut primary_bytes: Option<Vec<u8>> = None;
    let mut webview_bytes: Option<Vec<u8>> = None;
    let mut cursor = cd_offset;
    for _ in 0..cd_entries {
        if cursor + 46 > cd_end || read_u32_le(zip_bytes, cursor) != Some(0x0201_4b50) {
            return Err("Malformed release zip central directory entry".into());
        }
        let method = read_u16_le(zip_bytes, cursor + 10).ok_or("Malformed zip entry")?;
        let comp_size = read_u32_le(zip_bytes, cursor + 20).ok_or("Malformed zip entry")? as usize;
        let uncomp_size = read_u32_le(zip_bytes, cursor + 24).ok_or("Malformed zip entry")? as usize;
        let name_len = read_u16_le(zip_bytes, cursor + 28).ok_or("Malformed zip entry")? as usize;
        let extra_len = read_u16_le(zip_bytes, cursor + 30).ok_or("Malformed zip entry")? as usize;
        let comment_len = read_u16_le(zip_bytes, cursor + 32).ok_or("Malformed zip entry")? as usize;
        let ext_attrs = read_u32_le(zip_bytes, cursor + 38).ok_or("Malformed zip entry")?;
        let local_off = read_u32_le(zip_bytes, cursor + 42).ok_or("Malformed zip entry")? as usize;

        let name_start = cursor + 46;
        let name_end = name_start
            .checked_add(name_len)
            .filter(|&e| e <= cd_end)
            .ok_or("Malformed zip filename bounds")?;
        let entry_name = std::str::from_utf8(&zip_bytes[name_start..name_end])
            .map_err(|_| "Non-UTF-8 release zip entry".to_string())?;
        let Some(normalized_name) = normalize_safe_zip_entry_name(entry_name) else {
            return Err("Refusing unsafe path in release zip".into());
        };
        let unix_mode = (ext_attrs >> 16) & 0o170000;
        let is_symlink = unix_mode == 0o120000;

        let norm = normalized_name.as_ref();
        let is_primary = norm == primary_nested.as_str() || norm == primary_name;
        let is_webview = norm == webview_nested.as_str() || norm == webview_name;
        if is_primary || is_webview {
            if is_symlink {
                return Err("Refusing symlinked executable in release zip".into());
            }
            if uncomp_size == 0 || (uncomp_size as u64) > MAX_ARTIFACT_BYTES {
                return Err("Release executable size out of bounds".into());
            }
            if local_off + 30 > cd_offset || read_u32_le(zip_bytes, local_off) != Some(0x0403_4b50) {
                return Err("Malformed release zip local header".into());
            }
            let l_name_len = read_u16_le(zip_bytes, local_off + 26).ok_or("Malformed local header")? as usize;
            let l_extra_len = read_u16_le(zip_bytes, local_off + 28).ok_or("Malformed local header")? as usize;
            let data_start = local_off
                .checked_add(30)
                .and_then(|v| v.checked_add(l_name_len))
                .and_then(|v| v.checked_add(l_extra_len))
                .ok_or("Malformed local header offset")?;
            let data_end = data_start
                .checked_add(comp_size)
                .filter(|&e| e <= cd_offset)
                .ok_or("Release zip compressed data out of bounds")?;
            let comp_slice = &zip_bytes[data_start..data_end];
            let extracted = match method {
                0 => {
                    if comp_slice.len() != uncomp_size {
                        return Err("Stored release binary length mismatch".into());
                    }
                    comp_slice.to_vec()
                }
                8 => {
                    let mut decoder = flate2::read::DeflateDecoder::new(comp_slice);
                    let mut out = Vec::with_capacity(uncomp_size.min(8 * 1024 * 1024));
                    decoder
                        .by_ref()
                        .take(MAX_ARTIFACT_BYTES.saturating_add(1))
                        .read_to_end(&mut out)
                        .map_err(|_| "Could not decompress release binary".to_string())?;
                    if (out.len() as u64) > MAX_ARTIFACT_BYTES || out.len() != uncomp_size {
                        return Err("Decompressed release binary size mismatch".into());
                    }
                    out
                }
                _ => return Err(format!("Unsupported zip compression method ({method})")),
            };
            if is_primary {
                primary_bytes = Some(extracted);
            } else {
                webview_bytes = Some(extracted);
            }
        }
        cursor = name_end
            .checked_add(extra_len)
            .and_then(|v| v.checked_add(comment_len))
            .filter(|&e| e <= cd_end)
            .ok_or("Malformed zip central directory cursor")?;
    }

    let Some(primary_bytes) = primary_bytes else {
        return Ok(None);
    };
    Ok(Some(ExtractedBinaries {
        primary_name: primary_name.to_string(),
        primary_bytes,
        webview: webview_bytes.map(|b| (webview_name.to_string(), b)),
    }))
}

fn reject_symlink(path: &Path, label: &str) -> Result<(), String> {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(format!("Refusing symlinked {label}"));
        }
    }
    Ok(())
}

/// Atomically stages extracted verified binaries into `staging_dir` (`update-ready/`).
fn stage_verified_binaries(
    staging_dir: &Path,
    ver: &str,
    archive_sha256: &str,
    bins: &ExtractedBinaries,
) -> Result<StagedRelease, String> {
    let parent = staging_dir
        .parent()
        .ok_or_else(|| "Invalid update staging path".to_string())?;
    reject_symlink(parent, "update staging parent")?;
    reject_symlink(staging_dir, "update staging directory")?;
    std::fs::create_dir_all(parent)
        .map_err(|_| "Could not prepare update staging parent".to_string())?;

    let next = parent.join("update-ready.next");
    reject_symlink(&next, "update staging temp dir")?;
    let _ = std::fs::remove_dir_all(&next);
    std::fs::create_dir_all(&next)
        .map_err(|_| "Could not create update staging directory".to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&next, std::fs::Permissions::from_mode(0o700));
    }

    let primary_dest = next.join(&bins.primary_name);
    std::fs::write(&primary_dest, &bins.primary_bytes)
        .map_err(|_| "Could not write staged update binary".to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&primary_dest, std::fs::Permissions::from_mode(0o755));
    }
    let primary_sha256 = hex::encode(Sha256::digest(&bins.primary_bytes));

    let mut webview_bin_name = None;
    if let Some((ref wv_name, ref wv_bytes)) = bins.webview {
        let wv_dest = next.join(wv_name);
        std::fs::write(&wv_dest, wv_bytes)
            .map_err(|_| "Could not write staged webview binary".to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&wv_dest, std::fs::Permissions::from_mode(0o755));
        }
        webview_bin_name = Some(wv_name.clone());
    }

    write_atomic(&next.join("version.txt"), &format!("{ver}\n"))
        .map_err(|_| "Could not write staged version metadata".to_string())?;
    write_atomic(&next.join("archive-sha256.txt"), &format!("{archive_sha256}\n"))
        .map_err(|_| "Could not write staged archive checksum".to_string())?;
    write_atomic(&next.join("primary-sha256.txt"), &format!("{primary_sha256}\n"))
        .map_err(|_| "Could not write staged binary checksum".to_string())?;

    if staging_dir.exists() {
        let stale = parent.join(format!("update-ready.stale-{}", now_ms()));
        std::fs::rename(staging_dir, &stale)
            .map_err(|_| "Could not rotate previous staged update".to_string())?;
        let _ = std::fs::remove_dir_all(&stale);
    }
    if std::fs::rename(&next, staging_dir).is_err() {
        let _ = std::fs::remove_dir_all(&next);
        return Err("Could not finalize staged update".into());
    }
    Ok(StagedRelease {
        version: ver.to_string(),
        archive_sha256: archive_sha256.to_string(),
        primary_bin_name: bins.primary_name.clone(),
        primary_sha256,
        webview_bin_name,
    })
}

/// Inspects an existing `staging_dir` on startup: removes it if already installed
/// (`staged <= current`), or restores a verified `StagedRelease` only when its
/// `primary-sha256.txt` matches the staged binary on disk.
fn load_or_clean_staged_release(
    staging_dir: &Path,
    current: &str,
    os: &str,
) -> Option<StagedRelease> {
    let (primary_name, webview_name) = expected_binary_names(os)?;
    let primary_path = staging_dir.join(primary_name);
    if !primary_path.is_file() {
        return None;
    }
    let staged_ver = std::fs::read_to_string(staging_dir.join("version.txt"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())?;
    if let (Some(sv), Some(cv)) = (parse_version(&staged_ver), parse_version(current)) {
        if sv <= cv {
            let _ = std::fs::remove_dir_all(staging_dir);
            return None;
        }
    }
    let expected_primary_sha = std::fs::read_to_string(staging_dir.join("primary-sha256.txt"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())?;
    let archive_sha256 = std::fs::read_to_string(staging_dir.join("archive-sha256.txt"))
        .ok()
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let bytes = std::fs::read(&primary_path).ok()?;
    if verify_artifact_sha256(bytes.as_slice(), &expected_primary_sha, MAX_ARTIFACT_BYTES).is_err() {
        return None;
    }
    let webview_bin_name = staging_dir
        .join(webview_name)
        .is_file()
        .then(|| webview_name.to_string());
    Some(StagedRelease {
        version: staged_ver,
        archive_sha256,
        primary_bin_name: primary_name.to_string(),
        primary_sha256: expected_primary_sha,
        webview_bin_name,
    })
}

/// Ensures the target binary path is isolated from wallet data directories and files.
fn ensure_isolated_target_bin(target_bin: &Path, store_dir: &Path) -> Result<(), String> {
    let target_parent = target_bin
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| "Target binary has no parent directory".to_string())?;
    let file_name = target_bin
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    let lower = file_name.to_ascii_lowercase();
    if lower.is_empty()
        || lower.ends_with(".sqlite")
        || lower.ends_with(".db")
        || lower.ends_with(".json")
        || lower == "instance.lock"
        || lower == "durable"
    {
        return Err("Refusing to replace a wallet data path".into());
    }
    let canon_store = std::fs::canonicalize(store_dir).unwrap_or_else(|_| store_dir.to_path_buf());
    let canon_parent =
        std::fs::canonicalize(target_parent).unwrap_or_else(|_| target_parent.to_path_buf());
    if canon_parent.starts_with(&canon_store) {
        return Err("Refusing to install binary inside wallet data directory".into());
    }
    if let Some(wallet_root) = canon_store
        .file_name()
        .filter(|n| *n == "durable")
        .and_then(|_| canon_store.parent())
    {
        if canon_parent.starts_with(wallet_root) {
            return Err("Refusing to install binary inside wallet data directory".into());
        }
    }
    Ok(())
}

fn swap_one_binary(staged_src: &Path, target: &Path) -> Result<(), String> {
    let parent = target
        .parent()
        .ok_or_else(|| "Target binary has no parent directory".to_string())?;
    let name = target
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| "Invalid target binary name".to_string())?;
    let new_tmp = parent.join(format!("{name}.new"));
    let prev = parent.join(format!("{name}.previous"));
    reject_symlink(&new_tmp, "temporary update binary")?;
    reject_symlink(&prev, "backup binary")?;
    reject_symlink(target, "target binary")?;
    std::fs::copy(staged_src, &new_tmp)
        .map_err(|e| format!("Failed to copy staged binary into install dir: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&new_tmp, std::fs::Permissions::from_mode(0o755));
    }
    let had_target = target.exists();
    if had_target {
        let _ = std::fs::remove_file(&prev);
        std::fs::rename(target, &prev)
            .map_err(|e| format!("Failed to back up current binary: {e}"))?;
    }
    if let Err(err) = std::fs::rename(&new_tmp, target) {
        let _ = std::fs::remove_file(&new_tmp);
        if had_target && prev.exists() {
            let _ = std::fs::rename(&prev, target);
        }
        return Err(format!("Failed to move new binary into place: {err}"));
    }
    Ok(())
}

impl ReleaseUpdater {
    pub fn new(store: Arc<DurableStore>, current: &str, platform: &str) -> Arc<Self> {
        let mode = store
            .get(KEY)
            .filter(|m| m == "manual" || m == "none")
            .unwrap_or("default".into());
        let signing_public_key = parse_signing_public_key(active_default_signing_public_key_hex())
            .expect("pinned release signing public key must be valid 33-byte compressed secp256k1 hex");
        let download_dir = store.dir().join("verified-updates");
        let staging_dir = store.dir().join("update-ready");
        let os = match platform {
            "win32" => "win",
            "darwin" => "mac",
            "android" => "android",
            "ios" => "ios",
            _ => "linux",
        }
        .to_string();
        let initial_staged = if mode == "none" {
            None
        } else {
            load_or_clean_staged_release(&staging_dir, current, &os)
        };
        let (initial_phase, initial_avail, initial_can_install, initial_sha, initial_pct) =
            if let Some(ref st) = initial_staged {
                (
                    "ready",
                    json!(st.version),
                    true,
                    if st.archive_sha256.is_empty() {
                        Value::Null
                    } else {
                        json!(st.archive_sha256)
                    },
                    json!(100),
                )
            } else {
                ("idle", Value::Null, false, Value::Null, Value::Null)
            };
        Arc::new(Self {
            state: Mutex::new(State {
                status: json!({
                    "phase": initial_phase,
                    "mode": mode,
                    "channel": "stable",
                    "currentVersion": current,
                    "availableVersion": initial_avail,
                    "percent": initial_pct,
                    "error": null,
                    "canInstall": initial_can_install,
                    "verifiedSha256": initial_sha,
                    "sideloadManual": false
                }),
                pending: None,
                staged: initial_staged,
                checking: false,
                downloading: false,
                installing: false,
                generation: 0,
            }),
            push: Mutex::new(None),
            store,
            fetch: Arc::new(fetch),
            fetch_bytes: Arc::new(fetch_pinned_bytes),
            open_artifact: Arc::new(default_open_artifact),
            relaunch_fn: Arc::new(|p| relaunch(p).map_err(|e| e.to_string())),
            signing_public_key: Mutex::new(signing_public_key),
            download_dir,
            staging_dir,
            started: std::sync::atomic::AtomicBool::new(false),
            os,
            arch: if cfg!(target_arch = "aarch64") { "arm64" } else { "x64" }.into(),
        })
    }

    /// Configure a pinned 33-byte compressed secp256k1 release-signing public key (hex).
    pub fn set_signing_public_key(&self, key_hex: &str) -> Result<(), String> {
        let key = parse_signing_public_key(key_hex)?;
        *self.signing_public_key.lock().unwrap_or_else(|e| e.into_inner()) = key;
        Ok(())
    }

    pub fn set_push(&self, push: impl Fn(Value) + Send + Sync + 'static) {
        *self.push.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(push));
    }

    fn publish(&self, status: Value) -> Value {
        // Serialize delivery and skip snapshots superseded before publication.
        // The handler only queues a host event; it must not reenter this updater.
        let push = self.push.lock().unwrap_or_else(|e| e.into_inner());
        if self.status() == status {
            if let Some(push) = push.as_ref() {
                push(status.clone());
            }
        }
        status
    }

    pub fn status(&self) -> Value {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).status.clone()
    }

    pub fn channel(&self) -> String {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .status["channel"]
            .as_str()
            .unwrap_or("stable")
            .to_string()
    }

    /// Switch update channel between `"stable"` (default) and `"nightly"` (Labs opt-in).
    /// Switching back to `"stable"` clears any pending or staged nightly release.
    pub fn set_channel(&self, channel: &str) -> Result<Value, String> {
        if !matches!(channel, "stable" | "nightly") {
            return Err("Invalid update channel".into());
        }
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.status["channel"] == channel {
            return Ok(s.status.clone());
        }
        s.generation += 1;
        s.status["channel"] = json!(channel);
        s.pending = None;
        let drop_staged = channel == "stable"
            && s.staged
                .as_ref()
                .is_some_and(|st| is_nightly_version(&st.version));
        if drop_staged {
            s.staged = None;
            let _ = std::fs::remove_dir_all(&self.staging_dir);
        }
        if s.staged.is_none() {
            s.status["phase"] = json!("idle");
            s.status["availableVersion"] = Value::Null;
            s.status["percent"] = Value::Null;
            s.status["canInstall"] = json!(false);
            s.status["verifiedSha256"] = Value::Null;
            s.status["sideloadManual"] = json!(false);
            s.status["error"] = Value::Null;
        }
        let status = s.status.clone();
        drop(s);
        Ok(self.publish(status))
    }

    pub fn mode(&self, mode: &str) -> Result<Value, String> {
        if !["default", "manual", "none"].contains(&mode) {
            return Err("Invalid update mode".into());
        }
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !self.store.set(KEY, mode, false) {
            return Err("Update mode could not be saved".into());
        }
        s.generation += 1;
        s.status["mode"] = json!(mode);
        s.pending = None;
        s.staged = None;
        s.status["phase"] = json!("idle");
        s.status["availableVersion"] = Value::Null;
        s.status["percent"] = Value::Null;
        s.status["canInstall"] = json!(false);
        s.status["verifiedSha256"] = Value::Null;
        s.status["sideloadManual"] = json!(false);
        s.status["error"] = Value::Null;
        let status = s.status.clone();
        drop(s);
        Ok(self.publish(status))
    }

    pub fn check(&self, auto: bool) -> Value {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.checking || s.downloading || s.installing || (auto && s.status["mode"] != "default") {
            return s.status.clone();
        }
        if s.status["mode"] == "none" {
            s.status["phase"] = json!("error");
            s.status["error"] = json!("Updates are off.");
            let status = s.status.clone();
            drop(s);
            return self.publish(status);
        }
        s.checking = true;
        s.pending = None;
        s.status["phase"] = json!("checking");
        s.status["error"] = Value::Null;
        s.status["canInstall"] = json!(false);
        s.status["availableVersion"] = Value::Null;
        s.status["verifiedSha256"] = Value::Null;
        let current_version = s.status["currentVersion"].as_str().unwrap_or("").to_string();
        let include_nightly = s.status["channel"] == "nightly";
        let generation = s.generation;
        let status = s.status.clone();
        drop(s);
        self.publish(status);

        // No wallet/storage lock, or updater mutex, is held during HTTP or signature verification.
        let verify_key = *self.signing_public_key.lock().unwrap_or_else(|e| e.into_inner());
        let verified: Result<Option<PendingRelease>, String> = (self.fetch)().and_then(|releases| {
            let Some(cand) = select_candidate(
                &releases,
                &current_version,
                &self.os,
                &self.arch,
                include_nightly,
            ) else {
                return Ok(None);
            };
            let manifest_bytes = (self.fetch_bytes)(&cand.manifest_url, MAX_MANIFEST_BYTES)?;
            let sig_bytes = (self.fetch_bytes)(&cand.sig_url, MAX_SIG_BYTES)?;
            let expected_sha256 = verify_signed_manifest(
                &manifest_bytes,
                &sig_bytes,
                &verify_key,
                &cand.tag,
                &cand.version,
                &cand.asset_name,
            )?;
            Ok(Some(PendingRelease {
                version: cand.version,
                tag: cand.tag,
                asset_name: cand.asset_name,
                url: cand.asset_url,
                expected_sha256,
            }))
        });

        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.checking = false;
        if generation != s.generation {
            return s.status.clone();
        }
        match verified {
            Ok(Some(pending)) => {
                s.status["phase"] = json!("available");
                s.status["canInstall"] = json!(true);
                s.status["availableVersion"] = json!(pending.version);
                s.status["verifiedSha256"] = json!(pending.expected_sha256);
                s.pending = Some(pending);
            }
            Ok(None) => {
                s.status["phase"] = json!("not-available");
                s.status["canInstall"] = json!(false);
                s.status["availableVersion"] = Value::Null;
                s.status["verifiedSha256"] = Value::Null;
                s.pending = None;
            }
            Err(error) => {
                s.status["phase"] = json!(if auto { "idle" } else { "error" });
                s.status["canInstall"] = json!(false);
                s.status["availableVersion"] = Value::Null;
                s.status["verifiedSha256"] = Value::Null;
                s.pending = None;
                s.status["error"] = if auto { Value::Null } else { json!(error) };
            }
        }
        let status = s.status.clone();
        drop(s);
        self.publish(status)
    }

    /// Download the verified release artifact, verify its SHA-256 against the signed manifest
    /// before staging or revealing it, and fail closed on any mismatch.
    ///
    /// When the verified archive contains a desktop binary (`handcash-aeon` / `handcash-aeon.exe`),
    /// it is atomically staged into `<store_dir>/update-ready/` and phase transitions to `ready`
    /// for in-place replacement via [`Self::install`]. Otherwise (e.g. macOS `.app` archives),
    /// the verified archive is saved and revealed via `open_artifact`.
    pub fn download(&self) -> Value {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.downloading || s.installing {
            return s.status.clone();
        }
        let generation = s.generation;
        let pending = if s.status["mode"] == "none" {
            None
        } else {
            s.pending.clone()
        };
        let Some(pending) = pending else {
            s.status["error"] = json!("Check for updates first.");
            let status = s.status.clone();
            drop(s);
            return self.publish(status);
        };
        s.downloading = true;
        s.status["phase"] = json!("downloading");
        s.status["percent"] = json!(0);
        s.status["error"] = Value::Null;
        let status = s.status.clone();
        drop(s);
        self.publish(status);

        enum DownloadOutcome {
            Staged(StagedRelease),
            ManualFallback(String),
        }

        let result: Result<DownloadOutcome, String> = if !pending.url.starts_with(PREFIX) {
            Err("Release URL is outside the pinned repository prefix.".into())
        } else {
            (self.fetch_bytes)(&pending.url, MAX_ARTIFACT_BYTES)
                .and_then(|raw| {
                    verify_artifact_sha256(
                        raw.as_slice(),
                        &pending.expected_sha256,
                        MAX_ARTIFACT_BYTES,
                    )
                })
                .and_then(|verified_bytes| {
                    let saved_path = write_verified_artifact(
                        &self.download_dir,
                        &pending.asset_name,
                        &verified_bytes,
                    )?;
                    match extract_verified_release_binaries(&verified_bytes, &self.os)? {
                        Some(bins) => {
                            let staged = stage_verified_binaries(
                                &self.staging_dir,
                                &pending.version,
                                &pending.expected_sha256,
                                &bins,
                            )?;
                            Ok(DownloadOutcome::Staged(staged))
                        }
                        None => {
                            (self.open_artifact)(&saved_path)?;
                            Ok(DownloadOutcome::ManualFallback(format!(
                                "Verified download saved to {} (SHA-256 verified) — unzip it over this install, then reopen HandCash.",
                                saved_path.display()
                            )))
                        }
                    }
                })
        };

        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.downloading = false;
        if generation != s.generation {
            return s.status.clone();
        }
        match result {
            Ok(DownloadOutcome::Staged(staged)) => {
                s.status["phase"] = json!("ready");
                s.status["percent"] = json!(100);
                s.status["canInstall"] = json!(true);
                s.status["sideloadManual"] = json!(false);
                s.status["error"] = Value::Null;
                s.staged = Some(staged);
            }
            Ok(DownloadOutcome::ManualFallback(msg)) => {
                s.status["phase"] = json!("available");
                s.status["percent"] = Value::Null;
                s.status["sideloadManual"] = json!(true);
                s.status["error"] = json!(msg);
            }
            Err(err) => {
                s.status["phase"] = json!("error");
                s.status["percent"] = Value::Null;
                s.status["canInstall"] = json!(false);
                s.status["error"] = json!(err);
            }
        }
        let status = s.status.clone();
        drop(s);
        self.publish(status)
    }

    /// Atomically replace the running HandCash Desktop binary with the staged verified
    /// release (preserving `<bin>.previous` for rollback) and relaunch the new build.
    /// Never touches wallet data directories or files.
    pub fn install(&self) -> Result<Value, String> {
        let target_bin = std::env::var_os("HANDCASH_INSTALL_BIN")
            .map(PathBuf::from)
            .or_else(|| std::env::current_exe().ok())
            .ok_or_else(|| "Could not determine installed binary path".to_string())?;
        self.install_to(&target_bin)
    }

    /// Atomically replace `target_bin` (and optional companion `handcash-webview`) with the
    /// staged verified release and invoke the relaunch hook. Preserves `.previous` backups
    /// and refuses any path inside wallet data.
    pub fn install_to(&self, target_bin: &Path) -> Result<Value, String> {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.installing {
            return Ok(s.status.clone());
        }
        if s.status["mode"] == "none" {
            let err = "Updates are off.".to_string();
            s.status["phase"] = json!("error");
            s.status["error"] = json!(err);
            let status = s.status.clone();
            drop(s);
            self.publish(status);
            return Err(err);
        }
        let current_ver = s.status["currentVersion"]
            .as_str()
            .unwrap_or("0.0.0")
            .to_string();
        let staged = s.staged.clone().or_else(|| {
            load_or_clean_staged_release(&self.staging_dir, &current_ver, &self.os)
        });
        let Some(staged) = staged else {
            let err = "No verified update is staged to install.".to_string();
            s.status["phase"] = json!("error");
            s.status["canInstall"] = json!(false);
            s.status["error"] = json!(err);
            let status = s.status.clone();
            drop(s);
            self.publish(status);
            return Err(err);
        };
        let generation = s.generation;
        s.installing = true;
        s.status["phase"] = json!("installing");
        s.status["canInstall"] = json!(false);
        s.status["error"] = Value::Null;
        let status = s.status.clone();
        drop(s);
        self.publish(status);

        let apply_res: Result<(), String> = (|| {
            ensure_isolated_target_bin(target_bin, self.store.dir())?;
            let staged_primary = self.staging_dir.join(&staged.primary_bin_name);
            reject_symlink(&staged_primary, "staged primary binary")?;
            let primary_bytes = std::fs::read(&staged_primary)
                .map_err(|_| "Staged update binary is missing.".to_string())?;
            verify_artifact_sha256(
                primary_bytes.as_slice(),
                &staged.primary_sha256,
                MAX_ARTIFACT_BYTES,
            )
            .map_err(|_| "Staged update binary integrity check failed.".to_string())?;

            let target_parent = target_bin
                .parent()
                .ok_or_else(|| "Target binary has no parent directory".to_string())?;
            std::fs::create_dir_all(target_parent)
                .map_err(|e| format!("Failed to create target dir: {e}"))?;

            swap_one_binary(&staged_primary, target_bin)?;

            if let Some(ref wv_name) = staged.webview_bin_name {
                let staged_wv = self.staging_dir.join(wv_name);
                if staged_wv.is_file() {
                    let target_wv = target_parent.join(wv_name);
                    if let Err(err) = swap_one_binary(&staged_wv, &target_wv) {
                        // Roll back primary binary if companion swap fails.
                        if let Some(primary_name) = target_bin.file_name().and_then(|n| n.to_str()) {
                            let prev = target_parent.join(format!("{primary_name}.previous"));
                            if prev.exists() {
                                let _ = std::fs::rename(&prev, target_bin);
                            }
                        }
                        return Err(err);
                    }
                }
            }

            let _ = std::fs::remove_dir_all(&self.staging_dir);
            (self.relaunch_fn)(target_bin).map_err(|e| {
                format!(
                    "Update installed, but HandCash could not restart itself ({e}). Open HandCash again to finish."
                )
            })?;
            Ok(())
        })();

        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.installing = false;
        if generation != s.generation {
            return Ok(s.status.clone());
        }
        match apply_res {
            Ok(()) => {
                s.pending = None;
                s.staged = None;
                s.status["phase"] = json!("installing");
                s.status["percent"] = json!(100);
                s.status["canInstall"] = json!(false);
                s.status["error"] = Value::Null;
                let status = s.status.clone();
                drop(s);
                Ok(self.publish(status))
            }
            Err(err) => {
                s.status["phase"] = json!("error");
                s.status["canInstall"] = json!(false);
                s.status["error"] = json!(err);
                let status = s.status.clone();
                drop(s);
                self.publish(status);
                Err(err)
            }
        }
    }

    pub fn start(self: &Arc<Self>) {
        if self.started.swap(true, std::sync::atomic::Ordering::AcqRel) {
            return;
        }
        let weak = Arc::downgrade(self);
        thread::spawn(move || {
            thread::sleep(Duration::from_secs(4));
            loop {
                let Some(updater) = weak.upgrade() else {
                    break;
                };
                updater.check(true);
                drop(updater);
                thread::sleep(Duration::from_secs(4 * 60 * 60));
            }
        });
    }
}

// ---------------------------------------------------------------------------
// Self-updater (ported from Alignity's `updater_host.rs`)
// ---------------------------------------------------------------------------

const GIT_NET_TIMEOUT: Duration = Duration::from_secs(20);
const BUILD_STEP_TIMEOUT: Duration = Duration::from_secs(600);
const STAGED_BIN_NAME: &str = "handcash-aeon";

fn write_atomic(path: &Path, content: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp-write");
    std::fs::write(&tmp, content)?;
    std::fs::rename(&tmp, path)
}

/// Builds an augmented PATH that includes common user toolchain directories
/// (`~/.cargo/bin`, `~/.local/share/mise/shims`, `~/.local/bin`) so desktop
/// launches without a login shell still find `cargo` and `rustc`.
fn augmented_path() -> std::ffi::OsString {
    let current = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs: Vec<PathBuf> = std::env::split_paths(&current).collect();
    let mut extras = Vec::new();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        extras.push(home.join(".cargo/bin"));
        extras.push(home.join(".local/share/mise/shims"));
        extras.push(home.join(".local/bin"));
    }
    extras.push(PathBuf::from("/usr/local/bin"));
    extras.push(PathBuf::from("/usr/bin"));
    for extra in extras {
        if extra.is_dir() && !dirs.iter().any(|d| d == &extra) {
            dirs.push(extra);
        }
    }
    std::env::join_paths(dirs).unwrap_or(current)
}

struct CommandOutput {
    success: bool,
    stdout: String,
    stderr: String,
    timed_out: bool,
}

/// Runs a subprocess with `Stdio::null()` stdin, drained stdout/stderr pipes,
/// and a hard wall-clock timeout so a wedged tool or network call cannot hang
/// the updater indefinitely.
fn run_command_with_timeout(
    cmd: &mut std::process::Command,
    timeout: Duration,
    label: &str,
) -> Result<CommandOutput, String> {
    use std::process::Stdio;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Could not start {label}: {e}"))?;
    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let out_reader = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut p) = out_pipe {
            let _ = p.read_to_end(&mut buf);
        }
        String::from_utf8_lossy(&buf).into_owned()
    });
    let err_reader = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut p) = err_pipe {
            let _ = p.read_to_end(&mut buf);
        }
        String::from_utf8_lossy(&buf).into_owned()
    });

    let deadline = std::time::Instant::now() + timeout;
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    timed_out = true;
                    kill_process_tree(&mut child);
                    break None;
                }
                thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("Failed waiting for {label}: {e}"));
            }
        }
    };

    let stdout = out_reader.join().unwrap_or_default();
    let stderr = err_reader.join().unwrap_or_default();
    Ok(CommandOutput {
        success: status.is_some_and(|s| s.success()),
        stdout,
        stderr,
        timed_out,
    })
}

fn kill_process_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        let pid = child.id();
        let _ = std::process::Command::new("kill")
            .args(["-KILL", &format!("-{pid}")])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStatus {
    pub state: String,
    pub version: Option<String>,
    pub detail: Option<String>,
    pub checked_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledBuild {
    pub version: String,
    pub commit: Option<String>,
    pub source: Option<String>,
    pub packaged: bool,
    pub host: String,
}

#[derive(Debug, Clone)]
pub struct UpdaterHost {
    user_data: PathBuf,
    status: UpdateStatus,
    source_override: Option<PathBuf>,
    installed_commit_override: Option<String>,
}

impl UpdaterHost {
    pub fn new(user_data: PathBuf) -> Self {
        Self {
            user_data,
            status: UpdateStatus {
                state: "idle".into(),
                version: Some(env!("CARGO_PKG_VERSION").into()),
                detail: None,
                checked_at: None,
                notes: Vec::new(),
                commit: None,
            },
            source_override: None,
            installed_commit_override: None,
        }
    }

    pub fn with_source(mut self, source: PathBuf, installed_commit: Option<String>) -> Self {
        self.source_override = Some(source);
        self.installed_commit_override = installed_commit;
        self
    }

    pub fn status(&self) -> UpdateStatus {
        self.status.clone()
    }

    /// Resolves the HandCash Desktop source checkout in priority order:
    /// 1. Explicit override / test fixture
    /// 2. `HANDCASH_SOURCE` env var
    /// 3. `<user_data>/update-source.txt` (recorded by the installer)
    /// 4. `<exe_dir>/update-source.txt`
    /// 5. Ancestor directory of current executable that contains `native-desktop/Cargo.toml`
    pub fn resolve_source(&self, explicit: Option<&str>) -> Option<PathBuf> {
        if let Some(dir) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
            let p = PathBuf::from(dir);
            if is_handcash_rust_source(&p) {
                return Some(p);
            }
        }
        if let Some(ref p) = self.source_override {
            if is_handcash_rust_source(p) {
                return Some(p.clone());
            }
        }
        if let Ok(env_src) = std::env::var("HANDCASH_SOURCE") {
            let p = PathBuf::from(env_src.trim());
            if is_handcash_rust_source(&p) {
                return Some(p);
            }
        }
        for marker in [
            Some(self.user_data.join("update-source.txt")),
            std::env::current_exe()
                .ok()
                .and_then(|e| e.parent().map(|d| d.join("update-source.txt"))),
        ]
        .into_iter()
        .flatten()
        {
            if let Ok(text) = std::fs::read_to_string(&marker) {
                let p = PathBuf::from(text.trim());
                if is_handcash_rust_source(&p) {
                    return Some(p);
                }
            }
        }
        if let Ok(exe) = std::env::current_exe() {
            for ancestor in exe.ancestors().skip(1) {
                if is_handcash_rust_source(ancestor) {
                    return Some(ancestor.to_path_buf());
                }
            }
        }
        None
    }

    fn installed_commit(&self, source: Option<&Path>) -> Option<String> {
        if let Some(ref c) = self.installed_commit_override {
            return Some(c.clone());
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                if let Ok(text) = std::fs::read_to_string(dir.join("build-commit.txt")) {
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        return Some(trimmed.to_string());
                    }
                }
            }
        }
        if let Ok(text) = std::fs::read_to_string(self.user_data.join("build-commit.txt")) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        source.and_then(git_head_short)
    }

    pub fn installed_build(&self) -> InstalledBuild {
        let packaged = std::env::var("HANDCASH_PACKAGED").ok().as_deref() == Some("1");
        let source_path = self.resolve_source(None);
        let commit = self.installed_commit(source_path.as_deref());
        InstalledBuild {
            version: env!("CARGO_PKG_VERSION").into(),
            commit,
            source: source_path.map(|p| p.to_string_lossy().into_owned()),
            packaged,
            host: "handcash-host-rust".into(),
        }
    }

    pub fn check(&mut self) -> UpdateStatus {
        let now = now_ms();
        let ready_dir = self.user_data.join("update-ready");
        let source_opt = self.resolve_source(None);
        if ready_dir.join(STAGED_BIN_NAME).is_file() {
            let staged_commit = std::fs::read_to_string(ready_dir.join("build-commit.txt"))
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let installed = self.installed_commit(source_opt.as_deref());
            if staged_commit.is_some() && staged_commit == installed {
                let _ = std::fs::remove_dir_all(&ready_dir);
            } else {
                let detail = match &staged_commit {
                    Some(c) => format!("Staged update ({c}) is ready to apply on restart."),
                    None => "A staged update bundle is ready to apply.".into(),
                };
                self.status = UpdateStatus {
                    state: "ready".into(),
                    version: Some(env!("CARGO_PKG_VERSION").into()),
                    detail: Some(detail),
                    checked_at: Some(now),
                    notes: Vec::new(),
                    commit: staged_commit,
                };
                return self.status.clone();
            }
        }

        let Some(source) = source_opt else {
            self.status = UpdateStatus {
                state: "up-to-date".into(),
                version: Some(env!("CARGO_PKG_VERSION").into()),
                detail: Some(
                    "Up to date. Set HANDCASH_SOURCE to your HandCash Desktop checkout to enable source updates."
                        .into(),
                ),
                checked_at: Some(now),
                notes: Vec::new(),
                commit: self.installed_commit(None),
            };
            return self.status.clone();
        };

        let _ = git_cmd(&source, &["fetch", "--quiet", "origin"]);

        let installed = self.installed_commit(Some(&source));
        let head = git_head_short(&source);

        if let (Some(inst), Some(hd)) = (&installed, &head) {
            if inst != hd {
                let (notes, detail) = if git_is_ancestor(&source, inst, hd) {
                    let notes = git_log_subjects(&source, &format!("{inst}..{hd}"), 8);
                    let count = notes.len();
                    let detail = format!(
                        "{count} new commit{} ready to build ({inst} → {hd}).",
                        if count == 1 { "" } else { "s" }
                    );
                    (notes, detail)
                } else {
                    let notes = git_log_subjects(&source, "HEAD", 5);
                    let detail = format!("Source checkout differs from installed build ({inst} → {hd}).");
                    (notes, detail)
                };
                self.status = UpdateStatus {
                    state: "available".into(),
                    version: Some(env!("CARGO_PKG_VERSION").into()),
                    detail: Some(detail),
                    checked_at: Some(now),
                    notes,
                    commit: Some(hd.clone()),
                };
                return self.status.clone();
            }
        }

        if let Some(upstream) = git_upstream_short(&source) {
            if head.as_deref() != Some(upstream.as_str()) {
                let notes = git_log_subjects(&source, "HEAD..@{u}", 8);
                if !notes.is_empty() {
                    let count = notes.len();
                    self.status = UpdateStatus {
                        state: "available".into(),
                        version: Some(env!("CARGO_PKG_VERSION").into()),
                        detail: Some(format!(
                            "{count} upstream commit{} available ({upstream}).",
                            if count == 1 { "" } else { "s" }
                        )),
                        checked_at: Some(now),
                        notes,
                        commit: Some(upstream),
                    };
                    return self.status.clone();
                }
            }
        }

        self.status = UpdateStatus {
            state: "up-to-date".into(),
            version: Some(env!("CARGO_PKG_VERSION").into()),
            detail: Some(match &head {
                Some(h) => format!("Up to date ({h})."),
                None => "Up to date.".into(),
            }),
            checked_at: Some(now),
            notes: Vec::new(),
            commit: head,
        };
        self.status.clone()
    }

    fn fail_update(
        &mut self,
        now: u64,
        commit: Option<String>,
        detail: String,
        log: &str,
    ) -> Result<UpdateStatus, String> {
        let log_dir = self.user_data.join("logs");
        let _ = std::fs::create_dir_all(&log_dir);
        let _ = std::fs::write(log_dir.join("update.log"), log);
        self.status = UpdateStatus {
            state: "failed".into(),
            version: Some(env!("CARGO_PKG_VERSION").into()),
            detail: Some(detail.clone()),
            checked_at: Some(now),
            notes: Vec::new(),
            commit,
        };
        Err(detail)
    }

    /// Builds the native Rust desktop binary (`handcash-aeon`) from the source
    /// checkout and atomically stages it into `<user_data>/update-ready/`.
    pub fn self_update(&mut self, root: Option<&str>) -> Result<UpdateStatus, String> {
        let now = now_ms();
        let Some(source) = self.resolve_source(root) else {
            let msg = match root.filter(|s| !s.trim().is_empty()) {
                Some(dir) => format!("Not a HandCash Desktop Rust source checkout: {dir}"),
                None => "Source folder is required for self-update".into(),
            };
            return self.fail_update(now, None, msg.clone(), &format!("{msg}\n"));
        };

        let _ = std::fs::create_dir_all(&self.user_data);
        let _ = write_atomic(
            &self.user_data.join("update-source.txt"),
            &format!("{}\n", source.display()),
        );

        if git_is_clean(&source) {
            let _ = git_cmd(&source, &["pull", "--ff-only", "--quiet"]);
        }

        let path_env = augmented_path();
        let workspace_dir = if source.join("native-desktop/Cargo.toml").is_file() {
            source.join("native-desktop")
        } else {
            source.clone()
        };
        let target_dir = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| workspace_dir.join("target"));
        let mut combined_log = String::new();

        let mut cargo_cmd = std::process::Command::new("cargo");
        cargo_cmd
            .current_dir(&workspace_dir)
            .env("PATH", &path_env)
            .env("CARGO_TARGET_DIR", &target_dir)
            .args(["build", "--release", "-p", "handcash-app", "--bin", STAGED_BIN_NAME]);
        let out = match run_command_with_timeout(
            &mut cargo_cmd,
            BUILD_STEP_TIMEOUT,
            "cargo build --release",
        ) {
            Ok(out) => out,
            Err(err) => {
                combined_log.push_str(&format!("[cargo-build] {err}\n"));
                return self.fail_update(now, git_head_short(&source), err, &combined_log);
            }
        };

        combined_log.push_str(&out.stdout);
        combined_log.push_str(&out.stderr);
        let log_dir = self.user_data.join("logs");
        let _ = std::fs::create_dir_all(&log_dir);
        let _ = std::fs::write(log_dir.join("update.log"), &combined_log);

        if out.timed_out {
            let msg = format!(
                "cargo build timed out after {}s (see update.log)",
                BUILD_STEP_TIMEOUT.as_secs()
            );
            return self.fail_update(now, git_head_short(&source), msg, &combined_log);
        }

        if !out.success {
            let tail = tail_lines(&combined_log, 8);
            let msg = format!("cargo build failed (see update.log): {tail}");
            return self.fail_update(now, git_head_short(&source), msg, &combined_log);
        }

        let built_bin = target_dir.join("release").join(STAGED_BIN_NAME);
        if !built_bin.is_file() {
            let msg = format!(
                "Build succeeded but binary not found at {}",
                built_bin.display()
            );
            return self.fail_update(now, git_head_short(&source), msg, &combined_log);
        }

        let commit = git_head_short(&source);
        if let Err(err) = self.stage_binary(&built_bin, commit.as_deref()) {
            return self.fail_update(now, commit, err, &combined_log);
        }

        self.status = UpdateStatus {
            state: "ready".into(),
            version: Some(env!("CARGO_PKG_VERSION").into()),
            detail: Some(match &commit {
                Some(c) => format!("Built and staged update ({c}). Restart to apply."),
                None => "Built and staged update. Restart to apply.".into(),
            }),
            checked_at: Some(now),
            notes: Vec::new(),
            commit,
        };
        Ok(self.status.clone())
    }

    /// Atomically stages a built binary into `<user_data>/update-ready/`.
    pub fn stage_binary(&self, built_bin: &Path, commit: Option<&str>) -> Result<PathBuf, String> {
        let ready = self.user_data.join("update-ready");
        let next = self.user_data.join("update-ready.next");
        let _ = std::fs::remove_dir_all(&next);
        std::fs::create_dir_all(&next).map_err(|e| format!("Failed to create staging dir: {e}"))?;
        let dest_bin = next.join(STAGED_BIN_NAME);
        std::fs::copy(built_bin, &dest_bin)
            .map_err(|e| format!("Failed to copy built binary: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dest_bin, std::fs::Permissions::from_mode(0o755));
        }
        if let Some(c) = commit {
            write_atomic(&next.join("build-commit.txt"), &format!("{c}\n"))
                .map_err(|e| format!("Failed to write staged commit: {e}"))?;
        }
        if ready.exists() {
            let stale = self.user_data.join(format!("update-ready.stale-{}", now_ms()));
            std::fs::rename(&ready, &stale)
                .map_err(|e| format!("Failed to rotate old staged update: {e}"))?;
            let _ = std::fs::remove_dir_all(&stale);
        }
        std::fs::rename(&next, &ready)
            .map_err(|e| format!("Failed to finalize staged update: {e}"))?;
        Ok(ready)
    }

    /// Atomically swaps `<user_data>/update-ready/handcash-aeon` onto `target_bin`,
    /// preserving `<target_bin>.previous` for rollback.
    pub fn swap_staged_binary(&self, target_bin: &Path) -> Result<Option<String>, String> {
        let ready = self.user_data.join("update-ready");
        let staged_bin = ready.join(STAGED_BIN_NAME);
        if !staged_bin.is_file() {
            return Err("No staged binary found in update-ready".into());
        }
        let parent = target_bin
            .parent()
            .ok_or_else(|| "Target binary has no parent directory".to_string())?;
        std::fs::create_dir_all(parent).map_err(|e| format!("Failed to create target dir: {e}"))?;

        let new_tmp = parent.join(format!("{STAGED_BIN_NAME}.new"));
        let prev = parent.join(format!("{STAGED_BIN_NAME}.previous"));
        std::fs::copy(&staged_bin, &new_tmp)
            .map_err(|e| format!("Failed to copy staged binary into install dir: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&new_tmp, std::fs::Permissions::from_mode(0o755));
        }
        if target_bin.exists() {
            let _ = std::fs::remove_file(&prev);
            std::fs::rename(target_bin, &prev)
                .map_err(|e| format!("Failed to back up current binary: {e}"))?;
        }
        if let Err(err) = std::fs::rename(&new_tmp, target_bin) {
            if prev.exists() {
                let _ = std::fs::rename(&prev, target_bin);
            }
            return Err(format!("Failed to move new binary into place: {err}"));
        }
        let commit = std::fs::read_to_string(ready.join("build-commit.txt"))
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if let Some(ref c) = commit {
            let _ = write_atomic(&parent.join("build-commit.txt"), &format!("{c}\n"));
            let _ = write_atomic(&self.user_data.join("build-commit.txt"), &format!("{c}\n"));
        }
        let _ = std::fs::remove_dir_all(&ready);
        Ok(commit)
    }

    pub fn apply(&mut self) -> Result<UpdateStatus, String> {
        let ready = self.user_data.join("update-ready");
        if !ready.exists() {
            return Err("No staged update is ready to apply".into());
        }
        let staged_bin = ready.join(STAGED_BIN_NAME);
        if staged_bin.is_file() {
            let target_bin = std::env::var_os("HANDCASH_INSTALL_BIN")
                .map(PathBuf::from)
                .or_else(|| std::env::current_exe().ok())
                .ok_or_else(|| "Could not determine installed binary path".to_string())?;
            let commit = self.swap_staged_binary(&target_bin)?;
            relaunch(&target_bin).map_err(|e| {
                format!("Update installed, but HandCash could not restart itself ({e}). Open HandCash again to finish.")
            })?;
            self.status = UpdateStatus {
                state: "installing".into(),
                version: Some(env!("CARGO_PKG_VERSION").into()),
                detail: Some("Updated binary installed; restarting HandCash.".into()),
                checked_at: Some(now_ms()),
                notes: Vec::new(),
                commit,
            };
            return Ok(self.status.clone());
        }

        Err("The staged update has no HandCash binary. Use Update to build a fresh one.".into())
    }
}

/// Starts the freshly installed build in its own session so it outlives this process.
fn relaunch(target_bin: &Path) -> std::io::Result<()> {
    let wrapper_name = if cfg!(target_os = "windows") {
        "HandCash.cmd"
    } else {
        "HandCash"
    };
    let wrapper = target_bin.parent().map(|d| d.join(wrapper_name));
    let program = match wrapper {
        Some(w) if w.is_file() => w,
        _ => target_bin.to_path_buf(),
    };
    let mut cmd = std::process::Command::new(program);
    cmd.env_remove("HANDCASH_PID")
        .env("HANDCASH_RELAUNCH", "1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.spawn().map(|_| ())
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn is_handcash_rust_source(dir: &Path) -> bool {
    (dir.join("native-desktop/Cargo.toml").is_file()
        && dir.join("native-desktop/crates/handcash-app/Cargo.toml").is_file())
        || (dir.join("Cargo.toml").is_file()
            && dir.join("crates/handcash-app/Cargo.toml").is_file())
}

fn tail_lines(text: &str, count: usize) -> String {
    text.lines()
        .rev()
        .take(count)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join("\n")
}

fn git_cmd(dir: &Path, args: &[&str]) -> Option<String> {
    let mut cmd = std::process::Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .env("PATH", augmented_path())
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(args);
    if std::env::var_os("GIT_SSH_COMMAND").is_none() {
        cmd.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes -o ConnectTimeout=10");
    }
    let out = run_command_with_timeout(&mut cmd, GIT_NET_TIMEOUT, "git").ok()?;
    if out.timed_out || !out.success {
        return None;
    }
    Some(out.stdout.trim().to_string())
}

fn git_head_short(dir: &Path) -> Option<String> {
    git_cmd(dir, &["rev-parse", "--short", "HEAD"]).filter(|s| !s.is_empty())
}

fn git_upstream_short(dir: &Path) -> Option<String> {
    git_cmd(dir, &["rev-parse", "--short", "@{u}"]).filter(|s| !s.is_empty())
}

fn git_is_ancestor(dir: &Path, older: &str, newer: &str) -> bool {
    std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["merge-base", "--is-ancestor", older, newer])
        .status()
        .is_ok_and(|s| s.success())
}

fn git_is_clean(dir: &Path) -> bool {
    git_cmd(dir, &["status", "--porcelain"]).is_some_and(|s| s.is_empty())
}

fn git_log_subjects(dir: &Path, range: &str, max: usize) -> Vec<String> {
    let limit = format!("-n{max}");
    git_cmd(dir, &["log", "--pretty=format:%s", &limit, range])
        .map(|out| {
            out.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use k256::ecdsa::{signature::Signer, Signature, SigningKey};
    use std::collections::HashMap;

    fn test_keypair() -> (SigningKey, [u8; 33], String) {
        let kp = SigningKey::random(&mut rand::rngs::OsRng);
        let pub_encoded = kp.verifying_key().to_encoded_point(true);
        let pub_bytes: [u8; 33] = pub_encoded.as_bytes().try_into().unwrap();
        let pub_hex = hex::encode(pub_bytes);
        (kp, pub_bytes, pub_hex)
    }

    fn sign_manifest(kp: &SigningKey, manifest_bytes: &[u8]) -> Vec<u8> {
        let msg = manifest_signing_message(manifest_bytes);
        let sig: Signature = kp.sign(&msg);
        sig.to_bytes().to_vec()
    }

    fn signed_release_bundle(
        kp: &SigningKey,
        ver: &str,
        os: &str,
        arch: &str,
        artifact_bytes: &[u8],
    ) -> (Value, HashMap<String, Vec<u8>>, String) {
        let tag = format!("v{ver}");
        let asset_name = format!("HandCash-{ver}-{arch}-{os}.zip");
        let asset_url = format!("{PREFIX}{tag}/{asset_name}");
        let manifest_url = format!("{PREFIX}{tag}/{RELEASE_MANIFEST_ASSET}");
        let sig_url = format!("{PREFIX}{tag}/{RELEASE_MANIFEST_SIG_ASSET}");
        let sha = hex::encode(Sha256::digest(artifact_bytes));
        let manifest_bytes = serde_json::to_vec(&json!({
            "tag": tag,
            "version": ver,
            "artifacts": {
                asset_name.clone(): { "sha256": sha }
            }
        }))
        .unwrap();
        let sig_hex = hex::encode(sign_manifest(kp, &manifest_bytes)).into_bytes();
        let releases = json!([{
            "tag_name": tag,
            "assets": [
                {"name": asset_name, "browser_download_url": asset_url},
                {"name": RELEASE_MANIFEST_ASSET, "browser_download_url": manifest_url},
                {"name": RELEASE_MANIFEST_SIG_ASSET, "browser_download_url": sig_url},
            ]
        }]);
        let mut files = HashMap::new();
        files.insert(asset_url, artifact_bytes.to_vec());
        files.insert(manifest_url, manifest_bytes);
        files.insert(sig_url, sig_hex);
        (releases, files, sha)
    }

    #[test]
    fn versions_are_numeric_and_bounded() {
        assert!(version("1.10.0") > version("1.9.99"));
        for bad in ["1.2", "1.2.3/", "1.2.3-", "18446744073709551616.0.0"] {
            assert_eq!(version(bad), None);
        }
        assert_eq!(version("v1.2.3-beta.1"), Some([1, 2, 3]));
    }

    #[test]
    fn selects_only_repository_native_asset_with_manifest_and_sig() {
        let asset_url = format!("{PREFIX}v1.10.0/HandCash-1.10.0-arm64-linux.zip");
        let manifest_url = format!("{PREFIX}v1.10.0/{RELEASE_MANIFEST_ASSET}");
        let sig_url = format!("{PREFIX}v1.10.0/{RELEASE_MANIFEST_SIG_ASSET}");
        let releases = json!([{
            "tag_name": "v1.10.0",
            "assets": [
                {"name": "HandCash-1.10.0-arm64-linux.zip", "browser_download_url": asset_url},
                {"name": RELEASE_MANIFEST_ASSET, "browser_download_url": manifest_url},
                {"name": RELEASE_MANIFEST_SIG_ASSET, "browser_download_url": sig_url},
            ]
        }]);
        let cand = select_candidate(&releases, "1.9.0", "linux", "arm64", false).unwrap();
        assert_eq!(cand.version, "1.10.0");
        assert_eq!(cand.asset_url, asset_url);
        assert_eq!(select_candidate(&releases, "1.9.0", "linux", "x64", false), None);
        assert_eq!(select_candidate(&releases, "1.10.0", "linux", "arm64", false), None);

        // Missing signature asset fails closed.
        let unsigned = json!([{
            "tag_name": "v1.10.0",
            "assets": [
                {"name": "HandCash-1.10.0-arm64-linux.zip", "browser_download_url": asset_url},
                {"name": RELEASE_MANIFEST_ASSET, "browser_download_url": manifest_url},
            ]
        }]);
        assert_eq!(select_candidate(&unsigned, "1.9.0", "linux", "arm64", false), None);

        // Non-pinned download URL fails closed.
        let mut bad = releases;
        bad[0]["assets"][0]["browser_download_url"] = json!("https://evil.example/update.zip");
        assert_eq!(select_candidate(&bad, "1.9.0", "linux", "arm64", false), None);
    }

    fn fixture(label: &str, fetch: Fetch) -> (PathBuf, Arc<ReleaseUpdater>) {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("hc-updater-{label}-{stamp}"));
        let mut updater = ReleaseUpdater::new(DurableStore::open(path.clone()).unwrap(), "1.0.0", "linux");
        let u = Arc::get_mut(&mut updater).unwrap();
        u.fetch = fetch;
        u.download_dir = path.join("downloads");
        u.open_artifact = Arc::new(|_| Ok(()));
        (path, updater)
    }

    #[test]
    fn reports_failure_without_staying_checking() {
        let (path, updater) = fixture("failure", Arc::new(|| Err("Update check failed or timed out".into())));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&seen);
        updater.set_push(move |s| captured.lock().unwrap().push(s["phase"].clone()));
        assert_eq!(updater.check(false)["phase"], "error");
        assert_eq!(*seen.lock().unwrap(), vec![json!("checking"), json!("error")]);
        assert_eq!(updater.check(true)["phase"], "idle");
        assert_eq!(updater.status()["error"], Value::Null);
        drop(updater);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn mode_is_durable_and_invalid_mode_is_rejected() {
        let (path, updater) = fixture("mode", Arc::new(|| panic!("disabled updater must not fetch")));
        assert!(updater.mode("invalid").is_err());
        updater.mode("none").unwrap();
        assert_eq!(updater.check(false)["error"], "Updates are off.");
        assert_eq!(updater.check(true)["mode"], "none");
        let restored = ReleaseUpdater::new(DurableStore::open(path.clone()).unwrap(), "1.0.0", "linux");
        assert_eq!(restored.status()["mode"], "none");
        drop(restored);
        drop(updater);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn disabling_during_http_discards_late_result_and_deduplicates() {
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        let (path, updater) = fixture(
            "late",
            Arc::new(move || {
                entered_tx.send(()).unwrap();
                release_rx.lock().unwrap().recv_timeout(Duration::from_secs(5)).unwrap();
                Ok(json!([]))
            }),
        );
        let worker = Arc::clone(&updater);
        let handle = thread::spawn(move || worker.check(false));
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(updater.check(false)["phase"], "checking");
        updater.mode("none").unwrap();
        release_tx.send(()).unwrap();
        let result = handle.join().unwrap();
        assert_eq!(result["phase"], "idle");
        assert_eq!(result["mode"], "none");
        assert_eq!(result["canInstall"], false);
        drop(updater);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn signed_release_verifies_manifest_and_sha256_before_offering_and_downloading() {
        let (kp, _pub_bytes, pub_hex) = test_keypair();
        let zip_bytes = b"PK\x03\x04handcash-verified-release-payload".to_vec();
        let (releases, files, sha) = signed_release_bundle(&kp, "1.1.0", "linux", "arm64", &zip_bytes);
        let files = Arc::new(files);
        let files_for_fetch = Arc::clone(&files);
        let (path, mut updater) = fixture("signed-ok", Arc::new(move || Ok(releases.clone())));
        let opened = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
        let opened_capture = Arc::clone(&opened);
        {
            let u = Arc::get_mut(&mut updater).unwrap();
            u.arch = "arm64".into();
            u.fetch_bytes = Arc::new(move |url, _limit| {
                files_for_fetch
                    .get(url)
                    .cloned()
                    .ok_or_else(|| format!("missing fixture asset {url}"))
            });
            u.open_artifact = Arc::new(move |p| {
                opened_capture.lock().unwrap().push(p.to_path_buf());
                Ok(())
            });
        }
        updater.set_signing_public_key(&pub_hex).unwrap();

        let result = updater.check(false);
        assert_eq!(result["phase"], "available");
        assert_eq!(result["canInstall"], true);
        assert_eq!(result["availableVersion"], "1.1.0");
        assert_eq!(result["verifiedSha256"], sha);

        let dl = updater.download();
        assert!(dl["error"].as_str().unwrap().contains("SHA-256 verified"), "{dl}");
        let opened_paths = opened.lock().unwrap();
        assert_eq!(opened_paths.len(), 1);
        assert_eq!(std::fs::read(&opened_paths[0]).unwrap(), zip_bytes);

        updater.mode("none").unwrap();
        assert!(updater.state.lock().unwrap().pending.is_none());
        drop(updater);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn forged_or_missing_manifest_signature_is_rejected_fail_closed() {
        let (kp, _pub_bytes, pub_hex) = test_keypair();
        let (wrong_kp, _, _) = test_keypair();
        let zip_bytes = b"PK\x03\x04legit".to_vec();
        let (releases, mut files, _sha) = signed_release_bundle(&wrong_kp, "1.2.0", "linux", "arm64", &zip_bytes);
        let _ = &kp;
        let files_arc = Arc::new(files.clone());
        let (path, mut updater) = fixture("forged-sig", Arc::new(move || Ok(releases.clone())));
        {
            let u = Arc::get_mut(&mut updater).unwrap();
            u.arch = "arm64".into();
            u.fetch_bytes = Arc::new(move |url, _| {
                files_arc.get(url).cloned().ok_or_else(|| "not found".into())
            });
        }
        // Updater pins `kp`, but release was signed by `wrong_kp` -> must reject!
        updater.set_signing_public_key(&pub_hex).unwrap();
        let res = updater.check(false);
        assert_eq!(res["phase"], "error");
        assert_eq!(res["canInstall"], false);
        assert_eq!(res["availableVersion"], Value::Null);
        assert!(res["error"].as_str().unwrap().contains("signature verification failed"), "{res}");

        // Also verify empty/missing signature fails closed directly.
        let manifest_url = format!("{PREFIX}v1.2.0/{RELEASE_MANIFEST_ASSET}");
        let manifest_bytes = files.remove(&manifest_url).unwrap();
        assert!(verify_signed_manifest(&manifest_bytes, b"", &_pub_bytes, "v1.2.0", "1.2.0", "HandCash-1.2.0-arm64-linux.zip").is_err());
        assert!(verify_signed_manifest(&manifest_bytes, b"not-a-sig", &_pub_bytes, "v1.2.0", "1.2.0", "HandCash-1.2.0-arm64-linux.zip").is_err());

        // Tampered manifest with valid original signature fails closed.
        let (releases2, files2, _) = signed_release_bundle(&kp, "1.2.0", "linux", "arm64", &zip_bytes);
        let _ = releases2;
        let orig_sig = files2.get(&format!("{PREFIX}v1.2.0/{RELEASE_MANIFEST_SIG_ASSET}")).unwrap();
        let tampered_manifest = br#"{"tag":"v1.2.0","version":"1.2.0","artifacts":{"HandCash-1.2.0-arm64-linux.zip":{"sha256":"0000000000000000000000000000000000000000000000000000000000000000"}}}"#;
        assert!(verify_signed_manifest(tampered_manifest, orig_sig, &_pub_bytes, "v1.2.0", "1.2.0", "HandCash-1.2.0-arm64-linux.zip").is_err());

        drop(updater);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn sha256_mismatch_on_download_is_rejected_and_never_opened() {
        let (kp, _, pub_hex) = test_keypair();
        let legit_bytes = b"PK\x03\x04expected-release-archive".to_vec();
        let (releases, mut files, _) = signed_release_bundle(&kp, "1.3.0", "linux", "arm64", &legit_bytes);
        // Tamper with the served zip bytes after manifest was signed!
        let asset_url = format!("{PREFIX}v1.3.0/HandCash-1.3.0-arm64-linux.zip");
        files.insert(asset_url, b"PK\x03\x04MALICIOUS-PAYLOAD".to_vec());
        let files = Arc::new(files);
        let opened = Arc::new(Mutex::new(false));
        let opened_flag = Arc::clone(&opened);
        let (path, mut updater) = fixture("sha-mismatch", Arc::new(move || Ok(releases.clone())));
        {
            let u = Arc::get_mut(&mut updater).unwrap();
            u.arch = "arm64".into();
            u.fetch_bytes = Arc::new(move |url, _| {
                files.get(url).cloned().ok_or_else(|| "not found".into())
            });
            u.open_artifact = Arc::new(move |_| {
                *opened_flag.lock().unwrap() = true;
                Ok(())
            });
        }
        updater.set_signing_public_key(&pub_hex).unwrap();
        assert_eq!(updater.check(false)["phase"], "available");

        let dl = updater.download();
        assert!(dl["error"].as_str().unwrap().contains("checksum mismatch"), "{dl}");
        assert!(!*opened.lock().unwrap(), "tampered artifact must never be opened");
        assert!(!path.join("downloads").join("HandCash-1.3.0-arm64-linux.zip").exists());

        drop(updater);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn bounds_and_validates_response() {
        assert!(read_json(&b"[]"[..]).is_ok());
        assert!(read_json(&b"{}"[..]).is_err());
        assert!(read_json(&b"["[..]).is_err());
        assert!(read_json(std::io::repeat(b' ').take(LIMIT + 1)).is_err());
        assert!(fetch_pinned_bytes("https://evil.example/a.zip", 1024).is_err());
    }

    #[test]
    fn download_dir_is_store_scoped_and_rejects_symlinks() {
        assert!(is_placeholder_signing_key_hex(PLACEHOLDER_RELEASE_SIGNING_PUBLIC_KEY_HEX));
        let (path, updater) = fixture("private-dir", Arc::new(|| Ok(json!([]))));
        assert!(updater.download_dir.starts_with(&path));
        #[cfg(unix)]
        {
            let target = path.join("real-dir");
            std::fs::create_dir_all(&target).unwrap();
            let sym = path.join("sym-updates");
            std::os::unix::fs::symlink(&target, &sym).unwrap();
            assert!(write_verified_artifact(&sym, "HandCash-1.0.0-x64-linux.zip", b"zip").is_err());
        }
        drop(updater);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn updater_host_reports_build_and_checks_staged_ready_dir() {
        let dir = std::env::temp_dir().join(format!("hc-upd-host-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut host = UpdaterHost::new(dir.clone());
        assert_eq!(host.installed_build().host, "handcash-host-rust");
        let initial = host.check();
        assert!(
            matches!(initial.state.as_str(), "up-to-date" | "available"),
            "unexpected state: {}",
            initial.state
        );
        std::fs::create_dir_all(dir.join("update-ready/release")).unwrap();
        assert_ne!(host.check().state, "ready");
        assert!(host.apply().is_err());
        std::fs::write(dir.join("update-ready").join(STAGED_BIN_NAME), b"bin").unwrap();
        assert_eq!(host.check().state, "ready");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn updater_detects_new_git_commits_and_swaps_staged_binary_with_backup() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hc-upd-git-{}-{nanos}", std::process::id()));
        let repo = root.join("repo");
        let user_data = root.join("data");
        let install_dir = root.join("install");
        std::fs::create_dir_all(repo.join("native-desktop/crates/handcash-app")).unwrap();
        std::fs::create_dir_all(&user_data).unwrap();
        std::fs::create_dir_all(&install_dir).unwrap();
        std::fs::write(repo.join("native-desktop/Cargo.toml"), "[workspace]\n").unwrap();
        std::fs::write(
            repo.join("native-desktop/crates/handcash-app/Cargo.toml"),
            "[package]\nname=\"handcash-app\"\n",
        )
        .unwrap();

        let git = |args: &[&str]| {
            let st = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@handcash.io")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@handcash.io")
                .args(args)
                .status()
                .unwrap();
            assert!(st.success(), "git {args:?} failed");
        };
        git(&["init", "-q"]);
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "Initial build"]);
        let first_commit = git_head_short(&repo).unwrap();

        std::fs::write(repo.join("README.md"), "update\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "Port Alignity updater"]);
        let second_commit = git_head_short(&repo).unwrap();

        let mut host = UpdaterHost::new(user_data.clone())
            .with_source(repo.clone(), Some(first_commit));
        let checked = host.check();
        assert_eq!(checked.state, "available");
        assert_eq!(checked.commit.as_deref(), Some(second_commit.as_str()));
        assert_eq!(checked.notes, vec!["Port Alignity updater"]);

        let built = root.join("built-handcash-aeon");
        std::fs::write(&built, b"new-binary-bytes").unwrap();
        let target_bin = install_dir.join(STAGED_BIN_NAME);
        std::fs::write(&target_bin, b"old-binary-bytes").unwrap();

        host.stage_binary(&built, Some(&second_commit)).unwrap();
        assert_eq!(host.check().state, "ready");
        let applied_commit = host.swap_staged_binary(&target_bin).unwrap();
        assert_eq!(applied_commit.as_deref(), Some(second_commit.as_str()));
        assert_eq!(std::fs::read(&target_bin).unwrap(), b"new-binary-bytes");
        assert_eq!(
            std::fs::read(install_dir.join(format!("{STAGED_BIN_NAME}.previous"))).unwrap(),
            b"old-binary-bytes"
        );
        assert!(!user_data.join("update-ready").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn command_timeout_kills_stalled_process_and_surfaces_timeout() {
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "sleep 5"]);
        let start = std::time::Instant::now();
        let out = run_command_with_timeout(&mut cmd, Duration::from_millis(120), "sleep").unwrap();
        assert!(out.timed_out, "expected stalled command to time out");
        assert!(!out.success);
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn self_update_failure_records_failed_status_and_writes_update_log() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hc-upd-fail-{}-{nanos}", std::process::id()));
        let fake_src = root.join("src");
        let user_data = root.join("data");
        std::fs::create_dir_all(fake_src.join("native-desktop/crates/handcash-app")).unwrap();
        std::fs::write(fake_src.join("native-desktop/Cargo.toml"), "[workspace]\n").unwrap();
        std::fs::write(
            fake_src.join("native-desktop/crates/handcash-app/Cargo.toml"),
            "[package]\nname=\"handcash-app\"\n",
        )
        .unwrap();

        let mut host = UpdaterHost::new(user_data.clone()).with_source(fake_src.clone(), None);
        let err = host.self_update(Some(fake_src.to_str().unwrap())).unwrap_err();
        assert!(!err.is_empty());
        assert_eq!(host.status().state, "failed");
        assert!(user_data.join("logs/update.log").is_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn check_clears_stale_staged_update_matching_installed_commit_and_detects_diverged_head() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hc-upd-stale-{}-{nanos}", std::process::id()));
        let repo = root.join("repo");
        let user_data = root.join("data");
        std::fs::create_dir_all(repo.join("native-desktop/crates/handcash-app")).unwrap();
        std::fs::create_dir_all(&user_data).unwrap();
        std::fs::write(repo.join("native-desktop/Cargo.toml"), "[workspace]\n").unwrap();
        std::fs::write(
            repo.join("native-desktop/crates/handcash-app/Cargo.toml"),
            "[package]\nname=\"handcash-app\"\n",
        )
        .unwrap();

        let git = |args: &[&str]| {
            let st = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@handcash.io")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@handcash.io")
                .args(args)
                .status()
                .unwrap();
            assert!(st.success(), "git {args:?} failed");
        };
        git(&["init", "-q"]);
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "Base commit"]);
        let base = git_head_short(&repo).unwrap();

        let built = root.join("built-bin");
        std::fs::write(&built, b"bin").unwrap();
        let mut host = UpdaterHost::new(user_data.clone()).with_source(repo.clone(), Some(base.clone()));
        host.stage_binary(&built, Some(&base)).unwrap();
        assert!(user_data.join("update-ready").exists());
        let status = host.check();
        assert_eq!(status.state, "up-to-date");
        assert!(!user_data.join("update-ready").exists(), "stale update-ready should be removed");

        let mut diverged = UpdaterHost::new(user_data.clone())
            .with_source(repo.clone(), Some("deadbeef".into()));
        let div_status = diverged.check();
        assert_eq!(div_status.state, "available");
        assert_eq!(div_status.commit.as_deref(), Some(base.as_str()));
        assert!(div_status.detail.unwrap_or_default().contains("deadbeef"));

        let _ = std::fs::remove_dir_all(&root);
    }

    /// Builds a minimal valid ZIP archive (Stored or Deflate) for testing without external crates.
    fn make_test_zip(entries: &[(&str, &[u8], bool, u32)]) -> Vec<u8> {
        use flate2::write::DeflateEncoder;
        use flate2::Compression;
        use std::io::Write;

        let mut out = Vec::new();
        let mut central = Vec::new();
        for &(name, data, deflate, ext_attrs) in entries {
            let local_off = out.len() as u32;
            let (method, comp): (u16, Vec<u8>) = if deflate {
                let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
                enc.write_all(data).unwrap();
                (8, enc.finish().unwrap())
            } else {
                (0, data.to_vec())
            };
            let name_bytes = name.as_bytes();
            // Local file header
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&(comp.len() as u32).to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name_bytes);
            out.extend_from_slice(&comp);

            // Central directory header
            central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            central.extend_from_slice(&0x031eu16.to_le_bytes()); // Unix creator
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&method.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&(comp.len() as u32).to_le_bytes());
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&ext_attrs.to_le_bytes());
            central.extend_from_slice(&local_off.to_le_bytes());
            central.extend_from_slice(name_bytes);
        }
        let cd_off = out.len() as u32;
        let cd_size = central.len() as u32;
        out.extend_from_slice(&central);
        // EOCD
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_off.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn verified_zip_stages_replaces_in_place_with_backup_and_relaunches() {
        let (kp, _, pub_hex) = test_keypair();
        let new_aeon = b"ELF-new-handcash-aeon-v1.4.0";
        let new_webview = b"ELF-new-handcash-webview-v1.4.0";
        let zip_bytes = make_test_zip(&[
            ("HandCash/handcash-aeon", new_aeon, true, 0o100755 << 16),
            ("HandCash/handcash-webview", new_webview, false, 0o100755 << 16),
        ]);
        let (releases, files, _sha) = signed_release_bundle(&kp, "1.4.0", "linux", "arm64", &zip_bytes);
        let files = Arc::new(files);
        let relaunched = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
        let relaunched_cap = Arc::clone(&relaunched);

        let (path, mut updater) = fixture("inplace-ok", Arc::new(move || Ok(releases.clone())));
        let install_dir = path.parent().unwrap().join(format!("hc-install-{}", now_ms()));
        std::fs::create_dir_all(&install_dir).unwrap();
        let target_bin = install_dir.join("handcash-aeon");
        let target_wv = install_dir.join("handcash-webview");
        std::fs::write(&target_bin, b"OLD-aeon-v1.0.0").unwrap();
        std::fs::write(&target_wv, b"OLD-webview-v1.0.0").unwrap();

        {
            let u = Arc::get_mut(&mut updater).unwrap();
            u.arch = "arm64".into();
            u.fetch_bytes = Arc::new(move |url, _| {
                files.get(url).cloned().ok_or_else(|| "not found".into())
            });
            u.relaunch_fn = Arc::new(move |p| {
                relaunched_cap.lock().unwrap().push(p.to_path_buf());
                Ok(())
            });
        }
        updater.set_signing_public_key(&pub_hex).unwrap();

        assert_eq!(updater.check(false)["phase"], "available");
        let dl = updater.download();
        assert_eq!(dl["phase"], "ready", "{dl}");
        assert_eq!(dl["canInstall"], true);
        assert_eq!(dl["percent"], 100);
        assert_eq!(dl["error"], Value::Null);
        assert!(updater.staging_dir.join("handcash-aeon").is_file());

        let applied = updater.install_to(&target_bin).expect("in-place install should succeed");
        assert_eq!(applied["phase"], "installing");
        assert_eq!(applied["canInstall"], false);
        assert_eq!(std::fs::read(&target_bin).unwrap(), new_aeon);
        assert_eq!(std::fs::read(install_dir.join("handcash-aeon.previous")).unwrap(), b"OLD-aeon-v1.0.0");
        assert_eq!(std::fs::read(&target_wv).unwrap(), new_webview);
        assert_eq!(std::fs::read(install_dir.join("handcash-webview.previous")).unwrap(), b"OLD-webview-v1.0.0");
        assert!(!updater.staging_dir.exists(), "staging dir should be cleaned up after install");
        assert_eq!(*relaunched.lock().unwrap(), vec![target_bin.clone()]);

        drop(updater);
        let _ = std::fs::remove_dir_all(&path);
        let _ = std::fs::remove_dir_all(&install_dir);
    }

    #[test]
    fn tampered_staged_binary_and_wallet_data_target_are_rejected() {
        let (kp, _, pub_hex) = test_keypair();
        let zip_bytes = make_test_zip(&[
            ("HandCash/handcash-aeon", b"ELF-legit-v1.5.0", true, 0o100755 << 16),
        ]);
        let (releases, files, _) = signed_release_bundle(&kp, "1.5.0", "linux", "arm64", &zip_bytes);
        let files = Arc::new(files);
        let relaunched = Arc::new(Mutex::new(false));
        let relaunched_flag = Arc::clone(&relaunched);

        let (path, mut updater) = fixture("isolation", Arc::new(move || Ok(releases.clone())));
        {
            let u = Arc::get_mut(&mut updater).unwrap();
            u.arch = "arm64".into();
            u.fetch_bytes = Arc::new(move |url, _| {
                files.get(url).cloned().ok_or_else(|| "not found".into())
            });
            u.relaunch_fn = Arc::new(move |_| {
                *relaunched_flag.lock().unwrap() = true;
                Ok(())
            });
        }
        updater.set_signing_public_key(&pub_hex).unwrap();
        assert_eq!(updater.check(false)["phase"], "available");
        assert_eq!(updater.download()["phase"], "ready");

        // 1. Wallet-data isolation: refusing targets inside store dir or named vault.json.
        let wallet_target = path.join("handcash-aeon");
        std::fs::write(&wallet_target, b"wallet-sentinel").unwrap();
        let err = updater.install_to(&wallet_target).unwrap_err();
        assert!(err.contains("wallet data"), "{err}");
        assert_eq!(std::fs::read(&wallet_target).unwrap(), b"wallet-sentinel");
        assert!(!*relaunched.lock().unwrap());

        // 2. Tampering with the staged binary on disk fails closed before swap.
        let outside_dir = path.parent().unwrap().join(format!("hc-tamper-install-{}", now_ms()));
        std::fs::create_dir_all(&outside_dir).unwrap();
        let target_bin = outside_dir.join("handcash-aeon");
        std::fs::write(&target_bin, b"ORIGINAL-BIN").unwrap();
        std::fs::write(updater.staging_dir.join("handcash-aeon"), b"TAMPERED-BIN").unwrap();
        let err2 = updater.install_to(&target_bin).unwrap_err();
        assert!(err2.contains("integrity check failed"), "{err2}");
        assert_eq!(std::fs::read(&target_bin).unwrap(), b"ORIGINAL-BIN");
        assert!(!*relaunched.lock().unwrap());

        drop(updater);
        let _ = std::fs::remove_dir_all(&path);
        let _ = std::fs::remove_dir_all(&outside_dir);
    }

    #[test]
    fn zip_slip_and_symlink_entries_are_rejected() {
        let slip_zip = make_test_zip(&[
            ("../evil-bin", b"bad", false, 0o100755 << 16),
            ("HandCash/handcash-aeon", b"bin", false, 0o100755 << 16),
        ]);
        assert!(extract_verified_release_binaries(&slip_zip, "linux").is_err());

        let symlink_zip = make_test_zip(&[
            ("HandCash/handcash-aeon", b"/etc/passwd", false, 0o120777 << 16),
        ]);
        assert!(extract_verified_release_binaries(&symlink_zip, "linux").is_err());
    }

    #[test]
    fn zip_entry_name_normalizes_relative_backslashes_and_rejects_unsafe_paths() {
        assert_eq!(
            normalize_safe_zip_entry_name("HandCash/handcash-aeon.exe").as_deref(),
            Some("HandCash/handcash-aeon.exe")
        );
        assert_eq!(
            normalize_safe_zip_entry_name("HandCash\\handcash-aeon.exe").as_deref(),
            Some("HandCash/handcash-aeon.exe")
        );
        assert_eq!(
            normalize_safe_zip_entry_name("HandCash\\").as_deref(),
            Some("HandCash/")
        );
        assert_eq!(
            normalize_safe_zip_entry_name("HandCash\\LICENSES\\Apache-2.0.txt").as_deref(),
            Some("HandCash/LICENSES/Apache-2.0.txt")
        );
        assert_eq!(
            normalize_safe_zip_entry_name("HandCash/sub\\mixed.txt").as_deref(),
            Some("HandCash/sub/mixed.txt")
        );
        assert!(is_safe_zip_entry_name("HandCash\\handcash-aeon.exe"));
        assert!(is_safe_zip_entry_name("HandCash/handcash..aeon.exe"));

        for bad in [
            "",
            "/",
            "\\",
            "/HandCash/handcash-aeon.exe",
            "\\HandCash\\handcash-aeon.exe",
            "\\\\server\\share\\handcash-aeon.exe",
            "//server/share/handcash-aeon.exe",
            "C:",
            "C:\\HandCash\\handcash-aeon.exe",
            "C:/HandCash/handcash-aeon.exe",
            "c:handcash-aeon.exe",
            "./C:/evil.exe",
            "..",
            "../evil.exe",
            "..\\evil.exe",
            "HandCash/../evil.exe",
            "HandCash\\..\\evil.exe",
            "HandCash/..\\evil.exe",
            "HandCash\\..",
            "HandCash/handcash-aeon.exe\0",
            "HandCash\\handcash-aeon.exe\0",
        ] {
            assert!(!is_safe_zip_entry_name(bad), "expected unsafe zip path to be rejected: {bad:?}");
            assert!(normalize_safe_zip_entry_name(bad).is_none(), "expected None for {bad:?}");
        }
    }

    #[test]
    fn windows_release_zip_with_backslash_entries_extracts_and_rejects_unsafe_paths() {
        let aeon_bytes = b"MZ-handcash-aeon-win-v2.2.4";
        let webview_bytes = b"MZ-handcash-webview-win-v2.2.4";
        let win_zip = make_test_zip(&[
            ("HandCash\\", b"", false, 0x10),
            ("HandCash\\handcash-aeon.exe", aeon_bytes, true, 0x20),
            ("HandCash\\handcash-webview.exe", webview_bytes, false, 0x20),
            ("HandCash\\HandCash.cmd", b"@echo off\r\n", false, 0x20),
            ("HandCash\\LICENSES\\Apache-2.0.txt", b"Apache", true, 0x20),
        ]);
        let extracted = extract_verified_release_binaries(&win_zip, "win")
            .expect("safe relative backslash entries should extract")
            .expect("should locate Windows binaries");
        assert_eq!(extracted.primary_name, "handcash-aeon.exe");
        assert_eq!(extracted.primary_bytes, aeon_bytes);
        assert_eq!(
            extracted.webview,
            Some(("handcash-webview.exe".to_string(), webview_bytes.to_vec()))
        );

        for unsafe_entry in [
            "..\\evil.exe",
            "HandCash\\..\\evil.exe",
            "\\HandCash\\handcash-aeon.exe",
            "/HandCash/handcash-aeon.exe",
            "C:\\HandCash\\handcash-aeon.exe",
            "c:handcash-aeon.exe",
            "HandCash\\handcash-aeon.exe\0",
        ] {
            let bad_zip = make_test_zip(&[
                (unsafe_entry, b"bad", false, 0x20),
                ("HandCash\\handcash-aeon.exe", aeon_bytes, false, 0x20),
            ]);
            let err = extract_verified_release_binaries(&bad_zip, "win")
                .err()
                .expect("unsafe zip entry must fail");
            assert!(err.contains("Refusing unsafe path in release zip"), "{unsafe_entry:?} -> {err}");
        }
    }

    #[test]
    fn startup_restores_verified_staged_release_and_cleans_obsolete_one() {
        let (kp, _, pub_hex) = test_keypair();
        let zip_bytes = make_test_zip(&[
            ("HandCash/handcash-aeon", b"ELF-v2.0.0", true, 0o100755 << 16),
        ]);
        let (releases, files, _) = signed_release_bundle(&kp, "2.0.0", "linux", "arm64", &zip_bytes);
        let files = Arc::new(files);
        let (path, mut updater) = fixture("resume-staged", Arc::new(move || Ok(releases.clone())));
        {
            let u = Arc::get_mut(&mut updater).unwrap();
            u.arch = "arm64".into();
            u.fetch_bytes = Arc::new(move |url, _| {
                files.get(url).cloned().ok_or_else(|| "not found".into())
            });
        }
        updater.set_signing_public_key(&pub_hex).unwrap();
        assert_eq!(updater.check(false)["phase"], "available");
        assert_eq!(updater.download()["phase"], "ready");
        drop(updater);

        // Reopening on 1.0.0 restores the verified staged update as ready.
        let resumed = ReleaseUpdater::new(DurableStore::open(path.clone()).unwrap(), "1.0.0", "linux");
        assert_eq!(resumed.status()["phase"], "ready");
        assert_eq!(resumed.status()["availableVersion"], "2.0.0");
        assert_eq!(resumed.status()["canInstall"], true);
        drop(resumed);

        // Reopening on 2.0.0 cleans up the obsolete staging dir and starts idle.
        let upgraded = ReleaseUpdater::new(DurableStore::open(path.clone()).unwrap(), "2.0.0", "linux");
        assert_eq!(upgraded.status()["phase"], "idle");
        assert!(!path.join("update-ready").exists());
        drop(upgraded);
        let _ = std::fs::remove_dir_all(&path);
    }

    #[test]
    fn stable_channel_skips_nightly_releases_and_nightly_channel_selects_and_promotes_to_stable() {
        let (kp, _, pub_hex) = test_keypair();
        let zip_n1 = make_test_zip(&[("HandCash/handcash-aeon", b"ELF-n1", true, 0o100755 << 16)]);
        let zip_n2 = make_test_zip(&[("HandCash/handcash-aeon", b"ELF-n2", true, 0o100755 << 16)]);
        let zip_stable = make_test_zip(&[("HandCash/handcash-aeon", b"ELF-s", true, 0o100755 << 16)]);

        let (rel_n1, files_n1, _) = signed_release_bundle(&kp, "1.0.1-nightly.1", "linux", "arm64", &zip_n1);
        let (rel_n2, files_n2, _) = signed_release_bundle(&kp, "1.0.1-nightly.2", "linux", "arm64", &zip_n2);
        let (rel_s, files_s, _) = signed_release_bundle(&kp, "1.0.1", "linux", "arm64", &zip_stable);

        let mut all_files = files_n1;
        all_files.extend(files_n2);
        all_files.extend(files_s);
        let all_files = Arc::new(all_files);

        // 1. Only nightly.1 published: stable channel skips it, nightly channel picks it up.
        let only_n1 = rel_n1.clone();
        let (path, mut updater) = fixture("nightly-channel", Arc::new(move || Ok(only_n1.clone())));
        {
            let files = Arc::clone(&all_files);
            let u = Arc::get_mut(&mut updater).unwrap();
            u.arch = "arm64".into();
            u.fetch_bytes = Arc::new(move |url, _| files.get(url).cloned().ok_or_else(|| "not found".into()));
        }
        updater.set_signing_public_key(&pub_hex).unwrap();
        assert_eq!(updater.channel(), "stable");
        assert!(updater.set_channel("beta").is_err());
        assert_eq!(updater.check(false)["phase"], "not-available");

        assert_eq!(updater.set_channel("nightly").unwrap()["channel"], "nightly");
        let avail = updater.check(false);
        assert_eq!(avail["phase"], "available");
        assert_eq!(avail["availableVersion"], "1.0.1-nightly.1");
        assert_eq!(updater.download()["phase"], "ready");

        // Switching back to stable discards the staged nightly update.
        let back = updater.set_channel("stable").unwrap();
        assert_eq!(back["channel"], "stable");
        assert_eq!(back["phase"], "idle");
        assert!(!path.join("update-ready").exists());
        drop(updater);
        let _ = std::fs::remove_dir_all(&path);

        // 2. Running 1.0.1-nightly.1 upgrades to 1.0.1-nightly.2, and then to promoted stable 1.0.1.
        let both_nightlies = json!([rel_n1[0], rel_n2[0]]);
        let c2 = select_candidate(&both_nightlies, "1.0.1-nightly.1", "linux", "arm64", true).unwrap();
        assert_eq!(c2.version, "1.0.1-nightly.2");

        let promoted = json!([rel_n1[0], rel_n2[0], rel_s[0]]);
        let cs = select_candidate(&promoted, "1.0.1-nightly.2", "linux", "arm64", true).unwrap();
        assert_eq!(cs.version, "1.0.1");
    }
}
