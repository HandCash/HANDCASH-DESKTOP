import { Hash, LockingScript, PublicKey, Transaction, TransactionSignature, Utils, UnlockingScript } from '@bsv/sdk'
import { cloneTxForSigning, inputScriptValid, sighashPreimage, sourceOutputOf, sourceTxidOf } from '../txInputs'
import {
  BNT_HOLDER_SCOPE,
  BNT_ISSUER_SCOPE,
  BNT_SALE_SCOPE,
  bntHeldLock,
  bntIssuerUnlock,
  bntKeyReleaseUnlock,
  bntOpenUnlock,
  bntReleaseUnlock,
  readBnt,
  sameRules,
} from './script'
import type { BntDeploy } from './validity'

/** BRC-253 §§4–6: bounded, holder-signed acceptor-funded proposal.
 * This is validation, NOT acceptance: callers must still verify linkage/policy,
 * reserve durably, fund, countersign and persist before replying.
 */
export type IptProposal = {
  requestId: string
  ef: number[]
  assetId: string
  inputs: string[]
  holders: string[]
  amount: bigint
}
export const IPT_PROPOSAL_MAX_BYTES = 1024 * 1024
export const IPT_PROPOSAL_MAX_INPUTS = 100
export const IPT_PROPOSAL_MAX_OUTPUTS = 100

/** The commitment is to the exact EF bytes, not JSON or a reconstructed txid. */
export function iptRequestId(ef: number[]): string {
  if (ef.length === 0 || ef.length > IPT_PROPOSAL_MAX_BYTES ||
      ef.some((byte) => !Number.isInteger(byte) || byte < 0 || byte > 255)) {
    throw new Error('Invalid IPT proposal bytes')
  }
  return Utils.toHex(Hash.sha256(ef))
}

/** Requires trusted deploy facts and exact source scripts from the accepted set.
 * EF parent values alone never establish that an input belongs to that set.
 * Authority/mint and sender-funded trades deliberately have separate validators.
 */
export function validateIptProposal(
  ef: number[],
  deploy: BntDeploy,
  accepted: ReadonlyMap<string, { satoshis: number; lockingScript: string }>,
): IptProposal {
  const requestId = iptRequestId(ef)
  if (deploy.rules.mode !== 'countersign') throw new Error('Not an IPT deploy')
  const tx = Transaction.fromEF(ef)
  if (tx.inputs.length === 0 || tx.inputs.length > IPT_PROPOSAL_MAX_INPUTS ||
      tx.outputs.length === 0 || tx.outputs.length > IPT_PROPOSAL_MAX_OUTPUTS) {
    throw new Error('Invalid IPT proposal size')
  }
  const inputs: string[] = []
  let amount = 0n
  for (let vin = 0; vin < tx.inputs.length; vin++) {
    const input = tx.inputs[vin]!
    if (input.sequence !== 0xffffffff) throw new Error('IPT inputs must have final sequences')
    const outpoint = `${sourceTxidOf(tx, vin)}.${input.sourceOutputIndex}`
    const source = sourceOutputOf(tx, vin)
    const known = accepted.get(outpoint)
    if (inputs.includes(outpoint) || !source || !known || source.satoshis !== 1 ||
        known.satoshis !== source.satoshis || known.lockingScript !== source.lockingScript.toHex()) {
      throw new Error('IPT input is duplicate or not in the accepted set')
    }
    const parsed = readBnt(source.lockingScript)
    if (!parsed || parsed.form !== 'held' || parsed.assetId !== deploy.assetId ||
        !sameRules(parsed.clause, deploy.rules)) throw new Error('Invalid IPT input clause')
    const chunks = input.unlockingScript?.chunks ?? []
    const signature = chunks[0]?.data
    if (chunks.length !== 1 || !signature?.length || signature[signature.length - 1] !== BNT_HOLDER_SCOPE) {
      throw new Error('IPT holder must sign with ALL|ANYONECANPAY|FORKID')
    }
    // Holder signs the original full source script, not a substituted P2PK
    // script. The issuer branch is intentionally incomplete at this stage.
    const decoded = TransactionSignature.fromChecksigFormat(signature)
    if (!decoded.verify(Hash.sha256(sighashPreimage(tx, vin, BNT_HOLDER_SCOPE)), PublicKey.fromString(parsed.clause.holder))) {
      throw new Error('Invalid IPT holder signature')
    }
    inputs.push(outpoint)
    amount += parsed.amount
  }
  let sent = 0n
  const holders: string[] = []
  for (const output of tx.outputs) {
    const parsed = readBnt(output.lockingScript)
    if (output.satoshis !== 1 || !parsed || parsed.form !== 'held' ||
        parsed.assetId !== deploy.assetId || !sameRules(parsed.clause, deploy.rules)) {
      throw new Error('Invalid IPT output clause')
    }
    sent += parsed.amount
    holders.push(parsed.clause.holder)
  }
  if (sent !== amount) throw new Error('IPT proposal does not conserve units')
  return { requestId, ef: [...ef], assetId: deploy.assetId, inputs, holders, amount }
}

