/**
 * Time-windowed / loaned 1-sat capability descriptors, prepared Bitcoin
 * `nLockTime` return transactions, validation helpers, and strict
 * settled-vs-proposal status typing.
 *
 * Standalone pure module: never broadcasts, never mutates Toolbox IndexedDB,
 * and never overclaims enforcement guarantees (`cooperative-return` vs
 * `multisig-refund` vs `covenant-enforced`).
 */
import {
  LockingScript,
  P2PKH,
  PrivateKey,
  Transaction,
  TransactionSignature,
  UnlockingScript,
} from '@bsv/sdk'
import {
  evidenceSigningPreimage,
  isValidIdentityKey,
  isValidTxid,
  parseOutpoint,
  sha256Hex,
  signEvidencePreimage,
  verifyEvidenceSignature,
  type EvidenceSignature,
  type SettlementEvidenceState,
  type SignEvidenceOptions,
} from './evidenceBundle'
import { errorText } from './errorText'
import { inputScriptValid } from './txInputs'

export const TIMED_CAPABILITY_VERSION = 1 as const

/**
 * Bitcoin consensus `nLockTime` split:
 * - `1 .. 499_999_999`  => block height
 * - `500_000_000 .. 0xffffffff` => Unix timestamp in seconds
 */
export const LOCKTIME_TIMESTAMP_THRESHOLD = 500_000_000
export const MAX_LOCKTIME = 0xffffffff
/** Non-final `nSequence` required so Bitcoin consensus enforces `nLockTime`. */
export const NON_FINAL_SEQUENCE = 0xfffffffe
export const FINAL_SEQUENCE = 0xffffffff

export const RETURN_TX_SIGHASH_FLEXIBLE =
  TransactionSignature.SIGHASH_SINGLE |
  TransactionSignature.SIGHASH_ANYONECANPAY |
  TransactionSignature.SIGHASH_FORKID

export const RETURN_TX_SIGHASH_ALL =
  TransactionSignature.SIGHASH_ALL | TransactionSignature.SIGHASH_FORKID

export type CapabilityLockTimeKind = 'block-height' | 'unix-seconds'

export type CapabilityEnforcementMode =
  | 'cooperative-return'
  | 'multisig-refund'
  | 'covenant-enforced'

export type CapabilityReturnFeeMode =
  | 'sighash-single-anyonecanpay'
  | 'pre-funded-all'

export type TimedCapabilityDescriptor = {
  v: typeof TIMED_CAPABILITY_VERSION
  capabilityId: string
  assetOrigin: string
  /** Held 1-sat outpoint during the loan (`<txid>_<vout>`), or null while still a pre-funding proposal. */
  loanOutpoint: string | null
  grantorIdentityKey: string
  granteeIdentityKey: string
  scopes: string[]
  validFrom: number
  returnAt: number
  lockTimeKind: CapabilityLockTimeKind
  /** Grantor's destination locking script (typically a fresh BRC-29 P2PKH output) for the returned 1 sat. */
  returnLockingScriptHex: string
  enforcementMode: CapabilityEnforcementMode
  returnFeeMode: CapabilityReturnFeeMode
  createdAt: number
}

export type SignedTimedCapability = {
  descriptor: TimedCapabilityDescriptor
  descriptorHash: string
  grantorSignature: EvidenceSignature
  granteeSignature?: EvidenceSignature
}

export type PreparedReturnTransaction = {
  v: typeof TIMED_CAPABILITY_VERSION
  capabilityId: string
  descriptorHash: string
  loanOutpoint: string
  returnLockingScriptHex: string
  lockTime: number
  lockTimeKind: CapabilityLockTimeKind
  feeMode: CapabilityReturnFeeMode
  rawTxHex: string
  /** Template txid (for `sighash-single-anyonecanpay`, attaching fee inputs creates a new final broadcast txid). */
  txid: string
  preparedAt: number
}

export type ChainTipSnapshot = {
  blockHeight?: number
  medianTimePastSec?: number
}

/**
 * Discriminated union separating proposals from mutually agreed, unconfirmed,
 * header-settled, mature, returned, breached, and expired states.
 */
