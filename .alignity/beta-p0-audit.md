# HandCash Desktop (Pure-Rust `handcash-aeon`) — Beta P0 Privacy, Vault Security & UX Audit

**Audit scope:** `native-desktop/` (`handcash-shell`, `handcash-app` — both `ui/` and `handcash-aeon` `native_ui/`) vs. shared TS security/privacy invariants in `src/wallet/` and `src/components/`.
**Status:** All 8 P0 blockers resolved and verified (P0-1 through P0-8, including `handcash-aeon` `native_ui` parity for P0-3 and P0-5).

---

## Summary Table

| ID | Area | Blocker | Primary Location |
|----|------|---------|------------------|
| **P0-1** | Vault Custody | Silent plaintext fallback when OS keyring sealing fails (exposes `openSecret.v1` and vault on disk) | `native-desktop/src/durable.rs:245-258` |
| **P0-2** | Vault Custody | Onboarding persists passwordless auto-unlock secret (`mode=none`) before user completes Protect step | `native-desktop/crates/handcash-app/src/state.rs:3972-4156` |
| **P0-3** | Vault Privacy | Settings Recovery Backup reveals 24-word phrase, root key hex, and BRC-140 slices with zero password re-auth | `native-desktop/crates/handcash-app/src/ui/panels.rs:3102-3142` |
| **P0-4** | Network Privacy | `isNetworkDisabled()` kill-switch is completely absent in `native-desktop/` (bridge & background HTTP keep running) | `native-desktop/crates/handcash-app/src/brc100_native.rs:95-140`, `native_services.rs`, `state.rs` |
| **P0-5** | Cloud Privacy | Cloud history backup silently falls back to `PUBLIC_BRC_CLOUD_ORIGIN` when URL is unset/cleared (breaks opt-out) | `native-desktop/crates/handcash-app/src/native_services.rs:155-167`, `ui/panels.rs:4215-4265` |
| **P0-6** | BRC-100 Consent | `internalizeAction` auto-accepts arbitrary `basket insertion` without consent (and defaults `true` for session grants) | `native-desktop/crates/handcash-app/src/brc100_native.rs:198-219`, `1405-1456` |
| **P0-7** | Onboarding UX | "Recover an old HandCash wallet" & migration route to `Create`; `CreateKeysBackupPanel` Key Slices tab is broken | `native-desktop/crates/handcash-app/src/ui/auth.rs:1138-1166`, `1718-1797` |
| **P0-8** | Bridge Isolation | Legacy BRC-100 routes emit wildcard CORS `*`; `Originator` spoofing & scheme-stripped host matching hijack app grants | `native-desktop/src/brc100_server.rs:1757-1760`, `brc100_native.rs:233-320` |

---

## Detailed Findings & Remediation Specs

### P0-1 — Silent Plaintext Fallback on OS Keyring Seal Failure
- **Files:** `native-desktop/src/durable.rs:245-258` (`seal_if_vault`), `native-desktop/src/seal.rs:19-40`, `native-desktop/crates/handcash-app/src/state.rs:50` (`OPEN_UNLOCK_SECRET_KEY = "handcash.brc100.vault.openSecret.v1"`).
- **Root cause:** `DurableStore::seal_if_vault` checks `if !seal::is_available() { return value.to_string(); }` and also returns raw plaintext `value.to_string()` on `seal::seal` error or unseal read-back mismatch. Because both `VAULT_STORAGE_KEY` (`handcash.brc100.vault.v1`) and `OPEN_UNLOCK_SECRET_KEY` match `VAULT_PREFIX` (`handcash.brc100.vault`), any OS keyring unavailability or transient failure silently writes the passwordless unlock secret and vault record to disk in plaintext.
- **Impact:** Passwordless wallets store their wrap secret unencrypted beside the vault it decrypts; transient keyring errors silently downgrade at-rest vault protection without surfacing an error.
- **Fix:**
  1. Fail closed in `DurableStore::set` for `OPEN_UNLOCK_SECRET_KEY`: never persist it unsealed (return `false` if `!seal::is_available()` or sealing fails).
  2. Never silently downgrade an existing sealed `VAULT_KEY` to plaintext on transient keyring errors; propagate failure and maintain `VAULT_SEAL_STATUS_KEY`.
