// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Protocol commands: `crypto` (BRC-42/43) and `brc100` (raw bridge caller).

use crate::bridge::{BridgeClient, CliError};
use crate::output::Printer;
use serde_json::{json, Value};
use std::fs;

pub const KNOWN_BRC100_METHODS: &[(&str, &str)] = &[
    ("health", "Check bridge health and version"),
    ("getVersion", "Return BRC-100 bridge version"),
    ("getNetwork", "Return active network (mainnet/testnet)"),
    ("isAuthenticated", "Check whether wallet is unlocked"),
    ("waitForAuthentication", "Verify wallet authentication"),
    ("getHeight", "Return synced chain tip height"),
    ("getHeaderForHeight", "Fetch 80-byte block header hex"),
    ("getBalance", "Return spendable/pending/total satoshis"),
    ("getPublicKey", "Fetch identity key or derive BRC-42 public key"),
    ("createSignature", "Sign bytes with derived key"),
    ("verifySignature", "Verify signature with derived key"),
    ("createHmac", "Compute BRC-42/43 HMAC"),
    ("verifyHmac", "Verify BRC-42/43 HMAC"),
    ("encrypt", "Encrypt plaintext bytes"),
    ("decrypt", "Decrypt ciphertext bytes"),
    ("listOutputs", "List outputs in a wallet basket"),
    ("relinquishOutput", "Stop tracking an output in a basket"),
    ("listActions", "List wallet actions/transactions"),
    ("listCertificates", "List BRC-52 certificates"),
    ("listBntAssets", "List BNT token balances"),
    ("listCountersignedAssets", "List countersigned IPT assets"),
    ("createAction", "Create and optionally broadcast a transaction"),
    ("signAction", "Sign a previously drafted action"),
    ("internalizeAction", "Internalize an incoming AtomicBEEF transaction"),
];

pub fn run_brc100(args: &[String], client: &BridgeClient, printer: Printer) -> Result<(), CliError> {
    let sub = args.first().map(String::as_str).unwrap_or("methods");
    match sub {
        "methods" => {
            let rows: Vec<Vec<String>> = KNOWN_BRC100_METHODS
                .iter()
                .map(|(m, d)| vec![(*m).to_string(), (*d).to_string()])
                .collect();
            printer.table(&["METHOD", "DESCRIPTION"], &rows, "");
            Ok(())
        }
        "call" => {
            let method = args
                .get(1)
                .ok_or_else(|| CliError::usage("Usage: handcash brc100 call <method> [--data JSON | --file PATH]"))?;
            let mut data_str: Option<String> = None;
            let mut file_path: Option<String> = None;
            let mut i = 2;
            while i < args.len() {
                match args[i].as_str() {
                    "--data" | "-d" => {
                        data_str = Some(
                            args.get(i + 1)
                                .ok_or_else(|| CliError::usage("Missing value for --data"))?
                                .clone(),
                        );
                        i += 2;
                    }
                    "--file" => {
                        file_path = Some(
                            args.get(i + 1)
                                .ok_or_else(|| CliError::usage("Missing value for --file"))?
                                .clone(),
                        );
                        i += 2;
                    }
                    other => return Err(CliError::usage(format!("Unknown flag '{other}' for brc100 call"))),
                }
            }
            let body: Value = if let Some(path) = file_path {
                let raw = fs::read_to_string(&path)
                    .map_err(|e| CliError::runtime(format!("Failed to read {path}: {e}")))?;
                serde_json::from_str(&raw)
                    .map_err(|e| CliError::usage(format!("Invalid JSON in {path}: {e}")))?
            } else if let Some(raw) = data_str {
                serde_json::from_str(&raw)
                    .map_err(|e| CliError::usage(format!("Invalid --data JSON: {e}")))?
            } else {
                json!({})
            };
            let res = client.call(method, body)?;
            printer.print_json(&res);
            Ok(())
        }
        other => Err(CliError::usage(format!("Unknown brc100 subcommand '{other}'"))),
    }
}

