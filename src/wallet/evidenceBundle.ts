/**
 * Portable triple-entry receipt, handover, and selective reputation evidence
 * bundles grounded in BRC-100 / BRC-3 / BRC-43 / BRC-150 / Atomic BEEF.
 *
 * Standalone pure module: never touches IndexedDB, durable storage, spendGuard,
 * or BRC-39 backups. Follows least-information: portable bundles carry explicit
 * bounded proofs; agent views strip raw BEEF, salts, and private memos.
 */
import {
  Beef,
  Hash,
  KeyDeriver,
  PrivateKey,
  PublicKey,
  Random,
  Signature,
  Utils,
  type WalletProtocol,
} from '@bsv/sdk'
import { base64ToBytes } from './base64Binary'
import type { ChainProofKind } from './chainProofKind'
import { errorText } from './errorText'
import { bytesToHex, hexToBytes } from './hexBinary'
import {
  REMITTANCE_MAX_BEEF_B64_CHARS,
  verifyProvenanceV2,
  type ProvenanceV2,
} from './oneSatProvenance'

export const EVIDENCE_BUNDLE_VERSION = 1 as const
export const EVIDENCE_PROTOCOL_ID: WalletProtocol = [2, 'handcash evidence bundle']
export const EVIDENCE_MAX_BEEF_B64_CHARS = REMITTANCE_MAX_BEEF_B64_CHARS
export const REPUTATION_CLAIM_DOMAIN = 'handcash-claim:v1'

const IDENTITY_KEY_RE = /^0[23][0-9a-f]{64}$/i
const TXID_RE = /^[0-9a-f]{64}$/i
const OUTPOINT_RE = /^([0-9a-f]{64})_(\d+)$/i
const SHA256_HEX_RE = /^[0-9a-f]{64}$/i
const SALT_HEX_RE = /^[0-9a-f]{32,128}$/i

export type EvidenceBundleKind =
  | 'receipt'
  | 'handover'
  | 'reputation'
  | 'timed-capability'

export type EvidenceRole =
  | 'initiator'
  | 'counterparty'
  | 'grantor'
  | 'grantee'
  | 'subject'
  | 'attester'

export type EvidenceSignerSpec =
  | {
      mode: 'identity'
      identityKey: string
    }
  | {
      mode: 'brc43'
      identityKey: string
      derivedPublicKey: string
      protocolID: WalletProtocol
      keyID: string
      counterparty: string
    }

export type EvidenceSignature = {
  role: EvidenceRole
  signer: EvidenceSignerSpec
  signedAt: number
  /** BRC-3 DER-encoded secp256k1 ECDSA signature in lowercase hex. */
  signatureDerHex: string
}

export type SignEvidenceOptions = {
  rootKeyHex: string
  role: EvidenceRole
  mode?: 'identity' | 'brc43'
  protocolID?: WalletProtocol
  keyID?: string
  counterparty?: string
  signedAt?: number
}

export type SettlementEvidenceState =
  | { status: 'proposal' }
  | {
      status: 'signed-unconfirmed'
      txid: string
      proofKind: Extract<ChainProofKind, { kind: 'unconfirmed' }>
    }
  | {
      status: 'header-proven'
      txid: string
      height: number
      proofKind: Extract<ChainProofKind, { kind: 'headerProven' }>
    }
  | {
      status: 'invalidated'
      txid: string
      reason: string
      competingTxid?: string
    }

export type ReceiptCurrency = 'BSV' | '1sat' | 'token'

export type ReceiptBundlePayload = {
  bundleId: string
  createdAt: number
  initiatorIdentityKey: string
  counterpartyIdentityKey: string
  currency: ReceiptCurrency
  satoshis: number
  assetOrigin?: string
  outpoints: string[]
  txid?: string
  orderId?: string
  /** SHA-256 digest of (senderIdentityKey, derivationPrefix, derivationSuffix) — never raw secrets. */
  remittanceDigest?: string
  /** Expected destination locking script hex (e.g. one-time BRC-29 output script). */
  lockingScriptHex?: string
  memoDigest?: string
  memo?: string
  settlement: SettlementEvidenceState
  beefB64?: string
  provenance?: ProvenanceV2
}

export type TripleEntryReceiptBundle = {
  v: typeof EVIDENCE_BUNDLE_VERSION
  kind: 'receipt'
  payload: ReceiptBundlePayload
  bundleHash: string
  signatures: EvidenceSignature[]
}

export type HandoverAssetKind = '1sat' | 'token' | 'account-capability'
export type HandoverReason = 'transfer' | 'loan-start' | 'loan-return' | 'fulfillment'

export type HandoverBundlePayload = {
  bundleId: string
  createdAt: number
  fromIdentityKey: string
  toIdentityKey: string
  assetKind: HandoverAssetKind
  assetOrigin?: string
  fromOutpoint?: string
  toOutpoint: string
  txid?: string
  handoverReason: HandoverReason
  settlement: SettlementEvidenceState
  beefB64?: string
  provenance?: ProvenanceV2
}

export type HandoverEvidenceBundle = {
  v: typeof EVIDENCE_BUNDLE_VERSION
  kind: 'handover'
  payload: HandoverBundlePayload
  bundleHash: string
  signatures: EvidenceSignature[]
}

export type ReputationEvidenceClass = 'settled' | 'unconfirmed' | 'proposal'
export type ReputationClaimValue = string | number | boolean

export type ReputationClaimInput = {
  key: string
  value: ReputationClaimValue
  evidenceClass: ReputationEvidenceClass
  sourceBundleHashes?: string[]
  saltHex?: string
}

export type ReputationClaimCommitment = {
  key: string
  evidenceClass: ReputationEvidenceClass
  commitmentHex: string
}

export type DisclosedReputationClaim = {
  key: string
  value: ReputationClaimValue
  evidenceClass: ReputationEvidenceClass
  saltHex: string
  sourceBundleHashes?: string[]
}

export type ReputationBundlePayload = {
  bundleId: string
  createdAt: number
  subjectIdentityKey: string
  claimsRoot: string
  commitments: ReputationClaimCommitment[]
}

export type FullReputationBundle = {
  v: typeof EVIDENCE_BUNDLE_VERSION
  kind: 'reputation'
  payload: ReputationBundlePayload
  bundleHash: string
  signatures: EvidenceSignature[]
  /** All private claim openings (never share this full map blindly). */
  claims: DisclosedReputationClaim[]
}

export type SelectiveReputationBundle = {
  v: typeof EVIDENCE_BUNDLE_VERSION
  kind: 'reputation'
  payload: ReputationBundlePayload
  bundleHash: string
  signatures: EvidenceSignature[]
  /** Only the selectively revealed subset of claims with their salts. */
  disclosed: DisclosedReputationClaim[]
}

export type SignatureVerifyResult = {
  valid: boolean
  reason: string | null
}

export type UnexpectedExtraOutput = {
  outpoint: string
  satoshis: number
  lockingScriptHex: string
}

export type ReceiptVerificationResult = {
  valid: boolean
  hashValid: boolean
  initiatorValid: boolean
  counterpartyValid: boolean
  countersigned: boolean
  isSettled: boolean
  settlementStatus: SettlementEvidenceState['status']
  duplicateOutpoints: string[]
  observedLockingScripts: string[]
  unexpectedExtraOutputs: UnexpectedExtraOutput[]
  beefChecked: boolean
  beefValid: boolean | null
  provenanceChecked: boolean
  provenanceValid: boolean | null
  errors: string[]
}

export type HandoverVerificationResult = {
  valid: boolean
  hashValid: boolean
  fromValid: boolean
  toValid: boolean
  countersigned: boolean
  isSettled: boolean
  settlementStatus: SettlementEvidenceState['status']
  beefChecked: boolean
  beefValid: boolean | null
  provenanceChecked: boolean
  provenanceValid: boolean | null
  errors: string[]
}

export type SelectiveReputationVerificationResult = {
  valid: boolean
  hashValid: boolean
  claimsRootValid: boolean
  subjectValid: boolean
  validAttesters: string[]
  disclosedKeys: string[]
  allDisclosedSettled: boolean
  errors: string[]
}

export type AgentEvidenceScope = {
  agentId: string
  allowMemo?: boolean
  allowedReputationKeys?: readonly string[]
  requireSettled?: boolean
}

export type AgentReceiptEvidenceView = {
  readOnly: true
  agentId: string
  kind: 'receipt'
  bundleId: string
  bundleHash: string
  verified: boolean
  countersigned: boolean
  isSettled: boolean
  settlementStatus: SettlementEvidenceState['status']
  initiatorIdentityKey: string
  counterpartyIdentityKey: string
  currency: ReceiptCurrency
  satoshis: number
  assetOrigin?: string
  outpoints: string[]
  txid?: string
  memoDigest?: string
  memo?: string
  beefVerified: boolean | null
  provenanceVerified: boolean | null
  errors: string[]
}

export type AgentHandoverEvidenceView = {
  readOnly: true
  agentId: string
  kind: 'handover'
  bundleId: string
  bundleHash: string
  verified: boolean
  countersigned: boolean
  isSettled: boolean
  settlementStatus: SettlementEvidenceState['status']
  fromIdentityKey: string
  toIdentityKey: string
  assetKind: HandoverAssetKind
  assetOrigin?: string
  fromOutpoint?: string
  toOutpoint: string
  txid?: string
  handoverReason: HandoverReason
  beefVerified: boolean | null
  provenanceVerified: boolean | null
  errors: string[]
}

export type AgentReputationEvidenceView = {
  readOnly: true
  agentId: string
  kind: 'reputation'
  bundleId: string
  bundleHash: string
  subjectIdentityKey: string
  claimsRoot: string
  verified: boolean
  validAttesters: string[]
  /** Salts are stripped so agents cannot re-prove or widen disclosure. */
  claims: Array<{
    key: string
    value: ReputationClaimValue
    evidenceClass: ReputationEvidenceClass
  }>
  hiddenClaimCount: number
  errors: string[]
}

