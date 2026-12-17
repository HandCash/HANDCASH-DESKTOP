import { assign, fromPromise, setup } from 'xstate'
import { errorText } from '../wallet/errorText'
import type { MakerTrackRecord } from '../wallet/swap/makerTrackRecord'

export type MakerTrackRecordLoadResult = {
  records: ReadonlyMap<string, MakerTrackRecord>
  degraded: boolean
}

export type MakerTrackRecordPublishResult = {
  published: number
  received: number
}

type Context = {
  makers: string[]
  records: ReadonlyMap<string, MakerTrackRecord>
  degraded: boolean
  lastPublishedCount: number
  lastReceivedCount: number
  error: string | null
}

type Event =
  | { type: 'LOAD'; makers: readonly string[] }
  | { type: 'REFRESH' }
  | { type: 'PUBLISH_PENDING' }
  | { type: 'RESET' }

const normalizeMakers = (makers: readonly string[]) =>
  [...new Set(makers.map((m) => m.trim().toLowerCase()).filter(Boolean))].sort()

/**
 * Chart-first coordinator for verifiable swap maker fill-time tracking and
 * track records (BRC-258).
 *
 * `LOAD` fetches relayed taker-signed attestations and maker selective
 * reputation bundles, verifies every signature/proof locally, and merges them
 * with this wallet's own verified swap observations. A host failure transitions
 * to `degraded` while still serving locally verified records — never trusting
 * unverified host data. `PUBLISH_PENDING` flushes queued taker attestations
 * and ingests peer `swap-record` box messages.
 */
export const makerTrackRecordMachine = setup({
  types: { context: {} as Context, events: {} as Event },
  actors: {
    load: fromPromise<MakerTrackRecordLoadResult, readonly string[]>(async () => {
      throw new Error('maker track record loader is not provided')
    }),
    publishPending: fromPromise<MakerTrackRecordPublishResult, void>(async () => {
      throw new Error('maker track record publisher is not provided')
    }),
  },
  guards: {
    hasMakers: ({ context, event }) =>
      event.type === 'LOAD' ? normalizeMakers(event.makers).length > 0 : context.makers.length > 0,
    isDegraded: (_, result: MakerTrackRecordLoadResult) => result.degraded,
  },
  actions: {
    setMakers: assign(({ event }) =>
      event.type === 'LOAD' ? { makers: normalizeMakers(event.makers), error: null } : {},
    ),
    clear: assign({
      makers: [],
      records: new Map(),
      degraded: false,
      lastPublishedCount: 0,
      lastReceivedCount: 0,
      error: null,
    }),
  },
}).createMachine({
  id: 'makerTrackRecord',
  initial: 'idle',
  context: {
    makers: [],
    records: new Map(),
    degraded: false,
    lastPublishedCount: 0,
    lastReceivedCount: 0,
    error: null,
  },
  states: {
    idle: {
      on: {
        LOAD: [
          { guard: 'hasMakers', target: 'loading', actions: 'setMakers' },
          { actions: 'clear' },
        ],
        PUBLISH_PENDING: 'publishing',
      },
    },
    loading: {
      on: {
        LOAD: [
          { guard: 'hasMakers', target: 'loading', reenter: true, actions: 'setMakers' },
          { target: 'idle', actions: 'clear' },
        ],
        RESET: { target: 'idle', actions: 'clear' },
      },
      invoke: {
        src: 'load',
        input: ({ context }) => context.makers,
        onDone: [
          {
            guard: { type: 'isDegraded', params: ({ event }) => event.output },
            target: 'degraded',
            actions: assign(({ event }) => ({
              records: event.output.records,
              degraded: true,
              error: 'Attestation relay unavailable; showing locally verified records.',
            })),
          },
          {
            target: 'ready',
            actions: assign(({ event }) => ({
              records: event.output.records,
              degraded: false,
              error: null,
            })),
          },
        ],
        onError: {
          target: 'degraded',
          actions: assign(({ event }) => ({
            degraded: true,
            error: errorText(event.error),
          })),
        },
      },
    },
    ready: {
      on: {
        LOAD: [
          { guard: 'hasMakers', target: 'loading', actions: 'setMakers' },
          { target: 'idle', actions: 'clear' },
        ],
        REFRESH: { guard: 'hasMakers', target: 'loading', actions: assign({ error: null }) },
        PUBLISH_PENDING: 'publishing',
        RESET: { target: 'idle', actions: 'clear' },
      },
    },
    degraded: {
      on: {
        LOAD: [
          { guard: 'hasMakers', target: 'loading', actions: 'setMakers' },
          { target: 'idle', actions: 'clear' },
        ],
        REFRESH: { guard: 'hasMakers', target: 'loading', actions: assign({ error: null }) },
        PUBLISH_PENDING: 'publishing',
        RESET: { target: 'idle', actions: 'clear' },
      },
    },
    publishing: {
      invoke: {
        src: 'publishPending',
        onDone: [
          {
            guard: ({ context }) => context.makers.length > 0,
            target: 'loading',
            actions: assign(({ event }) => ({
              lastPublishedCount: event.output.published,
              lastReceivedCount: event.output.received,
              error: null,
            })),
          },
          {
            target: 'idle',
            actions: assign(({ event }) => ({
              lastPublishedCount: event.output.published,
              lastReceivedCount: event.output.received,
              error: null,
            })),
          },
        ],
        onError: {
          target: 'degraded',
          actions: assign(({ event }) => ({
            degraded: true,
            error: errorText(event.error),
          })),
        },
      },
    },
  },
})
