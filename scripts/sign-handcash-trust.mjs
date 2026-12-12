#!/usr/bin/env node
/**
 * Sign HandCash trust-root documents (/.well-known/handcash-service.json and
 * first-party AppIdentityCertificate) using a running HandCash Desktop app's
 * local BRC-100 bridge (createSignature with BRC-3 counterparty 'anyone').
 *
 * No raw private key ever leaves HandCash Desktop: switch to your dedicated
 * HandCash root Vault Account (03e89e3d...b409e1) and approve each signature
 * prompt in the app.
 *
 * Usage:
 *   node scripts/sign-handcash-trust.mjs whoami
 *   node scripts/sign-handcash-trust.mjs directory --seq 1 --backup-url https://brc-cloud.bcryderman.workers.dev --app-certifier 027bf8f6...
 *   node scripts/sign-handcash-trust.mjs app-cert --app-key 02... --name HandCash --origin https://handcash.io --capability handle-claim
 *   node scripts/sign-handcash-trust.mjs verify <file.json>
 */
import crypto from 'node:crypto'
import fs from 'node:fs'
import path from 'node:path'
import { pathToFileURL } from 'node:url'
import { BigNumber, KeyDeriver, PrivateKey, ProtoWallet, PublicKey, Signature, Utils } from '@bsv/sdk'

export const DEFAULT_BRIDGE_URL = process.env.HANDCASH_BRIDGE_URL || 'http://127.0.0.1:3321'
export const DEFAULT_ORIGINATOR = 'trust-signer.handcash.local'
export const PINNED_HANDCASH_ROOT_KEY =
  '03e89e3d48736fb60577fb7f19f5d7e78317cb5dad64ba5148bf4bff9938b409e1'
export const LEGACY_HANDCASH_CERTIFIER_KEY =
  '027bf8f661e41618907329e78a0460ffe4a9b3c59dbc9fda49ccb4e08317b7de55'
export const HANDCASH_BACKUP_SERVICE_ID = 'handcash-brc39-backup'
export const DEFAULT_BACKUP_URL = 'https://brc-cloud.bcryderman.workers.dev'
export const HANDCASH_TRUST_ROOT_PROTOCOL = [2, 'handcash trust root']
export const HANDCASH_TRUST_ROOT_KEY_ID = '1'

const COMPRESSED_SECP256K1_HEX = /^(02|03)[0-9a-f]{64}$/i
const COMPACT_SIG_HEX = /^[0-9a-f]{128}$/i
const DER_SIG_HEX = /^30(?:[0-9a-f]{2}){64,74}$/i
const KNOWN_FIRST_PARTY_CAPABILITIES = new Set([
  'migration',
  'handle-claim',
  'tx-bounce',
  'ops-admin',
])

const anyoneKeyDeriver = new KeyDeriver(new PrivateKey(1))

export function isCompressedSecp256k1Hex(value) {
  return typeof value === 'string' && COMPRESSED_SECP256K1_HEX.test(value.trim())
}

export function normalizeHttpsServiceBaseUrl(raw) {
  if (typeof raw !== 'string') return null
  const trimmed = raw.trim()
  if (!trimmed || /[\x00-\x1f\x7f\s]/.test(trimmed)) return null
  try {
    const url = new URL(trimmed)
    if (url.protocol !== 'https:') return null
    if (url.username || url.password || url.search || url.hash) return null
    if (!url.hostname) return null
    const cleanPath = url.pathname.replace(/\/+$/, '')
    return `${url.origin}${cleanPath}`.toLowerCase() === url.origin.toLowerCase()
      ? url.origin
      : `${url.origin}${cleanPath}`
  } catch {
    return null
  }
}

