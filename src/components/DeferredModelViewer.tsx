import { Button } from '@aeon-ui/react'
import { createElement, useEffect, useRef } from 'react'
import { useMachine } from '@xstate/react'
import type { ModelViewerElement } from '@google/model-viewer'
import { modelViewerMachine } from '../machines/modelViewerMachine'
import { Skeleton } from './Skeleton'

type Props = {
  src: string
  alt: string
}

const MODEL_LOAD_TIMEOUT_MS = 30_000

/**
 * Interactive GLB / GLTF viewer that follows the app-wide deferred-media rule.
 *
 * The custom element stays mounted under the skeleton so importing the renderer,
 * fetching the body and decoding textures can proceed. It is revealed only
 * after the load event has had two animation frames to paint its first frame.
 */
export function DeferredModelViewer({ src, alt }: Props) {
  const [snapshot, send] = useMachine(modelViewerMachine)
  const modelRef = useRef<ModelViewerElement | null>(null)
  const attempt = snapshot.context.attempt

  useEffect(() => {
    const model = modelRef.current
    if (!model) return
    let cancelled = false
    let firstFrame = 0
    let timeout = 0

    const fail = (message: string) => {
      if (!cancelled) send({ type: 'FAIL', error: message })
    }
    const onLoad = () => {
      window.clearTimeout(timeout)
      firstFrame = window.requestAnimationFrame(() => {
        firstFrame = window.requestAnimationFrame(() => {
          if (!cancelled) send({ type: 'READY' })
        })
      })
    }
    const onError = (event: Event) => {
      const detail = (event as CustomEvent<{ type?: string }>).detail
      fail(detail?.type ? `Couldn’t render this model (${detail.type})` : 'Couldn’t render this model')
    }

    model.addEventListener('load', onLoad)
    model.addEventListener('error', onError)

    void import('@google/model-viewer').catch((error) => {
      fail(error instanceof Error ? error.message : '3D renderer unavailable')
    })

    timeout = window.setTimeout(
      () => fail('The 3D model took too long to load'),
      MODEL_LOAD_TIMEOUT_MS,
    )
    return () => {
      cancelled = true
      window.clearTimeout(timeout)
      if (firstFrame) window.cancelAnimationFrame(firstFrame)
      model.removeEventListener('load', onLoad)
      model.removeEventListener('error', onError)
    }
  }, [attempt, send, src])

  const state = snapshot.matches('ready')
    ? 'ready'
    : snapshot.matches('failed')
      ? 'failed'
      : 'loading'

  const resetView = () => {
    const model = modelRef.current as (ModelViewerElement & {
      resetTurntableRotation?: (theta?: number) => void
      jumpCameraToGoal?: () => void
    }) | null
    if (!model) return
    model.cameraOrbit = '26deg 74deg auto'
    model.cameraTarget = 'auto auto auto'
    model.fieldOfView = '30deg'
    model.resetTurntableRotation?.(0)
    model.jumpCameraToGoal?.()
  }

  return (
    <div className="collectable-model-viewer" data-aeon-scope="model-viewer" data-aeon-state={state}>
      {snapshot.matches('loading') ? (
        <div className="collectable-model-loading" role="status" aria-live="polite">
          <Skeleton
            className="collectable-model-skeleton"
            width="100%"
            height="100%"
            radius={0}
          />
          <span className="collectable-model-loading-pill">
            <span className="collectable-model-loading-dot" aria-hidden="true" />
            Loading 3D model…
          </span>
        </div>
      ) : null}
      {snapshot.matches('failed') ? (
        <div className="collectable-model-fallback" role="alert">
          <div className="collectable-model-fallback-card">
            <strong>3D preview unavailable</strong>
            <span>{snapshot.context.error}</span>
            <Button.Root
              variant="ghost"
              className="btn btn-ghost collectable-model-retry"
              onClick={() => send({ type: 'RETRY' })}
            >
              <Button.Label>Try again</Button.Label>
            </Button.Root>
          </div>
        </div>
      ) : null}
      {createElement('model-viewer', {
        key: `${src}:${attempt}`,
        ref: modelRef,
        class: 'collectable-model-element',
        src,
        alt,
        loading: 'eager',
        reveal: 'auto',
        'camera-controls': '',
        'auto-rotate': '',
        'auto-rotate-delay': '1400',
        'rotation-per-second': '12deg',
        'interaction-prompt': 'none',
        'environment-image': 'neutral',
        exposure: '1.15',
        'shadow-intensity': '1.05',
        'shadow-softness': '0.85',
        'tone-mapping': 'aces',
        autoplay: '',
        'interpolation-decay': '220',
        'field-of-view': '30deg',
        'min-field-of-view': '16deg',
        'max-field-of-view': '48deg',
        'camera-orbit': '26deg 74deg auto',
        'min-camera-orbit': 'auto auto 40%',
        'max-camera-orbit': 'auto auto 240%',
        onDoubleClick: resetView,
        tabIndex: snapshot.matches('ready') ? 0 : -1,
        'aria-hidden': snapshot.matches('ready') ? undefined : 'true',
      })}
      {snapshot.matches('ready') ? (
        <div className="collectable-model-hud">
          <span className="collectable-model-hint">Drag · Scroll · 2× click reset</span>
          <button
            type="button"
            className="collectable-model-reset"
            onClick={resetView}
            aria-label="Reset 3D view"
            title="Reset view"
          >
            Reset
          </button>
        </div>
      ) : null}
    </div>
  )
}
