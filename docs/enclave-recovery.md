# Enclave recovery (design)

Status: plan only, no code. Behind the "Secure enclave recovery is coming" line in Settings, HandCash Recovery.

Enclave recovery is the fallback for someone who has lost every signed-in device. It is not sign-in. A new device signs in with an email code plus approval from a device that is already signed in, and HandCash only relays. Enclave recovery is used only when no device is left to approve. The recovery phrase, the three BRC-140 slices and the emergency key stay available next to it. This document also compares simpler distributed BRC-140 alternatives (where HandCash holds at most one optional blind slice) and evaluates a progressive-security path that keeps Day 1 sign-up effortless.

## Goals

- A user who lost every device gets the wallet back without having saved a phrase or slices.
- No single party can recover the wallet: not HandCash, not Haste, not Google, and not someone who has taken over the user's email.
- Every release is slow, public and stoppable: it waits, alerts every device and the email address, can be cancelled, and is logged on Bitcoin SV before any share leaves a holder.
- Holders carry as little liability as possible. They keep one sealed share, see no balances, never co-sign and never hold the whole key.

## Non-goals

- Signing in on a new device (see `signin-separate-from-recovery`).
- Co-signing or spend limits. Holders never sign transactions.
- Replacing the recovery phrase, the slices or the emergency key.

## The split

The wallet's master key is split 2-of-3 with BRC-140 (`create_brc140_shares` in `native-desktop/crates/handcash-primitives/src/brc140.rs`, which defaults to a threshold of 2 out of 3):

| Share | Holder | Released after |
| --- | --- | --- |
| A | HandCash's enclave | the user's passkey, then the wait |
| B | Haste's enclave | an email code, then the wait |
| C | the user's device, in the OS keychain apart from wallet data | the device being unlocked |

Recovery after losing every device uses A and B. Share C covers a device whose wallet data is gone but whose keychain survived. With C plus one enclave share, only that holder's check and wait apply.

Each enclave holder speaks BRC-154 (Pluggable Backup Services for BRC-140 Share Vaults). It stores at most one share per account, the wallet never sends one holder enough shares to reach the threshold, and the key is rebuilt only on the user's device.

What each holder keeps:

- One share, sealed to the enclave's own key, so the operator's database and staff only ever see ciphertext.
- Keyed hashes (HMAC under an enclave-held key) of the account's lookup values: the passkey credential ID or the email address, and the wallet's authority public key. These are used to find the record, never to read it.
- The alert email address, sealed to the enclave like the share, because alerts have to reach it.
- Nothing about balances, addresses, transactions or the wallet's identity key.

A release hands back the share encrypted to a key the recovering device makes for that release. The enclave never sees the other share, so it can never rebuild the key.

## Each holder's own check

Google sign-in alone never reaches the threshold. Under `recovery-check-independent-of-google`, at most one holder may release on Google sign-in alone, and every other holder needs a check of its own. This design goes further: neither enclave accepts Google sign-in as a release check.

- **HandCash's enclave: a passkey.** It is registered at enrollment, and the enclave checks the WebAuthn assertion itself. A passkey synced only through Google Password Manager is hosted by Google and doesn't count; see the open questions.
- **Haste's enclave: an email code.** The code is sent by Haste's own sender, reusing the logic in `BRC-CLOUD/src/emailOtp.js` and `src/otpChallenges.js`: a hashed code, 10 minutes to live, 5 tries, 3 sends per 10 minutes. An inbox hosted by Google (Gmail, or a domain whose mail goes through Google) doesn't count. If the user only has such an inbox, Haste asks for a second passkey instead, from a different provider than the one HandCash checks.

A single compromise can therefore reach at most one share: a Google account, an inbox, a passkey provider, HandCash or Haste.

## Release

