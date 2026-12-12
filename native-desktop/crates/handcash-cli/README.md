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
| WALLET | `handcash evidence <summary|receipts|holdings|certificates>` | Scoped read-only AI-agent evidence JSON (settled vs unconfirmed/proposed, redacted) |
| WALLET | `handcash activity list` | Recent wallet actions/transactions |
| WALLET | `handcash outputs <list|relinquish>` | Basket output inspection and relinquishment |
| ASSETS | `handcash items list` | 1sat collectables in the `1sat` basket |
| ASSETS | `handcash tokens list` | BNT and countersigned IPT token assets |
| IDENTITY | `handcash certs list` | Stored BRC-52 certificates |
| IDENTITY | `handcash trust <whoami|sign-directory|sign-app-cert|verify>` | Sign & verify service directories and first-party app certificates |
| PROTOCOL | `handcash crypto <pubkey|sign|verify|hmac|encrypt|decrypt>` | BRC-42/43 key derivation, signing, HMAC, and encryption |
| PROTOCOL | `handcash http <fetch|probe>` (alias: `pay-http`) | BRC-105 HTTP 402 micropayment client with `--max-sats` guard |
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

## Trust Root & App Certificates

All trust-root signing calls HandCash Desktop's local BRC-100 bridge (`createSignature`, `protocolID: [2, "handcash trust root"]`, `keyID: "1"`, `counterparty: "anyone"`) so no raw private key ever leaves the app. Switch HandCash Desktop to the dedicated trust-root Vault Account before signing:

```bash
# Verify the active Desktop account matches the pinned HandCash root key
handcash trust whoami

# Sign /.well-known/handcash-service.json (seq: 1) and print X-HandCash-Service-Directory header
handcash trust sign-directory \
  --seq 1 \
  --backup-url https://brc-cloud.bcryderman.workers.dev \
  --app-certifier 027bf8f661e41618907329e78a0460ffe4a9b3c59dbc9fda49ccb4e08317b7de55 \
  --header \
  --out handcash-service.json

# Sign a first-party AppIdentityCertificate and emit the X-HandCash-App-Cert header
handcash trust sign-app-cert \
  --app-key 02... \
  --name HandCash \
  --origin https://handcash.io \
  --capability handle-claim \
  --header-only

# Verify any signed service directory or app cert offline (raw JSON or base64url header)
handcash trust verify handcash-service.json
```

## AI-Agent Read-Only Evidence Queries

`handcash evidence` provides scoped, strictly read-only JSON queries over the local BRC-100 bridge for AI assistants operating on authorized wallet slices:

- Defaults to structured JSON (`handcash.evidence.<kind>.v1`); pass `--format table` or `--format plain` for human-readable output.
- Enforces a strict read-only BRC-100 method allowlist (never calls `createAction`, `signAction`, `createSignature`, `decrypt`, `relinquishOutput`, or `sendCoins`, and refuses `includeCustomInstructions=true` or raw locking-script dumps).
- Classifies every record fail-closed into `verified_settled` (confirmed / Merkle- or BEEF-backed / BRC-150 origin-verified), `unconfirmed`, `proposed` (`nosend` / `unsigned` / `draft`), `failed`, or `unknown`.
- Strips private keys, `customInstructions`, raw BEEF/tx bytes (retaining only SHA-256 BEEF digests), certificate `keyring*` structures, and certificate field values (retaining sorted `fieldNames` only), and scrubs WIF/`xprv`/PEM/Bearer/secret patterns from free-text descriptions and labels.

```bash
handcash evidence summary
handcash evidence receipts --settled-only --limit 25
handcash evidence holdings --basket default --basket 1sat --include-tokens
handcash evidence certificates --state settled
```

## BRC-105 HTTP Micropayments (402 Payment Required)

`handcash http` (alias `handcash pay-http`) performs pay-per-request HTTP calls over HandCash Desktop's local BRC-100 bridge:

- Enforces a bounded `--max-sats` guard (default `1000` sats; `--max-sats 0` forbids spending) **before** calling `getPublicKey` or `createAction`.
- Strictly parses BRC-105 402 headers (`x-bsv-payment-version: 1.0`, `x-bsv-payment-satoshis-required`, `x-bsv-auth-identity-key`, `x-bsv-payment-derivation-prefix`, optional `x-bsv-payment-transports` and `x-bsv-payment-known-txids`).
- Derives a BRC-29 P2PKH output (`protocolID: [2, "3241645161d8"]`), builds a `noSend: true` action via `createAction`, prepares `x-bsv-payment` (header or `multipart/form-data` fallback, aborting the reservation via `abortAction` if transport preparation fails), submits once via `sendWith`, and never auto-pays a second 402.
- Structured JSON (`--json`, schema `handcash.http.brc105.v1`) never emits raw BEEF bytes, raw `derivationPrefix`/`derivationSuffix`, or sensitive HTTP headers (`Authorization`, `Cookie`, `Set-Cookie`, `x-bsv-payment`).

```bash
# Inspect a 402 price quote without spending
handcash http probe https://api.example.com/paid --json

# Fetch with an explicit spend cap
handcash http fetch https://api.example.com/paid --max-sats 500 --json

# POST JSON payload via the pay-http alias
handcash pay-http https://api.example.com/submit -d '{"q":"bsv"}' --max-sats 250 --json
```
