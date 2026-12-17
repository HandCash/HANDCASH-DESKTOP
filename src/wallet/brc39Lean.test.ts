import 'fake-indexeddb/auto'
import { describe, expect, it } from 'vitest'
import { PrivateKey } from '@bsv/sdk'
import { argon2id } from 'hash-wasm'
import {
  BRC39_MAX_ITERATIONS,
  BRC39_MAX_MEMORY_KIB,
  BRC39_MAX_PARALLELISM,
  StorageIdb,
  decryptBRC39,
  encryptBRC39,
  exportBRC38Json,
  parseBRC38Json,
} from '@handcash/wallet-engine'
import { decryptBrc39Lean, encryptBrc39Lean } from './brc39Lean'

// Pinned from p2ppsr/interop fixtures/wallet-data/v1/all-categories.brc38.json
const TPNIL_ALL_CATEGORIES_BRC38 = JSON.stringify({
  brc: 38,
  title: 'User Wallet Data Format',
  formatVersion: 1,
  exportedAt: '2026-01-02T03:04:05.006Z',
  sourceStorage: {
    created_at: '2026-01-02T03:04:05.006Z',
    updated_at: '2026-01-02T03:04:05.006Z',
    storageIdentityKey: '1111111111111111111111111111111111111111111111111111111111111111',
    storageName: 'Unfunded portability fixture',
    chain: 'test',
    dbtype: 'SQLite',
    maxOutputScript: 10000,
  },
  user: {
    created_at: '2026-01-02T03:04:05.006Z',
    updated_at: '2026-01-02T03:04:05.006Z',
    userId: 1,
    identityKey: '02fe8d1eb1bcb3432b1db5833ff5f2226d9cb5e65cee430558c18ed3a3c86ce1af',
    activeStorage: '1111111111111111111111111111111111111111111111111111111111111111',
  },
  tables: {
    provenTxs: [{
      created_at: '2026-01-02T03:04:05.006Z',
      updated_at: '2026-01-02T03:04:05.006Z',
      provenTxId: 1,
      txid: 'cfe49d8f1ce145622642badc66cc70665a69a6cfc2376ef3499e2c8392001814',
      height: 1,
      index: 0,
      merklePath: 'AQID',
      rawTx: 'AQAAAAABAQAAAAAAAAABUQAAAAA=',
      blockHash: '2222222222222222222222222222222222222222222222222222222222222222',
      merkleRoot: 'cfe49d8f1ce145622642badc66cc70665a69a6cfc2376ef3499e2c8392001814',
    }],
    provenTxReqs: [{
      created_at: '2026-01-02T03:04:05.006Z',
      updated_at: '2026-01-02T03:04:05.006Z',
      provenTxReqId: 1,
      provenTxId: 1,
      txid: 'cfe49d8f1ce145622642badc66cc70665a69a6cfc2376ef3499e2c8392001814',
      status: 'completed',
      attempts: 1,
      notified: true,
      history: { notes: [] },
      notify: { transactionIds: [1] },
      rawTx: 'AQAAAAABAQAAAAAAAAABUQAAAAA=',
      inputBEEF: 'BAUG',
    }],
    outputBaskets: [{
      created_at: '2026-01-02T03:04:05.006Z',
      updated_at: '2026-01-02T03:04:05.006Z',
      userId: 1,
      basketId: 1,
      name: 'default',
      numberOfDesiredUTXOs: 144,
      minimumDesiredUTXOValue: 32,
      isDeleted: false,
    }],
    transactions: [{
      created_at: '2026-01-02T03:04:05.006Z',
      updated_at: '2026-01-02T03:04:05.006Z',
      userId: 1,
      transactionId: 1,
      provenTxId: 1,
      txid: 'cfe49d8f1ce145622642badc66cc70665a69a6cfc2376ef3499e2c8392001814',
      status: 'completed',
      reference: 'Zml4dHVyZQ==',
      isOutgoing: false,
      satoshis: 1,
      description: 'Fixture',
      version: 1,
      lockTime: 0,
      rawTx: 'AQAAAAABAQAAAAAAAAABUQAAAAA=',
      inputBEEF: 'BAUG',
    }],
    commissions: [{
      created_at: '2026-01-02T03:04:05.006Z',
      updated_at: '2026-01-02T03:04:05.006Z',
      userId: 1,
      commissionId: 1,
      transactionId: 1,
      satoshis: 0,
      keyOffset: 'fixture',
      isRedeemed: false,
      lockingScript: 'UQ==',
    }],
    outputs: [{
      created_at: '2026-01-02T03:04:05.006Z',
      updated_at: '2026-01-02T03:04:05.006Z',
      userId: 1,
      outputId: 1,
      transactionId: 1,
      basketId: 1,
      txid: 'cfe49d8f1ce145622642badc66cc70665a69a6cfc2376ef3499e2c8392001814',
      vout: 0,
      satoshis: 1,
      spendable: false,
      change: false,
      outputDescription: 'Unfunded fixture',
      providedBy: 'you',
      purpose: 'fixture',
      type: 'custom',
      lockingScript: 'UQ==',
      derivationPrefix: 'AQ==',
      derivationSuffix: 'Ag==',
    }],
    outputTags: [{
      created_at: '2026-01-02T03:04:05.006Z',
      updated_at: '2026-01-02T03:04:05.006Z',
      userId: 1,
      outputTagId: 1,
      tag: 'deleted-fixture',
      isDeleted: true,
    }],
    outputTagMaps: [{
      created_at: '2026-01-02T03:04:05.006Z',
      updated_at: '2026-01-02T03:04:05.006Z',
      outputId: 1,
      outputTagId: 1,
      isDeleted: true,
    }],
    txLabels: [{
      created_at: '2026-01-02T03:04:05.006Z',
      updated_at: '2026-01-02T03:04:05.006Z',
      userId: 1,
      txLabelId: 1,
      label: 'deleted-fixture',
      isDeleted: true,
    }],
    txLabelMaps: [{
      created_at: '2026-01-02T03:04:05.006Z',
      updated_at: '2026-01-02T03:04:05.006Z',
      transactionId: 1,
      txLabelId: 1,
      isDeleted: true,
    }],
    certificates: [{
      created_at: '2026-01-02T03:04:05.006Z',
      updated_at: '2026-01-02T03:04:05.006Z',
      userId: 1,
      certificateId: 1,
      type: 'AQ==',
      serialNumber: 'Ag==',
      certifier: '02fe8d1eb1bcb3432b1db5833ff5f2226d9cb5e65cee430558c18ed3a3c86ce1af',
      subject: '02fe8d1eb1bcb3432b1db5833ff5f2226d9cb5e65cee430558c18ed3a3c86ce1af',
      verifier: '02fe8d1eb1bcb3432b1db5833ff5f2226d9cb5e65cee430558c18ed3a3c86ce1af',
      revocationOutpoint: 'cfe49d8f1ce145622642badc66cc70665a69a6cfc2376ef3499e2c8392001814.0',
      signature: '0102',
      isDeleted: true,
    }],
    certificateFields: [{
      created_at: '2026-01-02T03:04:05.006Z',
      updated_at: '2026-01-02T03:04:05.006Z',
      userId: 1,
      certificateId: 1,
      fieldName: 'fixture',
      fieldValue: 'encrypted-fixture',
      masterKey: 'AQID',
    }],
    syncStates: [{
      created_at: '2026-01-02T03:04:05.006Z',
      updated_at: '2026-01-02T03:04:05.006Z',
      userId: 1,
      syncStateId: 1,
      storageIdentityKey: '3333333333333333333333333333333333333333333333333333333333333333',
      storageName: 'Fixture peer',
      status: 'success',
      init: true,
      refNum: 'fixture',
      syncMap: {
        provenTx: { entityName: 'provenTx', idMap: {}, count: 0 },
        outputBasket: { entityName: 'outputBasket', idMap: {}, count: 0 },
        transaction: { entityName: 'transaction', idMap: {}, count: 0 },
        provenTxReq: { entityName: 'provenTxReq', idMap: {}, count: 0 },
        txLabel: { entityName: 'txLabel', idMap: {}, count: 0 },
        txLabelMap: { entityName: 'txLabelMap', idMap: {}, count: 0 },
        output: { entityName: 'output', idMap: {}, count: 0 },
        outputTag: { entityName: 'outputTag', idMap: {}, count: 0 },
        outputTagMap: { entityName: 'outputTagMap', idMap: {}, count: 0 },
        certificate: { entityName: 'certificate', idMap: {}, count: 0 },
        certificateField: { entityName: 'certificateField', idMap: {}, count: 0 },
        commission: { entityName: 'commission', idMap: {}, count: 0 },
      },
      when: '2026-01-02T03:04:05.006Z',
      satoshis: 0,
    }],
  },
})

