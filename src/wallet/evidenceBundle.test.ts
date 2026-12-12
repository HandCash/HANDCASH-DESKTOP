import {
  Beef,
  LockingScript,
  MerklePath,
  P2PKH,
  PrivateKey,
  Transaction,
  UnlockingScript,
} from '@bsv/sdk'
import { describe, expect, it } from 'vitest'
import { bytesToBase64 } from './base64Binary'
import {
  attestReputationBundle,
  buildAgentHandoverView,
  buildAgentOrderReconciliationView,
  buildAgentReceiptView,
  buildAgentReputationView,
  canonicalizeEvidenceJson,
  computeRemittanceDigest,
  countersignHandoverBundle,
  countersignReceiptBundle,
  createHandoverBundle,
  createReceiptBundle,
  createReputationBundle,
  EVIDENCE_MAX_BEEF_B64_CHARS,
  evidenceSigningPreimage,
  OrderReconciliationLedger,
  projectSelectiveReputationBundle,
  sha256Hex,
  signEvidencePreimage,
  verifyEvidenceSignature,
  verifyHandoverBundle,
  verifyReceiptBundle,
  verifySelectiveReputationBundle,
  type CommercialOrderExpectation,
} from './evidenceBundle'
import { rebuildProvenanceV2FromBeef } from './oneSatProvenance'

const ORD_ENVELOPE =
  '0063036f726451' + '0a746578742f706c61696e' + '0002' + '6869' + '68'

function makeParty() {
  const priv = PrivateKey.fromRandom()
  return {
    rootKeyHex: priv.toHex(),
    identityKey: priv.toPublicKey().toString().toLowerCase(),
    priv,
  }
}

function makeProvenOneSatTransfer() {
  const origin = new Transaction()
  origin.addInput({
    sourceTXID: '11'.repeat(32),
    sourceOutputIndex: 0,
    unlockingScript: new UnlockingScript(),
  })
  origin.addOutput({
    satoshis: 1,
    lockingScript: LockingScript.fromHex(`${ORD_ENVELOPE}51`),
  })
  const originTxid = origin.id('hex').toLowerCase()
  origin.merklePath = new MerklePath(900_000, [
    [
      { offset: 0, hash: originTxid, txid: true },
      { offset: 1, duplicate: true },
    ],
  ])

  const transfer = new Transaction()
  transfer.addInput({
    sourceTransaction: origin,
    sourceOutputIndex: 0,
    unlockingScript: UnlockingScript.fromHex('00'),
  })
  transfer.addOutput({
    satoshis: 1,
    lockingScript: new P2PKH().lock(PrivateKey.fromRandom().toAddress()),
  })
  const transferTxid = transfer.id('hex').toLowerCase()
  transfer.merklePath = new MerklePath(900_001, [
    [
      { offset: 0, hash: transferTxid, txid: true },
      { offset: 1, duplicate: true },
    ],
  ])

  const beef = new Beef()
  const originEntry = beef.mergeRawTx(origin.toBinary())
  originEntry.bumpIndex = beef.mergeBump(origin.merklePath)
  beef.mergeRawTx(transfer.toBinary())
  const beefB64 = bytesToBase64(beef.toBinaryAtomic(transferTxid))
  const provenance = rebuildProvenanceV2FromBeef(beef, `${transferTxid}_0`)
  if (!provenance) throw new Error('Expected valid BRC-150 provenance fixture')
  return {
    originOutpoint: `${originTxid}_0`,
    tipOutpoint: `${transferTxid}_0`,
    transferTxid,
    beefB64,
    provenance,
  }
}

describe('canonicalizeEvidenceJson & BRC-3/BRC-43 signatures', () => {
  it('produces identical canonical JSON regardless of key order and rejects non-finite numbers', () => {
    const a = canonicalizeEvidenceJson({ z: 1, a: { d: true, b: undefined, c: -0 } })
    const b = canonicalizeEvidenceJson({ a: { c: 0, d: true }, z: 1 })
    expect(a).toBe(b)
    expect(a).toBe('{"a":{"c":0,"d":true},"z":1}')
    expect(() => canonicalizeEvidenceJson({ x: Number.NaN })).toThrow()
    expect(() => canonicalizeEvidenceJson({ x: Number.POSITIVE_INFINITY })).toThrow()
  })

  it('signs and verifies in both direct identity and BRC-43 anyone-derivable modes', () => {
    const alice = makeParty()
    const preimage = evidenceSigningPreimage('receipt', { hello: 'world' })

    const idSig = signEvidencePreimage(preimage, {
      rootKeyHex: alice.rootKeyHex,
      role: 'initiator',
      mode: 'identity',
      signedAt: 1_700_000_000_000,
    })
    expect(
      verifyEvidenceSignature(idSig, preimage, {
        expectedIdentityKey: alice.identityKey,
        expectedRole: 'initiator',
      }).valid,
    ).toBe(true)

    const brc43Sig = signEvidencePreimage(preimage, {
      rootKeyHex: alice.rootKeyHex,
      role: 'initiator',
      mode: 'brc43',
      keyID: 'receipt:42',
      signedAt: 1_700_000_000_000,
    })
    expect(
      verifyEvidenceSignature(brc43Sig, preimage, {
        expectedIdentityKey: alice.identityKey,
        expectedKeyID: 'receipt:42',
      }).valid,
    ).toBe(true)

    // Tampering derivedPublicKey breaks the BRC-43 derivation check.
    const spoofed = {
      ...brc43Sig,
      signer: {
        ...brc43Sig.signer,
        derivedPublicKey: makeParty().identityKey,
      },
    } as typeof brc43Sig
    expect(verifyEvidenceSignature(spoofed, preimage).valid).toBe(false)
    expect(verifyEvidenceSignature(brc43Sig, `${preimage}!`).valid).toBe(false)
  })
})

