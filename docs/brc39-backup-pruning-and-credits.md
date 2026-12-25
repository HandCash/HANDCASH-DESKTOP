# BRC-39 Hosted Backup: Pruning, Allowances & Prepaid Dev-Key Credits

> **Status:** Agreed implementation plan (docs-only; no Rust, TypeScript, or Worker code changes yet).
> **Cross-references:** Cost & pricing background in `../BRC-CLOUD/docs/brc39-backup-pricing.md`; wallet layer boundaries in [`docs/specs/custody-and-sync.md`](./specs/custody-and-sync.md) and [`docs/specs/persistence-funnel.md`](./specs/persistence-funnel.md); exit portability in [`docs/wallet-exit-portability.md`](./wallet-exit-portability.md).

## Goals & Non-Negotiable Invariants

- **Restores are always free:** `GET` and `HEAD` against `/v1/wallets/{id}/*` remain uncapped and free forever — even if a daily upload cap is reached or a prepaid credit balance is zero. Users can always restore or exit to a self-hosted BRC-39 host.
- **Zero-friction consumer default:** Regular users never see paywalls, upgrade popups, or interrupted backups.
- **Zero D1 rows on the hot `PUT` path within allowance:** Pruning, daily upload caps, and handle-holder tier checks run against R2 + `env.KV` so normal backup uploads add no D1 reads or writes.
- **Strict layer boundary:** Hosted backup remains purely `historyReplica` (`docs/specs/custody-and-sync.md`); Dashboard Refresh (`chainIngest`) never triggers backup uploads or quota checks, and Settings restore remains merge-only.
- **No silent main-wallet drains:** High-volume / dev-key overage uses an explicit, isolated prepaid credit balance in Settings.

---

## 1. Safe Prefix-Scoped R2 Version Pruning & Daily Upload Caps (`brc-cloud`)

Today, every backup `PUT` writes both an immutable version copy under `wallets/{identityKey}/versions/{ts}-{nonce}/{objectName}` and the live tip under `wallets/{identityKey}/{objectName}` with no TTL or version cap. Bounding version retention and daily upload volume cuts fleet R2 storage costs by 10x-100x and closes runaway-loop abuse exposure.

### 1.1 Prefix-Scoped Version Pruning

- **Strict prefix scope:** Only list and delete objects under `wallets/{identityKey}/versions/`. **Never** touch live tips at `wallets/{identityKey}/{objectName}` (covering `wallet.brc39`, `custody.journal`, `notices.journal`, `account-meta.json`, `vault-meta.json`, and `holder.json`).
- **Replay-window guard (`> 10 min`):** Never delete any version younger than **10 minutes** (strictly exceeding `AUTH_MAX_SKEW_MS` of 5 minutes) so write-once R2 version keys remain valid replay nonces. Parse the creation timestamp from `{ts}-{nonce}`, falling back to `obj.uploaded` for `legacy-*` keys.
- **Per-object retention policy:** For each `(identityKey, objectName)` independently, sort eligible versions newest-first, keep the **latest 10 versions**, and delete anything beyond the latest 10 **or** older than **30 days** (always subject to the `> 10 min` guard).
- **Execution layers:**
  1. **Hot-path async prune:** Trigger best-effort per-object pruning inside `ctx.waitUntil(...)` after each successful `PUT` in `handleHistory`.
  2. **Scheduled sweep:** Run a bounded, prefix-scoped sweep in `scheduled()` to clean up idle accounts and any missed `waitUntil` runs.
  3. **Defense-in-depth lifecycle rule (optional):** An R2 bucket lifecycle rule strictly scoped to `wallets/*/versions/` (never bucket-wide) as a backstop.

### 1.2 Per-Identity Daily Upload Byte Caps

- **KV-backed counter (0 D1 rows on hot `PUT`s):** Track rolling UTC-day uploaded bytes per `identityKey` in `env.KV` under `history-bytes:{identityKey}:{YYYY-MM-DD}` with TTL set to the next UTC midnight plus a small buffer.
- **Pre-write enforcement:** Check the daily byte counter **before** writing to R2.
- **Over-cap behaviour:** Reject over-cap `PUT`s with HTTP **`429 Too Many Requests`**, JSON error `daily-upload-cap`, and a `Retry-After` header pointing to UTC midnight — unless the identity has an active prepaid credit balance covering the overage.
- **Reads uncapped:** `GET` and `HEAD` restores bypass daily caps and remain free.

### 1.3 Required Unit Test Coverage (`brc-cloud`)

- Live tips `wallets/{id}/{objectName}` are never deleted during pruning.
- Versions `<= 10 min` old are never pruned even when more than 10 versions exist (replay-nonce safety).
- Versions beyond the latest 10 or older than 30 days are pruned per object without affecting sibling objects (`wallet.brc39` vs `custody.journal`, etc.).
- Daily upload byte caps reject over-cap `PUT`s with `429` (`daily-upload-cap`) while continuing to allow `GET`/`HEAD` restores.

---

## 2. Free & Invisible Backups, Handle Holder Perk & Settings Indicator

### 2.1 Allowances & Automatic Handle Holder Perk

