import { errorText } from '../errorText'
import { Beef, PrivateKey, Script, Transaction, Utils, type ChainTracker } from '@bsv/sdk'
import { buildBeaconPackage, discoverBeaconChain, readBeaconPackage, type BeaconPackage, type SpenderSource, type TxSource } from './beacon'
import { buildIptProposal } from './iptProposal'
import { revealIptRecipients, type IptRecipient } from './iptRecipients'
import { checkIptRelease } from './release'
import { rememberHeldBntAssets } from './heldAssets'
import { bntDeployArt, bntDeployModel } from './art'
import { createActor } from 'xstate'
import { bntMachine } from '../../machines/bntMachine'
import { recordAppActivity, WALLET_ACTIVITY_ORIGIN, type ActivityItem } from '../appActivity'
import { atomicBeefForSubject, getBeefForTxidCached, getLocalBeefForTxid, rememberBeefTree } from '../beefCache'
import { scheduleHistoryBackupPush } from '../deviceSync'
import { stampBrc164Id } from '../itemAccess'
import type { ActiveWallet } from '../session'
import { bntAmountLabel, rememberBntAsset } from './assetLabel'
import { formatTokenAmount } from '../amounts'
import { runExclusiveSpend } from '../spendGuard'
import { activeAccountSpendRefusal } from '../vaultAccountHolding'
import { getWalletRuntime } from '../walletRuntime'
import { cloneTxForSigning, signInput, signInputWithWallet, sourceTxidOf, type WalletSigner } from '../txInputs'
import {
  freshDerivationString,
  bntIssuerSigner,
  bntHolderKeyFor,
  bntHolderSigner,
  bntIssuerKeyOf,
  readBntRemittance,
  type BntRemittance,
} from './keys'
import { backingDepositKey, checkBackingProof, bntBackingScript, type BackingOutpoint, type BntBackingProof } from './backing'
import {
  encodeBntPayload,
  BNT_MAX_CONTENT_BYTES,
  BNT_MAX_ICON_BYTES,
  bntSupplyPolicy,
  type BntBacking,
  type BntDeployFields,
  outpointBytes,
  BNT_MIN_SILENCE_SECONDS,
} from './payload'
import { buildBntPackage, bntAncestry, BNT_PACKAGE_BUDGET, readBntPackage, type BntPackage } from './proof'
import {
  BNT_HOLDER_SCOPE,
  BNT_ISSUER_SCOPE,
  BNT_MAX_AMOUNT,
  bntAssetId,
  bntAuthorityLock,
  bntDeployLock,
  bntHeldLock,
  bntIssuerUnlock,
  bntKeyReleaseUnlock,
  bntOpenUnlock,
  bntReleaseUnlock,
  bntBeaconLock,
  type BntMode,
  multisigLock,
  isBntAssetId,
  p2pkLock,
  readBnt,
  type BntIssued,
  type BntRules,
  type BntClause,
  type BntOutput,
} from './script'
import {
  outboxId,
  notePeerHolds,
  peerHolds,
  readBntState,
  writeBntState,
  type BntDeliveryOutput,
  type BntOutboxEntry,
} from './state'
import {
  getBntBacking,
  getBntDepositIssuance,
  getBntDeployRecord,
  getBntTx,
  hasBntBackingSync,
  isBntValidated,
  isBntValidatedSync,
  markBntValidated,
  putBntBacking,
  putBntDeployRecord,
  putBntTx,
} from './store'
import {
  checkBntTx,
  deployIssued,
  bntBackingNeed,
  readBntDeploy,
  readBntDeploys,
  walkBnt,
  type BackingSource,
  type BntDeploy,
} from './validity'

/** Store-and-forward box for transfer packages and history requests. */
export const BNT_BOX = 'bnt'
/** Open BNT filings (§11). Countersigned (IPT) assets file in `iptft` / `iptnft`. */
export const BNT_TOKEN_BASKET = 'bntft'
export const IPT_TOKEN_BASKET = 'iptft'
export const IPT_ITEM_BASKET = 'iptnft'
export const BNT_ITEM_BASKET = 'bntnft'
export const BNT_TAG = 'bnt'
export const IPT_TAG = 'ipt'
/** One-satoshi P2PK coins locked to this identity's issuer key; a deploy spends one. */
const ISSUER_BASKET = 'bnt issuer'
const LABEL = 'bnt'
const SIG_LENGTH = 73
const MAX_INPUTS = 64
const MAX_DELIVERY_OUTPUTS = 64
const BOX_ACTIVE_POLL_MS = 5_000
const BOX_IDLE_POLL_MS = 20_000
const RETRY_STEPS_MS = [30_000, 2 * 60_000, 10 * 60_000, 60 * 60_000]
const NEED_RESEND_MS = 10 * 60_000
/** A `history` reply is taken only while a `need` for that asset is this fresh. */
const NEED_OPEN_MS = 60 * 60_000
const KEY_RE = /^0[23][0-9a-f]{64}$/
const TXID_RE = /^[0-9a-f]{64}$/

type Wire =
  | {
      v: 1
      t: 'transfer'
      asset: string
      /** The deploy outpoint, `txid_vout`: the package may omit its body. */
      deploy: string
      senderIdentityKey: string
      outputs: BntDeliveryOutput[]
      proof: BntPackage
      /** Atomic BEEF of the subject for the recipient's toolbox, when it fits. */
      beef?: string
      /** Optional BRC-253 §9 beacon release package for released IPT transfers. */
      beacon?: BeaconPackage
    }
  | { v: 1; t: 'need'; asset: string; deploy: string; txid: string }
  | { v: 1; t: 'history'; asset: string; proof: BntPackage }

export type BntError =
  | 'bad-asset-args'
  | 'not-held'
  | 'insufficient'
  | 'unsupported-mode'
  | 'fixed-supply'
  | 'over-cap'
  | 'invalid-build'
  | 'awaiting-backing'
  | 'custodial'

export class BntRefusal extends Error {
  constructor(
    readonly reason: BntError,
    message: string,
  ) {
    super(message)
    this.name = 'BntRefusal'
  }
}

function refuse(reason: BntError, message: string): never {
  console.warn(`[bnt] refuse ${reason} — ${message}`)
  throw new BntRefusal(reason, message)
}

function log(phase: string, startedAt: number): void {
  const ms = Date.now() - startedAt
  if (ms > 250) console.info(`[bnt] ${phase} done ${ms}ms`)
}

function currentActive(): ActiveWallet | null {
  return getWalletRuntime()?.instance ?? null
}

function requireActive(): ActiveWallet {
  const active = currentActive()
  if (!active) throw new Error('Wallet locked')
  return active
}

async function walletPublicKey(active: ActiveWallet, key: WalletSigner, forSelf: boolean): Promise<string> {
  const { publicKey } = await active.wallet.getPublicKey({ protocolID: key.protocolID, keyID: key.keyID, counterparty: key.counterparty, forSelf })
  return publicKey.toLowerCase()
}

/** Whether this wallet holds the clause key `holder` under `remittance`. */
async function holdsUnder(active: ActiveWallet, remittance: BntRemittance, holder: string, mode: BntMode): Promise<boolean> {
  return (await walletPublicKey(active, bntHolderSigner(selfOf(active), remittance, mode), true)) === holder.toLowerCase()
}
const selfOf = (active: ActiveWallet) => active.identityKey.toLowerCase()
const idOf = (tx: Transaction) => String(tx.id('hex')).toLowerCase()

export function bntFilingOf(kind: 'token' | 'item', mode: 'open' | 'countersign' = 'open'): string {
  if (mode === 'countersign') {
    return kind === 'item' ? IPT_ITEM_BASKET : IPT_TOKEN_BASKET
  }
  return kind === 'item' ? BNT_ITEM_BASKET : BNT_TOKEN_BASKET
}

// ── Transactions ───────────────────────────────────────────────────────────

async function rawTx(active: ActiveWallet, txid: string): Promise<Transaction | null> {
  if (!TXID_RE.test(txid)) return null
  const stored = await getBntTx(txid)
  if (stored) return stored
  const local = await getLocalBeefForTxid(active, txid).catch(() => null)
  const hit = local?.findTxid(txid)?.tx
  if (hit) return hit
  try {
    const beef = await getBeefForTxidCached(active, txid, { needProof: false, allowUnprovenRawTx: true })
    return beef.findTxid(txid)?.tx ?? null
  } catch {
    return null
  }
}

/** Link every input's source output (Extended Format); null when a parent is not available. */
async function linkSources(active: ActiveWallet, tx: Transaction, beef?: Beef): Promise<Transaction | null> {
  for (let vin = 0; vin < tx.inputs.length; vin++) {
    const input = tx.inputs[vin]!
    if (input.sourceTransaction?.outputs[input.sourceOutputIndex]) continue
    const parentId = sourceTxidOf(tx, vin)
    const parent = beef?.findTxid(parentId)?.tx ?? (await rawTx(active, parentId))
    if (!parent?.outputs[input.sourceOutputIndex]) return null
    input.sourceTXID = parentId
    input.sourceTransaction = parent
  }
  return tx
}

async function linkedTx(active: ActiveWallet, txid: string): Promise<Transaction | null> {
  const tx = await rawTx(active, txid)
  return tx ? linkSources(active, tx) : null
}

/** Atomic BEEF of `tx` with every unproven ancestor this wallet can supply. */
async function atomicBeefFor(active: ActiveWallet, tx: Transaction): Promise<number[]> {
  const txid = idOf(tx)
  const local = await getLocalBeefForTxid(active, txid).catch(() => null)
  if (local?.findTxid(txid)?.tx) {
    const framed = atomicBeefForSubject(Array.from(local.toBinary()), txid)
    if (framed) return framed
  }
  const beef = new Beef()
  beef.mergeRawTx(tx.toBinary())
  for (let pass = 0; pass < 32; pass++) {
    const need = new Set<string>()
    for (const entry of beef.txs) {
      if (entry.isTxidOnly || !entry.tx || entry.bumpIndex !== undefined) continue
      for (let vin = 0; vin < entry.tx.inputs.length; vin++) {
        const parent = sourceTxidOf(entry.tx, vin)
        if (parent && !beef.findTxid(parent)) need.add(parent)
      }
    }
    if (need.size === 0) break
    let added = false
    for (const parent of need) {
      const held = await getLocalBeefForTxid(active, parent).catch(() => null)
      if (held?.findTxid(parent)?.tx) {
        beef.mergeBeef(held.toBinary())
        added = true
        continue
      }
      try {
        beef.mergeBeef((await getBeefForTxidCached(active, parent, { needProof: false, allowUnprovenRawTx: true })).toBinary())
        added = true
      } catch {
        // A parent this wallet cannot reach leaves the BEEF short; the toolbox refuses it and the caller retries.
      }
    }
    if (!added) break
  }
  return Array.from(beef.toBinaryAtomic(txid))
}

/**
 * Input BEEF holding the source transaction of every outpoint an action
 * names. The engine signs only its own change, so it builds the signable
 * transaction from this BEEF; an input missing here fails `createAction` after
 * storage has already staged (and locked) the action.
 */
async function inputBeefFor(active: ActiveWallet, outpoints: readonly string[]): Promise<{ binary: number[]; txids: string[] }> {
  const beef = new Beef()
  for (const txid of new Set(outpoints.map((op) => op.replace('_', '.').split('.')[0]!.toLowerCase()))) {
    if (beef.findTxid(txid)?.tx) continue
    const tx = await rawTx(active, txid)
    if (!tx) refuse('invalid-build', `Transaction ${txid} that holds an input is not available. Nothing was signed.`)
    beef.mergeBeef(Beef.fromBinary(await atomicBeefFor(active, tx)))
  }
  return { binary: Array.from(beef.toBinary()), txids: beef.txs.map((entry) => entry.txid.toLowerCase()) }
}

// ── Deploys ────────────────────────────────────────────────────────────────

const deployCache = new Map<string, BntDeploy>()

/** The deploy of `assetId`, read back from its transaction; `at` names it when this wallet has no record. */
async function deployOf(active: ActiveWallet, assetId: string, at?: { txid: string; vout: number }, supplied?: Transaction): Promise<BntDeploy | null> {
  const cached = deployCache.get(assetId)
  if (cached) return cached
  const record = (await getBntDeployRecord(assetId)) ?? null
  if (record && at && (record.txid !== at.txid || record.vout !== at.vout)) return null
  const where = record ?? (at ? { assetId, ...at } : null)
  if (!where || bntAssetId(where.txid, where.vout) !== assetId) return null
  const tx = supplied && idOf(supplied) === where.txid ? await linkSources(active, supplied) : await linkedTx(active, where.txid)
  if (!tx) return null
  const read = readBntDeploy(tx, where.vout)
  if (!read.ok || read.deploy.assetId !== assetId) return null
  await putBntTx(tx)
  if (!record) await putBntDeployRecord({ assetId, txid: where.txid, vout: where.vout })
  await markBntValidated([where.txid], assetId)
  deployCache.set(assetId, read.deploy)
  rememberBntAsset(assetId, read.deploy.fields)
  bntDeployArt(assetId, read.deploy.fields)
  return read.deploy
}

function parseOutpoint(value: unknown): { txid: string; vout: number } | null {
  if (typeof value !== 'string') return null
  const [txid, vout] = value.trim().toLowerCase().replace('.', '_').split('_')
  const n = Number(vout)
  return TXID_RE.test(txid ?? '') && Number.isInteger(n) && n >= 0 && n <= 255 ? { txid: txid!, vout: n } : null
}

// ── Rows ───────────────────────────────────────────────────────────────────

export type BntRow = {
  outpoint: string
  txid: string
  vout: number
  assetId: string
  read: BntOutput
  /** Units this output carries as an input: a deploy carries its supply. */
  amount: bigint
  authority: boolean
  /** A capped asset's authority: what it has issued so far. */
  issued?: BntIssued
  basket: string
  remittance: BntRemittance
  /** Units of a backed mint whose deposit (or an earlier one they came through) has no burial proof yet: held, not movable. */
  locked: boolean
}

function displayTag(prefix: string, value: string | undefined): string[] {
  const text = value?.replace(/[\u0000-\u001f]/g, '').trim().slice(0, 64)
  return text ? [`${prefix}:${text}`] : []
}

