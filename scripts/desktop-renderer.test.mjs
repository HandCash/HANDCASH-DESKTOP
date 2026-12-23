import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import { TARGET_MATRIX, buildCargoArgs, isMobilePlatform } from './rust-build.mjs'

const read = (name) => readFileSync(new URL(name, import.meta.url), 'utf8')

test('Desktop packaging defaults to handcash-aeon (aeon-native) and keeps handcash-desktop as opt-in fallback', () => {
  const source = read('package-native-desktop.mjs')
  assert.ok(
    source.includes("['build', ...cargoProfileArgs, '-p', 'handcash-app', '--no-default-features', '--features', aeonFeatures, '--bin', 'handcash-aeon']"),
  )
  assert.ok(
    source.includes("['build', ...cargoProfileArgs, '-p', 'handcash-app', '--no-default-features', '--features', 'desktop', '--bin', 'handcash-desktop']"),
  )
  assert.match(source, /const useAeonNative = !useDesktopWebview/)
  assert.match(source, /const binName = useDioxusNative[\s\S]*'handcash-aeon'/)
  assert.ok(!source.includes("'--bin', 'handcash-native'"))
})

test('Linux development runs the same aeon-native renderer before waiting for Vite', () => {
  const source = read('dev-native-desktop.mjs')
  const linux = source.slice(source.indexOf("if (process.platform === 'linux')"), source.indexOf('await waitTcp(5173)'))
  assert.ok(linux.includes("'--no-default-features', '--features', feature"))
  assert.ok(linux.includes("useDesktop ? 'aeon'" ) || linux.includes("useDesktop ? 'desktop' : 'aeon'"))
  assert.ok(linux.includes("useDesktop ? 'handcash-desktop' : 'handcash-aeon'"))
  assert.ok(linux.includes('process.exit(0)'))
  const dev = read('dev.mjs')
  assert.ok(dev.indexOf("if (process.platform === 'linux')") < dev.indexOf('await freeDevPort()'))
})

test('Unified Rust build matrix covers Linux, macOS, Windows, Android, and iOS', () => {
  assert.deepEqual(Object.keys(TARGET_MATRIX).sort(), ['android', 'ios', 'linux', 'macos', 'windows'])
  assert.equal(isMobilePlatform('android'), true)
  assert.equal(isMobilePlatform('ios'), true)
  assert.equal(isMobilePlatform('linux'), false)
  assert.deepEqual(
    buildCargoArgs({ mode: 'build', platform: 'android', target: 'aarch64-linux-android' }),
    ['build', '--profile', 'mobile-release', '--target', 'aarch64-linux-android', '-p', 'handcash-app', '--lib', '--no-default-features', '--features', 'mobile'],
  )
  assert.deepEqual(
    buildCargoArgs({ mode: 'build', platform: 'ios', target: 'aarch64-apple-ios' }),
    ['build', '--profile', 'mobile-release', '--target', 'aarch64-apple-ios', '-p', 'handcash-app', '--lib', '--no-default-features', '--features', 'mobile'],
  )
  assert.deepEqual(
    buildCargoArgs({ mode: 'build', platform: 'linux', profile: 'release' }),
    ['build', '--release', '-p', 'handcash-app', '--no-default-features', '--features', 'aeon', '--bin', 'handcash-aeon'],
  )
})
