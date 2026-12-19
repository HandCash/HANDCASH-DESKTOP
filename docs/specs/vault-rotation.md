# Vault Root Key Rotation & Approval-Gated Account Transfers

Status: **Foundation implemented (first safe slice)** — spec, retired read-only vault slots + spend guard, pure migration/transfer state machine, durable journal, BAP identity revoke planning, and BRC-52 dev server 1-sat revocation outpoint plan. Sweep execution, metadata transformation, and wizard UI follow in separate slices.

## 1. Scope

1. **Vault root key rotation:** Move all BRC-208 accounts off an old `VaultMaster` (`oldMaster`) onto a newly created `VaultMaster` (`newMaster`) without losing funds, metadata, identity proofs, or rollback safety.
2. **Approval-gated account transfers:** Send one wallet/account to another identity. A transferred wallet/account **never** auto-injects into the recipient's active wallet list; incoming transfers always land as an explicit pending approval request (`Accept` / `Decline`) that only activates/imports after explicit user approval.
3. **SPV-verifiable BRC-52 dev server certificate revocation:** Replace `DEV_SERVER_NULL_OUTPOINT` with a dedicated funded 1-sat self-controlled revocation outpoint so spending that output gives verifiers an SPV-verifiable revocation proof.

## 2. Vault Slots & Retired Read-Only Guard (`src/wallet/vault.ts`)

| Storage key | Purpose | Protection |
|---|---|---|
| `handcash.brc100.vault.v1` | Active vault master (`oldMaster` until promoted) | Sealed at rest, never mirrored (`NEVER_MIRROR_RE`) |
| `handcash.brc100.vault.migration-target.v1` | Staged `newMaster` during rotation | Never overwrites active vault until `auditing → promoted` |
| `handcash.brc100.vault.retired.v1:<oldIk>` | Retired `oldMaster` snapshot (`readOnly: true`) | Kept indefinitely for audit/read-only recovery; **zero auto-wipe** |
| `handcash.brc100.vault.retired.index.v1` | Ordered list of retired vault identity keys | Sealed at rest, never mirrored |

**Invariants:**
- `oldMaster` is never overwritten before promotion.
- A retired vault record has `readOnly: true`, `retiredAt`, and `replacedByIdentityKey`.
- `vaultRetiredSpendRefusal(identityKey)` blocks signing and spends on any retired vault identity (wired in `src/wallet/spendGuard.ts`).
- `allowIdentityReplace` remains strictly scoped to recovery or atomic rotation promotion.

## 3. Vault Rotation State Machine (`src/wallet/vaultMigrationMachine.ts`)

```
idle → preflight → targetBackedUp → frozen → sweeping → metadata → identity → auditing → promoted
```

Non-terminal states may transition to `paused` (with reason `'funds' | 'stale-funding' | 'offline' | 'held-elsewhere' | 'user' | 'error'`) and resume back to the paused phase. `aborted` is allowed only before `promoted` and leaves `oldMaster` active.

| Phase | Entry guard / invariant |
|---|---|
| `preflight` | Active vault exists and is not retired; fee estimate computed (Tokens → Items → BSV remainder). |
| `targetBackedUp` | **Hard blocker:** cannot advance until `newMaster`'s 24-word BRC-157 phrase (or BRC-140 slices) backup is confirmed. |
| `frozen` | Every account is held on this install (`isHeldHere`); unbroadcast local txs voided before sweeping. |
| `sweeping` | Tokens → Items → final BSV remainder. Every signed `txid`/outpoint is journaled **before** broadcast. |
| `metadata` | Pure transform of `AccountMetadataDocument`: re-seal `privateNotes`, copy `friends` minus self, move live `connectedApps`/`autoPay`/`spendingAuthorization` to a reconnect checklist, drop old `devKeys` and old handle cert. |
| `identity` | Optional BAP `kind: 'revoke'` (`ID <bapId> 0` signed by root), revoke old dev certs, guide handle transfer. |
| `auditing` | Every sweep tx confirmed via chain tracker `isValidRootForHeight`; dust/uneconomical UTXOs explicitly listed (never silently dropped). |
| `promoted` | `newMaster` becomes active vault; `oldMaster` moves to `retired.v1:<oldIk>` (`readOnly: true`). Zero auto-wipe. |

## 4. Approval-Gated Account Transfers

A user may transfer a single wallet/account to another HandCash identity.

### Hard safety invariant
**Never auto-inject a transferred wallet/account into the recipient's active wallet list.**
An incoming transfer always lands in the pending approval queue (`pendingApproval`). Only an explicit user action (`APPROVE` / Accept) may transition it to `approved → importing → active`.

### Sender (outbound) states
```
draft → awaitingRecipient → accepted → transferring → completed
                ├──→ declined
                ├──→ cancelled
                └──→ expired
```

### Recipient (inbound) states
```
pendingApproval → approved → importing → active
       ├──→ declined
       └──→ expired
```