describe('triple-entry receipt bundles', () => {
  it('separates single-signed proposals from countersigned settled receipts with BEEF + BRC-150', () => {
    const alice = makeParty()
    const bob = makeParty()
    const asset = makeProvenOneSatTransfer()

    const proposal = createReceiptBundle(
      {
        bundleId: 'rcpt-prop-1',
        createdAt: 1_700_000_000_000,
        initiatorIdentityKey: alice.identityKey,
        counterpartyIdentityKey: bob.identityKey,
        currency: 'BSV',
        satoshis: 25_000,
        outpoints: [],
        memo: 'Invoice #99',
        memoDigest: sha256Hex('Invoice #99'),
        settlement: { status: 'proposal' },
      },
      { rootKeyHex: alice.rootKeyHex },
    )

    const propCheck = verifyReceiptBundle(proposal)
    expect(propCheck.valid).toBe(true)
    expect(propCheck.countersigned).toBe(false)
    expect(propCheck.isSettled).toBe(false)
    expect(verifyReceiptBundle(proposal, { requireCountersigned: true }).valid).toBe(false)
    expect(verifyReceiptBundle(proposal, { requireSettled: true }).valid).toBe(false)

    const settled = createReceiptBundle(
      {
        bundleId: 'rcpt-1sat-1',
        createdAt: 1_700_000_000_500,
        initiatorIdentityKey: alice.identityKey,
        counterpartyIdentityKey: bob.identityKey,
        currency: '1sat',
        satoshis: 1,
        assetOrigin: asset.originOutpoint,
        outpoints: [asset.tipOutpoint],
        txid: asset.transferTxid,
        memo: 'Private note',
        memoDigest: sha256Hex('Private note'),
        settlement: {
          status: 'header-proven',
          txid: asset.transferTxid,
          height: 900_001,
          proofKind: { kind: 'headerProven', height: 900_001 },
        },
        beefB64: asset.beefB64,
        provenance: asset.provenance,
      },
      { rootKeyHex: alice.rootKeyHex },
    )

    const countersigned = countersignReceiptBundle(settled, { rootKeyHex: bob.rootKeyHex })
    const fullCheck = verifyReceiptBundle(countersigned, {
      requireCountersigned: true,
      requireSettled: true,
    })
    expect(fullCheck.valid).toBe(true)
    expect(fullCheck.countersigned).toBe(true)
    expect(fullCheck.isSettled).toBe(true)
    expect(fullCheck.beefValid).toBe(true)
    expect(fullCheck.provenanceValid).toBe(true)

    // Scoped AI-agent view strips BEEF, provenance, signatures, and memo by default.
    const agentView = buildAgentReceiptView(countersigned, {
      agentId: 'audit-bot',
      requireSettled: true,
    })
    expect(agentView.readOnly).toBe(true)
    expect(agentView.verified).toBe(true)
    expect(agentView.memo).toBeUndefined()
    expect(agentView.memoDigest).toBe(sha256Hex('Private note'))
    expect(JSON.stringify(agentView)).not.toContain(asset.beefB64)

    const withMemo = buildAgentReceiptView(countersigned, {
      agentId: 'audit-bot',
      allowMemo: true,
    })
    expect(withMemo.memo).toBe('Private note')
  })

  it('fails closed on tampering, wrong counterparty key, BEEF mismatch, and oversized BEEF', () => {
    const alice = makeParty()
    const bob = makeParty()
    const mallory = makeParty()
    const asset = makeProvenOneSatTransfer()

    const receipt = createReceiptBundle(
      {
        bundleId: 'rcpt-tamper',
        createdAt: 1_700_000_000_000,
        initiatorIdentityKey: alice.identityKey,
        counterpartyIdentityKey: bob.identityKey,
        currency: '1sat',
        satoshis: 1,
        assetOrigin: asset.originOutpoint,
        outpoints: [asset.tipOutpoint],
        txid: asset.transferTxid,
        settlement: {
          status: 'signed-unconfirmed',
          txid: asset.transferTxid,
          proofKind: { kind: 'unconfirmed', ancestry: 'bodies-complete' },
        },
        beefB64: asset.beefB64,
      },
      { rootKeyHex: alice.rootKeyHex },
    )

    expect(() => countersignReceiptBundle(receipt, { rootKeyHex: mallory.rootKeyHex })).toThrow()

    const tampered = {
      ...receipt,
      payload: { ...receipt.payload, satoshis: 999 },
    }
    const check = verifyReceiptBundle(tampered)
    expect(check.valid).toBe(false)
    expect(check.hashValid).toBe(false)
    expect(() => countersignReceiptBundle(tampered, { rootKeyHex: bob.rootKeyHex })).toThrow()

    expect(() =>
      createReceiptBundle(
        {
          ...receipt.payload,
          beefB64: 'A'.repeat(EVIDENCE_MAX_BEEF_B64_CHARS + 1),
        },
        { rootKeyHex: alice.rootKeyHex },
      ),
    ).toThrow(/size budget/)
  })
})

