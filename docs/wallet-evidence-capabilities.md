# Portable Evidence & Transferable Capabilities

**Status:** Architecture & protocol specification (standalone primitives implemented in `src/wallet/evidenceBundle.ts` and `src/wallet/timedCapability.ts`).  
**Stack:** BRC-100 / BRC-3 / BRC-29 / BRC-42-43 / BRC-150 / Atomic BEEF / BRC-261.

---

## 1. Purpose & Wallet-Layer Boundary

HandCash Desktop separates custody, local state, chain ingest, and history replication (`src/wallet/layers.ts`). Portable evidence and timed-return capability primitives sit **strictly above** those layers as self-verifying, transport-agnostic artifacts:

| Layer | Relationship to Evidence & Capabilities |
|---|---|
| `custody` (`vault.ts`, `brc29Keys.ts`) | Produces BRC-3 / BRC-43 signatures and BRC-29 return locking scripts. Evidence bundles **never** carry private keys, seeds, or BRC-29 `derivationPrefix`/`derivationSuffix` secrets. |
| `localState` (`session.ts`, `custodyJournal.ts`) | Remains the sole authority for spendable UTXOs and remittance. Importing an evidence bundle never mutates spendable state or bypasses BRC-249 account holding (`spendGuard`). |
| `chainProofKind` (`chainProofKind.ts`) | Settlement truth stays anchored to SPV (`headerProven` vs `unconfirmed` vs `unknown`). A mutually countersigned proposal is **never** classified as on-chain settlement. |
| `historyReplica` (`historyBackup.ts`) | BRC-39 backs up private wallet state. Evidence bundles are selective, counterparty-shareable proofs; they never replace BRC-39. |
| Least-information caches | Durable local caches keep only compact verification verdicts and digests. Full Atomic BEEF and BRC-150 lineage blobs travel only inside explicitly exported portable bundles (capped at `REMITTANCE_MAX_BEEF_B64_CHARS`; omitted if over budget, never truncated). |

---

## 2. Cryptographic & Wire Primitives

### 2.1 Canonical Serialization & Domain Separation

Every signed object is serialized as deterministic canonical JSON:

- Object keys are recursively sorted by UTF-16 code-unit order.
- Object properties with value `undefined` are omitted.
- Non-finite numbers (`NaN`, `Infinity`, `-Infinity`) are rejected fail-closed.
- Preimage format (UTF-8):

```text
handcash-evidence:v1:<kind>
<canonicalJson>
```

- `bundleHash` / `descriptorHash` = lowercase hex `SHA-256(preimage)`. Verifiers always recompute the digest from the payload and reject any mismatch.

### 2.2 BRC-3 / BRC-43 Signatures (BRC-100 Native)

Signatures are DER-encoded secp256k1 ECDSA (`signatureDerHex`) over the UTF-8 preimage bytes (Bitcoin SHA-256 + secp256k1, matching `PublicKey.verify` / BRC-3):

1. **Direct identity mode (`signer.mode = 'identity'`)** — signed directly by a compressed secp256k1 identity key (`02`/`03` + 64 hex chars).
2. **BRC-42/43 scoped mode (`signer.mode = 'brc43'`)** — signed by a child key derived with `protocolID` (default `[2, "handcash evidence bundle"]`), explicit `keyID`, and `counterparty` (typically `'anyone'` so any third-party verifier can independently derive `new KeyDeriver('anyone').derivePublicKey(protocolID, keyID, identityKey)` and confirm key ownership without learning root keys).

Because both modes use standard BRC-3 / BRC-43, any BRC-100 wallet can produce and verify signatures through `getPublicKey`, `createSignature`, and `verifySignature` without exposing raw private keys.

### 2.3 Settlement Anchor Typing (`SettlementEvidenceState`)

Every receipt, handover, and capability explicitly separates **proposals** from **settled chain facts**:

