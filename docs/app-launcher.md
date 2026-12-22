# App Launcher

Canonical statechart spec: [`docs/specs/statecharts/app_launcher.json`](specs/statecharts/app_launcher.json)  
Rust machine: [`native-desktop/crates/handcash-machines/src/app_launcher.rs`](../native-desktop/crates/handcash-machines/src/app_launcher.rs) (`appLauncher`)

## Purpose

Implements two-tap app tile activation: the first tap focuses a tile (showing its label), and a second tap on the same tile launches it.

## States

- `Idle` (initial, `"idle"`): No tile is focused (`focused: None`).
- `Focused` (`"focused"`): One tile is focused (`focused: Some(id)`).

## Events & Effects

- `Tap { id }`:
  - From `Idle`: focuses `id` and enters `Focused`.
  - From `Focused` on the same `id`: clears focus, emits `Launch { id }`, and returns to `Idle`.
  - From `Focused` on a different `id`: moves focus to the new `id` and stays in `Focused`.
- `Dismiss`: From `Focused`, clears focus and returns to `Idle`.