- **Verification:** Unit test in `native-desktop/src/durable.rs` asserting `set(OPEN_UNLOCK_SECRET_KEY, ...)` returns `false` and writes no file when keyring is unavailable, and that an existing sealed vault cannot be overwritten with plaintext.

---

### P0-2 — Premature Persistence of Passwordless Auto-Unlock Secret During Onboarding
- **Files:** `native-desktop/crates/handcash-app/src/state.rs:3972-3986` (`create_vault_onboard`), `3989-4004` (`restore_vault_onboard`), `4007-4027` (`restore_vault_root_key_onboard`), `4032-4156` (`install_scan_login_vault`); compare with `src/wallet/applyOnboardLock.ts:15-68` and `native-desktop/crates/handcash-app/src/ui/auth.rs:1060-1110`.
- **Root cause:** All four Rust onboarding entrypoints immediately call `self.set_open_unlock_secret(&wrap_str)` and `self.set_device_lock_mode("none")` before the user ever reaches `OnboardStep::Protect` (Fiat currency and Keys backup steps precede Protect).
- **Impact:** Closing or crashing the app mid-onboarding leaves the wallet persisted in passwordless auto-unlock mode (`try_auto_unlock()` at `state.rs:3723-3730`), unlocking without a prompt on next launch even though the user never selected "None". This directly violates the joined-device invariant in `applyOnboardLock.ts:53-68` (*"a joined device never opens without a prompt unless they pick that"*).
- **Fix:**
  1. Remove `set_open_unlock_secret` and `set_device_lock_mode("none")` from `create_vault_onboard`, `restore_vault_onboard`, `restore_vault_root_key_onboard`, and `install_scan_login_vault`.
  2. Keep `wrap_password` strictly in memory in `pending_onboard` until `apply_onboard_lock` runs upon explicit user confirmation on `OnboardStep::Protect` (and refuse `mode == "none"` when `!os_key_storage_available()`).
- **Verification:** Unit test confirming that after `create_vault_onboard` / `restore_vault_onboard` / `install_scan_login_vault` (before `apply_onboard_lock`), `open_unlock_secret()` is `None` and `should_auto_unlock()` is `false`.

---

### P0-3 — Recovery Backup Reveals Mnemonic, Root Key & Key Slices Without Password Re-Authentication
- **Files:** `native-desktop/crates/handcash-app/src/ui/panels.rs:3102-3142` (`WalletBackupPanel`); compare with `src/components/WalletBackupPanel.tsx:241-256` (`ConfirmPasswordGate`) and `native-desktop/crates/handcash-app/src/ui/panels.rs:4377-4430` (`WipeWalletPanel`).
- **Root cause:** `WalletBackupPanel` bypasses password re-authentication entirely (`"The wallet is unlocked; no password is needed to show backups."`), calling `revealed.set(true)` on a single click to display `services.current_mnemonic()`, `services.current_root_key_hex()`, and `services.load_or_issue_brc140_set()` (and permitting `rotate_brc140_set()`).
- **Impact:** Anyone with brief physical access to an unlocked password-protected desktop can exfiltrate the 24-word seed phrase, raw root private key hex, or 2-of-3 BRC-140 slices with one click, breaking parity with TS `WalletBackupPanel.tsx` and Rust `WipeWalletPanel`.
- **Fix:**
  1. Gate secret reveal (and BRC-140 slice rotation) behind `services.verify_password(&pw)` whenever `!services.is_no_device_lock()`.
  2. Clear revealed secret state when switching backup format tabs, navigating away, or locking the wallet.