export type CapabilityLifecycleStatus =
  | {
      phase: 'proposal'
      settled: false
      agreed: false
      reason: string
    }
  | {
      phase: 'agreed-unfunded'
      settled: false
      agreed: true
    }
  | {
      phase: 'expired-unfunded'
      settled: false
      agreed: boolean
      expiredSince: number
    }
  | {
      phase: 'active-unconfirmed'
      settled: false
      agreed: true
      loanTxid: string
      remainingWindow: number | null
    }
  | {
      phase: 'active-settled'
      settled: true
      agreed: true
      loanTxid: string
      settledHeight: number
      remainingWindow: number | null
    }
  | {
      phase: 'return-mature'
      settled: boolean
      agreed: true
      loanTxid: string
      matureSince: number
      returnTxReady: boolean
    }
  | {
      phase: 'returned'
      settled: boolean
      agreed: true
      returnTxid: string
      returnHeight?: number
    }
  | {
      phase: 'breached'
      settled: false
      agreed: true
      loanTxid: string
      competingTxid: string
      reason: string
    }

export type ReturnTxValidationResult = {
  valid: boolean
  lockTimeValid: boolean
  sequenceEnforcesLockTime: boolean
  outpointMatches: boolean
  returnOutputMatches: boolean
  scriptChecked: boolean
  scriptValid: boolean | null
  errors: string[]
}

export type AgentCapabilityView = {
  readOnly: true
  agentId: string
  capabilityId: string
  descriptorHash: string
  assetOrigin: string
  loanOutpoint: string | null
  grantorIdentityKey: string
  granteeIdentityKey: string
  scopes: string[]
  enforcementMode: CapabilityEnforcementMode
  returnFeeMode: CapabilityReturnFeeMode
  validFrom: number
  returnAt: number
  lockTimeKind: CapabilityLockTimeKind
  status: CapabilityLifecycleStatus
  canBroadcastReturnNow: boolean
}

function normalizeHexLower(value: string): string {
  return value.trim().toLowerCase()
}

function toPrivateKey(key: PrivateKey | string): PrivateKey {
  return typeof key === 'string' ? PrivateKey.fromHex(key.trim()) : key
}

/** Classify a Bitcoin `nLockTime` integer according to consensus rules. */
export function classifyLockTimeKind(lockTime: number): CapabilityLockTimeKind | null {
  if (!Number.isSafeInteger(lockTime) || lockTime <= 0 || lockTime > MAX_LOCKTIME) {
    return null
  }
  return lockTime < LOCKTIME_TIMESTAMP_THRESHOLD ? 'block-height' : 'unix-seconds'
}

export function validateTimedCapabilityDescriptor(
  descriptor: TimedCapabilityDescriptor,
): { valid: boolean; errors: string[] } {
  const errors: string[] = []
  if (descriptor.v !== TIMED_CAPABILITY_VERSION) {
    errors.push('unsupported timed capability version')
  }
  if (!descriptor.capabilityId?.trim()) {
    errors.push('capabilityId is required')
  }
  if (!parseOutpoint(descriptor.assetOrigin)) {
    errors.push('assetOrigin must be a valid <txid>_<vout> outpoint')
  }
  if (descriptor.loanOutpoint !== null && !parseOutpoint(descriptor.loanOutpoint)) {
    errors.push('loanOutpoint must be null or a valid <txid>_<vout> outpoint')
  }
  if (!isValidIdentityKey(descriptor.grantorIdentityKey)) {
    errors.push('grantorIdentityKey is invalid')
  }
  if (!isValidIdentityKey(descriptor.granteeIdentityKey)) {
    errors.push('granteeIdentityKey is invalid')
  }
  if (!Array.isArray(descriptor.scopes) || descriptor.scopes.length === 0) {
    errors.push('scopes must contain at least one capability scope')
  } else if (descriptor.scopes.some((s) => typeof s !== 'string' || !s.trim())) {
    errors.push('scopes must be non-empty strings')
  }
  const inferredKind = classifyLockTimeKind(descriptor.returnAt)
  if (!inferredKind) {
    errors.push('returnAt must be a valid positive uint32 Bitcoin nLockTime')
  } else if (inferredKind !== descriptor.lockTimeKind) {
    errors.push(
      `returnAt (${descriptor.returnAt}) is ${inferredKind} but descriptor declares ${descriptor.lockTimeKind}`,
    )
  }
  if (!Number.isSafeInteger(descriptor.validFrom) || descriptor.validFrom < 0) {
    errors.push('validFrom must be a non-negative integer')
  } else if (descriptor.validFrom >= descriptor.returnAt) {
    errors.push('validFrom must be strictly less than returnAt')
  }
  if (
    !/^[0-9a-f]+$/i.test(descriptor.returnLockingScriptHex) ||
    descriptor.returnLockingScriptHex.length < 2 ||
    descriptor.returnLockingScriptHex.length % 2 !== 0
  ) {
    errors.push('returnLockingScriptHex must be non-empty valid hex')
  }
  if (!Number.isSafeInteger(descriptor.createdAt) || descriptor.createdAt < 0) {
    errors.push('createdAt must be a non-negative integer')
  }
  return { valid: errors.length === 0, errors }
}

