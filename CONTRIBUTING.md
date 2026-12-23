# Contributing to HandCash Desktop

Thank you for your interest in contributing to HandCash Desktop. All contributions are licensed under the [Apache License, Version 2.0](LICENSE).

If you have found a security vulnerability, **do not open a public issue or pull request** — follow [`SECURITY.md`](SECURITY.md) instead.

## Repository Layout

- `native-desktop/` — 13-crate Rust workspace: wallet primitives, Bitcoin/SPV, SQLite storage, network, spend engine, Aeon statecharts, BRC-100 bridge, desktop app (`handcash-aeon`), CLI (`handcash-cli`), and mobile libraries.
- `native-macos/` — Swift AppKit host for macOS.
- `mobile-android/` — Android host wrapper for `handcash-mobile-app`.
- `docs/` — Protocol guides, technical specifications, and licensing documentation.
- `scripts/` — Packaging, install, and release helper scripts.

## Architecture Conventions

- **Statecharts first:** Screen flows are modeled as pure-Rust statecharts in `native-desktop/crates/handcash-machines/` and projected through Aeon UI (`handcash-app`). Keep `aeon_adherence` tests green.
- **Wallet layer boundaries:** Keep custody (`handcash-primitives`), local state (`handcash-storage`), chain ingest (`handcash-net` / `handcash-engine`), and BRC-39 history backup strictly separated. See [`docs/specs/custody-and-sync.md`](docs/specs/custody-and-sync.md).
- **Protocol surface:** Follow BRC-100 / BSVA open wallet standards for app connections and permissions.
- **Default branch:** Target pull requests against `master`.

## Local Development & Verification

Requires Rust **1.89+** (`rustup` stable toolchain).

```bash
cd native-desktop
cargo run -p handcash-app --bin handcash-aeon
```

Before opening a pull request, run the checks relevant to your changes:

```bash
cd native-desktop
cargo check-all
cargo test-all
cargo clippy-all
```

To build and install locally on Linux:

```bash
./scripts/install-local.sh
```

## Pull Requests

- Keep pull requests focused on one clear change.
- Add or update unit and statechart tests for behavior changes and bug fixes.
- Fill out the pull request template with what changed and which checks you ran.
- Never commit secrets, `.env` files, private keys, or wallet data directories.
