import type { PermissionLifetime } from '../wallet/permissions'
import {
  memo,
  startTransition,
  useCallback,
  useEffect,
  useRef,
  useState,
  useSyncExternalStore,
  type ComponentType,
  type SVGProps,
} from 'react'
import { stateToAttr } from '@aeon-ui/core'
import type { WalletProfile } from '../machines/appMachine'
import {
  accountViewBalance,
  accountViewSats,
  clearAccountView,
  getAccountView,
  subscribeAccountView,
} from '../wallet/accountView'
import { formatBsvSignificant } from '../wallet/session'
import {
  resolvePermission,
  subscribePermissionRequests,
  type ConnectedApp,
  type PendingPrompt,
} from '../wallet/permissions'
import { appDisplayName, getPermissionScope } from '../wallet/appIdentity'
import { activityNavLabel, getActivityById } from '../wallet/appActivity'
import { getFriendById } from '../wallet/friends'
import { isLabEnabled } from '../wallet/labs'
import { useCompactShell } from '../wallet/isCompactShell'
import { setAutoPaySettings } from '../wallet/autoPay'
import {
  clearNavChild,
  closeEmbeddedAppBrowser,
  focusEmbeddedAppBrowser,
  getEmbeddedAppBrowser,
  getEmbeddedAppBrowserTabs,
  getNavState,
  getSettingBackStack,
  openAppDetails,
  openCollectableDetails,
  openMessagesInbox,
  openNavChild,
  openSwapFlow,
  popSettingTo,
  setNavSection,
  subscribeEmbeddedAppBrowserTabs,
  subscribeNav,
  type EmbeddedAppBrowser,
  type NavSection,
  type NavState,
  type NavChild,
} from '../wallet/navStore'
import { ConnectedAppsPanel } from './ConnectedAppsPanel'
import { FriendsPanel } from './FriendsPanel'
import { FriendDetailsPanel } from './FriendDetailsPanel'
import { AddFriendPanel } from './AddFriendPanel'
import { MessagesPanel } from './MessagesPanel'
import { IdentityPanel } from './IdentityPanel'
import { InventoryPanel } from './InventoryPanel'
import { CollectableDetailsPanel } from './CollectableDetailsPanel'
import { SendCollectablePanel } from './SendCollectablePanel'
import { BurnAssetPanel } from './BurnAssetPanel'
import { TransactionsPanel } from './RecentActivity'
import { RenderProbe } from './RenderProbe'
import { PermissionRequestPanel } from './PermissionRequestPanel'
import { AppDetailsPanel } from './AppDetailsPanel'
import { AppLaunchPanel } from './AppLaunchPanel'
import { AppBrowserPanel } from './AppBrowserPanel'
import { AppBrowserTabSwitcher } from './AppBrowserTabSwitcher'
import { PermissionDetailsPanel } from './PermissionDetailsPanel'
import { SendPanel } from './SendPanel'
import { ScanPanel } from './ScanPanel'
import { ReceivePanel } from './ReceivePanel'
import { SwapOffersPanel } from './SwapOffersPanel'
import { SwapDetailPanel } from './SwapDetailPanel'
import { SwapPanel } from './SwapPanel'
import { PaymentDetailsPanel } from './PaymentDetailsPanel'
import { SettingsPanel } from './SettingsPanel'
import { settingLabel } from './settings/settingLabel'
import { WalletHealthPanel } from './settings/WalletHealthPanel'
import { LabsPanel } from './settings/LabsPanel'
import { StatechartsPanel } from './StatechartsPanel'
import { UnlockSettingsPanel } from './UnlockSettingsPanel'
import { WalletBackupPanel } from './WalletBackupPanel'
import { DeviceHandoffPanel } from './DeviceHandoffPanel'
import { ImportPanel } from './import/ImportPanel'
import { HistoryBackupPanel } from './HistoryBackupPanel'
import { HandCashRecoveryPanel } from './HandCashRecoveryPanel'
import { LogViewerPanel } from './LogViewerPanel'
import { AboutHandCashPanel } from './AboutHandCashPanel'
import { DevKeysPanel } from './DevKeysPanel'
import { TickerCoinSelector } from './TickerCoinSelector'
import { FiatCurrencyPanel } from './FiatCurrencyPanel'
import { useTickerCoin } from '../features/tickerCoin'
import type { MarketCoin } from '../wallet/bsvMarket'
import { useDisplayBalanceSats } from '../hooks/useDisplayBalanceSats'
import { setTickerCoin } from '../wallet/tickerCoin'
import { RecoverFromTxPanel } from './RecoverFromTxPanel'
import { ChartAppsPanel } from './ChartAppsPanel'
import { NotesPanel } from './NotesPanel'
import { builtinChartName as chartAppName } from '../apps/builtin'
import { WipeWalletPanel } from './WipeWalletPanel'
import { NavBreadcrumb, NavBreadcrumbTrail, navBreadcrumbBack } from './NavBreadcrumb'
import {
  TitlebarActionsSlot,
  WalletNavChromeProvider,
} from './WalletNavChrome'
import { getCachedCollectable, getCollectable } from '../wallet/collectables'
import {
  ActivityIcon,
  AppsIcon,
  BackIcon,
  CollectablesIcon,
  FriendsIcon,
  IdentityIcon,
  SettingsIcon,
} from './icons'
import { playWalletSound } from '../wallet/soundService'
import { toastSuccess } from '../wallet/toast'
import { WalletActionBar } from './WalletActionBar'
import {
  WalletActionDockProvider,
  type WalletDockActions,
} from './WalletActionDock'

