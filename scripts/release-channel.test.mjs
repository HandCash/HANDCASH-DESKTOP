import test from 'node:test'
import assert from 'node:assert/strict'
import {
  deriveProdVersionFromNightly,
  nextNightlyVersion,
  parseReleaseTag,
  prependPromotionChangelog,
  requiredPlatformAssetCheck,
} from './release-channel.mjs'

test('parseReleaseTag parses stable and nightly tags', () => {
  assert.deepEqual(parseReleaseTag('v2.2.5'), {
    tag: 'v2.2.5',
    version: '2.2.5',
    core: '2.2.5',
    major: 2,
    minor: 2,
    patch: 5,
    isNightly: false,
    nightlyNum: null,
  })
  assert.deepEqual(parseReleaseTag('v2.2.6-nightly.3'), {
    tag: 'v2.2.6-nightly.3',
    version: '2.2.6-nightly.3',
    core: '2.2.6',
    major: 2,
    minor: 2,
    patch: 6,
    isNightly: true,
    nightlyNum: 3,
  })
  assert.throws(() => parseReleaseTag('v2.2.6-nightly.0'))
  assert.throws(() => parseReleaseTag('v2.2.6-beta.1'))
})

test('nextNightlyVersion bumps patch from stable and increments nightly counter', () => {
  assert.deepEqual(nextNightlyVersion('2.2.5', ['v2.2.5']), {
    version: '2.2.6-nightly.1',
    tag: 'v2.2.6-nightly.1',
    base: '2.2.6',
    nightlyNum: 1,
  })
  assert.deepEqual(nextNightlyVersion('2.2.6-nightly.1', ['v2.2.6-nightly.1', 'v2.2.6-nightly.4']), {
    version: '2.2.6-nightly.5',
    tag: 'v2.2.6-nightly.5',
    base: '2.2.6',
    nightlyNum: 5,
  })
  assert.deepEqual(nextNightlyVersion('2.2.5', [], '2.3.0'), {
    version: '2.3.0-nightly.1',
    tag: 'v2.3.0-nightly.1',
    base: '2.3.0',
    nightlyNum: 1,
  })
})

test('deriveProdVersionFromNightly strips nightly suffix and rejects non-nightly tags', () => {
  assert.deepEqual(deriveProdVersionFromNightly('v2.2.6-nightly.2'), {
    version: '2.2.6',
    tag: 'v2.2.6',
    fromNightly: 'v2.2.6-nightly.2',
  })
  assert.deepEqual(deriveProdVersionFromNightly('v2.2.6-nightly.2', '2.3.0'), {
    version: '2.3.0',
    tag: 'v2.3.0',
    fromNightly: 'v2.2.6-nightly.2',
  })
  assert.throws(() => deriveProdVersionFromNightly('v2.2.6'))
  assert.throws(() => deriveProdVersionFromNightly('v2.2.6-nightly.2', '2.2.6-nightly.3'))
})

test('requiredPlatformAssetCheck detects complete vs missing platform zips', () => {
  const full = requiredPlatformAssetCheck([
    'HandCash-2.2.6-nightly.1-x64-linux.zip',
    'HandCash-2.2.6-nightly.1-arm64-linux.zip',
    'HandCash-2.2.6-nightly.1-arm64-mac.zip',
    'HandCash-2.2.6-nightly.1-x64-win.zip',
  ], '2.2.6-nightly.1')
  assert.equal(full.complete, true)
  assert.deepEqual(full.missing, [])

  const partial = requiredPlatformAssetCheck([
    'HandCash-2.2.6-nightly.1-x64-linux.zip',
  ], '2.2.6-nightly.1')
  assert.equal(partial.complete, false)
  assert.equal(partial.missing.length, 3)
})

test('prependPromotionChangelog adds entry once under # Changelog', () => {
  const initial = '# Changelog\n\n## [2.2.5] - 2026-12-25\n\n- Old\n'
  const updated = prependPromotionChangelog(initial, {
    version: '2.2.6',
    nightlyTag: 'v2.2.6-nightly.1',
    date: '2026-12-27',
  })
  assert.equal(updated.includes('## [2.2.6] - 2026-12-27'), true)
  assert.equal(updated.includes('v2.2.6-nightly.1'), true)
  assert.equal(prependPromotionChangelog(updated, {
    version: '2.2.6',
    nightlyTag: 'v2.2.6-nightly.1',
    date: '2026-12-27',
  }), updated)
})
