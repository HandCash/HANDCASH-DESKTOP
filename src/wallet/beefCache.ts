/**
 * Session cache for `getBeefForTxid`.
 *
 * Collectable signing asks for the same tip (and often the same latch / origin /
 * proof) several times in one send: input BEEF, provenance rebuild, genesis
 * origin script, settle rebuild. Each round trip is a storage-provider call, and
 * a mined transaction body never changes, so paying for it more than once is
 * pure latency. Hits are held for the life of a sync/send window; misses are not
 * cached, so a transient outage does not pin a wrong answer.
 *
 * Wallet-created settles (self-send NFT) also persist Atomic BEEF durably —
 * delayed broadcast is not yet in the indexer, and toolbox storage may not
 * expose `getBeefForTransaction` until proven.
 */
import { withTimeout } from './timing'
import { errorText } from './errorText'
import { Beef, Transaction, Utils } from '@bsv/sdk'
import type { ActiveWallet } from './session'
import { durableGetItem, durableRemoveItem, durableSetItem } from './durableStorage'
import { decideChequeBroadcast, type ChequeBroadcastDecision } from './kernel/chequeBroadcast'

export type GetBeefOpts = {
  /**
   * Already-broadcast payment ingest: wrap `getRawTx` (Bitails) as BEEF.
   * Indexer `getBeefForTxid` often exceeds 8s; remittance does not need merkle.
   */
  allowUnprovenRawTx?: boolean
  /**
   * Signing / broadcast: after a local miss, fetch indexer / WoC proof.
   * Token icons, Collect paint, change-script heal, and Refresh omit this.
   */
  needProof?: boolean
}

function callerWantsNetwork(opts?: GetBeefOpts): boolean {
  return opts?.needProof === true || opts?.allowUnprovenRawTx === true
}

async function isKnownRawTxMiss(txid: string): Promise<boolean> {
  try {
    const { peekRawTxLookup } = await import('./oneSatImport')
    return peekRawTxLookup(txid) === 'miss'
  } catch {
    return false
  }
}

async function rememberRawTxMiss(txid: string): Promise<void> {
  try {
    const { rememberRawTxMiss: note } = await import('./oneSatImport')
    note(txid)
  } catch {
    /* optional */
  }
}

export type AtomicBeefPurpose = 'default' | 'inboundItemHint'

const TTL_MS = 10 * 60_000
/**
 * Cached trees, not txids. A tree with forty ancestors used to take forty of
 * the 200 slots, so a launch that walked a few lineages evicted the trees it
 * had just loaded and asked toolbox storage for the same txids again — the
 * repeat `toolbox-storage` hits the Android triage kept naming.
 */
const MAX = 300
/** Per-txid fetch — indexer / WoC must not wedge mint or send forever. */
const BEEF_FETCH_TIMEOUT_MS = 8_000
/** Whole hydrate pass across missing parents. */
const HYDRATE_DEADLINE_MS = 12_000

/**
 * One entry per stored tree, keyed by its subject txid. Bytes are kept as a
 * `Uint8Array`: a `number[]` costs eight bytes per byte in V8, so the old
 * cache held 200 trees at roughly eight times their wire size.
 */
const cache = new Map<string, { at: number; binary: Uint8Array }>()
/**
 * txid → key of the cached tree that contains it. A miss used to `fromBinary`
 * every cached tree; this answers in one read. Dropped with the tree.
 */
const sessionHolder = new Map<string, string>()
const inflight = new Map<string, Promise<Beef>>()
/** One local resolution per txid — screen open and a lineage walk share it. */
const localInflight = new Map<string, Promise<Beef | null>>()
/**
 * Full local misses (session, archive, durable, toolbox). A collectables open
 * re-asked the same absent txid once per hop; the toolbox scan is synchronous
 * IndexedDB, so the repeat was the freeze. Cleared when a BEEF is stored.
 */
const localMissUntil = new Map<string, number>()
/**
 * Five minutes. A one-minute memory expired between the launch bursts, so the
 * same absent parents were asked of toolbox storage again on every screen
 * visit. Anything stored or ingested in the meantime clears the miss.
 */
const LOCAL_MISS_MS = 5 * 60_000
/** One AtomicBEEF build per txid — hydrate must not fan out across tip polls. */
const atomicInflight = new Map<string, Promise<number[]>>()
/** Failed AtomicBEEF builds: do not re-hammer indexer until this epoch. */
const atomicFailUntil = new Map<string, number>()

const ATOMIC_FAIL_BACKOFF_MS = 10 * 60_000
const ATOMIC_NOT_ON_CHAIN_BACKOFF_MS = 60 * 60_000
/**
 * A durable, un-ACK'd inbox hint can arrive just before the sender's silent
 * postBeef. That race is expected, not an indexer outage: retry soon instead of
 * suppressing every five-second inbox poll for ten minutes.
 */
const INBOUND_ITEM_HINT_BACKOFF_MS = 10_000

const DURABLE_PREFIX = 'handcash.createdBeef.'
const DURABLE_INDEX_KEY = 'handcash.createdBeef.index'
const DURABLE_MAX = 16
/** Txids inside the durable index, rebuilt only when that index string changes. */
let durableIndexRaw: string | null = null
let durableContained: Set<string> | null = null

const keyOf = (txid: string): string => txid.trim().toLowerCase()

function persistDurableBeef(txid: string, binary: number[]): void {
  try {
    const key = keyOf(txid)
    if (!/^[0-9a-f]{64}$/.test(key) || binary.length === 0) return
    durableSetItem(DURABLE_PREFIX + key, Utils.toBase64(binary))
    let index: string[] = []
    try {
      const raw = durableGetItem(DURABLE_INDEX_KEY)
      if (raw) index = JSON.parse(raw) as string[]
    } catch {
      index = []
    }
    if (!Array.isArray(index)) index = []
    const next = [key, ...index.filter((id) => id !== key)].slice(0, DURABLE_MAX)
    durableSetItem(DURABLE_INDEX_KEY, JSON.stringify(next))
    // The contained-txid set was built from the previous index.
    durableContained = null
    for (const old of index) {
      if (!next.includes(old)) durableRemoveItem(DURABLE_PREFIX + old)
    }
  } catch {
    // Quota / private mode — session cache still covers this send window.
  }
}

function readDurableBeef(txid: string): Beef | null {
  try {
    const b64 = durableGetItem(DURABLE_PREFIX + keyOf(txid))
    if (!b64) return null
    const beef = Beef.fromBinary(Utils.toArray(b64, 'base64'))
    if (!beef.findTxid(keyOf(txid))?.tx) return null
    storeBeefTree(beef, keyOf(txid))
    return beef
  } catch {
    return null
  }
}

function dropSessionKey(key: string): void {
  cache.delete(key)
  for (const [txid, holder] of sessionHolder) {
    if (holder === key) sessionHolder.delete(txid)
  }
}

/** Every full transaction in a tree, lower-case, in BEEF order. */
function fullTxids(beef: Beef): string[] {
  const out: string[] = []
  for (const btx of beef.txs) {
    const id = String(btx.txid ?? '').toLowerCase()
    if (/^[0-9a-f]{64}$/.test(id) && btx.tx) out.push(id)
  }
  return out
}

/**
 * Store one tree once and index every transaction it contains.
 *
 * `holder` names the entry; callers that asked for a specific txid pass it so
 * a later `read` of that txid is a direct hit. Otherwise the subject — the
 * atomic txid, or the last full tx in BEEF order — names it.
 */
