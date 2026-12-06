export type ToastTone = 'neutral' | 'success' | 'error'

export type ToastAction = {
  label: string
  onClick: () => void
}

export type ToastItem = {
  id: string
  title: string
  body?: string
  tone: ToastTone
  action?: ToastAction
  durationMs: number
  createdAt: number
}

type Listener = (items: ToastItem[]) => void

const listeners = new Set<Listener>()
let items: ToastItem[] = []
let seq = 0

function emit() {
  for (const listener of listeners) listener(items)
}

export function getToasts(): ToastItem[] {
  return items
}

export function subscribeToasts(listener: Listener): () => void {
  listeners.add(listener)
  listener(items)
  return () => {
    listeners.delete(listener)
  }
}

export function dismissToast(id: string): void {
  const next = items.filter((t) => t.id !== id)
  if (next.length === items.length) return
  items = next
  emit()
}

export function showToast(input: {
  title: string
  body?: string
  tone?: ToastTone
  action?: ToastAction
  durationMs?: number
}): string {
  const id = `toast-${Date.now()}-${++seq}`
  const tone = input.tone ?? 'neutral'
  // Stay up long enough to read amount + tone (2.5× prior defaults).
  const durationMs =
    input.durationMs ?? (tone === 'error' ? 14_000 : tone === 'success' ? 5500 : 10_500)
  const item: ToastItem = {
    id,
    title: input.title,
    body: input.body,
    tone,
    action: input.action,
    durationMs,
    createdAt: Date.now(),
  }
  // A newer toast supersedes whatever is on screen. Queuing older ones brought
  // a stale toast back when the newer one expired — the wallet could report
  // "Verifying authenticity…" after it had already said "Item verified".
  items = [item]
  emit()
  if (durationMs > 0) {
    const schedule =
      typeof globalThis.setTimeout === 'function'
        ? globalThis.setTimeout.bind(globalThis)
        : null
    schedule?.(() => dismissToast(id), durationMs)
  }
  return id
}

export function toastError(title: string, body?: string, action?: ToastAction): string {
  return showToast({ title, body, tone: 'error', action })
}

export function toastSuccess(title: string, body?: string): string {
  return showToast({ title, body, tone: 'success' })
}

export function toastCopied(what?: string): string {
  return showToast({
    title: what ? `Copied ${what}` : 'Copied',
    tone: 'success',
    durationMs: 4500,
  })
}
