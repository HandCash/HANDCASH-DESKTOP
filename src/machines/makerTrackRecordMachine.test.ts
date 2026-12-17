import { describe, expect, it } from 'vitest'
import { createActor, fromPromise } from 'xstate'
import { makerTrackRecordMachine, type MakerTrackRecordLoadResult } from './makerTrackRecordMachine'
import type { MakerTrackRecord } from '../wallet/swap/makerTrackRecord'

const sampleRecord = (maker: string): MakerTrackRecord => ({
  maker,
  fills: 4,
  misses: 0,
  declines: 0,
  refunded: 0,
  totalTracked: 4,
  settledCount: 4,
  unconfirmedCount: 0,
  distinctTakers: 3,
  fillTimeMedianSec: 600,
  fillTimeP90Sec: 1200,
  settleTimeMedianSec: 1000,
  settleTimeP90Sec: 1800,
  makerBundleVerified: true,
  suppressionDetected: false,
  evidenceClass: 'settled',
  updatedAt: 1_800_000_000_000,
})

const flush = () => new Promise((r) => setTimeout(r, 10))

describe('makerTrackRecordMachine', () => {
  it('loads verified records and transitions idle -> loading -> ready', async () => {
    const maker = '02' + 'aa'.repeat(32)
    const machine = makerTrackRecordMachine.provide({
      actors: {
        load: fromPromise<MakerTrackRecordLoadResult, readonly string[]>(async ({ input }) => ({
          records: new Map(input.map((m) => [m, sampleRecord(m)])),
          degraded: false,
        })),
      },
    })
    const actor = createActor(machine).start()
    expect(actor.getSnapshot().value).toBe('idle')

    actor.send({ type: 'LOAD', makers: [maker.toUpperCase(), maker] })
    expect(actor.getSnapshot().value).toBe('loading')
    await flush()

    expect(actor.getSnapshot().value).toBe('ready')
    expect(actor.getSnapshot().context.makers).toEqual([maker])
    expect(actor.getSnapshot().context.records.get(maker)?.fills).toBe(4)
    expect(actor.getSnapshot().context.degraded).toBe(false)
    actor.stop()
  })

  it('enters degraded while preserving locally verified records when relay is unavailable', async () => {
    const maker = '02' + 'bb'.repeat(32)
    const machine = makerTrackRecordMachine.provide({
      actors: {
        load: fromPromise<MakerTrackRecordLoadResult, readonly string[]>(async () => ({
          records: new Map([[maker, sampleRecord(maker)]]),
          degraded: true,
        })),
      },
    })
    const actor = createActor(machine).start()
    actor.send({ type: 'LOAD', makers: [maker] })
    await flush()

    expect(actor.getSnapshot().value).toBe('degraded')
    expect(actor.getSnapshot().context.degraded).toBe(true)
    expect(actor.getSnapshot().context.records.get(maker)?.fills).toBe(4)
    actor.stop()
  })

  it('flushes pending attestations and reloads tracked makers via PUBLISH_PENDING', async () => {
    const maker = '02' + 'cc'.repeat(32)
    let loadCalls = 0
    const machine = makerTrackRecordMachine.provide({
      actors: {
        load: fromPromise<MakerTrackRecordLoadResult, readonly string[]>(async ({ input }) => {
          loadCalls++
          return { records: new Map(input.map((m) => [m, sampleRecord(m)])), degraded: false }
        }),
        publishPending: fromPromise(async () => ({ published: 2, received: 1 })),
      },
    })
    const actor = createActor(machine).start()
    actor.send({ type: 'LOAD', makers: [maker] })
    await flush()
    expect(actor.getSnapshot().value).toBe('ready')

    actor.send({ type: 'PUBLISH_PENDING' })
    expect(actor.getSnapshot().value).toBe('publishing')
    await flush()

    expect(actor.getSnapshot().value).toBe('ready')
    expect(loadCalls).toBe(2)
    expect(actor.getSnapshot().context.lastPublishedCount).toBe(2)
    expect(actor.getSnapshot().context.lastReceivedCount).toBe(1)
    actor.stop()
  })
})
