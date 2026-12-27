#!/usr/bin/env node
/**
 * HandCash Desktop release-channel manager: cut nightly, sign via BRC-100, and promote nightly to prod.
 *
 * Private signing keys NEVER leave HandCash Desktop or enter GitHub Actions secrets.
 *
 * Usage:
 *   node scripts/release-channel.mjs status
 *   node scripts/release-channel.mjs cut-nightly [--base 2.2.6] [--push] [--dry-run]
 *   node scripts/release-channel.mjs sign <tag> [--wait] [--timeout 1800] [--pubkey 03...] [--allow-partial] [--dry-run]
 *   node scripts/release-channel.mjs promote <nightly-tag> [--version 2.2.6] [--push] [--sign] [--allow-unsigned] [--dry-run]
 */
import { execFileSync } from 'node:child_process'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import {
  DEFAULT_RELEASE_SIGNING_PUBLIC_KEY_HEX,
  DEFAULT_REPO,
  RELEASE_MANIFEST_ASSET,
  RELEASE_MANIFEST_SIG_ASSET,
  buildReleaseManifest,
  parseSigningPublicKeyHex,
  serializeManifest,
  signReleaseManifestViaBridge,
  uploadReleaseAssetsWithGh,
  verifySignedManifest,
} from './sign-release-manifest.mjs'

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
const RELEASE_WORKFLOWS = ['release-linux.yml', 'release-mac.yml', 'release-windows.yml']

export function parseReleaseTag(rawTag) {
  if (typeof rawTag !== 'string' || !rawTag.trim()) {
    throw new Error('Missing release tag (e.g. v2.2.6-nightly.1 or v2.2.6)')
  }
  const trimmed = rawTag.trim()
  const version = trimmed.startsWith('v') ? trimmed.slice(1) : trimmed
  const m = /^([0-9]+)[.]([0-9]+)[.]([0-9]+)(?:-nightly[.]([0-9]+))?$/.exec(version)
  if (!m) {
    throw new Error(`Invalid release tag: ${rawTag} (expected vX.Y.Z or vX.Y.Z-nightly.N)`)
  }
  const major = Number(m[1])
  const minor = Number(m[2])
  const patch = Number(m[3])
  const nightlyNum = m[4] !== undefined ? Number(m[4]) : null
  if (nightlyNum !== null && nightlyNum < 1) {
    throw new Error(`Nightly number must be >= 1: ${rawTag}`)
  }
  return {
    tag: `v${version}`,
    version,
    core: `${major}.${minor}.${patch}`,
    major,
    minor,
    patch,
    isNightly: nightlyNum !== null,
    nightlyNum,
  }
}

export function nextNightlyVersion(currentVersion, existingTags = [], baseOverride = null) {
  let base
  let currentNightly = 0
  if (baseOverride) {
    const clean = String(baseOverride).trim().replace(/^v/, '')
    if (!/^[0-9]+[.][0-9]+[.][0-9]+$/.test(clean)) {
      throw new Error(`Invalid --base version: ${baseOverride} (expected X.Y.Z)`)
    }
    base = clean
  } else {
    const cur = parseReleaseTag(currentVersion)
    if (cur.isNightly) {
      base = cur.core
      currentNightly = cur.nightlyNum
    } else {
      base = `${cur.major}.${cur.minor}.${cur.patch + 1}`
    }
  }
  let maxN = currentNightly
  const prefix = `v${base}-nightly.`
  for (const raw of existingTags) {
    const t = String(raw).trim()
    if (!t.startsWith(prefix)) continue
    const n = Number(t.slice(prefix.length))
    if (Number.isInteger(n) && n > maxN) maxN = n
  }
  const nextN = maxN + 1
  const version = `${base}-nightly.${nextN}`
  return { version, tag: `v${version}`, base, nightlyNum: nextN }
}

export function deriveProdVersionFromNightly(nightlyTag, explicitVersion = null) {
  const parsed = parseReleaseTag(nightlyTag)
  if (!parsed.isNightly) {
    throw new Error(`Expected a nightly tag (vX.Y.Z-nightly.N), got: ${nightlyTag}`)
  }
  if (explicitVersion) {
    const prod = parseReleaseTag(explicitVersion)
    if (prod.isNightly) {
      throw new Error(`Production --version must not be a nightly prerelease: ${explicitVersion}`)
    }
    return { version: prod.version, tag: prod.tag, fromNightly: parsed.tag }
  }
  return { version: parsed.core, tag: `v${parsed.core}`, fromNightly: parsed.tag }
}

