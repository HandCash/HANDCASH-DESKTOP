# nChain Patent Pledge & Key-Derivation Compliance Audit

**Date:** 10 December 2026
**Scope:** `HANDCASH-DESKTOP` (TypeScript `src/` + `packages/wallet-engine/` and Rust `native-desktop/`) plus cross-repo implications for `HANDCASH-CLOUD` and `BRC-CLOUD`.
**Status:** Technical compliance and risk report — **not legal advice or patent clearance**. Verified public facts and exact codebase paths are separated from open questions requiring patent counsel.

---

## 1. Executive Summary

1. **nChain's Patent Pledge does NOT cover BRC-42, BRC-43, BRC-2, `US12348652B2`, or `US11349645B2`.** Archived copies of `https://nchain.com/legal/patent-pledge/` (captured 2023-06-01 and 2025-03-13 via Wayback Machine) enumerate **only three** applications for three specific TSC standards: Merkle Proof Standardized Format v0.5 (`GB2009798.6`), Paymail v0.1 (`US 16/384696`), and Direct Payment Protocol v1.0 (`GB2118959.2`). The pledge expressly excludes all other patents and all implied rights.
2. **nChain's live patent-pledge URL currently redirects away.** As of 2026-12-10, both `https://nchain.com/patent-pledge/` (linked from the live BSV TSC Paymail and Merkle Proof pages) and `https://nchain.com/legal/patent-pledge/` return `HTTP 301 -> https://nchain.com/`.
3. **Active, unpledged nChain key-derivation patents warrant immediate counsel review, especially the `US11349645B2` common-secret family.**
   - `US12348652B2` (granted 2025-07-01, expires 2042-05-29, nChain Licensing AG) claims **two-hash hierarchical derivation** (`target_index = H1(message)`, then `child = f(parent, H2(parent, target_index))`), which is technically distinct from single-level BRC-42 and from HandCash's fixed-index BIP-32 paths.
   - `US11349645B2` (granted 2022-05-31, expires 2037-02-16, reassigned to nChain Licensing AG in 2023, with continuations `US11936774B2`, `US12470369B2`, and pending `US20260031981A1`) claims computing a **common secret from two derived keys** (`V2C * P2S`), which maps closely onto **BRC-2 `deriveSymmetricKey`** (used across BRC-100 `encrypt`/`decrypt`/`createHmac` in both TS and Rust).
4. **Clean-room patent paradox (critical engineering finding):** BSVA's `ts-stack/PATENTS` non-assert covers only use of BSVA's `ts-stack` software or works derived from it (Apache-2.0 releases published after Nov 2026). HandCash's clean-room BRC-42 implementations in TS (`src/wallet/primitives/coinCrypto.ts` via `@noble/secp256k1`) and Rust (`native-desktop/crates/handcash-primitives/src/keys.rs` via `k256`) avoid Open BSV v6 copyright restrictions on non-BSV chains, **but because they are not derived from `@bsv/sdk`, they cannot invoke `ts-stack/PATENTS` while still executing BRC-42/BRC-2 math on BSV and non-BSV chains (BTC, LTC, BCH, DOGE, Arc USDC, Solana, cross-chain swaps).**
5. **Paymail risk in Desktop is minimal; risk sits in `HANDCASH-CLOUD`.** Desktop has no Paymail server and no Paymail payment client — only a single BSV-only legacy handle PKI probe (`GET https://cloud.handcash.io/api/bsvalias/id/{handle}@handcash.io`). `HANDCASH-CLOUD` runs a full `bsvalias 1.0` Paymail server (currently BSV-only).

---

## 2. Prior Licensing & Patent Context in This Repo

Reviewed baseline documents:

- `docs/bsva-apache-relicense.md`: On 11-12 Nov 2026, BSVA relicensed first-party `bsv-blockchain/ts-stack` code (`4760b26d`) from Open BSV v6 to Apache-2.0 and added `PATENTS` (`5226d0c7`). Desktop `package.json` now installs Apache-2.0 `@bsv/sdk@^4.2.2`, `@bsv/verifast@^0.3.11`, and `@bsv/webrtpay@^0.2.4`; `packages/wallet-engine` still carries the pre-2026 Wallet Toolbox v4 snapshot (`d215223a`, Open BSV v4 BSV-only).
- `docs/licensing-audit.md` & `docs/licensing-launch-blockers.md`: Gate **L2** was closed in source/local packaging (`df57bc65`, restored v4 license texts + SBOM/notice bundler, preserved in git history after `packages/wallet-engine/` removal from `master`), while **L1 (restrictive BSV-only exposure), L3 (signed release artifact inventory), L4 (shipped SBOM provenance), L5 (ownership/patents/legal review), and T1 (independent crypto/security audit) remain OPEN**. Prior remediation moved TS non-BSV crypto off `@bsv/sdk` to `@noble/secp256k1` (`src/wallet/primitives/coinCrypto.ts`), addressing Open BSV copyright boundaries without evaluating patent coverage of the underlying BRC-42 algorithm.
- `.alignity/insights/other-coin-crypto-boundary.md` & `.alignity/insights/restricted-code-replacement.md`: Mandate keeping non-BSV code off Open BSV v4/v6 packages and prohibiting any 'multicurrency is licence-clear' claim without counsel.

