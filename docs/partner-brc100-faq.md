# HandCash BRC-100 Partner FAQ

Integration guide for app developers connecting to the local HandCash [BRC-100](https://brc.dev/100) wallet bridge on Desktop and Mobile.

## Which bridge URL should we use?

| Shell | Prefer | Also |
|-------|--------|------|
| **Desktop** | `http://127.0.0.1:3321` | HTTPS `https://127.0.0.1:2121` (self-signed). Cert SAN includes `localhost`, `127.0.0.1`, and `::1`. OS trust is best-effort — prefer HTTP for reliability. |
| **Mobile (Android)** | `http://127.0.0.1:3321` only | No HTTPS `:2121` on Capacitor. The native plugin also answers `[::1]:3321` so `localhost` resolves. |

Do **not** hard-require HTTPS for HandCash Mobile. Dial the IPv4 loopback HTTP port.

## Chrome or the HandCash tab on a phone?

HandCash Mobile opens connected apps in a tab inside the wallet by default. Keep calling `http://127.0.0.1:3321` exactly as you would from Chrome. In a tab, the call never reaches a socket: the tab hands it to the wallet over a WebView message channel, and the WebView, not your page, names your origin. There is no app switch and no background wallet to wake.

From Chrome the socket still works, with two costs. Android throttles the wallet while Chrome is in front, and every approval switches to HandCash. Once nothing is left to approve, HandCash steps back and Chrome returns with your page as it was, so the request you are awaiting completes there. A grant made in a HandCash tab is honored only in a tab (`ORIGIN_BOUND_IN_APP` on the socket).

iPhone has no route yet. iOS suspends a backgrounded app within seconds, so Safari cannot reach a wallet server on the phone.

## Why do we see “insufficient funds” while the wallet balance looks funded?

Displayed balance credits **unconfirmed change** from the user’s own recent sends (and internalized receives). `createAction` only selects toolbox rows with `spendable: true`.

HandCash now:

1. After each app `createAction`, seals spent inputs and **promotes that tx’s unspent change** so the next bet can chain immediately.
2. After app `internalizeAction`, **promotes received BSV outs** the same way.
3. Pre-gates with a small fee buffer and may return `CHANGE_CHAINING_REQUIRED` when pending change still needs one more promote/retry.

Apps doing rapid bets should **retry** on `CHANGE_CHAINING_REQUIRED` (short backoff). Prefer BRC-29 payments to the user’s **identity key** over sweeping `getLegacyAddress` so history and spendable state stay clean.

## Does HandCash honor `spendingAuthorization`?

Yes (BRC-73 / BRC-116). Declare in your web `manifest.json`:

```json
{
  "metanet": {
    "schemaVersion": 1,
    "groupPermissions": {
      "spendingAuthorization": {
        "amount": 100000,
        "description": "In-app bets for this calendar month"
      }
    }
  }
}
```

On Connect **Authorize**, HandCash stores that **monthly satoshis** cap (manifest is fetched in the background and never blocks the Connect prompt). **Auto-pay can be enabled on Connect** (same checkbox + limits as a pay prompt) so the first `createAction` stays silent — no redirect to approve. If the app declared `spendingAuthorization`, Auto-pay uses that UTC calendar-month sat total instead of `$` / hours. Disconnect clears the grant.

**Authorize also grants auto-accept of incoming plain BSV** (`internalizeAction` with `wallet payment`) for that origin — no extra checkbox. That is HandCash wallet policy bundled with Connect (not a BRC-73 manifest field). Collectables / tokens still need their own receive grants. Users can turn auto-accept off per app in Connected apps.

Auto-pay’s user-facing limit stays in **dollars**; HandCash also caches the **sat equivalent** from the last FX rate. Silent pay prefers live FX; if the rate is missing it falls back to that sat snapshot so Auto-pay does not hard-fail.

Settings still expose Auto-pay (`$` / rolling hours) when no spendingAuthorization grant is present.

## How do we detect double-spends?

Wallet Activity and ARC reject paths surface already-spent / competing spends. HandCash does **not** currently offer a partner webhook for double-spend events — poll your own receivers / chain watchers.

Stable BRC-100 error codes from `createAction` / `signAction` include:

| Code | Meaning |
|------|---------|
| `CHANGE_CHAINING_REQUIRED` | Pending change covers the ask; retry shortly |
| `INSUFFICIENT_FUNDS` | Confirmed + confirming still short |
| `DOUBLE_SPENT` | Input already spent / mempool conflict |
| `OFFLINE_PAYMENTS_DISABLED` | Device offline |
| `ACTION_DENIED` | User declined |

## Can a browser extension bundle `@handcash/wallet-engine` for local signing?

No. `packages/wallet-engine` (including `packages/wallet-engine/src/index.ts`) was removed in commit `28989276` when the wallet core moved to pure Rust (`native-desktop/`), and the stale `scripts/build-wallet-engine.mjs` script has been removed.

Browser extensions should connect to a running HandCash Desktop wallet over the local BRC-100 bridge (`http://127.0.0.1:3321` / `https://127.0.0.1:2121`). Valid `chrome-extension://<id>`, `moz-extension://<uuid>`, and `safari-web-extension://<uuid>` origins are accepted for public discovery (`/getVersion`, `/getNetwork`, `/isAuthenticated`) and go through normal per-origin approval for protected operations.

## Can connected apps open a BSV card-purchase checkout or query card minimums?

No. HandCash Desktop does not include a built-in card-purchase / fiat on-ramp checkout or Guardarian integration, and exposes no bridge endpoint to start a card purchase or read card minimums/fees. Card minimums listed on `handcash.io/support` (`US$5`) or `handcash.io/legal/terms` (`€10` equivalent) and standalone third-party provider quotes belong to separate web products or providers, not the Desktop bridge.

## Where is the changelog?

GitHub Releases for Desktop (`v2.0.0` / `v1.3.x`) and Mobile (`v0.1.x`). Installers/APKs attach to those tags.

## When does HandCash leave beta?

**No leave-beta ETA** is published. Treat the product as beta until an official announcement says otherwise.
