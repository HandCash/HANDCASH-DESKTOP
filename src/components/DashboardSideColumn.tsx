import type { PermissionLifetime } from '../wallet/permissions'
import { memo, useCallback, useEffect, useRef, useState, useSyncExternalStore } from 'react'
import type { WalletProfile } from '../machines/appMachine'
import {
  accountViewBalance,
  clearAccountView,
  getAccountView,
  subscribeAccountView,
} from '../wallet/accountView'
import { useCompactShell } from '../wallet/isCompactShell'
import {
  resolvePermission,
  subscribePermissionRequests,
  type PendingAction,
  type PendingPrompt,
} from '../wallet/permissions'
import { getSideScanOpen, subscribeSideScan } from '../wallet/navStore'
import { releaseWarmedQrCamera } from '../wallet/qrCameraWarm'
import { playWalletSound } from '../wallet/soundService'
import { toastSuccess } from '../wallet/toast'
import { appDisplayName } from '../wallet/appIdentity'
import { setAutoPaySettings } from '../wallet/autoPay'
import { WhatIsBsvPanel } from './WhatIsBsvPanel'
import { ScanPanel } from './ScanPanel'
import { RecentActivityPanel } from './RecentActivity'
import { PermissionRequestPanel } from './PermissionRequestPanel'
import { PermissionItemPreview } from './PermissionItemPreview'
import { LoadingSpinner } from './LoadingSpinner'
import { RenderProbe } from './RenderProbe'
import {
  getPaymentProgress,
  subscribePaymentProgress,
  type PaymentProgress,
} from '../wallet/paymentProgress'

type Props = {
  profile: WalletProfile
  /** BSV the ticker reports as held; null while the balance is still being read. */
  heldBsvSats: number | null
}

/**
 * Desktop right column — permission prompts, payment progress, activity feed.
 * Isolated so payment-progress ticks do not re-render WalletNav / collectables.
 * Compact / phone shells collapse this to WhatIsBsvPanel (layout-compact.css).
 */
