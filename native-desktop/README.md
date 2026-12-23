# HandCash Rust Workspace

Pure-Rust HandCash wallet workspace targeting Linux, macOS, Windows, Android, and iOS, built on Aeon UI (`aeon-native`: Taffy layout, Parley text, Vello GPU rendering).

## Workspace Crates

All crates inherit package metadata (`edition = 2021`, `rust-version = 1.89`, `Apache-2.0`) and shared dependency versions from `[workspace.package]` and `[workspace.dependencies]` in [`Cargo.toml`](Cargo.toml).

| Crate | Role | Targets |
| --- | --- | --- |
| `handcash-primitives` | Crypto, BIP-39/44/84, SLIP-0010, BRC-42/43 keys, vault, BRC-39/140 encoding | Desktop, Android, iOS |
| `handcash-platform` | Platform-neutral storage, clipboard TTL, and OS abstractions | Desktop, Android, iOS |
| `handcash-bitcoin` | Headers, PoW/chainwork, BEEF/SPV verification, script/BIP-143, 1Sat `ord`, BRC-150 provenance | Desktop, Android, iOS |
| `handcash-storage` | Bundled SQLite WAL store, BRC-38 import/export, history overwrite guards | Desktop, Android, iOS |
| `handcash-net` | Rustls HTTP clients, ARC/chain fetchers, header sync, rate limiting | Desktop, Android, iOS |
| `handcash-engine` | Spend pipeline, coin selection, background sweeps, projections | Desktop, Android, iOS |
| `handcash-machines` | Pure-Rust Aeon statecharts (`aeon-primitives`) | Desktop, Android, iOS |
| `handcash-shell` | Local BRC-100 HTTP/HTTPS bridge, LAN peer, durable store, OS keyring seal, `handcash-sidecar` | Desktop, Android (lib), iOS (lib) |
| `handcash-app` | Shared wallet UI and services (`handcash-aeon` primary binary, `handcash-desktop` fallback) | Desktop, Android (lib), iOS (lib) |
| `handcash-cli` | CLI wallet and BRC-105 HTTP 402 client | Desktop |
| `handcash-webview` | Optional sandboxed guest browser process for Labs in-app browser | Desktop |
| `handcash-mobile-ffi` | C-FFI bridge for mobile hosts | Android, iOS |
| `handcash-mobile-app` | Android `aeon-native` library and platform adapters | Android |

## Target-Specific Dependencies & Profiles

- **Desktop-only OS crates** (`arboard`, `rfd`, `open`, `ctrlc`) are gated under `cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))`.
- **OS Credential Store (`keyring`):** macOS/iOS use `apple-native` (Keychain), Windows uses `windows-native` (Credential Manager), Linux uses the system secret service, and Android uses its native Keystore adapter.
- **Build profiles:**
  - `dev` — `opt-level = 2` for layout/CSS crates (`aeon-native`, `taffy`, `cssparser`, `selectors`).
  - `release` — `lto = "thin"`, `codegen-units = 16`, `strip = true`.
  - `local-install` — fast incremental optimized build (`opt-level = 1`, no LTO) used by `scripts/install-local.sh`.
  - `mobile-release` — size-optimized (`opt-level = "z"`, `lto = "thin"`, `codegen-units = 1`, `strip = true`).

## Supported Target Triples

Toolchain is pinned via [`rust-toolchain.toml`](rust-toolchain.toml) (`stable`, `rustfmt`, `clippy`); target flags and aliases live in [`.cargo/config.toml`](.cargo/config.toml).

| Platform | Target Triples |
| --- | --- |
| Linux | `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu` |
| macOS | `aarch64-apple-darwin`, `x86_64-apple-darwin` |
| Windows | `x86_64-pc-windows-msvc`, `aarch64-pc-windows-msvc` |
| Android | `aarch64-linux-android`, `x86_64-linux-android` |
| iOS | `aarch64-apple-ios`, `aarch64-apple-ios-sim`, `x86_64-apple-ios` |

## Build & Test

```bash
# From native-desktop/
cargo run -p handcash-app --bin handcash-aeon

# Workspace aliases (.cargo/config.toml)
cargo check-all
cargo test-all
cargo clippy-all
cargo build-aeon
cargo build-sidecar
```
