// Copyright HandCash. Licensed under the Apache License, Version 2.0.
//! Command catalog, global flag parsing, structured help, and shell completions.

use crate::bridge::CliError;
use crate::config::GlobalOverrides;
use crate::output::OutputFormat;
use std::io::{self, IsTerminal};

pub const CLI_NAME: &str = "handcash";
pub const CLI_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, Copy)]
pub struct SubcommandDoc {
    pub name: &'static str,
    pub summary: &'static str,
    pub usage: &'static str,
}

#[derive(Debug, Clone, Copy)]
pub struct CommandGroupDoc {
    pub name: &'static str,
    pub category: &'static str,
    pub summary: &'static str,
    pub subcommands: &'static [SubcommandDoc],
    pub examples: &'static [&'static str],
}

pub const COMMAND_GROUPS: &[CommandGroupDoc] = &[
    CommandGroupDoc {
        name: "status",
        category: "CORE",
        summary: "Show bridge health, network, block height, and auth status",
        subcommands: &[],
        examples: &["handcash status", "handcash status --json"],
    },
    CommandGroupDoc {
        name: "auth",
        category: "CORE",
        summary: "Inspect wallet authentication and identity key",
        subcommands: &[
            SubcommandDoc {
                name: "status",
                summary: "Check whether HandCash Desktop is unlocked and authenticated",
                usage: "handcash auth status",
            },
            SubcommandDoc {
                name: "whoami",
                summary: "Print the active wallet identity public key",
                usage: "handcash auth whoami [--full]",
            },
            SubcommandDoc {
                name: "wait",
                summary: "Verify authentication via BRC-100 waitForAuthentication",
                usage: "handcash auth wait",
            },
        ],
        examples: &["handcash auth status", "handcash auth whoami --json"],
    },
    CommandGroupDoc {
        name: "wallet",
        category: "WALLET",
        summary: "Query balance, network, block height, and headers",
        subcommands: &[
            SubcommandDoc {
                name: "balance",
                summary: "Show spendable and total wallet balance",
                usage: "handcash wallet balance",
            },
            SubcommandDoc {
                name: "network",
                summary: "Show active BSV network (mainnet/testnet)",
                usage: "handcash wallet network",
            },
            SubcommandDoc {
                name: "height",
                summary: "Show synced chain tip height",
                usage: "handcash wallet height",
            },
            SubcommandDoc {
                name: "header",
                summary: "Fetch raw 80-byte block header hex for a height",
                usage: "handcash wallet header <height>",
            },
        ],
        examples: &[
            "handcash wallet balance",
            "handcash wallet height --json",
            "handcash wallet header 800000",
        ],
    },
    CommandGroupDoc {
        name: "evidence",
        category: "WALLET",
        summary: "Read-only AI-agent evidence queries (settled vs unconfirmed/proposed, redacted JSON)",
        subcommands: &[
            SubcommandDoc {
                name: "summary",
                summary: "Scoped read-only wallet evidence summary (balance, receipts, holdings, certs)",
                usage: "handcash evidence summary [--limit N] [--basket NAME]... [--label LABEL]... [--include-tokens] [--settled-only]",
            },
            SubcommandDoc {
                name: "receipts",
                summary: "Classify wallet action receipts into verified_settled, unconfirmed, proposed, or failed",
                usage: "handcash evidence receipts [--limit N] [--offset N] [--label LABEL]... [--txid HEX] [--state all|settled|unconfirmed|proposed|failed] [--settled-only]",
            },
            SubcommandDoc {
                name: "holdings",
                summary: "Inspect scoped basket/1sat/token holdings with BRC-150 provenance and secret redaction",
                usage: "handcash evidence holdings [--basket NAME]... [--limit N] [--offset N] [--tag TAG]... [--include-tokens] [--state all|settled|unconfirmed|proposed] [--settled-only]",
            },
            SubcommandDoc {
                name: "certificates",
                summary: "Inspect BRC-52 certificates with trust classification and redacted field values/keyrings",
                usage: "handcash evidence certificates [--certifier KEY]... [--type TYPE]... [--limit N] [--offset N] [--state all|settled|unconfirmed|proposed|failed] [--settled-only]",
            },
        ],
        examples: &[
            "handcash evidence summary",
            "handcash evidence receipts --settled-only --limit 25",
            "handcash evidence holdings --basket default --basket 1sat --include-tokens",
            "handcash evidence certificates --state settled",
        ],
    },
    CommandGroupDoc {
        name: "activity",
        category: "WALLET",
        summary: "Inspect recent wallet actions and transactions",
        subcommands: &[SubcommandDoc {
            name: "list",
            summary: "List recent wallet actions",
            usage: "handcash activity list [--limit N]",
        }],
        examples: &["handcash activity list --limit 20", "handcash activity list --json"],
    },
    CommandGroupDoc {
        name: "outputs",
        category: "WALLET",
        summary: "List or relinquish basket outputs",
        subcommands: &[
            SubcommandDoc {
                name: "list",
                summary: "List outputs in a wallet basket",
                usage: "handcash outputs list [--basket NAME] [--limit N] [--offset N] [--tag TAG] [--include-scripts] [--include-tags]",
            },
            SubcommandDoc {
                name: "relinquish",
                summary: "Relinquish a tracked output from a basket",
                usage: "handcash outputs relinquish <basket> <outpoint>",
            },
        ],
        examples: &[
            "handcash outputs list --basket default --limit 25",
            "handcash outputs list --basket 1sat --include-tags --json",
        ],
    },
    CommandGroupDoc {
        name: "items",
        category: "ASSETS",
        summary: "Browse 1sat collectables in the wallet",
        subcommands: &[SubcommandDoc {
            name: "list",
            summary: "List 1sat collectable outputs",
            usage: "handcash items list [--limit N] [--offset N]",
        }],
        examples: &["handcash items list --limit 20", "handcash items list --json"],
    },
    CommandGroupDoc {
        name: "tokens",
        category: "ASSETS",
        summary: "Inspect BNT and IPT token assets",
        subcommands: &[SubcommandDoc {
            name: "list",
            summary: "List BNT and/or countersigned IPT assets",
            usage: "handcash tokens list [--kind all|bnt|ipt]",
        }],
        examples: &["handcash tokens list", "handcash tokens list --kind ipt --json"],
    },
    CommandGroupDoc {
        name: "certs",
        category: "IDENTITY",
        summary: "Inspect identity certificates",
        subcommands: &[SubcommandDoc {
            name: "list",
            summary: "List stored BRC-52 certificates",
            usage: "handcash certs list [--certifier KEY] [--type TYPE]",
        }],
        examples: &["handcash certs list", "handcash certs list --json"],
    },
    CommandGroupDoc {
        name: "trust",
        category: "IDENTITY",
        summary: "Sign and verify HandCash service directories and app identity certs",
        subcommands: &[
            SubcommandDoc {
                name: "whoami",
                summary: "Check active HandCash Desktop account against the pinned root key",
                usage: "handcash trust whoami [--expected-signer KEY] [--strict]",
            },
            SubcommandDoc {
                name: "sign-directory",
                summary: "Sign /.well-known/handcash-service.json via the local BRC-100 bridge",
                usage: "handcash trust sign-directory [--seq N] [--backup-url URL] [--fallback-url URL]... [--app-certifier KEY]... [--revoke SERIAL]... [--expires-days N] [--out PATH] [--header | --header-only]",
            },
            SubcommandDoc {
                name: "sign-app-cert",
                summary: "Sign a first-party AppIdentityCertificate via the local BRC-100 bridge",
                usage: "handcash trust sign-app-cert --app-key KEY --name NAME [--origin URL]... [--capability CAP]... [--serial ID] [--expires-days N] [--out PATH] [--header | --header-only]",
            },
            SubcommandDoc {
                name: "verify",
                summary: "Verify a signed service directory or app cert offline (JSON or base64url)",
                usage: "handcash trust verify <file|-> [--expected-signer KEY]",
            },
        ],
        examples: &[
            "handcash trust whoami",
            "handcash trust sign-directory --seq 1 --backup-url https://brc-cloud.bcryderman.workers.dev --out handcash-service.json",
            "handcash trust sign-app-cert --app-key 02... --name HandCash --origin https://handcash.io --capability handle-claim --header-only",
            "handcash trust verify handcash-service.json",
        ],
    },
    CommandGroupDoc {
        name: "crypto",
        category: "PROTOCOL",
        summary: "BRC-42/43 key derivation, signing, HMAC, and encryption",
        subcommands: &[
            SubcommandDoc {
                name: "pubkey",
                summary: "Derive a public key or fetch the identity key",
                usage: "handcash crypto pubkey [--identity | --protocol SEC,NAME --key-id ID [--counterparty CP] [--for-self]]",
            },
            SubcommandDoc {
                name: "sign",
                summary: "Create a BRC-100 signature over UTF-8 text or hex bytes",
                usage: "handcash crypto sign --protocol SEC,NAME --key-id ID (--data TEXT | --hex HEX) [--counterparty CP]",
            },
            SubcommandDoc {
                name: "verify",
                summary: "Verify a BRC-100 signature",
                usage: "handcash crypto verify --protocol SEC,NAME --key-id ID (--data TEXT | --hex HEX) --signature HEX [--counterparty CP]",
            },
            SubcommandDoc {
                name: "hmac",
                summary: "Create a BRC-100 HMAC",
                usage: "handcash crypto hmac --protocol SEC,NAME --key-id ID (--data TEXT | --hex HEX) [--counterparty CP]",
            },
            SubcommandDoc {
                name: "encrypt",
                summary: "Encrypt data using BRC-100 wallet crypto",
                usage: "handcash crypto encrypt --protocol SEC,NAME --key-id ID (--data TEXT | --hex HEX) [--counterparty CP]",
            },
            SubcommandDoc {
                name: "decrypt",
                summary: "Decrypt ciphertext hex using BRC-100 wallet crypto",
                usage: "handcash crypto decrypt --protocol SEC,NAME --key-id ID --hex HEX [--counterparty CP]",
            },
        ],
        examples: &[
            "handcash crypto pubkey --identity",
            "handcash crypto pubkey --protocol 0,handcash-cli --key-id demo",
            "handcash crypto sign --protocol 0,handcash-cli --key-id demo --data hello",
        ],
    },
    CommandGroupDoc {
        name: "http",
        category: "PROTOCOL",
        summary: "BRC-105 HTTP micropayment (402 Payment Required) client (alias: pay-http)",
        subcommands: &[
            SubcommandDoc {
                name: "fetch",
                summary: "Send an HTTP request and pay BRC-105 402 challenges up to --max-sats",
                usage: "handcash http fetch <url> [-X METHOD] [-H 'K: V']... [-d BODY | --data-file PATH] [--content-type MIME] [--max-sats N] [--dry-run] [--label LABEL]... [--description TEXT] [--max-body-bytes N] [--out PATH]",
            },
            SubcommandDoc {
                name: "probe",
                summary: "Inspect an HTTP 402 BRC-105 payment challenge without spending",
                usage: "handcash http probe <url> [-X METHOD] [-H 'K: V']... [--max-sats N]",
            },
        ],
        examples: &[
            "handcash http probe https://api.example.com/paid --json",
            "handcash http fetch https://api.example.com/paid --max-sats 500 --json",
            "handcash pay-http https://api.example.com/submit -d '{\"q\":\"bsv\"}' --max-sats 250 --json",
        ],
    },
    CommandGroupDoc {
        name: "brc100",
        category: "PROTOCOL",
        summary: "Invoke any local BRC-100 bridge method directly",
        subcommands: &[
            SubcommandDoc {
                name: "methods",
                summary: "List common BRC-100 bridge methods",
                usage: "handcash brc100 methods",
            },
            SubcommandDoc {
                name: "call",
                summary: "POST JSON payload to a BRC-100 bridge endpoint",
                usage: "handcash brc100 call <method> [--data JSON | --file PATH]",
            },
        ],
        examples: &[
            "handcash brc100 call getVersion",
            "handcash brc100 call listOutputs --data '{\"basket\":\"default\",\"limit\":5}'",
        ],
    },
    CommandGroupDoc {
        name: "config",
        category: "UTILITIES",
        summary: "Manage CLI settings and named profiles",
        subcommands: &[
            SubcommandDoc {
                name: "show",
                summary: "Display effective configuration and active profile",
                usage: "handcash config show",
            },
            SubcommandDoc {
                name: "path",
                summary: "Print the config file path",
                usage: "handcash config path",
            },
            SubcommandDoc {
                name: "get",
                summary: "Get a configuration value from the active profile",
                usage: "handcash config get <key>",
            },
            SubcommandDoc {
                name: "set",
                summary: "Set a configuration value in the active profile",
                usage: "handcash config set <key> <value>",
            },
            SubcommandDoc {
                name: "reset",
                summary: "Reset the active profile to defaults",
                usage: "handcash config reset",
            },
            SubcommandDoc {
                name: "profile",
                summary: "List or switch named profiles (list | use <name>)",
                usage: "handcash config profile list | use <name>",
            },
        ],
        examples: &[
            "handcash config show",
            "handcash config set format json",
            "handcash config profile use testnet",
        ],
    },
    CommandGroupDoc {
        name: "doctor",
        category: "UTILITIES",
        summary: "Run local bridge, config, and authentication diagnostics",
        subcommands: &[],
        examples: &["handcash doctor", "handcash doctor --json"],
    },
    CommandGroupDoc {
        name: "completions",
        category: "UTILITIES",
        summary: "Generate shell completion scripts (bash, zsh, fish)",
        subcommands: &[
            SubcommandDoc { name: "bash", summary: "Generate bash completion script", usage: "handcash completions bash" },
            SubcommandDoc { name: "zsh", summary: "Generate zsh completion script", usage: "handcash completions zsh" },
            SubcommandDoc { name: "fish", summary: "Generate fish completion script", usage: "handcash completions fish" },
        ],
        examples: &["handcash completions zsh > ~/.zfunc/_handcash"],
    },
];

