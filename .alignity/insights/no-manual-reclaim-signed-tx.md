---
name: no-manual-reclaim-signed-tx
when: changing transaction details, spend recovery, broadcast rejection, or double-spend handling
---
A signed transaction is final intent — never expose manual "Reclaim funds" or manual input-reclaim controls for signed transactions in Rust or TS UI.
Voiding and input flagging trigger only automatically on confirmed double-spend, flagging conflicting inputs `double_spent` in local state/storage and surfacing them in the UI; transient broadcast failures offer "Retry broadcast now".