function storeBeefTree(beef: Beef, holder?: string): void {
  const txids = fullTxids(beef)
  if (txids.length === 0) return
  const key =
    (holder && txids.includes(holder) ? holder : undefined) ??
    (beef.atomicTxid && txids.includes(keyOf(beef.atomicTxid))
      ? keyOf(beef.atomicTxid)
      : undefined) ??
    txids.at(-1)!
  if (cache.size >= MAX && !cache.has(key)) {
    const oldest = cache.keys().next().value
    if (oldest != null) dropSessionKey(oldest)
  }
  cache.set(key, { at: Date.now(), binary: Uint8Array.from(beef.toBinary()) })
  for (const id of txids) {
    // A tree that carries the tx supersedes an index into a tree that may
    // have carried it only by reference.
    sessionHolder.set(id, key)
    localMissUntil.delete(id)
  }
}

function read(txid: string): Beef | null {
  const key = keyOf(txid)
  const holder = sessionHolder.get(key) ?? key
  const hit = cache.get(holder)
  if (!hit) {
    sessionHolder.delete(key)
    return null
  }
  if (Date.now() - hit.at >= TTL_MS) {
    dropSessionKey(holder)
    return null
  }
  const beef = Beef.fromBinary(Array.from(hit.binary))
  if (beef.findTxid(key)?.tx) return beef
  sessionHolder.delete(key)
  return null
}

function write(txid: string, beef: Beef): void {
  storeBeefTree(beef, keyOf(txid))
}

/** Stop answering `txid` from the session cache; a direct entry is dropped. */
function forgetSessionTxid(txid: string): void {
  const key = keyOf(txid)
  const holder = sessionHolder.get(key)
  if (holder == null || holder === key) dropSessionKey(key)
  else sessionHolder.delete(key)
}

export function peekSessionBeef(txid: string): Beef | null {
  return read(txid) ?? readDurableBeef(txid)
}

/** Remember a BEEF that was already fetched or built elsewhere in this send. */
export function rememberBeef(txid: string, beef: Beef): void {
  if (!txid || !beef.findTxid(keyOf(txid))?.tx) return
  write(txid, beef)
}

/**
 * Cache every full tx in an Atomic BEEF (tip + latch share a settle tx).
 * When `persistTxid` is set, also keep that settle body across restarts.
 */
export function rememberBeefTree(binary: number[] | undefined | null, persistTxid?: string): void {
  if (!binary?.length) return
  try {
    const beef = Beef.fromBinary(binary)
    storeBeefTree(beef)
    const persist = persistTxid?.trim().toLowerCase()
    if (persist && /^[0-9a-f]{64}$/.test(persist) && beef.findTxid(persist)?.tx) {
      persistDurableBeef(persist, binary)
    }
  } catch {
    // Ignore malformed binaries — the next fetch will recover.
  }
}

export function rememberBeefBinary(txid: string, binary: number[]): void {
  rememberBeefTree(binary, txid)
}

function indexBeefTree(beef: Beef, holder?: string): void {
  try {
    storeBeefTree(beef, holder)
  } catch {
    /* session index is best-effort */
  }
}

/**
 * Any cached BEEF whose tree already contains this tx — no network.
 *
 * Trees are indexed by every txid they contain when stored, so a miss is one
 * map lookup. Parsing every cached BEEF here made each absent hop on the
 * collectables screen a multi-second main-thread stall.
 */
function findSessionBeef(txid: string): Beef | null {
  return read(txid)
}

/**
 * Whether `txid` sits inside any durable created BEEF.
 *
 * The index holds at most 16 bodies. Parsing all of them on every lookup —
 * once per lineage hop — was most of `beef local-lookup`. The contained set
 * is rebuilt only when the index string changes.
 */
function durableContains(txid: string): boolean {
  let raw = ''
  try {
    raw = durableGetItem(DURABLE_INDEX_KEY) ?? ''
  } catch {
    raw = ''
  }
  if (durableContained == null || raw !== durableIndexRaw) {
    durableIndexRaw = raw
    const contained = new Set<string>()
    let index: string[] = []
    try {
      const parsed: unknown = raw ? JSON.parse(raw) : []
      if (Array.isArray(parsed)) {
        index = parsed.filter((id): id is string => typeof id === 'string')
      }
    } catch {
      index = []
    }
    for (const id of index) {
      const beef = readDurableBeef(id)
      if (!beef) continue
      for (const btx of beef.txs) {
        const tid = String(btx.txid ?? '').toLowerCase()
        if (/^[0-9a-f]{64}$/.test(tid) && btx.tx) contained.add(tid)
      }
    }
    durableContained = contained
  }
  return durableContained.has(txid)
}

/** Durable created BEEF keyed by tip — scan the tree for genesis / parents. */
function findDurableBeef(txid: string): Beef | null {
  const key = keyOf(txid)
  const direct = readDurableBeef(key)
  if (direct?.findTxid(key)?.tx) return direct
  if (!durableContains(key)) return null
  return findSessionBeef(key)
}

/**
 * Shortest local lookup worth a log line. Log triage turns
 * `local-lookup done <N>ms` into a span and measures freeze time inside it;
 * the source that answered says which store was slow.
 */
const LOCAL_LOOKUP_REPORT_MS = 250

function reportLocalLookup(txid: string, startedAt: number, source: string): void {
  const ms = Date.now() - startedAt
  if (ms < LOCAL_LOOKUP_REPORT_MS) return
  console.info(`[beef] local-lookup done ${ms}ms — ${source} ${txid.slice(0, 8)}`)
}

export type LocalBeefOptions = {
  /**
   * Consult toolbox storage after the in-memory and durable copies.
   *
   * That scan is synchronous IndexedDB on the renderer thread. Lineage walks
   * and item-art paint pass `false` while chain ingest is active so opening
   * Collectables does not queue one scan per hop on top of ingest; they fall
   * through to the network fetch they were going to make anyway. A skipped
   * scan is not a miss — the tx may still be in the toolbox.
   */
  toolbox?: boolean
}

/** Session cache + durable created BEEF + toolbox storage. No network. */
export async function getLocalBeefForTxid(
  wallet: ActiveWallet,
  txid: string,
  opts?: LocalBeefOptions,
): Promise<Beef | null> {
  const key = keyOf(txid)
  const cached = findSessionBeef(key)
  if (cached) return cached
  // A display lookup that did not consult the toolbox must not join, or be
  // answered by, a full lookup's miss.
  if (opts?.toolbox === false) return resolveLocalBeef(wallet, key, opts)
  const until = localMissUntil.get(key)
  if (until != null && Date.now() < until) return null
  const pending = localInflight.get(key)
  if (pending) return pending
  const run = resolveLocalBeef(wallet, key, opts).finally(() => {
    if (localInflight.get(key) === run) localInflight.delete(key)
  })
  localInflight.set(key, run)
  return run
}

async function resolveLocalBeef(
  wallet: ActiveWallet,
  key: string,
  opts?: LocalBeefOptions,
): Promise<Beef | null> {
  const startedAt = Date.now()
  const finish = (beef: Beef | null, source: string): Beef | null => {
    if (beef) {
      indexBeefTree(beef, key)
      localMissUntil.delete(key)
    } else if (opts?.toolbox !== false && !findSessionBeef(key)) {
      localMissUntil.set(key, Date.now() + LOCAL_MISS_MS)
    }
    reportLocalLookup(key, startedAt, beef ? source : 'miss')
    return beef
  }
  try {
    const { signedChequeAtomic } = await import('./signedChequeArchive')
    const archived = signedChequeAtomic(key)
    if (archived?.length) {
      const beef = Beef.fromBinary(archived)
      if (beef.findTxid(key)?.tx) return finish(beef, 'cheque-archive')
    }
  } catch {
    /* archive is optional for inbound lookups */
  }
  const durable = findDurableBeef(key)
  if (durable) return finish(durable, 'durable-created')
  if (opts?.toolbox === false) return finish(null, 'miss')
  const storageStarted = Date.now()
  const local = await getBeefFromLocalStorage(wallet, key)
  if (local) return finish(local, 'toolbox-storage')
  // A timeout is not absence. The read was still running because the thread
  // was busy; caching it as a miss would hide a local unconfirmed tx.
  if (Date.now() - storageStarted >= BEEF_FETCH_TIMEOUT_MS - 250) {
    reportLocalLookup(key, startedAt, 'toolbox-timeout')
    return null
  }
  return finish(null, 'miss')
}

