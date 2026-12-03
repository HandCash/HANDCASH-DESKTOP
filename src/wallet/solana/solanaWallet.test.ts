import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

const ROOT_HEX = '11'.repeat(32)
const mockSpendRefusal = vi.fn<() => string | null>(() => null)

vi.mock('../walletRuntime', () => ({
  getWalletRuntime: () => ({
    instance: {
      rootKeyHex: ROOT_HEX,
      identityKey: '02' + 'aa'.repeat(32),
      handle: '$test',
      chain: 'main',
      address: '1Test',
      accountIndex: 0,
    },
  }),
}))
vi.mock('../accountMove', () => ({
  ensureHoldingFresh: vi.fn(async () => {}),
}))
vi.mock('../spendAutoMove', () => ({
  moveIfHeldElsewhere: vi.fn(async () => {}),
  spendNeedsMove: vi.fn(() => false),
}))
vi.mock('../vaultAccountHolding', () => ({
  activeAccountSpendRefusal: () => mockSpendRefusal(),
}))
vi.mock('../paymentPolicy', () => ({
  assertOnlineForPayment: () => undefined,
}))
vi.mock('../appActivity', () => ({
  WALLET_ACTIVITY_ORIGIN: 'handcash',
  recordAppActivity: () => undefined,
}))
vi.mock('../accountLocalKeys', () => ({
  accountLocalKey: (key: string) => key,
}))

import { encodeBase58 } from './base58'
import { setLabEnabled } from '../labs'
import { TOKEN_2022_PROGRAM_ID, TOKEN_PROGRAM_ID } from './pda'
import {
  DEFAULT_SOLANA_RPC_URL,
  getSolanaRpcUrl,
  isValidSolanaRpcUrl,
  setSolanaRpcUrl,
  type SolanaRpc,
} from './rpc'
import { SolanaRefusalError, solanaWallet } from './solanaWallet'

const RECIPIENT = 'vines1vzrYbzLMRdu58ou5XTby4qAqVRLmqo36NKPTg'
const USDC_MINT = 'EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v'
const TOKEN22_MINT = 'DezXAZ8z7PnrnRJjz3wXBoRgixCa6xjnB7YaB1pPB263'
const BLOCKHASH = encodeBase58(new Uint8Array(32).fill(9))

function makeRpc(overrides: Partial<SolanaRpc> = {}): SolanaRpc {
  return {
    getBalance: vi.fn(async () => 1_000_000_000n),
    getTokenAccountsByOwner: vi.fn(async (_owner, programId) => {
      if (programId === TOKEN_PROGRAM_ID) {
        return [{ pubkey: 'ata-usdc', mint: USDC_MINT, amount: '5000000', decimals: 6, tokenProgram: TOKEN_PROGRAM_ID }]
      }
      if (programId === TOKEN_2022_PROGRAM_ID) {
        return [{ pubkey: 'ata-bonk', mint: TOKEN22_MINT, amount: '100000', decimals: 5, tokenProgram: TOKEN_2022_PROGRAM_ID }]
      }
      return []
    }),
    getAccountInfo: vi.fn(async () => ({ exists: true, lamports: 2_039_280n })),
    getLatestBlockhash: vi.fn(async () => ({ blockhash: BLOCKHASH, lastValidBlockHeight: 100 })),
    getMinimumBalanceForRentExemption: vi.fn(async () => 2_039_280n),
    sendTransaction: vi.fn(async () => '5mockSig11111111111111111111111111111111111111111'),
    ...overrides,
  }
}

beforeEach(() => {
  mockSpendRefusal.mockReturnValue(null)
  setLabEnabled('solana', true)
  setSolanaRpcUrl(DEFAULT_SOLANA_RPC_URL)
})

afterEach(() => {
  solanaWallet.setRpcForTest(null)
  solanaWallet.stopWatcher()
  setLabEnabled('solana', false)
})