function rowTags(assetId: string, deploy: Pick<BntDeploy, 'fields'>, form: 'held' | 'authority' | 'deploy', amount: bigint): string[] {
  const { fields } = deploy
  const isIpt = fields.mode === 'countersign'
  return stampBrc164Id([
    isIpt ? IPT_TAG : BNT_TAG,
    `${bntFilingOf(fields.kind, fields.mode)}:${assetId}`,
    form === 'authority' ? (isIpt ? 'ipt-authority' : 'bnt-authority') : `amt:${amount}`,
    ...displayTag('sym', fields.sym),
    ...displayTag('name', fields.name),
    ...(fields.col ? [`collection:${fields.col}`] : []),
    `creator:${fields.iss[0]}`,
  ])
}

/** A deploy row has no asset id until it is signed: readers derive it from the outpoint and script. */
function rowInstructions(
  assetId: string | null,
  fields: Pick<BntDeployFields, 'kind' | 'mode' | 'sym' | 'dec' | 'name' | 'col'>,
  form: 'held' | 'authority' | 'deploy',
  amount: bigint,
  remittance: BntRemittance,
): string {
  return JSON.stringify({
    ...(assetId ? { asset: assetId } : {}),
    kind: fields.kind,
    mode: fields.mode,
    form,
    amt: amount.toString(),
    ...(fields.sym ? { sym: fields.sym } : {}),
    ...(fields.dec != null ? { dec: fields.dec } : {}),
    ...(fields.name ? { name: fields.name } : {}),
    ...(fields.col ? { col: fields.col } : {}),
    ...remittance,
  })
}

/**
 * Rows this wallet holds in `basket` that read as canonical BNT, whose
 * remittance derives the clause's holder key, and whose (txid, asset) this
 * device validated. A tag alone never makes a row an asset.
 */
async function heldRows(active: ActiveWallet, basket: string, assetId?: string): Promise<BntRow[]> {
  const page = await active.wallet.listOutputs({
    basket,
    include: 'locking scripts',
    includeTags: true,
    includeCustomInstructions: true,
    limit: 10_000,
  })
  const rows: BntRow[] = []
  const isIptBasket = basket === IPT_TOKEN_BASKET || basket === IPT_ITEM_BASKET
  for (const o of page.outputs ?? []) {
    const tags = o.tags ?? []
    const hasClassTag = isIptBasket ? tags.includes(IPT_TAG) || tags.includes(BNT_TAG) : tags.includes(BNT_TAG)
    if (o.spendable === false || !hasClassTag || !o.lockingScript) continue
    const read = readBnt(o.lockingScript)
    if (!read || read.form === 'mint') continue
    const [txid, voutRaw] = o.outpoint.replace('_', '.').split('.')
    const vout = Number(voutRaw)
    const id = read.form === 'deploy' ? bntAssetId(txid!, vout) : read.assetId
    if (assetId && id !== assetId) continue
    let remittance: BntRemittance | null = null
    try {
      remittance = readBntRemittance(JSON.parse(o.customInstructions ?? 'null'))
    } catch {
      remittance = null
    }
    if (!remittance) continue
    if (!(await holdsUnder(active, remittance, read.clause.holder, read.clause.mode))) continue
    if (!(await isBntValidated(txid!, id))) continue
    const deploy = read.form === 'deploy' ? await deployOf(active, id, { txid: txid!, vout }) : null
    const issued = read.form === 'authority' ? read.issued : deploy?.fields.auth ? deployIssued(deploy) : null
    const assetDeploy = deploy ?? (await deployOf(active, id))
    const locked = assetDeploy?.fields.bk ? !(await movable(active, assetDeploy, txid!, vout)) : false
    rows.push({
      outpoint: `${txid}.${vout}`,
      txid: txid!,
      vout,
      assetId: id,
      read,
      amount: read.form === 'held' ? read.amount : read.form === 'deploy' ? read.supply : 0n,
      authority: read.form === 'authority' || deploy?.fields.auth === true,
      ...(issued ? { issued } : {}),
      basket,
      remittance,
      locked,
    })
  }
  return rows
}

// ── Backing ────────────────────────────────────────────────────────────────

/** `assetId:txid` pairs whose whole history back to the deploy carries every burial proof it needs. Proofs are only ever added. */
const backedThrough = new Set<string>()

async function bntTxOf(active: ActiveWallet, txid: string): Promise<Transaction | null> {
  return (await getBntTx(txid)) ?? (await linkedTx(active, txid))
}

/** Does every backed transaction whose units `txid`'s history moves have a checked burial proof here? */
async function historyBacked(active: ActiveWallet, deploy: BntDeploy, txid: string): Promise<boolean> {
  const key = `${deploy.assetId}:${txid}`
  if (txid === deploy.txid || backedThrough.has(key)) return true
  const tx = await bntTxOf(active, txid)
  const check = tx ? checkBntTx(tx, deploy) : null
  if (!tx || !check?.ok) return false
  const byParent = new Map<string, number[]>()
  for (const vin of check.inputs) {
    const parent = sourceTxidOf(tx, vin)
    byParent.set(parent, [...(byParent.get(parent) ?? []), tx.inputs[vin]!.sourceOutputIndex])
  }
  for (const [parent, vouts] of byParent) {
    const parentTx = await bntTxOf(active, parent)
    if (!parentTx) return false
    const need = bntBackingNeed(parentTx, parent, deploy, vouts)
    if (need.kind === 'invalid') return false
    if (need.kind === 'needed' && !(await getBntBacking(parent))) return false
    if (!(await historyBacked(active, deploy, parent))) return false
  }
  backedThrough.add(key)
  return true
}

/** May output `vout` of `txid` move? Its own deposit, and every one its history moved units through, must be proven. */
async function movable(active: ActiveWallet, deploy: BntDeploy, txid: string, vout: number): Promise<boolean> {
  const tx = await bntTxOf(active, txid)
  if (!tx) return false
  const need = bntBackingNeed(tx, txid, deploy, [vout])
  if (need.kind === 'invalid') return false
  if (need.kind === 'needed' && !(await getBntBacking(txid))) return false
  return historyBacked(active, deploy, txid)
}

/** Burial proofs a recipient's walk of these transactions may need: every one this device holds for them or their parents. */
async function backingFor(txs: readonly Transaction[], extra: readonly string[] = []): Promise<Map<string, BntBackingProof>> {
  const ids = new Set<string>(extra)
  for (const tx of txs) {
    ids.add(idOf(tx))
    for (let vin = 0; vin < tx.inputs.length; vin++) ids.add(sourceTxidOf(tx, vin))
  }
  const out = new Map<string, BntBackingProof>()
  for (const id of ids) {
    const proof = await getBntBacking(id)
    if (proof) out.set(id, proof)
  }
  return out
}

/** Burial proofs a `history` reply supplied, unchecked until a walk needs one. */
const suppliedBacking = new Map<string, BntBackingProof>()

function backingSource(pkgBacking?: ReadonlyMap<string, BntBackingProof>): BackingSource {
  return {
    proven: (txid) => hasBntBackingSync(txid),
    proofOf: async (txid) => pkgBacking?.get(txid) ?? suppliedBacking.get(txid) ?? (await getBntBacking(txid)),
    issuanceOf: getBntDepositIssuance,
  }
}

async function keepBacked(backed: ReadonlyArray<{ txid: string; proof: BntBackingProof; deposit: string }>): Promise<void> {
  for (const { txid, proof, deposit } of backed) {
    await putBntBacking(txid, proof, deposit)
    suppliedBacking.delete(txid)
  }
}

/**
 * Record the burial proof of a backed deploy or mint this wallet wrote, once
 * it checks against the deposit that transaction names. Wallet-internal.
 */
export async function proveBntBacking(assetId: string, txid: string, proof: BntBackingProof): Promise<void> {
  const active = requireActive()
  const deploy = await deployOf(active, assetId)
  if (!deploy?.fields.bk) throw new Error('That asset is not backed')
  const tx = await bntTxOf(active, txid)
  if (!tx) throw new Error(`Transaction ${txid} is not available`)
  const need = bntBackingNeed(tx, txid.toLowerCase(), deploy, tx.outputs.map((_, vout) => vout))
  if (need.kind !== 'needed') throw new Error(need.kind === 'invalid' ? need.detail : `${txid} is not a backed mint of ${assetId}`)
  const deposit = backingDepositKey(deploy.fields.bk, need.deposit)
  const prior = await getBntDepositIssuance(deposit)
  if (prior && prior !== txid.toLowerCase()) throw new Error(`Deposit ${need.deposit.txid}:${need.deposit.vout} already backs ${prior}`)
  const check = await checkBackingProof(deploy.fields.bk, proof, need.deposit, need.minted)
  if (!check.ok) throw new Error(`The burial proof does not check: ${check.detail}`)
  await putBntBacking(txid, proof, deposit)
}

export type BntAssetSummary = {
  assetId: string
  kind: 'token' | 'item'
  mode: 'open' | 'countersign'
  sym?: string
  name?: string
  dec?: number
  collection?: string
  issuers: string[]
  balance: string
  /** Of `balance`, units of a backed token waiting for their deposit's burial proof before they can move. */
  locked?: string
  /** A backed token: the chain its units stand for (BRC-255 `bk`). */
  backedBy?: BntBacking['chain']
  outputs: number
  authority: boolean
  deploy: string
  /** Token icon, or an image item's content, from the deploy. */
  imageUrl?: string
  /** Embedded 3D GLB/GLTF model URL from a BNT item deploy, when present. */
  modelUrl?: string
  modelMimeType?: string
  supply: BntSupplySummary
}

/** §5 supply policy as decimal strings; `issued` only when this wallet holds a capped asset's authority. */
export type BntSupplySummary =
  | { policy: 'fixed' }
  | { policy: 'open' }
  | { policy: 'capped'; max?: string; size?: string; issued?: { units: string; members: string } }

function supplySummary(deploy: BntDeploy, rows: BntRow[]): BntSupplySummary {
  const policy = bntSupplyPolicy(deploy.fields)
  if (policy.kind !== 'capped') return { policy: policy.kind }
  const issued = rows.find((r) => r.issued)?.issued
  return {
    policy: 'capped',
    ...(policy.max != null ? { max: policy.max.toString() } : {}),
    ...(policy.size != null ? { size: policy.size.toString() } : {}),
    ...(issued ? { issued: { units: issued.units.toString(), members: issued.members.toString() } } : {}),
  }
}

/** Open BNT assets this wallet holds, from validated rows only. */
export async function readBntDeployFields(assetId: string): Promise<BntDeployFields | null> {
  const active = requireActive()
  const deploy = await deployOf(active, assetId.trim().toLowerCase())
  return deploy?.fields ?? null
}

export async function listBntAssets(): Promise<{ assets: BntAssetSummary[] }> {
  const active = requireActive()
  const startedAt = Date.now()
  const rows = [...(await heldRows(active, BNT_TOKEN_BASKET)), ...(await heldRows(active, BNT_ITEM_BASKET)), ...(await heldRows(active, IPT_TOKEN_BASKET)), ...(await heldRows(active, IPT_ITEM_BASKET))]
  const byAsset = new Map<string, BntRow[]>()
  for (const row of rows) byAsset.set(row.assetId, [...(byAsset.get(row.assetId) ?? []), row])
  const assets: BntAssetSummary[] = []
  for (const [assetId, list] of byAsset) {
    const deploy = await deployOf(active, assetId)
    if (!deploy) continue
    if (list.some((r) => r.basket !== bntFilingOf(deploy.fields.kind, deploy.fields.mode))) continue
    const image = bntDeployArt(assetId, deploy.fields)
    const model = bntDeployModel(assetId, deploy.fields)
    const locked = list.reduce((sum, r) => sum + (r.locked && r.read.form !== 'authority' ? r.amount : 0n), 0n)
    assets.push({
      assetId,
      kind: deploy.fields.kind,
      mode: deploy.fields.mode,
      ...(deploy.fields.sym ? { sym: deploy.fields.sym } : {}),
      ...(deploy.fields.name ? { name: deploy.fields.name } : {}),
      ...(deploy.fields.dec != null ? { dec: deploy.fields.dec } : {}),
      ...(deploy.fields.col ? { collection: deploy.fields.col } : {}),
      issuers: deploy.fields.iss,
      balance: list.reduce((sum, r) => sum + (r.read.form === 'authority' ? 0n : r.amount), 0n).toString(),
      ...(locked > 0n ? { locked: locked.toString() } : {}),
      ...(deploy.fields.bk ? { backedBy: deploy.fields.bk.chain } : {}),
      outputs: list.length,
      authority: list.some((r) => r.authority),
      deploy: `${deploy.txid}_${deploy.vout}`,
      ...(image ? { imageUrl: image } : {}),
      ...(model ? { modelUrl: model.url, modelMimeType: model.mimeType } : {}),
      supply: supplySummary(deploy, list),
    })
  }
  rememberHeldBntAssets(active.identityKey, assets)
  log('list', startedAt)
  return { assets }
}

// ── Building ───────────────────────────────────────────────────────────────

type PlannedOutput = {
  lockingScript: string
  satoshis: number
  outputDescription: string
  basket?: string
  tags?: string[]
  customInstructions?: string
}

type SignedBnt = { txid: string; atomic: number[]; tx: Transaction }

/**
 * A BNT asset as an activity row's subject: a token with its units and
 * decimals, or an item by name. Litecoin backing is claimed only for a token
 * this wallet issued; another issuer's backed token is a claim on them, not LTC.
 */
function bntActivityItem(active: ActiveWallet, assetId: string, fields: BntDeploy['fields'], amount: bigint): ActivityItem {
  const image = bntDeployArt(assetId, fields)
  if (fields.kind === 'item') return { name: fields.name ?? 'Item', origin: assetId, ...(image ? { imageUrl: image } : {}) }
  return {
    name: fields.sym ?? fields.name ?? 'Token',
    ...(image ? { imageUrl: image } : {}),
    origin: assetId,
    tokenId: assetId,
    amt: amount.toString(),
    dec: fields.dec ?? 0,
    // Activity `backedBy` is a CoinChain (UTXO). Arc USDC wrap is shown as a
    // BNT token row; listBntAssets still exposes backedBy: 'arc'.
    ...(fields.bk?.chain === 'ltc' && fields.iss.some((k) => k.toLowerCase() === selfOf(active))
      ? { backedBy: 'ltc' as const }
      : {}),
  }
}

/** A fresh holder key for `recipient` and the remittance that names it. */
async function freshHolder(active: ActiveWallet, recipient: string, prefix: string, mode: BntMode = 'open'): Promise<{ holder: string; remittance: BntRemittance }> {
  const suffix = freshDerivationString()
  return {
    holder: await walletPublicKey(active, bntHolderKeyFor(selfOf(active), recipient, prefix, suffix, mode), false),
    remittance: { derivationPrefix: prefix, derivationSuffix: suffix, senderIdentityKey: selfOf(active) },
  }
}

