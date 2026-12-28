# Enclave Recovery: Implementation Plan, Alternatives & Costs

Status: decision & planning document (no code). Companion to [`docs/enclave-recovery.md`](./enclave-recovery.md).

This document evaluates what it takes—in engineering time, ongoing infrastructure, operational risk, and legal exposure—to ship effortless non-custodial wallet recovery for HandCash. It compares four architectures side by side (progressive passkey + blind slice, user-only distributed variants, dual attested enclaves, and full TSS/MPC), specifies the top-to-bottom UX and cryptographic slice lifecycle for the recommended model, and concludes with a concrete **Executive Recommendation**, **v1 roadmap**, and **cost summary**.

## 1. Existing building blocks in the repo

Both `HANDCASH-DESKTOP` and `BRC-CLOUD` already contain most of the cryptographic and transport plumbing needed for distributed BRC-140 recovery:

| Component | Location | Current state |
| --- | --- | --- |
| BRC-140 split, rebuild & polynomial extension | `native-desktop/crates/handcash-primitives/src/brc140.rs` (`create_brc140_shares`, `recover_root_key_from_brc140_shares`, `extend_brc140_shares`) | Shipped in pure Rust; supports 2-of-2, 2-of-3, and extending existing polynomials without re-issuing saved slices |
| Onboarding deferred backup hook | `native-desktop/crates/handcash-app/src/native_ui/auth.rs` (`DeferOnboardBackup`) | Shipped; removes Day-1 24-word wall but currently leaves deferred users with no off-device key recovery |
| Second-device pairing & sign-in | `native-desktop/crates/handcash-app/src/scan_login.rs`, `DeviceHandoff`, `BRC-CLOUD/src/deviceSignin.js` | Shipped; separates fast device-approved sign-in from disaster recovery |
| Contact sealing & messagebox | BRC-78 sealing + BRC-33 messagebox (`handcash-app` / `BRC-CLOUD`) | Shipped; reusable for sealed trusted-contact slice delivery and quiet liveness pings |
| Vault root key rotation | [`docs/specs/vault-rotation.md`](./specs/vault-rotation.md) | Foundation implemented; moves funds to a fresh master key after recovery or security upgrade |
| Cloudflare Workers + D1/KV runtime | `BRC-CLOUD/wrangler.jsonc` (`PUBLIC_BASE: https://handcash.io/services`) | Live in production; already hosts email OTP (`src/emailOtp.js`, `src/otpChallenges.js`) and device sign-in |
| BRC-154 prototype & signed release helpers | `BRC-CLOUD/src/trustholder.mjs`, `BRC-CLOUD/workers/brc250-google/src/protocol.js` | Prototype disabled (`ENABLE_LEGACY_TRUSTHOLDERS: false`); `verifyRequestSignature`, `used_nonces`, `sealToPublicKey`, and wait/presence/refuse logic are directly reusable |

## 2. Architecture & cost comparison

| Option | Recovery split & custody posture | Day-1 sign-up & everyday UX | Eng effort | Monthly infra (Launch → 100k → 1M wallets) | One-time audit / legal | Primary risk |
| --- | --- | --- | --- | --- | --- | --- |
| **A. Progressive passkey + blind slice (Recommended v1)** | Day 1: **2-of-2** (user passkey/OS keychain or cloud password manager + 1 blind slice on `BRC-CLOUD`). Hardens to **2-of-3** via 2nd device or trusted contact (optional 0-HandCash). **HandCash never holds threshold.** | Seamless Day-1 sign-up (1 biometric/passkey tap, zero 24-word wall); zero overhead on spends; instant 2nd-device sign-in; minutes-to-7d recovery by tier | **4–6 eng-weeks** | **~$5 → ~$25 → ~$100/mo** (rides existing Cloudflare Workers + D1 + email alerts) | **$5k–$15k** (targeted crypto/protocol review; clear non-custodial posture) | Day-1 2-of-2 has no spare 3rd slice until user adds a 2nd device/contact; must enforce provider separation |
| **B. Pure user-only distributed (devices / password mgr / threshold social)** | **2-of-3** or **3-of-5** across user devices, cloud/password manager, or trusted contacts. **HandCash holds 0 slices.** | High friction on Day 1 (needs 2nd device, manual setup, or social guardians before protection starts); great Tier 2/3 upgrade | **3–5 eng-weeks** (largely overlaps Option A Stage 1–2) | **~$0–$10/mo** (BRC-33 relay traffic only) | **~$0–$5k** | Poor Day-1 completion rate; single-device newcomers remain unprotected |
| **C. Dual attested enclaves (HandCash + Haste, Nitro/TDX)** | **2-of-3** (HandCash enclave + Haste enclave + local keychain). **Two service operators together hold threshold.** | Effortless Day 1 even without OS cloud/password manager; 7-day wait on recovery; zero spend overhead | **14–22 eng-weeks** | **$500–$1,200+/mo** baseline (2 operators × HA Nitro/TDX VMs + ALB + KMS + staging + monitoring) + Haste ops/SLA | **$40k–$100k+** (external enclave/attestation audit + cross-jurisdiction custody counsel) | Heavy ops burden (reproducible builds, attestation rotation, key migration ceremonies) + unresolved legal question on two operator enclaves at threshold |
| **D. Full threshold signing (TSS / MPC: GG20 / CGGMP21 / FROST)** | Key never reconstructed; every signature runs interactive MPC between device + service co-signer(s) | Seamless Day 1, but adds online latency/availability dependency to daily spends and breaks simple local BRC-100/BRC-29/multichain signing | **24–40+ eng-weeks** | **$1,000–$3,000+/mo** baseline (multi-region HA co-signers + HSM/KMS + low-latency state sync) | **$75k–$150k+** (specialized MPC protocol & implementation audit + regulatory review) | Severe cryptographic complexity, continuous co-signer uptime dependency, incompatible with offline/local-first BRC-100 architecture |