describe('solanaWallet', () => {
  it('refuses operations when the Solana lab is off', async () => {
    setLabEnabled('solana', false)
    expect(() => solanaWallet.getAddress()).toThrow(SolanaRefusalError)
    await expect(solanaWallet.refresh()).rejects.toThrow(SolanaRefusalError)
    expect(solanaWallet.readBalance().spendable).toBe('0')
    expect(solanaWallet.readTokens()).toEqual([])
  })

  it('refreshes SOL, SPL, and Token-2022 balances from mocked RPC', async () => {
    const rpc = makeRpc()
    solanaWallet.setRpcForTest(rpc)
    const res = await solanaWallet.refresh()
    expect(res.lamports).toBe('1000000000')
    expect(res.tokens.map((t) => t.symbol)).toEqual(['BONK', 'USDC'])
    expect(solanaWallet.readBalance().spendable).toBe('1000000000')
    expect(solanaWallet.readTokens().length).toBe(2)
  })

  it('sends SOL and updates cached lamports', async () => {
    const rpc = makeRpc()
    solanaWallet.setRpcForTest(rpc)
    await solanaWallet.refresh()
    const sent = await solanaWallet.sendSol({ address: RECIPIENT, lamports: '250000000' })
    expect(sent.status).toBe('sent')
    expect(rpc.sendTransaction).toHaveBeenCalledTimes(1)
    expect(solanaWallet.readBalance().spendable).toBe(String(1_000_000_000n - 250_000_000n - 5_000n))
  })

  it('sends SPL token when recipient ATA exists and when ATA must be created', async () => {
    const rpcExisting = makeRpc({
      getAccountInfo: vi.fn(async () => ({ exists: true, lamports: 2_039_280n })),
    })
    solanaWallet.setRpcForTest(rpcExisting)
    await solanaWallet.refresh()
    const res1 = await solanaWallet.sendSplToken({ address: RECIPIENT, mint: USDC_MINT, amount: '1000000' })
    expect(res1.ataRentLamports).toBe('0')
    expect(rpcExisting.sendTransaction).toHaveBeenCalledTimes(1)

    const rpcMissing = makeRpc({
      getAccountInfo: vi.fn(async () => ({ exists: false, lamports: 0n })),
    })
    solanaWallet.setRpcForTest(rpcMissing)
    await solanaWallet.refresh()
    const res2 = await solanaWallet.sendSplToken({ address: RECIPIENT, mint: USDC_MINT, amount: '1000000' })
    expect(res2.ataRentLamports).toBe('2039280')
    expect(rpcMissing.sendTransaction).toHaveBeenCalledTimes(1)
  })

  it('refuses SPL send when SOL is insufficient for ATA creation rent', async () => {
    const rpc = makeRpc({
      getBalance: vi.fn(async () => 10_000n),
      getAccountInfo: vi.fn(async () => ({ exists: false, lamports: 0n })),
    })
    solanaWallet.setRpcForTest(rpc)
    await solanaWallet.refresh()
    await expect(
      solanaWallet.sendSplToken({ address: RECIPIENT, mint: USDC_MINT, amount: '1000000' }),
    ).rejects.toMatchObject({ reason: 'insufficient-sol-fee' })
  })

  it('refuses spend when account is held elsewhere', async () => {
    solanaWallet.setRpcForTest(makeRpc())
    await solanaWallet.refresh()
    mockSpendRefusal.mockReturnValue('Held on another device')
    await expect(
      solanaWallet.sendSol({ address: RECIPIENT, lamports: '1000' }),
    ).rejects.toMatchObject({ reason: 'held-elsewhere' })
  })

  it('refuses sending to own Solana address', async () => {
    solanaWallet.setRpcForTest(makeRpc())
    await solanaWallet.refresh()
    const own = solanaWallet.getAddress()
    expect(() => solanaWallet.preflightSendSol({ address: own, lamports: '1000' })).toThrow(/own Solana address/)
  })

  it('validates and persists custom direct Solana RPC URLs', () => {
    expect(getSolanaRpcUrl()).toBe(DEFAULT_SOLANA_RPC_URL)
    expect(isValidSolanaRpcUrl('https://rpc.example.com')).toBe(true)
    expect(isValidSolanaRpcUrl('http://127.0.0.1:8899')).toBe(true)
    expect(isValidSolanaRpcUrl('http://rpc.example.com')).toBe(false)
    setSolanaRpcUrl('https://my-private-node.example.com')
    expect(getSolanaRpcUrl()).toBe('https://my-private-node.example.com')
    setSolanaRpcUrl('')
    expect(getSolanaRpcUrl()).toBe(DEFAULT_SOLANA_RPC_URL)
  })
})
