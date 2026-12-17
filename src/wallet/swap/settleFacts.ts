import { errorText } from '../errorText'
import type { LockSighting } from '../coins/coinWallet'
import { fromHex, toHex } from '../ltc/litecoin'
import { legChainOf, type LegSpend } from './legChains'
import { legOutputs, swapLegs, swapWindows, takerLockTooLate, type SettleFacts } from './settle'
import type { FeeLockReport } from './feeClaim'
import { bsvLockProvenUnsent, reportFeeLock } from './settlePorts'
import { agreedOf, log, ownLegId, peerLegId, warn } from './settleShared'
import { updateSwap, type SettleRecord } from './settleStore'
import type { ActiveWallet } from '../session'

/** What this wallet knows of a swap: its record and both chains, read before any step acts. */

/** When each swap's counterparty lock was last searched for on chain. */
const lockSearchedAt = new Map<string, number>()
const LOCK_SEARCH_MS = 60_000

/** What each swap's counterparty lock was last logged as, so every upload says why a swap waits on it. */
const sightingLogged = new Map<string, string>()

export function forgetFactsSeen(): void {
  lockSearchedAt.clear()
  sightingLogged.clear()
}

const sightingText = (s: LockSighting): string | null => {
  switch (s.kind) {
    case 'unconfirmed':
      return 'counterparty lock not in a block yet'
    case 'confirming':
      return `counterparty lock ${s.confirmations}/${s.needed} confirmations`
    case 'unchecked':
      return `counterparty lock unchecked: ${s.detail}`
    case 'gone':
      return 'counterparty lock gone from its chain'
    default:
      return null
  }
}

type Gathered = {
  facts: SettleFacts
  ownSpend: LegSpend | null
  feeSpend: LegSpend | null
  peerSpend: LegSpend | null
  peerSighting: LockSighting | null
  ownSighting: LockSighting | null
}

/**
 * Whether this wallet's own lock is worth proving this pass: it stands and
 * the swap waits on the counterparty, who acts only once that lock is
 * buried. One read per pass until it is; the step does not depend on it.
 */
const ownBurialUnknown = (r: SettleRecord) =>
  !!r.own.funding && (!r.own.buried || r.own.buriedBlockHeight === undefined) && !r.outcome && !r.own.refunded

