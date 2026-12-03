/**
 * Solana (SOL) + SPL / Token-2022 wallet engine.
 *
 * Privacy-first: per-account Ed25519 keys derived from rootKeyHex, direct
 * Solana JSON-RPC (never HandCash-proxied), offline SPL metadata registry.
 * Gated behind Settings -> Labs 'solana'.
 */
import { CoinPrivateKey } from '../primitives/coinCrypto'
import { storageRegistry } from '../../storage/registry'
import { accountLocalKey } from '../accountLocalKeys'
import { recordAppActivity, WALLET_ACTIVITY_ORIGIN } from '../appActivity'
import { durableGetItem, durableSetItem } from '../durableStorage'
import { isLabEnabled, subscribeLabs } from '../labs'
import { assertOnlineForPayment } from '../paymentPolicy'
import type { ActiveWallet } from '../session'
import { moveIfHeldElsewhere, spendNeedsMove } from '../spendAutoMove'
import { activeAccountSpendRefusal } from '../vaultAccountHolding'
import { getWalletRuntime } from '../walletRuntime'
import { assertSolanaAddress, isSolanaAddress } from './base58'
import { solanaKeypairFromRoot, type SolanaKeypair } from './keys'
import { TOKEN_PROGRAM_ID, deriveAssociatedTokenAddress } from './pda'
import { createSolanaRpc, fetchAllSplTokenAccounts, type SolanaRpc } from './rpc'
import {
  SOL_BASE_FEE_LAMPORTS,
  SOL_DECIMALS,
  SPL_ATA_RENT_FALLBACK_LAMPORTS,
  formatLamports,
  formatUnits,
  resolveSplTokenMeta,
} from './tokens'
import { buildSolTransferTx, buildSplTransferTx } from './tx'

const POSITIVE_INT = /^[1-9][0-9]*$/
const SPL_ACCOUNT_BYTES = 165
const WATCH_INTERVAL_MS = 45_000

export type SolanaTokenHolding = {
  mint: string
  ata: string
  amount: string
  decimals: number
  tokenProgram: string
  symbol: string
  name: string
  usdPeg?: number
  accent?: string
}

type SolanaStore = {
  lamports: string
  tokens: SolanaTokenHolding[]
  updatedAt: number
}

export type SendSolArgs = {
  address?: unknown
  lamports?: unknown
  amount?: unknown
  identityKey?: unknown
}

export type SendSplArgs = {
  address?: unknown
  mint?: unknown
  amount?: unknown
  decimals?: number
  tokenProgram?: string
  identityKey?: unknown
}

export type SendSolanaResult = {
  signature: string
  amount: string
  feeLamports: string
  ataRentLamports?: string
  status: 'sent'
}

export class SolanaRefusalError extends Error {
  constructor(
    readonly reason:
      | 'lab-off'
      | 'bad-args'
      | 'own-address'
      | 'insufficient'
      | 'insufficient-sol-fee'
      | 'held-elsewhere'
      | 'unsupported-recipient',
    message: string,
  ) {
    super(message)
    this.name = 'SolanaRefusalError'
  }
}

const listeners = new Set<() => void>()
let rpcOverride: SolanaRpc | null = null
let watchTimer: ReturnType<typeof setInterval> | null = null
let labUnsub: (() => void) | null = null

export function solanaLabEnabled(): boolean {
  return isLabEnabled('solana')
}

function storeKey(): string {
  return accountLocalKey(storageRegistry.solana.key)
}

function readStore(): SolanaStore {
  try {
    const raw = durableGetItem(storeKey())
    if (!raw) return { lamports: '0', tokens: [], updatedAt: 0 }
    const parsed = JSON.parse(raw) as Partial<SolanaStore>
    if (!parsed || typeof parsed.lamports !== 'string') return { lamports: '0', tokens: [], updatedAt: 0 }
    const tokens = Array.isArray(parsed.tokens)
      ? parsed.tokens.filter((t) => t && typeof t.mint === 'string' && typeof t.amount === 'string')
      : []
    return { lamports: parsed.lamports, tokens, updatedAt: Number(parsed.updatedAt) || 0 }
  } catch {
    return { lamports: '0', tokens: [], updatedAt: 0 }
  }
}

function writeStore(next: SolanaStore): void {
  durableSetItem(storeKey(), JSON.stringify(next))
  for (const listener of listeners) listener()
}

