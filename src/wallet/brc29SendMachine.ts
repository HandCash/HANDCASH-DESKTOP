/**
 * BRC-29 peer-pay phases — Babbage / wallet-toolbox shape.
 *
 * `createAction` signs a noSend cheque. Local SPV registration seals its inputs,
 * then miner propagation and remittance delivery continue independently.
 * Neither a slow miner nor an inbox miss creates a second transaction.
 */
import { assign, setup, type SnapshotFrom } from 'xstate'
import type { Brc29SettlePath } from './brc29SettlePath'

export type Brc29DeliveryOutcome = 'delivered' | 'queued' | null

export type Brc29SendContext = {
  payee: string
  satoshis: number
  settlePath: Brc29SettlePath | null
  txid: string | null
  deliveryOutcome: Brc29DeliveryOutcome
  error: string | null
}

export type Brc29SendEvent =
  | { type: 'START'; payee: string; satoshis: number; settlePath: Brc29SettlePath }
  | { type: 'READY' }
  | { type: 'SIGNED'; txid: string }
  | { type: 'BEEF_IN_BOX' }
  | { type: 'REMIT_IN_BOX' }
  | { type: 'DIRECT' }
  | { type: 'BOX_UNREACHABLE' }
  | { type: 'SETTLED' }
  | { type: 'FAIL'; error: string }
  | { type: 'RESET' }

export const brc29SendMachine = setup({
  types: {
    context: {} as Brc29SendContext,
    events: {} as Brc29SendEvent,
  },
  actions: {
    begin: assign(({ event }) =>
      event.type === 'START'
        ? {
            payee: event.payee,
            satoshis: event.satoshis,
            settlePath: event.settlePath,
            txid: null,
            deliveryOutcome: null,
            error: null,
          }
        : {},
    ),
    setTxid: assign(({ event }) =>
      event.type === 'SIGNED' ? { txid: event.txid, error: null } : {},
    ),
    markDelivered: assign({
      deliveryOutcome: 'delivered' as Brc29DeliveryOutcome,
    }),
    markQueued: assign({
      deliveryOutcome: 'queued' as Brc29DeliveryOutcome,
    }),
    setError: assign(({ event }) =>
      event.type === 'FAIL' ? { error: event.error } : {},
    ),
    clear: assign({
      payee: '',
      satoshis: 0,
      settlePath: null,
      txid: null,
      deliveryOutcome: null,
      error: null,
    }),
  },
  guards: {
    chosePeerDeliver: ({ context }) => context.settlePath?.settle === 'peerDeliver',
    choseSelfReceive: ({ context }) => context.settlePath?.settle === 'selfReceive',
  },
}).createMachine({
  id: 'brc29Send',
  initial: 'idle',
  context: {
    payee: '',
    satoshis: 0,
    settlePath: null,
    txid: null,
    deliveryOutcome: null,
    error: null,
  },
  states: {
    idle: {
      on: { START: { target: 'preparing', actions: 'begin' } },
    },
    preparing: {
      on: {
        READY: 'signing',
        FAIL: { target: 'failed', actions: 'setError' },
      },
    },
    signing: {
      on: {
        SIGNED: { target: 'chooseSettle', actions: 'setTxid' },
        FAIL: { target: 'failed', actions: 'setError' },
      },
    },
    chooseSettle: {
      always: [
        { guard: 'chosePeerDeliver', target: 'peerNotify' },
        { guard: 'choseSelfReceive', target: 'selfReceive' },
        {
          target: 'failed',
          actions: assign({ error: 'BRC-29 settle path was not classified' }),
        },
      ],
    },
    /** Remittance carries the same signed BEEF; miner submission is parallel. */
    peerNotify: {
      on: {
        BEEF_IN_BOX: { target: 'done.delivered', actions: 'markDelivered' },
        REMIT_IN_BOX: { target: 'done.delivered', actions: 'markDelivered' },
        DIRECT: { target: 'done.delivered', actions: 'markDelivered' },
        BOX_UNREACHABLE: { target: 'done.queued', actions: 'markQueued' },
        FAIL: { target: 'failed', actions: 'setError' },
      },
    },
    selfReceive: {
      on: {
        SETTLED: { target: 'done.delivered', actions: 'markDelivered' },
        FAIL: { target: 'failed', actions: 'setError' },
      },
    },
    done: {
      initial: 'delivered',
      on: { RESET: { target: 'idle', actions: 'clear' } },
      states: {
        delivered: {},
        queued: {},
      },
    },
    failed: {
      on: { RESET: { target: 'idle', actions: 'clear' } },
    },
  },
})

export type Brc29SendSnapshot = SnapshotFrom<typeof brc29SendMachine>

export function mustBrc29DeliverToPeer(snapshot: Brc29SendSnapshot): boolean {
  return snapshot.matches('peerNotify')
}

export function mustBrc29SelfReceive(snapshot: Brc29SendSnapshot): boolean {
  return snapshot.matches('selfReceive')
}

export function isBrc29Delivered(snapshot: Brc29SendSnapshot): boolean {
  return snapshot.matches({ done: 'delivered' })
}

export function isBrc29DeliveryQueued(snapshot: Brc29SendSnapshot): boolean {
  return snapshot.matches({ done: 'queued' })
}
