#!/usr/bin/env node
/**
 * Local HandCash BRC-100 approval-based release manifest signing helper.
 *
 * Matches `native-desktop/src/release_update.rs`:
 * - Manifest asset: `handcash-release-manifest.json`
 * - Signature asset: `handcash-release-manifest.json.sig`
 * - Domain-separated message: `"handcash-release-manifest-v1\n" || manifest_bytes`
 * - Algorithm: secp256k1 ECDSA over SHA-256 (low-S 64-byte compact hex output)
 * - Public key: 33-byte compressed secp256k1 hex derived via BRC-100
 *
 * No private key ever leaves HandCash Desktop or enters GitHub secrets.
 *
 * Usage:
 *   node scripts/sign-release-manifest.mjs whoami
 *   node scripts/sign-release-manifest.mjs manifest --tag v1.3.735 --out handcash-release-manifest.json dist/*.zip
 *   node scripts/sign-release-manifest.mjs sign --tag v1.3.735 [--manifest handcash-release-manifest.json] [--sig handcash-release-manifest.json.sig] [--upload] [artifacts...]
 *   node scripts/sign-release-manifest.mjs verify --manifest handcash-release-manifest.json --sig handcash-release-manifest.json.sig --pubkey 02... [--tag v1.3.735] [--version 1.3.735] [--asset HandCash-1.3.735-arm64-linux.zip]
 */
import crypto from 'node:crypto'
import fs from 'node:fs'
import path from 'node:path'
import { execFileSync } from 'node:child_process'
import { fileURLToPath } from 'node:url'
import { BigNumber, KeyDeriver, PrivateKey, PublicKey, Signature } from '@bsv/sdk'

export const RELEASE_MANIFEST_ASSET = 'handcash-release-manifest.json'
export const RELEASE_MANIFEST_SIG_ASSET = 'handcash-release-manifest.json.sig'
export const MANIFEST_SIGNING_DOMAIN = 'handcash-release-manifest-v1\n'
export const PLACEHOLDER_RELEASE_SIGNING_PUBLIC_KEY_HEX =
  '026c9f4d8e2b71a035e4c8192f6b0d5a47f2e3819c4b5d6e7a8091a2b3c4d5e6f7'
export const DEFAULT_RELEASE_SIGNING_PUBLIC_KEY_HEX =
  '036c453a2cb76a33d92b795ed24bfc3168a9174c9aa59e151091e9930e3720c453'
export const SECP256K1_GENERATOR_EVEN =
  '0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798'
export const SECP256K1_GENERATOR_ODD =
  '0379be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798'

export const DEFAULT_BRIDGE_URL = process.env.HANDCASH_BRIDGE_URL || 'http://127.0.0.1:3321'
export const DEFAULT_ORIGINATOR = 'release-signer.handcash.local'
export const DEFAULT_PROTOCOL_ID = [2, 'handcash release signing']
export const DEFAULT_KEY_ID = '1'
export const DEFAULT_REPO = 'HandCash/HANDCASH-DESKTOP'
export const MAX_MANIFEST_BYTES = 256 * 1024
export const MAX_SIG_BYTES = 1024

const COMPRESSED_SECP256K1_HEX = /^(02|03)[0-9a-f]{64}$/i
const SHA256_HEX = /^[0-9a-f]{64}$/i
const SECP256K1_N = BigInt('0xfffffffffffffffffffffffffffffffebaaedce6af48a03bbfd25e8cd0364141')
const SECP256K1_HALF_N = SECP256K1_N >> 1n
// Fixed ASN.1 DER prefix for uncompressed secp256k1 SubjectPublicKeyInfo (88 bytes total).
const SECP256K1_UNCOMPRESSED_SPKI_PREFIX = Buffer.from('3056301006072a8648ce3d020106052b8104000a034200', 'hex')

const anyoneKeyDeriver = new KeyDeriver(new PrivateKey(1))

