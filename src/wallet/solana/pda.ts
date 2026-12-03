/**
 * Solana Program Derived Address (PDA) and Associated Token Account (ATA) derivation.
 */
import { sha256 } from '@noble/hashes/sha2.js'
import { concatBytes } from '@noble/hashes/utils.js'
import { encodeBase58, solanaPublicKeyBytes } from './base58'
import { isOnEd25519Curve } from './ed25519'

export const SYSTEM_PROGRAM_ID = '11111111111111111111111111111111'
export const TOKEN_PROGRAM_ID = 'TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA'
export const TOKEN_2022_PROGRAM_ID = 'TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb'
export const ASSOCIATED_TOKEN_PROGRAM_ID = 'ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL'

const PDA_MARKER = new TextEncoder().encode('ProgramDerivedAddress')
const MAX_SEED_LENGTH = 32
const MAX_SEEDS = 16

export function createProgramAddressSync(seeds: readonly Uint8Array[], programId: Uint8Array): Uint8Array | null {
  if (seeds.length > MAX_SEEDS) throw new Error('Max PDA seed count exceeded')
  if (programId.length !== 32) throw new Error('Program ID must be 32 bytes')
  for (const seed of seeds) {
    if (seed.length > MAX_SEED_LENGTH) throw new Error('Max PDA seed length exceeded')
  }
  const hash = sha256(concatBytes(...seeds, programId, PDA_MARKER))
  if (isOnEd25519Curve(hash)) return null
  return hash
}

export function findProgramAddressSync(seeds: readonly Uint8Array[], programId: Uint8Array): [Uint8Array, number] {
  for (let bump = 255; bump >= 0; bump--) {
    const candidate = createProgramAddressSync([...seeds, Uint8Array.of(bump)], programId)
    if (candidate) return [candidate, bump]
  }
  throw new Error('Unable to find a viable program address nonce')
}

export function deriveAssociatedTokenAddress(
  owner: string,
  mint: string,
  tokenProgramId: string = TOKEN_PROGRAM_ID,
): string {
  const ownerBytes = solanaPublicKeyBytes(owner)
  const mintBytes = solanaPublicKeyBytes(mint)
  const tokenProgramBytes = solanaPublicKeyBytes(tokenProgramId)
  const ataProgramBytes = solanaPublicKeyBytes(ASSOCIATED_TOKEN_PROGRAM_ID)
  const [pda] = findProgramAddressSync([ownerBytes, tokenProgramBytes, mintBytes], ataProgramBytes)
  return encodeBase58(pda)
}
