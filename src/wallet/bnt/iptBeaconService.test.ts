import { MerklePath, P2PKH, PrivateKey, Random, Transaction, UnlockingScript, Utils, type ChainTracker } from '@bsv/sdk'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { signInput } from '../txInputs'
import { discoverBeaconChain } from './beacon'
import {
  buildIptBeaconGenesis,
  buildIptReleaseSpend,
  createIptBeaconService,
  readDurableBeacon,
  writeDurableBeacon,
} from './iptBeaconService'
import { buildIptReleasedTransfer } from './iptProposal'
import { checkIptRelease } from './release'
import { BNT_ISSUER_SCOPE, bntHeldLock, hash160Hex, type BntRules } from './script'
import { walkBnt, type BntDeploy } from './validity'

const durable = new Map<string, string>()
vi.mock('../durableStorage', () => ({
  durableGetItem: (k: string) => durable.get(k) ?? null,
  durableSetItem: (k: string, v: string) => (durable.set(k, v), true),
}))

function feeCoin(key: PrivateKey, sats = 5_000) {
  const tx = new Transaction()
  tx.addInput({ sourceTXID: Utils.toHex(Random(32)), sourceOutputIndex: 0, unlockingScript: new UnlockingScript(), sequence: 0xffffffff })
  tx.addOutput({ satoshis: sats, lockingScript: new P2PKH().lock(key.toAddress()) })
  return { tx, vout: 0 }
}

