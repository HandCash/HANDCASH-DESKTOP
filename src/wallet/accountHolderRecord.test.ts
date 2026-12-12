import { PrivateKey } from '@bsv/sdk'
import { beforeEach, describe, expect, it, vi } from 'vitest'

const fetchMock = vi.fn()

vi.mock('./identityRequestAuth', () => ({
  signedIdentityFetch: (...args: unknown[]) => fetchMock(...args),
}))
vi.mock('./historyBackupPrefs', () => ({
  resolveHistoryBackupBaseUrl: () => 'https://backup.example',
}))

import { signHolderRecord } from './accountHolding'
import { readHolderRecord, writeHolderRecord } from './accountHolderRecord'

const ROOT = '1ad0895dd317163f0e83499c30bc593dbcc54cad96a5f57b065ce9f700513250'
const OTHER_ROOT = '2bd0895dd317163f0e83499c30bc593dbcc54cad96a5f57b065ce9f700513251'
const account = { rootKeyHex: ROOT, identityKey: PrivateKey.fromHex(ROOT).toPublicKey().toString() }
const otherAccount = { rootKeyHex: OTHER_ROOT, identityKey: PrivateKey.fromHex(OTHER_ROOT).toPublicKey().toString() }
const fields = { deviceId: 'device-me-secret-id', state: 'held' as const, seq: 3 }

describe('writeHolderRecord preconditions & sealed privacy', () => {
  beforeEach(() => fetchMock.mockReset())

  it('never sends a replace without a version to match (no blind overwrite)', async () => {
    const out = await writeHolderRecord(account, fields, { create: false, etag: null })
    expect(out.kind).toBe('unreachable')
    expect(fetchMock).not.toHaveBeenCalled()
  })

  it('sends If-Match for a replace and If-None-Match for a create', async () => {
    fetchMock.mockResolvedValue(new Response('{}', { status: 200 }))
    await writeHolderRecord(account, fields, { create: false, etag: '"e1"' })
    await writeHolderRecord(account, fields, { create: true })
    const [, , , replace] = fetchMock.mock.calls[0]
    const [, , , create] = fetchMock.mock.calls[1]
    expect(replace.headers['If-Match']).toBe('"e1"')
    expect(replace.headers['If-None-Match']).toBeUndefined()
    expect(create.headers['If-None-Match']).toBe('*')
    expect(create.headers['If-Match']).toBeUndefined()
  })

  it('reports a failed precondition as a conflict', async () => {
    fetchMock.mockResolvedValue(new Response('', { status: 412 }))
    expect((await writeHolderRecord(account, fields, { create: false, etag: '"e1"' })).kind).toBe('conflict')
  })

  it('seals holder.json as v2 ciphertext with no cleartext deviceId and round-trips through readHolderRecord', async () => {
    fetchMock.mockResolvedValueOnce(new Response('{}', { status: 200 }))
    const written = await writeHolderRecord(account, fields, { create: true })
    expect(written.kind).toBe('written')

    const wireBody = String(fetchMock.mock.calls[0][3].body)
    expect(wireBody).not.toContain(fields.deviceId)
    expect(wireBody).not.toContain('"held"')
    const parsedWire = JSON.parse(wireBody) as Record<string, unknown>
    expect(parsedWire.v).toBe(2)
    expect(parsedWire.deviceId).toBeUndefined()
    expect(typeof parsedWire.iv).toBe('string')
    expect(typeof parsedWire.ciphertext).toBe('string')

    // Same account decrypts the exact HolderRecord (preserving deviceId for vaultLink/accountMove).
    fetchMock.mockResolvedValueOnce(new Response(wireBody, { status: 200, headers: { ETag: '"e2"' } }))
    const read = await readHolderRecord(account)
    expect(read.kind).toBe('record')
    if (read.kind === 'record') {
      expect(read.record.deviceId).toBe(fields.deviceId)
      expect(read.record.state).toBe('held')
      expect(read.record.seq).toBe(3)
      expect(read.etag).toBe('"e2"')
    }

    // Different account on the same device gets an unlinkable ciphertext and cannot open the first.
    fetchMock.mockResolvedValueOnce(new Response('{}', { status: 200 }))
    await writeHolderRecord(otherAccount, fields, { create: true })
    const otherWireBody = String(fetchMock.mock.calls[2][3].body)
    expect(otherWireBody).not.toContain(fields.deviceId)
    expect(JSON.parse(otherWireBody).ciphertext).not.toBe(parsedWire.ciphertext)

    fetchMock.mockResolvedValueOnce(new Response(wireBody, { status: 200 }))
    expect((await readHolderRecord(otherAccount)).kind).toBe('unreachable')
  })

  it('still accepts legacy v1 plaintext holder.json records for rolling upgrades', async () => {
    const legacy = signHolderRecord(ROOT, fields)
    fetchMock.mockResolvedValueOnce(new Response(JSON.stringify(legacy), { status: 200, headers: { ETag: '"e0"' } }))
    const read = await readHolderRecord(account)
    expect(read.kind).toBe('record')
    if (read.kind === 'record') {
      expect(read.record).toEqual(legacy)
    }
  })
})