export async function gather(active: ActiveWallet, r: SettleRecord): Promise<Gathered> {
  const agreed = agreedOf(r)
  const legs = swapLegs(r.terms)
  const own = legs[ownLegId(r)]
  const peer = legs[peerLegId(r)]
  const hash = fromHex(r.terms.hash)
  let ownSpend: LegSpend | null = null
  let feeSpend: LegSpend | null = null
  let peerSpend: LegSpend | null = null
  let peerSighting: LockSighting | null = null
  let ownSighting: LockSighting | null = null
  const nowS = Math.floor(Date.now() / 1000)
  if (agreed && r.own.funding) {
    const outs = legOutputs(agreed, ownLegId(r))
    const chain = await legChainOf(own.chain)
    if (ownBurialUnknown(r)) {
      ownSighting = await chain.proveLock({ txid: r.own.funding.txid, vout: r.own.funding.main }, outs.main, r.own.prepared?.beef).catch(() => null)
    }
    // Only the maker learns anything from its own lock being spent: the secret, when the taker claims it.
    const mayRefund = nowS >= own.locktime
    if (!r.own.refunded && (r.role === 'maker' ? !r.secret || mayRefund : mayRefund)) {
      ownSpend = await chain.spendOf({ txid: r.own.funding.txid, vout: r.own.funding.main }, outs.main, hash)
    }
    if (outs.fee && r.own.funding.fee !== undefined && !r.own.feeSettled && (r.peer.claimed || mayRefund)) {
      feeSpend = await chain.spendOf({ txid: r.own.funding.txid, vout: r.own.funding.fee }, outs.fee, hash)
    }
  }
  if (agreed && r.peer.funding && !r.peer.refused) {
    const outs = legOutputs(agreed, peerLegId(r))
    const chain = await legChainOf(peer.chain)
    const outpoint = { txid: r.peer.funding.txid, vout: r.peer.funding.main }
    if (!r.peer.buried || r.peer.buriedBlockHeight === undefined) peerSighting = await chain.proveLock(outpoint, outs.main, r.peer.funding.beef)
    if (peerSighting?.kind === 'buried' && r.role === 'maker' && !r.own.funding && takerLockTooLate(r.terms, peerSighting.blockTime)) {
      peerSighting = { kind: 'refused', reason: 'late', detail: `the lock landed at ${peerSighting.blockTime}, long after the take` }
    }
    // A maker holding the secret races the taker's refund: see whether it came first.
    if (r.role === 'maker' && r.secret && !r.peer.claimed && nowS >= peer.locktime) peerSpend = await chain.spendOf(outpoint, outs.main, hash)
    if (outs.fee && r.peer.funding.fee !== undefined && !r.peer.buried) {
      const fee = await chain.proveLock({ txid: r.peer.funding.txid, vout: r.peer.funding.fee }, outs.fee, r.peer.funding.beef)
      if (fee.kind === 'refused') peerSighting = fee
    }
    if (outs.fee && r.peer.funding.fee === undefined) peerSighting = { kind: 'refused', reason: 'no-fee', detail: 'the lock carries no fee output' }
  }
  // Only a claim races a deadline the chain enforces; read its clock just then.
  const claimNext = r.role === 'taker' && !!r.peer.funding && !r.peer.refused && !r.peer.claimed && !r.outcome && (!!r.peer.buried || peerSighting?.kind === 'buried')
  const peerChainTime = claimNext ? await (await legChainOf(peer.chain)).chainTime().catch(() => undefined) : undefined
  if (peerChainTime !== undefined) {
    const claimBy = r.terms.t2 - swapWindows(r.terms.v).takerClaimBeforeT2
    const key = `${r.terms.swapId}:clock`
    if (peerChainTime >= claimBy && nowS < claimBy && !sightingLogged.has(key)) {
      sightingLogged.set(key, 'late')
      warn(r.terms.swapId, `not claiming: the ${peer.chain} chain's latest block (${new Date(peerChainTime * 1000).toISOString()}) is past the claim deadline though this device's clock is not`)
    }
  }
  const unsent = own.chain === 'bsv' && !!r.own.funding && !r.own.refunded && (await bsvLockProvenUnsent(active, r.own.funding.txid, r.own.prepared?.beef))
  const secretKnown = r.role === 'taker' || !!r.secret || ownSpend?.kind === 'claimed'
  const facts: SettleFacts = {
    role: r.role,
    now: Date.now(),
    accepted: !!r.accepted,
    declined: !!r.declined,
    secretKnown,
    ownOnBsv: own.chain === 'bsv',
    ...(peerChainTime !== undefined ? { peerChainTime } : {}),
    own: {
      funded: !!r.own.funding,
      buried: !!r.own.buried || ownSighting?.kind === 'buried',
      claimed: false,
      refunded: !!r.own.refunded || ownSpend?.kind === 'refunded',
      presigned: !!r.own.refunds?.length && r.own.refunds.every((x) => x.cosig),
      feeUnspent: feeSpend?.kind === 'unspent',
      unsent,
      started: !r.own.funding && !!r.own.fundingStartedAt,
    },
    peer: {
      funded: !!r.peer.funding && !r.peer.refused && peerSighting?.kind !== 'refused',
      buried: !!r.peer.buried || peerSighting?.kind === 'buried',
      claimed: !!r.peer.claimed || (peerSpend?.kind === 'claimed' && peerSpend.txid === r.peer.claim?.txid),
      refunded: !!r.peer.refunded || peerSpend?.kind === 'refunded',
    },
  }
  return { facts, ownSpend, feeSpend, peerSpend, peerSighting, ownSighting }
}

/**
 * The counterparty's lock, read off its chain when its `funded` message is
 * missing: the lock's script is fixed by the terms, so a box outage cannot
 * hide a lock that is there. Burial and amount are still proven in `gather`.
 */
export async function findPeerLock(r: SettleRecord): Promise<SettleRecord> {
  const agreed = agreedOf(r)
  if (!agreed || r.peer.funding || r.declined || (r.role === 'taker' && !r.own.funding)) return r
  const last = lockSearchedAt.get(r.terms.swapId) ?? 0
  if (Date.now() - last < LOCK_SEARCH_MS) return r
  lockSearchedAt.set(r.terms.swapId, Date.now())
  const outs = legOutputs(agreed, peerLegId(r))
  const chain = await legChainOf(swapLegs(r.terms)[peerLegId(r)].chain)
  const found = await chain.findLock(outs.main, outs.fee).catch((err: unknown) => {
    warn(r.terms.swapId, `lock search deferred — ${errorText(err)}`)
    return null
  })
  if (!found) return r
  log(r.terms.swapId, `counterparty lock found on chain ${found.txid.slice(0, 12)}`)
  return updateSwap(r.terms.swapId, (rec) => (rec.peer.funding ? null : { ...rec, peer: { ...rec.peer, funding: found, seenAt: rec.peer.seenAt ?? Date.now() } })) ?? r
}

