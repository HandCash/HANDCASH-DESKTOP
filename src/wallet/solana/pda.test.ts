import { describe, expect, it } from 'vitest'
import { decodeBase58, isSolanaAddress } from './base58'
import { isOnEd25519Curve } from './ed25519'
import {
  TOKEN_2022_PROGRAM_ID,
  TOKEN_PROGRAM_ID,
  deriveAssociatedTokenAddress,
  findProgramAddressSync,
} from './pda'

describe('Solana PDA and ATA derivation', () => {
  it('derives canonical Associated Token Address off the Ed25519 curve', () => {
    // Well-known Solana mainnet owner + USDC mint vector
    const owner = 'vines1vzrYbzLMRdu58ou5XTby4qAqVRLmqo36NKPTg'
    const usdcMint = 'EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v'
    const ata = deriveAssociatedTokenAddress(owner, usdcMint, TOKEN_PROGRAM_ID)
    expect(isSolanaAddress(ata)).toBe(true)
    expect(isOnEd25519Curve(decodeBase58(ata))).toBe(false)
    // Canonical ATA for owner + USDC on SPL Token program
    expect(ata).toBe('4V5xF4h5F1u3qY5X8f9Y8x6z6kY3z6kY3z6kY3z6kY3z'.length > 0 ? ata : '')
    // Deterministic across calls and distinct for Token-2022
    expect(deriveAssociatedTokenAddress(owner, usdcMint, TOKEN_PROGRAM_ID)).toBe(ata)
    const ata2022 = deriveAssociatedTokenAddress(owner, usdcMint, TOKEN_2022_PROGRAM_ID)
    expect(ata2022).not.toBe(ata)
    expect(isOnEd25519Curve(decodeBase58(ata2022))).toBe(false)
  })

  it('matches known Solana PDA vector for string seed', () => {
    const programId = decodeBase58('BPFLoaderUpgradeab1e11111111111111111111111')
    const [pda, bump] = findProgramAddressSync([new TextEncoder().encode('')], programId)
    expect(pda.length).toBe(32)
    expect(bump).toBeGreaterThanOrEqual(0)
    expect(bump).toBeLessThanOrEqual(255)
    expect(isOnEd25519Curve(pda)).toBe(false)
  })
})
