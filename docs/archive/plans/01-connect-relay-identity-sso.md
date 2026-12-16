# Track 1: Open BRC-100 Connect SDK, E2EE Pairing Relay, and Wallet-Agnostic Identity/SSO

**Task:** `task-1796488893683`  
**Date:** 2026-12-05  
**Scope:** Audit `@bwalletx/connect`, `bwalletx-server`, `HANDCASH-DESKTOP` (TS, Rust, Mobile), and `BRC-CLOUD`; specify open, wallet-agnostic, relay-agnostic BRC-100 discovery, E2EE QR/deep-link pairing relay, and app-scoped identity/SSO; deliver a concrete file-by-file Wave 2 implementation blueprint.

---

## 1. Executive Summary

Web apps integrating BRC-100 today hit three structural walls:

1. **iOS Safari & remote web apps cannot reach a local HTTP bridge.** HandCash Desktop serves `127.0.0.1:2121` / `:3321` (`native-desktop/src/brc100_server.rs`), and Android has `Brc100LocalBridgePlugin.java`, but iOS has no local BRC-100 HTTP bridge (`mobile/native-ios/HandCashBridgeViewController.swift:10-12`) and remote desktop browsers cannot talk to a phone wallet without a pairing relay.
2. **Existing QR/deep-link pairing is vendor-locked.** `@bwalletx/connect` (v0.9.3) has a battle-tested E2EE WebSocket relay and iOS Safari return flow, but hardcodes `www.bwallet.space`, `bwallet://`, `relay.bwallet.space`, `#bwx=ok`, and bWalletX-first discovery/ranking, and its relay server is not in `bwalletx-server`.
3. **Existing SSO recipes either leak global identity or use a vendor domain.** `@bwalletx/connect` signs with `[2, "bwallet sign in"]` and verifies against the user's **root `identityKey`**, enabling cross-site correlation. HandCash's `walletIdentityProof.ts` solves cross-site privacy with app-scoped derived keys (`[2, "wallet identity proof"]`, `keyID = "identity-proof:<origin>"`), but hardcodes `domain: "handcash-wallet-identity-proof"` and is not yet validated in HandCash's Rust native handler (`brc100_native.rs`).

This document specifies three composable, vendor-neutral draft BRCs that solve all three walls while preserving **wire-level interoperability** with `@bwalletx/connect` v0.9.3 and backward compatibility with HandCash's v1 `walletIdentityProof`:

- **Draft BRC-261 — Open BRC-100 Wallet Discovery & Transport Selection**
- **Draft BRC-262 — Open E2EE QR & Deep-Link Pairing Relay (`brc100-pair`)**
- **Draft BRC-263 — Wallet-Agnostic App-Scoped Identity & SSO (`wallet-identity-proof` v2)**

---

## 2. Codebase Audit

### 2.1 `@bwalletx/connect` (`/home/spider/Work/Misc/bwalletx/bwalletx-connect`, v0.9.3, MIT)

**What works well and should be preserved for interoperability:**

| Area | Verified Source | Assessment |
|------|-----------------|------------|
| E2EE crypto | `src/protocol.ts:201-265` | `ECDH(secp256k1)` compressed 33-byte point -> `HKDF-SHA256(salt = raw channel bytes, info = "bwallet-pair-v1")` -> `AES-256-GCM` with 12-byte random IV, AAD `"<role>|<seq>"`, strictly increasing `s`, and 4-digit SAS code from `SHA-256(keyBits)[0..2]`. Sound, minimal, WebCrypto-native. |
| Channel role claims (`wcv: 2`) | `src/protocol.ts:152-198`, `src/pair.ts:355-362,718-724` | Site sends random `claim` + `wc = sha256(walletClaimFor(channel, sitePub))` on open so a channel eavesdropper cannot steal the wallet role before QR scan. After ECDH, wallet upgrades to `wcv: 2` (`HMAC-SHA256(ecdhPoint, "bwallet-pair-wallet-claim-v2|<channel>")`), confirmed via `nc = sha256(claim)` inside the **sealed** `ready` frame. Strong anti-hijack design. |
| iOS Safari tab-freeze & return flow | `src/protocol.ts:270-307`, `src/pair.ts:80-104,989-1215` | Same-phone link carries `ret`, `rid`, browser hint `b`, and optional folded login `ln`/`lx`. Wallet returns to `<ret>#bwx=ok&rid=<rid>&wk=<pub>&f=<sealedReady>`. Fragment is treated as **provisional** until confirmed by relay `hello` with matching `wk` (`pair.ts:1154-1196`). Crucially, folded `login` signatures are **rejected if received over the relay** and accepted only via the same-browser return fragment (`pair.ts:1012-1017,1199-1200`). |
| Reconnect & spend safety | `src/pair.ts:377-395,731-745` | Only `READ_ONLY` BRC-100 methods are auto-resent on reconnect; mutating calls (`createAction`, `signAction`, `createSignature`) are never auto-resent so iOS app kills never trigger duplicate payment sheets. |
| Browser discovery & local probe hygiene | `src/discover.ts:35-65`, `src/wallets.ts` | EIP-6963-style `brc100:requestWallet` / `brc100:announceWallet`; XDM parent-origin verification; lazy `localhost:3321` / `:3301` probing only on explicit user click (avoids Chrome Local Network Access prompt on page load). |
| Server auth ergonomics | `src/server.ts`, `src/session.ts`, `src/nonce-stores.ts`, `src/link.ts`, `docs/ACCESS-PROTOCOL.md` | Clean `NonceStore` (`memoryStore`, `redisStore`, `pgStore`), constant-time HMAC-SHA256 HttpOnly cookie sessions, `linkIdentity`/`signInOrLink` conflict handling, and fail-closed token-gated access (`[2, "bwalletx access"]`). |

