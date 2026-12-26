// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Content-addressed, SHA-256 verified disk cache and lazy HTTPS fetcher for off-chain
//! BNT/IPT 3D models (`csha` / `clen` in BRC-255 DAG-CBOR deploy payloads).

use handcash_primitives::encoding::{encode_hex, sha256};
use handcash_shell::bridge_protocol::is_allowed_https_or_loopback_url;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Matches BRC-CLOUD `/v1/media/3d/{sha256}.glb` 25 MiB ceiling.
pub const MAX_OFFCHAIN_3D_BYTES: usize = 25 * 1024 * 1024;
/// Bounded local disk cache size for verified 3D GLB blobs (128 MiB).
pub const MAX_DISK_CACHE_BYTES: u64 = 128 * 1024 * 1024;
const GLB_MAGIC: [u8; 4] = *b"glTF";
const FETCH_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaFetchError {
    InvalidHash,
    InvalidUrl,
    TooLarge { max: u64 },
    LengthMismatch { expected: u64, actual: u64 },
    HashMismatch { expected: String, actual: String },
    InvalidGlb(String),
    Network(String),
}

impl MediaFetchError {
    pub fn is_integrity_error(&self) -> bool {
        matches!(
            self,
            Self::HashMismatch { .. } | Self::LengthMismatch { .. } | Self::InvalidGlb(_)
        )
    }

    pub fn user_message(&self) -> String {
        match self {
            Self::HashMismatch { .. } => "3D model failed SHA-256 verification".to_string(),
            Self::LengthMismatch { .. } => "3D model byte length did not match on-chain commitment".to_string(),
            Self::InvalidGlb(_) => "3D model data is not a valid GLB file".to_string(),
            Self::TooLarge { max } => format!("3D model exceeds {} MiB limit", max / (1024 * 1024)),
            Self::InvalidHash => "Invalid on-chain SHA-256 content hash".to_string(),
            Self::InvalidUrl => "Model URL must use https:// or loopback http://".to_string(),
            Self::Network(_) => "3D preview offline — showing on-chain card".to_string(),
        }
    }
}

impl fmt::Display for MediaFetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidHash => write!(f, "invalid SHA-256 hex digest"),
            Self::InvalidUrl => write!(f, "disallowed model URL"),
            Self::TooLarge { max } => write!(f, "3D model exceeds {max} byte limit"),
            Self::LengthMismatch { expected, actual } => {
                write!(f, "3D model length mismatch: expected {expected}, got {actual}")
            }
            Self::HashMismatch { expected, actual } => {
                write!(f, "3D model SHA-256 mismatch: expected {expected}, got {actual}")
            }
            Self::InvalidGlb(msg) => write!(f, "invalid GLB: {msg}"),
            Self::Network(msg) => write!(f, "network error: {msg}"),
        }
    }
}

impl std::error::Error for MediaFetchError {}

pub fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn normalize_sha256_hex(s: &str) -> Option<String> {
    let lower = s.trim().to_ascii_lowercase();
    is_valid_sha256_hex(&lower).then_some(lower)
}

pub fn brc_cloud_media_3d_url(base_url: &str, sha256_hex: &str) -> String {
    format!(
        "{}/v1/media/3d/{}.glb",
        base_url.trim_end_matches('/'),
        sha256_hex.trim().to_ascii_lowercase()
    )
}

pub fn cache_dir_for_root(root_dir: &Path) -> PathBuf {
    root_dir.join("media-cache").join("3d")
}

pub fn default_cache_dir() -> PathBuf {
    cache_dir_for_root(&handcash_shell::paths::user_data_dir())
}

fn cached_glb_path(cache_dir: &Path, sha256_hex: &str) -> PathBuf {
    cache_dir.join(format!("{sha256_hex}.glb"))
}

/// Verify exact byte length (if declared), SHA-256 digest, and `glTF` binary header.
pub fn verify_glb_bytes(
    bytes: &[u8],
    expected_sha256: &str,
    expected_len: Option<u64>,
) -> Result<(), MediaFetchError> {
    let expected = normalize_sha256_hex(expected_sha256).ok_or(MediaFetchError::InvalidHash)?;
    if bytes.is_empty() {
        return Err(MediaFetchError::InvalidGlb("empty payload".into()));
    }
    if bytes.len() > MAX_OFFCHAIN_3D_BYTES {
        return Err(MediaFetchError::TooLarge {
            max: MAX_OFFCHAIN_3D_BYTES as u64,
        });
    }
    if let Some(len) = expected_len {
        if bytes.len() as u64 != len {
            return Err(MediaFetchError::LengthMismatch {
                expected: len,
                actual: bytes.len() as u64,
            });
        }
    }
    let actual = encode_hex(&sha256(bytes));
    if actual != expected {
        return Err(MediaFetchError::HashMismatch { expected, actual });
    }
    if bytes.len() < 12 || !bytes.starts_with(&GLB_MAGIC) {
        return Err(MediaFetchError::InvalidGlb("missing glTF magic header".into()));
    }
    Ok(())
}

