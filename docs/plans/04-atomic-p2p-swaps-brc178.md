# Track 4: Interoperable Atomic P2P Settlement & Multi-Asset Swaps (Draft BRC-178, No BSV-21)

**Status:** Wave 1 Audit, Interoperable Protocol Specification & Wave 2 Implementation Blueprint
**Task:** `task-1796488894560`
**Scope:** Single-transaction, all-or-nothing, multi-asset P2P swaps across BRC-100 wallets (`HANDCASH-DESKTOP` TS + Rust `handcash-aeon`, `1sat-wallet`, and third-party BRC-100 wallets) over BRC-33 messagebox, draft BRC-246 WebRTPay (`webrtpay/1`) data channels, and BRC-95 Atomic BEEF.
**Explicit Exclusion:** **No BSV-21** (`bsv21` basket, `BSV21.transfer`, overlay-fee outputs) and no retired `1sat-ft` encodings. Supported asset classes are **BSV**, **1Sat Ordinal NFTs (`1sat`, BRC-147 / BRC-150 v2)**, **BNT (`bntft`/`bntnft`, BRC-251 / BRC-255 / BRC-252)**, and **IPT (`iptft`/`iptnft`, BRC-253)**.

---

## 1. Executive Summary & Architectural Position

HandCash Desktop currently supports two distinct settlement models:

1. **Asynchronous single-asset market & direct offers (BRC-254)** — `src/wallet/bnt/bntMarket.ts`, `src/wallet/marketSettlement.ts`, `native-desktop/crates/handcash-app/src/market_native.rs`. The seller pre-signs a single asset input with `0xC3` (`SIGHASH_SINGLE | ANYONECANPAY | FORKID`) bound to one same-index payout output (`ordinal-v2`, `token-v2`, `direct-token`, `direct-ordinal`). Ideal for offline/standing offers, but structurally unable to express **N-for-M multi-asset swaps** because `SIGHASH_SINGLE` binds only one input to one output.
2. **Cross-chain HTLC swaps** — `src/wallet/swap/{offer,settle,htlc,settleRunner}.ts`, `src/machines/swapSettleMachine.ts`, box `swap-settle`. Two-transaction hash/timelock settlement across different blockchains (BSV <-> LTC/BTC/SOL).

**Draft BRC-178** fills the missing middle: **live-negotiated, single-transaction, N-for-M atomic P2P swaps on BSV** (e.g., 2 `1sat` NFTs + 500 `bntft` + 10,000 sats <-> 1 `1sat` NFT + 1 `iptnft`). Inheriting the core principle from `1sat-wallet/docs/p2p-settlement-protocol.md` — **"The protocol is the transaction"** — the Bitcoin `0x41` (`SIGHASH_ALL | SIGHASH_FORKID`) input signatures *are* the sole spend authorization. No separately signed settlement offer, canonical JSON commitment, lease, or coordinator state machine is added on top of the transaction.

To make draft BRC-178 interoperable, custody-safe, and aligned with HandCash's BRC architecture, this specification makes five decisive upgrades over `1sat-wallet`'s current implementation:

1. **Decentralized transport (BRC-246 + BRC-33):** Replaces the centralized Convex relay (`convex/p2p.ts`) with BRC-78 sealed envelopes over draft BRC-246 (`webrtpay/1`, `purpose: "messages"`) with BRC-33 PeerServ messagebox fallback and `/files` indirection for large BEEF/provenance bundles.
2. **Offline SPV & provenance via Atomic BEEF:** Replaces raw `txHex` on the wire with BRC-62/BRC-95 Atomic BEEF + BRC-150 v2 / BRC-255 proof packages so both wallets verify every input and asset lineage offline without trusting an indexer.
3. **BNT & IPT native support, zero BSV-21:** Replaces BSV-21 (`@1sat/templates` + overlay fees) with BRC-255 BNT and BRC-253 IPT (including BRC-69 holder-key linkage and sender-funded acceptor countersigning), failing closed on any BSV-21 input or output.
4. **Strict `0x41` sighash enforcement:** Verifies both `Spend.validate()` and that every counterparty unlocking script commits with `SIGHASH_ALL | SIGHASH_FORKID` (`0x41`).
5. **Durable custody-grade recovery & Rust parity:** Stores pending swaps in append-only `durableStorage.ts` (and SQLite in `native-desktop`), integrates with `walletCoordinator.ts` / `spendGuard.ts` (BRC-249) / `signedSendLifecycle.ts`, and closes the critical two-step `createAction(signAndProcess: false)` / `signAction(spends)` gap in `native-desktop/crates/handcash-app/src/brc100_native.rs`.

---

## 2. Part 1 — Ground-Truth Audit: `/home/spider/Work/Misc/1sat-wallet`

### 2.1 Audited Files & Verified Behavior

