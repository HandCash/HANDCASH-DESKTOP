#!/usr/bin/env node
/**
 * Unified cross-platform Rust build/check/test entrypoint for HandCash.
 * Supports Linux, macOS, Windows, Android, and iOS target triples.
 */
import { spawnSync } from 'node:child_process'
import path from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

export const TARGET_MATRIX = {
  linux: ['x86_64-unknown-linux-gnu', 'aarch64-unknown-linux-gnu'],
  macos: ['aarch64-apple-darwin', 'x86_64-apple-darwin'],
  windows: ['x86_64-pc-windows-msvc', 'aarch64-pc-windows-msvc'],
  android: ['aarch64-linux-android', 'x86_64-linux-android'],
  ios: ['aarch64-apple-ios', 'aarch64-apple-ios-sim', 'x86_64-apple-ios'],
}

export function isMobilePlatform(platform, target = '') {
  if (platform === 'android' || platform === 'ios') return true
  return target.includes('android') || target.includes('apple-ios')
}

export function buildCargoArgs({
  mode = 'check',
  platform = 'host',
  target = '',
  profile = '',
  packageName = '',
} = {}) {
  const mobile = isMobilePlatform(platform, target)
  const args = [mode]

  if (profile === 'release') {
    args.push('--release')
  } else if (profile && profile !== 'dev') {
    args.push('--profile', profile)
  } else if (mode === 'build' && mobile) {
    args.push('--profile', 'mobile-release')
  }

  if (target) {
    args.push('--target', target)
  }

  if (packageName) {
    args.push('-p', packageName)
  } else if (mobile) {
    // Mobile targets build the shared core & app library without desktop binaries.
    args.push('-p', 'handcash-app', '--lib', '--no-default-features', '--features', 'mobile')
  } else if (mode === 'build') {
    args.push('-p', 'handcash-app', '--no-default-features', '--features', 'aeon', '--bin', 'handcash-aeon')
  } else if (mode === 'clippy') {
    args.push('--workspace', '--all-targets', '--no-deps')
  } else if (mode === 'check') {
    args.push('--workspace', '--tests')
  } else if (mode === 'test') {
    args.push('--workspace')
  }

  return args
}

function parseArgs(argv) {
  const opts = { mode: 'check', platform: 'host', target: '', profile: '', packageName: '', listTargets: false }
  for (let i = 0; i < argv.length; i += 1) {
    const a = argv[i]
    if (a === '--mode') opts.mode = argv[++i] || 'check'
    else if (a === '--platform') opts.platform = argv[++i] || 'host'
    else if (a === '--target') opts.target = argv[++i] || ''
    else if (a === '--profile') opts.profile = argv[++i] || ''
    else if (a === '--package' || a === '-p') opts.packageName = argv[++i] || ''
    else if (a === '--list-targets') opts.listTargets = true
    else if (a === '--help' || a === '-h') {
      console.log('Usage: rust-build.mjs [--mode check|test|build|clippy] [--platform host|linux|macos|windows|android|ios] [--target <triple>] [--profile dev|release|local-install|mobile-release] [--package <crate>] [--list-targets]')
      process.exit(0)
    }
  }
  return opts
}

function main() {
  const opts = parseArgs(process.argv.slice(2))
  if (opts.listTargets) {
    for (const [plat, triples] of Object.entries(TARGET_MATRIX)) {
      console.log(`${plat}: ${triples.join(', ')}`)
    }
    return
  }

  const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
  const workspaceDir = path.join(root, 'native-desktop')
  const targetDir = path.join(workspaceDir, 'target')
  const resolvedTarget =
    opts.target || (opts.platform !== 'host' && TARGET_MATRIX[opts.platform] ? TARGET_MATRIX[opts.platform][0] : '')

  if (resolvedTarget) {
    const check = spawnSync('rustup', ['target', 'list', '--installed'], { encoding: 'utf8' })
    if (check.status === 0) {
      const installed = new Set(check.stdout.split(/\r?\n/).map((s) => s.trim()).filter(Boolean))
      if (!installed.has(resolvedTarget)) {
        console.error(`Target ${resolvedTarget} is not installed. Run: rustup target add ${resolvedTarget}`)
        process.exit(1)
      }
    }
  }

  const cargoArgs = buildCargoArgs({ ...opts, target: resolvedTarget })
  console.log(`==> cargo ${cargoArgs.join(' ')}`)
  const res = spawnSync('cargo', cargoArgs, {
    cwd: workspaceDir,
    stdio: 'inherit',
    env: { ...process.env, CARGO_TARGET_DIR: targetDir },
  })
  process.exit(res.status ?? 1)
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main()
}
