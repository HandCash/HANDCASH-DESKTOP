import { currentBsvReceiveAddress } from '../wallet/bsvReceiveAddress'
import { errorText } from '../wallet/errorText'
import { stateToAttr } from '@aeon-ui/core'
import { useMachine } from '@xstate/react'
import { useEffect, useRef, useState } from 'react'
import type { WalletProfile } from '../machines/appMachine'
import { walletAccountMenuMachine } from '../machines/walletAccountMenuMachine'
import { clearAccountView, getAccountView, subscribeAccountView, viewAccount } from '../wallet/accountView'
import { readTrustedBalance } from '../wallet/balanceSnapshot'
import { copyText } from '../wallet/clipboard'
import { claimedHandleForAccount, subscribeClaimedCloudHandle } from '../wallet/handleClaim'
import { formatHandCashHandle } from '../wallet/handleFormat'
import { subscribeIdentityCards } from '../wallet/identityCard'
import { subscribeIdentityProfiles } from '../wallet/identityProfiles'
import { subscribeIssuerIdentities } from '../wallet/issuerIdentities'
import { setNavSection } from '../wallet/navStore'
import { accountProfile, subscribePublicIdentities, type AccountProfile } from '../wallet/publicIdentities'
import { refreshAfterAccountSwitch } from '../wallet/recompose'
import { refreshSelectedWalletBalance, switchVaultAccount } from '../wallet/session'
import { playWalletSound } from '../wallet/soundService'
import { toastError, toastSuccess } from '../wallet/toast'
import { getWalletRuntime, runtimeIsCurrent } from '../wallet/walletRuntime'
import { vaultIdentityKey } from '../wallet/vaultMaster'
import { claimVaultAccount, probeNewVaultAccounts } from '../wallet/vaultAccountHolding'
import {
  ensureVaultAccounts,
  holdingOf,
  isHeldHere,
  readVaultAccounts,
  subscribeVaultAccounts,
  type VaultAccount,
} from '../wallet/vaultAccounts'
import { ProfileAvatar } from './ProfileAvatar'
import { AddIcon, CheckIcon, CopyIcon, EditIcon, ExpandMoreIcon } from './icons'

type Props = {
  profile: WalletProfile
  identityLabel: string
  identityCopy: string
  onAccountSwitchStarted: (profile: WalletProfile) => void
  onAccountSwitched: (profile: WalletProfile, balanceSats: number) => void
}

type AccountRow = VaultAccount & {
  label: string
  handle: string | null
  profile: AccountProfile | null
  heldHere: boolean
}

const accountMenuMachine = walletAccountMenuMachine.provide({
  actions: { openProfile: () => setNavSection('identity') },
})

/** The open account, read through its runtime. */
function activeAccount() {
  return getWalletRuntime()?.instance ?? null
}

function masterIdentityKeyFromActive(): string | null {
  const master = activeAccount()?.vaultMaster
  return master ? vaultIdentityKey(master) : null
}

function messageOf(error: unknown): string {
  return errorText(error)
}

function fallbackLabel(account: VaultAccount): string {
  return account.name || (account.index === 0 ? 'Primary' : `Wallet ${account.index}`)
}

