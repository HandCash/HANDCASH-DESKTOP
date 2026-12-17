/**
 * Private notes for the open account. Only sealed bodies are written
 * (`noteCrypto.ts`); opening unseals them here, in memory. Notes replicate
 * only in sealed form inside the encrypted `account-meta` bucket and never
 * leave the device in plaintext.
 */

import { PrivateKey, ProtoWallet, Utils } from '@bsv/sdk'
import { storageRegistry } from '../../storage/registry'
import { accountKeyScopeFor, accountLocalKey } from '../accountLocalKeys'
import { recordAccountTombstone, scheduleAccountMetadataSync } from '../accountMetadata'
import { durableGetItem, durableSetItem } from '../durableStorage'
import { getActiveWallet } from '../session'
import { newNoteId, noteKey, openNote, sealNote } from './noteCrypto'

const VERSION = storageRegistry.privateNotes.version

export type Note = { id: string; body: string; savedAt: number }

type SealedNote = { id: string; savedAt: number; sealed: string }
type NotesRecord = { v: typeof VERSION; notes: SealedNote[] }

export type OpenedNotes = { notes: Note[]; unreadable: number }

function storageKey(): string {
  return accountLocalKey(storageRegistry.privateNotes.key)
}

function accountRootHex(): string {
  const active = getActiveWallet()
  if (!active) throw new Error('No account is open')
  return active.rootKeyHex
}

function legacyAccountWallet(rootKeyHex: string): ProtoWallet {
  return new ProtoWallet(PrivateKey.fromHex(rootKeyHex))
}

function isSealedNote(n: unknown): n is SealedNote {
  const o = n as Partial<SealedNote> | null
  return (
    !!o &&
    typeof o.id === 'string' &&
    /^[0-9a-f]{32}$/.test(o.id) &&
    typeof o.savedAt === 'number' &&
    Number.isFinite(o.savedAt) &&
    typeof o.sealed === 'string'
  )
}

function read(key: string): SealedNote[] {
  const raw = durableGetItem(key)
  if (!raw) return []
  try {
    const record = JSON.parse(raw) as Partial<NotesRecord>
    if (record?.v !== VERSION || !Array.isArray(record.notes)) return []
    return record.notes.filter(isSealedNote)
  } catch {
    return []
  }
}

function write(key: string, notes: SealedNote[]): void {
  const record: NotesRecord = { v: VERSION, notes }
  if (!durableSetItem(key, JSON.stringify(record))) {
    throw new Error('Could not save the note on this device')
  }
  scheduleAccountMetadataSync('notes')
}

/** Every note of the open account, newest first. A note this account can't open is counted, never dropped. */
export async function openNotes(): Promise<OpenedNotes> {
  const key = storageKey()
  const rootHex = accountRootHex()
  let legacyWallet: ProtoWallet | null = null
  const notes: Note[] = []
  let unreadable = 0
  for (const n of read(key)) {
    const sealedBytes = Uint8Array.from(Utils.toArray(n.sealed, 'base64'))
    try {
      const body = await openNote(await noteKey(rootHex, n.id), n.id, n.savedAt, sealedBytes)
      notes.push({ id: n.id, body, savedAt: n.savedAt })
    } catch {
      // Read-only fallback for legacy beta notes sealed before HKDF v2.
      try {
        legacyWallet ??= legacyAccountWallet(rootHex)
        const body = await openNote(await noteKey(legacyWallet, n.id), n.id, n.savedAt, sealedBytes)
        notes.push({ id: n.id, body, savedAt: n.savedAt })
      } catch {
        unreadable += 1
      }
    }
  }
  if (unreadable > 0) console.warn(`[notes] ${unreadable} could not be opened`)
  return { notes: notes.sort((a, b) => b.savedAt - a.savedAt), unreadable }
}

/** Seal and keep a note; a new note gets an id. An empty body removes the note instead. */
export async function saveNote(id: string | null, body: string): Promise<Note | null> {
  const key = storageKey()
  if (!body.trim()) {
    if (id) {
      write(key, read(key).filter((n) => n.id !== id))
      const active = getActiveWallet()
      if (active) recordAccountTombstone(accountKeyScopeFor(active), 'notes', id)
    }
    return null
  }
  const noteId = id ?? newNoteId()
  const savedAt = Date.now()
  const sealed = await sealNote(await noteKey(accountRootHex(), noteId), noteId, savedAt, body)
  const next: SealedNote = { id: noteId, savedAt, sealed: Utils.toBase64(Array.from(sealed)) }
  write(key, [next, ...read(key).filter((n) => n.id !== noteId)])
  return { id: noteId, body, savedAt }
}

export async function deleteNote(id: string): Promise<void> {
  const key = storageKey()
  write(key, read(key).filter((n) => n.id !== id))
  const active = getActiveWallet()
  if (active) recordAccountTombstone(accountKeyScopeFor(active), 'notes', id)
}

/** First line, for lists and titles. */
export function noteTitle(body: string): string {
  const line = body.trim().split('\n', 1)[0]?.trim() ?? ''
  return line.length > 80 ? `${line.slice(0, 80)}…` : line || 'Untitled'
}