- **Verification:** UI/unit test verifying `WalletBackupPanel` renders a password prompt when `has_memorable_password()` is true, rejects wrong passwords without calling `current_mnemonic()`/`current_root_key_hex()`/`load_or_issue_brc140_set()`, and only reveals after `verify_password` succeeds.

---

### P0-4 — Missing Network Kill-Switch (`isNetworkDisabled`) Enforcement Across Pure-Rust Runtime
- **Files:** `native-desktop/crates/handcash-app/src/brc100_native.rs:95-140` (`handle_brc100_request`), `native-desktop/crates/handcash-app/src/native_services.rs:76-108` (`upload_support_logs`) & `328-500` (`upload_brc39_cloud_with_base`), `native-desktop/crates/handcash-app/src/state.rs:1700` (`fill_item_art_remote`), `3337-3372` (`spawn_holding_service`), `3375-3438` (`maybe_sync_missing_identities_from_peers`); compare with TS contract in `src/wallet/auditP0P1Fixes.test.ts:83-124`.
- **Root cause:** `networkDisabled` / `isNetworkDisabled` is not implemented anywhere in `native-desktop/`. Even if a user enabled offline mode in durable prefs, the Rust BRC-100 bridge, device-peer handler, header fetcher, BRC-249 holding poller (5 s loop), cloud BRC-39 backup/restore, support log uploader, market/FX pollers, and remote inscription media fetcher all continue issuing network traffic.
- **Impact:** Offline / network-disabled mode is silently ignored, leaking IP address, identity keys, and live bridge responses (`200` instead of `503 NETWORK_DISABLED`).
- **Fix:**
  1. Add `is_network_disabled()` / `set_network_disabled()` on `AppServices` backed by the exact TS durable key (`src/wallet/networkPrefs.ts`).
  2. Fail closed with `503 NETWORK_DISABLED` at the top of `handle_brc100_request` and the device-peer handler.
  3. Guard all outbound network calls (`HeaderFetcher`, `upload_brc39_cloud*`, `fetch_remote_brc39*`, `upload_support_logs`, `spawn_holding_service`, `spawn_sync_identities_from_peers`, `fill_item_art_remote`, FX/market fetchers, messagebox) so zero outbound sockets open when disabled.
- **Verification:** Rust test suite mirroring `src/wallet/auditP0P1Fixes.test.ts:83-124` asserting `503 NETWORK_DISABLED` on BRC-100/device-peer and zero outbound HTTP requests across backup, logs, headers, and holding services.

---

### P0-5 — Cloud History Backup Silently Falls Back to HandCash Public Cloud When Opted Out
- **Files:** `native-desktop/crates/handcash-app/src/native_services.rs:155-167` (`resolved_history_base_url`), `native-desktop/crates/handcash-app/src/ui/panels.rs:4215-4265` (`HistoryBackupPanel`); compare with `src/wallet/historyBackupPrefs.ts:15-48`.
- **Root cause:** `resolved_history_base_url` unconditionally substitutes `crate::state::SUGGESTED_HISTORY_BACKUP_BASE_URL` (`PUBLIC_BRC_CLOUD_ORIGIN`) whenever `prefs.effective_base_url()` is empty or non-HTTP. In `HistoryBackupPanel`, clearing the custom host sets `base_url = ""` (labeled "Use default"), leaving no file-only / cloud opt-out state.
- **Impact:** Users who clear the backup host or expect local/file-only backups still send signed `X-HandCash-Identity` HEAD probes, holder checks, and BRC-39 blobs to HandCash's default cloud server, violating gateway privacy and opt-out expectations.
- **Fix:**
  1. Change `resolved_history_base_url` to return `Option<String>` matching `src/wallet/historyBackupPrefs.ts`: explicit empty `baseUrl` (or opt-out sentinel) means **file-only / no remote backup host** and returns `None`.
  2. Expose an explicit "File-only (no cloud backup)" choice in `HistoryBackupPanel` separate from "Use HandCash cloud" and custom URL.
  3. Refuse/skip cloud upload, remote HEAD probes, and remote history fetches whenever `resolved_history_base_url` is `None`.
