---
name: rust-aeon-ui-target
when: planning, building or installing HandCash Desktop UI
if: native-desktop/crates/handcash-app
---
Linux development and packaging target `handcash-aeon` with `--no-default-features --features aeon`; use the same HandCashApp/services tree for every fix, never silently reinstall Blitz or route work into Alpha-only source.
Keep wallet profiles separate unless an explicit, backed-up migration is approved; renderer selection is not proof of screen parity, and the legacy Cargo default is only for compatibility checks.
