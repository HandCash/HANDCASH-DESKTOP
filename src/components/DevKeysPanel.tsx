import { Button, Field } from '@aeon-ui/react'
import { useEffect, useRef, useState, useSyncExternalStore } from 'react'
import { stateToAttr } from '@aeon-ui/core'
import { MetricStrip } from '@aeon-ui/ui'
import { useMachine } from '@xstate/react'
import { useAsyncAction } from '../hooks/useAsyncAction'
import { useDisplayCurrency } from '../hooks/useDisplayCurrency'
import { devKeysPanelMachine } from '../machines/devKeysPanelMachine'
import { copyText } from '../wallet/clipboard'
import {
  devKeysRevision,
  devWalletHoldings,
  exportDevKeyConfig,
  exportDevKeyPrivateKey,
  fundDevWallet,
  generateDevKey,
  listDevKeys,
  recoverDevWallet,
  refreshDevWallet,
  removeDevKey,
  revokeDevKeyCertificate,
  subscribeDevKeys,
  type DevKeyView,
  type DevWalletStatus,
} from '../wallet/devKeys'
import type { DisplayCurrency } from '../wallet/displayCurrency'
import { formatPrimaryFromSats, formatSecondaryFromSats } from '../wallet/fx'
import { WalletPaymentDenied } from '../wallet/permissions'
import {
  publicIdentitiesGeneration,
  subscribePublicIdentities,
} from '../wallet/publicIdentities'
import { formatSats } from '../wallet/session'
import { playWalletSound } from '../wallet/soundService'
import { toastError, toastSuccess } from '../wallet/toast'
import {
  getWalletRuntime,
  requireWalletRuntime,
} from '../wallet/walletRuntime'
import { launchConnectedApp } from '../wallet/openAppInWalletBrowser'
import { AsyncActionPrompt } from './AsyncActionPrompt'
import { EmptyState } from './EmptyState'
import {
  CheckIcon,
  CodeIcon,
  CopyIcon,
  EyeIcon,
  EyeOffIcon,
  KeyIcon,
  WalletScopeIcon,
} from './icons'
import { Skeleton } from './Skeleton'

const BRC_WORKER_ORIGIN = 'https://brc-cloud.bcryderman.workers.dev'

type DevKeyAction =
  | 'create'
  | 'copy'
  | 'copyKey'
  | 'fund'
  | 'recover'
  | 'refresh'
  | 'remove'
  | 'revoke'

const MASKED_PRIVATE_KEY = '•'.repeat(64)
const COPIED_RESET_MS = 2_000

const FUND_PRESETS = [1_000, 10_000, 100_000] as const

function shortHex(value: string, head = 8, tail = 6): string {
  if (value.length <= head + tail + 2) return value
  return `${value.slice(0, head)}…${value.slice(-tail)}`
}

function createdLabel(at: number): string | null {
  if (!at) return null
  return `Created ${new Date(at).toLocaleDateString(undefined, {
    month: 'short',
    day: 'numeric',
    year: 'numeric',
  })}`
}

function signLabel(key: DevKeyView): string | null {
  if (!key.sign) return null
  if (!key.publicKey) return 'Another identity'
  return key.sign.state === 'active' && key.sign.name
    ? `Signs as ${key.sign.name}`
    : 'Signing retired'
}

function walletStatusBadge(status: DevWalletStatus): { label: string; state: string } {
  switch (status.kind) {
    case 'loading':
      return { label: 'Syncing', state: 'loading' }
    case 'ready':
      return { label: 'Active', state: 'active' }
    case 'settling':
      return { label: 'Settling', state: 'settling' }
    case 'unreachable':
      return { label: 'Unreachable', state: 'unreachable' }
  }
}

function walletNote(
  status: DevWalletStatus,
  host: string,
  currency: DisplayCurrency,
): string {
  switch (status.kind) {
    case 'loading':
      return `Reading ${host}…`
    case 'ready':
      return `Storage: ${host}. Only this server spends what you fund.`
    case 'unreachable':
      return `Cannot reach ${host}: ${status.error}`
    case 'settling':
      return [
        status.funding > 0
          ? `${formatPrimaryFromSats(status.funding, currency)} on its way to the server`
          : null,
        status.recovering > 0
          ? `${formatPrimaryFromSats(status.recovering, currency)} on its way back — Recover finishes it`
          : null,
      ]
        .filter(Boolean)
        .join(' · ')
  }
}

