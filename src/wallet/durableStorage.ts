/** Origin-independent prefs via Electron userData (falls back to localStorage). */
import { storageRegistry } from '../storage/registry'

export type DurableSetOptions = {
  /** Recovery-only: replace vault when identityKey changes (archives previous). */
  allowVaultIdentityReplace?: boolean
}

/**
 * Values already read this session.
 *
 * `storageGetSync` is `ipcRenderer.sendSync`, which parks the renderer until the
 * main process answers, and the localStorage mirror below is a synchronous write
 * on top of that. Callers treat these reads as free — guards re-read per outpoint
 * inside list loops, and the activity feed re-reads on every render — so without
 * a cache a single click pays for dozens of round trips and the UI visibly stalls.
 *
 * Every write in this renderer refreshes the entry, so the cache cannot drift from
 * what we stored. `null` means "known absent"; a cache miss is `undefined`.
 */
const cache = new Map<string, string | null>()
/** Legacy wallet keys already checked in this renderer. */
const cleanedLegacyKeys = new Set<string>()
/** Account namespaces whose complete legacy-copy sweep has run. */
const cleanedLegacyScopes = new Set<string>()

/**
 * Largest value worth mirroring into `localStorage` when Electron already holds
 * the durable copy.
 *
 * `localStorage.setItem` is synchronous on the renderer thread, and this store
 * carries multi-megabyte values (chat, activity, item art). Mirroring those
 * charged the renderer a megabyte-scale write per read-through and per write,
 * on top of the synchronous IPC — and they exceed the origin quota anyway, so
 * the write threw and was swallowed. The mirror exists for the dev browser and
 * for migrating an old localStorage wallet, both of which only need small keys.
 */
const LOCAL_MIRROR_MAX_BYTES = 64 * 1024
/**
 * Values the shell seals at rest (OS keychain / DPAPI). The renderer receives
 * them unsealed, so a localStorage mirror would park the vault — and the wrap
 * secret that opens it — side by side in plaintext leveldb.
 */
const NEVER_MIRROR_RE = /^handcash\.(?:brc100\.(?:vault|deviceDek)|publicIdentities)/
let purgedSealedMirrors = false
const WALLET_KEY_RE = /^(.*):wallet:(main|test):(\d+):([^:]+)$/
const PROBE_KEY = storageRegistry.durableStoreProbe.key
/**
 * Reconstructable bitmap caches that must yield to wallet state under origin
 * quota pressure. Item/token identity lives in transactions and remittance;
 * these values only avoid decoding those bytes again.
 */
const REBUILDABLE_CACHE_KEYS = Object.values(storageRegistry)
  .filter(
    (
      descriptor,
    ): descriptor is typeof descriptor & { retention: 'rebuildable' } =>
      'retention' in descriptor && descriptor.retention === 'rebuildable',
  )
  .map((descriptor) => descriptor.key)

const ASYNC_CACHE_PREFIXES = [
  ...REBUILDABLE_CACHE_KEYS,
  storageRegistry.collectablesList.key,
  storageRegistry.appLogCurrent.key,
  storageRegistry.appLogPrevious.key,
]
const ASYNC_FLUSH_DEBOUNCE_MS = 250
const pendingAsyncWrites = new Map<string, string>()
let asyncFlushTimer: ReturnType<typeof setTimeout> | null = null

function canWriteAsyncToShell(key: string, opts?: DurableSetOptions): boolean {
  if (opts?.allowVaultIdentityReplace) return false
  return ASYNC_CACHE_PREFIXES.some((prefix) => key === prefix || key.startsWith(prefix))
}

function flushPendingAsyncWrites(): void {
  asyncFlushTimer = null
  const setAsync = typeof window === 'undefined' ? undefined : window.handcash?.storageSetAsync
  if (!setAsync || pendingAsyncWrites.size === 0) return
  const entries = Array.from(pendingAsyncWrites.entries())
  pendingAsyncWrites.clear()
  for (const [key, value] of entries) {
    void setAsync(key, value).catch(() => {})
  }
}

function scheduleAsyncShellWrite(key: string, value: string): void {
  pendingAsyncWrites.set(key, value)
  if (asyncFlushTimer !== null) return
  asyncFlushTimer = setTimeout(flushPendingAsyncWrites, ASYNC_FLUSH_DEBOUNCE_MS)
}

