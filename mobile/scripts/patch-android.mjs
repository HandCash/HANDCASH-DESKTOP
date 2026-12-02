#!/usr/bin/env node
/**
 * Post-cap-sync Android patches (manifest, signing, version).
 * Replaces perl one-liners so Linux hosts can produce the same APK as macOS.
 */
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const mobileRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
const androidRoot = path.join(mobileRoot, 'android')
const manifestPath = path.join(androidRoot, 'app/src/main/AndroidManifest.xml')
const gradlePath = path.join(androidRoot, 'app/build.gradle')
const nativeRoot = path.join(mobileRoot, 'native-android')
const keystorePath = path.join(nativeRoot, 'handcash-lab.keystore')
const rulesPath = path.join(androidRoot, 'app/src/main/res/xml/data_extraction_rules.xml')
const networkSecurityPath = path.join(androidRoot, 'app/src/main/res/xml/network_security_config.xml')
const FGS_SUBTYPE =
  'Self-custody wallet: answers local BRC-100 wallet requests from other apps on 127.0.0.1 while unlocked'

function die(msg) {
  console.error(`[patch-android] ${msg}`)
  process.exit(1)
}

function read(p) {
  if (!fs.existsSync(p)) die(`missing ${p}`)
  return fs.readFileSync(p, 'utf8')
}

function write(p, src) {
  fs.mkdirSync(path.dirname(p), { recursive: true })
  fs.writeFileSync(p, src)
}

export function computeVersionCode(version) {
  const parts = String(version).split('.').map(Number)
  if (parts.length !== 3 || parts.some((n) => !Number.isInteger(n) || n < 0)) {
    throw new Error(`invalid semver: ${version}`)
  }
  if (parts[1] >= 1000 || parts[2] >= 10000) {
    throw new Error(`semver component out of range for versionCode: ${version}`)
  }
  // Strictly monotonic and > legacy 920 (0.1.820); supports up to 999 minors and 9,999 patches.
  return parts[0] * 10_000_000 + parts[1] * 10_000 + parts[2]
}

