# Fiat Currency Menu

Canonical statechart spec: [`docs/specs/statecharts/fiat_currency_menu.json`](specs/statecharts/fiat_currency_menu.json)  
Rust machine: [`native-desktop/crates/handcash-machines/src/fiat_currency_menu.rs`](../native-desktop/crates/handcash-machines/src/fiat_currency_menu.rs) (`fiatCurrencyMenu`)

## Purpose

Controls open/closed state of the fiat display currency dropdown menu and emits the selected currency choice.

## States

- `Closed` (initial, `"closed"`): Menu is dismissed.
- `Open` (`"open"`): Menu options are visible.

## Events & Effects

- `Toggle`: Opens when `Closed`; closes when `Open`.
- `Close`: Closes when `Open`.
- `Choose { code }`: Closes when `Open` and emits `ApplyChoice { code }`.