export function WalletAccountMenu({
  profile,
  identityLabel,
  identityCopy,
  onAccountSwitchStarted,
  onAccountSwitched,
}: Props) {
  /** Re-checks whether another install took the open account; set below. */
  const displacementCheckRef = useRef<() => void>(() => {})
  const [menuMachine] = useState(() =>
    accountMenuMachine.provide({
      actions: { recheckDisplacement: () => queueMicrotask(() => displacementCheckRef.current()) },
    }),
  )
  const [snapshot, send] = useMachine(menuMachine)
  const [viewed, setViewed] = useState(() => getAccountView())
  useEffect(() => subscribeAccountView(() => setViewed(getAccountView())), [])
  const [accounts, setAccounts] = useState<AccountRow[]>([])
  const [activeIndex, setActiveIndex] = useState(0)
  const rootRef = useRef<HTMLDivElement>(null)
  /** Identity whose displacement was already acted on. */
  const displacedRef = useRef<string | null>(null)
  const lastProbeAtRef = useRef(0)
  const open = !snapshot.matches('closed')
  const busy = !snapshot.matches('closed') && !snapshot.matches('open')
  const stateAttr = stateToAttr(snapshot.value)

  const refreshList = () => {
    const active = activeAccount()
    const masterIk = masterIdentityKeyFromActive() ?? profile.identityKey
    if (active) ensureVaultAccounts(active.vaultMaster)
    const store = readVaultAccounts(masterIk)
    setAccounts(
      store.accounts.map((account) => {
        const scope = { identityKey: account.identityKey, accountIndex: account.index, chain: profile.chain }
        const claimed = claimedHandleForAccount(scope)
        return {
          ...account,
          label: fallbackLabel(account),
          handle: claimed ? formatHandCashHandle(claimed.handle, null) || null : null,
          profile: accountProfile(scope),
          heldHere: isHeldHere(account),
        }
      }),
    )
    setActiveIndex(active?.accountIndex ?? store.activeIndex)
  }

  useEffect(() => {
    refreshList()
    const offPublic = subscribePublicIdentities(refreshList)
    const offProfiles = subscribeIdentityProfiles(refreshList)
    const offCards = subscribeIdentityCards(refreshList)
    const offIssuers = subscribeIssuerIdentities(refreshList)
    const offHandle = subscribeClaimedCloudHandle(refreshList)
    const offAccounts = subscribeVaultAccounts(refreshList)
    return () => {
      offPublic()
      offProfiles()
      offCards()
      offIssuers()
      offHandle()
      offAccounts()
    }
  }, [profile.identityKey, profile.chain])

  useEffect(() => {
    if (!open || busy) return
    refreshList()
    const active = activeAccount()
    const now = Date.now()
    if (active && now - lastProbeAtRef.current >= 5_000) {
      lastProbeAtRef.current = now
      void probeNewVaultAccounts(active.vaultMaster).catch(() => {})
    }
    const closeOutside = (event: PointerEvent) => {
      if (event.target instanceof Node && !rootRef.current?.contains(event.target)) {
        send({ type: 'CLOSE' })
      }
    }
    const closeOnEscape = (event: KeyboardEvent) => {
      if (event.key === 'Escape') send({ type: 'CLOSE' })
    }
    document.addEventListener('pointerdown', closeOutside)
    document.addEventListener('keydown', closeOnEscape)
    return () => {
      document.removeEventListener('pointerdown', closeOutside)
      document.removeEventListener('keydown', closeOnEscape)
    }
  }, [busy, open, send])

  const runSwitch = async (index: number, then: 'stay' | 'profile' = 'stay') => {
    const active = activeAccount()
    if (!active) {
      toastError('Accounts', 'Unlock the vault before switching wallets.')
      return
    }
    const isActive = index === active.accountIndex
    // Choosing an account held here leaves any view-only account.
    clearAccountView()
    if (then === 'profile') {
      send({ type: 'EDIT_PROFILE', accountIndex: index, active: isActive })
      if (isActive) return
    } else if (isActive) {
      send({ type: 'CLOSE' })
      return
    } else {
      send({ type: 'CHOOSE', accountIndex: index })
    }
    await performSwitch(index)
  }

  /** Switch the runtime to `index`; the chart is already in `switching` (or `creating`). */
  const performSwitch = async (index: number): Promise<boolean> => {
    const active = activeAccount()
    if (!active) {
      send({ type: 'FAIL', error: 'Unlock the vault before switching wallets.' })
      return false
    }
    try {
      const next = await switchVaultAccount({
        vaultMaster: active.vaultMaster,
        handle: active.handle,
        chain: active.chain,
        mnemonic: active.mnemonic,
        accountIndex: index,
      })
      const runtime = getWalletRuntime()
      if (!runtime || runtime.instance !== next) {
        throw new Error('Selected wallet runtime was replaced')
      }
      const nextProfile: WalletProfile = {
        handle: next.handle,
        identityKey: next.identityKey,
        address: currentBsvReceiveAddress(next).address,
        chain: next.chain,
      }
      // Runtime, identity projection, and inventory must change in one beat.
      // The balance is explicitly pending until this wallet's Toolbox answers;
      // never leave the prior wallet's amount beside the new identity.
      onAccountSwitchStarted(nextProfile)
      // Display-only identity-scoped cache. Dashboard owns the fresh local read;
      // never keep the switch chart busy behind Toolbox's reader queue.
      const balanceSats = readTrustedBalance(next.identityKey, next.chain) ?? 0
      if (!runtimeIsCurrent(runtime)) return false
      onAccountSwitched(nextProfile, balanceSats)
      playWalletSound('soft')
      send({ type: 'SWITCHED' })
      void refreshSelectedWalletBalance(runtime).catch(() => { /* Keep the cached paint on a busy store. */ })
      void settleAfterSwitch()
      return true
    } catch (error) {
      toastError('Switch wallet', messageOf(error))
      send({ type: 'FAIL', error: messageOf(error) })
      return false
    }
  }

  const settleAfterSwitch = () =>
    refreshAfterAccountSwitch().catch((error) => {
      console.warn('[vault-account] post-switch refresh failed', messageOf(error))
    })

  const runCreate = async () => {
    if (!activeAccount()) {
      toastError('Accounts', 'Unlock the vault before creating a wallet.')
      return
    }
    send({ type: 'CREATE' })
    await performCreate()
  }

  /** Reserve a new account for this device and open it; the chart is in `creating`. */
  const performCreate = async () => {
    const active = activeAccount()
    if (!active) {
      send({ type: 'FAIL', error: 'Unlock the vault before creating a wallet.' })
      return
    }
    try {
      const store = await claimVaultAccount({ master: active.vaultMaster })
      const created = store.accounts.filter(isHeldHere).at(-1)
      if (!created) throw new Error('The new wallet was not saved')
      toastSuccess('Wallet created', created.name)
      if (await performSwitch(created.index)) send({ type: 'CREATED' })
    } catch (error) {
      toastError('Create wallet', messageOf(error))
      send({ type: 'FAIL', error: messageOf(error) })
    }
  }

  const nextHeldAccount = (exclude: number): number | null => {
    const active = activeAccount()
    if (!active) return null
    const store = readVaultAccounts(vaultIdentityKey(active.vaultMaster))
    return store.accounts.find((a) => a.index !== exclude && isHeldHere(a))?.index ?? null
  }

  /**
   * View an account another device holds: read-only, cached balance only.
   * Never moves it and never opens a signing runtime for it; a spend from the
   * view moves it here first (`takeViewedAccountForSpend`).
   */
  const runView = (account: AccountRow) => {
    const active = activeAccount()
    if (!active) {
      toastError('Accounts', 'Unlock the vault before viewing a wallet.')
      return
    }
    send({ type: 'VIEW', accountIndex: account.index })
    viewAccount({
      masterIdentityKey: vaultIdentityKey(active.vaultMaster),
      accountIndex: account.index,
      identityKey: account.identityKey,
      chain: active.chain,
      name: account.profile?.name ?? account.label,
    })
  }

  const leaveRef = useRef({ performSwitch, performCreate, nextHeldAccount })
  leaveRef.current = { performSwitch, performCreate, nextHeldAccount }

  // Another install took the active account: it no longer signs here, so leave it.
  // A busy menu only records it; the chart asks for this check again once it settles.
  displacementCheckRef.current = () => {
    const active = activeAccount()
    if (!active || displacedRef.current === active.identityKey) return
    const store = readVaultAccounts(vaultIdentityKey(active.vaultMaster))
    const account = store.accounts.find((a) => a.index === active.accountIndex)
    if (!account || isHeldHere(account)) return
    // Stay on the wallet to look at it: spends are already refused while another
    // device holds it, and switching away is the user's choice.
    displacedRef.current = active.identityKey
    const holding = holdingOf(account)
    if (holding.kind === 'elsewhere' && holding.deviceId == null) {
      toastSuccess('Wallet moved', 'Your other device asked for this wallet. You can still view it here; spending from it moves it back here.')
    } else {
      toastError('Wallet moved', 'Another device now holds this wallet. You can still view it here; spending from it moves it back here.')
    }
  }

  useEffect(() => {
    const check = () => displacementCheckRef.current()
    window.addEventListener('focus', check)
    const offAccounts = subscribeVaultAccounts(check)
    return () => {
      window.removeEventListener('focus', check)
      offAccounts()
    }
  }, [])

  useEffect(() => {
    if (!busy) displacementCheckRef.current()
  }, [busy, open])

  // The viewed account (held on another device) is shown in place of the open one.
  const viewedIndex = viewed ? viewed.accountIndex : null
  const shownIndex = viewedIndex ?? activeIndex
  const current = accounts.find((account) => account.index === shownIndex)

  return (
    <div
      className="wallet-account-menu"
      data-aeon-scope="wallet-account-menu"
      data-aeon-state={stateAttr}
      ref={rootRef}
    >
      <div className="wallet-hero-identity-row">
        <button
          type="button"
          className="wallet-hero-identity"
          data-aeon-part="trigger"
          aria-controls="wallet-account-dropdown"
          aria-expanded={open}
          aria-haspopup="dialog"
          disabled={busy}
          title="Switch wallet"
          onClick={() => {
            playWalletSound('soft')
            send({ type: 'TOGGLE' })
          }}
        >
          {current?.profile ? <ProfileAvatar profile={current.profile} label={current.profile.name} /> : null}
          <span>{current?.handle ?? current?.profile?.name ?? identityLabel}</span>
          <ExpandMoreIcon
            size={16}
            className={open ? 'wallet-account-caret is-open' : 'wallet-account-caret'}
          />
        </button>
        {viewed ? null : <button
          type="button"
          className="wallet-hero-identity-copy"
          title={`Copy ${identityCopy}`}
          aria-label="Copy pay address"
          onClick={() => void copyText(identityCopy, { label: 'pay address' })}
        >
          <CopyIcon size={14} />
        </button>}
      </div>

      {open ? (
        <section
          id="wallet-account-dropdown"
          className="wallet-account-dropdown"
          data-aeon-part="content"
          aria-label="Choose wallet"
        >
          <header className="wallet-account-heading">
            <div>
              <strong>Choose wallet</strong>
            </div>
            <span className="wallet-account-count">{accounts.length}</span>
          </header>

          <ul className="wallet-account-list" role="listbox" aria-label="Wallets">
            {accounts.map((account) => {
              const selected = account.index === shownIndex
              const targeted = snapshot.context.targetAccountIndex === account.index
              const switching = snapshot.matches('switching') && targeted
              const name = account.profile?.name ?? account.label
              const editLabel = account.profile ? `Edit ${name} profile` : `Publish a profile for ${name}`
              return (
                <li key={account.index}>
                  <div className="wallet-account-row">
                    <button
                      type="button"
                      role="option"
                      aria-selected={selected}
                      className={
                        selected ? 'wallet-account-option is-selected' : 'wallet-account-option'
                      }
                      disabled={busy}
                      data-aeon-state={account.heldHere ? 'held' : 'view-only'}
                      onClick={() => {
                        if (account.heldHere) void runSwitch(account.index)
                        else if (account.index === activeIndex) {
                          // The open account, now held elsewhere: already shown read-only.
                          clearAccountView()
                          send({ type: 'CLOSE' })
                        } else if (selected) send({ type: 'CLOSE' })
                        else runView(account)
                      }}
                    >
                      <span className="wallet-account-option-lead">
                        <ProfileAvatar profile={account.profile} label={name} />
                        <span className="wallet-account-option-copy">
                          <strong>{name}</strong>
                          <span>
                            {switching
                              ? 'Switching…'
                              : !account.heldHere
                                ? 'View only · on another device'
                                : account.handle ?? (account.profile ? account.label : 'No public profile')}
                          </span>
                        </span>
                      </span>
                      {selected ? (
                        <CheckIcon size={17} className="wallet-account-option-check" />
                      ) : null}
                    </button>
                    {account.heldHere ? (
                      <button
                        type="button"
                        className="wallet-account-profile-btn"
                        disabled={busy}
                        title={editLabel}
                        aria-label={editLabel}
                        onClick={() => void runSwitch(account.index, 'profile')}
                      >
                        <EditIcon size={16} />
                      </button>
                    ) : null}
                  </div>
                </li>
              )
            })}
          </ul>

          <button
            type="button"
            className="wallet-account-create"
            disabled={busy}
            onClick={() => void runCreate()}
          >
            <AddIcon size={16} />
            <span>Add wallet</span>
          </button>

          {snapshot.context.error ? (
            <p className="wallet-account-error" role="alert">
              {snapshot.context.error}
            </p>
          ) : null}
        </section>
      ) : null}

    </div>
  )
}
