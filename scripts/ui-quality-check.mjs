#!/usr/bin/env node
/**
 * Lightweight programmatic UI quality check harness for HANDCASH-DESKTOP.
 *
 * Reads `.state.json` layout snapshots and `.png` renders produced by
 * `handcash-rsi` (e.g. `.alignity/renders-screens/`) and runs:
 *   1. Layout & style assertions across desktop (1120px) and mobile (420px)
 *      in dark and light themes (overlaps, clipping, occlusions, overflows,
 *      collapsed/zero-size controls, misalignments, component/button issues,
 *      visual/contrast issues, rect bounds, landmark containment, theme luma).
 *   2. Zero-dependency golden screenshot diff check (PNG inflate + pixel delta)
 *      to flag unintended visual regressions.
 *
 * Usage:
 *   node scripts/ui-quality-check.mjs [options]
 *
 * Options:
 *   --dir <path>            Render directory (default: .alignity/renders-screens)
 *   --baseline <path>       Golden PNG baseline directory (default: .alignity/golden-screens)
 *   --update-golden         Copy current PNGs into --baseline and exit
 *   --widths <list>         Comma-separated widths (default: 1120,420)
 *   --themes <list>         Comma-separated themes (default: dark,light)
 *   --threshold <n>         Per-channel pixel diff tolerance 0-255 (default: 8)
 *   --max-diff-pct <n>      Max allowed % of differing pixels (default: 0.5)
 *   --strict-coverage       Fail if any fixture is missing a width×theme shot
 *   --skip-diff             Skip golden screenshot diff even if baseline exists
 *   --json                  Emit machine-readable JSON report to stdout
 */
import fs from 'node:fs'
import path from 'node:path'
import zlib from 'node:zlib'
import { fileURLToPath } from 'node:url'

const LAYOUT_ISSUE_KEYS = [
  'overlaps',
  'clipping',
  'occlusions',
  'overflows',
  'collapsed',
  'misalignments',
  'component_issues',
  'nav_errors',
  'visual_issues',
]

export function parseArgs(argv) {
  const opts = {
    dir: '.alignity/renders-screens',
    baseline: '.alignity/golden-screens',
    updateGolden: false,
    widths: [1120, 420],
    themes: ['dark', 'light'],
    threshold: 8,
    maxDiffPct: 0.5,
    strictCoverage: false,
    skipDiff: false,
    json: false,
  }
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i]
    if (a === '--dir' && argv[i + 1]) opts.dir = argv[++i]
    else if (a === '--baseline' && argv[i + 1]) opts.baseline = argv[++i]
    else if (a === '--update-golden') opts.updateGolden = true
    else if (a === '--widths' && argv[i + 1]) {
      opts.widths = argv[++i].split(',').map((s) => Number(s.trim())).filter(Number.isFinite)
    } else if (a === '--themes' && argv[i + 1]) {
      opts.themes = argv[++i].split(',').map((s) => s.trim()).filter(Boolean)
    } else if (a === '--threshold' && argv[i + 1]) opts.threshold = Number(argv[++i])
    else if (a === '--max-diff-pct' && argv[i + 1]) opts.maxDiffPct = Number(argv[++i])
    else if (a === '--strict-coverage') opts.strictCoverage = true
    else if (a === '--skip-diff') opts.skipDiff = true
    else if (a === '--json') opts.json = true
  }
  return opts
}

function rectsOverlap(a, b, tolerance = 1) {
  return (
    a.x + a.width - tolerance > b.x &&
    b.x + b.width - tolerance > a.x &&
    a.y + a.height - tolerance > b.y &&
    b.y + b.height - tolerance > a.y
  )
}

function rectContains(outer, inner, tolerance = 2) {
  return (
    inner.x >= outer.x - tolerance &&
    inner.y >= outer.y - tolerance &&
    inner.x + inner.width <= outer.x + outer.width + tolerance &&
    inner.y + inner.height <= outer.y + outer.height + tolerance
  )
}

