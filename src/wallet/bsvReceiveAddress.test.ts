import { P2PKH, PrivateKey } from '@bsv/sdk'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import {
  currentBsvReceiveAddress,
  deriveBsvReceiveAddress,
  deriveBsvReceiveKey,
  findBsvReceiveKeyForScript,
  listIssuedBsvReceiveAddresses,
  rotateBsvReceiveAddress,
} from './bsvReceiveAddress'

const durableStore = new Map<string, string>()
vi.mock('./durableStorage', () => ({
  durableGetItem: (key: string) => durableStore.get(key) ?? null,
  durableSetItem: (key: string, value: string) => {
    durableStore.set(key, value)
    return true
  },
}))

const root = PrivateKey.fromHex('11'.repeat(32))
const scope = {
  rootKeyHex: root.toHex(),
  identityKey: root.toPublicKey().toString(),
  chain: 'main' as const,
}

beforeEach(() => {
  durableStore.clear()
})

describe('bsvReceiveAddress', () => {
  it('derives deterministic non-identity BSV P2PKH addresses distinct from root.toAddress()', () => {
    const rootAddr = root.toAddress('mainnet')
    const a0 = deriveBsvReceiveAddress(root, 0, 'main')
    const a1 = deriveBsvReceiveAddress(root, 1, 'main')

    expect(a0).not.toBe(rootAddr)
    expect(a1).not.toBe(rootAddr)
    expect(a0).not.toBe(a1)
    expect(deriveBsvReceiveAddress(root, 0, 'main')).toBe(a0)
    expect(deriveBsvReceiveKey(root, 0).toAddress('mainnet')).toBe(a0)
  })

  it('tracks current receive index, rotates cleanly, and lists all issued addresses', () => {
    const first = currentBsvReceiveAddress(scope)
    expect(first.index).toBe(0)
    expect(first.address).not.toBe(root.toAddress('mainnet'))

    const rotated = rotateBsvReceiveAddress(scope)
    expect(rotated.index).toBe(1)
    expect(rotated.address).not.toBe(first.address)
    expect(currentBsvReceiveAddress(scope)).toEqual(rotated)

    const issued = listIssuedBsvReceiveAddresses(scope, 0)
    expect(issued.map((e) => e.address)).toEqual([first.address, rotated.address])
  })

  it('finds derived signing key for issued receive script and returns null for root address', () => {
    const first = currentBsvReceiveAddress(scope)
    const lockHex = new P2PKH().lock(first.address).toHex()
    const found = findBsvReceiveKeyForScript(scope, lockHex)
    expect(found).not.toBeNull()
    expect(found!.toAddress('mainnet')).toBe(first.address)

    const rootLock = new P2PKH().lock(root.toAddress('mainnet')).toHex()
    expect(findBsvReceiveKeyForScript(scope, rootLock)).toBeNull()
  })
})
