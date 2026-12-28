# Tiered Wallet Backup & Recovery Gradient — Architectural & Security Decision Audit

**Date:** 25 December 2026
**Scope:** `HANDCASH-DESKTOP` (pure-Rust `handcash-aeon` / `handcash-primitives` / `handcash-app` / `native-macos` / `mobile-android`), `HANDCASH-MOBILE` (`native-ios` / `native-android`), and `BRC-CLOUD` (`wrangler.jsonc`, `src/`, `workers/brc250-google/`, `migrations/`).
**Status:** Architecture, security, and product decision audit — **not legal advice or formal compliance clearance**. Companion to [`docs/enclave-recovery.md`](./enclave-recovery.md), [`docs/enclave-recovery-implementation-and-costs.md`](./enclave-recovery-implementation-and-costs.md), [`docs/specs/custody-and-sync.md`](./specs/custody-and-sync.md), and [`docs/specs/vault-rotation.md`](./specs/vault-rotation.md).

---

## 1. Executive Summary

HandCash needs a backup and recovery architecture that eliminates Day-1 seed-phrase abandonment without sliding into custody, creating an Apple/Google single-point-of-failure, or stranding Linux, Windows, and de-Googled Android users who lack synced passkeys.

Evaluating the three axes in scope — **(1) full multi-device distributed threshold slices**, **(2) cloud-assisted backups (iCloud / Google + HandCash Cloud slice)**, and **(3) non-passkey user tracks** — against what HandCash actually ships today yields five core conclusions:

1. **Today's shipping baseline has a stark coverage gap:** HandCash ships pure-Rust BRC-140 2-of-3 manual slices, 24-word BRC-157 phrases, device-to-device QR sign-in (`scan_login`), and encrypted BRC-39 history replication on `BRC-CLOUD`. It ships **zero** passkey/WebAuthn PRF code, **zero** iCloud/CloudKit or Google Drive/Block Store integration, and **zero** active server-side share vault (`ENABLE_LEGACY_TRUSTHOLDERS` is `false`; `brc250-google` `/v1/enroll` and `/v1/login/release` are retired with HTTP `410` due to single-provider Gmail collapse). Users who click `Set up keys later` (`DeferOnboardBackup`) currently have **no off-device key recovery at all**.
2. **Cloud-assisted 2-of-2 is viable only as a temporary Day-1 on-ramp — never a steady state:** Pairing one user-cloud slice (`S1`) with one blind HandCash slice (`S2`) achieves zero-seed-phrase onboarding while keeping HandCash strictly below threshold (`1 < 2`). However, **2-of-2 has zero redundancy**: losing *either* the Apple/Google account *or* HandCash permanently bricks recovery, and Gmail + Google Password Manager/Drive collapses 2-of-2 into a single Google compromise. Users must graduate rapidly to **2-of-3** (`extend_brc140_shares`) at first real value or second-device pair.
3. **Multi-device recovery must distinguish *full-vault peer devices* from *slice-only devices*:** In HandCash today, every signed-in device holds the complete `VaultMaster` to enable offline BRC-100 signing and cooperative BRC-249 account holding. Pure multi-device threshold slicing across a user's own devices cannot be a Day-1 default (most newcomers start on one device), and slice-only devices cannot sign offline; however, adding a 2nd/3rd device is the highest-leverage Tier 2/3 upgrade because it enables instant device-approved sign-in (`scan_login`) and eliminates vendor lock-in.
4. **Non-passkey users cannot be an afterthought bolted onto WebAuthn PRF:** Linux (`handcash-aeon`), Windows (unsynced Windows Hello), older mobile devices, and de-Googled Android lack reliable synced WebAuthn PRF. Attempting to force OS-cloud + PRF as the universal foundation will fracture the product. Non-passkey users split naturally into **technical users** (multi-device, password manager, FIDO2 `hmac-secret` key, or 0-HandCash 2-of-3) and **non-technical fallbacks** (user-chosen recovery passphrase/PIN stretched with Argon2id + server-rate-limited OPRF wrapping `S1`, plus `S2` on HandCash Cloud, graduating to a trusted contact or 2nd device).
5. **Key recovery without BRC-39 history recovery is incomplete for BSV:** Because BRC-29 managed change, counterparty BRC-29 receives, and BRC-150 provenance cannot be re-derived from the seed alone, every tier in the gradient must explicitly pair **Layer 1 (Key Custody Slices)** with **Layer 2 (Encrypted BRC-39 + `custody.journal` durability)**.

**Bottom-line recommendation:** Ship a **4-Tier Progressive Non-Custodial Gradient** over a single authenticated slice envelope (`HC-SLICE-v2` wrapping standard BRC-140), with **HandCash strictly optional and strictly below threshold (`<= 1` of `t >= 2`)**, mandatory **provider-separation enforcement**, aggressive **2-of-2 -> 2-of-3 graduation**, and **first-class non-passkey tracks** (password-manager / multi-device / FIDO2 for technical users; OPRF-hardened recovery secret + blind slice + trusted contact for non-technical users). Defer dual enclaves (HandCash + Haste) and reject MPC/TSS.

---

## 2. Ground Truth: What HandCash Actually Ships Today

Before designing new tiers, this audit verified what is live in source versus disabled or design-only across `HANDCASH-DESKTOP`, `HANDCASH-MOBILE`, and `BRC-CLOUD`.

### 2.1 Verified Shipping Components

| Component | Verified Source Location | Actual Behaviour Today |
| --- | --- | --- |
| **Vault encryption & key model** | `native-desktop/crates/handcash-primitives/src/vault.rs`, `keys.rs` | `VaultRecord` v3 uses a random 32-byte DEK (AES-256-GCM) wrapped by PBKDF2-HMAC-SHA256 (`210,000` iterations) and optional OS device unlock (`wraps.device`). `VaultMaster` is either `Brc157 { key_hex, entropy_length }` (24/12-word BIP-39 entropy deriving BRC-208 accounts `m/0'/n'` + BIP-44/84/SLIP-0010 multi-coin) or legacy `Brc42 { key_hex }`. |
| **BRC-140 Shamir Secret Sharing** | `native-desktop/crates/handcash-primitives/src/brc140.rs` | Pure-Rust Shamir over **secp256k1 base field `GF(p)`** (`k256::FieldElement`, `p = 2^256 - 2^32 - 977`), wire-compatible with `@bsv/sdk`. Format: `x.y.threshold.integrity` where `x, y` are Base58 field elements and `integrity` is 4-byte `HASH160(pubkey)[..4]`. Ships `create_brc140_shares`, `recover_root_key_from_brc140_shares_verified` (`HC-S02-01`), `extend_brc140_shares`, and device-local `seal_brc140_issued_set` (`handcash.brc140.issuedSet.v1:<ik>`, marked `DeviceOnly`). |
| **Onboarding & manual backup UI** | `native-desktop/crates/handcash-app/src/native_ui/auth.rs`, `panels.rs`, `platform.rs` | Defaults to `KeysBackupKind::Split` (manual 2-of-3 BRC-140 slices with hints: Email, Password Manager, USB/Paper/Device; `mailto:` carrying BRC-140 share material is blocked per `HC-S38-03`) or 24-word phrase. Includes `DeferOnboardBackup` ("Set up keys later"), leaving deferred installs with **local-only custody**. |
| **Local OS keychain sealing (strictly non-synced)** | `native-desktop/src/seal.rs`, `native-macos/.../KeychainSeal.swift`, `HANDCASH-MOBILE/native-ios/HandCashDeviceAuth.swift`, `HANDCASH-MOBILE/native-android/HandCashVaultSeal.java` & `HandCashDeviceAuth.java`, `mobile-android/.../data_extraction_rules.xml` | Every platform explicitly prevents cloud backup of local vault keys: macOS uses `kSecAttrAccessibleWhenUnlockedThisDeviceOnly`; iOS uses `kSecAttrAccessibleWhenPasscodeSetThisDeviceOnly` + `.userPresence`; Android uses StrongBox/TEE `AndroidKeyStore` (`handcash_vault_seal_v1` / `handcash_device_unlock_v3`) and `data_extraction_rules.xml` excludes all `cloud-backup` and `device-transfer` domains; Linux/Windows use machine-local `keyring` (`Secret Service` / `Credential Manager`). |
| **Device-to-device sign-in & LAN peer** | `native-desktop/crates/handcash-app/src/scan_login.rs`, `device_peer.rs`, `handcash-machines/src/device_backup.rs`, `BRC-CLOUD/src/deviceSignin.js` | QR + 6-digit comparison code (`scan_login`) over LAN or BRC-33 `scan-login` box transfers full `VaultTransfer` (`handcash-brc250-vault`) BRC-78 sealed to ephemeral `login_key`. `deviceSignin.js` relays email-OTP + existing-device-approved vault ciphertext (no shares stored). `device_peer.rs` uses HKDF/AES-GCM (`HDP2`, zero BRC-2 `V2C*P2S`). |
| **Encrypted history backup (BRC-39)** | `native-desktop/crates/handcash-primitives/src/brc39.rs`, `docs/wallet-exit-portability.md`, `BRC-CLOUD/src/worker.js` | Per-account `wallet.brc39` (`WDAT`, Argon2id `t=7, m=128 MiB, p=1`, AES-256-GCM) keyed deterministically by `SHA-256("handcash.brc39.v2|" + root_key_hex)`, plus `custody.journal`, `notices.journal`, `holder.json` on `BRC-CLOUD` R2 (versioned, always-free `GET`/`HEAD` restores). |
| **Vault root key rotation** | `docs/specs/vault-rotation.md`, `handcash-machines/src/vault_migration.rs`, `handcash-app/src/vault_rotation.rs` | Statechart, retired read-only vault slots (`vault.retired.v1:<ik>`), and spend refusal guard implemented; moves funds/tokens/items from `oldMaster` to `newMaster` when a root key is compromised or upgraded to cold vault mode. |