function isValidRect(r) {
  return (
    r &&
    typeof r === 'object' &&
    typeof r.x === 'number' &&
    typeof r.y === 'number' &&
    typeof r.width === 'number' &&
    typeof r.height === 'number' &&
    r.width > 0 &&
    r.height > 0
  )
}

function checkTileIconCentering(tile, icon, label, centerTolerance = 4) {
  const tileCx = tile.x + tile.width / 2
  const tileCy = tile.y + tile.height / 2
  const iconCx = icon.x + icon.width / 2
  const iconCy = icon.y + icon.height / 2
  const dx = Math.abs(iconCx - tileCx)
  const dy = Math.abs(iconCy - tileCy)
  if (dx > centerTolerance || dy > centerTolerance) {
    const leftGap = icon.x - tile.x
    const rightGap = tile.x + tile.width - (icon.x + icon.width)
    return `${label} icon is off-center (dx=${dx.toFixed(1)}px, dy=${dy.toFixed(1)}px, leftGap=${leftGap.toFixed(1)}px, rightGap=${rightGap.toFixed(1)}px)`
  }
  return null
}

/**
 * Evaluate layout, geometry, and theme/contrast assertions for a single `.state.json`.
 */
export function checkStateSnapshot(state, fileName) {
  const issues = []
  const declared = state?.declared ?? {}
  const layout = state?.layout ?? {}
  const width = Number(declared.width ?? 0)
  const height = Number(declared.height ?? 0)
  const theme = String(declared.theme ?? 'unknown')

  for (const key of LAYOUT_ISSUE_KEYS) {
    const entries = Array.isArray(layout[key]) ? layout[key] : []
    for (const item of entries) {
      issues.push({
        file: fileName,
        fixture: declared.fixture ?? fileName,
        theme,
        width,
        kind: key,
        detail: typeof item === 'string' ? item : JSON.stringify(item),
      })
    }
  }

  const rects = layout.rects && typeof layout.rects === 'object' ? layout.rects : {}
  for (const [name, r] of Object.entries(rects)) {
    if (!r || typeof r !== 'object') continue
    if (r.width <= 0 || r.height <= 0) {
      issues.push({
        file: fileName,
        fixture: declared.fixture ?? fileName,
        theme,
        width,
        kind: 'zero_size_rect',
        detail: `${name} has non-positive size ${r.width}x${r.height}`,
      })
      continue
    }
    if (width > 0 && (r.x < -1 || r.x + r.width > width + 1)) {
      issues.push({
        file: fileName,
        fixture: declared.fixture ?? fileName,
        theme,
        width,
        kind: 'rect_overflow',
        detail: `${name} horizontally outside viewport (${r.x}..${r.x + r.width} vs ${width})`,
      })
    }
    if (height > 0 && r.y < -1) {
      issues.push({
        file: fileName,
        fixture: declared.fixture ?? fileName,
        theme,
        width,
        kind: 'rect_overflow',
        detail: `${name} starts above viewport (y=${r.y})`,
      })
    }
  }

  if (rects.status_pill && rects.status_pill_label) {
    if (!rectContains(rects.status_pill, rects.status_pill_label)) {
      issues.push({
        file: fileName,
        fixture: declared.fixture ?? fileName,
        theme,
        width,
        kind: 'clipped_label',
        detail: `status_pill_label extends outside status_pill`,
      })
    }
  }

  if (rects.status_pill && rects.wallet_balance && rectsOverlap(rects.status_pill, rects.wallet_balance)) {
    issues.push({
      file: fileName,
      fixture: declared.fixture ?? fileName,
      theme,
      width,
      kind: 'landmark_overlap',
      detail: `status_pill overlaps wallet_balance`,
    })
  }

  if (
    width >= 900 &&
    rects.wallet_nav_stage &&
    rects.bsv_carousel &&
    rectsOverlap(rects.wallet_nav_stage, rects.bsv_carousel)
  ) {
    issues.push({
      file: fileName,
      fixture: declared.fixture ?? fileName,
      theme,
      width,
      kind: 'landmark_overlap',
      detail: `wallet_nav_stage overlaps bsv_carousel`,
    })
  }

  // Contrast / theme luma sanity when renderer emits border_luma.
  if (typeof layout.border_luma === 'number' && Number.isFinite(layout.border_luma)) {
    if (theme === 'dark' && layout.border_luma > 180) {
      issues.push({
        file: fileName,
        fixture: declared.fixture ?? fileName,
        theme,
        width,
        kind: 'contrast_theme',
        detail: `dark theme border_luma unexpectedly bright (${layout.border_luma.toFixed(1)})`,
      })
    } else if (theme === 'light' && layout.border_luma < 80) {
      issues.push({
        file: fileName,
        fixture: declared.fixture ?? fileName,
        theme,
        width,
        kind: 'contrast_theme',
        detail: `light theme border_luma unexpectedly dark (${layout.border_luma.toFixed(1)})`,
      })
    }
  }

  // (1) Collapsed tile icon centering (square collapsed tiles must center icon/avatar).
  const collapsedTiles = Array.isArray(layout.collapsed_tiles) ? layout.collapsed_tiles : []
  for (const entry of collapsedTiles) {
    if (!entry || !isValidRect(entry.tile) || !isValidRect(entry.icon)) continue
    const msg = checkTileIconCentering(entry.tile, entry.icon, entry.id ?? 'collapsed_tile')
    if (msg) {
      issues.push({
        file: fileName,
        fixture: declared.fixture ?? fileName,
        theme,
        width,
        kind: 'tile_icon_off_center',
        detail: msg,
      })
    }
  }
  for (const [name, tileRect] of Object.entries(rects)) {
    if (!isValidRect(tileRect) || !/collapsed.*tile|tile.*collapsed/i.test(name)) continue
    if (/_(icon|avatar)$/i.test(name)) continue
    const iconRect = rects[`${name}_icon`] ?? rects[`${name}_avatar`]
    if (!isValidRect(iconRect)) continue
    const msg = checkTileIconCentering(tileRect, iconRect, name)
    if (msg) {
      issues.push({
        file: fileName,
        fixture: declared.fixture ?? fileName,
        theme,
        width,
        kind: 'tile_icon_off_center',
        detail: msg,
      })
    }
  }

  // (2) Excessive vertical spacing / loose density inside expand details panels.
  const detailsPanels = Array.isArray(layout.details_panels) ? layout.details_panels : []
  for (const panel of detailsPanels) {
    if (!panel || !Array.isArray(panel.rows) || panel.rows.length < 2) continue
    const maxGap = typeof panel.max_row_gap === 'number' ? panel.max_row_gap : 28
    const sorted = panel.rows.filter(isValidRect).sort((a, b) => a.y - b.y)
    for (let i = 1; i < sorted.length; i++) {
      const gap = sorted[i].y - (sorted[i - 1].y + sorted[i - 1].height)
      if (gap > maxGap) {
        issues.push({
          file: fileName,
          fixture: declared.fixture ?? fileName,
          theme,
          width,
          kind: 'excessive_vertical_spacing',
          detail: `${panel.name ?? 'details_panel'} row gap ${gap.toFixed(1)}px exceeds ${maxGap}px`,
        })
      }
    }
  }
  if (isValidRect(rects.expand_details) && isValidRect(rects.expand_details_content)) {
    const panelH = rects.expand_details.height
    const contentH = rects.expand_details_content.height
    if (panelH >= 160 && contentH / panelH < 0.45) {
      issues.push({
        file: fileName,
        fixture: declared.fixture ?? fileName,
        theme,
        width,
        kind: 'excessive_vertical_spacing',
        detail: `expand_details_content uses only ${((contentH / panelH) * 100).toFixed(0)}% of expand_details height (${contentH}px / ${panelH}px)`,
      })
    }
  }

  // (4) Truncated titles in top bars/headers.
  const truncatedTitles = Array.isArray(layout.truncated_titles) ? layout.truncated_titles : []
  for (const item of truncatedTitles) {
    issues.push({
      file: fileName,
      fixture: declared.fixture ?? fileName,
      theme,
      width,
      kind: 'truncated_title',
      detail: typeof item === 'string' ? item : JSON.stringify(item),
    })
  }
  for (const [containerName, titleName] of [
    ['header', 'header_title'],
    ['top_bar', 'top_bar_title'],
    ['app_bar', 'app_bar_title'],
  ]) {
    if (isValidRect(rects[containerName]) && isValidRect(rects[titleName])) {
      if (!rectContains(rects[containerName], rects[titleName])) {
        issues.push({
          file: fileName,
          fixture: declared.fixture ?? fileName,
          theme,
          width,
          kind: 'truncated_title',
          detail: `${titleName} extends outside ${containerName}`,
        })
      }
    }
  }

  // (5) Misplaced actions (confirmation/drop actions sitting inline instead of shared action bar).
  if (isValidRect(rects.action_bar)) {
    for (const [name, actionRect] of Object.entries(rects)) {
      if (!isValidRect(actionRect)) continue
      if (/(^|_)(drop|confirm)(_action|_btn|_button)?$/i.test(name)) {
        if (!rectContains(rects.action_bar, actionRect)) {
          issues.push({
            file: fileName,
            fixture: declared.fixture ?? fileName,
            theme,
            width,
            kind: 'misplaced_action',
            detail: `${name} sits outside shared action_bar`,
          })
        }
      }
    }
  }

  return issues
}

