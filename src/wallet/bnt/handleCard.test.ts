import { Beef, LockingScript, P2PKH, PrivateKey, ProtoWallet, Random, Transaction, UnlockingScript, Utils } from '@bsv/sdk'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { BNT_MIN_SILENCE_SECONDS, decodeBntPayload, encodeBntPayload } from './payload'
import {
  fetchHandleCardAssets,
  HANDLE_CARD_ICON_TYPE,
  HANDLE_CARD_MODEL_TYPE,
  handleCardGlbUrl,
  handleCardImageUrl,
  handleCardIptFields,
  readHandleCardToken,
  type HandleCardIptArgs,
} from './handleCard'

const issuer = PrivateKey.fromRandom().toPublicKey().toString()
const png = Uint8Array.from([0x89, 0x50, 0x4e, 0x47, 1, 2, 3])
const glb = Uint8Array.from([0x67, 0x6c, 0x54, 0x46, 2, 0, 0, 0, 9, 9])
const svgBytes = new TextEncoder().encode('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 856 540"><text>$satoshi</text></svg>')

const args = (over: Partial<HandleCardIptArgs> = {}): HandleCardIptArgs => ({
  handle: '$BrandonC',
  iss: [issuer],
  m: 1,
  bcn: `${'ab'.repeat(32)}_0`,
  sil: BNT_MIN_SILENCE_SECONDS,
  rel: 'cd'.repeat(20),
  image: { mediaType: 'image/png', bytes: png },
  glb,
  ...over,
})

const bntMem = new Map<string, string>()
const activeRef: { current: { active: unknown } | null } = { current: null }

vi.mock('../durableStorage', () => ({
  durableGetItem: (key: string) => bntMem.get(key) ?? null,
  durableSetItem: (key: string, value: string) => {
    bntMem.set(key, value)
    return true
  },
  durableRemoveItem: (key: string) => {
    bntMem.delete(key)
  },
  durableKeysWithPrefix: (prefix: string) => [...bntMem.keys()].filter((k) => k.startsWith(prefix)),
}))
vi.mock('../walletRuntime', () => ({
  getWalletRuntime: () =>
    activeRef.current ? { instance: activeRef.current.active, signal: new AbortController().signal } : null,
}))
vi.mock('../spendGuard', () => ({
  runExclusiveSpend: async <T,>(fn: () => Promise<T>) => fn(),
}))
vi.mock('../session', () => ({
  getActiveWallet: () => activeRef.current?.active ?? null,
}))
vi.mock('../signedSendLifecycle', () => ({
  registerSignedSend: async () => ({ id: 'h' }),
  propagateSignedSend: async () => {},
  startSignedSendPropagation: () => {},
}))
vi.mock('../appActivity', () => ({ recordAppActivity: () => {}, WALLET_ACTIVITY_ORIGIN: 'wallet' }))
vi.mock('../deviceSync', () => ({ scheduleHistoryBackupPush: () => {} }))
vi.mock('../walletCoordinator', () => ({ runExclusiveSpend: async <T,>(fn: () => Promise<T>) => fn() }))
vi.mock('../localItemArt', () => ({ getItemArtDataUrl: () => undefined, rememberItemArt: () => {} }))
const claimHandleMock = vi.fn()
vi.mock('../handleResolve', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../handleResolve')>()
  return { ...actual, claimHandle: claimHandleMock }
})

