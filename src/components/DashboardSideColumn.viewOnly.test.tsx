import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, describe, expect, it, vi } from 'vitest'

vi.mock('../wallet/isCompactShell', () => ({ useCompactShell: () => false }))
vi.mock('../wallet/navStore', () => ({
  getSideScanOpen: () => false,
  subscribeSideScan: () => () => {},
}))
vi.mock('../wallet/permissions', () => ({
  resolvePermission: () => false,
  subscribePermissionRequests: () => () => {},
}))
vi.mock('../wallet/paymentProgress', () => ({
  getPaymentProgress: () => ({ phase: 'idle', label: '', detail: '', target: null }),
  subscribePaymentProgress: () => () => {},
}))
vi.mock('./WhatIsBsvPanel', () => ({
  WhatIsBsvPanel: ({ heldBsvSats }: { heldBsvSats: number | null }) => (
    <div data-testid="what-is-bsv" data-held={String(heldBsvSats)} />
  ),
}))
vi.mock('./RecentActivity', () => ({
  RecentActivityPanel: () => <div data-testid="recent-activity">LOCAL_HELD_ACTIVITY</div>,
}))

import {
  clearAccountView,
  loadAccountViewProjection,
  resetAccountViewProjectionsForTest,
  viewAccount,
} from '../wallet/accountView'
import type { VaultMaster } from '../wallet/vaultMaster'
import { DashboardSideColumn } from './DashboardSideColumn'

const profile = {
  handle: 'alice',
  identityKey: `02${'a'.repeat(64)}`,
  address: '1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa',
  chain: 'main' as const,
}

describe('DashboardSideColumn viewed vs held account', () => {
  afterEach(() => {
    clearAccountView()
    resetAccountViewProjectionsForTest()
  })

  it('renders local RecentActivityPanel when viewing the held account', () => {
    const html = renderToStaticMarkup(<DashboardSideColumn profile={profile} heldBsvSats={5000} />)
    expect(html).toContain('LOCAL_HELD_ACTIVITY')
    expect(html).not.toContain('view-only-side')
  })

  it('renders read-only viewed-account status instead of local activity when viewing a remote account', async () => {
    const view = {
      masterIdentityKey: 'master',
      accountIndex: 2,
      identityKey: `03${'b'.repeat(64)}`,
      chain: 'main' as const,
      name: 'Savings',
    }
    viewAccount(view)
    await loadAccountViewProjection(view, {} as VaultMaster, {
      probe: async () => ({
        kind: 'present',
        etag: null,
        exportedAt: 1_700_000_000_000,
        bytes: 256,
        spendableSats: 42_000,
        actionCount: 7,
      }),
    })
    const html = renderToStaticMarkup(<DashboardSideColumn profile={profile} heldBsvSats={42_000} />)
    expect(html).toContain('view-only-side')
    expect(html).toContain('Savings · Read-only')
    expect(html).toContain('7 recorded actions')
    expect(html).not.toContain('LOCAL_HELD_ACTIVITY')
  })
})