export function isPlaceholderSigningKeyHex(hexStr) {
  return (
    typeof hexStr === 'string' &&
    hexStr.trim().toLowerCase() === PLACEHOLDER_RELEASE_SIGNING_PUBLIC_KEY_HEX
  )
}

export function parseSigningPublicKeyHex(hexStr) {
  if (typeof hexStr !== 'string') {
    throw new Error('Invalid release signing public key (expected 33-byte compressed secp256k1 hex)')
  }
  const lower = hexStr.trim().toLowerCase()
  if (!COMPRESSED_SECP256K1_HEX.test(lower)) {
    throw new Error('Invalid release signing public key (expected 33-byte compressed secp256k1 hex)')
  }
  if (lower === SECP256K1_GENERATOR_EVEN || lower === SECP256K1_GENERATOR_ODD) {
    throw new Error('Release signing public key must not be the secp256k1 generator point')
  }
  if (isPlaceholderSigningKeyHex(lower)) {
    throw new Error('Release signing public key is unconfigured placeholder')
  }
  PublicKey.fromString(lower)
  return lower
}

export function isValidSemver(version) {
  if (typeof version !== 'string') return false
  const s = version.trim()
  return /^\d+\.\d+\.\d+(?:-[0-9A-Za-z]+(?:\.[0-9A-Za-z-]+)*)?$/.test(s)
}

export function versionFromTag(tag, explicitVersion) {
  if (typeof tag !== 'string' || !tag.trim()) {
    throw new Error('Missing --tag (e.g. v1.3.735)')
  }
  const cleanTag = tag.trim()
  const derived = cleanTag.startsWith('v') ? cleanTag.slice(1) : cleanTag
  const version = explicitVersion ? String(explicitVersion).trim() : derived
  if (!isValidSemver(version)) {
    throw new Error(`Invalid version: ${version} (expected X.Y.Z or X.Y.Z-prerelease)`)
  }
  if (explicitVersion && cleanTag !== `v${version}` && cleanTag !== version) {
    throw new Error(`Tag ${cleanTag} does not match version ${version}`)
  }
  return { tag: cleanTag, version }
}

export function manifestSigningMessage(manifestBytes) {
  const body = Buffer.isBuffer(manifestBytes) ? manifestBytes : Buffer.from(manifestBytes)
  return Buffer.concat([Buffer.from(MANIFEST_SIGNING_DOMAIN, 'utf8'), body])
}

export function sha256FileHex(filePath) {
  const stat = fs.statSync(filePath)
  if (!stat.isFile()) {
    throw new Error(`Artifact path is not a regular file: ${filePath}`)
  }
  const hash = crypto.createHash('sha256')
  const fd = fs.openSync(filePath, 'r')
  const buf = Buffer.allocUnsafe(64 * 1024)
  try {
    while (true) {
      const read = fs.readSync(fd, buf, 0, buf.length, null)
      if (read === 0) break
      hash.update(buf.subarray(0, read))
    }
  } finally {
    fs.closeSync(fd)
  }
  return hash.digest('hex')
}

export function buildReleaseManifest({ tag, version, artifactPaths }) {
  const bound = versionFromTag(tag, version)
  if (!Array.isArray(artifactPaths) || artifactPaths.length === 0) {
    throw new Error('At least one release artifact file is required')
  }
  const entries = []
  const seen = new Set()
  for (const rawPath of artifactPaths) {
    const filePath = path.resolve(rawPath)
    const assetName = path.basename(filePath)
    if (!assetName || assetName === RELEASE_MANIFEST_ASSET || assetName === RELEASE_MANIFEST_SIG_ASSET) {
      throw new Error(`Invalid release artifact name: ${rawPath}`)
    }
    if (seen.has(assetName)) {
      throw new Error(`Duplicate artifact filename: ${assetName}`)
    }
    seen.add(assetName)
    entries.push([assetName, sha256FileHex(filePath)])
  }
  entries.sort((a, b) => a[0].localeCompare(b[0], 'en'))
  const artifacts = {}
  for (const [name, sha256] of entries) {
    artifacts[name] = { sha256 }
  }
  return {
    tag: bound.tag,
    version: bound.version,
    artifacts,
  }
}

