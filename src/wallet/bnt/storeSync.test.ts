import { beforeEach, describe, expect, it } from 'vitest'
import {
  exportValidatedBntForSync,
  getBntDeployRecord,
  importValidatedBntFromSync,
  isBntValidatedSync,
  markBntValidated,
  putBntDeployRecord,
  resetBntStoreForTests,
} from './store'

describe('bnt store cross-device validation sync', () => {
  beforeEach(() => {
    resetBntStoreForTests()
  })

  it('exports compact validated token verdicts and primes a sibling device without re-walking', async () => {
    const assetId = 'ab'.repeat(20)
    const tx1 = '11'.repeat(32)
    const tx2 = '22'.repeat(32)
    const deployTx = '33'.repeat(32)

    await markBntValidated([tx2, tx1], assetId)
    await putBntDeployRecord({ assetId, txid: deployTx, vout: 0 })

    const exported = await exportValidatedBntForSync()
    expect(exported.validated[assetId]).toEqual([tx1, tx2])
    expect(exported.deploys[assetId]).toEqual({ txid: deployTx, vout: 0 })

    // Simulate sibling device with empty cache.
    resetBntStoreForTests()
    expect(isBntValidatedSync(tx1, assetId)).toBe(false)

    const imported = await importValidatedBntFromSync(exported)
    expect(imported).toEqual({ importedTxids: 2, importedDeploys: 1 })
    expect(isBntValidatedSync(tx1, assetId)).toBe(true)
    expect(isBntValidatedSync(tx2, assetId)).toBe(true)
    expect(await getBntDeployRecord(assetId)).toEqual({ assetId, txid: deployTx, vout: 0 })

    // Idempotent on repeat import.
    const repeat = await importValidatedBntFromSync(exported)
    expect(repeat).toEqual({ importedTxids: 0, importedDeploys: 0 })
  })
})
