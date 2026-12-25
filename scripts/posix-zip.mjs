#!/usr/bin/env node
/**
 * Pure-Node PKZIP 2.0 archive writer & central-directory verifier that always
 * emits standard POSIX forward-slash ('/') entry paths on all platforms.
 *
 * Used on Windows instead of PowerShell Compress-Archive (which writes '\'
 * separators that older HandCash Desktop in-app updaters reject as unsafe).
 */
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import zlib from 'node:zlib'

const MAX_UINT32 = 0xffffffff
const MAX_UINT16 = 0xffff
const UTF8_FLAG = 0x0800
const VERSION_MADE_BY_UNIX_20 = (3 << 8) | 20
const VERSION_NEEDED_20 = 20

let crc32Table = null
function fallbackCrc32(buf) {
  if (!crc32Table) {
    crc32Table = new Uint32Array(256)
    for (let i = 0; i < 256; i++) {
      let c = i
      for (let k = 0; k < 8; k++) {
        c = (c & 1) !== 0 ? (0xedb88320 ^ (c >>> 1)) >>> 0 : c >>> 1
      }
      crc32Table[i] = c
    }
  }
  let crc = 0xffffffff
  for (let i = 0; i < buf.length; i++) {
    crc = crc32Table[(crc ^ buf[i]) & 0xff] ^ (crc >>> 8)
  }
  return (crc ^ 0xffffffff) >>> 0
}

function computeCrc32(buf) {
  if (typeof zlib.crc32 === 'function') {
    return zlib.crc32(buf) >>> 0
  }
  return fallbackCrc32(buf)
}

function toDosDateTime(date) {
  const d = date instanceof Date ? date : new Date(date)
  const year = Math.max(1980, Math.min(2107, d.getUTCFullYear()))
  const dosDate = ((year - 1980) << 9) | ((d.getUTCMonth() + 1) << 5) | d.getUTCDate()
  const dosTime =
    (d.getUTCHours() << 11) | (d.getUTCMinutes() << 5) | Math.floor(d.getUTCSeconds() / 2)
  return { dosTime, dosDate }
}

function validatePosixEntryName(name) {
  if (typeof name !== 'string' || name.length === 0) {
    throw new Error('Unsafe ZIP entry name: empty')
  }
  if (name.includes('\0')) {
    throw new Error(`Unsafe ZIP entry name (NUL byte): ${JSON.stringify(name)}`)
  }
  if (name.includes('\\')) {
    throw new Error(`Unsafe ZIP entry name (backslash separator): ${JSON.stringify(name)}`)
  }
  if (name.startsWith('/')) {
    throw new Error(`Unsafe ZIP entry name (leading slash): ${JSON.stringify(name)}`)
  }
  if (/^[A-Za-z]:/.test(name)) {
    throw new Error(`Unsafe ZIP entry name (drive prefix): ${JSON.stringify(name)}`)
  }
  for (const part of name.split('/')) {
    if (part === '..') {
      throw new Error(`Unsafe ZIP entry name (parent traversal): ${JSON.stringify(name)}`)
    }
    if (/^[A-Za-z]:/.test(part)) {
      throw new Error(`Unsafe ZIP entry name (drive prefix segment): ${JSON.stringify(name)}`)
    }
  }
}

function walkDirectory(dirPath, prefix, entries) {
  const dirStat = fs.lstatSync(dirPath)
  if (dirStat.isSymbolicLink()) {
    throw new Error(`Refusing to package symlinked directory: ${dirPath}`)
  }
  const dirEntryName = `${prefix}/`
  validatePosixEntryName(dirEntryName)
  entries.push({
    isDir: true,
    entryName: dirEntryName,
    fullPath: dirPath,
    mtime: dirStat.mtime,
  })

  const children = fs.readdirSync(dirPath, { withFileTypes: true }).sort((a, b) =>
    a.name.localeCompare(b.name),
  )
  for (const child of children) {
    const fullPath = path.join(dirPath, child.name)
    const stat = fs.lstatSync(fullPath)
    if (stat.isSymbolicLink()) {
      throw new Error(`Refusing to package symlink: ${fullPath}`)
    }
    const relPosix = `${prefix}/${child.name}`
    if (stat.isDirectory()) {
      walkDirectory(fullPath, relPosix, entries)
    } else if (stat.isFile()) {
      validatePosixEntryName(relPosix)
      entries.push({
        isDir: false,
        entryName: relPosix,
        fullPath,
        mtime: stat.mtime,
        mode: stat.mode,
      })
    } else {
      throw new Error(`Refusing to package unsupported file type: ${fullPath}`)
    }
  }
}

