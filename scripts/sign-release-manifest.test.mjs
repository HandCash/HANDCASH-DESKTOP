import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import crypto from 'node:crypto'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import { PrivateKey, ProtoWallet } from '@bsv/sdk'
import {
  DEFAULT_KEY_ID,
  DEFAULT_PROTOCOL_ID,
  PLACEHOLDER_RELEASE_SIGNING_PUBLIC_KEY_HEX,
  MANIFEST_SIGNING_DOMAIN,
  SECP256K1_GENERATOR_EVEN,
  buildReleaseManifest,
  decodeSecp256k1Signature,
  manifestSigningMessage,
  serializeManifest,
  signReleaseManifestViaBridge,
  uploadReleaseAssetsWithGh,
  verifyManifestSignature,
  verifySignedManifest,
} from './sign-release-manifest.mjs'

const scriptPath = fileURLToPath(new URL('./sign-release-manifest.mjs', import.meta.url))

function createMockBridge(privKeyHex) {
  const priv = PrivateKey.fromHex(privKeyHex)
  const pubHex = priv.toPublicKey().toString().toLowerCase()
  const wallet = new ProtoWallet(priv)
  const seenCalls = []

  const fetchImpl = async (url, init) => {
    const method = new URL(url).pathname.replace(/^\//, '')
    const body = init?.body ? JSON.parse(init.body) : {}
    seenCalls.push({ method, body, headers: init?.headers || {} })
    if (method === 'getPublicKey') {
      const res = await wallet.getPublicKey(body)
      return new Response(JSON.stringify(res), { status: 200 })
    }
    if (method === 'createSignature') {
      const res = await wallet.createSignature(body)
      return new Response(JSON.stringify(res), { status: 200 })
    }
    return new Response(JSON.stringify({ status: 'error', description: 'unsupported' }), {
      status: 404,
    })
  }

  return { pubHex, fetchImpl, seenCalls }
}

const devPrivHex = '33'.repeat(32)

test('builds manifest, signs with derived BRC-100 key, outputs low-S 64-byte compact hex verified by OpenSSL and CLI', async () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'hc-rel-sign-test-'))
  try {
    const artifactPath = path.join(tmpDir, 'HandCash-1.3.735-arm64-linux.zip')
    const artifactBytes = Buffer.from('handcash-linux-zip-fixture')
    fs.writeFileSync(artifactPath, artifactBytes)
    const expectedSha = crypto.createHash('sha256').update(artifactBytes).digest('hex')

    const manifest = buildReleaseManifest({
      tag: 'v1.3.735',
      artifactPaths: [artifactPath],
    })
    assert.equal(manifest.tag, 'v1.3.735')
    assert.equal(manifest.version, '1.3.735')
    assert.equal(manifest.artifacts['HandCash-1.3.735-arm64-linux.zip'].sha256, expectedSha)

    const manifestBytes = serializeManifest(manifest)
    const bridge = createMockBridge(devPrivHex)
    const signed = await signReleaseManifestViaBridge(manifestBytes, {
      fetchImpl: bridge.fetchImpl,
      expectedSigner: bridge.pubHex,
    })

    // Derived key differs from identity key and matches exact BRC-100 createSignature call.
    assert.notEqual(signed.signingKey, signed.identityKey)
    assert.match(signed.signingKey, /^(02|03)[0-9a-f]{64}$/)
    assert.match(signed.signatureHex, /^[0-9a-f]{128}$/)

    const sigCall = bridge.seenCalls.find((c) => c.method === 'createSignature')
    assert.deepEqual(sigCall.body.protocolID, DEFAULT_PROTOCOL_ID)
    assert.equal(sigCall.body.keyID, DEFAULT_KEY_ID)
    assert.equal(sigCall.body.counterparty, 'anyone')
    assert.deepEqual(
      Buffer.from(sigCall.body.data),
      Buffer.concat([Buffer.from(MANIFEST_SIGNING_DOMAIN, 'utf8'), manifestBytes]),
    )
    assert.deepEqual(
      Buffer.from(sigCall.body.data),
      manifestSigningMessage(manifestBytes),
    )

    const verified = verifySignedManifest(manifestBytes, signed.signatureHex, signed.signingKey, {
      expectedTag: 'v1.3.735',
      expectedVersion: '1.3.735',
      expectedAsset: 'HandCash-1.3.735-arm64-linux.zip',
    })
    assert.equal(verified.valid, true)
    assert.equal(verified.lowS, true)
    assert.equal(verified.bsvValid, true)
    assert.equal(verified.opensslValid, true)
    assert.equal(verified.sha256, expectedSha)

    // Also verify DER raw, DER hex, compact raw, and base64 encodings accepted by release_update.rs.
    const compactBuf = Buffer.from(signed.signatureHex, 'hex')
    const derBuf = Buffer.from(decodeSecp256k1Signature(compactBuf).toDER())
    for (const alt of [compactBuf, derBuf, derBuf.toString('hex'), compactBuf.toString('base64')]) {
      assert.equal(verifyManifestSignature(manifestBytes, alt, signed.signingKey).valid, true)
    }

    // End-to-end CLI verify subcommand.
    const manifestFile = path.join(tmpDir, 'handcash-release-manifest.json')
    const sigFile = `${manifestFile}.sig`
    fs.writeFileSync(manifestFile, manifestBytes)
    fs.writeFileSync(sigFile, `${signed.signatureHex}\n`)
    const out = execFileSync(
      process.execPath,
      [
        scriptPath,
        'verify',
        '--manifest',
        manifestFile,
        '--sig',
        sigFile,
        '--pubkey',
        signed.signingKey,
        '--tag',
        'v1.3.735',
        '--version',
        '1.3.735',
        '--asset',
        'HandCash-1.3.735-arm64-linux.zip',
      ],
      { encoding: 'utf8' },
    )
    const parsed = JSON.parse(out)
    assert.equal(parsed.valid, true)
    assert.equal(parsed.sha256, expectedSha)
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true })
  }
})

