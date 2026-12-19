import { assign, setup } from 'xstate'

export type HandlePurchaseContext = {
  handleInput: string
  status: string | null
  error: string | null
}

export type HandlePurchaseEvent =
  | { type: 'EDIT'; value: string }
  | { type: 'SUBMIT' }
  | { type: 'STATUS'; message: string }
  | { type: 'SUCCEEDED'; message: string }
  | { type: 'FAILED'; error: string }
  | { type: 'RESET' }

/** Chart for in-wallet handle purchase & claim flow (IdentityPanel). */
export const handlePurchaseMachine = setup({
  types: {
    context: {} as HandlePurchaseContext,
    events: {} as HandlePurchaseEvent,
  },
}).createMachine({
  id: 'handlePurchase',
  initial: 'idle',
  context: {
    handleInput: '',
    status: null,
    error: null,
  },
  states: {
    idle: {
      on: {
        EDIT: {
          actions: assign({
            handleInput: ({ event }) => event.value,
            error: () => null,
          }),
        },
        SUBMIT: {
          target: 'buying',
          actions: assign({
            status: () => 'Checking availability and quote…',
            error: () => null,
          }),
        },
        FAILED: {
          target: 'failed',
          actions: assign({
            status: () => null,
            error: ({ event }) => event.error,
          }),
        },
      },
    },
    buying: {
      on: {
        STATUS: {
          actions: assign({ status: ({ event }) => event.message }),
        },
        SUCCEEDED: {
          target: 'done',
          actions: assign({
            handleInput: () => '',
            status: ({ event }) => event.message,
            error: () => null,
          }),
        },
        FAILED: {
          target: 'failed',
          actions: assign({
            status: () => null,
            error: ({ event }) => event.error,
          }),
        },
      },
    },
    done: {
      on: {
        EDIT: {
          target: 'idle',
          actions: assign({
            handleInput: ({ event }) => event.value,
            status: () => null,
            error: () => null,
          }),
        },
        RESET: {
          target: 'idle',
          actions: assign({ handleInput: () => '', status: () => null, error: () => null }),
        },
      },
    },
    failed: {
      on: {
        EDIT: {
          target: 'idle',
          actions: assign({
            handleInput: ({ event }) => event.value,
            error: () => null,
          }),
        },
        SUBMIT: {
          target: 'buying',
          actions: assign({
            status: () => 'Checking availability and quote…',
            error: () => null,
          }),
        },
        RESET: {
          target: 'idle',
          actions: assign({ error: () => null, status: () => null }),
        },
      },
    },
  },
})