**Lock-in and security/privacy gaps to eliminate in the open standard:**

1. **Hardcoded pairing host & custom scheme (`src/protocol.ts:17-18,119,126-127`):** `pairUrl()` always emits `https://www.bwallet.space/pair?...`, and `parsePairUrl()` rejects any host outside `{www.bwallet.space, bwallet.space}` or scheme other than `bwallet:`. Any other wallet's universal link or neutral scheme is rejected.
2. **Hardcoded default relay & no relay discovery (`src/protocol.ts:19,191-198`):** `DEFAULT_RELAY = "relay.bwallet.space"`. Although `r` is parameterized in the QR URL, there is no `/.well-known/brc100-relay` capability/policy discovery endpoint, and error messages hardcode `"bWalletX pairing service"`.
3. **Vendor-biased wallet discovery (`src/discover.ts:4-6,84-95`, `src/wallets.ts`):** `discoverBwalletX` filters only `com.bwalletx.extension` / `space.bwallet.mobile`; `BWALLETX_PARENT_ORIGINS` only trusts bWalletX shells; `wallets.ts` sorts `isBwalletX` first and `handcash` last; storage keys (`bwalletx.connect.pairing.v1`) and return fragment (`#bwx=ok`) are vendor-branded.
4. **Global root identity key correlation leak (`src/server.ts:4,167-174`, `src/signin.ts:184,205`):** Sign-in calls `getPublicKey({ identityKey: true })` and verifies `createSignature({ protocolID: [2, "bwallet sign in"], keyID: nonce, counterparty: "anyone" })` against the wallet's **root identity key**. Every website learns the same global public key, enabling trivial cross-site user tracking.
5. **Vendor-branded sign-in text (`src/server.ts:77-87`, `src/protocol.ts:314-323`):** Signed plaintext hardcodes `"Sign in to <host> with bWallet"`, breaking wallet neutrality and preventing canonical structured validation.

### 2.2 `bwalletx-server` (`/home/spider/Work/Misc/bwalletx/bwalletx-server`, MIT)

- **Finding:** `bwalletx-server` currently contains only `README.md`, `PLAN.md`, and `LICENSE` (status: planning). It is a planned Python/`bitcoinX` lightweight 1Sat Ordinals + BSV-21 indexer (no full node).
- **Critical takeaway:** `bwalletx-server` contains **no pairing relay implementation**. `relay.bwallet.space` is not published in this repo. An open-source, self-hostable reference relay (Cloudflare Durable Objects + Rust Axum) must be specified and shipped in `BRC-CLOUD` so the ecosystem does not depend on a closed single-vendor relay.

### 2.3 `HANDCASH-DESKTOP` (TS + Rust + Mobile)

| Layer | Verified Source | Current State & Gaps |
|-------|-----------------|----------------------|
| Local BRC-100 HTTP/HTTPS bridge | `native-desktop/src/brc100_server.rs:32-34`, `native-desktop/src/bridge_protocol.rs:297-354` | Serves `127.0.0.1:2121` (HTTPS) and `:3321` (HTTP) plus `GET /health`, `GET /manifest.json`. Advertises `babbage.oneSat.walletIdentityProof` v1 (`domain: "handcash-wallet-identity-proof"`). |
| TS Identity Proof validator | `src/wallet/walletIdentityProof.ts`, `src/wallet/brc100Handler.ts:1428-1444`, `src/wallet/permissions.ts:1213-1225` | Strong app-scoped design: `protocolID: [2, "wallet identity proof"]`, `keyID: "identity-proof:<normalizedOrigin>"`, `counterparty: "anyone"`, `forSelf: true`, canonical JSON UTF-8 `data` (never `hashToDirectlySign`), >=128-bit base64url nonce, 5-min max TTL, 60 s clock skew, dedicated approval prompt showing `purpose`. **Gap:** hardcoded `domain: "handcash-wallet-identity-proof"`. |
| Rust Native BRC-100 handler | `native-desktop/crates/handcash-app/src/brc100_native.rs:392-395,437,709-731` | **Parity bug:** `bridge_protocol.rs:308` advertises `walletIdentityProof` in `/manifest.json` and `/health`, but `brc100_native.rs` performs **no** `walletIdentityProof` challenge validation or dedicated prompt rendering — it falls through to generic `createSignature` (`Sign data (wallet identity proof)`). Must be fixed in Wave 2. |
| Mobile iOS & Android bridges | `mobile/native-ios/HandCashBridgeViewController.swift:10-12`, `mobile/src/brc100LocalBridge.ts`, `mobile/src/deepLinks.ts`, `src/wallet/deepLink.ts` | Android has `Brc100LocalBridgePlugin.java`; **iOS has no local BRC-100 HTTP bridge** (`HandCashBridgeViewController.swift` omits it). `deepLink.ts` only parses `peerpay:` (BRC-125) and `brc29:` (BRC-29) and refuses all other URIs. Neither Desktop nor Mobile implements a wallet-side E2EE pairing relay client. |

### 2.4 `BRC-CLOUD` (`/home/spider/Work/handcash/BRC-CLOUD`)

- **Dual-stack infrastructure already ready for WebSocket relays:**
  1. **Cloudflare Worker (`wrangler.jsonc`, `src/worker.js`):** Already uses SQLite-backed Durable Objects (`LogDashboard`) with live WebSocket support and `migrations`. Adding a `PairingChannel` Durable Object class requires zero new external dependencies.
  2. **Rust Axum server (`crates/brc-server/src/routes.rs:54,365-370`, `Cargo.toml`):** Already uses `axum::extract::ws::WebSocketUpgrade` (for `/logs-dashboard/ws`), `tokio`, `sha2`, `hmac`, `hex`, and `tower-http`. Adding `/v1/c/{channel}` and `/.well-known/brc100-relay` fits cleanly alongside existing routes.