/**
 * Which process holds the durable copy.
 *
 * `shell` — the host app owns a file store; origin storage is only a mirror for
 * small keys, because writing multi-megabyte values there costs the renderer a
 * synchronous write it does not need.
 * `origin` — the WebView's own storage *is* the store (dev browser, a Mobile
 * build without its app file store), so every value must be written there in
 * full.
 *
 * A shell that answers `storageSetSync` with `true` while storing nothing is
 * indistinguishable from Electron by return value alone: writes report success,
 * anything over the mirror cap reaches no store at all, and Activity, chat and
 * inventory silently reset on relaunch. Verify the claim once by reading a
 * write back instead of trusting it.
 */
type DurableStoreOwner = 'shell' | 'origin'

let storeOwner: DurableStoreOwner | null = null

/**
 * Store traffic before any bridge existed.
 *
 * A shell may install `window.handcash` after the core's modules evaluate —
 * Mobile's entry imports the App graph before its bridge body runs, and some
 * modules read state at import time. Settling on `origin` then sent a whole
 * session to WebView storage while the file store kept a stale copy, and the
 * shell's boot move deleted every large WebView value on the next launch. So
 * no bridge means "origin for now", and once a shell answers, what was read
 * early is forgotten and what was written early is handed to it.
 */
let readsBeforeBridge = 0
/** Keys only: the values are in origin storage, where those writes went. */
const writesBeforeBridge = new Set<string>()

function noteTrafficBeforeBridge(key: string | null): void {
  if (storeOwner || typeof window === 'undefined') return
  if (key == null) readsBeforeBridge += 1
  else writesBeforeBridge.add(key)
}

function durableStoreOwner(): DurableStoreOwner {
  if (storeOwner) return storeOwner
  const bridge = typeof window === 'undefined' ? undefined : window.handcash
  if (!bridge?.storageSetSync || !bridge.storageGetSync) return 'origin'
  try {
    const token = `probe:${Date.now()}:${Math.random().toString(36).slice(2)}`
    const accepted = bridge.storageSetSync(PROBE_KEY, token)
    storeOwner =
      accepted === true && bridge.storageGetSync(PROBE_KEY) === token
        ? 'shell'
        : 'origin'
  } catch {
    storeOwner = 'origin'
  }
  if (storeOwner === 'origin') {
    console.info('[durable] shell store does not read back — origin storage owns wallet state')
  } else {
    adoptTrafficBeforeBridge(bridge)
    purgeSealedMirrors()
  }
  return storeOwner
}

function adoptTrafficBeforeBridge(bridge: NonNullable<Window['handcash']>): void {
  const reads = readsBeforeBridge
  let rehomed = 0
  for (const key of writesBeforeBridge) {
    try {
      const value = localStorage.getItem(key)
      if (bridge.storageSetSync?.(key, value ?? '') === true) rehomed += 1
    } catch {
      // The origin copy remains; the shell's next boot move can still take it.
    }
  }
  writesBeforeBridge.clear()
  readsBeforeBridge = 0
  if (reads === 0 && rehomed === 0) return
  // Every early read came from origin storage, not the store that owns it now.
  cache.clear()
  cleanedLegacyKeys.clear()
  cleanedLegacyScopes.clear()
  console.info(
    `[durable] shell store attached after ${reads} early read(s) — handed it ${rehomed} early write(s)`,
  )
}

/** Re-probe after a test swaps the bridge. */
export function __resetDurableStoreOwnerForTests(): void {
  storeOwner = null
  readsBeforeBridge = 0
  writesBeforeBridge.clear()
}

/**
 * Longest a single store operation may take before the log names it.
 *
 * Both sides of this module are synchronous on the renderer — `sendSync` IPC on
 * Desktop, `localStorage` on Mobile — so one slow key is indistinguishable from
 * "the app froze" in a stall report. Naming the key and its size turns the next
 * uploaded log into the answer instead of a search.
 */
const SLOW_STORE_MS = 50
let reportingSlowStore = false

const storeNow = (): number =>
  typeof performance?.now === 'function' ? performance.now() : Date.now()

function noteStoreCost(op: string, key: string, startedAt: number, bytes: number): void {
  const ms = storeNow() - startedAt
  // The report itself appends a log line, which schedules a write. Never let
  // that recurse back through here.
  if (ms < SLOW_STORE_MS || reportingSlowStore) return
  reportingSlowStore = true
  try {
    console.warn(
      `[storage] slow ${op} ${Math.round(ms)}ms · ${key} (${Math.round(bytes / 1024)}KB)`,
    )
  } finally {
    reportingSlowStore = false
  }
}