function normalizeHexLower(value: string): string {
  return value.trim().toLowerCase()
}

export function isValidIdentityKey(value: unknown): value is string {
  return typeof value === 'string' && IDENTITY_KEY_RE.test(value.trim())
}

export function isValidTxid(value: unknown): value is string {
  return typeof value === 'string' && TXID_RE.test(value.trim())
}

export function parseOutpoint(outpoint: string): { txid: string; vout: number } | null {
  const match = OUTPOINT_RE.exec(outpoint.trim())
  if (!match) return null
  const vout = Number(match[2])
  if (!Number.isSafeInteger(vout) || vout < 0) return null
  return { txid: match[1]!.toLowerCase(), vout }
}

/**
 * Deterministic canonical JSON serialization: recursively sorts object keys,
 * omits `undefined` object members, and rejects non-finite numbers.
 */
export function canonicalizeEvidenceJson(value: unknown): string {
  if (value === null) return 'null'
  const t = typeof value
  if (t === 'boolean' || t === 'string') return JSON.stringify(value)
  if (t === 'number') {
    if (!Number.isFinite(value)) {
      throw new Error('Canonical evidence JSON rejects non-finite numbers')
    }
    return Object.is(value, -0) ? '0' : JSON.stringify(value)
  }
  if (Array.isArray(value)) {
    const parts = value.map((item) => {
      if (item === undefined) {
        throw new Error('Canonical evidence JSON rejects undefined array elements')
      }
      return canonicalizeEvidenceJson(item)
    })
    return `[${parts.join(',')}]`
  }
  if (t === 'object') {
    const obj = value as Record<string, unknown>
    const keys = Object.keys(obj).sort()
    const entries: string[] = []
    for (const key of keys) {
      const v = obj[key]
      if (v === undefined) continue
      entries.push(`${JSON.stringify(key)}:${canonicalizeEvidenceJson(v)}`)
    }
    return `{${entries.join(',')}}`
  }
  throw new Error(`Unsupported value type in canonical evidence JSON: ${t}`)
}

export function sha256Hex(input: string | Uint8Array): string {
  const bytes =
    typeof input === 'string'
      ? Utils.toArray(input, 'utf8')
      : Array.from(input)
  return bytesToHex(Uint8Array.from(Hash.sha256(bytes)))
}

/**
 * Domain-separated digest of a BRC-29 remittance tuple for duplicate-delivery
 * detection without leaking raw `derivationPrefix` / `derivationSuffix`.
 */
export function computeRemittanceDigest(remittance: {
  senderIdentityKey: string
  derivationPrefix: string
  derivationSuffix: string
}): string {
  if (!isValidIdentityKey(remittance.senderIdentityKey)) {
    throw new Error('remittance senderIdentityKey is invalid')
  }
  const prefix = remittance.derivationPrefix.trim()
  const suffix = remittance.derivationSuffix.trim()
  if (!prefix || !suffix) {
    throw new Error('remittance derivationPrefix and derivationSuffix are required')
  }
  return sha256Hex(
    [
      'handcash-remittance-digest:v1',
      normalizeHexLower(remittance.senderIdentityKey),
      prefix,
      suffix,
    ].join('\n'),
  )
}

export function evidenceSigningPreimage(
  kind: EvidenceBundleKind,
  payload: unknown,
): string {
  return `handcash-evidence:v1:${kind}\n${canonicalizeEvidenceJson(payload)}`
}

export function computeEvidenceHash(
  kind: EvidenceBundleKind,
  payload: unknown,
): string {
  return sha256Hex(evidenceSigningPreimage(kind, payload))
}

function normalizeSettlement(settlement: SettlementEvidenceState): SettlementEvidenceState {
  if (settlement.status === 'proposal') return { status: 'proposal' }
  if (settlement.status === 'signed-unconfirmed') {
    return {
      status: 'signed-unconfirmed',
      txid: normalizeHexLower(settlement.txid),
      proofKind: { kind: 'unconfirmed', ancestry: settlement.proofKind.ancestry },
    }
  }
  if (settlement.status === 'header-proven') {
    return {
      status: 'header-proven',
      txid: normalizeHexLower(settlement.txid),
      height: settlement.height,
      proofKind: { kind: 'headerProven', height: settlement.height },
    }
  }
  return {
    status: 'invalidated',
    txid: normalizeHexLower(settlement.txid),
    reason: settlement.reason.trim(),
    ...(settlement.competingTxid
      ? { competingTxid: normalizeHexLower(settlement.competingTxid) }
      : {}),
  }
}

export function validateSettlementState(
  settlement: SettlementEvidenceState,
  payloadTxid?: string,
): string[] {
  const errors: string[] = []
  if (settlement.status === 'proposal') {
    return errors
  }
  if (!isValidTxid(settlement.txid)) {
    errors.push('settlement.txid must be a 64-char hex txid')
  }
  if (payloadTxid && normalizeHexLower(payloadTxid) !== normalizeHexLower(settlement.txid)) {
    errors.push('settlement.txid does not match payload.txid')
  }
  if (settlement.status === 'header-proven') {
    if (!Number.isSafeInteger(settlement.height) || settlement.height <= 0) {
      errors.push('header-proven settlement requires positive integer height')
    }
    if (
      settlement.proofKind.kind !== 'headerProven' ||
      settlement.proofKind.height !== settlement.height
    ) {
      errors.push('header-proven settlement proofKind height mismatch')
    }
  } else if (settlement.status === 'signed-unconfirmed') {
    if (
      settlement.proofKind.kind !== 'unconfirmed' ||
      (settlement.proofKind.ancestry !== 'bodies-complete' &&
        settlement.proofKind.ancestry !== 'bodies-missing')
    ) {
      errors.push('signed-unconfirmed settlement requires valid ChainProofKind')
    }
  } else if (settlement.status === 'invalidated') {
    if (!settlement.reason || !settlement.reason.trim()) {
      errors.push('invalidated settlement requires a non-empty reason')
    }
    if (settlement.competingTxid && !isValidTxid(settlement.competingTxid)) {
      errors.push('invalidated settlement competingTxid must be a valid txid')
    }
  }
  return errors
}

/**
 * Sign a domain-separated evidence preimage using either the direct identity key
 * or a BRC-42/43 derived child key (BRC-3 DER ECDSA).
 */
export function signEvidencePreimage(
  preimage: string,
  opts: SignEvidenceOptions,
): EvidenceSignature {
  const root = PrivateKey.fromHex(opts.rootKeyHex.trim())
  const identityKey = root.toPublicKey().toString().toLowerCase()
  const mode = opts.mode ?? 'brc43'
  const signedAt = opts.signedAt ?? Date.now()
  const msgBytes = Utils.toArray(preimage, 'utf8')

  if (mode === 'identity') {
    const sig = root.sign(msgBytes)
    return {
      role: opts.role,
      signer: { mode: 'identity', identityKey },
      signedAt,
      signatureDerHex: bytesToHex(Uint8Array.from(sig.toDER() as number[])),
    }
  }

  const protocolID = opts.protocolID ?? EVIDENCE_PROTOCOL_ID
  const keyID = (opts.keyID ?? '1').trim()
  if (!keyID) throw new Error('BRC-43 evidence signature requires non-empty keyID')
  const counterparty = (opts.counterparty ?? 'anyone').trim()
  const childKey = new KeyDeriver(root).derivePrivateKey(protocolID, keyID, counterparty)
  const derivedPublicKey = childKey.toPublicKey().toString().toLowerCase()
  const sig = childKey.sign(msgBytes)
  return {
    role: opts.role,
    signer: {
      mode: 'brc43',
      identityKey,
      derivedPublicKey,
      protocolID,
      keyID,
      counterparty,
    },
    signedAt,
    signatureDerHex: bytesToHex(Uint8Array.from(sig.toDER() as number[])),
  }
}

/**
 * Verify a BRC-3 DER signature over `preimage`, including BRC-43 public derivation
 * checks when `counterparty === 'anyone'`.
 */
export function verifyEvidenceSignature(
  sig: EvidenceSignature,
  preimage: string,
  opts?: {
    expectedIdentityKey?: string
    expectedRole?: EvidenceRole
    expectedKeyID?: string
  },
): SignatureVerifyResult {
  if (!sig || typeof sig !== 'object' || !sig.signer) {
    return { valid: false, reason: 'missing signature object' }
  }
  if (opts?.expectedRole && sig.role !== opts.expectedRole) {
    return { valid: false, reason: `role mismatch: expected ${opts.expectedRole}, got ${sig.role}` }
  }
  if (!Number.isSafeInteger(sig.signedAt) || sig.signedAt < 0) {
    return { valid: false, reason: 'invalid signedAt timestamp' }
  }
  if (!isValidIdentityKey(sig.signer.identityKey)) {
    return { valid: false, reason: 'invalid signer identityKey' }
  }
  const identityKey = normalizeHexLower(sig.signer.identityKey)
  if (
    opts?.expectedIdentityKey &&
    normalizeHexLower(opts.expectedIdentityKey) !== identityKey
  ) {
    return { valid: false, reason: 'signer identityKey does not match expected identity' }
  }
  if (!/^[0-9a-f]+$/i.test(sig.signatureDerHex) || sig.signatureDerHex.length % 2 !== 0) {
    return { valid: false, reason: 'malformed DER signature hex' }
  }

  let verifyKeyHex = identityKey
  if (sig.signer.mode === 'brc43') {
    if (!isValidIdentityKey(sig.signer.derivedPublicKey)) {
      return { valid: false, reason: 'invalid derivedPublicKey' }
    }
    if (!sig.signer.keyID || !sig.signer.keyID.trim()) {
      return { valid: false, reason: 'missing BRC-43 keyID' }
    }
    if (opts?.expectedKeyID && sig.signer.keyID !== opts.expectedKeyID) {
      return { valid: false, reason: 'BRC-43 keyID mismatch' }
    }
    verifyKeyHex = normalizeHexLower(sig.signer.derivedPublicKey)
    if (sig.signer.counterparty === 'anyone') {
      try {
        const expectedDerived = new KeyDeriver('anyone')
          .derivePublicKey(sig.signer.protocolID, sig.signer.keyID, identityKey)
          .toString()
          .toLowerCase()
        if (expectedDerived !== verifyKeyHex) {
          return { valid: false, reason: 'BRC-43 derivedPublicKey does not match identityKey' }
        }
      } catch (err) {
        return { valid: false, reason: `BRC-43 derivation check failed: ${errorText(err)}` }
      }
    }
  }

  try {
    const derBytes = Array.from(hexToBytes(sig.signatureDerHex))
    const parsedSig = Signature.fromDER(derBytes)
    const msgBytes = Utils.toArray(preimage, 'utf8')
    const ok = PublicKey.fromString(verifyKeyHex).verify(msgBytes, parsedSig)
    return ok ? { valid: true, reason: null } : { valid: false, reason: 'ECDSA signature verification failed' }
  } catch (err) {
    return { valid: false, reason: `signature parse/verify error: ${errorText(err)}` }
  }
}

