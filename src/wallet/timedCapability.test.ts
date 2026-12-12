import { LockingScript, P2PKH, PrivateKey, Transaction, UnlockingScript } from '@bsv/sdk'
import { describe, expect, it } from 'vitest'
import { brc29PrivateKey, selfBrc29Output } from './brc29Keys'
import {
  acceptTimedCapabilityProposal,
  attachFeeToPreparedReturnTx,
  buildAgentCapabilityView,
  classifyLockTimeKind,
  createTimedCapabilityProposal,
  evaluateCapabilityStatus,
  FINAL_SEQUENCE,
  isReturnTxMature,
  LOCKTIME_TIMESTAMP_THRESHOLD,
  NON_FINAL_SEQUENCE,
  prepareTimedReturnTx,
  validatePreparedReturnTx,
  validateTimedCapabilityDescriptor,
  verifyTimedCapability,
  type TimedCapabilityDescriptor,
} from './timedCapability'
import { inputScriptValid } from './txInputs'

function makeWalletParty() {
  const priv = PrivateKey.fromRandom()
  return {
    priv,
    rootKeyHex: priv.toHex(),
    identityKey: priv.toPublicKey().toString().toLowerCase(),
  }
}

function makeFundingTx(lockingScript: LockingScript, satoshis: number): Transaction {
  const tx = new Transaction()
  tx.addInput({
    sourceTXID: 'aa'.repeat(32),
    sourceOutputIndex: 0,
    unlockingScript: new UnlockingScript(),
  })
  tx.addOutput({ satoshis, lockingScript })
  return tx
}

describe('classifyLockTimeKind & descriptor validation', () => {
  it('enforces Bitcoin nLockTime consensus split and window bounds', () => {
    expect(classifyLockTimeKind(0)).toBeNull()
    expect(classifyLockTimeKind(-1)).toBeNull()
    expect(classifyLockTimeKind(950_000)).toBe('block-height')
    expect(classifyLockTimeKind(LOCKTIME_TIMESTAMP_THRESHOLD - 1)).toBe('block-height')
    expect(classifyLockTimeKind(LOCKTIME_TIMESTAMP_THRESHOLD)).toBe('unix-seconds')
    expect(classifyLockTimeKind(1_800_000_000)).toBe('unix-seconds')

    const grantor = makeWalletParty()
    const grantee = makeWalletParty()
    const returnLock = new P2PKH().lock(grantor.priv.toAddress()).toHex()

    const bad: TimedCapabilityDescriptor = {
      v: 1,
      capabilityId: 'cap-bad',
      assetOrigin: `${'11'.repeat(32)}_0`,
      loanOutpoint: null,
      grantorIdentityKey: grantor.identityKey,
      granteeIdentityKey: grantee.identityKey,
      scopes: ['display'],
      validFrom: 950_100,
      returnAt: 950_000,
      lockTimeKind: 'unix-seconds',
      returnLockingScriptHex: returnLock,
      enforcementMode: 'cooperative-return',
      returnFeeMode: 'sighash-single-anyonecanpay',
      createdAt: 1_700_000_000_000,
    }
    const check = validateTimedCapabilityDescriptor(bad)
    expect(check.valid).toBe(false)
    expect(check.errors.some((e) => e.includes('unix-seconds'))).toBe(true)
    expect(check.errors.some((e) => e.includes('validFrom'))).toBe(true)
  })
})