export function patchManifest(src) {
  let m = src
  if (!m.includes('android.permission.CAMERA')) {
    m = m.replace(
      /<manifest([^>]*)>/,
      `<manifest$1>\n    <uses-permission android:name="android.permission.CAMERA" />\n    <uses-permission android:name="android.permission.INTERNET" />\n    <uses-permission android:name="android.permission.ACCESS_NETWORK_STATE" />`,
    )
  }
  // Calls: Capacitor's WebChromeClient asks for RECORD_AUDIO and
  // MODIFY_AUDIO_SETTINGS on every mic request; undeclared, Android denies it.
  if (!m.includes('android.permission.RECORD_AUDIO')) {
    m = m.replace(
      /(<uses-permission android:name="android.permission.CAMERA" \/>)/,
      `$1\n    <uses-permission android:name="android.permission.RECORD_AUDIO" />\n    <uses-permission android:name="android.permission.MODIFY_AUDIO_SETTINGS" />`,
    )
  }
  if (!m.includes('USE_BIOMETRIC')) {
    m = m.replace(
      /(<uses-permission android:name="android.permission.ACCESS_NETWORK_STATE" \/>)/,
      `$1\n    <uses-permission android:name="android.permission.USE_BIOMETRIC" />\n    <uses-permission android:name="android.permission.USE_FINGERPRINT" />`,
    )
  }
  if (!m.includes('android.permission.FOREGROUND_SERVICE"')) {
    m = m.replace(
      /(<uses-permission android:name="android.permission.USE_FINGERPRINT" \/>)/,
      `$1\n    <uses-permission android:name="android.permission.POST_NOTIFICATIONS" />\n    <uses-permission android:name="android.permission.FOREGROUND_SERVICE" />\n    <uses-permission android:name="android.permission.FOREGROUND_SERVICE_SPECIAL_USE" />\n    <uses-permission android:name="android.permission.WAKE_LOCK" />`,
    )
  }
  // Android 15 caps dataSync services at 6h per day and the plugin has no
  // onTimeout, so the capped service is killed and takes the background
  // wallet bridge with it. specialUse carries no runtime cap.
  m = m.replace(
    'android.permission.FOREGROUND_SERVICE_DATA_SYNC',
    'android.permission.FOREGROUND_SERVICE_SPECIAL_USE',
  )
  m = m.replace(
    /(android:name="io\.capawesome\.capacitorjs\.plugins\.foregroundservice\.AndroidForegroundService"[^>]*?)android:foregroundServiceType="dataSync"\s*\/>/,
    `$1android:foregroundServiceType="specialUse">
            <property android:name="android.app.PROPERTY_SPECIAL_USE_FGS_SUBTYPE" android:value="${FGS_SUBTYPE}" />
        </service>`,
  )
  // The foreground service's wake lock is ignored in Doze unless the app is
  // exempt; BackgroundHealthPlugin asks once at unlock.
  if (!m.includes('REQUEST_IGNORE_BATTERY_OPTIMIZATIONS')) {
    m = m.replace(
      /<manifest([^>]*)>/,
      `<manifest$1>\n    <uses-permission android:name="android.permission.REQUEST_IGNORE_BATTERY_OPTIMIZATIONS" />`,
    )
  }
  if (!m.includes('USE_FULL_SCREEN_INTENT')) {
    m = m.replace(
      /(<uses-permission android:name="android.permission.POST_NOTIFICATIONS" \/>)/,
      `$1\n    <uses-permission android:name="android.permission.USE_FULL_SCREEN_INTENT" />`,
    )
  }
  // The separate in-app browser activity is retired; app tabs are guests in
  // the wallet activity (AppBrowserGuestPlugin). Drop it from old manifests.
  m = m.replace(/\s*<activity\s+android:name="\.DappBrowserActivity"[^>]*\/>/g, '')
  if (!m.includes('AndroidForegroundService')) {
    m = m.replace(
      /<\/application>/,
      `        <receiver android:name="io.capawesome.capacitorjs.plugins.foregroundservice.NotificationActionBroadcastReceiver" android:exported="false" />
        <service android:name="io.capawesome.capacitorjs.plugins.foregroundservice.AndroidForegroundService" android:exported="false" android:foregroundServiceType="specialUse">
            <property android:name="android.app.PROPERTY_SPECIAL_USE_FGS_SUBTYPE" android:value="${FGS_SUBTYPE}" />
        </service>
    </application>`,
    )
  }
  // Scope cleartext HTTP strictly to loopback (:3321 BRC-100 bridge) via
  // network_security_config instead of allowing cleartext globally.
  m = m.replace(/\s+android:usesCleartextTraffic="true"/g, '')
  if (!m.includes('android:networkSecurityConfig=')) {
    m = m.replace(/<application/, '<application android:networkSecurityConfig="@xml/network_security_config"')
  }
  // Vendor-neutral BRC schemes the wallet claims from the OS. Must stay in step
  // with `decideWalletDeepLink` — a scheme declared here but refused there just
  // launches the app and logs. peerpay: is BRC-125, brc29: is a BRC-29 receipt.
  for (const scheme of ['peerpay', 'brc29']) {
    if (m.includes(`android:scheme="${scheme}"`)) continue
    m = m.replace(
      /(\s*)<\/activity>/,
      `$1    <intent-filter>
                <action android:name="android.intent.action.VIEW" />
                <category android:name="android.intent.category.DEFAULT" />
                <category android:name="android.intent.category.BROWSABLE" />
                <data android:scheme="${scheme}" />
            </intent-filter>
$1</activity>`,
    )
  }
  if (!m.includes('windowSoftInputMode')) {
    m = m.replace(
      /android:launchMode="singleTask"/,
      'android:launchMode="singleTask"\n            android:windowSoftInputMode="adjustPan"',
    )
  } else {
    m = m.replace(/android:windowSoftInputMode="adjustResize"/g, 'android:windowSoftInputMode="adjustPan"')
  }
  if (m.includes('android:allowBackup="true"')) {
    m = m.replace(/android:allowBackup="true"/, 'android:allowBackup="false"')
  }
  if (!m.includes('fullBackupContent')) {
    m = m.replace(
      /android:allowBackup="false"/,
      'android:allowBackup="false"\n        android:fullBackupContent="false"\n        android:dataExtractionRules="@xml/data_extraction_rules"',
    )
  }
  m = m.replace(
    /android:dataExtractionRules="\/data_extraction_rules"/g,
    'android:dataExtractionRules="@xml/data_extraction_rules"',
  )
  return m
}