type IconProps = SVGProps<SVGSVGElement> & { size?: number }

type Props = {
  profile: WalletProfile
  apps: ConnectedApp[]
  onRevoke: (origin: string) => void
  onSent: (balanceSats: number) => void
  onFail: (error: string) => void
}

const SECTIONS: {
  value: NavSection
  label: string
  shortLabel: string
  Icon: ComponentType<IconProps>
}[] = [
  { value: 'activity', label: 'Activity', shortLabel: 'Activity', Icon: ActivityIcon },
  { value: 'apps', label: 'Connect', shortLabel: 'Connect', Icon: AppsIcon },
  { value: 'collectables', label: 'Collect', shortLabel: 'Collect', Icon: CollectablesIcon },
  { value: 'friends', label: 'Friends', shortLabel: 'Friends', Icon: FriendsIcon },
  { value: 'identity', label: 'Identity', shortLabel: 'ID', Icon: IdentityIcon },
  { value: 'settings', label: 'Settings', shortLabel: 'Set', Icon: SettingsIcon },
]

function sectionLabel(section: NavSection): string {
  return SECTIONS.find((s) => s.value === section)?.label ?? section
}

function collectableChildOutpoint(child: NavChild | null): string | null {
  if (!child) return null
  if (
    child.type === 'collectable' ||
    child.type === 'send-collectable' ||
    child.type === 'burn-collectable'
  ) {
    return child.outpoint
  }
  return null
}

function childPanelKey(state: NavState): string {
  const child = state.child
  if (!child) return `${state.section}:`
  if ('outpoints' in child && Array.isArray(child.outpoints)) {
    return `${state.section}:${child.type}:${child.outpoints.join(',')}`
  }
  if ('outpoint' in child && typeof child.outpoint === 'string') {
    return `${state.section}:${child.type}:${child.outpoint}`
  }
  if ('tokenId' in child && typeof child.tokenId === 'string') {
    return `${state.section}:${child.type}:${child.tokenId}`
  }
  if ('entryId' in child && typeof child.entryId === 'string') {
    return `${state.section}:${child.type}:${child.entryId}`
  }
  if ('friendId' in child && typeof child.friendId === 'string') {
    return `${state.section}:${child.type}:${child.friendId}`
  }
  if ('origin' in child && typeof child.origin === 'string') {
    return `${state.section}:${child.type}:${child.origin}`
  }
  if ('settingId' in child && typeof child.settingId === 'string') {
    return `${state.section}:${child.type}:${child.settingId}`
  }
  return `${state.section}:${child.type}`
}

// Keep-alive avoids remounts, but without memo every tab press still renders
// every visited panel (including hidden activity rows and identity cards).
// Store/context subscriptions inside each panel remain live independently.
const MemoInventoryPanel = memo(InventoryPanel)
const MemoTransactionsPanel = memo(TransactionsPanel)
const MemoFriendsPanel = memo(FriendsPanel)
const MemoIdentityPanel = memo(IdentityPanel)
const MemoSettingsPanel = memo(SettingsPanel)
const MemoConnectedAppsPanel = memo(ConnectedAppsPanel)

/** The coin menu with the live BSV balance, kept out of WalletNav's own renders. */
function NavTickerCoins({
  profile,
  selected,
  onPick,
}: {
  profile: WalletProfile
  selected: MarketCoin
  onPick: (coin: MarketCoin) => void
}) {
  const heldBsvSats = useDisplayBalanceSats(profile)
  return <TickerCoinSelector selected={selected} heldBsvSats={heldBsvSats} onPick={onPick} />
}

