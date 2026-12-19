import { Hash, Transaction, Utils, type PrivateKey } from '@bsv/sdk'
import {
  BAP_BASKET,
  BAP_KEY_ID,
  BAP_PROTOCOL_ID,
  BAP_REVOKED_ADDRESS,
  IMPORTED_BAP_BASKET,
  bapAddress,
  bapAliasScript,
  bapIdFor,
  bapIdScript,
  bapKey,
  bFileScript,
} from './bapRecords'
import { abortQuietly, sendWithAnchor, withSigmaAnchor } from './identityIssuance'
import { identityLinkScript, identityLinkScriptMaxBytes } from './identityLink'
import {
  bapIdentityLinks,
  bapKeyChain,
  buildIssuerIdentityPackage,
  currentIssuerSigningKey,
  issuerIdentityFields,
  issuerIdentityImage,
  issuerIdentityPackageBeef,
  issuerIdentityPackageRoots,
  issuerIdentityImageRef,
  issuerProfile,
  type IssuerIdentity,
  type IssuerIdentityFields,
  type IssuerIdentityImage,
} from './issuerIdentity'
import { issuerIdentityPackage } from './issuerIdentities'
import { normalizeIssuerIdentityKey } from './issuerMetadata'
import {
  identityMasterKey,
  listPublicIdentities,
  publishedIdentityForIssuer,
  recordPublishedIdentity,
} from './publicIdentities'
import type { ActiveWallet } from './session'
import { estimateBsvFeeSats } from './feeModel'
import { runExclusiveSpend } from './spendGuard'
import { completeSignableWithTipKeys } from './signableCompletion'
import { runtimeIsCurrent, type WalletRuntime } from './walletRuntime'

/**
 * Publish and maintain BAP issuer identities. Every record is a 0-sat,
 * AIP-signed data output, sent through the signed-send lifecycle like any
 * other signed transaction; none of them holds value. The wallet's own key
 * tree sits in basket `bap` exactly as 1Sat wallets keep it, so a 1Sat app on
 * this wallet sees the same identity; an imported master's sits in `bap issuer`.
 *
 * A BAP profile labels the identity key only through a BRC-248 link record,
 * which both keys sign over a Sigma anchor input. Any publish of an identity
 * whose key no live link names writes one last, after the records it relies on.
 */

type DataOutput = {
  lockingScript: string
  satoshis: 0
  outputDescription: string
  basket: string
  tags: string[]
  customInstructions?: string
}

type Signer = { master: PrivateKey; own: boolean; basket: string }

const PROOF_FETCH_MS = 8_000

const TX_OVERHEAD_BYTES = 10
const FUNDING_INPUT_BYTES = 148
const CHANGE_OUTPUT_BYTES = 34
/** Managed change: `managedChangePolicy.maxOutputsPerAction`. */
const MAX_CHANGE_OUTPUTS = 8
/** Fee ceiling headroom for a fragmented wallet. */
const MAX_FUNDING_INPUTS = 16
/** Sizes an ALIAS whose new image has no txid until its own transaction is signed. */
const UNSIGNED_IMAGE_TXID = '00'.repeat(32)

export type IdentityPublishRequest =
  | {
      kind: 'profile'
      identityKey: string
      fields: IssuerIdentityFields
      image: IssuerIdentityImage | null
    }
  | { kind: 'rotate'; identityKey: string }
  | { kind: 'link'; identityKey: string }
  | { kind: 'revoke'; identityKey: string }

export type IdentityRecordPurpose = 'image' | 'publish' | 'update' | 'rotate' | 'link' | 'revoke'

export type IdentityRecordTx = {
  purpose: IdentityRecordPurpose
  description: string
  outputs: { description: string; bytes: number }[]
  /** One funding input; managed change splits into its full output count while under target. */
  feeSats: number
  /** The staged transaction is aborted unsigned when it would pay more. */
  maxFeeSats: number
}

export type IdentityPlanKey = { seq: number; publicKey: string }

