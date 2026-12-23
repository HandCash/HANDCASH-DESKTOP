# Security and Licensing

Current behaviour at `master` (`f8c50d98`, `v2.0.0`). **Technical status only — not legal clearance or patent advice.**

## Security posture (`HC-Rust-Audit` Phases 0–5)

- **Audit source:** [`BMX-Casey94/HC-Rust-Audit`](https://github.com/BMX-Casey94/HC-Rust-Audit) (`SECURITY_AUDIT_VERIFIED.md`, Phase 2: **489 actionable findings** — 13 Critical, 70 High, 243 Medium, 163 Low).
- **Primary remediation commit:** `df8eabd6` (`rust` branch), with follow-up hardening through `9a372579` (removing remaining prod `.unwrap()` calls, URL/loopback validation, mutex-poison handling, TTL secret clipboard, `HandCash-request-v1` URL authority checks).
- **Verified closed workstreams:** `W0.1`, `W0.2`, `W0.3`, `W1.1`, `W1.2`, `W2.1`, `W2.2`.
- **Remaining open / unverified workstreams:** `W3.1` (native BNT/IPT spending, ancestry, canonical DAG-CBOR), `W3.2` (BRC-150 lineage, market/offer binding), `W4.1` (atomic swap crash recovery, v1 BSV refund, DOGE prevtx check), `W4.2` (BRC-103/104/33/78 auth, cert checks, WebView subframe IPC), `W5.1` (signed release manifest updater, remaining TS dev worker URLs), `W5.2` (remaining Medium/Low tail).
- Full tracking table: [`docs/ledgers/security-remediation.md`](../ledgers/security-remediation.md).

## Key security invariants

1. **Key isolation:** BRC-29 (`3241645161d8`), app identity, and BRC-52 certifier protocols are refused for external apps (`400 RESERVED_KEY`).
2. **Secret sealing:** Imported issuer private keys are sealed via vault X25519/HKDF (`HCX1`) with legacy plaintext Base64 migrated on unlock and buffers zeroized (`W0.2`). No `mailto:` Shamir URLs; copied custody secrets use TTL clipboard clearing (incl. onboarding phrase backup in `43247a08`).
3. **Origin & URL validation:** Loopback bridge and URL helpers enforce strict `url::Url` + `IpAddr::is_loopback()` (`bridge_protocol.rs`, `brc185.rs`). No prefix/suffix bypasses (`127.0.0.1.evil.tld`, `localhost@evil`, `0.0.0.0`).
4. **Logs carry no identity:** Never log handles, identity keys, txids, or secrets in diagnostic logs (`log_privacy.rs`, `971aa698`).
5. **No manual reclaim of signed transactions:** Signed-and-queued retryable broadcasts stay pending; only definite pre-broadcast / non-double-spend rejection restores inputs.
6. **Fail-closed backups & wipes:** Plaintext BRC-39 JSON restore rejected; Argon2id ceilings enforced; wipe requires verified decryptable backup and phrase acknowledgement.
7. **Single-instance lock:** OS advisory lock prevents concurrent processes from corrupting the same wallet data directory (`HC-S47-01`).

## Licensing & patent-pledge gates

| Gate | Status | Summary |
|---|---|---|
| **L1 — Restrictive BSV-only exposure** | **OPEN** | Legacy TS `src/`, `package.json`, and `packages/wallet-engine/` were removed from the pure-Rust `master` tree (prior to removal, `@bsv/sdk@4.2.2`, `@bsv/verifast@0.3.11`, and `@bsv/webrtpay@0.2.4` were upgraded to Apache-2.0). Open exposure remains in counsel review of historical pre-2026 Open BSV v4 material and shared custody/runtime paths. |
| **L2 — Missing notice files** | **CLOSED (source)** | Restored byte-identical in `df57bc65` (`packages/wallet-engine/LICENSE.txt` and both `Open-BSV-License-4-*.txt` files; preserved in git history after `packages/wallet-engine/` removal from `master`). Verified by `audit-license-evidence.mjs` and `generate-sbom-notices.mjs --verify-only`. Re-verify inside signed release artifacts under L3/L4. |
| **L3 — Signed release artifact inventory** | **OPEN** | Exact release artifact hashes, dirty state, and bundled notices must be inspected per signed release build. |
| **L4 — Shipped SBOM provenance** | **OPEN** | Checkout lockfile scan is not a shipped SBOM; classify actual target inclusion per platform release. |
| **L5 — Ownership, patents & counsel** | **OPEN** | Company ownership, contributor authority, and patent review remain open for counsel. |
| **T1 — Independent crypto/security audit** | **OPEN** | External re-verification pass needed against the release commit SHA (`docs/public-security-audit-scope.md`). |

## Patent-pledge crypto boundary

- **nChain Patent Pledge scope:** Archived copies (2023-06-01, 2025-03-13) list only 3 applications (Merkle Proof v0.5, Paymail v0.1, DPP v1.0) — strictly BSV-only. **BRC-42, BRC-43, BRC-2, `US12348652B2`, and `US11349645B2` are NOT listed.** Live URLs redirect to `nchain.com`.
- **BSVA `ts-stack/PATENTS` paradox:** Covers only `ts-stack` software and derivatives; clean-room Rust/noble BRC-42 implementations do not inherit it while executing the same math.
- **Engineering rule:** Use standard BIP-32/44/84, SLIP-0010, Ephemeral Stealth, and X25519/HKDF (`HCX1`/`HDP2`) for all non-BSV coins and internal sealing (`zero BRC-2 V2C * P2S`). Keep BSV BRC-100 BRC-2/42 compatibility and read-only legacy beta sweep fallbacks until launch counsel sign-off.
- **Never claim multichain is license-cleared** without counsel review.

## Related docs

- Audit plan: [`docs/rust-security-audit-remediation-plan.md`](../rust-security-audit-remediation-plan.md)
- Patent audit: [`docs/nchain-patent-pledge-audit.md`](../nchain-patent-pledge-audit.md)
- Launch blockers: [`docs/licensing-launch-blockers.md`](../licensing-launch-blockers.md)
- Public audit scope: [`docs/public-security-audit-scope.md`](../public-security-audit-scope.md)
- Ledger: [`docs/ledgers/security-remediation.md`](../ledgers/security-remediation.md)
