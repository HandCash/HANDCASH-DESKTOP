import assert from 'node:assert/strict'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import test from 'node:test'
import { generateSbomAndNotices, verifyNoticeReferences } from './generate-sbom-notices.mjs'

const NL = String.fromCharCode(10)

function makeFixture({ includeV4 = true } = {}) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'handcash-sbom-test-'))
  fs.writeFileSync(path.join(root, 'package.json'), JSON.stringify({
    name: 'handcash-test',
    version: '1.3.723',
    license: 'Open BSV License',
  }))
  const engineDir = path.join(root, 'packages/wallet-engine')
  fs.mkdirSync(path.join(engineDir, 'LICENSES'), { recursive: true })
  fs.writeFileSync(path.join(engineDir, 'package.json'), JSON.stringify({
    name: '@handcash/wallet-engine',
    version: '0.1.0',
    license: 'Open BSV License',
  }))
  fs.writeFileSync(path.join(engineDir, 'LICENSE.txt'), 'Open BSV License Version 6' + NL)
  fs.writeFileSync(path.join(engineDir, 'THIRD_PARTY_NOTICES.md'), [
    'The Open BSV License Version 6 in `LICENSE.txt` applies.',
    '- License text: [v4](./LICENSES/Open-BSV-License-4-wallet-pre-2026.txt)',
  ].join(NL))
  if (includeV4) {
    fs.writeFileSync(path.join(engineDir, 'LICENSES/Open-BSV-License-4-wallet-pre-2026.txt'), 'Open BSV v4 text' + NL)
  }
  fs.mkdirSync(path.join(root, 'node_modules/runtime-lib'), { recursive: true })
  fs.writeFileSync(path.join(root, 'node_modules/runtime-lib/package.json'), JSON.stringify({
    name: 'runtime-lib',
    version: '1.0.0',
    license: 'MIT',
  }))
  fs.writeFileSync(path.join(root, 'node_modules/runtime-lib/LICENSE'), 'MIT License' + NL)
  fs.mkdirSync(path.join(root, 'native-desktop'), { recursive: true })
  const DQ = String.fromCharCode(34)
  fs.writeFileSync(path.join(root, 'native-desktop/Cargo.lock'), [
    '[[package]]',
    'name = ' + DQ + 'serde' + DQ,
    'version = ' + DQ + '1.0.210' + DQ,
    'source = ' + DQ + 'registry+https://github.com/rust-lang/crates.io-index' + DQ,
    'checksum = ' + DQ + 'deadbeef' + DQ,
    '',
  ].join(NL))
  fs.writeFileSync(path.join(root, 'package-lock.json'), JSON.stringify({
    packages: {
      '': { name: 'handcash-test', version: '1.3.723' },
      'node_modules/@handcash/wallet-engine': { resolved: 'packages/wallet-engine', link: true },
      'node_modules/runtime-lib': { version: '1.0.0', license: 'MIT' },
      'node_modules/dev-only': { version: '9.9.9', license: 'MIT', dev: true },
    },
  }))
  return root
}

test('fails closed when packages/wallet-engine/THIRD_PARTY_NOTICES.md references a missing license file', () => {
  const root = makeFixture({ includeV4: false })
  try {
    const check = verifyNoticeReferences(path.join(root, 'packages/wallet-engine'))
    assert.equal(check.ok, false)
    assert.equal(check.missing[0].ref, 'LICENSES/Open-BSV-License-4-wallet-pre-2026.txt')
    assert.throws(() => generateSbomAndNotices({ root, outDir: path.join(root, 'out') }), /Notice-tree integrity check failed/)
  } finally {
    fs.rmSync(root, { recursive: true, force: true })
  }
})