const SIGN_RISK = (name: string) =>
  `Whoever holds this key can rotate ${name}’s identity key and take the identity from you. Rotate the identity key on Identity to retire it.`

function signNote(key: DevKeyView): string {
  if (!key.publicKey) return 'Present the identity it signs as to use it.'
  if (key.sign?.state === 'active') return SIGN_RISK(key.sign.name ?? 'this')
  return 'An identity key rotation retired it. It no longer signs.'
}

function copyBody(key: DevKeyView): string {
  const signs = key.sign?.state === 'active' ? key.sign.name : null
  if (signs) return SIGN_RISK(signs)
  if (key.certificate?.state === 'active') {
    return 'Copies the .env block with the isolated server wallet key, storage URL, and active BRC-52 certificate. Revoke the certificate any time from this card.'
  }
  return 'Copies the .env block for this isolated server wallet. It can spend only what you fund it with.'
}

function removable(key: DevKeyView): boolean {
  if (key.sign?.state === 'active') return false
  if (!key.wallet) return true
  const { status } = key.wallet
  return (
    status.kind === 'ready' &&
    status.summary.money === 0 &&
    status.summary.items === 0 &&
    status.summary.tokens === 0
  )
}

function recoverable(key: DevKeyView): boolean {
  if (!key.wallet) return false
  const { status } = key.wallet
  if (status.kind === 'settling' && status.recovering > 0) return true
  return (devWalletHoldings(status)?.money ?? 0) > 0
}

function WalletMetrics({
  status,
  currency,
}: {
  status: DevWalletStatus
  currency: DisplayCurrency
}) {
  const held = devWalletHoldings(status)
  const value = (text: string) =>
    held ? (
      text
    ) : status.kind === 'unreachable' ? (
      '—'
    ) : (
      <Skeleton width="3.5rem" height="1rem" />
    )
  return (
    <MetricStrip.Root density="loose" className="dev-wallet-metrics">
      <MetricStrip.Chip>
        <MetricStrip.Value>
          {value(held ? formatPrimaryFromSats(held.money, currency) : '')}
        </MetricStrip.Value>
        <MetricStrip.Label>
          Balance
          {held && held.money > 0
            ? ` · ${formatSecondaryFromSats(held.money, currency)}`
            : ''}
        </MetricStrip.Label>
      </MetricStrip.Chip>
      <MetricStrip.Chip>
        <MetricStrip.Value>
          {value(held ? held.items.toLocaleString() : '')}
        </MetricStrip.Value>
        <MetricStrip.Label>{held?.items === 1 ? 'Item' : 'Items'}</MetricStrip.Label>
      </MetricStrip.Chip>
      <MetricStrip.Chip>
        <MetricStrip.Value>
          {value(held ? held.tokens.toLocaleString() : '')}
        </MetricStrip.Value>
        <MetricStrip.Label>{held?.tokens === 1 ? 'Token' : 'Tokens'}</MetricStrip.Label>
      </MetricStrip.Chip>
    </MetricStrip.Root>
  )
}

function Overview({
  keys,
  currency,
}: {
  keys: DevKeyView[]
  currency: DisplayCurrency
}) {
  const wallets = keys.flatMap((k) => (k.wallet ? [k.wallet.status] : []))
  const activeCerts = keys.filter((k) => k.certificate?.state === 'active').length
  const held = wallets.map(devWalletHoldings)
  const reading = wallets.some(
    (s, i) => held[i] == null && s.kind !== 'unreachable',
  )
  const unreachable = held.filter((h) => h == null).length
  const money = held.reduce((sum, h) => sum + (h?.money ?? 0), 0)
  return (
    <MetricStrip.Root
      density="loose"
      className="dev-wallet-metrics"
      data-aeon-part="overview"
    >
      <MetricStrip.Chip>
        <MetricStrip.Value>{keys.length}</MetricStrip.Value>
        <MetricStrip.Label>
          {keys.length === 1 ? 'Key' : 'Keys'}
          {wallets.length > 0 ? ` · ${wallets.length} wallet${wallets.length === 1 ? '' : 's'}` : ''}
        </MetricStrip.Label>
      </MetricStrip.Chip>
      <MetricStrip.Chip>
        <MetricStrip.Value>{activeCerts}</MetricStrip.Value>
        <MetricStrip.Label>
          {activeCerts === 1 ? 'Active cert' : 'Active certs'}
        </MetricStrip.Label>
      </MetricStrip.Chip>
      <MetricStrip.Chip>
        <MetricStrip.Value>
          {reading ? (
            <Skeleton width="3.5rem" height="1rem" />
          ) : unreachable === wallets.length && wallets.length > 0 ? (
            '—'
          ) : (
            formatPrimaryFromSats(money, currency)
          )}
        </MetricStrip.Value>
        <MetricStrip.Label>
          Held by servers
          {!reading && unreachable > 0 ? ` · ${unreachable} offline` : ''}
        </MetricStrip.Label>
      </MetricStrip.Chip>
    </MetricStrip.Root>
  )
}

