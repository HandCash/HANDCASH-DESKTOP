/**
 * Anchored BSV Proof-of-Work header chain (SPV).
 *
 * Replaces standalone single-header `selfProving()` and single-API merkle-root
 * trust with a header chain anchored to a verified mainnet checkpoint. Every
 * header above the checkpoint must:
 *   1. Serialize to 80 bytes whose double-SHA256 equals its advertised hash.
 *   2. Encode a valid compact target <= BSV_POW_LIMIT and satisfy hash <= target.
 *   3. Link continuously via `previousHash` to the verified parent header.
 *   4. Not sit more than 2 hours in the future.
 *
 * Competing branches (reorgs up to MAX_REORG) are compared by cumulative
 * proof-of-work (`sum((1 << 256) / (target + 1))`); strictly heavier work wins.
 * Blocks below the checkpoint link downward by cryptographic `previousHash`
 * commitment from the checkpoint (up to MAX_BACK_LINK).
 */
import { Hash, Utils } from '@bsv/sdk'

import { storageRegistry } from '../storage/registry'
import { durableGetItem, durableSetItem } from './durableStorage'
import type { Chain } from './vault'

export type BsvBlockHeader = {
  height: number
  hash: string
  version: number
  previousHash: string
  merkleRoot: string
  time: number
  bits: number
  nonce: number
}

/** Standard Bitcoin/BSV mainnet PoW limit (0x1d00ffff: 32 leading zero bits). */
export const BSV_POW_LIMIT = (1n << 224n) - 1n
/** Maximum allowed block timestamp skew ahead of local wall clock (2 hours). */
export const BSV_MAX_FUTURE_S = 2 * 60 * 60
/** Deepest fork/reorg accepted when comparing cumulative PoW. */
export const BSV_MAX_REORG = 100
/** Maximum blocks linked downward below the checkpoint by hash commitment. */
export const BSV_MAX_BACK_LINK = 4_032
/** Maximum headers kept in the durable snapshot. */
const DURABLE_HEADER_CAP = 512

/**
 * Verified BSV mainnet checkpoint (block 961,050).
 * All forward headers link from this block by `previousHash` + PoW; earlier
 * blocks link downward by cryptographic `previousHash` commitment.
 */
export const BSV_MAINNET_CHECKPOINT: BsvBlockHeader = {
  height: 961_050,
  hash: '00000000000000000e2e62982f87d12ca324601202d2756e647ed563814bc1d5',
  previousHash: '0000000000000000294da54b46a24f633c993c08c4d39f2ee77e8a79f9372928',
  merkleRoot: '9eeba4783ae30192259095ce3f7d80838ef776687e40057aaa2f184fd8b116cb',
  version: 570_425_344,
  time: 1_785_984_619,
  bits: 0x182a891d,
  nonce: 2_362_473_015,
}

/** Serialize an 80-byte Bitcoin block header in canonical wire order. */
export function serializeBsvHeader(header: BsvBlockHeader): number[] {
  const writer = new Utils.Writer()
  writer.writeUInt32LE(header.version)
  writer.writeReverse(Utils.toArray(header.previousHash, 'hex'))
  writer.writeReverse(Utils.toArray(header.merkleRoot, 'hex'))
  writer.writeUInt32LE(header.time)
  writer.writeUInt32LE(header.bits)
  writer.writeUInt32LE(header.nonce)
  return writer.toArray()
}

/** Decode compact `nBits` to a 256-bit PoW target, or null if malformed/negative/overflow. */
export function bsvTargetFromBits(bits: number): bigint | null {
  if (!Number.isInteger(bits) || bits <= 0 || bits > 0xffffffff) return null
  const exponent = bits >>> 24
  const mantissa = bits & 0x00ffffff
  // Negative flag (bit 23) or zero mantissa is invalid in Bitcoin compact targets.
  if (mantissa === 0 || (mantissa & 0x00800000) !== 0) return null
  if (exponent > 34) return null
  const target =
    exponent <= 3
      ? BigInt(mantissa) >> BigInt(8 * (3 - exponent))
      : BigInt(mantissa) << BigInt(8 * (exponent - 3))
  if (target <= 0n || target >= 1n << 256n) return null
  return target
}

/** Expected hashes (chainwork) for a block header at `bits`. */
export function bsvHeaderWork(bits: number): bigint {
  const target = bsvTargetFromBits(bits)
  if (target === null) return 0n
  return (1n << 256n) / (target + 1n)
}