---

## 3. Verified Public Patent & Pledge Facts

### 3.1 Paymail Standard & US Patent Application No. 16/384,696

- **Official TSC Standard page** (`https://tsc.bsvblockchain.org/standards/paymail/`, inspected 2026-12-10):
  - Standard: `TS 2021.010` — Paymail Standard, Version `0.1` (2022 specification), published 12 July 2022, Copyright 2022 Bitcoin Association for BSV.
  - **IP Generation statement (verbatim):** Lists `US Patent Application No. 16/384,696 filed on 15 April 2019` plus 'International and other national filings claiming priority from, and covering the same invention(s) as 16/384,696.' States: *'The patent application(s) are currently owned by nChain. It is the intention of nChain to assign or licence the patent rights to the Bitcoin Association. Until such an event, nChain shall offer the patent rights under a patent pledge that is equivalent to pledge made in respect of the Merkle Proof Standardised Format specification. In the event that the patent rights are transferred to Bitcoin Association, Bitcoin Association will upheld the same pledge.'*
  - Links under *IP licences and dependencies* to `https://nchain.com/patent-pledge/`.
  - Copyright notice on the standard itself restricts reproduction/utilization outside 'the context of its implementation on BSV Blockchain'.
- **Unverified prosecution/assignment gap (flagged for counsel):** Anonymous automated lookups of `US 16/384,696` prosecution status and published claims were blocked by registry auth/anti-bot gates (USPTO ODP API returned `401 Unauthorized`; EPO OPS returned `403`; Google Patents search and Justia returned anti-bot gates). **Counsel must verify via USPTO Patent Center / Global Dossier:** (a) the publication number, claims, and current legal status (granted, pending, or abandoned) of `US 16/384,696` and its PCT/national family, and (b) whether any assignment or exclusive license to Bitcoin Association / BSVA was ever recorded.

### 3.2 Verbatim nChain Patent Pledge Terms (Archived 2023-06-01 & 2025-03-13)

Live URLs `https://nchain.com/patent-pledge/` and `https://nchain.com/legal/patent-pledge/` both returned `HTTP 301 -> https://nchain.com/` on 2026-12-10. The latest archived text retrieved from Wayback Machine (`2025-03-13`, `https://web.archive.org/web/20250313145036id_/https://nchain.com/legal/patent-pledge/`, identical in structure to `2023-06-01` except for a tightened BSV chain definition) establishes the following terms:

| Term | Verified Pledge Provision |
|---|---|
| **Grantor** | Personal pledge directly from nChain (including **nChain Licensing AG**) to 'you'. |
| **Core non-assert** | Pledges not to assert listed **Pledged Patent(s)** for making, using, selling, offering for sale, importing, or distributing any implementation **to the extent it conforms to a listed TSC Standard Specification**. |
| **BSV-only field-of-use** | **Strictly BSV-only:** extends *'only... to implementations for use on the Bitcoin SV blockchains'*, defined by block #556767 (`000000000000000001d956714215d96ffc00e0afda4cd0a96c96f8d802b1662b`) and (in the 2025-03-13 text) *'the longest persistent chain of blocks accepted by the Bitcoin SV Node Software... made available by a repository designated by Bitcoin Association'*, plus corresponding testnets. |
| **Defensive termination** | Void for a given TSC Standard Specification if you file, maintain, or voluntarily participate in a patent infringement lawsuit against an implementation of that specification. |
| **Reciprocity & retroactive withdrawal** | Implementing a pledged TSC Standard Specification requires an irrevocable reciprocal non-assert on your own patents reading on that spec. Failure entitles nChain to **withdraw the pledge retroactively** (*'as though this pledge was never provided to you in the first instance'*). |
| **Transfer covenant** | Any purchaser/transferee of a Pledged Patent must agree in writing to abide by the pledge and bind subsequent transferees. |
| **Strict enumeration & versions** | **Only** the patents/applications listed in the table are pledged; does **not** extend to referenced patents or implied rights. Applies only to the identified version of each TSC Standard Specification; new versions are separately considered. nChain reserves discretion to amend the list via written notice on the webpage. |

**Exhaustive Pledged Patents Table (2023-06-01 and 2025-03-13 captures — unchanged):**

| TSC Standard Specification | Version | Pledged Patent / Application |
|---|---|---|
| Merkle Proof Standardized Format | `0.5` | `GB2009798.6` |
| Paymail | `0.1` | `US 16/384696` |
| Direct Payment Protocol (DPP) | `1.0` | `GB2118959.2` |

