import { errorText } from './wallet/errorText'
import { Button } from '@aeon-ui/react'
import { useCallback, useEffect, useState } from 'react'
import { useMachine } from '@xstate/react'
import { stateToAttr } from '@aeon-ui/core'
import { appMachine } from './machines/appMachine'
import { hasVault, hasOrphanedToolboxWallet } from './wallet/vault'
import { clearActiveWallet } from './wallet/session'
import { finishPendingWalletWipe } from './wallet/wipeWallet'
import { handleBrc100Request } from './wallet/brc100Handler'
import { handleDevicePeerRequest } from './wallet/devicePeerHandler'
import { getWalletRuntime } from './wallet/walletRuntime'
import { clearRemoteSnapshots } from './wallet/deviceMesh'
import {
  resolvePermission,
  cancelPendingPermissions,
  clearPermissionSession,
  noteInboundWalletRequest,
  subscribePermissionRequests,
  type PendingPrompt,
} from './wallet/permissions'
import { AuthScreen } from './components/AuthScreen'
import { AuthShell } from './components/AuthShell'
import { Dashboard } from './components/Dashboard'
import { RenderProbe } from './components/RenderProbe'
import { BrandLogo } from './components/BrandLogo'
import { WalletStatusPill, sessionFromMachine } from './components/WalletStatusPill'
import { LockIcon, ScanQrIcon } from './components/icons'
import { openScanFlow } from './wallet/navStore'
import { playWalletSound } from './wallet/soundService'
import { ConnectPermissionDialog } from './components/ConnectPermissionDialog'
import { ActionPermissionDialog } from './components/ActionPermissionDialog'
import { UpdatePrompt } from './components/UpdatePrompt'
import { ScreenshotToast } from './components/ScreenshotToast'
import { AppToastHost } from './components/AppToastHost'
import { CallDock } from './components/calls/CallDock'
import { setAutoPaySettings } from './wallet/autoPay'
import { UpdateProvider } from './wallet/updateProvider'
import { showToast, toastError, toastSuccess } from './wallet/toast'
import { appDisplayName } from './wallet/appIdentity'
import { refreshFromChain } from './wallet/chainIngest'
import { isUtxoHealRunning } from './wallet/utxoHealFromHistory'
import { refreshCloudBackupHealth } from './wallet/cloudBackupHealth'
import { isVaultStoredUnsealed } from './wallet/vaultSealStatus'
import { isRecomposeInFlight } from './wallet/recompose'
import {
  shouldKeepTrustedBalance,
  shouldKeepDisplayBalanceOnConfirmedRead,
  writeTrustedBalance,
} from './wallet/balanceSnapshot'
import { DISPLAY_BALANCE_REFRESH_EVENT, publishDisplayBalanceRefresh } from './wallet/displayBalanceRefresh'
import { shouldAutoUnlock } from './wallet/deviceLockPrefs'
import { swapUnlockHold } from './wallet/swap/unlockHold'
import { getPaymentProgress } from './wallet/paymentProgress'
import { consumeCloudMigrationIntent } from './wallet/cloudMigrationIntent'
import { clearEncryptedImports } from './wallet/import/encryptedImport'

const AUTO_LOCK_IDLE_MS = 15 * 60 * 1000
const SWAP_HOLD_RECHECK_MS = 60 * 1000