function findDuplicateOutpoints(outpoints: readonly string[]): string[] {
  const seen = new Set<string>()
  const dups: string[] = []
  for (const raw of outpoints) {
    const norm = normalizeHexLower(raw)
    if (seen.has(norm)) {
      if (!dups.includes(norm)) dups.push(norm)
    } else {
      seen.add(norm)
    }
  }
  return dups
}

function verifyAttachedBeefForOutpoints(args: {
  beefB64: string
  txid?: string
  outpoints: string[]
  expectedSatoshis?: number
  requireOneSatEach?: boolean
  expectedLockingScriptHex?: string
}): {
  valid: boolean
  reason: string | null
  observedLockingScripts: string[]
  unexpectedExtraOutputs: UnexpectedExtraOutput[]
} {
  const empty = {
    observedLockingScripts: [] as string[],
    unexpectedExtraOutputs: [] as UnexpectedExtraOutput[],
  }
  if (args.beefB64.length > EVIDENCE_MAX_BEEF_B64_CHARS) {
    return { valid: false, reason: 'beefB64 exceeds EVIDENCE_MAX_BEEF_B64_CHARS budget', ...empty }
  }
  if (!args.txid || !isValidTxid(args.txid)) {
    return { valid: false, reason: 'beefB64 requires a valid payload txid', ...empty }
  }
  const dupOutpoints = findDuplicateOutpoints(args.outpoints)
  if (dupOutpoints.length > 0) {
    return {
      valid: false,
      reason: `duplicate outpoints in receipt: ${dupOutpoints.join(', ')}`,
      ...empty,
    }
  }
  let beef: Beef
  try {
    beef = Beef.fromBinary(Array.from(base64ToBytes(args.beefB64)))
  } catch (err) {
    return { valid: false, reason: `unreadable BEEF: ${errorText(err)}`, ...empty }
  }
  const targetTxid = normalizeHexLower(args.txid)
  const tx = beef.findTxid(targetTxid)?.tx
  if (!tx) {
    return { valid: false, reason: `BEEF does not contain transaction ${targetTxid}`, ...empty }
  }
  if (tx.id('hex').toLowerCase() !== targetTxid) {
    return { valid: false, reason: 'BEEF transaction txid mismatch', ...empty }
  }
  const expectedScript = args.expectedLockingScriptHex
    ? normalizeHexLower(args.expectedLockingScriptHex)
    : null
  const claimedVouts = new Set<number>()
  const observedScripts = new Set<string>()
  let totalSats = 0
  for (const outpoint of args.outpoints) {
    const parsed = parseOutpoint(outpoint)
    if (!parsed) return { valid: false, reason: `invalid outpoint: ${outpoint}`, ...empty }
    if (parsed.txid !== targetTxid) {
      return { valid: false, reason: `outpoint ${outpoint} does not belong to txid ${targetTxid}`, ...empty }
    }
    const out = tx.outputs[parsed.vout]
    if (!out || typeof out.satoshis !== 'number') {
      return { valid: false, reason: `missing output vout ${parsed.vout} in BEEF tx`, ...empty }
    }
    if (args.requireOneSatEach && out.satoshis !== 1) {
      return { valid: false, reason: `1sat outpoint ${outpoint} does not hold 1 satoshi`, ...empty }
    }
    const scriptHex = out.lockingScript ? out.lockingScript.toHex().toLowerCase() : ''
    if (scriptHex) observedScripts.add(scriptHex)
    if (expectedScript && scriptHex !== expectedScript) {
      return {
        valid: false,
        reason: `outpoint ${outpoint} lockingScript does not match expectedLockingScriptHex`,
        observedLockingScripts: [...observedScripts],
        unexpectedExtraOutputs: [],
      }
    }
    claimedVouts.add(parsed.vout)
    totalSats += out.satoshis
  }
  if (
    typeof args.expectedSatoshis === 'number' &&
    args.outpoints.length > 0 &&
    totalSats !== args.expectedSatoshis
  ) {
    return {
      valid: false,
      reason: `BEEF outpoint satoshis (${totalSats}) do not match claimed satoshis (${args.expectedSatoshis})`,
      observedLockingScripts: [...observedScripts],
      unexpectedExtraOutputs: [],
    }
  }
  // Detect any unrequested extra outputs in the same tx paying the same script(s).
  const watchedScripts = new Set<string>(observedScripts)
  if (expectedScript) watchedScripts.add(expectedScript)
  const unexpectedExtraOutputs: UnexpectedExtraOutput[] = []
  if (watchedScripts.size > 0) {
    for (let vout = 0; vout < tx.outputs.length; vout++) {
      if (claimedVouts.has(vout)) continue
      const out = tx.outputs[vout]
      const scriptHex = out?.lockingScript?.toHex().toLowerCase()
      if (scriptHex && watchedScripts.has(scriptHex) && typeof out.satoshis === 'number') {
        unexpectedExtraOutputs.push({
          outpoint: `${targetTxid}_${vout}`,
          satoshis: out.satoshis,
          lockingScriptHex: scriptHex,
        })
      }
    }
  }
  return {
    valid: true,
    reason: null,
    observedLockingScripts: [...observedScripts],
    unexpectedExtraOutputs,
  }
}

function normalizeReceiptPayload(payload: ReceiptBundlePayload): ReceiptBundlePayload {
  if (!payload.bundleId?.trim()) throw new Error('receipt bundleId is required')
  if (!isValidIdentityKey(payload.initiatorIdentityKey)) {
    throw new Error('receipt initiatorIdentityKey is invalid')
  }
  if (!isValidIdentityKey(payload.counterpartyIdentityKey)) {
    throw new Error('receipt counterpartyIdentityKey is invalid')
  }
  if (!Number.isSafeInteger(payload.satoshis) || payload.satoshis < 0) {
    throw new Error('receipt satoshis must be a non-negative integer')
  }
  if (payload.currency === '1sat' && payload.satoshis !== 1 && payload.outpoints.length <= 1) {
    throw new Error('single 1sat receipt must carry satoshis === 1')
  }
  if (payload.beefB64 && payload.beefB64.length > EVIDENCE_MAX_BEEF_B64_CHARS) {
    throw new Error('receipt beefB64 exceeds size budget; omit instead of truncating')
  }
  const normalizedOutpoints = payload.outpoints.map((o) => normalizeHexLower(o))
  const duplicateOutpoints = findDuplicateOutpoints(normalizedOutpoints)
  if (duplicateOutpoints.length > 0) {
    throw new Error(`receipt contains duplicate outpoints: ${duplicateOutpoints.join(', ')}`)
  }
  if (payload.remittanceDigest && !SHA256_HEX_RE.test(payload.remittanceDigest.trim())) {
    throw new Error('receipt remittanceDigest must be a 64-char SHA-256 hex string')
  }
  if (
    payload.lockingScriptHex &&
    (!/^[0-9a-f]+$/i.test(payload.lockingScriptHex.trim()) ||
      payload.lockingScriptHex.trim().length % 2 !== 0)
  ) {
    throw new Error('receipt lockingScriptHex must be valid hex')
  }
  const normalized: ReceiptBundlePayload = {
    bundleId: payload.bundleId.trim(),
    createdAt: payload.createdAt,
    initiatorIdentityKey: normalizeHexLower(payload.initiatorIdentityKey),
    counterpartyIdentityKey: normalizeHexLower(payload.counterpartyIdentityKey),
    currency: payload.currency,
    satoshis: payload.satoshis,
    outpoints: normalizedOutpoints,
    settlement: normalizeSettlement(payload.settlement),
    ...(payload.assetOrigin ? { assetOrigin: normalizeHexLower(payload.assetOrigin) } : {}),
    ...(payload.txid ? { txid: normalizeHexLower(payload.txid) } : {}),
    ...(payload.orderId?.trim() ? { orderId: payload.orderId.trim() } : {}),
    ...(payload.remittanceDigest
      ? { remittanceDigest: normalizeHexLower(payload.remittanceDigest) }
      : {}),
    ...(payload.lockingScriptHex
      ? { lockingScriptHex: normalizeHexLower(payload.lockingScriptHex) }
      : {}),
    ...(payload.memoDigest ? { memoDigest: normalizeHexLower(payload.memoDigest) } : {}),
    ...(payload.memo !== undefined ? { memo: payload.memo } : {}),
    ...(payload.beefB64 ? { beefB64: payload.beefB64 } : {}),
    ...(payload.provenance ? { provenance: payload.provenance } : {}),
  }
  const settlementErrors = validateSettlementState(normalized.settlement, normalized.txid)
  if (settlementErrors.length > 0) {
    throw new Error(settlementErrors.join('; '))
  }
  return normalized
}

