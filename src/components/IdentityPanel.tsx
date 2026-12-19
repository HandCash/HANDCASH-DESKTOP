import { errorText } from '../wallet/errorText'
import { Button } from '@aeon-ui/react'
import { useMachine } from '@xstate/react'
import { stateToAttr } from '@aeon-ui/core'
import { handlePurchaseMachine } from '../machines/handlePurchaseMachine'
import { PublicIdentitiesPanel } from './PublicIdentitiesPanel'
import { IdentityCards } from './IdentityCards'
import { HandleCardPreview3d } from './HandleCardPreview3d'
import { useEffect, useMemo, useState, useSyncExternalStore } from 'react'
import type { WalletProfile } from '../machines/appMachine'
import {
  claimedHandleForIdentity,
  subscribeClaimedCloudHandle,
  type ClaimedHandleState,
} from '../wallet/handleClaim'
import { formatHandCashHandle, normalizeHandleName } from '../wallet/handleFormat'
import { handleIptFromClaim } from '../wallet/handleIpt'
import {
  buyHandle,
  HANDLE_MARKET_ENABLED,
  HANDLE_MARKET_MIN_LENGTH,
  walletHandleMarketDeps,
} from '../wallet/handleMarket'
import { identityQrDataUrl, peekIdentityQrDataUrl } from '../wallet/identityQr'
import { toastError } from '../wallet/toast'
import { identityProfilesGeneration, subscribeIdentityProfiles } from '../wallet/identityProfiles'
import { issuerIdentitiesGeneration, subscribeIssuerIdentities } from '../wallet/issuerIdentities'
import {
  listPublicIdentities,
  publicIdentitiesGeneration,
  subscribePublicIdentities,
} from '../wallet/publicIdentities'
import { getWalletRuntime } from '../wallet/walletRuntime'
import { CLAIM_HANDLE_URL } from '../wallet/walletConfig'
import { SkeletonQr } from './Skeleton'
import { ProfileIdenticon } from './ProfileIdenticon'

type Props = {
  profile: WalletProfile
}

function shortIdentityKey(key: string): string {
  const k = key.trim()
  if (k.length <= 20) return k
  return `${k.slice(0, 10)}…${k.slice(-8)}`
}

