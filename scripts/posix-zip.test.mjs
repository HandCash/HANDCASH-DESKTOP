import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { test } from 'node:test'
import { fileURLToPath } from 'node:url'
import zlib from 'node:zlib'
import { assertPosixZipSafe, createPosixZip, listZipEntryNames } from './posix-zip.mjs'

const posixZipScript = fileURLToPath(new URL('./posix-zip.mjs', import.meta.url))

function buildRawZip(entryNames) {
  const locals = []
  const centrals = []
  let offset = 0
  for (const name of entryNames) {
    const nameBuf = Buffer.from(name, 'utf8')
    const local = Buffer.alloc(30)
    local.writeUInt32LE(0x04034b50, 0)
    local.writeUInt16LE(20, 4)
    local.writeUInt16LE(nameBuf.length, 26)
    locals.push(local, nameBuf)

    const central = Buffer.alloc(46)
    central.writeUInt32LE(0x02014b50, 0)
    central.writeUInt16LE(20, 6)
    central.writeUInt16LE(nameBuf.length, 28)
    central.writeUInt32LE(offset, 42)
    centrals.push(central, nameBuf)
    offset += local.length + nameBuf.length
  }
  const cd = Buffer.concat(centrals)
  const eocd = Buffer.alloc(22)
  eocd.writeUInt32LE(0x06054b50, 0)
  eocd.writeUInt16LE(entryNames.length, 8)
  eocd.writeUInt16LE(entryNames.length, 10)
  eocd.writeUInt32LE(cd.length, 12)
  eocd.writeUInt32LE(offset, 16)
  return Buffer.concat([...locals, cd, eocd])
}

test('createPosixZip emits POSIX forward-slash paths and passes safety verification', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'hc-posix-zip-'))
  try {
    const stage = path.join(tmp, 'HandCash')
    fs.mkdirSync(path.join(stage, 'LICENSES'), { recursive: true })
    fs.writeFileSync(path.join(stage, 'handcash-aeon.exe'), Buffer.from('MZ-fake-aeon-binary'.repeat(128)))
    fs.writeFileSync(path.join(stage, 'handcash-webview.exe'), Buffer.from('MZ-fake-webview'))
    fs.writeFileSync(path.join(stage, 'HandCash.cmd'), '@echo off\r\n')
    fs.writeFileSync(path.join(stage, 'empty.txt'), '')
    fs.writeFileSync(path.join(stage, 'LICENSES', 'Apache-2.0.txt'), 'Apache License 2.0\n')

    const zipPath = path.join(tmp, 'HandCash-2.2.4-x64-win.zip')
    createPosixZip(stage, zipPath)

    const entries = assertPosixZipSafe(zipPath, {
      requiredEntries: [
        'HandCash/handcash-aeon.exe',
        'HandCash/handcash-webview.exe',
        'HandCash/HandCash.cmd',
        'HandCash/LICENSES/Apache-2.0.txt',
      ],
    })
    assert.ok(entries.every((e) => !e.includes('\\')))
    assert.deepEqual(listZipEntryNames(zipPath), entries)

    // Verify CLI mode used by release-windows.yml
    const cliOut = execFileSync(
      process.execPath,
      [posixZipScript, 'verify', zipPath, 'HandCash/handcash-aeon.exe', 'HandCash/HandCash.cmd'],
      { encoding: 'utf8' },
    )
    assert.match(cliOut, /verified \d+ POSIX ZIP entries/)

    // Verify deflate/stored payloads decompress cleanly with valid CRC-32
    const zipBuf = fs.readFileSync(zipPath)
    const eocd = zipBuf.length - 22
    assert.equal(zipBuf.readUInt32LE(eocd), 0x06054b50)
    const count = zipBuf.readUInt16LE(eocd + 10)
    let cursor = zipBuf.readUInt32LE(eocd + 16)
    const extracted = new Map()
    for (let i = 0; i < count; i++) {
      assert.equal(zipBuf.readUInt32LE(cursor), 0x02014b50)
      const method = zipBuf.readUInt16LE(cursor + 10)
      const crc = zipBuf.readUInt32LE(cursor + 16)
      const compSize = zipBuf.readUInt32LE(cursor + 20)
      const uncompSize = zipBuf.readUInt32LE(cursor + 24)
      const nameLen = zipBuf.readUInt16LE(cursor + 28)
      const extraLen = zipBuf.readUInt16LE(cursor + 30)
      const commentLen = zipBuf.readUInt16LE(cursor + 32)
      const localOff = zipBuf.readUInt32LE(cursor + 42)
      const name = zipBuf.subarray(cursor + 46, cursor + 46 + nameLen).toString('utf8')
      assert.equal(zipBuf.readUInt32LE(localOff), 0x04034b50)
      const lNameLen = zipBuf.readUInt16LE(localOff + 26)
      const lExtraLen = zipBuf.readUInt16LE(localOff + 28)
      const dataStart = localOff + 30 + lNameLen + lExtraLen
      const comp = zipBuf.subarray(dataStart, dataStart + compSize)
      const raw = method === 8 ? zlib.inflateRawSync(comp) : comp
      assert.equal(raw.length, uncompSize)
      if (typeof zlib.crc32 === 'function') {
        assert.equal(zlib.crc32(raw) >>> 0, crc)
      }
      extracted.set(name, raw)
      cursor += 46 + nameLen + extraLen + commentLen
    }
    assert.deepEqual(
      extracted.get('HandCash/handcash-aeon.exe'),
      Buffer.from('MZ-fake-aeon-binary'.repeat(128)),
    )
    assert.deepEqual(extracted.get('HandCash/empty.txt'), Buffer.alloc(0))
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true })
  }
})

test('assertPosixZipSafe rejects backslash, traversal, leading slash, drive prefix, and NUL entries', () => {
  for (const bad of [
    'HandCash\\handcash-aeon.exe',
    '../evil.exe',
    'HandCash/../evil.exe',
    '/HandCash/handcash-aeon.exe',
    'C:/HandCash/handcash-aeon.exe',
    'C:handcash-aeon.exe',
    'HandCash/handcash-aeon.exe\0',
  ]) {
    assert.throws(() => assertPosixZipSafe(buildRawZip([bad])), /Unsafe ZIP entry name/)
  }
  assert.throws(
    () => assertPosixZipSafe(buildRawZip(['HandCash/other.txt']), { requiredEntries: ['HandCash/handcash-aeon.exe'] }),
    /missing required entry/,
  )
})
