import { PrivateKey, ProtoWallet, Random, Utils } from '@bsv/sdk'
import { hkdf } from '@noble/hashes/hkdf.js'
import { hmac } from '@noble/hashes/hmac.js'
import { sha256 } from '@noble/hashes/sha2.js'

/**
 * Proof that a LAN device-peer caller holds this wallet's root key.
 *
 * Uses standard RFC 5869 HKDF-SHA-256 + HMAC-SHA-256 (`handcash-device-peer-auth-v2`)
 * for request auth and HKDF-SHA-256 + AES-256-GCM (`HDP2`) for response sealing,
 * wire-identical to Rust `native-desktop/crates/handcash-app/src/device_peer.rs`
 * (zero BRC-2 `V2C * P2S`), with legacy BRC-2 fallback when reading older peers.
 */

export const DEVICE_PEER_PROTOCOL: [2, string] = [2, 'handcash device peer']
export const DEVICE_PEER_AUTH_HEADER = 'x-handcash-device-auth'
export const DEVICE_PEER_AUTH_WINDOW_MS = 60_000

const AUTH_KEY_ID = 'request v1'
const NONCE_RE = /^[0-9a-f]{32}$/
const HMAC_RE = /^[0-9a-f]{64}$/
const UTF8 = new TextEncoder()
const UTF8_DEC = new TextDecoder()
const DEVICE_PEER_AUTH_INFO = UTF8.encode('handcash-device-peer-auth-v2')
const DEVICE_PEER_SEAL_INFO = UTF8.encode('handcash-device-peer-seal-v2')
const DEVICE_PEER_SEAL_MAGIC = new Uint8Array([0x48, 0x44, 0x50, 0x32]) // HDP2

export type DeviceAuthProof = { header: string; nonce: string }

function walletOf(rootKeyHex: string): ProtoWallet {
  return new ProtoWallet(PrivateKey.fromHex(rootKeyHex.trim()))
}

function rootBytesOf(rootKeyHex: string): Uint8Array {
  const hex = rootKeyHex.trim().padStart(64, '0')
  const out = new Uint8Array(32)
  for (let i = 0; i < 32; i++) {
    out[i] = parseInt(hex.slice(i * 2, i * 2 + 2), 16)
  }
  return out
}

function proofData(method: string, path: string, ts: number, nonce: string): Uint8Array {
  return UTF8.encode(`${method.toUpperCase()} ${path} ${ts} ${nonce}`)
}

function authMacV2(rootKeyHex: string, data: Uint8Array): Uint8Array {
  const key = hkdf(sha256, rootBytesOf(rootKeyHex), undefined, DEVICE_PEER_AUTH_INFO, 32)
  return hmac(sha256, key, data)
}

function constantTimeEqual(a: Uint8Array, b: Uint8Array): boolean {
  if (a.length !== b.length) return false
  let diff = 0
  for (let i = 0; i < a.length; i++) diff |= a[i]! ^ b[i]!
  return diff === 0
}

function hasHdp2Magic(bytes: Uint8Array): boolean {
  return (
    bytes.length >= 4 + 12 + 16 &&
    bytes[0] === DEVICE_PEER_SEAL_MAGIC[0] &&
    bytes[1] === DEVICE_PEER_SEAL_MAGIC[1] &&
    bytes[2] === DEVICE_PEER_SEAL_MAGIC[2] &&
    bytes[3] === DEVICE_PEER_SEAL_MAGIC[3]
  )
}

function sealAad(nonce: string): Uint8Array {
  const nonceBytes = UTF8.encode(nonce)
  const aad = new Uint8Array(4 + nonceBytes.length)
  aad.set(DEVICE_PEER_SEAL_MAGIC, 0)
  aad.set(nonceBytes, 4)
  return aad
}

export async function createDeviceAuth(
  rootKeyHex: string,
  method: string,
  path: string,
  now = Date.now(),
): Promise<DeviceAuthProof> {
  const nonce = Utils.toHex(Random(16))
  const mac = authMacV2(rootKeyHex, proofData(method, path, now, nonce))
  return { header: `${now}.${nonce}.${Utils.toHex(Array.from(mac))}`, nonce }
}

/** Nonces already accepted, kept until they fall out of the time window. */
export class DeviceAuthReplayCache {
  private readonly seen = new Map<string, number>()

