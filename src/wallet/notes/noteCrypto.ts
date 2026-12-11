/**
 * Sealing for private notes. Each note has its own AES-GCM key, taken from the
 * account key alone (an HMAC under the BRC-42 key this identity shares with
 * itself, protocol [2, 'handcash private notes'], keyID the note id), so only
 * this account can open it. The note id and save time are bound as additional
 * data: a sealed body can't be moved to another note or passed off as an
 * older or newer save.
 */

import type { WalletInterface } from '@bsv/sdk'
import { hkdf } from '@noble/hashes/hkdf.js'
import { sha256 } from '@noble/hashes/sha2.js'

const PROTOCOL: [2, string] = [2, 'handcash private notes']
const NOTE_HKDF_INFO = new TextEncoder().encode('handcash-private-notes-v2')
const IV_BYTES = 12

const text = (s: string) => new TextEncoder().encode(s)

function rootBytesOf(rootKeyHex: string): Uint8Array {
  const hex = rootKeyHex.trim().padStart(64, '0')
  const out = new Uint8Array(32)
  for (let i = 0; i < 32; i++) out[i] = parseInt(hex.slice(i * 2, i * 2 + 2), 16)
  return out
}

export function newNoteId(): string {
  return Array.from(crypto.getRandomValues(new Uint8Array(16)), (b) => b.toString(16).padStart(2, '0')).join('')
}

/**
 * Derive this note's AES-256-GCM key.
 * When passed a `rootKeyHex` string, uses standard RFC 5869 HKDF-SHA-256
 * (`handcash-private-notes-v2`, zero BRC-2 `V2C * P2S`).
 */
export async function noteKey(source: string | Pick<WalletInterface, 'createHmac'>, id: string): Promise<CryptoKey> {
  if (typeof source === 'string') {
    const raw = hkdf(sha256, rootBytesOf(source), text(id), NOTE_HKDF_INFO, 32)
    return crypto.subtle.importKey('raw', Uint8Array.from(raw), 'AES-GCM', false, ['encrypt', 'decrypt'])
  }
  const { hmac } = await source.createHmac({
    data: Array.from(text(`hc-note/1 key ${id}`)),
    protocolID: PROTOCOL,
    keyID: id,
    counterparty: 'self',
  })
  return crypto.subtle.importKey('raw', Uint8Array.from(hmac), 'AES-GCM', false, ['encrypt', 'decrypt'])
}

function place(id: string, savedAt: number) {
  return text(`hc-note/1 ${id} ${savedAt}`)
}

/** IV, then ciphertext and tag. */
export async function sealNote(key: CryptoKey, id: string, savedAt: number, body: string): Promise<Uint8Array> {
  const iv = crypto.getRandomValues(new Uint8Array(IV_BYTES))
  const sealed = new Uint8Array(
    await crypto.subtle.encrypt({ name: 'AES-GCM', iv, additionalData: place(id, savedAt) }, key, text(body)),
  )
  const out = new Uint8Array(IV_BYTES + sealed.byteLength)
  out.set(iv)
  out.set(sealed, IV_BYTES)
  return out
}

/** Throws when the body was not sealed by this key for this note and save. */
export async function openNote(key: CryptoKey, id: string, savedAt: number, sealed: Uint8Array): Promise<string> {
  if (sealed.byteLength <= IV_BYTES) throw new Error('Note is too short')
  const iv = new Uint8Array(sealed.subarray(0, IV_BYTES))
  const body = new Uint8Array(sealed.subarray(IV_BYTES))
  const plain = await crypto.subtle.decrypt({ name: 'AES-GCM', iv, additionalData: place(id, savedAt) }, key, body)
  return new TextDecoder().decode(plain)
}
