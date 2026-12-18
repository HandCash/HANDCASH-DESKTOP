import { P2PKH, PrivateKey, ProtoWallet, Random, Transaction, UnlockingScript, Utils } from '@bsv/sdk'
import { describe, expect, it, vi } from 'vitest'
import { signInput } from '../txInputs'
import { createIptAcceptor } from './iptAcceptor'
import { buildIptProposal } from './iptProposal'
import { revealIptRecipients } from './iptRecipients'
import {
  buildIptRequestWire,
  classifyIptRefusal,
  createIptAcceptorService,
  IPT_BOX,
  parseIptWire,
  serveIptAcceptorBox,
  signIptDecision,
  signIptTerms,
  verifyIptDecision,
  verifyIptDecisionReply,
  verifyIptTerms,
  type IptWireMessage,
} from './iptTransport'
import { bntHolderPublicKey, bntIssuerPrivateKey } from './keys'
import { BNT_HOLDER_SCOPE, bntHeldLock, type BntRules } from './script'
import type { BntDeploy } from './validity'

const mockBoxMessages: Array<{ messageId: string; sender: string; plaintext: string }> = []
const clearedIds: string[] = []
vi.mock('../messageTransport', () => ({
  listSealedOwnBox: async () => [...mockBoxMessages],
  clearOwnBoxMessages: async (_root: string, _box: string, ids: string[]) => {
    clearedIds.push(...ids)
  },
}))

function fixture() {
  const issuerRoot = PrivateKey.fromRandom()
  const holderRoot = PrivateKey.fromRandom()
  const recipientRoot = PrivateKey.fromRandom()
  const issuerWallet = new ProtoWallet(issuerRoot)
  const holderWallet = new ProtoWallet(holderRoot)
  const issuerKey = bntIssuerPrivateKey(issuerRoot, 'countersign')
  const rules: Extract<BntRules, { mode: 'countersign' }> = {
    mode: 'countersign',
    issuer: { m: 1, keys: [issuerKey.toPublicKey().toString()] },
    release: { kind: 'hash', rel: 'ab'.repeat(20) },
  }
  const assetId = 'cd'.repeat(20)
  const deploy = { assetId, txid: '11'.repeat(32), vout: 0, supply: 10n, rules, fields: { mode: 'countersign', kind: 'token', iss: [issuerRoot.toPublicKey().toString()], m: 1 } } as unknown as BntDeploy
  const prevHolder = PrivateKey.fromRandom()
  const prevTx = new Transaction()
  prevTx.addInput({ sourceTXID: Utils.toHex(Random(32)), sourceOutputIndex: 0, unlockingScript: new UnlockingScript(), sequence: 0xffffffff })
  prevTx.addOutput({ satoshis: 1, lockingScript: bntHeldLock({ assetId, amount: 10n, clause: { ...rules, holder: prevHolder.toPublicKey().toString() } }) })
  const accepted = new Map([[`${prevTx.id('hex')}.0`, { satoshis: 1, lockingScript: prevTx.outputs[0]!.lockingScript.toHex() }]])
  return { issuerRoot, holderRoot, recipientRoot, issuerWallet, holderWallet, issuerKey, rules, assetId, deploy, prevHolder, prevTx, accepted }
}