| `settlement.status` | Meaning | Counts as Settled? |
|---|---|---|
| `proposal` | Pre-sign offer or commitment; no signed Bitcoin tx anchored yet. | **No** |
| `signed-unconfirmed` | Signed Bitcoin cheque (`ChainProofKind.kind === 'unconfirmed'`); SPV-chainable only if `ancestry === 'bodies-complete'`. | **No** (pending inclusion) |
| `header-proven` | Merkle-proven under a block header (`ChainProofKind.kind === 'headerProven'`, `height > 0`). | **Yes** |
| `invalidated` | Conflicting spend or miner/SPV rejection (`competingTxid?`, `reason`). | **No** |

---

## 3. Triple-Entry Receipt & Handover Bundles

Implemented in `src/wallet/evidenceBundle.ts`.

### 3.1 Triple-Entry Accounting Model

Traditional two-party receipts leave each party with an alterable private ledger. A **triple-entry bundle** binds three independent witnesses into one portable document:

1. **Entry 1 — Initiator / Grantor signature** over canonical payload (`role: 'initiator'`).
2. **Entry 2 — Counterparty / Grantee countersignature** over the exact same `bundleHash` (`role: 'counterparty'`).
3. **Entry 3 — Shared Bitcoin transaction anchor** (`txid`, `outpoints[]`, optional Atomic BEEF `beefB64`, and optional BRC-150 v2 `provenance` for 1-sat assets).

### 3.2 Receipt Bundle (`kind: 'receipt'`)

Records a BSV, 1-sat, or token transfer:

- `bundleId`, `createdAt`, `initiatorIdentityKey`, `counterpartyIdentityKey`
- `currency: 'BSV' | '1sat' | 'token'`, `satoshis`, `assetOrigin?`, `outpoints: string[]` (`<txid>_<vout>`)
- `txid?`, `memoDigest?` (SHA-256 of private invoice/memo when least-information is preferred), `memo?` (optional explicit text)
- `settlement: SettlementEvidenceState`
- Optional `beefB64` (size-capped) and `provenance` (`ProvenanceV2`)

### 3.3 Handover Bundle (`kind: 'handover'`)

Records a custody or capability transition (`transfer`, `loan-start`, `loan-return`, or `fulfillment`):

- `fromIdentityKey`, `toIdentityKey`, `assetKind: '1sat' | 'token' | 'account-capability'`
- `assetOrigin?`, `fromOutpoint?`, `toOutpoint`, `txid?`, `handoverReason`
- `settlement`, optional `beefB64`, optional `provenance`

### 3.4 Fail-Closed Verification Rules

- `countersignReceiptBundle` / `countersignHandoverBundle` verify the existing `bundleHash` and initiator signature before appending the counterparty signature.
- `verifyReceiptBundle` / `verifyHandoverBundle` independently check:
  1. Payload schema, duplicate `outpoints` rejection (a single UTXO can never be double-counted), and `bundleHash === computeEvidenceHash(kind, payload)`.
  2. `beefB64` size cap (`<= REMITTANCE_MAX_BEEF_B64_CHARS`).
  3. Initiator signature (and counterparty signature when present, setting `countersigned: boolean`).
  4. When `beefB64` is attached: parses `Beef.fromBinary`, locates `txid`, verifies each claimed `outpoints` entry exists in the transaction, checks output satoshi totals (for `1sat`, each outpoint must be exactly 1 satoshi), verifies `expectedLockingScriptHex` when present, and scans the remaining outputs of `tx` to report `unexpectedExtraOutputs` paying the same script.
  5. When `provenance` is attached: verifies BRC-150 v2 lineage via `verifyProvenanceV2` against the held outpoint (`provenanceVerified: boolean`).
  6. Emits `isSettled: payload.settlement.status === 'header-proven'` so callers never mistake a countersigned proposal for settled funds.

### 3.5 Commercial-Order Reconciliation & `internalizeAction` Idempotency Boundary

Wallet-level UTXO custody (`internalizeAction`) and commercial-order fulfillment are **distinct layers** and must never be conflated:

