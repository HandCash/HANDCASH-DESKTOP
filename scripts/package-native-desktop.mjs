#!/usr/bin/env node
/**
 * Package HandCash Desktop as a pure-Rust thin Win/Linux folder (no Electron, no Node runtime).
 * Layout: release/<platform>/HandCash/{handcash-shell, app/, handcash-page.js, start script}
 *
 * The Rust binary hosts the OS WebView, BRC-100 HTTP/HTTPS bridge (:3321/:2121),
 * LAN device-peer (:3340), durable keyring store, and packaged UI server (:5173).
 */
import { spawnSync } from 'node:child_process'
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { assertPosixZipSafe, createPosixZip } from './posix-zip.mjs'

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
const version = fs.readFileSync(path.join(root, 'VERSION'), 'utf8').trim()

const target = (process.argv[2] || '').trim() || (process.platform === 'win32' ? 'win' : 'linux')
if (target !== 'win' && target !== 'linux') {
  console.error(`usage: package-native-desktop.mjs win|linux (got ${target})`)
  process.exit(1)
}

const arch = process.arch === 'arm64' ? 'arm64' : 'x64'
const outName = target === 'win' ? `win-${arch}` : `linux-${arch}`
const outDir = path.join(root, 'release', outName, 'HandCash')
const crate = path.join(root, 'native-desktop')