/**
 * Local raw transaction, no proof, no network.
 *
 * Callers that only decode a script — inscription sniffing, token transfer
 * probes, ticker-icon checks — used to ask {@link getLocalBeefForTxid}, which
 * asks toolbox storage to *assemble a BEEF*: every ancestor plus its BUMP,
 * loaded synchronously on the renderer thread. Once per legacy-scan UTXO that
 * was the `toolbox-storage` freeze under `chainIngest·legacy-ingest`. A single
 * transaction is two indexed row reads (`getProvenOrRawTx`).
 */
export async function getLocalTxForTxid(
  wallet: ActiveWallet,
  txid: string,
  opts?: { ignoreMiss?: boolean },
): Promise<Transaction | null> {
  const key = keyOf(txid)
  const startedAt = Date.now()
  const local = await getLocalBeefForTxid(wallet, key, { toolbox: false })
  const held = local?.findTxid(key)?.tx
  if (held) return held
  const memo = rawTxMemo.get(key)
  if (memo) return Transaction.fromBinary(Array.from(memo))
  // A display lookup that missed before the transaction was stored must not
  // hide the body for five minutes. Icon art is one of those lookups: the
  // inscription exists in toolbox the moment we sign it.
  if (!opts?.ignoreMiss) {
    const until = localMissUntil.get(key)
    if (until != null && Date.now() < until) return null
  }
  const pending = rawTxInflight.get(key)
  if (pending) return pending
  const run = readToolboxRawTx(wallet, key, startedAt).finally(() => {
    if (rawTxInflight.get(key) === run) rawTxInflight.delete(key)
  })
  rawTxInflight.set(key, run)
  return run
}

/** {@link getLocalTxForTxid} as hex, for callers that parse it themselves. */
export async function getLocalRawTxHex(
  wallet: ActiveWallet,
  txid: string,
): Promise<string | null> {
  const tx = await getLocalTxForTxid(wallet, txid)
  return tx ? tx.toHex() : null
}

/**
 * Raw bodies read from toolbox storage this session. They stay out of the
 * BEEF cache on purpose: an unproven body there would answer a signing-path
 * lookup that the toolbox could have answered with the proven copy.
 */
const rawTxMemo = new Map<string, Uint8Array>()
const rawTxInflight = new Map<string, Promise<Transaction | null>>()
const RAW_TX_MEMO_MAX = 600

async function readToolboxRawTx(
  wallet: ActiveWallet,
  key: string,
  startedAt: number,
): Promise<Transaction | null> {
  try {
    const storageApi = wallet.wallet.storage
    if (!storageApi?.isActiveStorageProvider?.()) return null
    if (typeof storageApi.runAsStorageProvider !== 'function') return null
    const rawTx = await withTimeout(
      storageApi.runAsStorageProvider(async (storage) => {
        const row = await storage.getProvenOrRawTx(key)
        const bytes = row?.proven?.rawTx ?? row?.rawTx
        return Array.isArray(bytes) && bytes.length > 0 ? bytes : null
      }),
      BEEF_FETCH_TIMEOUT_MS,
      `storage rawTx ${key.slice(0, 8)} timed out after ${BEEF_FETCH_TIMEOUT_MS}ms`,
    )
    if (!rawTx) return null
    const tx = Transaction.fromBinary(rawTx)
    if (tx.id('hex') !== key) return null
    if (rawTxMemo.size >= RAW_TX_MEMO_MAX) {
      const oldest = rawTxMemo.keys().next().value
      if (oldest != null) rawTxMemo.delete(oldest)
    }
    rawTxMemo.set(key, Uint8Array.from(rawTx))
    reportLocalLookup(key, startedAt, 'toolbox-rawtx')
    return tx
  } catch {
    return null
  }
}

async function getBeefFromLocalStorage(
  wallet: ActiveWallet,
  txid: string,
): Promise<Beef | null> {
  try {
    const storageApi = wallet.wallet.storage
    if (!storageApi?.isActiveStorageProvider?.()) return null
    if (typeof storageApi.runAsStorageProvider !== 'function') return null
    // Assembling a BEEF holds the storage-provider lock until the walk
    // finishes. A timeout does not release that lock, so a background miner
    // chase queued behind it keeps the next createAction from signing.
    // Skip the walk while a send needs the lock; the chase still posts.
    const { spendNeedsStorage } = await import('./walletCoordinator')
    if (spendNeedsStorage()) return null
    return await withTimeout(
      storageApi.runAsStorageProvider(async (storage) => {
        if (spendNeedsStorage()) return null
        const beef = await storage.getBeefForTransaction(txid, {
          ignoreServices: true,
        })
        return beef.findTxid(keyOf(txid))?.tx ? beef : null
      }),
      BEEF_FETCH_TIMEOUT_MS,
      `storage BEEF ${txid.slice(0, 8)} timed out after ${BEEF_FETCH_TIMEOUT_MS}ms`,
    )
  } catch {
    return null
  }
}

async function fetchBitailsRawTx(txid: string): Promise<number[] | null> {
  try {
    const res = await withTimeout(
      fetch(`https://api.bitails.io/download/tx/${txid}/hex`, {
        headers: { Accept: 'text/plain' },
      }),
      12_000,
      `bitails hex ${txid.slice(0, 8)} timed out after 12000ms`,
    )
    if (!res.ok) return null
    const hex = (await res.text()).trim()
    if (!/^[0-9a-f]+$/i.test(hex) || hex.length % 2 !== 0) return null
    return Utils.toArray(hex, 'hex')
  } catch {
    return null
  }
}

/**
 * Proof-carrying BEEF straight from WhatsOnChain.
 *
 * The toolbox `getBeefForTxid` composes rawtx + merkle path across providers and
 * routinely exceeds 8s on deep ordinal lineages (Pixel Foxes transfers), while
 * GorillaPool 404s the BEEF for those same transfer txids. WhatsOnChain's `/beef`
 * returns the whole thing — subject tx plus its BUMP — in a few hundred ms, so a
 * lineage walk that would otherwise time out every hop can actually complete.
 *
 * Unlike {@link getBeefFromRawTx} this is a *proven* source (it carries the
 * merkle proof), so it is safe for the BRC-150 proof path, not just raw ingest.
 */
