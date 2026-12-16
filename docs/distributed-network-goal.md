# HandCash Distributed Network Goal

HandCash is building a self-custodial Bitcoin wallet inside an open BRC ecosystem where **HandCash's hosted services are replaceable providers, never single-host gatekeepers**.

Our infrastructure exists to make the wallet fast, reliable, and effortless out of the box—not to lock in users, gatekeep developers, or decide who owns what. Every custody boundary stays on the user's device, and every network role is defined by an open interface that anyone else can run, mirror, or replace.

See the visual overview in [`docs/assets/distributed-network-infographic-x.svg`](assets/distributed-network-infographic-x.svg).

---

## 1. The Core Goal

Traditional consumer wallets trade self-custody for convenience by putting keys, history, identity, messaging, and app APIs behind one company's backend. When that host goes down, changes terms, or locks out a competitor, users and developers have nowhere to go.

HandCash's goal is the opposite: **consumer-grade usability on top of an open, distributed network with credible exit at every layer.**

We separate network roles using a three-part **Trust Boundary Model** (see [`docs/wallet-p2p-messagebox.md`](wallet-p2p-messagebox.md)):

- **Custody (Spend Authority):** Local keys and on-chain outputs (`P2PKH` BSV, `1sat` collectable tips, BNT/IPT assets). Private keys stay sealed on device and every spend signs locally; no server can seize, freeze, or forge assets.
- **Blind Relay (Encrypted Transit):** End-to-end encrypted store-and-forward and backup transit with zero custody. Relays carry encrypted payloads addressed to an identity key without reading them or deciding what they mean.
- **Open Indexer (Open Cache & SPV):** Handle resolvers, block-header relays, overlays, content mirrors, and SPV indexers help discover or cache data. Wallets verify proofs locally (fail-closed); open indexers never authorize spends or override cryptographic proof.

**Your wallet works across all your devices — with or without us.** Users can verify and spend their funds, recover history into another BRC-100 wallet, talk to peers over another messagebox, and connect to apps with no vendor lock-in.

---

## 2. Separation of Layers

Each layer has one job, an explicit boundary (see `src/wallet/layers.ts`), and an open protocol at its edges:

| Layer | Open Standards | Role & Boundary | Status in Repo |
|---|---|---|---|
| **On-device custody & signing** | BRC-100, BRC-42/43, BRC-52, BRC-73, BRC-157/208, draft BRC-249 | Keys stay in the on-device vault; local Toolbox state (`localState`) is the spend authority; apps request scoped capabilities over the local BRC-100 bridge; multi-device accounts move cooperatively device-to-device without a server lease. | Shipped (TS + Rust parity in progress) |
| **P2P remittance & messaging** | BRC-29, BRC-33, BRC-62/95, BRC-78, BRC-150, BRC-169, draft BRC-246 | Peer payments use BRC-29 + Atomic BEEF; items carry offline BRC-150 v2 provenance; sealed messages and payment notices route to the peer's resolved BRC-33 `messagebox` URL (upgrading to direct WebRTC when online). Blind relay, zero custody. | Shipped (direct outbound WebRTPay & Rust WebRTC planned) |
| **Encrypted backup & recovery** | BRC-38, BRC-39, BRC-140, BRC-154 | Canonical BRC-38 history sealed in Argon2id/AES-GCM BRC-39 (`WDAT`) restores and spends in any independent Toolbox wallet. Pluggable BRC-154 share holders split 2-of-3 BRC-140 recovery shares with no single custodian. | BRC-38/39 shipped & exit-tested; BRC-154 enclave recovery in design |
| **Open overlay discovery** | BRC-22, BRC-24, BRC-48 | Overlays index and serve market offers (`BRC-48` PushDrop) and settlement de-listings (`BRC-22`) alongside `BRC-24` lookup services. Overlays publish catalogs; wallets verify proofs and settle directly on chain. | Market BRC-22/48 shipped; broader federated overlays evolving |
| **Content-addressed storage** | BRC-26 (UHRP), BRC-248 | Bytes are addressed by cryptographic hash rather than a single server URL—shipped for self-published profile photos (`profilePhoto`) and aligned with hash-committed market proofs (`provenanceHash`) so media and proofs stay verifiable from any mirror. | Profile photo UHRP shipped; UHRP proof hosting aligned with market protocol |
| **Open connect & federated SPV** | BRC-100, BRC-62/74, E2EE pairing relays & SPV indexers | Vendor-neutral wallet discovery, self-hostable E2EE QR/deep-link pairing relays, and app-scoped SSO (no cross-site tracking); multi-provider PoW header verification evolving into federated header-only SPV indexers (`/.well-known/brc-indexer.json`). | Local BRC-100 & multi-provider PoW headers shipped; open relay/SSO & federated SPV in `docs/archive/plans/` |

