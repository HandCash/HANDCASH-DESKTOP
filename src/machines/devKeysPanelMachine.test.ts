import { describe, expect, it } from 'vitest'
import { createActor } from 'xstate'
import { stateToAttr } from '@aeon-ui/core'
import { devKeysPanelMachine } from './devKeysPanelMachine'

describe('devKeysPanelMachine', () => {
  it('transitions cleanly across list, certificate inspection, and funding states', () => {
    const actor = createActor(devKeysPanelMachine).start()
    expect(stateToAttr(actor.getSnapshot().value)).toBe('list')
    expect(actor.getSnapshot().context).toEqual({ fundKey: null, certKey: null, revealedKey: null })

    // Reveal toggle reveals one key at a time and hides on second click
    actor.send({ type: 'TOGGLE_REVEAL', n: 1 })
    expect(stateToAttr(actor.getSnapshot().value)).toBe('list')
    expect(actor.getSnapshot().context.revealedKey).toBe(1)

    actor.send({ type: 'TOGGLE_REVEAL', n: 2 })
    expect(actor.getSnapshot().context.revealedKey).toBe(2)

    actor.send({ type: 'TOGGLE_REVEAL', n: 2 })
    expect(actor.getSnapshot().context.revealedKey).toBeNull()

    actor.send({ type: 'TOGGLE_REVEAL', n: 1 })
    actor.send({ type: 'HIDE_REVEAL' })
    expect(actor.getSnapshot().context.revealedKey).toBeNull()

    actor.send({ type: 'INSPECT_CERT', n: 1 })
    expect(stateToAttr(actor.getSnapshot().value)).toBe('inspecting')
    expect(actor.getSnapshot().context).toEqual({ fundKey: null, certKey: 1, revealedKey: null })

    // Switching certificate inspection to another key stays in inspecting
    actor.send({ type: 'INSPECT_CERT', n: 2 })
    expect(stateToAttr(actor.getSnapshot().value)).toBe('inspecting')
    expect(actor.getSnapshot().context).toEqual({ fundKey: null, certKey: 2, revealedKey: null })

    // Clicking the same key's toggle returns to list
    actor.send({ type: 'INSPECT_CERT', n: 2 })
    expect(stateToAttr(actor.getSnapshot().value)).toBe('list')
    expect(actor.getSnapshot().context).toEqual({ fundKey: null, certKey: null, revealedKey: null })

    // Moving directly from inspecting into funding clears certKey and revealedKey
    actor.send({ type: 'TOGGLE_REVEAL', n: 3 })
    actor.send({ type: 'INSPECT_CERT', n: 3 })
    actor.send({ type: 'FUND', n: 3 })
    expect(stateToAttr(actor.getSnapshot().value)).toBe('funding')
    expect(actor.getSnapshot().context).toEqual({ fundKey: 3, certKey: null, revealedKey: null })

    actor.send({ type: 'CANCEL' })
    expect(stateToAttr(actor.getSnapshot().value)).toBe('list')
    expect(actor.getSnapshot().context).toEqual({ fundKey: null, certKey: null, revealedKey: null })

    // Moving from funding into inspecting clears fundKey
    actor.send({ type: 'FUND', n: 4 })
    actor.send({ type: 'INSPECT_CERT', n: 4 })
    expect(stateToAttr(actor.getSnapshot().value)).toBe('inspecting')
    expect(actor.getSnapshot().context).toEqual({ fundKey: null, certKey: 4, revealedKey: null })

    actor.send({ type: 'CLOSE_CERT' })
    expect(stateToAttr(actor.getSnapshot().value)).toBe('list')
    expect(actor.getSnapshot().context).toEqual({ fundKey: null, certKey: null, revealedKey: null })

    actor.send({ type: 'FUND', n: 5 })
    actor.send({ type: 'DONE' })
    expect(stateToAttr(actor.getSnapshot().value)).toBe('list')
    expect(actor.getSnapshot().context).toEqual({ fundKey: null, certKey: null, revealedKey: null })
    actor.stop()
  })
})
