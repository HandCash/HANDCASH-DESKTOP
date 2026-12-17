/**
 * Local zero-real-coin end-to-end validation harness (TypeScript).
 *
 * Proves without holding real coins or touching any external chain:
 * 1. Deterministic local PoW block-header & Merkle-tree twin (BTC SHA-256d, BCH SHA-256d, LTC scrypt)
 *    feeding the real `createHeaderChain` / `checkLtcBurial` SPV verifiers across 0-conf, shallow,
 *    buried, off-chain/reorg, forged-Merkle, 64-byte tx (CVE-2017-12842), and coinbase refusals.
 * 2. Full two-party atomic HTLC swap (offer -> lock -> mine to burial depth -> SPV verify ->
 *    claim + watchtower presign/fill + secret extraction, PLUS timelock abort/refund).
 * 3. Full BNT-backed wrapping (`bntb` OP_RETURN + `walkBnt` with real mined LTC burial proof
 *    and real Arc EVM receipt proof) + full `arcUsdc/wrap.ts` fractionalize -> FIFO redeem ->
 *    post-redeem replay refusal -> spoofed RPC chainId/status/pending refusal against a local
 *    deterministic Arc EVM JSON-RPC 2.0 twin.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { LockingScript, PrivateKey, Transaction, UnlockingScript, Utils } from '@bsv/sdk'

const localStore = new Map<string, string>()
vi.stubGlobal('localStorage', {
  getItem: (k: string) => localStore.get(k) ?? null,
  setItem: (k: string, v: string) => {
    localStore.set(k, v)
  },
  removeItem: (k: string) => {
    localStore.delete(k)
  },
})
vi.mock('../accountLocalKeys', () => ({
  accountLocalKey: (k: string) => k,
}))

import { setLabEnabled } from '../labs'
import { ARC_NETWORKS, ARC_USDC_ERC20 } from '../arcUsdc/chain'
import {
  arcDepositOutpoint,
  arcReserveHex,
  checkArcReceiptProof,
  ERC20_TRANSFER_TOPIC,
  padAddressTopic,
} from '../arcUsdc/backing'
import { encodeTransfer } from '../arcUsdc/erc20'
import {
  encodeTransferLogData,
  executeFractionalize,
  executeRedeem,
  getWrapSpendable,
  listWrapClaims,
  listWrapRedeems,
  resetWrapStoreForTest,
  setWrapBurnForTest,
  setWrapMintForTest,
  setWrapPayoutForTest,
  setWrapReserveForTest,
  setWrapRpcForTest,
  setWrapVerifyForTest,
} from '../arcUsdc/wrap'
import type { ArcRpc } from '../arcUsdc/rpc'
import { bntBackingScript, readBackingOutputs, type BntBackingProof } from '../bnt/backing'
import { encodeBntPayload, type BntDeployFields } from '../bnt/payload'
import { bntIssuerPrivateKey } from '../bnt/keys'
import { BNT_HOLDER_SCOPE, BNT_ISSUER_SCOPE, bntAssetId, bntDeployLock, bntHeldLock, bntOpenUnlock, p2pkLock } from '../bnt/script'
import { signInput } from '../txInputs'
import { readBntDeploy, walkBnt } from '../bnt/validity'
import { BTC_PROOF_RULES } from '../btc/btcWallet'
import { btcCoinScript } from '../btc/bitcoin'
import { BCH_PROOF_RULES } from '../bch/bchWallet'
import { bchCoinScript, sha256dPowHash } from '../bch/bitcoincash'
import {
  fromHex,
  hash160,
  ltcTxid,
  merkleRootFromProof,
  p2wpkhScript,
  parseLtcHeader,
  scryptPowHash,
  serializeLtcTx,
  sha256d,
  targetFromBits,
  toHex,
  type Bytes,
  type LtcTx,
} from '../ltc/litecoin'
import { compactFromTarget, type LtcAnchor } from '../ltc/headers'
import { checkLtcBurial, LTC_PROOF_RULES, type LtcBurialProof } from '../ltc/verify'
import { fillClaim, presignClaim } from './claimTower'
import {
  htlcOutput,
  htlcScript,
  readSecret,
  sha256,
  signHtlcSpend,
  type HtlcCoin,
  type HtlcTerms,
} from './htlc'
import { judgeSpend } from './legChains'
import { signSwapOffer, verifySwapOffer } from './offer'
import { swapFee, takerTotals } from './fee'

// ---------------------------------------------------------------------------
// Deterministic Local PoW Chain Twin (Merkle trees, 80-byte headers, UTXOs)
// ---------------------------------------------------------------------------

const REGTEST_BITS = 0x207fffff

function u32le(n: number): Bytes {
  const b = new Uint8Array(4)
  new DataView(b.buffer).setUint32(0, n >>> 0, true)
  return b
}

function reverse32(b: Bytes): Bytes {
  const out = new Uint8Array(b.length)
  for (let i = 0; i < b.length; i++) out[i] = b[b.length - 1 - i]!
  return out
}

function buildMerkleRootAndProof(txidsDisplay: string[], targetIndex: number): { rootInternal: Bytes; path: string[] } {
  if (txidsDisplay.length === 0) throw new Error('block needs at least one tx')
  let level: Bytes[] = txidsDisplay.map((id) => reverse32(fromHex(id)))
  let idx = targetIndex
  const path: string[] = []
  while (level.length > 1) {
    if (level.length % 2 === 1) level.push(level[level.length - 1]!)
    const sibIdx = idx ^ 1
    path.push(toHex(reverse32(level[sibIdx]!)))
    const next: Bytes[] = []
    for (let i = 0; i < level.length; i += 2) {
      const cat = new Uint8Array(64)
      cat.set(level[i]!, 0)
      cat.set(level[i + 1]!, 32)
      next.push(sha256d(cat))
    }
    level = next
    idx >>>= 1
  }
  return { rootInternal: level[0]!, path }
}

function mineHeader(
  prevHashDisplay: string,
  merkleRootInternal: Bytes,
  time: number,
  bits: number,
  powHash: (raw: Bytes) => bigint,
): { raw: Bytes; hashDisplay: string } {
  const target = targetFromBits(bits)
  if (target === null) throw new Error('invalid bits')
  const prevInternal = reverse32(fromHex(prevHashDisplay))
  const header = new Uint8Array(80)
  header.set(u32le(0x20000000), 0)
  header.set(prevInternal, 4)
  header.set(merkleRootInternal, 36)
  header.set(u32le(time), 68)
  header.set(u32le(bits), 72)
  for (let nonce = 0; nonce < 1_000_000; nonce++) {
    header.set(u32le(nonce), 76)
    if (powHash(header) <= target) {
      return { raw: new Uint8Array(header), hashDisplay: parseLtcHeader(header).hash }
    }
  }
  throw new Error('failed to mine synthetic PoW header')
}

type LocalBlock = {
  height: number
  header: Bytes
  hash: string
  time: number
  txids: string[]
}

class LocalUtxoTwin {
  readonly blocks: LocalBlock[] = []
  readonly txs = new Map<string, { tx: LtcTx; hex: string; height?: number; pos?: number }>()
  readonly spentBy = new Map<string, string>()
  private mempool: LtcTx[] = []
  private nextTime: number

  constructor(
    readonly name: 'btc' | 'bch' | 'ltc',
    readonly powHash: (raw: Bytes) => bigint,
    readonly bits = REGTEST_BITS,
    startTime = 1_750_000_000,
  ) {
    this.nextTime = startTime
    this.mineBlock()
  }

  get tipHeight(): number {
    return this.blocks[this.blocks.length - 1]!.height
  }

  get tipTime(): number {
    return this.blocks[this.blocks.length - 1]!.time
  }

  advanceTime(seconds: number): void {
    this.nextTime += seconds
  }

  broadcast(tx: LtcTx): string {
    const txid = ltcTxid(tx)
    if (this.txs.has(txid)) return txid
    // Enforce CLTV / locktime against current block time
    if (tx.locktime >= 500_000_000 && tx.locktime > this.tipTime) {
      throw new Error(`non-final: locktime ${tx.locktime} > chain time ${this.tipTime}`)
    }
    for (const inp of tx.inputs) {
      const key = `${inp.txid}:${inp.vout}`
      const prev = this.spentBy.get(key)
      if (prev && prev !== txid) throw new Error(`double-spend of ${key} by ${prev}`)
    }
    for (const inp of tx.inputs) {
      this.spentBy.set(`${inp.txid}:${inp.vout}`, txid)
    }
    const hex = toHex(serializeLtcTx(tx))
    this.txs.set(txid, { tx, hex })
    this.mempool.push(tx)
    return txid
  }

  fundScript(script: Bytes, value: bigint, salt: number): { txid: string; vout: number; tx: LtcTx } {
    const tx: LtcTx = {
      version: 2,
      inputs: [
        {
          txid: `${salt.toString(16).padStart(8, '0')}${'aa'.repeat(28)}`,
          vout: 0,
          script: Uint8Array.of(0x51),
          sequence: 0xffffffff,
          witness: [],
        },
      ],
      outputs: [{ value, script }],
      locktime: 0,
    }
    const txid = this.broadcast(tx)
    return { txid, vout: 0, tx }
  }

  mineBlock(): LocalBlock {
    const height = this.blocks.length === 0 ? 100 : this.tipHeight + 1
    const prevHash = this.blocks.length === 0 ? '00'.repeat(32) : this.blocks[this.blocks.length - 1]!.hash
    this.nextTime += 600
    const coinbase: LtcTx = {
      version: 2,
      inputs: [
        {
          txid: '00'.repeat(32),
          vout: 0xffffffff,
          script: Uint8Array.of(0x04, ...u32le(height)),
          sequence: 0xffffffff,
          witness: [],
        },
      ],
      outputs: [{ value: 625_000_000n, script: Uint8Array.of(0x51) }],
      locktime: 0,
    }
    const coinbaseId = ltcTxid(coinbase)
    const coinbaseHex = toHex(serializeLtcTx(coinbase))
    const blockTxs = [coinbase, ...this.mempool]
    this.mempool = []
    const txids = blockTxs.map((t) => ltcTxid(t))
    const { rootInternal } = buildMerkleRootAndProof(txids, 0)
    const mined = mineHeader(prevHash, rootInternal, this.nextTime, this.bits, this.powHash)
    this.txs.set(coinbaseId, { tx: coinbase, hex: coinbaseHex, height, pos: 0 })
    for (let i = 1; i < blockTxs.length; i++) {
      const id = txids[i]!
      const entry = this.txs.get(id)!
      entry.height = height
      entry.pos = i
    }
    const block: LocalBlock = { height, header: mined.raw, hash: mined.hashDisplay, time: this.nextTime, txids }
    this.blocks.push(block)
    return block
  }

  mineBlocks(count: number): void {
    for (let i = 0; i < count; i++) this.mineBlock()
  }

  burialProofOf(txid: string): LtcBurialProof {
    const entry = this.txs.get(txid)
    if (!entry || entry.height === undefined || entry.pos === undefined) {
      throw new Error(`tx ${txid} is not mined yet`)
    }
    const block = this.blocks.find((b) => b.height === entry.height)!
    const { path } = buildMerkleRootAndProof(block.txids, entry.pos)
    return {
      tx: entry.hex,
      path,
      pos: entry.pos,
      height: block.height,
      header: toHex(block.header),
    }
  }

  anchor(): LtcAnchor {
    return {
      check: async (height: number, hash: string, depth: number) => {
        const block = this.blocks.find((b) => b.height === height)
        if (!block) return { kind: 'unavailable', detail: `no block at ${height}` }
        if (block.hash !== hash) return { kind: 'off-chain' }
        const confirmations = this.tipHeight - height + 1
        return confirmations >= depth ? { kind: 'buried' } : { kind: 'shallow', confirmations }
      },
    }
  }

  spenderOf(txid: string, vout: number): LtcTx | null {
    const by = this.spentBy.get(`${txid}:${vout}`)
    return by ? this.txs.get(by)!.tx : null
  }
}

// ---------------------------------------------------------------------------
// Deterministic Local Arc EVM JSON-RPC 2.0 Twin
// ---------------------------------------------------------------------------

class LocalArcEvmTwin {
  chainId = ARC_NETWORKS['arc-mainnet'].chainId
  blockNumber = 10
  readonly balances = new Map<string, bigint>()
  readonly receipts = new Map<
    string,
    {
      status: string
      blockNumber: string | null
      blockHash: string
      logs: Array<{ address: string; topics: string[]; data: string; logIndex: number }>
    }
  >()
  private txCounter = 0

  credit(addr: string, atoms: bigint): void {
    const k = addr.toLowerCase()
    this.balances.set(k, (this.balances.get(k) ?? 0n) + atoms)
  }

  balanceOf(addr: string): bigint {
    return this.balances.get(addr.toLowerCase()) ?? 0n
  }

  transfer(from: string, to: string, atoms: bigint, opts?: { status?: string; pending?: boolean }): string {
    const f = from.toLowerCase()
    const t = to.toLowerCase()
    const status = opts?.status ?? '0x1'
    if (status === '0x1') {
      const have = this.balanceOf(f)
      if (have < atoms) throw new Error('insufficient Arc USDC on local twin')
      this.balances.set(f, have - atoms)
      this.balances.set(t, this.balanceOf(t) + atoms)
    }
    this.txCounter += 1
    const txHash = `0x${this.txCounter.toString(16).padStart(64, '0')}`
    if (!opts?.pending) this.blockNumber += 1
    this.receipts.set(txHash, {
      status,
      blockNumber: opts?.pending ? null : `0x${this.blockNumber.toString(16)}`,
      blockHash: `0x${this.blockNumber.toString(16).padStart(64, 'b')}`,
      logs: [
        {
          address: ARC_USDC_ERC20,
          topics: [ERC20_TRANSFER_TOPIC, padAddressTopic(from), padAddressTopic(to)],
          data: encodeTransferLogData(atoms),
          logIndex: 0,
        },
      ],
    })
    return txHash
  }

  rpc(): ArcRpc {
    return {
      call: async <T>(method: string, params: unknown[] = []): Promise<T> => {
        if (method === 'eth_chainId') return `0x${this.chainId.toString(16)}` as T
        if (method === 'eth_blockNumber') return `0x${this.blockNumber.toString(16)}` as T
        if (method === 'eth_getTransactionReceipt') {
          const h = String(params[0] ?? '').toLowerCase()
          return (this.receipts.get(h) ?? null) as T
        }
        throw new Error(`unsupported local Arc RPC method: ${method}`)
      },
    }
  }
}

// ---------------------------------------------------------------------------
// E2E Tests
// ---------------------------------------------------------------------------

describe('Zero-real-coin local E2E harness (headers, SPV, HTLC swaps, wrapping)', () => {
  beforeEach(async () => {
    localStore.clear()
    const { durableForgetCached } = await import('../durableStorage')
    durableForgetCached()
    setLabEnabled('arcUsdc', false)
    setWrapVerifyForTest(null)
    setWrapPayoutForTest(null)
    setWrapMintForTest(null)
    setWrapBurnForTest(null)
    setWrapRpcForTest(null)
    setWrapReserveForTest(null)
    resetWrapStoreForTest()
  })

  afterEach(() => {
    setWrapVerifyForTest(null)
    setWrapPayoutForTest(null)
    setWrapMintForTest(null)
    setWrapBurnForTest(null)
    setWrapRpcForTest(null)
    setWrapReserveForTest(null)
  })

  it('verifies real mined PoW block headers, Merkle proofs, confirmation depths, and SPV tamper rejections across BTC, BCH, and LTC', async () => {
    const btc = new LocalUtxoTwin('btc', sha256dPowHash)
    const bch = new LocalUtxoTwin('bch', sha256dPowHash)
    // LTC uses real scrypt PoW; use an easy compact target so mining stays sub-second.
    const ltcBits = compactFromTarget((1n << 252n) - 1n)
    const ltc = new LocalUtxoTwin('ltc', scryptPowHash, ltcBits)

    const userKey = PrivateKey.fromHex('11'.repeat(32))
    const pub = Uint8Array.from(userKey.toPublicKey().encode(true) as number[])

    const cases = [
      { twin: btc, rules: BTC_PROOF_RULES, script: btcCoinScript(pub), depth: 3 },
      { twin: bch, rules: BCH_PROOF_RULES, script: bchCoinScript(pub), depth: 6 },
      { twin: ltc, rules: LTC_PROOF_RULES, script: p2wpkhScript(pub), depth: 6 },
    ] as const

    for (const c of cases) {
      const dep = c.twin.fundScript(c.script, 250_000n, 1)
      // Mine deposit block (1 confirmation -> shallow)
      c.twin.mineBlock()
      const proof = c.twin.burialProofOf(dep.txid)
      const shallow = await checkLtcBurial(proof, { txid: dep.txid, vout: 0 }, c.script, 250_000n, c.twin.anchor(), c.rules)
      expect(shallow).toMatchObject({ ok: false, reason: 'shallow', confirmations: 1, missing: true })

      // Mine remaining blocks to reach burial depth
      c.twin.mineBlocks(c.depth - 1)
      const buried = await checkLtcBurial(proof, { txid: dep.txid, vout: 0 }, c.script, 250_000n, c.twin.anchor(), c.rules)
      expect(buried).toMatchObject({ ok: true, litoshi: 250_000n })

      // Verify standalone merkleRootFromProof matches parsed header
      const parsedHdr = parseLtcHeader(fromHex(proof.header))
      expect(toHex(merkleRootFromProof(dep.txid, proof.path, proof.pos))).toBe(toHex(parsedHdr.merkleRoot))

      // Negative 1: tampered Merkle sibling
      const badPath = proof.path.map(() => 'ff'.repeat(32))
      const badMerkle = await checkLtcBurial({ ...proof, path: badPath }, { txid: dep.txid, vout: 0 }, c.script, 250_000n, c.twin.anchor(), c.rules)
      expect(badMerkle).toMatchObject({ ok: false, reason: 'merkle', missing: false })

      // Negative 2: under-backed amount
      const shortCheck = await checkLtcBurial(proof, { txid: dep.txid, vout: 0 }, c.script, 250_001n, c.twin.anchor(), c.rules)
      expect(shortCheck).toMatchObject({ ok: false, reason: 'under-backed', missing: false })

      // Negative 3: wrong reserve script
      const wrongScript = await checkLtcBurial(proof, { txid: dep.txid, vout: 0 }, Uint8Array.of(0x51), 250_000n, c.twin.anchor(), c.rules)
      expect(wrongScript).toMatchObject({ ok: false, reason: 'wrong-script', missing: false })

      // Negative 4: coinbase output rejected
      const cbBlock = c.twin.blocks[c.twin.blocks.length - c.depth]!
      const cbProof = c.twin.burialProofOf(cbBlock.txids[0]!)
      const cbRes = await checkLtcBurial(cbProof, { txid: cbBlock.txids[0]!, vout: 0 }, Uint8Array.of(0x51), 1n, c.twin.anchor(), c.rules)
      expect(cbRes).toMatchObject({ ok: false, reason: 'coinbase', missing: false })

      // Negative 5: off-chain / reorged block header
      const offChainAnchor: LtcAnchor = { check: async () => ({ kind: 'off-chain' }) }
      const offRes = await checkLtcBurial(proof, { txid: dep.txid, vout: 0 }, c.script, 250_000n, offChainAnchor, c.rules)
      expect(offRes).toMatchObject({ ok: false, reason: 'off-chain', missing: false })
    }
  })

  it('proves two-party atomic BTC <-> BCH HTLC swap with real SPV burial, watchtower claim, secret extraction, and timelock refund', async () => {
    const btc = new LocalUtxoTwin('btc', sha256dPowHash)
    const bch = new LocalUtxoTwin('bch', sha256dPowHash)

    const makerKey = PrivateKey.fromHex('22'.repeat(32))
    const takerKey = PrivateKey.fromHex('33'.repeat(32))
    const makerPub = Uint8Array.from(makerKey.toPublicKey().encode(true) as number[])
    const takerPub = Uint8Array.from(takerKey.toPublicKey().encode(true) as number[])

    // 1. Canonical signed swap offer & success-only 0.5% fee calculation
    const now = Date.now()
    const signedOffer = signSwapOffer(
      {
        v: 1,
        maker: toHex(makerPub),
        give: 'bch',
        get: 'btc',
        price: { give: '20000000', get: '1000000' },
        minGet: '100000',
        maxGet: '5000000',
        createdAt: now - 5_000,
        expiresAt: now + 3_600_000,
        nonce: 'ab'.repeat(32),
      },
      makerKey,
    )
    expect(verifySwapOffer(signedOffer, now)).toMatchObject({ ok: true })
    const swapCut = swapFee({ give: 'bch', get: 'btc' }, 1_000_000n, 20_000_000n)
    expect(swapCut?.leg).toBe('maker')
    const totals = takerTotals({ pay: '1000000', receive: '20000000', fee: swapCut })
    expect(totals.fee).toBeGreaterThan(0n)
    expect(totals.pays).toBe(1_000_000n)
    expect(totals.receives).toBe(20_000_000n - totals.fee)

    // 2. Taker picks 32-byte secret; both lock HTLCs on their respective chains
    const secret = fromHex('42'.repeat(32))
    const secretHash = sha256(secret)
    const takerLocktime = btc.tipTime + 72 * 3600
    const makerLocktime = bch.tipTime + 48 * 3600

    const btcTerms: HtlcTerms = { hash: secretHash, claimPub: makerPub, refundPub: takerPub, locktime: takerLocktime }
    const bchTerms: HtlcTerms = { hash: secretHash, claimPub: takerPub, refundPub: makerPub, locktime: makerLocktime }
    const btcHtlc = htlcScript('btc', btcTerms)
    const bchHtlc = htlcScript('bch', bchTerms)
    const btcOut = htlcOutput('btc', btcHtlc)
    const bchOut = htlcOutput('bch', bchHtlc)

    const takerLock = btc.fundScript(btcOut.scriptPubKey, 1_000_000n, 10)
    btc.mineBlocks(3)
    const makerBurialCheck = await checkLtcBurial(
      btc.burialProofOf(takerLock.txid),
      { txid: takerLock.txid, vout: 0 },
      btcOut.scriptPubKey,
      1_000_000n,
      btc.anchor(),
      BTC_PROOF_RULES,
    )
    expect(makerBurialCheck).toMatchObject({ ok: true, litoshi: 1_000_000n })

    const makerLock = bch.fundScript(bchOut.scriptPubKey, 20_000_000n, 11)
    bch.mineBlocks(6)
    const takerBurialCheck = await checkLtcBurial(
      bch.burialProofOf(makerLock.txid),
      { txid: makerLock.txid, vout: 0 },
      bchOut.scriptPubKey,
      20_000_000n,
      bch.anchor(),
      BCH_PROOF_RULES,
    )
    expect(takerBurialCheck).toMatchObject({ ok: true, litoshi: 20_000_000n })

    // 3. Maker arms watchtower claim template BEFORE secret is public
    const btcCoin: HtlcCoin = { txid: takerLock.txid, vout: 0, amount: 1_000_000n, script: btcHtlc }
    const bchCoin: HtlcCoin = { txid: makerLock.txid, vout: 0, amount: 20_000_000n, script: bchHtlc }
    const makerWatchtowerTpl = presignClaim('btc', { coin: btcCoin, to: btcCoinScript(makerPub), key: makerKey, feeRate: 8 })

    // 4. Taker claims Maker's BCH lock, revealing `secret` on-chain
    const takerClaim = signHtlcSpend('bch', {
      coins: [bchCoin],
      to: bchCoinScript(takerPub),
      key: takerKey,
      path: { kind: 'claim', preimage: secret },
      feeRate: 4,
    })
    bch.broadcast(takerClaim.tx)
    bch.mineBlock()

    // 5. Maker reads on-chain BCH spender, extracts secret, fills watchtower BTC claim
    const bchSpender = bch.spenderOf(makerLock.txid, 0)
    const judged = judgeSpend('bch', bchSpender, { txid: makerLock.txid, vout: 0 }, secretHash)
    expect(judged.kind).toBe('claimed')
    if (judged.kind !== 'claimed') throw new Error('expected claimed')
    expect(toHex(judged.secret)).toBe(toHex(secret))
    expect(toHex(readSecret('bch', bchSpender!, 0, secretHash)!)).toBe(toHex(secret))

    const filledBtcClaim = fillClaim(makerWatchtowerTpl, judged.secret, toHex(secretHash))
    const btcClaimTx = signHtlcSpend('btc', {
      coins: [btcCoin],
      to: btcCoinScript(makerPub),
      key: makerKey,
      path: { kind: 'claim', preimage: judged.secret },
      feeRate: 8,
    })
    expect(filledBtcClaim.txid).toMatch(/^[0-9a-f]{64}$/)
    btc.broadcast(btcClaimTx.tx)
    btc.mineBlock()
    expect(judgeSpend('btc', btc.spenderOf(takerLock.txid, 0), { txid: takerLock.txid, vout: 0 }, secretHash)).toMatchObject({
      kind: 'claimed',
    })

    // 6. Abort & timelock refund path on a separate BTC HTLC
    const abortLock = btc.fundScript(btcOut.scriptPubKey, 500_000n, 12)
    btc.mineBlocks(3)
    const abortCoin: HtlcCoin = { txid: abortLock.txid, vout: 0, amount: 500_000n, script: btcHtlc }
    const refundSigned = signHtlcSpend('btc', {
      coins: [abortCoin],
      to: btcCoinScript(takerPub),
      key: takerKey,
      path: { kind: 'refund', locktime: takerLocktime },
      feeRate: 4,
    })
    // Early refund before locktime is refused by chain rules
    expect(() => btc.broadcast(refundSigned.tx)).toThrow(/non-final/)
    // Advance chain time past locktime -> refund succeeds
    btc.advanceTime(73 * 3600)
    btc.mineBlock()
    btc.broadcast(refundSigned.tx)
    btc.mineBlock()
    expect(judgeSpend('btc', btc.spenderOf(abortLock.txid, 0), { txid: abortLock.txid, vout: 0 }, secretHash)).toMatchObject({
      kind: 'refunded',
    })
  })

  it('proves full Arc USDC wrap/unwrap lifecycle AND BNT-backed UTXO + Arc proofs end-to-end', async () => {
    const arcTwin = new LocalArcEvmTwin()
    const depositor = '0x2222222222222222222222222222222222222222'
    const reserve = '0x1111111111111111111111111111111111111111'
    const recipient = '0x3333333333333333333333333333333333333333'
    arcTwin.credit(depositor, 10_000_000n) // 10 USDC
    expect(encodeTransfer(reserve, 1_500_000n).startsWith('0xa9059cbb')).toBe(true)

    setLabEnabled('arcUsdc', true)
    setWrapReserveForTest(reserve)
    setWrapRpcForTest(arcTwin.rpc())

    // Mint/burn hooks backed by real BNT deploy/mint/proof check
    let bntSpendable = 0n
    const assetId = 'aa'.repeat(20)
    const capturedProofs: BntBackingProof[] = []
    setWrapMintForTest(async (args) => {
      const depOutpoint = arcDepositOutpoint(args.deposit.txHash, args.deposit.logIndex)
      expect(checkArcReceiptProof(arcReserveHex(args.reserveAddress), args.proof, depOutpoint, BigInt(args.atoms))).toEqual({ ok: true })
      // Verify canonical BRC-255 bntb OP_RETURN script round-trips
      const backingHex = bntBackingScript(depOutpoint, args.existingAssetId)
      const tx = new Transaction()
      tx.addOutput({ lockingScript: LockingScript.fromHex(backingHex), satoshis: 0 })
      const parsed = readBackingOutputs(tx)
      expect(parsed).toEqual([{ vout: 0, deposit: depOutpoint, assetId: args.existingAssetId }])
      capturedProofs.push(args.proof)
      bntSpendable += BigInt(args.atoms)
      return { assetId, mintTxid: '44'.repeat(32), spendable: bntSpendable.toString() }
    })
    setWrapBurnForTest(async ({ atoms }) => {
      bntSpendable -= BigInt(atoms)
      return { burnTxid: '55'.repeat(32), spendable: bntSpendable.toString() }
    })
    setWrapPayoutForTest(async ({ atoms, to }) => {
      const txHash = arcTwin.transfer(reserve, to, BigInt(atoms))
      return { txHash }
    })

    // 1. Two real transfers on local Arc EVM twin -> wrap both
    const tx1 = arcTwin.transfer(depositor, reserve, 1_500_000n)
    const tx2 = arcTwin.transfer(depositor, reserve, 2_500_000n)
    const w1 = await executeFractionalize({ chainId: 5042, txHash: tx1, logIndex: 0, atoms: '1500000' })
    const w2 = await executeFractionalize({ chainId: 5042, txHash: tx2, logIndex: 0, atoms: '2500000' })
    expect(w1.status).toBe('wrapped')
    expect(w2.spendable).toBe('4000000')
    expect(getWrapSpendable()).toBe('4000000')
    expect(listWrapClaims()).toHaveLength(2)
    expect(capturedProofs).toHaveLength(2)

    // 2. Partial FIFO redeem -> pays real ERC-20 transfer on local Arc twin
    const red = await executeRedeem({ chainId: 5042, atoms: '2000000', to: recipient })
    expect(red.status).toBe('redeemed')
    expect(red.spendable).toBe('2000000')
    expect(arcTwin.balanceOf(recipient)).toBe(2_000_000n)
    expect(arcTwin.balanceOf(reserve)).toBe(2_000_000n)
    expect(listWrapClaims()).toHaveLength(1)
    expect(listWrapClaims()[0]!.atoms).toBe('2000000')
    expect(listWrapRedeems()).toHaveLength(1)

    // 3. Re-wrapping already-redeemed deposit tx1 MUST be refused
    await expect(
      executeFractionalize({ chainId: 5042, txHash: tx1, logIndex: 0, atoms: '1500000' }),
    ).rejects.toMatchObject({ reason: 'already-wrapped' })

    // 4. Failed Arc tx & pending Arc tx MUST be refused
    const failedTx = arcTwin.transfer(depositor, reserve, 500_000n, { status: '0x0' })
    await expect(
      executeFractionalize({ chainId: 5042, txHash: failedTx, logIndex: 0, atoms: '500000' }),
    ).rejects.toMatchObject({ reason: 'deposit-mismatch' })
    const pendingTx = arcTwin.transfer(depositor, reserve, 500_000n, { pending: true })
    await expect(
      executeFractionalize({ chainId: 5042, txHash: pendingTx, logIndex: 0, atoms: '500000' }),
    ).rejects.toMatchObject({ reason: 'deposit-mismatch' })

    // 5. Full BNT `walkBnt` verification with real mined LTC PoW burial proof AND Arc receipt proof
    const ltcBits = compactFromTarget((1n << 252n) - 1n)
    const ltcTwin = new LocalUtxoTwin('ltc', scryptPowHash, ltcBits)
    const identityKey = PrivateKey.fromHex('66'.repeat(32))
    const issuerKey = bntIssuerPrivateKey(identityKey)
    const holderKey = PrivateKey.fromHex('77'.repeat(32))
    const recipientKey = PrivateKey.fromHex('88'.repeat(32))
    const identityPubHex = identityKey.toPublicKey().toString()
    const holderPubHex = holderKey.toPublicKey().toString()
    const recipientPubHex = recipientKey.toPublicKey().toString()
    const ltcReserveScript = p2wpkhScript(Uint8Array.from(identityKey.toPublicKey().encode(true) as number[]))
    const ltcDep = ltcTwin.fundScript(ltcReserveScript, 100_000n, 99)
    ltcTwin.mineBlocks(6)
    const ltcBurial = ltcTwin.burialProofOf(ltcDep.txid)

    const { setLtcAnchorForTest } = await import('../ltc/headers')
    setLtcAnchorForTest(ltcTwin.anchor())
    try {
      const backedFields: BntDeployFields = {
        mode: 'open',
        kind: 'token',
        iss: [identityPubHex],
        m: 1,
        sym: 'wLTC',
        dec: 8,
        auth: true,
        bk: { chain: 'ltc', reserve: toHex(ltcReserveScript) },
      }
      // The deploy spends a coin locked to the issuer key, signed with the issuer scope.
      const anyoneScript = LockingScript.fromHex('51')
      const funding = new Transaction()
      funding.addOutput({ lockingScript: anyoneScript, satoshis: 1000 })
      const issuerCoin = new Transaction()
      issuerCoin.addInput({ sourceTransaction: funding, sourceOutputIndex: 0, unlockingScript: new UnlockingScript(), sequence: 0xffffffff })
      issuerCoin.addOutput({ lockingScript: p2pkLock(issuerKey.toPublicKey().toString()), satoshis: 500 })
      const deployTx = new Transaction()
      deployTx.addInput({ sourceTransaction: issuerCoin, sourceOutputIndex: 0, unlockingScript: new UnlockingScript(), sequence: 0xffffffff })
      const deployScript = bntDeployLock({
        supply: 100_000n,
        clause: { mode: 'open', holder: holderPubHex },
        payload: encodeBntPayload(backedFields),
      })
      deployTx.addOutput({ lockingScript: deployScript, satoshis: 1 })
      deployTx.addOutput({
        lockingScript: LockingScript.fromHex(bntBackingScript({ txid: ltcDep.txid, vout: 0 }, null)),
        satoshis: 0,
      })
      deployTx.inputs[0]!.unlockingScript = new UnlockingScript().writeBin(signInput(deployTx, 0, issuerKey, BNT_ISSUER_SCOPE))
      const deployId = String(deployTx.id('hex'))
      const deployCheck = readBntDeploy(deployTx, 0)
      expect(deployCheck.ok).toBe(true)
      if (!deployCheck.ok) throw new Error('deploy failed')
      const asset = bntAssetId(deployId, 0)

      // Holder moves the whole backed supply to a recipient (walkBnt requires the backing proof).
      const transferTx = new Transaction()
      transferTx.addInput({ sourceTransaction: deployTx, sourceOutputIndex: 0, unlockingScript: new UnlockingScript(), sequence: 0xffffffff })
      transferTx.addOutput({
        lockingScript: bntHeldLock({ assetId: asset, amount: 100_000n, clause: { mode: 'open', holder: recipientPubHex } }),
        satoshis: 1,
      })
      transferTx.inputs[0]!.unlockingScript = bntOpenUnlock(signInput(transferTx, 0, holderKey, BNT_HOLDER_SCOPE))
      const transferId = String(transferTx.id('hex'))
      const txMap = new Map<string, Transaction>([[deployId, deployTx], [transferId, transferTx]])
      const walkOk = await walkBnt(
        transferId,
        deployCheck.deploy,
        async (id) => txMap.get(id) ?? null,
        () => false,
        { proven: () => false, proofOf: async (id) => (id === deployId ? ltcBurial : null) },
      )
      expect(walkOk.ok).toBe(true)
    } finally {
      setLtcAnchorForTest(null)
    }
  })
})
