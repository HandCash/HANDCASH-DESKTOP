import { errorText } from './errorText'
import { Beef, Transaction, type WalletInterface } from '@bsv/sdk'
import { withVisibleOnChainBeef } from './legacyBeef'
import { alreadyInternalizedError } from './peerIngestHelpers'
import { broadcastAtomicBeef } from './sendBrc29Payment'

function rawTxBytes(args: unknown): { bytes: number[]; isPlainArray: boolean } {
  const value =
    args && typeof args === 'object' && !Array.isArray(args)
      ? (args as { tx?: unknown }).tx
      : undefined
  if (value instanceof Uint8Array) {
    if (value.length === 0) {
      throw new Error('The tx parameter must be valid AtomicBEEF')
    }
    return { bytes: Array.from(value), isPlainArray: false }
  }
  if (
    !Array.isArray(value) ||
    value.length === 0 ||
    !value.every(
      (byte) =>
        Number.isInteger(byte) &&
        Number(byte) >= 0 &&
        Number(byte) <= 255,
    )
  ) {
    throw new Error('The tx parameter must be valid AtomicBEEF')
  }
  return { bytes: value.map(Number), isPlainArray: true }
}

function parseTransactionAndAtomicBeef(bytes: number[]): {
  transaction: Transaction
  atomic: number[]
  upgradedFromLegacy: boolean
} {
  try {
    const transaction = Transaction.fromAtomicBEEF(Uint8Array.from(bytes))
    return { transaction, atomic: bytes, upgradedFromLegacy: false }
  } catch {
    let beef: Beef
    try {
      beef = Beef.fromBinary(bytes)
    } catch {
      throw new Error('The tx parameter must be valid AtomicBEEF')
    }
    if (beef.atomicTxid != null) {
      throw new Error('The tx parameter must be valid AtomicBEEF')
    }
    const subject = beef.txs[beef.txs.length - 1]?.tx
    if (!subject) {
      throw new Error('The tx parameter must be valid AtomicBEEF')
    }
    const txid = subject.id('hex')
    return {
      transaction: subject,
      atomic: beef.toBinaryAtomic(txid),
      upgradedFromLegacy: true,
    }
  }
}

/** What this call credits: the requested output indexes, priced from the BEEF. */
function creditedSatoshis(transaction: Transaction, args: unknown): number {
  const outputs =
    args && typeof args === 'object' && Array.isArray((args as { outputs?: unknown }).outputs)
      ? (args as { outputs: Array<{ outputIndex?: unknown }> }).outputs
      : []
  const seen = new Set<number>()
  let total = 0
  for (const output of outputs) {
    const index = Number(output?.outputIndex)
    if (!Number.isInteger(index) || index < 0 || seen.has(index)) continue
    seen.add(index)
    total += Number(transaction.outputs[index]?.satoshis || 0)
  }
  return total
}

/**
 * Import an app-supplied Atomic BEEF. The BEEF (plus remittance on the
 * BRC-100 call) is the exchange — SPV-valid locally. Arcade postBeef is a
 * propagation double-check and must not delay crediting the wallet.
 */
export async function internalizeActionWithBroadcast(
  wallet: WalletInterface,
  args: unknown,
  originator?: string,
): Promise<unknown> {
  const { bytes, isPlainArray } = rawTxBytes(args)
  const { transaction, atomic, upgradedFromLegacy } =
    parseTransactionAndAtomicBeef(bytes)
  const txid = transaction.id('hex')
  const walletArgs =
    isPlainArray && !upgradedFromLegacy
      ? args
      : { ...(args as Record<string, unknown>), tx: atomic }
  // A BRC-29 remittance names the output but not its value, and the toolbox
  // answers a bare `{ accepted: true }`. Activity, the receive sound and the
  // mobile notification are all driven off the credited amount, so a reply
  // without it left money that had already landed with no row and no
  // notification — the balance moved and nothing else did. We parsed the BEEF
  // to get here, so say what this call actually credited on every path.
  const satoshis = creditedSatoshis(transaction, args)

  let result: unknown
  try {
    const started = Date.now()
    const accepted = await withVisibleOnChainBeef(() =>
      wallet.internalizeAction(walletArgs as never, originator),
    )
    const ms = Date.now() - started
    if (ms >= 250) console.info(`[spend] internalize done ${ms}ms`)
    const acceptedObj =
      accepted && typeof accepted === 'object' && !Array.isArray(accepted)
        ? (accepted as unknown as Record<string, unknown>)
        : { accepted: true }
    result = {
      ...acceptedObj,
      txid,
      satoshis: acceptedObj.isMerge === true ? 0 : satoshis,
    }
  } catch (error) {
    if (!alreadyInternalizedError(error)) throw error
    result = { accepted: true, isMerge: true, txid, satoshis: 0 }
  }

  void broadcastAtomicBeef(txid, atomic)
    .then((submitted) => {
      console.info(
        `[internalize] ${txid.slice(0, 12)}… credited locally arcadeSubmitted=${String(submitted)}`,
      )
    })
    .catch((err) => {
      console.warn(
        `[internalize] ${txid.slice(0, 12)}… Arcade double-check failed`,
        errorText(err),
      )
    })
  return result
}