export function IdentityPanel({ profile }: Props) {
  const [dataUrl, setDataUrl] = useState(() =>
    peekIdentityQrDataUrl(profile.identityKey),
  )
  const [claimed, setClaimed] = useState<ClaimedHandleState | null>(() =>
    claimedHandleForIdentity(profile.identityKey),
  )
  const [buyState, sendBuy] = useMachine(handlePurchaseMachine)
  const identities = useSyncExternalStore(subscribePublicIdentities, publicIdentitiesGeneration)
  const profiles = useSyncExternalStore(subscribeIdentityProfiles, identityProfilesGeneration)
  const packages = useSyncExternalStore(subscribeIssuerIdentities, issuerIdentitiesGeneration)
  /** Only a BAP profile has an ID apart from the wallet key. */
  const bapProfileId = useMemo(() => {
    try {
      const row = listPublicIdentities(getWalletRuntime()).find((entry) => entry.signer === 'wallet')
      return row?.profile?.source === 'bap' ? row.profile.id : null
    } catch {
      return null
    }
  }, [identities, profiles, packages, profile.identityKey])

  useEffect(() => {
    let cancelled = false
    void identityQrDataUrl(profile.identityKey)
      .then((url) => {
        if (!cancelled) setDataUrl(url)
      })
      .catch((err: unknown) => {
        if (!cancelled) {
          toastError(
            'QR failed',
            errorText(err),
          )
        }
      })
    return () => {
      cancelled = true
    }
  }, [profile.identityKey])

  useEffect(() => {
    const refresh = () =>
      setClaimed(claimedHandleForIdentity(profile.identityKey))
    refresh()
    const unsub = subscribeClaimedCloudHandle(refresh)
    const onVis = () => {
      if (document.visibilityState === 'visible') refresh()
    }
    document.addEventListener('visibilitychange', onVis)
    window.addEventListener('focus', refresh)
    return () => {
      unsub()
      document.removeEventListener('visibilitychange', onVis)
      window.removeEventListener('focus', refresh)
    }
  }, [profile.identityKey])

  const handleLabel = claimed
    ? formatHandCashHandle(claimed.handle, null)
    : null
  const handleIpt = useMemo(
    () => handleIptFromClaim(claimed, handleLabel, claimed?.ipt),
    [claimed, handleLabel],
  )

  const normalizedBuyHandle = normalizeHandleName(buyState.context.handleInput)
  const canBuyHandle =
    HANDLE_MARKET_ENABLED &&
    !buyState.matches('buying') &&
    normalizedBuyHandle.length >= HANDLE_MARKET_MIN_LENGTH &&
    /^[a-z0-9]([a-z0-9._-]{0,62}[a-z0-9])?$/.test(normalizedBuyHandle)

  const submitBuyHandle = async () => {
    if (!canBuyHandle) return
    sendBuy({ type: 'SUBMIT' })
    try {
      const res = await buyHandle(
        'https://handcash.io',
        { handle: normalizedBuyHandle, identityKey: profile.identityKey },
        walletHandleMarketDeps(() => getWalletRuntime()?.instance?.identityKey ?? null),
      )
      setClaimed(claimedHandleForIdentity(profile.identityKey))
      sendBuy({
        type: 'SUCCEEDED',
        message: res.priceSats === 0
          ? `Claimed $${res.handle} with embedded 3D handle IPT`
          : `Issued $${res.handle} with embedded 3D handle IPT`,
      })
    } catch (err) {
      sendBuy({ type: 'FAILED', error: errorText(err) })
    }
  }

  const openClaim = () => {
    void window.handcash?.openExternal?.(CLAIM_HANDLE_URL)
  }

  return (
    <div
      className="nav-section-body identity-nav nav-section-with-scroll"
      data-aeon-scope="identity"
    >
      <div className="connected-panel-head">
        <h2>Identity</h2>
      </div>
      {/*
       * Same scroll contract as Friends / Collect / Apps: pinned head + one
       * scroll body. No extra identity-body pad shell.
       */}
      <div className="nav-section-scroll-body">
        <IdentityCards identityKey={profile.identityKey} ownHandle={handleIpt} />
        <section className="identity-card" aria-label="Wallet identity">
          <div className="identity-hero">
            <div className="identity-qr">
              <div className="identity-qr-frame">
                {dataUrl ? (
                  <img
                    src={dataUrl}
                    alt="Identity QR"
                    width={112}
                    height={112}
                  />
                ) : (
                  <SkeletonQr />
                )}
              </div>
            </div>

            <div className="identity-meta">
              <ul className="identity-list">
                <li className="identity-field">
                  <span className="identity-field-label">Network</span>
                  <strong
                    className="identity-network"
                    data-network={profile.chain}
                  >
                    {profile.chain === 'main'
                      ? 'Bitcoin SV Mainnet'
                      : 'Bitcoin SV Testnet'}
                  </strong>
                </li>
                {bapProfileId ? (
                  <li className="identity-field">
                    <span className="identity-field-label">Profile ID</span>
                    <strong className="mono identity-bap-id" title={bapProfileId}>
                      <ProfileIdenticon id={bapProfileId} />
                      {shortIdentityKey(bapProfileId)}
                    </strong>
                  </li>
                ) : null}
              </ul>
              {handleIpt.state === 'empty' ? (
                <Button.Root
                  variant="ghost"
                  className="btn btn-ghost identity-claim-btn"
                  onClick={openClaim}
                >
                  <Button.Label>Claim handle</Button.Label>
                </Button.Root>
              ) : null}
            </div>
          </div>
          <p className="identity-note">
            {bapProfileId
              ? 'People pay your wallet key. Your profile ID is the public name they check: a copycat can borrow your name and picture, never this ID.'
              : 'People pay your wallet key, and your profile is signed by it: a copycat can borrow your name and picture, never this key.'}
          </p>
        </section>

        {handleIpt.state === 'empty' && HANDLE_MARKET_ENABLED ? (
          <section
            className="identity-card identity-buy-handle"
            aria-label="Buy or claim a handle"
            data-aeon-scope="handle-purchase"
            data-aeon-state={stateToAttr(buyState.value)}
          >
            <h3>Buy or claim a handle</h3>
            <p className="identity-note">
              Preview your live 3D handle identity card below before confirming. The GLB model and card image are embedded directly into your minted handle IPT NFT.
            </p>
            <HandleCardPreview3d
              handle={normalizedBuyHandle || 'yourname'}
              identityKey={profile.identityKey}
            />
            <div className="identity-buy-handle-row">
              <input
                type="text"
                className="input"
                placeholder="$yourhandle"
                aria-label="Handle to buy or claim"
                value={buyState.context.handleInput}
                disabled={buyState.matches('buying')}
                onChange={(event) => sendBuy({ type: 'EDIT', value: event.target.value })}
                onKeyDown={(event) => {
                  if (event.key === 'Enter') void submitBuyHandle()
                }}
              />
              <Button.Root
                variant="solid"
                className="btn btn-primary"
                disabled={!canBuyHandle}
                onClick={() => void submitBuyHandle()}
              >
                <Button.Label>
                  {buyState.matches('buying') ? 'Buying…' : 'Buy / Claim handle'}
                </Button.Label>
              </Button.Root>
            </div>
            {buyState.context.status ? (
              <p className="identity-note">{buyState.context.status}</p>
            ) : null}
            {buyState.context.error ? (
              <p className="error" role="alert">{buyState.context.error}</p>
            ) : null}
          </section>
        ) : null}

        <PublicIdentitiesPanel
          key={`${profile.chain}:${profile.identityKey}`}
          profile={profile}
        />
      </div>
    </div>
  )
}
