# BRC-100 Bridge and Identity

Current behaviour at `rust` (`9230b967`, `v1.3.728`). Source of truth: `native-desktop/src/brc100_server.rs`, `native-desktop/crates/handcash-app/src/brc100_native.rs`, `src/wallet/brc100Handler.ts`.

## Local bridge surface

The pure-Rust bridge listens on loopback only:

- **HTTP:** `http://127.0.0.1:3321` (`BRC100_HTTP_PORT`)
- **HTTPS:** `https://127.0.0.1:2121` (local self-signed cert via `tls_cert.rs`)
- **Discovery:** `GET /.well-known/brc-wallet?challenge=...` with strict loopback `Host` header validation (`validate_loopback_host_header` in `brc185.rs`, `validate_bridge_origin` in `bridge_protocol.rs`). Rejects prefix/suffix tricks (`127.0.0.1.evil.tld`, `localhost@evil`, `0.0.0.0`, `ws://`, non-loopback plaintext `http://`).
- **Wire hardening:** Bounded HTTP line/body reads, listener concurrency caps, and prompt liveness timeouts (BRC-219, `http_wire.rs`, `brc100_server.rs`).
- **HTTP 402 micropayments:** `handcash-cli` ships a BRC-105 client (`handcash http fetch|probe`) with bounded `--max-sats` (default `1000`), two-phase BRC-29 (`noSend` → `sendWith`), and redirects disabled.

## Origin & cryptographic app authentication

- **No auth token or app secret.** Each calling app is scoped by `(canonical_origin_with_scheme, account_identity)`.
- **Cryptographic app identity:** Web apps may present `X-HandCash-App-Cert` (origin-bound); native/CLI/preview apps use `POST /appAuthChallenge` + `POST /appAuthVerify` → `X-HandCash-App-Session` anchored to `/.well-known/handcash-service.json`.
- **Pairwise identity keys:** `getPublicKey({ identityKey: true, identityScope: 'pairwise' })` (or `X-HandCash-Identity-Scope: pairwise`, or per-app Settings toggle) returns a deterministic, origin-unlinkable BRC-42/43 key.
- **Identity proof binding:** `createSignature` on `[2, 'wallet identity proof']` verifies against the calling origin. Native bridge normalizes identity proof origins to match host keyIDs.

## Key-space isolation (`HC-S01-01`, `HC-S15-03`)

Both Rust (`handcash-primitives/src/keys.rs`) and TS (`src/wallet/vaultAccounts.ts`) block external apps from deriving or signing over reserved internal protocols (`403 RESERVED_KEY_REFUSED`):

- BRC-29 inbound payment / change keys (`3241645161d8`)
- HandCash app identity (`[2, 'handcash app identity']`)
- BRC-52 certifier protocol(s)

## Core BRC-100 methods & isolation

| Category | Methods | Isolation / Gating |
|---|---|---|
| Auth & signing | `isAuthenticated`, `waitForAuthentication`, `getPublicKey`, `createSignature`, `verifySignature`, `encrypt`, `decrypt`, `createHmac`, `verifyHmac` | Non-reserved protocols only; one Authorize prompt per origin per account. |
| Payments | `createAction`, `signAction`, `abortAction`, `internalizeAction`, `listActions`, `listOutputs` | Third-party `listOutputs` blocked from `default`, `change`, `admin-*`, specOp baskets (`403 BASKET_ACCESS_DENIED`). `listActions` scoped to caller's origin label; strips `customInstructions` and internal tags. |
| Balance & handle | `getBalance`, `getClaimedCloudHandle` | `getBalance` prompts once per origin (`403 BALANCE_READ_DENIED` on deny). |
| Items (`1sat`) | `listOutputs` on `p 1sat …`, `createAction` into `1sat`, `internalizeAction` (`basket insertion`) | Always prompts; `includeCustomInstructions` forced off on view grants. BRC-147 / 150 / 164 / 165. |
| Tokens (`bntft`, `bntnft`, `iptft`, `iptnft`) | `listOutputs` on `p bntft …` / `p iptft …`; `issueBntAsset`, `mintBntAsset`, `transferBntAsset`, `listBntAssets`; countersigned `issue/transfer/retire/listCountersignedAssets` | Wallet builds every token script. Apps never write/spend `bntft` directly (`BNT_WALLET_ONLY`). |
| Multi-currency | `listAssetProfiles`, `getCoinAddress`, `listCoins`, `sendCoins`, `getArcUsdAddress`, `listArcUsd`, `sendArcUsd`, legacy LTC aliases | Discovery needs no prompt. See [`docs/specs/multicoin-and-swaps.md`](./multicoin-and-swaps.md). |
| Restricted | Market, migration, handle writes | Return `403` to third-party origins. BRC-230 returns `404`. |

