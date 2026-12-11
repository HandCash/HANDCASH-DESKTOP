#!/usr/bin/env node
/**
 * Package HandCash Desktop as a pure-Rust macOS .app (zero Electron, zero Node, zero JS renderer).
 * Layout: HandCash.app/Contents/{MacOS/{HandCash, handcash-webview}, Resources/{AppIcon.icns, sbom.cdx.json, THIRD_PARTY_NOTICES.txt}}
 */
import { spawnSync } from 'node:child_process'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
const crate = path.join(root, 'native-desktop')
const pkg = JSON.parse(fs.readFileSync(path.join(root, 'package.json'), 'utf8'))
const version = pkg.version
const arch = process.arch === 'arm64' ? 'arm64' : 'x64'
const outDir = path.join(root, 'release', arch === 'arm64' ? 'mac-arm64' : 'mac')
const appPath = path.join(outDir, 'HandCash.app')
const contents = path.join(appPath, 'Contents')
const macos = path.join(contents, 'MacOS')
const resources = path.join(contents, 'Resources')

function run(cmd, args, opts = {}) {
  const r = spawnSync(cmd, args, {
    cwd: opts.cwd ?? root,
    stdio: 'inherit',
    env: opts.env ?? process.env,
    shell: false,
  })
  if (r.status !== 0) throw new Error(`${cmd} ${args.join(' ')} exited ${r.status}`)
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
  <key>CFBundleIdentifier</key><string>io.handcash.brc100</string>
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

console.log(`==> pure-Rust Mac package v${version} (${arch}, ${binName})`)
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

const entitlements = path.join(root, 'build/entitlements.mac.plist')
if (process.env.HANDCASH_ALLOW_UNSIGNED === '1' || !process.env.CSC_LINK) {
  console.log('==> ad-hoc codesign')
  run('codesign', [
    '--force',
    '--deep',
    '--sign',
    '-',
    '--entitlements',
    entitlements,
    appPath,
  ])
} else {
  console.log('==> codesign (identity from env)')
  const identity = process.env.CSC_NAME || process.env.APPLE_IDENTITY
  if (!identity) throw new Error('set CSC_NAME / APPLE_IDENTITY for signed builds')
  run('codesign', [
    '--force',
    '--deep',
    '--options',
    'runtime',
    '--sign',
    identity,
    '--entitlements',
    entitlements,
    appPath,
  ])
}

const zipName = `HandCash-${version}-${arch}-mac.zip`
const dmgName = `HandCash-${version}-${arch}-mac.dmg`
const releaseRoot = path.join(root, 'release')
fs.mkdirSync(releaseRoot, { recursive: true })

const zipPath = path.join(releaseRoot, zipName)
rimraf(zipPath)
run('ditto', ['-c', '-k', '--sequesterRsrc', '--keepParent', appPath, zipPath])

const dmgPath = path.join(releaseRoot, dmgName)
rimraf(dmgPath)
const staging = fs.mkdtempSync(path.join(os.tmpdir(), 'hc-dmg-'))
try {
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
} finally {
  rimraf(staging)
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