---

## 3. Draft Open BRC Specifications

> Proposed draft numbers `BRC-261`, `BRC-262`, `BRC-263` follow the latest repo draft `docs/bsva/brcs/apps/0260.md`.

### 3.1 Draft BRC-261: Open BRC-100 Wallet Discovery & Transport Selection

#### 3.1.1 Browser Event Bus (Injected Extensions & In-App Browsers)
- **Request event:** `window.dispatchEvent(new Event('brc100:requestWallet'))`
- **Announcement event:** `window.dispatchEvent(new CustomEvent('brc100:announceWallet', { detail }))` where:

```ts
export interface Brc100AnnouncedWallet {
  info: {
    rdns: string          // Reverse-DNS id, e.g. "io.handcash.mobile", "com.bwalletx.extension"
    name: string          // Human-readable wallet name
    icon?: string         // HTTPS or data:image/svg+xml|png URI
    version?: string      // Wallet semver
    capabilities?: string[] // e.g. ["brc-262", "brc-263"]
  }
  wallet: WalletInterface // Standard BRC-100 WalletInterface
}
```

- Wallets MUST answer `brc100:requestWallet` synchronously if already loaded, and also emit `brc100:announceWallet` on injection. Default discovery window: `300 ms`.
- SDKs MUST NOT infer a specific wallet identity from `window.CWI`; `window.CWI` is only a generic fallback when no `brc100:announceWallet` provider answered.

#### 3.1.2 Vendor-Neutral XDM Discovery (Framed Apps)
- When `window.parent !== window`, an SDK MAY probe `@bsv/sdk` `XDM` only if the parent origin is explicitly configured by the host app OR matches a user-confirmed wallet shell.
- Unlike `@bwalletx/connect`'s `BWALLETX_PARENT_ORIGINS`, an open SDK MUST allow apps to pass `trustedParentOrigins?: string[]` (never hardcoding a single vendor as the sole trusted parent) and MUST still require server-side verification for all sign-ins and payments.

#### 3.1.3 Lazy Local HTTP/HTTPS Probing
- Desktop bridges (`https://127.0.0.1:2121`, `http://127.0.0.1:3321`, `http://127.0.0.1:3301`) MUST NOT be probed on page load (prevents Chrome Local Network Access prompts and port-scanning fingerprints).
- Probing happens only after an explicit user click on "Desktop wallet" (or when the user previously chose a local bridge on this origin).
- Responses from `GET /manifest.json` and `GET /health` expose wallet name, icon, and capabilities (`babbage.oneSat.walletIdentityProof`, `babbage.connect`).

#### 3.1.4 Neutral Ranking & Selection
- SDKs MUST rank options neutrally: (1) user's remembered choice for this origin, (2) detected in-page BRC-100 providers in announcement order, (3) explicit Desktop wallet option, (4) Open QR / Deep-Link Pairing (BRC-262). No vendor may be hardcoded above another in the open SDK.

---

### 3.2 Draft BRC-262: Open E2EE QR & Deep-Link Pairing Relay (`brc100-pair`)

#### 3.2.1 Pairing URI & Universal Link Format

Two equivalent encodings carry identical query parameters so **any** BRC-100 wallet can scan or open **any** site's link:

1. **Vendor-neutral custom URI (QR & universal deep-link):**
   ```text
   brc100-pair://pair?v=1&r=<relay-host>&c=<channel>&k=<site-pubkey>&o=<origin>&e=<expiry-unix-s>[&ret=<return-url>&rid=<req-id>&b=<browser>&ln=<nonce>&lx=<expires-iso>&lp=<profile>]
   ```
2. **HTTPS Universal Link / App Link (same-phone Safari/Chrome launch + fallback landing page):**
   ```text
   https://<any-host>/pair?v=1&r=<relay-host>&c=<channel>&k=<site-pubkey>&o=<origin>&e=<expiry-unix-s>[&...]
   ```

**Compatibility rules:**
- Compliant wallets MUST parse `brc100-pair://pair?...`, `bwallet://pair?...` (legacy compat), AND any `https://<host>/pair?...` whose query parameters satisfy the schema (`v`, `r`, `c`, `k`, `o`, `e`). Wallets MUST NOT reject a pairing link solely because `<host>` is not their own domain.
- Parameters:
  - `v`: Protocol version (`1` for full `@bwalletx/connect` v0.9.3 wire compatibility; `2` reserves future extensions).
  - `r`: Relay `host[:port]` (e.g., `relay.brc.cloud`, `relay.bwallet.space`, `localhost:8787`).
  - `c`: 16-byte random channel ID encoded as 22-char unpadded base64url.
  - `k`: Ephemeral secp256k1 compressed site public key (66 hex chars, `02`/`03` prefix).
  - `o`: Exact site origin (`scheme://host[:port]`, no trailing slash).
  - `e`: Pairing link expiry in Unix seconds (recommended `now + 120`).
  - `ret` (optional, same-device): HTTPS return URL on **exact** origin `o` (<= 512 bytes; default origin root).
  - `rid` (optional, same-device): 16-byte random base64url request ID (`[A-Za-z0-9_-]{16,64}`).
  - `b` (optional): Browser hint (`safari|chrome|firefox|samsung|edge|brave|opera|other`).
  - `ln`, `lx` (optional): Folded sign-in challenge nonce and ISO-8601 UTC expiry (`YYYY-MM-DDTHH:MM:SS.sssZ`).
  - `lp` (optional, BRC-263 extension): Folded sign-in profile: `brc263` (default for open SDK; app-scoped derived key) or `bwallet-v1` (legacy `@bwalletx/connect` compatibility). Older wallets ignore `lp`.

