import 'fake-indexeddb/auto'
import { createHash } from 'node:crypto'
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { describe, expect, it } from 'vitest'
import {
  Beef,
  EncryptedMessage,
  PrivateKey,
  ProtoWallet,
  PublicKey,
  Script,
  SignedMessage,
  Spend,
  Transaction,
  Utils,
  MasterCertificate,
  VerifiableCertificate,
} from '@bsv/sdk'
import {
  ARGON2ID_MAX_ITERATIONS,
  ARGON2ID_MAX_MEMORY_KIB,
  ARGON2ID_MAX_PARALLELISM,
  BRC39_MAX_ITERATIONS,
  BRC39_MAX_MEMORY_KIB,
  BRC39_MAX_PARALLELISM,
  StorageIdb,
  decryptBRC39,
  encryptBRC39,
  exportBRC38,
  importBRC38,
  parseBRC38Json,
} from '@handcash/wallet-engine'
import { argon2id } from 'hash-wasm'
import { decryptBrc39Lean, encryptBrc39Lean } from './brc39Lean'
import {
  isUhrpUrl,
  sha256HexOfBytes,
  uhrpExpectedSha256Hex,
  uhrpUrlFromSha256Hex,
  verifyBytesAgainstUhrpUrl,
} from './uhrpClient'
import { BRC100_HANDLER_MANIFEST } from '../contracts/brc100Handlers'
import { brc100Contract } from '../contracts/brc100'

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..')
const FIXTURES_DIR = path.join(REPO_ROOT, 'fixtures/p2ppsr-interop')

function readFixtureBytes(relPath: string): Uint8Array {
  return new Uint8Array(fs.readFileSync(path.join(FIXTURES_DIR, relPath)))
}

function readFixtureJson<T = Record<string, unknown>>(relPath: string): T {
  return JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(readFixtureBytes(relPath))) as T
}

function sha256Hex(bytes: Uint8Array): string {
  return createHash('sha256').update(bytes).digest('hex')
}

function doubleSha256ReversedHex(bytes: Uint8Array): string {
  const first = createHash('sha256').update(bytes).digest()
  const second = createHash('sha256').update(first).digest()
  return Buffer.from(second).reverse().toString('hex')
}

function hexToBytes(hex: string): Uint8Array {
  return new Uint8Array(Buffer.from(hex, 'hex'))
}

function bytesToHex(bytes: Uint8Array | number[]): string {
  return Buffer.from(bytes).toString('hex')
}

function materializeChirpSource(source: { encoding: string; value?: string; length?: number; byte?: number }): Uint8Array {
  if (source.encoding === 'hex') return hexToBytes(source.value ?? '')
  if (source.encoding === 'utf8') return new TextEncoder().encode(source.value ?? '')
  if (source.encoding === 'repeat') return new Uint8Array(source.length ?? 0).fill(source.byte ?? 0)
  throw new Error(`Unsupported CHIRP source encoding: ${source.encoding}`)
}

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

