// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Ledger and asset commands: `activity`, `outputs`, `items`, `tokens`, `certs`.

use crate::bridge::{BridgeClient, CliError};
use crate::output::{format_sats, Printer};
use serde_json::{json, Value};

pub fn run_activity(args: &[String], client: &BridgeClient, printer: Printer) -> Result<(), CliError> {
    let sub = args.first().map(String::as_str).unwrap_or("list");
    if sub != "list" {
        return Err(CliError::usage(format!("Unknown activity subcommand '{sub}'")));
    }
    let mut limit: u64 = 20;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--limit" | "-n" => {
                let v = args.get(i + 1).ok_or_else(|| CliError::usage("Missing value for --limit"))?;
                limit = v.parse().map_err(|_| CliError::usage(format!("Invalid --limit '{v}'")))?;
                i += 2;
            }
            other => return Err(CliError::usage(format!("Unknown flag '{other}' for activity list"))),
        }
    }

    let res = client.call("listActions", json!({ "limit": limit }))?;
    if printer.is_json() {
        printer.print_json(&res);
        return Ok(());
    }

    let rows: Vec<Vec<String>> = res
        .get("actions")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|a| {
                    let txid = a.get("txid").and_then(Value::as_str).unwrap_or("-");
                    let status = a.get("status").and_then(Value::as_str).unwrap_or("-");
                    let sats = a.get("satoshis").and_then(Value::as_i64).unwrap_or(0);
                    let desc = a.get("description").and_then(Value::as_str).unwrap_or("");
                    vec![
                        printer.abbreviate(txid, 10, 8),
                        status.to_string(),
                        format_sats(sats),
                        desc.to_string(),
                    ]
                })
                .collect()
        })
        .unwrap_or_default();

    printer.table(&["TXID", "STATUS", "AMOUNT", "DESCRIPTION"], &rows, "No recent activity.");
    Ok(())
}

pub fn run_outputs(args: &[String], client: &BridgeClient, printer: Printer) -> Result<(), CliError> {
    let sub = args.first().map(String::as_str).unwrap_or("list");
    match sub {
        "list" => {
            let mut basket = "default".to_string();
            let mut limit: u64 = 50;
            let mut offset: u64 = 0;
            let mut include_scripts = false;
            let mut include_tags = false;
            let mut tags: Vec<String> = Vec::new();

            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--basket" | "-b" => {
                        basket = args
                            .get(i + 1)
                            .ok_or_else(|| CliError::usage("Missing value for --basket"))?
                            .clone();
                        i += 2;
                    }
                    "--limit" | "-n" => {
                        let v = args.get(i + 1).ok_or_else(|| CliError::usage("Missing value for --limit"))?;
                        limit = v.parse().map_err(|_| CliError::usage(format!("Invalid --limit '{v}'")))?;
                        i += 2;
                    }
                    "--offset" => {
                        let v = args.get(i + 1).ok_or_else(|| CliError::usage("Missing value for --offset"))?;
                        offset = v.parse().map_err(|_| CliError::usage(format!("Invalid --offset '{v}'")))?;
                        i += 2;
                    }
                    "--tag" => {
                        let v = args.get(i + 1).ok_or_else(|| CliError::usage("Missing value for --tag"))?;
                        tags.push(v.clone());
                        i += 2;
                    }
                    "--include-scripts" => {
                        include_scripts = true;
                        i += 1;
                    }
                    "--include-tags" => {
                        include_tags = true;
                        i += 1;
                    }
                    other => return Err(CliError::usage(format!("Unknown flag '{other}' for outputs list"))),
                }
            }

            let mut body = json!({
                "basket": basket,
                "limit": limit,
                "offset": offset,
                "includeTags": include_tags,
            });
            if include_scripts {
                body["include"] = json!("locking scripts");
            }
            if !tags.is_empty() {
                body["tags"] = json!(tags);
            }

            let res = client.call("listOutputs", body)?;
            if printer.is_json() {
                printer.print_json(&res);
                return Ok(());
            }
            render_outputs_table(&res, printer, "No outputs found in basket.");
            Ok(())
        }
        "relinquish" => {
            let basket = args
                .get(1)
                .ok_or_else(|| CliError::usage("Usage: handcash outputs relinquish <basket> <outpoint>"))?;
            let outpoint = args
                .get(2)
                .ok_or_else(|| CliError::usage("Usage: handcash outputs relinquish <basket> <outpoint>"))?;
            let res = client.call(
                "relinquishOutput",
                json!({ "basket": basket, "output": outpoint }),
            )?;
            if printer.is_json() {
                printer.print_json(&res);
            } else {
                printer.kv_card(
                    "Relinquished Output",
                    &[
                        ("Basket", basket.clone()),
                        ("Outpoint", outpoint.clone()),
                        ("Status", printer.badge_ok("relinquished")),
                    ],
                );
            }
            Ok(())
        }
        other => Err(CliError::usage(format!("Unknown outputs subcommand '{other}'"))),
    }
}

pub fn run_items(args: &[String], client: &BridgeClient, printer: Printer) -> Result<(), CliError> {
    let sub = args.first().map(String::as_str).unwrap_or("list");
    if sub != "list" {
        return Err(CliError::usage(format!("Unknown items subcommand '{sub}'")));
    }
    let mut limit: u64 = 50;
    let mut offset: u64 = 0;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--limit" | "-n" => {
                let v = args.get(i + 1).ok_or_else(|| CliError::usage("Missing value for --limit"))?;
                limit = v.parse().map_err(|_| CliError::usage(format!("Invalid --limit '{v}'")))?;
                i += 2;
            }
            "--offset" => {
                let v = args.get(i + 1).ok_or_else(|| CliError::usage("Missing value for --offset"))?;
                offset = v.parse().map_err(|_| CliError::usage(format!("Invalid --offset '{v}'")))?;
                i += 2;
            }
            other => return Err(CliError::usage(format!("Unknown flag '{other}' for items list"))),
        }
    }

    let res = client.call(
        "listOutputs",
        json!({ "basket": "1sat", "limit": limit, "offset": offset, "includeTags": true }),
    )?;
    if printer.is_json() {
        printer.print_json(&res);
        return Ok(());
    }
    render_outputs_table(&res, printer, "No 1sat collectables found.");
    Ok(())
}