#### 3.2.2 Relay-Agnostic HTTP Discovery & WebSocket Endpoint

Any third party can operate a compliant relay by implementing two endpoints:

1. **Discovery (`GET /.well-known/brc100-relay`):**
   ```json
   {
     "protocol": "brc100-pair",
     "versions": [1],
     "wsPathTemplate": "/v1/c/{channel}",
     "maxFrameBytes": 1048576,
     "maxChannelTtlS": 86400,
     "maxBufferedFrames": 64,
     "bufferTtlS": 120,
     "walletClaimV2": true
   }
   ```
2. **Channel WebSocket (`WSS /v1/c/{channel}?role=<role>&e=<expiry>&claim=<claim>[&wc=<hex>][&nc=<hex>]`):**
   - Identical path and query contract to `@bwalletx/connect`'s `relaySocketUrl()` (`src/protocol.ts:191-198`), guaranteeing 100% relay interoperability with existing `@bwalletx/connect` apps and wallets.
   - `role`: `site` or `wallet`.
   - `claim`: 16-byte base64url secret held by that role. The relay stores only `SHA-256(claim)` (hex). Reconnects for that role MUST present the same `claim` (or be rejected with close code `4403` / `{ t: "relay", error: "claim_mismatch" }`).
   - `wc` (on `site` open/reconnect): `SHA-256(walletClaim)` hex. On initial open, `walletClaim = base64url(SHA-256("bwallet-pair-wallet-claim-v1|" + c + "|" + k))`. Once upgraded to `wcv: 2`, `site` sends `wc = sha256(sessionWalletClaim)`.
   - `nc` (on `wallet` connect): `SHA-256(sessionWalletClaim)` hex. If the wallet presents valid initial `claim` AND `nc`, the relay atomically re-binds the wallet role to `nc` and acknowledges `{ t: "relay", wcv: 2 }` to the wallet.
   - **Origin verification:** On `site` WebSocket upgrade, the relay reads the HTTP `Origin` header (enforced by browsers) and delivers `{ t: "relay", verifiedOrigin: "<origin>" }` to the `wallet` upon join. The wallet MUST verify `verifiedOrigin === link.o` before displaying the site origin or approving pairing (prevents QR-origin spoofing!).
   - **Blind buffering for iOS Safari sleep:** While one peer is disconnected (e.g., iOS Safari froze the tab while the user opened HandCash Mobile), the relay buffers up to `maxBufferedFrames` (64) opaque JSON frames for up to `bufferTtlS` (120 s) and flushes them in FIFO order when the peer reconnects with a valid `claim`.
   - **Relay security invariants:** Zero plaintext inspection (relay sees only `t: "hello"` and opaque `{ s, n, d }` ciphertexts), max frame size 1 MiB (covers AtomicBEEF transactions), per-IP connection rate limits, no persistent storage of channel payloads after channel close/expiry.

#### 3.2.3 End-to-End Encryption & Framing (Wire-Compatible with `@bwalletx/connect` v0.9.3)

1. **Handshake:**
   - Site generates ephemeral secp256k1 keypair `(S_priv, S_pub = k)` and opens `WSS /v1/c/{c}?role=site&e=...&claim=<siteClaim>&wc=<sha256(wClaimV1)>`.
   - Wallet scans QR or opens Universal Link, verifies `e > now` and `verifiedOrigin === o`, generates ephemeral keypair `(W_priv, W_pub)`, computes `wClaimV1` and `wClaimV2 = base64url(HMAC-SHA256(ECDH_compressed(W_priv, k), "bwallet-pair-wallet-claim-v2|" + c))`, connects `WSS /v1/c/{c}?role=wallet&claim=<wClaimV1>&nc=<sha256(wClaimV2)>`.
   - Wallet sends unencrypted `{ "t": "hello", "k": "<W_pub_hex>", "info": { "name", "icon", "rdns" } }`.
2. **Key derivation:**
   - `ikm = ECDH(priv, peerPub).encode(compressed=true)` (33 bytes)
   - `aesKeyBits = HKDF-SHA256(ikm, salt = fromBase64url(c), info = "bwallet-pair-v1", len = 32)`
   - `sasCode = String(((SHA256(aesKeyBits)[0] << 8) | SHA256(aesKeyBits)[1]) % 10000).padStart(4, '0')` (4-digit visual check for cross-device QR).
3. **Sealed frames:**
   - `{ "s": <uint32 seq>, "n": <base64 12-byte IV>, "d": <base64 AES-256-GCM ciphertext+tag> }`
   - `AAD = UTF8("<senderRole>|<seq>")` where `senderRole` is `"site"` or `"wallet"`.
   - Receiver MUST enforce `s > lastSeen` strictly monotonically and persist `(sent, lastSeen)` across reloads.
4. **Encrypted message types (`PairMessage`):**
   - `{ "t": "ready", "wcv": 2, "nc": "<sha256(wClaimV2)>", "ls"?: 1, "login"?: { "k": "<pubHex>", "sig": "<derHex>", "profile"?: "brc263" | "bwallet-v1" } }`
   - `{ "t": "req", "id": "<reqId>", "action": "<brc100Method>", "params": { ... } }`
   - `{ "t": "res", "id": "<reqId>", "result"?: ..., "error"?: { "code": "...", "message": "..." } }`
   - `{ "t": "ping" }`
   - `{ "t": "close", "reason": "..." }`