export function serializeManifest(manifest) {
  const bytes = Buffer.from(`${JSON.stringify(manifest, null, 2)}\n`, 'utf8')
  if (bytes.length === 0 || bytes.length > MAX_MANIFEST_BYTES) {
    throw new Error(`Manifest size ${bytes.length} bytes outside allowed range (1..${MAX_MANIFEST_BYTES})`)
  }
  return bytes
}

function normalizeCompactLowS(sig) {
  const r = BigInt(`0x${sig.r.toString(16)}`)
  let s = BigInt(`0x${sig.s.toString(16)}`)
  if (r <= 0n || r >= SECP256K1_N || s <= 0n || s >= SECP256K1_N) {
    throw new Error('Invalid secp256k1 signature scalar range')
  }
  if (s > SECP256K1_HALF_N) {
    s = SECP256K1_N - s
  }
  const rHex = r.toString(16).padStart(64, '0')
  const sHex = s.toString(16).padStart(64, '0')
  return {
    compactHex: `${rHex}${sHex}`,
    normalized: new Signature(new BigNumber(rHex, 16), new BigNumber(sHex, 16)),
  }
}

export function decodeSecp256k1Signature(raw) {
  const buf = Buffer.isBuffer(raw) ? raw : Buffer.from(raw)
  if (buf.length === 0 || buf.length > MAX_SIG_BYTES) {
    throw new Error('Malformed release manifest signature')
  }
  if (buf.length === 64) {
    const rHex = buf.subarray(0, 32).toString('hex')
    const sHex = buf.subarray(32, 64).toString('hex')
    return new Signature(new BigNumber(rHex, 16), new BigNumber(sHex, 16))
  }
  try {
    return Signature.fromDER(Array.from(buf))
  } catch {
    // Fall through to text hex/base64 decoding matching release_update.rs.
  }
  const text = buf.toString('utf8').trim()
  if (!text) {
    throw new Error('Missing release manifest signature')
  }
  let decoded
  if (text.length % 2 === 0 && /^[0-9a-f]+$/i.test(text)) {
    decoded = Buffer.from(text, 'hex')
  } else {
    if (!/^[A-Za-z0-9+/]+={0,2}$/.test(text) || text.length % 4 !== 0) {
      throw new Error('Malformed release manifest signature')
    }
    decoded = Buffer.from(text, 'base64')
  }
  if (decoded.length === 64) {
    const rHex = decoded.subarray(0, 32).toString('hex')
    const sHex = decoded.subarray(32, 64).toString('hex')
    return new Signature(new BigNumber(rHex, 16), new BigNumber(sHex, 16))
  }
  return Signature.fromDER(Array.from(decoded))
}

function verifyWithNodeCrypto(pubKeyHex, messageBytes, derBytes) {
  const pub = PublicKey.fromString(pubKeyHex)
  const uncompressed = Buffer.from(pub.encode(false))
  const spki = Buffer.concat([SECP256K1_UNCOMPRESSED_SPKI_PREFIX, uncompressed])
  const keyObj = crypto.createPublicKey({ key: spki, format: 'der', type: 'spki' })
  return crypto.verify('sha256', messageBytes, keyObj, derBytes)
}