### 2.2 Verified Disabled, Retired, or Absent Components

| Component | Evidence | Significance for This Audit |
| --- | --- | --- |
| **BRC-250 Google share recovery** | `BRC-CLOUD/workers/brc250-google/src/index.js:23-26, 79-84` | `/v1/enroll` and `/v1/login/release` hard-return **`410 google-only-recovery-retired`** with comment: *"The partner of a held share was emailed to the Google account's own inbox, so releasing it on Google sign-in would let Google, or whoever holds the account, reach the threshold."* **Real production lesson:** never gate HandCash's blind slice on the same identity/email provider holding the partner slice. |
| **Legacy BRC-154 trustholders** | `BRC-CLOUD/wrangler.jsonc:17`, `src/trustholder.mjs` | `ENABLE_LEGACY_TRUSTHOLDERS: "false"`. Prototype is flat-file dev code (`store.json`), not production D1/sealed storage. |
| **WebAuthn / Passkey / PRF** | `grep passkey native-desktop/` -> 0 matches | Zero passkey registration, assertion, or PRF wrapping code exists in Desktop or Mobile today. |
| **iCloud Keychain / CloudKit / Google Drive / Block Store** | `native-macos/`, `HANDCASH-MOBILE/native-{ios,android}/`, `mobile-android/` | Zero iCloud sync entitlements (`kSecAttrSynchronizable`, CloudKit), zero Android Block Store or Google Drive `appDataFolder` code exists today. |
| **Dual enclaves (HandCash + Haste)** | `docs/enclave-recovery.md` | Design document only; zero enclave runtime, attestation verifier, or Haste integration exists. |
| **Pre-existing codebase audit catches** | `brc140.rs` vs `docs/enclave-recovery-implementation-and-costs.md`; `keys.rs` vs `brc140.rs` | (1) `brc140.rs` uses **`GF(p)`** (`FieldElement`), whereas `enclave-recovery-implementation-and-costs.md` mistakenly wrote `(mod n)`. (2) Raw BRC-140 slice strings (`x.y.t.integrity`) carry **no `derivation` (`brc-157` vs `brc-42`), `entropyLength`, or `epoch` metadata** (which is why `0034_brc250_google.sql` had to store `derivation` and `entropy_length` out-of-band). (3) `integrity` is only 32 bits (`4 bytes`), insufficient against malicious share substitution without authenticated `expected_identity_key`. |

---

## 3. Architectural Anatomy of the Three Evaluated Approaches

### 3.1 Layer Separation Invariant (Non-Negotiable)

Every backup tier operates across two distinct layers (per [`docs/specs/custody-and-sync.md`](./specs/custody-and-sync.md)):

```text
Layer 1 — Key Custody Recovery (VaultMaster: 32-byte BRC-157 entropy or BRC-42 root)
  └── Reconstructed ONLY on user device from t-of-n BRC-140 slices (or 24-word phrase)
  └── Derives: BRC-208 accounts (m/0'/n'), rotating BSV receive addresses, BTC/LTC/BCH/DOGE/SOL/Arc keys

Layer 2 — State & History Recovery (historyReplica: per-account wallet.brc39 + custody.journal)
  └── Encrypted client-side with SHA-256("handcash.brc39.v2|" || account_root_key_hex) + Argon2id
  └── Required to recover: random BRC-29 managed change, counterparty BRC-29 receives, 1Sat BRC-150 provenance, BRC-52 certs
  └── Hosted on BRC-CLOUD R2 by default, user-configurable host, or local/cloud export
```

**Critical architectural insight:** A user who achieves 0-HandCash custody at Layer 1 (e.g., 2-of-3 across personal devices) still suffers partial fund stranding if Layer 2 (`wallet.brc39` + `custody.journal`) is lost while active BRC-29 managed change or counterparty receipts exist. True vendor independence requires either self-hosted/mirrored `.brc39` snapshots or periodic consolidation onto deterministic receive paths.

### 3.2 Axis 1: Full Multi-Device Distributed Threshold Slices

Two fundamentally different multi-device models are often conflated and must be separated:

1. **Full-Vault Multi-Device (what HandCash ships today via `scan_login` + BRC-249):**
   - Every signed-in device stores the **complete `VaultMaster`** in its local OS keychain (required for offline BRC-100 signing, BRC-29 derivation, and instant UX).
   - Losing one device is recovered immediately by approving a new device from any surviving device (`scan_login` / `deviceSignin`).
   - *Security trade-off:* **Availability is 1-of-N, but theft surface is also 1-of-N** — any single compromised unlocked device yields the full root key.
2. **Slice-Only Multi-Device Threshold (true t-of-N across user devices):**
   - Only active spending device(s) hold `VaultMaster` (or, in an extreme cold-vault variant, *no* device holds `VaultMaster` persistently and reconstruction requires bringing `t` devices together).
   - Helper devices (spare phone, home laptop, tablet, NAS/CLI) hold **only one BRC-140 slice** (cannot spend, cannot sign BRC-100 requests, zero balance visibility).
   - *Security trade-off:* Compromising a helper device yields **0 bits** of `VaultMaster`. However, a **new user with only one device cannot enroll** in pure multi-device slicing on Day 1, and losing all devices in a correlated event (house fire, luggage theft while traveling with phone + laptop) causes total loss unless at least one slice is off-device (cloud, contact, or offline paper/metal).

### 3.3 Axis 2: Cloud-Assisted Backups (Apple iCloud / Google Cloud + HandCash Cloud Slice)

In this model, the client generates `VaultMaster` locally, splits `create_brc140_shares(k, t=2, n=2)` (Day 1) or `n=3` (hardened), and places:

- **Slice 1 (`S1`):** In user-controlled cloud storage — Apple iCloud Keychain / CloudKit Private DB or Google Android Block Store / Drive `appDataFolder` — ideally **wrapped client-side with a WebAuthn Passkey PRF key** (`K_prf = HKDF(prf_output, authority_pub_key, "handcash-slice1-v2")`) so the cloud provider sees only AEAD ciphertext (and when Apple Advanced Data Protection [ADP] is enabled, double-encrypted).
- **Slice 2 (`S2`):** As a single **blind BRC-140 slice** on `BRC-CLOUD` (authenticated BRC-154 endpoint), encrypted at rest in D1/KMS, strictly capped at `1` share per `account_hmac`, released only after an **independent auth check**, active-device push/BRC-33 alert, email alert, and cancellable wait window.

**Three structural flaws of naive Cloud + HandCash 2-of-2 (and how to bound them):**