export function createReceiptBundle(
  payload: ReceiptBundlePayload,
  initiatorSign: Omit<SignEvidenceOptions, 'role'>,
): TripleEntryReceiptBundle {
  const normalized = normalizeReceiptPayload(payload)
  const preimage = evidenceSigningPreimage('receipt', normalized)
  const bundleHash = sha256Hex(preimage)
  const sig = signEvidencePreimage(preimage, {
    ...initiatorSign,
    role: 'initiator',
    keyID: initiatorSign.keyID ?? `receipt:${normalized.bundleId}`,
  })
  if (normalizeHexLower(sig.signer.identityKey) !== normalized.initiatorIdentityKey) {
    throw new Error('initiator signing key does not match payload.initiatorIdentityKey')
  }
  return {
    v: EVIDENCE_BUNDLE_VERSION,
    kind: 'receipt',
    payload: normalized,
    bundleHash,
    signatures: [sig],
  }
}

export function countersignReceiptBundle(
  bundle: TripleEntryReceiptBundle,
  counterpartySign: Omit<SignEvidenceOptions, 'role'>,
): TripleEntryReceiptBundle {
  const check = verifyReceiptBundle(bundle)
  if (!check.hashValid || !check.initiatorValid) {
    throw new Error(`Cannot countersign invalid receipt bundle: ${check.errors.join('; ')}`)
  }
  const preimage = evidenceSigningPreimage('receipt', bundle.payload)
  const sig = signEvidencePreimage(preimage, {
    ...counterpartySign,
    role: 'counterparty',
    keyID: counterpartySign.keyID ?? `receipt:${bundle.payload.bundleId}`,
  })
  if (normalizeHexLower(sig.signer.identityKey) !== normalizeHexLower(bundle.payload.counterpartyIdentityKey)) {
    throw new Error('counterparty signing key does not match payload.counterpartyIdentityKey')
  }
  const others = bundle.signatures.filter((s) => s.role !== 'counterparty')
  return {
    ...bundle,
    signatures: [...others, sig],
  }
}

export function verifyReceiptBundle(
  bundle: TripleEntryReceiptBundle,
  opts?: {
    requireCountersigned?: boolean
    requireSettled?: boolean
    expectedLockingScriptHex?: string
  },
): ReceiptVerificationResult {
  const errors: string[] = []
  let hashValid = false
  let preimage = ''
  if (bundle.v !== EVIDENCE_BUNDLE_VERSION || bundle.kind !== 'receipt') {
    errors.push('unsupported receipt bundle version or kind')
  }
  try {
    preimage = evidenceSigningPreimage('receipt', bundle.payload)
    const computed = sha256Hex(preimage)
    hashValid = SHA256_HEX_RE.test(bundle.bundleHash) && normalizeHexLower(bundle.bundleHash) === computed
    if (!hashValid) errors.push('receipt bundleHash mismatch')
  } catch (err) {
    errors.push(`canonical serialization failed: ${errorText(err)}`)
  }

  if (!isValidIdentityKey(bundle.payload.initiatorIdentityKey)) {
    errors.push('invalid initiatorIdentityKey')
  }
  if (!isValidIdentityKey(bundle.payload.counterpartyIdentityKey)) {
    errors.push('invalid counterpartyIdentityKey')
  }
  for (const outpoint of bundle.payload.outpoints) {
    if (!parseOutpoint(outpoint)) errors.push(`invalid outpoint: ${outpoint}`)
  }
  const duplicateOutpoints = findDuplicateOutpoints(bundle.payload.outpoints)
  if (duplicateOutpoints.length > 0) {
    errors.push(`duplicate outpoint in receipt: ${duplicateOutpoints.join(', ')}`)
  }
  errors.push(...validateSettlementState(bundle.payload.settlement, bundle.payload.txid))

  const initiatorSig = bundle.signatures.find((s) => s.role === 'initiator')
  let initiatorValid = false
  if (!initiatorSig) {
    errors.push('missing initiator signature')
  } else if (preimage) {
    const res = verifyEvidenceSignature(initiatorSig, preimage, {
      expectedRole: 'initiator',
      expectedIdentityKey: bundle.payload.initiatorIdentityKey,
    })
    initiatorValid = res.valid
    if (!res.valid) errors.push(`initiator signature invalid: ${res.reason}`)
  }

  const counterpartySig = bundle.signatures.find((s) => s.role === 'counterparty')
  let counterpartyValid = false
  if (counterpartySig && preimage) {
    const res = verifyEvidenceSignature(counterpartySig, preimage, {
      expectedRole: 'counterparty',
      expectedIdentityKey: bundle.payload.counterpartyIdentityKey,
    })
    counterpartyValid = res.valid
    if (!res.valid) errors.push(`counterparty signature invalid: ${res.reason}`)
  }

  const countersigned = initiatorValid && counterpartyValid
  if (opts?.requireCountersigned && !countersigned) {
    errors.push('receipt bundle is not mutually countersigned')
  }

  const isSettled = bundle.payload.settlement.status === 'header-proven'
  if (opts?.requireSettled && !isSettled) {
    errors.push(`receipt bundle is not settled (status: ${bundle.payload.settlement.status})`)
  }

  let beefChecked = false
  let beefValid: boolean | null = null
  let observedLockingScripts: string[] = bundle.payload.lockingScriptHex
    ? [normalizeHexLower(bundle.payload.lockingScriptHex)]
    : []
  let unexpectedExtraOutputs: UnexpectedExtraOutput[] = []
  if (bundle.payload.beefB64 !== undefined) {
    beefChecked = true
    const res = verifyAttachedBeefForOutpoints({
      beefB64: bundle.payload.beefB64,
      txid: bundle.payload.txid,
      outpoints: bundle.payload.outpoints,
      expectedSatoshis: bundle.payload.satoshis,
      requireOneSatEach: bundle.payload.currency === '1sat',
      expectedLockingScriptHex:
        opts?.expectedLockingScriptHex ?? bundle.payload.lockingScriptHex,
    })
    beefValid = res.valid
    if (res.observedLockingScripts.length > 0) {
      observedLockingScripts = res.observedLockingScripts
    }
    unexpectedExtraOutputs = res.unexpectedExtraOutputs
    if (!res.valid) errors.push(`BEEF check failed: ${res.reason}`)
  }

  let provenanceChecked = false
  let provenanceValid: boolean | null = null
  if (bundle.payload.provenance !== undefined) {
    provenanceChecked = true
    const targetOutpoint = bundle.payload.outpoints[0]
    if (!targetOutpoint) {
      provenanceValid = false
      errors.push('provenance attached but receipt has no outpoint')
    } else {
      const res = verifyProvenanceV2(bundle.payload.provenance, targetOutpoint)
      provenanceValid = res.proven
      if (!res.proven) errors.push(`BRC-150 provenance invalid: ${res.reason}`)
      if (
        res.proven &&
        bundle.payload.assetOrigin &&
        normalizeHexLower(bundle.payload.provenance.origin) !==
          normalizeHexLower(bundle.payload.assetOrigin)
      ) {
        provenanceValid = false
        errors.push('BRC-150 provenance origin does not match payload.assetOrigin')
      }
    }
  }

  return {
    valid: errors.length === 0,
    hashValid,
    initiatorValid,
    counterpartyValid,
    countersigned,
    isSettled,
    settlementStatus: bundle.payload.settlement.status,
    duplicateOutpoints,
    observedLockingScripts,
    unexpectedExtraOutputs,
    beefChecked,
    beefValid,
    provenanceChecked,
    provenanceValid,
    errors,
  }
}

function normalizeHandoverPayload(payload: HandoverBundlePayload): HandoverBundlePayload {
  if (!payload.bundleId?.trim()) throw new Error('handover bundleId is required')
  if (!isValidIdentityKey(payload.fromIdentityKey)) {
    throw new Error('handover fromIdentityKey is invalid')
  }
  if (!isValidIdentityKey(payload.toIdentityKey)) {
    throw new Error('handover toIdentityKey is invalid')
  }
  if (!parseOutpoint(payload.toOutpoint)) {
    throw new Error('handover toOutpoint is invalid')
  }
  if (payload.fromOutpoint && !parseOutpoint(payload.fromOutpoint)) {
    throw new Error('handover fromOutpoint is invalid')
  }
  if (payload.beefB64 && payload.beefB64.length > EVIDENCE_MAX_BEEF_B64_CHARS) {
    throw new Error('handover beefB64 exceeds size budget; omit instead of truncating')
  }
  const normalized: HandoverBundlePayload = {
    bundleId: payload.bundleId.trim(),
    createdAt: payload.createdAt,
    fromIdentityKey: normalizeHexLower(payload.fromIdentityKey),
    toIdentityKey: normalizeHexLower(payload.toIdentityKey),
    assetKind: payload.assetKind,
    toOutpoint: normalizeHexLower(payload.toOutpoint),
    handoverReason: payload.handoverReason,
    settlement: normalizeSettlement(payload.settlement),
    ...(payload.assetOrigin ? { assetOrigin: normalizeHexLower(payload.assetOrigin) } : {}),
    ...(payload.fromOutpoint ? { fromOutpoint: normalizeHexLower(payload.fromOutpoint) } : {}),
    ...(payload.txid ? { txid: normalizeHexLower(payload.txid) } : {}),
    ...(payload.beefB64 ? { beefB64: payload.beefB64 } : {}),
    ...(payload.provenance ? { provenance: payload.provenance } : {}),
  }
  const settlementErrors = validateSettlementState(normalized.settlement, normalized.txid)
  if (settlementErrors.length > 0) {
    throw new Error(settlementErrors.join('; '))
  }
  return normalized
}