#[derive(Debug, Clone)]
pub struct ParsedInvocation {
    pub overrides: GlobalOverrides,
    pub args: Vec<String>,
    pub help: bool,
    pub version: bool,
}

pub fn parse_global_args(raw: &[String]) -> Result<ParsedInvocation, CliError> {
    let mut overrides = GlobalOverrides::default();
    let mut remaining = Vec::new();
    let mut help = false;
    let mut version = false;
    let mut passthrough = false;

    let mut i = 0;
    while i < raw.len() {
        let arg = &raw[i];
        if passthrough {
            remaining.push(arg.clone());
            i += 1;
            continue;
        }
        match arg.as_str() {
            "--" => {
                passthrough = true;
                i += 1;
            }
            "-h" | "--help" => {
                help = true;
                i += 1;
            }
            "-V" | "--version" => {
                version = true;
                i += 1;
            }
            "-j" | "--json" => {
                overrides.format = Some(OutputFormat::Json);
                i += 1;
            }
            "-q" | "--quiet" => {
                overrides.quiet = true;
                i += 1;
            }
            "-v" | "--verbose" => {
                overrides.verbose = true;
                i += 1;
            }
            "--no-color" => {
                overrides.no_color = true;
                i += 1;
            }
            "--full" => {
                overrides.full = true;
                i += 1;
            }
            "--format" | "-f" => {
                let val = next_value(raw, i, arg)?;
                overrides.format = Some(OutputFormat::parse(val).map_err(CliError::usage)?);
                i += 2;
            }
            "--bridge" | "--bridge-url" => {
                let val = next_value(raw, i, arg)?;
                overrides.bridge_url = Some(val.to_string());
                i += 2;
            }
            "--origin" => {
                let val = next_value(raw, i, arg)?;
                overrides.origin = Some(val.to_string());
                i += 2;
            }
            "--profile" | "-p" => {
                let val = next_value(raw, i, arg)?;
                overrides.profile = Some(val.to_string());
                i += 2;
            }
            "--timeout" => {
                let val = next_value(raw, i, arg)?;
                let secs: u64 = val
                    .parse()
                    .map_err(|_| CliError::usage(format!("Invalid --timeout '{val}': expected integer seconds")))?;
                overrides.timeout_secs = Some(secs.max(1));
                i += 2;
            }
            _ if arg.starts_with("--format=") => {
                let val = &arg["--format=".len()..];
                overrides.format = Some(OutputFormat::parse(val).map_err(CliError::usage)?);
                i += 1;
            }
            _ if arg.starts_with("--bridge=") => {
                overrides.bridge_url = Some(arg["--bridge=".len()..].to_string());
                i += 1;
            }
            _ if arg.starts_with("--bridge-url=") => {
                overrides.bridge_url = Some(arg["--bridge-url=".len()..].to_string());
                i += 1;
            }
            _ if arg.starts_with("--origin=") => {
                overrides.origin = Some(arg["--origin=".len()..].to_string());
                i += 1;
            }
            _ if arg.starts_with("--profile=") => {
                overrides.profile = Some(arg["--profile=".len()..].to_string());
                i += 1;
            }
            _ if arg.starts_with("--timeout=") => {
                let val = &arg["--timeout=".len()..];
                let secs: u64 = val
                    .parse()
                    .map_err(|_| CliError::usage(format!("Invalid --timeout '{val}': expected integer seconds")))?;
                overrides.timeout_secs = Some(secs.max(1));
                i += 1;
            }
            _ => {
                remaining.push(arg.clone());
                i += 1;
            }
        }
    }

    Ok(ParsedInvocation {
        overrides,
        args: remaining,
        help,
        version,
    })
}