### How the boundaries reinforce each other

1. **Custody and signing stay inside the wallet (`BRC-100`, `BRC-42`, `BRC-52`).**
   Vault keys are generated and sealed locally (`BRC-157` / `BRC-75` / `BRC-140`, with `BRC-208` sub-accounts). Per `BRC-42/43`, the wallet never locks spendable funds to its raw identity key; every payment uses derived child keys and every external app connects over open `BRC-100` (`127.0.0.1:3321` / `:2121`) with explicit per-origin permissions and optional `BRC-73` spending limits. Identity attestations—including self-published issuer profiles (`docs/public-identities.md`, `BRC-248`) and handle certificates (`BRC-169`)—use standard `BRC-52` certificates verified locally. Multi-device vaults share accounts via cooperative holding (draft `BRC-249` over `BRC-246` vault links and `BRC-38` delta handover), not server-side custody.

2. **P2P remittance and optional store-and-forward messaging carry no custody (`BRC-29`, `BRC-33`, `BRC-150`).**
   Value moves on chain via `BRC-29` outputs and `Atomic BEEF` (`BRC-62/95`); `1sat` collectables carry offline `BRC-150` v2 tip-to-origin provenance proofs, and BNT/IPT tokens validate client-side back to deploy. Store-and-forward notices and encrypted chat (`BRC-78`) travel over `BRC-33` PeerServ messageboxes discovered through `BRC-169` handle resolution—routing to whatever `messagebox` URL the peer advertises, with HandCash's default messagebox only as a convenience fallback, and upgrading to direct `BRC-246` WebRTC channels when both peers are online. A missed delivery retries locally; it never blocks custody or creates a second spend.

3. **Encrypted backup and recovery are portable and threshold-split (`BRC-39`, `BRC-154`).**
   Wallet history exports as canonical `BRC-38` JSON sealed in `BRC-39` (`WDAT`). Automated exit tests (`docs/wallet-exit-portability.md`, `src/wallet/exitPortability.test.ts`) verify that a user with their recovery phrase and `.brc39` archive can restore funds, baskets, remittance metadata, and `BRC-52` certificates—and sign valid spends—in a fresh independent BSV Toolbox instance with zero HandCash servers. Refresh (`chainIngest`) never pulls `BRC-39`, keeping chain discovery strictly separate from history replication. For users who lose every device, our enclave recovery design (`docs/enclave-recovery.md`) splits the master key 2-of-3 via `BRC-140` across pluggable `BRC-154` share holders (such as HandCash, an independent second holder, and the device keychain) so no single operator can recover a wallet, see balances, or release a share without a slow, public, cancellable on-chain notice.

4. **Open overlay discovery separates catalogs from settlement (`BRC-22`, `BRC-24`).**
   Market offers are on-chain `BRC-48` PushDrop outputs submitted to and cleared from overlays via `BRC-22`, with `BRC-24` lookup services serving discovery queries. Because every offer commits to exact payout, fee, and provenance terms, an overlay operator can curate or mirror listings without ever holding user funds or fabricating valid ownership.

5. **Host-independent content addressing verifies bytes by hash (`BRC-26` UHRP).**
   A URL tied to one company's bucket is a single point of failure and silent tampering. Self-published identity profiles (`src/wallet/identityProfile.ts`) commit to profile photos using `BRC-26` UHRP URLs: the bytes can travel peer-to-peer or be fetched from any storage host, and the wallet accepts them only if they hash to the committed UHRP URL. Applying the same content-addressed model to market provenance proofs (`provenanceHash` commitments in `src/wallet/marketOverlayProtocol.ts` and UHRP-hosted proof blobs) keeps large proofs verifiable and host-independent across marketplaces and mirrors.

