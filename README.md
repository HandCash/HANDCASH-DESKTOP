# HandCash Desktop

Official HandCash **desktop wallet** (`v2.0.0`) — self-custodial, multi-coin, built on the BSV Association open [BRC-100](https://brc.dev/100) wallet interface (same protocol surface as [bsv-desktop](https://github.com/bsv-blockchain/bsv-desktop)).

## What you get

- **Self-custodial vault** — AES-GCM + PBKDF2 encrypted local vault with recovery phrase & key-slice backups, plus optional BRC-39 encrypted history backup and automatic multi-device cooperative account holding (BRC-208 / BRC-249 over BRC-246 v2 vault links).
- **BSV & open BRC-100 app ecosystem** — Local BRC-100 bridge on `http://127.0.0.1:3321` (+ HTTPS `https://127.0.0.1:2121`) for compliant `@bsv/sdk` `WalletClient` apps, with per-origin grants, human-readable approval prompts, BRC-73 spending authorizations, BRC-138 identity proofs, and full Activity audit logging (`ACTION` / `DENIED`).
- **Native multi-coin support** — Hold, receive, and send **BSV**, **Litecoin (LTC)**, **Bitcoin Cash (BCH)**, **Bitcoin (BTC)**, **Dogecoin (DOGE)** (BRC-213, SPV burial verified on local header chains), **Arc USD** (native Circle USDC on Circle Arc EVM), and experimental **Solana (SOL) & SPL / Token-2022 tokens** (including Solana USDC/USDT, under **Settings → Labs**). Non-BSV coins use standard BIP-44/84 & SLIP-0010 HD derivation with Ephemeral Stealth identity payments; Ethereum mainnet ETH/USDC is not supported. See [`docs/multi-coin-and-swaps.md`](docs/multi-coin-and-swaps.md).
- **Built-in cross-chain swaps & experimental wrapping** — Swap between BSV, LTC, BCH, BTC, DOGE, and Arc USD via direct wallet-to-wallet atomic HTLC swaps (BRC-256 + offer book + watchtower) or the Exolix fixed-rate route (BSV/LTC/BCH/BTC/DOGE). Experimental Arc USDC → BNT-backed claim unit wrapping is available under **Settings → Labs → Wrap USDC (Arc)**.
- **Collectables, Tokens & Market** — 1Sat Ordinals (`1sat`, BRC-147/150/164/165 offline ancestry proofs), Bitcoin Native Tokens (`bntft` / `bntnft`, BRC-255), Issuer-Permissioned Tokens (`iptft` / `iptnft`, BRC-253), and decentralized `ordinal-v2` HandCash Market listings.
- **P2P Messaging & Calls** — Pairwise BRC-33 messagebox and BRC-246 v2 direct channels with BRC-78 sealed envelopes and BRC-218 chat payments.
- **Statechart-first Aeon UI & pure-Rust desktop app** — Linux development and packaging use pure-Rust `handcash-aeon` (`aeon-native`: Taffy + Parley + Vello, no Node runtime), with `handcash-desktop` as an opt-in fallback (`--desktop` / `HANDCASH_USE_DESKTOP=1`) and `native-macos/` + Rust `handcash-sidecar` on macOS. Desktop and Mobile (`HANDCASH-MOBILE`) share the `@handcash/wallet-ui` core.

## Documentation

| Topic | Document |
|---|---|
| Lean specs (current behaviour) | [`docs/specs/`](docs/specs/) |
| Live ledgers (open work and status) | [`docs/ledgers/`](docs/ledgers/) |
| Superseded plans & audits (history only) | [`docs/archive/`](docs/archive/) |
| Multi-coin support, swaps, wrapping & multi-currency permissions | [`docs/multi-coin-and-swaps.md`](docs/multi-coin-and-swaps.md) |
| Draft coin BRCs (BRC-213, BRC-214, BRC-256, BRC-212, BNT backed) | [`docs/bsva/brcs/coins/README.md`](docs/bsva/brcs/coins/README.md) |
| Asset actions, bridge methods & permissions | [`docs/asset-actions-and-permissions.md`](docs/asset-actions-and-permissions.md) |
| BRC wallet feature map (Connect → BRC-100 integrator guide) | [`docs/brc-wallet-feature-map.md`](docs/brc-wallet-feature-map.md) |
| Partner BRC-100 bridge FAQ | [`docs/partner-brc100-faq.md`](docs/partner-brc100-faq.md) |
| Wallet-to-app identity proof (BRC-138) | [`docs/wallet-to-app-identity-proof.md`](docs/wallet-to-app-identity-proof.md) |
| Unified Rust workspace (Linux / macOS / Windows / Android / iOS) | [`native-desktop/README.md`](native-desktop/README.md) |
| Product vision & roadmap | [`docs/handcash-product-vision-and-roadmap.md`](docs/handcash-product-vision-and-roadmap.md) |
| Three-part Desktop/Mobile architecture | [`docs/handcash-three-parts.md`](docs/handcash-three-parts.md) |
| P2P messaging & messagebox | [`docs/wallet-p2p-messagebox.md`](docs/wallet-p2p-messagebox.md) |
| Licensing, BSVA Apache-2.0 relicense & patent audit | [`docs/bsva-apache-relicense.md`](docs/bsva-apache-relicense.md) · [`docs/nchain-patent-pledge-audit.md`](docs/nchain-patent-pledge-audit.md) |

## License

HandCash Desktop is licensed under the [Apache License, Version 2.0](LICENSE). Third-party dependencies retain their own licenses and notices; historical notices for the removed legacy Toolbox snapshot (`packages/wallet-engine/`) remain in git history (restored in `df57bc65`) — see [`docs/bsva-apache-relicense.md`](docs/bsva-apache-relicense.md) and [`docs/specs/security-and-licensing.md`](docs/specs/security-and-licensing.md).

## Mac install (before notarization)

> **Ad-hoc signed Mac build.** Notarization comes later. Builds carry a valid ad-hoc signature, so Gatekeeper asks for confirmation rather than refusing to launch.

1. Download **HandCash-*-mac.dmg** from [GitHub Releases](https://github.com/HandCash/HANDCASH-DESKTOP/releases) (arm64 or x64).
2. Drag HandCash into **Applications**.
3. Clear the download quarantine flag, then open the app:

```bash
xattr -cr /Applications/HandCash.app
```

4. **Check for updates** in Settings opens a new DMG — do not use “Restart to update” until the app is notarized (ShipIt is disabled on purpose).

Step 3 is required because the build is not notarized yet. The alternative is to open it once, dismiss the warning, then allow it under **System Settings → Privacy & Security → Open Anyway**. On macOS 15 and later, right-click → Open no longer bypasses Gatekeeper, so prefer `xattr`.

### Repairing a build older than v1.2.11

Those builds shipped with only the linker's default signature, which Apple Silicon rejects as **“damaged”** no matter how often you clear quarantine. Re-sign in place, or just install v1.2.11+:

```bash
xattr -cr /Applications/HandCash.app
codesign --force --deep --sign - /Applications/HandCash.app
```

## Linux install (prebuilt portable ZIP)

> **Portable ZIP.** No `.deb`, AppImage, or Flatpak wrapper yet. Release builds are compiled on Ubuntu 24.04 and require **glibc 2.39+** (e.g., Ubuntu 24.04+, Linux Mint 22+, Fedora 40+, Arch/Omarchy).

1. Download the ZIP for your architecture from [GitHub Releases](https://github.com/HandCash/HANDCASH-DESKTOP/releases) (no repo clone needed):
   - **x86_64 (Intel/AMD):** `HandCash-<version>-x64-linux.zip`
   - **arm64 (aarch64):** `HandCash-<version>-arm64-linux.zip`
2. Check your glibc version if unsure (`ldd --version`), and check your architecture with `uname -m`.
3. Extract the archive and launch the app:

```bash
unzip HandCash-<version>-<arch>-linux.zip
./HandCash/HandCash
```

## Windows install (prebuilt portable ZIP)

> **Unsigned portable ZIP.** Windows SmartScreen may show "Windows protected your PC" on first launch — choose **More info → Run anyway** only if you downloaded from GitHub Releases.

1. Download **HandCash-<version>-x64-win.zip** from [GitHub Releases](https://github.com/HandCash/HANDCASH-DESKTOP/releases) (arm64 builds are not currently published on every release).
2. Extract the ZIP to a folder of your choice.
3. Launch `HandCash.cmd` (or `handcash-aeon.exe` directly).

## Mobile / quick start

HandCash Desktop builds target **macOS, Linux, and Windows**. There is no iOS App Store build or browser-hosted preview in this repository — if you are browsing from a phone, bookmark [GitHub Releases](https://github.com/HandCash/HANDCASH-DESKTOP/releases) for desktop downloads or start with [`docs/handcash-three-parts.md`](docs/handcash-three-parts.md) for how Desktop and Mobile share `@handcash/wallet-ui`.

## Develop

```bash
# TypeScript / shared wallet-ui
npm install
npm run dev
npm test

# Pure-Rust workspace (handcash-aeon, crates, CLI)
npm run rust:check
npm run rust:test
npm run rust:clippy
npm run rust:build

# Local Linux install (updates ~/Applications/handcash/HandCash)
./scripts/install-local.sh

# Multi-coin SPV header checkpoints
npm run ltc:checkpoint
npm run coin:checkpoint -- <bch|btc|doge>
```

## Package (distributables)

```bash
# current platform
npm run package

# explicit targets
npm run package:linux      # Linux zip → release/ (handcash-aeon)
npm run package:mac        # DMG + zip
npm run package:win        # Windows zip
```

Artifacts land in `release/`.

### Releases / auto-update

Installers publish to **GitHub Releases** on `HandCash/HANDCASH-DESKTOP` (tag-triggered release workflows). Migrate page download buttons default to:

`https://github.com/HandCash/HANDCASH-DESKTOP/releases/latest/download/…`

```bash
# after packaging
gh release create v2.0.0 release/HandCash-* release/latest-mac.yml --title "HandCash Desktop 2.0.0"
```

Mac production needs **Apple Developer ID Application** signing + notarization before
Squirrel.Mac (ShipIt) in-app replace is safe. Until then, Mac “updates” open the
arch-matched DMG from GitHub Releases instead of ShipIt (unsigned ShipIt installs
corrupt `HandCash.app`).

Wire signing when the cert is available:

```bash
# CI / local secrets
export CSC_LINK=...                 # .p12
export CSC_KEY_PASSWORD=...
export APPLE_ID=...
export APPLE_APP_SPECIFIC_PASSWORD=...
export APPLE_TEAM_ID=...

# scripts/package-native-mac.mjs signs with the Developer ID when present
```

## Architecture

| Layer | Role |
|---|---|
| `native-desktop/crates/` | Pure-Rust workspace: `handcash-app` (`handcash-aeon` desktop UI + multi-coin/Arc USD/Solana/swap/BRC-100 services), `handcash-machines`, `handcash-engine`, `handcash-bitcoin`, `handcash-primitives` (incl. standard BIP-44/84 & SLIP-0010 HD), `handcash-storage`, `handcash-net`, `handcash-shell`, `handcash-cli` |
| `native-macos/` | Swift AppKit host for Mac; runs the Rust `handcash-sidecar` |
| `src/machines/` | Named Aeon/XState statecharts before JSX |
| `src/wallet/` | Wallet layers: custody → localState (IDB) → chainIngest (Refresh) → historyReplica (BRC-39), plus multi-coin (`coins/`, `ltc/`, `bch/`, `btc/`, `doge/`, `arcUsdc/`, `solana/`, `swap/`). SSoT: `src/wallet/layers.ts` |
| `src/components/` | Surfaces that project `data-aeon-state` |

### Multi-currency & asset discovery on the BRC bridge

Connected apps can discover supported payment currencies and asset profiles without prompting via `POST /listAssetProfiles` (BRC-214) and interact with native UTXO coins (`getCoinAddress`, `listCoins`, `sendCoins`), Arc USD (`getArcUsdAddress`, `listArcUsd`, `sendArcUsd`), and optional Arc wrap Labs methods (`planArcUsdc*` / `executeArcUsdc*`). All coin profiles share one per-app fiat-valued spending budget (Auto-pay / BRC-73 `spendingAuthorization`), while collectables, tokens, and wrap/redeem actions always require per-action consent. Full details: [`docs/multi-coin-and-swaps.md`](docs/multi-coin-and-swaps.md).

### Migration methods (HandCash extensions on the BRC bridge)

After a site connects via `waitForAuthentication`, HandCash migrate hosts (`handcash.io`, `market.handcash.io`, `preprod-market.handcash.io`, localhost when enabled) may call:

| Method | Returns |
|---|---|
| `getLegacyAddress` | `{ address, identityKey, handle, chain }` — Desktop P2PKH destination |
| `refreshLegacyAddress` | Optional `{ txids, items }` from cloud; 1Sats → basket `1sat`, other UTXOs → funds; **never sweeps satoshis===1** (held until classified); returns `{ address, satoshis, importedCount, importedItemsCount, txids }` |
| `listMigrationTxids` | `{ txids }` — persisted migration-related txids |
| `openKeyRecovery`, `beginHandCashImport`, `completeHandCashImport` | Permission-gated legacy key recovery and checkpointed migration import |

Product page: `https://handcash.io/migrate`.

### Wallet-to-app identity proof

Connected apps identify a user with a [BRC-138](https://bsv.brc.dev/peer-to-peer/0138.md)
proof produced through `getPublicKey` and `createSignature`. The proof is not
spend authority. Parameters and verification are documented in
[`docs/wallet-to-app-identity-proof.md`](docs/wallet-to-app-identity-proof.md).

## Notes

- Official HandCash Desktop product (`HandCash/HANDCASH-DESKTOP`).
- Based on BSVA open source patterns from `bsv-blockchain/bsv-desktop` (HTTP bridge, ports, manifest).
- Update feed URL in `package.json` → `build.publish` before shipping auto-updates.

## Acknowledgements

- **[BMX-Casey94](https://github.com/BMX-Casey94)** — Honourable mention and sincere thanks for their comprehensive Rust security audit ([`BMX-Casey94/HC-Rust-Audit`](https://github.com/BMX-Casey94/HC-Rust-Audit)), helping harden the HandCash Desktop Rust codebase. See [`SECURITY.md`](SECURITY.md) for security reporting and contributor acknowledgements.