async function fetchWocProvenBeef(
  txid: string,
  chain: ActiveWallet['chain'],
): Promise<Beef | null> {
  const key = keyOf(txid)
  if (!/^[0-9a-f]{64}$/.test(key)) return null
  const base =
    chain === 'test'
      ? 'https://api.whatsonchain.com/v1/bsv/test'
      : 'https://api.whatsonchain.com/v1/bsv/main'
  try {
    const res = await withTimeout(
      fetch(`${base}/tx/${key}/beef`, { headers: { Accept: 'text/plain' } }),
      BEEF_FETCH_TIMEOUT_MS,
      `woc beef ${key.slice(0, 8)} timed out after ${BEEF_FETCH_TIMEOUT_MS}ms`,
    )
    if (!res.ok) return null
    const body = (await res.text()).trim()
    const bytes = /^[0-9a-f]+$/i.test(body)
      ? Utils.toArray(body, 'hex')
      : Utils.toArray(body, 'base64')
    if (!bytes.length) return null
    const beef = Beef.fromBinary(bytes)
    // Must carry the subject tx *and* its proof — a bare rawtx here would defeat
    // the point of preferring this over the raw fallback.
    const entry = beef.findTxid(key)
    if (!entry?.tx || entry.isTxidOnly) return null
    return beef
  } catch {
    return null
  }
}

/** How long the preferred source gets alone before a hedge joins it. */
const BEEF_HEDGE_AFTER_MS = 1_200

/**
 * Resolve `preferred`, starting `hedge` if it has not answered in time.
 *
 * Neither loser is cancelled — a hedge that arrives second still lands in the
 * session cache via its own writer, and the caller may await it rather than
 * issuing a third request.
 */
async function firstBeefOrHedge(
  preferred: Promise<Beef | null>,
  hedge: () => Promise<Beef | null>,
): Promise<Beef | null> {
  const slow = Symbol('slow')
  let timer: ReturnType<typeof setTimeout> | undefined
  const tick = new Promise<typeof slow>((resolve) => {
    timer = setTimeout(() => resolve(slow), BEEF_HEDGE_AFTER_MS)
  })
  try {
    const early = await Promise.race([preferred, tick])
    if (early !== slow) return early
  } finally {
    if (timer) clearTimeout(timer)
  }
  return firstTruthyBeef([preferred, hedge()])
}

/** First source to answer with a BEEF wins; null only when all of them fail. */
async function firstTruthyBeef(
  sources: Promise<Beef | null>[],
): Promise<Beef | null> {
  return new Promise((resolve) => {
    let outstanding = sources.length
    if (outstanding === 0) {
      resolve(null)
      return
    }
    let done = false
    for (const source of sources) {
      void source
        .then((beef) => {
          if (done) return
          if (beef) {
            done = true
            resolve(beef)
          }
        })
        .catch(() => undefined)
        .finally(() => {
          outstanding -= 1
          if (!done && outstanding === 0) resolve(null)
        })
    }
  })
}

async function getBeefFromRawTx(
  wallet: ActiveWallet,
  txid: string,
): Promise<Beef | null> {
  const key = keyOf(txid)
  let raw: number[] | undefined
  try {
    const getRawTx = wallet.services?.getRawTx
    if (typeof getRawTx === 'function') {
      const result = await withTimeout(
        getRawTx(key),
        12_000,
        `rawTx ${key.slice(0, 8)} timed out after 12000ms`,
      )
      if (result?.rawTx?.length) raw = Array.from(result.rawTx)
    }
  } catch {
    /* try Bitails next */
  }
  if (!raw?.length) {
    if (await isKnownRawTxMiss(key)) return null
    const hex = await fetchBitailsRawTx(key)
    if (hex?.length) raw = hex
  }
  if (!raw?.length) return null
  try {
    const beef = new Beef()
    beef.mergeRawTx(raw)
    return beef.findTxid(key)?.tx ? beef : null
  } catch {
    return null
  }
}

function beefHasSubjectTx(beef: Beef, txid: string): boolean {
  return Boolean(beef.findTxid(keyOf(txid))?.tx)
}

/** True when AtomicBEEF for this subject is structurally ready for internalize. */
export function beefIsAtomicReady(beef: Beef, txid: string): boolean {
  const key = keyOf(txid)
  if (!beefHasSubjectTx(beef, key)) return false
  try {
    const atomic = beef.toBinaryAtomic(key)
    const check = Beef.fromBinary(atomic)
    if (!beefHasSubjectTx(check, key)) return false
    // Soft-latch settles have inputs — raw tip-only (0 parents, 0 bumps) fails
    // toolbox internalize with "must be valid AtomicBEEF".
    return check.verifyValid(false).valid
  } catch {
    return false
  }
}

/**
 * Fetch several transactions at once so a later sequential reader finds them.
 *
 * A lineage walk discovers each hop only after fetching the one before it, so it
 * can never overlap its own round trips. Once the path is already known there is
 * nothing to discover, and the same walk replayed over a warm cache costs one
 * batch instead of one trip per hop. Failures are ignored — this decides only
 * how long the walk takes, never whether it succeeds.
 */
export async function warmBeefCache(
  wallet: ActiveWallet,
  txids: string[],
): Promise<void> {
  const cold = [...new Set(txids.map(keyOf))].filter((txid) => !read(txid))
  await Promise.allSettled(
    cold.map((txid) => getBeefForTxidCached(wallet, txid, { needProof: true })),
  )
}

export async function getBeefForTxidCached(
  wallet: ActiveWallet,
  txid: string,
  opts?: GetBeefOpts,
): Promise<Beef> {
  const key = keyOf(txid)
  const localHeld = await getLocalBeefForTxid(wallet, key)
  if (localHeld) {
    const incomplete = incompleteProofTxids(localHeld).length > 0
    // Paint / heal / icons accept a body. Signing upgrades an incomplete proof.
    if (!incomplete || !opts?.needProof) return localHeld
    forgetSessionTxid(key)
  }

  if (!callerWantsNetwork(opts)) {
    throw new Error(
      'Cannot prove the collectable input offline. Try again when connected.',
    )
  }

  if (await isKnownRawTxMiss(key)) {
    throw new Error(
      'Cannot prove the collectable input offline. Try again when connected.',
    )
  }

  const pending = inflight.get(key)
  if (pending) return pending

  const request = (async () => {
    // Prefer indexer / proven BEEF before raw. Raw tip-only used to run first,
    // get cached, then soft-latch internalize failed forever (0 BUMPS / missing
    // parents) — Desktop could not receive mobile→desktop item settles.
    let indexerErr: unknown = null
    let wocHedge: Promise<Beef | null> | null = null
    const getIndexerBeef = wallet.services?.getBeefForTxid?.bind(wallet.services)
    if (getIndexerBeef) {
      // Both sources are proof-carrying, so the only reason to prefer the
      // indexer is that it is usually first. Waiting out its full timeout before
      // asking anyone else cost a receive-side verify 8s per cold path body on
      // deep ordinal lineages. Hedge instead: keep the indexer's preference, and
      // once it is visibly slow let WhatsOnChain race it.
      const indexer = (async () => {
        try {
          const beef = await withTimeout(
            getIndexerBeef(txid),
            BEEF_FETCH_TIMEOUT_MS,
            `indexer BEEF ${txid.slice(0, 8)} timed out after ${BEEF_FETCH_TIMEOUT_MS}ms`,
          )
          return beefHasSubjectTx(beef, key) ? beef : null
        } catch (err) {
          indexerErr = err
          console.warn('[beef] indexer fetch failed; trying WhatsOnChain', key.slice(0, 8), err)
          return null
        }
      })()
      const raced = await firstBeefOrHedge(indexer, () => {
        wocHedge = fetchWocProvenBeef(key, wallet.chain)
        return wocHedge
      })
      if (raced) {
        write(txid, raced)
        return raced
      }
    } else if (!opts?.allowUnprovenRawTx) {
      throw new Error(
        'Cannot prove the collectable input offline. Try again when connected.',
      )
    }

    // Proof-carrying fallback. Runs even without `allowUnprovenRawTx` because it
    // returns a real merkle proof — this is what lets a BRC-150 lineage walk
    // finish when the toolbox service times out or GorillaPool 404s the BEEF.
    const wocProven = await (wocHedge ?? fetchWocProvenBeef(key, wallet.chain))
    if (wocProven) {
      write(txid, wocProven)
      return wocProven
    }
    if (indexerErr && !opts?.allowUnprovenRawTx) throw indexerErr

    if (opts?.allowUnprovenRawTx) {
      const fromRaw = await getBeefFromRawTx(wallet, txid)
      if (fromRaw) {
        const hydratedBin = await hydrateInputBeef(wallet, fromRaw)
        if (hydratedBin?.length) {
          const hydrated = Beef.fromBinary(hydratedBin)
          if (beefHasSubjectTx(hydrated, key)) {
            write(txid, hydrated)
            return hydrated
          }
        }
        // Do not cache tip-only raw — it poisons later AtomicBEEF internalize.
        return fromRaw
      }
    }

    await rememberRawTxMiss(key)
    throw new Error(
      'Cannot prove the collectable input offline. Try again when connected.',
    )
  })().finally(() => {
    inflight.delete(key)
  })

  inflight.set(key, request)
  return request
}

