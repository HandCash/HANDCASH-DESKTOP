/**
 * Viewing a vault account another device holds.
 *
 * Viewing never moves an account and never builds a signing Toolbox for it:
 * the open runtime stays on the account this device holds, and the viewed
 * account paints only its identity-scoped cached balance (with its age), or
 * "unavailable" when none was ever read here. Never an invented zero.
 *
 * Spending from a viewed account moves it here quietly first
 * (`takeViewedAccountForSpend`): move, then switch, then the arrival merge.
 * Any failure throws before the switch completes the fence, so no spend can
 * run on an account this device does not hold. The `switchVaultAccount` and
 * `setActiveVaultAccountIndex` holding guards stay in force throughout.
 *
 * Shared `src/` layer: no desktop-only assumptions (Mobile inherits it).
 */
import { appendAppLog } from './appLog'
import { readTrustedBalanceSnapshot } from './balanceSnapshot'
import type { RemoteBrc39Head } from './historyRemoteProbe'
import type { Chain } from './vault'
import type { VaultMaster } from './vaultMaster'

export type AccountView = {
  masterIdentityKey: string
  accountIndex: number
  identityKey: string
  chain: Chain
  name: string
}

/** Display-only balance for a viewed account. Never spend authority. */
export type AccountViewBalance =
  | { kind: 'cached'; sats: number; readAt: number }
  | { kind: 'remote'; sats: number; readAt: number; actionCount: number | null }
  | { kind: 'loading' }
  | { kind: 'unavailable' }

type RemoteAccountProjection = {
  sats: number
  readAt: number
  actionCount: number | null
}

let current: AccountView | null = null
const listeners = new Set<() => void>()
const remoteProjections = new Map<string, RemoteAccountProjection>()
const probingKeys = new Set<string>()
const projectionFlights = new Map<string, Promise<AccountViewBalance>>()

function projectionKey(view: Pick<AccountView, 'identityKey' | 'chain'>): string {
  return `${view.chain}:${view.identityKey}`
}

function emit(): void {
  for (const listener of listeners) listener()
}

function emitProjectionUpdate(): void {
  // Clone `current` so useSyncExternalStore(subscribeAccountView, getAccountView)
  // sees a fresh snapshot reference when the remote projection resolves.
  if (current) current = { ...current }
  emit()
}

export function getAccountView(): AccountView | null {
  return current
}

export function viewAccount(view: AccountView): void {
  current = { ...view }
  emit()
}

export function clearAccountView(): void {
  if (current == null) return
  current = null
  emit()
}

