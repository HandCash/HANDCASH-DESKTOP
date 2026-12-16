# CLAUDE.md — HandCash Desktop

Guidance for Claude Code in this repository. Cursor agents also follow `.cursor/rules/*.mdc` and `AGENTS.md`.

## Enforce

1. **Aeon UI is the only UI stack** — `aeon-ui-engine` / `@aeon-ui/*`, XState machines in `src/machines/`, `data-aeon-*` projection, brand via `applyBrandPalette`. Details: `.cursor/rules/aeon-ui.mdc`.
2. **BRC-100 / BSVA bridge** — ports 2121/3321, `native-desktop/src/brc100_server.rs`, `src/wallet/brc100Handler.ts`, permissions, HandCash migrate methods. Keep the migrate contract and its client mirror in step (same change set). The marketplace storefront is the separate `HandCash/BRC-MARKET` repo. Details: `.cursor/rules/brc100-bsva.mdc`.
3. **Wallet layers** — Refresh = chain ingest; BRC-39 = history replica of toolbox IndexedDB. Do not conflate. SSoT: `src/wallet/layers.ts`. Remittance ≠ latch state; messagebox ≠ custody — see `docs/wallet-p2p-messagebox.md`.
4. **Repo-wide sweep on push** — when pushing (and committing to push), inspect the whole repository—not just the current subfolder or your own chat's edits—and sweep in all completed work across the repo so finished changes do not get left behind, excluding only clearly incomplete or in-progress WIP (such as active edits from another running chat). Details: `.cursor/rules/version-on-push.mdc`.

## Upstream Aeon

Shared primitives live in `~/AeonUI`. Fix/extend the engine there, publish/bump `aeon-ui-engine`, then consume here. Do not fork Aeon compounds inside Desktop.

## Specs, ledgers, archive

Current behaviour: `docs/specs/`. Open work and status: `docs/ledgers/`. Superseded plans and audits are history only: `docs/archive/`.

## Out of scope here

No Tailwind/shadcn or other second UI stack. Marketplace storefront UI belongs in the separate `HandCash/BRC-MARKET` repo (Aeon).