function normalizeDescriptor(descriptor: TimedCapabilityDescriptor): TimedCapabilityDescriptor {
  const normalized: TimedCapabilityDescriptor = {
    v: TIMED_CAPABILITY_VERSION,
    capabilityId: descriptor.capabilityId.trim(),
    assetOrigin: normalizeHexLower(descriptor.assetOrigin),
    loanOutpoint: descriptor.loanOutpoint ? normalizeHexLower(descriptor.loanOutpoint) : null,
    grantorIdentityKey: normalizeHexLower(descriptor.grantorIdentityKey),
    granteeIdentityKey: normalizeHexLower(descriptor.granteeIdentityKey),
    scopes: Array.from(new Set(descriptor.scopes.map((s) => s.trim()).filter(Boolean))).sort(),
    validFrom: descriptor.validFrom,
    returnAt: descriptor.returnAt,
    lockTimeKind: descriptor.lockTimeKind,
    returnLockingScriptHex: normalizeHexLower(descriptor.returnLockingScriptHex),
    enforcementMode: descriptor.enforcementMode,
    returnFeeMode: descriptor.returnFeeMode,
    createdAt: descriptor.createdAt,
  }
  const check = validateTimedCapabilityDescriptor(normalized)
  if (!check.valid) {
    throw new Error(`Invalid timed capability descriptor: ${check.errors.join('; ')}`)
  }
  return normalized
}

export function createTimedCapabilityProposal(
  descriptor: TimedCapabilityDescriptor,
  grantorSign: Omit<SignEvidenceOptions, 'role'>,
): SignedTimedCapability {
  const normalized = normalizeDescriptor(descriptor)
  const preimage = evidenceSigningPreimage('timed-capability', normalized)
  const descriptorHash = sha256Hex(preimage)
  const grantorSignature = signEvidencePreimage(preimage, {
    ...grantorSign,
    role: 'grantor',
    keyID: grantorSign.keyID ?? `capability:${normalized.capabilityId}`,
  })
  if (normalizeHexLower(grantorSignature.signer.identityKey) !== normalized.grantorIdentityKey) {
    throw new Error('grantor signing key does not match descriptor.grantorIdentityKey')
  }
  return {
    descriptor: normalized,
    descriptorHash,
    grantorSignature,
  }
}

export function acceptTimedCapabilityProposal(
  proposal: SignedTimedCapability,
  granteeSign: Omit<SignEvidenceOptions, 'role'>,
): SignedTimedCapability {
  const check = verifyTimedCapability(proposal)
  if (!check.descriptorValid || !check.grantorValid) {
    throw new Error(`Cannot accept invalid capability proposal: ${check.errors.join('; ')}`)
  }
  const preimage = evidenceSigningPreimage('timed-capability', proposal.descriptor)
  const granteeSignature = signEvidencePreimage(preimage, {
    ...granteeSign,
    role: 'grantee',
    keyID: granteeSign.keyID ?? `capability:${proposal.descriptor.capabilityId}`,
  })
  if (
    normalizeHexLower(granteeSignature.signer.identityKey) !==
    normalizeHexLower(proposal.descriptor.granteeIdentityKey)
  ) {
    throw new Error('grantee signing key does not match descriptor.granteeIdentityKey')
  }
  return {
    ...proposal,
    granteeSignature,
  }
}

