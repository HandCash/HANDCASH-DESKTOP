import { beforeEach, describe, expect, it, vi } from 'vitest'
import { KeyDeriver, PrivateKey, Utils } from '@bsv/sdk'
import {
  encodeAppIdentityCertHeader,
  issueAppAuthChallenge,
  resolveAppAuthSession,
  revokeAppAuthSessions,
  signAppAuthHandshake,
  signAppIdentityCertificate,
  verifyAppAuthHandshake,
  verifyAppIdentityCertificate,
  appCertPreimage,
} from './appIdentityCert'
import {
  bridgeCallerPrincipal,
  resolveBridgeCaller,
} from './bridgeOrigin'
import {
  HANDCASH_TRUST_ROOT_KEY_ID,
  HANDCASH_TRUST_ROOT_PROTOCOL,
} from './handcashTrustRoot'
import { isAuthorizedMigrationCaller } from './migration'
import { isAuthorizedHandleClaimCaller } from './handleClaim'
import { bounceRefundUrl } from './bounceContinuation'
import { summarizeAction } from './permissions'
import { appDisplayName, normalizeAppHost } from './appIdentity'

function signBrc3Der(rootPrivateKeyHex: string, preimage: string): string {
  const root = PrivateKey.fromHex(rootPrivateKeyHex)
  const derived = new KeyDeriver(root).derivePrivateKey(
    [HANDCASH_TRUST_ROOT_PROTOCOL[0], HANDCASH_TRUST_ROOT_PROTOCOL[1]],
    HANDCASH_TRUST_ROOT_KEY_ID,
    'anyone',
  )
  return derived.sign(Utils.toArray(preimage, 'utf8')).toDER('hex') as string
}