function buildTestWallet() {
  const root = PrivateKey.fromRandom()
  const identityKey = root.toPublicKey().toString().toLowerCase()
  const address = root.toPublicKey().toAddress()
  const proto = new ProtoWallet(root)
  const txs = new Map<string, Transaction>()
  const rows: Array<{ outpoint: string; satoshis: number; lockingScript: string; basket?: string; tags: string[]; customInstructions?: string; spendable: boolean }> = []
  const pending = new Map<string, { tx: Transaction; outputs: Array<{ basket?: string; tags?: string[]; customInstructions?: string; lockingScript: string; satoshis: number }>; inputs: string[] }>()
  let seq = 1

  const fund = () => {
    const tx = new Transaction()
    tx.addInput({ sourceTXID: Utils.toHex(Random(32)), sourceOutputIndex: seq++, unlockingScript: new UnlockingScript(), sequence: 0xffffffff })
    tx.addOutput({ satoshis: 100_000, lockingScript: new P2PKH().lock(address) })
    txs.set(tx.id('hex'), tx)
    return tx
  }
  const record = (tx: Transaction, outs: Array<{ basket?: string; tags?: string[]; customInstructions?: string; lockingScript: string; satoshis: number }>) => {
    const txid = tx.id('hex')
    txs.set(txid, tx)
    outs.forEach((out, vout) => {
      rows.push({ outpoint: `${txid}.${vout}`, satoshis: out.satoshis, lockingScript: out.lockingScript, basket: out.basket, tags: out.tags ?? [], customInstructions: out.customInstructions, spendable: true })
    })
    const beef = new Beef()
    beef.mergeRawTx(tx.toBinary())
    return { txid, tx: Array.from(beef.toBinaryAtomic(txid)) }
  }
  const wallet = {
    getPublicKey: proto.getPublicKey.bind(proto),
    createSignature: proto.createSignature.bind(proto),
    verifySignature: proto.verifySignature.bind(proto),
    listOutputs: async (q: { basket?: string }) => ({
      outputs: rows.filter((r) => r.spendable && (!q.basket || r.basket === q.basket)),
    }),
    createAction: async (a: { inputs?: Array<{ outpoint: string }>; outputs: Array<{ lockingScript: string; satoshis: number; basket?: string; tags?: string[]; customInstructions?: string }>; options?: { signAndProcess?: boolean } }) => {
      const funding = fund()
      const tx = new Transaction()
      for (const inp of a.inputs ?? []) {
        const [tid, vout] = inp.outpoint.replace('_', '.').split('.')
        const src = txs.get(tid!)
        if (!src) throw new Error(`missing source ${inp.outpoint}`)
        tx.addInput({ sourceTransaction: src, sourceOutputIndex: Number(vout), unlockingScript: new UnlockingScript(), sequence: 0xffffffff })
      }
      tx.addInput({ sourceTransaction: funding, sourceOutputIndex: 0, unlockingScript: new UnlockingScript(), unlockingScriptTemplate: new P2PKH().unlock(root), sequence: 0xffffffff })
      for (const out of a.outputs) tx.addOutput({ satoshis: out.satoshis, lockingScript: LockingScript.fromHex(out.lockingScript) })
      const spent = a.outputs.reduce((s, o) => s + o.satoshis, 0)
      tx.addOutput({ satoshis: 100_000 - spent - 500, lockingScript: new P2PKH().lock(address) })
      await tx.sign()
      if ((a.inputs?.length ?? 0) === 0 && a.options?.signAndProcess !== false) {
        return record(tx, a.outputs)
      }
      const reference = `ref-${seq++}`
      pending.set(reference, { tx, outputs: a.outputs, inputs: (a.inputs ?? []).map((i) => i.outpoint.replace('_', '.')) })
      const beef = new Beef()
      beef.mergeRawTx(tx.toBinary())
      beef.mergeRawTx(funding.toBinary())
      for (const inp of a.inputs ?? []) {
        const src = txs.get(inp.outpoint.replace('_', '.').split('.')[0]!)
        if (src) beef.mergeRawTx(src.toBinary())
      }
      return { signableTransaction: { reference, tx: Array.from(beef.toBinary()) } }
    },
    signAction: async (a: { reference: string; spends: Record<number, { unlockingScript: string }> }) => {
      const staged = pending.get(a.reference)!
      pending.delete(a.reference)
      for (const [vin, spend] of Object.entries(a.spends)) {
        staged.tx.inputs[Number(vin)]!.unlockingScript = UnlockingScript.fromHex(spend.unlockingScript)
      }
      for (const outpoint of staged.inputs) {
        const row = rows.find((r) => r.outpoint === outpoint)
        if (row) row.spendable = false
      }
      return record(staged.tx, staged.outputs)
    },
    abortAction: async () => ({ aborted: true }),
  }
  return { active: { identityKey, rootKeyHex: root.toHex(), chain: 'main' as const, accountIndex: 0, wallet }, txs, rows }
}

afterEach(() => {
  activeRef.current = null
  bntMem.clear()
})