/**
 * Stage, sign and check one BNT action. The toolbox funds it and keeps the
 * change; this wallet signs the inputs it names with `keys`, then `check`
 * must pass on the fully linked transaction before `signAction` commits.
 * Anything short of that aborts the action, so the inputs stay put.
 */
async function signBntAction(
  active: ActiveWallet,
  args: {
    description: string
    labels: string[]
    inputs: Array<{ outpoint: string; description: string; signer: WalletSigner; scope: number }>
    outputs: PlannedOutput[]
    check: (tx: Transaction) => string | null
  },
): Promise<SignedBnt> {
  const inputBEEF = await inputBeefFor(active, args.inputs.map((i) => i.outpoint))
  const created = await active.wallet.createAction({
    description: args.description.slice(0, 50),
    labels: args.labels,
    inputBEEF: inputBEEF.binary,
    inputs: args.inputs.map((i) => ({ outpoint: i.outpoint, inputDescription: i.description, unlockingScriptLength: SIG_LENGTH })),
    outputs: args.outputs,
    options: { trustSelf: 'known', knownTxids: inputBEEF.txids, noSend: true, randomizeOutputs: false, signAndProcess: true },
  })
  const signable = created.signableTransaction
  if (!signable?.reference) throw new Error('The BNT action returned nothing to sign')
  const reference = signable.reference
  try {
    const beef = Beef.fromBinary(Array.from(signable.tx))
    const targets = new Map(args.inputs.map((i) => [i.outpoint.replace('_', '.').toLowerCase(), i]))
    const tx = beef.txs
      .map((entry) => entry.tx)
      .find((t) => t?.inputs.some((input, vin) => targets.has(`${sourceTxidOf(t, vin)}.${input.sourceOutputIndex}`)))
    if (!tx) throw new Error('The staged BNT action does not spend its inputs')
    if (!(await linkSources(active, tx, beef))) throw new Error('A staged BNT input has no source transaction')
    const spends: Record<number, { unlockingScript: string }> = {}
    for (let vin = 0; vin < tx.inputs.length; vin++) {
      const input = tx.inputs[vin]!
      const planned = targets.get(`${sourceTxidOf(tx, vin)}.${input.sourceOutputIndex}`)
      if (!planned) continue
      // BRC-253 §§6, 8: a countersigned source needs the acceptor's issuer signatures,
      // which this wallet cannot supply. An open unlock here would never validate.
      const source = input.sourceTransaction?.outputs[input.sourceOutputIndex]
      const sourceRead = source ? readBnt(source.lockingScript) : null
      if (sourceRead && 'clause' in sourceRead && sourceRead.clause.mode === 'countersign') {
        refuse('invalid-build', 'A countersigned BNT source needs the acceptor\'s issuer signatures, which this wallet does not sign. Nothing was signed.')
      }
      input.unlockingScript = bntOpenUnlock(await signInputWithWallet(active.wallet, tx, vin, planned.signer, planned.scope))
      spends[vin] = { unlockingScript: input.unlockingScript.toHex() }
    }
    if (Object.keys(spends).length !== args.inputs.length) throw new Error('A BNT input is missing from the staged action')
    const problem = args.check(tx)
    if (problem) refuse('invalid-build', `The built transaction fails BRC-255: ${problem}. Nothing was signed.`)
    const signed = await active.wallet.signAction({ reference, spends, options: { noSend: true } })
    const txid = typeof signed.txid === 'string' ? signed.txid.toLowerCase() : ''
    const raw = signed.tx
    const atomic = Array.isArray(raw) ? (raw as number[]) : raw ? Array.from(raw as Uint8Array) : []
    if (!TXID_RE.test(txid) || atomic.length === 0) throw new Error('The BNT action was not signed')
    const final = Beef.fromBinary(atomic).findTxid(txid)?.tx
    if (!final || idOf(final) !== txid) throw new Error('The signed BNT action is missing from its BEEF')
    final.inputs.forEach((input, vin) => {
      const staged = tx.inputs[vin]
      if (staged && sourceTxidOf(final, vin) === sourceTxidOf(tx, vin) && input.sourceOutputIndex === staged.sourceOutputIndex) {
        input.sourceTransaction ??= staged.sourceTransaction
      }
    })
    if (!(await linkSources(active, final))) throw new Error('The signed BNT action lost a source transaction')
    const after = args.check(final)
    if (after) {
      await active.wallet.abortAction({ reference: txid }).catch(() => {})
      throw new Error(`The signed BNT action fails BRC-255: ${after}`)
    }
    return { txid, atomic, tx: final }
  } catch (err) {
    await active.wallet.abortAction({ reference }).catch(() => {})
    throw err
  }
}

function resolveIptAuth(active: ActiveWallet, deploy: BntDeploy, explicit?: IptSpendAuth): IptSpendAuth | null {
  if (explicit) return explicit
  if (
    deploy.rules.mode === 'countersign' &&
    deploy.rules.issuer.m === 1 &&
    deploy.rules.issuer.keys.length === 1 &&
    deploy.fields.iss[0]?.toLowerCase() === selfOf(active)
  ) {
    return { kind: 'issuer' }
  }
  return null
}

/**
 * Stage, countersign (or release-unlock), and check one BRC-253 IPT action.
 * Never falls back to `bntOpenUnlock`: every countersigned input requires
 * verified singleton-issuer authority, explicit issuer cosignatures, or a
 * tracker-verified mined beacon release chain (BRC-253 §§6, 9, 11.6).
 */
async function signCountersignedBntAction(
  active: ActiveWallet,
  deploy: BntDeploy,
  auth: IptSpendAuth,
  args: {
    description: string
    labels: string[]
    inputs: Array<{ outpoint: string; description: string; signer: WalletSigner; scope: number }>
    outputs: PlannedOutput[]
    check: (tx: Transaction) => string | null
  },
): Promise<SignedBnt> {
  if (deploy.rules.mode !== 'countersign') {
    refuse('invalid-build', 'Countersigned signing requires an IPT deploy.')
  }
  const rules = deploy.rules
  let verifiedRelease: { kind: 'hash'; secret: number[] } | { kind: 'keys'; keys: string[]; privateKeys: Map<string, PrivateKey> } | null = null
  if (auth.kind === 'release') {
    const checked = await checkIptRelease(deploy, auth.chain, auth.tracker)
    if (!checked.ok) {
      refuse('invalid-build', `IPT release proof failed: ${checked.detail}`)
    }
    if ('secret' in checked) {
      verifiedRelease = { kind: 'hash', secret: checked.secret }
    } else {
      const allowed = new Set(checked.keys.map((k) => k.toLowerCase()))
      const privateKeys = new Map<string, PrivateKey>()
      const releaseTx = auth.chain[auth.chain.length - 1]
      if (releaseTx) {
        for (const out of releaseTx.outputs) {
          const rawChunks = out.lockingScript.chunks
          const retAt = rawChunks.findIndex((c) => c.op === 0x6a)
          const chunks = retAt >= 0 && rawChunks[retAt]?.data
            ? [...rawChunks.slice(0, retAt + 1), ...Script.fromBinary(rawChunks[retAt]!.data!).chunks]
            : rawChunks
          for (const chunk of chunks) {
            const data = chunk.data
            if (!data || data.length !== 32) continue
            try {
              const priv = new PrivateKey(Utils.toHex(data), 'hex', 'be', 'error')
              const pub = priv.toPublicKey().toString().toLowerCase()
              if (allowed.has(pub)) privateKeys.set(pub, priv)
            } catch { /* ignore non-key chunks */ }
          }
        }
      }
      verifiedRelease = { kind: 'keys', keys: checked.keys, privateKeys }
    }
  } else if (auth.kind === 'issuer') {
    if (rules.issuer.m !== 1 || rules.issuer.keys.length !== 1 || deploy.fields.iss[0]?.toLowerCase() !== selfOf(active)) {
      refuse('invalid-build', 'A countersigned BNT source needs the acceptor\'s issuer signatures, which this wallet does not sign. Nothing was signed.')
    }
  }
  const inputBEEF = await inputBeefFor(active, args.inputs.map((i) => i.outpoint))
  const unlockLen = Math.max(256, (rules.issuer.m + 2) * 76)
  const created = await active.wallet.createAction({
    description: args.description.slice(0, 50),
    labels: args.labels,
    inputBEEF: inputBEEF.binary,
    inputs: args.inputs.map((i) => ({ outpoint: i.outpoint, inputDescription: i.description, unlockingScriptLength: unlockLen })),
    outputs: args.outputs,
    options: { trustSelf: 'known', knownTxids: inputBEEF.txids, noSend: true, randomizeOutputs: false, signAndProcess: true },
  })
  const signable = created.signableTransaction
  if (!signable?.reference) throw new Error('The IPT action returned nothing to sign')
  const reference = signable.reference
  try {
    const beef = Beef.fromBinary(Array.from(signable.tx))
    const targets = new Map(args.inputs.map((i, idx) => [i.outpoint.replace('_', '.').toLowerCase(), { ...i, idx }]))
    const tx = beef.txs
      .map((entry) => entry.tx)
      .find((t) => t?.inputs.some((input, vin) => targets.has(`${sourceTxidOf(t, vin)}.${input.sourceOutputIndex}`)))
    if (!tx) throw new Error('The staged IPT action does not spend its inputs')
    if (!(await linkSources(active, tx, beef))) throw new Error('A staged IPT input has no source transaction')
    const spends: Record<number, { unlockingScript: string }> = {}
    for (let vin = 0; vin < tx.inputs.length; vin++) {
      const input = tx.inputs[vin]!
      const planned = targets.get(`${sourceTxidOf(tx, vin)}.${input.sourceOutputIndex}`)
      if (!planned) continue
      const holderSig = await signInputWithWallet(active.wallet, tx, vin, planned.signer, planned.scope)
      if (auth.kind === 'issuer') {
        const issuerSig = await signInputWithWallet(active.wallet, tx, vin, bntIssuerSigner('countersign'), BNT_ISSUER_SCOPE)
        input.unlockingScript = bntIssuerUnlock({ issuerSignatures: [issuerSig], shared: false, holderSignature: holderSig })
      } else if (auth.kind === 'cosignatures') {
        const orderedKeys = rules.issuer.keys.filter((k) => auth.signatures.has(k)).slice(0, rules.issuer.m)
        if (orderedKeys.length < rules.issuer.m) {
          refuse('invalid-build', `Need ${rules.issuer.m} issuer cosignatures, got ${orderedKeys.length}.`)
        }
        const issuerSignatures = orderedKeys.map((k) => {
          const sig = auth.signatures.get(k)?.[planned.idx]
          if (!sig?.length || sig[sig.length - 1] !== BNT_ISSUER_SCOPE) {
            refuse('invalid-build', 'Missing or invalid issuer cosignature for IPT input.')
          }
          return [...sig]
        })
        input.unlockingScript = bntIssuerUnlock({ issuerSignatures, shared: rules.issuer.keys.length > 1, holderSignature: holderSig })
      } else if (verifiedRelease?.kind === 'hash') {
        input.unlockingScript = bntReleaseUnlock(verifiedRelease.secret, holderSig)
      } else if (verifiedRelease?.kind === 'keys' && rules.release.kind === 'keys') {
        const relSigs = auth.signRelease
          ? await auth.signRelease(cloneTxForSigning(tx), vin, BNT_ISSUER_SCOPE)
          : (() => {
              const ordered = rules.release.keys
                .map((pub) => verifiedRelease.privateKeys.get(pub.toLowerCase()))
                .filter((p): p is PrivateKey => Boolean(p))
                .slice(0, rules.release.k)
              if (ordered.length < rules.release.k) {
                refuse('invalid-build', 'Disclosed release private keys missing for key-set release spend.')
              }
              return ordered.map((priv) => signInput(tx, vin, priv, BNT_ISSUER_SCOPE))
            })()
        input.unlockingScript = bntKeyReleaseUnlock(relSigs, holderSig)
      } else {
        refuse('invalid-build', 'Missing valid IPT release authorization.')
      }
      spends[vin] = { unlockingScript: input.unlockingScript.toHex() }
    }
    if (Object.keys(spends).length !== args.inputs.length) throw new Error('An IPT input is missing from the staged action')
    const problem = args.check(tx)
    if (problem) refuse('invalid-build', `The built transaction fails BRC-253: ${problem}. Nothing was signed.`)
    const signed = await active.wallet.signAction({ reference, spends, options: { noSend: true } })
    const txid = typeof signed.txid === 'string' ? signed.txid.toLowerCase() : ''
    const raw = signed.tx
    const atomic = Array.isArray(raw) ? (raw as number[]) : raw ? Array.from(raw as Uint8Array) : []
    if (!TXID_RE.test(txid) || atomic.length === 0) throw new Error('The IPT action was not signed')
    const final = Beef.fromBinary(atomic).findTxid(txid)?.tx
    if (!final || idOf(final) !== txid) throw new Error('The signed IPT action is missing from its BEEF')
    final.inputs.forEach((input, vin) => {
      const staged = tx.inputs[vin]
      if (staged && sourceTxidOf(final, vin) === sourceTxidOf(tx, vin) && input.sourceOutputIndex === staged.sourceOutputIndex) {
        input.sourceTransaction ??= staged.sourceTransaction
      }
    })
    if (!(await linkSources(active, final))) throw new Error('The signed IPT action lost a source transaction')
    const after = args.check(final)
    if (after) {
      await active.wallet.abortAction({ reference: txid }).catch(() => {})
      throw new Error(`The signed IPT action fails BRC-253: ${after}`)
    }
    return { txid, atomic, tx: final }
  } catch (err) {
    await active.wallet.abortAction({ reference }).catch(() => {})
    throw err
  }
}

async function commitSigned(signed: SignedBnt, assetIds: readonly string[], awaitMiners: boolean): Promise<void> {
  rememberBeefTree(signed.atomic, signed.txid)
  await putBntTx(signed.tx)
  for (const assetId of assetIds) await markBntValidated([signed.txid], assetId)
  const { registerSignedSend, propagateSignedSend, startSignedSendPropagation } = await import('../signedSendLifecycle')
  const handle = await registerSignedSend({ txid: signed.txid, atomicBeef: signed.atomic, flow: 'bnt' })
  if (!awaitMiners) {
    startSignedSendPropagation(handle)
    return
  }
  await propagateSignedSend(handle).catch((err) => {
    console.warn('[bnt] propagation queued', errorText(err))
  })
}

/**
 * Finish a BNT action this wallet signed but never committed, because the
 * app stopped between `signAction` and `commitSigned`: re-check every asset it
 * carries against its deploy, then validate and propagate it as the build
 * would have. A committed action is left alone.
 */