- **Verification:** Unit tests verifying `resolved_history_base_url` returns `None` when opted out and that `upload_brc39_cloud` / background sync issue zero HTTP requests to `PUBLIC_BRC_CLOUD_ORIGIN`.

---

### P0-6 — `internalizeAction` Auto-Accepts Arbitrary Basket Insertions & Defaults `true` for Session Grants
- **Files:** `native-desktop/crates/handcash-app/src/brc100_native.rs:125-133`, `162-177`, `198-219`, `341-351` (`sensitive_method`), `1405-1456` (`internalizeAction` `"basket insertion"` branch).
- **Root cause:**
  1. For session-only grants (`duration == "session"`), `persisted_app` is `None`, yet line 198 computes `persisted_app.as_ref().and_then(|a| a.accept_incoming_funds).unwrap_or(true)` — silently enabling `auto_accept_receive = true`.
  2. `auto_accept_receive` bypasses `request_consent` for the *entire* `internalizeAction` payload, including `protocol == "basket insertion"` (lines 1405-1456), which writes arbitrary UTXOs, tags, `customInstructions`, and `1sat` collectable entries straight into the wallet engine and UI.
  3. Separately, `sensitive_method` (`brc100_native.rs:341-351`) allows connected origins to silently call `getBalance`, `listActions`, `listBntAssets`, `listCountersignedAssets`, `listCertificates`, `discoverByIdentityKey`, `discoverByAttributes`, `getLegacyAddress`, and `listMigrationTxids` without fine-grained scope checks.
- **Impact:** Any session-connected or persisted web app can silently inject spam/phishing collectables, arbitrary basket outputs, and unreviewed metadata into the user's wallet without a consent prompt, and harvest full balance/history/certificate/legacy-address data on a basic connect grant.
- **Fix:**
  1. Default `auto_accept_receive` to `false` when `persisted_app` is `None`.
  2. Restrict `auto_accept_receive` strictly to verified `wallet payment` outputs; require interactive user consent whenever `outputs` contains any `"basket insertion"` (or unknown protocol) entry.
  3. Enforce per-capability/origin authorization on sensitive wallet read methods (`getBalance`, `listActions`, `listCertificates`, `getLegacyAddress`, `listMigrationTxids`) per BRC-100/Packet F rules.
- **Verification:** Unit tests in `brc100_native.rs` asserting (a) session-granted origin calling `internalizeAction` prompts for consent, (b) persisted origin with `accept_incoming_funds: Some(true)` still prompts when `outputs` includes `protocol: "basket insertion"`, and (c) unauthorized origins cannot silently enumerate balance/certificates/legacy addresses.

---

### P0-7 — Broken Onboarding Entry & Key-Slices Backup UX (`auth.rs`)
- **Files:** `native-desktop/crates/handcash-app/src/ui/auth.rs:1138-1148` (`"Recover an old HandCash wallet"`), `1158-1166` (`DeviceSignInPanel` `on_start_migration`), `1718-1797` (`CreateKeysBackupPanel`).
- **Root cause:**
  1. Both the "Recover an old HandCash wallet" link on `OnboardEntryPanel` (`auth.rs:1143`) and `on_start_migration` in `DeviceSignInPanel` (`auth.rs:1161`) set `auth_mode.set(AuthFormMode::Create)` instead of opening legacy HandCash recovery/migration — even when `recovery_only` is true (where wallet creation is supposed to be blocked).
  2. In `CreateKeysBackupPanel` (`auth.rs:1718-1797`), clicking the "Key slices" tab sets `backup_kind.set("split")`, but the panel body unconditionally renders `ol.recovery-phrase-grid` (the mnemonic words, never BRC-140 slices) while hiding the "Copy phrase" button (`if cur_kind == "phrase"` at line 1775). Because `can_confirm = *phrase_copied.read()`, switching to "Key slices" leaves the primary CTA permanently disabled and shows the wrong backup artifact.