describe('handover evidence bundles', () => {
  it('verifies countersigned 1sat handover with BEEF + BRC-150 and projects agent view', () => {
    const grantor = makeParty()
    const grantee = makeParty()
    const asset = makeProvenOneSatTransfer()

    const handover = createHandoverBundle(
      {
        bundleId: 'ho-1',
        createdAt: 1_700_000_001_000,
        fromIdentityKey: grantor.identityKey,
        toIdentityKey: grantee.identityKey,
        assetKind: '1sat',
        assetOrigin: asset.originOutpoint,
        fromOutpoint: asset.originOutpoint,
        toOutpoint: asset.tipOutpoint,
        txid: asset.transferTxid,
        handoverReason: 'loan-start',
        settlement: {
          status: 'header-proven',
          txid: asset.transferTxid,
          height: 900_001,
          proofKind: { kind: 'headerProven', height: 900_001 },
        },
        beefB64: asset.beefB64,
        provenance: asset.provenance,
      },
      { rootKeyHex: grantor.rootKeyHex },
    )

    const signed = countersignHandoverBundle(handover, { rootKeyHex: grantee.rootKeyHex })
    const res = verifyHandoverBundle(signed, { requireCountersigned: true, requireSettled: true })
    expect(res.valid).toBe(true)
    expect(res.countersigned).toBe(true)
    expect(res.beefValid).toBe(true)
    expect(res.provenanceValid).toBe(true)

    const view = buildAgentHandoverView(signed, { agentId: 'loan-watcher', requireSettled: true })
    expect(view.readOnly).toBe(true)
    expect(view.verified).toBe(true)
    expect(view.handoverReason).toBe('loan-start')
    expect(JSON.stringify(view)).not.toContain(asset.beefB64)
  })
})

describe('selective reputation evidence bundles', () => {
  it('selectively discloses chosen claims without leaking hidden values or salts', () => {
    const subject = makeParty()
    const market = makeParty()

    const full = createReputationBundle({
      bundleId: 'rep-2026-q4',
      createdAt: 1_700_000_002_000,
      subjectIdentityKey: subject.identityKey,
      claims: [
        {
          key: 'completedLoans',
          value: 14,
          evidenceClass: 'settled',
          sourceBundleHashes: [sha256Hex('loan-1'), sha256Hex('loan-2')],
        },
        {
          key: 'onTimeReturnRateBps',
          value: 10_000,
          evidenceClass: 'settled',
        },
        {
          key: 'grossVolumeSats',
          value: 9_876_543,
          evidenceClass: 'settled',
        },
        {
          key: 'pendingOfferCount',
          value: 3,
          evidenceClass: 'proposal',
        },
      ],
      subjectSign: { rootKeyHex: subject.rootKeyHex },
    })

    const attested = attestReputationBundle(full, { rootKeyHex: market.rootKeyHex })
    const selective = projectSelectiveReputationBundle(attested, [
      'completedLoans',
      'onTimeReturnRateBps',
    ])

    // Hidden claim value and salt must not appear anywhere in the projected bundle.
    const serialized = JSON.stringify(selective)
    expect(serialized).not.toContain('9876543')
    expect(serialized).not.toContain(full.claims.find((c) => c.key === 'grossVolumeSats')!.saltHex)

    const check = verifySelectiveReputationBundle(selective, {
      requireAttester: market.identityKey,
      requireSettledOnly: true,
    })
    expect(check.valid).toBe(true)
    expect(check.claimsRootValid).toBe(true)
    expect(check.subjectValid).toBe(true)
    expect(check.validAttesters).toEqual([market.identityKey])
    expect(check.disclosedKeys).toEqual(['completedLoans', 'onTimeReturnRateBps'])
    expect(check.allDisclosedSettled).toBe(true)

    // Tampering a disclosed value breaks its salted commitment.
    const forged = {
      ...selective,
      disclosed: selective.disclosed.map((c) =>
        c.key === 'completedLoans' ? { ...c, value: 999 } : c,
      ),
    }
    expect(verifySelectiveReputationBundle(forged).valid).toBe(false)

    // Disclosing a proposal claim fails requireSettledOnly (anti-inflation).
    const withProposal = projectSelectiveReputationBundle(attested, [
      'completedLoans',
      'pendingOfferCount',
    ])
    expect(verifySelectiveReputationBundle(withProposal).valid).toBe(true)
    expect(
      verifySelectiveReputationBundle(withProposal, { requireSettledOnly: true }).valid,
    ).toBe(false)

    // Unknown claim key fails closed.
    expect(() => projectSelectiveReputationBundle(attested, ['nonexistent'])).toThrow()

    // Scoped agent view filters keys and strips all salts.
    const agentRep = buildAgentReputationView(selective, {
      agentId: 'risk-scorer',
      allowedReputationKeys: ['onTimeReturnRateBps'],
      requireSettled: true,
    })
    expect(agentRep.readOnly).toBe(true)
    expect(agentRep.verified).toBe(true)
    expect(agentRep.claims).toEqual([
      { key: 'onTimeReturnRateBps', value: 10_000, evidenceClass: 'settled' },
    ])
    expect(agentRep.hiddenClaimCount).toBe(3)
    for (const c of selective.disclosed) {
      expect(JSON.stringify(agentRep)).not.toContain(c.saltHex)
    }
  })
})