test('rejects tampered manifest, placeholder key, generator point, and mismatched tag/version', async () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'hc-rel-sign-neg-test-'))
  try {
    const artifactPath = path.join(tmpDir, 'HandCash-1.3.735-x64-linux.zip')
    fs.writeFileSync(artifactPath, 'fixture')
    const manifestBytes = serializeManifest(
      buildReleaseManifest({ tag: 'v1.3.735', artifactPaths: [artifactPath] }),
    )
    const bridge = createMockBridge(devPrivHex)
    const signed = await signReleaseManifestViaBridge(manifestBytes, {
      fetchImpl: bridge.fetchImpl,
    })

    const tampered = Buffer.from(
      manifestBytes.toString('utf8').replace('1.3.735', '1.3.736'),
      'utf8',
    )
    assert.equal(verifyManifestSignature(tampered, signed.signatureHex, signed.signingKey).valid, false)
    assert.throws(
      () => verifyManifestSignature(manifestBytes, signed.signatureHex, PLACEHOLDER_RELEASE_SIGNING_PUBLIC_KEY_HEX),
      /placeholder/,
    )
    assert.throws(
      () => verifyManifestSignature(manifestBytes, signed.signatureHex, SECP256K1_GENERATOR_EVEN),
      /generator point/,
    )
    assert.throws(
      () => verifySignedManifest(manifestBytes, signed.signatureHex, signed.signingKey, { expectedTag: 'v1.3.736' }),
      /tag mismatch/,
    )
    assert.throws(
      () => verifySignedManifest(manifestBytes, signed.signatureHex, signed.signingKey, { expectedVersion: '1.3.736' }),
      /version mismatch/,
    )
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true })
  }
})

test('uploadReleaseAssetsWithGh builds exact gh release upload --clobber command', () => {
  const calls = []
  const execImpl = (cmd, args) => calls.push([cmd, args])
  uploadReleaseAssetsWithGh({
    tag: 'v1.3.735',
    manifestPath: 'handcash-release-manifest.json',
    sigPath: 'handcash-release-manifest.json.sig',
    repo: 'HandCash/HANDCASH-DESKTOP',
    execImpl,
  })
  assert.deepEqual(calls, [[
    'gh',
    [
      'release',
      'upload',
      'v1.3.735',
      'handcash-release-manifest.json',
      'handcash-release-manifest.json.sig',
      '--clobber',
      '--repo',
      'HandCash/HANDCASH-DESKTOP',
    ],
  ]])
})
