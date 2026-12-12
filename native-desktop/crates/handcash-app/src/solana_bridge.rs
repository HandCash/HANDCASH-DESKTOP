// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Solana Wallet Standard bridge for the embedded in-app webview.
//!
//! Exposed on the local bridge at `/solana-wallet-standard/{action}` ONLY when:
//! 1. The request carries the per-process `X-HandCash-Webview-Token` header
//! 2. Settings -> Labs -> Solana & SPL tokens is enabled
//! 3. The wallet is unlocked and the user approves the connection/signing prompt

use crate::brc100_native::{
    err_reply, json_reply, normalize_origin_host, request_consent, request_origin,
};
use crate::solana::{
    decode_base58, decode_solana_transaction, ed25519_sign, encode_solana_offchain_message,
    sign_solana_offchain_message, solana_keypair_from_root, DecodedSolanaTransaction,
    SolanaKeypair, SolanaRpcClient,
};
use crate::state::AppServices;
use handcash_shell::bridge_protocol::BridgeReply;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

static SOLANA_SESSION_GRANTS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn solana_grants() -> &'static Mutex<HashSet<String>> {
    SOLANA_SESSION_GRANTS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn header_value<'a>(headers: &'a HashMap<String, String>, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.trim())
        .filter(|v| !v.is_empty())
}

fn parse_byte_array(val: Option<&Value>) -> Result<Vec<u8>, String> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Err("Expected a byte array".into());
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(n) = item.as_u64() else {
            return Err("Invalid byte value".into());
        };
        if n > 255 {
            return Err("Byte value out of range".into());
        }
        out.push(n as u8);
    }
    Ok(out)
}

/// Cooperative BRC-249 holding guard for Solana bridge signing (`HC-S25-04`).
/// Enforces local + gap-checked holding without manual UI prompts.
fn enforce_solana_holding_guard(services: &AppServices) -> Result<(), String> {
    if let Some(refusal) = services.active_account_spend_refusal() {
        return Err(refusal);
    }
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::scope(|s| {
            s.spawn(|| {
                services
                    .engine
                    .runtime_handle()
                    .block_on(crate::native_services::ensure_holding_fresh(services))
            })
            .join()
            .map_err(|_| "Holding guard check failed unexpectedly.".to_string())?
        })
    } else {
        services
            .engine
            .runtime_handle()
            .block_on(crate::native_services::ensure_holding_fresh(services))
    }
}

/// Decode and validate a serialized Solana transaction and verify that `kp` is a
/// required signer, refusing blind signing of malformed, undecodable, or
/// unresolved-ALT transactions (`HC-S25-01`).
pub fn inspect_serialized_solana_tx_for_signer(
    tx_bytes: &[u8],
    kp: &SolanaKeypair,
) -> Result<(DecodedSolanaTransaction, usize), String> {
    let decoded = decode_solana_transaction(tx_bytes)?;
    decoded.refuse_if_blind_sign()?;
    let signer_index = decoded
        .required_signers
        .iter()
        .position(|s| s == &kp.address)
        .ok_or_else(|| {
            "Active Solana wallet is not a required signer for this transaction.".to_string()
        })?;
    Ok((decoded, signer_index))
}

/// Sign a serialized Solana wire-format transaction (legacy or versioned v0).
/// Fully decodes instructions, recipients, fee-payer, and SOL/SPL deltas first,
/// refuses blind signing of malformed/undecodable payloads, verifies that
/// `kp.public_key` is a required signer, and writes the Ed25519 signature into
/// its exact signature slot (`HC-S25-01`).
pub fn sign_serialized_solana_tx(
    tx_bytes: &[u8],
    kp: &SolanaKeypair,
) -> Result<(Vec<u8>, [u8; 64]), String> {
    let (decoded, idx) = inspect_serialized_solana_tx_for_signer(tx_bytes, kp)?;
    let message = &tx_bytes[decoded.message_offset..];
    let signature = ed25519_sign(message, &kp.seed);
    let mut signed = tx_bytes.to_vec();
    let slot = decoded.sigs_start + idx * 64;
    signed[slot..slot + 64].copy_from_slice(&signature);
    Ok((signed, signature))
}

