// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Command dispatcher and core commands (`status`, `doctor`, `auth`, `wallet`).

pub mod crypto;
pub mod evidence;
pub mod http;
pub mod ledger;
pub mod meta;
pub mod trust;

use crate::bridge::{BridgeClient, CliError};
use crate::cli::{print_group_help, print_root_help, CLI_NAME, CLI_VERSION};
use crate::config::{config_file_path, RuntimeConfig};
use crate::output::{format_sats, Printer};
use serde_json::{json, Value};

pub fn dispatch(
    args: &[String],
    cfg: &RuntimeConfig,
    printer: Printer,
    help_requested: bool,
) -> Result<(), CliError> {
    if args.is_empty() {
        print_root_help(cfg.no_color);
        return Ok(());
    }

    let group = args[0].as_str();
    let rest = &args[1..];

    if help_requested || matches!(rest.first().map(String::as_str), Some("help")) {
        if print_group_help(group, cfg.no_color) {
            return Ok(());
        }
        return Err(CliError::usage(format!("Unknown command '{group}'")));
    }

    match group {
        "help" => {
            if let Some(target) = rest.first() {
                if !print_group_help(target, cfg.no_color) {
                    return Err(CliError::usage(format!("Unknown command '{target}'")));
                }
            } else {
                print_root_help(cfg.no_color);
            }
            Ok(())
        }
        "config" => meta::run_config(rest, cfg, printer),
        "completions" => meta::run_completions(rest),
        "doctor" => run_doctor(cfg, printer),
        "trust" => trust::run_trust(rest, cfg, printer),
        _ => {
            let client = BridgeClient::new(
                &cfg.bridge_url,
                &cfg.origin,
                cfg.timeout_secs,
                cfg.verbose,
            )?;
            match group {
                "status" => run_status(&client, cfg, printer),
                "auth" => run_auth(rest, &client, printer),
                "wallet" => run_wallet(rest, &client, printer),
                "evidence" => evidence::run_evidence(rest, &client, cfg, printer),
                "activity" => ledger::run_activity(rest, &client, printer),
                "outputs" => ledger::run_outputs(rest, &client, printer),
                "items" => ledger::run_items(rest, &client, printer),
                "tokens" => ledger::run_tokens(rest, &client, printer),
                "certs" => ledger::run_certs(rest, &client, printer),
                "crypto" => crypto::run_crypto(rest, &client, printer),
                "http" | "pay-http" => http::run_http(rest, &client, cfg, printer),
                "brc100" => crypto::run_brc100(rest, &client, printer),
                other => Err(CliError::usage(format!(
                    "Unknown command '{other}'. Run '{CLI_NAME} --help' for available commands."
                ))),
            }
        }
    }
}

fn run_status(client: &BridgeClient, cfg: &RuntimeConfig, printer: Printer) -> Result<(), CliError> {
    let health = client.health()?;
    let version = health
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    let network = client
        .get_network()
        .ok()
        .and_then(|v| v.get("network").and_then(Value::as_str).map(ToString::to_string))
        .unwrap_or_else(|| "unknown".to_string());
    let authenticated = client.is_authenticated().unwrap_or(false);
    let identity_key = if authenticated {
        client.get_identity_key().ok()
    } else {
        None
    };
    let height = if authenticated {
        client
            .get_height()
            .ok()
            .and_then(|v| v.get("height").and_then(Value::as_u64))
    } else {
        None
    };

    if printer.is_json() {
        printer.print_json(&json!({
            "bridgeUrl": cfg.bridge_url,
            "profile": cfg.profile_name,
            "online": true,
            "bridgeVersion": version,
            "network": network,
            "authenticated": authenticated,
            "identityKey": identity_key,
            "height": height,
        }));
        return Ok(());
    }

    let auth_badge = if authenticated {
        printer.badge_ok("unlocked")
    } else {
        printer.badge_warn("locked")
    };
    let mut rows = vec![
        ("Bridge", format!("{} ({})", printer.badge_ok("online"), cfg.bridge_url)),
        ("Version", version),
        ("Network", network),
        ("Auth", auth_badge),
        ("Profile", cfg.profile_name.clone()),
    ];
    if let Some(h) = height {
        rows.push(("Height", h.to_string()));
    }
    if let Some(pk) = identity_key {
        rows.push(("Identity", printer.abbreviate(&pk, 12, 10)));
    }
    printer.kv_card("HandCash Status", &rows);
    Ok(())
}

