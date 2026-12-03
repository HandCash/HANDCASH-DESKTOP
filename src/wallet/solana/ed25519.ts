/**
 * Pure TypeScript RFC 8032 Ed25519 (Edwards25519) over @noble/hashes SHA-512.
 * MIT-licensed dependency only — keeps the Open BSV licence boundary clean
 * and provides synchronous point decompression for Solana PDA/ATA derivation.
 */
import { sha512 } from '@noble/hashes/sha2.js'
import { concatBytes } from '@noble/hashes/utils.js'

const P = (1n << 255n) - 19n
const L = (1n << 252n) + 27742317777372353535851937790883648493n
const D = 37095705934669439343138083508754565189542113879843219016388785533085940283555n
const D2 = (2n * D) % P
const SQRT_M1 = 19681161376707505956807079304988542015446066515923890162744021073123829784752n
const P_MINUS_5_DIV_8 = (P - 5n) >> 3n

const BX = 15112221349535400772501151409588531511454012693041857206046113283949847762202n
const BY = 46316835694926478169428394003475163141307993866256225615783033603165251855960n

type ExtPoint = { x: bigint; y: bigint; z: bigint; t: bigint }

const mod = (a: bigint, m = P): bigint => {
  const r = a % m
  return r >= 0n ? r : r + m
}

function modPow(base: bigint, exp: bigint, m = P): bigint {
  let res = 1n
  let b = mod(base, m)
  let e = exp
  while (e > 0n) {
    if (e & 1n) res = (res * b) % m
    b = (b * b) % m
    e >>= 1n
  }
  return res
}

const modInv = (a: bigint): bigint => modPow(a, P - 2n, P)

const ZERO: ExtPoint = { x: 0n, y: 1n, z: 1n, t: 0n }
const BASE: ExtPoint = { x: BX, y: BY, z: 1n, t: (BX * BY) % P }

function pointAdd(p1: ExtPoint, p2: ExtPoint): ExtPoint {
  const a = mod((p1.y - p1.x) * (p2.y - p2.x))
  const b = mod((p1.y + p1.x) * (p2.y + p2.x))
  const c = mod(D2 * p1.t * p2.t)
  const d = mod(2n * p1.z * p2.z)
  const e = mod(b - a)
  const f = mod(d - c)
  const g = mod(d + c)
  const h = mod(b + a)
  return {
    x: mod(e * f),
    y: mod(g * h),
    t: mod(e * h),
    z: mod(f * g),
  }
}

function scalarMul(point: ExtPoint, scalar: bigint): ExtPoint {
  let res = ZERO
  let addend = point
  let k = scalar
  while (k > 0n) {
    if (k & 1n) res = pointAdd(res, addend)
    addend = pointAdd(addend, addend)
    k >>= 1n
  }
  return res
}

function pointEqual(p1: ExtPoint, p2: ExtPoint): boolean {
  return mod(p1.x * p2.z) === mod(p2.x * p1.z) && mod(p1.y * p2.z) === mod(p2.y * p1.z)
}

function leBytesToBigInt(bytes: Uint8Array): bigint {
  let out = 0n
  for (let i = bytes.length - 1; i >= 0; i--) {
    out = (out << 8n) | BigInt(bytes[i]!)
  }
  return out
}

function bigIntToLeBytes(value: bigint, length: number): Uint8Array {
  const out = new Uint8Array(length)
  let v = value
  for (let i = 0; i < length; i++) {
    out[i] = Number(v & 0xffn)
    v >>= 8n
  }
  return out
}

function encodePoint(p: ExtPoint): Uint8Array {
  const zInv = modInv(p.z)
  const x = mod(p.x * zInv)
  const y = mod(p.y * zInv)
  const out = bigIntToLeBytes(y, 32)
  if (x & 1n) out[31]! |= 0x80
  return out
}

function decodePoint(bytes: Uint8Array): ExtPoint | null {
  if (bytes.length !== 32) return null
  const sign = (bytes[31]! >> 7) & 1
  const yBytes = bytes.slice()
  yBytes[31]! &= 0x7f
  const y = leBytesToBigInt(yBytes)
  if (y >= P) return null
  const y2 = (y * y) % P
  const u = mod(y2 - 1n)
  const v = mod(D * y2 + 1n)
  const v3 = mod(v * v * v)
  const v7 = mod(v3 * v3 * v)
  let x = mod(u * v3 * modPow(mod(u * v7), P_MINUS_5_DIV_8))
  const vx2 = mod(v * x * x)
  if (vx2 !== u) {
    if (vx2 !== mod(-u)) return null
    x = mod(x * SQRT_M1)
  }
  if (x === 0n && sign === 1) return null
  if ((x & 1n) !== BigInt(sign)) x = mod(-x)
  return { x, y, z: 1n, t: mod(x * y) }
}

function clampScalar(hashPrefix: Uint8Array): bigint {
  const clamped = hashPrefix.slice(0, 32)
  clamped[0]! &= 248
  clamped[31]! &= 127
  clamped[31]! |= 64
  return leBytesToBigInt(clamped)
}

/** Derive the 32-byte Ed25519 public key from a 32-byte seed. */
export function ed25519PublicKey(seed: Uint8Array): Uint8Array {
  if (seed.length !== 32) throw new Error('Ed25519 seed must be 32 bytes')
  const h = sha512(seed)
  const a = clampScalar(h)
  return encodePoint(scalarMul(BASE, a))
}

/** Sign a message deterministically per RFC 8032 using a 32-byte Ed25519 seed. */
export function ed25519Sign(message: Uint8Array, seed: Uint8Array): Uint8Array {
  if (seed.length !== 32) throw new Error('Ed25519 seed must be 32 bytes')
  const h = sha512(seed)
  const a = clampScalar(h)
  const prefix = h.subarray(32, 64)
  const pub = encodePoint(scalarMul(BASE, a))
  const r = mod(leBytesToBigInt(sha512(concatBytes(prefix, message))), L)
  const R = encodePoint(scalarMul(BASE, r))
  const k = mod(leBytesToBigInt(sha512(concatBytes(R, pub, message))), L)
  const s = mod(r + k * a, L)
  return concatBytes(R, bigIntToLeBytes(s, 32))
}

/** Verify an RFC 8032 Ed25519 signature. */
export function ed25519Verify(signature: Uint8Array, message: Uint8Array, publicKey: Uint8Array): boolean {
  if (signature.length !== 64 || publicKey.length !== 32) return false
  const R = decodePoint(signature.subarray(0, 32))
  const A = decodePoint(publicKey)
  if (!R || !A) return false
  const s = leBytesToBigInt(signature.subarray(32, 64))
  if (s >= L) return false
  const k = mod(leBytesToBigInt(sha512(concatBytes(signature.subarray(0, 32), publicKey, message))), L)
  const lhs = scalarMul(BASE, s)
  const rhs = pointAdd(R, scalarMul(A, k))
  return pointEqual(lhs, rhs)
}

/** True when 32 bytes decompress to a valid point on the Ed25519 curve (used by Solana PDA derivation). */
export function isOnEd25519Curve(bytes: Uint8Array): boolean {
  return decodePoint(bytes) !== null
}
