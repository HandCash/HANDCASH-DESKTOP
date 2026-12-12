import 'fake-indexeddb/auto'
import {
  Beef,
  Hash,
  HD,
  KeyDeriver,
  MerklePath,
  Mnemonic,
  P2PKH,
  PrivateKey,
  Script,
  Transaction,
  Utils,
  type ChainTracker,
} from '@bsv/sdk'
import {
  SetupClient,
  decryptBRC39,
  exportBRC38Json,
  importBRC38,
  importBRC39,
  parseBRC38Json,
  type SetupWallet,
} from '@handcash/wallet-engine'
import { afterEach, describe, expect, it, vi } from 'vitest'

const watchdog = vi.hoisted(() => ({ noteBackupOversize: vi.fn(), clearBackupOversize: vi.fn() }))
vi.mock('./backupWatchdog', () => watchdog)

import { BRC29_PROTOCOL, freshRemittanceString, remittanceTag, selfBrc29Output } from './brc29Keys'
import { exportBrc38JsonStreaming } from './brc38StreamExport'
import { encryptBrc39Lean } from './brc39Lean'
import { historyCryptoSecret } from './historyCryptoSecret'
import { accountRootKeyHex, brc157VaultMaster } from './vaultMaster'

const BLOCK_HEIGHT = 880_001
const withoutExportedAt = (json: string) => json.replace(/"exportedAt":"[^"]+"/, '"exportedAt":""')

function serializeBlockHeader(merkleRootHex: string): number[] {
  const header = new Uint8Array(80)
  const view = new DataView(header.buffer)
  view.setUint32(0, 1, true) // version
  // bytes 4..36: previousBlockHash (zeros)
  // bytes 36..68: merkleRoot (reversed display hex -> internal little-endian)
  const rootBytes = Utils.toArray(merkleRootHex, 'hex').reverse()
  header.set(rootBytes, 36)
  view.setUint32(68, 1_765_500_000, true) // time
  view.setUint32(72, 0x1d00ffff, true) // bits
  view.setUint32(76, 1, true) // nonce
  return Array.from(header)
}

function attachOfflineChainTracker(wo: SetupWallet, validRoots: Map<number, string>): ChainTracker {
  const tracker: ChainTracker = {
    isValidRootForHeight: async (root: string, height: number) =>
      validRoots.get(height)?.toLowerCase() === root.toLowerCase(),
    currentHeight: async () => BLOCK_HEIGHT + 6,
  }
  // Keep the entire test strictly offline with deterministic local header roots.
  wo.services.getChainTracker = async () => tracker
  wo.services.getHeight = async () => BLOCK_HEIGHT + 6
  wo.services.getHeaderForHeight = async (height: number) => {
    const root = validRoots.get(height)
    if (!root) throw new Error(`No synthetic block header at height ${height}`)
    return serializeBlockHeader(root)
  }
  return tracker
}

function buildFundedBrc29Transaction(args: {
  senderKey: PrivateKey
  recipientIdentityKey: string
  derivationPrefix: string
  derivationSuffix: string
  paymentSats: number
  itemLockHex: string
}): {
  tx: Transaction
  txid: string
  atomicBeef: number[]
  merkleRoot: string
  paymentLockHex: string
} {
  const paymentPubKey = new KeyDeriver(args.senderKey).derivePublicKey(
    BRC29_PROTOCOL,
    `${args.derivationPrefix} ${args.derivationSuffix}`,
    args.recipientIdentityKey,
  )
  const paymentLock = new P2PKH().lock(paymentPubKey.toAddress())

  const tx = new Transaction()
  tx.addInput({
    sourceTXID: '11'.repeat(32),
    sourceOutputIndex: 0,
    unlockingScript: Script.fromHex('0101'),
    sequence: 0xffffffff,
  })
  tx.addOutput({ satoshis: args.paymentSats, lockingScript: paymentLock })
  tx.addOutput({ satoshis: 1, lockingScript: Script.fromHex(args.itemLockHex) })

  const txid = tx.id('hex')
  const sibling = 'cd'.repeat(32)
  const merklePath = new MerklePath(BLOCK_HEIGHT, [
    [
      { offset: 0, hash: sibling },
      { offset: 1, hash: txid, txid: true },
    ],
  ])
  tx.merklePath = merklePath
  const merkleRoot = merklePath.computeRoot(txid)

  const beef = new Beef()
  beef.mergeTransaction(tx)
  const atomicBeef = beef.toBinaryAtomic(txid)
  return {
    tx,
    txid,
    atomicBeef,
    merkleRoot,
    paymentLockHex: paymentLock.toHex(),
  }
}