pub fn run_crypto(args: &[String], client: &BridgeClient, printer: Printer) -> Result<(), CliError> {
    let sub = args
        .first()
        .map(String::as_str)
        .ok_or_else(|| CliError::usage("Usage: handcash crypto <pubkey|sign|verify|hmac|encrypt|decrypt> [flags]"))?;

    let mut identity = false;
    let mut protocol: Option<(u8, String)> = None;
    let mut key_id: Option<String> = None;
    let mut counterparty: Option<String> = None;
    let mut for_self = false;
    let mut data_bytes: Option<Vec<u8>> = None;
    let mut sig_bytes: Option<Vec<u8>> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--identity" => {
                identity = true;
                i += 1;
            }
            "--for-self" => {
                for_self = true;
                i += 1;
            }
            "--protocol" => {
                let raw = args.get(i + 1).ok_or_else(|| CliError::usage("Missing value for --protocol"))?;
                protocol = Some(parse_protocol_arg(raw)?);
                i += 2;
            }
            "--key-id" => {
                key_id = Some(
                    args.get(i + 1)
                        .ok_or_else(|| CliError::usage("Missing value for --key-id"))?
                        .clone(),
                );
                i += 2;
            }
            "--counterparty" => {
                counterparty = Some(
                    args.get(i + 1)
                        .ok_or_else(|| CliError::usage("Missing value for --counterparty"))?
                        .clone(),
                );
                i += 2;
            }
            "--data" => {
                let v = args.get(i + 1).ok_or_else(|| CliError::usage("Missing value for --data"))?;
                data_bytes = Some(v.as_bytes().to_vec());
                i += 2;
            }
            "--hex" => {
                let v = args.get(i + 1).ok_or_else(|| CliError::usage("Missing value for --hex"))?;
                let decoded = hex::decode(v.trim())
                    .map_err(|e| CliError::usage(format!("Invalid --hex: {e}")))?;
                data_bytes = Some(decoded);
                i += 2;
            }
            "--signature" => {
                let v = args.get(i + 1).ok_or_else(|| CliError::usage("Missing value for --signature"))?;
                let decoded = hex::decode(v.trim())
                    .map_err(|e| CliError::usage(format!("Invalid --signature hex: {e}")))?;
                sig_bytes = Some(decoded);
                i += 2;
            }
            other => return Err(CliError::usage(format!("Unknown flag '{other}' for crypto {sub}"))),
        }
    }

    match sub {
        "pubkey" => {
            let body = if identity {
                json!({ "identityKey": true })
            } else {
                let (sec, name) = protocol
                    .ok_or_else(|| CliError::usage("Provide --identity or --protocol <sec,name> --key-id <id>"))?;
                let kid = key_id
                    .ok_or_else(|| CliError::usage("Missing --key-id <id>"))?;
                let mut obj = json!({
                    "protocolID": [sec, name],
                    "keyID": kid,
                    "forSelf": for_self,
                });
                if let Some(cp) = counterparty {
                    obj["counterparty"] = json!(cp);
                }
                obj
            };
            let res = client.call("getPublicKey", body)?;
            if printer.is_json() {
                printer.print_json(&res);
            } else {
                let pk = res.get("publicKey").and_then(Value::as_str).unwrap_or("");
                printer.kv_card("Public Key", &[("Public Key", pk.to_string())]);
            }
            Ok(())
        }
        "sign" | "hmac" | "encrypt" | "decrypt" | "verify" => {
            let (sec, name) = protocol
                .ok_or_else(|| CliError::usage("Missing --protocol <sec,name>"))?;
            let kid = key_id.ok_or_else(|| CliError::usage("Missing --key-id <id>"))?;
            let bytes = data_bytes
                .ok_or_else(|| CliError::usage("Provide --data <text> or --hex <hex>"))?;

            let mut body = json!({
                "protocolID": [sec, name],
                "keyID": kid,
            });
            if let Some(cp) = counterparty {
                body["counterparty"] = json!(cp);
            }

            let (endpoint, field) = match sub {
                "sign" => {
                    body["data"] = json!(bytes);
                    ("createSignature", "signature")
                }
                "hmac" => {
                    body["data"] = json!(bytes);
                    ("createHmac", "hmac")
                }
                "encrypt" => {
                    body["plaintext"] = json!(bytes);
                    ("encrypt", "ciphertext")
                }
                "decrypt" => {
                    body["ciphertext"] = json!(bytes);
                    ("decrypt", "plaintext")
                }
                "verify" => {
                    let sig = sig_bytes
                        .ok_or_else(|| CliError::usage("Missing --signature <hex>"))?;
                    body["data"] = json!(bytes);
                    body["signature"] = json!(sig);
                    ("verifySignature", "valid")
                }
                _ => unreachable!(),
            };

            let res = client.call(endpoint, body)?;
            if printer.is_json() {
                printer.print_json(&res);
                return Ok(());
            }

            if sub == "verify" {
                let valid = res.get("valid").and_then(Value::as_bool).unwrap_or(false);
                let badge = if valid {
                    printer.badge_ok("valid")
                } else {
                    printer.badge_err("invalid")
                };
                printer.kv_card("Signature Verification", &[("Result", badge)]);
            } else if let Some(arr) = res.get(field).and_then(Value::as_array) {
                let out_bytes: Vec<u8> = arr
                    .iter()
                    .filter_map(Value::as_u64)
                    .map(|n| n as u8)
                    .collect();
                let mut rows = vec![("Hex", hex::encode(&out_bytes))];
                if sub == "decrypt" {
                    if let Ok(utf8) = String::from_utf8(out_bytes) {
                        rows.push(("UTF-8", utf8));
                    }
                }
                printer.kv_card(&format!("Crypto {sub}"), &rows);
            } else {
                printer.print_json(&res);
            }
            Ok(())
        }
        other => Err(CliError::usage(format!("Unknown crypto subcommand '{other}'"))),
    }
}

fn parse_protocol_arg(raw: &str) -> Result<(u8, String), CliError> {
    let (sec_str, name) = raw
        .split_once(',')
        .ok_or_else(|| CliError::usage("Invalid --protocol format. Expected <security_level>,<name> (e.g. 0,handcash-cli)"))?;
    let sec: u8 = sec_str
        .trim()
        .parse()
        .map_err(|_| CliError::usage("Protocol security level must be 0, 1, or 2"))?;
    if sec > 2 || name.trim().is_empty() {
        return Err(CliError::usage("Protocol must be <0|1|2>,<non-empty-name>"));
    }
    Ok((sec, name.trim().to_string()))
}