/** Everything the user approves before an identity record is signed. Public data only. */
export type IdentityPublishPlan = {
  kind: 'publish' | 'update' | 'rotate' | 'link' | 'revoke'
  identityKey: string
  bapId: string
  signer: 'wallet' | 'imported'
  name: string
  description: string
  image:
    | { status: 'new'; bytes: number; contentType: string }
    | { status: 'reused'; txid: string }
  /** Signs every asset issued after this publish. */
  signingKey: IdentityPlanKey
  /** Rotation only: the key these records retire. */
  retiredKey: IdentityPlanKey | null
  transactions: IdentityRecordTx[]
  feeSats: number
  maxFeeSats: number
  /** Commits to every record script; a publish refuses a plan whose digest moved. */
  digest: string
}

export type IdentityPublishRefusal =
  | 'invalid-key'
  | 'wallet-changed'
  | 'revoked'
  | 'no-image'
  | 'not-published'
  | 'missing-package'
  | 'plan-changed'
  | 'already-linked'
  | 'staged-mismatch'
  | 'fee-over-plan'
  | 'not-signed'

export class IdentityPublishRefused extends Error {
  constructor(
    readonly reason: IdentityPublishRefusal,
    message: string,
  ) {
    super(message)
    this.name = 'IdentityPublishRefused'
  }
}

function refuse(reason: IdentityPublishRefusal, message: string): never {
  console.warn(`[identity-publish] refused ${reason}`)
  throw new IdentityPublishRefused(reason, message)
}

function assertCurrent(runtime: WalletRuntime): ActiveWallet {
  if (!runtimeIsCurrent(runtime)) refuse('wallet-changed', 'Wallet changed; review the publish again.')
  return runtime.instance
}

function signerFor(runtime: WalletRuntime, identityKey: string): Signer {
  const { master, own } = identityMasterKey(runtime, identityKey)
  return { master, own, basket: own ? BAP_BASKET : IMPORTED_BAP_BASKET }
}

function logSlow(phase: string, started: number) {
  const ms = Date.now() - started
  if (ms > 250) console.info(`[identity-publish] ${phase} done ${ms}ms`)
}

const varIntBytes = (n: number) => (n < 0xfd ? 1 : n <= 0xffff ? 3 : n <= 0xffffffff ? 5 : 9)

function outputBytes(lockingScript: string): number {
  const length = lockingScript.length / 2
  return 8 + varIntBytes(length) + length
}

const feeFor = (bytes: number) => estimateBsvFeeSats(bytes)

function sizedTx(
  purpose: IdentityRecordPurpose,
  description: string,
  sized: IdentityRecordTx['outputs'],
  extraBytes = 0,
): IdentityRecordTx {
  const body = TX_OVERHEAD_BYTES + extraBytes + sized.reduce((sum, o) => sum + o.bytes, 0)
  return {
    purpose,
    description,
    outputs: sized,
    feeSats: feeFor(body + FUNDING_INPUT_BYTES + MAX_CHANGE_OUTPUTS * CHANGE_OUTPUT_BYTES),
    maxFeeSats: feeFor(body + MAX_FUNDING_INPUTS * FUNDING_INPUT_BYTES + MAX_CHANGE_OUTPUTS * CHANGE_OUTPUT_BYTES),
  }
}

function recordTx(purpose: IdentityRecordPurpose, description: string, outputs: DataOutput[]): IdentityRecordTx {
  return sizedTx(
    purpose,
    description,
    outputs.map((o) => ({ description: o.outputDescription, bytes: outputBytes(o.lockingScript) })),
  )
}

/** The link transaction spends the Sigma anchor, which is its own funded transaction; one quote covers both. */
function linkTx(identityKey: string, bapId: string, bapAddress: string): IdentityRecordTx {
  const scriptBytes = identityLinkScriptMaxBytes(identityKey, bapId, bapAddress)
  const link = sizedTx(
    'link',
    'Link profile to identity key',
    [{ description: 'Identity link', bytes: 8 + varIntBytes(scriptBytes) + scriptBytes }],
    FUNDING_INPUT_BYTES,
  )
  const anchor = sizedTx('link', 'Sigma anchor', [{ description: 'Anchor', bytes: CHANGE_OUTPUT_BYTES }])
  return { ...link, feeSats: link.feeSats + anchor.feeSats, maxFeeSats: link.maxFeeSats + anchor.maxFeeSats }
}