async function sealFastBrc39Envelope(plaintext: Uint8Array, password: string): Promise<Uint8Array> {
  const salt = new Uint8Array(32).fill(7)
  const nonce = new Uint8Array(32).fill(9)
  const rawKey = await argon2id({
    password: new TextEncoder().encode(password.normalize('NFC')),
    salt,
    iterations: 1,
    memorySize: 8,
    parallelism: 1,
    hashLength: 32,
    outputType: 'binary',
  })
  const key = await crypto.subtle.importKey('raw', new Uint8Array(rawKey), 'AES-GCM', false, ['encrypt'])
  const sealed = await crypto.subtle.encrypt(
    { name: 'AES-GCM', iv: nonce, tagLength: 128 },
    key,
    new Uint8Array(plaintext),
  )
  const out = new Uint8Array(33 + 32 + 32 + sealed.byteLength)
  out.set([0x57, 0x44, 0x41, 0x54, 1, 1, 38, 1, 0, 32, 32], 0)
  const view = new DataView(out.buffer)
  view.setUint32(11, 1, false)
  view.setUint32(15, 8, false)
  out[19] = 1
  out[20] = 32
  out.set(salt, 33)
  out.set(nonce, 65)
  out.set(new Uint8Array(sealed), 97)
  return out
}

async function brc38Document(): Promise<string> {
  const identityKey = PrivateKey.fromRandom().toPublicKey().toString()
  const storage = new StorageIdb({
    chain: 'main',
    feeModel: { model: 'sat/kb', value: 1 },
    commissionSatoshis: 0,
  } as ConstructorParameters<typeof StorageIdb>[0])
  await storage.migrate(`brc39-lean-${crypto.randomUUID()}`, PrivateKey.fromRandom().toPublicKey().toString())
  await storage.makeAvailable()
  await storage.findOrInsertUser(identityKey)
  return exportBRC38Json(storage, identityKey)
}