function makePaymentBeef(outputs: Array<{ satoshis: number; lockingScriptHex: string }>, saltByte: number) {
  const tx = new Transaction()
  tx.addInput({
    sourceTXID: saltByte.toString(16).padStart(2, '0').repeat(32),
    sourceOutputIndex: 0,
    unlockingScript: new UnlockingScript(),
  })
  for (const out of outputs) {
    tx.addOutput({
      satoshis: out.satoshis,
      lockingScript: LockingScript.fromHex(out.lockingScriptHex),
    })
  }
  const txid = tx.id('hex').toLowerCase()
  tx.merklePath = new MerklePath(910_000, [
    [
      { offset: 0, hash: txid, txid: true },
      { offset: 1, duplicate: true },
    ],
  ])
  const beef = new Beef()
  const entry = beef.mergeRawTx(tx.toBinary())
  entry.bumpIndex = beef.mergeBump(tx.merklePath)
  return {
    txid,
    beefB64: bytesToBase64(beef.toBinaryAtomic(txid)),
  }
}

describe('commercial-order reconciliation & duplicate-receipt guards', () => {
  it('rejects duplicate outpoints inside one receipt so one UTXO is never double-counted', () => {
    const buyer = makeParty()
    const merchant = makeParty()
    const scriptHex = new P2PKH().lock(merchant.priv.toAddress()).toHex()
    const pay = makePaymentBeef([{ satoshis: 5_000, lockingScriptHex: scriptHex }], 0x21)

    expect(() =>
      createReceiptBundle(
        {
          bundleId: 'rcpt-dup-op',
          createdAt: 1_700_000_000_000,
          initiatorIdentityKey: buyer.identityKey,
          counterpartyIdentityKey: merchant.identityKey,
          currency: 'BSV',
          satoshis: 10_000,
          outpoints: [`${pay.txid}_0`, `${pay.txid}_0`],
          txid: pay.txid,
          settlement: {
            status: 'header-proven',
            txid: pay.txid,
            height: 910_000,
            proofKind: { kind: 'headerProven', height: 910_000 },
          },
          beefB64: pay.beefB64,
        },
        { rootKeyHex: buyer.rootKeyHex },
      ),
    ).toThrow(/duplicate outpoints/i)
  })

  it('handles repeated delivery (bundle hash, outpoint, remittance) and catches third-party resends to a previously used script', () => {
    const buyer = makeParty()
    const thirdParty = makeParty()
    const merchant = makeParty()
    const orderScript = new P2PKH().lock(PrivateKey.fromRandom().toAddress()).toHex()
    const order2Script = new P2PKH().lock(PrivateKey.fromRandom().toAddress()).toHex()
    const ledger = new OrderReconciliationLedger()

    const order1: CommercialOrderExpectation = {
      orderId: 'ord-100',
      expectedPayeeIdentityKey: merchant.identityKey,
      currency: 'BSV',
      expectedSatoshis: 10_000,
      expectedLockingScriptHex: orderScript,
      createdAt: 1_700_000_000_000,
      expiresAt: 1_700_000_600_000,
    }

    const pay1 = makePaymentBeef([{ satoshis: 10_000, lockingScriptHex: orderScript }], 0x31)
    const remitDigest1 = computeRemittanceDigest({
      senderIdentityKey: buyer.identityKey,
      derivationPrefix: 'ord100-prefix',
      derivationSuffix: 'ord100-suffix',
    })

    const receipt1 = createReceiptBundle(
      {
        bundleId: 'rcpt-ord-100',
        orderId: 'ord-100',
        createdAt: 1_700_000_010_000,
        initiatorIdentityKey: buyer.identityKey,
        counterpartyIdentityKey: merchant.identityKey,
        currency: 'BSV',
        satoshis: 10_000,
        outpoints: [`${pay1.txid}_0`],
        txid: pay1.txid,
        remittanceDigest: remitDigest1,
        lockingScriptHex: orderScript,
        settlement: {
          status: 'header-proven',
          txid: pay1.txid,
          height: 910_000,
          proofKind: { kind: 'headerProven', height: 910_000 },
        },
        beefB64: pay1.beefB64,
      },
      { rootKeyHex: buyer.rootKeyHex },
    )

    // 1. Initial exact settled payment fulfills ord-100.
    const first = ledger.reconcile(receipt1, order1)
    expect(first).toEqual({
      status: 'fulfilled',
      fulfillsOrder: true,
      isDuplicate: false,
      isAdditionalOrder: false,
      requiresRefundOrCredit: false,
      paidSatoshis: 10_000,
      expectedSatoshis: 10_000,
    })
    expect(ledger.isOrderFulfilled('ord-100')).toBe(true)
    expect(ledger.isScriptConsumed(orderScript)).toBe(true)

    // 2a. Exact replay of the same receipt bundle -> idempotent duplicate-delivery.
    const replayBundle = ledger.reconcile(receipt1, order1)
    expect(replayBundle).toMatchObject({
      status: 'duplicate-delivery',
      fulfillsOrder: false,
      isDuplicate: true,
      isAdditionalOrder: false,
      requiresRefundOrCredit: false,
      duplicateKind: 'bundle-hash',
      originalOrderId: 'ord-100',
    })

    // 2b. Re-wrapped receipt citing the already-consumed outpoint -> duplicate-delivery.
    const replayOutpointReceipt = createReceiptBundle(
      {
        ...receipt1.payload,
        bundleId: 'rcpt-ord-100-redelivery',
        remittanceDigest: undefined,
      },
      { rootKeyHex: buyer.rootKeyHex },
    )
    expect(ledger.reconcile(replayOutpointReceipt, order1)).toMatchObject({
      status: 'duplicate-delivery',
      fulfillsOrder: false,
      isAdditionalOrder: false,
      duplicateKind: 'consumed-outpoint',
      originalOrderId: 'ord-100',
    })

    // 2c. Repeated BRC-29 remittance delivery (even with a different tx/bundle) -> duplicate-delivery.
    const payOther = makePaymentBeef([{ satoshis: 10_000, lockingScriptHex: order2Script }], 0x32)
    const repeatedRemitReceipt = createReceiptBundle(
      {
        bundleId: 'rcpt-remit-replay',
        orderId: 'ord-200',
        createdAt: 1_700_000_020_000,
        initiatorIdentityKey: buyer.identityKey,
        counterpartyIdentityKey: merchant.identityKey,
        currency: 'BSV',
        satoshis: 10_000,
        outpoints: [`${payOther.txid}_0`],
        txid: payOther.txid,
        remittanceDigest: remitDigest1,
        lockingScriptHex: order2Script,
        settlement: {
          status: 'header-proven',
          txid: payOther.txid,
          height: 910_000,
          proofKind: { kind: 'headerProven', height: 910_000 },
        },
        beefB64: payOther.beefB64,
      },
      { rootKeyHex: buyer.rootKeyHex },
    )
    expect(
      ledger.reconcile(repeatedRemitReceipt, {
        ...order1,
        orderId: 'ord-200',
        expectedLockingScriptHex: order2Script,
      }),
    ).toMatchObject({
      status: 'duplicate-delivery',
      fulfillsOrder: false,
      isAdditionalOrder: false,
      duplicateKind: 'repeated-remittance',
      originalOrderId: 'ord-100',
    })

    // 3. Third-party resend with a brand-new txid paying the previously used orderScript!
    // Even when tested against a brand-new orderId, it must NEVER become a second fulfilled order.
    const thirdPartyResend = makePaymentBeef([{ satoshis: 10_000, lockingScriptHex: orderScript }], 0x33)
    const thirdPartyReceipt = createReceiptBundle(
      {
        bundleId: 'rcpt-third-party-resend',
        orderId: 'ord-new-accident',
        createdAt: 1_700_000_030_000,
        initiatorIdentityKey: thirdParty.identityKey,
        counterpartyIdentityKey: merchant.identityKey,
        currency: 'BSV',
        satoshis: 10_000,
        outpoints: [`${thirdPartyResend.txid}_0`],
        txid: thirdPartyResend.txid,
        settlement: {
          status: 'header-proven',
          txid: thirdPartyResend.txid,
          height: 910_001,
          proofKind: { kind: 'headerProven', height: 910_001 },
        },
        beefB64: thirdPartyResend.beefB64,
      },
      { rootKeyHex: thirdParty.rootKeyHex },
    )
    const resendOutcome = ledger.reconcile(thirdPartyReceipt, {
      ...order1,
      orderId: 'ord-new-accident',
      expectedLockingScriptHex: undefined,
    })
    expect(resendOutcome).toMatchObject({
      status: 'unexpected-duplicate-payment',
      fulfillsOrder: false,
      isDuplicate: true,
      isAdditionalOrder: false,
      requiresRefundOrCredit: true,
      duplicateKind: 'reused-script-resend',
      originalOrderId: 'ord-100',
      paidSatoshis: 10_000,
    })
    expect(ledger.isOrderFulfilled('ord-new-accident')).toBe(false)

    // 4. Second fresh tx paying an already-fulfilled orderId (even with a different script).
    const secondPayForOrd1 = makePaymentBeef([{ satoshis: 10_000, lockingScriptHex: order2Script }], 0x34)
    const secondReceiptForOrd1 = createReceiptBundle(
      {
        bundleId: 'rcpt-second-pay-ord-100',
        orderId: 'ord-100',
        createdAt: 1_700_000_040_000,
        initiatorIdentityKey: buyer.identityKey,
        counterpartyIdentityKey: merchant.identityKey,
        currency: 'BSV',
        satoshis: 10_000,
        outpoints: [`${secondPayForOrd1.txid}_0`],
        txid: secondPayForOrd1.txid,
        settlement: {
          status: 'header-proven',
          txid: secondPayForOrd1.txid,
          height: 910_002,
          proofKind: { kind: 'headerProven', height: 910_002 },
        },
        beefB64: secondPayForOrd1.beefB64,
      },
      { rootKeyHex: buyer.rootKeyHex },
    )
    expect(
      ledger.reconcile(secondReceiptForOrd1, { ...order1, expectedLockingScriptHex: order2Script }),
    ).toMatchObject({
      status: 'unexpected-duplicate-payment',
      fulfillsOrder: false,
      isAdditionalOrder: false,
      requiresRefundOrCredit: true,
      duplicateKind: 'order-already-fulfilled',
      originalOrderId: 'ord-100',
    })
  })

  it('flags a second output on the same tx paying the same script so it is never a second order', () => {
    const buyer = makeParty()
    const merchant = makeParty()
    const scriptHex = new P2PKH().lock(PrivateKey.fromRandom().toAddress()).toHex()
    const ledger = new OrderReconciliationLedger()

    // Single tx pays 10_000 sats TWICE to the exact same order script (vout 0 and vout 1).
    const twoOutTx = makePaymentBeef(
      [
        { satoshis: 10_000, lockingScriptHex: scriptHex },
        { satoshis: 10_000, lockingScriptHex: scriptHex },
      ],
      0x41,
    )
    const receiptVout0 = createReceiptBundle(
      {
        bundleId: 'rcpt-two-out-0',
        orderId: 'ord-two-out',
        createdAt: 1_700_000_010_000,
        initiatorIdentityKey: buyer.identityKey,
        counterpartyIdentityKey: merchant.identityKey,
        currency: 'BSV',
        satoshis: 10_000,
        outpoints: [`${twoOutTx.txid}_0`],
        txid: twoOutTx.txid,
        lockingScriptHex: scriptHex,
        settlement: {
          status: 'header-proven',
          txid: twoOutTx.txid,
          height: 910_000,
          proofKind: { kind: 'headerProven', height: 910_000 },
        },
        beefB64: twoOutTx.beefB64,
      },
      { rootKeyHex: buyer.rootKeyHex },
    )

    const order: CommercialOrderExpectation = {
      orderId: 'ord-two-out',
      expectedPayeeIdentityKey: merchant.identityKey,
      currency: 'BSV',
      expectedSatoshis: 10_000,
      expectedLockingScriptHex: scriptHex,
      createdAt: 1_700_000_000_000,
      expiresAt: 1_700_000_600_000,
    }

    // Default strict policy flags the extra output on the same tx immediately.
    const strictOutcome = ledger.reconcile(receiptVout0, order)
    expect(strictOutcome).toMatchObject({
      status: 'unexpected-duplicate-payment',
      fulfillsOrder: false,
      isAdditionalOrder: false,
      requiresRefundOrCredit: true,
      duplicateKind: 'extra-output-on-same-tx',
      paidSatoshis: 20_000,
    })

    // Even if a caller accepts vout 0 on ord-two-out, vout 1 can NEVER fulfill a second order.
    const permissiveLedger = new OrderReconciliationLedger()
    expect(
      permissiveLedger.reconcile(receiptVout0, { ...order, rejectUnexpectedExtraOutputs: false }),
    ).toMatchObject({ status: 'fulfilled', fulfillsOrder: true, isAdditionalOrder: false })

    const receiptVout1 = createReceiptBundle(
      {
        ...receiptVout0.payload,
        bundleId: 'rcpt-two-out-1',
        orderId: 'ord-second-attempt',
        outpoints: [`${twoOutTx.txid}_1`],
      },
      { rootKeyHex: buyer.rootKeyHex },
    )
    expect(
      permissiveLedger.reconcile(receiptVout1, {
        ...order,
        orderId: 'ord-second-attempt',
        expectedLockingScriptHex: undefined,
      }),
    ).toMatchObject({
      status: 'unexpected-duplicate-payment',
      fulfillsOrder: false,
      isAdditionalOrder: false,
      duplicateKind: 'reused-script-resend',
      originalOrderId: 'ord-two-out',
    })
    expect(permissiveLedger.isOrderFulfilled('ord-second-attempt')).toBe(false)
  })

  it('reconciles underpayment, overpayment (both policies), expiry, and unsettled-to-settled promotion', () => {
    const buyer = makeParty()
    const merchant = makeParty()
    const ledger = new OrderReconciliationLedger()

    // 1. Underpayment: never fulfills order, tracks shortfall and cumulative partials.
    const underScript = new P2PKH().lock(PrivateKey.fromRandom().toAddress()).toHex()
    const underOrder: CommercialOrderExpectation = {
      orderId: 'ord-under',
      expectedPayeeIdentityKey: merchant.identityKey,
      currency: 'BSV',
      expectedSatoshis: 10_000,
      expectedLockingScriptHex: underScript,
      createdAt: 1_700_000_000_000,
      expiresAt: 1_700_000_600_000,
    }
    const underPay1 = makePaymentBeef([{ satoshis: 6_000, lockingScriptHex: underScript }], 0x51)
    const underRcpt1 = createReceiptBundle(
      {
        bundleId: 'rcpt-under-1',
        orderId: 'ord-under',
        createdAt: 1_700_000_010_000,
        initiatorIdentityKey: buyer.identityKey,
        counterpartyIdentityKey: merchant.identityKey,
        currency: 'BSV',
        satoshis: 6_000,
        outpoints: [`${underPay1.txid}_0`],
        txid: underPay1.txid,
        settlement: {
          status: 'header-proven',
          txid: underPay1.txid,
          height: 910_000,
          proofKind: { kind: 'headerProven', height: 910_000 },
        },
        beefB64: underPay1.beefB64,
      },
      { rootKeyHex: buyer.rootKeyHex },
    )
    expect(ledger.reconcile(underRcpt1, underOrder)).toEqual({
      status: 'underpaid',
      fulfillsOrder: false,
      isDuplicate: false,
      isAdditionalOrder: false,
      requiresRefundOrCredit: true,
      paidSatoshis: 6_000,
      expectedSatoshis: 10_000,
      shortfallSatoshis: 4_000,
      cumulativePaidSatoshis: 6_000,
    })
    expect(ledger.isOrderFulfilled('ord-under')).toBe(false)
    expect(ledger.getPartialSatoshis('ord-under')).toBe(6_000)

    // Second underpaid tx still does not create a fulfilled order.
    const underPay2 = makePaymentBeef([{ satoshis: 3_000, lockingScriptHex: underScript }], 0x52)
    const underRcpt2 = createReceiptBundle(
      {
        ...underRcpt1.payload,
        bundleId: 'rcpt-under-2',
        satoshis: 3_000,
        outpoints: [`${underPay2.txid}_0`],
        txid: underPay2.txid,
        settlement: {
          status: 'header-proven',
          txid: underPay2.txid,
          height: 910_001,
          proofKind: { kind: 'headerProven', height: 910_001 },
        },
        beefB64: underPay2.beefB64,
      },
      { rootKeyHex: buyer.rootKeyHex },
    )
    expect(ledger.reconcile(underRcpt2, underOrder)).toMatchObject({
      status: 'underpaid',
      fulfillsOrder: false,
      isAdditionalOrder: false,
      shortfallSatoshis: 7_000,
      cumulativePaidSatoshis: 9_000,
    })
    expect(ledger.isOrderFulfilled('ord-under')).toBe(false)

    // 2. Overpayment: accept-with-excess-credit vs reject-overpayment.
    const overScript1 = new P2PKH().lock(PrivateKey.fromRandom().toAddress()).toHex()
    const overPay1 = makePaymentBeef([{ satoshis: 12_500, lockingScriptHex: overScript1 }], 0x53)
    const overRcpt1 = createReceiptBundle(
      {
        bundleId: 'rcpt-over-1',
        orderId: 'ord-over-accept',
        createdAt: 1_700_000_010_000,
        initiatorIdentityKey: buyer.identityKey,
        counterpartyIdentityKey: merchant.identityKey,
        currency: 'BSV',
        satoshis: 12_500,
        outpoints: [`${overPay1.txid}_0`],
        txid: overPay1.txid,
        settlement: {
          status: 'header-proven',
          txid: overPay1.txid,
          height: 910_000,
          proofKind: { kind: 'headerProven', height: 910_000 },
        },
        beefB64: overPay1.beefB64,
      },
      { rootKeyHex: buyer.rootKeyHex },
    )
    const overAccepted = ledger.reconcile(overRcpt1, {
      ...underOrder,
      orderId: 'ord-over-accept',
      expectedLockingScriptHex: overScript1,
      overpaymentPolicy: 'accept-with-excess-credit',
    })
    expect(overAccepted).toEqual({
      status: 'overpaid',
      fulfillsOrder: true,
      isDuplicate: false,
      isAdditionalOrder: false,
      requiresRefundOrCredit: true,
      paidSatoshis: 12_500,
      expectedSatoshis: 10_000,
      excessSatoshis: 2_500,
      policy: 'accept-with-excess-credit',
    })
    expect(ledger.isOrderFulfilled('ord-over-accept')).toBe(true)

    const overScript2 = new P2PKH().lock(PrivateKey.fromRandom().toAddress()).toHex()
    const overPay2 = makePaymentBeef([{ satoshis: 12_500, lockingScriptHex: overScript2 }], 0x54)
    const overRcpt2 = createReceiptBundle(
      {
        ...overRcpt1.payload,
        bundleId: 'rcpt-over-2',
        orderId: 'ord-over-reject',
        outpoints: [`${overPay2.txid}_0`],
        txid: overPay2.txid,
        settlement: {
          status: 'header-proven',
          txid: overPay2.txid,
          height: 910_000,
          proofKind: { kind: 'headerProven', height: 910_000 },
        },
        beefB64: overPay2.beefB64,
      },
      { rootKeyHex: buyer.rootKeyHex },
    )
    expect(
      ledger.reconcile(overRcpt2, {
        ...underOrder,
        orderId: 'ord-over-reject',
        expectedLockingScriptHex: overScript2,
        overpaymentPolicy: 'reject-overpayment',
      }),
    ).toMatchObject({
      status: 'overpaid',
      fulfillsOrder: false,
      isAdditionalOrder: false,
      requiresRefundOrCredit: true,
      excessSatoshis: 2_500,
    })
    expect(ledger.isOrderFulfilled('ord-over-reject')).toBe(false)

    // 3. Expired exact payment: never fulfills order, flags refund/credit, and replays idempotently.
    const expScript = new P2PKH().lock(PrivateKey.fromRandom().toAddress()).toHex()
    const expPay = makePaymentBeef([{ satoshis: 10_000, lockingScriptHex: expScript }], 0x55)
    const expRcpt = createReceiptBundle(
      {
        bundleId: 'rcpt-expired',
        orderId: 'ord-expired',
        createdAt: 1_700_000_900_000,
        initiatorIdentityKey: buyer.identityKey,
        counterpartyIdentityKey: merchant.identityKey,
        currency: 'BSV',
        satoshis: 10_000,
        outpoints: [`${expPay.txid}_0`],
        txid: expPay.txid,
        settlement: {
          status: 'header-proven',
          txid: expPay.txid,
          height: 910_000,
          proofKind: { kind: 'headerProven', height: 910_000 },
        },
        beefB64: expPay.beefB64,
      },
      { rootKeyHex: buyer.rootKeyHex },
    )
    const expOrder: CommercialOrderExpectation = {
      ...underOrder,
      orderId: 'ord-expired',
      expectedLockingScriptHex: expScript,
    }
    const expiredOut = ledger.reconcile(expRcpt, expOrder)
    expect(expiredOut).toEqual({
      status: 'expired',
      fulfillsOrder: false,
      isDuplicate: false,
      isAdditionalOrder: false,
      requiresRefundOrCredit: true,
      paidSatoshis: 10_000,
      expiresAt: 1_700_000_600_000,
      observedAt: 1_700_000_900_000,
    })
    expect(ledger.isOrderFulfilled('ord-expired')).toBe(false)
    expect(ledger.reconcile(expRcpt, expOrder).status).toBe('duplicate-delivery')

    // 4. Unconfirmed receipt is rejected without consuming outpoint; later header-proven receipt fulfills.
    const promoScript = new P2PKH().lock(PrivateKey.fromRandom().toAddress()).toHex()
    const promoPay = makePaymentBeef([{ satoshis: 10_000, lockingScriptHex: promoScript }], 0x56)
    const promoOrder: CommercialOrderExpectation = {
      ...underOrder,
      orderId: 'ord-promote',
      expectedLockingScriptHex: promoScript,
    }
    const unconfRcpt = createReceiptBundle(
      {
        bundleId: 'rcpt-promo-unconf',
        orderId: 'ord-promote',
        createdAt: 1_700_000_050_000,
        initiatorIdentityKey: buyer.identityKey,
        counterpartyIdentityKey: merchant.identityKey,
        currency: 'BSV',
        satoshis: 10_000,
        outpoints: [`${promoPay.txid}_0`],
        txid: promoPay.txid,
        settlement: {
          status: 'signed-unconfirmed',
          txid: promoPay.txid,
          proofKind: { kind: 'unconfirmed', ancestry: 'bodies-complete' },
        },
        beefB64: promoPay.beefB64,
      },
      { rootKeyHex: buyer.rootKeyHex },
    )
    expect(ledger.reconcile(unconfRcpt, promoOrder)).toMatchObject({
      status: 'rejected',
      fulfillsOrder: false,
      reason: 'not-settled',
    })

    const settledRcpt = createReceiptBundle(
      {
        ...unconfRcpt.payload,
        bundleId: 'rcpt-promo-settled',
        settlement: {
          status: 'header-proven',
          txid: promoPay.txid,
          height: 910_005,
          proofKind: { kind: 'headerProven', height: 910_005 },
        },
      },
      { rootKeyHex: buyer.rootKeyHex },
    )
    const promoted = ledger.reconcile(settledRcpt, promoOrder)
    expect(promoted).toMatchObject({ status: 'fulfilled', fulfillsOrder: true, isAdditionalOrder: false })

    const agentView = buildAgentOrderReconciliationView(
      overAccepted,
      'ord-over-accept',
      overRcpt1.bundleHash,
      'merchant-bot',
    )
    expect(agentView.readOnly).toBe(true)
    expect(agentView.outcome.status).toBe('overpaid')
    expect(agentView.outcome.isAdditionalOrder).toBe(false)
  })
})
