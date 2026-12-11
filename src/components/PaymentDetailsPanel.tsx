import { Button } from '@aeon-ui/react'
import { useEffect, useMemo, useState } from 'react'
import { useActivityAction } from '../hooks/useAsyncAction'
import { AsyncActionPrompt } from './AsyncActionPrompt'
import { AppAvatar } from './AppAvatar'
import { AssetIssuers } from './AssetIssuers'
import { CoinDepositDetails } from './CoinDepositDetails'
import { ReceiveIcon } from './icons'
import { HistoryActionBadge, HistoryAppBadge, HistoryIconCluster } from './RecentActivity'
import { appDisplayName } from '../wallet/appIdentity'
import {
  activityEntryKey,
  activityDetailLabel,
  activityEntryTitle,
  activityRecipientLabel,
  activityTokenAmountDisplay,
  coinActivityChain,
  getActivityById,
  isEventActivity,
  isFailedActivity,
  isFailedMarketListingActivity,
  activityFailureLabel,
  isItemActivity,
  isMintCollectableActivity,
  isMintTokenActivity,
  isPendingActivity,
  isTokenActivity,
  listActivityFeed,
  sameActivityRow,
  subscribeAppActivity,
  WALLET_ACTIVITY_ORIGIN,
  type ActivityEntry,
  type ActivityItem,
} from '../wallet/appActivity'
import {
  classifyActivitySettlement,
  confirmationsFromHeights,
  formatSettlementLabel,
  inFlightSettlementLabel,
  plainInvalidationCause,
} from '../wallet/settlementCopy'
import { getTxByTxid, subscribeTxStore } from '../wallet/txStore'
import {
  getPendingMinerSubmit,
  retryPendingMinerSubmitNow,
  subscribePendingMinerOutbox,
} from '../wallet/pendingMinerOutbox'
import { signedChequeAtomic } from '../wallet/signedChequeArchive'
import { activityRowState } from '../features/activity/activityRowState'
import { viewActivityItem } from '../wallet/activityItemView'
import { activityContactLink } from '../wallet/itemHistory'
import {
  activityBatchName,
  activityBatchOf,
  composeActivityRecords,
  moneyLegForEntry,
} from '../wallet/activityRecords'
import {
  activityActionMark,
  canonicalActivityMethod,
} from '../wallet/activityActionMark'
import {
  formatPrimaryFromSats,
  formatSecondaryFromSats,
  getCachedUsdPerBsv,
  subscribeUsdRate,
} from '../wallet/fx'
import { coinActivityUsdLabel } from '../wallet/heldValue'
import { useCoinPrices } from '../features/heldCoins'
import { COIN_INFO, type CoinChain } from '../wallet/coins/coinChains'
import {
  getDisplayCurrency,
  subscribeDisplayCurrency,
  type DisplayCurrency,
} from '../wallet/displayCurrency'
import { coinTxExplorerUrl, isExplorerTxid, txExplorerUrl } from '../wallet/txExplorer'
import type { Chain } from '../wallet/vault'
import { DeferredImage } from './DeferredImage'
import {
  getCachedCollectables,
  normalizeOutpoint,
} from '../wallet/collectables'
import { isItemProven } from '../wallet/provenCache'
import {
  clearNavChild,
  openAddFriend,
  openCollectableDetails,
  openFriendDetails,
  openSendFlow,
  setNavSection,
} from '../wallet/navStore'
import {
  clearSpendAttempt,
  isSpendAttempt,
  releaseSpendAttemptFunds,
  resolveSpendAttemptFate,
  retrySpendAttempt,
  spendAttemptState,
  SPEND_ATTEMPT_PEER_PUBLISHES,
  type SpendAttemptFate,
} from '../wallet/spendAttempt'
import { toastError, toastSuccess } from '../wallet/toast'
import { playWalletSound } from '../wallet/soundService'
import {
  createCancelMarketListingAdvert,
  getMarketListingAuthorization,
} from '../wallet/marketListing'
import { useBrc29NoticeDelivery } from '../hooks/useBrc29NoticeDelivery'
import { retryBrc29NoticeNow } from '../wallet/pendingBrc29Outbox'
import { getWalletRuntime } from '../wallet/walletRuntime'

type Props = {
  entryId: string
  chain: Chain
}

function openExplorer(url: string) {
  if (window.handcash?.openExternal) {
    void window.handcash.openExternal(url)
  } else {
    window.open(url, '_blank', 'noopener,noreferrer')
  }
}

/** Open the collectable only when this wallet still holds that origin. */
function itemLinkOutpoint(item: ActivityItem | undefined): string | null {
  if (!item) return null
  if (item.tokenId?.trim()) return null
  const originKey = item.origin
    .trim()
    .toLowerCase()
    .replace(/\.(\d+)$/, '_$1')
  const pointKey = item.outpoint
    ? normalizeOutpoint(item.outpoint)
    : ''
  const held = getCachedCollectables().find((c) => {
    const heldOrigin = c.origin
      .trim()
      .toLowerCase()
      .replace(/\.(\d+)$/, '_$1')
    const heldPoint = normalizeOutpoint(c.outpoint)
    return (
      (pointKey && heldPoint === pointKey) ||
      (originKey && heldOrigin === originKey)
    )
  })
  return held?.outpoint ?? null
}

function eventStatusLabel(recorded: string): string {
  const method = canonicalActivityMethod(recorded)
  if (method === 'connect' || method === 'approve') return 'Approved'
  if (method === 'connect-deny' || method === 'deny') return 'Cancelled'
  if (method === 'disconnect') return 'Removed'
  if (method === 'market-list') return 'Listed'
  if (method === 'market-cancel') return 'Cancelled'
  if (method === 'direct-offer-list') return 'Listed (direct offer)'
  if (method === 'direct-offer-cancel') return 'Cancelled'
  if (method === 'add-friend') return 'Added'
  if (method === 'forget-collectable') return 'Forgot'
  return 'Done'
}