fn next_value<'a>(raw: &'a [String], idx: usize, flag: &str) -> Result<&'a str, CliError> {
    raw.get(idx + 1)
        .map(String::as_str)
        .ok_or_else(|| CliError::usage(format!("Missing value for {flag}")))
}

pub fn print_root_help(no_color: bool) {
    let color = !no_color && io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let bold = if color { "\x1b[1m" } else { "" };
    let green = if color { "\x1b[1;32m" } else { "" };
    let dim = if color { "\x1b[2m" } else { "" };
    let reset = if color { "\x1b[0m" } else { "" };

    println!("{green}HandCash CLI{reset} {dim}v{CLI_VERSION}{reset}");
    println!("Self-custodial BRC-100 command-line interface for HandCash Desktop.\n");
    println!("{bold}USAGE{reset}");
    println!("  {CLI_NAME} <command> [subcommand] [flags]\n");

    for category in ["CORE", "WALLET", "ASSETS", "IDENTITY", "PROTOCOL", "UTILITIES"] {
        println!("{bold}{category} COMMANDS{reset}");
        for group in COMMAND_GROUPS.iter().filter(|g| g.category == category) {
            println!("  {:<14}{}", group.name, group.summary);
        }
        println!();
    }

    println!("{bold}GLOBAL FLAGS{reset}");
    println!("  -j, --json              Output machine-readable JSON");
    println!("  -f, --format <fmt>      Output format: table (default), json, plain");
    println!("      --bridge <url>      BRC-100 bridge URL (default: http://127.0.0.1:3321)");
    println!("      --origin <origin>   Origin header sent to bridge (default: http://localhost)");
    println!("  -p, --profile <name>    Use a named config profile");
    println!("      --timeout <secs>    HTTP request timeout in seconds (default: 15)");
    println!("      --full              Do not abbreviate public keys, txids, or outpoints");
    println!("  -q, --quiet             Suppress decorative headings and empty notices");
    println!("  -v, --verbose           Log bridge HTTP calls to stderr");
    println!("      --no-color          Disable ANSI colors (also respects NO_COLOR)");
    println!("  -h, --help              Show help for a command");
    println!("  -V, --version           Print CLI version\n");
    println!("{bold}EXAMPLES{reset}");
    println!("  {CLI_NAME} status");
    println!("  {CLI_NAME} wallet balance --json");
    println!("  {CLI_NAME} items list --limit 10");
    println!("  {CLI_NAME} brc100 call getVersion\n");
    println!("{dim}Run '{CLI_NAME} <command> --help' for subcommands and options.{reset}");
}