/// Read a cached GLB from disk and re-verify its SHA-256 + `glTF` header.
/// Corrupt files on disk are deleted and treated as a cache miss.
pub fn read_verified_cached_glb(
    cache_dir: &Path,
    expected_sha256: &str,
    expected_len: Option<u64>,
) -> Result<Option<Vec<u8>>, MediaFetchError> {
    let expected = normalize_sha256_hex(expected_sha256).ok_or(MediaFetchError::InvalidHash)?;
    let path = cached_glb_path(cache_dir, &expected);
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Ok(None),
    };
    match verify_glb_bytes(&bytes, &expected, expected_len) {
        Ok(()) => Ok(Some(bytes)),
        Err(_) => {
            let _ = std::fs::remove_file(&path);
            Ok(None)
        }
    }
}

/// Verify GLB bytes against `expected_sha256` and atomically persist into the content-addressed disk cache.
pub fn write_verified_cached_glb(
    cache_dir: &Path,
    expected_sha256: &str,
    bytes: &[u8],
) -> Result<PathBuf, MediaFetchError> {
    let expected = normalize_sha256_hex(expected_sha256).ok_or(MediaFetchError::InvalidHash)?;
    verify_glb_bytes(bytes, &expected, None)?;
    std::fs::create_dir_all(cache_dir)
        .map_err(|e| MediaFetchError::Network(format!("cache dir create failed: {e}")))?;
    let final_path = cached_glb_path(cache_dir, &expected);
    if final_path.exists() {
        return Ok(final_path);
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_path = cache_dir.join(format!("{expected}.{}.{nanos}.tmp", std::process::id()));
    std::fs::write(&tmp_path, bytes)
        .map_err(|e| MediaFetchError::Network(format!("cache write failed: {e}")))?;
    if let Err(e) = std::fs::rename(&tmp_path, &final_path) {
        let _ = std::fs::remove_file(&tmp_path);
        if !final_path.exists() {
            return Err(MediaFetchError::Network(format!("cache rename failed: {e}")));
        }
    }
    prune_disk_cache(cache_dir, MAX_DISK_CACHE_BYTES);
    Ok(final_path)
}

fn prune_disk_cache(cache_dir: &Path, max_bytes: u64) {
    let Ok(read_dir) = std::fs::read_dir(cache_dir) else {
        return;
    };
    let mut entries: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut total: u64 = 0;
    for entry in read_dir.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("glb") {
            continue;
        }
        if let Ok(meta) = entry.metadata() {
            let len = meta.len();
            let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
            total = total.saturating_add(len);
            entries.push((path, len, mtime));
        }
    }
    if total <= max_bytes {
        return;
    }
    entries.sort_by_key(|(_, _, mtime)| *mtime);
    for (path, len, _) in entries {
        if total <= max_bytes {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}

/// Resolve a SHA-256 committed GLB: disk cache first (100% offline), then lazy HTTPS fetch
/// from `{base_url}/v1/media/3d/{sha256}.glb` with streaming cap and fail-closed SHA-256 verification.
pub async fn fetch_verified_glb(
    cache_dir: &Path,
    base_url: &str,
    expected_sha256: &str,
    expected_len: Option<u64>,
) -> Result<Vec<u8>, MediaFetchError> {
    let expected = normalize_sha256_hex(expected_sha256).ok_or(MediaFetchError::InvalidHash)?;
    if let Some(cached) = read_verified_cached_glb(cache_dir, &expected, expected_len)? {
        return Ok(cached);
    }
    if !is_allowed_https_or_loopback_url(base_url) {
        return Err(MediaFetchError::InvalidUrl);
    }
    let max_bytes: u64 = match expected_len {
        Some(len) if len == 0 => return Err(MediaFetchError::InvalidGlb("zero declared length".into())),
        Some(len) if len > MAX_OFFCHAIN_3D_BYTES as u64 => {
            return Err(MediaFetchError::TooLarge {
                max: MAX_OFFCHAIN_3D_BYTES as u64,
            })
        }
        Some(len) => len,
        None => MAX_OFFCHAIN_3D_BYTES as u64,
    };
    let url = brc_cloud_media_3d_url(base_url, &expected);
    let client = reqwest::Client::builder()
        .timeout(FETCH_TIMEOUT)
        .build()
        .map_err(|e| MediaFetchError::Network(e.to_string()))?;
    let mut resp = client
        .get(&url)
        .header("Accept", crate::bnt_native::HANDLE_CARD_MODEL_TYPE)
        .send()
        .await
        .map_err(|e| MediaFetchError::Network(e.to_string()))?;
    if !resp.status().is_success() {
        return Err(MediaFetchError::Network(format!("HTTP {}", resp.status().as_u16())));
    }
    if let Some(cl) = resp.content_length() {
        if cl > max_bytes {
            return Err(MediaFetchError::TooLarge { max: max_bytes });
        }
    }
    let mut bytes = Vec::with_capacity(expected_len.unwrap_or(64 * 1024).min(4 * 1024 * 1024) as usize);
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| MediaFetchError::Network(e.to_string()))?
    {
        if (bytes.len() as u64).saturating_add(chunk.len() as u64) > max_bytes {
            return Err(MediaFetchError::TooLarge { max: max_bytes });
        }
        bytes.extend_from_slice(&chunk);
    }
    verify_glb_bytes(&bytes, &expected, expected_len)?;
    let _ = write_verified_cached_glb(cache_dir, &expected, &bytes);
    Ok(bytes)
}

/// Best-effort `HEAD /v1/media/3d/{sha256}.glb` check to confirm remote R2 pin availability.
pub async fn check_remote_glb_pinned(
    client: &reqwest::Client,
    base_url: &str,
    expected_sha256: &str,
) -> bool {
    let Some(expected) = normalize_sha256_hex(expected_sha256) else {
        return false;
    };
    if !is_allowed_https_or_loopback_url(base_url) {
        return false;
    }
    let url = brc_cloud_media_3d_url(base_url, &expected);
    match tokio::time::timeout(Duration::from_secs(3), client.head(&url).send()).await {
        Ok(Ok(resp)) => resp.status().is_success(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn temp_cache_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("hc-media-cache-{tag}-{nanos}"))
    }

    #[test]
    fn disk_cache_round_trip_and_corrupt_eviction() {
        let dir = temp_cache_dir("roundtrip");
        let glb = crate::handle_card_3d::build_minimal_card_glb();
        let digest = encode_hex(&sha256(&glb));

        let written = write_verified_cached_glb(&dir, &digest, &glb).expect("cache write");
        assert!(written.exists());

        let read_back = read_verified_cached_glb(&dir, &digest, Some(glb.len() as u64))
            .expect("cache read")
            .expect("cache hit");
        assert_eq!(read_back, glb);

        // Corrupt the file on disk -> treated as miss and deleted.
        std::fs::write(&written, b"glTFcorrupted").unwrap();
        let after_corrupt = read_verified_cached_glb(&dir, &digest, None).expect("corrupt read");
        assert!(after_corrupt.is_none());
        assert!(!written.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fetch_verified_glb_caches_and_works_offline_then_rejects_hash_mismatch() {
        let dir = temp_cache_dir("fetch");
        let good_glb = crate::handle_card_3d::build_minimal_card_glb();
        let good_sha = encode_hex(&sha256(&good_glb));
        let bad_sha = "ab".repeat(32);
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);
        let glb_srv = good_glb.clone();
        let good_path = format!("/v1/media/3d/{good_sha}.glb");
        let bad_path = format!("/v1/media/3d/{bad_sha}.glb");

        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", server.server_addr());
        let _srv = std::thread::spawn(move || {
            for req in server.incoming_requests() {
                hits_srv.fetch_add(1, Ordering::SeqCst);
                let url = req.url().to_string();
                if url == good_path || url == bad_path {
                    let resp = tiny_http::Response::from_data(glb_srv.clone())
                        .with_status_code(200)
                        .with_header(
                            tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"model/gltf-binary"[..]).unwrap(),
                        );
                    let _ = req.respond(resp);
                } else {
                    let _ = req.respond(tiny_http::Response::from_string("not found").with_status_code(404));
                }
            }
        });

        let rt = tokio::runtime::Runtime::new().unwrap();
        // 1. First fetch hits server, verifies SHA-256, and caches to disk.
        let fetched = rt
            .block_on(fetch_verified_glb(&dir, &base_url, &good_sha, Some(good_glb.len() as u64)))
            .expect("verified fetch");
        assert_eq!(fetched, good_glb);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // 2. Second fetch hits local disk cache even with unreachable host (offline).
        let offline = rt
            .block_on(fetch_verified_glb(&dir, "http://127.0.0.1:1", &good_sha, Some(good_glb.len() as u64)))
            .expect("offline cache hit");
        assert_eq!(offline, good_glb);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // 3. Mismatched SHA-256 fails closed and does not write cache.
        let err = rt
            .block_on(fetch_verified_glb(&dir, &base_url, &bad_sha, None))
            .expect_err("mismatch must fail closed");
        assert!(matches!(err, MediaFetchError::HashMismatch { .. }));
        assert!(err.is_integrity_error());
        assert!(!cached_glb_path(&dir, &bad_sha).exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bnt_hybrid_csha_clen_cbor_roundtrip_and_legacy_inline_compat() {
        use crate::bnt_native::{
            bnt_default_release_key_of, decode_bnt_payload, encode_bnt_payload,
            handle_card_ipt_fields, read_bnt_model_ref_from_fields, validate_issue_bnt_args,
            BntDeployFields, BntKind, BntMedia, BntMode, BntModelRef, HandleCardIptArgs,
            BNT_MIN_SILENCE_SECONDS, HANDLE_CARD_MODEL_TYPE,
        };
        let iss = "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
        let relk = bnt_default_release_key_of(iss).unwrap();
        let glb = crate::handle_card_3d::build_minimal_card_glb();
        let glb_sha = encode_hex(&sha256(&glb));
        let svg = b"<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 8 8'/>".to_vec();

        // 1. Hybrid handle card IPT packs inline SVG icon + csha/clen with c == None and no crit.
        let fields = handle_card_ipt_fields(HandleCardIptArgs {
            handle: "alice".into(),
            iss: vec![iss.into()],
            m: 1,
            bcn: format!("{}_0", "11".repeat(32)),
            sil: BNT_MIN_SILENCE_SECONDS,
            rel: None,
            relk: Some(vec![relk.clone()]),
            k: Some(1),
            image_media_type: "image/svg+xml".into(),
            image_bytes: svg.clone(),
            glb: glb.clone(),
        })
        .expect("hybrid handle_card_ipt_fields");
        assert!(fields.c.is_none(), "hybrid payload must omit inline GLB bytes");
        assert_eq!(fields.csha.as_deref(), Some(glb_sha.as_str()));
        assert_eq!(fields.clen, Some(glb.len() as u64));

        let encoded = encode_bnt_payload(&fields).expect("encode hybrid DAG-CBOR");
        assert!(!encoded.windows(4).any(|w| w == b"crit"), "csha/clen must be non-critical");
        assert!(!encoded.windows(4).any(|w| w == b"curi"), "no on-chain URLs");
        assert!(encoded.len() < 1024, "hybrid deploy payload should stay tiny (got {} B)", encoded.len());

        let decoded = decode_bnt_payload(&encoded).expect("decode hybrid DAG-CBOR");
        assert_eq!(decoded, fields);
        assert_eq!(
            read_bnt_model_ref_from_fields(&decoded),
            Some(BntModelRef::OffChain {
                media_type: HANDLE_CARD_MODEL_TYPE.to_string(),
                sha256_hex: glb_sha.clone(),
                byte_len: Some(glb.len() as u64),
            })
        );

        // 2. Legacy inline `c` deploy payload remains fully supported.
        let mut legacy = fields.clone();
        legacy.c = Some(glb.clone());
        legacy.csha = None;
        legacy.clen = None;
        let legacy_enc = encode_bnt_payload(&legacy).expect("encode legacy");
        let legacy_dec = decode_bnt_payload(&legacy_enc).expect("decode legacy");
        assert_eq!(
            read_bnt_model_ref_from_fields(&legacy_dec),
            Some(BntModelRef::Inline {
                media_type: HANDLE_CARD_MODEL_TYPE.to_string(),
                bytes: glb.clone(),
            })
        );

        // 3. Token rejects csha/clen; mismatched inline c + csha is rejected.
        let tok_err = validate_issue_bnt_args(
            &serde_json::json!({
                "kind": "token",
                "sym": "TKN",
                "supply": "100",
                "csha": glb_sha,
            }),
            iss,
        );
        assert!(tok_err.is_err());

        let bad_combo = BntDeployFields {
            mode: BntMode::Open,
            kind: BntKind::Item,
            iss: vec![iss.into()],
            m: 1,
            bcn: None,
            rel: None,
            relk: None,
            k: None,
            sil: None,
            auth: false,
            max: None,
            size: None,
            sym: None,
            name: Some("Bad".into()),
            dec: None,
            icon: Some(BntMedia {
                media_type: "image/svg+xml".into(),
                bytes: svg,
            }),
            ctype: Some(HANDLE_CARD_MODEL_TYPE.into()),
            c: Some(glb),
            csha: Some("ff".repeat(32)),
            clen: None,
            col: None,
            hdl: None,
        };
        let bad_enc = encode_bnt_payload(&bad_combo).unwrap();
        assert!(decode_bnt_payload(&bad_enc).is_none(), "mismatched c + csha must fail decode");
    }
}