describe('handle card IPT token', () => {
  it('carries the handle, card image and GLB through a BRC-255 payload round trip', () => {
    const fields = handleCardIptFields(args())
    expect(fields).toMatchObject({ mode: 'countersign', kind: 'item', hdl: 'BrandonC', name: '$BrandonC identity key', ctype: HANDLE_CARD_MODEL_TYPE })
    const decoded = decodeBntPayload(Uint8Array.from(encodeBntPayload(fields)))
    expect(decoded?.hdl).toBe('BrandonC')
    expect(decoded?.icon?.mediaType).toBe('image/png')
    expect([...decoded!.icon!.bytes]).toEqual([...png])
    expect(decoded?.ctype).toBe('model/gltf-binary')
    expect([...decoded!.c!]).toEqual([...glb])
    expect(decoded?.bcn).toBe(fields.bcn)
  })

  it('refuses a non-GLB model, a non-image picture and an oversized icon', () => {
    expect(() => handleCardIptFields(args({ glb: Uint8Array.from([1, 2, 3, 4]) }))).toThrow(/GLB/)
    expect(() => handleCardIptFields(args({ image: { mediaType: 'text/plain', bytes: png } }))).toThrow(/image/)
    expect(() => handleCardIptFields(args({ image: { mediaType: 'image/png', bytes: new Uint8Array(96 * 1024 + 1) } }))).toThrow(/96 KiB/)
  })

  it('still needs exactly one release', () => {
    expect(() => handleCardIptFields(args({ rel: undefined }))).toThrow(/exactly one release/)
  })

  it('fetches GLB and card image from BRC-CLOUD, packs and mints on-chain IPT, and reads both back from the token', async () => {
    const testWallet = buildTestWallet()
    activeRef.current = { active: testWallet.active }
    const ik = testWallet.active.identityKey
    const baseUrl = 'https://brc-cloud.test'
    const requestedUrls: string[] = []
    const fetchImpl = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input)
      requestedUrls.push(url)
      if (url.includes('/v1/handle-market/card.glb')) {
        return new Response(glb, { status: 200, headers: { 'Content-Type': HANDLE_CARD_MODEL_TYPE } })
      }
      if (url.includes('/v1/handle-market/card.svg')) {
        return new Response(svgBytes, { status: 200, headers: { 'Content-Type': `${HANDLE_CARD_ICON_TYPE}; charset=utf-8` } })
      }
      return new Response('not found', { status: 404 })
    }) as unknown as typeof fetch

    const fetched = await fetchHandleCardAssets({ handle: '$Satoshi', identityKey: ik, baseUrl, fetchImpl })
    expect([...fetched.glb]).toEqual([...glb])
    expect(fetched.image.mediaType).toBe(HANDLE_CARD_ICON_TYPE)
    expect([...fetched.image.bytes]).toEqual([...svgBytes])
    expect(requestedUrls).toContain(handleCardGlbUrl('satoshi', ik, baseUrl))
    expect(requestedUrls).toContain(handleCardImageUrl('satoshi', ik, baseUrl))

    const { mintHandleCardIpt } = await import('./handleCard')
    const { readBntDeployFields } = await import('./wallet')
    const minted = await mintHandleCardIpt({ handle: '$Satoshi', identityKey: ik, baseUrl, fetchImpl })

    expect(minted.basket).toBe('iptnft')
    expect(minted.outpoint).toBe(`${minted.txid}_0`)

    // Read directly back from the minted on-chain deploy transaction output 0.
    const deployTx = testWallet.txs.get(minted.txid)
    expect(deployTx).toBeDefined()
    const readBack = readHandleCardToken(deployTx!, 0)
    expect(readBack).not.toBeNull()
    expect(readBack!.assetId).toBe(minted.assetId)
    expect(readBack!.handle).toBe('satoshi')
    expect(readBack!.modelMediaType).toBe(HANDLE_CARD_MODEL_TYPE)
    expect([...readBack!.glb]).toEqual([...glb])
    expect(readBack!.image.mediaType).toBe(HANDLE_CARD_ICON_TYPE)
    expect([...readBack!.image.bytes]).toEqual([...svgBytes])

    // Also verify readBntDeployFields returns the embedded on-chain GLB + image (never a URL).
    const storedFields = await readBntDeployFields(minted.assetId)
    expect(storedFields?.hdl).toBe('satoshi')
    expect(storedFields?.ctype).toBe(HANDLE_CARD_MODEL_TYPE)
    expect([...storedFields!.c!]).toEqual([...glb])
    expect(storedFields?.icon?.mediaType).toBe(HANDLE_CARD_ICON_TYPE)
    expect([...storedFields!.icon!.bytes]).toEqual([...svgBytes])
  })

  it('mints the handle card IPT with embedded GLB and image during claimCloudHandlePayload', async () => {
    const testWallet = buildTestWallet()
    activeRef.current = { active: testWallet.active }
    const ik = testWallet.active.identityKey
    const baseUrl = 'https://brc-cloud.test'
    claimHandleMock.mockResolvedValueOnce({
      display: '@satoshi@handcash.io',
      certificate: { type: 'XgCFdUfxEcI+3xtDjsIuSAjMl5EwzCUjsQc45ds1lC8=', subject: ik, fields: { handle: 'satoshi' } },
      walletCertificate: null,
    })
    const fetchImpl = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input)
      if (url.includes('/v1/handle-market/card.glb')) {
        return new Response(glb, { status: 200, headers: { 'Content-Type': HANDLE_CARD_MODEL_TYPE } })
      }
      if (url.includes('/v1/handle-market/card.svg')) {
        return new Response(svgBytes, { status: 200, headers: { 'Content-Type': HANDLE_CARD_ICON_TYPE } })
      }
      return new Response('not found', { status: 404 })
    }) as unknown as typeof fetch

    const { claimCloudHandlePayload, readClaimedCloudHandle } = await import('../handleClaim')
    const claimed = await claimCloudHandlePayload({
      handle: '$Satoshi',
      baseUrl,
      fetchImpl,
      requireCardIpt: true,
    })
    expect(claimed.ipt).toBeDefined()
    expect(readClaimedCloudHandle()?.ipt).toEqual(claimed.ipt)
    const deployTx = testWallet.txs.get(claimed.ipt!.txid)
    expect(deployTx).toBeDefined()
    const token = readHandleCardToken(deployTx!, 0)
    expect(token).not.toBeNull()
    expect(token!.handle).toBe('satoshi')
    expect([...token!.glb]).toEqual([...glb])
    expect(token!.image.mediaType).toBe(HANDLE_CARD_ICON_TYPE)
    expect([...token!.image.bytes]).toEqual([...svgBytes])
  })
})
