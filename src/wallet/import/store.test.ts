import { beforeEach, describe, expect, it, vi } from 'vitest'

const disk = new Map<string, string>()
let rootKeyHex = '11'.repeat(32)

vi.mock('../durableStorage', () => ({
  durableGetItem: (k: string) => disk.get(k) ?? null,
  durableSetItem: (k: string, v: string) => { disk.set(k, v); return true },
  durableRemoveItem: (k: string) => void disk.delete(k),
}))
vi.mock('../walletRuntime', () => ({
  getWalletRuntime: () => ({
    instance: { identityKey: 'vitest-primary-identity', accountIndex: 0, chain: 'main', rootKeyHex },
  }),
}))

import {
  addImportedSource,
  loadImportedSources,
  removeImportedSource,
  updateImportedSource,
} from './store'

const PHRASE = 'abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about'

describe('imported source store', () => {
  beforeEach(() => {
    disk.clear()
    rootKeyHex = '11'.repeat(32)
  })

  it('never writes a secret in the clear', async () => {
    await addImportedSource({ kind: 'phrase', mnemonic: PHRASE, passphrase: '' })
    const sourcesEntry = [...disk.entries()].find(([k]) => k.startsWith('handcash.import.sources.v1'))
    expect(sourcesEntry).toBeDefined()
    const raw = sourcesEntry![1]
    expect(raw).not.toContain('abandon')
    expect(JSON.parse(raw)).toMatchObject({ v: 2 })
    expect(JSON.parse(raw).sources).toHaveLength(1)
  })

  it('still opens legacy v1 whole-list sealed records', async () => {
    // Simulate a legacy v1 sealed record written before per-source v2.
    const ikm = await crypto.subtle.importKey('raw', Uint8Array.from(Buffer.from(rootKeyHex, 'hex')), 'HKDF', false, ['deriveKey'])
    const key = await crypto.subtle.deriveKey(
      { name: 'HKDF', hash: 'SHA-256', salt: new TextEncoder().encode('handcash.import.sources.v1'), info: new TextEncoder().encode('main:vitest-primary-identity') },
      ikm,
      { name: 'AES-GCM', length: 256 },
      false,
      ['encrypt', 'decrypt'],
    )
    const iv = crypto.getRandomValues(new Uint8Array(12))
    const legacyItem = { id: 'leg-1', kind: 'phrase', label: 'Legacy', createdAt: 1000, fingerprint: 'fp', secret: { kind: 'phrase', mnemonic: PHRASE, passphrase: '' }, handle: null, scan: null, lastSweep: null }
    const ct = await crypto.subtle.encrypt({ name: 'AES-GCM', iv }, key, new TextEncoder().encode(JSON.stringify([legacyItem])))
    const b64 = (u: Uint8Array) => Buffer.from(u).toString('base64')
    disk.set('handcash.import.sources.v1', JSON.stringify({ v: 1, iv: b64(iv), ct: b64(new Uint8Array(ct)) }))
    const loaded = await loadImportedSources()
    expect(loaded).toHaveLength(1)
    expect(loaded[0]).toMatchObject({ id: 'leg-1', label: 'Legacy', secret: { mnemonic: PHRASE } })
  })

  it('round-trips, de-duplicates, updates and removes', async () => {
    const first = await addImportedSource({ kind: 'twetch', mnemonic: PHRASE, passphrase: '' }, 'My Twetch')
    expect(first.existing).toBe(false)
    const again = await addImportedSource({ kind: 'twetch', mnemonic: PHRASE, passphrase: '' })
    expect(again).toEqual({ source: first.source, existing: true })
    await updateImportedSource(first.source.id, { label: 'Renamed' })
    const list = await loadImportedSources()
    expect(list).toHaveLength(1)
    expect(list[0]).toMatchObject({ label: 'Renamed', kind: 'twetch', secret: { mnemonic: PHRASE } })
    await removeImportedSource(first.source.id)
    expect(await loadImportedSources()).toEqual([])
    expect([...disk.keys()].some((k) => k.startsWith('handcash.import.sources.v1'))).toBe(false)
    const tombKey = [...disk.keys()].find((k) => k.startsWith('handcash.accountMeta.tombstones.v1'))
    expect(tombKey).toBeDefined()
    expect(JSON.parse(disk.get(tombKey!)!).importedSources[first.source.id]).toBeGreaterThan(0)
  })

  it('a refusing authorize check writes nothing and reports no existing match', async () => {
    const refuse = () => { throw new Error('revoked') }
    await expect(addImportedSource({ kind: 'phrase', mnemonic: PHRASE, passphrase: '' }, undefined, undefined, undefined, refuse)).rejects.toThrow('revoked')
    expect(disk.size).toBe(0)
    await addImportedSource({ kind: 'phrase', mnemonic: PHRASE, passphrase: '' })
    const before = [...disk.values()]
    await expect(addImportedSource({ kind: 'phrase', mnemonic: PHRASE, passphrase: '' }, undefined, undefined, undefined, refuse)).rejects.toThrow('revoked')
    expect([...disk.values()]).toEqual(before)
  })

  it('opens only under the wallet key that sealed it', async () => {
    await addImportedSource({ kind: 'phrase', mnemonic: PHRASE, passphrase: '' })
    rootKeyHex = '22'.repeat(32)
    await expect(loadImportedSources()).rejects.toThrow()
  })
})