describe('BRC-253 IPT wire transport and acceptor service', () => {
  it('signs and verifies decisions and fee terms, rejecting tampering and wrong signers', async () => {
    const { issuerRoot, holderRoot, issuerWallet, assetId } = fixture()
    const reqId = 'aa'.repeat(32)
    const refused = await signIptDecision(issuerWallet, { t: 'refused', asset: assetId, request: reqId, reason: 'policy' })
    expect(verifyIptDecision(refused, issuerRoot.toPublicKey().toString())).toBe(true)
    expect(verifyIptDecision(refused, holderRoot.toPublicKey().toString())).toBe(false)
    expect(verifyIptDecision({ ...refused, reason: 'frozen' } as typeof refused, issuerRoot.toPublicKey().toString())).toBe(false)

    const cancelled = await signIptDecision(issuerWallet, { t: 'cancelled', asset: assetId, request: reqId })
    expect(verifyIptDecision(cancelled, issuerRoot.toPublicKey().toString())).toBe(true)

    const terms = await signIptTerms(issuerWallet, { asset: assetId, fee: '500', feeScript: '76a914' + '00'.repeat(20) + '88ac', validUntil: 1_900_000_000 })
    expect(verifyIptTerms(terms, issuerRoot.toPublicKey().toString())).toBe(true)
    expect(verifyIptTerms({ ...terms, fee: '501' }, issuerRoot.toPublicKey().toString())).toBe(false)
    expect(parseIptWire(JSON.stringify(terms))).toEqual(terms)
    expect(parseIptWire('not-json')).toBeNull()
    expect(classifyIptRefusal('already reserved')).toBe('spent')
    expect(classifyIptRefusal('beacon retired')).toBe('not_acceptor')
  })

  it('runs iptAcceptRequestMachine end-to-end: signs, delivers per-recipient outputs, replays accepted on cancel, and refuses after ended', async () => {
    const f = fixture()
    const recipientIk = f.recipientRoot.toPublicKey().toString()
    const holderIk = f.holderRoot.toPublicKey().toString()
    const issuerIk = f.issuerRoot.toPublicKey().toString()
    const payHolder = bntHolderPublicKey(f.holderRoot, recipientIk, 'pfx', 'pay', 'countersign')
    const chgHolder = bntHolderPublicKey(f.holderRoot, holderIk, 'pfx', 'chg', 'countersign')
    const proposal = await buildIptProposal({
      deploy: f.deploy,
      inputs: [{ tx: f.prevTx, vout: 0 }],
      outputs: [{ holder: payHolder, amount: 4n }, { holder: chgHolder, amount: 6n }],
      signHolder: async (tx, vin, scope) => signInput(tx, vin, f.prevHolder, scope),
    })
    const recipients = await revealIptRecipients(f.holderWallet, issuerIk, [
      { vout: 0, identityKey: recipientIk, derivationPrefix: 'pfx', derivationSuffix: 'pay' },
      { vout: 1, identityKey: holderIk, derivationPrefix: 'pfx', derivationSuffix: 'chg' },
    ])
    const events: unknown[] = []
    const signedByReq = new Map<string, number[]>()
    const acceptor = createIptAcceptor({
      journal: { read: () => events as never[], append: (e) => { events.push(e) } },
      wallet: f.issuerWallet,
      deploy: f.deploy,
      accepted: f.accepted,
      authorize: async () => {},
      fund: async () => {
        const feeTx = new Transaction()
        feeTx.addInput({ sourceTXID: Utils.toHex(Random(32)), sourceOutputIndex: 0, unlockingScript: new UnlockingScript(), sequence: 0xffffffff })
        feeTx.addOutput({ satoshis: 1_000, lockingScript: new P2PKH().lock(f.issuerRoot.toAddress()) })
        return {
          fee: { tx: feeTx, vout: 0 },
          minimumFee: 200,
          signIssuer: async (tx, vin, scope) => signInput(tx, vin, f.issuerKey, scope),
          signFee: async (tx, vin) => new P2PKH().unlock(f.issuerRoot).sign(tx, vin),
        }
      },
    })
    const sent: Array<{ to: string; msg: IptWireMessage }> = []
    let ended = false
    const service = createIptAcceptorService({
      wallet: f.issuerWallet,
      deploy: f.deploy,
      acceptor,
      isEnded: () => ended,
      lookupSigned: (id) => signedByReq.get(id),
      onAccepted: (signedEf, reqId) => { signedByReq.set(reqId, signedEf) },
      send: async (to, msg) => { sent.push({ to, msg }) },
    })

    const reqWire = buildIptRequestWire({ proposal, recipients })
    mockBoxMessages.length = 0
    clearedIds.length = 0
    mockBoxMessages.push({ messageId: 'm1', sender: holderIk, plaintext: JSON.stringify(reqWire) })
    const served = await serveIptAcceptorBox(f.issuerRoot.toHex(), service)
    expect(IPT_BOX).toBe('ipt')
    expect(served).toEqual({ handled: 1, held: 0, invalid: 0 })
    expect(clearedIds).toEqual(['m1'])

    // Sender receives verified accepted reply; each recipient receives only its own output.
    const acceptedMsg = sent.find((s) => s.to === holderIk && s.msg.t === 'accepted')!.msg as Extract<IptWireMessage, { t: 'accepted' }>
    const verified = verifyIptDecisionReply(acceptedMsg, {
      requestId: proposal.requestId,
      proposalEf: proposal.ef,
      deploy: f.deploy,
      accepted: f.accepted,
      acceptorIdentityKey: issuerIk,
    })
    expect(verified.ok && verified.kind === 'accepted').toBe(true)
    const recTransfer = sent.find((s) => s.to === recipientIk && s.msg.t === 'transfer')!.msg as Extract<IptWireMessage, { t: 'transfer' }>
    expect(recTransfer.outputs).toHaveLength(1)
    expect(recTransfer.outputs[0]!.vout).toBe(0)
    const chgTransfer = sent.find((s) => s.to === holderIk && s.msg.t === 'transfer')!.msg as Extract<IptWireMessage, { t: 'transfer' }>
    expect(chgTransfer.outputs).toHaveLength(1)
    expect(chgTransfer.outputs[0]!.vout).toBe(1)

    // Cancel after accept must replay accepted, never cancelled.
    sent.length = 0
    const cancelOut = await service.handleMessage(holderIk, JSON.stringify({ v: 1, t: 'cancel', asset: f.assetId, request: proposal.requestId }))
    expect(cancelOut).toBe('handled')
    expect(sent[0]!.msg.t).toBe('accepted')

    // After beacon ends, new requests receive signed not_acceptor refusal.
    ended = true
    sent.length = 0
    const endedOut = await service.handleMessage(holderIk, JSON.stringify(reqWire))
    expect(endedOut).toBe('handled')
    expect(sent[0]!.msg.t).toBe('refused')
    const refusedReply = verifyIptDecisionReply(sent[0]!.msg as Extract<IptWireMessage, { t: 'refused' }>, {
      requestId: proposal.requestId,
      proposalEf: proposal.ef,
      deploy: f.deploy,
      accepted: f.accepted,
      acceptorIdentityKey: issuerIk,
    })
    expect(refusedReply).toEqual({ ok: true, kind: 'refused', reason: 'not_acceptor' })
  })
})