## 3. Detailed cost & implementation analysis of deferred options

### Why defer custom attested enclaves (AWS Nitro / Intel TDX)

The design in [`docs/enclave-recovery.md`](./enclave-recovery.md) is sound for a specific edge case—a single-device user with no trusted contacts, no password manager, and total loss of their Apple/Google cloud account—but shipping it as v1 carries disproportionate cost and schedule risk:

- **Infrastructure & partner overhead:** Running HA confidential compute across two independent operators (HandCash + Haste) requires at minimum 2× production enclaves + 1× staging per operator (e.g., AWS `c6i.xlarge`/`m6i.xlarge` for Nitro Enclaves or GCP/Azure Intel TDX confidential VMs), load balancers, KMS/key-sealing policies, observability, and an operating agreement with Haste. Baseline hosting alone starts around **$500–$1,200/month** before partner fees or engineering on-call time.
- **Engineering complexity (14–22 weeks):** Reproducible enclave image pipeline, BSV on-chain measurement publication, Rust client attestation verifier (`COSE_Sign1` / Nitro PCRs or TDX quote verification), attested key-migration ceremonies across enclave upgrades, on-chain release/cancel transaction logging, and dual-operator failure handling (e.g., mismatched wait timers or one operator down).
- **Legal gate:** Because HandCash's enclave and Haste's enclave together reach the 2-of-2 recovery threshold, external counsel must clear whether two contracted operators jointly holding threshold triggers custodial/money-transmitter obligations across target jurisdictions before launch.
- **Incremental path later:** Because the v1 blind-slice protocol uses standard BRC-140 + BRC-154, HandCash can move its **single** blind slice into a Nitro/TDX enclave in Phase 2A to harden against database leaks/insiders—with zero client protocol break and zero dual-operator custody issue—and only add a second enclave operator (Phase 2B) if real user loss data justifies it.

### Why defer full threshold signing (TSS / MPC)

TSS/MPC solves a different problem (**active transaction co-signing and policy enforcement**) than HandCash's recovery goal (**disaster recovery when all devices are lost**):

- **Architectural mismatch:** HandCash Desktop and Mobile rely on fast, local-first signing for BRC-100 app calls, BRC-29 P2P derivations, BRC-150/BNT/IPT transfers, and multichain wallets (`BIP-32/44/84`, `SLIP-0010`, `HCX1`/`HDP2`). Replacing local signing with interactive MPC rounds adds network latency, failure modes during offline/poor connectivity, and complex key-derivation constraints (especially across secp256k1 + Ed25519 chains).
- **Cost & audit burden:** Production MPC requires battle-tested protocol libraries, high-availability low-latency co-signer clusters, strict replay/abort handling, and a **$75k–$150k+** specialized cryptographic audit—easily 5–10× the total v1 cost of BRC-140 recovery.

## 4. How progressive passkey + blind-slice preserves seamless sign-up & everyday convenience

### Day 1: effortless 2-of-2 (non-custodial from second zero)