export function requiredPlatformAssetCheck(assetNames, version) {
  const names = new Set(assetNames)
  const expected = [
    `HandCash-${version}-x64-linux.zip`,
    `HandCash-${version}-arm64-linux.zip`,
    `HandCash-${version}-arm64-mac.zip`,
    `HandCash-${version}-x64-win.zip`,
  ]
  const present = expected.filter((n) => names.has(n))
  const missing = expected.filter((n) => !names.has(n))
  return { expected, present, missing, complete: missing.length === 0 }
}

export function prependPromotionChangelog(existing, { version, nightlyTag, date }) {
  const day = date || new Date().toISOString().slice(0, 10)
  const heading = `## [${version}] - ${day}`
  if (existing && existing.includes(`## [${version}]`)) {
    return existing
  }
  const block = `${heading}

### Changed

- Promoted verified nightly build ${nightlyTag} to production (${version}).

`
  if (!existing || !existing.trim()) {
    return `# Changelog

${block}`
  }
  if (existing.startsWith('# Changelog\n\n')) {
    return existing.replace('# Changelog\n\n', `# Changelog\n\n${block}`)
  }
  if (existing.startsWith('# Changelog\n')) {
    return existing.replace('# Changelog\n', `# Changelog\n\n${block}`)
  }
  return `# Changelog

${block}${existing}`
}

function run(cmd, args, opts = {}) {
  return execFileSync(cmd, args, {
    cwd: opts.cwd || ROOT,
    encoding: 'utf8',
    stdio: opts.inherit ? 'inherit' : ['ignore', 'pipe', 'pipe'],
  })
}

function git(args, opts = {}) {
  return (run('git', args, opts) || '').trim()
}

function gh(args, opts = {}) {
  return (run('gh', args, opts) || '').trim()
}

function resolveMainBranch() {
  for (const name of ['master', 'main']) {
    try {
      git(['show-ref', '--verify', '--quiet', `refs/heads/${name}`])
      return name
    } catch {
      // try next
    }
  }
  throw new Error('Neither master nor main branch exists locally.')
}

function ensureCleanTree(dryRun) {
  const status = git(['status', '--porcelain'])
  if (status && !dryRun) {
    throw new Error('Working tree is not clean. Commit or stash changes first.')
  }
}

function readVersionFile() {
  return fs.readFileSync(path.join(ROOT, 'VERSION'), 'utf8').trim()
}

function listAllTags() {
  const out = git(['tag', '-l'])
  return out ? out.split('\n').map((s) => s.trim()).filter(Boolean) : []
}

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms))
}

async function waitForReleaseWorkflows(tag, { repo = DEFAULT_REPO, timeoutSec = 1800 } = {}) {
  const deadline = Date.now() + timeoutSec * 1000
  console.log(`Waiting for release workflows on ${tag} (timeout ${timeoutSec}s)...`)
  while (Date.now() < deadline) {
    const runsJson = gh([
      'run', 'list',
      '--repo', repo,
      '--limit', '30',
      '--json', 'databaseId,workflowName,headBranch,status,conclusion,url',
    ])
    const runs = JSON.parse(runsJson || '[]').filter((r) => r.headBranch === tag)
    const byName = new Map()
    for (const r of runs) {
      if (!byName.has(r.workflowName)) byName.set(r.workflowName, r)
    }
    const tracked = Array.from(byName.values())
    const failed = tracked.filter((r) => r.status === 'completed' && r.conclusion !== 'success')
    if (failed.length > 0) {
      const summary = failed.map((r) => `${r.workflowName}=${r.conclusion} (${r.url})`).join(', ')
      throw new Error(`Release workflow failed for ${tag}: ${summary}`)
    }
    const allDone = tracked.length >= RELEASE_WORKFLOWS.length && tracked.every((r) => r.status === 'completed')
    if (allDone) {
      console.log(`All ${tracked.length} release workflows succeeded for ${tag}.`)
      return tracked
    }
    const states = tracked.map((r) => `${r.workflowName}:${r.status}`).join(', ') || 'waiting for runs to appear'
    console.log(`  [${new Date().toISOString().slice(11, 19)}] ${states}`)
    await sleep(15_000)
  }
  throw new Error(`Timed out waiting for release workflows on ${tag} after ${timeoutSec}s`)
}