1. The recovering device makes a fresh release key and asks both holders, sending a signed request (reusing `signedBrc250Fetch` and the worker's `verifyRequestSignature` and `used_nonces` replay guard).
2. Each holder runs its own check, as described above.
3. Before anything else, each holder writes a release record to Bitcoin SV: holder ID, the keyed account hash, a hash of the release key and the release time. The share is not released unless the transaction is accepted.
4. Each holder alerts every signed-in device of the account (through the BRC-CLOUD message box and the device list) and the email address: "A recovery of your HandCash wallet starts on <date>. Not you? Cancel it."
5. The release waits. It starts at 7 days (`RELEASE_WAIT_MS` in today's worker). It never shortens on its own, and a device seen recently restarts the wait (today's worker answers `device-returned` in that case).
6. Any signed-in device, or the cancel link in the email, cancels the release on both holders. The cancellation is logged on Bitcoin SV too.
7. When the wait ends, each holder checks again that the release wasn't cancelled and that no device has been seen since. It then returns its share sealed to the release key (reusing `sealToPublicKey` in `workers/brc250-google/src/protocol.js`: ECDH, HKDF, AES-GCM) and logs the release on Bitcoin SV.
8. The device rebuilds the key locally (`recover_root_key_from_brc140_shares`), shows the recovery on its Activity row from start to finish, and asks the user to move the funds to a new key (see the refresh limits below).

A release can't be approved twice. Each step moves the request forward once (the worker's guarded `UPDATE ... WHERE state = ...`), and a release key is good for one release only.

## Reproducible builds fingerprinted on Bitcoin SV

- Both enclaves run only HandCash's enclave image, built reproducibly from a tagged commit. Haste runs the same image that HandCash runs.
- For each release, HandCash publishes the image's measurement (the enclave platform's code hash) in a Bitcoin SV transaction signed by HandCash's release key. Anyone can rebuild from source and compare.
- Before sending a share or a release request, Desktop checks the enclave's attestation. The measurement must match an on-chain fingerprint, and the attested public key must be the key the share is sealed to. A holder that fails the check gets nothing.
- A new image can unseal old shares only through a migration that the old image allows. That migration is itself fingerprinted, so an operator can't swap in a build that hands shares out.

## Refresh limits

Refreshing re-splits the same key and replaces the holders' shares. It only voids leaked shares from past versions that fell short of the threshold. It can't undo:

- a version leaked at threshold (for example, A and B both taken);
- the recovery phrase or the emergency key;
- BRC-140 slices the user downloaded;
- a device that was removed but kept its copy.

Only a new key, with the funds moved to it, fixes those. Desktop says so whenever it offers a refresh, and moving funds (via `docs/specs/vault-rotation.md`) is the next step after every completed recovery.

## Simpler distributed alternatives

The dual-enclave plan above solves total device and account loss without requiring the user to manage a backup, but it carries the heaviest operational and legal load: two independent enclave operators, reproducible builds, hardware attestation verification, on-chain release logging, a Haste operating agreement, and counsel sign-off on whether two operator-run enclaves that together reach threshold remain non-custodial.

Simpler BRC-140 layouts keep the same 2-of-N math while ensuring **HandCash holds zero slices, or at most one optional blind slice (always below threshold)**. Neither HandCash alone nor HandCash plus a contracted partner can ever reconstruct the wallet.

### Alternatives alongside dual enclaves

