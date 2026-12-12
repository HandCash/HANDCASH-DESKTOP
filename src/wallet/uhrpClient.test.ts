import {
  Beef,
  Hash,
  PrivateKey,
  ProtoWallet,
  PushDrop,
  StorageUtils,
  Transaction,
  Utils,
} from '@bsv/sdk'
import { afterEach, describe, expect, it } from 'vitest'
import { setNetworkDisabled } from './networkPrefs'
import {
  downloadDirectFallbackUrls,
  downloadUhrp,
  isSafePublicHttpsUrl,
  isUhrpUrl,
  normalizeUhrpUrl,
  resolveUhrpHosts,
  sha256HexOfBytes,
  uhrpExpectedSha256Hex,
  uhrpUrlFromSha256Hex,
  verifyBytesAgainstSha256,
  verifyBytesAgainstUhrpUrl,
} from './uhrpClient'

const HOST_KEY = PrivateKey.fromHex('33'.repeat(32))
const NOW_MS = Date.parse('2026-12-12T12:00:00.000Z')
const NOW_SEC = Math.floor(NOW_MS / 1000)

async function makeSignedUhrpAdOutput(args: {
  bytes: Uint8Array
  url: string
  expiryTime?: number
  fileSize?: number
  hashOverride?: number[]
  tamperSignature?: boolean
  hostKey?: PrivateKey
}): Promise<{ beef: number[]; outputIndex: number; txid: string }> {
  const key = args.hostKey ?? HOST_KEY
  const wallet = new ProtoWallet(key)
  const pubBytes = key.toPublicKey().toDER() as number[]
  const hash = args.hashOverride ?? Hash.sha256(Array.from(args.bytes))
  const urlBytes = Utils.toArray(args.url, 'utf8')
  const expiryBytes = new Utils.Writer().writeVarIntNum(args.expiryTime ?? NOW_SEC + 3600).toArray()
  const sizeBytes = new Utils.Writer().writeVarIntNum(args.fileSize ?? args.bytes.byteLength).toArray()
  const fields = [pubBytes, hash, urlBytes, expiryBytes, sizeBytes]
  const lockingScript = await new PushDrop(wallet).lock(
    fields,
    [2, 'uhrp advertisement'],
    '1',
    'anyone',
    true,
    true,
    'before',
  )
  if (args.tamperSignature) {
    // Flip a byte inside the last pushed signature chunk
    const chunks = lockingScript.chunks
    for (let i = chunks.length - 1; i >= 0; i--) {
      const data = chunks[i]?.data
      if (data && data.length >= 60) {
        data[data.length - 2] = data[data.length - 2]! ^ 0xff
        break
      }
    }
  }
  const tx = new Transaction()
  tx.addOutput({ satoshis: 1, lockingScript })
  const beef = new Beef()
  beef.mergeTransaction(tx)
  return { beef: beef.toBinary(), outputIndex: 0, txid: tx.id('hex') }
}

function streamResponse(
  chunks: Uint8Array[],
  init?: { status?: number; headers?: Record<string, string> },
): Response {
  let idx = 0
  const stream = new ReadableStream<Uint8Array>({
    pull(controller) {
      if (idx >= chunks.length) {
        controller.close()
        return
      }
      controller.enqueue(chunks[idx++]!)
    },
  })
  return new Response(stream, {
    status: init?.status ?? 200,
    headers: init?.headers,
  })
}

afterEach(() => {
  setNetworkDisabled(false)
})

