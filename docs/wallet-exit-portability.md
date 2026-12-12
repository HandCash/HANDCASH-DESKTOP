# Independent-Wallet Exit & Recovery Portability (BRC-39 / BRC-38)

HandCash Desktop stores BSV custody history in standard BRC-100 Toolbox tables and exports it using canonical **BRC-38** JSON sealed in **BRC-39** (`WDAT`, Argon2id + AES-256-GCM). A user can leave HandCash Desktop and recover spendable funds, baskets, and BRC-52 certificates in any independent BSV Toolbox instance without HandCash servers or HandCash-only local storage.

Automated end-to-end verification: [`src/wallet/exitPortability.test.ts`](../src/wallet/exitPortability.test.ts).

## What you need to exit

1. **Your recovery phrase (or 32-byte account root private key)** — standard BRC-157 12/24-word mnemonic (or legacy BRC-42 root key).
2. **Each account's `.brc39` history backup** — exported via Settings → History backup → Export file (or downloaded from your configured BRC-39 backup host).

## Verified portability invariants

Every invariant below is asserted automatically in `src/wallet/exitPortability.test.ts` using a fresh independent `SetupClient.createWalletIdb` instance with zero HandCash-only state:

- **Standard key derivation (`vaultMaster.ts`)**: New BRC-157 vaults derive account `n` via standard BIP-32 hardened derivation `m/0'/n'` from the mnemonic seed (`HD.fromSeed(mnemonic.toSeed()).derive("m/0'/0'")`). Legacy BRC-42 vaults use the root key directly for account `0` and BRC-42 protocol `[2, 'account']`, keyID `account-<n>`, counterparty `'self'` for account `n >= 1`.
- **Canonical BRC-38 parity (`brc38StreamExport.ts`)**: HandCash's streaming exporter produces canonical BRC-38 JSON that passes strict `parseBRC38Json` validation with no proprietary tables, matching stock Toolbox `exportBRC38Json` across all user, output, derivation, basket, tag, `provenTxs`, and certificate tables (for proven transactions whose raw bytes already live in `provenTxs`, the cursor exporter avoids duplicating `rawTx` onto the `transactions` row).
- **Standard BRC-39 parity (`brc39Lean.ts`)**: HandCash's lean BRC-39 encoder produces canonical `WDAT` files (Argon2id `t=7`, `m=131072 KiB`, `p=1`, 32-byte salt, 32-byte AES-256-GCM nonce, 16-byte auth tag) that stock Toolbox `decryptBRC39` and `importBRC39` decrypt cleanly, failing closed on wrong passphrases or tampered bytes.
- **BRC-29 counterparty derivation metadata & outpoints**: Inbound `wallet payment` outputs preserve `derivationPrefix`, `derivationSuffix`, `senderIdentityKey`, `satoshis`, `txid`, `vout`, `lockingScript`, and `provenTxs` Merkle proofs. Independent `KeyDeriver(rootKey).derivePrivateKey([2, '3241645161d8'], "<prefix> <suffix>", senderIdentityKey)` re-derives the exact spending key.
- **Custom baskets & BRC-29 remittance (`1sat`, tokens)**: Basket insertions preserve `customInstructions` (including BRC-29 remittance + BRC-150 provenance JSON) and `brc29:` / protocol tags.
- **BRC-52 certificates & keyrings**: Certificates (`type`, `serialNumber`, `certifier`, `subject`, `revocationOutpoint`, `signature`) and `certificateFields` (field names, encrypted values, and `masterKey` keyring entries) round-trip cleanly into `listCertificates`.
- **Independent spend verification**: After `importBRC38(..., { mode: 'restore' })` into an empty `StorageIdb` (before creating a user row), booting a fresh Toolbox `Wallet`, and activating the new storage (`storage.setActive(freshStorage.getSettings().storageIdentityKey)` so `user.activeStorage` points to the new `storageIdentityKey` instead of the exported source store), `wallet.createAction(...)` spends recovered counterparty BRC-29 UTXOs and produces a signed Atomic BEEF transaction that passes `tx.verify(chainTracker)`. (Importing into a storage that already has a `user` row must use `{ mode: 'merge' }`.)

## Caveats & boundaries

1. **Root-key-derived BRC-39 passphrase (`historyCryptoSecret.ts`)**: HandCash Desktop seals `.brc39` backups with a deterministic secret derived from the account's 32-byte root private key rather than the device unlock password:
   ```text
   password = hex(SHA-256("handcash.brc39.v2|" + lowercase_64_hex_root_key))
   ```
   When importing a HandCash `.brc39` file into an independent Toolbox wallet, pass that derived hex string as the BRC-39 password (older legacy backups created before root-key sealing used the device unlock password directly).
2. **Per-account backup scope (BRC-208)**: Each `.brc39` file holds **one account** (`identityKey`). Multi-account vaults require exporting each account's `.brc39` blob and deriving its corresponding root key (`m/0'/n'`).
3. **Seed alone does not recover random BRC-29 change or counterparty receives**: Rotating BSV receive addresses (`[2, 'bsv receive address']`, index `0..N`, counterparty `'self'`) and legacy root P2PKH outputs can be re-derived from the seed alone, but random BRC-29 managed change and counterparty-sent BRC-29 outputs require the derivation metadata stored in the BRC-39 backup (or HandCash's auxiliary `custody.journal`).
4. **HandCash-only auxiliary state is outside BRC-38**: Display-only annotations (`appActivity`), chat threads, private notes, connected-app UI grants, `holder.json`, `custody.journal`, and `notices.journal` are not part of the BRC-38 schema. Core spendable custody, baskets, `customInstructions`, `provenTxs`, and BRC-52 certificates are all inside BRC-38/39.
5. **Item provenance interpretation**: `1sat` basket outputs keep their BRC-150 provenance JSON inside `outputs.customInstructions`, which survives export/import intact; an external wallet still needs a BRC-150 verifier to display item lineage.
6. **Argon2id resource requirements**: Canonical BRC-39 uses 128 MiB Argon2id (`t=7, p=1`), which requires sufficient RAM/time on constrained devices.
7. **Non-BSV coins**: Multi-coin wallets (BTC, LTC, DOGE, BCH, Arc USDC) derive via standard BIP-32/44/84 and SLIP-0010 paths from the vault seed and are recovered independently of BSV BRC-38/39 backups.
