#!/usr/bin/env node
/**
 * Package HandCash Desktop as a pure-Rust macOS .app (zero Electron, zero Node, zero JS renderer).
 * Layout: HandCash.app/Contents/{MacOS/{HandCash, handcash-webview}, Resources/{AppIcon.icns, sbom.cdx.json, THIRD_PARTY_NOTICES.txt}}
 *
 * Signing modes:
 * - Developer ID via CSC_LINK + CSC_KEY_PASSWORD (CI): imports .p12 into an isolated temporary
 *   keychain, signs inside-out with hardened runtime + timestamp, verifies a stable Designated
 *   Requirement (no cdhash, so macOS Keychain does not re-prompt on updates), and notarizes/staples
 *   when APPLE_ID + APPLE_APP_SPECIFIC_PASSWORD + APPLE_TEAM_ID are set.
 * - Developer ID / Apple Development via CSC_NAME or APPLE_IDENTITY (local Mac): uses the named
 *   identity already in the user's Keychain.
 * - Ad-hoc (HANDCASH_ALLOW_UNSIGNED=1 or no signing env): ad-hoc signs for local dev only.
 */
import { spawnSync } from 'node:child_process'
import crypto from 'node:crypto'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import {
  BUNDLE_ID,
  WEBVIEW_BUNDLE_ID,
  buildCodesignArgs,
  parseSigningIdentities,
  resolveSigningConfig,
  selectSigningIdentity,
  validateDesignatedRequirement,
  validateEntitlementsPlist,
} from './mac-signing.mjs'

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
const crate = path.join(root, 'native-desktop')
const version = fs.readFileSync(path.join(root, 'VERSION'), 'utf8').trim()
const arch = process.arch === 'arm64' ? 'arm64' : 'x64'
const outDir = path.join(root, 'release', arch === 'arm64' ? 'mac-arm64' : 'mac')
const appPath = path.join(outDir, 'HandCash.app')
const contents = path.join(appPath, 'Contents')
const macos = path.join(contents, 'MacOS')
const resources = path.join(contents, 'Resources')

function run(cmd, args, opts = {}) {
  const r = spawnSync(cmd, args, {
    cwd: opts.cwd ?? root,
    stdio: opts.capture ? ['ignore', 'pipe', 'pipe'] : 'inherit',
    encoding: opts.capture ? 'utf8' : undefined,
    env: opts.env ?? process.env,
    shell: false,
  })
  if (r.status !== 0) {
    const detail = opts.capture ? `\n${r.stderr || r.stdout || ''}` : ''
    throw new Error(`${cmd} ${args.join(' ')} exited ${r.status}${detail}`)
  }
  return opts.capture ? `${r.stdout || ''}${r.stderr || ''}` : ''
}

function rimraf(p) {
  fs.rmSync(p, { recursive: true, force: true })
}

function copyFile(src, dest) {
  fs.mkdirSync(path.dirname(dest), { recursive: true })
  fs.copyFileSync(src, dest)
}

function writeInfoPlist() {
  const plist = `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key><string>en</string>
  <key>CFBundleExecutable</key><string>HandCash</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundleIdentifier</key><string>${BUNDLE_ID}</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleName</key><string>HandCash</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${version}</string>
  <key>CFBundleVersion</key><string>${version}</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSCameraUsageDescription</key>
  <string>HandCash uses the camera to scan payment and sign-in QR codes, and for video calls with your friends.</string>
  <key>NSMicrophoneUsageDescription</key>
  <string>HandCash uses the microphone for calls with your friends.</string>
  <key>NSAppTransportSecurity</key>
  <dict><key>NSAllowsLocalNetworking</key><true/></dict>
</dict>
</plist>
`
  fs.writeFileSync(path.join(contents, 'Info.plist'), plist)
}

function decodeP12ToFile(cscLink, destPath) {
  if (cscLink.startsWith('file://')) {
    fs.copyFileSync(fileURLToPath(cscLink), destPath)
    return
  }
  if (fs.existsSync(cscLink)) {
    fs.copyFileSync(cscLink, destPath)
    return
  }
  const cleaned = cscLink.replace(/^data:[^;]+;base64,/, '').replace(/\s+/g, '')
  fs.writeFileSync(destPath, Buffer.from(cleaned, 'base64'), { mode: 0o600 })
}

function listUserKeychains() {
  const out = run('security', ['list-keychains', '-d', 'user'], { capture: true })
  return out
    .split(/\r?\n/)
    .map((line) => line.trim().replace(/^"|"$/g, ''))
    .filter(Boolean)
}

