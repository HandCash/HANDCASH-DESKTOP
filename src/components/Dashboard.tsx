import { sleep } from '../wallet/timing'
import { currentBsvReceiveAddress } from '../wallet/bsvReceiveAddress'
import { errorText } from '../wallet/errorText'
import { Button } from '@aeon-ui/react'
import { getActiveWallet, refreshSelectedWalletBalance } from '../wallet/session'
import {
  accountViewBalance,
  accountViewSats,
  clearAccountView,
  defaultTakeSteps,
  getAccountView,
  loadAccountViewProjection,
  subscribeAccountView,
  takeViewedAccountForSpend,
} from '../wallet/accountView'
import { readTrustedBalance } from '../wallet/balanceSnapshot'
import { toastError } from '../wallet/toast'
import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from 'react'
import { formatBsvSignificant } from '../wallet/session'
import { useSelectedSplMint, useTickerCoin } from '../features/tickerCoin'
import { refreshFromChain } from '../wallet/chainIngest'
import { isPhoneShell } from '../wallet/runtimePlatform'
import { useCompactShell } from '../wallet/isCompactShell'
import {
  formatUsd,
  formatUsdFromSats,
  getCachedUsdPerBsv,
  refreshUsdPerBsv,
  satsToUsd,
  subscribeUsdRate,
} from '../wallet/fx'
import { getHeldArcUsd, useCoinPrices, useHeldCoins, useHeldSol, useHeldSplTokens } from '../features/heldCoins'
import { formatSolShort, formatUnitsShort } from '../wallet/solana'
import { useShownCoinChains } from '../features/acceptedCoins'
import { COIN_INFO, formatCoinShort, isCoinChain } from '../wallet/coins/coinChains'
import { coinUsd } from '../wallet/heldValue'
import { formatUsdcAtoms } from '../wallet/arcUsdc'
import { getCachedBsvMarket, isStableMarketCoin, type MarketCoin } from '../wallet/bsvMarket'
import {
  getDisplayCurrency,
  subscribeDisplayCurrency,
  toggleDisplayCurrency,
  type DisplayCurrency,
} from '../wallet/displayCurrency'
import type { WalletProfile } from '../machines/appMachine'
import {
  SendIcon,
  ReceiveIcon,
  SwapIcon,
  CoinGlyphIcon,
} from './icons'
import { WalletAccountMenu } from './WalletAccountMenu'
import { FiatCurrencyMenu } from './FiatCurrencyMenu'
import { useFiatCurrency } from '../hooks/useFiatCurrency'
import { getFiatOption } from '../wallet/fiatCurrency'
import {
  claimedHandleForIdentity,
  subscribeClaimedCloudHandle,
  type ClaimedHandleState,
} from '../wallet/handleClaim'
import { formatHandCashHandle } from '../wallet/handleFormat'
import { buildPeerPayUri, isCompressedIdentityKeyHex } from '../wallet/peerPayUri'
import { useFitFontSize } from './FitSlot'
import {
  listConnectedApps,
  hasPendingPermissionPrompt,
  revokeOrigin,
  subscribeConnectedApps,
  subscribePermissionRequests,
  type ConnectedApp,
} from '../wallet/permissions'
import {
  getEmbeddedAppBrowser,
  getNavState,
  isMessagesNavChild,
  openReceiveFlow,
  openSetting,
  openSwapFlow,
  openSendFlow,
  subscribeEmbeddedAppBrowser,
  subscribeNav,
} from '../wallet/navStore'
import { playWalletSound } from '../wallet/soundService'
import { WalletNav } from './WalletNav'
import { DashboardSideColumn } from './DashboardSideColumn'
import { RenderProbe } from './RenderProbe'
import { pollDeviceMeshOnce, startDeviceMesh } from '../wallet/deviceMesh'
import { shouldYieldChainIngestToSpend } from '../wallet/walletCoordinator'

import { getWalletRuntime } from '../wallet/walletRuntime'
import { identityQrDataUrl } from '../wallet/identityQr'
import { whenRecomposeIdle } from '../wallet/recompose'

/**
 * Messagebox tip-hint poll — independent of the address-scan interval so a
 * peer payment/item hints can kick ingest before the next full chain tick.
 */
// 1.5s produced ~40 messagebox requests/minute and measurable idle renderer
// load. Five seconds keeps peer receives responsive without a permanent hot loop.
const TIP_HINT_POLL_MS = 5_000
/** Empty inbox + idle outbox — stretch the poll so the renderer is not hot forever. */
const TIP_HINT_POLL_IDLE_MS = 20_000
const TIP_HINT_POLL_HIDDEN_MS = 30_000
/** Consecutive empty visible polls before stretching to IDLE_MS. */
const TIP_HINT_IDLE_AFTER_EMPTY = 2
/**
 * Address scans return the complete P2PKH UTXO set. Large ordinal wallets can
 * produce hundreds of thousands of rows, so hidden windows must not continuously
 * download and parse that set. Messagebox hints remain on their lightweight loop.
 */