5. **Same-Device iOS Safari / Android Chrome Return Flow:**
   - After user approves pairing (and optional folded sign-in), wallet sends sealed `{ t: "ready", wcv: 2, nc, ls: 1 }` over the relay (OMITTING `login` from the relay frame!).
   - Wallet opens `<ret>#brc100=ok&rid=<rid>&wk=<W_pub>&f=<base64url(sealedReadyWithLogin)>` (or `#bwx=ok&...` when the link originated from `www.bwallet.space` / `bwallet:` for backward compatibility).
   - Open SDKs MUST parse **both** `#brc100=ok` and `#bwx=ok` return fragments, strip the fragment from `window.location` immediately via `history.replaceState`, hold the fragment's `ready` **provisionally** until the relay delivers `hello` with matching `wk` (or a valid sealed relay frame under `wk`), and NEVER accept `login` from a relayed frame.
6. **Resend safety on wake:**
   - Only read-only BRC-100 methods (`getPublicKey`, `isAuthenticated`, `waitForAuthentication`, `getNetwork`, `getVersion`, `getHeight`, `getHeaderForHeight`, `listOutputs`, `listActions`, `listCertificates`, `verifySignature`, `verifyHmac`, `discoverByIdentityKey`, `discoverByAttributes`) may be re-sent with the same `id` after socket reconnect.
   - Mutating methods (`createAction`, `signAction`, `abortAction`, `internalizeAction`, `createSignature`, `encrypt`, `decrypt`, `relinquishOutput`, `acquireCertificate`, `proveCertificate`) MUST be sent at most once and surface `NO_ANSWER_MAYBE_SENT` on timeout.

---

### 3.3 Draft BRC-263: Wallet-Agnostic App-Scoped Identity & SSO (`wallet-identity-proof` v2)

#### 3.3.1 Core Design: Unlinkable by Default
- Uses **only** standard BRC-100 methods: `waitForAuthentication`, `getPublicKey`, `createSignature`.
- **Key derivation (BRC-42/43):**
  - `protocolID`: `[2, "wallet identity proof"]`
  - `keyID`: `"identity-proof:" + normalizedOrigin`
  - `counterparty`: `"anyone"`
  - `forSelf`: `true` (on `getPublicKey`)
- The returned public key is deterministic for `(walletAccount, normalizedOrigin)` and **unlinkable across different apps**, solving `@bwalletx/connect`'s root-key correlation leak while remaining 100% verifiable by any backend using standard secp256k1 ECDSA (`@bsv/sdk` `PublicKey.verify` or Rust `k256`).

#### 3.3.2 Origin Normalization
- Authoritative origin comes from the transport:
  - Local HTTP bridge: HTTP `Origin` header (fallback `originator` header).
  - BRC-262 Pairing Relay: relay-attested `verifiedOrigin` (matched against QR `o`).
  - Browser event bus / XDM: browser-enforced `window.location.origin`.
- `normalizedOrigin` = lowercase `host` (including non-default port) with leading `www.` stripped (e.g., `app.example.com`, `localhost:3000`).

#### 3.3.3 Canonical Challenge (v2 Open + v1 Compat)

```json
{"domain":"brc100-wallet-identity-proof","version":2,"origin":"app.example.com","nonce":"base64url-min-128-bits","issuedAt":1780000000000,"expiresAt":1780000120000,"purpose":"Sign in to Example"}
```

- **Exact key order:** `domain`, `version`, `origin`, `nonce`, `issuedAt`, `expiresAt`, `purpose`. No whitespace, no extra fields, UTF-8 encoded bytes passed in `data` (never `hashToDirectlySign`, never `privileged: true`).
- **Bounds:** `nonce` >= 128 random bits unpadded base64url (22..128 chars); `expiresAt > issuedAt`; `expiresAt - issuedAt <= 300_000` ms (5 min); clock skew tolerance `<= 60_000` ms; `purpose` 1..120 trimmed printable chars (no control chars) shown in the wallet prompt.
- **Backward compatibility:**
  - Wallets MUST accept both:
    - **v2 (open standard):** `domain === "brc100-wallet-identity-proof"`, `version === 2`
    - **v1 (legacy HandCash):** `domain === "handcash-wallet-identity-proof"`, `version === 1`
  - Wallets supporting legacy `@bwalletx/connect` sites MAY also allow `[2, "bwallet sign in"]`, displaying an explicit privacy notice: *"This site is requesting your global wallet identity key (legacy sign-in)"*.

#### 3.3.4 Server Verification & Session Binding
- Server issues `(normalizedOrigin, nonce, issuedAt, expiresAt, purpose)` from CSPRNG and persists it in an atomic `NonceStore` (Redis / Postgres / D1 / SQLite).
- On submit (`{ challenge, publicKey, signature }`):
  1. Look up stored challenge by `(expectedOrigin, nonce)` (do NOT consume on invalid input or bad signature — only consume atomically on valid verification, or enforce single-attempt take if rate-limited).
  2. Reconstruct canonical bytes from the **server-stored** tuple (never trust browser-serialized bytes).
  3. Verify `PublicKey.fromString(publicKey).verify(canonicalBytes, Signature.fromDER(signature))`.
  4. Atomically consume nonce (CAS) in the same transaction that issues an HMAC-SHA256 `HttpOnly; Secure; SameSite=Lax` session cookie bound to `sub = publicKey.toLowerCase()` and `origin`.