export function App() {
  const [snapshot, send] = useMachine(appMachine)
  const [pendingPrompt, setPendingPrompt] = useState<PendingPrompt | null>(null)
  const stateAttr = stateToAttr(snapshot.value)
  const lockWallet = useCallback(
    (reason: 'manual' | 'idle' = 'manual') => {
      clearActiveWallet()
      clearEncryptedImports()
      clearRemoteSnapshots()
      cancelPendingPermissions(reason)
      clearPermissionSession()
      send({ type: 'LOCK' })
    },
    [send],
  )

  const walletReady = snapshot.matches('ready')

  useEffect(() => {
    if (walletReady) consumeCloudMigrationIntent()
  }, [walletReady])

  useEffect(() => {
    // Never interrupt a legal spend phase. Once the chart returns to ready, a
    // fresh idle window begins and unattended keys are removed from memory.
    if (!walletReady) return
    if (shouldAutoUnlock()) return
    let timer = 0
    let hideTimer = 0
    // A swap waiting on this wallet's signature keeps it unlocked until that step's deadline.
    const idleLock = () => {
      const hold = swapUnlockHold()
      if (hold === null) return lockWallet('idle')
      window.clearTimeout(timer)
      timer = window.setTimeout(idleLock, Math.min(Math.max(hold - Date.now(), 0), SWAP_HOLD_RECHECK_MS))
    }
    const arm = () => {
      window.clearTimeout(timer)
      timer = window.setTimeout(idleLock, AUTO_LOCK_IDLE_MS)
    }
    // Locking on every hide (alt-tab / close) remounts the lock screen which
    // auto-prompts Touch ID — fingerprint while the user is leaving. Grace the
    // hide; idle timeout still covers a long background.
    const HIDE_LOCK_GRACE_MS = 5 * 60 * 1000
    const onVisibility = () => {
      if (document.visibilityState === 'hidden') {
        window.clearTimeout(hideTimer)
        hideTimer = window.setTimeout(idleLock, HIDE_LOCK_GRACE_MS)
        return
      }
      window.clearTimeout(hideTimer)
      arm()
    }
    const events: Array<keyof WindowEventMap> = [
      'pointerdown',
      'keydown',
      'touchstart',
      'focus',
    ]
    for (const event of events) window.addEventListener(event, arm, { passive: true })
    document.addEventListener('visibilitychange', onVisibility)
    arm()
    return () => {
      window.clearTimeout(timer)
      window.clearTimeout(hideTimer)
      for (const event of events) window.removeEventListener(event, arm)
      document.removeEventListener('visibilitychange', onVisibility)
    }
  }, [walletReady, lockWallet])

  useEffect(() => {
    let cancelled = false
    ;(async () => {
      try {
        await finishPendingWalletWipe()
        if (cancelled) return
        const [info, vaultOpenError] = await Promise.all([
          window.handcash
            ? window.handcash.getAppInfo()
            : Promise.resolve({
                version: '1.0.0-web',
                name: 'HandCash',
                isPackaged: false,
                platform: 'web',
              }),
          window.handcash?.vaultOpenError?.() ?? Promise.resolve(null),
        ])
        if (cancelled) return
        if (vaultOpenError) throw new Error(vaultOpenError)
        if (cancelled) return
        const vaultPresent = hasVault()
        if (!vaultPresent && window.handcash?.vaultOpenError) {
          const postReadError = await window.handcash.vaultOpenError()
          if (cancelled) return
          if (postReadError) throw new Error(postReadError)
        }
        const orphanedToolbox = !vaultPresent ? await hasOrphanedToolboxWallet() : false
        if (cancelled) return
        send({
          type: 'BOOTSTRAPPED',
          hasVault: vaultPresent,
          version: info.version,
          orphanedToolbox,
        })

        if (vaultPresent && isVaultStoredUnsealed()) {
          showToast({
            title: 'Vault not OS-sealed',
            body: shouldAutoUnlock()
              ? 'This computer has no keyring and this wallet has no lock, so anyone who can read its files can open it. Add a password in Settings → Unlock.'
              : 'This device could not seal the vault with the OS keychain. Your password still encrypts keys; keep the machine locked.',
            tone: 'error',
            durationMs: 9000,
          })
        }

        if (window.handcash?.getBridgeStatus) {
          const status = await window.handcash.getBridgeStatus()
          if (!cancelled) send({ type: 'BRIDGE', online: status.online })
        } else {
          send({ type: 'BRIDGE', online: Boolean(window.handcash) })
        }
      } catch (err) {
        send({ type: 'FAIL', error: errorText(err) })
      }
    })()
    return () => {
      cancelled = true
    }
  }, [send])

  useEffect(() => {
    if (!window.handcash?.onBridgeStatus) return
    return window.handcash.onBridgeStatus((status) => {
      send({ type: 'BRIDGE', online: status.online })
    })
  }, [send])

  useEffect(() => subscribePermissionRequests(setPendingPrompt), [])

  const promptOpen = pendingPrompt !== null
  useEffect(() => {
    window.handcash?.notePromptOpen?.(promptOpen, pendingPrompt?.kind === 'action' ? pendingPrompt.bridgeRequestId : undefined)
  }, [promptOpen, pendingPrompt])

  useEffect(() => {
    if (!window.handcash?.onHttpRequestCancelled) return
    return window.handcash.onHttpRequestCancelled(() => {
      cancelPendingPermissions('http-cancelled')
    })
  }, [])


  useEffect(() => {
    if (!window.handcash) return
    const off = window.handcash.onHttpRequest((event) => {
      const releaseInbound = noteInboundWalletRequest()
      void (async () => {
        try {
          const result = await handleBrc100Request(event, getWalletRuntime())
          window.handcash?.respondHttp({
            request_id: event.request_id,
            status: result.status,
            body: result.body,
          })
        } catch (err) {
          const description = errorText(err)
          window.handcash?.respondHttp({
            request_id: event.request_id,
            status: 500,
            body: JSON.stringify({
              status: 'error',
              code: 'WALLET_HANDLER_ERROR',
              description,
            }),
          })
        } finally {
          releaseInbound()
        }
      })()
    })
    // Soft loads can clear main-process readiness without remounting React.
    // Re-announce while this listener is live so /getVersion cannot stick as
    // renderer-not-ready until restart.
    const announce = () => window.handcash?.announceBridgeReady?.()
    announce()
    const heartbeat = window.setInterval(announce, 4000)
    return () => {
      window.clearInterval(heartbeat)
      off()
    }
  }, [])

  useEffect(() => {
    if (!window.handcash?.onDevicePeerHttpRequest || !window.handcash.respondDevicePeerHttp) {
      return
    }
    const respond = window.handcash.respondDevicePeerHttp.bind(window.handcash)
    const off = window.handcash.onDevicePeerHttpRequest((event) => {
      void (async () => {
        try {
          const result = await handleDevicePeerRequest(event)
          respond({
            request_id: event.request_id,
            status: result.status,
            body: result.body,
          })
        } catch (err) {
          const description = errorText(err)
          respond({
            request_id: event.request_id,
            status: 500,
            body: JSON.stringify({
              status: 'error',
              code: 'DEVICE_PEER_HANDLER_ERROR',
              description,
            }),
          })
        }
      })()
    })
    return off
  }, [])

  const pendingConnect = pendingPrompt?.kind === 'connect' ? pendingPrompt : null
  const pendingAction = pendingPrompt?.kind === 'action' ? pendingPrompt : null

  const walletUnlocked = snapshot.matches('ready')
  useEffect(() => {
    const { profile, balanceSats, balancePending, balanceFreshness } = snapshot.context
    if (!walletUnlocked || !profile || balancePending || balanceFreshness !== 'read') return
    // Persist only fresh local-state observations (SENT / REFRESHED). Never
    // write a cached paint or an invented 0 on an account switch cache miss.
    writeTrustedBalance(profile.identityKey, profile.chain, balanceSats)
  }, [
    walletUnlocked,
    snapshot.context.profile,
    snapshot.context.balanceSats,
    snapshot.context.balancePending,
    snapshot.context.balanceFreshness,
  ])

  useEffect(() => {
    if (!walletUnlocked || snapshot.context.balancePending || snapshot.context.balanceFreshness !== 'read') return
    const ik = snapshot.context.profile?.identityKey
    publishDisplayBalanceRefresh(snapshot.context.balanceSats, ik)
  }, [
    walletUnlocked,
    snapshot.context.balancePending,
    snapshot.context.balanceFreshness,
    snapshot.context.balanceSats,
    snapshot.context.profile?.identityKey,
  ])

  const onSent = useCallback(
    (balanceSats: number) => send({ type: 'SENT', balanceSats }),
    [send],
  )

  const onWalletFail = useCallback((error: string) => {
    playWalletSound('error')
    toastError('Something went wrong', error)
  }, [])

  const handleBalanceRefresh = useCallback(
    (balanceSats: number) => {
      // A BRC-39 pull temporarily replaces local state. An empty read in that
      // window is not proof the wallet was spent; keep the trusted figure until
      // recompose completes and reports its final Toolbox balance.
      if (
        shouldKeepTrustedBalance(
          snapshot.context.balanceSats,
          balanceSats,
          isRecomposeInFlight(),
        )
      ) {
        console.info('[balance] kept trusted balance during recompose')
        return
      }
      // Confirmed-only reads omit pending change from live local sends. Only
      // hold the higher display while a payment is actually in flight — otherwise
      // a poisoned high figure blocks heal/refresh forever.
      if (
        shouldKeepDisplayBalanceOnConfirmedRead(
          snapshot.context.balanceSats,
          balanceSats,
          getPaymentProgress().phase !== 'idle',
        )
      ) {
        console.info('[balance] kept display total — confirmed read omitted pending change')
        return
      }
      send({ type: 'REFRESHED', balanceSats })
    },
    [send, snapshot.context.balanceSats],
  )

  useEffect(() => {
    const onBalanceRefreshed = (event: Event) => {
      const detail = (
        event as CustomEvent<{ balanceSats?: number; identityKey?: string | null }>
      ).detail
      if (typeof detail?.balanceSats !== 'number') return
      const activeIk = snapshot.context.profile?.identityKey
      if (!activeIk || !detail.identityKey || detail.identityKey !== activeIk) {
        // Abandoned or unscoped ingest — ignore so it cannot paint another account.
        return
      }
      handleBalanceRefresh(detail.balanceSats)
    }
    document.addEventListener(DISPLAY_BALANCE_REFRESH_EVENT, onBalanceRefreshed)
    return () =>
      document.removeEventListener(
        DISPLAY_BALANCE_REFRESH_EVENT,
        onBalanceRefreshed,
      )
  }, [handleBalanceRefresh, snapshot.context.profile?.identityKey])

  const handleManualSync = useCallback(async () => {
    if (!walletUnlocked) return
    if (isUtxoHealRunning()) {
      toastError(
        'Sync paused',
        'Balance heal is running — wait for it to finish, then try again.',
      )
      return
    }
    playWalletSound('soft')
    try {
      const sats = await refreshFromChain({ forceReview: true, announceReceive: true })
      if (sats != null) handleBalanceRefresh(sats)
      void refreshCloudBackupHealth()
    } catch (err) {
      toastError('Refresh failed', errorText(err))
    }
  }, [handleBalanceRefresh, walletUnlocked])

  return (
    <UpdateProvider>
      <div className="app-shell" data-aeon-scope="app" data-aeon-state={stateAttr}>
        <header className="titlebar aeon-titlebar">
          <BrandLogo variant="green" />
          <div className="titlebar-end" data-aeon-no-drag>
            <WalletStatusPill
              session={sessionFromMachine(snapshot.value)}
              bridgeOnline={snapshot.context.bridgeOnline}
              onManualSync={walletUnlocked ? handleManualSync : undefined}
            />
            {snapshot.matches('ready') && (
              <div className="titlebar-actions">
                <button
                  type="button"
                  className="titlebar-action-btn"
                  aria-label="Scan QR code"
                  title="Scan QR code"
                  onClick={() => {
                    playWalletSound('soft')
                    openScanFlow()
                  }}
                >
                  <ScanQrIcon size={18} />
                </button>
                <button
                  type="button"
                  className="titlebar-action-btn"
                  aria-label="Lock wallet"
                  title="Lock wallet"
                  onClick={() => {
                    playWalletSound('soft')
                    lockWallet('manual')
                  }}
                >
                  <LockIcon size={18} />
                </button>
              </div>
            )}
          </div>
        </header>

        <main className="stage">
          {snapshot.matches('boot') && (
            <AuthShell state="loading">
              <section className="auth-screen" data-aeon-state="loading">
                <div className="auth-copy">
                  <h1 className="auth-title">Opening…</h1>
                  <p className="auth-lede">Getting your wallet ready.</p>
                </div>
              </section>
            </AuthShell>
          )}

          {snapshot.matches('failure') && (
            <AuthShell state="failure">
              <section className="auth-screen" data-aeon-state="failure">
                <div className="auth-copy">
                  <h1 className="auth-title">Something broke</h1>
                  <p className="error auth-error">{snapshot.context.error}</p>
                </div>
                <Button.Root variant="solid" className="btn btn-primary auth-submit" onClick={() => send({ type: 'CLEAR_ERROR' })}>
                  <Button.Label>Retry</Button.Label>
                </Button.Root>
              </section>
            </AuthShell>
          )}

          {(snapshot.matches('onboarding') || snapshot.matches('locked')) && (
            <AuthShell state={snapshot.matches('onboarding') ? 'onboarding' : 'locked'}>
              <AuthScreen
                mode={snapshot.matches('onboarding') ? 'onboarding' : 'locked'}
                error={snapshot.context.error}
                recoveryOnly={snapshot.context.recoveryOnly}
                onCreated={(profile, balanceSats) => send({ type: 'CREATED', profile, balanceSats })}
                onUnlocked={(profile, balanceSats) => send({ type: 'UNLOCKED', profile, balanceSats })}
                onBalanceRefreshed={handleBalanceRefresh}
                onFail={(error) => send({ type: 'FAIL', error })}
              />
            </AuthShell>
          )}

          {snapshot.matches('ready') && snapshot.context.profile && (
            <RenderProbe id="dashboard">
            <Dashboard
              key={snapshot.context.profile.identityKey}
              profile={snapshot.context.profile}
              balanceSats={snapshot.context.balanceSats}
              balancePending={snapshot.context.balancePending}
              onSent={onSent}
              onRefreshBalance={handleBalanceRefresh}
              onFail={onWalletFail}
              onAccountSwitchStarted={(profile) =>
                send({ type: 'ACCOUNT_SWITCH_STARTED', profile })
              }
              onAccountSwitched={(profile, balanceSats) =>
                send({ type: 'ACCOUNT_SWITCHED', profile, balanceSats })
              }
            />
            </RenderProbe>
          )}
        </main>

        {snapshot.matches('ready') && <CallDock />}
        <AppToastHost />
        <UpdatePrompt />
        <ScreenshotToast />

        {/*
          Unlocked desktop: right column (Dashboard).
          Unlocked mobile: Activity + bottom Accept/Decline (WalletNav).
          Locked (any): modal prompts so a request can still be decided.
        */}
        {!walletUnlocked && (
          <>
            <ConnectPermissionDialog
              pending={pendingConnect}
              onAllow={(autoPay) => {
                if (!pendingConnect) return false
                if (!resolvePermission(pendingConnect.id, 'allow')) return false
                if (autoPay) {
                  setAutoPaySettings(pendingConnect.origin, autoPay)
                }
                playWalletSound('connect')
                toastSuccess(
                  'Connected',
                  `${appDisplayName(pendingConnect.origin)} can use your wallet`,
                )
                return true
              }}
              onDeny={() => {
                if (pendingConnect) {
                  if (!resolvePermission(pendingConnect.id, 'deny')) return
                  playWalletSound('deny')
                }
              }}
            />

            <ActionPermissionDialog
              pending={pendingAction}
              onAllow={(autoPay, lifetime) => {
                if (!pendingAction) return false
                if (!resolvePermission(pendingAction.id, 'allow', lifetime)) return false
                if (autoPay) {
                  setAutoPaySettings(pendingAction.origin, autoPay)
                }
                playWalletSound('approve')
                toastSuccess(
                  'Approved',
                  pendingAction.title || appDisplayName(pendingAction.origin),
                )
                return true
              }}
              onDeny={() => {
                if (!pendingAction) return false
                if (!resolvePermission(pendingAction.id, 'deny')) return false
                playWalletSound('deny')
                return true
              }}
            />
          </>
        )}
      </div>
    </UpdateProvider>
  )
}
