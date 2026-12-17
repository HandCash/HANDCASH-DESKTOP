# Pinned `p2ppsr/interop` Conformance Fixtures

Vendored subset of fixtures, vectors, and normative contracts from
[p2ppsr/interop](https://github.com/p2ppsr/interop) (TPNIL — Transaction Processing Network Interoperability Laboratory) for offline, reproducible TypeScript and Rust conformance testing.

- **Pinned commit:** `49a03d9f87fa8af84126c17e9b50f00044e66a24` (`0.6.0-candidate`)
- **Integrity manifest:** [`MANIFEST.json`](./MANIFEST.json) (exact upstream paths, byte sizes, SHA-256 digests, and per-file licenses)

## Licensing

- Original TPNIL materials (`wallet-data/`, `teranode/`, `rust/`, `standards/manifest.json`, `isi-4/`, `isi-5/`, `LICENSE.md`, `NOTICE`) are licensed under **Apache License, Version 2.0** (Copyright 2026 PEER TO PEER PRIVACY SYSTEMS RESEARCH LLC and contributors).
- Imported standards vectors (`standards/brc-167/chirp-v1.json` from `bsv-blockchain/ts-stack`, `standards/brc-170/conformance-vectors.json` from `bsv-blockchain/BRCs`) retain **Open BSV License Version 6** and are used strictly for BSV-only offline conformance tests, never shipped in runtime binaries or non-BSV code.

## Running the Conformance Harnesses

```bash
# TypeScript (src/wallet + packages/wallet-engine + src/contracts)
npx vitest run src/wallet/p2ppsrInteropConformance.test.ts

# Rust (handcash-primitives + handcash-bitcoin + handcash-storage + handcash-app)
cargo test --manifest-path native-desktop/Cargo.toml -p handcash-app --test p2ppsr_interop_conformance --no-default-features --features aeon
```
