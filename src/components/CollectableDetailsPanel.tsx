import { Button } from '@aeon-ui/react'
import { useEffect, useRef, useState } from 'react'
import { MetricStrip } from '@aeon-ui/ui'
import { copyText } from '../wallet/clipboard'
import { isCollectableModel } from '../wallet/collectableMedia'
import {
  copyCollectableImage,
  saveCollectableImage,
} from '../wallet/imageHandoff'
import { saveCollectableModel } from '../wallet/modelHandoff'
import {
  abandonCollectable,
  getCachedCollectables,
  getCollectable,
  requestCollectableVerification,
  subscribeCollectables,
  type Collectable,
  type CollectableTrait,
} from '../wallet/collectables'
import {
  getVerificationProgress,
  isOutpointVerifying,
  subscribeVerificationProgress,
  type VerificationProgress,
} from '../wallet/verificationProgress'
import { getGenesisFailure, getProvenVerdict } from '../wallet/provenCache'
import { listActivityFeed, subscribeAppActivity } from '../wallet/appActivity'
import { itemHistory } from '../wallet/itemHistory'
import { AssetHistoryList } from './AssetHistoryList'
import {
  collectableSendReadyMessage,
  inspectCollectableSendReady,
} from '../wallet/collectableSendReady'
import {
  isOutpointSending, inFlightVerb,
  subscribePaymentProgress,
} from '../wallet/paymentProgress'
import {
  clearNavChild,
  openBurnCollectable,
  openSendCollectable,
} from '../wallet/navStore'
import { playWalletSound } from '../wallet/soundService'
import { toastError } from '../wallet/toast'
import { isItemSent } from '../wallet/sentItemGuard'
import { CollectablesIcon, CopyIcon, DownloadIcon, FireIcon, SendIcon } from './icons'
import { DeferredImage } from './DeferredImage'
import { CollectableSendingMark } from './CollectableSendingMark'
import { LoadingSpinner } from './LoadingSpinner'
import { EmptyState } from './EmptyState'
import { useDetailActionDock } from './WalletActionDock'
import { useAsyncAction } from '../hooks/useAsyncAction'
import { useIssuerView } from '../hooks/useIssuerView'
import { DeferredModelViewer } from './DeferredModelViewer'
import { IssuerIdentityMark, issuerTrustNote, issuerViewState } from './IssuerIdentityMark'

type Props = {
  outpoint: string
}

function MetaRow({
  label,
  value,
  onCopy,
}: {
  label: string
  value: string
  onCopy: () => void
}) {
  return (
    <>
      <dt>{label}</dt>
      <dd>
        <button
          type="button"
          className="mono collectable-meta-copy"
          title={`Click to copy ${label.toLowerCase()}\n${value}`}
          onClick={onCopy}
        >
          {value}
        </button>
      </dd>
    </>
  )
}

function prettyTrait(trait: CollectableTrait): CollectableTrait {
  const raw = trait.value.trim()
  if (!raw.startsWith('[') && !raw.startsWith('{')) return trait
  try {
    const parsed = JSON.parse(raw) as unknown
    if (Array.isArray(parsed) && parsed[0] && typeof parsed[0] === 'object') {
      const row = parsed[0] as { destination?: unknown; percentage?: unknown }
      if (typeof row.destination === 'string' && typeof row.percentage === 'number') {
        const pct = row.percentage <= 1 ? row.percentage * 100 : row.percentage
        return {
          name: trait.name,
          value: `${pct % 1 === 0 ? pct : pct.toFixed(1)}% · ${row.destination}`,
        }
      }
    }
  } catch {
    return trait
  }
  return trait
}

function TraitStrip({ title, traits }: { title: string; traits: CollectableTrait[] }) {
  if (traits.length === 0) return null
  return (
    <div className="collectable-traits">
      <span className="field-static-label">{title}</span>
      <MetricStrip.Root density="loose" className="collectable-trait-strip">
        {traits.map((trait) => {
          const shown = prettyTrait(trait)
          return (
          <MetricStrip.Chip key={`${shown.name}:${shown.value}`}>
            <MetricStrip.Value title={shown.value}>{shown.value}</MetricStrip.Value>
            <MetricStrip.Label>{shown.name}</MetricStrip.Label>
          </MetricStrip.Chip>
          )
        })}
      </MetricStrip.Root>
    </div>
  )
}

