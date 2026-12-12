import { PrivateKey } from '@bsv/sdk'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { fakeRtc, type FakePeerConnection } from './fakeRtc.fixture'

const store = new Map<string, string>()
vi.mock('../durableStorage', () => ({
  durableGetItem: (key: string) => store.get(key) ?? null,
  durableSetItem: (key: string, value: string) => {
    store.set(key, value)
    return true
  },
  durableRemoveItem: (key: string) => {
    store.delete(key)
  },
}))

import { writeCallSettings } from '../calls/callSettings'
import {
  directSessionIceServers,
  directSessionRtcConfig,
  readDirectSessionPrivacySettings,
  writeDirectSessionPrivacySettings,
} from './privacySettings'
import { receiveDirectPayments } from './payments'
import { createSessionTable } from './session'

describe('directSession TURN/relay-only WebRTC privacy mode', () => {
  beforeEach(() => {
    store.clear()
  })

  afterEach(() => {
    vi.restoreAllMocks()
  })

  it('uses STUN by default and appends TURN when configured', () => {
    expect(readDirectSessionPrivacySettings()).toEqual({ relayOnly: false, relay: null })
    expect(directSessionIceServers().every((s) => String(s.urls).startsWith('stun:'))).toBe(true)

    writeDirectSessionPrivacySettings({
      relay: { urls: ['turns:relay.example:5349'], username: 'u', credential: 'c' },
    })
    const servers = directSessionIceServers()
    expect(servers.some((s) => String(s.urls).startsWith('stun:'))).toBe(true)
    expect(servers.at(-1)).toEqual({ urls: ['turns:relay.example:5349'], username: 'u', credential: 'c' })
  })

  it('omits all STUN servers and forces iceTransportPolicy=relay when relayOnly is enabled with TURN', () => {
    writeDirectSessionPrivacySettings({
      relayOnly: true,
      relay: { urls: ['turns:relay.example:5349'], username: 'u', credential: 'c' },
    })
    const servers = directSessionIceServers()
    expect(servers).toEqual([{ urls: ['turns:relay.example:5349'], username: 'u', credential: 'c' }])
    expect(servers.some((s) => String(s.urls).includes('stun:'))).toBe(false)

    const created: FakePeerConnection[] = []
    const cfg = directSessionRtcConfig(fakeRtc(created))
    expect(cfg.blocked).toBe(false)
    expect(cfg.relayOnly).toBe(true)
    new cfg.RTCPeerConnection!({ iceServers: [{ urls: 'stun:should-be-stripped:3478' }] })
    expect(created).toHaveLength(1)
    expect(created[0]!.config?.iceTransportPolicy).toBe('relay')
    expect(created[0]!.config?.iceServers).toEqual(servers)
  })

  it('reuses Call TURN relay when relayOnly is enabled without a separate directSession relay', () => {
    writeCallSettings({ relay: { urls: ['turn:calls-turn.example:3478'], username: 'cu', credential: 'cc' } })
    writeDirectSessionPrivacySettings({ relayOnly: true, relay: null })
    const servers = directSessionIceServers()
    expect(servers).toEqual([{ urls: ['turn:calls-turn.example:3478'], username: 'cu', credential: 'cc' }])
  })

  it('fails closed to messagebox (zero RTCPeerConnection) when relayOnly has no TURN relay', async () => {
    writeDirectSessionPrivacySettings({ relayOnly: true, relay: null })
    const rootA = PrivateKey.fromRandom()
    const rootB = PrivateKey.fromRandom()
    const peers: FakePeerConnection[] = []
    const table = createSessionTable('test-relay-only')
    table.setIdentity({
      rootKeyHex: rootA.toHex(),
      identityKey: rootA.toPublicKey().toString(),
      device: 'dev-a',
      chain: 'main',
    })
    table.installRtc(fakeRtc(peers))
    table.installSignalSender(async () => {})
    table.installOfferPolicy(() => true)

    expect(await table.request(rootB.toPublicKey().toString())).toBe(false)
    expect(await table.deliver({ recipientIdentityKey: rootB.toPublicKey().toString(), body: 'hi' })).toBe('box')
    expect(peers).toHaveLength(0)

    // receiveDirectPayments also fails closed without opening any RTCPeerConnection.
    const payPeers: FakePeerConnection[] = []
    const stop = await receiveDirectPayments({
      rootKeyHex: rootA.toHex(),
      chain: 'main',
      io: {
        list: async () => [],
        acknowledge: async () => {},
        send: async () => {},
      },
      take: async () => ({ accept: false, reason: 'unused' }),
      rtc: fakeRtc(payPeers),
    })
    await stop()
    expect(payPeers).toHaveLength(0)
  })

  it('enforces iceTransportPolicy=relay on RTCPeerConnection created by directSession/session.ts', async () => {
    writeDirectSessionPrivacySettings({
      relayOnly: true,
      relay: { urls: ['turns:relay.example:5349'], username: 'u', credential: 'c' },
    })
    const rootA = PrivateKey.fromRandom()
    const rootB = PrivateKey.fromRandom()
    const peers: FakePeerConnection[] = []
    const table = createSessionTable('test-relay-active')
    table.setIdentity({
      rootKeyHex: rootA.toHex(),
      identityKey: rootA.toPublicKey().toString(),
      device: 'dev-a',
      chain: 'main',
    })
    table.installRtc(fakeRtc(peers))
    table.installSignalSender(async () => {})
    table.installOfferPolicy(() => true)

    expect(await table.request(rootB.toPublicKey().toString())).toBe(true)
    expect(peers).toHaveLength(1)
    expect(peers[0]!.config?.iceTransportPolicy).toBe('relay')
    expect(peers[0]!.config?.iceServers).toEqual([
      { urls: ['turns:relay.example:5349'], username: 'u', credential: 'c' },
    ])
    table.reset()
  })
})
