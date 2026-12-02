/**
 * Beta mobile updates — poll GitHub releases and prompt sideload APK install.
 * Mirrors Desktop update.mode (default | manual | none) via the shared UI core.
 */

import { nativeOpenSystemBrowser } from './systemBrowserNative'
import {
  selectMobileRelease,
  semverGreaterThan,
  type GitHubRelease,
  type PendingRelease,
} from './mobileUpdateRelease'

export type { GitHubRelease, PendingRelease }
export { semverGreaterThan, selectMobileRelease }

export type UpdateMode = 'default' | 'manual' | 'none'

export type UpdatePhase =
  | 'idle'
  | 'checking'
  | 'available'
  | 'not-available'
  | 'downloading'
  | 'ready'
  | 'error'

export type UpdateStatus = {
  phase: UpdatePhase
  mode: UpdateMode
  currentVersion: string
  availableVersion: string | null
  percent: number | null
  error: string | null
  hint?: string | null
  canInstall: boolean
}

const MODE_KEY = 'handcash.update.mode'
const GITHUB_RELEASES =
  'https://api.github.com/repos/HandCash/HANDCASH-MOBILE/releases?per_page=20'
const AUTO_CHECK_MS = 4 * 60 * 60 * 1000
const CHECK_TIMEOUT_MS = 25_000
const APK_HINT =
  'APK download opened — install the file when it finishes, then reopen HandCash.'

const VERSION =
  typeof __APP_VERSION__ === 'string' ? __APP_VERSION__ : '0.0.0'

const listeners = new Set<(status: UpdateStatus) => void>()
let status: UpdateStatus = {
  phase: 'idle',
  mode: readMode(),
  currentVersion: VERSION,
  availableVersion: null,
  percent: null,
  error: null,
  canInstall: false,
}
let pendingRelease: PendingRelease | null = null
let openedDownloadVersion: string | null = null
let checkTimer: number | null = null
let checkInFlight: Promise<UpdateStatus> | null = null
let started = false

function readMode(): UpdateMode {
  try {
    const raw = localStorage.getItem(MODE_KEY)
    if (raw === 'default' || raw === 'manual' || raw === 'none') return raw
  } catch {
    // ignore
  }
  return 'default'
}

function writeMode(mode: UpdateMode): void {
  try {
    localStorage.setItem(MODE_KEY, mode)
  } catch {
    // ignore
  }
}

async function withTimeout<T>(
  promise: Promise<T>,
  ms: number,
  label: string,
): Promise<T> {
  let timer = 0
  const timeout = new Promise<never>((_, reject) => {
    timer = window.setTimeout(() => reject(new Error(`${label} timed out`)), ms)
  })
  try {
    return await Promise.race([promise, timeout])
  } finally {
    window.clearTimeout(timer)
  }
}

async function discoverRelease(): Promise<PendingRelease | null> {
  const response = await fetch(GITHUB_RELEASES, {
    headers: {
      Accept: 'application/vnd.github+json',
      'User-Agent': `HandCash-Mobile/${status.currentVersion}`,
      'X-GitHub-Api-Version': '2022-11-28',
    },
    cache: 'no-store',
  })
  if (!response.ok) {
    throw new Error(`GitHub release check failed (${response.status})`)
  }
  const releases = (await response.json()) as GitHubRelease[]
  return selectMobileRelease(releases, status.currentVersion)
}

function pushStatus(): void {
  for (const listener of listeners) listener({ ...status })
  if (status.phase === 'available' && status.availableVersion) {
    document.dispatchEvent(
      new CustomEvent('handcash:update-available', {
        detail: {
          version: status.availableVersion,
          apkUrl: pendingRelease?.apkUrl ?? null,
          releaseUrl: pendingRelease?.releaseUrl ?? null,
        },
      }),
    )
  }
}

function setStatus(patch: Partial<UpdateStatus>): void {
  status = { ...status, ...patch }
  pushStatus()
}

export function getMobileUpdateStatus(): UpdateStatus {
  return { ...status }
}

export function onMobileUpdateStatus(handler: (next: UpdateStatus) => void): () => void {
  listeners.add(handler)
  handler({ ...status })
  return () => {
    listeners.delete(handler)
  }
}