/**
 * AtomicBEEF bytes safe for `internalizeAction` (soft-latch tip+latch / peer
 * item settle). Hydrates parents when the indexer returns a thin body.
 *
 * Dedupes concurrent callers and backs off after failures so a tip poll cannot
 * spawn dozens of parallel 8s indexer hydrates (Desktop ingest loop).
 */
export async function getAtomicBeefBinaryForTxid(
  wallet: ActiveWallet,
  txid: string,
  opts?: { purpose?: AtomicBeefPurpose },
): Promise<number[]> {
  const key = keyOf(txid)
  const until = atomicFailUntil.get(key)
  if (until != null && Date.now() < until) {
    const secs = Math.ceil((until - Date.now()) / 1000)
    throw new Error(
      `AtomicBEEF backoff ${key.slice(0, 12)}… (${secs}s) — indexer miss or not on chain`,
    )
  }

  const pending = atomicInflight.get(key)
  if (pending) return pending

  const request = (async () => {
    try {
      const localAtomic = await getLocalBeefForTxid(wallet, key)
      if (localAtomic && beefIsAtomicReady(localAtomic, key)) {
        atomicFailUntil.delete(key)
        return Array.from(localAtomic.toBinaryAtomic(key))
      }
      const beef = await getBeefForTxidCached(wallet, key, {
        allowUnprovenRawTx: true,
        needProof: true,
      })
      if (beefIsAtomicReady(beef, key)) {
        atomicFailUntil.delete(key)
        return Array.from(beef.toBinaryAtomic(key))
      }
      const hydratedBin = await hydrateInputBeef(wallet, beef)
      if (hydratedBin?.length) {
        const hydrated = Beef.fromBinary(hydratedBin)
        if (beefIsAtomicReady(hydrated, key)) {
          write(key, hydrated)
          atomicFailUntil.delete(key)
          return Array.from(hydrated.toBinaryAtomic(key))
        }
      }
      const fromRaw = await getBeefFromRawTx(wallet, key)
      if (fromRaw) {
        const merged = beef.clone()
        merged.mergeBeef(fromRaw.toBinary())
        const again = await hydrateInputBeef(wallet, merged)
        if (again?.length) {
          const ready = Beef.fromBinary(again)
          if (beefIsAtomicReady(ready, key)) {
            write(key, ready)
            atomicFailUntil.delete(key)
            return Array.from(ready.toBinaryAtomic(key))
          }
        }
      }
      throw new Error(
        `Could not build AtomicBEEF for ${key.slice(0, 12)}… — wait for the indexer, then refresh.`,
      )
    } catch (err) {
      noteAtomicBeefFailure(key, err, opts)
      throw err
    }
  })().finally(() => {
    atomicInflight.delete(key)
  })

  atomicInflight.set(key, request)
  return request
}

export function noteAtomicBeefFailure(
  txid: string,
  err: unknown,
  opts?: { purpose?: AtomicBeefPurpose },
): void {
  const key = keyOf(txid)
  if (!key) return
  const msg = errorText(err)
  if (/AtomicBEEF backoff/i.test(msg)) return
  const ms =
    opts?.purpose === 'inboundItemHint'
      ? INBOUND_ITEM_HINT_BACKOFF_MS
      : /valid transaction on chain|not (?:found|on[ -]?chain)|offline/i.test(
            msg,
          )
        ? ATOMIC_NOT_ON_CHAIN_BACKOFF_MS
        : ATOMIC_FAIL_BACKOFF_MS
  const prev = atomicFailUntil.get(key) ?? 0
  const next = Date.now() + ms
  if (next > prev) atomicFailUntil.set(key, next)
}

export function isAtomicBeefInBackoff(txid: string, now = Date.now()): boolean {
  const until = atomicFailUntil.get(keyOf(txid))
  return until != null && now < until
}

/**
 * Txids that are only stubs or missing as parents — not broadcast-safe.
 *
 * processAction verifies the merged BEEF **without** allowTxidOnly. A txidOnly
 * stub also blocks mergeInputsIntoBeef hydration (`findTxid != null` → skip),
 * which surfaces as "merged Beef failed validation."
 */
function hasMatchingBump(beef: Beef, btx: Beef['txs'][number]): boolean {
  const idx = btx.bumpIndex
  if (idx == null || idx < 0 || idx >= beef.bumps.length) return false
  const leaves = beef.bumps[idx]?.path[0] ?? []
  return leaves.some((leaf) => leaf.hash === btx.txid)
}

export function incompleteProofTxids(beef: Beef): string[] {
  const need = new Set<string>()
  for (const btx of beef.txs) {
    const id = keyOf(btx.txid)
    if (btx.isTxidOnly || !btx.tx) {
      need.add(id)
      continue
    }
    // Proven transactions terminate SPV traversal; never chase mined grandparents.
    if (hasMatchingBump(beef, btx)) continue
    for (const parent of btx.inputTxids ?? []) {
      const pid = keyOf(parent)
      if (!pid) continue
      const found = beef.findTxid(pid)
      if (!found || found.isTxidOnly || !found.tx) need.add(pid)
    }
  }
  const sorted = beef.sortTxs()
  for (const parent of sorted.missingInputs ?? []) {
    need.add(keyOf(String(parent)))
  }
  return [...need].filter(Boolean)
}

function roundTripBroadcastSafe(bin: number[]): number[] | undefined {
  try {
    const check = Beef.fromBinary(bin)
    check.atomicTxid = undefined
    // No allowTxidOnly — must match processAction's verify(chainTracker).
    return check.verifyValid(false).valid ? bin : undefined
  } catch {
    return undefined
  }
}

export type BeefAncestryGap = 'none' | 'unconfirmed-parents' | 'missing-bodies'

/**
 * What this BEEF still needs before it can stand alone at a miner.
 *
 * - `none` — every parent has a body and proofs; post it as-is.
 * - `unconfirmed-parents` — the only gap is a merkle proof for a tx whose body
 *   the BEEF already carries (typically a parent we broadcast seconds ago, e.g. a
 *   token cover split). No indexer can supply that proof until the parent is
 *   mined, so hydrating is futile — it only costs the fetch timeouts.
 * - `missing-bodies` — a parent body is absent or a txidOnly stub, which a fetch
 *   can still supply.
 *
 * An incomplete BEEF earns MissingInputs, which reads exactly like a spent input,
 * so callers must be able to tell those apart before blaming an outpoint.
 */
