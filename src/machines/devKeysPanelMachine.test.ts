import { describe, expect, it } from 'vitest'
import { createActor } from 'xstate'
import { stateToAttr } from '@aeon-ui/core'
import { devKeysPanelMachine } from './devKeysPanelMachine'

describe('devKeysPanelMachine', () => {
  it('transitions cleanly across list, certificate inspection, and funding states', () => {
    const actor = createActor(devKeysPanelMachine).start()
    expect(stateToAttr(actor.getSnapshot().value)).toBe('list')
    expect(actor.getSnapshot().context).toEqual({ fundKey: null, certKey: null })

    actor.send({ type: 'INSPECT_CERT', n: 1 })
    expect(stateToAttr(actor.getSnapshot().value)).toBe('inspecting')
    expect(actor.getSnapshot().context).toEqual({ fundKey: null, certKey: 1 })

    // Switching certificate inspection to another key stays in inspecting
    actor.send({ type: 'INSPECT_CERT', n: 2 })
    expect(stateToAttr(actor.getSnapshot().value)).toBe('inspecting')
    expect(actor.getSnapshot().context).toEqual({ fundKey: null, certKey: 2 })

    // Clicking the same key's toggle returns to list
    actor.send({ type: 'INSPECT_CERT', n: 2 })
    expect(stateToAttr(actor.getSnapshot().value)).toBe('list')
    expect(actor.getSnapshot().context).toEqual({ fundKey: null, certKey: null })

    // Moving directly from inspecting into funding clears certKey
    actor.send({ type: 'INSPECT_CERT', n: 3 })
    actor.send({ type: 'FUND', n: 3 })
    expect(stateToAttr(actor.getSnapshot().value)).toBe('funding')
    expect(actor.getSnapshot().context).toEqual({ fundKey: 3, certKey: null })

    actor.send({ type: 'CANCEL' })
    expect(stateToAttr(actor.getSnapshot().value)).toBe('list')
    expect(actor.getSnapshot().context).toEqual({ fundKey: null, certKey: null })

    // Moving from funding into inspecting clears fundKey
    actor.send({ type: 'FUND', n: 4 })
    actor.send({ type: 'INSPECT_CERT', n: 4 })
    expect(stateToAttr(actor.getSnapshot().value)).toBe('inspecting')
    expect(actor.getSnapshot().context).toEqual({ fundKey: null, certKey: 4 })

    actor.send({ type: 'CLOSE_CERT' })
    expect(stateToAttr(actor.getSnapshot().value)).toBe('list')
    expect(actor.getSnapshot().context).toEqual({ fundKey: null, certKey: null })

    actor.send({ type: 'FUND', n: 5 })
    actor.send({ type: 'DONE' })
    expect(stateToAttr(actor.getSnapshot().value)).toBe('list')
    expect(actor.getSnapshot().context).toEqual({ fundKey: null, certKey: null })
    actor.stop()
  })
})