function authenticityView(
  item: Collectable,
  verification: VerificationProgress,
): { label: string; tone: string; title: string } {
  if (
    item.authenticity === 'brc150' ||
    getProvenVerdict(item.outpoint)?.tier === 'brc150'
  ) {
    return {
      label: 'Verified · 1sat',
      tone: 'brc150',
      title: '1sat tip-to-origin lineage verified',
    }
  }
  if (isOutpointVerifying(item.outpoint, verification)) {
    return {
      label: verification.phase === 'identifying' ? 'Identifying…' : 'Verifying…',
      tone: 'verifying',
      title: verification.detail ?? 'Proving this item’s identity on chain',
    }
  }
  // A tip the wallet already gave up on reads as "unprovable", not "not yet
  // done" — otherwise an item that can never earn a badge is indistinguishable
  // from one still waiting its turn.
  const failure = getGenesisFailure(item.outpoint)
  if (failure?.kind === 'invalid') {
    return {
      label: 'Cannot be verified',
      tone: 'unproven',
      title: `1sat lineage ${failure.reason}`,
    }
  }
  return {
    label: 'Unverified identity',
    tone: 'unproven',
    title: failure
      ? `Not proven yet — ${failure.reason}`
      : 'Identity is a chain/indexer claim and has not been cryptographically proven',
  }
}

function cacheHit(outpoint: string): Collectable | null {
  return getCachedCollectables().find((i) => i.outpoint === outpoint) ?? null
}