export function verifyTimedCapability(cap: SignedTimedCapability): {
  valid: boolean
  descriptorValid: boolean
  grantorValid: boolean
  granteeValid: boolean
  mutuallyAgreed: boolean
  errors: string[]
} {
  const descCheck = validateTimedCapabilityDescriptor(cap.descriptor)
  const errors = [...descCheck.errors]
  let preimage = ''
  let hashMatches = false
  try {
    preimage = evidenceSigningPreimage('timed-capability', cap.descriptor)
    hashMatches = normalizeHexLower(cap.descriptorHash) === sha256Hex(preimage)
    if (!hashMatches) errors.push('descriptorHash mismatch')
  } catch (err) {
    errors.push(`descriptor canonicalization failed: ${errorText(err)}`)
  }

  let grantorValid = false
  if (preimage) {
    const res = verifyEvidenceSignature(cap.grantorSignature, preimage, {
      expectedRole: 'grantor',
      expectedIdentityKey: cap.descriptor.grantorIdentityKey,
    })
    grantorValid = res.valid
    if (!res.valid) errors.push(`grantor signature invalid: ${res.reason}`)
  }

  let granteeValid = false
  if (cap.granteeSignature && preimage) {
    const res = verifyEvidenceSignature(cap.granteeSignature, preimage, {
      expectedRole: 'grantee',
      expectedIdentityKey: cap.descriptor.granteeIdentityKey,
    })
    granteeValid = res.valid
    if (!res.valid) errors.push(`grantee signature invalid: ${res.reason}`)
  }

  const descriptorValid = descCheck.valid && hashMatches
  const mutuallyAgreed = descriptorValid && grantorValid && granteeValid
  return {
    valid: errors.length === 0,
    descriptorValid,
    grantorValid,
    granteeValid,
    mutuallyAgreed,
    errors,
  }
}

/**
 * Prepare a Bitcoin `nLockTime` return transaction spending the loaned 1-sat
 * output at `vin 0` back to `descriptor.returnLockingScriptHex` at `vout 0`.
 */
export async function prepareTimedReturnTx(args: {
  capability: SignedTimedCapability
  loanSourceTx: Transaction
  loanVout: number
  granteePrivateKey: PrivateKey | string
  feeInput?: {
    sourceTransaction: Transaction
    sourceOutputIndex: number
    privateKey: PrivateKey | string
    changeLockingScriptHex?: string
    feeSatoshis?: number
  }
  preparedAt?: number
}): Promise<PreparedReturnTransaction> {
  const capCheck = verifyTimedCapability(args.capability)
  if (!capCheck.mutuallyAgreed) {
    throw new Error(
      `Cannot prepare return tx for non-agreed capability: ${capCheck.errors.join('; ') || 'missing grantee signature'}`,
    )
  }
  const { descriptor } = args.capability
  const sourceTxid = args.loanSourceTx.id('hex').toLowerCase()
  const actualOutpoint = `${sourceTxid}_${args.loanVout}`
  if (descriptor.loanOutpoint && descriptor.loanOutpoint !== actualOutpoint) {
    throw new Error(
      `loanSourceTx outpoint (${actualOutpoint}) does not match descriptor.loanOutpoint (${descriptor.loanOutpoint})`,
    )
  }
  const sourceOut = args.loanSourceTx.outputs[args.loanVout]
  if (!sourceOut || sourceOut.satoshis !== 1 || !sourceOut.lockingScript) {
    throw new Error('loan source output must exist and hold exactly 1 satoshi')
  }

  const granteeKey = toPrivateKey(args.granteePrivateKey)
  const flexible = descriptor.returnFeeMode === 'sighash-single-anyonecanpay'
  if (!flexible && !args.feeInput) {
    throw new Error('pre-funded-all returnFeeMode requires feeInput')
  }

  const tx = new Transaction(1, [], [], descriptor.returnAt)
  tx.addInput({
    sourceTransaction: args.loanSourceTx,
    sourceOutputIndex: args.loanVout,
    sequence: NON_FINAL_SEQUENCE,
    unlockingScriptTemplate: new P2PKH().unlock(
      granteeKey,
      flexible ? 'single' : 'all',
      flexible,
      1,
      sourceOut.lockingScript,
    ),
  })
  tx.addOutput({
    satoshis: 1,
    lockingScript: LockingScript.fromHex(descriptor.returnLockingScriptHex),
  })

  if (args.feeInput) {
    const feeOut = args.feeInput.sourceTransaction.outputs[args.feeInput.sourceOutputIndex]
    if (!feeOut || typeof feeOut.satoshis !== 'number' || !feeOut.lockingScript) {
      throw new Error('feeInput source output is missing')
    }
    const feeKey = toPrivateKey(args.feeInput.privateKey)
    tx.addInput({
      sourceTransaction: args.feeInput.sourceTransaction,
      sourceOutputIndex: args.feeInput.sourceOutputIndex,
      sequence: NON_FINAL_SEQUENCE,
      unlockingScriptTemplate: new P2PKH().unlock(
        feeKey,
        'all',
        false,
        feeOut.satoshis,
        feeOut.lockingScript,
      ),
    })
    const feeSats = args.feeInput.feeSatoshis ?? 1
    const changeSats = feeOut.satoshis - feeSats
    if (changeSats < 0) {
      throw new Error('feeInput satoshis are insufficient for feeSatoshis')
    }
    if (changeSats > 0 && args.feeInput.changeLockingScriptHex) {
      tx.addOutput({
        satoshis: changeSats,
        lockingScript: LockingScript.fromHex(args.feeInput.changeLockingScriptHex),
      })
    }
  }

  await tx.sign()

  return {
    v: TIMED_CAPABILITY_VERSION,
    capabilityId: descriptor.capabilityId,
    descriptorHash: args.capability.descriptorHash,
    loanOutpoint: actualOutpoint,
    returnLockingScriptHex: descriptor.returnLockingScriptHex,
    lockTime: descriptor.returnAt,
    lockTimeKind: descriptor.lockTimeKind,
    feeMode: descriptor.returnFeeMode,
    rawTxHex: tx.toHex(),
    txid: tx.id('hex').toLowerCase(),
    preparedAt: args.preparedAt ?? Date.now(),
  }
}