1. **User-controlled cloud or password manager + second user factor + optional 1 blind HandCash slice (2-of-3)**
   - **Slice 1 (user cloud or password manager):** Stored in the user's own cloud (iCloud Keychain / CloudKit private DB, Google Drive `appDataFolder` / Android Block Store, or user-chosen WebDAV/S3), ideally wrapped with a WebAuthn passkey PRF key so the cloud host sees only ciphertext—or stored directly in a user-managed password manager (1Password, Bitwarden, Apple Passwords, KeePassXC), which also works cleanly across Linux, macOS, Windows, iOS, and Android.
   - **Slice 2 (second independent user factor):** A second signed-in device, a passkey or password manager from a different provider than Slice 1, or an offline copy (paper, USB, hardware key).
   - **Slice 3 (optional blind HandCash slice):** One sealed BRC-140 slice held by HandCash via BRC-154 (`1 < 2`), released after an independent check, alert, and wait. If the user already has two user-controlled slices (for example, OS cloud + password manager, or cloud + second device), HandCash's slice can be omitted or removed completely.
   - **Provider-separation rule:** The same independence rule applies here. Slice 1 and Slice 2 (or Slice 1 and the check that releases HandCash's blind slice) must not sit behind the same account—Google Drive plus a Google Password Manager passkey, or Google Drive plus Gmail OTP, collapses 2-of-3 into one Google compromise.

2. **User devices + off-device slice (2-of-3 across devices)**
   - Spreading slices across a user's own devices (phone, laptop, spare tablet, paired via `DeviceHandoff` and `scan_login`) handles the most common real-world failure—losing one device—immediately through normal device-approved sign-in, without entering recovery at all.
   - Combining two user devices with one off-device slice (user cloud, password manager, trusted contact, or one optional blind HandCash slice) covers simultaneous loss of all devices.

3. **Trusted contacts & threshold social recovery (pure 2-of-3 / 3-of-5, or assisted with 1 blind HandCash slice)**
   - Using HandCash's existing contact list, BRC-78 sealing, and BRC-33 messageboxes (or in-person QR), the wallet seals one BRC-140 slice per chosen guardian (partner, family member, close friend, or advisor). Guardians hold opaque ciphertext they cannot read or spend; during recovery they confirm out-of-band (call or in person) before tapping Approve in HandCash.
   - **Pure threshold social recovery (0 HandCash slices):** Splitting 2-of-3 or 3-of-5 entirely across trusted contacts (optionally paired with a user cloud/password-manager slice) removes HandCash completely from recovery and resists remote account takeovers even if the user's email and cloud are both breached.
   - **Assisted social recovery (1 guardian + 1 optional blind HandCash slice):** For users who only want to involve one close person (such as a spouse), placing one slice with that contact, one in user cloud/device, and at most one blind slice with HandCash reaches 2-of-3 with minimal social setup and zero enclave ops.
   - Tradeoffs: social friction makes both variants a poor Day-1 requirement, and guardian churn (lost phone or uninstalled app) requires quiet periodic liveness checks and slice re-issue.

4. **Pure self-managed BRC-140 slices or 24-word phrase (shipped today)**
   - Already implemented in `handcash-primitives::brc140` (3 slices with destination hints, 24-word BRC-157 phrase, emergency key). Zero server dependence and zero legal ambiguity, but high Day-1 drop-off and human-error risk when forced during sign-up.

### Side-by-side comparison

| Model | Where slices live (2-of-N) | HandCash holds | Non-custodial / legal clarity | Infra & ops | Survives losing all devices? | Single-breach safety | Day-1 & recovery UX |
| --- | --- | --- | --- | --- | --- | --- | --- |
| **Dual enclaves (HandCash + Haste)** | HandCash enclave, Haste enclave, local keychain | 1 of 2 (with Haste = 2 of 2) | Needs counsel review (two service operators at threshold) | High: Nitro/TDX, reproducible builds, attestation, BSV log, Haste ops | Yes, even if Apple/Google cloud is lost too | High if passkey & email avoid same provider | Effortless Day 1; slow (7-day) automatic recovery |
| **User cloud / password manager + 2nd user factor + optional HandCash slice** | User cloud or password manager, 2nd device/passkey/password manager, optional HandCash blind slice | 0 or 1 (never threshold) | Clear: user controls threshold; no second operator at threshold | Low: standard BRC-154 endpoint + OS cloud/passkey APIs | Yes, while user retains cloud/manager or 2nd factor | High when cloud/manager and 2nd factor/check are separate providers | Near-effortless Day 1 on iOS/Android/macOS; fast recovery (minutes without HandCash slice) |
| **User devices + off-device slice** | Primary device, 2nd/3rd device, cloud/manager/contact/HandCash slice | 0 or 1 | Clear | Very low (reuses `DeviceHandoff` / `scan_login`) | Yes if off-device slice exists; instant if 1 device survives | High (device theft alone is 1 slice) | Requires 2nd device; instant everyday recovery |
| **Threshold social recovery (pure or assisted)** | 2–5 trusted contacts (BRC-33/78), optionally paired with user cloud or 1 blind HandCash slice | 0 (pure) or 1 (assisted) | Clear | Low (reuses contacts + BRC-33/78 messagebox) | Yes, even if all accounts are hacked | Very high (requires social + technical breach) | Too much friction for Day 1; fast human-approved recovery once set up |
| **Self-managed slices / 24-word phrase** | User's email/password manager/paper/USB | 0 | Clearest | None (shipped) | Yes, if user kept slices/phrase | High if stored in separate places | High Day-1 friction; manual paste recovery |

### Where enclaves still fit

Choosing the simpler distributed path first does not throw away the enclave design—it decouples it from launch risk:

- **Phase 1 (no enclave blocker):** Ship user-controlled cloud/passkey + second device + trusted contacts, with HandCash holding at most **one optional blind slice** over standard BRC-154. HandCash and its vendors never hold threshold.
- **Phase 2A (harden the single slice):** Move HandCash's one optional blind slice into a reproducible attested enclave. That shrinks database-leak and insider exposure on that slice with no client protocol break and no dual-operator custody question.
- **Phase 2B (optional dual-enclave fallback):** After counsel sign-off and Haste onboarding, offer HandCash + Haste enclaves specifically for single-device users who have no contacts or offline backup and want protection even against losing their Apple/Google cloud account.

## Preserving seamless sign-up and everyday convenience: progressive security

HandCash's core onboarding advantage is letting someone create a wallet and receive funds in seconds without facing a 24-word quiz up front. Desktop onboarding already offers **"Set up keys later"** (`DeferOnboardBackup` in `native-desktop/crates/handcash-app/src/native_ui/auth.rs`), which keeps sign-up fast—but leaves a deferred user with **no off-device key recovery** if they lose their device before returning to Settings.

### The non-custodial floor

To keep Day 1 effortless **without** sacrificing non-custodial guarantees, HandCash must **never** use a "custodial on Day 1, self-custodial later" shortcut (holding the full key or a threshold share set until the user upgrades). Temporary custody is still custody legally and creates a central theft target. Every stage below keeps HandCash at **0 or 1 slice (strictly below threshold)** from the moment the key is generated on the user's device.

### Progressive security ladder

Security hardens automatically in response to real usage milestones (first funds received, balance crossing soft thresholds, acquiring collectables/tokens, or signing in on a second device) rather than blocking sign-up:

| Stage | Trigger | Active recovery layout (threshold = 2) | User effort | HandCash holds |
| --- | --- | --- | --- | --- |
| **Stage 0: Day 1** | Wallet creation ($0 / pocket balance) | Device keychain + user OS cloud/passkey slice + optional 1 blind HandCash slice (independent check) | One native OS biometric/passkey tap; zero 24-word wall | 0 or 1 blind slice |
| **Stage 1: First funds** | First deposit / balance > ~$25–$50 | Extend existing set (`extend_brc140_shares`) to add a 2nd device (`DeviceHandoff`) or separate-provider slice | 10-second QR pair or 1-click slice save | 0 or 1 blind slice |
| **Stage 2: Real savings** | Balance > ~$250–$1,000 or valued items | Add 1–2 trusted contacts (BRC-33/78 sealed slice) or offline slice; offer 1-click **Remove HandCash slice** (fresh 2-of-3 split) | Pick a contact or print/save 1 slice | **0** (optional) |
| **Stage 3: Vault mode** | Large balance or user opt-in | Raise threshold (e.g. 3-of-5 with hardware passkey/offline) and/or rotate to a new vault root key (`docs/specs/vault-rotation.md`) | Guided vault rotation wizard | **0** |

### Why BRC-140 fits progressive hardening (and its exact limits)

- **Adding slices without re-doing old ones (`extend_brc140_shares`):** `native-desktop/crates/handcash-primitives/src/brc140.rs` already implements `extend_brc140_shares`, which evaluates the existing Shamir polynomial at new points. Moving from Stage 0 to Stage 1 (for example, adding a second device or a trusted contact to an existing 2-of-3 set to make it 2-of-4) requires zero re-backup of earlier slices.
- **Dropping weaker slices requires re-splitting (rotation):** Removing HandCash's blind slice or replacing a cloud slice at Stage 2 generates a fresh 2-of-3 polynomial and deletes the old blind slice. Per the Refresh limits section above, re-splitting voids single old slices (`< threshold`), which is safe when no threshold pair leaked.
- **Curing cloud exposure completely requires vault key rotation:** If a Stage 0 user later moves large savings into the wallet and wants zero historical cloud/passkey exposure on the root key, Stage 3 runs the vault root key rotation flow (`docs/specs/vault-rotation.md`), which hard-gates offline/hardware backup (`targetBackedUp`) before sweeping funds to a fresh master key.

### Everyday convenience (beyond Day 1)

Preserving HandCash's feel is as much about day-to-day use as sign-up:

- **Zero overhead on daily payments and apps:** Recovery slices never sit on the signing or spend path. Paying a contact, minting, or approving a BRC-100 app uses local device keys only—no enclave round-trips, no password-manager prompts, and no guardian involvement.
- **Instant new-device sign-in stays separate:** Signing in on a second device uses existing-device approval (`DeviceHandoff` / `scan_login`), taking seconds and never invoking a 7-day wait. Once signed in, the new device automatically makes everyday loss of a single phone or laptop a 10-second recovery instead of a week-long wait.
- **Silent background upkeep:** Extending a slice set to a newly paired device (`extend_brc140_shares`), keeping an encrypted OS cloud slice up to date, and checking that trusted contacts still hold their sealed slices (quiet BRC-33 liveness pings) happen in the background; the UI only surfaces a calm banner if a factor disappears or a balance crosses into the next protection tier.
- **Recovery speed matches the threat:** Losing one of two devices recovers immediately; losing all devices with user cloud + password manager or trusted contacts recovers in minutes (human-verified out of band, no 7-day delay); only paths that release a service-held slice (HandCash's optional blind slice or dual enclaves) enforce the 7-day cancellable wait to block silent remote takeovers.

### Honest evaluation of Day-1 convenience bottlenecks

Keeping Day 1 both effortless and strictly non-custodial has three concrete engineering edge cases that must be handled explicitly rather than glossed over:

1. **Single-ecosystem collapse on Day 1 (e.g., Android + Gmail):** If Slice 1 auto-saves to Google Drive / Android Block Store and HandCash's optional blind slice releases on Gmail OTP, Google controls both slices. On Day 1, HandCash should detect same-provider overlap and require an independent release factor for the blind slice (such as a separate passkey/device-alert wait, or an alternate email/SMS/contact), or keep Day 1 local-only until Stage 1 triggers on first deposit.
2. **Platform gaps in WebAuthn Passkey PRF:** Passkey PRF gives the cleanest one-tap encryption key for sealing a cloud slice on modern Apple, Android, and browser stacks, but support is uneven on Linux desktops (`handcash-aeon`) and older Android builds. Desktop Linux needs a clean fallback (OS keyring + user-chosen cloud/password-manager slice or second-device pairing from mobile) so it never silently downgrades to plaintext cloud storage.
3. **PIN-wrapped cloud slice vs. offline brute force:** A classic HandCash-style 4–6 digit PIN feels effortless, but a short PIN protecting a cloud blob can be brute-forced offline if the cloud account is breached. If a recovery PIN is offered for Stage 0, it must not rely on a plain local KDF alone—it needs rate-limited server participation (an OPRF/HSM key-stretching factor, or keeping the PIN-encrypted slice paired with HandCash's rate-limited blind slice) so an attacker who steals the cloud blob still cannot guess the PIN offline.

## What exists today

| Piece | Where | Reuse |
| --- | --- | --- |
| 2-of-3 split, local rebuild, and polynomial extension | `native-desktop/crates/handcash-primitives/src/brc140.rs` (`create_brc140_shares`, `recover_root_key_from_brc140_shares`, `extend_brc140_shares`) | as is |
| BRC-154 server shape, `/info` lifecycle block | `BRC-CLOUD/src/trustholder.mjs` | rewrite routes to the published profile |
| Email codes, hashed, rate limited | `BRC-CLOUD/src/emailOtp.js`, `src/otpChallenges.js` | Haste's check or blind-slice check; `sendNoticeEmail` for alerts |
| Signed requests, replay guard | `workers/brc250-google/src/protocol.js`, `index.js` | as is |
| Seal a share to the device | `sealToPublicKey` in `protocol.js` | as is |
| Release wait, device presence, refuse | `workers/brc250-google/src/index.js` (`release`, `presence`, `refuse`) | basis for wait and cancel |
| Signed-in device list & pairing | `BRC-CLOUD/src/deviceSignin.js`, `native-desktop/crates/handcash-app/src/scan_login.rs`, `DeviceHandoff` | alert targets, cancel, and Stage 1 second-device slice |
| Contact sealing & messagebox transport | BRC-78 sealing + BRC-33 messagebox (`handcash-app` / `BRC-CLOUD`) | Stage 2 trusted-contact slice delivery & release requests |
| Vault root key rotation | `docs/specs/vault-rotation.md` | Stage 3 fresh-key migration after recovery or security upgrade |

Gaps in today's code that this design closes:

- **The Google worker reaches the threshold through Google.** It holds share 0, releases it after Google sign-in and the wait, and share 1 is emailed to the user's inbox, which is usually Gmail. Google sign-in plus a Google-hosted inbox then makes 2 of 3.
- **The Google worker stores its share in plain text.** `host_share` is a plain D1 column, with no enclave and no sealing.
- **No release is logged on-chain, and the only alert is to the device that started the release.** Signed-in devices see pending requests only when they poll, and nothing is emailed.
- **`trustholder.mjs` predates the published BRC-154 profile.** It serves `GET/PUT/DELETE /share`, not `POST /share/enroll|retrieve|rotate|delete`, keeps a JSON file store, and accepts `dev-token` auth. BRC-CLOUD answers 410 on these routes (`ENABLE_LEGACY_TRUSTHOLDERS` is `false`).

## Steps

Two delivery tracks are possible; **Track A (simpler distributed recovery)** can ship first without waiting on enclave hardware or a dual-operator legal opinion, while **Track B (enclave hardening & Haste fallback)** layers on top of the same BRC-140/BRC-154 wire format:

### Track A — Progressive distributed recovery (Phase 1 candidate)

1. Bring `trustholder.mjs` to the published BRC-154 routes (`POST /share/enroll|retrieve|rotate|delete`) as a single optional blind slice (`1 < 2`), with provider-separation checks, alerts, and wait/cancel.
2. Add OS cloud / WebAuthn passkey PRF slice storage for Stage 0 (with explicit fallback where PRF or OS cloud is unavailable) and balance-triggered progressive prompts in onboarding/Settings.
3. Wire Stage 1 (`extend_brc140_shares` onto paired `DeviceHandoff` devices) and Stage 2 (BRC-78/BRC-33 trusted-contact slices + 1-click "Remove HandCash slice" re-split).

### Track B — Enclave hardening & Haste dual-enclave fallback (Phase 2)

1. The lawyer reviews the dual-enclave design and confirms it is non-custodial. Nothing in step 5 below ships before that.
2. Build the enclave image reproducibly, publish its fingerprint on Bitcoin SV, and add attestation checks to Desktop (usable first to harden HandCash's single blind slice without legal dependency on a second operator).
3. Add the release log on Bitcoin SV, alerts to every device and the email address, and cancel from any device or the email link, each with tests that fail first.
4. Desktop enrollment: replace "Secure enclave recovery is coming" with set-up, saved status per holder, and recovery shown on its Activity row.
5. Bring on Haste: the same image, its own email sender and its own domain, and an operating agreement.
6. Retire the Google worker: set its lifecycle to `sunset`, ask enrolled users to move to the new recovery flow and then move their funds to a new key, and delete the stored host shares at `retireAt`.

## Open questions

- **Lawyer:** is this setup non-custodial, given that HandCash and Haste each run a holder and together hold the threshold, even if only inside enclaves that release after the user's checks? Is Haste's role a custodian, a service provider or neither, and in which countries?
- **Collusion:** A and B together reach the threshold. Is the protection from attestation, on-chain logs and the wait enough, or should a third, independent enclave raise the split to 2-of-3 without HandCash?
- **Passkeys hosted by Google:** passkeys synced through Google Password Manager are hosted by Google. Do we refuse them, require a hardware key, or require that HandCash's and Haste's checks use different providers?
- **Inbox detection:** how do we tell that a custom domain's mail goes through Google (MX records at enrollment, rechecked at release)?
- **Enclave platform:** AWS Nitro, Intel TDX or another platform? Each has a different attestation format, vendor trust and cost, and Haste has to be able to run the same one.
- **Wait length:** is 7 days right, can the user choose a longer wait at enrollment, and what happens when one holder's wait has ended and the other's hasn't?
- **Alerts without HandCash:** if HandCash's servers are down, how do Haste's alerts reach the user's devices? Its own email only, or its own message box?
- **On-chain record:** who pays the fees, what exactly is written so the account can't be linked across releases, and what happens to a release while Bitcoin SV can't be reached?
- **Share C:** is the keychain copy worth having, given that losing every device usually means losing the keychain too?
- **Live Google users:** how long a sunset window do they get, and what happens to users who never return?
- **Phase 1 sequencing:** should we ship Track A (user cloud/passkey + second device + trusted contacts + optional 1 blind HandCash slice) ahead of dual enclaves so effortless non-custodial recovery isn't blocked on Haste and enclave ops?
- **Stage 0 on Linux & single-provider Android:** when WebAuthn PRF or provider separation isn't available at sign-up, do we default to local-only until first deposit, or offer a server-rate-limited recovery PIN alongside a cloud-encrypted slice?
- **Progressive nudge thresholds:** what balance/asset thresholds (e.g. $25–$50 for Stage 1, $250–$1,000 for Stage 2, higher for Stage 3 vault rotation) feel protective without nagging casual users?
- **Trusted-contact liveness:** how often should the wallet check that a guardian still holds their sealed slice (pinging over BRC-33 without exposing slice contents) and prompt to replace a stale guardian?