/**
 * Drop plaintext copies of sealed values left by earlier mirrors, and mirrors
 * over LOCAL_MIRROR_MAX_BYTES written before that cap existed. Those fill the
 * origin quota, so every plain `localStorage.setItem` (price caches) throws.
 */
function purgeSealedMirrors(): void {
  if (purgedSealedMirrors || typeof localStorage === 'undefined') return
  purgedSealedMirrors = true
  try {
    const stale: string[] = []
    for (let i = 0; i < localStorage.length; i++) {
      const name = localStorage.key(i)
      if (!name || !name.startsWith('handcash.') || name === PROBE_KEY) continue
      if (NEVER_MIRROR_RE.test(name)) stale.push(name)
      else if ((localStorage.getItem(name)?.length ?? 0) > LOCAL_MIRROR_MAX_BYTES) stale.push(name)
    }
    let removed = 0
    for (const name of stale) {
      // Only once the shell holds its own copy — never drop the last one.
      const held = window.handcash?.storageGetSync?.(name)
      if (typeof held === 'string' && held !== '' && held === localStorage.getItem(name)) {
        localStorage.removeItem(name)
        removed += 1
      }
    }
    if (removed > 0) console.info(`[durable] removed ${removed} sealed or oversized local mirror(s)`)
  } catch {
    // retried next launch
  }
}

function mirrorLocally(key: string, value: string): void {
  if (NEVER_MIRROR_RE.test(key)) return
  if (value.length > LOCAL_MIRROR_MAX_BYTES) return
  try {
    localStorage.setItem(key, value)
  } catch {
    // ignore quota / private mode
  }
}

function readThrough(key: string): string | null {
  if (durableStoreOwner() === 'shell') {
    try {
      const fromShell = window.handcash?.storageGetSync?.(key)
      if (typeof fromShell === 'string') {
        mirrorLocally(key, fromShell)
        return fromShell
      }
    } catch {
      // fall through
    }

    try {
      const local = localStorage.getItem(key)
      if (local != null) {
        // Migrate a pre-Electron browser wallet up into the shell store.
        try {
          const moved = window.handcash?.storageSetSync?.(key, local)
          if (moved === true && NEVER_MIRROR_RE.test(key)) localStorage.removeItem(key)
        } catch {
          // ignore
        }
      }
      return local
    } catch {
      return null
    }
  }

  noteTrafficBeforeBridge(null)
  try {
    return localStorage.getItem(key)
  } catch {
    return null
  }
}

export function durableGetItem(key: string): string | null {
  cleanupMigratedLegacyCopiesForScope(key)
  const cached = cache.get(key)
  if (cached !== undefined) {
    // Electron delete writes '' — treat empty as absent so callers do not
    // confuse a wiped key with a stored empty payload.
    return cached === '' ? null : cached
  }
  const readStartedAt = storeNow()
  let value = readThrough(key)
  noteStoreCost('read', key, readStartedAt, value?.length ?? 0)
  if (value === '') value = null
  // Account-local storage used two historical shapes: an unscoped primary
  // key and `base:identityKey` for children. A runtime always reads its fully
  // namespaced key. On the first read only, import the one legacy source that
  // can belong to this runtime; never fan a device-global blob into multiple
  // wallets.
  if (value == null) {
    const scoped = WALLET_KEY_RE.exec(key)
    if (scoped) {
      const [, base, , rawIndex, identityKey] = scoped
      const legacyKey = Number(rawIndex) === 0 ? base! : `${base}:${identityKey}`
      const cachedLegacy = cache.get(legacyKey)
      const legacy =
        cachedLegacy !== undefined ? cachedLegacy : readThrough(legacyKey)
      if (legacy != null && legacy !== '') {
        if (durableSetItem(key, legacy)) {
          value = legacy
          removeMigratedLegacyKey(legacyKey, legacy.length)
        }
      }
    }
  }
  // Earlier migrations copied into the account namespace but retained the old
  // value forever. On mobile that doubled the largest stores (BRC-150 and
  // messages alone consumed another megabyte) until the 5MB WebView quota
  // rejected custody queues and logs. A present scoped value is authoritative,
  // so the old account-0 / identity-suffixed copy is safe to remove.
  if (value != null) {
    const scoped = WALLET_KEY_RE.exec(key)
    if (scoped) {
      const [, base, , rawIndex, identityKey] = scoped
      const legacyKey = Number(rawIndex) === 0 ? base! : `${base}:${identityKey}`
      if (!cleanedLegacyKeys.has(legacyKey)) {
        let legacy: string | null = null
        try {
          legacy = readThrough(legacyKey)
        } catch {
          // ignore an unreadable old copy
        }
        if (legacy != null && legacy !== '') {
          removeMigratedLegacyKey(legacyKey, legacy.length)
        } else {
          cleanedLegacyKeys.add(legacyKey)
        }
      }
    }
  }
  const normalized = value === '' ? null : value
  cache.set(key, normalized)
  return normalized
}