/** BRC-253 §4 holder-side proposal builder for acceptor-funded transfers.
 * Builds 1-satoshi held outputs under `deploy.rules`, signs each input with
 * `ALL|ANYONECANPAY|FORKID` (`0xC1`) on isolated transaction snapshots, and
 * validates the exact EF before returning. Does not reserve or broadcast.
 */
export async function buildIptProposal(args: {
  deploy: BntDeploy
  inputs: ReadonlyArray<{ tx: Transaction; vout: number }>
  outputs: ReadonlyArray<{ holder: string; amount: bigint }>
  signHolder: (tx: Transaction, vin: number, scope: number) => Promise<number[]>
}): Promise<IptProposal> {
  if (args.deploy.rules.mode !== 'countersign') throw new Error('Not an IPT deploy')
  if (args.inputs.length === 0 || args.inputs.length > IPT_PROPOSAL_MAX_INPUTS ||
      args.outputs.length === 0 || args.outputs.length > IPT_PROPOSAL_MAX_OUTPUTS) {
    throw new Error('Invalid IPT proposal size')
  }
  const tx = new Transaction()
  const accepted = new Map<string, { satoshis: number; lockingScript: string }>()
  let totalIn = 0n
  for (const item of args.inputs) {
    const source = Number.isInteger(item.vout) && item.vout >= 0 ? item.tx.outputs[item.vout] : undefined
    const outpoint = `${item.tx.id('hex')}.${item.vout}`
    const parsed = source ? readBnt(source.lockingScript) : null
    if (!source || source.satoshis !== 1 || accepted.has(outpoint) ||
        !parsed || parsed.form !== 'held' || parsed.assetId !== args.deploy.assetId ||
        !sameRules(parsed.clause, args.deploy.rules)) {
      throw new Error('Invalid IPT proposal input')
    }
    accepted.set(outpoint, { satoshis: source.satoshis, lockingScript: source.lockingScript.toHex() })
    totalIn += parsed.amount
    tx.addInput({ sourceTransaction: item.tx, sourceOutputIndex: item.vout, unlockingScript: new UnlockingScript(), sequence: 0xffffffff })
  }
  let totalOut = 0n
  for (const out of args.outputs) {
    if (out.amount <= 0n) throw new Error('Invalid IPT output amount')
    totalOut += out.amount
    tx.addOutput({
      satoshis: 1,
      lockingScript: bntHeldLock({ assetId: args.deploy.assetId, amount: out.amount, clause: { ...args.deploy.rules, holder: out.holder } }),
    })
  }
  if (totalOut !== totalIn) throw new Error('IPT proposal does not conserve units')
  const unsignedEf = tx.toEF()
  for (let vin = 0; vin < args.inputs.length; vin++) {
    const sig = await args.signHolder(Transaction.fromEF(unsignedEf), vin, BNT_HOLDER_SCOPE)
    if (!sig.length || sig[sig.length - 1] !== BNT_HOLDER_SCOPE) {
      throw new Error('IPT holder must sign with ALL|ANYONECANPAY|FORKID')
    }
    tx.inputs[vin]!.unlockingScript = bntOpenUnlock(sig)
  }
  return validateIptProposal(tx.toEF(), args.deploy, accepted)
}