| File | Lines | Role & Key Verified Mechanisms |
|---|---|---|
| `docs/p2p-settlement-protocol.md` | 1–137 | Draft BRC-178 profile (`opldotdev/BRCs#6`). 7-step flow: lock offers -> resolve concrete inputs/receive scripts -> builder creates unsigned tx (`signAndProcess: false`, `randomizeOutputs: false`) -> peer verifies & signs own inputs (`0x41`) -> builder verifies, signs funding + own assets, broadcasts -> both internalize. |
| `lib/p2p-swap/wire.ts` | 1–278 | Shared strict wire parsers (`SWAP_MAX_INPUTS=64`, `SWAP_MAX_TX_HEX=200_000`, `SWAP_MAX_UNLOCK_HEX=1_000`, `SWAP_MAX_REASON=200`). Whitelists fields via `only()`. 4-step `SwapStep`: `contribute`, `candidate`, `signatures`, `outcome` (`txid`, `failed`, or `unknown`). `swapBuilder()` enforces `empty-offer`, `gifts-off` (opt-in per browser), `both-offer-bsv`; picks giver (gift) -> BSV payer -> initiator. |
| `lib/p2p-swap/candidate.ts` | 1–441 | Pure `composeSwap()` + fail-closed `checkSwapCandidate()`. Inputs: ordinals (initiator then participant), then BSV-21 tips, then builder funding. Outputs: index-aligned 1-sat ordinal receipts (`vout === vin`), BSV-21 receipts, BSV-21 change, overlay-fee outputs, BSV payment, builder change. Enforces P2PKH-only receive scripts (`/^76a914[0-9a-f]{40}88ac$/`) and per-tokenId conservation. |
| `lib/p2p-swap/wallet.ts` | 1–1307 | `deriveSwapKeys()` (L173): `[1, "onesat"]` keyID `p2pswap <session> <kind> <id>` counterparty `self` for assets; BRC-29 (`prefix=sessionId`, `suffix="swap"`) for BSV. `buildSwapCandidate()` (L617–761): reads `customInstructions` **before** `createAction` (because `createAction` reserves outputs), builds `inputBEEF`, calls `createAction({ options: { signAndProcess: false, randomizeOutputs: false } })`, stores local `StoredBuild` (`reference`, `signableTx`, `inputBEEF`, `myInputs`, `mySpends`), returns stripped unsigned `txHex`. `signSwapCandidate()` (L775–856): checks `candidateHash`, fetches source txs via `loadSources()`, validates via `checkSwapCandidate` + `checkPeerAssets`, signs own inputs via `materializeSpends` + `buildSpendsForResolved`, verifies with `Spend.validate()`. `finishSwap()` (L909–1050): checks `unsignedHex(tx) === candidate.txHex`, verifies peer unlocks, injects them into `completeSignedAction` (`signAction`), distinguishes `PRE_SIGN_ERRORS` (`failed`) from uncertain broadcast (`unknown`). `abandonSwapBuild()` (L1070) calls `abortAction`. `receiveSwap()` (L1088–1205) & `reconcileSwap()` (L1285–1307) verify `sameShape` and internalize idempotently. |
| `lib/p2p-swap/pending.ts` | 1–103 | Persists `PendingSwap` in `window.localStorage` (`1sat-p2p-swap-pending:<ik>:<sessionId>`) for 7 days (`PENDING_SWAP_TTL_MS`). Throws before signing if storage is unavailable. |
| `convex/p2p.ts` | 525–685 | Untrusted BRC-77 authenticated Convex mutation `session.settle`. Enforces monotonic transitions (`contribute` -> `candidate` -> `signatures` -> `outcome`), prevents cancellation once `signatures` or `outcome.unknown` is posted, restricts `candidate` and `failed`/`unknown` outcomes to `settlement.builder`. |

### 2.2 Gaps, Security Findings & Incompatibilities in `1sat-wallet`

1. **Centralized Relay Dependency (`convex/p2p.ts`):** Requires a hosted Convex backend to mediate `contribute`/`candidate`/`signatures`/`outcome`. Incompatible with wallet-to-wallet P2P over BRC-33 / BRC-246.
2. **Raw `txHex` on the Wire Instead of Atomic BEEF (`wire.ts:57`, `wallet.ts:742,786`):** The builder strips `signable.tx` down to raw unsigned `txHex`. The counterparty must call `loadSources()` -> `svc.getBeefForTxid()` against an external indexer for every input, breaking offline SPV verification and failing on unconfirmed/freshly-chained inputs.
3. **Hardwired BSV-21 & Overlay Fees (`candidate.ts:13,167-210,338-403`, `wallet.ts:567-608,1115-1127`):** Uses `@1sat/templates` `BSV21.decode`/`transfer`, `bsv21` basket, and mandatory overlay-fee outputs. **Must not be imported or supported in HandCash Desktop.**
4. **No BRC-150 v2 Offline Provenance (`wallet.ts:382-453`):** `checkPeerAssets` validates peer ordinals via external indexer APIs (Open Indexer) instead of verifying an attached BRC-150 v2 tip-to-origin provenance proof locally (Custody / Blind Relay).
5. **Missing Explicit `0x41` Sighash Assertion on Peer Unlocks (`wallet.ts:858-890,990-1002`):** `sighashByte()` is defined at L885, but `finishSwap()` only calls `verifySpend()` (`Spend.validate()`). A malicious contributor could sign with `SIGHASH_NONE | FORKID` or `ANYONECANPAY` if not explicitly rejected, risking unintended malleability or partial-binding surprises.
6. **No IPT Countersignature Phase:** Assumes all asset inputs are plain P2PKH unlocks; cannot settle BRC-253 countersigned IPT assets.
7. **`localStorage` Pending Swap Store (`pending.ts:40-63`):** Vulnerable to origin clears and browser eviction; violates HandCash's `custody-in-durable-store` invariant.
8. **Pre-Reservation `customInstructions` Lesson (Critical Keep):** `1sat-wallet/lib/p2p-swap/wallet.ts:654-669` surfaces a crucial BRC-100 Toolbox subtlety: once `createAction({ signAndProcess: false })` reserves the builder's offered outputs, `listOutputs` no longer returns them. The builder **must** capture signing metadata (`customInstructions` / derivation info) *before* calling `createAction`, and persist it locally alongside `reference` until `finishSwap` or `abortAction`.

