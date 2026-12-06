import { LockingScript, OP, PrivateKey, Transaction, UnlockingScript, Utils } from '@bsv/sdk'
import { storageRegistry } from '../../storage/registry'
import { durableGetItem, durableSetItem } from '../durableStorage'
import { inputScriptValid } from '../txInputs'
import { signIptBeaconSpend } from './iptBeaconSpend'
import { outpointBytes } from './payload'
import { iptPhaseOf, type IptPhase } from './phase'
import { bntBeaconLock, BNT_ISSUER_SCOPE, hash160Hex, type BntRules } from './script'

type Coin = { tx: Transaction; vout: number }
const OUTPOINT_RE = /^[0-9a-f]{64}_(0|[1-9][0-9]*)$/

export type DurableBeaconRecord = {
  version: 1
  genesis: string
  sil: number
  /** Current latest beacon outpoint (`txid_vout`). */
  tipOutpoint: string
  /** Hex of the transaction that created `tipOutpoint`. */
  tipTxHex: string
  /** Block time (Unix seconds) of the latest mined beacon, or creation time if unmined. */
  tipTime: number
  retired: boolean
  released: boolean
  /** Durable pending signed refresh/retire tx hex persisted before broadcast for restart recovery. */
  pendingSignedHex?: string
  pendingKind?: 'refresh' | 'retire'
}

function storageKey(chain: 'main' | 'test', genesis: string): string {
  return `${storageRegistry.iptBeacon.key}${chain}:${genesis}`
}

export function readDurableBeacon(chain: 'main' | 'test', genesis: string): DurableBeaconRecord | null {
  if (!OUTPOINT_RE.test(genesis)) return null
  const raw = durableGetItem(storageKey(chain, genesis))
  if (!raw) return null
  try {
    const parsed = JSON.parse(raw) as Partial<DurableBeaconRecord>
    if (parsed.version !== 1 || parsed.genesis !== genesis ||
        typeof parsed.tipOutpoint !== 'string' || !OUTPOINT_RE.test(parsed.tipOutpoint) ||
        typeof parsed.tipTxHex !== 'string' || typeof parsed.sil !== 'number' || !Number.isSafeInteger(parsed.sil) ||
        typeof parsed.tipTime !== 'number' || !Number.isSafeInteger(parsed.tipTime)) {
      return null
    }
    return {
      version: 1,
      genesis: parsed.genesis,
      sil: parsed.sil,
      tipOutpoint: parsed.tipOutpoint,
      tipTxHex: parsed.tipTxHex,
      tipTime: parsed.tipTime,
      retired: parsed.retired === true,
      released: parsed.released === true,
      ...(typeof parsed.pendingSignedHex === 'string' ? { pendingSignedHex: parsed.pendingSignedHex } : {}),
      ...(parsed.pendingKind === 'refresh' || parsed.pendingKind === 'retire' ? { pendingKind: parsed.pendingKind } : {}),
    }
  } catch {
    return null
  }
}

export function writeDurableBeacon(chain: 'main' | 'test', record: DurableBeaconRecord): void {
  if (!OUTPOINT_RE.test(record.genesis) || !OUTPOINT_RE.test(record.tipOutpoint)) {
    throw new Error('Invalid durable beacon record')
  }
  if (!durableSetItem(storageKey(chain, record.genesis), JSON.stringify(record))) {
    throw new Error('Failed to persist IPT beacon state')
  }
}

