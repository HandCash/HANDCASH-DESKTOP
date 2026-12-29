# Keyless 2-Service Email Recovery (HandCash + Haste Arcade)

Status: **Design spec only (no implementation yet).** Defines the keyless, OS-agnostic, **strictly `2-of-2`** BRC-140 recovery path over BRC-154 using the existing `handcash` and `haste` trustholder slots, with user-managed **arrays of verified recovery emails** on each operator (no domain or MX provider overlap across HandCash and Haste).

This spec narrows the broader dual-enclave memo in [enclave-recovery.md](../enclave-recovery.md) and the audit in [tiered-wallet-backup-recovery-audit.md](../tiered-wallet-backup-recovery-audit.md) to the HandCash + Haste Arcade email-only pair. It does **not** replace device-to-device sign-in (`scan_login`), BRC-157 phrases, manual BRC-140 slices, or BRC-39 encrypted history backups.

## 1. Goals & Non-Goals

**Goals:**
- Recover a wallet after losing every signed-in device with **zero user-held secrets** (no passkeys, phrases, files, or PINs required).
- Work identically across Desktop (Linux/macOS/Windows) and Mobile (Android/iOS) with no OS cloud or WebAuthn PRF dependency.
- Prevent a single compromised inbox, email provider, database, or operator from reaching the `2-of-2` threshold.
- Make every release slow (7-day cancellable wait), visible (alerts to all active devices and both email addresses), replay-safe, and single-use.
- Keep operators blind to balances, addresses, transactions, and the other operator's share.

**Non-goals:**
- Routine sign-in on a new device when another signed-in device exists (`scan_login` handles sign-in).
- Transaction co-signing or spend limits (trustholders never sign transactions).
- Treating a single inbox (e.g., Gmail + Google Workspace on the same MX) as two factors.
- Re-enabling legacy `GET/PUT/DELETE /share` plaintext bearer-token routes.

## 2. Current Baseline (Verified in Repo)

| Component | Current location | Status |
|---|---|---|
| Portal UI & email OTP endpoints | `BRC-CLOUD/src/worker.js` (`/portal/{handcash|haste}`, `/portal/api/{handcash|haste}/{start,verify}`) | Implemented on D1; gated off by `ENABLE_LEGACY_TRUSTHOLDERS: "false"` (`410`) |
| Trustholder routes | `BRC-CLOUD/src/worker.js` (`/trustholders/{handcash|haste}/*`) | Legacy `GET/PUT/DELETE /share` (bearer token, raw share JSON in R2 `shares/{operator}/{account_id}`); gated off (`410`) |
| Legacy dev file-store prototype | `BRC-CLOUD/src/trustholder.mjs` | Local JSON prototype (`store.json`, `dev-token`); **not** used in production |
| Legacy Python TSS service | `HANDCASH-CLOUD` (`trustholderService_apiUrl`) | Separate legacy TSS wallet service; **not** BRC-154 |
| Email OTP & rate limiting | `BRC-CLOUD/src/otpChallenges.js`, `src/emailOtp.js`, `migrations/0002_backup_emails.sql`, `0009_security.sql` | Reusable: 6-digit hashed code, 10m TTL, 5 attempts, 3 sends / 10m, single-use `DELETE ... RETURNING` |
| Signed request & replay helpers | `BRC-CLOUD/workers/brc250-google/src/protocol.js`, `migrations/0034_brc250_google.sql` | Reusable: `verifyRequestSignature` (`REQUEST_SKEW_MS = 5m`), `used_nonces`, `devices`, `RELEASE_WAIT_MS = 7d` |
| BRC-140 split / extend / rebuild | `native-desktop/crates/handcash-primitives/src/brc140.rs` | Shipped in pure Rust: `create_brc140_shares`, `recover_root_key_from_brc140_shares`, `extend_brc140_shares` |
| `sealToPublicKey` helper | Referenced in `docs/enclave-recovery.md` | **Not present** in `BRC-CLOUD` today; must be implemented |
| `device-returned` wait reset | Referenced in `docs/enclave-recovery.md` | **Not present** in `BRC-CLOUD` today; must be implemented |

**Critical isolation gap today:** Both `handcash` and `haste` currently execute inside the **same** `BRC-CLOUD` Worker, sharing one D1 database (`env.DB`), one R2 bucket (`env.BLOBS`), and one `RESEND_API_KEY` / `OTP_FROM_EMAIL`. That is logical path separation only — not a real `2-of-2` trust boundary.

## 3. Trust-Boundary Split (Prerequisite)