function requireActive(): ActiveWallet {
  const active = getWalletRuntime()?.instance
  if (!active) throw new Error('No wallet unlocked')
  return active
}

function refuse(reason: SolanaRefusalError['reason'], message: string): never {
  throw new SolanaRefusalError(reason, message)
}

function requireLab(): void {
  if (!solanaLabEnabled()) {
    refuse('lab-off', 'Turn on Solana & SPL tokens under Settings -> Labs first.')
  }
}

function rpc(): SolanaRpc {
  return rpcOverride ?? createSolanaRpc()
}

function keypairOf(active: ActiveWallet): SolanaKeypair {
  return solanaKeypairFromRoot(CoinPrivateKey.fromHex(active.rootKeyHex))
}

function positiveInt(raw: unknown, label: string): bigint {
  if (typeof raw !== 'string' || !POSITIVE_INT.test(raw)) {
    refuse('bad-args', `${label} must be a positive integer`)
  }
  return BigInt(raw)
}

function getAddress(): string {
  requireLab()
  return keypairOf(requireActive()).address
}

function readBalance(): { spendable: string; confirming: string } {
  if (!solanaLabEnabled() || !getWalletRuntime()?.instance) return { spendable: '0', confirming: '0' }
  return { spendable: readStore().lamports, confirming: '0' }
}

function readTokens(): SolanaTokenHolding[] {
  if (!solanaLabEnabled() || !getWalletRuntime()?.instance) return []
  return readStore().tokens
}

function preflightCommon(active: ActiveWallet, address: unknown, identityKey: unknown): string {
  requireLab()
  const heldElsewhere = activeAccountSpendRefusal(active)
  if (heldElsewhere && !spendNeedsMove(heldElsewhere)) refuse('held-elsewhere', heldElsewhere)
  if (identityKey != null && String(identityKey).trim() !== '') {
    refuse('unsupported-recipient', 'Solana pays a Solana address, not a HandCash identity.')
  }
  if (!isSolanaAddress(address)) refuse('bad-args', 'Enter a valid Solana address')
  const to = assertSolanaAddress(address)
  const own = keypairOf(active).address
  if (to === own) {
    refuse('own-address', 'That is this wallet own Solana address; sending to it only spends the network fee.')
  }
  return to
}

function preflightSendSol(args: SendSolArgs): void {
  const active = requireActive()
  preflightCommon(active, args.address, args.identityKey)
  const lamports = positiveInt(args.lamports ?? args.amount, 'SOL lamports')
  const ready = BigInt(readStore().lamports)
  if (ready < lamports + SOL_BASE_FEE_LAMPORTS) {
    refuse(
      'insufficient',
      `This wallet can spend ${formatLamports(ready)} SOL (needs ${formatLamports(lamports + SOL_BASE_FEE_LAMPORTS)} SOL including fee).`,
    )
  }
}

function preflightSendSpl(args: SendSplArgs): void {
  const active = requireActive()
  preflightCommon(active, args.address, args.identityKey)
  if (!isSolanaAddress(args.mint)) refuse('bad-args', 'Invalid SPL token mint')
  const amount = positiveInt(args.amount, 'Token amount')
  const store = readStore()
  const holding = store.tokens.find((t) => t.mint === args.mint)
  const available = BigInt(holding?.amount ?? '0')
  if (available < amount) {
    const decimals = holding?.decimals ?? args.decimals ?? 0
    const sym = holding?.symbol ?? 'tokens'
    refuse('insufficient', `This wallet holds ${formatUnits(available, decimals)} ${sym}, less than ${formatUnits(amount, decimals)} ${sym}.`)
  }
  const solReady = BigInt(store.lamports)
  if (solReady < SOL_BASE_FEE_LAMPORTS) {
    refuse('insufficient-sol-fee', `Need at least ${formatLamports(SOL_BASE_FEE_LAMPORTS)} SOL to pay the Solana network fee.`)
  }
}