export async function adoptSignedBntAction(txid: string): Promise<void> {
  const active = requireActive()
  const id = txid.toLowerCase()
  if (await getBntTx(id)) return
  const tx = await linkedTx(active, id)
  if (!tx) throw new Error(`Transaction ${id} is not in this wallet`)
  const assetIds = new Set<string>()
  const deployed = new Set<string>()
  tx.outputs.forEach((output, vout) => {
    const read = readBnt(output.lockingScript)
    if (!read) return
    if (read.form === 'deploy') deployed.add(bntAssetId(id, vout))
    else assetIds.add(read.assetId)
  })
  for (const assetId of deployed) {
    const vout = tx.outputs.findIndex((_, i) => bntAssetId(id, i) === assetId)
    if (!(await deployOf(active, assetId, { txid: id, vout }, tx))) throw new Error(`${id} does not read back as the deploy of ${assetId}`)
    await putBntDeployRecord({ assetId, txid: id, vout })
  }
  for (const assetId of assetIds) {
    if (deployed.has(assetId)) continue
    const deploy = await deployOf(active, assetId)
    if (!deploy) throw new Error(`No deploy of ${assetId} for ${id}`)
    const check = checkBntTx(tx, deploy)
    if (!check.ok) throw new Error(`${id} fails BRC-255: ${check.reason}: ${check.detail}`)
  }
  if (deployed.size + assetIds.size === 0) throw new Error(`${id} carries no BNT asset`)
  await commitSigned({ txid: id, atomic: await atomicBeefFor(active, tx), tx }, [...deployed, ...assetIds], false)
  console.info(`[bnt] adopted ${id.slice(0, 12)} (${[...deployed, ...assetIds].length} asset(s))`)
}

// ── Issue ──────────────────────────────────────────────────────────────────

async function issuerCoin(active: ActiveWallet, issuerPub: string): Promise<string> {
  const lock = p2pkLock(issuerPub).toHex()
  const page = await active.wallet.listOutputs({ basket: ISSUER_BASKET, include: 'locking scripts', limit: 100 })
  const candidates = (page.outputs ?? []).filter((o) => o.spendable !== false && (o.lockingScript ?? '').toLowerCase() === lock)
  // A held coin is only usable when its funding transaction can be put into the
  // input BEEF. One whose parent neither this device nor the network can supply
  // failed every issue with "input is not available"; skip it, and ask the
  // toolbox's own storage for the transaction before giving up on it.
  for (const o of candidates) {
    const outpoint = o.outpoint.replace('_', '.')
    const txid = outpoint.split('.')[0]!.toLowerCase()
    if (await rawTx(active, txid)) return outpoint
    try {
      const own = await active.wallet.listOutputs({ basket: ISSUER_BASKET, include: 'entire transactions', limit: 100 })
      if (own.BEEF?.length) {
        rememberBeefTree(Array.from(own.BEEF), txid)
        if (await rawTx(active, txid)) return outpoint
      }
    } catch {
      // Fall through to a fresh coin.
    }
    console.warn(`[bnt] issuer coin ${outpoint.slice(0, 12)} has no reachable source transaction; making a new one`)
  }
  const startedAt = Date.now()
  const created = await active.wallet.createAction({
    description: 'BNT issuer coin',
    labels: [LABEL, 'bnt-issuer'],
    outputs: [{ lockingScript: lock, satoshis: 1, outputDescription: 'BNT issuer coin', basket: ISSUER_BASKET, tags: ['bnt-issuer'] }],
    options: { randomizeOutputs: false, noSend: true, acceptDelayedBroadcast: true },
  })
  const txid = created.txid?.toLowerCase() ?? ''
  const atomic = created.tx ? Array.from(created.tx) : []
  if (!TXID_RE.test(txid) || atomic.length === 0) throw new Error('The BNT issuer coin was not signed')
  rememberBeefTree(atomic, txid)
  const { registerSignedSend, propagateSignedSend } = await import('../signedSendLifecycle')
  await propagateSignedSend(await registerSignedSend({ txid, atomicBeef: atomic, flow: 'bnt' }))
  log('issuer coin', startedAt)
  return `${txid}.0`
}

type MediaArg = { mediaType?: unknown; base64?: unknown }

function mediaOf(arg: MediaArg | undefined, max: number, what: string): { mediaType: string; bytes: Uint8Array } | undefined {
  if (arg == null) return undefined
  const mediaType = typeof arg.mediaType === 'string' ? arg.mediaType.trim() : ''
  const bytes = typeof arg.base64 === 'string' ? Uint8Array.from(Utils.toArray(arg.base64, 'base64')) : new Uint8Array()
  if (!mediaType || bytes.length === 0 || bytes.length > max) {
    refuse('bad-asset-args', `The ${what} needs a media type and 1 byte to ${Math.round(max / 1024)} KiB.`)
  }
  return { mediaType, bytes }
}

export type IssueBntArgs = {
  kind?: unknown
  supply?: unknown
  sym?: unknown
  name?: unknown
  dec?: unknown
  icon?: MediaArg
  content?: MediaArg
  /** A token whose deploy is its mint authority (a collection's authority for items). */
  auth?: unknown
  /** Cap on the units that may ever exist, the supply included; implies `auth`. */
  max?: unknown
  /** Cap on the member items a collection may ever deploy; implies `auth`. */
  size?: unknown
  /** An item's collection: a token asset whose authority this wallet holds. */
  collection?: unknown
  /** Handle bound to an identity key card IPT item (BRC-255 `hdl`). */
  hdl?: unknown
  mode?: unknown
  /** Countersigned: issuer identity keys (compressed public keys). */
  iss?: unknown
  /** Countersigned: m-of-n threshold for issuer signatures. */
  m?: unknown
  /** Countersigned: the beacon's first outpoint, `txid_vout`. */
  bcn?: unknown
  /** Countersigned: seconds between mined beacons before the asset has lapsed (min 604800). */
  sil?: unknown
  /** Countersigned: HASH160 of the release secret (20 bytes hex). */
  rel?: unknown
  /** Countersigned: release keys (compressed public keys). */
  relk?: unknown
  /** Countersigned: k-of-n threshold for release keys. */
  k?: unknown
}

/** Wallet-internal options; the BRC-100 dispatcher never passes them, so an app cannot set them. */
export type BntWalletOptions = {
  /** Extra action labels, written atomically with the transaction (they ride the BRC-39 history). */
  labels?: readonly string[]
  /**
   * A backed token (BRC-255 `bk`): the deposit this deploy or mint issues
   * units against. A deploy also names the chain and reserve.
   */
  backing?: { deposit: BackingOutpoint; bk?: BntBacking }
  /**
   * Countersigned (BRC-253) spend authorization: singleton issuer self-sign,
   * assembled issuer cosignatures, or a tracker-verified mined beacon release.
   */
  iptAuth?: IptSpendAuth
}

export type IptSpendAuth =
  | { kind: 'issuer' }
  | { kind: 'cosignatures'; signatures: ReadonlyMap<string, readonly number[][]> }
  | {
      kind: 'release'
      chain: readonly Transaction[]
      tracker: ChainTracker
      signRelease?: (tx: Transaction, vin: number, scope: number) => Promise<number[][]>
    }

export type IssueBntResult = { assetId: string; txid: string; kind: 'token' | 'item'; supply: string; basket: string }

/** Plain checks of issue arguments, before anything is staged. */
export function bntIssueFields(args: IssueBntArgs, identityKey: string): { fields: BntDeployFields; supply: bigint } {
  const mode: BntMode = args.mode == null ? 'open' : args.mode === 'countersign' ? 'countersign' : 'open'
  if (args.mode != null && args.mode !== 'open' && args.mode !== 'countersign') {
    refuse('unsupported-mode', 'Mode is "open" or "countersign".')
  }
  const kind = args.kind === 'item' ? 'item' : args.kind === 'token' || args.kind == null ? 'token' : null
  if (!kind) refuse('bad-asset-args', 'kind must be "token" or "item".')
  const supplyRaw = kind === 'item' ? String(args.supply ?? '1') : String(args.supply ?? '').trim()
  if (!/^\d+$/.test(supplyRaw) || BigInt(supplyRaw) <= 0n || BigInt(supplyRaw) > BNT_MAX_AMOUNT) {
    refuse('bad-asset-args', 'supply must be a whole number from 1 to 2^64-1.')
  }
  if (kind === 'item' && supplyRaw !== '1') refuse('bad-asset-args', 'An item has a supply of exactly 1.')
  const sym = typeof args.sym === 'string' ? args.sym.trim() : ''
  const name = typeof args.name === 'string' ? args.name.trim() : ''
  const hdl = typeof args.hdl === 'string' ? args.hdl.trim().replace(/^\$/, '') : ''
  if (kind === 'token' && !sym) refuse('bad-asset-args', 'A token needs a symbol.')
  if (kind === 'item' && !name) refuse('bad-asset-args', 'An item needs a name.')
  const dec = args.dec == null ? undefined : Number(args.dec)
  const icon = mediaOf(args.icon, BNT_MAX_ICON_BYTES, 'icon')
  const content = kind === 'item' ? mediaOf(args.content, BNT_MAX_CONTENT_BYTES, 'content') : undefined
  if (kind === 'token' && args.content != null) refuse('bad-asset-args', 'Only an item carries content.')
  const collection = args.collection == null ? undefined : String(args.collection).trim().toLowerCase()
  if (collection != null && (kind !== 'item' || !isBntAssetId(collection))) {
    refuse('bad-asset-args', 'collection is the 40-hex asset id of a token whose authority you hold, on an item.')
  }
  if (args.auth != null && typeof args.auth !== 'boolean') refuse('bad-asset-args', 'auth is true or false.')
  const cap = (name: 'max' | 'size'): bigint | undefined => {
    const raw = args[name]
    if (raw == null) return undefined
    const text = String(raw).trim()
    if (!/^\d+$/.test(text) || BigInt(text) < 1n || BigInt(text) > BNT_MAX_AMOUNT) {
      refuse('bad-asset-args', `${name} must be a whole number from 1 to 2^64-1.`)
    }
    return BigInt(text)
  }
  const max = cap('max')
  const size = cap('size')
  if ((max != null || size != null) && (kind !== 'token' || args.auth === false)) {
    refuse('bad-asset-args', 'max and size cap minting, so they go on a token with a mint authority.')
  }
  if (max != null && BigInt(supplyRaw) > max) refuse('bad-asset-args', `supply ${supplyRaw} is over max ${max}.`)
  const auth = args.auth === true || max != null || size != null

  // Countersigned (IPT) validation: beacon, silence, release, issuer set.
  let issuerKeys: string[]
  let sil: number | undefined
  let rel: string | undefined
  let relk: string[] | undefined
  let k: number | undefined
  let m: number | undefined
  if (mode === 'countersign') {
    issuerKeys = []
    const rawIss = Array.isArray(args.iss) ? args.iss : args.iss != null ? [args.iss] : [identityKey]
    for (const key of rawIss) {
      if (typeof key !== 'string' || !KEY_RE.test(key)) {
        refuse('bad-asset-args', 'Issuer keys are compressed public keys.')
      }
      issuerKeys.push(key.toLowerCase())
    }
    const n = issuerKeys.length
    const mRaw = args.m == null ? 1 : Number(args.m)
    if (!Number.isInteger(mRaw) || mRaw < 1 || mRaw > n || (n > 1 && 2 * mRaw <= n)) {
      refuse('bad-asset-args', 'm is a majority of iss (2m > n).')
    }
    m = mRaw
    if (!args.bcn || typeof args.bcn !== 'string') {
      refuse('bad-asset-args', 'A countersigned asset names its beacon (bcn) as txid_vout.')
    }
    outpointBytes(args.bcn)
    const silRaw = args.sil == null ? undefined : Number(args.sil)
    if (silRaw == null || !Number.isSafeInteger(silRaw) || silRaw < BNT_MIN_SILENCE_SECONDS) {
      refuse('bad-asset-args', `sil is at least ${BNT_MIN_SILENCE_SECONDS} seconds.`)
    }
    sil = silRaw
    const relRaw = args.rel
    const relkRaw = Array.isArray(args.relk) ? args.relk : args.relk != null ? [args.relk] : undefined
    const kRaw = args.k == null ? undefined : Number(args.k)
    const hashRelease = typeof relRaw === 'string'
    const keysRelease = relkRaw != null
    if (hashRelease === keysRelease) {
      refuse('bad-asset-args', 'A countersigned asset has exactly one release: rel, or relk with k.')
    }
    if (hashRelease && !/^[0-9a-f]{40}$/.test(relRaw)) {
      refuse('bad-asset-args', 'rel is 20 bytes.')
    } else if (hashRelease) {
      rel = relRaw
    }
    if (keysRelease) {
      if (relkRaw!.some((r) => typeof r !== 'string' || !KEY_RE.test(r))) {
        refuse('bad-asset-args', 'relk keys are compressed public keys.')
      }
      relk = relkRaw!.map((r) => r.toLowerCase())
      if (relk.length < 1 || relk.length > 5 || new Set(relk).size !== relk.length) {
        refuse('bad-asset-args', 'relk names 1 to 5 distinct keys.')
      }
      if (!Number.isInteger(kRaw!) || kRaw! < 1 || kRaw! > relk.length) {
        refuse('bad-asset-args', 'k is 1 to the number of release keys.')
      }
      k = kRaw
      if (relk!.some((rk) => issuerKeys.includes(rk))) {
        refuse('bad-asset-args', 'A release key may not also be an issuer key.')
      }
    }
  } else {
    issuerKeys = [identityKey.toLowerCase()]
  }

  const fields: BntDeployFields = {
    mode,
    kind,
    iss: issuerKeys,
    m: mode === 'countersign' ? m! : 1,
    ...(auth ? { auth: true } : {}),
    ...(max != null ? { max } : {}),
    ...(size != null ? { size } : {}),
    ...(sym ? { sym } : {}),
    ...(name ? { name } : {}),
    ...(dec != null ? { dec } : {}),
    ...(icon ? { icon } : {}),
    ...(content ? { ctype: content.mediaType, c: content.bytes } : {}),
    ...(collection ? { col: collection } : {}),
    ...(hdl ? { hdl } : {}),
    ...(mode === 'countersign'
      ? {
          bcn: args.bcn as string,
          sil: sil!,
          ...(rel != null ? { rel } : {}),
          ...(relk != null ? { relk, k: k! } : {}),
        }
      : {}),
  }
  try {
    encodeBntPayload(fields)
  } catch (err) {
    refuse('bad-asset-args', errorText(err))
  }
  return { fields, supply: BigInt(supplyRaw) }
}

