# Tokens and Items

Current behaviour on `master` (`v2.0.0`). Marketplace storefront UI is **out of scope** (lives in separate `HandCash/BRC-MARKET` repo).

## Basket layout (`localState`)

| Basket | Asset class | Spec | Notes |
|---|---|---|---|
| `1sat` | 1Sat Ordinals / collectables (incl. recursive inscriptions & embedded GLB) | BRC-147, BRC-150, BRC-164, BRC-165 | Same remittance + BRC-39 path as cash. |
| `bntft` | Open Bitcoin Native Tokens — fungible | BRC-255 (draft) | Wallet builds all scripts; apps never write/spend directly. |
| `bntnft` | Open Bitcoin Native Tokens — items / NFTs | BRC-255 (draft) | Compact 3-byte marker + 20-byte asset ID. |
| `iptft` | Issuer-Permissioned Tokens — fungible | BRC-253 / BRC-255 (draft) | Countersigned mode; remote issuer accept can return `pending-issuer`. |
| `iptnft` | Issuer-Permissioned Tokens — items (incl. `$handle` IPT model) | BRC-253 / BRC-255 (draft) | Supply-1 handle binding currently backed by BRC-169 cert until countersigned tip completes. |
| `bap`, `bap issuer` | Optional BAP identity trees (never ordinals) | draft BRC-248 | Mirrors only; issuer identity is the BRC-100 identity key. |

**BSV-20 / BSV-21 inscriptions are never imported, sent, or displayed as tokens.** Legacy token tips stay untouched in place.

## 1Sat Ordinals & BRC-150 provenance

- **Authenticity order (`oneSatAuthenticity.ts`):**
  1. Complete verified **BRC-150 v2** tip→origin proof (`proven_brc150`)
  2. Indexer identity marked **`unproven`**
  - Never promote indexer claims or marker-only scripts to proven.
  - Legacy `brc156` cache pins display as BRC-150.
- **Soft-latch (BRC-156) is withdrawn.** Do not revive `oneSatLatch*` or `softLatchSendMachine`. Advertise `147` + `150` only.
- **Verification rules (`oneSatProvenance.ts`, `handcash-bitcoin/src/brc150.rs`):** Full v2 ancestry back to true origin inscription (not stopping at re-inscriptions), every exact parent spend, one-sat continuity, AtomicBEEF subject binding, and origin `ord` envelope. Oversized/incomplete proofs are omitted (fail unproven), never truncated.
- **Local remittance:** BRC-150 remittance lives in `customInstructions.provenance` (wallet-local basket metadata); it does not ride a P2PKH lock to peers.
- **Item art (`localItemArt.ts`, `ui/artwork.rs`, `media_cache.rs`):** Resolves from bytes already held locally first (mint's `createAction`, unmoved tip's `ord` envelope, peer's remittance BEEF, origin tx in managed storage). GorillaPool `/content/` is last-resort only for legacy sweeps. For BNT/IPT 3D items (including Handle IPTs), deploy payloads use the hybrid BRC-255 model: compact `icon` SVG/image stays inline on-chain, while GLB models commit non-critical `csha` (32-byte SHA-256) + `clen` (byte length) with no on-chain URLs, resolved lazily from `{PUBLIC_BRC_CLOUD_ORIGIN}/v1/media/3d/{sha256}.glb` into a SHA-256-verified local disk cache (`media-cache/3d/`) with inline `icon` fallback when offline. Legacy inline `c` GLB payloads remain read-supported in `BntAssetDetailsPanel` (`ModelViewerMachine`).
- **Failed sends:** Never ghost-relinquish an item tip on failed send.
- **Self-send:** Caches settle AtomicBEEF in `beefCache` so subsequent spends do not wait on an indexer.

## BNT & IPT (BRC-255 / BRC-253)

- **Rust engine:** `native-desktop/crates/handcash-app/src/bnt_native.rs`.
- **Compact format:** 3-byte marker + 20-byte asset ID (distinct from JSON inscription tokens). Every transfer carries its proof back to issuance.
- **Status (`master` `v2.0.0`):**
  - Open BNT (`bntft` / `bntnft`): core issue, mint, transfer, list, and activity companion grouping live.
  - Countersigned IPT (`iptft` / `iptnft`): runtime, bridge methods, and scoped `p iptft` reads exist; live two-wallet remote issuer accept can still return `pending-issuer`.
  - **Open security remediation (`W3.1`):** See [`docs/rust-security-audit-remediation-plan.md`](../rust-security-audit-remediation-plan.md) for remaining native BNT/IPT audit items (`HC-S18-01`..`HC-S18-11`, `HC-S17-01`..`HC-S17-04`: real `extra_inputs` spending, full ancestry/conservation verification in `ingest_inbound`, strict canonical DAG-CBOR, beacon UTXO tracking, issuer signatures).

## Holdings reconciliation & projection

- Lists for `1sat`, `bntft`, `bntnft` read only while coordinator regions are idle and only for full baskets.
- Disagreements between local baskets and chain are filed durably in `holdingsReconcile.ts` and settled per backoff step (spent retires, unspent restores, unknown waits). Nothing vanishes silently.
- `inventoryProjection.ts` materializes account-scoped durable paints in memory for permissions, menus, and market views — consumers never start their own basket scans.

## Wallet-side market & direct offers (no storefront UI)

Storefront browsing belongs in the separate `HandCash/BRC-MARKET` repo. This repo owns only the wallet-side protocol:

- **Listing (`marketListing.ts`, `market_native.rs`):** Spends the item tip into a re-tipped item + BRC-48 offer output.
- **Settlement (`marketSettlement.ts`, `market_seller_settlement.rs`):** One atomic tx (`item0 + offer1`). Abort is forbidden after `signAction`; seller internalizes proceeds and retires baskets before ACK.
- **Direct offers (`direct_offer_native.rs`):** Peer-to-peer offers with interactive consent.
- **Burn (`burnPlan.ts`, `burnMachine.ts`, `burn.ts`):** Explicit, irreversible spend with chart-gated confirmation — never local abandon.
- **Open security remediation (`W3.2`):** Provenance/offer-token binding, `expiresAt` checks, seller settlement receipt gating, and broadcast-verdict gating tracked in [`docs/rust-security-audit-remediation-plan.md`](../rust-security-audit-remediation-plan.md).

## Related docs

- BNT spec: [`docs/bnt-tokens.md`](../bnt-tokens.md)
- Actions & permissions: [`docs/asset-actions-and-permissions.md`](../asset-actions-and-permissions.md)
- Specs: [`docs/specs/brc100-and-identity.md`](./brc100-and-identity.md), [`docs/specs/p2p-and-messaging.md`](./p2p-and-messaging.md)
