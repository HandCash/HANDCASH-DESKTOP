#!/usr/bin/env node
/**
 * Unified objective UI quality gate for HANDCASH-DESKTOP.
 *
 * Combines the best deterministic checks from `handcash-rsi` (.state.json
 * layout/DOM/style assertions across `screens`, `identity`, `permissions`,
 * `onboarding`, and `ux-flows`), the 5 UX rubric geometry rules, pure-Node PNG
 * pixel checks (blank/variance, dark-vs-light separation, interior dead-space
 * bands), and optional golden pixel diffing.
 *
 * Emits an Alignity-compatible `scorecard.json` when `--scorecard <path>` is
 * provided. Requires zero external dependencies, no browser, and no API keys.
 *
 * Usage:
 *   node scripts/ui-quality-check.mjs [options] [dir]
 *
 * Options:
 *   --dir <path>            Render directory (default: .alignity/renders-screens)
 *   --group <prefix>        Only check files matching `<prefix>--*` (e.g. screens, identity)
 *   --baseline <path>       Golden PNG baseline directory (default: .alignity/golden-screens)
 *   --scorecard <path>      Write Alignity-compatible scorecard JSON to this path
 *   --update-golden         Copy matching PNGs into --baseline and exit
 *   --widths <list>         Comma-separated widths (default: 1120,420)
 *   --themes <list>         Comma-separated themes (default: dark,light)
 *   --threshold <n>         Per-channel pixel diff tolerance 0-255 (default: 8)
 *   --max-diff-pct <n>      Max allowed % of differing pixels (default: 0.5)
 *   --max-dead-space <px>   Max interior flat vertical band in PNG (default: 220)
 *   --strict-coverage       Fail if any fixture is missing a width×theme shot
 *   --skip-diff             Skip golden screenshot diff even if baseline exists
 *   --skip-png-checks       Skip pixel-level PNG sanity checks
 *   --json                  Emit machine-readable JSON report to stdout
 */
import fs from 'node:fs'
import path from 'node:path'
import zlib from 'node:zlib'
import { fileURLToPath } from 'node:url'

export const RUBRIC_CATEGORIES = Object.freeze([
  { id: 'geometry', label: 'Geometry & overflow (no clipping, overlaps, occlusions, zero-size)', weight: 25 },
  { id: 'spacing', label: 'Spacing & density (no excessive gaps or dead-space bands)', weight: 15 },
  { id: 'alignment', label: 'Alignment & icon centering (rows, square tiles, chrome buttons)', weight: 15 },
  { id: 'truncation', label: 'Typography & truncation (contained header/bar titles)', weight: 10 },
  { id: 'wall_of_text', label: 'Structured layout (no wall-of-text blocks)', weight: 10 },
  { id: 'actions', label: 'Action placement & nav (shared action bar, focus/tab/nav)', weight: 10 },
  { id: 'visual_contrast', label: 'Visual & theme parity (non-blank, dark/light contrast)', weight: 10 },
  { id: 'golden_diff', label: 'Golden screenshot diff (when baseline exists)', weight: 5 },
])

// Maps every recognized renderer/state issue key into one rubric category.
const ISSUE_KEY_CATEGORY = Object.freeze({
  // screens / permissions / onboarding
  overflows: 'geometry',
  clipping: 'geometry',
  occlusions: 'geometry',
  overlaps: 'geometry',
  collapsed: 'geometry',
  misalignments: 'alignment',
  component_issues: 'alignment',
  nav_errors: 'actions',
  visual_issues: 'visual_contrast',
  // identity
  section_overlaps: 'geometry',
  card_issues: 'geometry',
  hero_issues: 'geometry',
  metadata_issues: 'truncation',
  public_id_issues: 'actions',
  // ux-flows
  layout_overflows: 'geometry',
  sibling_overlaps: 'geometry',
  collapsed_controls: 'geometry',
  unpainted_images: 'visual_contrast',
  action_errors: 'actions',
  focus_safety_issues: 'actions',
  tab_selection_issues: 'actions',
  state_errors: 'actions',
})