/** Fee of a staged transaction, after checking it carries exactly our records first, in order. */
function stagedFee(signable: number[], outputs: DataOutput[]): number {
  const tx = Transaction.fromAtomicBEEF(signable)
  outputs.forEach((planned, vout) => {
    const staged = tx.outputs[vout]
    if (staged?.satoshis !== 0 || staged.lockingScript.toHex() !== planned.lockingScript.toLowerCase())
      refuse('staged-mismatch', 'The wallet staged different records than you approved. Nothing was signed.')
  })
  let paid = 0
  for (const input of tx.inputs) {
    const satoshis = input.sourceTransaction?.outputs[input.sourceOutputIndex]?.satoshis
    if (typeof satoshis !== 'number')
      refuse('staged-mismatch', 'The staged transaction is missing an input value. Nothing was signed.')
    paid += satoshis
  }
  return paid - tx.outputs.reduce((sum, o) => sum + (o.satoshis ?? 0), 0)
}

/**
 * Stage unsigned, hold the fee to what was approved, then sign. Refusing
 * before `signAction` releases the reserved change; nothing reached a miner.
 */
async function sendIdentityRecords(
  active: ActiveWallet,
  step: IdentityRecordTx,
  outputs: DataOutput[],
): Promise<{ txid: string; tx: number[] }> {
  const created = await active.wallet.createAction({
    description: step.description,
    labels: ['bap-identity'],
    outputs,
    options: { randomizeOutputs: false, acceptDelayedBroadcast: true, signAndProcess: false },
  })
  const signable = created.signableTransaction
  if (!signable?.reference || !signable.tx?.length)
    refuse('not-signed', `${step.description} could not be staged. Nothing was signed.`)
  const { reference } = signable
  let fee: number
  try {
    fee = stagedFee(Array.from(signable.tx), outputs)
    if (fee > step.maxFeeSats)
      refuse(
        'fee-over-plan',
        `${step.description} needs a ${fee}-sat network fee, above the ${step.maxFeeSats} sats you approved. Nothing was signed.`,
      )
  } catch (error) {
    await active.wallet
      .abortAction({ reference })
      .catch((err) => console.warn(`[identity-publish] could not release ${reference.slice(0, 12)}`, err))
    throw error
  }
  const signed = await active.wallet.signAction({ reference, spends: {}, options: { acceptDelayedBroadcast: true } })
  const txid = typeof signed.txid === 'string' ? signed.txid.toLowerCase() : ''
  const tx = signed.tx ? Array.from(signed.tx) : []
  if (!/^[0-9a-f]{64}$/.test(txid) || !tx.length) refuse('not-signed', `${step.description} was not signed.`)
  console.info(`[identity-publish] ${step.purpose} ${txid.slice(0, 12)} fee ${fee} sats (approved ≤ ${step.maxFeeSats})`)
  return propagate(txid, tx)
}

async function propagate(txid: string, tx: number[]): Promise<{ txid: string; tx: number[] }> {
  const { registerSignedSend, startSignedSendPropagation } = await import('./signedSendLifecycle')
  const handle = await registerSignedSend({ txid, atomicBeef: tx, flow: 'identity_publish', satoshis: 0 })
  startSignedSendPropagation(handle)
  return { txid, tx }
}

/**
 * The BRC-248 link: a `noSend` Sigma anchor, then a transaction spending it as
 * input 0 whose one output both keys sign over that outpoint. The anchor goes
 * to the network with it (`sendWith`); any refusal before both are queued
 * releases both.
 */