/** BRC-253 §6 singleton acceptor-funded signing. Call ONLY after policy,
 * linkage and durable reservation. The fee output is consumed in full with no
 * change: holder signatures already bind every output. No broadcast occurs.
 * Funding must be reserved by the caller and its ownership checked separately.
 */
export async function signIptProposal(args: {
  ef: number[]
  deploy: BntDeploy
  accepted: ReadonlyMap<string, { satoshis: number; lockingScript: string }>
  fee: { tx: Transaction; vout: number }
  minimumFee: number
  signIssuer: (tx: Transaction, vin: number, scope: number) => Promise<number[]>
  signFee: (tx: Transaction, vin: number, scope: number) => Promise<UnlockingScript>
}): Promise<{ requestId: string; tx: Transaction; signedEf: number[] }> {
  const proposal = validateIptProposal(args.ef, args.deploy, args.accepted)
  if (args.deploy.rules.mode !== 'countersign' || args.deploy.rules.issuer.keys.length !== 1 ||
      args.deploy.rules.issuer.m !== 1) throw new Error('Shared IPT signing requires its own finality path')
  const tx = Transaction.fromEF(args.ef)
  const feeOut = args.fee.tx.outputs[args.fee.vout]
  const feeOutpoint = `${args.fee.tx.id('hex')}.${args.fee.vout}`
  const deficit = tx.outputs.length - tx.inputs.length
  if (!Number.isInteger(args.fee.vout) || args.fee.vout < 0 || !feeOut ||
      !Number.isSafeInteger(feeOut.satoshis) || !Number.isSafeInteger(args.minimumFee) ||
      args.minimumFee < 1 || feeOut.satoshis! - deficit < args.minimumFee ||
      readBnt(feeOut.lockingScript) || proposal.inputs.includes(feeOutpoint)) {
    throw new Error('Invalid IPT fee source')
  }
  tx.addInput({ sourceTransaction: args.fee.tx, sourceOutputIndex: args.fee.vout, unlockingScript: new UnlockingScript(), sequence: 0xffffffff })
  // Signing callbacks receive copies: they return signatures, never edits.
  for (let vin = 0; vin < proposal.inputs.length; vin++) {
    const holderSignature = tx.inputs[vin]!.unlockingScript!.chunks[0]!.data!
    const issuerSignature = await args.signIssuer(cloneTxForSigning(tx), vin, BNT_ISSUER_SCOPE)
    if (issuerSignature[issuerSignature.length - 1] !== BNT_ISSUER_SCOPE) throw new Error('Invalid IPT issuer scope')
    tx.inputs[vin]!.unlockingScript = bntIssuerUnlock({ issuerSignatures: [issuerSignature], shared: false, holderSignature })
  }
  const feeVin = tx.inputs.length - 1
  tx.inputs[feeVin]!.unlockingScript = await args.signFee(cloneTxForSigning(tx), feeVin, BNT_ISSUER_SCOPE)
  if (tx.inputs.some((_, vin) => !inputScriptValid(tx, vin))) throw new Error('Invalid completed IPT signatures')
  const signedEf = tx.toEF()
  validateIptAcceptance(args.ef, signedEf, args.deploy, args.accepted)
  return { requestId: proposal.requestId, tx, signedEf }
}

/** BRC-253 §7: the completed transaction, not the transport identity, proves
 * singleton acceptance. Bind it to the exact holder proposal before crediting
 * or broadcasting. This does not prove the fee input unspent or chain ancestry.
 */
