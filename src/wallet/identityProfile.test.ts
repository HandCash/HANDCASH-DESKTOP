import { Beef, Hash, PrivateKey, ProtoWallet, PushDrop, StorageUtils, Transaction, Utils } from '@bsv/sdk'
import { describe, expect, it } from 'vitest'
import {
  IDENTITY_PROFILE_CERT_TYPE,
  identityKeyPackage,
  parseIdentityKeyPackage,
  profileFromPackage,
  resolveIdentityProfilePhoto,
  signIdentityProfile,
  sniffIdentityImageContentType,
  verifyIdentityProfile,
} from './identityProfile'
import { rememberIdentityKeyPackage } from './issuerIdentities'
import { IDENTITY_IMAGE_MAX_BYTES } from './issuerIdentity'
import { resetIdentityProfilesForTests } from './identityProfiles'

const master = PrivateKey.fromHex('11'.repeat(32))
const identityKey = master.toPublicKey().toString().toLowerCase()
const png = { contentType: 'image/png', bytes: Uint8Array.from([137, 80, 78, 71, 1, 2, 3, 4]) }

describe('identity profile (BRC-248 §2 self-published certificate)', () => {
  it('signs a profile the identity key certifies about itself, readable by anyone', async () => {
    const { record, profile } = await signIdentityProfile({
      master,
      fields: { name: 'Brandon', description: 'Builds wallets' },
      image: png,
      issuedAt: '2026-10-14T12:00:00.000Z',
    })
    expect(record.certificate.type).toBe(IDENTITY_PROFILE_CERT_TYPE)
    expect(record.certificate.subject).toBe(identityKey)
    expect(record.certificate.certifier).toBe(identityKey)
    expect(StorageUtils.isValidURL(record.image!.url)).toBe(true)
    expect(profile).toMatchObject({ identityKey, name: 'Brandon', description: 'Builds wallets' })
    expect(Array.from(profile.image!.bytes)).toEqual(Array.from(png.bytes))
  })

  it('round-trips through a v2 package', async () => {
    const { record } = await signIdentityProfile({
      master,
      fields: { name: 'Brandon', description: '' },
      image: png,
      issuedAt: '2026-10-14T12:00:00.000Z',
    })
    const pkg = parseIdentityKeyPackage(JSON.parse(JSON.stringify(identityKeyPackage(identityKey, { profile: record }))))
    const found = await profileFromPackage(pkg!)
    expect(found?.profile.name).toBe('Brandon')
    expect(found?.profile.image).toBeDefined()
  })

  it('refuses a profile another key certified, a swapped image and a forged field', async () => {
    const { record } = await signIdentityProfile({
      master,
      fields: { name: 'Brandon', description: '' },
      image: png,
      issuedAt: '2026-10-14T12:00:00.000Z',
    })
    const other = PrivateKey.fromHex('22'.repeat(32)).toPublicKey().toString().toLowerCase()
    expect(await verifyIdentityProfile(other, record.certificate, [record.image!])).toBeNull()
    const swapped = { ...record.image!, bytesB64: Buffer.from([9, 9, 9]).toString('base64') }
    expect(await verifyIdentityProfile(identityKey, record.certificate, [swapped])).toBeNull()
    expect(await verifyIdentityProfile(identityKey, record.certificate, [])).toBeNull()
    const forged = { ...record.certificate, fields: { ...record.certificate.fields, name: record.certificate.fields.issuedAt! } }
    expect(await verifyIdentityProfile(identityKey, forged, [record.image!])).toBeNull()
  })

  it('keeps the newest of two profiles in one package', async () => {
    const older = await signIdentityProfile({ master, fields: { name: 'Old', description: '' }, issuedAt: '2026-10-01T00:00:00.000Z' })
    const newer = await signIdentityProfile({ master, fields: { name: 'New', description: '' }, issuedAt: '2026-10-02T00:00:00.000Z' })
    const found = await profileFromPackage({
      v: 2,
      identityKey,
      certificates: [newer.record.certificate, older.record.certificate],
    })
    expect(found?.profile.name).toBe('New')
  })

  it('refuses an email address as a name and a profile dated in the future', async () => {
    await expect(
      signIdentityProfile({ master, fields: { name: 'me@example.com', description: '' }, issuedAt: '2026-10-14T12:00:00.000Z' }),
    ).rejects.toThrow()
    const { record } = await signIdentityProfile({
      master,
      fields: { name: 'Later', description: '' },
      issuedAt: '2026-10-14T12:00:00.000Z',
    })
    expect(
      await verifyIdentityProfile(identityKey, record.certificate, [], { now: Date.parse('2026-10-14T11:00:00.000Z') }),
    ).toBeNull()
  })

  it('resolves out-of-band profilePhoto from ls_uhrp (BRC-CLOUD) and verifies SHA-256 byte-for-byte', async () => {
    const realPng = {
      contentType: 'image/png',
      bytes: Uint8Array.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3, 4]),
    }
    expect(sniffIdentityImageContentType(realPng.bytes)).toBe('image/png')
    const { record } = await signIdentityProfile({
      master,
      fields: { name: 'Brandon', description: 'UHRP photo' },
      image: realPng,
      issuedAt: '2026-10-14T12:00:00.000Z',
    })
    const photoUrl = record.image!.url
    const hostKey = PrivateKey.fromHex('44'.repeat(32))
    const nowMs = Date.parse('2026-10-14T12:05:00.000Z')
    const makeAd = async (url: string) => {
      const wallet = new ProtoWallet(hostKey)
      const lockingScript = await new PushDrop(wallet).lock(
        [
          hostKey.toPublicKey().toDER() as number[],
          Hash.sha256(Array.from(realPng.bytes)),
          Utils.toArray(url, 'utf8'),
          new Utils.Writer().writeVarIntNum(Math.floor(nowMs / 1000) + 3600).toArray(),
          new Utils.Writer().writeVarIntNum(realPng.bytes.byteLength).toArray(),
        ],
        [2, 'uhrp advertisement'],
        '1',
        'anyone',
        true,
        true,
        'before',
      )
      const tx = new Transaction()
      tx.addOutput({ satoshis: 1, lockingScript })
      const beef = new Beef()
      beef.mergeTransaction(tx)
      return { beef: beef.toBinary(), outputIndex: 0, txid: tx.id('hex') }
    }
    const corruptAd = await makeAd('https://corrupt.example/photo')
    const goodAd = await makeAd('https://brc-cloud-storage.example/photo')

    const mockFetch: typeof fetch = async (input) => {
      const url = String(input)
      if (url === 'https://brc-cloud.example/lookup') {
        return new Response(JSON.stringify({ type: 'output-list', outputs: [corruptAd, goodAd] }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }
      if (url === 'https://corrupt.example/photo') {
        return new Response(Uint8Array.from([0x89, 0x50, 0x4e, 0x47, 9, 9, 9, 9]), {
          status: 200,
          headers: { 'Content-Type': 'image/png' },
        })
      }
      if (url === 'https://brc-cloud-storage.example/photo') {
        // Generic octet-stream verifies magic-byte sniffing for PNG
        return new Response(realPng.bytes, {
          status: 200,
          headers: { 'Content-Type': 'application/octet-stream' },
        })
      }
      return new Response('not found', { status: 404 })
    }

    const uhrpOpts = {
      lookupHosts: ['https://brc-cloud.example'],
      fetchImpl: mockFetch,
      nowMs,
    }
    const verified = await verifyIdentityProfile(identityKey, record.certificate, [], {
      now: nowMs,
      resolveUhrpPhoto: uhrpOpts,
    })
    expect(verified).not.toBeNull()
    expect(verified?.record.image?.url).toBe(photoUrl)
    expect(verified?.profile.image?.contentType).toBe('image/png')
    expect(Array.from(verified!.profile.image!.bytes)).toEqual(Array.from(realPng.bytes))

    // End-to-end through a v2 package without inline images + rememberIdentityKeyPackage
    resetIdentityProfilesForTests()
    const pkgWithoutInlinePhoto = {
      v: 2 as const,
      identityKey,
      certificates: [record.certificate],
    }
    const kept = await rememberIdentityKeyPackage('main', pkgWithoutInlinePhoto, null, {
      resolveUhrpPhoto: uhrpOpts,
    })
    expect(kept?.profile?.name).toBe('Brandon')
    expect(Array.from(kept!.profile!.image!.bytes)).toEqual(Array.from(realPng.bytes))
  })

  it('rejects corrupted, oversized, disallowed-MIME, timed-out, or inline-tampered profile photos', async () => {
    const { record } = await signIdentityProfile({
      master,
      fields: { name: 'Brandon', description: '' },
      image: png,
      issuedAt: '2026-10-14T12:00:00.000Z',
    })
    const photoUrl = record.image!.url

    // Tampered inline image must fail immediately without calling UHRP fetch
    let fetchCalled = false
    const swapped = { ...record.image!, bytesB64: Buffer.from([9, 9, 9]).toString('base64') }
    expect(
      await verifyIdentityProfile(identityKey, record.certificate, [swapped], {
        resolveUhrpPhoto: {
          lookupHosts: ['https://brc-cloud.example'],
          fetchImpl: async () => {
            fetchCalled = true
            return new Response(png.bytes, { status: 200, headers: { 'Content-Type': 'image/png' } })
          },
        },
      }),
    ).toBeNull()
    expect(fetchCalled).toBe(false)

    // Disallowed MIME (text/html) rejected even if lookup returns host
    const htmlFetch: typeof fetch = async (input) => {
      if (String(input).endsWith('/lookup')) {
        return new Response(
          JSON.stringify({ type: 'freeform', result: { urls: ['https://cdn.example/avatar'] } }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        )
      }
      return new Response(png.bytes, { status: 200, headers: { 'Content-Type': 'text/html' } })
    }
    expect(
      await resolveIdentityProfilePhoto(photoUrl, {
        lookupHosts: ['https://brc-cloud.example'],
        fetchImpl: htmlFetch,
      }),
    ).toBeNull()

    // Oversized response (> IDENTITY_IMAGE_MAX_BYTES) rejected
    const bigFetch: typeof fetch = async (input) => {
      if (String(input).endsWith('/lookup')) {
        return new Response(
          JSON.stringify({ type: 'freeform', result: { urls: ['https://cdn.example/big'] } }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        )
      }
      return new Response(new Uint8Array(IDENTITY_IMAGE_MAX_BYTES + 10), {
        status: 200,
        headers: { 'Content-Type': 'image/png' },
      })
    }
    expect(
      await resolveIdentityProfilePhoto(photoUrl, {
        lookupHosts: ['https://brc-cloud.example'],
        fetchImpl: bigFetch,
      }),
    ).toBeNull()

    // Timeout rejected
    const slowFetch: typeof fetch = async () => await new Promise<Response>(() => {})
    expect(
      await resolveIdentityProfilePhoto(photoUrl, {
        lookupHosts: ['https://brc-cloud.example'],
        lookupTimeoutMs: 30,
        totalTimeoutMs: 50,
        fetchImpl: slowFetch,
      }),
    ).toBeNull()
  })
})