const CHAIN_POLL_HIDDEN_MS = 15 * 60_000
/**
 * Foreground fallback for sends that did not provide a BRC-29/item hint.
 * Direct peer receives still ingest from the 5s hint poll; explicit Refresh runs
 * immediately. Keeping the complete address scan at two minutes prevents the
 * 800k-item stress wallet from living in a permanent parse/GC loop.
 */
const CHAIN_POLL_PHONE_MS = 2 * 60_000
const CHAIN_POLL_DESKTOP_MS = 2 * 60_000
/**
 * Stale inbox / chat tip cards must not re-run funding-only Refresh every 5s.
 * pollInboundTipHints also dispatches `handcash:payment-hint`, so the same
 * txids used to be chased twice per tick. New txids still ingest immediately.
 */
const TIP_CHASE_BACKOFF_MS = CHAIN_POLL_DESKTOP_MS

function paymentHintTxid(raw: string | { txid?: string } | null | undefined): string {
  const id = (typeof raw === 'string' ? raw : raw?.txid ?? '').trim().toLowerCase()
  return /^[0-9a-f]{64}$/.test(id) ? id : ''
}

/** Retired hints are settled: no address-scan chase can credit them. */
function withoutRetired(txids: string[], retired: readonly string[]): string[] {
  return retired.length ? txids.filter((id) => !retired.includes(paymentHintTxid(id))) : txids
}

async function ackIngestedPaymentHints(
  hints: Array<{ txid: string; messageId?: string }>,
  spv: { importedTxids: string[]; ghostTxids: string[] },
  rootKeyHex?: string,
): Promise<void> {
  if (spv.importedTxids.length === 0 && spv.ghostTxids.length === 0) return
  const key = rootKeyHex ?? getActiveWallet()?.rootKeyHex
  if (!key) return
  const ackable = new Set([...spv.importedTxids, ...spv.ghostTxids])
  const ids = hints
    .filter((h) => h.messageId && ackable.has(h.txid))
    .map((h) => h.messageId!)
  if (ids.length === 0) return
  const { acknowledgeMessageIds } = await import('../wallet/messageTransport')
  await acknowledgeMessageIds(ids, key)
}

function nextChainPollMs(): number {
  // syncHealth.pendingTips is collectables-awaiting-origin (pill only). Never
  // accelerate full legacy UTXO rescans off that — it looped Syncing while
  // the hero stayed flat. Payment tips use handcash:payment-hint.
  if (typeof document !== 'undefined' && document.visibilityState === 'hidden') {
    return CHAIN_POLL_HIDDEN_MS
  }
  return isPhoneShell() ? CHAIN_POLL_PHONE_MS : CHAIN_POLL_DESKTOP_MS
}

type Props = {
  profile: WalletProfile
  balanceSats: number
  balancePending: boolean
  onSent: (balanceSats: number) => void
  onRefreshBalance: (balanceSats: number) => void
  onFail: (error: string) => void
  onAccountSwitchStarted: (profile: WalletProfile) => void
  onAccountSwitched: (profile: WalletProfile, balanceSats: number) => void
}

function shortIdentityLabel(key: string): string {
  const k = key.trim()
  if (k.length <= 16) return k
  return `${k.slice(0, 8)}…${k.slice(-6)}`
}

/** Handle, then BRC-169 identity key, then PeerPay. One label only. */
function walletIdentityChip(
  profile: WalletProfile,
  claimed: ClaimedHandleState | null,
): { label: string; copy: string } | null {
  if (claimed?.handle) {
    const label = formatHandCashHandle(claimed.handle, null)
    if (label) return { label, copy: claimed.display }
  }
  const key = profile.identityKey.trim()
  if (isCompressedIdentityKeyHex(key)) {
    return { label: shortIdentityLabel(key), copy: key }
  }
  try {
    const uri = buildPeerPayUri(key)
    return { label: `peerpay:${shortIdentityLabel(key)}`, copy: uri }
  } catch {
    return null
  }
}

type BalancePart = { coin: MarketCoin; text: string; unit: string; title: string }

function HiddenUnit({ unit }: { unit: string }) {
  return unit ? <span className="sr-only">{`\u00a0${unit}`}</span> : null
}

