import assert from 'node:assert/strict'
import zlib from 'node:zlib'
import { test } from 'node:test'
import {
  checkStateSnapshot,
  decodePng,
  diffPngBuffers,
  parseArgs,
} from './ui-quality-check.mjs'

function crc32(buf) {
  let crc = 0xffffffff
  for (let i = 0; i < buf.length; i++) {
    crc ^= buf[i]
    for (let j = 0; j < 8; j++) {
      crc = (crc >>> 1) ^ (crc & 1 ? 0xedb88320 : 0)
    }
  }
  return (crc ^ 0xffffffff) >>> 0
}

function pngChunk(type, data) {
  const len = Buffer.alloc(4)
  len.writeUInt32BE(data.length, 0)
  const typeBuf = Buffer.from(type, 'ascii')
  const crcBuf = Buffer.alloc(4)
  crcBuf.writeUInt32BE(crc32(Buffer.concat([typeBuf, data])), 0)
  return Buffer.concat([len, typeBuf, data, crcBuf])
}

function encodeRgbaPng(width, height, fillFn) {
  const sig = Buffer.from([137, 80, 78, 71, 13, 10, 26, 10])
  const ihdr = Buffer.alloc(13)
  ihdr.writeUInt32BE(width, 0)
  ihdr.writeUInt32BE(height, 4)
  ihdr[8] = 8 // bit depth
  ihdr[9] = 6 // RGBA
  const raw = Buffer.alloc(height * (1 + width * 4))
  for (let y = 0; y < height; y++) {
    const rowStart = y * (1 + width * 4)
    raw[rowStart] = 0 // filter: None
    for (let x = 0; x < width; x++) {
      const [r, g, b, a] = fillFn(x, y)
      const i = rowStart + 1 + x * 4
      raw[i] = r
      raw[i + 1] = g
      raw[i + 2] = b
      raw[i + 3] = a
    }
  }
  return Buffer.concat([
    sig,
    pngChunk('IHDR', ihdr),
    pngChunk('IDAT', zlib.deflateSync(raw)),
    pngChunk('IEND', Buffer.alloc(0)),
  ])
}

test('parseArgs uses expected defaults and overrides', () => {
  const def = parseArgs([])
  assert.equal(def.dir, '.alignity/renders-screens')
  assert.deepEqual(def.widths, [1120, 420])
  assert.deepEqual(def.themes, ['dark', 'light'])
  assert.equal(def.threshold, 8)

  const custom = parseArgs([
    '--dir', 'custom-out',
    '--widths', '1120',
    '--themes', 'dark',
    '--threshold', '4',
    '--max-diff-pct', '0.1',
    '--strict-coverage',
    '--json',
  ])
  assert.equal(custom.dir, 'custom-out')
  assert.deepEqual(custom.widths, [1120])
  assert.deepEqual(custom.themes, ['dark'])
  assert.equal(custom.threshold, 4)
  assert.equal(custom.maxDiffPct, 0.1)
  assert.equal(custom.strictCoverage, true)
  assert.equal(custom.json, true)
})

test('checkStateSnapshot passes clean desktop dark snapshot', () => {
  const issues = checkStateSnapshot(
    {
      declared: { fixture: 'screens/settings', width: 1120, height: 820, theme: 'dark' },
      layout: {
        border_luma: 48.2,
        overlaps: [],
        clipping: [],
        occlusions: [],
        overflows: [],
        collapsed: [],
        misalignments: [],
        component_issues: [],
        nav_errors: [],
        visual_issues: [],
        rects: {
          status_pill: { x: 895, y: 12, width: 127, height: 34 },
          status_pill_label: { x: 920, y: 22, width: 92, height: 14 },
          wallet_balance: { x: 358, y: 152, width: 72, height: 39 },
          wallet_nav_stage: { x: 30, y: 334, width: 728, height: 456 },
          bsv_carousel: { x: 774, y: 97, width: 316, height: 320 },
        },
      },
    },
    'screens--settings--dark--1120.state.json',
  )
  assert.equal(issues.length, 0)
})

test('checkStateSnapshot flags overlaps, zero-size, overflow, clipped label, and theme luma', () => {
  const issues = checkStateSnapshot(
    {
      declared: { fixture: 'screens/broken', width: 420, height: 820, theme: 'light' },
      layout: {
        border_luma: 30,
        overlaps: ['a overlaps b'],
        component_issues: ['inconsistent button variant'],
        rects: {
          zero_btn: { x: 10, y: 10, width: 0, height: 32 },
          wide_card: { x: 20, y: 40, width: 450, height: 100 },
          status_pill: { x: 100, y: 12, width: 60, height: 30 },
          status_pill_label: { x: 110, y: 18, width: 80, height: 14 },
        },
      },
    },
    'screens--broken--light--420.state.json',
  )
  const kinds = new Set(issues.map((i) => i.kind))
  assert.ok(kinds.has('overlaps'))
  assert.ok(kinds.has('component_issues'))
  assert.ok(kinds.has('zero_size_rect'))
  assert.ok(kinds.has('rect_overflow'))
  assert.ok(kinds.has('clipped_label'))
  assert.ok(kinds.has('contrast_theme'))
})