function isExecutableName(name, mode) {
  if ((mode & 0o111) !== 0) return true
  const lower = name.toLowerCase()
  return lower.endsWith('.exe') || lower.endsWith('.cmd') || lower.endsWith('.bat')
}

/**
 * Create a standard PKZIP 2.0 archive of `sourceDir` at `zipPath` with POSIX '/'
 * entry names rooted under `rootPrefix` (default: basename of `sourceDir`).
 */
export function createPosixZip(sourceDir, zipPath, options = {}) {
  const absSource = path.resolve(sourceDir)
  const rootPrefix = (options.rootPrefix ?? path.basename(absSource)).replace(/^\/+|\/+$/g, '')
  validatePosixEntryName(rootPrefix)

  const entries = []
  walkDirectory(absSource, rootPrefix, entries)
  if (entries.length > MAX_UINT16) {
    throw new Error(`ZIP entry count exceeds PKZIP 2.0 limit: ${entries.length}`)
  }

  fs.mkdirSync(path.dirname(path.resolve(zipPath)), { recursive: true })
  const fd = fs.openSync(zipPath, 'w')
  const centralRecords = []
  let offset = 0

  try {
    for (const item of entries) {
      const nameBuf = Buffer.from(item.entryName, 'utf8')
      if (nameBuf.length > MAX_UINT16) {
        throw new Error(`ZIP entry name too long: ${item.entryName}`)
      }
      const { dosTime, dosDate } = toDosDateTime(item.mtime)

      let method = 0
      let crc = 0
      let uncompSize = 0
      let payload = Buffer.alloc(0)
      let extAttrs = ((0o040755 << 16) | 0x10) >>> 0

      if (!item.isDir) {
        const raw = fs.readFileSync(item.fullPath)
        uncompSize = raw.length
        if (uncompSize > MAX_UINT32) {
          throw new Error(`ZIP entry exceeds 4 GiB limit: ${item.entryName}`)
        }
        crc = computeCrc32(raw)
        if (uncompSize > 0) {
          const deflated = zlib.deflateRawSync(raw, { level: 6 })
          if (deflated.length < uncompSize) {
            method = 8
            payload = deflated
          } else {
            method = 0
            payload = raw
          }
        }
        const unixMode = isExecutableName(item.entryName, item.mode) ? 0o100755 : 0o100644
        extAttrs = ((unixMode << 16) | 0x20) >>> 0
      }

      if (offset > MAX_UINT32) {
        throw new Error('ZIP archive exceeds 4 GiB offset limit')
      }

      const localHeader = Buffer.alloc(30)
      localHeader.writeUInt32LE(0x04034b50, 0)
      localHeader.writeUInt16LE(VERSION_NEEDED_20, 4)
      localHeader.writeUInt16LE(UTF8_FLAG, 6)
      localHeader.writeUInt16LE(method, 8)
      localHeader.writeUInt16LE(dosTime, 10)
      localHeader.writeUInt16LE(dosDate, 12)
      localHeader.writeUInt32LE(crc, 14)
      localHeader.writeUInt32LE(payload.length, 18)
      localHeader.writeUInt32LE(uncompSize, 22)
      localHeader.writeUInt16LE(nameBuf.length, 26)
      localHeader.writeUInt16LE(0, 28)

      fs.writeSync(fd, localHeader)
      fs.writeSync(fd, nameBuf)
      if (payload.length > 0) {
        fs.writeSync(fd, payload)
      }

      const centralHeader = Buffer.alloc(46)
      centralHeader.writeUInt32LE(0x02014b50, 0)
      centralHeader.writeUInt16LE(VERSION_MADE_BY_UNIX_20, 4)
      centralHeader.writeUInt16LE(VERSION_NEEDED_20, 6)
      centralHeader.writeUInt16LE(UTF8_FLAG, 8)
      centralHeader.writeUInt16LE(method, 10)
      centralHeader.writeUInt16LE(dosTime, 12)
      centralHeader.writeUInt16LE(dosDate, 14)
      centralHeader.writeUInt32LE(crc, 16)
      centralHeader.writeUInt32LE(payload.length, 20)
      centralHeader.writeUInt32LE(uncompSize, 24)
      centralHeader.writeUInt16LE(nameBuf.length, 28)
      centralHeader.writeUInt16LE(0, 30)
      centralHeader.writeUInt16LE(0, 32)
      centralHeader.writeUInt16LE(0, 34)
      centralHeader.writeUInt16LE(0, 36)
      centralHeader.writeUInt32LE(extAttrs, 38)
      centralHeader.writeUInt32LE(offset, 42)
      centralRecords.push(centralHeader, nameBuf)

      offset += localHeader.length + nameBuf.length + payload.length
    }

    const centralDir = Buffer.concat(centralRecords)
    if (offset > MAX_UINT32 || centralDir.length > MAX_UINT32) {
      throw new Error('ZIP central directory exceeds 4 GiB limit')
    }
    fs.writeSync(fd, centralDir)

    const eocd = Buffer.alloc(22)
    eocd.writeUInt32LE(0x06054b50, 0)
    eocd.writeUInt16LE(0, 4)
    eocd.writeUInt16LE(0, 6)
    eocd.writeUInt16LE(entries.length, 8)
    eocd.writeUInt16LE(entries.length, 10)
    eocd.writeUInt32LE(centralDir.length, 12)
    eocd.writeUInt32LE(offset, 16)
    eocd.writeUInt16LE(0, 20)
    fs.writeSync(fd, eocd)
  } finally {
    fs.closeSync(fd)
  }

  return entries.map((e) => e.entryName)
}

