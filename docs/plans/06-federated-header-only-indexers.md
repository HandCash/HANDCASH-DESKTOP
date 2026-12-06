# Track 6: Low-Cost Federated Header-Only SPV Indexers

**Task:** `task-1796488895051` (Wave 1 Spec & Wave 2 Blueprint)  
**Date:** 2026-12-05  
**Scope:** Cross-codebase audit (`bwalletx-server`, `1sat-wallet`, `bsva-wallet`, `HANDCASH-DESKTOP`, `BRC-CLOUD`), Draft BRC-261 specification, and concrete Wave 2 implementation plan for `BRC-CLOUD` and `HANDCASH-DESKTOP`.

---

## 1. Executive Summary

Running a full BSV archival node costs terabytes of storage (7 TB+ and growing) and high operational overhead, which has pushed light wallets onto a small handful of centralized, rate-limited, or frequently lagging REST providers (WhatsOnChain, Arcade/Chaintracks, Bitails, 1Sat Stack). When one of those hosts lags behind tip or returns HTTP 429, wallets either stall, misclassify valid incoming deposits as forged BEEF, or hide UTXOs.

Bitcoin SPV (Simplified Payment Verification) combined with **BRC-62 BEEF**, **BRC-74 BUMP**, and **self-proving 80-byte PoW block headers** makes full-node custody unnecessary for wallets and low-cost indexers alike:

- The entire BSV block header chain (~940,000 blocks × 80 bytes) is **~75 MB**—small enough to store in Cloudflare R2 as ~470 immutable 161 KB epoch chunks or sync directly to a desktop/mobile wallet from a recent checkpoint.
- **Headers are self-proving:** double-SHA256 PoW, `previousHash` continuity, and cumulative chain work allow any client or relay to verify headers without trusting the server.
- **Proofs are trustless:** BUMP/BEEF proofs verify locally against the header chain. Indexers are untrusted *finders* and *proof servers* (liveness and completeness only; never custody or truth).

This document audits five existing codebases, defines **Draft BRC-261 (Federated Header-Only SPV Indexers)**, and lays out a concrete Wave 2 blueprint for **`BRC-CLOUD`** (Tier-1 edge header/proof relay at ~$5–15/month) and **`HANDCASH-DESKTOP`** (federated SPV client with checkpointed local header chain in both TypeScript and Rust `handcash-aeon`), plus an open-source Tier-2 stream-once indexer model (~$40–60/month VPS) that federates without a full node.

---

## 2. Cross-Codebase Audit

### 2.1 `bwalletx-server` (`/home/spider/Work/Misc/bwalletx/bwalletx-server`)

**Files audited:** `README.md`, `PLAN.md`

- **Status:** Planning stage (no runtime code yet).
- **Architecture:** Connects directly to BSV P2P peers using Neil Booth's `bitcoinX` (following ElectrumX's async architecture). Syncs and validates the 80-byte header chain, streams blocks sequentially from the 2023 1Sat genesis height, applies a fast byte-scan filter for inscription envelopes and spends of tracked outpoints, persists only a compact index (LevelDB/SQLite) for 1Sat ordinals, BSV-21 tokens, and OrdLock listings, and **discards raw blocks immediately**.
- **Cost model:** Single unmetered Hetzner VPS (~£40–60/month, few hundred GB SSD). No 7 TB full node.
- **Strengths to adopt:**
  - Stream-once-and-discard block ingestion proves an independent indexer can run for ~$50/month.
  - Wallet-first scoping: index only what wallets actually query.