pub fn run_tokens(args: &[String], client: &BridgeClient, printer: Printer) -> Result<(), CliError> {
    let sub = args.first().map(String::as_str).unwrap_or("list");
    if sub != "list" {
        return Err(CliError::usage(format!("Unknown tokens subcommand '{sub}'")));
    }
    let mut kind = "all".to_string();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--kind" => {
                kind = args
                    .get(i + 1)
                    .ok_or_else(|| CliError::usage("Missing value for --kind"))?
                    .to_ascii_lowercase();
                i += 2;
            }
            other => return Err(CliError::usage(format!("Unknown flag '{other}' for tokens list"))),
        }
    }

    let bnt = if kind == "all" || kind == "bnt" {
        client.call("listBntAssets", json!({})).ok()
    } else {
        None
    };
    let ipt = if kind == "all" || kind == "ipt" {
        client.call("listCountersignedAssets", json!({})).ok()
    } else {
        None
    };

    if bnt.is_none() && ipt.is_none() {
        return Err(CliError::usage("Invalid --kind. Expected: all, bnt, or ipt"));
    }

    if printer.is_json() {
        printer.print_json(&json!({
            "bnt": bnt,
            "ipt": ipt,
        }));
        return Ok(());
    }

    let mut rows = Vec::new();
    for (label, val) in [("BNT", bnt), ("IPT", ipt)] {
        if let Some(v) = val {
            let list = v
                .get("assets")
                .and_then(Value::as_array)
                .or_else(|| v.as_array());
            if let Some(arr) = list {
                for item in arr {
                    let id = item
                        .get("assetId")
                        .or_else(|| item.get("id"))
                        .and_then(Value::as_str)
                        .unwrap_or("-");
                    let sym = item
                        .get("symbol")
                        .or_else(|| item.get("ticker"))
                        .or_else(|| item.get("name"))
                        .and_then(Value::as_str)
                        .unwrap_or("-");
                    let bal = item
                        .get("balance")
                        .or_else(|| item.get("amount"))
                        .map(|n| n.to_string())
                        .unwrap_or_else(|| "0".to_string());
                    rows.push(vec![
                        label.to_string(),
                        sym.to_string(),
                        bal,
                        printer.abbreviate(id, 10, 8),
                    ]);
                }
            }
        }
    }
    printer.table(&["KIND", "SYMBOL", "BALANCE", "ASSET ID"], &rows, "No token assets found.");
    Ok(())
}

pub fn run_certs(args: &[String], client: &BridgeClient, printer: Printer) -> Result<(), CliError> {
    let sub = args.first().map(String::as_str).unwrap_or("list");
    if sub != "list" {
        return Err(CliError::usage(format!("Unknown certs subcommand '{sub}'")));
    }
    let mut certifiers: Vec<String> = Vec::new();
    let mut types: Vec<String> = Vec::new();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--certifier" => {
                let v = args.get(i + 1).ok_or_else(|| CliError::usage("Missing value for --certifier"))?;
                certifiers.push(v.clone());
                i += 2;
            }
            "--type" => {
                let v = args.get(i + 1).ok_or_else(|| CliError::usage("Missing value for --type"))?;
                types.push(v.clone());
                i += 2;
            }
            other => return Err(CliError::usage(format!("Unknown flag '{other}' for certs list"))),
        }
    }

    let res = client.call(
        "listCertificates",
        json!({ "certifiers": certifiers, "types": types }),
    )?;
    if printer.is_json() {
        printer.print_json(&res);
        return Ok(());
    }

    let rows: Vec<Vec<String>> = res
        .get("certificates")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|c| {
                    let ty = c.get("type").and_then(Value::as_str).unwrap_or("-");
                    let serial = c.get("serialNumber").and_then(Value::as_str).unwrap_or("-");
                    let certifier = c.get("certifier").and_then(Value::as_str).unwrap_or("-");
                    vec![
                        printer.abbreviate(ty, 12, 6),
                        printer.abbreviate(serial, 10, 6),
                        printer.abbreviate(certifier, 10, 8),
                    ]
                })
                .collect()
        })
        .unwrap_or_default();

    printer.table(&["TYPE", "SERIAL", "CERTIFIER"], &rows, "No certificates found.");
    Ok(())
}

fn render_outputs_table(res: &Value, printer: Printer, empty_msg: &str) {
    let rows: Vec<Vec<String>> = res
        .get("outputs")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|o| {
                    let outpoint = o.get("outpoint").and_then(Value::as_str).unwrap_or("-");
                    let sats = o.get("satoshis").and_then(Value::as_i64).unwrap_or(0);
                    let spendable = o.get("spendable").and_then(Value::as_bool).unwrap_or(true);
                    let tags = o
                        .get("tags")
                        .and_then(Value::as_array)
                        .map(|t| {
                            t.iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(", ")
                        })
                        .unwrap_or_default();
                    vec![
                        printer.abbreviate(outpoint, 12, 10),
                        sats.to_string(),
                        if spendable { "yes" } else { "no" }.to_string(),
                        tags,
                    ]
                })
                .collect()
        })
        .unwrap_or_default();
    printer.table(&["OUTPOINT", "SATS", "SPENDABLE", "TAGS"], &rows, empty_msg);
}
