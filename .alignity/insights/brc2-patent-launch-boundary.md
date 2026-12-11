---
name: brc2-patent-launch-boundary
when: changing key derivation, internal sealing, or BRC-100 crypto before official launch
---
Use standard BIP-32/44/84, SLIP-0010, Ephemeral Stealth, and X25519/HKDF (`HCX1`/`HDP2`) for non-BSV coins and internal protocols (`zero BRC-2 V2C*P2S`).
Keep BSV BRC-100 BRC-2/BRC-42 compatibility and read-only legacy beta sweep fallbacks until official launch review (see `docs/nchain-patent-pledge-audit.md`).
