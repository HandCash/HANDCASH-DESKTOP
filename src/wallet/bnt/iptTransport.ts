import { Hash, KeyDeriver, PublicKey, Signature, Utils, type WalletInterface } from '@bsv/sdk'
import { createActor, fromPromise } from 'xstate'
import { iptAcceptRequestMachine } from '../../machines/iptAcceptRequestMachine'
import { errorText } from '../errorText'
import type { IptAcceptor } from './iptAcceptor'
import { iptRequestId, validateIptAcceptance, type IptProposal } from './iptProposal'
import type { IptRecipient } from './iptRecipients'
import { isBntAssetId } from './script'
import type { BntDeploy } from './validity'

/** BRC-253 §§5, 7, 8, 10: authenticated IPT wire transport, signed decisions and host acceptor service. */
export const IPT_BOX = 'ipt' as const
export const IPT_DECISION_PROTOCOL: [2, string] = [2, 'ipt decision']
export const IPT_DECISION_KEY_ID = '1'

export const IPT_REASON_CODES = [
  'unknown_input',
  'spent',
  'invalid',
  'frozen',
  'recipient',
  'limit',
  'fee',
  'policy',
  'not_acceptor',
] as const

export type IptRefusalReason = (typeof IPT_REASON_CODES)[number]

export type IptDeliveryOutput = {
  vout: number
  derivationPrefix: string
  derivationSuffix: string
}

export type IptTermsWire = {
  v: 1
  t: 'terms'
  asset: string
  fee: string
  feeScript: string
  validUntil: number
  signature: string
}

export type IptRequestWire = {
  v: 1
  t: 'request'
  asset: string
  ef: string
  recipients: IptRecipient[]
  funding?: 'sender'
  beef?: string
}

export type IptCancelRefusal = {
  t: 'refused' | 'cancelled'
  reason?: IptRefusalReason
  signature: string
}

export type IptCancelWire = {
  v: 1
  t: 'cancel'
  asset: string
  request: string
  refusals?: Record<string, IptCancelRefusal>
}

export type IptAcceptedWire = {
  v: 1
  t: 'accepted'
  asset: string
  request: string
  ef: string
  beef?: string
}

export type IptCosignedWire = {
  v: 1
  t: 'cosigned'
  asset: string
  request: string
  signatures: string[]
}

export type IptRefusedWire = {
  v: 1
  t: 'refused'
  asset: string
  request: string
  reason: IptRefusalReason
  terms?: IptTermsWire
  signature: string
}

export type IptCancelledWire = {
  v: 1
  t: 'cancelled'
  asset: string
  request: string
  signature: string
}

export type IptJoinWire = {
  v: 1
  t: 'join'
  asset: string
  deploy: string
}

export type IptTransferWire = {
  v: 1
  t: 'transfer'
  asset: string
  ef: string
  senderIdentityKey: string
  outputs: IptDeliveryOutput[]
  beef?: string
  deploy?: string
}

export type IptWireMessage =
  | IptRequestWire
  | IptCancelWire
  | IptAcceptedWire
  | IptCosignedWire
  | IptRefusedWire
  | IptCancelledWire
  | IptTermsWire
  | IptJoinWire
  | IptTransferWire

const KEY_RE = /^0[23][0-9a-f]{64}$/
const HEX_RE = /^(?:[0-9a-f]{2})+$/i
const REQ_ID_RE = /^[0-9a-f]{64}$/
const REASON_SET = new Set<string>(IPT_REASON_CODES)
const MAX_WIRE_BYTES = 2 * 1024 * 1024

function isBase64(value: unknown): value is string {
  return typeof value === 'string' && value.length > 0 && value.length <= MAX_WIRE_BYTES &&
    /^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$/.test(value)
}

/** BRC-253 §7: BRC-42 child key used to sign and verify acceptor decisions and terms. */
export function iptDecisionSignerKey(acceptorIdentityKey: string): PublicKey {
  const key = acceptorIdentityKey.trim().toLowerCase()
  if (!KEY_RE.test(key)) throw new Error('Invalid acceptor identity key')
  return new KeyDeriver('anyone').derivePublicKey(IPT_DECISION_PROTOCOL, IPT_DECISION_KEY_ID, key)
}

export function iptDecisionPreimage(
  t: 'refused' | 'cancelled',
  asset: string,
  request: string,
  reason: string = '',
): number[] {
  return Utils.toArray(`ipt\nv1\n${t}\n${asset}\n${request}\n${reason}`, 'utf8')
}