1. **Zero-redundancy cliff:** In 2-of-2, losing *either* Apple/Google account access *or* HandCash Cloud availability = permanent key loss. Cloud-assisted 2-of-2 is therefore acceptable **only as a low-balance Day-1 bridge**, never as a terminal state.
2. **Single-ecosystem collapse:** If `S1` lives in Google Password Manager / Drive / Block Store **and** `BRC-CLOUD` releases `S2` via Gmail OTP (or Google OAuth), then **Google (or an attacker who phishes the Google account) controls 2-of-2**. This is the exact vulnerability that caused HandCash to retire `brc250-google` (`410 google-only-recovery-retired`).
3. **Cloud provider lock-in on OS switch:** A user moving from iPhone (iCloud Keychain + Apple Passkey) to Android or Linux cannot fetch `S1` from iCloud on the new device without a surviving Apple device or a pre-placed 3rd slice.

### 3.4 Axis 3: Users Without Passkeys (Technical vs. Non-Technical Gradient)

Passkey PRF is unavailable or rejected across a large slice of HandCash's actual user base: **Linux desktop (`handcash-aeon`)**, **Windows desktop** (Windows Hello passkeys do not reliably cross-sync without 3rd-party plugins), **older iOS (<18) / older Android**, **GrapheneOS / de-Googled Android / Huawei**, and **privacy-minded users who disable iCloud/Google sync**.

Treating all non-passkey users identically fails both groups. They divide cleanly into two personas:

| Persona | Capabilities & Preferences | Optimal Non-Passkey Track |
| --- | --- | --- |
| **Technical / Multi-Device / Privacy-First** | Uses Linux/macOS/Windows + phone; often already runs Bitwarden, 1Password, KeePassXC, Proton Pass, YubiKey/SoloKey (FIDO2), or self-hosted storage; distrusts Apple/Google/HandCash cloud. | **Track N1 (Zero-HandCash or Hybrid):** (a) Pair from mobile via `scan_login` if mobile exists; (b) **Pure 2-of-3 across Password Manager + 2nd Device + Offline File/Paper or FIDO2 `hmac-secret` hardware key** (0 HandCash slices); or (c) `S1` in user's cross-platform password manager + optional `S2` on `BRC-CLOUD` (strictly non-overlapping email) + `S3` on 2nd device. |
| **Non-Technical Without Synced Passkey** | Single device (e.g., older Android, Windows laptop, or iCloud Keychain turned off); will abandon or mishandle 24-word phrases and manual slice files; does not own a hardware key or Bitwarden. | **Track N2 (OPRF-Hardened Cloud Secret + Blind Slice -> Social/Device 2-of-3):** User picks a memorable **6–8+ char recovery PIN/passphrase** (or 4-word diceware phrase). Client stretches it with **Argon2id + server-rate-limited OPRF** (Ristretto255/P-256 VOPRF on `BRC-CLOUD`, capped at 10 lifetime guesses per epoch with exponential lockout) to derive `K_rec`, seals `S1` into user's Drive/iCloud/local file (or encrypted download), and stores blind `S2` on `BRC-CLOUD` gated by independent email OTP + wait. At first meaningful balance, prompts 1-tap **Trusted HandCash Contact** (BRC-78 over BRC-33) or **2nd Device** as `S3`. |

**Why OPRF matters for non-technical non-passkey users:** Plain Argon2id over a human-chosen 6-digit PIN or weak passphrase is completely broken if the cloud ciphertext (`ct_S1`) leaks (offline GPU crack in seconds/hours). Running a **blind oblivious PRF** (`OPRF(pin, server_secret)`) during wrap and unwrap forces every guess online against `BRC-CLOUD`'s strict attempt counter (e.g., 10 tries -> lock + device alert) **without ever revealing the PIN or `S1` to HandCash**. Crucially, **never** store both `ct_S1` and `S2` on `BRC-CLOUD` — `ct_S1` must still live on user storage (Drive/iCloud/file/password manager) so `BRC-CLOUD` holds at most 1 slice (`S2`), never `S1` + `S2`.

---

## 4. Threat Model & Attack Surface Analysis

### 4.1 Adversary Matrix

| Threat Scenario | Tier 1: Cloud + HC Blind (2-of-2) | Tier 2: Hybrid Cloud + 2nd Factor + Optional HC (2-of-3) | Tier 3: Pure Multi-Device / User Distributed (2-of-3 / 3-of-5, 0 HC) | Non-Passkey N2: OPRF PIN + Cloud + HC (2-of-2 -> 2-of-3) |
| --- | --- | --- | --- | --- |
| **1. Compromised Apple iCloud / Google account** | **SAFE** if provider-separated (attacker gets `ct_S1` only; needs PRF passkey + separate-provider OTP + survives wait/device alert). **CRITICAL FAILURE** if same-provider overlap (Google Drive/GPM + Gmail OTP -> attacker gets `S1` and triggers `S2` unless user cancels during 7-day wait). | **SAFE** with provider separation; even if `S1` leaks, active device sees alert and cancels `S2` release + triggers polynomial reshare or vault rotation. | **IMMUNE** (zero cloud slices, or cloud holds at most 1 of 3 with no automated server release). | **SAFE** against offline brute force even if `ct_S1` leaks from cloud (OPRF forces online rate-limited attempts; attacker still lacks `S2` + OTP). |
| **2. Compromised HandCash Cloud (`BRC-CLOUD` DB / KMS / insider)** | **CONFIDENTIALITY SAFE** (attacker gets `S2` only = 0 bits of `k` under Shamir `GF(p)`). **AVAILABILITY / DOS RISK:** attacker deleting `S2` permanently bricks 2-of-2 users who also lose their device. | **CONFIDENTIALITY & AVAILABILITY SAFE:** `S2` alone is 0 bits; deleting `S2` does not brick recovery because `S1 + S3` reconstructs offline. | **IMMUNE** (HandCash holds 0 slices; note Layer 2 BRC-39 availability still matters if user uses `BRC-CLOUD` for history). | **CONFIDENTIALITY SAFE** (`S2` + OPRF secret without `ct_S1` yields 0 bits). **AVAILABILITY RISK** in 2-of-2 until `S3` is added. |
| **3. Malicious HandCash client update (supply-chain)** | **CRITICAL (all hot wallets):** Any compromised desktop/mobile binary can exfiltrate `VaultMaster` directly from RAM on unlock, regardless of backup architecture. Mitigated by signed release manifests (`W5.1`), reproducible builds, and hardware cold storage for Tier 4. | Same (applies to every hot software wallet). | Same for hot devices; **cold/offline slice-only devices** are unaffected until used. | Same. |
| **4. Lost or stolen single device (locked)** | **SAFE** (OS hardware keychain / StrongBox / `WhenPasscodeSetThisDeviceOnly` blocks extraction; recover on new device via `S1 + S2`). | **SAFE** (instant recovery via surviving device `scan_login` or `S1 + S3` without waiting on HandCash). | **SAFE** (recover via remaining `t` devices/slices; reshare to exclude lost device). | **SAFE** (recover via PIN/OPRF + `ct_S1` + `S2`). |
| **5. Stolen UNLOCKED device / local malware** | **FULL LOSS OF HOT FUNDS:** Unlocked app holds full `VaultMaster` in memory/session. Resharing slices does **not** cure this; must run **Vault Root Key Rotation** (`docs/specs/vault-rotation.md`) immediately. | Same for any full-vault device. Slice-only helper devices do **not** expose `VaultMaster`. | Same for full-vault devices; pure cold slice-only devices are safe (attacker gets 1 slice only). | Same. |
| **6. All devices lost simultaneously (fire / travel theft)** | **RECOVERABLE** if user retains Apple/Google account + alert email. **TOTAL LOSS** if Apple/Google account is also locked out (e.g., 2FA SMS tied to stolen phone). | **RECOVERABLE** via `S1 + S2` (same OS) or `S3 + S2` (cross-OS / lost cloud) or `S1 + S3` (offline / HandCash down). | **TOTAL LOSS** if all `N` devices were co-located (phone + laptop in one stolen bag). Requires at least 1 geographically separated device/paper/contact slice. | **RECOVERABLE** if user remembers recovery PIN + accesses cloud/email (or `S3` contact). |
| **7. Phishing / SIM swap / Email takeover** | Attacker with email/SIM can initiate `S2` request -> **blocked** because attacker lacks `S1` (and synced passkey is phishing-resistant WebAuthn RP-bound), AND active device/email alerts trigger 1-tap cancel + 30-day freeze. | Same, plus stronger isolation when `S3` is a physical device or human guardian. | **IMMUNE** to remote email/SIM phishing (no remote automated release endpoint). | Attacker with email cannot crack PIN without `ct_S1` and hits OPRF 10-try lockout; phishing the PIN is a real risk -> mitigate via domain-bound UI warnings and mandatory 7-day wait + device push cancel. |
| **8. Coercion ($5 wrench / legal compulsion)** | **Moderate risk:** User can be forced to tap Face ID on live phone (true of all hot wallets). Legal subpoena against HandCash alone yields only 1 blind slice (`S2`); subpoena against BOTH Apple (without ADP) and HandCash could yield `S1` + `S2` unless `S1` is PRF-wrapped or ADP-protected. | **Stronger** if `S1` is PRF/ADP-wrapped and `S2` has mandatory 7-day wait (cannot be rushed under duress) or HandCash slice is dropped. | **Strongest** when slices are geographically dispersed (home safe, trusted family in another city, hardware key). | **Moderate risk:** User can be coerced for PIN, but 7-day wait on `S2` still prevents instant remote recovery. |
| **9. Malicious share substitution (`BRC-CLOUD` or compromised cloud)** | **MEDIUM BUG IF UNMITIGATED:** BRC-140 `integrity` is only 32 bits (`HASH160[..4]`). A malicious service returning a crafted fake share could cause recovery failure (DoS) or, without identity binding, trick a user into restoring an attacker-controlled key (receiving future funds to attacker). **Fix:** Authenticate `expected_identity_key` + `epoch` in `HC-SLICE-v2` AAD and enforce `recover_root_key_from_brc140_shares_verified` (`HC-S02-01`). | Same fix required. | Same fix required (especially for contact/guardian slices). | Same fix required. |

