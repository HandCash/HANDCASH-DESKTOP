import { storageRegistry } from '../../storage/registry'
import { durableGetItem, durableSetItem } from '../durableStorage'
import {
  parseRelayUrls,
  readCallSettings,
  type CallRelay,
} from '../calls/callSettings'

/**
 * WebRTC privacy settings for direct sessions (`directSession/session.ts`,
 * `directSession/payments.ts`, and `vaultLink.ts`).
 *
 * By default, WebRTC uses public STUN (`stun.cloudflare.com`, `stun.l.google.com`)
 * plus any optional TURN relay. Enabling `relayOnly` removes all STUN servers
 * and forces `iceTransportPolicy: 'relay'` so peer/NAT IPs are never leaked
 * directly; if no TURN relay is configured while `relayOnly` is enabled, direct
 * WebRTC is blocked (fail-closed) and messaging falls back to BRC-33 messagebox.
 */
export type DirectSessionRelay = CallRelay

export type DirectSessionPrivacySettings = {
  relayOnly: boolean
  relay: DirectSessionRelay | null
}

const STUN: RTCIceServer[] = [
  { urls: 'stun:stun.cloudflare.com:3478' },
  { urls: 'stun:stun.l.google.com:19302' },
]

const listeners = new Set<(s: DirectSessionPrivacySettings) => void>()

function parseRelay(v: unknown): DirectSessionRelay | null {
  if (typeof v !== 'object' || v === null) return null
  const r = v as Record<string, unknown>
  const urls = Array.isArray(r.urls)
    ? r.urls.filter((u): u is string => typeof u === 'string' && /^turns?:/i.test(u.trim()))
    : []
  if (urls.length === 0) return null
  return {
    urls: urls.map((u) => u.trim()),
    ...(typeof r.username === 'string' && r.username ? { username: r.username } : {}),
    ...(typeof r.credential === 'string' && r.credential ? { credential: r.credential } : {}),
  }
}

export function readDirectSessionPrivacySettings(): DirectSessionPrivacySettings {
  try {
    const raw = durableGetItem(storageRegistry.directSessionPrivacy.key)
    const v = raw ? (JSON.parse(raw) as Record<string, unknown>) : {}
    return {
      relayOnly: v.relayOnly === true,
      relay: parseRelay(v.relay),
    }
  } catch {
    return { relayOnly: false, relay: null }
  }
}

/** Update part of the direct-session privacy settings, keeping the rest. */
export function writeDirectSessionPrivacySettings(
  change: Partial<DirectSessionPrivacySettings>,
): void {
  const next = { ...readDirectSessionPrivacySettings(), ...change }
  const clean: DirectSessionPrivacySettings = {
    relayOnly: next.relayOnly === true,
    relay: parseRelay(next.relay),
  }
  durableSetItem(storageRegistry.directSessionPrivacy.key, JSON.stringify(clean))
  for (const listener of listeners) listener(clean)
}

export function subscribeDirectSessionPrivacySettings(
  listener: (s: DirectSessionPrivacySettings) => void,
): () => void {
  listeners.add(listener)
  listener(readDirectSessionPrivacySettings())
  return () => {
    listeners.delete(listener)
  }
}

export { parseRelayUrls }

/**
 * Effective TURN relay: direct-session relay if configured, else shared Call
 * relay from `calls/callSettings.ts` so users do not need to enter TURN twice.
 */
export function effectiveDirectSessionRelay(
  settings: DirectSessionPrivacySettings = readDirectSessionPrivacySettings(),
): DirectSessionRelay | null {
  return settings.relay ?? readCallSettings().relay
}

function toTurnIceServer(relay: DirectSessionRelay): RTCIceServer {
  return {
    urls: relay.urls,
    ...(relay.username ? { username: relay.username } : {}),
    ...(relay.credential ? { credential: relay.credential } : {}),
  }
}

export function directSessionIceServers(
  settings: DirectSessionPrivacySettings = readDirectSessionPrivacySettings(),
): RTCIceServer[] {
  const relay = effectiveDirectSessionRelay(settings)
  if (settings.relayOnly) {
    return relay ? [toTurnIceServer(relay)] : []
  }
  return relay ? [...STUN, toTurnIceServer(relay)] : [...STUN]
}

export type DirectSessionRtcConfig = {
  RTCPeerConnection: typeof RTCPeerConnection | undefined
  iceServers: RTCIceServer[]
  relayOnly: boolean
  /** True when `relayOnly` is enabled without a TURN relay (fail-closed to messagebox). */
  blocked: boolean
}

function wrapRelayOnlyRtc(
  BaseRtc: typeof RTCPeerConnection,
  turnServers: RTCIceServer[],
): typeof RTCPeerConnection {
  return class RelayOnlyPeerConnection extends BaseRtc {
    constructor(configuration?: RTCConfiguration) {
      super({
        ...configuration,
        iceServers: turnServers,
        iceTransportPolicy: 'relay',
      })
    }
  } as unknown as typeof RTCPeerConnection
}

/**
 * Build WebRTC constructor + ICE server list honoring relay-only privacy mode.
 * Wrapping the constructor ensures `iceTransportPolicy: 'relay'` and STUN
 * stripping are enforced even when `@bsv/webrtpay` only forwards `iceServers`.
 */
export function directSessionRtcConfig(
  baseRtc: typeof RTCPeerConnection | undefined,
  settings: DirectSessionPrivacySettings = readDirectSessionPrivacySettings(),
): DirectSessionRtcConfig {
  const iceServers = directSessionIceServers(settings)
  const relayOnly = settings.relayOnly === true
  const blocked = relayOnly && iceServers.length === 0
  if (blocked || !baseRtc) {
    return { RTCPeerConnection: undefined, iceServers, relayOnly, blocked }
  }
  return {
    RTCPeerConnection: relayOnly ? wrapRelayOnlyRtc(baseRtc, iceServers) : baseRtc,
    iceServers,
    relayOnly,
    blocked: false,
  }
}
