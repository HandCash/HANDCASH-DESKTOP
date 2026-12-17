import { beforeEach, describe, expect, it, vi } from 'vitest'

const store = new Map<string, string>()
vi.stubGlobal('localStorage', {
  getItem: (key: string) => store.get(key) ?? null,
  setItem: (key: string, value: string) => {
    store.set(key, value)
  },
  removeItem: (key: string) => {
    store.delete(key)
  },
})
vi.stubGlobal('window', { handcash: undefined })

const mockVault = vi.hoisted(() => ({ identityKey: null as string | null }))
vi.mock('./vault', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./vault')>()),
  readVaultMeta: () => (mockVault.identityKey ? { identityKey: mockVault.identityKey } : null),
}))
vi.mock('./appLog', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./appLog')>()),
  appendAppLog: vi.fn(),
}))

import {
  parseHolderRecord,
  signHolderRecord,
  type AccountKeys,
  type HolderRead,
  type HolderRecord,
  type HolderWrite,
} from './accountHolding'
import { bindAccountLocalKeyScope } from './accountLocalKeys'
import { durableForgetCached } from './durableStorage'
import {
  HistoryHostChangeBlockedError,
  getHistoryBackupPrefs,
  resolveHistoryBackupBaseUrl,
  setHistoryBackupPrefs,
} from './historyBackupPrefs'
import { changeHistoryHost } from './historyHostChange'
import { beginHoldingTransition } from './historyHostGuard'
import { checkVaultAccountHoldings, type HolderIo } from './vaultAccountHolding'
import {
  createVaultAccount,
  identityKeyForAccount,
  initCreatedVaultAccounts,
  readVaultAccounts,
  rootKeyHexForAccount,
} from './vaultAccounts'
import { brc157VaultMaster } from './vaultMaster'

const MASTER = brc157VaultMaster(Array(32).fill(0x5a))
const MASTER_IK = identityKeyForAccount(MASTER, 0)
const ROOT0 = rootKeyHexForAccount(MASTER, 0)
const OLD = 'https://old.example'
const NEW = 'https://new.example'
const ME = 'device-me'
const OTHER = 'device-other'

type Mode = 'up' | 'down' | 'unsupported'

/** Holder records per backup host, keyed by host then identity key. */
function hosts() {
  const byHost = new Map<string, { mode: Mode; records: Map<string, { body: string; etag: string }> }>()
  let n = 0
  const at = (base: string) => {
    let h = byHost.get(base)
    if (!h) byHost.set(base, (h = { mode: 'up', records: new Map() }))
    return h
  }
  const read = async ({ identityKey }: AccountKeys, base: string): Promise<HolderRead> => {
    const h = at(base)
    if (h.mode === 'down') return { kind: 'unreachable', reason: 'offline' }
    if (h.mode === 'unsupported') return { kind: 'unsupported' }
    const row = h.records.get(identityKey)
    if (!row) return { kind: 'absent' }
    const record = parseHolderRecord(JSON.parse(row.body), identityKey)
    return record ? { kind: 'record', record, etag: row.etag } : { kind: 'unreachable', reason: 'bad' }
  }
  const put = (base: string, rootKeyHex: string, fields: { deviceId: string; seq: number; state?: 'held' | 'released' }) => {
    const record = signHolderRecord(rootKeyHex, { state: 'held', ...fields })
    at(base).records.set(record.identityKey, { body: JSON.stringify(record), etag: `"${++n}"` })
    return record
  }
  /** An io that reads and writes whichever host is saved right now. */
  const io: HolderIo = {
    deviceId: () => ME,
    read: (account) => read(account, resolveHistoryBackupBaseUrl()),
    write: async (account, fields, condition): Promise<HolderWrite> => {
      const h = at(resolveHistoryBackupBaseUrl())
      if (h.mode === 'down') return { kind: 'unreachable', reason: 'offline' }
      if (h.mode === 'unsupported') return { kind: 'unsupported' }
      const row = h.records.get(account.identityKey)
      if (condition.create && row) return { kind: 'conflict' }
      if (!condition.create && condition.etag && condition.etag !== row?.etag) return { kind: 'conflict' }
      return { kind: 'written', record: put(resolveHistoryBackupBaseUrl(), account.rootKeyHex, fields) }
    },
  }
  const holderOn = (base: string, index: number): HolderRecord | null => {
    const row = at(base).records.get(identityKeyForAccount(MASTER, index))
    return row ? (JSON.parse(row.body) as HolderRecord) : null
  }
  return { at, read, put, io, holderOn }
}