/**
 * Minimal pure-Node PNG decoder supporting 8-bit non-interlaced RGB (2) and RGBA (6).
 */
export function decodePng(buffer) {
  const sig = Buffer.from([137, 80, 78, 71, 13, 10, 26, 10])
  if (buffer.length < 8 || !buffer.subarray(0, 8).equals(sig)) {
    throw new Error('Invalid PNG signature')
  }
  let offset = 8
  let width = 0
  let height = 0
  let bitDepth = 0
  let colorType = 0
  const idatChunks = []

  while (offset < buffer.length) {
    const length = buffer.readUInt32BE(offset)
    const type = buffer.toString('ascii', offset + 4, offset + 8)
    const data = buffer.subarray(offset + 8, offset + 8 + length)
    offset += 12 + length
    if (type === 'IHDR') {
      width = data.readUInt32BE(0)
      height = data.readUInt32BE(4)
      bitDepth = data[8]
      colorType = data[9]
    } else if (type === 'IDAT') {
      idatChunks.push(data)
    } else if (type === 'IEND') {
      break
    }
  }

  if (bitDepth !== 8 || (colorType !== 2 && colorType !== 6)) {
    throw new Error(`Unsupported PNG format: bitDepth=${bitDepth}, colorType=${colorType}`)
  }

  const bpp = colorType === 6 ? 4 : 3
  const stride = width * bpp
  const raw = zlib.inflateSync(Buffer.concat(idatChunks))
  const pixels = Buffer.alloc(width * height * 4)

  const prev = Buffer.alloc(stride)
  const curr = Buffer.alloc(stride)

  for (let y = 0; y < height; y++) {
    const rowStart = y * (stride + 1)
    const filter = raw[rowStart]
    for (let x = 0; x < stride; x++) {
      const val = raw[rowStart + 1 + x]
      const a = x >= bpp ? curr[x - bpp] : 0
      const b = prev[x]
      const c = x >= bpp ? prev[x - bpp] : 0
      let recon = val
      if (filter === 1) recon = (val + a) & 0xff
      else if (filter === 2) recon = (val + b) & 0xff
      else if (filter === 3) recon = (val + ((a + b) >> 1)) & 0xff
      else if (filter === 4) {
        const p = a + b - c
        const pa = Math.abs(p - a)
        const pb = Math.abs(p - b)
        const pc = Math.abs(p - c)
        const pr = pa <= pb && pa <= pc ? a : pb <= pc ? b : c
        recon = (val + pr) & 0xff
      }
      curr[x] = recon
    }
    curr.copy(prev)
    for (let x = 0; x < width; x++) {
      const si = x * bpp
      const di = (y * width + x) * 4
      pixels[di] = curr[si]
      pixels[di + 1] = curr[si + 1]
      pixels[di + 2] = curr[si + 2]
      pixels[di + 3] = bpp === 4 ? curr[si + 3] : 255
    }
  }

  return { width, height, pixels }
}