export function verifyManifestSignature(manifestBytes, rawSig, pubKeyHex) {
  const cleanPub = parseSigningPublicKeyHex(pubKeyHex)
  const body = Buffer.isBuffer(manifestBytes) ? manifestBytes : Buffer.from(manifestBytes)
  if (body.length === 0 || body.length > MAX_MANIFEST_BYTES) {
    throw new Error('Empty or oversized release manifest')
  }
  const sig = decodeSecp256k1Signature(rawSig)
  const r = BigInt(`0x${sig.r.toString(16)}`)
  let s = BigInt(`0x${sig.s.toString(16)}`)
  if (r <= 0n || r >= SECP256K1_N || s <= 0n || s >= SECP256K1_N) {
    return { valid: false, reason: 'scalar-out-of-range', lowS: false }
  }
  const lowS = s <= SECP256K1_HALF_N
  const msg = manifestSigningMessage(body)
  const pub = PublicKey.fromString(cleanPub)
  const bsvValid = pub.verify(Array.from(msg), sig)
  const derBytes = Buffer.from(sig.toDER())
  const opensslValid = verifyWithNodeCrypto(cleanPub, msg, derBytes)
  return {
    valid: Boolean(bsvValid && opensslValid),
    lowS,
    bsvValid: Boolean(bsvValid),
    opensslValid: Boolean(opensslValid),
    publicKey: cleanPub,
  }
}

export function verifySignedManifest(manifestBytes, rawSig, pubKeyHex, opts = {}) {
  const sigResult = verifyManifestSignature(manifestBytes, rawSig, pubKeyHex)
  if (!sigResult.valid) {
    throw new Error('Release manifest signature verification failed')
  }
  let parsed
  try {
    parsed = JSON.parse(Buffer.from(manifestBytes).toString('utf8'))
  } catch {
    throw new Error('Invalid release manifest JSON')
  }
  if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
    throw new Error('Invalid release manifest JSON')
  }
  if (typeof parsed.tag !== 'string' || !parsed.tag) {
    throw new Error('Release manifest missing tag')
  }
  if (opts.expectedTag && parsed.tag !== opts.expectedTag) {
    throw new Error(`Release manifest tag mismatch (expected ${opts.expectedTag}, got ${parsed.tag})`)
  }
  if (typeof parsed.version !== 'string' || !parsed.version) {
    throw new Error('Release manifest missing version')
  }
  if (opts.expectedVersion && parsed.version !== opts.expectedVersion) {
    throw new Error(`Release manifest version mismatch (expected ${opts.expectedVersion}, got ${parsed.version})`)
  }
  if (!parsed.artifacts || typeof parsed.artifacts !== 'object' || Array.isArray(parsed.artifacts)) {
    throw new Error('Release manifest missing artifacts')
  }
  const keys = Object.keys(parsed.artifacts)
  if (keys.length === 0) {
    throw new Error('Release manifest has no artifacts')
  }
  for (const name of keys) {
    const entry = parsed.artifacts[name]
    const rawSha = typeof entry === 'string' ? entry : entry?.sha256
    if (typeof rawSha !== 'string' || !SHA256_HEX.test(rawSha.trim())) {
      throw new Error(`Release manifest artifact ${name} has invalid sha256`)
    }
  }
  if (opts.expectedAsset) {
    const entry = parsed.artifacts[opts.expectedAsset]
    if (!entry) {
      throw new Error(`Release manifest missing artifact checksum for ${opts.expectedAsset}`)
    }
    const rawSha = typeof entry === 'string' ? entry : entry.sha256
    return { ...sigResult, tag: parsed.tag, version: parsed.version, sha256: rawSha.trim().toLowerCase() }
  }
  return { ...sigResult, tag: parsed.tag, version: parsed.version, artifactCount: keys.length }
}

