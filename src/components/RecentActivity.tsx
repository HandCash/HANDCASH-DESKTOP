import { getActiveWallet } from '../wallet/session'
import { subscribeFiatCurrency } from '../wallet/fiatCurrency'
import {
  activityFeedCache,
  composeActivityFeed,
  openWalletCacheKey,
  type ActivityFeedKey,
  type ActivityFeedSnapshot,
} from '../wallet/walletCaches'
import { useActivityAction } from '../hooks/useAsyncAction'
import { useBrc29NoticeDelivery } from '../hooks/useBrc29NoticeDelivery'
import { AsyncActionPrompt } from './AsyncActionPrompt'

import {
  memo,
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type ComponentProps,
  type ReactNode,
  type RefObject,
} from "react";
import { PaymentFiltersPanel } from "./PaymentFiltersPanel";
import { TitlebarActions } from "./WalletNavChrome";
import { TopBarPopover } from "./TopBarPopover";
import {
  ActivityIcon,
  AppsIcon,
  CancelListingIcon,
  CollectablesIcon,
  InventoryIcon,
  FilterIcon,
  FriendsIcon,
  ListingIcon,
  MintIcon,
  PurchaseIcon,
  ReceiveIcon,
  SendIcon,
  SoldIcon,
  FireIcon,
  RefreshIcon,
  WarningIcon,
} from "./icons";
import { DeferredImage } from "./DeferredImage";
import { useReportFeedScroll } from "./uiFeed/useScrollIdle";
import { listWindowPadAttrs } from "@aeon-ui/core";
import { useWindowedRange } from "@aeon-ui/react";
import { CollectableVerifyMark } from "./CollectableVerifyMark";
import { LoadingSpinner } from "./LoadingSpinner";
import {
  activityEntryKey,
  activityEntryContinues,
  activityEntryTitle,
  activityTokenAmountDisplay,
  activityNetworkLabel,
  coinActivityChain,
  coinPaymentChain,
  archiveOversizedBulkSendDebris,
  getActivityWriteGeneration,
  isEventActivity,
  isItemActivity,
  isBurnActivity,
  isTokenActivity,
  isPendingActivity,
  isFailedActivity,
  activityFailureLabel,
  countFailedActivity,
  isUtxoHealActivity,
  subscribeAppActivity,
  watchActivityExpiry,
  WALLET_ACTIVITY_ORIGIN,
  type ActivityEntry,
  type ActivitySwap,
} from "../wallet/appActivity";
import { getTxByTxid, subscribeTxStore } from "../wallet/txStore";
import {
  getPendingMinerSubmit,
  subscribePendingMinerOutbox,
} from "../wallet/pendingMinerOutbox";
import { plainInvalidationCause } from "../wallet/settlementCopy";
import {
  clearAllFailedSpends,
  countClearableFailedSpends,
  countRebroadcastableFailedSpends,
  countUnresolvedPeerTransfers,
  isCounterpartySettlePending,
  publishUnresolvedPeerTransfers,
  rebroadcastAllFailedSpends,
} from "../wallet/spendAttempt";
import { toastError, toastSuccess } from "../wallet/toast";
import {
  markActivitySeen,
  noteActivityAnnounced,
  shouldAnnounceActivity,
} from "../wallet/activitySeen";
import { viewActivityItem } from "../wallet/activityItemView";
import {
  activityActionMark,
  canonicalActivityMethod,
  type ActivityActionMark,
} from "../wallet/activityActionMark";
import {
  activityBatchName,
  ACTIVITY_COMPOSE_WINDOW,
  previewActivityRecords,
  type ActivityBatch,
  type ActivityRecord,
} from "../wallet/activityRecords";
import { subscribeCollectables } from "../wallet/collectables";
import { isItemProven } from "../wallet/provenCache";
import {
  getVerificationProgress,
  isOutpointVerifying,
  subscribeVerificationProgress,
} from "../wallet/verificationProgress";
import { bsvLogoForClassic } from "../assets/brand/bsvLogos";
import {
  getBsvLogoClassic,
  subscribeBsvLogoClassic,
} from "../wallet/bsvLogoPreference";
import {
  DEFAULT_PAYMENT_FILTERS,
  filterPaymentActivity,
  type PaymentFilters,
  type PaymentOriginOption,
} from "../wallet/paymentFilters";
import {
  formatPrimaryFromSats,
  formatUsd,
  getCachedUsdPerBsv,
  subscribeUsdRate,
} from "../wallet/fx";
import { refreshMarketBoard } from "../wallet/bsvMarket";
import { coinActivityUsdLabel, coinUsd } from "../wallet/heldValue";
import { useCoinPrices } from "../features/heldCoins";
import { useAcceptedCoins } from "../features/acceptedCoins";
import { isChainShown } from "../wallet/acceptedCoins";
import { COIN_CHAINS, COIN_INFO, formatCoinShort, type CoinChain } from "../wallet/coins/coinChains";
import {
  getDisplayCurrency,
  subscribeDisplayCurrency,
  type DisplayCurrency,
} from "../wallet/displayCurrency";
import {
  listAccountLiveActions,
  subscribeLiveActions,
  type LiveAction,
} from "../wallet/actionLifecycle";
import {
  activityRowState,
  activityRowStateLabel,
  liveActionForEntry,
  LIVE_ROW_PREFIX,
  mergeLiveActions,
} from "../features/activity/activityRowState";
import {
  openPaymentDetails,
  setNavSection,
} from "../wallet/navStore";
import { subscribeConnectedApps } from "../wallet/permissions";
import { playWalletSound } from "../wallet/soundService";
import type { Chain } from "../wallet/vault";
import {
  phraseImportBelongsToWallet,
  peekPhraseItemMigrateCursor,
  subscribePhraseItemMigrateCursor,
} from "../wallet/phraseSweep";
import { walletJobIds } from "../wallet/walletJobs";
import {
  PendingPhraseImportRow,
  useWalletJobs,
  WalletJobRow,
} from "./activity/ActivityJobRows";
import { SigninApprovalRowItem, useSigninApprovals } from "./activity/SigninApprovalRows";
import { batchCountLabel } from "./activity/batchCountLabel";

import { EmptyState } from "./EmptyState";
import { AppAvatar } from "./AppAvatar";
import { ProfileAvatar, useCurrentAccountProfile } from "./ProfileAvatar";
import { usePeerIdentity, type PeerIdentityView } from "../hooks/usePeerIdentity";
import type { AccountProfile } from "../wallet/publicIdentities";
import { getWalletRuntime } from "../wallet/walletRuntime";
import { appDisplayName } from "../wallet/appIdentity";
import { useCoinDepositByTxid } from "../features/coinDeposits";
import { describeDeposit, depositWaiting as isDepositWaiting } from "../wallet/coins/depositPhase";
import { CoinDepositBadge } from "./CoinDepositProgress";
import { TickerCoinMark } from "./TickerCoinSelector";
import { SwapActivityRow } from "./activity/SwapActivityRow";
import { useSwapViews } from "../features/swap";
import { foldSwapActivity } from "../wallet/swap/swapActivity";

/** Rows summarise; exact amounts live in the payment details. */
const ROW_FIGURES = { significant: 4 } as const;