**Result:** **Zero** key-derivation patents or BRC specifications (BRC-42, BRC-43, BRC-2, BRC-29, BRC-100) are listed in nChain's Patent Pledge.

### 3.3 `US12348652B2` — Key Derivation Method (nChain Licensing AG)

Verified directly from Google Patents (`https://patents.google.com/patent/US12348652B2/en`):

- **Bibliographic & status:** Application `US18/034,340` (US National Stage of `PCT/EP2021/078601`, filed `2021-10-15`), priority `GB2017904.0` (`2020-11-13`), granted **`2025-07-01`**, status **Active**, anticipated expiration **`2042-05-29`**. Inventors: Chloe Tartan, Michaella Pettit, Alessio Pagani, Wei Zhang. Assignee: **Nchain Licensing AG**.
- **Independent claims (Claims 1, 19, 20 — method, computer equipment, non-transitory storage media):** All three recite deriving keys of a **hierarchical key structure** (master level + one or more child levels, each child linked to a parent of a preceding level) by:
  1. **Generating a target index** of a target child key based on a **first result** of inputting at least a **target message** to a **first hash function**; and
  2. **Deriving the target child key** based on (a) a parent key of a preceding level and (b) a **second result** of inputting at least (i) the parent key and (ii) the target index to a **second hash function** (dependent Claim 4 adds parent chain code; Claim 5 specifies HMAC).
- **Technical assessment vs. HandCash code:**
  - Standard **BRC-42** computes `tweak = HMAC-SHA256(ECDH(priv, pub), invoice)` and adds `tweak` to the root scalar/point in a single step — it does **not** run a first hash function over a message to produce a child index and then feed `(parent_key, target_index)` into a second hash function across hierarchical levels.
  - HandCash's **BIP-32** paths (`m/0'/account'`, `m/265'/236'/account'/role'/index'`, legacy `m/44'/236'/...`) use fixed integer constants and sequential counters, not message-hashed target indices (standard BIP-32/39/44 is cited prior art on the face of `US12348652B2`).
  - **Caveat for counsel:** Multi-step derivations where a BRC-42 child is fed into a second hash/derivation (e.g. Solana's `HMAC-SHA512(domain, BRC42_child)` or legacy `brc-42` account derivation followed by child BRC-42 derivation) should still be cleared against claim construction of 'hierarchical key structure' and 'target index'.

### 3.4 `US11349645B2` & Active Common-Secret Family (nChain Licensing AG)

Verified directly from Google Patents (`https://patents.google.com/patent/US11349645B2/en` and `US20260031981A1`):

- **Bibliographic & status:** Application `US16/872,125` (filed `2020-05-11`), priority `GB1603117.1` (**`2016-02-23`**), granted **`2022-05-31`**, status **Active**, anticipated expiration **`2037-02-16`**. Inventors: Craig Steven Wright, Stephane Savanah. Original assignee: Nchain Holdings Ltd; **reassigned `2023-03-08` to Nchain Licensing AG**.
- **Active US continuation family (same 2016-02-23 priority):**
  - `US11349645B2` (granted 2022-05-31, Active)
  - `US11936774B2` (App `US17/827,276`, filed 2022-05-27, granted)
  - `US12470369B2` (App `US18/424,854`, filed 2024-01-28, granted)
  - `US20260031981A1` (App `US19/343,628`, filed 2025-09-29, published 2026-01-29, **Pending** — claims a system where `V2C * P2S` common secret is paired with signing a time-dependent message `M` with `V2C`)
- **Independent claims of `US11349645B2` (Claims 1, 26, 45):**
  - **Claim 1 (method)** and **Claim 26 (system):** First node (`C`) has master pair `(V1C, P1C)`; second node (`S`) has master pair `(V1S, P1S)`. Method comprises: (a) determining first-node second private key `V2C` from `V1C` and a **deterministic key `DK`** common to both nodes (Claim 2: based on a message `M`; Claim 14: scalar addition `V2C = V1C + DK`); (b) determining second-node second public key `P2S` from `P1S` and `DK`; and (c) **determining a common secret `CS` based on `V2C` and `P2S`** (matching `V2S` and `P2C` at the second node).
  - **Claim 45:** System for symmetric-key encrypted communication between the two nodes using the derived key.
- **Direct technical overlap with BRC-42 / BRC-2:**
  - BRC-42's published spec (`bsv-blockchain/BRCs/key-derivation/0042.md` line 155) explicitly credits Craig Wright's 'offline-addressing' post (the same 'Type-42' lineage). Neither BRC-42 nor BRC-43 contains any patent pledge; `bsv-blockchain/BRCs` uses Apache-2.0, whose section 3 patent grant applies only to *Contributors* to that repository (BRC-42 is authored by Ty Everett / Project Babbage, not nChain Licensing AG).
  - **BRC-2 symmetric key derivation** (`KeyDeriver::derive_symmetric_key` in Rust `keys.rs:963-975`, `brc2SymmetricKey` in `src/contracts/bkdsReference.ts:89-105`, and `@bsv/sdk` `KeyDeriver.deriveSymmetricKey`) literally computes `V2C = V1C + tweak`, `P2S = P1S + tweak * G`, and `CS = V2C * P2S` (using the x-coordinate as the AES-256-GCM symmetric key). Whether `tweak = HMAC-SHA256(V1C * P1S, invoice)` satisfies 'deterministic key (DK) common with the first and second nodes' and whether `US11349645B2` or its continuations read on BRC-42 asymmetric-only derivation (without step (c)) are **high-priority questions for patent counsel**.