export async function callBrc100Bridge(method, body = {}, opts = {}) {
  const bridgeUrl = (opts.bridgeUrl || DEFAULT_BRIDGE_URL).replace(/\/+$/, '')
  const fetchImpl = opts.fetchImpl || fetch
  const originator = opts.originator || DEFAULT_ORIGINATOR
  const res = await fetchImpl(`${bridgeUrl}/${method}`, {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      Originator: originator,
    },
    body: JSON.stringify(body),
  })
  const text = await res.text()
  let parsed
  try {
    parsed = text ? JSON.parse(text) : {}
  } catch {
    throw new Error(`Bridge /${method} returned non-JSON HTTP ${res.status}: ${text.slice(0, 200)}`)
  }
  if (!res.ok || parsed?.status === 'error') {
    const detail = parsed?.description || parsed?.message || text.slice(0, 200)
    throw new Error(`Bridge /${method} failed (HTTP ${res.status}): ${detail}`)
  }
  return parsed
}

export async function fetchSigningKeysFromBridge(opts = {}) {
  const protocolID = opts.protocolID || DEFAULT_PROTOCOL_ID
  const keyID = opts.keyID || DEFAULT_KEY_ID
  const idRes = await callBrc100Bridge('getPublicKey', { identityKey: true }, opts)
  const identityKey = typeof idRes?.publicKey === 'string' ? idRes.publicKey.trim().toLowerCase() : ''
  parseSigningPublicKeyHex(identityKey)

  const derivedRes = await callBrc100Bridge(
    'getPublicKey',
    { protocolID, keyID, counterparty: 'anyone', forSelf: true },
    opts,
  )
  const bridgeDerivedKey = typeof derivedRes?.publicKey === 'string' ? derivedRes.publicKey.trim().toLowerCase() : ''
  const expectedDerivedKey = anyoneKeyDeriver
    .derivePublicKey(protocolID, keyID, identityKey, false)
    .toString()
    .toLowerCase()
  parseSigningPublicKeyHex(bridgeDerivedKey)
  if (bridgeDerivedKey !== expectedDerivedKey) {
    throw new Error(
      `Derived release signing key mismatch: bridge returned ${bridgeDerivedKey}, expected ${expectedDerivedKey}`,
    )
  }
  return { identityKey, signingKey: bridgeDerivedKey, protocolID, keyID }
}

export async function signReleaseManifestViaBridge(manifestBytes, opts = {}) {
  const { identityKey, signingKey, protocolID, keyID } = await fetchSigningKeysFromBridge(opts)
  if (opts.expectedSigner) {
    const expected = parseSigningPublicKeyHex(opts.expectedSigner)
    if (signingKey !== expected && identityKey !== expected) {
      throw new Error(
        `Active signer mismatch (identity=${identityKey}, derived=${signingKey}), expected ${expected}`,
      )
    }
  }
  const body = Buffer.isBuffer(manifestBytes) ? manifestBytes : Buffer.from(manifestBytes)
  if (body.length === 0 || body.length > MAX_MANIFEST_BYTES) {
    throw new Error('Empty or oversized release manifest')
  }
  const msg = manifestSigningMessage(body)
  const res = await callBrc100Bridge(
    'createSignature',
    {
      data: Array.from(msg),
      protocolID,
      keyID,
      counterparty: 'anyone',
    },
    opts,
  )
  if (!Array.isArray(res?.signature) || res.signature.length === 0) {
    throw new Error(`Bridge /createSignature returned unexpected payload: ${JSON.stringify(res)}`)
  }
  const rawSig = Signature.fromDER(res.signature)
  const { compactHex } = normalizeCompactLowS(rawSig)
  const verified = verifyManifestSignature(body, compactHex, signingKey)
  if (!verified.valid || !verified.lowS) {
    throw new Error('Self-verification failed: bridge signature did not pass secp256k1 low-S verification')
  }
  return {
    identityKey,
    signingKey,
    signatureHex: compactHex,
    protocolID,
    keyID,
  }
}

export function uploadReleaseAssetsWithGh({ tag, manifestPath, sigPath, repo = DEFAULT_REPO, execImpl = execFileSync }) {
  if (!tag || !/^[-A-Za-z0-9._]+$/.test(tag)) {
    throw new Error(`Invalid release tag: ${tag}`)
  }
  const args = ['release', 'upload', tag, manifestPath, sigPath, '--clobber']
  if (repo) {
    args.push('--repo', repo)
  }
  execImpl('gh', args, { stdio: 'inherit' })
  return args
}