describe('uhrpClient (BRC-26 resolution & SHA-256 verification)', () => {
  it('validates UHRP URLs, derives URL from SHA-256 hex, and verifies bytes', () => {
    const payload = new TextEncoder().encode('hello brc-26 uhrp')
    const sha = sha256HexOfBytes(payload)
    const url = uhrpUrlFromSha256Hex(sha)!
    expect(isUhrpUrl(url)).toBe(true)
    expect(isUhrpUrl(`uhrp://${url}`)).toBe(true)
    expect(normalizeUhrpUrl(`uhrp://${url}`)).toBe(url)
    expect(uhrpExpectedSha256Hex(`uhrp://${url}`)).toBe(sha)
    expect(verifyBytesAgainstSha256(payload, sha)).toBe(true)
    expect(verifyBytesAgainstUhrpUrl(payload, url)).toBe(true)

    const tampered = Uint8Array.from(payload)
    tampered[0] ^= 1
    expect(verifyBytesAgainstSha256(tampered, sha)).toBe(false)
    expect(verifyBytesAgainstUhrpUrl(tampered, url)).toBe(false)
    expect(isUhrpUrl('https://example.com/file.png')).toBe(false)
    expect(uhrpUrlFromSha256Hex('not-hex')).toBeNull()
  })

  it('rejects non-HTTPS, credentialed, loopback, and private-IP URLs', () => {
    expect(isSafePublicHttpsUrl('https://cdn.example.org/file.bin')).toBe(true)
    expect(isSafePublicHttpsUrl('http://cdn.example.org/file.bin')).toBe(false)
    expect(isSafePublicHttpsUrl('https://user:pass@cdn.example.org/file.bin')).toBe(false)
    expect(isSafePublicHttpsUrl('https://cdn.example.org/file.bin#frag')).toBe(false)
    expect(isSafePublicHttpsUrl('https://localhost/file.bin')).toBe(false)
    expect(isSafePublicHttpsUrl('https://127.0.0.1/file.bin')).toBe(false)
    expect(isSafePublicHttpsUrl('https://10.0.0.1/file.bin')).toBe(false)
    expect(isSafePublicHttpsUrl('https://169.254.169.254/latest/meta-data')).toBe(false)
    expect(isSafePublicHttpsUrl('https://192.168.1.5/file.bin')).toBe(false)
    expect(isSafePublicHttpsUrl('https://[::1]/file.bin')).toBe(false)
    expect(isSafePublicHttpsUrl('https://[::ffff:127.0.0.1]/file.bin')).toBe(false)
  })

  it('queries ls_uhrp across lookup hosts and filters invalid, expired, wrong-hash, and oversized ads', async () => {
    const payload = new TextEncoder().encode('verified uhrp payload')
    const uhrpUrl = StorageUtils.getURLForFile(payload)
    const validAd = await makeSignedUhrpAdOutput({
      bytes: payload,
      url: 'https://good-host.example/blob',
    })
    const expiredAd = await makeSignedUhrpAdOutput({
      bytes: payload,
      url: 'https://expired-host.example/blob',
      expiryTime: NOW_SEC - 10,
    })
    const wrongHashAd = await makeSignedUhrpAdOutput({
      bytes: payload,
      url: 'https://wronghash-host.example/blob',
      hashOverride: new Array(32).fill(0xaa),
    })
    const oversizedAd = await makeSignedUhrpAdOutput({
      bytes: payload,
      url: 'https://oversized-host.example/blob',
      fileSize: 999_999,
    })
    const tamperedSigAd = await makeSignedUhrpAdOutput({
      bytes: payload,
      url: 'https://tampered-host.example/blob',
      tamperSignature: true,
    })

    const seenLookupUrls: string[] = []
    const mockFetch: typeof fetch = async (input, init) => {
      const url = String(input)
      seenLookupUrls.push(url)
      const body = JSON.parse(String(init?.body ?? '{}'))
      expect(body.service).toBe('ls_uhrp')
      expect(body.query.uhrpUrl).toBe(uhrpUrl)
      if (url.startsWith('https://brc-cloud.example')) {
        return new Response('unavailable', { status: 503 })
      }
      return new Response(
        JSON.stringify({
          type: 'output-list',
          outputs: [
            expiredAd,
            wrongHashAd,
            oversizedAd,
            tamperedSigAd,
            { beef: [1, 2, 3], outputIndex: 0 },
            validAd,
          ],
        }),
        { status: 200, headers: { 'Content-Type': 'application/json' } },
      )
    }

    const resolved = await resolveUhrpHosts(uhrpUrl, {
      maxBytes: 1024,
      lookupHosts: ['https://brc-cloud.example', 'https://overlay.example'],
      fetchImpl: mockFetch,
      nowMs: NOW_MS,
    })
    expect(seenLookupUrls).toEqual([
      'https://brc-cloud.example/lookup',
      'https://overlay.example/lookup',
    ])
    expect(resolved.ok).toBe(true)
    expect(resolved.hosts.map((h) => h.url)).toEqual(['https://good-host.example/blob'])
    expect(resolved.hosts[0]?.source).toBe('uhrp-output-list')
  })

  it('falls back across multiple UHRP hosts when earlier hosts fail HTTP or return corrupted bytes', async () => {
    const payload = new TextEncoder().encode('exact content bytes')
    const uhrpUrl = StorageUtils.getURLForFile(payload)
    const ad1 = await makeSignedUhrpAdOutput({ bytes: payload, url: 'https://host1.example/a' })
    const ad2 = await makeSignedUhrpAdOutput({ bytes: payload, url: 'https://host2.example/b' })
    const ad3 = await makeSignedUhrpAdOutput({ bytes: payload, url: 'https://host3.example/c' })

    const mockFetch: typeof fetch = async (input) => {
      const url = String(input)
      if (url === 'https://brc-cloud.example/lookup') {
        return new Response(JSON.stringify({ type: 'output-list', outputs: [ad1, ad2, ad3] }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }
      if (url === 'https://host1.example/a') {
        return new Response('server error', { status: 500 })
      }
      if (url === 'https://host2.example/b') {
        return new Response(new TextEncoder().encode('CORRUPTED BYTES!!'), {
          status: 200,
          headers: { 'Content-Type': 'application/octet-stream' },
        })
      }
      if (url === 'https://host3.example/c') {
        return new Response(payload, {
          status: 200,
          headers: { 'Content-Type': 'application/octet-stream' },
        })
      }
      return new Response('not found', { status: 404 })
    }

    const res = await downloadUhrp(uhrpUrl, {
      maxBytes: 1024,
      lookupHosts: ['https://brc-cloud.example'],
      fetchImpl: mockFetch,
      nowMs: NOW_MS,
    })
    expect(res.ok).toBe(true)
    if (!res.ok) throw new Error('expected ok')
    expect(Array.from(res.bytes)).toEqual(Array.from(payload))
    expect(res.sourceUrl).toBe('https://host3.example/c')
    expect(res.attempts.map((a) => ({ url: a.url, reason: a.reason }))).toEqual([
      { url: 'https://host1.example/a', reason: 'http' },
      { url: 'https://host2.example/b', reason: 'integrity' },
    ])
  })

  it('enforces size limits for both declared Content-Length and unbounded streaming bodies', async () => {
    const payload = new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8])
    const uhrpUrl = StorageUtils.getURLForFile(payload)
    const ad1 = await makeSignedUhrpAdOutput({ bytes: payload, url: 'https://declared.example/big' })
    const ad2 = await makeSignedUhrpAdOutput({ bytes: payload, url: 'https://streamed.example/big' })

    const mockFetch: typeof fetch = async (input) => {
      const url = String(input)
      if (url === 'https://brc-cloud.example/lookup') {
        return new Response(JSON.stringify({ type: 'output-list', outputs: [ad1, ad2] }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }
      if (url === 'https://declared.example/big') {
        return new Response(new Uint8Array(64), {
          status: 200,
          headers: { 'Content-Length': '64' },
        })
      }
      // Stream without Content-Length that exceeds maxBytes (16)
      return streamResponse([new Uint8Array(10), new Uint8Array(10), new Uint8Array(10)])
    }

    const res = await downloadUhrp(uhrpUrl, {
      maxBytes: 16,
      lookupHosts: ['https://brc-cloud.example'],
      fetchImpl: mockFetch,
      nowMs: NOW_MS,
    })
    expect(res.ok).toBe(false)
    if (res.ok) throw new Error('expected failure')
    expect(res.reason).toBe('size')
    expect(res.attempts.map((a) => a.reason)).toEqual(['size', 'size'])
  })

  it('enforces per-host timeouts and falls back to the next host even if fetch ignores AbortSignal', async () => {
    const payload = new TextEncoder().encode('fast mirror bytes')
    const uhrpUrl = StorageUtils.getURLForFile(payload)
    const slowAd = await makeSignedUhrpAdOutput({ bytes: payload, url: 'https://slow.example/blob' })
    const fastAd = await makeSignedUhrpAdOutput({ bytes: payload, url: 'https://fast.example/blob' })

    const mockFetch: typeof fetch = async (input) => {
      const url = String(input)
      if (url === 'https://brc-cloud.example/lookup') {
        return new Response(JSON.stringify({ type: 'output-list', outputs: [slowAd, fastAd] }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }
      if (url === 'https://slow.example/blob') {
        // Never resolves and ignores AbortSignal
        return await new Promise<Response>(() => {})
      }
      return new Response(payload, { status: 200 })
    }

    const res = await downloadUhrp(uhrpUrl, {
      maxBytes: 1024,
      hostTimeoutMs: 40,
      totalTimeoutMs: 2_000,
      lookupHosts: ['https://brc-cloud.example'],
      fetchImpl: mockFetch,
      nowMs: NOW_MS,
    })
    expect(res.ok).toBe(true)
    if (!res.ok) throw new Error('expected ok')
    expect(res.sourceUrl).toBe('https://fast.example/blob')
    expect(res.attempts).toEqual([
      expect.objectContaining({ url: 'https://slow.example/blob', reason: 'timeout' }),
    ])
  })

  it('rejects corrupted bytes when all hosts tamper and blocks egress when network is disabled', async () => {
    const payload = new TextEncoder().encode('integrity-checked')
    const uhrpUrl = StorageUtils.getURLForFile(payload)
    const ad = await makeSignedUhrpAdOutput({ bytes: payload, url: 'https://bad.example/blob' })
    let fetchCount = 0
    const mockFetch: typeof fetch = async (input) => {
      fetchCount++
      const url = String(input)
      if (url.endsWith('/lookup')) {
        return new Response(JSON.stringify({ type: 'output-list', outputs: [ad] }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      }
      return new Response(new TextEncoder().encode('wrong bytes'), { status: 200 })
    }

    const bad = await downloadUhrp(uhrpUrl, {
      maxBytes: 1024,
      lookupHosts: ['https://brc-cloud.example'],
      fetchImpl: mockFetch,
      nowMs: NOW_MS,
    })
    expect(bad.ok).toBe(false)
    if (!bad.ok) expect(bad.reason).toBe('integrity')

    setNetworkDisabled(true)
    fetchCount = 0
    const blocked = await downloadUhrp(uhrpUrl, {
      maxBytes: 1024,
      lookupHosts: ['https://brc-cloud.example'],
      fetchImpl: mockFetch,
    })
    expect(blocked.ok).toBe(false)
    if (!blocked.ok) expect(blocked.reason).toBe('network-disabled')
    expect(fetchCount).toBe(0)

    const directBlocked = await downloadDirectFallbackUrls(['https://cdn.example/a'], {
      maxBytes: 1024,
      fetchImpl: mockFetch,
    })
    expect(directBlocked.ok).toBe(false)
    if (!directBlocked.ok) expect(directBlocked.reason).toBe('network-disabled')
    expect(fetchCount).toBe(0)
  })
})
