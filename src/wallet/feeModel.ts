import { StorageProvider, type StorageFeeModel } from '@handcash/wallet-engine'

/**
 * Default BSV funding fee model exposed by the Wallet Toolbox
 * (`StorageProvider.defaultOptions().feeModel`).
 *
 * Every wallet fee estimate, sweep threshold, and HTLC fee rate reads from this
 * module so estimates cannot drift from what the Toolbox actually funds with.
 */
export function defaultWalletFeeModel(): StorageFeeModel {
  return StorageProvider.defaultOptions().feeModel
}

/** Default BSV funding fee rate in satoshis per kilobyte (100 sat/kB). */
export function defaultBsvFeeSatPerKb(): number {
  const value = defaultWalletFeeModel().value
  if (typeof value !== 'number' || !Number.isFinite(value) || value < 0) {
    throw new Error('Wallet Toolbox default fee model must expose a finite non-negative sat/kB rate')
  }
  return value
}

/** Default BSV funding fee rate in satoshis per kilobyte (100 sat/kB). */
export const DEFAULT_BSV_FEE_SAT_PER_KB: number = defaultBsvFeeSatPerKb()

/** Default BSV funding fee rate in satoshis per byte (0.1 sat/byte). */
export const DEFAULT_BSV_FEE_SAT_PER_BYTE: number = DEFAULT_BSV_FEE_SAT_PER_KB / 1000

/**
 * Estimate BSV miner fee in satoshis for a transaction of `bytes` at `satPerKb`
 * (defaults to `defaultBsvFeeSatPerKb()`), rounding up to the next satoshi.
 */
export function estimateBsvFeeSats(
  bytes: number,
  satPerKb: number = defaultBsvFeeSatPerKb(),
): number {
  const safeBytes = Math.max(0, bytes)
  const rate = Math.max(0, satPerKb)
  return Math.ceil((safeBytes * rate) / 1000)
}