/**
 * Outputs that hand an authority (and a deploy's units) spent by this wallet
 * back to it. A capped authority states `issued`: the row's count plus what
 * this transaction issues.
 */
async function carryBack(active: ActiveWallet, row: BntRow, deploy: BntDeploy, prefix: string, issued: BntIssued | undefined = row.issued): Promise<PlannedOutput[]> {
  const out: PlannedOutput[] = []
  // A countersigned deploy keeps its issuer and release clause on every
  // carried-back output; an open deploy keeps the open clause.
  const clauseFor = (holder: string): BntClause => deploy.fields.mode === 'countersign'
    ? {
        mode: 'countersign',
        holder,
        issuer: { m: deploy.fields.m, keys: deploy.fields.iss.map((identity) => bntIssuerKeyOf(identity, deploy.fields.mode)) },
        release: deploy.fields.rel ? { kind: 'hash', rel: deploy.fields.rel } : { kind: 'keys', k: deploy.fields.k!, keys: deploy.fields.relk! },
      }
    : { mode: 'open', holder }
  if (row.read.form !== 'authority' && row.amount > 0n) {
    const { holder, remittance } = await freshHolder(active, selfOf(active), prefix, deploy.fields.mode)
    out.push({
      lockingScript: bntHeldLock({ assetId: row.assetId, amount: row.amount, clause: clauseFor(holder) }).toHex(),
      satoshis: 1,
      outputDescription: 'BNT units back to the holder',
      basket: bntFilingOf(deploy.fields.kind, deploy.fields.mode),
      tags: rowTags(row.assetId, deploy, 'held', row.amount),
      customInstructions: rowInstructions(row.assetId, deploy.fields, 'held', row.amount, remittance),
    })
  }
  if (row.authority) {
    const { holder, remittance } = await freshHolder(active, selfOf(active), prefix, deploy.fields.mode)
    out.push({
      lockingScript: bntAuthorityLock({ assetId: row.assetId, clause: clauseFor(holder), ...(issued ? { issued } : {}) }).toHex(),
      satoshis: 1,
      outputDescription: 'BNT authority',
      basket: bntFilingOf(deploy.fields.kind, deploy.fields.mode),
      tags: rowTags(row.assetId, deploy, 'authority', 0n),
      customInstructions: rowInstructions(row.assetId, deploy.fields, 'authority', 0n, remittance),
    })
  }
  return out
}

/**
 * Deploy an open BRC-255 token or item. This identity is the issuer: an
 * issuer coin signed ALL|FORKID proves it (§3). Output 0 is the deploy, held
 * by this wallet in `bntft` (token) or `bntnft` (item). An item in a
 * collection spends that collection's authority and gets it back.
 */
export async function issueBntAsset(args: IssueBntArgs, opts: BntWalletOptions = {}): Promise<IssueBntResult> {
  return runExclusiveSpend(async () => {
    const startedAt = Date.now()
    const active = requireActive()
    const chart = createActor(bntMachine).start()
    chart.send({ type: 'ISSUE' })
    try {
      const parsed = bntIssueFields(args, active.identityKey)
      const supply = parsed.supply
      const fields: BntDeployFields = opts.backing?.bk ? { ...parsed.fields, bk: opts.backing.bk } : parsed.fields
      if (fields.bk) {
        try {
          encodeBntPayload(fields)
        } catch (err) {
          refuse('bad-asset-args', errorText(err))
        }
      }
      const prefix = freshDerivationString()
      const first = await freshHolder(active, selfOf(active), prefix, fields.mode)
      const basket = bntFilingOf(fields.kind, fields.mode)
      const inputs: Array<{ outpoint: string; description: string; signer: WalletSigner; scope: number }> = []
      // Build clause with proper types for countersign mode
      const deployClause: BntClause = fields.mode === 'countersign'
        ? {
            mode: 'countersign',
            holder: first.holder,
            issuer: { m: fields.m, keys: fields.iss.map((identity) => bntIssuerKeyOf(identity, fields.mode)) },
            release: fields.rel ? { kind: 'hash', rel: fields.rel } : { kind: 'keys', k: fields.k!, keys: fields.relk! },
          }
        : { mode: 'open', holder: first.holder }
      const outputs: PlannedOutput[] = [
        {
          lockingScript: bntDeployLock({ supply, payload: encodeBntPayload(fields), clause: deployClause }).toHex(),
          satoshis: 1,
          outputDescription: `${fields.mode === 'countersign' ? 'IPT' : 'BNT'} ${fields.kind} deploy`,
          basket,
          tags: rowTags('deploy', { fields }, 'deploy', supply),
          customInstructions: rowInstructions(null, fields, 'deploy', supply, first.remittance),
        },
      ]
      // Countersigned beacon output
      if (fields.mode === 'countersign') {
        const beaconRules: BntRules = {
          mode: 'countersign',
          issuer: { m: fields.m, keys: fields.iss.map((identity) => bntIssuerKeyOf(identity, fields.mode)) },
          release: fields.rel ? { kind: 'hash', rel: fields.rel } : { kind: 'keys', k: fields.k!, keys: fields.relk! },
        }
        outputs.push({
          lockingScript: bntBeaconLock(beaconRules).toHex(),
          satoshis: 1,
          outputDescription: 'IPT beacon',
          basket: ISSUER_BASKET,
          tags: ['ipt-beacon'],
        })
      }
      let collection: { row: BntRow; deploy: BntDeploy } | null = null
      if (fields.col) {
        const authority = (await heldRows(active, BNT_TOKEN_BASKET, fields.col)).find((r) => r.authority)
        const deploy = authority ? await deployOf(active, fields.col) : null
        if (!authority || !deploy) refuse('not-held', 'This wallet holds no authority of that collection.')
        if (deploy.fields.mode !== 'open') refuse('unsupported-mode', 'The collection is not an open BNT asset.')
        if (deploy.fields.size != null && authority.issued && authority.issued.members >= deploy.fields.size) {
          refuse('over-cap', `The collection is full: all ${deploy.fields.size} of its items are deployed.`)
        }
        collection = { row: authority, deploy }
        inputs.push({ outpoint: authority.outpoint, description: 'BNT collection authority', signer: bntHolderSigner(active.identityKey, authority.remittance), scope: BNT_HOLDER_SCOPE })
        const issued = authority.issued ? { units: authority.issued.units, members: authority.issued.members + 1n } : undefined
        outputs.push(...(await carryBack(active, authority, deploy, prefix, issued)))
      }
      if (fields.bk) {
        outputs.push({ lockingScript: bntBackingScript(opts.backing!.deposit, null), satoshis: 0, outputDescription: 'BNT backing deposit' })
      }
      // Issuer input/output: handle multiple issuers for countersigned
      if (fields.mode === 'countersign' && fields.iss.length > 1) {
        const issuerLock = multisigLock(fields.m, fields.iss)
        inputs.unshift({ outpoint: await issuerCoin(active, fields.iss[0]), description: 'IPT issuer signature', signer: bntIssuerSigner(fields.mode), scope: BNT_ISSUER_SCOPE })
        outputs.push({ lockingScript: issuerLock.toHex(), satoshis: 1, outputDescription: 'IPT issuer coin', basket: ISSUER_BASKET, tags: ['ipt-issuer'] })
      } else {
        const issuerPub = bntIssuerKeyOf(active.identityKey, fields.mode)
        inputs.unshift({ outpoint: await issuerCoin(active, issuerPub), description: 'BNT issuer signature', signer: bntIssuerSigner(fields.mode), scope: BNT_ISSUER_SCOPE })
        outputs.push({ lockingScript: p2pkLock(issuerPub).toHex(), satoshis: 1, outputDescription: 'BNT issuer coin', basket: ISSUER_BASKET, tags: ['bnt-issuer'] })
      }
      chart.send({ type: 'BUILT' })
      const label = fields.kind === 'item' ? fields.name! : `${formatTokenAmount(String(supply ?? 0), fields.dec ?? 0)} ${fields.sym}`
      let deploy: BntDeploy | null = null
      const signed = await signBntAction(active, {
        description: `Issue ${label} (BNT)`,
        labels: [LABEL, 'bnt-issue', ...(opts.labels ?? [])],
        inputs,
        outputs,
        check: (tx) => {
          const read = readBntDeploy(tx, 0)
          if (!read.ok) return `${read.reason}: ${read.detail}`
          if (collection) {
            if (!read.deploy.member) return 'the item does not spend its collection authority'
            const carried = checkBntTx(tx, collection.deploy)
            if (!carried.ok) return `${carried.reason}: ${carried.detail}`
          }
          deploy = read.deploy
          return null
        },
      })
      const issued = deploy as BntDeploy | null
      if (!issued) throw new Error('The signed deploy does not read back')
      chart.send({ type: 'SIGNED', txid: signed.txid })
      await putBntDeployRecord({ assetId: issued.assetId, txid: signed.txid, vout: 0 })
      deployCache.set(issued.assetId, issued)
      rememberBntAsset(issued.assetId, issued.fields)
      bntDeployArt(issued.assetId, issued.fields)
      await commitSigned(signed, [issued.assetId, ...(collection ? [collection.row.assetId] : [])], true)
      chart.send({ type: 'BROADCASTED' })
      chart.send({ type: 'DELIVERED' })
      recordAppActivity({ origin: WALLET_ACTIVITY_ORIGIN, kind: 'earned', sats: 0, method: issued.fields.kind === 'item' ? 'mint-collectable' : 'mint-token', note: `Issued ${label}`, txid: signed.txid, item: bntActivityItem(active, issued.assetId, issued.fields, BigInt(supply ?? 0)) })
      scheduleHistoryBackupPush('bnt')
      log('issue', startedAt)
      return { assetId: issued.assetId, txid: signed.txid, kind: fields.kind, supply: supply.toString(), basket }
    } catch (err) {
      chart.send({ type: 'FAIL', error: errorText(err) })
      throw err
    } finally {
      chart.stop()
    }
  }, undefined, { promote: false })
}

// ── Mint ───────────────────────────────────────────────────────────────────

/**
 * Move a proven backed deploy's units and its authority into separate
 * outputs, issuing nothing. A mint that spent the deploy would rewrite those
 * proven units into outputs that wait on the new deposit's proof.
 */
async function splitBackedDeploy(active: ActiveWallet, row: BntRow, deploy: BntDeploy): Promise<BntRow> {
  const signed = await signBntAction(active, {
    description: `Split ${deploy.fields.sym ?? 'units'} deploy (BNT)`,
    labels: [LABEL, 'bnt-split'],
    inputs: [{ outpoint: row.outpoint, description: 'BNT deploy', signer: bntHolderSigner(active.identityKey, row.remittance, deploy.fields.mode), scope: BNT_HOLDER_SCOPE }],
    outputs: await carryBack(active, row, deploy, freshDerivationString()),
    check: (tx) => {
      const check = checkBntTx(tx, deploy)
      if (!check.ok) return `${check.reason}: ${check.detail}`
      if (check.minted !== 0n) return `it issues ${check.minted} units`
      return null
    },
  })
  await commitSigned(signed, [deploy.assetId], true)
  const authority = (await heldRows(active, bntFilingOf('token', deploy.fields.mode), deploy.assetId)).find((r) => r.authority && r.txid === signed.txid)
  if (!authority) throw new Error('The split deploy left no authority')
  return authority
}

export type MintBntResult = { assetId: string; txid: string; amount: string; issued?: { units: string; members: string } }

/**
 * Mint units of an open BNT token whose authority this wallet holds (§5).
 * The new units and the authority come back to this wallet; a capped
 * token's authority states the new total, and the cap is never passed.
 */
/** Every refusal a mint can give from local state alone; it reads and writes nothing else. */
async function mintChecks(active: ActiveWallet, args: { assetId?: unknown; amount?: unknown }, opts: BntWalletOptions) {
  const assetId = String(args.assetId ?? '').trim().toLowerCase()
  if (!isBntAssetId(assetId)) refuse('bad-asset-args', 'assetId is a 40-hex BNT asset id.')
  const amountRaw = String(args.amount ?? '').trim()
  if (!/^\d+$/.test(amountRaw) || BigInt(amountRaw) <= 0n || BigInt(amountRaw) > BNT_MAX_AMOUNT) {
    refuse('bad-asset-args', 'amount is a whole number of units, at least 1.')
  }
  const amount = BigInt(amountRaw)
  const deploy = await deployOf(active, assetId)
  if (!deploy) refuse('not-held', 'This wallet does not know that asset.')
  if (deploy.fields.mode !== 'open' && deploy.fields.mode !== 'countersign') refuse('unsupported-mode', 'This wallet mints open or countersigned BNT assets only.')
  const policy = bntSupplyPolicy(deploy.fields)
  if (policy.kind === 'fixed') refuse('fixed-supply', 'This asset has a fixed supply; nothing more can be minted.')
  const authority = (await heldRows(active, bntFilingOf('token', deploy.fields.mode), assetId)).find((r) => r.authority)
  if (!authority) refuse('not-held', "This wallet does not hold the asset's mint authority.")
  if (deploy.fields.bk) {
    if (!opts.backing) refuse('bad-asset-args', 'A backed token mints only against a deposit.')
    const backs = await getBntDepositIssuance(backingDepositKey(deploy.fields.bk, opts.backing.deposit))
    if (backs) refuse('bad-asset-args', `That deposit already backs ${backs}.`)
  } else if (opts.backing) {
    refuse('bad-asset-args', 'Only a backed token mints against a deposit.')
  }
  return { assetId, amount, deploy, policy, authority }
}

/** Refuse a mint the wallet would refuse anyway, before anyone is asked to approve it. */
export async function preflightBntMint(args: { assetId?: unknown; amount?: unknown }): Promise<void> {
  await mintChecks(requireActive(), args, {})
}