### 4.2 High-Severity Edge Case: The "Stolen Phone = Locked Out of Cloud 2FA" Trap

A frequent real-world failure in cloud-assisted wallets is **circular 2FA deadlock**:
- User loses their only iPhone/Android phone.
- User buys a new phone and tries to sign into Apple ID / Google Account to retrieve synced passkey + `ct_S1`.
- Apple / Google demands a 2FA code sent to the **lost phone's trusted device prompt or SMS SIM** (and if Apple Advanced Data Protection is on, an Apple Recovery Key / Recovery Contact is required).
- Without a 2nd device, Recovery Contact, or `S3`, the user cannot even log into iCloud/Google to reach `S1`.

**Mitigation:** This is the single strongest operational argument for (1) triggering the **2-of-2 -> 2-of-3** upgrade prompt early (so `S3` lives outside Apple/Google), and (2) letting `S3` be a **Trusted HandCash Contact** or **second device** so recovery succeeds even when Apple ID / Google Account is completely unrecoverable.

---

## 5. UX & Recovery Failure Modes

| Failure Mode | Trigger | Impact | Required Engineering & UX Mitigation |
| --- | --- | --- | --- |
| **1. Silent `DeferOnboardBackup` cliff** | User clicks `Set up keys later` in `native_ui/auth.rs:879` and never returns to Settings. | Total fund loss on first phone/disk wipe. | Replace "defer to nothing" with Day-1 Tier 1 (1-tap protected) where available; when truly deferred/local-only, display persistent non-blocking **"Local only — no recovery backup"** pill once balance > $0. |
| **2. Silent OS cloud sync opt-out** | User has iCloud Keychain off, iCloud storage full, Android Google Backup off, or no screen lock (Android Block Store refuses E2EE sync without screen lock). | App believes `S1` is backed up to cloud, but `S1` only exists locally -> total loss on device wipe. | **Never assume sync succeeded.** Probe OS sync state explicitly; for CloudKit/Drive, perform a read-back verification (`PUT` -> `GET` + AEAD tag check) before clearing the "Finish backup" banner; for Block Store, verify `isEndToEndEncryptionAvailable()` and fall back cleanly if false. |
| **3. Same-provider overlap collapse** | Android user saves `S1` in Google Password Manager / Drive and registers `@gmail.com` for `BRC-CLOUD` OTP. | Collapses 2-of-2 into 1-of-1 Google custody; or losing Gmail loses both `S1` and `S2` OTP. | Detect provider overlap client-side and server-side (MX record / well-known domain check: `gmail.com`, `googlemail.com`, `icloud.com`, `me.com`, `mac.com`, Google Workspace MX). Allow Day-1 onboarding ONLY under a low-balance soft cap with `same_provider_overlap = true`, **mandatory 7-day wait**, and an immediate post-first-deposit prompt to add a non-overlapping alert email or `S3`. |
| **4. Cross-OS migration (`iOS -> Android/Linux`)** | User switches phone ecosystem or adds a Linux laptop while only on 2-of-2 Apple passkey. | Apple iCloud Keychain / CloudKit `S1` is inaccessible on Android/Linux. | If old device still works: use `scan_login` QR handoff (instant, cross-OS) and enroll new OS's passkey/slice. If old device is dead: requires `S3` (2nd device, password manager, file, or trusted contact) + `S2` -> then re-split fresh polynomial on new OS. |
| **5. `Brc157` vs `Brc42` derivation loss on slice restore** | User restores raw `x.y.t.integrity` slices without `derivation` / `entropyLength` metadata. | Restored 32 bytes could be interpreted as `Brc42` instead of `Brc157` (24-word or 12-word), deriving completely wrong `m/0'/0'` identity key and showing $0 balance. | Wrap all managed/cloud/device slices in **`HC-SLICE-v2` envelope** recording `derivation`, `entropyLength`, `authorityPubKey`, `epoch`. For raw manual BRC-140 paste, show identity preview (`preview_brc140_shares_recovery`) and probe both `Brc157(32/16)` and `Brc42` against `expected_identity_key` / BRC-39 host if unambiguous. |
| **6. `MixedSets` polynomial mismatch** | User saves Slice 1 from Jan, clicks "Replace slice set" in Settings, saves Slice 2 from Mar, loses device. | `recover_root_key_from_brc140_shares` returns `MixedSets` — neither set reaches threshold. | Embed `epoch` + human-readable `Set issued YYYY-MM-DD` in every slice envelope/export; **never silently rotate** when adding a slice (always use `extend_brc140_shares`); make two-phase reshare require confirmed storage ACKs from ≥ t destinations before retiring the old epoch. |
| **7. Android Keystore biometric invalidation** | User adds/removes a fingerprint on Android (`KeyPermanentlyInvalidatedException`, handled in `HandCashDeviceAuth.java:108`). | Local device-unlock DEK is invalidated; if user has no password wrap and no recovery slices, local vault is locked out. | Keep `VaultRecord` v3's `vault_seal` separate from biometric DEK (already enforced in `HandCashVaultSeal.java`), and ensure any biometric-only onboarding either retains a recoverable `S1 + S2` path or offers fallback unlock via device credential / recovery. |
| **8. Guardian churn (Trusted Contacts)** | Guardian uninstalls HandCash, changes phone, or relationship ends. | `S3` silently becomes unavailable; or ex-partner retains an old slice. | Send quiet quarterly encrypted liveness pings over BRC-33 (`guardian-ping`); surface "Guardian unreachable — refresh backup" banner after 30 days missed. Removal triggers a fresh-polynomial reshare (`epoch + 1`) so the ex-guardian's old slice becomes useless against new slices. |
| **9. Stranded BSV managed change (Layer 2 gap)** | User recovers `VaultMaster` from 0-HandCash slices, but `wallet.brc39` was never uploaded or host was unreachable/deleted. | Seed recovers rotating receive addresses + BTC/LTC/DOGE/BCH/SOL, **not** random BRC-29 managed change or counterparty receives. | Show backup health as **two distinct indicators** (or one unified status that verifies both): *Key Recovery* (Layer 1) + *History Backup* (Layer 2). For 0-HandCash users, offer automatic encrypted `.brc39` sync to user's own cloud (iCloud Drive / Google Drive / WebDAV / S3) or peer-to-peer LAN mirror to 2nd device. |

---

## 6. Cross-Platform Constraints (Linux, macOS, Windows, iOS, Android)

A realistic architecture must respect hard OS API, entitlement, and distribution limits — especially because HandCash Desktop is now a **pure-Rust `aeon-native` binary** (`handcash-aeon`) with no embedded browser runtime on the auth path.

### 6.1 Platform Capability Matrix

