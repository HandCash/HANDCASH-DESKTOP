import { PrivateKey, ProtoWallet, Transaction, UnlockingScript, Utils } from '@bsv/sdk'
import { describe, expect, it } from 'vitest'
import { signInput } from '../txInputs'
import { createIptAcceptor } from './iptAcceptor'
import { bntHolderPublicKey } from './keys'
import { buildIptProposal, iptRequestId, validateIptAcceptance, type IptProposal } from './iptProposal'
import { revealIptRecipients, verifyIptRecipients, type IptRecipient } from './iptRecipients'
import type { IptReservationEvent } from './iptReservations'
import { bntHeldLock, bntOpenUnlock, p2pkLock, type BntRules } from './script'
import type { BntDeploy } from './validity'

async function fixture() {
  const sender = PrivateKey.fromRandom()
  const recipient = PrivateKey.fromRandom().toPublicKey().toString()
  const acceptor = PrivateKey.fromRandom()
  const prover = new ProtoWallet(sender)
  const verifier = new ProtoWallet(acceptor)
  const revealed = await prover.revealSpecificKeyLinkage({
    counterparty: recipient, verifier: acceptor.toPublicKey().toString(),
    protocolID: [2, 'ipt holder'], keyID: 'prefix suffix',
  })
  const entry: IptRecipient = {
    vout: 0, identityKey: recipient, derivationPrefix: 'prefix', derivationSuffix: 'suffix',
    encryptedLinkage: Utils.toBase64(revealed.encryptedLinkage),
    encryptedLinkageProof: Utils.toBase64(revealed.encryptedLinkageProof),
  }
  const proposal: IptProposal = {
    requestId: iptRequestId([1]), ef: [1], assetId: 'ab'.repeat(20), inputs: [], amount: 1n,
    holders: [bntHolderPublicKey(sender, recipient, 'prefix', 'suffix', 'countersign')],
  }
  return { sender: sender.toPublicKey().toString(), verifier, entry, proposal }
}
describe('IPT encrypted recipient linkage', () => {
  it('opens actual SDK linkage and proves the output identity', async () => {
    const f = await fixture()
    await expect(verifyIptRecipients(f.verifier, f.sender, f.proposal, [f.entry])).resolves.toEqual([f.entry.identityKey])
  })
  it('rejects a substituted identity or holder', async () => {
    const f = await fixture()
    await expect(verifyIptRecipients(f.verifier, f.sender, f.proposal, [{ ...f.entry, identityKey: PrivateKey.fromRandom().toPublicKey().toString() }])).rejects.toThrow('holder')
    await expect(verifyIptRecipients(f.verifier, f.sender, { ...f.proposal, holders: [f.sender] }, [f.entry])).rejects.toThrow('holder')
  })
  it('requires every output exactly once and bounded canonical ciphertext', async () => {
    const f = await fixture()
    await expect(verifyIptRecipients(f.verifier, f.sender, f.proposal, [])).rejects.toThrow('every output')
    await expect(verifyIptRecipients(f.verifier, f.sender, f.proposal, [{ ...f.entry, vout: 1 }])).rejects.toThrow('recipient')
    await expect(verifyIptRecipients(f.verifier, f.sender, f.proposal, [{ ...f.entry, encryptedLinkage: '!' }])).rejects.toThrow('encoding')
  })
  it('rejects ciphertext sent to a different verifier or authenticated sender', async () => {
    const f = await fixture()
    await expect(verifyIptRecipients(new ProtoWallet(PrivateKey.fromRandom()), f.sender, f.proposal, [f.entry])).rejects.toThrow()
    await expect(verifyIptRecipients(f.verifier, PrivateKey.fromRandom().toPublicKey().toString(), f.proposal, [f.entry])).rejects.toThrow()
  })

  it('completes an unmocked holder-to-acceptor singleton transfer with change and BRC-69/72 linkage', async () => {
    const sender = PrivateKey.fromRandom()
    const recipient = PrivateKey.fromRandom().toPublicKey().toString()
    const issuer = PrivateKey.fromRandom()
    const acceptor = PrivateKey.fromRandom()
    const holderKey = PrivateKey.fromRandom()
    const feeKey = PrivateKey.fromRandom()
    const senderId = sender.toPublicKey().toString()
    const acceptorId = acceptor.toPublicKey().toString()
    const rules: BntRules = {
      mode: 'countersign',
      issuer: { m: 1, keys: [issuer.toPublicKey().toString()] },
      release: { kind: 'hash', rel: 'ab'.repeat(20) },
    }
    const assetId = 'de'.repeat(20)
    const deploy = { assetId, rules } as BntDeploy
    const sourceTx = new Transaction()
    sourceTx.addInput({ sourceTXID: '11'.repeat(32), sourceOutputIndex: 0, unlockingScript: new UnlockingScript(), sequence: 0xffffffff })
    sourceTx.addOutput({ satoshis: 1, lockingScript: bntHeldLock({ assetId, amount: 10n, clause: { ...rules, holder: holderKey.toPublicKey().toString() } }) })
    const feeTx = new Transaction()
    feeTx.addInput({ sourceTXID: '22'.repeat(32), sourceOutputIndex: 0, unlockingScript: new UnlockingScript(), sequence: 0xffffffff })
    feeTx.addOutput({ satoshis: 500, lockingScript: p2pkLock(feeKey.toPublicKey().toString()) })

    const payHolder = bntHolderPublicKey(sender, recipient, 'pfx', 'pay', 'countersign')
    const changeHolder = bntHolderPublicKey(sender, senderId, 'pfx', 'chg', 'countersign')
    const proposal = await buildIptProposal({
      deploy,
      inputs: [{ tx: sourceTx, vout: 0 }],
      outputs: [
        { holder: payHolder, amount: 6n },
        { holder: changeHolder, amount: 4n },
      ],
      signHolder: async (tx, vin, scope) => signInput(tx, vin, holderKey, scope),
    })
    const recipients = await revealIptRecipients(new ProtoWallet(sender), acceptorId, [
      { vout: 0, identityKey: recipient, derivationPrefix: 'pfx', derivationSuffix: 'pay' },
      { vout: 1, identityKey: senderId, derivationPrefix: 'pfx', derivationSuffix: 'chg' },
    ])

    const events: IptReservationEvent[] = []
    const outpoint = `${sourceTx.id('hex')}.0`
    const accepted = new Map([[outpoint, { satoshis: 1, lockingScript: sourceTx.outputs[0]!.lockingScript.toHex() }]])
    const authorized: string[][] = []
    const service = createIptAcceptor({
      journal: { read: () => [...events], append: (e) => { events.push(e) } },
      wallet: new ProtoWallet(acceptor),
      deploy,
      accepted,
      authorize: async (_from, ids) => { authorized.push([...ids]) },
      fund: async () => ({
        fee: { tx: feeTx, vout: 0 },
        minimumFee: 1,
        signIssuer: async (tx, vin, scope) => signInput(tx, vin, issuer, scope),
        signFee: async (tx, vin, scope) => bntOpenUnlock(signInput(tx, vin, feeKey, scope)),
      }),
    })
    const result = await service.accept({ sender: senderId, ef: proposal.ef, recipients })
    expect(result.state).toBe('signed')
    expect(authorized).toEqual([[recipient, senderId]])
    if (result.state !== 'signed') throw new Error('expected signed')
    const verified = validateIptAcceptance(proposal.ef, result.signedEf, deploy, accepted)
    expect(verified.requestId).toBe(proposal.requestId)
  })

  it('refuses invalid holder proposal builds and malformed recipient disclosures', async () => {
    const sender = PrivateKey.fromRandom()
    const issuer = PrivateKey.fromRandom()
    const holderKey = PrivateKey.fromRandom()
    const rules: BntRules = {
      mode: 'countersign',
      issuer: { m: 1, keys: [issuer.toPublicKey().toString()] },
      release: { kind: 'hash', rel: 'ab'.repeat(20) },
    }
    const assetId = 'ef'.repeat(20)
    const deploy = { assetId, rules } as BntDeploy
    const sourceTx = new Transaction()
    sourceTx.addInput({ sourceTXID: '33'.repeat(32), sourceOutputIndex: 0, unlockingScript: new UnlockingScript(), sequence: 0xffffffff })
    sourceTx.addOutput({ satoshis: 1, lockingScript: bntHeldLock({ assetId, amount: 5n, clause: { ...rules, holder: holderKey.toPublicKey().toString() } }) })
    await expect(buildIptProposal({
      deploy,
      inputs: [{ tx: sourceTx, vout: 0 }],
      outputs: [{ holder: holderKey.toPublicKey().toString(), amount: 6n }],
      signHolder: async (tx, vin, scope) => signInput(tx, vin, holderKey, scope),
    })).rejects.toThrow('conserve')
    await expect(buildIptProposal({
      deploy,
      inputs: [{ tx: sourceTx, vout: 0 }],
      outputs: [{ holder: holderKey.toPublicKey().toString(), amount: 5n }],
      signHolder: async (tx, vin) => signInput(tx, vin, holderKey, 0x41),
    })).rejects.toThrow('ALL|ANYONECANPAY')
    await expect(revealIptRecipients(new ProtoWallet(sender), 'not-a-key', [
      { vout: 0, identityKey: sender.toPublicKey().toString(), derivationPrefix: 'p', derivationSuffix: 's' },
    ])).rejects.toThrow('every output')
  })
})