test('generates CycloneDX 1.5 SBOM, consolidated notices, and preserves wallet-engine notice tree', () => {
  const root = makeFixture({ includeV4: true })
  try {
    const outDir = path.join(root, 'out')
    const summary = generateSbomAndNotices({ root, outDir })
    assert.equal(summary.ok, true)
    assert.equal(summary.counts.jsRuntime, 2)
    assert.equal(summary.counts.jsDevExcluded, 1)
    assert.equal(summary.counts.rustCrates, 1)
    const sbom = JSON.parse(fs.readFileSync(path.join(outDir, 'sbom.cdx.json'), 'utf8'))
    assert.equal(sbom.bomFormat, 'CycloneDX')
    assert.equal(sbom.specVersion, '1.5')
    assert.ok(sbom.components.some((c) => c.purl === 'pkg:cargo/serde@1.0.210'))
    assert.ok(sbom.components.some((c) => c.name === 'runtime-lib'))
    assert.ok(!sbom.components.some((c) => c.name === 'dev-only'))
    const notices = fs.readFileSync(path.join(outDir, 'THIRD_PARTY_NOTICES.txt'), 'utf8')
    assert.match(notices, /Open BSV v4 text/)
    assert.match(notices, /MIT License/)
    assert.ok(fs.existsSync(path.join(outDir, 'LICENSES/wallet-engine/LICENSES/Open-BSV-License-4-wallet-pre-2026.txt')))
  } finally {
    fs.rmSync(root, { recursive: true, force: true })
  }
})

test('generates pure-Rust SBOM and notices without package-lock.json or packages/wallet-engine', () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'handcash-sbom-rust-only-'))
  try {
    fs.writeFileSync(path.join(root, 'package.json'), JSON.stringify({
      name: 'handcash-brc100',
      version: '1.3.725',
      license: 'Apache-2.0',
    }))
    fs.mkdirSync(path.join(root, 'native-desktop'), { recursive: true })
    const DQ = String.fromCharCode(34)
    fs.writeFileSync(path.join(root, 'native-desktop/Cargo.lock'), [
      '[[package]]',
      'name = ' + DQ + 'aeon-native' + DQ,
      'version = ' + DQ + '0.2.5' + DQ,
      'source = ' + DQ + 'registry+https://github.com/rust-lang/crates.io-index' + DQ,
      'checksum = ' + DQ + 'abc123' + DQ,
      '',
    ].join(NL))
    const outDir = path.join(root, 'out')
    const summary = generateSbomAndNotices({ root, outDir })
    assert.equal(summary.ok, true)
    assert.equal(summary.counts.jsRuntime, 0)
    assert.equal(summary.counts.rustCrates, 1)
    const sbom = JSON.parse(fs.readFileSync(path.join(outDir, 'sbom.cdx.json'), 'utf8'))
    assert.ok(sbom.components.some((c) => c.purl === 'pkg:cargo/aeon-native@0.2.5'))
    assert.ok(!sbom.metadata.properties.some((p) => p.name === 'handcash:packageLockSha256'))
    assert.ok(fs.existsSync(path.join(outDir, 'THIRD_PARTY_NOTICES.txt')))
  } finally {
    fs.rmSync(root, { recursive: true, force: true })
  }
})

test('generates pure-Rust SBOM and notices without package.json, package-lock.json, or packages/wallet-engine', () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'handcash-sbom-no-pkg-'))
  try {
    fs.writeFileSync(path.join(root, 'VERSION'), '2.0.0' + NL)
    fs.mkdirSync(path.join(root, 'native-desktop'), { recursive: true })
    const DQ = String.fromCharCode(34)
    fs.writeFileSync(path.join(root, 'native-desktop/Cargo.toml'), [
      '[workspace.package]',
      'version = ' + DQ + '0.1.0' + DQ,
      'license = ' + DQ + 'Apache-2.0' + DQ,
      '',
    ].join(NL))
    fs.writeFileSync(path.join(root, 'native-desktop/Cargo.lock'), [
      '[[package]]',
      'name = ' + DQ + 'aeon-native' + DQ,
      'version = ' + DQ + '0.3.10' + DQ,
      'source = ' + DQ + 'registry+https://github.com/rust-lang/crates.io-index' + DQ,
      'checksum = ' + DQ + 'abc123' + DQ,
      '',
    ].join(NL))
    const outDir = path.join(root, 'out')
    const summary = generateSbomAndNotices({ root, outDir })
    assert.equal(summary.ok, true)
    assert.equal(summary.version, '2.0.0')
    assert.equal(summary.counts.jsRuntime, 0)
    assert.equal(summary.counts.rustCrates, 1)
    const sbom = JSON.parse(fs.readFileSync(path.join(outDir, 'sbom.cdx.json'), 'utf8'))
    assert.equal(sbom.metadata.component.version, '2.0.0')
    assert.equal(sbom.metadata.component.licenses[0].license.name, 'Apache-2.0')
    assert.ok(sbom.components.some((c) => c.purl === 'pkg:cargo/aeon-native@0.3.10'))
  } finally {
    fs.rmSync(root, { recursive: true, force: true })
  }
})
