# Contributing to HandCash Desktop

Thank you for your interest in contributing to HandCash Desktop. All contributions are licensed under the [Apache License, Version 2.0](LICENSE).

If you have found a security vulnerability, **do not open a public issue or pull request** — follow [`SECURITY.md`](SECURITY.md) instead.

## Repository Layout

- `src/` — Shared `@handcash/wallet-ui` core (XState machines in `src/machines/`, wallet layers in `src/wallet/`, UI components in `src/components/`).
- `native-desktop/` — Rust desktop workspace (`handcash-aeon`, local BRC-100 HTTP(S) bridge, host services).
- `native-macos/` — Swift AppKit host for macOS.
- `mobile/` — Capacitor mobile shell sharing `@handcash/wallet-ui`.
- `packages/wallet-engine/` — Legacy durable BRC-100 wallet engine (retains its upstream third-party notices).

## Architecture Conventions

- **Statecharts before JSX:** Screen flows are modeled as XState machines under `src/machines/` and projected through Aeon UI. Keep `src/machines/aeonAdherence.test.ts` green and do not grow its allowlist.
- **Wallet layer boundaries:** Keep custody, local state, chain ingest, and BRC-39 history backup separated per `src/wallet/layers.ts`.
- **Protocol surface:** Follow BRC-100 / BSVA open wallet standards for app connections and permissions.
- **Branches:** Rust desktop work targets the `rust` branch.

For deeper engineering context, see [`AGENTS.md`](AGENTS.md) and [`README.md`](README.md).

## Local Development & Verification

```bash
npm install
npm run dev
```

Before opening a pull request, run the checks relevant to your changes:

```bash
npm test                 # Vitest unit & statechart suite
npm run test:brc100      # BRC-100 conformance tests
npm run build            # wallet-engine build, TypeScript check, Vite build
```

For Rust workspace changes (`native-desktop/`):

```bash
npm run rust:check
npm run rust:test
npm run rust:clippy
```

## Pull Requests

- Keep PRs focused on one clear change.
- Add or update unit/statechart tests for behavior changes and bug fixes.
- Fill out the pull request template with what changed and which checks you ran.
- Never commit secrets, `.env` files, private keys, or wallet data directories.
