# HandCash Unified Rust Workspace (Linux / macOS / Windows / Android / iOS)

Pure-Rust HandCash wallet workspace built on Aeon UI (`aeon-ui` / `aeon-dioxus` / `aeon-native`: Taffy + Parley + Vello — zero Electron, zero Blitz, zero WebKitGTK, zero Node runtime).

## Workspace Crates

All crates inherit package metadata (`edition = 2021`, `rust-version = 1.85`, `Apache-2.0`) and shared dependency versions from the root `[workspace.package]` and `[workspace.dependencies]` in `native-desktop/Cargo.toml`.

| Crate | Role | Targets |
| --- | --- | --- |
| `handcash-primitives` | Crypto, BIP-39/BRC-42/BRC-43 keys, vault, BRC-39/140 encoding | Linux, macOS, Windows, Android, iOS |
| `handcash-bitcoin` | Transactions, BEEF/BUMP, BRC-150 provenance, script & signing | Linux, macOS, Windows, Android, iOS |
| `handcash-storage` | Bundled SQLite WAL toolbox store, BRC-38 import/export | Linux, macOS, Windows, Android, iOS |
| `handcash-net` | Rustls HTTP/ARC/WhatsOnChain/header fetchers & rate limiting | Linux, macOS, Windows, Android, iOS |
| `handcash-engine` | Wallet layers, spend pipeline, coin selection, projections | Linux, macOS, Windows, Android, iOS |
| `handcash-machines` | Pure-Rust Aeon statecharts (62-chart manifest) | Linux, macOS, Windows, Android, iOS |
| `handcash-shell` | BRC-100 HTTP/HTTPS bridge, LAN peer, durable store, OS seal, `handcash-sidecar` | Linux, macOS, Windows, Android (lib), iOS (lib) |
| `handcash-app` | Shared `HandCashApp` UI (`aeon-native` desktop binary `handcash-aeon`, mobile lib) | Linux, macOS, Windows, Android (lib), iOS (lib) |

## Target-Specific Dependencies & Feature Gates

- **Desktop-only OS crates** (`arboard`, `rfd`, `open`, `ctrlc`) are gated under `cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))` and accessed through `handcash_app::platform`.
- **Linux Wayland clipboard** (`arboard/wayland-data-control`) is gated strictly under `cfg(target_os = "linux")`.
- **OS Credential Store (`keyring`)**:
  - macOS & iOS: `apple-native` (Keychain)
  - Windows: `windows-native` (Credential Manager)
  - Linux: default workspace `keyring` config
  - Android: gated out in `seal.rs` (fails closed until Android Keystore JNI adapter is wired)
- **Profiles**: `dev` (opt-level 2 for `aeon-native`/`taffy`/`cssparser`/`selectors`), `release` (full LTO), `local-install` (thin LTO, 16 CGUs), and `mobile-release` (`opt-level = "z"`, thin LTO).

## Toolchain & Cross-Platform Targets

Toolchain is pinned via `native-desktop/rust-toolchain.toml` (`stable`, `rustfmt`, `clippy`) and target flags/aliases live in `native-desktop/.cargo/config.toml`.

| Platform | Target Triples |
| --- | --- |
| Linux | `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu` |
| macOS | `aarch64-apple-darwin`, `x86_64-apple-darwin` |
| Windows | `x86_64-pc-windows-msvc`, `aarch64-pc-windows-msvc` |
| Android | `aarch64-linux-android`, `x86_64-linux-android` |
| iOS | `aarch64-apple-ios`, `aarch64-apple-ios-sim`, `x86_64-apple-ios` |

## Build, Test & Package

```bash
# From repo root (unified helper)
npm run rust:check
npm run rust:test
npm run rust:clippy
npm run rust:build
node scripts/rust-build.mjs --list-targets

# Direct Cargo aliases (from native-desktop/)
cargo check-all
cargo test-all
cargo clippy-all
cargo build-aeon
cargo build-sidecar

# Package desktop releases
npm run package:linux   # release/HandCash-*-linux.zip (handcash-aeon)
npm run package:win     # release/HandCash-*-win.zip (handcash-aeon.exe)
npm run package:mac     # release/HandCash-*-mac.{dmg,zip}
```