export async function mintBntAsset(args: { assetId?: unknown; amount?: unknown }, opts: BntWalletOptions = {}): Promise<MintBntResult> {
  return runExclusiveSpend(async () => {
    const startedAt = Date.now()
    const active = requireActive()
    const chart = createActor(bntMachine).start()
    chart.send({ type: 'MINT' })
    try {
      const { assetId, amount, deploy, policy, authority: held } = await mintChecks(active, args, opts)
      let authority = held
      if (deploy.fields.bk) {
        if (authority.amount > 0n) {
          // Spending the deploy moves its units; they wait for the first deposit's proof.
          if (authority.locked) refuse('awaiting-backing', 'The first deposit has no burial proof yet; this mint waits for it.')
          authority = await splitBackedDeploy(active, authority, deploy)
        }
      }
      let issued: BntIssued | undefined
      if (policy.kind === 'capped') {
        if (!authority.issued) refuse('invalid-build', 'The authority carries no issued count.')
        issued = { units: authority.issued.units + amount, members: authority.issued.members }
        if (policy.max != null && issued.units > policy.max) {
          refuse('over-cap', `At most ${policy.max - authority.issued.units} more can be minted; the cap is ${policy.max}.`)
        }
      }
      const prefix = freshDerivationString()
      const minted = await freshHolder(active, selfOf(active), prefix, deploy.fields.mode)
      const basket = bntFilingOf(deploy.fields.kind, deploy.fields.mode)
      // Build clause with proper types for countersign mode
      const mintClause: BntClause = deploy.fields.mode === 'countersign'
        ? {
            mode: 'countersign',
            holder: minted.holder,
            issuer: { m: deploy.fields.m, keys: deploy.fields.iss.map((identity) => bntIssuerKeyOf(identity, deploy.fields.mode)) },
            release: deploy.fields.rel ? { kind: 'hash', rel: deploy.fields.rel } : { kind: 'keys', k: deploy.fields.k!, keys: deploy.fields.relk! },
          }
        : { mode: 'open', holder: minted.holder }
      const outputs: PlannedOutput[] = [
        {
          lockingScript: bntHeldLock({ assetId, amount, clause: mintClause }).toHex(),
          satoshis: 1,
          outputDescription: 'BNT minted units',
          basket,
          tags: rowTags(assetId, deploy, 'held', amount),
          customInstructions: rowInstructions(assetId, deploy.fields, 'held', amount, minted.remittance),
        },
        ...(await carryBack(active, authority, deploy, prefix, issued)),
        ...(opts.backing ? [{ lockingScript: bntBackingScript(opts.backing.deposit, assetId), satoshis: 0, outputDescription: 'BNT backing deposit' }] : []),
      ]
      chart.send({ type: 'BUILT' })
      const label = bntAmountLabel(assetId, amount)
      const signArgs = {
        description: `Mint ${label} (${deploy.fields.mode === 'countersign' ? 'IPT' : 'BNT'})`,
        labels: [LABEL, 'bnt-mint', ...(opts.labels ?? [])],
        inputs: [{ outpoint: authority.outpoint, description: 'BNT mint authority', signer: bntHolderSigner(active.identityKey, authority.remittance, deploy.fields.mode), scope: BNT_HOLDER_SCOPE }],
        outputs,
        check: (tx: Transaction) => {
          const check = checkBntTx(tx, deploy)
          if (!check.ok) return `${check.reason}: ${check.detail}`
          const written = check.outputs.reduce((sum, o) => sum + o.amount, 0n)
          if (written !== authority.amount + amount) return `it writes ${written} units, not ${authority.amount + amount}`
          if (!check.outputs.some((o) => o.authority)) return 'the authority is not handed back'
          return null
        },
      }
      let signed: SignedBnt
      if (deploy.fields.mode === 'countersign') {
        const iptAuth = resolveIptAuth(active, deploy, opts.iptAuth)
        if (!iptAuth) {
          refuse('invalid-build', 'A countersigned BNT source needs the acceptor\'s issuer signatures, which this wallet does not sign. Nothing was signed.')
        }
        signed = await signCountersignedBntAction(active, deploy, iptAuth, signArgs)
      } else {
        signed = await signBntAction(active, signArgs)
      }
      chart.send({ type: 'SIGNED', txid: signed.txid })
      await commitSigned(signed, [assetId], true)
      chart.send({ type: 'BROADCASTED' })
      chart.send({ type: 'DELIVERED' })
      recordAppActivity({ origin: WALLET_ACTIVITY_ORIGIN, kind: 'earned', sats: 0, method: 'mint-token', note: `Minted ${label}`, txid: signed.txid, item: bntActivityItem(active, assetId, deploy.fields, amount) })
      scheduleHistoryBackupPush('bnt')
      log('mint', startedAt)
      return {
        assetId,
        txid: signed.txid,
        amount: amount.toString(),
        ...(issued ? { issued: { units: issued.units.toString(), members: issued.members.toString() } } : {}),
      }
    } catch (err) {
      chart.send({ type: 'FAIL', error: errorText(err) })
      throw err
    } finally {
      chart.stop()
    }
  }, undefined, { promote: false })
}

// ── Transfer ───────────────────────────────────────────────────────────────

export type TransferBntResult = { assetId: string; txid: string; amount: string; recipient: string; delivered: boolean }

function pickRows(rows: BntRow[], amount: bigint): BntRow[] | null {
  const chosen: BntRow[] = []
  let sum = 0n
  for (const row of [...rows].sort((a, b) => (b.amount > a.amount ? 1 : b.amount < a.amount ? -1 : 0))) {
    if (sum >= amount) break
    if (row.read.form === 'authority' || row.locked) continue
    chosen.push(row)
    sum += row.amount
  }
  return sum >= amount && chosen.length <= MAX_INPUTS ? chosen : null
}

/**
 * Send units of an open BNT asset to an identity. The holder signs each input
 * ALL|ANYONECANPAY|FORKID; the recipient's output is locked to a fresh
 * `[2, "bnt holder"]` key it derives from the remittance in the package,
 * which goes to its box (and the durable outbox until it lands).
 */
type TransferArgs = { assetId?: unknown; recipient?: unknown; amount?: unknown }

/** Every refusal a transfer can give, and the outputs it would spend; it writes nothing. */
async function transferChecks(active: ActiveWallet, args: TransferArgs) {
  const assetId = String(args.assetId ?? '').trim().toLowerCase()
  if (!isBntAssetId(assetId)) refuse('bad-asset-args', 'assetId is a 40-hex BNT asset id.')
  const recipient = String(args.recipient ?? '').trim().toLowerCase()
  if (!KEY_RE.test(recipient)) refuse('bad-asset-args', 'recipient is an identity key.')
  const deploy = await deployOf(active, assetId)
  if (!deploy) refuse('not-held', 'This wallet does not know that asset.')
  if (deploy.fields.mode !== 'open' && deploy.fields.mode !== 'countersign') refuse('unsupported-mode', 'This wallet transfers open or countersigned BNT assets only.')
  const amountRaw = deploy.fields.kind === 'item' ? String(args.amount ?? '1') : String(args.amount ?? '').trim()
  if (!/^\d+$/.test(amountRaw) || BigInt(amountRaw) <= 0n || BigInt(amountRaw) > BNT_MAX_AMOUNT) {
    refuse('bad-asset-args', 'amount is a whole number of units, at least 1.')
  }
  const amount = BigInt(amountRaw)
  if (deploy.fields.kind === 'item' && amount !== 1n) refuse('bad-asset-args', 'An item moves whole: amount is 1.')
  const basket = bntFilingOf(deploy.fields.kind, deploy.fields.mode)
  const chosen = pickRows(await heldRows(active, basket, assetId), amount)
  if (!chosen) refuse('insufficient', `This wallet can move less than ${amount} of that asset in at most ${MAX_INPUTS} outputs.`)
  return { assetId, recipient, deploy, amount, basket, chosen }
}

/** Refuse a transfer the wallet would refuse anyway, before anyone is asked to approve it. */
export async function preflightBntTransfer(args: TransferArgs): Promise<void> {
  await transferChecks(requireActive(), args)
}

export async function transferBntAsset(args: TransferArgs, opts: BntWalletOptions = {}): Promise<TransferBntResult> {
  return runExclusiveSpend(async () => {
    const startedAt = Date.now()
    const active = requireActive()
    const chart = createActor(bntMachine).start()
    chart.send({ type: 'TRANSFER' })
    try {
      const { assetId, recipient, deploy, amount, basket, chosen } = await transferChecks(active, args)
      const total = chosen.reduce((sum, r) => sum + r.amount, 0n)
      const self = selfOf(active)
      const prefix = freshDerivationString()
      const pay = await freshHolder(active, recipient, prefix, deploy.fields.mode)
      const toSelf = recipient === self
      // Build clause with proper types for countersign mode
      const transferClause: BntClause = deploy.fields.mode === 'countersign'
        ? {
            mode: 'countersign',
            holder: pay.holder,
            issuer: { m: deploy.fields.m, keys: deploy.fields.iss.map((identity) => bntIssuerKeyOf(identity, deploy.fields.mode)) },
            release: deploy.fields.rel ? { kind: 'hash', rel: deploy.fields.rel } : { kind: 'keys', k: deploy.fields.k!, keys: deploy.fields.relk! },
          }
        : { mode: 'open', holder: pay.holder }
      const outputs: PlannedOutput[] = [
        {
          lockingScript: bntHeldLock({ assetId, amount, clause: transferClause }).toHex(),
          satoshis: 1,
          outputDescription: 'BNT units',
          ...(toSelf
            ? { basket, tags: rowTags(assetId, deploy, 'held', amount), customInstructions: rowInstructions(assetId, deploy.fields, 'held', amount, pay.remittance) }
            : {}),
        },
      ]
      if (total > amount) {
        const change = await freshHolder(active, self, prefix, deploy.fields.mode)
        const changeClause: BntClause = deploy.fields.mode === 'countersign'
          ? {
              mode: 'countersign',
              holder: change.holder,
              issuer: { m: deploy.fields.m, keys: deploy.fields.iss.map((identity) => bntIssuerKeyOf(identity, deploy.fields.mode)) },
              release: deploy.fields.rel ? { kind: 'hash', rel: deploy.fields.rel } : { kind: 'keys', k: deploy.fields.k!, keys: deploy.fields.relk! },
            }
          : { mode: 'open', holder: change.holder }
        outputs.push({
          lockingScript: bntHeldLock({ assetId, amount: total - amount, clause: changeClause }).toHex(),
          satoshis: 1,
          outputDescription: 'BNT change',
          basket,
          tags: rowTags(assetId, deploy, 'held', total - amount),
          customInstructions: rowInstructions(assetId, deploy.fields, 'held', total - amount, change.remittance),
        })
      }
      for (const row of chosen.filter((r) => r.authority)) {
        if (row.read.form === 'mint' || row.read.form === 'deploy') continue
        outputs.push(...(await carryBack(active, { ...row, amount: 0n, read: { form: 'authority', assetId, clause: row.read.clause } }, deploy, prefix, row.issued)))
      }
      chart.send({ type: 'BUILT' })
      const label = deploy.fields.kind === 'item' ? deploy.fields.name ?? 'item' : bntAmountLabel(assetId, amount)
      const signArgs = {
        description: `Send ${label} (${deploy.fields.mode === 'countersign' ? 'IPT' : 'BNT'})`,
        labels: [LABEL, 'bnt-transfer', ...(opts.labels ?? [])],
        inputs: chosen.map((row) => ({ outpoint: row.outpoint, description: 'BNT units', signer: bntHolderSigner(active.identityKey, row.remittance, deploy.fields.mode), scope: BNT_HOLDER_SCOPE })),
        outputs,
        check: (tx: Transaction) => {
          const check = checkBntTx(tx, deploy)
          if (!check.ok) return `${check.reason}: ${check.detail}`
          if (tx.outputs[0]?.lockingScript?.toHex() !== outputs[0]!.lockingScript) return 'the payment is not output 0'
          return null
        },
      }
      let signed: SignedBnt
      let releaseBeacon: BeaconPackage | undefined
      if (deploy.fields.mode === 'countersign') {
        const iptAuth = resolveIptAuth(active, deploy, opts.iptAuth)
        if (!iptAuth) {
          refuse('invalid-build', 'A countersigned BNT source needs the acceptor\'s issuer signatures, which this wallet does not sign. Nothing was signed.')
        }
        signed = await signCountersignedBntAction(active, deploy, iptAuth, signArgs)
        if (iptAuth.kind === 'release' && deploy.fields.bcn) {
          const builtBeacon = buildBeaconPackage(deploy.fields.bcn, iptAuth.chain)
          if (builtBeacon.ok) releaseBeacon = builtBeacon.pkg
        }
      } else {
        signed = await signBntAction(active, signArgs)
      }
      chart.send({ type: 'SIGNED', txid: signed.txid })
      await commitSigned(signed, [assetId], false)
      chart.send({ type: 'BROADCASTED' })
      let delivered = toSelf
      if (!toSelf) {
        const entry: BntOutboxEntry = {
          recipient,
          assetId,
          txid: signed.txid,
          outputs: [{ vout: 0, derivationPrefix: pay.remittance.derivationPrefix, derivationSuffix: pay.remittance.derivationSuffix }],
          at: Date.now(),
          attempts: 0,
          nextAt: Date.now(),
          ...(releaseBeacon ? { beacon: releaseBeacon } : {}),
        }
        const state = readBntState()
        state.outbox[outboxId(recipient, signed.txid)] = entry
        writeBntState(state)
        delivered = await deliverEntry(active, entry)
      }
      chart.send({ type: delivered ? 'DELIVERED' : 'QUEUED' })
      const activityItem = bntActivityItem(active, assetId, deploy.fields, amount)
      recordAppActivity({ origin: WALLET_ACTIVITY_ORIGIN, kind: 'spent', sats: 0, method: deploy.fields.kind === 'item' ? 'send-collectable' : 'send-token', note: `Sent ${label}`, txid: signed.txid, item: activityItem })
      if (toSelf) {
        recordAppActivity({
          origin: WALLET_ACTIVITY_ORIGIN,
          kind: 'earned',
          sats: 0,
          method: deploy.fields.kind === 'item' ? 'receive-collectable' : 'receive-token',
          note: `Received ${label}`,
          txid: signed.txid,
          item: activityItem,
          from: self,
        })
      }
      scheduleHistoryBackupPush('bnt')
      log('transfer', startedAt)
      return { assetId, txid: signed.txid, amount: amount.toString(), recipient, delivered }
    } catch (err) {
      chart.send({ type: 'FAIL', error: errorText(err) })
      throw err
    } finally {
      chart.stop()
    }
  }, undefined, { promote: false })
}

export type ProposeIptTransferResult = {
  requestId: string
  assetId: string
  deploy: string
  ef: number[]
  inputs: string[]
  recipients: IptRecipient[]
}

/**
 * BRC-253 §§4–5: Build a holder-signed acceptor-funded IPT proposal and
 * BRC-69/72 recipient linkage for submission to the asset's acceptor.
 * Never broadcasts or marks local rows spent before an accepted reply.
 */