1. User signs up with handle/email and a single OS biometric/passkey confirmation—**no 24-word seed phrase wall and no manual copy-paste**.
2. The client generates the vault root key locally and splits it **2-of-2** with `create_brc140_shares(root_key, 2, 2)`:
   - **Slice 1 (user-controlled):** Saved automatically via WebAuthn passkey (PRF-wrapped in OS cloud / iCloud Keychain / Android Block Store) or saved into the user's synced cloud password manager (Apple Passwords, Google Password Manager, 1Password, Bitwarden, KeePassXC—giving Linux desktop full parity where WebAuthn PRF is absent).
   - **Slice 2 (HandCash blind slice):** Uploaded over BRC-154 to `BRC-CLOUD`, stored encrypted at rest, and released only after an independent auth check (strictly separated from Slice 1's cloud provider), alerts to all signed-in devices + email, and a cancellable wait.
3. **Custody invariant:** HandCash holds `1` of `2` required slices. Even a full compromise of `BRC-CLOUD` yields zero usable keys. HandCash never uses a "temporary custodial" Day-1 mode.

### Progressive hardening to 2-of-3 (and 0-HandCash Vault Mode)

A Day-1 2-of-2 split is non-custodial and frictionless, but has no spare 3rd slice if the user loses both their passkey/password-manager account and access to HandCash's slice. As balances or asset value grow, the app quietly prompts non-blocking upgrades:

- **Stage 1 (first real funds, e.g., > $25–$50, or 2nd device available):** Extend the active threshold-2 polynomial via `extend_brc140_shares` to **2-of-3** by placing Slice 3 on a **second signed-in device** (10-second QR pair via `DeviceHandoff` / `scan_login`) or a **second independent password manager / offline copy**. No earlier slice needs to be touched.
- **Stage 2 (meaningful savings, e.g., > $250–$1,000):** Offer 1-tap **trusted contact** slice placement (BRC-78 sealed over BRC-33 messagebox) and a 1-click **Remove HandCash slice** option (re-splits 2-of-3 across user passkey/cloud + second device + trusted contact/offline, deleting HandCash's blind slice so HandCash holds `0`).
- **Stage 3 (vault / high-value mode):** Guided vault root key rotation ([`docs/specs/vault-rotation.md`](./specs/vault-rotation.md)) onto a fresh master key with offline/hardware 2-of-3 or 3-of-5 slices, curing any historical cloud sync exposure.

### Everyday convenience guarantees

- **Zero spend-path overhead:** Daily payments, token/item transfers, and BRC-100 app calls sign locally with zero network round-trips to recovery services, passkeys, or guardians.
- **Fast new-device sign-in:** Adding a laptop or phone uses existing-device approval (`scan_login` / `deviceSignin`), taking seconds and bypassing recovery entirely.
- **Fast recovery where safe:** Recovering with two user-controlled factors (e.g., passkey/password manager + 2nd device or trusted contact) completes in minutes; the cancellable wait applies only when requesting HandCash's service-held blind slice.

---

## 5. Top-to-Bottom Frictionless UX Specification

This section defines the end-to-end user flows, Aeon screen states, cryptographic slice lifecycle, and failure modes for the recommended **progressive passkey + blind-slice** model. Every screen flow maps to an explicit statechart (no ad-hoc boolean flags) and reuses `handcash-primitives::brc140` + `BRC-CLOUD` BRC-154/BRC-33/OTP primitives.

### Cryptographic slice lifecycle overview

```
Day 1 (2-of-2):     root_key ─► create_brc140_shares(t=2, n=2) ─► [S1: Passkey/Cloud, S2: BRC-CLOUD blind]
Balance trigger:    [S1, S2] ─► extend_brc140_shares(n=3)      ─► [S1, S2, S3: 2nd Device / File / Contact]
Optional 0-HC:      root_key ─► create_brc140_shares(t=2, n=3) ─► [S1', S3', S4'] + DELETE S2 on BRC-CLOUD
High-value / leak:  oldMaster ─► docs/specs/vault-rotation.md  ─► newMaster (fresh cold/hardware slices)
```

- **Format:** Each slice is a standard BRC-140 string `x.y.threshold.integrity` over secp256k1 `GF(p)`, where `threshold = 2` and `integrity` is the key-integrity tag binding all slices to the same wallet.
- **Non-disruptive upgrade:** `extend_brc140_shares` evaluates the **same degree-1 polynomial** at a fresh random `x3`. Upgrading from 2-of-2 to 2-of-3 never invalidates or forces re-saving `S1` or `S2`.

---

### 5.1 Flow 1 — Day-One Sign-Up (Zero Seed Phrases, 2-of-2)

**Goal:** New user goes from install to a funded, non-custodial wallet in ~15 seconds with zero 24-word walls.

**Statechart:** `idle → accountAuth → passkeyPrompt → splittingAndSealing → enrollingBlindSlice → ready` (failure branches: `passkeyCancelled`, `prfUnsupportedFallback`, `enrollDeferred`).

1. **Account & handle (`accountAuth`):**
   - User enters email (verified by 6-digit OTP via `BRC-CLOUD/src/emailOtp.js`) or signs in with Apple/Google OAuth to claim their `$handle` and register an alert email.
   - *Boundary:* Email/OAuth establishes handle identity and alert routing only—it never sees or wraps the wallet root key.
2. **Single biometric/passkey tap (`passkeyPrompt`):**
   - Screen copy: *"Protect your wallet with Face ID / Passkey — no recovery phrase needed."*
   - Client invokes WebAuthn `create` (or native Apple `ASAuthorization` / Android Credential Manager) with the **`prf` extension** enabled using deterministic salt `SHA-256("handcash:brc140:slice1:v1" || authority_pub_key)`.
   - The passkey syncs automatically via **iCloud Keychain** (Apple) or **Google Password Manager** (Android/Chrome).
3. **Local key generation & Slice 1 sealing (`splittingAndSealing`):**
   - Client generates 256-bit `root_key` locally, derives `authority_pub_key`, and splits `create_brc140_shares(root_key, 2, 2)` → `(S1, S2)`.
   - Client derives wrapping key `K_prf = HKDF-SHA256(ikm = prf_output, salt = authority_pub_key, info = "handcash-slice1-aesgcm-v1")`, encrypts `S1` with AES-256-GCM (`ct_S1`, 96-bit random nonce, AAD = `authority_pub_key || credential_id || integrity`), and stores `ct_S1` in the user's synced cloud/credential store (iCloud CloudKit private DB / Android Block Store + Drive `appDataFolder`, or passkey `largeBlob` where available).
   - Client seals `root_key` in the device's OS hardware keychain for instant offline daily signing.
4. **Blind Slice 2 enrollment (`enrollingBlindSlice → ready`):**
   - Client sends a signed `POST /share/enroll` (BRC-154, authenticated with `verifyRequestSignature` + single-use nonce) containing `S2`, `integrity`, `authority_pub_key`, `slice1_provider_hint` (e.g., `apple-icloud`, `google-pm`, `password-manager`), and alert email.
   - `BRC-CLOUD` seals `S2` under its server encryption key before writing to D1 (never plaintext), stores only HMAC-keyed lookup hashes for email/authority key, enforces **max 1 share per account**, and returns `{ enrolledAt, version }`.
   - Client zeroizes `S1`, `S2`, and `K_prf` from RAM, records local status `{ threshold: 2, total: 2, holders: [passkey, handcash] }`, and lands on the Dashboard.

**Day-1 edge cases:**
- *Passkey prompt dismissed:* Never silently enroll `S2` without confirmed `S1` storage. Offer: retry Face ID/passkey, save `S1` to a password manager (Flow 5.5 fallback), or switch to manual slices / 24-word phrase.
- *Offline or `BRC-CLOUD` timeout on `enroll`:* Wallet opens normally; `S2` remains sealed locally in durable storage with a calm Dashboard banner (`"Finish backup sync"`) that retries `POST /share/enroll` automatically once online and wipes the staged copy on 200 OK.
- *Same-ecosystem warning (Android Google Password Manager + Gmail):* Enrollment still succeeds for frictionless Day 1, but flags `same_provider_overlap = true` so the client surfaces the Stage 1 2-of-3 nudge early (at first deposit) and enforces the full wait + device alert on recovery.

---

### 5.2 Flow 2 — Lost Phone Recovery in the Same Ecosystem (Email OTP + Synced Passkey)

**Goal:** User buys a replacement iPhone (or Android phone) signed into the same Apple ID / Google account and recovers with zero seed phrases.

**Statechart:** `idle → emailChallenge → otpVerified → passkeyAssert → unsealingSlice1 → requestingSlice2 → [waiting | released] → reconstructing → recomposing → complete`.

1. **Start & email OTP (`emailChallenge → otpVerified`):**
   - User taps **"Sign in / Recover wallet"** and enters email or `$handle`.
   - New device generates a fresh ephemeral release keypair `(pk_rec, sk_rec)`.
   - `BRC-CLOUD` sends a 6-digit OTP (`emailOtp.js` / `otpChallenges.js`), verifies the code, and binds the short-lived recovery session to `pk_rec`.
2. **Synced passkey assertion (`passkeyAssert → unsealingSlice1`):**
   - One Face ID / Touch ID / biometric tap invokes WebAuthn `get` with `prf` on the synced passkey from iCloud Keychain / Google Password Manager.
   - Client re-derives `K_prf`, fetches `ct_S1` from the user's cloud/keychain store, decrypts `S1`, and validates its BRC-140 format and `integrity` tag locally before touching `BRC-CLOUD` for release.
3. **Blind Slice 2 release (`requestingSlice2 → [waiting | released]`):**
   - Client submits signed `POST /share/retrieve` carrying `pk_rec`, the verified OTP session, and `HMAC(integrity, session_nonce)` (proving possession of a matching wallet slice without disclosing `S1`).
   - `BRC-CLOUD` checks signed-in device presence (`deviceSignin`):
     - **Active device exists:** Alerts all signed-in devices (push + BRC-33) and alert email; an active device can approve instant handoff or tap **Cancel** (`POST /share/refuse`).
     - **No active device responds:** Sends alert email (*"Recovery started for your HandCash wallet — not you? Cancel"*) and applies the wait policy (fast release when `S1` and email use verified separate providers + no recent device activity; full cancellable wait—up to 7 days—when `same_provider_overlap = true` or user enabled Vault Wait).
   - When eligible, `BRC-CLOUD` seals `S2` to `pk_rec` (`sealToPublicKey`: ECDH + HKDF + AES-GCM) and marks the release token consumed (`UPDATE ... WHERE state = 'pending'`).
4. **Local reconstruction & history recompose (`reconstructing → recomposing → complete`):**
   - Client unseals `S2` with `sk_rec`, calls `recover_root_key_from_brc140_shares([S1, S2])`, verifies `integrity` and `authority_pub_key`, zeroizes ephemeral memory, stores `root_key` in the new device's OS keychain, and runs `recomposeWallet` (encrypted BRC-39 history → chain ingest).
   - Activity records a permanent row (`"Wallet recovered on <device>"`) with timestamp and method.

**Edge cases:**
- *Unauthorized recovery attempt:* Surviving phone receives immediate alert + email cancel link; 1 tap calls `POST /share/refuse`, permanently aborting the request and burning `pk_rec`.
- *Corrupted or missing `ct_S1`:* AEAD verification fails locally; UI does not waste the release wait and immediately offers Flow 5.4 (Slice 3) or manual slice/phrase restore.

---

### 5.3 Flow 3 — Balance-Triggered Progressive Hardening (2-of-2 → 2-of-3)

**Goal:** Close the Day-1 2-of-2 redundancy gap automatically once the wallet holds real value, without ever interrupting sign-up or payments.

**Trigger rules:**
- Evaluated locally after confirmed/settled balance updates when `total_shares == 2`.
- **Soft prompt:** First meaningful balance (**≥ $25–$50 USD equivalent**, or first collectable/token received, or immediately on first deposit if `same_provider_overlap == true`).
- **Stronger reminder:** Balance **≥ $250–$1,000 USD equivalent**.
- Rendered as a calm, non-blocking Home card (dismissible / snoozable for 7 days; never blocks spends or receives):
  > *"Your wallet holds $64. Add a 3rd backup slice in 10 seconds so you can recover even if you lose your Apple/Google account."*
  > **[Add 3rd slice]** · [Later]

**Statechart:** `prompted → chooseSlice3 → [pairSecondDevice | exportCloudOrManagerFile | sendToTrustedContact] → extendingPolynomial → verifyingReceipt → hardened_2of3`.

1. **Option A — Second device (10-second QR pair):**
   - Opens `DeviceHandoff` / `scan_login` QR flow on the user's laptop, tablet, or spare phone.
   - Primary device runs `extend_brc140_shares(root_key, [S1, S2], 3)` → `S3`, delivers `S3` sealed to the paired device's key, and transitions to `hardened_2of3` upon signed storage ACK. (Bonus: everyday single-device loss is now instant via device sign-in.)
2. **Option B — Personal cloud or password-manager recovery file:**
   - Primary device runs `extend_brc140_shares` → `S3`, presents a 1-tap export (`handcash-slice-3-<integrity>.txt`) or 60-second TTL copy for 1Password, Bitwarden, Proton Drive, or USB/paper.
   - Requires a lightweight confirmation (saved-file callback or last-4-character check) before marking `S3` active.
3. **Option C — Trusted HandCash contact (social guardian):**
   - User picks a contact (partner, family member, close friend) from their HandCash contact list.
   - Primary device runs `extend_brc140_shares` → `S3`, wraps `S3` in a BRC-78 sealed guardian envelope addressed to the contact's identity key, and sends it over BRC-33 messagebox (or in-person QR).
   - The contact's wallet stores the opaque blob automatically (zero visibility into `S3` or balance) and returns a signed storage receipt ACK.

**Key cryptographic property:** Because `S3` lies on the existing degree-1 polynomial, **`S1` and `S2` remain untouched**—zero re-enrollment with Apple/Google or `BRC-CLOUD`. Once `total_shares >= 3` with ≥2 user-controlled slices, Settings → HandCash Recovery also unlocks a 1-click **"Remove HandCash slice"** action (re-splits `2-of-3` on a fresh polynomial across user-only slices and calls `POST /share/delete` on `BRC-CLOUD`).

---

### 5.4 Flow 4 — Cross-OS Switch or Apple/Google Account Loss Recovery (Slice 3 + Blind Slice 2)

**Goal:** User switches from iOS to Android/Linux, or permanently loses their Apple ID / Google account along with their phone (`S1` is permanently unavailable).

**Statechart:** `idle → selectRecoveryMethod → acquireSlice3 → emailChallenge → waitingForSlice2 → reconstructing → rotateSlices → complete`.

1. **Choose fallback (`selectRecoveryMethod`):** User taps **"Recover wallet" → "Lost passkey or switched platform"**.
2. **Acquire Slice 3 (`acquireSlice3`):**
   - *Second device:* Scan QR on the surviving laptop/tablet. (If the 2nd device has the full unlocked wallet, normal `DeviceHandoff` completes in seconds without needing `S2`; if it holds only `S3`, it transfers `S3` sealed to `pk_rec`.)
   - *Password-manager / cloud file:* Paste or select `handcash-slice-3-*.txt`; client validates BRC-140 format and extracts `integrity` locally.
   - *Trusted HandCash contact:* New device sends a BRC-33 guardian release request showing a 6-word verbal check code. User calls or meets the guardian, verifies the code out-of-band, and the guardian taps **Approve release**; guardian's app seals `S3` to `pk_rec` and sends it back.
3. **Retrieve blind Slice 2 (`emailChallenge → waitingForSlice2`):**
   - User completes email OTP on `BRC-CLOUD` and submits signed `POST /share/retrieve` with `pk_rec` and `HMAC(integrity, session_nonce)`.
   - `BRC-CLOUD` alerts all known devices + alert email and enforces the full cancellable wait (default 7 days, since no synced passkey assertion is present), then returns `S2` sealed to `pk_rec`.
4. **Reconstruct & re-key slices on the new OS (`reconstructing → rotateSlices → complete`):**
   - Client unseals `S2`, calls `recover_root_key_from_brc140_shares([S3, S2])`, verifies `integrity`, seals `root_key` locally, and recomposes BRC-39 history.
   - Client immediately guides the user to enroll a **new passkey on the new OS** and rotates to a **fresh 2-of-3 polynomial** (`create_brc140_shares(root_key, 2, 3)` → new `S1'`, `POST /share/rotate` for `S2'`, updated `S3'`) so the orphaned old `S1` cannot combine with future slices.
   - If the old Apple/Google account may have been **compromised** (not just locked out), UI prominently recommends **Vault Root Key Rotation** ([`docs/specs/vault-rotation.md`](./specs/vault-rotation.md)) to sweep funds onto a new master key.

**Edge case — lost Apple/Google account was also the alert inbox:**
- If the user loses `alice@gmail.com` *and* had `S1` in Google Password Manager, they cannot complete Gmail OTP to fetch `S2`.
- Mitigation: (1) Settings and Stage 1 actively encourage setting a non-Google/non-Apple alert email or adding a 2nd user factor; (2) users who have **any two user-controlled factors** (e.g., 2nd device + trusted contact, or password manager + trusted contact) bypass `BRC-CLOUD` completely and recover offline in minutes.

---

### 5.5 Operator Boundary & Failure Modes

#### 1. Devices & browsers without WebAuthn Passkey PRF
Linux desktops (`handcash-aeon`), older Android builds, and certain browsers lack WebAuthn `prf` support. The client probes capability explicitly and never silently downgrades to plaintext cloud storage or HandCash custody:

| Fallback tier | Mechanism | Custody & security posture |
| --- | --- | --- |
| **Fallback 1 (Linux / Desktop default): Pair from Mobile** | Scan QR (`scan_login` / `DeviceHandoff`) from an existing iOS/Android HandCash install | Inherits existing wallet & recovery setup; no desktop PRF needed |
| **Fallback 2: Password manager / local file (`S1`) + `BRC-CLOUD` (`S2`)** | 1-click copy (60s TTL clipboard clear) or `.txt` export of `S1` into Bitwarden, 1Password, KeePassXC, or Apple Passwords | Full 2-of-2 non-custodial parity across all OSes |
| **Fallback 3: Recovery passphrase + rate-limited OPRF** | User-chosen passphrase/PIN stretched with Argon2id plus a server-rate-limited OPRF salt (`BRC-CLOUD`) wraps `ct_S1` in user cloud | Prevents offline brute-force of a short PIN if the cloud blob leaks while keeping `S1` opaque to HandCash |
| **Fallback 4: Manual self-managed slices / 24-word phrase** | Existing `handcash-primitives::brc140` 2-of-3 manual flow or BRC-157 phrase | Zero service dependency; always available |

#### 2. Email OTP rate-limiting, replay & anti-abuse controls
Reuses `BRC-CLOUD/src/emailOtp.js`, `src/otpChallenges.js`, and `workers/brc250-google/src/index.js` guards:

- **Storage & TTL:** 6-digit OTPs stored only as keyed SHA-256 hashes with a strict **10-minute TTL** (never logged or stored plaintext).
- **Tight rate limits:** Max **5 verification attempts** per challenge (burns immediately on 5th miss), max **3 sends per 10 minutes** per account, plus Cloudflare `LOGIN_LIMITER` IP/subnet throttling and exponential backoff.
- **Anti-enumeration:** Identical HTTP response and constant-time digest checks regardless of whether an email holds a blind slice.
- **Replay & double-release prevention:** Signed BRC-154 requests checked against `used_nonces`, and release transitions guarded by atomic `UPDATE ... WHERE state = 'pending'` so a release key `pk_rec` works at most once.
- **Abuse alerting & freeze:** Repeated failed OTP attempts or unauthorized `retrieve` calls push an immediate alert to all signed-in devices + alert email with a 1-tap **"Freeze recovery for 30 days"** switch.

#### 3. Proving HandCash can NEVER spend or recover with Slice 2 alone
- **Information-theoretic secrecy:** In BRC-140 (Shamir Secret Sharing over secp256k1 `GF(p)`), `S2 = (x2, y2)` is one point on a degree-1 line `f(x) = root_key + a1·x (mod n)` with uniformly random device-generated `a1`. Every possible 256-bit private key `k'` corresponds to a valid line through `(x2, y2)`, so `S2` reveals **0 bits** of `root_key` even to an adversary with infinite compute.
- **Hard 1-share-per-account invariant:** `BRC-CLOUD` D1 enforces `PRIMARY KEY (account_hmac)`—storing a new share rotates/overwrites rather than accumulating. The open-source Rust client (`handcash-primitives::brc140` + `handcash-app`) enforces that at most one share with `threshold >= 2` is ever transmitted to a given host origin, backed by automated unit/integration tests.
- **Strict spend-path isolation:** `BRC-CLOUD` never receives `root_key`, `S1`, `S3`, `K_prf`, BRC-39 decryption keys, or signing requests. Compromise of `BRC-CLOUD`'s database and worker secrets exposes only encrypted single shares (`1 < 2`)—useless for spending or recovery.
- **Independent verification:** Because the desktop/mobile client is auditable Rust and `S2` uses the standard BRC-140 format, any auditor can inspect network payloads and verify that only one valid `threshold >= 2` share ever leaves the device to HandCash.

#### 4. Additional operational failure modes

| Failure scenario | Impact | Recovery / mitigation |
| --- | --- | --- |
| **`BRC-CLOUD` temporarily down** | Zero impact on daily spends, receives, or BRC-100 apps | Local keys sign normally; 2-of-3 users with 2 user factors can even recover while `BRC-CLOUD` is offline |
| **`BRC-CLOUD` permanently shut down** | Day-1 2-of-2 users keep full custody on their active device; 2-of-3 users recover without HandCash | Active devices re-split immediately (`create_brc140_shares`) to self-managed slices or another BRC-154 host; 2-of-3 users recover with `S1 + S3` |
| **Day-1 2-of-2 user loses phone AND Apple/Google account before Stage 1** | Unrecoverable (by design—HandCash cannot unilaterally rescue) | Clearly stated during onboarding and drives the automatic Stage 1 nudge at $25–$50 |
| **Trusted contact deletes app / loses phone** | `S3` becomes stale while `S1 + S2` remain intact | Quiet monthly BRC-33 liveness ping detects unresponsive guardian after 30 days and prompts a 1-tap replacement via `extend_brc140_shares` |

---

## 6. Executive Recommendation

**Choose progressive passkey + blind-slice recovery (BRC-140 + BRC-154 on `BRC-CLOUD`) as HandCash's primary v1 shipping path.**

- **Day-1 default (2-of-2):** Place **Slice 1** in the user's passkey/OS keychain or synced cloud password manager and **Slice 2** as a single **blind slice on HandCash `BRC-CLOUD`**. Sign-up remains one effortless tap with no 24-word wall, while **HandCash alone is never custodial** (`1 < 2` threshold from wallet creation onward).
- **Progressive hardening (2-of-3 and beyond):** Automatically prompt users as balances grow to extend their split to **2-of-3** (using existing `extend_brc140_shares`) via a **second device** or a **trusted contact**—closing the 2-of-2 redundancy gap and letting security-conscious users drop HandCash's blind slice altogether (`0` HandCash slices) or rotate to a cold vault root key.
- **Defer custom attested enclaves (AWS Nitro / Intel TDX) to Phase 2:** Do not block v1 on confidential VM fleets, reproducible enclave builds, Rust attestation verifiers, on-chain release logging, Haste operating agreements, or two-operator custody counsel. Revisit Nitro/TDX later first to harden HandCash's single blind slice (Phase 2A) and only add a second enclave operator (Phase 2B) if counsel approves and user data shows meaningful loss of OS cloud/password-manager accounts.
- **Defer full threshold signing (TSS / MPC) indefinitely for consumer recovery:** MPC solves continuous multi-party spend co-signing, not disaster recovery. Its high engineering cost (24–40+ weeks), ongoing HA co-signer infra ($1k–$3k+/mo), $75k–$150k+ audit cost, and friction against local-first BRC-100/multichain signing are unjustified for HandCash's consumer wallet.

### Concise v1 implementation roadmap (4–6 weeks)

| Phase | Timing | Scope & deliverables |
| --- | --- | --- |
| **Milestone 1: BRC-154 blind-slice service (`BRC-CLOUD`)** | Weeks 1–2 | Upgrade `BRC-CLOUD/src/trustholder.mjs` to published BRC-154 routes (`POST /share/enroll`, `/retrieve`, `/rotate`, `/delete`) backed by Cloudflare D1 (encrypted share column, HMAC keyed lookups, `verifyRequestSignature` + `used_nonces`, `sealToPublicKey`). Enforce max 1 share/account, provider-separation checks, email + BRC-33 device alerts, and cancellable wait. |
| **Milestone 2: Day-1 2-of-2 enrollment & restore (Desktop & Mobile)** | Weeks 2–4 | Wire `create_brc140_shares(..., 2, 2)` into sign-up: Slice 1 to WebAuthn passkey PRF / OS keychain or password-manager export (Linux/fallback), Slice 2 to HandCash BRC-154. Replace legacy placeholder in Settings → HandCash Recovery with live status, recovery progress on Activity, and cancel controls. |
| **Milestone 3: Progressive 2-of-3 hardening** | Weeks 4–5 | Add balance/asset-triggered non-blocking nudges to extend 2-of-2 → 2-of-3 via `extend_brc140_shares`: 10-second second-device slice via `DeviceHandoff` / `scan_login` and 1-tap trusted-contact slice via BRC-78 + BRC-33 messagebox, plus 1-click **Remove HandCash slice** re-split. |
| **Milestone 4: Security review, tests & legacy Google sunset** | Week 6 | End-to-end recovery/cancel/provider-separation tests, targeted external protocol review, sunset `workers/brc250-google` (`lifecycle: sunset`), and guide enrolled legacy users to migrate + rotate keys. |

### Concise v1 cost summary (recommended passkey + blind-slice path)

| Cost category | v1 Passkey + Blind Slice | Deferred Dual Enclaves (for contrast) |
| --- | --- | --- |
| **Engineering effort** | **4–6 eng-weeks** (reuses Rust `brc140.rs`, `scan_login`, BRC-33/78, and `BRC-CLOUD` Workers/D1/OTP) | 14–22 eng-weeks |
| **Recurring infra (Launch / Beta)** | **~$5–$10/month** (existing Cloudflare Workers Paid + D1/KV free/included tiers + transactional email) | $500–$1,200+/month baseline (2× HA Nitro/TDX fleets + ALB + KMS + Haste) |
| **Recurring infra (100k–1M wallets)** | **~$25–$100/month** (~100 MB–1 GB D1 storage, low recovery QPS, alert/OTP emails) | $1,000–$2,500+/month + partner SLA |
| **One-time security / legal** | **$5k–$15k** (focused protocol/crypto review; HandCash holds `< threshold`, clear non-custodial posture) | $40k–$100k+ (enclave/attestation audit + multi-jurisdiction custody opinion) |
| **Ongoing ops burden** | **Minimal** (standard Cloudflare Worker deploys + D1 backups; no enclave ceremonies or partner coordination) | High (reproducible image signing, attestation rotation, key migration, two-operator on-call) |
