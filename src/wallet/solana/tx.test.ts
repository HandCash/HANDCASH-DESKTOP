import { describe, expect, it } from 'vitest'
import { decodeHex } from '../../meridian/encoding'
import { encodeBase58 } from './base58'
import { ed25519PublicKey, ed25519Verify } from './ed25519'
import { TOKEN_PROGRAM_ID } from './pda'
import { buildSolTransferTx, buildSplTransferTx, encodeCompactU16 } from './tx'

const SEED = decodeHex('9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60')
const PUB = ed25519PublicKey(SEED)
const RECIPIENT = 'vines1vzrYbzLMRdu58ou5XTby4qAqVRLmqo36NKPTg'
const USDC_MINT = 'EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v'
const BLOCKHASH = encodeBase58(new Uint8Array(32).fill(7))

describe('Solana legacy transaction builder', () => {
  it('encodes compact-u16 boundaries', () => {
    expect(Array.from(encodeCompactU16(0))).toEqual([0])
    expect(Array.from(encodeCompactU16(127))).toEqual([0x7f])
    expect(Array.from(encodeCompactU16(128))).toEqual([0x80, 0x01])
    expect(Array.from(encodeCompactU16(16383))).toEqual([0xff, 0x7f])
    expect(Array.from(encodeCompactU16(16384))).toEqual([0x80, 0x80, 0x01])
  })

  it('builds and signs a verifiable SOL SystemProgram transfer', () => {
    const tx = buildSolTransferTx({
      fromSeed: SEED,
      to: RECIPIENT,
      lamports: 1_500_000n,
      recentBlockhash: BLOCKHASH,
    })
    expect(tx.signature.length).toBe(64)
    expect(ed25519Verify(tx.signature, tx.message, PUB)).toBe(true)
    // Serialized wire format: [1] (1 sig) + 64-byte sig + message
    expect(tx.serialized[0]).toBe(1)
    expect(tx.serialized.length).toBe(1 + 64 + tx.message.length)
    // Header: 1 required signature, 0 readonly signed, 1 readonly unsigned (SystemProgram)
    expect(Array.from(tx.message.subarray(0, 3))).toEqual([1, 0, 1])
  })

  it('builds and signs an SPL TransferChecked without ATA creation', () => {
    const tx = buildSplTransferTx({
      fromSeed: SEED,
      to: RECIPIENT,
      mint: USDC_MINT,
      amount: 2_500_000n,
      decimals: 6,
      tokenProgramId: TOKEN_PROGRAM_ID,
      createRecipientAta: false,
      recentBlockhash: BLOCKHASH,
    })
    expect(ed25519Verify(tx.signature, tx.message, PUB)).toBe(true)
    expect(tx.sourceAta).not.toBe(tx.destinationAta)
  })

  it('builds and signs an SPL TransferChecked with CreateAssociatedTokenAccountIdempotent', () => {
    const withoutAta = buildSplTransferTx({
      fromSeed: SEED,
      to: RECIPIENT,
      mint: USDC_MINT,
      amount: 2_500_000n,
      decimals: 6,
      createRecipientAta: false,
      recentBlockhash: BLOCKHASH,
    })
    const withAta = buildSplTransferTx({
      fromSeed: SEED,
      to: RECIPIENT,
      mint: USDC_MINT,
      amount: 2_500_000n,
      decimals: 6,
      createRecipientAta: true,
      recentBlockhash: BLOCKHASH,
    })
    expect(ed25519Verify(withAta.signature, withAta.message, PUB)).toBe(true)
    expect(withAta.message.length).toBeGreaterThan(withoutAta.message.length)
  })
})