  has(nonce: string, now: number): boolean {
    for (const [n, ts] of this.seen) {
      if (Math.abs(now - ts) > DEVICE_PEER_AUTH_WINDOW_MS) this.seen.delete(n)
    }
    return this.seen.has(nonce)
  }

  add(nonce: string, ts: number): void {
    this.seen.set(nonce, ts)
  }
}

/** The request's nonce when the proof holds, else null. */
export async function verifyDeviceAuth(
  rootKeyHex: string,
  header: string | undefined,
  method: string,
  path: string,
  replay: DeviceAuthReplayCache,
  now = Date.now(),
): Promise<string | null> {
  if (typeof header !== 'string') return null
  const [tsText, nonce, hmacHex, extra] = header.trim().split('.')
  if (extra !== undefined || !tsText || !nonce || !hmacHex) return null
  if (!/^\d{1,15}$/.test(tsText) || !NONCE_RE.test(nonce) || !HMAC_RE.test(hmacHex)) return null
  const ts = Number(tsText)
  if (Math.abs(now - ts) > DEVICE_PEER_AUTH_WINDOW_MS) return null
  if (replay.has(nonce, now)) return null
  const data = proofData(method, path, ts, nonce)
  const provided = new Uint8Array(Utils.toArray(hmacHex, 'hex'))
  let valid = constantTimeEqual(authMacV2(rootKeyHex, data), provided)
  if (!valid) {
    // Backward-compatible fallback for legacy BRC-2 peer auth headers.
    try {
      const res = await walletOf(rootKeyHex).verifyHmac({
        data: Array.from(data),
        hmac: Array.from(provided),
        protocolID: DEVICE_PEER_PROTOCOL,
        keyID: AUTH_KEY_ID,
        counterparty: 'self',
      })
      valid = res.valid
    } catch {
      valid = false
    }
  }
  if (!valid) return null
  replay.add(nonce, ts)
  return nonce
}

export async function sealForPeer(rootKeyHex: string, nonce: string, value: unknown): Promise<string> {
  const keyBytes = hkdf(sha256, rootBytesOf(rootKeyHex), UTF8.encode(nonce), DEVICE_PEER_SEAL_INFO, 32)
  const iv = new Uint8Array(Random(12))
  const aad = sealAad(nonce)
  const pt = UTF8.encode(JSON.stringify(value))
  const key = await crypto.subtle.importKey('raw', keyBytes as BufferSource, { name: 'AES-GCM' }, false, ['encrypt'])
  const ct = new Uint8Array(
    await crypto.subtle.encrypt({ name: 'AES-GCM', iv: iv as BufferSource, additionalData: aad as BufferSource }, key, pt as BufferSource),
  )
  const out = new Uint8Array(4 + 12 + ct.length)
  out.set(DEVICE_PEER_SEAL_MAGIC, 0)
  out.set(iv, 4)
  out.set(ct, 16)
  return Utils.toBase64(Array.from(out))
}

export async function openFromPeer<T>(rootKeyHex: string, nonce: string, sealed: string): Promise<T> {
  const raw = new Uint8Array(Utils.toArray(sealed.trim(), 'base64'))
  if (hasHdp2Magic(raw)) {
    const iv = raw.subarray(4, 16)
    const ct = raw.subarray(16)
    const aad = sealAad(nonce)
    const keyBytes = hkdf(sha256, rootBytesOf(rootKeyHex), UTF8.encode(nonce), DEVICE_PEER_SEAL_INFO, 32)
    const key = await crypto.subtle.importKey('raw', keyBytes as BufferSource, { name: 'AES-GCM' }, false, ['decrypt'])
    const pt = new Uint8Array(
      await crypto.subtle.decrypt({ name: 'AES-GCM', iv: iv as BufferSource, additionalData: aad as BufferSource }, key, ct as BufferSource),
    )
    return JSON.parse(UTF8_DEC.decode(pt)) as T
  }
  // Backward-compatible fallback for legacy BRC-2 peer sealed responses.
  const { plaintext } = await walletOf(rootKeyHex).decrypt({
    ciphertext: Array.from(raw),
    protocolID: DEVICE_PEER_PROTOCOL,
    keyID: nonce,
    counterparty: 'self',
  })
  return JSON.parse(Utils.toUTF8(plaintext)) as T
}