export function patchGradle(src, version, versionCode) {
  let g = src
  g = g.replace(/versionCode\s+\d+/, `versionCode ${versionCode}`)
  g = g.replace(/versionName\s+"[^"]+"/, `versionName "${version}"`)
  g = g.replace(/^undefined\s*$/gm, '')

  if (!g.includes('androidx.webkit:webkit')) {
    g = g.replace(/(implementation "androidx.core:core-splashscreen:[^"]+")/, '$1\n    implementation "androidx.webkit:webkit:1.12.1"')
  }
  if (!g.includes('androidx.biometric:biometric')) {
    g = g.replace(
      /(implementation "androidx.core:core-splashscreen:[^"]+")/,
      `$1\n    implementation "androidx.biometric:biometric:1.1.0"`,
    )
  }

  // Release signing from private CI/local env. Lab keystore is debug-only and
  // must never be committed (public repo) — CI restores it from a secret.
  if (!g.includes('handcashRelease')) {
    const labBlock = fs.existsSync(keystorePath)
      ? `
        lab {
            storeFile file("../../native-android/handcash-lab.keystore")
            storePassword "android"
            keyAlias "androiddebugkey"
            keyPassword "android"
        }`
      : ''
    g = g.replace(
      /android \{\n/,
      `android {
    signingConfigs {${labBlock}
        handcashRelease {
            def keyPath = System.getenv("HANDCASH_ANDROID_KEYSTORE")
            if (keyPath) storeFile file(keyPath)
            storePassword System.getenv("HANDCASH_ANDROID_STORE_PASSWORD")
            keyAlias System.getenv("HANDCASH_ANDROID_KEY_ALIAS")
            keyPassword System.getenv("HANDCASH_ANDROID_KEY_PASSWORD")
        }
    }
`,
    )
    if (fs.existsSync(keystorePath)) {
      g = g.replace(
        /buildTypes \{\n\s*release \{/,
        `buildTypes {
        debug {
            signingConfig signingConfigs.lab
        }
        release {`,
      )
    }
    g = g.replace(
      /release \{/,
      `release {
            signingConfig signingConfigs.handcashRelease
            debuggable false`,
    )
  }

  return g
}

function ensureDataExtractionRules() {
  if (fs.existsSync(rulesPath)) return
  const template = path.join(nativeRoot, 'data_extraction_rules.xml')
  if (fs.existsSync(template)) {
    write(rulesPath, read(template))
    return
  }
  write(
    rulesPath,
    `<?xml version="1.0" encoding="utf-8"?>
<data-extraction-rules>
    <cloud-backup disableIfNoEncryptionCapabilities="true">
        <exclude domain="root" />
        <exclude domain="file" />
        <exclude domain="database" />
        <exclude domain="sharedpref" />
        <exclude domain="external" />
    </cloud-backup>
    <device-transfer>
        <exclude domain="root" />
        <exclude domain="file" />
        <exclude domain="database" />
        <exclude domain="sharedpref" />
        <exclude domain="external" />
    </device-transfer>
</data-extraction-rules>
`,
  )
}

function ensureNetworkSecurityConfig() {
  write(
    networkSecurityPath,
    `<?xml version="1.0" encoding="utf-8"?>
<network-security-config>
    <base-config cleartextTrafficPermitted="false" />
    <domain-config cleartextTrafficPermitted="true">
        <domain includeSubdomains="false">127.0.0.1</domain>
        <domain includeSubdomains="false">localhost</domain>
    </domain-config>
</network-security-config>
`,
  )
}

function ensureLabKeystore() {
  if (fs.existsSync(keystorePath)) return true
  const fromEnv = process.env.HANDCASH_ANDROID_LAB_KEYSTORE?.trim()
  if (fromEnv && fs.existsSync(fromEnv)) {
    fs.copyFileSync(fromEnv, keystorePath)
    console.log(`[patch-android] copied lab keystore from HANDCASH_ANDROID_LAB_KEYSTORE`)
    return true
  }
  return false
}

function main() {
  const mobilePkg = JSON.parse(read(path.join(mobileRoot, 'package.json')))
  const version = mobilePkg.version
  const versionCode = computeVersionCode(version)

  const hasKeystore = ensureLabKeystore()
  if (!hasKeystore) {
    console.warn(
      `[patch-android] WARNING: ${keystorePath} missing — debug APK will use this machine's ~/.android/debug.keystore.`,
    )
    console.warn(
      '[patch-android] Debug signer is local; releases require HANDCASH_ANDROID_KEYSTORE and the expected certificate fingerprint.',
    )
    console.warn(
      '[patch-android] Fix: on Mac run  bash scripts/export-lab-keystore.sh',
    )
    console.warn('[patch-android]       (copies ~/.android/debug.keystore — same key your Mac builds use)')
    console.warn('[patch-android]       copy that file to Linux, rebuild, or uninstall the old app first.')
  }

  write(manifestPath, patchManifest(read(manifestPath)))
  write(gradlePath, patchGradle(read(gradlePath), version, versionCode))
  ensureDataExtractionRules()
  ensureNetworkSecurityConfig()

  const nativeDst = path.join(androidRoot, 'app/src/main/java/io/handcash/mobile')
  // `android/` persists between builds, so a source deleted here would otherwise
  // keep compiling from the last copy.
  const RETIRED_NATIVE = ['DappBrowserActivity.java', 'DappBrowserPlugin.java', 'DirectSessionPlugin.java']
  for (const name of RETIRED_NATIVE) {
    fs.rmSync(path.join(nativeDst, name), { force: true })
  }
  if (fs.existsSync(nativeRoot) && fs.existsSync(nativeDst)) {
    for (const name of fs.readdirSync(nativeRoot)) {
      if (!name.endsWith('.java')) continue
      fs.copyFileSync(path.join(nativeRoot, name), path.join(nativeDst, name))
    }
  }

  const resSrc = path.join(nativeRoot, 'res')
  const resDst = path.join(androidRoot, 'app/src/main/res')
  if (fs.existsSync(resSrc) && fs.existsSync(resDst)) {
    fs.cpSync(resSrc, resDst, { recursive: true })
  }

  console.log(`[patch-android] ok v${version} (${versionCode}) keystore=${hasKeystore ? 'lab' : 'local-debug'}`)
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main()
}