export type BsvHeaderPowRefusal =
  | 'bad-length'
  | 'hash-mismatch'
  | 'bad-bits'
  | 'pow-limit'
  | 'insufficient-pow'
  | 'future-time'

/**
 * Verify a single header's 80-byte hash, compact target, PoW limit, and PoW.
 * Note: this is a necessary check, NOT sufficient for canonical chain membership
 * (which requires `previousHash` linkage to the anchored checkpoint).
 */
export function verifyBsvHeaderPow(
  header: BsvBlockHeader,
  opts: { powLimit?: bigint; nowS?: number } = {},
): BsvHeaderPowRefusal | null {
  const bytes = serializeBsvHeader(header)
  if (bytes.length !== 80) return 'bad-length'
  const computed = Utils.toHex(Hash.hash256(bytes).reverse())
  if (computed !== header.hash.toLowerCase()) return 'hash-mismatch'
  const target = bsvTargetFromBits(header.bits)
  if (target === null) return 'bad-bits'
  const limit = opts.powLimit ?? BSV_POW_LIMIT
  if (target > limit) return 'pow-limit'
  if (BigInt(`0x${computed}`) > target) return 'insufficient-pow'
  if (opts.nowS !== undefined && header.time > opts.nowS + BSV_MAX_FUTURE_S) {
    return 'future-time'
  }
  return null
}

type StoredChainSnapshot = {
  checkpointHeight: number
  checkpointHash: string
  tipHeight: number
  headers: BsvBlockHeader[]
}

export type BsvHeaderStore = {
  read(): StoredChainSnapshot | null
  write(snapshot: StoredChainSnapshot): void
  clear(): void
}

export function memoryBsvHeaderStore(): BsvHeaderStore {
  let snap: StoredChainSnapshot | null = null
  return {
    read: () => snap,
    write: (next) => {
      snap = next
    },
    clear: () => {
      snap = null
    },
  }
}

function durableBsvHeaderStore(key: string): BsvHeaderStore {
  return {
    read() {
      try {
        const raw = durableGetItem(key)
        if (!raw) return null
        const parsed = JSON.parse(raw) as StoredChainSnapshot
        if (
          !parsed ||
          typeof parsed.checkpointHeight !== 'number' ||
          typeof parsed.checkpointHash !== 'string' ||
          typeof parsed.tipHeight !== 'number' ||
          !Array.isArray(parsed.headers)
        ) {
          return null
        }
        return parsed
      } catch {
        return null
      }
    },
    write(snapshot) {
      try {
        durableSetItem(key, JSON.stringify(snapshot))
      } catch {
        // Cache persistence is best-effort.
      }
    },
    clear() {
      try {
        durableSetItem(key, '')
      } catch {
        // Ignore.
      }
    },
  }
}

export type BsvHeaderChain = {
  readonly checkpoint: BsvBlockHeader
  tip(): BsvBlockHeader
  lowestHeight(): number
  getHeader(height: number): BsvBlockHeader | undefined
  isValidRootForHeight(root: string, height: number): boolean | null
  appendHeader(header: BsvBlockHeader): { ok: true } | { ok: false; reason: string }
  submitBranch(headers: BsvBlockHeader[]): { ok: true; reorged: boolean } | { ok: false; reason: string }
  linkBelowCheckpoint(header: BsvBlockHeader): { ok: true } | { ok: false; reason: string }
  syncToHeight(
    targetHeight: number,
    fetchOne: (height: number) => Promise<BsvBlockHeader | undefined>,
    opts?: { maxSteps?: number },
  ): Promise<BsvBlockHeader | undefined>
}

