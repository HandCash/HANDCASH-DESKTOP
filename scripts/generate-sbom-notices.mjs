#!/usr/bin/env node
/**
 * Generate and verify built-artifact CycloneDX 1.5 SBOM and consolidated
 * THIRD_PARTY_NOTICES bundle for HandCash Desktop (JS runtime + Rust crates).
 *
 * Usage:
 *   node scripts/generate-sbom-notices.mjs [--root <dir>] [--out <dir>] [--verify-only]
 *
 * Fails closed if any relative license/notice file referenced by
 * packages/wallet-engine/THIRD_PARTY_NOTICES.md is missing.
 */
import crypto from 'node:crypto'
import fs from 'node:fs'
import path from 'node:path'
import { execFileSync } from 'node:child_process'
import { fileURLToPath } from 'node:url'

const defaultRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
const NL = String.fromCharCode(10)
const DQ = String.fromCharCode(34)

function parseArgs(argv) {
  let root = defaultRoot
  let outDir = null
  let verifyOnly = false
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === '--root' && argv[i + 1]) root = path.resolve(argv[++i])
    else if (argv[i] === '--out' && argv[i + 1]) outDir = path.resolve(argv[++i])
    else if (argv[i] === '--verify-only') verifyOnly = true
  }
  if (!outDir) outDir = path.join(root, 'release', 'sbom')
  return { root, outDir, verifyOnly }
}

function sha256(buf) {
  return crypto.createHash('sha256').update(buf).digest('hex')
}

function sha256File(filePath) {
  return sha256(fs.readFileSync(filePath))
}

function isTopLevelNoticeName(name) {
  return /^(licen[cs]e|notice|patents|copying|third.party)/i.test(name)
}

function collectNoticeFiles(dir, prefix = '') {
  if (!fs.existsSync(dir)) return []
  return fs
    .readdirSync(dir, { withFileTypes: true })
    .sort((a, b) => a.name.localeCompare(b.name))
    .flatMap((entry) => {
      if (entry.name.startsWith('.') || entry.isSymbolicLink()) return []
      const rel = prefix ? `${prefix}/${entry.name}` : entry.name
      if (!prefix && !isTopLevelNoticeName(entry.name)) return []
      const full = path.join(dir, entry.name)
      if (entry.isDirectory()) return collectNoticeFiles(full, rel)
      if (!entry.isFile()) return []
      const bytes = fs.readFileSync(full)
      return [{ name: rel, fullPath: full, bytes: bytes.byteLength, sha256: sha256(bytes) }]
    })
}

/**
 * Verify relative references in packages/wallet-engine/THIRD_PARTY_NOTICES.md
 * (both markdown links `./LICENSES/...` and backticked `LICENSE.txt`).
 */
export function verifyNoticeReferences(pkgDir) {
  const noticesPath = path.join(pkgDir, 'THIRD_PARTY_NOTICES.md')
  if (!fs.existsSync(noticesPath)) {
    return { ok: true, checked: [], missing: [] }
  }
  const md = fs.readFileSync(noticesPath, 'utf8')
  const refs = new Set()
  let idx = 0
  while ((idx = md.indexOf('](', idx)) !== -1) {
    const end = md.indexOf(')', idx + 2)
    if (end === -1) break
    const target = md.slice(idx + 2, end).trim()
    idx = end + 1
    if (!target || target.startsWith('http://') || target.startsWith('https://')) continue
    refs.add(target.startsWith('./') ? target.slice(2) : target)
  }
  if (md.includes('`LICENSE.txt`')) refs.add('LICENSE.txt')
  const checked = []
  const missing = []
  const resolvedPkgDir = path.resolve(pkgDir)
  for (const rel of [...refs].sort()) {
    const full = path.resolve(pkgDir, rel)
    if (!full.startsWith(resolvedPkgDir + path.sep) && full !== resolvedPkgDir) {
      missing.push({ ref: rel, reason: 'path-escapes-package' })
      continue
    }
    if (!fs.existsSync(full) || !fs.statSync(full).isFile()) {
      missing.push({ ref: rel, reason: 'missing' })
    } else {
      checked.push({ ref: rel, sha256: sha256File(full) })
    }
  }
  return { ok: missing.length === 0, checked, missing }
}

