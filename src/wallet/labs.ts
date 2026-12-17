import { storageRegistry } from '../storage/registry'
import { durableGetItem, durableSetItem } from './durableStorage'

/**
 * Settings → Labs. Unfinished or riskier features stay off until the user
 * turns them on on this device. Unknown or unreadable state reads as off, and
 * a wallet wipe clears the record, so every flag returns to off.
 */
export type LabFeatureId =
  | 'localHandCashHosts'
  | 'arcUsdc'
  | 'solana'
  | 'p2pChatCalls'
  | 'inAppBrowser'
  | 'p2pAtomicSwaps'
  | 'developerTools'

export type LabFeature = {
  id: LabFeatureId
  label: string
  description: string
}

export const LAB_FEATURES: readonly LabFeature[] = [
  {
    id: 'localHandCashHosts',
    label: 'Local HandCash hosts',
    description:
      'Treat pages on localhost as HandCash sites for migrate, handle claim and market listing. For local testing only.',
  },
  {
    id: 'arcUsdc',
    label: 'Wrap USDC (Arc)',
    description:
      'Experimental: wrap USDC on Arc onto BSV claim units (not Ethereum or other networks). Holding, send and receive do not need this. Off by default; lab wrap credits a local claim ledger (live Arc payout still unfinished).',
  },
  {
    id: 'solana',
    label: 'Solana & SPL tokens',
    description:
      'Experimental: hold, send and receive SOL and SPL tokens with per-account Ed25519 keys over a direct Solana RPC (never routed through HandCash servers).',
  },
  {
    id: 'p2pChatCalls',
    label: 'P2P chat & calls',
    description:
      'Experimental: encrypted peer-to-peer messaging and call signaling over BRC-33/78. Off by default; Friends and peer payments stay in core.',
  },
  {
    id: 'inAppBrowser',
    label: 'In-app browser',
    description:
      'Experimental: open connected apps and web links inside HandCash’s isolated in-app browser instead of your system browser.',
  },
  {
    id: 'p2pAtomicSwaps',
    label: 'P2P atomic swaps',
    description:
      'Experimental: direct wallet-to-wallet HTLC swap offer book and standing offers. Standard Exolix swaps stay in core.',
  },
  {
    id: 'developerTools',
    label: 'Developer tools',
    description:
      'Internal diagnostics: live statechart inspector and signed chart apps in Settings.',
  },
]

type LabState = Partial<Record<LabFeatureId, boolean>>
type Listener = (state: Readonly<LabState>) => void

const KEY = storageRegistry.labs.key
const listeners = new Set<Listener>()

function read(): LabState {
  try {
    const raw = durableGetItem(KEY)
    if (!raw) return {}
    const parsed = JSON.parse(raw) as unknown
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return {}
    const state: LabState = {}
    for (const { id } of LAB_FEATURES) {
      if ((parsed as Record<string, unknown>)[id] === true) state[id] = true
    }
    return state
  } catch {
    return {}
  }
}

export function isLabEnabled(id: LabFeatureId): boolean {
  return read()[id] === true
}

export function setLabEnabled(id: LabFeatureId, enabled: boolean): void {
  const next: LabState = { ...read(), [id]: enabled }
  if (!enabled) delete next[id]
  durableSetItem(KEY, JSON.stringify(next))
  console.info(`[labs] ${id} ${enabled ? 'on' : 'off'}`)
  for (const listener of listeners) listener(next)
}

/**
 * Whether a localhost page may act as a HandCash host. Any local process can
 * serve localhost, so a shipped wallet trusts it only when the user opts in.
 */
export function trustsLocalHandCashHosts(): boolean {
  return Boolean(import.meta.env?.DEV) || isLabEnabled('localHandCashHosts')
}

export function subscribeLabs(listener: Listener): () => void {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}
