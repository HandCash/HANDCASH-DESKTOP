# CLAUDE.md — HandCash Desktop

Guidance for coding agents in this repository. See also [`AGENTS.md`](AGENTS.md) and `.cursor/rules/*.mdc`.

## Core Invariants

1. **Aeon UI is the only UI stack** — Pure-Rust `aeon-native` / `aeon-ui` / `aeon-dioxus`, with statecharts in `native-desktop/crates/handcash-machines/` (`aeon_adherence.rs` enforces statechart discipline). No second UI framework.
2. **BRC-100 / BSVA bridge** — Loopback ports `3321` (HTTP) / `2121` (HTTPS) in `native-desktop/src/brc100_server.rs` and `native-desktop/crates/handcash-app/src/brc100_native.rs`. Keep the HandCash migrate contract and its docs in step. Marketplace storefront UI lives in the separate `HandCash/BRC-MARKET` repository.
3. **Wallet layers** — Keep custody (`handcash-primitives`), local state (`handcash-storage`), chain ingest (`handcash-net` / `handcash-engine`), and BRC-39 history replication strictly separated. Refresh = chain ingest only; never conflate with history sync. See [`docs/specs/custody-and-sync.md`](docs/specs/custody-and-sync.md).
4. **Default branch** — Pure-Rust desktop work targets `master`.

## Specifications

Current technical specifications live in [`docs/specs/`](docs/specs/).
