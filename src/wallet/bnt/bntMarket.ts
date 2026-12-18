import {
  Hash,
  LockingScript,
  P2PKH,
  PublicKey,
  Transaction,
  TransactionSignature,
  UnlockingScript,
  Utils,
  type ChainTracker,
} from '@bsv/sdk'
import {
  encodeMarketOfferWithSignature,
  marketOfferSignedPayload,
  parseMarketOffer,
  type MarketOfferFields,
} from '../marketOverlayProtocol'
import {
  isTokenMarketFiling,
  MARKET_SETTLEMENT_VERSION,
  marketSettlementShape,
  unlocksBindSellerPayment,
  type MarketSettlementUnlocksV2,
  type MarketTokenFiling,
} from '../marketSettlementLayout'
import { unlockSighashByte } from '../offerSeal'
import { SELLER_SIGHASH, SELLER_SIGHASH_BYTE } from '../offerTerms'
import { cloneTxForSigning, inputScriptValid, sighashPreimage } from '../txInputs'
import {
  assembleIptCosignatures,
  cosignIptInputs,
  validateIptSenderFundedProposal,
} from './iptProposal'
import type { IptRecipient } from './iptRecipients'
import { readBntPackage, type BntPackage } from './proof'
import {
  BNT_HOLDER_SCOPE,
  BNT_ISSUER_SCOPE,
  BNT_SALE_SCOPE,
  bntHeldLock,
  bntKeyReleaseUnlock,
  bntOpenUnlock,
  bntReleaseUnlock,
  isBntAssetId,
  readBnt,
  sameRules,
  type BntClause,
} from './script'
import { checkIptRelease } from './release'
import { checkBntTx, walkBnt, type BntDeploy } from './validity'

/**
 * BRC-254: Compact BNT (`bntft`/`bntnft`) and IPT (`iptft`/`iptnft`) market
 * listings, settlements, buyback, cancellations, and direct offers/swaps.
 */

export type BntListingProof = {
  v: 255
  assetId: string
  kind: 'token' | 'item'
  amt: string
  package: BntPackage
}

export type IptListingProof = {
  v: 253
  assetId: string
  kind: 'token' | 'item'
  amt: string
}

export type TokenListingProof = BntListingProof | IptListingProof

export type DirectOfferGive = {
  filing: MarketTokenFiling
  assetId: string
  amount: string
  dec?: number
  sym?: string
  icon?: string
  lockingScript: string
}

export type DirectOfferWant =
  | { kind: 'sats'; sats: number }
  | {
      kind: 'asset'
      filing: MarketTokenFiling
      assetId: string
      amount: string
      lockingScript: string
      sym?: string
      dec?: number
    }

export type DirectTokenOffer = {
  protocol: 'handcash-direct-offer'
  v: 1
  offerId: string
  seller: string
  payTo: string
  give: DirectOfferGive
  want: DirectOfferWant
  /** Required by BRC-254 §10 rule 3 when `want` is an IPT asset. */
  wantLinkage?: IptRecipient[]
  sellerUnlockingScript: string
  proof: TokenListingProof
  beefB64?: string
  createdAt: number
}

const KEY_RE = /^0[23][0-9a-f]{64}$/
const OUTPOINT_RE = /^[0-9a-f]{64}\.(0|[1-9][0-9]*)$/

function canonicalJson(value: unknown): string {
  if (value === null || typeof value !== 'object') return JSON.stringify(value)
  if (Array.isArray(value)) return `[${value.map(canonicalJson).join(',')}]`
  const keys = Object.keys(value as Record<string, unknown>)
    .filter((k) => (value as Record<string, unknown>)[k] !== undefined)
    .sort()
  return `{${keys.map((k) => `${JSON.stringify(k)}:${canonicalJson((value as Record<string, unknown>)[k])}`).join(',')}}`
}

/** BRC-254 §4: canonical SHA-256 and UTF-8 byte size of a listing proof. */
export function hashTokenListingProof(proof: TokenListingProof): { hash: string; size: number } {
  const bytes = Utils.toArray(canonicalJson(proof), 'utf8')
  return { hash: Utils.toHex(Hash.sha256(bytes)), size: bytes.length }
}

export function tokenFilingFor(deploy: BntDeploy): MarketTokenFiling {
  if (deploy.fields.mode === 'open') return deploy.fields.kind === 'item' ? 'bntnft' : 'bntft'
  return deploy.fields.kind === 'item' ? 'iptnft' : 'iptft'
}