export function classifyBeefAncestryGap(bin: number[]): BeefAncestryGap {
  try {
    const beef = Beef.fromBinary(bin)
    beef.atomicTxid = undefined
    if (roundTripBroadcastSafe(beef.toBinary())) return 'none'
    const need = incompleteProofTxids(beef)
    // Nothing to fetch, yet still not broadcast-safe — only mining closes this.
    if (need.length === 0) return 'unconfirmed-parents'
    return need.every((txid) => {
      const found = beef.findTxid(txid)
      return Boolean(found?.tx) && !found?.isTxidOnly
    })
      ? 'unconfirmed-parents'
      : 'missing-bodies'
  } catch {
    return 'missing-bodies'
  }
}

export type PreparedBroadcastCheque = {
  atomic: number[]
  decision: Extract<ChequeBroadcastDecision, { kind: 'broadcast' }>
}

/**
 * Cheap local SPV before a signed cheque may seal inputs or hit miners.
 *
 * Merges parent bodies this wallet already signed. Refuses stub parents so we
 * never fire a package miners will call MissingInputs and heal will read as
 * poison. Does not fetch merkle — that is not cheap and cannot exist yet for
 * unconfirmed parents.
 */
export async function prepareBroadcastCheque(
  wallet: ActiveWallet | null | undefined,
  txid: string,
  atomic: number[],
): Promise<PreparedBroadcastCheque> {
  const id = txid.trim().toLowerCase()
  if (!/^[0-9a-f]{64}$/.test(id) || atomic.length === 0) {
    throw new Error('Signed send is missing its transaction body')
  }
  let subjectPresent = false
  try {
    const found = Beef.fromBinary(atomic).findTxid(id)
    subjectPresent = Boolean(found?.tx) && !found?.isTxidOnly
  } catch {
    subjectPresent = false
  }
  const merged =
    wallet && subjectPresent
      ? await mergeLocalUnconfirmedAncestry(wallet, atomic)
      : atomic
  if (wallet && subjectPresent && merged !== atomic) {
    try {
      const found = Beef.fromBinary(merged).findTxid(id)
      subjectPresent = Boolean(found?.tx) && !found?.isTxidOnly
    } catch {
      subjectPresent = false
    }
  }
  const gap = classifyBeefAncestryGap(merged)
  const decision = decideChequeBroadcast({
    subjectBodyPresent: subjectPresent,
    gap,
  })
  if (decision.kind === 'refuse') {
    const detail =
      decision.reason === 'subject-missing'
        ? 'Signed send is missing its transaction body'
        : 'Cannot broadcast: parent transaction bodies are missing (unconfirmed chain, not a spent coin)'
    throw new Error(detail)
  }
  return { atomic: merged, decision }
}

/**
 * Fold locally held unconfirmed parents into this Atomic BEEF.
 *
 * A signed child is a cheque against change that is not mined yet. SPV for that
 * cheque is the parent bodies we already signed, not a merkle proof the chain
 * does not have. Indexers cannot supply those bodies; this wallet can.
 */
export async function mergeLocalUnconfirmedAncestry(
  wallet: ActiveWallet,
  atomic: number[],
): Promise<number[]> {
  if (!atomic.length) return atomic
  try {
    const work = Beef.fromBinary(atomic)
    if (!work.txs?.length) return atomic
    const subject = work.atomicTxid
    work.atomicTxid = undefined
    const upgradedChecked = new Set<string>()
    for (let pass = 0; pass < 16; pass += 1) {
      let added = false
      // First upgrade any unproven ancestor already in `work` that is now proven
      // locally so `toBinaryAtomic(subject)` prunes its mined subtree.
      if (subject) {
        const subjNode = work.findTxid(subject)
        if (subjNode) {
          const visited = new Set<string>([keyOf(subject)])
          const stack = [...(subjNode.inputTxids ?? []).map(keyOf)]
          while (stack.length > 0) {
            const ancId = stack.pop()!
            if (!ancId || visited.has(ancId)) continue
            visited.add(ancId)
            const node = work.findTxid(ancId)
            if (!node || node.isTxidOnly || !node.tx || hasMatchingBump(work, node)) continue
            if (!upgradedChecked.has(ancId)) {
              upgradedChecked.add(ancId)
              const local = await getLocalBeefForTxid(wallet, ancId)
              const localNode = local?.findTxid(ancId)
              if (local && localNode && hasMatchingBump(local, localNode)) {
                work.mergeBeef(local.toBinaryAtomic(ancId))
                work.atomicTxid = undefined
                added = true
                continue
              }
            }
            for (const p of node.inputTxids ?? []) {
              const pid = keyOf(p)
              if (pid && !visited.has(pid)) stack.push(pid)
            }
          }
        }
      }
      const need = incompleteProofTxids(work)
      if (need.length === 0 && !added) break
      for (const txid of need) {
        const local = await getLocalBeefForTxid(wallet, txid)
        const node = local?.findTxid(txid)
        if (!node?.tx || node.isTxidOnly) continue
        work.mergeBeef(local!.toBinary())
        work.atomicTxid = undefined
        added = true
      }
      if (!added) break
    }
    // `toBinary` ignores `atomicTxid` — only `toBinaryAtomic` writes the prefix
    // `internalizeAction` demands. Setting the field and serializing plainly
    // returned a structurally valid BEEF that every peer ingest then refused
    // with "The tx parameter must be valid AtomicBEEF", so an inline delivery
    // could never be internalized: no item, no change, no way to retry.
    const bin = subject ? work.toBinaryAtomic(subject) : work.toBinary()
    return bin.length > 0 ? bin : atomic
  } catch {
    return atomic
  }
}

/**
 * Re-frame any BEEF binary as AtomicBEEF for `txid`.
 *
 * `internalizeAction` accepts nothing else, and the binary reaching ingest came
 * from a peer we do not control — an older build, another wallet, or a lean
 * package assembled for a different subject. Re-framing at the boundary keeps a
 * recoverable delivery out of the permanent-failure path; returns undefined when
 * the subject body is absent, which is a genuine missing-BEEF case.
 */
export function atomicBeefForSubject(
  binary: number[] | undefined,
  txid: string,
): number[] | undefined {
  if (!binary?.length) return undefined
  const id = txid.trim().toLowerCase()
  if (!/^[0-9a-f]{64}$/.test(id)) return undefined
  try {
    const beef = Beef.fromBinary(binary)
    if (!beef.findTxid(id)?.tx) return undefined
    beef.atomicTxid = undefined
    const bin = beef.toBinaryAtomic(id)
    return bin.length > 0 ? bin : undefined
  } catch {
    return undefined
  }
}

/**
 * Parents `internalizeAction` will demand that this AtomicBEEF does not carry.
 *
 * Mirrors the SDK's BRC-95 closure rule (`parseWalletResultAtomicBEEF`): walk
 * from the subject; a transaction with a matching merkle bump, or a txid-only
 * stub, ends the walk; every other input's transaction must be in the package.
 * `Beef.isAtomic` skips absent inputs, so a package can pass our own framing
 * check and still be refused as "not a complete, exactly framed Atomic BEEF" —
 * which is how a self-sent token sat on Receiving for two days (hc-a580a,
 * 438497125f03, 2026-09-29).
 */