function fetchReleaseAssetsJson(tag, repo = DEFAULT_REPO) {
  const raw = gh(['release', 'view', tag, '--repo', repo, '--json', 'tagName,isPrerelease,isDraft,assets,targetCommitish'])
  return JSON.parse(raw)
}

async function cmdStatus(opts) {
  const repo = opts.repo || DEFAULT_REPO
  const branch = git(['branch', '--show-current'])
  const version = readVersionFile()
  const releases = JSON.parse(
    gh(['release', 'list', '--repo', repo, '--limit', '10', '--json', 'tagName,isPrerelease,isDraft,createdAt']) || '[]',
  )
  const latestNightly = releases.find((r) => r.tagName.includes('-nightly.')) || null
  const latestProd = releases.find((r) => !r.tagName.includes('-nightly.')) || null
  const inspect = (rel) => {
    if (!rel) return null
    const detail = fetchReleaseAssetsJson(rel.tagName, repo)
    const names = (detail.assets || []).map((a) => a.name)
    return {
      tag: detail.tagName,
      prerelease: detail.isPrerelease,
      signed: names.includes(RELEASE_MANIFEST_ASSET) && names.includes(RELEASE_MANIFEST_SIG_ASSET),
      zips: names.filter((n) => n.endsWith('.zip')),
    }
  }
  console.log(JSON.stringify({
    branch,
    version,
    pinnedSigningKey: DEFAULT_RELEASE_SIGNING_PUBLIC_KEY_HEX,
    latestNightly: inspect(latestNightly),
    latestProd: inspect(latestProd),
  }, null, 2))
}

async function cmdCutNightly(opts) {
  ensureCleanTree(opts.dryRun)
  const branch = git(['branch', '--show-current'])
  if (branch === 'master' || branch === 'main') {
    throw new Error(`Refusing to cut a nightly release from ${branch}. Switch to nightly first.`)
  }
  const currentVersion = readVersionFile()
  const next = nextNightlyVersion(currentVersion, listAllTags(), opts.base)
  if (listAllTags().includes(next.tag)) {
    throw new Error(`Tag ${next.tag} already exists.`)
  }
  console.log(`Nightly release: ${currentVersion} -> ${next.version} (tag ${next.tag}, branch ${branch})`)
  if (opts.dryRun) {
    console.log('[dry-run] Would update VERSION, commit, tag, and push nightly + tag (never master).')
    return
  }
  fs.writeFileSync(path.join(ROOT, 'VERSION'), `${next.version}
`, 'utf8')
  git(['add', 'VERSION'])
  git(['commit', '-m', `chore(nightly): ${next.tag}`])
  git(['tag', '-a', next.tag, '-m', `HandCash Desktop Nightly ${next.version}`])
  if (opts.push) {
    git(['push', 'origin', 'HEAD:refs/heads/nightly'], { inherit: true })
    git(['push', 'origin', next.tag], { inherit: true })
    console.log(`Pushed nightly and ${next.tag}. Sign once CI finishes:
  node scripts/release-channel.mjs sign ${next.tag} --wait`)
  } else {
    console.log(`Created ${next.tag} locally. Push with:
  git push origin HEAD:refs/heads/nightly && git push origin ${next.tag}`)
  }
}