export function calculateTokenMarketAmounts(grossPriceSats: number, feeBasisPoints: number): {
  priceSats: number
  feeSats: number
  sellerSats: number
} {
  if (!Number.isSafeInteger(grossPriceSats) || grossPriceSats < 20) {
    throw new Error('Listing price must be at least 20 satoshis')
  }
  if (!Number.isSafeInteger(feeBasisPoints) || feeBasisPoints < 0 || feeBasisPoints > 10_000) {
    throw new Error('Invalid market fee basis points')
  }
  const feeSats = Math.floor((grossPriceSats * feeBasisPoints) / 10_000)
  // BRC-254 §5: 1-sat offer deposit returns to the seller.
  const sellerSats = grossPriceSats - feeSats + 1
  return { priceSats: grossPriceSats, feeSats, sellerSats }
}

/**
 * Build a BRC-254 `token-v2` listing transaction and its bound `0xC3` settlement unlocks.
 * Output 0 is the exact listed lot (1 sat), output 1 is the BRC-48 v2 offer token (1 sat),
 * and any token/satoshi change follows from output 2.
 */
export async function buildTokenMarketListing(args: {
  deploy: BntDeploy
  listedLotTx: Transaction
  listedLotVout: number
  listedHolderKey: string
  sellerIdentityKey: string
  listingKey: string
  payTo: string
  grossPriceSats: number
  feeIdentityKey: string
  feePayTo: string
  feeBasisPoints: number
  expiresAt: number | null
  nonce: string
  messagebox: string
  listingProof: TokenListingProof
  signOfferToken: (payload: number[]) => Promise<number[]>
  signLotSale: (tx: Transaction, vin: number, scope: number) => Promise<number[]>
  signOfferSale: (tx: Transaction, vin: number, scope: number) => Promise<number[]>
  signListingInputs: (tx: Transaction) => Promise<void>
  feeInput?: { tx: Transaction; vout: number }
  tokenChange?: { holder: string; amount: bigint }
  satChange?: { lockingScript: string; satoshis: number }
}): Promise<{
  filing: MarketTokenFiling
  listingTx: Transaction
  offerFields: MarketOfferFields
  settlementUnlocks: MarketSettlementUnlocksV2
}> {
  const filing = tokenFilingFor(args.deploy)
  const amounts = calculateTokenMarketAmounts(args.grossPriceSats, args.feeBasisPoints)
  const { hash: provenanceHash, size: provenanceSize } = hashTokenListingProof(args.listingProof)
  const lotSource = args.listedLotTx.outputs[args.listedLotVout]
  const lotParsed = lotSource ? readBnt(lotSource.lockingScript) : null
  if (!lotSource || lotSource.satoshis !== 1 || !lotParsed || lotParsed.form !== 'held' ||
      lotParsed.assetId !== args.deploy.assetId || !sameRules(lotParsed.clause, args.deploy.rules)) {
    throw new Error('Invalid token lot source for market listing')
  }
  const listedAmt = BigInt(args.listingProof.amt)
  if (listedAmt <= 0n || (args.deploy.fields.kind === 'item' && listedAmt !== 1n)) {
    throw new Error('Invalid listed token amount')
  }
  const changeAmt = args.tokenChange?.amount ?? 0n
  if (listedAmt + changeAmt !== lotParsed.amount) {
    throw new Error('Listing transaction must conserve token units')
  }

  const offerFields: MarketOfferFields = {
    magic: '1SAT-MARKET',
    version: 2,
    itemVout: 0,
    sellerIdentityKey: args.sellerIdentityKey,
    listingKey: args.listingKey,
    payTo: args.payTo,
    grossPriceSats: args.grossPriceSats,
    feeIdentityKey: args.feeIdentityKey,
    feePayTo: args.feePayTo,
    feeBasisPoints: args.feeBasisPoints,
    exactFeeSats: amounts.feeSats,
    provenanceHash,
    provenanceSize,
    provenanceVersion: 2,
    expiresAt: args.expiresAt,
    nonce: args.nonce,
    depositSats: 1,
    messagebox: args.messagebox,
  }
  const offerSig = await args.signOfferToken(marketOfferSignedPayload(offerFields))
  const offerLockHex = encodeMarketOfferWithSignature(offerFields, offerSig)

  const lotClause: BntClause = { ...args.deploy.rules, holder: args.listedHolderKey }
  const listingTx = new Transaction()
  listingTx.addInput({
    sourceTransaction: args.listedLotTx,
    sourceOutputIndex: args.listedLotVout,
    unlockingScript: new UnlockingScript(),
    sequence: 0xffffffff,
  })
  if (args.feeInput) {
    listingTx.addInput({
      sourceTransaction: args.feeInput.tx,
      sourceOutputIndex: args.feeInput.vout,
      unlockingScript: new UnlockingScript(),
      sequence: 0xffffffff,
    })
  }
  listingTx.addOutput({
    satoshis: 1,
    lockingScript: bntHeldLock({ assetId: args.deploy.assetId, amount: listedAmt, clause: lotClause }),
  })
  listingTx.addOutput({
    satoshis: 1,
    lockingScript: LockingScript.fromHex(offerLockHex),
  })
  if (args.tokenChange && changeAmt > 0n) {
    listingTx.addOutput({
      satoshis: 1,
      lockingScript: bntHeldLock({
        assetId: args.deploy.assetId,
        amount: changeAmt,
        clause: { ...args.deploy.rules, holder: args.tokenChange.holder },
      }),
    })
  }
  if (args.satChange && args.satChange.satoshis > 0) {
    listingTx.addOutput({
      satoshis: args.satChange.satoshis,
      lockingScript: LockingScript.fromHex(args.satChange.lockingScript),
    })
  }
  await args.signListingInputs(listingTx)

  const shape = marketSettlementShape(filing)
  const template = new Transaction()
  template.addInput({ sourceTransaction: listingTx, sourceOutputIndex: 0, unlockingScript: new UnlockingScript(), sequence: 0xffffffff })
  template.addInput({ sourceTransaction: listingTx, sourceOutputIndex: 1, unlockingScript: new UnlockingScript(), sequence: 0xffffffff })
  template.addOutput({ satoshis: amounts.sellerSats, lockingScript: new P2PKH().lock(args.payTo) })
  template.addOutput({ satoshis: amounts.feeSats, lockingScript: new P2PKH().lock(args.feePayTo) })

  const lotSig = await args.signLotSale(Transaction.fromEF(template.toEF()), shape.itemVin, BNT_SALE_SCOPE)
  if (!lotSig.length || lotSig[lotSig.length - 1] !== SELLER_SIGHASH_BYTE) {
    throw new Error('Listed lot must be signed SINGLE|ANYONECANPAY|FORKID (0xC3)')
  }
  const offerSaleSig = await args.signOfferSale(Transaction.fromEF(template.toEF()), shape.offerVin, BNT_SALE_SCOPE)
  if (!offerSaleSig.length || offerSaleSig[offerSaleSig.length - 1] !== SELLER_SIGHASH_BYTE) {
    throw new Error('Offer token must be signed SINGLE|ANYONECANPAY|FORKID (0xC3)')
  }

  const settlementUnlocks: MarketSettlementUnlocksV2 = {
    version: MARKET_SETTLEMENT_VERSION,
    layout: shape.layout,
    itemUnlockingScript: bntOpenUnlock(lotSig).toHex(),
    offerUnlockingScript: new UnlockingScript().writeBin(offerSaleSig).toHex(),
    itemSighash: SELLER_SIGHASH,
    offerSighash: SELLER_SIGHASH,
    sellerSats: amounts.sellerSats,
    feeSats: amounts.feeSats,
  }
  if (!unlocksBindSellerPayment(settlementUnlocks, filing)) {
    throw new Error('Built settlement unlocks failed BRC-254 binding check')
  }
  return { filing, listingTx, offerFields, settlementUnlocks }
}

