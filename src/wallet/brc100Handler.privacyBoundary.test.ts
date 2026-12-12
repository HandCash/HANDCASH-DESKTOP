import { PrivateKey, ProtoWallet, type WalletInterface } from '@bsv/sdk'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import {
  APP_SCOPED_IDENTITY_PROTOCOL,
  WALLET_INTERNAL_SPECOP_IDS,
} from '../contracts/brc100'
import {
  detectPrivateScalarLeak,
  dispatchWalletMethod,
  handleBrc100Request,
  originActionLabel,
  originScopedBasketName,
  pairwiseIdentityKeyId,
} from './brc100Handler'
import {
  allowOrigin,
  allowsBalanceRead,
  cancelPendingPermissions,
  getAppIdentityMode,
  listConnectedApps,
  resolvePermission,
  revokeAllOrigins,
  setAppIdentityMode,
  subscribePermissionRequests,
  type PendingPrompt,
} from './permissions'
import type { WalletRuntime } from './walletRuntime'

vi.stubGlobal('window', {})

const balanceMock = vi.hoisted(() => ({ fetchFastBalanceSats: vi.fn(async () => 42_000) }))

vi.mock('./session', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./session')>()),
  fetchFastBalanceSats: balanceMock.fetchFastBalanceSats,
}))

vi.mock('./walletRuntime', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./walletRuntime')>()),
  runtimeIsCurrent: () => true,
}))

const ROOT_HEX = '77'.repeat(32)
const ROOT_KEY = PrivateKey.fromHex(ROOT_HEX)
const ACCOUNT_IDENTITY_KEY = ROOT_KEY.toPublicKey().toString()

function makeRuntime(overrides: Partial<WalletInterface> = {}): {
  runtime: WalletRuntime
  wallet: Record<string, ReturnType<typeof vi.fn>>
} {
  const proto = new ProtoWallet(ROOT_KEY)
  const wallet = {
    getPublicKey: vi.fn((args: unknown) => proto.getPublicKey(args as never)),
    listActions: vi.fn(async () => ({ totalActions: 0, actions: [] })),
    listOutputs: vi.fn(async () => ({ totalOutputs: 0, outputs: [] })),
    createAction: vi.fn(async () => ({ txid: 'aa'.repeat(32) })),
    internalizeAction: vi.fn(async () => ({ accepted: true })),
    relinquishOutput: vi.fn(async () => ({ relinquished: true })),
    getNetwork: vi.fn(async () => ({ network: 'mainnet' })),
    ...overrides,
  }
  const runtime = {
    runtimeId: 'privacy-boundary-test',
    signal: new AbortController().signal,
    instance: {
      wallet: wallet as unknown as WalletInterface,
      identityKey: ACCOUNT_IDENTITY_KEY,
      rootKeyHex: ROOT_HEX,
      chain: 'main',
    },
  } as unknown as WalletRuntime
  return { runtime, wallet }
}

function post(
  runtime: WalletRuntime,
  method: string,
  host: string,
  body: Record<string, unknown> = {},
  extraHeaders: Record<string, string> = {},
) {
  return handleBrc100Request(
    {
      method: 'POST',
      path: `/${method}`,
      headers: { originator: host, origin: `https://${host}`, ...extraHeaders },
      body: JSON.stringify(body),
      request_id: Math.floor(Math.random() * 100_000) + 1,
    },
    runtime,
  )
}

