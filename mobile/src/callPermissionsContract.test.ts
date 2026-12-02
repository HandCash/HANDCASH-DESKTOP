import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import test from 'node:test'
import { computeVersionCode, patchManifest } from '../scripts/patch-android.mjs'
import { computeBuildNumber, patchInfo } from '../scripts/patch-ios.mjs'

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const patcher = readFileSync(resolve(root, 'scripts/patch-android.mjs'), 'utf8')

for (const camera of ['', '<uses-permission android:name="android.permission.CAMERA" />']) {
  test(`calls: generated manifest has mic permissions exactly once (${camera ? 'existing camera' : 'fresh shell'})`, () => {
    const manifest = `<manifest xmlns:android="http://schemas.android.com/apk/res/android">${camera}<application android:allowBackup="true"><activity android:launchMode="singleTask"></activity></application></manifest>`
    const patched = patchManifest(manifest)
    for (const permission of ['CAMERA', 'RECORD_AUDIO', 'MODIFY_AUDIO_SETTINGS']) {
      assert.equal(patched.split(`<uses-permission android:name="android.permission.${permission}" />`).length - 1, 1)
    }
    assert.equal(patchManifest(patched), patched, 'repeated sync must not duplicate permissions')
  })
}

test('calls: the manifest declares every permission the WebView asks for a mic or camera', () => {
  for (const permission of ['CAMERA', 'RECORD_AUDIO', 'MODIFY_AUDIO_SETTINGS']) {
    assert.match(patcher, new RegExp(`uses-permission android:name="android\\.permission\\.${permission}"`))
  }
})

test('manifest scopes cleartext traffic to loopback via network_security_config', () => {
  const legacy = '<manifest xmlns:android="http://schemas.android.com/apk/res/android"><application android:usesCleartextTraffic="true" android:allowBackup="true"><activity android:launchMode="singleTask"></activity></application></manifest>'
  const patched = patchManifest(legacy)
  assert.doesNotMatch(patched, /usesCleartextTraffic/)
  assert.match(patched, /networkSecurityConfig="@xml\/network_security_config"/)
})

test('versionCode and iOS build number are strictly monotonic and exceed legacy 920', () => {
  const v820 = computeVersionCode('0.1.820')
  const v821 = computeVersionCode('0.1.821')
  const v1000 = computeVersionCode('0.1.1000')
  const v20 = computeVersionCode('0.2.0')
  const v100 = computeVersionCode('1.0.0')
  assert.ok(v820 > 920, `expected ${v820} > 920`)
  assert.ok(v820 < v821 && v821 < v1000 && v1000 < v20 && v20 < v100)
  assert.equal(computeBuildNumber('0.1.820'), v820)
  assert.equal(computeBuildNumber('0.2.0'), v20)
})

test('iOS Info.plist declares microphone usage and aligned display name', () => {
  const minimal = '<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict></dict></plist>'
  const patched = patchInfo(minimal)
  assert.match(patched, /<key>NSMicrophoneUsageDescription<\/key>/)
  assert.match(patched, /<key>CFBundleDisplayName<\/key>\s*<string>HandCash Mobile<\/string>/)
})