function parseProtocolId(raw) {
  const parts = raw.split(',').map((s) => s.trim())
  if (parts.length !== 2) {
    throw new Error(`Invalid --protocol (expected level,name e.g. 2,handcash release signing): ${raw}`)
  }
  const level = Number(parts[0])
  if (!Number.isInteger(level) || level < 0 || level > 2) {
    throw new Error(`Invalid --protocol level: ${parts[0]}`)
  }
  if (!parts[1]) {
    throw new Error('Invalid --protocol name: empty')
  }
  return [level, parts[1]]
}

function parseCliArgs(argv) {
  const [cmd, ...rest] = argv
  const opts = {
    positional: [],
  }
  for (let i = 0; i < rest.length; i += 1) {
    const flag = rest[i]
    const next = () => {
      if (i + 1 >= rest.length) throw new Error(`Missing value for ${flag}`)
      i += 1
      return rest[i]
    }
    switch (flag) {
      case '--bridge':
        opts.bridgeUrl = next()
        break
      case '--originator':
        opts.originator = next()
        break
      case '--protocol':
        opts.protocolID = parseProtocolId(next())
        break
      case '--key-id':
        opts.keyID = next()
        break
      case '--expected-signer':
        opts.expectedSigner = next()
        break
      case '--tag':
        opts.tag = next()
        break
      case '--version':
        opts.version = next()
        break
      case '--manifest':
        opts.manifestPath = next()
        break
      case '--sig':
        opts.sigPath = next()
        break
      case '--out':
        opts.out = next()
        break
      case '--repo':
        opts.repo = next()
        break
      case '--asset':
        opts.expectedAsset = next()
        break
      case '--pubkey':
        opts.pubKeyHex = next()
        break
      case '--upload':
        opts.upload = true
        break
      case '--help':
      case '-h':
        opts.help = true
        break
      default:
        if (flag.startsWith('--')) throw new Error(`Unknown option: ${flag}`)
        opts.positional.push(flag)
        break
    }
  }
  return { cmd, opts }
}

function printUsage() {
  console.log(
    [
      'HandCash Release Manifest Signer (local BRC-100 approval; private key never leaves wallet)',
      '',
      'Commands:',
      '  whoami                                 Print active identity key and derived release-signing public key',
      '  manifest --tag <vX.Y.Z> <artifact...>  Build handcash-release-manifest.json from release artifacts',
      '  sign --tag <vX.Y.Z> [options] [files]  Sign manifest via wallet approval, write .sig, optional --upload',
      '  verify --manifest <f> --sig <f> --pubkey <66-hex> [--tag] [--version] [--asset]',
      '',
      'Options:',
      `  --bridge <url>                         BRC-100 bridge URL (default: ${DEFAULT_BRIDGE_URL})`,
      `  --protocol <level,name>                BRC-43 protocolID (default: ${DEFAULT_PROTOCOL_ID.join(',')})`,
      `  --key-id <id>                          BRC-43 keyID (default: ${DEFAULT_KEY_ID})`,
      '  --expected-signer <66-hex>             Fail closed if active identity or derived key does not match',
      `  --manifest <path>                      Manifest file (default: ${RELEASE_MANIFEST_ASSET})`,
      `  --sig <path>                           Signature file (default: ${RELEASE_MANIFEST_SIG_ASSET})`,
      '  --out <path>                           Output path for manifest (alias of --manifest)',
      '  --repo <owner/name>                    GitHub repo for --upload (default: HandCash/HANDCASH-DESKTOP)',
      '  --upload                               Run: gh release upload <tag> <manifest> <sig> --clobber',
    ].join('\n'),
  )
}

