import { describe, expect, it } from 'vitest'
import {
  activityActionMark,
  canonicalActivityMethod,
  eventAmountLabel,
  eventStatusLabel,
} from './activityActionMark'
import type { ActivityEntry } from './appActivity'

function entry(overrides: Partial<ActivityEntry> & { method: string }): ActivityEntry {
  return {
    id: overrides.method,
    origin: 'handcash.wallet',
    kind: 'earned',
    sats: 1,
    at: 1,
    ...overrides,
  } as ActivityEntry
}

describe('activityActionMark', () => {
  it('marks every market action apart from the others', () => {
    const marks = [
      'market-list',
      'market-cancel',
      'market-sale',
      'market-purchase',
    ].map((method) => activityActionMark(entry({ method, kind: 'event', sats: 0 })))
    expect(marks).toEqual(['list', 'cancel', 'sale', 'purchase'])
    expect(new Set(marks).size).toBe(marks.length)
  })

  it('marks both legs of a sale and of a purchase with their own action', () => {
    expect(
      activityActionMark(entry({ method: 'market-sale-proceeds', sats: 8_550 })),
    ).toBe('sale')
    expect(
      activityActionMark(entry({ method: 'market-purchase-receive' })),
    ).toBe('purchase')
  })

  it('never marks a sale as a send just because the item left', () => {
    expect(
      activityActionMark(entry({ method: 'market-sale', kind: 'spent', sats: 1 })),
    ).toBe('sale')
  })

  it('marks a direct offer with the same marks as a market listing', () => {
    const marks = [
      activityActionMark(entry({ method: 'direct-offer-list', kind: 'event', sats: 0 })),
      activityActionMark(entry({ method: 'direct-offer-cancel', kind: 'event', sats: 0 })),
      activityActionMark(entry({ method: 'direct-offer-buy', kind: 'spent', sats: 500 })),
      activityActionMark(entry({ method: 'direct-offer-sale', sats: 500 })),
    ]
    expect(marks).toEqual(['list', 'cancel', 'purchase', 'sale'])
  })

  it('reads 1.3.573 token-swap rows as direct offers', () => {
    expect(canonicalActivityMethod('token-swap-offer')).toBe('direct-offer-list')
    const marks = [
      activityActionMark(entry({ method: 'token-swap-offer', kind: 'event', sats: 0 })),
      activityActionMark(entry({ method: 'token-swap-cancel', kind: 'event', sats: 0 })),
      activityActionMark(entry({ method: 'token-swap', kind: 'spent', sats: 500 })),
      activityActionMark(entry({ method: 'token-swap-proceeds', sats: 500 })),
    ]
    expect(marks).toEqual(['list', 'cancel', 'purchase', 'sale'])
  })

  it('marks plain transfers by direction', () => {
    expect(activityActionMark(entry({ method: 'send', kind: 'spent', sats: 500 }))).toBe(
      'send',
    )
    expect(activityActionMark(entry({ method: 'receive', sats: 500 }))).toBe('receive')
  })

  it('marks a newly issued collectable as a mint, not a receive', () => {
    expect(
      activityActionMark(
        entry({
          method: 'mint-collectable',
          item: { name: 'Robot', origin: 'a'.repeat(64) + '_0' },
        }),
      ),
    ).toBe('mint')
  })

  it('marks a failed row as failed ahead of its action', () => {
    expect(
      activityActionMark(
        entry({ method: 'send-collectable', kind: 'spent', sats: 1, status: 'failed' }),
      ),
    ).toBe('failed')
  })

  it('leaves rows that record no action unmarked', () => {
    expect(activityActionMark(entry({ method: 'connect', kind: 'event', sats: 0 }))).toBeNull()
    expect(
      activityActionMark(entry({ method: 'add-friend', kind: 'event', sats: 0 })),
    ).toBeNull()
    expect(
      activityActionMark(entry({ method: 'index-install', kind: 'event', sats: 0 })),
    ).toBeNull()
  })
})

describe('eventAmountLabel and eventStatusLabel', () => {
  it('uses specific labels for connection, approval, and BRC-100 event methods', () => {
    expect(eventAmountLabel({ method: 'connect' })).toBe('Connected')
    expect(eventAmountLabel({ method: 'approve' })).toBe('Approved')
    expect(eventAmountLabel({ method: 'connect-deny' })).toBe('Denied')
    expect(eventAmountLabel({ method: 'deny' })).toBe('Denied')
    expect(eventAmountLabel({ method: 'disconnect' })).toBe('Removed')
    expect(eventAmountLabel({ method: 'proveCertificate' })).toBe('Proof')
    expect(eventAmountLabel({ method: 'createSignature' })).toBe('Signed')
    expect(eventAmountLabel({ method: 'signAction' })).toBe('Signed')
    expect(eventAmountLabel({ method: 'createAction' })).toBe('Created')
    expect(eventAmountLabel({ method: 'encrypt' })).toBe('Encrypted')
    expect(eventAmountLabel({ method: 'decrypt' })).toBe('Decrypted')
    expect(eventAmountLabel({ method: 'device-added' })).toBe('Added')
    expect(eventAmountLabel({ method: 'device-removed' })).toBe('Removed')
    expect(eventAmountLabel({ method: 'solana:signMessage' })).toBe('Signed')
    expect(eventAmountLabel({ method: 'ltc-receive' })).toBe('Received')
    expect(eventAmountLabel({ method: 'btc-send' })).toBe('Sent')
    expect(eventStatusLabel('connect')).toBe('Connected')
    expect(eventStatusLabel('proveCertificate')).toBe('Proof')
    expect(eventStatusLabel('unknown-custom-event')).toBe('Done')
  })

  it('preserves explicit deposit and withdrawal amounts', () => {
    expect(eventAmountLabel({ method: 'wltc-credit', note: 'Credited 0.5 wLTC' })).toBe('+0.5 wLTC')
    expect(eventAmountLabel({ method: 'wltc-withdraw', note: 'Withdrew 0.25 LTC' })).toBe('−0.25 LTC')
  })
})