/** BRC-254 §§3–6, §8: Validate a compact BNT or IPT market listing before buying. */
export async function validateTokenMarketOffer(args: {
  filing: MarketTokenFiling
  listingTx: Transaction
  deploy: BntDeploy
  proof: TokenListingProof
  settlementUnlocks: MarketSettlementUnlocksV2
  nowMs?: number
  fetchTx?: (txid: string) => Promise<Transaction | null>
  release?: { chain?: readonly Transaction[]; tracker: ChainTracker }
}): Promise<{ offer: MarketOfferFields; amount: bigint; sellerSats: number; feeSats: number }> {
  if (!isTokenMarketFiling(args.filing)) throw new Error('Not a BRC-254 token filing')
  if (tokenFilingFor(args.deploy) !== args.filing) throw new Error('Listing filing does not match deploy')
  if (!unlocksBindSellerPayment(args.settlementUnlocks, args.filing)) {
    throw new Error('Settlement unlocks do not bind seller payment with 0xC3')
  }
  const out0 = args.listingTx.outputs[0]
  const out1 = args.listingTx.outputs[1]
  if (!out0 || out0.satoshis !== 1 || !out1 || out1.satoshis !== 1) {
    throw new Error('Listing transaction missing 1-sat lot or offer output')
  }
  const offer = parseMarketOffer(out1.lockingScript.toHex())
  const nowMs = args.nowMs ?? Date.now()
  if (offer.expiresAt != null && offer.expiresAt > 0 && nowMs >= offer.expiresAt) {
    throw new Error('Market offer has expired')
  }
  const { hash, size } = hashTokenListingProof(args.proof)
  if (hash !== offer.provenanceHash || size !== offer.provenanceSize) {
    throw new Error('Listing proof does not match offer token commitment')
  }
  const parsed0 = readBnt(out0.lockingScript)
  if (!parsed0 || parsed0.form !== 'held' || parsed0.assetId !== args.deploy.assetId ||
      !sameRules(parsed0.clause, args.deploy.rules)) {
    throw new Error('Listing output 0 does not match asset deploy')
  }
  const amount = BigInt(args.proof.amt)
  if (args.proof.assetId !== args.deploy.assetId || args.proof.kind !== args.deploy.fields.kind ||
      parsed0.amount !== amount || (args.deploy.fields.kind === 'item' && amount !== 1n)) {
    throw new Error('Listing proof amount or kind does not match output 0')
  }
  const expectedAmounts = calculateTokenMarketAmounts(offer.grossPriceSats, offer.feeBasisPoints)
  if (args.settlementUnlocks.sellerSats !== expectedAmounts.sellerSats ||
      args.settlementUnlocks.feeSats !== expectedAmounts.feeSats ||
      offer.exactFeeSats !== expectedAmounts.feeSats) {
    throw new Error('Settlement amounts do not match offer token terms')
  }

  if (args.deploy.fields.mode === 'open') {
    if (args.proof.v !== 255) throw new Error('Open BNT listing requires v:255 proof package')
    const pkg = readBntPackage(args.proof.package)
    if (!pkg || pkg.subject.id('hex') !== args.listingTx.id('hex')) {
      throw new Error('BNT listing proof package does not match listing transaction')
    }
    const walk = await walkBnt(
      args.listingTx.id('hex'),
      args.deploy,
      async (id) => pkg.txs.get(id) ?? pkg.deploys.get(id) ?? (args.fetchTx ? await args.fetchTx(id) : null),
      () => false,
    )
    if (!walk.ok) throw new Error(`BNT lot validation failed (${walk.reason}): ${walk.detail}`)
  } else {
    if (args.proof.v !== 253) throw new Error('IPT listing requires v:253 proof')
    const check = checkBntTx(args.listingTx, args.deploy)
    if (!check.ok) throw new Error(`IPT lot validation failed (${check.reason}): ${check.detail}`)
    if (!check.accepted) {
      if (!args.release?.chain) {
        throw new Error('Released IPT listing requires verified beacon release evidence')
      }
      const rel = await checkIptRelease(args.deploy, args.release.chain, args.release.tracker)
      if (!rel.ok) {
        throw new Error(`IPT release verification failed: ${rel.detail}`)
      }
    }
  }

  const probe = new Transaction()
  probe.addInput({
    sourceTransaction: args.listingTx,
    sourceOutputIndex: 0,
    unlockingScript: UnlockingScript.fromHex(args.settlementUnlocks.itemUnlockingScript),
    sequence: 0xffffffff,
  })
  probe.addInput({
    sourceTransaction: args.listingTx,
    sourceOutputIndex: 1,
    unlockingScript: UnlockingScript.fromHex(args.settlementUnlocks.offerUnlockingScript),
    sequence: 0xffffffff,
  })
  probe.addOutput({ satoshis: expectedAmounts.sellerSats, lockingScript: new P2PKH().lock(offer.payTo) })
  probe.addOutput({ satoshis: expectedAmounts.feeSats, lockingScript: new P2PKH().lock(offer.feePayTo) })

  if (args.deploy.fields.mode === 'open') {
    if (!inputScriptValid(probe, 0)) throw new Error('Seller BNT lot unlock does not verify against seller payout')
  } else {
    const chunks = probe.inputs[0]!.unlockingScript!.chunks
    const sig = chunks[0]?.data
    if (chunks.length !== 1 || !sig?.length || sig[sig.length - 1] !== BNT_SALE_SCOPE) {
      throw new Error('Invalid IPT seller 0xC3 unlock')
    }
    const decoded = TransactionSignature.fromChecksigFormat(sig)
    if (!decoded.verify(Hash.sha256(sighashPreimage(probe, 0, BNT_SALE_SCOPE)), PublicKey.fromString(parsed0.clause.holder))) {
      throw new Error('IPT seller 0xC3 signature does not verify against seller payout')
    }
  }
  if (!inputScriptValid(probe, 1)) throw new Error('Seller offer token unlock does not verify against market fee')

  return { offer, amount, sellerSats: expectedAmounts.sellerSats, feeSats: expectedAmounts.feeSats }
}