const check = (h: ReturnType<typeof hosts>) => (master: typeof MASTER) =>
  checkVaultAccountHoldings(master, { io: h.io, importSettled: () => true })

function deps(h: ReturnType<typeof hosts>, extra: Parameters<typeof changeHistoryHost>[1] = {}) {
  return { master: MASTER, deviceId: () => ME, readHolder: h.read, check: check(h), ...extra }
}

beforeEach(() => {
  store.clear()
  durableForgetCached()
  mockVault.identityKey = MASTER_IK
  bindAccountLocalKeyScope({ accountIndex: 0, identityKey: MASTER_IK })
  initCreatedVaultAccounts(MASTER)
  setHistoryBackupPrefs({ baseUrl: OLD })
})

describe('changing the backup host', () => {
  it('publishes this install\u2019s holder records to the new host and keeps the old one untouched', async () => {
    const h = hosts()
    h.put(OLD, ROOT0, { deviceId: ME, seq: 1 })
    const result = await changeHistoryHost(NEW, deps(h))
    expect(result).toMatchObject({ kind: 'changed', republished: true })
    expect(getHistoryBackupPrefs().baseUrl).toBe(NEW)
    expect(h.holderOn(NEW, 0)).toMatchObject({ deviceId: ME, state: 'held' })
    expect(h.holderOn(OLD, 0)).toMatchObject({ deviceId: ME, state: 'held' })
  })

  it('refuses while another device holds a wallet, and changes nothing', async () => {
    createVaultAccount({
      master: MASTER,
      name: 'Savings',
      index: 1,
      holding: { kind: 'elsewhere', seq: 2, deviceId: OTHER },
    })
    const h = hosts()
    const result = await changeHistoryHost(NEW, deps(h))
    expect(result.kind).toBe('blocked')
    expect(result).toMatchObject({ message: expect.stringContaining('Savings') })
    expect(getHistoryBackupPrefs().baseUrl).toBe(OLD)
    expect(h.holderOn(NEW, 0)).toBeNull()
  })

  it('also refuses clearing the host while a wallet is held elsewhere', async () => {
    createVaultAccount({
      master: MASTER,
      name: 'Savings',
      index: 1,
      holding: { kind: 'elsewhere', seq: 2, deviceId: OTHER },
    })
    expect((await changeHistoryHost('', deps(hosts()))).kind).toBe('blocked')
    expect(getHistoryBackupPrefs().baseUrl).toBe(OLD)
  })

  it('guards every writer, not just the settings field', () => {
    createVaultAccount({
      master: MASTER,
      name: 'Savings',
      index: 1,
      holding: { kind: 'elsewhere', seq: 2, deviceId: OTHER },
    })
    expect(() => setHistoryBackupPrefs({ baseUrl: NEW })).toThrow(HistoryHostChangeBlockedError)
    expect(() => setHistoryBackupPrefs({ baseUrl: '' })).toThrow(HistoryHostChangeBlockedError)
    expect(getHistoryBackupPrefs().baseUrl).toBe(OLD)
    // Writes that leave the host alone are never refused.
    expect(() => setHistoryBackupPrefs({ lastError: 'x', baseUrl: OLD })).not.toThrow()
    expect(() => setHistoryBackupPrefs({ lastUploadedAt: 1 })).not.toThrow()
  })

  it('refuses while a move is running, and again once it ends', async () => {
    const h = hosts()
    const end = beginHoldingTransition()
    expect((await changeHistoryHost(NEW, deps(h))).kind).toBe('blocked')
    end()
    end()
    expect((await changeHistoryHost(NEW, deps(h))).kind).toBe('changed')
  })

  it('does not change the host when the new one is unreachable or cannot record holders', async () => {
    const h = hosts()
    h.at(NEW).mode = 'down'
    expect((await changeHistoryHost(NEW, deps(h))).kind).toBe('blocked')
    h.at(NEW).mode = 'unsupported'
    expect(await changeHistoryHost(NEW, deps(h))).toMatchObject({
      kind: 'blocked',
      message: expect.stringContaining('cannot record which device holds'),
    })
    expect(getHistoryBackupPrefs().baseUrl).toBe(OLD)
  })

  it('does not move to a host that already names another device as holder, even if local state is stale', async () => {
    const h = hosts()
    // Local store says this install holds account 0 at seq 0; the new host says another device does at seq 5.
    h.put(NEW, ROOT0, { deviceId: OTHER, seq: 5 })
    const result = await changeHistoryHost(NEW, deps(h))
    expect(result.kind).toBe('blocked')
    expect(getHistoryBackupPrefs().baseUrl).toBe(OLD)
    expect(readVaultAccounts(MASTER_IK).accounts[0]?.holding?.kind ?? 'here').toBe('here')
  })

  it('puts the old host back when publishing to the new one does not finish', async () => {
    const h = hosts()
    const result = await changeHistoryHost(NEW, deps(h, { check: async () => ({ displaced: [], gained: [], incomplete: true }) }))
    expect(result.kind).toBe('rolled-back')
    expect(getHistoryBackupPrefs().baseUrl).toBe(OLD)
    const thrown = await changeHistoryHost(NEW, deps(h, { check: async () => { throw new Error('boom') } }))
    expect(thrown.kind).toBe('rolled-back')
    expect(getHistoryBackupPrefs().baseUrl).toBe(OLD)
  })

  it('keeps the new host and says so when another device took a wallet there meanwhile', async () => {
    const h = hosts()
    const result = await changeHistoryHost(NEW, deps(h, { check: async () => ({ displaced: [0], gained: [], incomplete: false }) }))
    expect(result).toMatchObject({ kind: 'displaced', baseUrl: NEW })
    expect(getHistoryBackupPrefs().baseUrl).toBe(NEW)
  })

  it('clears the host without any check when every wallet is held here', async () => {
    const h = hosts()
    const readHolder = vi.fn(h.read)
    const result = await changeHistoryHost('', deps(h, { readHolder }))
    expect(result).toMatchObject({ kind: 'changed', republished: false })
    expect(readHolder).not.toHaveBeenCalled()
    expect(getHistoryBackupPrefs().baseUrl).toBe('')
  })

  it('saves the host and leaves the records to the next unlock check when the vault is locked', async () => {
    const h = hosts()
    const result = await changeHistoryHost(NEW, deps(h, { master: null }))
    expect(result).toMatchObject({ kind: 'changed', republished: false })
    expect(getHistoryBackupPrefs().baseUrl).toBe(NEW)
    // The next holding check republishes what the new host lacks.
    await check(h)(MASTER)
    expect(h.holderOn(NEW, 0)).toMatchObject({ deviceId: ME, state: 'held' })
  })

  it('allows setting a first host, since nothing was recorded anywhere', async () => {
    setHistoryBackupPrefs({ baseUrl: '' })
    createVaultAccount({
      master: MASTER,
      name: 'Savings',
      index: 1,
      holding: { kind: 'elsewhere', seq: 2, deviceId: OTHER },
    })
    expect(() => setHistoryBackupPrefs({ baseUrl: NEW })).not.toThrow()
  })
})