/**
 * Developer keys: isolated server wallet + revocable BRC-52 certificate.
 * Legacy identity-signing keys remain listed until rotated.
 */
export function DevKeysPanel() {
  useSyncExternalStore(subscribeDevKeys, devKeysRevision)
  useSyncExternalStore(subscribePublicIdentities, publicIdentitiesGeneration)
  const [snapshot, send] = useMachine(devKeysPanelMachine)
  const currency = useDisplayCurrency()
  const action = useAsyncAction<DevKeyAction>()
  const [amount, setAmount] = useState('')
  const [copiedTarget, setCopiedTarget] = useState<string | null>(null)
  const copiedTimerRef = useRef<number | null>(null)
  const runtime = getWalletRuntime()
  const keys = runtime ? listDevKeys(runtime) : []
  const walletList = keys
    .filter((k) => k.wallet && k.publicKey)
    .map((k) => k.n)
    .join(',')

  useEffect(() => {
    if (!runtime || !walletList) return
    for (const n of walletList.split(',').map(Number)) {
      void refreshDevWallet(runtime, n).catch(() => {})
    }
  }, [runtime, walletList])

  useEffect(() => {
    return () => {
      if (copiedTimerRef.current !== null) window.clearTimeout(copiedTimerRef.current)
      send({ type: 'HIDE_REVEAL' })
    }
  }, [send])

  if (!runtime) return null
  const fundKey = snapshot.matches('funding') ? snapshot.context.fundKey : null
  const inspectKey = snapshot.matches('inspecting') ? snapshot.context.certKey : null
  const revealedKey = snapshot.context.revealedKey
  const fundSats = Math.trunc(Number(amount))
  const fundable = Number.isFinite(fundSats) && fundSats > 0

  const markCopied = (target: string) => {
    if (copiedTimerRef.current !== null) window.clearTimeout(copiedTimerRef.current)
    setCopiedTarget(target)
    copiedTimerRef.current = window.setTimeout(() => {
      setCopiedTarget((cur) => (cur === target ? null : cur))
      copiedTimerRef.current = null
    }, COPIED_RESET_MS)
  }

  const run = async (
    kind: DevKeyAction,
    task: () => Promise<string | null>,
    confirm?: Parameters<typeof action.run>[2],
  ) => {
    let done: string | null = null
    const outcome = await action.run(
      kind,
      async () => {
        done = await task()
      },
      confirm,
    )
    if (outcome.ok) {
      playWalletSound('soft')
      if (done) toastSuccess(done)
    } else if (outcome.error) {
      toastError('Developer key', outcome.error)
    }
    return outcome.ok
  }

  const create = () =>
    void run('create', async () => {
      const n = await generateDevKey(requireWalletRuntime())
      return `Key ${n} created`
    })

  const openPortal = () =>
    launchConnectedApp(BRC_WORKER_ORIGIN, `${BRC_WORKER_ORIGIN}/`, 'in-app')

  const copyField = async (value: string, label: string, target?: string) => {
    if (await copyText(value, { label, quiet: true })) {
      if (target) markCopied(target)
      toastSuccess(`${label} copied`)
    } else {
      toastError('Developer key', `Could not copy ${label.toLowerCase()}.`)
    }
  }

  const copyRawPrivateKey = (key: DevKeyView) => {
    const target = `priv:${key.n}`
    const doCopy = async () => {
      const rawKey = exportDevKeyPrivateKey(requireWalletRuntime(), key.n)
      if (!(await copyText(rawKey, { label: 'private key', quiet: true }))) {
        throw new Error('Could not copy the private key.')
      }
      markCopied(target)
      return `Key ${key.n} private key copied`
    }
    if (key.sign?.state === 'active') {
      void run('copyKey', doCopy, {
        confirm: {
          title: `Copy Key ${key.n} private key?`,
          body: SIGN_RISK(key.sign.name ?? 'this'),
          confirmLabel: 'Copy key',
        },
      })
    } else {
      void run('copyKey', doCopy)
    }
  }

  const copyEnvConfig = (key: DevKeyView) => {
    const target = `env:${key.n}`
    const doCopy = async () => {
      const env = exportDevKeyConfig(requireWalletRuntime(), key.n)
      if (!(await copyText(env, { label: 'developer key env', quiet: true }))) {
        throw new Error('Could not copy the .env config.')
      }
      markCopied(target)
      return `Key ${key.n} .env copied`
    }
    if (key.sign?.state === 'active') {
      void run('copy', doCopy, {
        confirm: {
          title: `Copy Key ${key.n} .env?`,
          body: copyBody(key),
          confirmLabel: 'Copy .env',
        },
      })
    } else {
      void run('copy', doCopy)
    }
  }

  const credentialsSection = (key: DevKeyView) => {
    if (!key.publicKey) return null
    const pubTarget = `pub:${key.n}`
    const privTarget = `priv:${key.n}`
    const pubCopied = copiedTarget === pubTarget
    const privCopied = copiedTarget === privTarget
    const isRevealed = revealedKey === key.n
    let revealedSecret = ''
    if (isRevealed) {
      try {
        revealedSecret = exportDevKeyPrivateKey(runtime, key.n)
      } catch {
        revealedSecret = ''
      }
    }
    return (
      <div data-aeon-part="credentials">
        <div data-aeon-part="credential-row">
          <div data-aeon-part="credential-head">
            <label data-aeon-part="credential-label" htmlFor={`dev-key-pubkey-${key.n}`}>
              Public key
            </label>
            <div data-aeon-part="credential-actions">
              <button
                type="button"
                data-aeon-part="credential-btn"
                data-aeon-state={pubCopied ? 'copied' : 'idle'}
                onClick={() => void copyField(key.publicKey!, 'Public key', pubTarget)}
              >
                {pubCopied ? <CheckIcon size={13} /> : <CopyIcon size={13} />}
                <span>{pubCopied ? 'Copied' : 'Copy'}</span>
              </button>
            </div>
          </div>
          <input
            id={`dev-key-pubkey-${key.n}`}
            type="text"
            readOnly
            spellCheck={false}
            autoComplete="off"
            data-aeon-part="credential-value"
            value={key.publicKey}
            aria-label={`Key ${key.n} public key`}
            onDoubleClick={(e) => e.currentTarget.select()}
          />
        </div>
        <div data-aeon-part="credential-row">
          <div data-aeon-part="credential-head">
            <label data-aeon-part="credential-label" htmlFor={`dev-key-secret-${key.n}`}>
              SERVER_PRIVATE_KEY
            </label>
            <div data-aeon-part="credential-actions">
              <button
                type="button"
                data-aeon-part="credential-btn"
                aria-pressed={isRevealed}
                onClick={() => send({ type: 'TOGGLE_REVEAL', n: key.n })}
              >
                {isRevealed ? <EyeOffIcon size={13} /> : <EyeIcon size={13} />}
                <span>{isRevealed ? 'Hide' : 'Reveal'}</span>
              </button>
              <button
                type="button"
                data-aeon-part="credential-btn"
                data-aeon-state={privCopied ? 'copied' : 'idle'}
                disabled={action.busy}
                onClick={() => copyRawPrivateKey(key)}
              >
                {privCopied ? <CheckIcon size={13} /> : <CopyIcon size={13} />}
                <span>{privCopied ? 'Copied' : 'Copy key'}</span>
              </button>
            </div>
          </div>
          <input
            id={`dev-key-secret-${key.n}`}
            type={isRevealed ? 'text' : 'password'}
            readOnly
            spellCheck={false}
            autoComplete="off"
            data-aeon-part="credential-value"
            data-aeon-state={isRevealed ? 'revealed' : 'masked'}
            value={isRevealed ? revealedSecret : MASKED_PRIVATE_KEY}
            aria-label={`Key ${key.n} SERVER_PRIVATE_KEY`}
            onDoubleClick={(e) => {
              if (isRevealed) e.currentTarget.select()
            }}
          />
        </div>
      </div>
    )
  }

  const fundForm = (n: number) => (
    <div className="settings-form" data-aeon-part="fund">
      <Field.Root className="field">
        <Field.Label htmlFor="dev-key-fund">Amount (sats)</Field.Label>
        <Field.Control
          id="dev-key-fund"
          inputMode="numeric"
          placeholder="10,000"
          value={amount}
          onChange={(e) => setAmount(e.target.value.replace(/[^\d]/g, ''))}
          autoComplete="off"
          autoFocus
        />
      </Field.Root>
      <div data-aeon-part="fund-presets">
        {FUND_PRESETS.map((sats) => (
          <button
            key={sats}
            type="button"
            className="permission-chip"
            data-aeon-state={fundSats === sats ? 'selected' : 'idle'}
            onClick={() => setAmount(String(sats))}
          >
            {formatSats(sats)} sats
          </button>
        ))}
      </div>
      <p data-aeon-part="fund-preview">
        {fundable
          ? `≈ ${formatPrimaryFromSats(fundSats, currency)} from this wallet. You approve it next.`
          : 'Paid from this wallet. You approve it next.'}
      </p>
      <div className="actions">
        <Button.Root
          variant="outline"
          className="btn"
          disabled={action.busy}
          onClick={() => send({ type: 'CANCEL' })}
        >
          <Button.Label>Cancel</Button.Label>
        </Button.Root>
        <Button.Root
          variant="solid"
          className="btn btn-primary"
          disabled={!fundable || action.busy}
          onClick={async () => {
            let paid = false
            const ok = await run('fund', async () => {
              try {
                await fundDevWallet(n, fundSats)
              } catch (error) {
                if (error instanceof WalletPaymentDenied) return null
                throw error
              }
              paid = true
              return `Sent ${formatSats(fundSats)} sats to Key ${n}`
            })
            if (ok && paid) {
              setAmount('')
              send({ type: 'DONE' })
            }
          }}
        >
          <Button.Label>
            {action.running('fund')
              ? 'Sending…'
              : fundable
                ? `Fund ${formatSats(fundSats)} sats`
                : 'Fund'}
          </Button.Label>
        </Button.Root>
      </div>
    </div>
  )

  const certificateSection = (key: DevKeyView) => {
    if (!key.certificate) return null
    const cert = key.certificate
    const expanded = inspectKey === key.n
    return (
      <div
        data-aeon-part="cert"
        data-aeon-state={cert.state}
      >
        <div data-aeon-part="cert-bar">
          <div data-aeon-part="cert-summary">
            <span data-aeon-part="cert-dot" data-aeon-state={cert.state} aria-hidden />
            <span data-aeon-part="cert-title">BRC-52 certificate</span>
            <span data-aeon-part="cert-status" data-aeon-state={cert.state}>
              {cert.state === 'active' ? 'Active' : 'Revoked'}
            </span>
          </div>
          <button
            type="button"
            data-aeon-part="cert-toggle"
            aria-expanded={expanded}
            onClick={() => send({ type: 'INSPECT_CERT', n: key.n })}
          >
            {expanded ? 'Hide details' : 'Certificate details'}
          </button>
        </div>
        {expanded ? (
          <dl data-aeon-part="cert-details">
            <div data-aeon-part="cert-row">
              <dt>Status</dt>
              <dd>
                {cert.state === 'active'
                  ? 'Active — included in Copy .env exports'
                  : 'Revoked — omitted from future .env exports'}
              </dd>
            </div>
            <div data-aeon-part="cert-row">
              <dt>Serial</dt>
              <dd>
                <button
                  type="button"
                  data-aeon-part="cert-copy"
                  title={cert.serialNumber}
                  onClick={() => void copyField(cert.serialNumber, 'Certificate serial')}
                >
                  {shortHex(cert.serialNumber, 12, 8)}
                </button>
              </dd>
            </div>
            <div data-aeon-part="cert-row">
              <dt>Certifier</dt>
              <dd>
                <button
                  type="button"
                  data-aeon-part="cert-copy"
                  title={cert.certifier}
                  onClick={() => void copyField(cert.certifier, 'Certifier key')}
                >
                  {shortHex(cert.certifier, 10, 8)}
                </button>
              </dd>
            </div>
            <div data-aeon-part="cert-row">
              <dt>Scope</dt>
              <dd>Isolated server wallet — cannot sign as your identity</dd>
            </div>
          </dl>
        ) : null}
      </div>
    )
  }

  const actions = (key: DevKeyView) => {
    const envCopied = copiedTarget === `env:${key.n}`
    return (
    <div data-aeon-part="key-actions">
      <Button.Root
        variant={key.wallet ? 'outline' : 'solid'}
        className={key.wallet ? 'btn' : 'btn btn-primary'}
        data-aeon-state={envCopied ? 'copied' : 'idle'}
        disabled={!key.publicKey || action.busy}
        onClick={() => copyEnvConfig(key)}
      >
        {envCopied ? <CheckIcon size={14} /> : <CopyIcon size={14} />}
        <Button.Label>
          {envCopied ? 'Copied' : action.running('copy') ? 'Copying…' : 'Copy .env'}
        </Button.Label>
      </Button.Root>
      {key.wallet ? (
        <Button.Root
          variant="solid"
          className="btn btn-primary"
          disabled={!key.publicKey || action.busy}
          onClick={() => {
            playWalletSound('soft')
            setAmount('')
            send({ type: 'FUND', n: key.n })
          }}
        >
          <Button.Label>Fund</Button.Label>
        </Button.Root>
      ) : null}
      {key.certificate?.state === 'active' ? (
        <Button.Root
          variant="ghost"
          className="btn btn-ghost"
          data-aeon-part="revoke"
          disabled={action.busy}
          onClick={() =>
            void run(
              'revoke',
              async () => {
                revokeDevKeyCertificate(requireWalletRuntime(), key.n)
                return `Key ${key.n} certificate revoked`
              },
              {
                confirm: {
                  title: `Revoke Key ${key.n} certificate?`,
                  body: 'Servers should stop trusting this certificate. The isolated wallet balance is unchanged — Recover still moves money back.',
                  confirmLabel: 'Revoke',
                },
              },
            )
          }
        >
          <Button.Label>{action.running('revoke') ? 'Revoking…' : 'Revoke'}</Button.Label>
        </Button.Root>
      ) : null}
      {recoverable(key) ? (
        <Button.Root
          variant="ghost"
          className="btn btn-ghost"
          disabled={!key.publicKey || action.busy}
          onClick={() =>
            void run(
              'recover',
              async () => {
                const result = await recoverDevWallet(key.n)
                return `Recovered ${formatPrimaryFromSats(result.satoshis, currency)}`
              },
              {
                confirm: {
                  title: `Recover Key ${key.n}?`,
                  body: 'Moves its money back here. Items and tokens stay with the server. Stop the server first.',
                  confirmLabel: 'Recover',
                },
              },
            )
          }
        >
          <Button.Label>{action.running('recover') ? 'Recovering…' : 'Recover'}</Button.Label>
        </Button.Root>
      ) : null}
      {key.wallet ? (
        <Button.Root
          variant="ghost"
          className="btn btn-ghost"
          disabled={!key.publicKey || action.busy || key.wallet.refreshing}
          onClick={() =>
            void run('refresh', async () => {
              await refreshDevWallet(requireWalletRuntime(), key.n)
              return null
            })
          }
        >
          <Button.Label>{key.wallet.refreshing ? 'Refreshing…' : 'Refresh'}</Button.Label>
        </Button.Root>
      ) : null}
      {removable(key) ? (
        <Button.Root
          variant="ghost"
          className="btn btn-ghost"
          data-aeon-part="remove"
          disabled={action.busy}
          onClick={() =>
            void run(
              'remove',
              async () => {
                await removeDevKey(requireWalletRuntime(), key.n)
                return null
              },
              {
                confirm: {
                  title: `Remove Key ${key.n}?`,
                  body: 'A server still holding it keeps working until you stop it.',
                  confirmLabel: 'Remove',
                },
              },
            )
          }
        >
          <Button.Label>{action.running('remove') ? 'Removing…' : 'Remove'}</Button.Label>
        </Button.Root>
      ) : null}
    </div>
    )
  }

  const card = (key: DevKeyView) => {
    const sign = signLabel(key)
    const created = createdLabel(key.createdAt)
    const statusBadge = key.wallet ? walletStatusBadge(key.wallet.status) : null
    return (
      <li
        key={key.n}
        data-aeon-part="key"
        data-aeon-state={key.wallet ? key.wallet.status.kind : 'sign-only'}
      >
        <div data-aeon-part="key-head">
          <span data-aeon-part="key-icon" aria-hidden>
            {key.sign ? <KeyIcon size={20} /> : <WalletScopeIcon size={20} />}
          </span>
          <div data-aeon-part="key-title">
            <strong>Key {key.n}</strong>
            <span data-aeon-part="key-meta">
              {created ? <span>{created}</span> : null}
            </span>
          </div>
          <div data-aeon-part="capabilities">
            {statusBadge ? (
              <span data-aeon-part="capability" data-aeon-state={statusBadge.state}>
                {statusBadge.label}
              </span>
            ) : null}
            {sign ? (
              <span
                data-aeon-part="capability"
                data-aeon-state={
                  key.sign?.state === 'active' && key.publicKey ? 'signing' : 'retired'
                }
              >
                {sign}
              </span>
            ) : null}
            {key.certificate ? (
              <span
                data-aeon-part="capability"
                data-aeon-state={
                  key.certificate.state === 'active' ? 'certificate' : 'revoked'
                }
              >
                {key.certificate.state === 'active' ? 'BRC-52' : 'Revoked'}
              </span>
            ) : null}
          </div>
        </div>
        {key.wallet ? (
          <>
            <WalletMetrics status={key.wallet.status} currency={currency} />
            <p data-aeon-part="key-note" data-aeon-state={key.wallet.status.kind}>
              {walletNote(key.wallet.status, key.wallet.storageHost, currency)}
            </p>
          </>
        ) : null}
        {credentialsSection(key)}
        {certificateSection(key)}
        {key.sign ? (
          <p
            data-aeon-part="key-note"
            data-aeon-state={
              key.sign.state === 'active' && key.publicKey ? 'sign-risk' : 'sign-only'
            }
          >
            {signNote(key)}
          </p>
        ) : null}
        {fundKey === key.n ? fundForm(key.n) : actions(key)}
      </li>
    )
  }

  return (
    <div
      className="nav-section-body settings-scroll"
      data-aeon-scope="dev-keys"
      data-aeon-state={stateToAttr(snapshot.value)}
    >
      <header data-aeon-part="header">
        <div data-aeon-part="header-copy">
          <h2 data-aeon-part="title">Developer keys</h2>
          <p data-aeon-part="explainer">
            Isolated server wallets with revocable BRC-52 certificates. Servers spend only what you fund and never see your identity key.
          </p>
        </div>
        <div data-aeon-part="header-actions">
          <Button.Root
            variant="outline"
            className="btn"
            onClick={openPortal}
          >
            <CodeIcon size={15} />
            <Button.Label>Dev portal</Button.Label>
          </Button.Root>
          <Button.Root
            variant="solid"
            className="btn btn-primary"
            disabled={action.busy || fundKey != null}
            onClick={create}
          >
            <Button.Label>{action.running('create') ? 'Creating…' : 'New key'}</Button.Label>
          </Button.Root>
        </div>
      </header>
      {keys.length === 0 ? (
        <div data-aeon-part="empty">
          <EmptyState
            icon={<KeyIcon size={24} />}
            title="No developer keys yet"
            body="Create a server key to provision an isolated wallet, a revocable BRC-52 certificate, and a ready-to-paste .env config."
            action={
              <Button.Root
                variant="solid"
                className="btn btn-primary"
                disabled={action.busy}
                onClick={create}
              >
                <Button.Label>
                  {action.running('create') ? 'Creating…' : 'Create developer key'}
                </Button.Label>
              </Button.Root>
            }
          />
        </div>
      ) : (
        <>
          <Overview keys={keys} currency={currency} />
          <ul data-aeon-part="keys" data-aeon-state={action.stateAttr}>
            {keys.map(card)}
          </ul>
        </>
      )}
      <AsyncActionPrompt action={action} />
    </div>
  )
}