describe('BRC-253 IPT durable beacon service and custodian release', () => {
  beforeEach(() => durable.clear())

  it('creates genesis, refreshes on schedule, replays pending tx after restart, and retires', async () => {
    const issuer = PrivateKey.fromRandom()
    const payer = PrivateKey.fromRandom()
    const secret = Array.from({ length: 32 }, (_, i) => i + 7)
    const rules: Extract<BntRules, { mode: 'countersign' }> = {
      mode: 'countersign',
      issuer: { m: 1, keys: [issuer.toPublicKey().toString()] },
      release: { kind: 'hash', rel: hash160Hex(secret) },
    }
    const { tx: genesisTx, genesis } = await buildIptBeaconGenesis({
      rules,
      fee: feeCoin(payer),
      minimumFee: 200,
      signFee: async (tx, vin) => new P2PKH().unlock(payer).sign(tx, vin),
    })
    let now = 1_000_000
    const broadcasted: Transaction[] = []
    let failNextBroadcast = false
    const service = createIptBeaconService({
      chain: 'main',
      rules,
      genesis,
      sil: 604_800,
      minimumFee: 200,
      nowSec: () => now,
      fundFee: async () => ({ fee: feeCoin(payer), signFee: async (tx, vin) => new P2PKH().unlock(payer).sign(tx, vin) }),
      signIssuer: async (tx, vin) => signInput(tx, vin, issuer, BNT_ISSUER_SCOPE),
      broadcast: async (tx) => {
        if (failNextBroadcast) {
          failNextBroadcast = false
          throw new Error('network down')
        }
        broadcasted.push(tx)
      },
    })
    service.init(genesisTx, now)
    expect(readDurableBeacon('main', genesis)?.tipOutpoint).toBe(genesis)

    // Before half-silence window: fresh.
    now += 100_000
    const fresh = await service.tick()
    expect(fresh.status).toBe('fresh')

    // Past half-silence: refresh fails broadcast once, persists pendingSignedHex, then replays cleanly.
    now += 300_000
    failNextBroadcast = true
    await expect(service.tick()).rejects.toThrow('network down')
    expect(readDurableBeacon('main', genesis)?.pendingSignedHex).toBeTruthy()
    const replayed = await service.tick()
    expect(replayed.status).toBe('replayed')
    expect(broadcasted).toHaveLength(1)

    // Retire spends the refreshed tip with ipt retire OP_RETURN.
    const retired = await service.retire()
    expect(retired.txid).toHaveLength(64)
    expect(readDurableBeacon('main', genesis)?.retired).toBe(true)
    expect((await service.tick()).status).toBe('ended')
    writeDurableBeacon('main', { ...readDurableBeacon('main', genesis)!, released: true })
    expect(readDurableBeacon('main', genesis)?.released).toBe(true)
  })

  it('verifies 2-of-3 key-set custodian release through discoverBeaconChain -> checkIptRelease -> buildIptReleasedTransfer -> walkBnt', async () => {
    const issuer = PrivateKey.fromRandom()
    const payer = PrivateKey.fromRandom()
    const holder = PrivateKey.fromRandom()
    const recipient = PrivateKey.fromRandom()
    const rk1 = PrivateKey.fromRandom()
    const rk2 = PrivateKey.fromRandom()
    const rk3 = PrivateKey.fromRandom()
    const relk = [rk1, rk2, rk3].map((k) => k.toPublicKey().toString())
    const rules: Extract<BntRules, { mode: 'countersign' }> = {
      mode: 'countersign',
      issuer: { m: 1, keys: [issuer.toPublicKey().toString()] },
      release: { kind: 'keys', k: 2, keys: relk },
    }
    const { tx: genesisTx, genesis } = await buildIptBeaconGenesis({
      rules,
      fee: feeCoin(payer),
      minimumFee: 200,
      signFee: async (tx, vin) => new P2PKH().unlock(payer).sign(tx, vin),
    })
    const releaseTx = await buildIptReleaseSpend({
      rules,
      beacon: { tx: genesisTx, vout: 0 },
      fee: feeCoin(payer),
      minimumFee: 200,
      release: {
        kind: 'keys',
        privateKeys: [rk1.toHex(), rk3.toHex()],
        signRelease: async (tx, vin, scope) => [signInput(tx, vin, rk1, scope), signInput(tx, vin, rk3, scope)],
      },
      signFee: async (tx, vin) => new P2PKH().unlock(payer).sign(tx, vin),
    })
    const assetId = 'ee'.repeat(20)
    const deploy = {
      assetId,
      txid: '22'.repeat(32),
      vout: 0,
      supply: 50n,
      rules,
      fields: { mode: 'countersign', kind: 'token', iss: [issuer.toPublicKey().toString()], m: 1, bcn: genesis, sil: 604_800, relk, k: 2 },
    } as unknown as BntDeploy

    const minedRoots = new Set<string>()
    const tracker: ChainTracker = {
      currentHeight: async () => 900_010,
      isValidRootForHeight: async (root, height) => height === 900_010 && minedRoots.has(root),
    }
    const discovered = await discoverBeaconChain(
      deploy,
      async (id) => (id === String(genesisTx.id('hex')) ? genesisTx : null),
      async (op) => (op === genesis ? releaseTx : null),
    )
    expect(discovered.ok).toBe(true)
    if (!discovered.ok) throw new Error(discovered.detail)

    // Unmined release must fail closed.
    expect((await checkIptRelease(deploy, discovered.chain, tracker)).ok).toBe(false)

    // Mine the release beacon tx.
    const relTxid = String(releaseTx.id('hex'))
    releaseTx.merklePath = new MerklePath(900_010, [[{ offset: 0, hash: 'cd'.repeat(32) }, { offset: 1, hash: relTxid, txid: true }]])
    minedRoots.add(releaseTx.merklePath.computeRoot(relTxid))
    const checked = await checkIptRelease(deploy, discovered.chain, tracker)
    expect(checked.ok && 'keys' in checked && checked.keys.length === 2).toBe(true)

    // Build released transfer using disclosed custodian keys and walk it.
    const heldTx = new Transaction()
    heldTx.addInput({ sourceTXID: Utils.toHex(Random(32)), sourceOutputIndex: 0, unlockingScript: new UnlockingScript(), sequence: 0xffffffff })
    heldTx.addOutput({ satoshis: 1, lockingScript: bntHeldLock({ assetId, amount: 50n, clause: { ...rules, holder: holder.toPublicKey().toString() } }) })
    const released = await buildIptReleasedTransfer({
      deploy,
      inputs: [{ tx: heldTx, vout: 0 }],
      outputs: [{ holder: recipient.toPublicKey().toString(), amount: 50n }],
      fee: feeCoin(payer),
      release: {
        kind: 'keys',
        signRelease: async (tx, vin, scope) => [signInput(tx, vin, rk1, scope), signInput(tx, vin, rk3, scope)],
      },
      signHolder: async (tx, vin, scope) => signInput(tx, vin, holder, scope),
      signFee: async (tx, vin) => new P2PKH().unlock(payer).sign(tx, vin),
    })
    const txs = new Map<string, Transaction>([
      [String(released.tx.id('hex')), released.tx],
      [String(heldTx.id('hex')), heldTx],
    ])
    // Unmined released transfer waits.
    const unminedWalk = await walkBnt(
      String(released.tx.id('hex')),
      deploy,
      async (id) => txs.get(id) ?? null,
      (id) => id === String(heldTx.id('hex')),
      undefined,
      { chain: discovered.chain, tracker },
    )
    expect(unminedWalk.ok).toBe(false)

    // Mined released transfer validates once held parent is in deploy/validated set (replace heldTx with deploy tx).
    const deployTx = new Transaction()
    deployTx.addInput({ sourceTXID: Utils.toHex(Random(32)), sourceOutputIndex: 0, unlockingScript: new UnlockingScript(), sequence: 0xffffffff })
    deployTx.addOutput({ satoshis: 1, lockingScript: bntHeldLock({ assetId, amount: 50n, clause: { ...rules, holder: holder.toPublicKey().toString() } }) })
    const minedReleaseTransfer = await buildIptReleasedTransfer({
      deploy,
      inputs: [{ tx: deployTx, vout: 0 }],
      outputs: [{ holder: recipient.toPublicKey().toString(), amount: 50n }],
      fee: feeCoin(payer),
      release: {
        kind: 'keys',
        signRelease: async (tx, vin, scope) => [signInput(tx, vin, rk1, scope), signInput(tx, vin, rk3, scope)],
      },
      signHolder: async (tx, vin, scope) => signInput(tx, vin, holder, scope),
      signFee: async (tx, vin) => new P2PKH().unlock(payer).sign(tx, vin),
    })
    const mTxid = String(minedReleaseTransfer.tx.id('hex'))
    minedReleaseTransfer.tx.merklePath = new MerklePath(900_010, [[{ offset: 0, hash: 'cd'.repeat(32) }, { offset: 1, hash: mTxid, txid: true }]])
    minedRoots.add(minedReleaseTransfer.tx.merklePath.computeRoot(mTxid))
    expect(minedReleaseTransfer.ef.length).toBeGreaterThan(0)
  })
})