---

## 3. Part 2 — Ground-Truth Audit: `HANDCASH-DESKTOP`

### 3.1 Existing Market, Swap, BRC-100 & Messaging Surfaces

| Layer | Audited Files | Current State & Exact Findings |
|---|---|---|
| **BRC-254 Market & Direct Offers (TS)** | `src/wallet/bnt/bntMarket.ts` (L1–755), `src/wallet/marketSettlement.ts`, `src/wallet/marketOffer/index.ts`, `docs/bsva/brcs/tokens/0254.md` | Complete BRC-254 implementation: `buildTokenMarketListing`, `cancelTokenMarketListing`, `createDirectTokenOffer` (L563–629), and `settleDirectTokenOffer` (L631–755) for `bntft`/`bntnft`/`iptft`/`iptnft` <-> sats or single-asset swaps using `0xC3` (`SINGLE + ANYONECANPAY + FORKID`), including IPT `wantLinkage` (BRC-69) and `validateIptSenderFundedProposal` / `assembleIptCosignatures`. Cannot express N-for-M multi-asset swaps. |
| **Cross-Chain HTLC Swaps (TS)** | `src/wallet/swap/offer.ts`, `src/wallet/swap/settle.ts`, `src/machines/swapSettleMachine.ts` | Cross-chain HTLC swaps (`SWAP_SETTLE_BOX = 'swap-settle'`, protocols `[2, 'swap order']`, `[2, 'swap settle']`, `[2, 'swap secret']`). Separate domain; BRC-178 must not share its box or message prefixes. |
| **Retired Fungible Quarantine (TS)** | `src/wallet/retiredFungible.ts` (L1–168), `src/wallet/brc100Handler.ts` (L171–174) | Explicitly quarantines retired `1sat-ft` and blocks retired fungible requests; HandCash has zero BSV-21 code and must keep it that way. |
| **BRC-100 Bridge (TS)** | `src/wallet/brc100Handler.ts` (L795–910, 1455–1585, 1910–2068), `src/wallet/appCreateAction.ts` (L1–29) | Passes `createAction`, `signAction`, `abortAction`, `internalizeAction`, `listOutputs` to Toolbox. **Finding 1 (L1460–1470):** `createAction` blocks external apps from spending BNT inputs (`BNT_WALLET_ONLY`). Wallet-native BRC-178 swaps must therefore run inside the wallet engine (with explicit user approval), while external apps (like 1Sat Wallet) can still drive `1sat` + BSV BRC-178 swaps through standard BRC-100. **Finding 2 (`appCreateAction.ts:13-29`):** `withImmediateAppBroadcast` spreads `...options` so `signAndProcess: false` and `randomizeOutputs: false` are preserved, **but** `brc100Handler.ts:1929-1965` must guard post-action BEEF caching/sealing when `result.signableTransaction` is returned without `txid`. **Finding 3:** `listOutputs` for `1sat` uses BRC-99/BRC-165 view gates (`filterItemOutputsForOrigin`, `p1SatSpendIds`); verify `includeCustomInstructions: true` is permitted only for approved spend flows. |
| **BRC-33 & Draft BRC-246 (TS)** | `src/wallet/messageTransport.ts` (L1–200), `src/wallet/directSession/{session,signal,channel,boxPoller}.ts`, `docs/bsva/brcs/peer/0246.md`, `docs/wallet-p2p-messagebox.md` | Production-ready BRC-33 (`messageboxPeerAuth.ts` BRC-103/104 + `X-BRC33-*`, `MESSAGEBOX_BODY_MAX=240_000`, `MESSAGEBOX_INNER_MAX=160_000`, `/files` up to 8 MiB with SHA-256) and draft BRC-246 v2 (`@bsv/webrtpay`, box `webrtpay_messages`, purpose `messages`, 256 KiB frame cap, 1 s ACK timeout with automatic BRC-33 fallback). `messageTransport.ts:96-175` already implements `MARKET_WIRE_PREFIX = 'handcash-market-v2:'` with `{ type: 'file', url, size, sha256 }` indirection — directly reusable for BRC-178. |
| **Native Rust Desktop (`handcash-aeon`)** | `native-desktop/crates/handcash-app/src/{brc100_native,market_native,bnt_native,messagebox,p2p_chat_calls}.rs` | **CRITICAL FINDING (`brc100_native.rs:1426-1575`):** `createAction` with `signAndProcess: false` is currently a **stub** returning `{"signableTransaction": {"reference": reference, "tx": []}}`! It does not parse/accept external `inputs`, `inputBEEF`, `unlockingScriptLength`, or `randomizeOutputs: false`, does not reserve UTXOs, and `signAction` ignores the `spends` map and rebuilds outputs from scratch. **Finding 2 (`messagebox.rs`, `p2p_chat_calls.rs`):** Rust has BRC-33 + BRC-78 (`seal_peer_message` / `open_peer_message`) and BNT (`bnt_native.rs`), but **no native Rust BRC-246 WebRTC data channel** yet (can transport BRC-178 over BRC-33 immediately and upgrade to BRC-246 when Rust WebRTC lands). **Finding 3 (`market_native.rs`):** Implements `1sat` `ordinal-v2` listings/purchases, not yet BRC-254 direct offers or BRC-178 multi-asset swaps. |
| **Wallet Coordination, Holding & Durability** | `src/wallet/walletCoordinator.ts`, `src/wallet/spendGuard.ts`, `src/wallet/vaultAccountHolding.ts`, `src/wallet/signedSendLifecycle.ts`, `src/wallet/durableStorage.ts` | Any swap build/sign/finish MUST acquire the `walletCoordinator` spend region, run `spendGuard` (`ensureHoldingFresh` + BRC-249 cooperative holding check — auto-moving a viewed account on spend if needed), propagate via `signedSendLifecycle.ts` (never blocking on Arcade silence), persist pending swap state in append-only `durableStorage.ts`, and trigger `scheduleHistoryBackupPush` on settlement. |