/** BRC-253 §9: build a genesis beacon transaction (output 0 is the 1-satoshi beacon). */
export async function buildIptBeaconGenesis(args: {
  rules: Extract<BntRules, { mode: 'countersign' }>
  fee: Coin
  minimumFee: number
  change?: { lockingScript: string; satoshis: number }
  signFee: (tx: Transaction, vin: number) => Promise<UnlockingScript>
}): Promise<{ tx: Transaction; genesis: string }> {
  const feeSource = args.fee.tx.outputs[args.fee.vout]
  const changeSats = args.change?.satoshis ?? 0
  if (!feeSource || !Number.isSafeInteger(feeSource.satoshis) || !Number.isSafeInteger(args.minimumFee) ||
      args.minimumFee < 1 || feeSource.satoshis! - 1 - changeSats < args.minimumFee) {
    throw new Error('Insufficient beacon genesis funding')
  }
  const tx = new Transaction()
  tx.addInput({ sourceTransaction: args.fee.tx, sourceOutputIndex: args.fee.vout, sequence: 0xffffffff, unlockingScript: new UnlockingScript() })
  tx.addOutput({ satoshis: 1, lockingScript: bntBeaconLock(args.rules) })
  if (args.change && args.change.satoshis > 0) {
    tx.addOutput({ satoshis: args.change.satoshis, lockingScript: LockingScript.fromHex(args.change.lockingScript) })
  }
  tx.inputs[0]!.unlockingScript = UnlockingScript.fromHex((await args.signFee(Transaction.fromEF(tx.toEF()), 0)).toHex())
  if (!inputScriptValid(tx, 0)) throw new Error('Invalid beacon genesis signature')
  return { tx, genesis: `${tx.id('hex')}_0` }
}

/** BRC-253 §9: build a beacon release spend (hash secret or k disclosed release keys).
 * Writes no next beacon output. For key-set release, writes the mandatory
 * `OP_FALSE OP_RETURN "ipt release" <beacon outpoint> <priv1> ... <privk>` output.
 */
export async function buildIptReleaseSpend(args: {
  rules: Extract<BntRules, { mode: 'countersign' }>
  beacon: Coin
  fee: Coin
  minimumFee: number
  release:
    | { kind: 'hash'; secret: number[] }
    | { kind: 'keys'; privateKeys: string[]; signRelease: (tx: Transaction, vin: number, scope: number) => Promise<number[][]> }
  signFee: (tx: Transaction, vin: number) => Promise<UnlockingScript>
}): Promise<Transaction> {
  const ruleRelease = args.rules.release
  if (ruleRelease.kind !== args.release.kind) {
    throw new Error('Release kind does not match beacon rules')
  }
  const script = bntBeaconLock(args.rules)
  const source = args.beacon.tx.outputs[args.beacon.vout]
  const funding = args.fee.tx.outputs[args.fee.vout]
  if (!source || source.satoshis !== 1 || source.lockingScript.toHex() !== script.toHex()) {
    throw new Error('Invalid beacon source for release')
  }
  if (!funding || !Number.isSafeInteger(funding.satoshis) || funding.satoshis! < args.minimumFee) {
    throw new Error('Insufficient beacon release funding')
  }
  const beaconOutpoint = `${args.beacon.tx.id('hex')}_${args.beacon.vout}`
  const tx = new Transaction()
  tx.addInput({ sourceTransaction: args.beacon.tx, sourceOutputIndex: args.beacon.vout, sequence: 0xffffffff, unlockingScript: new UnlockingScript() })
  tx.addInput({ sourceTransaction: args.fee.tx, sourceOutputIndex: args.fee.vout, sequence: 0xffffffff, unlockingScript: new UnlockingScript() })
  if (args.release.kind === 'hash') {
    if (ruleRelease.kind !== 'hash' || args.release.secret.length !== 32 || hash160Hex(args.release.secret) !== ruleRelease.rel) {
      throw new Error('Release secret does not match beacon hash')
    }
    tx.addOutput({
      satoshis: 0,
      lockingScript: new LockingScript().writeOpCode(OP.OP_0).writeOpCode(OP.OP_RETURN).writeBin(Utils.toArray('ipt release', 'utf8')).writeBin(outpointBytes(beaconOutpoint)),
    })
    tx.inputs[0]!.unlockingScript = new UnlockingScript().writeBin([...args.release.secret]).writeOpCode(OP.OP_0)
  } else {
    if (ruleRelease.kind !== 'keys') {
      throw new Error('Release kind does not match beacon rules')
    }
    if (args.release.privateKeys.length < ruleRelease.k) {
      throw new Error('Not enough release private keys to meet threshold k')
    }
    const scalars = args.release.privateKeys.slice(0, ruleRelease.k).map((hex) => {
      const bytes = Utils.toArray(hex.trim().toLowerCase(), 'hex')
      if (bytes.length !== 32) throw new Error('Release private key must be 32 bytes')
      const pub = new PrivateKey(bytes).toPublicKey().encode(true, 'hex') as string
      if (!ruleRelease.keys.includes(pub)) throw new Error('Release private key does not match release set')
      return bytes
    })
    const disclosure = new LockingScript()
      .writeOpCode(OP.OP_0)
      .writeOpCode(OP.OP_RETURN)
      .writeBin(Utils.toArray('ipt release', 'utf8'))
      .writeBin(outpointBytes(beaconOutpoint))
    for (const s of scalars) disclosure.writeBin(s)
    tx.addOutput({ satoshis: 0, lockingScript: disclosure })
    const sigs = await args.release.signRelease(Transaction.fromEF(tx.toEF()), 0, BNT_ISSUER_SCOPE)
    const unlock = new UnlockingScript().writeOpCode(OP.OP_0)
    for (const sig of sigs) unlock.writeBin([...sig])
    unlock.writeOpCode(OP.OP_0)
    tx.inputs[0]!.unlockingScript = unlock
  }
  tx.inputs[1]!.unlockingScript = UnlockingScript.fromHex((await args.signFee(Transaction.fromEF(tx.toEF()), 1)).toHex())
  if (!inputScriptValid(tx, 0) || !inputScriptValid(tx, 1)) {
    throw new Error('Invalid beacon release signatures')
  }
  return tx
}

