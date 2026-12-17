/**
 * Rotating non-identity BSV P2PKH receive addresses (BRC-42).
 *
 * Never exposes `root.toAddress()` as a BSV receive address — the root identity
 * address is kept sweep-only for legacy funds. Each receive address is derived
 * deterministically from the wallet root via BRC-42 (`KeyDeriver(root)` with
 * protocol `[2, 'bsv receive address']`, keyID = index, counterparty = 'self')
 * so every address is recoverable from the seed and unlinkable to the identity
 * key.
 */
import { KeyDeriver, P2PKH, PrivateKey, type WalletProtocol } from '@bsv/sdk'

import { storageRegistry } from '../storage/registry'
import { durableGetItem, durableSetItem } from './durableStorage'
import { scheduleAccountMetadataSync } from './accountMetadata'
import type { Chain } from './vault'

export const BSV_RECEIVE_PROTOCOL: WalletProtocol = [2, 'bsv receive address']
export const BSV_RECEIVE_LOOKAHEAD = 5

type ReceiveAddressState = {
  nextIndex: number
  issuedCount: number
}

export type BsvReceiveWalletScope = {
  rootKeyHex: string
  identityKey: string
  chain: Chain
}

function stateKey(identityKey: string, chain: Chain): string {
  return `${storageRegistry.bsvReceiveAddresses.key}:${chain}:${identityKey.trim().toLowerCase()}`
}

function readState(identityKey: string, chain: Chain): ReceiveAddressState {
  try {
    const raw = durableGetItem(stateKey(identityKey, chain))
    if (!raw) return { nextIndex: 0, issuedCount: 1 }
    const parsed = JSON.parse(raw) as Partial<ReceiveAddressState>
    const nextIndex =
      typeof parsed.nextIndex === 'number' && Number.isInteger(parsed.nextIndex) && parsed.nextIndex >= 0
        ? parsed.nextIndex
        : 0
    const issuedCount =
      typeof parsed.issuedCount === 'number' &&
      Number.isInteger(parsed.issuedCount) &&
      parsed.issuedCount > nextIndex
        ? parsed.issuedCount
        : nextIndex + 1
    return { nextIndex, issuedCount }
  } catch {
    return { nextIndex: 0, issuedCount: 1 }
  }
}

function writeState(identityKey: string, chain: Chain, state: ReceiveAddressState): void {
  try {
    durableSetItem(stateKey(identityKey, chain), JSON.stringify(state))
    scheduleAccountMetadataSync('bsv-receive-address')
  } catch {
    // Best-effort persistence; addresses remain deterministically derivable.
  }
}

/** Derive the BRC-42 child private key for BSV receive index `index`. */
export function deriveBsvReceiveKey(root: PrivateKey, index: number): PrivateKey {
  if (!Number.isInteger(index) || index < 0) {
    throw new Error(`Invalid BSV receive address index: ${index}`)
  }
  return new KeyDeriver(root).derivePrivateKey(BSV_RECEIVE_PROTOCOL, String(index), 'self')
}

/** Derive the non-identity BSV P2PKH receive address at `index`. */
export function deriveBsvReceiveAddress(root: PrivateKey, index: number, chain: Chain): string {
  const network = chain === 'main' ? 'mainnet' : 'testnet'
  const child = deriveBsvReceiveKey(root, index)
  const address = child.toAddress(network)
  if (address === root.toAddress(network)) {
    throw new Error('Derived BSV receive address unexpectedly matched root identity address')
  }
  return address
}

/**
 * Current non-identity BSV receive address for display / QR / swaps.
 * Persists the issued count so incoming funds on this address are always swept.
 */
export function currentBsvReceiveAddress(
  active: BsvReceiveWalletScope,
): { address: string; index: number } {
  const root = PrivateKey.fromHex(active.rootKeyHex)
  const state = readState(active.identityKey, active.chain)
  const issuedCount = Math.max(state.issuedCount, state.nextIndex + 1)
  if (issuedCount !== state.issuedCount) {
    writeState(active.identityKey, active.chain, { nextIndex: state.nextIndex, issuedCount })
  }
  return {
    address: deriveBsvReceiveAddress(root, state.nextIndex, active.chain),
    index: state.nextIndex,
  }
}

/** Advance to a fresh non-identity BSV receive address (e.g. after a deposit or user request). */
export function rotateBsvReceiveAddress(
  active: BsvReceiveWalletScope,
): { address: string; index: number } {
  const root = PrivateKey.fromHex(active.rootKeyHex)
  const state = readState(active.identityKey, active.chain)
  const nextIndex = state.nextIndex + 1
  const issuedCount = Math.max(state.issuedCount, nextIndex + 1)
  writeState(active.identityKey, active.chain, { nextIndex, issuedCount })
  return {
    address: deriveBsvReceiveAddress(root, nextIndex, active.chain),
    index: nextIndex,
  }
}

/**
 * All issued rotating BSV receive addresses (plus optional gap-limit lookahead)
 * with their derived signing keys for sweeping into BRC-100 managed change.
 */
export function listIssuedBsvReceiveAddresses(
  active: BsvReceiveWalletScope,
  lookahead = 0,
): Array<{ index: number; address: string; key: PrivateKey }> {
  const root = PrivateKey.fromHex(active.rootKeyHex)
  const network = active.chain === 'main' ? 'mainnet' : 'testnet'
  const state = readState(active.identityKey, active.chain)
  const total = Math.max(1, state.issuedCount) + Math.max(0, Math.floor(lookahead))
  const out: Array<{ index: number; address: string; key: PrivateKey }> = []
  for (let index = 0; index < total; index += 1) {
    const key = deriveBsvReceiveKey(root, index)
    out.push({ index, address: key.toAddress(network), key })
  }
  return out
}

/** Return the derived receive key if `lockingScriptHex` pays one of this wallet's issued receive addresses. */
export function findBsvReceiveKeyForScript(
  active: BsvReceiveWalletScope,
  lockingScriptHex: string,
  lookahead = BSV_RECEIVE_LOOKAHEAD,
): PrivateKey | null {
  const target = lockingScriptHex.trim().toLowerCase()
  if (!target) return null
  for (const entry of listIssuedBsvReceiveAddresses(active, lookahead)) {
    const lock = new P2PKH().lock(entry.address).toHex().toLowerCase()
    if (lock === target) return entry.key
  }
  return null
}