function activityRecordForEntry(
  entry: ActivityEntry,
  recent: readonly ActivityEntry[],
) {
  return (
    composeActivityRecords(recent).find((row) =>
      row.entries.some(
        (leg) => activityEntryKey(leg) === activityEntryKey(entry),
      ),
    ) ?? null
  )
}

function expandedActivityLegs(
  entry: ActivityEntry,
  recent: readonly ActivityEntry[],
): ActivityEntry[] {
  const record = activityRecordForEntry(entry, recent)
  if (!record) return [entry]
  const rows: ActivityEntry[] = []
  const seen = new Set<string>()
  for (const leg of [record.subject, ...record.assets]) {
    const key = activityEntryKey(leg)
    if (seen.has(key)) continue
    seen.add(key)
    rows.push(leg)
  }
  if (record.money) {
    const key = activityEntryKey(record.money)
    if (!seen.has(key)) rows.push(record.money)
  }
  return rows
}

function IdentityMark({
  label,
  onClick,
}: {
  label: string
  onClick?: () => void
}) {
  if (!onClick) {
    return <span className="payment-tx-id">{label}</span>
  }
  return (
    <button
      type="button"
      className="payment-tx-id is-link"
      onClick={() => {
        playWalletSound('soft')
        onClick()
      }}
    >
      {label}
    </button>
  )
}

function PaymentBreakdownRow({
  entry,
  currency,
  usdPerBsv,
  coinPrices,
}: {
  entry: ActivityEntry
  currency: DisplayCurrency
  usdPerBsv: number | null
  coinPrices: Record<CoinChain, number | null>
}) {
  const shown = entry.item ? viewActivityItem(entry.item) : undefined
  const named = shown ? { ...entry, item: shown } : entry
  const mark = activityActionMark(entry)
  const itemName = shown?.name?.trim()
  const title = itemName || activityEntryTitle(named)
  const contact = activityContactLink(entry)
  const peer = contact?.label ?? activityRecipientLabel(entry)
  const token = isTokenActivity(entry)
  const item = isItemActivity(entry)
  const amount =
    token || (!item && entry.sats > 0)
      ? token
        ? (currency === 'usd' ? coinActivityUsdLabel(named, coinPrices) : null) ?? activityTokenAmountDisplay(named)
        : `${entry.kind === 'spent' ? '−' : '+'}${formatPrimaryFromSats(entry.sats, currency, usdPerBsv)}`
      : null
  const itemOutpoint = itemLinkOutpoint(shown)
  const openItem = itemOutpoint
    ? () => {
        playWalletSound('soft')
        openCollectableDetails(itemOutpoint)
      }
    : null
  const openPeer = contact?.friendId
    ? () => openFriendDetails(contact.friendId!)
    : contact
      ? () =>
          openAddFriend({
            identityKey: contact.identityKey,
            label: contact.label,
          })
      : undefined

  return (
    <li data-aeon-part="tx-leg" data-aeon-state={mark ?? 'event'}>
      <HistoryIconCluster entry={entry} stacked={false} />
      <div className="payment-tx-leg-copy">
        {openItem ? (
          <button
            type="button"
            className="payment-tx-leg-title is-link"
            onClick={openItem}
          >
            {title}
          </button>
        ) : (
          <strong className="payment-tx-leg-title">{title}</strong>
        )}
        {peer ? (
          <span className="payment-tx-leg-meta">
            {entry.kind === 'spent' ? (
              <>
                <IdentityMark
                  label="You"
                  onClick={() => setNavSection('identity')}
                />
                <span aria-hidden>→</span>
                <IdentityMark label={peer} onClick={openPeer} />
              </>
            ) : entry.kind === 'earned' ? (
              <>
                <IdentityMark label={peer} onClick={openPeer} />
                <span aria-hidden>→</span>
                <IdentityMark
                  label="You"
                  onClick={() => setNavSection('identity')}
                />
              </>
            ) : null}
          </span>
        ) : null}
      </div>
      {amount ? (
        <span className="history-amount">{amount}</span>
      ) : null}
    </li>
  )
}

