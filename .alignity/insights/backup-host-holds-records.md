---
name: backup-host-holds-records
when: changing the history backup host, holder records, or wallet moves
if: src/wallet/historyHostGuard.ts
---
Holder records live on the backup host, so change the host only through `changeHistoryHost` (`historyHostChange.ts`): local guard, read-only check of the new host, publish, roll back on failure. Never delete from the old host or change the signed record format.