async function cmdSign(opts) {
  const rawTag = opts.positional[0] || opts.tag
  const parsed = parseReleaseTag(rawTag)
  const repo = opts.repo || DEFAULT_REPO
  const expectedPubKey = parseSigningPublicKeyHex(opts.pubkey || DEFAULT_RELEASE_SIGNING_PUBLIC_KEY_HEX)
  if (opts.wait) {
    await waitForReleaseWorkflows(parsed.tag, { repo, timeoutSec: opts.timeout || 1800 })
  }
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), `handcash-sign-${parsed.tag}-`))
  try {
    gh(['release', 'download', parsed.tag, '--repo', repo, '--pattern', `HandCash-${parsed.version}-*.zip`, '--dir', tmpDir], { inherit: true })
    const zipFiles = fs.readdirSync(tmpDir)
      .filter((f) => f.endsWith('.zip'))
      .sort()
      .map((f) => path.join(tmpDir, f))
    if (zipFiles.length === 0) {
      throw new Error(`No HandCash-${parsed.version}-*.zip assets found on release ${parsed.tag}`)
    }
    const check = requiredPlatformAssetCheck(zipFiles.map((f) => path.basename(f)), parsed.version)
    if (!check.complete && !opts.allowPartial) {
      throw new Error(`Missing platform archives on ${parsed.tag}: ${check.missing.join(', ')} (pass --allow-partial to override)`)
    }
    const manifest = buildReleaseManifest({ tag: parsed.tag, version: parsed.version, artifactPaths: zipFiles })
    const manifestBytes = serializeManifest(manifest)
    const manifestPath = path.join(tmpDir, RELEASE_MANIFEST_ASSET)
    const sigPath = path.join(tmpDir, RELEASE_MANIFEST_SIG_ASSET)
    fs.writeFileSync(manifestPath, manifestBytes)
    if (opts.dryRun) {
      console.log(JSON.stringify({ dryRun: true, tag: parsed.tag, manifest, expectedPubKey }, null, 2))
      return
    }
    const signed = await signReleaseManifestViaBridge(manifestBytes, {
      bridgeUrl: opts.bridgeUrl,
      expectedSigner: expectedPubKey,
    })
    fs.writeFileSync(sigPath, `${signed.signatureHex}
`, 'utf8')
    const verified = verifySignedManifest(manifestBytes, `${signed.signatureHex}
`, expectedPubKey, {
      expectedTag: parsed.tag,
      expectedVersion: parsed.version,
    })
    uploadReleaseAssetsWithGh({ tag: parsed.tag, manifestPath, sigPath, repo })
    console.log(JSON.stringify({
      tag: parsed.tag,
      version: parsed.version,
      signingKey: signed.signingKey,
      artifacts: Object.keys(manifest.artifacts),
      verified,
      uploaded: true,
    }, null, 2))
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true })
  }
}

function verifyNightlyReleaseOnGitHub(nightlyTag, { repo = DEFAULT_REPO, pubkey = DEFAULT_RELEASE_SIGNING_PUBLIC_KEY_HEX } = {}) {
  const parsed = parseReleaseTag(nightlyTag)
  const expectedPubKey = parseSigningPublicKeyHex(pubkey)
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), `handcash-verify-${parsed.tag}-`))
  try {
    gh(['release', 'download', parsed.tag, '--repo', repo, '--pattern', RELEASE_MANIFEST_ASSET, '--dir', tmpDir])
    gh(['release', 'download', parsed.tag, '--repo', repo, '--pattern', RELEASE_MANIFEST_SIG_ASSET, '--dir', tmpDir])
    const manifestBytes = fs.readFileSync(path.join(tmpDir, RELEASE_MANIFEST_ASSET))
    const sigBytes = fs.readFileSync(path.join(tmpDir, RELEASE_MANIFEST_SIG_ASSET))
    return verifySignedManifest(manifestBytes, sigBytes, expectedPubKey, {
      expectedTag: parsed.tag,
      expectedVersion: parsed.version,
    })
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true })
  }
}

async function cmdPromote(opts) {
  ensureCleanTree(opts.dryRun)
  const nightlyTag = opts.positional[0] || opts.tag
  const prod = deriveProdVersionFromNightly(nightlyTag, opts.version)
  const repo = opts.repo || DEFAULT_REPO
  const pubkey = opts.pubkey || DEFAULT_RELEASE_SIGNING_PUBLIC_KEY_HEX

  if (listAllTags().includes(prod.tag)) {
    throw new Error(`Production tag ${prod.tag} already exists.`)
  }
  if (!listAllTags().includes(prod.fromNightly)) {
    git(['fetch', 'origin', 'tag', prod.fromNightly])
  }

  let nightlyVerification = null
  if (!opts.allowUnsigned) {
    nightlyVerification = verifyNightlyReleaseOnGitHub(prod.fromNightly, { repo, pubkey })
    console.log(`Verified signed nightly ${prod.fromNightly} (${nightlyVerification.artifactCount} artifacts, key ${nightlyVerification.publicKey.slice(0, 12)}...).`)
  } else {
    console.warn(`Warning: promoting ${prod.fromNightly} without verifying its signed manifest (--allow-unsigned).`)
  }

  if (opts.dryRun) {
    console.log(JSON.stringify({
      dryRun: true,
      promoteFrom: prod.fromNightly,
      prodTag: prod.tag,
      prodVersion: prod.version,
      nightlyVerification,
    }, null, 2))
    return
  }

  const mainBranch = resolveMainBranch()
  git(['checkout', mainBranch])
  git(['merge', '--no-edit', prod.fromNightly])
  fs.writeFileSync(path.join(ROOT, 'VERSION'), `${prod.version}
`, 'utf8')
  const changelogPath = path.join(ROOT, 'CHANGELOG.md')
  const existingLog = fs.existsSync(changelogPath) ? fs.readFileSync(changelogPath, 'utf8') : ''
  fs.writeFileSync(
    changelogPath,
    prependPromotionChangelog(existingLog, { version: prod.version, nightlyTag: prod.fromNightly }),
    'utf8',
  )
  git(['add', 'VERSION', 'CHANGELOG.md'])
  git(['commit', '-m', `chore(release): ${prod.tag} (promoted from ${prod.fromNightly})`])
  git(['tag', '-a', prod.tag, '-m', `HandCash Desktop ${prod.version} (promoted from ${prod.fromNightly})`])
  git(['branch', '-f', 'nightly', mainBranch])

  console.log(`Promoted ${prod.fromNightly} -> ${mainBranch} at ${prod.tag} and aligned nightly.`)
  if (opts.push) {
    git(['push', 'origin', mainBranch, 'nightly', prod.tag], { inherit: true })
    if (opts.sign) {
      await cmdSign({ ...opts, positional: [prod.tag], wait: true })
    } else {
      console.log(`Pushed ${mainBranch}, nightly, and ${prod.tag}. Sign once CI finishes:
  node scripts/release-channel.mjs sign ${prod.tag} --wait`)
    }
  } else {
    console.log(`Push when ready:
  git push origin ${mainBranch} nightly ${prod.tag}`)
  }
}

