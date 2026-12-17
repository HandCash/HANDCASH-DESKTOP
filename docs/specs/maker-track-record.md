# Maker Fill-Time Tracking & Track Record

**Status:** Active (TypeScript + Rust parity)  
**Protocol:** Draft [BRC-258](../bsva/brcs/coins/0258.md) (companion to [BRC-256](../bsva/brcs/coins/0256.md))  
**Statechart:** `makerTrackRecord` (`src/machines/makerTrackRecordMachine.ts`, `native-desktop/crates/handcash-machines/src/maker_track_record.rs`)

## Purpose

Wallet-to-wallet atomic swaps settle asynchronously: the taker locks first (72 h lock) and the maker's wallet funds automatically when it next runs (within 28 h). Maker fill-time tracking gives takers verifiable, chain-grounded visibility into how fast and reliably each maker fills before committing a lock—without trusting the BRC-CLOUD offer book.

## Architecture & Statechart (Aeon Chart-First)

- **Machine:** `makerTrackRecord` registered in `src/machines/machineManifest.ts`, `src/wallet/appStatecharts.ts`, and `native-desktop/crates/handcash-machines/src/manifest.rs` (57 / 57 migrated charts).
- **Top-level states:** `idle`, `loading`, `ready`, `degraded`, `publishing`.
- **Events:** `LOAD`, `REFRESH`, `PUBLISH_PENDING`, `RESET` (plus `LoadDone`/`LoadError`/`PublishDone`/`PublishError` in Rust).
- **Composition:** `SwapOffersPanel` and `SwapPanel` drive track-record loading through `makerTrackRecordMachine` and `swapOffersMachine` (zero new `useState` workflow flags; Aeon adherence allowlist unchanged).

## Verifiable Data Model

### Local settlement timestamps (`swapSettle`)

Every `SettleRecord` (TS `src/wallet/swap/settleStore.ts`, Rust `native-desktop/crates/handcash-app/src/swap_settle.rs`) records verified facts as they occur:

- `terms.takenAt`, `terms.t1`, `terms.t2` (signed offer + take windows)
- `own.buriedBlockTime`, `own.buriedBlockHeight`, `own.buriedAt` (from verified BSV SPV / BRC-213 headers)
- `peer.seenAt` (first sighting via BRC-33 `funded` message or chain scan)
- `peer.buriedBlockTime`, `peer.buriedBlockHeight`, `peer.buriedAt` (verified chain burial)
- `outcome` + `settledAt` (terminal state timestamp)

### Outcomes & metrics

- Outcomes mapped from terminal `SettleRecord`s (excluding `expired`, `unsent`, and self-trades where `maker == taker`): `settled`, `refunded` (maker locked validly), `missed` (taker locked; maker failed to fund, sent an invalid/refused lock, or missed claiming), `declined`.
- **Fill time (`fillTimeSec`):** `max(0, makerLock.buriedBlockTime - takerLock.buriedBlockTime)` when both buried, else advisory `max(0, makerLock.seenAtSec - takerLock.buriedBlockTime)`.
- **Time to settle (`settleTimeSec`):** `max(0, settledAtSec - takenAtSec)` for `settled` swaps.
- **Aggregates:** `fills`, `misses`, `declines`, `refunded`, `distinctTakers`, `fillTimeMedianSec`, `fillTimeP90Sec`, `settleTimeMedianSec`, `settleTimeP90Sec`.

### Evidence classes & selective reputation bundles

Built directly on `src/wallet/evidenceBundle.ts` (`createReputationBundle`, `projectSelectiveReputationBundle`, `attestReputationBundle`, `verifySelectiveReputationBundle`):

- **`settled`:** requires header-verified `buriedBlockHeight > 0`, `buriedBlockTime > 0`, valid `htlcScriptHash` matching BRC-256 `legOutputs`, and `takerLock.buriedBlockTime <= takenAtSec + 3h` (plus buried `makerLock` for `settled`/`refunded`).
- **`unconfirmed`:** pre-lock declines or unburied sightings. Verifiers reject any attestation inflating `evidenceClass` to `settled`.

## Publishing, Sharing & Anti-Hiding

- **Dual propagation:**
  1. **Taker-signed `SwapFillAttestation`** signed under BRC-42 `[2, "swap record"]` (keyID = `swapId`), published to untrusted relay `POST /v1/market/swap-offers/records` and optionally shared/countersigned via BRC-33 box `swap-record`.
  2. **Maker `SelectiveReputationBundle`** with monotonic `swap.seq` and `swap.prevBundleHash` (private claims hidden behind salted commitments) + optional counterparty attestations.
- **Untrusted host:** every fetched attestation/bundle is re-verified locally (offer sig, BRC-256 math, HTLC script hashes, evidence class, BRC-42 sigs). Relay failure degrades gracefully to locally verified records (`degraded` state).
- **Anti-hiding guarantees:**
  - Unattested maker-only bundles never manufacture positive fill counts or speed stats.
  - A maker bundle reporting fewer misses than verified local/taker-signed misses sets `suppressionDetected = true`.
  - A maker bundle rolling back `swap.seq` or lowering `misses` relative to the cached previous verified bundle sets `suppressionDetected = true`.
  - Local cache pruning (`handcash.swapTrackRecord.v1`, registered as `Rederivable`) always preserves `missed` attestations ahead of `settled` fills.

## Direct-Offer Ranking Tiebreaker

Implemented identically in TS (`src/wallet/swap/routing.ts` `routeSwap`) and Rust (`native-desktop/crates/handcash-app/src/swap_service.rs` `route_swap_with_records`):

1. `net >= exolix.net` direct offers always rank ahead of Exolix; strictly higher `net` payout ALWAYS wins.
2. Equal-`net` direct offers break ties via `compareMakerTrackRecord`: reliability tier (settled & `<25%` miss rate → neutral/new → suppressed or `>=25%` miss rate) → non-suppressed → exact miss ratio → faster median fill → faster p90 fill → more distinct takers → more fills → older `createdAt`.

## UI Surfaces

- **Offers book (`SwapOffersPanel` / Rust `project_swap_offers` & `ui/swaps.rs`):** compact track-record pill/summary (`~12m fill · 5 fills`, `New maker · no verified fills yet`, caution/unreported-miss badge) on each peer offer and full breakdown (fill median/p90, settle median/p90, fill/miss/decline counts, verification class, miss/suppression warnings) in the offer review step.
- **Swap review (`SwapPanel` / Rust `project_swap` & `ui/swaps.rs`):** displays the maker's verified track record in the review step for direct HTLC routes.

## Key Files

- TS domain & store: `src/wallet/swap/makerTrackRecord.ts`, `src/wallet/swap/makerTrackRecordStore.ts`
- TS chart & UI: `src/machines/makerTrackRecordMachine.ts`, `src/components/SwapVisuals.tsx`, `src/components/SwapOffersPanel.tsx`, `src/components/SwapPanel.tsx`
- Rust chart & domain: `native-desktop/crates/handcash-machines/src/maker_track_record.rs`, `native-desktop/crates/handcash-app/src/maker_track_record.rs`, `native-desktop/crates/handcash-app/src/swap_service.rs`, `native-desktop/crates/handcash-app/src/swap_settle.rs`
- Rust UI: `native-desktop/crates/handcash-app/src/native_ui/{mod,panels}.rs`, `native-desktop/crates/handcash-app/src/ui/swaps.rs`
- Tests: `src/wallet/swap/makerTrackRecord.test.ts`, `src/machines/makerTrackRecordMachine.test.ts`, Rust `maker_track_record` & `swap_service` unit tests.
