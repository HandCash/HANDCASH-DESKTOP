# P2P and Messaging

Current behaviour at `rust` (`9230b967`, `v1.3.728`). Detailed companion: [`docs/wallet-p2p-messagebox.md`](../wallet-p2p-messagebox.md).

## Trust boundaries

| Boundary | Role | Examples |
|---|---|---|
| **Custody** | Spend authority — local keys and on-chain outputs | P2PKH BSV, 1Sat item tips, BNT/IPT tips |
| **Blind Relay** | Store-and-forward encrypted transit, zero custody | BRC-33 messagebox (any resolved host; BRC-CLOUD is fallback only) |
| **Open Indexer** | Display / resolve / discovery cache; never custody authority | GorillaPool `/content`, handle resolve host |

Device sync (`:3340`, BRC-39) and vault account holding are **same-identity** coordination — not counterparty P2P.

## Messagebox (BRC-33 PeerServ)

- **Addressed by identity key**, resolved via BRC-169 (`messagebox` URL preferred; BRC-CLOUD `/v1/messagebox` is a convenience fallback, never a custody dependency).
- **Envelopes:** BRC-169 §7 / BRC-78 encrypted payloads (`messageEnvelope`, `messageTransport`, `messagebox.rs`).
- **Delivery never gates custody:** Assets and BSV payments are data over the same signed Bitcoin transaction lifecycle (`signedSendLifecycle.ts`). A messagebox miss never changes transaction propagation or creates a second spend.
- **ACK after ingest:** Inbox messages are never acknowledged until local ingest succeeds.

## BRC-29 payment notices & outbox durability

- Sender `createAction` broadcasts immediately, then delivers remittance (± inline AtomicBEEF) via `sendMessage`.
- **Owed state lives in `localState`** (`paymentNotice.ts`: `notice: pending → delivered`), carried by BRC-39 and handover deltas.
- **Notice journal (`noticeJournal.ts`, sealed `notices.journal`):** Captured when sealed (before propagation) so a crash before the 45 s BRC-39 upload never loses an owed notice. Delivered notices and displaced-holder voided txs write tombstones.
- **Outbox retry:** Never drops an owed notice on misses (backs off 30 s → hourly; marks stalled with manual **Notify now** after 20 misses).
- **Same-identity sends** still notify the account's own box so other devices ingest.

## Direct WebRTC channels (draft BRC-246)

- **`webrtpay/1` data channel** (`directSession/`), signalled through box `webrtpay_messages` (direct payments in `webrtpay_signals`).
- When both wallets are online (IPv4 behind NAT, same LAN, or IPv6), sealed chat and asset metadata skip the messagebox relay. An unacknowledged frame falls back to the box.
- **Vault link (`vaultLink.ts`):** Separate BRC-246 session on the vault identity (account 0), signalled exclusively in box **`vault-link`**, carrying draft BRC-249 `release-request` / `release-accept`. Box **`account-holding`** is fallback only (8 s dial timeout or unacked frame) plus offline `handover` parts sealed to self.

## Chat, calls & Labs gating

- **P2P chat & calls** sit behind Labs flag **`p2pChatCalls`** (gated off by default for Dec 22 ship).
- **Group chat design rule:** Group members are equal by default (no mandatory host; transport coordination confers no membership, moderation, wallet ownership, or signing power; admission/removal policy remains undecided).
- **In-app browser** sits behind Labs flag **`inAppBrowser`** (default remains system browser + BRC-100 bridge). Optional guest browser binary is `handcash-webview` (main-frame-only IPC).

## Production endpoints note

- Rust (`native-desktop/`) contains **zero** hardcoded `bcryderman.workers.dev` references (verified by grep on `9230b967`).
- Legacy TS modules in `src/wallet/` still retain `brc-cloud.bcryderman.workers.dev` and `handcash-wallet-storage*.bcryderman.workers.dev` defaults (tracked under Dec 22 M4 / `W5.1` endpoint migration).

## Open security remediation (`W4.2`)

- Full BRC-103/104 peer/server mutual auth, BRC-33 wire/preimage conformance, BRC-78 sender binding for chat/calls, and authenticated comparison-code verification for device pairing are tracked in [`docs/ledgers/security-remediation.md`](../ledgers/security-remediation.md).

## Related docs

- Detailed companion: [`docs/wallet-p2p-messagebox.md`](../wallet-p2p-messagebox.md)
- Specs: [`docs/specs/custody-and-sync.md`](./custody-and-sync.md), [`docs/specs/brc100-and-identity.md`](./brc100-and-identity.md)
- Ledger: [`docs/ledgers/security-remediation.md`](../ledgers/security-remediation.md)
