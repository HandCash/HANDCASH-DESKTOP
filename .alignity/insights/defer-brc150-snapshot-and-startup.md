---
name: defer-brc150-snapshot-and-startup
when: changing BRC-150 provenance verification, background Lane 3 scheduling, or read-only snapshot projection
---
Never call `extract_issuer_from_custom_instructions`, `extract_issuer_from_beef`, or `extract_issuer_from_tx` in read-only snapshot loops (`parse_brc38_readonly_snapshot`, `populate_snapshot_from_toolbox`); use `extract_issuer_metadata_from_custom_instructions` (metadata-only, `issuer_attested = false`). Keep Lane 3 BRC-150 verification deferred on startup/unlock/account switch (`BRC150_INITIAL_DELAY_SECS >= 15`) and capped per tick (`BRC150_BATCH_SIZE <= 12`, `MAX_SHARED_BEEF_BYTES <= 8 MiB`).