export function diffPngBuffers(actualBuf, goldenBuf, threshold = 8, maxDiffPct = 0.5) {
  const actual = decodePng(actualBuf)
  const golden = decodePng(goldenBuf)
  if (actual.width !== golden.width || actual.height !== golden.height) {
    return {
      pass: false,
      reason: 'dimension_mismatch',
      actualSize: `${actual.width}x${actual.height}`,
      goldenSize: `${golden.width}x${golden.height}`,
      diffPixels: actual.width * actual.height,
      totalPixels: actual.width * actual.height,
      diffPct: 100,
      maxDelta: 255,
    }
  }
  const totalPixels = actual.width * actual.height
  let diffPixels = 0
  let maxDelta = 0
  for (let i = 0; i < actual.pixels.length; i += 4) {
    const dr = Math.abs(actual.pixels[i] - golden.pixels[i])
    const dg = Math.abs(actual.pixels[i + 1] - golden.pixels[i + 1])
    const db = Math.abs(actual.pixels[i + 2] - golden.pixels[i + 2])
    const da = Math.abs(actual.pixels[i + 3] - golden.pixels[i + 3])
    const d = Math.max(dr, dg, db, da)
    if (d > maxDelta) maxDelta = d
    if (d > threshold) diffPixels++
  }
  const diffPct = totalPixels > 0 ? (diffPixels / totalPixels) * 100 : 0
  return {
    pass: diffPct <= maxDiffPct,
    reason: diffPct <= maxDiffPct ? 'ok' : 'pixel_diff',
    diffPixels,
    totalPixels,
    diffPct: Number(diffPct.toFixed(4)),
    maxDelta,
  }
}

