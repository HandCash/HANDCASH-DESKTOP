/**
 * Pure helpers for macOS Developer ID code signing, Keychain stability
 * (stable Designated Requirement without cdhash), and notarization.
 */

export const BUNDLE_ID = 'io.handcash.brc100'
export const WEBVIEW_BUNDLE_ID = 'io.handcash.brc100.webview'

const NOTARIZATION_KEYS = ['APPLE_ID', 'APPLE_APP_SPECIFIC_PASSWORD', 'APPLE_TEAM_ID']

function trimmed(env, key) {
  const v = env?.[key]
  return typeof v === 'string' ? v.trim() : ''
}

/**
 * Resolve how HandCash.app should be signed from environment variables.
 *
 * Modes:
 * - `p12`: CI or scripted build importing `CSC_LINK` + `CSC_KEY_PASSWORD` into an isolated temporary keychain.
 * - `keychain-identity`: local Mac build using an existing identity (`CSC_NAME` or `APPLE_IDENTITY`) in the user's Keychain.
 * - `ad-hoc`: unsigned/ad-hoc build (`HANDCASH_ALLOW_UNSIGNED=1` or no signing credentials set).
 */
export function resolveSigningConfig(env = process.env) {
  if (trimmed(env, 'HANDCASH_ALLOW_UNSIGNED') === '1') {
    return {
      mode: 'ad-hoc',
      identityOverride: null,
      cscLink: null,
      cscKeyPassword: null,
      appleId: null,
      applePassword: null,
      teamId: null,
      notarize: false,
    }
  }

  const cscLink = trimmed(env, 'CSC_LINK')
  const cscKeyPassword = trimmed(env, 'CSC_KEY_PASSWORD')
  const identityOverride = trimmed(env, 'CSC_NAME') || trimmed(env, 'APPLE_IDENTITY')
  const appleId = trimmed(env, 'APPLE_ID')
  const applePassword = trimmed(env, 'APPLE_APP_SPECIFIC_PASSWORD')
  const teamId = trimmed(env, 'APPLE_TEAM_ID')

  const notarizationPresent = NOTARIZATION_KEYS.filter((k) => Boolean(trimmed(env, k)))
  const hasAnyNotarization = notarizationPresent.length > 0
  const hasAllNotarization = notarizationPresent.length === NOTARIZATION_KEYS.length

  if (Boolean(cscLink) !== Boolean(cscKeyPassword)) {
    const missing = cscLink ? 'CSC_KEY_PASSWORD' : 'CSC_LINK'
    throw new Error(`Incomplete .p12 signing configuration: missing ${missing}`)
  }

  if (hasAnyNotarization && !hasAllNotarization) {
    const missing = NOTARIZATION_KEYS.filter((k) => !trimmed(env, k))
    throw new Error(`Incomplete Apple notarization configuration: missing ${missing.join(', ')}`)
  }

  if (cscLink && cscKeyPassword) {
    return {
      mode: 'p12',
      identityOverride: identityOverride || null,
      cscLink,
      cscKeyPassword,
      appleId: hasAllNotarization ? appleId : null,
      applePassword: hasAllNotarization ? applePassword : null,
      teamId: teamId || null,
      notarize: hasAllNotarization,
    }
  }

  if (identityOverride) {
    return {
      mode: 'keychain-identity',
      identityOverride,
      cscLink: null,
      cscKeyPassword: null,
      appleId: hasAllNotarization ? appleId : null,
      applePassword: hasAllNotarization ? applePassword : null,
      teamId: teamId || null,
      notarize: hasAllNotarization,
    }
  }

  if (hasAnyNotarization) {
    throw new Error(
      'Apple notarization secrets are set without a signing certificate (set CSC_LINK + CSC_KEY_PASSWORD, or CSC_NAME / APPLE_IDENTITY)',
    )
  }

  return {
    mode: 'ad-hoc',
    identityOverride: null,
    cscLink: null,
    cscKeyPassword: null,
    appleId: null,
    applePassword: null,
    teamId: null,
    notarize: false,
  }
}

/**
 * Parse `security find-identity -v -p codesigning` output.
 */
export function parseSigningIdentities(output) {
  const identities = []
  for (const line of String(output || '').split(/\r?\n/)) {
    const match = line.match(/^\s*\d+\)\s+([0-9A-Fa-f]{40})\s+"([^"]+)"/)
    if (!match) continue
    const sha1 = match[1].toUpperCase()
    const name = match[2]
    const teamMatch = name.match(/\(([A-Z0-9]{10})\)\s*$/)
    identities.push({
      sha1,
      name,
      isDeveloperId: name.startsWith('Developer ID Application:'),
      teamId: teamMatch ? teamMatch[1] : null,
    })
  }
  return identities
}