export function iptTermsPreimage(
  asset: string,
  fee: string,
  feeScript: string,
  validUntil: number,
): number[] {
  return Utils.toArray(`ipt\nv1\nterms\n${asset}\n${fee}\n${feeScript}\n${validUntil}`, 'utf8')
}

export async function signIptDecision(
  wallet: Pick<WalletInterface, 'createSignature'>,
  args: { t: 'refused'; asset: string; request: string; reason: IptRefusalReason; terms?: IptTermsWire }
    | { t: 'cancelled'; asset: string; request: string },
): Promise<IptRefusedWire | IptCancelledWire> {
  if (!isBntAssetId(args.asset)) throw new Error('Invalid IPT asset id')
  if (!REQ_ID_RE.test(args.request)) throw new Error('Invalid IPT request id')
  const reason = args.t === 'refused' ? args.reason : ''
  if (args.t === 'refused' && !REASON_SET.has(reason)) throw new Error('Invalid IPT refusal reason')
  const hash = Hash.sha256(iptDecisionPreimage(args.t, args.asset, args.request, reason))
  const { signature } = await wallet.createSignature({
    protocolID: IPT_DECISION_PROTOCOL,
    keyID: IPT_DECISION_KEY_ID,
    counterparty: 'anyone',
    hashToDirectlySign: hash,
  })
  const sigHex = Utils.toHex(signature)
  if (args.t === 'cancelled') {
    return { v: 1, t: 'cancelled', asset: args.asset, request: args.request, signature: sigHex }
  }
  return {
    v: 1,
    t: 'refused',
    asset: args.asset,
    request: args.request,
    reason: args.reason,
    ...(args.terms ? { terms: args.terms } : {}),
    signature: sigHex,
  }
}

export function verifyIptDecision(
  msg: IptRefusedWire | IptCancelledWire,
  acceptorIdentityKey: string,
): boolean {
  try {
    if (msg.v !== 1 || !isBntAssetId(msg.asset) || !REQ_ID_RE.test(msg.request)) return false
    if (!HEX_RE.test(msg.signature)) return false
    const reason = msg.t === 'refused' ? msg.reason : ''
    if (msg.t === 'refused' && !REASON_SET.has(reason)) return false
    const hash = Hash.sha256(iptDecisionPreimage(msg.t, msg.asset, msg.request, reason))
    const sig = Signature.fromDER(msg.signature, 'hex')
    const pub = iptDecisionSignerKey(acceptorIdentityKey)
    return pub.verify(hash, sig)
  } catch {
    return false
  }
}

export async function signIptTerms(
  wallet: Pick<WalletInterface, 'createSignature'>,
  args: { asset: string; fee: string; feeScript: string; validUntil: number },
): Promise<IptTermsWire> {
  if (!isBntAssetId(args.asset) || !/^\d+$/.test(args.fee) || !HEX_RE.test(args.feeScript) ||
      !Number.isSafeInteger(args.validUntil) || args.validUntil < 0) {
    throw new Error('Invalid IPT terms')
  }
  const hash = Hash.sha256(iptTermsPreimage(args.asset, args.fee, args.feeScript, args.validUntil))
  const { signature } = await wallet.createSignature({
    protocolID: IPT_DECISION_PROTOCOL,
    keyID: IPT_DECISION_KEY_ID,
    counterparty: 'anyone',
    hashToDirectlySign: hash,
  })
  return {
    v: 1,
    t: 'terms',
    asset: args.asset,
    fee: args.fee,
    feeScript: args.feeScript.toLowerCase(),
    validUntil: args.validUntil,
    signature: Utils.toHex(signature),
  }
}

export function verifyIptTerms(msg: IptTermsWire, acceptorIdentityKey: string): boolean {
  try {
    if (msg.v !== 1 || msg.t !== 'terms' || !isBntAssetId(msg.asset) ||
        !/^\d+$/.test(msg.fee) || !HEX_RE.test(msg.feeScript) ||
        !Number.isSafeInteger(msg.validUntil) || msg.validUntil < 0 || !HEX_RE.test(msg.signature)) {
      return false
    }
    const hash = Hash.sha256(iptTermsPreimage(msg.asset, msg.fee, msg.feeScript, msg.validUntil))
    const sig = Signature.fromDER(msg.signature, 'hex')
    return iptDecisionSignerKey(acceptorIdentityKey).verify(hash, sig)
  } catch {
    return false
  }
}

