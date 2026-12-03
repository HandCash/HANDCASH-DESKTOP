# HandCash CLI (`handcash`)

Self-custodial BRC-100 command-line interface for HandCash Desktop, designed around a clean noun-verb command hierarchy, machine-readable JSON output, named config profiles, semantic exit codes, and shell completions.

## Architecture

`handcash-cli` talks to the running HandCash Desktop over its local BRC-100 HTTP bridge (`http://127.0.0.1:3321` by default). It never reads vault keys directly and respects Desktop unlock state, BRC-249 account holding, and BRC-100 origin permissions.

## Build & Run

```bash
cargo build --manifest-path native-desktop/Cargo.toml -p handcash-cli --release
./native-desktop/target/release/handcash --help
```

## Command Groups

| Category | Command | Purpose |
| --- | --- | --- |
| CORE | `handcash status` | Bridge health, version, network, block height, auth status |
| CORE | `handcash auth <status|whoami|wait>` | Authentication state and identity public key |
| WALLET | `handcash wallet <balance|network|height|header>` | Spendable/pending/total balance and chain queries |
| WALLET | `handcash activity list` | Recent wallet actions/transactions |
| WALLET | `handcash outputs <list|relinquish>` | Basket output inspection and relinquishment |
| ASSETS | `handcash items list` | 1sat collectables in the `1sat` basket |
| ASSETS | `handcash tokens list` | BNT and countersigned IPT token assets |
| IDENTITY | `handcash certs list` | Stored BRC-52 certificates |
| PROTOCOL | `handcash crypto <pubkey|sign|verify|hmac|encrypt|decrypt>` | BRC-42/43 key derivation, signing, HMAC, and encryption |
| PROTOCOL | `handcash brc100 <methods|call>` | Raw BRC-100 bridge method invocation |
| UTILITIES | `handcash config <show|path|get|set|reset|profile>` | Persistent settings and named profiles |
| UTILITIES | `handcash doctor` | Bridge, config, and authentication diagnostics |
| UTILITIES | `handcash completions <bash|zsh|fish>` | Shell completion scripts |

## Global Flags

- `-j, --json` — Machine-readable JSON output
- `-f, --format <table|json|plain>` — Output format (default: `table`)
- `--bridge <url>` — Override bridge URL (`HANDCASH_BRIDGE_URL`)
- `--origin <origin>` — Override `Origin` header (`HANDCASH_ORIGIN`)
- `-p, --profile <name>` — Select named config profile (`HANDCASH_PROFILE`)
- `--timeout <secs>` — HTTP timeout in seconds (default: `15`)
- `--full` — Show full keys, txids, and outpoints without abbreviation
- `-q, --quiet` — Suppress headings and empty notices
- `-v, --verbose` — Log bridge HTTP requests to stderr
- `--no-color` — Disable ANSI styling (also respects `NO_COLOR`)

## Exit Codes

| Code | Meaning |
| --- | --- |
| `0` | Success |
| `1` | Runtime or bridge API error |
| `2` | Invalid arguments / usage error |
| `3` | Wallet locked / authentication required |
| `4` | HandCash Desktop bridge unreachable |