export function createHandoverBundle(
  payload: HandoverBundlePayload,
  fromSign: Omit<SignEvidenceOptions, 'role'>,
): HandoverEvidenceBundle {
  const normalized = normalizeHandoverPayload(payload)
  const preimage = evidenceSigningPreimage('handover', normalized)
  const bundleHash = sha256Hex(preimage)
  const sig = signEvidencePreimage(preimage, {
    ...fromSign,
    role: 'initiator',
    keyID: fromSign.keyID ?? `handover:${normalized.bundleId}`,
  })
  if (normalizeHexLower(sig.signer.identityKey) !== normalized.fromIdentityKey) {
    throw new Error('from signing key does not match payload.fromIdentityKey')
  }
  return {
    v: EVIDENCE_BUNDLE_VERSION,
    kind: 'handover',
    payload: normalized,
    bundleHash,
    signatures: [sig],
  }
}

export function countersignHandoverBundle(
  bundle: HandoverEvidenceBundle,
  toSign: Omit<SignEvidenceOptions, 'role'>,
): HandoverEvidenceBundle {
  const check = verifyHandoverBundle(bundle)
  if (!check.hashValid || !check.fromValid) {
    throw new Error(`Cannot countersign invalid handover bundle: ${check.errors.join('; ')}`)
  }
  const preimage = evidenceSigningPreimage('handover', bundle.payload)
  const sig = signEvidencePreimage(preimage, {
    ...toSign,
    role: 'counterparty',
    keyID: toSign.keyID ?? `handover:${bundle.payload.bundleId}`,
  })
  if (normalizeHexLower(sig.signer.identityKey) !== normalizeHexLower(bundle.payload.toIdentityKey)) {
    throw new Error('to signing key does not match payload.toIdentityKey')
  }
  const others = bundle.signatures.filter((s) => s.role !== 'counterparty')
  return {
    ...bundle,
    signatures: [...others, sig],
  }
}

export function verifyHandoverBundle(
  bundle: HandoverEvidenceBundle,
  opts?: { requireCountersigned?: boolean; requireSettled?: boolean },
): HandoverVerificationResult {
  const errors: string[] = []
  let hashValid = false
  let preimage = ''
  if (bundle.v !== EVIDENCE_BUNDLE_VERSION || bundle.kind !== 'handover') {
    errors.push('unsupported handover bundle version or kind')
  }
  try {
    preimage = evidenceSigningPreimage('handover', bundle.payload)
    const computed = sha256Hex(preimage)
    hashValid = SHA256_HEX_RE.test(bundle.bundleHash) && normalizeHexLower(bundle.bundleHash) === computed
    if (!hashValid) errors.push('handover bundleHash mismatch')
  } catch (err) {
    errors.push(`canonical serialization failed: ${errorText(err)}`)
  }

  if (!isValidIdentityKey(bundle.payload.fromIdentityKey)) errors.push('invalid fromIdentityKey')
  if (!isValidIdentityKey(bundle.payload.toIdentityKey)) errors.push('invalid toIdentityKey')
  if (!parseOutpoint(bundle.payload.toOutpoint)) errors.push('invalid toOutpoint')
  if (bundle.payload.fromOutpoint && !parseOutpoint(bundle.payload.fromOutpoint)) {
    errors.push('invalid fromOutpoint')
  }
  errors.push(...validateSettlementState(bundle.payload.settlement, bundle.payload.txid))

  const fromSig = bundle.signatures.find((s) => s.role === 'initiator')
  let fromValid = false
  if (!fromSig) {
    errors.push('missing initiator signature')
  } else if (preimage) {
    const res = verifyEvidenceSignature(fromSig, preimage, {
      expectedRole: 'initiator',
      expectedIdentityKey: bundle.payload.fromIdentityKey,
    })
    fromValid = res.valid
    if (!res.valid) errors.push(`initiator signature invalid: ${res.reason}`)
  }

  const toSig = bundle.signatures.find((s) => s.role === 'counterparty')
  let toValid = false
  if (toSig && preimage) {
    const res = verifyEvidenceSignature(toSig, preimage, {
      expectedRole: 'counterparty',
      expectedIdentityKey: bundle.payload.toIdentityKey,
    })
    toValid = res.valid
    if (!res.valid) errors.push(`counterparty signature invalid: ${res.reason}`)
  }

  const countersigned = fromValid && toValid
  if (opts?.requireCountersigned && !countersigned) {
    errors.push('handover bundle is not mutually countersigned')
  }

  const isSettled = bundle.payload.settlement.status === 'header-proven'
  if (opts?.requireSettled && !isSettled) {
    errors.push(`handover bundle is not settled (status: ${bundle.payload.settlement.status})`)
  }

  let beefChecked = false
  let beefValid: boolean | null = null
  if (bundle.payload.beefB64 !== undefined) {
    beefChecked = true
    const res = verifyAttachedBeefForOutpoints({
      beefB64: bundle.payload.beefB64,
      txid: bundle.payload.txid,
      outpoints: [bundle.payload.toOutpoint],
      requireOneSatEach: bundle.payload.assetKind === '1sat',
    })
    beefValid = res.valid
    if (!res.valid) errors.push(`BEEF check failed: ${res.reason}`)
  }

  let provenanceChecked = false
  let provenanceValid: boolean | null = null
  if (bundle.payload.provenance !== undefined) {
    provenanceChecked = true
    const res = verifyProvenanceV2(bundle.payload.provenance, bundle.payload.toOutpoint)
    provenanceValid = res.proven
    if (!res.proven) errors.push(`BRC-150 provenance invalid: ${res.reason}`)
    if (
      res.proven &&
      bundle.payload.assetOrigin &&
      normalizeHexLower(bundle.payload.provenance.origin) !==
        normalizeHexLower(bundle.payload.assetOrigin)
    ) {
      provenanceValid = false
      errors.push('BRC-150 provenance origin does not match payload.assetOrigin')
    }
  }

  return {
    valid: errors.length === 0,
    hashValid,
    fromValid,
    toValid,
    countersigned,
    isSettled,
    settlementStatus: bundle.payload.settlement.status,
    beefChecked,
    beefValid,
    provenanceChecked,
    provenanceValid,
    errors,
  }
}

export function computeClaimCommitment(claim: DisclosedReputationClaim): string {
  const sources = (claim.sourceBundleHashes ?? []).map(normalizeHexLower).sort()
  const preimage = [
    REPUTATION_CLAIM_DOMAIN,
    claim.key,
    claim.evidenceClass,
    canonicalizeEvidenceJson(claim.value),
    canonicalizeEvidenceJson(sources),
    normalizeHexLower(claim.saltHex),
  ].join('\n')
  return sha256Hex(preimage)
}

export function computeClaimsRoot(commitments: readonly ReputationClaimCommitment[]): string {
  const sorted = [...commitments]
    .map((c) => ({
      key: c.key,
      evidenceClass: c.evidenceClass,
      commitmentHex: normalizeHexLower(c.commitmentHex),
    }))
    .sort((a, b) => (a.key < b.key ? -1 : a.key > b.key ? 1 : 0))
  return sha256Hex(`handcash-claims-root:v1\n${canonicalizeEvidenceJson(sorted)}`)
}

export function createReputationBundle(args: {
  bundleId: string
  createdAt?: number
  subjectIdentityKey: string
  claims: readonly ReputationClaimInput[]
  subjectSign: Omit<SignEvidenceOptions, 'role'>
}): FullReputationBundle {
  if (!args.bundleId?.trim()) throw new Error('reputation bundleId is required')
  if (!isValidIdentityKey(args.subjectIdentityKey)) {
    throw new Error('reputation subjectIdentityKey is invalid')
  }
  if (args.claims.length === 0) {
    throw new Error('reputation bundle requires at least one claim')
  }

  const seenKeys = new Set<string>()
  const claims: DisclosedReputationClaim[] = []
  const commitments: ReputationClaimCommitment[] = []

  for (const input of args.claims) {
    const key = input.key.trim()
    if (!key) throw new Error('reputation claim key must be non-empty')
    if (seenKeys.has(key)) throw new Error(`duplicate reputation claim key: ${key}`)
    seenKeys.add(key)

    const saltHex = input.saltHex
      ? normalizeHexLower(input.saltHex)
      : bytesToHex(Uint8Array.from(Random(16)))
    if (!SALT_HEX_RE.test(saltHex)) {
      throw new Error(`reputation claim ${key} saltHex must be 32-128 hex chars`)
    }
    const sourceBundleHashes = input.sourceBundleHashes?.map(normalizeHexLower).sort()
    const disclosed: DisclosedReputationClaim = {
      key,
      value: input.value,
      evidenceClass: input.evidenceClass,
      saltHex,
      ...(sourceBundleHashes && sourceBundleHashes.length > 0 ? { sourceBundleHashes } : {}),
    }
    claims.push(disclosed)
    commitments.push({
      key,
      evidenceClass: input.evidenceClass,
      commitmentHex: computeClaimCommitment(disclosed),
    })
  }

  commitments.sort((a, b) => (a.key < b.key ? -1 : a.key > b.key ? 1 : 0))
  const payload: ReputationBundlePayload = {
    bundleId: args.bundleId.trim(),
    createdAt: args.createdAt ?? Date.now(),
    subjectIdentityKey: normalizeHexLower(args.subjectIdentityKey),
    claimsRoot: computeClaimsRoot(commitments),
    commitments,
  }
  const preimage = evidenceSigningPreimage('reputation', payload)
  const bundleHash = sha256Hex(preimage)
  const sig = signEvidencePreimage(preimage, {
    ...args.subjectSign,
    role: 'subject',
    keyID: args.subjectSign.keyID ?? `reputation:${payload.bundleId}`,
  })
  if (normalizeHexLower(sig.signer.identityKey) !== payload.subjectIdentityKey) {
    throw new Error('subject signing key does not match payload.subjectIdentityKey')
  }
  return {
    v: EVIDENCE_BUNDLE_VERSION,
    kind: 'reputation',
    payload,
    bundleHash,
    signatures: [sig],
    claims,
  }
}