export function parseIptWire(plaintext: string | null): IptWireMessage | null {
  if (!plaintext || plaintext.length > MAX_WIRE_BYTES) return null
  let raw: unknown
  try {
    raw = JSON.parse(plaintext)
  } catch {
    return null
  }
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null
  const m = raw as Record<string, unknown>
  if (m.v !== 1 || typeof m.t !== 'string' || typeof m.asset !== 'string' || !isBntAssetId(m.asset)) return null
  switch (m.t) {
    case 'request':
      if (!isBase64(m.ef) || !Array.isArray(m.recipients) || m.recipients.length === 0) return null
      if (m.funding !== undefined && m.funding !== 'sender') return null
      if (m.beef !== undefined && !isBase64(m.beef)) return null
      return m as unknown as IptRequestWire
    case 'cancel':
      if (typeof m.request !== 'string' || !REQ_ID_RE.test(m.request)) return null
      return m as unknown as IptCancelWire
    case 'accepted':
      if (typeof m.request !== 'string' || !REQ_ID_RE.test(m.request) || !isBase64(m.ef)) return null
      if (m.beef !== undefined && !isBase64(m.beef)) return null
      return m as unknown as IptAcceptedWire
    case 'cosigned':
      if (typeof m.request !== 'string' || !REQ_ID_RE.test(m.request) || !Array.isArray(m.signatures) ||
          m.signatures.length === 0 || !m.signatures.every((s) => typeof s === 'string' && HEX_RE.test(s))) return null
      return m as unknown as IptCosignedWire
    case 'refused':
      if (typeof m.request !== 'string' || !REQ_ID_RE.test(m.request) ||
          typeof m.reason !== 'string' || !REASON_SET.has(m.reason) ||
          typeof m.signature !== 'string' || !HEX_RE.test(m.signature)) return null
      return m as unknown as IptRefusedWire
    case 'cancelled':
      if (typeof m.request !== 'string' || !REQ_ID_RE.test(m.request) ||
          typeof m.signature !== 'string' || !HEX_RE.test(m.signature)) return null
      return m as unknown as IptCancelledWire
    case 'terms':
      if (typeof m.fee !== 'string' || !/^\d+$/.test(m.fee) ||
          typeof m.feeScript !== 'string' || !HEX_RE.test(m.feeScript) ||
          typeof m.validUntil !== 'number' || !Number.isSafeInteger(m.validUntil) ||
          typeof m.signature !== 'string' || !HEX_RE.test(m.signature)) return null
      return m as unknown as IptTermsWire
    case 'join':
      if (typeof m.deploy !== 'string' || !HEX_RE.test(m.deploy)) return null
      return m as unknown as IptJoinWire
    case 'transfer':
      if (!isBase64(m.ef) || typeof m.senderIdentityKey !== 'string' || !KEY_RE.test(m.senderIdentityKey) ||
          !Array.isArray(m.outputs) || m.outputs.length === 0) return null
      return m as unknown as IptTransferWire
    default:
      return null
  }
}

export function buildIptRequestWire(args: {
  proposal: IptProposal
  recipients: readonly IptRecipient[]
  funding?: 'sender'
  beef?: number[]
}): IptRequestWire {
  return {
    v: 1,
    t: 'request',
    asset: args.proposal.assetId,
    ef: Utils.toBase64(args.proposal.ef),
    recipients: args.recipients.map((r) => ({ ...r })),
    ...(args.funding ? { funding: args.funding } : {}),
    ...(args.beef?.length ? { beef: Utils.toBase64(args.beef) } : {}),
  }
}

/** Map an acceptor refusal error to a BRC-253 §7 reason code. */
export function classifyIptRefusal(err: unknown): IptRefusalReason {
  const msg = errorText(err).toLowerCase()
  if (msg.includes('not_acceptor') || msg.includes('ended') || msg.includes('retired') || msg.includes('lapsed')) return 'not_acceptor'
  if (msg.includes('recipient') || msg.includes('linkage')) return 'recipient'
  if (msg.includes('frozen')) return 'frozen'
  if (msg.includes('limit')) return 'limit'
  if (msg.includes('fee')) return 'fee'
  if (msg.includes('policy') || msg.includes('denied') || msg.includes('refused')) return 'policy'
  if (msg.includes('conflict') || msg.includes('already reserved') || msg.includes('spent')) return 'spent'
  if (msg.includes('accepted set') || msg.includes('unknown')) return 'unknown_input'
  return 'invalid'
}