export function atomicBeefMissingParents(
  binary: number[] | undefined,
  txid: string,
): string[] {
  if (!binary?.length) return []
  const id = keyOf(txid)
  try {
    const beef = Beef.fromBinary(binary)
    const subject = beef.findTxid(id)
    if (!subject) return []
    const hasMatchingBump = (btx: (typeof beef.txs)[number]): boolean => {
      const idx = btx.bumpIndex
      if (idx == null || idx < 0 || idx >= beef.bumps.length) return false
      const leaves = beef.bumps[idx]?.path[0] ?? []
      return leaves.some((leaf) => leaf.hash === btx.txid)
    }
    const missing = new Set<string>()
    const seen = new Set<string>()
    const stack = [subject]
    while (stack.length > 0) {
      const btx = stack.pop()!
      if (seen.has(btx.txid)) continue
      seen.add(btx.txid)
      if (btx.isTxidOnly || !btx.tx || hasMatchingBump(btx)) continue
      for (const parent of btx.inputTxids ?? []) {
        const pid = keyOf(parent)
        const found = beef.findTxid(pid)
        if (found) stack.push(found)
        else missing.add(pid)
      }
    }
    return [...missing]
  } catch {
    return []
  }
}

/**
 * Frame `binary` as AtomicBEEF for `txid` and fold in the parents the SDK's
 * internalize validator demands — locally signed bodies first, then a proven
 * copy from the network. A settle must never end on framing (rule 7): when the
 * sender shipped a lean package, the parents are either our own unmined change
 * (self-send) or mined transactions any SPV source can prove.
 *
 * Returns the best package it could build and whatever is still missing;
 * callers treat a non-empty `missing` as a named, retryable refusal rather
 * than handing the toolbox a package it will reject.
 */
export async function completeAtomicBeefForSubject(
  wallet: ActiveWallet,
  binary: number[] | undefined,
  txid: string,
): Promise<{ atomic: number[] | undefined; missing: string[]; completed: string[] }> {
  const id = keyOf(txid)
  let atomic = atomicBeefForSubject(binary, id)
  if (!atomic?.length) return { atomic: undefined, missing: [], completed: [] }
  let missing = atomicBeefMissingParents(atomic, id)
  if (missing.length === 0) return { atomic, missing, completed: [] }

  const deadline = Date.now() + HYDRATE_DEADLINE_MS
  const completed: string[] = []
  try {
    const work = Beef.fromBinary(atomic)
    work.atomicTxid = undefined
    for (let pass = 0; pass < 8 && missing.length > 0; pass += 1) {
      let added = false
      for (const parent of missing) {
        if (Date.now() >= deadline) break
        let source: Beef | null = null
        try {
          source = await getLocalBeefForTxid(wallet, parent)
          const node = source?.findTxid(parent)
          if (!node?.tx || node.isTxidOnly) {
            source = await getBeefForTxidCached(wallet, parent, { needProof: true })
          }
        } catch (err) {
          console.warn('[beef] parent fetch failed', parent.slice(0, 12), err)
          source = null
        }
        const node = source?.findTxid(parent)
        if (!source || !node?.tx || node.isTxidOnly) continue
        work.mergeBeef(source.toBinary())
        work.atomicTxid = undefined
        completed.push(parent)
        added = true
      }
      const framed = work.toBinaryAtomic(id)
      if (framed.length > 0) atomic = framed
      missing = atomicBeefMissingParents(atomic, id)
      if (!added || Date.now() >= deadline) break
    }
  } catch (err) {
    console.warn('[beef] ancestry completion failed', id.slice(0, 12), err)
  }
  return { atomic, missing, completed }
}

/**
 * True when these bytes really are AtomicBEEF for `txid`.
 *
 * Checks the serialized form, not what a `Beef` could produce: the prefix must
 * be present (`fromBinary` only sets `atomicTxid` when it parsed one) and the
 * BRC-95 inclusion rule must hold. A package that merely *could* be re-framed
 * is not one a peer can parse.
 */
export function isAtomicBeefFor(binary: number[] | undefined, txid: string): boolean {
  if (!binary?.length) return false
  const id = keyOf(txid)
  try {
    const beef = Beef.fromBinary(binary)
    return beef.atomicTxid === id && beef.isAtomic(id)
  } catch {
    return false
  }
}

/**
 * Package the `tx` an app gets back from `createAction` / `processAction`.
 *
 * The reply is the app's only copy of the transaction, so it must be AtomicBEEF
 * for `txid` (BRC-95): prefix, subject, and nothing outside the subject's
 * dependency closure. Callers that hand these bytes to `internalizeAction`, or
 * to any verifier that re-derives the subject, reject anything else outright.
 *
 * Returns null when no transaction body can be recovered from `result`.
 */
export async function cacheCreateActionBeef(
  wallet: ActiveWallet,
  txid: string,
  result: unknown,
): Promise<number[] | null> {
  if (!result || typeof result !== 'object') return null
  const raw = (result as { tx?: unknown }).tx
  let binary: number[] | null = null
  if (Array.isArray(raw) && raw.every((n) => typeof n === 'number')) {
    binary = raw as number[]
  } else if (raw instanceof Uint8Array) {
    binary = Array.from(raw)
  } else if (typeof raw === 'string' && raw.trim()) {
    try {
      const bin = atob(raw.trim())
      binary = Array.from(bin, (c) => c.charCodeAt(0))
    } catch {
      binary = null
    }
  }
  if (!binary?.length) return null
  const id = txid.trim().toLowerCase()
  let packed = binary
  try {
    const asBeef = Beef.fromBinary(binary)
    asBeef.atomicTxid = undefined
    packed = asBeef.toBinaryAtomic(id)
  } catch {
    try {
      const wrapped = new Beef()
      wrapped.mergeTransaction(Transaction.fromBinary(binary))
      wrapped.atomicTxid = undefined
      packed = wrapped.toBinaryAtomic(id)
    } catch {
      return null
    }
  }
  // Local bodies only. A network proof walk here is the same ancestry fetch
  // `trustSelf: 'known'` just kept out of createAction, and it held the app's
  // reply for the whole indexer round trip. Confirmed parents are already
  // with miners; unconfirmed ones this wallet signed are in local storage.
  packed = await mergeLocalUnconfirmedAncestry(wallet, packed)
  // Check our own work. A structurally wrong reply still answers 200, so it is
  // invisible here and shows up only in the app's verifier — which is how a
  // dropped BRC-95 prefix shipped unnoticed. Repair it if the subject is still
  // there, and say so loudly when it cannot be repaired.
  if (!isAtomicBeefFor(packed, id)) {
    const repaired = atomicBeefForSubject(packed, id)
    if (repaired && isAtomicBeefFor(repaired, id)) {
      console.warn(`[beef] ${id.slice(0, 12)} reply was not AtomicBEEF — re-framed`)
      packed = repaired
    } else {
      console.error(
        `[beef] ${id.slice(0, 12)} reply is not AtomicBEEF — the app cannot parse this transaction`,
      )
    }
  }
  rememberBeefBinary(id, packed)
  return packed
}

/**
 * Inbox-sized AtomicBEEF: this hop plus its direct parents.
 *
 * `mergeLocalUnconfirmedAncestry` can pull in unrelated ghost txs (NFT mints,
 * prior Arcade-acked spends). That package misses the 11k sendMessage cap, the
 * BEEF is dropped, and the payee is forced onto an indexer that never saw the
 * tx. A token settle only needs the subject lock + the tips it spends.
 */
export function inboxSubjectBeef(
  binary: number[] | undefined,
  txid: string,
): number[] | undefined {
  if (!binary?.length) return undefined
  const id = txid.trim().toLowerCase()
  if (!/^[0-9a-f]{64}$/.test(id)) return undefined
  try {
    const src = Beef.fromBinary(binary)
    const tx = src.findTxid(id)?.tx ?? src.findAtomicTransaction(id)
    if (!tx) return undefined
    const slim = new Beef()
    slim.mergeTransaction(tx)
    for (const input of tx.inputs ?? []) {
      const parentId = input.sourceTXID?.trim().toLowerCase()
      if (!parentId || parentId === id) continue
      const parent = src.findTxid(parentId)?.tx
      if (parent) slim.mergeTransaction(parent)
    }
    slim.atomicTxid = undefined
    const bin = slim.toBinaryAtomic(id)
    return bin.length > 0 ? Array.from(bin) : undefined
  } catch {
    return undefined
  }
}

