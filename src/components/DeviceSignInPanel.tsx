/**
 * BRC-100 secure migration onboarding panel.
 *
 * Legacy app sign-in (scan-to-login / email code) is retired. Existing
 * HandCash wallets migrate via the BRC-100 secure migration flow from
 * HandCash on the web or another HandCash app, or restore via recovery
 * phrase, key shares, or root key.
 */
import { Button } from '@aeon-ui/react'

type Props = {
  /** Arm the BRC-100 migration checkpoint and create a receiving wallet. */
  onStartMigration: () => void
  /** Recovery phrase, shares or key. */
  onOtherWays: () => void
  /** Recovery phrase restore. */
  onRecovery: () => void
  onCancel: () => void
}

export function DeviceSignInPanel({ onStartMigration, onOtherWays, onRecovery, onCancel }: Props) {
  return (
    <div className="auth-copy device-signin" data-aeon-scope="device-signin" data-aeon-state="migration">
      <h1 className="auth-title">Migrate your HandCash wallet</h1>

      <p className="auth-lede">
        Transfer your wallet using the BRC-100 secure migration flow from HandCash on the web or another HandCash app.
        Create a receiving wallet on this device first, then approve the encrypted import over BRC-100.
      </p>

      <div className="actions" data-aeon-part="migration-actions">
        <Button.Root variant="solid" className="btn btn-primary" onClick={onStartMigration}>
          <Button.Label>Start BRC-100 migration</Button.Label>
        </Button.Root>
        <Button.Root variant="ghost" className="btn btn-ghost" onClick={onRecovery}>
          <Button.Label>Use recovery phrase</Button.Label>
        </Button.Root>
      </div>

      <div className="actions" data-aeon-part="exits">
        <Button.Root variant="ghost" className="btn btn-ghost" onClick={onCancel}>
          <Button.Label>Back</Button.Label>
        </Button.Root>
        <Button.Root variant="ghost" className="btn btn-ghost" onClick={onOtherWays}>
          <Button.Label>Other restore methods</Button.Label>
        </Button.Root>
      </div>
    </div>
  )
}
