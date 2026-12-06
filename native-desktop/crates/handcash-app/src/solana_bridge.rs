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
    decode_base58, ed25519_sign, solana_keypair_from_root, SolanaKeypair, SolanaRpcClient,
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

fn read_compact_u16(bytes: &[u8], offset: &mut usize) -> Result<usize, String> {
    let mut val: usize = 0;
    let mut shift: u32 = 0;
    for i in 0..3 {
        let b = *bytes
            .get(*offset)
            .ok_or_else(|| "Truncated Solana compact-u16".to_string())?;
        *offset += 1;
        val |= ((b & 0x7f) as usize) << shift;
        if (b & 0x80) == 0 {
            if i > 0 && b == 0 {
                return Err("Non-canonical compact-u16".into());
            }
            return Ok(val);
        }
        shift += 7;
    }
    Err("Invalid Solana compact-u16".into())
}

/// Sign a serialized Solana wire-format transaction (legacy or versioned v0).
/// Verifies that `kp.public_key` is one of the required signers in the message
/// header and writes the Ed25519 signature into its exact signature slot.
pub fn sign_serialized_solana_tx(
    tx_bytes: &[u8],
    kp: &SolanaKeypair,
) -> Result<(Vec<u8>, [u8; 64]), String> {
    if tx_bytes.len() < 68 {
        return Err("Solana transaction is too short.".into());
    }
    let mut off = 0usize;
    let sig_count = read_compact_u16(tx_bytes, &mut off)?;
    if sig_count == 0 || sig_count > 64 {
        return Err("Invalid Solana signature count.".into());
    }
    let sigs_start = off;
    let sigs_end = sigs_start
        .checked_add(sig_count * 64)
        .ok_or_else(|| "Solana signature section overflow.".to_string())?;
    if sigs_end >= tx_bytes.len() {
        return Err("Truncated Solana transaction signatures.".into());
    }
    let message = &tx_bytes[sigs_end..];
    let mut msg_off = 0usize;
    let first = *message
        .first()
        .ok_or_else(|| "Empty Solana transaction message.".to_string())?;
    // Versioned transaction prefix: high bit set (0x80 => v0)
    if (first & 0x80) != 0 {
        let version = first & 0x7f;
        if version != 0 {
            return Err(format!("Unsupported Solana transaction version v{version}."));
        }
        msg_off += 1;
    }
    if message.len() < msg_off + 3 {
        return Err("Truncated Solana message header.".into());
    }
    let num_required_signatures = message[msg_off] as usize;
    msg_off += 3; // num_required_signatures, num_readonly_signed, num_readonly_unsigned
    if num_required_signatures == 0 || num_required_signatures > sig_count {
        return Err("Mismatched Solana signature header.".into());
    }
    let key_count = read_compact_u16(message, &mut msg_off)?;
    if key_count < num_required_signatures {
        return Err("Solana message has fewer account keys than required signers.".into());
    }
    let keys_end = msg_off
        .checked_add(key_count * 32)
        .ok_or_else(|| "Solana account keys overflow.".to_string())?;
    if keys_end > message.len() {
        return Err("Truncated Solana account keys.".into());
    }

    let mut signer_index: Option<usize> = None;
    for i in 0..num_required_signatures {
        let start = msg_off + i * 32;
        if &message[start..start + 32] == kp.public_key.as_slice() {
            signer_index = Some(i);
            break;
        }
    }
    let Some(idx) = signer_index else {
        return Err("Active Solana wallet is not a required signer for this transaction.".into());
    };

    let signature = ed25519_sign(message, &kp.seed);
    let mut signed = tx_bytes.to_vec();
    let slot = sigs_start + idx * 64;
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
        return err_reply(401, "WALLET_LOCKED", "Unlock HandCash first.");
    };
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
            let outcome = request_consent(services, &origin, "solana:signMessage", &body, true);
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
            let sig = ed25519_sign(&msg_bytes, &kp.seed);
            services.record_wallet_event(
                &owner,
                Some(&origin),
                "solana:signMessage",
                "Signed Solana message",
                None,
            );
            json_reply(
                200,
                json!({
                    "signedMessage": msg_bytes,
                    "signature": sig.to_vec(),
                }),
            )
        }
        "signTransaction" | "signAndSendTransaction" => {
            let tx_bytes = match parse_byte_array(body.get("transaction")) {
                Ok(b) => b,
                Err(e) => return err_reply(400, "INVALID_PARAM", &e),
            };
            let method = if action == "signAndSendTransaction" {
                "solana:signAndSendTransaction"
            } else {
                "solana:signTransaction"
            };
            let outcome = request_consent(services, &origin, method, &body, true);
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
}
