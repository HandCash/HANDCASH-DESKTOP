/**
 * Which install holds a vault account (BRC-208 accounts across devices;
 * draft BRC-249, `docs/bsva/brcs/wallet/0249.md`).
 *
 * Two installs that open one account are two spenders of one key, and nothing
 * on the spend path can keep them apart: the per-payment spend lease that
 * tried cost ~1.7s a payment and was removed (1.3.376). Devices that share a
 * vault master hold different accounts instead. Holding is local state: the
 * spend guard reads it from this device's account store and never touches the
 * network. The holder record beside each account's history backup
 * (`/v1/wallets/<identityKey>/holder.json`, `accountHolderRecord.ts`) is how
 * other installs learn it, and it changes only on an explicit create, take or
 * release.
 *
 * The record is signed by the account root and its `seq` only grows. A reader
 * ignores a record older than the one it last acted on, so a host can withhold
 * a change but cannot forge or roll one back.
 */
import { PrivateKey } from '@bsv/sdk'
import { base64ToBytes, bytesToBase64 } from './base64Binary'
import { signIdentityText, verifyIdentityText } from './messageboxAuth'

export type AccountHolding =
  /** This install may open and spend the account. `seq` 0: never published. */
  | { kind: 'here'; seq: number }
  /** Another install holds it, or released it (`deviceId` null). */
  | { kind: 'elsewhere'; seq: number; deviceId: string | null }

export const UNPUBLISHED_HERE: AccountHolding = { kind: 'here', seq: 0 }
export const UNKNOWN_ELSEWHERE: AccountHolding = { kind: 'elsewhere', seq: 0, deviceId: null }

export type HolderState = 'held' | 'released'

export type HolderRecord = {
  v: 1
  identityKey: string
  deviceId: string
  state: HolderState
  seq: number
  at: number
  signature: string
}

/**
 * Sealed holder record stored at `/v1/wallets/<identityKey>/holder.json`.
 * Encrypts the signed {@link HolderRecord} with AES-256-GCM under
 * HKDF(accountRootKey) so the backup host never sees cleartext `deviceId`,
 * `state`, `seq`, or timestamps — preventing cross-account device linkage
 * while keeping `vaultLink`, `accountMove`, and `startHoldingService` intact.
 */
export type SealedHolderRecord = {
  v: 2
  identityKey: string
  iv: string
  ciphertext: string
}

export type HolderRead =
  | { kind: 'record'; record: HolderRecord; etag: string | null }
  | { kind: 'absent' }
  /** No backup host, or a host without holder records. */
  | { kind: 'unsupported' }
  | { kind: 'unreachable'; reason: string }

export type HolderWrite =
  | { kind: 'written'; record: HolderRecord }
  /** Someone wrote first: re-read before deciding again. */
  | { kind: 'conflict' }
  | { kind: 'unsupported' }
  | { kind: 'unreachable'; reason: string }

/** What a check does with one account. */
export type HoldingStep =
  | { kind: 'keep' }
  | { kind: 'adopt'; holding: AccountHolding }
  | { kind: 'publish'; seq: number; condition: HolderCondition }

export type HolderCondition = { create: true } | { create: false; etag: string | null }

export type AccountKeys = { identityKey: string; rootKeyHex: string }

export function holderRecordPreimage(fields: Omit<HolderRecord, 'v' | 'signature'>): string {
  return [
    'account-holder',
    'v1',
    fields.identityKey,
    fields.deviceId,
    fields.state,
    String(fields.seq),
    String(fields.at),
  ].join('\n')
}

export function signHolderRecord(
  rootKeyHex: string,
  fields: { deviceId: string; state: HolderState; seq: number; at?: number },
): HolderRecord {
  const unsigned = {
    identityKey: PrivateKey.fromHex(rootKeyHex.trim()).toPublicKey().toString().toLowerCase(),
    deviceId: fields.deviceId,
    state: fields.state,
    seq: fields.seq,
    at: fields.at ?? Date.now(),
  }
  const { signature } = signIdentityText(rootKeyHex, holderRecordPreimage(unsigned))
  return { v: 1, ...unsigned, signature }
}


const HOLDER_SEAL_INFO = 'handcash-holder-record-v1'

function bufferOf(bytes: Uint8Array): ArrayBuffer {
  return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer
}

async function holderSealKey(rootKeyHex: string, identityKey: string): Promise<CryptoKey> {
  const raw = Uint8Array.from(PrivateKey.fromHex(rootKeyHex.trim()).toArray('be', 32))
  const base = await crypto.subtle.importKey('raw', bufferOf(raw), 'HKDF', false, ['deriveKey'])
  return crypto.subtle.deriveKey(
    {
      name: 'HKDF',
      hash: 'SHA-256',
      salt: bufferOf(new TextEncoder().encode(identityKey.trim().toLowerCase())),
      info: bufferOf(new TextEncoder().encode(HOLDER_SEAL_INFO)),
    },
    base,
    { name: 'AES-GCM', length: 256 },
    false,
    ['encrypt', 'decrypt'],
  )
}