## Spending caps & consent integrity (`W0.1`)

- **Single fiat-valued budget per `(origin, account)`:** Auto-pay and BRC-73 `spendingAuthorization` cover plain payments across `bsv`, `coin:ltc`, `coin:bch`, `coin:btc`, `coin:doge`, and `arc-usd` (FX-converted to sats; missing FX rate fails closed to prompt).
- **Atomic debit:** `sendCoins`, `withdrawLtc`, `sendArcUsd`, and BSV `createAction` debit caps atomically.
- **Never auto-paid:** Items (`1sat`), tokens (`bnt*`/`ipt*`), Arc wrap/redeem execution, or `ScopedRequest.amount_units == None` under a capped grant always prompt.
- **Persisted draft consent:** `signAction` prompts render from the persisted draft, never the untrusted request body. Auto-pay toggle is absent from non-payment prompts. BRC-100 and Solana prompts never coalesce.
- **Disconnect purges grants:** Removing a connected app clears its auto-pay budgets, BRC-73 grants, and spend counters. Invalid/zero auto-pay inputs are rejected instead of defaulting to `$10 / 24h`.

## Handles, certificates & issuer identity

- **Handles (BRC-169):** Claimed `$handle` binds handle → identity key + optional messagebox URL via a signed certificate. Default domain resolves through `ServiceEndpointResolver` (signed BRC-211 manifests first, then pluggable overlay/directory providers).
- **Issuer identity (BRC-247 / draft BRC-248):** The BRC-100 identity key is the issuer. Self-signed BRC-52 profile (`identityProfile.ts`: name, bio, optional photo, newest `issuedAt` wins) names the key with no transaction. Optional BAP mirror (`issuerIdentity.ts`) is linked by dual-signed `identityLink.ts` and never acts as the primary issuer signal.
- **Identity cards (v2):** Signed by wallet key and countersigned by presented key; carries compact package to contacts (v1 BAP cards remain readable).
- **Developer keys (Toolbox server wallets):** Derived from `[2, 'handcash server wallet']`; stores pinned `storageIdentityKey` (`0219f4d6...` main / `0268c52d...` test) instead of hardcoded hostname. Handshake pins both BRC-103/104 `identityKey` and `makeAvailable().storageIdentityKey` (fails closed on mismatch).
- **Certificates:** `acquireCertificate` / `proveCertificate` verify signatures and keyrings; `relinquishCertificate` scopes by origin/subject (`W4.2`).

## Related docs

- Bridge feature map: [`docs/brc-wallet-feature-map.md`](../brc-wallet-feature-map.md)
- Specs: [`docs/specs/tokens-and-items.md`](./tokens-and-items.md), [`docs/specs/multicoin-and-swaps.md`](./multicoin-and-swaps.md), [`docs/specs/p2p-and-messaging.md`](./p2p-and-messaging.md)
- Ledgers: [`docs/ledgers/brc-coverage.md`](../ledgers/brc-coverage.md), [`docs/ledgers/security-remediation.md`](../ledgers/security-remediation.md)