/**
 * Attach a grantor-funded fee input (`vin 1`) and change output (`vout 1`) to a
 * `sighash-single-anyonecanpay` prepared return transaction at maturity without
 * needing the grantee's private key. Vin 0's signature and 1-sat FIFO continuity
 * remain intact.
 */
export async function attachFeeToPreparedReturnTx(args: {
  prepared: PreparedReturnTransaction
  loanSourceTx: Transaction
  loanVout: number
  feeSourceTx: Transaction
  feeVout: number
  feePrivateKey: PrivateKey | string
  changeLockingScriptHex?: string
  feeSatoshis: number
}): Promise<{ rawTxHex: string; txid: string; tx: Transaction }> {
  if (args.prepared.feeMode !== 'sighash-single-anyonecanpay') {
    throw new Error('Only sighash-single-anyonecanpay return transactions accept appended fee inputs')
  }
  const base = Transaction.fromHex(args.prepared.rawTxHex)
  const baseVin0 = base.inputs[0]
  const baseVout0 = base.outputs[0]
  if (!baseVin0?.unlockingScript || !baseVout0) {
    throw new Error('Prepared return transaction is missing signed vin 0 or vout 0')
  }
  const feeOut = args.feeSourceTx.outputs[args.feeVout]
  if (!feeOut || typeof feeOut.satoshis !== 'number' || !feeOut.lockingScript) {
    throw new Error('feeSourceTx output is missing')
  }
  const changeSats = feeOut.satoshis - args.feeSatoshis
  if (changeSats < 0) {
    throw new Error('feeSourceTx output is smaller than feeSatoshis')
  }

  const tx = new Transaction(base.version, [], [], base.lockTime)
  // Preserve vin 0's existing grantee unlocking script verbatim (no re-signing).
  tx.addInput({
    sourceTransaction: args.loanSourceTx,
    sourceOutputIndex: args.loanVout,
    sequence: baseVin0.sequence ?? NON_FINAL_SEQUENCE,
    unlockingScript: UnlockingScript.fromHex(baseVin0.unlockingScript.toHex()),
  })
  const feeKey = toPrivateKey(args.feePrivateKey)
  tx.addInput({
    sourceTransaction: args.feeSourceTx,
    sourceOutputIndex: args.feeVout,
    sequence: NON_FINAL_SEQUENCE,
    unlockingScriptTemplate: new P2PKH().unlock(
      feeKey,
      'all',
      false,
      feeOut.satoshis,
      feeOut.lockingScript,
    ),
  })
  tx.addOutput({
    satoshis: baseVout0.satoshis,
    lockingScript: baseVout0.lockingScript,
  })
  if (changeSats > 0 && args.changeLockingScriptHex) {
    tx.addOutput({
      satoshis: changeSats,
      lockingScript: LockingScript.fromHex(args.changeLockingScriptHex),
    })
  }

  // Sign only vin 1 (vin 0 has no unlockingScriptTemplate so tx.sign leaves it intact).
  await tx.sign()
  if (!inputScriptValid(tx, 0)) {
    throw new Error('Appending fee invalidated vin 0 return signature')
  }
  if (!inputScriptValid(tx, 1)) {
    throw new Error('Fee input vin 1 failed script validation')
  }
  return {
    rawTxHex: tx.toHex(),
    txid: tx.id('hex').toLowerCase(),
    tx,
  }
}