async function main() {
  const { cmd, opts } = parseCliArgs(process.argv.slice(2))
  if (!cmd || opts.help || cmd === 'help' || cmd === '-h') {
    printUsage()
    return
  }
  if (cmd === 'whoami') {
    const keys = await fetchSigningKeysFromBridge(opts)
    console.log(JSON.stringify({
      identityKey: keys.identityKey,
      signingKey: keys.signingKey,
      protocolID: keys.protocolID,
      keyID: keys.keyID,
      envHint: `HANDCASH_RELEASE_SIGNING_PUBLIC_KEY_HEX=${keys.signingKey}`,
    }, null, 2))
    return
  }
  if (cmd === 'manifest') {
    const outPath = opts.out || opts.manifestPath || RELEASE_MANIFEST_ASSET
    const manifest = buildReleaseManifest({
      tag: opts.tag,
      version: opts.version,
      artifactPaths: opts.positional,
    })
    const bytes = serializeManifest(manifest)
    fs.writeFileSync(outPath, bytes)
    console.log(JSON.stringify({ manifestPath: outPath, tag: manifest.tag, version: manifest.version, artifacts: manifest.artifacts }, null, 2))
    return
  }
  if (cmd === 'sign') {
    const manifestPath = opts.manifestPath || opts.out || RELEASE_MANIFEST_ASSET
    const sigPath = opts.sigPath || `${manifestPath}.sig`
    let manifestBytes
    let tag = opts.tag
    if (opts.positional.length > 0) {
      const manifest = buildReleaseManifest({
        tag: opts.tag,
        version: opts.version,
        artifactPaths: opts.positional,
      })
      manifestBytes = serializeManifest(manifest)
      fs.writeFileSync(manifestPath, manifestBytes)
      tag = manifest.tag
    } else {
      manifestBytes = fs.readFileSync(manifestPath)
      const parsed = JSON.parse(manifestBytes.toString('utf8'))
      tag = tag || parsed.tag
    }
    const signed = await signReleaseManifestViaBridge(manifestBytes, opts)
    fs.writeFileSync(sigPath, `${signed.signatureHex}\n`, 'utf8')
    const verified = verifySignedManifest(manifestBytes, `${signed.signatureHex}\n`, signed.signingKey, {
      expectedTag: tag,
      expectedVersion: opts.version,
    })
    let uploaded = null
    if (opts.upload) {
      uploaded = uploadReleaseAssetsWithGh({
        tag,
        manifestPath,
        sigPath,
        repo: opts.repo,
      })
    }
    console.log(JSON.stringify({
      manifestPath,
      sigPath,
      signingKey: signed.signingKey,
      identityKey: signed.identityKey,
      signatureHex: signed.signatureHex,
      uploaded,
      verified,
    }, null, 2))
    return
  }
  if (cmd === 'verify') {
    const manifestPath = opts.manifestPath || opts.positional[0] || RELEASE_MANIFEST_ASSET
    const sigPath = opts.sigPath || opts.positional[1] || `${manifestPath}.sig`
    const pubKeyHex = opts.pubKeyHex || opts.positional[2]
    if (!manifestPath || !sigPath || !pubKeyHex) {
      throw new Error('Usage: verify --manifest <f> --sig <f> --pubkey <66-hex>')
    }
    const manifestBytes = fs.readFileSync(manifestPath)
    const sigBytes = fs.readFileSync(sigPath)
    const result = verifySignedManifest(manifestBytes, sigBytes, pubKeyHex, {
      expectedTag: opts.tag,
      expectedVersion: opts.version,
      expectedAsset: opts.expectedAsset,
    })
    console.log(JSON.stringify(result, null, 2))
    return
  }
  throw new Error(`Unknown command: ${cmd}`)
}

const isMain = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)
if (isMain) {
  main().catch((err) => {
    console.error(err instanceof Error ? err.message : String(err))
    process.exit(1)
  })
}