export function PaymentDetailsPanel({ entryId, chain }: Props) {
  const [entry, setEntry] = useState<ActivityEntry | null>(() =>
    getActivityById(entryId),
  )
  const [usdPerBsv, setUsdPerBsv] = useState<number | null>(() =>
    getCachedUsdPerBsv(),
  )
  const [currency, setCurrency] = useState<DisplayCurrency>(() =>
    getDisplayCurrency(),
  )
  const coinPrices = useCoinPrices()
  const [attemptFate, setAttemptFate] = useState<SpendAttemptFate>({
    kind: 'notAttempt',
  })
  const [, setLifecycleRev] = useState(0)
  // One exclusive mutation at a time — retry / clear / release — with
  // its failure reason; the chart replaces four booleans OR-ed into `disabled`.
  const action = useActivityAction()
  const { reset: resetAction } = action
  const notice = useBrc29NoticeDelivery(entry?.kind === 'spent' ? entry.txid : undefined)

  useEffect(() => subscribeUsdRate(setUsdPerBsv), [])
  useEffect(() => subscribeDisplayCurrency(setCurrency), [])
  useEffect(() => {
    const bump = () => setLifecycleRev((n) => n + 1)
    const unsubTx = subscribeTxStore(bump)
    const unsubOutbox = subscribePendingMinerOutbox(bump)
    return () => {
      unsubTx()
      unsubOutbox()
    }
  }, [])
  useEffect(() => {
    // Keep the previous object when nothing the screen reads changed: the fate
    // effect below keys on this row, and resolving a fate can itself write to
    // Activity — a fresh identity per notification made those chase each other.
    const refresh = () =>
      setEntry((prev) => {
        const next = getActivityById(entryId)
        return sameActivityRow(prev, next) ? prev : next
      })
    refresh()
    return subscribeAppActivity(refresh)
  }, [entryId])
  useEffect(() => {
    let cancelled = false
    // A stale failure belongs to the previous row; the chart ignores this while
    // a mutation is still running.
    resetAction()
    if (!isSpendAttempt(entry)) {
      setAttemptFate({ kind: 'notAttempt' })
      return () => {
        cancelled = true
      }
    }
    setAttemptFate({ kind: 'checking' })
    void resolveSpendAttemptFate(entry!, chain).then((fate) => {
      if (!cancelled) setAttemptFate(fate)
    })
    return () => {
      cancelled = true
    }
  }, [entry, chain, resetAction])

  if (!entry) {
    return <p className="connected-empty-line">Transaction not found</p>
  }

  if (entry.method === 'market-list' || entry.method === 'market-cancel') {
    return (
      <ListingActivityDetails entry={entry} chain={chain} />
    )
  }

  const receivedCoin = entry.method.endsWith('-receive') ? coinActivityChain(entry) : null
  if (receivedCoin) {
    return <CoinDepositDetails chain={receivedCoin} entry={entry} />
  }

  if (isEventActivity(entry)) {
    const isWallet = entry.origin === WALLET_ACTIVITY_ORIGIN
    return (
      <div
        className="nav-child-panel payment-details"
        data-aeon-scope="payment-details"
        data-aeon-state="event"
      >
        <div className="payment-details-hero">
          {isWallet && activityActionMark(entry) ? (
            <HistoryIconCluster entry={entry} stacked={false} />
          ) : (
            <div className="history-icon-wrap">
              <div className="history-icon">
                {isWallet ? (
                  <ReceiveIcon size={16} />
                ) : (
                  <AppAvatar
                    origin={entry.origin}
                    name={appDisplayName(entry.origin)}
                    size="sm"
                  />
                )}
              </div>
            </div>
          )}
          <div className="payment-details-copy">
            <div className="payment-details-title-row">
              <strong className="payment-details-title">
                {activityEntryTitle(entry)}
              </strong>
            </div>
            <p className="history-when">
              {new Date(entry.at).toLocaleString(undefined, {
                dateStyle: 'medium',
                timeStyle: 'short',
              })}
            </p>
          </div>
        </div>
        <div className="app-details-section">
          <dl className="wallet-details">
            <div className="wallet-detail">
              <span>Status</span>
              <span className="wallet-detail-value">
                {eventStatusLabel(entry.method)}
              </span>
            </div>
            {!isWallet ? (
              <div className="wallet-detail">
                <span>App</span>
                <span className="wallet-detail-value">
                  {appDisplayName(entry.origin)}
                </span>
              </div>
            ) : null}
          </dl>
        </div>
      </div>
    )
  }

  const spent = entry.kind === 'spent'
  const item = isItemActivity(entry)
  const token = isTokenActivity(entry)
  const minted =
    isMintTokenActivity(entry) || isMintCollectableActivity(entry)
  const pending = isPendingActivity(entry)
  const failed = isFailedActivity(entry)
  const failureReason = failed ? activityFailureLabel(entry) : null
  const inventoryProven = Boolean(
    entry.item?.outpoint && isItemProven(entry.item.outpoint),
  )
  const showPending = pending && (spent || !inventoryProven)
  const rec = entry.txid ? getTxByTxid(entry.txid) : null
  const outboxEntry = entry.txid ? getPendingMinerSubmit(entry.txid) : null
  const rowState = activityRowState({
    entry,
    live: null,
    chainProof: rec?.chainProof,
    arcStatus: rec?.arcStatus,
    txStatus: rec?.status,
    diagnostic: rec?.diagnostic,
    invalidationCause: rec?.invalidationCause,
    conflictTxid: rec?.conflictTxid,
    retrying: outboxEntry != null,
  })
  const settlementPhrase = classifyActivitySettlement({
    status: entry.status,
    hasTxid: Boolean(entry.txid?.trim()),
    chainProof: rec?.chainProof,
    arcStatus: rec?.arcStatus,
    txStatus: rec?.status,
    diagnostic: rec?.diagnostic,
    invalidationCause: rec?.invalidationCause,
    conflictTxid: rec?.conflictTxid,
    retrying: outboxEntry != null,
  })
  const isDoubleSpent = Boolean(
    rec?.conflictTxid ||
      (rec?.doubleSpentOutpoints?.length ?? 0) > 0 ||
      rec?.arcStatus === 'DOUBLE_SPEND_ATTEMPTED' ||
      rec?.diagnostic === 'ARC_DOUBLE_SPEND' ||
      rec?.invalidationCause === 'double-spend' ||
      rec?.invalidationCause === 'input-spent-elsewhere',
  )
  const doubleSpentOutpoints = rec?.doubleSpentOutpoints ?? []
  const statusDisplay =
    rowState === 'invalidated'
      ? isDoubleSpent
        ? 'Double-spent'
        : 'Invalidated'
      : rowState === 'orphaned'
        ? 'Orphaned'
        : rowState === 'retrying'
          ? 'Retrying broadcast'
          : failed
            ? 'Failed'
            : entry.txid
              ? formatSettlementLabel({
                  phrase: settlementPhrase,
                  confirmations: confirmationsFromHeights(rec?.minedHeight, null),
                })
              : showPending
                ? 'Sending…'
                : 'Confirmed'
  const invalidationReason =
    rowState === 'invalidated'
      ? plainInvalidationCause({
          cause: rec?.invalidationCause,
          diagnostic: rec?.diagnostic,
          detail: rec?.diagnosticDetail ?? failureReason,
        })
      : null
  const coinChain = coinActivityChain(entry)
  const conflictTxid = rec?.conflictTxid ?? null
  const conflictExplorer =
    conflictTxid && isExplorerTxid(conflictTxid) ? txExplorerUrl(conflictTxid, chain) : null
  const canRetryBroadcastNow = Boolean(
    entry.txid &&
      !coinChain &&
      !isDoubleSpent &&
      rowState !== 'invalidated' &&
      rowState !== 'settled' &&
      !failed &&
      (outboxEntry != null ||
        rowState === 'orphaned' ||
        (rowState === 'signed' && signedChequeAtomic(entry.txid) != null)),
  )
  const pendingLabel =
    inFlightSettlementLabel({
      status: entry.status,
      txid: entry.txid,
      chainProof: rec?.chainProof,
      arcStatus: rec?.arcStatus,
      txStatus: rec?.status,
      diagnostic: rec?.diagnostic,
      invalidationCause: rec?.invalidationCause,
      conflictTxid: rec?.conflictTxid,
      retrying: outboxEntry != null,
      minedHeight: rec?.minedHeight,
    }) ?? statusDisplay
  // Identity as the wallet knows it now, not as the row froze it on arrival.
  const shownItem = entry.item ? viewActivityItem(entry.item) : undefined
  const detailLabel = activityDetailLabel(entry)
  const isWallet = entry.origin === WALLET_ACTIVITY_ORIGIN
  const recipientLabel =
    isWallet && !item && !token ? activityRecipientLabel(entry) : null
  const itemOutpoint = itemLinkOutpoint(shownItem)
  const openItem = itemOutpoint
    ? () => {
        playWalletSound('soft')
        openCollectableDetails(itemOutpoint)
      }
    : null
  const viewed = shownItem ? { ...entry, item: shownItem } : entry
  const coinUsdLabel = token && currency === 'usd' ? coinActivityUsdLabel(viewed, coinPrices) : null
  const primary = coinUsdLabel
    ? coinUsdLabel
    : token
    ? activityTokenAmountDisplay(viewed)
    : item
    ? shownItem?.name || 'Collectable'
    : formatPrimaryFromSats(entry.sats, currency, usdPerBsv)
  const secondary = coinUsdLabel
    ? activityTokenAmountDisplay(viewed)
    : item
    ? token
      ? minted
        ? shownItem?.name
          ? `Minted · ${shownItem.name}`
          : 'Minted token'
        : spent
        ? shownItem?.name
          ? `Sent · ${shownItem.name}`
          : 'Sent token'
        : shownItem?.app || shownItem?.name || 'Token'
      : minted
      ? shownItem?.name
        ? `Minted · ${shownItem.name}`
        : 'Minted collectable'
      : shownItem?.app || '1Sat collectable'
    : formatSecondaryFromSats(entry.sats, currency, usdPerBsv)
  // The feed folds a purchase or sale into one record; the detail view opens one
  // of its entries, so it reads the money leg back from the same transaction.
  const recent = listActivityFeed(200)
  const record = activityRecordForEntry(entry, recent)
  const subject = record?.subject ?? entry
  const assets = record?.assets ?? []
  const viewedMembers = [subject, ...assets].map((row) =>
    row.item ? { ...row, item: viewActivityItem(row.item) } : row,
  )
  const batch = activityBatchOf(viewedMembers) ?? record?.batch ?? null
  const batchName = batch ? activityBatchName(batch) : null
  const moneyLeg = moneyLegForEntry(entry, recent)
  const breakdown = expandedActivityLegs(entry, recent)
  const showBreakdown = breakdown.length > 1
  const explorer = isExplorerTxid(entry.txid)
    ? coinChain ? coinTxExplorerUrl(coinChain, entry.txid) : txExplorerUrl(entry.txid!, chain)
    : null

  const retryAttempt = async () => {
    if (!entry || attemptFate.kind !== 'retry') return
    const outcome = await action.run('retry', async () => {
      const result = await retrySpendAttempt(entry, chain)
      // A pre-tx failure creates a fresh row; a signed attempt keeps this row
      // and rebroadcasts its original BEEF. Activity reflects either outcome.
      clearNavChild()
      if (result.kind === 'reopenPayment') openSendFlow(result.toAddress)
    })
    if (outcome.ok || outcome.error === null) return
    toastError('Retry failed', outcome.error)
    playWalletSound('error')
    // The failed retry may have changed spendability; classify again.
    setAttemptFate({ kind: 'checking' })
    setAttemptFate(await resolveSpendAttemptFate(entry, chain))
  }

  const releaseFunds = async () => {
    const outcome = await action.run('release', async () => {
      await releaseSpendAttemptFunds()
      toastSuccess(
        'Coins unlocked',
        'Coins held by sends that were never signed are spendable again.',
      )
    })
    if (!outcome.ok && outcome.error !== null) {
      toastError('Could not free funds', outcome.error)
    }
  }

  const clearAttempt = async () => {
    if (!entry) return
    const outcome = await action.run(
      'clear',
      async () => {
        const { removed } = await clearSpendAttempt(entry)
        if (removed) clearNavChild()
      },
      {
        confirm: entry.txid
          ? {
              title: 'Remove this send from Activity?',
              body: 'Its coins are already spent on chain, so this only deletes the history row — it does not undo the payment.',
              confirmLabel: 'Remove from Activity',
              danger: true,
            }
          : {
              title: 'Clear this failed send from Activity?',
              body: 'It never produced a signed transaction, so this only drops the row and releases local reservations.',
              confirmLabel: 'Clear from Activity',
              danger: true,
            },
      },
    )
    if (!outcome.ok && outcome.error !== null) {
      toastError('Clear failed', outcome.error)
    }
  }

  const retryBroadcastNow = async () => {
    const txid = entry.txid
    if (!txid) return
    const outcome = await action.run('retryBroadcast', async () => {
      const res = await retryPendingMinerSubmitNow(txid)
      if (res.kind === 'accepted') {
        toastSuccess(
          'Broadcast sent',
          'The signed transaction was accepted by the network.',
        )
      } else if (res.kind === 'queued') {
        toastSuccess(
          'Broadcast retried',
          res.lastError
            ? `Still waiting on miners (${res.lastError}). Automatic retry stays active.`
            : 'The signed transaction stays queued for automatic retry.',
        )
      } else if (res.kind === 'rejected') {
        toastError('Transaction invalidated', res.reason)
      } else {
        throw new Error(
          'The signed transaction body is no longer stored on this device.',
        )
      }
      if (isSpendAttempt(entry)) {
        setAttemptFate({ kind: 'checking' })
        setAttemptFate(await resolveSpendAttemptFate(entry, chain))
      }
    })
    if (!outcome.ok && outcome.error !== null) {
      toastError('Broadcast retry failed', outcome.error)
    }
  }

  const noticeTo = recipientLabel ?? 'The recipient'
  const notifyNow = async () => {
    const txid = entry.txid
    if (!txid) return
    const outcome = await action.run('notify', async () => {
      const runtime = getWalletRuntime()
      if (!runtime) throw new Error('Unlock the wallet to notify them.')
      if (!(await retryBrc29NoticeNow(runtime, txid))) {
        throw new Error("Their message box didn't take it. HandCash keeps trying.")
      }
    })
    if (outcome.ok) toastSuccess('Recipient notified', `${noticeTo} can now find the payment.`)
  }

  return (
    <div
      className="nav-child-panel payment-details"
      data-aeon-scope="payment-details"
    >
      <div className="payment-details-hero">
        <HistoryIconCluster
          entry={subject}
          assets={assets}
          batch={batch}
        />
        <div className="payment-details-copy">
          <div className="payment-details-title-row">
            <strong className="payment-details-title">
              {activityEntryTitle(
                batchName && subject.item
                  ? {
                      ...subject,
                      item: {
                        ...viewActivityItem(subject.item),
                        name: batchName,
                      },
                    }
                  : subject.item
                    ? { ...subject, item: viewActivityItem(subject.item) }
                    : subject,
              )}
            </strong>
            {explorer ? (
              <button
                type="button"
                className="payment-details-woc"
                onClick={() => openExplorer(explorer)}
              >
                {coinChain ? 'Open in explorer' : 'Open in WhatsOnChain'}
              </button>
            ) : null}
          </div>
          <p className="history-when">
            {rowState === 'invalidated' && invalidationReason
              ? `${isDoubleSpent ? 'Double-spent' : 'Invalidated'} · ${invalidationReason}`
              : rowState === 'orphaned'
                ? 'Orphaned · waiting for re-inclusion or rebroadcast'
                : rowState === 'retrying'
                  ? outboxEntry && outboxEntry.attempts > 0
                    ? `Retrying broadcast · attempt ${outboxEntry.attempts}`
                    : 'Retrying broadcast'
                  : showPending || (rowState !== 'settled' && !failed)
                    ? pendingLabel
                    : failed && failureReason
                      ? failureReason
                      : new Date(entry.at).toLocaleString(undefined, {
                          dateStyle: 'medium',
                          timeStyle: 'short',
                        })}
          </p>
        </div>
      </div>

      <div className="payment-details-amount">
        <strong>
          {batchName
            ? batchName
            : token || item
              ? primary
              : spent
                ? `−${primary}`
                : `+${primary}`}
        </strong>
        <span className="payment-details-secondary">{secondary}</span>
      </div>

      {showBreakdown ? (
        <ol className="payment-tx-breakdown" data-aeon-part="tx-legs">
          {breakdown.map((leg) => (
            <PaymentBreakdownRow
              key={activityEntryKey(leg)}
              entry={leg}
              currency={currency}
              usdPerBsv={usdPerBsv}
              coinPrices={coinPrices}
            />
          ))}
        </ol>
      ) : null}

      {item && shownItem?.imageUrl && !showBreakdown ? (
        openItem ? (
          <button
            type="button"
            className="payment-details-item-media collectable-media collectable-media-md payment-details-item-link"
            onClick={openItem}
            aria-label={`Open ${shownItem.name}`}
          >
            <DeferredImage
              src={shownItem.imageUrl}
              alt={shownItem.name}
              skeletonRadius={8}
              skeletonClassName="skeleton-qr"
              decoding="async"
            />
          </button>
        ) : (
          <div className="payment-details-item-media collectable-media collectable-media-md">
            <DeferredImage
              src={shownItem.imageUrl}
              alt={shownItem.name}
              skeletonRadius={8}
              skeletonClassName="skeleton-qr"
              decoding="async"
            />
          </div>
        )
      ) : null}

      <dl className="payment-details-meta">
        <dt>Status</dt>
        <dd data-aeon-part="tx-status" data-aeon-state={rowState}>
          {statusDisplay}
        </dd>
        {invalidationReason ? (
          <>
            <dt>Cause</dt>
            <dd>{invalidationReason}</dd>
          </>
        ) : null}
        {conflictTxid ? (
          <>
            <dt>Conflicting tx</dt>
            <dd className="mono">
              {conflictExplorer ? (
                <button
                  type="button"
                  className="payment-tx-id is-link"
                  onClick={() => openExplorer(conflictExplorer)}
                >
                  {conflictTxid}
                </button>
              ) : (
                conflictTxid
              )}
            </dd>
          </>
        ) : null}
        {doubleSpentOutpoints.length > 0 ? (
          <>
            <dt>Double-spent inputs</dt>
            <dd className="mono">
              {doubleSpentOutpoints.join(', ')}
            </dd>
          </>
        ) : null}
        <dt>Type</dt>
        <dd>{detailLabel}</dd>
        {coinChain ? (
          <>
            <dt>Network</dt>
            <dd>{COIN_INFO[coinChain].label}</dd>
          </>
        ) : null}
        {moneyLeg ? (
          <>
            <dt>{moneyLeg.kind === 'spent' ? 'Paid' : 'Proceeds'}</dt>
            <dd>{formatPrimaryFromSats(moneyLeg.sats, currency, usdPerBsv)}</dd>
          </>
        ) : null}
        {!isWallet && (
          <>
            <dt>App</dt>
            <dd>{appDisplayName(entry.origin)}</dd>
          </>
        )}
        {shownItem ? (
          <>
            <dt>Item</dt>
            <dd>
              {openItem ? (
                <button
                  type="button"
                  className="payment-details-item-name"
                  onClick={openItem}
                >
                  {shownItem.name}
                </button>
              ) : (
                shownItem.name
              )}
            </dd>
            {assets.length > 0 && !showBreakdown ? (
              <>
                <dt>{spent ? 'Also sent' : 'Also received'}</dt>
                <dd>
                  {assets
                    .map(
                      (sibling) =>
                        viewActivityItem(sibling.item!).name?.trim() ||
                        'Collectable',
                    )
                    .join(', ')}
                </dd>
              </>
            ) : null}
            <dt>Origin</dt>
            <dd className="mono">{shownItem.origin}</dd>
            {shownItem.outpoint ? (
              <>
                <dt>Outpoint</dt>
                <dd className="mono">{shownItem.outpoint}</dd>
              </>
            ) : null}
          </>
        ) : null}
        <dt>Method</dt>
        <dd className="mono">{entry.method}</dd>
        {recipientLabel ? (
          <>
            <dt>Recipient</dt>
            <dd>{recipientLabel}</dd>
          </>
        ) : null}
        {entry.note &&
        !(
          recipientLabel &&
          (entry.note.startsWith('Sent to ') || entry.note.startsWith('Sending to '))
        ) ? (
          <>
            <dt>Note</dt>
            <dd>{entry.note}</dd>
          </>
        ) : null}
        {entry.burn ? (
          <>
            <dt>Destroyed</dt>
            <dd>
              {entry.burn.asset === '1sat' && batch
                ? batch.count
                : entry.burn.destroyedAmount}{' '}
              {entry.burn.asset === '1sat' ? 'items' : shownItem?.name ?? 'token units'}
            </dd>
            {entry.burn.recoveredSatoshis != null ? (
              <>
                <dt>Recovered to Pay</dt>
                <dd>{entry.burn.recoveredSatoshis.toLocaleString()} sats</dd>
              </>
            ) : null}
            {entry.burn.feeSatoshis != null ? (
              <>
                <dt>Network fee</dt>
                <dd>{entry.burn.feeSatoshis.toLocaleString()} sats</dd>
              </>
            ) : null}
          </>
        ) : null}
        {entry.txid ? (
          <>
            <dt>Txid</dt>
            <dd className="mono">{entry.txid}</dd>
          </>
        ) : null}
      </dl>

      {canRetryBroadcastNow ? (
        <section
          className="payment-attempt-actions"
          aria-live="polite"
          data-aeon-part="broadcast-retry"
          data-aeon-state={rowState === 'orphaned' ? 'orphaned' : 'retrying'}
        >
          <strong>
            {rowState === 'orphaned'
              ? 'Transaction orphaned by block reorg'
              : 'Retrying broadcast'}
          </strong>
          <p>
            {rowState === 'orphaned'
              ? 'The block that originally confirmed this transaction was replaced by a heavier chain. You can rebroadcast the original signed transaction without creating a new spend.'
              : 'This transaction is signed and queued for automatic miner retry. Retrying submits the exact same transaction and never sends the money twice.'}
          </p>
          {outboxEntry ? (
            <p className="payment-attempt-meta-line" data-aeon-part="broadcast-retry-meta">
              {outboxEntry.attempts > 0
                ? `Attempts: ${outboxEntry.attempts}`
                : 'Queued for first retry'}
              {outboxEntry.nextAttemptAt > Date.now()
                ? ` · Next retry ${new Date(outboxEntry.nextAttemptAt).toLocaleTimeString(undefined, { timeStyle: 'short' })}`
                : ' · Due now'}
              {outboxEntry.lastError ? ` · ${outboxEntry.lastError}` : ''}
            </p>
          ) : null}
          {action.error && action.action === 'retryBroadcast' ? (
            <p className="form-error">{action.error}</p>
          ) : null}
          <div
            className="payment-attempt-buttons"
            data-aeon-part="broadcast-retry-actions"
            data-aeon-state={action.stateAttr}
          >
            <Button.Root
              variant="solid"
              className="btn btn-primary"
              disabled={action.busy}
              onClick={() => void retryBroadcastNow()}
            >
              <Button.Label>
                {action.running('retryBroadcast')
                  ? 'Retrying broadcast…'
                  : 'Retry broadcast now'}
              </Button.Label>
            </Button.Root>
          </div>
        </section>
      ) : null}
      {rowState === 'invalidated' &&
      (attemptFate.kind === 'notAttempt' || attemptFate.kind === 'confirmed') ? (
        <section
          className="payment-attempt-actions"
          aria-live="polite"
          data-aeon-part="tx-invalidated"
          data-aeon-state="invalidated"
        >
          <strong>{isDoubleSpent ? 'Double-spent — conflicting inputs flagged' : 'Transaction invalidated'}</strong>
          <p>{invalidationReason ?? 'This transaction was rejected by the network and will not confirm.'}</p>
          {conflictExplorer && conflictTxid ? (
            <div className="payment-attempt-buttons">
              <Button.Root
                variant="outline"
                className="btn btn-secondary"
                onClick={() => openExplorer(conflictExplorer)}
              >
                <Button.Label>Inspect conflicting transaction</Button.Label>
              </Button.Root>
            </div>
          ) : null}
        </section>
      ) : null}
      {attemptFate.kind !== 'notAttempt' &&
      attemptFate.kind !== 'confirmed' ? (
        <section
          className="payment-attempt-actions"
          aria-live="polite"
          data-aeon-part="spend-attempt"
          data-aeon-state={rowState === 'invalidated' ? 'invalidated' : spendAttemptState(attemptFate)}
        >
          <strong>
            {spendAttemptState(attemptFate) === SPEND_ATTEMPT_PEER_PUBLISHES
              ? 'Sent — the recipient publishes it'
              : rowState === 'invalidated'
                ? isDoubleSpent
                  ? 'Double-spent — conflicting inputs flagged'
                  : 'Transaction invalidated'
                : isFailedActivity(entry)
                  ? 'Failed send'
                  : 'Unconfirmed send'}
          </strong>
          <p>
            {attemptFate.kind === 'checking'
              ? 'Checking confirmation and whether the funds are still spendable…'
              : attemptFate.message}
          </p>
          {action.error && action.action !== 'notify' ? (
            <p className="form-error">{action.error}</p>
          ) : null}
          <div
            className="payment-attempt-buttons"
            data-aeon-part="spend-attempt-actions"
            data-aeon-state={action.stateAttr}
          >
            {attemptFate.kind === 'retry' ? (
              <Button.Root variant="solid"
                className="btn btn-primary"
                disabled={action.busy}
                onClick={() => void retryAttempt()}
              >
                <Button.Label>{action.running('retry')
                  ? attemptFate.action === 'rebroadcast'
                    ? 'Resubmitting…'
                    : 'Retrying…'
                  : attemptFate.action === 'reopenPayment'
                  ? 'Send again'
                  : attemptFate.action === 'rebroadcast'
                  ? 'Resubmit'
                  : 'Retry send'}</Button.Label>
              </Button.Root>
            ) : null}
            {((attemptFate.kind === 'retry' && attemptFate.mayClear) ||
              (attemptFate.kind === 'refuse' && attemptFate.mayClear)) && (
              <Button.Root variant="solid"
                className="btn btn-danger"
                disabled={action.busy}
                onClick={() => void clearAttempt()}
              >
                <Button.Label>{action.running('clear') ? 'Clearing…' : 'Clear from Activity'}</Button.Label>
              </Button.Root>
            )}
            {attemptFate.kind === 'refuse' &&
            !attemptFate.mayClear &&
            attemptFate.mayReleaseFunds ? (
              <Button.Root variant="outline"
                className="btn btn-secondary"
                disabled={action.busy}
                onClick={() => void releaseFunds()}
                title="Frees coins held by sends that were never signed. This transfer is not affected."
              >
                <Button.Label>{action.running('release')
                  ? 'Unlocking…'
                  : 'Unlock coins from unfinished sends'}</Button.Label>
              </Button.Root>
            ) : null}
          </div>
        </section>
      ) : null}
      {notice ? (
        <section
          className="payment-attempt-actions"
          aria-live="polite"
          data-aeon-part="payee-notice"
          data-aeon-state={notice.stalled ? 'stalled' : 'retrying'}
        >
          <strong>
            {notice.stalled
              ? `${noticeTo} still hasn't been notified`
              : `${noticeTo} hasn't been notified yet`}
          </strong>
          <p>
            The payment is sent, but their wallet finds it only once the notice
            reaches their message box. HandCash keeps retrying
            {notice.stalled ? ' every hour' : ''} and never sends the money twice.
          </p>
          {notice.lastTriedAt && notice.lastError ? (
            <p data-aeon-part="payee-notice-last">
              Last try{' '}
              {new Date(notice.lastTriedAt).toLocaleTimeString(undefined, {
                timeStyle: 'short',
              })}
              : {notice.lastError}
            </p>
          ) : null}
          {action.error && action.action === 'notify' ? (
            <p className="form-error">{action.error}</p>
          ) : null}
          <div
            className="payment-attempt-buttons"
            data-aeon-part="payee-notice-actions"
            data-aeon-state={action.stateAttr}
          >
            <Button.Root variant="outline"
              className="btn btn-secondary"
              disabled={action.busy}
              onClick={() => void notifyNow()}
            >
              <Button.Label>{action.running('notify') ? 'Notifying…' : 'Notify now'}</Button.Label>
            </Button.Root>
          </div>
        </section>
      ) : null}
      <AsyncActionPrompt action={action} />
    </div>
  )
}


