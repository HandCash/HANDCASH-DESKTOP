// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Utility commands: `config` (settings + named profiles) and `completions`.

use crate::bridge::CliError;
use crate::cli::generate_completions;
use crate::config::{
    config_file_path, load_config_file, save_config_file, ProfileConfig, RuntimeConfig,
};
use crate::output::Printer;
use serde_json::json;

pub fn run_config(
    args: &[String],
    runtime: &RuntimeConfig,
    printer: Printer,
) -> Result<(), CliError> {
    let sub = args.first().map(String::as_str).unwrap_or("show");
    match sub {
        "path" => {
            let p = config_file_path();
            if printer.is_json() {
                printer.print_json(&json!({ "path": p.display().to_string() }));
            } else {
                println!("{}", p.display());
            }
            Ok(())
        }
        "show" => {
            let path = config_file_path();
            if printer.is_json() {
                printer.print_json(&json!({
                    "configPath": path.display().to_string(),
                    "profile": runtime.profile_name,
                    "bridgeUrl": runtime.bridge_url,
                    "origin": runtime.origin,
                    "format": runtime.format.as_str(),
                    "timeoutSecs": runtime.timeout_secs,
                    "noColor": runtime.no_color,
                }));
            } else {
                printer.kv_card(
                    "HandCash CLI Configuration",
                    &[
                        ("Profile", runtime.profile_name.clone()),
                        ("Config File", path.display().to_string()),
                        ("Bridge URL", runtime.bridge_url.clone()),
                        ("Origin", runtime.origin.clone()),
                        ("Format", runtime.format.as_str().to_string()),
                        ("Timeout", format!("{}s", runtime.timeout_secs)),
                        ("No Color", runtime.no_color.to_string()),
                    ],
                );
            }
            Ok(())
        }
        "get" => {
            let key = args
                .get(1)
                .ok_or_else(|| CliError::usage("Usage: handcash config get <key>"))?;
            let file = load_config_file().map_err(CliError::runtime)?;
            let profile = file
                .profiles
                .get(&runtime.profile_name)
                .cloned()
                .unwrap_or_default();
            let val = profile.get_key(key).map_err(CliError::usage)?;
            if printer.is_json() {
                printer.print_json(&json!({ "profile": runtime.profile_name, "key": key, "value": val }));
            } else {
                println!("{val}");
            }
            Ok(())
        }
        "set" => {
            let key = args
                .get(1)
                .ok_or_else(|| CliError::usage("Usage: handcash config set <key> <value>"))?;
            let value = args
                .get(2)
                .ok_or_else(|| CliError::usage("Usage: handcash config set <key> <value>"))?;
            let mut file = load_config_file().map_err(CliError::runtime)?;
            let entry = file
                .profiles
                .entry(runtime.profile_name.clone())
                .or_default();
            entry.set_key(key, value).map_err(CliError::usage)?;
            let path = save_config_file(&file).map_err(CliError::runtime)?;
            if printer.is_json() {
                printer.print_json(&json!({
                    "saved": true,
                    "path": path.display().to_string(),
                    "profile": runtime.profile_name,
                    "key": key,
                    "value": value,
                }));
            } else {
                printer.kv_card(
                    "Configuration Updated",
                    &[
                        ("Profile", runtime.profile_name.clone()),
                        ("Key", key.clone()),
                        ("Value", value.clone()),
                        ("File", path.display().to_string()),
                    ],
                );
            }
            Ok(())
        }
        "reset" => {
            let mut file = load_config_file().map_err(CliError::runtime)?;
            file.profiles
                .insert(runtime.profile_name.clone(), ProfileConfig::default());
            let path = save_config_file(&file).map_err(CliError::runtime)?;
            if printer.is_json() {
                printer.print_json(&json!({
                    "reset": true,
                    "profile": runtime.profile_name,
                    "path": path.display().to_string(),
                }));
            } else {
                printer.kv_card(
                    "Configuration Reset",
                    &[
                        ("Profile", runtime.profile_name.clone()),
                        ("File", path.display().to_string()),
                    ],
                );
            }
            Ok(())
        }
        "profile" => {
            let action = args.get(1).map(String::as_str).unwrap_or("list");
            match action {
                "list" => {
                    let file = load_config_file().map_err(CliError::runtime)?;
                    if printer.is_json() {
                        printer.print_json(&json!({
                            "active": file.active_profile,
                            "profiles": file.profiles,
                        }));
                        return Ok(());
                    }
                    let rows: Vec<Vec<String>> = file
                        .profiles
                        .iter()
                        .map(|(name, p)| {
                            let active = if name == &file.active_profile { "*" } else { "" };
                            vec![
                                active.to_string(),
                                name.clone(),
                                p.bridge_url.clone(),
                                p.format.clone(),
                            ]
                        })
                        .collect();
                    printer.table(&["ACTIVE", "PROFILE", "BRIDGE URL", "FORMAT"], &rows, "No profiles.");
                    Ok(())
                }
                "use" => {
                    let name = args
                        .get(2)
                        .ok_or_else(|| CliError::usage("Usage: handcash config profile use <name>"))?;
                    let mut file = load_config_file().map_err(CliError::runtime)?;
                    file.profiles.entry(name.clone()).or_default();
                    file.active_profile = name.clone();
                    let path = save_config_file(&file).map_err(CliError::runtime)?;
                    if printer.is_json() {
                        printer.print_json(&json!({
                            "activeProfile": name,
                            "path": path.display().to_string(),
                        }));
                    } else {
                        printer.kv_card(
                            "Active Profile Switched",
                            &[
                                ("Profile", name.clone()),
                                ("File", path.display().to_string()),
                            ],
                        );
                    }
                    Ok(())
                }
                other => Err(CliError::usage(format!(
                    "Unknown config profile subcommand '{other}'. Expected: list, use"
                ))),
            }
        }
        other => Err(CliError::usage(format!(
            "Unknown config subcommand '{other}'. Expected: show, path, get, set, reset, profile"
        ))),
    }
}

pub fn run_completions(args: &[String]) -> Result<(), CliError> {
    let shell = args
        .first()
        .ok_or_else(|| CliError::usage("Usage: handcash completions <bash|zsh|fish>"))?;
    let script = generate_completions(shell)?;
    print!("{script}");
    Ok(())
}
