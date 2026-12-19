# Architecture — HandCash Desktop

Current behaviour at `rust` (`9230b967`, `v1.3.728`). Zero Electron, zero Blitz, zero separate Alpha source, zero marketplace storefront UI.

## Product shape

HandCash Desktop is a self-custodial BRC-100 wallet built on Aeon UI. The workspace holds three cooperating parts that must never drift into duplicate wallet UIs:

| Part | Path | Role |
|---|---|---|
| Shared TS wallet & UI package | `src/` (`@handcash/wallet-ui`) | Shared wallet domain, statecharts, CSS (`handcash.css`, `layout-compact.css`), and React/Aeon components reused with Mobile. |
| Pure-Rust Desktop & Mobile workspace | `native-desktop/` | 13-crate Cargo workspace (zero Node/TS at runtime) implementing wallet core, statecharts, bridge, native renderer, and Android host. |
| Marketplace storefront (external) | `HandCash/BRC-MARKET` (separate repo) | Storefront UI lives outside this repo; wallet listing, buy, and settle stay here (`src/wallet/market*`, `market_native.rs`). |

## Rust workspace (`native-desktop/Cargo.toml`)

All crates use Rust 1.89, edition 2021, `Apache-2.0`:

| Crate | Responsibility |
|---|---|
| `handcash-shell` (root) | Host runtime: `brc100_server`, `bridge_protocol`, `http_wire`, `ui_server`, `durable`, `durable_cache`, `brc39_archive`, `seal`, `spend_ledger`, `tls_cert`, `release_update`, `brc185`, `brc263`, `log_privacy`, `host_log`, `omarchy_theme`, `paths`, and `handcash-sidecar` binary. |
| `handcash-primitives` | Keys, BIP-32/39/44/84, SLIP-0010, standard HD (`standard_hd.rs`), BRC-42/43 reserved-key rules, BRC-39, BRC-140, `delta_seal`. |
| `handcash-platform` | Platform-neutral abstractions (storage, clipboard TTL, OS helpers). |
| `handcash-bitcoin` | Headers, PoW/chainwork, `beef` + `verify_beef_spv`, script/BIP-143, 1Sat `ord`, BRC-150 provenance, BAP/BRC-248 issuer identity. |
| `handcash-storage` | SQLite WAL store (`PRAGMA synchronous = FULL` on spend commits), BRC-38 export/import, `historyEmptyGuard` / `historyReplaceGuard`. |
| `handcash-net` | Chain probes, header sync/cross-source checks, Arcade/Bitails broadcast verdict classification, rate limiting, fetcher. |
| `handcash-engine` | Spend pipeline, change selection, background sweeps with generation/cancel fence, kernel fate classifiers, scheduler, projector. |
| `handcash-machines` | Pure-Rust `aeon_primitives::Statechart` implementations (`HandCashChart`) mirroring `src/machines/machineManifest.ts` (**57 / 57** manifest charts migrated). |
| `handcash-app` | Wallet UI & services (`ui/` Dioxus+Aeon, `native_ui/` `AeonTree`), BRC-100 native handler, BNT/IPT, market, swaps, multi-coin, Solana (Labs), messaging. |
| `handcash-cli` | CLI wallet & BRC-105 HTTP 402 client (`handcash http fetch|probe`). |
| `handcash-webview` | Optional sandboxed guest browser process (GTK/WebKitGTK on Linux) for Labs in-app browser; main-frame-only IPC. |
| `handcash-mobile-ffi` | C-FFI bridge for mobile hosts. |
| `handcash-mobile-app` | Pure-Rust Android `aeon-native` shell + `android_adapters.rs` (`KeychainSealer`, `DeviceAuth`). |

## Desktop renderer & binaries

`handcash-app` declares feature-gated binaries:

- **`handcash-aeon`** (default: `--features aeon,aeon-servo`, optional `servo`) — Primary Linux dev, local install, and packaged renderer. Pure-Rust `aeon-native` (`0.3.5`: Taffy + Parley + Vello). Embeds `aeon-servo` only when the `servo` feature is enabled.
- **`handcash-desktop`** (`--no-default-features --features desktop`) — Opt-in fallback (`--desktop` / `HANDCASH_USE_DESKTOP=1`) using Dioxus desktop WebView (WebKitGTK / WKWebView / WebView2).
- **`handcash-rsi`** (`--features aeon`) — Headless render/eval binary driving `.alignity/renders`.
- **`handcash-demo`** (`--features aeon`) — Demo harness for native Aeon surfaces.

`yeslogic-fontconfig-sys` is patched under `native-desktop/patches/yeslogic-fontconfig-sys` so `aeon-native` (`dlopen`) and `aeon-servo` (direct `Fc*`) coexist cleanly.

## UI stack (Aeon only)

1. **Layers:** domain → tagged path → statechart (`src/machines/` / `handcash-machines`) → `data-aeon-state` → `@aeon-ui/*` / `aeon-dioxus` / `aeon-native` → shared `src/styles/handcash.css` + `layout-compact.css`.
2. **Statecharts before JSX/RSX:** Screen transitions are chart events, not ad-hoc `useState` / `use_signal` flags. Enforced by `src/machines/aeonAdherence.test.ts` (TS) and `native-desktop/crates/handcash-app/src/aeon_adherence.rs` (Rust).
3. **No second UI framework:** No Tailwind, shadcn, or MUI.
4. **Shared `aeon-native` engine:** Primitives live in `~/AeonUI` and are consumed from crates.io (`aeon-core 0.5.0`, `aeon-dioxus 0.6.0`, `aeon-native 0.3.5`, `aeon-primitives 0.5.0`, `aeon-servo 0.2.0`, `aeon-ui 0.6.0`).

## Build, local install & branch rules

- **Rust work branch:** `rust` (never push Rust work to `master`/`main`).
- **Local install:** `./scripts/install-local.sh` builds `local-install` profile (`opt-level = 1`, no LTO) and installs `/home/spider/Applications/handcash/HandCash/handcash-aeon` (+ `handcash-webview`).
- **Release builds:** `release` profile (`lto = true`, `codegen-units = 1`, `strip = true`), triggered by `vX.Y.Z` tags.
- **Data safety:** Changing renderer never moves, merges, or wipes existing wallet-data folders. An OS advisory lock prevents concurrent instances from opening the same data directory (`HC-S47-01`).

## Out of scope / non-goals

- No Electron or Blitz runtime.
- No marketplace storefront UI (lives in `HandCash/BRC-MARKET`).
- No non-BRC-100 web-app connect path.
- No separate Alpha wallet codebase.

## Related docs

- Live ledgers: [`docs/ledgers/rust-parity.md`](../ledgers/rust-parity.md), [`docs/ledgers/rust-mobile-plan.md`](../ledgers/rust-mobile-plan.md), [`docs/ledgers/brc-coverage.md`](../ledgers/brc-coverage.md), [`docs/ledgers/security-remediation.md`](../ledgers/security-remediation.md)
- Detailed companions: [`docs/handcash-three-parts.md`](../handcash-three-parts.md), [`docs/rust-statechart-migration-plan.md`](../rust-statechart-migration-plan.md)
