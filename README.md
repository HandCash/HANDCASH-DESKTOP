# HandCash Desktop

Official HandCash desktop wallet (`v2.0.0`) — a self-custodial, multi-coin Bitcoin wallet built in Rust on the open [BRC-100](https://brc.dev/100) wallet interface.

## Features

- **Self-custodial vault** — Local AES-GCM + PBKDF2 encrypted vault with 24-word recovery phrase and 2-of-3 key-slice backups, optional encrypted BRC-39 history backup, and automatic multi-device account holding.
- **Open BRC-100 app bridge** — Local loopback bridge on `http://127.0.0.1:3321` (and `https://127.0.0.1:2121`) for `@bsv/sdk` `WalletClient` apps, with per-origin permissions, human-readable signing sheets, spending authorizations, app-scoped identity proofs, and full activity logging.
- **Native multi-coin support** — Hold, receive, and send **BSV**, **Litecoin (LTC)**, **Bitcoin Cash (BCH)**, **Bitcoin (BTC)**, **Dogecoin (DOGE)** (SPV-verified on local header chains), **Arc USD** (Circle USDC on Circle Arc EVM), and experimental **Solana (SOL) & SPL / Token-2022 tokens** under **Settings → Labs**. Non-BSV coins use standard BIP-44/84 and SLIP-0010 HD derivation. Ethereum mainnet is not supported.
- **Cross-chain swaps** — Swap between BSV, LTC, BCH, BTC, DOGE, and Arc USD via direct peer-to-peer atomic HTLC swaps or fixed-rate Exolix routing.
- **Collectables, tokens & market** — 1Sat Ordinals with offline BRC-150 ancestry verification, Bitcoin Native Tokens (`bntft` / `bntnft`), Issuer-Permissioned Tokens (`iptft` / `iptnft`), and decentralized HandCash Market listings.
- **Peer-to-peer messaging** — Encrypted BRC-33 messagebox and direct peer channels with in-chat payments (opt-in under **Settings → Labs**).
- **Native Rust desktop app** — Built on `aeon-native` (Taffy layout, Parley text, Vello GPU rendering) with a pure-Rust wallet core shared across Linux, macOS, Windows, and mobile targets.

## Install

Download prebuilt binaries from [GitHub Releases](https://github.com/HandCash/HANDCASH-DESKTOP/releases).

### macOS

> Builds are currently ad-hoc signed (not yet notarized). Gatekeeper will prompt on first launch.

1. Download `HandCash-<version>-mac.dmg` (arm64 or x64) and drag **HandCash** into **Applications**.
2. Clear the download quarantine flag, then launch:

```bash
xattr -cr /Applications/HandCash.app
```

### Linux

> Portable ZIP compiled on Ubuntu 24.04 (requires **glibc 2.39+** — Ubuntu 24.04+, Fedora 40+, Arch, etc.).

1. Download `HandCash-<version>-x64-linux.zip` or `HandCash-<version>-arm64-linux.zip`.
2. Extract and run:

```bash
unzip HandCash-<version>-<arch>-linux.zip
./HandCash/HandCash
```

### Windows

> Unsigned portable ZIP. If SmartScreen prompts on first launch, choose **More info → Run anyway** only after verifying the download came from GitHub Releases.

1. Download `HandCash-<version>-x64-win.zip` and extract it.
2. Launch `HandCash.cmd` (or `handcash-aeon.exe` directly).

For step-by-step requirements, extraction, SmartScreen, and first-time setup instructions, see [`docs/windows-install.md`](docs/windows-install.md).

## Build from Source

Requires Rust **1.89+** (`rustup` stable toolchain).

```bash
cd native-desktop

# Run the desktop app
cargo run -p handcash-app --bin handcash-aeon

# Workspace checks (aliases defined in native-desktop/.cargo/config.toml)
cargo check-all
cargo test-all
cargo clippy-all
```

To build and update a local Linux installation (`~/Applications/handcash/HandCash`):

```bash
./scripts/install-local.sh
```

## Repository Layout

| Path | Description |
| --- | --- |
| [`native-desktop/`](native-desktop/) | 13-crate Rust workspace: wallet primitives, Bitcoin/SPV, SQLite storage, network, spend engine, Aeon statecharts, BRC-100 bridge, desktop app (`handcash-aeon`), CLI (`handcash-cli`), and mobile libraries |
| [`native-macos/`](native-macos/) | Swift AppKit host for macOS running the Rust `handcash-sidecar` |
| [`mobile-android/`](mobile-android/) | Android wrapper for the Rust `handcash-mobile-app` library |
| [`docs/`](docs/) | Protocol guides, specifications, and licensing documentation |
| [`scripts/`](scripts/) | Packaging, local install, and release helper scripts |

## BRC-100 Bridge & App Integration

Connected apps communicate with the local wallet over `http://127.0.0.1:3321` (or `https://127.0.0.1:2121`):

- **Asset discovery & multi-currency** — Apps discover supported currencies via `POST /listAssetProfiles` and interact with native UTXO coins (`getCoinAddress`, `listCoins`, `sendCoins`) and Arc USD (`getArcUsdAddress`, `listArcUsd`, `sendArcUsd`). All coin profiles share one per-app fiat-valued spending authorization; collectables and tokens always prompt per action.
- **Identity proofs** — Apps verify a user via an app-scoped [BRC-138](https://bsv.brc.dev/peer-to-peer/0138.md) proof using `getPublicKey` and `createSignature`. See [`docs/wallet-to-app-identity-proof.md`](docs/wallet-to-app-identity-proof.md).
- **Legacy HandCash migration** — Authorized migrate hosts (`handcash.io`, `market.handcash.io`) can call `getLegacyAddress`, `refreshLegacyAddress`, `listMigrationTxids`, `openKeyRecovery`, `beginHandCashImport`, and `completeHandCashImport`.

## Documentation

| Topic | Document |
| --- | --- |
| Windows installation guide | [`docs/windows-install.md`](docs/windows-install.md) |
| Rust workspace & crate overview | [`native-desktop/README.md`](native-desktop/README.md) |
| Partner BRC-100 bridge FAQ | [`docs/partner-brc100-faq.md`](docs/partner-brc100-faq.md) |
| Wallet-to-app identity proof (BRC-138) | [`docs/wallet-to-app-identity-proof.md`](docs/wallet-to-app-identity-proof.md) |
| Multi-coin support, swaps & permissions | [`docs/multi-coin-and-swaps.md`](docs/multi-coin-and-swaps.md) |
| Asset actions & bridge permissions | [`docs/asset-actions-and-permissions.md`](docs/asset-actions-and-permissions.md) |
| BRC wallet feature map | [`docs/brc-wallet-feature-map.md`](docs/brc-wallet-feature-map.md) |
| Technical specifications | [`docs/specs/`](docs/specs/) |
| Licensing & patent audit | [`docs/bsva-apache-relicense.md`](docs/bsva-apache-relicense.md) · [`docs/nchain-patent-pledge-audit.md`](docs/nchain-patent-pledge-audit.md) |
| Release process & versioning | [`VERSIONING.md`](VERSIONING.md) |

## License

Licensed under the [Apache License, Version 2.0](LICENSE). Third-party dependencies retain their own licenses and notices.

## Acknowledgements

- **[BMX-Casey94](https://github.com/BMX-Casey94)** — Thanks for their independent Rust security audit ([`BMX-Casey94/HC-Rust-Audit`](https://github.com/BMX-Casey94/HC-Rust-Audit)), whose findings helped harden the native Rust workspace. See [`SECURITY.md`](SECURITY.md) or email **b.cryderman@handcash.io** for security reporting.