/**
 * Fail-closed validation of a prepared `nLockTime` return transaction against
 * its capability descriptor (and optionally real script execution against `loanSourceTx`).
 */
export function validatePreparedReturnTx(args: {
  prepared: PreparedReturnTransaction
  capability: SignedTimedCapability
  loanSourceTx?: Transaction
}): ReturnTxValidationResult {
  const errors: string[] = []
  let lockTimeValid = false
  let sequenceEnforcesLockTime = false
  let outpointMatches = false
  let returnOutputMatches = false
  let scriptChecked = false
  let scriptValid: boolean | null = null

  const { descriptor } = args.capability
  if (args.prepared.v !== TIMED_CAPABILITY_VERSION) {
    errors.push('unsupported prepared return tx version')
  }
  if (args.prepared.capabilityId !== descriptor.capabilityId) {
    errors.push('prepared return tx capabilityId mismatch')
  }
  if (normalizeHexLower(args.prepared.descriptorHash) !== normalizeHexLower(args.capability.descriptorHash)) {
    errors.push('prepared return tx descriptorHash mismatch')
  }

  let tx: Transaction | null = null
  try {
    tx = Transaction.fromHex(args.prepared.rawTxHex)
  } catch (err) {
    errors.push(`unparseable rawTxHex: ${errorText(err)}`)
  }

  if (tx) {
    const inferredKind = classifyLockTimeKind(tx.lockTime)
    lockTimeValid =
      tx.lockTime === descriptor.returnAt &&
      tx.lockTime === args.prepared.lockTime &&
      inferredKind === descriptor.lockTimeKind
    if (!lockTimeValid) {
      errors.push(
        `tx.lockTime (${tx.lockTime}) does not match descriptor.returnAt (${descriptor.returnAt}, ${descriptor.lockTimeKind})`,
      )
    }

    const vin0 = tx.inputs[0]
    if (!vin0) {
      errors.push('return transaction has no inputs')
    } else {
      // Bitcoin consensus ignores nLockTime if ALL inputs have sequence === 0xffffffff.
      sequenceEnforcesLockTime = tx.inputs.some(
        (inp) => (inp.sequence ?? FINAL_SEQUENCE) < FINAL_SEQUENCE,
      )
      if (!sequenceEnforcesLockTime) {
        errors.push('return transaction has all final sequences (0xffffffff); nLockTime would not be enforced')
      }
      const actualVin0 = `${String(vin0.sourceTXID ?? '').toLowerCase()}_${vin0.sourceOutputIndex}`
      const expectedOutpoint = descriptor.loanOutpoint ?? normalizeHexLower(args.prepared.loanOutpoint)
      outpointMatches =
        actualVin0 === normalizeHexLower(expectedOutpoint) &&
        actualVin0 === normalizeHexLower(args.prepared.loanOutpoint)
      if (!outpointMatches) {
        errors.push(`vin 0 (${actualVin0}) does not spend loanOutpoint (${expectedOutpoint})`)
      }
      if (!vin0.unlockingScript || vin0.unlockingScript.toBinary().length === 0) {
        errors.push('vin 0 is missing an unlocking script')
      }
    }

    const vout0 = tx.outputs[0]
    if (!vout0 || !vout0.lockingScript) {
      errors.push('return transaction has no output 0')
    } else {
      const actualScript = vout0.lockingScript.toHex().toLowerCase()
      const expectedScript = normalizeHexLower(descriptor.returnLockingScriptHex)
      returnOutputMatches = vout0.satoshis === 1 && actualScript === expectedScript
      if (!returnOutputMatches) {
        errors.push('vout 0 must pay exactly 1 satoshi to descriptor.returnLockingScriptHex')
      }
    }

    if (args.loanSourceTx && vin0) {
      const sourceTxid = args.loanSourceTx.id('hex').toLowerCase()
      const parsedLoan = parseOutpoint(args.prepared.loanOutpoint)
      if (!parsedLoan || parsedLoan.txid !== sourceTxid) {
        scriptChecked = true
        scriptValid = false
        errors.push('loanSourceTx txid does not match prepared loanOutpoint')
      } else {
        const sourceOut = args.loanSourceTx.outputs[parsedLoan.vout]
        if (!sourceOut || sourceOut.satoshis !== 1) {
          scriptChecked = true
          scriptValid = false
          errors.push('loanSourceTx output is missing or not 1 satoshi')
        } else {
          vin0.sourceTransaction = args.loanSourceTx
          scriptChecked = true
          scriptValid = inputScriptValid(tx, 0)
          if (!scriptValid) {
            errors.push('vin 0 unlocking script failed secp256k1/Script verification')
          }
        }
      }
    }
  }

  return {
    valid: errors.length === 0,
    lockTimeValid,
    sequenceEnforcesLockTime,
    outpointMatches,
    returnOutputMatches,
    scriptChecked,
    scriptValid,
    errors,
  }
}