export async function proposeIptTransfer(args: TransferArgs & { verifier?: string }): Promise<ProposeIptTransferResult> {
  const active = requireActive()
  const { assetId, recipient, deploy, amount, chosen } = await transferChecks(active, args)
  if (deploy.fields.mode !== 'countersign') {
    refuse('unsupported-mode', 'proposeIptTransfer is for countersigned IPT assets only.')
  }
  const verifier = String(args.verifier ?? deploy.fields.iss[0] ?? '').trim().toLowerCase()
  if (!KEY_RE.test(verifier)) {
    refuse('bad-asset-args', 'verifier must be a compressed acceptor identity key.')
  }
  const total = chosen.reduce((sum, r) => sum + r.amount, 0n)
  const self = selfOf(active)
  const prefix = freshDerivationString()
  const pay = await freshHolder(active, recipient, prefix, 'countersign')
  const outputs: Array<{ holder: string; amount: bigint }> = [{ holder: pay.holder, amount }]
  const disclosures = [
    { vout: 0, identityKey: recipient, derivationPrefix: pay.remittance.derivationPrefix, derivationSuffix: pay.remittance.derivationSuffix },
  ]
  if (total > amount) {
    const change = await freshHolder(active, self, prefix, 'countersign')
    outputs.push({ holder: change.holder, amount: total - amount })
    disclosures.push({
      vout: 1,
      identityKey: self,
      derivationPrefix: change.remittance.derivationPrefix,
      derivationSuffix: change.remittance.derivationSuffix,
    })
  }
  const inputs: Array<{ tx: Transaction; vout: number }> = []
  for (const row of chosen) {
    const tx = await linkedTx(active, row.txid)
    if (!tx) refuse('not-held', `Source transaction ${row.txid} is not available locally.`)
    inputs.push({ tx, vout: row.vout })
  }
  const proposal = await buildIptProposal({
    deploy,
    inputs,
    outputs,
    signHolder: (tx, vin, scope) =>
      signInputWithWallet(active.wallet, tx, vin, bntHolderSigner(active.identityKey, chosen[vin]!.remittance, 'countersign'), scope),
  })
  const recipients = await revealIptRecipients(active.wallet, verifier, disclosures)
  return {
    requestId: proposal.requestId,
    assetId,
    deploy: `${deploy.txid}_${deploy.vout}`,
    ef: proposal.ef,
    inputs: proposal.inputs,
    recipients,
  }
}

export type BurnBntResult = { assetId: string; txid: string; amount: string }

/** BIP-341's NUMS point: its x is SHA-256 of the generator, so nobody knows its private key. */
export const BNT_BURN_HOLDER = '0250929b74c1a04954b78b4b6035e97a5e078a5a0f28ec96d547bfee9ace803ac0'

/** Every refusal a holder's burn can give; it writes nothing. */
async function burnChecks(active: ActiveWallet, args: { assetId?: unknown; amount?: unknown }) {
  const assetId = String(args.assetId ?? '').trim().toLowerCase()
  if (!isBntAssetId(assetId)) refuse('bad-asset-args', 'assetId is a 40-hex BNT asset id.')
  const deploy = await deployOf(active, assetId)
  if (!deploy) refuse('not-held', 'This wallet does not know that asset.')
  if (deploy.fields.bk) refuse('custodial', 'A backed token is redeemed by sending it back to its issuer; burning it would destroy the claim.')
  const amountRaw = deploy.fields.kind === 'item' ? String(args.amount ?? '1') : String(args.amount ?? '').trim()
  if (!/^\d+$/.test(amountRaw) || BigInt(amountRaw) <= 0n || BigInt(amountRaw) > BNT_MAX_AMOUNT) {
    refuse('bad-asset-args', 'amount is a whole number of units, at least 1.')
  }
  const amount = BigInt(amountRaw)
  if (deploy.fields.kind === 'item' && amount !== 1n) refuse('bad-asset-args', 'An item burns whole: amount is 1.')
  return { assetId, amount }
}

/** Refuse a burn the wallet would refuse anyway, before anyone is asked to approve it. */
export async function preflightBntBurn(args: { assetId?: unknown; amount?: unknown }): Promise<void> {
  await burnChecks(requireActive(), args)
}

/** A holder burns units or an item: they go to `BNT_BURN_HOLDER` and never move again. */
export async function burnBntAsset(args: { assetId?: unknown; amount?: unknown }): Promise<BurnBntResult> {
  const { assetId, amount } = await burnChecks(requireActive(), args)
  return burnBntUnits({ assetId, amount, holder: BNT_BURN_HOLDER, memo: 'bnt burn' })
}

/**
 * Lock units of a token this wallet holds to `holder`, a key nobody can sign
 * for, so they can never move again (conservation forbids destroying units).
 * Wallet-internal. `memo` rides an OP_RETURN output so the burn names what
 * it paid for.
 */
export async function burnBntUnits(
  args: { assetId: string; amount: bigint; holder: string; memo: string },
  opts: BntWalletOptions = {},
): Promise<BurnBntResult> {
  return runExclusiveSpend(async () => {
    const startedAt = Date.now()
    const active = requireActive()
    const chart = createActor(bntMachine).start()
    chart.send({ type: 'BURN' })
    try {
      const assetId = args.assetId.trim().toLowerCase()
      if (!isBntAssetId(assetId)) refuse('bad-asset-args', 'assetId is a 40-hex BNT asset id.')
      if (!KEY_RE.test(args.holder)) refuse('bad-asset-args', 'The burn holder is a compressed public key.')
      if (args.amount <= 0n || args.amount > BNT_MAX_AMOUNT) refuse('bad-asset-args', 'amount is a whole number of units, at least 1.')
      const deploy = await deployOf(active, assetId)
      if (!deploy) refuse('not-held', 'This wallet does not know that asset.')
      if (deploy.fields.mode !== 'open' && deploy.fields.mode !== 'countersign') refuse('unsupported-mode', 'This wallet burns open or countersigned BNT assets only.')
      if (deploy.fields.kind === 'item' && args.amount !== 1n) refuse('bad-asset-args', 'An item burns whole: amount is 1.')
      const basket = bntFilingOf(deploy.fields.kind, deploy.fields.mode)
      const rows = await heldRows(active, basket, assetId)
      const chosen = pickRows(rows, args.amount)
      if (!chosen) refuse('insufficient', `This wallet holds less than ${args.amount} of that asset in at most ${MAX_INPUTS} outputs.`)
      const total = chosen.reduce((sum, r) => sum + r.amount, 0n)
      const prefix = freshDerivationString()
      const memo = Utils.toArray(args.memo, 'utf8')
      if (memo.length === 0 || memo.length > 75) refuse('bad-asset-args', 'The burn memo is 1 to 75 bytes.')
      // Build clause with proper types for countersign mode
      const burnClause: BntClause = deploy.fields.mode === 'countersign'
        ? {
            mode: 'countersign',
            holder: args.holder,
            issuer: { m: deploy.fields.m, keys: deploy.fields.iss.map((identity) => bntIssuerKeyOf(identity, deploy.fields.mode)) },
            release: deploy.fields.rel ? { kind: 'hash', rel: deploy.fields.rel } : { kind: 'keys', k: deploy.fields.k!, keys: deploy.fields.relk! },
          }
        : { mode: 'open', holder: args.holder }
      const outputs: PlannedOutput[] = [
        {
          lockingScript: bntHeldLock({ assetId, amount: args.amount, clause: burnClause }).toHex(),
          satoshis: 1,
          outputDescription: 'BNT burned units',
        },
        { lockingScript: `006a${Utils.toHex([memo.length])}${Utils.toHex(memo)}`, satoshis: 0, outputDescription: 'BNT burn memo' },
      ]
      if (total > args.amount) {
        const change = await freshHolder(active, selfOf(active), prefix, deploy.fields.mode)
        const changeClause: BntClause = deploy.fields.mode === 'countersign'
          ? {
              mode: 'countersign',
              holder: change.holder,
              issuer: { m: deploy.fields.m, keys: deploy.fields.iss.map((identity) => bntIssuerKeyOf(identity, deploy.fields.mode)) },
              release: deploy.fields.rel ? { kind: 'hash', rel: deploy.fields.rel } : { kind: 'keys', k: deploy.fields.k!, keys: deploy.fields.relk! },
            }
          : { mode: 'open', holder: change.holder }
        outputs.push({
          lockingScript: bntHeldLock({ assetId, amount: total - args.amount, clause: changeClause }).toHex(),
          satoshis: 1,
          outputDescription: 'BNT change',
          basket,
          tags: rowTags(assetId, deploy, 'held', total - args.amount),
          customInstructions: rowInstructions(assetId, deploy.fields, 'held', total - args.amount, change.remittance),
        })
      }
      chart.send({ type: 'BUILT' })
      const label = bntAmountLabel(assetId, args.amount)
      const signArgs = {
        description: `Burn ${label} (${deploy.fields.mode === 'countersign' ? 'IPT' : 'BNT'})`,
        labels: [LABEL, 'bnt-burn', ...(opts.labels ?? [])],
        inputs: chosen.map((row) => ({ outpoint: row.outpoint, description: 'BNT units', signer: bntHolderSigner(active.identityKey, row.remittance, deploy.fields.mode), scope: BNT_HOLDER_SCOPE })),
        outputs,
        check: (tx: Transaction) => {
          const check = checkBntTx(tx, deploy)
          if (!check.ok) return `${check.reason}: ${check.detail}`
          if (tx.outputs[0]?.lockingScript?.toHex() !== outputs[0]!.lockingScript) return 'the burn is not output 0'
          return null
        },
      }
      let signed: SignedBnt
      if (deploy.fields.mode === 'countersign') {
        const iptAuth = resolveIptAuth(active, deploy, opts.iptAuth)
        if (!iptAuth) {
          refuse('invalid-build', 'A countersigned BNT source needs the acceptor\'s issuer signatures, which this wallet does not sign. Nothing was signed.')
        }
        signed = await signCountersignedBntAction(active, deploy, iptAuth, signArgs)
      } else {
        signed = await signBntAction(active, signArgs)
      }
      chart.send({ type: 'SIGNED', txid: signed.txid })
      await commitSigned(signed, [assetId], true)
      chart.send({ type: 'BROADCASTED' })
      chart.send({ type: 'DELIVERED' })
      recordAppActivity({ origin: WALLET_ACTIVITY_ORIGIN, kind: 'spent', sats: 0, method: 'burn-token', note: `Burned ${label}`, txid: signed.txid, item: bntActivityItem(active, assetId, deploy.fields, args.amount) })
      scheduleHistoryBackupPush('bnt')
      log('burn', startedAt)
      return { assetId, txid: signed.txid, amount: args.amount.toString() }
    } catch (err) {
      chart.send({ type: 'FAIL', error: errorText(err) })
      throw err
    } finally {
      chart.stop()
    }
  }, undefined, { promote: false })
}

// ── Delivery ───────────────────────────────────────────────────────────────

async function packageFor(
  active: ActiveWallet,
  subject: Transaction,
  deploy: BntDeploy,
  holds: ReadonlySet<string>,
  budget: number,
): Promise<{ pkg: BntPackage; shipped: string[] } | null> {
  const ancestry = await bntAncestry(subject, deploy, (txid) => linkedTx(active, txid), (txid) => holds.has(txid))
  if (!ancestry.ok) {
    console.warn(`[bnt] package ancestry ${ancestry.txid} — ${ancestry.detail}`)
    return null
  }
  const deployTx = holds.has(deploy.txid) ? null : await linkedTx(active, deploy.txid)
  const backing = deploy.fields.bk ? await backingFor([subject, ...ancestry.txs], [deploy.txid]) : new Map<string, BntBackingProof>()
  const { pkg } = buildBntPackage(subject, ancestry.txs, deployTx ? [deployTx] : [], budget, backing)
  const shipped = [pkg.subject, ...ancestry.txs.map(idOf).slice(0, pkg.txs.length - 1), ...(pkg.deploys.length ? [deploy.txid] : [])]
  return { pkg, shipped }
}

/** Send one outbox entry; true once the box took it. Failure reschedules, never voids the transfer. */
async function deliverEntry(active: ActiveWallet, entry: BntOutboxEntry): Promise<boolean> {
  const id = outboxId(entry.recipient, entry.txid)
  try {
    const subject = await linkedTx(active, entry.txid)
    const deploy = await deployOf(active, entry.assetId)
    if (!subject || !deploy) throw new Error('the transfer or its deploy is not available here')
    const beefBytes = await atomicBeefFor(active, subject).catch(() => [] as number[])
    const beef = beefBytes.length ? Utils.toBase64(beefBytes) : ''
    const withBeef = beef.length > 0 && beef.length <= BNT_PACKAGE_BUDGET / 2
    const holds = peerHolds(readBntState(), entry.recipient, entry.assetId)
    const built = await packageFor(active, subject, deploy, holds, BNT_PACKAGE_BUDGET - (withBeef ? beef.length : 0))
    if (!built) throw new Error('the package could not be built')
    const wire: Wire = {
      v: 1,
      t: 'transfer',
      asset: entry.assetId,
      deploy: `${deploy.txid}_${deploy.vout}`,
      senderIdentityKey: selfOf(active),
      outputs: entry.outputs,
      proof: built.pkg,
      ...(withBeef ? { beef } : {}),
      ...(entry.beacon ? { beacon: entry.beacon } : {}),
    }
    const { sendSealedToPeerBox } = await import('../messageTransport')
    await sendSealedToPeerBox(active.rootKeyHex, entry.recipient, BNT_BOX, JSON.stringify(wire))
    const state = readBntState()
    delete state.outbox[id]
    notePeerHolds(state, entry.recipient, entry.assetId, built.shipped)
    writeBntState(state)
    return true
  } catch (err) {
    const message = errorText(err)
    console.warn(`[bnt] delivery to ${entry.recipient.slice(0, 12)}… queued — ${message}`)
    const state = readBntState()
    const current = state.outbox[id]
    if (current) {
      const attempts = current.attempts + 1
      state.outbox[id] = {
        ...current,
        attempts,
        lastError: message.slice(0, 200),
        nextAt: Date.now() + RETRY_STEPS_MS[Math.min(attempts - 1, RETRY_STEPS_MS.length - 1)]!,
      }
      writeBntState(state)
    }
    return false
  }
}

async function flushOutbox(active: ActiveWallet): Promise<void> {
  const now = Date.now()
  for (const entry of Object.values(readBntState().outbox)) {
    if (entry.nextAt <= now) await deliverEntry(active, entry)
  }
}

// ── Receive ────────────────────────────────────────────────────────────────