### 3.5 Comparison: nChain Patent Pledge vs. BSVA `ts-stack/PATENTS`

Verbatim `bsv-blockchain/ts-stack/main/PATENTS` (fetched 2026-12-10):
> *THE FOREGOING LICENSE APPLIES SOLELY TO COPYRIGHT IN THE SOFTWARE INDICATED, AS BSV ASSOCIATION (THE 'LICENSOR') HOLDS NO PATENT RIGHTS. THE LICENSOR SHALL NOT, AND SHALL PROCURE ANY ENTITY LICENSING INTELLECTUAL PROPERTY TO THE LICENSOR SHALL NOT, ASSERT ANY PATENT RIGHTS AGAINST YOU IN CONNECTION WITH YOUR USE OF THE SOFTWARE OR ANY WORK DERIVED FROM IT.*

| Dimension | nChain Patent Pledge (Archived 2025-03-13) | BSVA `ts-stack/PATENTS` (Nov 2026) |
|---|---|---|
| **Promisor** | Direct personal pledge from **nChain / nChain Licensing AG** | **BSV Association** (holds **no patents itself**; commits to procure non-assertion from its IP licensors) |
| **Subject matter** | Only 3 enumerated applications (`GB2009798.6`, `US 16/384696`, `GB2118959.2`) for 3 TSC specs | Any patent held by BSVA's IP licensors, **only** in connection with use of `ts-stack` software or works derived from it |
| **Covers BRC-42 / `US11349645B2` / `US12348652B2`?** | **No** (expressly excluded) | **Arguably yes only for `ts-stack` Apache-2.0 software/derivatives**, contingent on nChain Licensing AG currently being an IP licensor to BSVA and enforceability of BSVA's procurement promise |
| **Chain / field-of-use limit** | **BSV-only** (explicit block #556767 + BSV Node Software definition) | **No chain or field-of-use limit** in `PATENTS` or Apache-2.0 (note: pre-2026 Open BSV v4/v6 snapshots retain BSV-only terms) |
| **Covers clean-room Rust (`k256`) or `@noble/secp256k1`?** | Only if conforming to the 3 pledged TSC specs on BSV | **No** — clean-room implementations are not 'the software or any work derived from it' |
| **Reciprocity / withdrawal** | Mandatory reciprocal non-assert + **retroactive withdrawal** + unilateral list amendment; live URL now 301-redirects | Standard Apache-2.0 section 3 defensive patent retaliation; no retroactive withdrawal clause in `PATENTS` |

---

## 4. Codebase Audit: `HANDCASH-DESKTOP` & Sibling Cloud Repos

### 4.1 Paymail Usage Inventory

| Repo / Layer | Path | What It Does | Chain Scope | Pledge / Patent Posture |
|---|---|---|---|---|
| **Desktop (TS)** | `src/wallet/import/handcashHandle.ts:25,62` | Legacy HandCash share import only: `GET https://cloud.handcash.io/api/bsvalias/id/{handle}@handcash.io` (read-only PKI pubkey lookup) | **BSV-only** | Minimal client read of HandCash's own PKI endpoint; no payment-destination / P2P-tx flow |
| **Desktop (Rust)** | `native-desktop/crates/handcash-app/src/legacy_import.rs:777,844-865` | 1:1 Rust port of the same legacy handle PKI probe | **BSV-only** | Same minimal read-only probe |
| **Desktop (TS & Rust)** | `src/wallet/handleResolve.ts:92,183,230`, `native-desktop/crates/handcash-app/src/handle_market_native.rs:332`, `src/wallet/logPrivacy.ts:29,105`, `native-desktop/src/log_privacy.rs:45,341-405` | Parses `handle@domain` grammar and routes to **BRC-169 `/.well-known/metanet-handles/resolve`**; scrubs paymail-shaped strings from logs; UI placeholder strings only | BSV / handle resolution (not `bsvalias`) | **Not Paymail protocol** (no `/.well-known/bsvalias` discovery or Paymail capabilities) |
| **Desktop (TS & Rust)** | `src/wallet/messageboxPeerAuth.ts`, `native-desktop/src/brc100_server.rs:981-1255` | `/.well-known/auth` (BRC-104) and `/.well-known/brc-wallet` (BRC-185 local bridge) | Wallet local/peer auth | **Not Paymail** |
| **`HANDCASH-CLOUD`** | `../HANDCASH-CLOUD/src/routes/paymail/paymail.js`, `src/controllers/paymail/paymailController.ts`, `src/domain/useCases/paymail/*` | **Full Paymail server** serving `/.well-known/bsvalias` (`bsvalias: '1.0'`) + `pki`, `paymentDestination`, `verifypubkey`, `public-profile`, `receive-transaction`, `p2p-payment-destination`, `receive-beef` | **BSV-only** (uses `bsv2`; zero non-BSV refs found) | **Primary Paymail exposure.** Version mismatch (`bsvalias 1.0` + `receive-beef` vs. pledged `Paymail 0.1`), plus live `nchain.com/patent-pledge/` 301 redirect. Must stay strictly BSV-only. |
| **`BRC-CLOUD`** | `../BRC-CLOUD/src/handles.mjs`, `crates/brc-server/src/routes.rs:65-68`, `src/worker.js:105` | Serves BRC-169 `/.well-known/metanet-handles/{resolve,search}` and `/.well-known/auth`; parses paymail-shaped query strings only | Handle resolution | **Not a Paymail server** |

### 4.2 BRC-42 / BRC-43 / BRC-2 Key-Derivation Inventory

All three implementations execute the **exact same BRC-42 math** (`shared = ECDH(root, counterparty)`, `tweak = HMAC-SHA256(compressed(shared), invoice) mod n`, `child_priv = root + tweak mod n`, `child_pub = cp_pub + tweak * G`) and **BRC-43 invoice format** (`{level}-{protocol}-{keyId}`). The TS SDK and Rust crate also execute **BRC-2 `deriveSymmetricKey`** (`CS = derived_priv * derived_pub = V2C * P2S`, x-coordinate as AES-256-GCM key).

| Implementation | Source & License | Chains & Protocols Used | Exact Code Paths | Patent / Non-Assert Posture |
|---|---|---|---|---|
| **1. `@bsv/sdk` `KeyDeriver` / `CachedKeyDeriver` / `PrivateKey.deriveChild`** | Third-party npm (historical audit baseline `@bsv/sdk@^2.8.11` = **Open BSV v6**; upgraded to Apache-2.0 `@bsv/sdk@^4.2.2` on 2026-12-10; TS `src/` and `packages/wallet-engine/` subsequently removed from `master` in favor of pure-Rust `native-desktop/`) | **BSV-only**: BRC-100 wallet crypto, BRC-29 payment outputs (`[2, '3241645161d8']`), rotating BSV receive addresses (`[2, 'bsv receive address']`), legacy `brc-42` multi-account (`[2, 'account']`), BNT/IPT, BAP, handle forwarding, device peer auth, calls, direct sessions | `packages/wallet-engine/src/{SetupClient,SetupWallet,WalletAuthenticationManager,signer/*,utility/ScriptTemplateBRC29}.ts`; `src/wallet/{brc29Keys,bsvReceiveAddress,vaultMaster,handleForwarding,bapRecords,bnt/keys,bnt/iptTransport,devicePeerAuth}.ts`; `src/contracts/bkdsReference.ts` | Historical baseline lacked `ts-stack/PATENTS` under `@bsv/sdk@2.8.11` and pre-2026 `packages/wallet-engine` v4; upgrading to `@bsv/sdk@4.2.2` added `ts-stack/PATENTS` for SDK-derived TS paths (see Section 7, M3). Clean-room Rust `native-desktop/` still does not inherit `ts-stack/PATENTS`. |
| **2. Clean-room TS (`@noble/secp256k1`)** | HandCash-authored using MIT `@noble/secp256k1` + `@noble/hashes` (zero `@bsv/sdk` runtime dependency) | **ALL non-BSV chains & cross-chain swaps**: BTC (`[2, 'btc coin']`, `[2, 'btc coin payment']`), LTC (`[2, 'wltc reserve']`, `[2, 'ltc coin payment']`), BCH (`[2, 'bch coin']`, `[2, 'bch coin payment']`), DOGE (`[2, 'doge coin']`, `[2, 'doge coin payment']`), Arc USDC (`[2, 'arc usd']`), Solana (`[2, 'solana']` -> HMAC-SHA512 Ed25519), cross-chain HTLC swaps (`[2, 'swap order']`, `[2, 'swap settle']`, `[2, 'swap secret']`) | `src/wallet/primitives/coinCrypto.ts:43-73`; `src/wallet/coins/coinWallet.ts:55-58,314,374,696`; `src/wallet/{btc/btcWallet,ltc/ltcWallet,bch/bchWallet,doge/dogeWallet}.ts`; `src/wallet/arcUsdc/arcUsdWallet.ts:4,115`; `src/wallet/solana/keys.ts:5,27`; `src/wallet/swap/{offer,settle}.ts` | **No nChain pledge AND no `ts-stack/PATENTS` coverage** (clean-room, not derived from `@bsv/sdk`). Does not implement BRC-2 `V2C * P2S`, but does perform BRC-42 counterparty public/private derivation (`btc/ltc/bch/doge coin payment`, `swap settle`) on non-BSV chains. |
| **3. Clean-room Rust (`k256`)** | HandCash-authored pure Rust (`Apache-2.0`), zero BSVA code | **BOTH BSV and ALL non-BSV chains** in primary `handcash-aeon` desktop app: full BRC-42/43 `KeyDeriver` + **BRC-2 `derive_symmetric_key` (`V2C * P2S`)** across BSV (BRC-100, BRC-29, BSV receive addresses, legacy `brc-42` accounts, market, dev keys, device peer) and non-BSV (BTC, LTC, BCH, DOGE, Arc USDC, Solana, cross-chain HTLC swaps) | `native-desktop/crates/handcash-primitives/src/keys.rs:34-52,857-1070`; `native-desktop/crates/handcash-app/src/{multicoin,coin_wallet,arc_usd,solana,swap_service,swap_settle,market_native,dev_keys,device_peer}.rs`; `native-desktop/crates/handcash-engine/src/background.rs` | **Highest patent-coverage gap:** executes both BRC-42 **and** BRC-2 `V2C * P2S` (`US11349645B2` Claim 1 overlap) on BSV and non-BSV chains, with **neither** nChain pledge coverage **nor** `ts-stack/PATENTS` coverage (clean-room Rust is not derived from `ts-stack`). |
| **4. `BRC-CLOUD` (sibling repo)** | Uses `@bsv/sdk` `KeyDeriver` | BSV market/IPT/BRC-29 **plus cross-chain swap offers** (`[2, 'swap order']`) | `../BRC-CLOUD/src/{marketOverlayProtocol,swapOffers,iptnft,listingAdvert,brc29,commerceHarness}.js` | Verify installed `@bsv/sdk` is Apache-2.0 (`>= 4.1.0`) to carry `ts-stack/PATENTS`; `swapOffers.js` verifies cross-chain swap signatures. |

**Non-BRC-42 BIP-32 paths (lower-risk baseline):** BRC-157 vault accounts (`m/0'/n'`, `src/wallet/vaultMaster.ts:86-102`, `keys.rs:536-548`), BRC-264/265 unexposed bill roots (`m/265'/236'/account'/role'/index'`, `keys.rs:648-735`), and legacy import paths (`m/44'/236'/...`) use standard integer-indexed BIP-32 (2012 prior art) — **not** BRC-42 and **not** message-hashed indices (`US12348652B2`).

---

## 5. Items Requiring Patent Counsel Review

Engineering cannot resolve these legal questions; counsel should evaluate them in priority order:

1. **`US11349645B2` family (`US11936774B2`, `US12470369B2`, pending `US20260031981A1`) vs. BRC-2 & BRC-42:**
   - Does BRC-2 `deriveSymmetricKey` (`V2C * P2S` using `tweak = HMAC-SHA256(V1C * P1S, invoice)`) infringe Claim 1, 26, or 45 of `US11349645B2` (or claims of `US11936774B2` / `US12470369B2`)?
   - Do any claims of `US11936774B2` or `US12470369B2` (whose full claim sets were behind Google Patents rate-limits during this audit) cover asymmetric-only BRC-42 key derivation (without computing a second-level common secret `V2C * P2S`), or non-BSV payment derivation?
   - What is the prior-art invalidity landscape (e.g., pre-Feb-2016 BIP-32, stealth addresses / CryptoNote / BIP-47 reusable payment codes, MQV / ECDH key-tweaking)?
2. **Enforceability & scope of BSVA `ts-stack/PATENTS` non-assert:**
   - Is nChain Licensing AG currently an entity 'licensing intellectual property to [BSVA]' whose patents (`US11349645B2` family, `US12348652B2`) are bound by BSVA's procurement covenant in `ts-stack/PATENTS`?
   - Can a downstream user enforce BSVA's procurement clause directly against nChain Licensing AG as a defense, or only via BSVA?
   - Does clean-room Rust (`handcash-primitives`) lose all protection under `ts-stack/PATENTS`, and is a direct written non-assert / license from nChain Licensing AG or BSVA needed for independent BRC-100/BRC-42 implementations?
3. **`US 16/384,696` (Paymail) status & vanished pledge page:**
   - Pull the USPTO Patent Center / Global Dossier file wrapper for `US 16/384,696` and its international family: did it grant, is it pending, or was it abandoned? Was it ever assigned or licensed to Bitcoin Association / BSVA?
   - What is the legal effect of `nchain.com/legal/patent-pledge/` now 301-redirecting to `nchain.com/` on ongoing reliance by `HANDCASH-CLOUD` (serving `bsvalias 1.0` + `receive-beef` vs. pledged `Paymail 0.1`), and does `HANDCASH-CLOUD` trigger the pledge's mandatory reciprocity / retroactive-withdrawal terms?
4. **`US12348652B2` claim construction:**
   - Confirm non-infringement for single-step BRC-42 and standard integer-index BIP-32, and review chained derivations (`brc-42` vault account -> child key; BRC-42 -> Solana Ed25519 `HMAC-SHA512`).

---

## 6. Concrete Engineering Mitigations

These mitigations reduce patent surface area independently of legal outcomes while preserving backwards-compatible recovery of existing funds:

### M1. Isolate Non-BSV Chains onto Standard Pre-2016 BIP-32/44/84 & SLIP-0010 (Zero BRC-42 on Non-BSV)
- **Target files:** `src/wallet/primitives/coinCrypto.ts`, `src/wallet/coins/coinWallet.ts`, `src/wallet/{btc,ltc,bch,doge,arcUsdc,solana}/*`, `src/wallet/swap/{offer,settle}.ts`, and Rust counterparts `native-desktop/crates/handcash-app/src/{multicoin,coin_wallet,arc_usd,solana,swap_service,swap_settle}.rs`.
- **Design:**
  - For new wallets/accounts (and opt-in sweep migration for existing non-BSV wallets), derive native addresses from the BIP-39 master seed using standard integer-indexed BIP-32/44/84/SLIP-0010 paths: BTC `m/84'/0'/acct'/0/i`, LTC `m/84'/2'/acct'/0/i`, BCH `m/44'/145'/acct'/0/i`, DOGE `m/44'/3'/acct'/0/i`, Arc USDC/EVM `m/44'/60'/acct'/0/0`, Solana `m/44'/501'/acct'/0'` (SLIP-0010 Ed25519). This also improves interoperability with standard multi-coin wallets and aligns with BIP-32 prior art cited in `US12348652B2`.
  - Keep legacy BRC-42 non-BSV keys (`wltc reserve`, `btc/bch/doge coin`, `arc usd`, `solana`) strictly in a **read-only recovery/sweep path** so existing users never lose custody.
  - For cross-chain `coin-payment` (`[2, '* coin payment']`) and cross-chain HTLC `swap settle` v2 counterparty derivation: replace sender-side BRC-42 child derivation with a fresh receiver-supplied BIP-32/44 public key/address exchanged over the existing BRC-33 messagebox handshake.

### M2. Eliminate Unnecessary BRC-2 (`V2C * P2S`) in HandCash-Controlled Internal Protocols
- **Target files:** `native-desktop/crates/handcash-primitives/src/keys.rs:963-1070`, `native-desktop/crates/handcash-app/src/{device_peer,native_services}.rs`, and TS peer/handover sealing (`src/wallet/deviceKeyBackup.ts`, `src/wallet/deviceTransfer/vaultTransfer.ts`, `src/wallet/accountHandover.ts`).
- **Design:** Where HandCash controls both endpoints (vault sync, device handover, internal peer messaging, swap-settle sealed payloads), use standard ephemeral-static **X25519 + HKDF-SHA256 + AES-256-GCM / ChaCha20-Poly1305** (RFC 7748 / RFC 5869 — standard single-DH ECIES without derived-key-times-derived-key `V2C * P2S`). Restrict BRC-2 `derive_symmetric_key` strictly to external BRC-100 app calls (`encrypt`/`decrypt`/`createHmac`) where protocol compatibility requires it.

### M3. Upgrade TS `@bsv/*` Packages to Apache-2.0 Releases & Resolve the Rust Clean-Room Gap
- **Target files:** `package.json`, `package-lock.json`, `packages/wallet-engine/`, and `../BRC-CLOUD/package.json`.
- **Action:** Upgrade `@bsv/sdk` (`2.8.11 -> 4.2.0`), `@bsv/webrtpay` (`0.2.1 -> 0.2.4`), and `@bsv/verifast` (`0.3.6 -> 0.3.10`) in Desktop (and verify `BRC-CLOUD` uses Apache-2.0 `@bsv/sdk >= 4.1.0`) so TS BSV code runs under Apache-2.0 + `ts-stack/PATENTS`.
- **Strategic decision before retiring TS:** Do not assume clean-room Rust (`handcash-primitives`) inherits `ts-stack/PATENTS`. Either obtain counsel clearance / written non-assert covering independent Rust BRC-42/BRC-2 implementations, or consult counsel on whether any BSVA-published Rust SDK carrying `PATENTS` should be evaluated.

### M4. Keep Desktop Paymail-Free & Fence `HANDCASH-CLOUD` Paymail to BSV-Only
- **Desktop:** Replace the single legacy handle PKI lookup (`GET https://cloud.handcash.io/api/bsvalias/id/{handle}@handcash.io` in `src/wallet/import/handcashHandle.ts:25` and `native-desktop/crates/handcash-app/src/legacy_import.rs:777`) with a non-Paymail HandCash/BRC-169 ownership verification endpoint once legacy import migration allows, leaving Desktop with zero Paymail protocol traffic.
- **`HANDCASH-CLOUD`:** Preserve the strict BSV-only boundary on `routes/paymail/paymail.js` (never serve non-BSV addresses/chains over `/.well-known/bsvalias` or `/api/bsvalias/*`), archive the 2023/2025 Wayback snapshots of `nchain.com/legal/patent-pledge/` and `tsc.bsvblockchain.org/standards/paymail/` in legal records, and review `bsvalias 1.0` + `receive-beef` coverage with counsel.

---

## 7. Implemented Engineering Mitigations (2026-12-10)

- **M1 (Standard BIP-32/44/84 + SLIP-0010 + 2013/2014 Ephemeral Stealth on Non-BSV):**
  - Added `native-desktop/crates/handcash-primitives/src/standard_hd.rs` (BIP-84 BTC/LTC, BIP-44 BCH/DOGE/Arc USDC, SLIP-0010 Ed25519 Solana, and 2013/2014 Ephemeral Stealth `StealthKeyPair`/`StealthMetaAddress`/`derive_stealth_output`/`recover_stealth_private_key`, verified against official BIP-84 and SLIP-0010 vectors).
  - Switched `multicoin.rs` and `solana.rs` default derivations to standard BIP-44/84 & SLIP-0010 while retaining `derive_legacy_brc42_coin_*` and `legacy_brc42_solana_keypair_from_root` strictly for read-only recovery/sweeping.
  - Added `build_and_sign_sweep_coin_tx` (`coin_tx.rs`) and `inspect_legacy_brc42_coin_balance_async` / `sweep_legacy_brc42_coin_async` + Ephemeral Stealth `ephemeralPub` inbox recovery (`coin_wallet.rs`).
  - Switched self-derived `swap_settle_key`, `swap_secret`, and v2 maker/taker `settle_key_of` / `maker_settle_pub_for` (`swap_settle.rs` and TS `src/wallet/swap/settle.ts`) from BRC-42 to standard RFC 5869 HKDF-SHA-256 and single-DH secp256k1 ECDH + HKDF stealth (`standard_hd::derive_dh_stealth_*`).
  - Added wire-identical TS `src/wallet/primitives/standardHd.ts` (pure MIT `@noble/secp256k1` + `@noble/hashes`, zero `@bsv/sdk`) and migrated TS non-BSV wallets (`src/wallet/coins/coinWallet.ts`, `src/wallet/arcUsdc/arcUsdWallet.ts`, `src/wallet/solana/keys.ts`) onto standard BIP-44/84, SLIP-0010 Ed25519, and 2013/2014 Ephemeral Stealth (`ephemeralPub`), preserving read-only legacy BRC-42 helpers (`legacyCoinKey`, `legacyBrc42ArcUsdCoinKey`, `legacyBrc42SolanaKeypairFromRoot`) strictly for pre-migration sweeping.
- **M2 (RFC 7748 X25519 + RFC 5869 HKDF-SHA-256 in HandCash-Controlled Internal Protocols):**
  - Added `native-desktop/crates/handcash-primitives/src/x25519_seal.rs` (`HCX1` X25519 + HKDF-SHA-256 + AES-256-GCM and `HDP2` HKDF-HMAC/AES-256-GCM, verified against official RFC 7748 vectors and `ring::agreement::X25519`).
  - Migrated LAN device-peer auth & sealing (`device_peer.rs` and TS `src/wallet/devicePeerAuth.ts`) to `HDP2` with legacy BRC-2 read fallback.
  - Migrated BRC-249 self-handover (`native_services.rs`) and BRC-246 v2 `vault-link` signaling (`p2p_chat_calls.rs`) to `HCX1` X25519 + HKDF-SHA-256 with legacy BRC-78 read fallback.
  - Migrated E2EE call media key derivation (`p2p_chat_calls.rs::derive_call_media_key` and TS `src/wallet/calls/mediaKeys.ts`), TS call recordings (`src/wallet/calls/recordingCrypto.ts`), TS encrypted notes (`src/wallet/notes/noteCrypto.ts`), and Rust subject-generated certificate field key fallback (`brc100_native.rs::proveCertificate`) from BRC-2 `create_hmac`/`createHmac` to standard single-DH ECDH / RFC 5869 HKDF-SHA-256 (with read-only legacy decrypt fallback on TS recordings/notes).
- **M3 (Apache-2.0 `@bsv/*` Packages + `ts-stack/PATENTS`):**
  - Upgraded `package.json` and `packages/wallet-engine/package.json` to `@bsv/sdk@^4.2.2` (`Apache-2.0`, includes `PATENTS`), `@bsv/verifast@^0.3.11` (`Apache-2.0`), and `@bsv/webrtpay@^0.2.4` (`Apache-2.0`); `npx tsc --noEmit` and vitest suites pass.