async function sendIdentityLink(
  active: ActiveWallet,
  step: IdentityRecordTx,
  link: LinkPlan,
  signer: Signer,
): Promise<{ txid: string; tx: number[] }> {
  const anchored = await withSigmaAnchor(active, { outputs: [] })
  const anchorOutpoint = anchored.inputs![0]!.outpoint
  const [anchorTxid, vout] = anchorOutpoint.split('.') as [string, string]
  let staged: { reference: string; tx: number[]; fee: number }
  let reference: string | undefined
  try {
    const outputs: DataOutput[] = [
      {
        lockingScript: identityLinkScript({
          kind: 'link',
          identityKey: link.identityKey,
          bapId: link.bapId,
          signers: [
            { kind: 'identity', key: signer.master },
            { kind: 'bap', key: bapKey(signer.master, link.bapSeq) },
          ],
          anchor: { txid: anchorTxid, vout: Number(vout) },
        }),
        satoshis: 0,
        outputDescription: 'Identity link',
        basket: signer.basket,
        tags: ['type:link', `bapId:${link.bapId}`, `identityKey:${link.identityKey}`],
      },
    ]
    const created = await active.wallet.createAction({
      description: step.description,
      labels: ['bap-identity'],
      inputs: [{ outpoint: anchorOutpoint, inputDescription: 'Sigma link anchor', unlockingScriptLength: 108 }],
      inputBEEF: anchored.inputBEEF,
      outputs,
      options: { ...anchored.options, signAndProcess: false },
    })
    const signable = created.signableTransaction
    if (!signable?.reference || !signable.tx?.length)
      refuse('not-signed', `${step.description} could not be staged. Nothing was signed.`)
    reference = signable.reference
    const tx = Array.from(signable.tx)
    const fee = stagedFee(tx, outputs)
    if (fee > step.maxFeeSats)
      refuse(
        'fee-over-plan',
        `${step.description} needs a ${fee}-sat network fee, above the ${step.maxFeeSats} sats you approved. Nothing was signed.`,
      )
    staged = { reference, tx, fee }
  } catch (error) {
    if (reference) await abortQuietly(active, reference)
    await abortQuietly(active, anchorTxid)
    throw error
  }
  const signed = await completeSignableWithTipKeys(active, { reference: staged.reference, tx: staged.tx }, [
    anchorOutpoint,
  ])
  try {
    if (!/^[0-9a-f]{64}$/.test(signed.txid) || !signed.tx?.length) refuse('not-signed', `${step.description} was not signed.`)
    await sendWithAnchor(active, anchorTxid, signed.txid)
  } catch (error) {
    await abortQuietly(active, staged.reference)
    await abortQuietly(active, anchorTxid)
    throw error
  }
  console.info(`[identity-publish] link ${signed.txid.slice(0, 12)} fee ${staged.fee} sats (approved ≤ ${step.maxFeeSats})`)
  return propagate(signed.txid, signed.tx)
}

/**
 * BAP records for `bapId` this wallet holds: its own publishes, records the
 * earlier ID-panel compose wrote, and records another BRC-100 app wrote into
 * `bap`. Null when it holds none.
 */
async function heldBapRecords(active: ActiveWallet, basket: string, bapId: string): Promise<number[] | null> {
  try {
    const held = await active.wallet.listOutputs({
      basket,
      tags: [`bapId:${bapId}`],
      include: 'entire transactions',
      limit: 100,
    })
    return held.outputs.length && held.BEEF?.length ? Array.from(held.BEEF) : null
  } catch (error) {
    console.warn('[identity-publish] held BAP records unreadable', error)
    return null
  }
}

/** Every record this wallet knows for `bapId`: its stored package and what it holds. */
async function knownRecords(active: ActiveWallet, basket: string, bapId: string): Promise<number[][]> {
  const pkg = issuerIdentityPackage(active.chain, bapId)
  const held = await heldBapRecords(active, basket, bapId)
  return [...(pkg ? [issuerIdentityPackageBeef(pkg)] : []), ...(held ? [held] : [])]
}

const idOutput = (signer: Signer, bapId: string, seq: number, lockingScript: string): DataOutput => ({
  lockingScript,
  satoshis: 0,
  outputDescription: 'BAP ID',
  basket: signer.basket,
  tags: ['type:id', `bapId:${bapId}`, `seq:${seq}`],
  ...(signer.own
    ? { customInstructions: JSON.stringify({ protocolID: BAP_PROTOCOL_ID, keyID: `${BAP_KEY_ID}-${seq}` }) }
    : {}),
})

