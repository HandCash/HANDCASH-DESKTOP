import 'fake-indexeddb/auto'
import { afterEach, describe, expect, it, vi } from 'vitest'
import {
  DEFAULT_STORAGE_FEE_MODEL,
  SetupClient,
  StorageProvider,
} from '@handcash/wallet-engine'
import {
  DEFAULT_BSV_FEE_SAT_PER_BYTE,
  DEFAULT_BSV_FEE_SAT_PER_KB,
  defaultBsvFeeSatPerKb,
  defaultWalletFeeModel,
  estimateBsvFeeSats,
} from './feeModel'
import { estimateBurnEconomics } from './burnEconomics'
import { estimateConsolidationFeeSats } from './changeConsolidationPath'
import { planDevWalletRecover } from './devKeys'
import { MIN_SWEEPABLE_SATS } from './legacySweepPath'
import { estimateItemMigrateCost } from './phraseSweep'
import { DUST_LIMIT_SATS } from './protocolValidate'
import { BSV_FEE_PER_BYTE } from './swap/htlc'

const TEST_ROOT_KEY_HEX = '11'.repeat(32)

describe('wallet fee model single source of truth', () => {
  afterEach(() => {
    vi.restoreAllMocks()
  })

  it('keeps the 100 sat/kB (0.1 sat/byte) default across Toolbox and wallet estimates', () => {
    expect(DEFAULT_STORAGE_FEE_MODEL).toEqual({ model: 'sat/kb', value: 100 })
    expect(defaultWalletFeeModel()).toEqual({ model: 'sat/kb', value: 100 })
    expect(DEFAULT_BSV_FEE_SAT_PER_KB).toBe(100)
    expect(DEFAULT_BSV_FEE_SAT_PER_BYTE).toBe(0.1)
    expect(BSV_FEE_PER_BYTE).toBe(DEFAULT_BSV_FEE_SAT_PER_BYTE)
    expect(estimateBsvFeeSats(1000)).toBe(100)
    expect(MIN_SWEEPABLE_SATS).toBe(estimateBsvFeeSats(149 + 44) + DUST_LIMIT_SATS)
  })

  it('shares StorageProvider.defaultOptions().feeModel between funding storage and fee estimates', async () => {
    const defaultStorage = await SetupClient.createStorageIdb({
      chain: 'main',
      rootKeyHex: TEST_ROOT_KEY_HEX,
      databaseName: `fee-model-default-${Date.now()}-${Math.random()}`,
    })
    try {
      expect(defaultStorage.feeModel).toEqual(defaultWalletFeeModel())
    } finally {
      await defaultStorage.destroy()
    }

    const originalDefaults = StorageProvider.defaultOptions()
    const customRate = 250
    vi.spyOn(StorageProvider, 'defaultOptions').mockReturnValue({
      ...originalDefaults,
      feeModel: { model: 'sat/kb', value: customRate },
    })

    const customStorage = await SetupClient.createStorageIdb({
      chain: 'main',
      rootKeyHex: TEST_ROOT_KEY_HEX,
      databaseName: `fee-model-custom-${Date.now()}-${Math.random()}`,
    })
    try {
      expect(customStorage.feeModel).toEqual({ model: 'sat/kb', value: customRate })
      expect(defaultBsvFeeSatPerKb()).toBe(customRate)
      expect(estimateBsvFeeSats(1000)).toBe(customRate)
      expect(
        estimateBurnEconomics({ inputCount: 1, protocolOutputCount: 0, recoveryOutput: true })
          .estimatedFeeSats,
      ).toBe(estimateBsvFeeSats(10 + 148 + 180, customRate))
      expect(estimateItemMigrateCost({ itemCount: 1, itemsPerTx: 24 }).feeSats).toBe(
        estimateBsvFeeSats(2 * 148 + 2 * 34 + 10, customRate),
      )
      expect(estimateConsolidationFeeSats(2, 1)).toBe(
        estimateBsvFeeSats(2 * 148 + 10 + 34, customRate),
      )
      expect(
        planDevWalletRecover({ pendingRecover: undefined }, { money: 1000, moneyOutputs: 1 }),
      ).toEqual({
        path: 'recover',
        satoshis: 1000 - estimateBsvFeeSats(10 + 148 + 34 * 2, customRate),
      })
    } finally {
      await customStorage.destroy()
    }
  })
})
