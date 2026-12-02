import { createActor } from 'xstate'
import { describe, expect, it } from 'vitest'
import {
  brc29SendMachine,
  isBrc29Delivered,
  isBrc29DeliveryQueued,
  mustBrc29DeliverToPeer,
  mustBrc29SelfReceive,
} from './brc29SendMachine'

const PEER =
  '02c6047f9441ed7d6d3045406e95c07cd85c778e4b8cef3ca7abac09b95c709ee5'
const TXID = 'a'.repeat(64)

describe('brc29SendMachine', () => {
  it('registers the signed cheque before inbox notify', () => {
    const actor = createActor(brc29SendMachine).start()
    actor.send({
      type: 'START',
      payee: PEER,
      satoshis: 1000,
      settlePath: { settle: 'peerDeliver', recipientIdentityKey: PEER },
    })
    actor.send({ type: 'READY' })
    expect(actor.getSnapshot().matches('signing')).toBe(true)
    expect(mustBrc29DeliverToPeer(actor.getSnapshot())).toBe(false)
    actor.send({ type: 'SIGNED', txid: TXID })
    expect(actor.getSnapshot().matches('peerNotify')).toBe(true)
    expect(mustBrc29DeliverToPeer(actor.getSnapshot())).toBe(true)
  })

  it('inbox success or miss both finish the send (no second tx), while distinguishing queued delivery', () => {
    const actor = createActor(brc29SendMachine).start()
    actor.send({
      type: 'START',
      payee: PEER,
      satoshis: 1000,
      settlePath: { settle: 'peerDeliver', recipientIdentityKey: PEER },
    })
    actor.send({ type: 'READY' })
    actor.send({ type: 'SIGNED', txid: TXID })
    actor.send({ type: 'BOX_UNREACHABLE' })
    const snap = actor.getSnapshot()
    expect(snap.matches('done')).toBe(true)
    expect(snap.matches({ done: 'queued' })).toBe(true)
    expect(snap.matches({ done: 'delivered' })).toBe(false)
    expect(isBrc29DeliveryQueued(snap)).toBe(true)
    expect(isBrc29Delivered(snap)).toBe(false)
    expect(snap.context.deliveryOutcome).toBe('queued')

    actor.send({ type: 'RESET' })
    expect(actor.getSnapshot().matches('idle')).toBe(true)
    expect(actor.getSnapshot().context.deliveryOutcome).toBeNull()
  })

  it('BEEF_IN_BOX, REMIT_IN_BOX, and DIRECT after signing → done.delivered', () => {
    for (const eventType of ['BEEF_IN_BOX', 'REMIT_IN_BOX', 'DIRECT'] as const) {
      const actor = createActor(brc29SendMachine).start()
      actor.send({
        type: 'START',
        payee: PEER,
        satoshis: 1000,
        settlePath: { settle: 'peerDeliver', recipientIdentityKey: PEER },
      })
      actor.send({ type: 'READY' })
      actor.send({ type: 'SIGNED', txid: TXID })
      actor.send({ type: eventType })
      const snap = actor.getSnapshot()
      expect(snap.matches('done')).toBe(true)
      expect(snap.matches({ done: 'delivered' })).toBe(true)
      expect(isBrc29Delivered(snap)).toBe(true)
      expect(isBrc29DeliveryQueued(snap)).toBe(false)
      expect(snap.context.deliveryOutcome).toBe('delivered')
    }
  })

  it('selfReceive settles locally after signing → done.delivered', () => {
    const actor = createActor(brc29SendMachine).start()
    actor.send({
      type: 'START',
      payee: PEER,
      satoshis: 1000,
      settlePath: { settle: 'selfReceive' },
    })
    actor.send({ type: 'READY' })
    actor.send({ type: 'SIGNED', txid: TXID })
    expect(actor.getSnapshot().matches('selfReceive')).toBe(true)
    expect(mustBrc29SelfReceive(actor.getSnapshot())).toBe(true)
    actor.send({ type: 'SETTLED' })
    const snap = actor.getSnapshot()
    expect(snap.matches('done')).toBe(true)
    expect(snap.matches({ done: 'delivered' })).toBe(true)
    expect(isBrc29Delivered(snap)).toBe(true)
    expect(snap.context.deliveryOutcome).toBe('delivered')
  })
})