fn run_doctor(cfg: &RuntimeConfig, printer: Printer) -> Result<(), CliError> {
    let cfg_path = config_file_path();
    let client = BridgeClient::new(&cfg.bridge_url, &cfg.origin, cfg.timeout_secs, cfg.verbose)?;
    let health_res = client.health();
    let bridge_ok = health_res.is_ok();
    let bridge_ver = health_res
        .as_ref()
        .ok()
        .and_then(|v| v.get("version").and_then(Value::as_str))
        .map(ToString::to_string);
    let auth_ok = if bridge_ok {
        client.is_authenticated().unwrap_or(false)
    } else {
        false
    };
    let net = if bridge_ok {
        client
            .get_network()
            .ok()
            .and_then(|v| v.get("network").and_then(Value::as_str).map(ToString::to_string))
    } else {
        None
    };

    if printer.is_json() {
        printer.print_json(&json!({
            "cliVersion": CLI_VERSION,
            "profile": cfg.profile_name,
            "configPath": cfg_path.display().to_string(),
            "configExists": cfg_path.exists(),
            "bridgeUrl": cfg.bridge_url,
            "origin": cfg.origin,
            "bridgeReachable": bridge_ok,
            "bridgeVersion": bridge_ver,
            "authenticated": auth_ok,
            "network": net,
        }));
        return Ok(());
    }

    let rows = vec![
        ("CLI Version", CLI_VERSION.to_string()),
        ("Profile", cfg.profile_name.clone()),
        ("Config", format!("{} ({})", cfg_path.display(), if cfg_path.exists() { "saved" } else { "defaults" })),
        ("Bridge URL", cfg.bridge_url.clone()),
        ("Origin", cfg.origin.clone()),
        ("Bridge", if bridge_ok {
            printer.badge_ok(&format!("reachable (v{})", bridge_ver.as_deref().unwrap_or("?")))
        } else {
            printer.badge_err("unreachable — start HandCash Desktop")
        }),
        ("Wallet Auth", if !bridge_ok {
            printer.badge_warn("skipped (bridge offline)")
        } else if auth_ok {
            printer.badge_ok("unlocked")
        } else {
            printer.badge_warn("locked — unlock HandCash Desktop")
        }),
        ("Network", net.unwrap_or_else(|| "-".to_string())),
    ];
    printer.kv_card("HandCash Doctor", &rows);
    Ok(())
}

fn run_auth(args: &[String], client: &BridgeClient, printer: Printer) -> Result<(), CliError> {
    let sub = args.first().map(String::as_str).unwrap_or("status");
    match sub {
        "status" => {
            let authed = client.is_authenticated()?;
            if printer.is_json() {
                printer.print_json(&json!({ "authenticated": authed }));
            } else {
                let badge = if authed {
                    printer.badge_ok("authenticated")
                } else {
                    printer.badge_warn("locked")
                };
                printer.kv_card("Auth Status", &[("Status", badge)]);
            }
            Ok(())
        }
        "whoami" => {
            let pk = client.get_identity_key()?;
            if printer.is_json() {
                printer.print_json(&json!({ "identityKey": pk }));
            } else {
                printer.kv_card("Active Identity", &[("Identity Key", printer.abbreviate(&pk, 16, 12))]);
            }
            Ok(())
        }
        "wait" => {
            let res = client.wait_for_authentication()?;
            if printer.is_json() {
                printer.print_json(&res);
            } else {
                printer.kv_card("Auth", &[("Status", printer.badge_ok("authenticated"))]);
            }
            Ok(())
        }
        other => Err(CliError::usage(format!("Unknown auth subcommand '{other}'"))),
    }
}

fn run_wallet(args: &[String], client: &BridgeClient, printer: Printer) -> Result<(), CliError> {
    let sub = args.first().map(String::as_str).unwrap_or("balance");
    match sub {
        "balance" => {
            let bal = client.get_balance()?;
            if printer.is_json() {
                printer.print_json(&bal);
                return Ok(());
            }
            let spendable = bal
                .get("spendableSats")
                .or_else(|| bal.get("spendable"))
                .or_else(|| bal.get("confirmedSats"))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let pending = bal
                .get("pendingSats")
                .or_else(|| bal.get("unconfirmedSats"))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let total = bal
                .get("totalSats")
                .or_else(|| bal.get("total"))
                .and_then(Value::as_i64)
                .unwrap_or(spendable + pending);
            printer.kv_card(
                "Wallet Balance",
                &[
                    ("Spendable", format_sats(spendable)),
                    ("Pending", format_sats(pending)),
                    ("Total", format_sats(total)),
                ],
            );
            Ok(())
        }
        "network" => {
            let res = client.get_network()?;
            if printer.is_json() {
                printer.print_json(&res);
            } else {
                let net = res.get("network").and_then(Value::as_str).unwrap_or("unknown");
                printer.kv_card("Wallet Network", &[("Network", net.to_string())]);
            }
            Ok(())
        }
        "height" => {
            let res = client.get_height()?;
            if printer.is_json() {
                printer.print_json(&res);
            } else {
                let h = res.get("height").and_then(Value::as_u64).unwrap_or(0);
                printer.kv_card("Chain Tip", &[("Height", h.to_string())]);
            }
            Ok(())
        }
        "header" => {
            let raw_h = args
                .get(1)
                .ok_or_else(|| CliError::usage("Usage: handcash wallet header <height>"))?;
            let height: u64 = raw_h
                .parse()
                .map_err(|_| CliError::usage(format!("Invalid height '{raw_h}'")))?;
            let res = client.get_header_for_height(height)?;
            if printer.is_json() {
                printer.print_json(&res);
            } else {
                let hdr = res.get("header").and_then(Value::as_str).unwrap_or("");
                printer.kv_card(
                    "Block Header",
                    &[("Height", height.to_string()), ("Header", hdr.to_string())],
                );
            }
            Ok(())
        }
        other => Err(CliError::usage(format!("Unknown wallet subcommand '{other}'"))),
    }
}