- Account linking (`linkIdentity` / `signInOrLink`): unique index on `(origin, derived_public_key)` prevents race-condition double-linking and returns `IDENTITY_LINKED_TO_OTHER_USER` on conflict.

#### 3.3.5 Folded Same-Device SSO (One Approval on iOS Safari)
- When `lp=brc263` (default), `ln=<nonce>`, `lx=<expiresIso>` are present in a BRC-262 pairing link, the wallet reconstructs the canonical v2 challenge using `origin = normalizeHost(verifiedOrigin)`, `issuedAt = Date.parse(lx) - 120_000` (or explicit `li` Unix ms query param), `expiresAt = Date.parse(lx)`, `purpose = "Sign in to " + normalizedOrigin`, shows **one combined approval sheet** (*"Connect & Sign in to example.com"*), derives the app-scoped key, signs the challenge, and returns `{ k: derivedPubKey, sig: derHex, profile: "brc263" }` exclusively inside the return fragment's sealed `ready` frame.

---

## 4. Interoperability Matrix

| Client / SDK | Wallet | Relay | Transport | Identity / SSO | Status with This Spec |
|--------------|--------|-------|-----------|----------------|-----------------------|
| Open `@brc100/connect` | HandCash Desktop (Linux/macOS/Win) | N/A (local) or `BRC-CLOUD` | Local HTTP/HTTPS (`:2121`/`:3321`) + BRC-262 QR | BRC-263 v2 app-scoped | Full native support |
| Open `@brc100/connect` | HandCash Mobile (iOS / Android) | `BRC-CLOUD` or any BRC-262 relay | BRC-262 Universal Link + `#brc100=ok` (iOS Safari solved) | BRC-263 v2 folded SSO | Full native support |
| Open `@brc100/connect` | bWalletX (Mobile / Extension) | `relay.bwallet.space` or `BRC-CLOUD` | `brc100:announceWallet` or BRC-262 (`v=1`) | BRC-263 v2 (or fallback `bwallet-v1`) | Wire-compatible |
| Existing `@bwalletx/connect` v0.9.3 | HandCash Mobile / Desktop | `relay.bwallet.space` | BRC-262 `v=1` (`wcv: 2`, `#bwx=ok`) | Legacy `[2, "bwallet sign in"]` with privacy warning | Wire-compatible |
| Existing HandCash v1 apps | HandCash Desktop (TS & Rust) | Local `:2121`/`:3321` | Local HTTP/HTTPS | Legacy `handcash-wallet-identity-proof` v1 | Backward-compatible |
| Any 3rd-party BRC-100 wallet | Any 3rd-party BRC-100 wallet | Any self-hosted BRC-262 relay | `/.well-known/brc100-relay` + `/v1/c/{c}` | BRC-263 v2 | Open standard |

---

## 5. Wave 2 Concrete File-by-File Implementation Plan

### 5.1 `BRC-CLOUD` (`/home/spider/Work/handcash/BRC-CLOUD`) — Open Reference Relay

Implement the BRC-262 relay on **both** the Cloudflare Worker and the self-hostable Rust `brc-server` so any operator can deploy it.

| File | Action | Concrete Changes |
|------|--------|------------------|
| `src/pairingRelay.js` | **Create** | `PairingChannel` Durable Object class implementing `/v1/c/{channel}` WebSocket Hibernation API: `role=site|wallet`, `claim`/`wc`/`nc` SHA-256 verification (`wcv: 2`), browser `Origin` -> `{ t: "relay", verifiedOrigin }`, peer join/leave notices, 64-frame / 120 s FIFO offline buffer, 1 MiB frame limit, alarm-based TTL cleanup, zero plaintext logging. Also exports `relayInfoResponse()` for `GET /.well-known/brc100-relay`. |
| `src/pairingRelay.test.js` | **Create** | Unit/integration tests covering site/wallet join, `wc` rejection of hijackers, `wcv: 2` upgrade via `nc`, `verifiedOrigin` delivery, offline buffering during simulated iOS tab freeze, frame size cap, and TTL expiry. |
| `src/worker.js` | **Edit** | Export `PairingChannel` DO class; route `GET /.well-known/brc100-relay` and `GET /v1/c/:channel` (WebSocket upgrade) to `env.PAIRING_CHANNEL.get(idFromName(channel))` with CORS and per-IP rate limiting; add `/pair` fallback HTML landing page (explaining how to open in any BRC-100 wallet with a `brc100-pair://` button). |
| `wrangler.jsonc` | **Edit** | Add `{ "name": "PAIRING_CHANNEL", "class_name": "PairingChannel" }` to `durable_objects.bindings` and add `new_sqlite_classes: ["PairingChannel"]` migration tag `pairing-channel-v1`. |
| `crates/brc-server/src/pairing_relay.rs` | **Create** | Self-hostable Rust Axum BRC-262 relay: `RelayHub` (`Arc<RwLock<HashMap<String, ChannelState>>>` + background reaper), `GET /.well-known/brc100-relay`, `GET /v1/c/{channel}` (`WebSocketUpgrade`), identical `claim`/`wc`/`nc`/`verifiedOrigin`/64-frame buffer semantics as `src/pairingRelay.js`. |
| `crates/brc-server/src/routes.rs` | **Edit** | Mount `/.well-known/brc100-relay`, `/v1/c/{channel}`, and `/pair` landing page onto the Axum router alongside `/logs-dashboard/ws`. |
| `crates/brc-server/src/lib.rs` | **Edit** | Register `pub mod pairing_relay;` and initialize `RelayHub` inside `AppState`. |
| `crates/brc-server/Cargo.toml` | **Edit** | Ensure `axum` `ws` feature and `base64` (if not already present) are enabled for WebSocket framing and claim decoding. |