const KIND_CATEGORY = Object.freeze({
  ...ISSUE_KEY_CATEGORY,
  zero_size_rect: 'geometry',
  invalid_rects: 'geometry',
  rect_overflow: 'geometry',
  clipped_label: 'geometry',
  landmark_overlap: 'geometry',
  excessive_vertical_spacing: 'spacing',
  excessive_dead_space: 'spacing',
  tile_icon_off_center: 'alignment',
  truncated_title: 'truncation',
  wall_of_text: 'wall_of_text',
  misplaced_action: 'actions',
  contrast_theme: 'visual_contrast',
  blank_frame: 'visual_contrast',
  theme_luma_inversion: 'visual_contrast',
  theme_png_inversion: 'visual_contrast',
  golden_regression: 'golden_diff',
})

const DEFAULT_MAX_DEAD_SPACE_PX = 220
const DEFAULT_MIN_LUMA_STD = 1.5
const DEFAULT_MIN_THEME_LUMA_DELTA = 25
const DEFAULT_WALL_OF_TEXT_CHARS = 320
const DEFAULT_WALL_OF_TEXT_LINES = 6

export function parseArgs(argv) {
  const opts = {
    dir: '.alignity/renders-screens',
    group: null,
    baseline: '.alignity/golden-screens',
    scorecard: null,
    updateGolden: false,
    widths: [1120, 420],
    themes: ['dark', 'light'],
    threshold: 8,
    maxDiffPct: 0.5,
    maxDeadSpacePx: DEFAULT_MAX_DEAD_SPACE_PX,
    strictCoverage: false,
    skipDiff: false,
    skipPngChecks: false,
    json: false,
  }
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i]
    if (a === '--dir' && argv[i + 1]) opts.dir = argv[++i]
    else if (a === '--group' && argv[i + 1]) opts.group = argv[++i].trim() || null
    else if (a === '--baseline' && argv[i + 1]) opts.baseline = argv[++i]
    else if (a === '--scorecard' && argv[i + 1]) opts.scorecard = argv[++i]
    else if (a === '--update-golden') opts.updateGolden = true
    else if (a === '--widths' && argv[i + 1]) {
      opts.widths = argv[++i].split(',').map((s) => Number(s.trim())).filter(Number.isFinite)
    } else if (a === '--themes' && argv[i + 1]) {
      opts.themes = argv[++i].split(',').map((s) => s.trim()).filter(Boolean)
    } else if (a === '--threshold' && argv[i + 1]) opts.threshold = Number(argv[++i])
    else if (a === '--max-diff-pct' && argv[i + 1]) opts.maxDiffPct = Number(argv[++i])
    else if (a === '--max-dead-space' && argv[i + 1]) opts.maxDeadSpacePx = Number(argv[++i])
    else if (a === '--strict-coverage') opts.strictCoverage = true
    else if (a === '--skip-diff') opts.skipDiff = true
    else if (a === '--skip-png-checks') opts.skipPngChecks = true
    else if (a === '--json') opts.json = true
    else if (!a.startsWith('-')) opts.dir = a
  }
  return opts
}