/**
 * Select a single unambiguous code-signing identity from the keychain.
 */
export function selectSigningIdentity(identities, { identityOverride = null, teamId = null } = {}) {
  if (!Array.isArray(identities) || identities.length === 0) {
    throw new Error('No valid code-signing identities found in keychain')
  }

  if (identityOverride) {
    const needle = identityOverride.trim()
    const upper = needle.toUpperCase()
    const exact = identities.filter(
      (id) => id.sha1 === upper || id.name === needle || id.name.includes(needle),
    )
    if (exact.length === 1) return exact[0]
    if (exact.length > 1) {
      throw new Error(`Ambiguous signing identity '${needle}': matched ${exact.map((i) => i.name).join(', ')}`)
    }
    throw new Error(`Signing identity '${needle}' not found in keychain`)
  }

  let candidates = identities.filter((id) => id.isDeveloperId)
  if (teamId) {
    const wantedTeam = teamId.trim().toUpperCase()
    candidates = candidates.filter((id) => id.teamId === wantedTeam)
  }

  if (candidates.length === 1) return candidates[0]
  if (candidates.length === 0) {
    const detail = teamId ? ` for team ${teamId}` : ''
    throw new Error(`No Developer ID Application certificate found in keychain${detail}`)
  }
  throw new Error(
    `Multiple Developer ID Application certificates found (${candidates.map((c) => c.name).join(', ')}); set CSC_NAME or APPLE_IDENTITY`,
  )
}

/**
 * Build `codesign` arguments for inside-out signing (never uses deprecated `--deep`).
 */
export function buildCodesignArgs({
  targetPath,
  identity,
  entitlements = null,
  identifier = null,
  keychainPath = null,
  hardenedRuntime = true,
  timestamp = true,
}) {
  if (!targetPath) throw new Error('targetPath is required')
  if (!identity) throw new Error('identity is required')

  const isAdHoc = identity === '-'
  const args = ['--force']
  if (!isAdHoc && hardenedRuntime) {
    args.push('--options', 'runtime')
  }
  if (!isAdHoc && timestamp) {
    args.push('--timestamp')
  }
  args.push('--sign', identity)
  if (!isAdHoc && keychainPath) {
    args.push('--keychain', keychainPath)
  }
  if (identifier) {
    args.push('--identifier', identifier)
  }
  if (entitlements) {
    args.push('--entitlements', entitlements)
  }
  args.push(targetPath)
  return args
}

/**
 * Validate `codesign -dr - <app>` output for signed builds.
 * A `cdhash`-based Designated Requirement causes macOS Keychain to re-prompt
 * for the user's password after every single app update.
 */
export function validateDesignatedRequirement(drOutput, { bundleId = BUNDLE_ID, teamId = null } = {}) {
  const text = String(drOutput || '')
  if (/\bcdhash\b/i.test(text)) {
    throw new Error(
      'Designated Requirement is pinned to cdhash; macOS Keychain will re-prompt on every update. Sign with a stable Developer ID Application certificate.',
    )
  }
  if (!text.includes(`identifier "${bundleId}"`)) {
    throw new Error(`Designated Requirement missing bundle identifier "${bundleId}"` )
  }
  if (teamId) {
    const wantedTeam = teamId.trim().toUpperCase()
    const ouMatch = text.match(/subject\.OU\]?\s*=\s*"?([A-Za-z0-9]+)"?/)
    if (!ouMatch || ouMatch[1].toUpperCase() !== wantedTeam) {
      throw new Error(`Designated Requirement missing Team ID ${wantedTeam} (subject.OU)`)
    }
  }
  return true
}

/**
 * Validate `build/entitlements.mac.plist` for Developer ID distribution.
 * `keychain-access-groups` requires an embedded provisioning profile on macOS;
 * including it in a Developer ID build without one causes AMFI SIGKILL on launch.
 */
export function validateEntitlementsPlist(plistXml) {
  const text = String(plistXml || '')
  if (text.includes('keychain-access-groups')) {
    throw new Error(
      'entitlements.mac.plist must not declare keychain-access-groups without an embedded provisioning profile (causes AMFI SIGKILL on Developer ID builds)',
    )
  }
  for (const required of ['com.apple.security.device.camera', 'com.apple.security.device.audio-input']) {
    if (!text.includes(required)) {
      throw new Error(`entitlements.mac.plist missing required entitlement: ${required}`)
    }
  }
  return true
}