function parseWire(plaintext: string | null): Wire | null {
  if (!plaintext) return null
  try {
    const msg = JSON.parse(plaintext) as Wire
    return msg && msg.v === 1 && typeof msg.t === 'string' && isBntAssetId(msg.asset) ? msg : null
  } catch {
    return null
  }
}

function deliveryOutputs(value: unknown): BntDeliveryOutput[] | null {
  if (!Array.isArray(value) || value.length === 0 || value.length > MAX_DELIVERY_OUTPUTS) return null
  const seen = new Set<number>()
  const out: BntDeliveryOutput[] = []
  for (const raw of value) {
    const o = raw as Partial<BntDeliveryOutput>
    if (!Number.isInteger(o.vout) || o.vout! < 0 || seen.has(o.vout!)) return null
    if (typeof o.derivationPrefix !== 'string' || typeof o.derivationSuffix !== 'string') return null
    seen.add(o.vout!)
    out.push({ vout: o.vout!, derivationPrefix: o.derivationPrefix, derivationSuffix: o.derivationSuffix })
  }
  return out
}

const needAskedAt = new Map<string, number>()
const needOpenAt = new Map<string, number>()
const needServedAt = new Map<string, number>()

async function askFor(active: ActiveWallet, peer: string, wire: Extract<Wire, { t: 'transfer' }>, txid: string): Promise<void> {
  const key = `${peer}:${txid}`
  if (Date.now() - (needAskedAt.get(key) ?? 0) < NEED_RESEND_MS) return
  needAskedAt.set(key, Date.now())
  needOpenAt.set(wire.asset, Date.now())
  const { sendSealedToPeerBox } = await import('../messageTransport')
  const need: Wire = { v: 1, t: 'need', asset: wire.asset, deploy: wire.deploy, txid }
  await sendSealedToPeerBox(active.rootKeyHex, peer, BNT_BOX, JSON.stringify(need)).catch(() => {})
}

/**
 * File the outputs of a delivered transfer that pay this wallet (§8): the
 * sender must be the box sender, each named output must read as this asset
 * locked to the holder key its remittance derives, and the walk must reach
 * the deploy. A deploy is never credited by a transfer; a countersigned
 * asset files in `iptft` / `iptnft` once its walk (with any beacon release
 * package, BRC-253 §9) checks.
 */
async function chainTrackerFor(active: ActiveWallet): Promise<ChainTracker | undefined> {
  const services = (active as ActiveWallet & { services?: { getChainTracker?: () => Promise<ChainTracker> } }).services
  if (typeof services?.getChainTracker !== 'function') return undefined
  try {
    return await services.getChainTracker()
  } catch {
    return undefined
  }
}

export type BeaconDiscoverySource = { txOf: TxSource; spenderOf: SpenderSource }

async function ingestTransfer(
  active: ActiveWallet,
  sender: string,
  wire: Extract<Wire, { t: 'transfer' }>,
  tracker?: ChainTracker,
  discoverBeacon?: BeaconDiscoverySource,
): Promise<'filed' | 'invalid' | 'retry'> {
  const startedAt = Date.now()
  const from = sender.trim().toLowerCase()
  if (!KEY_RE.test(from) || String(wire.senderIdentityKey ?? '').toLowerCase() !== from) return 'invalid'
  const outputs = deliveryOutputs(wire.outputs)
  const pkg = readBntPackage(wire.proof)
  const at = parseOutpoint(wire.deploy)
  if (!outputs || !pkg || !at || bntAssetId(at.txid, at.vout) !== wire.asset) return 'invalid'
  const subject = pkg.subject
  const txid = idOf(subject)
  if (txid === at.txid) return 'invalid'
  const mine: Array<{ vout: number; read: Extract<BntOutput, { form: 'held' | 'authority' }>; remittance: BntRemittance }> = []
  for (const o of outputs) {
    const remittance = readBntRemittance({ ...o, senderIdentityKey: from })
    const script = subject.outputs[o.vout]?.lockingScript
    const read = script ? readBnt(script) : null
    if (!remittance || !read || read.form === 'deploy' || read.form === 'mint' || read.assetId !== wire.asset) {
      return 'invalid'
    }
    if (!(await holdsUnder(active, remittance, read.clause.holder, read.clause.mode))) return 'invalid'
    mine.push({ vout: o.vout, read, remittance })
  }
  const deploy = await deployOf(active, wire.asset, at, pkg.deploys.get(at.txid))
  if (!deploy) {
    if ((await getBntDeployRecord(wire.asset)) && !deployCache.has(wire.asset)) return 'invalid'
    await askFor(active, from, wire, at.txid)
    return 'retry'
  }
  if (mine.some((m) => m.read.clause.mode !== deploy.fields.mode)) return 'invalid'
  const beaconPkg = wire.beacon !== undefined ? readBeaconPackage(wire.beacon) : null
  if (wire.beacon !== undefined && !beaconPkg) return 'invalid'
  const basket = bntFilingOf(deploy.fields.kind, deploy.fields.mode)
  const filed = await active.wallet.listOutputs({ basket, includeTags: true, limit: 10_000 })
  if ((filed.outputs ?? []).some((o) => o.outpoint.replace('_', '.').startsWith(`${txid}.`))) return 'filed'
  for (const tx of [...pkg.txs.values(), ...pkg.deploys.values()]) await putBntTx(tx).catch(() => {})
  let wireBeef: Beef | null = null
  if (wire.beef) {
    try { wireBeef = Beef.fromBinary(Utils.toArray(wire.beef, 'base64')) } catch { wireBeef = null }
  }
  let beaconChain = beaconPkg?.chain
  const runWalk = (chain?: readonly Transaction[]) =>
    walkBnt(
      txid,
      deploy,
      async (id) => {
        const tx = pkg.txs.get(id) ?? (await linkedTx(active, id))
        if (tx && !tx.merklePath) {
          const btx = wireBeef?.findTxid(id)
          const fromBeef = btx?.tx?.merklePath ?? (btx?.bumpIndex !== undefined ? wireBeef?.bumps[btx.bumpIndex] : undefined)
          if (fromBeef) {
            tx.merklePath = fromBeef
          } else if (pkg.txs.has(id)) {
            const local = await linkedTx(active, id).catch(() => null)
            if (local?.merklePath) tx.merklePath = local.merklePath
          }
        }
        await isBntValidated(id, wire.asset)
        return tx
      },
      (id) => isBntValidatedSync(id, wire.asset),
      backingSource(pkg.backing),
      deploy.fields.mode === 'countersign' && tracker ? { chain, tracker } : undefined,
    )
  let walk = await runWalk(beaconChain)
  if (!walk.ok && walk.reason === 'missing' && deploy.fields.mode === 'countersign' && tracker && !beaconChain && discoverBeacon) {
    const found = await discoverBeaconChain(deploy, discoverBeacon.txOf, discoverBeacon.spenderOf)
    if (found.ok) {
      beaconChain = found.chain
      walk = await runWalk(beaconChain)
    } else if (!found.unavailable) {
      return 'invalid'
    }
  }
  if (!walk.ok) {
    console.warn(`[bnt] transfer ${txid.slice(0, 12)}… ${walk.reason} at ${walk.txid.slice(0, 12)}… — ${walk.detail}`)
    if (walk.reason === 'invalid') return 'invalid'
    await askFor(active, from, wire, walk.txid)
    return 'retry'
  }
  let atomic = wire.beef ? atomicBeefForSubject(Utils.toArray(wire.beef, 'base64'), txid) : undefined
  atomic ??= await atomicBeefFor(active, subject).catch(() => undefined)
  if (!atomic?.length) return 'retry'
  try {
    rememberBeefTree(atomic, txid)
    const { withRestoredInternalizeStatus } = await import('../peerIngestHelpers')
    await withRestoredInternalizeStatus(txid, () =>
      active.wallet.internalizeAction({
        tx: atomic!,
        description: `Receive ${deploy.fields.sym ?? deploy.fields.name ?? 'asset'} (BNT)`.slice(0, 50),
        labels: [LABEL],
        outputs: mine.map((m) => {
          const form = m.read.form
          const amount = form === 'held' ? m.read.amount : 0n
          return {
            outputIndex: m.vout,
            protocol: 'basket insertion' as const,
            insertionRemittance: {
              basket,
              tags: rowTags(wire.asset, deploy, form, amount),
              customInstructions: rowInstructions(wire.asset, deploy.fields, form, amount, m.remittance),
            },
          }
        }),
      }),
    )
  } catch (err) {
    console.warn('[bnt] transfer filing deferred', errorText(err))
    return 'retry'
  }
  await markBntValidated(walk.validated, wire.asset)
  await keepBacked(walk.backed)
  const state = readBntState()
  notePeerHolds(state, from, wire.asset, [txid])
  writeBntState(state)
  const amount = mine.reduce((sum, m) => sum + (m.read.form === 'held' ? m.read.amount : 0n), 0n)
  recordAppActivity({
    origin: WALLET_ACTIVITY_ORIGIN,
    kind: 'earned',
    sats: 0,
    method: deploy.fields.kind === 'item' ? 'receive-collectable' : 'receive-token',
    note: `Received ${deploy.fields.kind === 'item' ? deploy.fields.name ?? 'item' : bntAmountLabel(wire.asset, amount)}`,
    txid,
    item: bntActivityItem(active, wire.asset, deploy.fields, amount),
    from,
  })
  scheduleHistoryBackupPush('bnt')
  log('receive', startedAt)
  return 'filed'
}

/** Answer a peer's `need` with the history behind `txid`, once per peer and txid per resend window. */
async function answerNeed(active: ActiveWallet, sender: string, wire: Extract<Wire, { t: 'need' }>): Promise<void> {
  if (!TXID_RE.test(String(wire.txid))) return
  const key = `${sender}:${wire.txid}`
  if (Date.now() - (needServedAt.get(key) ?? 0) < NEED_RESEND_MS) return
  needServedAt.set(key, Date.now())
  const at = parseOutpoint(wire.deploy)
  const deploy = at ? await deployOf(active, wire.asset, at) : null
  if (!deploy) return
  const subject = wire.txid === deploy.txid ? null : await getBntTx(wire.txid)
  const built = subject ? await packageFor(active, subject, deploy, new Set(), BNT_PACKAGE_BUDGET) : null
  const deployTx = built ? null : await linkedTx(active, deploy.txid)
  const deployBacking = deployTx && deploy.fields.bk ? await backingFor([], [deploy.txid]) : undefined
  const pkg = built?.pkg ?? (deployTx ? buildBntPackage(deployTx, [], [], BNT_PACKAGE_BUDGET, deployBacking).pkg : null)
  if (!pkg) return
  const { sendSealedToPeerBox } = await import('../messageTransport')
  const reply: Wire = { v: 1, t: 'history', asset: wire.asset, proof: pkg }
  await sendSealedToPeerBox(active.rootKeyHex, sender, BNT_BOX, JSON.stringify(reply)).catch(() => {})
}

/** Keep the transactions of a `history` reply this wallet asked for; validity is decided by the next walk. */
async function takeHistory(wire: Extract<Wire, { t: 'history' }>): Promise<void> {
  if (Date.now() - (needOpenAt.get(wire.asset) ?? 0) > NEED_OPEN_MS) return
  const pkg = readBntPackage(wire.proof)
  if (!pkg) return
  for (const tx of [...pkg.txs.values(), ...pkg.deploys.values()]) await putBntTx(tx).catch(() => {})
  for (const [txid, proof] of pkg.backing) suppliedBacking.set(txid, proof)
}

let boxPolledAt = 0
let serving = false

/**
 * Serve box `bnt`: file delivered transfers, answer `need`, keep requested
 * history, and retry the outbox. A transfer is acknowledged only once filed
 * or proven invalid.
 */
export async function serveBntBox(opts?: { force?: boolean; tracker?: ChainTracker; discoverBeacon?: BeaconDiscoverySource }): Promise<void> {
  const active = currentActive()
  if (!active || serving) return
  if (activeAccountSpendRefusal(active)) return
  const busy = Object.keys(readBntState().outbox).length > 0 || needOpenAt.size > 0
  const now = Date.now()
  if (!opts?.force && now - boxPolledAt < (busy ? BOX_ACTIVE_POLL_MS : BOX_IDLE_POLL_MS)) return
  boxPolledAt = now
  serving = true
  try {
    const tracker = opts?.tracker ?? (await chainTrackerFor(active))
    const { listSealedOwnBox, acknowledgeOwnBox } = await import('../messageTransport')
    const messages = await listSealedOwnBox(active.rootKeyHex, BNT_BOX)
    const acks: string[] = []
    for (const m of messages ?? []) {
      const wire = parseWire(m.plaintext)
      if (!wire) {
        if (m.messageId) acks.push(m.messageId)
        continue
      }
      try {
        if (wire.t === 'transfer') {
          const fate = await runExclusiveSpend(() => ingestTransfer(active, m.sender, wire, tracker, opts?.discoverBeacon), undefined, { promote: false })
          if (fate !== 'retry') acks.push(m.messageId)
        } else if (wire.t === 'need') {
          await answerNeed(active, m.sender.toLowerCase(), wire)
          acks.push(m.messageId)
        } else if (wire.t === 'history') {
          await takeHistory(wire)
          acks.push(m.messageId)
        } else {
          acks.push(m.messageId)
        }
      } catch (err) {
        console.warn(`[bnt] box ${wire.t} failed`, errorText(err))
      }
    }
    if (acks.length) await acknowledgeOwnBox(active.rootKeyHex, BNT_BOX, acks).catch(() => {})
    for (const [asset, at] of needOpenAt) if (Date.now() - at > NEED_OPEN_MS) needOpenAt.delete(asset)
    for (const sent of [needAskedAt, needServedAt]) {
      for (const [key, at] of sent) if (Date.now() - at >= NEED_RESEND_MS) sent.delete(key)
    }
    await flushOutbox(active).catch((err) => {
      console.warn('[bnt] outbox deferred', errorText(err))
    })
  } finally {
    serving = false
  }
}

/** Every deploy output a transaction carries, for callers that only hold its body. */
export function bntDeploysOf(tx: Transaction): BntDeploy[] {
  return readBntDeploys(tx)
}

/** File a BNT or IPT transfer delivery into the active wallet (BRC-255 §8 / BRC-253 §11). */
export async function ingestBntTransfer(
  sender: string,
  wire: Extract<Wire, { t: 'transfer' }>,
  tracker?: ChainTracker,
  discoverBeacon?: BeaconDiscoverySource,
): Promise<'filed' | 'invalid' | 'retry'> {
  const active = requireActive()
  return ingestTransfer(active, sender, wire, tracker ?? (await chainTrackerFor(active)), discoverBeacon)
}