describe('toolbox IndexedDB surface the activity ledger relies on', () => {
  it('lists settled transaction ids from status_userId without reading records', async () => {
    const identityKey = PrivateKey.fromRandom().toPublicKey().toString()
    const storage = new StorageIdb({
      chain: 'main', feeModel: { model: 'sat/kb', value: 1 }, commissionSatoshis: 0,
    } as ConstructorParameters<typeof StorageIdb>[0])
    await storage.migrate(`ledger-idb-${crypto.randomUUID()}`, PrivateKey.fromRandom().toPublicKey().toString())
    await storage.makeAvailable()
    const { user } = await storage.findOrInsertUser(identityKey)
    const now = new Date()
    const insert = (status: string, n: number) => storage.insertTransaction({
      created_at: now, updated_at: now, transactionId: 0, userId: user.userId, status: status as never,
      reference: `ref-${n}`, isOutgoing: false, satoshis: n, description: `tx ${n}`, version: 1, lockTime: 0,
      txid: n.toString(16).padStart(64, '0'),
    })
    const completed = await insert('completed', 1)
    const unproven = await insert('unproven', 2)
    await insert('failed', 3)
    const trx = (storage as unknown as { toDbTrx: (s: string[], m: string) => {
      objectStore(n: string): { index(n: string): { getAllKeys(q: unknown): Promise<unknown[]> }; get(k: unknown): Promise<unknown> }
      done: Promise<void>
    } }).toDbTrx(['transactions'], 'readonly')
    const index = trx.objectStore('transactions').index('status_userId')
    expect(await index.getAllKeys(['completed', user.userId])).toEqual([completed])
    expect(await index.getAllKeys(['unproven', user.userId])).toEqual([unproven])
    expect(await trx.objectStore('transactions').get(completed)).toMatchObject({ satoshis: 1, description: 'tx 1' })
    await trx.done
  })
})