export function validateIptAcceptance(
  proposalEf: number[],
  signedEf: number[],
  deploy: BntDeploy,
  accepted: ReadonlyMap<string, { satoshis: number; lockingScript: string }>,
): { requestId: string; tx: Transaction } {
  const proposal = validateIptProposal(proposalEf, deploy, accepted)
  if (deploy.rules.mode !== 'countersign' || deploy.rules.issuer.m !== 1 || deploy.rules.issuer.keys.length !== 1) {
    throw new Error('Not a singleton IPT acceptance')
  }
  iptRequestId(signedEf)
  const original = Transaction.fromEF(proposalEf)
  const tx = Transaction.fromEF(signedEf)
  if (tx.version !== original.version || tx.lockTime !== original.lockTime ||
      tx.inputs.length !== original.inputs.length + 1 || tx.outputs.length !== original.outputs.length ||
      tx.outputs.some((output, index) => output.satoshis !== original.outputs[index]!.satoshis ||
        output.lockingScript.toHex() !== original.outputs[index]!.lockingScript.toHex())) {
    throw new Error('IPT acceptance changed the proposal')
  }
  for (let vin = 0; vin < original.inputs.length; vin++) {
    const input = tx.inputs[vin]!
    const source = sourceOutputOf(tx, vin)
    const expected = sourceOutputOf(original, vin)!
    const chunks = input.unlockingScript?.chunks ?? []
    const holder = original.inputs[vin]!.unlockingScript!.chunks[0]!.data!
    if (sourceTxidOf(tx, vin) !== sourceTxidOf(original, vin) ||
        input.sourceOutputIndex !== original.inputs[vin]!.sourceOutputIndex ||
        input.sequence !== 0xffffffff || !source || source.satoshis !== expected.satoshis ||
        source.lockingScript.toHex() !== expected.lockingScript.toHex() ||
        chunks.length !== 3 || !chunks[0]?.data || chunks[1]?.op !== 81 ||
        chunks[0].data.at(-1) !== BNT_ISSUER_SCOPE ||
        Utils.toHex(chunks[2]?.data ?? []) !== Utils.toHex(holder)) {
      throw new Error('IPT acceptance changed an asset input')
    }
  }
  const feeVin = tx.inputs.length - 1
  const fee = sourceOutputOf(tx, feeVin)
  const feeOutpoint = `${sourceTxidOf(tx, feeVin)}.${tx.inputs[feeVin]!.sourceOutputIndex}`
  if (!fee || !Number.isSafeInteger(fee.satoshis) || fee.satoshis! < 1 || readBnt(fee.lockingScript) ||
      fee.satoshis! + original.inputs.length <= tx.outputs.reduce((sum, output) => sum + output.satoshis!, 0) ||
      proposal.inputs.includes(feeOutpoint) || tx.inputs[feeVin]!.sequence !== 0xffffffff ||
      tx.inputs.some((_, vin) => !inputScriptValid(tx, vin))) {
    throw new Error('Invalid IPT acceptance signatures or fee input')
  }
  return { requestId: proposal.requestId, tx }
}

export type IptSenderFundedProposal = {
  requestId: string
  ef: number[]
  assetId: string
  /** Input indexes carrying countersigned outputs of `assetId`. */
  assetVins: number[]
  inputs: string[]
  /** Holder key for each countersigned output, indexed by vout. */
  assetOutputs: Array<{ vout: number; holder: string; amount: bigint }>
  /** True when any asset input was signed 0xC3 (SINGLE|ANYONECANPAY|FORKID). */
  hasSaleInput: boolean
  amount: bigint
}

/** BRC-253 §6 sender-funded trade & shared-issuer proposal validator.
 * Asset inputs come first (signed 0xC1 or 0xC3 when bound output is plain);
 * plain funding inputs follow and must be signed ALL|FORKID (0x41) and valid.
 */
