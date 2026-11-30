import { describe, expect, it } from 'vitest'
import { handleIptFromClaim } from './handleIpt'
import { buildIdentityCards, keyGroupRows, keyGroups } from './identityCards'

const SAMPLE_KEY = '02' + 'ab'.repeat(32)

describe('identityCards', () => {
  it('splits a standard compressed pubkey into 2 rows of 4 four-character groups', () => {
    const groups = keyGroups(SAMPLE_KEY)
    expect(groups).toHaveLength(8)
    const rows = keyGroupRows(groups)
    expect(rows).toHaveLength(2)
    expect(rows[0]).toHaveLength(4)
    expect(rows[1]).toHaveLength(4)
  })

  it('returns only the naked wallet key card when no handle IPT is claimed', () => {
    const cards = buildIdentityCards(SAMPLE_KEY, handleIptFromClaim(null, null))
    expect(cards).toHaveLength(1)
    expect(cards[0]).toMatchObject({
      id: 'key',
      kind: 'key',
      title: 'Identity key',
      holder: 'WALLET KEY',
      own: true,
    })
  })

  it('represents the wallet handle IPT as a card alongside the naked key card (no contacts)', () => {
    const ownHandle = handleIptFromClaim(
      { handle: 'alice', display: '$alice', identityKey: SAMPLE_KEY, claimedAt: 1700000000000 },
      '$alice',
    )
    const cards = buildIdentityCards(SAMPLE_KEY, ownHandle)
    expect(cards).toHaveLength(2)
    expect(cards.map((c) => c.kind)).toEqual(['key', 'handle'])
    expect(cards[1]).toMatchObject({
      id: 'own-handle',
      kind: 'handle',
      title: '$alice',
      holder: 'YOU',
      identityKey: SAMPLE_KEY,
      own: true,
    })
    expect(keyGroupRows(cards[1].groups)).toHaveLength(2)
  })
})