/**
 * Check whether a Bitcoin `nLockTime` has matured against a chain tip snapshot.
 * Fails closed when the required tip metric (height or MTP) is unavailable.
 */
export function isReturnTxMature(
  lockTime: number,
  lockTimeKind: CapabilityLockTimeKind,
  chainTip?: ChainTipSnapshot,
): { mature: boolean; current: number | null; reason: string | null } {
  const inferred = classifyLockTimeKind(lockTime)
  if (!inferred || inferred !== lockTimeKind) {
    return { mature: false, current: null, reason: 'invalid lockTime for lockTimeKind' }
  }
  if (lockTimeKind === 'block-height') {
    const h = chainTip?.blockHeight
    if (typeof h !== 'number' || !Number.isSafeInteger(h) || h < 0) {
      return { mature: false, current: null, reason: 'blockHeight unavailable' }
    }
    return {
      mature: h >= lockTime,
      current: h,
      reason: h >= lockTime ? null : `block height ${h} < returnAt ${lockTime}`,
    }
  }
  const mtp = chainTip?.medianTimePastSec
  if (typeof mtp !== 'number' || !Number.isSafeInteger(mtp) || mtp < 0) {
    return { mature: false, current: null, reason: 'medianTimePastSec unavailable' }
  }
  return {
    mature: mtp >= lockTime,
    current: mtp,
    reason: mtp >= lockTime ? null : `medianTimePast ${mtp} < returnAt ${lockTime}`,
  }
}

/**
 * Pure deterministic status classifier separating proposals, agreed-unfunded,
 * active unconfirmed cheques, header-settled loans, mature returns, returned,
 * and breached capabilities.
 */