/** BRC-254 §6: Settle a compact BNT or IPT market listing (`token-v2`). Also covers buyback. */
export async function settleTokenMarketListing(args: {
  filing: MarketTokenFiling
  listingTx: Transaction
  deploy: BntDeploy
  proof: TokenListingProof
  settlementUnlocks: MarketSettlementUnlocksV2
  buyerHolderKey: string
  buyerFunding: ReadonlyArray<{ tx: Transaction; vout: number }>
  signBuyerFunding: (tx: Transaction, vin: number, scope: number) => Promise<UnlockingScript>
  change?: { lockingScript: string; satoshis: number }
  nowMs?: number
  fetchTx?: (txid: string) => Promise<Transaction | null>
  iptCosign?: (proposalEf: number[]) => Promise<ReadonlyMap<string, readonly number[][]>>
  iptRelease?:
    | { kind: 'hash'; secret: number[]; chain: readonly Transaction[]; tracker: ChainTracker }
    | { kind: 'keys'; signRelease: (tx: Transaction, vin: number, scope: number) => Promise<number[][]>; chain: readonly Transaction[]; tracker: ChainTracker }
}): Promise<{ tx: Transaction; ef: number[]; sellerSats: number; feeSats: number; amount: bigint }> {
  const validated = await validateTokenMarketOffer({
    filing: args.filing,
    listingTx: args.listingTx,
    deploy: args.deploy,
    proof: args.proof,
    settlementUnlocks: args.settlementUnlocks,
    nowMs: args.nowMs,
    fetchTx: args.fetchTx,
    release: args.iptRelease ? { chain: args.iptRelease.chain, tracker: args.iptRelease.tracker } : undefined,
  })
  if (args.buyerFunding.length === 0) throw new Error('Buyer funding input is required')

  const tx = new Transaction()
  tx.addInput({
    sourceTransaction: args.listingTx,
    sourceOutputIndex: 0,
    unlockingScript: UnlockingScript.fromHex(args.settlementUnlocks.itemUnlockingScript),
    sequence: 0xffffffff,
  })
  tx.addInput({
    sourceTransaction: args.listingTx,
    sourceOutputIndex: 1,
    unlockingScript: UnlockingScript.fromHex(args.settlementUnlocks.offerUnlockingScript),
    sequence: 0xffffffff,
  })
  for (const coin of args.buyerFunding) {
    tx.addInput({
      sourceTransaction: coin.tx,
      sourceOutputIndex: coin.vout,
      unlockingScript: new UnlockingScript(),
      sequence: 0xffffffff,
    })
  }
  tx.addOutput({ satoshis: validated.sellerSats, lockingScript: new P2PKH().lock(validated.offer.payTo) })
  tx.addOutput({ satoshis: validated.feeSats, lockingScript: new P2PKH().lock(validated.offer.feePayTo) })
  tx.addOutput({
    satoshis: 1,
    lockingScript: bntHeldLock({
      assetId: args.deploy.assetId,
      amount: validated.amount,
      clause: { ...args.deploy.rules, holder: args.buyerHolderKey },
    }),
  })
  if (args.change && args.change.satoshis > 0) {
    tx.addOutput({ satoshis: args.change.satoshis, lockingScript: LockingScript.fromHex(args.change.lockingScript) })
  }

  for (let i = 0; i < args.buyerFunding.length; i++) {
    const vin = 2 + i
    tx.inputs[vin]!.unlockingScript = await args.signBuyerFunding(cloneTxForSigning(tx), vin, BNT_ISSUER_SCOPE)
  }

  if (args.deploy.fields.mode === 'countersign') {
    if (args.iptRelease) {
      const verifiedRel = await checkIptRelease(args.deploy, args.iptRelease.chain, args.iptRelease.tracker)
      if (!verifiedRel.ok) {
        throw new Error(`IPT release proof failed: ${verifiedRel.detail}`)
      }
      const holderSig = tx.inputs[0]!.unlockingScript!.chunks[0]!.data!
      if (args.iptRelease.kind === 'hash') {
        tx.inputs[0]!.unlockingScript = bntReleaseUnlock(args.iptRelease.secret, holderSig)
      } else {
        const relSigs = await args.iptRelease.signRelease(cloneTxForSigning(tx), 0, BNT_ISSUER_SCOPE)
        tx.inputs[0]!.unlockingScript = bntKeyReleaseUnlock(relSigs, holderSig)
      }
    } else if (args.iptCosign) {
      const accepted = new Map([[
        `${args.listingTx.id('hex')}.0`,
        { satoshis: 1, lockingScript: args.listingTx.outputs[0]!.lockingScript.toHex() },
      ]])
      const proposalEf = tx.toEF()
      validateIptSenderFundedProposal(proposalEf, args.deploy, accepted)
      const cosignatures = await args.iptCosign(proposalEf)
      const assembled = assembleIptCosignatures({ ef: proposalEf, deploy: args.deploy, accepted, cosignatures })
      return { tx: assembled.tx, ef: assembled.signedEf, sellerSats: validated.sellerSats, feeSats: validated.feeSats, amount: validated.amount }
    } else {
      throw new Error('IPT settlement requires acceptor countersignature or verified release evidence')
    }
  }

  if (tx.inputs.some((_, vin) => !inputScriptValid(tx, vin))) {
    throw new Error('Completed token market settlement failed script validation')
  }
  return { tx, ef: tx.toEF(), sellerSats: validated.sellerSats, feeSats: validated.feeSats, amount: validated.amount }
}