export function subscribeAccountView(listener: () => void): () => void {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

export function accountViewBalance(view: Pick<AccountView, 'identityKey' | 'chain'>): AccountViewBalance {
  const snapshot = readTrustedBalanceSnapshot(view.identityKey, view.chain)
  const key = projectionKey(view)
  const remote = remoteProjections.get(key)
  if (remote && (!snapshot || snapshot.readAt === 0 || remote.readAt >= snapshot.readAt)) {
    return { kind: 'remote', sats: remote.sats, readAt: remote.readAt, actionCount: remote.actionCount }
  }
  if (snapshot) return { kind: 'cached', sats: snapshot.sats, readAt: snapshot.readAt }
  if (probingKeys.has(key)) return { kind: 'loading' }
  return { kind: 'unavailable' }
}

/** Spendable-display sats from a viewed-account balance, or null when unavailable/loading. */
export function accountViewSats(balance: AccountViewBalance): number | null {
  return balance.kind === 'cached' || balance.kind === 'remote' ? balance.sats : null
}

export type AccountViewProjectionDeps = {
  probe?: (view: AccountView, master: VaultMaster) => Promise<RemoteBrc39Head | null>
  now?: () => number
}

async function defaultProbeRemote(view: AccountView, master: VaultMaster): Promise<RemoteBrc39Head | null> {
  const [{ rootKeyHexForAccount }, { getHistoryBackupPrefs, historyBackupObjectUrl }, { probeRemoteBrc39 }] =
    await Promise.all([
      import('./vaultAccounts'),
      import('./historyBackupPrefs'),
      import('./historyRemoteProbe'),
    ])
  let url: string
  try {
    url = historyBackupObjectUrl(view.identityKey, getHistoryBackupPrefs())
  } catch {
    return null
  }
  const rootKeyHex = rootKeyHexForAccount(master, view.accountIndex)
  return probeRemoteBrc39(rootKeyHex, url)
}

/**
 * Load a read-only remote display projection for a viewed account (single
 * authenticated BRC-39 HEAD request). Never downloads into IndexedDB, never
 * opens a signing Toolbox, and never invents a zero balance.
 */
export function loadAccountViewProjection(
  view: AccountView,
  master: VaultMaster,
  deps?: AccountViewProjectionDeps,
): Promise<AccountViewBalance> {
  const key = projectionKey(view)
  const existing = projectionFlights.get(key)
  if (existing) return existing
  const hadKnown =
    remoteProjections.has(key) || readTrustedBalanceSnapshot(view.identityKey, view.chain) != null
  probingKeys.add(key)
  if (!hadKnown) emitProjectionUpdate()
  const probe = deps?.probe ?? defaultProbeRemote
  const now = deps?.now ?? Date.now
  const run = (async (): Promise<AccountViewBalance> => {
    try {
      const head = await probe(view, master)
      if (head?.kind === 'present' && head.spendableSats != null) {
        remoteProjections.set(key, {
          sats: head.spendableSats,
          readAt: head.exportedAt ?? now(),
          actionCount: head.actionCount ?? null,
        })
      }
    } catch {
      /* Display-only projection: fall back to cached snapshot or unavailable. */
    } finally {
      probingKeys.delete(key)
      projectionFlights.delete(key)
      emitProjectionUpdate()
    }
    return accountViewBalance(view)
  })()
  projectionFlights.set(key, run)
  return run
}

export function resetAccountViewProjectionsForTest(): void {
  remoteProjections.clear()
  probingKeys.clear()
  projectionFlights.clear()
}

export type TakeForSpendSteps<W> = {
  move: (args: { master: VaultMaster; index: number }) => Promise<{ ok: true } | { ok: false; message: string }>
  /** Open the moved account; the holding guard refuses it unless the move landed. */
  switchTo: (index: number) => Promise<W>
  /** Merge the history the previous holder flushed; throws if it cannot be trusted. */
  arrive: () => Promise<void>
}

const inFlight = new Map<string, Promise<unknown>>()

type OpenWallet = Awaited<ReturnType<typeof import('./session').switchVaultAccount>>

/**
 * Production steps: `moveAccountHere`, then `switchVaultAccount` from the open
 * account (its holding guard refuses unless the move landed), then the
 * fail-closed arrival merge. `onSwitched` paints the new account.
 */
export async function defaultTakeSteps(
  from: { vaultMaster: VaultMaster; handle: string; chain: Chain; mnemonic?: string | null },
  onSwitched: (wallet: OpenWallet) => void,
): Promise<TakeForSpendSteps<OpenWallet>> {
  const [{ moveAccountHere }, { switchVaultAccount }, { mergeArrivedForSpend }] = await Promise.all([
    import('./accountMove'),
    import('./session'),
    import('./spendArrival'),
  ])
  return {
    move: async ({ master, index }) => {
      const result = await moveAccountHere({ master, index })
      return result.kind === 'moved' ? { ok: true } : { ok: false, message: result.message }
    },
    switchTo: async (index) => {
      const wallet = await switchVaultAccount({ ...from, accountIndex: index })
      onSwitched(wallet)
      return wallet
    },
    arrive: mergeArrivedForSpend,
  }
}

/**
 * Bring the viewed account here so a spend can run from it. Resolves with the
 * switched-to wallet once this device holds it and its history is merged;
 * rejects with plain copy otherwise, leaving the current account open.
 */
export function takeViewedAccountForSpend<W>(
  args: { view: AccountView; master: VaultMaster },
  steps: TakeForSpendSteps<W>,
): Promise<W> {
  const key = args.view.identityKey
  const existing = inFlight.get(key)
  if (existing) return existing as Promise<W>
  const run = (async () => {
    appendAppLog('info', `[account-holding] spend from viewed a${args.view.accountIndex} — moving it here`)
    const moved = await steps.move({ master: args.master, index: args.view.accountIndex })
    if (!moved.ok) throw new Error(moved.message)
    const wallet = await steps.switchTo(args.view.accountIndex)
    // A merge that fails leaves coins the old holder may already have spent;
    // the spend-time refusal re-checks holding before anything signs.
    await steps.arrive()
    if (current?.identityKey === key) clearAccountView()
    return wallet
  })().finally(() => {
    inFlight.delete(key)
  })
  inFlight.set(key, run)
  return run
}