export function normalizeExactOrigin(raw) {
  if (typeof raw !== 'string') return null
  const trimmed = raw.trim()
  if (!trimmed || trimmed.endsWith('/') || trimmed.includes('*') || /[\x00-\x1f\x7f\s]/.test(trimmed)) {
    return null
  }
  try {
    const url = new URL(trimmed)
    if (url.username || url.password || url.search || url.hash || url.pathname !== '/') {
      return null
    }
    if (url.protocol === 'https:' || url.protocol === 'http:') {
      if (!url.origin || url.origin === 'null') return null
      return url.origin.toLowerCase()
    }
    if (
      url.protocol === 'chrome-extension:' ||
      url.protocol === 'moz-extension:' ||
      url.protocol === 'safari-web-extension:'
    ) {
      return url.host ? `${url.protocol}//${url.host.toLowerCase()}` : null
    }
    return null
  } catch {
    return null
  }
}

/** Canonical UTF-8 preimage matching src/wallet/serviceDirectory.ts. */
export function serviceDirectoryPreimage(doc) {
  return JSON.stringify([
    'HandCash-service-directory-v1',
    doc.v,
    doc.seq,
    doc.updatedAt,
    doc.expiresAt ?? '',
    {
      historyBackup: {
        serviceId: doc.services.historyBackup.serviceId,
        identityKey: doc.services.historyBackup.identityKey.toLowerCase(),
        baseUrl: doc.services.historyBackup.baseUrl,
        fallbackUrls: doc.services.historyBackup.fallbackUrls ?? [],
      },
    },
    (doc.appCertifiers ?? []).map((k) => k.toLowerCase()),
    doc.revokedAppCertSerials ?? [],
    doc.keyRotation
      ? {
          nextRootKey: doc.keyRotation.nextRootKey.toLowerCase(),
          effectiveAt: doc.keyRotation.effectiveAt,
        }
      : null,
    doc.signer.toLowerCase(),
  ])
}

/** Canonical UTF-8 preimage matching src/wallet/appIdentityCert.ts. */
export function appCertPreimage(cert) {
  return JSON.stringify([
    'HandCash-app-cert-v1',
    cert.v,
    cert.appKey.toLowerCase(),
    cert.name,
    cert.origins,
    cert.capabilities ?? [],
    cert.issuedAt,
    cert.expiresAt,
    cert.serialNumber,
    cert.certifier.toLowerCase(),
  ])
}

export function encodeBase64UrlJson(obj) {
  return Buffer.from(JSON.stringify(obj), 'utf8').toString('base64url')
}

/**
 * Verify either a BRC-3 DER hex signature (created by a HandCash Vault Account via
 * BRC-100 createSignature) or a raw 64-byte compact secp256k1 signature.
 */