/** BRC-254 §7: Cancel a token market listing by spending output 0 and output 1 together (offer signed 0x41). */
export async function cancelTokenMarketListing(args: {
  listingTx: Transaction
  deploy: BntDeploy
  returnHolderKey: string
  feeInput: { tx: Transaction; vout: number }
  signLot: (tx: Transaction, vin: number, scope: number) => Promise<number[]>
  signOfferAll: (tx: Transaction, vin: number, scope: number) => Promise<number[]>
  signFee: (tx: Transaction, vin: number, scope: number) => Promise<UnlockingScript>
  change?: { lockingScript: string; satoshis: number }
  iptCosign?: (proposalEf: number[]) => Promise<ReadonlyMap<string, readonly number[][]>>
}): Promise<{ tx: Transaction; ef: number[] }> {
  const out0 = args.listingTx.outputs[0]
  const out1 = args.listingTx.outputs[1]
  const parsed0 = out0 ? readBnt(out0.lockingScript) : null
  if (!out0 || !out1 || !parsed0 || parsed0.form !== 'held' || parsed0.assetId !== args.deploy.assetId) {
    throw new Error('Invalid listing transaction for cancel')
  }
  const tx = new Transaction()
  tx.addInput({ sourceTransaction: args.listingTx, sourceOutputIndex: 0, unlockingScript: new UnlockingScript(), sequence: 0xffffffff })
  tx.addInput({ sourceTransaction: args.listingTx, sourceOutputIndex: 1, unlockingScript: new UnlockingScript(), sequence: 0xffffffff })
  tx.addInput({ sourceTransaction: args.feeInput.tx, sourceOutputIndex: args.feeInput.vout, unlockingScript: new UnlockingScript(), sequence: 0xffffffff })
  tx.addOutput({
    satoshis: 1,
    lockingScript: bntHeldLock({
      assetId: args.deploy.assetId,
      amount: parsed0.amount,
      clause: { ...args.deploy.rules, holder: args.returnHolderKey },
    }),
  })
  if (args.change && args.change.satoshis > 0) {
    tx.addOutput({ satoshis: args.change.satoshis, lockingScript: LockingScript.fromHex(args.change.lockingScript) })
  }
  const lotSig = await args.signLot(cloneTxForSigning(tx), 0, BNT_HOLDER_SCOPE)
  tx.inputs[0]!.unlockingScript = bntOpenUnlock(lotSig)
  const offerSig = await args.signOfferAll(cloneTxForSigning(tx), 1, BNT_ISSUER_SCOPE)
  if (!offerSig.length || offerSig[offerSig.length - 1] !== BNT_ISSUER_SCOPE) {
    throw new Error('Cancel must sign offer token with ALL|FORKID (0x41)')
  }
  tx.inputs[1]!.unlockingScript = new UnlockingScript().writeBin(offerSig)
  tx.inputs[2]!.unlockingScript = await args.signFee(cloneTxForSigning(tx), 2, BNT_ISSUER_SCOPE)

  if (args.deploy.fields.mode === 'countersign') {
    if (!args.iptCosign) throw new Error('IPT cancel requires acceptor countersignature')
    const accepted = new Map([[
      `${args.listingTx.id('hex')}.0`,
      { satoshis: 1, lockingScript: out0.lockingScript.toHex() },
    ]])
    const proposalEf = tx.toEF()
    const cosignatures = await args.iptCosign(proposalEf)
    const assembled = assembleIptCosignatures({ ef: proposalEf, deploy: args.deploy, accepted, cosignatures })
    return { tx: assembled.tx, ef: assembled.signedEf }
  }
  if (tx.inputs.some((_, vin) => !inputScriptValid(tx, vin))) {
    throw new Error('Token market cancel failed script validation')
  }
  return { tx, ef: tx.toEF() }
}