export type IptAcceptorServiceHost = {
  wallet: Pick<WalletInterface, 'createSignature'>
  deploy: BntDeploy
  acceptor: IptAcceptor
  send: (recipientIdentityKey: string, message: IptWireMessage) => Promise<void>
  /** Optional: return true when the asset's beacon has ended (retired/lapsed/released). */
  isEnded?: () => boolean
  /** Optional: current signed fee terms to attach to `fee` refusals. */
  currentTerms?: () => Promise<IptTermsWire | undefined>
  /** Optional: look up an already-signed EF by request id for `cancel` handling. */
  lookupSigned?: (requestId: string) => number[] | null
  /** Optional: look up whether a request id is currently pending/reserved. */
  isPending?: (requestId: string) => boolean
  /** Optional: broadcast an accepted transaction (never blocks replying per §6). */
  onAccepted?: (signedEf: number[], requestId: string) => Promise<void> | void
  /** Optional: deploy hex to include in §10 recipient deliveries. */
  deployHex?: string
}

export type IptAcceptorService = {
  handleMessage: (senderIdentityKey: string, plaintext: string) => Promise<'handled' | 'held' | 'ignored' | 'invalid'>
}

/**
 * Host-wired BRC-253 §§5–7, 10 acceptor service.
 * Connects authenticated BRC-78 messages to `createIptAcceptor` via
 * `iptAcceptRequestMachine`, sends signed refusals/cancellations, delivers
 * accepted transfers to every recipient, and keeps `held` requests unresolved
 * until a replay succeeds.
 */
export function createIptAcceptorService(host: IptAcceptorServiceHost): IptAcceptorService {
  return {
    async handleMessage(senderIdentityKey: string, plaintext: string) {
      const sender = senderIdentityKey.trim().toLowerCase()
      if (!KEY_RE.test(sender)) return 'invalid'
      const msg = parseIptWire(plaintext)
      if (!msg) return 'invalid'
      if (msg.asset !== host.deploy.assetId) return 'ignored'

      if (msg.t === 'cancel') {
        const signed = host.lookupSigned?.(msg.request)
        if (signed) {
          await host.send(sender, {
            v: 1,
            t: 'accepted',
            asset: msg.asset,
            request: msg.request,
            ef: Utils.toBase64(signed),
          })
          return 'handled'
        }
        if (host.isPending?.(msg.request)) {
          // Pending reservation: cannot cancel while inputs are reserved/in flight.
          return 'held'
        }
        const cancelled = await signIptDecision(host.wallet, {
          t: 'cancelled',
          asset: msg.asset,
          request: msg.request,
        })
        await host.send(sender, cancelled)
        return 'handled'
      }

      if (msg.t !== 'request') return 'ignored'

      let ef: number[]
      let requestId: string
      try {
        ef = Utils.toArray(msg.ef, 'base64')
        requestId = iptRequestId(ef)
      } catch {
        return 'invalid'
      }

      if (host.isEnded?.()) {
        const refused = await signIptDecision(host.wallet, {
          t: 'refused',
          asset: msg.asset,
          request: requestId,
          reason: 'not_acceptor',
        })
        await host.send(sender, refused)
        return 'handled'
      }

      // Run the request through the canonical Aeon statechart so `held` vs `refused`
      // transitions stay faithful to BRC-253 §§5–6.
      const actor = createActor(
        iptAcceptRequestMachine.provide({
          actors: {
            accept: fromPromise(async ({ input }) => host.acceptor.accept(input)),
          },
        }),
      ).start()
      try {
        const done = new Promise<'signed' | 'held' | 'refused'>((resolve) => {
          actor.subscribe((snap) => {
            if (snap.matches('signed')) resolve('signed')
            else if (snap.matches('held')) resolve('held')
            else if (snap.matches('refused')) resolve('refused')
          })
        })
        actor.send({ type: 'SUBMIT', request: { sender, ef, recipients: msg.recipients } })
        const outcome = await done
        const snap = actor.getSnapshot()
        if (outcome === 'signed' && snap.context.signedEf) {
          const signedEf = snap.context.signedEf
          await host.send(sender, {
            v: 1,
            t: 'accepted',
            asset: msg.asset,
            request: requestId,
            ef: Utils.toBase64(signedEf),
          })
          // BRC-253 §10: deliver each recipient only its own outputs.
          const byRecipient = new Map<string, IptDeliveryOutput[]>()
          for (const r of msg.recipients) {
            const list = byRecipient.get(r.identityKey) ?? []
            list.push({ vout: r.vout, derivationPrefix: r.derivationPrefix, derivationSuffix: r.derivationSuffix })
            byRecipient.set(r.identityKey, list)
          }
          const efB64 = Utils.toBase64(signedEf)
          for (const [recipientKey, outputs] of byRecipient) {
            const transfer: IptTransferWire = {
              v: 1,
              t: 'transfer',
              asset: msg.asset,
              ef: efB64,
              senderIdentityKey: sender,
              outputs,
              ...(host.deployHex ? { deploy: host.deployHex } : {}),
            }
            await host.send(recipientKey, transfer).catch(() => {})
          }
          if (host.onAccepted) {
            void Promise.resolve(host.onAccepted(signedEf, requestId)).catch(() => {})
          }
          return 'handled'
        }
        if (outcome === 'held') {
          return 'held'
        }
        const reason = classifyIptRefusal(snap.context.error ?? 'invalid')
        const terms = reason === 'fee' ? await host.currentTerms?.().catch(() => undefined) : undefined
        const refused = await signIptDecision(host.wallet, {
          t: 'refused',
          asset: msg.asset,
          request: requestId,
          reason,
          ...(terms ? { terms } : {}),
        })
        await host.send(sender, refused)
        return 'handled'
      } finally {
        actor.stop()
      }
    },
  }
}