async function refresh(): Promise<{ address: string; lamports: string; tokens: SolanaTokenHolding[] }> {
  requireLab()
  const active = requireActive()
  const { address } = keypairOf(active)
  const client = rpc()
  const [lamports, rawTokens] = await Promise.all([
    client.getBalance(address),
    fetchAllSplTokenAccounts(client, address),
  ])

  const byMint = new Map<string, SolanaTokenHolding>()
  for (const acct of rawTokens) {
    const amt = BigInt(acct.amount)
    if (amt <= 0n) continue
    const prev = byMint.get(acct.mint)
    const meta = resolveSplTokenMeta(acct.mint, acct.decimals)
    if (!prev) {
      byMint.set(acct.mint, {
        mint: acct.mint,
        ata: acct.pubkey,
        amount: amt.toString(),
        decimals: acct.decimals,
        tokenProgram: acct.tokenProgram,
        symbol: meta.symbol,
        name: meta.name,
        usdPeg: meta.usdPeg,
        accent: meta.accent,
      })
    } else {
      prev.amount = (BigInt(prev.amount) + amt).toString()
    }
  }

  const tokens = Array.from(byMint.values()).sort((a, b) => a.symbol.localeCompare(b.symbol))
  writeStore({ lamports: lamports.toString(), tokens, updatedAt: Date.now() })
  return { address, lamports: lamports.toString(), tokens }
}

async function estimateSplSendFee(args: {
  to: string
  mint: string
  tokenProgram?: string
}): Promise<{ feeLamports: bigint; ataRentLamports: bigint; needsAtaCreation: boolean }> {
  requireLab()
  const to = assertSolanaAddress(args.to)
  const mint = assertSolanaAddress(args.mint)
  const tokenProgram = args.tokenProgram ?? TOKEN_PROGRAM_ID
  const destAta = deriveAssociatedTokenAddress(to, mint, tokenProgram)
  const client = rpc()
  const info = await client.getAccountInfo(destAta)
  if (info.exists) {
    return { feeLamports: SOL_BASE_FEE_LAMPORTS, ataRentLamports: 0n, needsAtaCreation: false }
  }
  const rent = await client.getMinimumBalanceForRentExemption(SPL_ACCOUNT_BYTES).catch(() => SPL_ATA_RENT_FALLBACK_LAMPORTS)
  return { feeLamports: SOL_BASE_FEE_LAMPORTS, ataRentLamports: rent, needsAtaCreation: true }
}

async function ensureHoldingReadyForSpend(): Promise<ActiveWallet> {
  await moveIfHeldElsewhere(requireActive())
  const active = requireActive()
  const refusal = activeAccountSpendRefusal(active)
  if (refusal) refuse('held-elsewhere', refusal)
  const { ensureHoldingFresh } = await import('../accountMove')
  await ensureHoldingFresh(active)
  const postRefusal = activeAccountSpendRefusal(active)
  if (postRefusal) refuse('held-elsewhere', postRefusal)
  return active
}

async function sendSol(args: SendSolArgs, opts?: { toLabel?: string; origin?: string }): Promise<SendSolanaResult> {
  assertOnlineForPayment()
  preflightSendSol(args)
  const active = await ensureHoldingReadyForSpend()
  const lamports = positiveInt(args.lamports ?? args.amount, 'SOL lamports')
  const to = assertSolanaAddress(args.address)
  const { seed } = keypairOf(active)
  const client = rpc()
  const { blockhash } = await client.getLatestBlockhash()
  const tx = buildSolTransferTx({ fromSeed: seed, to, lamports, recentBlockhash: blockhash })
  const signature = await client.sendTransaction(tx.serialized)
  const store = readStore()
  const remaining = BigInt(store.lamports) - lamports - SOL_BASE_FEE_LAMPORTS
  writeStore({ ...store, lamports: (remaining > 0n ? remaining : 0n).toString(), updatedAt: Date.now() })
  recordAppActivity({
    origin: opts?.origin ?? WALLET_ACTIVITY_ORIGIN,
    kind: 'spent',
    sats: 0,
    method: 'sol-send',
    txid: signature,
    note: opts?.toLabel ? `To ${opts.toLabel} · ${formatLamports(SOL_BASE_FEE_LAMPORTS)} SOL fee` : `${formatLamports(SOL_BASE_FEE_LAMPORTS)} SOL fee`,
    item: {
      name: 'SOL',
      origin: 'sol',
      amt: lamports.toString(),
      dec: SOL_DECIMALS,
    },
  })
  void refresh().catch(() => {})
  return { signature, amount: lamports.toString(), feeLamports: SOL_BASE_FEE_LAMPORTS.toString(), status: 'sent' }
}