/** Parse Cargo.lock v3/v4 [[package]] stanzas into crate descriptors. */
export function parseCargoLock(lockPath) {
  if (!fs.existsSync(lockPath)) return []
  const text = fs.readFileSync(lockPath, 'utf8')
  const crates = []
  let cur = null
  for (const rawLine of text.split(NL)) {
    const line = rawLine.trim()
    if (line === '[[package]]') {
      if (cur && cur.name && cur.version) crates.push(cur)
      cur = { name: null, version: null, source: null, checksum: null }
      continue
    }
    if (!cur) continue
    const eq = line.indexOf('=')
    if (eq === -1) continue
    const key = line.slice(0, eq).trim()
    if (key !== 'name' && key !== 'version' && key !== 'source' && key !== 'checksum') continue
    const val = line.slice(eq + 1).trim()
    if (val.startsWith(DQ) && val.endsWith(DQ)) cur[key] = val.slice(1, -1)
  }
  if (cur && cur.name && cur.version) crates.push(cur)
  return crates
}

function gitCommit(root) {
  try {
    return execFileSync('git', ['-C', root, 'rev-parse', 'HEAD'], {
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'ignore'],
    }).trim()
  } catch {
    return 'unknown'
  }
}

function collectBuiltArtifacts(root) {
  const cargoProfile = (process.env.HANDCASH_CARGO_PROFILE || '').trim() || 'release'
  const candidates = [
    { name: 'wallet-engine-bundle', rel: 'packages/wallet-engine/dist/index.mjs' },
    { name: 'renderer-index', rel: 'dist/index.html' },
    { name: 'native-desktop-linux', rel: `native-desktop/target/${cargoProfile}/handcash-desktop` },
    { name: 'native-aeon-linux', rel: `native-desktop/target/${cargoProfile}/handcash-aeon` },
    { name: 'native-shell-linux', rel: `native-desktop/target/${cargoProfile}/handcash-shell` },
    { name: 'native-sidecar-linux', rel: `native-desktop/target/${cargoProfile}/handcash-sidecar` },
  ]
  const found = []
  for (const c of candidates) {
    const full = path.join(root, c.rel)
    if (fs.existsSync(full) && fs.statSync(full).isFile()) {
      const st = fs.statSync(full)
      found.push({
        name: c.name,
        path: c.rel,
        bytes: st.size,
        mtime: st.mtime.toISOString(),
        sha256: sha256File(full),
      })
    }
  }
  return found
}

