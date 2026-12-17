/**
 * Recover from a transaction: claim the item tips in one txid that pay this
 * wallet's address.
 *
 * An install whose history backup never held a received item may not find it
 * again from keys alone. The sender's txid can: every 1-sat output of that
 * transaction locked to `active.address` and proven unspent goes through the
 * same classification and import as chain ingest.
 */
import { Transaction } from '@bsv/sdk'
import { scriptPaysAddress } from './ordinalOwnership'
import { getActiveWallet } from './session'
import { classifyLegacyUtxos, fetchRawTxHex, importOneSatOrdinals } from './oneSatImport'
import { outpointProvenUnspent } from './staleOutputRelease'
import type { LegacyUtxo } from './legacyScan'

export type RecoverFromTxResult = Readonly<{
  /** 1-sat outputs of the transaction locked to this wallet. */
  ours: number
  /** Of those, not proven unspent — spent, or the explorers did not answer. */
  spent: number
  items: number
  /** Ours, unspent, and not an item this wallet can name (tokens included). */
  unrecognized: number
  /** Named items the import guard passed over: already imported, in flight, or backing off. */
  skipped: number
}>

const TXID_RE = /^[0-9a-f]{64}$/

export function parseRecoverTxid(raw: string): string {
  const txid = raw.trim().toLowerCase()
  if (!TXID_RE.test(txid)) throw new Error('Enter a 64-character transaction id.')
  return txid
}

export async function recoverFromTx(
  rawTxid: string,
  opts: {
    only?: ReadonlySet<string>
    /** Outpoints the caller just proved unspent on chain; not asked again. */
    provenUnspent?: ReadonlySet<string>
  } = {},
): Promise<RecoverFromTxResult> {
  const txid = parseRecoverTxid(rawTxid)
  const active = getActiveWallet()
  if (!active) throw new Error('Unlock the wallet first.')

  const hex = await fetchRawTxHex(txid, active.chain, { pinMiss: false })
  if (!hex) throw new Error('Transaction not found on chain.')
  const tx = Transaction.fromHex(hex)

  const ours: LegacyUtxo[] = []
  tx.outputs.forEach((out, vout) => {
    if (out.satoshis !== 1) return
    if (!scriptPaysAddress(out.lockingScript.toHex(), active.address)) return
    if (opts.only && !opts.only.has(`${txid}.${vout}`)) return
    ours.push({ outpoint: `${txid}.${vout}`, txid, vout, satoshis: 1 })
  })

  const live: LegacyUtxo[] = []
  for (const u of ours) {
    if (opts.provenUnspent?.has(u.outpoint) || (await outpointProvenUnspent(active, u.outpoint))) {
      live.push(u)
    }
  }

  const { oneSats, heldOneSats } = await classifyLegacyUtxos(live, active.chain)
  let items = 0
  if (oneSats.length > 0) {
    const result = await importOneSatOrdinals(oneSats, active)
    if (result.failed > 0) throw new Error(result.errors[0] ?? 'Item import failed.')
    items = result.imported
  }

  const outcome: RecoverFromTxResult = {
    ours: ours.length,
    spent: ours.length - live.length,
    items,
    unrecognized: heldOneSats.length,
    skipped: oneSats.length - items,
  }
  console.info(
    `[recover-tx] ${txid.slice(0, 12)} ours=${outcome.ours} spent=${outcome.spent} items=${items} unrecognized=${outcome.unrecognized} skipped=${outcome.skipped}`,
  )
  return outcome
}

export type RecoverAnyFromTxResult = RecoverFromTxResult & Readonly<{
  /** Newly swept BSV funding outputs (>1 sat) paying root or rotating receive addresses. */
  funding: number
  /** Satoshis recovered from newly swept BSV funding outputs. */
  fundingSats: number
  /** Same-vault BRC-29 payment notices ingested for this txid. */
  brc29: number
}>