export function runQualityCheck(opts) {
  const renderDir = path.resolve(opts.dir)
  const baselineDir = path.resolve(opts.baseline)

  if (!fs.existsSync(renderDir)) {
    throw new Error(`Render directory not found: ${renderDir}`)
  }

  const entries = fs.readdirSync(renderDir).sort()
  const stateFiles = entries.filter((f) => f.endsWith('.state.json'))
  const pngFiles = entries.filter((f) => f.endsWith('.png'))

  if (opts.updateGolden) {
    fs.mkdirSync(baselineDir, { recursive: true })
    for (const f of pngFiles) {
      fs.copyFileSync(path.join(renderDir, f), path.join(baselineDir, f))
    }
    return {
      mode: 'update-golden',
      baselineDir,
      copied: pngFiles.length,
      pass: true,
    }
  }

  const layoutIssues = []
  const coverage = new Map() // fixture -> Set("theme:width")
  const lumaByFixture = new Map() // fixture -> { dark: number[], light: number[] }
  let checkedShots = 0

  for (const file of stateFiles) {
    const state = JSON.parse(fs.readFileSync(path.join(renderDir, file), 'utf8'))
    const declared = state?.declared ?? {}
    const theme = String(declared.theme ?? '')
    const width = Number(declared.width ?? 0)
    const fixture = String(declared.fixture ?? file)

    if (!coverage.has(fixture)) coverage.set(fixture, new Set())
    coverage.get(fixture).add(`${theme}:${width}`)

    if (typeof state?.layout?.border_luma === 'number') {
      if (!lumaByFixture.has(fixture)) lumaByFixture.set(fixture, { dark: [], light: [] })
      if (theme === 'dark' || theme === 'light') {
        lumaByFixture.get(fixture)[theme].push(state.layout.border_luma)
      }
    }

    if (!opts.widths.includes(width) || !opts.themes.includes(theme)) continue
    checkedShots++
    layoutIssues.push(...checkStateSnapshot(state, file))
  }

  const missingCoverage = []
  for (const [fixture, seen] of coverage.entries()) {
    for (const theme of opts.themes) {
      for (const width of opts.widths) {
        if (!seen.has(`${theme}:${width}`)) {
          missingCoverage.push({ fixture, theme, width })
        }
      }
    }
  }

  const themeDiffIssues = []
  for (const [fixture, lumas] of lumaByFixture.entries()) {
    if (lumas.dark.length && lumas.light.length) {
      const avgDark = lumas.dark.reduce((a, b) => a + b, 0) / lumas.dark.length
      const avgLight = lumas.light.reduce((a, b) => a + b, 0) / lumas.light.length
      if (avgLight <= avgDark) {
        themeDiffIssues.push({
          fixture,
          kind: 'theme_luma_inversion',
          detail: `light border_luma (${avgLight.toFixed(1)}) <= dark (${avgDark.toFixed(1)})`,
        })
      }
    }
  }

  const diffResults = []
  let goldenChecked = 0
  let goldenFailed = 0
  let goldenMissing = 0

  if (!opts.skipDiff && fs.existsSync(baselineDir)) {
    for (const file of pngFiles) {
      const goldenPath = path.join(baselineDir, file)
      if (!fs.existsSync(goldenPath)) {
        goldenMissing++
        continue
      }
      goldenChecked++
      const res = diffPngBuffers(
        fs.readFileSync(path.join(renderDir, file)),
        fs.readFileSync(goldenPath),
        opts.threshold,
        opts.maxDiffPct,
      )
      if (!res.pass) {
        goldenFailed++
        diffResults.push({ file, ...res })
      }
    }
  }

  const pass =
    layoutIssues.length === 0 &&
    themeDiffIssues.length === 0 &&
    goldenFailed === 0 &&
    (!opts.strictCoverage || missingCoverage.length === 0)

  return {
    mode: 'check',
    dir: renderDir,
    baselineDir: fs.existsSync(baselineDir) ? baselineDir : null,
    fixtures: coverage.size,
    checkedShots,
    layoutIssueCount: layoutIssues.length,
    layoutIssues,
    themeDiffIssues,
    missingCoverage,
    golden: {
      checked: goldenChecked,
      failed: goldenFailed,
      missing: goldenMissing,
      regressions: diffResults,
    },
    pass,
  }
}

