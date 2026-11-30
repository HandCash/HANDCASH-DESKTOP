import { beforeEach, describe, expect, it, vi } from 'vitest'

/** A value larger than the small-key mirror cap (64KB) — e.g. Activity. */
const BIG = 'x'.repeat(200 * 1024)

function installLocalStorage(): Map<string, string> {
  const store = new Map<string, string>()
  vi.stubGlobal('localStorage', {
    get length() {
      return store.size
    },
    key: (index: number) => [...store.keys()][index] ?? null,
    getItem: (key: string) => store.get(key) ?? null,
    setItem: (key: string, value: string) => {
      store.set(key, value)
    },
    removeItem: (key: string) => {
      store.delete(key)
    },
  })
  return store
}

async function loadDurable() {
  vi.resetModules()
  const mod = await import('./durableStorage')
  mod.__resetDurableStoreOwnerForTests()
  mod.durableForgetCached()
  return mod
}

describe('durable store ownership', () => {
  it('reclaims only identical shell-backed oversized HandCash mirrors', async () => {
    const local = installLocalStorage()
    const shell = new Map<string, string>()
    for (const key of ['handcash.same', 'handcash.different', 'handcash.onlyLocal', 'other.app']) local.set(key, BIG)
    shell.set('handcash.same', BIG)
    shell.set('handcash.different', 'different shell value')
    shell.set('other.app', BIG)
    vi.stubGlobal('window', { handcash: {
      storageGetSync: (key: string) => shell.get(key) ?? null,
      storageSetSync: (key: string, value: string) => { shell.set(key, value); return true },
    } })
    const { durableStoreIsShell } = await loadDurable()
    expect(durableStoreIsShell()).toBe(true)
    expect(local.has('handcash.same')).toBe(false)
    expect(local.get('handcash.different')).toBe(BIG)
    expect(local.get('handcash.onlyLocal')).toBe(BIG)
    expect(local.get('other.app')).toBe(BIG)
  })

  beforeEach(() => {
    vi.unstubAllGlobals()
  })

  it('writes large values to origin storage when no shell store exists', async () => {
    const local = installLocalStorage()
    vi.stubGlobal('window', { handcash: undefined })
    const { durableSetItem } = await loadDurable()

    expect(durableSetItem('handcash.brc100.appActivity', BIG)).toBe(true)
    expect(local.get('handcash.brc100.appActivity')).toBe(BIG)

    // A relaunch reads the same origin store back rather than starting empty.
    const { durableGetItem } = await loadDurable()
    expect(durableGetItem('handcash.brc100.appActivity')).toBe(BIG)
  })

  it('removes the unscoped wallet copy after account migration', async () => {
    const local = installLocalStorage()
    vi.stubGlobal('window', { handcash: undefined })
    const { durableGetItem } = await loadDurable()
    const base = 'handcash.brc150.remittance.v1'
    const scoped = `${base}:wallet:main:0:identity-root`
    local.set(base, BIG)

    expect(durableGetItem(scoped)).toBe(BIG)
    expect(local.get(scoped)).toBe(BIG)
    expect(local.has(base)).toBe(false)
  })

  it('removes a leftover legacy copy when the scoped value already exists', async () => {
    const local = installLocalStorage()
    vi.stubGlobal('window', { handcash: undefined })
    const base = 'handcash.messages.v1'
    const scoped = `${base}:wallet:main:0:identity-root`
    local.set(base, 'old')
    local.set(scoped, 'current')
    const { durableGetItem } = await loadDurable()

    expect(durableGetItem(scoped)).toBe('current')
    expect(local.has(base)).toBe(false)
  })

  it('sweeps cold legacy copies when any key in the account is read', async () => {
    const local = installLocalStorage()
    vi.stubGlobal('window', { handcash: undefined })
    const suffix = ':wallet:main:0:identity-root'
    local.set('handcash.brc100.appActivity', 'old activity')
    local.set(`handcash.brc100.appActivity${suffix}`, 'current activity')
    local.set('handcash.brc150.remittance.v1', BIG)
    local.set(`handcash.brc150.remittance.v1${suffix}`, 'current remittance')
    local.set('handcash.messages.v1', BIG)
    local.set(`handcash.messages.v1${suffix}`, 'current messages')
    const { durableGetItem } = await loadDurable()

    // Activity is the first feature mounted. Its read reclaims cold BRC-150
    // and Messages duplicates too, rather than waiting for those panels.
    expect(durableGetItem(`handcash.brc100.appActivity${suffix}`)).toBe(
      'current activity',
    )
    expect(local.has('handcash.brc100.appActivity')).toBe(false)
    expect(local.has('handcash.brc150.remittance.v1')).toBe(false)
    expect(local.has('handcash.messages.v1')).toBe(false)
    expect(local.get(`handcash.brc150.remittance.v1${suffix}`)).toBe(
      'current remittance',
    )
  })

  it('does not believe a shell that reports success and stores nothing', async () => {
    const local = installLocalStorage()
    // The mobile shell answered these to avoid a duplicate WebView write. Every
    // durable value over the mirror cap then reached no store at all.
    const setSync = vi.fn(() => true)
    vi.stubGlobal('window', {
      handcash: { storageGetSync: () => null, storageSetSync: setSync },
    })
    const { durableSetItem } = await loadDurable()

    expect(durableSetItem('handcash.brc100.appActivity', BIG)).toBe(true)
    expect(local.get('handcash.brc100.appActivity')).toBe(BIG)
  })

  it('keeps origin storage a small-key mirror when the shell really stores', async () => {
    const local = installLocalStorage()
    const shell = new Map<string, string>()
    vi.stubGlobal('window', {
      handcash: {
        storageGetSync: (key: string) => shell.get(key) ?? null,
        storageSetSync: (key: string, value: string) => {
          shell.set(key, value)
          return true
        },
      },
    })
    const { durableSetItem, durableGetItem } = await loadDurable()

    expect(durableSetItem('handcash.brc100.appActivity', BIG)).toBe(true)
    expect(shell.get('handcash.brc100.appActivity')).toBe(BIG)
    // Multi-megabyte values must not be paid for twice on the renderer thread.
    expect(local.has('handcash.brc100.appActivity')).toBe(false)

    expect(durableSetItem('handcash.appearance', 'dark')).toBe(true)
    expect(local.get('handcash.appearance')).toBe('dark')
    expect(durableGetItem('handcash.brc100.appActivity')).toBe(BIG)
  })

  it('never mirrors sealed vault values into origin storage, and purges old copies', async () => {
    const local = installLocalStorage()
    const shell = new Map<string, string>([
      ['handcash.brc100.vault.v1', '{"ciphertext":"c"}'],
    ])
    local.set('handcash.brc100.vault.v1', '{"ciphertext":"c"}')
    local.set('handcash.brc100.vault.openSecret.v1', 'only-copy')
    vi.stubGlobal('window', {
      handcash: {
        storageGetSync: (key: string) => shell.get(key) ?? null,
        storageSetSync: (key: string, value: string) => {
          shell.set(key, value)
          return true
        },
      },
    })
    const { durableSetItem, durableGetItem } = await loadDurable()

    expect(durableSetItem('handcash.brc100.vault.openSecret.v2', 'wrap-secret')).toBe(true)
    expect(shell.get('handcash.brc100.vault.openSecret.v2')).toBe('wrap-secret')
    expect(local.has('handcash.brc100.vault.openSecret.v2')).toBe(false)
    expect(local.has('handcash.brc100.vault.v1')).toBe(false)

    // The shell had no copy of this one: it moves up, then leaves origin storage.
    expect(durableGetItem('handcash.brc100.vault.openSecret.v1')).toBe('only-copy')
    expect(shell.get('handcash.brc100.vault.openSecret.v1')).toBe('only-copy')
    expect(local.has('handcash.brc100.vault.openSecret.v1')).toBe(false)
  })

  it('hands the session to a shell store installed after the core evaluated', async () => {
    const local = installLocalStorage()
    const shell = new Map<string, string>([
      ['handcash.tokens.list.v1:wallet:main:0:root', 'file-store copy'],
      ['handcash.removed.early', 'stale'],
    ])
    // Mobile imports the App graph before its bridge body runs; a module read
    // state at import time and the whole session used to stay in origin storage.
    const win: { handcash?: unknown } = { handcash: undefined }
    vi.stubGlobal('window', win)
    const { durableGetItem, durableSetItem, durableRemoveItem } = await loadDurable()

    expect(durableGetItem('handcash.tokens.list.v1:wallet:main:0:root')).toBeNull()
    expect(durableSetItem('handcash.rawTxMisses.v1', 'early write')).toBe(true)
    durableRemoveItem('handcash.removed.early')

    win.handcash = {
      storageGetSync: (key: string) => shell.get(key) ?? null,
      storageSetSync: (key: string, value: string) => {
        if (value === '') shell.delete(key)
        else shell.set(key, value)
        return true
      },
    }

    // The early miss came from origin storage; the file store answers now.
    expect(durableGetItem('handcash.tokens.list.v1:wallet:main:0:root')).toBe('file-store copy')
    expect(shell.get('handcash.rawTxMisses.v1')).toBe('early write')
    expect(shell.has('handcash.removed.early')).toBe(false)

    expect(durableSetItem('handcash.brc100.appActivity', BIG)).toBe(true)
    expect(shell.get('handcash.brc100.appActivity')).toBe(BIG)
    expect(local.has('handcash.brc100.appActivity')).toBe(false)
  })

  it('reclaims rebuildable image caches before refusing wallet state', async () => {
    const local = installLocalStorage()
    vi.stubGlobal('window', { handcash: undefined })
    local.set('handcash.itemArt.v1', 'a'.repeat(500 * 1024))
    local.set('handcash.bsv21.tokenIcons', 'b'.repeat(300 * 1024))
    const originalSet = localStorage.setItem
    let first = true
    localStorage.setItem = (key: string, value: string) => {
      if (first) {
        first = false
        throw new DOMException('full', 'QuotaExceededError')
      }
      originalSet(key, value)
    }
    const { durableSetItem } = await loadDurable()

    expect(
      durableSetItem('handcash.wallet.utxoLocks.v1:wallet:main:0:root', 'critical'),
    ).toBe(true)
    expect(local.has('handcash.itemArt.v1')).toBe(false)
    expect(local.has('handcash.bsv21.tokenIcons')).toBe(false)
    expect(
      local.get('handcash.wallet.utxoLocks.v1:wallet:main:0:root'),
    ).toBe('critical')
  })

  it('does not mirror or cache values when the shell rejects a write', async () => {
    const local = installLocalStorage()
    const shell = new Map<string, string>()
    shell.set('handcash.brc100.fiatCurrency', 'usd')
    local.set('handcash.brc100.fiatCurrency', 'usd')
    vi.stubGlobal('window', {
      handcash: {
        storageGetSync: (key: string) => shell.get(key) ?? null,
        storageSetSync: (key: string, value: string) => {
          if (key === 'handcash.brc100.fiatCurrency') return false
          shell.set(key, value)
          return true
        },
      },
    })
    const { durableGetItem, durableSetItem } = await loadDurable()
    expect(durableSetItem('handcash.brc100.fiatCurrency', 'eur')).toBe(false)
    expect(local.get('handcash.brc100.fiatCurrency')).toBe('usd')
    expect(durableGetItem('handcash.brc100.fiatCurrency')).toBe('usd')
  })
})
