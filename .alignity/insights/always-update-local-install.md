---
name: always-update-local-install
when: finishing HandCash Desktop code, UI, or Rust changes
if: scripts/install-local.sh
---
Automatically rebuild and update the local HandCash Desktop install (`./scripts/install-local.sh` to `/home/spider/Applications/handcash/HandCash`) after completing changes, without waiting to be asked.
