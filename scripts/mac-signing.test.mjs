import test from 'node:test'
import assert from 'node:assert/strict'
import fs from 'node:fs'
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

test('resolveSigningConfig handles p12, keychain-identity, ad-hoc, and rejects partial configs', () => {
  assert.equal(resolveSigningConfig({}).mode, 'ad-hoc')
  assert.equal(resolveSigningConfig({ HANDCASH_ALLOW_UNSIGNED: '1', CSC_LINK: 'abc' }).mode, 'ad-hoc')

  const local = resolveSigningConfig({ APPLE_IDENTITY: 'Developer ID Application: HandCash (ABCD123456)' })
  assert.equal(local.mode, 'keychain-identity')
  assert.equal(local.identityOverride, 'Developer ID Application: HandCash (ABCD123456)')
  assert.equal(local.notarize, false)

  const ciSigned = resolveSigningConfig({
    CSC_LINK: 'base64p12==',
    CSC_KEY_PASSWORD: 'secret',
    APPLE_ID: 'dev@handcash.io',
    APPLE_APP_SPECIFIC_PASSWORD: 'xxxx-xxxx-xxxx-xxxx',
    APPLE_TEAM_ID: 'ABCD123456',
  })
  assert.equal(ciSigned.mode, 'p12')
  assert.equal(ciSigned.notarize, true)
  assert.equal(ciSigned.teamId, 'ABCD123456')

  assert.throws(() => resolveSigningConfig({ CSC_LINK: 'base64p12==' }), /CSC_KEY_PASSWORD/)
  assert.throws(() => resolveSigningConfig({ CSC_KEY_PASSWORD: 'secret' }), /CSC_LINK/)
  assert.throws(
    () =>
      resolveSigningConfig({
        CSC_LINK: 'base64p12==',
        CSC_KEY_PASSWORD: 'secret',
        APPLE_ID: 'dev@handcash.io',
      }),
    /Incomplete Apple notarization/,
  )
  assert.throws(
    () =>
      resolveSigningConfig({
        APPLE_ID: 'dev@handcash.io',
        APPLE_APP_SPECIFIC_PASSWORD: 'pw',
        APPLE_TEAM_ID: 'ABCD123456',
      }),
    /without a signing certificate/,
  )
})

test('parseSigningIdentities and selectSigningIdentity pick unambiguous Developer ID', () => {
  const sample = [
    '  1) 0123456789ABCDEF0123456789ABCDEF01234567 "Apple Development: Alice (TEAM000001)"',
    '  2) FEDCBA9876543210FEDCBA9876543210FEDCBA98 "Developer ID Application: HandCash Inc. (HC12345678)"',
    '     2 valid identities found',
  ].join('\n')

  const ids = parseSigningIdentities(sample)
  assert.equal(ids.length, 2)
  assert.equal(ids[1].isDeveloperId, true)
  assert.equal(ids[1].teamId, 'HC12345678')

  const chosen = selectSigningIdentity(ids, { teamId: 'HC12345678' })
  assert.equal(chosen.sha1, 'FEDCBA9876543210FEDCBA9876543210FEDCBA98')

  assert.throws(() => selectSigningIdentity(ids, { teamId: 'WRONGTEAM1' }), /No Developer ID Application/)
  const bySha = selectSigningIdentity(ids, { identityOverride: '0123456789abcdef0123456789abcdef01234567' })
  assert.equal(bySha.teamId, 'TEAM000001')
})

test('buildCodesignArgs uses inside-out flags (no --deep) and adds runtime + timestamp for signed builds', () => {
  const signedArgs = buildCodesignArgs({
    targetPath: '/tmp/HandCash.app',
    identity: 'FEDCBA9876543210FEDCBA9876543210FEDCBA98',
    entitlements: '/tmp/entitlements.mac.plist',
    identifier: BUNDLE_ID,
    keychainPath: '/tmp/signing.keychain-db',
  })
  assert.ok(!signedArgs.includes('--deep'), 'must not use deprecated --deep')
  assert.ok(signedArgs.includes('--options'))
  assert.ok(signedArgs.includes('runtime'))
  assert.ok(signedArgs.includes('--timestamp'))
  assert.ok(signedArgs.includes('--keychain'))
  assert.ok(signedArgs.includes(BUNDLE_ID))

  const adHocArgs = buildCodesignArgs({
    targetPath: '/tmp/HandCash.app/Contents/MacOS/handcash-webview',
    identity: '-',
    identifier: WEBVIEW_BUNDLE_ID,
    keychainPath: '/tmp/ignored.keychain-db',
  })
  assert.ok(!adHocArgs.includes('--deep'))
  assert.ok(!adHocArgs.includes('--options'))
  assert.ok(!adHocArgs.includes('--timestamp'))
  assert.ok(!adHocArgs.includes('--keychain'))
  assert.ok(adHocArgs.includes(WEBVIEW_BUNDLE_ID))
})

test('validateDesignatedRequirement rejects cdhash and enforces bundle ID + Team ID', () => {
  const stableDr =
    'designated => identifier "io.handcash.brc100" and anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] /* exists */ and certificate leaf[field.1.2.840.113635.100.6.13] /* exists */ and certificate leaf[subject.OU] = HC12345678'
  assert.equal(validateDesignatedRequirement(stableDr, { bundleId: BUNDLE_ID, teamId: 'HC12345678' }), true)

  const adHocDr = 'designated => cdhash H"0123456789abcdef0123456789abcdef01234567"'
  assert.throws(() => validateDesignatedRequirement(adHocDr, { bundleId: BUNDLE_ID }), /cdhash/)
  assert.throws(
    () => validateDesignatedRequirement(stableDr, { bundleId: BUNDLE_ID, teamId: 'OTHERTEAM1' }),
    /Team ID/,
  )
})

test('build/entitlements.mac.plist is valid for Developer ID distribution without provisioning profile', () => {
  const plist = fs.readFileSync(path.join(root, 'build/entitlements.mac.plist'), 'utf8')
  assert.equal(validateEntitlementsPlist(plist), true)
  assert.throws(
    () => validateEntitlementsPlist(plist + '<key>keychain-access-groups</key>'),
    /keychain-access-groups/,
  )
})

test('.github/workflows/release-mac.yml enforces all-or-none secrets, stable DR, notarization and Gatekeeper', () => {
  const wf = fs.readFileSync(path.join(root, '.github/workflows/release-mac.yml'), 'utf8')
  assert.match(wf, /Incomplete Mac signing secrets/)
  assert.match(wf, /codesign -dr -/)
  assert.match(wf, /cdhash/)
  assert.match(wf, /xcrun stapler validate/)
  assert.match(wf, /spctl --assess/)
  assert.match(wf, /keychain-access-groups/)
})