export function validateIptSenderFundedProposal(
  ef: number[],
  deploy: BntDeploy,
  accepted: ReadonlyMap<string, { satoshis: number; lockingScript: string }>,
): IptSenderFundedProposal {
  const requestId = iptRequestId(ef)
  if (deploy.rules.mode !== 'countersign') throw new Error('Not an IPT deploy')
  const tx = Transaction.fromEF(ef)
  if (tx.inputs.length < 2 || tx.inputs.length > IPT_PROPOSAL_MAX_INPUTS ||
      tx.outputs.length === 0 || tx.outputs.length > IPT_PROPOSAL_MAX_OUTPUTS) {
    throw new Error('Invalid sender-funded IPT proposal size')
  }
  const assetVins: number[] = []
  const inputs: string[] = []
  const seen = new Set<string>()
  let inAmount = 0n
  let hasSaleInput = false
  let sawPlainInput = false
  let sawAllForkidFunding = false
  for (let vin = 0; vin < tx.inputs.length; vin++) {
    const input = tx.inputs[vin]!
    if (input.sequence !== 0xffffffff) throw new Error('IPT inputs must have final sequences')
    const outpoint = `${sourceTxidOf(tx, vin)}.${input.sourceOutputIndex}`
    const source = sourceOutputOf(tx, vin)
    if (!source || seen.has(outpoint)) throw new Error('Duplicate or missing IPT proposal input')
    seen.add(outpoint)
    const parsed = readBnt(source.lockingScript)
    if (parsed && parsed.form === 'held' && parsed.assetId === deploy.assetId) {
      if (sawPlainInput) throw new Error('Countersigned inputs must precede plain funding inputs')
      const known = accepted.get(outpoint)
      if (!known || source.satoshis !== 1 || known.satoshis !== 1 ||
          known.lockingScript !== source.lockingScript.toHex() || !sameRules(parsed.clause, deploy.rules)) {
        throw new Error('IPT input is not in the accepted set')
      }
      const chunks = input.unlockingScript?.chunks ?? []
      const sig = chunks[0]?.data
      const scope = sig?.length ? sig[sig.length - 1] : 0
      if (chunks.length !== 1 || !sig?.length || (scope !== BNT_HOLDER_SCOPE && scope !== BNT_SALE_SCOPE)) {
        throw new Error('IPT holder must sign 0xC1 or 0xC3')
      }
      if (scope === BNT_SALE_SCOPE) {
        const bound = tx.outputs[vin]
        if (!bound || readBnt(bound.lockingScript)) {
          throw new Error('0xC3 sale input must bind an existing plain output')
        }
        hasSaleInput = true
      }
      const decoded = TransactionSignature.fromChecksigFormat(sig)
      if (!decoded.verify(Hash.sha256(sighashPreimage(tx, vin, scope)), PublicKey.fromString(parsed.clause.holder))) {
        throw new Error('Invalid IPT holder signature')
      }
      assetVins.push(vin)
      inputs.push(outpoint)
      inAmount += parsed.amount
    } else {
      sawPlainInput = true
      const chunks = input.unlockingScript?.chunks ?? []
      const firstSig = chunks[0]?.data
      const scope = firstSig?.length ? firstSig[firstSig.length - 1] : 0
      const validOfferSale = hasSaleInput && scope === BNT_SALE_SCOPE && Boolean(tx.outputs[vin]) && !readBnt(tx.outputs[vin]!.lockingScript)
      if (!firstSig?.length || (scope !== BNT_ISSUER_SCOPE && !validOfferSale) || !inputScriptValid(tx, vin)) {
        throw new Error('Plain funding input must be validly signed ALL|FORKID')
      }
      if (scope === BNT_ISSUER_SCOPE) sawAllForkidFunding = true
    }
  }
  if (assetVins.length === 0 || !sawPlainInput || !sawAllForkidFunding) {
    throw new Error('Sender-funded IPT proposal requires both asset and plain funding inputs')
  }
  const assetOutputs: Array<{ vout: number; holder: string; amount: bigint }> = []
  let outAmount = 0n
  for (let vout = 0; vout < tx.outputs.length; vout++) {
    const out = tx.outputs[vout]!
    const parsed = readBnt(out.lockingScript)
    if (!parsed || parsed.form !== 'held') continue
    if (parsed.assetId !== deploy.assetId) continue
    if (out.satoshis !== 1 || !sameRules(parsed.clause, deploy.rules)) {
      throw new Error('Invalid IPT output clause')
    }
    outAmount += parsed.amount
    assetOutputs.push({ vout, holder: parsed.clause.holder, amount: parsed.amount })
  }
  if (outAmount !== inAmount) throw new Error('Sender-funded IPT proposal does not conserve units')
  return { requestId, ef: [...ef], assetId: deploy.assetId, assetVins, inputs, assetOutputs, hasSaleInput, amount: inAmount }
}

