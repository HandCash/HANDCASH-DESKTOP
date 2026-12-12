import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import { PrivateKey, ProtoWallet, Utils } from '@bsv/sdk'
import {
  HANDCASH_TRUST_ROOT_KEY_ID,
  HANDCASH_TRUST_ROOT_PROTOCOL,
  LEGACY_HANDCASH_CERTIFIER_KEY,
  appCertPreimage,
  encodeBase64UrlJson,
  serviceDirectoryPreimage,
  signAppCertViaBridge,
  signServiceDirectoryViaBridge,
  verifyTrustRootSignature,
} from './sign-handcash-trust.mjs'

const scriptPath = fileURLToPath(new URL('./sign-handcash-trust.mjs', import.meta.url))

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
      return new Response(JSON.stringify({ publicKey: pubHex }), { status: 200 })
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

const rootPrivHex = '11'.repeat(32)
const appPrivHex = '22'.repeat(32)
const appPubHex = PrivateKey.fromHex(appPrivHex).toPublicKey().toString().toLowerCase()

test('signs and self-verifies a service directory via BRC-100 createSignature (BRC-3)', async () => {
  const bridge = createMockBridge(rootPrivHex)
  const signed = await signServiceDirectoryViaBridge(
    {
      seq: 1,
      backupUrl: 'https://brc-cloud.bcryderman.workers.dev',
      fallbackUrls: ['https://brc-cloud.handcash.io'],
      appCertifiers: [LEGACY_HANDCASH_CERTIFIER_KEY],
      updatedAt: '2026-12-12T12:00:00.000Z',
    },
    {
      fetchImpl: bridge.fetchImpl,
      expectedSigner: bridge.pubHex,
    },
  )

  assert.equal(signed.signer, bridge.pubHex)
  assert.equal(signed.services.historyBackup.baseUrl, 'https://brc-cloud.bcryderman.workers.dev')
  assert.deepEqual(signed.appCertifiers, [LEGACY_HANDCASH_CERTIFIER_KEY])
  assert.deepEqual(
    verifyTrustRootSignature(signed.signer, serviceDirectoryPreimage(signed), signed.signature),
    { valid: true, scheme: 'brc3' },
  )

  const sigCall = bridge.seenCalls.find((c) => c.method === 'createSignature')
  assert.deepEqual(sigCall.body.protocolID, HANDCASH_TRUST_ROOT_PROTOCOL)
  assert.equal(sigCall.body.keyID, HANDCASH_TRUST_ROOT_KEY_ID)
  assert.equal(sigCall.body.counterparty, 'anyone')

  const tampered = { ...signed, seq: 2 }
  assert.equal(
    verifyTrustRootSignature(tampered.signer, serviceDirectoryPreimage(tampered), tampered.signature).valid,
    false,
  )

  // End-to-end CLI verify check
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'hc-trust-test-'))
  try {
    const file = path.join(tmpDir, 'handcash-service.json')
    fs.writeFileSync(file, JSON.stringify(signed))
    const out = execFileSync(process.execPath, [scriptPath, 'verify', file], { encoding: 'utf8' })
    assert.match(out, /scheme=brc3 valid=true/)
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true })
  }
})

test('refuses to sign when active HandCash account does not match pinned root key', async () => {
  const bridge = createMockBridge(rootPrivHex)
  await assert.rejects(
    () => signServiceDirectoryViaBridge({ seq: 1 }, { fetchImpl: bridge.fetchImpl }),
    /6th derived Vault Account/,
  )
})

test('signs and self-verifies a first-party AppIdentityCertificate via BRC-100 createSignature', async () => {
  const bridge = createMockBridge(rootPrivHex)
  const cert = await signAppCertViaBridge(
    {
      appKey: appPubHex,
      name: 'HandCash',
      origins: ['https://handcash.io', 'https://market.handcash.io'],
      capabilities: ['handle-claim', 'migration'],
      serial: 'hc-20261212-0001',
      issuedAt: 1_765_540_800_000,
      expiresDays: 365,
    },
    {
      fetchImpl: bridge.fetchImpl,
      expectedSigner: bridge.pubHex,
    },
  )

  assert.equal(cert.certifier, bridge.pubHex)
  assert.deepEqual(cert.capabilities, ['handle-claim', 'migration'])
  assert.deepEqual(
    verifyTrustRootSignature(cert.certifier, appCertPreimage(cert), cert.signature),
    { valid: true, scheme: 'brc3' },
  )
  const header = encodeBase64UrlJson(cert)
  assert.deepEqual(JSON.parse(Buffer.from(header, 'base64url').toString('utf8')), cert)
})

test('rejects wildcard origins and unknown capabilities', async () => {
  const bridge = createMockBridge(rootPrivHex)
  await assert.rejects(
    () =>
      signAppCertViaBridge(
        { appKey: appPubHex, name: 'HandCash', origins: ['https://*.handcash.io'] },
        { fetchImpl: bridge.fetchImpl, expectedSigner: bridge.pubHex },
      ),
    /Invalid --origin/,
  )
  await assert.rejects(
    () =>
      signAppCertViaBridge(
        {
          appKey: appPubHex,
          name: 'HandCash',
          origins: ['https://handcash.io'],
          capabilities: ['root-all'],
        },
        { fetchImpl: bridge.fetchImpl, expectedSigner: bridge.pubHex },
      ),
    /Unknown --capability/,
  )
})

test('verifies raw 64-byte compact secp256k1 signatures for delegated/creator keys', () => {
  const priv = PrivateKey.fromHex(appPrivHex)
  const preimage = 'HandCash-raw-test'
  const sig = priv.sign(Utils.toArray(preimage, 'utf8'))
  const compactHex = Utils.toHex([...sig.r.toArray('be', 32), ...sig.s.toArray('be', 32)])
  assert.deepEqual(verifyTrustRootSignature(appPubHex, preimage, compactHex), {
    valid: true,
    scheme: 'compact',
  })
})