function priceFromNote(note: string | undefined): number | null {
  const match = note?.match(/for\s+([\d,]+)\s+sats/i)
  if (!match) return null
  const n = Number(match[1].replace(/,/g, ''))
  return Number.isSafeInteger(n) && n > 0 ? n : null
}

function listingOutpointFor(entry: ActivityEntry): string | null {
  const fromItem = entry.item?.outpoint?.trim()
  if (fromItem) return fromItem.replace('.', '_')
  const txid = entry.txid?.trim().toLowerCase()
  if (txid && /^[0-9a-f]{64}$/.test(txid)) return `${txid}_0`
  return null
}

function ListingActivityDetails({
  entry,
  chain,
}: {
  entry: ActivityEntry
  chain: Chain
}) {
  const action = useActivityAction()
  const shown = entry.item ? viewActivityItem(entry.item) : undefined
  const outpoint = listingOutpointFor(entry)
  const auth = outpoint ? getMarketListingAuthorization({ outpoint }) : null
  const origin = shown?.origin || auth?.origin
  const held = origin
    ? getCachedCollectables().find(
        (c) =>
          c.origin.trim().toLowerCase().replace(/\.(\d+)$/, '_$1') ===
          origin.trim().toLowerCase().replace(/\.(\d+)$/, '_$1'),
      )
    : undefined
  const issuerAssets = useMemo(() => (held ? [held] : []), [held])
  const name =
    (shown?.name && shown.name !== 'Collectable' ? shown.name : undefined) ||
    held?.name ||
    shown?.name ||
    'Collectable'
  const imageUrl = shown?.imageUrl || held?.imageUrl
  const app = shown?.app || held?.app
  const priceSats = auth?.priceSats ?? priceFromNote(entry.note)
  const listed = entry.method === 'market-list' && auth?.state !== 'cancelled'
  const liveAuth = auth?.state === 'active' || auth?.state === 'reserved'
  const unpublished = liveAuth && auth?.publish?.kind === 'unpublished' ? auth.publish : null
  const explorer = isExplorerTxid(entry.txid) ? txExplorerUrl(entry.txid!, chain) : null
  const viewed = { ...entry, item: shown ? { ...shown, name } : { name, origin: origin || '', outpoint: outpoint || undefined, ...(imageUrl ? { imageUrl } : {}) } }
  const title = activityEntryTitle(viewed)

  const cancelListing = async () => {
    if (!outpoint) return
    const outcome = await action.run('cancelListing', async () => {
      await createCancelMarketListingAdvert({ outpoint })
      toastSuccess('Listing cancelled', name)
      playWalletSound('success')
    })
    if (!outcome.ok && outcome.error !== null) {
      toastError('Could not cancel listing', outcome.error)
      playWalletSound('error')
    }
  }

  const clearFailedListing = async () => {
    const outcome = await action.run(
      'clear',
      async () => {
        const { removed } = await clearSpendAttempt(entry)
        if (removed) clearNavChild()
      },
      {
        confirm: {
          title: 'Remove this failed listing from Activity?',
          body: `${name} is still in the wallet; only the broken listing record is dropped.`,
          confirmLabel: 'Clear from Activity',
          danger: true,
        },
      },
    )
    if (!outcome.ok && outcome.error !== null) {
      toastError('Clear failed', outcome.error)
    }
  }

  return (
    <div
      className="nav-child-panel payment-details"
      data-aeon-scope="payment-details"
      data-aeon-state="listing"
    >
      <div className="payment-details-hero">
        <div className="history-icon-wrap">
          <div className="history-icon">
            {imageUrl ? (
              <DeferredImage
                className="history-item-thumb"
                src={imageUrl}
                alt=""
                width={32}
                height={32}
                skeletonWidth={32}
                skeletonHeight={32}
                skeletonRadius={6}
                retainDecoded
                decoding="async"
              />
            ) : (
              <ReceiveIcon size={16} />
            )}
          </div>
          <HistoryActionBadge entry={entry} />
          <HistoryAppBadge entry={entry} />
        </div>
        <div className="payment-details-copy">
          <div className="payment-details-title-row">
            <strong className="payment-details-title">{title}</strong>
            {explorer ? (
              <button
                type="button"
                className="payment-details-woc"
                onClick={() => openExplorer(explorer)}
              >
                Open in WhatsOnChain
              </button>
            ) : null}
          </div>
          <p className="history-when">
            {new Date(entry.at).toLocaleString(undefined, {
              dateStyle: 'medium',
              timeStyle: 'short',
            })}
          </p>
        </div>
      </div>

      {imageUrl ? (
        <div className="payment-details-item-media collectable-media collectable-media-md">
          <DeferredImage
            src={imageUrl}
            alt={name}
            skeletonRadius={8}
            skeletonClassName="skeleton-qr"
            decoding="async"
          />
        </div>
      ) : null}

      <div className="payment-details-amount">
        <strong>{name}</strong>
        <AssetIssuers assets={issuerAssets} />
        <span className="payment-details-secondary">
          {priceSats != null
            ? `Listed for ${priceSats.toLocaleString()} sats`
            : app || 'On-chain market offer'}
        </span>
      </div>

      <dl className="payment-details-meta">
        <dt>Status</dt>
        <dd>
          {entry.status === 'failed'
            ? 'Failed'
            : listed
              ? 'Listed'
              : eventStatusLabel(entry.method)}
        </dd>
        {entry.status === 'failed' && entry.failureReason ? (
          <>
            <dt>Error</dt>
            <dd>{entry.failureReason}</dd>
          </>
        ) : null}
        {priceSats != null ? (
          <>
            <dt>Price</dt>
            <dd>{priceSats.toLocaleString()} sats</dd>
          </>
        ) : null}
        {app ? (
          <>
            <dt>Collection</dt>
            <dd>{app}</dd>
          </>
        ) : null}
        {origin ? (
          <>
            <dt>Origin</dt>
            <dd className="mono">{origin}</dd>
          </>
        ) : null}
        {outpoint ? (
          <>
            <dt>Listing</dt>
            <dd className="mono">{outpoint.replace('_', '.')}</dd>
          </>
        ) : null}
        {entry.txid ? (
          <>
            <dt>Txid</dt>
            <dd className="mono">{entry.txid}</dd>
          </>
        ) : null}
      </dl>

      {listed && outpoint && entry.status !== 'failed' ? (
        <section className="payment-attempt-actions">
          {unpublished ? (
            <p>
              Not published: {unpublished.reason}. The listing is signed on chain but the
              market has not indexed it. Publish it again from the market, or cancel it to
              return the item.
            </p>
          ) : null}
          {action.error ? <p className="form-error">{action.error}</p> : null}
          <div
            className="payment-attempt-buttons"
            data-aeon-part="spend-attempt-actions"
            data-aeon-state={action.stateAttr}
          >
            <Button.Root variant="solid"
              className="btn btn-danger"
              disabled={action.busy}
              onClick={() => void cancelListing()}
            >
              <Button.Label>{action.running('cancelListing') ? 'Cancelling…' : 'Cancel listing'}</Button.Label>
            </Button.Root>
          </div>
        </section>
      ) : null}
      {isFailedMarketListingActivity(entry) ? (
        <section className="payment-attempt-actions">
          <strong>Listing failed</strong>
          <p>
            {entry.failureReason
              ? `The market refused this listing: ${entry.failureReason}.`
              : 'The market could not verify this listing.'}{' '}
            Your asset is still in the wallet; dismiss this row to try listing again.
          </p>
          {action.error ? <p className="form-error">{action.error}</p> : null}
          <div
            className="payment-attempt-buttons"
            data-aeon-part="spend-attempt-actions"
            data-aeon-state={action.stateAttr}
          >
            {liveAuth && outpoint ? (
              <Button.Root variant="outline"
                className="btn btn-secondary"
                disabled={action.busy}
                onClick={() => void cancelListing()}
              >
                <Button.Label>{action.running('cancelListing') ? 'Cancelling…' : 'Cancel listing'}</Button.Label>
              </Button.Root>
            ) : null}
            <Button.Root variant="solid"
              className="btn btn-danger"
              disabled={action.busy}
              onClick={() => void clearFailedListing()}
            >
              <Button.Label>{action.running('clear') ? 'Clearing…' : 'Clear from Activity'}</Button.Label>
            </Button.Root>
          </div>
        </section>
      ) : null}
      <AsyncActionPrompt action={action} />
    </div>
  )
}