const isMain = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)
if (isMain) {
  const opts = parseArgs(process.argv.slice(2))
  const report = runQualityCheck(opts)

  if (opts.json) {
    console.log(JSON.stringify(report, null, 2))
  } else if (report.mode === 'update-golden') {
    console.log(`Updated golden baseline: copied ${report.copied} PNGs to ${report.baselineDir}`)
  } else {
    console.log(
      `UI quality check: ${report.fixtures} fixtures, ${report.checkedShots} shots checked (${opts.widths.join('/')}px × ${opts.themes.join('/')})`,
    )
    console.log(`  Layout issues: ${report.layoutIssueCount}`)
    for (const issue of report.layoutIssues.slice(0, 20)) {
      console.log(`    [${issue.kind}] ${issue.file}: ${issue.detail}`)
    }
    if (report.layoutIssues.length > 20) {
      console.log(`    ... and ${report.layoutIssues.length - 20} more`)
    }
    if (report.themeDiffIssues.length > 0) {
      console.log(`  Theme luma issues: ${report.themeDiffIssues.length}`)
      for (const t of report.themeDiffIssues) console.log(`    [${t.kind}] ${t.fixture}: ${t.detail}`)
    }
    if (report.missingCoverage.length > 0) {
      console.log(`  Missing coverage: ${report.missingCoverage.length} shot(s)`)
    }
    if (report.baselineDir) {
      console.log(
        `  Golden diff: ${report.golden.checked} checked, ${report.golden.failed} failed, ${report.golden.missing} missing`,
      )
      for (const r of report.golden.regressions) {
        console.log(`    [regression] ${r.file}: ${r.reason} (${r.diffPct}%, maxDelta=${r.maxDelta})`)
      }
    } else {
      console.log(`  Golden diff: skipped (no baseline at ${opts.baseline}; run with --update-golden to create)`)
    }
    console.log(`Result: ${report.pass ? 'PASS' : 'FAIL'}`)
  }

  process.exit(report.pass ? 0 : 1)
}