**Rules:**
1. Receipt of a transfer offer creates or updates a `pendingApproval` record in `handcash.vault.pendingTransfers.v1` — it never calls `createVaultAccount` or modifies the active wallet list.
2. Duplicate `transferId` offers are idempotent while pending and rejected if already decided (`declined`, `expired`, `active`).
3. The UI surfaces pending incoming transfers as an explicit `Accept` / `Decline` approval card showing sender identity, account name, and asset summary.
4. `Decline` or `expired` notifies/records the decision and never touches active accounts, keys, or balances.
5. `Accept` transitions `pendingApproval → approved`, triggering import/activation only after explicit confirmation.
6. The sender retains custody until the recipient accepts and the sweep/handover completes; cancelling or declining releases the sender's freeze cleanly.

## 5. Failure Modes & Mitigations

| Failure Mode | Mitigation |
|---|---|
| Partial item/token sweep (crash/offline) | Journal stores every signed `txid` and `outpoint` before broadcast; resume skips confirmed outpoints. |
| Insufficient BSV for fees | Order sweeps Tokens → Items → BSV remainder; pause cleanly (`funds`) if short. |
| Stale/spent fee coin (`INPUTS_UNVERIFIED`) | Heal stale outputs once, then pause (`stale-funding`) with tips intact. |
| Concurrent spend from another device | Gate `frozen` on `isHeldHere` for every account; abort/defer if held elsewhere. |
| Dust / uneconomical UTXOs | Listed explicitly in `auditing` as left on retired vault. |
| Lost `newMaster` backup | Hard blocker in `targetBackedUp`. |
| Stale friend pins after handle move | Post-migration checklist warns that contacts see `HandleKeyChangedError`. |
| Unsolicited incoming account transfer | Lands strictly in `pendingApproval`; requires explicit `Accept` / `Decline`. |

## 6. Identity Revocation (`src/wallet/identityPublish.ts`)

`planIdentityPublish(runtime, { kind: 'revoke', identityKey })` builds a single 0-sat AIP-signed record:

- `OP_FALSE OP_RETURN 1BAP... ID <bapId> 0 | AIP BITCOIN_ECDSA <rootAddress> <sig>`
- Uses `BAP_REVOKED_ADDRESS = '0'` from `src/wallet/bapRecords.ts`.
- Signed by the **root** key (`bapKey(master, 0)`), matching `issuerIdentity.ts` revocation verification.
- Requires an existing published identity with a stored package and not already revoked.
- Does **not** append a BRC-248 link step.

## 7. BRC-52 Dev Server Certificate Funded 1-Sat Revocation Outpoint (`src/wallet/devServerCertificate.ts`)

Historically, dev server certificates used `DEV_SERVER_NULL_OUTPOINT` (`000...000.0`), relying only on the local ledger and `relinquishCertificate`.

To make revocation SPV-verifiable:
1. When issuing a dev server certificate, allocate/fund a dedicated `1`-sat output (`DEV_SERVER_REVOCATION_SATOSHIS = 1`) in basket `dev-server-revocation` (`DEV_SERVER_REVOCATION_BASKET`), controlled by the certifier's key.
2. Track the plan (`DevServerRevocationPlan`: `certSerialNumber`, `subjectPublicKey`, `certifierIdentityKey`, `lockingScript`, `satoshis: 1`, `basket`, `outpoint`, `status: 'planned' | 'funded' | 'spent'`, `spendTxid?`).
3. Record that funded outpoint as the certificate's `revocationOutpoint` via the optional `revocationOutpointResolver` hook in `issueDevServerCertificate`.
4. On revocation, build a spend plan with `buildDevServerRevocationSpendPlan(plan)` (refusing null or already-spent outpoints). Once mined, any verifier checking the certificate's `revocationOutpoint` obtains an SPV-verifiable proof that the certificate is revoked.

## 8. Implementation Slices

1. **Slice 1 (this PR):** Spec (`docs/specs/vault-rotation.md`), retired read-only vault slots + spend guard (`src/wallet/vault.ts`, `src/wallet/spendGuard.ts`), pure migration & approval-gated transfer state machine (`src/wallet/vaultMigrationMachine.ts`), durable journal (`src/wallet/vaultMigrationJournal.ts`, `src/storage/registry.ts`), BAP `kind: 'revoke'` (`src/wallet/identityPublish.ts`), BRC-52 funded 1-sat revocation outpoint plan (`src/wallet/devServerCertificate.ts`).
2. **Slice 2:** Pure metadata transformer (`src/wallet/vaultMigrationMeta.ts`) + tests.
3. **Slice 3:** Asset sweep runner (`src/wallet/vaultMigrationSweep.ts`) with injected ports and chain-tracker confirmation gate.
4. **Slice 4:** UI wizard, resume banner, pending transfer Accept/Decline approval card, and Retired Vault (Read-Only) view.
5. **Slice 5:** Fund/spend wiring for the 1-sat BRC-52 dev server revocation outpoint and BRC-CLOUD dual-signed handle transfer endpoint.