/** Read all raw UTF-8 entry names from a ZIP central directory. */
export function listZipEntryNames(zipPathOrBuffer) {
  const buf = Buffer.isBuffer(zipPathOrBuffer) ? zipPathOrBuffer : fs.readFileSync(zipPathOrBuffer)
  if (buf.length < 22) {
    throw new Error('Invalid ZIP archive: too short')
  }
  const minPos = Math.max(0, buf.length - 22 - 65535)
  let eocd = -1
  for (let i = buf.length - 22; i >= minPos; i--) {
    if (buf.readUInt32LE(i) === 0x06054b50) {
      const commentLen = buf.readUInt16LE(i + 20)
      if (i + 22 + commentLen === buf.length) {
        eocd = i
        break
      }
    }
  }
  if (eocd === -1) {
    throw new Error('Invalid ZIP archive: missing EOCD record')
  }
  const cdEntries = buf.readUInt16LE(eocd + 10)
  const cdSize = buf.readUInt32LE(eocd + 12)
  const cdOffset = buf.readUInt32LE(eocd + 16)
  const cdEnd = cdOffset + cdSize
  if (cdEnd > eocd) {
    throw new Error('Invalid ZIP archive: central directory out of bounds')
  }

  const names = []
  let cursor = cdOffset
  for (let i = 0; i < cdEntries; i++) {
    if (cursor + 46 > cdEnd || buf.readUInt32LE(cursor) !== 0x02014b50) {
      throw new Error('Invalid ZIP archive: malformed central directory entry')
    }
    const nameLen = buf.readUInt16LE(cursor + 28)
    const extraLen = buf.readUInt16LE(cursor + 30)
    const commentLen = buf.readUInt16LE(cursor + 32)
    const nameStart = cursor + 46
    const nameEnd = nameStart + nameLen
    if (nameEnd > cdEnd) {
      throw new Error('Invalid ZIP archive: entry name out of bounds')
    }
    names.push(buf.subarray(nameStart, nameEnd).toString('utf8'))
    cursor = nameEnd + extraLen + commentLen
    if (cursor > cdEnd) {
      throw new Error('Invalid ZIP archive: central directory cursor out of bounds')
    }
  }
  return names
}

/**
 * Verify that every entry in a release ZIP uses safe POSIX '/' paths (no '\',
 * no NUL, no leading '/', no drive prefixes, no '..') and that all required
 * entries are present.
 */
export function assertPosixZipSafe(zipPathOrBuffer, options = {}) {
  const requiredEntries = options.requiredEntries ?? []
  const names = listZipEntryNames(zipPathOrBuffer)
  if (names.length === 0) {
    throw new Error('Release ZIP archive is empty')
  }
  for (const name of names) {
    validatePosixEntryName(name)
  }
  const set = new Set(names)
  for (const req of requiredEntries) {
    if (!set.has(req)) {
      throw new Error(`Release ZIP missing required entry: ${req}`)
    }
  }
  return names
}

const isMain = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)
if (isMain) {
  const [cmd, zipPath, ...requiredEntries] = process.argv.slice(2)
  if (cmd !== 'verify' || !zipPath) {
    console.error('usage: node scripts/posix-zip.mjs verify <zip-path> [required-entry ...]')
    process.exit(1)
  }
  const names = assertPosixZipSafe(zipPath, { requiredEntries })
  console.log(`==> verified ${names.length} POSIX ZIP entries in ${zipPath}`)
}