/**
 * Remove every duplicate left by the old copy-only account migration at once.
 *
 * Cleaning a key only when its owning feature happened to read it left large,
 * cold stores behind indefinitely. On the affected phone the old BRC-150
 * remittance alone held another 536KB; no collectable action occurred in that
 * session, so the lazy cleanup never reached it and origin storage remained at
 * its 5MB limit. One scoped read proves the active account and gives us the
 * exact suffix. Any scoped value with that suffix is authoritative over its
 * one historical source, so sweep the whole namespace without parsing or
 * mutating either value.
 */
function cleanupMigratedLegacyCopiesForScope(key: string): void {
  if (durableStoreOwner() !== 'origin') return
  const scoped = WALLET_KEY_RE.exec(key)
  if (!scoped || typeof localStorage === 'undefined') return
  const [, , chain, rawIndex, identityKey] = scoped
  const suffix = `:wallet:${chain}:${rawIndex}:${identityKey}`
  if (cleanedLegacyScopes.has(suffix)) return
  cleanedLegacyScopes.add(suffix)

  try {
    const scopedKeys: string[] = []
    for (let i = 0; i < localStorage.length; i++) {
      const candidate = localStorage.key(i)
      if (candidate?.endsWith(suffix)) scopedKeys.push(candidate)
    }
    let removed = 0
    let bytes = 0
    for (const scopedKey of scopedKeys) {
      const base = scopedKey.slice(0, -suffix.length)
      const legacyKey =
        Number(rawIndex) === 0 ? base : `${base}:${identityKey}`
      const legacy = localStorage.getItem(legacyKey)
      if (legacy == null || legacy === '') {
        cleanedLegacyKeys.add(legacyKey)
        continue
      }
      bytes += legacy.length + legacyKey.length
      removed += 1
      removeMigratedLegacyKey(legacyKey, legacy.length)
    }
    if (removed > 0) {
      console.info(
        `[storage] reclaimed ${Math.round(
          bytes / 1024,
        )}KB from ${removed} migrated legacy copy/copies`,
      )
    }
  } catch {
    // A blocked origin store is handled by the normal per-key migration.
  }
}

function removeMigratedLegacyKey(key: string, bytes: number): void {
  if (cleanedLegacyKeys.has(key)) return
  cleanedLegacyKeys.add(key)
  durableRemoveItem(key)
  console.info(
    `[storage] removed migrated legacy copy ${key} (${Math.round(
      bytes / 1024,
    )}KB)`,
  )
}

export function durableSetItem(key: string, value: string, opts?: DurableSetOptions): boolean {
  const writeStartedAt = storeNow()
  if (durableStoreOwner() === 'shell') {
    if (canWriteAsyncToShell(key, opts) && typeof window.handcash?.storageSetAsync === 'function') {
      if (cache.get(key) === value) return true
      cache.set(key, value)
      mirrorLocally(key, value)
      scheduleAsyncShellWrite(key, value)
      return true
    }
    try {
      const ok = window.handcash?.storageSetSync?.(key, value, opts)
      noteStoreCost('write', key, writeStartedAt, value.length)
      if (typeof ok === 'boolean') {
        // The shell owns the durable copy — localStorage is only a small-key mirror.
        // A rejected write must not be cached or mirrored as though it stuck.
        if (ok) {
          mirrorLocally(key, value)
          cache.set(key, value)
        } else {
          cache.delete(key)
        }
        return ok
      }
    } catch {
      // ignore
    }
  }
  // No shell store (dev browser, a Mobile build without its file store):
  // localStorage is the store, not a mirror, so the whole value goes in
  // regardless of size.
  // Hermetic/node tests have neither bridge nor localStorage; preserve the
  // process-local cache there so independent wallet modules remain testable.
  if (typeof localStorage === 'undefined') {
    cache.set(key, value)
    return true
  }
  try {
    localStorage.setItem(key, value)
    noteStoreCost('write', key, writeStartedAt, value.length)
    cache.set(key, value)
    noteTrafficBeforeBridge(key)
    return true
  } catch (err) {
    // Mobile's origin store has a shared ~5MB quota. Custody overlays, queues,
    // remittance and user history must not lose a write because decoded bitmap
    // caches consumed it. Reclaim only explicitly rebuildable caches, then
    // retry the exact write once.
    if (isQuotaExceeded(err)) {
      const reclaimed = reclaimRebuildableCaches()
      if (reclaimed > 0) {
        try {
          localStorage.setItem(key, value)
          noteStoreCost('write-after-cache-reclaim', key, writeStartedAt, value.length)
          cache.set(key, value)
          noteTrafficBeforeBridge(key)
          console.warn(
            `[storage] reclaimed ${Math.round(
              reclaimed / 1024,
            )}KB of rebuildable image caches for ${key}`,
          )
          return true
        } catch {
          // Still full: report the authoritative state that remains below.
        }
      }
    }
    // A quota/private-mode failure is a failed durable write. Do not cache the
    // value and report success: custody queues use this result to distinguish a
    // retryable signed cheque from one that would disappear on process exit.
    cache.delete(key)
    reportStoragePressure(key, value.length)
    return false
  }
}