Before enabling either operator in production, separate the two deployments completely:

| Boundary | Operator A (`handcash`) | Operator B (`haste`) |
|---|---|---|
| Hosting account | HandCash Cloudflare/cloud account | Haste Arcade's own Cloudflare/cloud account |
| Domain & portal | `handcash.io` (e.g., `/trustholders/handcash`, `/portal/handcash`) | Haste Arcade domain (independent DNS/TLS) |
| Database & object store | HandCash D1 / DB + R2 bucket | Haste Arcade D1 / DB + bucket (zero shared creds) |
| Email sender | HandCash Resend/SMTP account + API key + `From` | Haste Arcade's own mail provider/account + API key + `From` |
| Operator signing & HMAC keys | HandCash operator keypair + `ACCOUNT_HMAC_KEY` | Haste Arcade operator keypair + `ACCOUNT_HMAC_KEY` |
| Stored secret | At most **1** BRC-140 share (`S1`) | At most **1** BRC-140 share (`S2`) |

- Replace today's unsalted `accountIdForEmail` (`sha256Hex("${operator}:${email}").slice(0, 32)` in `BRC-CLOUD/src/worker.js:239`) with an **operator-secret HMAC-SHA256** lookup.
- Key the share row by `PRIMARY KEY (account_id)` (1 account slot per enrolled vault) and attach a child `recovery_emails` table holding the operator's verified email array (`email_hmac`, sealed address for alerts, `domain_hash`, `mx_buckets`, `verified_at`, `is_primary`). Storing a new share rotates/overwrites in place rather than accumulating multiple shares per account.
- Store zero balance, address, transaction, or wallet-identity metadata.

## 4. Recovery Email Arrays (Verified Non-Overlapping MX Domains)

Each operator holds a **user-managed array of verified recovery emails** (`emails_1` on HandCash, `emails_2` on Haste Arcade) instead of a single address. Any verified email in an operator's list can satisfy OTP for **that** operator (convenience if one inbox is lost); **all** verified emails on both operators receive alerts whenever a recovery or email-list change occurs.

A single compromised inbox or provider must never unlock both operators. At enrollment, on every email add/rotate, and again at release start, both operators enforce **set-level MX provider separation** across the full union of each side's email domains (`union(domain_hashes_1) ∩ union(domain_hashes_2) == ∅` and `union(mx_buckets_1) ∩ union(mx_buckets_2) == ∅`) without either operator learning the other's raw email addresses.

### 4.1 Canonical MX provider bucketing

Each operator resolves the email domain's `MX` records via DNS-over-HTTPS (e.g., `cloudflare-dns.com/dns-query` with `Accept: application/dns-json`, bounded timeout, fail-closed on DNS errors):

1. Normalize the email domain (lowercase, punycode/IDNA, strip trailing dot).
2. Sort MX exchange hosts by lowercase name (ignore priority for bucketing; if a domain has null MX `.` or zero MX records, reject).
3. Map every MX exchange host suffix to a canonical provider bucket:
   - `google`: `google.com`, `googlemail.com`, `aspmx.l.google.com`, `smtp.google.com`
   - `microsoft`: `outlook.com`, `protection.outlook.com`, `hotmail.com`, `live.com`
   - `proton`: `protonmail.ch`, `proton.ch`, `proton.me`
   - `apple`: `icloud.com`, `mail.icloud.com`, `me.com`
   - `yahoo`: `yahoodns.net`, `yahoo.com`, `aol.com`
   - `fastmail`: `messagingengine.com`, `fastmail.com`
   - `zoho`: `zoho.com`, `zoho.eu`, `zoho.in`
   - `other`: `mx:<etld+1>` for each distinct registrable MX host
4. Two emails **overlap** if:
   - their normalized domains are equal, **or**
   - their canonical provider-bucket sets intersect (non-empty intersection).

Example: `alice@gmail.com` and `alice@acme.io` where `acme.io` uses Google Workspace both map to `{google}` and are **rejected**. `alice@gmail.com` (`{google}`) and `alice@proton.me` (`{proton}`) are disjoint and **allowed**.

### 4.2 Privacy-preserving cross-check attestation (set-level)

1. User verifies one or more recovery emails on HandCash via OTP (`issueEmailOtp` / `verifyEmailOtp`).
2. HandCash resolves the union of MX buckets across its verified list (`buckets_1`) and domain hashes (`domainHashes_1`), returning a short-lived signed attestation (TTL 15 min) bound to `authorityPubKeyHash`:
   - `{ v: 1, operator: "handcash", authorityPubKeyHash, emailDomainHashes: [...], mxBuckets: [...], checkedAt, exp, sig }`
   - Raw email addresses are **never** included in the attestation sent to Haste.