export function verifyTrustRootSignature(signerPubKeyHex, preimage, signatureHex) {
  if (!isCompressedSecp256k1Hex(signerPubKeyHex) || typeof signatureHex !== 'string') {
    return { valid: false, scheme: null }
  }
  const sig = signatureHex.trim().toLowerCase()
  const data = Utils.toArray(preimage, 'utf8')
  if (DER_SIG_HEX.test(sig)) {
    try {
      const derived = anyoneKeyDeriver.derivePublicKey(
        HANDCASH_TRUST_ROOT_PROTOCOL,
        HANDCASH_TRUST_ROOT_KEY_ID,
        signerPubKeyHex.trim().toLowerCase(),
        false,
      )
      const parsed = Signature.fromDER(Utils.toArray(sig, 'hex'))
      return { valid: derived.verify(data, parsed), scheme: 'brc3' }
    } catch {
      return { valid: false, scheme: 'brc3' }
    }
  }
  if (COMPACT_SIG_HEX.test(sig)) {
    try {
      const compact = Utils.toArray(sig, 'hex')
      const parsed = new Signature(
        new BigNumber(Utils.toHex(compact.slice(0, 32)), 16),
        new BigNumber(Utils.toHex(compact.slice(32, 64)), 16),
      )
      return {
        valid: PublicKey.fromString(signerPubKeyHex.trim().toLowerCase()).verify(data, parsed),
        scheme: 'compact',
      }
    } catch {
      return { valid: false, scheme: 'compact' }
    }
  }
  return { valid: false, scheme: null }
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

export async function fetchActiveBridgeIdentityKey(opts = {}) {
  const res = await callBrc100Bridge('getPublicKey', { identityKey: true }, opts)
  const pubkey = typeof res?.publicKey === 'string' ? res.publicKey.trim().toLowerCase() : ''
  if (!isCompressedSecp256k1Hex(pubkey)) {
    throw new Error(`Bridge /getPublicKey did not return a compressed secp256k1 key: ${JSON.stringify(res)}`)
  }
  return pubkey
}

async function ensureExpectedSigner(opts = {}) {
  const activeKey = await fetchActiveBridgeIdentityKey(opts)
  if (!opts.allowAnySigner) {
    const expected = (opts.expectedSigner || PINNED_HANDCASH_ROOT_KEY).trim().toLowerCase()
    if (activeKey !== expected) {
      throw new Error(
        `Active HandCash Desktop account is ${activeKey}, expected pinned root key ${expected}. ` +
          'Switch HandCash Desktop to your 6th derived Vault Account (or pass --allow-any-signer).',
      )
    }
  }
  return activeKey
}

async function brc3SignPreimageViaBridge(preimage, expectedSignerKey, opts = {}) {
  const data = Utils.toArray(preimage, 'utf8')
  const res = await callBrc100Bridge(
    'createSignature',
    {
      data,
      protocolID: HANDCASH_TRUST_ROOT_PROTOCOL,
      keyID: HANDCASH_TRUST_ROOT_KEY_ID,
      counterparty: 'anyone',
    },
    opts,
  )
  if (!Array.isArray(res?.signature) || res.signature.length === 0) {
    throw new Error(`Bridge /createSignature returned unexpected payload: ${JSON.stringify(res)}`)
  }
  const signatureHex = Utils.toHex(res.signature).toLowerCase()
  const syncCheck = verifyTrustRootSignature(expectedSignerKey, preimage, signatureHex)
  if (!syncCheck.valid || syncCheck.scheme !== 'brc3') {
    throw new Error('Self-verification failed: bridge signature did not verify against active identity key.')
  }
  const { valid } = await new ProtoWallet('anyone').verifySignature({
    data,
    signature: res.signature,
    protocolID: HANDCASH_TRUST_ROOT_PROTOCOL,
    keyID: HANDCASH_TRUST_ROOT_KEY_ID,
    counterparty: expectedSignerKey,
  })
  if (!valid) {
    throw new Error('ProtoWallet BRC-3 self-verification failed.')
  }
  return signatureHex
}

export function buildServiceDirectoryPayload(args, signerKey) {
  const seq = Number(args.seq ?? 1)
  if (!Number.isSafeInteger(seq) || seq < 1) {
    throw new Error(`Invalid --seq: ${args.seq} (must be integer >= 1)`)
  }
  const baseUrl = normalizeHttpsServiceBaseUrl(args.backupUrl || DEFAULT_BACKUP_URL)
  if (!baseUrl) {
    throw new Error(`Invalid --backup-url: ${args.backupUrl} (must be strict https:// URL)`)
  }
  const fallbackUrls = []
  for (const raw of args.fallbackUrls || []) {
    const norm = normalizeHttpsServiceBaseUrl(raw)
    if (!norm) throw new Error(`Invalid --fallback-url: ${raw}`)
    if (norm !== baseUrl && !fallbackUrls.includes(norm)) fallbackUrls.push(norm)
  }
  const backupIdentityKey = (args.backupIdentityKey || signerKey).trim().toLowerCase()
  if (!isCompressedSecp256k1Hex(backupIdentityKey)) {
    throw new Error(`Invalid --backup-identity-key: ${backupIdentityKey}`)
  }
  const appCertifiers = []
  for (const raw of args.appCertifiers || []) {
    if (!isCompressedSecp256k1Hex(raw)) throw new Error(`Invalid --app-certifier: ${raw}`)
    const lower = raw.trim().toLowerCase()
    if (!appCertifiers.includes(lower)) appCertifiers.push(lower)
  }
  const revokedAppCertSerials = []
  for (const raw of args.revokedSerials || []) {
    const s = String(raw).trim()
    if (!s || s.length > 128) throw new Error(`Invalid --revoke serial: ${raw}`)
    if (!revokedAppCertSerials.includes(s)) revokedAppCertSerials.push(s)
  }
  let keyRotation
  if (args.nextRootKey) {
    if (!isCompressedSecp256k1Hex(args.nextRootKey)) {
      throw new Error(`Invalid --next-root-key: ${args.nextRootKey}`)
    }
    const effectiveAt = args.rotationEffectiveAt || new Date().toISOString()
    if (!Number.isFinite(Date.parse(effectiveAt))) {
      throw new Error(`Invalid --rotation-effective-at: ${effectiveAt}`)
    }
    keyRotation = {
      nextRootKey: args.nextRootKey.trim().toLowerCase(),
      effectiveAt,
    }
  }
  const updatedAt = args.updatedAt || new Date().toISOString()
  if (!Number.isFinite(Date.parse(updatedAt))) {
    throw new Error(`Invalid --updated-at: ${updatedAt}`)
  }
  let expiresAt
  if (args.expiresDays != null) {
    const days = Number(args.expiresDays)
    if (!Number.isFinite(days) || days <= 0) {
      throw new Error(`Invalid --expires-days: ${args.expiresDays}`)
    }
    expiresAt = new Date(Date.parse(updatedAt) + days * 24 * 60 * 60 * 1000).toISOString()
  }
  return {
    v: 1,
    seq,
    updatedAt,
    ...(expiresAt ? { expiresAt } : {}),
    services: {
      historyBackup: {
        serviceId: HANDCASH_BACKUP_SERVICE_ID,
        identityKey: backupIdentityKey,
        baseUrl,
        ...(fallbackUrls.length ? { fallbackUrls } : {}),
      },
    },
    ...(appCertifiers.length ? { appCertifiers } : {}),
    ...(revokedAppCertSerials.length ? { revokedAppCertSerials } : {}),
    ...(keyRotation ? { keyRotation } : {}),
    signer: signerKey.toLowerCase(),
  }
}

export function buildAppCertPayload(args, certifierKey) {
  if (!isCompressedSecp256k1Hex(args.appKey)) {
    throw new Error(`Invalid --app-key: ${args.appKey} (expected 66-hex compressed secp256k1 key)`)
  }
  const name = typeof args.name === 'string' ? args.name.trim() : ''
  if (!name || name.length > 80) {
    throw new Error('Invalid --name (required, 1..80 chars)')
  }
  const origins = []
  for (const raw of args.origins || []) {
    const norm = normalizeExactOrigin(raw)
    if (!norm) {
      throw new Error(`Invalid --origin: ${raw} (must be exact origin without wildcards or path)`)
    }
    if (!origins.includes(norm)) origins.push(norm)
  }
  const capabilities = []
  for (const raw of args.capabilities || []) {
    const cap = String(raw).trim()
    if (!KNOWN_FIRST_PARTY_CAPABILITIES.has(cap)) {
      throw new Error(
        `Unknown --capability: ${cap} (allowed: ${[...KNOWN_FIRST_PARTY_CAPABILITIES].join(', ')})`,
      )
    }
    if (!capabilities.includes(cap)) capabilities.push(cap)
  }
  const issuedAt = args.issuedAt != null ? Math.trunc(Number(args.issuedAt)) : Date.now()
  const expiresDays = args.expiresDays != null ? Number(args.expiresDays) : 365
  if (!Number.isFinite(expiresDays) || expiresDays <= 0) {
    throw new Error(`Invalid --expires-days: ${args.expiresDays}`)
  }
  const expiresAt =
    args.expiresAt != null
      ? Math.trunc(Number(args.expiresAt))
      : issuedAt + Math.trunc(expiresDays * 24 * 60 * 60 * 1000)
  const serialNumber =
    args.serial?.trim() ||
    `hc-${new Date(issuedAt).toISOString().slice(0, 10).replace(/-/g, '')}-${crypto.randomBytes(4).toString('hex')}`
  return {
    v: 1,
    appKey: args.appKey.trim().toLowerCase(),
    name,
    origins,
    ...(capabilities.length ? { capabilities } : {}),
    issuedAt,
    expiresAt,
    serialNumber,
    certifier: certifierKey.toLowerCase(),
  }
}

export async function signServiceDirectoryViaBridge(args, opts = {}) {
  const signer = await ensureExpectedSigner(opts)
  const payload = buildServiceDirectoryPayload(args, signer)
  const preimage = serviceDirectoryPreimage(payload)
  const signature = await brc3SignPreimageViaBridge(preimage, signer, opts)
  return { ...payload, signature }
}

export async function signAppCertViaBridge(args, opts = {}) {
  const certifier = await ensureExpectedSigner(opts)
  const payload = buildAppCertPayload(args, certifier)
  const preimage = appCertPreimage(payload)
  const signature = await brc3SignPreimageViaBridge(preimage, certifier, opts)
  return { ...payload, signature }
}

function parseCliArgs(argv) {
  const [cmd, ...rest] = argv
  const opts = {
    fallbackUrls: [],
    appCertifiers: [],
    revokedSerials: [],
    origins: [],
    capabilities: [],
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
      case '--expected-signer':
        opts.expectedSigner = next()
        break
      case '--allow-any-signer':
        opts.allowAnySigner = true
        break
      case '--seq':
        opts.seq = Number(next())
        break
      case '--backup-url':
        opts.backupUrl = next()
        break
      case '--fallback-url':
        opts.fallbackUrls.push(next())
        break
      case '--backup-identity-key':
        opts.backupIdentityKey = next()
        break
      case '--app-certifier':
        opts.appCertifiers.push(next())
        break
      case '--revoke':
        opts.revokedSerials.push(next())
        break
      case '--next-root-key':
        opts.nextRootKey = next()
        break
      case '--rotation-effective-at':
        opts.rotationEffectiveAt = next()
        break
      case '--app-key':
        opts.appKey = next()
        break
      case '--name':
        opts.name = next()
        break
      case '--origin':
        opts.origins.push(next())
        break
      case '--capability':
        opts.capabilities.push(next())
        break
      case '--serial':
        opts.serial = next()
        break
      case '--expires-days':
        opts.expiresDays = Number(next())
        break
      case '--out':
        opts.out = next()
        break
      case '--header':
        opts.header = true
        break
      case '--header-only':
        opts.headerOnly = true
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
      'HandCash Trust Root Signer (uses local HandCash Desktop BRC-100 bridge — no raw key export)',
      '',
      'Commands:',
      '  whoami                                 Check active HandCash Desktop account vs pinned root key',
      '  directory [options]                    Sign /.well-known/handcash-service.json',
      '  app-cert [options]                     Sign a first-party AppIdentityCertificate',
      '  verify <file.json>                     Verify a signed service directory or app certificate',
      '',
      'Common options:',
      `  --bridge <url>                         BRC-100 bridge URL (default: ${DEFAULT_BRIDGE_URL})`,
      `  --expected-signer <pubkey>             Expected signer key (default: ${PINNED_HANDCASH_ROOT_KEY})`,
      '  --allow-any-signer                     Skip pinned root key check (for delegated/test accounts)',
      '  --out <path>                           Write signed JSON to file',
      '',
      'Directory options:',
      '  --seq <n>                              Monotonic sequence number (default: 1)',
      `  --backup-url <https://...>             Primary backup URL (default: ${DEFAULT_BACKUP_URL})`,
      '  --fallback-url <https://...>           Fallback backup URL (repeatable)',
      '  --backup-identity-key <pubkey>         Backup service identity key (defaults to signer)',
      '  --app-certifier <pubkey>               Delegated app certifier key (repeatable)',
      '  --revoke <serial>                      Revoked app cert serial (repeatable)',
      '  --expires-days <n>                     Optional expiry in days',
      '  --header                               Also print X-HandCash-Service-Directory base64url header',
      '',
      'App cert options:',
      '  --app-key <pubkey>                     Target app compressed secp256k1 key (required)',
      '  --name <string>                        App display name (required)',
      '  --origin <exact-origin>                Exact bound origin (repeatable, no wildcards)',
      '  --capability <cap>                     migration | handle-claim | tx-bounce | ops-admin (repeatable)',
      '  --serial <string>                      Certificate serial (auto-generated if omitted)',
      '  --expires-days <n>                     Validity in days (default: 365)',
      '  --header-only                          Print only base64url X-HandCash-App-Cert header value',
    ].join('\n'),
  )
}