export const WalletNav = memo(function WalletNav({
  profile,
  apps,
  onRevoke,
  onSent,
  onFail,
}: Props) {
  const compact = useCompactShell()
  const viewed = useSyncExternalStore(subscribeAccountView, getAccountView, getAccountView)
  const tickerCoin = useTickerCoin()
  const [nav, setNav] = useState<NavState>(() => getNavState())
  const navRef = useRef(nav)
  const [browserState, setBrowserState] = useState<{
    tabs: readonly EmbeddedAppBrowser[]
    activeOrigin: string | null
  }>(() => ({
    tabs: getEmbeddedAppBrowserTabs(),
    activeOrigin: getEmbeddedAppBrowser()?.origin ?? null,
  }))
  const [tabSwitcherOpen, setTabSwitcherOpen] = useState(false)
  const [browserPreviews, setBrowserPreviews] = useState<Record<string, string>>({})
  const embeddedBrowser =
    browserState.tabs.find((tab) => tab.origin === browserState.activeOrigin) ??
    browserState.tabs[0] ??
    null
  const [optimisticSection, setOptimisticSection] = useState<NavSection | null>(null)
  const clickSoundArmed = useRef(false)
  const [collectableLabel, setCollectableLabel] = useState('Collectable')
  const [pendingPrompt, setPendingPrompt] = useState<PendingPrompt | null>(null)
  const [registeredDock, setRegisteredDock] = useState<{
    owner: symbol
    actions: WalletDockActions
  } | null>(null)
  const mobileInlinePermission = compact && pendingPrompt != null
  const contextualDock = mobileInlinePermission || registeredDock != null
  const browserUnderPermission = pendingPrompt != null && embeddedBrowser != null
  const browserForeground = nav.child?.type === 'app-browser'
  const browserVisible = browserForeground || browserUnderPermission
  const mountEmbeddedBrowser = browserState.tabs.length > 0

  const registerDock = useCallback(
    (owner: symbol, actions: WalletDockActions | null) => {
      setRegisteredDock((current) => {
        if (actions) return { owner, actions }
        return current?.owner === owner ? null : current
      })
    },
    [],
  )
  /**
   * Light tabs stay mounted once visited — remounting Activity/Identity on every
   * tap was the 2.6s stall in the latest log. Collectables never stays mounted:
   * ordinal images are what exhaust native memory.
   */
  const [mountedLight, setMountedLight] = useState<Set<NavSection>>(() => {
    const initial = getNavState().section
    return initial === 'collectables' ? new Set() : new Set([initial])
  })

  useEffect(
    () =>
      subscribeNav((next) => {
        const prev = navRef.current
        navRef.current = next
        const panelOnly =
          next.section === prev.section &&
          childPanelKey(next) !== childPanelKey(prev)
        if (panelOnly) {
          setNav(next)
          return
        }
        startTransition(() => setNav(next))
      }),
    [],
  )
  const showBrowserTabs = useCallback(() => setTabSwitcherOpen(true), [])
  const rememberBrowserPreview = useCallback((origin: string, dataUrl: string) => {
    setBrowserPreviews((current) =>
      current[origin] === dataUrl ? current : { ...current, [origin]: dataUrl },
    )
  }, [])
  useEffect(() => {
    const openOrigins = new Set(browserState.tabs.map((tab) => tab.origin))
    setBrowserPreviews((current) => {
      const entries = Object.entries(current).filter(([origin]) => openOrigins.has(origin))
      return entries.length === Object.keys(current).length
        ? current
        : Object.fromEntries(entries)
    })
  }, [browserState.tabs])
  useEffect(
    () =>
      subscribeEmbeddedAppBrowserTabs((tabs, activeOrigin) => {
        setBrowserState({ tabs, activeOrigin })
        if (tabs.length === 0) setTabSwitcherOpen(false)
      }),
    [],
  )
  useEffect(() => {
    setOptimisticSection(null)
  }, [nav.section, nav.child?.type])
  useEffect(() => {
    return subscribePermissionRequests(setPendingPrompt)
  }, [])

  useEffect(() => {
    if (!pendingPrompt) return
    const requestingTab = browserState.tabs.find(
      (tab) => tab.origin === pendingPrompt.origin,
    )
    if (!requestingTab || requestingTab.origin === browserState.activeOrigin) return
    focusEmbeddedAppBrowser(requestingTab.origin)
  }, [pendingPrompt?.id, pendingPrompt?.origin, browserState.tabs, browserState.activeOrigin])

  // Incoming requests must not tear down the in-app browser — keep the webview
  // mounted and show the permission panel over it (layout-compact stack CSS).
  useEffect(() => {
    if (!mobileInlinePermission) return
    if (getEmbeddedAppBrowser()) {
      setMountedLight((prev) => {
        if (prev.has('activity')) return prev
        const next = new Set(prev)
        next.add('activity')
        return next
      })
      return
    }
    startTransition(() => {
      setNavSection('activity')
      clearNavChild()
    })
    setMountedLight((prev) => {
      if (prev.has('activity')) return prev
      const next = new Set(prev)
      next.add('activity')
      return next
    })
  }, [mobileInlinePermission, pendingPrompt?.id])

  const onPermissionAllow = useCallback(
    (autoPay?: { enabled: boolean; maxUsd: number; windowHours: number }, lifetime?: PermissionLifetime) => {
      if (!pendingPrompt) return false
      if (!resolvePermission(pendingPrompt.id, 'allow', lifetime)) return false
      if (autoPay) setAutoPaySettings(pendingPrompt.origin, autoPay)
      const name = appDisplayName(pendingPrompt.origin)
      if (pendingPrompt.kind === 'connect') {
        playWalletSound('connect')
        toastSuccess('Connected', `${name} can use your wallet`)
      } else {
        playWalletSound('approve')
        toastSuccess('Approved', pendingPrompt.title || name)
      }
      return true
    },
    [pendingPrompt],
  )

  const onPermissionDeny = useCallback(() => {
    if (!pendingPrompt) return false
    if (!resolvePermission(pendingPrompt.id, 'deny')) return false
    playWalletSound('deny')
    return true
  }, [pendingPrompt])

  useEffect(() => {
    if (nav.section === 'collectables') return
    startTransition(() => {
      setMountedLight((prev) => {
        if (prev.has(nav.section)) return prev
        const next = new Set(prev)
        next.add(nav.section)
        return next
      })
    })
  }, [nav.section])

  useEffect(() => {
    const outpoint = collectableChildOutpoint(nav.child)
    if (!outpoint) return
    const cached = getCachedCollectable(outpoint)
    if (cached?.name) setCollectableLabel(cached.name)
    let cancelled = false
    void getCollectable(outpoint).then((item) => {
      if (!cancelled && item?.name) setCollectableLabel(item.name)
    })
    return () => {
      cancelled = true
    }
  }, [nav.child])

  const child = nav.child
  // Desktop hosts Scan in the BSV price column — keep the activity feed visible.
  const scanInSide = child?.type === 'scan' && !compact
  const stageChild =
    scanInSide || child?.type === 'app-browser' ? null : child
  const activeSection = optimisticSection ?? nav.section
  // Labels / aeon chrome follow the optimistic tab, not committed panel content.
  const aeonState = browserForeground
    ? 'apps.app-browser'
    : stageChild
      ? `${activeSection}.${stageChild.type}`
      : activeSection

  const crumbs = (() => {
    const root = {
      label: sectionLabel(activeSection),
      onClick: () => clearNavChild(),
    }
    if (!stageChild) return [{ label: root.label }]
    if (stageChild.type === 'app') {
      const app = apps.find((a) => a.origin === stageChild.origin)
      return [root, { label: app?.name || appDisplayName(stageChild.origin) }]
    }
    if (stageChild.type === 'app-launch') {
      const app = apps.find((a) => a.origin === stageChild.origin)
      return [
        root,
        { label: app?.name || appDisplayName(stageChild.origin) },
        { label: 'Launch' },
      ]
    }
    if (stageChild.type === 'permission') {
      const app = apps.find((a) => a.origin === stageChild.origin)
      const scope = getPermissionScope(stageChild.scopeId)
      return [
        root,
        {
          label: app?.name || appDisplayName(stageChild.origin),
          onClick: () => {
            const found = apps.find((a) => a.origin === stageChild.origin)
            if (found) openAppDetails(found)
            else openNavChild('apps', { type: 'app', origin: stageChild.origin })
          },
        },
        { label: scope?.label ?? 'Permission' },
      ]
    }
    if (stageChild.type === 'send') return [root, { label: 'Send' }]
    if (stageChild.type === 'scan') return [root, { label: 'Scan' }]
    if (stageChild.type === 'receive') return [root, { label: 'Receive' }]
    if (stageChild.type === 'swap') return [root, { label: 'Swap' }]
    if (stageChild.type === 'swap-offers') return [root, { label: 'Swap', onClick: openSwapFlow }, { label: 'Offers' }]
    if (stageChild.type === 'swap-detail') return [root, { label: 'Swap' }]
    if (stageChild.type === 'dev-keys') return [root, { label: 'Developer keys' }]
    if (stageChild.type === 'native-app') return [root, { label: 'Notes' }]
    if (stageChild.type === 'chart-app') return [root, { label: chartAppName(stageChild.appId) }]
    if (stageChild.type === 'ticker-coins') return [root, { label: 'Coins' }]
    if (stageChild.type === 'fiat-currency') return [root, { label: 'Currency' }]
    if (stageChild.type === 'add-friend') return [root, { label: 'Add friend' }]
    if (stageChild.type === 'setting') {
      const stack = getSettingBackStack()
      return [
        root,
        ...stack.map((id) => ({
          label: settingLabel(id),
          onClick: () => popSettingTo(id),
        })),
        { label: settingLabel(stageChild.settingId) },
      ]
    }
    if (stageChild.type === 'friend') {
      const friend = getFriendById(stageChild.friendId)
      return [root, { label: friend?.label || 'Friend' }]
    }
    if (stageChild.type === 'messages') {
      const friend = stageChild.friendId ? getFriendById(stageChild.friendId) : null
      const chatCrumb = {
        label: 'Chat',
        ...(friend ? { onClick: () => openMessagesInbox() } : {}),
      }
      return friend
        ? [
            { label: root.label, onClick: () => clearNavChild() },
            chatCrumb,
            { label: friend.label },
          ]
        : [
            { label: root.label, onClick: () => clearNavChild() },
            chatCrumb,
          ]
    }
    if (stageChild.type === 'collectable') {
      return [root, { label: collectableLabel }]
    }
    if (stageChild.type === 'send-collectable') {
      return [
        root,
        {
          label: collectableLabel,
          onClick: () => openCollectableDetails(stageChild.outpoint),
        },
        { label: 'Send' },
      ]
    }
    if (stageChild.type === 'send-collectables') {
      return [root, { label: `${stageChild.outpoints.length} items` }, { label: 'Send' }]
    }
    if (stageChild.type === 'burn-collectable') {
      return [
        root,
        {
          label: collectableLabel,
          onClick: () => openCollectableDetails(stageChild.outpoint),
        },
        { label: 'Burn' },
      ]
    }
    if (stageChild.type === 'burn-collectables') {
      return [root, { label: `${stageChild.outpoints.length} items` }, { label: 'Burn' }]
    }
    if (stageChild.type === 'payment') {
      const entry = getActivityById(stageChild.entryId)
      return [root, { label: entry ? activityNavLabel(entry) : 'Transaction' }]
    }
    return [root, { label: 'Transaction' }]
  })()
  // Drop the root section crumb from rendered breadcrumbs in both desktop and
  // compact views, while keeping back from the full stack (root's clearNavChild
  // / ancestor pops).
  const breadcrumbOnBack = navBreadcrumbBack(crumbs)
  const breadcrumbCrumbs = crumbs.length > 1 ? crumbs.slice(1) : crumbs

  const selectSection = (next: NavSection) => {
    // Sync SFX + optimistic tab so a press always feels taken, even when the
    // panel mount / resource load is still in a transition.
    if (clickSoundArmed.current) clickSoundArmed.current = false
    else playWalletSound('soft')
    if (next === nav.section && !nav.child) {
      // Tapping Apps while a session is parked restores the browser.
      if (next === 'apps' && getEmbeddedAppBrowser()) {
        setOptimisticSection(next)
        startTransition(() => focusEmbeddedAppBrowser())
      }
      return
    }
    setOptimisticSection(next)
    // Only chrome is urgent. Mounting a first-visit panel here would make its
    // render and layout work block the same commit as the pressed tab.
    startTransition(() => {
      if (next !== 'collectables') {
        setMountedLight((prev) => {
          if (prev.has(next)) return prev
          const copy = new Set(prev)
          copy.add(next)
          return copy
        })
      }
      if (next !== nav.section) setNavSection(next)
      else if (nav.child?.type === 'app-browser') setNavSection('apps')
      else clearNavChild()
    })
  }

  const showRemoteAccountView =
    viewed != null &&
    activeSection !== 'settings' &&
    !stageChild &&
    !browserVisible &&
    !mobileInlinePermission

  const hideSectionPanel =
    showRemoteAccountView ||
    ((stageChild != null || browserForeground) && !mobileInlinePermission) ||
    (browserUnderPermission && !compact)

  const sectionLabelText = sectionLabel(activeSection)

  const sectionTabs = SECTIONS.map(({ value, label, shortLabel, Icon }) => {
    const selected = activeSection === value
    return (
      <button
        key={value}
        type="button"
        role="tab"
        className="wallet-nav-tab"
        aria-label={label}
        aria-selected={selected}
        title={label}
        data-selected={selected ? '' : undefined}
        onPointerDown={(event) => {
          if (event.button !== 0) return
          clickSoundArmed.current = true
          playWalletSound('soft')
        }}
        onClick={() => selectSection(value)}
      >
        <Icon size={18} />
        <span className="wallet-nav-tab-label">{label}</span>
        <span className="wallet-nav-tab-label-short">{shortLabel}</span>
      </button>
    )
  })

  return (
    <WalletActionDockProvider register={registerDock}>
    <WalletNavChromeProvider
      section={activeSection}
      childActive={Boolean(stageChild) || browserForeground}
    >
    <section
      className="wallet-nav-shell panel"
      data-aeon-scope="wallet-nav"
      data-aeon-state={stateToAttr(aeonState)}
    >
      <div className="wallet-nav">
        {!compact ? (
          <div className="wallet-nav-titlebar">
            {/*
             * One pill: root label on section views, or child breadcrumb path
             * (without the root section) on child views, then nav plates.
             * Trailing edge stays sparse (back, not root filters).
             */}
            <div className="wallet-nav-titlebar-pill">
              {stageChild && breadcrumbCrumbs.length > 0 ? (
                <NavBreadcrumbTrail
                  crumbs={breadcrumbCrumbs}
                  className="nav-breadcrumb wallet-nav-titlebar-crumbs"
                />
              ) : (
                <span className="wallet-nav-titlebar-label">
                  <span className="wallet-nav-titlebar-label-text">
                    {sectionLabelText}
                  </span>
                  {SECTIONS.map((s) => (
                    <span
                      key={s.value}
                      className="wallet-nav-titlebar-label-sizer"
                      aria-hidden="true"
                    >
                      {s.label}
                    </span>
                  ))}
                </span>
              )}
              {registeredDock ? (
                <div
                  className="wallet-nav-titlebar-tabs"
                  role="group"
                  aria-label={registeredDock.actions.ariaLabel}
                  data-permission=""
                >
                  <WalletActionBar
                    {...registeredDock.actions}
                    placement="nav"
                  />
                </div>
              ) : (
                <div
                  className="wallet-nav-titlebar-tabs"
                  role="tablist"
                  aria-label="Wallet sections"
                >
                  {sectionTabs}
                </div>
              )}
            </div>
            <div className="wallet-nav-titlebar-actions">
              <TitlebarActionsSlot />
              {breadcrumbOnBack ? (
                <div className="wallet-nav-actions-pill">
                  <button
                    type="button"
                    className="wallet-nav-chrome-btn"
                    aria-label="Back"
                    title="Back"
                    onClick={() => {
                      playWalletSound('soft')
                      breadcrumbOnBack()
                    }}
                  >
                    <BackIcon size={18} />
                  </button>
                </div>
              ) : null}
            </div>
          </div>
        ) : null}
        <div className="wallet-nav-stage">
          {mountEmbeddedBrowser
            ? browserState.tabs.map((tab) => {
                const visible = browserVisible && tab.origin === embeddedBrowser?.origin
                const app = apps.find((a) => a.origin === tab.origin)
                return (
                  <div
                    key={tab.origin}
                    className={`wallet-nav-panel nav-child-stage nav-child-stage--browser${
                      visible ? '' : ' nav-child-stage--browser-parked'
                    }`}
                    aria-hidden={visible ? undefined : true}
                    data-parked={visible ? undefined : ''}
                    // Parked guests can still eat hits as OS surfaces — inert gates them.
                    inert={visible ? undefined : true}
                  >
                    <div className="nav-child-body nav-child-body--browser">
                    <AppBrowserPanel
                        origin={tab.origin}
                        name={app?.name || appDisplayName(tab.origin)}
                        url={tab.url}
                        previewRequested={tabSwitcherOpen}
                        onPreview={rememberBrowserPreview}
                    />
                    </div>
                  </div>
                )
              })
            : null}

          {tabSwitcherOpen && browserState.tabs.length > 0 ? (
            <AppBrowserTabSwitcher
              tabs={browserState.tabs}
              activeOrigin={browserState.activeOrigin}
              previews={browserPreviews}
              appName={(origin) =>
                apps.find((app) => app.origin === origin)?.name || appDisplayName(origin)
              }
              onSelect={(origin) => {
                focusEmbeddedAppBrowser(origin)
              }}
              onClose={(origin) => closeEmbeddedAppBrowser(origin)}
              onDone={() => setTabSwitcherOpen(false)}
            />
          ) : null}

          {stageChild ? (
            <div className="wallet-nav-panel nav-child-stage">
              {compact ? (
                <NavBreadcrumb crumbs={breadcrumbCrumbs} onBack={breadcrumbOnBack} />
              ) : null}
              <div className="nav-child-body">
              <RenderProbe id={`stage:${stageChild.type}`}>
              {stageChild.type === 'app' && (() => {
                const app = apps.find((a) => a.origin === stageChild.origin)
                if (!app) return <p className="connected-empty-line">App not found</p>
                return (
                  <AppDetailsPanel
                    app={app}
                    onRevoke={onRevoke}
                    onDone={() => clearNavChild()}
                  />
                )
              })()}
              {stageChild.type === 'app-launch' && (() => {
                const app = apps.find((a) => a.origin === stageChild.origin)
                return (
                  <AppLaunchPanel
                    origin={stageChild.origin}
                    name={app?.name || appDisplayName(stageChild.origin)}
                    url={stageChild.url}
                  />
                )
              })()}
              {stageChild.type === 'permission' && (
                <PermissionDetailsPanel origin={stageChild.origin} scopeId={stageChild.scopeId} />
              )}
              {stageChild.type === 'send' && (
                <SendPanel
                  key={stageChild.opened}
                  chain={profile.chain}
                  identityKey={profile.identityKey}
                  initialRecipient={stageChild.prefill}
                  onSent={onSent}
                  onFail={onFail}
                  onClose={() => clearNavChild()}
                />
              )}
              {stageChild.type === 'scan' && <ScanPanel placement="nav" />}
              {stageChild.type === 'dev-keys' && (
                <div className="nav-child-panel dev-keys-route">
                  <DevKeysPanel key={profile.identityKey} />
                </div>
              )}
              {stageChild.type === 'native-app' && <NotesPanel />}
              {stageChild.type === 'chart-app' && (
                <ChartAppsPanel key={stageChild.appId} appId={stageChild.appId} onClose={clearNavChild} />
              )}
              {stageChild.type === 'ticker-coins' && (
                <div className="nav-child-panel">
                  <NavTickerCoins
                    profile={profile}
                    selected={tickerCoin}
                    onPick={(coin) => {
                      setTickerCoin(coin)
                      clearNavChild()
                    }}
                  />
                </div>
              )}
              {stageChild.type === 'fiat-currency' && (
                <div className="nav-child-panel">
                  <FiatCurrencyPanel />
                </div>
              )}
              {stageChild.type === 'receive' && (
                <ReceivePanel address={profile.address} identityKey={profile.identityKey} />
              )}
              {stageChild.type === 'swap' && (
                <SwapPanel address={profile.address} identityKey={profile.identityKey} chain={profile.chain} onFail={onFail} />
              )}
              {stageChild.type === 'swap-offers' &&
                (isLabEnabled('p2pAtomicSwaps') ? (
                  <SwapOffersPanel identityKey={profile.identityKey} />
                ) : (
                  <SwapPanel address={profile.address} identityKey={profile.identityKey} chain={profile.chain} onFail={onFail} />
                ))}
              {stageChild.type === 'swap-detail' && <SwapDetailPanel swapId={stageChild.swapId} chain={profile.chain} />}
              {stageChild.type === 'payment' && (
                <PaymentDetailsPanel entryId={stageChild.entryId} chain={profile.chain} />
              )}
              {stageChild.type === 'friend' && (
                <FriendDetailsPanel friendId={stageChild.friendId} chain={profile.chain} />
              )}
              {stageChild.type === 'messages' && (
                <MessagesPanel
                  chain={profile.chain}
                  identityKey={profile.identityKey}
                  peerId={stageChild.friendId}
                  nestedInNav
                  onSent={onSent}
                />
              )}
              {stageChild.type === 'add-friend' && <AddFriendPanel chain={profile.chain} />}
              {stageChild.type === 'collectable' && (
                <CollectableDetailsPanel outpoint={stageChild.outpoint} />
              )}
              {stageChild.type === 'send-collectable' && (
                <SendCollectablePanel
                  outpoint={stageChild.outpoint}
                  chain={profile.chain}
                  onSent={onSent}
                  onFail={onFail}
                />
              )}
              {stageChild.type === 'send-collectables' && (
                <SendCollectablePanel
                  outpoints={stageChild.outpoints}
                  chain={profile.chain}
                  onSent={onSent}
                  onFail={onFail}
                />
              )}
              {stageChild.type === 'burn-collectable' && (
                <BurnAssetPanel target={{ kind: 'collectable', outpoint: stageChild.outpoint }} />
              )}
              {stageChild.type === 'burn-collectables' && (
                <BurnAssetPanel
                  target={{ kind: 'collectables', outpoints: stageChild.outpoints }}
                />
              )}
              {stageChild.type === 'setting' && stageChild.settingId === 'change-password' && (
                <UnlockSettingsPanel />
              )}
              {stageChild.type === 'setting' &&
                (stageChild.settingId === 'backup' ||
                  stageChild.settingId === 'backup-phrase' ||
                  stageChild.settingId === 'split-backup') && (
                <WalletBackupPanel />
              )}
              {stageChild.type === 'setting' && stageChild.settingId === 'device-handoff' && (
                <DeviceHandoffPanel />
              )}
              {stageChild.type === 'setting' && stageChild.settingId === 'import' && (
                <ImportPanel />
              )}
              {stageChild.type === 'setting' && stageChild.settingId === 'history-backup' && (
                <HistoryBackupPanel />
              )}
              {stageChild.type === 'setting' && stageChild.settingId === 'handcash-recovery' && (
                <HandCashRecoveryPanel />
              )}
              {stageChild.type === 'setting' && stageChild.settingId === 'logs' && <LogViewerPanel />}
              {stageChild.type === 'setting' && stageChild.settingId === 'wallet-health' && (
                <WalletHealthPanel />
              )}
              {stageChild.type === 'setting' && stageChild.settingId === 'labs' && <LabsPanel />}
              {stageChild.type === 'setting' && stageChild.settingId === 'wipe-wallet' && (
                <WipeWalletPanel />
              )}
              {stageChild.type === 'setting' && stageChild.settingId === 'about-handcash' && (
                <AboutHandCashPanel />
              )}
              {stageChild.type === 'setting' && stageChild.settingId === 'recover-tx' && (
                <RecoverFromTxPanel />
              )}
              {stageChild.type === 'setting' && stageChild.settingId === 'chart-apps' && (
                <ChartAppsPanel />
              )}
              {stageChild.type === 'setting' && stageChild.settingId === 'statecharts' && (
                <StatechartsPanel />
              )}
              </RenderProbe>
              </div>
            </div>
          ) : null}

          {showRemoteAccountView && viewed ? (() => {
            const shown = accountViewBalance(viewed)
            const shownSats = accountViewSats(shown)
            return (
              <div
                className="wallet-nav-panel wallet-remote-view-panel"
                data-aeon-part="remote-account-view"
                data-aeon-state={shown.kind}
                role="status"
              >
                <div className="wallet-remote-view-card">
                  <p className="send-status-title">{viewed.name} · Read-only</p>
                  <p className="send-status-sub">
                    {shown.kind === 'loading'
                      ? 'Loading remote snapshot…'
                      : shown.kind === 'remote'
                        ? `Held on another device · ${formatBsvSignificant(shown.sats)}${
                            shown.actionCount != null
                              ? ` · ${shown.actionCount} recorded action${shown.actionCount === 1 ? '' : 's'}`
                              : ''
                          }`
                        : shownSats != null
                          ? `Held on another device · last known balance ${formatBsvSignificant(shownSats)}`
                          : 'Held on another device · balance unavailable'}
                  </p>
                  <p className="wallet-view-note">
                    Activity, collectables, and signing stay on the device that holds this wallet. Sending or swapping moves it here automatically.
                  </p>
                  <button
                    type="button"
                    className="btn btn-ghost"
                    onClick={() => clearAccountView()}
                  >
                    Return to held wallet
                  </button>
                </div>
              </div>
            )
          })() : null}

          <div
            className="wallet-nav-panel"
            hidden={hideSectionPanel}
            inert={hideSectionPanel ? true : undefined}
            aria-hidden={hideSectionPanel || undefined}
          >
            {(mountedLight.has('activity') || mobileInlinePermission) && (
              <div
                className="wallet-nav-slot"
                hidden={activeSection !== 'activity' && !mobileInlinePermission}
                inert={
                  activeSection !== 'activity' && !mobileInlinePermission
                    ? true
                    : undefined
                }
              >
                {mobileInlinePermission && pendingPrompt ? (
                  <PermissionRequestPanel
                    pending={pendingPrompt}
                    onAllow={onPermissionAllow}
                    onDeny={onPermissionDeny}
                  />
                ) : (
                  <RenderProbe id="activity">
                    <MemoTransactionsPanel chain={profile.chain} />
                  </RenderProbe>
                )}
              </div>
            )}
            {mountedLight.has('apps') && (
              <div
                className="wallet-nav-slot"
                hidden={activeSection !== 'apps' || mobileInlinePermission}
                inert={
                  activeSection !== 'apps' || mobileInlinePermission
                    ? true
                    : undefined
                }
              >
                <MemoConnectedAppsPanel
                  apps={apps}
                  openTabCount={browserState.tabs.length}
                  onShowTabs={showBrowserTabs}
                />
              </div>
            )}
            {/* Collect content follows committed navigation, not the urgent
                tab highlight. Unmount when leaving to free ordinal images.
                Remount paints the last durable list (collectables.ts).
                Slot wrapper matches Friends/Identity flex selectors (display:contents). */}
            {nav.section === 'collectables' && activeSection === 'collectables' && !mobileInlinePermission ? (
              <div className="wallet-nav-slot">
                <RenderProbe id="collectables">
                  <MemoInventoryPanel />
                </RenderProbe>
              </div>
            ) : null}
            {mountedLight.has('friends') && (
              <div
                className="wallet-nav-slot"
                hidden={activeSection !== 'friends' || mobileInlinePermission}
                inert={
                  activeSection !== 'friends' || mobileInlinePermission
                    ? true
                    : undefined
                }
              >
                <RenderProbe id="friends">
                  <MemoFriendsPanel chain={profile.chain} />
                </RenderProbe>
              </div>
            )}
            {mountedLight.has('identity') && (
              <div
                className="wallet-nav-slot"
                hidden={activeSection !== 'identity' || mobileInlinePermission}
                inert={
                  activeSection !== 'identity' || mobileInlinePermission
                    ? true
                    : undefined
                }
              >
                <MemoIdentityPanel profile={profile} />
              </div>
            )}
            {mountedLight.has('settings') && (
              <div
                className="wallet-nav-slot"
                hidden={activeSection !== 'settings' || mobileInlinePermission}
                inert={
                  activeSection !== 'settings' || mobileInlinePermission
                    ? true
                    : undefined
                }
              >
                <RenderProbe id="settings">
                  <MemoSettingsPanel />
                </RenderProbe>
              </div>
            )}
          </div>
        </div>

        {compact ? (
          <div
            className="wallet-nav-bar"
            role={contextualDock ? 'group' : 'tablist'}
            aria-label={contextualDock ? 'Wallet action' : 'Wallet sections'}
            data-permission={contextualDock ? '' : undefined}
          >
            <div className="wallet-nav-bar-track">
              {registeredDock ? (
                <WalletActionBar
                  {...registeredDock.actions}
                  placement="nav"
                />
              ) : (
                sectionTabs
              )}
            </div>
          </div>
        ) : null}
      </div>
    </section>
    </WalletNavChromeProvider>
    </WalletActionDockProvider>
  )
})
