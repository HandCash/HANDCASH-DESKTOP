import { useState, useSyncExternalStore } from 'react'
import { Button } from '@aeon-ui/react'
import { Switch } from '@aeon-ui/ui'
import { useLab } from '../../hooks/useLab'
import { errorText } from '../../wallet/errorText'
import { LAB_FEATURES, setLabEnabled, type LabFeature } from '../../wallet/labs'
import {
  DEFAULT_SOLANA_RPC_URL,
  getSolanaRpcUrl,
  isValidSolanaRpcUrl,
  setSolanaRpcUrl,
  subscribeSolanaRpcUrl,
} from '../../wallet/solana'
import { playWalletSound } from '../../wallet/soundService'
import { toastError, toastSuccess } from '../../wallet/toast'
import { SettingsControlRow } from './SettingsControlRow'

function SolanaRpcSetting() {
  const saved = useSyncExternalStore(subscribeSolanaRpcUrl, getSolanaRpcUrl, getSolanaRpcUrl)
  const [draft, setDraft] = useState(saved)
  const dirty = draft.trim() !== saved
  const isCustom = saved !== DEFAULT_SOLANA_RPC_URL

  const save = () => {
    const next = draft.trim()
    if (next && !isValidSolanaRpcUrl(next)) {
      toastError('Invalid RPC URL', 'Use https:// or http://localhost for a local Solana node.')
      return
    }
    try {
      setSolanaRpcUrl(next)
      setDraft(getSolanaRpcUrl())
      playWalletSound('soft')
      toastSuccess('Solana RPC saved', 'Balances and sends will use this direct endpoint.')
    } catch (err) {
      toastError('Couldn’t save Solana RPC', errorText(err))
    }
  }

  return (
    <SettingsControlRow
      label="Solana RPC endpoint"
      description="Direct JSON-RPC (never routed through HandCash). Point to your own node for maximum privacy."
    >
      <div className="settings-inline-field" style={{ display: 'flex', gap: 6, alignItems: 'center', flexWrap: 'wrap' }}>
        <input
          type="url"
          aria-label="Solana RPC endpoint"
          value={draft}
          placeholder={DEFAULT_SOLANA_RPC_URL}
          onChange={(e) => setDraft(e.target.value)}
          style={{ minWidth: 220, flex: 1 }}
        />
        {dirty ? (
          <Button.Root variant="solid" onClick={save}>
            Save
          </Button.Root>
        ) : null}
        {isCustom ? (
          <Button.Root
            variant="ghost"
            onClick={() => {
              setSolanaRpcUrl('')
              setDraft(DEFAULT_SOLANA_RPC_URL)
              playWalletSound('soft')
            }}
          >
            Reset
          </Button.Root>
        ) : null}
      </div>
    </SettingsControlRow>
  )
}

function LabRow({ feature }: { feature: LabFeature }) {
  const enabled = useLab(feature.id)
  return (
    <>
      <SettingsControlRow label={feature.label} description={feature.description}>
        <Switch.Root
          checked={enabled}
          aria-label={feature.label}
          data-aeon-part="lab-switch"
          data-aeon-state={enabled ? 'on' : 'off'}
          onCheckedChange={(next) => {
            playWalletSound('soft')
            setLabEnabled(feature.id, next)
          }}
        />
      </SettingsControlRow>
      {feature.id === 'solana' && enabled ? <SolanaRpcSetting /> : null}
    </>
  )
}

/** Settings → Labs. Every feature starts off on this device.
 * Title lives in the nav breadcrumb / titlebar — no second panel head. */
export function LabsPanel() {
  return (
    <div
      className="nav-section-body settings-nav settings-scroll"
      data-aeon-scope="labs"
    >
      <p className="settings-row-desc" data-aeon-part="intro">
        Experimental features; off by default, on this device only.
      </p>
      <ul className="settings-list">
        {LAB_FEATURES.map((feature) => (
          <LabRow key={feature.id} feature={feature} />
        ))}
      </ul>
    </div>
  )
}
