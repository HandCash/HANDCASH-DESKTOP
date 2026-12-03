/**
 * Solana legacy transaction message compilation and Ed25519 signing.
 * Supports SystemProgram SOL transfers, SPL Token / Token-2022 TransferChecked,
 * and Associated Token Account CreateIdempotent.
 */
import { concatBytes } from '@noble/hashes/utils.js'
import { decodeBase58, encodeBase58, solanaPublicKeyBytes } from './base58'
import { ed25519PublicKey, ed25519Sign } from './ed25519'
import {
  ASSOCIATED_TOKEN_PROGRAM_ID,
  SYSTEM_PROGRAM_ID,
  TOKEN_PROGRAM_ID,
  deriveAssociatedTokenAddress,
} from './pda'

export type AccountMeta = {
  pubkey: string
  isSigner: boolean
  isWritable: boolean
}

export type SolanaInstruction = {
  programId: string
  keys: AccountMeta[]
  data: Uint8Array
}

export function encodeCompactU16(value: number): Uint8Array {
  if (!Number.isInteger(value) || value < 0 || value > 0xffff) {
    throw new Error(`Invalid compact-u16 value: ${value}`)
  }
  const out: number[] = []
  let rem = value
  for (;;) {
    let elem = rem & 0x7f
    rem >>= 7
    if (rem === 0) {
      out.push(elem)
      break
    }
    elem |= 0x80
    out.push(elem)
  }
  return Uint8Array.from(out)
}

function encodeU64LE(value: bigint): Uint8Array {
  if (value < 0n || value > 0xffffffffffffffffn) {
    throw new Error('u64 out of range')
  }
  const out = new Uint8Array(8)
  let v = value
  for (let i = 0; i < 8; i++) {
    out[i] = Number(v & 0xffn)
    v >>= 8n
  }
  return out
}

function encodeU32LE(value: number): Uint8Array {
  const out = new Uint8Array(4)
  out[0] = value & 0xff
  out[1] = (value >>> 8) & 0xff
  out[2] = (value >>> 16) & 0xff
  out[3] = (value >>> 24) & 0xff
  return out
}

export function systemTransferInstruction(from: string, to: string, lamports: bigint): SolanaInstruction {
  // SystemInstruction::Transfer = variant index 2 (u32 LE) + lamports (u64 LE)
  const data = concatBytes(encodeU32LE(2), encodeU64LE(lamports))
  return {
    programId: SYSTEM_PROGRAM_ID,
    keys: [
      { pubkey: from, isSigner: true, isWritable: true },
      { pubkey: to, isSigner: false, isWritable: true },
    ],
    data,
  }
}

export function createAssociatedTokenAccountIdempotentInstruction(
  payer: string,
  ata: string,
  owner: string,
  mint: string,
  tokenProgramId: string = TOKEN_PROGRAM_ID,
): SolanaInstruction {
  // AssociatedTokenAccountInstruction::CreateIdempotent = 1
  return {
    programId: ASSOCIATED_TOKEN_PROGRAM_ID,
    keys: [
      { pubkey: payer, isSigner: true, isWritable: true },
      { pubkey: ata, isSigner: false, isWritable: true },
      { pubkey: owner, isSigner: false, isWritable: false },
      { pubkey: mint, isSigner: false, isWritable: false },
      { pubkey: SYSTEM_PROGRAM_ID, isSigner: false, isWritable: false },
      { pubkey: tokenProgramId, isSigner: false, isWritable: false },
    ],
    data: Uint8Array.of(1),
  }
}

export function splTransferCheckedInstruction(
  sourceAta: string,
  mint: string,
  destinationAta: string,
  owner: string,
  amount: bigint,
  decimals: number,
  tokenProgramId: string = TOKEN_PROGRAM_ID,
): SolanaInstruction {
  if (!Number.isInteger(decimals) || decimals < 0 || decimals > 255) {
    throw new Error('Invalid SPL token decimals')
  }
  // TokenInstruction::TransferChecked = 12 (u8) + amount (u64 LE) + decimals (u8)
  const data = concatBytes(Uint8Array.of(12), encodeU64LE(amount), Uint8Array.of(decimals))
  return {
    programId: tokenProgramId,
    keys: [
      { pubkey: sourceAta, isSigner: false, isWritable: true },
      { pubkey: mint, isSigner: false, isWritable: false },
      { pubkey: destinationAta, isSigner: false, isWritable: true },
      { pubkey: owner, isSigner: true, isWritable: false },
    ],
    data,
  }
}