/** Vault master can host multiple account wallets (BRC-208). */
export function Dashboard({
  profile,
  balanceSats,
  balancePending,
  onSent,
  onRefreshBalance,
  onFail,
  onAccountSwitchStarted,
  onAccountSwitched,
}: Props) {
  const [connectedApps, setConnectedApps] = useState<ConnectedApp[]>(() => listConnectedApps())
  const [contentFullscreen, setContentFullscreen] = useState(() => {
    const child = getNavState().child
    return (
      isMessagesNavChild(child) ||
      child?.type === 'app-browser' ||
      Boolean(getEmbeddedAppBrowser() && hasPendingPermissionPrompt())
    )
  })
  const [browserPermissionOpen, setBrowserPermissionOpen] = useState(() => {
    return Boolean(getEmbeddedAppBrowser() && hasPendingPermissionPrompt())
  })

  const onRevoke = useCallback((origin: string) => {
    revokeOrigin(origin)
    setConnectedApps(listConnectedApps())
  }, [])
  const [usdPerBsv, setUsdPerBsv] = useState<number | null>(() => getCachedUsdPerBsv())
  const [currency, setCurrency] = useState<DisplayCurrency>(() => getDisplayCurrency())
  const [claimedHandle, setClaimedHandle] = useState<ClaimedHandleState | null>(() =>
    claimedHandleForIdentity(profile.identityKey),
  )
  const activeFlow = useSyncExternalStore(subscribeNav, () => getNavState().child?.type ?? null)
  /** An account held on another device, shown read-only; never moved by viewing. */
  const viewed = useSyncExternalStore(subscribeAccountView, getAccountView, getAccountView)
  const [takingViewed, setTakingViewed] = useState(false)
  // The view belongs to this open account; leave it when the account changes or the dashboard closes.
  useEffect(() => () => clearAccountView(), [profile.identityKey])
  useEffect(() => {
    if (!viewed) return
    const master = getWalletRuntime()?.instance?.vaultMaster
    if (!master) return
    void loadAccountViewProjection(viewed, master)
  }, [viewed?.identityKey, viewed?.accountIndex, viewed?.chain])

  /**
   * Spending from a viewed account moves it here quietly first. The flow opens
   * only once this device holds it and its history merged; any failure leaves
   * the open account as it was and nothing is spent.
   */
  const spendFrom = async (openFlow: () => void) => {
    const view = getAccountView()
    if (!view) {
      openFlow()
      return
    }
    const runtime = getWalletRuntime()
    const from = runtime?.instance
    if (!from) {
      toastError('Send', 'Unlock the vault before sending.')
      return
    }
    setTakingViewed(true)
    try {
      const steps = await defaultTakeSteps(
        { vaultMaster: from.vaultMaster, handle: from.handle, chain: from.chain, mnemonic: from.mnemonic },
        (next) => {
          const nextProfile: WalletProfile = {
            handle: next.handle,
            identityKey: next.identityKey,
            address: currentBsvReceiveAddress(next).address,
            chain: next.chain,
          }
          onAccountSwitchStarted(nextProfile)
          onAccountSwitched(nextProfile, readTrustedBalance(next.identityKey, next.chain) ?? 0)
        },
      )
      await takeViewedAccountForSpend({ view, master: from.vaultMaster }, steps)
      const current = getWalletRuntime()
      if (current) void refreshSelectedWalletBalance(current).catch(() => { /* Keep the cached paint. */ })
      openFlow()
    } catch (error) {
      const msg = errorText(error)
      const isBackupHostError = /backup host|history backup/i.test(msg)
      toastError(
        'Send',
        msg,
        isBackupHostError
          ? { label: 'History backup settings', onClick: () => openSetting('history-backup') }
          : undefined,
      )
    } finally {
      setTakingViewed(false)
    }
  }
  const compact = useCompactShell()
  const fiatCode = useFiatCurrency()
  const fiatOption = getFiatOption(fiatCode)
  const balanceSlotRef = useRef<HTMLDivElement>(null)
  const balanceBtnRef = useRef<HTMLButtonElement>(null)

  useEffect(() => subscribeConnectedApps(setConnectedApps), [])
  useEffect(() => {
    const syncLayout = () => {
      const child = getNavState().child
      const session = getEmbeddedAppBrowser()
      const browsing = child?.type === 'app-browser'
      const browserWithPrompt = Boolean(session && hasPendingPermissionPrompt())
      setContentFullscreen(isMessagesNavChild(child) || browsing || browserWithPrompt)
      setBrowserPermissionOpen(browserWithPrompt)
    }
    const unsubNav = subscribeNav(syncLayout)
    const unsubBrowser = subscribeEmbeddedAppBrowser(() => syncLayout())
    const unsubPerm = subscribePermissionRequests(() => syncLayout())
    return () => {
      unsubNav()
      unsubBrowser()
      unsubPerm()
    }
  }, [])

  useEffect(() => {
    const refresh = () => setClaimedHandle(claimedHandleForIdentity(profile.identityKey))
    refresh()
    return subscribeClaimedCloudHandle(refresh)
  }, [profile.identityKey])
  useEffect(() => subscribeUsdRate(setUsdPerBsv), [])
  useEffect(() => subscribeDisplayCurrency(setCurrency), [])
  useEffect(() => {
    return startDeviceMesh(profile.identityKey)
  }, [profile.identityKey])
  useEffect(() => {
    // Mobile uses this lifecycle to keep the unlocked wallet's foreground
    // service alive while Android backgrounds the WebView.
    document.dispatchEvent(new Event('handcash:wallet-unlocked'))
    return () => {
      document.dispatchEvent(new Event('handcash:wallet-locked'))
    }
  }, [])
  useEffect(() => {
    // First Identity tab visit used to block ~3s generating this QR on a phone.
    void identityQrDataUrl(profile.identityKey)
  }, [profile.identityKey])

  useEffect(() => {
    void refreshUsdPerBsv()
    const id = window.setInterval(() => {
      void refreshUsdPerBsv()
    }, 5 * 60_000)
    return () => window.clearInterval(id)
  }, [])

  const heldCoins = useHeldCoins()
  const heldSol = useHeldSol()
  const heldSplTokens = useHeldSplTokens()
  const coinPrices = useCoinPrices()
  const tickerCoin = useTickerCoin()
  const selectedSplMint = useSelectedSplMint()
  const selectedSpl = selectedSplMint ? heldSplTokens.find((t) => t.mint === selectedSplMint) ?? null : null
  const solPriceUsd = getCachedBsvMarket('sol')?.priceUsd ?? null
  const bsvUsd = usdPerBsv == null ? null : satsToUsd(balanceSats, usdPerBsv)
  const shownChains = useShownCoinChains()
  const heldChains = shownChains.filter((chain) => heldCoins[chain] > 0n)
  const heldCoinUsd = heldChains.map((chain) => ({ coin: chain as MarketCoin, ticker: COIN_INFO[chain].ticker, usd: coinUsd(chain, heldCoins[chain], coinPrices[chain]) }))
  // Portfolio total for the chrome pill — sum when other coins are priced.
  const splitParts =
    heldChains.length > 0 && bsvUsd != null && heldCoinUsd.every((c) => c.usd != null)
      ? [{ coin: 'bsv' as MarketCoin, ticker: 'BSV', usd: bsvUsd }, ...heldCoinUsd.map((c) => ({ coin: c.coin, ticker: c.ticker, usd: c.usd! }))]
      : null
  const totalUsd = splitParts?.reduce((sum, p) => sum + p.usd, 0) ?? null
  const usdLabel =
    totalUsd != null ? formatUsd(totalUsd)
    : heldChains.length > 0 ? '—'
    : formatUsdFromSats(balanceSats, usdPerBsv)
  const bsvLabel = formatBsvSignificant(balanceSats, 4)
  // The hero never names BSV: its coin mark stands for the unit.
  const bsvText = bsvLabel.endsWith(' BSV') ? bsvLabel.slice(0, -' BSV'.length) : bsvLabel
  // Hero always follows the ticker coin — glyph + that coin's amount (0 if none).
  const focus: BalancePart =
    tickerCoin === 'bsv'
      ? { coin: 'bsv', text: bsvText, unit: '', title: bsvText }
      : isStableMarketCoin(tickerCoin)
        ? (() => {
            const units = getHeldArcUsd()
            const text = formatUsdcAtoms(units)
            return { coin: tickerCoin, text, unit: 'USDC', title: `${text} USDC` }
          })()
        : tickerCoin === 'sol'
          ? (() => {
              if (selectedSpl) {
                const text = formatUnitsShort(BigInt(selectedSpl.amount), selectedSpl.decimals)
                return { coin: 'sol' as MarketCoin, text, unit: selectedSpl.symbol, title: `${text} ${selectedSpl.symbol}` }
              }
              const text = formatSolShort(heldSol)
              return { coin: 'sol' as MarketCoin, text, unit: 'SOL', title: `${text} SOL` }
            })()
          : isCoinChain(tickerCoin)
            ? (() => {
                const units = heldCoins[tickerCoin]
                const text = formatCoinShort(tickerCoin, units)
                const unit = COIN_INFO[tickerCoin].ticker
                return { coin: tickerCoin, text, unit, title: `${text} ${unit}` }
              })()
            : { coin: 'bsv', text: bsvText, unit: '', title: bsvText }
  // Focused coin's own USD for the headline. Portfolio total stays in the pill.
  const focusUsd =
    focus.coin === 'bsv'
      ? bsvUsd
      : isStableMarketCoin(focus.coin)
        ? Number(getHeldArcUsd()) / 1e6
        : focus.coin === 'sol'
          ? selectedSpl
            ? selectedSpl.usdPeg != null
              ? (Number(selectedSpl.amount) / 10 ** selectedSpl.decimals) * selectedSpl.usdPeg
              : null
            : solPriceUsd == null
              ? null
              : (Number(heldSol) / 1e9) * solPriceUsd
          : isCoinChain(focus.coin)
            ? coinUsd(focus.coin, heldCoins[focus.coin], coinPrices[focus.coin])
            : null
  const focusUsdLabel = focusUsd == null ? '—' : formatUsd(focusUsd)

  useFitFontSize(balanceSlotRef, balanceBtnRef, {
    maxPx: 28,
    minPx: 8,
    watch: `${currency}|${fiatCode}|${tickerCoin}|${usdLabel}|${focusUsdLabel}|${focus.title}`,
  })

  useEffect(() => {
    const onOnline = () => {
      void refreshFromChain({ forceReview: true, announceReceive: false }).then((sats) => {
        if (sats != null) onRefreshBalance(sats)
      })
    }
    window.addEventListener('online', onOnline)
    return () => window.removeEventListener('online', onOnline)
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [profile.address, profile.identityKey])

  useEffect(() => {
    let cancelled = false
    let tickInFlight = false
    let pollTimer: number | null = null
    let tipHintTimer: number | null = null
    /** Visible polls with empty inbox + idle outbox — drives IDLE tip cadence. */
    let emptyTipPolls = 0
    const chasedAt = new Map<string, number>()
    const chaseHeld = new Set<string>()

    const takeChaseable = (txids: Iterable<string>): string[] => {
      const now = Date.now()
      const out: string[] = []
      const seen = new Set<string>()
      for (const raw of txids) {
        const id = paymentHintTxid(raw)
        if (!id || seen.has(id)) continue
        seen.add(id)
        if (chaseHeld.has(id)) continue
        if (now - (chasedAt.get(id) ?? 0) < TIP_CHASE_BACKOFF_MS) continue
        chaseHeld.add(id)
        out.push(id)
      }
      return out
    }

    const releaseChase = (txids: Iterable<string>, remember: boolean) => {
      const now = Date.now()
      for (const raw of txids) {
        const id = paymentHintTxid(raw)
        if (!id) continue
        chaseHeld.delete(id)
        if (remember) chasedAt.set(id, now)
      }
    }

    const scheduleNext = (delayMs?: number) => {
      if (cancelled) return
      if (pollTimer != null) window.clearTimeout(pollTimer)
      const delay = delayMs ?? nextChainPollMs()
      pollTimer = window.setTimeout(() => {
        void sync().finally(() => scheduleNext())
      }, delay)
    }

    const nextTipHintDelayMs = (): number => {
      if (typeof document !== 'undefined' && document.visibilityState === 'hidden') {
        return TIP_HINT_POLL_HIDDEN_MS
      }
      if (emptyTipPolls >= TIP_HINT_IDLE_AFTER_EMPTY) return TIP_HINT_POLL_IDLE_MS
      return TIP_HINT_POLL_MS
    }

    const scheduleTipHintPoll = (delayMs?: number) => {
      if (cancelled) return
      if (tipHintTimer != null) window.clearTimeout(tipHintTimer)
      const delay = delayMs ?? nextTipHintDelayMs()
      tipHintTimer = window.setTimeout(() => {
        void pollTipHints().finally(() => scheduleTipHintPoll())
      }, delay)
    }

    const noteTipPollActivity = (busy: boolean) => {
      if (busy) emptyTipPolls = 0
      else emptyTipPolls += 1
    }

    let ingestInFlight = false
    const pollTipHints = async () => {
      if (cancelled) return
      if (hasPendingPermissionPrompt()) return
      if (shouldYieldChainIngestToSpend()) return
      if (typeof document !== 'undefined' && document.visibilityState === 'hidden') {
        return
      }
      let chaseable: string[] = []
      try {
        const runtime = getWalletRuntime()
        const active = runtime?.instance
        if (!runtime || !active?.rootKeyHex) return
        const { pollInboundTipHints } = await import('../wallet/messageTransport')
        const { listFriends } = await import('../wallet/friends')
        const map = new Map(
          listFriends().map((f) => [f.identityKey.toLowerCase(), f.id]),
        )
        const {
          flushPendingBrc29Outbox,
          ingestLocalSameVaultBrc29Notices,
          dueBrc29NoticeCount,
        } = await import('../wallet/pendingBrc29Outbox')
        const {
          flushPendingItemOutbox,
          dueItemNoticeCount,
        } = await import('../wallet/pendingItemOutbox')
        const outboxBusy =
          dueBrc29NoticeCount() > 0 || dueItemNoticeCount() > 0
        await flushPendingBrc29Outbox({ rootKeyHex: active.rootKeyHex, runtime })
        await ingestLocalSameVaultBrc29Notices(runtime)
        await flushPendingItemOutbox({ rootKeyHex: active.rootKeyHex, runtime })
        const hints = await pollInboundTipHints({
          rootKeyHex: active.rootKeyHex,
          peerIdForSender: (ik) => map.get(ik.toLowerCase()) ?? null,
        })
        // Inbox cards already dispatch `handcash:payment-hint` inside
        // pollInboundTipHints. Skip the 2MB chat walk on that path.
        if (cancelled) return
        if (hints.tipHints > 0) {
          noteTipPollActivity(true)
          return
        }
        const { ingestPaymentsFromTipHints, pendingBrc29HintsFromChat } =
          await import('../wallet/sendBrc29Payment')
        const fromChat = pendingBrc29HintsFromChat()
        const chatOnly = fromChat.filter((h) => paymentHintTxid(h) !== '')
        if (chatOnly.length === 0) {
          noteTipPollActivity(outboxBusy)
          return
        }
        noteTipPollActivity(true)
        const combined = chatOnly
        const chaseable = takeChaseable(combined.map((h) => h.txid))
        if (chaseable.length === 0) return
        if (ingestInFlight) {
          releaseChase(chaseable, false)
          return
        }
        ingestInFlight = true
        // SPV-first: tip/pay card hands us the txid → BEEF → sweep our outs.
        // Address scan is only the fallback / secondary verify.
        void (async () => {
          try {
            const spv = await ingestPaymentsFromTipHints(
              combined.filter((h) => chaseable.includes(paymentHintTxid(h))),
            )
            if (cancelled) return
            if (spv.balanceSats != null) onRefreshBalance(spv.balanceSats)
            await ackIngestedPaymentHints(
              hints.paymentHints,
              spv,
              active.rootKeyHex,
            )
            if (spv.imported > 0) {
              scheduleNext()
              return
            }
            await chasePaymentIngest(withoutRetired(chaseable, spv.ghostTxids))
            scheduleNext()
          } catch (err) {
            console.warn(
              '[dashboard] SPV payment ingest failed',
              errorText(err),
            )
            await chasePaymentIngest(chaseable)
            scheduleNext()
          } finally {
            ingestInFlight = false
            releaseChase(chaseable, true)
          }
        })()
      } catch {
        releaseChase(chaseable, false)
        /* optional accelerator */
      }
    }

    /**
     * After a DM tip/pay notify: SPV-chase the tipped txids first, then a few
     * funding-only address scans if the indexer still lags (~6s). Full Refresh
     * (ordinals + audit) is not needed to credit a payment.
     */
    const chasePaymentIngest = async (paymentTxids: string[]) => {
      if (paymentTxids.length === 0) return
      const { fetchBalanceSats } = await import('../wallet/session')
      let before = 0
      try {
        const w = getActiveWallet()
        if (w) before = await fetchBalanceSats(w.wallet)
      } catch {
        /* ignore */
      }

      const tipIds = [...new Set(paymentTxids.map(paymentHintTxid).filter(Boolean))]
      if (tipIds.length > 0) {
        try {
          const { ingestPaymentsFromTipHints } = await import(
            '../wallet/sendBrc29Payment'
          )
          const spv = await ingestPaymentsFromTipHints(tipIds)
          if (cancelled) return
          if (spv.balanceSats != null) onRefreshBalance(spv.balanceSats)
          if (spv.imported > 0) return
          if (spv.balanceSats != null && spv.balanceSats > before) return
        } catch (err) {
          console.warn(
            '[dashboard] chase SPV ingest failed',
            errorText(err),
          )
        }
      }

      for (let attempt = 0; attempt < 3; attempt++) {
        if (cancelled) return
        if (hasPendingPermissionPrompt() || shouldYieldChainIngestToSpend()) {
          await sleep(750)
          continue
        }
        while (tickInFlight && !cancelled) {
          await sleep(200)
        }
        if (cancelled) return
        tickInFlight = true
        try {
          const sats = await refreshFromChain({
            fundingOnly: true,
            audit: false,
            announceReceive: true,
          })
          if (cancelled) return
          if (sats != null) onRefreshBalance(sats)
          if (sats != null && sats > before) return
        } finally {
          tickInFlight = false
        }
        let after = before
        try {
          const w = getActiveWallet()
          if (w) after = await fetchBalanceSats(w.wallet)
        } catch {
          /* ignore */
        }
        if (after > before) return
        if (attempt < 2) {
          await sleep(1_500)
        }
      }
    }

    const sync = async (opts?: { forceReview?: boolean }) => {
      // Skip overlapping poll ticks — the prior chain sync must finish.
      if (tickInFlight) return
      // Don't fight the permission UI / createAction bridge reply.
      if (hasPendingPermissionPrompt()) return
      // A send is queued or running — leave the FIFO free, but retry soon so
      // Syncing cannot starve after the spend finishes.
      if (shouldYieldChainIngestToSpend()) {
        scheduleNext(750)
        return
      }
      tickInFlight = true
      try {
        // Background polls never audit: reviewSpendableOutputs is report-only and
        // was colliding with nav taps right after unlock. Manual Refresh / online
        // recovery still force the audit.
        const sats = await refreshFromChain({
          audit: opts?.forceReview === true,
          forceReview: opts?.forceReview === true,
        })
        if (cancelled) return
        if (sats != null) onRefreshBalance(sats)
        void pollDeviceMeshOnce()
      } finally {
        tickInFlight = false
      }
    }

    // Phone shells defer the first poll so unlock taps are not fighting BEEF
    // internalization. Desktop starts immediately — yieldToUi already keeps the
    // UI live, and the old idle wait made desktop sync feel slower than mobile.
    let idleHandle: number | null = null
    let deferTimer: number | null = null
    const startFirst = async () => {
      if (cancelled) return
      // BRC-33 is the fast seller/payment path. Do not hold inbox delivery
      // behind a full chain scan; on an account switch that left sale receipts
      // sitting in messagebox while the visible seller balance stayed stale.
      scheduleTipHintPoll(0)
      await whenRecomposeIdle()
      if (cancelled) return
      void sync().finally(() => {
        scheduleNext()
      })
    }
    if (isPhoneShell()) {
      if (typeof requestIdleCallback === 'function') {
        idleHandle = requestIdleCallback(startFirst, { timeout: 2500 }) as unknown as number
      } else {
        deferTimer = window.setTimeout(startFirst, 1200)
      }
    } else {
      deferTimer = window.setTimeout(startFirst, 0)
    }

    // Web timers can be suspended while Android backgrounds the WebView. The
    // native shell emits this on resume so we catch up immediately instead of
    // waiting for the old timeout to become runnable again.
    const onAppActive = () => {
      if (cancelled) return
      // Resume is an automatic catch-up, not an explicit Refresh. A forced
      // spendable audit here made every Android app switch compete with taps,
      // inbox ingest, and token classification on the WebView thread.
      void sync().finally(() => scheduleNext())
      scheduleTipHintPoll(0)
    }
    document.addEventListener('handcash:app-active', onAppActive)

    const onPaymentHint = (ev: Event) => {
      if (cancelled) return
      // Peer tip arrived — leave idle tip cadence immediately.
      emptyTipPolls = 0
      scheduleTipHintPoll(0)
      const detail = (ev as CustomEvent<{
        txids?: string[]
        hints?: Array<{
          txid: string
          messageId?: string
          senderIdentityKey?: string
          satoshis?: number
          brc29?: {
            derivationPrefix: string
            derivationSuffix: string
            outputIndex?: number
          }
          beefUrl?: string
          tx?: number[]
          item?: boolean
          itemName?: string
          itemOrigin?: string
          itemCollectionId?: string
          itemOutputIndex?: number
          items?: import('../wallet/messageStore').ItemTransferMember[]
          provenance?: import('../wallet/oneSatProvenance').ProvenanceV2
        }>
      }>).detail
      const hints = detail?.hints ?? []
      const txids = detail?.txids ?? hints.map((h) => h.txid)
      // A later card for another output of an already-seen batch is new identity
      // evidence, even though its txid is under the ordinary funding backoff.
      for (const hint of hints) {
        if (Number.isInteger(hint.itemOutputIndex)) {
          chasedAt.delete(paymentHintTxid(hint))
        }
      }
      const chaseable = takeChaseable(txids)
      if (chaseable.length === 0) return
      const chaseHints = hints.filter((h) => chaseable.includes(paymentHintTxid(h)))
      void (async () => {
        let stillChasing = chaseable
        try {
          const { ingestPaymentsFromTipHints } = await import(
            '../wallet/sendBrc29Payment'
          )
          const spv = await ingestPaymentsFromTipHints(
            chaseHints.length > 0 ? chaseHints : chaseable,
          )
          if (cancelled) return
          if (spv.balanceSats != null) onRefreshBalance(spv.balanceSats)
          await ackIngestedPaymentHints(chaseHints, spv)
          if (spv.imported > 0) {
            scheduleNext()
            return
          }
          stillChasing = withoutRetired(chaseable, spv.ghostTxids)
        } catch {
          /* fall through */
        }
        await chasePaymentIngest(stillChasing)
        scheduleNext()
      })().finally(() => releaseChase(chaseable, true))
    }
    document.addEventListener('handcash:payment-hint', onPaymentHint)

    const onVisibility = () => {
      if (cancelled || document.visibilityState !== 'visible') return
      // Foreground again — do not sit on a leftover 30s hidden timer.
      void sync().finally(() => scheduleNext())
      scheduleTipHintPoll(0)
    }
    document.addEventListener('visibilitychange', onVisibility)

    return () => {
      cancelled = true
      document.removeEventListener('handcash:app-active', onAppActive)
      document.removeEventListener('handcash:payment-hint', onPaymentHint)
      document.removeEventListener('visibilitychange', onVisibility)
      if (pollTimer != null) window.clearTimeout(pollTimer)
      if (tipHintTimer != null) window.clearTimeout(tipHintTimer)
      if (idleHandle != null && typeof cancelIdleCallback === 'function') {
        cancelIdleCallback(idleHandle)
      }
      if (deferTimer != null) window.clearTimeout(deferTimer)
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [profile.address, profile.identityKey])

  return (
    <section
      className={`dashboard${contentFullscreen ? ' dashboard--chat-fullscreen' : ''}${
        browserPermissionOpen ? ' dashboard--browser-permission' : ''
      }`}
      data-aeon-scope="dashboard"
      data-aeon-state="ready"
    >
      <div className="dashboard-main">
        <div
          className="panel wallet-hero"
          data-aeon-scope="wallet-hero"
          data-aeon-shell={compact ? 'compact' : 'wide'}
        >
          <div className="connected-panel-head wallet-hero-head">
            {(() => {
              const viewedBalance = viewed ? accountViewBalance(viewed) : null
              const viewedSats = viewedBalance ? accountViewSats(viewedBalance) : null
              return (
                <FiatCurrencyMenu
                  amountLabel={
                    viewed
                      ? viewedSats != null
                        ? formatUsdFromSats(viewedSats, usdPerBsv)
                        : '—'
                      : usdLabel
                  }
                  pending={viewed ? viewedBalance?.kind === 'loading' : balancePending}
                />
              )
            })()}
            {(() => {
              const identity = walletIdentityChip(profile, claimedHandle)
              if (!identity) return null
              return (
                <div className="wallet-nav-actions-pill wallet-hero-identity-chrome">
                  <WalletAccountMenu
                    profile={profile}
                    identityLabel={identity.label}
                    identityCopy={identity.copy}
                    onAccountSwitchStarted={onAccountSwitchStarted}
                    onAccountSwitched={onAccountSwitched}
                  />
                </div>
              )
            })()}
          </div>
          <div className="wallet-hero-main">
            {viewed ? (() => {
              const shown = accountViewBalance(viewed)
              const shownSats = accountViewSats(shown)
              return (
                <div className="wallet-balance-block" data-aeon-part="view-only" data-aeon-state={shown.kind}>
                  <div className="wallet-balance-slot">
                    <span className="wallet-balance" data-aeon-part="balance" data-aeon-state="view-only">
                      <span className="balance balance-primary balance-coin">
                        {shownSats != null ? formatBsvSignificant(shownSats) : '—'}
                      </span>
                    </span>
                  </div>
                  <p className="wallet-view-note" role="status">
                    {takingViewed
                      ? `Moving ${viewed.name} here…`
                      : shown.kind === 'loading'
                        ? `Loading ${viewed.name}… (held on another device)`
                        : `${viewed.name} is held on another device · ${
                            shown.kind === 'remote' && shown.readAt > 0
                              ? `remote snapshot as of ${new Date(shown.readAt).toLocaleString()}`
                              : shown.kind === 'cached' && shown.readAt > 0
                                ? `balance as of ${new Date(shown.readAt).toLocaleString()}`
                                : shownSats != null
                                  ? 'last known balance'
                                  : 'balance unavailable'
                          }. Sending from it moves it here.`}
                  </p>
                </div>
              )
            })() : (
            <div className="wallet-balance-block">
              <div className="wallet-balance-slot" ref={balanceSlotRef}>
                <button
                  ref={balanceBtnRef}
                  type="button"
                  className="wallet-balance"
                  data-aeon-part="balance"
                  data-aeon-state={balancePending ? 'pending' : currency}
                  aria-busy={balancePending || undefined}
                  title={
                    currency === 'usd'
                      ? 'Show in coins'
                      : `Show in ${fiatOption.name}`
                  }
                  disabled={balancePending}
                  onClick={() => {
                    playWalletSound('soft')
                    toggleDisplayCurrency()
                  }}
                >
                  {balancePending ? (
                    <span className="balance balance-primary">—</span>
                  ) : (
                    <>
                      <span
                        className={`balance balance-primary balance-${currency === 'usd' ? 'fiat' : 'coin'}`}
                        data-chain={focus.coin}
                      >
                        {currency === 'usd' ? (
                          <>
                            <span className="balance-unit-mark" aria-hidden>
                              <CoinGlyphIcon coin={focus.coin} />
                            </span>
                            {focusUsdLabel}
                          </>
                        ) : (
                          <>
                            <span className="balance-unit-mark" aria-hidden>
                              <CoinGlyphIcon coin={focus.coin} />
                            </span>
                            {focus.text}
                            <HiddenUnit unit={focus.unit} />
                          </>
                        )}
                      </span>
                      <span className="sr-only">
                        {currency === 'usd'
                          ? '. Show in coins'
                          : `. Show in ${fiatOption.name}`}
                      </span>
                    </>
                  )}
                </button>
              </div>
            </div>
            )}

            <div className="actions wallet-actions">
              <Button.Root variant="ghost"
                className="btn btn-ghost btn-icon"
                aria-pressed={activeFlow === 'send'}
                disabled={takingViewed}
                onClick={() => {
                  playWalletSound('soft')
                  void spendFrom(openSendFlow)
                }}
              >
                <SendIcon size={20} />
                <span className="wallet-action-label">SEND</span>
              </Button.Root>
              {shownChains.length > 0 ? (
                <Button.Root variant="ghost"
                  className="btn btn-ghost btn-icon wallet-action--swap"
                  aria-pressed={activeFlow === 'swap'}
                  disabled={takingViewed}
                  onClick={() => {
                    playWalletSound('soft')
                    void spendFrom(openSwapFlow)
                  }}
                >
                  <SwapIcon size={20} />
                  <span className="wallet-action-label">SWAP</span>
                </Button.Root>
              ) : null}
              <Button.Root variant="ghost"
                className="btn btn-ghost btn-icon"
                aria-pressed={activeFlow === 'receive'}
                // Receive shows the open account's address; a viewed account has none open here.
                disabled={viewed != null}
                title={viewed ? 'Receive is available on the device that holds this wallet' : undefined}
                onClick={() => {
                  playWalletSound('soft')
                  openReceiveFlow()
                }}
              >
                <ReceiveIcon size={20} />
                <span className="wallet-action-label">RECEIVE</span>
              </Button.Root>
            </div>
          </div>
        </div>

        <RenderProbe id="nav">
          <WalletNav
            profile={profile}
            apps={connectedApps}
            onSent={onSent}
            onFail={onFail}
            onRevoke={onRevoke}
          />
        </RenderProbe>
      </div>

      <RenderProbe id="side">
        <DashboardSideColumn
          profile={profile}
          heldBsvSats={
            viewed
              ? accountViewSats(accountViewBalance(viewed))
              : balancePending
                ? null
                : balanceSats
          }
        />
      </RenderProbe>
    </section>
  )
}