3. Client submits Haste's recovery email(s) and HandCash's signed attestation to Haste Arcade.
4. Haste verifies HandCash's signature (pinned operator pubkey), checks expiry and `authorityPubKeyHash`, independently resolves the union of its own MX buckets (`buckets_2`) and domain hashes (`domainHashes_2`), and **rejects (`409 mx-provider-overlap`)** if either intersection is non-empty.
5. Each operator stores the peer's latest `peer_mx_buckets` and `peer_email_domain_hashes` (never raw peer emails) to recheck on future email additions and at release time.

### 4.2a User-managed email list rules

- Users can **list, add, and remove** recovery emails independently on HandCash and Haste from Settings.
- **Add:** requires OTP verification of the new email + signed device request + fresh peer MX attestation; rejects duplicate normalized emails, rejects any overlap with the peer's domains/MX buckets (`409 mx-provider-overlap`), and alerts all existing verified emails and active devices.
- **Remove:** requires signed device request; refuses removing the **last** verified email while a share is enrolled (`409 last-recovery-email` — delete the share first to opt out); alerts all remaining emails, the removed email, and active devices.
- **Security note:** adding more emails to one operator improves resilience against losing an inbox, while allowing any single inbox in that operator's array to start OTP recovery on that side — mitigated by the 7-day wait, all-inbox alerts, active-device cancel, and the disjoint peer operator.

### 4.3 Release-time MX recheck & forwarding caveat

- At `POST /share/retrieve/start`, each operator re-resolves its own email domain's MX records and compares against the peer's stored `peer_mx_buckets` / latest attestation.
- If DNS was migrated after enrollment so both domains now share a provider, release **fails closed (`409 mx-provider-overlap`)** until the user rotates one email to a disjoint provider (or recovers via another path such as a second device, BRC-157 phrase, or optional local slice C).
- **Known limit:** MX checks cannot detect mailbox-level auto-forwarding rules (e.g., forwarding Proton mail into Gmail). Enrollment UI must display one short warning telling users not to forward Email #1 and Email #2 into the same inbox.

## 5. Protocol & Route Specification (BRC-154 Upgrade)

Legacy `GET/PUT/DELETE /share` routes remain **disabled (`410`)** and are replaced with signed BRC-154 routes using `verifyRequestSignature` (with `REQUEST_SKEW_MS = 5m`) and single-use `used_nonces`.