/** BRC-253 §6 cosigner / sender-funded countersignature producer.
 * Adds no fee input; returns one ALL|FORKID issuer signature per asset input.
 */
export async function cosignIptInputs(args: {
  ef: number[]
  deploy: BntDeploy
  accepted: ReadonlyMap<string, { satoshis: number; lockingScript: string }>
  signIssuer: (tx: Transaction, vin: number, scope: number) => Promise<number[]>
}): Promise<{ requestId: string; signatures: number[][] }> {
  const proposal = validateIptSenderFundedProposal(args.ef, args.deploy, args.accepted)
  const signatures: number[][] = []
  for (const vin of proposal.assetVins) {
    const sig = await args.signIssuer(Transaction.fromEF(args.ef), vin, BNT_ISSUER_SCOPE)
    if (!sig.length || sig[sig.length - 1] !== BNT_ISSUER_SCOPE) {
      throw new Error('Invalid IPT cosigner scope')
    }
    signatures.push([...sig])
  }
  return { requestId: proposal.requestId, signatures }
}

/** BRC-253 §6 assemble singleton or m-of-n issuer cosignatures in key order
 * onto a sender-funded IPT transaction and verify every input script.
 */
export function assembleIptCosignatures(args: {
  ef: number[]
  deploy: BntDeploy
  accepted: ReadonlyMap<string, { satoshis: number; lockingScript: string }>
  cosignatures: ReadonlyMap<string, readonly number[][]>
}): { requestId: string; tx: Transaction; signedEf: number[] } {
  const proposal = validateIptSenderFundedProposal(args.ef, args.deploy, args.accepted)
  if (args.deploy.rules.mode !== 'countersign') throw new Error('Not an IPT deploy')
  const { m, keys } = args.deploy.rules.issuer
  const orderedKeys = keys.filter((k) => args.cosignatures.has(k)).slice(0, m)
  if (orderedKeys.length < m) throw new Error(`Need ${m} issuer cosignatures, got ${orderedKeys.length}`)
  const tx = Transaction.fromEF(args.ef)
  const shared = keys.length > 1
  for (let i = 0; i < proposal.assetVins.length; i++) {
    const vin = proposal.assetVins[i]!
    const holderSignature = tx.inputs[vin]!.unlockingScript!.chunks[0]!.data!
    const issuerSignatures = orderedKeys.map((k) => {
      const sigs = args.cosignatures.get(k)!
      const sig = sigs[i]
      if (!sig?.length || sig[sig.length - 1] !== BNT_ISSUER_SCOPE) {
        throw new Error('Missing or invalid cosignature for asset input')
      }
      return [...sig]
    })
    tx.inputs[vin]!.unlockingScript = bntIssuerUnlock({ issuerSignatures, shared, holderSignature })
  }
  if (tx.inputs.some((_, vin) => !inputScriptValid(tx, vin))) {
    throw new Error('Invalid assembled IPT cosignatures')
  }
  return { requestId: proposal.requestId, tx, signedEf: tx.toEF() }
}

/** BRC-253 §9 after-release holder-funded transfer builder.
 * Unlocks every asset input on the release branch (hash secret or k release
 * signatures) with the holder's 0xC1 signature, plus a holder fee input.
 */
