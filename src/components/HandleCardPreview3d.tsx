import { useEffect, useState } from 'react'
import { handleCardGlbUrl } from '../wallet/bnt/handleCard'
import { normalizeHandleName } from '../wallet/handleFormat'
import { DeferredModelViewer } from './DeferredModelViewer'

type Props = {
  handle: string
  identityKey?: string
  modelUrl?: string
  compact?: boolean
  debounceMs?: number
}

/**
 * Live interactive 3D preview of the buyer's `$handle` IPT identity key card
 * fetched directly from BRC-CLOUD (`/v1/handle-market/card.glb`).
 */
export function HandleCardPreview3d({
  handle,
  identityKey,
  modelUrl,
  compact = false,
  debounceMs = 260,
}: Props) {
  const clean = normalizeHandleName(handle) || 'yourname'
  const [settledHandle, setSettledHandle] = useState(clean)

  useEffect(() => {
    if (modelUrl || debounceMs <= 0) {
      setSettledHandle(clean)
      return
    }
    const timer = window.setTimeout(() => setSettledHandle(clean), debounceMs)
    return () => window.clearTimeout(timer)
  }, [clean, modelUrl, debounceMs])

  const src = modelUrl || handleCardGlbUrl(settledHandle, identityKey)
  const display = `$${settledHandle}`

  return (
    <div
      className={compact ? 'handle-card-preview-3d handle-card-preview-3d-compact' : 'handle-card-preview-3d'}
      data-aeon-scope="handle-card-preview"
      data-aeon-state={clean === settledHandle ? 'ready' : 'debouncing'}
    >
      <div className="handle-card-preview-head">
        <span className="handle-card-preview-title">3D handle IPT preview</span>
        <strong className="mono">{display}</strong>
      </div>
      <div className="handle-card-preview-stage">
        <DeferredModelViewer
          key={src}
          src={src}
          alt={`${display} 3D identity key card`}
        />
      </div>
      <p className="handle-card-preview-note">
        This 3D GLB card and its image are embedded on-chain in your minted handle IPT NFT.
      </p>
    </div>
  )
}