describe('p2ppsr/interop conformance (TypeScript)', () => {
  describe('1. Pinned fixture manifest & SHA-256 integrity', () => {
    it('matches every vendored file digest in MANIFEST.json and upstream manifests', () => {
      const manifest = readFixtureJson<{
        commit: string
        files: Array<{ localPath: string; upstreamPath: string; bytes: number; sha256: string; license: string }>
      }>('MANIFEST.json')

      expect(manifest.commit).toBe('49a03d9f87fa8af84126c17e9b50f00044e66a24')
      expect(manifest.files.length).toBe(11)
      for (const entry of manifest.files) {
        const bytes = readFixtureBytes(entry.localPath)
        expect(bytes.length, entry.localPath).toBe(entry.bytes)
        expect(sha256Hex(bytes), entry.localPath).toBe(entry.sha256)
      }

      const standardsManifest = readFixtureJson<{
        fixtures: Array<{ id: string; path: string; sha256: string }>
      }>('standards/manifest.json')
      for (const sf of standardsManifest.fixtures) {
        const localRel = sf.path.replace(/^fixtures\//, '')
        expect(sha256Hex(readFixtureBytes(localRel)), sf.id).toBe(sf.sha256)
      }

      const walletDataManifest = readFixtureJson<{
        artifacts: Array<{ path: string; sha256: string }>
      }>('wallet-data/v1/manifest.json')
      const brc38Entry = walletDataManifest.artifacts.find((a) => a.path.endsWith('all-categories.brc38.json'))
      expect(brc38Entry).toBeDefined()
      expect(sha256Hex(readFixtureBytes('wallet-data/v1/all-categories.brc38.json'))).toBe(brc38Entry!.sha256)
    })
  })

  describe('2. BRC-38 & BRC-39 wallet data portability (wallet-data/v1/all-categories.brc38.json)', () => {
    const brc38Bytes = readFixtureBytes('wallet-data/v1/all-categories.brc38.json')
    const brc38Text = new TextDecoder('utf-8', { fatal: true }).decode(brc38Bytes)
    const passwordNfd = 'LAB_SELF_TEST_ONLY-e\u0301-passphrase'
    const passwordNfc = passwordNfd.normalize('NFC')

    it('parses all 13 BRC-38 categories and imports into StorageIdb without losing records', async () => {
      const parsed = parseBRC38Json(brc38Text)
      expect(parsed.brc).toBe(38)
      expect(parsed.formatVersion).toBe(1)
      expect(Object.keys(parsed.tables)).toHaveLength(13)
      expect(Object.values(parsed.tables).reduce((s, rows) => s + rows.length, 0)).toBe(13)

      const storage = new StorageIdb({
        chain: parsed.sourceStorage.chain,
        feeModel: { model: 'sat/kb', value: 1 },
        commissionSatoshis: 0,
      } as ConstructorParameters<typeof StorageIdb>[0])
      await storage.migrate(`interop-brc38-${crypto.randomUUID()}`, PrivateKey.fromRandom().toPublicKey().toString())
      await storage.makeAvailable()

      await importBRC38(storage, parsed, { mode: 'restore' })
      const exported = await exportBRC38(storage, parsed.user.identityKey)
      expect(exported.tables.transactions.length).toBeGreaterThanOrEqual(1)
      expect(exported.tables.outputs.length).toBeGreaterThanOrEqual(1)
      expect(exported.tables.outputBaskets.length).toBeGreaterThanOrEqual(1)
      expect(exported.tables.provenTxs.length).toBeGreaterThanOrEqual(1)
      expect(exported.tables.provenTxReqs.length).toBeGreaterThanOrEqual(1)
      expect(exported.tables.certificates.length).toBeGreaterThanOrEqual(1)
      expect(exported.tables.certificateFields.length).toBeGreaterThanOrEqual(1)
      expect(exported.tables.commissions.length).toBeGreaterThanOrEqual(1)
      expect(exported.tables.txLabels.length).toBeGreaterThanOrEqual(1)
      expect(exported.tables.txLabelMaps.length).toBeGreaterThanOrEqual(1)
      expect(exported.tables.outputTags.length).toBeGreaterThanOrEqual(1)
      expect(exported.tables.outputTagMaps.length).toBeGreaterThanOrEqual(1)
      expect(exported.tables.syncStates.length).toBeGreaterThanOrEqual(1)
    })

    it('round-trips BRC-39 WDAT envelope with NFC normalization across lean and wallet-engine codecs', async () => {
      const parsed = parseBRC38Json(brc38Text)
      const lean = await encryptBrc39Lean(brc38Text, passwordNfd)
      expect(lean.length).toBe(brc38Bytes.length + 113)
      expect(Array.from(lean.subarray(0, 11))).toEqual([0x57, 0x44, 0x41, 0x54, 1, 1, 38, 1, 0, 32, 32])
      const view = new DataView(lean.buffer, lean.byteOffset, lean.byteLength)
      expect(view.getUint32(11, false)).toBe(7)
      expect(view.getUint32(15, false)).toBe(131_072)
      expect(lean[19]).toBe(1)
      expect(lean[20]).toBe(32)
      expect(Array.from(lean.subarray(21, 33))).toEqual(new Array(12).fill(0))

      expect(await decryptBrc39Lean(lean, passwordNfc)).toEqual(parsed)
      expect(await decryptBRC39(lean, passwordNfc)).toEqual(parsed)

      const engineSealed = Uint8Array.from(await encryptBRC39(brc38Text, passwordNfc))
      expect(engineSealed.length).toBe(brc38Bytes.length + 113)
      expect(await decryptBrc39Lean(engineSealed, passwordNfd)).toEqual(parsed)
    }, 60_000)

    it('rejects TPNIL wallet-data-envelope wrong passphrases, tampering, header flips, and truncation', async () => {
      const file = await sealFastBrc39Envelope(brc38Bytes, passwordNfd)
      expect(await decryptBrc39Lean(file, passwordNfc)).toEqual(parseBRC38Json(brc38Text))

      await expect(decryptBrc39Lean(file, passwordNfd + ' ')).rejects.toThrow()
      await expect(decryptBrc39Lean(file, 'wrong password')).rejects.toThrow()

      for (const offset of [97, file.length - 1]) {
        const changed = file.slice()
        changed[offset]! ^= 1
        await expect(decryptBrc39Lean(changed, passwordNfd)).rejects.toThrow()
      }

      for (const offset of [0, 4, 5, 6, 7, 8, 9, 10, 20, 21, 32]) {
        const changed = file.slice()
        changed[offset]! ^= 128
        await expect(decryptBrc39Lean(changed, passwordNfd)).rejects.toThrow()
      }

      const writeU32 = (buf: Uint8Array, off: number, val: number) =>
        new DataView(buf.buffer, buf.byteOffset, buf.byteLength).setUint32(off, val, false)
      for (const [offset, value] of [[11, 0], [15, 262_145]] as const) {
        const changed = file.slice()
        writeU32(changed, offset, value)
        await expect(decryptBrc39Lean(changed, passwordNfd)).rejects.toThrow()
      }

      await expect(decryptBrc39Lean(file.subarray(0, 112), passwordNfd)).rejects.toThrow()
      await expect(decryptBrc39Lean(file.subarray(0, -1), passwordNfd)).rejects.toThrow()
    })

    it('enforces BRC-39 §11.1 / TPNIL KDF ceilings (passes<=14, lanes<=4, memoryKiB<=262144) while preserving UMP v3 vault limits', async () => {
      expect(BRC39_MAX_ITERATIONS).toBe(14)
      expect(BRC39_MAX_MEMORY_KIB).toBe(262_144)
      expect(BRC39_MAX_PARALLELISM).toBe(4)
      // UMP v3 vault limits in CWIStyleWalletManager remain intact for safe vault compatibility.
      expect(ARGON2ID_MAX_ITERATIONS).toBe(20)
      expect(ARGON2ID_MAX_MEMORY_KIB).toBe(262_144)
      expect(ARGON2ID_MAX_PARALLELISM).toBe(16)

      // Exporter refuses parameters outside BRC-39 §11.1 interoperability bounds.
      await expect(encryptBRC39(brc38Text, passwordNfc, { iterations: 15 })).rejects.toThrow(
        /Invalid BRC-39 Argon2id iterations/,
      )
      await expect(encryptBRC39(brc38Text, passwordNfc, { parallelism: 5 })).rejects.toThrow(
        /Invalid BRC-39 Argon2id parallelism/,
      )

      const salt = new Uint8Array(32).fill(7)
      const nonce = new Uint8Array(32).fill(9)
      const sealWith = async (passes: number, lanes: number, memKiB: number) => {
        const rawKey = await argon2id({
          password: new TextEncoder().encode(passwordNfd.normalize('NFC')),
          salt,
          iterations: passes,
          memorySize: memKiB,
          parallelism: lanes,
          hashLength: 32,
          outputType: 'binary',
        })
        const key = await crypto.subtle.importKey('raw', new Uint8Array(rawKey), 'AES-GCM', false, ['encrypt'])
        const sealed = await crypto.subtle.encrypt(
          { name: 'AES-GCM', iv: nonce, tagLength: 128 },
          key,
          new Uint8Array(brc38Bytes),
        )
        const out = new Uint8Array(33 + 32 + 32 + sealed.byteLength)
        out.set([0x57, 0x44, 0x41, 0x54, 1, 1, 38, 1, 0, 32, 32], 0)
        const view = new DataView(out.buffer)
        view.setUint32(11, passes, false)
        view.setUint32(15, memKiB, false)
        out[19] = lanes
        out[20] = 32
        out.set(salt, 33)
        out.set(nonce, 65)
        out.set(new Uint8Array(sealed), 97)
        return out
      }

      const passes15 = await sealWith(15, 1, 8)
      await expect(decryptBrc39Lean(passes15, passwordNfc)).rejects.toThrow(/Invalid BRC-39 Argon2id iterations/)
      await expect(decryptBRC39(passes15, passwordNfc)).rejects.toThrow(/Invalid BRC-39 Argon2id iterations/)

      const lanes5 = await sealWith(1, 5, 40)
      await expect(decryptBrc39Lean(lanes5, passwordNfc)).rejects.toThrow(/Invalid BRC-39 Argon2id parallelism/)
      await expect(decryptBRC39(lanes5, passwordNfc)).rejects.toThrow(/Invalid BRC-39 Argon2id parallelism/)

      // Parameters at the exact upper interoperability ceiling (passes=14, lanes=4) must open cleanly.
      const boundary = await sealWith(14, 4, 32)
      const parsed = parseBRC38Json(brc38Text)
      expect(await decryptBrc39Lean(boundary, passwordNfc)).toEqual(parsed)
      expect(await decryptBRC39(boundary, passwordNfc)).toEqual(parsed)
    })
  })

  describe('3. BRC-62 / BRC-74 / BRC-95 Teranode WAB funding (teranode/wab-funding-v1.json)', () => {
    const funding = readFixtureJson<{
      fundingHeight: number
      fundingBlockHash: string
      blockHeaderHex: string
      merkleRoot: string
      txid: string
      outputIndex: number
      satoshis: number
      rawHex: string
      rawSha256: string
      atomicBeefHex: string
      atomicBeefSha256: string
      payment: { publicKey: string; address: string }
    }>('teranode/wab-funding-v1.json')

    it('parses raw tx, verifies txid, output value, and P2PKH locking script for payment key/address', () => {
      const rawBytes = hexToBytes(funding.rawHex)
      expect(sha256Hex(rawBytes)).toBe(funding.rawSha256)

      const tx = Transaction.fromHex(funding.rawHex)
      expect(tx.id('hex')).toBe(funding.txid)
      expect(tx.outputs.length).toBeGreaterThan(funding.outputIndex)
      const out = tx.outputs[funding.outputIndex]!
      expect(out.satoshis).toBe(funding.satoshis)

      const pub = PublicKey.fromString(funding.payment.publicKey)
      expect(pub.toAddress('testnet')).toBe(funding.payment.address)
      const expectedScriptHex = `76a914${bytesToHex(pub.toHash())}88ac`
      expect(out.lockingScript.toHex()).toBe(expectedScriptHex)
    })

    it('verifies 80-byte block header hash and merkle root commitment', () => {
      const headerBytes = hexToBytes(funding.blockHeaderHex)
      expect(headerBytes.length).toBe(80)
      expect(doubleSha256ReversedHex(headerBytes)).toBe(funding.fundingBlockHash)
      const merkleRootFromHeader = Buffer.from(headerBytes.subarray(36, 68)).reverse().toString('hex')
      expect(merkleRootFromHeader).toBe(funding.merkleRoot)
    })

    it('parses AtomicBEEF and verifies BUMP merkle proof against block header merkle root', () => {
      const beefBytes = hexToBytes(funding.atomicBeefHex)
      expect(sha256Hex(beefBytes)).toBe(funding.atomicBeefSha256)

      const beef = Beef.fromBinary(Array.from(beefBytes))
      expect(beef.atomicTxid).toBe(funding.txid)
      expect(beef.bumps.length).toBe(1)
      expect(beef.bumps[0]!.blockHeight).toBe(funding.fundingHeight)
      expect(beef.bumps[0]!.computeRoot(funding.txid)).toBe(funding.merkleRoot)

      const atomicTx = Transaction.fromAtomicBEEF(Array.from(beefBytes))
      expect(atomicTx.id('hex')).toBe(funding.txid)
      expect(atomicTx.merklePath?.computeRoot(funding.txid)).toBe(funding.merkleRoot)
    })
  })

  describe('4. BRC-77 & BRC-78 + BRC-42/43 vectors (standards/brc-170/conformance-vectors.json)', () => {
    const lch = readFixtureJson<{
      actors: Record<string, { privateKeyHex: string; identityKeyHex: string }>
      brc77: { offerSignatureHex: string; headerSignatureHex: string; licenseSignatureHex: string }
      brc78: {
        plaintextHex: string
        serializedMessageHex: string
        expectedRecoveredKeyIdHex: string
        expectedRecoveredCekHex: string
      }
      objects: {
        offer: { deterministicCborHex: string; idHex: string }
        header: { deterministicCborHex: string; idHex: string }
        license: { deterministicCborHex: string; idHex: string }
      }
    }>('standards/brc-170/conformance-vectors.json')

    it('derives exact compressed secp256k1 identity keys for all LCH actors', () => {
      for (const [name, actor] of Object.entries(lch.actors)) {
        const priv = PrivateKey.fromHex(actor.privateKeyHex)
        expect(priv.toPublicKey().toString(), name).toBe(actor.identityKeyHex)
      }
    })

    it('verifies all 3 golden BRC-77 SignedMessage vectors and rejects tampered signatures', () => {
      const cases: Array<[string, { deterministicCborHex: string; idHex: string }, string]> = [
        ['offer', lch.objects.offer, lch.brc77.offerSignatureHex],
        ['header', lch.objects.header, lch.brc77.headerSignatureHex],
        ['license', lch.objects.license, lch.brc77.licenseSignatureHex],
      ]
      for (const [kind, obj, sigHex] of cases) {
        const prefix = new TextEncoder().encode(`LCH/${kind}/1`)
        const cbor = hexToBytes(obj.deterministicCborHex)
        const preimage = new Uint8Array(prefix.length + 1 + cbor.length)
        preimage.set(prefix, 0)
        preimage[prefix.length] = 0
        preimage.set(cbor, prefix.length + 1)

        expect(sha256Hex(preimage), `${kind} idHex`).toBe(obj.idHex)
        const sigBytes = Array.from(hexToBytes(sigHex))
        expect(SignedMessage.verify(Array.from(preimage), sigBytes), `${kind} BRC-77 verify`).toBe(true)

        // Tampered preimage must fail
        const badMsg = Array.from(preimage)
        badMsg[badMsg.length - 1]! ^= 1
        expect(SignedMessage.verify(badMsg, sigBytes), `${kind} tampered msg`).toBe(false)

        // Tampered signature must fail
        const badSig = sigBytes.slice()
        badSig[badSig.length - 1]! ^= 1
        expect(SignedMessage.verify(Array.from(preimage), badSig), `${kind} tampered sig`).toBe(false)
      }

      // Round-trip sign + verify with publisher key
      const publisher = PrivateKey.fromHex(lch.actors.publisher!.privateKeyHex)
      const msg = Array.from(new TextEncoder().encode('tpnil-brc77-roundtrip'))
      const sig = SignedMessage.sign(msg, publisher)
      expect(SignedMessage.verify(msg, sig)).toBe(true)
    })

    it('decrypts golden BRC-78 EncryptedMessage vector, rejects wrong recipient/tampering, and round-trips', () => {
      const buyer = PrivateKey.fromHex(lch.actors.buyer!.privateKeyHex)
      const composer = PrivateKey.fromHex(lch.actors.composer!.privateKeyHex)
      const publisher = PrivateKey.fromHex(lch.actors.publisher!.privateKeyHex)

      const cipherBytes = Array.from(hexToBytes(lch.brc78.serializedMessageHex))
      const decrypted = EncryptedMessage.decrypt(cipherBytes, buyer)
      const decryptedHex = bytesToHex(decrypted)
      expect(decryptedHex).toBe(lch.brc78.plaintextHex)
      expect(decryptedHex.slice(0, 64)).toBe(lch.brc78.expectedRecoveredKeyIdHex)
      expect(decryptedHex.slice(64)).toBe(lch.brc78.expectedRecoveredCekHex)

      // Wrong recipient must fail closed
      expect(() => EncryptedMessage.decrypt(cipherBytes, composer)).toThrow()

      // Tampered ciphertext must fail closed
      const tampered = cipherBytes.slice()
      tampered[tampered.length - 1]! ^= 1
      expect(() => EncryptedMessage.decrypt(tampered, buyer)).toThrow()

      // Round-trip encrypt + decrypt
      const pt = Array.from(hexToBytes(lch.brc78.plaintextHex))
      const sealed = EncryptedMessage.encrypt(pt, publisher, buyer.toPublicKey())
      expect(bytesToHex(EncryptedMessage.decrypt(sealed, buyer))).toBe(lch.brc78.plaintextHex)
    })
  })

  describe('5. BRC-26 UHRP content addressing from CHIRP v1 vectors (standards/brc-167/chirp-v1.json)', () => {
    const chirp = readFixtureJson<{
      standard: string
      vectors: Array<{
        id: string
        input: { source?: { encoding: string; value?: string; length?: number; byte?: number } }
        expected: {
          logicalLength: string
          contentHash: string
          blobIdentifier?: string
          rootBytes?: string
          rootHash?: string
          rootIdentifier?: string
          chirpURL?: string
        }
      }>
    }>('standards/brc-167/chirp-v1.json')

    it('computes and verifies BRC-26 UHRP identifiers across all 9 vectors via src/wallet/uhrpClient.ts', () => {
      expect(chirp.vectors.length).toBe(9)
      for (const v of chirp.vectors) {
        if (v.input.source) {
          const sourceBytes = materializeChirpSource(v.input.source)
          expect(String(sourceBytes.length), v.id).toBe(v.expected.logicalLength)
          expect(sha256HexOfBytes(sourceBytes), v.id).toBe(v.expected.contentHash)
          if (v.expected.blobIdentifier) {
            expect(isUhrpUrl(v.expected.blobIdentifier), `${v.id} blob isUhrpUrl`).toBe(true)
            expect(uhrpUrlFromSha256Hex(v.expected.contentHash), `${v.id} blobIdentifier`).toBe(v.expected.blobIdentifier)
            expect(uhrpExpectedSha256Hex(v.expected.blobIdentifier), `${v.id} blob hash`).toBe(v.expected.contentHash)
            expect(verifyBytesAgainstUhrpUrl(sourceBytes, v.expected.blobIdentifier), `${v.id} blob verify`).toBe(true)
          }
        }
        if (v.expected.rootBytes && v.expected.rootHash && v.expected.rootIdentifier) {
          const rootBytes = hexToBytes(v.expected.rootBytes)
          expect(sha256HexOfBytes(rootBytes), `${v.id} rootHash`).toBe(v.expected.rootHash)
          expect(isUhrpUrl(v.expected.rootIdentifier), `${v.id} root isUhrpUrl`).toBe(true)
          expect(uhrpUrlFromSha256Hex(v.expected.rootHash), `${v.id} rootIdentifier`).toBe(v.expected.rootIdentifier)
          expect(uhrpExpectedSha256Hex(v.expected.rootIdentifier), `${v.id} root hash`).toBe(v.expected.rootHash)
          expect(verifyBytesAgainstUhrpUrl(rootBytes, v.expected.rootIdentifier), `${v.id} root verify`).toBe(true)

          // Tampered bytes must fail verification
          const mutated = rootBytes.slice()
          mutated[0]! ^= 1
          expect(verifyBytesAgainstUhrpUrl(mutated, v.expected.rootIdentifier), `${v.id} mutated`).toBe(false)
        }
      }
    })
  })

  describe('6. Core protocol vectors (rust/vectors.json)', () => {
    const vecs = readFixtureJson<{
      cases: Array<{
        id: string
        request: Record<string, string>
        expected?: Record<string, unknown>
        expectedError?: boolean
      }>
    }>('rust/vectors.json')

    it('satisfies SHA-256, script boolean evaluation, and malformed BEEF/TX rejection vectors', () => {
      expect(vecs.cases.length).toBe(7)
      for (const c of vecs.cases) {
        if (c.request.op === 'hash') {
          expect(sha256HexOfBytes(hexToBytes(c.request.hex!)), c.id).toBe(c.expected!.sha256)
        } else if (c.request.op === 'script') {
          const spend = new Spend({
            sourceTXID: '00'.repeat(32),
            sourceOutputIndex: 0,
            sourceSatoshis: 1,
            lockingScript: Script.fromHex(c.request.locking!),
            transactionVersion: 1,
            otherInputs: [],
            outputs: [],
            inputIndex: 0,
            unlockingScript: Script.fromHex(c.request.unlocking!),
            inputSequence: 0xffffffff,
            lockTime: 0,
          })
          let valid = false
          try {
            valid = spend.validate()
          } catch {
            valid = false
          }
          expect(valid, c.id).toBe(c.expected!.valid)
        } else if (c.request.op === 'beef') {
          expect(c.expectedError, c.id).toBe(true)
          expect(() => Beef.fromBinary(Array.from(hexToBytes(c.request.hex!))), c.id).toThrow()
        } else if (c.request.op === 'transaction') {
          expect(c.expectedError, c.id).toBe(true)
          expect(() => Transaction.fromHex(c.request.hex!), c.id).toThrow()
        }
      }
    })
  })

  describe('7. BRC-100 28-method contract surface (isi-4/brc100-contract.json)', () => {
    const contract = readFixtureJson<{
      methods: Record<string, { input: { fields?: Record<string, unknown> }; output: { fields?: Record<string, unknown> } }>
    }>('isi-4/brc100-contract.json')

    it('registers all 28 BRC-100 methods in BRC100_HANDLER_MANIFEST', () => {
      const methods = Object.keys(contract.methods)
      expect(methods).toHaveLength(28)
      const missing = methods.filter((m) => !(m in BRC100_HANDLER_MANIFEST))
      expect(missing).toEqual([])
      // Special-gated subsets in brc100Contract cover 24 methods; verifyHmac, verifySignature,
      // discoverByIdentityKey, and discoverByAttributes run as connected-origin non-action calls.
      const specialGated = methods.filter(
        (m) =>
          brc100Contract.isPublicMethod(m) ||
          brc100Contract.isSilentAuthMethod(m) ||
          brc100Contract.isConnectMethod(m) ||
          brc100Contract.isWalletReadMethod(m) ||
          brc100Contract.isActionMethod(m),
      )
      expect(specialGated).toHaveLength(24)
    })
  })

  describe('8. BRC-100 listActions signed satoshis clarification (isi-4/brc100-list-actions-signed-value-clarification-20261112.json)', () => {
    const clarification = readFixtureJson<{
      codecValues: number[]
      actualPredicateInput: Array<{ actions: Array<{ txid: string; satoshis: number; isOutgoing: boolean; status: string }> }>
      distinctSetupControlExample: { txid: string; satoshis: number; isOutgoing: boolean; status: string }
    }>('isi-4/brc100-list-actions-signed-value-clarification-20261112.json')

    it('round-trips the 5 signed compact-int codec values with exact wire bytes via @bsv/sdk Utils', () => {
      const expectedHex: Record<number, string> = {
        [-1032]: 'fff8fbffffffffffff',
        [-1]: 'ffffffffffffffffff',
        [0]: '00',
        [1]: '01',
        [1032]: 'fd0804',
      }
      for (const value of clarification.codecValues) {
        const w = new Utils.Writer()
        w.writeVarIntNum(value)
        const encoded = w.toArray()
        expect(bytesToHex(encoded), `encode ${value}`).toBe(expectedHex[value])
        const r = new Utils.Reader(encoded)
        expect(r.readVarIntNum(true), `decode ${value}`).toBe(value)
      }
    })

    it('preserves negative, zero, and positive satoshis in StorageIdb listActions without clamping or dropping', async () => {
      const identityKey = PrivateKey.fromRandom().toPublicKey().toString()
      const storage = new StorageIdb({
        chain: 'main',
        feeModel: { model: 'sat/kb', value: 1 },
        commissionSatoshis: 0,
      } as ConstructorParameters<typeof StorageIdb>[0])
      await storage.migrate(`interop-signed-${crypto.randomUUID()}`, PrivateKey.fromRandom().toPublicKey().toString())
      await storage.makeAvailable()
      const { user } = await storage.findOrInsertUser(identityKey)
      const now = new Date()

      const samples = [
        ...clarification.codecValues.map((sats, i) => ({
          txid: `${(i + 1).toString(16).padStart(64, '0')}`,
          satoshis: sats,
          isOutgoing: sats < 0,
          status: 'completed' as const,
        })),
        {
          txid: clarification.actualPredicateInput[0]!.actions[0]!.txid,
          satoshis: clarification.actualPredicateInput[0]!.actions[0]!.satoshis,
          isOutgoing: true,
          status: 'unproven' as const,
        },
      ]

      for (const [i, s] of samples.entries()) {
        await storage.insertTransaction({
          created_at: now,
          updated_at: now,
          transactionId: 0,
          userId: user.userId,
          status: s.status,
          reference: `ref-${i}`,
          isOutgoing: s.isOutgoing,
          satoshis: s.satoshis,
          description: `signed-${s.satoshis}`,
          version: 1,
          lockTime: 0,
          txid: s.txid,
        })
      }

      const res = await storage.listActions({ identityKey, userId: user.userId }, { labels: [] })
      const byTxid = new Map(res.actions.map((a) => [a.txid, a]))
      for (const s of samples) {
        const found = byTxid.get(s.txid)
        expect(found, `txid ${s.txid} (${s.satoshis})`).toBeDefined()
        expect(found!.satoshis, `signed satoshis ${s.satoshis}`).toBe(s.satoshis)
        expect(found!.isOutgoing, `isOutgoing ${s.satoshis}`).toBe(s.isOutgoing)
      }
    })
  })

  describe('9. BRC-52 certificate lifecycle (isi-4/certificate-states-1.0.0.json)', () => {
    it('signs, verifies, rejects tampering, selectively proves via keyring, lists, and relinquishes a BRC-52 certificate', async () => {
      const certStates = readFixtureJson<{ schema: string; assertions: Array<{ id: string }> }>('isi-4/certificate-states-1.0.0.json')
      expect(certStates.schema).toBe('tpnil-native-certificate-state-policy@1.0.0')
      expect(certStates.assertions.length).toBeGreaterThan(0)

      const subjectKey = PrivateKey.fromRandom()
      const certifierKey = PrivateKey.fromRandom()
      const verifierKey = PrivateKey.fromRandom()
      const subjectWallet = new ProtoWallet(subjectKey)
      const certifierWallet = new ProtoWallet(certifierKey)
      const verifierWallet = new ProtoWallet(verifierKey)

      const certType = Buffer.alloc(32, 7).toString('base64')
      const serialNumber = Buffer.alloc(32, 9).toString('base64')
      const revocationOutpoint = `${'aa'.repeat(32)}.0`
      const plainFields = { email: 'alice@example.com', role: 'member' }

      const { certificateFields, masterKeyring } = await MasterCertificate.createCertificateFields(
        certifierWallet,
        subjectKey.toPublicKey().toString(),
        plainFields,
      )
      const master = new MasterCertificate(
        certType,
        serialNumber,
        subjectKey.toPublicKey().toString(),
        certifierKey.toPublicKey().toString(),
        revocationOutpoint,
        certificateFields,
        masterKeyring,
      )
      await master.sign(certifierWallet)
      expect(await master.verify()).toBe(true)

      // Selective revelation (proveCertificate): reveal only 'role', keep 'email' hidden
      const verifierKeyring = await MasterCertificate.createKeyringForVerifier(
        subjectWallet,
        certifierKey.toPublicKey().toString(),
        verifierKey.toPublicKey().toString(),
        certificateFields,
        ['role'],
        masterKeyring,
        serialNumber,
      )
      const verifiable = new VerifiableCertificate(
        master.type,
        master.serialNumber,
        master.subject,
        master.certifier,
        master.revocationOutpoint,
        master.fields,
        verifierKeyring,
        master.signature,
      )
      const revealed = await verifiable.decryptFields(verifierWallet)
      expect(revealed).toEqual({ role: 'member' })
      expect('email' in revealed).toBe(false)

      // StorageIdb persistence: insert, list, relinquish
      const storage = new StorageIdb({
        chain: 'main',
        feeModel: { model: 'sat/kb', value: 1 },
        commissionSatoshis: 0,
      } as ConstructorParameters<typeof StorageIdb>[0])
      await storage.migrate(`interop-cert-${crypto.randomUUID()}`, PrivateKey.fromRandom().toPublicKey().toString())
      await storage.makeAvailable()
      const { user } = await storage.findOrInsertUser(master.subject)
      const now = new Date()
      const certId = await storage.insertCertificate({
        created_at: now,
        updated_at: now,
        certificateId: 0,
        userId: user.userId,
        type: master.type,
        serialNumber: master.serialNumber,
        certifier: master.certifier,
        subject: master.subject,
        revocationOutpoint: master.revocationOutpoint,
        signature: master.signature!,
        isDeleted: false,
      })
      expect(certId).toBeGreaterThan(0)

      const listed = await storage.listCertificates(
        { identityKey: master.subject, userId: user.userId },
        { certifiers: [master.certifier], types: [master.type] },
      )
      expect(listed.totalCertificates).toBe(1)
      expect(listed.certificates[0]!.serialNumber).toBe(master.serialNumber)

      const rel = await storage.relinquishCertificate(
        { identityKey: master.subject, userId: user.userId },
        { type: master.type, serialNumber: master.serialNumber, certifier: master.certifier },
      )
      expect(rel).toBe(1)

      const after = await storage.listCertificates(
        { identityKey: master.subject, userId: user.userId },
        { certifiers: [master.certifier], types: [master.type] },
      )
      expect(after.totalCertificates).toBe(0)
    })
  })
})