function run(cmd, args, opts = {}) {
  const r = spawnSync(cmd, args, {
    cwd: opts.cwd ?? root,
    stdio: 'inherit',
    env: opts.env ?? process.env,
    // Windows npm is a .cmd shim and must be launched through cmd.exe.
    shell: opts.shell ?? (process.platform === 'win32' && cmd === 'npm'),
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

function copyDir(src, dest) {
  fs.mkdirSync(dest, { recursive: true })
  for (const name of fs.readdirSync(src)) {
    const from = path.join(src, name)
    const to = path.join(dest, name)
    if (fs.statSync(from).isDirectory()) copyDir(from, to)
    else copyFile(from, to)
  }
}

if (process.platform === 'darwin' && !process.env.HANDCASH_ALLOW_CROSS) {
  console.warn(
    `[package-native-desktop] building ${target} artifacts on darwin — cargo may need a cross target; set HANDCASH_ALLOW_CROSS=1 to silence.`,
  )
}

const useDesktopWebview =
  process.argv.includes('--desktop') || process.env.HANDCASH_USE_DESKTOP === '1'
const useAeonNative = !useDesktopWebview
const useDioxusNative = true

// Keep artifacts in-tree (Cursor sandboxes otherwise redirect CARGO_TARGET_DIR).
const cargoTargetDir = path.join(crate, 'target')
const cargoProfile = (process.env.HANDCASH_CARGO_PROFILE || '').trim() || 'release'
if (!/^[a-zA-Z0-9_-]+$/.test(cargoProfile)) {
  throw new Error(`invalid HANDCASH_CARGO_PROFILE: ${cargoProfile}`)
}
const cargoProfileArgs = cargoProfile === 'release' ? ['--release'] : ['--profile', cargoProfile]
if (useDioxusNative && useAeonNative) {
  const aeonFeatures =
    process.env.HANDCASH_WITH_SERVO === '1' && process.env.HANDCASH_NO_SERVO !== '1'
      ? 'aeon,servo'
      : 'aeon'
  console.log(`==> cargo build ${cargoProfileArgs.join(' ')} -p handcash-app --no-default-features --features ${aeonFeatures} --bin handcash-aeon (aeon-native)`)
  run('cargo', ['build', ...cargoProfileArgs, '-p', 'handcash-app', '--no-default-features', '--features', aeonFeatures, '--bin', 'handcash-aeon'], {
    cwd: crate,
    env: { ...process.env, CARGO_TARGET_DIR: cargoTargetDir },
  })
} else if (useDioxusNative) {
  console.log(`==> cargo build ${cargoProfileArgs.join(' ')} -p handcash-app --no-default-features --features desktop --bin handcash-desktop (dioxus/desktop)`)
  run('cargo', ['build', ...cargoProfileArgs, '-p', 'handcash-app', '--no-default-features', '--features', 'desktop', '--bin', 'handcash-desktop'], {
    cwd: crate,
    env: { ...process.env, CARGO_TARGET_DIR: cargoTargetDir },
  })
}
if (useDioxusNative) {
  console.log(`==> cargo build ${cargoProfileArgs.join(' ')} -p handcash-webview --bin handcash-webview (embedded webview helper)`)
  run('cargo', ['build', ...cargoProfileArgs, '-p', 'handcash-webview', '--bin', 'handcash-webview'], {
    cwd: crate,
    env: { ...process.env, CARGO_TARGET_DIR: cargoTargetDir },
  })
} else {
  console.log(`==> cargo build ${cargoProfileArgs.join(' ')} (native-desktop)`)
  run('cargo', ['build', ...cargoProfileArgs], {
    cwd: crate,
    env: { ...process.env, CARGO_TARGET_DIR: cargoTargetDir },
  })
}

const binName = useDioxusNative
  ? useAeonNative
    ? target === 'win'
      ? 'handcash-aeon.exe'
      : 'handcash-aeon'
    : target === 'win'
      ? 'handcash-desktop.exe'
      : 'handcash-desktop'
  : target === 'win'
    ? 'handcash-shell.exe'
    : 'handcash-shell'
const binSrc = path.join(cargoTargetDir, cargoProfile, binName)
if (!fs.existsSync(binSrc)) {
  throw new Error(`missing ${binSrc} — build on ${target} (or install the Rust target)`)
}

rimraf(outDir)
fs.mkdirSync(outDir, { recursive: true })

copyFile(binSrc, path.join(outDir, binName))
if (target !== 'win') fs.chmodSync(path.join(outDir, binName), 0o755)

if (useDioxusNative) {
  const webviewBinName = target === 'win' ? 'handcash-webview.exe' : 'handcash-webview'
  const webviewBinSrc = path.join(cargoTargetDir, cargoProfile, webviewBinName)
  if (fs.existsSync(webviewBinSrc)) {
    copyFile(webviewBinSrc, path.join(outDir, webviewBinName))
    if (target !== 'win') fs.chmodSync(path.join(outDir, webviewBinName), 0o755)
  }
}

if (target === 'linux') {
  const iconPng = path.join(root, 'native-desktop/crates/handcash-app/assets/brand/handcash-logo-black-green.png')
  const iconSvg = path.join(root, 'native-desktop/crates/handcash-app/assets/brand/handcash-logo-black-green.svg')
  if (fs.existsSync(iconPng)) copyFile(iconPng, path.join(outDir, 'handcash.png'))
  if (fs.existsSync(iconSvg)) copyFile(iconSvg, path.join(outDir, 'handcash.svg'))
}

if (!useDioxusNative) {
  copyFile(path.join(crate, 'handcash-page.js'), path.join(outDir, 'handcash-page.js'))
  copyDir(path.join(root, 'dist'), path.join(outDir, 'app'))
}

if (target === 'win' && useDioxusNative) {
  const cmd = `@echo off
setlocal
set "DIR=%~dp0"
set "HANDCASH_APP_VERSION=${version}"
"%DIR%${binName}" %*
`
  fs.writeFileSync(path.join(outDir, 'HandCash.cmd'), cmd)
} else if (target === 'win') {
  const cmd = `@echo off
setlocal
set "DIR=%~dp0"
set "HANDCASH_UI_ROOT=%DIR%app"
set "HANDCASH_SHELL_PAGE_JS=%DIR%handcash-page.js"
set "HANDCASH_UI_ORIGIN=http://localhost:5173"
set "HANDCASH_APP_VERSION=${version}"
"%DIR%${binName}" %*
`
  fs.writeFileSync(path.join(outDir, 'HandCash.cmd'), cmd)
} else if (useDioxusNative) {
  const sh = `#!/usr/bin/env bash
set -euo pipefail
DIR="$(cd "$(dirname "$0")" && pwd)"
export HANDCASH_APP_VERSION=${version}
exec "$DIR/${binName}" "$@"
`
  const startPath = path.join(outDir, 'HandCash')
  fs.writeFileSync(startPath, sh)
  fs.chmodSync(startPath, 0o755)
} else {
  const sh = `#!/usr/bin/env bash
set -euo pipefail
DIR="$(cd "$(dirname "$0")" && pwd)"
export HANDCASH_UI_ROOT="$DIR/app"
export HANDCASH_SHELL_PAGE_JS="$DIR/handcash-page.js"
export HANDCASH_UI_ORIGIN=http://localhost:5173
export HANDCASH_APP_VERSION=${version}
exec "$DIR/${binName}" "$@"
`
  const startPath = path.join(outDir, 'HandCash')
  fs.writeFileSync(startPath, sh)
  fs.chmodSync(startPath, 0o755)
}

fs.writeFileSync(
  path.join(outDir, 'STUBS.txt'),
  [
    `HandCash Desktop ${version} — pure-Rust native shell (${target}/${arch}, zero Electron, zero Node).`,
    '',
    'Implemented natively in handcash-shell (Rust):',
    '  - BRC-100 HTTP (:3321) + HTTPS (:2121, rustls + self-signed localhost cert) on 127.0.0.1 and [::1]',
    '  - LAN device-peer HTTP server (0.0.0.0:3340) with origin allowlist',
    '  - Built-in packaged UI static server (http://localhost:5173)',
    '  - Durable file store + OS keyring AES-GCM vault seal (sealed:native:v1:)',
    '  - Embedded app-browser guests (isolated child WebViews)',
    '  - Save dialogs (verified atomic backups + images) & file chooser',
    '  - Text + image clipboard and in-app screenshot capture (Linux)',
    '  - Append-only local BRC-39 UTXO archive & sealed on-device call recordings',
    '  - Rotating host logs (getLogInfo / readLogs / openLogs) & live Omarchy theme watcher',
    '  - Bounded GitHub release checks in Rust; portable zip downloads open in the browser',
    '',
    'Platform notes:',
    '  - Shipped as a portable zip (no NSIS / AppImage / .deb installer wrapper yet).',
    '  - Screen share picker and OS biometric unlock remain unavailable on Linux/Windows (matching Electron).',
    '',
  ].join('\n'),
)

console.log('==> generate built-artifact SBOM & third-party notices')
run(process.execPath, [path.join(root, 'scripts/generate-sbom-notices.mjs'), '--out', outDir])

const releaseRoot = path.join(root, 'release')
fs.mkdirSync(releaseRoot, { recursive: true })
const zipName =
  target === 'win'
    ? `HandCash-${version}-${arch}-win.zip`
    : `HandCash-${version}-${arch}-linux.zip`
const zipPath = path.join(releaseRoot, zipName)
rimraf(zipPath)

if (process.platform === 'win32') {
  // Emit standard POSIX forward-slash ('/') ZIP entry names instead of PowerShell
  // Compress-Archive's Windows '\' paths so existing HandCash Desktop clients
  // auto-update cleanly.
  createPosixZip(outDir, zipPath)
} else {
  run('zip', ['-r', zipPath, path.basename(outDir)], {
    cwd: path.dirname(outDir),
  })
}

assertPosixZipSafe(zipPath, {
  requiredEntries: [`${path.basename(outDir)}/${binName}`],
})

console.log(`==> packaged ${zipPath} (pure Rust, zero Node runtime)`)

// Generate SHA256 checksum for verification
const crypto = await import('node:crypto')
const zipContent = fs.readFileSync(zipPath)
const hash = crypto.createHash('sha256').update(zipContent).digest('hex')
const checksumPath = zipPath + '.sha256'
fs.writeFileSync(checksumPath, `${hash}  ${path.basename(zipPath)}\n`)
console.log(`==> checksum ${checksumPath}`)
