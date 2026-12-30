// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Reproducible offline Rust conformance harness against pinned `p2ppsr/interop` fixtures
//! (`fixtures/p2ppsr-interop/`, commit `49a03d9f87fa8af84126c17e9b50f00044e66a24`).
//!
//! Exercises `handcash-primitives`, `handcash-bitcoin`, `handcash-storage`, and `handcash-app`
//! (`brc100_native`) against the same pinned fixtures as `src/wallet/p2ppsrInteropConformance.test.ts`.

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use handcash_app::brc100_native;
use handcash_app::state::{AppServices, ConnectedAppRecord};
use handcash_bitcoin::beef::Beef;
use handcash_bitcoin::header::BlockHeader;
use handcash_bitcoin::tx::Transaction;
use handcash_primitives::brc39::{
    decrypt_brc39, encrypt_brc39, encrypt_brc39_with_params, validate_brc38_json, Brc39Params,
};
use handcash_primitives::encoding::{decode_hex, encode_hex, sha256};
use handcash_primitives::keys::{
    brc78_decrypt, brc78_encrypt, hash160, p2pkh_address_from_pubkey, sign_brc77_anyone,
    uhrp_hash_from_url, uhrp_url_for_bytes, verify_brc77_anyone, Counterparty, KeyDeriver,
    SecretKeyBytes,
};
use handcash_shell::bridge_protocol::BridgeReply;
use handcash_storage::brc38_export::export_brc38_json;
use handcash_storage::brc38_import::{
    import_brc38_json, import_brc38_json_authenticated, Brc38ImportPolicy,
};
use handcash_storage::store::AccountStore;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

static PERM_LOCK: Mutex<()> = Mutex::new(());

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../fixtures/p2ppsr-interop")
}

fn read_fixture_bytes(rel: &str) -> Vec<u8> {
    let path = fixtures_dir().join(rel);
    std::fs::read(&path).unwrap_or_else(|e| panic!("failed to read fixture {}: {e}", path.display()))
}

fn read_fixture_json(rel: &str) -> Value {
    let bytes = read_fixture_bytes(rel);
    serde_json::from_slice(&bytes)
        .unwrap_or_else(|e| panic!("failed to parse fixture JSON {rel}: {e}"))
}

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!("hc-p2ppsr-interop-{tag}-{nanos}"))
}

fn reverse_32(mut b: [u8; 32]) -> [u8; 32] {
    b.reverse();
    b
}

fn parse_block_header_80(bytes: &[u8], height: u64) -> BlockHeader {
    assert_eq!(bytes.len(), 80);
    let version = u32::from_le_bytes(bytes[0..4].try_into().unwrap());
    let prev_raw: [u8; 32] = bytes[4..36].try_into().unwrap();
    let merkle_raw: [u8; 32] = bytes[36..68].try_into().unwrap();
    let time = u32::from_le_bytes(bytes[68..72].try_into().unwrap());
    let bits = u32::from_le_bytes(bytes[72..76].try_into().unwrap());
    let nonce = u32::from_le_bytes(bytes[76..80].try_into().unwrap());
    let mut hdr = BlockHeader {
        height,
        hash: String::new(),
        version,
        previous_hash: encode_hex(&reverse_32(prev_raw)),
        merkle_root: encode_hex(&reverse_32(merkle_raw)),
        time,
        bits,
        nonce,
    };
    hdr.hash = hdr.computed_hash().expect("computed_hash");
    hdr
}

fn materialize_chirp_source(source: &Value) -> Vec<u8> {
    match source["encoding"].as_str().unwrap() {
        "hex" => decode_hex(source["value"].as_str().unwrap()).unwrap(),
        "utf8" => source["value"].as_str().unwrap().as_bytes().to_vec(),
        "repeat" => vec![
            source["byte"].as_u64().unwrap() as u8;
            source["length"].as_u64().unwrap() as usize
        ],
        other => panic!("unsupported CHIRP encoding: {other}"),
    }
}

fn write_bitcoin_varint(out: &mut Vec<u8>, n: u64) {
    if n < 0xfd {
        out.push(n as u8);
    } else if n <= 0xffff {
        out.push(0xfd);
        out.extend_from_slice(&(n as u16).to_le_bytes());
    } else if n <= 0xffff_ffff {
        out.push(0xfe);
        out.extend_from_slice(&(n as u32).to_le_bytes());
    } else {
        out.push(0xff);
        out.extend_from_slice(&n.to_le_bytes());
    }
}