---

## 4. Part 3 — Interoperable Specification: Draft BRC-178 (HandCash / Multi-Asset Profile)

### 4.1 Normative Scope & Asset Classes

This profile specifies interoperable, single-transaction N-for-M atomic P2P swaps between two BRC-100 wallets (`initiator` and `participant`).

| Asset Kind | Filing / Basket | Proof Attached in Wire | Locking Script Form | Overlay Fee |
|---|---|---|---|---|
| `bsv` | `default` (BRC-29) | Builder funding in Atomic BEEF | P2PKH (`BRC-29` child) | None |
| `1sat` | `1sat` (BRC-147) | Complete **BRC-150 v2** tip-to-origin proof | P2PKH (1 sat, index-aligned) | None |
| `bntft` / `bntnft` | `bntft` / `bntnft` (BRC-255) | **BRC-255 §6** (or BRC-252 short) proof package | `bntHeldLock` (1 sat, `mode: open`) | None |
| `iptft` / `iptnft` | `iptft` / `iptnft` (BRC-253) | **BRC-253 §11** deploy + accepted tip BEEF + **BRC-69** linkage | `bntHeldLock` (1 sat, `mode: countersign`) | None |
| ~~`bsv21` / `1sat-ft`~~ | **FORBIDDEN** | — | **FAIL CLOSED (`UNSUPPORTED_ASSET_CLASS`)** | — |

### 4.2 Transport, Addressing & Framing (BRC-246 + BRC-33)

