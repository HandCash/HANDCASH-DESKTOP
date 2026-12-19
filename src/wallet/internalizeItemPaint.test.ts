import { describe, expect, it } from 'vitest'
import {
  Beef,
  KeyDeriver,
  LockingScript,
  MerklePath,
  P2PKH,
  PrivateKey,
  Transaction,
  UnlockingScript,
} from '@bsv/sdk'
import { getProvenVerdict, isItemProven, resetProvenCacheForTests } from './provenCache'
import { paintAfterCreateActionIssuance, parseInternalizedItemTips } from './internalizeItemPaint'
import { p2pkhScriptHex } from './ordinalOwnership'
import { clearAppActivity, listRecentActivity } from './appActivity'

const TXID = 'a'.repeat(64)
const ADDR = '1HandCashTestAddress'

describe('parseInternalizedItemTips', () => {
  it('reads basket insertion outputs from internalize args', () => {
    const tips = parseInternalizedItemTips(
      { address: ADDR, chain: 'main' } as never,
      {
        outputs: [
          {
            outputIndex: 0,
            protocol: 'basket insertion',
            insertionRemittance: {
              basket: '1sat',
              tags: ['ordinal', `origin:${TXID}_0`, 'name:Lab Item'],
              customInstructions: JSON.stringify({
                origin: `${TXID}_0`,
                name: 'Lab Item',
                app: 'app-lab',
              }),
            },
          },
        ],
      },
      { txid: TXID },
    )
    expect(tips).toHaveLength(1)
    expect(tips[0]?.outpoint).toBe(`${TXID}.0`)
    expect(tips[0]?.name).toBe('Lab Item')
    expect(tips[0]?.app).toBe('app-lab')
  })

  it('recognizes a BRC-29 derived child output from paymentRemittance in the AtomicBEEF fallback', () => {
    const key = PrivateKey.fromRandom()
    const identityKey = key.toPublicKey().toString()
    const derivationPrefix = 'item-receive'
    const derivationSuffix = 'suffix-ladybug'
    const anyonePub = '0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798'
    const derived = new KeyDeriver('anyone').derivePublicKey(
      [2, '3241645161d8'],
      `${derivationPrefix} ${derivationSuffix}`,
      identityKey,
    )
    const tx = new Transaction()
    tx.addInput({
      sourceTXID: 'b'.repeat(64),
      sourceOutputIndex: 0,
      unlockingScript: new UnlockingScript(),
      sequence: 0xffffffff,
    })
    tx.addOutput({
      satoshis: 1,
      lockingScript: LockingScript.fromHex(ORD_ENVELOPE + p2pkhScriptHex(derived.toAddress())),
    })
    const txid = tx.id('hex')
    const atomic = Array.from(tx.toAtomicBEEF())

    const tips = parseInternalizedItemTips(
      { address: key.toAddress(), identityKey, rootKeyHex: key.toHex(), chain: 'main' } as never,
      {
        tx: atomic,
        labels: ['1sat'],
        outputs: [
          {
            outputIndex: 0,
            protocol: 'wallet payment',
            paymentRemittance: {
              derivationPrefix,
              derivationSuffix,
              senderIdentityKey: anyonePub,
            },
          },
        ],
      },
      { txid },
    )
    expect(tips).toHaveLength(1)
    expect(tips[0]).toMatchObject({ outpoint: `${txid}.0`, origin: `${txid}_0` })
  })
})

