// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Xbox-CLI-inspired output rendering: tables, key-value cards, JSON, and plain modes.

use serde::Serialize;
use std::io::{self, IsTerminal};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputFormat {
    Table,
    Json,
    Plain,
}

impl OutputFormat {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "table" | "human" | "pretty" => Ok(Self::Table),
            "json" => Ok(Self::Json),
            "plain" | "tsv" | "raw" => Ok(Self::Plain),
            other => Err(format!(
                "Invalid --format '{other}'. Expected one of: table, json, plain"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Table => "table",
            Self::Json => "json",
            Self::Plain => "plain",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Printer {
    pub format: OutputFormat,
    pub color: bool,
    pub quiet: bool,
    pub full: bool,
}

impl Printer {
    pub fn new(format: OutputFormat, no_color: bool, quiet: bool, full: bool) -> Self {
        let is_tty = io::stdout().is_terminal();
        Self {
            format,
            color: !no_color && is_tty && format == OutputFormat::Table,
            quiet,
            full,
        }
    }

    pub fn is_json(self) -> bool {
        self.format == OutputFormat::Json
    }

    pub fn print_json<T: Serialize + ?Sized>(self, value: &T) {
        if let Ok(s) = serde_json::to_string_pretty(value) {
            println!("{s}");
        }
    }

    pub fn heading(self, title: &str) {
        if self.quiet || self.format != OutputFormat::Table {
            return;
        }
        if self.color {
            println!("\x1b[1;32m{title}\x1b[0m");
        } else {
            println!("{title}");
        }
    }

    pub fn kv_card(self, title: &str, rows: &[(&str, String)]) {
        match self.format {
            OutputFormat::Json => {
                let mut map = serde_json::Map::new();
                for (k, v) in rows {
                    map.insert((*k).to_string(), serde_json::Value::String(v.clone()));
                }
                self.print_json(&serde_json::Value::Object(map));
            }
            OutputFormat::Plain => {
                for (k, v) in rows {
                    println!("{k}\t{v}");
                }
            }
            OutputFormat::Table => {
                self.heading(title);
                let width = rows.iter().map(|(k, _)| k.len()).max().unwrap_or(0);
                for (k, v) in rows {
                    if self.color {
                        println!("  \x1b[2m{:width$}\x1b[0m  {v}", k, width = width);
                    } else {
                        println!("  {:width$}  {v}", k, width = width);
                    }
                }
            }
        }
    }

    pub fn table(self, headers: &[&str], rows: &[Vec<String>], empty_message: &str) {
        match self.format {
            OutputFormat::Json => {
                let items: Vec<serde_json::Value> = rows
                    .iter()
                    .map(|row| {
                        let mut obj = serde_json::Map::new();
                        for (i, h) in headers.iter().enumerate() {
                            let val = row.get(i).cloned().unwrap_or_default();
                            obj.insert((*h).to_string(), serde_json::Value::String(val));
                        }
                        serde_json::Value::Object(obj)
                    })
                    .collect();
                self.print_json(&items);
            }
            OutputFormat::Plain => {
                for row in rows {
                    println!("{}", row.join("\t"));
                }
            }
            OutputFormat::Table => {
                if rows.is_empty() {
                    if !self.quiet {
                        if self.color {
                            println!("\x1b[2m{empty_message}\x1b[0m");
                        } else {
                            println!("{empty_message}");
                        }
                    }
                    return;
                }
                let mut widths: Vec<usize> = headers.iter().map(|h| h.len()).collect();
                for row in rows {
                    for (i, cell) in row.iter().enumerate() {
                        if i < widths.len() {
                            widths[i] = widths[i].max(cell.chars().count());
                        }
                    }
                }
                let header_line: String = headers
                    .iter()
                    .enumerate()
                    .map(|(i, h)| format!("{:<w$}", h, w = widths[i]))
                    .collect::<Vec<_>>()
                    .join("  ");
                let rule_line: String = widths
                    .iter()
                    .map(|w| "-".repeat(*w))
                    .collect::<Vec<_>>()
                    .join("  ");
                if self.color {
                    println!("\x1b[1m{header_line}\x1b[0m");
                    println!("\x1b[2m{rule_line}\x1b[0m");
                } else {
                    println!("{header_line}");
                    println!("{rule_line}");
                }
                for row in rows {
                    let line: String = row
                        .iter()
                        .enumerate()
                        .map(|(i, cell)| {
                            let w = widths.get(i).copied().unwrap_or(0);
                            format!("{:<w$}", cell, w = w)
                        })
                        .collect::<Vec<_>>()
                        .join("  ");
                    println!("{line}");
                }
            }
        }
    }

    pub fn badge_ok(self, label: &str) -> String {
        if self.color {
            format!("\x1b[32m✓ {label}\x1b[0m")
        } else {
            format!("OK {label}")
        }
    }

    pub fn badge_warn(self, label: &str) -> String {
        if self.color {
            format!("\x1b[33m! {label}\x1b[0m")
        } else {
            format!("WARN {label}")
        }
    }

    pub fn badge_err(self, label: &str) -> String {
        if self.color {
            format!("\x1b[31m✗ {label}\x1b[0m")
        } else {
            format!("ERR {label}")
        }
    }

    pub fn abbreviate(self, s: &str, head: usize, tail: usize) -> String {
        if self.full || s.len() <= head + tail + 3 {
            return s.to_string();
        }
        format!("{}...{}", &s[..head], &s[s.len() - tail..])
    }
}

pub fn format_sats(sats: i64) -> String {
    let sign = if sats < 0 { "-" } else { "" };
    let abs = sats.unsigned_abs();
    let grouped = group_thousands(abs);
    let bsv = abs as f64 / 100_000_000.0;
    format!("{sign}{grouped} sats ({sign}{bsv:.8} BSV)")
}

pub fn group_thousands(n: u64) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

pub fn print_error(err_msg: &str, hint: Option<&str>, no_color: bool, json_mode: bool, code: i32) {
    if json_mode {
        let payload = serde_json::json!({
            "error": err_msg,
            "hint": hint,
            "exitCode": code,
        });
        if let Ok(s) = serde_json::to_string_pretty(&payload) {
            eprintln!("{s}");
        }
        return;
    }
    let color = !no_color && io::stderr().is_terminal();
    if color {
        eprintln!("\x1b[1;31mError:\x1b[0m {err_msg}");
        if let Some(h) = hint {
            eprintln!("\x1b[2mHint:\x1b[0m  {h}");
        }
    } else {
        eprintln!("Error: {err_msg}");
        if let Some(h) = hint {
            eprintln!("Hint:  {h}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_sats_and_thousands() {
        assert_eq!(group_thousands(0), "0");
        assert_eq!(group_thousands(1234567), "1,234,567");
        assert_eq!(format_sats(125_000), "125,000 sats (0.00125000 BSV)");
        assert_eq!(format_sats(-500), "-500 sats (-0.00000500 BSV)");
    }

    #[test]
    fn parses_output_formats() {
        assert_eq!(OutputFormat::parse("table").unwrap(), OutputFormat::Table);
        assert_eq!(OutputFormat::parse("JSON").unwrap(), OutputFormat::Json);
        assert_eq!(OutputFormat::parse("plain").unwrap(), OutputFormat::Plain);
        assert!(OutputFormat::parse("xml").is_err());
    }
}