- **Impact:** Legacy HandCash users attempting migration/recovery are routed into new wallet creation, and new users choosing the flagship 2-of-3 BRC-140 key-slice backup during onboarding hit a dead-end screen.
- **Fix:**
  1. Route "Recover an old HandCash wallet" and `on_start_migration` to the actual legacy recovery/migration mode (never `AuthFormMode::Create`, especially under `recovery_only`).
  2. Render `KeySliceList` (`load_or_issue_brc140_set`) in `CreateKeysBackupPanel` when `cur_kind == "split"`, enable confirmation once `saved_slices.len() >= threshold`, and record `mark_keys_backup_confirmed("split")`.
- **Verification:** Component/integration tests for `AuthScreen` entry actions (`recovery_only = true/false`) and `CreateKeysBackupPanel` toggling between `phrase` and `split` tabs through confirmation.

---

### P0-8 — Legacy Bridge Wildcard CORS, Unauthenticated `Originator` Impersonation & Scheme-Stripped Origin Matching
- **Files:** `native-desktop/src/brc100_server.rs:1757-1760` (legacy `OPTIONS`/responses with `Access-Control-Allow-Origin: *`), `1301-1306` (`spend_request_key`), `native-desktop/crates/handcash-app/src/brc100_native.rs:233-267` (`normalize_origin_host`, `plaintext_host_allowed`), `281-320` (`request_origin`).
- **Root cause:**
  1. Non-BRC-185 legacy routes on `127.0.0.1:3321` return `Access-Control-Allow-Origin: *` (unlike BRC-185 routes which reflect validated exact origins and reject `Origin: null` and non-loopback `Host`).
  2. When no `Origin` header is sent (non-browser caller), `request_origin` (`brc100_native.rs:306-320`) trusts any self-declared `Originator` header and normalizes it identically to a browser `Origin` via `normalize_origin_host` (`brc100_native.rs:233-250`). Any local process can send `Originator: https://trusted-app.com` (with no `Origin` header) and inherit the persisted `ConnectedAppRecord` granted to `https://trusted-app.com`.
  3. `normalize_origin_host` strips the URL scheme (`http://` vs `https://`), and `plaintext_host_allowed` (`brc100_native.rs:256-267`) allows plaintext `http://` across all RFC1918 (`10.*`, `192.168.*`, `172.16-31.*`), link-local (`169.254.*`), and `*.local` hosts — enabling scheme-downgrade grant reuse (`http://host` matching an `https://host` approval).
- **Impact:** Cross-process origin impersonation of any approved web app, scheme-downgrade hijacking on LAN/mDNS hosts, and overly permissive wildcard CORS on legacy bridge endpoints.
- **Fix:**
  1. Enforce validated exact-origin CORS reflection and reject `Origin: null` / non-loopback `Host` on legacy bridge routes (matching BRC-185).
  2. Preserve scheme in app grant keys (never match `http://` against an `https://` grant) and restrict plaintext `http://` origins to strict loopback (`localhost`, `127.0.0.1`, `[::1]`) unless explicitly opted in.
  3. Namespace non-web `Originator`-only callers separately from browser `Origin` grants (or require BRC-185 context/epoch binding) so an unverified `Originator` header can never reuse a browser `Origin`'s persisted permissions.
- **Verification:** Tests in `brc100_server.rs` and `brc100_native.rs` asserting: (a) legacy routes never emit `Access-Control-Allow-Origin: *` and reject `Origin: null`; (b) a request with `Originator: https://approved.example` and no `Origin` does NOT match a browser grant for `https://approved.example`; (c) `http://192.168.1.5` does not match an `https://192.168.1.5` grant and is rejected by default.