| Platform | Synced Passkey + WebAuthn PRF | Platform Synced Keychain / Cloud Store | Hard Distribution, API & Policy Constraints | Best Tier 1 / Tier 2 Mechanism |
| --- | --- | --- | --- | --- |
| **iOS** (`handcash-mobile-app` + Swift host) | **Yes on iOS 18+** (`ASAuthorizationPublicKeyCredentialPRFAssertionInput` / `RegistrationInput`). **No native PRF on iOS <= 17.** | **iCloud Keychain** (`kSecAttrSynchronizable: true`) & **CloudKit Private DB** (`CKDatabase.private`). iCloud Keychain is always E2EE across Apple devices; CloudKit Private DB is E2EE when Apple ADP is enabled. | Requires Apple Developer Program entitlements (`keychain-access-groups`, `com.apple.developer.icloud-services`), App Store signing, and user having iCloud Keychain enabled. **Note:** HandCash's local `HandCashDeviceAuth.swift` MUST stay `*ThisDeviceOnly` (never sync the full vault DEK); only `S1` (1 slice `< t`) may use a *separate* synchronizable keychain item or CloudKit record. | **iCloud Keychain (`kSecAttrSynchronizable: true`, separate service `io.handcash.recovery.slice1`)** — works back to iOS 13 with **zero** PRF version gap. Layer Passkey PRF on iOS 18+ as an extra wrapping factor when available. |
| **macOS** (`handcash-aeon` + optional `.app` Swift/Obj-C shim) | **Yes on macOS 15+** via `ASAuthorization` (requires `.app` bundle + Associated Domains `webcredentials:handcash.io`). | **iCloud Keychain** (`kSecAttrSynchronizable: true`) & **CloudKit Private DB**. | **Critical packaging constraint:** iCloud Keychain, CloudKit, and `ASAuthorization` **hard-fail on unsigned or bare CLI binaries** — they require a signed & notarized `.app` bundle with an embedded provisioning profile and Apple Team ID entitlement. Homebrew/dev builds without provisioning profiles cannot use iCloud APIs and must fall back cleanly. | Signed macOS `.app`: iCloud Keychain (`S1`, synced automatically with iOS) + `scan_login` pairing. Unsigned/dev build: fall back to password manager / `scan_login`. |
| **Android** (`handcash-mobile-app` + Java/Kotlin JNI) | **Yes (API 28+ with modern Google Play Services)** via AndroidX Credential Manager + Google Password Manager (GPM). **Absent on GrapheneOS, microG, AOSP, Huawei, China ROMs.** | **Android Block Store** (Play Services `BlockstoreClient`, up to 4 KB/key, 64 KB total, E2EE cloud sync when screen lock + Google Backup enabled) OR **Google Drive `appDataFolder`** (REST API). | (1) **Block Store** silently degrades to local-only if Google Backup or screen lock is off, and is Play-Services-only. (2) **Google Drive `appDataFolder`** (`drive.appdata` scope) is *not* E2EE by Google, requires Google OAuth verification (CASA assessment risk if scope classification tightens, plus brand verification), and OAuth refresh tokens can be revoked on Google password reset or 6-month inactivity. (3) **Never remove `data_extraction_rules.xml` exclusions** — keep full vault excluded; sync only `S1` explicitly. | Primary: **Credential Manager Passkey PRF** wrapping `ct_S1` stored in **Block Store** (verified `isEndToEndEncryptionAvailable`) + optional Drive `appDataFolder` mirror. De-Googled / no-GMS fallback: Track N1 (password manager / 2nd device) or Track N2 (OPRF PIN + local/cloud file). |
| **Windows** (`handcash-aeon` pure Rust) | **Partial / Unsynced:** `webauthn.dll` (Win 11 22H2+) supports WebAuthn + PRF on hardware keys and Windows Hello, **but Windows Hello passkeys do NOT natively sync across devices** (Microsoft account sync is limited; Win 11 24H2 plugin API relies on 3rd-party managers like 1Password/Bitwarden). | **No native cross-device E2EE cloud keychain API.** `keyring` crate hits machine-local Windows Credential Manager only. No iCloud API. Google Drive `appDataFolder` works via system-browser loopback OAuth (PKCE). | Loopback OAuth to Google Drive works cleanly (HandCash already implements loopback OAuth in `native_media_auth.rs`), but `ct_S1` MUST be client-encrypted (OPRF PIN, passkey/hardware key, or password manager) because Drive is not E2EE. | Primary: **Pair from Mobile (`scan_login`)** if user has phone; standalone Windows: **Password manager (`S1`)** or **OPRF PIN + Google Drive `appDataFolder` (`ct_S1`)** + `BRC-CLOUD` (`S2`). |
| **Linux** (`handcash-aeon` pure Rust — primary dev/packaging target) | **No OS synced passkey daemon.** Hardware FIDO2 USB/NFC keys (`libfido2` / `authenticator-rs`) support `hmac-secret` (equivalent to PRF), but platform-synced passkeys do not exist on Linux desktop. | **No native cloud keychain.** `Secret Service` (`gnome-keyring` / `KWallet`) is strictly machine-local and frequently absent on minimal/tiling desktops. Zero iCloud support. Google Drive works via browser loopback OAuth. | Must remain 100% first-class without Google/Apple dependencies or a bundled Chromium runtime. | Primary: **Pair from Mobile (`scan_login`)** OR **Track N1 (Password Manager / FIDO2 `hmac-secret` + 2nd Device + Offline File, 0 HandCash)**. Non-technical standalone Linux: **Track N2 (OPRF PIN + Drive/file `ct_S1` + `BRC-CLOUD` `S2`)**. |

### 6.2 Crucial Cross-Platform Engineering Takeaways

1. **Apple iCloud Keychain (`kSecAttrSynchronizable: true`) beats CloudKit + Passkey PRF for Apple v1:** iCloud Keychain is built into Security.framework on iOS and signed macOS, is **E2EE by default** (independent of Apple ADP), syncs automatically between iPhone, iPad, and Mac with zero CloudKit schema/quota management, and supports iOS < 18 where native Passkey PRF is missing. To prevent silent background reads on an unlocked Mac/iPhone, gate reads with `LAContext` user-presence confirmation or wrap `S1` with Passkey PRF on iOS 18+/macOS 15+ as defense-in-depth.
2. **Do not build a cross-platform iCloud client:** Apple offers no official third-party iCloud Keychain API for Linux, Windows, or Android. CloudKit JS/Web Services requires an interactive Apple web sign-in with poor UX and strict rate limits. Accept that **iCloud is an Apple-ecosystem `S1` transport**, and solve cross-OS portability via **`S3` (2nd device, cross-platform password manager, or trusted contact)** rather than fighting Apple's walled garden.
3. **Google Drive `appDataFolder` vs. Android Block Store:** On Android, Block Store is zero-OAuth-screen and E2EE-capable, but only works within Android + Play Services and can silently stay local. Drive `appDataFolder` works across Android, Windows, Linux, and macOS via loopback OAuth, **but** adds OAuth consent friction, Google verification overhead, and zero native E2EE (requiring mandatory client-side PRF or OPRF-PIN wrapping before upload).

---

## 7. Threshold Mathematics, Share Envelope & Refresh/Resharing Protocol

### 7.1 Exact Cryptographic Foundation (Grounded in `brc140.rs`)

HandCash's `native-desktop/crates/handcash-primitives/src/brc140.rs` implements Shamir's Secret Sharing over the **secp256k1 prime base field `GF(p)`**, where:

```text
p = 2^256 - 2^32 - 977
```

*(Correction to `docs/enclave-recovery-implementation-and-costs.md`: that draft wrote `mod n`; the actual Rust code in `brc140.rs:285` and `@bsv/sdk` use `k256::FieldElement`, i.e., `mod p`.)*

For a secret `k ∈ (0, n) ⊂ GF(p)` (either 32-byte `VaultMaster::Brc42` root key or 32-byte zero-left-padded `VaultMaster::Brc157` BIP-39 entropy) and threshold `t ≥ 2`:

1. **Split (`create_brc140_shares`):** Sample `a_1, ..., a_{t-1}` uniformly from `GF(p)*` via `OsRng`, define `f(x) = k + Σ_{j=1}^{t-1} a_j · x^j (mod p)`, sample distinct non-zero `x_1, ..., x_n` from `GF(p)*`, and output shares `(x_i, y_i = f(x_i))`.
2. **Information-theoretic secrecy:** Any `t - 1` shares `(x_1, y_1), ..., (x_{t-1}, y_{t-1})` leave `k = f(0)` **uniformly distributed over `GF(p)`** (every candidate secret `k' ∈ GF(p)` defines a unique interpolating polynomial of degree `t - 1` passing through those `t - 1` points and `(0, k')`). Holding `1` share when `t = 2` conveys **exactly `0` bits** of `k`, even against an unbounded adversary.
3. **Reconstruction (`lagrange_eval` at `x = 0`):**