export function generateSbomAndNotices({ root, outDir, verifyOnly = false }) {
  const pkgJsonPath = path.join(root, 'package.json')
  let rootPkg
  if (fs.existsSync(pkgJsonPath)) {
    rootPkg = JSON.parse(fs.readFileSync(pkgJsonPath, 'utf8'))
  } else {
    const versionFile = path.join(root, 'VERSION')
    const cargoTomlPath = path.join(root, 'native-desktop', 'Cargo.toml')
    const cargoToml = fs.existsSync(cargoTomlPath) ? fs.readFileSync(cargoTomlPath, 'utf8') : ''
    const cargoVersion = cargoToml.match(/^\s*version\s*=\s*"([^"]+)"/m)?.[1]
    const cargoLicense = cargoToml.match(/^\s*license\s*=\s*"([^"]+)"/m)?.[1]
    const version = fs.existsSync(versionFile)
      ? fs.readFileSync(versionFile, 'utf8').trim()
      : cargoVersion || '0.0.0'
    rootPkg = {
      name: 'handcash-desktop',
      version,
      license: cargoLicense || 'Apache-2.0',
    }
  }
  const lockPath = path.join(root, 'package-lock.json')
  const hasJsLock = fs.existsSync(lockPath)
  const lockBytes = hasJsLock ? fs.readFileSync(lockPath) : null
  const lock = lockBytes ? JSON.parse(lockBytes.toString('utf8')) : { packages: {} }

  const engineDir = path.join(root, 'packages/wallet-engine')
  const noticeCheck = verifyNoticeReferences(engineDir)
  if (!noticeCheck.ok) {
    const detail = noticeCheck.missing.map((m) => `${m.ref} (${m.reason})`).join(', ')
    throw new Error(`Notice-tree integrity check failed in packages/wallet-engine: ${detail}`)
  }

  const jsRuntimeComponents = []
  let jsDevExcluded = 0
  const missingRuntimeDirs = []
  const runtimeWithoutNotices = []
  const noticeSections = []

  for (const [location, meta] of Object.entries(lock.packages ?? {})) {
    if (!location) continue
    if (meta.dev) {
      jsDevExcluded++
      continue
    }
    const resolvedDir = meta.link && meta.resolved
      ? path.resolve(root, meta.resolved)
      : path.join(root, location)
    const exists = fs.existsSync(resolvedDir)
    const pkgJsonPath = path.join(resolvedDir, 'package.json')
    const installedPkg = exists && fs.existsSync(pkgJsonPath)
      ? JSON.parse(fs.readFileSync(pkgJsonPath, 'utf8'))
      : null
    const nmIdx = location.lastIndexOf('node_modules/')
    const fallbackName = nmIdx >= 0 ? location.slice(nmIdx + 'node_modules/'.length) : location
    const name = installedPkg?.name || meta.name || fallbackName
    const version = installedPkg?.version || meta.version || 'unknown'
    const license = installedPkg?.license || meta.license || 'UNKNOWN'
    const notices = exists ? collectNoticeFiles(resolvedDir) : []

    if (!exists) {
      if (!meta.optional) missingRuntimeDirs.push({ location, name, version })
      continue
    }
    if (notices.length === 0) {
      runtimeWithoutNotices.push({ location, name, version, license })
    } else {
      for (const n of notices) {
        noticeSections.push({
          component: `${name}@${version}`,
          location,
          file: n.name,
          sha256: n.sha256,
          text: fs.readFileSync(n.fullPath, 'utf8'),
        })
      }
    }

    jsRuntimeComponents.push({
      type: 'library',
      name,
      version,
      purl: `pkg:npm/${name.startsWith('@') ? encodeURIComponent(name).replace('%2F', '/') : name}@${version}`,
      licenses: [{ license: { name: String(license) } }],
      properties: [
        { name: 'handcash:location', value: location },
        { name: 'handcash:noticeCount', value: String(notices.length) },
        ...notices.map((n) => ({ name: `handcash:notice:${n.name}`, value: n.sha256 })),
      ],
    })
  }

  const cargoLockPath = path.join(root, 'native-desktop/Cargo.lock')
  const cargoLockSha256 = fs.existsSync(cargoLockPath) ? sha256File(cargoLockPath) : null
  const rustCrates = parseCargoLock(cargoLockPath)
  const rustComponents = rustCrates.map((c) => ({
    type: 'library',
    name: c.name,
    version: c.version,
    purl: `pkg:cargo/${c.name}@${c.version}`,
    properties: [
      ...(c.source ? [{ name: 'handcash:source', value: c.source }] : []),
      ...(c.checksum ? [{ name: 'handcash:checksum', value: c.checksum }] : []),
    ],
  }))

  const builtArtifacts = collectBuiltArtifacts(root)
  const commit = gitCommit(root)
  const sbom = {
    bomFormat: 'CycloneDX',
    specVersion: '1.5',
    version: 1,
    metadata: {
      timestamp: new Date().toISOString(),
      component: {
        type: 'application',
        name: rootPkg.name,
        version: rootPkg.version,
        licenses: [{ license: { name: String(rootPkg.license || 'UNKNOWN') } }],
      },
      properties: [
        { name: 'handcash:gitCommit', value: commit },
        ...(lockBytes ? [{ name: 'handcash:packageLockSha256', value: sha256(lockBytes) }] : []),
        ...(cargoLockSha256 ? [{ name: 'handcash:cargoLockSha256', value: cargoLockSha256 }] : []),
        { name: 'handcash:scope', value: 'Built-artifact & runtime dependency SBOM (not legal clearance)' },
        ...builtArtifacts.map((a) => ({
          name: `handcash:artifact:${a.name}`,
          value: `${a.path} sha256=${a.sha256} bytes=${a.bytes}`,
        })),
      ],
    },
    components: [...jsRuntimeComponents, ...rustComponents],
  }

  if (!verifyOnly) {
    fs.mkdirSync(outDir, { recursive: true })
    fs.writeFileSync(path.join(outDir, 'sbom.cdx.json'), JSON.stringify(sbom, null, 2) + NL)

    const header = [
      `HandCash Desktop ${rootPkg.version} — Third-Party Software Notices`,
      `Generated from git commit ${commit}`,
      `Runtime JS components: ${jsRuntimeComponents.length} (dev-only excluded: ${jsDevExcluded})`,
      `Rust workspace crates (Cargo.lock): ${rustComponents.length}`,
      'Note: Retaining upstream notices is required for attribution compliance; it is not legal clearance.',
      '',
    ].join(NL)
    const body = noticeSections
      .map((s) => [
        '================================================================================',
        `Component: ${s.component} (${s.location})`,
        `File: ${s.file}`,
        `SHA-256: ${s.sha256}`,
        '--------------------------------------------------------------------------------',
        s.text.trimEnd(),
        '',
      ].join(NL))
      .join(NL)
    fs.writeFileSync(path.join(outDir, 'THIRD_PARTY_NOTICES.txt'), header + body)

    if (fs.existsSync(engineDir)) {
      const destEngine = path.join(outDir, 'LICENSES', 'wallet-engine')
      fs.mkdirSync(destEngine, { recursive: true })
      for (const rel of ['LICENSE.txt', 'LICENSE.upstream.txt', 'THIRD_PARTY_NOTICES.md']) {
        const src = path.join(engineDir, rel)
        if (fs.existsSync(src)) fs.copyFileSync(src, path.join(destEngine, rel))
      }
      const srcLicDir = path.join(engineDir, 'LICENSES')
      if (fs.existsSync(srcLicDir)) {
        const destLicDir = path.join(destEngine, 'LICENSES')
        fs.mkdirSync(destLicDir, { recursive: true })
        for (const f of fs.readdirSync(srcLicDir)) {
          if (f.startsWith('.')) continue
          const srcF = path.join(srcLicDir, f)
          if (fs.statSync(srcF).isFile()) fs.copyFileSync(srcF, path.join(destLicDir, f))
        }
      }
    }
  }

  return {
    ok: true,
    version: rootPkg.version,
    gitCommit: commit,
    outDir: verifyOnly ? null : outDir,
    walletEngineNoticeCheck: noticeCheck,
    counts: {
      jsRuntime: jsRuntimeComponents.length,
      jsDevExcluded,
      missingNonOptionalRuntimeDirs: missingRuntimeDirs.length,
      runtimeWithoutNotices: runtimeWithoutNotices.length,
      noticeFilesBundled: noticeSections.length,
      rustCrates: rustComponents.length,
      builtArtifactsHashed: builtArtifacts.length,
    },
    builtArtifacts,
    missingRuntimeDirs,
    runtimeWithoutNotices,
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const opts = parseArgs(process.argv.slice(2))
  const summary = generateSbomAndNotices(opts)
  process.stdout.write(JSON.stringify(summary, null, 2) + NL)
}
