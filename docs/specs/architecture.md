# Architecture — HandCash Desktop

Current behaviour on `master` (`v2.0.0`).

## Product Shape

HandCash Desktop is a self-custodial, multi-coin BRC-100 wallet built in pure Rust on Aeon UI:

| Part | Path | Role |
| --- | --- | --- |
| Rust workspace | `native-desktop/` | 13-crate Cargo workspace implementing wallet primitives, Bitcoin/SPV, SQLite storage, network, spend engine, Aeon statecharts, BRC-100 bridge, desktop app (`handcash-aeon`), CLI (`handcash-cli`), and mobile libraries. |
| macOS host | `native-macos/` | Swift AppKit host running the Rust `handcash-sidecar`. |
| Android host | `mobile-android/` | Android wrapper mounting `handcash-mobile-app`. |
| Marketplace storefront (external) | `HandCash/BRC-MARKET` (separate repo) | Storefront UI lives outside this repo; wallet-side listing, buy, and settle stay in `handcash-app` (`market_native.rs`). |

## Rust Workspace (`native-desktop/Cargo.toml`)

All crates use Rust 1.89, edition 2021, `Apache-2.0`:

| Crate | Responsibility |
| --- | --- |
| `handcash-shell` (root) | Host runtime: `brc100_server`, `bridge_protocol`, `http_wire`, `ui_server`, `durable`, `durable_cache`, `brc39_archive`, `seal`, `spend_ledger`, `tls_cert`, `release_update`, `brc185`, `brc263`, `log_privacy`, `host_log`, `omarchy_theme`, `paths`, and `handcash-sidecar` binary. |
| `handcash-primitives` | Keys, BIP-32/39/44/84, SLIP-0010, standard HD (`standard_hd.rs`), BRC-42/43 reserved-key rules, BRC-39, BRC-140, `delta_seal`. |
| `handcash-platform` | Platform-neutral abstractions (storage, clipboard TTL, OS helpers). |
| `handcash-bitcoin` | Headers, PoW/chainwork, `beef` + `verify_beef_spv`, script/BIP-143, 1Sat `ord`, BRC-150 provenance, BAP/BRC-248 issuer identity. |
| `handcash-storage` | SQLite WAL store (`PRAGMA synchronous = FULL` on spend commits), BRC-38 export/import, `historyEmptyGuard` / `historyReplaceGuard`. |
| `handcash-net` | Chain probes, header sync/cross-source checks, Arcade/Bitails broadcast verdict classification, rate limiting, fetcher. |
| `handcash-engine` | Spend pipeline, change selection, background sweeps with generation/cancel fence, kernel fate classifiers, scheduler, projector. |
| `handcash-machines` | Pure-Rust `aeon_primitives::Statechart` implementations (`HandCashChart`). |
| `handcash-app` | Wallet UI & services (`ui/`, `native_ui/` `AeonTree`), BRC-100 native handler, BNT/IPT, market, swaps, multi-coin, Solana (Labs), messaging. |
| `handcash-cli` | CLI wallet & BRC-105 HTTP 402 client (`handcash http fetch|probe`). |
| `handcash-webview` | Optional sandboxed guest browser process (GTK/WebKitGTK on Linux) for Labs in-app browser; main-frame-only IPC. |
| `handcash-mobile-ffi` | C-FFI bridge for mobile hosts. |
| `handcash-mobile-app` | Pure-Rust Android `aeon-native` library and platform adapters (`KeychainSealer`, `DeviceAuth`). |

## Desktop Renderer & Binaries

`handcash-app` declares feature-gated binaries:

- **`handcash-aeon`** (`--no-default-features --features aeon`) — Primary desktop renderer built on `aeon-native` (Taffy layout, Parley text, Vello GPU rendering).
- **`handcash-desktop`** (`--no-default-features --features desktop`) — Opt-in fallback (`--desktop` / `HANDCASH_USE_DESKTOP=1`) using Dioxus desktop WebView.
- **`handcash-rsi`** (`--features aeon`) — Headless render/eval harness for UI regression testing.
- **`handcash-demo`** (`--features aeon`) — Demo harness for native Aeon surfaces.

`yeslogic-fontconfig-sys` is patched under `native-desktop/patches/yeslogic-fontconfig-sys` so `aeon-native` (`dlopen`) and `aeon-servo` (direct `Fc*`) coexist cleanly.

## UI Stack (Aeon Only)

1. **Layers:** domain → tagged path → statechart (`handcash-machines`) → `data-aeon-state` → `aeon-native` / `aeon-dioxus`.
2. **Statecharts first:** Screen transitions are chart events, not ad-hoc UI flags, enforced by `native-desktop/crates/handcash-app/src/aeon_adherence.rs`.
3. **Single UI framework:** No Tailwind, shadcn, or secondary CSS/UI stacks.

## Build, Install & Branch Rules

- **Default branch:** `master`.
- **Local Linux install:** `./scripts/install-local.sh` builds the `local-install` profile (`opt-level = 1`, no LTO) and installs `handcash-aeon` (and `handcash-webview`) to `~/Applications/handcash/HandCash` (override with `HANDCASH_INSTALL_DIR`).
- **Release builds:** `release` profile (`lto = "thin"`, `codegen-units = 16`, `strip = true`), triggered by `vX.Y.Z` tags.
- **Data safety:** Changing renderer never moves, merges, or wipes existing wallet-data folders. An OS advisory lock prevents concurrent instances from opening the same data directory.

## Out of Scope / Non-Goals

- Marketplace storefront UI (lives in `HandCash/BRC-MARKET`).
- Non-BRC-100 web-app connect paths.

## Related Docs

- [`native-desktop/README.md`](../../native-desktop/README.md)
- [`docs/specs/custody-and-sync.md`](./custody-and-sync.md)
- [`docs/specs/brc100-and-identity.md`](./brc100-and-identity.md)
- [`docs/specs/security-and-licensing.md`](./security-and-licensing.md)
