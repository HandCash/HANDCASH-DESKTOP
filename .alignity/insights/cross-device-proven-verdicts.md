---
name: cross-device-proven-verdicts
when: validating BRC-150 collectables or BNT/IPT tokens across devices of the same vault
---
Skip re-validating items or tokens already cryptographically validated on another device of the same vault: replicate compact vault-authenticated proof outcomes (`provenItems`, `originCommitments`, `validatedTokens`), never raw BEEF/EF blobs.
Keep third-party peer/sender verification strict; never promote indexer claims or allow a proven verdict to regress to unproven.