/** Seal a signed holder record so the backup host sees no cleartext deviceId or state. */
export async function sealHolderRecord(
  rootKeyHex: string,
  record: HolderRecord,
): Promise<SealedHolderRecord> {
  const owner = PrivateKey.fromHex(rootKeyHex.trim()).toPublicKey().toString().toLowerCase()
  if (record.identityKey.trim().toLowerCase() !== owner) {
    throw new Error('Holder record identityKey does not match root key')
  }
  const iv = crypto.getRandomValues(new Uint8Array(12))
  const plain = new TextEncoder().encode(JSON.stringify(record))
  const ciphertext = await crypto.subtle.encrypt(
    { name: 'AES-GCM', iv: bufferOf(iv) },
    await holderSealKey(rootKeyHex, owner),
    bufferOf(plain),
  )
  return {
    v: 2,
    identityKey: owner,
    iv: bytesToBase64(iv),
    ciphertext: bytesToBase64(new Uint8Array(ciphertext)),
  }
}

/**
 * Open a `v: 2` sealed holder record or verify a legacy `v: 1` plaintext record.
 * Returns null when decryption, identity matching, or signature verification fails.
 */
export async function openHolderRecord(
  raw: unknown,
  account: AccountKeys,
): Promise<HolderRecord | null> {
  if (!raw || typeof raw !== 'object') return null
  const owner = account.identityKey.trim().toLowerCase()
  const obj = raw as Partial<SealedHolderRecord>
  if (obj.v === 2) {
    if (
      typeof obj.identityKey !== 'string' ||
      obj.identityKey.trim().toLowerCase() !== owner ||
      typeof obj.iv !== 'string' ||
      typeof obj.ciphertext !== 'string'
    ) {
      return null
    }
    try {
      const plain = await crypto.subtle.decrypt(
        { name: 'AES-GCM', iv: bufferOf(base64ToBytes(obj.iv)) },
        await holderSealKey(account.rootKeyHex, owner),
        bufferOf(base64ToBytes(obj.ciphertext)),
      )
      const inner: unknown = JSON.parse(new TextDecoder().decode(plain))
      return parseHolderRecord(inner, owner)
    } catch {
      return null
    }
  }
  return parseHolderRecord(raw, owner)
}

/** A record for `identityKey` signed by it, or null. */
export function parseHolderRecord(raw: unknown, identityKey: string): HolderRecord | null {
  if (!raw || typeof raw !== 'object') return null
  const r = raw as Partial<HolderRecord>
  const owner = identityKey.trim().toLowerCase()
  if (r.v !== 1 || r.identityKey !== owner) return null
  if (typeof r.deviceId !== 'string' || !r.deviceId || r.deviceId.length > 128) return null
  if (r.state !== 'held' && r.state !== 'released') return null
  if (!Number.isSafeInteger(r.seq) || (r.seq as number) < 1) return null
  if (!Number.isSafeInteger(r.at) || (r.at as number) < 0) return null
  if (typeof r.signature !== 'string') return null
  const record = r as HolderRecord
  return verifyIdentityText(owner, holderRecordPreimage(record), record.signature) ? record : null
}

/** This install's holding once a record at least as new as it is known. */
export function holdingFromRecord(record: HolderRecord, deviceId: string): AccountHolding {
  if (record.state === 'held' && record.deviceId === deviceId) return { kind: 'here', seq: record.seq }
  return {
    kind: 'elsewhere',
    seq: record.seq,
    deviceId: record.state === 'held' ? record.deviceId : null,
  }
}

/**
 * Reconcile local holding with what the host says.
 *
 * `takeover`: this install replaced the previous one (a restore that did not
 * keep the other device), so every account it holds is claimed from whoever
 * the record names.
 */
export function decideHoldingStep(args: {
  local: AccountHolding
  read: HolderRead
  deviceId: string
  takeover: boolean
}): HoldingStep {
  const { local, read, deviceId, takeover } = args
  if (read.kind === 'unsupported' || read.kind === 'unreachable') return { kind: 'keep' }
  if (read.kind === 'absent') {
    // A vanished record leaves a released or foreign account where it was.
    return local.kind === 'here'
      ? { kind: 'publish', seq: local.seq + 1, condition: { create: true } }
      : { kind: 'keep' }
  }
  const { record, etag } = read
  const mine = record.state === 'held' && record.deviceId === deviceId
  if (local.kind === 'here' && takeover && !mine) {
    return {
      kind: 'publish',
      seq: Math.max(record.seq, local.seq) + 1,
      condition: { create: false, etag },
    }
  }
  if (record.seq < local.seq) {
    // Our newer write is missing; republish it rather than act on an older one.
    return local.kind === 'here'
      ? { kind: 'publish', seq: local.seq + 1, condition: { create: false, etag } }
      : { kind: 'keep' }
  }
  const next = holdingFromRecord(record, deviceId)
  return sameHolding(next, local) ? { kind: 'keep' } : { kind: 'adopt', holding: next }
}

export function sameHolding(a: AccountHolding, b: AccountHolding): boolean {
  if (a.kind !== b.kind || a.seq !== b.seq) return false
  return a.kind === 'here' || a.deviceId === (b as typeof a).deviceId
}