describe('paintAfterCreateActionIssuance', () => {
  it('keeps each issued output paired with its own collectable name', () => {
    clearAppActivity()
    const address = PrivateKey.fromRandom().toAddress()
    const hex = p2pkhScriptHex(address)

    expect(
      paintAfterCreateActionIssuance(
        { address, chain: 'main' } as never,
        'https://mint.example',
        {
          labels: ['1sat', 'handcash-mint-studio', 'item'],
          outputs: [
            {
              satoshis: 1,
              basket: '1sat',
              lockingScript: hex,
              tags: ['name:Reference Robot'],
            },
            {
              satoshis: 1,
              basket: '1sat',
              lockingScript: hex,
              tags: ['name:Reference Token Icon'],
            },
          ],
        },
        { txid: TXID },
      ),
    ).toBe(2)

    expect(
      listRecentActivity()
        .filter((entry) => entry.txid === TXID)
        .map((entry) => entry.item?.name)
        .sort(),
    ).toEqual(['Reference Robot', 'Reference Token Icon'])
    clearAppActivity()
  })

  it('proves a self-mint from the package it just signed — no indexer walk', () => {
    clearAppActivity()
    resetProvenCacheForTests()
    const key = PrivateKey.fromRandom()
    const address = key.toAddress()
    const p2pkh = p2pkhScriptHex(address)

    const funding = new Transaction()
    funding.addOutput({ satoshis: 10_000, lockingScript: LockingScript.fromHex(p2pkh) })
    const mint = new Transaction()
    mint.addInput({
      sourceTransaction: funding,
      sourceOutputIndex: 0,
      unlockingScript: new UnlockingScript(),
    })
    mint.addOutput({
      satoshis: 1,
      lockingScript: LockingScript.fromHex(ORD_ENVELOPE + p2pkh),
    })
    mint.addOutput({ satoshis: 9_000, lockingScript: LockingScript.fromHex(p2pkh) })
    const beef = new Beef()
    const fundingEntry = beef.mergeRawTx(funding.toBinary())
    fundingEntry.bumpIndex = beef.mergeBump(
      new MerklePath(900_000, [
        [
          { offset: 0, hash: funding.id('hex'), txid: true },
          { offset: 1, duplicate: true },
        ],
      ]),
    )
    beef.mergeRawTx(mint.toBinary())
    const txid = mint.id('hex')

    const painted = paintAfterCreateActionIssuance(
      { address, chain: 'main' } as never,
      'https://mint.example',
      {
        labels: ['1sat', 'handcash-mint-studio', 'item'],
        outputs: [
          { satoshis: 1, basket: '1sat', lockingScript: ORD_ENVELOPE + p2pkh, tags: ['name:Fox'] },
          { satoshis: 9_000, lockingScript: p2pkh },
        ],
      },
      { txid, tx: beef.toBinaryAtomic(txid) },
    )

    expect(painted).toBe(1)
    expect(isItemProven(`${txid}.0`)).toBe(true)
    expect(getProvenVerdict(`${txid}.0`)).toMatchObject({
      tier: 'brc150',
      origin: `${txid}_0`,
      path: [`${txid}_0`],
    })
    clearAppActivity()
    resetProvenCacheForTests()
  })

  it('paints a self-mint locked to a BRC-29 derived child key named in customInstructions', () => {
    clearAppActivity()
    const key = PrivateKey.fromRandom()
    const identityKey = key.toPublicKey().toString()
    const derivationPrefix = 'mint-studio'
    const derivationSuffix = 'ladybug-01'
    const anyonePub = '0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798'
    const derived = new KeyDeriver('anyone').derivePublicKey(
      [2, '3241645161d8'],
      `${derivationPrefix} ${derivationSuffix}`,
      identityKey,
    )
    const derivedHex = ORD_ENVELOPE + p2pkhScriptHex(derived.toAddress())

    const painted = paintAfterCreateActionIssuance(
      { address: key.toAddress(), identityKey, rootKeyHex: key.toHex(), chain: 'main' } as never,
      'https://mint.example',
      {
        labels: ['1sat', 'mint-studio'],
        outputs: [
          {
            satoshis: 1,
            basket: '1sat',
            lockingScript: derivedHex,
            tags: ['ordinal', 'name:Golden Ladybug', 'app:mint-studio'],
            customInstructions: JSON.stringify({
              name: 'Golden Ladybug',
              app: 'mint-studio',
              derivationPrefix,
              derivationSuffix,
              senderIdentityKey: anyonePub,
            }),
          },
        ],
      },
      { txid: TXID },
    )

    expect(painted).toBe(1)
    expect(
      listRecentActivity()
        .filter((entry) => entry.txid === TXID)
        .map((entry) => entry.item?.name),
    ).toEqual(['Golden Ladybug'])
    clearAppActivity()
  })
})

const ORD_ENVELOPE = '0063036f726451' + '0a746578742f706c61696e' + '0002' + '6869' + '68'