function categoryForKind(kind) {
  return KIND_CATEGORY[kind] ?? 'geometry'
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

function isRectShape(r) {
  return (
    r &&
    typeof r === 'object' &&
    !Array.isArray(r) &&
    typeof r.x === 'number' &&
    typeof r.y === 'number' &&
    typeof r.width === 'number' &&
    typeof r.height === 'number' &&
    Number.isFinite(r.x) &&
    Number.isFinite(r.y) &&
    Number.isFinite(r.width) &&
    Number.isFinite(r.height)
  )
}

function isValidRect(r) {
  return isRectShape(r) && r.width > 0 && r.height > 0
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
 * Normalize both nested (`{ declared, layout }`) and flat (`ux-flows`) `.state.json` shapes.
 */
function normalizeState(state, fileName) {
  if (state && typeof state.layout === 'object' && state.layout !== null) {
    return {
      declared: state.declared ?? {},
      layout: state.layout,
    }
  }
  const s = state ?? {}
  const fallbackFixture = s.flow ? `ux-flows/${s.flow}${s.step ? `/${s.step}` : ''}` : fileName.replace(/\.state\.json$/, '')
  return {
    declared: {
      fixture: s.fixture ?? fallbackFixture,
      theme: s.theme ?? 'unknown',
      width: s.width ?? 0,
      height: s.height ?? 0,
    },
    layout: s,
  }
}

/**
 * Evaluate layout, geometry, rubric, and theme/contrast assertions for a single `.state.json`.
 */
export function checkStateSnapshot(state, fileName) {
  const issues = []
  const { declared, layout } = normalizeState(state, fileName)
  const width = Number(declared.width ?? 0)
  const height = Number(declared.height ?? 0)
  const theme = String(declared.theme ?? 'unknown')
  const fixture = String(declared.fixture ?? fileName)

  const push = (kind, detail) => {
    issues.push({
      file: fileName,
      fixture,
      theme,
      width,
      category: categoryForKind(kind),
      kind,
      detail,
    })
  }

  for (const key of Object.keys(ISSUE_KEY_CATEGORY)) {
    const entries = Array.isArray(layout[key]) ? layout[key] : []
    for (const item of entries) {
      push(key, typeof item === 'string' ? item : JSON.stringify(item))
    }
  }

  if (typeof layout.invalid_rects === 'number' && layout.invalid_rects > 0) {
    push('invalid_rects', `${layout.invalid_rects} invalid layout rect(s)`)
  }

  const rects = layout.rects && typeof layout.rects === 'object' ? layout.rects : {}
  for (const [name, r] of Object.entries(rects)) {
    // Skip non-rect metadata that some handcash-rsi groups place inside `layout.rects`
    // (e.g., `receive_qr_luma` number or `receive_qr_spread` array).
    if (!isRectShape(r)) continue
    if (r.width <= 0 || r.height <= 0) {
      push('zero_size_rect', `${name} has non-positive size ${r.width}x${r.height}`)
      continue
    }
    if (width > 0 && (r.x < -1 || r.x + r.width > width + 1)) {
      push('rect_overflow', `${name} horizontally outside viewport (${r.x}..${r.x + r.width} vs ${width})`)
    }
    if (height > 0 && r.y < -1) {
      push('rect_overflow', `${name} starts above viewport (y=${r.y})`)
    }
  }

  if (isValidRect(rects.status_pill) && isValidRect(rects.status_pill_label)) {
    if (!rectContains(rects.status_pill, rects.status_pill_label)) {
      push('clipped_label', 'status_pill_label extends outside status_pill')
    }
  }

  if (isValidRect(rects.status_pill) && isValidRect(rects.wallet_balance) && rectsOverlap(rects.status_pill, rects.wallet_balance)) {
    push('landmark_overlap', 'status_pill overlaps wallet_balance')
  }

  if (
    width >= 900 &&
    isValidRect(rects.wallet_nav_stage) &&
    isValidRect(rects.bsv_carousel) &&
    rectsOverlap(rects.wallet_nav_stage, rects.bsv_carousel)
  ) {
    push('landmark_overlap', 'wallet_nav_stage overlaps bsv_carousel')
  }

  // Contrast / theme luma sanity when renderer emits border_luma.
  if (typeof layout.border_luma === 'number' && Number.isFinite(layout.border_luma)) {
    if (theme === 'dark' && layout.border_luma > 180) {
      push('contrast_theme', `dark theme border_luma unexpectedly bright (${layout.border_luma.toFixed(1)})`)
    } else if (theme === 'light' && layout.border_luma < 80) {
      push('contrast_theme', `light theme border_luma unexpectedly dark (${layout.border_luma.toFixed(1)})`)
    }
  }

  // (1) Collapsed tile icon centering (square collapsed tiles must center icon/avatar).
  const collapsedTiles = Array.isArray(layout.collapsed_tiles) ? layout.collapsed_tiles : []
  for (const entry of collapsedTiles) {
    if (!entry || !isValidRect(entry.tile) || !isValidRect(entry.icon)) continue
    const msg = checkTileIconCentering(entry.tile, entry.icon, entry.id ?? 'collapsed_tile')
    if (msg) push('tile_icon_off_center', msg)
  }
  for (const [name, tileRect] of Object.entries(rects)) {
    if (!isValidRect(tileRect) || !/collapsed.*tile|tile.*collapsed/i.test(name)) continue
    if (/_(icon|avatar)$/i.test(name)) continue
    const iconRect = rects[`${name}_icon`] ?? rects[`${name}_avatar`]
    if (!isValidRect(iconRect)) continue
    const msg = checkTileIconCentering(tileRect, iconRect, name)
    if (msg) push('tile_icon_off_center', msg)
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
        push('excessive_vertical_spacing', `${panel.name ?? 'details_panel'} row gap ${gap.toFixed(1)}px exceeds ${maxGap}px`)
      }
    }
  }
  if (isValidRect(rects.expand_details) && isValidRect(rects.expand_details_content)) {
    const panelH = rects.expand_details.height
    const contentH = rects.expand_details_content.height
    if (panelH >= 160 && contentH / panelH < 0.45) {
      push(
        'excessive_vertical_spacing',
        `expand_details_content uses only ${((contentH / panelH) * 100).toFixed(0)}% of expand_details height (${contentH}px / ${panelH}px)`,
      )
    }
  }

  // (3) Wall-of-text / unstructured paragraph blocks.
  const wallItems = Array.isArray(layout.wall_of_text) ? layout.wall_of_text : []
  for (const item of wallItems) {
    push('wall_of_text', typeof item === 'string' ? item : JSON.stringify(item))
  }
  const textBlocks = Array.isArray(layout.text_blocks) ? layout.text_blocks : []
  for (const block of textBlocks) {
    if (!block || typeof block !== 'object') continue
    const chars = typeof block.chars === 'number' ? block.chars : 0
    const lines = typeof block.lines === 'number' ? block.lines : 0
    const hasStructure = Boolean(block.has_heading || block.has_controls || block.in_card)
    if (!hasStructure && (chars > DEFAULT_WALL_OF_TEXT_CHARS || lines > DEFAULT_WALL_OF_TEXT_LINES)) {
      push(
        'wall_of_text',
        `${block.id ?? 'text_block'} is an unstructured paragraph (${chars} chars, ${lines} lines)`,
      )
    }
  }

  // (4) Truncated titles in top bars/headers.
  const truncatedTitles = Array.isArray(layout.truncated_titles) ? layout.truncated_titles : []
  for (const item of truncatedTitles) {
    push('truncated_title', typeof item === 'string' ? item : JSON.stringify(item))
  }
  for (const [containerName, titleName] of [
    ['header', 'header_title'],
    ['top_bar', 'top_bar_title'],
    ['app_bar', 'app_bar_title'],
  ]) {
    if (isValidRect(rects[containerName]) && isValidRect(rects[titleName])) {
      if (!rectContains(rects[containerName], rects[titleName])) {
        push('truncated_title', `${titleName} extends outside ${containerName}`)
      }
    }
  }

  // (5) Misplaced actions (confirmation/drop actions sitting inline instead of shared action bar).
  if (isValidRect(rects.action_bar)) {
    for (const [name, actionRect] of Object.entries(rects)) {
      if (!isValidRect(actionRect)) continue
      if (/(^|_)(drop|confirm)(_action|_btn|_button)?$/i.test(name)) {
        if (!rectContains(rects.action_bar, actionRect)) {
          push('misplaced_action', `${name} sits outside shared action_bar`)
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

/**
 * Fast deterministic pixel sanity metrics on a decoded PNG buffer:
 * mean luma, row-mean luma stddev (blank detection), and longest interior flat
 * vertical band (dead-space detection between top-most and bottom-most active rows).
 */
export function analyzePngBuffer(buffer) {
  const { width, height, pixels } = decodePng(buffer)
  const rowStep = height > 4 ? 2 : 1
  const colStep = width > 8 ? 4 : 1
  const rowMeans = []
  const rowStds = []
  let lumaSum = 0

  for (let y = 0; y < height; y += rowStep) {
    let rSum = 0
    let count = 0
    const rowStart = y * width * 4
    for (let x = 0; x < width; x += colStep) {
      const i = rowStart + x * 4
      const l = 0.2126 * pixels[i] + 0.7152 * pixels[i + 1] + 0.0722 * pixels[i + 2]
      rSum += l
      count++
    }
    const mean = count > 0 ? rSum / count : 0
    let varSum = 0
    for (let x = 0; x < width; x += colStep) {
      const i = rowStart + x * 4
      const l = 0.2126 * pixels[i] + 0.7152 * pixels[i + 1] + 0.0722 * pixels[i + 2]
      const d = l - mean
      varSum += d * d
    }
    const std = count > 0 ? Math.sqrt(varSum / count) : 0
    rowMeans.push(mean)
    rowStds.push(std)
    lumaSum += mean
  }

  const meanLuma = rowMeans.length > 0 ? lumaSum / rowMeans.length : 0
  let overallVar = 0
  for (const m of rowMeans) {
    const d = m - meanLuma
    overallVar += d * d
  }
  const lumaStd = rowMeans.length > 0 ? Math.sqrt(overallVar / rowMeans.length) : 0
  const peakRowStd = rowStds.reduce((a, b) => (b > a ? b : a), 0)

  let firstActive = -1
  let lastActive = -1
  for (let i = 0; i < rowStds.length; i++) {
    if (rowStds[i] > 3.0) {
      if (firstActive === -1) firstActive = i
      lastActive = i
    }
  }

  let maxFlatBandPx = 0
  let flatBandSpan = null
  if (firstActive !== -1 && lastActive > firstActive) {
    let curLen = 0
    let curStart = 0
    for (let i = firstActive; i <= lastActive; i++) {
      if (rowStds[i] < 2.0) {
        if (curLen === 0) curStart = i
        curLen++
        if (curLen > maxFlatBandPx) {
          maxFlatBandPx = curLen
          flatBandSpan = [curStart * rowStep, i * rowStep]
        }
      } else {
        curLen = 0
      }
    }
  }

  return {
    width,
    height,
    meanLuma: Number(meanLuma.toFixed(1)),
    lumaStd: Number(lumaStd.toFixed(1)),
    peakRowStd: Number(peakRowStd.toFixed(1)),
    maxInteriorFlatBandPx: maxFlatBandPx * rowStep,
    flatBandSpan,
  }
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

export function buildScorecard(report, { group = 'screens', prevIteration = 0 } = {}) {
  const allIssues = [
    ...report.layoutIssues,
    ...report.pngIssues,
    ...report.themeDiffIssues.map((t) => ({ ...t, category: 'visual_contrast' })),
    ...report.golden.regressions.map((r) => ({
      file: r.file,
      fixture: r.file.replace(/--.*$/, ''),
      category: 'golden_diff',
      kind: 'golden_regression',
      detail: `${r.reason} (${r.diffPct}%, maxDelta=${r.maxDelta})`,
    })),
  ]
  const byCat = new Map()
  for (const issue of allIssues) {
    const cat = issue.category ?? categoryForKind(issue.kind)
    if (!byCat.has(cat)) byCat.set(cat, [])
    byCat.get(cat).push(issue)
  }

  const ratchets = RUBRIC_CATEGORIES.map((cat) => {
    const list = byCat.get(cat.id) ?? []
    const skipped = cat.id === 'golden_diff' && !report.baselineDir
    const passed = skipped || list.length === 0
    const sample = list.slice(0, 2).map((i) => `${i.file ?? i.fixture}: ${i.detail}`).join('; ')
    return {
      id: cat.id,
      label: cat.label,
      weight: cat.weight,
      passed,
      skipped,
      issueCount: list.length,
      detail: skipped
        ? 'skipped (no golden baseline)'
        : list.length === 0
          ? `${cat.weight}/${cat.weight} — clean`
          : `0/${cat.weight} — ${list.length} issue(s): ${sample}`,
    }
  })

  const score = ratchets.reduce((sum, r) => sum + (r.passed ? r.weight : 0), 0)
  const iteration = prevIteration + 1

  const fixturesMap = {}
  const issuesByFixture = new Map()
  for (const issue of allIssues) {
    const key = issue.fixture ?? 'unknown'
    if (!issuesByFixture.has(key)) issuesByFixture.set(key, [])
    issuesByFixture.get(key).push(issue)
  }
  for (const fixture of [...report.fixtureNames].sort()) {
    const list = issuesByFixture.get(fixture) ?? []
    fixturesMap[fixture] = {
      status: list.length === 0 ? 'pass' : 'fail',
      total_issues: list.length,
      metrics: [
        { id: 'issues', label: 'Issues', value: list.length, status: list.length === 0 ? 'pass' : 'fail' },
      ],
      diffs: [],
    }
  }

  return {
    status: report.pass ? 'pass' : 'fail',
    score,
    scoreUnit: '/100',
    group,
    iteration,
    updatedAt: String(Math.floor(Date.now() / 1000)),
    summary: `HandCash UI Quality Gate (${group}) iter ${iteration} — ${score}/100 (${report.checkedShots} shots, ${allIssues.length} issue(s))`,
    metrics: [
      { id: 'shots_checked', label: 'Shots Checked', value: report.checkedShots, status: 'pass' },
      { id: 'fixtures', label: 'Fixtures', value: report.fixtureNames.length, status: 'pass' },
      { id: 'layout_issues', label: 'Layout Issues', value: report.layoutIssueCount, target: 0, status: report.layoutIssueCount === 0 ? 'pass' : 'fail' },
      { id: 'png_issues', label: 'PNG Issues', value: report.pngIssueCount, target: 0, status: report.pngIssueCount === 0 ? 'pass' : 'fail' },
      { id: 'theme_diff_issues', label: 'Theme Parity Issues', value: report.themeDiffIssues.length, target: 0, status: report.themeDiffIssues.length === 0 ? 'pass' : 'fail' },
      { id: 'max_dead_space_px', label: 'Max Dead Space Band', value: report.pngStats.maxDeadSpacePx, unit: 'px', target: DEFAULT_MAX_DEAD_SPACE_PX, status: report.pngStats.maxDeadSpacePx <= DEFAULT_MAX_DEAD_SPACE_PX ? 'pass' : 'warn' },
      { id: 'golden_failed', label: 'Golden Failed', value: report.golden.failed, target: 0, status: report.golden.failed === 0 ? 'pass' : 'fail' },
    ],
    ratchets,
    diffs: [],
    fixtures: fixturesMap,
  }
}

function matchesGroup(fileName, group) {
  return !group || fileName.startsWith(`${group}--`)
}

export function runQualityCheck(opts) {
  const renderDir = path.resolve(opts.dir)
  const baselineDir = path.resolve(opts.baseline)

  if (!fs.existsSync(renderDir)) {
    throw new Error(`Render directory not found: ${renderDir}`)
  }

  const entries = fs.readdirSync(renderDir).sort()
  const stateFiles = entries.filter((f) => f.endsWith('.state.json') && matchesGroup(f, opts.group))
  const pngFiles = entries.filter((f) => f.endsWith('.png') && matchesGroup(f, opts.group))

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
  const pngIssues = []
  const coverage = new Map() // fixture -> Set("theme:width")
  const lumaByFixture = new Map() // fixture -> { dark: number[], light: number[] }
  const pngLumaByPair = new Map() // `${fixture}@${width}` -> { dark: number, light: number }
  let checkedShots = 0
  let pngChecked = 0
  let maxDeadSpacePx = 0
  let maxDeadSpaceFile = null

  for (const file of stateFiles) {
    const state = JSON.parse(fs.readFileSync(path.join(renderDir, file), 'utf8'))
    const { declared, layout } = normalizeState(state, file)
    const theme = String(declared.theme ?? '')
    const width = Number(declared.width ?? 0)
    const fixture = String(declared.fixture ?? file)

    if (!coverage.has(fixture)) coverage.set(fixture, new Set())
    coverage.get(fixture).add(`${theme}:${width}`)

    if (typeof layout.border_luma === 'number' && Number.isFinite(layout.border_luma)) {
      if (!lumaByFixture.has(fixture)) lumaByFixture.set(fixture, { dark: [], light: [] })
      if (theme === 'dark' || theme === 'light') {
        lumaByFixture.get(fixture)[theme].push(layout.border_luma)
      }
    }

    if (!opts.widths.includes(width) || !opts.themes.includes(theme)) continue
    checkedShots++
    layoutIssues.push(...checkStateSnapshot(state, file))

    if (!opts.skipPngChecks) {
      const pngName = file.replace(/\.state\.json$/, '.png')
      const pngPath = path.join(renderDir, pngName)
      if (fs.existsSync(pngPath)) {
        const stats = analyzePngBuffer(fs.readFileSync(pngPath))
        pngChecked++
        if (stats.maxInteriorFlatBandPx > maxDeadSpacePx) {
          maxDeadSpacePx = stats.maxInteriorFlatBandPx
          maxDeadSpaceFile = pngName
        }
        if (stats.lumaStd < DEFAULT_MIN_LUMA_STD && stats.peakRowStd < 4.0) {
          pngIssues.push({
            file: pngName,
            fixture,
            theme,
            width,
            category: 'visual_contrast',
            kind: 'blank_frame',
            detail: `PNG appears blank/flat (lumaStd=${stats.lumaStd}, peakRowStd=${stats.peakRowStd})`,
          })
        }
        if (stats.maxInteriorFlatBandPx > opts.maxDeadSpacePx) {
          const span = stats.flatBandSpan ? ` y=${stats.flatBandSpan[0]}..${stats.flatBandSpan[1]}` : ''
          pngIssues.push({
            file: pngName,
            fixture,
            theme,
            width,
            category: 'spacing',
            kind: 'excessive_dead_space',
            detail: `interior flat band ${stats.maxInteriorFlatBandPx}px exceeds ${opts.maxDeadSpacePx}px${span}`,
          })
        }
        if (theme === 'dark' || theme === 'light') {
          const pairKey = `${fixture}@${width}`
          if (!pngLumaByPair.has(pairKey)) pngLumaByPair.set(pairKey, {})
          pngLumaByPair.get(pairKey)[theme] = stats.meanLuma
        }
      }
    }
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
          category: 'visual_contrast',
          kind: 'theme_luma_inversion',
          detail: `light border_luma (${avgLight.toFixed(1)}) <= dark (${avgDark.toFixed(1)})`,
        })
      }
    }
  }
  for (const [pairKey, pair] of pngLumaByPair.entries()) {
    if (typeof pair.dark === 'number' && typeof pair.light === 'number') {
      const delta = pair.light - pair.dark
      if (delta < DEFAULT_MIN_THEME_LUMA_DELTA) {
        themeDiffIssues.push({
          fixture: pairKey.split('@')[0],
          category: 'visual_contrast',
          kind: 'theme_png_inversion',
          detail: `${pairKey} PNG light meanLuma (${pair.light}) - dark (${pair.dark}) = ${delta.toFixed(1)} < ${DEFAULT_MIN_THEME_LUMA_DELTA}`,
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
    pngIssues.length === 0 &&
    themeDiffIssues.length === 0 &&
    goldenFailed === 0 &&
    (!opts.strictCoverage || missingCoverage.length === 0)

  const report = {
    mode: 'check',
    dir: renderDir,
    group: opts.group,
    baselineDir: fs.existsSync(baselineDir) && !opts.skipDiff ? baselineDir : null,
    fixtures: coverage.size,
    fixtureNames: [...coverage.keys()].sort(),
    checkedShots,
    layoutIssueCount: layoutIssues.length,
    layoutIssues,
    pngIssueCount: pngIssues.length,
    pngIssues,
    pngStats: {
      checked: pngChecked,
      maxDeadSpacePx,
      maxDeadSpaceFile,
    },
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

  if (opts.scorecard) {
    const scorecardPath = path.resolve(opts.scorecard)
    let prevIteration = 0
    if (fs.existsSync(scorecardPath)) {
      try {
        const prev = JSON.parse(fs.readFileSync(scorecardPath, 'utf8'))
        if (typeof prev.iteration === 'number') prevIteration = prev.iteration
      } catch { /* ignore invalid prior scorecard */ }
    }
    const scorecard = buildScorecard(report, {
      group: opts.group ?? path.basename(renderDir),
      prevIteration,
    })
    fs.mkdirSync(path.dirname(scorecardPath), { recursive: true })
    fs.writeFileSync(scorecardPath, JSON.stringify(scorecard, null, 2) + '\n')
    report.scorecardPath = scorecardPath
    report.score = scorecard.score
  }

  return report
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
    const groupLabel = report.group ? ` [group=${report.group}]` : ''
    console.log(
      `UI quality check${groupLabel}: ${report.fixtures} fixtures, ${report.checkedShots} shots checked (${opts.widths.join('/')}px × ${opts.themes.join('/')})`,
    )
    console.log(`  Layout issues: ${report.layoutIssueCount}`)
    for (const issue of report.layoutIssues.slice(0, 20)) {
      console.log(`    [${issue.category}/${issue.kind}] ${issue.file}: ${issue.detail}`)
    }
    if (report.layoutIssues.length > 20) {
      console.log(`    ... and ${report.layoutIssues.length - 20} more`)
    }
    console.log(
      `  PNG checks: ${report.pngStats.checked} checked, ${report.pngIssueCount} issue(s), max dead-space band=${report.pngStats.maxDeadSpacePx}px${report.pngStats.maxDeadSpaceFile ? ` (${report.pngStats.maxDeadSpaceFile})` : ''}`,
    )
    for (const issue of report.pngIssues.slice(0, 10)) {
      console.log(`    [${issue.category}/${issue.kind}] ${issue.file}: ${issue.detail}`)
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
      console.log(`  Golden diff: skipped (no baseline or --skip-diff)`)
    }
    if (report.scorecardPath) {
      console.log(`  Scorecard: ${report.scorecardPath} (${report.score}/100)`)
    }
    console.log(`Result: ${report.pass ? 'PASS' : 'FAIL'}`)
  }

  process.exitCode = report.pass ? 0 : 1
}
