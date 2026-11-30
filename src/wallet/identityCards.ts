/**
 * Identity cards: pure projection for the credit-card deck on Identity.
 *
 * Card 1 is always the wallet identity key alone (naked ID). If this wallet
 * holds a claimed handle IPT, it is represented by a card in the exact same
 * deck — never in a separate section and never mixed with contacts.
 */
import type { HandleIptView } from './handleIpt'

export type IdentityCard = {
  id: string
  kind: 'key' | 'handle'
  /** Large line: 'Identity key' for the key card, `$handle` for an IPT. */
  title: string
  /** Four-character groups, credit-card number style (rendered in 2 rows of 4). */
  groups: string[]
  holder: string
  identityKey: string
  own: boolean
}

/** Identity key as four-character groups: first 16 and last 16 hex chars (8 groups → 2 rows of 4). */
export function keyGroups(key: string): string[] {
  const k = key.trim().toLowerCase()
  const hex = k.length > 32 ? k.slice(0, 16) + k.slice(-16) : k
  return hex.match(/.{1,4}/g) ?? []
}

/** Split four-character key groups into rows of 4 (2 rows for a standard key). */
export function keyGroupRows(groups: readonly string[]): string[][] {
  const rows: string[][] = []
  for (let i = 0; i < groups.length; i += 4) {
    rows.push(groups.slice(i, i + 4))
  }
  return rows
}

export function buildIdentityCards(
  identityKey: string,
  ownHandle: HandleIptView,
): IdentityCard[] {
  const cards: IdentityCard[] = [
    {
      id: 'key',
      kind: 'key',
      title: 'Identity key',
      groups: keyGroups(identityKey),
      holder: 'WALLET KEY',
      identityKey,
      own: true,
    },
  ]
  if (ownHandle.state !== 'empty') {
    cards.push({
      id: 'own-handle',
      kind: 'handle',
      title: ownHandle.label,
      groups: keyGroups(ownHandle.identityKey || identityKey),
      holder: 'YOU',
      identityKey: ownHandle.identityKey || identityKey,
      own: true,
    })
  }
  return cards
}