describe('independent-wallet exit & recovery portability (BRC-39/BRC-38)', () => {
  const storagesToClose: Array<{ destroy: () => Promise<void> }> = []

  afterEach(async () => {
    while (storagesToClose.length > 0) {
      const s = storagesToClose.pop()
      await s?.destroy().catch(() => {})
    }
  })

  it(
    'exports BRC-29 counterparty derivations, outpoints, and BRC-52 certificates and spends cleanly in a fresh independent BSV Toolbox instance',
    async () => {
      // 1. Standard BRC-157 24-word mnemonic -> account 0 root key (m/0'/0').
      const mnemonic = Mnemonic.fromRandom(256)
      const entropy = mnemonic.toEntropy()
      const vaultMaster = brc157VaultMaster(entropy)
      const rootKeyHex = accountRootKeyHex(vaultMaster, 0)
      const identityKey = PrivateKey.fromHex(rootKeyHex).toPublicKey().toString()

      // Independently re-derive the exact same root key via standard BIP-32 (zero HandCash code).
      const independentRootHex = HD.fromSeed(mnemonic.toSeed()).derive("m/0'/0'").privKey.toHex()
      expect(independentRootHex).toBe(rootKeyHex)

      // 2. Populate source HandCash Desktop storage with real BRC-100 artifacts.
      const validRoots = new Map<number, string>()
      const source = await SetupClient.createWalletIdb({
        chain: 'main',
        rootKeyHex,
        databaseName: `handcash-exit-src-${crypto.randomUUID()}`,
      })
      storagesToClose.push(source.activeStorage)
      attachOfflineChainTracker(source, validRoots)

      // 2a. Inbound BRC-29 counterparty payment + 2b. basket insertion with BRC-29 remittance.
      const senderKey = PrivateKey.fromRandom()
      const senderIdentityKey = senderKey.toPublicKey().toString()
      const derivationPrefix = freshRemittanceString()
      const derivationSuffix = freshRemittanceString()

      const itemChild = selfBrc29Output({ rootKeyHex, identityKey })
      const itemLockHex = new P2PKH().lock(itemChild.address).toHex()
      const itemCustomInstructions = JSON.stringify({
        ...itemChild.remittance,
        provenance: { v: 2, origin: 'aa'.repeat(32) + '_0' },
      })
      const itemRemitTag = remittanceTag(itemChild.remittance)!

      const funded = buildFundedBrc29Transaction({
        senderKey,
        recipientIdentityKey: identityKey,
        derivationPrefix,
        derivationSuffix,
        paymentSats: 250_000,
        itemLockHex,
      })
      validRoots.set(BLOCK_HEIGHT, funded.merkleRoot)

      const internalized = await source.wallet.internalizeAction({
        tx: funded.atomicBeef,
        description: 'Counterparty BRC-29 payment + 1sat item',
        outputs: [
          {
            outputIndex: 0,
            protocol: 'wallet payment',
            paymentRemittance: {
              derivationPrefix,
              derivationSuffix,
              senderIdentityKey,
            },
          },
          {
            outputIndex: 1,
            protocol: 'basket insertion',
            insertionRemittance: {
              basket: '1sat',
              customInstructions: itemCustomInstructions,
              tags: ['brc150', itemRemitTag],
            },
          },
        ],
      })
      expect(internalized.accepted).toBe(true)

      // 2c. BRC-52 certificate + encrypted fields & keyring masterKeys.
      const certifierKey = PrivateKey.fromRandom().toPublicKey().toString()
      const certType = Utils.toBase64(Array.from({ length: 32 }, (_, i) => i + 1))
      const certSerial = Utils.toBase64(Array.from({ length: 32 }, (_, i) => 200 - i))
      const certRevocation = `${funded.txid}.1`
      const certSig = '30440220' + 'ab'.repeat(32) + '0220' + 'cd'.repeat(32)
      const now = new Date('2026-12-12T12:00:00.000Z')
      const certId = await source.activeStorage.insertCertificate({
        created_at: now,
        updated_at: now,
        certificateId: 0,
        userId: source.userId,
        type: certType,
        serialNumber: certSerial,
        certifier: certifierKey,
        subject: identityKey,
        revocationOutpoint: certRevocation,
        signature: certSig,
        isDeleted: false,
      })
      await source.activeStorage.insertCertificateField({
        created_at: now,
        updated_at: now,
        certificateId: certId,
        userId: source.userId,
        fieldName: 'handle',
        fieldValue: 'ZW5jcnlwdGVkLWhhbmRsZQ==',
        masterKey: 'bWFzdGVyLWtleS1oYW5kbGU=',
      })
      await source.activeStorage.insertCertificateField({
        created_at: now,
        updated_at: now,
        certificateId: certId,
        userId: source.userId,
        fieldName: 'email',
        fieldValue: 'ZW5jcnlwdGVkLWVtYWls',
        masterKey: 'bWFzdGVyLWtleS1lbWFpbA==',
      })

      // 3. Export via HandCash streaming BRC-38 exporter & seal via HandCash BRC-39 encoder.
      const streamedJson = await exportBrc38JsonStreaming(source.activeStorage, identityKey)
      const toolboxJson = await exportBRC38Json(source.activeStorage, identityKey)
      const streamedDoc = parseBRC38Json(streamedJson)
      const toolboxDoc = parseBRC38Json(toolboxJson)
      // Streaming cursor export keeps rawTx in provenTxs without duplicating it onto proven transactions rows;
      // every table, output, derivation, certificate, and provenTx row is structurally identical.
      expect(streamedDoc.user).toEqual(toolboxDoc.user)
      expect(streamedDoc.tables.outputs).toEqual(toolboxDoc.tables.outputs)
      expect(streamedDoc.tables.provenTxs).toEqual(toolboxDoc.tables.provenTxs)
      expect(streamedDoc.tables.certificates).toEqual(toolboxDoc.tables.certificates)
      expect(streamedDoc.tables.certificateFields).toEqual(toolboxDoc.tables.certificateFields)
      expect(streamedDoc.tables.outputTags).toEqual(toolboxDoc.tables.outputTags)
      expect(streamedDoc.tables.outputTagMaps).toEqual(toolboxDoc.tables.outputTagMaps)
      expect(withoutExportedAt(JSON.stringify(streamedDoc.sourceStorage))).toBe(
        withoutExportedAt(JSON.stringify(toolboxDoc.sourceStorage)),
      )

      // Verify canonical BRC-39 root-key secret formula independently matches historyCryptoSecret.
      const independentSecret = Utils.toHex(
        Hash.sha256(Utils.toArray(`handcash.brc39.v2|${independentRootHex.toLowerCase()}`, 'utf8')),
      )
      expect(independentSecret).toBe(historyCryptoSecret(rootKeyHex))

      const brc39Bytes = await encryptBrc39Lean(streamedJson, historyCryptoSecret(rootKeyHex))
      // WDAT magic header
      expect(Array.from(brc39Bytes.slice(0, 4))).toEqual([0x57, 0x44, 0x41, 0x54])

      // 4. Destroy source storage to guarantee zero shared storage or HandCash-only state.
      await source.activeStorage.destroy()
      storagesToClose.pop()

      // 5. Recover inside a brand-new, empty independent BSV Toolbox StorageIdb + Wallet.
      const parsedDoc = await decryptBRC39(Array.from(brc39Bytes), independentSecret)

      const freshStorage = await SetupClient.createStorageIdb({
        chain: 'main',
        rootKeyHex: independentRootHex,
        databaseName: `independent-toolbox-${crypto.randomUUID()}`,
      })
      storagesToClose.push(freshStorage)

      const imported = await importBRC38(freshStorage, parsedDoc, { mode: 'restore' })
      expect(imported.identityKey).toBe(identityKey)
      expect(imported.inserts).toBeGreaterThan(0)

      const independent = await SetupClient.createWallet({
        chain: 'main',
        rootKeyHex: independentRootHex,
        active: freshStorage,
      })
      // BRC-38 preserves the source storageIdentityKey in user.activeStorage;
      // an independent Toolbox instance activates its new local storage before spending.
      await independent.storage.setActive(freshStorage.getSettings().storageIdentityKey)
      const independentTracker = attachOfflineChainTracker(independent, validRoots)

      // 6a. Verify recovered BRC-29 counterparty payment outpoint & derivation metadata.
      const defaultOutputs = await independent.wallet.listOutputs({
        basket: 'default',
        include: 'locking scripts',
        includeCustomInstructions: true,
      })
      const recoveredPayment = defaultOutputs.outputs.find((o) => o.outpoint === `${funded.txid}.0`)
      expect(recoveredPayment).toBeDefined()
      expect(recoveredPayment?.satoshis).toBe(250_000)

      // Verify counterparty derivation metadata and locking script on the storage row and independent key re-derivation.
      const [storedPaymentRow] = await freshStorage.findOutputs({
        partial: { userId: imported.userId, txid: funded.txid, vout: 0 },
      })
      expect(storedPaymentRow?.lockingScript).toBeDefined()
      expect(Utils.toHex(storedPaymentRow!.lockingScript!).toLowerCase()).toBe(
        funded.paymentLockHex.toLowerCase(),
      )
      expect(storedPaymentRow?.derivationPrefix).toBe(derivationPrefix)
      expect(storedPaymentRow?.derivationSuffix).toBe(derivationSuffix)
      expect(storedPaymentRow?.senderIdentityKey).toBe(senderIdentityKey)

      const rederivedPriv = new KeyDeriver(PrivateKey.fromHex(independentRootHex)).derivePrivateKey(
        BRC29_PROTOCOL,
        `${storedPaymentRow!.derivationPrefix} ${storedPaymentRow!.derivationSuffix}`,
        storedPaymentRow!.senderIdentityKey!,
      )
      expect(new P2PKH().lock(rederivedPriv.toAddress()).toHex().toLowerCase()).toBe(
        funded.paymentLockHex.toLowerCase(),
      )

      // 6b. Verify recovered 1sat basket outpoint, customInstructions remittance, and tags.
      const itemOutputs = await independent.wallet.listOutputs({
        basket: '1sat',
        include: 'locking scripts',
        includeCustomInstructions: true,
        includeTags: true,
      })
      const recoveredItem = itemOutputs.outputs.find((o) => o.outpoint === `${funded.txid}.1`)
      expect(recoveredItem).toBeDefined()
      expect(recoveredItem?.satoshis).toBe(1)
      expect(recoveredItem?.customInstructions).toBe(itemCustomInstructions)
      expect(recoveredItem?.tags).toContain('brc150')
      expect(recoveredItem?.tags).toContain(itemRemitTag)
      const [storedItemRow] = await freshStorage.findOutputs({
        partial: { userId: imported.userId, txid: funded.txid, vout: 1 },
      })
      expect(storedItemRow?.lockingScript).toBeDefined()
      expect(Utils.toHex(storedItemRow!.lockingScript!).toLowerCase()).toBe(itemLockHex.toLowerCase())

      // 6c. Verify recovered BRC-52 certificate & encrypted keyring fields.
      const certs = await independent.wallet.listCertificates({
        certifiers: [certifierKey],
        types: [certType],
      })
      expect(certs.totalCertificates).toBe(1)
      expect(certs.certificates[0]).toMatchObject({
        type: certType,
        serialNumber: certSerial,
        certifier: certifierKey,
        subject: identityKey,
        revocationOutpoint: certRevocation,
        signature: certSig,
        fields: {
          handle: 'ZW5jcnlwdGVkLWhhbmRsZQ==',
          email: 'ZW5jcnlwdGVkLWVtYWls',
        },
      })
      const storedFields = await freshStorage.findCertificateFields({
        partial: { userId: imported.userId },
      })
      expect(
        storedFields.map((f) => ({ name: f.fieldName, masterKey: f.masterKey })).sort((a, b) =>
          a.name.localeCompare(b.name),
        ),
      ).toEqual([
        { name: 'email', masterKey: 'bWFzdGVyLWtleS1lbWFpbA==' },
        { name: 'handle', masterKey: 'bWFzdGVyLWtleS1oYW5kbGU=' },
      ])

      // 7. Execute a REAL spend of the recovered counterparty BRC-29 UTXO in the independent wallet
      //    and cryptographically verify the signed unlocking script against the original locking script.
      const externalRecipient = PrivateKey.fromRandom().toPublicKey().toAddress()
      const recipientLockHex = new P2PKH().lock(externalRecipient).toHex()
      const spend = await independent.wallet.createAction({
        description: 'Independent Toolbox exit spend',
        outputs: [
          {
            lockingScript: recipientLockHex,
            satoshis: 100_000,
            outputDescription: 'exit payout',
          },
        ],
        options: {
          noSend: true,
          acceptDelayedBroadcast: false,
          randomizeOutputs: false,
        },
      })
      expect(spend.txid).toMatch(/^[0-9a-f]{64}$/)
      expect(spend.tx).toBeDefined()

      const spendTx = Transaction.fromAtomicBEEF(spend.tx!)
      expect(spendTx.inputs.some((inp) => inp.sourceTXID === funded.txid && inp.sourceOutputIndex === 0)).toBe(true)
      expect(spendTx.outputs[0]?.satoshis).toBe(100_000)
      expect(spendTx.outputs[0]?.lockingScript.toHex().toLowerCase()).toBe(recipientLockHex.toLowerCase())
      // Cryptographically verifies P2PKH signature + input script + source tx SPV merkle proof.
      expect(await spendTx.verify(independentTracker)).toBe(true)
    },
    60_000,
  )

  it(
    'supports custom-passphrase BRC-39 importBRC39 round-trip and fails closed on wrong passphrase or tampered ciphertext',
    async () => {
      const rootKeyHex = PrivateKey.fromRandom().toHex()
      const identityKey = PrivateKey.fromHex(rootKeyHex).toPublicKey().toString()
      const source = await SetupClient.createWalletIdb({
        chain: 'main',
        rootKeyHex,
        databaseName: `handcash-pass-src-${crypto.randomUUID()}`,
      })
      storagesToClose.push(source.activeStorage)

      const json = await exportBrc38JsonStreaming(source.activeStorage, identityKey)
      const passphrase = 'independent-exit-passphrase'
      const sealed = await encryptBrc39Lean(json, passphrase)

      const freshStorage = await SetupClient.createStorageIdb({
        chain: 'main',
        rootKeyHex,
        databaseName: `handcash-pass-dst-${crypto.randomUUID()}`,
      })
      storagesToClose.push(freshStorage)

      const imported = await importBRC39(freshStorage, Array.from(sealed), passphrase, {
        mode: 'restore',
      })
      expect(imported.identityKey).toBe(identityKey)

      await expect(decryptBRC39(Array.from(sealed), 'wrong-passphrase')).rejects.toThrow()
      const tampered = Uint8Array.from(sealed)
      tampered[tampered.length - 1] ^= 0xff
      await expect(decryptBRC39(Array.from(tampered), passphrase)).rejects.toThrow()
    },
    60_000,
  )
})