/** BRC-254 §10: Create a direct token offer (`direct-token` layout, no fee, no overlay). */
export async function createDirectTokenOffer(args: {
  deploy: BntDeploy
  lotTx: Transaction
  lotVout: number
  sellerIdentityKey: string
  payTo: string
  want: DirectOfferWant
  wantLinkage?: IptRecipient[]
  proof: TokenListingProof
  signLotSale: (tx: Transaction, vin: number, scope: number) => Promise<number[]>
  createdAt?: number
}): Promise<DirectTokenOffer> {
  const filing = tokenFilingFor(args.deploy)
  const source = args.lotTx.outputs[args.lotVout]
  const parsed = source ? readBnt(source.lockingScript) : null
  if (!source || source.satoshis !== 1 || !parsed || parsed.form !== 'held' ||
      parsed.assetId !== args.deploy.assetId || !sameRules(parsed.clause, args.deploy.rules)) {
    throw new Error('Invalid lot for direct offer')
  }
  if (!KEY_RE.test(args.sellerIdentityKey)) throw new Error('Invalid seller identity key')
  let boundOutputScript: LockingScript
  let boundOutputSats: number
  if (args.want.kind === 'sats') {
    if (!Number.isSafeInteger(args.want.sats) || args.want.sats < 1) throw new Error('Invalid direct offer satoshi price')
    boundOutputScript = new P2PKH().lock(args.payTo)
    boundOutputSats = args.want.sats
  } else {
    if (args.want.assetId === args.deploy.assetId) throw new Error('Direct offer must exchange two different assets')
    if ((args.want.filing === 'iptft' || args.want.filing === 'iptnft') &&
        (!args.wantLinkage || args.wantLinkage.length === 0)) {
      throw new Error('Direct offer wanting an IPT asset requires wantLinkage (BRC-254 §10 rule 3)')
    }
    boundOutputScript = LockingScript.fromHex(args.want.lockingScript)
    boundOutputSats = 1
  }
  const template = new Transaction()
  template.addInput({ sourceTransaction: args.lotTx, sourceOutputIndex: args.lotVout, unlockingScript: new UnlockingScript(), sequence: 0xffffffff })
  template.addOutput({ satoshis: boundOutputSats, lockingScript: boundOutputScript })
  const sig = await args.signLotSale(Transaction.fromEF(template.toEF()), 0, BNT_SALE_SCOPE)
  if (!sig.length || sig[sig.length - 1] !== SELLER_SIGHASH_BYTE) {
    throw new Error('Direct offer must sign lot with 0xC3')
  }
  return {
    protocol: 'handcash-direct-offer',
    v: 1,
    offerId: `${args.lotTx.id('hex')}.${args.lotVout}`,
    seller: args.sellerIdentityKey,
    payTo: args.payTo,
    give: {
      filing,
      assetId: args.deploy.assetId,
      amount: parsed.amount.toString(),
      ...(args.deploy.fields.dec != null ? { dec: args.deploy.fields.dec } : {}),
      ...(args.deploy.fields.sym ? { sym: args.deploy.fields.sym } : {}),
      lockingScript: source.lockingScript.toHex(),
    },
    want: args.want,
    ...(args.wantLinkage ? { wantLinkage: args.wantLinkage } : {}),
    sellerUnlockingScript: bntOpenUnlock(sig).toHex(),
    proof: args.proof,
    createdAt: args.createdAt ?? Date.now(),
  }
}