- **Audit of existing `internalizeAction` paths (read-only):**
  - `sendBrc29Payment.ts` (`:1051–1075`) catches `alreadyInternalizedError` and returns `{ accepted: true, satoshis: 0, reason: 'already-imported' }`, gating notifications on `gained > 0`.
  - `ingestItemSettle.ts` (`:313–347`) deduplicates self-sends and already-claimed outpoints via `beginOneSatImport`, returning `reason: 'already-imported'`.
  - `internalizeBroadcast.ts` (`:62–73`, `:119–121`) + `brc100Handler.ts` (`:2598–2615`) have two follow-up hardening gaps (deferred while sibling chat #11 edits `brc100Handler.ts`): (1) `creditedSatoshis` sums `args.outputs` without deduplicating repeated `outputIndex` entries, and (2) on `alreadyInternalizedError` it returns `{ accepted: true, isMerge: true, txid, satoshis }` with non-zero `satoshis`, while `brc100Handler.ts` does not gate receive sound/announcement on `!result.isMerge`.
  - Even when `internalizeAction` is strictly idempotent per `(txid, vout)`, a **third-party resend to a previously used BRC-29 script** or a **second output in a new tx** has a brand-new `(txid, vout)` and MUST still be internalized into custody so funds are not stranded.
- **`OrderReconciliationLedger` (`src/wallet/evidenceBundle.ts`):** sits above custody and classifies every receipt with compile-time invariant `isAdditionalOrder: false`:
  - `duplicate-delivery` (`bundle-hash` | `consumed-outpoint` | `repeated-remittance` via `computeRemittanceDigest`) — idempotent no-op (`fulfillsOrder: false, requiresRefundOrCredit: false`).
  - `unexpected-duplicate-payment` (`reused-script-resend` | `order-already-fulfilled` | `extra-output-on-same-tx`) — flags unsolicited resends to retired order scripts, second payments on fulfilled orders, or extra same-script outputs in one tx (`fulfillsOrder: false, requiresRefundOrCredit: true`).
  - `underpaid` (`shortfallSatoshis`, `cumulativePaidSatoshis`) — never fulfills an order or opens a second order.
  - `overpaid` (`excessSatoshis`, explicit `OverpaymentPolicy`: `'accept-with-excess-credit'` vs `'reject-overpayment'`) — never splits excess satoshis into a second commercial order.
  - `expired` (`observedAt > order.expiresAt`) — never fulfills an expired order even when exact satoshis settled (`requiresRefundOrCredit: true`).
  - `rejected` (`not-settled` | `not-countersigned` | `terms-mismatch` | `invalid-receipt`) — unsettled/unconfirmed receipts do not consume the outpoint, allowing clean promotion once `header-proven`.

---

## 4. Time-Windowed / Loaned 1-Sat Capabilities & Timed-Return Transactions

Implemented in `src/wallet/timedCapability.ts`.

### 4.1 Capability Descriptor (`TimedCapabilityDescriptor`)

A time-bounded capability grants scoped use of a 1-sat asset (`assetOrigin`, `loanOutpoint`) from `grantorIdentityKey` to `granteeIdentityKey` over `[validFrom, returnAt)` with a pre-agreed return destination (`returnLockingScriptHex`, normally a fresh BRC-29 locking script owned by the grantor).

- `lockTimeKind`: `'block-height'` (`1 <= returnAt < 500_000_000`) or `'unix-seconds'` (`500_000_000 <= returnAt <= 0xffffffff`), matching Bitcoin consensus `nLockTime` rules.
- `validFrom` uses the same unit and MUST satisfy `validFrom < returnAt`.
- `scopes`: explicit non-empty capability labels (e.g., `['display', 'use-in-app']`); grants are time-bounded and scoped.
- `grantorSignature` creates a **proposal**; `granteeSignature` turns it into a **mutually agreed** descriptor.

### 4.2 Prepared `nLockTime` Return Transaction

To return the 1-sat asset automatically at maturity without requiring the grantee to come back online, the grantee signs a **Prepared Return Transaction** (`PreparedReturnTransaction`) at loan start:

1. **`lockTime`:** `tx.lockTime === descriptor.returnAt`.
2. **Non-final `nSequence`:** Input 0 MUST set `sequence < 0xffffffff` (canonically `0xfffffffe`). Under Bitcoin consensus, if all inputs have `sequence === 0xffffffff`, `nLockTime` is ignored and the transaction would be broadcastable early — validation rejects `0xffffffff` fail-closed.
3. **1-Sat FIFO Continuity:** Input 0 spends `loanOutpoint` (1 satoshi) and Output 0 pays exactly `1` satoshi to `returnLockingScriptHex`. Keeping both at index 0 guarantees ordinal FIFO continuity (`sum(in[0..0]) === sum(out[0..0]) === 0`).
4. **Miner Fee Strategy (`returnFeeMode`):**
   - `sighash-single-anyonecanpay` (`SIGHASH_SINGLE | SIGHASH_ANYONECANPAY | SIGHASH_FORKID`, `0xc3`, recommended): Grantee signs only `vin 0 -> vout 0`. At maturity, the grantor (without the grantee's key) calls `attachFeeToPreparedReturnTx` to append a fee input at `vin 1` and change output at `vout 1`, signs `vin 1`, and broadcasts. Vin 0's signature remains valid and 1-sat FIFO continuity is preserved.
   - `pre-funded-all` (`SIGHASH_ALL | SIGHASH_FORKID`, `0x41`): A dedicated fee pad input is already attached when preparing the return tx.
5. **Script & Maturity Verification:**
   - `validatePreparedReturnTx` checks descriptor binding, `lockTime`, `sequence < 0xffffffff`, exact outpoint and return script, and (when `loanSourceTx` is supplied) executes real secp256k1 script verification via `inputScriptValid` (`@bsv/sdk` `Spend`).
   - `isReturnTxMature` compares `chainTip.blockHeight >= lockTime` (block-height) or `chainTip.medianTimePastSec >= lockTime` (unix-seconds), failing closed when the matching tip field is absent.

### 4.3 Enforcement Modes (Honest Security Model)

Capabilities declare `enforcementMode` explicitly so wallets and UI never overclaim consensus guarantees:

| `enforcementMode` | Locking Script | Early Spend by Grantee Possible? | What the Prepared Return Tx Provides |
|---|---|---|---|
| `cooperative-return` | Plain P2PKH held by grantee | **Yes** (breach of loan terms) | Offline-free return at `returnAt` when grantee is honest + unforgeable cryptographic **breach proof** if grantee spends `loanOutpoint` early (conflicting txid + signed capability). |
| `multisig-refund` | 2-of-2 (grantor + grantee) | **No** (grantor refuses early co-sign) | Trust-minimized return: grantor obtains grantee's pre-signed `nLockTime` return tx *before* funding the 2-of-2 outpoint, then countersigns & broadcasts at maturity. |
| `covenant-enforced` | Script covenant / BRC-253 IPT countersign | **No** (enforced by script / issuer policy) | Consensus-enforced return rules at script level. |

### 4.4 Settled vs Proposal Lifecycle (`CapabilityLifecycleStatus`)

`evaluateCapabilityStatus` produces an explicit discriminated state:

- `proposal` (`settled: false, agreed: false`) — unsigned or grantor-only offer.
- `agreed-unfunded` (`settled: false, agreed: true`) — both parties signed, funding tx not yet anchored.
- `expired-unfunded` (`settled: false`) — proposal or unfunded agreement already past `returnAt`.
- `active-unconfirmed` (`settled: false, agreed: true`) — funding tx is a signed unconfirmed cheque inside window.
- `active-settled` (`settled: true, agreed: true`) — funding tx is `header-proven` inside window.
- `return-mature` (`agreed: true, returnTxReady`) — chain tip reached `returnAt`; prepared return tx is consensus-eligible.
- `returned` (`agreed: true, returnTxid`) — return transaction anchored (`settled: true` once `header-proven`).
- `breached` (`settled: false, agreed: true, competingTxid`) — competing spend detected before return.

---

## 5. Selective Reputation Evidence Bundles

Implemented in `src/wallet/evidenceBundle.ts`.

Reputation claims (for example: `completedLoans: 12`, `onTimeReturnRateBps: 10000`, `settledTradeCount: 47`) are built from verified receipt/handover/capability bundles without exposing raw transaction graphs or counterparties:

1. **Salted Per-Claim Commitments:** Each claim `(key, value, evidenceClass, sourceBundleHashes?)` gets a random 128-bit `saltHex` and commitment:

```text
commitmentHex = SHA-256("handcash-claim:v1\n" + key + "\n" + evidenceClass + "\n" + canonicalJson(value) + "\n" + canonicalJson(sourceBundleHashes ?? []) + "\n" + saltHex)
```

2. **Claims Root:** `claimsRoot = SHA-256(canonicalJson(sortedCommitments))` commits to the full set of claims.
3. **Signatures:** The subject signs the bundle payload (which includes `claimsRoot` and all opaque `commitments`, **not** plaintext values or salts). Optional third-party attesters (marketplace, counterparty, certifier) may countersign the exact same `bundleHash`.
4. **Selective Disclosure (`projectSelectiveReputationBundle`):** To share only a subset of claims (e.g., `['onTimeReturnRateBps']`), the holder exports a `SelectiveReputationBundle` containing all opaque `commitments` (preserving `claimsRoot` and all signatures) plus `disclosed` entries (values + salts) **only** for the selected keys. Undisclosed values remain hidden behind salted SHA-256 preimages.
5. **Anti-Inflation Rule (`evidenceClass`):** Every commitment tags its evidence class (`'settled' | 'unconfirmed' | 'proposal'`). Verifiers accepting `requireSettledOnly: true` reject bundles whose disclosed claims are backed only by proposals or unconfirmed cheques.

---

## 6. Scoped AI-Agent Evidence Views (BRC-261 Alignment)

Aligned with `docs/plans/02-agent-spending-brc-mcp.md`, AI agents operating over MCP (`brc261-mcp/1`) should inspect proofs and capability windows without receiving raw custody material or widening disclosure:

- `buildAgentReceiptView(bundle, scope)` — verifies the receipt, strips `beefB64`, `provenance.beefB64`, raw DER signatures, and (by default) `memo`, returning only verification verdicts, `bundleHash`, `settlementStatus`, `outpoints`, `satoshis`, and `readOnly: true`.
- `buildAgentHandoverView(bundle, scope)` — same least-information projection for asset handovers.
- `buildAgentReputationView(bundle, scope)` — verifies the selective reputation bundle, intersects disclosed claims with `scope.allowedReputationKeys`, optionally requires `evidenceClass === 'settled'`, strips every `saltHex` (so the agent cannot re-prove or forward raw commitment openings), and marks `readOnly: true`.
- `buildAgentCapabilityView(args, scope)` — exposes `capabilityId`, `assetOrigin`, `loanOutpoint`, `scopes`, `enforcementMode`, `status`, `validFrom`, `returnAt`, and `canBroadcastReturnNow` while stripping `rawTxHex` and key material.

Agent evidence views confer **zero** signing, spending, policy-loosening, or asset-transfer authority.

---

## 7. Standalone Modules & Integration Roadmap

### Implemented Now

- `src/wallet/evidenceBundle.ts` + `src/wallet/evidenceBundle.test.ts`
- `src/wallet/timedCapability.ts` + `src/wallet/timedCapability.test.ts`

### Future Integration Points (Deferred)

- **P2P Transport:** Exchange receipt, handover, and capability proposals over BRC-33 messagebox / draft BRC-246 direct sessions.
- **Wallet Wiring:** Populate `beefB64` / `provenance` from `signedSendLifecycle.ts` and `oneSatProvenance.ts` on explicit user export.
- **BRC-261 MCP Tools:** Expose `agent_verify_evidence` and `agent_capability_status` read-only MCP tools backed by the scoped views above.
- **Aeon UI:** Chart-first views for loan timelines, return readiness, and selective reputation sharing (`src/machines/` + `@aeon-ui/react`).