test('decodePng and diffPngBuffers detect identical, tolerated, and regressed images', () => {
  const base = encodeRgbaPng(4, 4, () => [20, 40, 60, 255])
  const decoded = decodePng(base)
  assert.equal(decoded.width, 4)
  assert.equal(decoded.height, 4)

  const same = diffPngBuffers(base, base, 8, 0.5)
  assert.equal(same.pass, true)
  assert.equal(same.diffPixels, 0)

  const minor = encodeRgbaPng(4, 4, () => [24, 40, 60, 255])
  const minorRes = diffPngBuffers(minor, base, 8, 0.5)
  assert.equal(minorRes.pass, true)
  assert.equal(minorRes.maxDelta, 4)

  const changed = encodeRgbaPng(4, 4, (x, y) => (x === 0 && y === 0 ? [200, 40, 60, 255] : [20, 40, 60, 255]))
  const changedRes = diffPngBuffers(changed, base, 8, 0.5)
  assert.equal(changedRes.pass, false)
  assert.equal(changedRes.diffPixels, 1)
  assert.equal(changedRes.reason, 'pixel_diff')

  const resized = encodeRgbaPng(2, 2, () => [20, 40, 60, 255])
  const resizedRes = diffPngBuffers(resized, base, 8, 0.5)
  assert.equal(resizedRes.pass, false)
  assert.equal(resizedRes.reason, 'dimension_mismatch')
})

test('checkStateSnapshot flags off-center collapsed tile icon, loose expand details, truncated title, and misplaced action', () => {
  const issues = checkStateSnapshot(
    {
      declared: { fixture: 'screens/apps', width: 1120, height: 820, theme: 'dark' },
      layout: {
        border_luma: 48,
        collapsed_tiles: [
          {
            id: 'notes_tile',
            tile: { x: 20, y: 80, width: 48, height: 48 },
            icon: { x: 24, y: 92, width: 24, height: 24 },
          },
        ],
        details_panels: [
          {
            name: 'expand_details',
            rows: [
              { x: 40, y: 160, width: 300, height: 20 },
              { x: 40, y: 224, width: 300, height: 20 },
            ],
          },
        ],
        rects: {
          header: { x: 0, y: 0, width: 200, height: 48 },
          header_title: { x: 16, y: 12, width: 220, height: 24 },
          action_bar: { x: 0, y: 760, width: 1120, height: 60 },
          bnt_drop_btn: { x: 40, y: 300, width: 120, height: 36 },
        },
      },
    },
    'screens--apps--dark--1120.state.json',
  )
  const kinds = new Set(issues.map((i) => i.kind))
  assert.ok(kinds.has('tile_icon_off_center'))
  assert.ok(kinds.has('excessive_vertical_spacing'))
  assert.ok(kinds.has('truncated_title'))
  assert.ok(kinds.has('misplaced_action'))
})

test('checkStateSnapshot passes centered collapsed tile icon, tight expand details, contained title, and action-bar action', () => {
  const issues = checkStateSnapshot(
    {
      declared: { fixture: 'screens/apps', width: 1120, height: 820, theme: 'dark' },
      layout: {
        border_luma: 48,
        collapsed_tiles: [
          {
            id: 'notes_tile',
            tile: { x: 20, y: 80, width: 48, height: 48 },
            icon: { x: 32, y: 92, width: 24, height: 24 },
          },
        ],
        details_panels: [
          {
            name: 'expand_details',
            rows: [
              { x: 40, y: 160, width: 300, height: 20 },
              { x: 40, y: 192, width: 300, height: 20 },
            ],
          },
        ],
        rects: {
          header: { x: 0, y: 0, width: 240, height: 48 },
          header_title: { x: 16, y: 12, width: 180, height: 24 },
          action_bar: { x: 0, y: 760, width: 1120, height: 60 },
          bnt_drop_btn: { x: 960, y: 772, width: 120, height: 36 },
          expand_details: { x: 20, y: 140, width: 400, height: 200 },
          expand_details_content: { x: 36, y: 156, width: 368, height: 150 },
        },
      },
    },
    'screens--apps--dark--1120.state.json',
  )
  assert.equal(issues.length, 0)
})