const aliasOutput = (signer: Signer, bapId: string, lockingScript: string): DataOutput => ({
  lockingScript,
  satoshis: 0,
  outputDescription: 'BAP ALIAS',
  basket: signer.basket,
  tags: ['type:alias', `bapId:${bapId}`, `publishedAt:${Date.now()}`],
})

const sameImage = (a: IssuerIdentityImage, b: IssuerIdentityImage) =>
  a.contentType === b.contentType &&
  a.bytes.length === b.bytes.length &&
  a.bytes.every((byte, i) => byte === b.bytes[i])

function packaged(
  runtime: WalletRuntime,
  identityKey: string,
  bapId: string,
  beefs: number[][],
  aliasTxid: string,
): IssuerIdentity {
  const pkg = buildIssuerIdentityPackage(bapId, beefs, { preferAlias: aliasTxid })
  if (!pkg)
    throw new Error(`Identity ${aliasTxid.slice(0, 12)} is broadcasting, but its proof could not be packaged.`)
  return recordPublishedIdentity(runtime, identityKey, pkg)
}

/** A link the publish writes: the identity key, its BAP ID and the BAP key that will be current. */
type LinkPlan = { identityKey: string; bapId: string; bapSeq: number }

type Step =
  | { kind: 'records'; tx: IdentityRecordTx; outputs: (imageTxid: string) => DataOutput[] }
  | { kind: 'link'; tx: IdentityRecordTx; link: LinkPlan }

type Prepared = {
  key: string
  plan: IdentityPublishPlan
  steps: Step[]
  beefs: number[][]
  /** Set when the ALIAS references an image already on chain. */
  imageTxid?: string
}

type PlanBase = Omit<IdentityPublishPlan, 'transactions' | 'feeSats' | 'maxFeeSats' | 'digest'>

const planKey = (seq: number, key: PrivateKey): IdentityPlanKey => ({
  seq,
  publicKey: key.toPublicKey().toString(),
})

const imageOutput = (signer: Signer, bapId: string, image: IssuerIdentityImage): DataOutput => ({
  lockingScript: bFileScript(image),
  satoshis: 0,
  outputDescription: 'Identity image',
  basket: signer.basket,
  tags: ['type:image', `bapId:${bapId}`],
})

/**
 * The records a publish or rotation writes, from what this wallet knows now.
 * Quote and publish both build through here, so an approved digest pins the
 * exact scripts that get signed.
 *
 * Profile: without a key chain the root declares `identity-1` beside the
 * ALIAS; with one, only a new ALIAS signed by the current key. A new image is
 * its own B:// transaction; an unchanged one is referenced, never re-uploaded.
 *
 * Rotation: the outgoing key declares `identity-N+1`, which re-signs the same
 * profile in the same transaction. Assets the old key signed stay attributed
 * when mined before the rotation is.
 */