/**
 * Full transaction recovery for Settings → Recover from transaction:
 * 1. Ingests any local same-vault sibling BRC-29 notice for `rawTxid`.
 * 2. Scans `rawTxid` for unspent BSV funding outputs (>1 sat) paying either the
 *    legacy root P2PKH address or any issued rotating BSV receive address.
 * 3. Claims any unspent 1-sat outputs on the root address into the `1sat` basket.
 */
export async function recoverAnyFromTx(rawTxid: string): Promise<RecoverAnyFromTxResult> {
  const txid = parseRecoverTxid(rawTxid)
  const active = getActiveWallet()
  if (!active) throw new Error('Unlock the wallet first.')

  let brc29 = 0
  if (active.identityKey) {
    try {
      const [{ collectLocalSameVaultBrc29Hints }, { internalizeBrc29Payment }] = await Promise.all([
        import('./pendingBrc29Outbox'),
        import('./sendBrc29Payment'),
      ])
      const hints = (
        await collectLocalSameVaultBrc29Hints({
          identityKey: active.identityKey,
          chain: active.chain,
          accountIndex: active.accountIndex ?? 0,
          vaultMaster: active.vaultMaster,
        })
      ).filter((h) => h.txid.trim().toLowerCase() === txid)
      for (const hint of hints) {
        const res = await internalizeBrc29Payment({
          txid,
          remittance: {
            derivationPrefix: hint.derivationPrefix,
            derivationSuffix: hint.derivationSuffix,
            outputIndex: hint.vout,
          },
          senderIdentityKey: hint.senderIdentityKey,
          tx: hint.atomicBeef,
          satoshis: hint.satoshis,
        })
        if (res.accepted) brc29 += 1
      }
    } catch {
      // Same-vault local lookup is best-effort; continue to on-chain scan.
    }
  }

  const hex = await fetchRawTxHex(txid, active.chain, { pinMiss: false })
  if (!hex) {
    if (brc29 > 0) {
      return { ours: 0, spent: 0, items: 0, unrecognized: 0, skipped: 0, funding: 0, fundingSats: 0, brc29 }
    }
    throw new Error('Transaction not found on chain.')
  }
  const tx = Transaction.fromHex(hex)

  // Collect own legacy root + issued rotating BSV receive addresses.
  const targets: Array<{ address: string; keyHex?: string }> = [
    { address: active.address, keyHex: active.rootKeyHex },
  ]
  try {
    const { listIssuedBsvReceiveAddresses } = await import('./bsvReceiveAddress')
    for (const entry of listIssuedBsvReceiveAddresses(active)) {
      if (entry.address && entry.address !== active.address) {
        targets.push({ address: entry.address, keyHex: entry.key.toHex() })
      }
    }
  } catch {
    // Root address still scanned.
  }

  const fundingCandidates: LegacyUtxo[] = []
  const spendKeys = new Map<string, string>()
  tx.outputs.forEach((out, vout) => {
    const sats = out.satoshis ?? 0
    if (sats <= 1) return
    const scriptHex = out.lockingScript.toHex()
    const hit = targets.find((t) => scriptPaysAddress(scriptHex, t.address))
    if (!hit) return
    const outpoint = `${txid}.${vout}`
    fundingCandidates.push({ outpoint, txid, vout, satoshis: sats })
    if (hit.keyHex) spendKeys.set(outpoint.toLowerCase(), hit.keyHex)
  })

  let funding = 0
  let fundingSats = 0
  if (fundingCandidates.length > 0) {
    const liveFunding: LegacyUtxo[] = []
    for (const u of fundingCandidates) {
      if (await outpointProvenUnspent(active, u.outpoint)) liveFunding.push(u)
    }
    if (liveFunding.length > 0) {
      const { importLegacyUtxos } = await import('./legacyScan')
      const swept = await importLegacyUtxos(liveFunding, active, {
        spendKeys: spendKeys.size > 0 ? spendKeys : undefined,
      })
      funding = swept.imported
      fundingSats = swept.importedReceipts.reduce((sum, r) => sum + (r.satoshis || 0), 0)
    }
  }

  const itemOutcome = await recoverFromTx(txid)
  return {
    ...itemOutcome,
    funding,
    fundingSats,
    brc29,
  }
}