- **Gaps for HandCash / BRC-100:**
  - **No BUMP/BEEF serving:** Targets 1Sat-compatible JSON shapes rather than BRC-62/BRC-74 SPV proofs.
  - **No header-chain serving or federation:** Single-operator backend with no peer discovery, no binary header-chunk API, and no cross-operator gossip.
  - **License & performance risks:** `bitcoinX` carries an Open BSV license (incompatible with HandCash's clean-room Apache-2.0/MIT Rust/TS boundary); Python block parsing is noted as a throughput risk on gigabyte blocks.

### 2.2 `1sat-wallet` (`/home/spider/Work/Misc/1sat-wallet`)

**Files audited:** `lib/chain-endpoints.ts`, `lib/stack.ts`, `docs/wallet-sync-observability.md`

- **Architecture:** Centralizes all chain/overlay calls per network (`main` | `test`) through `endpointsOf(chain)` (`ONESAT_MAINNET_URL` / `ONESAT_TESTNET_URL`) and `OneSatStackServices` (wrapping `@1sat/client`).
- **Strengths to adopt:**
  - **Capability manifest discovery (`GET /1sat/capabilities`):** Explicit capability negotiation (`KNOWN_CAPABILITIES`: `beef`, `chaintracks`, `txo`, `owner`, `bsv21`, `ordfs`, `market`, `overlay`, `arcade`, `pubsub`, etc.) allows clients to adapt cleanly to partial-capability indexers.
- **Gaps:**
  - **Single-operator centralization:** One hardcoded `STACK_URL` per chain; no multi-operator failover, no federated discovery, and no client-side PoW header verification.
  - **Coupled trust:** `chaintracks`, `beef`, `txo`, and `owner` all come from the same host; a single lagging or offline stack breaks both discovery and SPV verification.

### 2.3 `bsva-wallet` (`/home/spider/Work/Misc/bsva-wallet`)

**Files audited:** `electron/endpoints.ts`, `electron/arcade.ts`, `src/lib/utils/RateLimitedFetch.ts` (referenced)

- **Architecture:** Arcade-first (`https://arcade-v2-us-1.bsvblockchain.tech`, with ChainTracks mounted at `/chaintracks/v1`), falling back to TAAL ARC, GorillaPool ARC, and WhatsOnChain (`api.whatsonchain.com/v1/bsv/{main,test}`). Explicitly wraps WhatsOnChain calls in rate-limited fetchers so HTTP 429s do not silently degrade into `[]` and hide UTXOs.
- **Strengths to adopt:**
  - Clear separation of primary (Arcade) vs. fallback providers per chain (`main`, `test`, `ttn`, `tstn`).
  - Defensive handling of rate limits so empty responses are never confused with "no UTXOs".
- **Gaps:**
  - **Static centralized endpoints:** `ARCADE_URLS` has one host per chain; no federated discovery or peer gossip.
  - **No local PoW header verification or cross-provider header quorum:** Trusts the remote ChainTracks host's verdict directly.

### 2.4 `HANDCASH-DESKTOP` (`src/wallet/` & `native-desktop/crates/handcash-net/`)

**Files audited:** `src/wallet/blockHeaders.ts`, `src/wallet/chainTrackerFallback.ts`, `src/wallet/tipHeaderFailover.ts`, `src/wallet/chainIngest.ts`, `src/wallet/chainProofKind.ts`, `native-desktop/crates/handcash-net/src/headers.rs`

- **Architecture:**
  - **`blockHeaders.ts`:** Fetches 80-byte headers on demand across `Arcade V2` (`/chaintracks/v2/header/height/:h`) → `HandCash Chain` (`BRC-CLOUD /v1/chain/header/:h`) → `Bitails` → `WhatsOnChain`. Every fetched header **must self-prove** (`serialize` → `Hash.hash256` reversed matches `hash`, and `BigInt(hash) <= targetFromBits(bits)`). Caches up to `HEADER_CACHE_MAX = 200` headers in memory + `durableStorage.ts`, deduplicates concurrent in-flight requests, cools down failing sources for `60s`, and demotes `HandCash Chain` for `15m` after `3` consecutive misses.
  - **`chainTrackerFallback.ts`:** Enforces a **three-valued verdict** (`valid | invalid | unknown`). A primary tracker's `false` is never trusted unless its tip covers the height, and even then an independent source can override a stale denial. If no source can confirm or refute, it **throws** (retried on next sync) rather than returning `false` (which permanently rejects deposits). Fast-fails primary at `3s`, caches tips for `30s` and verdicts up to `500` entries.
  - **`chainIngest.ts` & `chainProofKind.ts`:** Cleanly separates **Ingest** (finder of unknown coins; never condemns local spendable outputs on indexer absence) from **Digest** (local headers + BEEF ancestry classifying `headerProven` vs. `unconfirmed`), coordinated via `walletCoordinator.ts` to yield to spends.
  - **`native-desktop/crates/handcash-net/src/headers.rs`:** Rust PoW-verified header fetcher for `handcash-aeon`.
- **Gaps:**
  - **No chain-continuity or cumulative-work check:** `blockHeaders.ts` verifies single-header PoW (`selfProving`) in isolation, not `previousHash` linkage or heaviest-chain work. A malicious provider could serve an orphaned/mined side-chain header at height `H` (expensive, but unlinked to the canonical chain).
  - **Tiny LRU cache (`200` headers):** Cold starts or historical BRC-150/ordinal provenance walks repeatedly hit REST endpoints one height at a time.
  - **Static 4-host list & centralized BUMP/rawTx:** No federated discovery, no bulk binary header-chunk sync, and BUMP/rawTx hydration still depends on centralized toolbox services.

### 2.5 `BRC-CLOUD` (`/home/spider/Work/handcash/BRC-CLOUD`)

**Files audited:** `src/chainHeaders.js`, `src/chainRoots.js`, `src/chainProbe.js`, `src/chainProviders.js`, `wrangler.jsonc`

- **Architecture:** Cloudflare Worker with KV (`KV`), R2 (`BLOBS`), D1 (`DB`), Durable Objects (`LOG_DASHBOARD`), and a 5-minute cron (`*/5 * * * *`).
  - **`chainHeaders.js`:** Serves `/v1/chain/health`, `/v1/chain/tip`, `/v1/chain/header/:height`, `/v1/chain/merkleroot/:height` with KV caching (1-year TTL for headers, short TTL for tip) backed by `chainProviders.js`.
  - **`chainProviders.js` & `chainProbe.js`:** Rotates `arcade-v2` → `bitails` → `bananablocks` → `whatsonchain` (4s timeout) for headers, `/v1/chain/tx/:txid/exists`, `/v1/chain/spent/:txid/:vout`, and `/v1/chain/address/:address/unspent`. Explicitly distinguishes `PENDING_RETRY` from on-chain confirmation (`ARC_ON_CHAIN`) and `txUnknownBody` from "unspent".
  - **`chainRoots.js`:** KV-cached merkle-root verifier (`confirmMerkleRoots` → `confirmed | mismatch | unavailable` with `MerkleRootUnavailableError`), currently wired directly to WhatsOnChain.
- **Gaps:**
  - **Passive pull-only proxy:** Headers are only fetched on request and not proactively synced or PoW/continuity-validated on write. When upstream providers lag or time out, `BRC-CLOUD` returns 404/503—causing `HANDCASH-DESKTOP` to demote `HandCash Chain` for 15 minutes.
  - **No binary header chunks in R2:** Every height is a separate JSON KV entry and separate HTTP round-trip.
  - **No BUMP/BEEF proof serving:** Wallets cannot fetch cached BUMP or merged BEEF proofs from `BRC-CLOUD`.
  - **`chainRoots.js` is WoC-only:** Does not reuse the multi-provider `chainHeaders.js` store.
  - **No federated manifest or peer gossip:** Operates as a standalone proxy rather than a discoverable federated node.

### 2.6 Audit Summary Matrix

| Dimension | `bwalletx-server` | `1sat-wallet` | `bsva-wallet` | `HANDCASH-DESKTOP` | `BRC-CLOUD` |
|---|---|---|---|---|---|
| **Storage / Cost** | Stream-once (~$50/mo VPS, no full node) | Client only (1Sat Stack) | Client only (Arcade/WoC) | 200-header LRU in durable store | CF Workers + KV/R2/D1 (~$5–15/mo) |
| **Header Verification** | Full P2P header chain (`bitcoinX`) | Trusts remote `chaintracks` | Trusts remote `ChainTracks` | Single-header PoW (`selfProving`) | Trust-on-fetch JSON normalize |
| **Reorg / Continuity** | P2P reorg handling (planned) | Remote only | Remote only | No `prevHash` chain check yet | No chain continuity check |
| **BUMP / BEEF Serving** | None (1Sat JSON only) | Consumes `/1sat` BEEF | Consumes Arcade/toolbox | Consumes via toolbox/remittance | None yet |
| **Discovery / Federation** | None | `/1sat/capabilities` (single host) | Static per-chain defaults | Static 4-provider failover | Static 4-upstream proxy |
| **Lag / 429 Resilience** | Local index (no upstream 429) | Single point of failure | Rate-limited WoC fallback | 3-valued verdict + cooldowns | Multi-upstream rotation + KV |

---

## 3. Draft BRC-261: Federated Header-Only SPV Indexers

**Proposed Number:** BRC-261 *(Draft — proposed number, not a BSVA assignment)*  
**Related BRCs:** BRC-62 (BEEF), BRC-74 (BUMP), BRC-88 (SHIP/SLAP), BRC-195 (Paid Lookup), BRC-230 (Wallet Index Catalog Mirrors), BRC-257 (Proving Service)

### 3.1 Abstract & Trust Model

BRC-261 defines a minimal, interoperable HTTP and binary protocol for **federated header-only SPV indexers**—lightweight services that maintain a PoW-verified block header chain and optionally serve BRC-74 BUMPs, BRC-62 BEEFs, and scripthash UTXO/spent indexes without running a multi-terabyte archival full node.

1. **Headers are self-proving:** Every 80-byte header MUST satisfy its compact `bits` PoW target and link via `previousHash` to a known checkpoint or genesis. Clients select the chain with greatest cumulative work.
2. **Proofs are trustless:** A BUMP or BEEF is accepted by a wallet if and only if its Merkle root matches the wallet's PoW-verified header at that height and its transaction scripts/ancestry validate locally.
3. **Indexers are untrusted finders:** An indexer can omit data (liveness/completeness) but cannot forge confirmed coins. Wallets MUST use three-valued semantics (`confirmed | mismatch | unavailable`) and MUST query multiple independent operators for completeness-sensitive discovery (e.g., legacy address UTXO scans).
4. **Zero-custody:** Indexers hold no private keys and never sign or hold wallet state.

### 3.2 Node Capability Manifest (`GET /.well-known/brc-indexer.json`)

Every BRC-261 node MUST publish a signed capability manifest at `GET /.well-known/brc-indexer.json` with `Cache-Control: public, max-age=60`:

```json
{
  "v": 1,
  "operatorIdentityKey": "<33-byte-compressed-pubkey-hex>",
  "name": "HandCash Chain (BRC-CLOUD)",
  "chain": "main",
  "baseUrl": "https://brc-cloud.bcryderman.workers.dev",
  "capabilities": [
    "headers-chunk",
    "headers-tip",
    "bump-by-txid",
    "beef-by-txid",
    "beef-batch",
    "script-utxo",
    "spent-status"
  ],
  "chunkSize": 2016,
  "headerTip": {
    "height": 940120,
    "hash": "0000000000000000...",
    "chainWork": "0000000000000000000000000000000000000000...",
    "updatedAt": 1796490000
  },
  "peers": [
    "https://indexer-eu.example.org",
    "https://indexer-us.example.net"
  ],
  "rateLimits": {
    "requestsPerMinute": 120,
    "maxBatchTxids": 50
  },
  "pricing": {
    "freeTier": true,
    "brc195PaymentUrl": null
  },
  "signature": "<DER-ECDSA-hex-over-canonical-JSON-without-signature>"
}
```

- `capabilities` borrows `1sat-wallet`'s explicit capability negotiation so Tier-1 relays (`headers-chunk`, `headers-tip`, `bump-by-txid`) and Tier-2 indexers (adding `script-utxo`, `overlay-1sat`, `overlay-bsv21`) share one discovery protocol.
- `peers` enables decentralized gossip without a central directory.

### 3.3 SPV Header Chain API (Immutable Binary Chunks + Reorg-Safe Tail)

| Endpoint | Response | Caching & Semantics |
|---|---|---|
| `GET /v1/spv/headers/chunk/{epoch}` | `application/octet-stream` (`2016 × 80 = 161,280` bytes) | Epoch `E` covers heights `[E*2016, (E+1)*2016 - 1]`. Served only once `tipHeight >= (E+1)*2016 + 100` (deeply buried). `Cache-Control: public, max-age=31536000, immutable`. |
| `GET /v1/spv/headers/tail?from={height}` | `application/octet-stream` (concatenated 80-byte headers) or `application/json` (`Accept: application/json`) | Returns headers from `from` to current tip, with `X-BRC-Tip-Height`, `X-BRC-Tip-Hash`, `X-BRC-Chain-Work`. Max 2016 headers per call. |
| `GET /v1/spv/headers/height/{height}` | `application/json` (`height`, `hash`, `version`, `previousblockhash`, `merkleroot`, `time`, `bits`, `nonce`, `rawHex`) | Single-header lookup for backward compatibility with `blockHeaders.ts`. |
| `GET /v1/spv/tip` | `application/json` (`height`, `hash`, `merkleroot`, `chainWork`, `time`) | Current heaviest validated tip. |

**Why 2016-header binary chunks?**
- At 161 KB per chunk, syncing 20,000 blocks (~5 months of headers) takes **10 static CDN/R2 GETs (~1.6 MB total)** instead of 20,000 JSON calls.
- Immutable chunks are trivially CDN-cached at near-zero origin cost and verifiable end-to-end by hashing each 80-byte slice and checking `prevHash` continuity.

### 3.4 BEEF & BUMP Proof Serving API

| Endpoint | Response | Semantics |
|---|---|---|
| `GET /v1/spv/bump/{txid}` | `200 application/octet-stream` (BRC-74 BUMP) | `202` JSON `{ status: "mempool" }` if seen unconfirmed; `404` JSON `{ status: "unknown" }` if not indexed. Confirmed BUMPs carry `X-BRC-Block-Height` and `Cache-Control: public, max-age=31536000, immutable` once 100+ blocks deep. |
| `GET /v1/spv/beef/{txid}` | `200 application/octet-stream` (BRC-62 BEEF) | Full ancestor-complete BEEF rooted in a confirmed BUMP. |
| `POST /v1/spv/beef/batch` | `200 application/octet-stream` (single merged BRC-62 BEEF) | Request `{ "txids": [...] }` (max 50). Shares common ancestor transactions and BUMPs in one payload (mirroring BRC-257 §4). Returns `X-BRC-Missing-Txids` header for any unknown txids. |
| `GET /v1/spv/script/{scripthash}/utxos` | `200 application/json` | ElectrumX-style `SHA256(lockingScript)` (reversed hex) query for privacy vs. raw addresses. Returns `{ scripthash, tipHeight, utxos: [{ txid, vout, satoshis, height }] }`. |
| `GET /v1/spv/outpoint/{txid}/{vout}/spent` | `200 application/json` | Explicit three-valued `{ status: "unspent" | "spent" | "unknown", spendingTxid?, tipHeight }`. |

### 3.5 Federated Discovery, Gossip & Client Quorum

1. **Bootstrap & Discovery:**
   - Wallets start with a curated multi-operator seed list (at least 3 independent operators) + optional BRC-88 SLAP lookup (`ls_spv_indexer`).
   - Wallets refresh `/.well-known/brc-indexer.json` periodically and record advertised `peers` in a local federated pool, pinning `operatorIdentityKey` to prevent silent domain hijacking.
2. **Header Sync & Fork Resolution (PoW Oracle):**
   - Clients do **not** use majority voting for headers. Any peer can supply chunks/tail; the client verifies PoW + `previousHash` linkage locally.
   - If Peer A and Peer B report different tip hashes at height `H`, the client fetches both branches back to their common ancestor and adopts the branch with **strictly greater cumulative `chainWork`**.
3. **Proof Verification (Three-Valued):**
   - A single peer's BUMP/BEEF is sufficient if it validates against the client's local PoW header chain.
   - `404` / `5xx` / timeout = `unknown` (fail over to next peer, never condemn). Only a locally verified Merkle-root mismatch against a deeply buried PoW-verified header is `invalid`.
4. **Completeness Quorum (UTXO Discovery):**
   - For `script-utxo` scans (e.g., legacy P2PKH receive), clients query `k = 2` independent operators (lowest-latency healthy primary + rotating secondary), take the **union** of returned outpoints, and verify each outpoint's BEEF/BUMP against local headers before internalizing.
   - A peer whose tip lags `> 2` blocks behind the highest verified tip is automatically scored down for tip/UTXO queries (while remaining eligible for immutable historical chunks/BUMPs).

### 3.6 Three-Tier Cost Architecture

| Tier | Role | Infrastructure | Est. Cost / Month |
|---|---|---|---|
| **Tier 1: Edge Header & Proof Relay** | Serves immutable 2016-header R2 chunks, validated tip/tail, and cached BUMP/BEEF; fans out misses to Tier-2 peers & public APIs | Cloudflare Workers + R2 + KV (`BRC-CLOUD`) | **$5–15 / mo** |
| **Tier 2: Stream-Once Header-Only Indexer** | Connects to BSV P2P peers / block archives, validates headers, streams each block once to extract scripthash UTXOs + BUMP Merkle paths (+ optional 1Sat/BSV-21), discards raw blocks | Single Hetzner/OVH VPS (4–8 vCPU, 16–32 GB RAM, 500 GB NVMe, unmetered BW), Rust binary (Apache-2.0/MIT) | **$40–60 / mo** |
| **Tier 3: Paid Deep Archive / Prover** | Heavy historical scans, full overlay indexes, BRC-257 BNT/1Sat step proofs | Dedicated/GPU or paid overlay, BRC-195 micropayments | Usage-funded |

---

## 4. Wave 2 Implementation Plan

### 4.1 `BRC-CLOUD` Blueprint (Tier-1 Federated Edge Relay)

**Target repo:** `/home/spider/Work/handcash/BRC-CLOUD`

1. **`src/spvHeaderVerify.js` (new):**
   - Pure JS 80-byte Bitcoin header serializer, double-SHA256 PoW check (`hash <= targetFromBits(bits)`), `previousHash` linkage check, and `chainWork` (`2^256 / (target + 1)`) accumulator.
   - Guarantees `BRC-CLOUD` **never caches an unverified or unlinked header**.
2. **`src/spvHeaderSync.js` (new) + `wrangler.jsonc` cron integration:**
   - Runs on the existing `*/5 * * * *` cron (and optionally a `*/1 * * * *` trigger) to proactively advance the validated header chain from `arcade-v2`, `bitails`, `bananablocks`, `whatsonchain`, and configured Tier-2 BRC-261 peers.
   - Stores finalized 2016-header epochs in R2 (`BLOBS`) at `spv/headers/{chain}/epoch-{E}.bin` (161,280 bytes each; ~75 MB total for full mainnet history).
   - Stores the active tail (from last finalized epoch boundary to tip) in KV (`spv:tail:{chain}`) with `reorg` rollback up to 100 blocks.
   - Eliminates the root cause of `HANDCASH-DESKTOP` demoting `HandCash Chain` after 404s behind tip.
3. **`src/spvManifest.js` (new):**
   - Serves `GET /.well-known/brc-indexer.json` advertising `BRC-CLOUD`'s capabilities, current validated `headerTip` (height, hash, chainWork), `peers` list (from `env.SPV_PEERS`), and DER ECDSA signature using the Worker's identity key.
4. **`src/spvProofs.js` (new):**
   - Implements `GET /v1/spv/bump/:txid`, `GET /v1/spv/beef/:txid`, and `POST /v1/spv/beef/batch` (up to 50 txids).
   - Caches verified BUMPs/BEEFs in R2 (`spv/bump/{chain}/{txid}.bin`) once confirmed against the local validated header chain; falls through to federated Tier-2 peers → Arcade V2 → Bitails → WoC on cache miss.
   - Implements `GET /v1/spv/script/:scripthash/utxos` and `GET /v1/spv/outpoint/:txid/:vout/spent` backed by `chainProviders.js` + federated Tier-2 peers.
5. **Unify existing routes (`src/chainHeaders.js`, `src/chainRoots.js`):**
   - Point `/v1/chain/header/:height`, `/v1/chain/merkleroot/:height`, and `/v1/chain/tip` at the validated R2/KV header store first (preserving backward compatibility with existing Desktop builds).
   - Refactor `src/chainRoots.js` (`createCachedChainTracker`) to read from the validated `spvHeaderSync` store instead of calling WhatsOnChain directly, eliminating WoC 429s on BRC-MARKET listing provenance checks.
6. **Budget Guardrails (Free/Low-Cost Tier):**
   - R2 has zero egress fees and ~470 immutable chunk objects (< 80 MB).
   - KV writes occur only on new block arrival (~1 write per 10 min = ~144/day, well under free/paid quotas). No D1 writes on read paths.

### 4.2 `HANDCASH-DESKTOP` Blueprint (Federated SPV Client — TS + Rust `handcash-aeon`)

**Target repo:** `/home/spider/Work/handcash/HANDCASH-DESKTOP`

1. **`src/wallet/indexerFederation.ts` (new):**
   - Manages the federated pool of BRC-261 indexers: built-in multi-operator seed list (`BRC-CLOUD`, `Arcade V2` adapter, plus community/HandCash Tier-2 nodes), periodic `/.well-known/brc-indexer.json` refresh, peer gossip ingestion, `operatorIdentityKey` pinning, and per-peer health score (EMA latency, tip lag vs. highest verified tip, failure cooldowns) persisted in `durableStorage.ts`.
   - Optional BRC-88 SLAP discovery (`ls_spv_indexer`) to add new operators without app updates.
2. **`src/wallet/headerChainStore.ts` (new):**
   - Replaces the isolated 200-header LRU as the primary SPV truth store with a **checkpointed, `previousHash`-linked header chain** stored in `durableStorage.ts` (append-only segments per `custody-in-durable-store` guidance, with a hardcoded recent mainnet/testnet checkpoint at epoch boundary `E_0` so fresh installs download only ~1–3 MB of chunks).
   - Verifies PoW, `previousHash` continuity, and cumulative `chainWork` on every chunk and tail sync; handles reorgs cleanly by comparing total work.
   - Answers `getHeaderForHeight(h)` and `isValidRootForHeight(root, h)` locally in **< 1 ms** with zero network calls once synced.
3. **Update `src/wallet/blockHeaders.ts` & `src/wallet/chainTrackerFallback.ts`:**
   - Route `fetchBlockHeaderForHeight` and `createFallbackChainTracker` through `headerChainStore.ts` first, then `indexerFederation.ts` (downloading missing 2016-header chunks or tail on demand), while retaining legacy `Bitails` / `WhatsOnChain` adapters as last-resort fallbacks.
   - Preserve strict three-valued `valid | invalid | unknown` semantics and fast-fail timeouts.
4. **`src/wallet/spvProofClient.ts` (new):**
   - Federated client for `GET /v1/spv/bump/:txid` and `POST /v1/spv/beef/batch`.
   - Verifies every returned BUMP/BEEF against `headerChainStore.ts` before returning to callers (`chainIngest.ts`, `ingestLegacyAddress.ts`, BRC-150 provenance).
5. **Update `src/wallet/chainIngest.ts` (respecting `layers.ts`):**
   - Keep Refresh strictly `chainIngest` only (never BRC-39 history sync).
   - For legacy P2PKH / scripthash UTXO discovery, optionally union results from `k = 2` independent federated operators (when `>= 2` healthy `script-utxo` peers are available) so a single lagging/rate-limited host cannot hide an incoming deposit.
   - Never mark local spendable outputs unspendable on indexer omission.
6. **Rust `handcash-aeon` parity (`native-desktop/crates/handcash-net/src/headers.rs` + `federation.rs`):**
   - Mirror `indexerFederation.ts` and `headerChainStore.ts` in `handcash-net`: binary 2016-header chunk sync, `previousHash` + cumulative-work verification, and `FederatedIndexerPool` for BUMP/BEEF fetching.
   - *(Per repo rules: commit/push Rust work on the `rust` branch and update local install via `./scripts/install-local.sh`.)*

### 4.3 Optional Wave 2+ Reference Tier-2 Stream-Once Indexer (Clean-Room Rust)

To avoid `bwalletx-server`'s Open BSV (`bitcoinX`) dependency and Python block-parsing bottleneck, a minimal Apache-2.0/MIT Rust daemon (`handcash-spv-indexer`, ~1,500 LOC) can run on a ~$40–60/month VPS:

- Syncs headers + streams blocks once over BSV P2P (or block-archive HTTP), computes each transaction's BRC-74 BUMP while the block is in memory, indexes `scripthash → outpoints` and `outpoint → spendingTxid` in RocksDB/SQLite, and **discards raw block bytes immediately**.
- Publishes `/.well-known/brc-indexer.json` and serves `/v1/spv/*` directly to wallets and `BRC-CLOUD` Tier-1 relays.

---

## 5. Rollout Phases & Verification Plan

| Phase | Deliverable | Verification Criteria |
|---|---|---|
| **Phase 1: `BRC-CLOUD` Header Chunks & Manifest** | `spvHeaderVerify.js`, `spvHeaderSync.js`, `spvManifest.js`, R2 epoch chunks, unified `chainHeaders.js` + `chainRoots.js` | Unit tests reject forged PoW & broken `previousHash`; cron backfills epochs to R2; `/v1/spv/headers/chunk/{e}` returns exact 161,280 bytes with immutable cache headers; `chainRoots.js` passes without WoC calls. |
| **Phase 2: `BRC-CLOUD` BUMP/BEEF Cache** | `spvProofs.js` (`/v1/spv/bump/:txid`, `/v1/spv/beef/batch`), peer rotation | Confirmed BUMPs verified against local header store before R2 write; `202` for mempool, `404` for unknown; batch endpoint merges shared ancestors into one valid BRC-62 BEEF. |
| **Phase 3: `HANDCASH-DESKTOP` Federated Client (TS)** | `indexerFederation.ts`, `headerChainStore.ts`, `spvProofClient.ts`, updated `blockHeaders.ts` / `chainTrackerFallback.ts` / `chainIngest.ts` | Vitest suite: forged header rejected, 2-block reorg switches to heavier chainWork, lagging peer returns `unknown` without rejecting deposit, 2-peer UTXO union recovers coin omitted by 1 peer, local `isValidRootForHeight` hits in <1 ms offline. |
| **Phase 4: Rust `handcash-aeon` Parity** | `handcash-net` `headers.rs` chunk/chainWork + `federation.rs` | `cargo test -p handcash-net` passes identical PoW, reorg, and federation vectors as TS; local `./scripts/install-local.sh` verified. |
| **Phase 5: Multi-Operator Federation & Tier-2 Node** | Clean-room Rust Tier-2 VPS node + 2nd/3rd independent operators in seed list + SLAP `ls_spv_indexer` | Cold wallet syncs from checkpoint using only non-HandCash peer when `BRC-CLOUD` is blocked; zero WoC calls during normal send/receive. |

---

## 6. Risks & Mitigations

| Risk | Mitigation |
|---|---|
| **Open BSV license contamination** (e.g., copying `bitcoinX` from `bwalletx-server`) | Keep all HandCash TS/Rust code clean-room Apache-2.0/MIT; use `bwalletx-server` only as an architectural/cost reference. |
| **Deep reorg invalidating cached R2 chunks** | Only freeze an epoch chunk in R2 once `tipHeight >= epochEnd + 100`; keep the newest 100+ blocks in mutable KV tail with automatic rollback. |
| **Cloudflare KV/D1 write exhaustion** | Store finalized epochs & confirmed BUMPs in R2 (write-once); update KV tip/tail only when a new block arrives (~144 writes/day); zero D1 writes on SPV read paths. |
| **Privacy leakage on address/UTXO queries** | Use ElectrumX-style `scripthash` (`SHA256(script)`) in BRC-261 and rotate/split queries across federated operators rather than sending raw addresses to a single host. |
| **Client storage bloat on mobile/desktop** | Start from a hardcoded recent epoch checkpoint (~1–3 MB initial sync); full mainnet history (~75 MB) is optional and fetched lazily by epoch if an older BUMP height is encountered. |