describe('lean BRC-39', () => {
  it('is byte-compatible with the toolbox in both directions and keeps failing closed', async () => {
    const json = await brc38Document()
    const password = 'history-secret ü'

    const lean = await encryptBrc39Lean(json, password)
    expect(await decryptBRC39(lean, password)).toEqual(JSON.parse(json))

    const toolbox = Uint8Array.from(await encryptBRC39(json, password))
    expect(await decryptBrc39Lean(toolbox, password)).toEqual(await decryptBRC39(toolbox, password))
    expect(Array.from(lean.subarray(0, 33))).toEqual(Array.from(toolbox.subarray(0, 33)))

    await expect(decryptBrc39Lean(lean, 'wrong')).rejects.toThrow('authentication failed')
    const tampered = lean.slice()
    tampered[tampered.length - 20]! ^= 1
    await expect(decryptBrc39Lean(tampered, password)).rejects.toThrow('authentication failed')
    await expect(encryptBrc39Lean('{"brc":38}', password)).rejects.toThrow()
  }, 60_000)

  it('round-trips TPNIL all-categories.brc38.json with NFC passphrase normalization across lean and toolbox', async () => {
    const passwordNfd = 'LAB_SELF_TEST_ONLY-e\u0301-passphrase'
    const passwordNfc = passwordNfd.normalize('NFC')
    expect(passwordNfd).not.toBe(passwordNfc)

    const parsed = parseBRC38Json(TPNIL_ALL_CATEGORIES_BRC38)
    expect(Object.keys(parsed.tables)).toHaveLength(13)
    expect(Object.values(parsed.tables).reduce((sum, rows) => sum + rows.length, 0)).toBe(13)

    const leanFile = await encryptBrc39Lean(TPNIL_ALL_CATEGORIES_BRC38, passwordNfd)
    expect(leanFile.length).toBe(new TextEncoder().encode(TPNIL_ALL_CATEGORIES_BRC38).length + 113)
    expect(await decryptBrc39Lean(leanFile, passwordNfc)).toEqual(parsed)
    expect(await decryptBRC39(leanFile, passwordNfc)).toEqual(parsed)

    const toolboxFile = Uint8Array.from(await encryptBRC39(TPNIL_ALL_CATEGORIES_BRC38, passwordNfc))
    expect(await decryptBrc39Lean(toolboxFile, passwordNfd)).toEqual(parsed)
    expect(await decryptBRC39(toolboxFile, passwordNfd)).toEqual(parsed)
  }, 60_000)

  it('rejects TPNIL wallet-data-envelope negative vectors, KDF bounds, truncation, and invalid UTF-8', async () => {
    const password = 'LAB_SELF_TEST_ONLY-e\u0301-passphrase'
    const plaintext = new TextEncoder().encode(TPNIL_ALL_CATEGORIES_BRC38)
    const file = await sealFastBrc39Envelope(plaintext, password)
    expect(await decryptBrc39Lean(file, password.normalize('NFC'))).toEqual(parseBRC38Json(TPNIL_ALL_CATEGORIES_BRC38))

    // Wrong passphrases
    await expect(decryptBrc39Lean(file, password + ' ')).rejects.toThrow('authentication failed')
    await expect(decryptBrc39Lean(file, 'wrong password')).rejects.toThrow('authentication failed')

    // Tampered ciphertext start and auth tag end
    for (const offset of [97, file.length - 1]) {
      const changed = file.slice()
      changed[offset]! ^= 1
      await expect(decryptBrc39Lean(changed, password)).rejects.toThrow('authentication failed')
    }

    // Altered magic, header constants, salt/nonce length, hash length, and reserved bytes
    for (const offset of [0, 4, 5, 6, 7, 8, 9, 10, 20, 21, 32]) {
      const changed = file.slice()
      changed[offset]! ^= 128
      await expect(decryptBrc39Lean(changed, password)).rejects.toThrow()
    }
    for (const offset of [9, 10]) {
      const changed = file.slice()
      changed[offset] = 0
      await expect(decryptBrc39Lean(changed, password)).rejects.toThrow()
    }

    // Invalid KDF bounds (BRC-39 §11.1: iterations<=14, memoryKiB<=262144, parallelism<=4, saltLength>=8, memoryKiB>=8*parallelism)
    expect(BRC39_MAX_ITERATIONS).toBe(14)
    expect(BRC39_MAX_MEMORY_KIB).toBe(262_144)
    expect(BRC39_MAX_PARALLELISM).toBe(4)
    {
      const shortSalt = file.slice()
      shortSalt[9] = 7
      await expect(decryptBrc39Lean(shortSalt, password)).rejects.toThrow('Invalid BRC-39 salt length')
      await expect(decryptBRC39(shortSalt, password)).rejects.toThrow('Invalid BRC-39 salt length')
    }
    const writeU32 = (buf: Uint8Array, offset: number, value: number) => {
      new DataView(buf.buffer, buf.byteOffset, buf.byteLength).setUint32(offset, value, false)
    }
    for (const [offset, value, expected] of [
      [11, 0, 'Invalid BRC-39 Argon2id iterations'],
      [11, BRC39_MAX_ITERATIONS + 1, 'Invalid BRC-39 Argon2id iterations'],
      [15, 0, 'Invalid BRC-39 Argon2id memoryKiB'],
      [15, 7, 'Invalid BRC-39 Argon2id memoryKiB'],
      [15, BRC39_MAX_MEMORY_KIB + 1, 'Invalid BRC-39 Argon2id memoryKiB'],
    ] as const) {
      const changed = file.slice()
      writeU32(changed, offset, value)
      await expect(decryptBrc39Lean(changed, password)).rejects.toThrow(expected)
      await expect(decryptBRC39(changed, password)).rejects.toThrow(expected)
    }
    for (const parallelism of [0, BRC39_MAX_PARALLELISM + 1]) {
      const changed = file.slice()
      changed[19] = parallelism
      await expect(decryptBrc39Lean(changed, password)).rejects.toThrow('Invalid BRC-39 Argon2id parallelism')
      await expect(decryptBRC39(changed, password)).rejects.toThrow('Invalid BRC-39 Argon2id parallelism')
    }
    {
      const changed = file.slice()
      changed[19] = 4
      writeU32(changed, 15, 31)
      await expect(decryptBrc39Lean(changed, password)).rejects.toThrow('Invalid BRC-39 Argon2id memoryKiB')
      await expect(decryptBRC39(changed, password)).rejects.toThrow('Invalid BRC-39 Argon2id memoryKiB')
    }

    // Truncated files
    await expect(decryptBrc39Lean(file.subarray(0, 50), password)).rejects.toThrow('too short')
    await expect(decryptBrc39Lean(file.subarray(0, 112), password)).rejects.toThrow('Invalid BRC-39 ciphertext')
    await expect(decryptBrc39Lean(file.subarray(0, 113), password)).rejects.toThrow('Invalid BRC-39 ciphertext')
    await expect(decryptBrc39Lean(file.subarray(0, -1), password)).rejects.toThrow('authentication failed')

    // Authenticated invalid UTF-8 plaintext must fail closed instead of substituting U+FFFD
    const badUtf8 = new TextEncoder().encode(TPNIL_ALL_CATEGORIES_BRC38)
    const marker = badUtf8.indexOf('Unfunded'.charCodeAt(0))
    expect(marker).toBeGreaterThan(0)
    badUtf8[marker] = 0x80
    const badUtf8File = await sealFastBrc39Envelope(badUtf8, password)
    await expect(decryptBrc39Lean(badUtf8File, password)).rejects.toThrow()
  })
})