### 5.2 `HANDCASH-DESKTOP` — Wallet Core (TS + Rust) & Mobile (iOS Safari / Android)

> Follow Aeon rules: chart before JSX (`src/machines/`), register in `src/machines/machineManifest.ts`, never bypass permission prompts or `spendGuard`.

#### A. Wallet-Agnostic Identity Proof (TS + Rust Parity Fix)

| File | Action | Concrete Changes |
|------|--------|------------------|
| `src/wallet/walletIdentityProof.ts` | **Edit** | Add `WALLET_IDENTITY_PROOF_DOMAIN_V2 = 'brc100-wallet-identity-proof'` and `version: 2` alongside legacy v1 (`'handcash-wallet-identity-proof'`). Accept both v1 and v2 in `validateWalletIdentityProofRequest()` and `walletIdentityProofPurpose()`. Add helper `buildCanonicalIdentityChallenge()` for folded BRC-262 SSO. |
| `src/wallet/walletIdentityProof.test.ts` | **Edit** | Add v2 test vectors, mixed v1/v2 rejection (v2 domain with version 1 must fail), and origin-mismatch tests. |
| `native-desktop/src/bridge_protocol.rs` | **Edit** | Update `one_sat_app_capabilities()` (`:308`) to advertise `walletIdentityProof.versions: [2, 1]` and `domains: ["brc100-wallet-identity-proof", "handcash-wallet-identity-proof"]` (keeping `version: 1` and `challenge.domain` for v1 readers). |
| `native-desktop/crates/handcash-app/src/wallet_identity_proof.rs` | **Create** | Pure-Rust mirror of `src/wallet/walletIdentityProof.ts`: strict key-order canonical JSON check, base64url >=128-bit nonce check, 5-min TTL & 60 s skew check, origin binding, v2 + v1 support, and unit tests. |
| `native-desktop/crates/handcash-app/src/brc100_native.rs` | **Edit** | Call `wallet_identity_proof::validate_request()` inside `pre_dispatch_refusal()` for `createSignature` (`[2, "wallet identity proof"]`) returning `400 INVALID_IDENTITY_PROOF` on malformed/mismatched challenges, and render the dedicated *"Prove wallet identity"* prompt with `challenge.purpose` (`:392`). Closes the verified Rust parity gap. |

#### B. Wallet-Side E2EE Pairing Relay Client (TS + Aeon Statechart + Rust)

| File | Action | Concrete Changes |
|------|--------|------------------|
| `src/wallet/pairingProtocol.ts` | **Create** | Open BRC-262 protocol implementation: `parseOpenPairUrl()` (accepts `brc100-pair://pair`, `bwallet://pair`, and any `https://<host>/pair`), `derivePairingSession()` (ECDH + HKDF-SHA256 + AES-256-GCM + 4-digit SAS), `PairingSealer`, `walletClaimV1()`, `sessionWalletClaimV2()`, `claimDigest()`, `buildReturnFragment()` (`#brc100=ok` or `#bwx=ok`). |
| `src/wallet/pairingProtocol.test.ts` | **Create** | Cross-implementation test vectors verified against `@bwalletx/connect/src/protocol.ts` (identical AES key bits, SAS code, `walletClaimV1`, `sessionWalletClaimV2`, AAD, and sealed frame bytes). |
| `src/wallet/pairingClient.ts` | **Create** | Persistent wallet-side relay manager: connects to `r/v1/c/{c}?role=wallet`, enforces `verifiedOrigin === link.o`, upgrades to `wcv: 2`, persists paired sites in `durableStorage.ts` (never IndexedDB alone, per `custody-in-durable-store`), deduplicates answered request IDs in memory, and dispatches incoming `{ t: "req" }` calls straight into `handleBrc100Request()` (`src/wallet/brc100Handler.ts`) with `originator = verifiedOrigin` so every permission prompt, reserved-key check, and BRC-249 spend guard runs identically to local HTTP. |
| `src/machines/pairingMachine.ts` | **Create** | XState v5 Aeon statechart for wallet pairing lifecycle: `idle -> parsing -> connecting -> verifyingOrigin -> awaitingApproval (shows origin + 4-digit SAS + optional folded SSO) -> approved -> returning (same-device) / connected -> unpaired | error`. Register in `src/machines/machineManifest.ts`. |
| `src/wallet/deepLink.ts` | **Edit** | Extend `WalletDeepLink` union with `{ kind: 'brc100-pair'; uri: string; link: OpenPairLink }` so Scan, paste, and OS deep links all route `brc100-pair://` and `https://*/pair?...` into `pairingMachine` (never silently approving). |
| `src/components/PairingApprovalModal.tsx` | **Create** | Aeon-compliant approval sheet driven by `pairingMachine` (`stateToAttr` + `@aeon-ui/react`), showing verified origin, 4-digit SAS code (for QR), folded BRC-263 sign-in purpose (single tap), and Connected Sites unpair management in Settings. |
| `native-desktop/crates/handcash-app/src/pairing_relay.rs` | **Create** | Native Rust wallet-side BRC-262 WebSocket client (`tokio-tungstenite` + `k256` ECDH + `hkdf` + `aes-gcm`, already in workspace) dispatching decrypted `{ t: "req" }` frames directly into `brc100_native::handle_brc100_request()` so `handcash-aeon` Desktop can pair with remote web apps without a WebView. |

#### C. Mobile Shell (Solving iOS Safari & Android Chrome)