/** BRC-254 §10: Validate and settle a direct token offer (`direct-token` layout). */
export async function settleDirectTokenOffer(args: {
  offer: DirectTokenOffer
  giveDeploy: BntDeploy
  lotTx: Transaction
  lotVout: number
  buyerHolderKey: string
  buyerFunding: ReadonlyArray<{ tx: Transaction; vout: number }>
  signBuyerFunding: (tx: Transaction, vin: number, scope: number) => Promise<UnlockingScript>
  wantDeploy?: BntDeploy
  buyerWantInputs?: ReadonlyArray<{ tx: Transaction; vout: number }>
  signBuyerWant?: (tx: Transaction, vin: number, scope: number) => Promise<number[]>
  buyerWantChange?: { holder: string; amount: bigint }
  change?: { lockingScript: string; satoshis: number }
  giveIptCosign?: (proposalEf: number[]) => Promise<ReadonlyMap<string, readonly number[][]>>
}): Promise<{ tx: Transaction; ef: number[] }> {
  const { offer } = args
  if (offer.protocol !== 'handcash-direct-offer' || offer.v !== 1 || !OUTPOINT_RE.test(offer.offerId)) {
    throw new Error('Invalid direct offer envelope')
  }
  if (!isTokenMarketFiling(offer.give.filing) || !isBntAssetId(offer.give.assetId)) {
    throw new Error('Direct offer must name a valid BNT/IPT filing')
  }
  if (unlockSighashByte(offer.sellerUnlockingScript) !== SELLER_SIGHASH_BYTE) {
    throw new Error('Direct offer must use 0xC3 (SINGLE|ANYONECANPAY|FORKID)')
  }
  if (offer.want.kind === 'asset') {
    if (offer.want.assetId === offer.give.assetId) {
      throw new Error('Direct offer must exchange two different assets')
    }
    if ((offer.want.filing === 'iptft' || offer.want.filing === 'iptnft') &&
        (!offer.wantLinkage || offer.wantLinkage.length === 0)) {
      throw new Error('Direct offer wanting an IPT asset requires wantLinkage')
    }
    if (!args.wantDeploy || !args.buyerWantInputs?.length || !args.signBuyerWant) {
      throw new Error('Asset swap settlement requires buyer want inputs and signer')
    }
  }
  const lotSource = args.lotTx.outputs[args.lotVout]
  const lotParsed = lotSource ? readBnt(lotSource.lockingScript) : null
  if (!lotSource || lotSource.satoshis !== 1 || !lotParsed || lotParsed.form !== 'held' ||
      lotParsed.assetId !== args.giveDeploy.assetId || lotParsed.amount !== BigInt(offer.give.amount) ||
      lotSource.lockingScript.toHex() !== offer.give.lockingScript) {
    throw new Error('Direct offer lot does not match on-chain source output')
  }

  const tx = new Transaction()
  tx.addInput({
    sourceTransaction: args.lotTx,
    sourceOutputIndex: args.lotVout,
    unlockingScript: UnlockingScript.fromHex(offer.sellerUnlockingScript),
    sequence: 0xffffffff,
  })
  const wantVins: number[] = []
  if (offer.want.kind === 'asset' && args.buyerWantInputs) {
    for (const coin of args.buyerWantInputs) {
      wantVins.push(tx.inputs.length)
      tx.addInput({ sourceTransaction: coin.tx, sourceOutputIndex: coin.vout, unlockingScript: new UnlockingScript(), sequence: 0xffffffff })
    }
  }
  const fundingVins: number[] = []
  for (const coin of args.buyerFunding) {
    fundingVins.push(tx.inputs.length)
    tx.addInput({ sourceTransaction: coin.tx, sourceOutputIndex: coin.vout, unlockingScript: new UnlockingScript(), sequence: 0xffffffff })
  }
  if (offer.want.kind === 'sats') {
    tx.addOutput({ satoshis: offer.want.sats, lockingScript: new P2PKH().lock(offer.payTo) })
  } else {
    const parsedWant = readBnt(LockingScript.fromHex(offer.want.lockingScript))
    if (!parsedWant || parsedWant.form !== 'held' || parsedWant.assetId !== offer.want.assetId ||
        parsedWant.amount !== BigInt(offer.want.amount)) {
      throw new Error('Invalid direct offer want locking script')
    }
    tx.addOutput({ satoshis: 1, lockingScript: LockingScript.fromHex(offer.want.lockingScript) })
  }
  tx.addOutput({
    satoshis: 1,
    lockingScript: bntHeldLock({
      assetId: args.giveDeploy.assetId,
      amount: lotParsed.amount,
      clause: { ...args.giveDeploy.rules, holder: args.buyerHolderKey },
    }),
  })
  if (offer.want.kind === 'asset' && args.wantDeploy && args.buyerWantChange && args.buyerWantChange.amount > 0n) {
    tx.addOutput({
      satoshis: 1,
      lockingScript: bntHeldLock({
        assetId: args.wantDeploy.assetId,
        amount: args.buyerWantChange.amount,
        clause: { ...args.wantDeploy.rules, holder: args.buyerWantChange.holder },
      }),
    })
  }
  if (args.change && args.change.satoshis > 0) {
    tx.addOutput({ satoshis: args.change.satoshis, lockingScript: LockingScript.fromHex(args.change.lockingScript) })
  }

  for (const vin of wantVins) {
    const sig = await args.signBuyerWant!(cloneTxForSigning(tx), vin, BNT_HOLDER_SCOPE)
    tx.inputs[vin]!.unlockingScript = bntOpenUnlock(sig)
  }
  for (const vin of fundingVins) {
    tx.inputs[vin]!.unlockingScript = await args.signBuyerFunding(cloneTxForSigning(tx), vin, BNT_ISSUER_SCOPE)
  }

  if (args.giveDeploy.fields.mode === 'countersign') {
    if (!args.giveIptCosign) throw new Error('IPT direct offer settlement requires acceptor countersignature')
    const accepted = new Map([[
      `${args.lotTx.id('hex')}.${args.lotVout}`,
      { satoshis: 1, lockingScript: lotSource.lockingScript.toHex() },
    ]])
    const proposalEf = tx.toEF()
    validateIptSenderFundedProposal(proposalEf, args.giveDeploy, accepted)
    const cosignatures = await args.giveIptCosign(proposalEf)
    const assembled = assembleIptCosignatures({ ef: proposalEf, deploy: args.giveDeploy, accepted, cosignatures })
    return { tx: assembled.tx, ef: assembled.signedEf }
  }

  if (tx.inputs.some((_, vin) => !inputScriptValid(tx, vin))) {
    throw new Error('Direct token offer settlement failed script validation')
  }
  return { tx, ef: tx.toEF() }
}

export { cosignIptInputs }