async function prepare(runtime: WalletRuntime, request: IdentityPublishRequest): Promise<Prepared> {
  const key = normalizeIssuerIdentityKey(request.identityKey)
  if (!key) refuse('invalid-key', 'Invalid issuer identity key.')
  const fields = request.kind === 'profile' ? issuerIdentityFields(request.fields) : null
  const bitmap = request.kind === 'profile' && request.image ? issuerIdentityImage(request.image) : null
  const active = assertCurrent(runtime)
  const signer = signerFor(runtime, key)
  const { master } = signer
  const bapId = bapIdFor(master)
  const prior = publishedIdentityForIssuer(runtime, key)
  const beefs = await knownRecords(active, signer.basket, bapId)
  assertCurrent(runtime)
  const chain = bapKeyChain(bapId, beefs)
  if (chain?.revoked) refuse('revoked', 'This identity was revoked and cannot be updated.')
  const who = { identityKey: key, bapId, signer: signer.own ? ('wallet' as const) : ('imported' as const) }
  const steps: Step[] = []
  let base: PlanBase
  let imageTxid: string | undefined
  const priorImage = prior ? issuerIdentityImageRef(prior) : undefined
  const linked = bapIdentityLinks(bapId, beefs).some((link) => link.identityKey === key)
  if (request.kind === 'revoke') {
    if (!prior) refuse('not-published', 'Publish the identity before revoking it.')
    if (!chain) refuse('missing-package', 'The identity package is missing; restore an identity backup.')
    const seq = chain.keys.at(-1)!.seq
    const outgoing = currentIssuerSigningKey(master, chain)
    const rootKey = bapKey(master, 0)
    const outputs = [
      idOutput(signer, bapId, 0, bapIdScript({ bapId, address: BAP_REVOKED_ADDRESS, signer: rootKey })),
    ]
    steps.push({ kind: 'records', tx: recordTx('revoke', 'Revoke issuer identity', outputs), outputs: () => outputs })
    base = {
      kind: 'revoke',
      ...who,
      name: prior.name,
      description: prior.description,
      image: { status: 'reused', txid: priorImage ?? '' },
      signingKey: planKey(0, rootKey),
      retiredKey: planKey(seq, outgoing),
    }
  } else if (request.kind === 'link') {
    if (!prior || !chain) refuse('not-published', 'Publish the identity before linking it.')
    if (linked) refuse('already-linked', 'This profile already labels the identity key.')
    const seq = chain.keys.at(-1)!.seq
    const signingKey = currentIssuerSigningKey(master, chain)
    base = {
      kind: 'link',
      ...who,
      name: prior.name,
      description: prior.description,
      image: { status: 'reused', txid: priorImage ?? '' },
      signingKey: planKey(seq, signingKey),
      retiredKey: null,
    }
  } else if (!fields) {
    if (!prior) refuse('not-published', 'Publish the identity before rotating its key.')
    if (!priorImage) refuse('no-image', 'Publish an image before rotating the key.')
    if (!chain) refuse('missing-package', 'The identity package is missing; restore an identity backup.')
    const seq = chain.keys.at(-1)!.seq
    const outgoing = currentIssuerSigningKey(master, chain)
    const next = bapKey(master, seq + 1)
    imageTxid = priorImage
    const profile = issuerProfile({ name: prior.name, description: prior.description }, imageTxid)
    const outputs = [
      idOutput(signer, bapId, seq + 1, bapIdScript({ bapId, address: next.toAddress(), signer: outgoing })),
      aliasOutput(signer, bapId, bapAliasScript({ bapId, profile, signer: next })),
    ]
    steps.push({ kind: 'records', tx: recordTx('rotate', 'Rotate issuer signing key', outputs), outputs: () => outputs })
    base = {
      kind: 'rotate',
      ...who,
      name: prior.name,
      description: prior.description,
      image: { status: 'reused', txid: imageTxid },
      signingKey: planKey(seq + 1, next),
      retiredKey: planKey(seq, outgoing),
    }
  } else {
    imageTxid =
      priorImage && (!bitmap || (prior?.image && sameImage(prior.image, bitmap))) ? priorImage : undefined
    if (!imageTxid && !bitmap) refuse('no-image', 'Choose an image first.')
    const seq = chain ? chain.keys.at(-1)!.seq : 1
    const signingKey = chain ? currentIssuerSigningKey(master, chain) : bapKey(master, 1)
    if (!imageTxid) {
      const outputs = [imageOutput(signer, bapId, bitmap!)]
      steps.push({ kind: 'records', tx: recordTx('image', 'Issuer identity image', outputs), outputs: () => outputs })
    }
    const records = (txid: string): DataOutput[] => [
      ...(chain
        ? []
        : [idOutput(signer, bapId, 1, bapIdScript({ bapId, address: bapAddress(master, 1), signer: bapKey(master, 0) }))]),
      aliasOutput(signer, bapId, bapAliasScript({ bapId, profile: issuerProfile(fields, txid), signer: signingKey })),
    ]
    steps.push({
      kind: 'records',
      tx: recordTx(
        chain ? 'update' : 'publish',
        chain ? 'Update issuer identity' : 'Publish issuer identity',
        records(imageTxid ?? UNSIGNED_IMAGE_TXID),
      ),
      outputs: records,
    })
    base = {
      kind: chain ? 'update' : 'publish',
      ...who,
      name: fields.name,
      description: fields.description,
      image: imageTxid
        ? { status: 'reused', txid: imageTxid }
        : { status: 'new', bytes: bitmap!.bytes.length, contentType: bitmap!.contentType },
      signingKey: planKey(seq, signingKey),
      retiredKey: null,
    }
  }
  if (!linked && request.kind !== 'revoke') {
    const link = { identityKey: key, bapId, bapSeq: base.signingKey.seq }
    steps.push({ kind: 'link', tx: linkTx(key, bapId, bapAddress(master, link.bapSeq)), link })
  }
  const transactions = steps.map((step) => step.tx)
  const body = {
    ...base,
    transactions,
    feeSats: transactions.reduce((sum, tx) => sum + tx.feeSats, 0),
    maxFeeSats: transactions.reduce((sum, tx) => sum + tx.maxFeeSats, 0),
  }
  // A link's signatures are randomized and bound to an anchor made at send time; its plan pins what it signs.
  const scripts = steps.map((step) =>
    step.kind === 'link'
      ? [`link:${step.link.identityKey}:${step.link.bapId}:${step.link.bapSeq}`]
      : step.outputs(imageTxid ?? UNSIGNED_IMAGE_TXID).map((output) => output.lockingScript),
  )
  const digest = Utils.toHex(Hash.sha256(Utils.toArray(JSON.stringify({ plan: body, scripts }), 'utf8')))
  return { key, plan: { ...body, digest }, steps, beefs, imageTxid }
}