export const DashboardSideColumn = memo(function DashboardSideColumn({ profile, heldBsvSats }: Props) {
  const compact = useCompactShell()
  const viewed = useSyncExternalStore(subscribeAccountView, getAccountView, getAccountView)
  const sideRef = useRef<HTMLElement>(null)
  const [pendingPrompt, setPendingPrompt] = useState<PendingPrompt | null>(null)
  const [paymentProgress, setPaymentProgressState] = useState<PaymentProgress>(() =>
    getPaymentProgress(),
  )
  const [lastApproved, setLastApproved] = useState<PendingAction | null>(null)
  const [sideScanOpen, setSideScanOpen] = useState(
    () => !compact && getSideScanOpen(),
  )

  const sideApproval = !compact && pendingPrompt != null
  // Native item/BSV sends keep Your activity visible so Sending… stays in the
  // feed. The Working overlay is only for BRC-100 permission processing.
  const permissionWorking =
    !compact &&
    pendingPrompt == null &&
    lastApproved != null &&
    paymentProgress.phase !== 'idle'
  const sideBusy = sideApproval || permissionWorking

  useEffect(() => {
    if (compact) return
    return subscribePermissionRequests(setPendingPrompt)
  }, [compact])
  useEffect(() => {
    if (compact) return
    return subscribePaymentProgress(setPaymentProgressState)
  }, [compact])
  useEffect(() => {
    if (pendingPrompt) setLastApproved(null)
  }, [pendingPrompt?.id])
  useEffect(() => {
    if (paymentProgress.phase === 'idle') setLastApproved(null)
  }, [paymentProgress.phase])
  useEffect(() => {
    if (!sideBusy || !sideRef.current) return
    sideRef.current.scrollIntoView({ block: 'nearest', behavior: 'smooth' })
  }, [sideBusy, pendingPrompt?.id, paymentProgress.phase])
  useEffect(() => {
    if (compact) return
    return subscribeSideScan((open) => {
      setSideScanOpen(open)
      if (!open) releaseWarmedQrCamera()
    })
  }, [compact])

  const onPermissionAllow = useCallback(
    (autoPay?: { enabled: boolean; maxUsd: number; windowHours: number }, lifetime?: PermissionLifetime) => {
      if (!pendingPrompt) return false
      if (!resolvePermission(pendingPrompt.id, 'allow', lifetime)) return false
      if (autoPay) setAutoPaySettings(pendingPrompt.origin, autoPay)
      const name = appDisplayName(pendingPrompt.origin)
      if (
        pendingPrompt.kind === 'action' &&
        (pendingPrompt.method === 'createAction' ||
          pendingPrompt.method === 'signAction' ||
          pendingPrompt.method === 'createMarketListingAdvert' ||
          pendingPrompt.method === 'createCancelMarketListingAdvert' ||
          pendingPrompt.method === 'purchaseMarketListing')
      ) {
        setLastApproved(pendingPrompt)
      }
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

  if (compact) {
    // Compact layout (see layout-compact.css) places this between hero and nav;
    // it is also the only toast viewport on phone shells.
    return <WhatIsBsvPanel heldBsvSats={heldBsvSats} />
  }

  return (
    <aside
      ref={sideRef}
      className="dashboard-side"
      data-aeon-scope="dashboard-side"
      data-aeon-state={sideBusy ? 'permission' : 'idle'}
    >
      {sideApproval && pendingPrompt ? (
        <section className="panel permission-side-panel" aria-label="Permission request">
          <PermissionRequestPanel
            pending={pendingPrompt}
            onAllow={onPermissionAllow}
            onDeny={onPermissionDeny}
            actions="inline"
          />
        </section>
      ) : sideBusy ? (
        <section
          className="panel permission-side-panel permission-side-panel--processing"
          aria-label={paymentProgress.label || 'Working'}
          aria-busy="true"
        >
          <div className="loading-spinner-wrap">
            <LoadingSpinner size="lg" />
          </div>
          <p className="send-status-title">{paymentProgress.label || 'Working…'}</p>
          <p className="send-status-sub">
            {paymentProgress.detail ||
              (lastApproved
                ? `${lastApproved.title} — ${appDisplayName(lastApproved.origin)}`
                : 'Finishing the approved request.')}
          </p>
          {lastApproved?.itemOutpoint || lastApproved?.tokenId || lastApproved?.itemName ? (
            <PermissionItemPreview
              outpoint={lastApproved.itemOutpoint}
              tokenId={lastApproved.tokenId}
              itemName={lastApproved.itemName}
              itemImageUrl={lastApproved.itemImageUrl}
              previewKind={lastApproved.previewKind}
            />
          ) : null}
        </section>
      ) : viewed ? (() => {
        const shown = accountViewBalance(viewed)
        return (
          <>
            {sideScanOpen ? <ScanPanel placement="side" /> : <WhatIsBsvPanel heldBsvSats={heldBsvSats} />}
            <section
              className="panel wallet-view-side-panel"
              data-aeon-part="view-only-side"
              data-aeon-state={shown.kind}
              aria-label={`${viewed.name} read-only status`}
            >
              <p className="send-status-title">{viewed.name} · Read-only</p>
              <p className="send-status-sub">
                {shown.kind === 'loading'
                  ? 'Loading remote snapshot from another device…'
                  : shown.kind === 'remote'
                    ? `Held on another device${
                        shown.actionCount != null ? ` · ${shown.actionCount} recorded action${shown.actionCount === 1 ? '' : 's'}` : ''
                      }. Recent activity stays on the holding device.`
                    : 'Held on another device. Recent activity stays on the holding device.'}
              </p>
              <button
                type="button"
                className="btn btn-ghost"
                onClick={() => clearAccountView()}
              >
                Back to held wallet
              </button>
            </section>
          </>
        )
      })() : (
        <>
          {sideScanOpen ? <ScanPanel placement="side" /> : <WhatIsBsvPanel heldBsvSats={heldBsvSats} />}
          <RenderProbe id="recent-activity">
            <RecentActivityPanel chain={profile.chain} />
          </RenderProbe>
        </>
      )}
    </aside>
  )
})
