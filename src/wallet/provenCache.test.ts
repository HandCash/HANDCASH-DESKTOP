import { beforeEach, describe, expect, it, vi } from 'vitest'

const store = new Map<string, string>()

vi.mock('./durableStorage', () => ({
  durableGetItem: (key: string) => store.get(key) ?? null,
  durableSetItem: (key: string, value: string) => {
    store.set(key, value)
    return true
  },
}))

describe('provenCache', () => {
  beforeEach(() => {
    store.clear()
    vi.resetModules()
  })

  it('unknown outpoints are not proven', async () => {
    const cache = await import('./provenCache')
    expect(cache.isItemProven('aa.0')).toBe(false)
    expect(cache.hasProvenVerdict('aa.0')).toBe(false)
  })

  it('does not promote legacy shape-only true verdicts into BRC-150', async () => {
    store.set(
      'handcash.collectables.proven.v1',
      JSON.stringify({ 'aa.0': true, 'bb.1': false }),
    )
    const cache = await import('./provenCache')
    expect(cache.hasProvenVerdict('aa.0')).toBe(false)
    expect(cache.getProvenVerdict('bb.1')?.tier).toBe('unproven')
  })

  it('remembers a true verdict across normalize forms', async () => {
    const cache = await import('./provenCache')
    cache.rememberProvenVerdict('AA_0', true)
    expect(cache.isItemProven('aa.0')).toBe(true)
    expect(cache.hasProvenVerdict('aa.0')).toBe(true)
  })

  it('remembers a false verdict so we do not re-verify forever', async () => {
    const cache = await import('./provenCache')
    cache.rememberProvenVerdict('bb.1', false)
    expect(cache.isItemProven('bb.1')).toBe(false)
    expect(cache.hasProvenVerdict('bb.1')).toBe(true)
  })

  it('records the exact proof tier and hardened origin commitment', async () => {
    const cache = await import('./provenCache')
    cache.rememberProvenVerdict('cc.2', {
      tier: 'brc150',
      originScriptHash: 'dd'.repeat(32),
      verifiedAt: 123,
    })

    expect(cache.getProvenVerdict('CC_2')).toEqual({
      tier: 'brc150',
      originScriptHash: 'dd'.repeat(32),
      verifiedAt: 123,
    })
    expect(cache.isItemProven('cc.2')).toBe(true)
  })

  it('does not downgrade a proven tier to unproven', async () => {
    const cache = await import('./provenCache')
    cache.rememberProvenVerdict('ee.3', {
      tier: 'brc150',
      origin: 'aa_0',
      verifiedAt: 1,
    })
    cache.rememberProvenVerdict('ee.3', false)
    expect(cache.getProvenVerdict('ee.3')?.tier).toBe('brc150')
    expect(cache.isItemProven('ee.3')).toBe(true)
  })

  it('rehydrates authenticityFromProvenCache for list paint', async () => {
    const cache = await import('./provenCache')
    cache.rememberProvenVerdict('ff.4', { tier: 'brc150', verifiedAt: 2 })
    expect(cache.authenticityFromProvenCache('FF_4')).toEqual({
      authenticity: 'brc150',
      proven: true,
    })
  })

  it('pins one immutable script hash per origin', async () => {
    const cache = await import('./provenCache')
    cache.rememberOriginCommitment('AA.0', '11'.repeat(32))
    expect(cache.getOriginCommitment('aa_0')).toBe('11'.repeat(32))
    expect(() =>
      cache.rememberOriginCommitment('aa_0', '22'.repeat(32)),
    ).toThrow(/changed/i)
  })
})

describe('the path a proof walked', () => {
  beforeEach(() => {
    store.clear()
    vi.resetModules()
  })

  // A restart used to leave the wallet knowing an item was genuine but unable
  // to say why, so it sent the item bare and the receiver walked it all again.
  it('outlives the session that proved it', async () => {
    const path = ['bb_0', 'aa_0']
    const first = await import('./provenCache')
    first.rememberProvenVerdict('bb.0', {
      tier: 'brc150',
      origin: 'aa_0',
      path,
      verifiedAt: 1,
    })

    vi.resetModules()
    const restarted = await import('./provenCache')
    expect(restarted.getProvenVerdict('bb.0')?.path).toEqual(path)
  })

  it('is kept when a later write only carries the tier', async () => {
    const cache = await import('./provenCache')
    cache.rememberProvenVerdict('bb.0', {
      tier: 'brc150',
      origin: 'aa_0',
      path: ['bb_0', 'aa_0'],
      verifiedAt: 1,
    })
    cache.rememberProvenVerdict('bb.0', 'brc150')

    expect(cache.getProvenVerdict('bb.0')?.path).toEqual(['bb_0', 'aa_0'])
  })
})

