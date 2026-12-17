/**
 * Change the vault's history backup host without losing track of who holds
 * which wallet.
 *
 * The holder records sit on the backup host (`accountHolderRecord.ts`), so a
 * host change is also a move of those records. The order is:
 *
 * 1. Refuse on local state (`historyHostGuard.ts`): a wallet held elsewhere, a
 *    move running.
 * 2. Read the candidate host, changing nothing: it must answer, support holder
 *    records, and not already name another install as holder of a wallet held
 *    here.
 * 3. Save the host, then publish this install's holder records to it
 *    (`checkVaultAccountHoldings`). A publish that cannot finish puts the old
 *    host back.
 *
 * Nothing is ever deleted from the old host. A record that is missing or old
 * on either host is republished by the next holding check
 * (`decideHoldingStep`), so a failed step costs a retry, not a wallet. Holding
 * is cooperative, not a lock: every install keeps the keys.
 */
import { decideHoldingStep, type AccountKeys, type HolderRead } from './accountHolding'
import { appendAppLog } from './appLog'
import { errorText } from './errorText'
import {
  getHistoryBackupPrefs,
  previewHistoryBackupPrefs,
  resolveHistoryBackupBaseUrl,
  setHistoryBackupPrefs,
} from './historyBackupPrefs'
import { HistoryHostChangeBlockedError, historyHostChangeRefusal } from './historyHostGuard'
import {
  checkVaultAccountHoldings,
  type HoldingCheck,
} from './vaultAccountHolding'
import { holdingOf, identityKeyForAccount, readVaultAccounts, rootKeyHexForAccount } from './vaultAccounts'
import { vaultIdentityKey, type VaultMaster } from './vaultMaster'
import { getWalletRuntime } from './walletRuntime'

export type HostChangeResult =
  | { kind: 'changed'; baseUrl: string; republished: boolean }
  /** Refused before anything changed (local state, or the new host). */
  | { kind: 'blocked'; message: string }
  /** The new host could not take this install's records; the old host is back. */
  | { kind: 'rolled-back'; message: string }
  /** Another install took a wallet on the new host while it was being published. */
  | { kind: 'displaced'; message: string; baseUrl: string }

export type HostChangeDeps = {
  /** The unlocked vault; defaults to the open wallet's. Null: nothing to check or publish now. */
  master?: VaultMaster | null
  deviceId?: () => string
  /** Read an account's holder record on `baseUrl`. */
  readHolder?: (account: AccountKeys, baseUrl: string) => Promise<HolderRead>
  check?: (master: VaultMaster) => Promise<HoldingCheck>
}

const UNREACHABLE =
  'HandCash could not reach the new backup host to check it. Your backup host was not changed.'
const UNSUPPORTED =
  'The new backup host cannot record which device holds a wallet, so wallets could no longer move between devices. Your backup host was not changed.'

async function defaultDeps(deps: HostChangeDeps): Promise<Required<Omit<HostChangeDeps, 'master'>> & { master: VaultMaster | null }> {
  const real =
    deps.deviceId && deps.readHolder
      ? null
      : await Promise.all([import('./accountHolderRecord'), import('./deviceWallets')])
  return {
    master:
      deps.master !== undefined ? deps.master : (getWalletRuntime()?.instance.vaultMaster ?? null),
    deviceId: deps.deviceId ?? real![1].getOrCreateDeviceId,
    readHolder: deps.readHolder ?? ((account, base) => real![0].readHolderRecord(account, base)),
    check: deps.check ?? ((master) => checkVaultAccountHoldings(master)),
  }
}

/** Read-only: would this install's wallets keep their holder on `candidate`? Null when yes. */
async function candidateRefusal(
  master: VaultMaster,
  candidate: string,
  io: { deviceId: () => string; readHolder: NonNullable<HostChangeDeps['readHolder']> },
): Promise<string | null> {
  const deviceId = io.deviceId()
  const { accounts } = readVaultAccounts(vaultIdentityKey(master))
  for (const account of accounts) {
    const keys = {
      identityKey: identityKeyForAccount(master, account.index),
      rootKeyHex: rootKeyHexForAccount(master, account.index),
    }
    const read = await io.readHolder(keys, candidate)
    if (read.kind === 'unreachable') return UNREACHABLE
    if (read.kind === 'unsupported') return UNSUPPORTED
    const step = decideHoldingStep({ local: holdingOf(account), read, deviceId, takeover: false })
    if (step.kind === 'adopt') {
      return `The new backup host already lists ${account.name || `Wallet ${account.index}`} as held by another device. Your backup host was not changed.`
    }
  }
  return null
}

/**
 * Change (or, with an empty `nextBaseUrl`, clear) the history backup host.
 * The caller shows `message` for every result but `changed`.
 */
export async function changeHistoryHost(
  nextBaseUrl: string,
  deps: HostChangeDeps = {},
): Promise<HostChangeResult> {
  const previous = getHistoryBackupPrefs()
  const current = resolveHistoryBackupBaseUrl(previous)
  const candidate = resolveHistoryBackupBaseUrl(previewHistoryBackupPrefs({ baseUrl: nextBaseUrl }))
  const same = current.trim().toLowerCase() === candidate.trim().toLowerCase()

  const refusal = historyHostChangeRefusal(current, candidate)
  if (refusal) return { kind: 'blocked', message: refusal }

  const resolved = await defaultDeps(deps)
  const { master } = resolved
  const checking = Boolean(master && candidate && !same)

  if (checking && master) {
    const refused = await candidateRefusal(master, candidate, resolved).catch((error: unknown) => {
      appendAppLog('warn', `[history-host] candidate check failed: ${errorText(error)}`)
      return UNREACHABLE
    })
    if (refused) return { kind: 'blocked', message: refused }
  }

  try {
    setHistoryBackupPrefs({ baseUrl: nextBaseUrl })
  } catch (error) {
    if (error instanceof HistoryHostChangeBlockedError) return { kind: 'blocked', message: error.message }
    throw error
  }
  if (!checking || !master) return { kind: 'changed', baseUrl: candidate, republished: false }

  let outcome: HoldingCheck | null = null
  let failure = ''
  try {
    outcome = await resolved.check(master)
  } catch (error) {
    failure = errorText(error)
  }
  if (outcome && outcome.displaced.length) {
    appendAppLog('warn', `[history-host] another install took a wallet on the new host; keeping it`)
    return {
      kind: 'displaced',
      baseUrl: candidate,
      message:
        'Another device took a wallet on the new backup host while it was being switched. This device now follows that host, and the wallet is held by the other device.',
    }
  }
  if (!outcome || outcome.incomplete) {
    setHistoryBackupPrefs(
      { baseUrl: previous.baseUrl, serviceIdentityKey: previous.serviceIdentityKey ?? null },
      { skipHostGuard: true },
    )
    appendAppLog('warn', `[history-host] publish to new host incomplete; old host restored${failure ? `: ${failure}` : ''}`)
    return {
      kind: 'rolled-back',
      message:
        'HandCash could not publish this device’s wallets to the new backup host, so the old host is back in use. Check the connection and try again.',
    }
  }
  return { kind: 'changed', baseUrl: candidate, republished: true }
}