describe('BRC-100 privacy boundary & app identity isolation', () => {
  beforeEach(() => {
    cancelPendingPermissions()
    revokeAllOrigins()
    balanceMock.fetchFastBalanceSats.mockClear()
  })

  describe('listOutputs & relinquishOutput basket/origin isolation', () => {
    it('blocks default, change, admin, empty, and all 7 wallet-engine specOp baskets/tags', async () => {
      allowOrigin('alpha.example')
      const { runtime, wallet } = makeRuntime()

      for (const basket of ['default', 'change', 'admin-vault', '', ...WALLET_INTERNAL_SPECOP_IDS]) {
        const res = await post(runtime, 'listOutputs', 'alpha.example', { basket })
        expect(res.status, `basket=${basket}`).toBe(403)
        expect(JSON.parse(res.body)).toMatchObject({ code: 'BASKET_ACCESS_DENIED' })
      }

      // Also blocks specOp IDs smuggled in tags
      const tagAttack = await post(runtime, 'listOutputs', 'alpha.example', {
        basket: 'game tokens',
        tags: [WALLET_INTERNAL_SPECOP_IDS[0]],
      })
      expect(tagAttack.status).toBe(403)
      expect(JSON.parse(tagAttack.body)).toMatchObject({ code: 'BASKET_ACCESS_DENIED' })
      expect(wallet.listOutputs).not.toHaveBeenCalled()
    })

    it('namespaces custom app baskets per origin idempotently and refuses cross-origin basket forging', async () => {
      allowOrigin('alpha.example')
      allowOrigin('beta.example')
      const { runtime, wallet } = makeRuntime()

      const alphaScoped = originScopedBasketName('alpha.example', 'todo tokens')
      const betaScoped = originScopedBasketName('beta.example', 'todo tokens')
      expect(alphaScoped.ok).toBe(true)
      expect(betaScoped.ok).toBe(true)
      if (!alphaScoped.ok || !betaScoped.ok) return
      expect(alphaScoped.basket).not.toBe(betaScoped.basket)

      // Allocation idempotency: applying twice to the caller's own prefix returns identical string
      const twice = originScopedBasketName('alpha.example', alphaScoped.basket)
      expect(twice).toEqual(alphaScoped)

      // Alpha reads its own isolated basket
      const alphaRes = await post(runtime, 'listOutputs', 'alpha.example', { basket: 'todo tokens' })
      expect(alphaRes.status).toBe(200)
      expect(wallet.listOutputs).toHaveBeenCalledWith(
        expect.objectContaining({ basket: alphaScoped.basket }),
      )

      // Beta attempting to read Alpha's raw namespaced basket is refused
      const crossRes = await post(runtime, 'listOutputs', 'beta.example', {
        basket: alphaScoped.basket,
      })
      expect(crossRes.status).toBe(403)
      expect(JSON.parse(crossRes.body)).toMatchObject({ code: 'BASKET_ACCESS_DENIED' })
    })

    it('rejects createAction targeting internal/foreign baskets before prompting', async () => {
      allowOrigin('alpha.example')
      const { runtime } = makeRuntime()
      const betaScoped = originScopedBasketName('beta.example', 'game items')
      expect(betaScoped.ok).toBe(true)
      if (!betaScoped.ok) return

      for (const basket of ['default', 'admin-keys', WALLET_INTERNAL_SPECOP_IDS[2], betaScoped.basket]) {
        const res = await post(runtime, 'createAction', 'alpha.example', {
          description: 'bad output basket',
          outputs: [{ satoshis: 100, lockingScript: '51', basket }],
        })
        expect(res.status, `basket=${basket}`).toBe(403)
        expect(JSON.parse(res.body)).toMatchObject({ code: 'BASKET_ACCESS_DENIED' })
      }
    })
  })

  describe('listActions origin isolation', () => {
    it('stamps origin label idempotently on createAction and isolates listActions strictly per origin', async () => {
      allowOrigin('alpha.example')
      allowOrigin('beta.example')
      const alphaTag = originActionLabel('alpha.example')
      const betaTag = originActionLabel('beta.example')
      expect(alphaTag).not.toBe(betaTag)

      const { runtime, wallet } = makeRuntime()
      await dispatchWalletMethod(
        runtime.instance!.wallet,
        'createAction',
        { description: 'play', labels: ['bet', alphaTag], outputs: [{ satoshis: 100, lockingScript: '51', basket: 'game chips' }] },
        'alpha.example',
      )
      const createCall = wallet.createAction.mock.calls[0]?.[0] as {
        labels: string[]
        outputs: Array<{ basket?: string }>
      }
      // Idempotent origin label stamping (not duplicated)
      expect(createCall.labels.filter((l) => l === alphaTag)).toHaveLength(1)
      const expectedBasket = originScopedBasketName('alpha.example', 'game chips')
      expect(expectedBasket.ok && createCall.outputs[0]?.basket).toBe(
        expectedBasket.ok ? expectedBasket.basket : '',
      )

      // Storage returns mixed wallet-wide actions (alpha, beta, internal consolidation, personal send)
      wallet.listActions.mockResolvedValueOnce({
        totalActions: 4,
        actions: [
          {
            txid: '11'.repeat(32),
            description: 'alpha bet',
            labels: ['bet', alphaTag],
            outputs: [{ satoshis: 100, customInstructions: '{"secret":1}' }],
          },
          {
            txid: '22'.repeat(32),
            description: 'beta bet',
            labels: ['bet', betaTag],
          },
          {
            txid: '33'.repeat(32),
            description: 'Consolidate change',
            labels: ['handcash-consolidate'],
          },
          {
            txid: '44'.repeat(32),
            description: 'Personal P2P send',
            labels: [],
          },
        ],
      })

      const res = await post(runtime, 'listActions', 'alpha.example', {
        labels: [],
        includeLabels: true,
      })
      expect(res.status).toBe(200)
      const parsed = JSON.parse(res.body) as {
        totalActions: number
        actions: Array<{ txid: string; labels?: string[]; outputs?: Array<{ customInstructions?: unknown }> }>
      }
      // Only alpha's own action is visible; totalActions reflects filtered count, not wallet total (4)
      expect(parsed.totalActions).toBe(1)
      expect(parsed.actions).toHaveLength(1)
      expect(parsed.actions[0]?.txid).toBe('11'.repeat(32))
      // Internal origin tag is stripped from visible labels and customInstructions is stripped
      expect(parsed.actions[0]?.labels).toEqual(['bet'])
      expect(parsed.actions[0]?.outputs?.[0]?.customInstructions).toBeUndefined()
    })

    it('refuses specOp, consolidation, admin, and foreign origin labels on listActions', async () => {
      allowOrigin('alpha.example')
      const { runtime, wallet } = makeRuntime()
      const betaTag = originActionLabel('beta.example')

      for (const badLabel of [
        WALLET_INTERNAL_SPECOP_IDS[4],
        WALLET_INTERNAL_SPECOP_IDS[5],
        'handcash-consolidate',
        'admin-ops',
        betaTag,
      ]) {
        const res = await post(runtime, 'listActions', 'alpha.example', { labels: [badLabel] })
        expect(res.status, `label=${badLabel}`).toBe(403)
        expect(JSON.parse(res.body)).toMatchObject({ code: 'ACTION_READ_DENIED' })
      }
      expect(wallet.listActions).not.toHaveBeenCalled()
    })
  })

  describe('getBalance read permission gate', () => {
    it('prompts third-party apps once, blocks on deny, and persists allow idempotently', async () => {
      allowOrigin('alpha.example')
      const { runtime } = makeRuntime()

      let pending: PendingPrompt | null = null
      const stop = subscribePermissionRequests((p) => {
        pending = p
      })
      try {
        // 1. Deny first -> 403 BALANCE_READ_DENIED without reading balance
        const deniedReq = post(runtime, 'getBalance', 'alpha.example', {})
        await Promise.resolve()
        expect(pending?.kind).toBe('action')
        expect(pending?.method).toBe('getBalance')
        expect(resolvePermission(pending!.id, 'deny')).toBe(true)
        const deniedRes = await deniedReq
        expect(deniedRes.status).toBe(403)
        expect(JSON.parse(deniedRes.body)).toMatchObject({ code: 'BALANCE_READ_DENIED' })
        expect(balanceMock.fetchFastBalanceSats).not.toHaveBeenCalled()
        expect(allowsBalanceRead('alpha.example')).toBe(false)

        // 2. Concurrent requests coalesce into one prompt; approving grants idempotently
        const reqA = post(runtime, 'getBalance', 'alpha.example', {})
        const reqB = post(runtime, 'getBalance', 'alpha.example', {})
        await Promise.resolve()
        expect(pending?.method).toBe('getBalance')
        expect(resolvePermission(pending!.id, 'allow')).toBe(true)
        const [resA, resB] = await Promise.all([reqA, reqB])
        expect(resA.status).toBe(200)
        expect(resB.status).toBe(200)
        expect(JSON.parse(resA.body)).toEqual({ satoshis: 42_000 })
        expect(allowsBalanceRead('alpha.example')).toBe(true)

        // 3. Subsequent call succeeds immediately without prompting
        pending = null
        const resC = await post(runtime, 'getBalance', 'alpha.example', {})
        expect(resC.status).toBe(200)
        expect(pending).toBeNull()
      } finally {
        stop()
      }
    })
  })

  describe('getPublicKey & negotiated app-scoped pairwise identity', () => {
    it('preserves standard account identityKey by default for BRC-100 interoperability', async () => {
      allowOrigin('standard.example')
      const { runtime } = makeRuntime()
      const res = await post(runtime, 'getPublicKey', 'standard.example', { identityKey: true })
      expect(res.status).toBe(200)
      expect(JSON.parse(res.body)).toEqual({ publicKey: ACCOUNT_IDENTITY_KEY })
    })

    it('derives deterministic, idempotent, origin-unlinkable pairwise identities when negotiated', async () => {
      allowOrigin('alpha.example')
      allowOrigin('beta.example')
      const { runtime } = makeRuntime()

      // Body negotiation
      const alpha1 = await post(runtime, 'getPublicKey', 'alpha.example', {
        identityKey: true,
        identityScope: 'pairwise',
      })
      // Header negotiation
      const alpha2 = await post(
        runtime,
        'getPublicKey',
        'alpha.example',
        { identityKey: true },
        { 'X-HandCash-Identity-Scope': 'pairwise' },
      )
      const beta = await post(runtime, 'getPublicKey', 'beta.example', {
        identityKey: true,
        identityScope: 'pairwise',
      })

      expect(alpha1.status).toBe(200)
      expect(alpha2.status).toBe(200)
      expect(beta.status).toBe(200)

      const bodyA1 = JSON.parse(alpha1.body) as { publicKey: string; identityScope?: string }
      const bodyA2 = JSON.parse(alpha2.body) as { publicKey: string; identityScope?: string }
      const bodyB = JSON.parse(beta.body) as { publicKey: string; identityScope?: string }

      // Idempotent for same origin across body/header negotiation
      expect(bodyA1.publicKey).toBe(bodyA2.publicKey)
      expect(bodyA1.identityScope).toBe('pairwise')
      // Unlinkable from account identity key and from other origins
      expect(bodyA1.publicKey).not.toBe(ACCOUNT_IDENTITY_KEY)
      expect(bodyA1.publicKey).not.toBe(bodyB.publicKey)
      expect(bodyB.publicKey).not.toBe(ACCOUNT_IDENTITY_KEY)
      // Matches deterministic BRC-42/43 derivation under APP_SCOPED_IDENTITY_PROTOCOL
      const expected = await new ProtoWallet(ROOT_KEY).getPublicKey({
        protocolID: [...APP_SCOPED_IDENTITY_PROTOCOL],
        keyID: pairwiseIdentityKeyId('alpha.example'),
        counterparty: 'self',
      })
      expect(bodyA1.publicKey).toBe(expected.publicKey)
    })

    it('enforces persisted pairwise mode even if an app later asks for identityScope=account, without duplicating app rows', async () => {
      allowOrigin('private-app.example')
      setAppIdentityMode('private-app.example', 'pairwise')
      // Idempotent repeated calls never duplicate ConnectedApp entries
      setAppIdentityMode('private-app.example', 'pairwise')
      allowOrigin('private-app.example', 'socket', undefined, 'account')
      expect(getAppIdentityMode('private-app.example')).toBe('pairwise')
      expect(
        listConnectedApps().filter((a) => a.origin === 'private-app.example'),
      ).toHaveLength(1)

      const { runtime } = makeRuntime()
      const res = await post(runtime, 'getPublicKey', 'private-app.example', {
        identityKey: true,
        identityScope: 'account',
      })
      expect(res.status).toBe(200)
      const body = JSON.parse(res.body) as { publicKey: string; identityScope?: string }
      expect(body.identityScope).toBe('pairwise')
      expect(body.publicKey).not.toBe(ACCOUNT_IDENTITY_KEY)
    })

    it('blocks direct app queries to the reserved handcash app identity protocol and rejects invalid identityScope', async () => {
      allowOrigin('alpha.example')
      const { runtime } = makeRuntime()

      const probe = await post(runtime, 'getPublicKey', 'alpha.example', {
        protocolID: [...APP_SCOPED_IDENTITY_PROTOCOL],
        keyID: pairwiseIdentityKeyId('beta.example'),
        counterparty: 'self',
      })
      expect(probe.status).toBe(400)
      expect(JSON.parse(probe.body)).toMatchObject({ code: 'RESERVED_KEY' })

      const badScope = await post(runtime, 'getPublicKey', 'alpha.example', {
        identityKey: true,
        identityScope: 'invalid-mode',
      })
      expect(badScope.status).toBe(400)
      expect(JSON.parse(badScope.body)).toMatchObject({ code: 'BAD_REQUEST' })
    })
  })

  describe('zero private scalar leaks in responses', () => {
    it('detects root key hex, forbidden secret JSON keys, and xprv tokens', () => {
      expect(detectPrivateScalarLeak(JSON.stringify({ publicKey: ACCOUNT_IDENTITY_KEY }), ROOT_HEX)).toBeNull()
      expect(detectPrivateScalarLeak(JSON.stringify({ leak: ROOT_HEX }), ROOT_HEX)).toBe('active-root-key')
      expect(detectPrivateScalarLeak(JSON.stringify({ privateKey: '11'.repeat(32) }), ROOT_HEX)).toBe('forbidden-secret-field')
      expect(detectPrivateScalarLeak('xprv9s21ZrQH143K3QTDL4LXw2F7HEK3wJUD2nW2nRk4stbPy6cq3j', ROOT_HEX)).toBe('extended-private-key')
    })

    it('blocks an outgoing HTTP response if a private scalar ever appears in it', async () => {
      allowOrigin('alpha.example')
      const { runtime } = makeRuntime({
        getPublicKey: vi.fn(async () => ({
          publicKey: ACCOUNT_IDENTITY_KEY,
          leaked: ROOT_HEX,
        })) as unknown as WalletInterface['getPublicKey'],
      })

      const res = await post(runtime, 'getPublicKey', 'alpha.example', { identityKey: true })
      expect(res.status).toBe(500)
      expect(res.body).not.toContain(ROOT_HEX)
      expect(JSON.parse(res.body)).toMatchObject({ code: 'PRIVACY_GUARD_BLOCKED' })
    })
  })
})
