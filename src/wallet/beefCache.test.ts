import { beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { Beef, LockingScript, MerklePath, PrivateKey, P2PKH, Transaction } from '@bsv/sdk'
import type { ActiveWallet } from './session'

describe('beefCache', () => {
  // beefCache imports these lazily; their first transform takes seconds on a
  // slow runner and must not count against a single test's timeout.
  beforeAll(async () => {
    await Promise.all([
      import('./beefCache'),
      import('./oneSatImport'),
      import('./signedChequeArchive'),
      import('./walletCoordinator'),
    ])
  }, 60_000)

  beforeEach(async () => {
    vi.resetModules()
    const { resetBeefCacheForTests, resetDurableBeefForTests } = await import('./beefCache')
    resetBeefCacheForTests()
    resetDurableBeefForTests()
  })

  it('fetches a body once and serves every later send step from cache', async () => {
    const { buildMergedInputBeef, getBeefForTxidCached, resetBeefCacheForTests } =
      await import('./beefCache')
    resetBeefCacheForTests()

    const tx = new Transaction()
    tx.addOutput({
      satoshis: 1,
      lockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })
    const txid = tx.id('hex')
    const beef = new Beef()
    beef.mergeRawTx(tx.toBinary())

    const getBeefForTxid = vi.fn(async () => {
      // Return a fresh Beef each time so a cache miss would be observable.
      const copy = new Beef()
      copy.mergeRawTx(tx.toBinary())
      return copy
    })
    const wallet = {
      services: { getBeefForTxid },
    } as unknown as ActiveWallet

    const first = await getBeefForTxidCached(wallet, txid, { needProof: true })
    const second = await getBeefForTxidCached(wallet, txid)
    const merged = await buildMergedInputBeef(wallet, [`${txid}.0`], (op) => op)

    expect(first.findTxid(txid)?.tx).toBeTruthy()
    expect(second.findTxid(txid)?.tx).toBeTruthy()
    expect(Beef.fromBinary(merged).findTxid(txid)?.tx).toBeTruthy()
    expect(getBeefForTxid).toHaveBeenCalledTimes(1)
  })

  it('dedupes concurrent fetches for the same txid', async () => {
    const { getBeefForTxidCached, resetBeefCacheForTests } = await import('./beefCache')
    resetBeefCacheForTests()

    const tx = new Transaction()
    tx.addOutput({ satoshis: 1, lockingScript: LockingScript.fromHex('51') })
    const txid = tx.id('hex')
    let resolveFetch!: (b: Beef) => void
    const getBeefForTxid = vi.fn(
      () =>
        new Promise<Beef>((resolve) => {
          resolveFetch = resolve
        }),
    )
    const wallet = {
      wallet: { storage: { isActiveStorageProvider: () => false } },
      services: { getBeefForTxid },
    } as unknown as ActiveWallet

    const a = getBeefForTxidCached(wallet, txid, { needProof: true })
    const b = getBeefForTxidCached(wallet, txid, { needProof: true })
    // Storage probe is async — wait until the shared indexer call is armed.
    await vi.waitFor(() => {
      expect(getBeefForTxid).toHaveBeenCalledTimes(1)
      expect(typeof resolveFetch).toBe('function')
    })
    const beef = new Beef()
    beef.mergeRawTx(tx.toBinary())
    resolveFetch(beef)
    await Promise.all([a, b])

    expect(getBeefForTxid).toHaveBeenCalledTimes(1)
  })

  it('prefers indexer BEEF before raw when allowUnprovenRawTx is set', async () => {
    const { getBeefForTxidCached, resetBeefCacheForTests } = await import('./beefCache')
    resetBeefCacheForTests()

    const tx = new Transaction()
    tx.addOutput({ satoshis: 1, lockingScript: LockingScript.fromHex('51') })
    const txid = tx.id('hex')
    const getRawTx = vi.fn(async () => ({ rawTx: Array.from(tx.toBinary()) }))
    const proven = new Beef()
    proven.mergeRawTx(tx.toBinary())
    const getBeefForTxid = vi.fn(async () => {
      const copy = new Beef()
      copy.mergeRawTx(tx.toBinary())
      return copy
    })
    const wallet = {
      wallet: { storage: { isActiveStorageProvider: () => false } },
      services: { getRawTx, getBeefForTxid },
    } as unknown as ActiveWallet

    const beef = await getBeefForTxidCached(wallet, txid, {
      allowUnprovenRawTx: true,
    })
    expect(beef.findTxid(txid)?.tx).toBeTruthy()
    expect(getBeefForTxid).toHaveBeenCalledTimes(1)
    expect(getRawTx).not.toHaveBeenCalled()
  })

  it('falls back to raw when the indexer fails and allowUnprovenRawTx is set', async () => {
    const { getBeefForTxidCached, resetBeefCacheForTests } = await import('./beefCache')
    resetBeefCacheForTests()

    const tx = new Transaction()
    tx.addOutput({ satoshis: 1, lockingScript: LockingScript.fromHex('51') })
    const txid = tx.id('hex')
    const getRawTx = vi.fn(async () => ({ rawTx: Array.from(tx.toBinary()) }))
    const getBeefForTxid = vi.fn(async () => {
      throw new Error('indexer down')
    })
    // WoC proof fallback misses this regtest txid — exercise the raw path.
    const fetchSpy = vi
      .spyOn(globalThis, 'fetch')
      .mockResolvedValue(new Response('nope', { status: 404 }))
    try {
      const wallet = {
        wallet: { storage: { isActiveStorageProvider: () => false } },
        services: { getRawTx, getBeefForTxid },
      } as unknown as ActiveWallet

      const beef = await getBeefForTxidCached(wallet, txid, {
        allowUnprovenRawTx: true,
      })
      expect(beef.findTxid(txid)?.tx).toBeTruthy()
      expect(getBeefForTxid).toHaveBeenCalledTimes(1)
      expect(getRawTx).toHaveBeenCalledTimes(1)
    } finally {
      fetchSpy.mockRestore()
    }
  })

  it('falls back to a proof-carrying WhatsOnChain BEEF when the indexer 404s (no raw flag)', async () => {
    const { getBeefForTxidCached, resetBeefCacheForTests } = await import('./beefCache')
    resetBeefCacheForTests()

    // A proven tip: parent with a merkle proof, spent by the subject.
    const parent = new Transaction()
    parent.addOutput({
      satoshis: 10_000,
      lockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })
    const parentId = parent.id('hex')
    const parentProof = new MerklePath(800_001, [
      [
        { offset: 0, hash: parentId, txid: true },
        { offset: 1, duplicate: true },
      ],
    ])
    const tx = new Transaction()
    tx.addInput({
      sourceTXID: parentId,
      sourceOutputIndex: 0,
      unlockingScript: LockingScript.fromHex('51'),
    })
    tx.addOutput({ satoshis: 1, lockingScript: LockingScript.fromHex('51') })
    const txid = tx.id('hex')
    const wocBeef = new Beef()
    wocBeef.mergeRawTx(parent.toBinary())
    wocBeef.mergeBump(parentProof)
    wocBeef.mergeTransaction(tx)
    const wocHex = Buffer.from(wocBeef.toBinary()).toString('hex')

    const getBeefForTxid = vi.fn(async () => {
      throw new Error('indexer 404')
    })
    const fetchSpy = vi
      .spyOn(globalThis, 'fetch')
      .mockImplementation(async (url: string | URL | Request) => {
        const href = String(url)
        if (href.includes('/tx/') && href.endsWith('/beef')) {
          return new Response(wocHex, { status: 200 })
        }
        return new Response('nope', { status: 404 })
      })

    try {
      const wallet = {
        chain: 'main',
        wallet: { storage: { isActiveStorageProvider: () => false } },
        services: { getBeefForTxid },
      } as unknown as ActiveWallet

      // Explicit proof — this is the BRC-150 send path.
      const beef = await getBeefForTxidCached(wallet, txid, { needProof: true })
      expect(beef.findTxid(txid)?.tx).toBeTruthy()
      expect(beef.findTxid(parentId)?.isTxidOnly).toBeFalsy()
      expect(fetchSpy).toHaveBeenCalled()
    } finally {
      fetchSpy.mockRestore()
    }
  })

  it('hedges a slow indexer with WhatsOnChain instead of waiting out its timeout', async () => {
    const { getBeefForTxidCached, resetBeefCacheForTests } = await import('./beefCache')
    resetBeefCacheForTests()

    const parent = new Transaction()
    parent.addOutput({
      satoshis: 10_000,
      lockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })
    const parentId = parent.id('hex')
    const parentProof = new MerklePath(800_002, [
      [
        { offset: 0, hash: parentId, txid: true },
        { offset: 1, duplicate: true },
      ],
    ])
    const tx = new Transaction()
    tx.addInput({
      sourceTXID: parentId,
      sourceOutputIndex: 0,
      unlockingScript: LockingScript.fromHex('51'),
    })
    tx.addOutput({ satoshis: 1, lockingScript: LockingScript.fromHex('51') })
    const txid = tx.id('hex')
    const wocBeef = new Beef()
    wocBeef.mergeRawTx(parent.toBinary())
    wocBeef.mergeBump(parentProof)
    wocBeef.mergeTransaction(tx)
    const wocHex = Buffer.from(wocBeef.toBinary()).toString('hex')

    // The indexer never answers. Before hedging, this cost the caller the full
    // 8s timeout before anyone else was asked.
    const getBeefForTxid = vi.fn(
      () =>
        new Promise<Beef>(() => {
          /* never resolves */
        }),
    )
    const fetchSpy = vi
      .spyOn(globalThis, 'fetch')
      .mockImplementation(async (url: string | URL | Request) => {
        const href = String(url)
        if (href.includes('/tx/') && href.endsWith('/beef')) {
          return new Response(wocHex, { status: 200 })
        }
        return new Response('nope', { status: 404 })
      })

    try {
      const wallet = {
        chain: 'main',
        wallet: { storage: { isActiveStorageProvider: () => false } },
        services: { getBeefForTxid },
      } as unknown as ActiveWallet

      const started = Date.now()
      const beef = await getBeefForTxidCached(wallet, txid, { needProof: true })
      const elapsed = Date.now() - started

      expect(beef.findTxid(txid)?.tx).toBeTruthy()
      expect(fetchSpy).toHaveBeenCalled()
      // Hedged, not timed out: well inside the 8s indexer ceiling.
      expect(elapsed).toBeLessThan(5_000)
    } finally {
      fetchSpy.mockRestore()
    }
  })

  it('times out a hung indexer fetch instead of hanging forever', async () => {
    const { getBeefForTxidCached, resetBeefCacheForTests } = await import('./beefCache')
    resetBeefCacheForTests()

    const getBeefForTxid = vi.fn(
      () =>
        new Promise<Beef>(() => {
          /* never resolves */
        }),
    )
    // The proof fallback must not turn a hung indexer into a hung test.
    const fetchSpy = vi
      .spyOn(globalThis, 'fetch')
      .mockResolvedValue(new Response('nope', { status: 404 }))
    try {
      const wallet = {
        wallet: { storage: { isActiveStorageProvider: () => false } },
        services: { getBeefForTxid },
      } as unknown as ActiveWallet

      await expect(
        getBeefForTxidCached(wallet, 'a'.repeat(64), { needProof: true }),
      ).rejects.toThrow(/timed out/i)
    } finally {
      fetchSpy.mockRestore()
    }
  }, 15_000)

  it('does not hit the indexer unless the caller asks for a proof', async () => {
    const { getBeefForTxidCached, resetBeefCacheForTests } = await import('./beefCache')
    resetBeefCacheForTests()
    const getBeefForTxid = vi.fn(async () => {
      throw new Error('indexer should not be called')
    })
    const fetchSpy = vi
      .spyOn(globalThis, 'fetch')
      .mockResolvedValue(new Response('nope', { status: 404 }))
    try {
      const wallet = {
        wallet: { storage: { isActiveStorageProvider: () => false } },
        services: { getBeefForTxid },
      } as unknown as ActiveWallet
      await expect(getBeefForTxidCached(wallet, 'a'.repeat(64))).rejects.toThrow(
        /offline/i,
      )
      expect(getBeefForTxid).not.toHaveBeenCalled()
      expect(fetchSpy).not.toHaveBeenCalled()
    } finally {
      fetchSpy.mockRestore()
    }
  })

  it('classifies a broadcast-safe BEEF as having no gap, and a stub as fetchable', async () => {
    const { classifyBeefAncestryGap } = await import('./beefCache')

    const parent = new Transaction()
    parent.addOutput({
      satoshis: 10_000,
      lockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })
    const parentId = parent.id('hex')
    const parentProof = new MerklePath(800_001, [
      [
        { offset: 0, hash: parentId, txid: true },
        { offset: 1, duplicate: true },
      ],
    ])

    const tip = new Transaction()
    tip.addInput({
      sourceTXID: parentId,
      sourceOutputIndex: 0,
      unlockingScript: LockingScript.fromHex('51'),
    })
    tip.addOutput({ satoshis: 9_900, lockingScript: LockingScript.fromHex('51') })

    const ready = new Beef()
    ready.mergeRawTx(parent.toBinary())
    ready.mergeBump(parentProof)
    ready.mergeTransaction(tip)
    expect(classifyBeefAncestryGap(ready.toBinary())).toBe('none')

    const { prepareBroadcastCheque } = await import('./beefCache')
    const prepared = await prepareBroadcastCheque(
      null,
      tip.id('hex'),
      ready.toBinaryAtomic(tip.id('hex')),
    )
    expect(prepared.decision).toEqual({
      kind: 'broadcast',
      parents: 'header-proven',
    })

    // Parent reduced to a txid stub — a fetch can still supply the body.
    const stubbed = new Beef()
    stubbed.mergeTxidOnly(parentId)
    stubbed.mergeRawTx(tip.toBinary())
    expect(classifyBeefAncestryGap(stubbed.toBinary())).toBe('missing-bodies')

    expect(classifyBeefAncestryGap([1, 2, 3])).toBe('missing-bodies')
    await expect(
      prepareBroadcastCheque(null, 'ab'.repeat(32), [1, 2, 3]),
    ).rejects.toThrow(/missing its transaction body/)
    await expect(
      prepareBroadcastCheque(
        null,
        tip.id('hex'),
        stubbed.toBinaryAtomic(tip.id('hex')),
      ),
    ).rejects.toThrow(/parent transaction bodies are missing/)
  })

  it('keeps a lineage tree in one slot and answers for every tx it contains', async () => {
    const { rememberBeefTree, peekSessionBeef, getLocalBeefForTxid } = await import(
      './beefCache'
    )
    // A 40-hop lineage. Under the per-txid cache it took 40 of 200 slots and
    // six of these evicted the first — the repeat toolbox hits triage named.
    const buildTree = (hops: number) => {
      const beef = new Beef()
      const ids: string[] = []
      let prev: Transaction | null = null
      for (let i = 0; i < hops; i++) {
        const tx = new Transaction()
        if (prev) {
          tx.addInput({
            sourceTXID: prev.id('hex'),
            sourceOutputIndex: 0,
            unlockingScript: LockingScript.fromHex('51'),
          })
        }
        tx.addOutput({ satoshis: 1, lockingScript: LockingScript.fromHex(`51${i.toString(16).padStart(2, '0')}`) })
        beef.mergeRawTx(tx.toBinary())
        ids.push(tx.id('hex'))
        prev = tx
      }
      return { beef, ids }
    }
    const trees = Array.from({ length: 12 }, () => buildTree(40))
    for (const t of trees) rememberBeefTree(t.beef.toBinary())

    // 480 txids across 12 trees — every one still answers from the session.
    for (const t of trees) {
      for (const id of t.ids) expect(peekSessionBeef(id)?.findTxid(id)?.tx).toBeTruthy()
    }
    // No toolbox, no network: the session tree is the answer.
    const wallet = {
      wallet: { storage: { isActiveStorageProvider: () => false } },
    } as unknown as ActiveWallet
    const first = trees[0]!.ids[0]!
    expect((await getLocalBeefForTxid(wallet, first))?.findTxid(first)?.tx).toBeTruthy()
  })

  it('reads a raw body from toolbox storage without assembling a BEEF', async () => {
    const { getLocalTxForTxid } = await import('./beefCache')
    const tx = new Transaction()
    tx.addOutput({ satoshis: 1, lockingScript: LockingScript.fromHex('51') })
    const txid = tx.id('hex')
    const getBeefForTransaction = vi.fn(async () => {
      throw new Error('BEEF assembly must not run for a script probe')
    })
    const getProvenOrRawTx = vi.fn(async (id: string) =>
      id === txid ? { rawTx: tx.toBinary() } : {},
    )
    const wallet = {
      wallet: {
        storage: {
          isActiveStorageProvider: () => true,
          runAsStorageProvider: async (fn: (s: unknown) => Promise<unknown>) =>
            fn({ getBeefForTransaction, getProvenOrRawTx }),
        },
      },
    } as unknown as ActiveWallet
    const got = await getLocalTxForTxid(wallet, txid)
    expect(got?.id('hex')).toBe(txid)
    expect(getProvenOrRawTx).toHaveBeenCalledTimes(1)
    expect(getBeefForTransaction).not.toHaveBeenCalled()
    // Second read is the session memo — storage is not asked again.
    await getLocalTxForTxid(wallet, txid)
    expect(getProvenOrRawTx).toHaveBeenCalledTimes(1)
  })

  it('merges a locally held unconfirmed parent body into the child BEEF', async () => {
    const {
      classifyBeefAncestryGap,
      mergeLocalUnconfirmedAncestry,
      rememberBeefTree,
    } = await import('./beefCache')

    const parent = new Transaction()
    parent.addOutput({
      satoshis: 10_000,
      lockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })
    const parentId = parent.id('hex')
    const parentBeef = new Beef()
    parentBeef.mergeRawTx(parent.toBinary())
    rememberBeefTree(parentBeef.toBinary(), parentId)

    const tip = new Transaction()
    tip.addInput({
      sourceTXID: parentId,
      sourceOutputIndex: 0,
      unlockingScript: LockingScript.fromHex('51'),
    })
    tip.addOutput({ satoshis: 9_900, lockingScript: LockingScript.fromHex('51') })
    const child = new Beef()
    child.mergeTxidOnly(parentId)
    child.mergeTransaction(tip)
    child.atomicTxid = tip.id('hex')
    expect(classifyBeefAncestryGap(child.toBinaryAtomic(tip.id('hex')))).toBe(
      'missing-bodies',
    )

    const wallet = {
      wallet: { storage: { isActiveStorageProvider: () => false } },
    } as unknown as ActiveWallet
    const merged = await mergeLocalUnconfirmedAncestry(
      wallet,
      child.toBinaryAtomic(tip.id('hex')),
    )
    const out = Beef.fromBinary(merged)
    expect(out.findTxid(parentId)?.tx).toBeTruthy()
    expect(out.findTxid(parentId)?.isTxidOnly).toBeFalsy()
    expect(classifyBeefAncestryGap(merged)).not.toBe('missing-bodies')
    // Still AtomicBEEF: internalizeAction takes nothing else, and returning a
    // plain BEEF here stranded every inline peer delivery for good.
    expect(out.atomicTxid).toBe(tip.id('hex'))
  })

  it('re-frames a plain BEEF envelope as AtomicBEEF for its subject', async () => {
    const { atomicBeefForSubject } = await import('./beefCache')

    const parent = new Transaction()
    parent.addOutput({
      satoshis: 10_000,
      lockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })
    const tip = new Transaction()
    tip.addInput({
      sourceTXID: parent.id('hex'),
      sourceOutputIndex: 0,
      unlockingScript: LockingScript.fromHex('51'),
    })
    tip.addOutput({ satoshis: 9_900, lockingScript: LockingScript.fromHex('51') })
    const txid = tip.id('hex')

    const plain = new Beef()
    plain.mergeRawTx(parent.toBinary())
    plain.mergeTransaction(tip)
    expect(Beef.fromBinary(plain.toBinary()).atomicTxid).toBeUndefined()

    const framed = atomicBeefForSubject(plain.toBinary(), txid)
    expect(Beef.fromBinary(framed!).atomicTxid).toBe(txid)

    // A package that does not carry the subject body is a real missing-BEEF case.
    const other = new Beef()
    other.mergeRawTx(parent.toBinary())
    expect(atomicBeefForSubject(other.toBinary(), txid)).toBeUndefined()
    expect(atomicBeefForSubject(undefined, txid)).toBeUndefined()
    expect(atomicBeefForSubject([1, 2, 3], txid)).toBeUndefined()
  })

  it('inboxSubjectBeef drops unrelated ancestry so the envelope stays small', async () => {
    const { inboxSubjectBeef } = await import('./beefCache')

    const parent = new Transaction()
    parent.addOutput({
      satoshis: 10_000,
      lockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })
    const tip = new Transaction()
    tip.addInput({
      sourceTXID: parent.id('hex'),
      sourceOutputIndex: 0,
      unlockingScript: LockingScript.fromHex('51'),
    })
    tip.addOutput({ satoshis: 9_900, lockingScript: LockingScript.fromHex('51') })
    const txid = tip.id('hex')

    const stray = new Transaction()
    stray.addOutput({
      satoshis: 1,
      lockingScript: LockingScript.fromHex('51'),
    })

    const fat = new Beef()
    fat.mergeRawTx(parent.toBinary())
    fat.mergeTransaction(tip)
    fat.mergeTransaction(stray)

    const inbox = inboxSubjectBeef(fat.toBinary(), txid)
    const inboxBeef = Beef.fromBinary(inbox!)
    expect(inboxBeef.findTxid(txid)?.tx).toBeTruthy()
    expect(inboxBeef.findTxid(parent.id('hex'))?.tx).toBeTruthy()
    expect(inboxBeef.findTxid(stray.id('hex'))?.tx).toBeFalsy()
  })

  it('uses caller-ready BEEF without fetching when already broadcast-safe', async () => {
    const { hydrateInputBeef, resetBeefCacheForTests } = await import('./beefCache')
    resetBeefCacheForTests()

    const parent = new Transaction()
    parent.addOutput({
      satoshis: 10_000,
      lockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })
    const parentId = parent.id('hex')
    const parentProof = new MerklePath(800_001, [
      [
        { offset: 0, hash: parentId, txid: true },
        { offset: 1, duplicate: true },
      ],
    ])

    const tip = new Transaction()
    tip.addInput({
      sourceTXID: parentId,
      sourceOutputIndex: 0,
      unlockingScript: LockingScript.fromHex('51'),
    })
    tip.addOutput({
      satoshis: 9_900,
      lockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })

    const ready = new Beef()
    ready.mergeRawTx(parent.toBinary())
    ready.mergeBump(parentProof)
    ready.mergeTransaction(tip)
    expect(ready.verifyValid(false).valid).toBe(true)

    const getBeefForTxid = vi.fn(async () => {
      throw new Error('indexer should not be called')
    })
    const wallet = {
      wallet: { storage: { isActiveStorageProvider: () => false } },
      services: { getBeefForTxid },
    } as unknown as ActiveWallet

    const shaped = await hydrateInputBeef(wallet, ready)
    expect(shaped).toBeTruthy()
    expect(getBeefForTxid).not.toHaveBeenCalled()
  })

  it('hydrates missing parents with proofs — never leaves txidOnly stubs', async () => {
    const { hydrateInputBeef, incompleteProofTxids, resetBeefCacheForTests } =
      await import('./beefCache')
    resetBeefCacheForTests()

    const parent = new Transaction()
    parent.addOutput({
      satoshis: 10_000,
      lockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })
    const parentId = parent.id('hex')
    const parentProof = new MerklePath(800_001, [
      [
        { offset: 0, hash: parentId, txid: true },
        { offset: 1, duplicate: true },
      ],
    ])

    const tip = new Transaction()
    tip.addInput({
      sourceTXID: parentId,
      sourceOutputIndex: 0,
      unlockingScript: LockingScript.fromHex('51'),
    })
    tip.addOutput({
      satoshis: 9_900,
      lockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })
    const tipId = tip.id('hex')

    const wrap = new Beef()
    wrap.mergeTransaction(tip)
    expect(wrap.verifyValid(false).valid).toBe(false)
    expect(incompleteProofTxids(wrap)).toContain(parentId)

    const getBeefForTxid = vi.fn(async () => {
      const proved = new Beef()
      proved.mergeRawTx(parent.toBinary())
      proved.mergeBump(parentProof)
      return proved
    })
    const wallet = {
      services: { getBeefForTxid },
    } as unknown as ActiveWallet

    const shaped = await hydrateInputBeef(wallet, wrap)
    expect(shaped).toBeTruthy()
    expect(getBeefForTxid).toHaveBeenCalledWith(parentId)
    const beef = Beef.fromBinary(shaped!)
    expect(beef.findTxid(tipId)?.tx).toBeTruthy()
    expect(beef.findTxid(parentId)?.tx).toBeTruthy()
    expect(beef.findTxid(parentId)?.isTxidOnly).toBeFalsy()
    expect(incompleteProofTxids(beef)).toEqual([])
    expect(beef.verifyValid(false).valid).toBe(true)
  })

  it('replies to createAction with AtomicBEEF even when hydration returns plain BEEF', async () => {
    const { cacheCreateActionBeef, resetBeefCacheForTests } = await import('./beefCache')
    resetBeefCacheForTests()

    const parent = new Transaction()
    parent.addOutput({
      satoshis: 10_000,
      lockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })
    const parentId = parent.id('hex')
    const parentProof = new MerklePath(800_001, [
      [
        { offset: 0, hash: parentId, txid: true },
        { offset: 1, duplicate: true },
      ],
    ])

    const tip = new Transaction()
    tip.addInput({
      sourceTXID: parentId,
      sourceOutputIndex: 0,
      unlockingScript: LockingScript.fromHex('51'),
    })
    tip.addOutput({
      satoshis: 9_900,
      lockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })
    const tipId = tip.id('hex')

    // Already broadcast-safe, so hydration succeeds on its first pass and hands
    // back plain bytes — the common case that used to strip the BRC-95 prefix.
    const ready = new Beef()
    ready.mergeRawTx(parent.toBinary())
    ready.mergeBump(parentProof)
    ready.mergeTransaction(tip)

    const wallet = {
      wallet: { storage: { isActiveStorageProvider: () => false } },
      services: {
        getBeefForTxid: vi.fn(async () => {
          throw new Error('indexer should not be called')
        }),
      },
    } as unknown as ActiveWallet

    // The trap this guards: the shaper drops the prefix, so accepting its
    // bytes unframed is what handed apps a package they could not parse.
    const { hydrateInputBeef } = await import('./beefCache')
    const shaped = await hydrateInputBeef(wallet, Beef.fromBinary(ready.toBinary()))
    expect(shaped).toBeTruthy()
    expect(Beef.fromBinary(shaped!).atomicTxid).toBeUndefined()

    const packed = await cacheCreateActionBeef(wallet, tipId, { tx: ready.toBinary() })
    expect(packed).toBeTruthy()

    const { isAtomicBeefFor } = await import('./beefCache')
    expect(isAtomicBeefFor(packed!, tipId)).toBe(true)
    expect(Beef.fromBinary(packed!).findTxid(tipId)?.tx).toBeTruthy()
  })

  it('completes a lean peer package with the parent the toolbox validator demands', async () => {
    const { atomicBeefMissingParents, completeAtomicBeefForSubject, rememberBeefBinary } =
      await import('./beefCache')
    const { Validation } = await import('@bsv/sdk')

    // grandparent (mined, proven) → parent (unmined, ours) → tip (the hop)
    const grandparent = new Transaction()
    grandparent.addOutput({
      satoshis: 20_000,
      lockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })
    const grandparentId = grandparent.id('hex')
    const grandparentProof = new MerklePath(800_003, [
      [{ offset: 0, hash: grandparentId, txid: true }, { offset: 1, duplicate: true }],
    ])

    const parent = new Transaction()
    parent.addInput({
      sourceTXID: grandparentId,
      sourceOutputIndex: 0,
      unlockingScript: LockingScript.fromHex('51'),
    })
    parent.addOutput({
      satoshis: 15_000,
      lockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })
    const parentId = parent.id('hex')

    const tip = new Transaction()
    tip.addInput({
      sourceTXID: parentId,
      sourceOutputIndex: 0,
      unlockingScript: LockingScript.fromHex('51'),
    })
    tip.addOutput({
      satoshis: 1,
      lockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })
    const tipId = tip.id('hex')

    // What the sender shipped: the hop alone, framed for itself.
    const lean = new Beef()
    lean.mergeTransaction(tip)
    const leanAtomic = lean.toBinaryAtomic(tipId)

    const internalizeArgs = (atomic: number[]) => ({
      tx: atomic,
      description: 'Receive token',
      labels: ['bsv21'],
      outputs: [
        {
          outputIndex: 0,
          protocol: 'basket insertion' as const,
          insertionRemittance: { basket: 'bsv21' },
        },
      ],
    })

    // The SDK refuses exactly this — the message the Android bucket carried.
    expect(() => Validation.validateInternalizeActionArgs(internalizeArgs(leanAtomic))).toThrow(
      /complete, exactly framed Atomic BEEF/,
    )
    expect(atomicBeefMissingParents(leanAtomic, tipId)).toEqual([parentId])

    // Our own signed parent is local; the mined grandparent has a proof.
    const parentBeef = new Beef()
    parentBeef.mergeRawTx(grandparent.toBinary())
    parentBeef.mergeBump(grandparentProof)
    parentBeef.mergeTransaction(parent)
    rememberBeefBinary(parentId, parentBeef.toBinary())

    const getBeefForTxid = vi.fn(async () => {
      throw new Error('indexer should not be called for a locally held parent')
    })
    const wallet = {
      wallet: { storage: { isActiveStorageProvider: () => false } },
      services: { getBeefForTxid },
    } as unknown as ActiveWallet

    const done = await completeAtomicBeefForSubject(wallet, leanAtomic, tipId)
    expect(done.missing).toEqual([])
    expect(done.completed).toEqual([parentId])
    expect(getBeefForTxid).not.toHaveBeenCalled()
    expect(() =>
      Validation.validateInternalizeActionArgs(internalizeArgs(done.atomic!)),
    ).not.toThrow()
    expect(Beef.fromBinary(done.atomic!).atomicTxid).toBe(tipId)
  })

  it('reports the parent it could not find so the settle refuses by name', async () => {
    const { completeAtomicBeefForSubject } = await import('./beefCache')

    const parentId = 'ef'.repeat(32)
    const tip = new Transaction()
    tip.addInput({
      sourceTXID: parentId,
      sourceOutputIndex: 0,
      unlockingScript: LockingScript.fromHex('51'),
    })
    tip.addOutput({
      satoshis: 1,
      lockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })
    const tipId = tip.id('hex')
    const lean = new Beef()
    lean.mergeTransaction(tip)

    const wallet = {
      wallet: { storage: { isActiveStorageProvider: () => false } },
      services: {
        getBeefForTxid: vi.fn(async () => {
          throw new Error('not found')
        }),
        getRawTx: vi.fn(async () => ({ rawTx: undefined })),
      },
    } as unknown as ActiveWallet

    const done = await completeAtomicBeefForSubject(wallet, lean.toBinaryAtomic(tipId), tipId)
    expect(done.missing).toEqual([parentId])
    expect(done.completed).toEqual([])
    expect(done.atomic?.length).toBeGreaterThan(0)
  })

  it('tells an AtomicBEEF reply apart from a plain BEEF carrying the same txs', async () => {
    const { isAtomicBeefFor } = await import('./beefCache')

    const parent = new Transaction()
    parent.addOutput({
      satoshis: 10_000,
      lockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })
    const parentId = parent.id('hex')

    const tip = new Transaction()
    tip.addInput({
      sourceTXID: parentId,
      sourceOutputIndex: 0,
      unlockingScript: LockingScript.fromHex('51'),
    })
    tip.addOutput({
      satoshis: 9_900,
      lockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })
    const tipId = tip.id('hex')

    const beef = new Beef()
    beef.mergeRawTx(parent.toBinary())
    beef.mergeTransaction(tip)

    // Same transactions either way — only the framing differs, which is
    // precisely what a subject-txid verifier rejects.
    expect(isAtomicBeefFor(beef.toBinary(), tipId)).toBe(false)
    expect(isAtomicBeefFor(beef.toBinaryAtomic(tipId), tipId)).toBe(true)
    // Framed for a different subject is not framed for this one.
    expect(isAtomicBeefFor(beef.toBinaryAtomic(tipId), parentId)).toBe(false)
    expect(isAtomicBeefFor([], tipId)).toBe(false)
  })

  it('remembers a just-created settle BEEF so the next send skips the indexer', async () => {
    const { getBeefForTxidCached, rememberBeefBinary, resetBeefCacheForTests } =
      await import('./beefCache')
    resetBeefCacheForTests()

    const tx = new Transaction()
    tx.addOutput({
      satoshis: 1,
      lockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })
    const txid = tx.id('hex')
    const beef = new Beef()
    beef.mergeRawTx(tx.toBinary())
    rememberBeefBinary(txid, beef.toBinary())

    const getBeefForTxid = vi.fn(async () => {
      throw new Error('indexer should not be called')
    })
    const wallet = {
      wallet: { storage: { isActiveStorageProvider: () => false } },
      services: { getBeefForTxid },
    } as unknown as ActiveWallet

    const got = await getBeefForTxidCached(wallet, txid)
    expect(got.findTxid(txid)?.tx).toBeTruthy()
    expect(getBeefForTxid).not.toHaveBeenCalled()
  })

  it('keeps an unmined token body without hunting merkle proofs', async () => {
    const { buildMergedInputBeef, rememberBeefBinary, resetBeefCacheForTests } =
      await import('./beefCache')
    resetBeefCacheForTests()

    const tx = new Transaction()
    tx.addOutput({
      satoshis: 1,
      lockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })
    const txid = tx.id('hex')
    const beef = new Beef()
    beef.mergeRawTx(tx.toBinary())
    rememberBeefBinary(txid, beef.toBinary())

    const getBeefForTxid = vi.fn(async () => {
      throw new Error('indexer should not be called')
    })
    const wallet = {
      wallet: { storage: { isActiveStorageProvider: () => false } },
      services: { getBeefForTxid },
    } as unknown as ActiveWallet

    const merged = await buildMergedInputBeef(
      wallet,
      [`${txid}.0`],
      (op) => op,
      { needProof: false, allowUnprovenRawTx: true, hydrate: false },
    )
    expect(Beef.fromBinary(merged).findTxid(txid)?.tx).toBeTruthy()
    expect(getBeefForTxid).not.toHaveBeenCalled()
  })

  it('reloads a persisted settle BEEF after the session cache is cleared', async () => {
    const {
      getBeefForTxidCached,
      rememberBeefBinary,
      resetBeefCacheForTests,
      resetDurableBeefForTests,
    } = await import('./beefCache')
    resetDurableBeefForTests()
    resetBeefCacheForTests()

    const tx = new Transaction()
    tx.addOutput({
      satoshis: 1,
      lockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })
    tx.addOutput({
      satoshis: 2,
      lockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })
    const txid = tx.id('hex')
    const beef = new Beef()
    beef.mergeRawTx(tx.toBinary())
    rememberBeefBinary(txid, beef.toBinary())
    resetBeefCacheForTests()

    const getBeefForTxid = vi.fn(async () => {
      throw new Error('indexer should not be called')
    })
    const wallet = {
      wallet: { storage: { isActiveStorageProvider: () => false } },
      services: { getBeefForTxid },
    } as unknown as ActiveWallet

    const got = await getBeefForTxidCached(wallet, txid)
    expect(got.findTxid(txid)?.tx).toBeTruthy()
    expect(getBeefForTxid).not.toHaveBeenCalled()
  })

  it('retries an inbound item hint after seconds, not the global ten-minute backoff', async () => {
    const { isAtomicBeefInBackoff, noteAtomicBeefFailure } = await import(
      './beefCache'
    )
    const now = 1_700_000_000_000
    const itemTxid = 'c'.repeat(64)
    const ordinaryTxid = 'd'.repeat(64)
    const clock = vi.spyOn(Date, 'now').mockReturnValue(now)
    try {
      noteAtomicBeefFailure(itemTxid, new Error('not found'), {
        purpose: 'inboundItemHint',
      })
      noteAtomicBeefFailure(ordinaryTxid, new Error('indexer miss'))

      expect(isAtomicBeefInBackoff(itemTxid, now + 9_999)).toBe(true)
      expect(isAtomicBeefInBackoff(itemTxid, now + 10_001)).toBe(false)
      expect(isAtomicBeefInBackoff(ordinaryTxid, now + 10_001)).toBe(true)
    } finally {
      clock.mockRestore()
    }
  })

  it('incompleteProofTxids stops at proven transactions and does not chase mined grandparents', async () => {
    const { incompleteProofTxids } = await import('./beefCache')
    const { MerklePath } = await import('@bsv/sdk')

    const grandparent = new Transaction()
    grandparent.addOutput({
      satoshis: 10_000,
      lockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })
    const parent = new Transaction()
    parent.addInput({
      sourceTransaction: grandparent,
      sourceOutputIndex: 0,
      unlockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })
    parent.addOutput({
      satoshis: 9_000,
      lockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })
    const child = new Transaction()
    child.addInput({
      sourceTransaction: parent,
      sourceOutputIndex: 0,
      unlockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })
    child.addOutput({
      satoshis: 8_000,
      lockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })

    const beef = new Beef()
    beef.mergeRawTx(parent.toBinary())
    beef.mergeBump(new MerklePath(850_001, [[{ offset: 0, hash: parent.id('hex'), txid: true }]]))
    beef.mergeRawTx(child.toBinary())

    // Parent has a valid BUMP, so its missing grandparent MUST NOT be requested.
    expect(incompleteProofTxids(beef)).toEqual([])
  })

  it('mergeLocalUnconfirmedAncestry upgrades newly-proven ancestors and prunes bulky grandparents', async () => {
    const {
      mergeLocalUnconfirmedAncestry,
      rememberBeefBinary,
      resetBeefCacheForTests,
      resetDurableBeefForTests,
    } = await import('./beefCache')
    const { MerklePath, Script } = await import('@bsv/sdk')
    resetDurableBeefForTests()
    resetBeefCacheForTests()

    // Build bulky grandparent (30 KB OP_RETURN) -> parent -> child.
    const grandparent = new Transaction()
    grandparent.addOutput({
      satoshis: 10_000,
      lockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })
    grandparent.addOutput({
      satoshis: 0,
      lockingScript: Script.fromASM(`OP_FALSE OP_RETURN ${'ab'.repeat(30_000)}`),
    })
    const parent = new Transaction()
    parent.addInput({
      sourceTransaction: grandparent,
      sourceOutputIndex: 0,
      unlockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })
    parent.addOutput({
      satoshis: 9_000,
      lockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })
    const child = new Transaction()
    child.addInput({
      sourceTransaction: parent,
      sourceOutputIndex: 0,
      unlockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })
    child.addOutput({
      satoshis: 8_000,
      lockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })

    const bloated = new Beef()
    bloated.mergeRawTx(grandparent.toBinary())
    bloated.mergeRawTx(parent.toBinary())
    bloated.mergeRawTx(child.toBinary())
    const bloatedAtomic = bloated.toBinaryAtomic(child.id('hex'))
    expect(bloatedAtomic.length).toBeGreaterThan(30_000)

    // Local cache now holds a proven BEEF (with BUMP) for parent.
    const provenParent = new Beef()
    provenParent.mergeRawTx(parent.toBinary())
    provenParent.mergeBump(
      new MerklePath(850_002, [[{ offset: 0, hash: parent.id('hex'), txid: true }]]),
    )
    rememberBeefBinary(parent.id('hex'), provenParent.toBinaryAtomic(parent.id('hex')))

    const wallet = {
      wallet: { storage: { isActiveStorageProvider: () => false } },
      services: {},
    } as unknown as ActiveWallet

    const slimAtomic = await mergeLocalUnconfirmedAncestry(wallet, bloatedAtomic)
    expect(slimAtomic.length).toBeLessThan(2_000)
    const parsed = Beef.fromBinary(slimAtomic)
    expect(parsed.findTxid(child.id('hex'))?.tx).toBeTruthy()
    expect(parsed.findTxid(parent.id('hex'))?.bumpIndex).toBe(0)
    expect(parsed.findTxid(grandparent.id('hex'))).toBeUndefined()
  })

  it('pruneBeefForTxids stops at proven transactions and drops mined ancestors', async () => {
    const { pruneBeefForTxids } = await import('../../packages/wallet-engine/src/utility/beefForTxids')
    const { MerklePath, Script } = await import('@bsv/sdk')

    const grandparent = new Transaction()
    grandparent.addOutput({
      satoshis: 10_000,
      lockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })
    grandparent.addOutput({
      satoshis: 0,
      lockingScript: Script.fromASM(`OP_FALSE OP_RETURN ${'cd'.repeat(20_000)}`),
    })
    const parent = new Transaction()
    parent.addInput({
      sourceTransaction: grandparent,
      sourceOutputIndex: 0,
      unlockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })
    parent.addOutput({
      satoshis: 9_000,
      lockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })
    const child = new Transaction()
    child.addInput({
      sourceTransaction: parent,
      sourceOutputIndex: 0,
      unlockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })
    child.addOutput({
      satoshis: 8_000,
      lockingScript: new P2PKH().lock(PrivateKey.fromRandom().toPublicKey().toHash()),
    })

    const beef = new Beef()
    beef.mergeRawTx(grandparent.toBinary())
    beef.mergeRawTx(parent.toBinary())
    beef.mergeBump(new MerklePath(850_003, [[{ offset: 0, hash: parent.id('hex'), txid: true }]]))
    beef.mergeRawTx(child.toBinary())

    const pruned = pruneBeefForTxids(beef, [child.id('hex')])
    expect(pruned).toBeTruthy()
    expect(pruned!.findTxid(child.id('hex'))?.tx).toBeTruthy()
    expect(pruned!.findTxid(parent.id('hex'))?.bumpIndex).toBe(0)
    expect(pruned!.findTxid(grandparent.id('hex'))).toBeUndefined()
    expect(pruned!.toBinary().length).toBeLessThan(2_000)
  })
})
