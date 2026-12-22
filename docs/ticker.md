# Ticker

Canonical statechart spec: [`docs/specs/statecharts/ticker.json`](specs/statecharts/ticker.json)  
Rust machine: [`native-desktop/crates/handcash-machines/src/ticker.rs`](../native-desktop/crates/handcash-machines/src/ticker.rs) (`ticker`)

## Purpose

Manages the coin price ticker display and coin picker, switching between inline selection in the side column and opening the selector in the main section on a compact shell.

## States

- `Market` (initial, `"market"`): Showing the active market ticker.
- `Choosing` (`"choosing"`): Inline coin chooser is open in the side column.

## Events & Effects

- `Choose`:
  - From `Market` when `!compact_shell`: enters `Choosing`.
  - From `Market` when `compact_shell`: stays in `Market` and emits `OpenInMain`.
- `Pick { coin }`: From `Choosing`, stores `coin`, emits `SetTickerCoin { coin }`, and returns to `Market`.
- `Close`: From `Choosing`, returns to `Market`.
- `SetCompactShell { compact }`: Updates `compact_shell` context in any state without changing state.