export function compileLegacyMessage(
  feePayer: string,
  recentBlockhash: string,
  instructions: readonly SolanaInstruction[],
): Uint8Array {
  const blockhashBytes = decodeBase58(recentBlockhash)
  if (blockhashBytes.length !== 32) {
    throw new Error('Invalid Solana recentBlockhash')
  }
  const metaMap = new Map<string, { pubkey: string; isSigner: boolean; isWritable: boolean }>()
  const merge = (pubkey: string, isSigner: boolean, isWritable: boolean) => {
    const existing = metaMap.get(pubkey)
    if (!existing) {
      metaMap.set(pubkey, { pubkey, isSigner, isWritable })
    } else {
      existing.isSigner = existing.isSigner || isSigner
      existing.isWritable = existing.isWritable || isWritable
    }
  }

  // Fee payer is always the first writable signer.
  merge(feePayer, true, true)
  for (const ix of instructions) {
    for (const k of ix.keys) merge(k.pubkey, k.isSigner, k.isWritable)
    merge(ix.programId, false, false)
  }

  const writableSigners: string[] = [feePayer]
  const readonlySigners: string[] = []
  const writableNonSigners: string[] = []
  const readonlyNonSigners: string[] = []

  for (const meta of metaMap.values()) {
    if (meta.pubkey === feePayer) continue
    if (meta.isSigner && meta.isWritable) writableSigners.push(meta.pubkey)
    else if (meta.isSigner) readonlySigners.push(meta.pubkey)
    else if (meta.isWritable) writableNonSigners.push(meta.pubkey)
    else readonlyNonSigners.push(meta.pubkey)
  }

  const accountKeys = [
    ...writableSigners,
    ...readonlySigners,
    ...writableNonSigners,
    ...readonlyNonSigners,
  ]
  const indexOf = new Map<string, number>()
  accountKeys.forEach((k, idx) => indexOf.set(k, idx))

  const header = Uint8Array.of(
    writableSigners.length + readonlySigners.length,
    readonlySigners.length,
    readonlyNonSigners.length,
  )

  const keyBytes = accountKeys.map((k) => solanaPublicKeyBytes(k))
  const compiledIxs = instructions.map((ix) => {
    const programIdx = indexOf.get(ix.programId)!
    const accountIndices = Uint8Array.from(ix.keys.map((k) => indexOf.get(k.pubkey)!))
    return concatBytes(
      Uint8Array.of(programIdx),
      encodeCompactU16(accountIndices.length),
      accountIndices,
      encodeCompactU16(ix.data.length),
      ix.data,
    )
  })

  return concatBytes(
    header,
    encodeCompactU16(accountKeys.length),
    ...keyBytes,
    blockhashBytes,
    encodeCompactU16(compiledIxs.length),
    ...compiledIxs,
  )
}

export function signSolanaMessage(messageBytes: Uint8Array, seed: Uint8Array): {
  signature: Uint8Array
  signatureBase58: string
  serialized: Uint8Array
} {
  const signature = ed25519Sign(messageBytes, seed)
  const serialized = concatBytes(encodeCompactU16(1), signature, messageBytes)
  return { signature, signatureBase58: encodeBase58(signature), serialized }
}

export function buildSolTransferTx(args: {
  fromSeed: Uint8Array
  to: string
  lamports: bigint
  recentBlockhash: string
}): { message: Uint8Array; signature: Uint8Array; signatureBase58: string; serialized: Uint8Array } {
  const from = encodeBase58(ed25519PublicKey(args.fromSeed))
  const ix = systemTransferInstruction(from, args.to, args.lamports)
  const message = compileLegacyMessage(from, args.recentBlockhash, [ix])
  const signed = signSolanaMessage(message, args.fromSeed)
  return { message, ...signed }
}

export function buildSplTransferTx(args: {
  fromSeed: Uint8Array
  to: string
  mint: string
  amount: bigint
  decimals: number
  tokenProgramId?: string
  createRecipientAta?: boolean
  recentBlockhash: string
}): {
  message: Uint8Array
  signature: Uint8Array
  signatureBase58: string
  serialized: Uint8Array
  sourceAta: string
  destinationAta: string
} {
  const tokenProgramId = args.tokenProgramId ?? TOKEN_PROGRAM_ID
  const from = encodeBase58(ed25519PublicKey(args.fromSeed))
  const sourceAta = deriveAssociatedTokenAddress(from, args.mint, tokenProgramId)
  const destinationAta = deriveAssociatedTokenAddress(args.to, args.mint, tokenProgramId)
  const instructions: SolanaInstruction[] = []
  if (args.createRecipientAta) {
    instructions.push(
      createAssociatedTokenAccountIdempotentInstruction(
        from,
        destinationAta,
        args.to,
        args.mint,
        tokenProgramId,
      ),
    )
  }
  instructions.push(
    splTransferCheckedInstruction(
      sourceAta,
      args.mint,
      destinationAta,
      from,
      args.amount,
      args.decimals,
      tokenProgramId,
    ),
  )
  const message = compileLegacyMessage(from, args.recentBlockhash, instructions)
  const signed = signSolanaMessage(message, args.fromSeed)
  return { message, ...signed, sourceAta, destinationAta }
}
