import { FeatureAccessPanel } from './FeatureAccessPanel'
import { Button } from '@aeon-ui/react'
import { useEffect, useMemo, useState, useSyncExternalStore } from 'react'
import { AppAvatar } from './AppAvatar'
import { CollectionViewToggle } from './CollectionViewToggle'
import { SkeletonAppRow } from './Skeleton'
import { AppLauncherGrid } from './AppLauncherGrid'
import { launcherTiles } from '../apps/launcherTiles'
import { appDisplayName, appHomepage } from '../wallet/appIdentity'
import type { ConnectedApp } from '../wallet/permissions'
import {
  formatPrimaryFromSats,
  getCachedUsdPerBsv,
  satsToUsd,
  subscribeUsdRate,
} from '../wallet/fx'
import {
  getDisplayCurrency,
  subscribeDisplayCurrency,
  type DisplayCurrency,
} from '../wallet/displayCurrency'
import {
  getAppActivityVolume,
  getAppLastActivityAt,
  getAppMoneySummary,
  getSpentSatsSince,
  subscribeAppActivity,
} from '../wallet/appActivity'
import { getAutoPaySettings, subscribeAutoPay } from '../wallet/autoPay'
import {
  getCollectionView,
  subscribeCollectionView,
  type CollectionView,
} from '../wallet/collectionView'
import { isCompactLayout, subscribeCompactLayout } from '../wallet/layoutViewport'
import { openAppDetails, openDevKeys, openNativeApp } from '../wallet/navStore'
import { playWalletSound } from '../wallet/soundService'
import { CodeIcon, FileIcon, SettingsIcon, ViewGridIcon } from './icons'
import { AppLaunchMenu } from './AppLaunchMenu'
import { AppsSearchBar, appsSearchAddress, canOpenAppAddresses } from './AppsSearchBar'
import { TitlebarActions } from './WalletNavChrome'

type Props = {
  apps: ConnectedApp[]
  openTabCount: number
  onShowTabs: () => void
}

function AppSpendLimit({
  origin,
  usdPerBsv,
}: {
  origin: string
  usdPerBsv: number | null
}) {
  const autoPay = getAutoPaySettings(origin)
  if (!autoPay?.enabled || !usdPerBsv) {
    return (
      <div
        className="connected-app-limit connected-app-limit--empty"
        aria-hidden="true"
      />
    )
  }
  const since = Date.now() - autoPay.windowHours * 60 * 60_000
  const spentUsd = satsToUsd(getSpentSatsSince(origin, since), usdPerBsv)
  const progress = spentUsd / autoPay.maxUsd
  const title = `$${spentUsd.toFixed(2)} of $${autoPay.maxUsd.toFixed(2)} AutoPay used over ${autoPay.windowHours}h`
  const percent = Math.min(100, Math.max(0, progress * 100))
  return (
    <div
      className="connected-app-limit"
      role="progressbar"
      aria-label="AutoPay limit used"
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={Math.round(percent)}
      title={title}
    >
      <span style={{ width: `${percent}%` }} />
    </div>
  )
}

type AppCardProps = {
  app: ConnectedApp
  currency: DisplayCurrency
  usdPerBsv: number | null
}

function AppCardMain({
  app,
  name,
  ready,
  size,
  onReady,
}: {
  app: ConnectedApp
  name: string
  ready: boolean
  size: 'sm' | 'md'
  onReady: () => void
}) {
  return (
    <div className="connected-app-card-top">
      <button
        type="button"
        className="connected-app-main"
        tabIndex={ready ? 0 : -1}
        onClick={() => {
          playWalletSound('soft')
          openAppDetails(app)
        }}
      >
        <AppAvatar origin={app.origin} name={name} size={size} onReady={onReady} />
        <span className="connected-app-body">
          <strong className={size === 'sm' ? 'connected-app-name' : 'collection-grid-name'}>
            {name}
          </strong>
          <span className={`${size === 'sm' ? 'connected-app-host' : 'collection-grid-host'} mono`}>
            {app.origin}
          </span>
        </span>
      </button>
    </div>
  )
}

function AppCardStats({ app, currency, usdPerBsv }: AppCardProps) {
  const primary = formatPrimaryFromSats(getAppMoneySummary(app.origin).spent24h, currency, usdPerBsv)
  return (
    <div className="connected-app-stats">
      <span className="connected-app-usd" data-currency={currency}>
        <span className="connected-app-usd-primary">{primary}</span>
        <span className="connected-app-usd-label">spent 24h</span>
      </span>
      <AppSpendLimit origin={app.origin} usdPerBsv={usdPerBsv} />
    </div>
  )
}

function AppCardActions({ app, name }: { app: ConnectedApp; name: string }) {
  const home = appHomepage(app.origin)
  return (
    <div className="connected-app-card-actions">
      <Button.Root
        variant="ghost"
        className="btn btn-ghost btn-icon connected-app-icon-action"
        aria-label={`Manage ${name}`}
        title={`Manage ${name}`}
        onClick={() => openAppDetails(app)}
      >
        <SettingsIcon size={17} />
      </Button.Root>
      {home ? <AppLaunchMenu url={home} origin={app.origin} name={name} /> : null}
    </div>
  )
}

function AppListItem(props: AppCardProps) {
  const [ready, setReady] = useState(false)
  const name = props.app.name || appDisplayName(props.app.origin)
  return (
    <li className="connected-app-row" data-ready={ready ? true : undefined}>
      {!ready ? <SkeletonAppRow /> : null}
      {/* Keep in DOM (not display:none) so favicon can load under the skeleton. */}
      <div className={ready ? 'connected-app-row-live' : 'media-preload'}>
        <AppCardMain app={props.app} name={name} ready={ready} size="sm" onReady={() => setReady(true)} />
        <AppCardStats {...props} />
        <AppCardActions app={props.app} name={name} />
      </div>
    </li>
  )
}