export function attestReputationBundle<T extends FullReputationBundle | SelectiveReputationBundle>(
  bundle: T,
  attesterSign: Omit<SignEvidenceOptions, 'role'>,
): T {
  const preimage = evidenceSigningPreimage('reputation', bundle.payload)
  const computed = sha256Hex(preimage)
  if (normalizeHexLower(bundle.bundleHash) !== computed) {
    throw new Error('Cannot attest reputation bundle with mismatched bundleHash')
  }
  const sig = signEvidencePreimage(preimage, {
    ...attesterSign,
    role: 'attester',
    keyID: attesterSign.keyID ?? `reputation-attest:${bundle.payload.bundleId}`,
  })
  return {
    ...bundle,
    signatures: [...bundle.signatures, sig],
  }
}

export function projectSelectiveReputationBundle(
  fullBundle: FullReputationBundle,
  revealKeys: readonly string[],
): SelectiveReputationBundle {
  const byKey = new Map(fullBundle.claims.map((c) => [c.key, c]))
  const uniqueReveal = Array.from(new Set(revealKeys.map((k) => k.trim()).filter(Boolean)))
  const disclosed: DisclosedReputationClaim[] = []
  for (const key of uniqueReveal) {
    const found = byKey.get(key)
    if (!found) {
      throw new Error(`Cannot disclose unknown reputation claim key: ${key}`)
    }
    disclosed.push({
      ...found,
      ...(found.sourceBundleHashes ? { sourceBundleHashes: [...found.sourceBundleHashes] } : {}),
    })
  }
  return {
    v: fullBundle.v,
    kind: 'reputation',
    payload: fullBundle.payload,
    bundleHash: fullBundle.bundleHash,
    signatures: [...fullBundle.signatures],
    disclosed,
  }
}

export function verifySelectiveReputationBundle(
  bundle: SelectiveReputationBundle,
  opts?: { requireAttester?: string; requireSettledOnly?: boolean },
): SelectiveReputationVerificationResult {
  const errors: string[] = []
  let hashValid = false
  let claimsRootValid = false
  let preimage = ''

  if (bundle.v !== EVIDENCE_BUNDLE_VERSION || bundle.kind !== 'reputation') {
    errors.push('unsupported reputation bundle version or kind')
  }
  try {
    preimage = evidenceSigningPreimage('reputation', bundle.payload)
    hashValid =
      SHA256_HEX_RE.test(bundle.bundleHash) &&
      normalizeHexLower(bundle.bundleHash) === sha256Hex(preimage)
    if (!hashValid) errors.push('reputation bundleHash mismatch')
  } catch (err) {
    errors.push(`canonical serialization failed: ${errorText(err)}`)
  }

  const computedRoot = computeClaimsRoot(bundle.payload.commitments)
  claimsRootValid = normalizeHexLower(bundle.payload.claimsRoot) === computedRoot
  if (!claimsRootValid) errors.push('reputation claimsRoot mismatch')

  const subjectSig = bundle.signatures.find((s) => s.role === 'subject')
  let subjectValid = false
  if (!subjectSig) {
    errors.push('missing subject signature')
  } else if (preimage) {
    const res = verifyEvidenceSignature(subjectSig, preimage, {
      expectedRole: 'subject',
      expectedIdentityKey: bundle.payload.subjectIdentityKey,
    })
    subjectValid = res.valid
    if (!res.valid) errors.push(`subject signature invalid: ${res.reason}`)
  }

  const validAttesters: string[] = []
  for (const sig of bundle.signatures.filter((s) => s.role === 'attester')) {
    if (!preimage) continue
    const res = verifyEvidenceSignature(sig, preimage, { expectedRole: 'attester' })
    if (res.valid) {
      validAttesters.push(normalizeHexLower(sig.signer.identityKey))
    } else {
      errors.push(`attester signature invalid: ${res.reason}`)
    }
  }
  if (opts?.requireAttester) {
    const needed = normalizeHexLower(opts.requireAttester)
    if (!validAttesters.includes(needed)) {
      errors.push(`missing required attester signature from ${needed}`)
    }
  }

  const commitmentByKey = new Map(bundle.payload.commitments.map((c) => [c.key, c]))
  const disclosedKeys: string[] = []
  let allDisclosedSettled = true

  for (const claim of bundle.disclosed) {
    const expected = commitmentByKey.get(claim.key)
    if (!expected) {
      errors.push(`disclosed claim ${claim.key} has no commitment in payload`)
      continue
    }
    if (!SALT_HEX_RE.test(claim.saltHex)) {
      errors.push(`disclosed claim ${claim.key} has invalid saltHex`)
      continue
    }
    if (expected.evidenceClass !== claim.evidenceClass) {
      errors.push(`disclosed claim ${claim.key} evidenceClass mismatch`)
      continue
    }
    const computed = computeClaimCommitment(claim)
    if (computed !== normalizeHexLower(expected.commitmentHex)) {
      errors.push(`disclosed claim ${claim.key} commitment mismatch`)
      continue
    }
    if (claim.evidenceClass !== 'settled') {
      allDisclosedSettled = false
    }
    disclosedKeys.push(claim.key)
  }

  if (opts?.requireSettledOnly && !allDisclosedSettled) {
    errors.push('bundle discloses non-settled claim(s) under requireSettledOnly policy')
  }

  return {
    valid: errors.length === 0,
    hashValid,
    claimsRootValid,
    subjectValid,
    validAttesters,
    disclosedKeys,
    allDisclosedSettled,
    errors,
  }
}

export function buildAgentReceiptView(
  bundle: TripleEntryReceiptBundle,
  scope: AgentEvidenceScope,
): AgentReceiptEvidenceView {
  const res = verifyReceiptBundle(bundle, { requireSettled: scope.requireSettled })
  return {
    readOnly: true,
    agentId: scope.agentId,
    kind: 'receipt',
    bundleId: bundle.payload.bundleId,
    bundleHash: bundle.bundleHash,
    verified: res.valid,
    countersigned: res.countersigned,
    isSettled: res.isSettled,
    settlementStatus: res.settlementStatus,
    initiatorIdentityKey: bundle.payload.initiatorIdentityKey,
    counterpartyIdentityKey: bundle.payload.counterpartyIdentityKey,
    currency: bundle.payload.currency,
    satoshis: bundle.payload.satoshis,
    ...(bundle.payload.assetOrigin ? { assetOrigin: bundle.payload.assetOrigin } : {}),
    outpoints: [...bundle.payload.outpoints],
    ...(bundle.payload.txid ? { txid: bundle.payload.txid } : {}),
    ...(bundle.payload.memoDigest ? { memoDigest: bundle.payload.memoDigest } : {}),
    ...(scope.allowMemo && bundle.payload.memo !== undefined
      ? { memo: bundle.payload.memo }
      : {}),
    beefVerified: res.beefValid,
    provenanceVerified: res.provenanceValid,
    errors: res.errors,
  }
}

export function buildAgentHandoverView(
  bundle: HandoverEvidenceBundle,
  scope: AgentEvidenceScope,
): AgentHandoverEvidenceView {
  const res = verifyHandoverBundle(bundle, { requireSettled: scope.requireSettled })
  return {
    readOnly: true,
    agentId: scope.agentId,
    kind: 'handover',
    bundleId: bundle.payload.bundleId,
    bundleHash: bundle.bundleHash,
    verified: res.valid,
    countersigned: res.countersigned,
    isSettled: res.isSettled,
    settlementStatus: res.settlementStatus,
    fromIdentityKey: bundle.payload.fromIdentityKey,
    toIdentityKey: bundle.payload.toIdentityKey,
    assetKind: bundle.payload.assetKind,
    ...(bundle.payload.assetOrigin ? { assetOrigin: bundle.payload.assetOrigin } : {}),
    ...(bundle.payload.fromOutpoint ? { fromOutpoint: bundle.payload.fromOutpoint } : {}),
    toOutpoint: bundle.payload.toOutpoint,
    ...(bundle.payload.txid ? { txid: bundle.payload.txid } : {}),
    handoverReason: bundle.payload.handoverReason,
    beefVerified: res.beefValid,
    provenanceVerified: res.provenanceValid,
    errors: res.errors,
  }
}

export function buildAgentReputationView(
  bundle: SelectiveReputationBundle,
  scope: AgentEvidenceScope,
): AgentReputationEvidenceView {
  const res = verifySelectiveReputationBundle(bundle, {
    requireSettledOnly: scope.requireSettled,
  })
  const allowed = scope.allowedReputationKeys
    ? new Set(scope.allowedReputationKeys)
    : null
  const visible = res.valid
    ? bundle.disclosed
        .filter((c) => !allowed || allowed.has(c.key))
        .filter((c) => !scope.requireSettled || c.evidenceClass === 'settled')
        .map((c) => ({
          key: c.key,
          value: c.value,
          evidenceClass: c.evidenceClass,
        }))
    : []
  return {
    readOnly: true,
    agentId: scope.agentId,
    kind: 'reputation',
    bundleId: bundle.payload.bundleId,
    bundleHash: bundle.bundleHash,
    subjectIdentityKey: bundle.payload.subjectIdentityKey,
    claimsRoot: bundle.payload.claimsRoot,
    verified: res.valid,
    validAttesters: res.validAttesters,
    claims: visible,
    hiddenClaimCount: Math.max(0, bundle.payload.commitments.length - visible.length),
    errors: res.errors,
  }
}

// ---------------------------------------------------------------------------
// Commercial-Order Reconciliation & Unexpected Duplicate-Receipt Guards
// ---------------------------------------------------------------------------

export type OverpaymentPolicy = 'accept-with-excess-credit' | 'reject-overpayment'

export type CommercialOrderExpectation = {
  orderId: string
  expectedPayeeIdentityKey: string
  /** Optional: restrict which payer identity may fulfill this order. */
  expectedPayerIdentityKey?: string
  currency: ReceiptCurrency
  expectedSatoshis: number
  expectedAssetOrigin?: string
  /** One-time destination locking script (e.g. fresh BRC-29 output) bound to this order. */
  expectedLockingScriptHex?: string
  createdAt: number
  /** Inclusive deadline (Unix ms). Receipts observed strictly after this are `expired`. */
  expiresAt: number
  overpaymentPolicy?: OverpaymentPolicy
  /** Default `true`: proposals and unconfirmed cheques never fulfill commercial orders unless opted in. */
  requireSettled?: boolean
  /** Default `false`: require mutual counterparty countersignature before fulfilling. */
  requireCountersigned?: boolean
  /** Default `true`: flag extra unrequested outputs paying the same script in the same tx. */
  rejectUnexpectedExtraOutputs?: boolean
}