| Tier | Eligibility | Tip Allowance | Daily Upload Cap | Version Retention | Hot-Path D1 Cost |
|---|---|---:|---:|---:|---:|
| **Standard (Free)** | All wallets by default | ~15 MB total tip | 256 MB / UTC day | Latest 10 versions / 30 days | 0 rows |
| **Handle Holder Perk (Free, automatic)** | Active unrevoked handle (`handles` where `identity_key = ? AND revoked = 0`) | Up to 96 MB `wallet.brc39` | 1 GB / UTC day | 25-50 versions / 90 days | 0 rows (KV-cached) |
| **Prepaid Credits** | Explicit opt-in top-up in Settings | Expanded / metered overage | Metered overage | Expanded / metered | 0 rows within free/perk allowance; D1 debit only on overage |

- **KV-cached handle check:** Cache active handle ownership in `env.KV` alongside `RESOLVE_CACHE-ik:{identityKey}` and invalidate on handle claim, transfer, or revocation. Normal backup `PUT`s read only KV (0 D1 rows).
- **Invisible by default:** Regular users do not configure plans or approve billing; if they hold an active handle, the expanded allowance activates automatically.

### 2.2 Quota Endpoint & Desktop Settings UI

- **Read-only endpoint:** `GET /v1/wallets/{id}/backup-quota`
  - Authenticated with `HandCash-request-v1` (`consumeNonce: false`).
  - Returns current tier (`free` | `handle_holder` | `prepaid`), current tip usage bytes, daily uploaded bytes, effective caps, version retention policy, and prepaid credit balance (if any).
- **Desktop Settings UI:**
  - Displays a quiet, non-intrusive allowance bar inside **Settings -> History backup** (no modal nags or onboarding interruptions).
  - Shows a subtle *Handle holder perk active* indicator when the handle-holder tier applies.

---

## 3. Isolated Prepaid BRC-105 / BRC-29 Credit Balance (High-Volume Dev-Key Businesses)

High-volume operators and businesses running dev keys can exceed consumer free/perk limits without risking surprise spend or draining their primary wallet.

### 3.1 Explicit Isolation & BRC-52 Rotation Safety

- **Explicit top-up only:** Settings exposes a dedicated prepaid backup credit balance with an explicit user-initiated top-up action. Backups never silently auto-drain the user's main wallet.
- **Client-identity keying (rotation-safe):** D1 credit tables are keyed strictly by client `identity_key` — never by server key, session token, or BRC-52 certificate serial:
  - `backup_credit_accounts` (keyed by client `identity_key`, current credit balance & metadata)
  - `backup_credit_topups` (quoted/fulfilled top-ups, `UNIQUE(payment_txid)`)
  - `backup_credit_ledger` (append-only top-up credits and overage debits keyed by client `identity_key`)
- **Consolidated server key & BRC-52 verification:**
  - Payment outputs are derived per top-up via `deriveBrc29Output()` (`src/brc29.js`) using the active consolidated `SERVER_PRIVATE_KEY` (`src/serverDevKey.js`), with `prefix = 'backup-credit'` and `suffix = topupId`.
  - **Client verification before paying:** Before signing and funding a top-up, the client verifies the server's BRC-52 `serverCertificate` (chained to the pinned HandCash root authority key `HANDCASH_SERVICE_ROOT_KEY`) to confirm the payment destination key is authorized.
  - Because balances live under client `identity_key`, rotating `SERVER_PRIVATE_KEY` / `SERVER_CERTIFICATE` never loses or orphans any client's prepaid credit balance.

### 3.2 Top-Up & Overage Draw-Down Flow

1. **Quote:** Client calls `POST /v1/backup/credits/quote` (authenticated), receiving `topupId`, `priceSats`, BRC-29 `derivationPrefix` (`backup-credit`), `derivationSuffix` (`topupId`), target output script, and the server's BRC-52 `serverCertificate`.
2. **Verify & Pay:** Client verifies `serverCertificate`, builds the BRC-29 P2PKH output locally via `wallet.createAction()`, and submits Atomic BEEF to `POST /v1/backup/credits/topups/{id}/fulfil` (or inline via BRC-105 `402` + `X-BSV-Payment`).
3. **Settle:** `brc-cloud` verifies Atomic BEEF via `src/spvVerify.js`, broadcasts via `src/txBroadcast.js`, enforces `UNIQUE(payment_txid)` in `backup_credit_topups`, and credits `backup_credit_accounts` + `backup_credit_ledger` (syncing balance state to KV).
4. **Metering:**
   - Hot `PUT`s within the free or handle-holder allowance spend **0 credits and 0 D1 rows**.
   - Over-allowance `PUT`s debit the prepaid credit balance.
   - At zero balance, over-allowance `PUT`s return **`402 Payment Required`** with standard BRC-105 payment headers and quote metadata (instead of silently charging the main wallet).
   - `GET` and `HEAD` restores remain **always free**, even at zero balance.

---

## Related Docs

- [`BRC-CLOUD/docs/brc39-backup-pricing.md`](../../BRC-CLOUD/docs/brc39-backup-pricing.md) — Cloudflare unit economics, competitor benchmarks, and pricing options
- [`docs/specs/custody-and-sync.md`](./specs/custody-and-sync.md) — Wallet layers, BRC-39 guards, and cooperative holding
- [`docs/specs/persistence-funnel.md`](./specs/persistence-funnel.md) — Five-bucket backup layout (`wallet.brc39`, `custody.journal`, `notices.journal`, `account-meta.json`, `vault-meta.json`)
- [`docs/wallet-exit-portability.md`](./wallet-exit-portability.md) — Independent `.brc39` exit-portability contract
- [`docs/history-append-only.md`](./history-append-only.md) — Future append-only segment replication proposal