```text
k = Σ_{i=1}^{t} y_i · Π_{j ≠ i} (-x_j) · (x_i - x_j)^(-1)  (mod p)
```

### 7.2 Required Upgrade: Authenticated Slice Envelope (`HC-SLICE-v2`)

Raw BRC-140 strings (`x.y.threshold.integrity`) must remain supported for manual paste and `@bsv/sdk` exit portability, **but** all automated tiers (cloud, device, guardian, `BRC-CLOUD`) MUST wrap the raw BRC-140 string in an authenticated JSON/CBOR envelope:

```json
{
  "v": 2,
  "kind": "handcash-slice",
  "authorityPubKey": "02...66hex...",
  "derivation": "brc-157",
  "entropyLength": 32,
  "epoch": 1,
  "threshold": 2,
  "holderRole": "icloud-keychain | gdrive-appdata | android-blockstore | brc-cloud | peer-device | guardian | passmgr | offline",
  "providerHint": "apple-icloud",
  "share": "<x>.<y>.<t>.<integrity>",
  "polyCommit": "<SHA-256(domain || authorityPubKey || epoch || threshold || a_1 || ... || a_{t-1})>",
  "signature": "<ECDSA(authority_key, canonical_metadata || SHA-256(share))>"
}
```

**Why this closes four real vulnerabilities:**
1. **Preserves `Brc157` vs `Brc42` + `entropyLength`:** Prevents recovering a 24-word/12-word BRC-157 wallet as the wrong `Brc42` derivation.
2. **Eliminates 4-byte `integrity` spoofing (`HC-S02-01`):** `authorityPubKey` (264-bit compressed secp256k1 pubkey) + `signature` cryptographically binds the slice metadata and share digest to the real wallet identity, so a compromised server or cloud cannot forge or substitute a share silently while remaining unable to reconstruct `k`.
3. **Explicit `epoch` + `polyCommit`:** Immediately tells the recovery client *before* running `C(m, t)` trial interpolations whether two slices belong to the same polynomial epoch (turning cryptic `MixedSets` errors into actionable UI: *"Slice 1 is from Epoch 2 (2026-12-01), Slice 3 is from Epoch 1 (2026-08-14)"*).
4. **Provider-separation auditability:** `providerHint` lets `BRC-CLOUD` refuse or wait-gate same-provider overlaps without seeing `S1`.

### 7.3 Share Addition, Resharing, Revocation & Rotation Rules

Because every unlocked HandCash device holds `VaultMaster` locally, **all share lifecycle operations execute locally on an unlocked device** — HandCash does **not** need interactive multi-party Proactive Secret Sharing (PSS / Herzberg et al.) unless a future cold-vault mode removes `VaultMaster` from all online devices.

| Operation | Mathematical Operation | Existing Slices Valid? | What It Protects Against | Required Safety Protocol |
| --- | --- | --- | --- | --- |
| **Add device / cloud / contact at same `t`** (e.g., `2-of-2 -> 2-of-3`) | **`extend_brc140_shares`** — evaluate existing degree-`(t-1)` polynomial `f^(e)(x)` at fresh `x_{n+1} ∈ GF(p)*`. | **Yes (`epoch` unchanged).** Zero re-backup of `S1`, `S2`. | Adds redundancy; closes 2-of-2 single-loss cliff. | Require signed storage ACK from new holder before incrementing local `total_shares`. |
| **Remove HandCash slice / revoke lost device / remove guardian / raise `t`** (e.g., `2-of-3 -> 2-of-3` user-only, or `2-of-3 -> 3-of-5`) | **Full polynomial reshare (`create_brc140_shares(k, t', n')`)** with fresh random coefficients `a'_1, ..., a'_{t'-1}` and `epoch = e + 1`. | **No (intentionally invalidated against new epoch).** | Prevents any **sub-threshold (`< t`)** leaked slice from epoch `e` from combining with any slice from epoch `e + 1`. | **Two-Phase Commit (2PC):** (1) Distribute epoch `e + 1` shares to all surviving holders (staging alongside epoch `e`); (2) collect verified storage ACKs from `≥ t'` holders (ideally all `n'`); (3) atomically promote `active_epoch = e + 1` and issue `DELETE` for epoch `e` on `BRC-CLOUD` / old cloud / removed devices. Never delete epoch `e` before epoch `e + 1` reaches threshold. |
| **Suspected threshold compromise, stolen unlocked device, or graduation to cold Vault Mode** | **Vault Root Key Rotation** ([`docs/specs/vault-rotation.md`](./specs/vault-rotation.md)): generate fresh `newMaster`, back up `newMaster` (`targetBackedUp` hard blocker), sweep Tokens -> Items -> BSV, retire `oldMaster` read-only. | **N/A (new root key).** | **Only** mechanism that cures threshold leak, stolen full-vault device, leaked 24-word phrase, or historical cloud exposure. | Follow `vaultMigrationMachine` (`preflight -> targetBackedUp -> frozen -> sweeping -> metadata -> identity -> auditing -> promoted`). |

**Important edge case on `extend_brc140_shares`:** `extend_brc140_shares` requires reconstructing the current degree-`(t-1)` polynomial `f^(e)(x)`, which needs either `VaultMaster` + `(t-1)` shares from epoch `e` (for `t = 2`, just `VaultMaster` + **1** existing share uniquely determines the line `f(x) = k + a_1·x`) or the device-local sealed `Brc140IssuedSet` (`handcash.brc140.issuedSet.v1:<ik>`). Because `storage_registry.rs:167` marks `Brc140IssuedSet` as `DeviceOnly`, a 2nd device paired via `scan_login` will **not** have the active epoch's polynomial unless `scan_login`'s encrypted `VaultTransfer` (or sealed `vault-meta.json`) also carries the active epoch's sealed polynomial metadata — otherwise adding a slice on the 2nd device forces an unnecessary epoch reshare. **Audit recommendation:** include sealed active-epoch metadata in `VaultTransfer` so any paired device can run `extend_brc140_shares` without invalidating `S1`/`S2`.

---

## 8. HandCash Custody & Regulatory Implications of Holding a Slice

*Disclaimer: The following is a technical-architectural risk analysis grounded in public regulatory frameworks (FinCEN 2019 CVC Guidance, EU MiCA, UK FCA, FATF), **not legal advice**. Final product sign-off requires qualified payments/crypto counsel in target jurisdictions.*

### 8.1 Core Legal Test: "Total Independent Control" vs. Sub-Threshold Blind Storage

Across US federal (FinCEN FIN-2019-G001), EU (MiCA Art. 3(1)(17) — *"safekeeping or controlling, on behalf of clients, of crypto-assets or of the means of access to such crypto-assets, where applicable in the form of private cryptographic keys"*), and FATF guidance, custodial classification turns on whether the service provider has **independent control over value** (the ability to unilaterally execute or block transactions, or reconstruct signing keys).

| Posture | HandCash Holds | Can HandCash Move Funds? | Can HandCash Block Daily Spends? | Can HandCash Block Recovery? | Regulatory Risk Profile |
| --- | --- | --- | --- | --- | --- |
| **Zero-slice (Tier 3 / 4)** | `0` slices | Never | Never | Never | **Lowest (clearest self-custody software provider).** |
| **1 blind slice of 2-of-3 (Tier 2 — user has `S1` + `S3`)** | `1` of `2` required (`1 < t`) | **Mathematically impossible** (0 bits of entropy) | **Never** (local signing) | **No** (user recovers offline via `S1 + S3`) | **Low:** Strictly sub-threshold blind data backup; no control over execution or sole gatekeeping of recovery. |
| **1 blind slice of 2-of-2 (Tier 1 Day-1 bridge)** | `1` of `2` required (`1 < t`) | **Mathematically impossible** (0 bits of entropy) | **Never** (local signing) | **Yes, if all user devices are lost** (availability/veto risk) | **Low-to-Moderate:** Still non-custodial under FinCEN "total independent control" (cannot move funds unilaterally), **but** carries consumer-protection / availability risk if HandCash shuts down or freezes a 2-of-2 account whose devices are all lost. Counsel may examine MiCA "controlling means of access" closely if 2-of-2 is permanent — making **rapid graduation to 2-of-3** legally as well as technically protective. |
| **Dual enclaves (HandCash + Haste = 2-of-2)** | `1` + contracted partner `1` = **`2` of `2` (at threshold)** | Jointly at threshold if both enclaves/operators collude or are jointly compelled | Never | Yes | **High (requires formal counsel sign-off):** Regulators frequently look through contracted sub-processors/partners when two service operators together hold threshold recovery material. |
| **MPC / TSS Co-Signer** | Co-signing share participating in every tx | Depends on policy | **Yes (transaction veto)** | Yes | **Highest:** Direct participation in transaction execution triggers money-transmitter / CASP scrutiny in multiple jurisdictions. |

