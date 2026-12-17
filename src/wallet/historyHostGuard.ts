/**
 * Guard for changing the vault's history backup host.
 *
 * The holder record of every account lives beside its history backup, on the
 * same host (`accountHolderRecord.ts`). Moving or clearing the host while
 * another install holds a wallet, or while a move is running, would leave that
 * install's record on a host this one no longer reads, so two installs could
 * each believe they hold the wallet.
 *
 * This reads local state only, so it can say "nothing is known to be held
 * elsewhere", never "nothing is held elsewhere". `historyHostChange.ts` adds
 * the check against the new host itself.
 */
import { readVaultMeta } from './vault'
import { isHeldHere, readVaultAccounts } from './vaultAccounts'

export class HistoryHostChangeBlockedError extends Error {
  readonly code = 'history-host-change-blocked'
}

let transitions = 0

/**
 * Mark a holding transition (a move, or a release answering one) as running.
 * The returned function ends it; calling it twice is harmless.
 */
export function beginHoldingTransition(): () => void {
  transitions += 1
  let ended = false
  return () => {
    if (ended) return
    ended = true
    transitions = Math.max(0, transitions - 1)
  }
}

function normalized(url: string): string {
  return url.trim().replace(/\/+$/, '').toLowerCase()
}

/**
 * Why the host may not change from `current` to `next` (both resolved URLs,
 * empty for no backup), or null when it may. Nothing was recorded on a host
 * that was never set, so leaving "no backup" is always allowed.
 */
export function historyHostChangeRefusal(current: string, next: string): string | null {
  if (normalized(current) === normalized(next)) return null
  if (!normalized(current)) return null
  const masterIdentityKey = readVaultMeta()?.identityKey
  if (!masterIdentityKey) return null
  if (transitions > 0) {
    return 'A wallet is moving right now. Wait for it to finish before changing the backup host.'
  }
  const away = readVaultAccounts(masterIdentityKey).accounts.filter((a) => !isHeldHere(a))
  if (away.length) {
    const names = away.map((a) => a.name || `Wallet ${a.index}`).join(', ')
    return `${names} ${away.length === 1 ? 'is' : 'are'} held by another device, and that device finds it through this backup host. Move ${away.length === 1 ? 'it' : 'them'} here first, then change the host on both devices.`
  }
  return null
}