function parseCliArgs(argv) {
  const [cmd, ...rest] = argv
  const opts = { positional: [] }
  for (let i = 0; i < rest.length; i += 1) {
    const flag = rest[i]
    const next = () => {
      if (i + 1 >= rest.length) throw new Error(`Missing value for ${flag}`)
      i += 1
      return rest[i]
    }
    switch (flag) {
      case '--base': opts.base = next(); break
      case '--version': opts.version = next(); break
      case '--tag': opts.tag = next(); break
      case '--repo': opts.repo = next(); break
      case '--pubkey': opts.pubkey = next(); break
      case '--bridge': opts.bridgeUrl = next(); break
      case '--timeout': opts.timeout = Number(next()); break
      case '--push': opts.push = true; break
      case '--sign': opts.sign = true; break
      case '--wait': opts.wait = true; break
      case '--allow-partial': opts.allowPartial = true; break
      case '--allow-unsigned': opts.allowUnsigned = true; break
      case '--dry-run': opts.dryRun = true; break
      case '-h': case '--help': opts.help = true; break
      default:
        if (flag.startsWith('--')) throw new Error(`Unknown option: ${flag}`)
        opts.positional.push(flag)
        break
    }
  }
  return { cmd, opts }
}

function printUsage() {
  console.log([
    'HandCash Desktop Release Channel (nightly -> BRC-100 sign -> prod promotion)',
    '',
    'Commands:',
    '  status                                   Show latest nightly/prod releases and signature status',
    '  cut-nightly [--base X.Y.Z] [--push]      Bump VERSION to X.Y.Z-nightly.N, tag, optionally push nightly',
    '  sign <tag> [--wait] [--allow-partial]    Download tag zips, build manifest, sign via BRC-100, upload',
    '  promote <nightly-tag> [--push] [--sign]  Verify signed nightly, merge into master, tag prod, optionally push+sign',
    '',
    'Flags:',
    '  --dry-run         Preview actions without mutating git or GitHub Releases',
    '  --pubkey <hex>    Override pinned secp256k1 release signing public key',
    '  --bridge <url>    Override HandCash Desktop BRC-100 bridge URL (default: http://127.0.0.1:3321)',
    '  --allow-unsigned  Allow promoting a nightly tag without a verified manifest signature',
  ].join('\n'))
}

async function main() {
  const { cmd, opts } = parseCliArgs(process.argv.slice(2))
  if (!cmd || opts.help || cmd === 'help') {
    printUsage()
    return
  }
  if (cmd === 'status') return cmdStatus(opts)
  if (cmd === 'cut-nightly') return cmdCutNightly(opts)
  if (cmd === 'sign') return cmdSign(opts)
  if (cmd === 'promote') return cmdPromote(opts)
  throw new Error(`Unknown command: ${cmd}`)
}

const isMain = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)
if (isMain) {
  main().catch((err) => {
    console.error(err instanceof Error ? err.message : String(err))
    process.exit(1)
  })
}