describe('prepared nLockTime return transactions (real Bitcoin Script + BRC-29)', () => {
  it('prepares a SIGHASH_SINGLE|ANYONECANPAY return tx and lets the grantor attach fees without grantee key', async () => {
    const grantor = makeWalletParty()
    const grantee = makeWalletParty()

    // Loaned 1-sat output locked to grantee's BRC-29 child key.
    const loanRemittance = {
      derivationPrefix: 'loanPrefix01',
      derivationSuffix: 'loanSuffix01',
      senderIdentityKey: grantor.identityKey,
    }
    const granteeLoanKey = brc29PrivateKey(grantee.priv, loanRemittance)
    const loanSourceTx = makeFundingTx(new P2PKH().lock(granteeLoanKey.toAddress()), 1)
    const loanTxid = loanSourceTx.id('hex').toLowerCase()
    const loanOutpoint = `${loanTxid}_0`

    // Grantor's fresh BRC-29 return locking script.
    const grantorReturnOut = selfBrc29Output(grantor)
    const returnLockHex = new P2PKH().lock(grantorReturnOut.address).toHex()

    const descriptor: TimedCapabilityDescriptor = {
      v: 1,
      capabilityId: 'loan-fox-42',
      assetOrigin: `${'22'.repeat(32)}_0`,
      loanOutpoint,
      grantorIdentityKey: grantor.identityKey,
      granteeIdentityKey: grantee.identityKey,
      scopes: ['display', 'use-in-game'],
      validFrom: 950_000,
      returnAt: 951_000,
      lockTimeKind: 'block-height',
      returnLockingScriptHex: returnLockHex,
      enforcementMode: 'cooperative-return',
      returnFeeMode: 'sighash-single-anyonecanpay',
      createdAt: 1_700_000_000_000,
    }

    const proposal = createTimedCapabilityProposal(descriptor, {
      rootKeyHex: grantor.rootKeyHex,
    })
    expect(verifyTimedCapability(proposal).mutuallyAgreed).toBe(false)

    const agreed = acceptTimedCapabilityProposal(proposal, {
      rootKeyHex: grantee.rootKeyHex,
    })
    expect(verifyTimedCapability(agreed).mutuallyAgreed).toBe(true)

    // Grantee prepares the nLockTime return tx at loan start.
    const prepared = await prepareTimedReturnTx({
      capability: agreed,
      loanSourceTx,
      loanVout: 0,
      granteePrivateKey: granteeLoanKey,
      preparedAt: 1_700_000_001_000,
    })

    const validation = validatePreparedReturnTx({
      prepared,
      capability: agreed,
      loanSourceTx,
    })
    expect(validation.valid).toBe(true)
    expect(validation.lockTimeValid).toBe(true)
    expect(validation.sequenceEnforcesLockTime).toBe(true)
    expect(validation.outpointMatches).toBe(true)
    expect(validation.returnOutputMatches).toBe(true)
    expect(validation.scriptChecked).toBe(true)
    expect(validation.scriptValid).toBe(true)

    // At maturity, grantor attaches their own fee UTXO WITHOUT grantee's key.
    const grantorFeeKey = selfBrc29Output(grantor)
    const feeSourceTx = makeFundingTx(new P2PKH().lock(grantorFeeKey.address), 500)
    const changeLockHex = new P2PKH().lock(selfBrc29Output(grantor).address).toHex()

    const finalized = await attachFeeToPreparedReturnTx({
      prepared,
      loanSourceTx,
      loanVout: 0,
      feeSourceTx,
      feeVout: 0,
      feePrivateKey: grantorFeeKey.key,
      changeLockingScriptHex: changeLockHex,
      feeSatoshis: 10,
    })

    expect(finalized.tx.lockTime).toBe(951_000)
    expect(finalized.tx.inputs[0]!.sequence).toBe(NON_FINAL_SEQUENCE)
    expect(finalized.tx.outputs[0]!.satoshis).toBe(1)
    expect(finalized.tx.outputs[0]!.lockingScript.toHex().toLowerCase()).toBe(returnLockHex.toLowerCase())
    expect(finalized.tx.outputs[1]!.satoshis).toBe(490)
    expect(inputScriptValid(finalized.tx, 0)).toBe(true)
    expect(inputScriptValid(finalized.tx, 1)).toBe(true)
  })

  it('rejects final sequences (0xffffffff), tampered lockTime, wrong return script, and bad signatures', async () => {
    const grantor = makeWalletParty()
    const grantee = makeWalletParty()
    const wrongKey = PrivateKey.fromRandom()

    const loanSourceTx = makeFundingTx(new P2PKH().lock(grantee.priv.toAddress()), 1)
    const loanOutpoint = `${loanSourceTx.id('hex').toLowerCase()}_0`
    const returnLockHex = new P2PKH().lock(grantor.priv.toAddress()).toHex()

    const agreed = acceptTimedCapabilityProposal(
      createTimedCapabilityProposal(
        {
          v: 1,
          capabilityId: 'loan-strict-1',
          assetOrigin: `${'33'.repeat(32)}_0`,
          loanOutpoint,
          grantorIdentityKey: grantor.identityKey,
          granteeIdentityKey: grantee.identityKey,
          scopes: ['display'],
          validFrom: 1_800_000_000,
          returnAt: 1_800_086_400,
          lockTimeKind: 'unix-seconds',
          returnLockingScriptHex: returnLockHex,
          enforcementMode: 'multisig-refund',
          returnFeeMode: 'sighash-single-anyonecanpay',
          createdAt: 1_700_000_000_000,
        },
        { rootKeyHex: grantor.rootKeyHex },
      ),
      { rootKeyHex: grantee.rootKeyHex },
    )

    const prepared = await prepareTimedReturnTx({
      capability: agreed,
      loanSourceTx,
      loanVout: 0,
      granteePrivateKey: grantee.priv,
    })

    // 1. Mutate sequence to 0xffffffff (disables nLockTime in Bitcoin consensus).
    const finalSeqTx = Transaction.fromHex(prepared.rawTxHex)
    finalSeqTx.inputs[0]!.sequence = FINAL_SEQUENCE
    const badSeqRes = validatePreparedReturnTx({
      prepared: { ...prepared, rawTxHex: finalSeqTx.toHex() },
      capability: agreed,
    })
    expect(badSeqRes.valid).toBe(false)
    expect(badSeqRes.sequenceEnforcesLockTime).toBe(false)

    // 2. Mutate lockTime.
    const badLockTx = Transaction.fromHex(prepared.rawTxHex)
    badLockTx.lockTime = 1_800_000_001
    const badLockRes = validatePreparedReturnTx({
      prepared: { ...prepared, rawTxHex: badLockTx.toHex() },
      capability: agreed,
    })
    expect(badLockRes.valid).toBe(false)
    expect(badLockRes.lockTimeValid).toBe(false)

    // 3. Mutate vout 0 to 2 sats.
    const badOutTx = Transaction.fromHex(prepared.rawTxHex)
    badOutTx.outputs[0]!.satoshis = 2
    const badOutRes = validatePreparedReturnTx({
      prepared: { ...prepared, rawTxHex: badOutTx.toHex() },
      capability: agreed,
    })
    expect(badOutRes.valid).toBe(false)
    expect(badOutRes.returnOutputMatches).toBe(false)

    // 4. Prepared with wrong private key fails Script execution.
    const wrongKeyPrepared = await prepareTimedReturnTx({
      capability: agreed,
      loanSourceTx,
      loanVout: 0,
      granteePrivateKey: wrongKey,
    })
    const badSigRes = validatePreparedReturnTx({
      prepared: wrongKeyPrepared,
      capability: agreed,
      loanSourceTx,
    })
    expect(badSigRes.valid).toBe(false)
    expect(badSigRes.scriptChecked).toBe(true)
    expect(badSigRes.scriptValid).toBe(false)
  })

  it('supports pre-funded-all return transactions with explicit fee pad', async () => {
    const grantor = makeWalletParty()
    const grantee = makeWalletParty()
    const loanSourceTx = makeFundingTx(new P2PKH().lock(grantee.priv.toAddress()), 1)
    const feeSourceTx = makeFundingTx(new P2PKH().lock(grantee.priv.toAddress()), 100)
    const returnLockHex = new P2PKH().lock(grantor.priv.toAddress()).toHex()

    const agreed = acceptTimedCapabilityProposal(
      createTimedCapabilityProposal(
        {
          v: 1,
          capabilityId: 'loan-prefund-1',
          assetOrigin: `${'44'.repeat(32)}_0`,
          loanOutpoint: `${loanSourceTx.id('hex').toLowerCase()}_0`,
          grantorIdentityKey: grantor.identityKey,
          granteeIdentityKey: grantee.identityKey,
          scopes: ['display'],
          validFrom: 900_000,
          returnAt: 900_144,
          lockTimeKind: 'block-height',
          returnLockingScriptHex: returnLockHex,
          enforcementMode: 'cooperative-return',
          returnFeeMode: 'pre-funded-all',
          createdAt: 1_700_000_000_000,
        },
        { rootKeyHex: grantor.rootKeyHex },
      ),
      { rootKeyHex: grantee.rootKeyHex },
    )

    const prepared = await prepareTimedReturnTx({
      capability: agreed,
      loanSourceTx,
      loanVout: 0,
      granteePrivateKey: grantee.priv,
      feeInput: {
        sourceTransaction: feeSourceTx,
        sourceOutputIndex: 0,
        privateKey: grantee.priv,
        changeLockingScriptHex: new P2PKH().lock(grantee.priv.toAddress()).toHex(),
        feeSatoshis: 5,
      },
    })

    const res = validatePreparedReturnTx({ prepared, capability: agreed, loanSourceTx })
    expect(res.valid).toBe(true)
    expect(res.scriptValid).toBe(true)
  })
})