function withTempSigningKeychain(signing, fn) {
  const tempDir = fs.mkdtempSync(path.join(os.tmpdir(), 'hc-codesign-'))
  const keychainPath = path.join(tempDir, 'signing.keychain-db')
  const p12Path = path.join(tempDir, 'cert.p12')
  const keychainPassword = crypto.randomBytes(24).toString('hex')
  const priorKeychains = listUserKeychains()

  try {
    decodeP12ToFile(signing.cscLink, p12Path)
    run('security', ['create-keychain', '-p', keychainPassword, keychainPath])
    run('security', ['set-keychain-settings', '-lut', '21600', keychainPath])
    run('security', ['unlock-keychain', '-p', keychainPassword, keychainPath])
    run('security', ['import', p12Path, '-k', keychainPath, '-P', signing.cscKeyPassword, '-T', '/usr/bin/codesign', '-T', '/usr/bin/security'])
    run('security', [
      'set-key-partition-list',
      '-S',
      'apple-tool:,apple:,codesign:',
      '-s',
      '-k',
      keychainPassword,
      keychainPath,
    ])
    run('security', ['list-keychains', '-d', 'user', '-s', keychainPath, ...priorKeychains])

    const identitiesOut = run('security', ['find-identity', '-v', '-p', 'codesigning', keychainPath], {
      capture: true,
    })
    const identities = parseSigningIdentities(identitiesOut)
    const chosen = selectSigningIdentity(identities, {
      identityOverride: signing.identityOverride,
      teamId: signing.teamId,
    })
    console.log(`==> using Developer ID identity: ${chosen.name} (${chosen.sha1})`)
    return fn({ identity: chosen.sha1, keychainPath, teamId: signing.teamId || chosen.teamId })
  } finally {
    try {
      if (priorKeychains.length > 0) {
        spawnSync('security', ['list-keychains', '-d', 'user', '-s', ...priorKeychains], { stdio: 'ignore' })
      }
    } catch {}
    try {
      spawnSync('security', ['delete-keychain', keychainPath], { stdio: 'ignore' })
    } catch {}
    rimraf(tempDir)
  }
}

function signAppInsideOut({ identity, keychainPath, entitlements, hardenedRuntime, timestamp }) {
  const webviewBin = path.join(macos, 'handcash-webview')
  if (fs.existsSync(webviewBin)) {
    run(
      'codesign',
      buildCodesignArgs({
        targetPath: webviewBin,
        identity,
        entitlements,
        identifier: WEBVIEW_BUNDLE_ID,
        keychainPath,
        hardenedRuntime,
        timestamp,
      }),
    )
  }

  run(
    'codesign',
    buildCodesignArgs({
      targetPath: appPath,
      identity,
      entitlements,
      identifier: BUNDLE_ID,
      keychainPath,
      hardenedRuntime,
      timestamp,
    }),
  )
}

function notarizeArtifact(artifactPath, signing) {
  console.log(`==> notarizing ${path.basename(artifactPath)}`)
  run('xcrun', [
    'notarytool',
    'submit',
    artifactPath,
    '--apple-id',
    signing.appleId,
    '--password',
    signing.applePassword,
    '--team-id',
    signing.teamId,
    '--wait',
  ])
}

const useDesktopWebview =
  process.argv.includes('--desktop') || process.env.HANDCASH_USE_DESKTOP === '1'
const feature = useDesktopWebview ? 'desktop' : 'aeon'
const binName = useDesktopWebview ? 'handcash-desktop' : 'handcash-aeon'
const cargoTargetDir = path.join(crate, 'target')
const cargoProfile = (process.env.HANDCASH_CARGO_PROFILE || '').trim() || 'release'
if (!/^[a-zA-Z0-9_-]+$/.test(cargoProfile)) {
  throw new Error(`invalid HANDCASH_CARGO_PROFILE: ${cargoProfile}`)
}
const cargoProfileArgs = cargoProfile === 'release' ? ['--release'] : ['--profile', cargoProfile]

const entitlements = path.join(root, 'build/entitlements.mac.plist')
validateEntitlementsPlist(fs.readFileSync(entitlements, 'utf8'))
const signing = resolveSigningConfig(process.env)

console.log(`==> pure-Rust Mac package v${version} (${arch}, ${binName}, signing=${signing.mode})`)
run('cargo', ['build', ...cargoProfileArgs, '-p', 'handcash-app', '--no-default-features', '--features', feature, '--bin', binName], {
  cwd: crate,
  env: { ...process.env, CARGO_TARGET_DIR: cargoTargetDir, HANDCASH_APP_VERSION: version },
})
run('cargo', ['build', ...cargoProfileArgs, '-p', 'handcash-webview', '--bin', 'handcash-webview'], {
  cwd: crate,
  env: { ...process.env, CARGO_TARGET_DIR: cargoTargetDir, HANDCASH_APP_VERSION: version },
})

const binSrc = path.join(cargoTargetDir, cargoProfile, binName)
if (!fs.existsSync(binSrc)) {
  throw new Error(`missing ${binSrc} after cargo build`)
}

rimraf(appPath)
fs.mkdirSync(macos, { recursive: true })
fs.mkdirSync(resources, { recursive: true })