export type ReconcileReceiptOptions = {
  /** Timestamp when the receipt was observed/evaluated (defaults to `receipt.payload.createdAt`). */
  observedAt?: number
  /** Optional externally computed BRC-29 remittance digest for repeated-delivery detection. */
  remittanceDigest?: string
  /** Optional observed locking script hex when no BEEF is attached on the receipt. */
  observedLockingScriptHex?: string
}

export type DuplicateDeliveryKind =
  | 'bundle-hash'
  | 'consumed-outpoint'
  | 'repeated-remittance'

export type UnexpectedDuplicatePaymentKind =
  | 'reused-script-resend'
  | 'order-already-fulfilled'
  | 'extra-output-on-same-tx'

export type ReceiptReconciliationOutcome =
  | {
      status: 'fulfilled'
      fulfillsOrder: true
      isDuplicate: false
      /** Invariant: reconciling one receipt never creates a second commercial order. */
      isAdditionalOrder: false
      requiresRefundOrCredit: false
      paidSatoshis: number
      expectedSatoshis: number
    }
  | {
      status: 'overpaid'
      fulfillsOrder: boolean
      isDuplicate: false
      isAdditionalOrder: false
      requiresRefundOrCredit: true
      paidSatoshis: number
      expectedSatoshis: number
      excessSatoshis: number
      policy: OverpaymentPolicy
    }
  | {
      status: 'underpaid'
      fulfillsOrder: false
      isDuplicate: false
      isAdditionalOrder: false
      requiresRefundOrCredit: boolean
      paidSatoshis: number
      expectedSatoshis: number
      shortfallSatoshis: number
      cumulativePaidSatoshis: number
    }
  | {
      status: 'expired'
      fulfillsOrder: false
      isDuplicate: false
      isAdditionalOrder: false
      requiresRefundOrCredit: boolean
      paidSatoshis: number
      expiresAt: number
      observedAt: number
    }
  | {
      status: 'duplicate-delivery'
      fulfillsOrder: false
      isDuplicate: true
      isAdditionalOrder: false
      requiresRefundOrCredit: false
      duplicateKind: DuplicateDeliveryKind
      originalOrderId: string
      originalBundleHash: string
    }
  | {
      status: 'unexpected-duplicate-payment'
      fulfillsOrder: false
      isDuplicate: true
      isAdditionalOrder: false
      requiresRefundOrCredit: true
      duplicateKind: UnexpectedDuplicatePaymentKind
      originalOrderId: string
      paidSatoshis: number
      detail: string
      extraOutputs?: UnexpectedExtraOutput[]
    }
  | {
      status: 'rejected'
      fulfillsOrder: false
      isDuplicate: false
      isAdditionalOrder: false
      requiresRefundOrCredit: false
      reason:
        | 'invalid-order'
        | 'invalid-receipt'
        | 'terms-mismatch'
        | 'not-countersigned'
        | 'not-settled'
      errors: string[]
    }

export type FulfilledOrderRecord = {
  orderId: string
  bundleHash: string
  txid?: string
  outpoints: string[]
  paidSatoshis: number
  expectedSatoshis: number
  excessSatoshis: number
  lockingScripts: string[]
  remittanceDigest?: string
}

export type AgentOrderReconciliationView = {
  readOnly: true
  agentId: string
  orderId: string
  bundleHash: string
  outcome: ReceiptReconciliationOutcome
}

function validateOrderExpectation(order: CommercialOrderExpectation): string[] {
  const errors: string[] = []
  if (!order.orderId?.trim()) errors.push('orderId is required')
  if (!isValidIdentityKey(order.expectedPayeeIdentityKey)) {
    errors.push('expectedPayeeIdentityKey is invalid')
  }
  if (order.expectedPayerIdentityKey && !isValidIdentityKey(order.expectedPayerIdentityKey)) {
    errors.push('expectedPayerIdentityKey is invalid')
  }
  if (!Number.isSafeInteger(order.expectedSatoshis) || order.expectedSatoshis <= 0) {
    errors.push('expectedSatoshis must be a positive integer')
  }
  if (order.currency === '1sat' && order.expectedSatoshis !== 1) {
    errors.push('1sat order requires expectedSatoshis === 1')
  }
  if (!Number.isSafeInteger(order.createdAt) || order.createdAt < 0) {
    errors.push('order.createdAt must be a non-negative integer')
  }
  if (!Number.isSafeInteger(order.expiresAt) || order.expiresAt < order.createdAt) {
    errors.push('order.expiresAt must be an integer >= order.createdAt')
  }
  if (
    order.expectedLockingScriptHex &&
    (!/^[0-9a-f]+$/i.test(order.expectedLockingScriptHex.trim()) ||
      order.expectedLockingScriptHex.trim().length % 2 !== 0)
  ) {
    errors.push('expectedLockingScriptHex must be valid hex')
  }
  return errors
}

/**
 * Stateful commercial-order reconciliation ledger sitting strictly above
 * wallet-level UTXO internalization (`internalizeAction`).
 *
 * Wallet custody may legitimately internalize any valid UTXO paid to a key the
 * wallet controls (including a third-party resend to a previously used BRC-29
 * script or an extra output). This ledger guarantees that:
 * - repeated deliveries (bundle hash, outpoint, or BRC-29 remittance) are
 *   idempotent no-ops (`duplicate-delivery`),
 * - resends to previously used scripts, second payments on fulfilled orders,
 *   and extra outputs on the same tx are flagged (`unexpected-duplicate-payment`),
 * - underpayments, overpayments, and post-expiry receipts are reconciled
 *   explicitly and NEVER misclassified as a second fulfilled commercial order.
 */
export class OrderReconciliationLedger {
  private readonly fulfilledOrders = new Map<string, FulfilledOrderRecord>()
  private readonly seenBundleHashes = new Map<string, string>()
  private readonly consumedOutpoints = new Map<string, { orderId: string; bundleHash: string }>()
  private readonly consumedRemittances = new Map<string, { orderId: string; bundleHash: string }>()
  private readonly usedScripts = new Map<string, { orderId: string; bundleHash: string }>()
  private readonly partialPaidByOrder = new Map<string, number>()

  isOrderFulfilled(orderId: string): boolean {
    return this.fulfilledOrders.has(orderId.trim())
  }

  getFulfillment(orderId: string): FulfilledOrderRecord | null {
    return this.fulfilledOrders.get(orderId.trim()) ?? null
  }

  getPartialSatoshis(orderId: string): number {
    return this.partialPaidByOrder.get(orderId.trim()) ?? 0
  }

  isScriptConsumed(lockingScriptHex: string): boolean {
    return this.usedScripts.has(normalizeHexLower(lockingScriptHex))
  }

  private recordProcessedMarkers(
    orderId: string,
    bundleHash: string,
    outpoints: readonly string[],
    remittanceDigest?: string,
  ): void {
    this.seenBundleHashes.set(bundleHash, orderId)
    for (const op of outpoints) {
      this.consumedOutpoints.set(normalizeHexLower(op), { orderId, bundleHash })
    }
    if (remittanceDigest) {
      this.consumedRemittances.set(normalizeHexLower(remittanceDigest), { orderId, bundleHash })
    }
  }

