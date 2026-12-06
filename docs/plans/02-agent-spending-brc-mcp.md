# Track 2: Delegated AI-Agent Spending — Audit, Draft BRC-261 Spec & Wave 2 Blueprint

**Status:** Wave 1 Audit & Wave 2 Implementation Blueprint
**Task:** `task-1796488893998`
**Scope:** Audit `/home/spider/Work/Misc/bwalletx/bwalletx-cli` (v0.6.4) alongside `HANDCASH-DESKTOP` (`handcash-cli`, `devKeys`, `autoPay`, `permissions`, `brc100_native`), specify a draft BRC for delegated AI-agent spending & MCP wallet interfaces (**BRC-261**), and provide a concrete file-by-file Wave 2 implementation plan.

---

## Executive Summary

AI agents need to pay for APIs, tokens, inscriptions, and services autonomously without gaining unrestricted access to a user's primary wallet. Neither codebase alone solves the complete problem today:

- **`bwalletx-cli` (v0.6.4)** has a battle-tested **agent safety layer**: an offline `scrypt` + Ed25519 **Owner PIN** that signs spending ceilings (`owner-settings.json`), **tighter-of-two** enforcement (loosening requires the PIN in an interactive terminal; tightening needs no PIN), a **fail-closed kill switch** that breaks the cryptographic seal so deleting `STOP` alone never resumes spending, per-call MCP caps (`$5` default), and a 25-tool stdio MCP server (`bwalletx mcp`) with strict human-only exclusions. However, in key-file mode its caps are **advisory** (the agent's machine holds encrypted WIFs plus `BWALLETX_PASSPHRASE` in the environment), spend tracking uses post-hoc JSONL logs rather than pre-consent durable reservations, and accounts lack BRC-42 derivation hierarchy or BRC-52 revocation certificates.
- **`HANDCASH-DESKTOP`** has a stronger **custody, protocol, and reservation foundation**: `handcash-cli` (Rust) talks over the local BRC-100 HTTP bridge (`127.0.0.1:3321`) and never touches vault keys; `devKeys.ts` already derives isolated BRC-42 child wallets (`[2, 'handcash server wallet']`) with BRC-52 revocable certificates and crash-safe BRC-29 fund/recover ledgers; `autoPay.ts` implements **durable pre-consent spend reservations** (`handcash.autoPayReservations.v1`) with USD rolling windows, cached `maxSats` FX-outage fallback, and BRC-73 `spendingAuthorization` monthly grants; and `permissions.ts` + `handcash-machines/src/permission_decision.rs` enforce origin grants and expiry. However, Desktop has no MCP server, no Owner PIN or tamper-evident policy seal, no global/per-agent kill switch, no per-call/rate-limit caps, and no Rust bridge enforcement of Auto-Pay or agent sub-accounts.

**Wave 2 Direction:** Combine both architectures so **HandCash Desktop enforces non-advisory spending ceilings inside the wallet process** over the local BRC-100 bridge, backed by **isolated BRC-42 agent sub-accounts** (hard custody ceiling), **Owner PIN-signed policies** (tamper-evident ceiling + fail-closed kill switch), **durable pre-consent reservations**, and a **pure-Rust stdio MCP server** (`handcash mcp`) in `handcash-cli` with zero private keys in agent environment variables.

---

## Part 1: Comparative Codebase Audit

### 1.1 `bwalletx-cli` Audit (`/home/spider/Work/Misc/bwalletx/bwalletx-cli`, v0.6.4)

| Area | Source Files | Verified Behavior & Strengths | Identified Gaps / Risks |
|---|---|---|---|
| **MCP Server** | `src/mcp.ts`, `src/mcpSafety.test.ts` | 25 tools via `@modelcontextprotocol/sdk` (`StdioServerTransport`), testable in-memory via `createMcpServer()` + `InMemoryTransport`. Sets `BWALLETX_UNDER_MCP` via `markUnderMcp()` so child CLI invocations refuse loosening. Enforces `BWALLETX_MCP_MAX_USD` (`$5` default) per call before opening wallets, `confirmAll` for full withdrawals, symlink/dotfile/path-traversal confinement for `mintDir`, and tightening-only tools (`stop_all`, `lower_cap`). Human-only exclusions: raising/clearing caps, rate limits, `approve-above`, `resume`, `strategy load --live`, `key import`, `pair`/`login`/`logout`, `serve` start/stop. | Requires `BWALLETX_PASSPHRASE` in MCP server env for key-file signing tools (`send`, `buy`, `list_for_sale`, `brc100_*`, `quote`). Node/TS runtime dependency (`@modelcontextprotocol/sdk`, `better-sqlite3`). |
| **Owner PIN & Signed Policy** | `src/owner.ts`, `src/ownerGate.ts`, `src/owner.test.ts` | `owner.json` (`bwalletx.owner/1`) stores `scrypt` params (`N=2^16, r=8, p=1`, 16-byte random salt), 32-byte verifier (`sha256` of `bwalletx-owner-verify/1` + `dk[0..32]`, `timingSafeEqual`), and Ed25519 public key (seed = `dk[32..64]`). Private key exists only in RAM during interactive TTY prompt. `owner-settings.json` (`bwalletx.owner-settings/1`) is canonical sorted-key JSON signed over `bwalletx-owner-settings/1` + newline + `canonical(body)` with `seq`, `stopAll`, and per-account `{ dailyCapUsd, ratePerHour, approveAboveUsd, stopped, liveStrategy }`. `effectiveAccount()` enforces `min(signed, config.json)` (tighter-of-two). Missing `owner.json` clamps to restrictive defaults (`$10/day`, `30/hr`, paper-only). | Uses Ed25519 rather than secp256k1/BRC-77 (not directly verifiable by BSV-native BRC-100 wallets). Policy is file-local (`~/.bwalletx/`) and does not sync to/from mobile/desktop wallet apps. |
| **Kill Switch** | `src/owner.ts` (`breakSealForStop`, `recoverAfterStop`, `ownerForcesStop`), `src/store.ts` (`allStopped`) | `stop` (callable anywhere without PIN, including MCP `stop_all`) writes `STOP` file **and** strips `sig` from `owner-settings.json`, recording `broken: { at, by, prevSigHash, prevStopAll }`. `readOwnerState()` returns `tampered` when `sig` is null or invalid, forcing `allStopped() === true`. Deleting `STOP` alone never resumes. `resume` requires Owner PIN and uses deterministic Ed25519 to verify `sha256(signBody(before, priv)) === prevSigHash` so tampering during a stop is detected. | Strong local fail-closed design. Only weakness is that in key-file mode, an attacker who already has the key file + `BWALLETX_PASSPHRASE` can bypass `bwalletx` entirely (`SECURITY-REVIEW-2026-10-18.md` H4). |
| **Spend Gate & Rate Limit** | `src/gate.ts` (`evaluateGate`, `gateAction`), `src/limits.ts`, `src/agent.ts` | Single gate path for CLI, MCP, and `agent run`: checks `stopAll`/`stopped` -> UTC daily USD cap (`$10` default) -> live strategy SHA-256 approval -> `approveAboveUsd` -> `ratePerHour` (`30/hr` default) -> strategy rules -> paper book fill. Appends refused & executed actions to `log/<account>.jsonl`. | Spend accounting reads `log/<account>.jsonl` post-hoc rather than pre-consent durable reservations (required M5 post-broadcast failure fix and H3 serialization). `opns batch` uses a separate sats budget (M6). |
| **Sub-Accounts & Custody** | `src/keyfile.ts` (`bwalletx.agentkey/1`), `src/paired.ts`, `src/store.ts` | Supports `key` mode (PBKDF2-SHA256 310k + AES-256-GCM encrypted `{ payPk, ordPk, identityPk }`) and `paired` mode (phone signs; no passphrase on CLI). | Key-file mode exports raw WIFs with no BRC-42 lineage or BRC-52 certificate; `BWALLETX_PASSPHRASE` sits in process env (M1); paired session file is a bearer credential with best-effort unpair (M3) and no cross-process sequence lock (M4). |

### 1.2 `HANDCASH-DESKTOP` Audit

| Area | Source Files | Verified Behavior & Strengths | Identified Gaps for Agent Spending |
|---|---|---|---|
| **`handcash-cli` (Rust)** | `native-desktop/crates/handcash-cli/src/{main,cli,bridge,config,output}.rs`, `commands/{mod,crypto,ledger,meta}.rs` | Clean Rust binary (`handcash`) talking to Desktop's local BRC-100 HTTP bridge (`http://127.0.0.1:3321`). Never reads vault keys; respects Desktop lock state (`WALLET_LOCKED` -> exit code `3`), BRC-249 holding, and BRC-100 origins. Supports named profiles (`~/.config/handcash-cli/config.json`), `--json`, `status`, `auth`, `wallet`, `activity`, `outputs`, `items`, `tokens`, `certs`, `crypto`, `brc100`, `doctor`. | No `mcp` stdio server subcommand. No `agent` or `owner` command groups. No high-level `pay`/`send` command. Uses a single static origin (`http://localhost`) with no agent identity/token scoping, no Owner PIN, no kill switch, and no per-call USD cap. |
| **`devKeys` & BRC-52 Certs** | `src/wallet/devKeys.ts`, `src/wallet/devServerCertificate.ts`, `src/components/DevKeysPanel.tsx` | Derives isolated BRC-42 child wallets under `DEV_KEY_PROTOCOL = [2, 'handcash server wallet']` (`keyID = String(n)`, `'self'`). Issues BRC-52 `DevServerCertificate` (`DEV_SERVER_CERT_TYPE = sha256('HandCash developer server')`) signed by presented identity key, with `revokeDevKeyCertificate()`. Crash-safe `DevKeyLedger v3` tracks `pendingFunds` (BRC-29 fund gated by `approveWalletPayment`) and `pendingRecover` (sweep back to main wallet). | Designed for remote server env export (`SERVER_PRIVATE_KEY` + `WALLET_STORAGE_URL`), not local bridge-mediated agents. No spending policy, daily/per-call caps, rate limits, or kill switch. Revocation outpoint is unfunded null outpoint (`00..00.0`). Not yet ported to Rust `handcash-engine`. |
| **`autoPay` & `spendingAuthorization`** | `src/wallet/autoPay.ts`, `src/wallet/spendingAuthorization.ts`, `src/storage/registry.ts` | **Durable pre-consent reservation ledger** (`handcash.autoPayReservations.v1` in `durableStorage.ts`): `reserveAutoPayPayment()` persists sats *before* signing/consent returns, survives crashes, never times out while signing, and `settleAutoPayReservation()` binds `txid` to prevent double-counting. Supports USD rolling window (`maxUsd` / `windowHours`, default `$10 / 24h`) with cached `maxSats` fallback during FX outages, plus BRC-73 `spendingAuthorization` monthly satoshi caps. Scoped to `createAction`, `sendCoins`, `sendArcUsd` (items/tokens/`signAction` always prompt). | Origin-scoped only (not agent sub-account scoped). No per-call cap, no rate-limit-per-hour, no `approveAboveUsd` threshold. Settings are mutable in durable storage without an Owner PIN or cryptographic seal. **Not yet implemented in Rust `native-desktop/crates/handcash-app/src/brc100_native.rs`** (zero `auto_pay` matches in `native-desktop/crates`). |
| **`permissions` & Rust Bridge** | `src/wallet/permissions.ts`, `src/machines/permissionDecisionMachine.ts`, `native-desktop/crates/handcash-machines/src/permission_decision.rs`, `native-desktop/crates/handcash-app/src/brc100_native.rs` | Mature permission queue, grant durations (`GRANT_DURATIONS`, default `30d`, `retireLapsedGrants`), `approveWalletPayment()` for wallet-initiated spends, and verified TS-Rust statechart parity (`permission_decision.rs`). `brc100_native.rs` directly serves `:3321` / `:2121` in Rust with origin checks and unlock enforcement. | No agent sub-account routing (`X-HandCash-Agent-Id` / scoped bearer token). No Owner PIN verification or fail-closed kill switch in either TS or Rust bridge. |

### 1.3 Synthesis Matrix

| Capability | `bwalletx-cli` (v0.6.4) | `HANDCASH-DESKTOP` (Today) | HandCash Wave 2 Target (BRC-261) |
|---|---|---|---|
| **Custody isolation** | Standalone WIF keyfile or phone-paired | BRC-42 `devKeys` isolated child wallets | BRC-42 `[2, 'agent subaccount']` isolated child wallets, held inside Desktop |
| **Key exposure to agent** | High in keyfile mode (`BWALLETX_PASSPHRASE` env) | None in `handcash-cli` (bridge-only) | **None** in default bridge mode; optional mode-600 passphrase file for headless servers |
| **Enforcement boundary** | Advisory in keyfile mode; enforced in paired mode | Enforced inside Desktop (`:3321` bridge) | **Non-advisory**: enforced inside Desktop engine before signing |
| **Spend accounting** | Post-hoc JSONL log (`log/<acct>.jsonl`) | Pre-consent durable reservations (`autoPay.ts`) | **Pre-consent durable reservations** + per-agent serial spend lock |
| **Caps & limits** | Daily USD, per-call MCP USD, rate/hr, approve-above | Rolling USD window (cached `maxSats`) + BRC-73 monthly sats | All combined: per-call USD, daily USD (+ `maxSats` fallback), rate/hr, approve-above, optional BRC-73 monthly sats |
| **Tamper-evident Owner PIN** | `scrypt` + Ed25519 signed `owner-settings.json` | None | `scrypt` + signed `brc261.policy/1` (secp256k1 BRC-77 RFC 6979 or Ed25519), tighter-of-two |
| **Fail-closed Kill Switch** | `STOP` file + broken policy signature (`prevSigHash`) | None | `STOP` sentinel + broken policy seal + instant Desktop UI / MCP `stop_all` |
| **Revocable Agent Identity** | None (raw identityAddress) | BRC-52 `DevServerCertificate` | BRC-52 Agent Spending Certificate (with `policyHash` + optional revocation outpoint) |
| **MCP Server** | 25 tools (Node/TS stdio) | None | Pure-Rust stdio MCP server (`handcash mcp`) with BRC-261 tool contract |
| **Multi-device safety** | N/A | BRC-249 cooperative holding | BRC-249 fail-closed (agent spend never triggers automatic device move) |

---

## Part 2: Draft BRC Specification — BRC-261

> **Note on numbering:** Existing drafts in `docs/bsva/brcs/` reach BRC-260 (`chart-app/1`). BRC-261 is a proposed draft number for HandCash/BSVA review and is not yet merged into the BSVA BRCs repository.

### BRC-261: Delegated AI-Agent Spending Policy, Sub-Account Certificates, and MCP Wallet Interface

- **Status:** Draft (Proposed number: 261)
- **Authors:** HandCash
- **Category:** Wallet / Apps
- **Format Tags:** `brc261.owner/1`, `brc261.policy/1`, `brc261-mcp/1`
- **Depends On:** BRC-3 / BRC-77 (Signatures), BRC-29 (P2PKH Payments), BRC-42 / BRC-43 (Key Derivation), BRC-52 (Identity Certificates), BRC-73 (Group Permissions / Spending Authorization), BRC-100 (Wallet Interface), BRC-208 (Vault Sub-Accounts), BRC-249 (Account Holding)

#### Abstract

This specification defines a vendor-neutral standard for delegating bounded spending authority to AI agents and automated tools without exposing a user's primary wallet keys or full balance. It specifies: (1) isolated **BRC-42 agent sub-accounts** funded via BRC-29 and sweepable by the owner; (2) a **BRC-52 Agent Spending Authorization Certificate** binding an agent's public key to a spending policy hash; (3) an **Owner PIN-signed spending policy** (`brc261.policy/1`) enforcing tighter-of-two ceilings and a **fail-closed, seal-breaking kill switch**; (4) **durable pre-consent spend reservations**; and (5) a constrained **Model Context Protocol (MCP) wallet interface** (`brc261-mcp/1`) that strictly separates tightening-only safety controls from human-only loosening operations.

#### Specification

The key words MUST, MUST NOT, SHOULD, and MAY are as in RFC 2119.

##### 1. Isolated Agent Sub-Accounts (Custody Boundary)

1. Each delegated agent MUST operate on an isolated **agent sub-account** derived from the owner account's root key using BRC-42:
   - `protocolID`: `[2, "agent subaccount"]`
   - `keyID`: `<agentId>` (matching `^[a-z0-9][a-z0-9._-]{0,39}$`, never reused after deletion)
   - `counterparty`: `'self'`
2. The agent sub-account MUST maintain its own UTXO set / Toolbox storage namespace, completely isolated from the owner's primary `default`, `1sat`, and token baskets.
3. **Funding & Sweeping:** The owner funds an agent sub-account via an owner-approved BRC-29 payment from the primary account. The owner MAY sweep remaining funds back at any time without agent cooperation. Even under total compromise of the agent runtime, maximum financial loss MUST NOT exceed the funded sub-account balance.
4. **Key Non-Exposure (Bridge Mode):** In local bridge mode (RECOMMENDED), the agent sub-account private key MUST remain inside the owner's wallet process. The agent interacts only through a scoped session token over the local BRC-100 bridge or MCP server. Headless key-export mode MAY be offered for remote servers, in which case the wallet MUST warn that local caps are advisory and MUST keep the sub-account isolated.
5. **BRC-249 Holding:** If the owner's vault account is held elsewhere under BRC-249, an automated agent spend MUST fail closed (`ACCOUNT_HELD_ELSEWHERE`) and MUST NOT trigger automatic device switching.

##### 2. Agent Authorization Certificate (BRC-52)

When an agent sub-account is created, the owner wallet SHOULD issue a BRC-52 certificate:

- `type`: `base64(sha256("BRC-261 Agent Spending Authorization"))`
- `certifier`: Owner's presented identity public key (compressed secp256k1 hex)
- `subject`: Agent sub-account identity public key (compressed secp256k1 hex)
- `revocationOutpoint`: Either a spendable 1-sat UTXO controlled by the owner (RECOMMENDED for external verifiers) or the null outpoint (`00..00.0`) for local-only revocation
- `fields`:
  - `agentId`: string (`^[a-z0-9][a-z0-9._-]{0,39}$`)
  - `name`: human-readable label (1-40 chars)
  - `policyHash`: lowercase hex SHA-256 of canonical `AgentPolicy`
  - `maxSingleSats`: integer string
  - `dailyCapSats`: integer string
  - `expiresAt`: Unix epoch ms integer string (`"0"` = no expiry)
  - `scopes`: comma-separated allowed methods (e.g., `pay,createAction,signData`)

Revoking an agent MUST mark the certificate revoked locally, invalidate all active bridge session tokens for `agentId`, and (when non-null) spend `revocationOutpoint`.

##### 3. Owner PIN & Tamper-Evident Spending Policy

###### 3.1 Owner Verifier File (`brc261.owner/1`)

```json
{
  "format": "brc261.owner/1",
  "kdf": { "alg": "scrypt", "N": 65536, "r": 8, "p": 1, "salt": "<32-hex-chars>" },
  "verifier": "<64-hex-sha256>",
  "publicKey": "<66-hex-secp256k1-or-64-hex-ed25519>",
  "sigAlg": "secp256k1-brc77",
  "createdAt": 1796488893998
}
```

- Owner PIN MUST be at least 8 characters (Unicode NFC-normalized) and MUST NOT equal the wallet unlock passphrase.
- `dk = scrypt(pin_nfc, salt, 64, { N, r, p })` where `N` is a power of two in `[2^14, 2^20]` (default `2^16`).
- `verifier = sha256("brc261-owner-verify/1" || dk[0..32])`, verified in constant time.
- Owner Policy Private Key is derived from `dk[32..64]`, used strictly in RAM to sign `brc261.policy/1`, and zeroized immediately after signing. The PIN and private key MUST NEVER be persisted to disk or environment variables.

###### 3.2 Signed Policy File (`brc261.policy/1`)

```json
{
  "format": "brc261.policy/1",
  "ownerPublicKey": "<hex>",
  "seq": 4,
  "signedAt": 1796488893998,
  "stopAll": false,
  "agents": {
    "research-bot": {
      "dailyCapUsd": 10,
      "dailyCapSats": 20000000,
      "perCallCapUsd": 2,
      "ratePerHour": 30,
      "approveAboveUsd": 5,
      "allowedMethods": ["pay", "createAction"],
      "stopped": false,
      "expiresAt": null,
      "liveStrategyHash": null
    }
  },
  "sig": "<hex-signature-or-null>",
  "broken": null
}
```

- Canonicalization: UTF-8 JSON with keys sorted lexicographically at every object depth, no whitespace, `sig` and `broken` omitted from the signed body.
- Signing preimage: `"brc261-policy/1\n" || canonical(body)`.
- `seq` MUST strictly increase on every owner re-sign.
- **Tighter-of-Two Rule:** When local configuration also stores per-agent limits, the effective ceiling MUST be:
  - `effective.dailyCapUsd = min(signed.dailyCapUsd, local.dailyCapUsd)` (where `null` = unbounded)
  - `effective.perCallCapUsd = min(signed.perCallCapUsd, local.perCallCapUsd, mcpMaxUsdPerCall)`
  - `effective.ratePerHour = min(signed.ratePerHour, local.ratePerHour)` (`0` = off only if both are `0`; unset defaults to `30`)
  - `effective.approveAboveUsd = min(signed.approveAboveUsd, local.approveAboveUsd)`
  - `effective.stopped = stopAll || signed.stopped || local.stopped || expired`
  - `effective.allowedMethods = intersection(signed.allowedMethods, local.allowedMethods)`
- **Unset Owner PIN Mode:** If `brc261.owner/1` does not exist yet, the wallet MUST clamp all agents to restrictive defaults (`dailyCapUsd <= 10`, `perCallCapUsd <= 5`, `ratePerHour <= 30`, `liveStrategyHash = null`). Loosening above defaults MUST require setting an Owner PIN first.

##### 4. Fail-Closed Kill Switch & Seal-Breaking

1. Any caller — including an AI agent via MCP (`agent_stop_all` / `agent_stop`), CLI (`handcash agent stop-all`), or Desktop UI — MAY trigger a stop **without** the Owner PIN.
2. Triggering `stop-all` MUST perform two atomic writes:
   - Create the durable `STOP` sentinel.
   - Rewrite `brc261.policy/1` setting `stopAll: true`, `sig: null`, and `broken: { at, by, prevSigHash: sha256(prevSig), prevStopAll }`.
3. **Fail-Closed Verification:** If `brc261.owner/1` is corrupted, `brc261.policy/1` is missing/corrupted, `sig` is `null`, `sig` fails verification, or `STOP` exists, the policy state MUST evaluate to `tampered/stopped`, refusing every spending and signing action.
4. **Resume:** Resuming MUST require interactive human Owner PIN entry (TTY or Desktop UI; MUST refuse when `HANDCASH_UNDER_MCP=1`). On resume, the wallet verifies `prevSigHash` (alerting the owner if values were modified while stopped), increments `seq`, re-signs with `stopAll: false`, and removes `STOP`.

##### 5. Durable Pre-Consent Spend Reservations

1. Before signing or broadcasting any spend, the wallet MUST acquire a per-agent serial spend lock and persist a reservation record in durable storage:
   ```json
   { "id": "<uuid>", "agentId": "research-bot", "sats": 50000, "usdAtReserve": 0.25, "at": 1796488893998, "txid": null }
   ```
2. If the reservation write fails, the spend MUST be refused.
3. Uncertain or timed-out broadcasts MUST remain charged against the rolling/UTC window until window expiry; confirmed broadcasts bind `txid` to avoid double-counting against Activity.
4. If live FX (`usdPerBsv`) is unavailable, enforcement MUST fall back to the last cached `dailyCapSats` / `perCallCapSats` snapshot (refusing if no snapshot exists).

##### 6. Standard MCP Wallet Interface (`brc261-mcp/1`)

An MCP server implementing BRC-261 communicates over JSON-RPC 2.0 (stdio RECOMMENDED for local agents) and MUST set `HANDCASH_UNDER_MCP=1` in its process environment.

###### 6.1 Required & Optional Tools

| Tool Name | Category | Description & Gate |
|---|---|---|
| `wallet_status` | Read-only | Bridge reachability, unlock status, network, block height, global kill-switch state. |
| `agent_list` | Read-only | List configured agent sub-accounts, effective caps, remaining daily budget, stopped state. |
| `agent_balance` | Read-only | Spendable BSV (sats + USD) and token/item counts for an agent sub-account. |
| `agent_policy` | Read-only | Effective policy, Owner PIN state (`unset`/`ok`/`tampered`), and remaining rate-limit quota. |
| `agent_activity` | Read-only | Recent actions and refusals for an agent sub-account. |
| `outputs_list` | Read-only | List outputs in an agent sub-account basket (`default`, `1sat`, tokens). |
| `agent_pay` | Gated Spend | Pay BSV to a handle, paymail, BRC-29 identity key, or P2PKH address. Enforces kill switch, per-call cap, daily cap, rate limit, `approveAboveUsd`, and durable reservation. Supports `dryRun: true`. |
| `agent_create_action` | Gated Spend | Scoped BRC-100 `createAction` on the agent sub-account. Refuses outputs exceeding effective caps; items/tokens require explicit scope. |
| `agent_sign_data` | Gated Crypto | Scoped BRC-42/43 signature using the agent sub-account key (never owner identity key). |
| `agent_stop_all` | Safety (Tighten) | Immediately triggers the global fail-closed kill switch (no PIN required). |
| `agent_stop` | Safety (Tighten) | Stops one agent sub-account (no PIN required). |
| `agent_lower_cap` | Safety (Tighten) | Lowers an agent's daily or per-call USD cap strictly below its current effective value (no PIN required). |

###### 6.2 Normative Human-Only Exclusions

A BRC-261 MCP server MUST NOT expose tools to:
- Raise or clear `dailyCapUsd`, `perCallCapUsd`, `ratePerHour`, or `approveAboveUsd`;
- Resume from `stop_all` or per-agent `stopped`;
- Create, fund, sweep, or delete agent sub-accounts;
- Export private keys, mnemonics, or WIFs;
- Set, change, or bypass the Owner PIN;
- Approve a live trading strategy (`liveStrategyHash`).

##### 7. Local BRC-100 Bridge Extension (`:3321`)

To keep private keys out of agent processes, the local BRC-100 HTTP bridge extends request routing with two headers:

- `X-HandCash-Agent-Id: <agentId>`
- `X-HandCash-Agent-Token: <64-hex-random-token>` (minted by Desktop when creating/enabling an agent; stored mode `0600` in CLI profile; revocable instantaneously by Desktop)

When present, the bridge:
1. Authenticates the token in constant time against the active unlocked account's agent registry.
2. Verifies BRC-249 holding (fails closed if held elsewhere).
3. Evaluates `brc261.policy/1` (kill switch, caps, rate limit, `approveAboveUsd`, allowed methods).
4. If `amountUsd > approveAboveUsd`, enqueues a live Desktop `ActionPermissionDialog` / native prompt (BRC-219 liveness) instead of auto-signing.
5. Reserves sats in the durable reservation ledger and signs strictly with the isolated `[2, "agent subaccount"]` child wallet.

##### 8. Security Considerations

- **Prompt Injection:** Even if a malicious webpage or tool output hijacks the LLM, it can only spend up to `min(perCallCapUsd, remainingDailyCapUsd, subAccountBalance)`, cannot exfiltrate private keys, cannot raise limits, and cannot undo `stop_all`.
- **Shell-Capable Agents (e.g., Claude Code, Codex):** Because private keys live inside HandCash Desktop and `brc261.policy/1` is signed by the Owner PIN, an agent with full shell access cannot bypass caps by editing `config.json`, deleting `STOP`, or calling `handcash` CLI flags. Any tampering breaks the seal and halts all spending.
- **FX Volatility:** Falling back to cached `dailyCapSats` prevents FX API outages from either bricking legitimate micro-payments or opening an unbounded bypass.
- **Concurrency:** Per-agent file/mutex spend locks + durable pre-consent reservations eliminate check-then-spend races across parallel MCP tool calls.

---

## Part 3: Wave 2 Concrete File-by-File Implementation Plan

This plan targets both the **Rust shipping stack** (`handcash-cli`, `handcash-engine`, `handcash-machines`, `handcash-app` / `handcash-aeon`) and the **shared TypeScript wallet core & Aeon UI** (`src/wallet/`, `src/machines/`, `src/components/`) so Desktop, CLI, and Mobile stay architecturally aligned.

### Phase A: Owner PIN, Signed Policy & Spend Gate Core

| File | Action | Concrete Responsibilities & Key Symbols |
|---|---|---|
| `native-desktop/crates/handcash-engine/src/agent_policy.rs` | **Create** | Implement `brc261.owner/1` & `brc261.policy/1`: `OwnerFile`, `AgentPolicy`, `PolicyBody`, `PolicyFile`, `OwnerState` (`Unset` / `Ok` / `Tampered`), `create_owner_pin()`, `unlock_owner_pin()` (`scrypt` + constant-time verifier + zeroized key), canonical sorted-key JSON serializer, `sign_policy()`, `verify_policy()`, `break_seal_for_stop()`, `recover_after_stop()`, `effective_policy()` (tighter-of-two), and `AgentReservationStore` (durable pre-consent reservations + per-agent mutex/file lock). |
| `native-desktop/crates/handcash-engine/src/lib.rs` | **Edit** | Export `pub mod agent_policy;` and `pub mod agent_accounts;`. |
| `native-desktop/crates/handcash-machines/src/agent_gate.rs` | **Create** | Pure Rust statechart for agent spend gating (`idle` -> `checkingSeal` -> `checkingCaps` -> `awaitingOwnerApproval` / `reserving` -> `approved` / `refused`), matching `permission_decision.rs` patterns. |
| `native-desktop/crates/handcash-machines/tests/agent_gate_parity.rs` | **Create** | Exhaustive transition & tamper-detection tests (unset clamp, tampered seal fail-closed, `STOP` deletion doesn't resume, `approveAboveUsd` escalation, rate-limit boundary, FX outage `maxSats` fallback). |
| `src/storage/registry.ts` | **Edit** | Register durable storage keys: `agentOwner` (`handcash.agent.owner.v1`), `agentPolicy` (`handcash.agent.policy.v1`), `agentReservations` (`handcash.agent.reservations.v1`), `agentAccounts` (`handcash.agent.accounts.v1`). |
| `src/wallet/agentPolicy.ts` | **Create** | TS mirror of `brc261.policy/1` canonicalization, tighter-of-two `effectiveAgentPolicy()`, `reserveAgentPayment()` / `settleAgentReservation()` (reusing `durableStorage.ts` patterns from `src/wallet/autoPay.ts`), and `breakSealForStop()`. |
| `src/machines/agentSpendingMachine.ts` | **Create** | XState v5 chart mirroring `agent_gate.rs` (chart-before-JSX rule). Register in `src/machines/machineManifest.ts`. |

### Phase B: Budget-Capped Agent Sub-Accounts & BRC-52 Certificates

| File | Action | Concrete Responsibilities & Key Symbols |
|---|---|---|
| `native-desktop/crates/handcash-engine/src/agent_accounts.rs` | **Create** | Derive `[2, "agent subaccount"]` BRC-42 keys from active account root, manage `AgentAccountLedger` (isolated storage namespace, `pendingFunds`, `pendingSweep`, scoped 32-byte random `bridgeTokenHash`, BRC-52 cert metadata), `create_agent_account()`, `fund_agent_account()` (BRC-29 from primary), `sweep_agent_account()`, `revoke_agent_account()`. Enforces BRC-249 holding check (fail-closed if held elsewhere). |
| `src/wallet/agentCertificate.ts` | **Create** | BRC-52 `AgentSpendingCertificate` (`AGENT_CERT_TYPE = sha256("BRC-261 Agent Spending Authorization")`), modeled directly on `src/wallet/devServerCertificate.ts`, embedding `agentId`, `policyHash`, `maxSingleSats`, `dailyCapSats`, `expiresAt`, `scopes`, and optional 1-sat revocation outpoint. |
| `src/wallet/agentSubAccounts.ts` | **Create** | Shared TS lifecycle for `[2, "agent subaccount"]` sub-accounts (reusing `devKeys.ts` BRC-29 fund/recover & `approveWalletPayment` patterns, without exporting raw private keys by default). |
| `src/machines/agentAccountsPanelMachine.ts` | **Create** | XState v5 chart for Agent Accounts panel (`idle`, `creating`, `funding`, `sweeping`, `settingPin`, `resumingWithPin`, `stoppingAll`). Register in `src/machines/machineManifest.ts`. |
| `src/components/AgentAccountsPanel.tsx` | **Create** | Aeon UI screen (`stateToAttr`, `@aeon-ui/react`, `handcash.css` — no second UI framework) to create/fund/sweep agent sub-accounts, copy MCP config snippet (`handcash mcp --agent <id>`), view live spend progress vs daily cap, configure Owner PIN, and trigger/resume Kill Switch. |
| `native-desktop/crates/handcash-app/src/views/agents.rs` | **Create** | Native `handcash-aeon` parity view for Agent Sub-Accounts, Owner PIN setup/resume modal, and global Kill Switch banner. |

### Phase C: Local BRC-100 Bridge Enforcement (`:3321`)

| File | Action | Concrete Responsibilities & Key Symbols |
|---|---|---|
| `native-desktop/crates/handcash-app/src/brc100_native.rs` | **Edit** | Detect `X-HandCash-Agent-Id` + `X-HandCash-Agent-Token` in `handle_brc100_request()`. Authenticate token in constant time, enforce BRC-249 holding, evaluate `agent_policy::evaluate_gate()`, reserve sats durably, and route signing to the isolated agent sub-account wallet. Add local endpoints: `POST /agent/list`, `POST /agent/balance`, `POST /agent/policy`, `POST /agent/activity`, `POST /agent/pay`, `POST /agent/stop`, `POST /agent/stopAll`, `POST /agent/lowerCap`. Reject any loosening request over HTTP (loosening is Desktop UI or interactive CLI with Owner PIN only). When `amountUsd > approveAboveUsd`, enqueue a standard Desktop permission prompt. |
| `src/wallet/permissions.ts` | **Edit** | Add `approveAgentEscalation()` for `approveAboveUsd` prompts, displaying agent name, sub-account balance, remaining daily cap, and exact recipient/amount. |

### Phase D: `handcash-cli` Pure-Rust MCP Server, Owner PIN & Agent Commands

| File | Action | Concrete Responsibilities & Key Symbols |
|---|---|---|
| `native-desktop/crates/handcash-cli/Cargo.toml` | **Edit** | Add `scrypt`, `rpassword` (interactive TTY PIN prompt), `zeroize`, and `fs2` (or workspace equivalents) for local policy verification/signing and spend locking. Keep zero Node/JS runtime dependencies. |
| `native-desktop/crates/handcash-cli/src/bridge.rs` | **Edit** | Add `agent_id: Option<String>` and `agent_token: Option<String>` to `BridgeClient` (attaching `X-HandCash-Agent-Id` / `X-HandCash-Agent-Token` headers). Add typed exit codes: `PolicyRefused = 5`, `KillSwitchActive = 6`, `OwnerPinRequired = 7`. Add helper methods for `/agent/*` endpoints. |
| `native-desktop/crates/handcash-cli/src/config.rs` | **Edit** | Extend `ProfileConfig` with optional `agent_id`, `agent_token_file` (mode `0600`, never printed in `config show`), and `mcp_max_usd_per_call` (default `5.0`). Enforce `0600` permissions on config & token files. |
| `native-desktop/crates/handcash-cli/src/owner_pin.rs` | **Create** | Interactive TTY-only Owner PIN workflow (`std::io::stdin().is_terminal()` required; refuses immediately if `HANDCASH_UNDER_MCP=1`). Implements `handcash owner setup`, `handcash owner status`, `handcash owner sign`, `handcash owner change`, `handcash agent resume`, and `handcash agent cap <id> <usd or off>` / `ratelimit` / `approve-above`. |
| `native-desktop/crates/handcash-cli/src/commands/agent.rs` | **Create** | CLI commands: `handcash agent list`, `balance`, `policy`, `activity`, `pay <to> <sats or --usd N> [--dry-run]`, `stop <id>`, `stop-all`, `lower-cap <id> <usd>`, `cap <id> <usd>` (PIN), `ratelimit <id> <n>` (PIN), `approve-above <id> <usd>` (PIN), `resume` (PIN). |
| `native-desktop/crates/handcash-cli/src/mcp.rs` | **Create** | Pure-Rust JSON-RPC 2.0 stdio MCP server (`handcash mcp [--agent <id>] [--max-usd <N>]`). Immediately sets `HANDCASH_UNDER_MCP=1`. Implements `initialize`, `notifications/initialized`, `tools/list`, `tools/call` for the exact BRC-261 tool catalog (`wallet_status`, `agent_list`, `agent_balance`, `agent_policy`, `agent_activity`, `outputs_list`, `agent_pay`, `agent_create_action`, `agent_sign_data`, `agent_stop_all`, `agent_stop`, `agent_lower_cap`). Enforces `HANDCASH_MCP_MAX_USD` (`$5` default) before hitting the bridge. Never registers any human-only loosening tools. |
| `native-desktop/crates/handcash-cli/src/cli.rs` & `src/commands/mod.rs` | **Edit** | Register `agent`, `owner`, and `mcp` command groups in `COMMAND_GROUPS`, global `--agent` flag, help text, and shell completions. |

### Phase E: Verification Plan & Acceptance Criteria

1. **Rust Engine & Machine Tests:**
   - `cargo test -p handcash-engine agent_policy agent_accounts` — verifies `scrypt` PIN derivation, constant-time verifier, canonical JSON signing, tighter-of-two math, `break_seal_for_stop()` / `recover_after_stop()`, tamper detection, and crash-safe durable reservations.
   - `cargo test -p handcash-machines agent_gate` — verifies statechart transitions and fail-closed kill switch.
2. **Rust CLI & MCP Safety Suite:**
   - `cargo test -p handcash-cli` — in-memory stdio pipe tests driving `mcp.rs` (mirroring `bwalletx-cli/src/mcpSafety.test.ts`):
     - `tools/list` contains **zero** loosening/key-export/resume tools;
     - `agent_pay` above `$5` default per-call limit is refused before bridge call;
     - `agent_stop_all` breaks seal and blocks subsequent `agent_pay` even after deleting `STOP`;
     - `agent_lower_cap` rejects raising a cap;
     - `HANDCASH_UNDER_MCP=1` blocks `owner` / `resume` / `cap` raise even if invoked as a subprocess.
3. **TypeScript & Aeon Ratchet Checks:**
   - `npx vitest run src/wallet/agentPolicy.test.ts src/machines/aeonAdherence.test.ts src/wallet/autoPay.test.ts` — ensures zero new allowlist entries and full TS-Rust policy parity.
4. **Local Install & Live Smoke Test:**
   - Rebuild and install via `./scripts/install-local.sh` (`/home/spider/Applications/handcash/HandCash`).
   - Smoke test with an MCP client (`claude mcp add handcash -- handcash mcp --agent <id>`) against live Desktop `:3321` on testnet: fund sub-account -> `agent_balance` -> `agent_pay --dry-run` -> `agent_pay` under cap -> exceed cap (refused) -> `agent_stop_all` -> attempt spend (refused) -> `handcash agent resume` with Owner PIN -> spend succeeds.

---

## Open Decisions for Wave 2 Kickoff

1. **Owner Policy Signature Algorithm:** Standardize on **secp256k1 (BRC-77/BRC-3 with RFC 6979 deterministic k)** so any BSV wallet/verifier can check `brc261.policy/1` natively AND preserve deterministic `prevSigHash` recovery, or keep **Ed25519** (matching `bwalletx-cli`)? *(Recommendation: secp256k1 RFC 6979.)*
2. **BRC-52 Revocation Outpoint:** Fund a 1-sat revocation UTXO on agent creation (enables trustless third-party verification) or start with null outpoint + local ledger revocation like `devServerCertificate.ts`? *(Recommendation: local-only null outpoint in Wave 2.0, optional 1-sat outpoint flag in Wave 2.1.)*
3. **Authoritative Policy File Location:** Should `brc261.policy/1` live in HandCash Desktop's app data dir (authoritative for both Desktop UI and `handcash-cli`) so there is a single source of truth? *(Recommendation: yes — Desktop owns the authoritative policy file and `handcash-cli` verifies/signs the same path or delegates PIN entry to Desktop.)*