### 8.2 Six Hard Technical Invariants Required to Defend the Non-Custodial Posture

If HandCash holds **even one** blind slice (`S2`), the engineering implementation MUST enforce these six verifiable invariants — violating any one undermines the non-custodial boundary:

1. **Strict `< t` server invariant (`PRIMARY KEY (account_hmac)`):** `BRC-CLOUD` D1 schema MUST make it structurally impossible to store more than **1** share per wallet/account. Rotating overwrites the single row atomically.
2. **Client-side keygen and splitting only:** `VaultMaster` and `create_brc140_shares` run exclusively on the user's device in open-source Rust (`handcash-primitives::brc140`). HandCash never generates keys, never sees `S1` or `S3`, and never sees `VaultMaster`.
3. **Zero spend-path involvement:** `S2` is strictly a disaster-recovery artifact. HandCash never co-signs transactions, never enforces spend limits on `S2`, and never touches signing.
4. **Zero balance/transaction linkage on the slice vault:** Keep the blind-slice table isolated from `handles`, `wallet.brc39`, and `logs` — key rows by HMAC-SHA256 under a dedicated server key, seal `S2` and `alert_email` at rest, and never store balances or identity keys in plaintext alongside `S2`. *(Note: per [`docs/gateway-privacy-assessment.md`](./gateway-privacy-assessment.md), plaintext `X-HandCash-Spendable-Sats` headers on BRC-39 uploads and auto-diagnostics should also be remediated separately.)*
5. **Mandatory user exit & deletion (`POST /v1/share/delete`):** Any user with `≥ 2` user-controlled slices can drop HandCash's blind slice in 1 click (reshare fresh 2-of-3 across user factors + hard-delete row on `BRC-CLOUD`).
6. **Never hold `ct_S1` on HandCash servers:** Even if `ct_S1` is encrypted with a Passkey PRF or OPRF PIN, storing `ct_S1` and `S2` on the same operator (`BRC-CLOUD`) destroys the independent-custody argument. `ct_S1` MUST reside strictly on user-controlled storage (Apple iCloud, Google Drive/Block Store, user password manager, or user device).

---

## 9. Comprehensive Comparison Matrix

| Dimension | Tier 0: Local Only (`DeferOnboardBackup` today) | Tier 1: Cloud-Assisted Bridge (2-of-2: User Cloud `S1` + HC Blind `S2`) | Tier 2: Progressive Hybrid (2-of-3: User Cloud/Mgr `S1` + 2nd Device/Contact/File `S3` + Optional HC `S2`) | Tier 3: Pure User Multi-Device / Distributed (2-of-3 or 3-of-5, 0 HC) | Tier 4: Cold Vault Mode (Rotated Master + Hardware/Offline 3-of-5) | Non-Passkey N2: OPRF PIN + Cloud `ct_S1` + HC `S2` (-> 2-of-3) |
| --- | --- | --- | --- | --- | --- | --- |
| **Where slices live** | Local device only (no slices) | `S1`: iCloud Keychain / Android Block Store+PRF / Drive; `S2`: `BRC-CLOUD` blind | `S1`: OS Cloud or PassMgr; `S2`: Optional `BRC-CLOUD` blind; `S3`: 2nd Device, Trusted Contact, or File | User's 2–3 devices + PassMgr / FIDO2 key / Paper / Contacts (0 HC) | Hardware FIDO2 / Paper / Metal / Safety-deposit / Guardians (0 HC, 0 cloud) | `ct_S1`: User Drive/iCloud/File (wrapped by Argon2id+OPRF PIN); `S2`: `BRC-CLOUD` blind (+ `S3` contact/device) |
| **HandCash holds** | `0` | `1` of `2` (`< t`) | `0` or `1` of `2` (`< t`) | `0` | `0` | `1` of `2` (`< t`) |
| **Day-1 sign-up friction** | Instant (0 steps) | **Very low** (1 OS biometric/keychain tap; ~15s) | Low when upgraded progressively post-signup (10s QR pair or 1-tap contact) | **High** (needs 2nd device or manual saving up front) | Very high (guided migration wizard) | **Low** (pick recovery PIN + save cloud file; no 24-word wall) |
| **Survives single device loss?** | **No (total loss)** | Yes (same OS ecosystem) | **Yes (instant via 2nd device, or minutes via `S1+S3`)** | **Yes** | **Yes** | Yes |
| **Survives losing ALL devices?** | **No** | Yes, **only if** Apple/Google + email survive | **Yes**, even if Apple/Google OR HandCash is lost | Only if `≥ 1` slice is geographically off-device | **Yes** (designed for catastrophe) | Yes, if user remembers PIN + retains cloud or `S3` |
| **Survives Apple/Google lockout or OS switch?** | N/A | **No (bricked if all devices also lost)** | **Yes** (`S3 + S2`, then reshare on new OS) | **Yes (100% OS-agnostic)** | **Yes** | **Yes** if `ct_S1` is on Drive/file or `S3` exists |
| **Survives HandCash shutdown?** | Yes (while device lives) | **No** (if all devices also lost) | **Yes** (`S1 + S3` recovers offline) | **Yes** | **Yes** | Only after `S3` is added |
| **Single-cloud compromise safety** | N/A | High **only if** provider-separated; **broken** on Gmail + GPM/Drive without wait | **High** (device alert + cancel + reshare; or drop HC) | **Highest** (no cloud or sub-threshold) | **Highest** | **High** (OPRF blocks offline PIN crack) |
| **Cross-platform support** | All 5 OSes | iOS + signed macOS + GMS Android (**gaps on Linux, Windows, de-Googled Android**) | **All 5 OSes** (via PassMgr/2nd device/Contact) | **All 5 OSes** | **All 5 OSes** | **All 5 OSes** |
| **Layer 2 BRC-39 risk** | Local only | Covered by `BRC-CLOUD` R2 | Covered by `BRC-CLOUD` R2 (+ optional mirror) | Must mirror `.brc39` off-HC for full vendor exit | Offline `.brc39` archive + UTXO consolidation | Covered by `BRC-CLOUD` R2 |
| **Engineering effort** | Shipped | ~4–6 eng-weeks | +2–3 eng-weeks (reuses `scan_login`, BRC-33/78, `extend_brc140_shares`) | ~2–3 eng-weeks (overlaps Tier 2) | Mostly shipped (`vault-rotation.md` slices 2–4) | +2–3 eng-weeks (VOPRF worker + client) |
| **Monthly infra cost** | $0 | ~$5–$100/mo (existing Cloudflare Workers + D1) | Same | ~$0–$10/mo | $0 | Same (rides `BRC-CLOUD` Workers + D1) |

---

## 10. Concrete, Opinionated Recommendation

### Decision: Ship the 4-Tier Progressive Non-Custodial Gradient — Reject Mandatory Passkey-Only, Reject Permanent 2-of-2, Defer Dual Enclaves & MPC

Do **not** treat "multi-device slices" and "cloud-assisted slices" as competing architectures. They are **adjacent rungs on the same BRC-140 mathematical ladder**, connected without friction by `extend_brc140_shares` and two-phase polynomial resharing.