/** What the chain showed, written back before any step acts on it. */
export function recordFacts(r: SettleRecord, g: Gathered): SettleRecord {
  return (
    updateSwap(r.terms.swapId, (rec) => {
      const s = g.peerSighting
      if (s?.kind === 'refused') rec.peer.refused = `${s.reason}: ${s.detail}`
      if (s?.kind === 'buried') {
        rec.peer.buried = true
        rec.peer.buriedAt ??= Date.now()
        if (typeof s.blockTime === 'number' && Number.isFinite(s.blockTime)) rec.peer.buriedBlockTime ??= s.blockTime
        if (typeof s.blockHeight === 'number' && Number.isInteger(s.blockHeight) && s.blockHeight > 0) rec.peer.buriedBlockHeight ??= s.blockHeight
        delete rec.peer.confirmations
      }
      if (s?.kind === 'confirming') rec.peer.confirmations = { have: s.confirmations, need: s.needed }
      const said = s ? sightingText(s) : null
      if (said && sightingLogged.get(r.terms.swapId) !== said) {
        sightingLogged.set(r.terms.swapId, said)
        log(r.terms.swapId, said)
      }
      const o = g.ownSighting
      if (o?.kind === 'buried') {
        if (!rec.own.buried) log(r.terms.swapId, 'own lock buried')
        rec.own.buried = true
        rec.own.buriedAt ??= Date.now()
        if (typeof o.blockTime === 'number' && Number.isFinite(o.blockTime)) rec.own.buriedBlockTime ??= o.blockTime
        if (typeof o.blockHeight === 'number' && Number.isInteger(o.blockHeight) && o.blockHeight > 0) rec.own.buriedBlockHeight ??= o.blockHeight
        delete rec.own.confirmations
      }
      if (o?.kind === 'confirming') rec.own.confirmations = { have: o.confirmations, need: o.needed }
      if (g.ownSpend?.kind === 'claimed' && !rec.secret) rec.secret = toHex(g.ownSpend.secret)
      if (g.ownSpend?.kind === 'refunded') rec.own.refunded = true
      if (g.peerSpend?.kind === 'refunded') rec.peer.refunded = true
      if (g.peerSpend?.kind === 'claimed' && g.peerSpend.txid === rec.peer.claim?.txid) rec.peer.claimed = true
      if (g.feeSpend?.kind === 'claimed') rec.own.feeSettled = 'claimed'
      if (g.feeSpend?.kind === 'refunded') rec.own.feeSettled = 'refunded'
      return rec
    }) ?? r
  )
}

/**
 * The fee leg's lock, as HandCash's fee claimer needs it. The payer reports
 * it once funded, the payee once it is buried, so either wallet alone gets
 * it there.
 */
function feeLockReportOf(r: SettleRecord): FeeLockReport | null {
  const agreed = agreedOf(r)
  if (!agreed || !r.terms.fee) return null
  const legId = r.terms.fee.leg
  const funding = legId === ownLegId(r) ? r.own.funding : r.peer.buried && !r.peer.refused ? r.peer.funding : undefined
  if (!funding || funding.fee === undefined) return null
  const leg = swapLegs(agreed)[legId]
  const [payerPub, payeePub] = leg.payer === 'taker' ? [agreed.takerPub, agreed.makerPub] : [agreed.makerPub, agreed.takerPub]
  return { v: agreed.v, chain: leg.chain, txid: funding.txid, vout: funding.fee, mainVout: funding.main, amount: leg.fee.toString(), hash: r.terms.hash, payerPub, payeePub, locktime: leg.locktime }
}

export async function reportFee(r: SettleRecord): Promise<void> {
  if (r.feeReportedAt || r.outcome) return
  const report = feeLockReportOf(r)
  if (!report) return
  const taken = await reportFeeLock(report).catch(() => false)
  if (taken) updateSwap(r.terms.swapId, (x) => ({ ...x, feeReportedAt: Date.now() }))
}