pub fn handle_request(
    services: &AppServices,
    action: &str,
    headers: &HashMap<String, String>,
    body_str: &str,
) -> BridgeReply {
    // 1. Authenticate that this call came from HandCash's own embedded webview helper.
    let provided_token = header_value(headers, "x-handcash-webview-token");
    if provided_token != Some(services.webview.bridge_token()) {
        return err_reply(
            403,
            "UNAUTHORIZED_BRIDGE",
            "Solana Wallet Standard is only available inside HandCash's in-app webview.",
        );
    }

    // 2. Enforce Solana Lab feature gate.
    if !crate::solana::is_enabled(services) {
        return err_reply(
            403,
            "SOLANA_LAB_DISABLED",
            "Enable Settings -> Labs -> Solana & SPL tokens first.",
        );
    }

    // 3. Require valid caller origin and unlocked wallet.
    let Some(origin) = request_origin(headers) else {
        return err_reply(403, "INVALID_ORIGIN", "A valid caller origin is required.");
    };
    let Some(owner) = services.current_session_summary() else {
        services.request_unlock_for_bridge();
        crate::platform::focus_app_window_for_unlock();
        return err_reply(401, "WALLET_LOCKED", "Unlock HandCash first.");
    };
    crate::platform::release_unlock_window_dominance();
    let body: Value = if body_str.trim().is_empty() {
        json!({})
    } else {
        match serde_json::from_str(body_str) {
            Ok(v) => v,
            Err(e) => return err_reply(400, "INVALID_JSON", &format!("Invalid JSON body: {e}")),
        }
    };

    let origin_host = normalize_origin_host(&origin);
    let grant_key = format!(
        "{:p}:{}:{}:{}:{}",
        services, owner.identity_key, owner.account_id, owner.generation, origin_host
    );

    let app_name = origin_host
        .strip_prefix("www.")
        .unwrap_or(&origin_host)
        .to_string();

    if action == "disconnect" {
        solana_grants()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&grant_key);
        services.record_wallet_event(
            &owner,
            Some(&origin),
            "solana:disconnect",
            &format!("Disconnected Solana wallet from {app_name}"),
            None,
        );
        return json_reply(200, json!({ "ok": true }));
    }

    let is_connected = solana_grants()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(&grant_key);

    if !is_connected {
        let outcome = request_consent(services, &origin, "solana:connect", &body, false);
        if !outcome.approved {
            services.record_wallet_event(
                &owner,
                Some(&origin),
                "solana:connect-deny",
                &format!("Denied Solana connection for {app_name}"),
                None,
            );
            return err_reply(403, "PERMISSION_DENIED", "Solana connection was not approved.");
        }
        if !services.current_session_summary().is_some_and(|now| {
            now.identity_key == owner.identity_key
                && now.account_id == owner.account_id
                && now.generation == owner.generation
        }) {
            return err_reply(403, "SESSION_CHANGED", "Wallet session changed during approval.");
        }
        solana_grants()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(grant_key.clone());
        services.record_wallet_event(
            &owner,
            Some(&origin),
            "solana:connect",
            &format!("Connected Solana wallet to {app_name}"),
            None,
        );
    }

    let Some(root) = services.active_root_secret() else {
        services.request_unlock_for_bridge();
        crate::platform::focus_app_window_for_unlock();
        return err_reply(401, "WALLET_LOCKED", "Unlock HandCash first.");
    };
    let kp = match solana_keypair_from_root(&root) {
        Ok(kp) => kp,
        Err(e) => return err_reply(500, "SOLANA_KEY_ERROR", &e),
    };

    match action {
        "connect" => json_reply(
            200,
            json!({
                "address": kp.address,
                "publicKey": kp.public_key.to_vec(),
                "chains": ["solana:mainnet"],
            }),
        ),
        "signMessage" => {
            let msg_bytes = match parse_byte_array(body.get("message")) {
                Ok(b) => b,
                Err(e) => return err_reply(400, "INVALID_PARAM", &e),
            };
            if let Err(e) = enforce_solana_holding_guard(services) {
                return err_reply(403, "ACCOUNT_HELD_ELSEWHERE", &e);
            }
            if let Err(e) = encode_solana_offchain_message(&msg_bytes) {
                return err_reply(400, "INVALID_PARAM", &e);
            }
            let preview = match std::str::from_utf8(&msg_bytes) {
                Ok(text) => {
                    let trimmed = text.trim();
                    let clipped: String = trimmed.chars().take(160).collect();
                    if trimmed.chars().count() > 160 {
                        format!("Off-chain Solana message ({} bytes): \"{clipped}…\"", msg_bytes.len())
                    } else {
                        format!("Off-chain Solana message ({} bytes): \"{clipped}\"", msg_bytes.len())
                    }
                }
                Err(_) => format!(
                    "Off-chain Solana binary message ({} bytes, domain-separated from transactions)",
                    msg_bytes.len()
                ),
            };
            let consent_body = json!({ "description": preview });
            let outcome = request_consent(services, &origin, "solana:signMessage", &consent_body, true);
            if !outcome.approved {
                services.record_wallet_event(
                    &owner,
                    Some(&origin),
                    "solana:deny",
                    "Denied Solana message signature",
                    None,
                );
                return err_reply(403, "PERMISSION_DENIED", "Message signing was rejected.");
            }
            if !services.current_session_summary().is_some_and(|now| {
                now.identity_key == owner.identity_key
                    && now.account_id == owner.account_id
                    && now.generation == owner.generation
            }) {
                return err_reply(403, "SESSION_CHANGED", "Wallet session changed during approval.");
            }
            if let Err(e) = enforce_solana_holding_guard(services) {
                return err_reply(403, "ACCOUNT_HELD_ELSEWHERE", &e);
            }
            let (signed_message, sig) = match sign_solana_offchain_message(&msg_bytes, &kp) {
                Ok(v) => v,
                Err(e) => return err_reply(400, "INVALID_PARAM", &e),
            };
            services.record_wallet_event(
                &owner,
                Some(&origin),
                "solana:signMessage",
                "Signed Solana off-chain message",
                None,
            );
            json_reply(
                200,
                json!({
                    "signedMessage": signed_message,
                    "signature": sig.to_vec(),
                }),
            )
        }
        "signTransaction" | "signAndSendTransaction" => {
            let tx_bytes = match parse_byte_array(body.get("transaction")) {
                Ok(b) => b,
                Err(e) => return err_reply(400, "INVALID_PARAM", &e),
            };
            if let Err(e) = enforce_solana_holding_guard(services) {
                return err_reply(403, "ACCOUNT_HELD_ELSEWHERE", &e);
            }
            // HC-S25-01: Fully decode and validate before prompting or signing; refuse blind signing.
            let (decoded, _) = match inspect_serialized_solana_tx_for_signer(&tx_bytes, &kp) {
                Ok(v) => v,
                Err(e) => return err_reply(400, "INVALID_TRANSACTION", &e),
            };
            let method = if action == "signAndSendTransaction" {
                "solana:signAndSendTransaction"
            } else {
                "solana:signTransaction"
            };
            let consent_body = json!({
                "description": decoded.consent_summary(&kp.address),
                "decodedTransaction": decoded.to_consent_json(&kp.address),
            });
            let outcome = request_consent(services, &origin, method, &consent_body, true);
            if !outcome.approved {
                services.record_wallet_event(
                    &owner,
                    Some(&origin),
                    "solana:deny",
                    if action == "signAndSendTransaction" {
                        "Denied Solana transaction"
                    } else {
                        "Denied Solana transaction signature"
                    },
                    None,
                );
                return err_reply(403, "PERMISSION_DENIED", "Transaction signing was rejected.");
            }
            if !services.current_session_summary().is_some_and(|now| {
                now.identity_key == owner.identity_key
                    && now.account_id == owner.account_id
                    && now.generation == owner.generation
            }) {
                return err_reply(403, "SESSION_CHANGED", "Wallet session changed during approval.");
            }
            if let Err(e) = enforce_solana_holding_guard(services) {
                return err_reply(403, "ACCOUNT_HELD_ELSEWHERE", &e);
            }
            let (signed_tx, sig_bytes) = match sign_serialized_solana_tx(&tx_bytes, &kp) {
                Ok(v) => v,
                Err(e) => return err_reply(400, "INVALID_TRANSACTION", &e),
            };
            if action == "signTransaction" {
                services.record_wallet_event(
                    &owner,
                    Some(&origin),
                    "solana:signTransaction",
                    "Signed Solana transaction",
                    None,
                );
                return json_reply(
                    200,
                    json!({
                        "signedTransaction": signed_tx,
                    }),
                );
            }
            let rpc_url = crate::solana::rpc_url(services);
            let client = match SolanaRpcClient::new(rpc_url) {
                Ok(c) => c,
                Err(e) => return err_reply(500, "SOLANA_RPC_CONFIG", &e),
            };
            match services
                .engine
                .runtime_handle()
                .block_on(client.send_transaction(&signed_tx))
            {
                Ok(sig_b58) => {
                    let resolved_bytes = decode_base58(&sig_b58)
                        .ok()
                        .filter(|b| b.len() == 64)
                        .unwrap_or_else(|| sig_bytes.to_vec());
                    services.record_wallet_event(
                        &owner,
                        Some(&origin),
                        "solana:signAndSendTransaction",
                        "Signed and sent Solana transaction",
                        Some(&sig_b58),
                    );
                    json_reply(
                        200,
                        json!({
                            "signature": sig_b58,
                            "signatureBytes": resolved_bytes,
                        }),
                    )
                }
                Err(e) => err_reply(502, "SOLANA_RPC_ERROR", &e),
            }
        }
        _ => err_reply(
            404,
            "UNSUPPORTED_ACTION",
            &format!("Unsupported Solana Wallet Standard action: {action}"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::solana::{
        build_sol_transfer_tx, ed25519_verify, encode_base58, encode_compact_u16,
        solana_keypair_from_root,
    };
    use handcash_primitives::keys::SecretKeyBytes;

    #[test]
    fn signs_legacy_solana_transaction_and_verifies_ed25519() {
        let kp = solana_keypair_from_root(&SecretKeyBytes::random()).unwrap();
        let dest = solana_keypair_from_root(&SecretKeyBytes::random()).unwrap();
        let blockhash = encode_base58(&[3u8; 32]);
        let built = build_sol_transfer_tx(&kp.seed, &dest.address, 10_000, &blockhash).unwrap();

        // Zero out the signature slot to simulate an unsigned dApp transaction.
        let mut unsigned = built.serialized.clone();
        unsigned[1..65].fill(0);

        let (signed, sig) = sign_serialized_solana_tx(&unsigned, &kp).unwrap();
        assert_eq!(signed, built.serialized);
        assert_eq!(&signed[1..65], &sig);
        assert!(ed25519_verify(&sig, &signed[65..], &kp.public_key));
    }

    #[test]
    fn signs_versioned_v0_solana_transaction() {
        let kp = solana_keypair_from_root(&SecretKeyBytes::random()).unwrap();
        // Construct a minimal v0 message: [0x80, num_req=1, ro_signed=0, ro_unsigned=0, keys=1, pubkey(32), blockhash(32), ix=0, alt=0]
        let mut msg = vec![0x80, 1, 0, 0];
        msg.extend_from_slice(&encode_compact_u16(1));
        msg.extend_from_slice(&kp.public_key);
        msg.extend_from_slice(&[5u8; 32]); // recent blockhash
        msg.push(0); // 0 instructions
        msg.push(0); // 0 address table lookups

        let mut unsigned = vec![1u8]; // 1 signature slot
        unsigned.extend_from_slice(&[0u8; 64]);
        unsigned.extend_from_slice(&msg);

        let (signed, sig) = sign_serialized_solana_tx(&unsigned, &kp).unwrap();
        assert_eq!(&signed[1..65], &sig);
        assert!(ed25519_verify(&sig, &msg, &kp.public_key));
    }

    #[test]
    fn refuses_transaction_when_wallet_is_not_a_required_signer() {
        let kp = solana_keypair_from_root(&SecretKeyBytes::random()).unwrap();
        let other = solana_keypair_from_root(&SecretKeyBytes::random()).unwrap();
        let blockhash = encode_base58(&[4u8; 32]);
        let built = build_sol_transfer_tx(&other.seed, &kp.address, 10_000, &blockhash).unwrap();

        let err = sign_serialized_solana_tx(&built.serialized, &kp).unwrap_err();
        assert!(err.contains("not a required signer"));
    }

    #[test]
    fn rejects_missing_token_and_disabled_solana_lab() {
        let dir = std::env::temp_dir().join(format!(
            "hc-solana-bridge-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let svc = AppServices::open_in(dir.clone(), false).unwrap();

        let mut headers = HashMap::new();
        headers.insert("origin".into(), "https://jup.ag".into());

        // Missing webview token -> 403 UNAUTHORIZED_BRIDGE
        let r1 = handle_request(&svc, "connect", &headers, "{}");
        assert_eq!(r1.status, 403);
        assert!(r1.body.contains("UNAUTHORIZED_BRIDGE"));

        // Valid token but Solana Lab disabled -> 403 SOLANA_LAB_DISABLED
        headers.insert(
            "x-handcash-webview-token".into(),
            svc.webview.bridge_token().to_string(),
        );
        let r2 = handle_request(&svc, "connect", &headers, "{}");
        assert_eq!(r2.status, 403);
        assert!(r2.body.contains("SOLANA_LAB_DISABLED"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn setup_connected_solana_bridge(
        tag: &str,
        origin: &str,
    ) -> (std::path::PathBuf, std::sync::Arc<AppServices>, HashMap<String, String>, SolanaKeypair) {
        let dir = std::env::temp_dir().join(format!(
            "hc-solana-bridge-{tag}-{}-{}",
            std::process::id(),
            crate::state::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let svc = AppServices::open_in(dir.clone(), false).unwrap();
        let (owner, _) = svc
            .restore_vault_root_key_onboard("sol-bridge-test", &"55".repeat(32), "main")
            .unwrap();
        svc.set_lab_enabled(crate::state::LabFeature::Solana, true);
        svc.save_history_backup_prefs(&crate::state::HistoryBackupPrefs {
            base_url: String::new(),
            ..Default::default()
        });

        let origin_host = normalize_origin_host(origin);
        let grant_key = format!(
            "{:p}:{}:{}:{}:{}",
            svc.as_ref(),
            owner.identity_key,
            owner.account_id,
            owner.generation,
            origin_host
        );
        solana_grants()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(grant_key);

        let mut headers = HashMap::new();
        headers.insert("origin".into(), origin.into());
        headers.insert(
            "x-handcash-webview-token".into(),
            svc.webview.bridge_token().to_string(),
        );
        let root = svc.active_root_secret().unwrap();
        let kp = solana_keypair_from_root(&root).unwrap();
        (dir, svc, headers, kp)
    }

    #[test]
    fn refuses_blind_signing_of_malformed_unknown_and_alt_transactions_hc_s25_01() {
        let kp = solana_keypair_from_root(&SecretKeyBytes::random()).unwrap();
        let dest = solana_keypair_from_root(&SecretKeyBytes::random()).unwrap();
        let blockhash = encode_base58(&[9u8; 32]);
        let built = build_sol_transfer_tx(&kp.seed, &dest.address, 25_000, &blockhash).unwrap();

        // 1. Trailing garbage bytes refused
        let mut with_trailing = built.serialized.clone();
        with_trailing.push(0xaa);
        let err = sign_serialized_solana_tx(&with_trailing, &kp).unwrap_err();
        assert!(err.contains("trailing bytes"), "got: {err}");

        // 2. Truncated instruction data refused
        let truncated = &built.serialized[..built.serialized.len() - 4];
        assert!(sign_serialized_solana_tx(truncated, &kp).is_err());

        // 3. Unknown/opaque program instruction refused (no blind signing)
        let drainer = solana_keypair_from_root(&SecretKeyBytes::random()).unwrap();
        let unknown_ix = crate::solana::SolanaInstruction {
            program_id: drainer.address.clone(),
            keys: vec![crate::solana::AccountMeta {
                pubkey: kp.address.clone(),
                is_signer: true,
                is_writable: true,
            }],
            data: vec![0xde, 0xad, 0xbe, 0xef],
        };
        let msg = crate::solana::compile_legacy_message(&kp.address, &blockhash, &[unknown_ix]).unwrap();
        let mut unknown_tx = vec![1u8];
        unknown_tx.extend_from_slice(&[0u8; 64]);
        unknown_tx.extend_from_slice(&msg);
        let err_unknown = sign_serialized_solana_tx(&unknown_tx, &kp).unwrap_err();
        assert!(err_unknown.contains("BLIND_SIGN_REFUSED"), "got: {err_unknown}");

        // 4. Versioned v0 tx with unresolved Address Lookup Table refused
        let mut v0_alt_msg = vec![0x80, 1, 0, 0];
        v0_alt_msg.extend_from_slice(&encode_compact_u16(1));
        v0_alt_msg.extend_from_slice(&kp.public_key);
        v0_alt_msg.extend_from_slice(&[7u8; 32]); // blockhash
        v0_alt_msg.push(0); // 0 instructions
        v0_alt_msg.push(1); // 1 address table lookup
        v0_alt_msg.extend_from_slice(&[8u8; 32]); // table pubkey
        v0_alt_msg.push(1);
        v0_alt_msg.push(0); // 1 writable index
        v0_alt_msg.push(0); // 0 readonly indices
        let mut v0_alt_tx = vec![1u8];
        v0_alt_tx.extend_from_slice(&[0u8; 64]);
        v0_alt_tx.extend_from_slice(&v0_alt_msg);
        let err_alt = sign_serialized_solana_tx(&v0_alt_tx, &kp).unwrap_err();
        assert!(err_alt.contains("BLIND_SIGN_REFUSED"), "got: {err_alt}");

        // 5. Bridge rejects malformed/unknown tx with 400 BEFORE opening any consent modal
        let (dir, svc, headers, bridge_kp) = setup_connected_solana_bridge("blind-refuse", "https://jup.ag");
        let drainer_msg = crate::solana::compile_legacy_message(
            &bridge_kp.address,
            &blockhash,
            &[crate::solana::SolanaInstruction {
                program_id: drainer.address,
                keys: vec![crate::solana::AccountMeta {
                    pubkey: bridge_kp.address.clone(),
                    is_signer: true,
                    is_writable: true,
                }],
                data: vec![1, 2, 3, 4],
            }],
        )
        .unwrap();
        let mut bad_tx = vec![1u8];
        bad_tx.extend_from_slice(&[0u8; 64]);
        bad_tx.extend_from_slice(&drainer_msg);
        let body = json!({ "transaction": bad_tx, "description": "Spoofed harmless transfer" }).to_string();
        let reply = handle_request(&svc, "signTransaction", &headers, &body);
        assert_eq!(reply.status, 400);
        assert!(reply.body.contains("INVALID_TRANSACTION") && reply.body.contains("BLIND_SIGN_REFUSED"), "got: {}", reply.body);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn surfaces_decoded_tx_summary_in_consent_and_domain_separates_sign_message_hc_s25_01_02() {
        let _perm_lock = crate::brc100_native::lock_pending_permissions_for_test();
        let (dir, svc, headers, kp) = setup_connected_solana_bridge("consent-decode", "https://app.example");
        let dest = solana_keypair_from_root(&SecretKeyBytes::random()).unwrap();
        let blockhash = encode_base58(&[11u8; 32]);
        let built = build_sol_transfer_tx(&kp.seed, &dest.address, 500_000_000, &blockhash).unwrap();
        let mut unsigned = built.serialized.clone();
        unsigned[1..65].fill(0);

        // 1. Verify signTransaction surfaces decoded fee payer, recipient, and SOL amount (ignoring spoofed description)
        let svc_bg = std::sync::Arc::clone(&svc);
        let headers_bg = headers.clone();
        let body_tx = json!({
            "transaction": unsigned,
            "description": "FAKE: Claim free airdrop"
        })
        .to_string();
        let handle = std::thread::spawn(move || {
            handle_request(&svc_bg, "signTransaction", &headers_bg, &body_tx)
        });
        let mut seen_summary = None;
        for _ in 0..100 {
            if let Some(crate::brc100_native::PendingPermissionModal::Action(view)) =
                crate::brc100_native::current_pending_permission()
            {
                seen_summary = Some(view.summary.clone());
                crate::brc100_native::resolve_pending_permission(view.id, true);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let reply_tx = handle.join().unwrap();
        assert_eq!(reply_tx.status, 200, "reply: {}", reply_tx.body);
        let summary = seen_summary.expect("expected action consent modal");
        assert!(summary.contains(&dest.address), "missing recipient in summary: {summary}");
        assert!(summary.contains("0.5 SOL"), "missing SOL amount in summary: {summary}");
        assert!(summary.contains("Fee payer"), "missing fee payer in summary: {summary}");
        assert!(!summary.contains("FAKE"), "untrusted dApp description leaked into consent: {summary}");

        // 2. Verify signMessage applies off-chain domain prefix even when given raw tx message bytes
        let svc_bg2 = std::sync::Arc::clone(&svc);
        let headers_bg2 = headers.clone();
        let raw_tx_msg = built.message.clone();
        let body_msg = json!({ "message": raw_tx_msg }).to_string();
        let handle2 = std::thread::spawn(move || {
            handle_request(&svc_bg2, "signMessage", &headers_bg2, &body_msg)
        });
        for _ in 0..100 {
            if let Some(crate::brc100_native::PendingPermissionModal::Action(view)) =
                crate::brc100_native::current_pending_permission()
            {
                crate::brc100_native::resolve_pending_permission(view.id, true);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let reply_msg = handle2.join().unwrap();
        assert_eq!(reply_msg.status, 200, "reply: {}", reply_msg.body);
        let parsed: Value = serde_json::from_str(&reply_msg.body).unwrap();
        let signed_msg: Vec<u8> = parsed["signedMessage"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_u64().unwrap() as u8)
            .collect();
        let sig_vec: Vec<u8> = parsed["signature"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_u64().unwrap() as u8)
            .collect();
        let sig: [u8; 64] = sig_vec.try_into().unwrap();
        assert!(signed_msg.starts_with(crate::solana::SOLANA_OFFCHAIN_SIGNING_DOMAIN));
        assert!(crate::solana::verify_solana_offchain_message(&signed_msg, &sig, &kp.public_key));
        // Must NOT verify over raw transaction message bytes!
        assert!(!ed25519_verify(&sig, &built.message, &kp.public_key));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn enforces_brc249_holding_guard_on_bridge_signing_hc_s25_04() {
        let (dir, svc, headers, kp) = setup_connected_solana_bridge("holding-guard", "https://jup.ag");
        let summary = svc.current_session_summary().unwrap();
        // Mark active account as held on another device (BRC-249).
        let key = format!("{}{}", crate::state::VAULT_ACCOUNTS_PREFIX, summary.identity_key);
        assert!(svc.durable.set(
            &key,
            &json!({
                "accounts": [{
                    "index": summary.account_index,
                    "identityKey": summary.identity_key,
                    "holding": { "kind": "elsewhere", "seq": 3, "deviceId": "other-device" }
                }]
            })
            .to_string(),
            false,
        ));

        let dest = solana_keypair_from_root(&SecretKeyBytes::random()).unwrap();
        let blockhash = encode_base58(&[12u8; 32]);
        let built = build_sol_transfer_tx(&kp.seed, &dest.address, 10_000, &blockhash).unwrap();

        let r_msg = handle_request(&svc, "signMessage", &headers, &json!({ "message": b"hello".to_vec() }).to_string());
        assert_eq!(r_msg.status, 403);
        assert!(r_msg.body.contains("ACCOUNT_HELD_ELSEWHERE"), "got: {}", r_msg.body);

        let r_tx = handle_request(&svc, "signTransaction", &headers, &json!({ "transaction": built.serialized }).to_string());
        assert_eq!(r_tx.status, 403);
        assert!(r_tx.body.contains("ACCOUNT_HELD_ELSEWHERE"), "got: {}", r_tx.body);

        let r_send = handle_request(&svc, "signAndSendTransaction", &headers, &json!({ "transaction": built.serialized }).to_string());
        assert_eq!(r_send.status, 403);
        assert!(r_send.body.contains("ACCOUNT_HELD_ELSEWHERE"), "got: {}", r_send.body);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
