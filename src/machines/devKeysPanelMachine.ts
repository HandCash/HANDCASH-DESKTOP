import { assign, setup } from 'xstate'

/**
 * Connected apps → Developer keys: key list, certificate inspection, and the
 * inline fund flow for one key's server wallet. Async work runs on
 * `useAsyncAction`; this chart owns which view step is open.
 */
export const devKeysPanelMachine = setup({
  types: {
    context: {} as {
      fundKey: number | null
      certKey: number | null
    },
    events: {} as
      | { type: 'FUND'; n: number }
      | { type: 'INSPECT_CERT'; n: number }
      | { type: 'CLOSE_CERT' }
      | { type: 'CANCEL' }
      | { type: 'DONE' },
  },
  guards: {
    isSameCertKey: ({ context, event }) =>
      event.type === 'INSPECT_CERT' && context.certKey === event.n,
  },
}).createMachine({
  id: 'devKeysPanel',
  initial: 'list',
  context: { fundKey: null, certKey: null },
  states: {
    list: {
      on: {
        FUND: {
          target: 'funding',
          actions: assign({ fundKey: ({ event }) => event.n, certKey: null }),
        },
        INSPECT_CERT: {
          target: 'inspecting',
          actions: assign({ certKey: ({ event }) => event.n, fundKey: null }),
        },
      },
    },
    inspecting: {
      on: {
        INSPECT_CERT: [
          {
            guard: 'isSameCertKey',
            target: 'list',
            actions: assign({ certKey: null }),
          },
          {
            target: 'inspecting',
            actions: assign({ certKey: ({ event }) => event.n }),
          },
        ],
        CLOSE_CERT: {
          target: 'list',
          actions: assign({ certKey: null }),
        },
        FUND: {
          target: 'funding',
          actions: assign({ fundKey: ({ event }) => event.n, certKey: null }),
        },
      },
    },
    funding: {
      on: {
        CANCEL: {
          target: 'list',
          actions: assign({ fundKey: null }),
        },
        DONE: {
          target: 'list',
          actions: assign({ fundKey: null }),
        },
        INSPECT_CERT: {
          target: 'inspecting',
          actions: assign({ certKey: ({ event }) => event.n, fundKey: null }),
        },
      },
    },
  },
})