| Method & path | Auth | Behavior |
|---|---|---|
| `GET /info` | Public | Operator ID, BRC-154 version, auth method (`email-otp`), `releaseWaitSeconds: 604800`, pinned operator attestation pubkey, `lifecycle` block |
| `POST /auth/start` | Rate-limited (IP + email) | Start Email OTP (`issueEmailOtp`: 3/10m, 10m TTL); resolves and returns MX bucket status; never returns `devCode` outside isolated `ENVIRONMENT=development` + `ALLOW_DEV_OTP=true` |
| `POST /auth/complete` | OTP code | Consumes code once (`verifyEmailOtp`, max 5 tries); issues short-lived scoped session token + signed MX attestation (on HandCash) |
| `POST /share/enroll` | Session + signed body | Stores 1 BRC-140 share (`threshold >= 2`) sealed at rest; binds `authority_pub_key_hash`, `integrity`, `peer_mx_buckets`, `peer_email_domain_hash`; enforces `PRIMARY KEY (account_hmac)` |
| `POST /share/rotate` | Session + signed body | Replaces existing share in place (same account slot, increments `epoch`); rejects lowering `threshold < 2` |
| `POST /share/delete` | Session + signed body | Deletes stored share and invalidates pending releases (used when migrating away or to 0-operator split) |
| `GET /emails` | Signed active-device request (or OTP session) | Lists this operator's verified recovery emails (masked or full for owner) plus current MX bucket set and peer-overlap status |
| `POST /emails/add` | OTP (new email) + signed body + peer MX attestation | Adds a verified email to this operator's array if disjoint from peer's domains/MX buckets; alerts existing emails + active devices |
| `POST /emails/remove` | Signed active-device request (or OTP session) | Removes a recovery email if at least 1 verified email remains while enrolled; alerts remaining emails, removed email, and active devices |
| `POST /share/retrieve/start` | OTP (any verified email in operator's array) + signed body with ephemeral `pk_rec` | Rechecks full-set MX separation; records `release_requests` row (`state = 'waiting'`, `release_at = now + 7d`); alerts all active devices + **all** verified emails on both operators with single-use cancel tokens |
| `POST /share/retrieve/cancel` | Signed active-device request **or** email cancel token | Transitions `waiting|ready → cancelled`; invalidates `pk_rec` |
| `POST /share/retrieve/device-returned` | Signed active-device presence | **Hard-cancels** any pending release (`waiting|ready → cancelled`, burns `pk_rec`) whenever an existing device checks in after `request.created_at` |
| `POST /share/retrieve/claim` | Signed body bound to `pk_rec` | Only when `state = 'waiting'` and `now >= release_at` and not cancelled and no device returned; atomically `UPDATE ... SET state = 'claimed' WHERE state = 'waiting'`, returns share **sealed to `pk_rec`** |

### 5.1 Sealing & crypto boundary

- **Never return raw plaintext share JSON over bearer `GET`.**
- Recovering device generates a fresh ephemeral X25519 keypair `(sk_rec, pk_rec)` per operator per release attempt.
- Operator seals the share payload to `pk_rec` using **X25519 + HKDF-SHA256 + AES-256-GCM** (matching the repo's non-BSV/internal crypto boundary: `HCX1`/`HDP2` standard primitives, no BRC-2 `V2C*P2S`).
- `pk_rec` is strictly single-use and cleared/burned once `claimed` or `cancelled`.

### 5.2 Release state machine

```text
idle → otpVerified → waiting (7d) → ready (now >= release_at) → claimed (terminal)
                         │                │
                         ├── deviceReturned (last_seen_at >= created_at) ──→ cancelled (terminal, burns pk_rec)
                         ├── cancel (device or email link) ──→ cancelled (terminal)
                         └── ttlExpired ──→ expired (terminal)
```

- Every transition uses a guarded conditional `UPDATE ... WHERE state = ?` so a release cannot be approved or claimed twice.
- Fixed v1 wait: `RELEASE_WAIT_MS = 7 * 24 * 60 * 60_000` (7 days; no custom wait knob in v1).
- `device-returned` check: compares `last_seen_at >= request.created_at` (not `created_at - 7d`, so a user who truly lost their phone today is not falsely blocked). If a device was seen within the prior 7 days before `retrieve/start`, the UI shows a non-blocking hint suggesting `scan_login` instead.
- Optional post-recovery **30-day freeze** notice or immediate key rotation prompt guides the user to run vault rotation (`docs/specs/vault-rotation.md`) once funds are accessible.

## 6. Key Split & Client Recovery Flow (`HANDCASH-DESKTOP` / Mobile)

1. **Enrollment (zero user-held secrets):**
   - Device generates 256-bit `root_key` locally and calls `create_brc140_shares(root_key, 2, 2)` (`handcash-primitives/src/brc140.rs`) → `(S1, S2)`. This path stays strictly **`2-of-2`** (no hidden 3rd OS-keychain slice); users who want local/self-managed copies use normal backups (BRC-157 phrase, manual BRC-140 slices, emergency key, `.brc39`).
   - User verifies one or more HandCash recovery emails (`S1`) and one or more non-overlapping Haste Arcade recovery emails (`S2`).
   - Client verifies both enrollment ACKs before reporting recovery as active; raw shares are zeroized from memory.
2. **Recovery (all devices lost):**
   - New device requests release from HandCash (Email #1 OTP + fresh `pk_rec_1`) and Haste Arcade (Email #2 OTP + fresh `pk_rec_2`).
   - **Alerts:** HandCash alerts all active devices (via BRC-33 messagebox / device list) and all verified HandCash recovery emails; **Haste sends email alerts only** to all verified Haste recovery emails (zero extra messagebox infra for Haste). Every alert includes a single-use cancel link.
   - After `7d` with no cancel and no `device-returned`, the new device claims both sealed shares, decrypts locally with `sk_rec_1` and `sk_rec_2`, and calls `recover_root_key_from_brc140_shares([S1, S2])`.
   - Client verifies `integrity` and `authorityPubKey`, seals `root_key` into local OS keychain, restores BRC-39 history (`recomposeWallet`), and prompts rotation to a fresh split.

## 7. Deployment Model (Selected: Option B — Separate Dual Enclaves)

**Decision:** Run **two completely separate enclaves** — one operated by HandCash on HandCash's cloud account, and one operated by Haste Arcade on Haste's own cloud account (ideally a different cloud provider), with zero shared databases, storage, mail credentials, or keys. The only shared artifact is the **reproducibly built enclave image** (tagged commit, measurement fingerprinted on BSV). Neither enclave ever sees the other's share; the recovering device fetches each `pk_rec`-sealed share separately and rebuilds the key locally.

Both models below share the **exact same** BRC-140/BRC-154 wire format and Email #1 / Email #2 different-MX rule above:

| Dimension | Option A: Plain dual-service (not selected) | Option B: Separate dual enclaves (**selected**) |
|---|---|---|
| Runtime | HandCash Worker + Haste Worker (separate accounts/DB/R2/mail) | Two separate reproducibly built Nitro/TDX confidential VMs on separate clouds |
| Insider / DB-breach safety | Operators hold KMS keys; relies on isolation + 7d wait + alerts | Hardware attestation (`PCR`/`MRTD`), anti-rollback, BSV release/cancel log |
| Effort & recurring cost | Lowest (reuses existing `BRC-CLOUD` OTP/D1/R2 stack) | High (14–22 wks, confidential VM fleet, partner SLA) |
| Custody / legal gate | **Required** (two contracted operators jointly hold threshold) | **Required** (two contracted operators jointly hold threshold) |

## 8. Open Decisions

1. **Deployment model (decided):** **Option B — separate dual enclaves** (HandCash and Haste each run their own enclave on separate cloud accounts/providers, sharing only the reproducibly built BSV-fingerprinted image).
2. **Legal / custody clearance:** External counsel review confirming whether HandCash + Haste Arcade jointly holding `2-of-2` (plain or enclaved) is acceptable non-custodial operation in target jurisdictions.
3. **Wait & `device-returned` policy (decided):** Fixed **7-day wait** (`RELEASE_WAIT_MS = 604800s`, no custom wait knob in v1). **`device-returned` hard-cancels** (`waiting|ready → cancelled`, burns `pk_rec`) whenever an active device checks in with `last_seen_at >= request.created_at` (avoids leaving an attacker's request retrying and avoids falsely blocking someone who lost their phone today). Prior-7-day activity shows a non-blocking `scan_login` hint at `retrieve/start`.
4. **Alerts when HandCash is down (decided):** **Email only** on Haste Arcade (simpler, zero extra messagebox infra). HandCash handles active-device BRC-33 messagebox alerts on its side.
5. **Service lifetime & legacy flags:** This service is cheap enough to run indefinitely (no planned sunset). Confirm legacy `ENABLE_LEGACY_TRUSTHOLDERS` stays `false` permanently and `brc250-google` stays retired (`410`), with new routes under a versioned v2 prefix/capability.
6. **Optional 3rd slice (decided):** Keep strictly **`2-of-2`** (no hidden 3rd OS-keychain slice); users who want local copies back up their keys normally (phrase / manual slices / `.brc39`).
7. **Keyless fallback caveat:** Accept that if both email providers are permanently lost (or both operators shut down with no device left), keyless recovery cannot succeed — Layer 2 `.brc39` / optional phrase or manual slices remain available.

## 9. Verification & Acceptance Criteria (for Implementation)

- **Infra isolation:** Automated config check proving `haste` uses distinct account, DB, bucket, domain, mail credentials, and HMAC/signing keys from `handcash`.
- **MX separation (fail-closed):** Rejects identical domains, rejects `gmail.com` + Google Workspace custom domain (`{google}` overlap), rejects `outlook.com` + Microsoft 365 custom domain, rejects DNS timeout/null MX, rejects tampered/expired HandCash attestation, and rechecks at `retrieve/start`.
- **OTP & auth hardening:** Fails closed when mail credentials are missing outside isolated dev; max 5 attempts; single-use consumption; 3/10m rate limit; signature skew and `used_nonces` replay rejection.
- **No plaintext release:** Legacy `GET/PUT/DELETE /share` returns `410`; `retrieve/claim` requires `now >= release_at`, refuses cancelled/expired/`device-returned` requests, executes atomically once, and returns only `pk_rec`-sealed ciphertext.
- **Alerts & cancel:** At `retrieve/start`, all verified emails on both operators receive alerts (HandCash also alerts every registered active device via BRC-33 messagebox; Haste is email-only). Cancel links and signed active-device cancels both transition to `cancelled` and block `claim`.
- **1-share invariant & blind metadata:** `PRIMARY KEY (account_id)` rejects accumulating two shares; payloads contain zero balance, address, or transaction fields.
- **Multi-email management:** Adding/removing recovery emails verifies OTP, refuses cross-operator domain or MX-bucket overlap across the full union of both arrays, refuses deleting the last verified email while enrolled, and alerts all existing/removed emails plus active devices.