export type IptBeaconServiceHost = {
  chain: 'main' | 'test'
  rules: Extract<BntRules, { mode: 'countersign' }>
  genesis: string
  sil: number
  minimumFee: number
  nowSec?: () => number
  fundFee: () => Promise<{ fee: Coin; signFee: (tx: Transaction, vin: number) => Promise<UnlockingScript> }>
  signIssuer: (tx: Transaction, vin: number) => Promise<number[]>
  broadcast: (tx: Transaction) => Promise<void>
}

export type IptBeaconTickResult =
  | { status: 'fresh'; phase: IptPhase; nextRefreshAt: number }
  | { status: 'refreshed'; txid: string; tipOutpoint: string }
  | { status: 'replayed'; txid: string; kind: 'refresh' | 'retire' }
  | { status: 'ended'; phase: IptPhase }

/** Durable BRC-253 §9 beacon lifecycle service (refresh scheduling, retirement, restart recovery). */
export function createIptBeaconService(host: IptBeaconServiceHost) {
  const now = () => host.nowSec?.() ?? Math.floor(Date.now() / 1000)
  const load = (): DurableBeaconRecord => {
    const rec = readDurableBeacon(host.chain, host.genesis)
    if (!rec) throw new Error(`No durable beacon state initialized for ${host.genesis}`)
    return rec
  }
  const phaseOf = (rec: DurableBeaconRecord, atSec: number): IptPhase =>
    iptPhaseOf(
      [{ minedAt: rec.tipTime, retired: rec.retired, released: rec.released }],
      rec.sil,
      atSec,
    )

  return {
    init(genesisTx: Transaction, genesisTimeSec: number): DurableBeaconRecord {
      const existing = readDurableBeacon(host.chain, host.genesis)
      if (existing) return existing
      const rec: DurableBeaconRecord = {
        version: 1,
        genesis: host.genesis,
        sil: host.sil,
        tipOutpoint: host.genesis,
        tipTxHex: genesisTx.toHex(),
        tipTime: genesisTimeSec,
        retired: false,
        released: false,
      }
      writeDurableBeacon(host.chain, rec)
      return rec
    },

    state(): DurableBeaconRecord | null {
      return readDurableBeacon(host.chain, host.genesis)
    },

    markMined(tipOutpoint: string, tipTxHex: string, blockTimeSec: number, opts?: { retired?: boolean; released?: boolean }): DurableBeaconRecord {
      const rec = load()
      const next: DurableBeaconRecord = {
        ...rec,
        tipOutpoint,
        tipTxHex,
        tipTime: blockTimeSec,
        retired: rec.retired || opts?.retired === true,
        released: rec.released || opts?.released === true,
      }
      delete next.pendingSignedHex
      delete next.pendingKind
      writeDurableBeacon(host.chain, next)
      return next
    },

    async tick(): Promise<IptBeaconTickResult> {
      const rec = load()
      const atSec = now()
      const phase = phaseOf(rec, atSec)
      if (phase !== 'live') return { status: 'ended', phase }
      if (rec.pendingSignedHex && rec.pendingKind) {
        const pendingTx = Transaction.fromHex(rec.pendingSignedHex)
        await host.broadcast(pendingTx)
        const txid = pendingTx.id('hex')
        const next: DurableBeaconRecord = {
          ...rec,
          tipOutpoint: `${txid}_0`,
          tipTxHex: rec.pendingSignedHex,
          tipTime: atSec,
          retired: rec.pendingKind === 'retire' ? true : rec.retired,
        }
        delete next.pendingSignedHex
        delete next.pendingKind
        writeDurableBeacon(host.chain, next)
        return { status: 'replayed', txid, kind: rec.pendingKind }
      }
      const refreshAt = rec.tipTime + Math.floor(rec.sil / 2)
      if (atSec < refreshAt) {
        return { status: 'fresh', phase, nextRefreshAt: refreshAt }
      }
      const vout = Number(rec.tipOutpoint.split('_')[1])
      const beaconTx = Transaction.fromHex(rec.tipTxHex)
      const { fee, signFee } = await host.fundFee()
      const signed = await signIptBeaconSpend({
        rules: host.rules,
        genesis: host.genesis,
        beacon: { tx: beaconTx, vout },
        fee,
        retire: false,
        minimumFee: host.minimumFee,
        signIssuer: host.signIssuer,
        signFee,
      })
      const signedHex = signed.toHex()
      writeDurableBeacon(host.chain, { ...rec, pendingSignedHex: signedHex, pendingKind: 'refresh' })
      await host.broadcast(signed)
      const txid = signed.id('hex')
      const tipOutpoint = `${txid}_0`
      writeDurableBeacon(host.chain, {
        version: 1,
        genesis: rec.genesis,
        sil: rec.sil,
        tipOutpoint,
        tipTxHex: signedHex,
        tipTime: atSec,
        retired: false,
        released: false,
      })
      return { status: 'refreshed', txid, tipOutpoint }
    },

    async retire(): Promise<{ txid: string; finalBeaconOutpoint: string }> {
      const rec = load()
      const atSec = now()
      const phase = phaseOf(rec, atSec)
      if (phase !== 'live') throw new Error(`Cannot retire beacon in phase ${phase}`)
      const vout = Number(rec.tipOutpoint.split('_')[1])
      const beaconTx = Transaction.fromHex(rec.tipTxHex)
      const { fee, signFee } = await host.fundFee()
      const signed = await signIptBeaconSpend({
        rules: host.rules,
        genesis: host.genesis,
        beacon: { tx: beaconTx, vout },
        fee,
        retire: true,
        minimumFee: host.minimumFee,
        signIssuer: host.signIssuer,
        signFee,
      })
      const signedHex = signed.toHex()
      writeDurableBeacon(host.chain, { ...rec, pendingSignedHex: signedHex, pendingKind: 'retire' })
      await host.broadcast(signed)
      const txid = signed.id('hex')
      const finalBeaconOutpoint = `${txid}_0`
      writeDurableBeacon(host.chain, {
        version: 1,
        genesis: rec.genesis,
        sil: rec.sil,
        tipOutpoint: finalBeaconOutpoint,
        tipTxHex: signedHex,
        tipTime: atSec,
        retired: true,
        released: false,
      })
      return { txid, finalBeaconOutpoint }
    },
  }
}