function currentActivityFeed(key: ActivityFeedKey): ActivityFeedSnapshot | undefined {
  const cached = activityFeedCache.peek(key).data;
  return cached && cached.generation === getActivityWriteGeneration() ? cached : undefined;
}

/** First paint reads the cache, or composes the feed itself so the list never flashes empty. */
function readActivityFeed(limit: number): ActivityFeedSnapshot {
  return currentActivityFeed({ wallet: openWalletCacheKey(), limit }) ?? composeActivityFeed(limit);
}

function sameRows<T>(a: readonly T[], b: readonly T[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false;
  return true;
}

/**
 * The previous array while its members are unchanged. The feed composes
 * thousands of import legs; a fresh array of the same rows re-ran that
 * composition on every live-action phase.
 */
function useStableRows<A extends readonly unknown[]>(rows: A): A {
  const ref = useRef(rows);
  if (!sameRows(ref.current, rows)) ref.current = rows;
  return ref.current;
}

/** A batch tooltip names this many members, then counts the rest. */
const BATCH_TITLE_NAMES = 12;

function formatWhen(at: number): string {
  const diff = Math.max(0, Date.now() - at);
  const minutes = Math.floor(diff / 60_000);
  if (minutes < 1) return "Just now";
  if (minutes === 1) return "1 minute ago";
  if (minutes < 60) return `${minutes} minutes ago`;

  const hours = Math.floor(minutes / 60);
  if (hours === 1) return "1 hour ago";
  if (hours < 24) return `${hours} hours ago`;

  const days = Math.floor(hours / 24);
  if (days === 1) return "1 day ago";
  if (days < 30) return `${days} days ago`;

  const months = Math.floor(days / 30);
  if (months === 1) return "1 month ago";
  if (months < 12) return `${months} months ago`;

  const years = Math.floor(days / 365);
  if (years === 1) return "1 year ago";
  return `${years} years ago`;
}

/** Age labels move by the minute; one shared clock re-checks them all. */
const WHEN_TICK_MS = 10_000;
const whenListeners = new Set<() => void>();
let whenTimer: ReturnType<typeof setInterval> | undefined;

function subscribeWhenClock(listener: () => void): () => void {
  whenListeners.add(listener);
  whenTimer ??= setInterval(() => {
    for (const l of whenListeners) l();
  }, WHEN_TICK_MS);
  return () => {
    whenListeners.delete(listener);
    if (whenListeners.size > 0 || whenTimer === undefined) return;
    clearInterval(whenTimer);
    whenTimer = undefined;
  };
}

/** "N minutes ago" for `at`; re-renders its caller only when the text changes. */
function useWhenLabel(at: number): string {
  const getSnapshot = () => formatWhen(at);
  return useSyncExternalStore(subscribeWhenClock, getSnapshot, getSnapshot);
}

function WhenLabel({ at }: { at: number }) {
  return <>{useWhenLabel(at)}</>;
}

function TimedSwapActivityRow({
  whenAt,
  ...row
}: Omit<ComponentProps<typeof SwapActivityRow>, "when"> & { whenAt: number }) {
  return <SwapActivityRow {...row} when={useWhenLabel(whenAt)} />;
}

/**
 * One glyph per action. The `Record` is exhaustive by type, so a new action mark
 * cannot ship reusing another action's icon by omission.
 */
function actionGlyphs(
  icon: number
): Record<ActivityActionMark, { label: string; glyph: ReactNode }> {
  return {
    failed: { label: "Failed", glyph: <WarningIcon size={icon} /> },
    list: { label: "Listing", glyph: <ListingIcon size={icon - 1} /> },
    cancel: {
      label: "Cancel listing",
      glyph: <CancelListingIcon size={icon} />,
    },
    sale: { label: "Sold", glyph: <SoldIcon size={icon + 1} /> },
    purchase: { label: "Purchase", glyph: <PurchaseIcon size={icon} /> },
    burn: { label: "Burn", glyph: <FireIcon size={icon - 1} /> },
    mint: { label: "Mint", glyph: <MintIcon size={icon - 1} /> },
    send: { label: "Send", glyph: <SendIcon size={icon * 0.75} /> },
    receive: { label: "Receive", glyph: <ReceiveIcon size={icon} /> },
  };
}

const OVERLAY_GLYPHS = actionGlyphs(9);
const TIMELINE_GLYPHS = actionGlyphs(15);

/** Subscript action mark shared by the Activity list, detail hero, and item history. */
export function HistoryActionMarkBadge({
  mark,
  label,
  inline = false,
  size = "overlay",
}: {
  mark: ActivityActionMark;
  label?: string;
  /** Timeline / legend — a mark of its own, not a subscript of another mark. */
  inline?: boolean;
  size?: "overlay" | "timeline";
}) {
  const { label: fallback, glyph } = (
    size === "timeline" ? TIMELINE_GLYPHS : OVERLAY_GLYPHS
  )[mark];
  const text = label ?? fallback;
  return (
    <span
      className={`history-action-badge is-${mark}${
        inline ? " history-action-badge--inline" : ""
      }${size === "timeline" ? " history-action-badge--timeline" : ""}`}
      aria-label={text}
      title={text}
    >
      {glyph}
    </span>
  );
}

export function HistoryActionBadge({ entry }: { entry: ActivityEntry }) {
  const mark = activityActionMark(entry);
  if (!mark) return null;
  return (
    <HistoryActionMarkBadge mark={mark} label={OVERLAY_GLYPHS[mark].label} />
  );
}

/** Subject thumb, batch stack, and the four corner marks — shared with the detail hero. */
export function HistoryIconCluster({
  entry,
  assets = [],
  batch = null,
  verifying = false,
  stacked = true,
}: {
  entry: ActivityEntry;
  assets?: readonly ActivityEntry[];
  batch?: ActivityBatch | null;
  verifying?: boolean;
  /** Parent batch only — line items are one subject, never a pile. */
  stacked?: boolean;
}) {
  const [classicBsvLogo, setClassicBsvLogo] = useState(() =>
    getBsvLogoClassic()
  );
  useEffect(() => subscribeBsvLogoClassic(setClassicBsvLogo), []);
  const spent = entry.kind === "spent";
  const event = isEventActivity(entry);
  const item = isItemActivity(entry);
  const burned = isBurnActivity(entry);
  const pending = isPendingActivity(entry);
  const inventoryProven = Boolean(
    entry.item?.outpoint && isItemProven(entry.item.outpoint)
  );
  const indexInstall =
    event &&
    pending &&
    (entry.method === "index-install" || entry.method === "index-sync");
  const showPending = pending && (spent || !inventoryProven || indexInstall);
  const listing = entry.method === "market-list";
  const cancelling = entry.method === "market-cancel";
  const shown = entry.item ? viewActivityItem(entry.item) : undefined;
  const showVerify = Boolean(
    !spent && !event && !inventoryProven && (showPending || (item && verifying))
  );
  const showSending = Boolean(
    (spent && !event && showPending) ||
      (burned && pending) ||
      ((listing || cancelling) && pending) ||
      indexInstall
  );
  const sendingLabel = burned
    ? "Burning"
    : listing
    ? "Listing"
    : cancelling
    ? "Cancelling"
    : "Sending";

  const showStack = Boolean(
    stacked && batch && batch.count > 1 && assets.length > 0
  );
  const batchLabel = showStack ? batchCountLabel(batch!.count) : "";

  return (
    <div className="history-icon-wrap">
      {showStack ? (
        <span className="history-icon-stack" aria-hidden>
          {assets.slice(0, 2).map((asset, index) => {
            const face = asset.item ? viewActivityItem(asset.item) : null;
            if (!face?.imageUrl) return null;
            return (
              <span
                key={activityEntryKey(asset)}
                className="history-icon-stack-face"
                style={{ zIndex: 1 + index }}
              >
                <DeferredImage
                  className="history-item-thumb"
                  src={face.imageUrl}
                  alt=""
                  width={28}
                  height={28}
                  skeletonWidth={28}
                  skeletonHeight={28}
                  skeletonRadius={6}
                  retainDecoded
                  decoding="async"
                />
              </span>
            );
          })}
        </span>
      ) : null}
      <div className="history-icon">
        {event && !(shown && shown.imageUrl) ? (
          <span className="history-item-thumb-icon" aria-hidden>
            {eventIcon(entry)}
          </span>
        ) : (item || listing || cancelling) && shown?.imageUrl ? (
          <DeferredImage
            className="history-item-thumb"
            src={shown.imageUrl}
            alt=""
            width={28}
            height={28}
            skeletonWidth={28}
            skeletonHeight={28}
            skeletonRadius={6}
            retainDecoded
            decoding="async"
            fallback={
              <span className="history-item-thumb-icon">
                {shown?.backedBy ? (
                  <TickerCoinMark coin={shown.backedBy} size={18} />
                ) : isTokenActivity(entry) ? (
                  <InventoryIcon size={18} />
                ) : (
                  <CollectablesIcon size={18} />
                )}
              </span>
            }
          />
        ) : item || listing || cancelling ? (
          <span className="history-item-thumb-icon">
            {shown?.backedBy ? (
              <TickerCoinMark coin={shown.backedBy} size={18} />
            ) : isTokenActivity(entry) ? (
              <InventoryIcon size={18} />
            ) : (
              <CollectablesIcon size={18} />
            )}
          </span>
        ) : (
          <img
            className="history-asset-logo"
            src={bsvLogoForClassic(classicBsvLogo)}
            alt=""
            width={32}
            height={32}
          />
        )}
      </div>
      <CollectableVerifyMark
        verifying={!showSending && showVerify}
        outpoint={entry.item?.outpoint}
      />
      {showSending ? (
        <span
          className="history-pending-mark"
          aria-live="polite"
          aria-label={sendingLabel}
          title={sendingLabel}
        >
          <LoadingSpinner size="sm" />
        </span>
      ) : null}
      {showStack ? (
        <span
          className="history-batch-count"
          data-aeon-part="batch-count"
          data-aeon-state={batchLabel.length > 3 ? "long" : "short"}
          aria-label={`${batch!.count} collectables`}
          title={`${batch!.count.toLocaleString()} collectables`}
        >
          {batchLabel}
        </span>
      ) : null}
      <HistoryAppBadge entry={entry} />
      <HistoryActionBadge entry={entry} />
    </div>
  );
}

/** The row's subtitle led by the network it was broadcast on, when the row needs one. */
function withNetwork(network: string | null, detail: string | null): string | null {
  return network && detail ? `${network} · ${detail}` : network ?? detail;
}

const NO_COIN_PRICES: Record<CoinChain, number | null> = { ltc: null, bch: null, btc: null, doge: null };

/** What a swap brings in, priced the way the feed prices a BSV or coin row. */
function swapAmountLabel(
  swap: ActivitySwap,
  currency: DisplayCurrency,
  usdPerBsv: number | null,
  coinPrices: Record<CoinChain, number | null>
): string {
  const units = BigInt(swap.receive);
  if (swap.to === "bsv") return formatPrimaryFromSats(Number(units), currency, usdPerBsv, ROW_FIGURES);
  if (swap.to === "arc-usd") {
    const usd = Number(units) / 1e6;
    return currency === "usd" ? formatUsd(usd) : `${usd.toLocaleString("en-US", { maximumFractionDigits: 6 })} USDC`;
  }
  const usd = currency === "usd" ? coinUsd(swap.to, units, coinPrices[swap.to] ?? null) : null;
  return usd == null ? `${formatCoinShort(swap.to, units)} ${COIN_INFO[swap.to].ticker}` : formatUsd(usd);
}

function HistoryRow({
  entry,
  rowKey,
  currency,
  usdPerBsv,
  coinPrices = NO_COIN_PRICES,
  showWhen,
  newest = false,
  verifying = false,
  live = null,
  amountEntry = null,
  assets = [],
  batch = null,
}: {
  entry: ActivityEntry;
  /** Feed identity that survives Sending… → Sent / Receiving… → Received. */
  rowKey?: string;
  /** The action still running for this row, joined by pendingId or txid. */
  live?: LiveAction | null;
  currency: DisplayCurrency;
  usdPerBsv: number | null;
  /** Prices native coin rows the way `usdPerBsv` prices BSV rows. */
  coinPrices?: Record<CoinChain, number | null>;
  showWhen: boolean;
  newest?: boolean;
  verifying?: boolean;
  /** Money leg of the same transaction — a purchase price, sale proceeds. */
  amountEntry?: ActivityEntry | null;
  /** Further distinct assets moved by the same transaction. */
  assets?: readonly ActivityEntry[];
  /** Set when the transaction moved several collectables at once. */
  batch?: ActivityBatch | null;
  /**
   * Feed repaint generation. The row reads item, app and tx caches during
   * render, so a cache move must reach it past `memo` without new row props.
   */
  paint?: number;
}) {
  const spent = entry.kind === "spent";
  const event = isEventActivity(entry);
  const item = isItemActivity(entry);
  const token = isTokenActivity(entry);
  const pending = isPendingActivity(entry);
  const failed = isFailedActivity(entry);
  const failureReason = failed ? activityFailureLabel(entry) : null;
  const notice = useBrc29NoticeDelivery(spent && !failed ? entry.txid : undefined);
  const noticeState: "stalled" | "retrying" | null = notice
    ? notice.stalled
      ? "stalled"
      : "retrying"
    : null;
  const inventoryProven = Boolean(
    entry.item?.outpoint && isItemProven(entry.item.outpoint)
  );
  const indexInstall =
    event &&
    pending &&
    (entry.method === "index-install" || entry.method === "index-sync");
  const utxoHeal = isUtxoHealActivity(entry);
  const utxoHealDone = utxoHeal && !failed && entry.sats > 0;
  const showPending = pending && (spent || !inventoryProven || indexInstall);
  const receivedCoin = entry.method.endsWith("-receive") ? coinPaymentChain(entry) : null;
  const deposit = useCoinDepositByTxid(receivedCoin, receivedCoin ? entry.txid : undefined);
  const depositWaiting = deposit ? isDepositWaiting(deposit.phase) : false;
  // Identity as the wallet knows it now, not as the row froze it on arrival.
  const shown = entry.item ? viewActivityItem(entry.item) : undefined;
  const named = shown ? { ...entry, item: shown } : entry;
  // A batch is named by what it is, not by whichever member sorted first. The
  // verb still comes from the subject, so "Sent"/"Burned"/"Sold" stay correct.
  const batchName = batch ? activityBatchName(batch) : null;
  const title = activityEntryTitle(
    batchName && named.item
      ? { ...named, item: { ...named.item, name: batchName } }
      : named
  );
  // Members by name, for the row the feed deliberately does not spell out.
  // Bounded: an import batch has thousands of members and this runs per paint.
  const batchNames = batchName
    ? batchTitleNames([entry, ...assets])
    : null;
  // A pending spend the wallet cannot price yet has no transaction built. The
  // state slot says which phase it is in; the amount slot only admits it does
  // not know yet, rather than falling through to the no-rate dash.
  const approving = spent && showPending && entry.sats <= 0;
  const amountLabel = utxoHealDone
    ? formatPrimaryFromSats(entry.sats, currency, usdPerBsv, ROW_FIGURES)
    : event
    ? eventAmountLabel(entry)
    : token
    ? (currency === "usd" ? coinActivityUsdLabel(named, coinPrices) : null) ??
      activityTokenAmountDisplay(named)
    : item
    ? batchName || shown?.name || "Collectable"
    : approving
    ? "…"
    : showPending && entry.sats <= 0
    ? "…"
    : formatPrimaryFromSats(entry.sats, currency, usdPerBsv, ROW_FIGURES);
  // A composed record prices itself from the money leg of the same transaction:
  // an item row alone would read "Item" where the user expects what it cost.
  const moneyLabel = amountEntry
    ? formatPrimaryFromSats(amountEntry.sats, currency, usdPerBsv, ROW_FIGURES)
    : null;
  const signed = moneyLabel
    ? currency === "usd" && usdPerBsv == null
      ? "—"
      : `${amountEntry!.kind === "spent" ? "−" : "+"}${moneyLabel}`
    : utxoHealDone
    ? `+${amountLabel}`
    : event
    ? amountLabel
    : token
    ? amountLabel
    : item
    ? "Item"
    : approving
    ? amountLabel
    : currency === "usd" && usdPerBsv == null
    ? "—"
    : spent
    ? `−${amountLabel}`
    : `+${amountLabel}`;
  const network = activityNetworkLabel(entry);
  const subtitle = withNetwork(
    network,
    failed && failureReason
      ? failureReason
      : noticeState === "stalled"
      ? "Recipient not notified — needs attention"
      : noticeState === "retrying"
      ? "Notifying recipient…"
      : deposit
      ? describeDeposit(receivedCoin!, deposit.phase).status
      : event
      ? entry.origin !== WALLET_ACTIVITY_ORIGIN
        ? entry.origin
        : null
      : item && shown?.app
      ? shown.app
      : null
  );

  const entryKey = rowKey ?? activityEntryKey(entry);
  const rec = entry.txid ? getTxByTxid(entry.txid) : null;
  const outboxEntry = entry.txid ? getPendingMinerSubmit(entry.txid) : null;
  // One token: the live phase while the action runs, the settlement after.
  const rowState = activityRowState({
    entry,
    live,
    chainProof: rec?.chainProof,
    arcStatus: rec?.arcStatus,
    txStatus: rec?.status,
    diagnostic: rec?.diagnostic,
    invalidationCause: rec?.invalidationCause,
    conflictTxid: rec?.conflictTxid,
    retrying: outboxEntry != null,
  });
  const stateLabel = activityRowStateLabel(rowState, {
    minedHeight: rec?.minedHeight,
    retryAttempts: outboxEntry?.attempts,
  });
  const invalidated = rowState === "invalidated";
  const orphaned = rowState === "orphaned";
  const retryingBroadcast = rowState === "retrying";
  const rowFailed = failed || invalidated;
  const invalidationSubtitle = invalidated
    ? plainInvalidationCause({
        cause: rec?.invalidationCause,
        diagnostic: rec?.diagnostic,
        detail: rec?.diagnosticDetail ?? failureReason,
      })
    : null;
  const effectiveSubtitle =
    subtitle ??
    withNetwork(
      network,
      invalidationSubtitle ??
        (orphaned
          ? "Orphaned by block reorg"
          : retryingBroadcast && outboxEntry?.lastError
            ? outboxEntry.lastError
            : null)
    );
  const liveRow = entry.id.startsWith(LIVE_ROW_PREFIX);

  return (
    <li
      data-activity-key={entryKey}
      data-activity-newest={newest ? "" : undefined}
      data-activity-pending={showPending || depositWaiting || retryingBroadcast || orphaned ? "" : undefined}
      data-activity-failed={rowFailed ? "" : undefined}
      data-aeon-scope="activity-row"
      data-aeon-state={rowState}
    >
      <button
        type="button"
        className={`history-row history-row-btn${rowFailed ? " is-failed" : ""}`}
        onClick={() => {
          if (liveRow) return;
          if (utxoHeal) return;
          playWalletSound("soft");
          openPaymentDetails(entry.id);
        }}
      >
        <HistoryIconCluster
          entry={entry}
          assets={assets}
          batch={batch}
          verifying={verifying}
        />
        <div className="history-body history-progress-body">
          <strong className="history-title" title={batchNames ?? undefined}>
            {title}
          </strong>
          {effectiveSubtitle ? (
            <span
              className="history-when"
              title={effectiveSubtitle}
              data-aeon-part={noticeState ? "payee-notice" : undefined}
              data-aeon-state={noticeState ?? undefined}
            >
              {effectiveSubtitle}
            </span>
          ) : null}
        </div>
        <div className="history-amount-block">
          <span
            className={
              utxoHealDone || moneyLabel
                ? "history-amount"
                : event || item || rowFailed || approving
                ? "history-amount history-amount-item"
                : "history-amount"
            }
            title={amountLabel}
          >
            {invalidated ? "Invalidated" : failed ? "Failed" : signed}
          </span>
          {deposit && depositWaiting ? (
            <span className="history-when" data-aeon-part="row-state">
              <CoinDepositBadge chain={receivedCoin!} phase={deposit.phase} />
            </span>
          ) : showWhen || (rowState !== "settled" && stateLabel) ? (
            <span className="history-when" data-aeon-part="row-state">
              {rowState !== "settled" && stateLabel ? stateLabel : <WhenLabel at={entry.at} />}
            </span>
          ) : null}
        </div>
      </button>
    </li>
  );
}

function batchTitleNames(members: readonly ActivityEntry[]): string {
  const names: string[] = [];
  let named = 0;
  for (const member of members) {
    if (!member.item) continue;
    named += 1;
    if (names.length >= BATCH_TITLE_NAMES) continue;
    const name = viewActivityItem(member.item).name?.trim();
    if (name) names.push(name);
  }
  const rest = named - names.length;
  return rest > 0 && names.length > 0
    ? `${names.join(", ")} and ${rest.toLocaleString()} more`
    : names.join(", ");
}

/**
 * Related app mark, opposite the transaction action badge. The wallet's own
 * actions carry the public profile it acts as, when it has one.
 */
function senderProfile(peer: PeerIdentityView | null): AccountProfile | null {
  if (peer?.kind !== "presented") return null;
  const { profile, mark } = peer;
  return {
    id: profile.id,
    name: profile.name,
    ...(profile.image && !mark.caution ? { image: profile.image } : {}),
  };
}

export function HistoryAppBadge({ entry }: { entry: ActivityEntry }) {
  const own = useCurrentAccountProfile();
  const chain = getWalletRuntime()?.instance?.chain ?? "main";
  const sender = senderProfile(
    usePeerIdentity(chain, entry.kind === "earned" ? entry.from : null)
  );
  if (isEventActivity(entry)) return null;
  if (!entry.origin || entry.origin === WALLET_ACTIVITY_ORIGIN) {
    const profile = entry.kind === "earned" ? sender : own;
    if (!profile) return null;
    return (
      <span
        className="history-app-badge"
        aria-label={`${entry.kind === "earned" ? "From" : "Profile"}: ${profile.name}`}
        title={profile.name}
      >
        <ProfileAvatar profile={profile} label={profile.name} />
      </span>
    );
  }
  const name = appDisplayName(entry.origin);
  return (
    <span
      className="history-app-badge"
      aria-label={`App: ${name}`}
      title={name}
    >
      <AppAvatar origin={entry.origin} name={name} size="sm" embedded />
    </span>
  );
}

function eventAmountLabel(entry: ActivityEntry): string {
  const m = canonicalActivityMethod(entry.method);
  if (m === "utxo-heal") return "Heal";
  if (m === "connect" || m === "approve") return "Allowed";
  if (m === "connect-deny" || m === "deny") return "Denied";
  if (m === "disconnect") return "Removed";
  if (m === "add-friend") return "Friend";
  if (m === "forget-collectable") return "Forgot";
  if (m === "market-list") return "Listed";
  if (m === "market-cancel") return "Cancelled";
  if (m === "direct-offer-list") return "Listed";
  if (m === "direct-offer-cancel") return "Cancelled";
  if (m === "wltc-credit") {
    const credited = entry.note?.match(/Credited ([\d.]+) wLTC/)?.[1];
    return credited ? `+${credited} wLTC` : "Deposit";
  }
  if (m === "wltc-withdraw") {
    const withdrew = entry.note?.match(/Withdrew ([\d.]+) LTC/)?.[1];
    return withdrew ? `−${withdrew} LTC` : "Withdrawal";
  }
  return "Action";
}

function eventIcon(entry: ActivityEntry, size = 18) {
  const m = canonicalActivityMethod(entry.method);
  // The listed lot; the Listing / Cancel listing mark rides the action badge.
  if (m === "direct-offer-list" || m === "direct-offer-cancel") {
    return <InventoryIcon size={size} />;
  }
  if (m === "utxo-heal") return <RefreshIcon size={size} />;
  if (m === "add-friend") return <FriendsIcon size={size} />;
  const coin = coinActivityChain(entry);
  if (coin) return <TickerCoinMark coin={coin} size={size} />;
  if (
    m.startsWith("connect") ||
    m === "disconnect" ||
    m === "approve" ||
    m === "deny"
  ) {
    return <AppsIcon size={size} />;
  }
  return <ActivityIcon size={size} />;
}

type FeedProps = {
  chain?: Chain;
  /** Records shown after composing a full transaction window. */
  limit?: number;
  title?: string;
  embedded?: boolean;
  emptyLabel?: string;
  showCount?: boolean;
  showFilters?: boolean;
  showWhen?: boolean;
  /** Footer CTA under the list (dashboard recent activity). */
  viewAllLabel?: string;
  onViewAll?: () => void;
};

function useActivityFeed(limit: number) {
  const [firstFeed] = useState(() => readActivityFeed(limit));
  const [entries, setEntries] = useState<ActivityEntry[]>(firstFeed.entries);
  const [usdPerBsv, setUsdPerBsv] = useState<number | null>(() =>
    getCachedUsdPerBsv()
  );
  const [currency, setCurrency] = useState<DisplayCurrency>(() =>
    getDisplayCurrency()
  );
  const [origins, setOrigins] = useState<PaymentOriginOption[]>(firstFeed.origins);
  const [live, setLive] = useState<readonly LiveAction[]>(() =>
    listAccountLiveActions()
  );
  // Rows read item, app and tx caches at paint. When those move but the rows
  // did not, repaint the rows without recomposing the feed.
  const [paint, setRepaint] = useState(0);

  useEffect(() => subscribeUsdRate(setUsdPerBsv), []);
  useEffect(() => subscribeDisplayCurrency(setCurrency), []);
  useEffect(() => subscribeFiatCurrency(() => setRepaint((n) => n + 1)), []);
  useEffect(
    () => subscribeLiveActions(() => setLive(listAccountLiveActions())),
    []
  );
  useEffect(() => watchActivityExpiry(), []);
  useEffect(() => {
    // Writes move the generation, so the cache already misses for them. Apps
    // and collectables feed the composition without a write; they rebuild.
    const apply = (snapshot: ActivityFeedSnapshot) => {
      setEntries((prev) => (sameRows(prev, snapshot.entries) ? prev : snapshot.entries));
      setOrigins((prev) =>
        prev.length === snapshot.origins.length &&
        prev.every((o, i) => o.id === snapshot.origins[i]!.id && o.label === snapshot.origins[i]!.label)
          ? prev
          : snapshot.origins
      );
    };
    let watchedWallet: string | null = null;
    let stopFeed = () => {};
    const refresh = (repaint: boolean, rebuild = false) => {
      archiveOversizedBulkSendDebris()
      const key = { wallet: openWalletCacheKey(), limit };
      if (key.wallet !== watchedWallet) {
        stopFeed();
        watchedWallet = key.wallet;
        stopFeed = activityFeedCache.subscribe(key, (view) => {
          if (view.data && openWalletCacheKey() === key.wallet) apply(view.data);
        });
      }
      const current = rebuild ? undefined : currentActivityFeed(key);
      if (current) apply(current);
      else activityFeedCache.invalidate({ key });
      if (repaint) setRepaint((n) => n + 1);
    };
    refresh(false, true);
    // Recompose writes rows back to back; one feed rebuild per burst.
    let writeTimer = 0;
    const refreshAfterWrites = () => {
      if (writeTimer) return;
      writeTimer = window.setTimeout(() => {
        writeTimer = 0;
        refresh(false);
      }, 120);
    };
    const unsubActivity = subscribeAppActivity(refreshAfterWrites);
    const unsubApps = subscribeConnectedApps(() => refresh(true, true));
    let assetTimer = 0;
    const refreshAfterAssetPaint = () => {
      // Authenticity, icon, and encoding upgrades can arrive in short bursts.
      // The feed only needs their settled projection; rebuilding it for every
      // intermediate cache paint used to interrupt foreground input.
      window.clearTimeout(assetTimer);
      assetTimer = window.setTimeout(() => refresh(true, true), 280);
    };
    const unsubItems = subscribeCollectables(refreshAfterAssetPaint);
    // Confirmation labels read the tx store at paint; repaint, don't rebuild.
    let txTimer = 0;
    let txSubscribed = false;
    const unsubTx = subscribeTxStore(() => {
      if (!txSubscribed) return;
      window.clearTimeout(txTimer);
      txTimer = window.setTimeout(() => setRepaint((n) => n + 1), 280);
    });
    const unsubOutbox = subscribePendingMinerOutbox(() => {
      window.clearTimeout(txTimer);
      txTimer = window.setTimeout(() => setRepaint((n) => n + 1), 280);
    });
    txSubscribed = true;
    return () => {
      window.clearTimeout(assetTimer);
      window.clearTimeout(writeTimer);
      window.clearTimeout(txTimer);
      stopFeed();
      unsubActivity();
      unsubApps();
      unsubItems();
      unsubTx();
      unsubOutbox();
    };
  }, [limit]);

  const merged = useStableRows(
    useMemo(() => mergeLiveActions(entries, live), [entries, live])
  );

  return { entries: merged, live, usdPerBsv, currency, origins, paint };
}

/** Scrolling shifts the window; rows that stay in it must not re-render. */
const FeedHistoryRow = memo(HistoryRow);

/**
 * Keep newest rows in view when the feed is at its default (top) scroll.
 *
 * The flash announces a transaction that just landed and has not been shown
 * before, decided from the durable seen record keyed by event identity plus the
 * entry's own age. Opening Activity, flicking between tabs, or reopening the app
 * all re-mount the feed over entries the user has already read, and none of
 * those are arrivals.
 */
function useStickNewestToTop(
  listRef: RefObject<HTMLElement | null>,
  newest: { key: string; at: number } | undefined,
  shownKeys: readonly string[]
) {
  const stickToTopRef = useRef(true);
  // Stable fingerprint so collectables healing the feed cannot re-fire the
  // announce effect and restart the top-row animation on every inventory tick.
  const shownFingerprint = shownKeys.join("\0");

  useEffect(() => {
    const el = listRef.current;
    if (!el) return;
    const onScroll = () => {
      stickToTopRef.current = el.scrollTop <= 24;
    };
    onScroll();
    el.addEventListener("scroll", onScroll, { passive: true });
    return () => el.removeEventListener("scroll", onScroll);
  }, [listRef]);

  useEffect(() => {
    const el = listRef.current;
    if (!el) return;
    if (!newest) {
      if (shownKeys.length > 0) markActivitySeen(shownKeys);
      return;
    }

    const fresh = shouldAnnounceActivity(newest.key, newest.at);
    // Whether we flash or not, this key is decided for the session — tab
    // switches must not re-evaluate a tip still inside the recency window.
    noteActivityAnnounced(newest.key);
    markActivitySeen(shownKeys);
    if (!fresh || !stickToTopRef.current) return;

    let clearFresh: number | undefined;
    const pin = () => {
      el.scrollTop = 0;
      stickToTopRef.current = true;
      const row = el.querySelector<HTMLElement>(
        `[data-activity-key="${CSS.escape(newest.key)}"]`
      );
      if (!row) return;
      row.classList.remove("is-fresh");
      // Restart CSS animation if another arrival lands quickly.
      void row.offsetWidth;
      row.classList.add("is-fresh");
      // Drop the class when the animation ends. Leaving `is-fresh` on a
      // keep-alive Activity panel restarts the highlight every time the tab is
      // un-hidden — that was the remaining top-row flash.
      window.clearTimeout(clearFresh);
      clearFresh = window.setTimeout(() => {
        row.classList.remove("is-fresh");
      }, 780);
    };
    pin();
    const raf = window.requestAnimationFrame(pin);
    return () => {
      window.cancelAnimationFrame(raf);
      window.clearTimeout(clearFresh);
    };
    // shownFingerprint stands in for shownKeys identity without array churn.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [listRef, newest?.key, newest?.at, shownFingerprint]);
}

function useContinuousRecordKeys(records: readonly ActivityRecord[]): string[] {
  const prevRef = useRef<{ stable: string; entry: ActivityEntry }[]>([]);
  return useMemo(() => continueRecordKeys(records, prevRef), [records]);
}

function continueRecordKeys(
  records: readonly ActivityRecord[],
  prevRef: { current: { stable: string; entry: ActivityEntry }[] }
): string[] {
  const taken = new Set<string>();
  const next: { stable: string; entry: ActivityEntry }[] = [];
  const keys: string[] = [];
  // Most subjects are the same row as last pass; only a settling row needs
  // the continuity scan.
  const byId = new Map<string, { stable: string; entry: ActivityEntry }>();
  for (const row of prevRef.current) {
    if (!byId.has(row.entry.id)) byId.set(row.entry.id, row);
  }
  for (const record of records) {
    const same = byId.get(record.subject.id);
    const found =
      same && !taken.has(same.stable)
        ? same
        : prevRef.current.find(
            (row) =>
              !taken.has(row.stable) &&
              activityEntryContinues(row.entry, record.subject)
          );
    let stable = found?.stable ?? record.key;
    if (taken.has(stable)) stable = record.key;
    // A continued key may already be held by an earlier row this pass. Two
    // rows under one React key paint duplicated or stale rows — never emit it.
    if (taken.has(stable)) stable = `${record.key}~${record.subject.id}`;
    taken.add(stable);
    keys.push(stable);
    next.push({ stable, entry: record.subject });
  }
  prevRef.current = next;
  return keys;
}

/** Account changes replace the whole projection before paint, including filters and live rows. */
export function ActivityFeed(props: FeedProps) {
  const wallet = useSyncExternalStore(subscribeAppActivity, openWalletCacheKey, openWalletCacheKey);
  return <AccountActivityFeed key={wallet} {...props} />;
}

function AccountActivityFeed({
  limit = 40,
  title = "Recent activity",
  embedded = false,
  emptyLabel = "No activity yet",
  showCount = true,
  showFilters = false,
  showWhen = false,
  viewAllLabel,
  onViewAll,
}: FeedProps) {
  const headRef = useRef<HTMLDivElement | null>(null);
  const { entries, live, usdPerBsv, currency, origins, paint } = useActivityFeed(
    ACTIVITY_COMPOSE_WINDOW,
  );
  const coinPrices = useCoinPrices();
  const acceptedCoins = useAcceptedCoins();
  const shownCoins = currency === "usd"
    ? COIN_CHAINS.filter((chain) => entries.some((e) => e.item?.backedBy === chain)).join(",")
    : "";
  useEffect(() => {
    if (shownCoins) void refreshMarketBoard();
  }, [shownCoins]);
  const [filters, setFilters] = useState<PaymentFilters>(
    DEFAULT_PAYMENT_FILTERS
  );
  const [verification, setVerification] = useState(() =>
    getVerificationProgress()
  );
  const [phraseImport, setPhraseImport] = useState(() =>
    peekPhraseItemMigrateCursor()
  );
  const listRef = useRef<HTMLUListElement>(null);
  useReportFeedScroll(listRef);
  useEffect(() => subscribeVerificationProgress(setVerification), []);
  useEffect(() => subscribePhraseItemMigrateCursor(setPhraseImport), []);
  const visiblePhraseImport = phraseImportBelongsToWallet(
    phraseImport,
    getActiveWallet()?.identityKey
  )
    ? phraseImport
    : null;
  const jobs = useWalletJobs();
  const signins = useSigninApprovals();
  const swaps = useSwapViews();

  // A job's own row speaks for it until it leaves; then its rows fold into one record.
  // Keyed on which jobs exist, not on their progress: a running import ticks
  // its job many times a second and must not recompose the feed each time.
  const jobIdKey = [...walletJobIds(jobs)].join("\0");
  const filtersActive =
    filters.kind !== DEFAULT_PAYMENT_FILTERS.kind ||
    filters.time !== DEFAULT_PAYMENT_FILTERS.time ||
    filters.origin !== DEFAULT_PAYMENT_FILTERS.origin ||
    filters.status !== DEFAULT_PAYMENT_FILTERS.status;
  const filtering = showFilters && filtersActive;
  const filtered = useMemo(() => {
    const jobIds = new Set(jobIdKey ? jobIdKey.split("\0") : []);
    const accepted = entries.filter((entry) =>
      isChainShown(coinActivityChain(entry) ?? entry.item?.backedBy, acceptedCoins),
    );
    const settled =
      jobIds.size > 0
        ? accepted.filter((entry) => !(entry.sendGroupId && jobIds.has(entry.sendGroupId)))
        : accepted;
    const shown = showFilters ? filterPaymentActivity(settled, filters) : settled;
    // One record per swap, its transactions folded under it; a filtered feed
    // keeps a swap when one of its transactions passed.
    return foldSwapActivity(shown, swaps, { onlyWithLegs: filtering });
  }, [entries, jobIdKey, filters, showFilters, filtering, swaps, acceptedCoins]);
  // One transaction is one record: a listing and the item it created, a purchase
  // and what it bought, a sale and its proceeds.
  const records = useMemo(
    () => previewActivityRecords(filtered, limit),
    [filtered, limit],
  );
  const recordKeys = useContinuousRecordKeys(records);
  const windowed = useWindowedRange({
    total: records.length,
    itemExtent: 72,
    overscan: 10,
    rowSelector:
      '[data-activity-key]:not([data-aeon-scope="phrase-import"]):not([data-aeon-scope="wallet-job"])',
    scrollRef: listRef,
  });
  const visibleRecords = records.slice(windowed.start, windowed.end);
  const newest = useMemo(() => {
    const top = records[0];
    const key = recordKeys[0];
    return top && key ? { key, at: top.subject.at } : undefined;
  }, [records, recordKeys]);
  const shownKeys = useMemo(
    () => records.flatMap((record) => record.entries.map(activityEntryKey)),
    [records]
  );
  useStickNewestToTop(listRef, newest, shownKeys);

  // Count from the store, not the capped feed. Transfers the recipient can
  // still broadcast are excluded. Signed sends whose inputs are still unspent
  // stay in the count; the confirm copy and bulk clear keep them until spent.
  const failedCount = useMemo(
    () =>
      showFilters
        ? countFailedActivity((entry) => isCounterpartySettlePending(entry))
        : 0,
    [entries, showFilters]
  );
  // Rebroadcast-all, clear-all and publish-pending all mutate the same failed /
  // pending spend set; one chart keeps them exclusive instead of three flags
  // that each only disabled their own button.
  const bulk = useActivityAction();
  const [rebroadcastCount, setRebroadcastCount] = useState(0);
  const [clearableCount, setClearableCount] = useState(0);
  const pendingPeerCount = useMemo(
    () => (showFilters ? countUnresolvedPeerTransfers() : 0),
    [entries, showFilters]
  );

  useEffect(() => {
    if (!showFilters || failedCount === 0) {
      setRebroadcastCount(0);
      setClearableCount(0);
      return;
    }
    const chain = getActiveWallet()?.chain;
    if (!chain) {
      setRebroadcastCount(0);
      setClearableCount(0);
      return;
    }
    let cancelled = false;
    void Promise.all([
      countRebroadcastableFailedSpends(chain),
      countClearableFailedSpends(chain),
    ]).then(([rebroadcastable, clearable]) => {
      if (!cancelled) {
        setRebroadcastCount(rebroadcastable);
        setClearableCount(clearable);
      }
    });
    return () => {
      cancelled = true;
    };
  }, [entries, showFilters, failedCount]);

  const rebroadcastFailed = async () => {
    if (rebroadcastCount === 0) return;
    const outcome = await bulk.run("rebroadcastAll", async () => {
      const { rebroadcasted, skipped, failed, errors } =
        await rebroadcastAllFailedSpends();
      if (rebroadcasted > 0) {
        toastSuccess(
          "Rebroadcast sent",
          `Submitted ${rebroadcasted} signed transfer${
            rebroadcasted === 1 ? "" : "s"
          } to the network.${
            skipped > 0
              ? ` Skipped ${skipped} that need a fresh send or are still live.`
              : ""
          }`
        );
      } else if (failed > 0) {
        toastError(
          "Rebroadcast failed",
          errors[0] ?? "No signed transfers could be rebroadcast."
        );
      } else {
        toastError(
          "Nothing to rebroadcast",
          "No failed sends have a signed transfer ready to resubmit."
        );
      }
    }, {
      confirm: {
        title: `Rebroadcast ${rebroadcastCount} signed failed send${
          rebroadcastCount === 1 ? "" : "s"
        }?`,
        body: "This re-submits the original transactions — it does not create new spends.",
        confirmLabel: "Rebroadcast",
      },
    });
    if (!outcome.ok && outcome.error !== null) {
      toastError("Rebroadcast failed", outcome.error);
    }
  };

  const clearFailed = async () => {
    if (clearableCount === 0) return;
    const outcome = await bulk.run("clearAll", async () => {
      const { removed, kept } = await clearAllFailedSpends();
      if (removed === 0 && kept > 0) {
        toastError(
          "Nothing cleared",
          `${kept} failed send${
            kept === 1 ? "" : "s"
          } could not be cleared — chain status was unavailable, or the recipient can still broadcast a live transfer.`
        );
      } else {
        toastSuccess(
          "Cleared failed sends",
          `Removed ${removed} row${removed === 1 ? "" : "s"} from Activity.${
            kept > 0
              ? ` Kept ${kept} still live (coins unspent, or the recipient can still broadcast).`
              : ""
          }`
        );
      }
    }, {
      confirm: {
        title: `Clear ${clearableCount} failed send${
          clearableCount === 1 ? "" : "s"
        } from Activity?`,
        body: "Unsigned failed sends are removed. Signed sends that never reached the chain can be cleared too. A signed send whose inputs already spent on chain is dropped from history only — it does not undo the spend.",
        confirmLabel: "Clear failed sends",
        danger: true,
      },
    });
    if (!outcome.ok && outcome.error !== null) {
      toastError("Clear failed", outcome.error);
    }
  };

  const publishPending = async () => {
    if (pendingPeerCount === 0) return;
    const outcome = await bulk.run("publishPending", async () => {
      const result = await publishUnresolvedPeerTransfers();
      if (result.published > 0 || result.confirmed > 0) {
        toastSuccess(
          "Pending transfers submitted",
          `${result.published} original signed transaction${
            result.published === 1 ? "" : "s"
          } published${result.confirmed ? `; ${result.confirmed} already confirmed` : ""}.`
        );
      } else {
        toastError(
          "No transfers submitted",
          result.errors[0] ?? "The signed transaction bodies are not available yet."
        );
      }
    });
    // Previously an unhandled rejection reset the flag and surfaced nothing.
    if (!outcome.ok && outcome.error !== null) {
      toastError("Publish failed", outcome.error);
    }
  };

  // Drop a selected app filter if that origin disappears.
  useEffect(() => {
    if (filters.origin === "all") return;
    if (origins.some((o) => o.id === filters.origin)) return;
    setFilters((prev) => ({ ...prev, origin: "all" }));
  }, [origins, filters.origin]);

  const body =
    filtered.length === 0 && !visiblePhraseImport && jobs.length === 0 && signins.length === 0 ? (
      <EmptyState
        icon={<ActivityIcon size={28} />}
        title={entries.length === 0 ? emptyLabel : "Nothing matches"}
        body={
          entries.length === 0
            ? "Sends, receives, connections, and other wallet actions show up here."
            : filters.status === "failed"
            ? "No failed sends match these filters."
            : "Try clearing filters to see more activity."
        }
      />
    ) : (
      <ul className="history-list" ref={listRef}>
        {signins.map((row) => (
          <SigninApprovalRowItem key={row.view.key} row={row} />
        ))}
        {jobs.map((job) => (
          <WalletJobRow key={job.id} job={job} />
        ))}
        {visiblePhraseImport ? (
          <PendingPhraseImportRow cursor={visiblePhraseImport} />
        ) : null}
        {windowed.padStart > 0 ? (
          <li
            className="history-window-pad"
            {...listWindowPadAttrs("start")}
            style={{ height: windowed.padStart }}
          />
        ) : null}
        {visibleRecords.map((record, index) => record.subject.swap ? (
          showWhen ? (
            <TimedSwapActivityRow
              key={recordKeys[windowed.start + index] ?? record.key}
              rowKey={recordKeys[windowed.start + index] ?? record.key}
              swap={record.subject.swap}
              amount={swapAmountLabel(record.subject.swap, currency, usdPerBsv, coinPrices)}
              whenAt={record.entries.reduce((at, leg) => Math.max(at, leg.at), 0)}
              newest={windowed.start === 0 && index === 0}
            />
          ) : (
            <SwapActivityRow
              key={recordKeys[windowed.start + index] ?? record.key}
              rowKey={recordKeys[windowed.start + index] ?? record.key}
              swap={record.subject.swap}
              amount={swapAmountLabel(record.subject.swap, currency, usdPerBsv, coinPrices)}
              when={null}
              newest={windowed.start === 0 && index === 0}
            />
          )
        ) : (
          <FeedHistoryRow
            key={recordKeys[windowed.start + index] ?? record.key}
            rowKey={recordKeys[windowed.start + index] ?? record.key}
            paint={paint}
            entry={record.subject}
            live={liveActionForEntry(record.subject, live)}
            amountEntry={record.money}
            assets={record.assets}
            batch={record.batch}
            currency={currency}
            usdPerBsv={usdPerBsv}
            coinPrices={coinPrices}
            showWhen={showWhen}
            newest={windowed.start === 0 && index === 0}
            verifying={
              !(
                record.subject.item?.outpoint &&
                isItemProven(record.subject.item.outpoint)
              ) &&
              (isPendingActivity(record.subject) ||
                isOutpointVerifying(
                  record.subject.item?.outpoint,
                  verification
                ))
            }
          />
        ))}
        {windowed.padEnd > 0 ? (
          <li
            className="history-window-pad"
            {...listWindowPadAttrs("end")}
            style={{ height: windowed.padEnd }}
          />
        ) : null}
        {viewAllLabel && onViewAll ? (
          <li className="history-view-all-row">
            <button
              type="button"
              className="history-view-all"
              onClick={() => {
                playWalletSound("soft");
                onViewAll();
              }}
            >
              {viewAllLabel}
            </button>
          </li>
        ) : null}
      </ul>
    );

  const head = (
    <div className="connected-panel-head" ref={headRef}>
      <h2>{title}</h2>
      <TitlebarActions section="activity" className="connected-panel-head-actions">
        {showCount ? (
          <span className="connected-count">{filtered.length}</span>
        ) : null}
        {showFilters && pendingPeerCount > 0 ? (
          <button
            type="button"
            className="activity-rebroadcast-failed"
            data-aeon-part="bulk-action"
            data-aeon-state={bulk.stateAttr}
            disabled={bulk.busy}
            title="Publish original signed peer transfers still waiting on recipients"
            onClick={() => {
              playWalletSound("soft");
              void publishPending();
            }}
          >
            {bulk.running("publishPending")
              ? "Publishing…"
              : `Publish signed ${pendingPeerCount}`}
          </button>
        ) : null}
        {showFilters && rebroadcastCount > 0 ? (
          <button
            type="button"
            className="activity-rebroadcast-failed"
            data-aeon-part="bulk-action"
            data-aeon-state={bulk.stateAttr}
            disabled={bulk.busy}
            title="Rebroadcast signed failed sends"
            onClick={() => {
              playWalletSound("soft");
              void rebroadcastFailed();
            }}
          >
            {bulk.running("rebroadcastAll")
              ? "Rebroadcasting…"
              : `Rebroadcast ${rebroadcastCount}`}
          </button>
        ) : null}
        {showFilters && clearableCount > 0 ? (
          <button
            type="button"
            className="activity-clear-failed"
            data-aeon-part="bulk-action"
            data-aeon-state={bulk.stateAttr}
            disabled={bulk.busy}
            title="Remove failed sends that are safe to drop from Activity"
            onClick={() => {
              playWalletSound("soft");
              void clearFailed();
            }}
          >
            {bulk.running("clearAll")
              ? "Clearing…"
              : `Clear ${clearableCount} failed`}
          </button>
        ) : null}
        {showFilters ? (
          <TopBarPopover
            ariaLabel="Activity filters"
            title="Filters"
            className="activity-filter-popover"
            triggerClassName="wallet-nav-chrome-btn"
            contentClassName="activity-filter-popover-content"
            active={filtersActive}
            // Phone: span the activity header, so the panel covers the list it
            // filters instead of hanging off the toggle at the screen edge.
            compactAnchorRef={headRef}
            onTrigger={() => playWalletSound("soft")}
            trigger={
              <>
                <FilterIcon size={16} />
                {filtersActive ? (
                  <span className="wallet-nav-chrome-dot" aria-hidden />
                ) : null}
              </>
            }
          >
            <PaymentFiltersPanel
              id="activity-filters"
              value={filters}
              origins={origins}
              onChange={setFilters}
            />
          </TopBarPopover>
        ) : null}
      </TitlebarActions>
    </div>
  );

  // Bulk confirms are a chart state, so the Prompt only exists where the
  // bulk buttons do.
  const confirmPrompt = showFilters ? <AsyncActionPrompt action={bulk} /> : null;

  if (embedded) {
    return (
      <div
        className={showFilters ? "history-embedded history-with-filters" : "history-embedded"}
        data-aeon-scope="activity-feed"
      >
        {head}
        {body}
        {confirmPrompt}
      </div>
    );
  }

  return (
    <section className="history-panel panel" data-aeon-scope="recent-activity">
      {head}
      {body}
      {confirmPrompt}
    </section>
  );
}

/** Side column feed. */
export function RecentActivityPanel({ chain }: { chain?: Chain }) {
  return (
    <ActivityFeed
      chain={chain}
      title="Your activity"
      limit={15}
      showCount={false}
      viewAllLabel="View full activity"
      onViewAll={() => setNavSection("activity")}
    />
  );
}

/** Full activity tab. */
export function TransactionsPanel({ chain }: { chain?: Chain }) {
  return (
    <ActivityFeed
      chain={chain}
      title="Activity"
      limit={200}
      embedded
      emptyLabel="No activity yet"
      showCount={false}
      showFilters
      showWhen
    />
  );
}