/** What publishing `request` would sign and cost. Signs nothing. */
export async function planIdentityPublish(
  runtime: WalletRuntime,
  request: IdentityPublishRequest,
): Promise<IdentityPublishPlan> {
  const started = Date.now()
  const { plan } = await prepare(runtime, request)
  logSlow('quote', started)
  return plan
}

/**
 * Sign and broadcast an approved plan. It is rebuilt under the spend lock: a
 * rotation, a new image or a wallet switch since review refuses rather than
 * signing records the user never saw, and each transaction's fee is held to
 * its approved ceiling before it is signed.
 *
 * `IdentityPublishReview` is the approval. A second wallet prompt here opened
 * beneath that review's backdrop on phones and the publish never resumed.
 */
export async function publishIdentityPlan(
  runtime: WalletRuntime,
  request: IdentityPublishRequest,
  approved: IdentityPublishPlan,
): Promise<IssuerIdentity> {
  const started = Date.now()
  return runExclusiveSpend(async () => {
    const prepared = await prepare(runtime, request)
    if (prepared.plan.digest !== approved.digest)
      refuse('plan-changed', 'This identity changed since you reviewed it. Review the publish again.')
    const active = assertCurrent(runtime)
    let imageTxid = prepared.imageTxid
    let aliasTxid = publishedIdentityForIssuer(runtime, prepared.key)?.alias.txid ?? ''
    for (const step of prepared.steps) {
      if (step.kind === 'link') {
        prepared.beefs.push((await sendIdentityLink(active, step.tx, step.link, signerFor(runtime, prepared.key))).tx)
        assertCurrent(runtime)
        continue
      }
      if (step.tx.purpose !== 'image' && step.tx.purpose !== 'revoke' && !imageTxid) {
        refuse('no-image', 'Choose an image first.')
      }
      const sent = await sendIdentityRecords(active, step.tx, step.outputs(imageTxid ?? UNSIGNED_IMAGE_TXID))
      prepared.beefs.push(sent.tx)
      if (step.tx.purpose === 'image') imageTxid = sent.txid
      else if (step.tx.purpose !== 'revoke') aliasTxid = sent.txid
      assertCurrent(runtime)
    }
    const identity = packaged(runtime, prepared.key, approved.bapId, prepared.beefs, aliasTxid)
    logSlow(approved.kind, started)
    return identity
  })
}

/**
 * Bring this wallet's identity packages in line with the BAP records it holds:
 * adopt a chain the earlier BAP compose published, and follow a rotation or
 * revocation another BRC-100 app wrote into `bap`, so issuance never signs with
 * a retired key. A profile change alone is left to this wallet's own publish,
 * whose ALIAS choice it would otherwise override.
 */