function isQuotaExceeded(err: unknown): boolean {
  if (err instanceof DOMException && err.name === 'QuotaExceededError') return true
  return (
    !!err &&
    typeof err === 'object' &&
    'name' in err &&
    (err as { name?: unknown }).name === 'QuotaExceededError'
  )
}

function reclaimRebuildableCaches(): number {
  let reclaimed = 0
  for (const cacheKey of REBUILDABLE_CACHE_KEYS) {
    try {
      const previous = localStorage.getItem(cacheKey)
      if (previous == null) continue
      reclaimed += previous.length + cacheKey.length
      localStorage.removeItem(cacheKey)
      cache.set(cacheKey, null)
    } catch {
      // Continue with the other cache; the original write still fails closed.
    }
  }
  return reclaimed
}

/** Last time the store was reported full, so a burst of refusals says it once. */
let lastPressureReportAt = 0
const PRESSURE_REPORT_INTERVAL_MS = 60_000

/**
 * Name what filled the store when a durable write is refused.
 *
 * Callers below this layer only see `false`, so a full store surfaced as
 * unrelated symptoms — cheques that would not archive, Activity rows that
 * vanished on reload — with nothing saying the device had simply run out of
 * room, or which key to blame.
 */
function reportStoragePressure(key: string, wanted: number): void {
  const now = Date.now()
  if (now - lastPressureReportAt < PRESSURE_REPORT_INTERVAL_MS) return
  lastPressureReportAt = now
  try {
    let total = 0
    const sizes: Array<{ key: string; bytes: number }> = []
    for (let i = 0; i < localStorage.length; i++) {
      const name = localStorage.key(i)
      if (name == null) continue
      const bytes = (localStorage.getItem(name)?.length ?? 0) + name.length
      total += bytes
      sizes.push({ key: name, bytes })
    }
    sizes.sort((a, b) => b.bytes - a.bytes)
    const worst = sizes
      .slice(0, 5)
      .map((row) => `${row.key}=${Math.round(row.bytes / 1024)}KB`)
      .join(' ')
    console.error(
      `[storage] durable write refused for ${key} (${Math.round(
        wanted / 1024,
      )}KB) — ${Math.round(total / 1024)}KB held across ${
        sizes.length
      } keys · largest: ${worst}`,
    )
  } catch {
    console.error(`[storage] durable write refused for ${key}`)
  }
}

/**
 * Clear a key from both stores.
 *
 * Removing it from localStorage alone leaves the Electron copy behind, and the
 * next read migrates that stale value straight back.
 */
export function durableRemoveItem(key: string): void {
  pendingAsyncWrites.delete(key)
  try {
    localStorage.removeItem(key)
  } catch {
    // ignore
  }
  if (durableStoreOwner() === 'shell') {
    try {
      // The bridge has no delete — empty reads as absent everywhere we use it.
      window.handcash?.storageSetSync?.(key, '')
    } catch {
      // ignore
    }
  } else {
    noteTrafficBeforeBridge(key)
  }
  cache.set(key, null)
}

/**
 * Whether a host file store holds wallet state. When false, WebView origin
 * storage is the store and its few-megabyte quota is shared by every key.
 */
export function durableStoreIsShell(): boolean {
  return durableStoreOwner() === 'shell'
}

/** Drop cached reads when something outside this renderer may have written. */
export function durableForgetCached(key?: string): void {
  if (key == null) {
    cache.clear()
    cleanedLegacyKeys.clear()
    cleanedLegacyScopes.clear()
  }
  else cache.delete(key)
}