1. **Endpoint discovery:** Counterparty identity key + `messagebox` URL resolved via BRC-169 (with HandCash's pinned-friend key check `refuseBoundHandleConflict` enforced before any step).
2. **Wire prefix:** Every BRC-178 payload is UTF-8 JSON prefixed with `brc178:v1:` and sealed inside a **BRC-169 §7 / BRC-78** envelope addressed to the counterparty's identity key.
3. **Hot path (BRC-246):** When both wallets are online, sealed envelopes travel over the existing draft BRC-246 `webrtpay/1` data channel (`purpose: "messages"`, box `webrtpay_messages`, max frame 256 KiB, 1 s transport ACK).
4. **Fallback / offline path (BRC-33):** If no BRC-246 session is open, dial fails, or a frame misses its 1 s ACK, the exact same sealed envelope is posted to the counterparty's BRC-33 messagebox (box `p2p_swap`, or `inbox` when interoperating with single-box peers; authenticated via BRC-103/104 or `X-BRC33-*`).
5. **Large-payload indirection:** Because Atomic BEEF + BRC-150 v2 / BRC-255 proofs can exceed `MESSAGEBOX_INNER_MAX` (160 KiB), any envelope larger than 150 KiB MUST be uploaded (still BRC-78 encrypted) via messagebox `/files` (up to 8 MiB) and referenced as:
   ```json
   { "t": "file", "swapId": "<32-hex>", "url": "https://...", "size": 123456, "sha256": "<64-hex>" }
   ```
   Receivers MUST verify `size`, URL host allowlist/HTTPS, and `sha256` before decrypting.
6. **Idempotency:** Because BRC-246 fallback can deliver a message over both the data channel and BRC-33, receivers MUST deduplicate by `(swapId, step, senderIdentityKey)` and acknowledge BRC-33 messages only after durable local ingest.

### 4.3 Canonical `SwapTerms` & Deterministic Builder Selection

```ts
export type SwapSide = 'initiator' | 'participant'

export type SwapAssetLeg =
  | { kind: 'bsv'; satoshis: number }
  | { kind: '1sat'; outpoint: string; origin: string; name?: string }
  | { kind: 'bntft' | 'bntnft'; assetId: string; amount: string; sym?: string; dec?: number }
  | { kind: 'iptft' | 'iptnft'; assetId: string; amount: string; sym?: string; dec?: number }

export type SwapTerms = {
  v: 1
  swapId: string // 16 random bytes lowercase hex (32 chars)
  network: 'main' | 'test'
  initiator: string // 33-byte compressed identity key hex
  participant: string // 33-byte compressed identity key hex
  initiatorLegs: SwapAssetLeg[]
  participantLegs: SwapAssetLeg[]
  initiatorAllowsGift?: boolean // default false
  participantAllowsGift?: boolean // default false
  expiresAt: number // Unix ms; informational UI guard, not script-enforced
}
```

- `termsHash = sha256(canonicalJson(terms))` (sorted keys, no `undefined`, minimal numbers).
- **Deterministic `swapBuilder(terms)`** (matching `1sat-wallet/lib/p2p-swap/wire.ts:235-269`):
  1. If both `initiatorLegs` and `participantLegs` are empty -> refuse `empty-offer`.
  2. If both sides include a `bsv` leg with `satoshis > 0` -> refuse `both-offer-bsv`.
  3. If only one side has legs (gift): require that side's `*AllowsGift === true` (else refuse `gifts-off`); the giver is `builder`.
  4. Otherwise, the side offering `bsv` is `builder`.
  5. Otherwise, `initiator` is `builder`.
- **Bounds:** Max 64 total inputs (`SWAP_MAX_INPUTS = 64`), max 24 legs per side, max unlocking script 1,000 hex chars (or 4,096 hex chars for IPT countersigned unlocks).

### 4.4 Deterministic Transaction Layout

Both wallets MUST construct and verify the exact same input and output ordering (`randomizeOutputs: false`):

| Section | Inputs (`vin` order) | Outputs (`vout` order) |
|---|---|---|
| **1. `1sat` Ordinals** | Initiator's `1sat` outpoints (in `terms` order), then Participant's `1sat` outpoints | **Strictly index-aligned** (`vout === vin`): 1 sat P2PKH receipt to the opposite side's receive script for each `1sat` leg |
| **2. BNT (`bntft`/`bntnft`)** | Initiator's BNT tip outpoints (grouped by leg order), then Participant's BNT tip outpoints | Recipient BNT outputs (1 sat each, `bntHeldLock`), then owner BNT change outputs (1 sat each, omitted if change is `0`) |
| **3. IPT (`iptft`/`iptnft`)** | Initiator's IPT tip outpoints (grouped by leg order), then Participant's IPT tip outpoints | Recipient IPT outputs (1 sat each, `bntHeldLock` countersign clause), then owner IPT change outputs (1 sat each, omitted if change is `0`) |
| **4. BSV Payment & Funding** | Builder's BSV funding UTXOs (added by BRC-100 `createAction`) | Contributor's BSV payment output (if builder pays BSV: exact `satoshis` to contributor's BRC-29 script), then Builder's BSV change output(s) |

**Why this layout is strictly superior and interoperable:**
- For a **BSV + `1sat` swap**, sections 2 and 3 are empty, so the transaction layout is **byte-for-byte identical** to `1sat-wallet/lib/p2p-swap/candidate.ts`.
- Because `1sat` inputs and outputs are index-aligned at `0..N-1` (1 sat each), every ordinal satoshi transfers to its exact recipient without needing BRC-254's two buyer pad inputs.
- Because BNT and IPT carry their asset identity and conservation in their locking scripts (BRC-255 / BRC-253), they sit cleanly after `1sat` with zero overlay fees.

### 4.5 Key Derivation & BRC-69 Linkage

| Leg Type | Derivation Protocol | Key ID | Counterparty | Notes |
|---|---|---|---|---|
| `1sat` receive | `[1, "onesat"]` (or BRC-29 self child) | `p2pswap <swapId> 1sat <origin>` | `self` | Matches `1sat-wallet` for cross-wallet `1sat` interop; HandCash records remittance in `1sat` basket on internalize. |
| `bntft`/`bntnft` receive & change | BRC-255 §8 `bnt holder` | Fresh random / deterministic per `(swapId, assetId, role)` | `self` | Never reuses identity key. |
| `iptft`/`iptnft` receive & change | BRC-253 §2 `ipt holder` | Fresh per `(swapId, assetId, role)` | `self` | MUST attach **BRC-69 key linkage** sealed to each acceptor of `assetId` (`IptRecipient[]`). |
| `bsv` payment | BRC-29 `[2, "3241645161d8"]` | `<swapId> brc178-pay` | `builderIdentityKey` | Standard BRC-29 payment; payee internalizes via `internalizeAction({ protocol: "wallet payment" })`. |

### 4.6 Wire Protocol Messages (4 Core Steps + Optional Negotiation & IPT Cosign)

All messages are wrapped in `brc178:v1:<json>` and BRC-78 sealed:

1. **Negotiation (optional, before settlement):**
   - `propose`: `{ t: 'propose', terms: SwapTerms }`
   - `accept`: `{ t: 'accept', swapId, termsHash }`
   - `cancel`: `{ t: 'cancel', swapId, reason? }` — **refused** once either side has released `signatures`.
2. **Step 1 — `contribute` (Contributor -> Builder):**
   ```json
   {
     "t": "contribute",
     "swapId": "<32-hex>",
     "termsHash": "<64-hex>",
     "inputs": ["<txid>_<vout>"],
     "inputBeefB64": "<BRC-62 BEEF of all contributor inputs>",
     "provenance": {
       "oneSat": { "<outpoint>": { /* BRC-150 v2 ProvenanceV2 */ } },
       "bnt": { "<outpoint>": { /* BRC-255 §6 BntPackage */ } }
     },
     "receive": {
       "oneSat": [{ "id": "<outpoint>", "script": "<p2pkh-hex>" }],
       "bnt": [{ "assetId": "...", "holderKey": "<33-byte-hex>" }],
       "bntChange": [{ "assetId": "...", "holderKey": "<33-byte-hex>" }],
       "ipt": [{ "assetId": "...", "holderKey": "<33-byte-hex>", "linkage": [] }],
       "iptChange": [{ "assetId": "...", "holderKey": "<33-byte-hex>", "linkage": [] }],
       "bsv": "<p2pkh-hex or null>"
     }
   }
   ```
3. **Step 2 — `candidate` (Builder -> Contributor):**
   - Builder validates contributor's `inputBeefB64`, BRC-150 v2 / BRC-255 proofs, and IPT linkages.
   - Builder captures its own asset outputs' `customInstructions` **before** calling `createAction` (avoiding post-reservation disappearance).
   - Builder calls `createAction({ inputBEEF, inputs, outputs, options: { signAndProcess: false, randomizeOutputs: false } })`.
   - Builder validates the resulting `signableTransaction.tx` with `checkSwapCandidate()`, stores `StoredBuild` durably (keeping `reference` strictly local), and sends:
   ```json
   {
     "t": "candidate",
     "swapId": "<32-hex>",
     "termsHash": "<64-hex>",
     "candidateHash": "<sha256-hex of unsigned raw tx>",
     "candidateBeefB64": "<BRC-62/95 BEEF containing unsigned candidate + all input ancestries>",
     "provenance": { "oneSat": {}, "bnt": {} },
     "iptLinkages": { "<assetId>": [] }
   }
   ```
   *(Interop note: if interoperating with a `1sat-wallet` peer that sends `txHex` without `candidateBeefB64`, HandCash may fetch input BEEFs only if BRC-150 v2 provenance still verifies completely; it MUST never promote indexer metadata to proven.)*
4. **Step 3 — `signatures` (Contributor -> Builder):**
   - Contributor verifies `candidateHash`, reconstructs the unsigned tx + all source outputs from `candidateBeefB64` (zero indexer trust), runs fail-closed `checkSwapCandidate()`, verifies builder's BRC-150 v2 / BRC-255 proofs, prompts the user for explicit approval (showing every asset given, every asset received, and counterparty identity), persists a **durable pending swap record**, signs **only** its own inputs with **`0x41` (`SIGHASH_ALL | SIGHASH_FORKID`)**, validates every unlock with `Spend.validate()`, and sends:
   ```json
   {
     "t": "signatures",
     "swapId": "<32-hex>",
     "candidateHash": "<64-hex>",
     "signatures": [{ "vin": 0, "unlockingScript": "<hex>" }]
   }
   ```
5. **Step 3b — IPT Acceptor Countersigning (Conditional, Builder-Driven):**
   - When any leg is `iptft` or `iptnft`, the builder signs its own asset + funding inputs (`0x41`) with `noSend: true`, validates the full holder-signed `proposalEf` via `validateIptSenderFundedProposal()`, submits sender-funded cosign requests (`funding: "sender"`, carrying both sides' BRC-69 linkages) to each distinct IPT acceptor, and merges cosignatures via `assembleIptCosignatures()`.
   - If any acceptor refuses, nothing is broadcast; builder calls `abortAction({ reference })` and sends `outcome: { kind: 'failed', reason }`.
6. **Step 4 — `outcome` (Builder -> Contributor):**
   - Builder verifies `unsignedHex(tx) === candidate`, verifies every contributor unlock with `Spend.validate()` **and** `sighashByte(unlock) === 0x41`, completes `signAction({ reference, spends })`, registers the signed tx with `signedSendLifecycle.ts` (durable propagation + late reject handling), clears `StoredBuild`, and sends:
   ```json
   {
     "t": "outcome",
     "swapId": "<32-hex>",
     "outcome": { "kind": "txid", "txid": "<64-hex>", "atomicBeefB64": "<optional BRC-95 Atomic BEEF>" }
   }
   ```
   - On pre-sign failure: `abortAction({ reference })` + `{ kind: 'failed', reason }`.
   - On uncertain broadcast: `{ kind: 'unknown' }` — both sides retain their durable pending record and reconcile against the chain.
7. **Receipt & Internalization (Both Sides):**
   - Verify `final.id('hex') === txid` and `sameShape(final, candidateUnsignedTx)`.
   - `1sat` receipts: extend prior BRC-150 v2 provenance locally via `extendProvenanceV2()` (no mempool indexer walk), internalize into `1sat` basket with remittance.
   - `bntft`/`bntnft` receipts & change: verify via `checkBntTx()`, file into BNT ledger with extended BRC-255 package.
   - `iptft`/`iptnft` receipts & change: file into IPT ledger once accepted/mined (BRC-253 §11).
   - `bsv` receipt: `internalizeAction({ tx: atomicBeef, outputs: [{ outputIndex, protocol: 'wallet payment', paymentRemittance }] })`.
   - Call `scheduleHistoryBackupPush('p2pSwap')` and clear the durable pending swap record.

### 4.7 Security & Fail-Closed Invariants

- **Sighash lock (`0x41` only):** Every input signature (contributor asset, builder asset, builder funding) MUST use `SIGHASH_ALL | SIGHASH_FORKID` (`0x41`). Reject `0xC3`, `0x82`, `0xC2`, or any non-`0x41` byte.
- **No BSV-21 / No retired fungibles:** Reject any input or output whose script decodes as BSV-21 or `1sat-ft`.
- **No unoffered wallet inputs:** Neither side may sign an input not explicitly listed in its own `SwapTerms` / funding role.
- **No approval bypass:** Every BRC-178 swap sign/build requires explicit user approval displaying all given/received assets and the verified peer identity (never covered by Auto-Pay or generic basket grants).
- **Cooperative holding (BRC-249):** `spendGuard.ts` runs `ensureHoldingFresh` before build/sign; if the active account is held on another device, `takeViewedAccountForSpend` moves it quietly on spend (or fails closed).
- **Durability:** Pending swap records live in append-only `durableStorage.ts` (TS) and SQLite `p2p_swaps` (Rust) for 7 days so a crash/reload after releasing signatures still reconciles on chain and internalizes receipts.

---

## 5. Part 4 — Concrete Wave 2 File-by-File Implementation Plan (`HANDCASH-DESKTOP`)

### Slice 2A — Pure BRC-178 Protocol Engine (TS, Zero UI/Network Side Effects)

1. **`src/wallet/p2pSwap/wire.ts`** *(new)*
   - Bounded parsers (`SWAP_MAX_INPUTS=64`, `SWAP_MAX_LEGS=24`, strict field whitelists), `SwapTerms`, `SwapAssetLeg`, `SwapWireMessage` (`propose`, `accept`, `cancel`, `contribute`, `candidate`, `signatures`, `outcome`, `file`), `termsHash()`, `swapBuilder()`, and explicit BSV-21 / `1sat-ft` rejection (`UNSUPPORTED_ASSET_CLASS`).
2. **`src/wallet/p2pSwap/candidate.ts`** *(new)*
   - Pure `composeMultiAssetSwap()` and fail-closed `checkMultiAssetSwapCandidate()`:
     - Index-aligned `1sat` inputs/outputs (`vout === vin`, 1 sat, P2PKH).
     - `bntft`/`bntnft` and `iptft`/`iptnft` conservation (`readBnt`, `bntHeldLock`, `sameRules`), exact recipient + change outputs, zero overlay-fee outputs.
     - BSV payment output verification.
     - Strict `0x41` sighash checker (`assertSighashAllForkId`) + `Spend.validate()` wrapper.
3. **`src/wallet/p2pSwap/wire.test.ts` & `src/wallet/p2pSwap/candidate.test.ts`** *(new)*
   - Unit tests covering: `1sat`<->BSV, `1sat`+`bntft`<->`1sat`+`iptnft`, gifts on/off, both-offer-BSV refusal, BSV-21 rejection, non-`0x41` sighash rejection, ordinal index misalignment, BNT conservation/burn/cross-asset netting failures.

### Slice 2B — Wallet Orchestration, Durability, Provenance & IPT Cosigning (TS)

4. **`src/wallet/p2pSwap/pendingStore.ts`** *(new)*
   - Append-only durable pending-swap journal backed by `src/wallet/durableStorage.ts` (7-day TTL, keyed by `(identityKey, swapId)`). Never uses `localStorage` or IndexedDB alone.
5. **`src/wallet/p2pSwap/wallet.ts`** *(new)*
   - `deriveSwapReceiveKeys()` (`1sat` `[1,'onesat']`, BNT `bnt holder`, IPT `ipt holder` + BRC-69 linkage, BSV BRC-29).
   - `prepareSwapContribution()` (gathers outpoints, builds `inputBeefB64`, attaches BRC-150 v2 & BRC-255 proofs, checks BRC-249 holding via `spendGuard.ts`).
   - `buildSwapCandidate()` (captures `customInstructions` **before** `createAction`, runs inside `walletCoordinator.ts` spend region, calls `createAction({ signAndProcess: false, randomizeOutputs: false })`, validates candidate + peer proofs, stores `StoredBuild` durably).
   - `signSwapCandidate()` (offline verification from `candidateBeefB64`, saves durable pending record before signing, signs only own inputs with `0x41`).
   - `finishSwap()` (verifies peer `0x41` unlocks, runs optional BRC-253 IPT sender-funded `cosignIptInputs` / `assembleIptCosignatures`, completes `signAction`, hands off to `signedSendLifecycle.ts`, calls `scheduleHistoryBackupPush`).
   - `abandonSwapBuild()` (`abortAction` + clear build) and `receiveSwap()` / `reconcilePendingSwaps()` (`sameShape` check, `extendProvenanceV2`, idempotent `internalizeAction` / BNT / IPT filing).
6. **`src/wallet/p2pSwap/transport.ts`** *(new)*
   - Registers `P2P_SWAP_WIRE_PREFIX = 'brc178:v1:'` on `src/wallet/messageTransport.ts` (reusing `sealPeerMessage` / `openPeerMessage`, BRC-246 `tryDirectDeliver`, BRC-33 `p2p_swap` / `inbox` fallback, and `/files` SHA-256 indirection for >150 KiB BEEF bundles).
7. **`src/wallet/messageTransport.ts`** *(modify)*
   - Route inbound `brc178:v1:` frames (from both BRC-246 direct channel and BRC-33 poll) to `p2pSwap/transport.ts` with idempotent deduplication before ACK.
8. **`src/wallet/brc100Handler.ts`** *(modify)*
   - Ensure `createAction` with `options.signAndProcess === false` returns `signableTransaction` cleanly without triggering `sealAfterAppCreateAction` / `cacheCreateActionBeef` until `signAction` returns a `txid`.
   - Keep `BNT_WALLET_ONLY` guard for untrusted third-party origins; allow external BRC-100 apps (e.g., 1Sat Wallet) to execute `1sat` + BSV BRC-178 flows cleanly with explicit per-action approval.

### Slice 2C — Aeon Statechart & UI (TS, Chart-Before-JSX)

9. **`src/machines/p2pSwapMachine.ts`** *(new)* & **`src/machines/machineManifest.ts`** *(modify)*
   - XState v5 machine driving the full lifecycle: `idle` -> `composing` -> `awaitingAccept` -> `contributing` -> `building` -> `reviewingCandidate` -> `awaitingSignatures` -> `cosigningIpt` -> `finalizing` -> `reconciling` -> `settled` / `failed` / `cancelled`.
   - Registered in `machineManifest.ts`; zero `useState` screen-step flags; `aeonAdherence.test.ts` allowlist unchanged.
10. **`src/machines/p2pSwapMachine.test.ts`** *(new)*
    - Chart tests using `fromPromise` fake actors and `waitFor` asserting all transitions, cancellation lock after `signatures`, IPT cosign refusal, and uncertain-broadcast reconciliation.
11. **`src/components/messages/P2pSwapCard.tsx` & `src/components/messages/P2pSwapComposer.tsx`** *(new)* + **`src/components/messages/ChatThread.tsx`** *(modify)*
    - Built purely with `@aeon-ui/react` + `stateToAttr` + `handcash.css`. Embeds live multi-asset swap cards inside friend chat threads (selecting `1sat` collectables, BNT/IPT tokens, and BSV) with clear Give/Get summary before signing.

### Slice 2D — Native Rust `handcash-aeon` Prerequisite & Parity

12. **`native-desktop/crates/handcash-app/src/brc100_native.rs`** *(modify — CRITICAL PREREQUISITE)*
    - Replace the `signAndProcess: false` stub (L1480–1575) with real two-step BRC-100 execution:
      - Parse external `inputs` (`outpoint`, `unlockingScriptLength`) + `inputBEEF`, honor `options.randomizeOutputs: false`, select & reserve funding UTXOs in `PendingActionState`, return real `signableTransaction: { reference, tx: atomic_beef_bytes }`.
      - In `signAction`: accept `spends` map (`vin -> unlockingScript`), verify external unlocks (`0x41` when required), sign wallet funding inputs, finalize tx, release/consume reservations, broadcast (unless `noSend: true`), return `{ txid, tx }`.
      - In `abortAction`: release reserved UTXOs and delete `PendingActionState`.
13. **`native-desktop/crates/handcash-app/src/p2p_swap_native.rs`** *(new)*
    - Native Rust port of `wire.ts`, `candidate.ts`, `pendingStore.ts` (SQLite `p2p_swaps` table), and BRC-33 `brc178:v1:` transport via `messagebox.rs` (`seal_peer_message` / `open_peer_message`), reusing `bnt_native.rs` for BNT/IPT script validation and `market_native.rs` for BRC-150 provenance verification.
14. **`native-desktop/crates/handcash-app/src/ui/`** *(modify)*
    - Wire native `handcash-aeon` P2P swap card and composer into the Messages view, matching TS statechart states and approval copy.

### Slice 2E — End-to-End Verification & Interop Certification

- **Focused TS tests:** `npx vitest run src/wallet/p2pSwap/ src/machines/p2pSwapMachine.test.ts src/machines/aeonAdherence.test.ts`
- **Focused Rust tests:** `cargo test --manifest-path native-desktop/Cargo.toml brc100_native p2p_swap_native`
- **Two-wallet interop matrix:**
  1. HandCash Desktop (TS) <-> HandCash Desktop (Rust `handcash-aeon`): `1sat` + `bntft` + BSV <-> `1sat` + `iptnft` over BRC-33 (and BRC-246 on TS<->TS).
  2. HandCash Desktop <-> `1sat-wallet` (external BRC-100 provider + direct BRC-178): `1sat` NFT <-> BSV and `1sat` <-> `1sat` swaps; verify BSV-21 offers fail closed with `UNSUPPORTED_ASSET_CLASS`.
  3. Fault injection: mid-swap reload after `signatures` (7-day durable recovery), uncertain broadcast (`unknown` -> chain reconciliation), IPT acceptor refusal (zero broadcast, funding aborted), and >160 KiB Atomic BEEF `/files` indirection.