export async function syncHeldIssuerIdentities(runtime: WalletRuntime | null, onlyKey?: string): Promise<number> {
  if (!runtime || !runtimeIsCurrent(runtime)) return 0
  const active = runtime.instance
  let synced = 0
  for (const row of listPublicIdentities(runtime)) {
    if (onlyKey && row.identityKey !== onlyKey) continue
    const basket = row.signer === 'wallet' ? BAP_BASKET : IMPORTED_BAP_BASKET
    const held = await heldBapRecords(active, basket, row.bapId)
    if (!held || !runtimeIsCurrent(runtime)) continue
    const stored = row.identity ? issuerIdentityPackage(active.chain, row.bapId) : null
    const beefs = stored ? [issuerIdentityPackageBeef(stored), held] : [held]
    if (row.identity) {
      const chain = bapKeyChain(row.bapId, beefs)
      if (!chain || (chain.keys.length === row.identity.keys.length && !!chain.revoked === !!row.identity.revoked))
        continue
    }
    const pkg = buildIssuerIdentityPackage(row.bapId, beefs)
    if (!pkg) {
      if (row.identity) console.warn('[identity-publish] key chain moved; publish an update to re-sign the profile')
      continue
    }
    try {
      recordPublishedIdentity(runtime, row.identityKey, pkg)
      synced++
    } catch (error) {
      console.warn('[identity-publish] held identity not synced', error)
    }
  }
  return synced
}

/**
 * Swap unmined records in this wallet's own packages for mined copies, once
 * their proofs exist and match block headers. Heights are what order a key
 * rotation for every holder, so packages should carry them as soon as they can.
 */
export async function upgradeIssuerIdentityProofs(runtime: WalletRuntime): Promise<number> {
  if (!runtimeIsCurrent(runtime)) return 0
  const active = runtime.instance
  const tracker = await Promise.resolve(active.services?.getChainTracker?.()).catch(() => null)
  if (!tracker) return 0
  const { getBeefForTxidCached } = await import('./beefCache')
  let upgraded = 0
  for (const row of listPublicIdentities(runtime)) {
    const identity = row.identity
    const pkg = identity ? issuerIdentityPackage(active.chain, identity.bapId) : null
    if (!identity || !pkg) continue
    const unmined = new Set([
      ...identity.keys.filter((k) => k.minedHeight === undefined).map((k) => k.txid),
      ...(identity.alias.minedHeight === undefined ? [identity.alias.txid] : []),
      ...(identity.revoked && identity.revoked.minedHeight === undefined ? [identity.revoked.txid] : []),
      ...identity.links.filter((link) => link.minedHeight === undefined).map((link) => link.txid),
    ])
    if (!unmined.size) continue
    const proven: number[][] = []
    for (const txid of unmined) {
      try {
        const beef = await Promise.race([
          getBeefForTxidCached(active, txid, { needProof: true }),
          new Promise<never>((_, reject) => setTimeout(() => reject(new Error('timeout')), PROOF_FETCH_MS)),
        ])
        if (beef.findTxid(txid)?.bumpIndex !== undefined) proven.push(beef.toBinary())
      } catch {
        /* not mined yet, or no proof source answered */
      }
    }
    if (!proven.length || !runtimeIsCurrent(runtime)) continue
    const next = buildIssuerIdentityPackage(identity.bapId, [issuerIdentityPackageBeef(pkg), ...proven], {
      preferAlias: identity.alias.txid,
    })
    const roots = next && next.beefB64 !== pkg.beefB64 ? issuerIdentityPackageRoots(next) : null
    if (!next || !roots) continue
    try {
      let confirmed = true
      for (const { root, height } of roots)
        if (!(await tracker.isValidRootForHeight(root, height))) confirmed = false
      if (!confirmed) continue
      recordPublishedIdentity(runtime, row.identityKey, next)
      upgraded++
    } catch (error) {
      console.warn('[identity-publish] proof upgrade skipped', error)
    }
  }
  return upgraded
}