describe('settled-vs-proposal lifecycle & scoped agent capability view', () => {
  it('classifies every phase accurately and strips rawTxHex in agent views', async () => {
    const grantor = makeWalletParty()
    const grantee = makeWalletParty()
    const loanSourceTx = makeFundingTx(new P2PKH().lock(grantee.priv.toAddress()), 1)
    const loanTxid = loanSourceTx.id('hex').toLowerCase()
    const returnLockHex = new P2PKH().lock(grantor.priv.toAddress()).toHex()

    const proposal = createTimedCapabilityProposal(
      {
        v: 1,
        capabilityId: 'loan-life-1',
        assetOrigin: `${'55'.repeat(32)}_0`,
        loanOutpoint: `${loanTxid}_0`,
        grantorIdentityKey: grantor.identityKey,
        granteeIdentityKey: grantee.identityKey,
        scopes: ['use-in-app'],
        validFrom: 950_000,
        returnAt: 950_100,
        lockTimeKind: 'block-height',
        returnLockingScriptHex: returnLockHex,
        enforcementMode: 'cooperative-return',
        returnFeeMode: 'sighash-single-anyonecanpay',
        createdAt: 1_700_000_000_000,
      },
      { rootKeyHex: grantor.rootKeyHex },
    )

    // 1. Proposal (single-signed).
    expect(evaluateCapabilityStatus({ capability: proposal })).toMatchObject({
      phase: 'proposal',
      settled: false,
      agreed: false,
    })

    // 2. Agreed but unfunded.
    const agreed = acceptTimedCapabilityProposal(proposal, { rootKeyHex: grantee.rootKeyHex })
    expect(evaluateCapabilityStatus({ capability: agreed, chainTip: { blockHeight: 950_010 } })).toEqual({
      phase: 'agreed-unfunded',
      settled: false,
      agreed: true,
    })

    // 3. Expired before funding.
    expect(evaluateCapabilityStatus({ capability: agreed, chainTip: { blockHeight: 950_100 } })).toEqual({
      phase: 'expired-unfunded',
      settled: false,
      agreed: true,
      expiredSince: 950_100,
    })

    // 4. Active unconfirmed cheque (not settled!).
    const activeUnconf = evaluateCapabilityStatus({
      capability: agreed,
      loanSettlement: {
        status: 'signed-unconfirmed',
        txid: loanTxid,
        proofKind: { kind: 'unconfirmed', ancestry: 'bodies-complete' },
      },
      chainTip: { blockHeight: 950_020 },
    })
    expect(activeUnconf).toEqual({
      phase: 'active-unconfirmed',
      settled: false,
      agreed: true,
      loanTxid,
      remainingWindow: 80,
    })

    // 5. Active header-proven (settled).
    const loanSettled = {
      status: 'header-proven' as const,
      txid: loanTxid,
      height: 950_005,
      proofKind: { kind: 'headerProven' as const, height: 950_005 },
    }
    expect(
      evaluateCapabilityStatus({
        capability: agreed,
        loanSettlement: loanSettled,
        chainTip: { blockHeight: 950_050 },
      }),
    ).toEqual({
      phase: 'active-settled',
      settled: true,
      agreed: true,
      loanTxid,
      settledHeight: 950_005,
      remainingWindow: 50,
    })

    // 6. Mature return + prepared return tx ready + scoped agent view.
    const prepared = await prepareTimedReturnTx({
      capability: agreed,
      loanSourceTx,
      loanVout: 0,
      granteePrivateKey: grantee.priv,
    })
    expect(isReturnTxMature(950_100, 'block-height', {}).mature).toBe(false)
    expect(isReturnTxMature(950_100, 'block-height', { blockHeight: 950_099 }).mature).toBe(false)
    expect(isReturnTxMature(950_100, 'block-height', { blockHeight: 950_100 }).mature).toBe(true)

    const agentView = buildAgentCapabilityView(
      {
        capability: agreed,
        loanSettlement: loanSettled,
        preparedReturn: prepared,
        chainTip: { blockHeight: 950_100 },
      },
      'scheduler-bot',
    )
    expect(agentView.readOnly).toBe(true)
    expect(agentView.status.phase).toBe('return-mature')
    expect(agentView.canBroadcastReturnNow).toBe(true)
    expect(JSON.stringify(agentView)).not.toContain(prepared.rawTxHex)

    // 7. Breached via competing spend.
    const competingTxid = 'ff'.repeat(32)
    expect(
      evaluateCapabilityStatus({
        capability: agreed,
        loanSettlement: loanSettled,
        competingSpendTxid: competingTxid,
        chainTip: { blockHeight: 950_050 },
      }),
    ).toMatchObject({
      phase: 'breached',
      settled: false,
      competingTxid,
    })

    // 8. Returned & settled.
    const returnTxid = 'cc'.repeat(32)
    expect(
      evaluateCapabilityStatus({
        capability: agreed,
        loanSettlement: loanSettled,
        returnSettlement: {
          status: 'header-proven',
          txid: returnTxid,
          height: 950_105,
          proofKind: { kind: 'headerProven', height: 950_105 },
        },
        chainTip: { blockHeight: 950_105 },
      }),
    ).toEqual({
      phase: 'returned',
      settled: true,
      agreed: true,
      returnTxid,
      returnHeight: 950_105,
    })
  })
})