async function sendSplToken(args: SendSplArgs, opts?: { toLabel?: string; origin?: string }): Promise<SendSolanaResult> {
  assertOnlineForPayment()
  preflightSendSpl(args)
  const active = await ensureHoldingReadyForSpend()
  const to = assertSolanaAddress(args.address)
  const mint = assertSolanaAddress(args.mint)
  const amount = positiveInt(args.amount, 'Token amount')
  const store = readStore()
  const holding = store.tokens.find((t) => t.mint === mint)
  const decimals = holding?.decimals ?? args.decimals
  if (decimals == null) refuse('bad-args', 'Unknown SPL token decimals')
  const tokenProgram = holding?.tokenProgram ?? args.tokenProgram ?? TOKEN_PROGRAM_ID
  const sym = holding?.symbol ?? resolveSplTokenMeta(mint, decimals).symbol

  const client = rpc()
  const destAta = deriveAssociatedTokenAddress(to, mint, tokenProgram)
  const destInfo = await client.getAccountInfo(destAta)
  const needsAta = !destInfo.exists
  const ataRent = needsAta
    ? await client.getMinimumBalanceForRentExemption(SPL_ACCOUNT_BYTES).catch(() => SPL_ATA_RENT_FALLBACK_LAMPORTS)
    : 0n
  const totalSolNeeded = SOL_BASE_FEE_LAMPORTS + ataRent
  const solReady = BigInt(store.lamports)
  if (solReady < totalSolNeeded) {
    refuse(
      'insufficient-sol-fee',
      needsAta
        ? `Need ${formatLamports(totalSolNeeded)} SOL for network fee and recipient token account rent.`
        : `Need ${formatLamports(totalSolNeeded)} SOL for the Solana network fee.`,
    )
  }

  const { seed } = keypairOf(active)
  const { blockhash } = await client.getLatestBlockhash()
  const tx = buildSplTransferTx({
    fromSeed: seed,
    to,
    mint,
    amount,
    decimals,
    tokenProgramId: tokenProgram,
    createRecipientAta: needsAta,
    recentBlockhash: blockhash,
  })
  const signature = await client.sendTransaction(tx.serialized)

  const nextSol = solReady - totalSolNeeded
  const nextTokens = store.tokens
    .map((t) => (t.mint === mint ? { ...t, amount: (BigInt(t.amount) - amount).toString() } : t))
    .filter((t) => BigInt(t.amount) > 0n)
  writeStore({ lamports: (nextSol > 0n ? nextSol : 0n).toString(), tokens: nextTokens, updatedAt: Date.now() })
  recordAppActivity({
    origin: opts?.origin ?? WALLET_ACTIVITY_ORIGIN,
    kind: 'spent',
    sats: 0,
    method: 'spl-send',
    txid: signature,
    note: opts?.toLabel
      ? `To ${opts.toLabel} · ${formatLamports(totalSolNeeded)} SOL fee`
      : `${formatLamports(totalSolNeeded)} SOL fee`,
    item: {
      name: sym,
      origin: `spl:${mint}`,
      amt: amount.toString(),
      dec: decimals,
    },
  })
  void refresh().catch(() => {})
  return {
    signature,
    amount: amount.toString(),
    feeLamports: SOL_BASE_FEE_LAMPORTS.toString(),
    ataRentLamports: ataRent.toString(),
    status: 'sent',
  }
}

function startWatcher(): void {
  stopWatcher()
  const tick = () => {
    if (!solanaLabEnabled() || !getWalletRuntime()?.instance) return
    void refresh().catch(() => {})
  }
  if (solanaLabEnabled()) tick()
  watchTimer = setInterval(tick, WATCH_INTERVAL_MS)
  labUnsub = subscribeLabs(() => {
    if (solanaLabEnabled()) tick()
    for (const listener of listeners) listener()
  })
}

function stopWatcher(): void {
  if (watchTimer) {
    clearInterval(watchTimer)
    watchTimer = null
  }
  if (labUnsub) {
    labUnsub()
    labUnsub = null
  }
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

function setRpcForTest(next: SolanaRpc | null): void {
  rpcOverride = next
}

export const solanaWallet = {
  chain: 'sol' as const,
  getAddress,
  readBalance,
  readTokens,
  refresh,
  preflightSendSol,
  preflightSendSpl,
  estimateSplSendFee,
  sendSol,
  sendSplToken,
  startWatcher,
  stopWatcher,
  subscribe,
  setRpcForTest,
}