export function createBsvHeaderChain(opts: {
  checkpoint?: BsvBlockHeader
  store?: BsvHeaderStore
  powLimit?: bigint
  now?: () => number
} = {}): BsvHeaderChain {
  const checkpoint = opts.checkpoint ?? BSV_MAINNET_CHECKPOINT
  const store = opts.store ?? memoryBsvHeaderStore()
  const powLimit = opts.powLimit ?? BSV_POW_LIMIT
  const now = opts.now ?? Date.now

  const byHeight = new Map<number, BsvBlockHeader>()
  const workByHeight = new Map<number, bigint>()
  let tipHeight = checkpoint.height
  let lowestHeight = checkpoint.height

  function seedCheckpoint(): void {
    byHeight.clear()
    workByHeight.clear()
    byHeight.set(checkpoint.height, checkpoint)
    workByHeight.set(checkpoint.height, bsvHeaderWork(checkpoint.bits))
    tipHeight = checkpoint.height
    lowestHeight = checkpoint.height
  }

  function persist(): void {
    const heights = [...byHeight.keys()].sort((a, b) => a - b)
    // Always retain checkpoint + the newest headers up to DURABLE_HEADER_CAP.
    const kept =
      heights.length <= DURABLE_HEADER_CAP
        ? heights
        : [checkpoint.height, ...heights.slice(-(DURABLE_HEADER_CAP - 1))]
    const seen = new Set<number>()
    const headers: BsvBlockHeader[] = []
    for (const h of kept) {
      if (seen.has(h)) continue
      seen.add(h)
      const hdr = byHeight.get(h)
      if (hdr) headers.push(hdr)
    }
    store.write({
      checkpointHeight: checkpoint.height,
      checkpointHash: checkpoint.hash,
      tipHeight,
      headers,
    })
  }

  function hydrate(): void {
    seedCheckpoint()
    const snap = store.read()
    if (
      !snap ||
      snap.checkpointHeight !== checkpoint.height ||
      snap.checkpointHash !== checkpoint.hash
    ) {
      return
    }
    const sorted = [...snap.headers].sort((a, b) => a.height - b.height)
    // Re-verify forward chain from checkpoint.
    for (const h of sorted) {
      if (h.height <= checkpoint.height) continue
      const res = appendHeaderInternal(h, false)
      if (!res.ok) break
    }
    // Re-verify downward links below checkpoint.
    for (let i = sorted.length - 1; i >= 0; i -= 1) {
      const h = sorted[i]!
      if (h.height >= checkpoint.height) continue
      const res = linkBelowInternal(h, false)
      if (!res.ok) break
    }
  }

  function appendHeaderInternal(
    header: BsvBlockHeader,
    shouldPersist: boolean,
  ): { ok: true } | { ok: false; reason: string } {
    const parent = byHeight.get(header.height - 1)
    if (!parent) return { ok: false, reason: 'missing-parent' }
    if (header.height !== tipHeight + 1) return { ok: false, reason: 'non-tip-height' }
    if (header.previousHash.toLowerCase() !== parent.hash.toLowerCase()) {
      return { ok: false, reason: 'chain-link' }
    }
    const nowS = Math.floor(now() / 1000)
    const refusal = verifyBsvHeaderPow(header, { powLimit, nowS })
    if (refusal) return { ok: false, reason: refusal }
    const parentWork = workByHeight.get(parent.height) ?? 0n
    byHeight.set(header.height, header)
    workByHeight.set(header.height, parentWork + bsvHeaderWork(header.bits))
    tipHeight = header.height
    if (shouldPersist) persist()
    return { ok: true }
  }

  function linkBelowInternal(
    header: BsvBlockHeader,
    shouldPersist: boolean,
  ): { ok: true } | { ok: false; reason: string } {
    if (header.height >= checkpoint.height) {
      return { ok: false, reason: 'not-below-checkpoint' }
    }
    if (checkpoint.height - header.height > BSV_MAX_BACK_LINK) {
      return { ok: false, reason: 'back-link-limit' }
    }
    const child = byHeight.get(header.height + 1)
    if (!child) return { ok: false, reason: 'missing-child' }
    const bytes = serializeBsvHeader(header)
    if (bytes.length !== 80) return { ok: false, reason: 'bad-length' }
    const computed = Utils.toHex(Hash.hash256(bytes).reverse())
    if (computed !== header.hash.toLowerCase()) return { ok: false, reason: 'hash-mismatch' }
    if (computed !== child.previousHash.toLowerCase()) {
      return { ok: false, reason: 'chain-link' }
    }
    byHeight.set(header.height, header)
    if (header.height < lowestHeight) lowestHeight = header.height
    if (shouldPersist) persist()
    return { ok: true }
  }

  function submitBranch(
    headers: BsvBlockHeader[],
  ): { ok: true; reorged: boolean } | { ok: false; reason: string } {
    if (headers.length === 0) return { ok: false, reason: 'empty-branch' }
    const first = headers[0]!
    const forkHeight = first.height - 1
    if (forkHeight < checkpoint.height) return { ok: false, reason: 'before-checkpoint' }
    if (tipHeight - forkHeight > BSV_MAX_REORG) return { ok: false, reason: 'reorg-too-deep' }
    const ancestor = byHeight.get(forkHeight)
    if (!ancestor) return { ok: false, reason: 'unknown-ancestor' }

    // Validate every link in the candidate branch before touching active state.
    const nowS = Math.floor(now() / 1000)
    let prev = ancestor
    let branchWork = workByHeight.get(forkHeight) ?? 0n
    for (const hdr of headers) {
      if (hdr.height !== prev.height + 1) return { ok: false, reason: 'non-contiguous' }
      if (hdr.previousHash.toLowerCase() !== prev.hash.toLowerCase()) {
        return { ok: false, reason: 'chain-link' }
      }
      const refusal = verifyBsvHeaderPow(hdr, { powLimit, nowS })
      if (refusal) return { ok: false, reason: refusal }
      branchWork += bsvHeaderWork(hdr.bits)
      prev = hdr
    }

    const currentWork = workByHeight.get(tipHeight) ?? 0n
    if (branchWork <= currentWork) {
      return { ok: false, reason: 'insufficient-chainwork' }
    }

    const reorged = forkHeight < tipHeight
    // Replace orphaned heights above forkHeight with the heavier branch.
    for (let h = forkHeight + 1; h <= tipHeight; h += 1) {
      byHeight.delete(h)
      workByHeight.delete(h)
    }
    let runningWork = workByHeight.get(forkHeight) ?? 0n
    for (const hdr of headers) {
      runningWork += bsvHeaderWork(hdr.bits)
      byHeight.set(hdr.height, hdr)
      workByHeight.set(hdr.height, runningWork)
    }
    tipHeight = headers[headers.length - 1]!.height
    persist()
    return { ok: true, reorged }
  }

  hydrate()

  return {
    checkpoint,
    tip: () => byHeight.get(tipHeight)!,
    lowestHeight: () => lowestHeight,
    getHeader: (height) => byHeight.get(height),
    isValidRootForHeight(root, height) {
      const hdr = byHeight.get(height)
      if (!hdr) return null
      return hdr.merkleRoot.toLowerCase() === root.toLowerCase()
    },
    appendHeader: (header) => appendHeaderInternal(header, true),
    submitBranch,
    linkBelowCheckpoint: (header) => linkBelowInternal(header, true),
    async syncToHeight(targetHeight, fetchOne, syncOpts = {}) {
      const maxSteps = syncOpts.maxSteps ?? 64
      const existing = byHeight.get(targetHeight)
      if (existing) return existing

      if (targetHeight > tipHeight) {
        if (targetHeight - tipHeight > maxSteps) return undefined
        for (let h = tipHeight + 1; h <= targetHeight; h += 1) {
          const hdr = await fetchOne(h)
          if (!hdr) return undefined
          const res = appendHeaderInternal(hdr, false)
          if (!res.ok) return undefined
        }
        persist()
        return byHeight.get(targetHeight)
      }

      if (targetHeight < lowestHeight) {
        if (lowestHeight - targetHeight > maxSteps) return undefined
        if (checkpoint.height - targetHeight > BSV_MAX_BACK_LINK) return undefined
        for (let h = lowestHeight - 1; h >= targetHeight; h -= 1) {
          const hdr = await fetchOne(h)
          if (!hdr) return undefined
          const res = linkBelowInternal(hdr, false)
          if (!res.ok) return undefined
        }
        persist()
        return byHeight.get(targetHeight)
      }

      return byHeight.get(targetHeight)
    },
  }
}

let mainChain: BsvHeaderChain | null = null

/** The wallet's anchored BSV mainnet header chain, created on first use. */
export function getBsvHeaderChain(chain: Chain): BsvHeaderChain | null {
  if (chain !== 'main') return null
  if (!mainChain) {
    mainChain = createBsvHeaderChain({
      checkpoint: BSV_MAINNET_CHECKPOINT,
      store: durableBsvHeaderStore(storageRegistry.bsvHeaders.key),
    })
  }
  return mainChain
}

/** Test hook — resets the singleton anchored BSV header chain. */
export function __resetBsvHeaderChainForTests(next: BsvHeaderChain | null = null): void {
  mainChain = next
}