async function main() {
  const { cmd, opts } = parseCliArgs(process.argv.slice(2))
  if (!cmd || cmd === '--help' || cmd === '-h' || cmd === 'help' || opts.help) {
    printUsage()
    return
  }
  const bridgeOpts = {
    bridgeUrl: opts.bridgeUrl,
    expectedSigner: opts.expectedSigner,
    allowAnySigner: opts.allowAnySigner,
  }

  if (cmd === 'whoami') {
    const activeKey = await fetchActiveBridgeIdentityKey(bridgeOpts)
    const expected = (opts.expectedSigner || PINNED_HANDCASH_ROOT_KEY).toLowerCase()
    console.log(`Active identity key: ${activeKey}`)
    console.log(`Pinned root key:     ${expected}`)
    console.log(`Match:               ${activeKey === expected ? 'YES (ready to sign)' : 'NO — switch to your 6th Vault Account'}`)
    if (activeKey !== expected) process.exitCode = 1
    return
  }

  if (cmd === 'directory') {
    const signed = await signServiceDirectoryViaBridge(opts, bridgeOpts)
    const json = `${JSON.stringify(signed, null, 2)}\n`
    if (opts.out) {
      fs.mkdirSync(path.dirname(path.resolve(opts.out)), { recursive: true })
      fs.writeFileSync(opts.out, json)
      console.error(`Wrote signed service directory (seq=${signed.seq}) to ${opts.out}`)
    } else {
      process.stdout.write(json)
    }
    if (opts.header) {
      console.error(`X-HandCash-Service-Directory: ${encodeBase64UrlJson(signed)}`)
    }
    return
  }

  if (cmd === 'app-cert') {
    const signed = await signAppCertViaBridge(opts, bridgeOpts)
    const headerValue = encodeBase64UrlJson(signed)
    if (opts.out) {
      fs.mkdirSync(path.dirname(path.resolve(opts.out)), { recursive: true })
      fs.writeFileSync(opts.out, `${JSON.stringify(signed, null, 2)}\n`)
      console.error(`Wrote signed app cert (${signed.serialNumber}) to ${opts.out}`)
    }
    if (opts.headerOnly) {
      console.log(headerValue)
    } else if (!opts.out) {
      process.stdout.write(`${JSON.stringify(signed, null, 2)}\n`)
      console.error(`X-HandCash-App-Cert: ${headerValue}`)
    } else {
      console.error(`X-HandCash-App-Cert: ${headerValue}`)
    }
    return
  }

  if (cmd === 'verify') {
    const file = opts.positional[0]
    if (!file) throw new Error('verify requires a JSON file path')
    const doc = JSON.parse(fs.readFileSync(file, 'utf8'))
    if (doc?.services?.historyBackup && typeof doc.signer === 'string') {
      const verdict = verifyTrustRootSignature(doc.signer, serviceDirectoryPreimage(doc), doc.signature)
      console.log(`Service directory seq=${doc.seq} signer=${doc.signer} scheme=${verdict.scheme} valid=${verdict.valid}`)
      if (!verdict.valid) process.exitCode = 1
      return
    }
    if (typeof doc?.appKey === 'string' && typeof doc?.certifier === 'string') {
      const verdict = verifyTrustRootSignature(doc.certifier, appCertPreimage(doc), doc.signature)
      console.log(`App cert serial=${doc.serialNumber} certifier=${doc.certifier} scheme=${verdict.scheme} valid=${verdict.valid}`)
      if (!verdict.valid) process.exitCode = 1
      return
    }
    throw new Error('Unrecognized JSON document (expected service directory or app certificate)')
  }

  throw new Error(`Unknown command: ${cmd}`)
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main().catch((err) => {
    console.error(`[sign-handcash-trust] ${err instanceof Error ? err.message : String(err)}`)
    process.exit(1)
  })
}