describe('hybrid identity-first app auth', () => {
  beforeEach(() => {
    revokeAppAuthSessions()
  })

  it('verifies creator-signed origin-bound cert and blocks cross-site or missing-origin replay', () => {
    const creator = PrivateKey.fromRandom()
    const appKey = creator.toPublicKey().toString().toLowerCase()
    const hcRoot = PrivateKey.fromRandom()
    const hcRootKey = hcRoot.toPublicKey().toString().toLowerCase()
    const now = 1_760_000_000_000

    const cert = signAppIdentityCertificate(creator.toHex(), {
      v: 1,
      appKey,
      name: 'Indie Arena',
      origins: ['https://arena.example', 'https://preview-42.arena.example'],
      // Creator self-signed cert trying to claim first-party privilege must have capabilities stripped.
      capabilities: ['migration', 'handle-claim'],
      issuedAt: now - 1_000,
      expiresAt: now + 60_000,
      serialNumber: 'creator-ser-1',
    })

    const header = encodeAppIdentityCertHeader(cert)
    const callerA = resolveBridgeCaller(
      { origin: 'https://arena.example', 'x-handcash-app-cert': header },
      { now, trustedCertifiers: [hcRootKey] },
    )
    const callerB = resolveBridgeCaller(
      { origin: 'https://preview-42.arena.example', 'x-handcash-app-cert': header },
      { now, trustedCertifiers: [hcRootKey] },
    )

    expect(callerA.kind).toBe('app')
    expect(callerB.kind).toBe('app')
    if (callerA.kind === 'app' && callerB.kind === 'app') {
      expect(bridgeCallerPrincipal(callerA)).toBe(`app:${appKey}`)
      expect(bridgeCallerPrincipal(callerB)).toBe(`app:${appKey}`)
      expect(callerA.identity?.tier).toBe('certified-app')
      expect(callerA.identity?.capabilities).toEqual([])
      expect(isAuthorizedMigrationCaller(callerA.host, callerA.identity)).toBe(false)
      expect(isAuthorizedHandleClaimCaller(callerA.host, callerA.identity)).toBe(false)
      expect(bounceRefundUrl(callerA.host, callerA.identity)).toBeNull()
    }

    // Replaying the cert on another site fails closed.
    const replayed = resolveBridgeCaller(
      { origin: 'https://evil.example', 'x-handcash-app-cert': header },
      { now, trustedCertifiers: [hcRootKey] },
    )
    expect(replayed.kind).toBe('refuse')
    if (replayed.kind === 'refuse') {
      expect(replayed.reason).toBe('invalid-app-cert')
      expect(replayed.authReason).toBe('origin-mismatch')
    }

    // Replaying without a browser Origin (Originator only) fails closed.
    const noOrigin = resolveBridgeCaller(
      { originator: 'arena.example', 'x-handcash-app-cert': header },
      { now, trustedCertifiers: [hcRootKey] },
    )
    expect(noOrigin.kind).toBe('refuse')
    if (noOrigin.kind === 'refuse') {
      expect(noOrigin.authReason).toBe('origin-required')
    }
  })

  it('rejects wildcard origins, expired certs, and revoked serials', () => {
    const creator = PrivateKey.fromRandom()
    const appKey = creator.toPublicKey().toString().toLowerCase()
    const now = 1_760_000_000_000

    const wildcardCert = signAppIdentityCertificate(creator.toHex(), {
      v: 1,
      appKey,
      name: 'Wildcard App',
      origins: ['https://*.pages.dev'],
      issuedAt: now - 1_000,
      expiresAt: now + 60_000,
      serialNumber: 'wild-1',
    })
    expect(
      verifyAppIdentityCertificate(wildcardCert, { browserOrigin: 'https://foo.pages.dev', now }),
    ).toEqual({ kind: 'refuse', reason: 'wildcard-origin-forbidden' })

    const expiredCert = signAppIdentityCertificate(creator.toHex(), {
      v: 1,
      appKey,
      name: 'Old App',
      origins: ['https://old.example'],
      issuedAt: now - 120_000,
      expiresAt: now - 1_000,
      serialNumber: 'exp-1',
    })
    expect(
      verifyAppIdentityCertificate(expiredCert, { browserOrigin: 'https://old.example', now }),
    ).toEqual({ kind: 'refuse', reason: 'expired' })

    const validCert = signAppIdentityCertificate(creator.toHex(), {
      v: 1,
      appKey,
      name: 'Revoked App',
      origins: ['https://rev.example'],
      issuedAt: now - 1_000,
      expiresAt: now + 60_000,
      serialNumber: 'rev-42',
    })
    expect(
      verifyAppIdentityCertificate(validCert, {
        browserOrigin: 'https://rev.example',
        now,
        revokedSerials: new Set(['rev-42']),
      }),
    ).toEqual({ kind: 'refuse', reason: 'revoked' })
  })

  it('honors HandCash-signed first-party certs (both compact and BRC-3 Vault Account DER) on any domain', () => {
    const hcRoot = PrivateKey.fromRandom()
    const hcRootKey = hcRoot.toPublicKey().toString().toLowerCase()
    const app = PrivateKey.fromRandom()
    const appKey = app.toPublicKey().toString().toLowerCase()
    const now = 1_760_000_000_000

    const payload = {
      v: 1 as const,
      appKey,
      name: 'HandCash Next',
      origins: ['https://next-migrate.handcash.dev'],
      capabilities: ['migration', 'handle-claim', 'tx-bounce'],
      issuedAt: now - 1_000,
      expiresAt: now + 86_400_000,
      serialNumber: 'hc-first-party-1',
      certifier: hcRootKey,
    }
    const brc3Cert = {
      ...payload,
      signature: signBrc3Der(hcRoot.toHex(), appCertPreimage(payload)),
    }

    const caller = resolveBridgeCaller(
      {
        origin: 'https://next-migrate.handcash.dev',
        'x-handcash-app-cert': encodeAppIdentityCertHeader(brc3Cert),
      },
      { now, trustedCertifiers: [hcRootKey] },
    )
    expect(caller.kind).toBe('app')
    if (caller.kind === 'app') {
      expect(caller.identity?.tier).toBe('handcash-first-party')
      expect(isAuthorizedMigrationCaller(caller.host, caller.identity)).toBe(true)
      expect(isAuthorizedHandleClaimCaller(caller.host, caller.identity)).toBe(true)
      expect(bounceRefundUrl(caller.host, caller.identity)).toBe(
        'https://next-migrate.handcash.dev/v1/tx-bounce/refund',
      )
    }
  })

  it('supports single-use live handshake for offline/distributed TOFU apps and blocks cross-origin session theft', () => {
    const game = PrivateKey.fromRandom()
    const now = 1_760_000_000_000

    const { challenge } = issueAppAuthChallenge(undefined, now)
    const { appKey, signature } = signAppAuthHandshake(game.toHex(), challenge)

    const verified = verifyAppAuthHandshake({
      challenge,
      appKey,
      signature,
      name: 'Offline RPG',
      now,
    })
    expect(verified.kind).toBe('verified')
    if (verified.kind !== 'verified') return

    expect(verified.identity.tier).toBe('session-bound')
    expect(verified.identity.principalKey).toBe(`app:${appKey}`)
    expect(normalizeAppHost(verified.identity.principalKey)).toBe(`app:${appKey}`)
    expect(appDisplayName(verified.identity.principalKey, 'Offline RPG')).toBe('Offline RPG')

    // Challenge cannot be replayed.
    const replay = verifyAppAuthHandshake({ challenge, appKey, signature, now })
    expect(replay).toEqual({ kind: 'refuse', reason: 'unknown-challenge' })

    // Session token resolves for native caller without Origin/Originator.
    const nativeCaller = resolveBridgeCaller({ 'x-handcash-app-session': verified.sessionToken }, { now })
    expect(nativeCaller.kind).toBe('app')
    if (nativeCaller.kind === 'app') {
      expect(bridgeCallerPrincipal(nativeCaller)).toBe(`app:${appKey}`)
    }

    // Web page stealing the session token is refused due to origin mismatch.
    const stolen = resolveAppAuthSession(verified.sessionToken, 'https://evil.example', now)
    expect(stolen).toEqual({ kind: 'refuse', reason: 'session-origin-mismatch' })

    // Revoking the app kills its session.
    revokeAppAuthSessions(verified.identity.principalKey)
    expect(resolveAppAuthSession(verified.sessionToken, undefined, now)).toEqual({
      kind: 'refuse',
      reason: 'invalid-session',
    })
  })

  it('grants first-party capabilities when live handshake is signed directly by a trusted HandCash key on any origin', () => {
    const hcAuthority = PrivateKey.fromRandom()
    const hcAuthorityKey = hcAuthority.toPublicKey().toString().toLowerCase()
    const now = 1_760_000_000_000
    const previewOrigin = 'https://preview-migrate.handcash.dev'

    const { challenge } = issueAppAuthChallenge(previewOrigin, now)
    const { appKey, signature } = signAppAuthHandshake(hcAuthority.toHex(), challenge, previewOrigin)

    const verified = verifyAppAuthHandshake({
      challenge,
      appKey,
      signature,
      browserOrigin: previewOrigin,
      now,
      trustedCertifiers: [hcAuthorityKey],
    })
    expect(verified.kind).toBe('verified')
    if (verified.kind !== 'verified') return

    expect(verified.identity.tier).toBe('handcash-first-party')
    expect(verified.identity.name).toBe('HandCash')
    expect(isAuthorizedMigrationCaller(previewOrigin, verified.identity)).toBe(true)
    expect(isAuthorizedHandleClaimCaller(previewOrigin, verified.identity)).toBe(true)

    const caller = resolveBridgeCaller(
      { origin: previewOrigin, 'x-handcash-app-session': verified.sessionToken },
      { now },
    )
    expect(caller.kind).toBe('app')
    if (caller.kind === 'app') {
      expect(isAuthorizedMigrationCaller(caller.host, caller.identity)).toBe(true)
      expect(isAuthorizedHandleClaimCaller(caller.host, caller.identity)).toBe(true)
    }

    // Session token cannot be replayed from another origin.
    expect(
      resolveBridgeCaller(
        { origin: 'https://evil.example', 'x-handcash-app-session': verified.sessionToken },
        { now },
      ),
    ).toMatchObject({ kind: 'refuse', reason: 'invalid-app-auth', authReason: 'session-origin-mismatch' })

    revokeAppAuthSessions(verified.identity.principalKey)
  })

  it('shows item, price, 5% market fee, and net seller payout in market confirmation summaries', () => {
    const listSummary = summarizeAction('createMarketListingAdvert', {
      outpoint: `${'a'.repeat(64)}_0`,
      name: 'Golden Sword',
      priceSats: 100_000,
    })
    expect(listSummary.title).toContain('Golden Sword')
    expect(listSummary.details.join(' | ')).toContain('100,000 sats')
    expect(listSummary.details.join(' | ')).toContain('5%')
    expect(listSummary.details.join(' | ')).toContain('5,000 sats')
    expect(listSummary.details.join(' | ')).toContain('95,000 sats')

    const buySummary = summarizeAction('purchaseMarketListing', {
      listing: {
        outpoint: `${'b'.repeat(64)}_0`,
        name: 'Crystal Shield',
        priceSats: 200_000,
      },
    })
    expect(buySummary.details.join(' | ')).toContain('200,000 sats')
    expect(buySummary.details.join(' | ')).toContain('10,000 sats')
    expect(buySummary.details.join(' | ')).toContain('190,000 sats')
  })
})