export async function setMobileUpdateMode(mode: UpdateMode): Promise<UpdateStatus> {
  writeMode(mode)
  setStatus({ mode })
  scheduleAutomaticChecks()
  return { ...status }
}

/**
 * The APK goes to the OS download manager, never to the in-app browser: an app
 * tab is for app pages, and the release page must not become one.
 */
async function openApkDownload(release: PendingRelease): Promise<void> {
  const opened = await nativeOpenSystemBrowser(release.apkUrl)
  if (!opened.ok) {
    throw new Error(opened.error || 'Could not open APK download')
  }
}

export async function checkMobileUpdates(opts?: {
  reason?: 'auto' | 'manual'
}): Promise<UpdateStatus> {
  const reason = opts?.reason ?? 'manual'
  const mode = readMode()
  status.mode = mode

  if (reason === 'auto' && mode !== 'default') return { ...status }
  if (mode === 'none' && reason === 'manual') {
    setStatus({
      phase: 'error',
      error: 'Updates are disabled (mode: none).',
      canInstall: false,
      availableVersion: null,
      percent: null,
    })
    return { ...status }
  }

  if (checkInFlight) return checkInFlight

  checkInFlight = (async () => {
    try {
      setStatus({
        phase: 'checking',
        error: null,
        currentVersion: VERSION,
      })
      pendingRelease = await withTimeout(
        discoverRelease(),
        CHECK_TIMEOUT_MS,
        'Update check',
      )
      if (!pendingRelease) {
        setStatus({
          phase: 'not-available',
          availableVersion: null,
          percent: null,
          canInstall: false,
          error: null,
        })
        return { ...status }
      }

      if (openedDownloadVersion !== pendingRelease.version) {
        openedDownloadVersion = null
      }
      setStatus({
        phase: 'available',
        availableVersion: pendingRelease.version,
        percent: null,
        error: null,
        hint: null,
        canInstall: true,
      })
      return { ...status }
    } catch (err) {
      // Auto checks run in the background — do not flash an error toast.
      if (reason === 'auto') {
        setStatus({
          phase: 'idle',
          availableVersion: null,
          percent: null,
          canInstall: false,
          error: null,
        })
      } else {
        setStatus({
          phase: 'error',
          availableVersion: null,
          percent: null,
          canInstall: false,
          error: err instanceof Error ? err.message : String(err),
        })
      }
      return { ...status }
    } finally {
      checkInFlight = null
    }
  })()

  return checkInFlight
}

export async function downloadMobileUpdate(): Promise<UpdateStatus> {
  const release = pendingRelease
  if (!release) {
    setStatus({
      phase: 'error',
      error: 'No update version to download yet. Check for updates first.',
      canInstall: false,
      percent: null,
    })
    return { ...status }
  }
  try {
    setStatus({ phase: 'downloading', percent: null, error: null, hint: null, canInstall: true })
    await openApkDownload(release)
    openedDownloadVersion = release.version
    setStatus({
      phase: 'available',
      availableVersion: release.version,
      percent: null,
      error: null,
      hint: APK_HINT,
      canInstall: true,
    })
  } catch (err) {
    setStatus({
      phase: 'error',
      availableVersion: release.version,
      percent: null,
      canInstall: true,
      error: err instanceof Error ? err.message : String(err),
    })
  }
  return { ...status }
}

export async function installMobileUpdate(): Promise<void> {
  if (!pendingRelease) return
  if (openedDownloadVersion === pendingRelease.version) return
  await downloadMobileUpdate()
}

function scheduleAutomaticChecks(): void {
  if (checkTimer != null) {
    window.clearInterval(checkTimer)
    checkTimer = null
  }
  if (readMode() !== 'default') return
  checkTimer = window.setInterval(() => {
    void checkMobileUpdates({ reason: 'auto' })
  }, AUTO_CHECK_MS)
}

/** Start periodic checks and run one background poll when mode is default. */
export function startMobileUpdateChecks(): void {
  if (started) return
  started = true
  status.currentVersion = VERSION
  status.mode = readMode()
  pushStatus()
  scheduleAutomaticChecks()
  if (readMode() === 'default') {
    window.setTimeout(() => {
      void checkMobileUpdates({ reason: 'auto' })
    }, 4_000)
  }
}