fn call_brc100_auto_approve(
    svc: &Arc<AppServices>,
    path: &str,
    headers: &HashMap<String, String>,
    body: Value,
) -> BridgeReply {
    struct CancelOnPanic;
    impl Drop for CancelOnPanic {
        fn drop(&mut self) {
            if std::thread::panicking() {
                brc100_native::cancel_all_pending_permissions();
            }
        }
    }
    let _cancel = CancelOnPanic;
    let svc_bg = Arc::clone(svc);
    let path_s = path.to_string();
    let headers_c = headers.clone();
    let body_s = body.to_string();
    let worker = std::thread::spawn(move || {
        brc100_native::handle_brc100_request(&svc_bg, "POST", &path_s, &headers_c, &body_s)
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while !worker.is_finished() && Instant::now() < deadline {
        if let Some(modal) = brc100_native::current_pending_permission() {
            let id = match modal {
                brc100_native::PendingPermissionModal::Connect(v) => v.id,
                brc100_native::PendingPermissionModal::Action(v) => v.id,
            };
            brc100_native::resolve_pending_permission(id, true);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    if !worker.is_finished() {
        brc100_native::cancel_all_pending_permissions();
    }
    worker.join().expect("bridge worker thread panicked")
}

fn setup_unlocked_app(tag: &str) -> (PathBuf, Arc<AppServices>, HashMap<String, String>, String) {
    let dir = temp_dir(tag);
    let svc = AppServices::open_in(dir.clone(), false).expect("open_in");
    let (summary, _phrase, _wrap) = svc
        .create_vault_onboard("interop-alice", "main")
        .expect("create_vault_onboard");
    let origin = "https://interop.example";
    svc.save_connected_app(ConnectedAppRecord {
        origin: origin.to_string(),
        name: "interop.example".to_string(),
        connected_at: 1_700_000_000_000,
        accept_incoming_funds: Some(true),
        expires_at: None,
        origin_bound_in_app: false,
    })
    .expect("save_connected_app");
    let headers = HashMap::from([("origin".to_string(), origin.to_string())]);
    (dir, svc, headers, summary.identity_key)
}

// ── 1. Pinned fixture manifest & SHA-256 integrity ──

#[test]
fn interop_01_manifest_digests_match_pinned_commit() {
    let manifest = read_fixture_json("MANIFEST.json");
    assert_eq!(
        manifest["commit"].as_str(),
        Some("49a03d9f87fa8af84126c17e9b50f00044e66a24")
    );
    let files = manifest["files"].as_array().expect("files array");
    assert_eq!(files.len(), 11);
    for entry in files {
        let rel = entry["localPath"].as_str().unwrap();
        let bytes = read_fixture_bytes(rel);
        assert_eq!(bytes.len() as u64, entry["bytes"].as_u64().unwrap(), "{rel}");
        assert_eq!(
            encode_hex(&sha256(&bytes)),
            entry["sha256"].as_str().unwrap(),
            "{rel}"
        );
    }

    let standards = read_fixture_json("standards/manifest.json");
    for sf in standards["fixtures"].as_array().unwrap() {
        let local_rel = sf["path"].as_str().unwrap().trim_start_matches("fixtures/");
        let bytes = read_fixture_bytes(local_rel);
        assert_eq!(
            encode_hex(&sha256(&bytes)),
            sf["sha256"].as_str().unwrap(),
            "{}",
            sf["id"].as_str().unwrap()
        );
    }
}

// ── 2. BRC-38 & BRC-39 wallet data portability ──

#[test]
fn interop_02_brc38_all_categories_and_brc39_roundtrip_and_negatives() {
    let raw = read_fixture_bytes("wallet-data/v1/all-categories.brc38.json");
    let json_str = std::str::from_utf8(&raw).expect("valid utf8");
    let parsed = validate_brc38_json(json_str).expect("validate_brc38_json");
    let tables = parsed["tables"].as_object().expect("tables object");
    assert_eq!(tables.len(), 13);
    let total_rows: usize = tables.values().map(|v| v.as_array().unwrap().len()).sum();
    assert_eq!(total_rows, 13);

    // Standard 7-pass 128 MiB BRC-39 round-trip with NFD -> NFC password normalization
    let combining_acute = char::from_u32(0x0301).unwrap();
    let precomposed_e_acute = char::from_u32(0x00e9).unwrap();
    let pw_nfd = format!("LAB_SELF_TEST_ONLY-e{combining_acute}-passphrase");
    let pw_nfc = format!("LAB_SELF_TEST_ONLY-{precomposed_e_acute}-passphrase");
    assert_ne!(pw_nfd, pw_nfc);

    let sealed = encrypt_brc39(json_str, &pw_nfd).expect("encrypt_brc39");
    assert_eq!(sealed.len(), raw.len() + 113);
    assert_eq!(&sealed[0..11], &[0x57, 0x44, 0x41, 0x54, 1, 1, 38, 1, 0, 32, 32]);
    assert_eq!(u32::from_be_bytes(sealed[11..15].try_into().unwrap()), 7);
    assert_eq!(u32::from_be_bytes(sealed[15..19].try_into().unwrap()), 131_072);
    assert_eq!(sealed[19], 1);
    assert_eq!(sealed[20], 32);
    assert!(sealed[21..33].iter().all(|&b| b == 0));

    let opened = decrypt_brc39(&sealed, &pw_nfc).expect("decrypt_brc39 with NFC");
    assert_eq!(opened.as_bytes(), raw.as_slice());

    // Negative vectors using fast KDF parameters (matching TPNIL wallet-data-envelope.test.mjs)
    let fast = Brc39Params {
        iterations: 1,
        memory_kib: 64,
        parallelism: 1,
    };
    let fast_file = encrypt_brc39_with_params(json_str, &pw_nfd, &fast).expect("fast encrypt");
    assert_eq!(decrypt_brc39(&fast_file, &pw_nfc).unwrap(), json_str);

    // Wrong passphrases
    assert!(decrypt_brc39(&fast_file, &format!("{pw_nfd} ")).is_err());
    assert!(decrypt_brc39(&fast_file, "wrong password").is_err());

    // Tampered ciphertext start & auth tag end
    for offset in [97usize, fast_file.len() - 1] {
        let mut changed = fast_file.clone();
        changed[offset] ^= 1;
        assert!(decrypt_brc39(&changed, &pw_nfd).is_err(), "offset {offset}");
    }

    // Altered magic, header constants, salt/nonce len, hash len, reserved bytes
    for offset in [0usize, 4, 5, 6, 7, 8, 9, 10, 20, 21, 32] {
        let mut changed = fast_file.clone();
        changed[offset] ^= 128;
        assert!(decrypt_brc39(&changed, &pw_nfd).is_err(), "header offset {offset}");
    }

    // KDF lower/upper bounds that Rust enforces
    for (offset, val) in [(11usize, 0u32), (15usize, 262_145u32)] {
        let mut changed = fast_file.clone();
        changed[offset..offset + 4].copy_from_slice(&val.to_be_bytes());
        assert!(decrypt_brc39(&changed, &pw_nfd).is_err(), "kdf offset {offset}={val}");
    }

    // Truncated files
    assert!(decrypt_brc39(&fast_file[..112], &pw_nfd).is_err());
    assert!(decrypt_brc39(&fast_file[..fast_file.len() - 1], &pw_nfd).is_err());

    // Import into AccountStore via import_brc38_json and verify re-export
    let dir = temp_dir("brc38-import");
    let _ = std::fs::create_dir_all(&dir);
    let store = AccountStore::open(dir.join("wallet.sqlite"), 2).expect("open store");
    let stats = import_brc38_json(&store, json_str, 1_700_000_000_000)
        .expect("import_brc38_json");
    assert_eq!(stats.transactions, 1);
    let reexported = export_brc38_json(&store, 1_700_000_000_000).expect("export_brc38_json");
    let reexported_val = validate_brc38_json(&reexported).expect("reexported valid brc38");
    assert_eq!(reexported_val["tables"]["transactions"].as_array().unwrap().len(), 1);
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn interop_02c_brc38_authenticated_import_binds_root_user_identity_key() {
    // Standard BRC-38 v1 (all-categories.brc38.json) binds identity at root.user.identityKey.
    let raw = read_fixture_bytes("wallet-data/v1/all-categories.brc38.json");
    let json_str = std::str::from_utf8(&raw).unwrap();
    let parsed = validate_brc38_json(json_str).unwrap();
    let expected_ik = parsed["user"]["identityKey"].as_str().unwrap();

    // Wrong expected identity must fail closed without mutating SQLite.
    let dir_bad = temp_dir("brc38-auth-wrong");
    let _ = std::fs::create_dir_all(&dir_bad);
    let store_bad = AccountStore::open(dir_bad.join("wallet.sqlite"), 2).unwrap();
    let wrong_ik = format!("03{}", "99".repeat(32));
    let wrong_policy = Brc38ImportPolicy {
        expected_identity_key: Some(&wrong_ik),
        require_identity_match: true,
        ..Default::default()
    };
    let wrong_res = import_brc38_json_authenticated(&store_bad, json_str, 1_700_000_000_000, &wrong_policy);
    assert!(wrong_res.is_err(), "mismatched root.user.identityKey must be rejected");
    assert_eq!(store_bad.read_activity_page(None, 10).unwrap().rows.len(), 0);
    drop(store_bad);
    let _ = std::fs::remove_dir_all(&dir_bad);

    // Matching root.user.identityKey must succeed under require_identity_match = true.
    let dir_ok = temp_dir("brc38-auth-ok");
    let _ = std::fs::create_dir_all(&dir_ok);
    let store_ok = AccountStore::open(dir_ok.join("wallet.sqlite"), 2).unwrap();
    let ok_policy = Brc38ImportPolicy {
        expected_identity_key: Some(expected_ik),
        require_identity_match: true,
        ..Default::default()
    };
    let stats = import_brc38_json_authenticated(&store_ok, json_str, 1_700_000_000_000, &ok_policy)
        .expect("valid BRC-38 v1 root.user.identityKey must pass authenticated import");
    assert_eq!(stats.transactions, 1);
    drop(store_ok);
    let _ = std::fs::remove_dir_all(&dir_ok);
}

#[test]
fn interop_02b_brc39_kdf_ceilings_match_tpnil_spec() {
    // BRC-39 §11.1 / TPNIL src/portability/brc39.mjs LIMITS: passes<=14, memoryKiB<=262144, lanes<=4.
    let raw = read_fixture_bytes("wallet-data/v1/all-categories.brc38.json");
    let json_str = std::str::from_utf8(&raw).unwrap();
    let pw = "LAB_SELF_TEST_ONLY-passphrase";

    // Exporter must refuse parameters outside BRC-39 §11.1 ceilings.
    assert!(encrypt_brc39_with_params(
        json_str,
        pw,
        &Brc39Params { iterations: 15, memory_kib: 64, parallelism: 1 },
    ).is_err());
    assert!(encrypt_brc39_with_params(
        json_str,
        pw,
        &Brc39Params { iterations: 1, memory_kib: 64, parallelism: 5 },
    ).is_err());

    // Boundary valid parameters (passes=14, lanes=4) must round-trip cleanly.
    let boundary = encrypt_brc39_with_params(
        json_str,
        pw,
        &Brc39Params { iterations: 14, memory_kib: 64, parallelism: 4 },
    )
    .expect("encrypt at BRC-39 §11.1 upper boundary (14 / 4)");
    assert_eq!(decrypt_brc39(&boundary, pw).expect("decrypt at 14 / 4"), json_str);

    // Header-level refusal before KDF for passes=15, lanes=5, memoryKiB=262145, saltLen=7.
    let mut passes15 = boundary.clone();
    passes15[11..15].copy_from_slice(&15u32.to_be_bytes());
    assert!(decrypt_brc39(&passes15, pw).is_err());

    let mut lanes5 = boundary.clone();
    lanes5[19] = 5;
    assert!(decrypt_brc39(&lanes5, pw).is_err());

    let mut mem_over = boundary.clone();
    mem_over[15..19].copy_from_slice(&262_145u32.to_be_bytes());
    assert!(decrypt_brc39(&mem_over, pw).is_err());

    let mut short_salt = boundary.clone();
    short_salt[9] = 7;
    assert!(decrypt_brc39(&short_salt, pw).is_err());
}

// ── 3. BRC-62 / BRC-74 / BRC-95 Teranode WAB funding ──

#[test]
fn interop_03_teranode_wab_funding_tx_header_bump_atomic_beef() {
    let funding = read_fixture_json("teranode/wab-funding-v1.json");
    let raw_bytes = decode_hex(funding["rawHex"].as_str().unwrap()).unwrap();
    assert_eq!(encode_hex(&sha256(&raw_bytes)), funding["rawSha256"].as_str().unwrap());

    let tx = Transaction::from_bytes(&raw_bytes).expect("parse raw tx");
    let txid = funding["txid"].as_str().unwrap();
    assert_eq!(tx.txid_hex().unwrap(), txid);
    let out_idx = funding["outputIndex"].as_u64().unwrap() as usize;
    assert_eq!(tx.outputs[out_idx].satoshis, funding["satoshis"].as_u64().unwrap());

    let pub_bytes = decode_hex(funding["payment"]["publicKey"].as_str().unwrap()).unwrap();
    assert_eq!(
        p2pkh_address_from_pubkey(&pub_bytes, true),
        funding["payment"]["address"].as_str().unwrap()
    );
    let h160 = hash160(&pub_bytes);
    let mut expected_script = vec![0x76, 0xa9, 0x14];
    expected_script.extend_from_slice(&h160);
    expected_script.extend_from_slice(&[0x88, 0xac]);
    assert_eq!(tx.outputs[out_idx].locking_script, expected_script);

    // Block header 80 bytes -> hash & merkle root
    let hdr_bytes = decode_hex(funding["blockHeaderHex"].as_str().unwrap()).unwrap();
    let height = funding["fundingHeight"].as_u64().unwrap();
    let hdr = parse_block_header_80(&hdr_bytes, height);
    assert_eq!(hdr.serialize_80().unwrap().as_slice(), hdr_bytes.as_slice());
    assert_eq!(hdr.hash, funding["fundingBlockHash"].as_str().unwrap());
    assert_eq!(hdr.merkle_root, funding["merkleRoot"].as_str().unwrap());
    // Regtest difficulty (bits = 0x207fffff) passes regtest PoW limit and is intentionally
    // rejected by mainnet BSV_POW_LIMIT_BE in BlockHeader::self_proving() / Beef::verify_spv().
    let mut regtest_pow_limit = [0xffu8; 32];
    regtest_pow_limit[0] = 0x7f;
    hdr.verify_pow(&regtest_pow_limit, None)
        .expect("regtest header passes verify_pow under regtest PoW limit");

    // AtomicBEEF + BUMP structural verification
    let beef_bytes = decode_hex(funding["atomicBeefHex"].as_str().unwrap()).unwrap();
    assert_eq!(
        encode_hex(&sha256(&beef_bytes)),
        funding["atomicBeefSha256"].as_str().unwrap()
    );
    let beef = Beef::from_bytes(&beef_bytes).expect("parse atomic BEEF");
    assert_eq!(beef.atomic_txid.as_deref(), Some(txid));
    assert_eq!(beef.bumps.len(), 1);
    assert_eq!(beef.bumps[0].block_height, height);
    assert_eq!(
        beef.bumps[0].compute_merkle_root(txid).unwrap(),
        funding["merkleRoot"].as_str().unwrap()
    );
    let structural_roots = beef.verify_structural(false).expect("verify_structural");
    assert_eq!(
        structural_roots.get(&height).map(String::as_str),
        Some(funding["merkleRoot"].as_str().unwrap())
    );
    assert!(
        beef.verify_spv(txid, &|h| if h == height { Some(hdr.clone()) } else { None })
            .is_err(),
        "mainnet self_proving guard must reject regtest PoW header"
    );
}

// ── 4. BRC-77 & BRC-78 + BRC-42/43 vectors from BRC-170 ──

#[test]
fn interop_04_brc77_brc78_and_actor_keys() {
    let lch = read_fixture_json("standards/brc-170/conformance-vectors.json");
    let actors = lch["actors"].as_object().unwrap();
    for (name, actor) in actors {
        let sk = SecretKeyBytes::from_hex(actor["privateKeyHex"].as_str().unwrap()).unwrap();
        assert_eq!(
            sk.public_key_hex().unwrap(),
            actor["identityKeyHex"].as_str().unwrap(),
            "actor {name}"
        );
    }

    let publisher_pub = actors["publisher"]["identityKeyHex"].as_str().unwrap();
    let publisher_sk = SecretKeyBytes::from_hex(
        actors["publisher"]["privateKeyHex"].as_str().unwrap(),
    )
    .unwrap();
    let buyer_sk = SecretKeyBytes::from_hex(
        actors["buyer"]["privateKeyHex"].as_str().unwrap(),
    )
    .unwrap();
    let composer_sk = SecretKeyBytes::from_hex(
        actors["composer"]["privateKeyHex"].as_str().unwrap(),
    )
    .unwrap();

    // BRC-77 SignedMessage golden vectors (offer, header, license)
    for (kind, sig_field) in [
        ("offer", "offerSignatureHex"),
        ("header", "headerSignatureHex"),
        ("license", "licenseSignatureHex"),
    ] {
        let obj = &lch["objects"][kind];
        let cbor = decode_hex(obj["deterministicCborHex"].as_str().unwrap()).unwrap();
        let mut preimage = format!("LCH/{kind}/1").into_bytes();
        preimage.push(0x00);
        preimage.extend_from_slice(&cbor);
        assert_eq!(encode_hex(&sha256(&preimage)), obj["idHex"].as_str().unwrap());

        let sig = decode_hex(lch["brc77"][sig_field].as_str().unwrap()).unwrap();
        assert_eq!(
            verify_brc77_anyone(&preimage, &sig).as_deref(),
            Some(publisher_pub),
            "BRC-77 verify {kind}"
        );

        let mut bad_msg = preimage.clone();
        *bad_msg.last_mut().unwrap() ^= 1;
        assert!(verify_brc77_anyone(&bad_msg, &sig).is_none());

        let mut bad_sig = sig.clone();
        *bad_sig.last_mut().unwrap() ^= 1;
        assert!(verify_brc77_anyone(&preimage, &bad_sig).is_none());
    }

    let rt_msg = b"tpnil-rust-brc77-roundtrip";
    let rt_sig = sign_brc77_anyone(&publisher_sk, rt_msg).expect("sign_brc77_anyone");
    assert_eq!(verify_brc77_anyone(rt_msg, &rt_sig).as_deref(), Some(publisher_pub));

    // BRC-78 EncryptedMessage golden vector
    let brc78 = &lch["brc78"];
    let cipher = decode_hex(brc78["serializedMessageHex"].as_str().unwrap()).unwrap();
    let decrypted = brc78_decrypt(&cipher, &buyer_sk).expect("brc78_decrypt");
    let decrypted_hex = encode_hex(&decrypted);
    assert_eq!(decrypted_hex, brc78["plaintextHex"].as_str().unwrap());
    assert_eq!(&decrypted_hex[..64], brc78["expectedRecoveredKeyIdHex"].as_str().unwrap());
    assert_eq!(&decrypted_hex[64..], brc78["expectedRecoveredCekHex"].as_str().unwrap());

    assert!(brc78_decrypt(&cipher, &composer_sk).is_err(), "wrong recipient");
    let mut tampered = cipher.clone();
    *tampered.last_mut().unwrap() ^= 1;
    assert!(brc78_decrypt(&tampered, &buyer_sk).is_err(), "tampered ciphertext");

    let buyer_pub = buyer_sk.public_key_hex().unwrap();
    let re_sealed = brc78_encrypt(&decrypted, &publisher_sk, &buyer_pub).expect("brc78_encrypt");
    assert_eq!(brc78_decrypt(&re_sealed, &buyer_sk).unwrap(), decrypted);
}

// ── 5. BRC-26 UHRP identifiers from CHIRP v1 vectors ──

#[test]
fn interop_05_brc26_uhrp_identifiers_from_chirp_vectors() {
    let chirp = read_fixture_json("standards/brc-167/chirp-v1.json");
    let vectors = chirp["vectors"].as_array().unwrap();
    assert_eq!(vectors.len(), 9);
    for v in vectors {
        let id = v["id"].as_str().unwrap();
        let expected = &v["expected"];
        if let Some(src) = v["input"].get("source").filter(|s| !s.is_null()) {
            let bytes = materialize_chirp_source(src);
            assert_eq!(bytes.len().to_string(), expected["logicalLength"].as_str().unwrap(), "{id}");
            let digest = encode_hex(&sha256(&bytes));
            assert_eq!(digest, expected["contentHash"].as_str().unwrap(), "{id}");
            if let Some(blob_id) = expected.get("blobIdentifier").and_then(Value::as_str) {
                assert_eq!(uhrp_url_for_bytes(&bytes), blob_id, "{id} blobIdentifier");
                assert_eq!(encode_hex(&uhrp_hash_from_url(blob_id).unwrap()), digest);
            }
        }
        if let Some(root_hex) = expected.get("rootBytes").and_then(Value::as_str) {
            let root_bytes = decode_hex(root_hex).unwrap();
            let root_hash = encode_hex(&sha256(&root_bytes));
            assert_eq!(root_hash, expected["rootHash"].as_str().unwrap(), "{id} rootHash");
            let root_id = expected["rootIdentifier"].as_str().unwrap();
            assert_eq!(uhrp_url_for_bytes(&root_bytes), root_id, "{id} rootIdentifier");
            assert_eq!(encode_hex(&uhrp_hash_from_url(root_id).unwrap()), root_hash);
        }
    }
}

// ── 6. Core protocol vectors (components/rust/vectors.json) ──

#[test]
fn interop_06_core_hash_and_malformed_beef_tx_vectors() {
    let vecs = read_fixture_json("rust/vectors.json");
    let cases = vecs["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 7);
    let mut checked = 0usize;
    for c in cases {
        let id = c["id"].as_str().unwrap();
        match c["request"]["op"].as_str().unwrap() {
            "hash" => {
                let data = decode_hex(c["request"]["hex"].as_str().unwrap()).unwrap();
                assert_eq!(encode_hex(&sha256(&data)), c["expected"]["sha256"].as_str().unwrap(), "{id}");
                checked += 1;
            }
            "beef" => {
                assert_eq!(c["expectedError"].as_bool(), Some(true));
                let data = decode_hex(c["request"]["hex"].as_str().unwrap()).unwrap();
                assert!(Beef::from_bytes(&data).is_err(), "{id}");
                checked += 1;
            }
            "transaction" => {
                assert_eq!(c["expectedError"].as_bool(), Some(true));
                let data = decode_hex(c["request"]["hex"].as_str().unwrap()).unwrap();
                assert!(Transaction::from_bytes(&data).is_err(), "{id}");
                checked += 1;
            }
            "script" => {
                // handcash-bitcoin only implements P2PKH verification, not a general Bitcoin Script VM.
            }
            other => panic!("unexpected vector op: {other}"),
        }
    }
    assert_eq!(checked, 3);
}

// ── 7. BRC-100 28-method contract surface & offline bridge conformance ──

#[test]
fn interop_07_brc100_28_methods_and_live_crypto_dispatch() {
    let _guard = PERM_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let contract = read_fixture_json("isi-4/brc100-contract.json");
    let methods = contract["methods"].as_object().unwrap();
    assert_eq!(methods.len(), 28);

    let (dir, svc, headers, identity_key) = setup_unlocked_app("brc100-28");

    // Public & auth methods
    let ver = call_brc100_auto_approve(&svc, "/getVersion", &headers, json!({}));
    assert_eq!(ver.status, 200, "{}", ver.body);
    assert!(serde_json::from_str::<Value>(&ver.body).unwrap()["version"].is_string());

    let net = call_brc100_auto_approve(&svc, "/getNetwork", &headers, json!({}));
    assert_eq!(net.status, 200, "{}", net.body);
    assert_eq!(serde_json::from_str::<Value>(&net.body).unwrap()["network"], "mainnet");

    let auth = call_brc100_auto_approve(&svc, "/isAuthenticated", &headers, json!({}));
    assert_eq!(auth.status, 200, "{}", auth.body);
    assert_eq!(serde_json::from_str::<Value>(&auth.body).unwrap()["authenticated"], true);

    let wait_auth = call_brc100_auto_approve(&svc, "/waitForAuthentication", &headers, json!({}));
    assert_eq!(wait_auth.status, 200, "{}", wait_auth.body);
    assert_eq!(serde_json::from_str::<Value>(&wait_auth.body).unwrap()["authenticated"], true);

    // getPublicKey (identityKey + BRC-43 protocol/keyID)
    let pk_id = call_brc100_auto_approve(&svc, "/getPublicKey", &headers, json!({ "identityKey": true }));
    assert_eq!(pk_id.status, 200, "{}", pk_id.body);
    assert_eq!(serde_json::from_str::<Value>(&pk_id.body).unwrap()["publicKey"], identity_key);

    let pk_deriv = call_brc100_auto_approve(
        &svc,
        "/getPublicKey",
        &headers,
        json!({ "protocolID": [2, "interop test"], "keyID": "k1", "counterparty": "self" }),
    );
    assert_eq!(pk_deriv.status, 200, "{}", pk_deriv.body);
    assert_eq!(serde_json::from_str::<Value>(&pk_deriv.body).unwrap()["publicKey"].as_str().unwrap().len(), 66);

    // encrypt / decrypt
    let plain: Vec<u8> = b"tpnil-brc100-encrypt".to_vec();
    let enc = call_brc100_auto_approve(
        &svc,
        "/encrypt",
        &headers,
        json!({ "plaintext": plain, "protocolID": [2, "interop test"], "keyID": "k1", "counterparty": "self" }),
    );
    assert_eq!(enc.status, 200, "{}", enc.body);
    let ciphertext = serde_json::from_str::<Value>(&enc.body).unwrap()["ciphertext"].clone();
    let dec = call_brc100_auto_approve(
        &svc,
        "/decrypt",
        &headers,
        json!({ "ciphertext": ciphertext, "protocolID": [2, "interop test"], "keyID": "k1", "counterparty": "self" }),
    );
    assert_eq!(dec.status, 200, "{}", dec.body);
    assert_eq!(serde_json::from_str::<Value>(&dec.body).unwrap()["plaintext"], json!(plain));

    // createHmac / verifyHmac
    let hmac_res = call_brc100_auto_approve(
        &svc,
        "/createHmac",
        &headers,
        json!({ "data": [1, 2, 3, 4], "protocolID": [2, "interop test"], "keyID": "k1", "counterparty": "self" }),
    );
    assert_eq!(hmac_res.status, 200, "{}", hmac_res.body);
    let hmac_val = serde_json::from_str::<Value>(&hmac_res.body).unwrap()["hmac"].clone();
    let vhmac = call_brc100_auto_approve(
        &svc,
        "/verifyHmac",
        &headers,
        json!({ "data": [1, 2, 3, 4], "hmac": hmac_val, "protocolID": [2, "interop test"], "keyID": "k1", "counterparty": "self" }),
    );
    assert_eq!(vhmac.status, 200, "{}", vhmac.body);
    assert_eq!(serde_json::from_str::<Value>(&vhmac.body).unwrap()["valid"], true);

    // createSignature / verifySignature
    let sig_res = call_brc100_auto_approve(
        &svc,
        "/createSignature",
        &headers,
        json!({ "data": [9, 8, 7], "protocolID": [2, "interop test"], "keyID": "k1", "counterparty": "anyone" }),
    );
    assert_eq!(sig_res.status, 200, "{}", sig_res.body);
    let sig_val = serde_json::from_str::<Value>(&sig_res.body).unwrap()["signature"].clone();
    let vsig = call_brc100_auto_approve(
        &svc,
        "/verifySignature",
        &headers,
        json!({ "data": [9, 8, 7], "signature": sig_val, "protocolID": [2, "interop test"], "keyID": "k1", "counterparty": "anyone", "forSelf": true }),
    );
    assert_eq!(vsig.status, 200, "{}", vsig.body);
    assert_eq!(serde_json::from_str::<Value>(&vsig.body).unwrap()["valid"], true);

    // revealCounterpartyKeyLinkage / revealSpecificKeyLinkage
    let peer = SecretKeyBytes::from_hex(&format!("{:064x}", 2)).unwrap().public_key_hex().unwrap();
    let verifier = SecretKeyBytes::from_hex(&format!("{:064x}", 3)).unwrap().public_key_hex().unwrap();
    let rcl = call_brc100_auto_approve(
        &svc,
        "/revealCounterpartyKeyLinkage",
        &headers,
        json!({ "counterparty": peer, "verifier": verifier }),
    );
    assert_eq!(rcl.status, 200, "{}", rcl.body);
    let rcl_v: Value = serde_json::from_str(&rcl.body).unwrap();
    for req_field in ["prover", "verifier", "counterparty", "revelationTime", "encryptedLinkage", "encryptedLinkageProof"] {
        assert!(rcl_v.get(req_field).is_some(), "missing {req_field} in revealCounterpartyKeyLinkage");
    }

    let rsl = call_brc100_auto_approve(
        &svc,
        "/revealSpecificKeyLinkage",
        &headers,
        json!({ "counterparty": peer, "verifier": verifier, "protocolID": [2, "interop test"], "keyID": "k1" }),
    );
    assert_eq!(rsl.status, 200, "{}", rsl.body);
    let rsl_v: Value = serde_json::from_str(&rsl.body).unwrap();
    for req_field in ["prover", "verifier", "counterparty", "protocolID", "keyID", "encryptedLinkage", "encryptedLinkageProof", "proofType"] {
        assert!(rsl_v.get(req_field).is_some(), "missing {req_field} in revealSpecificKeyLinkage");
    }

    // listOutputs / listActions
    let lo = call_brc100_auto_approve(&svc, "/listOutputs", &headers, json!({ "basket": "interop-basket" }));
    assert_eq!(lo.status, 200, "{}", lo.body);
    let lo_v: Value = serde_json::from_str(&lo.body).unwrap();
    assert!(lo_v.get("totalOutputs").is_some() && lo_v.get("outputs").is_some());

    let la = call_brc100_auto_approve(&svc, "/listActions", &headers, json!({ "labels": [] }));
    assert_eq!(la.status, 200, "{}", la.body);
    let la_v: Value = serde_json::from_str(&la.body).unwrap();
    assert!(la_v.get("totalActions").is_some() && la_v.get("actions").is_some());

    // Check remaining offline-safe methods are routed (never 404 UNKNOWN_ENDPOINT)
    for method in [
        "createAction",
        "signAction",
        "abortAction",
        "internalizeAction",
        "relinquishOutput",
        "listCertificates",
        "relinquishCertificate",
    ] {
        let r = call_brc100_auto_approve(&svc, &format!("/{method}"), &headers, json!({}));
        assert_ne!(r.status, 404, "{method} returned 404: {}", r.body);
    }

    svc.lock();
    let _ = std::fs::remove_dir_all(&dir);
}

// ── 8. BRC-100 listActions signed satoshis preservation ──

#[test]
fn interop_08_list_actions_signed_satoshis_preservation() {
    let _guard = PERM_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let clarification = read_fixture_json(
        "isi-4/brc100-list-actions-signed-value-clarification-20261112.json",
    );
    let codec_values: Vec<i64> = clarification["codecValues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_i64().unwrap())
        .collect();
    let predicate_tx = &clarification["actualPredicateInput"][0]["actions"][0];

    let (dir, svc, headers, identity_key) = setup_unlocked_app("list-actions-signed");
    let summary = svc.current_session_summary().expect("session summary");

    let mut txs = Vec::new();
    for (i, sats) in codec_values.iter().enumerate() {
        txs.push(json!({
            "created_at": "2026-01-02T03:04:05.006Z",
            "updated_at": "2026-01-02T03:04:05.006Z",
            "transactionId": (i + 1) as i64,
            "txid": format!("{:064x}", i + 1),
            "status": "completed",
            "isOutgoing": *sats < 0,
            "satoshis": *sats,
            "description": format!("signed-{sats}"),
            "version": 1,
            "lockTime": 0,
        }));
    }
    txs.push(json!({
        "created_at": "2026-01-02T03:04:05.006Z",
        "updated_at": "2026-01-02T03:04:05.006Z",
        "transactionId": 99,
        "txid": predicate_tx["txid"].as_str().unwrap(),
        "status": "unproven",
        "isOutgoing": true,
        "satoshis": predicate_tx["satoshis"].as_i64().unwrap(),
        "description": "predicate-tx",
        "version": 1,
        "lockTime": 0,
    }));

    let doc = json!({
        "brc": 38,
        "schema": "brc-38",
        "formatVersion": 1,
        "user": { "identityKey": identity_key },
        "tables": { "transactions": txs, "outputs": [], "outputBaskets": [] },
    });
    svc.engine
        .runtime_handle()
        .block_on(svc.engine.import_brc38(
            &summary.account_id,
            summary.generation,
            doc.to_string(),
        ))
        .expect("import signed tx rows via engine");

    let resp = call_brc100_auto_approve(&svc, "/listActions", &headers, json!({ "labels": [], "limit": 50 }));
    assert_eq!(resp.status, 200, "{}", resp.body);
    let body: Value = serde_json::from_str(&resp.body).unwrap();
    let actions = body["actions"].as_array().unwrap();
    let by_txid: HashMap<String, &Value> = actions
        .iter()
        .filter_map(|a| Some((a["txid"].as_str()?.to_string(), a)))
        .collect();

    for (i, sats) in codec_values.iter().enumerate() {
        let txid = format!("{:064x}", i + 1);
        let row = by_txid
            .get(&txid)
            .unwrap_or_else(|| panic!("missing txid {txid} ({sats}) in listActions: {}", resp.body));
        assert_eq!(
            row["satoshis"].as_i64(),
            Some(*sats),
            "signed satoshis mismatch for {txid}: got {:?}",
            row["satoshis"]
        );
    }
    let ptxid = predicate_tx["txid"].as_str().unwrap();
    let prow = by_txid.get(ptxid).expect("missing predicate tx in listActions");
    assert_eq!(prow["satoshis"].as_i64(), predicate_tx["satoshis"].as_i64());

    svc.lock();
    let _ = std::fs::remove_dir_all(&dir);
}

// ── 9. BRC-52 certificate lifecycle (isi-4/certificate-states-1.0.0.json) ──

#[test]
fn interop_09_brc52_certificate_acquire_list_prove_tamper_and_relinquish() {
    let _guard = PERM_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let cert_states = read_fixture_json("isi-4/certificate-states-1.0.0.json");
    assert_eq!(
        cert_states["schema"].as_str(),
        Some("tpnil-native-certificate-state-policy@1.0.0")
    );

    let (dir, svc, headers, subject_ik) = setup_unlocked_app("brc52-certs");
    let certifier_sk = SecretKeyBytes::from_hex(&format!("{:064x}", 7)).unwrap();
    let certifier_ik = certifier_sk.public_key_hex().unwrap();
    let certifier_kd = KeyDeriver::new(certifier_sk);
    let verifier_sk = SecretKeyBytes::from_hex(&format!("{:064x}", 9)).unwrap();
    let verifier_ik = verifier_sk.public_key_hex().unwrap();
    let verifier_kd = KeyDeriver::new(verifier_sk);

    let cert_type = BASE64.encode([7u8; 32]);
    let serial = BASE64.encode([9u8; 32]);
    let rev_txid = "aa".repeat(32);
    let revocation_outpoint = format!("{rev_txid}.0");

    // Encrypt two fields with random symmetric keys + wrap field keys for subject (BRC-52)
    let mut fields_map = serde_json::Map::new();
    let mut keyring_map = serde_json::Map::new();
    let mut sorted_fields: Vec<(&str, String)> = Vec::new();
    for (fname, fval, key_byte) in [
        ("email", "alice@example.com", 0x11u8),
        ("role", "member", 0x22u8),
    ] {
        let field_key = [key_byte; 32];
        let enc_val = handcash_primitives::keys::encrypt_brc2(&field_key, fval.as_bytes()).unwrap();
        let enc_val_b64 = BASE64.encode(&enc_val);
        let enc_key = certifier_kd
            .encrypt(
                (2, "certificate field encryption"),
                &format!("{serial} {fname}"),
                Counterparty::PublicKeyHex(subject_ik.clone()),
                &field_key,
            )
            .unwrap();
        fields_map.insert(fname.to_string(), json!(enc_val_b64));
        keyring_map.insert(fname.to_string(), json!(BASE64.encode(&enc_key)));
        sorted_fields.push((fname, enc_val_b64));
    }
    sorted_fields.sort_by(|a, b| a.0.cmp(b.0));

    // Build exact BRC-52 certificate preimage and sign with certifier's (2, "certificate signature") key
    let mut preimage = Vec::new();
    preimage.extend_from_slice(&BASE64.decode(&cert_type).unwrap());
    preimage.extend_from_slice(&BASE64.decode(&serial).unwrap());
    preimage.extend_from_slice(&decode_hex(&subject_ik).unwrap());
    preimage.extend_from_slice(&decode_hex(&certifier_ik).unwrap());
    preimage.extend_from_slice(&decode_hex(&rev_txid).unwrap());
    write_bitcoin_varint(&mut preimage, 0);
    write_bitcoin_varint(&mut preimage, sorted_fields.len() as u64);
    for (k, v) in &sorted_fields {
        write_bitcoin_varint(&mut preimage, k.len() as u64);
        preimage.extend_from_slice(k.as_bytes());
        write_bitcoin_varint(&mut preimage, v.len() as u64);
        preimage.extend_from_slice(v.as_bytes());
    }
    let sig_der = certifier_kd
        .create_signature(
            (2, "certificate signature"),
            &format!("{cert_type} {serial}"),
            Counterparty::Anyone,
            Some(&preimage),
            None,
        )
        .unwrap();
    let sig_hex = encode_hex(&sig_der);

    // 1. Negative: acquire-tampered-field must be rejected
    let mut tampered_fields = fields_map.clone();
    tampered_fields.insert("role".into(), json!("tampered"));
    let bad_tamper = call_brc100_auto_approve(
        &svc,
        "/acquireCertificate",
        &headers,
        json!({
            "type": cert_type,
            "serialNumber": serial,
            "subject": subject_ik,
            "certifier": certifier_ik,
            "revocationOutpoint": revocation_outpoint,
            "acquisitionProtocol": "direct",
            "fields": tampered_fields,
            "keyringForSubject": keyring_map,
            "signature": sig_hex,
        }),
    );
    assert_eq!(bad_tamper.status, 400, "tampered cert should be rejected: {}", bad_tamper.body);

    // 2. Negative: acquire-wrong-subject must be rejected
    let bad_subj = call_brc100_auto_approve(
        &svc,
        "/acquireCertificate",
        &headers,
        json!({
            "type": cert_type,
            "serialNumber": serial,
            "subject": verifier_ik,
            "certifier": certifier_ik,
            "revocationOutpoint": revocation_outpoint,
            "acquisitionProtocol": "direct",
            "fields": fields_map,
            "keyringForSubject": keyring_map,
            "signature": sig_hex,
        }),
    );
    assert_eq!(bad_subj.status, 400, "wrong-subject cert should be rejected: {}", bad_subj.body);

    // 3. Positive: direct acquisition succeeds
    let acq = call_brc100_auto_approve(
        &svc,
        "/acquireCertificate",
        &headers,
        json!({
            "type": cert_type,
            "serialNumber": serial,
            "subject": subject_ik,
            "certifier": certifier_ik,
            "revocationOutpoint": revocation_outpoint,
            "acquisitionProtocol": "direct",
            "fields": fields_map,
            "keyringForSubject": keyring_map,
            "signature": sig_hex,
        }),
    );
    assert_eq!(acq.status, 200, "acquireCertificate: {}", acq.body);

    // 4. listCertificates returns the acquired certificate
    let list = call_brc100_auto_approve(
        &svc,
        "/listCertificates",
        &headers,
        json!({ "certifiers": [certifier_ik], "types": [cert_type] }),
    );
    assert_eq!(list.status, 200, "listCertificates: {}", list.body);
    let list_v: Value = serde_json::from_str(&list.body).unwrap();
    assert_eq!(list_v["totalCertificates"], 1);

    // 5. proveCertificate selectively reveals ONLY 'role' to verifier
    let prove = call_brc100_auto_approve(
        &svc,
        "/proveCertificate",
        &headers,
        json!({
            "certificate": {
                "type": cert_type,
                "serialNumber": serial,
                "certifier": certifier_ik,
            },
            "fieldsToReveal": ["role"],
            "verifier": verifier_ik,
        }),
    );
    assert_eq!(prove.status, 200, "proveCertificate: {}", prove.body);
    let prove_v: Value = serde_json::from_str(&prove.body).unwrap();
    let kr = prove_v["keyringForVerifier"].as_object().expect("keyringForVerifier");
    assert!(kr.contains_key("role"));
    assert!(!kr.contains_key("email"));
    let wrapped_role_key = BASE64.decode(kr["role"].as_str().unwrap()).unwrap();
    let role_key = verifier_kd
        .decrypt(
            (2, "certificate field encryption"),
            &format!("{serial} role"),
            Counterparty::PublicKeyHex(subject_ik.clone()),
            &wrapped_role_key,
        )
        .expect("verifier decrypts revealed field key");
    let role_ct = BASE64.decode(fields_map["role"].as_str().unwrap()).unwrap();
    let role_plain = handcash_primitives::keys::decrypt_brc2(
        role_key.as_slice().try_into().unwrap(),
        &role_ct,
    )
    .expect("verifier decrypts revealed field value");
    assert_eq!(role_plain, b"member");

    // 6. relinquishCertificate removes it
    let rel = call_brc100_auto_approve(
        &svc,
        "/relinquishCertificate",
        &headers,
        json!({ "type": cert_type, "serialNumber": serial, "certifier": certifier_ik }),
    );
    assert_eq!(rel.status, 200, "relinquishCertificate: {}", rel.body);
    assert_eq!(serde_json::from_str::<Value>(&rel.body).unwrap()["relinquished"], true);

    let list_after = call_brc100_auto_approve(
        &svc,
        "/listCertificates",
        &headers,
        json!({ "certifiers": [certifier_ik], "types": [cert_type] }),
    );
    assert_eq!(serde_json::from_str::<Value>(&list_after.body).unwrap()["totalCertificates"], 0);

    svc.lock();
    let _ = std::fs::remove_dir_all(&dir);
}