export async function buildIptReleasedTransfer(args: {
  deploy: BntDeploy
  inputs: ReadonlyArray<{ tx: Transaction; vout: number }>
  outputs: ReadonlyArray<{ holder: string; amount: bigint }>
  fee: { tx: Transaction; vout: number }
  change?: { lockingScript: string; satoshis: number }
  release: { kind: 'hash'; secret: number[] } | { kind: 'keys'; signRelease: (tx: Transaction, vin: number, scope: number) => Promise<number[][]> }
  signHolder: (tx: Transaction, vin: number, scope: number) => Promise<number[]>
  signFee: (tx: Transaction, vin: number, scope: number) => Promise<UnlockingScript>
}): Promise<{ tx: Transaction; ef: number[] }> {
  if (args.deploy.rules.mode !== 'countersign') throw new Error('Not an IPT deploy')
  if (args.deploy.rules.release.kind !== args.release.kind) throw new Error('Release kind does not match deploy')
  if (args.inputs.length === 0 || args.inputs.length > IPT_PROPOSAL_MAX_INPUTS ||
      args.outputs.length === 0 || args.outputs.length > IPT_PROPOSAL_MAX_OUTPUTS) {
    throw new Error('Invalid released IPT transfer size')
  }
  const tx = new Transaction()
  let totalIn = 0n
  const seen = new Set<string>()
  for (const item of args.inputs) {
    const source = item.tx.outputs[item.vout]
    const outpoint = `${item.tx.id('hex')}.${item.vout}`
    const parsed = source ? readBnt(source.lockingScript) : null
    if (!source || source.satoshis !== 1 || seen.has(outpoint) || !parsed || parsed.form !== 'held' ||
        parsed.assetId !== args.deploy.assetId || !sameRules(parsed.clause, args.deploy.rules)) {
      throw new Error('Invalid released IPT input')
    }
    seen.add(outpoint)
    totalIn += parsed.amount
    tx.addInput({ sourceTransaction: item.tx, sourceOutputIndex: item.vout, unlockingScript: new UnlockingScript(), sequence: 0xffffffff })
  }
  const feeSource = args.fee.tx.outputs[args.fee.vout]
  const feeOutpoint = `${args.fee.tx.id('hex')}.${args.fee.vout}`
  if (!feeSource || !feeSource.satoshis || seen.has(feeOutpoint) || readBnt(feeSource.lockingScript)) {
    throw new Error('Invalid released IPT fee input')
  }
  tx.addInput({ sourceTransaction: args.fee.tx, sourceOutputIndex: args.fee.vout, unlockingScript: new UnlockingScript(), sequence: 0xffffffff })
  let totalOut = 0n
  for (const out of args.outputs) {
    if (out.amount <= 0n) throw new Error('Invalid released IPT output amount')
    totalOut += out.amount
    tx.addOutput({
      satoshis: 1,
      lockingScript: bntHeldLock({ assetId: args.deploy.assetId, amount: out.amount, clause: { ...args.deploy.rules, holder: out.holder } }),
    })
  }
  if (totalOut !== totalIn) throw new Error('Released IPT transfer does not conserve units')
  if (args.change && args.change.satoshis > 0) {
    tx.addOutput({ satoshis: args.change.satoshis, lockingScript: LockingScript.fromHex(args.change.lockingScript) })
  }
  for (let vin = 0; vin < args.inputs.length; vin++) {
    const holderSig = await args.signHolder(cloneTxForSigning(tx), vin, BNT_HOLDER_SCOPE)
    if (!holderSig.length || holderSig[holderSig.length - 1] !== BNT_HOLDER_SCOPE) {
      throw new Error('Invalid holder signature scope')
    }
    if (args.release.kind === 'hash') {
      tx.inputs[vin]!.unlockingScript = bntReleaseUnlock(args.release.secret, holderSig)
    } else {
      const relSigs = await args.release.signRelease(cloneTxForSigning(tx), vin, BNT_ISSUER_SCOPE)
      tx.inputs[vin]!.unlockingScript = bntKeyReleaseUnlock(relSigs, holderSig)
    }
  }
  const feeVin = tx.inputs.length - 1
  tx.inputs[feeVin]!.unlockingScript = await args.signFee(cloneTxForSigning(tx), feeVin, BNT_ISSUER_SCOPE)
  if (tx.inputs.some((_, vin) => !inputScriptValid(tx, vin))) {
    throw new Error('Invalid released IPT transfer signatures')
  }
  return { tx, ef: tx.toEF() }
}