export function ConnectedAppsPanel({ apps, openTabCount, onShowTabs }: Props) {
  const [usdPerBsv, setUsdPerBsv] = useState<number | null>(() => getCachedUsdPerBsv())
  const [currency, setCurrency] = useState<DisplayCurrency>(() => getDisplayCurrency())
  const [view, setView] = useState<CollectionView>(() => getCollectionView('apps'))
  const [tick, setTick] = useState(0)
  const [query, setQuery] = useState('')

  useEffect(() => subscribeUsdRate(setUsdPerBsv), [])
  useEffect(() => subscribeDisplayCurrency(setCurrency), [])
  useEffect(() => subscribeCollectionView(setView, 'apps'), [])
  useEffect(() => subscribeAppActivity(() => setTick((n) => n + 1)), [])
  useEffect(() => subscribeAutoPay(() => setTick((n) => n + 1)), [])

  const orderedApps = useMemo(() => {
    void tick
    return apps.slice().sort((a, b) => {
      const vol = getAppActivityVolume(b.origin) - getAppActivityVolume(a.origin)
      if (vol !== 0) return vol
      const recent = getAppLastActivityAt(b.origin) - getAppLastActivityAt(a.origin)
      if (recent !== 0) return recent
      return b.connectedAt - a.connectedAt
    })
  }, [apps, tick])

  const filteredApps = useMemo(() => {
    const q = query.trim().toLowerCase()
    if (!q) return orderedApps
    return orderedApps.filter((app) => {
      const name = (app.name || appDisplayName(app.origin)).toLowerCase()
      const origin = app.origin.toLowerCase()
      const home = (appHomepage(app.origin) ?? '').toLowerCase()
      return name.includes(q) || origin.includes(q) || home.includes(q)
    })
  }, [orderedApps, query])
  const showNotes = !query.trim() || 'notes'.includes(query.trim().toLowerCase())
  const tiles = useMemo(() => {
    const q = query.trim().toLowerCase()
    return launcherTiles([], filteredApps).filter((t) => t.kind === 'peer' || !q || t.label.toLowerCase().includes(q))
  }, [filteredApps, query])
  const compact = useSyncExternalStore(subscribeCompactLayout, isCompactLayout, isCompactLayout)
  const canOpen = canOpenAppAddresses(compact)
  const address = appsSearchAddress(query, canOpen)

  return (
    <div
      className="nav-section-body nav-section-with-scroll"
      data-aeon-scope="connected-apps"
      data-aeon-state={view}
    >
      <FeatureAccessPanel />
      <div className="connected-panel-head">
        <h2>Apps</h2>
        <TitlebarActions section="apps" className="connected-panel-head-actions">
          {apps.length > 0 || canOpen ? (
            <AppsSearchBar
              query={query}
              onQueryChange={setQuery}
              topMatch={filteredApps[0] ?? null}
              canOpen={canOpen}
            />
          ) : null}
          <Button.Root
            variant="ghost"
            className="wallet-nav-chrome-btn connected-app-tabs-button"
            aria-label={`Show ${openTabCount} open web ${openTabCount === 1 ? 'page' : 'pages'}`}
            title="Open web pages"
            disabled={openTabCount === 0}
            onClick={() => {
              playWalletSound('soft')
              onShowTabs()
            }}
          >
            <ViewGridIcon size={16} />
            <span>{openTabCount}</span>
          </Button.Root>
          <Button.Root
            variant="ghost"
            className="wallet-nav-chrome-btn"
            aria-label="Developer keys"
            title="Developer keys"
            onClick={() => {
              playWalletSound('soft')
              openDevKeys()
            }}
          >
            <CodeIcon size={16} />
          </Button.Root>
          <CollectionViewToggle label="Apps view" scope="apps" />
        </TitlebarActions>
      </div>
      {view === 'grid' ? (
        <div className="nav-section-scroll-body">
          {tiles.length === 0 ? (
            address ? null : (
            <div className="friends-empty">
              <strong>No apps found</strong>
              <span>Try another name or origin.</span>
            </div>
            )
          ) : (
            <AppLauncherGrid tiles={tiles} />
          )}
        </div>
      ) : (
        <>
        <div className="nav-section-scroll-body">
          {!showNotes && filteredApps.length === 0 ? (
            address ? null : (
            <div className="friends-empty">
              <strong>No apps found</strong>
              <span>Try another name or origin.</span>
            </div>
            )
          ) : (
            <ul className="connected-app-list">
              {showNotes ? (
                <li className="connected-app-row" data-ready="">
                  <div className="connected-app-row-live">
                    <div className="connected-app-card-top">
                      <button type="button" className="connected-app-main" onClick={() => { playWalletSound('soft'); openNativeApp('notes') }}>
                        <span className="app-launcher-glyph" aria-hidden="true"><FileIcon size={18} /></span>
                        <span className="connected-app-body"><strong className="connected-app-name">Notes</strong><span className="connected-app-host">Private device notes</span></span>
                      </button>
                    </div>
                  </div>
                </li>
              ) : null}
              {filteredApps.map((app) => (
                <AppListItem
                  key={app.origin}
                  app={app}
                  currency={currency}
                  usdPerBsv={usdPerBsv}
                />
              ))}
            </ul>
          )}
        </div>
        </>
      )}
    </div>
  )
}