copyFile(binSrc, path.join(macos, 'HandCash'))
fs.chmodSync(path.join(macos, 'HandCash'), 0o755)

const webviewSrc = path.join(cargoTargetDir, cargoProfile, 'handcash-webview')
if (fs.existsSync(webviewSrc)) {
  copyFile(webviewSrc, path.join(macos, 'handcash-webview'))
  fs.chmodSync(path.join(macos, 'handcash-webview'), 0o755)
}

const icns = path.join(root, 'build/icon.icns')
if (fs.existsSync(icns)) copyFile(icns, path.join(resources, 'AppIcon.icns'))

writeInfoPlist()

console.log('==> generate built-artifact SBOM & third-party notices')
run(process.execPath, [path.join(root, 'scripts/generate-sbom-notices.mjs'), '--out', resources])

const zipName = `HandCash-${version}-${arch}-mac.zip`
const dmgName = `HandCash-${version}-${arch}-mac.dmg`
const releaseRoot = path.join(root, 'release')
fs.mkdirSync(releaseRoot, { recursive: true })
const zipPath = path.join(releaseRoot, zipName)
const dmgPath = path.join(releaseRoot, dmgName)

function packageDistributables({ identity, keychainPath, teamId, signed }) {
  signAppInsideOut({
    identity,
    keychainPath,
    entitlements,
    hardenedRuntime: signed,
    timestamp: signed,
  })

  run('codesign', ['--verify', '--deep', '--strict', appPath])

  if (signed) {
    const drOut = run('codesign', ['-dr', '-', appPath], { capture: true })
    validateDesignatedRequirement(drOut, { bundleId: BUNDLE_ID, teamId })
  }

  if (signed && signing.notarize) {
    const tmpNotaryZip = path.join(os.tmpdir(), `hc-notary-${process.pid}-${Date.now()}.zip`)
    try {
      run('ditto', ['-c', '-k', '--sequesterRsrc', '--keepParent', appPath, tmpNotaryZip])
      notarizeArtifact(tmpNotaryZip, signing)
      console.log('==> stapling HandCash.app')
      run('xcrun', ['stapler', 'staple', appPath])
    } finally {
      rimraf(tmpNotaryZip)
    }
  }

  rimraf(zipPath)
  run('ditto', ['-c', '-k', '--sequesterRsrc', '--keepParent', appPath, zipPath])

  rimraf(dmgPath)
  run('hdiutil', [
    'create',
    '-volname',
    'HandCash',
    '-srcfolder',
    appPath,
    '-ov',
    '-format',
    'UDZO',
    dmgPath,
  ])

  if (signed) {
    console.log('==> signing DMG')
    run(
      'codesign',
      buildCodesignArgs({
        targetPath: dmgPath,
        identity,
        keychainPath,
        hardenedRuntime: false,
        timestamp: true,
      }),
    )
    if (signing.notarize) {
      notarizeArtifact(dmgPath, signing)
      console.log('==> stapling DMG')
      run('xcrun', ['stapler', 'staple', dmgPath])
    }
  }
}

if (signing.mode === 'p12') {
  console.log('==> codesign (Developer ID from CSC_LINK)')
  withTempSigningKeychain(signing, ({ identity, keychainPath, teamId }) => {
    packageDistributables({ identity, keychainPath, teamId, signed: true })
  })
} else if (signing.mode === 'keychain-identity') {
  console.log(`==> codesign (keychain identity: ${signing.identityOverride})`)
  const identitiesOut = run('security', ['find-identity', '-v', '-p', 'codesigning'], {
    capture: true,
  })
  const chosen = selectSigningIdentity(parseSigningIdentities(identitiesOut), {
    identityOverride: signing.identityOverride,
    teamId: signing.teamId,
  })
  packageDistributables({
    identity: chosen.sha1,
    keychainPath: null,
    teamId: signing.teamId || chosen.teamId,
    signed: true,
  })
} else {
  console.warn(
    '==> ad-hoc codesign (NOTE: ad-hoc signatures bind macOS Keychain ACLs to per-build cdhash, causing Keychain password prompts on every update. Set APPLE_IDENTITY locally or configure the 5 Apple signing secrets in CI.)',
  )
  packageDistributables({ identity: '-', keychainPath: null, teamId: null, signed: false })
}

const releaseDate = new Date().toISOString()
fs.writeFileSync(
  path.join(releaseRoot, 'latest-mac.yml'),
  [
    `version: ${version}`,
    `files:`,
    `  - url: ${dmgName}`,
    `    size: ${fs.statSync(dmgPath).size}`,
    `path: ${dmgName}`,
    `releaseDate: '${releaseDate}'`,
  ].join('\n') + '\n',
)

console.log(`==> ${appPath}`)
console.log(`==> ${zipPath}`)
console.log(`==> ${dmgPath}`)