  reconcile(
    receipt: TripleEntryReceiptBundle,
    order: CommercialOrderExpectation,
    opts?: ReconcileReceiptOptions,
  ): ReceiptReconciliationOutcome {
    const orderErrors = validateOrderExpectation(order)
    if (orderErrors.length > 0) {
      return {
        status: 'rejected',
        fulfillsOrder: false,
        isDuplicate: false,
        isAdditionalOrder: false,
        requiresRefundOrCredit: false,
        reason: 'invalid-order',
        errors: orderErrors,
      }
    }

    const orderId = order.orderId.trim()
    const expectedScript = order.expectedLockingScriptHex
      ? normalizeHexLower(order.expectedLockingScriptHex)
      : undefined

    // Cryptographic & structural verification first (settlement/countersig checked below).
    const verify = verifyReceiptBundle(receipt, {
      expectedLockingScriptHex: expectedScript,
    })
    if (
      !verify.hashValid ||
      !verify.initiatorValid ||
      verify.duplicateOutpoints.length > 0 ||
      verify.beefValid === false ||
      verify.provenanceValid === false ||
      !verify.valid
    ) {
      return {
        status: 'rejected',
        fulfillsOrder: false,
        isDuplicate: false,
        isAdditionalOrder: false,
        requiresRefundOrCredit: false,
        reason: 'invalid-receipt',
        errors: verify.errors,
      }
    }

    const bundleHash = normalizeHexLower(receipt.bundleHash)
    const remittanceDigest =
      opts?.remittanceDigest?.trim().toLowerCase() ??
      receipt.payload.remittanceDigest?.trim().toLowerCase()

    // 1. Idempotent replay checks (repeated delivery of same receipt/outpoint/remittance).
    const priorByHash = this.seenBundleHashes.get(bundleHash)
    if (priorByHash) {
      return {
        status: 'duplicate-delivery',
        fulfillsOrder: false,
        isDuplicate: true,
        isAdditionalOrder: false,
        requiresRefundOrCredit: false,
        duplicateKind: 'bundle-hash',
        originalOrderId: priorByHash,
        originalBundleHash: bundleHash,
      }
    }

    for (const op of receipt.payload.outpoints) {
      const priorOp = this.consumedOutpoints.get(normalizeHexLower(op))
      if (priorOp) {
        return {
          status: 'duplicate-delivery',
          fulfillsOrder: false,
          isDuplicate: true,
          isAdditionalOrder: false,
          requiresRefundOrCredit: false,
          duplicateKind: 'consumed-outpoint',
          originalOrderId: priorOp.orderId,
          originalBundleHash: priorOp.bundleHash,
        }
      }
    }

    if (remittanceDigest) {
      const priorRemit = this.consumedRemittances.get(remittanceDigest)
      if (priorRemit) {
        return {
          status: 'duplicate-delivery',
          fulfillsOrder: false,
          isDuplicate: true,
          isAdditionalOrder: false,
          requiresRefundOrCredit: false,
          duplicateKind: 'repeated-remittance',
          originalOrderId: priorRemit.orderId,
          originalBundleHash: priorRemit.bundleHash,
        }
      }
    }

    // 2. Unexpected duplicate payment checks (new tx/output trying to reuse fulfilled order or script).
    const priorOrder = this.fulfilledOrders.get(orderId)
    if (priorOrder) {
      this.recordProcessedMarkers(orderId, bundleHash, receipt.payload.outpoints, remittanceDigest)
      return {
        status: 'unexpected-duplicate-payment',
        fulfillsOrder: false,
        isDuplicate: true,
        isAdditionalOrder: false,
        requiresRefundOrCredit: true,
        duplicateKind: 'order-already-fulfilled',
        originalOrderId: priorOrder.orderId,
        paidSatoshis: receipt.payload.satoshis,
        detail: `Order ${orderId} was already fulfilled by ${priorOrder.bundleHash}`,
      }
    }

    const candidateScripts = new Set<string>(verify.observedLockingScripts)
    if (opts?.observedLockingScriptHex) {
      candidateScripts.add(normalizeHexLower(opts.observedLockingScriptHex))
    }
    if (expectedScript) candidateScripts.add(expectedScript)
    for (const script of candidateScripts) {
      const priorScript = this.usedScripts.get(script)
      if (priorScript) {
        this.recordProcessedMarkers(orderId, bundleHash, receipt.payload.outpoints, remittanceDigest)
        return {
          status: 'unexpected-duplicate-payment',
          fulfillsOrder: false,
          isDuplicate: true,
          isAdditionalOrder: false,
          requiresRefundOrCredit: true,
          duplicateKind: 'reused-script-resend',
          originalOrderId: priorScript.orderId,
          paidSatoshis: receipt.payload.satoshis,
          detail: `Locking script was already consumed by fulfilled order ${priorScript.orderId}`,
        }
      }
    }

    if (
      (order.rejectUnexpectedExtraOutputs ?? true) &&
      verify.unexpectedExtraOutputs.length > 0
    ) {
      this.recordProcessedMarkers(orderId, bundleHash, receipt.payload.outpoints, remittanceDigest)
      const extraSats = verify.unexpectedExtraOutputs.reduce((sum, o) => sum + o.satoshis, 0)
      return {
        status: 'unexpected-duplicate-payment',
        fulfillsOrder: false,
        isDuplicate: true,
        isAdditionalOrder: false,
        requiresRefundOrCredit: true,
        duplicateKind: 'extra-output-on-same-tx',
        originalOrderId: orderId,
        paidSatoshis: receipt.payload.satoshis + extraSats,
        detail: `Transaction contains ${verify.unexpectedExtraOutputs.length} extra output(s) paying the same script`,
        extraOutputs: verify.unexpectedExtraOutputs,
      }
    }

    // 3. Order terms & identity binding checks.
    const termErrors: string[] = []
    if (receipt.payload.orderId && receipt.payload.orderId !== orderId) {
      termErrors.push(`receipt orderId (${receipt.payload.orderId}) does not match ${orderId}`)
    }
    if (
      normalizeHexLower(receipt.payload.counterpartyIdentityKey) !==
      normalizeHexLower(order.expectedPayeeIdentityKey)
    ) {
      termErrors.push('receipt counterpartyIdentityKey does not match expectedPayeeIdentityKey')
    }
    if (
      order.expectedPayerIdentityKey &&
      normalizeHexLower(receipt.payload.initiatorIdentityKey) !==
        normalizeHexLower(order.expectedPayerIdentityKey)
    ) {
      termErrors.push('receipt initiatorIdentityKey does not match expectedPayerIdentityKey')
    }
    if (receipt.payload.currency !== order.currency) {
      termErrors.push(`receipt currency (${receipt.payload.currency}) does not match ${order.currency}`)
    }
    if (
      order.expectedAssetOrigin &&
      normalizeHexLower(receipt.payload.assetOrigin ?? '') !==
        normalizeHexLower(order.expectedAssetOrigin)
    ) {
      termErrors.push('receipt assetOrigin does not match expectedAssetOrigin')
    }
    if (
      expectedScript &&
      receipt.payload.lockingScriptHex &&
      normalizeHexLower(receipt.payload.lockingScriptHex) !== expectedScript
    ) {
      termErrors.push('receipt lockingScriptHex does not match expectedLockingScriptHex')
    }
    if (termErrors.length > 0) {
      return {
        status: 'rejected',
        fulfillsOrder: false,
        isDuplicate: false,
        isAdditionalOrder: false,
        requiresRefundOrCredit: false,
        reason: 'terms-mismatch',
        errors: termErrors,
      }
    }

    // 4. Countersignature & settlement gates (do NOT consume outpoint so a later settled receipt can promote it).
    if (order.requireCountersigned && !verify.countersigned) {
      return {
        status: 'rejected',
        fulfillsOrder: false,
        isDuplicate: false,
        isAdditionalOrder: false,
        requiresRefundOrCredit: false,
        reason: 'not-countersigned',
        errors: ['order requires a mutually countersigned receipt'],
      }
    }
    if ((order.requireSettled ?? true) && !verify.isSettled) {
      return {
        status: 'rejected',
        fulfillsOrder: false,
        isDuplicate: false,
        isAdditionalOrder: false,
        requiresRefundOrCredit: false,
        reason: 'not-settled',
        errors: [`order requires settled receipt (got ${verify.settlementStatus})`],
      }
    }

    // 5. Expiry check.
    const observedAt = opts?.observedAt ?? receipt.payload.createdAt
    if (observedAt > order.expiresAt) {
      this.recordProcessedMarkers(orderId, bundleHash, receipt.payload.outpoints, remittanceDigest)
      return {
        status: 'expired',
        fulfillsOrder: false,
        isDuplicate: false,
        isAdditionalOrder: false,
        requiresRefundOrCredit: receipt.payload.satoshis > 0,
        paidSatoshis: receipt.payload.satoshis,
        expiresAt: order.expiresAt,
        observedAt,
      }
    }

    // 6. Exact vs underpaid vs overpaid reconciliation.
    const paidSatoshis = receipt.payload.satoshis
    if (paidSatoshis < order.expectedSatoshis) {
      this.recordProcessedMarkers(orderId, bundleHash, receipt.payload.outpoints, remittanceDigest)
      const cumulativePaidSatoshis = (this.partialPaidByOrder.get(orderId) ?? 0) + paidSatoshis
      this.partialPaidByOrder.set(orderId, cumulativePaidSatoshis)
      return {
        status: 'underpaid',
        fulfillsOrder: false,
        isDuplicate: false,
        isAdditionalOrder: false,
        requiresRefundOrCredit: paidSatoshis > 0,
        paidSatoshis,
        expectedSatoshis: order.expectedSatoshis,
        shortfallSatoshis: order.expectedSatoshis - paidSatoshis,
        cumulativePaidSatoshis,
      }
    }

    if (paidSatoshis > order.expectedSatoshis) {
      const policy: OverpaymentPolicy = order.overpaymentPolicy ?? 'accept-with-excess-credit'
      const fulfillsOrder = policy === 'accept-with-excess-credit'
      const excessSatoshis = paidSatoshis - order.expectedSatoshis
      this.recordProcessedMarkers(orderId, bundleHash, receipt.payload.outpoints, remittanceDigest)
      if (fulfillsOrder) {
        const scripts = [...candidateScripts]
        this.fulfilledOrders.set(orderId, {
          orderId,
          bundleHash,
          txid: receipt.payload.txid,
          outpoints: [...receipt.payload.outpoints],
          paidSatoshis,
          expectedSatoshis: order.expectedSatoshis,
          excessSatoshis,
          lockingScripts: scripts,
          remittanceDigest,
        })
        for (const s of scripts) {
          this.usedScripts.set(s, { orderId, bundleHash })
        }
      }
      return {
        status: 'overpaid',
        fulfillsOrder,
        isDuplicate: false,
        isAdditionalOrder: false,
        requiresRefundOrCredit: true,
        paidSatoshis,
        expectedSatoshis: order.expectedSatoshis,
        excessSatoshis,
        policy,
      }
    }

    // Exact match — fulfill this single commercial order and retire its script.
    this.recordProcessedMarkers(orderId, bundleHash, receipt.payload.outpoints, remittanceDigest)
    const scripts = [...candidateScripts]
    this.fulfilledOrders.set(orderId, {
      orderId,
      bundleHash,
      txid: receipt.payload.txid,
      outpoints: [...receipt.payload.outpoints],
      paidSatoshis,
      expectedSatoshis: order.expectedSatoshis,
      excessSatoshis: 0,
      lockingScripts: scripts,
      remittanceDigest,
    })
    for (const s of scripts) {
      this.usedScripts.set(s, { orderId, bundleHash })
    }
    return {
      status: 'fulfilled',
      fulfillsOrder: true,
      isDuplicate: false,
      isAdditionalOrder: false,
      requiresRefundOrCredit: false,
      paidSatoshis,
      expectedSatoshis: order.expectedSatoshis,
    }
  }
}

export function buildAgentOrderReconciliationView(
  outcome: ReceiptReconciliationOutcome,
  orderId: string,
  bundleHash: string,
  agentId: string,
): AgentOrderReconciliationView {
  return {
    readOnly: true,
    agentId,
    orderId,
    bundleHash,
    outcome,
  }
}