describe('genesis attempt cooldown', () => {
  beforeEach(() => {
    store.clear()
    vi.resetModules()
  })

  it('does not re-queue an unavailable tip across boots within the hour', async () => {
    const cache = await import('./provenCache')
    const tip = `${'ab'.repeat(32)}.0`
    const at = Date.now() - 5 * 60_000
    cache.rememberGenesisFailure(
      tip,
      'unavailable',
      'could not read hop 5 — Cannot prove the collectable input offline',
      at,
    )
    cache.rememberGenesisAttempt(tip, at)
    expect(cache.shouldAttemptGenesis(tip)).toBe(false)
  })

  it('pins a permanent indexer reject for a full day', async () => {
    const cache = await import('./provenCache')
    const tip = `${'cd'.repeat(32)}.0`
    const at = Date.now() - 2 * 60 * 60_000
    cache.rememberGenesisFailure(
      tip,
      'unavailable',
      'The txid deadbeef parameter must be valid transaction on chain main',
      at,
    )
    cache.rememberGenesisAttempt(tip, at)
    expect(cache.isPermanentGenesisMiss(
      'The txid deadbeef parameter must be valid transaction on chain main',
    )).toBe(true)
    expect(cache.shouldAttemptGenesis(tip)).toBe(false)
  })

  it('walks again at once a tip an older lineage walk rejected', async () => {
    const tip = `${'12'.repeat(32)}.8`
    const at = Date.now() - 5 * 60_000
    store.set(
      'handcash.collectables.genesisFailure.v1',
      JSON.stringify({
        [tip]: {
          kind: 'invalid',
          reason: 'not a provable lineage at hop 0 — could not map the satoshi to a parent input',
          at,
        },
      }),
    )
    store.set('handcash.collectables.genesisAttempt.v1', JSON.stringify({ [tip]: at }))
    const cache = await import('./provenCache')
    expect(cache.shouldAttemptGenesis(tip)).toBe(true)
    cache.rememberGenesisFailure(tip, 'invalid', 'still unmappable', Date.now())
    cache.rememberGenesisAttempt(tip)
    expect(cache.shouldAttemptGenesis(tip)).toBe(false)
  })

  it('honours a legacy failure timestamp when no attempt was pinned', async () => {
    const cache = await import('./provenCache')
    const tip = `${'ef'.repeat(32)}.0`
    cache.rememberGenesisFailure(
      tip,
      'unavailable',
      'offline hop',
      Date.now() - 10 * 60_000,
    )
    expect(cache.shouldAttemptGenesis(tip)).toBe(false)
  })

  it('exports only proven BRC-150 verdicts and skips re-walking after same-vault sync import', async () => {
    const cache = await import('./provenCache')
    const provenTip = `${'aa'.repeat(32)}.0`
    const unprovenTip = `${'bb'.repeat(32)}.1`
    const origin = `${'cc'.repeat(32)}_0`
    const hash = 'dd'.repeat(32)

    cache.rememberProvenVerdict(provenTip, {
      tier: 'brc150',
      origin,
      originScriptHash: hash,
      path: [provenTip.replace('.', '_'), origin],
      verifiedAt: 5000,
    })
    cache.rememberProvenVerdict(unprovenTip, false)
    cache.rememberOriginCommitment(origin, hash)

    const exported = cache.exportProvenVerdictsForSync()
    expect(Object.keys(exported.verdicts)).toEqual([provenTip])
    expect(exported.originCommitments[origin]).toBe(hash)

    // Simulate a second device of the same vault with a stale genesis failure.
    store.clear()
    cache.resetProvenCacheForTests()
    cache.rememberGenesisFailure(provenTip, 'unavailable', 'offline hop', Date.now() - 1000)
    expect(cache.isItemProven(provenTip)).toBe(false)

    const imported = cache.importProvenVerdictsFromSync(exported)
    expect(imported).toEqual({ importedVerdicts: 1, importedCommitments: 1 })
    expect(cache.isItemProven(provenTip)).toBe(true)
    expect(cache.shouldAttemptGenesis(provenTip)).toBe(false)
    expect(cache.getGenesisFailure(provenTip)).toBeNull()
    expect(cache.getOriginCommitment(origin)).toBe(hash)
  })
})
