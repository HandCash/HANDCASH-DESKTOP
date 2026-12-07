---
name: rust-aeon-ui-target
when: planning, building or installing HandCash Desktop UI
if: native-desktop/crates/handcash-app
---
Linux development and packaging target `handcash-aeon` with `--no-default-features --features aeon` (`aeon-native` Taffy + Parley + Vello, migrating screens onto pure Rust `AeonTree` in `src/native_ui/`), keeping `handcash-desktop` (`--features desktop`) as an opt-in fallback (`--desktop` / `HANDCASH_USE_DESKTOP=1`); use the same services tree for every fix, never silently reinstall Blitz or route work into Alpha-only source.
Keep wallet profiles separate unless an explicit, backed-up migration is approved; renderer selection is not proof of screen parity.