pub fn print_group_help(group_name: &str, no_color: bool) -> bool {
    let canonical = if group_name == "pay-http" {
        "http"
    } else {
        group_name
    };
    let Some(group) = COMMAND_GROUPS.iter().find(|g| g.name == canonical) else {
        return false;
    };
    let color = !no_color && io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let bold = if color { "\x1b[1m" } else { "" };
    let green = if color { "\x1b[1;32m" } else { "" };
    let reset = if color { "\x1b[0m" } else { "" };

    println!("{green}{CLI_NAME} {}{reset} — {}\n", group.name, group.summary);
    if !group.subcommands.is_empty() {
        println!("{bold}SUBCOMMANDS{reset}");
        for sub in group.subcommands {
            println!("  {:<16}{}", sub.name, sub.summary);
            println!("                  {}", sub.usage);
        }
        println!();
    }
    if !group.examples.is_empty() {
        println!("{bold}EXAMPLES{reset}");
        for ex in group.examples {
            println!("  {ex}");
        }
    }
    true
}

pub fn generate_completions(shell: &str) -> Result<String, CliError> {
    let top_cmds: Vec<&str> = COMMAND_GROUPS.iter().map(|g| g.name).collect();
    let top_joined = top_cmds.join(" ");
    match shell.to_ascii_lowercase().as_str() {
        "bash" => {
            let mut sub_cases = String::new();
            for group in COMMAND_GROUPS {
                if !group.subcommands.is_empty() {
                    let subs: Vec<&str> = group.subcommands.iter().map(|s| s.name).collect();
                    sub_cases.push_str(&format!(
                        "        {}) COMPREPLY=( $(compgen -W \"{}\" -- \"$cur\") ); return 0 ;;\n",
                        group.name,
                        subs.join(" ")
                    ));
                }
            }
            Ok(format!(
                "_handcash_completions() {{\n    local cur prev\n    cur=\"${{COMP_WORDS[COMP_CWORD]}}\"\n    prev=\"${{COMP_WORDS[COMP_CWORD-1]}}\"\n    if [[ $COMP_CWORD -eq 1 ]]; then\n        COMPREPLY=( $(compgen -W \"{top_joined} --help --version\" -- \"$cur\") )\n        return 0\n    fi\n    case \"${{COMP_WORDS[1]}}\" in\n{sub_cases}    esac\n}}\ncomplete -F _handcash_completions {CLI_NAME}\n"
            ))
        }
        "zsh" => {
            let mut desc_lines = String::new();
            for group in COMMAND_GROUPS {
                desc_lines.push_str(&format!(
                    "    '{}:{}'\n",
                    group.name,
                    group.summary.replace(39 as char, "")
                ));
            }
            Ok(format!(
                "#compdef {CLI_NAME}\n_handcash() {{\n  local -a commands\n  commands=(\n{desc_lines}  )\n  _describe 'command' commands\n}}\n_handcash \"$@\"\n"
            ))
        }
        "fish" => {
            let mut out = String::new();
            for group in COMMAND_GROUPS {
                out.push_str(&format!(
                    "complete -c {CLI_NAME} -n '__fish_use_subcommand' -a '{}' -d '{}'\n",
                    group.name,
                    group.summary.replace(39 as char, "")
                ));
                for sub in group.subcommands {
                    out.push_str(&format!(
                        "complete -c {CLI_NAME} -n '__fish_seen_subcommand_from {}' -a '{}' -d '{}'\n",
                        group.name,
                        sub.name,
                        sub.summary.replace(39 as char, "")
                    ));
                }
            }
            Ok(out)
        }
        other => Err(CliError::usage(format!(
            "Unsupported shell '{other}'. Expected one of: bash, zsh, fish"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_global_flags_anywhere() {
        let args: Vec<String> = ["wallet", "balance", "--json", "--bridge", "http://127.0.0.1:4000", "-q"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let parsed = parse_global_args(&args).unwrap();
        assert_eq!(parsed.args, vec!["wallet", "balance"]);
        assert_eq!(parsed.overrides.format, Some(OutputFormat::Json));
        assert_eq!(parsed.overrides.bridge_url.as_deref(), Some("http://127.0.0.1:4000"));
        assert!(parsed.overrides.quiet);
    }

    #[test]
    fn generates_completions_for_all_shells() {
        for sh in ["bash", "zsh", "fish"] {
            let script = generate_completions(sh).unwrap();
            assert!(script.contains("wallet"));
            assert!(script.contains("evidence"));
            assert!(script.contains("http"));
            assert!(script.contains("brc100"));
            assert!(script.contains("trust"));
        }
        assert!(generate_completions("powershell").is_err());
    }
}
