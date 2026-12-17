import type { WalletInterface } from '@bsv/sdk'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { handleBrc100Request } from './brc100Handler'
import { claimCloudHandlePayload } from './handleClaim'
import { HandleClaimError } from './handleResolve'
import type { WalletRuntime } from './walletRuntime'

const KEY = `02${'a'.repeat(64)}`
const CHALLENGE = 'c'.repeat(64)
const LEGACY_PROOF = 'd'.repeat(128)

const identityModeState = vi.hoisted(() => ({ mode: 'account' as 'account' | 'pairwise' }))

vi.stubGlobal('window', {})
vi.mock('./permissions', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./permissions')>()),
  gateOriginAccess: vi.fn(async () => 'allow' as const),
  connectedAppChannel: () => null,
  getAppIdentityMode: () => identityModeState.mode,
}))
vi.mock('./walletRuntime', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./walletRuntime')>()),
  runtimeIsCurrent: () => true,
}))
vi.mock('./session', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./session')>()),
  getActiveWallet: () => ({ identityKey: KEY, rootKeyHex: '0'.repeat(62) + '0b' }),
}))
vi.mock('./handleClaim', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./handleClaim')>()),
  claimCloudHandlePayload: vi.fn(async ({ handle }: { handle: string }) => ({
    handle,
    display: `@${handle}@brc-cloud.bcryderman.workers.dev`,
    identityKey: KEY,
    claimedAt: 1,
    certificate: { type: 'XgCFdUfxEcI+3xtDjsIuSAjMl5EwzCUjsQc45ds1lC8=', subject: KEY, signature: '3044' },
  })),
}))

function runtime(): WalletRuntime {
  return {
    runtimeId: 'live',
    signal: new AbortController().signal,
    instance: { wallet: {} as WalletInterface, identityKey: KEY },
  } as unknown as WalletRuntime
}

function callClaim(body: unknown, host = 'handcash.io') {
  return handleBrc100Request(
    {
      method: 'POST',
      path: '/claimCloudHandle',
      headers: { originator: host, origin: `https://${host}` },
      body: JSON.stringify(body),
      request_id: 19,
    },
    runtime(),
  )
}

beforeEach(() => {
  identityModeState.mode = 'account'
  vi.mocked(claimCloudHandlePayload).mockClear()
})

describe('claimCloudHandle over the BRC-100 bridge', () => {
  it('forwards handle, challenge, legacyProof, and expectedIdentityKey for HandCash origins', async () => {
    const res = await callClaim({
      handle: 'alice',
      challenge: CHALLENGE,
      legacyProof: LEGACY_PROOF,
      expectedIdentityKey: KEY,
    })
    expect(res.status).toBe(200)
    expect(claimCloudHandlePayload).toHaveBeenCalledWith({
      handle: 'alice',
      challenge: CHALLENGE,
      legacyProof: LEGACY_PROOF,
      expectedIdentityKey: KEY,
    })
  })

  it('refuses non-HandCash origins with 403 MIGRATION_ORIGIN_DENIED', async () => {
    const res = await callClaim({ handle: 'alice', challenge: CHALLENGE, legacyProof: LEGACY_PROOF }, 'app.example.com')
    expect(res.status).toBe(403)
    expect(JSON.parse(res.body)).toMatchObject({ status: 'error', code: 'MIGRATION_ORIGIN_DENIED' })
    expect(claimCloudHandlePayload).not.toHaveBeenCalled()
  })

  it('refuses pairwise-connected apps with 403 PAIRWISE_IDENTITY_NOT_ALLOWED', async () => {
    identityModeState.mode = 'pairwise'
    const res = await callClaim({ handle: 'alice', challenge: CHALLENGE, legacyProof: LEGACY_PROOF }, 'handcash.io')
    expect(res.status).toBe(403)
    expect(JSON.parse(res.body)).toMatchObject({ status: 'error', code: 'PAIRWISE_IDENTITY_NOT_ALLOWED' })
    expect(claimCloudHandlePayload).not.toHaveBeenCalled()
  })

  it.each([
    [400, 'challenge-required', undefined],
    [401, 'legacy-proof-invalid', undefined],
    [404, 'legacy-handle-not-found', undefined],
    [409, 'handle-reserved', 'legacy-mongo'],
    [409, 'IDENTITY_MISMATCH', undefined],
    [429, 'rate-limit', undefined],
    [503, 'legacy-pki-unavailable', undefined],
  ] as const)('propagates HandleClaimError (%i %s) instead of mapping to INSUFFICIENT_OR_STALE_FUNDS', async (status, code, reason) => {
    vi.mocked(claimCloudHandlePayload).mockRejectedValueOnce(
      new HandleClaimError(`Handle claim failed (${status}): ${code}`, status, code, reason),
    )
    const res = await callClaim({ handle: 'alice', challenge: CHALLENGE, legacyProof: LEGACY_PROOF })
    expect(res.status).toBe(status)
    expect(JSON.parse(res.body)).toMatchObject({
      status: 'error',
      code,
      ...(reason ? { reason } : {}),
    })
  })
})