/**
 * Ensure inputBEEF has raw tip bodies **and** full parent proofs (no txidOnly).
 * Safe for createAction trustSelf verify and for processAction broadcast verify.
 *
 * Bounded: never waits longer than {@link HYDRATE_DEADLINE_MS} total, and each
 * parent fetch is capped by {@link BEEF_FETCH_TIMEOUT_MS}.
 */
export async function hydrateInputBeef(
  wallet: ActiveWallet,
  beef: Beef,
): Promise<number[] | undefined> {
  const deadline = Date.now() + HYDRATE_DEADLINE_MS
  try {
    let work = beef.clone()
    work.atomicTxid = undefined

    for (let pass = 0; pass < 12; pass++) {
      const ok = roundTripBroadcastSafe(work.toBinary())
      if (ok) return ok

      if (Date.now() >= deadline) {
        console.warn('[beef] hydrate deadline exceeded')
        break
      }

      const need = incompleteProofTxids(work)
      if (need.length === 0) break

      let added = false
      for (const txid of need) {
        if (Date.now() >= deadline) break
        try {
          const local = await getLocalBeefForTxid(wallet, txid)
          const localNode = local?.findTxid(txid)
          if (local && localNode?.tx && !localNode.isTxidOnly) {
            work.mergeBeef(local.toBinary())
            work.atomicTxid = undefined
            added = true
            continue
          }
          const proved = await getBeefForTxidCached(wallet, txid, { needProof: true })
          // mergeBeef upgrades an existing txidOnly entry when raw+proof arrives.
          work.mergeBeef(proved.toBinary())
          work.atomicTxid = undefined
          if (work.findTxid(txid)?.tx && !work.findTxid(txid)?.isTxidOnly) {
            added = true
          }
        } catch (err) {
          console.warn('[beef] hydrate proof failed', txid, err)
        }
      }
      if (!added) break
    }

    work.atomicTxid = undefined
    return roundTripBroadcastSafe(work.toBinary())
  } catch {
    return undefined
  }
}

/**
 * @deprecated Prefer hydrateInputBeef — txidOnly stubs break processAction verify.
 * Kept for sync call sites that only need structural trustSelf checks in tests.
 */
export function asTrustSelfInputBeef(beef: Beef): number[] | undefined {
  try {
    const work = beef.clone()
    work.atomicTxid = undefined
    // Do not invent txidOnly parents — that caused "merged Beef failed validation".
    return roundTripBroadcastSafe(work.toBinary())
      ?? (work.verifyValid(true).valid
        ? (() => {
            const bin = work.toBinary()
            const check = Beef.fromBinary(bin)
            check.atomicTxid = undefined
            return check.verifyValid(true).valid ? bin : undefined
          })()
        : undefined)
  } catch {
    return undefined
  }
}

/**
 * Merge BEEFs for every unique spend txid, fetching in parallel and sharing the
 * session cache with provenance / hardened settle / origin script lookups.
 *
 * Sends of a freshly minted (still-unmined) asset must not demand
 * merkle proofs — those do not exist yet. `trustSelf: 'known'` + local bodies
 * are enough to sign.
 */
export async function buildMergedInputBeef(
  wallet: ActiveWallet,
  outpoints: string[],
  normalizeOutpoint: (op: string) => string,
  opts?: GetBeefOpts & { hydrate?: boolean },
): Promise<number[]> {
  const txids = [
    ...new Set(
      outpoints
        .map((op) => normalizeOutpoint(op).split('.')[0]?.toLowerCase())
        .filter((txid): txid is string => !!txid),
    ),
  ]

  const fetchOpts: GetBeefOpts = {
    needProof: opts?.needProof ?? true,
    ...(opts?.allowUnprovenRawTx ? { allowUnprovenRawTx: true } : {}),
  }

  // When the pure-Rust SQLite WAL + rate-limited ChainFetcher is active, pre-hydrate
  // cold txids off the UI thread so multi-input burns/sends never starve on JS stalls
  // or burst WhatsOnChain's rate limit.
  const coldTxids = txids.filter((txid) => !read(txid))
  if (coldTxids.length > 0 && typeof window !== 'undefined' && window.handcash?.engine?.hydrateInputs) {
    try {
      const { hydrateTxidsViaRustEngine } = await import('./rustEngineBridge')
      const hydrated = await hydrateTxidsViaRustEngine(
        coldTxids,
        Boolean(opts?.allowUnprovenRawTx),
      )
      for (const [txid, entry] of hydrated.entries()) {
        try {
          if (entry.kind === 'beef') {
            const parsed = Beef.fromBinary(Array.from(entry.bytes))
            if (beefHasSubjectTx(parsed, txid)) write(txid, parsed)
          } else if (opts?.allowUnprovenRawTx) {
            const parsed = new Beef()
            parsed.mergeRawTx(Array.from(entry.bytes))
            if (beefHasSubjectTx(parsed, txid)) write(txid, parsed)
          }
        } catch {
          /* fall back to JS fetch path for this txid */
        }
      }
    } catch {
      /* fall back cleanly */
    }
  }

  // Bound concurrent fetches to 3 so multi-input burns/sends do not burst WoC 429s.
  const MAX_CONCURRENT_INPUT_BEEF_FETCHES = 3
  const fetched: (Beef | null)[] = new Array(txids.length).fill(null)
  let nextIdx = 0
  const worker = async () => {
    while (nextIdx < txids.length) {
      const idx = nextIdx
      nextIdx += 1
      const txid = txids[idx]!
      try {
        fetched[idx] = await getBeefForTxidCached(wallet, txid, fetchOpts)
      } catch (err) {
        console.warn('[beef] inputBEEF fetch failed', txid, err)
        fetched[idx] = null
      }
    }
  }
  await Promise.all(
    Array.from(
      { length: Math.min(MAX_CONCURRENT_INPUT_BEEF_FETCHES, txids.length) },
      () => worker(),
    ),
  )

  const merged = new Beef()
  for (const beef of fetched) {
    if (beef) merged.mergeBeef(beef.toBinary())
  }

  const missing = txids.filter((txid) => merged.findTxid(txid)?.tx == null)
  if (missing.length > 0) {
    throw new Error(
      'Could not load the transaction that holds this collectable. Refresh, then send again.',
    )
  }

  if (opts?.hydrate === false) return merged.toBinary()
  const hydrated = await hydrateInputBeef(wallet, merged)
  if (hydrated) return hydrated
  return merged.toBinary()
}

export function resetBeefCacheForTests(): void {
  cache.clear()
  sessionHolder.clear()
  localMissUntil.clear()
  localInflight.clear()
  rawTxMemo.clear()
  rawTxInflight.clear()
  inflight.clear()
  atomicInflight.clear()
  atomicFailUntil.clear()
}

/** Drop persisted settle BEEFs (test isolation). */
export function resetDurableBeefForTests(): void {
  try {
    const raw = durableGetItem(DURABLE_INDEX_KEY)
    const index = raw ? (JSON.parse(raw) as string[]) : []
    if (Array.isArray(index)) {
      for (const id of index) durableRemoveItem(DURABLE_PREFIX + id)
    }
  } catch {
    /* ignore */
  }
  durableRemoveItem(DURABLE_INDEX_KEY)
}
