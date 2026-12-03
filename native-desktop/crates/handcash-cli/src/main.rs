// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! HandCash CLI (`handcash`) — Xbox-CLI-inspired command-line interface for HandCash Desktop's BRC-100 bridge.

mod bridge;
mod cli;
mod commands;
mod config;
mod output;

use bridge::ExitCode;
use cli::{parse_global_args, print_root_help, CLI_NAME, CLI_VERSION};
use config::resolve_runtime_config;
use output::{print_error, OutputFormat, Printer};
use std::process;

fn main() {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let parsed = match parse_global_args(&raw_args) {
        Ok(p) => p,
        Err(err) => {
            let json_mode = raw_args.iter().any(|a| a == "--json" || a == "-j");
            print_error(&err.message, err.hint.as_deref(), false, json_mode, err.exit_code as i32);
            process::exit(err.exit_code as i32);
        }
    };

    if parsed.version {
        if parsed.overrides.format == Some(OutputFormat::Json) {
            println!("{{\"name\":\"{CLI_NAME}\",\"version\":\"{CLI_VERSION}\"}}");
        } else {
            println!("{CLI_NAME} {CLI_VERSION}");
        }
        process::exit(ExitCode::Ok as i32);
    }

    if parsed.help && parsed.args.is_empty() {
        print_root_help(parsed.overrides.no_color);
        process::exit(ExitCode::Ok as i32);
    }

    let cfg = match resolve_runtime_config(&parsed.overrides) {
        Ok(c) => c,
        Err(msg) => {
            let json_mode = parsed.overrides.format == Some(OutputFormat::Json);
            print_error(&msg, None, parsed.overrides.no_color, json_mode, ExitCode::Error as i32);
            process::exit(ExitCode::Error as i32);
        }
    };

    let printer = Printer::new(cfg.format, cfg.no_color, cfg.quiet, cfg.full);

    if let Err(err) = commands::dispatch(&parsed.args, &cfg, printer, parsed.help) {
        print_error(
            &err.message,
            err.hint.as_deref(),
            cfg.no_color,
            printer.is_json(),
            err.exit_code as i32,
        );
        process::exit(err.exit_code as i32);
    }
}