```text
                     [New Install — Zero 24-Word Wall]
                                    |
          +-------------------------+-------------------------+
          |                         |                         |
  Has 2nd HandCash          Apple / GMS Android        Linux / Windows /
  device already?           (OS Cloud Available)       No-Passkey / Privacy
          |                         |                         |
          v                         v                         +----------------+
  [scan_login QR]         [Tier 1: Day-1 2-of-2]              |                |
  Instant full pair        S1: iCloud Keychain          Technical User    Non-Technical
  (inherits tier)              (iOS/macOS) or                 |                |
                               BlockStore+PRF (Android)       v                v
                           S2: BRC-CLOUD blind          [Tier 3: 0-HC]   [Track N2: 2-of-2]
                               (provider-separated)     2-of-3 PassMgr   ct_S1: OPRF-PIN in
                                    |                   + 2nd Dev/FIDO2  Drive/File
                                    |                   + Offline File   S2: BRC-CLOUD blind
       Trigger: balance >= $25–$50, |                                          |
       1st asset, or provider overlap|                                         |
                                    +---------------------+--------------------+
                                                          |
                                                          v
                                       [Tier 2: Steady-State 2-of-3]
                                 extend_brc140_shares (zero re-save of S1/S2)
                                 Add S3: 2nd Device OR Trusted Contact OR File
                                 -> Survives Apple/Google loss AND HandCash loss
                                 -> Unlocks 1-click "Drop HandCash Slice" (0-HC)
                                                          |
                                 Trigger: large savings or suspected key leak
                                                          v
                                         [Tier 4: Cold Vault Rotation]
                                   docs/specs/vault-rotation.md -> newMaster
                                   Fresh 2-of-3 / 3-of-5 offline/hardware slices
```

### Why This Specific Design Wins (Opinionated Trade-Off Calls)

1. **On Apple (iOS + signed macOS), use `kSecAttrSynchronizable: true` iCloud Keychain for `S1` first — layer Passkey PRF as an enhancement, not a hard blocker.**
   - *Why:* Waiting on iOS 18+ / macOS 15+ native Passkey PRF + CloudKit schemas creates unnecessary version fragmentation and entitlement failure modes, while iCloud Keychain is already E2EE across all Apple devices since iOS 13. Keep local full-vault sealing (`KeychainSeal.swift`, `HandCashDeviceAuth.swift`) strictly `*ThisDeviceOnly`; store *only* `S1` (`HC-SLICE-v2`) in a dedicated synchronizable keychain item (`io.handcash.recovery.slice1`).
2. **On Android, use Credential Manager Passkey PRF + Block Store (with verified E2EE check) — NOT Google Drive `appDataFolder` on Day 1.**
   - *Why:* Drive `appDataFolder` injects an ugly Google OAuth consent screen into Day-1 onboarding, creates CASA/OAuth verification overhead, and gives zero native E2EE. Reserve Drive `appDataFolder` for explicit user-opted cross-platform `ct_S1` storage (wrapped by OPRF PIN or PRF). On de-Googled Android (no GMS), route cleanly to Track N1/N2 instead of failing.
3. **Enforce hard provider separation — never repeat `brc250-google`.**
   - *Why:* HandCash already had to kill `brc250-google` (`410 google-only-recovery-retired`) because Google controlled both factors. `BRC-CLOUD`'s new BRC-154 `/v1/share/*` service MUST inspect `providerHint` against the alert email domain/MX: if `same_provider_overlap == true` (e.g., Android GPM/Block Store + `@gmail.com`), mark the account `overlap_restricted = true`, enforce the **mandatory 7-day cancellable wait + device push**, and immediately nudge the user at first deposit to add a non-Google alert email or `S3`.
4. **Treat 2-of-2 as an expiring bridge, not a destination.**
   - *Why:* Both security (Apple/Google lockout) and regulatory posture (MiCA/consumer availability liability if HandCash disappears) improve dramatically the moment `total_shares >= 3` with `>= 2` user-controlled slices. Use `extend_brc140_shares` at first $25–$50 balance, first collectable/token, or 2nd device pair so the vast majority of funded wallets automatically reach Tier 2 without ever touching `S1` or `S2`.
5. **Give non-passkey users first-class parity — never force them back to a 24-word wall on Day 1.**
   - *Technical non-passkey users (Linux/Windows/privacy):* Offer 1-click **Pair from Mobile (`scan_login`)** OR **Pure 2-of-3 (Password Manager + 2nd Device / FIDO2 `hmac-secret` + Offline File)** with **0 HandCash slices** right in onboarding.
   - *Non-technical non-passkey users:* Ship **OPRF-PIN + `ct_S1` (local/Drive file) + `BRC-CLOUD` `S2`** so they get a memorable PIN without offline brute-force risk, then graduate them to a **Trusted HandCash Contact (`S3`)** over existing BRC-33/78.
6. **Defer Dual Enclaves (HandCash + Haste) and reject MPC/TSS.**
   - *Why:* Dual enclaves cost 14–22 eng-weeks, $500–$1,200+/mo baseline infra, and trigger the hardest legal question (two contracted operators at threshold) just to cover the narrow edge case of a single-device user who refuses `S3` and loses Apple/Google too. If real telemetry later justifies stronger protection for `S2`, move HandCash's **single** blind slice into an attested enclave (Phase 2A) with zero client protocol break and zero custody regression. Reject MPC/TSS outright — it breaks offline local-first BRC-100 and multichain signing.

---

## 11. Concrete Pre-Ship Engineering Prerequisites & Phased Rollout

### Must-Fix Prerequisites Before Shipping Any Automated Slice Tier

1. **Define and ship `HC-SLICE-v2` in `handcash-primitives::brc140`:** Add versioned authenticated envelope (`authorityPubKey`, `derivation`, `entropyLength`, `epoch`, `threshold`, `holderRole`, `providerHint`, `polyCommit`, `share`, `signature`), preserve raw `x.y.t.integrity` compatibility, and fix the `GF(p)` vs `mod n` documentation drift.
2. **Two-phase atomic reshare statechart (`handcash-machines`):** Model `sliceLifecycleMachine` with 2PC epoch promotion (stage `epoch + 1` -> verify `>= t'` storage ACKs -> promote -> delete `epoch`), and carry sealed active-epoch polynomial metadata in `scan_login`'s `VaultTransfer` so paired devices can run `extend_brc140_shares` seamlessly.
3. **Build hardened BRC-154 blind-slice service on `BRC-CLOUD`:** New D1 migration with strict `PRIMARY KEY (account_hmac)`, AEAD-sealed `S2` + sealed `alert_email`, `provider_overlap` flag, `used_nonces` replay guard, active-device presence check, 1-tap `POST /v1/share/refuse` + 30-day freeze, hard `POST /v1/share/delete`, and optional Ristretto255 VOPRF endpoint for Track N2.
4. **Pair Layer 2 BRC-39 resilience with 0-HandCash mode:** When a user chooses "Drop HandCash Slice" (Tier 3), prompt/offer an independent BRC-39 mirror (self-hosted BRC-39 URL, periodic LAN mirror to 2nd device, or encrypted cloud file export) so Layer 2 managed change has the same vendor independence as Layer 1 keys.

### Recommended Delivery Sequence

| Phase | Scope | Target Outcome |
| --- | --- | --- |
| **Phase 1 (Weeks 1–3)** | `HC-SLICE-v2` primitive + `sliceLifecycleMachine` (2PC reshare & `extend_brc140_shares`) + `BRC-CLOUD` hardened BRC-154 blind-slice worker (`1`-share DB invariant, provider-overlap enforcement, email OTP + device alert/cancel). | Shared cryptographic and server substrate ready for all 5 OSes. |
| **Phase 2 (Weeks 4–6)** | **Tier 1 & Tier 2 Core:** iOS/signed-macOS iCloud Keychain `S1` (plus iOS 18+ PRF wrap), Android Credential Manager PRF + Block Store `S1`, Linux/Windows/no-GMS Password Manager + `scan_login` + FIDO2 `hmac-secret` track (N1), and balance-triggered **2-of-2 -> 2-of-3** (`extend_brc140_shares` via 2nd device, file, or BRC-33/78 Trusted Contact) + 1-click **Drop HandCash Slice**. | Seamless Day-1 non-custodial onboarding across Mobile & Desktop with rapid graduation to vendor-independent 2-of-3. |
| **Phase 3 (Weeks 7–9)** | **Non-Technical Non-Passkey Track (N2):** Ristretto255 VOPRF endpoint on `BRC-CLOUD` + Argon2id-OPRF PIN wrapping for `ct_S1` (Drive `appDataFolder` / local cloud file) + automated quarterly guardian liveness pings + Layer 2 non-HandCash BRC-39 mirror prompt for Tier 3 users. | Full coverage for non-technical Windows/Linux/older-Android users with zero 24-word wall. |
| **Phase 4 (Deferred / Conditional)** | Move HandCash's single `S2` into an attested Nitro/TDX enclave (Phase 2A) to shrink operator insider/DB-leak surface; evaluate dual enclaves (Phase 2B) **only** after real loss telemetry and formal custody counsel sign-off. | Defense-in-depth without blocking launch or taking on premature legal/ops debt. |
