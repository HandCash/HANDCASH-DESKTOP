/**
 * Canonical Bitcoin/Solana Base58 encoding and address validation.
 */
const ALPHABET = '123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz'
const ALPHABET_MAP = new Map<string, number>()
for (let i = 0; i < ALPHABET.length; i++) ALPHABET_MAP.set(ALPHABET[i]!, i)

export function encodeBase58(bytes: Uint8Array): string {
  if (bytes.length === 0) return ''
  let zeros = 0
  while (zeros < bytes.length && bytes[zeros] === 0) zeros++
  const digits = [0]
  for (let i = zeros; i < bytes.length; i++) {
    let carry = bytes[i]!
    for (let j = 0; j < digits.length; j++) {
      carry += digits[j]! << 8
      digits[j] = carry % 58
      carry = (carry / 58) | 0
    }
    while (carry > 0) {
      digits.push(carry % 58)
      carry = (carry / 58) | 0
    }
  }
  let out = '1'.repeat(zeros)
  for (let i = digits.length - 1; i >= 0; i--) {
    if (i === digits.length - 1 && digits[i] === 0 && zeros === bytes.length) continue
    out += ALPHABET[digits[i]!]!
  }
  return out
}

export function decodeBase58(input: string): Uint8Array {
  if (typeof input !== 'string' || input.length === 0) {
    throw new Error('Invalid Base58 string')
  }
  let zeros = 0
  while (zeros < input.length && input[zeros] === '1') zeros++
  const bytes = [0]
  for (let i = zeros; i < input.length; i++) {
    const value = ALPHABET_MAP.get(input[i]!)
    if (value === undefined) throw new Error('Invalid Base58 character')
    let carry = value
    for (let j = 0; j < bytes.length; j++) {
      carry += bytes[j]! * 58
      bytes[j] = carry & 0xff
      carry >>= 8
    }
    while (carry > 0) {
      bytes.push(carry & 0xff)
      carry >>= 8
    }
  }
  const trimmed = bytes.length === 1 && bytes[0] === 0 && zeros === input.length ? [] : bytes
  const out = new Uint8Array(zeros + trimmed.length)
  for (let i = 0; i < trimmed.length; i++) {
    out[zeros + i] = trimmed[trimmed.length - 1 - i]!
  }
  return out
}

/** True when `value` is a canonical Base58-encoded 32-byte Solana public key / address. */
export function isSolanaAddress(value: unknown): value is string {
  if (typeof value !== 'string') return false
  const trimmed = value.trim()
  if (trimmed.length < 32 || trimmed.length > 44) return false
  try {
    const bytes = decodeBase58(trimmed)
    return bytes.length === 32 && encodeBase58(bytes) === trimmed
  } catch {
    return false
  }
}

export function assertSolanaAddress(value: unknown): string {
  if (!isSolanaAddress(value)) {
    throw new Error('Invalid Solana address')
  }
  return value.trim()
}

export function solanaPublicKeyBytes(address: string): Uint8Array {
  return decodeBase58(assertSolanaAddress(address))
}