6. **Open connect and federated SPV remove the last central bottlenecks.**
   - *Open connect (`docs/archive/plans/01-connect-relay-identity-sso.md`):* Local `BRC-100` loopback works on desktop, but mobile Safari and remote web apps need pairing relays and sign-in flows that are not hardcoded to one vendor's app or relay domain. Our Track 1 architecture specifies neutral wallet discovery, self-hostable E2EE QR/deep-link pairing relays, and app-scoped derived SSO proofs that prevent cross-site identity correlation—complemented by wallet-enforced AI-agent spending caps (`docs/archive/plans/02-agent-spending-brc-mcp.md`) and pluggable token adapters (`docs/archive/plans/03-token-interop-adapter-registry.md`).
   - *Federated SPV (`docs/archive/plans/06-federated-header-only-indexers.md`):* HandCash already validates self-proving 80-byte PoW block headers across multiple independent providers using three-valued verdicts (`valid | invalid | unknown`) so a lagging or rate-limited host cannot reject real coins. Track 6 extends this into low-cost (~$5–$50/month) federated header-only SPV indexers publishing signed capability manifests (`/.well-known/brc-indexer.json`), binary header chunks, and `BRC-62/74` BEEF/BUMP proofs—removing reliance on multi-terabyte archival nodes or a single REST API.

---

## 3. The Purpose-Driven Filter

We do not adopt standards for checklists, marketing badges, or theoretical completeness. Every standard we implement or propose has to pass a simple filter:

> **Adopt an open standard only where it removes lock-in or unlocks real interoperability across independent implementations.**

In practice, that means four concrete rules:

1. **Standardize boundaries, not internals.** Wire formats, custody exports, signing interfaces, proof packages, and server endpoints belong in open specs. Internal UI statecharts, display caches, and local UX choreography do not.
2. **Prefer zero-ceremony UX over protocol leakage.** Users should never have to manage host URLs, manually lock devices before switching, or understand BRC numbers to pay a friend. Cooperative holding (`BRC-249`) moves accounts automatically on spend; `BRC-33` box URLs resolve automatically from handles.
3. **Prune what breaks the boundary.** We retire or reject protocols that blur custody or duplicate cleaner primitives: soft-latch (`BRC-156`) is withdrawn in favor of offline `BRC-150` proofs; legacy `BSV-21` is excluded from active token adapters in favor of self-verifying BNT/IPT and explicit opt-in modules; parked catalog packs (`BRC-230`) stay out of shipping releases until they earn their keep.
4. **Keep verification local and fail-closed.** A convenience host may speed up discovery, but missing or lagging responses are treated as *unknown*, never as authority to forge, drop, or spend a user's assets.

---

## 4. What Success Looks Like

### For Users
- **Credible exit, proven in tests:** Export your recovery phrase and `.brc39` archive, import them into an independent `BRC-100` Toolbox wallet, and spend—with zero HandCash servers involved.
- **Resilience without friction:** Payments, collectables, tokens, and encrypted chat work smoothly out of the box, while any default HandCash host (messagebox, backup storage, header relay, overlay) can be offline or swapped out without endangering funds.
- **Privacy and authenticity by default:** App sign-in uses app-scoped derived keys rather than a global tracking ID; items, tokens, and profile photos verify cryptographically on the device.

### For Developers
- **Build once, no vendor lock-in:** Integrate standard `BRC-100`, `BRC-29`, `BRC-22/24`, `BRC-33`, and open connect/SSO without mandatory HandCash API keys or proprietary wallet SDKs.
- **Reach every user across platforms:** Desktop, mobile, and remote web browsers connect to whichever conforming wallet the user prefers, using the same protocol primitives and verifiable proofs.
- **Composable new capabilities:** Plug in atomic P2P swaps (draft `BRC-178`), bounded AI-agent spending over local `BRC-100` / MCP, or new token adapters without negotiating custom wallet forks.

### For Competing Infrastructure Providers
- **Permissionless participation at every server role:** Any independent operator can run a `BRC-33` messagebox, a `BRC-39` encrypted backup host, a `BRC-154` recovery share holder, a `BRC-22/24` overlay, a `BRC-26` UHRP content mirror, an E2EE pairing relay, or a low-cost federated SPV header/proof indexer.
- **Competition on merit, not captivity:** Providers compete on uptime, latency, pricing, privacy policy, and geographic coverage because users and apps can switch hosts without migrating keys or rewriting code.
- **Healthy ecosystem economics:** HandCash succeeds by shipping the best wallet experience and reliable optional services—not by owning a choke point.