export function CollectableDetailsPanel({ outpoint }: Props) {
  const [item, setItem] = useState<Collectable | null>(() => cacheHit(outpoint))
  const [loading, setLoading] = useState(() => !cacheHit(outpoint))
  const [verification, setVerification] = useState(() => getVerificationProgress())
  const [sending, setSending] = useState(() => isOutpointSending(outpoint))
  /** One exclusive item mutation: local remove, or export of its media. */
  const action = useAsyncAction<'abandon' | 'copy' | 'save'>()
  const abandoning = action.running('abandon')
  const mediaRef = useRef<HTMLDivElement>(null)

  useEffect(() => subscribeVerificationProgress(setVerification), [])
  useEffect(
    () =>
      subscribePaymentProgress(() => {
        setSending(isOutpointSending(outpoint))
      }),
    [outpoint],
  )
  useEffect(
    () =>
      subscribeAppActivity(() => {
        setSending(isOutpointSending(outpoint))
      }),
    [outpoint],
  )

  useEffect(() => {
    let cancelled = false
    const cached = cacheHit(outpoint)
    if (cached) {
      setItem(cached)
      setLoading(false)
    } else {
      setItem(null)
      setLoading(true)
    }
    void getCollectable(outpoint)
      .then((next) => {
        if (!cancelled) setItem(next)
      })
      .catch((err) => {
        console.warn('[collectables] details load failed', err)
        if (!cancelled) setItem(null)
      })
      .finally(() => {
        if (!cancelled) setLoading(false)
      })
    return () => {
      cancelled = true
    }
  }, [outpoint])

  // The list reconciles against the address UTXO set after the panel opens, so
  // a tip that turns out to be spent has to leave the detail view too.
  useEffect(
    () =>
      subscribeCollectables((items) => {
        const next = items.find((i) => i.outpoint === outpoint)
        if (next) setItem(next)
      }),
    [outpoint],
  )

  // Opening an unverified tip jumps it to the front of the lineage queue so the
  // badge can move from "Unverified" to "Verifying…" while the user is looking.
  useEffect(() => {
    if (!item) return
    if (getProvenVerdict(item.outpoint)?.tier === 'brc150') return
    if (item.authenticity !== 'unproven') return
    requestCollectableVerification(item.outpoint)
  }, [item?.outpoint, item?.authenticity])

  const issuerView = useIssuerView(item)
  const issuerProfile = issuerView?.profile
  const profileIdRow = issuerProfile && issuerProfile.id !== issuerView?.identityKey ? issuerProfile : null

  const copy = async (label: string, value: string) => {
    await copyText(value, { label })
  }

  // Cache hits paint immediately. Rare cold loads stay blank — no corner/center
  // spinner chrome in the item subcontext.
  if (loading && !item) {
    return (
      <div
        className="nav-child-panel collectable-details"
        data-aeon-scope="collectable-details"
        aria-label="Loading collectable"
        aria-busy="true"
      />
    )
  }
  if (!item) {
    const spent = isItemSent(outpoint)
    return (
      <EmptyState
        icon={<CollectablesIcon size={22} />}
        title={spent ? 'Already sent' : 'Item unavailable'}
        body={
          spent
            ? 'This collectable is no longer in your wallet — it was sent recently or is already spent on chain.'
            : 'This collectable is no longer in the wallet or could not be loaded.'
        }
      />
    )
  }

  const isModel = isCollectableModel({ mimeType: item.mimeType, url: item.imageUrl })
  const inFlight = inFlightVerb(item.outpoint)
  const burning = sending && /^burn/i.test(inFlight ?? '')
  const sendReady = inspectCollectableSendReady({
    outpoint: item.outpoint,
    proven: item.proven,
    verifying: isOutpointVerifying(item.outpoint, verification),
  })
  const sendBlocked = !sendReady.ready
  const sendTitle = sendBlocked
    ? collectableSendReadyMessage(sendReady.reason)
    : 'Send item'
  const detailRows: CollectableTrait[] = [
    ...(item.app ? [{ name: 'App', value: item.app }] : []),
    ...(item.type ? [{ name: 'Type', value: item.type }] : []),
    ...(item.subType ? [{ name: 'Subtype', value: item.subType }] : []),
    ...(item.mimeType ? [{ name: 'MIME', value: item.mimeType }] : []),
    ...item.extras,
  ]

  const startSend = () => {
    if (sending || item.covenantLocked || sendBlocked) return
    playWalletSound('soft')
    openSendCollectable(item.outpoint)
  }

  const paintedImg = () => mediaRef.current?.querySelector('img') ?? null

  // The media helpers toast their own outcome; the chart only tracks the lifecycle.
  const copyImage = () => {
    const url = item.imageUrl
    if (!url) return
    void action.run('copy', async () => {
      await copyCollectableImage({
        url,
        mimeHint: item.mimeType,
        paintedImg: paintedImg(),
      })
    })
  }

  const saveImage = () => {
    const url = item.imageUrl
    if (!url) return
    void action.run('save', async () => {
      await saveCollectableImage({
        url,
        name: item.name,
        mimeHint: item.mimeType,
        paintedImg: paintedImg(),
      })
    })
  }

  const saveModel = () => {
    const url = item.imageUrl
    if (!url) return
    void action.run('save', async () => {
      await saveCollectableModel({
        url,
        name: item.name,
        mimeType: item.mimeType,
      })
    })
  }

  const startAbandon = () => {
    if (sending) return
    playWalletSound('soft')
    void action
      .run('abandon', async () => {
        await abandonCollectable(item.outpoint)
      })
      .then((outcome) => {
        if (outcome.ok) clearNavChild()
        else if (outcome.error !== null) toastError(outcome.error)
      })
  }

  useDetailActionDock(
    item.covenantLocked
      ? {
          ariaLabel: 'Collectable actions',
          primary: {
            label: abandoning ? 'Removing…' : 'Remove from wallet',
            shortLabel: abandoning ? 'Removing…' : 'Remove',
            onClick: startAbandon,
            disabled: action.busy,
            tone: 'primary',
          },
        }
      : {
          ariaLabel: 'Collectable actions',
          tertiary: {
            label: burning ? 'Burning…' : 'Burn item',
            shortLabel: burning ? 'Burning…' : 'Burn',
            onClick: () => {
              if (burning) return
              playWalletSound('soft')
              openBurnCollectable(item.outpoint)
            },
            disabled: sending,
            tone: 'danger',
            icon: <FireIcon size={18} />,
          },
          secondary: item.imageUrl
            ? {
                label: action.running('save')
                  ? 'Saving…'
                  : isModel
                    ? 'Save model'
                    : 'Save image',
                shortLabel: action.running('save') ? 'Saving…' : 'Save',
                onClick: isModel ? saveModel : saveImage,
                disabled: action.busy,
                icon: <DownloadIcon size={18} />,
                tone: 'secondary',
              }
            : undefined,
          primary: {
            label:
              sending && !burning
                ? `${inFlight ?? 'Sending'}…`
                : 'Send item',
            shortLabel: sending && !burning ? 'Sending…' : 'Send',
            onClick: startSend,
            disabled: sending || sendBlocked,
            tone: 'primary',
            icon: <SendIcon size={18} />,
            title: sendTitle,
          },
        },
  )

  const authenticity = authenticityView(item, verification)
  const history = itemHistory(item, listActivityFeed(200))

  return (
    <div
      className="nav-child-panel collectable-details"
      data-aeon-scope="collectable-details"
      data-aeon-state={sending ? 'sending' : 'ready'}
      data-sending={sending ? 'true' : undefined}
    >
      <div className={`collectable-details-hero${isModel ? ' is-model' : ''}`}>
        <div
          className={
            isModel
              ? 'collectable-model-stage'
              : 'collectable-media collectable-media-md'
          }
          ref={mediaRef}
        >
          {isModel ? (
            <DeferredModelViewer key={item.imageUrl} src={item.imageUrl} alt={item.name} />
          ) : (
            <DeferredImage
              src={item.imageUrl}
              alt={item.name}
              width={96}
              height={96}
              skeletonWidth={96}
              skeletonHeight={96}
              skeletonRadius={10}
              skeletonClassName="skeleton-qr"
              decoding="async"
              retainDecoded
              fallback={
                <span className="collectable-media-fallback" aria-hidden>
                  <CollectablesIcon size={40} />
                </span>
              }
            />
          )}
          <CollectableSendingMark sending={sending} verb={inFlightVerb(item.outpoint) ?? 'Sending'} />
        </div>
        <div className="collectable-details-copy">
          <h3 className="collectable-details-name">{item.name}</h3>
          {issuerView ? (
            <IssuerIdentityMark view={issuerView} className="detail-issuer-mark" />
          ) : null}
          {item.app ? <p className="collectable-details-app">{item.app}</p> : null}
          <p
            className={`collectable-authenticity collectable-authenticity-${authenticity.tone}`}
            title={authenticity.title}
          >
            {authenticity.tone === 'verifying' ? (
              <span className="collectable-authenticity-busy">
                <LoadingSpinner size="sm" />
                {authenticity.label}
              </span>
            ) : (
              authenticity.label
            )}
          </p>
          {item.covenantLocked ? (
            <p className="collectable-details-app">
              Stuck covenant tip (legacy). It cannot be sent. Remove it
              from this wallet — the sat stays locked on chain.
            </p>
          ) : sendBlocked ? (
            <p
              className="collectable-details-app"
              data-aeon-part="send-blocked-reason"
              role="status"
            >
              {sendTitle}
            </p>
          ) : null}
          {!isModel && item.imageUrl ? (
            <div className="collectable-details-media-actions">
              <Button.Root variant="ghost"
                className="btn btn-ghost btn-icon"
                onClick={copyImage}
                disabled={action.busy}
                aria-busy={action.running('copy') || undefined}
                data-aeon-part="copy-image"
                data-aeon-state={action.stateAttr}
              >
                <CopyIcon size={14} />
                {action.running('copy') ? 'Copying…' : 'Copy image'}
              </Button.Root>
            </div>
          ) : null}
        </div>
      </div>

      <TraitStrip title="Traits" traits={item.traits} />
      <TraitStrip title="Details" traits={detailRows} />

      <dl className="collectable-details-meta">
        {issuerView ? (
          <MetaRow
            label={issuerView.issuerAttested ? 'Issuer' : 'Issuer claim'}
            value={issuerView.identityKey}
            onCopy={() => void copy('issuer key', issuerView.identityKey)}
          />
        ) : null}
        {profileIdRow ? (
          <MetaRow
            label={profileIdRow.state === 'verified' ? 'Profile ID' : 'Profile ID (unconfirmed)'}
            value={profileIdRow.id}
            onCopy={() => void copy('profile ID', profileIdRow.id)}
          />
        ) : null}
        {issuerView?.profile ? (
          <>
            <dt>Verification</dt>
            <dd className="detail-issuer-trust" data-aeon-part="issuer-trust" data-aeon-state={issuerViewState(issuerView)}>
              {issuerTrustNote(issuerView)}
            </dd>
          </>
        ) : null}
        {item.collectionId ? (
          <MetaRow
            label="Collection"
            value={item.collectionId}
            onCopy={() => void copy('collection', item.collectionId!)}
          />
        ) : null}
        <MetaRow
          label="ID tag"
          value={`origin:${item.origin.replace('.', '_')}`}
          onCopy={() => void copy('ID tag', `origin:${item.origin.replace('.', '_')}`)}
        />
        <MetaRow
          label="Origin"
          value={item.origin}
          onCopy={() => void copy('origin', item.origin)}
        />
        <MetaRow
          label="Outpoint"
          value={item.outpoint}
          onCopy={() => void copy('outpoint', item.outpoint)}
        />
      </dl>

      {history.length > 0 ? <AssetHistoryList events={history} /> : null}
    </div>
  )
}
