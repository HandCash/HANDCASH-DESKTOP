/**
 * Direct Solana JSON-RPC client.
 *
 * Privacy-first: talks directly to the configured Solana RPC endpoint
 * (defaults to public mainnet-beta, or a user-supplied private/local node
 * in Settings -> Labs). Never proxies through HandCash servers.
 */
import { storageRegistry } from '../../storage/registry'
import { durableGetItem, durableRemoveItem, durableSetItem } from '../durableStorage'
import { TOKEN_2022_PROGRAM_ID, TOKEN_PROGRAM_ID } from './pda'

export const DEFAULT_SOLANA_RPC_URL = 'https://api.mainnet-beta.solana.com'
const RPC_TIMEOUT_MS = 15_000

export type SolanaTokenAccountInfo = {
  pubkey: string
  mint: string
  amount: string
  decimals: number
  tokenProgram: string
}

export type SolanaRpc = {
  getBalance(address: string): Promise<bigint>
  getTokenAccountsByOwner(owner: string, programId: string): Promise<SolanaTokenAccountInfo[]>
  getAccountInfo(address: string): Promise<{ exists: boolean; lamports: bigint; owner?: string }>
  getLatestBlockhash(): Promise<{ blockhash: string; lastValidBlockHeight: number }>
  getMinimumBalanceForRentExemption(dataLength: number): Promise<bigint>
  sendTransaction(serializedTx: Uint8Array): Promise<string>
}

const rpcUrlListeners = new Set<() => void>()

export function isValidSolanaRpcUrl(raw: string): boolean {
  const trimmed = raw.trim()
  if (!trimmed) return false
  try {
    const url = new URL(trimmed)
    if (url.protocol === 'https:') return true
    if (url.protocol === 'http:' && (url.hostname === 'localhost' || url.hostname === '127.0.0.1' || url.hostname === '::1')) {
      return true
    }
    return false
  } catch {
    return false
  }
}

export function getSolanaRpcUrl(): string {
  try {
    const raw = durableGetItem(storageRegistry.solanaRpcUrl.key)
    if (raw && isValidSolanaRpcUrl(raw)) return raw.trim()
  } catch {
    // Fall back to default RPC
  }
  return DEFAULT_SOLANA_RPC_URL
}

export function setSolanaRpcUrl(next: string): void {
  const trimmed = next.trim()
  if (!trimmed || trimmed === DEFAULT_SOLANA_RPC_URL) {
    durableRemoveItem(storageRegistry.solanaRpcUrl.key)
  } else {
    if (!isValidSolanaRpcUrl(trimmed)) {
      throw new Error('Solana RPC URL must use https:// (or http://localhost for a local node).')
    }
    durableSetItem(storageRegistry.solanaRpcUrl.key, trimmed)
  }
  for (const listener of rpcUrlListeners) listener()
}

export function subscribeSolanaRpcUrl(listener: () => void): () => void {
  rpcUrlListeners.add(listener)
  return () => {
    rpcUrlListeners.delete(listener)
  }
}

function bytesToBase64(bytes: Uint8Array): string {
  let binary = ''
  for (let i = 0; i < bytes.length; i++) binary += String.fromCharCode(bytes[i]!)
  return btoa(binary)
}

let reqId = 1

async function rpcCall<T>(endpoint: string, method: string, params: unknown[]): Promise<T> {
  const ac = new AbortController()
  const timer = setTimeout(() => ac.abort(), RPC_TIMEOUT_MS)
  try {
    const res = await fetch(endpoint, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ jsonrpc: '2.0', id: reqId++, method, params }),
      signal: ac.signal,
    })
    if (!res.ok) {
      throw new Error(`Solana RPC HTTP ${res.status}`)
    }
    const body = (await res.json()) as { result?: T; error?: { code?: number; message?: string } }
    if (body.error) {
      throw new Error(body.error.message || `Solana RPC error (${body.error.code ?? 'unknown'})`)
    }
    return body.result as T
  } finally {
    clearTimeout(timer)
  }
}

export function createSolanaRpc(endpoint = getSolanaRpcUrl()): SolanaRpc {
  return {
    async getBalance(address: string): Promise<bigint> {
      const res = await rpcCall<{ value: number }>(endpoint, 'getBalance', [address, { commitment: 'confirmed' }])
      return BigInt(res?.value ?? 0)
    },

    async getTokenAccountsByOwner(owner: string, programId: string): Promise<SolanaTokenAccountInfo[]> {
      const res = await rpcCall<{
        value: Array<{
          pubkey: string
          account: {
            data: {
              parsed?: {
                info?: {
                  mint?: string
                  tokenAmount?: { amount?: string; decimals?: number }
                }
              }
            }
          }
        }>
      }>(endpoint, 'getTokenAccountsByOwner', [owner, { programId }, { encoding: 'jsonParsed', commitment: 'confirmed' }])
      const out: SolanaTokenAccountInfo[] = []
      for (const item of res?.value ?? []) {
        const info = item?.account?.data?.parsed?.info
        const mint = info?.mint
        const amount = info?.tokenAmount?.amount
        const decimals = info?.tokenAmount?.decimals
        if (typeof mint === 'string' && typeof amount === 'string' && typeof decimals === 'number') {
          out.push({ pubkey: item.pubkey, mint, amount, decimals, tokenProgram: programId })
        }
      }
      return out
    },

    async getAccountInfo(address: string): Promise<{ exists: boolean; lamports: bigint; owner?: string }> {
      const res = await rpcCall<{ value: { lamports: number; owner: string } | null }>(endpoint, 'getAccountInfo', [
        address,
        { encoding: 'base64', commitment: 'confirmed' },
      ])
      if (!res?.value) return { exists: false, lamports: 0n }
      return { exists: true, lamports: BigInt(res.value.lamports ?? 0), owner: res.value.owner }
    },

    async getLatestBlockhash(): Promise<{ blockhash: string; lastValidBlockHeight: number }> {
      const res = await rpcCall<{ value: { blockhash: string; lastValidBlockHeight: number } }>(
        endpoint,
        'getLatestBlockhash',
        [{ commitment: 'confirmed' }],
      )
      if (!res?.value?.blockhash) throw new Error('Solana RPC did not return a blockhash')
      return res.value
    },

    async getMinimumBalanceForRentExemption(dataLength: number): Promise<bigint> {
      const res = await rpcCall<number>(endpoint, 'getMinimumBalanceForRentExemption', [dataLength])
      return BigInt(res ?? 0)
    },

    async sendTransaction(serializedTx: Uint8Array): Promise<string> {
      return rpcCall<string>(endpoint, 'sendTransaction', [
        bytesToBase64(serializedTx),
        { encoding: 'base64', preflightCommitment: 'confirmed' },
      ])
    },
  }
}

export async function fetchAllSplTokenAccounts(rpc: SolanaRpc, owner: string): Promise<SolanaTokenAccountInfo[]> {
  const [legacy, token2022] = await Promise.all([
    rpc.getTokenAccountsByOwner(owner, TOKEN_PROGRAM_ID),
    rpc.getTokenAccountsByOwner(owner, TOKEN_2022_PROGRAM_ID).catch(() => [] as SolanaTokenAccountInfo[]),
  ])
  return [...legacy, ...token2022]
}