/** Holder-side verification of an acceptor's reply (BRC-253 §7). */
export function verifyIptDecisionReply(
  reply: IptAcceptedWire | IptRefusedWire | IptCancelledWire,
  args: {
    requestId: string
    proposalEf: number[]
    deploy: BntDeploy
    accepted: ReadonlyMap<string, { satoshis: number; lockingScript: string }>
    acceptorIdentityKey: string
  },
): { ok: true; kind: 'accepted'; signedEf: number[] } | { ok: true; kind: 'refused'; reason: IptRefusalReason; terms?: IptTermsWire } | { ok: true; kind: 'cancelled' } | { ok: false; detail: string } {
  if (reply.asset !== args.deploy.assetId || reply.request !== args.requestId) {
    return { ok: false, detail: 'Decision does not match asset or request id' }
  }
  if (reply.t === 'accepted') {
    try {
      const signedEf = Utils.toArray(reply.ef, 'base64')
      validateIptAcceptance(args.proposalEf, signedEf, args.deploy, args.accepted)
      return { ok: true, kind: 'accepted', signedEf }
    } catch (err) {
      return { ok: false, detail: errorText(err) }
    }
  }
  if (!verifyIptDecision(reply, args.acceptorIdentityKey)) {
    return { ok: false, detail: 'Invalid acceptor decision signature' }
  }
  if (reply.t === 'cancelled') return { ok: true, kind: 'cancelled' }
  return { ok: true, kind: 'refused', reason: reply.reason, ...(reply.terms ? { terms: reply.terms } : {}) }
}

/** Wire a host acceptor service to the wallet's BRC-78 `ipt` message box. */
export async function serveIptAcceptorBox(
  rootKeyHex: string,
  service: IptAcceptorService,
): Promise<{ handled: number; held: number; invalid: number }> {
  const { listSealedOwnBox, clearOwnBoxMessages } = await import('../messageTransport')
  const messages = await listSealedOwnBox(rootKeyHex, IPT_BOX)
  if (!messages) return { handled: 0, held: 0, invalid: 0 }
  const ackIds: string[] = []
  let handled = 0
  let held = 0
  let invalid = 0
  for (const msg of messages) {
    if (!msg.plaintext) {
      invalid += 1
      ackIds.push(msg.messageId)
      continue
    }
    const outcome = await service.handleMessage(msg.sender, msg.plaintext)
    if (outcome === 'handled') {
      handled += 1
      ackIds.push(msg.messageId)
    } else if (outcome === 'invalid') {
      invalid += 1
      ackIds.push(msg.messageId)
    } else if (outcome === 'held') {
      held += 1
    }
  }
  if (ackIds.length > 0) {
    await clearOwnBoxMessages(rootKeyHex, IPT_BOX, ackIds)
  }
  return { handled, held, invalid }
}
