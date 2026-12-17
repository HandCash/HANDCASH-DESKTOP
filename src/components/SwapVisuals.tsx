import type { CSSProperties } from 'react'
import { StatusBanner } from '@aeon-ui/react'
import { SWAP_ASSET_INFO, unitsToDecimal, type SwapAsset } from '../wallet/swap/assets'
import { describeMakerTrackRecord, formatFillDuration, type MakerTrackRecord } from '../wallet/swap/makerTrackRecord'
import { SWAP_TONE_LABEL, type SwapTone } from '../wallet/swap/swapView'
import { TickerCoinMark } from './TickerCoinSelector'
import { FriendsIcon, SwapIcon } from './icons'

/** The paid coin's logo tucked behind the received coin's. */
export function SwapPairMark({ from, to, size = 26 }: { from: SwapAsset; to: SwapAsset; size?: number }) {
  return (
    <span data-aeon-scope="swap-pair" style={{ '--swap-pair-size': `${size}px` } as CSSProperties} aria-hidden="true">
      <span data-aeon-part="coin">
        <TickerCoinMark coin={from} size={size} />
      </span>
      <span data-aeon-part="coin">
        <TickerCoinMark coin={to} size={size} />
      </span>
    </span>
  )
}

type SummaryLegProps = { asset: SwapAsset; units: bigint; caption: string }

/** Both legs of a swap by logo, amount and ticker; what leaves on the left. */
export function SwapSummary({ pay, receive }: { pay: SummaryLegProps; receive: SummaryLegProps }) {
  return (
    <div data-aeon-scope="swap-summary">
      <SummaryLeg {...pay} />
      <span data-aeon-part="arrow" aria-hidden="true">
        <SwapIcon size={16} />
      </span>
      <SummaryLeg {...receive} />
    </div>
  )
}

function SummaryLeg({ asset, units, caption }: SummaryLegProps) {
  return (
    <div data-aeon-part="leg">
      <TickerCoinMark coin={asset} size={36} />
      <span data-aeon-part="caption">{caption}</span>
      <span data-aeon-part="amount">{unitsToDecimal(asset, units)}</span>
      <span data-aeon-part="ticker">{SWAP_ASSET_INFO[asset].ticker}</span>
    </div>
  )
}

/** Wallet to wallet, or through Exolix. */
export function SwapRouteBadge({ kind }: { kind: 'direct' | 'exolix' }) {
  return (
    <span data-aeon-scope="swap-route-badge" data-route={kind} aria-hidden="true">
      {kind === 'direct' ? <FriendsIcon size={18} /> : <SwapIcon size={18} />}
    </span>
  )
}

/** Done, in progress, refunded or stopped: the same words for a swap on every screen. */
export function SwapStatusPill({ tone }: { tone: SwapTone }) {
  return (
    <span data-aeon-scope="swap-status" data-tone={tone}>
      {SWAP_TONE_LABEL[tone]}
    </span>
  )
}

/** Compact verified maker fill-time & track-record badge for offer and route rows (BRC-258). */
export function MakerTrackRecordBadge({ record }: { record?: MakerTrackRecord | null }) {
  const view = describeMakerTrackRecord(record)
  return (
    <span data-aeon-scope="maker-record" data-aeon-part="badge" data-tone={view.tone}>
      {view.compact}
    </span>
  )
}

/** Detailed verified maker track-record rows for swap review `<dl>` lists (BRC-258). */
export function MakerTrackRecordReviewRows({ record }: { record?: MakerTrackRecord | null }) {
  const view = describeMakerTrackRecord(record)
  const settleSpeed =
    record && (record.settleTimeMedianSec !== null || record.settleTimeP90Sec !== null)
      ? [
          record.settleTimeMedianSec !== null ? `Median ${formatFillDuration(record.settleTimeMedianSec)}` : null,
          record.settleTimeP90Sec !== null ? `p90 ${formatFillDuration(record.settleTimeP90Sec)}` : null,
        ]
          .filter(Boolean)
          .join(' · ')
      : null
  return (
    <>
      <dt>Maker record</dt>
      <dd data-aeon-scope="maker-record" data-aeon-part="detail" data-tone={view.tone}>
        <span data-aeon-part="counts">{view.counts}</span>
        <span data-aeon-part="speed">Fill time (after your lock confirms): {view.speed}</span>
        {settleSpeed ? <span data-aeon-part="settle-speed">Time to settle: {settleSpeed}</span> : null}
        <span data-aeon-part="verification">{view.verification}</span>
      </dd>
    </>
  )
}

/** Warning banner when a maker has verified misses or omitted misses from its reputation bundle. */
export function MakerTrackRecordWarning({ record }: { record?: MakerTrackRecord | null }) {
  const view = describeMakerTrackRecord(record)
  if (!view.warning) return null
  const suppressed = !!record?.suppressionDetected
  return (
    <StatusBanner.Root tone={suppressed ? 'danger' : 'warning'} status={suppressed ? 'suppressed' : 'caution'}>
      <StatusBanner.Copy>
        <StatusBanner.Title>{suppressed ? 'Maker record mismatch detected' : 'Maker has missed fills on record'}</StatusBanner.Title>
        <StatusBanner.Body>{view.warning}</StatusBanner.Body>
      </StatusBanner.Copy>
    </StatusBanner.Root>
  )
}