export function evaluateCapabilityStatus(args: {
  capability: SignedTimedCapability
  loanSettlement?: SettlementEvidenceState
  returnSettlement?: SettlementEvidenceState
  competingSpendTxid?: string
  preparedReturn?: PreparedReturnTransaction | null
  chainTip?: ChainTipSnapshot
}): CapabilityLifecycleStatus {
  const capCheck = verifyTimedCapability(args.capability)
  const { descriptor } = args.capability

  if (!capCheck.descriptorValid || !capCheck.grantorValid) {
    return {
      phase: 'proposal',
      settled: false,
      agreed: false,
      reason: capCheck.errors.join('; ') || 'invalid capability proposal',
    }
  }

  const maturity = isReturnTxMature(descriptor.returnAt, descriptor.lockTimeKind, args.chainTip)

  if (!capCheck.mutuallyAgreed) {
    if (maturity.mature && maturity.current !== null) {
      return {
        phase: 'expired-unfunded',
        settled: false,
        agreed: false,
        expiredSince: descriptor.returnAt,
      }
    }
    return {
      phase: 'proposal',
      settled: false,
      agreed: false,
      reason: 'awaiting grantee countersignature',
    }
  }

  // Check explicit return settlement first.
  if (args.returnSettlement && args.returnSettlement.status !== 'proposal') {
    if (args.returnSettlement.status === 'header-proven') {
      return {
        phase: 'returned',
        settled: true,
        agreed: true,
        returnTxid: args.returnSettlement.txid,
        returnHeight: args.returnSettlement.height,
      }
    }
    if (args.returnSettlement.status === 'signed-unconfirmed') {
      return {
        phase: 'returned',
        settled: false,
        agreed: true,
        returnTxid: args.returnSettlement.txid,
      }
    }
  }

  const loan = args.loanSettlement
  if (!loan || loan.status === 'proposal') {
    if (maturity.mature) {
      return {
        phase: 'expired-unfunded',
        settled: false,
        agreed: true,
        expiredSince: descriptor.returnAt,
      }
    }
    return {
      phase: 'agreed-unfunded',
      settled: false,
      agreed: true,
    }
  }

  if (args.competingSpendTxid && isValidTxid(args.competingSpendTxid)) {
    return {
      phase: 'breached',
      settled: false,
      agreed: true,
      loanTxid: loan.txid,
      competingTxid: normalizeHexLower(args.competingSpendTxid),
      reason: 'loaned 1-sat outpoint spent by competing transaction before return',
    }
  }

  if (loan.status === 'invalidated') {
    return {
      phase: 'breached',
      settled: false,
      agreed: true,
      loanTxid: loan.txid,
      competingTxid: loan.competingTxid ?? loan.txid,
      reason: loan.reason,
    }
  }

  const loanIsSettled = loan.status === 'header-proven'

  if (maturity.mature) {
    const returnTxReady = args.preparedReturn
      ? validatePreparedReturnTx({
          prepared: args.preparedReturn,
          capability: args.capability,
        }).valid
      : false
    return {
      phase: 'return-mature',
      settled: loanIsSettled,
      agreed: true,
      loanTxid: loan.txid,
      matureSince: descriptor.returnAt,
      returnTxReady,
    }
  }

  const remainingWindow =
    maturity.current !== null ? Math.max(0, descriptor.returnAt - maturity.current) : null

  if (loanIsSettled) {
    return {
      phase: 'active-settled',
      settled: true,
      agreed: true,
      loanTxid: loan.txid,
      settledHeight: loan.height,
      remainingWindow,
    }
  }

  return {
    phase: 'active-unconfirmed',
    settled: false,
    agreed: true,
    loanTxid: loan.txid,
    remainingWindow,
  }
}

export function buildAgentCapabilityView(
  args: {
    capability: SignedTimedCapability
    loanSettlement?: SettlementEvidenceState
    returnSettlement?: SettlementEvidenceState
    competingSpendTxid?: string
    preparedReturn?: PreparedReturnTransaction | null
    chainTip?: ChainTipSnapshot
  },
  agentId: string,
): AgentCapabilityView {
  const status = evaluateCapabilityStatus(args)
  const { descriptor } = args.capability
  return {
    readOnly: true,
    agentId,
    capabilityId: descriptor.capabilityId,
    descriptorHash: args.capability.descriptorHash,
    assetOrigin: descriptor.assetOrigin,
    loanOutpoint: descriptor.loanOutpoint,
    grantorIdentityKey: descriptor.grantorIdentityKey,
    granteeIdentityKey: descriptor.granteeIdentityKey,
    scopes: [...descriptor.scopes],
    enforcementMode: descriptor.enforcementMode,
    returnFeeMode: descriptor.returnFeeMode,
    validFrom: descriptor.validFrom,
    returnAt: descriptor.returnAt,
    lockTimeKind: descriptor.lockTimeKind,
    status,
    canBroadcastReturnNow: status.phase === 'return-mature' && status.returnTxReady,
  }
}