| File | Action | Concrete Changes |
|------|--------|------------------|
| `mobile/src/deepLinks.ts` | **Edit** | Handle `decision.kind === 'brc100-pair'` by dispatching to `pairingMachine` instead of `openSendFlow`, and invoke `SystemBrowserPlugin` / OS URL open on `<ret>#brc100=ok&rid=...&wk=...&f=...` when returning to Safari/Chrome after approval. |
| `mobile/scripts/patch-ios.mjs` | **Edit** | Register `brc100-pair` in `Info.plist` `CFBundleURLTypes` and add `applinks:brc.cloud` (and `applinks:handcash.io`) to `Runner.entitlements` `com.apple.developer.associated-domains`. Serve `/.well-known/apple-app-site-association` from `BRC-CLOUD` for `/pair`. |
| `mobile/scripts/patch-android.mjs` | **Edit** | Add `<intent-filter>` for `brc100-pair://pair` and `autoVerify="true"` App Link for `https://brc.cloud/pair` in `AndroidManifest.xml`; serve `/.well-known/assetlinks.json` from `BRC-CLOUD`. |

### 5.3 Open Drop-In Connect SDK (`packages/brc100-connect/`)

Ship an MIT/Apache-2.0, zero-lock-in drop-in SDK that any web app can adopt in 5 lines, interoperable with HandCash, bWalletX, Metanet Desktop, and any future BRC-100 wallet.

| File | Action | Concrete Changes |
|------|--------|------------------|
| `packages/brc100-connect/package.json` | **Create** | Dual ESM/CJS exports: `.` (browser client/discovery/pairing), `./server` (BRC-263 challenge/verify/sessions/nonce-stores/linking), `./react` (`Brc100Provider`, `useWallet`, `ConnectButton`), `./element` (`<brc100-connect>` Web Component), `./next` (App Router route helpers). Dependencies: `@bsv/sdk`, `qrcode-generator`. |
| `packages/brc100-connect/src/discover.ts` | **Create** | BRC-261 vendor-neutral discovery (`brc100:requestWallet`/`announceWallet`, configurable XDM `trustedParentOrigins`, lazy `localhost:2121`/`:3321`/`:3301` probing on click, neutral ranking). |
| `packages/brc100-connect/src/protocol.ts` | **Create** | BRC-262 wire protocol (`brc100-pair://` + configurable HTTPS universal link host, configurable relay URL with `/.well-known/brc100-relay` discovery, wire-compatible ECDH/HKDF/AES-GCM/`wcv: 2`, dual `#brc100=ok` & `#bwx=ok` return fragment parser). |
| `packages/brc100-connect/src/pair.ts` | **Create** | Browser-side E2EE pairing `WalletInterface` adapter: QR + same-device deep-link, `onWake` iOS Safari tab-freeze recovery, `resumeReturnedPairing()`, provisional fragment confirmation, `READ_ONLY` resend safety, and `REPAIR_NEEDED` claim-refusal detection. |
| `packages/brc100-connect/src/identity.ts` | **Create** | BRC-263 client sign-in (`signInWithWallet`, folded single-tap sign-in, automatic fallback to legacy `bwallet-v1` only when explicitly enabled by app). |
| `packages/brc100-connect/src/server.ts` | **Create** | BRC-263 server verifier (`createIdentityChallenge`, `verifyIdentityProof`, `NonceStore` with `memoryStore`/`redisStore`/`pgStore`, HMAC-SHA256 `signSession`/`verifySession`/`serializeCookie`, `linkIdentity`/`signInOrLink`). |
| `packages/brc100-connect/src/react.tsx` & `src/element.ts` | **Create** | Drop-in `<ConnectButton />` / `<brc100-connect>` modal: neutral wallet picker, QR code + 4-digit SAS + copyable `brc100-pair://` link, automatic mobile same-device deep-link button, and auto-resume on return tab load. |

---

## 6. Verification & Acceptance Plan (Wave 2)

1. **Crypto & wire interoperability vectors:** Deterministic test suite proving `packages/brc100-connect/src/protocol.ts`, `src/wallet/pairingProtocol.ts`, `native-desktop/.../pairing_relay.rs`, and `@bwalletx/connect/src/protocol.ts` derive bit-identical AES keys, 4-digit SAS codes, `walletClaimV1`, `sessionWalletClaimV2`, and decrypt each other's sealed frames.
2. **Relay conformance suite (`BRC-CLOUD`):** Run the exact same WebSocket conformance suite against both the Cloudflare Worker `PairingChannel` DO and Rust `brc-server` verifying `wc` hijack rejection, `wcv: 2` upgrade, `verifiedOrigin` injection, 64-frame offline buffering, and 1 MiB frame limit.
3. **Rust vs TS `walletIdentityProof` parity:** Shared JSON fixture suite run in both `vitest` (`src/wallet/walletIdentityProof.test.ts`) and `cargo test` (`wallet_identity_proof.rs` + `brc100_native.rs`) verifying v2 open domain, v1 legacy domain, origin mismatch rejection, expired/future timestamp rejection, and non-canonical JSON rejection.
4. **iOS Safari & remote web app E2E:**
   - Remote desktop browser -> QR scan in HandCash Mobile -> verify 4-digit SAS -> BRC-263 SSO + `createAction` payment.
   - Same-phone iOS Safari -> tap Connect -> Universal Link opens HandCash Mobile -> single-tap Connect & Sign-in -> Safari returns to `<ret>#brc100=ok&...` (new tab) -> `resumeReturnedPairing()` confirms via relay `hello`, verifies folded BRC-263 signature on server, and establishes session cookie.
   - Cross-wallet test: `@bwalletx/connect` v0.9.3 demo site pairing with HandCash Mobile over `BRC-CLOUD` relay, and `@brc100/connect` demo site pairing with bWalletX.
